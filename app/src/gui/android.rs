//! Android glue for the GUI (built only for `target_os = "android"`):
//! the `AndroidApp` handle, the content rectangle (status bar and soft
//! keyboard insets), touch gestures mapped onto the desktop input paths
//! (tap → click, drag and fling → UI-side page scrolling or
//! `TouchScroll` over inner containers, never `wheel` events, long press
//! → context menu) and the soft keyboard.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{KeyEvent, MouseButton, Touch, TouchPhase};
use winit::keyboard::{Key, NamedKey};

use rabbithole_engine::ime::ImeEdit;
use super::ime::Order;
use winit::event_loop::ActiveEventLoop;
use winit::platform::android::activity::AndroidApp;

use super::content::{ToContent, TouchPhase as Phase};
use super::crash;
use super::double_tap::{SLOP, TIMEOUT};
use super::touch::{self, fling_step, fling_velocity, touch_route, Gesture, Owner, TouchRoute, Verdict};
use super::{pull, App, UiFocus};

static ANDROID_APP: OnceLock<AndroidApp> = OnceLock::new();

/// Store the activity handle before `run` creates the event loop.
pub fn set_app(app: AndroidApp) {
    let _ = ANDROID_APP.set(app);
}

pub fn app() -> Option<&'static AndroidApp> {
    ANDROID_APP.get()
}

/// winit maps keys through Android's KeyCharacterMap, so Enter and Tab
/// arrive as the characters "\n" and "\t": give them their desktop
/// names (Enter submits the address bar and forms).
pub fn normalize_key(event: &mut KeyEvent) {
    let named = match &event.logical_key {
        Key::Character(c) if c.as_str() == "\n" || c.as_str() == "\r" => Some((NamedKey::Enter, "\r")),
        Key::Character(c) if c.as_str() == "\t" => Some((NamedKey::Tab, "\t")),
        _ => None,
    };
    if let Some((key, text)) = named {
        event.logical_key = Key::Named(key);
        if event.text.is_some() {
            event.text = Some(text.into());
        }
    }
}

/// Drag distance (logical px) before a touch becomes a scroll.
pub(super) const TOUCH_SLOP: f32 = 8.0;
/// Holding still this long opens the context menu.
const LONG_PRESS: Duration = Duration::from_millis(550);
/// Release velocity from the recent drag samples (see `touch::fling_velocity`).
fn release_velocity(samples: &[(Instant, f32, f32)], now: Instant) -> Option<(f32, f32)> {
    let aged: Vec<_> = samples.iter().map(|s| (now.saturating_duration_since(s.0).as_secs_f32(), s.1, s.2)).collect();
    fling_velocity(&aged)
}

/// One finger on the screen.
#[derive(Debug, Clone, Copy)]
pub(super) struct Finger {
    pub(super) id: u64,
    /// Where it went down (window-relative, inset applied).
    pub(super) start: PhysicalPosition<f64>,
    pub(super) last: PhysicalPosition<f64>,
    pub(super) down_at: Instant,
    pub(super) dragging: bool,
    /// The touch started over the page (drags scroll it).
    pub(super) on_page: bool,
    /// A menu was open on touch-down. It owns this gesture even outside
    /// the page viewport or when the finger subsequently leaves the menu.
    pub(super) popup: bool,
    /// A long press already fired (the release does nothing).
    pub(super) consumed: bool,
    /// The page sees this finger (`ToContent::Touch`): it went down on the
    /// page, not on a popup, and the pixels under it are current.
    pub(super) touching: bool,
    /// The finger left the tap slop (the decision may still be pending).
    pub(super) crossed: bool,
    /// Dominant axis of the movement at the slop crossing.
    pub(super) vertical: bool,
    /// The page owns the gesture: no scrolling, flings or long press.
    pub(super) page_owned: bool,
    /// The latest position (the held movement is applied from it).
    pub(super) pos: PhysicalPosition<f64>,
    /// Another finger was down with it: its release is no tap, and holding
    /// it no long press.
    pub(super) paired: bool,
    /// The top of the page was on screen as it went down (see `pull.rs`).
    pub(super) from_top: bool,
}

#[derive(Debug, Default)]
pub struct TouchState {
    /// One native window measurement for the current batch of events.
    window: std::cell::Cell<Option<WindowGeometry>>,
    pub(super) finger: Option<Finger>,
    /// The touch events of the finger (see `touch::Gesture`).
    pub(super) gesture: Option<Gesture>,
    /// A second finger on the page (see `two_fingers.rs`).
    pub(super) second: Option<super::two_fingers::Second>,
    /// When a pinch became the drag of the finger that stayed.
    pub(super) unpaired_at: Option<Instant>,
    /// Sequence number of the next gesture's first message: answers from an
    /// earlier gesture never match a later one.
    next_seq: u32,
    /// The tap's click is being delivered (its hover is still wanted).
    clicking: bool,
    /// A page press started on a flattened frame waiting for a repaint.
    stale_press: bool,
    /// Top document and remote worker/point under the original finger.
    pub(super) press_target: Option<(u64, u64, (u64, i32, i32))>,
    /// A tap on a page where a double tap zooms, not a click yet: when, where
    /// and its press target.
    waiting_tap: Option<(Instant, PhysicalPosition<f64>, Option<(u64, u64, (u64, i32, i32))>)>,
    /// The drag may still become a pull to refresh.
    asks_pull: bool,
    /// The finger that is down may be the second of two taps.
    second_tap: bool,
    /// Recent drag samples (time, dx, dy) for the fling velocity.
    pub(super) samples: Vec<(Instant, f32, f32)>,
    /// Active fling: velocity (physical px/s) and last tick.
    pub(super) fling: Option<((f32, f32), Instant)>,
    /// The page scroll position the current drag or fling drives (CSS
    /// px), or None when `route` is not the page. Kept here rather than
    /// derived from the tab: the content thread echoes positions that lag
    /// behind a fast finger.
    pub(super) page_pos: Option<(f32, f32)>,
    /// Where the current drag or fling scrolls.
    pub(super) route: TouchRoute,
    /// The soft keyboard is shown.
    keyboard: bool,
    /// Last lab binding shown by the native controls (id, on the fixture).
    lab_tab: Option<(i32, bool)>,
    /// A tap happened since the last tick (the keyboard only opens in
    /// response to one).
    tapped: Option<Instant>,
    /// Content rect last seen (to notice inset changes).
    rect: Option<(i32, i32, i32, i32)>,
}

impl TouchState {
    /// A finger or a fling is scrolling the page or something in it.
    pub(crate) fn scrolls_page(&self) -> bool {
        self.fling.is_some() && self.route != TouchRoute::Popup
            || self.finger.is_some_and(|f| f.dragging && f.on_page && !f.popup && !f.page_owned)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct WindowGeometry {
    pub full: PhysicalSize<u32>,
    /// Bounds inside the system bars and keyboard, in physical pixels.
    pub rect: (i32, i32, i32, i32),
}

/// Tell the record, once per gesture, why the page did not follow a finger that
/// went down on it (see `pull::Why`): no address and nothing of the page.
fn pull_refused(f: &Finger, why: &str) {
    if f.pos.y > f.start.y {
        crash::event(format_args!("pull refused: {why}"));
    }
}

impl App {
    /// Native width and height queries can cross a process boundary. Read
    /// them once for input, hit testing, chrome, layout and presentation.
    /// Invalidate even on an ordinary wakeup: an IME inset change need
    /// not generate a winit Resized event.
    pub(super) fn android_window(&self) -> WindowGeometry {
        if let Some(window) = self.touch.window.get() {
            return window;
        }
        let full: PhysicalSize<u32> = self.window.as_ref().map(|w| touch::native_size(w.inner_size().into()).into()).unwrap_or_default();
        let insets = app().map(|a| {
            let r = a.content_rect();
            (r.left, r.top, r.right, r.bottom)
        });
        let rect = touch::window_rect(full.width, full.height, insets);
        let window = WindowGeometry { full, rect };
        if full.width > 0 && full.height > 0 {
            self.touch.window.set(Some(window));
        }
        window
    }

    pub(super) fn forget_android_window(&self) {
        self.touch.window.set(None);
    }

    fn popup_open(&self) -> bool {
        self.menu.is_some() || self.dropdown.is_some() || self.context_menu.is_some()
    }

    /// A page can answer a tap after the user has already opened the browser
    /// menu or started another gesture. Do not layer two menus or transfer
    /// that gesture to a list which did not exist on touch-down.
    pub(crate) fn accepts_page_popup(&self) -> bool {
        !self.popup_open() && self.touch.finger.is_none_or(|f| f.consumed)
    }

    pub(crate) fn cancel_touch(&mut self) {
        self.cancel_second();
        if let Some(f) = self.touch.finger.filter(|f| f.touching && !f.consumed) {
            self.finish_touch(Phase::Cancel, f.id, f.pos);
        }
        self.touch.gesture = None;
        self.touch.finger = None;
        self.touch.fling = None;
        self.touch.page_pos = None;
        self.touch.samples.clear();
        self.touch.tapped = None;
        self.touch.waiting_tap = None;
        self.cancel_pull();
        self.stop_zoom();
    }

    pub(crate) fn dismiss_resized_popup(&mut self) {
        if self.popup_open() {
            self.cancel_touch();
            self.close_popups();
        }
    }

    fn inset_origin(&self) -> (f64, f64) {
        let (l, t, _, _) = self.android_window().rect;
        (l as f64, t as f64)
    }

    /// Page hover follows a finger that is down and not scrolling (and
    /// the click of a tap); scrolling and flings never re-hover.
    pub(crate) fn touch_hover_allowed(&self) -> bool {
        (self.touch.clicking || self.touch.finger.is_some_and(|f| !f.crossed)) && !self.page_press_blocked()
    }

    fn press_target(&self, at: PhysicalPosition<f64>) -> Option<(u64, u64, (u64, i32, i32))> {
        let tab = self.tab()?;
        let epoch = tab.content.as_ref().map_or(0, |c| c.epoch);
        Some((epoch, tab.document, tab.embeds.touch_target(self.to_css(at)?, tab.scroll)?))
    }

    fn pending_scroll_paint(&self) -> bool {
        self.tab().is_some_and(|tab| tab.frame.as_ref().is_some_and(|frame|
            touch::stale_scroll(frame.hold_scroll, frame.scroll, tab.scroll, frame.scale)))
    }

    /// Both ends of a tap must agree with the pixels under the finger.
    /// A drag, a browser control or a popup can still use the gesture.
    pub(crate) fn page_press_blocked(&self) -> bool {
        (self.touch.stale_press && (self.touch.finger.is_some() || self.touch.clicking)) || self.pending_scroll_paint()
    }

    /// Clear the page's `:hover` and link hint (the finger lifted or the
    /// touch turned into a scroll).
    pub(super) fn clear_touch_hover(&mut self) {
        let mods = self.pointer_modifiers();
        self.send_active(ToContent::PointerLeave { mods });
        if self.tab_mut().is_some_and(|tab| tab.hover_link.take().is_some()) {
            self.request_redraw();
        }
    }

    pub(crate) fn handle_touch(&mut self, touch: Touch, event_loop: &ActiveEventLoop) {
        let (ox, oy) = self.inset_origin();
        let pos = PhysicalPosition::new(touch.location.x - ox, touch.location.y - oy);
        let now = Instant::now();
        if self.two_fingers(touch, pos, now, event_loop) {
            return;
        }
        match touch.phase {
            TouchPhase::Started => {
                if self.touch.finger.is_some() {
                    return; // A third finger, or one beside a menu's.
                }
                self.touch.unpaired_at = None;
                self.stop_zoom();
                self.touch.second_tap = false;
                self.touch.asks_pull = false;
                if let Some((_, first, _)) = self.touch.waiting_tap {
                    let near = (SLOP * self.ui_scale()) as f64;
                    if (pos.x - first.x).hypot(pos.y - first.y) < near {
                        self.touch.waiting_tap = None;
                        self.touch.second_tap = true;
                    } else {
                        self.click_waiting_tap(event_loop);
                    }
                }
                if self.touch.fling.take().is_some() && self.touch.route == TouchRoute::Content {
                    self.send_active(ToContent::ScrollFling { dx: 0.0, dy: 0.0 });
                }
                self.touch.page_pos = None; // (That of the last gesture, on another page perhaps.)
                self.touch.samples.clear();
                self.scroll_anim = None;
                let popup = self.popup_open();
                let on_page = !popup && self.to_css(pos).is_some() && !self.over_page_bar(pos.x as f32, pos.y as f32);
                self.touch.press_target = self.press_target(pos);
                self.touch.stale_press = on_page && (self.pending_scroll_paint() || self.touch.press_target.is_none());
                crash::event(format_args!("touch down {:.0},{:.0} on_page={on_page}", pos.x, pos.y));
                let touching = on_page && !popup && !self.touch.stale_press && self.touch.press_target.is_some();
                self.touch.finger = Some(Finger {
                    id: touch.id, start: pos, last: pos, down_at: now, dragging: false, on_page, popup, consumed: false,
                    touching, crossed: false, vertical: true, page_owned: false, pos, paired: false,
                    from_top: on_page && self.page_at_top(),
                });
                self.touch.gesture = None;
                if touching {
                    // The page sees the finger go down before anything else.
                    self.touch.gesture = Some(self.start_touch(touch.id, pos));
                }
                self.cursor = pos;
                self.handle_cursor_moved();
            }
            TouchPhase::Moved => {
                let Some(mut f) = self.touch.finger.filter(|f| f.id == touch.id) else { return };
                let slop = (TOUCH_SLOP * self.ui_scale()) as f64;
                f.pos = pos;
                if f.touching && !f.consumed {
                    self.send_touch_move(touch.id, pos);
                }
                if !f.crossed && !f.consumed && ((pos.x - f.start.x).hypot(pos.y - f.start.y) > slop) {
                    f.crossed = true;
                    f.last = f.start;
                    f.vertical = (pos.y - f.start.y).abs() >= (pos.x - f.start.x).abs();
                    self.touch.finger = Some(f);
                    self.clear_touch_hover();
                    if f.touching {
                        // The page may own this gesture: decide on its answers.
                        self.settle_gesture(now, false);
                    } else {
                        f.dragging = true;
                        self.touch.finger = Some(f);
                        self.start_drag_route(f.start, f.on_page, f.popup, f.vertical);
                        if f.from_top {
                            pull_refused(&f, "StalePress"); // (The page was never told of the finger.)
                        }
                    }
                } else if f.touching && f.crossed && !f.dragging && !f.page_owned {
                    self.touch.finger = Some(f);
                    self.settle_gesture(now, false);
                }
                // The decision may have started the drag (it catches up on
                // the movement held so far and moves `last` to `pos`).
                let Some(mut f) = self.touch.finger.filter(|f| f.id == touch.id) else { return };
                f.pos = pos;
                if f.dragging && f.popup {
                    let (dx, dy) = ((pos.x - f.last.x) as f32, (pos.y - f.last.y) as f32);
                    if dx != 0.0 || dy != 0.0 {
                        self.touch.samples.push((now, dx, dy));
                        self.touch.samples.retain(|s| now.duration_since(s.0) < Duration::from_millis(100));
                    }
                    self.drag_popup(f.start, (f.last.y - pos.y) as f32);
                } else if f.dragging && f.on_page {
                    let (dx, dy) = ((pos.x - f.last.x) as f32, (pos.y - f.last.y) as f32);
                    if dx != 0.0 || dy != 0.0 {
                        self.touch.samples.push((now, dx, dy));
                        self.touch.samples.retain(|s| now.duration_since(s.0) < Duration::from_millis(100));
                        self.drag_finger(f, dx, dy);
                    }
                }
                // A finger waiting for the page keeps its movement for the
                // decision.
                let holding = f.touching && f.crossed && !f.dragging && !f.page_owned;
                if !holding {
                    f.last = pos;
                }
                self.touch.finger = Some(f);
            }
            TouchPhase::Ended => {
                let Some(f) = self.touch.finger.filter(|f| f.id == touch.id) else { return };
                let slop = (TOUCH_SLOP * self.ui_scale()) as f64;
                if !f.crossed && !f.consumed && !f.popup && touch::lifted_outside_slop((f.start.x, f.start.y), (pos.x, pos.y), slop) {
                    // No move told of this swipe: the release stands in for it.
                    self.handle_touch(Touch { phase: TouchPhase::Moved, ..touch }, event_loop);
                }
                let Some(mut f) = self.touch.finger.filter(|f| f.id == touch.id) else { return };
                if f.touching && !f.consumed && f.crossed && !f.dragging && !f.page_owned {
                    // Lifted while the page was still being asked: decide now
                    // with the answers there are.
                    f.pos = pos;
                    self.touch.finger = Some(f);
                    self.settle_gesture(now, true);
                    f = self.touch.finger.filter(|g| g.id == touch.id).unwrap_or(f);
                }
                self.touch.finger = None;
                crash::event(format_args!("touch up {:.0},{:.0} dragging={}", pos.x, pos.y, f.dragging));
                if f.dragging && std::mem::take(&mut self.touch.asks_pull) {
                    pull_refused(&f, "NoAnswer");
                }
                let double_taps = self.touch.gesture.as_ref().is_none_or(|g| g.double_taps());
                if f.touching && !f.consumed {
                    self.finish_touch(Phase::End, touch.id, pos);
                }
                if f.page_owned {
                    // The page had the gesture: no scroll, fling or tap.
                    self.touch.samples.clear();
                    self.clear_touch_hover();
                    return;
                }
                if f.consumed {
                    self.clear_touch_hover();
                    return;
                }
                if f.popup {
                    // Some devices coalesce MOVE events. Include the last
                    // few pixels on UP and never fling a short menu.
                    let moved = (pos.x - f.start.x).hypot(pos.y - f.start.y) > (TOUCH_SLOP * self.ui_scale()) as f64;
                    if f.dragging || moved {
                        let from = if f.dragging { f.last } else { f.start };
                        self.drag_popup(f.start, (from.y - pos.y) as f32);
                        // Menus, the tab list and sheets glide like pages.
                        if f.dragging {
                            if let Some(v) = release_velocity(&self.touch.samples, now) {
                                crash::event(format_args!("fling start v={:.0},{:.0} route=popup", v.0, v.1));
                                self.touch.fling = Some((v, now));
                                self.cursor = f.start;
                            }
                        }
                        self.touch.samples.clear();
                        return;
                    }
                    // A popup can disappear while the finger is down.
                    if !self.popup_open() { return; }
                }
                if f.dragging {
                    if self.pull_held() {
                        // (Some devices tell the last pixels only here.)
                        self.drag_pull((pos.y - f.last.y) as f32);
                        self.release_pull();
                        self.touch.samples.clear();
                        self.clear_touch_hover();
                        return;
                    }
                    crash::event(format_args!("drag end {:.0},{:.0} route={}", pos.x, pos.y, self.touch.route.name()));
                    self.clear_touch_hover();
                    // (Two fingers never lift together: what the second one
                    // does right after the first is no flick.)
                    let unpaired = self.touch.unpaired_at.is_some_and(|t| now.duration_since(t) < Duration::from_millis(150));
                    if f.on_page && !unpaired {
                        if let Some(v) = release_velocity(&self.touch.samples, now) {
                            crash::event(format_args!("fling start v={:.0},{:.0} route={}", v.0, v.1, self.touch.route.name()));
                            if self.touch.route == TouchRoute::Content {
                                let s = self.page_scale() * self.visual().scale / touch::FLING_TAU;
                                self.send_active(ToContent::ScrollFling { dx: -v.0 / s, dy: -v.1 / s });
                            }
                            self.touch.fling = Some((v, now));
                            self.touch.finger = None;
                            self.cursor = f.start;
                        }
                    }
                    self.touch.samples.clear();
                    return;
                }
                if f.paired || f.on_page && self.touch.press_target != self.press_target(f.start) {
                    self.clear_touch_hover();
                    return;
                }
                if f.on_page && double_taps && self.double_tap_zooms() {
                    if self.touch.second_tap {
                        crash::event(format_args!("double tap {:.0},{:.0}", f.start.x, f.start.y));
                        self.clear_touch_hover();
                        if let Some((x, y)) = self.to_css(f.start) {
                            self.double_tap(x, y);
                        }
                    } else {
                        self.touch.waiting_tap = Some((now, f.start, self.touch.press_target));
                    }
                    return;
                }
                self.click_tap(f.start, now, f.on_page && !f.popup, event_loop);
            }
            TouchPhase::Cancelled => {
                if !self.touch.finger.is_some_and(|f| f.id == touch.id) { return; }
                if let Some(f) = self.touch.finger.filter(|f| f.popup) {
                    self.drag_popup(f.start, 0.0);
                }
                if self.touch.finger.is_some_and(|f| f.touching && !f.consumed) {
                    self.finish_touch(Phase::Cancel, touch.id, pos);
                }
                self.touch.finger = None;
                self.touch.samples.clear();
                self.cancel_pull();
                self.clear_touch_hover();
            }
        }
    }

    /// A tap: a full left click where the finger went down.
    fn click_tap(&mut self, at: PhysicalPosition<f64>, now: Instant, in_page: bool, event_loop: &ActiveEventLoop) {
        crash::event(format_args!("tap {:.0},{:.0}", at.x, at.y));
        self.cursor = at;
        self.touch.clicking = true;
        self.handle_cursor_moved();
        self.handle_mouse_down(MouseButton::Left, event_loop);
        self.handle_mouse_up(MouseButton::Left, event_loop);
        self.touch.clicking = false;
        self.touch.tapped = touch::tap_raises_keyboard(in_page, self.ui_focus != UiFocus::Page, self.popup_open()).then_some(now);
        self.clear_touch_hover();
        self.request_redraw();
    }

    /// No second tap came: the first one is a click, if what it was on is
    /// still there.
    fn click_waiting_tap(&mut self, event_loop: &ActiveEventLoop) {
        let Some((at, pos, target)) = self.touch.waiting_tap.take() else { return };
        if target == self.press_target(pos) && !self.popup_open() {
            self.click_tap(pos, at, true, event_loop); // (Only taps on the page wait.)
        } else {
            self.clear_touch_hover();
        }
    }

    /// Send one finger event to the page and whether it reached a renderer
    /// that will answer it (placeholders and blocked frames take nothing).
    fn send_touch(&mut self, phase: Phase, seq: u32, id: u64, css: (f32, f32), cancelable: bool) -> bool {
        let mods = self.pointer_modifiers();
        let Some(tab) = self.tab() else { return false };
        tab.send(ToContent::Touch { seq, phase, id: id as u32, x: css.0, y: css.1, mods, cancelable });
        tab.embeds.touch_delivered()
    }

    /// Tell the page that a finger went down, before anything else is.
    pub(super) fn start_touch(&mut self, id: u64, pos: PhysicalPosition<f64>) -> Gesture {
        let mut g = Gesture::starting_at(self.touch.next_seq);
        let seq = g.start(Instant::now());
        self.touch.next_seq = g.next_seq();
        let css = self.to_css(pos).unwrap_or_default();
        if !self.send_touch(Phase::Start, seq, id, css, true) {
            g.dropped(seq);
        }
        if let Some(tab) = self.tab() {
            g.declare(css, tab.embeds.touch_point(tab.frame.as_ref(), css, tab.scroll));
        }
        g
    }

    /// How long the thread of the page that got the fingers has been in its task.
    pub(super) fn touch_busy(&self) -> Option<std::time::Duration> {
        self.tab().and_then(|tab| tab.embeds.touch_busy(tab.content.as_ref()))
    }

    /// The page's touch state for a finger that went down at `down` (CSS px):
    /// (a listener may cancel, any listener).
    pub(super) fn touch_flags(&self, down: Option<(f32, f32)>) -> (bool, bool) {
        self.tab().map_or((false, false), |tab| {
            let (blocking, listeners) = tab.embeds.touch_flags(tab.state);
            (blocking && self.touch_point(down).asks, listeners)
        })
    }

    /// What a decision about a finger that went down at `down` waits for:
    /// (a listener may cancel, one there may add a listener that does).
    pub(super) fn wait_flags(&self, down: Option<(f32, f32)>) -> (bool, bool) {
        let (blocking, listeners) = self.touch_flags(down);
        (blocking, listeners && self.touch_point(down).adds)
    }

    /// What the frame says now of where a finger went down (asked again
    /// each time: a frame with new areas may have come).
    fn touch_point(&self, down: Option<(f32, f32)>) -> touch::TouchPoint {
        match (down, self.tab()) {
            (Some(at), Some(tab)) => tab.embeds.touch_point(tab.frame.as_ref(), at, tab.scroll),
            _ => Default::default(),
        }
    }

    /// A move of the finger. Before the gesture is decided it is cancelable
    /// and awaited; the page's own gesture gets every move, a browser pan
    /// only reports to listeners.
    fn send_touch_move(&mut self, id: u64, pos: PhysicalPosition<f64>) {
        let Some(mut g) = self.touch.gesture.take() else { return };
        self.report_move(&mut g, id, pos);
        self.touch.gesture = Some(g);
    }

    pub(super) fn report_move(&mut self, g: &mut Gesture, id: u64, pos: PhysicalPosition<f64>) {
        let (blocking, listeners) = self.touch_flags(g.down());
        g.continue_at(self.touch.next_seq);
        let Some((seq, cancelable)) = g.moved(Instant::now(), blocking, listeners) else { return };
        self.touch.next_seq = g.next_seq();
        let css = self.to_css_clamped(pos);
        if !self.send_touch(Phase::Move, seq, id, css, cancelable) {
            g.dropped(seq);
        }
    }

    /// The finger lifted or was cancelled: end the page's touch sequence.
    pub(super) fn finish_touch(&mut self, phase: Phase, id: u64, pos: PhysicalPosition<f64>) {
        if let Some(g) = self.touch.gesture.take() {
            self.end_touch(g, phase, id, pos);
        }
    }

    pub(super) fn end_touch(&mut self, mut g: Gesture, phase: Phase, id: u64, pos: PhysicalPosition<f64>) {
        g.continue_at(self.touch.next_seq);
        let seq = g.plain();
        self.touch.next_seq = g.next_seq();
        // The page may still cancel until the browser took the gesture.
        let cancelable = phase == Phase::End && g.owner() != Owner::Browser;
        let css = self.to_css_clamped(pos);
        self.send_touch(phase, seq, id, css, cancelable);
    }

    /// The page answered a cancelable touch message of this finger.
    pub(crate) fn touch_ack(&mut self, seq: u32, prevented: bool, touch_action: u8, listening: bool) {
        if self.second_ack(seq, prevented, touch_action, listening) {
            return;
        }
        let Some(g) = self.touch.gesture.as_mut() else { return };
        g.ack(seq, prevented, touch_action, listening);
        self.settle_pinch(Instant::now(), false);
        self.settle_gesture(Instant::now(), false);
    }

    /// Decide who owns the gesture of a finger that left the slop, when it
    /// can be decided (see `Gesture::verdict`): the page keeps it, or the
    /// browser pans from where the finger went down.
    pub(super) fn settle_gesture(&mut self, now: Instant, force: bool) {
        let Some(mut f) = self.touch.finger.filter(|f| f.touching && f.crossed && !f.dragging && !f.page_owned) else { return };
        if self.pinch_pending() {
            return; // What two fingers do comes first.
        }
        let flags = self.wait_flags(self.touch.gesture.as_ref().and_then(|g| g.down()));
        let busy = self.touch_busy();
        let Some(verdict) = self.touch.gesture.as_mut().map(|g| g.verdict(now, flags, f.vertical, force, busy)) else { return };
        match verdict {
            Verdict::Wait(_) => {}
            Verdict::Decided(Owner::Page) => {
                crash::event(format_args!("touch gesture owned by the page"));
                f.page_owned = true;
                self.touch.finger = Some(f);
                self.touch.samples.clear();
            }
            Verdict::Decided(_) => {
                crash::event(format_args!("touch gesture owned by the browser"));
                let due = self.touch.gesture.as_mut().is_some_and(|g| g.pointer_cancel_due());
                if due {
                    let mods = self.pointer_modifiers();
                    self.send_active(ToContent::TouchPointerCancel { id: f.id as u32, mods });
                }
                self.take_second();
                f.dragging = true;
                self.touch.finger = Some(f);
                self.start_drag_route(f.start, f.on_page, f.popup, f.vertical);
                self.touch.asks_pull = f.from_top;
                if f.on_page && !f.from_top && self.page_at_top() {
                    pull_refused(&f, "NotAtTop as it went down");
                }
                // Catch up with the movement held while the page was asked.
                let (dx, dy) = ((f.pos.x - f.last.x) as f32, (f.pos.y - f.last.y) as f32);
                if dx != 0.0 || dy != 0.0 {
                    self.touch.samples.push((now, dx, dy));
                    self.touch.samples.retain(|s| now.duration_since(s.0) < Duration::from_millis(100));
                    self.drag_finger(f, dx, dy);
                }
                f.last = f.pos;
                self.touch.finger = Some(f);
            }
        }
    }

    /// Decide where a drag that starts at `at` scrolls (see
    /// `touch::touch_route`) and record it for diagnostics. `vertical`: the
    /// dominant axis of the initial movement; a container that cannot
    /// scroll along it does not take the drag.
    fn start_drag_route(&mut self, at: PhysicalPosition<f64>, on_page: bool, popup: bool, vertical: bool) {
        let css = self.to_css(at);
        let (over_container, wheel_blocking, scroll) = match (css, self.tab()) {
            (Some(css), Some(tab)) => (
                tab.embeds.begin_scroll(css, tab.scroll, vertical)
                    || tab.frame.as_ref().is_some_and(|f| f.scroll_container_at_axis(css, tab.scroll, vertical)),
                tab.state.wheel_blocking, tab.scroll,
            ),
            (_, tab) => (false, tab.map(|t| t.state.wheel_blocking).unwrap_or(false), (0.0, 0.0)),
        };
        let route = touch_route(popup, over_container);
        self.touch.route = route;
        self.touch.page_pos = (route == TouchRoute::Page && css.is_some()).then_some(scroll);
        log::info!("touch drag route={} vertical={vertical} over_container={over_container} wheel_blocking={wheel_blocking} on_page={on_page} containers={:?}", route.name(), css.zip(self.tab()).and_then(|(css, tab)| tab.frame.as_ref().map(|f| f.scroll_containers.iter().filter(|c| crate::gui::content::container_covers(c, css, tab.scroll)).copied().collect::<Vec<_>>())));
        crash::event(format_args!("drag start route={} vertical={vertical} over_container={over_container} wheel_blocking={wheel_blocking} on_page={on_page}", route.name()));
    }

    /// A finger on the page went on by (dx, dy) physical px: it pulls the page
    /// down to load it again, or scrolls.
    fn drag_finger(&mut self, f: Finger, dx: f32, dy: f32) {
        if self.touch.asks_pull {
            self.ask_pull(&f);
        }
        if !self.pull_held() {
            return self.drag_by(f.start, dx, dy);
        }
        let rest = self.drag_pull(dy);
        if rest != 0.0 {
            self.drag_by(f.start, 0.0, rest); // Back up and beyond: the page scrolls.
        }
    }

    /// Does the drag pull the page (see `pull::Drag`)? Asked as it starts, and
    /// again while the page has not said what is under the finger.
    fn ask_pull(&mut self, f: &Finger) {
        self.touch.asks_pull = false;
        let Some(css) = self.to_css(f.start) else { return };
        let state = self.pull_state_at(css, self.touch.gesture.as_ref().and_then(|g| g.pulls_page()));
        let drag = pull::Drag {
            dx: (f.pos.x - f.start.x) as f32,
            dy: (f.pos.y - f.start.y) as f32,
            from_top: f.from_top,
            browsers: f.touching && !f.page_owned,
            paired: f.paired,
            covered: state.covered || self.keyboard_covers(),
            ..state
        };
        match drag.verdict() {
            pull::Verdict::Pull => self.begin_pull(reduced_motion()),
            pull::Verdict::Ask => self.touch.asks_pull = true,
            pull::Verdict::No(_) => {
                if let Some(why) = drag.refused() { pull_refused(f, &format!("{why:?}")); }
            }
        }
    }

    /// The soft keyboard is on screen. (That it was asked for is not enough:
    /// the back key puts it away and never reaches us.)
    fn keyboard_covers(&self) -> bool {
        let window = self.android_window();
        self.touch.keyboard && window.full.height as f32 - window.rect.3 as f32 > 120.0 * self.ui_scale()
    }

    /// Move the content under the finger by (dx, dy) physical px.
    fn drag_by(&mut self, at: PhysicalPosition<f64>, dx: f32, dy: f32) {
        let Some((x, y)) = self.touch.page_pos else {
            if self.touch.route == TouchRoute::Content {
                self.touch_scroll_at(at, dx, dy);
            }
            return;
        };
        let s = self.page_scale() * self.visual().scale;
        self.touch.page_pos = Some(self.pan_viewports((x, y), -dx / s, -dy / s));
    }

    /// A drag or fling step over an inner scroll container: scrolled on
    /// the content thread without a `wheel` event; at the container's end
    /// the content thread hands the step back to scroll the page.
    fn touch_scroll_at(&mut self, at: PhysicalPosition<f64>, dx: f32, dy: f32) {
        let Some(css) = self.to_css(at) else { return };
        let s = self.page_scale() * self.visual().scale;
        self.scroll_anim = None;
        self.send_active(ToContent::TouchScroll { x: css.0, y: css.1, dx: -dx / s, dy: -dy / s });
    }

    /// The content thread handed back the part of a touch step that an
    /// inner container or frame could not take. During a drag or fling on
    /// the content route the rest of the gesture latches to the page (as
    /// scroll chaining does in other browsers): it then scrolls UI-side
    /// without the round trip or the wheel animation. Returns whether the
    /// step was applied here.
    pub(crate) fn chain_touch_scroll(&mut self, dx: f32, dy: f32) -> bool {
        let active = self.touch.finger.is_some_and(|f| f.dragging) || self.touch.fling.is_some();
        if !touch::chains_to_page(self.touch.route, active) {
            return false;
        }
        // A step still in flight after the latch continues from where the
        // page is going, not from the (lagging) tab position.
        let Some(scroll) = self.touch.page_pos.or(self.tab().map(|t| t.scroll)) else { return false };
        self.scroll_anim = None;
        self.touch.route = TouchRoute::Page;
        self.touch.page_pos = Some(self.pan_viewports(scroll, dx, dy));
        crash::event(format_args!("touch chained to page"));
        true
    }

    /// Both the menu layout and the touch positions are in physical pixels.
    /// Never convert this to CSS pixels or three-row mouse wheel steps.
    fn drag_popup_moved(&mut self, start: PhysicalPosition<f64>, delta: f32) -> bool {
        let Some(menu) = self.dropdown.as_mut().or(self.menu.as_mut()).or(self.context_menu.as_mut()) else { return false };
        if !menu.contains(start.x as f32, start.y as f32) { return false; }
        menu.hover = None;
        if menu.scroll_pixels(delta) {
            self.request_redraw();
            return true;
        }
        false
    }

    fn drag_popup(&mut self, start: PhysicalPosition<f64>, delta: f32) {
        let Some(menu) = self.dropdown.as_mut().or(self.menu.as_mut()).or(self.context_menu.as_mut()) else { return };
        if !menu.contains(start.x as f32, start.y as f32) { return; }
        let hovered = menu.hover.take().is_some();
        if menu.scroll_pixels(delta) || hovered {
            self.request_redraw();
        }
    }

    /// Advance flings and long presses, follow inset changes and keep
    /// the soft keyboard in step with the focused field. Called on every
    /// loop iteration.
    pub(crate) fn tick_touch(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        super::crash_native::persist_events(false);
        if let Some(((vx, vy), last)) = self.touch.fling {
            let dt = now.duration_since(last).as_secs_f32().min(0.05);
            if dt > 0.0 {
                let ((mx, my), next) = fling_step((vx, vy), dt);
                let at = self.cursor;
                let stuck = if self.touch.route == TouchRoute::Popup {
                    // A menu or sheet: stops when it closed or hit an end.
                    !(self.popup_open() && self.drag_popup_moved(at, -my))
                } else {
                    let before = (self.touch.page_pos, self.visual());
                    self.drag_by(at, mx, my);
                    // Stop at the page edges.
                    before.0.is_some() && before == (self.touch.page_pos, self.visual())
                };
                self.touch.fling = if stuck { None } else { next.map(|n| (n, now)) };
            }
        }
        if self.touch.finger.is_none() && self.touch.waiting_tap.is_some_and(|t| now >= t.0 + TIMEOUT) {
            self.click_waiting_tap(event_loop);
        }
        // The page's answers did not come in time: the browser pans.
        if self.touch.gesture.as_ref().and_then(|g| g.deadline()).is_some_and(|d| now >= d) {
            self.settle_pinch(now, false);
            self.settle_gesture(now, false);
        }
        if self.pinch_deadline().is_some_and(|d| now >= d) {
            self.settle_pinch(now, true);
        }
        if let Some(mut f) = self.touch.finger.filter(|f| !f.paired) {
            let prevented = self.touch.gesture.as_ref().is_some_and(|g| g.start_prevented());
            if !f.popup && !f.crossed && !f.consumed && !prevented && now.duration_since(f.down_at) >= LONG_PRESS {
                f.consumed = true;
                self.touch.finger = Some(f);
                if f.touching {
                    // The context menu takes the finger: the page's touch
                    // sequence ends as it does in other browsers.
                    self.finish_touch(Phase::Cancel, f.id, f.pos);
                }
                if f.on_page && self.touch.press_target != self.press_target(f.start) {
                    self.clear_touch_hover();
                    return;
                }
                crash::event(format_args!("long press {:.0},{:.0}", f.start.x, f.start.y));
                self.cursor = f.start;
                self.handle_cursor_moved();
                self.handle_mouse_down(MouseButton::Right, event_loop);
                self.handle_mouse_up(MouseButton::Right, event_loop);
                self.request_redraw();
            }
        }
        let rect = self.android_window().rect;
        if self.touch.rect != Some(rect) {
            // Menus are laid out once. An orientation change can otherwise
            // leave their bottom unreachable. A keyboard hiding only makes
            // the viewport taller and need not dismiss a just-opened menu.
            if self.touch.rect.is_some_and(|(l, t, r, b)| {
                rect.2 - rect.0 != r - l || rect.3 - rect.1 < b - t
            }) {
                self.dismiss_resized_popup();
            }
            self.touch.rect = Some(rect);
            self.request_redraw();
        }
        if crate::lab::enabled() && !self.is_backgrounded() {
            if let Some(tab) = self.tab() {
                let id = if crate::lab::isolated() {
                    tab.content.as_ref().and_then(|c| c.binding_id()).unwrap_or(0) as i32
                } else {
                    -1 // Explicit thread control build.
                };
                let local = tab.current_url.as_ref().is_some_and(crate::lab::fixture);
                if self.touch.lab_tab != Some((id, local)) {
                    self.touch.lab_tab = with_activity(|env, a| {
                        env.call_method(a, jni_str!("showLabTab"), jni_sig!("(IZ)V"),
                            &[JValue::Int(id), JValue::Bool(local)])?;
                        Ok((id, local))
                    });
                }
            }
        }
        // The field's focus may arrive from the content thread a little
        // after the tap. (The keyboard is shown again even if we think it is
        // up: the back key puts it away and never reaches us.)
        let tapped = self.touch.tapped.filter(|&t| now.duration_since(t) < super::ime::PRESS_COUNTS);
        for order in self.follow_text_field(tapped) {
            tell_keyboard(order);
        }
        self.touch.keyboard = self.ime.shown;
    }

    /// When the loop must wake up for touch work.
    pub(crate) fn touch_wakeup(&self) -> Option<Instant> {
        let persist = super::crash_native::persist_due();
        let touch = if self.touch.fling.is_some() {
            Some(Instant::now() + Duration::from_millis(8))
        } else if let Some((at, ..)) = self.touch.waiting_tap.filter(|_| self.touch.finger.is_none()) {
            Some(at + TIMEOUT)
        } else if let Some(d) = self.pinch_deadline() {
            Some(d)
        } else if let Some(f) = self.touch.finger.filter(|f| !f.popup && !f.crossed && !f.consumed && !f.paired) {
            Some(f.down_at + LONG_PRESS)
        } else if self.touch.finger.is_some_and(|f| f.touching && f.crossed && !f.dragging && !f.page_owned) {
            // Waiting for the page's answers: the timeout.
            self.touch.gesture.as_ref().and_then(|g| g.deadline())
        } else {
            None
        };
        match (touch, persist) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

// --------------------------------------------------------- on-screen keyboard

fn tell_keyboard(order: Order) {
    with_activity(|env, activity| {
        match order {
            Order::Start { session, keys, input } => {
                let [before, selected, after]: [JObject; 3] = [env.new_string(input.before)?.into(), env.new_string(input.selected)?.into(), env.new_string(input.after)?.into()];
                env.call_method(activity, jni_str!("textStart"), jni_sig!("(JIILjava/lang/String;Ljava/lang/String;Ljava/lang/String;)V"),
                    &[JValue::Long(session as i64), JValue::Int(keys.kind), JValue::Int(keys.options), JValue::from(&before), JValue::from(&selected), JValue::from(&after)])?;
            }
            Order::Text { session, n, input } => {
                let [before, selected, after]: [JObject; 3] = [env.new_string(input.before)?.into(), env.new_string(input.selected)?.into(), env.new_string(input.after)?.into()];
                env.call_method(activity, jni_str!("textNow"), jni_sig!("(JILjava/lang/String;Ljava/lang/String;Ljava/lang/String;ZZZ)V"),
                    &[JValue::Long(session as i64), JValue::Int(n as i32), JValue::from(&before), JValue::from(&selected), JValue::from(&after),
                      JValue::Bool(input.whole.0), JValue::Bool(input.whole.1), JValue::Bool(input.composing)])?;
            }
            Order::Stop => { env.call_method(activity, jni_str!("textStop"), jni_sig!("()V"), &[])?; }
            Order::Show | Order::Hide => {
                env.call_method(activity, jni_str!("showKeyboard"), jni_sig!("(Z)V"), &[JValue::Bool(order == Order::Show)])?;
            }
        }
        Ok(())
    });
}

/// `MainActivity.nativeImeEdit`: see `TextInputView`.
extern "system" fn native_ime_edit<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>, session: i64, n: i32, what: i32, text: JString<'l>, a: i32, b: i32) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let text = text.try_to_string(env)?;
        let edit = match what {
            0 => ImeEdit::Compose { text, caret: a },
            1 => ImeEdit::Commit { text, caret: a },
            2 => ImeEdit::Finish,
            3 => ImeEdit::Recompose { start: a, end: b },
            4 => ImeEdit::Delete { before: a.max(0) as u32, after: b.max(0) as u32 },
            5 => ImeEdit::Select { start: a, end: b },
            _ => ImeEdit::NextField,
        };
        wake(UserEvent::Task(Box::new(move |app| app.ime_edit(session as u64, n as u32, edit))));
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `MainActivity.nativeImeKey`: the keys that write nothing (`KeyEvent`'s codes).
extern "system" fn native_ime_key<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>, session: i64, key: i32, meta: i32, down: bool) {
    env.with_env(|_env| -> jni::errors::Result<()> {
        let Some((key, mods)) = super::ime::system_key(key, meta) else { return Ok(()) };
        wake(UserEvent::Task(Box::new(move |app| app.ime_key(session as u64, key, mods, down))));
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

// ------------------------------------------------- activity callbacks (Java)

use std::ffi::c_void;
use std::sync::Mutex;

use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JClass, JObject, JString};
use jni::sys::jobject;
use jni::{jni_sig, jni_str, EnvUnowned, JValue, JavaVM, NativeMethod};
use winit::event_loop::EventLoopProxy;

use super::UserEvent;

/// Wakes the winit loop when the Java activity reports something.
static PROXY: OnceLock<Mutex<EventLoopProxy<UserEvent>>> = OnceLock::new();
/// URLs other apps asked us to open, and trim levels, waiting for the UI thread.
static PENDING_URLS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static PENDING_TRIM: Mutex<Option<i32>> = Mutex::new(None);
/// Since when the activity is stopped.
static STOPPED_AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
/// How many of the next `onLowMemory` are the activity's own: see [`native_trim`].
static TRIM_WAKES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The latest visibility the activity reported (`onStart` / `onStop`).
static PENDING_VISIBLE: Mutex<Option<bool>> = Mutex::new(None);
static PENDING_BACK: Mutex<bool> = Mutex::new(false);

pub fn set_proxy(proxy: EventLoopProxy<UserEvent>) {
    let _ = PROXY.set(Mutex::new(proxy));
}

pub(super) fn wake(event: UserEvent) {
    if let Some(p) = PROXY.get() {
        if let Ok(p) = p.lock() {
            let _ = p.send_event(event);
        }
    }
}

pub fn take_pending_urls() -> Vec<String> {
    PENDING_URLS.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
}

pub fn take_pending_trim() -> Option<i32> {
    PENDING_TRIM.lock().ok().and_then(|mut t| t.take())
}

/// The event loop runs only for the memory level that waits.
pub fn take_trim_wake() -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    TRIM_WAKES.fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok()
}

pub fn take_pending_visible() -> Option<bool> {
    PENDING_VISIBLE.lock().ok().and_then(|mut v| v.take())
}

/// The activity is on its way back into view and the window has not heard yet.
pub fn coming_back() -> bool {
    PENDING_VISIBLE.lock().is_ok_and(|v| *v == Some(true))
}

pub fn take_pending_back() -> bool {
    PENDING_BACK.lock().map(|mut b| std::mem::take(&mut *b)).unwrap_or(false)
}

/// External intents cannot select private browser pages or lab controls.
fn external_view_url(input: &str) -> Option<String> {
    if crate::lab::enabled() || input.is_empty() {
        return None;
    }
    super::ipc::sites::external_web_link(input)
}

/// `MainActivity.nativeVisible(boolean)`: onStart (true) / onStop (false).
extern "system" fn native_visible<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>, visible: bool) {
    env.with_env(|_env| -> jni::errors::Result<()> {
        super::crash::set_hidden(!visible);
        if let Ok(mut v) = PENDING_VISIBLE.lock() {
            *v = Some(visible);
        }
        if let Ok(mut at) = STOPPED_AT.lock() {
            *at = (!visible).then(|| at.unwrap_or_else(std::time::Instant::now));
        }
        wake(UserEvent::Visibility);
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `MainActivity.nativeNight(boolean)`: the system's mode, when the activity
/// starts and at each change.
extern "system" fn native_night<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>, night: bool) {
    env.with_env(|_env| -> jni::errors::Result<()> {
        NIGHT.store(1 + u8::from(night), std::sync::atomic::Ordering::Relaxed);
        wake(UserEvent::Task(Box::new(|app: &mut App| app.set_os_dark(night_mode()))));
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `MainActivity.nativeBack()`: the back gesture or key reached the activity.
extern "system" fn native_back<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>) {
    env.with_env(|_env| -> jni::errors::Result<()> {
        if let Ok(mut b) = PENDING_BACK.lock() {
            *b = true;
        }
        wake(UserEvent::Back);
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// Only MainActivity can confirm the protected window's layout.
extern "system" fn native_private_ready<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>, ticket: i64, ready: bool) {
    env.with_env(|_env| -> jni::errors::Result<()> {
        wake(UserEvent::Task(Box::new(move |app| app.private_window_ready(ticket, ready))));
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// The positive button in MainActivity's native dialog. This event is
/// local to the browser. The renderer protocol cannot produce it.
extern "system" fn native_isolation_confirmed<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>) {
    env.with_env(|_env| -> jni::errors::Result<()> {
        wake(UserEvent::IsolationConfirmed);
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `MainActivity.nativeIntent(String)`: onNewIntent with a VIEW link.
extern "system" fn native_intent<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>, data: JString<'l>) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let url = super::crash_native::jstr(env, JObject::from(data));
        if let Some(url) = external_view_url(&url) {
            if let Ok(mut links) = PENDING_URLS.lock() {
                if links.len() < 16 {
                    let wake_needed = links.is_empty();
                    links.push(url);
                    drop(links);
                    if wake_needed { wake(UserEvent::Intent); }
                }
            }
        }
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `MainActivity.nativeTrim(int)`: onTrimMemory. True when the event loop
/// sleeps and has no look at the memory ahead: the activity then wakes it with
/// a call to its own `onLowMemory`.
extern "system" fn native_trim<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>, level: i32) -> bool {
    env.with_env(|_env| -> jni::errors::Result<bool> {
        if let Ok(mut t) = PENDING_TRIM.lock() {
            *t = Some(t.map_or(level, |old| old.max(level)));
        }
        wake(UserEvent::Trim);
        let stopped = STOPPED_AT.lock().ok().and_then(|at| *at).map(|at| at.elapsed());
        let asleep = super::trim_must_wake(level, stopped);
        if asleep { TRIM_WAKES.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }
        Ok(asleep)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// Only the lab APK has these native controls. Neither an intent nor web
/// content can select a target process or invoke this action.
extern "system" fn native_lab_action<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>, action: i32) {
    env.with_env(|_env| -> jni::errors::Result<()> {
        wake(UserEvent::Task(Box::new(move |app| {
            let Some(url) = crate::lab::url() else { return };
            if action == 1 {
                app.navigate_tab(app.active, url, false);
            } else if action == 2 {
                let Some(tab) = app.tab() else { return };
                if !tab.current_url.as_ref().is_some_and(crate::lab::fixture) { return; }
                if let Some(id) = tab.content.as_ref().and_then(|c| c.binding_id()) {
                    let _ = with_activity(|env, a| {
                        env.call_method(a, jni_str!("endTestRenderer"), jni_sig!("(I)V"), &[JValue::Int(id as i32)]).map(|_| ())
                    });
                }
            }
        })));
        Ok(())
    }).resolve::<ThrowRuntimeExAndDefault>()
}

static REGISTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Register callbacks on the classes that declare them. Look up app classes
/// through the activity from the attached Rust thread.
pub fn register_natives(app: &AndroidApp) -> bool {
    REGISTERED.store(false, std::sync::atomic::Ordering::Release);
    // SAFETY: the VM pointer comes from android-activity and lives for the process.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr() as jobject;
    let r = vm.attach_current_thread(|env| -> Result<(), jni::errors::Error> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let class = env.get_object_class(&activity)?;
        if crate::lab::enabled() {
            if class.get_name(env)?.try_to_string(env)? != "dev.i234.rabbithole.LabActivity" {
                return Err(jni::errors::Error::WrongObjectType);
            }
            let action = unsafe {
                NativeMethod::from_raw_parts(jni_str!("nativeLabAction"), jni_str!("(I)V"), native_lab_action as *mut c_void)
            };
            unsafe { env.register_native_methods(&class, &[action])?; }
        }
        let main = if crate::lab::enabled() || crate::lab::preview() {
            // LabActivity and PreviewActivity both extend MainActivity.
            env.get_superclass(&class)?.ok_or(jni::errors::Error::WrongObjectType)?
        } else {
            class
        };
        if main.get_name(env)?.try_to_string(env)? != "dev.i234.rabbithole.MainActivity" {
            return Err(jni::errors::Error::WrongObjectType);
        }
        let methods = unsafe {
            [
                NativeMethod::from_raw_parts(jni_str!("nativeIntent"), jni_str!("(Ljava/lang/String;)V"), native_intent as *mut c_void),
                NativeMethod::from_raw_parts(jni_str!("nativeTrim"), jni_str!("(I)Z"), native_trim as *mut c_void),
                NativeMethod::from_raw_parts(jni_str!("nativeVisible"), jni_str!("(Z)V"), native_visible as *mut c_void),
                NativeMethod::from_raw_parts(jni_str!("nativeNight"), jni_str!("(Z)V"), native_night as *mut c_void),
                NativeMethod::from_raw_parts(jni_str!("nativeBack"), jni_str!("()V"), native_back as *mut c_void),
                NativeMethod::from_raw_parts(jni_str!("nativePrivateReady"), jni_str!("(JZ)V"), native_private_ready as *mut c_void),
                NativeMethod::from_raw_parts(jni_str!("nativeImeEdit"), jni_str!("(JIILjava/lang/String;II)V"), native_ime_edit as *mut c_void),
                NativeMethod::from_raw_parts(jni_str!("nativeImeKey"), jni_str!("(JIIZ)V"), native_ime_key as *mut c_void),
                NativeMethod::from_raw_parts(jni_str!("nativeIsolationConfirmed"), jni_str!("()V"), native_isolation_confirmed as *mut c_void),
            ]
        };
        unsafe { env.register_native_methods(&main, &methods) }
    });
    if let Err(e) = r {
        log::warn!("activity natives not registered: {e}");
        return false;
    }
    REGISTERED.store(true, std::sync::atomic::Ordering::Release);
    true
}

/// Collect the first VIEW link and switch the activity to live delivery.
/// MainActivity serializes this transition with onNewIntent.
pub fn take_launch_url(app: &AndroidApp) -> Option<String> {
    // SAFETY: as in `register_natives`.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr() as jobject;
    let r = vm.attach_current_thread(|env| -> Result<Option<String>, jni::errors::Error> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let data = env.call_method(&activity, jni_str!("takeLaunchUrl"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
        if data.is_null() { return Ok(None); }
        Ok(external_view_url(&super::crash_native::jstr(env, data)))
    });
    match r {
        Ok(url) => url,
        Err(e) => {
            log::warn!("launch intent: JNI failed: {e}");
            None
        }
    }
}

// ------------------------------------------- downloads, share (Java helpers)
//
// Instance methods of `MainActivity` (see MainActivity.java): from a native
// thread only the activity object's own class is reachable.

/// What `publish_download` reports.
#[derive(Debug, Clone, PartialEq)]
pub struct Published {
    /// Content URI of the file (empty when it cannot be opened from outside).
    pub uri: String,
    /// Where the file is, in words.
    pub location: String,
}

/// Run `f` with the JNI environment and the activity (None when JNI fails).
pub(super) fn with_activity<T>(f: impl for<'a> FnOnce(&mut jni::Env<'a>, &JObject<'a>) -> Result<T, jni::errors::Error>) -> Option<T> {
    let app = app()?;
    // SAFETY: as in `register_natives`.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr() as jobject;
    let r = vm.attach_current_thread(|env| -> Result<T, jni::errors::Error> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        f(env, &activity)
    });
    match r {
        Ok(v) => Some(v),
        Err(e) => {
            log::warn!("activity call failed: {e}");
            None
        }
    }
}

/// Read once in the main process, before any tabs or services are created.
/// A missing activity or JNI failure keeps isolation enabled.
pub(crate) fn allow_in_process_content() -> bool {
    with_activity(|env, a| env.call_method(a, jni_str!("allowInProcessContent"), jni_sig!("()Z"), &[])?.z())
        .unwrap_or(false)
}

/// Only Android's confirmation dialog can persist the opposite of the
/// current mode. Nothing supplied by a document selects the new value.
pub(super) fn confirm_isolation_change() {
    let active = crate::lab::isolated();
    with_activity(|env, a| {
        env.call_method(a, jni_str!("confirmIsolationChange"), jni_sig!("(Z)V"), &[JValue::Bool(active)]).map(|_| ())
    });
}

pub(super) fn save_isolation_change() -> bool {
    let next = !crate::lab::isolated();
    with_activity(|env, a| {
        env.call_method(a, jni_str!("saveRendererMode"), jni_sig!("(Z)Z"), &[JValue::Bool(next)])?.z()
    }).unwrap_or(false)
}

/// The user turned the system's animations off.
fn reduced_motion() -> bool {
    with_activity(|env, a| env.call_method(a, jni_str!("reducedMotion"), jni_sig!("()Z"), &[])?.z()).unwrap_or(false)
}

/// A frame is in the window: let it draw (`MainActivity` keeps
/// the launch screen until then).
pub fn reveal_content() {
    with_activity(|env, a| env.call_method(a, jni_str!("revealContent"), jni_sig!("()V"), &[]).map(|_| ()));
    crash::recovery::presented();
}

pub(super) fn protect_private_window(ticket: i64) -> bool {
    if !REGISTERED.load(std::sync::atomic::Ordering::Acquire) { return false; }
    with_activity(|env, a| env.call_method(a, jni_str!("protectPrivateWindow"), jni_sig!("(J)V"), &[JValue::Long(ticket)]).map(|_| ())).is_some()
}

pub(super) fn release_private_window(ticket: i64) {
    with_activity(|env, a| env.call_method(a, jni_str!("releasePrivateWindow"), jni_sig!("(J)V"), &[JValue::Long(ticket)]).map(|_| ()));
}

/// Hide (or show again) the system bars: a fullscreen page uses the
/// whole screen.
pub fn set_immersive(on: bool) {
    with_activity(|env, a| env.call_method(a, jni_str!("setImmersive"), jni_sig!("(Z)V"), &[JValue::Bool(on)]).map(|_| ()));
}

/// What `MainActivity.nativeNight` said last (the native configuration keeps
/// the mode the activity started in): 0 nothing yet, 1 light, 2 dark.
static NIGHT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// The system's dark mode.
pub fn night_mode() -> bool {
    let said = NIGHT.load(std::sync::atomic::Ordering::Relaxed);
    if said != 0 {
        return said == 2;
    }
    app().is_some_and(|a| a.config().ui_mode_night() == winit::platform::android::activity::ndk::configuration::UiModeNight::Yes)
}

/// Dark system bar icons over a light chrome, light icons over a dark one,
/// and a navigation bar in the colour of the bottom toolbar. Follows the
/// chrome theme (which may differ from the system theme).
pub fn set_light_system_bars(light: bool, bar: rabbithole_engine::gfx::Color) {
    let argb = i32::from_be_bytes([0xff, bar.r, bar.g, bar.b]);
    with_activity(|env, a| {
        env.call_method(a, jni_str!("setLightSystemBars"), jni_sig!("(ZI)V"), &[JValue::Bool(light), JValue::Int(argb)]).map(|_| ())
    });
}

/// Lock the screen orientation a fullscreen page asked for (None: the
/// sensor decides again).
pub fn set_orientation(lock: super::content::OrientationLock) {
    use super::content::OrientationLock as L;
    // ActivityInfo.SCREEN_ORIENTATION_* values.
    let code: i32 = match lock {
        L::None | L::Any => -1,
        L::Natural | L::PortraitPrimary => 1,
        L::LandscapePrimary => 0,
        L::LandscapeSecondary => 8,
        L::Landscape => 6,
        L::Portrait => 7,
        L::PortraitSecondary => 9,
    };
    with_activity(|env, a| env.call_method(a, jni_str!("setOrientation"), jni_sig!("(I)V"), &[JValue::Int(code)]).map(|_| ()));
}

/// Send the task to the background instead of finishing the activity.
pub fn move_task_to_back() {
    with_activity(|env, a| env.call_method(a, jni_str!("sendToBackground"), jni_sig!("()V"), &[]).map(|_| ()));
}

/// Ask Android for a fresh launcher activity once this process is gone. If
/// that fails the next manual launch follows the same startup path.
pub(crate) fn schedule_restart() {
    with_activity(|env, a| env.call_method(a, jni_str!("scheduleRestart"), jni_sig!("()V"), &[]).map(|_| ()));
}

/// Last resort when the event loop cannot be created again: schedule a
/// relaunch of the launcher activity and end the process with status 0.
pub fn restart_process() -> ! {
    schedule_restart();
    crash::mark_running(false);
    std::process::exit(0)
}

/// Ask for the permissions downloads need (storage on Android 8-9,
/// notifications on 13+); returns at once, the user answers later.
pub fn prepare_downloads(private: bool) {
    with_activity(|env, a| env.call_method(a, jni_str!("prepareDownloads"), jni_sig!("(Z)V"), &[JValue::Bool(private)]).map(|_| ()));
}

pub fn download_progress(id: u64, name: &str, done: u64, total: Option<u64>) {
    with_activity(|env, a| {
        let name: JObject = env.new_string(name)?.into();
        env.call_method(
            a,
            jni_str!("downloadProgress"),
            jni_sig!("(ILjava/lang/String;JJ)V"),
            &[JValue::Int(id as i32), JValue::from(&name), JValue::Long(done as i64), JValue::Long(total.map(|t| t as i64).unwrap_or(-1))],
        )
        .map(|_| ())
    });
}

pub fn download_cancel(id: u64) {
    with_activity(|env, a| env.call_method(a, jni_str!("downloadCancel"), jni_sig!("(I)V"), &[JValue::Int(id as i32)]).map(|_| ()));
}

/// Copy the finished file at `path` into the public Downloads folder
/// (blocking: call from a worker thread).
pub fn publish_download(id: u64, path: &std::path::Path, name: &str, private: bool) -> Result<Published, String> {
    let r = with_activity(|env, a| {
        let p: JObject = env.new_string(path.to_string_lossy().as_ref())?.into();
        let n: JObject = env.new_string(name)?.into();
        let out = env
            .call_method(a, jni_str!("publishDownload"), jni_sig!("(ILjava/lang/String;Ljava/lang/String;Z)Ljava/lang/String;"),
                         &[JValue::Int(id as i32), JValue::from(&p), JValue::from(&n), JValue::Bool(private)])?
            .l()?;
        Ok(super::crash_native::jstr(env, out))
    });
    let out = r.ok_or_else(|| "the Android activity is not reachable".to_string())?;
    if let Some(msg) = out.strip_prefix('!') {
        return Err(msg.to_string());
    }
    let (uri, location) = out.split_once('\n').unwrap_or((out.as_str(), "Downloads folder"));
    Ok(Published { uri: uri.to_string(), location: location.to_string() })
}

pub fn open_uri(uri: &str, name: &str) -> bool {
    with_activity(|env, a| {
        let u: JObject = env.new_string(uri)?.into();
        let n: JObject = env.new_string(name)?.into();
        env.call_method(a, jni_str!("openUri"), jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Z"), &[JValue::from(&u), JValue::from(&n)])?.z()
    })
    .unwrap_or(false)
}

pub fn show_downloads() -> bool {
    with_activity(|env, a| env.call_method(a, jni_str!("showDownloads"), jni_sig!("()Z"), &[])?.z()).unwrap_or(false)
}

/// The system share sheet (text/plain with a subject).
pub fn share_text(subject: &str, text: &str) {
    with_activity(|env, a| {
        let s: JObject = env.new_string(subject)?.into();
        let t: JObject = env.new_string(text)?.into();
        env.call_method(a, jni_str!("shareText"), jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"), &[JValue::from(&s), JValue::from(&t)]).map(|_| ())
    });
}

/// "Open with…": a chooser for another browser or app.
pub fn open_with(url: &str) {
    with_activity(|env, a| {
        let u: JObject = env.new_string(url)?.into();
        env.call_method(a, jni_str!("openWith"), jni_sig!("(Ljava/lang/String;)V"), &[JValue::from(&u)]).map(|_| ())
    });
}

/// "Open in default browser": the default browser app, or the chooser when
/// there is none (or it is this app).
pub fn open_in_default_browser(url: &str) {
    with_activity(|env, a| {
        let u: JObject = env.new_string(url)?.into();
        env.call_method(a, jni_str!("openInDefaultBrowser"), jni_sig!("(Ljava/lang/String;)V"), &[JValue::from(&u)]).map(|_| ())
    });
}

/// Android's side of `app_links`: `MainActivity` reads, cleans and starts.
pub(super) struct System;

impl super::app_links::Programs for System {
    fn look(&self, address: &str) -> Option<super::app_links::Found> {
        let text = with_activity(|env, a| {
            let u: JObject = env.new_string(address)?.into();
            let out = env.call_method(a, jni_str!("describeLink"), jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"), &[JValue::from(&u)])?.l()?;
            if out.is_null() { return Ok(None); }
            Ok(Some(super::crash_native::jstr(env, out)))
        })??;
        super::app_links::Found::read(&text)
    }

    fn start(&self, address: &str) -> super::app_links::Started {
        use super::app_links::Started;
        let started = with_activity(|env, a| {
            let u: JObject = env.new_string(address)?.into();
            env.call_method(a, jni_str!("startLink"), jni_sig!("(Ljava/lang/String;)I"), &[JValue::from(&u)])?.i()
        });
        match started {
            Some(0) => Started::Yes,
            Some(1) => Started::Nobody,
            _ => Started::Refused,
        }
    }
}

/// Whether the launcher can pin shortcuts.
pub fn can_pin_shortcut() -> bool {
    with_activity(|env, a| env.call_method(a, jni_str!("canPinShortcut"), jni_sig!("()Z"), &[])?.z()).unwrap_or(false)
}

/// Ask the launcher to pin a shortcut opening `url` in RabbitHole.
/// `argb` holds `w * h` packed ARGB pixels.
pub fn pin_shortcut(id: &str, label: &str, url: &str, argb: &[i32], w: i32, h: i32) -> bool {
    with_activity(|env, a| {
        let id: JObject = env.new_string(id)?.into();
        let label: JObject = env.new_string(label)?.into();
        let url: JObject = env.new_string(url)?.into();
        let arr = env.new_int_array(argb.len())?;
        arr.set_region(env, 0, argb)?;
        let arr: JObject = arr.into();
        env.call_method(
            a,
            jni_str!("pinShortcut"),
            jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;[III)Z"),
            &[JValue::from(&id), JValue::from(&label), JValue::from(&url), JValue::from(&arr), JValue::Int(w), JValue::Int(h)],
        )?
        .z()
    })
    .unwrap_or(false)
}
