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
    /// `limit` signed end offset and `client` visible size on that axis.
    fn target(self, offset: f32, limit: f32, client: f32) -> f32 {
        let to = match self {
            Step::Line { sign, .. } => offset + sign * LINE_STEP,
            Step::Page { sign } => offset + sign * (client - LINE_STEP).max(LINE_STEP),
            Step::Edge { end } => if end { limit } else { 0.0 },
        };
        rabbithole_layout::tree::clamp_scroll(to, limit)
    }
}

/// Keep a smooth scroll's intent through to its last frame.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ScrollTarget {
    Viewport { relative: bool },
    /// `placed`: the end is a snap position already, and the steps on the way
    /// to it do not snap.
    Element { node: NodeId, relative: bool, placed: bool },
}

impl ScrollTarget {
    fn node(self) -> Option<NodeId> {
        match self {
            Self::Viewport { .. } => None,
            Self::Element { node, .. } => Some(node),
        }
    }
}

/// Timing of a smooth scroll.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Ease {
    /// Key presses: a short ease-out.
    OutCubic,
    /// Script scrolls: ease in and out, as browsers animate them.
    InOutCubic,
}

impl Ease {
    fn at(self, t: f32) -> f32 {
        match self {
            Ease::OutCubic => 1.0 - (1.0 - t).powi(3),
            Ease::InOutCubic if t < 0.5 => 4.0 * t * t * t,
            Ease::InOutCubic => 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0,
        }
    }
}

/// The position a script scroll aims at: an offset a hair away from a whole
/// pixel (layout float noise) is that pixel, so it is reached exactly.
pub(crate) fn snap_to_layout_units(p: (f32, f32)) -> (f32, f32) {
    let q = |v: f32| if (v - v.round()).abs() < 0.001 { v.round() } else { v };
    (q(p.0), q(p.1))
}

/// The closest 64th of a pixel.
fn to_layout_unit(v: f32) -> f32 {
    (v * 64.0).round() / 64.0
}

/// Duration of a smooth script scroll over `distance` CSS px: it grows with
/// the square root of the distance, between 120 and 300 ms.
fn script_scroll_ms(distance: f32) -> f64 {
    (f64::from(distance).sqrt() * 8.0).clamp(120.0, 300.0)
}

#[derive(Debug, Clone)]
pub(crate) struct ScrollAnimation {
    target: ScrollTarget,
    from: (f32, f32),
    to: (f32, f32),
    start: f64,
    duration: f64,
    ease: Ease,
    /// The position this animation set last: a different one means that
    /// something else (the user, the embedder) moved the scroller, which
    /// ends the animation.
    last: Option<(f32, f32)>,
    /// Identifies this scroll to the promise a script holds for it.
    serial: u64,
}

impl Page {
    /// Where a running smooth scroll of the viewport ends.
    pub(crate) fn viewport_destination(&self) -> Option<(f32, f32)> {
        self.scroll_animations.iter().chain(self.scroll_in_flight.iter()).find(|a| a.target.node().is_none()).map(|a| a.to)
    }

    /// Where a running smooth scroll of an element ends.
    pub(crate) fn scroll_destination(&self, node: NodeId) -> Option<(f32, f32)> {
        self.scroll_animations.iter().chain(self.scroll_in_flight.iter()).find(|a| a.target.node() == Some(node)).map(|a| a.to)
    }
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
    if doc.editing_host(focused).is_some() || matches!(doc.tag(focused), Some("input" | "textarea")) && crate::pointer::is_text_entry(doc, focused) {
        // (Those that the caret has no use for any more: see `caret_keys`.)
        return !matches!(key, "ArrowUp" | "Up" | "ArrowDown" | "Down" | "PageUp" | "PageDown");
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
            let Some((b, client, axes)) = page.layout.scrollport(&page.doc, n) else { continue };
            // Only a container that scrolls on the key's axis takes part:
            // one clipping that axis neither scrolls nor stops the chain
            // there, whatever its overscroll-behavior.
            let (can_x, can_y) = axes.pair(b.user_scroll_axes());
            if !(if vertical { can_y } else { can_x }) {
                continue;
            }
            let overscroll = if vertical { b.style.overscroll_y } else { b.style.overscroll_x };
            let smooth = b.style.scroll_smooth;
            let Some((offset, size)) = self.element_scroll(page, n) else { continue };
            // Repeated presses during a smooth scroll continue from where
            // it is heading.
            let offset = page.scroll_animations.iter().find(|a| a.target.node() == Some(n)).map_or(offset, |a| a.to);
            let (max_x, max_y) = axes.to_physical(b.scroll_end(axes.pair(size)));
            let to = if vertical { (offset.0, step.target(offset.1, max_y, client.h)) } else { (step.target(offset.0, max_x, client.w), offset.1) };
            if (to.0 - offset.0).abs() >= 0.5 || (to.1 - offset.1).abs() >= 0.5 {
                let target = ScrollTarget::Element { node: n, relative: !matches!(step, Step::Edge { .. }), placed: false };
                let out = self.scroll_to_by_key(page, target, to, smooth);
                return (true, out);
            }
            if overscroll != Overscroll::Auto {
                // `contain` / `none`: the chain stops at this container.
                return (false, ScriptOutcome::default());
            }
        }
        // The viewport.
        let vp = page.viewport;
        let offset = page.scroll_animations.iter().find(|a| a.target.node().is_none()).map_or(page.page_scroll, |a| a.to);
        let (max_x, max_y) = page.viewport_scroll_end();
        let to = if vertical { (offset.0, step.target(offset.1, max_y, vp.height)) } else { (step.target(offset.0, max_x, vp.width), offset.1) };
        if (to.0 - offset.0).abs() < 0.5 && (to.1 - offset.1).abs() < 0.5 {
            return (false, ScriptOutcome::default());
        }
        let smooth = html.and_then(|h| page.styles.get(h)).is_some_and(|s| s.scroll_smooth);
        let target = ScrollTarget::Viewport { relative: !matches!(step, Step::Edge { .. }) };
        (true, self.scroll_to_by_key(page, target, to, smooth))
    }

    /// Scroll the target to `to`, at once or smoothly.
    fn scroll_to_by_key(&self, page: &mut Page, target: ScrollTarget, to: (f32, f32), smooth: bool) -> ScriptOutcome {
        let node = target.node();
        let now = self.start.elapsed().as_secs_f64() * 1000.0;
        page.scroll_animations.retain(|a| a.target.node() != node);
        page.user_scrolls.replaced(node);
        if smooth {
            let from = match node {
                Some(n) => self.element_scroll(page, n).map_or((0.0, 0.0), |s| s.0),
                None => page.page_scroll,
            };
            let serial = page.next_scroll_serial();
            page.scroll_animations.push(ScrollAnimation { target, from, to, start: now, duration: SMOOTH_MS, ease: Ease::OutCubic, last: None, serial });
            return self.advance_scroll_animations(page);
        }
        let mut out = self.set_scroll_position(page, target, to);
        out.merge(self.end_scroll(page, node));
        out
    }

    /// Apply one scroll position and fire what follows from it: `scroll`
    /// at an element now, the window's `scroll` at the next tick, and the
    /// embedder's `scroll_to` for the viewport.
    pub(crate) fn set_scroll_position(&self, page: &mut Page, target: ScrollTarget, to: (f32, f32)) -> ScriptOutcome {
        match target {
            ScrollTarget::Element { node: n, relative, placed } => {
                if !self.set_element_scroll_with_intent(page, n, to.0, to.1, relative, !placed) {
                    return ScriptOutcome::default();
                }
                let mut out = self.dispatch_event(page, n, "scroll", rabbithole_script::EventInit::simple(false, false));
                out.relayout = true;
                out
            }
            ScrollTarget::Viewport { relative } => {
                let from = page.page_scroll;
                if from != to {
                    page.script.scroll_event_pending = true;
                }
                self.set_page_scroll(page, to.0, to.1);
                if relative {
                    self.viewport_scroll_motion(page, from);
                }
                page.requested_scroll = Some(to);
                ScriptOutcome { scroll_to: Some(to), relayout: true, ..Default::default() }
            }
        }
    }

    /// A scroll of `node` (`None` = the viewport) is over: the snap events it
    /// queued come before its `scrollend`.
    pub(crate) fn end_scroll(&self, page: &mut Page, node: Option<NodeId>) -> ScriptOutcome {
        let mut out = if page.snap_changes.is_empty() { ScriptOutcome::default() } else { self.fire_snap_events(page) };
        if node.is_none_or(|n| page.doc.is_connected(n)) {
            out.merge(self.fire_scrollend(page, node));
        }
        out
    }

    /// Glide from where the user left a scroller to a snap position (both in
    /// layout axes for an element).
    pub(crate) fn animate_to_snap(&self, page: &mut Page, node: Option<NodeId>, from: (f32, f32), to: (f32, f32)) {
        let to = snap_to_layout_units(to);
        match node {
            None => self.start_script_animation(page, ScrollTarget::Viewport { relative: true }, from, to),
            Some(node) => {
                let Some((_, _, axes)) = page.layout.scrollport(&page.doc, node) else { return };
                let (from, to) = (axes.to_physical(from), axes.to_physical(to));
                self.start_script_animation(page, ScrollTarget::Element { node, relative: true, placed: true }, from, to);
            }
        }
    }

    fn fire_scrollend(&self, page: &mut Page, node: Option<NodeId>) -> ScriptOutcome {
        match node {
            Some(n) => self.dispatch_event(page, n, "scrollend", rabbithole_script::EventInit::simple(false, false)),
            // The document's `scrollend` bubbles to the window.
            None => self.dispatch_event(page, Document::ROOT, "scrollend", crate::scripting::plain_init(true)),
        }
    }

    /// Stop the smooth scroll of `node` (`None` = the viewport): a new
    /// scroll of that box replaces it (CSSOM View "perform a scroll").
    pub(crate) fn cancel_scroll_animation(&self, page: &mut Page, node: Option<NodeId>) {
        page.scroll_animations.retain(|a| a.target.node() != node);
        page.user_scrolls.replaced(node);
        if page.scroll_cancelled.len() > 64 {
            page.scroll_cancelled.clear();
        }
        page.scroll_cancelled.push(node);
    }

    /// Does a script scroll of `node` (`None` = the viewport) animate? Per
    /// the behavior the script asked for; `auto` follows `scroll-behavior`
    /// of the scrolling box (the root element's for the viewport).
    fn script_scroll_is_smooth(&self, page: &Page, node: Option<NodeId>) -> bool {
        match page.script_scroll_behavior {
            rabbithole_script::ScrollBehavior::Instant => false,
            rabbithole_script::ScrollBehavior::Smooth => true,
            rabbithole_script::ScrollBehavior::Auto => {
                let n = node.or_else(|| page.doc.html_element());
                n.and_then(|n| page.styles.get(n)).is_some_and(|s| s.scroll_smooth)
            }
        }
    }

    /// A script scrolls the viewport to `to` (already clamped and snapped).
    /// Returns whether it was handled as a smooth scroll.
    pub(crate) fn script_viewport_scroll(&self, page: &mut Page, to: (f32, f32), relative: bool) -> bool {
        let smooth = self.script_scroll_is_smooth(page, None);
        let to = if smooth { snap_to_layout_units(to) } else { to };
        // A smooth scroll to where the running one is heading goes on.
        if smooth {
            if let Some(a) = page.scroll_animations.iter().chain(page.scroll_in_flight.iter()).find(|a| a.target.node().is_none() && a.to == to) {
                page.scroll_joined.push(a.serial);
                return true;
            }
        }
        self.cancel_scroll_animation(page, None);
        if !smooth {
            return false;
        }
        let from = page.page_scroll;
        if from != to {
            self.start_script_animation(page, ScrollTarget::Viewport { relative }, from, to);
        }
        true
    }

    /// A script scrolls an element's scroll container to `(x, y)` (physical
    /// axes, unclamped). Returns whether it was handled as a smooth scroll
    /// (nothing moves yet), when it is not the caller scrolls at once.
    pub(crate) fn script_element_scroll(&self, page: &mut Page, node: NodeId, x: f32, y: f32) -> bool {
        let smooth = self.script_scroll_is_smooth(page, Some(node));
        let Some((b, _, _)) = page.layout.scrollport(&page.doc, node) else {
            self.cancel_scroll_animation(page, Some(node));
            return false;
        };
        if !smooth || !b.scroll_container {
            self.cancel_scroll_animation(page, Some(node));
            return false;
        }
        let Some((b, _, axes)) = page.layout.scrollport(&page.doc, node) else { return false };
        let (x, y) = axes.to_layout((x, y));
        let area = super::scrolling_area(b);
        let end = b.scroll_end((b.scroll_width.max(area.0), b.scroll_height.max(area.1)));
        let to = (rabbithole_layout::tree::clamp_scroll(x, end.0), rabbithole_layout::tree::clamp_scroll(y, end.1));
        let current = b.scroll_offset;
        let from_snap = page.scroll_by.then_some(current);
        let to = snap_to_layout_units(self.snap_position(page, Some(node), to, from_snap));
        let physical_to = {
            let Some((_, _, axes)) = page.layout.scrollport(&page.doc, node) else { return false };
            axes.to_physical(to)
        };
        // A smooth scroll to where the running one is heading goes on.
        if let Some(a) = page.scroll_animations.iter().chain(page.scroll_in_flight.iter()).find(|a| a.target.node() == Some(node) && a.to == physical_to) {
            page.scroll_joined.push(a.serial);
            return true;
        }
        self.cancel_scroll_animation(page, Some(node));
        if to != current {
            let relative = page.scroll_by;
            let Some((b, _, axes)) = page.layout.scrollport(&page.doc, node) else { return false };
            let (from, to) = (axes.to_physical(b.scroll_offset), axes.to_physical(to));
            self.start_script_animation(page, ScrollTarget::Element { node, relative, placed: true }, from, to);
        }
        true
    }

    fn start_script_animation(&self, page: &mut Page, target: ScrollTarget, from: (f32, f32), to: (f32, f32)) {
        let now = self.start.elapsed().as_secs_f64() * 1000.0;
        let distance = (to.0 - from.0).hypot(to.1 - from.1);
        let animation = ScrollAnimation {
            target,
            from,
            to,
            start: now,
            duration: script_scroll_ms(distance),
            ease: Ease::InOutCubic,
            last: Some(from),
            serial: page.next_scroll_serial(),
        };
        if page.scroll_preview.is_some() {
            self.place_scroll(page, target, to);
            if let Some(preview) = page.scroll_preview.as_mut() {
                preview.push(animation);
            }
            return;
        }
        page.scroll_animations.push(animation);
        page.scroll_animation_due = now;
    }

    /// Move a scroller without events (the layout follows).
    fn place_scroll(&self, page: &mut Page, target: ScrollTarget, to: (f32, f32)) {
        match target {
            ScrollTarget::Element { node, relative, placed } => {
                self.set_element_scroll_with_intent(page, node, to.0, to.1, relative, !placed);
            }
            ScrollTarget::Viewport { .. } => self.set_page_scroll(page, to.0, to.1),
        }
    }

    /// End of a `scrollIntoView`: the scrollers go back to where they were
    /// and start their smooth scrolls.
    pub(crate) fn end_scroll_preview(&self, page: &mut Page) {
        let Some(preview) = page.scroll_preview.take() else { return };
        let now = self.start.elapsed().as_secs_f64() * 1000.0;
        for mut a in preview.into_iter().rev() {
            self.place_scroll(page, a.target, a.from);
            a.start = now;
            page.scroll_animations.push(a);
        }
        if !page.scroll_animations.is_empty() {
            page.scroll_animation_due = now;
        }
    }

    /// Advance the smooth scrolls (from `tick`).
    pub(crate) fn advance_scroll_animations(&self, page: &mut Page) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        if page.scroll_animations.is_empty() {
            return out;
        }
        let now = self.start.elapsed().as_secs_f64() * 1000.0;
        let anims = std::mem::take(&mut page.scroll_animations);
        // Listeners run below still see these as running.
        page.scroll_in_flight = anims.clone();
        let mut keep = Vec::new();
        for mut a in anims {
            // Moved by someone else since the last frame: that scroll wins.
            let current = match a.target.node() {
                Some(n) => self.element_scroll(page, n).map(|s| s.0),
                None => Some(page.page_scroll),
            };
            if let (Some(last), Some(cur)) = (a.last, current) {
                if (cur.0 - last.0).abs() > 1.0 || (cur.1 - last.1).abs() > 1.0 {
                    continue;
                }
            }
            let t = ((now - a.start) / a.duration).clamp(0.0, 1.0) as f32;
            let e = a.ease.at(t);
            let pos = (a.from.0 + (a.to.0 - a.from.0) * e, a.from.1 + (a.to.1 - a.from.1) * e);
            // (Whole layout units: moving the contents step by step must not
            // pile up rounding errors.)
            let mut pos = if t >= 1.0 { a.to } else { (to_layout_unit(pos.0), to_layout_unit(pos.1)) };
            if t >= 1.0 {
                if let Some(i) = page.snap_held.iter().position(|n| *n == a.target.node()) {
                    page.snap_held.swap_remove(i);
                    match &mut a.target {
                        ScrollTarget::Element { placed, .. } => *placed = false,
                        ScrollTarget::Viewport { .. } => pos = self.snap_position(page, None, pos, None),
                    }
                }
            }
            page.scroll_cancelled.clear();
            out.merge(self.set_scroll_position(page, a.target, pos));
            if t >= 1.0 {
                if page.scroll_done.len() > 64 {
                    page.scroll_done.remove(0);
                }
                page.scroll_done.push(a.serial);
            }
            // A listener started another scroll of this box meanwhile: it
            // replaces this one.
            if page.scroll_cancelled.contains(&a.target.node()) || page.scroll_animations.iter().any(|n| n.target.node() == a.target.node()) {
                continue;
            }
            a.last = match a.target.node() {
                Some(n) => self.element_scroll(page, n).map(|s| s.0),
                None => Some(page.page_scroll),
            };
            if t >= 1.0 {
                out.merge(self.end_scroll(page, a.target.node()));
            } else {
                keep.push(a);
            }
        }
        // Scrolls started by event listeners meanwhile come after these.
        page.scroll_in_flight.clear();
        keep.append(&mut page.scroll_animations);
        page.scroll_animations = keep;
        page.scroll_animation_due = now + 16.0;
        self.release_snap(page);
        out
    }

    /// A scroll that ended early, or without a snap position to go to,
    /// leaves the snapping it held back.
    pub(crate) fn release_snap(&self, page: &mut Page) {
        if page.snap_held.iter().any(|&n| !page.scrolling(n)) {
            let held = std::mem::take(&mut page.snap_held);
            page.snap_held = held.into_iter().filter(|&n| page.scrolling(n)).collect();
            page.snap_layouts = !0;
            self.resnap_after_layout(page);
        }
    }
}

impl Page {
    /// Whether a smooth scroll or a scroll by the user of `node` (`None` =
    /// the viewport) goes on.
    fn scrolling(&self, node: Option<NodeId>) -> bool {
        self.user_scrolls.moves(node) || self.scroll_animations.iter().chain(&self.scroll_in_flight).any(|a| a.target.node() == node)
    }

    /// Whether `node` is scrolling. If so, snapping it after a layout change
    /// waits until that ends.
    pub(crate) fn hold_snap(&mut self, node: Option<NodeId>) -> bool {
        let running = self.scrolling(node);
        if running && !self.snap_held.contains(&node) {
            self.snap_held.push(node);
        }
        running
    }

    fn next_scroll_serial(&mut self) -> u64 {
        self.scroll_serial += 1;
        self.scroll_serial
    }

    /// Start collecting the smooth scrolls of one scroll method call.
    pub(crate) fn mark_scrolls(&mut self) -> u64 {
        self.scroll_joined.clear();
        self.scroll_serial
    }

    /// The smooth scrolls started (or joined) since [`Page::mark_scrolls`].
    pub(crate) fn scrolls_since(&self, mark: u64) -> Vec<u64> {
        let started = self.scroll_animations.iter().filter(|a| a.serial > mark).map(|a| a.serial);
        started.chain(self.scroll_joined.iter().copied()).collect()
    }

    /// `None` while the smooth scroll `serial` runs; then whether another
    /// scroll interrupted it (CSSOM View "perform a scroll").
    pub(crate) fn scroll_outcome(&self, serial: u64) -> Option<bool> {
        let running = self.scroll_animations.iter().chain(self.scroll_in_flight.iter()).chain(self.scroll_preview.iter().flatten()).any(|a| a.serial == serial);
        let done = self.scroll_done.contains(&serial);
        (done || !running).then_some(!done)
    }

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
