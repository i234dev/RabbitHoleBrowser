//! The visual viewport of a pinch zoom: the limits a document's
//! `<meta name="viewport">` sets for it, and what `window.visualViewport`
//! reports. The embedder owns the zoom itself; the layout viewport (media
//! queries, fixed boxes, `innerWidth`) does not change with it.

use std::cell::Cell;

use rabbithole_dom::{Document, Namespace};

use crate::scripting::ScriptOutcome;
use crate::{Engine, Page};

/// The largest scale a document without limits can be pinched to.
const DEFAULT_MAX_SCALE: f32 = 5.0;

/// Visual viewport state kept per page.
#[derive(Debug, Clone, Default)]
pub(crate) struct VisualState {
    /// Scale and offset (CSS px inside the layout viewport), when they are
    /// not 1, 0, 0.
    zoomed: Option<(f32, f32, f32)>,
    /// The maximum scale, at the document mutation count it was read at.
    max_scale: Cell<Option<(u64, f32)>>,
}

impl VisualState {
    pub(crate) fn state(&self) -> (f32, f32, f32) {
        self.zoomed.unwrap_or((1.0, 0.0, 0.0))
    }
}

impl Engine {
    /// The largest pinch zoom scale the document allows (1: none). Only the
    /// top document's `<meta name="viewport">` matters, not its frames'.
    /// Cheap to call on every turn: the document is read again only after it
    /// changed.
    pub fn pinch_zoom_max(&self, page: &Page) -> f32 {
        let epoch = page.doc.epoch();
        if let Some((_, max)) = page.visual.max_scale.get().filter(|&(at, _)| at == epoch) {
            return max;
        }
        let max = max_scale(&page.doc);
        page.visual.max_scale.set(Some((epoch, max)));
        max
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
        let (old_scale, old_x, old_y) = page.visual.state();
        page.visual.zoomed = Some((scale, x, y)).filter(|&v| v != (1.0, 0.0, 0.0));
        // Internal events, like `rh-mediachange`: the bootstrap turns them
        // into the events of `visualViewport`.
        if scale != old_scale {
            out.merge(self.dispatch_window_event(page, "rh-visualresize"));
        }
        if (x, y) != (old_x, old_y) {
            out.merge(self.dispatch_window_event(page, "rh-visualscroll"));
        }
        out
    }
}

/// The maximum scale of the last `<meta name="viewport" content>`.
fn max_scale(doc: &Document) -> f32 {
    let content = doc.descendants(Document::ROOT).filter_map(|node| {
        let element = doc.element(node)?;
        let viewport = element.ns == Namespace::Html && element.tag == "meta"
            && element.attr("name").is_some_and(|name| name.eq_ignore_ascii_case("viewport"));
        if viewport { element.attr("content") } else { None }
    }).last();
    content.map_or(DEFAULT_MAX_SCALE, parse_max_scale)
}

/// The maximum scale a viewport meta's `content` allows, read as Chrome does.
fn parse_max_scale(content: &str) -> f32 {
    let separator = |c: char| c.is_ascii_whitespace() || matches!(c, '=' | ',' | ';' | '\0');
    let (mut maximum, mut minimum, mut scalable) = (None, None, true);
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
    if !scalable {
        return 1.0;
    }
    // A minimum above the maximum raises it. The zoom never ends below 1,
    // the width the page is laid out at.
    let mut max = maximum.unwrap_or(DEFAULT_MAX_SCALE);
    if let Some(minimum) = minimum {
        max = max.max(minimum);
    }
    max.max(1.0)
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
