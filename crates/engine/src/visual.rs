//! The visual viewport of a pinch zoom: the limits a document's
//! `<meta name="viewport">` sets for it, and what `window.visualViewport`
//! reports. The embedder owns the zoom itself; the layout viewport (media
//! queries, fixed boxes, `innerWidth`) does not change with it.

use std::cell::Cell;

use rabbithole_dom::{Document, Namespace, NodeId};

use crate::scripting::ScriptOutcome;
use crate::{Engine, Page};

/// The largest scale a document without limits can be pinched to.
const DEFAULT_MAX_SCALE: f32 = 5.0;

/// What a document lets a pinch zoom do: scales of 1 (the width the page is
/// laid out at) or more.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoomLimits {
    pub min: f32,
    pub max: f32,
    /// The scale the document opens with.
    pub initial: f32,
    /// It says it is made for phones: a double tap is no zoom there, however
    /// wide its content is.
    pub for_phones: bool,
    /// The page is laid out this much narrower than the screen, and shown as
    /// much larger (`initial-scale=2` without a width). The scales above are
    /// relative to that.
    pub layout: f32,
}

impl Default for ZoomLimits {
    fn default() -> ZoomLimits {
        ZoomLimits { min: 1.0, max: DEFAULT_MAX_SCALE, initial: 1.0, for_phones: false, layout: 1.0 }
    }
}

/// Visual viewport state kept per page.
#[derive(Debug, Clone, Default)]
pub(crate) struct VisualState {
    /// Scale and offset (CSS px inside the layout viewport), when they are
    /// not 1, 0, 0.
    pub(crate) zoomed: Option<(f32, f32, f32)>,
    /// A script moved it here (`scrollIntoView`, `focus`): for the embedder.
    pub(crate) moved: Option<(f32, f32)>,
    /// The offset the last `scroll` event was for.
    heard: (f32, f32),
    /// The limits, at the document mutation count they were read at.
    limits: Cell<Option<(u64, ZoomLimits)>>,
}

impl VisualState {
    pub(crate) fn state(&self) -> (f32, f32, f32) {
        self.zoomed.unwrap_or((1.0, 0.0, 0.0))
    }
}

/// What is at the middle of the top edge of a zoomed screen: a block, and how
/// far along and down it that point is (0 to 1).
#[derive(Debug, Clone, Copy)]
pub struct ScreenAnchor {
    pub node: NodeId,
    at: (f32, f32),
}

impl Page {
    /// What the user has before them, to find it again in a layout of another
    /// width (the phone is turned). `None` on a page that is not zoomed.
    pub fn screen_anchor(&self) -> Option<ScreenAnchor> {
        let (scale, x, y) = self.visual.zoomed?;
        let (x, y) = (x + self.viewport.width / scale / 2.0, y);
        let (node, rect) = self.block_node_at_viewport(x, y)?;
        let part = |at: f32, start: f32, size: f32| if size > 0.0 { ((at - start) / size).clamp(0.0, 1.0) } else { 0.0 };
        let (x, y) = (x + self.page_scroll.0, y + self.page_scroll.1);
        Some(ScreenAnchor { node, at: (part(x, rect.x, rect.w), part(y, rect.y, rect.h)) })
    }

    /// Show the same place again: moves the visual viewport and returns where
    /// the page has to scroll for the rest.
    pub fn show_anchor(&mut self, anchor: ScreenAnchor) -> Option<(f32, f32)> {
        let scale = self.visual.zoomed?.0;
        let (_, rect) = self.layout.box_in_document(&self.doc, anchor.node)?;
        let x = rect.x + rect.w * anchor.at.0 - self.viewport.width / scale / 2.0;
        let y = rect.y + rect.h * anchor.at.1;
        Some(self.show_from(x.max(0.0), y.max(0.0)))
    }

    /// Where a script, or [`Page::show_anchor`], moved the visual viewport.
    pub fn take_visual_move(&mut self) -> Option<(f32, f32)> {
        self.visual.moved.take()
    }

    /// The screen shall show the document from (`x`, `y`) on: the visual
    /// viewport of a zoomed page moves first, and the page has to scroll to
    /// the result for the rest. Scripts see the new offset at once; its event
    /// comes when the embedder has followed ([`ScriptOutcome::visual_to`]).
    pub(crate) fn show_from(&mut self, x: f32, y: f32) -> (f32, f32) {
        let ((sx, sy), vp) = (self.page_scroll, self.viewport);
        let Some((scale, vx, vy)) = self.visual.zoomed.as_mut() else { return (x, y) };
        let inside = |at: f32, size: f32| at.clamp(0.0, (size - size / *scale).max(0.0));
        let to = (inside(x - sx, vp.width), inside(y - sy, vp.height));
        if to != (*vx, *vy) {
            (*vx, *vy) = to;
            self.visual.moved = Some(to);
        }
        (x - to.0, y - to.1)
    }
}

impl Engine {
    /// The pinch zoom the document allows and opens with. Only the top
    /// document's `<meta name="viewport">` matters, not its frames'. Cheap to
    /// call on every turn: the document is read again only after it changed.
    /// Without [`Engine::viewport_meta`] the document has no say.
    pub fn pinch_zoom_limits(&self, page: &Page) -> ZoomLimits {
        if self.viewport_meta.is_none() {
            return ZoomLimits::default();
        }
        let epoch = page.doc.epoch();
        if let Some((_, limits)) = page.visual.limits.get().filter(|&(at, _)| at == epoch) {
            return limits;
        }
        let limits = limits(&page.doc);
        page.visual.limits.set(Some((epoch, limits)));
        limits
    }

    /// `innerWidth` and `innerHeight` of a viewport of this size: what the
    /// screen shows when the page is zoomed out as far as it goes.
    pub(crate) fn inner_size(&self, page: &Page, (w, h): (f32, f32)) -> (f32, f32) {
        let top = self.viewport_meta.is_some() && self.frames.borrow().parent(page.frame_id).is_none();
        let min = if top { self.pinch_zoom_limits(page).min } else { 1.0 };
        (w / min, h / min)
    }

    /// The embedder zoomed or panned the visual viewport of the top
    /// document: `window.visualViewport` reports it, and gets a `resize`
    /// event if the scale changed and a `scroll` event if the offset did.
    /// `window` gets neither.
    pub fn set_visual_viewport(&self, page: &mut Page, scale: f32, x: f32, y: f32) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        if !(scale.is_finite() && scale > 0.0 && x.is_finite() && y.is_finite()) {
            return out;
        }
        let old_scale = page.visual.state().0;
        let heard = std::mem::replace(&mut page.visual.heard, (x, y));
        page.visual.zoomed = Some((scale, x, y)).filter(|&v| v != (1.0, 0.0, 0.0));
        // Internal events, like `rh-mediachange`: the bootstrap turns them
        // into the events of `visualViewport`.
        if scale != old_scale {
            out.merge(self.dispatch_window_event(page, "rh-visualresize"));
        }
        if (x, y) != heard {
            out.merge(self.dispatch_window_event(page, "rh-visualscroll"));
        }
        out
    }
}

/// The limits of the last `<meta name="viewport" content>`.
fn limits(doc: &Document) -> ZoomLimits {
    let content = doc.descendants(Document::ROOT).filter_map(|node| {
        let element = doc.element(node)?;
        let viewport = element.ns == Namespace::Html && element.tag == "meta"
            && element.attr("name").is_some_and(|name| name.eq_ignore_ascii_case("viewport"));
        if viewport { element.attr("content") } else { None }
    }).last();
    content.map_or_else(ZoomLimits::default, parse_limits)
}

/// What a viewport meta's `content` says about scales, read as Chrome does.
fn parse_limits(content: &str) -> ZoomLimits {
    let separator = |c: char| c.is_ascii_whitespace() || matches!(c, '=' | ',' | ';' | '\0');
    let (mut maximum, mut minimum, mut initial, mut scalable, mut width, mut height) = (None, None, None, true, None, false);
    let content = content.to_ascii_lowercase();
    let mut rest = content.as_str();
    loop {
        rest = rest.trim_start_matches(separator);
        if rest.is_empty() {
            break;
        }
        let (key, after) = rest.split_at(rest.find(separator).unwrap_or(rest.len()));
        // The value follows the next `=`; a comma ends the pair before it.
        let after = &after[after.find(['=', ',']).unwrap_or(after.len())..];
        let after = after.trim_start_matches(|c: char| c != ',' && separator(c));
        let (value, after) = after.split_at(after.find(separator).unwrap_or(after.len()));
        rest = after;
        match key {
            "maximum-scale" => maximum = scale_value(value),
            "minimum-scale" => minimum = scale_value(value),
            "initial-scale" => initial = scale_value(value),
            "height" => height = true,
            "width" => width = Some(value == "device-width"),
            "user-scalable" => {
                scalable = match value {
                    "yes" | "device-width" | "device-height" => true,
                    "no" => false,
                    _ => number_prefix(value).is_some_and(|n| n.abs() >= 1.0),
                }
            }
            _ => {}
        }
    }
    // A minimum above the maximum raises it. The zoom never ends below 1,
    // the width the page is laid out at.
    let max = maximum.unwrap_or(DEFAULT_MAX_SCALE).max(minimum.unwrap_or(0.0)).max(1.0);
    // Without a width, the scale the page opens with says how wide it is laid
    // out: so that it fills the screen.
    let layout = match (width, initial) {
        (None, Some(v)) if !height => v.min(max).max(minimum.unwrap_or(0.0)).max(1.0),
        _ => 1.0,
    };
    // Any other width there is not: the page opens unzoomed.
    let unzoomed = initial.is_some_and(|v| v >= 1.0) || minimum.is_some_and(|v| v >= 1.0);
    let for_phones = match width {
        Some(device) => device && (unzoomed || initial.is_none()),
        None => unzoomed,
    };
    let (min, initial) = if width == Some(true) {
        let min = minimum.unwrap_or(1.0).max(1.0);
        (min, initial.unwrap_or(min).clamp(min, max))
    } else {
        (1.0, 1.0)
    };
    let max = (max / layout).max(1.0);
    if scalable { ZoomLimits { min, max, initial, for_phones, layout } } else { ZoomLimits { min: initial, max: initial, initial, for_phones, layout } }
}

/// A `maximum-scale` or `minimum-scale` value; `None` (negative) is ignored.
fn scale_value(value: &str) -> Option<f32> {
    let number = match value {
        "yes" => 1.0,
        "no" => 0.1,
        "device-width" | "device-height" => 10.0,
        _ => number_prefix(value).unwrap_or(0.1),
    };
    (number >= 0.0).then(|| number.clamp(0.1, 10.0))
}

/// The number `value` starts with, as `strtod` reads it (`2.5x` is 2.5).
fn number_prefix(value: &str) -> Option<f32> {
    let end = value.find(|c: char| !matches!(c, '0'..='9' | '+' | '-' | '.' | 'e')).unwrap_or(value.len());
    (1..=end).rev().find_map(|n| value[..n].parse().ok())
}
