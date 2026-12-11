//! Android glue for the GUI (built only for `target_os = "android"`):
//! the `AndroidApp` handle, the content rectangle (status bar and soft
//! keyboard insets), touch gestures mapped onto the desktop input paths
//! (tap → click, drag and fling → UI-side page scrolling or
//! `TouchScroll` over inner containers, never `wheel` events, long press
//! → context menu) and the soft keyboard.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{KeyEvent, MouseButton, MouseScrollDelta, Touch, TouchPhase};
use winit::keyboard::{Key, NamedKey};
use winit::event_loop::ActiveEventLoop;
use winit::platform::android::activity::AndroidApp;

use super::content::ToContent;
use super::crash;
use super::touch::gesture::{experimental_route, viewport_step, Fling, GestureOwner, ScrollGestures};
use super::touch::{self, touch_route, TouchRoute};
use super::{App, UiFocus};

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
const TOUCH_SLOP: f32 = 8.0;
/// Holding still this long opens the context menu.
const LONG_PRESS: Duration = Duration::from_millis(550);

/// One finger on the screen.
#[derive(Debug, Clone, Copy)]
struct Finger {
    id: u64,
    /// Where it went down (window-relative, inset applied).
    start: PhysicalPosition<f64>,
    last: PhysicalPosition<f64>,
    down_at: Instant,
    dragging: bool,
    /// The touch started over the page (drags scroll it).
    on_page: bool,
    /// A long press already fired (the release does nothing).
    consumed: bool,
}

#[derive(Debug, Default)]
pub struct TouchState {
    finger: Option<Finger>,
    /// The tap's click is being delivered (its hover is still wanted).
    clicking: bool,
    /// Recent drag samples (time, dx, dy) for the fling velocity.
    samples: Vec<(Instant, f32, f32)>,
    fling: Option<Fling>,
    scroll_snap: bool,
    gestures: ScrollGestures,
    /// The winit touch bound to the tagged drag, including its finishing fling.
    gesture_finger: Option<u64>,
    /// The page scroll position the current drag or fling drives (CSS
    /// px). Also tracks the latest applied remainder of a content gesture.
    /// The content thread can echo a position that lags behind a fast finger.
    page_pos: Option<(f32, f32)>,
    /// Where the current drag or fling scrolls.
    route: TouchRoute,
    /// The soft keyboard is shown.
    keyboard: bool,
    /// A tap happened since the last tick (the keyboard only opens in
    /// response to one).
    tapped: Option<Instant>,
    /// Content rect last seen (to notice inset changes).
    rect: Option<(i32, i32, i32, i32)>,
}

impl TouchState {
    pub(crate) fn new() -> Self {
        Self {
            scroll_snap: super::memlog::system_property("debug.rabbithole.scrollsnap") == "1"
                && std::env::var_os("RH_RENDERER_EXE").is_none(),
            ..Self::default()
        }
    }
}

/// The part of the window not covered by system bars or the soft
/// keyboard, as (left, top, right, bottom) physical px.
pub fn content_rect(window: PhysicalSize<u32>) -> (i32, i32, i32, i32) {
    let full = (0, 0, window.width as i32, window.height as i32);
    let Some(app) = app() else { return full };
    let r = app.content_rect();
    let (l, t, rr, b) = (r.left.max(0), r.top.max(0), r.right.min(full.2), r.bottom.min(full.3));
    if rr - l < 64 || b - t < 64 {
        return full;
    }
    (l, t, rr, b)
}

impl App {
    fn inset_origin(&self) -> (f64, f64) {
        let full = self.window.as_ref().map(|w| w.inner_size()).unwrap_or(PhysicalSize::new(0, 0));
        let (l, t, _, _) = content_rect(full);
        (l as f64, t as f64)
    }

    /// Page hover follows a finger that is down and not scrolling (and
    /// the click of a tap); scrolling and flings never re-hover.
    pub(crate) fn touch_hover_allowed(&self) -> bool {
        self.touch.clicking || self.touch.finger.is_some_and(|f| !f.dragging)
    }

    /// Clear the page's `:hover` and link hint (the finger lifted or the
    /// touch turned into a scroll).
    fn clear_touch_hover(&mut self) {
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
        match touch.phase {
            TouchPhase::Started => {
                if self.touch.finger.is_some() {
                    return; // second finger: ignored (no pinch zoom yet)
                }
                self.cancel_touch_gesture();
                self.touch.fling = None;
                self.touch.samples.clear();
                self.scroll_anim = None;
                let on_page = self.to_css(pos).is_some();
                crash::event(format_args!("touch down {:.0},{:.0} on_page={on_page}", pos.x, pos.y));
                self.touch.finger = Some(Finger { id: touch.id, start: pos, last: pos, down_at: now, dragging: false, on_page, consumed: false });
                self.cursor = pos;
                self.handle_cursor_moved();
            }
            TouchPhase::Moved => {
                let Some(mut f) = self.touch.finger.filter(|f| f.id == touch.id) else { return };
                let slop = (TOUCH_SLOP * self.ui_scale()) as f64;
                if !f.dragging && !f.consumed && ((pos.x - f.start.x).hypot(pos.y - f.start.y) > slop) {
                    f.dragging = true;
                    f.last = f.start;
                    self.touch.finger = Some(f);
                    self.clear_touch_hover();
                    let vertical = (pos.y - f.start.y).abs() >= (pos.x - f.start.x).abs();
                    self.start_drag_route(f.start, f.on_page, vertical);
                }
                if f.dragging && f.on_page {
                    let (dx, dy) = ((pos.x - f.last.x) as f32, (pos.y - f.last.y) as f32);
                    if dx != 0.0 || dy != 0.0 {
                        self.touch.samples.push((now, dx, dy));
                        self.touch.samples.retain(|s| now.duration_since(s.0) < Duration::from_millis(100));
                        self.drag_by(f.start, dx, dy);
                        if self.touch.finger.is_none() {
                            return; // the gesture lost its owner
                        }
                    }
                }
                f.last = pos;
                self.touch.finger = Some(f);
            }
            TouchPhase::Ended => {
                let Some(f) = self.touch.finger.filter(|f| f.id == touch.id) else { return };
                self.touch.finger = None;
                crash::event(format_args!("touch up {:.0},{:.0} dragging={}", pos.x, pos.y, f.dragging));
                if f.consumed {
                    self.clear_touch_hover();
                    return;
                }
                if f.dragging {
                    crash::event(format_args!("drag end {:.0},{:.0} route={}", pos.x, pos.y, self.touch.route.name()));
                    self.clear_touch_hover();
                    if f.on_page {
                        let recent: Vec<_> = self.touch.samples.iter().filter(|s| now.duration_since(s.0) < Duration::from_millis(80)).copied().collect();
                        if let (Some(first), true) = (recent.first(), recent.len() >= 2) {
                            let span = now.duration_since(first.0).as_secs_f32().max(0.016);
                            let (sx, sy) = recent.iter().fold((0.0, 0.0), |a, s| (a.0 + s.1, a.1 + s.2));
                            let v = (sx / span, sy / span);
                            if let Some(fling) = Fling::start(v, now) {
                                crash::event(format_args!("fling start v={:.0},{:.0} route={}", v.0, v.1, self.touch.route.name()));
                                self.touch.fling = Some(fling);
                                self.touch.finger = None;
                                self.cursor = f.start;
                            }
                        }
                    }
                    self.touch.samples.clear();
                    self.finish_touch_gesture();
                    return;
                }
                // A tap: a full left click where the finger went down.
                crash::event(format_args!("tap {:.0},{:.0}", f.start.x, f.start.y));
                self.touch.tapped = Some(now);
                self.cursor = f.start;
                self.touch.clicking = true;
                self.handle_cursor_moved();
                self.handle_mouse_down(MouseButton::Left, event_loop);
                self.handle_mouse_up(MouseButton::Left, event_loop);
                self.touch.clicking = false;
                self.clear_touch_hover();
                self.request_redraw();
            }
            TouchPhase::Cancelled => {
                if self.touch.gestures.is_pending() && self.touch.gesture_finger != Some(touch.id) {
                    return;
                }
                self.cancel_touch_gesture();
                self.touch.finger = None;
                self.touch.samples.clear();
                self.clear_touch_hover();
            }
        }
    }

    /// Decide where a drag that starts at `at` scrolls (see
    /// `touch::touch_route`) and record it for diagnostics. `vertical`: the
    /// dominant axis of the initial movement; a container that cannot
    /// scroll along it does not take the drag.
    fn start_drag_route(&mut self, at: PhysicalPosition<f64>, on_page: bool, vertical: bool) {
        let css = self.to_css(at);
        let (over_container, wheel_blocking, scroll) = match (css, self.tab()) {
            (Some(css), Some(tab)) => (tab.frame.as_ref().map(|f| f.scroll_container_at_axis(css, tab.scroll, vertical)).unwrap_or(false), tab.state.wheel_blocking, tab.scroll),
            (_, tab) => (false, tab.map(|t| t.state.wheel_blocking).unwrap_or(false), (0.0, 0.0)),
        };
        let (x, y) = (at.x as f32, at.y as f32);
        let over_popup = [&self.dropdown, &self.menu, &self.context_menu].iter().any(|m| m.as_ref().is_some_and(|m| m.contains(x, y)));
        let route = touch_route(over_popup, over_container);
        self.touch.route = route;
        self.touch.page_pos = (route == TouchRoute::Page && css.is_some()).then_some(scroll);
        if experimental_route(self.touch.scroll_snap, route, on_page, vertical) {
            if let Some(owner) = self.touch_gesture_owner() {
                let id = self.touch.gestures.begin(owner);
                self.touch.gesture_finger = self.touch.finger.map(|finger| finger.id);
                self.send_active(ToContent::BeginScrollGesture { id });
            }
        }
        log::info!("touch drag route={} vertical={vertical} over_container={over_container} wheel_blocking={wheel_blocking} on_page={on_page}", route.name());
        crash::event(format_args!("drag start route={} vertical={vertical} over_container={over_container} wheel_blocking={wheel_blocking} on_page={on_page}", route.name()));
    }

    /// Move the content under the finger by (dx, dy) physical px.
    fn drag_by(&mut self, at: PhysicalPosition<f64>, dx: f32, dy: f32) {
        // A tagged gesture keeps using the worker queue after its first
        // remainder. Otherwise a new step could overtake a pending one.
        if self.touch.route == TouchRoute::Content {
            return self.touch_scroll_at(at, dx, dy);
        }
        let Some((x, y)) = self.touch.page_pos else {
            return match self.touch.route {
                TouchRoute::Popup => self.wheel_at(at, dx, dy),
                _ => self.touch_scroll_at(at, dx, dy),
            };
        };
        let s = self.page_scale();
        let vp = self.css_viewport();
        let Some(tab) = self.tab() else { return };
        let (mx, my) = (tab.max_scroll_x(vp.width), tab.max_scroll(vp.height));
        // A viewport locked with `overflow: hidden` does not follow the finger.
        let (lx, ly) = (tab.state.scroll_lock_x, tab.state.scroll_lock_y);
        let next = viewport_step((x, y), (-dx / s, -dy / s), (mx, my), (lx, ly));
        self.touch.page_pos = Some(next);
        self.set_scroll(next.0, next.1);
    }

    /// A drag or fling step over an inner scroll container: scrolled on
    /// the content thread without a `wheel` event; at the container's end
    /// the content thread hands the step back to scroll the page.
    fn touch_scroll_at(&mut self, at: PhysicalPosition<f64>, dx: f32, dy: f32) {
        let Some(css) = self.to_css(at) else { return };
        let s = self.page_scale();
        self.scroll_anim = None;
        let (x, y, dx, dy) = (css.0, css.1, -dx / s, -dy / s);
        if !self.touch.gestures.is_pending() {
            self.send_active(ToContent::TouchScroll { x, y, dx, dy });
        } else if let Some(id) = self.touch.gestures.delta_id(self.touch_gesture_owner()) {
            self.send_active(ToContent::ScrollGestureDelta { id, x, y, dx, dy });
        } else {
            self.cancel_touch_gesture();
        }
    }

    fn touch_gesture_owner(&self) -> Option<GestureOwner> {
        let tab = self.tab()?;
        Some(GestureOwner { tab: tab.id, epoch: tab.content.as_ref()?.epoch })
    }

    /// Terminal messages go to the renderer that started the gesture.
    fn send_touch_terminal(&self, owner: GestureOwner, message: ToContent) {
        let Some(index) = self.tab_index(owner.tab) else { return };
        if let Some(content) = self.tabs[index].content.as_ref().filter(|content| content.epoch == owner.epoch) {
            content.send(message);
        }
    }

    fn finish_touch_gesture(&mut self) {
        if let Some((owner, id)) = self.touch.gestures.end_if_stopped(self.touch.fling.is_some()) {
            self.send_touch_terminal(owner, ToContent::EndScrollGesture { id });
        }
    }

    pub(crate) fn cancel_touch_gesture(&mut self) {
        if !self.touch.gestures.is_pending() {
            return;
        }
        let terminal = self.touch.gestures.cancel();
        self.clear_touch_gesture_motion();
        if let Some((owner, id)) = terminal {
            self.send_touch_terminal(owner, ToContent::CancelScrollGesture { id });
        }
    }

    fn clear_touch_gesture_motion(&mut self) {
        self.touch.gesture_finger = None;
        self.touch.finger = None;
        self.touch.fling = None;
        self.touch.samples.clear();
        self.touch.page_pos = None;
        self.touch.route = TouchRoute::Page;
    }

    pub(crate) fn touch_scroll_remainder(&mut self, owner: GestureOwner, id: u64, dx: f32, dy: f32) {
        if !self.touch.gestures.accepts_remainder(self.touch_gesture_owner(), owner, id) {
            return;
        }
        let Some(tab) = self.tab() else { return };
        let locked = (tab.state.scroll_lock_x, tab.state.scroll_lock_y);
        self.apply_touch_remainder(dx, dy, locked);
    }

    pub(crate) fn touch_gesture_closed(&mut self, owner: GestureOwner, id: u64) {
        let active = self.touch_gesture_owner();
        if self.touch.gestures.closed(active, owner, id) {
            self.clear_touch_gesture_motion();
        }
    }

    fn apply_touch_remainder(&mut self, dx: f32, dy: f32, locked: (bool, bool)) -> bool {
        let vp = self.css_viewport();
        let Some(tab) = self.tab() else { return false };
        let scroll = self.touch.page_pos.unwrap_or(tab.scroll);
        let maximum = (tab.max_scroll_x(vp.width), tab.max_scroll(vp.height));
        let next = viewport_step(scroll, (dx, dy), maximum, locked);
        self.scroll_anim = None;
        self.touch.page_pos = Some(next);
        self.set_scroll(next.0, next.1);
        true
    }

    /// The content thread handed back the part of a touch step that an
    /// inner container or frame could not take. During a drag or fling on
    /// the content route the rest of the gesture latches to the page (as
    /// scroll chaining does in other browsers): it then scrolls UI-side
    /// without the round trip or the wheel animation. Returns whether the
    /// step was applied here.
    pub(crate) fn chain_touch_scroll(&mut self, dx: f32, dy: f32) -> bool {
        let active = self.touch.finger.is_some_and(|f| f.dragging) || self.touch.fling.is_some();
        if self.touch.gestures.is_pending() || !touch::chains_to_page(self.touch.route, active) {
            return false;
        }
        // A step still in flight after the latch continues from where the
        // page is going, not from the (lagging) tab position.
        if !self.apply_touch_remainder(dx, dy, (false, false)) {
            return false;
        }
        self.touch.route = TouchRoute::Page;
        crash::event(format_args!("touch chained to page"));
        true
    }

    /// A pixel wheel step at `at` (the desktop path: inner scrollers,
    /// wheel listeners, then the page).
    fn wheel_at(&mut self, at: PhysicalPosition<f64>, dx: f32, dy: f32) {
        self.cursor = at;
        self.handle_wheel(MouseScrollDelta::PixelDelta(PhysicalPosition::new(dx as f64, dy as f64)));
    }

    /// Advance flings and long presses, follow inset changes and keep
    /// the soft keyboard in step with the focused field. Called on every
    /// loop iteration.
    pub(crate) fn tick_touch(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        super::crash_native::persist_events(false);
        if let Some(((dx, dy), next)) = self.touch.fling.and_then(|fling| fling.step(now)) {
            let before = self.touch.page_pos;
            self.drag_by(self.cursor, dx, dy);
            // Only a UI-side step can report a page edge synchronously.
            let stuck = self.touch.route == TouchRoute::Page && before.is_some() && before == self.touch.page_pos;
            // A lost owner can cancel during the delta send.
            if self.touch.fling.is_some() {
                self.touch.fling = if stuck { None } else { next };
                self.finish_touch_gesture();
            }
        }
        if let Some(mut f) = self.touch.finger {
            if !f.dragging && !f.consumed && now.duration_since(f.down_at) >= LONG_PRESS {
                f.consumed = true;
                self.touch.finger = Some(f);
                crash::event(format_args!("long press {:.0},{:.0}", f.start.x, f.start.y));
                self.cursor = f.start;
                self.handle_cursor_moved();
                self.handle_mouse_down(MouseButton::Right, event_loop);
                self.handle_mouse_up(MouseButton::Right, event_loop);
                self.request_redraw();
            }
        }
        let full = self.window.as_ref().map(|w| w.inner_size()).unwrap_or(PhysicalSize::new(0, 0));
        let rect = content_rect(full);
        if self.touch.rect != Some(rect) {
            self.touch.rect = Some(rect);
            self.request_redraw();
        }
        let editing = self.tab().map(|t| t.state.editing).unwrap_or(false);
        let wants = self.ui_focus != UiFocus::Page || editing;
        // The field's focus may arrive from the content thread a little
        // after the tap.
        let tapped = self.touch.tapped.is_some_and(|t| now.duration_since(t) < Duration::from_millis(1500));
        if wants && tapped {
            // Show it again even if we think it is up: the user may have
            // dismissed it with the back key, which never reaches us.
            self.touch.tapped = None;
            self.touch.keyboard = true;
            if let Some(w) = self.window.as_ref() {
                w.set_ime_allowed(true);
            }
        } else if !wants && self.touch.keyboard {
            self.touch.keyboard = false;
            if let Some(w) = self.window.as_ref() {
                w.set_ime_allowed(false);
            }
        }
    }

    /// When the loop must wake up for touch work.
    pub(crate) fn touch_wakeup(&self) -> Option<Instant> {
        let persist = super::crash_native::persist_due();
        let touch = if self.touch.fling.is_some() {
            Some(Instant::now() + Duration::from_millis(8))
        } else if let Some(f) = self.touch.finger.filter(|f| !f.dragging && !f.consumed) {
            Some(f.down_at + LONG_PRESS)
        } else {
            None
        };
        match (touch, persist) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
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
/// The latest visibility the activity reported (`onStart` / `onStop`).
static PENDING_VISIBLE: Mutex<Option<bool>> = Mutex::new(None);
static PENDING_BACK: Mutex<bool> = Mutex::new(false);

pub fn set_proxy(proxy: EventLoopProxy<UserEvent>) {
    let _ = PROXY.set(Mutex::new(proxy));
}

fn wake(event: UserEvent) {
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

pub fn take_pending_visible() -> Option<bool> {
    PENDING_VISIBLE.lock().ok().and_then(|mut v| v.take())
}

pub fn take_pending_back() -> bool {
    PENDING_BACK.lock().map(|mut b| std::mem::take(&mut *b)).unwrap_or(false)
}

/// `MainActivity.nativeVisible(boolean)`: onStart (true) / onStop (false).
extern "system" fn native_visible<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>, visible: bool) {
    env.with_env(|_env| -> jni::errors::Result<()> {
        if let Ok(mut v) = PENDING_VISIBLE.lock() {
            *v = Some(visible);
        }
        wake(UserEvent::Visibility);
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

/// `MainActivity.nativeIntent(String)`: onNewIntent with a VIEW link.
extern "system" fn native_intent<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>, data: JString<'l>) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let url = super::crash_native::jstr(env, JObject::from(data));
        if !url.is_empty() {
            if let Ok(mut v) = PENDING_URLS.lock() {
                v.push(url);
            }
            wake(UserEvent::Intent);
        }
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `MainActivity.nativeTrim(int)`: onTrimMemory.
extern "system" fn native_trim<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>, level: i32) {
    env.with_env(|_env| -> jni::errors::Result<()> {
        if let Ok(mut t) = PENDING_TRIM.lock() {
            *t = Some(t.map_or(level, |old| old.max(level)));
        }
        wake(UserEvent::Trim);
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// Register the two natives on the activity's class (the Java class is
/// `dev.i234.rabbithole.MainActivity`).
pub fn register_natives(app: &AndroidApp) {
    // SAFETY: the VM pointer comes from android-activity and lives for the process.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr() as jobject;
    let r = vm.attach_current_thread(|env| -> Result<(), jni::errors::Error> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let class = env.get_object_class(&activity)?;
        let methods = unsafe {
            [
                NativeMethod::from_raw_parts(jni_str!("nativeIntent"), jni_str!("(Ljava/lang/String;)V"), native_intent as *mut c_void),
                NativeMethod::from_raw_parts(jni_str!("nativeTrim"), jni_str!("(I)V"), native_trim as *mut c_void),
                NativeMethod::from_raw_parts(jni_str!("nativeVisible"), jni_str!("(Z)V"), native_visible as *mut c_void),
                NativeMethod::from_raw_parts(jni_str!("nativeBack"), jni_str!("()V"), native_back as *mut c_void),
            ]
        };
        unsafe { env.register_native_methods(&class, &methods) }
    });
    if let Err(e) = r {
        log::warn!("activity natives not registered: {e}");
    }
}

/// The link the activity was started with (a VIEW intent), once: the
/// intent is cleared so a recreated activity does not open it again.
/// Not for restarts from the recents list.
pub fn take_launch_url(app: &AndroidApp) -> Option<String> {
    const FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY: i32 = 0x0010_0000;
    // SAFETY: as in `register_natives`.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr() as jobject;
    let r = vm.attach_current_thread(|env| -> Result<Option<String>, jni::errors::Error> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let intent = env.call_method(&activity, jni_str!("getIntent"), jni_sig!("()Landroid/content/Intent;"), &[])?.l()?;
        if intent.is_null() {
            return Ok(None);
        }
        let flags = env.call_method(&intent, jni_str!("getFlags"), jni_sig!("()I"), &[])?.i()?;
        let action = env.call_method(&intent, jni_str!("getAction"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
        let action = super::crash_native::jstr(env, action);
        let data = env.call_method(&intent, jni_str!("getDataString"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
        let data = super::crash_native::jstr(env, data);
        let blank = env.new_object(jni_str!("android/content/Intent"), jni_sig!("()V"), &[])?;
        env.call_method(&activity, jni_str!("setIntent"), jni_sig!("(Landroid/content/Intent;)V"), &[JValue::from(&blank)])?;
        if action != "android.intent.action.VIEW" || data.is_empty() || flags & FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0 {
            return Ok(None);
        }
        Ok(Some(data))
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
fn with_activity<T>(f: impl for<'a> FnOnce(&mut jni::Env<'a>, &JObject<'a>) -> Result<T, jni::errors::Error>) -> Option<T> {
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

/// Hide (or show again) the system bars: a fullscreen page uses the
/// whole screen.
pub fn set_immersive(on: bool) {
    with_activity(|env, a| env.call_method(a, jni_str!("setImmersive"), jni_sig!("(Z)V"), &[JValue::Bool(on)]).map(|_| ()));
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

/// Last resort when the event loop cannot be created again: schedule a
/// relaunch of the launcher activity and end the process with status 0.
pub fn restart_process() -> ! {
    with_activity(|env, a| env.call_method(a, jni_str!("scheduleRestart"), jni_sig!("()V"), &[]).map(|_| ()));
    crash::mark_running(false);
    std::process::exit(0)
}

/// Ask for the permissions downloads need (storage on Android 8-9,
/// notifications on 13+); returns at once, the user answers later.
pub fn prepare_downloads() {
    with_activity(|env, a| env.call_method(a, jni_str!("prepareDownloads"), jni_sig!("()V"), &[]).map(|_| ()));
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
pub fn publish_download(id: u64, path: &std::path::Path, name: &str) -> Result<Published, String> {
    let r = with_activity(|env, a| {
        let p: JObject = env.new_string(path.to_string_lossy().as_ref())?.into();
        let n: JObject = env.new_string(name)?.into();
        let out = env
            .call_method(a, jni_str!("publishDownload"), jni_sig!("(ILjava/lang/String;Ljava/lang/String;)Ljava/lang/String;"), &[JValue::Int(id as i32), JValue::from(&p), JValue::from(&n)])?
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
