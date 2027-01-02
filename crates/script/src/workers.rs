//! Dedicated and shared workers in their own realm.
//!
//! A worker is a separate [`ScriptHost`] (its own realm, global object,
//! timers and microtask queue) owned by the host that created it and run on
//! the same thread: [`ScriptHost::pump_workers`] starts workers, carries
//! messages both ways (structured clones serialized to JSON, MessagePorts
//! bridged by id) and runs each worker's timers, after the owner's own
//! tasks. A worker's environment ([`WorkerEnv`]) has no DOM (an empty
//! document), the worker script's URL as its base, and the owner's
//! network, storage and clock.
//!
//! Owner side (`messaging.js`): `N.workerStart(url, name, sharedKey,
//! module)` → id, `N.workerSend(id, json)`, `N.workerTerminate(id)`, and
//! a `__worker_deliver(id, json)` function the host calls with messages and
//! errors. Worker side (`worker.js`): `N.workerPost(json)`, `N.workerClose()`
//! and `__worker_receive(json)`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError};

use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::Rect;
use rabbithole_js::{JsResult, Realm, Value};
use rabbithole_net::{CredentialsMode, Destination, Request, RequestMode, Response, Url};
use rabbithole_style::ComputedStyle;

use crate::env::HostEnv;
use crate::host::{arg, arg_str, state};
use crate::ScriptHost;

/// Most workers one realm may run at once.
const MAX_WORKERS: usize = 32;

/// A request from a realm to its workers.
pub(crate) enum WorkerOp {
    Start { id: u32, url: String, name: String, shared: Option<String>, module: bool },
    Send { id: u32, text: String },
    Terminate { id: u32 },
}

/// Worker bookkeeping kept in each realm's host state.
#[derive(Default)]
pub(crate) struct WorkerState {
    pub next_id: u32,
    pub ops: Vec<WorkerOp>,
    /// This realm is a worker: messages for its owner.
    pub to_owner: Vec<String>,
    /// `close()` was called in this worker.
    pub closing: bool,
    /// This worker's entry script is a module script.
    pub module: bool,
}

/// A running worker.
pub(crate) struct WorkerInstance {
    id: u32,
    /// Shared workers: `url + "\n" + name`; later `SharedWorker`s with the
    /// same key connect to this instance (owner-side ids map here).
    shared: Option<String>,
    aliases: Vec<u32>,
    url: Url,
    host: Box<ScriptHost>,
    doc: Document,
    inbox: Vec<String>,
    errors: Rc<RefCell<Vec<String>>>,
    /// When the collector last worked for this worker's heap (see `ScriptHost::gc_between_tasks`).
    gc_last: Option<std::time::Instant>,
}

struct WorkerStart {
    id: u32,
    shared: Option<String>,
    aliases: Vec<u32>,
    url: Url,
    name: String,
    module: bool,
    inbox: Vec<String>,
    /// The creator's CSP list (inherited by data: and blob: workers).
    creator_csp: Vec<rabbithole_net::csp::Policy>,
    /// The creator's origin ([`HostEnv::origin_identity`]).
    creator_origin: String,
}

/// A controlled client's startup must wait for the service worker between tasks.
pub(crate) struct PendingWorker {
    start: WorkerStart,
    fetch: WorkerScriptFetch,
    /// Redirects a service worker answered the script request with so far.
    redirects: u8,
}

struct WorkerScriptFetch {
    reply: Receiver<Result<crate::fetch::FetchReply, String>>,
    cancellation: Option<Rc<crate::service_worker::FetchCancellation>>,
}

impl Drop for WorkerScriptFetch {
    fn drop(&mut self) {
        if let Some(token) = &self.cancellation {
            token.set(true);
        }
    }
}

/// A request of a service worker, made with `fetcher` (see
/// [`HostEnv::detached_fetcher`]).
pub(crate) fn detached_request(env: &mut dyn HostEnv, req: Request) -> Result<Response, String> {
    let Some(fetcher) = env.detached_fetcher() else { return env.fetch(req) };
    let started = std::time::Instant::now();
    let response = fetcher.request(&req).map_err(|e| e.to_string());
    crate::exclude_from_watchdog(started.elapsed());
    response
}

pub(crate) struct WorkerEnv<'a> {
    pub(crate) outer: &'a mut dyn HostEnv,
    pub(crate) doc: &'a mut Document,
    pub(crate) url: Url,
    pub(crate) errors: Rc<RefCell<Vec<String>>>,
    pub(crate) service_worker: Option<crate::ServiceWorkerScope>,
    /// A service worker's environment: its requests are its own, whichever
    /// document happens to be running it.
    pub(crate) detached: bool,
}

impl WorkerEnv<'_> {
    /// Who a service worker's request is for, and the fetcher to make it
    /// with. None: a dedicated or shared worker, which belongs to the
    /// document running it.
    fn detached(&mut self, req: &mut Request) -> Option<rabbithole_net::Fetcher> {
        if !self.detached {
            return None;
        }
        self.name_client(req);
        self.outer.detached_fetcher()
    }
}

impl WorkerEnv<'_> {
    /// A service worker's client is its own, whatever document runs it. A
    /// `data:` worker is an opaque client of its own, one that descends
    /// from the web page running it (which decides what counts as mixed
    /// content). Any other worker shares its owner's.
    fn own_client(&mut self) -> Option<rabbithole_net::Initiator> {
        if self.detached {
            return Some(rabbithole_net::Initiator::of(&self.url));
        }
        if self.url.scheme != "data" {
            return None;
        }
        let creator = self.outer.client().creator().filter(|url| matches!(url.scheme.as_str(), "http" | "https")).cloned();
        Some(rabbithole_net::Initiator::Opaque(creator))
    }

    fn name_client(&mut self, req: &mut Request) {
        // A navigation a service worker passes on keeps who started it.
        if self.detached && req.mode == Some(rabbithole_net::RequestMode::Navigate) {
            return;
        }
        if let Some(client) = self.own_client() {
            req.set_client(client);
        }
    }
}

impl HostEnv for WorkerEnv<'_> {
    fn opaque_origin(&self) -> bool { self.outer.opaque_origin() }
    fn sandbox_flags(&self) -> u32 { self.outer.sandbox_flags() }
    fn indexed_db_registry(&self) -> Option<crate::IndexedDbRegistry> {
        self.outer.indexed_db_registry()
    }
    fn service_worker_registry(&self) -> Option<crate::ServiceWorkerRegistry> {
        self.service_worker.as_ref().and_then(|s| s.registry()).or_else(|| self.outer.service_worker_registry())
    }
    fn service_worker_scope(&self) -> Option<crate::ServiceWorkerScope> { self.service_worker.clone() }
    fn client(&mut self) -> rabbithole_net::Initiator {
        match self.own_client() {
            Some(client) => client,
            None => self.outer.client(),
        }
    }
    fn doc(&mut self) -> &mut Document {
        self.doc
    }
    fn document_url(&self) -> Url {
        self.url.clone()
    }
    fn base_url(&self) -> Url {
        self.url.clone()
    }
    fn mark_dom_dirty(&mut self) {}
    fn ensure_layout(&mut self) {}
    fn node_rect(&mut self, _node: NodeId) -> Option<Rect> {
        None
    }
    fn computed_style(&mut self, _node: NodeId) -> Option<Rc<ComputedStyle>> {
        None
    }
    fn viewport(&self) -> (f32, f32) {
        self.outer.viewport()
    }
    fn scroll(&self) -> (f32, f32) {
        (0.0, 0.0)
    }
    fn set_scroll(&mut self, _x: f32, _y: f32) {}
    fn request_fetcher(&mut self, req: &mut Request) -> Option<rabbithole_net::Fetcher> {
        if self.detached {
            return None;
        }
        self.name_client(req);
        self.outer.request_fetcher(req)
    }
    fn detached_fetcher(&mut self) -> Option<rabbithole_net::Fetcher> {
        self.outer.detached_fetcher()
    }
    fn network_signal(&self) -> Option<rabbithole_net::wake::NetworkSignal> {
        self.outer.network_signal()
    }
    fn fetch(&mut self, mut req: Request) -> Result<Response, String> {
        let Some(fetcher) = self.detached(&mut req) else { self.name_client(&mut req); return self.outer.fetch(req) };
        let started = std::time::Instant::now();
        let response = fetcher.request(&req).map_err(|e| e.to_string());
        crate::exclude_from_watchdog(started.elapsed());
        response
    }
    fn fetch_as_creator(&mut self, req: Request) -> Result<Response, String> {
        if self.detached { self.fetch(req) } else { self.outer.fetch(req) }
    }
    fn fetch_background_as_creator(&mut self, req: Request) -> Option<std::sync::mpsc::Receiver<Result<Response, String>>> {
        if self.detached { self.fetch_background(req) } else { self.outer.fetch_background(req) }
    }
    fn fetch_background(&mut self, mut req: Request) -> Option<std::sync::mpsc::Receiver<Result<Response, String>>> {
        let Some(fetcher) = self.detached(&mut req) else { self.name_client(&mut req); return self.outer.fetch_background(req) };
        if !req.url.is_http() {
            return None;
        }
        let (tx, rx) = rabbithole_net::wake::wake_channel(fetcher.signal.as_ref());
        std::thread::spawn(move || {
            let _ = tx.send(fetcher.request(&req).map_err(|e| e.to_string()));
        });
        Some(rx)
    }
    fn fetch_background_xhr(&mut self, mut req: Request) -> Option<std::sync::mpsc::Receiver<(std::time::Instant, Result<Response, String>)>> {
        let Some(fetcher) = self.detached(&mut req) else { self.name_client(&mut req); return self.outer.fetch_background_xhr(req) };
        if !req.url.is_http() {
            return None;
        }
        let (tx, rx) = rabbithole_net::wake::wake_channel(fetcher.signal.as_ref());
        std::thread::spawn(move || {
            let result = fetcher.request(&req).map_err(|e| e.to_string());
            let _ = tx.send((std::time::Instant::now(), result));
        });
        Some(rx)
    }
    fn fetch_background_stream(&mut self, mut req: Request) -> Option<std::sync::mpsc::Receiver<Result<rabbithole_net::fetch::ApiStreamResponse, rabbithole_net::fetch::FetchError>>> {
        let Some(fetcher) = self.detached(&mut req) else { self.name_client(&mut req); return self.outer.fetch_background_stream(req) };
        req.url.is_http().then(|| fetcher.fetch_api_stream_async(req))
    }
    fn open_websocket(&mut self, url: Url, protocols: Vec<String>) -> Option<Result<rabbithole_net::WebSocket, String>> {
        if let Some(fetcher) = self.detached.then(|| self.outer.detached_fetcher()).flatten() {
            return Some(rabbithole_net::WebSocket::connect(&fetcher, &url, &protocols, &rabbithole_net::Initiator::of(&self.url), None));
        }
        match self.own_client() {
            Some(client) => self.outer.open_websocket_for(url, protocols, &client),
            None => self.outer.open_websocket(url, protocols),
        }
    }
    fn open_event_source(&mut self, url: Url, with_credentials: bool) -> Option<Result<rabbithole_net::EventSource, String>> {
        if let Some(fetcher) = self.detached.then(|| self.outer.detached_fetcher()).flatten() {
            let client = rabbithole_net::Initiator::of(&self.url);
            return Some(rabbithole_net::EventSource::connect(&fetcher, &url, with_credentials, Some(&self.url), &client, None));
        }
        match self.own_client() {
            Some(client) => self.outer.open_event_source_for(url, with_credentials, &client),
            None => self.outer.open_event_source(url, with_credentials),
        }
    }
    fn open_websocket_for(&mut self, url: Url, protocols: Vec<String>, client: &rabbithole_net::Initiator) -> Option<Result<rabbithole_net::WebSocket, String>> {
        self.outer.open_websocket_for(url, protocols, client)
    }
    fn open_event_source_for(&mut self, url: Url, with_credentials: bool, client: &rabbithole_net::Initiator) -> Option<Result<rabbithole_net::EventSource, String>> {
        self.outer.open_event_source_for(url, with_credentials, client)
    }
    fn navigate(&mut self, _url: Url, _replace: bool) {}
    fn cookies(&mut self, _url: &Url) -> String {
        String::new()
    }
    fn set_cookie(&mut self, _url: &Url, _value: &str) {}
    fn storage_get(&mut self, _local: bool, _key: &str) -> Option<String> {
        None
    }
    fn storage_set(&mut self, _local: bool, _key: &str, _value: Option<&str>) {}
    fn storage_keys(&mut self, _local: bool) -> Vec<String> {
        Vec::new()
    }
    fn local_storage_estimate(&mut self, origin: &str) -> (usize, usize) {
        self.outer.local_storage_estimate(origin)
    }
    fn log(&mut self, level: &str, msg: &str) {
        if level == "error" && msg.starts_with("Uncaught") {
            self.errors.borrow_mut().push(msg.to_string());
        }
        let file = self.url.path.rsplit('/').next().unwrap_or("").to_string();
        self.outer.log(level, &format!("[worker {file}] {msg}"));
    }
    fn log_muted_error(&mut self, msg: &str) {
        // The worker's owner learns that something failed, and no more.
        self.errors.borrow_mut().push("Uncaught Script error.".into());
        let file = self.url.path.rsplit('/').next().unwrap_or("").to_string();
        self.outer.log_muted_error(&format!("[worker {file}] {msg}"));
    }
    fn alert(&mut self, _msg: &str) {}
    fn confirm(&mut self, _msg: &str) -> bool {
        false
    }
    fn prompt(&mut self, _msg: &str, _default: &str) -> Option<String> {
        None
    }
    fn user_agent(&self) -> String {
        self.outer.user_agent()
    }
    fn accept_language(&self) -> String {
        self.outer.accept_language()
    }
    fn title_changed(&mut self, _title: &str) {}
    fn now_ms(&self) -> f64 {
        self.outer.now_ms()
    }
    fn random_bytes(&mut self, buf: &mut [u8]) -> std::io::Result<()> {
        self.outer.random_bytes(buf)
    }
    fn open_window(&mut self, _url: Url, _: bool) {}
    fn focus_node(&mut self, _node: Option<NodeId>) {}
    fn submit_form(&mut self, _form: NodeId, _submitter: Option<NodeId>) {}
    fn font_context(&mut self) -> Option<Rc<rabbithole_gfx::FontContext>> {
        self.outer.font_context()
    }
}

// ---------------------------------------------------------------- natives

fn worker_start(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let url = arg_str(realm, args, 0)?;
    let name = arg_str(realm, args, 1)?;
    let shared = match arg(args, 2) {
        v if v.is_nullish() => None,
        v => Some(realm.to_rust_string(v)?),
    };
    let module = realm.to_boolean(&arg(args, 3));
    let st = state();
    let mut st = st.borrow_mut();
    st.workers.next_id += 1;
    let id = st.workers.next_id;
    st.workers.ops.push(WorkerOp::Start { id, url, name, shared, module });
    Ok(Value::Number(id as f64))
}

fn worker_send(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = realm.to_number(arg(args, 0))? as u32;
    let text = arg_str(realm, args, 1)?;
    state().borrow_mut().workers.ops.push(WorkerOp::Send { id, text });
    Ok(Value::Undefined)
}

fn worker_terminate(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = realm.to_number(arg(args, 0))? as u32;
    state().borrow_mut().workers.ops.push(WorkerOp::Terminate { id });
    Ok(Value::Undefined)
}

fn worker_post(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    let st = state();
    let mut st = st.borrow_mut();
    // After close() nothing more is sent.
    if !st.workers.closing {
        st.workers.to_owner.push(text);
    }
    Ok(Value::Undefined)
}

fn worker_close(_realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    state().borrow_mut().workers.closing = true;
    Ok(Value::Undefined)
}

/// "UTF-8 decode": worker scripts ignore the response's charset and any
/// UTF-16 byte order mark; only a UTF-8 one is removed.
fn utf8_decode(body: &[u8]) -> String {
    String::from_utf8_lossy(body.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(body)).into_owned()
}

/// `N.importScripts(...urls)`: fetch every script, then run them in order.
/// Returns the index of the one that failed, or undefined; an exception of a
/// script that is not muted is thrown on. The text of a script never becomes
/// a value of the realm: it may be another origin's.
fn import_scripts(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let mut scripts = Vec::with_capacity(args.len());
    for i in 0..args.len() {
        let url = arg_str(realm, args, i)?;
        match load_imported_script(realm, &url) {
            Some((source, muted)) => scripts.push((url, source, muted)),
            None => return Ok(Value::Number(i as f64)),
        }
    }
    // Imported classic worker scripts run as Scripts, not indirect evals:
    // even a strict script declares its top-level bindings in the worker's
    // global environment, shared with its other imported scripts.
    for (i, (url, source, muted)) in scripts.into_iter().enumerate() {
        match realm.run_loaded_script(&source, &url, false, muted) {
            Ok(_) => {}
            Err(_) if muted => return Ok(Value::Number(i as f64)),
            Err((_, e)) => return Err(e),
        }
    }
    Ok(Value::Undefined)
}

/// The text of the script at `url` and whether its errors are muted, which
/// they are when it went through another origin. A network error, an error
/// status and a response whose MIME type is not a JavaScript MIME type
/// (data: and blob: URLs included) are failures.
fn load_imported_script(realm: &mut Realm, url: &str) -> Option<(String, bool)> {
    let service_worker = crate::service_worker::is_worker(&state().borrow().service_worker);
    let r = crate::fetch::fetch_imported_script(realm, url, crate::service_worker::import_cache_mode()).ok()?;
    // A service worker's imports and those of another origin must carry a
    // JavaScript MIME type; other workers also accept none.
    let typed = crate::node::is_js_mime(&r.content_type) || (r.content_type.is_empty() && !service_worker && !r.opaque);
    if r.status >= 400 || !typed {
        return None;
    }
    let source = utf8_decode(&r.body);
    crate::service_worker::record_import(url, &source);
    Some((source, r.opaque))
}

pub(crate) fn install_natives(realm: &mut Realm, n: rabbithole_js::ObjectId) {
    crate::service_worker::install_natives(realm, n);
    realm.define_method(n, "workerStart", 4, worker_start);
    realm.define_method(n, "workerSend", 2, worker_send);
    realm.define_method(n, "workerTerminate", 1, worker_terminate);
    realm.define_method(n, "workerPost", 1, worker_post);
    realm.define_method(n, "workerClose", 0, worker_close);
    realm.define_method(n, "importScripts", 0, import_scripts);
    realm.define_method(n, "workerInfo", 0, worker_info);
}

/// Call the realm's registered JS hook `name` with `args` (logged errors).
fn call_hook(realm: &mut Realm, name: &str, args: &[Value]) {
    let Some(f) = state().borrow().protos.get(name).copied() else { return };
    if let Err(e) = realm.call(Value::Object(f), Value::Undefined, args) {
        crate::host::report_error(realm, &e, name);
    }
    realm.run_jobs();
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn error_message(message: &str, url: &str) -> String {
    format!("{{\"t\":\"error\",\"message\":{},\"filename\":{}}}", json_str(message), json_str(url))
}

/// A worker that could not be started (its script failed to load, parse or
/// link): its creator gets a plain `error` event, not an `ErrorEvent`.
fn load_failure_message(message: &str, url: &str) -> String {
    format!("{{\"t\":\"error\",\"plain\":true,\"message\":{},\"filename\":{}}}", json_str(message), json_str(url))
}

/// The part of a shared worker's key that names it (`url\nname`); the rest,
/// after `\u{1}`, is its options (type, credentials, extended lifetime).
fn shared_name(key: &str) -> &str {
    key.split('\u{1}').next().unwrap_or(key)
}
fn shared_options(key: &str) -> &str {
    key.split_once('\u{1}').map_or("", |(_, o)| o)
}

/// How long the collector may work for a worker between two of its tasks.
const WORKER_GC_SLICE_MS: u64 = 4;
/// The most the collector works for a worker's heap in one go (the longest pause it adds).
const WORKER_GC_MAX_SLICE_MS: u64 = 8;

impl ScriptHost {
    /// Create the realm of a worker whose script is at `url`.
    pub(crate) fn new_worker(env: &mut dyn HostEnv, name: &str, shared: bool, id: u32) -> ScriptHost {
        ScriptHost::new_inner(env, Some((name.to_string(), shared, id)), None)
    }

    /// Collector work for this worker's heap between two of its tasks. The
    /// worker's tasks run from the page thread with nothing of the worker on
    /// the stack, so this is the one point where a worker can always collect,
    /// whatever its code was running under (a native that is not `gc_safe`
    /// blocks the collector for as long as it runs, see `Realm::maybe_gc`).
    /// It paces like a page's idle collection: a cycle starts only once the
    /// heap grew half way to its trigger, and each call works for at most a
    /// few milliseconds (the rest of a cycle is picked up by the next call or
    /// by the worker's own safe points). `Realm::gc_idle` itself refuses to
    /// run with a frame or a native on the worker's stack or the collector
    /// blocked.
    pub(crate) fn gc_between_tasks(&mut self, budget: std::time::Duration) {
        let realm = self.agent.realm_mut();
        // Checked, not assumed: a task that left a frame or a native behind
        // (it should not) is left alone.
        if !realm.frames.is_empty() || realm.native_depth != 0 || realm.gc_block != 0 {
            return;
        }
        realm.gc_idle(std::time::Instant::now() + budget);
        realm.gc_after_task();
    }

    /// A collection cycle of this worker's heap has started and is not over.
    pub(crate) fn gc_cycle_running(&self) -> bool {
        self.agent.realm_mut().heap.phase() != rabbithole_js::heap::GcPhase::Idle
    }

    /// Collector work is left for this worker's heap: a cycle under way, or the
    /// one more cycle that follows a big one (it needs ticks to be offered).
    pub(crate) fn gc_work_pending(&self) -> bool {
        self.agent.realm_mut().gc_idle_slices_work() && (self.gc_cycle_running() || self.agent.realm_mut().gc_followup_pending() || self.agent.realm_mut().exact_cycle_pending())
    }

    /// Idle-time collector work for the workers' heaps (see `Realm::gc_idle`,
    /// which refuses a realm with a frame or a native on its stack); returns
    /// whether collector work remains. Pending cycles and the table trim that
    /// follows one are carried on here when a worker has gone quiet.
    pub fn gc_idle_workers(&mut self, deadline: std::time::Instant) -> bool {
        let mut more = false;
        self.for_each_worker_realm(&mut |_, realm| more |= realm.gc_idle(deadline));
        more
    }

    /// A full collection and table trim of every worker heap that is at
    /// rest (no frame, no native on its stack, collector not blocked), for a
    /// memory trim or report. Returns the objects freed. Object ids do not
    /// move (no compaction pass: see `Page::compact_garbage`).
    pub fn collect_workers(&mut self) -> usize {
        self.collect_workers_in(&mut std::collections::HashSet::new())
    }

    /// [`ScriptHost::collect_workers`], collecting each heap only once however many hosts of a page reach it.
    pub fn collect_workers_in(&mut self, heaps: &mut std::collections::HashSet<usize>) -> usize {
        let mut freed = 0;
        self.for_each_worker_realm(&mut |_, realm| {
            if realm.frames.is_empty() && realm.native_depth == 0 && realm.gc_block == 0 && heaps.insert(&realm.heap as *const _ as usize) {
                freed += realm.gc_and_shrink();
            }
        });
        freed
    }

    /// Call `f` with the id and realm of every dedicated or shared worker
    /// this host runs, nested workers included (their heaps are no page's
    /// realms, so the memory report reaches them through here).
    pub fn for_each_worker_realm(&mut self, f: &mut dyn FnMut(u32, &mut Realm)) {
        for w in self.workers.iter_mut() {
            f(w.id, w.host.realm());
            w.host.for_each_worker_realm(f);
        }
    }

    #[cfg(test)]
    pub(crate) fn last_worker_cluster(&self) -> Option<std::sync::Arc<crate::agent_cluster::AgentCluster>> {
        self.workers.last().map(|w| w.host.state.borrow().agent_cluster.clone())
    }

    /// Start requested workers, deliver messages in both directions and run
    /// the workers' timers. Returns whether anything ran.
    pub fn pump_workers(&mut self, env: &mut dyn HostEnv, now_ms: f64) -> bool {
        let mut ran = false;
        for _round in 0..8 {
            let ops = std::mem::take(&mut self.state.borrow_mut().workers.ops);
            let mut progress = !ops.is_empty();
            for op in ops {
                match op {
                    WorkerOp::Start { id, url, name, shared, module } => self.start_worker(env, id, &url, &name, shared, module),
                    WorkerOp::Send { id, text } => {
                        if let Some(w) = self.workers.iter_mut().find(|w| w.id == id || w.aliases.contains(&id)) {
                            w.inbox.push(text);
                        } else if let Some(pending) = self.pending_workers.iter_mut().find(|w| w.start.id == id || w.start.aliases.contains(&id)) {
                            pending.start.inbox.push(text);
                        }
                    }
                    WorkerOp::Terminate { id } => {
                        self.workers.retain(|w| w.id != id || w.shared.is_some());
                        self.pending_workers.retain(|w| w.start.id != id || w.start.shared.is_some());
                    }
                }
            }
            progress |= self.finish_pending_workers(env);
            // Run each worker: messages in, timers, messages out.
            let mut i = 0;
            while i < self.workers.len() {
                let mut w = self.workers.remove(i);
                let inbox = std::mem::take(&mut w.inbox);
                progress |= !inbox.is_empty();
                let mut ran_task = !inbox.is_empty();
                let mut out = Vec::new();
                let closing;
                {
                    let mut wenv = WorkerEnv { outer: &mut *env, doc: &mut w.doc, url: w.url.clone(), errors: w.errors.clone(), service_worker: None, detached: false };
                    let host = &mut w.host;
                    for text in inbox {
                        host.enter(&mut wenv, |realm| {
                            // Each delivered message is a task of the worker.
                            realm.begin_task();
                            let v = Value::str(&text);
                            call_hook(realm, "__worker_receive", &[v]);
                        });
                    }
                    if host.next_due().map(|d| d <= now_ms).unwrap_or(false) || host.has_worker_work() {
                        let ran = host.run_timers(&mut wenv, now_ms);
                        progress |= ran;
                        ran_task |= ran;
                    }
                    let mut st = host.state.borrow_mut();
                    out.append(&mut st.workers.to_owner);
                    closing = st.workers.closing;
                }
                if !closing {
                    if ran_task {
                        w.host.gc_between_tasks(std::time::Duration::from_millis(WORKER_GC_SLICE_MS));
                        w.gc_last = Some(std::time::Instant::now());
                    } else if w.host.gc_work_pending() {
                        // A cycle that has started goes on from the ordinary tick, not only
                        // from the page's idle time (a busy page has none): a slice of about a
                        // tenth of the time since the last one, between 1 and 8 ms. At most
                        // 8 ms is spent at a time (the longest pause); at 16 ms between ticks
                        // that is a share of about 10 % of the thread while the backlog lasts.
                        let now = std::time::Instant::now();
                        let since = w.gc_last.map_or(std::time::Duration::from_millis(16), |t| now.saturating_duration_since(t));
                        let budget = (since / 9).clamp(std::time::Duration::from_millis(1), std::time::Duration::from_millis(WORKER_GC_MAX_SLICE_MS));
                        w.host.gc_between_tasks(budget);
                        w.gc_last = Some(std::time::Instant::now());
                    }
                }
                for e in w.errors.borrow_mut().drain(..) {
                    // A shared worker's uncaught errors are reported at its
                    // global scope only, never at the SharedWorker objects.
                    if w.shared.is_some() {
                        continue;
                    }
                    let msg = e.strip_prefix("Uncaught ").unwrap_or(&e).to_string();
                    out.push(error_message(&msg, &w.url.to_string()));
                }
                progress |= !out.is_empty();
                let targets: Vec<u32> = std::iter::once(w.id).chain(w.aliases.iter().copied()).collect();
                if !out.is_empty() {
                    self.enter(env, |realm| {
                        for text in &out {
                            // Shared workers address their connections through
                            // ports; plain messages go to the creating object.
                            let id = targets[0];
                            call_hook(realm, "__worker_deliver", &[Value::Number(id as f64), Value::str(text)]);
                        }
                    });
                }
                if closing {
                    continue; // dropped
                }
                self.workers.insert(i, w);
                i += 1;
            }
            ran |= progress;
            if !progress {
                break;
            }
        }
        ran
    }

    fn start_worker(&mut self, env: &mut dyn HostEnv, id: u32, url: &str, name: &str, shared: Option<String>, module: bool) {
        let fail = |host: &mut ScriptHost, env: &mut dyn HostEnv, msg: String| {
            host.enter(env, |realm| call_hook(realm, "__worker_deliver", &[Value::Number(id as f64), Value::str(&load_failure_message(&msg, url))]));
        };
        if let Some(key) = &shared {
            let named = |other: &Option<String>| other.as_deref().is_some_and(|o| shared_name(o) == shared_name(key));
            if let Some(w) = self.workers.iter_mut().find(|w| named(&w.shared)) {
                // Another SharedWorker object for the same worker: it
                // connects through its own port (sent by messaging.js),
                // unless its options differ from the running worker's.
                if shared_options(w.shared.as_deref().unwrap_or("")) != shared_options(key) {
                    fail(self, env, "A shared worker with this name exists with different options".into());
                    return;
                }
                w.aliases.push(id);
                return;
            }
            if let Some(w) = self.pending_workers.iter_mut().find(|w| named(&w.start.shared)) {
                if shared_options(w.start.shared.as_deref().unwrap_or("")) != shared_options(key) {
                    fail(self, env, "A shared worker with this name exists with different options".into());
                    return;
                }
                w.start.aliases.push(id);
                return;
            }
        }
        if self.workers.len() + self.pending_workers.len() >= MAX_WORKERS {
            fail(self, env, "Too many workers".into());
            return;
        }
        let Some(u) = Url::parse_absolute(url) else {
            fail(self, env, format!("Failed to load worker script at '{url}'"));
            return;
        };
        let inline = url.starts_with("blob:") || u.scheme == "data";
        // The creator's origin: an about:srcdoc or about:blank document's
        // is inherited, not its URL's.
        let origin = env.security_origin();
        let creator_origin = env.origin_identity();
        if !inline && u.origin() != origin {
            fail(self, env, format!("Script at '{url}' cannot be accessed from origin '{origin}'"));
            return;
        }
        // Content Security Policy: worker-src (and its fallbacks) of the
        // creator governs the worker script request, data: and blob: URLs
        // included.
        let (creator_csp, blocked) = self.enter(env, |realm| {
            let blocked = crate::csp::blocks(realm, "worker-src", &u, None, None);
            (crate::csp::policies(), blocked)
        });
        if blocked {
            fail(self, env, format!("Refused to load the worker script '{url}' because it violates the Content Security Policy"));
            return;
        }
        let start = WorkerStart { id, shared, aliases: Vec::new(), url: u, name: name.into(), module, inbox: Vec::new(), creator_csp, creator_origin };
        let response = if inline {
            self.enter(env, |_| crate::fetch::do_fetch(url, "GET", &[], &[]))
        } else {
            let destination = if start.shared.is_some() { Destination::SharedWorker } else { Destination::Worker };
            let request = Request::get(start.url.clone())
                .with_dest(destination)
                .with_referer(self.referrer_source(env))
                .with_referrer_policy(self.request_referrer_policy(env))
                .with_mode(RequestMode::SameOrigin, CredentialsMode::SameOrigin);
            match self.enter(env, |_| Ok(crate::service_worker::intercept_fetch(&request))) {
                Ok(Some((reply, cancellation))) => {
                    let fetch = WorkerScriptFetch { reply, cancellation: Some(cancellation) };
                    self.pending_workers.push(PendingWorker { start, fetch, redirects: 0 });
                    return;
                }
                Ok(None) => env.fetch(request),
                Err(error) => Err(error),
            }
        };
        self.finish_worker(env, start, response);
    }

    fn finish_pending_workers(&mut self, env: &mut dyn HostEnv) -> bool {
        let mut progress = false;
        let mut index = 0;
        self.state.borrow_mut().looks.workers.take(env.network_signal().as_ref());
        while let Some(pending) = self.pending_workers.get(index) {
            let response = match pending.fetch.reply.try_recv() {
                Ok(result) => result.and_then(|reply| reply.into_buffered()),
                Err(TryRecvError::Disconnected) => Err("Worker startup response disconnected".into()),
                Err(TryRecvError::Empty) => {
                    index += 1;
                    continue;
                }
            };
            let PendingWorker { mut start, mut fetch, redirects } = self.pending_workers.remove(index);
            drop(fetch.cancellation.take());
            progress = true;
            // A redirect response from a service worker is followed (the next request may be intercepted again).
            let next = match &response {
                Ok(r) if matches!(r.status, 301 | 302 | 303 | 307 | 308) && redirects < 20 => r.header("location").and_then(|location| start.url.join(location.trim())).filter(|u| u.is_http()),
                _ => None,
            };
            if let Some(next) = next {
                // The request's mode is same-origin.
                if next.origin() != start.url.origin() {
                    self.finish_worker(env, start, Err("Cross-origin worker script redirect".into()));
                    continue;
                }
                let destination = if start.shared.is_some() { Destination::SharedWorker } else { Destination::Worker };
                let request = Request::get(next.clone())
                    .with_dest(destination)
                    .with_referer(self.referrer_source(env))
                    .with_referrer_policy(self.request_referrer_policy(env))
                    .with_mode(RequestMode::SameOrigin, CredentialsMode::SameOrigin);
                start.url = next;
                match self.enter(env, |_| Ok(crate::service_worker::intercept_fetch(&request))) {
                    Ok(Some((reply, cancellation))) => {
                        let fetch = WorkerScriptFetch { reply, cancellation: Some(cancellation) };
                        self.pending_workers.insert(index, PendingWorker { start, fetch, redirects: redirects + 1 });
                    }
                    Ok(None) => { let fetched = env.fetch(request); self.finish_worker(env, start, fetched) }
                    Err(error) => self.finish_worker(env, start, Err(error)),
                }
                continue;
            }
            self.finish_worker(env, start, response);
        }
        progress
    }

    fn finish_worker(&mut self, env: &mut dyn HostEnv, start: WorkerStart, response: Result<Response, String>) {
        let WorkerStart { id, shared, aliases, url, name, module, inbox, creator_csp, creator_origin } = start;
        let source_url = url.to_string();
        let response = match response {
            // An HTTP(S) worker script must have a JavaScript MIME type (blob:
            // and data: URLs are exempt).
            Ok(response)
                if response.status < 400
                    && (!response.url.is_http() || response.content_type.is_empty() || crate::node::is_js_mime(&response.content_type))
                    // The worker takes its origin from this URL: it must be
                    // the one that was asked for (blob: and data: URLs aside).
                    && (!response.url.is_http() || response.url.origin() == url.origin()) =>
            {
                response
            }
            _ => {
                let failure = load_failure_message(&format!("Failed to load worker script at '{source_url}'"), &source_url);
                self.enter(env, |realm| {
                    for id in std::iter::once(id).chain(aliases) {
                        call_hook(realm, "__worker_deliver", &[Value::Number(id as f64), Value::str(&failure)]);
                    }
                });
                return;
            }
        };
        let source = utf8_decode(&response.body);
        // The worker's URL is its script's final URL (after redirects),
        // which keeps the request's fragment unless a redirect set one.
        let url = if response.url.is_http() {
            let mut last = response.url.clone();
            if last.fragment.is_none() {
                last.fragment = url.fragment.clone();
            }
            last
        } else {
            url
        };
        // The worker's referrer policy: its response's, or its creator's
        // for local schemes.
        let referrer_policy = if matches!(url.scheme.as_str(), "data" | "blob") {
            self.request_referrer_policy(env)
        } else {
            rabbithole_net::ReferrerPolicy::from_headers(&response.headers).unwrap_or_default()
        };
        let source_url_scheme = url.scheme.clone();
        let errors = Rc::new(RefCell::new(Vec::new()));
        let mut doc = Document::new();
        let loaded;
        let host = {
            let mut wenv = WorkerEnv { outer: &mut *env, doc: &mut doc, url: url.clone(), errors: errors.clone(), service_worker: None, detached: false };
            let mut host = Box::new(ScriptHost::new_worker(&mut wenv, &name, shared.is_some(), id));
            // A dedicated worker is in its owner's agent cluster, whatever
            // its script's URL.
            if shared.is_none() {
                host.state.borrow_mut().agent_cluster = self.state.borrow().agent_cluster.clone();
            }
            let graph_csp = (module && !creator_csp.is_empty()).then(|| creator_csp.clone());
            let graph_checked = graph_csp.is_some();
            host.set_worker_csp(crate::csp::worker_policies(&url, &response.headers, creator_csp));
            host.set_worker_referrer_policy(referrer_policy);
            if graph_checked {
                host.set_worker_graph_csp(graph_csp);
            }
            if module {
                host.state.borrow_mut().workers.module = true;
            }
            // The worker's realm can fetch the blob URLs its creator has made so
            // far (script-sized ones; a later revocation is not seen).
            {
                // A data: worker's origin is opaque: it gets none of them.
                let inherited = (source_url_scheme != "data").then(|| (creator_origin, wenv.origin_identity()));
                let creator = self.state.borrow();
                let mut own = host.state.borrow_mut();
                if let Some((creator_origin, worker_origin)) = inherited {
                    for (url, (bytes, ty, _)) in creator.blob_urls.iter().filter(|(_, entry)| entry.0.len() <= (1 << 20) && entry.2 == creator_origin) {
                        own.blob_urls.entry(url.clone()).or_insert_with(|| (bytes.clone(), ty.clone(), worker_origin.clone()));
                    }
                }
            }
            loaded = host.run_worker_entry(&mut wenv, &source, &source_url, module);
            let graph_violations = if graph_checked { host.set_worker_graph_csp(None) } else { Vec::new() };
            host.run_jobs(&mut wenv);
            (host, graph_violations)
        };
        let (host, graph_violations) = host;
        // The creator's policy refused part of the module graph: its
        // violations are reported to the creator whether or not the worker
        // went on to load.
        if !graph_violations.is_empty() {
            self.enter(env, |realm| {
                for (violation, blocked) in &graph_violations {
                    crate::csp::report_violation(realm, violation, blocked);
                }
            });
        }
        if !loaded {
            // The script did not compile or its module graph did not load:
            // the worker never starts and its creator gets a plain event.
            let failure = load_failure_message(&format!("Failed to load worker script at '{source_url}'"), &source_url);
            self.enter(env, |realm| {
                for id in std::iter::once(id).chain(aliases) {
                    call_hook(realm, "__worker_deliver", &[Value::Number(id as f64), Value::str(&failure)]);
                }
            });
            return;
        }
        self.workers.push(WorkerInstance { id, shared, aliases, url, host, doc, inbox, errors, gc_last: None });
    }

    /// Run a worker's entry script. `false`: it failed to compile or (for a
    /// module) to load its graph; an exception it throws is reported to the
    /// worker's global as usual.
    fn run_worker_entry(&mut self, env: &mut dyn HostEnv, source: &str, url: &str, module: bool) -> bool {
        self.own_realm().begin_task_with(crate::script_budget(source.len()));
        self.enter(env, |realm| {
            if module {
                return crate::modules::run_worker_module(realm, source, url);
            }
            let r = realm.exec_phased(source, url);
            let _error_root = r.as_ref().err().map(|(_, e)| realm.root(e.clone()));
            crate::shadow::flush(realm);
            match r {
                Ok(()) => true,
                Err((true, e)) => {
                    let msg = realm.error_to_string(&e);
                    crate::host::log("error", &format!("Uncaught {msg} ({url})"));
                    false
                }
                Err((false, e)) => {
                    crate::host::report_error(realm, &e, url);
                    true
                }
            }
        })
    }

    /// Workers waiting to start or with messages to deliver.
    pub(crate) fn has_worker_work(&self) -> bool {
        !self.state.borrow().workers.ops.is_empty() || self.workers.iter().any(|w| !w.inbox.is_empty() || w.host.has_worker_work())
    }

    /// Whether a worker waits for the network, or its script does.
    pub(crate) fn workers_wait_for_network(&self) -> bool {
        !self.pending_workers.is_empty() || self.workers.iter().any(|w| w.host.waits_for_network())
    }

    /// Earliest due time of the workers' timers.
    pub(crate) fn workers_next_due(&self) -> Option<f64> {
        let startup_poll = (!self.pending_workers.is_empty() && self.state.borrow().looks.workers.stale()).then(|| self.state.borrow().last_tick + 10.0);
        // A worker collection under way needs ticks to go on (see `pump_workers`).
        let collecting = self.workers.iter().any(|w| w.host.gc_work_pending()).then(|| self.state.borrow().last_tick + 16.0);
        let startup_poll = match (startup_poll, collecting) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.workers.iter().filter_map(|w| w.host.next_due()).fold(startup_poll, |acc, d| Some(acc.map(|a| a.min(d)).unwrap_or(d)))
    }
}

/// `N.workerInfo()` → `{ name, shared, id }` in a worker realm, else null.
fn worker_info(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let info = state().borrow().worker_info.clone();
    let Some((name, shared, id)) = info else { return Ok(Value::Null) };
    let o = realm.new_object();
    realm.set_str(Value::Object(o), "name", Value::str(&name))?;
    realm.set_str(Value::Object(o), "shared", Value::Bool(shared))?;
    realm.set_str(Value::Object(o), "id", Value::Number(id as f64))?;
    let (module, closing) = {
        let st = state();
        let st = st.borrow();
        (st.workers.module, st.workers.closing)
    };
    realm.set_str(Value::Object(o), "module", Value::Bool(module))?;
    realm.set_str(Value::Object(o), "closing", Value::Bool(closing))?;
    Ok(Value::Object(o))
}

#[cfg(test)]
mod client_tests {
    use super::*;
    use crate::tests::MockEnv;
    use rabbithole_net::Initiator;

    /// A `data:` worker's sockets are opaque, and still those of the page
    /// that runs it, also when that page's document URL is `about:srcdoc`.
    #[test]
    fn a_data_workers_sockets_descend_from_the_page_running_it() {
        let parent = Url::parse_absolute("https://example.test/").unwrap();
        let mut outer = MockEnv::new("");
        outer.url = Url::parse_absolute("about:srcdoc").unwrap();
        outer.client = Some(Initiator::Page(parent.clone()));
        let mut doc = rabbithole_html::parse("");
        let url = Url::parse_absolute("data:text/javascript,1").unwrap();
        let mut worker = WorkerEnv { outer: &mut outer, doc: &mut doc, url, errors: Default::default(), service_worker: None, detached: false };
        let socket = Url::parse_absolute("ws://insecure.test/").unwrap();
        assert!(worker.open_websocket(socket.clone(), Vec::new()).is_none());
        assert!(worker.open_event_source(socket, false).is_none());
        drop(worker);
        assert_eq!(outer.opened_for, Some(Initiator::Opaque(Some(parent))));
    }

    /// Nor does a service worker without a fetcher of its own ask as the
    /// document that runs it.
    #[test]
    fn a_service_workers_client_is_its_own_without_a_fetcher() {
        let mut outer = MockEnv::new("");
        outer.url = Url::parse_absolute("https://page.test/").unwrap();
        let mut doc = rabbithole_html::parse("");
        let url = Url::parse_absolute("https://worker.test/sw.js").unwrap();
        let mut worker = WorkerEnv { outer: &mut outer, doc: &mut doc, url: url.clone(), errors: Default::default(), service_worker: None, detached: true };
        let mut request = Request::get(Url::parse_absolute("https://worker.test/data").unwrap());
        assert!(worker.detached(&mut request).is_none());
        assert_eq!(request.client(), &Initiator::of(&url));
        assert!(worker.open_websocket(Url::parse_absolute("wss://worker.test/").unwrap(), Vec::new()).is_none());
        drop(worker);
        assert_eq!(outer.opened_for, Some(Initiator::of(&url)));
    }
}
