//! Input follows the browser's last composition. A missing, hidden or
//! replaced target cannot redirect a pending release or text to its owner.
//! Android adds touch drags: a drag latches to one child for its duration.

use super::placeholder::{Key, PLACEHOLDERS};
use super::view::Placement;
use super::{App, ContentHandle, Document, PageState, Route, ToContent, Tree};
use crate::gui::content::{KeyInput, TouchPhase};
use rabbithole_engine::dom::NodeId;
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

#[derive(Clone, Copy)]
struct Wheel {
    route: Route,
    remaining: Point,
    at: Instant,
}

#[derive(Default)]
pub(super) struct Input {
    root: Cell<PageState>,
    focus: Cell<Target>,
    point: Cell<Point>,
    control: Cell<Option<(NodeId, Rect)>>,
    paused: Cell<bool>,
    select_intent: Cell<Option<(Route, Instant)>>,
    hover: Cell<Option<Target>>,
    press: Cell<Option<(Target, u8)>>,
    keys: RefCell<Vec<String>>,
    /// A press on a placeholder and where it started (CSS px).
    hole: Cell<Option<(Key, Point)>>,
    retry: Cell<Option<Key>>,
    wheel: Cell<Option<Wheel>>,
    root_scroll: Cell<Option<Point>>,
    /// Where the finger of the current touch sequence goes, latched by its
    /// `Touch Start` for the whole sequence.
    touch: Cell<Option<Target>>,
    /// The last `Touch` Start or Move reached a renderer that will answer.
    touch_sent: Cell<bool>,
    /// The finger of the sequence (for the cancel a revoked child gets).
    touch_id: Cell<u32>,
    /// The child that took the current Android touch drag, if any.
    #[cfg(target_os = "android")]
    drag: Cell<Option<Route>>,
    #[cfg(target_os = "android")]
    vertical: Cell<bool>,
}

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

    pub(super) fn revoke(&self, route: Route) {
        let target = Target::Child(route);
        if self.focus.get() == target { self.focus(Target::Blocked); }
        if self.hover.get() == Some(target) { self.hover.set(None); }
        if let Some((owner, button)) = self.press.get() {
            if owner == target { self.press.set(Some((Target::Blocked, button))); }
        }
        if self.wheel.get().is_some_and(|w| w.route == route) { self.wheel.set(None); }
        if self.touch.get() == Some(target) { self.touch.set(Some(Target::Blocked)); }
        #[cfg(target_os = "android")]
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
    fn allowance(&self, route: Route, dx: f32, dy: f32) {
        let (x, y) = self.balance(route);
        self.wheel.set(Some(Wheel {
            route,
            remaining: ((x + dx).clamp(-4096.0, 4096.0), (y + dy).clamp(-4096.0, 4096.0)),
            at: Instant::now(),
        }));
    }

    fn balance(&self, route: Route) -> Point {
        self.wheel.get().filter(|w| w.route == route && w.at.elapsed() < Duration::from_secs(1))
            .map_or((0.0, 0.0), |w| w.remaining)
    }

    fn consume(&self, route: Route, dx: f32, dy: f32) -> Point {
        if !dx.is_finite() || !dy.is_finite() { return (0.0, 0.0); }
        let (x, y) = self.balance(route);
        let dx = dx.clamp(x.min(0.0), x.max(0.0));
        let dy = dy.clamp(y.min(0.0), y.max(0.0));
        if dx != 0.0 || dy != 0.0 {
            self.wheel.set(self.wheel.get().map(|w| Wheel { remaining: (x - dx, y - dy), ..w }));
        }
        (dx, dy)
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
        if !self.display.current(scroll) { return Target::Blocked; }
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
    #[cfg(target_os = "android")]
    pub(in crate::gui) fn touch_target(&self, css: Point, scroll: Point) -> Option<(u64, i32, i32)> {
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
        if !self.document(route)?.state.editing || !self.display.current(scroll) { return None; }
        self.display.exposed(route, self.input.point.get())
    }

    /// Pick the child that takes an Android touch drag. An unscrollable
    /// nested frame yields to its closest scrollable ancestor, even when
    /// both live in different processes.
    #[cfg(target_os = "android")]
    pub(in crate::gui) fn begin_scroll(&self, css: Point, scroll: Point, vertical: bool) -> bool {
        self.input.drag.set(None);
        self.input.wheel.set(None);
        self.input.vertical.set(vertical);
        let mut layer = self.display.hit(css.0, css.1, scroll);
        while let Some(hit) = layer.filter(|h| h.interactive) {
            let Some(pos) = self.position(hit.route) else { return false };
            let Some(doc) = &self.nodes[pos].document else { return false };
            let (mx, my) = doc.bounds();
            let viewport = if vertical { !doc.state.scroll_lock_y && my > 0.0 } else { !doc.state.scroll_lock_x && mx > 0.0 };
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

    /// May an answer from the root document count for the current sequence?
    #[cfg(any(test, target_os = "android"))]
    pub(in crate::gui) fn accepts_root_touch_ack(&self) -> bool {
        self.accepts_touch_ack(None)
    }

    /// The last Touch Start or Move reached a page that will answer it.
    #[cfg(any(test, target_os = "android"))]
    pub(in crate::gui) fn touch_delivered(&self) -> bool {
        self.input.touch_sent.get()
    }

    /// May an answer from `sender` (None: the root document) count for the
    /// current sequence? Only the document that took it can answer.
    #[cfg(any(test, target_os = "android"))]
    pub(super) fn accepts_touch_ack(&self, sender: Option<Route>) -> bool {
        match (self.input.touch.get(), sender) {
            (Some(Target::Child(owner)), Some(sender)) => owner == sender,
            (Some(Target::Child(_)), None) => false,
            (_, Some(_)) => false,
            (_, None) => true,
        }
    }

    pub(in crate::gui) fn root_state(&self, mut state: PageState) -> PageState {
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
                let child = self.document(route).filter(|_| self.display.interactive(route) != Some(false));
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

    pub(in crate::gui) fn captures_keyboard(&self) -> bool {
        self.input.focus.get() != Target::Root
    }

    pub(in crate::gui) fn captures_wheel(&self, css: Point, scroll: Point) -> bool {
        let target = self.target(css, scroll);
        if !matches!(target, Target::Child(_)) { self.input.wheel.set(None); }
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
        self.hover(None, None, Modifiers::default());
        if let Some((Target::Child(route), button)) = self.input.press.take() {
            if let Some(doc) = self.document(route) {
                doc.handle.send(ToContent::PointerUp { x: 0.0, y: 0.0, button, mods: Modifiers::default(), inside: false });
            }
        }
        if let Some(Target::Child(route)) = self.input.touch.take() {
            if let Some(doc) = self.document(route) {
                doc.handle.send(ToContent::Touch { seq: 0, phase: TouchPhase::Cancel, id: self.input.touch_id.get(), x: 0.0, y: 0.0, mods: Modifiers::default(), cancelable: false });
            }
        }
        self.input.wheel.set(None);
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
        if self.input.paused.get() || self.input.focus.get() != Target::Child(route)
            || !self.ready(route) || !self.display.current(scroll) { return None; }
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

    /// True consumes the event, including stale input. Only lifecycle
    /// notifications are broadcast. Tab actions stay with the root.
    pub(in crate::gui) fn route(&self, msg: &ToContent, scroll: Point, root: Option<&ContentHandle>) -> bool {
        // Leaving another process's fullscreen never depends on it: the
        // browser takes Escape and unfullscreens the whole page.
        if let ToContent::Key(key) = msg {
            if key.key == "Escape" && self.covering().is_some() {
                if key.pressed { self.exit_fullscreen(root); }
                return true;
            }
        }
        match msg {
            ToContent::SetActive(_) | ToContent::Settings(_) | ToContent::TrimMemory
            | ToContent::Settle | ToContent::MemReport(_) => {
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
                    self.input.wheel.set(None);
                    self.hover(None, root, mods);
                    self.input.press.set(Some((Target::Blocked, button)));
                    if button == 0 && hole.retry { self.input.hole.set(Some((hole.key, (x, y)))); }
                    return true;
                }
                let target = self.target((x, y), scroll);
                self.input.wheel.set(None);
                self.hover(Some(target), root, mods);
                let click_count = if self.input.focus.get() == target { click_count } else { 1 };
                self.input.focus(target);
                self.input.control.set(None);
                self.input.select_intent.set(None);
                self.input.press.set(Some((target, button)));
                if let Target::Child(route) = target {
                    if let Some(layer) = self.display.layer(route) {
                        self.input.point.set(self.display.document_point(layer, x, y));
                        if button == 0 { self.input.select_intent.set(Some((route, Instant::now()))); }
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
            #[cfg(target_os = "android")]
            &ToContent::TouchScroll { x, y, dx, dy } => {
                let Some(route) = self.input.drag.get() else { return false };
                if let (Some(p), Some(doc)) = (self.display.layer(route), self.document(route)) {
                    let (x, y) = self.display.point(p, x, y);
                    let (dx, dy) = crate::gui::touch::frame_step(self.input.vertical.get(), dx, dy);
                    self.input.allowance(route, dx, dy);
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
                        if !scrolled { self.input.allowance(route, dx, dy); }
                        doc.touched.set(true);
                        doc.handle.send(ToContent::Wheel { x, y, dx, dy, mods, scrolled, precise });
                    }
                } else {
                    self.input.wheel.set(None);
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
        if phase == TouchPhase::Start {
            input.touch_sent.set(false);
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
        if ends { input.touch.set(None); }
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
        let (mut dx, mut dy) = self.input.consume(route, dx, dy);
        // Chain only the unconsumed portion up the browser's owner tree.
        let mut current = pos;
        for _ in 0..self.nodes.len() {
            if dx == 0.0 && dy == 0.0 { return; }
            let node = &mut self.nodes[current];
            let Some(doc) = node.document.as_mut() else { return };
            let (x, y) = doc.scroll;
            let (mx, my) = doc.bounds();
            let (nx, rx) = step(x, mx, dx, doc.state.scroll_lock_x);
            let (ny, ry) = step(y, my, dy, doc.state.scroll_lock_y);
            if (nx, ny) != (x, y) { doc.scroll_to(nx, ny); }
            (dx, dy) = (rx, ry);
            let owner = node.owner;
            if owner.tab & super::CHILD == 0 {
                let dx = if tab.state.scroll_lock_x { 0.0 } else { dx };
                let dy = if tab.state.scroll_lock_y { 0.0 } else { dy };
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
    let next = (start + delta).clamp(low, high);
    let used = (next - start).clamp(delta.min(0.0), delta.max(0.0));
    (next, delta - used)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(input.consume(CHILD, 1.0, 2.0), zero);
        input.allowance(CHILD, -12.0, 40.0);
        assert_eq!(input.consume(NEXT, -12.0, 40.0), zero);
        assert_eq!(input.consume(CHILD, f32::NAN, 1.0), zero);
        assert_eq!(input.consume(CHILD, 4.0, -30.0), zero);
        assert_eq!(input.consume(CHILD, -80.0, 5.0), (-12.0, 5.0));
        assert_eq!(input.consume(CHILD, -1.0, 90.0), (0.0, 35.0));
        assert_eq!(input.consume(CHILD, -12.0, 40.0), zero);
        input.allowance(CHILD, 0.0, 20.0);
        input.revoke(CHILD);
        assert_eq!(input.consume(CHILD, 0.0, 20.0), zero);
        input.wheel.set(Some(Wheel { route: CHILD, remaining: (1.0, 1.0), at: Instant::now() - Duration::from_secs(2) }));
        assert_eq!(input.consume(CHILD, 1.0, 1.0), zero);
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
    fn the_touch_state_comes_from_the_document_of_the_sequence() {
        let tree = Tree::default();
        let root = PageState { touch_blocking: true, touch_listeners: true, ..Default::default() };
        assert_eq!(tree.touch_flags(root), (true, true));
        tree.input.touch.set(Some(Target::Root));
        assert_eq!(tree.touch_flags(root), (true, true));
        tree.input.touch.set(Some(Target::Child(CHILD)));
        assert_eq!(tree.touch_flags(root), (false, false), "a child that is gone asks nothing");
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
