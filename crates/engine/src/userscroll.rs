//! The end of a scroll by the user (wheel, finger, scrollbar): the scroller
//! settles on a snap position (CSS Scroll Snap 1 §5) and fires one
//! `scrollend` (CSSOM View §13.4).

use rabbithole_dom::NodeId;
use rabbithole_layout::tree::clamp_scroll;

use crate::scripting::ScriptOutcome;
use crate::{Engine, Page};

/// How long a scroller stays still before a scroll without a known end (the
/// steps of a wheel or a touchpad) counts as finished.
const QUIET_MS: f64 = 100.0;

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

impl Engine {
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
    /// however still it is.
    pub fn hold_user_scroll(&self, page: &mut Page, held: bool) {
        page.user_scrolls.held = held;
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
