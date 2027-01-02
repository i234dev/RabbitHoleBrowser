//! Web platform bindings for RabbitHole's JavaScript engine: `window`,
//! `document`, the DOM, events, timers, `fetch`/XHR, storage and CSSOM.
//!
//! The embedder implements [`HostEnv`] and drives a [`ScriptHost`]:
//! run scripts, dispatch events, run timers and jobs.

mod agent;
mod agent_cluster;
pub use agent_cluster::{message_module_bytes, override_message_module_cap};
pub use node::{is_js_mime, script_block_type, script_integrity_allows, script_reference, ScriptBlockType};
pub use modules::module_script_text;
pub use agent::Agent;
pub use canvas2d::{fail_canvas_allocation, canvas_pixel_bytes, override_canvas_budget, take_canvas_peak, take_canvas_growth_requests, canvas_hard_mark};
mod aria;
mod compression;
mod css_split;
mod cssom;
pub use cssom::transforms::transform_functions;
mod deferred;
pub const DEFERRED_TOP_LEVEL_QUOTA: usize = deferred::TOP_LEVEL_QUOTA;
pub const DEFERRED_MINIMAL_QUOTA: usize = deferred::MINIMAL_QUOTA;
/// The computed value of `prop` in `style`, as `getComputedStyle` would
/// serialize it without a layout box.
pub fn computed_style_value(style: &rabbithole_style::ComputedStyle, prop: &str) -> String {
    cssom::computed_value_of_style(style, prop)
}
/// A declaration value's tokens as CSS text.
pub fn tokens_text(tokens: &[rabbithole_css::Token]) -> String {
    cssom::tokens_to_css(tokens)
}
mod child_lists;
mod docparser;
mod document;
mod element;
pub use element::{clear_keyboard_lock, clear_orientation_lock, keyboard_lock, orientation_lock, set_orientation_supported};
mod env;
mod events;
pub use events::{allowed_by_sandboxing, choose_navigable, link_target, Navigable};
pub mod focus;
mod fetch;
mod frames;
pub mod geometry;
mod host;
mod indexed_db;
pub use indexed_db::{IndexedDbRegistry, IdbSession};
mod storage_broker;
pub use storage_broker::{IDB_SCOPE_COUNT_LIMIT, IDB_SCOPE_BYTES_LIMIT, IdbChange, IdbChangeReply, IdbStoreUpdate, StorageBroker};
mod misc;
mod modules;
mod live;
pub use live::SharedRange;
pub use host::{AuxiliaryDocument, FrameDocument};
pub use frames::FrameProxyDocument;
mod media;
pub use media::{set_autoplay_allowed, set_page_hidden, set_video_stream_limit};
pub use rabbithole_media::video::set_all_in_use;
/// Test hook: a slow video decoder.
#[doc(hidden)]
pub use rabbithole_media::player::delay_pictures as delay_video_pictures;
#[cfg(target_os = "android")]
pub use rabbithole_media::disable_avc_in_isolated_renderer;
/// H.264 decoded by the browser for the isolated Android renderer.
#[cfg(target_os = "android")]
pub use rabbithole_media::android_avc;
pub use rabbithole_media::video_stats::FrameTiming;
pub use rabbithole_media::player::VideoReader;
pub use rabbithole_media::perf;
/// Media Source buffers (byte budget and diagnostics).
pub use rabbithole_media::mse as media_mse;
/// The audio mixer's output seam and test capture (see `rabbithole_media::audio`).
pub use rabbithole_media::audio::{self as media_audio, AudioOutput};
mod node;
mod reflect;
mod inner_text;
mod input_value;
mod canvas2d;
mod webcrypto;
pub use webcrypto::{integrity_has_hash, integrity_matches};
pub use csp::digest_base64;
mod webgl;
pub mod webgl_gpu;
mod webgl_trace;
pub use webgl_trace::set_webgl_trace_dir;
mod natives;
pub use natives::cssom_counts;
mod webanim;
pub use webanim::{key_node, key_pseudo, pseudo_key, pseudo_name, CssAnimationInfo, CssTimelineInfo, WebAnimEffect, WebAnimKeyframe, WebAnimRegistry, WebAnimations};
mod sockets;
mod rtc;
mod observed;
mod observers;
mod serialization;
mod shadow;
mod templates;
mod window;
mod navapi;
pub use navapi::{set_permission_override, POLICY_FEATURES};
mod csp;
mod reporting;
mod windows;
pub use windows::{WindowContext, WindowHost, WindowInfo, WindowMessage, WindowOpenRequest, WindowPolicy};
mod workers;
mod console;
pub use console::{ConsoleEvaluation, ConsolePoll};
pub use rabbithole_js::realm::WallDeadlineGuard as ConsoleDeadline;
mod service_worker;
mod cache_storage;
pub use cache_storage::{CacheBroker, CacheCall, CacheEntry, CacheReply, CacheRow, CacheStorage, CacheStorageLimits, CacheStorageUsage};
pub use service_worker::{ServiceWorkerRegistry, ServiceWorkerScope, ServiceWorkerClient, ServiceWorkerNavigation, ServiceWorkerNavigationHandle};

/// (As in the browser: a collection looks into its blocks.)
#[cfg(test)]
#[global_allocator]
static TEST_ALLOC: rabbithole_js::alloc::RhAlloc = rabbithole_js::alloc::RhAlloc;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_blocking_natives;
#[cfg(test)]
mod tests_heap_cost;
#[cfg(test)]
mod tests_webapi;
#[cfg(test)]
mod tests_view_transitions;
#[cfg(test)]
mod tests_navapi;
#[cfg(test)]
mod tests_worker_nested_ports;
#[cfg(test)]
mod tests_workers_loading;
#[cfg(test)]
mod tests_event_lifetime;
#[cfg(test)]
mod tests_child_lists;
#[cfg(test)]
mod tests_url_lifetime;
#[cfg(test)]
mod tests_document_lists;
#[cfg(test)]
mod tests_canvas_lifetime;
#[cfg(test)]
mod tests_canvas_fonts;
#[cfg(test)]
mod tests_fonts;
#[cfg(test)]
mod tests_media;
#[cfg(test)]
mod tests_realms;
#[cfg(test)]
mod tests_document_write;
#[cfg(test)]
mod tests_service_worker;
#[cfg(test)]
mod tests_webgl;
#[cfg(all(test, unix))]
mod tests_webgl_gpu;
#[cfg(test)]
mod tests_cached_bodies;
#[cfg(test)]
mod tests_realm_guard;
#[cfg(test)]
mod tests_webgl_defer;
#[cfg(test)]
mod tests_webgl_watchdog;
#[cfg(test)]
mod tests_webgl_uniform_validation;
#[cfg(test)]
mod tests_webgl_matrix_validation;
#[cfg(test)]
mod tests_webgl_matrices;
#[cfg(test)]
mod tests_webgl_precision;
#[cfg(test)]
mod tests_webgl_facing;
#[cfg(test)]
mod tests_webgl_color_types;
#[cfg(test)]
mod tests_webgl_trace;

pub use env::{LinkedSheet, AuxWindowOpen, ScrollBehavior, FormSubmissionValue, HostEnv, PseudoBox, SANDBOX_KEEP_IN_POPUPS, SANDBOX_NO_DOWNLOADS, SANDBOX_NO_MODALS, SANDBOX_NO_POPUPS, SANDBOX_NO_CUSTOM_PROTOCOLS, SANDBOX_NO_TOP_NAVIGATION, SANDBOX_NO_TOP_NAVIGATION_UNACTIVATED};
pub use windows::PopupGeometry;
pub use window::can_rewrite_url;
pub use host::{NodeRef, SessionChange, TargetKey};
pub use rabbithole_js::exclude_from_watchdog;
pub use rabbithole_js as js;

use env::{with_env, EnvGuard};
use rabbithole_js::V;
use host::{state, HostState, StateGuard};
use rabbithole_dom::{Document, NodeId};
use rabbithole_js::{Realm, Value};
use rabbithole_net::wake::NetworkSignal;
use rabbithole_net::Url;
use std::cell::RefCell;
use crate::host::{HashMap, HashSet};
use std::rc::Rc;

rabbithole_tls::thread_local! {
    /// Nesting of host entries into script; only the outermost is a task.
    static TASK_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
/// A task at least this long (ms) is a long task.
const LONG_TASK_MS: f64 = 50.0;

/// Capture the blocking state when a resource is requested. Later changes
/// to the element or its position cannot change the timing entry.
pub fn element_render_blocking(doc: &Document, node: NodeId, implicit: bool) -> bool {
    (implicit || doc.attr(node, "blocking").is_some_and(|tokens| tokens.split_ascii_whitespace().any(|t| t == "render")))
        && doc.head().is_some_and(|head| doc.is_ancestor(head, node))
}

/// A finished subresource fetch for Resource Timing, reported by the
/// embedder (times in ms on the engine clock that `now_ms` uses). It holds
/// only what the document may see: the embedder decides that.
#[derive(Debug, Clone)]
pub struct ResourceTiming {
    /// The request URL before redirects.
    pub name: String,
    pub initiator_type: &'static str,
    pub render_blocking: bool,
    pub start_ms: f64,
    pub response_ms: f64,
    /// 0 unless the response is CORS-same-origin.
    pub status: u16,
    /// Empty unless the response is CORS-same-origin.
    pub content_type: String,
    /// Present when the response passed the timing allow check.
    pub detail: Option<TimingDetail>,
}

#[derive(Debug, Clone)]
pub struct TimingDetail {
    pub redirected: bool,
    pub body_size: u64,
    pub content_encoding: String,
}

/// Web APIs implemented in JavaScript, evaluated in order at startup.
const JS_APIS: &[(&str, &str)] = &[
    ("rabbithole:prelude.js", include_str!("prelude.js")),
    ("rabbithole:dom.js", include_str!("js/dom.js")),
    ("rabbithole:events.js", include_str!("js/events.js")),
    ("rabbithole:net.js", include_str!("js/net.js")),
    ("rabbithole:perf.js", include_str!("js/perf.js")),
    ("rabbithole:messaging.js", include_str!("js/messaging.js")),
    ("rabbithole:cssom.js", include_str!("js/cssom.js")),
    ("rabbithole:html.js", include_str!("js/html.js")),
    ("rabbithole:observers.js", include_str!("js/observers.js")),
    ("rabbithole:platform.js", include_str!("js/platform.js")),
    ("rabbithole:navapi.js", include_str!("js/navapi.js")),
    ("rabbithole:editing.js", include_str!("js/editing.js")),
    ("rabbithole:crypto.js", include_str!("js/crypto.js")),
    ("rabbithole:lazy.js", include_str!("js/lazy.js")),
    ("rabbithole:navigation.js", include_str!("js/navigation.js")),
    ("rabbithole:fonts.js", include_str!("js/fonts.js")),
    ("rabbithole:extras.js", include_str!("js/extras.js")),
    ("rabbithole:svg.js", include_str!("js/svg.js")),
    ("rabbithole:media.js", include_str!("js/media.js")),
    ("rabbithole:webidl.js", include_str!("js/webidl.js")),
    ("rabbithole:chromium.js", include_str!("js/chromium.js")),
];

/// Is the document hidden: its tab is in the background, or it is unloading.
pub(crate) fn document_hidden() -> bool {
    if media::page_hidden() { return true; }
    let state = state();
    let st = state.borrow();
    st.hidden || st.unload_hidden
}

/// Timers of a throttled (offscreen embedded) document run at most this often.
const THROTTLED_TIMER_BATCH_MS: f64 = 1000.0;
/// A tab hidden for this long (ms) runs long timer chains once a minute.
pub(crate) const INTENSIVE_AFTER_MS: f64 = 300_000.0;
/// Interval (ms) of intensive throttling.
const INTENSIVE_BATCH_MS: f64 = 60_000.0;
/// Timers nested at least this deep are subject to intensive throttling.
const INTENSIVE_CHAIN: u32 = 5;
/// An incoming message keeps a throttled document responsive this long.
const THROTTLE_GRACE_MS: f64 = 3000.0;

/// Default watchdog budget of one task (a timer callback, event listener,
/// animation frame callback, message or microtask checkpoint; see
/// [`task_budget`]).
pub const TASK_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

/// Default grace period after a task's budget expires (see [`task_grace`]).
pub const TASK_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Watchdog budget of one task: [`TASK_BUDGET`] (30 s of script CPU time),
/// or `RH_TASK_BUDGET_MS`. Time spent in forced style/layout and
/// synchronous loads does not count (see
/// [`rabbithole_js::exclude_from_watchdog`]). The first time a task passes
/// it, an ordinary catchable `Error("Script execution timed out")` is
/// thrown in it (`catch` and `finally` run, promises reject normally); a
/// task still running `min(task_grace(), its budget)` later is stopped with
/// an uncatchable `RangeError` with the same message. The other tasks go
/// on. Every realm (each frame has its own) applies it.
pub fn task_budget() -> std::time::Duration {
    static BUDGET: std::sync::OnceLock<std::time::Duration> = std::sync::OnceLock::new();
    *BUDGET.get_or_init(|| std::env::var("RH_TASK_BUDGET_MS").ok().and_then(|v| v.parse().ok()).map(std::time::Duration::from_millis).unwrap_or(TASK_BUDGET))
}

/// Grace period between the catchable first timeout error of a task and its
/// uncatchable hard stop: [`TASK_GRACE`], or `RH_TASK_GRACE_MS`. A task gets
/// at most as much grace as its own budget.
pub fn task_grace() -> std::time::Duration {
    static GRACE: std::sync::OnceLock<std::time::Duration> = std::sync::OnceLock::new();
    *GRACE.get_or_init(|| std::env::var("RH_TASK_GRACE_MS").ok().and_then(|v| v.parse().ok()).map(std::time::Duration::from_millis).unwrap_or(TASK_GRACE))
}

/// Budget of running a script of `bytes` bytes: a task budget plus 2 s per
/// MB of source (compiling a multi-MB bundle alone takes seconds), at most
/// 60 s (or the task budget, when that is larger).
pub fn script_budget(bytes: usize) -> std::time::Duration {
    (task_budget() + std::time::Duration::from_millis(2000 * bytes as u64 / (1024 * 1024))).min(std::time::Duration::from_secs(60).max(task_budget()))
}

/// How long one [`ScriptHost::run_timers`] call keeps running due timers
/// before yielding to the event loop; the timers still due run on the next
/// call (they stay due, so the embedder calls again right away).
pub const TICK_SLICE: std::time::Duration = std::time::Duration::from_millis(100);

/// Least time due timers get in a call whose slice the fetch completions
/// already used (one timer task at least).
const TIMERS_MIN_SLICE: std::time::Duration = std::time::Duration::from_millis(25);

/// The same for what came through the page's connections.
const SOCKETS_MIN_SLICE: std::time::Duration = std::time::Duration::from_millis(25);

/// `button` value of mouse events that report no changed button (`button` -1).
pub const NO_BUTTON: u8 = 255;

/// `MouseEvent.buttons` bit of a `button` value.
pub fn buttons_mask(button: u8) -> u8 {
    match button {
        0 => 1,
        1 => 4,
        2 => 2,
        3 => 8,
        4 => 16,
        _ => 0,
    }
}

/// Extra data carried by a dispatched event.
#[derive(Debug, Clone, PartialEq)]
pub enum EventDetail {
    /// `button`: the changed button, `NO_BUTTON` for events that report none
    /// (`button` -1); `buttons`: the bitmask of pressed buttons.
    Mouse { x: f32, y: f32, button: u8, buttons: u8, ctrl: bool, shift: bool, alt: bool, meta: bool },
    /// Mouse input with an explicit consecutive-click count.
    MouseClick { x: f32, y: f32, button: u8, buttons: u8, ctrl: bool, shift: bool, alt: bool, meta: bool, count: u8 },
    /// `wheel` (WheelEvent): pointer position and scroll deltas in CSS px
    /// (`deltaMode` 0).
    Wheel { x: f32, y: f32, dx: f32, dy: f32, ctrl: bool, shift: bool, alt: bool, meta: bool },
    Key { key: String, code: String, ctrl: bool, shift: bool, alt: bool, meta: bool, repeat: bool },
    Input { data: Option<String>, input_type: String, is_composing: bool, target_range: Option<(rabbithole_dom::BoundaryPoint, rabbithole_dom::BoundaryPoint)> },
    /// A key of an on-screen keyboard that writes text itself: the page is
    /// not told which one (`Unidentified`, 229).
    ImeKey { composing: bool },
    /// `composition*`.
    Composition { data: String },
    Focus { related: Option<NodeId> },
    /// `scrollsnapchange` / `scrollsnapchanging` (SnapEvent).
    Snap { block: Option<NodeId>, inline: Option<NodeId> },
    /// `contentvisibilityautostatechange`.
    ContentVisibility { skipped: bool },
    /// `transition*` (TransitionEvent: `name` = propertyName) or
    /// `animation*` (AnimationEvent: `name` = animationName) events.
    Animation { name: String, elapsed: f32, pseudo: String, transition: bool },
    /// A `PointerEvent` of a pointer that is not the mouse (touch).
    Pointer(Box<PointerDetail>),
    /// A `TouchEvent` with its `Touch` lists.
    Touch(Box<TouchDetail>),
    None,
}

/// A `PointerEvent` from a touch contact.
#[derive(Debug, Clone, PartialEq)]
pub struct PointerDetail {
    /// Viewport CSS px.
    pub x: f32,
    pub y: f32,
    /// -1 for events that change no button (moves, boundary events).
    pub button: i8,
    pub buttons: u16,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
    pub pointer_id: i32,
    pub pointer_type: &'static str,
    pub primary: bool,
    pub pressure: f32,
    /// Contact size in CSS px.
    pub width: f32,
    pub height: f32,
    /// `UIEvent.detail` (the click count of a compatibility `click`).
    pub count: u8,
}

/// One contact in a `TouchEvent` list.
#[derive(Debug, Clone, PartialEq)]
pub struct TouchPoint {
    pub id: u32,
    pub target: NodeId,
    /// Viewport CSS px.
    pub x: f32,
    pub y: f32,
    pub radius_x: f32,
    pub radius_y: f32,
    pub force: f32,
}

/// The data of a `TouchEvent`.
#[derive(Debug, Clone, PartialEq)]
pub struct TouchDetail {
    pub touches: Vec<TouchPoint>,
    pub target_touches: Vec<TouchPoint>,
    pub changed_touches: Vec<TouchPoint>,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

/// How an event is created.
#[derive(Debug, Clone, PartialEq)]
pub struct EventInit {
    pub bubbles: bool,
    pub cancelable: bool,
    pub detail: Option<EventDetail>,
}

impl EventInit {
    pub fn simple(bubbles: bool, cancelable: bool) -> EventInit {
        EventInit { bubbles, cancelable, detail: None }
    }

    pub fn focus(event_type: &str, related: Option<NodeId>) -> EventInit {
        EventInit {
            bubbles: matches!(event_type, "focusin" | "focusout"),
            cancelable: false,
            detail: Some(EventDetail::Focus { related }),
        }
    }
}

/// What the embedder should do after an uncancelled event.
#[derive(Debug, Clone, PartialEq)]
pub enum DefaultAction {
    None,
    Navigate(Url),
    /// (form, submitter)
    SubmitForm(NodeId, Option<NodeId>),
}

/// What a [`ScriptHost`] entry point returns when a Rust panic stopped it.
pub enum ClipboardGesture {
    Ignored,
    Handled,
    Copied(String),
}

impl PanicFallback for ClipboardGesture {
    fn after_panic(_: &str) -> Self { Self::Ignored }
}

pub(crate) trait PanicFallback {
    fn after_panic(msg: &str) -> Self;
}

impl PanicFallback for () {
    fn after_panic(_: &str) {}
}

impl PanicFallback for (Vec<rabbithole_net::csp::Policy>, bool) {
    fn after_panic(_: &str) -> Self {
        (Vec::new(), false)
    }
}

impl PanicFallback for bool {
    fn after_panic(_: &str) -> bool {
        false
    }
}

impl PanicFallback for String {
    fn after_panic(msg: &str) -> String {
        format!("internal error: {msg}")
    }
}

impl<T> PanicFallback for Result<T, String> {
    fn after_panic(msg: &str) -> Self {
        Err(format!("internal error: {msg}"))
    }
}

impl PanicFallback for modules::ModuleRun {
    fn after_panic(msg: &str) -> Self {
        modules::ModuleRun { result: Err(format!("internal error: {msg}")), not_fetched: false }
    }
}

impl PanicFallback for DispatchResult {
    fn after_panic(_: &str) -> DispatchResult {
        DispatchResult::nothing()
    }
}

impl PanicFallback for FrameReply {
    fn after_panic(msg: &str) -> FrameReply {
        FrameReply::Error(format!("internal error: {msg}"))
    }
}

/// Outcome of a dispatch.
#[derive(Debug, Clone, PartialEq)]
pub struct DispatchResult {
    pub default_prevented: bool,
    /// Whether any listener ran.
    pub handled: bool,
    pub default_action: DefaultAction,
}

impl DispatchResult {
    fn nothing() -> DispatchResult {
        DispatchResult { default_prevented: false, handled: false, default_action: DefaultAction::None }
    }
}

/// A request from a same-origin ancestor's realm, run in a frame's realm
/// (see [`HostEnv::frame_call`] and [`ScriptHost::frame_call`]).
#[derive(Debug, Clone, PartialEq)]
pub enum FrameCall {
    /// `document.open()` / `write()` / `close()` on the frame's document,
    /// called from the parent (scripts it writes run in the frame).
    Document { op: DocumentOp },
    /// Create an event of interface `iface` (`MouseEvent`, ...) with type
    /// `ty` and the init dictionary `init` (JSON) and dispatch it at `node`.
    Dispatch { node: NodeId, iface: String, ty: String, init: String },
    /// Call a no-argument method of the node: `click` or `blur`.
    Method { node: NodeId, name: String },
    /// Focus a node, preserving the caller's scroll option across the bridge.
    Focus { node: NodeId, prevent_scroll: bool },
    /// Read global property `name` of the frame's window.
    GetGlobal { name: String },
    /// Resolve the iframe element in the parent document.
    FrameElement,
    /// Assign a structured-clone value to a property in the frame's realm.
    SetGlobal { name: String, value: String },
    /// Test for a property in the frame's realm, without calling its getter.
    HasGlobal { name: String },
    /// Call the frame's global function `name` with the arguments (a
    /// structured clone, serialized).
    CallGlobal { name: String, args: String },
    /// Apply a same-document history change in the frame's realm.
    History { replace: bool, args: String },
    /// Script elements the parent inserted into the frame's document:
    /// they run in the frame's realm, in tree order.
    RunScripts { nodes: Vec<NodeId> },
}

/// A dynamic markup insertion call on a frame's document.
#[derive(Debug, Clone, PartialEq)]
pub enum DocumentOp {
    Open(Option<rabbithole_net::Url>),
    Write(String, Option<rabbithole_net::Url>),
    Close,
}

/// Result of a [`FrameCall`].
#[derive(Debug, Clone, PartialEq)]
pub enum FrameReply {
    /// `Dispatch`: whether the event was not cancelled.
    Bool(bool),
    /// A node of a particular document of the frame.
    Node(NodeId, rabbithole_dom::DocumentWeak),
    /// The frame element belongs to its owner frame.
    FrameElement { parent: u64, node: NodeId },
    /// A node belonging to a detached document returned by a same-origin realm.
    AuxiliaryNode(AuxiliaryDocument, NodeId),
    /// Shared live endpoints of a same-origin DOM Range.
    Range(SharedRange),
    /// A function (the caller wraps it to call it through `CallGlobal`).
    Function,
    /// Any other value, as a serialized structured clone.
    Value(String),
    Undefined,
    /// An exception thrown in the frame (its message).
    Error(String),
}

/// The scripting host of one page.
pub struct ScriptHost {
    /// The agent this realm lives in (shared with same-origin frames of
    /// the page, see [`agent`]).
    agent: Agent,
    /// This host's realm in the agent.
    index: u16,
    /// Process-wide id of this realm (see [`agent::Active`]).
    serial: u64,
    /// Frame (engine id) of this host's document.
    frame: u64,
    state: Rc<RefCell<HostState>>,
    /// Dedicated / shared workers this realm started (see [`workers`]).
    workers: Vec<workers::WorkerInstance>,
    pending_workers: Vec<workers::PendingWorker>,
    service_workers: Option<ServiceWorkerRegistry>,
}

/// Call the functions that wait for a stylesheet or font of the document
/// (`N.afterNetwork`), when something arrived. One that still waits asks again.
fn run_network_waiters(realm: &mut Realm) -> bool {
    let signal = with_env(|env| env.network_signal());
    let waiters = {
        let st = state();
        let mut st = st.borrow_mut();
        if st.network_waiters.is_empty() || !st.looks.waiters.stale() {
            return false;
        }
        st.looks.waiters.take(signal.as_ref());
        std::mem::take(&mut st.network_waiters)
    };
    for f in waiters {
        realm.begin_task();
        host::call_logged(realm, &f, Value::Undefined, &[], "font loading");
        host::unroot_value(realm, &f);
        shadow::flush(realm);
        realm.run_jobs();
    }
    true
}

/// Heap bytes after each built-in file, when a test asks for them.
#[cfg(test)]
mod builtin_cost {
    type Log = Vec<(&'static str, usize)>;
    rabbithole_tls::thread_local!(pub static LOG: std::cell::RefCell<Option<Log>> = const { std::cell::RefCell::new(None) });

    pub fn note(name: &'static str, realm: &rabbithole_js::Realm) {
        LOG.with(|l| {
            if let Some(log) = l.borrow_mut().as_mut() {
                log.push((name, realm.heap_census().accounted()));
            }
        })
    }
}

/// Worker realms: the worker global scope (after the window APIs).
const WORKER_JS: &str = include_str!("js/worker.js");

impl ScriptHost {
    /// Create the realm and install `window`, `document` and all globals.
    pub fn new(env: &mut dyn HostEnv) -> ScriptHost {
        Self::new_inner(env, None, None)
    }

    /// Create a new realm for `env`'s document in an existing agent (a
    /// same-origin frame of the page that agent's documents belong to):
    /// objects are shared directly between the realms of an agent.
    pub fn new_in_agent(env: &mut dyn HostEnv, agent: &Agent) -> ScriptHost {
        Self::new_inner(env, None, Some(agent))
    }

    /// The agent of this host's realm.
    pub fn agent(&self) -> Agent {
        self.agent.clone()
    }

    /// The engine drops this host's document (its frame navigated or went
    /// away) while other realms of the agent may still hold its nodes:
    /// keep it for them, outside any browsing context. No-op for a realm
    /// alone in its agent.
    pub fn retire_document(&mut self, mut doc: Document) -> Option<AuxiliaryDocument> {
        if !self.shares_agent() {
            return None;
        }
        let table = agent::table_mut(self.agent.realm_mut())?;
        let identity = doc.live_point_identity();
        let document = AuxiliaryDocument::from(doc);
        if let Some(e) = table.entries.get_mut(self.index as usize).and_then(Option::as_mut) {
            e.attached = false;
            e.retired = Some(document.clone());
        }
        for entry in table.entries.iter().flatten() {
            entry.template_frames.borrow_mut().retire(&identity, &document);
        }
        Some(document)
    }

    /// Is this host's realm sharing its agent with other realms?
    pub fn shares_agent(&self) -> bool {
        agent::multi_realm(self.agent.realm_mut())
    }

    /// `window.name` as the document has it now. A frame keeps it when it goes
    /// on to another document. None when a script made something else of it.
    pub fn window_name(&self) -> Option<String> {
        let realm = self.agent.realm_mut();
        let outer = realm.current_realm;
        if outer != self.index { realm.switch_realm(self.index); }
        let name = realm.get_own_property(realm.global(), &rabbithole_js::PropertyKey::from("name"));
        if outer != self.index { realm.switch_realm(outer); }
        Some(name?.value.as_str()?.to_rust_string())
    }

    /// Process-wide id of this host's realm.
    pub fn realm_serial(&self) -> u64 {
        self.serial
    }

    /// `worker`: (name, shared, id) for a worker realm.
    pub(crate) fn new_inner(env: &mut dyn HostEnv, worker: Option<(String, bool, u32)>, shared: Option<&Agent>) -> ScriptHost {
        rabbithole_js::set_waited_clock(rabbithole_webgl::waited);
        rabbithole_js::set_helped_clock(rabbithole_webgl::vertex_time);
        rabbithole_webgl::set_cpu_clock(rabbithole_js::realm::thread_cpu_time);
        rabbithole_webgl::set_worker_start(rabbithole_js::realm::yield_to_others);
        rabbithole_webgl::set_stop_check(rabbithole_js::StopSignal::due_here);
        let is_worker = worker.is_some();
        let (service_context, service_registry) = service_worker::new_context(env, worker.as_ref().map(|w| w.1));
        let service_scope = service_worker::is_worker(&service_context);
        let (agent, index) = match shared {
            Some(agent) if worker.is_none() => {
                // The first realm of an agent made ahead of its document
                // (see `Agent::new_for_page`) is this document's.
                // (Not once it had one: a collected realm's number is given out again by `create_realm`.)
                let unclaimed = agent::table(agent.realm_mut()).is_some_and(|t| t.entries.is_empty());
                let index = if unclaimed { 0 } else { agent.realm_mut().create_realm() };
                (agent.clone(), index)
            }
            _ => (Agent::new_for_page(), 0),
        };
        let serial = agent::next_serial();
        crate::csp::forget_nonces(agent.realm_ptr(), index);
        crate::csp::forget_realm_verdicts(agent.realm_ptr());
        let frame = env.frame_id();
        let realm = agent.realm_mut();
        // Set up the new realm as the running one (the agent may be running
        // another realm's native right now: restored at the end).
        let outer_realm = realm.current_realm;
        let left = realm.leave_for_now(index);
        realm.switch_realm(index);
        let roots_before = realm.extra_roots.len();
        rabbithole_wasm_js::install(realm);
        let now = env.now_ms();
        let ready_state = if env.document_is_complete() { "complete" }
            else if env.document_is_interactive() { "interactive" }
            else { "loading" };
        let url_links = (
            realm.new_private_symbol(rabbithole_js::JsStr::new("URL.queryList")),
            realm.new_private_symbol(rabbithole_js::JsStr::new("URLSearchParams.url")),
        );
        let document_lists = ["forms", "images", "links", "anchors", "scripts", "embeds"]
            .map(|name| realm.new_private_symbol(rabbithole_js::JsStr::new(&format!("Document.{name}"))));
        // Windows of one site share a cluster; a document with an opaque
        // origin and a worker start in one of their own (a dedicated worker
        // then takes its owner's, see `finish_worker`).
        let agent_cluster = match rabbithole_net::Url::parse_absolute(&env.security_origin()) {
            Some(url) if !is_worker && !env.opaque_origin() && url.is_http() => agent_cluster::AgentCluster::for_site(&rabbithole_net::site_key(&url)),
            _ => agent_cluster::AgentCluster::alone(),
        };
        let state = Rc::new(RefCell::new(HostState {
            has_been_active: false,
            may_keep_open: false,
            close_watchers: 0,
            activation_until: 0.0,
            agent_cluster,
            indexed_db: None,
            wrappers: HashMap::default(),
            frame_retirement_epoch: 0,
            frame_roots: Default::default(),
            frame_roots_key: realm.new_private_symbol(rabbithole_js::JsStr::new("BridgeDocument.roots")),
            aria_references: Default::default(),
            child_lists: HashMap::default(),
            protos: HashMap::default(),
            frame_proxies: None,
            frame_proxy_lifetime: realm.new_private_symbol(rabbithole_js::JsStr::new("WindowProxy.lifetime")),
            shared_ranges: None,
            shared_range_lifetime: realm.new_private_symbol(rabbithole_js::JsStr::new("Range.lifetime")),
            parsed_selectors: HashMap::default(),
            url_links,
            document_lists,
            name_lists: realm.new_private_symbol(rabbithole_js::JsStr::new("Document.byName")),
            fetch_slots: fetch::FETCH_SLOTS.iter().map(|name| agent::shared_private_symbol(realm, &format!("fetch.slot.{name}"))).collect(),
            pair_iterator_owner: realm.new_private_symbol(rabbithole_js::JsStr::new("iterator.owner")),
            form_data_files: realm.new_private_symbol(rabbithole_js::JsStr::new("FormData.files")),
            constructing_form_data: Default::default(),
            dialog_transitions: Default::default(),
            dialog_close_requests: Default::default(),
            element_toggle_tasks: Default::default(),
            dialog_previous_focus: Default::default(),
            input_event_transfer: realm.new_private_symbol(rabbithole_js::JsStr::new("InputEvent.dataTransfer")),
            focus_event_view: realm.new_private_symbol(rabbithole_js::JsStr::new("FocusEvent.view")),
            error_event_arguments: realm.new_private_symbol(rabbithole_js::JsStr::new("ErrorEvent.arguments")),
            listeners: Default::default(),
            listener_counts: Default::default(),
            yielding: Vec::new(),
            touch_owned: false,
            listened: Default::default(),
            listened_reads: Default::default(),
            timers: Vec::new(),
            rafs: Vec::new(),
            next_timer_id: 1,
            last_frame: now,
            frame_serial: 0,
            render_suppressed: false,
            vt_pending: false,
            vt_hook: None,
            throttled: false,
            timer_gate: 0.0,
            hidden: false,
            hidden_since: 0.0,
            intensive_gate: 0.0,
            cur_chain: 0,
            grace_until: 0.0,
            last_tick: 0.0,
            last_tick_at: None,
            last_hidden: media::page_hidden(),
            unload_hidden: false,
            dirty: false,
            ready_state,
            loading: ready_state == "loading",
            parser_snapshot_nodes: env.doc().node_count(),
            parser_snapshot_cursor: None,
            current_script: None,
            running_module_script: false,
            running_async_script: false,
            focused: None,
            extra_docs: Vec::new(),
            window: realm.global(),
            document_obj: realm.global(),
            root_array: realm.new_array(Vec::new()),
            ran_scripts: HashSet::default(),
            force_async_scripts: HashMap::default(),
            unprepared_scripts: HashSet::default(),
            inline_handlers: HashMap::default(),
            observers: Vec::new(),
            selection_changes: Vec::new(),
            select_events: std::collections::VecDeque::new(),
            frames_pending_setup: Vec::new(),
            file_input_values: HashMap::default(),
            element_nonces: HashMap::default(),
            implicitly_focusable: HashSet::default(),
            mutation_records: HashMap::default(),
            recorded_docs: HashSet::default(),
            pending_observers: Vec::new(),
            pending_selectedcontent_updates: Default::default(),
            observer_links: None,
            mutation_job: None,
            mutation_job_queued: false,
            ce_upgraded: std::collections::HashSet::default(),
            ce_failed: std::collections::HashSet::default(),
            location_override: None,
            history_len: 1,
            history_state: Value::Null,
            history_entries: Vec::new(),
            history_index: 0,
            session_changes: Vec::new(),
            event_stack: Vec::new(),
            time_origin: now,
            resource_timing_hook: None,
            long_task_hook: None,
            resource_timing_wanted: true,
            deferred_flush_hook: None,
            console_marks: HashMap::default(),
            console_counts: HashMap::default(),
            pending_script_events: Vec::new(),
            looks: Default::default(),
            network_waiters: Vec::new(),
            pending_script_fetches: Vec::new(),
            script_fetches_left: false,
            pending_fetches: Vec::new(),
            keepalive_bytes: None,
            pending_fetch_reads: Vec::new(),
            deferred_natives: Vec::new(),
            modules: Default::default(),
            shadow: Default::default(),
            render: Default::default(),
            webanim: Default::default(),
            factories: HashMap::default(),
            report_buffer: Default::default(),
            reporting_observed: false,
            blob_urls: HashMap::default(),
            sockets: Default::default(),
            media: Default::default(),
            workers: Default::default(),
            worker_info: worker.clone(),
            worker_csp: None,
            worker_graph_csp: None,
            trusted_types_cache: std::cell::Cell::new(None),
            worker_referrer_policy: None,
            script_referrer_policies: HashMap::default(),
            service_worker: service_context,
            live_freed: Default::default(),
            doc_parsers: HashMap::default(),
            head_writes_before: None,
            throw_on_dynamic_markup: 0,
            own_roots: Vec::new(),
        }));
        {
            let root_array = state.borrow().root_array;
            realm.extra_roots.push(Value::Object(root_array));
        }
        // Console output goes to the environment.
        realm.set_console_sink(Box::new(|level, text| {
            if env::env_active() {
                with_env(|env| env.log(level, &text));
            } else {
                eprintln!("[console.{level}] {text}");
            }
        }));
        if let Some(t) = agent::table_mut(realm) {
            if t.entries.len() <= index as usize {
                t.entries.resize_with(index as usize + 1, || None);
            }
            t.entries[index as usize] = Some(agent::RealmEntry {
                state: state.clone(), frame, serial, attached: true, retired: None,
                template_frames: RefCell::new(Default::default()),
            });
        }
        let mut host = ScriptHost { agent, index, serial, frame, state, workers: Vec::new(), pending_workers: Vec::new(), service_workers: service_registry };
        // A worker's heap gets one more cycle after a big burst (see `Realm::gc_followup_pending`).
        host.agent.realm_mut().gc_followup_enabled = is_worker;
        host.agent.realm_mut().gc_headroom_enabled = !is_worker;
        {
            let _h = HostGuard::enter(env, &host);
            let realm = host.agent.realm_mut();
            events::install(realm);
            node::install(realm);
            element::install(realm);
            reflect::install(realm);
            document::install(realm);
            window::install(realm);
            frames::install(realm);
            windows::install(realm);
            cssom::install(realm);
            fetch::install(realm);
            misc::install(realm);
            observers::install(realm);
            shadow::install(realm);
            modules::install(realm);
            natives::install(realm);
            // [CEReactions]: reactions queued by a DOM method (setAttribute,
            // classList, reflected attributes...) run before it returns.
            realm.post_native = Some(shadow::run_pending_reactions);
            child_lists::install(realm);
            // The document wrapper (the JS-implemented APIs use `document`).
            let doc_obj = host::wrap_main(realm, Document::ROOT);
            if let V::Object(d) = doc_obj.v() {
                host.state.borrow_mut().document_obj = d;
            }
            // Web APIs written in JavaScript (DOMMatrix, CSSOM, ...).
            for (name, src) in JS_APIS {
                if let Err(e) = realm.eval_builtin(src, name) {
                    let msg = realm.error_to_string(&e);
                    eprintln!("[rabbithole] {name} failed: {msg}");
                }
                #[cfg(test)]
                builtin_cost::note(name, realm);
            }
            if worker.is_some() {
                if let Err(e) = realm.eval_builtin(WORKER_JS, "rabbithole:worker.js") {
                    let msg = realm.error_to_string(&e);
                    eprintln!("[rabbithole] worker.js failed: {msg}");
                }
                if service_scope {
                    if let Err(e) = realm.eval_builtin(include_str!("js/service_worker.js"), "rabbithole:service_worker.js") {
                        eprintln!("[rabbithole] service_worker.js failed: {}", realm.error_to_string(&e));
                    }
                }
            }
            // The paint tracker listens for pagehide in every document.
            // These setup listeners alone do not require a page to stay
            // alive when its frame is removed.
            for listener in host.state.borrow_mut().listeners.values_mut().flatten() {
                listener.builtin = true;
            }
            let _ = realm.eval("delete globalThis.__rhNative; delete globalThis.__rhClone; delete globalThis.__rhSW", "rabbithole:cleanup");
        }
        {
            let realm = host.agent.realm_mut();
            let own = agent::setup_roots(realm, roots_before, serial);
            host.state.borrow_mut().own_roots = own;
            realm.switch_realm(outer_realm);
            realm.back_to_realm(left);
        }
        host
    }

    /// Run `f` in this realm with `env` and the host state active. A Rust
    /// panic inside (outside any native function, which catch their own:
    /// an interpreter or event-dispatch bug) stops this entry point only:
    /// the interpreter stacks are restored, the error is logged, and the
    /// entry point returns its "nothing happened" value.
    fn enter<R: PanicFallback>(&mut self, env: &mut dyn HostEnv, f: impl FnOnce(&mut Realm) -> R) -> R {
        let details_toggles_pending = env.doc().has_pending_details_toggles();
        let _h = HostGuard::enter(env, self);
        let realm = self.agent.realm_mut();
        // Another realm of this agent may be running (a nested entry): it
        // gets the agent back as it was.
        let outer_realm = realm.current_realm;
        let left = realm.leave_for_now(self.index);
        if outer_realm != self.index {
            realm.switch_realm(self.index);
        }
        let mark = realm.stack_mark();
        let native_roots = realm.native_roots.len();
        // The outermost entry is one task for Long Tasks timing.
        let outermost = TASK_DEPTH.with(|d| { let v = d.get(); d.set(v + 1); v == 0 });
        let task_start = std::time::Instant::now();
        let r = match rabbithole_js::panics::catch(|| {
            host::release_retired_frame_roots(realm);
            // (The host can have changed its documents without script.)
            child_lists::follow(realm);
            if details_toggles_pending {
                element::queue_pending_details_toggles(realm, 0);
            }
            let result = f(realm);
            child_lists::check(realm);
            result
        }) {
            Ok(r) => r,
            Err((msg, loc)) => {
                let realm = self.agent.realm_mut();
                realm.unwind_to(&mark);
                let at = if loc.is_empty() { String::new() } else { format!(" at {loc}") };
                host::log("error", &format!("internal error: {msg}{at} (Rust panic caught; the page keeps running)"));
                R::after_panic(&msg)
            }
        };
        TASK_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        let task_ms = task_start.elapsed().as_secs_f64() * 1000.0;
        if outermost && task_ms >= LONG_TASK_MS {
            self.report_long_task(task_ms);
        }
        let realm = self.agent.realm_mut();
        // Natives called straight from the host leave their temporary roots
        // to their caller: they end with the entry, or whatever a turn
        // delivers would last as long as the page.
        realm.native_roots.truncate(native_roots);
        if realm.current_realm != outer_realm {
            realm.switch_realm(outer_realm);
        }
        realm.back_to_realm(left);
        r
    }

    /// Tell the page's Long Tasks code about a task of `task_ms` that just ended.
    fn report_long_task(&mut self, task_ms: f64) {
        let Some(hook) = self.state.borrow().long_task_hook.clone() else { return };
        let origin = self.state.borrow().time_origin;
        let end = with_env(|env| env.now_ms()) - origin;
        let realm = self.agent.realm_mut();
        realm.begin_task();
        if let Err(error) = realm.call(hook, Value::Undefined, &[Value::Number((end - task_ms).max(0.0)), Value::Number(task_ms)]) {
            let text = realm.error_to_string(&error);
            host::log("error", &format!("Uncaught {text} (long task)"));
        }
        realm.run_jobs();
    }

    /// This host's realm, made the running one of its agent.
    fn own_realm(&self) -> &mut Realm {
        let realm = self.agent.realm_mut();
        if realm.current_realm != self.index {
            realm.switch_realm(self.index);
        }
        realm
    }

    /// The module script at `url` was requested with
    /// `crossorigin=use-credentials`: so are its imports.
    pub fn include_module_credentials(&mut self, url: &str) {
        self.state.borrow_mut().modules.include_credentials.insert(url.to_string());
    }

    /// Evaluate a fetched module after the caller has checked the script's
    /// policy. Imports in this realm share the entry's record.
    pub fn run_external_module(&mut self, env: &mut dyn HostEnv, source: &str, url: &str) -> Result<(), String> {
        self.own_realm().begin_task_with(script_budget(source.len()));
        self.enter(env, |realm| modules::run_module_script(realm, None, source, url, true)).result
    }

    /// Whether a module that script element `node` needs is still on its way.
    /// The first call compiles the script and requests what it imports, in the
    /// background and in parallel; the caller has checked the script's policy.
    /// Modules that arrive are taken in here and by [`Self::run_timers`].
    pub fn module_graph_coming(&mut self, env: &mut dyn HostEnv, node: NodeId, source: &str, url: &str, external: bool) -> bool {
        self.own_realm().begin_task_with(script_budget(source.len()));
        self.enter(env, |realm| modules::script_graph_coming(realm, node, source, url, external))
    }

    /// Evaluate the module script of element `node`, external or inline.
    /// False: something it imports could not be fetched, which is an `error`
    /// event at the element. (An exception is reported here.)
    pub fn run_module_element(&mut self, env: &mut dyn HostEnv, node: NodeId, source: &str, url: &str, external: bool) -> bool {
        self.own_realm().begin_task_with(script_budget(source.len()));
        !self.enter(env, |realm| modules::run_module_script(realm, Some(node), source, url, external)).not_fetched
    }

    /// Whether modules requested in the background are still to be taken in.
    pub fn modules_coming(&self) -> bool {
        self.state.borrow().modules.waiting()
    }

    /// Whether scripts that scripts inserted are still to run: their source
    /// or, for a module, something it imports is on its way.
    pub fn inserted_scripts_wait(&self) -> bool {
        !self.state.borrow().pending_script_fetches.is_empty()
    }

    /// Evaluate a classic script or inline module. Errors are logged and returned.
    ///
    /// Modules are compiled with `url` as their URL, linked (dependencies
    /// fetched synchronously through [`HostEnv::fetch`], bare specifiers
    /// resolved through the document's import maps) and evaluated; pending
    /// jobs are drained afterwards.
    pub fn run_script(&mut self, env: &mut dyn HostEnv, source: &str, url: &str, is_module: bool) -> Result<(), String> {
        if is_module {
            self.own_realm().begin_task_with(script_budget(source.len()));
            return self.enter(env, |realm| modules::run_module_script(realm, None, source, url, false)).result;
        }
        self.run_classic_script(env, source, url, false)
    }

    /// [`ScriptHost::run_script`] for a classic script whose errors are muted
    /// (see [`mutes_errors`]).
    pub fn run_muted_script(&mut self, env: &mut dyn HostEnv, source: &str, url: &str) -> Result<(), String> {
        self.run_classic_script(env, source, url, true)
    }

    fn run_classic_script(&mut self, env: &mut dyn HostEnv, source: &str, url: &str, muted: bool) -> Result<(), String> {
        self.own_realm().begin_task_with(script_budget(source.len()));
        self.enter(env, |realm| {
            let r = realm.run_loaded_script(source, url, false, muted).map_err(|(_, e)| e);
            let _error_root = r.as_ref().err().map(|e| realm.root(e.clone()));
            shadow::flush(realm);
            match r {
                Ok(_) => Ok(()),
                Err(e) => {
                    if muted {
                        host::report_muted_error(realm, &e);
                        return Err("Script error.".into());
                    }
                    let msg = realm.error_to_string(&e);
                    host::report_error(realm, &e, url);
                    Err(msg)
                }
            }
        })
    }

    /// Install an import map (the JSON text of a `<script type="importmap">`).
    /// Entries already defined by earlier maps win. Keys and addresses are
    /// resolved against the document base URL when used.
    pub fn set_import_map(&mut self, json: &str) -> Result<(), String> {
        let realm = self.own_realm();
        let map = match modules::parse_import_map(realm, json) {
            Ok(m) => m,
            Err(e) => return Err(realm.error_to_string(&e)),
        };
        self.state.borrow_mut().modules.import_map.merge(map);
        Ok(())
    }

    /// Mark a script element as the running one (`document.currentScript`)
    /// and as already executed.
    pub fn set_current_script(&mut self, node: Option<NodeId>) {
        let mut st = self.state.borrow_mut();
        st.current_script = node.map(NodeRef::main);
        if let Some(n) = node {
            st.ran_scripts.insert(n);
        }
    }

    /// External async scripts cannot implicitly reopen a parsed document
    /// through document.write, including during their microtask checkpoint.
    pub fn set_running_async_script(&mut self, running: bool) {
        self.state.borrow_mut().running_async_script = running;
    }

    /// Mark script elements present at load time as executed by the engine
    /// (so inserting them again does not rerun them).
    /// The document of frame `frame_id` was replaced: drop this realm's
    /// node wrappers, listeners and inline handlers keyed by its node ids
    /// (they would otherwise resolve to unrelated nodes of the new
    /// document). Existing JS references keep pointing at nothing useful;
    /// new lookups get fresh wrappers.
    pub fn forget_frame_document(&mut self, frame_id: u64) {
        if frame_id >= host::FRAME_DOC as u64 {
            return;
        }
        let doc = host::FRAME_DOC | frame_id as u32;
        let mut st = self.state.borrow_mut();
        if !st.aria_references.is_empty() {
            let removed_owners: Vec<_> = st.wrappers.iter().filter_map(|(key, &owner)| (key.doc == doc).then_some(owner)).collect();
            for owner in removed_owners {
                st.aria_references.remove(&owner);
            }
        }
        st.wrappers.retain(|k, _| k.doc != doc);
        // Caches keyed by (document, node id): node ids of the new
        // document start over, so a stale `childNodes` list (stamped with an
        // epoch the new document can reach again) would be served.
        st.child_lists.retain(|k, _| k.doc != doc);
        st.ce_upgraded.retain(|k| k.doc != doc);
        st.shadow.instances.retain(|k, _| k.doc != doc);
        st.ce_failed.retain(|k| k.doc != doc);
        st.shadow.slot_cache.retain(|k, _| k.doc != doc);
        st.shadow.manual.retain(|slot, nodes| {
            nodes.retain(|node| node.doc != doc);
            slot.doc != doc && !nodes.is_empty()
        });
        st.listeners.retain(|k, _| !matches!(k, TargetKey::Node(n) if n.doc == doc));
        st.listener_counts.retain(|(k, _), _| !matches!(k, TargetKey::Node(n) if n.doc == doc));
        st.inline_handlers.retain(|(n, _), _| n.doc != doc);
        crate::csp::forget_handler_verdicts(doc);
    }

    /// The document already finished loading (a realm created after the
    /// fact, e.g. for an initial about:blank frame): `readyState` is
    /// "complete" and `document.write` opens a new parser.
    pub fn mark_loaded(&mut self) {
        let mut st = self.state.borrow_mut();
        st.loading = false;
        st.ready_state = "complete";
    }

    /// The response for a `blob:` URL created by this realm
    /// (`URL.createObjectURL`), e.g. to navigate a frame to it.
    pub fn blob_url_response(&self, url: &str, requester: &str) -> Option<rabbithole_net::Response> {
        let _s = StateGuard::enter(self.state.clone());
        fetch::blob_entry(url, requester)
    }

    pub fn mark_script_ran(&mut self, node: NodeId) {
        self.state.borrow_mut().ran_scripts.insert(node);
    }

    /// Dispatch an event to a node (bubbling through its ancestors and the
    /// window). Returns whether the default was prevented and the default
    /// action the embedder should perform.
    pub fn dispatch_event(&mut self, env: &mut dyn HostEnv, target: NodeId, event_type: &str, init: EventInit) -> DispatchResult {
        self.enter(env, |realm| {
            let r = events::dispatch(realm, TargetKey::Node(NodeRef::main(target)), event_type, init, true);
            shadow::flush(realm);
            r
        })
    }

    pub fn submit_form_from_user(&mut self, env: &mut dyn HostEnv, form: NodeId, submitter: Option<NodeId>) -> bool {
        self.enter(env, |realm| {
            let cancelled = events::submit_from_activation(realm, NodeRef::main(form), submitter);
            shadow::flush(realm);
            cancelled
        })
    }

    /// Has the document an active `CloseWatcher`?
    pub fn has_close_watcher(&self) -> bool { self.state.borrow().close_watchers > 0 }

    /// The user asks to close `dialog`, or else the last close watcher made
    /// after `after`. Whether there was one.
    pub fn close_request(&mut self, env: &mut dyn HostEnv, dialog: Option<NodeId>, after: u64) -> bool {
        self.enter(env, |realm| {
            if let Some(dialog) = dialog {
                let _ = element::request_dialog_close(realm, NodeRef::main(dialog), None, None, true);
                shadow::flush(realm);
                return true;
            }
            let callback = state().borrow().factories.get("closeWatcherRequest").cloned();
            let Some(callback) = callback else { return false };
            let result = host::call_logged(realm, &callback, Value::Undefined, &[Value::Number(after as f64)], "close request");
            shadow::flush(realm);
            realm.to_boolean(&result)
        })
    }

    pub fn popover_action(&mut self, env: &mut dyn HostEnv, target: NodeId, dismiss: bool, restore_focus: bool) -> bool {
        self.enter(env, |realm| {
            let changed = events::popover_action(realm, NodeRef::main(target), dismiss, restore_focus);
            shadow::flush(realm);
            changed
        })
    }

    pub fn activate_button_command(&mut self, env: &mut dyn HostEnv, button: NodeId) -> bool {
        self.enter(env, |realm| {
            let handled = events::activate_button_command(realm, NodeRef::main(button));
            shadow::flush(realm);
            handled
        })
    }

    /// Execute the default edit after a trusted beforeinput event. The
    /// editing implementation is captured at startup and shared with
    /// execCommand. The embedder sends input only if this changed the DOM.
    pub fn user_edit(&mut self, env: &mut dyn HostEnv, target: NodeId, command: &str, text: &str) -> bool {
        self.enter(env, |realm| {
            let factory = state().borrow().factories.get("userEdit").cloned();
            let Some(factory) = factory else { return false };
            let host = host::wrap_main(realm, target);
            let changed = host::call_logged(realm, &factory, Value::Undefined, &[host, Value::str(command), Value::str(text)], "keyboard editing");
            shadow::flush(realm);
            realm.to_boolean(&changed)
        })
    }

    pub fn replay_edit(&mut self, env: &mut dyn HostEnv, target: NodeId, redo: bool) -> bool {
        self.enter(env, |realm| {
            let changed = natives::replay_edit(realm, host::NodeRef { doc: 0, node: target }, redo);
            shadow::flush(realm);
            changed
        })
    }

    /// A clipboard gesture delivered by the embedder. Only this entry point
    /// receives data supplied by the UI for the current paste.
    pub fn clipboard_gesture(&mut self, env: &mut dyn HostEnv, command: &str, text: &str, html: Option<&str>) -> ClipboardGesture {
        self.enter(env, |realm| {
            let Some(f) = state().borrow().factories.get("clipboardGesture").cloned() else { return ClipboardGesture::Ignored };
            let args = [Value::str(command), Value::str(text), html.map(Value::str).unwrap_or(Value::Null)];
            let result = host::call_logged(realm, &f, Value::Undefined, &args, "clipboard editing");
            shadow::flush(realm);
            match result.v() {
                V::String(text) => ClipboardGesture::Copied(text.to_rust_string()),
                V::Bool(true) => ClipboardGesture::Handled,
                _ => ClipboardGesture::Ignored,
            }
        })
    }

    /// Make the frame element `node` fullscreen, or end that, on behalf of
    /// the document in it, with the events of the fullscreen steps.
    pub fn frame_fullscreen(&mut self, env: &mut dyn HostEnv, node: NodeId, on: bool) {
        self.enter(env, |realm| {
            let Some(f) = state().borrow().factories.get("frameFullscreen").cloned() else { return };
            let element = host::wrap(realm, host::NodeRef::main(node));
            host::call_logged(realm, &f, Value::Undefined, &[element, Value::Bool(on)], "fullscreen");
            shadow::flush(realm);
        })
    }

    /// Run a request from a same-origin ancestor's realm in this realm
    /// (see [`FrameCall`]). Microtasks it queues run at the caller's next
    /// microtask checkpoint ([`HostEnv::frame_checkpoint`]).
    pub fn frame_call(&mut self, env: &mut dyn HostEnv, call: FrameCall) -> FrameReply {
        self.enter(env, |realm| {
            let r = frames::foreign(realm, call);
            shadow::flush(realm);
            r
        })
    }

    /// HTML "update the rendering" right before a frame is painted: run
    /// the Resize / Intersection observer steps when observers are active
    /// and the DOM, scroll position or viewport changed since they last
    /// ran, so the frame shows what their callbacks change. Returns
    /// whether the hook ran.
    pub fn update_rendering(&mut self, env: &mut dyn HostEnv, now_ms: f64) -> bool {
        env.record_remembered_sizes();
        {
            let st = self.state.borrow();
            if !st.render.active || st.render.hook.is_none() {
                return false;
            }
        }
        self.enter(env, |realm| {
            let origin = state().borrow().time_origin;
            realm.begin_task();
            if !natives::update_rendering(realm, now_ms - origin, true) {
                return false;
            }
            realm.begin_task();
            shadow::flush(realm);
            realm.run_jobs();
            frames::checkpoint();
            true
        })
    }

    /// Report finished subresource fetches to Resource Timing (no-op until
    /// the page's performance code registered its hook).
    pub fn deliver_resource_timings(&mut self, env: &mut dyn HostEnv, records: &[ResourceTiming]) {
        if records.is_empty() || !self.state.borrow().resource_timing_wanted || self.state.borrow().resource_timing_hook.is_none() {
            return;
        }
        self.enter(env, |realm| {
            let (hook, origin) = {
                let st = state();
                let st = st.borrow();
                (st.resource_timing_hook.clone().unwrap(), st.time_origin)
            };
            let mut items = Vec::with_capacity(records.len());
            for r in records {
                let o = realm.new_object();
                let detail = r.detail.as_ref();
                for (key, value) in [
                    ("name", Value::str(&r.name)), ("initiatorType", Value::str(r.initiator_type)),
                    ("renderBlocking", Value::Bool(r.render_blocking)),
                    ("startTime", Value::Number(r.start_ms - origin)), ("responseStart", Value::Number(r.response_ms - origin)),
                    ("status", Value::Number(r.status as f64)), ("contentType", Value::str(&r.content_type)),
                    ("detailed", Value::Bool(detail.is_some())), ("redirected", Value::Bool(detail.is_some_and(|d| d.redirected))),
                    ("contentEncoding", Value::str(detail.map_or("", |d| &d.content_encoding))),
                    ("size", Value::Number(detail.map_or(0, |d| d.body_size) as f64)),
                ] {
                    realm.define_property(o, key, value, rabbithole_js::ALL);
                }
                items.push(Value::Object(o));
            }
            let list = realm.new_array(items);
            realm.begin_task();
            if let Err(error) = realm.call(hook, Value::Undefined, &[Value::Object(list)]) {
                let text = realm.error_to_string(&error);
                host::log("error", &format!("Uncaught {text} (resource timing)"));
            }
            realm.run_jobs();
        });
    }

    /// Recheck after an animation step, unless it only moved a subtree
    /// outside every observer. Read current flat parents so reparenting and
    /// slot assignment between frames do not leave a stale ancestor list.
    pub fn invalidate_animated_box(&mut self, doc: &Document, node: NodeId, local_transform: impl FnOnce() -> bool) {
        let mut st = self.state.borrow_mut();
        let r = &mut st.render;
        if !r.active || r.dirty == natives::RenderDirt::Invalid {
            return;
        }
        let affected = |&target: &NodeId| {
            if target >= doc.node_count() {
                return true;
            }
            let mut cur = Some(target);
            while let Some(n) = cur {
                if n == node { return true; }
                cur = doc.flat_parent(n);
            }
            false
        };
        if r.transform_targets.as_ref().is_none_or(|targets| !local_transform() || targets.iter().any(affected)) {
            r.invalidate();
        }
    }

    /// Something that observers depend on changed outside of scripts
    /// (e.g. an inner scroll container scrolled): run the "update the
    /// rendering" hook (IntersectionObserver / ResizeObserver) soon.
    pub fn invalidate_rendering(&mut self) {
        self.state.borrow_mut().render.invalidate();
    }

    /// Dispatch an event on `window` (`load`, `resize`, `scroll`, ...).
    pub fn dispatch_window_event(&mut self, env: &mut dyn HostEnv, event_type: &str) -> DispatchResult {
        if matches!(event_type, "scroll" | "resize") {
            self.state.borrow_mut().render.invalidate();
        }
        if event_type == "scroll" {
            // Viewport scrolling fires `scroll` at the Document, bubbling
            // to the window (CSSOM View §13.1): `document.addEventListener
            // ('scroll', ...)` must see it too.
            return self.enter(env, |realm| events::dispatch(realm, TargetKey::Node(NodeRef::main(Document::ROOT)), event_type, EventInit::simple(true, false), true));
        }
        let result = self.enter(env, |realm| events::dispatch(realm, TargetKey::Window, event_type, EventInit::simple(false, false), true));
        if event_type == "unload" {
            // The document is discarded: its deferred fetches (fetchLater)
            // go out now, whatever the page did with its listeners.
            self.flush_deferred_fetches(env);
        }
        if event_type == "pagehide" && !media::page_hidden() && !std::mem::replace(&mut self.state.borrow_mut().unload_hidden, true) {
            // Unloading a visible document hides it (after pagehide, before unload).
            self.enter(env, |realm| events::dispatch(realm, TargetKey::Node(NodeRef::main(Document::ROOT)), "visibilitychange", EventInit::simple(true, false), true));
        }
        result
    }

    /// Would unloading run a page callback or a pending deferred fetch?
    pub fn has_unload_work(&self, doc: &Document) -> bool {
        let st = self.state.borrow();
        let listens = |key, types: &[&str]| st.listeners.get(&key).is_some_and(|list| {
            list.iter().any(|listener| !listener.builtin && !listener.removed.get() && types.contains(&listener.ty.as_str()))
        });
        st.deferred_flush_hook.is_some()
            || listens(TargetKey::Window, &["pagehide", "unload", "visibilitychange"])
            || listens(TargetKey::Node(NodeRef::main(Document::ROOT)), &["visibilitychange"])
            || doc.body().is_some_and(|node| doc.attr(node, "onpagehide").is_some() || doc.attr(node, "onunload").is_some())
    }

    fn flush_deferred_fetches(&mut self, env: &mut dyn HostEnv) {
        let Some(hook) = self.state.borrow_mut().deferred_flush_hook.take() else { return };
        self.enter(env, |realm| {
            realm.begin_task();
            if let Err(error) = realm.call(hook, Value::Undefined, &[]) {
                let text = realm.error_to_string(&error);
                host::log("error", &format!("Uncaught {text} (deferred fetches)"));
            }
            realm.run_jobs();
        });
    }

    /// Activate a details disclosure through the normal attribute mutation path.
    pub fn toggle_details(&mut self, env: &mut dyn HostEnv, node: NodeId) {
        self.enter(env, |realm| element::toggle_details(realm, NodeRef::main(node)));
    }

    /// Apply an embedder fragment navigation to the existing realm. Events are
    /// queued as tasks, exactly like the Location.hash setter; no JS is evaluated.
    pub fn navigate_fragment(&mut self, env: &mut dyn HostEnv, old_url: &str, new_url: &str, push: bool, traversal: bool) {
        self.enter(env, |realm| window::navigate_fragment(realm, old_url, new_url, push, traversal));
    }

    /// Deliver a message another frame posted to this window (`data` is
    /// the serialized structured clone, `origin` the sender's origin,
    /// `source` the sender's frame id).
    pub fn deliver_message(&mut self, env: &mut dyn HostEnv, data: &str, origin: &str, source: u64) {
        self.message_grace(env);
        self.deliver_frame_message(env, data, origin, source, false);
    }

    /// Messages from an untrusted process cannot reference local transfer
    /// handles or choose arbitrary constructors in the receiving realm.
    pub fn deliver_remote_message(&mut self, env: &mut dyn HostEnv, data: &str, origin: &str, source: u64) {
        self.message_grace(env);
        self.deliver_frame_message(env, data, origin, source, true);
    }

    fn deliver_frame_message(&mut self, env: &mut dyn HostEnv, data: &str, origin: &str, source: u64, remote: bool) {
        self.enter(env, |realm| {
            if let Err(e) = frames::deliver(realm, data, origin, source, remote) {
                let msg = realm.error_to_string(&e);
                host::log("error", &format!("Uncaught {msg} (message event)"));
            }
        });
    }

    /// A same-origin document changed a storage area this document shares.
    pub fn deliver_storage_event(&mut self, env: &mut dyn HostEnv, key: Option<&str>, old: Option<&str>, new: Option<&str>, url: &str, local: bool) {
        self.enter(env, |realm| {
            if let Err(e) = window::storage_event(realm, key, old, new, url, local) {
                let msg = realm.error_to_string(&e);
                host::log("error", &format!("Uncaught {msg} (storage event)"));
            }
        });
    }

    /// A top-level context posted an owned structured clone to this one.
    pub fn deliver_window_message(&mut self, env: &mut dyn HostEnv, message: &WindowMessage) {
        self.enter(env, |realm| {
            if let Err(error) = windows::deliver(realm, message) {
                let text = realm.error_to_string(&error);
                host::log("error", &format!("Uncaught {text} (window message event)"));
            }
        });
    }

    /// Dispatch an event on `document`.
    pub fn dispatch_document_event(&mut self, env: &mut dyn HostEnv, event_type: &str, bubbles: bool) -> DispatchResult {
        self.enter(env, |realm| events::dispatch(realm, TargetKey::Node(NodeRef::main(Document::ROOT)), event_type, EventInit::simple(bubbles, false), true))
    }

    /// Finish loading: `readyState` → interactive, `DOMContentLoaded`,
    /// then `complete` and `load`.
    pub fn document_ready(&mut self, env: &mut dyn HostEnv) {
        self.document_parsed(env);
        self.document_loaded(env);
    }

    /// The parser finished. Eager child browsing contexts may still delay load.
    pub fn document_parsed(&mut self, env: &mut dyn HostEnv) {
        self.enter(env, |realm| {
            docparser::finish_snapshot(realm);
            {
                let st = state();
                let mut st = st.borrow_mut();
                st.ready_state = "interactive";
                st.loading = false;
            }
            events::dispatch(realm, TargetKey::Node(NodeRef::main(Document::ROOT)), "readystatechange", EventInit::simple(false, false), true);
            events::dispatch(realm, TargetKey::Node(NodeRef::main(Document::ROOT)), "DOMContentLoaded", EventInit::simple(true, false), true);
            realm.begin_task();
            realm.run_jobs();
        });
    }

    /// The document and its load-delaying resources have finished.
    pub fn document_loaded(&mut self, env: &mut dyn HostEnv) {
        self.fire_load(env);
        self.fire_pageshow(env);
    }

    /// `readyState` → complete and `load`; `fire_pageshow` comes next.
    pub fn fire_load(&mut self, env: &mut dyn HostEnv) {
        self.enter(env, |realm| {
            state().borrow_mut().ready_state = "complete";
            events::dispatch(realm, TargetKey::Node(NodeRef::main(Document::ROOT)), "readystatechange", EventInit::simple(false, false), true);
            events::dispatch(realm, TargetKey::Window, "load", EventInit::simple(false, false), true);
            realm.begin_task();
            realm.run_jobs();
        });
    }

    pub fn fire_pageshow(&mut self, env: &mut dyn HostEnv) {
        self.enter(env, |realm| {
            events::dispatch(realm, TargetKey::Window, "pageshow", EventInit::simple(false, false), true);
            realm.begin_task();
            realm.run_jobs();
        });
    }

    /// Drain microtasks, queued callbacks and mutation observer records.
    pub fn run_jobs(&mut self, env: &mut dyn HostEnv) {
        self.enter(env, |realm| {
            // A microtask checkpoint is a task of its own for the watchdog.
            realm.begin_task();
            for _ in 0..16 {
                if realm.timed_out() {
                    // Out of time: what is left runs at the next checkpoint.
                    break;
                }
                shadow::flush(realm);
                realm.run_jobs();
                if shadow::has_pending_reactions() || shadow::has_pending_slot_checks() {
                    shadow::drain_ce_reactions(realm);
                    shadow::check_slots(realm);
                }
                if !realm.has_pending_jobs() && !shadow::has_pending_reactions() && !shadow::has_pending_slot_checks() {
                    if docparser::finish_snapshot(realm) {
                        // Completion can run pending written scripts and
                        // queue jobs/reactions; drain them in this same
                        // bounded checkpoint before leaving.
                        continue;
                    }
                    break;
                }
            }
            // A watchdog/iteration limit must not leave the previous
            // engine script's insertion point active for the next task.
            docparser::finish_snapshot(realm);
            // HTML "notify about rejected promises"; listeners may queue
            // microtasks (and more rejections), so drain between rounds.
            for _ in 0..8 {
                if !window::notify_rejections(realm) {
                    break;
                }
                realm.run_jobs();
            }
            frames::checkpoint();
        });
    }

    /// Run timers and animation frames that are due at `now_ms`. Returns
    /// whether anything ran.
    ///
    /// Every callback is a task with its own watchdog budget
    /// ([`TASK_BUDGET`], 30 s), followed by a microtask checkpoint with its
    /// own budget: a callback that runs out of time gets a catchable
    /// `Error("Script execution timed out")` and, if it is still running
    /// after the grace period (`min(`[`TASK_GRACE`]`, budget)`), an
    /// uncatchable hard stop; either way it is stopped alone. After
    /// [`TICK_SLICE`] of timer work the call yields; timers still due stay
    /// due and run on the next call.
    pub fn run_timers(&mut self, env: &mut dyn HostEnv, now_ms: f64) -> bool {
        self.poll_script_fetches(env.network_signal().as_ref());
        self.run_timers_after_script_poll(env, now_ms)
    }

    /// Take a snapshot of completed dynamic scripts before the embedder
    /// drains Resource Timing. Each response is sent after its timing entry.
    pub fn poll_script_fetches(&mut self, signal: Option<&NetworkSignal>) {
        let mut st = self.state.borrow_mut();
        st.looks.scripts.take(signal);
        node::poll_script_fetches(&mut st.pending_script_fetches);
    }

    /// Like [`Self::run_timers`] after [`Self::poll_script_fetches`]. Responses
    /// that arrived during this tick wait until their timings can be delivered.
    pub fn run_timers_after_script_poll(&mut self, env: &mut dyn HostEnv, now_ms: f64) -> bool {
        let own = self.enter(env, |realm| {
            let slice_end = std::time::Instant::now() + TICK_SLICE;
            let slice_end = realm.wall_deadline().map(|deadline| deadline.min(slice_end)).unwrap_or(slice_end);
            {
                let st = state();
                let mut st = st.borrow_mut();
                st.last_tick = now_ms;
                st.last_tick_at = Some(std::time::Instant::now());
            }
            realm.begin_task();
            // The embedder showed or hid the tab: document.hidden changed.
            let hidden = media::page_hidden();
            let visibility_changed = std::mem::replace(&mut state().borrow_mut().last_hidden, hidden) != hidden;
            if visibility_changed {
                events::dispatch(realm, TargetKey::Node(NodeRef::main(Document::ROOT)), "visibilitychange", EventInit::simple(true, false), true);
            }
            let mut ran = visibility_changed;
            ran |= node::run_ready_script_fetches(realm);
            // Input and rendering come between the scripts that are ready;
            // timers, messages and answers come after them.
            let scripts_left = state().borrow().script_fetches_left;
            if !scripts_left {
                ran |= modules::run_ready_imports(realm);
                ran |= fetch::run_ready_fetches(realm);
                ran |= run_network_waiters(realm);
                ran |= indexed_db::deliver_notices(realm);
            }
            // Timers due, in order of due time then id. Fetch completions
            // may have used the whole slice: a due timer still gets one
            // task per call (and a short slice), so a backlog of completions does
            // not starve timers until it is gone.
            let mut timers_run = 0usize;
            let timers_start = std::time::Instant::now();
            let mut timer_ran = false;
            let mut chained_ran = false;
            while !scripts_left {
                if ran && timers_run > 0 && std::time::Instant::now() >= slice_end
                    && timers_start.elapsed() >= TIMERS_MIN_SLICE
                {
                    // Yield to the event loop (input, rendering); the timers
                    // still due run on the next call.
                    break;
                }
                let next = {
                    let st = state();
                    let mut st = st.borrow_mut();
                    let mut best: Option<usize> = None;
                    // A throttled document runs its timers in batches.
                    let throttling = st.throttling_at(now_ms);
                    let gated = throttling && now_ms < st.timer_gate;
                    let intensive = throttling && st.intensive_at(now_ms);
                    for (i, t) in st.timers.iter().enumerate() {
                        if t.due > now_ms || gated || (intensive && t.chain >= INTENSIVE_CHAIN && now_ms < st.intensive_gate) {
                            continue;
                        }
                        let better = match best {
                            None => true,
                            Some(b) => {
                                let tb = &st.timers[b];
                                t.due < tb.due || (t.due == tb.due && t.id < tb.id)
                            }
                        };
                        if better {
                            best = Some(i);
                        }
                    }
                    best.map(|i| {
                        let t = &mut st.timers[i];
                        let chain = t.chain;
                        let item = (t.callback.clone(), t.args.clone(), t.interval, chain, t.host_task);
                        match t.interval {
                            Some(iv) => {
                                t.due = now_ms + iv;
                                t.chain = chain.saturating_add(1);
                            }
                            None => {
                                st.timers.remove(i);
                            }
                        }
                        item
                    })
                };
                let Some((cb, args, interval, chain, host_task)) = next else { break };
                ran = true;
                timers_run += 1;
                timer_ran = true;
                chained_ran |= chain >= INTENSIVE_CHAIN;
                state().borrow_mut().cur_chain = if host_task { 0 } else { chain.saturating_add(1) };
                realm.begin_task();
                // (HTML's timer initialization steps: `this` is the global object.)
                let this = if host_task { Value::Undefined } else { Value::Object(realm.global()) };
                host::call_logged(realm, &cb, this, &args, "timer");
                state().borrow_mut().cur_chain = 0;
                realm.begin_task();
                shadow::flush(realm);
                if interval.is_none() {
                    host::unroot_value(realm, &cb);
                    for a in &args {
                        host::unroot_value(realm, a);
                    }
                }
                realm.run_jobs();
                frames::checkpoint();
            }
            if timer_ran {
                let st = state();
                let mut st = st.borrow_mut();
                st.timer_gate = if st.throttling_at(now_ms) { now_ms + THROTTLED_TIMER_BATCH_MS } else { 0.0 };
                if chained_ran && st.throttling_at(now_ms) && st.intensive_at(now_ms) {
                    st.intensive_gate = now_ms + INTENSIVE_BATCH_MS;
                }
            }
            // Animation frames (~60 Hz).
            let frame_due = {
                let st = state();
                let st = st.borrow();
                !st.throttling_at(now_ms) && !st.render_suppressed && (!st.rafs.is_empty() || st.webanim.frames_wanted() || st.vt_pending) && now_ms - st.last_frame >= 16.0
            };
            if frame_due {
                let held = webgl::frames_held();
                let rafs = {
                    let st = state();
                    let mut st = st.borrow_mut();
                    st.last_frame = now_ms;
                    st.frame_serial += 1;
                    // (They run at a later frame.)
                    if held { Vec::new() } else { std::mem::take(&mut st.rafs) }
                };
                let origin = state().borrow().time_origin;
                // Update animations and send their events, then the
                // animation frame callbacks (HTML "update the rendering").
                if webanim::frame(realm, now_ms - origin) {
                    ran = true;
                    realm.begin_task();
                    shadow::flush(realm);
                    realm.run_jobs();
                }
                for r in rafs {
                    ran = true;
                    realm.begin_task();
                    host::call_logged(realm, &r.callback, Value::Undefined, &[Value::Number(now_ms - origin)], "requestAnimationFrame");
                    realm.begin_task();
                    host::unroot_value(realm, &r.callback);
                    shadow::flush(realm);
                }
                // HTML "update the rendering": perform pending view transition
                // operations, after the animation frame callbacks.
                let hook = {
                    let st = state();
                    let st = st.borrow();
                    st.vt_pending.then(|| st.vt_hook.clone()).flatten()
                };
                if let Some(hook) = hook {
                    ran = true;
                    realm.begin_task();
                    host::call_logged(realm, &hook, Value::Undefined, &[], "view transition frame");
                    shadow::flush(realm);
                }
                realm.begin_task();
                realm.run_jobs();
                frames::checkpoint();
            }
            // Network connections (WebSocket / EventSource).
            if sockets::has_connections() {
                let until = slice_end.max(std::time::Instant::now() + SOCKETS_MIN_SLICE);
                ran |= sockets::run(realm, until);
            }
            // Update the rendering: Resize / Intersection observers.
            let origin = state().borrow().time_origin;
            realm.begin_task();
            env::with_env(|e| e.record_remembered_sizes());
            if natives::update_rendering(realm, now_ms - origin, false) {
                ran = true;
                realm.begin_task();
                shadow::flush(realm);
                realm.run_jobs();
            }
            ran
        });
        let workers = !self.workers.is_empty() || !self.pending_workers.is_empty() || self.has_worker_work();
        let ran_workers = workers && self.pump_workers(env, now_ms);
        let ran_service_workers = self.pump_service_workers(env, now_ms);
        own | ran_workers | ran_service_workers
    }

    /// A message arrived: the page may answer it with timers; keep it
    /// responsive for a few seconds.
    fn message_grace(&self, env: &dyn HostEnv) {
        let mut st = self.state.borrow_mut();
        st.grace_until = env.now_ms() + THROTTLE_GRACE_MS;
    }

    /// Offscreen embedded documents (not the page's visibility: `document.hidden`
    /// is unchanged) stop animation frames and run timers once a second,
    /// unless media is playing. Turning it off releases everything at once.
    pub fn set_throttled(&self, on: bool) {
        let mut st = self.state.borrow_mut();
        if st.throttled == on { return; }
        st.throttled = on;
        st.timer_gate = 0.0;
    }

    /// Advance the document timeline to the CSS sample in engine milliseconds,
    /// without running the script animation hooks or requesting another frame.
    pub fn sample_animation_timeline(&self, now_ms: f64) {
        let mut st = self.state.borrow_mut();
        st.webanim.timeline = st.webanim.timeline.max(now_ms - st.time_origin);
    }

    /// Whether only scroll/view-timeline animations need frames, so the
    /// embedder should push `set_geometry_stamp` before asking `next_due`.
    pub fn watches_geometry(&self) -> bool {
        self.state.borrow().webanim.watch
    }

    /// A hash of what scroll and view timelines depend on (scroll offsets,
    /// layout). A change makes one animation frame due.
    pub fn set_geometry_stamp(&self, stamp: u64) {
        self.state.borrow_mut().webanim.stamp = stamp;
    }

    /// The document's tab is in the background (or shown again):
    /// `document.hidden` and `visibilityState` follow. A hidden document is
    /// also throttled by the embedder (`set_throttled`). Returns whether the
    /// state changed (the caller fires `visibilitychange`).
    pub fn set_hidden(&self, hidden: bool, now_ms: f64) -> bool {
        let mut st = self.state.borrow_mut();
        if st.hidden == hidden { return false; }
        st.hidden = hidden;
        // The caller fires visibilitychange itself: run_timers must not fire it again.
        st.last_hidden = hidden;
        st.hidden_since = now_ms;
        st.intensive_gate = 0.0;
        st.timer_gate = 0.0;
        true
    }

    /// Is the document hidden (`document.hidden`)?
    pub fn is_hidden(&self) -> bool {
        self.state.borrow().hidden
    }

    /// Number of animation frames run so far.
    pub fn frame_serial(&self) -> u64 {
        self.state.borrow().frame_serial
    }

    /// Earliest time (ms, same clock as `now_ms`) at which a timer or
    /// animation frame is due, if any.
    pub fn next_due(&self) -> Option<f64> {
        let st = self.state.borrow();
        let throttling = st.throttling_at(st.last_tick);
        let gate = if throttling { st.timer_gate } else { 0.0 };
        let intensive = throttling && st.intensive_at(st.last_tick);
        let mut due = st.timers.iter().map(|t| {
            let d = t.due.max(gate);
            if intensive && t.chain >= INTENSIVE_CHAIN { d.max(st.intensive_gate) } else { d }
        }).fold(None, |acc: Option<f64>, d| Some(acc.map(|a| a.min(d)).unwrap_or(d)));
        if !throttling && !st.render_suppressed && (!st.rafs.is_empty() || st.webanim.frames_wanted() || st.vt_pending) {
            let frame = st.last_frame + 16.0;
            due = Some(due.map(|d| d.min(frame)).unwrap_or(frame));
        }
        if st.media_active() && !throttling {
            // Media pipelines are polled by js/media.js timers; keep the
            // loop responsive. A throttled document polls them with its timers.
            let soon = st.last_tick + 50.0;
            due = Some(due.map(|d| d.min(soon)).unwrap_or(soon));
        }
        if let Some(soon) = st.sockets_due() {
            due = Some(due.map(|d| d.min(soon)).unwrap_or(soon));
        }
        if let Some(r) = natives::render_due(&st) {
            let r = r + st.time_origin;
            due = Some(due.map(|d| d.min(r)).unwrap_or(r));
        }
        if !st.workers.ops.is_empty() || st.last_hidden != media::page_hidden() || st.script_fetches_left {
            due = Some(st.last_tick);
        }
        if st.indexed_db.as_ref().is_some_and(indexed_db::Binding::has_work) {
            due = Some(due.map(|time| time.min(st.last_tick)).unwrap_or(st.last_tick));
        }
        let answers = (!st.pending_script_fetches.is_empty() && st.looks.scripts.stale())
            || (!st.pending_fetches.is_empty() && st.looks.fetches.stale())
            || (!st.pending_fetch_reads.is_empty() && st.looks.reads.stale())
            || (!st.network_waiters.is_empty() && st.looks.waiters.stale());
        if answers {
            // A background request may have been answered. Answers that come
            // in bursts are delivered every ~10 ms (a hidden tab: 250 ms).
            let soon = st.last_tick + if st.hidden && st.throttled { 250.0 } else { 10.0 };
            due = Some(due.map(|d| d.min(soon)).unwrap_or(soon));
        }
        if let Some(wait) = st.modules.due_in(&st.looks.modules) {
            let soon = st.last_tick + if st.hidden && st.throttled { 250.0 } else { wait };
            due = Some(due.map(|d| d.min(soon)).unwrap_or(soon));
        }
        drop(st);
        if let Some(limit) = self.xhr_timeout_due() {
            due = Some(due.map(|d| d.min(limit)).unwrap_or(limit));
        }
        if self.has_worker_work() {
            let now = self.state.borrow().last_tick;
            due = Some(due.map(|d| d.min(now)).unwrap_or(now));
        }
        if let Some(w) = self.workers_next_due() {
            due = Some(due.map(|d| d.min(w)).unwrap_or(w));
        }
        if let Some(w) = self.service_workers_due() {
            due = Some(due.map(|d| d.min(w)).unwrap_or(w));
        }
        due
    }

    /// When the first asynchronous XMLHttpRequest still waiting reaches its
    /// `timeout`. (One without a signal is looked at all the time anyway.)
    fn xhr_timeout_due(&self) -> Option<f64> {
        let st = self.state.borrow();
        let (tick, at) = (st.last_tick, st.last_tick_at?);
        if st.pending_fetches.is_empty() {
            return None;
        }
        // SAFETY: a host that is asked when it is due runs no script.
        let deadline = fetch::first_xhr_deadline(unsafe { &*self.agent.realm_ptr() }, &st.pending_fetches)?;
        Some(tick + deadline.saturating_duration_since(at).as_secs_f64() * 1000.0)
    }

    /// Time (ms) of the last `run_timers` call.
    pub fn last_tick(&self) -> f64 {
        self.state.borrow().last_tick
    }

    /// Whether anything waits for the network: a request, a connection or a
    /// worker's script (workers included).
    pub fn waits_for_network(&self) -> bool {
        let own = {
            let st = self.state.borrow();
            !st.pending_script_fetches.is_empty() || st.modules.waiting() || !st.pending_fetches.is_empty() || !st.pending_fetch_reads.is_empty() || !st.network_waiters.is_empty() || !st.sockets_idle()
        };
        own || self.workers_wait_for_network()
            || self.service_workers.as_ref().is_some_and(ServiceWorkerRegistry::waits_for_network)
    }

    /// Are there listeners for `event_type` on `node` (not counting ancestors)?
    pub fn has_listeners(&self, node: NodeId, event_type: &str) -> bool {
        let st = self.state.borrow();
        st.listener_counts.get(&(TargetKey::Node(NodeRef::main(node)), event_type.to_string())).map(|c| *c > 0).unwrap_or(false)
    }

    /// Whether the document is throttled now (offscreen, loaded, no media).
    pub fn throttling(&self) -> bool {
        self.state.borrow().throttling()
    }

    /// Is a media player or voice live in this document?
    /// Sound may be coming out (a playing, unmuted player or a Web Audio voice).
    pub fn media_audible(&self) -> bool {
        self.state.borrow().media_audible()
    }

    pub fn media_active(&self) -> bool {
        self.state.borrow().media_active()
    }

    /// Does any node listen for `event_type` (anywhere), or the window?
    pub fn any_listener_for(&self, event_type: &str) -> bool {
        self.state.borrow().listened().types.contains_key(event_type)
    }

    /// Does a listener that may cancel `event_type` (not passive) exist
    /// anywhere? (Wheel input must wait for those before scrolling.)
    pub fn any_blocking_listener_for(&self, event_type: &str) -> bool {
        self.state.borrow().listened().blocking.contains_key(event_type)
    }

    /// How often the listener tables were read through for the questions
    /// about any listener of the page.
    pub fn listener_table_reads(&self) -> u64 {
        self.state.borrow().listened_reads.get()
    }

    /// `(blocking, any)` for touch input: a non-passive `touchstart` or
    /// `touchmove` listener (or handler) exists / any `touch*` or
    /// `pointer*` listener exists. Handlers set through `on<type>`
    /// count as non-passive except on the window.
    pub fn touch_listeners(&self) -> (bool, bool) {
        self.state.borrow().listened().touch
    }

    /// Where the listeners that make `touch_listeners` answer "blocking"
    /// are: whether one is on the window or in another document, the nodes
    /// of this document that have one, and those with a `touchstart` or
    /// `pointerdown` listener of any kind.
    pub fn touch_targets(&self) -> (bool, Vec<NodeId>, Vec<NodeId>) {
        let l = self.state.borrow().listened();
        (l.touch_anywhere, l.touch_nodes.iter().copied().collect(), l.touch_start_nodes.iter().copied().collect())
    }

    /// Does a listener of the window or of one of `roots` (the document, its
    /// root and its body) cancel touches or wheels?
    pub fn root_stops_scroll(&self, roots: &[NodeId]) -> bool {
        let st = self.state.borrow();
        let l = st.listened();
        if !l.touch_anywhere && !l.touch_nodes.iter().any(|n| roots.contains(n)) && !l.blocking.contains_key("wheel") { return false; }
        std::iter::once(TargetKey::Window).chain(roots.iter().map(|&n| TargetKey::Node(NodeRef::main(n)))).any(|key| {
            ["touchmove", "wheel"].into_iter().any(|ty| st.any_cancels(key, ty))
        })
    }

    /// Something the page put over itself is gone (or is back) and the page
    /// does not know: a video it leaves still has to say that it waits for a
    /// tap. None is started.
    pub fn videos_left_alone(&mut self, env: &mut dyn HostEnv, alone: bool) {
        self.enter(env, |realm| media::left_alone(realm, alone));
    }

    /// From now on the listeners there are on the window and on `roots`
    /// cannot keep the page from scrolling; with none, all can again.
    /// Listeners added later can: a page adds those of a drag as it begins.
    pub fn set_yielding(&mut self, roots: &[NodeId]) {
        let mut st = self.state.borrow_mut();
        st.yielding = roots.to_vec();
        st.touch_owned = false;
        let yielding = st.yielding.clone();
        for (key, list) in st.listeners.iter_mut() {
            let root = matches!(key, TargetKey::Window) || matches!(key, TargetKey::Node(n) if n.doc == 0 && yielding.contains(&n.node));
            for l in list.iter_mut() {
                l.demoted = root && !yielding.is_empty() && !l.passive && !l.is_handler && matches!(&*l.ty, "touchstart" | "touchmove" | "wheel" | "mousewheel");
            }
        }
    }

    /// Is there a listener that could keep the page from scrolling and no
    /// longer can?
    pub fn has_demoted(&self) -> bool {
        self.state.borrow().listeners.values().flatten().any(|l| l.demoted && !l.removed.get())
    }

    /// The touch that begins is on something of the page's to drag: whoever
    /// hears it may cancel it.
    pub fn set_touch_owned(&self, owned: bool) {
        self.state.borrow_mut().touch_owned = owned;
    }

    pub fn touch_owned(&self) -> bool {
        self.state.borrow().touch_owned
    }

    /// Can a listener or handler of this element cancel events of type `ty`?
    pub fn cancels(&self, node: NodeId, ty: &str) -> bool {
        self.state.borrow().any_cancels(TargetKey::Node(NodeRef::main(node)), ty)
    }

    /// Does this element of the document have a listener or handler for `ty`?
    pub fn listens(&self, node: NodeId, ty: &str) -> bool {
        self.state.borrow().listener_counts.get(&(TargetKey::Node(NodeRef::main(node)), ty.to_string())).is_some_and(|&n| n > 0)
    }

    /// Changes whenever a listener or handler was added or removed.
    pub fn listener_revision(&self) -> (u64, u64) {
        self.state.borrow().listener_revision()
    }

    /// Does the element have a callable `on<ty>` handler property set by script?
    pub fn has_event_handler(&mut self, env: &mut dyn HostEnv, node: NodeId, ty: &str) -> bool {
        let Some(object) = self.state.borrow().wrappers.get(&NodeRef::main(node)).copied() else { return false };
        self.enter(env, |realm| {
            let handler = host::get_hidden(realm, object, &format!("__on_{ty}"));
            realm.is_callable(&handler)
        })
    }

    /// Does `node` have any listener at all?
    pub fn element_has_any_listener(&self, node: NodeId) -> bool {
        let st = self.state.borrow();
        st.listeners.get(&TargetKey::Node(NodeRef::main(node))).map(|l| !l.is_empty()).unwrap_or(false)
    }

    /// Evaluate `src` and format the result (or error) for a console UI.
    pub fn eval_for_console(&mut self, env: &mut dyn HostEnv, src: &str) -> String {
        self.enter(env, |realm| match realm.eval(src, "console") {
            Ok(v) => rabbithole_js::builtins::global::inspect(realm, &v, 0),
            Err(e) => realm.error_to_string(&e),
        })
    }

    /// Has script mutated the DOM / styles since the last `take_dirty`?
    pub fn dirty(&self) -> bool {
        self.state.borrow().dirty
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.state.borrow_mut().dirty, false)
    }

    /// The pixels of 2D canvas surface `surface` (see
    /// [`HostEnv::set_canvas_surface`]) with the drawing recorded so far
    /// done: (width, height, straight RGBA). Call between script tasks.
    pub fn canvas_pixels(&self, surface: u32) -> Option<(u32, u32, Vec<u8>)> {
        let _s = StateGuard::enter(self.state.clone());
        canvas2d::surface_pixels(surface)
    }

    /// Hygiene hook when the embedder removes nodes.
    pub fn node_removed(&mut self, node: NodeId) {
        let mut st = self.state.borrow_mut();
        let key = TargetKey::Node(NodeRef::main(node));
        st.listeners.remove(&key);
        st.listener_counts.retain(|(k, _), _| *k != key);
    }

    /// The currently focused element as seen by scripts.
    pub fn focused(&self) -> Option<NodeId> {
        self.state.borrow().focused
    }

    /// Tell scripts which element is focused (from the embedder's focus
    /// handling) without dispatching events.
    pub fn set_focused(&mut self, node: Option<NodeId>) {
        self.state.borrow_mut().focused = node;
    }

    /// Same-document URL changes and traversal requests made by scripts
    /// since the last call, oldest first.
    pub fn take_session_changes(&mut self) -> Vec<SessionChange> {
        std::mem::take(&mut self.state.borrow_mut().session_changes)
    }

    /// The URL scripts moved the document to (fragment navigation,
    /// `pushState`), when it differs from the loaded one.
    pub fn location_override(&self) -> Option<String> {
        self.state.try_borrow().ok().and_then(|s| s.location_override.clone())
    }

    /// Content Security Policy for a parser-inserted script about to run:
    /// `url` for an external one (`script-src-elem`), else its inline
    /// `source`. Reports violations; returns whether it must not run.
    pub fn csp_blocks_script(&mut self, env: &mut dyn HostEnv, node: NodeId, url: Option<&Url>, source: &str) -> bool {
        let n = NodeRef { doc: 0, node };
        self.enter(env, |realm| match url {
            Some(url) => crate::csp::blocks_script_element(realm, n, url, true, None),
            None => crate::csp::blocks_inline_script(realm, n, source, true),
        })
    }

    /// Content Security Policy for a `javascript:` URL navigation started
    /// by element `node` (a click on a link): reports violations; returns
    /// whether it must not run.
    pub fn csp_blocks_javascript_url(&mut self, env: &mut dyn HostEnv, node: NodeId, url: &str) -> bool {
        let n = NodeRef { doc: 0, node };
        self.enter(env, |realm| crate::csp::blocks_javascript_url(realm, n, url))
    }

    /// Report the Content Security Policy violations of a request for
    /// `url` made by element `node` (`effective`: its effective directive,
    /// e.g. `img-src`) at the element; returns whether a policy blocks it.
    pub fn csp_report_url(&mut self, env: &mut dyn HostEnv, effective: &str, node: NodeId, url: &Url) -> bool {
        let n = NodeRef { doc: 0, node };
        self.enter(env, |realm| crate::csp::blocks(realm, effective, url, None, Some(n)))
    }

    /// Report a form's navigation that a redirect ended.
    pub fn csp_report_refused_form(&mut self, env: &mut dyn HostEnv, refused: &rabbithole_net::csp::RefusedForm) {
        self.enter(env, |realm| crate::csp::report_refused_form(realm, refused));
    }

    /// Report the Content Security Policy violations of a stylesheet:
    /// `<link>` element `node` for `url`, or inline content `source` (a
    /// `<style>` element's text for `style-src-elem`, a `style` attribute
    /// for `style-src-attr`); returns whether a policy blocks it.
    pub fn csp_report_style(&mut self, env: &mut dyn HostEnv, node: NodeId, effective: &str, url: Option<&Url>, source: &str) -> bool {
        let n = NodeRef { doc: 0, node };
        self.enter(env, |realm| match url {
            None if effective == "script-src-attr" => {
                crate::csp::check_handler_attributes(realm, n);
                false
            }
            Some(url) => crate::csp::blocks_style_link(realm, n, url),
            None => crate::csp::blocks_inline_style(realm, n, effective, source),
        })
    }

    /// Report `violations` already found of a request of `node` for `url`.
    pub fn csp_report_found(&mut self, env: &mut dyn HostEnv, node: NodeId, url: &Url, violations: &[rabbithole_net::csp::Violation]) {
        let n = NodeRef { doc: 0, node };
        self.enter(env, |realm| violations.iter().for_each(|v| crate::csp::report(realm, v, url, Some(n))));
    }

    /// The referrer policy of requests from this realm: a worker's own,
    /// else the document's.
    pub(crate) fn request_referrer_policy(&self, env: &dyn HostEnv) -> rabbithole_net::ReferrerPolicy {
        self.state.borrow().worker_referrer_policy.unwrap_or_else(|| env.referrer_policy())
    }

    /// Remember the nonce of the script element `node` run as `name`, for
    /// the module imports it makes.
    pub fn note_script_nonce(&mut self, name: &str, node: NodeId, doc: &Document) {
        if let Some(nonce) = doc.attr(node, "nonce").filter(|n| !n.is_empty()) {
            crate::csp::note_nonce(self.agent.realm_ptr(), self.index, name, nonce);
        }
    }

    /// Set the referrer policy of a worker realm.
    pub(crate) fn set_worker_referrer_policy(&self, policy: rabbithole_net::ReferrerPolicy) {
        self.state.borrow_mut().worker_referrer_policy = Some(policy);
    }

    /// Set the Content Security Policy list of a worker realm.
    pub(crate) fn set_worker_csp(&self, policies: Vec<rabbithole_net::csp::Policy>) {
        self.state.borrow_mut().worker_csp = Some(policies);
    }

    /// Start (`Some(creator policies)`) or end (`None`, returning the
    /// violations found) a module worker's top-level graph fetch.
    pub(crate) fn set_worker_graph_csp(&self, creator: Option<Vec<rabbithole_net::csp::Policy>>) -> Vec<(rabbithole_net::csp::Violation, rabbithole_net::Url)> {
        let mut st = self.state.borrow_mut();
        let old = std::mem::replace(&mut st.worker_graph_csp, creator.map(|p| (p, Vec::new())));
        old.map(|(_, v)| v).unwrap_or_default()
    }

    /// The document's URL as a request's referrer source: the URL scripts
    /// moved the document to (same origin), else the document URL; an
    /// about:srcdoc document's requests are referred by its creator (its
    /// fallback base URL).
    pub(crate) fn referrer_source(&self, env: &mut dyn HostEnv) -> rabbithole_net::Url {
        let document_url = env.document_url();
        if document_url.scheme == "about" && document_url.path == "srcdoc" {
            let base = env.base_url();
            if base.is_http() {
                return base;
            }
        }
        self.location_override()
            .and_then(|href| rabbithole_net::Url::parse_absolute(&href))
            .filter(|url| can_rewrite_url(&document_url, url))
            .unwrap_or(document_url)
    }

    /// The location `href` as scripts see it (after pushState).
    pub fn location_href(&self, env: &mut dyn HostEnv) -> String {
        match &self.state.borrow().location_override {
            Some(o) => o.clone(),
            None => env.document_url().to_string(),
        }
    }

    /// Force a garbage collection.
    pub fn gc(&mut self) {
        self.agent.realm_mut().gc();
        canvas2d::reap();
    }

    /// Garbage collector work in idle time (no script running) until
    /// `deadline`; returns whether collector work remains (see
    /// `Realm::gc_idle`).
    pub fn gc_idle(&mut self, deadline: std::time::Instant) -> bool {
        canvas2d::reap();
        self.agent.realm_mut().gc_idle(deadline)
    }

    /// The cycle that is owed to this host's heap and its workers', to its end
    /// or until `deadline`. Returns whether more remains.
    pub fn finish_owed_gc(&mut self, deadline: std::time::Instant) -> bool {
        let mut more = self.agent.realm_mut().finish_owed_gc(deadline);
        self.for_each_worker_realm(&mut |_, realm| more |= realm.finish_owed_gc(deadline));
        canvas2d::reap();
        more
    }

    /// Collector work after a task, when idle time did not bring it (see
    /// `Realm::gc_after_task`).
    pub fn gc_after_task(&mut self) {
        self.agent.realm_mut().gc_after_task();
    }

    /// Request one full collection in idle time (see
    /// `Realm::request_idle_gc`).
    pub fn request_idle_gc(&mut self) {
        self.agent.realm_mut().request_idle_gc();
    }

    /// Direct access to the realm (advanced embedders).
    pub fn realm(&mut self) -> &mut Realm {
        self.own_realm()
    }

    /// Watchdog aborts in this host, including scripts, jobs and handlers.
    /// The count survives per-task deadline resets.
    pub fn watchdog_abort_count(&self) -> u64 {
        self.agent.realm_mut().watchdog_abort_count()
    }

    /// Tasks in this host that exceeded their watchdog budget, whether the
    /// first expiry was caught by the script or not. Never less than
    /// [`ScriptHost::watchdog_abort_count`].
    pub fn watchdog_expiry_count(&self) -> u64 {
        self.agent.realm_mut().watchdog_expiry_count()
    }
}

impl Default for DispatchResult {
    fn default() -> Self {
        DispatchResult::nothing()
    }
}

/// The active environment, host state and realm of an entry point.
struct HostGuard {
    _active: agent::ActiveGuard,
    _state: StateGuard,
    _env: EnvGuard,
}

impl HostGuard {
    fn enter(env: &mut dyn HostEnv, host: &ScriptHost) -> HostGuard {
        let env_guard = EnvGuard::enter(env, host.serial);
        let state = StateGuard::enter(host.state.clone());
        let active = agent::ActiveGuard::enter(agent::Active { serial: host.serial, frame: host.frame, agent: host.agent.realm_ptr() });
        HostGuard { _active: active, _state: state, _env: env_guard }
    }
}

impl Drop for ScriptHost {
    fn drop(&mut self) {
        if let Some(cache) = &self.state.borrow().frame_proxies {
            frames::release_window_proxy_roots(cache);
        }
        // The realm stays in a shared agent (other realms may hold its
        // objects), without its document from now on.
        if let Some(e) = agent::table_mut(self.agent.realm_mut()).and_then(|t| t.entries.get_mut(self.index as usize)).and_then(Option::as_mut) {
            e.attached = false;
        }
        let alone = !self.shares_agent();
        let nodes: Vec<_> = self.state.borrow().wrappers.values().copied().collect();
        canvas2d::document_gone(self.agent.realm_mut(), self.serial, &nodes, alone);
        if !alone {
            agent::release_document(self.agent.realm_mut(), &self.state);
            agent::make_weak(self.agent.realm_mut(), self.index, &self.state);
        }
        for pending in &mut self.state.borrow_mut().pending_fetches {
            if let Some(token) = &pending.cancellation { token.set(true); }
            pending.detach_for_unload();
        }
        drop(self.state.borrow_mut().indexed_db.take());
        service_worker::drop_context(&self.state.borrow().service_worker);
    }
}
