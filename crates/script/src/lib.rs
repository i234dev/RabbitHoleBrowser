//! Web platform bindings for RabbitHole's JavaScript engine: `window`,
//! `document`, the DOM, events, timers, `fetch`/XHR, storage and CSSOM.
//!
//! The embedder implements [`HostEnv`] and drives a [`ScriptHost`]:
//! run scripts, dispatch events, run timers and jobs.

mod agent;
pub use node::{is_js_mime, script_block_type, ScriptBlockType};
pub use modules::module_script_text;
pub use agent::Agent;
mod aria;
mod compression;
mod cssom;
/// The computed value of `prop` in `style`, as `getComputedStyle` would
/// serialize it without a layout box.
pub fn computed_style_value(style: &rabbithole_style::ComputedStyle, prop: &str) -> String {
    cssom::computed_value_of_style(style, prop)
}
mod docparser;
mod document;
mod element;
pub use element::{clear_orientation_lock, orientation_lock, set_orientation_supported};
mod env;
mod events;
pub mod focus;
mod fetch;
mod frames;
mod host;
mod indexed_db;
pub use indexed_db::IndexedDbRegistry;
mod storage_broker;
pub use storage_broker::StorageBroker;
mod misc;
mod modules;
mod live;
pub use live::SharedRange;
pub use host::{AuxiliaryDocument, FrameDocument};
pub use frames::FrameProxyDocument;
mod media;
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
pub use webcrypto::integrity_matches;
pub use csp::digest_base64;
mod webgl;
mod natives;
mod webanim;
pub use webanim::{CssAnimationInfo, WebAnimEffect, WebAnimKeyframe, WebAnimRegistry, WebAnimations};
mod sockets;
mod rtc;
mod observers;
mod serialization;
mod shadow;
mod templates;
mod window;
mod csp;
mod reporting;
mod windows;
pub use windows::{WindowContext, WindowHost, WindowInfo, WindowMessage, WindowOpenRequest};
mod workers;
mod console;
pub use console::{ConsoleEvaluation, ConsolePoll};
pub use rabbithole_js::realm::WallDeadlineGuard as ConsoleDeadline;
mod service_worker;
mod cache_storage;
pub use cache_storage::{CacheStorage, CacheStorageLimits, CacheStorageUsage};
pub use service_worker::{ServiceWorkerRegistry, ServiceWorkerScope, ServiceWorkerClient, ServiceWorkerNavigation, ServiceWorkerNavigationHandle};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_webapi;
#[cfg(test)]
mod tests_worker_nested_ports;
#[cfg(test)]
mod tests_url_lifetime;
#[cfg(test)]
mod tests_canvas_fonts;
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

pub use env::{FormSubmissionValue, HostEnv};
pub use host::{NodeRef, SessionChange, TargetKey};
pub use rabbithole_js::exclude_from_watchdog;

/// Diagnostics for long content-thread tasks (`rh-slow` lines in logcat,
/// see [`slowlog`]). Free when off: one relaxed atomic load.
macro_rules! timed {
    ($name:expr, $e:expr) => {{
        if slowlog::enabled() {
            let t = std::time::Instant::now();
            let r = $e;
            slowlog::note($name, t.elapsed());
            r
        } else {
            $e
        }
    }};
}

/// Slow-task log: when switched on by the embedder (`debug.rabbithole.slowlog`
/// on Android, `RH_SLOW_LOG` elsewhere), every script task, fetch delivery,
/// style or layout flush that takes at least [`slowlog::THRESHOLD`] leaves one
/// line, and so does every watchdog stop (with the innermost JavaScript
/// frames). The embedder takes the lines with [`slowlog::take`] after each
/// content-thread turn.
pub mod slowlog {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    use std::sync::Mutex;
    use std::time::Duration;
    /// Tasks at least this long are logged.
    pub const THRESHOLD: Duration = Duration::from_millis(250);
    static ON: AtomicBool = AtomicBool::new(false);
    /// Forced style+layout runs inside script (count, microseconds).
    static FORCED_N: AtomicU64 = AtomicU64::new(0);
    static FORCED_US: AtomicU64 = AtomicU64::new(0);
    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// Whether the log is on.
    #[inline]
    pub fn enabled() -> bool {
        ON.load(Relaxed)
    }
    /// Switch the log on or off.
    pub fn set_enabled(on: bool) {
        ON.store(on, Relaxed);
        rabbithole_js::watchdog_trace::set_enabled(on);
    }
    /// Record a line (bounded).
    pub fn push(line: String) {
        if let Ok(mut l) = LINES.lock() {
            if l.len() < 64 {
                l.push(line);
            }
        }
    }
    /// Record `what` took `spent` when that reaches the threshold.
    pub fn note(what: &str, spent: Duration) {
        if spent >= THRESHOLD {
            push(format!("{what} {:.0}ms", spent.as_secs_f64() * 1000.0));
        }
    }
    /// Take the recorded lines.
    pub fn take() -> Vec<String> {
        let mut v = rabbithole_js::watchdog_trace::take();
        v.extend(LINES.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default());
        v
    }
    /// A forced style+layout inside script took `spent`.
    pub fn forced_layout(spent: Duration) {
        if enabled() {
            FORCED_N.fetch_add(1, Relaxed);
            FORCED_US.fetch_add(spent.as_micros() as u64, Relaxed);
        }
    }
    /// (count, microseconds) of forced layouts so far.
    pub fn forced() -> (u64, u64) {
        (FORCED_N.load(Relaxed), FORCED_US.load(Relaxed))
    }
}
pub use rabbithole_js as js;

use env::{with_env, EnvGuard};
use rabbithole_js::V;
use host::{state, HostState, StateGuard};
use rabbithole_dom::{Document, NodeId};
use rabbithole_js::{Realm, Value};
use rabbithole_net::Url;
use std::cell::RefCell;
use crate::host::{HashMap, HashSet};
use std::rc::Rc;

/// A finished subresource fetch for Resource Timing, reported by the
/// embedder (times in ms on the engine clock that `now_ms` uses).
#[derive(Debug, Clone)]
pub struct ResourceTiming {
    /// The request URL before redirects.
    pub name: String,
    /// The final response URL.
    pub url: String,
    pub initiator_type: &'static str,
    pub start_ms: f64,
    pub response_ms: f64,
    pub status: u16,
    pub response_type: &'static str,
    pub redirected: bool,
    pub cross_origin_redirect: bool,
    pub content_type: String,
    pub content_encoding: String,
    pub content_length: Option<u64>,
    pub timing_allow_origin: Option<String>,
}

/// Web APIs implemented in JavaScript, evaluated in order at startup.
const JS_APIS: &[(&str, &str)] = &[
    ("rabbithole:prelude.js", include_str!("prelude.js")),
    ("rabbithole:dom.js", include_str!("js/dom.js")),
    ("rabbithole:events.js", include_str!("js/events.js")),
    ("rabbithole:streams.js", include_str!("js/streams.js")),
    ("rabbithole:net.js", include_str!("js/net.js")),
    ("rabbithole:perf.js", include_str!("js/perf.js")),
    ("rabbithole:messaging.js", include_str!("js/messaging.js")),
    ("rabbithole:cssom.js", include_str!("js/cssom.js")),
    ("rabbithole:html.js", include_str!("js/html.js")),
    ("rabbithole:observers.js", include_str!("js/observers.js")),
    ("rabbithole:platform.js", include_str!("js/platform.js")),
    ("rabbithole:editing.js", include_str!("js/editing.js")),
    ("rabbithole:crypto.js", include_str!("js/crypto.js")),
    ("rabbithole:lazy.js", include_str!("js/lazy.js")),
    ("rabbithole:navigation.js", include_str!("js/navigation.js")),
    ("rabbithole:animations.js", include_str!("js/animations.js")),
    ("rabbithole:fonts.js", include_str!("js/fonts.js")),
    ("rabbithole:extras.js", include_str!("js/extras.js")),
    ("rabbithole:svg.js", include_str!("js/svg.js")),
    ("rabbithole:media.js", include_str!("js/media.js")),
    ("rabbithole:observable.js", include_str!("js/observable.js")),
    ("rabbithole:webidl.js", include_str!("js/webidl.js")),
];

/// Default watchdog budget of one task (a timer callback, event listener,
/// animation frame callback, message or microtask checkpoint; see
/// [`task_budget`]).
pub const TASK_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

/// Watchdog budget of one task: [`TASK_BUDGET`], or `RH_TASK_BUDGET_MS`.
/// Time spent in forced style/layout and synchronous loads does not count
/// (see [`rabbithole_js::exclude_from_watchdog`]). A task past it is
/// stopped with an uncatchable "Script execution timed out" error; the
/// other tasks go on. Every realm (each frame has its own) applies it.
pub fn task_budget() -> std::time::Duration {
    static BUDGET: std::sync::OnceLock<std::time::Duration> = std::sync::OnceLock::new();
    *BUDGET.get_or_init(|| std::env::var("RH_TASK_BUDGET_MS").ok().and_then(|v| v.parse().ok()).map(std::time::Duration::from_millis).unwrap_or(TASK_BUDGET))
}

/// Budget of running a script of `bytes` bytes: a task budget plus 2 s per
/// MB of source (compiling a multi-MB bundle alone takes seconds), at most
/// 30 s.
pub fn script_budget(bytes: usize) -> std::time::Duration {
    (task_budget() + std::time::Duration::from_millis(2000 * bytes as u64 / (1024 * 1024))).min(std::time::Duration::from_secs(30).max(task_budget()))
}

/// How long one [`ScriptHost::run_timers`] call keeps running due timers
/// before yielding to the event loop; the timers still due run on the next
/// call (they stay due, so the embedder calls again right away).
pub const TICK_SLICE: std::time::Duration = std::time::Duration::from_millis(100);

/// Extra data carried by a dispatched event.
#[derive(Debug, Clone, PartialEq)]
pub enum EventDetail {
    Mouse { x: f32, y: f32, button: u8, ctrl: bool, shift: bool, alt: bool, meta: bool },
    /// Mouse input with an explicit consecutive-click count.
    MouseClick { x: f32, y: f32, button: u8, ctrl: bool, shift: bool, alt: bool, meta: bool, count: u8 },
    /// `wheel` (WheelEvent): pointer position and scroll deltas in CSS px
    /// (`deltaMode` 0).
    Wheel { x: f32, y: f32, dx: f32, dy: f32, ctrl: bool, shift: bool, alt: bool, meta: bool },
    Key { key: String, code: String, ctrl: bool, shift: bool, alt: bool, meta: bool, repeat: bool },
    Input { data: Option<String>, input_type: String, is_composing: bool, target_range: Option<(rabbithole_dom::BoundaryPoint, rabbithole_dom::BoundaryPoint)> },
    Focus { related: Option<NodeId> },
    /// `transition*` (TransitionEvent: `name` = propertyName) or
    /// `animation*` (AnimationEvent: `name` = animationName) events.
    Animation { name: String, elapsed: f32, pseudo: String, transition: bool },
    None,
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
    pub fn retire_document(&mut self, mut doc: Document) {
        if !self.shares_agent() {
            return;
        }
        let Some(table) = agent::table_mut(self.agent.realm_mut()) else { return };
        let identity = doc.live_point_identity();
        let document = AuxiliaryDocument::from(doc);
        if let Some(e) = table.entries.get_mut(self.index as usize).and_then(Option::as_mut) {
            e.attached = false;
            e.retired = Some(document.clone());
        }
        for entry in table.entries.iter().flatten() {
            entry.template_frames.borrow_mut().retire(&identity, &document);
        }
    }

    /// Is this host's realm sharing its agent with other realms?
    pub fn shares_agent(&self) -> bool {
        agent::multi_realm(self.agent.realm_mut())
    }

    /// Process-wide id of this host's realm.
    pub fn realm_serial(&self) -> u64 {
        self.serial
    }

    /// `worker`: (name, shared, id) for a worker realm.
    pub(crate) fn new_inner(env: &mut dyn HostEnv, worker: Option<(String, bool, u32)>, shared: Option<&Agent>) -> ScriptHost {
        let (service_context, service_registry) = service_worker::new_context(env, worker.as_ref().map(|w| w.1));
        let service_scope = service_worker::is_worker(&service_context);
        let (agent, index) = match shared {
            Some(agent) if worker.is_none() => {
                // The first realm of an agent made ahead of its document
                // (see `Agent::new_for_page`) is this document's.
                let unclaimed = agent::table(agent.realm_mut()).is_some_and(|t| t.entries.first().is_none_or(Option::is_none));
                let index = if unclaimed { 0 } else { agent.realm_mut().create_realm() };
                (agent.clone(), index)
            }
            _ => (Agent::new_for_page(), 0),
        };
        let serial = agent::next_serial();
        crate::csp::forget_nonces(agent.realm_ptr(), index);
        let frame = env.frame_id();
        let realm = agent.realm_mut();
        // Set up the new realm as the running one (the agent may be running
        // another realm's native right now: restored at the end).
        let outer_realm = realm.current_realm;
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
        let state = Rc::new(RefCell::new(HostState {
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
            fetch_slots: fetch::FETCH_SLOTS.iter().map(|name| realm.new_private_symbol(rabbithole_js::JsStr::new(name))).collect(),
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
            listeners: HashMap::default(),
            listener_counts: HashMap::default(),
            timers: Vec::new(),
            rafs: Vec::new(),
            next_timer_id: 1,
            last_frame: now,
            last_tick: 0.0,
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
            unprepared_scripts: HashSet::default(),
            inline_handlers: HashMap::default(),
            observers: Vec::new(),
            selection_changes: Vec::new(),
            select_events: std::collections::VecDeque::new(),
            frames_pending_setup: Vec::new(),
            file_input_values: HashMap::default(),
            implicitly_focusable: HashSet::default(),
            mutation_records: HashMap::default(),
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
            resource_timing_wanted: true,
            console_marks: HashMap::default(),
            console_counts: HashMap::default(),
            pending_script_events: Vec::new(),
            pending_script_fetches: Vec::new(),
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
            canvases: Default::default(),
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
            // Prototypes and internal objects the bindings look up by name
            // must survive GC even while nothing in JS references them
            // (e.g. the NamedNodeMap prototype when no `attributes` object
            // is alive).
            let internals: Vec<rabbithole_js::ObjectId> = host.state.borrow().protos.values().copied().collect();
            for id in internals {
                realm.extra_roots.push(Value::Object(id));
            }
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
            let _ = realm.eval("delete globalThis.__rhNative; delete globalThis.__rhClone; delete globalThis.__rhSW", "rabbithole:cleanup");
        }
        {
            let realm = host.agent.realm_mut();
            let own: Vec<rabbithole_js::ObjectId> = realm.extra_roots.get(roots_before..).unwrap_or(&[]).iter().filter_map(|v| v.as_object()).collect();
            host.state.borrow_mut().own_roots = own;
            realm.switch_realm(outer_realm);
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
        if outer_realm != self.index {
            realm.switch_realm(self.index);
        }
        let mark = realm.stack_mark();
        let r = match rabbithole_js::panics::catch(|| {
            host::release_retired_frame_roots(realm);
            if details_toggles_pending {
                element::queue_pending_details_toggles(realm, 0);
            }
            f(realm)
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
        let realm = self.agent.realm_mut();
        if realm.current_realm != outer_realm {
            realm.switch_realm(outer_realm);
        }
        r
    }

    /// This host's realm, made the running one of its agent.
    fn own_realm(&self) -> &mut Realm {
        let realm = self.agent.realm_mut();
        if realm.current_realm != self.index {
            realm.switch_realm(self.index);
        }
        realm
    }

    /// Evaluate a classic script or module. Errors are logged and returned.
    ///
    /// Modules are compiled with `url` as their URL, linked (dependencies
    /// fetched synchronously through [`HostEnv::fetch`], bare specifiers
    /// resolved through the document's import maps) and evaluated; pending
    /// jobs are drained afterwards.
    pub fn run_script(&mut self, env: &mut dyn HostEnv, source: &str, url: &str, is_module: bool) -> Result<(), String> {
        self.own_realm().begin_task_with(script_budget(source.len()));
        if is_module {
            return self.enter(env, |realm| modules::run_module_script(realm, source, url));
        }
        self.enter(env, |realm| {
            let r = realm.exec(source, url);
            shadow::flush(realm);
            match r {
                Ok(_) => Ok(()),
                Err(e) => {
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
    pub fn blob_url_response(&self, url: &str) -> Option<rabbithole_net::Response> {
        let _s = StateGuard::enter(self.state.clone());
        fetch::blob_url_response(url)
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

    pub fn close_request(&mut self, env: &mut dyn HostEnv, dialog: Option<NodeId>, after: u64) -> bool {
        self.enter(env, |realm| {
            if let Some(dialog) = dialog {
                let _ = element::request_dialog_close(realm, NodeRef::main(dialog), None, None);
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
                for (key, value) in [
                    ("name", Value::str(&r.name)), ("url", Value::str(&r.url)), ("initiatorType", Value::str(r.initiator_type)),
                    ("startTime", Value::Number(r.start_ms - origin)), ("responseStart", Value::Number(r.response_ms - origin)),
                    ("status", Value::Number(r.status as f64)), ("responseType", Value::str(r.response_type)), ("redirected", Value::Bool(r.redirected)), ("crossOriginRedirect", Value::Bool(r.cross_origin_redirect)),
                    ("contentType", Value::str(&r.content_type)), ("contentEncoding", Value::str(&r.content_encoding)),
                    ("contentLength", r.content_length.map_or(Value::Null, |n| Value::Number(n as f64))),
                    ("timingAllowOrigin", r.timing_allow_origin.as_deref().map_or(Value::Null, Value::str)),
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

    /// Something that observers depend on changed outside of scripts
    /// (e.g. an inner scroll container scrolled): run the "update the
    /// rendering" hook (IntersectionObserver / ResizeObserver) soon.
    pub fn invalidate_rendering(&mut self) {
        self.state.borrow_mut().render.dirty = true;
    }

    /// Dispatch an event on `window` (`load`, `resize`, `scroll`, ...).
    pub fn dispatch_window_event(&mut self, env: &mut dyn HostEnv, event_type: &str) -> DispatchResult {
        if matches!(event_type, "scroll" | "resize") {
            self.state.borrow_mut().render.dirty = true;
        }
        if event_type == "scroll" {
            // Viewport scrolling fires `scroll` at the Document, bubbling
            // to the window (CSSOM View §13.1): `document.addEventListener
            // ('scroll', ...)` must see it too.
            return self.enter(env, |realm| events::dispatch(realm, TargetKey::Node(NodeRef::main(Document::ROOT)), event_type, EventInit::simple(true, false), true));
        }
        self.enter(env, |realm| events::dispatch(realm, TargetKey::Window, event_type, EventInit::simple(false, false), true))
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
        self.enter(env, |realm| {
            if let Err(e) = frames::deliver(realm, data, origin, source) {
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
        self.enter(env, |realm| {
            state().borrow_mut().ready_state = "complete";
            events::dispatch(realm, TargetKey::Node(NodeRef::main(Document::ROOT)), "readystatechange", EventInit::simple(false, false), true);
            events::dispatch(realm, TargetKey::Window, "load", EventInit::simple(false, false), true);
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
            for r in realm.take_unhandled_rejections() {
                let msg = realm.error_to_string(&r);
                host::log("error", &format!("Uncaught (in promise) {msg}"));
            }
            frames::checkpoint();
        });
    }

    /// Run timers and animation frames that are due at `now_ms`. Returns
    /// whether anything ran.
    ///
    /// Every callback is a task with its own watchdog budget
    /// ([`TASK_BUDGET`]), followed by a microtask checkpoint with its own
    /// budget: a callback that runs out of time is stopped alone. After
    /// [`TICK_SLICE`] of timer work the call yields; timers still due stay
    /// due and run on the next call.
    pub fn run_timers(&mut self, env: &mut dyn HostEnv, now_ms: f64) -> bool {
        let own = self.enter(env, |realm| {
            let slice_end = std::time::Instant::now() + TICK_SLICE;
            let slice_end = realm.wall_deadline().map(|deadline| deadline.min(slice_end)).unwrap_or(slice_end);
            state().borrow_mut().last_tick = now_ms;
            realm.begin_task();
            let mut ran = timed!("run_ready_script_fetches", node::run_ready_script_fetches(realm));
            ran |= timed!("run_ready_fetches", fetch::run_ready_fetches(realm));
            ran |= indexed_db::deliver_notices(realm);
            // Timers due, in order of due time then id.
            loop {
                if ran && std::time::Instant::now() >= slice_end {
                    // Yield to the event loop (input, rendering); the timers
                    // still due run on the next call.
                    break;
                }
                let next = {
                    let st = state();
                    let mut st = st.borrow_mut();
                    let mut best: Option<usize> = None;
                    for (i, t) in st.timers.iter().enumerate() {
                        if t.due > now_ms {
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
                        let item = (t.callback.clone(), t.args.clone(), t.interval);
                        match t.interval {
                            Some(iv) => {
                                t.due = now_ms + iv;
                            }
                            None => {
                                st.timers.remove(i);
                            }
                        }
                        item
                    })
                };
                let Some((cb, args, interval)) = next else { break };
                ran = true;
                realm.begin_task();
                host::call_logged(realm, &cb, Value::Undefined, &args, "timer");
                realm.begin_task();
                timed!("shadow_flush(timer)", shadow::flush(realm));
                if interval.is_none() {
                    host::unroot_value(realm, &cb);
                    for a in &args {
                        host::unroot_value(realm, a);
                    }
                }
                timed!("run_jobs(timer)", realm.run_jobs());
                frames::checkpoint();
            }
            // Animation frames (~60 Hz).
            let frame_due = {
                let st = state();
                let st = st.borrow();
                (!st.rafs.is_empty() || st.webanim.active) && now_ms - st.last_frame >= 16.0
            };
            if frame_due {
                let rafs = {
                    let st = state();
                    let mut st = st.borrow_mut();
                    st.last_frame = now_ms;
                    std::mem::take(&mut st.rafs)
                };
                let origin = state().borrow().time_origin;
                // Update animations and send their events, then the
                // animation frame callbacks (HTML "update the rendering").
                if timed!("webanim_frame", webanim::frame(realm, now_ms - origin)) {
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
                    timed!("shadow_flush(raf)", shadow::flush(realm));
                }
                realm.begin_task();
                timed!("run_jobs(raf)", realm.run_jobs());
                frames::checkpoint();
            }
            // Network connections (WebSocket / EventSource).
            realm.begin_task();
            if sockets::has_connections() && timed!("sockets_poll", sockets::poll(realm)) {
                ran = true;
                realm.begin_task();
                shadow::flush(realm);
                realm.run_jobs();
            }
            // Update the rendering: Resize / Intersection observers.
            let origin = state().borrow().time_origin;
            realm.begin_task();
            env::with_env(|e| e.record_remembered_sizes());
            if timed!("update_rendering_hook", natives::update_rendering(realm, now_ms - origin, false)) {
                ran = true;
                realm.begin_task();
                timed!("shadow_flush(ur)", shadow::flush(realm));
                timed!("run_jobs(ur)", realm.run_jobs());
            }
            ran
        });
        let workers = !self.workers.is_empty() || !self.pending_workers.is_empty() || self.has_worker_work();
        let ran_workers = workers && timed!("pump_workers", self.pump_workers(env, now_ms));
        let ran_service_workers = timed!("pump_service_workers", self.pump_service_workers(env, now_ms));
        own | ran_workers | ran_service_workers
    }

    /// Earliest time (ms, same clock as `now_ms`) at which a timer or
    /// animation frame is due, if any.
    pub fn next_due(&self) -> Option<f64> {
        let st = self.state.borrow();
        let mut due = st.timers.iter().map(|t| t.due).fold(None, |acc: Option<f64>, d| Some(acc.map(|a| a.min(d)).unwrap_or(d)));
        if !st.rafs.is_empty() || st.webanim.active {
            let frame = st.last_frame + 16.0;
            due = Some(due.map(|d| d.min(frame)).unwrap_or(frame));
        }
        if st.media_active() {
            // Media pipelines are polled by js/media.js timers; keep the
            // loop responsive.
            let soon = st.last_tick + 50.0;
            due = Some(due.map(|d| d.min(soon)).unwrap_or(soon));
        }
        if !st.sockets_idle() {
            // Poll open connections every ~16 ms.
            let soon = st.last_tick + 16.0;
            due = Some(due.map(|d| d.min(soon)).unwrap_or(soon));
        }
        if let Some(r) = natives::render_due(&st) {
            let r = r + st.time_origin;
            due = Some(due.map(|d| d.min(r)).unwrap_or(r));
        }
        if !st.workers.ops.is_empty() {
            due = Some(st.last_tick);
        }
        if st.indexed_db.as_ref().is_some_and(indexed_db::Binding::has_work) {
            due = Some(due.map(|time| time.min(st.last_tick)).unwrap_or(st.last_tick));
        }
        if !st.pending_script_fetches.is_empty() || !st.pending_fetches.is_empty() || !st.pending_fetch_reads.is_empty() {
            // Poll background script downloads every ~10 ms.
            let soon = st.last_tick + 10.0;
            due = Some(due.map(|d| d.min(soon)).unwrap_or(soon));
        }
        drop(st);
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

    /// Are there listeners for `event_type` on `node` (not counting ancestors)?
    pub fn has_listeners(&self, node: NodeId, event_type: &str) -> bool {
        let st = self.state.borrow();
        st.listener_counts.get(&(TargetKey::Node(NodeRef::main(node)), event_type.to_string())).map(|c| *c > 0).unwrap_or(false)
    }

    /// Does any node listen for `event_type` (anywhere), or the window?
    pub fn any_listener_for(&self, event_type: &str) -> bool {
        let st = self.state.borrow();
        st.listener_counts.iter().any(|((_, t), c)| t == event_type && *c > 0)
    }

    /// Does a listener that may cancel `event_type` (not passive) exist
    /// anywhere? (Wheel input must wait for those before scrolling.)
    pub fn any_blocking_listener_for(&self, event_type: &str) -> bool {
        let st = self.state.borrow();
        st.listeners.values().flatten().any(|l| l.ty == event_type && !l.passive && !l.removed.get())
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
            Some(url) => crate::csp::blocks_script_element(realm, n, url, true, false),
            None => crate::csp::blocks_inline_script(realm, n, source, true),
        })
    }

    /// Report the Content Security Policy violations of a request for
    /// `url` made by element `node` (`effective`: its effective directive,
    /// e.g. `img-src`) at the element; returns whether a policy blocks it.
    pub fn csp_report_url(&mut self, env: &mut dyn HostEnv, effective: &str, node: NodeId, url: &Url) -> bool {
        let n = NodeRef { doc: 0, node };
        self.enter(env, |realm| crate::csp::blocks(realm, effective, url, false, Some(n)))
    }

    /// Report the Content Security Policy violations of a stylesheet:
    /// `<link>` element `node` for `url`, or inline content `source` (a
    /// `<style>` element's text for `style-src-elem`, a `style` attribute
    /// for `style-src-attr`); returns whether a policy blocks it.
    pub fn csp_report_style(&mut self, env: &mut dyn HostEnv, node: NodeId, effective: &str, url: Option<&Url>, source: &str) -> bool {
        let n = NodeRef { doc: 0, node };
        self.enter(env, |realm| match url {
            Some(url) => crate::csp::blocks_style_link(realm, n, url),
            None => crate::csp::blocks_inline_style(realm, n, effective, source),
        })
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
            .filter(|url| url.origin() == document_url.origin())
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
    }

    /// Garbage collector work in idle time (no script running) until
    /// `deadline`; returns whether collector work remains (see
    /// `Realm::gc_idle`).
    pub fn gc_idle(&mut self, deadline: std::time::Instant) -> bool {
        self.agent.realm_mut().gc_idle(deadline)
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
        if self.shares_agent() {
            agent::release_document(&self.state);
            agent::make_weak(self.agent.realm_mut(), self.index, &self.state);
        }
        for pending in &self.state.borrow().pending_fetches { if let Some(token) = &pending.cancellation { token.set(true); } }
        drop(self.state.borrow_mut().indexed_db.take());
        service_worker::drop_context(&self.state.borrow().service_worker);
    }
}
