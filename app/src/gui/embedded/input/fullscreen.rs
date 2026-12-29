//! A remote player exits fullscreen in several turns. The element in its
//! owner, the player's own state, and the two rasters can all arrive apart.
//! Keep one primary press until all four agree. A held press grants nothing.

use super::{Point, Target, Tree, TAP_SLOP};
use super::super::{Fullscreen, Route, CHILD};
use crate::gui::content::{ContentHandle, ToContent};
use rabbithole_engine::Modifiers;
use std::cell::Cell;
use std::time::{Duration, Instant};

/// How long after the exit a press is still held for the player.
const EXIT_GRACE: Duration = Duration::from_secs(1);
/// How long a held press waits: an owner that lays a heavy page out again takes
/// longer than that. Another press takes its place. (Less than
/// `tab::ACTIVATION`, so it still allows what a press allows.)
const PRESS_KEPT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy)]
struct End {
    css: Point,
    /// What the finger was over in the departing document.
    point: Point,
    mods: Modifiers,
    at: Instant,
}

#[derive(Clone, Copy)]
pub(in crate::gui) struct Press {
    root: Route,
    document: u64,
    scroll: Point,
    down: End,
    clicks: u8,
    up: Option<End>,
}

#[derive(Default)]
pub(in crate::gui::embedded) struct Exit {
    player: Cell<Option<(Route, Instant)>>,
    // The slot holds at most a down and its up. Moves never grow a queue.
    held: Cell<Option<Press>>,
}

impl Exit {
    pub(in crate::gui::embedded) fn revoke(&self, route: Route) {
        if self.player.get().is_some_and(|(player, _)| player == route) { self.clear(); }
    }

    fn clear(&self) {
        self.player.set(None);
        self.held.set(None);
    }

    fn live(&self, now: Instant) -> Option<(Route, Instant)> {
        let (route, until) = self.player.get()?;
        let until = self.held.get().map_or(until, |press| until.max(press.down.at + PRESS_KEPT));
        if now >= until {
            self.clear();
            return None;
        }
        Some((route, until))
    }

    /// As if all of it had happened `by` earlier.
    #[cfg(test)]
    pub(super) fn age(&self, by: Duration) {
        self.player.set(self.player.get().map(|(route, until)| (route, until - by)));
        self.held.set(self.held.get().map(|mut press| {
            press.down.at -= by;
            if let Some(up) = &mut press.up { up.at -= by; }
            press
        }));
    }
}

impl Tree {
    /// Remember the innermost shown document before either side reports the
    /// exit. Repeated notifications of the same exit cannot extend the wait.
    pub(in crate::gui::embedded) fn begin_fullscreen_exit(&self) {
        let exit = &self.input.exit;
        if self.input.paused.get() || exit.player.get().is_some() { return; }
        // Owners precede their children. Never use a request still awaiting
        // delegation, or an owner's report alone, as proof of a player.
        let Some(node) = self.nodes.iter().rev().find(|n| n.fullscreen == Fullscreen::Shown) else { return };
        if !node.shown() || !node.spec.interactive { return; }
        if let Some(player) = node.route() {
            exit.player.set(Some((player, Instant::now() + EXIT_GRACE)));
        }
    }

    pub(in crate::gui::embedded) fn cancel_fullscreen_exit(&self) {
        self.input.exit.clear();
    }

    pub(in crate::gui::embedded) fn exit_deadline(&self, now: Instant) -> Option<Instant> {
        self.input.exit.live(now).map(|(_, until)| until)
    }

    pub(in crate::gui::embedded) fn exiting_frame(&self) -> Option<Route> {
        self.input.exit.player.get().map(|(route, _)| route)
    }

    /// The last composition pins a worker and a document position. The
    /// rectangle in a placement message alone is never sufficient.
    pub(super) fn exit_point(&self, css: Point, scroll: Point) -> Option<(Route, Point)> {
        let route = self.exiting_frame()?;
        let p = self.display.exit_pixel(route, css, scroll)?;
        let doc = self.document(route)?;
        if doc.scroll != p.scroll { return None; }
        let point = self.display.document_point(p, css.0, css.1);
        (point.0.is_finite() && point.1.is_finite()).then_some((route, point))
    }

    /// Called before noting any browser activation. A later real interaction
    /// supersedes a held press. An unmatched release must not renew an older
    /// grant, even if the exit has timed out in the meantime.
    pub(in crate::gui) fn hold_fullscreen_press(
        &self, msg: &ToContent, scroll: Point, root: Option<&ContentHandle>, document: u64,
    ) -> bool {
        let input = &self.input;
        let exit = &input.exit;
        if let ToContent::PointerUp { .. } = msg {
            if exit.held.get().is_none() && input.hole.get().is_none()
                && matches!(input.press.get(), None | Some((Target::Blocked, _)))
            {
                input.press.set(None);
                return true;
            }
        }
        if exit.player.get().is_none() { return false; }
        let now = Instant::now();
        // It takes the place of one still held, and is held itself only soon
        // after the exit.
        if let ToContent::PointerDown { .. } = msg { exit.held.set(None); }
        if exit.live(now).is_none() {
            return matches!(msg, ToContent::PointerUp { .. }) && input.press.get().is_none();
        }
        match *msg {
            ToContent::PointerDown { x, y, button, mods, click_count } => {
                let Some((_, point)) = self.exit_point((x, y), scroll) else {
                    // With no ownership proof, stale pixels must not enable
                    // a popup or a fullscreen request in any document.
                    if self.display.current(scroll) { return false; }
                    input.press.set(None);
                    input.hole.set(None);
                    return true;
                };
                input.press.set(None);
                input.hole.set(None);
                input.select_intent.set(None);
                input.wheel.replace(None);
                let Some(root) = root.filter(|_| button == 0 && !input.paused.get()) else { return true };
                let down = End { css: (x, y), point, mods, at: now };
                exit.held.set(Some(Press { root: Route::of(root), document, scroll, down, clicks: click_count, up: None }));
                return true;
            }
            ToContent::PointerUp { x, y, button, mods, inside } => {
                let Some(mut press) = exit.held.take() else { return false };
                if inside && button == 0 && press.up.is_none() && press.scroll == scroll
                    && (x - press.down.css.0).hypot(y - press.down.css.1) <= TAP_SLOP
                {
                    if let Some((_, point)) = self.exit_point((x, y), scroll) {
                        press.up = Some(End { css: (x, y), point, mods, at: now });
                        exit.held.set(Some(press));
                    }
                }
                return true;
            }
            ToContent::PointerMove { x, y, .. } => {
                if let Some(press) = exit.held.get().filter(|p| p.up.is_none()) {
                    if (x - press.down.css.0).hypot(y - press.down.css.1) > TAP_SLOP
                        || self.exit_point((x, y), scroll).is_none()
                    {
                        exit.held.set(None);
                    }
                    return true;
                }
            }
            ToContent::PointerLeave { .. } if exit.held.get().is_some_and(|p| p.up.is_none()) => exit.held.set(None),
            ToContent::Key(ref key) if key.pressed => exit.held.set(None),
            ToContent::Touch { phase: super::TouchPhase::Start, .. } => exit.held.set(None),
            ToContent::Wheel { .. } | ToContent::TouchScroll { .. } | ToContent::VisualViewport { .. } => exit.held.set(None),
            ToContent::Scroll { x, y } if exit.held.get().is_some_and(|p| p.scroll != (x, y)) => exit.held.set(None),
            _ if msg.is_load() => exit.clear(),
            _ => {}
        }
        false
    }

    /// Require the owner and each enclosing frame to have left fullscreen
    /// and painted their current placement. The tab's own raster revision
    /// has already been checked by present().
    fn exited(&self, mut route: Route, root: Route) -> bool {
        if self.input.root.get().fullscreen { return false; }
        for _ in 0..self.nodes.len() {
            let Some(pos) = self.position(route) else { return false };
            let node = &self.nodes[pos];
            let Some(doc) = &node.document else { return false };
            if node.fullscreen != Fullscreen::None || node.spec.fullscreen || doc.state.fullscreen
                || !node.shown() || !node.spec.interactive
                || self.display.layer(route).is_none_or(|p| p.revision != doc.revision || !doc.ready(p))
            {
                return false;
            }
            if node.owner.tab & CHILD == 0 { return node.owner == root; }
            route = node.owner;
        }
        false
    }

    /// Called only after composing the active tab. Take the slot once, then
    /// run the normal input path with the original physical event times.
    pub(in crate::gui) fn take_fullscreen_press(
        &self, scroll: Point, root: Option<&ContentHandle>, document: u64,
    ) -> Option<Press> {
        let exit = &self.input.exit;
        exit.player.get()?;
        let (route, _) = exit.live(Instant::now())?;
        let root = Route::of(root?);
        if !self.display.current(scroll) { return None; }
        // Once a different document owns either pixel, a later paint must
        // not be able to bring this press back to life.
        if let Some(press) = exit.held.get() {
            let lost = |end: End| self.exit_point(end.css, scroll).is_none();
            if press.scroll != scroll || press.root != root || press.document != document
                || lost(press.down) || press.up.is_some_and(lost)
            {
                exit.held.set(None);
            }
        }
        if !self.exited(route, root) { return None; }
        let held = exit.held.take();
        exit.clear();
        let press = held?;
        if self.input.paused.get() { return None; }
        let layer = self.display.layer(route)?;
        let same = |end: End| {
            let (x, y) = end.css;
            let (u, v) = self.display.document_point(layer, x, y);
            self.hole_at(end.css, scroll).is_none() && self.target(end.css, scroll) == Target::Child(route)
                && (u - end.point.0).abs() < 0.5 && (v - end.point.1).abs() < 0.5
        };
        if !same(press.down) || press.up.is_some_and(|end| !same(end)) { return None; }
        Some(press)
    }
}

impl Press {
    pub(in crate::gui) fn deliver(self, mut send: impl FnMut(ToContent, Instant)) {
        let End { css: (x, y), mods, at, .. } = self.down;
        send(ToContent::PointerDown { x, y, button: 0, mods, click_count: self.clicks }, at);
        if let Some(End { css: (x, y), mods, at, .. }) = self.up {
            send(ToContent::PointerUp { x, y, button: 0, mods, inside: true }, at);
        }
    }
}
