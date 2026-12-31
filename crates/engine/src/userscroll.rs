//! Scrolls by the user (wheel, finger, scrollbar).
//!
//! * What a step moves: from the element painted topmost under the point,
//!   the one a press there goes to, the scrollers along its containing
//!   blocks, then its document, and on around the frame it is in. The first
//!   that can go further takes the step, unless `overscroll-behavior` keeps
//!   it inside before (CSS Overscroll Behavior 1 §3).
//! * The end: the scroller settles on a snap position (CSS Scroll Snap 1
//!   §5) and fires one `scrollend` (CSSOM View §13.4).

use rabbithole_dom::NodeId;
use rabbithole_layout::tree::{clamp_scroll, ScrollInfo};
use rabbithole_style::{Display, Overflow, Overscroll, Position};

use crate::scripting::ScriptOutcome;
use crate::{Engine, Page};

/// How long a scroller stays still before a scroll without a known end (the
/// steps of a wheel or a touchpad) counts as finished.
const QUIET_MS: f64 = 100.0;

/// Steps of the wheel at one point further apart than this are different
/// scrolls: what is under it is looked for again.
const WHEEL_GAP_MS: f64 = 500.0;

/// What drives a user's scroll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollInput {
    Wheel,
    /// A finger, and the flick it ends with. Every step is given at the point
    /// where the finger went down.
    Touch,
}

/// Where a step of the user's scroll went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollStep {
    /// It moved something: this element of the page itself, or something in
    /// the document of one of its frames.
    Moved(Option<NodeId>),
    /// Nothing moved, and `overscroll-behavior` keeps it from the page.
    Kept,
    /// Nothing around the point could take it: it is for the page.
    Free,
}

/// The element the steps of one scroll start from. It is looked for once, so
/// what the scroll brings under the point does not take over.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ScrollFrom {
    node: NodeId,
    point: (f32, f32),
    input: ScrollInput,
    at: f64,
}

/// A scroller the user moved and that has not settled yet.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UserScroll {
    /// `None`: the viewport.
    node: Option<NodeId>,
    /// The offset before the first step (in layout axes for an element).
    from: (f32, f32),
    /// Time of the last step.
    at: f64,
}

/// The user scrolls of a page.
#[derive(Debug, Default)]
pub(crate) struct UserScrolls {
    list: Vec<UserScroll>,
    /// A finger, a scrollbar grab or a fling still drives the scroll.
    held: bool,
}

impl UserScrolls {
    /// When the scrolls that nothing holds settle.
    pub(crate) fn due(&self) -> Option<f64> {
        if self.held {
            return None;
        }
        self.list.iter().map(|s| s.at + QUIET_MS).min_by(f64::total_cmp)
    }

    /// Whether the user's scroll of this scroller has not settled yet.
    pub(crate) fn moves(&self, node: Option<NodeId>) -> bool {
        self.list.iter().any(|s| s.node == node)
    }

    /// Another scroll of this scroller, with an end of its own, replaces
    /// the user's.
    pub(crate) fn replaced(&mut self, node: Option<NodeId>) {
        if !self.list.is_empty() {
            self.list.retain(|s| s.node != node);
        }
    }
}

fn keeps(overscroll: (Overscroll, Overscroll), dx: f32, dy: f32) -> bool {
    (dx != 0.0 && overscroll.0 != Overscroll::Auto) || (dy != 0.0 && overscroll.1 != Overscroll::Auto)
}

impl Page {
    /// The scrollers a user's scroll that starts on `node` goes through, the
    /// innermost first: those along its containing blocks, so a box
    /// positioned out of a scroller does not move it. Left out are those the
    /// user cannot scroll along any of `axes`; the page itself is not one.
    pub(crate) fn scroll_chain<'a>(&'a self, node: NodeId, axes: (bool, bool)) -> impl Iterator<Item = ScrollInfo> + 'a {
        let mut next = Some(node);
        // The position of the last box, whose containing block is looked for.
        let mut positioned = Position::Static;
        std::iter::from_fn(move || {
            while let Some(node) = next {
                next = self.doc.flat_parent(node);
                let Some(style) = self.styles.get(node).filter(|s| s.display != Display::Contents) else { continue };
                let contains = match positioned {
                    Position::Absolute => style.establishes_abs_containing_block(),
                    Position::Fixed => style.establishes_fixed_containing_block(),
                    _ => true,
                };
                if !contains {
                    continue;
                }
                positioned = style.position;
                // The top layer hangs from the viewport.
                if style.overlay && matches!(positioned, Position::Absolute | Position::Fixed) {
                    next = None;
                }
                let scrolls = |o| matches!(o, Overflow::Auto | Overflow::Scroll);
                if scrolls(style.overflow_x) || scrolls(style.overflow_y) || (style.overflow_x == Overflow::Visible) != (style.overflow_y == Overflow::Visible) {
                    if let Some(info) = self.layout.user_scroller(&self.doc, node, axes) {
                        return Some(info);
                    }
                }
            }
            None
        })
    }

    /// The innermost scroller a user's scroll at viewport point `at` goes to.
    pub fn scroller_at_viewport(&self, at: (f32, f32), axes: (bool, bool)) -> Option<ScrollInfo> {
        self.scroll_chain(self.node_at_viewport(at.0, at.1)?, axes).next()
    }

    fn overscroll_of(&self, node: Option<NodeId>) -> (Overscroll, Overscroll) {
        node.and_then(|n| self.styles.get(n)).map_or((Overscroll::Auto, Overscroll::Auto), |s| (s.overscroll_x, s.overscroll_y))
    }
}

impl Engine {
    /// A step `(dx, dy)` of the user's scroll at viewport point `at`. The
    /// page itself is left to the embedder.
    pub fn user_scroll_step(&self, page: &mut Page, at: (f32, f32), dx: f32, dy: f32, input: ScrollInput) -> ScrollStep {
        let now = self.start.elapsed().as_secs_f64() * 1000.0;
        let goes_on = page.pointer.scroll_from.is_some_and(|f| {
            f.input == input && f.point == at && (input == ScrollInput::Touch || now - f.at < WHEEL_GAP_MS)
        });
        self.scroll_step(page, at, (dx, dy), input, goes_on, now)
    }

    /// One step on its own, at a point of the document: whether something
    /// there moved.
    pub fn scroll_at(&self, page: &mut Page, x: f32, y: f32, dx: f32, dy: f32) -> bool {
        let at = (x - page.page_scroll.0, y - page.page_scroll.1);
        let now = self.start.elapsed().as_secs_f64() * 1000.0;
        matches!(self.scroll_step(page, at, (dx, dy), ScrollInput::Wheel, false, now), ScrollStep::Moved(_))
    }

    /// `goes_on`: with the elements the last step started from.
    fn scroll_step(&self, page: &mut Page, at: (f32, f32), (dx, dy): (f32, f32), input: ScrollInput, goes_on: bool, now: f64) -> ScrollStep {
        let known = page.pointer.scroll_from.filter(|f| goes_on && page.doc.is_connected(f.node)).map(|f| f.node);
        if known.is_none() {
            self.flush_display_list(page);
        }
        let Some(node) = known.or_else(|| page.node_at_viewport(at.0, at.1)) else {
            page.pointer.scroll_from = None;
            return ScrollStep::Free;
        };
        page.pointer.scroll_from = Some(ScrollFrom { node, point: at, input, at: now });
        if let Some((frame, x, y)) = page.frame_at_node(node, at.0, at.1) {
            match self.frame_scroll_step(page, frame, (x, y), (dx, dy), input, known.is_some(), now) {
                ScrollStep::Free => {}
                step => return step,
            }
        }
        let scrollers: Vec<ScrollInfo> = page.scroll_chain(node, (dx != 0.0, dy != 0.0)).collect();
        for info in scrollers {
            if self.scroll_by_user(page, &info, dx, dy) {
                return ScrollStep::Moved(Some(info.node));
            }
            if keeps(page.overscroll_of(Some(info.node)), dx, dy) {
                return ScrollStep::Kept;
            }
        }
        ScrollStep::Free
    }

    /// The same in the document of a frame, which scrolls after what is in it.
    #[allow(clippy::too_many_arguments)]
    fn frame_scroll_step(&self, page: &mut Page, frame: NodeId, at: (f32, f32), by: (f32, f32), input: ScrollInput, goes_on: bool, now: f64) -> ScrollStep {
        let Some(c) = page.frame_mut(frame) else { return ScrollStep::Free };
        let Some(child) = c.page.as_mut() else { return ScrollStep::Free };
        let mut step = self.scroll_step(child, at, by, input, goes_on, now);
        // The embedder fires `scroll` in its own document only: the next tick of the frame does here.
        if let (ScrollStep::Moved(Some(node)), true) = (step, self.scripting) {
            child.script.queue_user_scroll(&child.doc, node);
        }
        if step == ScrollStep::Free {
            let (locked_x, locked_y) = self.viewport_scroll_lock(child);
            let (from, end) = (child.page_scroll, child.viewport_scroll_end());
            let to = (
                if locked_x { from.0 } else { clamp_scroll(from.0 + by.0, end.0) },
                if locked_y { from.1 } else { clamp_scroll(from.1 + by.1, end.1) },
            );
            if to != from {
                self.user_scroll_page(child, to.0, to.1);
                child.script.scroll_event_pending = true;
                step = ScrollStep::Moved(None);
            } else if keeps(child.overscroll_of(child.doc.html_element()), by.0, by.1) {
                step = ScrollStep::Kept;
            }
        }
        if let ScrollStep::Moved(_) = step {
            c.dirty = true;
            self.paint_frames(page);
            return ScrollStep::Moved(None);
        }
        step
    }

    /// Move a scroller by a step of the user. False: it is at its end.
    fn scroll_by_user(&self, page: &mut Page, info: &ScrollInfo, dx: f32, dy: f32) -> bool {
        let (end_x, end_y) = info.end;
        let nx = if info.user_axes.0 { clamp_scroll(info.offset.0 + dx, end_x) } else { info.offset.0 };
        let ny = if info.user_axes.1 { clamp_scroll(info.offset.1 + dy, end_y) } else { info.offset.1 };
        if (nx, ny) == info.offset {
            return false;
        }
        // With tiled rendering a step by the user lands on a whole device pixel, so the
        // contents move by whole pixels and what was painted can be kept. A step too small to move
        // a pixel keeps its fraction. Untiled rendering keeps the offset as it is.
        let tiled = crate::tiles::enabled();
        let snap = |old: f32, new: f32, end: f32| {
            if !tiled || new == old {
                return new;
            }
            let dpr = self.device_pixel_ratio.max(1.0);
            let to = clamp_scroll((new * dpr).round() / dpr, end);
            if to != old { to } else { new }
        };
        let (nx, ny) = (snap(info.offset.0, nx, end_x), snap(info.offset.1, ny, end_y));
        let delta = (nx - info.offset.0, ny - info.offset.1);
        page.initial_scroll.note_scroll(Some(info.node));
        if let Some(from) = page.layout.box_of(&page.doc, info.node).map(|b| b.scroll_offset) {
            self.note_user_scroll(page, Some(info.node), from);
        }
        self.apply_scroll_motion(page, info.node, info.axes.to_layout((nx, ny)), Some(delta));
        true
    }

    /// Whether a finger that pulls down at viewport point `at` pulls the page
    /// itself, if that is at its top: no scroller or frame around the point
    /// has anything above to scroll to, and no `overscroll-behavior` keeps
    /// the scroll inside.
    pub fn pull_reaches_page(&self, page: &Page, at: (f32, f32)) -> bool {
        // (Where the content starts at the bottom the offsets are negative.)
        let above = |at: f32, end: f32| at > end.min(0.0) + 0.5;
        if self.overscroll_kept(page) {
            return false;
        }
        let Some(node) = page.node_at_viewport(at.0, at.1) else { return true };
        if let Some((frame, x, y)) = page.frame_at_node(node, at.0, at.1) {
            if let Some(child) = page.frames.get(frame).and_then(|c| c.page.as_deref()) {
                if above(child.page_scroll.1, child.viewport_scroll_end().1) || !self.pull_reaches_page(child, (x, y)) {
                    return false;
                }
            }
        }
        page.scroll_chain(node, (false, true)).all(|info| {
            !above(info.offset.1, info.end.1) && page.overscroll_of(Some(info.node)).1 == Overscroll::Auto
        })
    }

    /// The user scrolled the page to `(x, y)` (the embedder applies those
    /// steps itself): [`Engine::set_page_scroll`], and the page settles once
    /// the steps end.
    pub fn user_scroll_page(&self, page: &mut Page, x: f32, y: f32) {
        let from = page.page_scroll;
        if from != (x, y) {
            self.note_user_scroll(page, None, from);
            self.set_page_scroll(page, x, y);
        }
    }

    /// Something drives the user's scroll (a finger on the screen, a grabbed
    /// scrollbar, a fling) or lets go of it: nothing settles meanwhile,
    /// however still it is. Its next step looks again for what to move.
    pub fn hold_user_scroll(&self, page: &mut Page, held: bool) {
        page.user_scrolls.held = held;
        if !held {
            page.pointer.scroll_from = None;
        }
        for frame in page.frames.children.iter_mut() {
            if let Some(child) = frame.page.as_mut() {
                self.hold_user_scroll(child, held);
            }
        }
    }

    /// The finger lets go with a flick that would carry the scrollers it moves
    /// `(dx, dy)` further. One that snaps goes at once to where it lands: the
    /// snap position nearest to that point, but always beyond where it is, and
    /// not past an area with `scroll-snap-stop: always` (CSS Scroll Snap 1
    /// §5.2). True if one did: the steps of the flick are not for it any more.
    pub fn fling_user_scroll(&self, page: &mut Page, dx: f32, dy: f32) -> bool {
        let mut taken = false;
        if !page.user_scrolls.list.is_empty() {
            self.flush_display_list(page);
        }
        for s in page.user_scrolls.list.clone() {
            // (The embedder moves the page itself.)
            let Some(node) = s.node.filter(|n| page.doc.is_connected(*n)) else { continue };
            let Some((b, _, axes)) = page.layout.scrollport(&page.doc, node).filter(|(b, ..)| b.scroll_container) else { continue };
            let at = b.scroll_offset;
            let by = axes.to_layout((dx, dy));
            // What snaps beyond the end is the last position.
            let end = (at.0 + by.0, at.1 + by.1);
            let ahead = self.snap_position(page, s.node, end, Some(at));
            let to = self.snap_position(page, s.node, ahead, Some(s.from));
            if to == end || ((to.0 - at.0).abs() <= 0.5 && (to.1 - at.1).abs() <= 0.5) {
                continue;
            }
            // (The glide has an end of its own.)
            page.user_scrolls.replaced(s.node);
            self.animate_to_snap(page, s.node, at, to);
            taken = true;
        }
        for frame in page.frames.children.iter_mut() {
            if let Some(child) = frame.page.as_mut() {
                taken |= self.fling_user_scroll(child, dx, dy);
            }
        }
        taken
    }

    /// A step of the user moved `node` away from `from`.
    pub(crate) fn note_user_scroll(&self, page: &mut Page, node: Option<NodeId>, from: (f32, f32)) {
        let at = self.start.elapsed().as_secs_f64() * 1000.0;
        if let Some(s) = page.user_scrolls.list.iter_mut().find(|s| s.node == node) {
            s.at = at;
            return;
        }
        // The user takes over from a running smooth scroll.
        self.cancel_scroll_animation(page, node);
        page.user_scrolls.list.push(UserScroll { node, from, at });
    }

    /// Settle the user scrolls that ended (from `tick`).
    pub(crate) fn settle_user_scrolls(&self, page: &mut Page) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        let now = self.start.elapsed().as_secs_f64() * 1000.0;
        if page.user_scrolls.due().is_none_or(|due| due > now) {
            self.release_snap(page);
            return out;
        }
        self.flush_display_list(page);
        let (ended, rest) = page.user_scrolls.list.drain(..).partition(|s: &UserScroll| s.at + QUIET_MS <= now);
        page.user_scrolls.list = rest;
        let ended: Vec<UserScroll> = ended;
        for s in ended {
            let at = match s.node {
                None => Some(page.page_scroll),
                Some(n) if page.doc.is_connected(n) => page.layout.scrollport(&page.doc, n).filter(|(b, ..)| b.scroll_container).map(|(b, ..)| b.scroll_offset),
                Some(_) => None,
            };
            let Some(at) = at else { continue };
            let to = self.user_snap_position(page, s.node, s.from, at);
            if (to.0 - at.0).abs() > 0.5 || (to.1 - at.1).abs() > 0.5 {
                // (Its last step fires `scrollend`.)
                self.animate_to_snap(page, s.node, at, to);
            } else {
                out.merge(self.end_scroll(page, s.node));
            }
        }
        self.release_snap(page);
        out
    }

    /// Where a user scroll from `from` that stopped at `at` settles: the
    /// closest snap position on either side, but not past an area with
    /// `scroll-snap-stop: always`.
    fn user_snap_position(&self, page: &Page, node: Option<NodeId>, from: (f32, f32), at: (f32, f32)) -> (f32, f32) {
        let near = self.snap_position(page, node, at, None);
        if near == at && from == at {
            return at;
        }
        let stop = self.snap_position(page, node, at, Some(from));
        let axis = |from: f32, at: f32, near: f32, stop: f32| if (near - from) * (at - from) > 0.0 { stop } else { near };
        let to = (axis(from.0, at.0, near.0, stop.0), axis(from.1, at.1, near.1, stop.1));
        match node {
            None => {
                let end = page.viewport_scroll_end();
                (clamp_scroll(to.0, end.0), clamp_scroll(to.1, end.1))
            }
            Some(_) => to,
        }
    }
}
