//! The visual viewport of a pinch zoom: the limits a document's
//! `<meta name="viewport">` sets for it, and what `window.visualViewport`
//! reports. The embedder owns the zoom itself; the layout viewport (media
//! queries, fixed boxes, `innerWidth`) does not change with it.

use std::cell::RefCell;

use rabbithole_dom::{Document, Namespace, NodeId};

use crate::scripting::ScriptOutcome;
use crate::{Engine, Page, Viewport};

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

/// The page area before any document or gesture zoom, in physical pixels.
/// Only a phone's top-level HTML navigation gets one. A new layout always
/// starts from this size, including after a rotation or a late viewport tag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhoneViewport {
    pub width: u32,
    pub height: u32,
    pub device_scale: f32,
    /// Whole display in CSS pixels, when known.
    pub screen: Option<(f32, f32)>,
}

/// The initial layout and raster of a phone page. The pinch and pan on top
/// of this picture still use a relative scale starting at one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhoneLayout {
    pub viewport: Viewport,
    pub scale: f32,
    pub zoom: f32,
}

impl PhoneViewport {
    /// A page without a viewport declaration gets the desktop layout on
    /// small screens. Larger windows can already show at least this much.
    pub const WIDE: f32 = 980.0;

    /// Range of raster scales supported by the frame transport.
    pub const SCALES: std::ops::RangeInclusive<f32> = 0.01..=64.0;

    pub fn layout_zoom_at(requested: f32, dpr: f32) -> f32 {
        let most = (Self::SCALES.end() / dpr).clamp(1.0, 10.0);
        if requested.is_finite() { requested.clamp(1.0, most) } else { 1.0 }
    }

    pub fn layout(self, wide: bool, requested: f32) -> PhoneLayout {
        let (w, h) = (self.width.max(1) as f32, self.height.max(1) as f32);
        let dpr = if Self::SCALES.contains(&self.device_scale) { self.device_scale } else { 1.0 };
        let fit = w / Self::WIDE;
        let (width, scale, zoom) = if wide && fit < dpr && Self::SCALES.contains(&fit) {
            // Use 980 exactly for width queries even with a fractional DPR.
            (Self::WIDE, fit, fit / dpr)
        } else {
            let zoom = if wide { 1.0 } else { Self::layout_zoom_at(requested, dpr) };
            let scale = dpr * zoom;
            ((w / scale).max(1.0), scale, zoom)
        };
        PhoneLayout { viewport: Viewport { width, height: (h / scale).max(1.0) }, scale, zoom }
    }

    /// The screen remains in device-independent units at every zoom.
    pub fn screen_css(self) -> (f32, f32) {
        self.screen.unwrap_or_else(|| {
            let vp = self.layout(false, 1.0).viewport;
            ((vp.width - 1e-3).ceil(), (vp.height - 1e-3).ceil())
        })
    }

    pub(crate) fn for_document(self, doc: &Document) -> PhoneLayout {
        let meta = limits(doc);
        self.layout(meta.is_none(), meta.unwrap_or_default().layout)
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
    limits: RefCell<Option<Box<MetaCache>>>,
    pub(crate) phone: Option<PhoneViewport>,
}

impl VisualState {
    pub(crate) fn new(phone: Option<PhoneViewport>) -> Self {
        Self { phone, ..Self::default() }
    }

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
    // Cache what the document says, never the fit to one particular screen.
    fn viewport_limits(&self) -> Option<ZoomLimits> {
        let mut cache = self.visual.limits.borrow_mut();
        cache.get_or_insert_with(|| Box::new(MetaCache::new(&self.doc))).read(self)
    }

    /// The browser can recompute the fit from its own page area at every
    /// resize without taking a scale below one from a content process.
    pub fn wide_viewport(&self) -> bool {
        self.visual.phone.is_some() && self.viewport_limits().is_none()
    }

    /// Update the available area of a phone document, keeping frames and
    /// synthetic documents out of the phone layout policy.
    pub fn resize_phone(&mut self, phone: Option<PhoneViewport>) {
        self.visual.phone = self.visual.phone.and(phone);
    }

    pub fn phone_layout(&self) -> Option<PhoneLayout> {
        let phone = self.visual.phone?;
        let meta = self.viewport_limits();
        Some(phone.layout(meta.is_none(), meta.unwrap_or_default().layout))
    }

    /// A script can add, remove or rename the meta and immediately read back
    /// geometry. The cascade and CSSOM must agree before the UI's next turn.
    pub(crate) fn layout_viewport(&self) -> Viewport {
        self.phone_layout().map_or(self.viewport, |layout| layout.viewport)
    }

    /// What lies at the top edge of a zoomed screen or a fitted page
    /// whose reading text can change size when the phone turns.
    pub fn screen_anchor(&self) -> Option<ScreenAnchor> {
        if self.visual.zoomed.is_none() && !self.wide_viewport() {
            return None;
        }
        let (scale, x, y) = self.visual.state();
        let (x, y) = (x + self.viewport.width / scale / 2.0, y);
        let (node, rect) = self.block_node_at_viewport(x, y)?;
        let part = |at: f32, start: f32, size: f32| if size > 0.0 { ((at - start) / size).clamp(0.0, 1.0) } else { 0.0 };
        let (x, y) = (x + self.page_scroll.0, y + self.page_scroll.1);
        Some(ScreenAnchor { node, at: (part(x, rect.x, rect.w), part(y, rect.y, rect.h)) })
    }

    /// Show the same place again: moves the visual viewport and returns where
    /// the page has to scroll for the rest.
    pub fn show_anchor(&mut self, anchor: ScreenAnchor) -> Option<(f32, f32)> {
        let scale = self.visual.state().0;
        let (_, rect) = self.layout.box_in_document(&self.doc, anchor.node)?;
        let x = rect.x + rect.w * anchor.at.0 - self.viewport.width / scale / 2.0;
        let y = rect.y + rect.h * anchor.at.1;
        Some(self.show_from(x.max(0.0), y.max(0.0)))
    }

    /// Set the relative gesture scale during a layout resize, before the
    /// anchor and window resize event. The latter already notifies the
    /// visual viewport. Its scroll event waits for the UI's offset.
    pub fn refit_visual(&mut self, scale: f32, x: f32, y: f32) {
        if scale.is_finite() && scale >= 1.0 && x.is_finite() && y.is_finite() {
            self.visual.zoomed = (scale > 1.0).then_some((scale, x, y));
        }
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
        if self.viewport_meta.is_none() || page.frame_depth > 0 {
            return ZoomLimits::default();
        }
        page.viewport_limits().unwrap_or_default()
    }

    /// `innerWidth` and `innerHeight` of a viewport of this size: what the
    /// screen shows when the page is zoomed out as far as it goes.
    pub(crate) fn inner_size(&self, page: &Page, (w, h): (f32, f32)) -> (f32, f32) {
        if let Some(phone) = page.visual.phone.filter(|_| page.phone_layout().is_some_and(|v| v.zoom < 1.0)) {
            // The fitted screen includes the final partial CSS row. Use the
            // integer pixel ratio to avoid an extra row at an exact fit.
            let rows = u64::from(phone.height.max(1)) * PhoneViewport::WIDE as u64;
            return (w, rows.div_ceil(u64::from(phone.width.max(1))) as f32);
        }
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

/// A read of innerWidth after every DOM change must not walk the whole
/// document each time. The arena only appends nodes. Track meta elements
/// including detached ones, then check their attributes and tree membership.
#[derive(Clone, Debug)]
struct MetaCache {
    document: rabbithole_dom::DocumentWeak,
    epoch: Option<u64>,
    parser: Option<(NodeId, usize)>,
    seen: usize,
    metas: Vec<NodeId>,
    limits: Option<ZoomLimits>,
}

impl MetaCache {
    fn new(doc: &Document) -> Self {
        Self { document: doc.weak_identity(), epoch: None, parser: None, seen: 0, metas: Vec::new(), limits: None }
    }

    fn read(&mut self, page: &Page) -> Option<ZoomLimits> {
        let doc = &page.doc;
        let parser = if page.visual.phone.is_some() && page.script.load_script_runs { page.script.parser_waits_at } else { None };
        if !self.document.is_for(doc) || doc.node_count() < self.seen {
            *self = Self::new(doc);
        }
        if self.epoch == Some(doc.epoch()) && self.parser == parser {
            return self.limits;
        }
        self.metas.extend((self.seen..doc.node_count()).filter(|&n| doc.tag(n) == Some("meta")));
        self.seen = doc.node_count();
        self.epoch = Some(doc.epoch());
        self.parser = parser;
        // The tree is built ahead of blocking scripts. Nodes a script adds
        // itself are visible even when their ids follow the parser's stop.
        let visible = |&n: &NodeId| (parser.is_none() || !page.parser_not_at(n)) && viewport_tag(doc, n);
        let mut tags: Vec<_> = self.metas.iter().copied().filter(visible).collect();
        // Ordering by sibling chains is only cheap for a few candidates.
        self.limits = if tags.len() > 8 {
            from_tags(doc, doc.descendants(Document::ROOT).filter(visible))
        } else {
            doc.retain_descendants_in_order(Document::ROOT, &mut tags);
            from_tags(doc, tags.into_iter())
        };
        self.limits
    }
}

pub(crate) fn viewport_tag(doc: &Document, n: NodeId) -> bool {
    doc.element(n).is_some_and(|el| el.ns == Namespace::Html && el.tag == "meta"
        && el.attr("name").is_some_and(|name| name.eq_ignore_ascii_case("viewport")))
}

fn limits(doc: &Document) -> Option<ZoomLimits> {
    from_tags(doc, doc.descendants(Document::ROOT).filter(|&n| viewport_tag(doc, n)))
}

/// A viewport tag opts out of desktop layout even when empty. As before,
/// the last one with a content attribute supplies the pinch limits.
fn from_tags(doc: &Document, tags: impl Iterator<Item = NodeId>) -> Option<ZoomLimits> {
    let mut seen = false;
    let mut content = None;
    for n in tags {
        seen = true;
        content = doc.attr(n, "content").or(content);
    }
    seen.then(|| content.map_or_else(ZoomLimits::default, parse_limits))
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
