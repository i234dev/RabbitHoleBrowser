//! Keyboard scrolling: the default action of the arrow keys, Page Up /
//! Page Down, Space / Shift+Space and Home / End when `keydown` was not
//! canceled. Like browsers, the keys scroll the "scroll target": the
//! focused element, else the element last pressed with the pointer, and
//! its chain of ancestor scroll containers. A container that cannot move
//! further in that direction passes the scroll on to the next one, unless
//! its `overscroll-behavior` on that axis is `contain` or `none`; the
//! viewport comes last. `scroll-behavior: smooth` animates the scroll.

use crate::{Engine, Modifiers, Page, ScriptOutcome};
use rabbithole_dom::{Document, NodeId};
use rabbithole_style::Overscroll;

/// Distance of one arrow-key step (CSS px).
pub const LINE_STEP: f32 = 40.0;
/// Duration of a smooth keyboard scroll (ms).
const SMOOTH_MS: f64 = 150.0;

/// What a key asks to scroll.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    /// Arrow keys: a line on one axis (`vertical`), `sign` ±1.
    Line { vertical: bool, sign: f32 },
    /// Page keys and Space: the visible height less one line.
    Page { sign: f32 },
    /// Home / End.
    Edge { end: bool },
}

impl Step {
    fn vertical(self) -> bool {
        !matches!(self, Step::Line { vertical: false, .. })
    }

    /// Target offset on the step's axis for a scroller at `offset` with
    /// `max` scroll range and `client` visible size on that axis.
    fn target(self, offset: f32, max: f32, client: f32) -> f32 {
        let to = match self {
            Step::Line { sign, .. } => offset + sign * LINE_STEP,
            Step::Page { sign } => offset + sign * (client - LINE_STEP).max(LINE_STEP),
            Step::Edge { end } => if end { max } else { 0.0 },
        };
        to.clamp(0.0, max.max(0.0))
    }
}

/// A smooth scroll in progress (`node` None: the viewport).
#[derive(Debug, Clone)]
pub(crate) struct ScrollAnimation {
    node: Option<NodeId>,
    from: (f32, f32),
    to: (f32, f32),
    start: f64,
}

fn step_for(key: &str, m: Modifiers) -> Option<Step> {
    if m.ctrl || m.alt || m.meta {
        return None;
    }
    let step = match key {
        " " | "Spacebar" => Step::Page { sign: if m.shift { -1.0 } else { 1.0 } },
        // Shift+arrows extend selections; Shift+page keys still scroll.
        _ if m.shift && key.starts_with("Arrow") => return None,
        "ArrowDown" | "Down" => Step::Line { vertical: true, sign: 1.0 },
        "ArrowUp" | "Up" => Step::Line { vertical: true, sign: -1.0 },
        "ArrowRight" | "Right" => Step::Line { vertical: false, sign: 1.0 },
        "ArrowLeft" | "Left" => Step::Line { vertical: false, sign: -1.0 },
        "PageDown" => Step::Page { sign: 1.0 },
        "PageUp" => Step::Page { sign: -1.0 },
        "Home" => Step::Edge { end: false },
        "End" => Step::Edge { end: true },
        _ => return None,
    };
    Some(step)
}

/// Does the focused element use `key` itself (text editing, form
/// controls, activation of buttons by Space)?
fn focus_takes_key(doc: &Document, focused: NodeId, key: &str) -> bool {
    if doc.editing_host(focused).is_some() {
        return true;
    }
    match doc.element(focused).map(|e| e.tag.as_str()) {
        Some("input" | "textarea" | "select") => true,
        Some("button" | "summary") => key == " " || key == "Spacebar",
        _ => false,
    }
}

impl Engine {
    /// The scrolling default action of a key press whose `keydown` was not
    /// canceled. Returns whether something scrolled (or started a smooth
    /// scroll); inner scrollers fire `scroll` / `scrollend` here, a
    /// viewport scroll is requested from the embedder like a script
    /// scroll (`ScriptOutcome::scroll_to`).
    pub fn keyboard_scroll(&self, page: &mut Page, key: &str, m: Modifiers) -> (bool, ScriptOutcome) {
        let Some(step) = step_for(key, m) else { return (false, ScriptOutcome::default()) };
        if page.state.focused.is_some_and(|f| focus_takes_key(&page.doc, f, key)) {
            return (false, ScriptOutcome::default());
        }
        self.flush_display_list(page);
        let html = page.doc.html_element();
        let body = page.doc.body();
        let start = page
            .state
            .focused
            .filter(|&f| Some(f) != html && Some(f) != body)
            .or(page.pointer.scroll_target)
            .filter(|&n| page.doc.is_connected(n));
        let vertical = step.vertical();
        let mut cur = start;
        while let Some(n) = cur {
            cur = page.doc.flat_parent(n);
            if Some(n) == html || Some(n) == body {
                break;
            }
            let Some(b) = page.layout.box_of(&page.doc, n) else { continue };
            // Only a container that scrolls on the key's axis takes part:
            // one clipping that axis neither scrolls nor stops the chain
            // there, whatever its overscroll-behavior.
            use rabbithole_style::Overflow::{Auto, Scroll};
            let axis_overflow = if vertical { b.style.overflow_y } else { b.style.overflow_x };
            if !b.scroll_container || !matches!(axis_overflow, Auto | Scroll) {
                continue;
            }
            let overscroll = if vertical { b.style.overscroll_y } else { b.style.overscroll_x };
            let smooth = b.style.scroll_smooth;
            let client = b.padding_rect();
            let Some((offset, size)) = self.element_scroll(page, n) else { continue };
            // Repeated presses during a smooth scroll continue from where
            // it is heading.
            let offset = page.scroll_animations.iter().find(|a| a.node == Some(n)).map_or(offset, |a| a.to);
            let (max_x, max_y) = ((size.0 - client.w).max(0.0), (size.1 - client.h).max(0.0));
            let to = if vertical { (offset.0, step.target(offset.1, max_y, client.h)) } else { (step.target(offset.0, max_x, client.w), offset.1) };
            if (to.0 - offset.0).abs() >= 0.5 || (to.1 - offset.1).abs() >= 0.5 {
                let out = self.scroll_to_by_key(page, Some(n), to, smooth);
                return (true, out);
            }
            if overscroll != Overscroll::Auto {
                // `contain` / `none`: the chain stops at this container.
                return (false, ScriptOutcome::default());
            }
        }
        // The viewport.
        let vp = page.viewport;
        let offset = page.scroll_animations.iter().find(|a| a.node.is_none()).map_or(page.page_scroll, |a| a.to);
        let (max_x, max_y) = ((page.content_width() - vp.width).max(0.0), (page.content_height() - vp.height).max(0.0));
        let to = if vertical { (offset.0, step.target(offset.1, max_y, vp.height)) } else { (step.target(offset.0, max_x, vp.width), offset.1) };
        if (to.0 - offset.0).abs() < 0.5 && (to.1 - offset.1).abs() < 0.5 {
            return (false, ScriptOutcome::default());
        }
        let smooth = html.and_then(|h| page.styles.get(h)).is_some_and(|s| s.scroll_smooth);
        (true, self.scroll_to_by_key(page, None, to, smooth))
    }

    /// Scroll `node` (None: the viewport) to `to`, at once or smoothly.
    fn scroll_to_by_key(&self, page: &mut Page, node: Option<NodeId>, to: (f32, f32), smooth: bool) -> ScriptOutcome {
        let now = self.start.elapsed().as_secs_f64() * 1000.0;
        page.scroll_animations.retain(|a| a.node != node);
        if smooth {
            let from = match node {
                Some(n) => self.element_scroll(page, n).map_or((0.0, 0.0), |s| s.0),
                None => page.page_scroll,
            };
            page.scroll_animations.push(ScrollAnimation { node, from, to, start: now });
            return self.advance_scroll_animations(page);
        }
        let mut out = self.set_scroll_position(page, node, to);
        out.merge(self.fire_scrollend(page, node));
        out
    }

    /// Apply one scroll position and fire what follows from it: `scroll`
    /// at an element now, the window's `scroll` at the next tick, and the
    /// embedder's `scroll_to` for the viewport.
    pub(crate) fn set_scroll_position(&self, page: &mut Page, node: Option<NodeId>, to: (f32, f32)) -> ScriptOutcome {
        match node {
            Some(n) => {
                if !self.set_element_scroll(page, n, to.0, to.1) {
                    return ScriptOutcome::default();
                }
                let mut out = self.dispatch_event(page, n, "scroll", crate::scripting::plain_init(false));
                out.relayout = true;
                out
            }
            None => {
                if page.page_scroll != to {
                    page.script.scroll_event_pending = true;
                }
                self.set_page_scroll(page, to.0, to.1);
                page.requested_scroll = Some(to);
                ScriptOutcome { scroll_to: Some(to), relayout: true, ..Default::default() }
            }
        }
    }

    pub(crate) fn fire_scrollend(&self, page: &mut Page, node: Option<NodeId>) -> ScriptOutcome {
        match node {
            Some(n) => self.dispatch_event(page, n, "scrollend", crate::scripting::plain_init(false)),
            // The document's `scrollend` bubbles to the window.
            None => self.dispatch_event(page, Document::ROOT, "scrollend", crate::scripting::plain_init(true)),
        }
    }

    /// Advance the smooth keyboard scrolls (from `tick`).
    pub(crate) fn advance_scroll_animations(&self, page: &mut Page) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        if page.scroll_animations.is_empty() {
            return out;
        }
        let now = self.start.elapsed().as_secs_f64() * 1000.0;
        let anims = std::mem::take(&mut page.scroll_animations);
        let mut keep = Vec::new();
        for a in anims {
            let t = ((now - a.start) / SMOOTH_MS).clamp(0.0, 1.0) as f32;
            // Ease out (cubic).
            let e = 1.0 - (1.0 - t).powi(3);
            let pos = (a.from.0 + (a.to.0 - a.from.0) * e, a.from.1 + (a.to.1 - a.from.1) * e);
            let pos = if t >= 1.0 { a.to } else { pos };
            out.merge(self.set_scroll_position(page, a.node, pos));
            if t >= 1.0 {
                out.merge(self.fire_scrollend(page, a.node));
            } else {
                keep.push(a);
            }
        }
        // Scrolls started by event listeners meanwhile come after these.
        keep.append(&mut page.scroll_animations);
        page.scroll_animations = keep;
        page.scroll_animation_due = now + 16.0;
        out
    }
}

impl Page {
    /// Would keyboard scrolling start in an inner scroll container (the
    /// last pressed element is inside one)? Embedders that scroll the
    /// viewport themselves for speed must then let the page handle keys.
    pub fn keyboard_scroll_target_is_inner(&self) -> bool {
        let html = self.doc.html_element();
        let body = self.doc.body();
        let mut cur = self.pointer.scroll_target.filter(|&n| self.doc.is_connected(n));
        while let Some(n) = cur {
            if Some(n) == html || Some(n) == body {
                return false;
            }
            if self.layout.box_of(&self.doc, n).is_some_and(|b| b.user_scrollable()) {
                return true;
            }
            cur = self.doc.flat_parent(n);
        }
        false
    }
}
