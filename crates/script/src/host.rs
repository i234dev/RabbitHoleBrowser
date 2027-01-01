//! Shared state of the bindings: node wrappers, prototypes, listeners,
//! timers, observers, and the helpers natives use to reach the DOM.

use crate::env::with_env;
use rabbithole_js::V;
use rabbithole_dom::{Document, NodeId, NodeLocation, TemplateDocument};
use rabbithole_js::{JsResult, JsStr, ObjectId, PropertyKey, Realm, Value, HIDDEN};
use std::cell::RefCell;
/// Maps of the host state hash with the engine's Fx hasher: node / id keys
/// are looked up on every DOM call (SipHash was a tenth of DOM-heavy runs).
pub(crate) type HashMap<K, V> = std::collections::HashMap<K, V, rabbithole_js::value::FxBuild>;
pub(crate) type HashSet<K> = std::collections::HashSet<K, rabbithole_js::value::FxBuild>;
use std::rc::Rc;

/// Identifies a node in the main document (`doc == 0`) or in an auxiliary
/// document created by `DOMParser` / `createHTMLDocument` (`doc >= 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeRef {
    pub doc: u32,
    pub node: NodeId,
}

impl NodeRef {
    pub fn main(node: NodeId) -> NodeRef {
        NodeRef { doc: 0, node }
    }
}

/// One [`Look`](rabbithole_net::wake::Look) for each thing a document waits for.
#[derive(Default)]
pub struct NetworkLooks {
    pub scripts: rabbithole_net::wake::Look,
    pub modules: rabbithole_net::wake::Look,
    pub fetches: rabbithole_net::wake::Look,
    pub reads: rabbithole_net::wake::Look,
    pub sockets: rabbithole_net::wake::Look,
    pub workers: rabbithole_net::wake::Look,
    pub waiters: rabbithole_net::wake::Look,
}

/// Event target identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetKey {
    Window,
    Node(NodeRef),
    Object(ObjectId),
}

/// One registered event listener.
#[derive(Clone)]
#[allow(dead_code)]
pub struct Listener {
    pub ty: String,
    pub callback: Value,
    pub capture: bool,
    pub once: bool,
    pub passive: bool,
    /// It was on the document when the user freed the page from what stops
    /// its scroll: see [`HostState::yielding`].
    pub demoted: bool,
    pub signal: Option<ObjectId>,
    pub removed: Rc<std::cell::Cell<bool>>,
    /// Placeholder for the `onX` IDL handler, inserted where it was first
    /// assigned so ordering follows the spec.
    pub is_handler: bool,
    /// Installed by the embedded Web APIs before page scripts run.
    pub builtin: bool,
}

/// A pending timer (`setTimeout` / `setInterval`).
pub struct Timer {
    pub id: u32,
    pub due: f64,
    pub callback: Value,
    pub args: Vec<Value>,
    pub interval: Option<f64>,
    /// Host continuations share the task queue and its wakeups. They do
    /// not participate in HTML timer nesting or expose a timer handle.
    pub host_task: bool,
    /// Nesting of timers set from timer callbacks (`setInterval` counts each
    /// run); intensive throttling applies to long chains.
    pub chain: u32,
}

pub struct RafCallback {
    pub id: u32,
    pub callback: Value,
}

/// A queued MutationObserver record.
pub struct MutationRecord {
    pub ty: &'static str,
    pub target: NodeRef,
    pub added: Vec<NodeRef>,
    pub removed: Vec<NodeRef>,
    pub attribute_name: Option<String>,
    pub old_value: Option<String>,
    /// childList records: the siblings around the added / removed nodes.
    pub previous_sibling: Option<NodeRef>,
    pub next_sibling: Option<NodeRef>,
}

pub struct ObserverReg {
    pub observer: ObjectId,
    pub target: NodeRef,
    pub target_object: ObjectId,
    /// Removed subtrees still covered by this registration until notification.
    pub transient_targets: HashSet<NodeRef>,
    /// The page's own paint tracker: it reads only what is in the page when
    /// it is notified, so it gets no record of nodes that are gone by then.
    pub present_only: bool,
    pub child_list: bool,
    pub attributes: bool,
    pub character_data: bool,
    pub subtree: bool,
    pub attribute_old_value: bool,
    /// `attributeFilter`: only these attribute names (None = all).
    pub attribute_filter: Option<Vec<String>>,
}

/// A value and how many times it was open to changes: the same revision
/// means the same value.
#[derive(Default)]
pub struct Revised<T> {
    value: T,
    revision: u64,
}

impl<T> std::ops::Deref for Revised<T> {
    type Target = T;
    fn deref(&self) -> &T { &self.value }
}

impl<T> std::ops::DerefMut for Revised<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.revision += 1;
        &mut self.value
    }
}

/// The event types the page listens for anywhere. The embedder asks after
/// every step of the page, and pages have thousands of listeners.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Listened {
    /// Types with a listener or handler, and how many.
    pub types: HashMap<String, usize>,
    /// Types with a listener that may cancel the event (not passive), and how many.
    pub blocking: HashMap<String, usize>,
    /// See `ScriptHost::touch_listeners`.
    pub touch: (bool, bool),
    /// See `ScriptHost::touch_targets`.
    pub touch_nodes: std::collections::HashSet<NodeId>,
    pub touch_anywhere: bool,
    /// Nodes of this document with a listener, passive or not, that hears a
    /// finger go down.
    pub touch_start_nodes: std::collections::HashSet<NodeId>,
}

/// Debug builds, and runs with `RH_VERIFY_LISTENERS=1`, read the listener
/// tables also when the kept answer is given, and compare.
fn verify_listeners() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| cfg!(debug_assertions) || std::env::var("RH_VERIFY_LISTENERS").is_ok_and(|v| v == "1"))
}

/// Whether listeners of this type are part of [`Listened::touch`].
fn touch_type(ty: &str) -> bool {
    ty.starts_with("touch") || ty.starts_with("pointer") || ty.ends_with("pointercapture")
}

impl HostState {
    /// Are handlers of this type on this target unable to stop the scroll?
    pub(crate) fn yields(&self, key: TargetKey, ty: &str) -> bool {
        !self.yielding.is_empty() && matches!(ty, "touchstart" | "touchmove" | "wheel" | "mousewheel") && match key {
            TargetKey::Window => true,
            TargetKey::Node(n) => n.doc == 0 && self.yielding.contains(&n.node),
            TargetKey::Object(_) => false,
        }
    }

    /// May this listener of `key` cancel its event?
    fn cancels(&self, key: TargetKey, l: &Listener) -> bool {
        !l.passive && !l.demoted && !(l.is_handler && self.yields(key, &l.ty))
    }

    /// Can something `key` has for `ty` cancel the event?
    pub(crate) fn any_cancels(&self, key: TargetKey, ty: &str) -> bool {
        let (mut registered, mut cancels) = (0, false);
        for l in self.listeners.get(&key).into_iter().flatten().filter(|l| l.ty == ty && !l.removed.get()) {
            registered += 1;
            cancels |= self.cancels(key, l);
        }
        // (The rest are handlers in attributes.)
        let counted = self.listener_counts.get(&(key, ty.to_string())).copied().unwrap_or(0);
        cancels || counted > registered && !matches!(key, TargetKey::Window) && !self.yields(key, ty)
    }

    /// Add `listener` to the ones of `key`. What [`HostState::listened`] keeps follows, so that a
    /// page that adds listeners all the time does not have all of them read at every step.
    pub(crate) fn push_listener(&mut self, key: TargetKey, listener: Listener) {
        let before = self.listener_revision();
        let (ty, blocking) = (listener.ty.clone(), self.cancels(key, &listener));
        self.listeners.entry(key).or_default().push(listener);
        *self.listener_counts.entry((key, ty.clone())).or_insert(0) += 1;
        let at = self.listener_revision();
        self.keep_listened(before, at, |l| {
            // (Which nodes these are on counts, too: read again.)
            if matches!(&*ty, "touchstart" | "touchmove" | "pointerdown") { return false; }
            l.touch.1 |= touch_type(&ty);
            let more = |map: &mut HashMap<String, usize>| match map.get_mut(&ty) {
                Some(n) => *n += 1,
                None => { map.insert(ty.clone(), 1); }
            };
            if blocking { more(&mut l.blocking); }
            more(&mut l.types);
            true
        });
    }

    /// Take the listener at `pos` of the ones of `key` out.
    pub(crate) fn take_listener(&mut self, key: TargetKey, pos: usize) -> Listener {
        let before = self.listener_revision();
        let listener = self.listeners.get_mut(&key).expect("listeners of the target").remove(pos);
        let counted = !listener.removed.replace(true);
        let mut dropped = 0;
        if let std::collections::hash_map::Entry::Occupied(mut count) = self.listener_counts.entry((key, listener.ty.clone())) {
            dropped = (*count.get()).min(1);
            if *count.get() <= 1 { count.remove(); } else { *count.get_mut() -= 1; }
        }
        let at = self.listener_revision();
        let (ty, blocking) = (&listener.ty, self.cancels(key, &listener));
        self.keep_listened(before, at, |l| {
            // (What is left of the touch listeners is read again.)
            if !counted || dropped == 0 || touch_type(ty) { return false; }
            let mut less = |map: &mut HashMap<String, usize>| {
                let Some(n) = map.get_mut(ty) else { return false };
                *n -= 1;
                if *n == 0 { map.remove(ty); }
                true
            };
            less(&mut l.types) && (!blocking || less(&mut l.blocking))
        });
        listener
    }

    /// Bring the kept answer from `before` to `at` with `change`; dropped when that cannot tell.
    fn keep_listened(&mut self, before: (u64, u64), at: (u64, u64), change: impl FnOnce(&mut Listened) -> bool) {
        let kept = self.listened.get_mut();
        if let Some((seen, l)) = kept.as_mut().filter(|k| k.0 == before) {
            if change(Rc::make_mut(l)) { *seen = at; } else { *kept = None; }
        }
    }

    /// [`Listened`] of the listeners there are now.
    /// Changes whenever the listener tables were touched.
    pub(crate) fn listener_revision(&self) -> (u64, u64) {
        (self.listeners.revision, self.listener_counts.revision)
    }

    pub(crate) fn listened(&self) -> Rc<Listened> {
        let at = self.listener_revision();
        let mut kept = self.listened.borrow_mut();
        if let Some((seen, l)) = kept.as_ref() {
            if *seen == at {
                if verify_listeners() { assert_eq!(**l, self.read_listened(), "the listeners changed without a new revision"); }
                return l.clone();
            }
        }
        let l = Rc::new(self.read_listened());
        self.listened_reads.set(self.listened_reads.get() + 1);
        *kept = Some((at, l.clone()));
        l
    }

    fn read_listened(&self) -> Listened {
        let mut out = Listened::default();
        for (key, l) in self.listeners.iter().flat_map(|(key, list)| list.iter().map(move |l| (*key, l))) {
            if l.removed.get() || !self.cancels(key, l) { continue; }
            match out.blocking.get_mut(&l.ty) {
                Some(n) => *n += 1,
                None => { out.blocking.insert(l.ty.clone(), 1); }
            }
        }
        let (mut blocking, mut any) = (false, false);
        for ((key, ty), count) in self.listener_counts.iter() {
            if *count == 0 { continue; }
            match out.types.get_mut(ty) {
                Some(n) => *n += count,
                None => { out.types.insert(ty.clone(), *count); }
            }
            if touch_type(ty) { any = true; }
            if ty == "touchstart" || ty == "pointerdown" {
                if let TargetKey::Node(n) = key {
                    if n.doc == 0 { out.touch_start_nodes.insert(n.node); }
                }
            }
            if ty != "touchstart" && ty != "touchmove" { continue; }
            let (mut registered, mut cancels) = (0, false);
            for l in self.listeners.get(key).into_iter().flatten().filter(|l| l.ty == *ty && !l.removed.get()) {
                registered += 1;
                cancels |= self.cancels(*key, l);
            }
            if cancels || *count > registered && !matches!(key, TargetKey::Window) && !self.yields(*key, ty) {
                blocking = true;
                match key {
                    TargetKey::Node(n) if n.doc == 0 => { out.touch_nodes.insert(n.node); }
                    TargetKey::Node(_) | TargetKey::Window => out.touch_anywhere = true,
                    TargetKey::Object(_) => {}
                }
            }
        }
        out.touch = (blocking, any);
        out
    }
}

#[allow(dead_code)]
pub struct HostState {
    /// The document has had a user activation.
    pub(crate) has_been_active: bool,
    /// The user did something in the document since a `cancel` event last kept
    /// open what the user asked to close (HTML history-action activation).
    pub(crate) may_keep_open: bool,
    /// How many `CloseWatcher`s are active.
    pub(crate) close_watchers: u32,
    /// When the document's own transient user activation ends, on the clock
    /// of [`crate::env::HostEnv::now_ms`].
    pub(crate) activation_until: f64,
    /// Which realms this one may exchange compiled modules with.
    pub(crate) agent_cluster: std::sync::Arc<crate::agent_cluster::AgentCluster>,
    pub(crate) indexed_db: Option<crate::indexed_db::Binding>,
    pub wrappers: HashMap<NodeRef, ObjectId>,
    pub(crate) frame_retirement_epoch: u64,
    pub(crate) frame_roots: HashMap<u32, FrameRoots>,
    pub(crate) frame_roots_key: rabbithole_js::SymbolId,
    pub(crate) aria_references: crate::aria::ExplicitReferences,
    /// The `childNodes` lists of documents that others change without telling (see [`crate::child_lists`]).
    pub child_lists: HashMap<NodeRef, crate::child_lists::Unwatched>,
    pub protos: HashMap<&'static str, ObjectId>,
    pub(crate) frame_proxies: Option<crate::frames::BridgeObjectCache>,
    pub(crate) frame_proxy_lifetime: rabbithole_js::SymbolId,
    pub(crate) shared_ranges: Option<crate::frames::BridgeObjectCache>,
    pub(crate) shared_range_lifetime: rabbithole_js::SymbolId,
    /// Parsed selector syntax. Matches are recomputed for the current tree and scope.
    pub parsed_selectors: HashMap<JsStr, Rc<Vec<rabbithole_css::Selector>>>,
    /// Private property keys for URL <-> query-list GC edges. The keys do
    /// not root any instances; the owning objects hold the traced values.
    pub url_links: (rabbithole_js::SymbolId, rabbithole_js::SymbolId),
    /// The same for the collections a document keeps (`node::DocumentList`
    /// order).
    pub document_lists: [rabbithole_js::SymbolId; 6],
    /// The private slot of a document's `getElementsByName` lists.
    pub name_lists: rabbithole_js::SymbolId,
    /// Request/Response internal slots (`fetch::FETCH_SLOTS` order).
    pub fetch_slots: Vec<rabbithole_js::SymbolId>,
    /// Private GC edges for files in form entries and the source of each iterator.
    pub form_data_files: rabbithole_js::SymbolId,
    /// Forms currently constructing their entry list in this realm.
    pub constructing_form_data: std::collections::HashSet<NodeRef>,
    pub dialog_transitions: std::collections::HashSet<NodeRef>,
    pub dialog_close_requests: std::collections::HashSet<NodeRef>,
    pub element_toggle_tasks: HashMap<ObjectId, (u32, &'static str)>,
    pub dialog_previous_focus: HashMap<NodeRef, NodeId>,
    pub pair_iterator_owner: rabbithole_js::SymbolId,
    /// Traced DataTransfer slot on each InputEvent.
    pub input_event_transfer: rabbithole_js::SymbolId,
    pub focus_event_view: rabbithole_js::SymbolId,
    /// Traced arguments exposed by ErrorEvent to global error handlers.
    pub error_event_arguments: rabbithole_js::SymbolId,
    pub listeners: Revised<HashMap<TargetKey, Vec<Listener>>>,
    /// The user freed the page from what stops its scroll: the document, its
    /// root and its body, whose handlers and [`Listener::demoted`] listeners
    /// (and those of the window) cannot cancel a touch or a wheel. Else empty.
    pub(crate) yielding: Vec<NodeId>,
    /// But for this touch, which began on something of the page's to drag.
    pub(crate) touch_owned: bool,
    /// Count of listeners per (node, type) for fast existence checks.
    pub listener_counts: Revised<HashMap<(TargetKey, String), usize>>,
    /// What the whole tables say, for the revisions it was read at.
    pub(crate) listened: RefCell<Option<((u64, u64), Rc<Listened>)>>,
    /// How often the tables were read through (tests).
    pub(crate) listened_reads: std::cell::Cell<u64>,
    pub timers: Vec<Timer>,
    pub rafs: Vec<RafCallback>,
    pub next_timer_id: u32,
    pub last_frame: f64,
    /// Number of animation-frame batches run so far: lets a canvas tell
    /// consecutive animation frames from several draws in one frame.
    pub frame_serial: u64,
    /// Rendering is suppressed (a view transition waits for its update
    /// callback): no animation frames run.
    pub render_suppressed: bool,
    /// A view transition waits for its next rendering opportunity, and the
    /// script hook that performs the pending operations after the animation
    /// frame callbacks.
    pub vt_pending: bool,
    pub vt_hook: Option<Value>,
    /// An offscreen embedded document: no animation frames, timers in
    /// one-second batches (see [`HostState::throttling`]).
    pub throttled: bool,
    /// Earliest time (ms) the next batch of timers may run while throttled.
    pub timer_gate: f64,
    /// The document's top-level tab is in the background (`document.hidden`).
    pub hidden: bool,
    /// When (ms) the document became hidden; intensive throttling starts
    /// [`crate::INTENSIVE_AFTER_MS`] later.
    pub hidden_since: f64,
    /// Earliest time (ms) the next long-chained timer may run under intensive throttling.
    pub intensive_gate: f64,
    /// Chain count the timers created by the running timer callback get.
    pub cur_chain: u32,
    /// Until this time (ms) an incoming message keeps the document unthrottled.
    pub grace_until: f64,
    /// Time (ms) of the last `run_timers` call.
    pub last_tick: f64,
    /// The same moment on the system's clock.
    pub last_tick_at: Option<std::time::Instant>,
    /// The page visibility `visibilitychange` was last fired for.
    pub last_hidden: bool,
    /// `pagehide` ran: the document is unloading and no longer visible.
    pub unload_hidden: bool,
    pub dirty: bool,
    pub ready_state: &'static str,
    pub loading: bool,
    /// Arena length before the first script ran on the pre-parsed page.
    pub parser_snapshot_nodes: usize,
    /// Original parser position exposed while a pre-parsed token reacts.
    pub parser_snapshot_cursor: Option<NodeId>,
    pub current_script: Option<NodeRef>,
    pub running_module_script: bool,
    pub running_async_script: bool,
    pub focused: Option<NodeId>,
    pub extra_docs: Vec<AuxiliaryDocument>,
    pub window: ObjectId,
    pub document_obj: ObjectId,
    /// JS array object holding GC roots for listener callbacks / timers.
    pub root_array: ObjectId,
    /// Scripts already executed (so dynamic insertion doesn't rerun them).
    pub ran_scripts: HashSet<NodeId>,
    /// Script elements of the document made by scripts (not the parser),
    /// with their "force async" flag.
    pub force_async_scripts: HashMap<NodeId, bool>,
    /// Connected script elements prepared without a source or text: they
    /// are prepared again when they get children (HTML script "children
    /// changed steps").
    pub unprepared_scripts: HashSet<NodeId>,
    pub inline_handlers: HashMap<(NodeRef, String), Value>,
    pub observers: Vec<ObserverReg>,
    /// Text controls whose selection changed: `selectionchange` is queued
    /// for them (once per control until it fires).
    pub selection_changes: Vec<NodeRef>,
    /// Text controls with a queued `select` event (one task each, in order).
    pub select_events: std::collections::VecDeque<NodeRef>,
    /// Frames of this document inserted with scripts whose post-connection
    /// setup has not run yet: no content window / document until then.
    pub frames_pending_setup: Vec<NodeId>,
    /// `value` of file inputs with selected files (C:\fakepath\name).
    pub file_input_values: HashMap<NodeRef, String>,
    /// [[CryptographicNonce]] slots of elements whose nonce was set since
    /// parsing (absent: the parsed nonce attribute's value).
    pub element_nonces: HashMap<NodeRef, String>,
    /// Elements focusable through a platform-provided behavior.
    pub implicitly_focusable: HashSet<NodeRef>,
    pub mutation_records: HashMap<ObjectId, Vec<MutationRecord>>,
    /// Documents that nodes of the queued records and of the transient
    /// targets belong to (or did): an adoption out of any other document
    /// has no node to look for in them.
    pub recorded_docs: HashSet<u32>,
    pub pending_observers: Vec<rabbithole_js::Root>,
    /// Select wrappers with a queued selectedcontent update.
    pub pending_selectedcontent_updates: HashSet<ObjectId>,
    /// Lazily created native callback shared by mutation notification jobs.
    /// `root_array` keeps it: a `Root` of this state would keep the realm
    /// of a removed frame, whose collection is what drops this state.
    pub mutation_job: Option<ObjectId>,
    pub mutation_job_queued: bool,
    pub observer_links: Option<rabbithole_js::SymbolId>,
    /// Custom elements whose constructor already ran.
    pub ce_upgraded: HashSet<NodeRef>,
    /// Elements whose upgrade constructor threw ("failed" custom element
    /// state): never upgraded again and given no callbacks.
    pub ce_failed: HashSet<NodeRef>,
    /// `pushState` overrides of the location.
    pub location_override: Option<String>,
    pub history_len: u32,
    pub history_state: Value,
    /// This document's session history entries (URL, state) once a script
    /// changed the URL in place, and the current one.
    pub history_entries: Vec<(String, Value)>,
    pub history_index: usize,
    /// Same-document URL changes and traversal requests for the embedder.
    pub session_changes: Vec<SessionChange>,
    pub event_stack: Vec<ObjectId>,
    pub time_origin: f64,
    /// perf.js function receiving subresource Resource Timing records.
    pub resource_timing_hook: Option<Value>,
    /// perf.js function receiving (startTime, duration) of tasks of 50 ms or more.
    pub long_task_hook: Option<Value>,
    /// perf.js would keep new resource entries (buffer not full, or a
    /// bufferfull listener or resource observer exists).
    pub resource_timing_wanted: bool,
    /// net.js function that sends the document's pending fetchLater() requests.
    pub deferred_flush_hook: Option<Value>,
    pub console_marks: HashMap<String, f64>,
    pub console_counts: HashMap<String, u32>,
    pub pending_script_events: Vec<(NodeRef, &'static str)>,
    /// What was last seen of the results of the network, by what waits for them.
    pub looks: NetworkLooks,
    /// Functions that wait for a stylesheet or font: called when a result arrives.
    pub network_waiters: Vec<Value>,
    /// Dynamically inserted external scripts being downloaded in the background.
    pub pending_script_fetches: Vec<crate::node::PendingScriptFetch>,
    /// The last call that ran them stopped after its time slice: there may be more to run at once.
    pub script_fetches_left: bool,
    /// `fetch()` / async XHR requests running in the background.
    pub pending_fetches: Vec<crate::fetch::PendingFetch>,
    pub keepalive_bytes: Option<Rc<std::cell::Cell<usize>>>,
    pub pending_fetch_reads: Vec<crate::fetch::PendingFetchRead>,
    pub deferred_natives: Vec<ObjectId>,
    /// Module cache and import map.
    pub modules: crate::modules::ModuleState,
    /// Shadow roots, slots and custom element registry / reactions.
    pub shadow: crate::shadow::ShadowState,
    /// "Update the rendering" hook state (observers).
    pub render: crate::natives::RenderState,
    /// Web Animations (document timeline, effects shared with the embedder).
    pub webanim: crate::webanim::WebAnimState,
    /// JS factories used by natives (see `__rhNative.setFactory`).
    pub factories: HashMap<String, Value>,
    /// Reporting API: JSON (`{type,url,body}`) of the last 100 reports
    /// generated in this global, for `buffered` observers.
    pub report_buffer: std::collections::VecDeque<String>,
    /// A ReportingObserver is observing: new reports go to the JS module.
    pub reporting_observed: bool,
    /// `URL.createObjectURL` store: blob URL → (bytes, MIME type, the
    /// creator's [`crate::HostEnv::origin_identity`]).
    pub blob_urls: HashMap<String, (Vec<u8>, String, String)>,
    /// WebSocket / EventSource connections.
    pub sockets: crate::sockets::Sockets,
    /// Media players and MediaSources.
    pub media: crate::media::MediaState,
    /// Workers started by this realm / this realm as a worker.
    pub workers: crate::workers::WorkerState,
    /// Set in worker realms: (name, shared, id).
    pub worker_info: Option<(String, bool, u32)>,
    /// A worker realm's Content Security Policy list (see [`crate::csp`]).
    pub worker_csp: Option<Vec<rabbithole_net::csp::Policy>>,
    /// While a module worker's top-level script graph is fetched: its
    /// creator's CSP list (the static imports are the creator's
    /// worker-src requests) and the violations to report at the creator.
    pub worker_graph_csp: Option<(Vec<rabbithole_net::csp::Policy>, Vec<(rabbithole_net::csp::Violation, rabbithole_net::Url)>)>,
    /// Whether Trusted Types are required, for a state of document 0's
    /// `<head>` (see [`crate::csp::trusted_types_required`]).
    pub trusted_types_cache: std::cell::Cell<Option<(crate::csp::HeadKey, crate::csp::CspFlags)>>,
    /// A worker realm's referrer policy (its script response's
    /// Referrer-Policy, or its creator's for data: and blob: workers).
    pub worker_referrer_policy: Option<rabbithole_net::ReferrerPolicy>,
    /// `referrerpolicy` attributes of the script elements that loaded
    /// these script URLs (their imports use the same policy).
    pub script_referrer_policies: HashMap<String, rabbithole_net::ReferrerPolicy>,
    pub service_worker: crate::service_worker::Context,
    /// Canvas 2D surfaces.
    /// Live range / iterator slots of collected handles (see `live.rs`).
    pub live_freed: crate::live::FreedSlots,
    /// Script-created parsers (`document.open()`) of this realm's
    /// documents, until they finish.
    pub doc_parsers: HashMap<u32, Rc<RefCell<crate::docparser::ActiveParser>>>,
    /// Where in the `<body>` the writes of scripts in the `<head>` go, once
    /// there was one: before this child, or at the end.
    pub head_writes_before: Option<Option<NodeId>>,
    /// The "throw-on-dynamic-markup-insertion counter" (raised while the
    /// parser runs custom element constructors).
    pub throw_on_dynamic_markup: u32,
    /// GC roots this realm's setup added to the agent (see
    /// `ScriptHost::drop`: they live with the realm once its document is
    /// gone).
    pub own_roots: Vec<ObjectId>,
}

pub(crate) struct CustomElementConstruction {
    constructor: ObjectId,
    pub(crate) wrapper: ObjectId,
    definition: Rc<crate::shadow::CeDefinition>,
    registry: Option<crate::shadow::ConstructionRegistry>,
    consumed: bool,
}

rabbithole_tls::thread_local! {
    static STATE: RefCell<Vec<Rc<RefCell<HostState>>>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct StateGuard;

impl StateGuard {
    pub(crate) fn enter(state: Rc<RefCell<HostState>>) -> StateGuard {
        STATE.with(|s| s.borrow_mut().push(state));
        StateGuard
    }
}

impl Drop for StateGuard {
    fn drop(&mut self) {
        STATE.with(|s| {
            s.borrow_mut().pop();
        });
    }
}

/// The running realm of a shared agent changed (see
/// [`crate::agent`]): its host state replaces the innermost active one.
pub(crate) fn replace_active_state(state: Rc<RefCell<HostState>>) {
    STATE.with(|s| {
        if let Some(top) = s.borrow_mut().last_mut() {
            *top = state;
        }
    });
}

/// The active host state (inside an entry point).
/// The active host state, if a realm is running.
pub(crate) fn try_state() -> Option<Rc<RefCell<HostState>>> {
    STATE.with(|s| s.try_borrow().ok().and_then(|s| s.last().cloned()))
}

pub(crate) fn state() -> Rc<RefCell<HostState>> {
    STATE.with(|s| s.borrow().last().cloned()).expect("script host: no active state")
}

/// While a parser token reacts, its snapshot exposes the earlier tokens
/// and any nodes already added by script.
pub(crate) fn parser_snapshot_position(doc: u32) -> Option<(NodeId, NodeId)> {
    if doc != 0 {
        return None;
    }
    let host = state();
    let host = host.borrow();
    host.parser_snapshot_cursor.map(|cursor| (cursor, host.parser_snapshot_nodes))
}

pub(crate) fn parser_node_is_visible(position: Option<(NodeId, NodeId)>, node: NodeId) -> bool {
    !position.is_some_and(|(cursor, end)| node > cursor && node < end)
}

/// The children of `n` that script can see now.
pub(crate) fn children_visible(n: NodeRef) -> Vec<NodeRef> {
    let position = parser_snapshot_position(n.doc);
    with_doc(n.doc, |doc| doc.children(n.node).filter(|&child| parser_node_is_visible(position, child)).map(|node| NodeRef { doc: n.doc, node }).collect())
}

/// A frame node reference uses this bit. Shared-realm references may
/// name a browsing context directly, while bridged references use the
/// second bit to name one particular document of that context.
pub(crate) const FRAME_DOC: u32 = 0x8000_0000;
const FRAME_ARENA: u32 = 0x4000_0000;
const BRIDGED_DOC: u32 = FRAME_DOC | FRAME_ARENA;

rabbithole_tls::thread_local! {
    static FRAME_ARENAS: RefCell<HashMap<u32, std::rc::Weak<FrameDocumentData>>> = RefCell::new(HashMap::default());
    static FRAME_RETIREMENTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A document shared across the same-origin frame bridge. While the
/// Page owns its document the bridge reads it there. After navigation,
/// any surviving wrappers keep the original arena accessible.
#[derive(Clone, Debug)]
pub struct FrameDocument(Rc<FrameDocumentData>);

#[derive(Debug)]
struct FrameDocumentData {
    id: u32,
    frame: u64,
    identity: rabbithole_dom::DocumentWeak,
    retired: RefCell<Option<AuxiliaryDocument>>,
}

impl Drop for FrameDocumentData {
    fn drop(&mut self) {
        let _ = FRAME_ARENAS.try_with(|arenas| arenas.borrow_mut().remove(&self.id));
    }
}

impl FrameDocument {
    pub fn new(frame: u64, document: &mut Document) -> Option<Self> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let id = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| {
            (id < FRAME_ARENA).then_some(id + 1)
        }).ok()? | BRIDGED_DOC;
        let arena = Rc::new(FrameDocumentData {
            id,
            frame,
            identity: document.live_point_identity(),
            retired: RefCell::new(None),
        });
        FRAME_ARENAS.with(|arenas| arenas.borrow_mut().insert(id, Rc::downgrade(&arena)));
        Some(Self(arena))
    }

    /// Retain the arena only if another owner, such as a JavaScript node
    /// wrapper or range, can still use it.
    pub fn retire(&self, document: &mut Document, url: String, base: String) -> Option<AuxiliaryDocument> {
        if Rc::strong_count(&self.0) > 1 {
            document.url = Some(url);
            if document.fallback_base.is_none() {
                document.fallback_base = Some(base);
            }
            *self.0.retired.borrow_mut() = Some(std::mem::replace(document, Document::new()).into());
            FRAME_RETIREMENTS.with(|epoch| epoch.set(epoch.get().wrapping_add(1)));
        }
        self.retired()
    }

    pub(crate) fn lookup(doc: u32) -> Option<Self> {
        if doc & BRIDGED_DOC != BRIDGED_DOC {
            return None;
        }
        FRAME_ARENAS.with(|arenas| arenas.borrow().get(&doc)?.upgrade().map(Self))
    }

    pub(crate) fn matches(&self, identity: &rabbithole_dom::DocumentWeak) -> bool {
        &self.0.identity == identity
    }

    /// The owning realm addresses this arena as its main document.
    pub(crate) fn local_doc(&self) -> u32 {
        if self.0.retired.borrow().is_none() && with_env(|env| {
            env.frame_id() == self.0.frame && self.0.identity.is_for_live_points(env.doc())
        }) {
            0
        } else {
            self.0.id
        }
    }

    pub(crate) fn retired(&self) -> Option<AuxiliaryDocument> {
        self.0.retired.borrow().clone()
    }

    pub(crate) fn is_retired(&self) -> bool {
        self.0.retired.borrow().is_some()
    }
}

pub(crate) fn is_bridged_doc(doc: u32) -> bool {
    doc & BRIDGED_DOC == BRIDGED_DOC
}

/// The current browsing context of a frame document, if it still has one.
pub(crate) fn frame_id_of(doc: u32) -> Option<u64> {
    if is_bridged_doc(doc) {
        let arena = FrameDocument::lookup(doc)?;
        let active = arena.0.retired.borrow().is_none();
        return active.then_some(arena.0.frame);
    }
    (doc & FRAME_DOC != 0).then_some(u64::from(doc & !FRAME_DOC))
}

/// Script bindings address the document incarnation, not just its context.
pub(crate) fn frame_doc_ref(frame: u64) -> Option<u32> {
    if frame >= u64::from(FRAME_ARENA) {
        return None;
    }
    with_env(|env| {
        if let Some(arena) = env.frame_document_handle(frame) {
            return Some(arena.0.id);
        }
        env.frame_document(frame).map(|_| FRAME_DOC | frame as u32)
    })
}

/// Detached documents have no browsing context. Same-origin realms that
/// receive one of their nodes must share the arena, with a realm-local id.
#[derive(Clone)]
pub struct AuxiliaryDocument(AuxiliaryDocumentStorage);

#[derive(Clone)]
enum AuxiliaryDocumentStorage {
    Detached(Rc<RefCell<Document>>),
    Template(TemplateDocument),
}

impl From<Document> for AuxiliaryDocument {
    fn from(doc: Document) -> Self {
        Self(AuxiliaryDocumentStorage::Detached(Rc::new(RefCell::new(doc))))
    }
}

impl From<TemplateDocument> for AuxiliaryDocument {
    fn from(doc: TemplateDocument) -> Self {
        Self(AuxiliaryDocumentStorage::Template(doc))
    }
}

impl PartialEq for AuxiliaryDocument {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (AuxiliaryDocumentStorage::Detached(a), AuxiliaryDocumentStorage::Detached(b)) => Rc::ptr_eq(a, b),
            (AuxiliaryDocumentStorage::Template(a), AuxiliaryDocumentStorage::Template(b)) => a == b,
            _ => false,
        }
    }
}

impl std::fmt::Debug for AuxiliaryDocument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("AuxiliaryDocument") }
}

impl AuxiliaryDocument {
    fn read<R>(&self, f: impl FnOnce(&Document) -> R) -> R {
        match &self.0 {
            AuxiliaryDocumentStorage::Detached(doc) => f(&doc.borrow()),
            AuxiliaryDocumentStorage::Template(doc) => doc.read(f),
        }
    }

    fn write<R>(&self, f: impl FnOnce(&mut Document) -> R) -> R {
        match &self.0 {
            AuxiliaryDocumentStorage::Detached(doc) => f(&mut doc.borrow_mut()),
            AuxiliaryDocumentStorage::Template(doc) => doc.write(f),
        }
    }

    pub(crate) fn try_write<R>(&self, f: impl FnOnce(&mut Document) -> R) -> Option<R> {
        match &self.0 {
            AuxiliaryDocumentStorage::Detached(doc) => {
                let mut doc = doc.try_borrow_mut().ok()?;
                Some(f(&mut doc))
            }
            AuxiliaryDocumentStorage::Template(doc) => doc.try_write(f),
        }
    }

    /// Lend the retired arena back to its page for the duration of unload,
    /// or return it afterwards. Existing wrappers keep the same arena.
    pub fn swap_for_unload(&self, document: &mut Document) {
        std::mem::swap(document, &mut self.borrow_retired());
    }

    pub(crate) fn borrow_retired(&self) -> std::cell::RefMut<'_, Document> {
        match &self.0 {
            AuxiliaryDocumentStorage::Detached(doc) => doc.borrow_mut(),
            AuxiliaryDocumentStorage::Template(_) => unreachable!("a template document has no browsing context to retire"),
        }
    }

    pub(crate) fn lookup(doc: u32) -> Option<Self> {
        if doc == 0 || doc & FRAME_DOC != 0 { return None; }
        state().borrow().extra_docs.get((doc - 1) as usize).cloned()
    }

    pub(crate) fn local_id(&self) -> u32 {
        let state = state();
        let mut st = state.borrow_mut();
        if let Some(index) = st.extra_docs.iter().position(|d| d == self) { return index as u32 + 1; }
        st.extra_docs.push(self.clone());
        st.extra_docs.len() as u32
    }
}

/// Resolve an arena identity in the running realm. Template attachments
/// store these identities rather than a realm-local auxiliary index.
pub(crate) fn resolve_node_location(realm: &Realm, location: &NodeLocation) -> Option<NodeRef> {
    let matches = |doc: &Document| location.document.is_for_live_points(doc);
    let associated = |inert: Option<TemplateDocument>| {
        inert.filter(|inert| inert.read(matches)).map(AuxiliaryDocument::from)
    };
    let node = location.node;
    if with_doc(0, |doc| matches(doc)) {
        return Some(NodeRef::main(node));
    }
    let local = state().borrow().extra_docs.iter().position(|doc| doc.read(matches));
    if let Some(index) = local {
        return Some(NodeRef { doc: index as u32 + 1, node });
    }
    if let Some(doc) = associated(with_doc(0, |doc| doc.associated_template_document())) {
        return Some(NodeRef { doc: doc.local_id(), node });
    }
    let auxiliary_inert = state().borrow().extra_docs.iter()
        .find_map(|doc| associated(doc.read(Document::associated_template_document)));
    if let Some(doc) = auxiliary_inert {
        return Some(NodeRef { doc: doc.local_id(), node });
    }
    if let Some(table) = crate::agent::table(realm) {
        for entry in table.entries.iter().flatten() {
            let retained = entry.template_frames.borrow_mut().retired(&location.document);
            if let Some(doc) = retained {
                return Some(NodeRef { doc: doc.local_id(), node });
            }
        }
    }
    let frames: Vec<_> = FRAME_ARENAS.with(|arenas| {
        arenas.borrow().values().filter_map(std::rc::Weak::upgrade).map(FrameDocument).collect()
    });
    for frame in frames {
        if frame.0.identity == location.document {
            return Some(NodeRef { doc: frame.local_doc(), node });
        }
        let frame_doc = frame.local_doc();
        if let Some(doc) = associated(with_doc(frame_doc, |doc| doc.associated_template_document())) {
            return Some(NodeRef { doc: doc.local_id(), node });
        }
    }
    for realm_entry in crate::agent::table(realm)?.entries.iter().flatten() {
        if let Some(doc) = &realm_entry.retired {
            if doc.read(matches) {
                return Some(NodeRef { doc: doc.local_id(), node });
            }
            if let Some(doc) = associated(doc.read(Document::associated_template_document)) {
                return Some(NodeRef { doc: doc.local_id(), node });
            }
        }
        let auxiliary = realm_entry.state.borrow().extra_docs.iter().find_map(|doc| {
            if doc.read(matches) { Some(doc.clone()) }
            else { associated(doc.read(Document::associated_template_document)) }
        });
        if let Some(doc) = auxiliary {
            return Some(NodeRef { doc: doc.local_id(), node });
        }
        if realm_entry.attached {
            if let Some(frame_doc) = frame_doc_ref(realm_entry.frame) {
                if with_doc(frame_doc, |doc| matches(doc)) {
                    return Some(NodeRef { doc: frame_doc, node });
                }
                if let Some(doc) = associated(with_doc(frame_doc, |doc| doc.associated_template_document())) {
                    return Some(NodeRef { doc: doc.local_id(), node });
                }
            }
        }
    }
    None
}

pub(crate) fn with_doc<R>(doc: u32, f: impl FnOnce(&mut Document) -> R) -> R {
    if doc == 0 {
        return with_env(|env| f(env.doc()));
    }
    if let Some(arena) = FrameDocument::lookup(doc) {
        if let Some(retired) = arena.retired() {
            if retired.read(|document| arena.0.identity.is_for_live_points(document)) {
                return retired.write(f);
            }
            // A callback into the parent can use a retained wrapper while
            // the old page has its arena on loan for unload.
            return with_env(|env| match env.unloading_frame_document(arena.0.frame, &retired) {
                Some(doc) => f(doc),
                None => retired.write(f),
            });
        }
        return with_env(|env| {
            if let Some(current) = env.frame_document(arena.0.frame).filter(|d| arena.0.identity.is_for_live_points(d)) {
                return f(current);
            }
            f(&mut Document::new())
        });
    }
    if let Some(frame) = frame_id_of(doc) {
        return with_env(|env| match env.frame_document(frame) {
            Some(d) => f(d),
            None => f(&mut Document::new()),
        });
    }
    match AuxiliaryDocument::lookup(doc) {
        Some(d) => d.write(f),
        None => f(&mut Document::new()),
    }
}

/// Read nodes while an event or collection already borrows the host state.
pub(crate) fn with_doc_in_state<R>(st: &HostState, doc: u32, f: impl FnOnce(&Document) -> R) -> R {
    if let Some(arena) = FrameDocument::lookup(doc) {
        if let Some(retired) = arena.retired().filter(|d| d.read(|d| arena.0.identity.is_for_live_points(d))) {
            return retired.read(f);
        }
    }
    if doc == 0 || doc & FRAME_DOC != 0 {
        return with_doc(doc, |document| f(document));
    }
    match st.extra_docs.get((doc - 1) as usize) {
        Some(d) => d.read(f),
        None => f(&Document::new()),
    }
}

/// Record that scripts changed the DOM / styles.
pub(crate) fn mark_dirty() {
    {
        let st = state();
        let mut st = st.borrow_mut();
        st.dirty = true;
        st.render.mutated();
    }
    with_env(|env| env.mark_dom_dirty());
}

pub(crate) fn proto(name: &str) -> ObjectId {
    let st = state();
    let st = st.borrow();
    match st.protos.get(name) {
        Some(p) => *p,
        None if name.starts_with("SVG") && st.protos.contains_key("SVGElement") => st.protos["SVGElement"],
        None => *st.protos.get("HTMLElement").expect("HTMLElement proto"),
    }
}

/// Lower-case tag → (prototype name, class name) per the HTML element
/// interface index (HTML §"Element interfaces"), SVG elements by tag.
pub(crate) fn element_class(tag: &str, is_svg: bool) -> (&'static str, &'static str) {
    if is_svg {
        let c = svg_class(tag);
        return (c, c);
    }
    let c = match tag {
        "a" => "HTMLAnchorElement",
        "area" => "HTMLAreaElement",
        "audio" => "HTMLAudioElement",
        "base" => "HTMLBaseElement",
        "blockquote" | "q" => "HTMLQuoteElement",
        "body" => "HTMLBodyElement",
        "br" => "HTMLBRElement",
        "button" => "HTMLButtonElement",
        "canvas" => "HTMLCanvasElement",
        "caption" => "HTMLTableCaptionElement",
        "col" | "colgroup" => "HTMLTableColElement",
        "data" => "HTMLDataElement",
        "datalist" => "HTMLDataListElement",
        "del" | "ins" => "HTMLModElement",
        "details" => "HTMLDetailsElement",
        "dialog" => "HTMLDialogElement",
        "dir" => "HTMLDirectoryElement",
        "div" => "HTMLDivElement",
        "dl" => "HTMLDListElement",
        "embed" => "HTMLEmbedElement",
        "fieldset" => "HTMLFieldSetElement",
        "font" => "HTMLFontElement",
        "form" => "HTMLFormElement",
        "frame" => "HTMLFrameElement",
        "frameset" => "HTMLFrameSetElement",
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "HTMLHeadingElement",
        "head" => "HTMLHeadElement",
        "hr" => "HTMLHRElement",
        "html" => "HTMLHtmlElement",
        "iframe" => "HTMLIFrameElement",
        "img" => "HTMLImageElement",
        "input" => "HTMLInputElement",
        "label" => "HTMLLabelElement",
        "legend" => "HTMLLegendElement",
        "li" => "HTMLLIElement",
        "link" => "HTMLLinkElement",
        "map" => "HTMLMapElement",
        "marquee" => "HTMLMarqueeElement",
        "menu" => "HTMLMenuElement",
        "meta" => "HTMLMetaElement",
        "meter" => "HTMLMeterElement",
        "object" => "HTMLObjectElement",
        "ol" => "HTMLOListElement",
        "optgroup" => "HTMLOptGroupElement",
        "option" => "HTMLOptionElement",
        "output" => "HTMLOutputElement",
        "p" => "HTMLParagraphElement",
        "param" => "HTMLParamElement",
        "picture" => "HTMLPictureElement",
        "pre" | "listing" | "xmp" => "HTMLPreElement",
        "progress" => "HTMLProgressElement",
        "script" => "HTMLScriptElement",
        "select" => "HTMLSelectElement",
        "selectedcontent" => "HTMLSelectedContentElement",
        "slot" => "HTMLSlotElement",
        "source" => "HTMLSourceElement",
        "span" => "HTMLSpanElement",
        "style" => "HTMLStyleElement",
        "table" => "HTMLTableElement",
        "tbody" | "thead" | "tfoot" => "HTMLTableSectionElement",
        "td" | "th" => "HTMLTableCellElement",
        "template" => "HTMLTemplateElement",
        "textarea" => "HTMLTextAreaElement",
        "time" => "HTMLTimeElement",
        "title" => "HTMLTitleElement",
        "tr" => "HTMLTableRowElement",
        "track" => "HTMLTrackElement",
        "ul" => "HTMLUListElement",
        "video" => "HTMLVideoElement",
        "#fragment" => "DocumentFragment",
        "#shadow-root" => "ShadowRoot",
        "applet" | "bgsound" | "blink" | "isindex" | "keygen" | "multicol" | "nextid" | "spacer" => "HTMLUnknownElement",
        t if t.contains('-') || is_known_html_element(t) => "HTMLElement",
        _ => "HTMLUnknownElement",
    };
    (c, c)
}

/// Elements whose interface is plain `HTMLElement`.
fn is_known_html_element(t: &str) -> bool {
    matches!(
        t,
        "abbr" | "address" | "article" | "aside" | "b" | "bdi" | "bdo" | "cite" | "code" | "dd" | "dfn" | "dt" | "em" | "figcaption" | "figure" | "footer" | "header" | "hgroup" | "i" | "kbd" | "main" | "mark" | "nav" | "noscript" | "rp" | "rt" | "ruby" | "s" | "samp" | "search" | "section" | "small" | "strong" | "sub" | "summary" | "sup" | "u" | "var" | "wbr" | "acronym" | "basefont" | "big" | "center" | "nobr" | "noembed" | "noframes" | "plaintext" | "rb" | "rtc" | "strike" | "tt" | "math" | "image"
    )
}

/// SVG element interfaces by tag.
pub(crate) fn svg_class(tag: &str) -> &'static str {
    match tag {
        "svg" => "SVGSVGElement",
        "a" => "SVGAElement",
        "circle" => "SVGCircleElement",
        "clippath" | "clipPath" => "SVGClipPathElement",
        "defs" => "SVGDefsElement",
        "desc" => "SVGDescElement",
        "ellipse" => "SVGEllipseElement",
        "foreignobject" | "foreignObject" => "SVGForeignObjectElement",
        "g" => "SVGGElement",
        "image" => "SVGImageElement",
        "line" => "SVGLineElement",
        "lineargradient" | "linearGradient" => "SVGLinearGradientElement",
        "marker" => "SVGMarkerElement",
        "mask" => "SVGMaskElement",
        "metadata" => "SVGMetadataElement",
        "path" => "SVGPathElement",
        "pattern" => "SVGPatternElement",
        "polygon" => "SVGPolygonElement",
        "polyline" => "SVGPolylineElement",
        "radialgradient" | "radialGradient" => "SVGRadialGradientElement",
        "rect" => "SVGRectElement",
        "script" => "SVGScriptElement",
        "stop" => "SVGStopElement",
        "style" => "SVGStyleElement",
        "switch" => "SVGSwitchElement",
        "symbol" => "SVGSymbolElement",
        "text" => "SVGTextElement",
        "textpath" | "textPath" => "SVGTextPathElement",
        "title" => "SVGTitleElement",
        "tspan" => "SVGTSpanElement",
        "use" => "SVGUseElement",
        "view" => "SVGViewElement",
        "filter" => "SVGFilterElement",
        "feBlend" | "feblend" => "SVGFEBlendElement",
        "feColorMatrix" | "fecolormatrix" => "SVGFEColorMatrixElement",
        "feComponentTransfer" | "fecomponenttransfer" => "SVGFEComponentTransferElement",
        "feComposite" | "fecomposite" => "SVGFECompositeElement",
        "feConvolveMatrix" | "feconvolvematrix" => "SVGFEConvolveMatrixElement",
        "feDiffuseLighting" | "fediffuselighting" => "SVGFEDiffuseLightingElement",
        "feDisplacementMap" | "fedisplacementmap" => "SVGFEDisplacementMapElement",
        "feDistantLight" | "fedistantlight" => "SVGFEDistantLightElement",
        "feDropShadow" | "fedropshadow" => "SVGFEDropShadowElement",
        "feFlood" | "feflood" => "SVGFEFloodElement",
        "feGaussianBlur" | "fegaussianblur" => "SVGFEGaussianBlurElement",
        "feImage" | "feimage" => "SVGFEImageElement",
        "feMerge" | "femerge" => "SVGFEMergeElement",
        "feMergeNode" | "femergenode" => "SVGFEMergeNodeElement",
        "feMorphology" | "femorphology" => "SVGFEMorphologyElement",
        "feOffset" | "feoffset" => "SVGFEOffsetElement",
        "fePointLight" | "fepointlight" => "SVGFEPointLightElement",
        "feSpecularLighting" | "fespecularlighting" => "SVGFESpecularLightingElement",
        "feSpotLight" | "fespotlight" => "SVGFESpotLightElement",
        "feTile" | "fetile" => "SVGFETileElement",
        "feTurbulence" | "feturbulence" => "SVGFETurbulenceElement",
        "feFuncR" | "fefuncr" => "SVGFEFuncRElement",
        "feFuncG" | "fefuncg" => "SVGFEFuncGElement",
        "feFuncB" | "fefuncb" => "SVGFEFuncBElement",
        "feFuncA" | "fefunca" => "SVGFEFuncAElement",
        "animate" => "SVGAnimateElement",
        "set" => "SVGSetElement",
        "animateMotion" | "animatemotion" => "SVGAnimateMotionElement",
        "animateTransform" | "animatetransform" => "SVGAnimateTransformElement",
        "mpath" => "SVGMPathElement",
        _ => "SVGElement",
    }
}

fn is_svg_node(doc: &Document, node: NodeId) -> bool {
    match doc.element(node).map(|e| &e.ns) {
        Some(rabbithole_dom::Namespace::Svg) => true,
        _ => false,
    }
}

/// The bridge keeps wrapper identity and callback edges together. The
/// active frame roots the array; after retirement only a live JS object
/// can keep the group reachable, and the cache itself is weak.
pub(crate) struct FrameRoots {
    array: ObjectId,
    marker: std::rc::Weak<()>,
    rooted: bool,
}

fn frame_roots(realm: &mut Realm, doc: u32) -> Option<ObjectId> {
    let arena = FrameDocument::lookup(doc)?;
    let st = state();
    let (cached, key) = {
        let st = st.borrow();
        (st.frame_roots.get(&doc).and_then(|roots| roots.marker.upgrade().map(|_| roots.array)), st.frame_roots_key)
    };
    if let Some(id) = cached {
        // (The marker can outlive the array by a cycle; the number may be another object's then.)
        let marked = |realm: &mut Realm| {
            realm.heap.upgrade_weak(id)?;
            let edge = realm.get_own_property(id, &rabbithole_js::PropertyKey::Symbol(key))?.value.as_object()?;
            let st = st.borrow();
            let lifetime = st.frame_roots.get(&doc)?.marker.upgrade()?;
            realm.host_data::<Rc<()>>(edge).is_some_and(|own| Rc::ptr_eq(own, &lifetime)).then_some(())
        };
        if marked(realm).is_some() {
            return Some(id);
        }
    }
    let array = realm.new_array(Vec::new());
    let _root = realm.root_object(array);
    let marker = realm.new_object();
    let lifetime = Rc::new(());
    let weak = Rc::downgrade(&lifetime);
    realm.set_host_data(marker, Box::new(lifetime), rabbithole_js::Holds::Nothing);
    realm.define_property(array, rabbithole_js::PropertyKey::Symbol(key), Value::Object(marker), 0);
    let rooted = arena.0.retired.borrow().is_none();
    {
        let mut st = st.borrow_mut();
        if st.frame_roots.contains_key(&doc) {
            clear_frame_caches(&mut st, |d| d == doc);
        }
        st.frame_roots.insert(doc, FrameRoots { array, marker: weak, rooted });
    }
    if rooted {
        realm.extra_roots.push(Value::Object(array));
    }
    Some(array)
}

pub(crate) fn release_retired_frame_roots(realm: &mut Realm) {
    let epoch = FRAME_RETIREMENTS.with(std::cell::Cell::get);
    let st = state();
    let mut st = st.borrow_mut();
    if st.frame_retirement_epoch == epoch {
        return;
    }
    st.frame_retirement_epoch = epoch;
    let retired: std::collections::HashSet<_> = st.frame_roots
        .iter_mut()
        .filter_map(|(&doc, roots)| {
            if roots.rooted && frame_id_of(doc).is_none() {
                roots.rooted = false;
                return Some(roots.array);
            }
            None
        })
        .collect();
    if !retired.is_empty() {
        realm.extra_roots.retain(|v| !v.as_object().is_some_and(|id| retired.contains(&id)));
    }
    let dead: std::collections::HashSet<_> = st.frame_roots.iter()
        .filter_map(|(&doc, roots)| (roots.marker.strong_count() == 0).then_some(doc))
        .collect();
    if !dead.is_empty() {
        clear_frame_caches(&mut st, |doc| dead.contains(&doc));
        st.frame_roots.retain(|doc, _| !dead.contains(doc));
    }
}

fn clear_frame_caches(st: &mut HostState, dead: impl Fn(u32) -> bool) {
    if !st.aria_references.is_empty() {
        let owners: Vec<_> = st.wrappers.iter().filter_map(|(node, &owner)| dead(node.doc).then_some(owner)).collect();
        for owner in owners {
            st.aria_references.remove(&owner);
        }
    }
    st.wrappers.retain(|node, _| !dead(node.doc));
    st.child_lists.retain(|node, _| !dead(node.doc));
    st.ce_upgraded.retain(|node| !dead(node.doc));
    st.ce_failed.retain(|node| !dead(node.doc));
    st.shadow.instances.retain(|node, _| !dead(node.doc));
    st.shadow.slot_cache.retain(|node, _| !dead(node.doc));
    st.shadow.manual.retain(|slot, nodes| {
        nodes.retain(|node| !dead(node.doc));
        !dead(slot.doc) && !nodes.is_empty()
    });
    st.listeners.retain(|target, _| !matches!(target, TargetKey::Node(node) if dead(node.doc)));
    st.listener_counts.retain(|(target, _), _| !matches!(target, TargetKey::Node(node) if dead(node.doc)));
    st.inline_handlers.retain(|(node, _), _| !dead(node.doc));
}

/// Keep the bridge document alive for a DOM object holding a reference
/// to one of its nodes. This link does not root the referring object.
pub(crate) fn hold_frame_roots(realm: &mut Realm, doc: u32, object: ObjectId) {
    if is_bridged_doc(doc) {
        set_frame_roots_edge(realm, doc, object);
    }
}

fn set_frame_roots_edge(realm: &mut Realm, doc: u32, object: ObjectId) -> Option<ObjectId> {
    let _root = realm.root_object(object);
    let array = frame_roots(realm, doc);
    let key = state().borrow().frame_roots_key;
    let value = array.map(Value::Object).unwrap_or(Value::Null);
    realm.define_property(object, rabbithole_js::PropertyKey::Symbol(key), value, 0);
    array
}

/// Associate a cached node or collection with its document's JS roots.
pub(crate) fn root_frame_wrapper(realm: &mut Realm, doc: u32, wrapper: ObjectId) {
    if !is_bridged_doc(doc) {
        realm.extra_roots.push(Value::Object(wrapper));
        return;
    }
    let _root = realm.root_object(wrapper);
    let object = host_obj(realm, &Value::Object(wrapper)).unwrap_or(wrapper);
    if let Some(array) = set_frame_roots_edge(realm, doc, object) {
        add_root(realm, array, &Value::Object(wrapper));
    }
}

/// An adopted node's wrapper and handlers follow it to the target
/// document's root group, independent of the lifetime of the old frame.
pub(crate) fn move_frame_roots(realm: &mut Realm, from: NodeRef, to: NodeRef, wrapper: Option<ObjectId>, handlers: &[Value]) {
    if !is_bridged_doc(from.doc) && !is_bridged_doc(to.doc) {
        return;
    }
    let old_roots = frame_roots(realm, from.doc);
    if let Some(wrapper) = wrapper {
        root_frame_wrapper(realm, to.doc, wrapper);
        if let Some(array) = old_roots {
            remove_root(realm, array, &Value::Object(wrapper));
            if !is_bridged_doc(to.doc) {
                let target = host_obj(realm, &Value::Object(wrapper)).unwrap_or(wrapper);
                set_frame_roots_edge(realm, to.doc, target);
            }
        } else if let Some(index) = realm.extra_roots.iter().rposition(|value| value.as_object() == Some(wrapper)) {
            realm.extra_roots.swap_remove(index);
        }
    }
    let owner = wrapper.and_then(|wrapper| host_obj(realm, &Value::Object(wrapper)));
    for handler in handlers {
        root_listener(realm, TargetKey::Node(to), None, handler);
        match (old_roots, owner, handler.as_object()) {
            (Some(roots), ..) => remove_root(realm, roots, handler),
            // (The table does not lead from the old node to the wrapper any more.)
            (None, Some(owner), Some(handler)) => realm.heap.unlink(owner, handler),
            _ => {}
        }
    }
}

pub(crate) fn move_frame_reference(realm: &mut Realm, object: ObjectId, from: u32, to: u32) {
    if is_bridged_doc(from) || is_bridged_doc(to) {
        set_frame_roots_edge(realm, to, object);
    }
}

/// The object that what belongs to `node` is linked to: its wrapper (or what
/// that is a proxy of), if it has one that lives.
fn node_owner(realm: &mut Realm, node: NodeRef) -> Option<ObjectId> {
    let wrapper = crate::agent::wrapper_of(realm, node)?;
    // (Those of a frame that is gone may be dead, not yet forgotten.)
    if node.doc & FRAME_DOC != 0 && (realm.heap.try_get_cached(wrapper).is_none() || node_of(realm, &Value::Object(wrapper)) != Some(node)) { return None; }
    host_obj(realm, &Value::Object(wrapper))
}

/// Keep `value` for as long as the wrapper of `node` lives. (A node of a
/// bridged document has a group of roots for that instead.)
/// `this` is what script called with, if it did: finding the wrapper costs a look into its table.
pub(crate) fn keep_on_node(realm: &mut Realm, node: NodeRef, this: Option<&Value>, value: ObjectId) {
    if let Some(owner) = this.and_then(|this| owner_at_hand(realm, node, this)) {
        realm.heap.link(owner, value);
        return;
    }
    let wrapper = wrap(realm, node);
    if let Some(owner) = host_obj(realm, &wrapper) { realm.heap.link(owner, value); }
}

/// [`node_owner`] of `node`, when `this` is its wrapper.
fn owner_at_hand(realm: &mut Realm, node: NodeRef, this: &Value) -> Option<ObjectId> {
    let owner = host_obj(realm, this).filter(|&owner| realm.host_data::<HeldNode>(owner).is_some_and(|held| held.wrapper))?;
    #[cfg(any(test, debug_assertions))]
    assert_eq!(Some(owner), node_owner(realm, node), "a second wrapper of {node:?}");
    let _ = node;
    Some(owner)
}

/// The compiled handler of the `on<ty>` attribute of `node` is `handler` (null:
/// none, until the attribute changes), or nothing is known of it (`None`).
pub(crate) fn set_inline_handler(realm: &mut Realm, node: NodeRef, ty: &str, handler: Option<Value>) {
    let key = (node, ty.to_string());
    let old = match &handler {
        Some(handler) => {
            root_listener(realm, TargetKey::Node(node), None, handler);
            state().borrow_mut().inline_handlers.insert(key, handler.clone())
        }
        None => state().borrow_mut().inline_handlers.remove(&key),
    };
    if let Some(old) = old.filter(Value::is_object) {
        unroot_listener(realm, TargetKey::Node(node), None, &old);
    }
}

/// Keep `cb` for as long as it listens on `target` and `target` lives: a
/// function that uses its target goes with it.
pub(crate) fn root_listener(realm: &mut Realm, target: TargetKey, this: Option<&Value>, cb: &Value) {
    let Some(callback) = cb.as_object() else { return };
    match target {
        TargetKey::Node(node) => match frame_roots(realm, node.doc) {
            Some(roots) => add_root(realm, roots, cb),
            None => keep_on_node(realm, node, this, callback),
        },
        TargetKey::Object(object) => realm.heap.link(object, callback),
        TargetKey::Window => root_value(realm, cb),
    }
}

pub(crate) fn unroot_listener(realm: &mut Realm, target: TargetKey, this: Option<&Value>, cb: &Value) {
    let Some(callback) = cb.as_object() else { return };
    match target {
        TargetKey::Node(node) => match frame_roots(realm, node.doc) {
            Some(roots) => remove_root(realm, roots, cb),
            None => if let Some(owner) = this.and_then(|this| owner_at_hand(realm, node, this)).or_else(|| node_owner(realm, node)) { realm.heap.unlink(owner, callback); },
        },
        TargetKey::Object(object) => realm.heap.unlink(object, callback),
        TargetKey::Window => unroot_value(realm, cb),
    }
}

/// The targets of `st` that are not nodes keep none of its listeners any more.
pub(crate) fn unlink_listeners(realm: &mut Realm, st: &HostState) {
    realm.heap.unlink_all(st.listeners.iter().filter_map(|(target, list)| match target {
        TargetKey::Object(object) => Some((*object, list)),
        _ => None,
    }).flat_map(|(object, list)| list.iter().filter_map(move |listener| Some((object, listener.callback.as_object()?)))));
}

pub(crate) fn unwatched_child_list(realm: &mut Realm, n: NodeRef) -> Option<crate::child_lists::Unwatched> {
    let st = state();
    let st = st.borrow();
    let cached = st.child_lists.get(&n).copied()?;
    if !is_bridged_doc(n.doc) {
        // (It goes with the wrapper, which this table does not hold: it may be dead, not yet forgotten.)
        realm.heap.upgrade_weak(cached.array)?;
        return Some(cached);
    }
    let roots = st.frame_roots.get(&n.doc)?;
    let key = rabbithole_js::PropertyKey::Symbol(st.frame_roots_key);
    roots.marker.upgrade()?;
    realm.heap.upgrade_weak(cached.array)?;
    let edge = realm.get_own_property(cached.array, &key)?;
    (edge.value.as_object() == Some(roots.array)).then_some(cached)
}

/// Wrapper object for a node (cached).
pub(crate) fn wrap(realm: &mut Realm, n: NodeRef) -> Value {
    let cached = state().borrow().wrappers.get(&n).copied();
    if let Some(id) = cached {
        let value = Value::Object(id);
        if n.doc & FRAME_DOC == 0 {
            return value;
        }
        if let Some(value) = realm.heap.upgrade_weak(id) {
            if node_of(realm, &value) == Some(n) {
                return value;
            }
        }
        state().borrow_mut().wrappers.remove(&n);
    }
    if let Some(frame) = frame_id_of(n.doc).filter(|_| crate::agent::table(realm).is_some()) {
        // A node of a frame whose realm shares this agent: that realm's
        // wrapper (one wrapper per node in the agent).
        if let Some(index) = crate::frames::shared_realm(realm, frame) {
            return realm.in_realm(index, |r| wrap(r, NodeRef::main(n.node)));
        }
    }
    if crate::agent::multi_realm(realm) {
        if let Some(document) = AuxiliaryDocument::lookup(n.doc) {
            if let Some(value) = shared_auxiliary_wrapper(realm, n, &document) {
                return value;
            }
            if let Some((index, owned)) = crate::agent::auxiliary_owner(realm, &document, n.node) {
                if index != realm.current_realm as usize {
                    return realm.in_realm(index as u16, |r| create_wrapper(r, owned));
                }
            }
        }
    }
    if is_bridged_doc(n.doc) && FrameDocument::lookup(n.doc).is_none() {
        return Value::Null;
    }
    create_wrapper(realm, n)
}

fn create_wrapper(realm: &mut Realm, n: NodeRef) -> Value {
    let (proto_name, class_name) = with_doc(n.doc, |doc| match &doc.node(n.node).data {
        rabbithole_dom::NodeData::Document => ("Document", "HTMLDocument"),
        rabbithole_dom::NodeData::Text(_) if doc.is_cdata(n.node) => ("CDATASection", "CDATASection"),
        rabbithole_dom::NodeData::Text(_) => ("Text", "Text"),
        rabbithole_dom::NodeData::Comment(_) if doc.pi_target(n.node).is_some() => ("ProcessingInstruction", "ProcessingInstruction"),
        rabbithole_dom::NodeData::Comment(_) => ("Comment", "Comment"),
        rabbithole_dom::NodeData::Doctype(_) => ("DocumentType", "DocumentType"),
        rabbithole_dom::NodeData::Element(e) if matches!(e.ns, rabbithole_dom::Namespace::None | rabbithole_dom::Namespace::Other(_)) => ("Element", "Element"),
        rabbithole_dom::NodeData::Element(e) if e.ns == rabbithole_dom::Namespace::MathMl && e.tag == "a" => ("MathMLAnchorElement", "MathMLAnchorElement"),
        rabbithole_dom::NodeData::Element(e) if e.ns == rabbithole_dom::Namespace::MathMl => ("MathMLElement", "MathMLElement"),
        rabbithole_dom::NodeData::Element(e) => {
            let svg = e.tag != "#fragment" && is_svg_node(doc, n.node);
            element_class(&e.tag, svg)
        }
    });
    let p = proto(proto_name);
    let id = realm.new_object_with_proto(Some(p));
    hold_node_as(realm, id, n, true);
    realm.set_class_name(id, class_name);
    let factory_name = match proto_name {
        "HTMLFormElement" => Some("formWrapper"),
        "HTMLSelectElement" => Some("selectWrapper"),
        _ => None,
    };
    let wrapper = if let Some(factory_name) = factory_name {
        let factory = state().borrow().factories.get(factory_name).cloned();
        factory.and_then(|factory| {
            let _keep = realm.root_object(id);
            call_logged(realm, &factory, Value::Undefined, &[Value::Object(id)], factory_name).as_object()
        }).unwrap_or(id)
    } else {
        id
    };
    root_frame_wrapper(realm, n.doc, wrapper);
    state().borrow_mut().wrappers.insert(n, wrapper);
    crate::shadow::retain_registry_on_wrapper(realm, n, wrapper);
    Value::Object(wrapper)
}

/// An existing wrapper wins over the current document owner's realm.
/// Retired realms also know their original document by number zero.
fn shared_auxiliary_wrapper(realm: &mut Realm, node: NodeRef, document: &AuxiliaryDocument) -> Option<Value> {
    let retired = crate::agent::table(realm)?.entries.iter().flatten().find_map(|entry| {
        if entry.retired.as_ref() != Some(document) {
            return None;
        }
        entry.state.try_borrow().ok()?.wrappers.get(&NodeRef::main(node.node)).copied()
    });
    if let Some(value) = retired.and_then(|id| realm.heap.upgrade_weak(id)) {
        if node_of(realm, &value) == Some(node) {
            return Some(value);
        }
    }

    let count = crate::agent::table(realm)?.entries.len();
    for index in 0..count {
        let wrapper = {
            let Some(entry) = &crate::agent::table(realm)?.entries[index] else { continue };
            let Ok(state) = entry.state.try_borrow() else { continue };
            let Some(doc) = state.extra_docs.iter().position(|doc| doc == document) else { continue };
            state.wrappers.get(&NodeRef { doc: doc as u32 + 1, node: node.node }).copied()
        };
        if let Some(value) = wrapper.and_then(|id| realm.heap.upgrade_weak(id)) {
            if node_of(realm, &value) == Some(node) {
                return Some(value);
            }
        }
    }
    None
}

pub(crate) fn wrap_main(realm: &mut Realm, node: NodeId) -> Value {
    wrap(realm, NodeRef::main(node))
}

pub(crate) fn wrap_opt(realm: &mut Realm, doc: u32, node: Option<NodeId>) -> Value {
    match node {
        Some(n) => wrap(realm, NodeRef { doc, node: n }),
        None => Value::Null,
    }
}

/// The object carrying host data for `v`: itself, or a Proxy's target.
pub(crate) fn host_obj(realm: &Realm, v: &Value) -> Option<ObjectId> {
    match v.v() {
        V::Object(id) => match &realm.obj(id).kind {
            rabbithole_js::ObjectKind::Proxy { target, .. } => Some(*target),
            _ => Some(id),
        },
        _ => None,
    }
}

/// The node a wrapper refers to.
pub(crate) fn node_of(realm: &Realm, v: &Value) -> Option<NodeRef> {
    node_data(realm, host_obj(realm, v)?)
}

/// The host data of a node wrapper (or of an object holding a node, like
/// `dataset` or a `style` declaration): the node, relative to the realm
/// that made the object.
#[derive(Debug)]
pub(crate) struct HeldNode {
    pub(crate) node: NodeRef,
    /// The realm (serial, see [`crate::agent`]) whose documents `node` is
    /// relative to.
    pub(crate) serial: u64,
    /// The object is the wrapper of the node (or what that is a proxy of), not another that names it.
    wrapper: bool,
    /// A frame keeps its browsing-context id when it replaces its document.
    frame_document: Option<rabbithole_dom::DocumentWeak>,
    frame_arena: Option<FrameDocument>,
}

impl HeldNode {
    pub(crate) fn new(node: NodeRef) -> Self {
        Self::in_owner(node, crate::agent::active().serial)
    }

    pub(crate) fn in_owner(node: NodeRef, serial: u64) -> Self {
        let frame_arena = FrameDocument::lookup(node.doc);
        let frame_document = if frame_arena.is_none() { frame_document_identity(node.doc) } else { None };
        Self { node, serial, wrapper: false, frame_document, frame_arena }
    }

    /// The node moved to another document.
    pub(crate) fn move_to(&mut self, node: NodeRef, serial: u64) {
        *self = Self { wrapper: self.wrapper, ..Self::in_owner(node, serial) };
    }

    pub(crate) fn resolve(&self, realm: &Realm) -> Option<NodeRef> {
        let node = if self.serial == crate::agent::active().serial {
            self.node
        } else {
            foreign_node(realm, self.node, self.serial)?
        };
        if self.node.doc & FRAME_DOC != 0 && self.frame_arena.is_none() && !self.frame_document.as_ref()?.is_active_frame_document() {
            return None;
        }
        Some(node)
    }
}

pub(crate) fn frame_document_identity(doc: u32) -> Option<rabbithole_dom::DocumentWeak> {
    if let Some(arena) = FrameDocument::lookup(doc) {
        return Some(arena.0.identity.clone());
    }
    let frame = frame_id_of(doc)?;
    // Node ids and bindings survive document.open(), unlike layout stamps.
    with_env(|env| env.frame_document(frame).map(Document::live_point_identity))
}

pub(crate) fn document_focused_node(doc: u32) -> Option<NodeId> {
    if doc == 0 {
        return with_env(|env| env.focused_node(None)).unwrap_or_else(|| state().borrow().focused);
    }
    let frame = frame_id_of(doc)?;
    with_env(|env| env.focused_node(Some(frame))).flatten()
}

/// Attach a node of the running realm to an object.
pub(crate) fn hold_node(realm: &mut Realm, obj: ObjectId, node: NodeRef) {
    hold_node_as(realm, obj, node, false);
}

fn hold_node_as(realm: &mut Realm, obj: ObjectId, node: NodeRef, wrapper: bool) {
    let held = HeldNode { wrapper, ..HeldNode::new(node) };
    realm.set_host_data(obj, Box::new(held), rabbithole_js::Holds::Node);
    hold_frame_roots(realm, node.doc, obj);
}

/// The node of a wrapper (or node holder) `id`, as a node of the running
/// realm's documents.
///
/// A `NodeRef` names a document relative to the realm that made the
/// wrapper (`doc == 0`: that realm's own document). When several realms
/// share the agent (same-origin frames), a wrapper of another realm is
/// translated: its frame's document becomes a frame document of this
/// realm; a node of a realm whose document is gone is no node at all
/// (never a node of the document that replaced it).
#[inline]
pub(crate) fn node_data(realm: &Realm, id: ObjectId) -> Option<NodeRef> {
    realm.host_data::<HeldNode>(id)?.resolve(realm)
}

#[cold]
#[inline(never)]
fn foreign_node(realm: &Realm, n: NodeRef, owner: u64) -> Option<NodeRef> {
    let active = crate::agent::active();
    let table = crate::agent::table(realm)?;
    let e = table.entries.iter().flatten().find(|e| e.serial == owner)?;
    if !e.attached {
        // Its frame dropped its document: the nodes of its own document
        // are those of the retired document (never the frame's new one).
        if n.doc == 0 {
            let doc = e.retired.as_ref()?.clone();
            return Some(NodeRef { doc: doc.local_id(), node: n.node });
        }
        if n.doc & FRAME_DOC != 0 {
            return None;
        }
    }
    let frame_doc = |frame: u64| -> Option<u32> {
        if frame == active.frame {
            Some(0)
        } else if frame < FRAME_DOC as u64 {
            Some(FRAME_DOC | frame as u32)
        } else {
            None
        }
    };
    let doc = if n.doc == 0 {
        frame_doc(e.frame)?
    } else if is_bridged_doc(n.doc) {
        n.doc
    } else if let Some(frame) = frame_id_of(n.doc) {
        frame_doc(frame)?
    } else {
        let aux = e.state.try_borrow().ok()?.extra_docs.get((n.doc - 1) as usize)?.clone();
        aux.local_id()
    };
    Some(NodeRef { doc, node: n.node })
}

pub(crate) fn this_node(realm: &mut Realm, this: &Value, what: &str) -> JsResult<NodeRef> {
    match node_of(realm, this) {
        Some(n) => Ok(n),
        None => Err(realm.throw_type_error(&format!("Illegal invocation: {what} called on a non-Node"))),
    }
}

/// Keep a JS value alive for the lifetime of the page (listener callbacks,
/// timer callbacks, observers).
/// What a document's scripts did to its session history, for the embedder
/// (address bar and back/forward list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionChange {
    /// The document's URL changed in place (fragment navigation,
    /// `pushState`, `replaceState`): a new entry, or the current one
    /// replaced.
    Url { url: String, replace: bool },
    /// `history.back()`, `forward()`, `go(delta)` beyond this document's
    /// entries: the embedder traverses its session history.
    Go(i32),
    /// The document's scripts traversed its own entries (`history.back()`
    /// between `pushState` entries): the embedder moves its current entry
    /// by `delta`, now showing `url`, without touching the document.
    Traversed { delta: i32, url: String },
}

/// The host data stored with `Holds::Objects` or `Holds::NodeAndObjects`.
pub(crate) fn trace_host_data(data: &dyn std::any::Any, visit: &mut dyn FnMut(ObjectId)) {
    if let Some(event) = data.downcast_ref::<crate::events::EventData>() {
        event.trace(visit);
    } else if let Some(walker) = data.downcast_ref::<crate::misc::WalkerData>() {
        walker.trace(visit);
    } else {
        debug_assert!(false, "host data that says it holds objects and does not name them");
    }
}

/// `Realm::on_keyed_collected`: drop what the realms of the agent keep under the
/// numbers of objects that died, before other objects get these numbers.
pub(crate) fn forget_objects(realm: &mut Realm, dead: &[ObjectId]) -> bool {
    let mut states: Vec<Rc<RefCell<HostState>>> = crate::agent::table(realm).into_iter().flat_map(|t| t.entries.iter().flatten()).map(|e| e.state.clone()).collect();
    // (A realm in the making is not in the table yet.)
    if let Some(active) = try_state().filter(|active| !states.iter().any(|s| Rc::ptr_eq(s, active))) {
        states.push(active);
    }
    if states.iter().any(|s| s.try_borrow_mut().is_err()) {
        return false;
    }
    let dead: HashSet<ObjectId> = dead.iter().copied().collect();
    crate::child_lists::forget(&states, &dead);
    for state in states {
        let mut st = state.borrow_mut();
        for &object in &dead {
            let key = TargetKey::Object(object);
            if !st.listeners.contains_key(&key) { continue; }
            for listener in st.listeners.remove(&key).into_iter().flatten() {
                listener.removed.set(true);
                st.listener_counts.remove(&(key, listener.ty));
            }
        }
        st.observers.retain(|reg| !dead.contains(&reg.observer) && !dead.contains(&reg.target_object));
        st.child_lists.retain(|_, list| !dead.contains(&list.array));
        st.element_toggle_tasks.retain(|wrapper, _| !dead.contains(wrapper));
        st.pending_selectedcontent_updates.retain(|wrapper| !dead.contains(wrapper));
        st.aria_references.retain(|owner, _| !dead.contains(owner));
        for list in st.aria_references.values_mut().flat_map(|references| references.values_mut()) {
            list.retain(|element| !dead.contains(element));
        }
    }
    true
}

/// Keep `object`, a prototype or an internal object that the bindings look up as `name` in
/// [`HostState::protos`], for as long as the realm, also while nothing in JS refers to it (e.g. the
/// NamedNodeMap prototype when no `attributes` object is alive).
pub(crate) fn keep_by_name(realm: &mut Realm, name: &'static str, object: ObjectId) {
    realm.extra_roots.push(Value::Object(object));
    state().borrow_mut().protos.insert(name, object);
}

pub(crate) fn root_value(realm: &mut Realm, v: &Value) {
    if !v.is_object() {
        return;
    }
    let arr = state().borrow().root_array;
    add_root(realm, arr, v);
}

pub(crate) fn add_root(realm: &mut Realm, arr: ObjectId, v: &Value) {
    if let rabbithole_js::ObjectKind::Array { elements, length } = &mut realm.obj_mut(arr).kind {
        elements.push(v.clone());
        *length = elements.len() as u32;
    }
}

pub(crate) fn unroot_value(realm: &mut Realm, v: &Value) {
    let arr = state().borrow().root_array;
    remove_root(realm, arr, v);
}

pub(crate) fn remove_root(realm: &mut Realm, arr: ObjectId, v: &Value) {
    let V::Object(target) = v.v() else { return };
    if let rabbithole_js::ObjectKind::Array { elements, length } = &mut realm.obj_mut(arr).kind {
        if let Some(pos) = elements.iter().rposition(|e| matches!(e.v(), V::Object(o) if o == target)) {
            elements.remove(pos);
        }
        *length = elements.len() as u32;
    }
}

/// Define a class: prototype (inheriting `parent`), constructor global.
pub(crate) fn define_class(realm: &mut Realm, name: &'static str, parent: Option<&str>, ctor: rabbithole_js::NativeFn) -> ObjectId {
    let parent_proto = match parent {
        Some(p) => Some(proto(p)),
        None => Some(realm.intrinsics.object_proto),
    };
    let p = realm.new_object_with_proto(parent_proto);
    // Interface objects throw when called as functions (WebIDL §3.7.1).
    let data: std::rc::Rc<dyn std::any::Any> = std::rc::Rc::new(ClassCtor { ctor, name });
    let c = realm.new_native_function_full(name, 0, class_ctor, Some(data), Vec::new(), true);
    realm.obj_mut(c).props.insert(PropertyKey::str("prototype"), rabbithole_js::heap::Property::data(Value::Object(p), 0));
    realm.obj_mut(p).props.insert(PropertyKey::str("constructor"), rabbithole_js::heap::Property::data(Value::Object(c), HIDDEN));
    // The interface object inherits from its parent interface's object.
    if let Some(pp) = parent.map(proto) {
        if let Some(parent_ctor) = realm.obj(pp).props.get(&PropertyKey::str("constructor")).and_then(|d| d.value.as_object()) {
            realm.obj_mut(c).set_proto(Some(parent_ctor));
        }
    }
    realm.define_global(name, Value::Object(c));
    realm.define_property(p, rabbithole_js::realm::SYM_TO_STRING_TAG, Value::str(name), rabbithole_js::CONFIGURABLE);
    keep_by_name(realm, name, p);
    p
}

/// The constructor behind an interface object made by [`define_class`].
struct ClassCtor {
    ctor: rabbithole_js::NativeFn,
    name: &'static str,
}

/// An interface object's [[Call]] / [[Construct]]: a call without `new`
/// is a TypeError; construction runs the interface's constructor.
fn class_ctor(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(data) = realm.current_native().and_then(|c| realm.native_data::<ClassCtor>(c)) else {
        return Err(realm.throw_type_error("Illegal constructor"));
    };
    if !realm.is_construct_call() {
        return Err(realm.throw_type_error(&format!("Failed to construct '{}': Please use the 'new' operator, this DOM object constructor cannot be called as a function.", data.name)));
    }
    (data.ctor)(realm, this, args)
}

/// A constructor that refuses direct construction.
pub(crate) fn illegal_ctor(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    Err(realm.throw_type_error("Illegal constructor"))
}

/// Constructor of `HTMLElement` and the other HTML element classes: only
/// valid as the `super()` of a defined custom element class (HTML §4.13.4
/// "HTML element constructors"). Returns the element being upgraded, or a
/// fresh element of the class's registered name.
pub(crate) fn html_element_ctor(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let nt = realm.new_target();
    let V::Object(nt_id) = nt.clone().v() else {
        return Err(realm.throw_type_error("Illegal constructor"));
    };
    let active = crate::agent::table(realm).and_then(|agent| {
        let entry = agent.ce_constructing.iter().rev().find(|entry| entry.constructor == nt_id)?;
        Some((entry.registry.as_ref()?, &entry.definition))
    });
    let (def, binding) = match active {
        Some((registry, queued)) => (registry.definition(queued, nt_id), registry.binding),
        None => {
            let def = state().borrow().shadow.global_registry.borrow().definitions.values()
                .find(|definition| definition.ctor.as_object() == Some(nt_id)).cloned();
            (def, rabbithole_dom::CustomElementRegistry::Global)
        }
    };
    let Some(def) = def else {
        return Err(realm.throw_type_error("Illegal constructor"));
    };
    let interface = def.extends.as_deref().map_or("HTMLElement", |tag| element_class(tag, false).0);
    let called_interface = realm.current_native().and_then(|id| realm.native_data::<ClassCtor>(id)).map(|data| data.name);
    if called_interface != Some(interface) {
        return Err(realm.throw_type_error("Illegal constructor"));
    }
    let prototype = match realm.get_str(nt, "prototype")?.as_object() {
        Some(prototype) => prototype,
        None => {
            let target_realm = realm.function_realm(nt_id)?;
            crate::agent::table(realm)
                .and_then(|table| table.entries.get(target_realm as usize))
                .and_then(Option::as_ref)
                .and_then(|entry| entry.state.borrow().protos.get(interface).copied())
                .unwrap_or_else(|| proto(interface))
        }
    };
    let _prototype_root = realm.root_object(prototype);
    let pending = crate::agent::table_mut(realm).expect("script agent").ce_constructing
        .iter_mut().rev().find(|entry| Rc::ptr_eq(&entry.definition, &def))
        .map(|entry| (!std::mem::replace(&mut entry.consumed, true)).then_some(entry.wrapper));
    let (n, el) = match pending {
        Some(Some(wrapper)) => {
            let el = Value::Object(wrapper);
            (node_of(realm, &el).expect("custom element wrapper"), el)
        }
        Some(None) => return Err(realm.throw_type_error("This custom element has already been constructed")),
        None => {
            // `new MyElement()`: a customized built-in is the extended
            // element with an `is` attribute.
            let node = with_doc(0, |doc| {
                let element = match &def.extends {
                    Some(ext) => doc.create_element(ext, vec![("is".to_string(), def.name.clone())]),
                    None => doc.create_element(&def.name, vec![]),
                };
                if matches!(binding, rabbithole_dom::CustomElementRegistry::Scoped(_)) {
                    doc.set_custom_element_registry(element, binding);
                }
                element
            });
            let n = NodeRef::main(node);
            (n, wrap(realm, n))
        }
    };
    let wrapper = host_obj(realm, &el).expect("custom element wrapper");
    def.retain_on_instance(realm, wrapper);
    {
        let host = state();
        let mut st = host.borrow_mut();
        st.ce_upgraded.insert(n);
        st.shadow.instances.insert(n, def);
    }
    with_doc(n.doc, |doc| doc.defined_custom.insert(n.node));
    realm.obj_mut(wrapper).set_proto(Some(prototype));
    Ok(el)
}

/// Construct an autonomous initial parser token without an upgrade stack.
/// The result can be a different element from the one created by `super()`.
pub(crate) fn construct_autonomous_parser_element(realm: &mut Realm, token: NodeRef, def: &crate::shadow::CeDefinition) -> Value {
    let result = realm.construct(def.ctor.clone(), &[], def.ctor.clone()).and_then(|element| {
        let Some(node) = node_of(realm, &element) else {
            return realm.type_error("An autonomous custom element constructor must return an HTMLElement");
        };
        let is_html = with_doc(node.doc, |doc| {
            node.node < doc.node_count() && doc.element(node.node).is_some_and(|e| e.ns == rabbithole_dom::Namespace::Html && !e.tag.starts_with('#'))
        });
        if !is_html {
            return realm.type_error("An autonomous custom element constructor must return an HTMLElement");
        }
        let valid = node.doc == token.doc && with_doc(node.doc, |doc| {
            doc.element(node.node).is_some_and(|el| el.tag == def.name && el.attrs.is_empty())
                && doc.first_child(node.node).is_none() && doc.parent(node.node).is_none()
        });
        if !valid {
            return Err(crate::misc::dom_exception(realm, "NotSupportedError", "The custom element constructor returned an element with an invalid name, document, attributes, children, or parent."));
        }
        Ok(element)
    });
    match result {
        Ok(element) => element,
        Err(error) => {
            let _error_root = error.as_object().map(|error| realm.root_object(error));
            let element = wrap(realm, token);
            let _element_root = realm.root(element.clone());
            failed_custom_element(realm, token, &element, def, true, error);
            element
        }
    }
}

/// Run a custom element's constructor for an existing node (upgrade) if it
/// has not run yet. Returns the element wrapper.
pub(crate) fn upgrade_custom_element(realm: &mut Realm, n: NodeRef, def: &Rc<crate::shadow::CeDefinition>, synchronous_creation: bool) -> Value {
    let el = wrap(realm, n);
    let _el_root = realm.root(el.clone());
    if state().borrow().ce_upgraded.contains(&n) || state().borrow().ce_failed.contains(&n) {
        return el;
    }
    let wrapper = el.as_object().expect("custom element wrapper");
    if crate::agent::table(realm).is_some_and(|agent| agent.ce_constructing.iter().any(|entry| entry.wrapper == wrapper)) {
        return el;
    }
    let initial_attributes: Vec<_> = if def.observed.is_empty() {
        Vec::new()
    } else {
        with_doc(n.doc, |doc| doc.element(n.node).into_iter().flat_map(|element| &element.attrs)
            .filter_map(|(qualified, value)| {
                let namespace = doc.attr_namespace(n.node, qualified);
                let name = match namespace {
                    Some(_) => qualified.rsplit(':').next().unwrap_or(qualified),
                    None => qualified,
                };
                def.observed.iter().any(|attribute| attribute == name)
                    .then(|| (name.to_owned(), value.clone(), namespace.map(str::to_owned)))
            }).collect())
    };
    let parser_creates = synchronous_creation || is_later_parser_snapshot_node(n);
    let constructor = def.ctor.as_object().expect("custom element constructor");
    let registry = crate::shadow::construction_registry(realm, n);
    crate::agent::table_mut(realm).expect("script agent").ce_constructing.push(CustomElementConstruction {
        constructor, wrapper, definition: def.clone(), registry, consumed: false,
    });
    let result = realm.construct(def.ctor.clone(), &[], def.ctor.clone());
    let construction = crate::agent::table_mut(realm).expect("script agent").ce_constructing.pop()
        .expect("active construction entry");
    // The same element can be adopted in its constructor; its wrapper
    // follows that element and remains the identity to compare.
    let n = node_of(realm, &el).expect("custom element wrapper after construction");
    let result = match result {
        Ok(v) if construction.consumed && realm.same_value(&v, &el) => Ok(v),
        Ok(_) => Err(realm.throw_type_error("Failed to construct custom element: the constructor did not return the element.")),
        r => r,
    };
    match result {
        Ok(_) => {
            {
                let host = state();
                let mut host = host.borrow_mut();
                host.ce_upgraded.insert(n);
                host.shadow.instances.insert(n, def.clone());
            }
            with_doc(n.doc, |doc| doc.defined_custom.insert(n.node));
            if n.doc == 0 {
                mark_dirty();
            }
            for (name, value, namespace) in initial_attributes {
                let namespace = namespace.as_deref().map(Value::str).unwrap_or(Value::Null);
                def.call_callback(realm, &el, crate::shadow::LifecycleCallback::AttributeChanged, &[Value::str(&name), Value::Null, Value::str(&value), namespace]);
            }
        }
        Err(e) => failed_custom_element(realm, n, &el, def, parser_creates && def.extends.is_none(), e),
    }
    el
}

fn failed_custom_element(realm: &mut Realm, n: NodeRef, element: &Value, def: &crate::shadow::CeDefinition, unknown: bool, error: Value) {
    // `super()` may already have marked the element custom. Failed
    // construction discards its pending reactions and cannot be retried.
    {
        let st = state();
        let mut st = st.borrow_mut();
        st.ce_upgraded.remove(&n);
        st.shadow.instances.remove(&n);
        st.ce_failed.insert(n);
    }
    with_doc(n.doc, |doc| doc.defined_custom.remove(&n.node));
    if let Some(id) = host_obj(realm, element) {
        def.clear_from_instance(realm, id);
        if unknown {
            let prototype = proto("HTMLUnknownElement");
            realm.obj_mut(id).set_proto(Some(prototype));
            realm.set_class_name(id, "HTMLUnknownElement");
        }
    }
    let constructor = def.ctor.as_object().expect("custom element constructor");
    report_callback_exception(realm, constructor, error, "custom element constructor");
}

pub(crate) fn is_later_parser_snapshot_node(n: NodeRef) -> bool {
    let script = {
        let host = state();
        let st = host.borrow();
        if !st.loading || st.running_module_script || n.doc != 0 || n.node >= st.parser_snapshot_nodes {
            return false;
        }
        st.current_script.filter(|script| script.doc == n.doc && script.node < n.node)
    };
    // The loading pipeline executes a script on a DOM snapshot. Nodes
    // from the original markup after a blocking script are parser
    // creations, even though their arena slots already exist. Generated
    // copies such as selectedcontent descendants upgrade with their children.
    script.is_some_and(|script| with_doc(n.doc, |doc| {
        doc.html_parser_token_end.is_none_or(|end| n.node < end)
            && doc.is_element(script.node, "script")
            && (doc.attr(script.node, "src").is_none()
                || doc.attr(script.node, "async").is_none() && doc.attr(script.node, "defer").is_none())
    }))
}

pub(crate) fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Undefined)
}

pub(crate) fn arg_str(realm: &mut Realm, args: &[Value], i: usize) -> JsResult<String> {
    let v = arg(args, i);
    realm.to_rust_string(v)
}

pub(crate) fn arg_str_opt(realm: &mut Realm, args: &[Value], i: usize) -> JsResult<Option<String>> {
    match (args.get(i)).map(Value::v) {
        None | Some(V::Undefined) => Ok(None),
        Some(v) => realm.to_rust_string(v.to_value()).map(Some),
    }
}

/// Native data (captured Rust value) of the running native function.
pub(crate) fn native_data<T: 'static>(realm: &Realm) -> Option<Rc<T>> {
    let f = realm.current_native()?;
    realm.native_data::<T>(f)
}

pub(crate) fn native_captures(realm: &Realm) -> Vec<Value> {
    match realm.current_native() {
        Some(f) => realm.native_captures(f),
        None => Vec::new(),
    }
}

/// A hidden data property (string key) on an object.
pub(crate) fn get_hidden(realm: &Realm, obj: ObjectId, key: &str) -> Value {
    realm.obj(obj).props.get(&PropertyKey::str(key)).map(|p| p.value.clone()).unwrap_or(Value::Undefined)
}

pub(crate) fn set_hidden(realm: &mut Realm, obj: ObjectId, key: &str, v: Value) {
    realm.define_property(obj, key, v, HIDDEN);
}

/// Build a JS array from values.
pub(crate) fn array(realm: &mut Realm, values: Vec<Value>) -> Value {
    realm.new_array_value(values)
}

/// A plain object from (key, value) pairs.
pub(crate) fn object_from(realm: &mut Realm, pairs: Vec<(&str, Value)>) -> Value {
    let o = realm.new_object();
    for (k, v) in pairs {
        realm.define_property(o, k, v, rabbithole_js::ALL);
    }
    Value::Object(o)
}

/// Read a string-valued option from a dictionary argument.
pub(crate) fn dict_str(realm: &mut Realm, dict: &Value, key: &str) -> JsResult<Option<String>> {
    if !dict.is_object() {
        return Ok(None);
    }
    let v = realm.get_str(dict.clone(), key)?;
    if v.is_undefined() {
        return Ok(None);
    }
    realm.to_rust_string(v).map(Some)
}

pub(crate) fn dict_bool(realm: &mut Realm, dict: &Value, key: &str) -> JsResult<Option<bool>> {
    if !dict.is_object() {
        return Ok(None);
    }
    let v = realm.get_str(dict.clone(), key)?;
    if v.is_undefined() {
        return Ok(None);
    }
    Ok(Some(realm.to_boolean(&v)))
}

pub(crate) fn dict_value(realm: &mut Realm, dict: &Value, key: &str) -> JsResult<Value> {
    if !dict.is_object() {
        return Ok(Value::Undefined);
    }
    realm.get_str(dict.clone(), key)
}

/// Log through the environment (and the console sink).
pub(crate) fn log(level: &str, msg: &str) {
    with_env(|env| env.log(level, msg));
}

/// Note why a request failed, for whoever reads the console. Script is only
/// told that it failed: the reason can name where a redirect led or quote
/// the headers of another origin.
pub(crate) fn log_network_failure(what: &str, detail: &str) {
    log("warn", &format!("Failed to load {what}: {detail}"));
}

/// Report an uncaught exception.
pub(crate) fn report_error(realm: &mut Realm, e: &Value, context: &str) {
    if realm.is_muted_error(e) {
        return report_muted_error(realm, e);
    }
    // "Report the exception": an ErrorEvent at the global (which logs it
    // unless canceled). Exceptions while reporting are only logged.
    rabbithole_tls::thread_local! {
        static REPORTING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if !REPORTING.with(|r| r.get()) {
        let report = state().borrow().factories.get("reportException").cloned();
        if let Some(report) = report {
            REPORTING.with(|r| r.set(true));
            let reported = realm.call(report, Value::Undefined, std::slice::from_ref(e)).is_ok();
            REPORTING.with(|r| r.set(false));
            if reported {
                return;
            }
        }
    }
    let msg = realm.error_to_string(e);
    let text = if context.is_empty() { format!("Uncaught {msg}") } else { format!("Uncaught {msg} ({context})") };
    log("error", &text);
}

/// "Muted errors": a classic script of another origin, loaded without CORS,
/// shows the page only that it failed. The console gets the exception.
pub(crate) fn report_muted_error(realm: &mut Realm, e: &Value) {
    let _error_root = realm.root(e.clone());
    let report = state().borrow().factories.get("reportMutedError").cloned();
    let unhandled = report.is_none_or(|report| match realm.call(report, Value::Undefined, &[]) {
        Ok(result) => realm.to_boolean(&result),
        Err(_) => true,
    });
    if unhandled {
        let text = quiet_error_text(realm, e);
        with_env(|env| env.log_muted_error(&format!("Uncaught {text}")));
    }
}

/// `N.reportMuted(e)`: whether `e` comes from a muted script; if so it has
/// been reported as such.
pub(crate) fn report_if_muted(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let e = args.first().cloned().unwrap_or(Value::Undefined);
    let muted = realm.is_muted_error(&e);
    if muted {
        report_muted_error(realm, &e);
    }
    Ok(Value::Bool(muted))
}

/// An exception as text, running none of the page's code (which must not get
/// to see the object): its own string `stack` or `message`, or the value
/// itself when it is a primitive.
pub(crate) fn quiet_error_text(realm: &mut Realm, e: &Value) -> String {
    let Some(object) = e.as_object() else {
        return realm.to_rust_string(e.clone()).unwrap_or_else(|_| "exception".into());
    };
    for key in ["stack", "message"] {
        if let Some(property) = realm.get_own_property(object, &PropertyKey::str(key)) {
            if let V::String(text) = property.value.v() {
                return text.to_rust_string();
            }
        }
    }
    "exception".into()
}

/// Report an exception to the realm of the function that was invoked.
pub(crate) fn report_callback_exception(realm: &mut Realm, function: ObjectId, error: Value, context: &str) {
    let _error_root = realm.root(error.clone());
    let index = realm.function_realm(function).unwrap_or(realm.current_realm);
    let report = realm.in_realm(index, |_| state().borrow().factories.get("reportException").cloned());
    if let Some(report) = report {
        if realm.call(report, Value::Undefined, &[error.clone()]).is_ok() {
            return;
        }
    }
    report_error(realm, &error, context);
}

/// `N.reportCallbackError(e, callback)`: for the built-in scripts that call
/// the page's functions themselves.
pub(crate) fn report_callback_error(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let e = args.first().cloned().unwrap_or(Value::Undefined);
    match args.get(1).and_then(Value::as_object) {
        Some(callback) => report_callback_exception(realm, callback, e, "callback"),
        None => report_error(realm, &e, "callback"),
    }
    Ok(Value::Undefined)
}

/// Element tag of a node (lower-case) or None for non-elements.
pub(crate) fn tag_of(n: NodeRef) -> Option<String> {
    with_doc(n.doc, |doc| doc.tag(n.node).map(|t| t.to_string()))
}

pub(crate) fn is_fragment(n: NodeRef) -> bool {
    with_doc(n.doc, |doc| doc.tag(n.node) == Some("#fragment"))
}

/// Base URL for resolving relative URLs in the main document.
pub(crate) fn base_url() -> rabbithole_net::Url {
    with_env(|env| env.base_url())
}

/// Run `f` (a URL lookup) in the entry realm: Location setters, `assign()`
/// and `window.open()` parse relative to the script that called them, which
/// may be another frame's sharing this agent.
pub(crate) fn in_entry_realm<T>(realm: &mut Realm, f: impl FnOnce() -> T) -> T {
    let entry = realm.entry_realm();
    if entry != realm.current_realm && crate::agent::multi_realm(realm) {
        return realm.in_realm(entry, |_| f());
    }
    f()
}

pub(crate) fn resolve_url(href: &str) -> Option<rabbithole_net::Url> {
    base_url().join(href.trim())
}

/// Call `f` and route an exception to the error log instead of propagating.
pub(crate) fn call_logged(realm: &mut Realm, f: &Value, this: Value, args: &[Value], context: &str) -> Value {
    match realm.call(f.clone(), this, args) {
        Ok(v) => v,
        Err(e) => {
            report_error(realm, &e, context);
            Value::Undefined
        }
    }
}

#[cfg(test)]
mod frame_roots_tests {
    use super::*;

    /// The marker of a group that is gone may stay a while longer: the group's number, which
    /// another object can have by then, is not used for it.
    #[test]
    fn the_roots_of_a_frame_are_found_only_while_their_array_lives() {
        let (mut env, mut host) = crate::tests::setup("<body></body>");
        let mut document = Document::new();
        let frame = FrameDocument::new(77, &mut document).unwrap();
        let _user = frame.clone();
        let _kept = frame.retire(&mut document, String::new(), String::new());
        let doc = frame.0.id;
        let mut got = None;
        host.enter(&mut env, |realm| {
            let key = rabbithole_js::PropertyKey::Symbol(state().borrow().frame_roots_key);
            let array = frame_roots(realm, doc).unwrap();
            assert_eq!(frame_roots(realm, doc), Some(array));
            let marker = realm.get_own_property(array, &key).unwrap().value;
            let _marker = realm.root(marker);
            realm.gc();
            assert!(realm.heap.try_get_cached(array).is_none(), "the array stays: nothing is tested");
            // (Its number is held back in the collector's test mode.)
            let other = (0..500_000).map(|_| realm.new_array(Vec::new())).find(|&id| id == array);
            assert!(other.is_some() || std::env::var_os("RH_GC_QUARANTINE").is_some(), "the number is not used again");
            let fresh = frame_roots(realm, doc).unwrap();
            got = Some((other.is_some() && fresh == array, realm.get_own_property(fresh, &key).is_some(), frame_roots(realm, doc) == Some(fresh)));
        });
        assert_eq!(got, Some((false, true, true)));
    }
}
