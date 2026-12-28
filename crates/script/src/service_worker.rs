//! Service worker registrations and live worker realms, owned by an Engine.
//! Registrations are session-local. Cache Storage data lives in a separate handle.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::{Rc, Weak};

use rabbithole_dom::Document;
use rabbithole_js::{JsResult, Realm, Value, ALL};
use rabbithole_net::{Request, Url};

use crate::cache_storage::{CacheEntry, CacheStorage, CacheStorageLimits, CacheStorageUsage, WriteError};
use crate::env::{with_env, HostEnv};
use crate::host::{arg, arg_str, state};
use crate::workers::WorkerEnv;
use crate::ScriptHost;

#[derive(Clone, Default)]
pub struct ServiceWorkerRegistry(Rc<RefCell<Store>>);

impl std::fmt::Debug for ServiceWorkerRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceWorkerRegistry").finish_non_exhaustive()
    }
}

impl ServiceWorkerRegistry {
    /// Choose the shared data store before this registry acquires clients or
    /// cache identities. The Service Worker registry itself stays local.
    pub fn configure_cache_storage(&self, storage: CacheStorage) -> Result<(), String> {
        let mut store = self.0.borrow_mut();
        if store.cache_storage.same_store(&storage) {
            return Ok(());
        }
        if !store.clients.is_empty() || !store.workers.is_empty() || store.cache_storage.has_cache_ids() {
            return Err("Cannot replace Cache Storage after a registry has clients or cache identities".into());
        }
        store.cache_storage = storage;
        Ok(())
    }

    pub fn cache_storage(&self) -> CacheStorage {
        self.0.borrow().cache_storage.clone()
    }

    pub fn set_cache_storage_limits(&self, limits: CacheStorageLimits) -> Result<(), String> {
        self.cache_storage().set_limits(limits)
    }

    pub fn cache_storage_usage(&self, origin: &Url) -> CacheStorageUsage {
        self.cache_storage().usage(origin)
    }
}

/// A reserved navigation client. The last lease removes an uncommitted client;
/// once a Window realm adopts it, normal ScriptHost teardown owns its lifetime.
#[derive(Clone)]
pub struct ServiceWorkerClient(Rc<ReservedClient>);
struct ReservedClient { registry: Weak<RefCell<Store>>, id: u64 }
impl std::fmt::Debug for ServiceWorkerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_tuple("ServiceWorkerClient").field(&self.0.id).finish() }
}
impl Drop for ReservedClient {
    fn drop(&mut self) {
        let Some(registry) = self.registry.upgrade() else { return };
        let discard = registry.borrow().clients.get(&self.id).is_some_and(|c| !c.execution_ready);
        if discard {
            let mut s = registry.borrow_mut();
            s.clients.remove(&self.id);
            for task in s.fetches.values().filter(|task| task.client == self.id) { task.cancelled.set(true); }
            s.prune_fetches(); s.clear_unregistered();
        }
    }
}
/// A buffered top-level GET navigation response and the client reserved for it.
pub struct ServiceWorkerNavigation { pub response: rabbithole_net::Response, pub client: ServiceWorkerClient }

/// Internal worker environment identity; embedders normally only supply a registry.
#[derive(Clone)]
pub struct ServiceWorkerScope {
    registry: Weak<RefCell<Store>>,
    worker: u64,
}

#[derive(Clone, Default)]
pub(crate) struct Context {
    registry: Weak<RefCell<Store>>,
    client: Option<u64>,
    worker: Option<u64>,
}

#[derive(Default)]
struct Store {
    next: u64,
    /// Polling deadlines follow actual worker polls, not arbitrary Window ticks.
    last_poll: f64,
    /// What the workers' own requests were last seen to have brought.
    look: rabbithole_net::wake::Look,
    clients: BTreeMap<u64, Client>,
    registrations: BTreeMap<u64, Registration>,
    workers: BTreeMap<u64, Worker>,
    runtimes: BTreeMap<u64, Runtime>,
    jobs: VecDeque<Job>,
    fetches: BTreeMap<u64, FetchTask>,
    cache_storage: CacheStorage,
}
/// Cancellation data shared between host bookkeeping only, never JS Values.
#[derive(Default)]
pub(crate) struct FetchCancellation {
    cancelled: std::cell::Cell<bool>,
    reason: RefCell<Option<String>>,
    /// A navigation preload runs in parallel with a possible fallback.
    /// Each network wait needs its own cancellation callback.
    preload: Option<rabbithole_net::CancelToken>,
}
impl Drop for FetchCancellation {
    fn drop(&mut self) {
        if let Some(stop) = &self.preload { stop.cancel_in_background(); }
    }
}
impl FetchCancellation {
    pub(crate) fn get(&self) -> bool { self.cancelled.get() }
    pub(crate) fn set(&self, value: bool) { if value { self.cancel(None); } }
    pub(crate) fn cancel(&self, reason: Option<String>) {
        if !self.cancelled.replace(true) {
            *self.reason.borrow_mut() = reason;
            if let Some(stop) = &self.preload { stop.cancel_in_background(); }
        }
    }
}
struct FetchTask {
    client: u64,
    navigation: bool,
    worker: u64,
    request: Request,
    sender: Option<rabbithole_net::wake::WakeSender<Result<crate::fetch::FetchReply, String>>>,
    cancelled: Rc<FetchCancellation>,
    dispatched: bool,
    abort_notified: bool,
    fallback: bool,
    result: Option<Result<crate::fetch::FetchReply, String>>,
    network: Option<std::sync::mpsc::Receiver<Result<rabbithole_net::Response, String>>>,
    lifetime_done: bool,
    /// The navigation preload request's response, while it is awaited.
    preload: Option<std::sync::mpsc::Receiver<Result<rabbithole_net::Response, String>>>,
    /// The requesting document's fetcher, for a request the worker lets
    /// through. None for a navigation, which its container reports.
    fetcher: Option<rabbithole_net::Fetcher>,
}
struct Client {
    execution_ready: bool,
    url: Url,
    /// "window", "worker" or "sharedworker".
    kind: &'static str,
    /// "top-level", "nested" or "none" (workers).
    frame: &'static str,
    controller: Option<u64>,
    events: Vec<Notice>,
}
struct Registration {
    id: u64,
    module: bool,
    scope: Url,
    script: Url,
    cache: String,
    registered: bool,
    installing: Option<u64>,
    waiting: Option<u64>,
    active: Option<u64>,
    /// Navigation preload: enabled, and the value of its
    /// `Service-Worker-Navigation-Preload` request header.
    preload_enabled: bool,
    preload_header: String,
}
struct Worker {
    registration: u64,
    module: bool,
    /// Extended events (waitUntil) running: a waiting worker does not replace this one meanwhile.
    pending: i64,
    /// The `updateViaCache` mode its imports were fetched with.
    cache: String,
    /// Scripts it pulled in with importScripts and their source, compared by the update check.
    imports: Vec<(String, String)>,
    script: Url,
    source: String,
    state: &'static str,
    skip_waiting: bool,
    event_result: Option<bool>,
    claim: bool,
    /// Serialized messages waiting to be dispatched in the worker realm.
    inbox: Vec<Message>,
}
/// A structured clone (and bridged MessagePort ids) crossing realms as JSON.
struct Message {
    source_kind: &'static str,
    source: u64,
    text: String,
}
struct Runtime {
    /// The client whose register()/update() created this worker: `install` waits until it has seen the result and `updatefound`.
    job_client: Option<u64>,
    host: ScriptHost,
    doc: Document,
    url: Url,
    errors: Rc<RefCell<Vec<String>>>,
    phase: Phase,
}
#[derive(Clone, Copy)]
enum Phase { Install, Installing, Installed, Activate, Activating, Active }
struct Job {
    id: u64,
    client: u64,
    script: Url,
    scope: Url,
    cache: String,
    module: bool,
    /// `registration.update()`: always checks the script; `register()` of an unchanged registration is a no-op.
    update: bool,
}
#[derive(Clone)]
struct Notice {
    kind: &'static str,
    id: u64,
    value: u64,
    name: String,
    message: String,
}
impl Notice {
    fn simple(kind: &'static str, id: u64, value: u64) -> Self {
        Self { kind, id, value, name: String::new(), message: String::new() }
    }
}

impl Store {
    fn id(&mut self) -> u64 { self.next += 1; self.next }
    fn prune_fetches(&mut self) {
        self.fetches.retain(|_, f| retain_fetch(f));
        let obsolete: Vec<u64> = self.runtimes.keys().filter(|id| self.workers[*id].state == "redundant" && !fetch_work(self, **id)).copied().collect();
        for id in obsolete { self.runtimes.remove(&id); }
    }
    fn clear_unregistered(&mut self) {
        let registrations: Vec<u64> = self.registrations.values().filter(|r| {
            !r.registered
                && !self.clients.values().any(|c| c.controller.is_some_and(|id| self.workers[&id].registration == r.id))
                && !self.workers.values().any(|w| w.registration == r.id && matches!(w.state, "parsed" | "installing" | "activating"))
                && !self.fetches.values().any(|f| self.workers[&f.worker].registration == r.id && retain_fetch(f))
        }).map(|r| r.id).collect();
        for registration in registrations {
            let r = self.registrations.get_mut(&registration).unwrap();
            let workers: Vec<u64> = [r.installing.take(), r.waiting.take(), r.active.take()].into_iter().flatten().collect();
            for worker in workers {
                self.set_state(worker, "redundant");
                self.runtimes.remove(&worker);
            }
        }
    }

    fn matching(&self, url: &Url) -> Option<u64> {
        let text = url.without_fragment().to_string();
        self.registrations.values().filter(|r| r.registered && r.scope.origin() == url.origin() && text.starts_with(&r.scope.to_string()))
            .max_by_key(|r| r.scope.to_string().len()).map(|r| r.id)
    }
    fn notify(&mut self, origin: &str, notice: Notice) {
        for c in self.clients.values_mut().filter(|c| c.url.origin() == origin) { c.events.push(notice.clone()); }
    }
    fn set_state(&mut self, id: u64, state: &'static str) {
        if let Some(w) = self.workers.get_mut(&id) {
            w.state = state;
            let origin = w.script.origin();
            self.notify(&origin, Notice::simple("state", id, 0));
        }
    }
}

/// `worker`: `Some(shared)` for dedicated/shared worker realms.
pub(crate) fn new_context(env: &mut dyn HostEnv, worker: Option<bool>) -> (Context, Option<ServiceWorkerRegistry>) {
    if let Some(scope) = env.service_worker_scope() {
        return (Context { registry: scope.registry, client: None, worker: Some(scope.worker) }, None);
    }
    let registry = env.service_worker_registry().unwrap_or_default();
    // A document with an opaque origin is no service worker client.
    if env.opaque_origin() {
        return (Context { registry: Rc::downgrade(&registry.0), client: None, worker: None }, Some(registry));
    }
    let url = env.document_url();
    if let Some(client) = env.service_worker_client() {
        if client.0.registry.upgrade().is_some_and(|s| Rc::ptr_eq(&s, &registry.0)) {
            let adopted = {
                let mut s = registry.0.borrow_mut();
                s.clients.get_mut(&client.0.id).filter(|c| !c.execution_ready && c.url.without_fragment() == url.without_fragment()).map(|c| { c.execution_ready = true; c.url = url.clone(); c.events.retain(|e| e.kind == "message"); client.0.id })
            };
            if let Some(id) = adopted { return (Context { registry: Rc::downgrade(&registry.0), client: Some(id), worker: None }, Some(registry)); }
        }
    }
    let id = {
        let mut s = registry.0.borrow_mut();
        let controller = s.matching(&url).and_then(|id| s.registrations[&id].active).filter(|id| s.workers[id].state == "activated");
        let id = s.id();
        let (kind, frame) = match worker {
            Some(true) => ("sharedworker", "none"),
            Some(false) => ("worker", "none"),
            None if env.frame_parent(env.frame_id()).is_some() => ("window", "nested"),
            None => ("window", "top-level"),
        };
        s.clients.insert(id, Client { execution_ready: true, url, kind, frame, controller, events: Vec::new() });
        id
    };
    (Context { registry: Rc::downgrade(&registry.0), client: Some(id), worker: None }, Some(registry))
}
pub(crate) fn drop_context(context: &Context) {
    if let (Some(id), Some(store)) = (context.client, context.registry.upgrade()) { let mut s = store.borrow_mut(); s.clients.remove(&id); for f in s.fetches.values().filter(|f| f.client == id) { f.cancelled.set(true); } s.prune_fetches(); s.clear_unregistered(); }
}
pub(crate) fn is_worker(context: &Context) -> bool { context.worker.is_some() }
impl ServiceWorkerScope {
    pub(crate) fn registry(&self) -> Option<ServiceWorkerRegistry> { self.registry.upgrade().map(ServiceWorkerRegistry) }
}
/// A service worker realm's imported scripts bypass the HTTP cache when its registration has `updateViaCache: 'none'`.
pub(crate) fn import_cache_mode() -> Option<rabbithole_net::cache::CacheMode> {
    let worker = context().worker?;
    let store = context().registry.upgrade()?;
    let s = store.borrow();
    (s.workers.get(&worker)?.cache == "none").then_some(rabbithole_net::cache::CacheMode::NoCache)
}
/// A service worker realm recorded an imported script (url, source) for the next update check.
pub(crate) fn record_import(url: &str, source: &str) {
    let c = context();
    let (Some(worker), Some(store)) = (c.worker, c.registry.upgrade()) else { return };
    let mut s = store.borrow_mut();
    if let Some(w) = s.workers.get_mut(&worker) { w.imports.push((url.to_string(), source.to_string())); }
}
fn context() -> Context { state().borrow().service_worker.clone() }
fn registry(realm: &mut Realm) -> JsResult<Rc<RefCell<Store>>> {
    context().registry.upgrade().ok_or_else(|| realm.throw_type_error("Service worker environment was discarded"))
}
fn exception(realm: &mut Realm, name: &str, message: &str) -> Value { crate::misc::dom_exception(realm, name, message) }

pub(crate) fn trustworthy(url: &Url) -> bool {
    let host = url.host.trim_end_matches('.');
    let loopback = host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    url.scheme == "https" || (url.scheme == "http" && (host == "localhost" || host.ends_with(".localhost") || loopback))
}
fn validate(realm: &mut Realm, client: &Url, script: &str, scope: &str) -> JsResult<(Url, Url)> {
    let script = Url::parse_absolute(script).ok_or_else(|| realm.throw_type_error("Invalid service worker script URL"))?.without_fragment();
    let scope = Url::parse_absolute(scope).ok_or_else(|| realm.throw_type_error("Invalid service worker scope URL"))?.without_fragment();
    for u in [&script, &scope] {
        if !matches!(u.scheme.as_str(), "http" | "https") { return Err(realm.throw_type_error("Service worker URLs must use HTTP or HTTPS")); }
        let path = u.pathname().to_ascii_lowercase();
        if path.contains("%2f") || path.contains("%5c") { return Err(realm.throw_type_error("Service worker URLs cannot contain encoded path separators")); }
        if u.origin() != client.origin() { return Err(exception(realm, "SecurityError", "Service worker script, scope and client must have the same origin")); }
    }
    if !trustworthy(client) { return Err(exception(realm, "SecurityError", "Service workers require a secure context")); }
    Ok((script, scope))
}

fn register(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let script = arg_str(realm, args, 0)?;
    let scope = arg_str(realm, args, 1)?;
    let cache = arg_str(realm, args, 2)?;
    let module = realm.to_boolean(&arg(args, 4));
    let update = realm.to_boolean(&arg(args, 3));
    if with_env(|env| env.opaque_origin()) {
        return Err(exception(realm, "SecurityError", "Service workers require a non-opaque origin"));
    }
    let c = context();
    let client = c.client.ok_or_else(|| exception(realm, "InvalidStateError", "Only clients can register service workers"))?;
    let store = registry(realm)?;
    let client_url = store.borrow().clients.get(&client).map(|c| c.url.clone()).ok_or_else(|| exception(realm, "InvalidStateError", "Client was discarded"))?;
    let (script, scope) = validate(realm, &client_url, &script, &scope)?;
    let mut s = store.borrow_mut();
    let id = s.id();
    s.jobs.push_back(Job { id, client, script, scope, cache, module, update });
    Ok(Value::Number(id as f64))
}
fn unregister(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = realm.to_number(arg(args, 0))? as u64;
    let origin = with_env(|e| e.document_url().origin());
    let store = registry(realm)?;
    let mut s = store.borrow_mut();
    let removed = match s.registrations.get_mut(&id) {
        Some(r) if r.scope.origin() == origin => std::mem::replace(&mut r.registered, false),
        _ => false,
    };
    s.clear_unregistered();
    Ok(Value::Bool(removed))
}
/// `N.swPending(delta)`: extended events (waitUntil) still running in this worker.
fn pending_events(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let delta = realm.to_number(arg(args, 0))? as i64;
    let store = registry(realm)?;
    if let Some(id) = context().worker {
        if let Some(w) = store.borrow_mut().workers.get_mut(&id) { w.pending = (w.pending + delta).max(0); }
    }
    Ok(Value::Undefined)
}
fn event_done(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let success = realm.to_boolean(&arg(args, 0));
    let c = context();
    let store = registry(realm)?;
    if let Some(id) = c.worker {
        if let Some(w) = store.borrow_mut().workers.get_mut(&id) { w.event_result = Some(success); }
    }
    Ok(Value::Undefined)
}
fn skip_waiting(realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    let store = registry(realm)?;
    if let Some(id) = context().worker { if let Some(w) = store.borrow_mut().workers.get_mut(&id) { w.skip_waiting = true; } }
    Ok(Value::Undefined)
}
fn claim(realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    let id = context().worker.ok_or_else(|| exception(realm, "InvalidStateError", "Not a service worker"))?;
    let store = registry(realm)?;
    let mut s = store.borrow_mut();
    let reg = s.workers.get(&id).map(|w| w.registration).ok_or_else(|| exception(realm, "InvalidStateError", "Worker was discarded"))?;
    if s.registrations[&reg].active != Some(id) { return Err(exception(realm, "InvalidStateError", "The service worker is not active")); }
    s.workers.get_mut(&id).unwrap().claim = true;
    claim_clients(&mut s, id);
    Ok(Value::Undefined)
}
fn claim_clients(s: &mut Store, id: u64) {
    let reg = s.workers[&id].registration;
    let clients: Vec<u64> = s.clients.iter().filter(|(_, c)| c.execution_ready && s.matching(&c.url) == Some(reg) && c.controller != Some(id)).map(|(&id, _)| id).collect();
    for client in clients {
        let c = s.clients.get_mut(&client).unwrap();
        c.controller = Some(id); c.events.push(Notice::simple("controller", id, 0));
    }
}
fn object(realm: &mut Realm, values: &[(&str, Value)]) -> Value {
    let o = realm.new_object(); realm.native_root(Value::Object(o));
    for (name, v) in values { realm.define_property(o, *name, v.clone(), ALL); }
    Value::Object(o)
}
fn id_value(id: Option<u64>) -> Value { id.map(|v| Value::Number(v as f64)).unwrap_or(Value::Null) }
fn snapshot(realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    let store = registry(realm)?;
    let c = context();
    let s = store.borrow();
    let origin = with_env(|e| e.document_url().origin());
    let mut registrations = Vec::new();
    for r in s.registrations.values().filter(|r| r.scope.origin() == origin) {
        registrations.push(object(realm, &[("id", Value::Number(r.id as f64)), ("scope", Value::str(&r.scope.to_string())), ("script", Value::str(&r.script.to_string())), ("cache", Value::str(&r.cache)), ("module", Value::Bool(r.module)), ("registered", Value::Bool(r.registered)), ("installing", id_value(r.installing)), ("waiting", id_value(r.waiting)), ("active", id_value(r.active))]));
    }
    let mut workers = Vec::new();
    for (&id, w) in s.workers.iter().filter(|(_, w)| w.script.origin() == origin) {
        workers.push(object(realm, &[("id", Value::Number(id as f64)), ("registration", Value::Number(w.registration as f64)), ("script", Value::str(&w.script.to_string())), ("state", Value::str(w.state))]));
    }
    let controller = c.client.and_then(|id| s.clients.get(&id)).and_then(|c| c.controller);
    let ready = c.client.and_then(|id| s.clients.get(&id)).and_then(|c| s.matching(&c.url)).filter(|id| s.registrations[id].active.is_some_and(|id| s.workers[&id].state == "activated"));
    let registrations = realm.new_array_value(registrations); realm.native_root(registrations.clone());
    let workers = realm.new_array_value(workers); realm.native_root(workers.clone());
    let worker_reg = c.worker.and_then(|id| s.workers.get(&id)).map(|w| w.registration);
    Ok(object(realm, &[("registrations", registrations), ("workers", workers), ("controller", id_value(controller)), ("ready", id_value(ready)), ("worker", id_value(c.worker)), ("client", id_value(c.client)), ("registration", id_value(worker_reg)), ("module", Value::Bool(c.worker.and_then(|id| s.workers.get(&id)).is_some_and(|w| w.module)))]))
}
fn take_events(realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    let store = registry(realm)?;
    let events = context().client.and_then(|id| store.borrow_mut().clients.get_mut(&id).map(|c| std::mem::take(&mut c.events))).unwrap_or_default();
    let mut out = Vec::new();
    for e in events { out.push(object(realm, &[("kind", Value::str(e.kind)), ("id", Value::Number(e.id as f64)), ("value", Value::Number(e.value as f64)), ("name", Value::str(&e.name)), ("message", Value::str(&e.message))])); }
    Ok(realm.new_array_value(out))
}
pub(crate) fn install_natives(realm: &mut Realm, n: rabbithole_js::ObjectId) {
    realm.define_method(n, "cancelFetch", 2, crate::fetch::cancel_fetch);
    realm.define_method(n, "swFetchResponse", 3, fetch_response);
    realm.define_method(n, "swFetchFailed", 1, fetch_failed);
    realm.define_method(n, "swRequestSignal", 2, request_signal);
    realm.define_method(n, "swFetchFallback", 1, fetch_fallback);
    realm.define_method(n, "swFetchDone", 1, fetch_done);
    realm.define_method(n, "cacheOperation", 4, cache_operation);
    realm.define_method(n, "storagePersisted", 0, storage_persisted);
    realm.define_method(n, "storageEstimate", 0, storage_estimate);
    realm.define_method(n, "cacheBatchOperation", 7, cache_batch_operation);
    realm.define_method(n, "cacheCapture", 2, crate::fetch::cache_capture);
    realm.define_method(n, "bodyLimit", 1, crate::fetch::body_limit);
    realm.define_method(n, "cacheQuery", 4, cache_query);
    realm.define_method(n, "swRegister", 5, register);
    realm.define_method(n, "swUnregister", 1, unregister);
    realm.define_method(n, "swSnapshot", 0, snapshot);
    realm.define_method(n, "swTakeEvents", 0, take_events);
    realm.define_method(n, "swEventDone", 1, event_done);
    realm.define_method(n, "swPending", 1, pending_events);
    realm.define_method(n, "swClientPending", 1, client_pending);
    realm.define_method(n, "swSkipWaiting", 0, skip_waiting);
    realm.define_method(n, "swClaim", 0, claim);
    realm.define_method(n, "swPostMessage", 3, post_message);
    realm.define_method(n, "swClients", 3, list_clients);
    realm.define_method(n, "swPreload", 3, navigation_preload);
}

/// `N.swPreload(registration, op, value)`: NavigationPreloadManager.
/// `op` "enable" / "disable" (InvalidStateError without an active worker),
/// "header" (set the header value) or "state" (`{enabled, headerValue}`).
fn navigation_preload(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = realm.to_number(arg(args, 0))? as u64;
    let op = arg_str(realm, args, 1)?;
    let value = arg_str(realm, args, 2)?;
    let origin = with_env(|e| e.security_origin());
    let store = registry(realm)?;
    let mut s = store.borrow_mut();
    // Only the registrations of the document's origin are there for it.
    let Some(r) = s.registrations.get_mut(&id).filter(|r| r.scope.origin() == origin) else { return Err(exception(realm, "InvalidStateError", "The registration was unregistered.")) };
    match op.as_str() {
        "enable" | "disable" => {
            if r.active.is_none() {
                return Err(exception(realm, "InvalidStateError", "The registration does not have an active worker."));
            }
            r.preload_enabled = op == "enable";
            Ok(Value::Undefined)
        }
        "header" => {
            // A header value: no leading or trailing whitespace, no NUL,
            // CR or LF.
            if value.trim_matches([' ', '\t']) != value || value.chars().any(|c| matches!(c, '\0' | '\r' | '\n') || c as u32 > 0xff) {
                drop(s);
                return Err(realm.throw_type_error("The header value is invalid."));
            }
            r.preload_header = value;
            Ok(Value::Undefined)
        }
        _ => {
            let (enabled, header) = (r.preload_enabled, r.preload_header.clone());
            drop(s);
            let o = realm.new_object();
            realm.set_str(Value::Object(o), "enabled", Value::Bool(enabled))?;
            realm.set_str(Value::Object(o), "headerValue", Value::str(&header))?;
            Ok(Value::Object(o))
        }
    }
}

/// `N.swPostMessage(kind, id, json)`: queue a serialized message for the
/// service worker `id` (kind "worker", from any same-origin realm) or for
/// the client `id` (kind "client", from a service worker realm). Returns
/// whether it was queued; redundant workers and discarded clients drop it.
fn post_message(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let kind = arg_str(realm, args, 0)?;
    let id = realm.to_number(arg(args, 1))? as u64;
    let text = arg_str(realm, args, 2)?;
    let c = context();
    let (source_kind, source) = match (c.worker, c.client) {
        (Some(w), _) => ("worker", w),
        (None, Some(client)) => ("client", client),
        _ => return Ok(Value::Bool(false)),
    };
    let origin = with_env(|e| e.document_url().origin());
    let store = registry(realm)?;
    let mut s = store.borrow_mut();
    let queued = match kind.as_str() {
        "worker" => match s.workers.get_mut(&id) {
            Some(w) if w.script.origin() == origin && w.state != "redundant" => { w.inbox.push(Message { source_kind, source, text }); true }
            _ => false,
        },
        "client" if source_kind == "worker" => match s.clients.get_mut(&id) {
            Some(client) if client.url.origin() == origin => {
                client.events.push(Notice { kind: "message", id: source, value: 0, name: source_kind.into(), message: text });
                true
            }
            _ => false,
        },
        _ => false,
    };
    Ok(Value::Bool(queued))
}
/// `N.swClientPending(id)`: the record of a client that exists but has no
/// document executing yet (a navigation's resulting client), else null.
fn client_pending(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let wanted = arg_str(realm, args, 0)?;
    let worker = context().worker.ok_or_else(|| exception(realm, "InvalidStateError", "Not a service worker"))?;
    let store = registry(realm)?;
    let row = {
        let s = store.borrow();
        let origin = s.workers.get(&worker).map(|w| w.script.origin()).unwrap_or_default();
        s.clients.iter().find(|(id, c)| id.to_string() == wanted && !c.execution_ready && c.url.origin() == origin).map(|(&id, c)| (id, c.url.to_string(), c.kind, c.frame))
    };
    let Some((id, url, kind, frame)) = row else { return Ok(Value::Null) };
    Ok(object(realm, &[("id", Value::str(&id.to_string())), ("url", Value::str(&url)), ("type", Value::str(kind)), ("frameType", Value::str(frame))]))
}
/// `N.swClients(type, includeUncontrolled, id)` in a service worker realm:
/// same-origin execution-ready clients as `{id, url, type, frameType}`.
/// A non-empty `id` selects that client whatever its type or controller.
fn list_clients(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let ty = arg_str(realm, args, 0)?;
    let uncontrolled = realm.to_boolean(&arg(args, 1));
    let wanted = arg_str(realm, args, 2)?;
    let worker = context().worker.ok_or_else(|| exception(realm, "InvalidStateError", "Not a service worker"))?;
    let store = registry(realm)?;
    let rows: Vec<(u64, String, &'static str, &'static str)> = {
        let s = store.borrow();
        let origin = s.workers.get(&worker).map(|w| w.script.origin()).unwrap_or_default();
        s.clients.iter().filter(|(id, c)| {
            c.execution_ready && c.url.origin() == origin && if wanted.is_empty() {
                (ty == "all" || ty == c.kind) && (uncontrolled || c.controller == Some(worker))
            } else { id.to_string() == wanted }
        }).map(|(&id, c)| (id, c.url.to_string(), c.kind, c.frame)).collect()
    };
    let mut out = Vec::new();
    for (id, url, kind, frame) in rows {
        out.push(object(realm, &[("id", Value::str(&id.to_string())), ("url", Value::str(&url)), ("type", Value::str(kind)), ("frameType", Value::str(frame))]));
    }
    Ok(realm.new_array_value(out))
}
/// Dispatch queued messages in a worker realm, one task each.
fn deliver_messages(registry: &ServiceWorkerRegistry, worker: u64, runtime: &mut Runtime, env: &mut dyn HostEnv) -> bool {
    let inbox = match registry.0.borrow_mut().workers.get_mut(&worker) {
        Some(w) if w.state != "redundant" => std::mem::take(&mut w.inbox),
        Some(w) => { w.inbox.clear(); return false; }
        None => return false,
    };
    if inbox.is_empty() { return false; }
    let mut wenv = WorkerEnv { outer: env, doc: &mut runtime.doc, url: runtime.url.clone(), errors: runtime.errors.clone(), service_worker: None, detached: true };
    for message in inbox {
        runtime.host.enter(&mut wenv, |realm| {
            realm.begin_task();
            let hook = state().borrow().protos.get("__sw_message").copied();
            if let Some(hook) = hook {
                let args = [Value::str(&message.text), Value::str(message.source_kind), Value::Number(message.source as f64)];
                if let Err(e) = realm.call(Value::Object(hook), Value::Undefined, &args) { crate::host::report_error(realm, &e, "service worker message event"); }
                realm.run_jobs();
            }
        });
    }
    true
}

/// Only controlled window clients are intercepted. Worker-initiated fetches
/// deliberately bypass the registry, including fetch(event.request).
pub(crate) fn intercept_fetch(request: &Request) -> Option<(std::sync::mpsc::Receiver<Result<crate::fetch::FetchReply, String>>, Rc<FetchCancellation>)> {
    let c = context();
    if c.worker.is_some() || !request.url.is_http() { return None; }
    let registry = c.registry.upgrade()?;
    let mut request = request.clone();
    let fetcher = with_env(|env| env.request_fetcher(&mut request));
    let mut s = registry.borrow_mut();
    let client = c.client?;
    // A worker script request is controlled by the registration whose scope matches its URL, not by its creator.
    let worker = if matches!(request.dest, rabbithole_net::Destination::Worker | rabbithole_net::Destination::SharedWorker) {
        let registration = s.matching(&request.url)?;
        s.registrations[&registration].active?
    } else {
        s.clients.get(&client)?.controller?
    };
    if !matches!(s.workers.get(&worker)?.state, "activating" | "activated") { return None; }
    let id = s.id(); let (tx, rx) = rabbithole_net::wake::wake_channel(with_env(|env| env.network_signal()).as_ref());
    let token = Rc::new(FetchCancellation::default());
    // Fetch adds a default Accept header before a service worker sees the request.
    if !request.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("accept")) { request.headers.push(("accept".into(), "*/*".into())); }
    s.fetches.insert(id, FetchTask { client, navigation: false, worker, request, sender: Some(tx), cancelled: token.clone(), dispatched: false, abort_notified: false, fallback: false, result: None, network: None, lifetime_done: false, preload: None, fetcher });
    Some((rx, token))
}
/// A synchronous fetch (importScripts, synchronous XHR, module imports) through the controlling worker: runs the
/// worker's realm until it answers. `None` when no worker controls the request.
pub(crate) fn intercept_blocking(request: &Request) -> Option<Result<crate::fetch::FetchReply, String>> {
    let (rx, token) = intercept_fetch(request)?;
    let registry = ServiceWorkerRegistry(context().registry.upgrade()?);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let signal = with_env(|env| env.network_signal());
    loop {
        let seen = signal.as_ref().map(|s| s.arrivals());
        match rx.try_recv() {
            Ok(result) => return Some(result),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => return Some(Err("Service worker response disconnected".into())),
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        if std::time::Instant::now() >= deadline {
            token.cancel(Some("Service worker did not respond".into()));
            return Some(Err("Service worker did not respond".into()));
        }
        let now = with_env(|env| { let now = env.now_ms(); pump_runtimes(&registry, env, now); env.now_ms() });
        registry.rest(signal.as_ref().zip(seen), now, deadline, std::time::Duration::from_millis(1));
    }
}
fn fetch_identity(realm: &mut Realm, args: &[Value]) -> JsResult<(Rc<RefCell<Store>>, u64)> {
    let id = realm.to_number(arg(args, 0))? as u64;
    let store = registry(realm)?;
    let allowed = store.borrow().fetches.get(&id).is_some_and(|f| Some(f.worker) == context().worker);
    if !allowed { return Err(realm.throw_type_error("Fetch event has expired")); }
    Ok((store, id))
}
fn fetch_response(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let (store, id) = fetch_identity(realm, args)?;
    if store.borrow().fetches[&id].cancelled.get() { return Err(exception(realm, "AbortError", "Fetch response is no longer consumed")); }
    let request = store.borrow().fetches[&id].request.clone();
    let value = arg(args, 1); let o = value.as_object().filter(|o| realm.obj(*o).class_name() == Some("Response")).ok_or_else(|| realm.throw_type_error("respondWith requires a Response"))?;
    realm.native_root(value.clone());
    // Everything about the response comes from its internal slots.
    let crate::fetch::ResponseRecord { url, status, status_text, ty, redirected, mut headers } =
        crate::fetch::response_record(realm, &value).ok_or_else(|| realm.throw_type_error("respondWith requires a Response"))?;
    let status = f64::from(status);
    if (!(200.0..600.0).contains(&status) && !(status == 0.0 && matches!(ty.as_str(), "opaque" | "opaqueredirect"))) || ty == "error" || (ty == "cors" && request.mode == Some(rabbithole_net::RequestMode::SameOrigin)) || (ty == "opaque" && request.mode != Some(rabbithole_net::RequestMode::NoCors)) || (ty == "opaqueredirect" && request.redirect != rabbithole_net::RedirectMode::Manual) {
        return Err(realm.throw_type_error("Invalid service worker response type or status"));
    }
    if redirected && request.redirect != rabbithole_net::RedirectMode::Follow {
        return Err(realm.throw_type_error("A redirected response cannot answer a request whose redirect mode is not follow"));
    }
    let made_here = url.is_empty();
    // A response the worker made itself has no URL: the request's is used.
    let url = if url.is_empty() { request.url.clone() } else { Url::parse_absolute(&url).ok_or_else(|| realm.throw_type_error("Invalid response URL"))? };
    headers.retain(|(name, _)| !matches!(name.to_ascii_lowercase().as_str(), "set-cookie" | "set-cookie2"));
    // A generated redirect response (basic type, redirect status and a Location) is a redirect for the page's request.
    let (mut ty, mut status) = (ty, status);
    if ty == "basic" && request.mode != Some(rabbithole_net::RequestMode::Navigate) && matches!(status as u16, 301 | 302 | 303 | 307 | 308) && headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("location")) {
        match request.redirect {
            rabbithole_net::RedirectMode::Error => return Err(realm.throw_type_error("A redirect response cannot answer a request whose redirect mode is error")),
            rabbithole_net::RedirectMode::Manual => { ty = "opaqueredirect".into(); status = 0.0; headers.clear(); }
            rabbithole_net::RedirectMode::Follow => {}
        }
    }
    let keep_body = !matches!(ty.as_str(), "opaque" | "opaqueredirect");
    let (mut body, reply_body) = crate::fetch::take_body_for_reply(realm, &Value::Object(o), keep_body)?;
    // The bytes of a body over the worker's own stream.
    let own = arg(args, 2);
    if keep_body && made_here && !own.is_undefined() && !crate::fetch::has_native_body(realm, o) {
        body = crate::fetch::buffer_source_bytes(realm, &own, "Failed to read the response body")?;
    }
    let content_type = headers.iter().find(|(k, _)| k == "content-type").map(|(_,v)| v.clone()).unwrap_or_default();
    let (content_type, charset) = rabbithole_net::parse_content_type(&content_type);
    let opaque_url = crate::fetch::opaque_response_url(realm, o);
    let reply = crate::fetch::FetchReply { response: rabbithole_net::Response { url, opaque: ty == "opaque", status: status as u16, content_type, charset, headers, body, status_text: None, from: crate::fetch::response_from(realm, o) }, status_text, response_type: if ty == "default" { "basic".into() } else { ty }, redirected, intercepted: true, opaque_url, body: reply_body };
    if let Some(f) = store.borrow_mut().fetches.get_mut(&id) { f.result = Some(Ok(reply)); }
    Ok(Value::Undefined)
}
fn fetch_failed(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    if let Ok((store, id)) = fetch_identity(realm, args) { let mut s = store.borrow_mut(); let task = s.fetches.get_mut(&id).unwrap(); if !task.cancelled.get() { task.result = Some(Err("Service worker respondWith rejected or returned an invalid response".into())); } }
    Ok(Value::Undefined)
}
fn request_signal(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    if let (Some(request), Some(signal)) = (args.first().and_then(Value::as_object), args.get(1)) {
        if realm.obj(request).class_name() == Some("Request") { crate::fetch::set_request_slot(realm, request, "signal", signal.clone()); }
    }
    Ok(Value::Undefined)
}
fn fetch_fallback(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let (store, id) = fetch_identity(realm, args)?;
    store.borrow_mut().fetches.get_mut(&id).unwrap().fallback = true;
    Ok(Value::Undefined)
}
fn fetch_done(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    if let Ok((store, id)) = fetch_identity(realm, args) { store.borrow_mut().fetches.get_mut(&id).unwrap().lifetime_done = true; }
    Ok(Value::Undefined)
}
// Cancellation ends delivery, not ExtendableEvent's explicit lifetime. In
// particular an old redundant worker still owns its outstanding waitUntil work.
fn retain_fetch(task: &FetchTask) -> bool { !task.cancelled.get() || (task.dispatched && (!task.abort_notified || !task.lifetime_done)) }
fn fetch_work(s: &Store, worker: u64) -> bool { s.fetches.values().any(|f| f.worker == worker && retain_fetch(f)) }
fn worker_fetch_hook(runtime: &mut Runtime, env: &mut dyn HostEnv, name: &str, args: &[Value]) {
    let mut wenv = WorkerEnv { outer: env, doc: &mut runtime.doc, url: runtime.url.clone(), errors: runtime.errors.clone(), service_worker: None, detached: true };
    runtime.host.enter(&mut wenv, |realm| {
        realm.begin_task();
        let hook = state().borrow().protos.get(name).copied();
        if let Some(hook) = hook {
            if let Err(error) = realm.call(Value::Object(hook), Value::Undefined, args) { crate::host::report_error(realm, &error, "service worker fetch notification"); }
            realm.run_jobs();
        }
    });
}
fn pump_fetches(registry: &ServiceWorkerRegistry, worker: u64, runtime: &mut Runtime, env: &mut dyn HostEnv) {
    if !matches!(runtime.phase, Phase::Active) { return; }
    // Signal abort in the worker realm before retiring its request bookkeeping.
    let aborted: Vec<(u64, String)> = registry.0.borrow().fetches.iter().filter(|(_, f)| f.worker == worker && f.cancelled.get() && f.dispatched && !f.abort_notified).map(|(&id, f)| (id, f.cancelled.reason.borrow().clone().unwrap_or_default())).collect();
    for (id, reason) in aborted {
        worker_fetch_hook(runtime, env, "__sw_fetch_abort", &[Value::Number(id as f64), Value::str(&reason)]);
        if let Some(f) = registry.0.borrow_mut().fetches.get_mut(&id) { f.abort_notified = true; }
    }
    registry.0.borrow_mut().fetches.retain(|_, f| retain_fetch(f));
    let ids: Vec<u64> = registry.0.borrow().fetches.iter().filter(|(_, f)| f.worker == worker && !f.dispatched).map(|(&id, _)| id).collect();
    for id in ids {
        let (req, client, navigation, has_preload) = {
            let mut s = registry.0.borrow_mut();
            let f = s.fetches.get_mut(&id).unwrap(); f.dispatched = true;
            (f.request.clone(), f.client, f.navigation, f.preload.is_some())
        };
        let mut wenv = WorkerEnv { outer: env, doc: &mut runtime.doc, url: runtime.url.clone(), errors: runtime.errors.clone(), service_worker: None, detached: true };
        runtime.host.enter(&mut wenv, |realm| {
            realm.begin_task();
            // This entry originates in Rust rather than a native call scope.
            // Release temporary request roots after the dispatch checkpoint.
            let root_mark = realm.native_roots.len();
            let request = if navigation { crate::fetch::make_navigation_request(realm, &req) } else { crate::fetch::make_network_request(realm, &req) };
            realm.native_root(request.clone());
            let o = request.as_object().unwrap();
            let mode = match req.mode { Some(rabbithole_net::RequestMode::Navigate) => "navigate", Some(rabbithole_net::RequestMode::NoCors) => "no-cors", Some(rabbithole_net::RequestMode::SameOrigin) => "same-origin", _ => "cors" };
            let credentials = match req.credentials { rabbithole_net::CredentialsMode::Omit => "omit", rabbithole_net::CredentialsMode::Include => "include", _ => "same-origin" };
            let redirect = match req.redirect { rabbithole_net::RedirectMode::Manual => "manual", rabbithole_net::RedirectMode::Error => "error", _ => "follow" };
            for (name, value) in [("mode", mode), ("credentials", credentials), ("redirect", redirect), ("destination", req.dest.as_str())] { crate::fetch::set_request_slot(realm, o, name, Value::str(value)); }
            let client_id = client.to_string();
            let hook = state().borrow().protos.get("__sw_fetch").copied();
            if let Some(hook) = hook {
                if let Err(e) = realm.call(Value::Object(hook), Value::Undefined, &[Value::Number(id as f64), request, Value::str(if navigation { "" } else { &client_id }), Value::str(if navigation { &client_id } else { "" }), Value::Bool(has_preload)]) {
                    crate::host::report_error(realm, &e, "service worker fetch event");
                    if let Some(f) = registry.0.borrow_mut().fetches.get_mut(&id) { f.result = Some(Err("Service worker fetch dispatch failed".into())); f.lifetime_done = true; }
                }
                realm.run_jobs();
            }
            realm.native_roots.truncate(root_mark);
        });
    }
    // Navigation preload responses that arrived: resolve preloadResponse.
    let ready: Vec<(u64, Result<rabbithole_net::Response, String>)> = {
        let mut s = registry.0.borrow_mut();
        s.fetches.iter_mut().filter(|(_, f)| f.worker == worker && f.dispatched).filter_map(|(&id, f)| {
            let result = match f.preload.as_ref()?.try_recv() {
                Ok(result) => result.map(|mut response| {
                    // The loader's note, not a header of the server's.
                    response.headers.retain(|(name, _)| name != rabbithole_net::SENT_REFERRER);
                    response
                }),
                Err(std::sync::mpsc::TryRecvError::Empty) => return None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Err("Navigation preload failed".into()),
            };
            f.preload = None;
            Some((id, result))
        }).collect()
    };
    for (id, result) in ready {
        let mut wenv = WorkerEnv { outer: env, doc: &mut runtime.doc, url: runtime.url.clone(), errors: runtime.errors.clone(), service_worker: None, detached: true };
        runtime.host.enter(&mut wenv, |realm| {
            realm.begin_task();
            let root_mark = realm.native_roots.len();
            let response = match result {
                Ok(r) => crate::fetch::make_network_response(realm, &r),
                Err(_) => Value::Null,
            };
            realm.native_root(response.clone());
            let hook = state().borrow().protos.get("__sw_preload").copied();
            if let Some(hook) = hook {
                if let Err(e) = realm.call(Value::Object(hook), Value::Undefined, &[Value::Number(id as f64), response]) {
                    crate::host::report_error(realm, &e, "service worker navigation preload");
                }
                realm.run_jobs();
            }
            realm.native_roots.truncate(root_mark);
        });
    }
    let ids: Vec<u64> = registry.0.borrow().fetches.iter().filter(|(_, f)| f.worker == worker).map(|(&id, _)| id).collect();
    for id in ids {
        let mut task = registry.0.borrow_mut().fetches.remove(&id).unwrap();
        if task.cancelled.get() {
            // Drop the client channel, abandoned response bytes and network
            // receiver immediately. Keep only event lifetime bookkeeping.
            task.sender = None; task.network = None; task.result = None; task.fallback = false;
            task.request.body = None; task.request.headers.clear(); task.cancelled.reason.borrow_mut().take();
            if !task.lifetime_done { registry.0.borrow_mut().fetches.insert(id, task); }
            else { worker_fetch_hook(runtime, env, "__sw_fetch_complete", &[Value::Number(id as f64)]); }
            continue;
        }
        if task.fallback && task.result.is_none() && task.network.is_none() {
            task.fallback = false;
            // An imported script the worker leaves alone is an element load
            // again (see `fetch_imported_script`).
            if task.request.dest == rabbithole_net::Destination::Script && task.request.mode == Some(rabbithole_net::RequestMode::NoCors) {
                task.request.mode = None;
            }
            // The request stays its document's, whichever one is running.
            let own = task.fetcher.take().or_else(|| if task.navigation { env.detached_fetcher() } else { None });
            if let Some(fetcher) = own {
                let (tx, rx) = rabbithole_net::wake::wake_channel(fetcher.signal.as_ref());
                let mut request = task.request.clone();
                request.main_navigation = task.navigation;
                std::thread::spawn(move || { let _ = tx.send(fetcher.request(&request).map_err(|e| e.to_string())); });
                task.network = Some(rx);
            }
            else if let Some(rx) = env.fetch_background(task.request.clone()) { task.network = Some(rx); }
            else { task.result = Some(env.fetch(task.request.clone()).map(crate::fetch::FetchReply::from)); }
        }
        if let Some(rx) = &task.network {
            match rx.try_recv() {
                Ok(r) => { task.result = Some(r.map(crate::fetch::FetchReply::from)); task.network = None; }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => { task.result = Some(Err("Network fallback disconnected".into())); task.network = None; }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(result) = task.result.take() { if let Some(sender) = task.sender.take() { if sender.send(result).is_err() { task.cancelled.set(true); } } }
        if !task.cancelled.get() && !(task.sender.is_none() && task.lifetime_done) { registry.0.borrow_mut().fetches.insert(id, task); }
        else { worker_fetch_hook(runtime, env, "__sw_fetch_complete", &[Value::Number(id as f64)]); }
    }
}

fn cache_write_error(realm: &mut Realm, error: WriteError) -> Value {
    match error {
        WriteError::Identity => realm.throw_type_error("Invalid cache storage identity"),
        WriteError::Quota => exception(realm, "QuotaExceededError", "Cache Storage data budget exceeded"),
        WriteError::Storage(_) => exception(realm, "UnknownError", "Cache Storage data could not be saved"),
    }
}

fn cache_for(realm: &mut Realm) -> JsResult<(CacheStorage, String)> {
    let url = with_env(|env| env.document_url());
    if !trustworthy(&url) || with_env(|env| env.opaque_origin()) {
        return Err(exception(realm, "SecurityError", "Cache Storage requires a secure, non-opaque origin"));
    }
    let registry = registry(realm)?;
    let storage = registry.borrow().cache_storage.clone();
    Ok((storage, url.origin()))
}

fn cache_batch_strings(realm: &mut Realm, value: Value) -> JsResult<Vec<String>> {
    let length = realm.get_str(value.clone(), "length")?;
    realm.native_root(length.clone());
    let length = realm.to_length(length)?;
    if length > 65_536 { return Err(exception(realm, "QuotaExceededError", "Cache Storage batch is too large")); }
    let mut values = Vec::with_capacity(length);
    for index in 0..length {
        let item = realm.get_str(value.clone(), &index.to_string())?;
        realm.native_root(item.clone()); values.push(item);
    }
    values.into_iter().map(|value| realm.to_rust_string(value)).collect()
}
/// The response record stored in `meta`.
fn cache_record(meta: &str) -> Option<crate::fetch::ResponseRecord> {
    let meta: serde_json::Value = serde_json::from_str(meta).ok()?;
    let response = meta.get("response")?;
    let text = |name: &str| response.get(name).and_then(|v| v.as_str()).map(str::to_string);
    Some(crate::fetch::ResponseRecord {
        url: text("url")?,
        status: response.get("status")?.as_u64()?.try_into().ok()?,
        status_text: text("statusText")?,
        ty: text("type")?,
        redirected: response.get("redirected")?.as_bool()?,
        headers: serde_json::from_value(response.get("headers")?.clone()).ok()?,
    })
}

/// `(id, removals, keys, urls, metas, captures, revision)`: commit the batch
/// if the caller still has the current metadata revision. Bodies and response
/// metadata come from the captures, never from the description in `metas`.
fn cache_batch_operation(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = realm.to_number(arg(args, 0))? as u64;
    let removals = cache_batch_strings(realm, arg(args, 1))?;
    let keys = cache_batch_strings(realm, arg(args, 2))?;
    let urls = cache_batch_strings(realm, arg(args, 3))?;
    let mut metas = cache_batch_strings(realm, arg(args, 4))?;
    if keys.len() != metas.len() || keys.len() != urls.len() || keys.iter().collect::<std::collections::BTreeSet<_>>().len() != keys.len() { return Err(realm.throw_type_error("Invalid Cache Storage batch")); }
    let revision = realm.to_number(arg(args, 6))? as u64;
    let captures = arg(args, 5);
    let mut bodies = Vec::with_capacity(keys.len());
    for (index, meta) in metas.iter_mut().enumerate() {
        let item = realm.get_str(captures.clone(), &index.to_string())?;
        let capture = item.as_object().and_then(|o| realm.host_data::<crate::fetch::CacheCapture>(o));
        let Some(capture) = capture else { return Err(realm.throw_type_error("Invalid Cache Storage batch")) };
        bodies.push(capture.body.clone());
        *meta = crate::cache_storage::encode_meta(meta, &capture.record).ok_or_else(|| realm.throw_type_error("Invalid Cache Storage batch"))?;
    }
    let (store, origin) = cache_for(realm)?;
    let puts = keys.into_iter().zip(urls).zip(metas).zip(bodies).map(|(((key, url), meta), body)| CacheEntry { key, url, meta, body: body.into() }).collect();
    store.replace(id, &origin, revision, &removals, puts).map(Value::Bool).map_err(|error| cache_write_error(realm, error))
}

/// `(id, url, ignoreSearch, bodies)`: a snapshot of metadata and, when
/// requested, the paired response bytes. No JS objects cross threads.
fn cache_query(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = realm.to_number(arg(args, 0))? as u64;
    let query = arg_str(realm, args, 1)?;
    let ignore_search = realm.to_boolean(&arg(args, 2));
    let bodies = realm.to_boolean(&arg(args, 3));
    let (store, origin) = cache_for(realm)?;
    let (revision, rows) = store.query(id, &origin, &query, ignore_search, bodies).map_err(|error| cache_write_error(realm, error))?;
    let root_mark = realm.native_roots.len();
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        // With the bytes comes the Response itself, built here so that its
        // slots hold the stored record.
        let response = match row.body {
            Some(bytes) => {
                let record = cache_record(&row.meta).ok_or_else(|| exception(realm, "UnknownError", "Cache Storage data is damaged"))?;
                crate::fetch::make_recorded_response(realm, record, bytes.to_vec())
            }
            None => Value::Undefined,
        };
        realm.native_root(response.clone());
        let entry = object(realm, &[("key", Value::str(&row.key)), ("meta", Value::str(&row.meta)), ("response", response)]);
        realm.native_root(entry.clone());
        entries.push(entry);
    }
    let entries = realm.new_array_value(entries);
    realm.native_root(entries.clone());
    let snapshot = object(realm, &[("revision", Value::Number(revision as f64)), ("entries", entries)]);
    realm.native_roots.truncate(root_mark);
    Ok(snapshot)
}

/// A durable Cache Storage file does not grant persistent storage to the
/// origin's entire storage bucket.
fn storage_persisted(realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    let url = with_env(|env| env.document_url());
    if !trustworthy(&url) { return Err(realm.throw_type_error("Storage is unavailable for this origin")); }
    registry(realm)?;
    Ok(Value::Bool(false))
}

fn storage_estimate(realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    let url = with_env(|env| env.document_url());
    if !trustworthy(&url) || with_env(|env| env.opaque_origin()) { return Err(realm.throw_type_error("Storage is unavailable for this origin")); }
    let origin = url.origin();
    let (local_usage, local_quota, indexed_db, workers) = with_env(|env| {
        let (usage, quota) = env.local_storage_estimate(&origin);
        (usage, quota, env.indexed_db_registry(), env.service_worker_registry())
    });
    let (indexed_db_usage, indexed_db_quota) = indexed_db.map_or((0, 0), |registry| {
        (registry.usage(&origin), registry.quota())
    });
    let (cache_usage, cache_quota) = workers.map_or((0, 0), |registry| {
        let cache = registry.cache_storage();
        let (usage, quota) = cache.estimate(&origin);
        (usage.origin_bytes, quota)
    });
    let details = object(realm, &[
        ("localStorage", Value::Number(local_usage as f64)),
        ("indexedDB", Value::Number(indexed_db_usage as f64)),
        ("caches", Value::Number(cache_usage as f64)),
    ]);
    let usage = local_usage.saturating_add(indexed_db_usage).saturating_add(cache_usage);
    let quota = local_quota.saturating_add(indexed_db_quota).saturating_add(cache_quota);
    Ok(object(realm, &[("usage", Value::Number(usage as f64)), ("quota", Value::Number(quota as f64)), ("usageDetails", details)]))
}

fn cache_operation(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let op = arg_str(realm, args, 0)?;
    let key = arg_str(realm, args, 2)?;
    let (store, origin) = cache_for(realm)?;
    match op.as_str() {
        "names" => {
            let names = store.names(&origin).map_err(|error| cache_write_error(realm, error))?;
            Ok(realm.new_array_value(names.iter().map(|name| Value::str(name)).collect()))
        }
        "find" => {
            let found = store.find(&origin, &key).map_err(|error| cache_write_error(realm, error))?;
            Ok(found.map(|id| Value::Number(id as f64)).unwrap_or(Value::Undefined))
        }
        "open" => store.open_cache(origin, key).map(|id| Value::Number(id as f64)).map_err(|error| cache_write_error(realm, error)),
        "delete" => store.delete_cache(&origin, &key).map(Value::Bool).map_err(|error| cache_write_error(realm, error)),
        _ => Err(realm.throw_type_error("Unknown cache operation")),
    }
}

fn reject_job(s: &mut Store, job: &Job, name: &str, message: &str) {
    if let Some(c) = s.clients.get_mut(&job.client) {
        c.events.push(Notice { kind: "reject", id: job.id, value: 0, name: name.into(), message: message.into() });
    }
}
fn resolve_job(s: &mut Store, job: &Job, registration: u64) {
    if let Some(c) = s.clients.get_mut(&job.client) { c.events.push(Notice::simple("resolve", job.id, registration)); }
}
fn notify(host: &mut ScriptHost, env: &mut dyn HostEnv) {
    host.enter(env, |realm| {
        for name in ["__sw_notify", "__sw_notify_events"] {
            let hook = state().borrow().protos.get(name).copied();
            if let Some(f) = hook {
                if let Err(e) = realm.call(Value::Object(f), Value::Undefined, &[]) { crate::host::report_error(realm, &e, "service worker notification"); }
                realm.run_jobs();
            }
        }
    });
}
fn process_job(registry: &ServiceWorkerRegistry, env: &mut dyn HostEnv, job: Job) {
    let existing = {
        let s = registry.0.borrow();
        s.registrations.values().find(|r| r.registered && r.scope == job.scope).map(|r| r.id)
    };
    if let Some(id) = existing {
        let mut s = registry.0.borrow_mut();
        let r = &s.registrations[&id];
        if r.installing.is_some() { s.jobs.push_back(job); return; }
        // Register of the newest worker's script, type and update mode changes nothing.
        let newest = r.waiting.or(r.active);
        if !job.update && newest.is_some_and(|w| s.workers[&w].script == job.script && s.workers[&w].module == job.module) && r.cache == job.cache {
            resolve_job(&mut s, &job, id); return;
        }
    }
    let mut req = Request::get(job.script.clone());
    req.follow_redirects = false;
    req.dest = rabbithole_net::Destination::Script;
    // The registering client's request (the script's own URL once it is gone).
    let client = registry.0.borrow().clients.get(&job.client).map_or_else(|| job.script.clone(), |c| c.url.clone());
    req = req.with_referer(client);
    req.headers.push(("Service-Worker".into(), "script".into()));
    if job.cache != "all" { req.cache = rabbithole_net::cache::CacheMode::NoCache; }
    let response = match crate::workers::detached_request(env, req) {
        Ok(r) if (200..300).contains(&r.status) && r.url.without_fragment() == job.script => r,
        _ => { reject_job(&mut registry.0.borrow_mut(), &job, "TypeError", "Service worker script could not be fetched (redirects are not allowed)"); return; }
    };
    if !crate::node::is_js_mime(&response.content_type) {
        reject_job(&mut registry.0.borrow_mut(), &job, "SecurityError", "Service worker script must have a JavaScript MIME type"); return;
    }
    let max_scope = match response.header("service-worker-allowed") {
        Some(value) => job.script.join(value),
        None => job.script.join("./"),
    };
    let valid_scope = max_scope.is_some_and(|max| max.origin() == job.script.origin() && job.scope.pathname().starts_with(&max.pathname()));
    if !valid_scope {
        reject_job(&mut registry.0.borrow_mut(), &job, "SecurityError", "Service worker scope exceeds the script's allowed scope"); return;
    }
    let source = rabbithole_net::decode_text(&response.body, Some("utf-8"));
    let registration = {
        let mut s = registry.0.borrow_mut();
        if let Some(id) = existing {
            let r = &s.registrations[&id];
            let newest = r.waiting.or(r.active);
            let same_main = newest.is_some_and(|id| s.workers[&id].script == job.script && s.workers[&id].source == source && s.workers[&id].module == job.module);
            let imports = newest.map(|id| s.workers[&id].imports.clone()).unwrap_or_default();
            drop(s);
            // An update is also due when an imported script changed (failed or missing imports count as unchanged).
            let imports_changed = same_main && imports.iter().any(|(url, old)| {
                let Some(url) = Url::parse_absolute(url) else { return false };
                // Requested by the worker, as `importScripts` does.
                let mut req = Request::get(url).with_referer(job.script.clone());
                req.dest = rabbithole_net::Destination::Script;
                if job.cache == "none" { req.cache = rabbithole_net::cache::CacheMode::NoCache; }
                matches!(crate::workers::detached_request(env, req), Ok(r) if (200..300).contains(&r.status) && rabbithole_net::decode_text(&r.body, r.charset.as_deref()) != *old)
            });
            let mut s = registry.0.borrow_mut();
            if same_main && !imports_changed {
                s.registrations.get_mut(&id).unwrap().cache = job.cache.clone();
                resolve_job(&mut s, &job, id); return;
            }
            id
        } else {
            let id = s.id();
            s.registrations.insert(id, Registration { id, module: job.module, scope: job.scope.clone(), script: job.script.clone(), cache: job.cache.clone(), registered: true, installing: None, waiting: None, active: None, preload_enabled: false, preload_header: "true".into() });
            id
        }
    };
    let worker = {
        let mut s = registry.0.borrow_mut(); let id = s.id();
        s.workers.insert(id, Worker { registration, module: job.module, pending: 0, cache: job.cache.clone(), imports: Vec::new(), script: job.script.clone(), source: source.clone(), state: "parsed", skip_waiting: false, event_result: None, claim: false, inbox: Vec::new() });
        id
    };
    let mut doc = Document::new();
    let errors = Rc::new(RefCell::new(Vec::new()));
    let scope = ServiceWorkerScope { registry: Rc::downgrade(&registry.0), worker };
    let mut wenv = WorkerEnv { outer: env, doc: &mut doc, url: job.script.clone(), errors: errors.clone(), service_worker: Some(scope), detached: true };
    let mut host = ScriptHost::new_worker(&mut wenv, "", false, worker as u32);
    let started = if job.module { host.run_external_module(&mut wenv, &source, &job.script.to_string()) } else { host.run_script(&mut wenv, &source, &job.script.to_string(), false) };
    if let Err(message) = started {
        let mut s = registry.0.borrow_mut(); s.set_state(worker, "redundant");
        if s.registrations[&registration].active.is_none() && s.registrations[&registration].waiting.is_none() { s.registrations.get_mut(&registration).unwrap().registered = false; }
        reject_job(&mut s, &job, "TypeError", &message); return;
    }
    host.run_jobs(&mut wenv);
    let mut s = registry.0.borrow_mut();
    let r = s.registrations.get_mut(&registration).unwrap();
    r.installing = Some(worker); r.script = job.script.clone(); r.cache = job.cache.clone(); r.module = job.module;
    s.set_state(worker, "installing");
    s.runtimes.insert(worker, Runtime { job_client: Some(job.client), host, doc, url: job.script.clone(), errors, phase: Phase::Install });
    resolve_job(&mut s, &job, registration);
    s.notify(&job.script.origin(), Notice::simple("updatefound", registration, 0));
}
fn dispatch(runtime: &mut Runtime, env: &mut dyn HostEnv, kind: &str) {
    let mut wenv = WorkerEnv { outer: env, doc: &mut runtime.doc, url: runtime.url.clone(), errors: runtime.errors.clone(), service_worker: None, detached: true };
    runtime.host.enter(&mut wenv, |realm| {
        realm.begin_task();
        let hook = state().borrow().protos.get("__sw_dispatch").copied();
        if let Some(f) = hook {
            if let Err(e) = realm.call(Value::Object(f), Value::Undefined, &[Value::str(kind)]) { crate::host::report_error(realm, &e, "service worker event"); }
            realm.run_jobs();
        }
    });
}
fn advance(registry: &ServiceWorkerRegistry, env: &mut dyn HostEnv, id: u64, runtime: &mut Runtime, now: f64) -> bool {
    if runtime.host.next_due().is_some_and(|due| due <= now) {
        let mut wenv = WorkerEnv { outer: env, doc: &mut runtime.doc, url: runtime.url.clone(), errors: runtime.errors.clone(), service_worker: None, detached: true };
        runtime.host.run_timers(&mut wenv, now);
        runtime.host.run_jobs(&mut wenv);
    }
    match runtime.phase {
        Phase::Install => {
            // The registering page observes `installing` and `updatefound` before the install event runs.
            let unseen = runtime.job_client.is_some_and(|client| registry.0.borrow().clients.get(&client).is_some_and(|c| c.events.iter().any(|e| matches!(e.kind, "resolve" | "updatefound"))));
            if unseen { return true; }
            dispatch(runtime, env, "install"); runtime.phase = Phase::Installing;
        }
        Phase::Installing => {
            let mut s = registry.0.borrow_mut();
            if let Some(ok) = s.workers.get_mut(&id).and_then(|w| w.event_result.take()) {
                let registration = s.workers[&id].registration;
                s.registrations.get_mut(&registration).unwrap().installing = None;
                if !ok {
                    s.set_state(id, "redundant");
                    if s.registrations[&registration].active.is_none() && s.registrations[&registration].waiting.is_none() { s.registrations.get_mut(&registration).unwrap().registered = false; }
                    return false;
                }
                if let Some(old) = s.registrations[&registration].waiting { s.set_state(old, "redundant"); }
                s.registrations.get_mut(&registration).unwrap().waiting = Some(id);
                s.set_state(id, "installed"); runtime.phase = Phase::Installed;
            }
        }
        Phase::Installed => {
            let mut s = registry.0.borrow_mut();
            let registration = s.workers[&id].registration;
            let old = s.registrations[&registration].active;
            let has_clients = old.is_some_and(|old| s.clients.values().any(|c| c.controller == Some(old)));
            let busy = old.is_some_and(|old| s.workers[&old].pending > 0 || fetch_work(&s, old));
            if !busy && (!has_clients || s.workers[&id].skip_waiting) {
                if let Some(old) = old {
                    s.set_state(old, "redundant");
                    for c in s.clients.values_mut().filter(|c| c.controller == Some(old)) {
                        c.controller = Some(id); c.events.push(Notice::simple("controller", id, 0));
                    }
                }
                let r = s.registrations.get_mut(&registration).unwrap(); r.waiting = None; r.active = Some(id);
                s.set_state(id, "activating"); runtime.phase = Phase::Activate;
            }
        }
        Phase::Activate => { dispatch(runtime, env, "activate"); runtime.phase = Phase::Activating; }
        Phase::Activating => {
            let mut s = registry.0.borrow_mut();
            // Activation waits for settlement; unlike installation, a rejected
            // lifetime promise does not roll back an active registration.
            if s.workers.get_mut(&id).and_then(|w| w.event_result.take()).is_some() {
                s.set_state(id, "activated"); runtime.phase = Phase::Active;
                let origin = s.workers[&id].script.origin(); s.notify(&origin, Notice::simple("ready", id, 0));
            }
        }
        Phase::Active => {}
    }
    true
}

fn pump_runtimes(registry: &ServiceWorkerRegistry, env: &mut dyn HostEnv, now: f64) -> bool {
    let mut ran = false;
    {
        let mut s = registry.0.borrow_mut();
        s.prune_fetches();
        s.look.take(env.network_signal().as_ref());
    }
        let ids: Vec<u64> = registry.0.borrow().runtimes.keys().copied().collect();
        for id in ids {
            let runtime = registry.0.borrow_mut().runtimes.remove(&id);
            let Some(mut runtime) = runtime else { continue };
            if registry.0.borrow().workers[&id].state == "redundant" && !fetch_work(&registry.0.borrow(), id) { continue; }

            ran |= !matches!(runtime.phase, Phase::Active);
            let keep = advance(registry, env, id, &mut runtime, now);
            ran |= deliver_messages(registry, id, &mut runtime, env);
            pump_fetches(registry, id, &mut runtime, env);
            if keep && (registry.0.borrow().workers[&id].state != "redundant" || fetch_work(&registry.0.borrow(), id)) { registry.0.borrow_mut().runtimes.insert(id, runtime); }
        }
        { let mut s = registry.0.borrow_mut(); s.last_poll = now; s.clear_unregistered(); }
        ran
}
impl ServiceWorkerRegistry {
    /// The scope check is side-effect free. Installing/waiting workers do not
    /// become navigation controllers until normal lifecycle activation occurs.
    pub fn controls_navigation(&self, url: &Url) -> bool {
        let s = self.0.borrow();
        url.is_http() && s.matching(url).and_then(|id| s.registrations[&id].active).is_some_and(|id| matches!(s.workers[&id].state, "activating" | "activated"))
    }

    /// Start a controlled top-level GET without blocking the owning realm thread.
    pub fn begin_navigation(&self, request: Request, timeout: std::time::Duration) -> Result<Option<ServiceWorkerNavigationHandle>, String> {
        if request.method != "GET" || request.body.is_some() || !self.controls_navigation(&request.url) { return Ok(None); }
        let deadline = std::time::Instant::now().checked_add(timeout).ok_or("Invalid navigation timeout")?;
        let client = {
            let mut s = self.0.borrow_mut(); let id = s.id();
            let frame = if matches!(request.dest, rabbithole_net::Destination::Frame | rabbithole_net::Destination::IFrame) { "nested" } else { "top-level" };
            s.clients.insert(id, Client { execution_ready: false, url: request.url.clone(), kind: "window", frame, controller: None, events: Vec::new() });
            ServiceWorkerClient(Rc::new(ReservedClient { registry: Rc::downgrade(&self.0), id }))
        };
        Ok(Some(ServiceWorkerNavigationHandle { registry: self.clone(), client: Some(client), target: request.url.clone(), request, deadline, pending: None, redirects: 0, complete: false, look: Default::default(), app_links: false }))
    }

    /// Synchronous embedding convenience using the same incremental runner.
    pub fn navigate(&self, env: &mut dyn HostEnv, url: Url, timeout: std::time::Duration) -> Result<Option<ServiceWorkerNavigation>, String> {
        let Some(mut navigation) = self.begin_navigation(Request::get(url).from_client(rabbithole_net::Initiator::Browser), timeout)? else { return Ok(None) };
        let signal = env.network_signal();
        loop {
            let seen = signal.as_ref().map(|s| s.arrivals());
            match navigation.poll(env) {
                std::task::Poll::Ready(result) => return result.map(Some),
                // (A redirect was taken: the next request is not made yet.)
                std::task::Poll::Pending if navigation.pending.is_none() => {}
                std::task::Poll::Pending => self.rest(signal.as_ref().zip(seen), env.now_ms(), navigation.deadline, std::time::Duration::from_millis(2)),
            }
        }
    }

    /// Between two looks of a caller that blocks: sleep until a result
    /// arrives, a worker has something to do or `deadline`. `step` without
    /// a signal.
    fn rest(&self, signal: Option<(&rabbithole_net::wake::NetworkSignal, u64)>, now: f64, deadline: std::time::Instant, step: std::time::Duration) {
        let Some((signal, seen)) = signal else { return std::thread::sleep(step) };
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let limit = match self.0.borrow().due() {
            // (Never at once: a worker in a phase of its life is due all the time.)
            Some(due) => std::time::Duration::from_secs_f64((due - now).max(0.0) / 1000.0).clamp(step, left.max(step)),
            None => left,
        };
        signal.wait(seen, Some(limit));
    }

    /// Whether a worker waits for an answer or an event that is still handled.
    pub(crate) fn waits_for_network(&self) -> bool {
        let s = self.0.borrow();
        !s.fetches.is_empty() || s.runtimes.values().any(|r| r.host.waits_for_network())
    }

}

/// Owned response channels and a local reserved-client lease, never JS Values.
/// Drop cancels delivery; dispatched ExtendableEvents keep their explicit lifetime.
pub struct ServiceWorkerNavigationHandle {
    registry: ServiceWorkerRegistry,
    client: Option<ServiceWorkerClient>,
    target: Url,
    request: Request,
    deadline: std::time::Instant,
    pending: Option<NavigationPending>,
    redirects: u8,
    complete: bool,
    look: rabbithole_net::wake::Look,
    /// The embedder takes a redirect to another program (see `redirected`).
    pub app_links: bool,
}
enum NavigationPending {
    Worker(std::sync::mpsc::Receiver<Result<crate::fetch::FetchReply, String>>, Rc<FetchCancellation>),
    Network(std::sync::mpsc::Receiver<Result<rabbithole_net::Response, String>>),
}
impl Drop for ServiceWorkerNavigationHandle {
    fn drop(&mut self) {
        if let Some(NavigationPending::Worker(_, token)) = &self.pending { token.set(true); }
    }
}
impl ServiceWorkerNavigationHandle {
    fn finish(&mut self, result: Result<rabbithole_net::Response, String>) -> std::task::Poll<Result<ServiceWorkerNavigation, String>> {
        self.complete = true;
        if result.is_err() {
            if let Some(NavigationPending::Worker(_, token)) = &self.pending { token.set(true); }
            self.pending = None; self.client = None;
        }
        std::task::Poll::Ready(result.map(|response| ServiceWorkerNavigation { response, client: self.client.take().unwrap() }))
    }
    /// Where a redirect sends the navigation, before anything is asked of it:
    /// an embedder that keeps sites apart may take over here.
    pub fn redirected(&self) -> Option<(&Url, rabbithole_net::ReferrerPolicy)> {
        (self.redirects > 0 && self.pending.is_none() && !self.complete).then_some((&self.target, self.request.referrer_policy))
    }
    /// When `poll` should be called next, on the clock `now` (ms) is read from.
    pub fn next_due(&self, now: f64) -> f64 {
        let s = self.registry.0.borrow();
        let limit = now + self.deadline.saturating_duration_since(std::time::Instant::now()).as_secs_f64() * 1000.0;
        if self.pending.is_none() || self.complete { return 0.0; }
        // Its answer may be there; answers that come in bursts wait 10 ms.
        let answer = self.look.stale().then_some(s.last_poll + 10.0);
        // (A worker in a phase of its life is due all the time.)
        let worker = s.due().map(|due| due.max(s.last_poll + 10.0));
        answer.into_iter().chain(worker).fold(limit, f64::min)
    }
    /// Poll on the thread that owns the Engine and service-worker realms.
    pub fn poll(&mut self, env: &mut dyn HostEnv) -> std::task::Poll<Result<ServiceWorkerNavigation, String>> {
        self.look.take(env.network_signal().as_ref());
        if self.complete { return std::task::Poll::Ready(Err("Navigation already completed".into())); }
        if std::time::Instant::now() >= self.deadline {
            let result = self.finish(Err("Service worker navigation timed out".into()));
            let now = env.now_ms(); pump_runtimes(&self.registry, env, now);
            return result;
        }
        if self.pending.is_none() {
            let client = self.client.as_ref().unwrap().0.id;
            let (worker, preload_header) = {
                let mut s = self.registry.0.borrow_mut();
                let registration = s.matching(&self.target);
                let worker = registration.and_then(|id| s.registrations[&id].active).filter(|id| matches!(s.workers[id].state, "activating" | "activated"));
                let preload = registration.map(|id| &s.registrations[&id]).filter(|r| r.preload_enabled).map(|r| r.preload_header.clone());
                let reserved = s.clients.get_mut(&client).unwrap(); reserved.url = self.target.clone(); reserved.controller = worker;
                (worker, preload)
            };
            // Main fetch applies referrer policy before exposing the Request
            // to a worker. Discarded path/query cannot reappear after cloning,
            // changing policy or redirecting back to the initiating origin.
            self.request.referer = self.request.referer.as_ref().and_then(|url| rabbithole_net::cors::referrer_for(url, &self.target, self.request.referrer_policy)).and_then(|url| Url::parse_absolute(&url));
            let mut request = self.request.clone(); request.url = self.target.without_fragment();
            if !request.dest.is_navigation() {
                request.dest = rabbithole_net::Destination::Document;
            }
            request.mode = Some(rabbithole_net::RequestMode::Navigate);
            if !request.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("accept")) { request.headers.push(("accept".into(), "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".into())); }
            request.credentials = rabbithole_net::CredentialsMode::Include;
            request.redirect = rabbithole_net::RedirectMode::Manual;
            request.follow_redirects = false;
            // (Only what nobody but the document reads: see the fallback.)
            request.main_navigation = false;
            self.pending = if let Some(worker) = worker {
                // Navigation preload: the same request, fetched in parallel
                // with the fetch event (GET navigations only).
                let mut cancellation = FetchCancellation::default();
                let preload = preload_header.filter(|_| request.method == "GET").and_then(|value| {
                    let mut preload = request.clone();
                    cancellation.preload = Some(rabbithole_net::CancelToken::new());
                    preload.cancel = cancellation.preload.clone();
                    preload.headers.push(("Service-Worker-Navigation-Preload".into(), value.into()));
                    start_preload(env, preload)
                });
                let (tx, rx) = rabbithole_net::wake::wake_channel(env.network_signal().as_ref());
                let token = Rc::new(cancellation);
                let mut s = self.registry.0.borrow_mut(); let id = s.id();
                // The worker sees the navigation URL with its fragment, as the request URL keeps it.
                let mut request = request; request.url = self.target.clone();
                s.fetches.insert(id, FetchTask { client, navigation: true, worker, request, sender: Some(tx), cancelled: token.clone(), dispatched: false, abort_notified: false, fallback: false, result: None, network: None, lifetime_done: false, preload, fetcher: None });
                Some(NavigationPending::Worker(rx, token))
            } else {
                request.main_navigation = true;
                match env.fetch_background(request) {
                    Some(rx) => Some(NavigationPending::Network(rx)),
                    None => return self.finish(Err("Navigation requires asynchronous network support".into())),
                }
            };
        }
        let now = env.now_ms(); pump_runtimes(&self.registry, env, now);
        if std::time::Instant::now() >= self.deadline {
            let result = self.finish(Err("Service worker navigation timed out".into()));
            let now = env.now_ms(); pump_runtimes(&self.registry, env, now);
            return result;
        }
        let result = match self.pending.as_ref().unwrap() {
            NavigationPending::Worker(rx, _) => rx.try_recv().map(|r| r.and_then(|r| r.into_buffered())),
            NavigationPending::Network(rx) => rx.try_recv(),
        };
        let mut response = match result {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => return self.finish(Err(error)),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => return self.finish(Err("Service worker navigation disconnected".into())),
            Err(std::sync::mpsc::TryRecvError::Empty) => return std::task::Poll::Pending,
        };
        // A consumed response does not abort the event's independent waitUntil.
        self.pending = None;
        if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            if let Some(location) = response.header("location") {
                if self.redirects == 20 { return self.finish(Err("Too many service worker navigation redirects".into())); }
                let Some(mut next) = self.target.join(location.trim()).filter(|u| u.is_http() || self.app_links && u.leaves_browser()) else { return self.finish(Err("Invalid service worker navigation redirect".into())) };
                if next.fragment.is_none() { next.fragment = self.target.fragment.clone(); }
                if next.origin() != self.target.origin() { self.request.headers.retain(|(name,_)| !name.eq_ignore_ascii_case("authorization")); }
                if let Some(refused) = self.request.form_action.as_ref().and_then(|form| form.refuses(&next)) {
                    return self.finish(Err(refused.to_string()));
                }
                // Where the server that redirects is; the worker's own script
                // speaks for a redirect it made or kept. (A renderer process
                // knows neither: there the browser judges.)
                let from = response.from.or_else(|| env.detached_fetcher()?.local_network.map(|network| network.worker_space(&self.target.origin())));
                self.request.follow_known_redirect(&next, from.unwrap_or(rabbithole_net::local_network::AddressSpace::Public));
                if let Some(policy) = rabbithole_net::ReferrerPolicy::from_headers(&response.headers) { self.request.referrer_policy = policy; }
                self.target = next; self.redirects += 1;
                return std::task::Poll::Pending;
            }
        }
        if response.status == 0 { return self.finish(Err("Invalid opaque navigation response".into())); }
        response.url = self.target.clone();
        self.finish(Ok(response))
    }
}

/// Fetch a navigation preload request in the background. preloadResponse
/// settles with the response headers: a body that fails part way (broken
/// chunked encoding) keeps what was received.
fn start_preload(env: &mut dyn HostEnv, request: Request) -> Option<std::sync::mpsc::Receiver<Result<rabbithole_net::Response, String>>> {
    let Some(fetcher) = env.media_fetcher() else { return env.fetch_background(request) };
    let (tx, rx) = rabbithole_net::wake::wake_channel(fetcher.signal.as_ref());
    std::thread::spawn(move || {
        let result = fetcher.request_stream(&request).map_err(|e| e.to_string()).map(|mut s| {
            let mut body = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s.reader, &mut body);
            rabbithole_net::Response { url: s.url, opaque: false, status: s.status, content_type: s.content_type, charset: s.charset, body, headers: s.headers, status_text: s.status_text, from: s.from }
        });
        let _ = tx.send(result);
    });
    Some(rx)
}

impl ScriptHost {
    pub(crate) fn pump_service_workers(&mut self, env: &mut dyn HostEnv, now: f64) -> bool {
        if self.service_workers_due().is_none_or(|due| due > now) { return false; }
        let Some(registry) = self.service_workers.clone() else { return false };
        let mut ran = false;
        registry.0.borrow_mut().prune_fetches();
        let job = registry.0.borrow_mut().jobs.pop_front();
        if let Some(job) = job { process_job(&registry, env, job); ran = true; }
        // Publish register() while installing, before firing install: callers
        // can observe the actual state changes, rather than a synthetic result.
        notify(self, env);
        ran |= pump_runtimes(&registry, env, now);
        notify(self, env);
        ran
    }
    pub(crate) fn service_workers_due(&self) -> Option<f64> {
        let registry = self.service_workers.as_ref()?;
        let s = registry.0.borrow();
        let c = context_of(self);
        if !s.jobs.is_empty() || c.client.is_some_and(|id| s.clients.get(&id).is_some_and(|c| !c.events.is_empty())) { return Some(0.0); }
        s.due()
    }
}
impl Store {
    /// When a worker or one of its fetch events has something to do.
    fn due(&self) -> Option<f64> {
        let s = self;
        if s.fetches.values().any(|f| (f.cancelled.get() && !f.abort_notified) || (!f.dispatched && matches!(s.workers[&f.worker].state, "activated" | "redundant")) || f.result.is_some() || f.fallback) { return Some(0.0); }
        if s.runtimes.keys().any(|id| !s.workers[id].inbox.is_empty()) { return Some(0.0); }
        let mut due: Option<f64> = if s.look.stale() && s.fetches.values().any(|f| f.network.is_some() || (f.dispatched && f.preload.is_some())) { Some(s.last_poll + 10.0) } else { None };
        for (&id, r) in &s.runtimes {
            let immediate = match r.phase {
                Phase::Install | Phase::Activate => true,
                Phase::Installing | Phase::Activating => s.workers[&id].event_result.is_some(),
                Phase::Installed => {
                    let reg = &s.registrations[&s.workers[&id].registration];
                    reg.active.is_none_or(|old| s.workers[&old].pending == 0 && !fetch_work(&s, old) && (s.workers[&id].skip_waiting || !s.clients.values().any(|c| c.controller == Some(old))))
                }
                Phase::Active => false,
            };
            let d = if immediate { Some(0.0) } else { r.host.next_due() };
            if let Some(d) = d { due = Some(due.map(|old| old.min(d)).unwrap_or(d)); }
        }
        due
    }
}
fn context_of(host: &ScriptHost) -> Context { host.state.borrow().service_worker.clone() }
