//! Input follows the browser's last composition. A missing, hidden or
//! replaced target cannot redirect a pending release or text to its owner.
//! Android adds touch drags: a drag latches to one child for its duration.

mod fullscreen;

use super::placeholder::{Key, PLACEHOLDERS};
use super::view::Placement;
use super::{App, ContentHandle, Document, Frame, PageState, Route, ToContent, Tree};
use crate::gui::content::{KeyInput, TouchPhase};
#[cfg(any(test, target_os = "android"))]
use crate::gui::content::FieldText;
#[cfg(any(test, target_os = "android"))]
use crate::gui::touch::TouchPoint;
use rabbithole_engine::dom::NodeId;
use rabbithole_engine::field_menu::FieldEdit;
use rabbithole_engine::gfx::Rect;
use rabbithole_engine::Modifiers;
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

type Point = (f32, f32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Target {
    #[default]
    Root,
    Child(Route),
    Blocked,
}

/// The linear part of the map from an owner's box to the box of a frame it
/// draws rotated, scaled or skewed (`Placement.warp` without its offset, so it
/// maps distances): `x' = a x + c y`, `y' = b x + d y`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Turn([f32; 4]);

impl Turn {
    #[cfg(any(test, target_os = "android"))]
    const NONE: Turn = Turn([1.0, 0.0, 0.0, 1.0]);

    /// A map that cannot be followed back (singular, not finite) moves nothing: none.
    #[cfg(any(test, target_os = "android"))]
    fn of(warp: Option<[f32; 6]>) -> Turn {
        let turn = warp.map_or(Turn::NONE, |w| Turn([w[0], w[1], w[2], w[3]]));
        if turn.inverse().is_some() { turn } else { Turn::NONE }
    }

    fn inverse(self) -> Option<Turn> {
        let [a, b, c, d] = self.0;
        let det = a * d - b * c;
        let inv = [d / det, -b / det, -c / det, a / det];
        (det.is_finite() && self.0.iter().chain(&inv).all(|v| v.is_finite())).then_some(Turn(inv))
    }

    fn apply(self, (x, y): Point) -> Point {
        let [a, b, c, d] = self.0;
        let (u, v) = (a * x + c * y, b * x + d * y);
        // A quarter turn leaves rounding dust on the other axis; dust would chain.
        let dust = (x.abs() + y.abs()) * 1e-5;
        (if u.abs() <= dust { 0.0 } else { u }, if v.abs() <= dust { 0.0 } else { v })
    }
}

/// A distance in gesture space in the space of the frame under `turns` (its own first).
fn into_frame(turns: &[Turn], d: Point) -> Point {
    turns.iter().rev().fold(d, |d, turn| turn.apply(d))
}

/// The way back. `turns` hold invertible maps only (see [`Turn::of`]).
fn out_of_frame(turns: &[Turn], d: Point) -> Point {
    turns.iter().fold(d, |d, turn| turn.inverse().map_or(d, |inv| inv.apply(d)))
}

/// Per axis, no further than `limit` and never against it.
fn within((x, y): Point, limit: Point) -> Point {
    (x.clamp(limit.0.min(0.0), limit.0.max(0.0)), y.clamp(limit.1.min(0.0), limit.1.max(0.0)))
}

/// What the user's last gesture still allows a child to hand back.
///
/// `remaining` is in *gesture space*: CSS px of the page's viewport, as the
/// finger or wheel moved. A child answers in its own space, so its answer is
/// mapped back through `turns` before it is measured against the allowance,
/// and no frame at any depth can move by more, per axis of the screen, than
/// the gesture gave.
///
/// `turns` (the child first, then its owners; empty: no map) is only filled by
/// a touch drag: the content follows the finger. A wheel step is not turned.
/// It moves every frame along its own axes, as other browsers do.
#[derive(Clone)]
struct Wheel {
    route: Route,
    remaining: Point,
    at: Instant,
    turns: Vec<Turn>,
}

#[derive(Default)]
pub(super) struct Input {
    root: Cell<PageState>,
    pub(super) exit: fullscreen::Exit,
    focus: Cell<Target>,
    point: Cell<Point>,
    control: Cell<Option<(NodeId, Rect)>>,
    paused: Cell<bool>,
    select_intent: Cell<Option<(Route, Instant)>>,
    /// A child whose field was pressed long may open the field's menu once,
    /// and one asked for a copy may write to the clipboard once.
    menu_intent: Cell<Option<(Route, Instant)>>,
    copy_intent: Cell<Option<(Route, Instant)>>,
    hover: Cell<Option<Target>>,
    press: Cell<Option<(Target, u8)>>,
    keys: RefCell<Vec<String>>,
    /// A press on a placeholder and where it started (CSS px).
    hole: Cell<Option<(Key, Point)>>,
    retry: Cell<Option<Key>>,
    wheel: RefCell<Option<Wheel>>,
    root_scroll: Cell<Option<Point>>,
    /// Where the finger of the current touch sequence goes, latched by its
    /// `Touch Start` for the whole sequence.
    touch: Cell<Option<Target>>,
    /// The last `Touch` Start or Move reached a renderer that will answer.
    touch_sent: Cell<bool>,
    /// The finger of the sequence (for the cancel a revoked child gets).
    touch_id: Cell<u32>,
    /// A second finger of the same sequence: it goes where the first does.
    touch_second: Cell<Option<u32>>,
    /// The next `Touch Start` is a second finger's.
    touch_joins: Cell<bool>,
    /// The child that took the current Android touch drag, if any.
    #[cfg(any(test, target_os = "android"))]
    drag: Cell<Option<Route>>,
    #[cfg(any(test, target_os = "android"))]
    vertical: Cell<bool>,
}

/// How long a document has to answer the press or the choice of the user.
const FIELD_ANSWER: Duration = Duration::from_secs(5);

/// The document of a frame whose text field was pressed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FieldFrame(Route);

/// A tap moves less than this many CSS px between press and release.
const TAP_SLOP: f32 = 12.0;

impl Input {
    pub(super) fn take_retry(&self) -> Option<Key> { self.retry.take() }
    pub(super) fn has_retry(&self) -> bool { self.retry.get().is_some() }
    #[cfg(test)]
    pub(super) fn request_retry(&self, key: Key) { self.retry.set(Some(key)); }

    fn focus(&self, target: Target) {
        if self.focus.replace(target) != target {
            self.keys.borrow_mut().clear();
            self.control.set(None);
            self.select_intent.set(None);
            self.menu_intent.set(None);
            self.copy_intent.set(None);
        }
    }

    fn bind_control(&self, control: Option<(NodeId, Rect)>) {
        let (x, y) = self.point.get();
        if !self.paused.get() && self.control.get().is_none() {
            self.control.set(control.filter(|(_, rect)| rect.contains(x, y)));
        }
    }

    fn take_select_intent(&self, route: Route, rect: Rect) -> bool {
        let (x, y) = self.point.get();
        if self.paused.get() || self.focus.get() != Target::Child(route) || !rect.contains(x, y) {
            return false;
        }
        self.select_intent.take().is_some_and(|(owner, at)| owner == route && at.elapsed() < Duration::from_secs(1))
    }

    fn take_field_intent(&self, intent: &Cell<Option<(Route, Instant)>>, route: Route) -> bool {
        !self.paused.get() && self.focus.get() == Target::Child(route)
            && intent.get().is_some_and(|(owner, at)| owner == route && at.elapsed() < FIELD_ANSWER)
            && intent.take().is_some()
    }

    #[cfg(test)]
    pub(super) fn focus_for_test(&self, route: Route) {
        self.focus(Target::Child(route));
    }

    pub(super) fn typed_in(&self) -> Option<Route> {
        match self.focus.get() { Target::Child(route) => Some(route), _ => None }
    }

    pub(super) fn revoke(&self, route: Route) {
        let target = Target::Child(route);
        if self.focus.get() == target { self.focus(Target::Blocked); }
        if self.hover.get() == Some(target) { self.hover.set(None); }
        if let Some((owner, button)) = self.press.get() {
            if owner == target { self.press.set(Some((Target::Blocked, button))); }
        }
        if self.wheel.borrow().as_ref().is_some_and(|w| w.route == route) { self.wheel.replace(None); }
        if self.touch.get() == Some(target) { self.touch.set(Some(Target::Blocked)); }
        #[cfg(any(test, target_os = "android"))]
        if self.drag.get() == Some(route) { self.drag.set(None); }
    }

    // Repeats and releases belong to the same focus as the original press.
    fn key(&self, key: &KeyInput) -> bool {
        if self.focus.get() == Target::Blocked { return false; }
        let mut keys = self.keys.borrow_mut();
        let held = keys.iter().position(|code| *code == key.code);
        if !key.pressed {
            let Some(pos) = held else { return false };
            keys.swap_remove(pos);
        } else if key.repeat {
            return held.is_some();
        } else if held.is_none() {
            if keys.len() >= 64 { return false; }
            keys.push(key.code.clone());
        }
        true
    }

    // Only a recent physical wheel or touch gesture can authorize a child
    // to request viewport scrolling. Never let a renderer invent momentum.
    // (dx, dy) is in gesture space (see `Wheel`).
    fn allowance(&self, route: Route, (dx, dy): Point, turns: Vec<Turn>) {
        let (x, y) = self.balance(route);
        self.wheel.replace(Some(Wheel {
            route,
            remaining: ((x + dx).clamp(-4096.0, 4096.0), (y + dy).clamp(-4096.0, 4096.0)),
            at: Instant::now(),
            turns,
        }));
    }

    fn balance(&self, route: Route) -> Point {
        self.wheel.borrow().as_ref().filter(|w| w.route == route && w.at.elapsed() < Duration::from_secs(1))
            .map_or((0.0, 0.0), |w| w.remaining)
    }

    /// Take from the allowance what `route` asks for, in its own space.
    /// Returns the distance granted in gesture space, and the maps to use.
    fn consume(&self, route: Route, dx: f32, dy: f32) -> (Point, Vec<Turn>) {
        let none = ((0.0, 0.0), Vec::new());
        if !dx.is_finite() || !dy.is_finite() { return none; }
        let (x, y) = self.balance(route);
        let mut wheel = self.wheel.borrow_mut();
        let Some(wheel) = wheel.as_mut().filter(|w| w.route == route) else { return none };
        let asked = out_of_frame(&wheel.turns, (dx, dy));
        if !asked.0.is_finite() || !asked.1.is_finite() { return none; }
        let used = within(asked, (x, y));
        if used != (0.0, 0.0) { wheel.remaining = (x - used.0, y - used.1); }
        (used, wheel.turns.clone())
    }
}

impl Document {
    fn bounds(&self) -> Point {
        let Some(f) = self.frame.as_ref() else { return (0.0, 0.0) };
        // (The far end of each range: negative on x for `vertical-rl`.)
        let x = if f.min_scroll_x() < 0.0 { f.min_scroll_x() } else { (f.content.0 - self.view.viewport.width).max(0.0) };
        (x, (f.content.1 - self.view.viewport.height).max(0.0))
    }

    pub(super) fn scroll_to(&mut self, x: f32, y: f32) {
        if !x.is_finite() || !y.is_finite() { return; }
        let (mx, my) = self.bounds();
        let (x, y) = (x.clamp(mx.min(0.0), mx.max(0.0)), y.clamp(0.0, my));
        self.scroll = (x, y);
        self.handle.send(ToContent::Scroll { x, y });
    }

    fn ready(&self, layer: Placement) -> bool {
        // Android may hold a flattened raster at its painted scroll. Input
        // must then wait until that raster matches the child's scroll.
        #[cfg(target_os = "android")]
        return layer.interactive && self.url.is_some() && self.frame.as_ref().is_some_and(|f| {
            !crate::gui::touch::stale_scroll(f.hold_scroll, f.scroll, self.scroll, f.scale)
        });
        // Desktop reuses a shifted raster. Compare with the scroll used to
        // compose that raster, which may differ from its original paint.
        #[cfg(not(target_os = "android"))]
        return layer.interactive && self.url.is_some() && self.scroll == layer.scroll
            && self.frame.as_ref().is_some_and(|f| (f.scale - self.view.scale).abs() < 0.001);
    }
}

impl Tree {
    fn document(&self, route: Route) -> Option<&Document> {
        self.nodes[self.position(route)?].document.as_ref()
    }

    fn hole_at(&self, (x, y): Point, scroll: Point) -> Option<super::placeholder::Hole> {
        if !PLACEHOLDERS || !x.is_finite() || !y.is_finite() { return None; }
        self.display.hole_at(x, y, scroll)
    }

    fn target(&self, (x, y): Point, scroll: Point) -> Target {
        if !x.is_finite() || !y.is_finite() { return Target::Blocked; }
        if self.nodes.is_empty() { return Target::Root; }
        if !self.display.current(scroll) || self.exit_point((x, y), scroll).is_some() { return Target::Blocked; }
        let Some(hit) = self.display.hit(x, y, scroll) else { return Target::Root };
        if !self.ready(hit.route) { return Target::Blocked; }
        Target::Child(hit.route)
    }

    // A scroll in an enclosing frame can also move the child between
    // the last paint and this event. Check every hop before dispatch.
    fn ready(&self, mut route: Route) -> bool {
        for _ in 0..self.nodes.len() {
            let Some(pos) = self.position(route) else { return false };
            let Some(layer) = self.display.layer(route) else { return false };
            let node = &self.nodes[pos];
            if !node.document.as_ref().is_some_and(|doc| doc.ready(layer)) { return false; }
            if node.owner.tab & super::CHILD == 0 { return true; }
            route = node.owner;
        }
        false
    }

    fn at(&self, route: Route, x: f32, y: f32) -> Option<(&Document, f32, f32)> {
        let hit = self.display.layer(route)?;
        let doc = self.document(route)?;
        if !doc.ready(hit) { return None; }
        let (x, y) = self.display.point(hit, x, y);
        Some((doc, x, y))
    }

    /// Android synthesizes the click on UP. Both ends of the gesture
    /// must refer to the same worker and visible document point.
    #[cfg(any(test, target_os = "android"))]
    pub(in crate::gui) fn touch_target(&self, css: Point, scroll: Point) -> Option<(u64, i32, i32)> {
        // Keep both ends pinned while the click of a tap waits for the
        // new picture. No raw touch goes to a stale document.
        if let Some((route, (x, y))) = self.exit_point(css, scroll) {
            let scale = self.document(route)?.view.scale;
            return Some((route.epoch, (x * scale).round() as i32, (y * scale).round() as i32));
        }
        match self.target(css, scroll) {
            Target::Root => Some((0, 0, 0)),
            Target::Blocked => None,
            Target::Child(route) => {
                let hit = self.display.layer(route)?;
                let doc = self.document(route)?;
                let (x, y) = self.display.point(hit, css.0, css.1);
                Some((route.epoch, ((x + doc.scroll.0) * doc.view.scale).round() as i32,
                      ((y + doc.scroll.1) * doc.view.scale).round() as i32))
            }
        }
    }

    /// Where the Android soft keyboard must keep the focused child editor.
    #[cfg(target_os = "android")]
    pub(in crate::gui) fn editor_y(&self, scroll: Point) -> Option<f32> {
        let Target::Child(route) = self.input.focus.get() else { return None };
        if self.document(route)?.text_field.is_none() || !self.display.current(scroll) { return None; }
        self.display.exposed(route, self.input.point.get())
    }

    /// Pick the child that takes an Android touch drag. An unscrollable
    /// nested frame yields to its closest scrollable ancestor, even when
    /// both live in different processes.
    #[cfg(any(test, target_os = "android"))]
    pub(in crate::gui) fn begin_scroll(&self, css: Point, scroll: Point, vertical: bool) -> bool {
        self.input.drag.set(None);
        self.input.wheel.replace(None);
        self.input.vertical.set(vertical);
        let mut layer = self.display.hit(css.0, css.1, scroll);
        while let Some(hit) = layer.filter(|h| h.interactive) {
            let Some(pos) = self.position(hit.route) else { return false };
            let Some(doc) = &self.nodes[pos].document else { return false };
            let (mx, my) = doc.bounds();
            // The frame's axis the finger moves along, when it is turned.
            let (ax, ay) = into_frame(&self.turns(hit.route), if vertical { (0.0, 1.0) } else { (1.0, 0.0) });
            let vertical = ay.abs() >= ax.abs();
            let viewport = if vertical { !doc.state.scroll_lock_y && my > 0.0 } else { !doc.state.scroll_lock_x && mx != 0.0 };
            let local = self.display.point(hit, css.0, css.1);
            let inner = doc.frame.as_ref().is_some_and(|f| f.scroll_container_at_axis(local, doc.scroll, vertical));
            if viewport || inner {
                self.input.drag.set(Some(hit.route));
                return true;
            }
            layer = self.display.layer(self.nodes[pos].owner);
        }
        false
    }

    /// For a pull down at `css`, where the finger of the current sequence went
    /// down: whether a frame of another process has it, and whether the pull
    /// moves the page itself. `said` is the answer of the document that took
    /// the finger, which knows only what is inside it.
    #[cfg(any(test, target_os = "android"))]
    pub(in crate::gui) fn pull_word(&self, root: Option<&Frame>, css: Point, scroll: Point, said: Option<bool>) -> (bool, Option<bool>) {
        match self.input.touch.get() {
            Some(Target::Child(route)) => (true, said.map(|yes| yes && self.pull_passes(route, root, css, scroll))),
            Some(Target::Blocked) => (true, Some(false)),
            _ => (false, said),
        }
    }

    /// Do the documents from `route` up hand a pull down on to the page? One
    /// with a scroller under the finger may not: only `route` was asked.
    #[cfg(any(test, target_os = "android"))]
    fn pull_passes(&self, route: Route, root: Option<&Frame>, css: Point, scroll: Point) -> bool {
        let mut layer = self.display.hit(css.0, css.1, scroll);
        if layer.is_none_or(|h| h.route != route) { return false; }
        while let Some(hit) = layer {
            let Some(pos) = self.position(hit.route).filter(|_| hit.interactive) else { return false };
            let Some(doc) = &self.nodes[pos].document else { return false };
            let (ax, ay) = into_frame(&self.turns(hit.route), (0.0, 1.0));
            let upright = ay > 0.0 && ax.abs() < ay * 0.1;
            let at_top = doc.scroll.1 <= doc.bounds().1.min(0.0) + 0.5;
            let scroller = hit.route != route
                && doc.frame.as_ref().is_none_or(|f| f.scroll_container_at_axis(self.display.point(hit, css.0, css.1), doc.scroll, true));
            if !upright || !at_top || scroller || doc.state.overscroll_kept { return false; }
            layer = self.display.layer(self.nodes[pos].owner);
        }
        root.is_some_and(|f| !f.scroll_container_at_axis(css, scroll, true))
    }

    /// The maps from the screen into `route`, its own first.
    #[cfg(any(test, target_os = "android"))]
    fn turns(&self, mut route: Route) -> Vec<Turn> {
        let mut turns = Vec::new();
        for _ in 0..self.nodes.len() {
            turns.push(Turn::of(self.display.layer(route).and_then(|p| p.warp)));
            let Some(owner) = self.position(route).map(|p| self.nodes[p].owner) else { break };
            if owner.tab & super::CHILD == 0 { break; }
            route = owner;
        }
        turns
    }

    /// A second finger goes down: the next `Touch Start` belongs to the
    /// sequence of the first one, wherever it is, as both make one gesture.
    pub(in crate::gui) fn second_finger(&self) {
        self.input.touch_joins.set(self.input.touch.get().is_some());
    }

    /// What the page under the current touch sequence needs from the UI:
    /// (a listener may cancel, any listener). The sequence's own document,
    /// not the root's, when a child took it.
    #[cfg(any(test, target_os = "android"))]
    pub(in crate::gui) fn touch_flags(&self, root: PageState) -> (bool, bool) {
        match self.input.touch.get() {
            Some(Target::Child(route)) => self.document(route).map_or((false, false), |d| (d.state.touch_blocking, d.state.touch_listeners)),
            _ => (root.touch_blocking, root.touch_listeners),
        }
    }

    /// How long the thread of the document that took the current sequence has
    /// been in its task (`root`: the top document's handle). None when it is
    /// idle, or the child cannot be asked: then the answer is waited for.
    #[cfg(any(test, target_os = "android"))]
    pub(in crate::gui) fn touch_busy(&self, root: Option<&ContentHandle>) -> Option<std::time::Duration> {
        match self.input.touch.get() {
            Some(Target::Child(route)) => self.document(route).and_then(|d| d.handle.busy_for()),
            _ => root.and_then(ContentHandle::busy_for),
        }
    }

    /// What the frame of the document that took the finger says of the point
    /// `css` where it went down: whether it may be asked there, the pans its
    /// `touch-action` allows and whether that is all of it. Without a frame
    /// (`root`: the top document's and its scroll offset) nothing is known.
    #[cfg(any(test, target_os = "android"))]
    pub(in crate::gui) fn touch_point(&self, root: Option<&Frame>, css: Point, scroll: Point) -> TouchPoint {
        let read = |f: &Frame, css: Point, scroll: Point| {
            let t = &f.touch_areas;
            let (action, unknown) = (t.action_at(css, scroll), t.unknown_at(css, scroll));
            // (Whether two fingers may zoom is known without asking.)
            let pans = crate::gui::touch::allows_pan(action, true) && crate::gui::touch::allows_pan(action, false);
            TouchPoint { asks: unknown || !pans || t.listens_at(css, scroll), action, unknown, adds: t.may_add_at(css, scroll) }
        };
        match self.input.touch.get() {
            Some(Target::Child(route)) => self.at(route, css.0, css.1)
                .and_then(|(doc, x, y)| doc.frame.as_ref().map(|f| read(f, (x, y), doc.scroll))),
            _ => root.map(|f| read(f, css, scroll)),
        }.unwrap_or_default()
    }

    /// May an answer from the root document count for the current sequence?
    pub(in crate::gui) fn accepts_root_touch_ack(&self) -> bool {
        self.accepts_touch_ack(None)
    }

    /// The last Touch Start or Move reached a page that will answer it.
    pub(in crate::gui) fn touch_delivered(&self) -> bool {
        self.input.touch_sent.get()
    }

    /// May an answer from `sender` (None: the root document) count for the
    /// current sequence? Only the document that took it can answer.
    pub(super) fn accepts_touch_ack(&self, sender: Option<Route>) -> bool {
        match (self.input.touch.get(), sender) {
            (Some(Target::Child(owner)), Some(sender)) => owner == sender,
            (Some(Target::Child(_)), None) => false,
            (_, Some(_)) => false,
            (_, None) => true,
        }
    }

    pub(in crate::gui) fn root_state(&self, mut state: PageState) -> PageState {
        if self.input.root.get().fullscreen && !state.fullscreen { self.begin_fullscreen_exit(); }
        self.input.root.set(state);
        self.update_focus(&mut state);
        state
    }

    pub(in crate::gui) fn update_focus(&self, state: &mut PageState) {
        let parent = self.input.root.get();
        state.editing = parent.editing;
        state.focused = parent.focused;
        state.key_listeners = parent.key_listeners;
        state.inner_scroll_target = parent.inner_scroll_target;
        if self.input.focus.get() == Target::Root { return; }
        let child = match self.input.focus.get() {
            Target::Child(route) => {
                let child = self.document(route).filter(|_| self.display.interactive(route) != Some(false) || self.display.is_away(route));
                if child.is_none() { self.input.revoke(route); }
                child
            }
            _ => None,
        };
        if let Some(doc) = child { self.input.bind_control(doc.state.focus_control); }
        state.editing = child.is_some_and(|d| d.state.editing);
        state.focused = child.is_some();
        state.key_listeners = child.is_some();
        state.inner_scroll_target = child.is_some();
    }

    /// Ask the frame that has the focus to close what is on top in it.
    /// `false`: it has nothing to close.
    pub(in crate::gui) fn close_request(&self) -> bool {
        let Target::Child(route) = self.input.focus.get() else { return false };
        let Some(doc) = self.document(route).filter(|doc| doc.state.closable) else { return false };
        doc.handle.send(ToContent::CloseRequest);
        true
    }

    pub(in crate::gui) fn captures_keyboard(&self) -> bool {
        self.input.focus.get() != Target::Root
    }

    pub(in crate::gui) fn captures_wheel(&self, css: Point, scroll: Point) -> bool {
        let target = self.target(css, scroll);
        if !matches!(target, Target::Child(_)) { self.input.wheel.replace(None); }
        target != Target::Root
    }

    fn hover(&self, next: Option<Target>, root: Option<&ContentHandle>, mods: Modifiers) {
        let previous = self.input.hover.replace(next);
        if previous == next { return; }
        let handle = match previous {
            Some(Target::Root) => root,
            Some(Target::Child(route)) => self.document(route).map(|d| &d.handle),
            _ => None,
        };
        if let Some(handle) = handle { handle.send(ToContent::PointerLeave { mods }); }
    }

    pub(in crate::gui) fn cancel_input(&self) {
        self.cancel_fullscreen_exit();
        self.hover(None, None, Modifiers::default());
        if let Some((Target::Child(route), button)) = self.input.press.take() {
            if let Some(doc) = self.document(route) {
                doc.handle.send(ToContent::PointerUp { x: 0.0, y: 0.0, button, mods: Modifiers::default(), inside: false });
            }
        }
        let fingers = [self.input.touch_second.take(), Some(self.input.touch_id.get())];
        if let Some(Target::Child(route)) = self.input.touch.take() {
            if let Some(doc) = self.document(route) {
                for id in fingers.into_iter().flatten() {
                    doc.handle.send(ToContent::Touch { seq: 0, phase: TouchPhase::Cancel, id, x: 0.0, y: 0.0, mods: Modifiers::default(), cancelable: false });
                }
            }
        }
        self.input.wheel.replace(None);
        self.input.keys.borrow_mut().clear();
        self.input.select_intent.set(None);
        self.input.paused.set(true);
        // Only a control identified at the original click can regain focus.
        if self.captures_keyboard() && self.input.control.get().is_none() {
            self.input.focus(Target::Blocked);
        }
    }

    pub(in crate::gui) fn resume_input(&self) {
        self.input.paused.set(false);
    }

    pub(super) fn focused(&self, route: Route, scroll: Point) -> Option<&Document> {
        if self.input.paused.get() || self.input.focus.get() != Target::Child(route) { return None; }
        if self.display.is_away(route) {
            // Scrolled away, by the user or as the on-screen keyboard came:
            // the field pressed keeps what is typed.
            return self.document(route).filter(|doc| match self.input.control.get() {
                Some(control) => doc.state.focused && doc.state.focus_control == Some(control),
                None => !doc.state.editing && doc.state.focus_control.is_none(),
            });
        }
        if !self.ready(route) || !self.display.current(scroll) { return None; }
        let doc = self.document(route)?;
        if let Some(control) = self.input.control.get() {
            // The clicked pixel can scroll out while part of the very same
            // control is still visible. Never substitute a different target.
            if !doc.state.focused || doc.state.focus_control != Some(control) { return None; }
            self.display.control(route, control.1)?;
        } else {
            // A missing or unrelated editor must not inherit the click.
            if doc.state.editing || doc.state.focus_control.is_some() { return None; }
            self.display.exposed(route, self.input.point.get())?;
        }
        Some(doc)
    }

    pub(super) fn take_select_intent(&self, route: Route, rect: Rect, scroll: Point) -> bool {
        self.input.take_select_intent(route, rect) && self.ready(route) && self.display.current(scroll)
            && self.display.exposed(route, self.input.point.get()).is_some()
    }

    /// The frame `route` says what the menu of the field under the user's long
    /// press offers. `None`: nobody pressed there.
    pub(super) fn take_field_menu(&self, route: Route) -> Option<FieldFrame> {
        self.input.take_field_intent(&self.input.menu_intent, route).then_some(FieldFrame(route))
    }

    /// May the frame `route` put a text on the clipboard?
    pub(super) fn take_copy(&self, route: Route) -> bool {
        self.input.take_field_intent(&self.input.copy_intent, route)
    }

    /// The text field that has the keyboard, in the document of a frame.
    #[cfg(any(test, target_os = "android"))]
    pub(in crate::gui) fn text_field(&self) -> Option<(FieldFrame, &FieldText)> {
        let Target::Child(route) = self.input.focus.get() else { return None };
        if self.input.paused.get() { return None; }
        Some((FieldFrame(route), self.document(route)?.text_field.as_deref()?))
    }

    /// What the on-screen keyboard wrote, for that field alone.
    #[cfg(any(test, target_os = "android"))]
    pub(in crate::gui) fn ime(&self, frame: FieldFrame, msg: ToContent, scroll: Point) {
        let Some(doc) = self.focused(frame.0, scroll) else { return };
        doc.touched.set(true);
        doc.handle.send(msg);
    }

    /// Where the pressed point of a frame out of the window is, in the page
    /// (document CSS px).
    #[cfg(any(test, target_os = "android"))]
    pub(in crate::gui) fn away_y(&self) -> Option<f32> {
        let Target::Child(mut route) = self.input.focus.get() else { return None };
        if !self.display.is_away(route) { return None; }
        let mut y = self.input.point.get().1;
        loop {
            let node = &self.nodes[self.position(route)?];
            y += node.spec.rect.y - node.document.as_ref()?.scroll.1;
            if node.owner.tab & super::CHILD == 0 { return Some(y); }
            route = node.owner;
        }
    }

    pub(in crate::gui) fn has_field(&self, frame: FieldFrame, scroll: Point) -> bool {
        self.focused(frame.0, scroll).is_some()
    }

    pub(in crate::gui) fn edit_field(&self, frame: FieldFrame, edit: FieldEdit, scroll: Point) {
        let Some(doc) = self.focused(frame.0, scroll) else { return };
        let now = Some((frame.0, Instant::now()));
        match edit {
            FieldEdit::Cut | FieldEdit::Copy => self.input.copy_intent.set(now),
            FieldEdit::SelectAll => self.input.menu_intent.set(now),
            FieldEdit::Paste(_) => {}
        }
        doc.touched.set(true);
        doc.handle.send(ToContent::EditField(edit));
    }

    /// True consumes the event, including stale input. Only lifecycle
    /// notifications are broadcast. Tab actions stay with the root.
    pub(in crate::gui) fn route(&self, msg: &ToContent, scroll: Point, root: Option<&ContentHandle>) -> bool {
        // Leaving another process's fullscreen never depends on it: the
        // browser takes Escape and unfullscreens the whole page.
        if matches!(msg, ToContent::ExitFullscreen) { self.begin_fullscreen_exit(); }
        if let ToContent::Key(key) = msg {
            if key.key == "Escape" && self.covering().is_some() {
                if key.pressed { self.exit_fullscreen(root); }
                return true;
            }
        }
        match msg {
            ToContent::SetActive(_) | ToContent::Settings(_) | ToContent::TrimMemory
            | ToContent::Settle | ToContent::MemReport(_) | ToContent::ScrollHeld(_) | ToContent::ScrollFling { .. } => {
                if let ToContent::SetActive(active) = msg {
                    if *active { self.resume_input(); } else { self.cancel_input(); }
                }
                for node in &self.nodes {
                    let Some(doc) = node.document.as_ref() else { continue };
                    if let ToContent::SetActive(active) = msg {
                        doc.handle.send(ToContent::SetActive(*active && node.shown()));
                        doc.handle.send(ToContent::Throttle(!*active || node.far));
                    } else {
                        doc.handle.send(msg.clone());
                    }
                }
            }
            &ToContent::PointerLeave { mods } => {
                self.hover(None, root, mods);
                return true;
            }
            &ToContent::PointerDown { x, y, button, mods, click_count } => {
                self.input.hole.set(None);
                if let Some(hole) = self.hole_at((x, y), scroll) {
                    // Browser chrome: the parent renderer never sees this press.
                    self.input.wheel.replace(None);
                    self.hover(None, root, mods);
                    self.input.press.set(Some((Target::Blocked, button)));
                    if button == 0 && hole.retry { self.input.hole.set(Some((hole.key, (x, y)))); }
                    return true;
                }
                let target = self.target((x, y), scroll);
                self.input.wheel.replace(None);
                self.hover(Some(target), root, mods);
                let click_count = if self.input.focus.get() == target { click_count } else { 1 };
                self.input.focus(target);
                self.input.control.set(None);
                self.input.select_intent.set(None);
                self.input.menu_intent.set(None);
                self.input.press.set(Some((target, button)));
                if let Target::Child(route) = target {
                    if let Some(layer) = self.display.layer(route) {
                        self.input.point.set(self.display.document_point(layer, x, y));
                        if button == 0 { self.input.select_intent.set(Some((route, Instant::now()))); }
                        if button == 2 { self.input.menu_intent.set(Some((route, Instant::now()))); }
                    }
                    if let Some((doc, x, y)) = self.at(route, x, y) {
                        doc.touched.set(true);
                        doc.handle.send(ToContent::PointerDown { x, y, button, mods, click_count });
                    }
                }
                return target != Target::Root;
            }
            &ToContent::PointerUp { x, y, button, mods, inside } => {
                let Some((owner, pressed)) = self.input.press.take() else { return true };
                if let Some((key, (x0, y0))) = self.input.hole.take() {
                    let tap = pressed == button && inside && (x - x0).hypot(y - y0) <= TAP_SLOP;
                    if tap && self.hole_at((x, y), scroll).is_some_and(|h| h.key == key) {
                        self.input.retry.set(Some(key));
                    }
                    return true;
                }
                if pressed != button { return true; }
                let over_owner = inside && self.target((x, y), scroll) == owner;
                let cancel = ToContent::PointerUp { x: 0.0, y: 0.0, button, mods: Modifiers::default(), inside: false };
                match owner {
                    Target::Root if over_owner => return false,
                    Target::Root => if let Some(h) = root { h.send(cancel); },
                    Target::Child(route) if over_owner => {
                        if let Some((doc, x, y)) = self.at(route, x, y) {
                            doc.handle.send(ToContent::PointerUp { x, y, button, mods, inside: true });
                        }
                    }
                    Target::Child(route) => if let Some(doc) = self.document(route) { doc.handle.send(cancel); },
                    Target::Blocked => {}
                }
                return true;
            }
            &ToContent::PointerMove { x, y, mods } => {
                if self.hole_at((x, y), scroll).is_some() {
                    self.hover(None, root, mods);
                    return true;
                }
                let target = self.target((x, y), scroll);
                if self.input.press.get().is_some_and(|(owner, _)| owner != target) {
                    self.hover(None, root, mods);
                    return true;
                }
                self.hover(Some(target), root, mods);
                if let Target::Child(route) = target {
                    if let Some((doc, x, y)) = self.at(route, x, y) {
                        doc.handle.send(ToContent::PointerMove { x, y, mods });
                    }
                }
                return target != Target::Root;
            }
            &ToContent::Touch { seq, phase, id, x, y, mods, cancelable } => return self.route_touch(seq, phase, id, (x, y), mods, cancelable, scroll),
            &ToContent::TouchPointerCancel { id, mods } => {
                return match self.input.touch.get() {
                    Some(Target::Root) => false,
                    Some(Target::Child(route)) => {
                        if let Some(doc) = self.document(route) { doc.handle.send(ToContent::TouchPointerCancel { id, mods }); }
                        true
                    }
                    _ => true,
                };
            }
            #[cfg(any(test, target_os = "android"))]
            &ToContent::TouchScroll { x, y, dx, dy } => {
                let Some(route) = self.input.drag.get() else { return false };
                if let (Some(p), Some(doc)) = (self.display.layer(route), self.document(route)) {
                    let (x, y) = self.display.point(p, x, y);
                    // The axis is latched on the screen; the child then
                    // moves so that its content follows the finger.
                    let step = crate::gui::touch::frame_step(self.input.vertical.get(), dx, dy);
                    let turns = self.turns(route);
                    let (dx, dy) = into_frame(&turns, step);
                    let (dx, dy) = if dx.is_finite() && dy.is_finite() { (dx, dy) } else { step };
                    self.input.allowance(route, step, turns);
                    doc.touched.set(true);
                    doc.handle.send(ToContent::TouchScroll {
                        x: x.clamp(0.0, doc.view.viewport.width),
                        y: y.clamp(0.0, doc.view.viewport.height), dx, dy,
                    });
                    return true;
                }
            }
            &ToContent::Wheel { x, y, dx, dy, mods, scrolled, precise } => {
                self.input.select_intent.set(None);
                let target = self.target((x, y), scroll);
                if !dx.is_finite() || !dy.is_finite() { return true; }
                if let Target::Child(route) = target {
                    if let Some((doc, x, y)) = self.at(route, x, y) {
                        if !scrolled { self.input.allowance(route, (dx, dy), Vec::new()); }
                        doc.touched.set(true);
                        doc.handle.send(ToContent::Wheel { x, y, dx, dy, mods, scrolled, precise });
                    }
                } else {
                    self.input.wheel.replace(None);
                }
                return target != Target::Root;
            }
            ToContent::Key(_) | ToContent::Text(_) => {
                let target = self.input.focus.get();
                let child = match target {
                    Target::Root => None,
                    Target::Blocked => return true,
                    Target::Child(route) => {
                        let Some(doc) = self.focused(route, scroll) else {
                            self.input.keys.borrow_mut().clear();
                            return true;
                        };
                        Some(doc)
                    }
                };
                if let ToContent::Key(key) = msg {
                    if !self.input.key(key) { return true; }
                    if key.pressed {
                        self.input.select_intent.set(match target {
                            Target::Child(route) if !key.repeat && matches!(key.key.as_str(), "Enter" | " ") => Some((route, Instant::now())),
                            _ => None,
                        });
                    }
                }
                if let Some(doc) = child {
                    if let Some(input) = child_input(msg) { doc.touched.set(true); doc.handle.send(input); }
                    return true;
                }
            }
            ToContent::CopySelection if self.captures_keyboard() => return true,
            _ => {}
        }
        false
    }

    /// A finger event. The Start picks the document under the finger and the
    /// rest of the sequence follows it, wherever the finger goes; a frame
    /// that is not ready, a placeholder or a revoked child gets nothing.
    /// True consumes the message.
    #[allow(clippy::too_many_arguments)]
    fn route_touch(&self, seq: u32, phase: TouchPhase, id: u32, (x, y): Point, mods: Modifiers, cancelable: bool, scroll: Point) -> bool {
        let input = &self.input;
        let joins = phase == TouchPhase::Start && input.touch_joins.take();
        if joins {
            input.touch_second.set(Some(id));
        }
        if phase == TouchPhase::Start && !joins {
            input.touch_sent.set(false);
            input.touch_second.set(None);
            let previous = input.touch_id.replace(id);
            // A new sequence supersedes one that never ended.
            if let Some(Target::Child(old)) = input.touch.take() {
                if let Some(doc) = self.document(old) {
                    doc.handle.send(ToContent::Touch { seq: 0, phase: TouchPhase::Cancel, id: previous, x: 0.0, y: 0.0, mods, cancelable: false });
                }
            }
            let target = if self.hole_at((x, y), scroll).is_some() { Target::Blocked } else { self.target((x, y), scroll) };
            return match target {
                Target::Root => {
                    input.touch.set(Some(Target::Root));
                    input.touch_sent.set(true);
                    false
                }
                Target::Child(route) => {
                    match self.at(route, x, y) {
                        Some((doc, x, y)) => {
                            doc.touched.set(true);
                            doc.handle.send(ToContent::Touch { seq, phase, id, x, y, mods, cancelable });
                            input.touch.set(Some(target));
                            input.touch_sent.set(true);
                        }
                        None => input.touch.set(Some(Target::Blocked)),
                    }
                    true
                }
                Target::Blocked => {
                    input.touch.set(Some(Target::Blocked));
                    true
                }
            };
        }
        let ends = matches!(phase, TouchPhase::End | TouchPhase::Cancel);
        let latched = input.touch.get();
        if ends {
            // The sequence goes on while the other finger is down.
            match input.touch_second.take() {
                Some(other) if id == input.touch_id.get() => input.touch_id.set(other),
                Some(other) if id == other => {}
                other => {
                    input.touch_second.set(other);
                    if other.is_none() { input.touch.set(None); }
                }
            }
        }
        match latched {
            Some(Target::Root) => {
                input.touch_sent.set(true);
                false
            }
            Some(Target::Child(route)) => {
                let sent = match self.at(route, x, y) {
                    Some((doc, x, y)) => {
                        doc.touched.set(true);
                        doc.handle.send(ToContent::Touch { seq, phase, id, x, y, mods, cancelable });
                        true
                    }
                    // The frame moved or is not ready: the child must still
                    // see the sequence end.
                    None if ends => {
                        if let Some(doc) = self.document(route) {
                            doc.handle.send(ToContent::Touch { seq, phase: TouchPhase::Cancel, id, x: 0.0, y: 0.0, mods, cancelable: false });
                        }
                        false
                    }
                    None => false,
                };
                input.touch_sent.set(sent);
                true
            }
            _ => {
                input.touch_sent.set(false);
                true
            }
        }
    }

    pub(super) fn scroll_by(&mut self, app: &mut App, pos: usize, dx: f32, dy: f32) {
        let Some(tab) = app.tab() else { return };
        let Some(route) = self.nodes[pos].route() else { return };
        // An Android drag moves the page between compositions. The gesture
        // allowance below still bounds what a child can hand back.
        #[cfg(not(target_os = "android"))]
        if !self.display.current(tab.scroll) || self.display.interactive(route) != Some(true) { return; }
        let locks = (tab.state.scroll_lock_x, tab.state.scroll_lock_y);
        self.chain(pos, route, (dx, dy), locks);
    }

    /// Scroll the child at `pos` by what it could not use itself, then its
    /// owners, then the page. `rest` stays in gesture space (see `Wheel`).
    fn chain(&mut self, pos: usize, route: Route, asked: Point, locks: (bool, bool)) {
        let (mut rest, turns) = self.input.consume(route, asked.0, asked.1);
        // Chain only the unconsumed portion up the browser's owner tree.
        let mut current = pos;
        for level in 0..self.nodes.len() {
            if rest == (0.0, 0.0) { return; }
            let node = &mut self.nodes[current];
            let Some(doc) = node.document.as_mut() else { return };
            let turns = &turns[level.min(turns.len())..];
            let (dx, dy) = into_frame(turns, rest);
            let (x, y) = doc.scroll;
            let (mx, my) = doc.bounds();
            let (nx, rx) = step(x, mx, dx, doc.state.scroll_lock_x);
            let (ny, ry) = step(y, my, dy, doc.state.scroll_lock_y);
            if (nx, ny) != (x, y) { doc.scroll_to(nx, ny); }
            rest = within(out_of_frame(turns, (rx, ry)), rest);
            let owner = node.owner;
            if owner.tab & super::CHILD == 0 {
                let dx = if locks.0 { 0.0 } else { rest.0 };
                let dy = if locks.1 { 0.0 } else { rest.1 };
                if dx != 0.0 || dy != 0.0 { self.input.root_scroll.set(Some((dx, dy))); }
                return;
            }
            let Some(parent) = self.position(owner) else { return };
            current = parent;
        }
    }

    // Restore the tree to the tab before app.scroll_by triggers a hover refresh.
    pub(in crate::gui) fn take_root_scroll(&self) -> Option<Point> {
        self.input.root_scroll.take()
    }
}

// Do not clone the system clipboard or forward arbitrary UI messages.
fn child_input(msg: &ToContent) -> Option<ToContent> {
    match msg {
        ToContent::Text(text) => Some(ToContent::Text(text.clone())),
        ToContent::Key(k) => Some(ToContent::Key(KeyInput {
            key: k.key.clone(), code: k.code.clone(), text: k.text.clone(), mods: k.mods,
            repeat: k.repeat, pressed: k.pressed, clipboard: None,
        })),
        _ => None,
    }
}

fn step(at: f32, max: f32, delta: f32, locked: bool) -> (f32, f32) {
    if locked { return (at, delta); }
    let (low, high) = (max.min(0.0), max.max(0.0));
    let start = at.clamp(low, high);
    // All of it fits: nothing is left over, not even the rounding of the sum,
    // which would hand the rest of a touch gesture to the page.
    if (low..=high).contains(&(start + delta)) { return (start + delta, 0.0); }
    let next = (start + delta).clamp(low, high);
    let used = (next - start).clamp(delta.min(0.0), delta.max(0.0));
    (next, delta - used)
}

#[cfg(test)]
mod tests {
    mod exit_press;

    use super::super::view::Display;
    use super::super::{FrameLoad, Node};
    use super::*;
    use crate::gui::content::{Frame, Pixels, ViewSize};
    use rabbithole_engine::gfx::Color;
    use rabbithole_engine::net::{Request, Url};
    use rabbithole_engine::{RemoteAnchor, RemoteFrame};
    use std::sync::Arc;

    const CHILD: Route = Route { tab: 1 << 63, epoch: 7 };
    const NEXT: Route = Route { tab: 1 << 63, epoch: 8 };

    #[test]
    fn retired_child_keeps_queued_input_from_the_root() {
        let tree = Tree::default();
        let scroll = (0.0, 0.0);
        let mods = Modifiers::default();
        let root = PageState { editing: true, focused: true, wheel_listeners: true, ..Default::default() };
        let mut state = tree.root_state(root);
        tree.input.focus(Target::Child(CHILD));
        tree.input.press.set(Some((Target::Child(CHILD), 0)));
        tree.input.revoke(CHILD);
        tree.update_focus(&mut state);
        assert!(tree.captures_keyboard());
        assert!(!state.editing && !state.focused && state.wheel_listeners);
        assert!(tree.route(&ToContent::Text("typed".into()), scroll, None));
        assert!(tree.route(&ToContent::PointerUp { x: 1.0, y: 1.0, button: 0, mods, inside: true }, scroll, None));
        assert!(tree.route(&ToContent::CopySelection, scroll, None));
        let press = ToContent::PointerDown { x: 1.0, y: 1.0, button: 0, mods, click_count: 1 };
        assert!(!tree.route(&press, scroll, None));
        tree.update_focus(&mut state);
        assert_eq!(state, root);
        assert!(!tree.route(&ToContent::Text("typed".into()), scroll, None));
        tree.cancel_input();
        assert!(tree.route(&ToContent::PointerUp { x: 1.0, y: 1.0, button: 0, mods, inside: true }, scroll, None));
    }

    #[test]
    fn select_needs_recent_single_use_activation_on_the_same_control_and_epoch() {
        let input = Input::default();
        let rect = Rect::new(1.0, 1.0, 10.0, 10.0);
        input.focus(Target::Child(CHILD));
        input.point.set((5.0, 5.0));
        assert!(!input.take_select_intent(CHILD, rect));
        input.select_intent.set(Some((CHILD, Instant::now())));
        assert!(!input.take_select_intent(NEXT, rect));
        assert!(!input.take_select_intent(CHILD, rect.translate(10.0, 0.0)));
        assert!(input.take_select_intent(CHILD, rect));
        assert!(!input.take_select_intent(CHILD, rect));
        input.select_intent.set(Some((CHILD, Instant::now() - Duration::from_secs(2))));
        assert!(!input.take_select_intent(CHILD, rect));
        input.select_intent.set(Some((CHILD, Instant::now())));
        input.revoke(CHILD);
        input.focus(Target::Child(NEXT));
        assert!(!input.take_select_intent(NEXT, rect));
    }

    #[test]
    fn pausing_keeps_only_the_clicked_control_and_clears_held_keys() {
        let tree = Tree::default();
        let input = &tree.input;
        let rect = Rect::new(1.0, 1.0, 10.0, 10.0);
        input.focus(Target::Child(CHILD));
        input.point.set((4.0, 4.0));
        input.bind_control(Some((1, rect.translate(100.0, 0.0))));
        assert_eq!(input.control.get(), None);
        input.bind_control(Some((2, rect)));
        input.keys.borrow_mut().push("KeyA".into());
        tree.cancel_input();
        assert!(input.paused.get() && input.keys.borrow().is_empty());
        tree.resume_input();
        input.bind_control(Some((3, rect)));
        assert_eq!(input.control.get(), Some((2, rect)));
        input.revoke(CHILD);
        tree.resume_input();
        assert_eq!(input.focus.get(), Target::Blocked);
        assert!(input.control.get().is_none());
    }

    #[test]
    fn key_repeats_and_releases_cannot_cross_epochs() {
        let input = Input::default();
        let mut key = KeyInput { pressed: true, code: "KeyA".into(), ..Default::default() };
        input.focus(Target::Child(CHILD));
        assert!(input.key(&key));
        key.repeat = true;
        assert!(input.key(&key));
        input.revoke(CHILD);
        input.focus(Target::Child(NEXT));
        assert!(!input.key(&key));
        key.pressed = false;
        key.repeat = false;
        assert!(!input.key(&key));
    }

    #[test]
    fn keyboard_routing_preserves_text_but_excludes_clipboard_and_commands() {
        let key = KeyInput { pressed: true, key: "v".into(), clipboard: Some("private".into()), ..Default::default() };
        let Some(ToContent::Key(key)) = child_input(&ToContent::Key(key)) else { panic!("missing key") };
        assert_eq!(key.key, "v");
        assert_eq!(key.clipboard, None);
        assert!(matches!(child_input(&ToContent::Text("á".into())), Some(ToContent::Text(s)) if s == "á"));
        assert!(child_input(&ToContent::Eval("1".into())).is_none());
        assert!(child_input(&ToContent::CopySelection).is_none());
    }

    #[test]
    fn wheel_replies_require_a_recent_matching_gesture_and_cannot_replay_it() {
        let input = Input::default();
        let zero = (0.0, 0.0);
        assert_eq!(input.consume(CHILD, 1.0, 2.0).0, zero);
        input.allowance(CHILD, (-12.0, 40.0), Vec::new());
        assert_eq!(input.consume(NEXT, -12.0, 40.0).0, zero);
        assert_eq!(input.consume(CHILD, f32::NAN, 1.0).0, zero);
        assert_eq!(input.consume(CHILD, 4.0, -30.0).0, zero);
        assert_eq!(input.consume(CHILD, -80.0, 5.0).0, (-12.0, 5.0));
        assert_eq!(input.consume(CHILD, -1.0, 90.0).0, (0.0, 35.0));
        assert_eq!(input.consume(CHILD, -12.0, 40.0).0, zero);
        input.allowance(CHILD, (0.0, 20.0), Vec::new());
        input.revoke(CHILD);
        assert_eq!(input.consume(CHILD, 0.0, 20.0).0, zero);
        input.wheel.replace(Some(Wheel { route: CHILD, remaining: (1.0, 1.0), at: Instant::now() - Duration::from_secs(2), turns: Vec::new() }));
        assert_eq!(input.consume(CHILD, 1.0, 1.0).0, zero);
    }

    fn finger(phase: TouchPhase, x: f32, y: f32) -> ToContent {
        ToContent::Touch { seq: 1, phase, id: 3, x, y, mods: Modifiers::default(), cancelable: true }
    }

    #[test]
    fn a_touch_start_over_the_root_latches_the_whole_sequence_to_it() {
        let tree = Tree::default();
        let scroll = (0.0, 0.0);
        assert!(!tree.route(&finger(TouchPhase::Start, 5.0, 5.0), scroll, None));
        assert!(tree.touch_delivered());
        assert_eq!(tree.input.touch.get(), Some(Target::Root));
        assert!(!tree.route(&finger(TouchPhase::Move, 900.0, -40.0), scroll, None), "wherever the finger goes");
        assert!(tree.touch_delivered());
        let cancel = ToContent::TouchPointerCancel { id: 3, mods: Modifiers::default() };
        assert!(!tree.route(&cancel, scroll, None));
        assert!(!tree.route(&finger(TouchPhase::End, 1.0, 1.0), scroll, None));
        assert_eq!(tree.input.touch.get(), None);
        // Without a sequence nothing is delivered.
        assert!(tree.route(&finger(TouchPhase::Move, 1.0, 1.0), scroll, None));
        assert!(!tree.touch_delivered());
        assert!(tree.route(&cancel, scroll, None));
    }

    #[test]
    fn a_revoked_child_gets_no_more_of_its_sequence() {
        let tree = Tree::default();
        let scroll = (0.0, 0.0);
        tree.input.touch.set(Some(Target::Child(CHILD)));
        tree.input.touch_id.set(3);
        // Its document is gone: consumed, delivered to nobody (the UI must not wait).
        assert!(tree.route(&finger(TouchPhase::Move, 1.0, 1.0), scroll, None));
        assert!(!tree.touch_delivered());
        tree.input.revoke(CHILD);
        assert_eq!(tree.input.touch.get(), Some(Target::Blocked));
        assert!(tree.route(&finger(TouchPhase::Move, 1.0, 1.0), scroll, None));
        assert!(!tree.touch_delivered());
        assert!(tree.route(&finger(TouchPhase::End, 1.0, 1.0), scroll, None));
        assert_eq!(tree.input.touch.get(), None);
        // A child that is not revoked is another one: untouched.
        tree.input.touch.set(Some(Target::Child(NEXT)));
        tree.input.revoke(CHILD);
        assert_eq!(tree.input.touch.get(), Some(Target::Child(NEXT)));
    }

    #[test]
    fn answers_count_only_from_the_document_that_took_the_finger() {
        let tree = Tree::default();
        assert!(tree.accepts_touch_ack(None), "no sequence yet: the root");
        assert!(!tree.accepts_touch_ack(Some(CHILD)));
        tree.input.touch.set(Some(Target::Root));
        assert!(tree.accepts_touch_ack(None));
        assert!(!tree.accepts_touch_ack(Some(CHILD)));
        tree.input.touch.set(Some(Target::Child(CHILD)));
        assert!(tree.accepts_touch_ack(Some(CHILD)));
        assert!(!tree.accepts_touch_ack(Some(NEXT)), "a replaced renderer");
        assert!(!tree.accepts_touch_ack(None), "the root cannot answer for a child");
    }

    #[test]
    fn a_pull_over_frames_needs_every_document_at_its_top() {
        let root = || frame((300.0, 3000.0), Vec::new());
        let word = |tree: &Tree, root: &Frame, said| tree.pull_word(Some(root), (50.0, 50.0), (0.0, 0.0), said);
        let tree = Tree::default();
        assert_eq!(word(&tree, &root(), Some(true)), (false, Some(true)), "the page's own finger");
        let (mut tree, routes, _in) = nest(&[(None, (300.0, 900.0)), (None, (300.0, 900.0))]);
        tree.input.touch.set(Some(Target::Child(routes[1])));
        assert_eq!(word(&tree, &root(), None), (true, None));
        assert_eq!(word(&tree, &root(), Some(false)), (true, Some(false)));
        assert_eq!(word(&tree, &root(), Some(true)), (true, Some(true)));
        let box_ = (Rect::new(0.0, 0.0, 200.0, 200.0), false, false, true);
        assert_eq!(word(&tree, &frame((300.0, 3000.0), vec![box_]), Some(true)), (true, Some(false)), "a scroller of the page nobody asked");
        tree.nodes[0].document.as_mut().unwrap().scroll.1 = 20.0;
        assert_eq!(word(&tree, &root(), Some(true)), (true, Some(false)), "the outer frame has something above");
        tree.nodes[0].document.as_mut().unwrap().scroll.1 = 0.0;
        tree.nodes[0].document.as_mut().unwrap().state.overscroll_kept = true;
        assert_eq!(word(&tree, &root(), Some(true)), (true, Some(false)));
        tree.input.touch.set(Some(Target::Blocked));
        assert_eq!(word(&tree, &root(), None), (true, Some(false)));
    }

    #[test]
    fn a_field_at_the_edge_of_its_frame_takes_text_and_a_covered_one_does_not() {
        const NOTHING: [usize; 4] = [0; 4];
        for scale in [1.0, 1.5, 2.625, 3.0, 3.5] {
            for top in [40.0, 40.4, 40.625] {
                for (x, y, scroll) in [(13.0, 20.0, 0.0), (13.23, 20.4, 0.0), (13.4, 20.23, 7.0), (13.7, 20.6, 7.3), (13.5, 20.5, 0.19)] {
                    let (rect, area) = (Rect::new(x, y, 80.3, 40.0), Rect::new(0.0, top, 400.0, 300.0));
                    let control = |over: [usize; 4], field: Rect| Display::staged_at(CHILD, rect, area, (0.0, scroll), scale, over).control(CHILD, field);
                    let (corner, whole) = (Rect::new(0.0, 0.0, 30.0, 20.0), Rect::new(0.0, 0.0, rect.w, rect.h));
                    let at = format!("{scale} {top} {x},{y} {scroll}");
                    // The first and the last pixels that the page gives whole to the
                    // frame and that the frame, placed on a whole pixel, reaches; with
                    // one to spare for a scroll between two pixels.
                    let (left, up) = (x * scale, top.floor() + y * scale - (scroll * scale).round());
                    let spare = usize::from((scroll * scale).fract() != 0.0);
                    let first = (left.ceil() as usize, up.ceil() as usize + spare);
                    let end = |from: f32, size: f32| (from.min(from.round()) + size * scale).floor() as usize - 1;
                    let last = (end(left, rect.w), end(up, rect.h) - spare);
                    for field in [corner, whole] {
                        assert!(control(NOTHING, field).is_some(), "{at} {field:?}");
                        // One pixel of the page over it, at an edge or inside.
                        for px in [first.0, first.0 + 9] {
                            for py in [first.1, first.1 + 9] {
                                assert!(control([px, py, 1, 1], field).is_none(), "{at} {field:?} {px},{py}");
                            }
                        }
                    }
                    assert!(control([last.0, last.1, 1, 1], whole).is_none(), "{at}");
                    assert!(control([last.0, last.1, 1, 1], corner).is_some(), "{at}: elsewhere in the frame");
                    assert!(Display::staged_at(CHILD, rect, area, (0.0, scroll), scale, NOTHING).control(NEXT, corner).is_none());
                }
            }
        }
    }

    #[test]
    fn the_touch_state_comes_from_the_document_of_the_sequence() {
        let tree = Tree::default();
        let root = PageState { touch_blocking: true, touch_listeners: true, ..Default::default() };
        assert_eq!(tree.touch_flags(root), (true, true));
        tree.input.touch.set(Some(Target::Root));
        assert_eq!(tree.touch_flags(root), (true, true));
        tree.input.touch.set(Some(Target::Child(CHILD)));
        assert_eq!(tree.touch_flags(root), (false, false), "a child that is gone asks nothing");
    }

    /// The map of a frame its owner rotates by `degrees` and scales by `by`:
    /// from the owner's px to the frame's (`Placement.warp`).
    fn warp(degrees: f32, by: f32) -> Option<[f32; 6]> {
        let (s, c) = degrees.to_radians().sin_cos();
        Some([c / by, -s / by, s / by, c / by, 0.0, 0.0])
    }

    fn frame(content: (f32, f32), containers: Vec<(Rect, bool, bool, bool)>) -> Frame {
        Frame {
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            remote_revision: 0,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            mattes: Default::default(),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            backdrop: Default::default(),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            unders: Default::default(),
            #[cfg(target_os = "android")]
            hold_scroll: false,
            #[cfg(target_os = "android")]
            remote_revision: 0,
            seq: 1, canvas: Arc::new(Pixels::from_slice(1, 1, &[0])), tiles: None, origin: (0.0, 0.0), scale: 1.0,
            scroll: (0.0, 0.0), content, min_scroll_x: 0.0, background: Color::WHITE, layers: Vec::new(), video: Vec::new(),
            raster_timing: None, scroll_containers: Arc::new(containers), touch_areas: Default::default(), blocked_buttons: Arc::default(),
        }
    }

    /// Takes what a frame's document was sent since the last look.
    type Inbox = Box<dyn Fn() -> Vec<ToContent>>;

    /// A chain of nested frames (the first owned by the page), 300 px square,
    /// each drawn with its warp over documents of the given sizes.
    fn nest(levels: &[(Option<[f32; 6]>, (f32, f32))]) -> (Tree, Vec<Route>, Vec<Inbox>) {
        let mut tree = Tree::default();
        let (mut routes, mut inboxes) = (Vec::new(), Vec::new());
        let mut owner = Route { tab: 1, epoch: 1 };
        for (at, &(_, content)) in levels.iter().enumerate() {
            let (handle, inbox) = ContentHandle::detached(super::super::CHILD | (at as u64 + 1), at as u64 + 2, None);
            let route = Route::of(&handle);
            let url = Url::parse_absolute("https://child.test/").unwrap();
            let area = Rect::new(0.0, 0.0, 300.0, 300.0);
            let spec = RemoteFrame {
                name: String::new(), id: 1, navigation: 1, request: Arc::new(Request::get(url.clone())), placement_only: true,
                anchor: RemoteAnchor::Document, rect: area, clip: area, interactive: true, warped: false, ancestors: Vec::new(),
                frame_policy: Vec::new(), scripts_disabled: false, margins: Default::default(), forms_disabled: false, origin_sandboxed: false, sandbox_flags: 0,
                popups_disabled: false, apps_disabled: false, top_disabled: false, top_unasked: false, containers: Vec::new(), fullscreen: false, dark: false,
            };
            let document = Document {
                handle, owner_scale: 1.0, url: Some(url), view: ViewSize::new(300, 300, 1.0), scroll: (0.0, 0.0), sharpened: None, frame: Some(frame(content, Vec::new())),
                state: PageState::default(), text_field: None, revision: 0, handoffs: 0, retry: None, touched: Default::default(),
                first_url: None, started: Instant::now(),
            };
            tree.nodes.push(Node {
                owner, spec, delegation: Default::default(), fullscreen: Default::default(), fullscreen_deadline: None, document: Some(document), load: FrameLoad::new(Instant::now()), stopped: None,
                far: false, distant: false, distance: 0.0, evicted: None, held: Vec::new(), restoring: false, waiting: None,
            });
            owner = route;
            routes.push(route);
            inboxes.push(Box::new(inbox) as Inbox);
        }
        let staged: Vec<_> = routes.iter().zip(levels).map(|(&route, &(warp, _))| (route, warp)).collect();
        tree.display = Display::staged(&staged, 300);
        (tree, routes, inboxes)
    }

    #[test]
    fn a_frame_gets_the_paste_of_the_field_pressed_in_it_and_no_other() {
        let (tree, routes, inboxes) = nest(&[(None, FITS)]);
        let (route, mods, zero) = (routes[0], Modifiers::default(), (0.0, 0.0));
        let pasted = || inboxes[0]().into_iter().filter(|m| matches!(m, ToContent::EditField(_))).count();
        assert!(tree.take_field_menu(route).is_none(), "nobody pressed");
        let press = |button| assert!(tree.route(&ToContent::PointerDown { x: 50.0, y: 50.0, button, mods, click_count: 1 }, zero, None));
        press(0);
        assert!(tree.take_field_menu(route).is_none(), "that was no long press");
        press(2);
        assert!(tree.take_field_menu(NEXT).is_none());
        let frame = tree.take_field_menu(route).expect("its menu");
        assert!(tree.take_field_menu(route).is_none(), "one menu for one press");
        assert!(tree.has_field(frame, zero));
        tree.edit_field(frame, FieldEdit::Paste("text".into()), zero);
        assert_eq!(pasted(), 1);
        assert!(!tree.take_copy(route), "a paste copies nothing");
        // A copy writes once; the menu comes back once after `Select all`.
        tree.edit_field(frame, FieldEdit::Copy, zero);
        assert!(tree.take_copy(route) && !tree.take_copy(route));
        tree.edit_field(frame, FieldEdit::SelectAll, zero);
        assert!(tree.take_field_menu(route).is_some() && tree.take_field_menu(route).is_none());
        assert_eq!(pasted(), 2);
        // The keyboard went elsewhere, or the document is another one.
        tree.input.focus(Target::Root);
        tree.edit_field(frame, FieldEdit::Paste("text".into()), zero);
        press(2);
        tree.edit_field(FieldFrame(NEXT), FieldEdit::Paste("text".into()), zero);
        tree.input.menu_intent.set(Some((route, Instant::now() - Duration::from_secs(6))));
        assert!(tree.take_field_menu(route).is_none(), "too late");
        assert_eq!(pasted(), 0);
    }

    #[test]
    fn the_keyboard_writes_in_the_frame_pressed_even_out_of_the_window() {
        use rabbithole_engine::ime::{ImeEdit, TextInput};
        let (mut tree, routes, inboxes) = nest(&[(None, FITS)]);
        let (route, zero) = (routes[0], (0.0, 0.0));
        let text = || Some(Box::new(FieldText { field: 1, session: 0, n: 0, input: TextInput::default() }));
        let edit = || ToContent::Ime { field: 1, session: 1, n: 1, edit: ImeEdit::Finish };
        let typed = || inboxes[0]().into_iter().filter(|m| matches!(m, ToContent::Ime { .. })).count();
        // It has a field, and says so: nobody pressed there.
        tree.nodes[0].document.as_mut().unwrap().text_field = text();
        assert!(tree.text_field().is_none());
        tree.ime(FieldFrame(route), edit(), zero);
        assert_eq!(typed(), 0);
        tree.input.focus(Target::Child(route));
        let frame = tree.text_field().expect("pressed").0;
        tree.ime(frame, edit(), zero);
        tree.ime(FieldFrame(NEXT), edit(), zero);
        assert_eq!(typed(), 1);
        // The keyboard leaves the frame below the window.
        tree.display = Display::staged(&[], 300);
        tree.display.put_away(route);
        let mut state = PageState::default();
        tree.update_focus(&mut state);
        assert!(state.focused && tree.text_field().is_some());
        tree.ime(frame, edit(), zero);
        assert_eq!(typed(), 1);
        assert_eq!(tree.away_y(), Some(tree.input.point.get().1));
        // Gone for another reason: nothing more goes there.
        tree.display = Display::staged(&[], 300);
        tree.update_focus(&mut state);
        assert!(!state.focused && tree.text_field().is_none());
        tree.ime(frame, edit(), zero);
        assert_eq!(typed(), 0);
    }

    /// The last scroll step the frame was sent.
    fn sent(inbox: &Inbox) -> Point {
        inbox().into_iter().filter_map(|m| match m {
            ToContent::TouchScroll { dx, dy, .. } | ToContent::Wheel { dx, dy, .. } => Some((dx, dy)),
            _ => None,
        }).last().expect("the frame got no scroll step")
    }

    #[track_caller]
    fn near(got: Point, want: Point) {
        assert!((got.0 - want.0).abs() < 0.01 && (got.1 - want.1).abs() < 0.01, "got {got:?}, want {want:?}");
    }

    const FITS: (f32, f32) = (300.0, 300.0);

    /// One finger step over the innermost frame: what it is sent, and, with
    /// every document at its end, what reaches the page.
    fn drag(levels: &[(Option<[f32; 6]>, (f32, f32))], step: Point) -> (Point, Point) {
        let (mut tree, routes, inboxes) = nest(levels);
        let leaf = routes.len() - 1;
        tree.input.drag.set(Some(routes[leaf]));
        tree.input.vertical.set(step.1 != 0.0);
        let msg = ToContent::TouchScroll { x: 100.0, y: 100.0, dx: step.0, dy: step.1 };
        assert!(tree.route(&msg, (0.0, 0.0), None));
        let got = sent(&inboxes[leaf]);
        tree.chain(leaf, routes[leaf], got, (false, false));
        (got, tree.input.root_scroll.take().unwrap_or_default())
    }

    // The maps are the ones Chrome 159 applies to a finger in frames of the
    // page's own process: content follows the finger.
    #[test]
    fn a_finger_scrolls_a_turned_or_scaled_frame_along_what_it_shows() {
        let cases = [
            (warp(0.0, 1.0), (0.0, 60.0), (0.0, 60.0)),
            (warp(90.0, 1.0), (0.0, 60.0), (60.0, 0.0)),
            (warp(90.0, 1.0), (60.0, 0.0), (0.0, -60.0)),
            (warp(180.0, 1.0), (0.0, 60.0), (0.0, -60.0)),
            (warp(30.0, 1.0), (0.0, 60.0), (30.0, 51.96)),
            (warp(0.0, 0.5), (0.0, 60.0), (0.0, 120.0)),
            (warp(0.0, 2.0), (60.0, 0.0), (30.0, 0.0)),
        ];
        for (map, step, child) in cases {
            let (got, page) = drag(&[(map, FITS)], step);
            near(got, child);
            // What the frame cannot use goes on as the finger moved.
            near(page, step);
        }
    }

    #[test]
    fn a_finger_step_goes_through_every_level_and_back() {
        // Turned a quarter in the page, then at half size inside that.
        let levels = [(warp(90.0, 1.0), FITS), (warp(0.0, 0.5), FITS)];
        let (got, page) = drag(&levels, (0.0, 60.0));
        near(got, (120.0, 0.0));
        near(page, (0.0, 60.0));
        // The middle frame can scroll 50 px along its x: it takes them, the
        // page the other 10 finger px.
        let (mut tree, routes, inboxes) = nest(&[(warp(90.0, 1.0), (350.0, 300.0)), (warp(0.0, 0.5), FITS)]);
        tree.input.drag.set(Some(routes[1]));
        tree.input.vertical.set(true);
        assert!(tree.route(&ToContent::TouchScroll { x: 100.0, y: 100.0, dx: 0.0, dy: 60.0 }, (0.0, 0.0), None));
        let got = sent(&inboxes[1]);
        tree.chain(1, routes[1], got, (false, false));
        near(tree.nodes[0].document.as_ref().unwrap().scroll, (50.0, 0.0));
        near(tree.input.root_scroll.take().unwrap(), (0.0, 10.0));
    }

    #[test]
    fn a_drag_the_frame_has_room_for_never_reaches_the_page() {
        const LONG: (f32, f32) = (4000.0, 4000.0);
        for map in [None, warp(90.0, 1.0), warp(30.0, 1.0), warp(0.0, 0.6), warp(0.0, 1.7)] {
            let (mut tree, routes, inboxes) = nest(&[(map, LONG)]);
            tree.nodes[0].document.as_mut().unwrap().scroll = (1000.0, 1000.0);
            tree.input.drag.set(Some(routes[0]));
            tree.input.vertical.set(true);
            // Device px of a finger at 2.625 px per CSS px.
            for n in 0..60 {
                let dy = [7.0, 3.0, 11.0, 1.0, 4.5][n % 5] / 2.625;
                assert!(tree.route(&ToContent::TouchScroll { x: 100.0, y: 100.0, dx: 0.0, dy }, (0.0, 0.0), None));
                let got = sent(&inboxes[0]);
                tree.chain(0, routes[0], got, (false, false));
                assert_eq!(tree.input.root_scroll.take(), None, "{map:?}, step {n}");
            }
            let at = tree.nodes[0].document.as_ref().unwrap().scroll;
            let moved = out_of_frame(&tree.turns(routes[0]), (at.0 - 1000.0, at.1 - 1000.0));
            near(moved, (0.0, 26.5 * 12.0 / 2.625));
        }
    }

    #[test]
    fn a_turned_frame_cannot_hand_back_more_than_the_finger_gave() {
        let (mut tree, routes, _inboxes) = nest(&[(warp(45.0, 0.25), FITS)]);
        tree.input.allowance(routes[0], (0.0, 14.0), tree.turns(routes[0]));
        for asked in [(1000.0, 0.0), (0.0, 1000.0), (-1000.0, -1000.0), (1000.0, 1000.0), (f32::MAX, f32::MAX), (f32::NAN, 1.0)] {
            tree.chain(0, routes[0], asked, (false, false));
        }
        let mut total = tree.input.root_scroll.take().unwrap_or_default();
        for _ in 0..8 {
            tree.chain(0, routes[0], (40.0, 40.0), (false, false));
            let more = tree.input.root_scroll.take().unwrap_or_default();
            total = (total.0 + more.0, total.1 + more.1);
        }
        assert!(total.0 == 0.0 && total.1 <= 14.001, "{total:?}");
    }

    #[test]
    fn a_map_that_cannot_be_followed_back_leaves_the_step_alone() {
        for map in [[0.0; 6], [1.0, 1.0, 1.0, 1.0, 0.0, 0.0], [f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0], [f32::INFINITY, 0.0, 0.0, 1.0, 0.0, 0.0]] {
            assert_eq!(Turn::of(Some(map)), Turn::NONE, "{map:?}");
        }
    }

    #[test]
    fn a_drag_is_taken_along_the_axis_the_finger_moves_in_a_turned_frame() {
        // A document wider than its box only, turned a quarter: it takes a
        // vertical drag and not a horizontal one.
        let (tree, routes, _inboxes) = nest(&[(warp(90.0, 1.0), (900.0, 300.0))]);
        let takes = |vertical| {
            // The point the map sends inside the frame is immaterial here.
            tree.begin_scroll((100.0, 100.0), (0.0, 0.0), vertical)
        };
        assert!(takes(true));
        assert_eq!(tree.input.drag.get(), Some(routes[0]));
        assert!(!takes(false));
        // A `vertical-rl` document scrolls to negative x.
        let (mut tree, routes, _inboxes) = nest(&[(None, (900.0, 300.0))]);
        tree.nodes[0].document.as_mut().unwrap().frame.as_mut().unwrap().min_scroll_x = -600.0;
        assert!(tree.begin_scroll((100.0, 100.0), (0.0, 0.0), false));
        assert_eq!(tree.input.drag.get(), Some(routes[0]));
        assert_eq!(step(-10.0, -600.0, -5.25, false), (-15.25, 0.0));
    }

    // Chrome 159 does not turn a wheel step for a turned frame, in its own
    // process or in another: the frame scrolls along its own axes.
    #[test]
    fn a_wheel_step_is_not_turned() {
        for map in [warp(90.0, 1.0), warp(30.0, 1.0), warp(0.0, 0.5), warp(0.0, 2.0)] {
            let (mut tree, routes, inboxes) = nest(&[(warp(180.0, 1.0), FITS), (map, FITS)]);
            let msg = ToContent::Wheel { x: 100.0, y: 100.0, dx: 0.0, dy: 60.0, mods: Modifiers::default(), scrolled: false, precise: false };
            assert!(tree.route(&msg, (0.0, 0.0), None));
            assert_eq!(sent(&inboxes[1]), (0.0, 60.0));
            tree.chain(1, routes[1], (0.0, 60.0), (false, false));
            assert_eq!(tree.input.root_scroll.take(), Some((0.0, 60.0)));
        }
    }

    #[test]
    fn wheel_chaining_passes_only_the_unconsumed_distance_to_the_owner() {
        assert_eq!(step(85.0, 100.0, 40.0, false), (100.0, 25.0));
        assert_eq!(step(10.0, 100.0, -20.0, false), (0.0, -10.0));
        assert_eq!(step(25.0, 100.0, 40.0, true), (25.0, 40.0));
        // A layout shrink cannot grant extra scroll to a parent.
        assert_eq!(step(200.0, 100.0, 40.0, false), (100.0, 40.0));
    }
}
