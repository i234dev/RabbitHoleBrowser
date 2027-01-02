//! Nested browsing contexts (iframes) from the point of view of one realm.
//!
//! Every frame has its own realm; the engine keeps the frame tree and
//! routes messages. Here: `window.parent` / `top` / `length` / `frames[i]`,
//! `iframe.contentWindow`, and cross-realm `postMessage` (structured clone
//! through a serialized form), written mostly in `frames.js`.

use crate::env::with_env;
use crate::host::{arg, root_value, state};
use rabbithole_js::{JsResult, ObjectId, PropertyKey, Realm, Root, Value, V};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

/// The last committed document of an observed browsing context. The
/// observing WindowProxy owns this binding; the frame tree only updates it.
#[derive(Debug)]
pub struct FrameProxyDocument {
    frame: u64,
    origin: Option<String>,
    document: RefCell<FrameProxyDocumentState>,
    attached: Cell<bool>,
    live_proxy_roots: RefCell<Vec<Weak<RefCell<Option<Root>>>>>,
    shared_observers: RefCell<Vec<Weak<SharedProxyDocumentObserver>>>,
}

#[derive(Debug)]
enum FrameProxyDocumentState {
    AwaitingDocument,
    Inaccessible,
    Committed(crate::FrameDocument),
    Shared { identity: rabbithole_dom::DocumentWeak, serial: Option<u64> },
}

struct FrameProxyDocumentToken {
    binding: Rc<FrameProxyDocument>,
    shared: Option<Rc<SharedProxyDocumentObserver>>,
}

/// Updates the JS edge owned by an observing proxy's private token.
/// The frame's binding keeps this observer weak, and the observer keeps
/// its agent weak. Only the reachable proxy retains the document.
struct SharedProxyDocumentObserver {
    agent: Weak<crate::agent::AgentCell>,
    token: ObjectId,
    slot: PropertyKey,
    realm_slot: PropertyKey,
}

#[derive(Clone, Copy)]
struct SharedDocumentObjects {
    document: ObjectId,
    realm_anchor: ObjectId,
}

impl SharedProxyDocumentObserver {
    fn update(&self, document: Option<(*const Realm, SharedDocumentObjects)>) {
        let Some(agent) = self.agent.upgrade().map(crate::agent::Agent) else { return };
        let agent_ptr = agent.realm_ptr();
        let realm = agent.realm_mut();
        if realm.heap.try_get_cached(self.token).is_none() {
            return;
        }
        let Some(token) = realm.host_data::<FrameProxyDocumentToken>(self.token) else { return };
        if !token.shared.as_ref().is_some_and(|observer| std::ptr::eq(observer.as_ref(), self)) {
            return;
        }
        self.store(realm, document.filter(|(owner, _)| *owner == agent_ptr).map(|(_, objects)| objects));
    }

    fn store(&self, realm: &mut Realm, objects: Option<SharedDocumentObjects>) {
        let (document, anchor) = objects.map_or((Value::Null, Value::Null), |objects| {
            (Value::Object(objects.document), Value::Object(objects.realm_anchor))
        });
        realm.define_property(self.token, self.slot.clone(), document, 0);
        // A retained document can have a user-modified prototype. An
        // intrinsic native keeps its weak realm alive independently.
        realm.define_property(self.token, self.realm_slot.clone(), anchor, 0);
    }
}

impl FrameProxyDocument {
    pub fn new(frame: u64, origin: Option<String>) -> Self {
        Self {
            frame,
            origin,
            document: RefCell::new(FrameProxyDocumentState::AwaitingDocument),
            attached: Cell::new(true),
            live_proxy_roots: RefCell::new(Vec::new()),
            shared_observers: RefCell::new(Vec::new()),
        }
    }

    pub fn awaiting_document(&self) -> bool {
        matches!(*self.document.borrow(), FrameProxyDocumentState::AwaitingDocument)
    }

    pub fn observes(&self, origin: &str) -> bool {
        self.origin.as_deref() == Some(origin)
    }

    pub fn commit(&self, document: Option<crate::FrameDocument>) {
        *self.document.borrow_mut() = match document {
            Some(document) => FrameProxyDocumentState::Committed(document),
            None => FrameProxyDocumentState::Inaccessible,
        };
    }

    /// Publish the new arena before parser scripts can run. Its JS realm
    /// can be installed later, when the engine creates the document host.
    pub fn commit_shared(&self, identity: Option<rabbithole_dom::DocumentWeak>) {
        *self.document.borrow_mut() = match identity {
            Some(identity) => FrameProxyDocumentState::Shared { identity, serial: None },
            None => FrameProxyDocumentState::Inaccessible,
        };
        self.update_shared_observers(None);
    }

    pub fn bind_shared_document(&self, identity: &rabbithole_dom::DocumentWeak, serial: u64, agent: &crate::Agent) {
        let Some(object) = shared_document_object(agent.realm_mut(), serial, false) else { return };
        {
            let mut document = self.document.borrow_mut();
            let FrameProxyDocumentState::Shared { identity: committed, serial: owner } = &mut *document else {
                return;
            };
            if *committed != *identity {
                return;
            }
            *owner = Some(serial);
        }
        self.update_shared_observers(Some((agent.realm_ptr(), object)));
    }

    fn update_shared_observers(&self, document: Option<(*const Realm, SharedDocumentObjects)>) {
        self.shared_observers.borrow_mut().retain(|observer| {
            let Some(observer) = observer.upgrade() else { return false };
            observer.update(document);
            true
        });
    }

    fn shared_serial(&self) -> Option<u64> {
        match &*self.document.borrow() {
            FrameProxyDocumentState::Shared { serial, .. } => *serial,
            _ => None,
        }
    }

    pub fn detach(&self) {
        self.attached.set(false);
        for root in self.live_proxy_roots.borrow_mut().drain(..).filter_map(|root| root.upgrade()) {
            root.borrow_mut().take();
        }
    }

    fn keep_proxy_live(&self, root: Root) -> Option<Rc<RefCell<Option<Root>>>> {
        if !self.attached.get() {
            return None;
        }
        let root = Rc::new(RefCell::new(Some(root)));
        let mut roots = self.live_proxy_roots.borrow_mut();
        roots.retain(|root| root.strong_count() != 0);
        roots.push(Rc::downgrade(&root));
        Some(root)
    }

    fn retired_document(&self, frame: u64, origin: &str) -> Option<crate::FrameDocument> {
        let binding = self.document.borrow();
        let FrameProxyDocumentState::Committed(document) = &*binding else {
            return None;
        };
        (self.frame == frame && self.observes(origin) && document.is_retired()).then(|| document.clone())
    }
}

pub(crate) type BridgeObjectCache = Rc<RefCell<HashMap<u64, CachedBridgeObject>>>;

pub(crate) struct CachedBridgeObject {
    object: ObjectId,
    target: ObjectId,
    marker: ObjectId,
    lifetime: Weak<BridgeObjectLifetime>,
    /// Only the observing HostState owns a live bridged proxy root.
    live_root: Option<Rc<RefCell<Option<Root>>>>,
}

/// A private JS object owns this token. The cache and its entries have
/// no strong edge to the wrapper after its live proxy root is released.
struct BridgeObjectLifetime {
    id: u64,
    cache: Weak<RefCell<HashMap<u64, CachedBridgeObject>>>,
}

impl Drop for BridgeObjectLifetime {
    fn drop(&mut self) {
        if let Some(cache) = self.cache.upgrade() {
            let mut cache = cache.borrow_mut();
            if cache.get(&self.id).is_some_and(|entry| std::ptr::eq(entry.lifetime.as_ptr(), self)) {
                cache.remove(&self.id);
            }
        }
    }
}

pub(crate) fn cached_bridge_object(realm: &mut Realm, cache: &BridgeObjectCache, key: &PropertyKey, id: u64) -> Option<Value> {
    let (object, target, marker) = {
        let cache = cache.borrow();
        let entry = cache.get(&id)?;
        entry.lifetime.upgrade()?;
        (entry.object, entry.target, entry.marker)
    };
    // A GC sweep can empty or recycle the object slot before collecting its marker.
    let actual = realm.heap.try_get_cached(target)?.props.get(key)?.value.as_object()?;
    if actual != marker {
        return None;
    }
    if object != target && !matches!(&realm.heap.try_get_cached(object)?.kind, rabbithole_js::ObjectKind::Proxy { target: t, .. } if *t == target) {
        return None;
    }
    realm.heap.upgrade_weak(object)
}

pub(crate) fn cache_bridge_object(realm: &mut Realm, cache: &BridgeObjectCache, key: PropertyKey, id: u64, object: ObjectId, target: ObjectId) {
    let _root = realm.root_object(object);
    let lifetime = Rc::new(BridgeObjectLifetime { id, cache: Rc::downgrade(cache) });
    let marker = realm.new_object();
    cache.borrow_mut().insert(id, CachedBridgeObject {
        object, target, marker, lifetime: Rc::downgrade(&lifetime), live_root: None,
    });
    realm.set_host_data(marker, Box::new(lifetime), rabbithole_js::Holds::Nothing);
    realm.define_property(target, key, Value::Object(marker), 0);
}

pub(crate) fn cached_proxy(realm: &mut Realm, id: u64) -> Option<Value> {
    let st = state();
    let st = st.borrow();
    let key = PropertyKey::Symbol(st.frame_proxy_lifetime);
    cached_bridge_object(realm, st.frame_proxies.as_ref()?, &key, id)
}

fn cache_proxy(realm: &mut Realm, id: u64, proxy: ObjectId, target: ObjectId, binding: &Value) {
    let st = state();
    let (cache, key) = {
        let mut st = st.borrow_mut();
        let key = PropertyKey::Symbol(st.frame_proxy_lifetime);
        (st.frame_proxies.get_or_insert_with(Default::default).clone(), key)
    };
    cache_bridge_object(realm, &cache, key, id, proxy, target);
    if with_env(|env| env.shared_frame_agents()) {
        let context = crate::agent::table(realm).and_then(|table| table.window_proxy_context)
            .unwrap_or_else(|| {
                let context = realm.new_private_symbol(rabbithole_js::JsStr::new("WindowProxy.context"));
                crate::agent::table_mut(realm).expect("script agent").window_proxy_context = Some(context);
                context
            });
        realm.define_property(target, PropertyKey::Symbol(context), Value::Number(id as f64), 0);
    }
    if let Some(binding) = binding.as_object().and_then(|object| realm.host_data::<FrameProxyDocumentToken>(object))
        .filter(|binding| binding.shared.is_none()).map(|binding| binding.binding.clone())
    {
        let root = binding.keep_proxy_live(realm.root_object(proxy));
        if let Some(entry) = cache.borrow_mut().get_mut(&id) {
            entry.live_root = root;
        }
    }
}

fn proxy_frame(realm: &Realm, value: &Value) -> Option<u64> {
    let proxy = realm.heap.try_get(value.as_object()?)?;
    let rabbithole_js::ObjectKind::Proxy { target, .. } = proxy.kind else { return None };
    let context = crate::agent::table(realm)?.window_proxy_context?;
    let marker = realm.heap.try_get(target)?.props.get(&PropertyKey::Symbol(context))?;
    match marker.value.v() {
        rabbithole_js::V::Number(frame) => Some(frame as u64),
        _ => None,
    }
}

pub(crate) fn release_window_proxy_roots(cache: &BridgeObjectCache) {
    for entry in cache.borrow_mut().values_mut() {
        entry.live_root = None;
    }
}

// A FrameId survives navigation, but transferred-port capabilities must not
// reconnect to a new realm whose local bridge counter starts at zero.
static NEXT_BRIDGE_NAMESPACE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_bridge_namespace(counter: &std::sync::atomic::AtomicU64) -> Option<String> {
    use std::sync::atomic::Ordering;
    counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1)).ok().map(|id| id.to_string())
}

/// Install the frame accessors on the global. Call after `window::install`.
pub(crate) fn install(realm: &mut Realm) {
    let Some(namespace) = next_bridge_namespace(&NEXT_BRIDGE_NAMESPACE) else {
        // Never wrap and reconnect an old capability, even on exhaustion.
        eprintln!("[rabbithole] frames.js: bridge namespace exhausted");
        return;
    };
    let factory = match realm.eval_builtin(include_str!("frames.js"), "rabbithole:frames.js") {
        Ok(f) => f,
        Err(e) => {
            let msg = realm.error_to_string(&e);
            eprintln!("[rabbithole] frames.js failed: {msg}");
            return;
        }
    };
    // Allocate the callbacks after evaluating the factory: bare ObjectIds
    // in Rust locals are not roots at VM safe points.
    let post = realm.new_native_function("post", 3, native_post);
    let info = realm.new_native_function("info", 3, native_info);
    let encode_blob = realm.new_native_function("serializeBlob", 1, crate::fetch::serialize_blob);
    let decode_blob = realm.new_native_function("deserializeBlob", 4, crate::fetch::deserialize_blob);
    let encode_bytes = realm.new_native_function("serializeBytes", 1, serialize_bytes);
    let decode_bytes = realm.new_native_function("deserializeBytes", 1, deserialize_bytes);
    let encode_record = realm.new_native_function("encodeRecord", 1, encode_record);
    let decode_record = realm.new_native_function("decodeRecord", 1, decode_record);
    let brand = realm.new_native_function("brandOf", 1, brand_of);
    let decode_byte_list = realm.new_native_function("deserializeByteList", 1, deserialize_byte_list);
    let encode_wasm = realm.new_native_function("serializeModule", 1, serialize_module);
    let decode_wasm = realm.new_native_function("deserializeModule", 1, deserialize_module);
    let args = [
        Value::Object(post), Value::Object(info), Value::str(&namespace), Value::Object(encode_blob), Value::Object(decode_blob),
        Value::Object(encode_bytes), Value::Object(decode_bytes), Value::Object(encode_record), Value::Object(decode_record),
        Value::Object(brand), Value::Object(decode_byte_list), Value::Object(encode_wasm), Value::Object(decode_wasm),
    ];
    match realm.call(factory, Value::Undefined, &args) {
        Ok(api) if api.is_object() => {
            let id = api.as_object().unwrap();
            root_value(realm, &api);
            state().borrow_mut().protos.insert("__frames_api", id);
        }
        Ok(_) => {}
        Err(e) => {
            let msg = realm.error_to_string(&e);
            eprintln!("[rabbithole] frames.js failed: {msg}");
        }
    }
    let name = with_env(|env| env.frame_name());
    if let Some(name) = name {
        let g = realm.global();
        let _ = realm.set_str(Value::Object(g), "name", Value::str(&name));
    }
}

/// The realm (index in this agent) of the document of frame `id`, when
/// that document shares this agent (see [`crate::agent`]).
pub(crate) fn shared_realm(realm: &mut Realm, id: u64) -> Option<u16> {
    if crate::agent::table(realm).is_none() || id == crate::agent::active().frame {
        return None;
    }
    let serial = with_env(|env| env.frame_realm(id))?;
    let index = crate::agent::entry_index(realm, serial)?;
    crate::agent::realm_attached(realm, serial).then_some(index)
}

/// A WindowProxy already tracks its current same-origin document. Reuse its
/// registered realm without borrowing the live browsing-context tree.
fn bound_shared_realm(realm: &Realm, frame: u64, binding: &Value) -> Option<u16> {
    let token = realm.host_data::<FrameProxyDocumentToken>(binding.as_object()?)?;
    let binding = &token.binding;
    if binding.frame != frame || !binding.attached.get() || token.shared.is_none() {
        return None;
    }
    let serial = binding.shared_serial()?;
    let origin = with_env(|env| env.frame_proxy_access_origin())?;
    if !binding.observes(&origin) {
        return None;
    }
    let index = crate::agent::table(realm)?.entries.iter().position(|entry| {
        entry.as_ref().is_some_and(|entry| entry.attached && entry.serial == serial && entry.frame == frame)
    })?;
    Some(index as u16)
}

/// The document of frame `id` as a node of this realm (same-origin
/// frames), or null. A frame sharing this agent: its realm's own wrapper
/// of its document.
pub(crate) fn frame_document_value(realm: &mut Realm, id: u64) -> Value {
    if let Some(index) = shared_realm(realm, id) {
        return realm.in_realm(index, |r| crate::host::wrap(r, crate::host::NodeRef::main(rabbithole_dom::Document::ROOT)));
    }
    let Some(doc) = crate::host::frame_doc_ref(id) else { return Value::Null };
    crate::host::wrap(realm, crate::host::NodeRef { doc, node: rabbithole_dom::Document::ROOT })
}

fn api_call(realm: &mut Realm, method: &str, args: &[Value]) -> JsResult<Value> {
    let Some(api) = state().borrow().protos.get("__frames_api").copied() else {
        return Ok(Value::Null);
    };
    let f = realm.get_str(Value::Object(api), method)?;
    realm.call(f, Value::Object(api), args)
}

fn proxy_document_value(realm: &mut Realm, id: u64, binding: &Value) -> Value {
    let live = frame_document_value(realm, id);
    if !live.is_null() || with_env(|env| env.frame_exists(id)) {
        return live;
    }
    let Some(token) = binding.as_object().and_then(|object| realm.host_data::<FrameProxyDocumentToken>(object)) else {
        return Value::Null;
    };
    let Some(origin) = with_env(|env| env.frame_proxy_access_origin()) else {
        return Value::Null;
    };
    if token.binding.attached.get() || token.binding.frame != id || !token.binding.observes(&origin) {
        return Value::Null;
    }
    if let Some(observer) = token.shared.clone() {
        let Some(serial) = token.binding.shared_serial() else { return Value::Null };
        let Some(document) = shared_document_object(realm, serial, true) else { return Value::Null };
        return realm.get_own_property(observer.token, &observer.slot)
            .filter(|property| property.value.as_object() == Some(document.document))
            .map_or(Value::Null, |property| property.value.clone());
    }
    let Some(document) = token.binding.retired_document(id, &origin) else { return Value::Null };
    crate::host::wrap(realm, crate::host::NodeRef {
        doc: document.local_doc(),
        node: rabbithole_dom::Document::ROOT,
    })
}

fn shared_document_object(realm: &mut Realm, serial: u64, retired: bool) -> Option<SharedDocumentObjects> {
    let owner = crate::agent::entry_index(realm, serial)?;
    let entry = crate::agent::table(realm)?.entries.get(owner as usize)?.as_ref()?;
    if retired && (entry.attached || entry.retired.is_none()) {
        return None;
    }
    let document = entry.state.try_borrow().ok()?.document_obj;
    let realm_anchor = realm.realm_intrinsics(owner).function_proto;
    Some(SharedDocumentObjects {
        document: crate::agent::object_of_state(realm, document)?,
        realm_anchor: crate::agent::object_of_state(realm, realm_anchor)?,
    })
}

fn watch_proxy_document(realm: &mut Realm, frame: u64) -> Value {
    let Some(binding) = with_env(|env| env.frame_proxy_document(frame)) else { return Value::Null };
    let object = realm.new_object();
    let _root = realm.root_object(object);
    let shared = if with_env(|env| env.shared_frame_agents()) {
        let owner = crate::agent::table(realm).map(|table| table.agent.clone()).unwrap_or_default();
        let slot = PropertyKey::Symbol(state().borrow().frame_proxy_lifetime);
        let realm_slot = crate::agent::document_realm_anchor_key(realm);
        let observer = Rc::new(SharedProxyDocumentObserver { agent: owner, token: object, slot, realm_slot });
        let document = binding.shared_serial().and_then(|serial| shared_document_object(realm, serial, false));
        observer.store(realm, document);
        let mut observers = binding.shared_observers.borrow_mut();
        observers.retain(|observer| observer.strong_count() != 0);
        observers.push(Rc::downgrade(&observer));
        Some(observer)
    } else {
        None
    };
    realm.set_host_data(object, Box::new(FrameProxyDocumentToken { binding, shared }), rabbithole_js::Holds::Kept);
    Value::Object(object)
}

/// WindowProxy of the frame with engine id `id` (the global for this
/// realm's own frame), or null.
pub(crate) fn window_for(realm: &mut Realm, id: Option<u64>) -> JsResult<Value> {
    match id {
        Some(id) => api_call(realm, "windowFor", &[Value::Number(id as f64)]),
        None => Ok(Value::Null),
    }
}

/// Return a shared frame's WindowProxy in the observing script's realm.
pub(crate) fn window_for_observer(realm: &mut Realm, id: Option<u64>) -> JsResult<Value> {
    let observer = realm.frame_realm(0).unwrap_or(realm.current_realm);
    if observer != realm.current_realm && id.is_some_and(|id| shared_realm(realm, id).is_some()) {
        return realm.in_realm(observer, |realm| window_for(realm, id));
    }
    window_for(realm, id)
}

/// A Window observed from another realm is its stable WindowProxy.
pub(crate) fn expose_window(realm: &mut Realm, value: Value, observer: Option<u16>) -> JsResult<Value> {
    let Some(id) = value.as_object() else { return Ok(value) };
    if !crate::agent::multi_realm(realm) || realm.heap.try_get(id).and_then(|object| object.class_name()) != Some("Window") {
        return Ok(value);
    }
    let caller = observer.unwrap_or_else(|| realm.frame_realm(0).unwrap_or(realm.current_realm));
    let source = crate::agent::table(realm).and_then(|table| {
        table.entries.iter().enumerate().find_map(|(index, entry)| {
            let entry = entry.as_ref()?;
            (entry.state.borrow().window == id).then_some((index as u16, entry.frame))
        })
    });
    match source {
        Some((index, frame)) if index != caller => {
            if let Some(proxy) = cached_proxy(realm, frame) {
                return Ok(proxy);
            }
            realm.in_realm(caller, |realm| window_for(realm, Some(frame)))
        }
        _ => Ok(value),
    }
}

pub(crate) fn named_child_target(name: &str) -> Option<u64> {
    if name.is_empty() || name.starts_with('_') {
        return None;
    }
    with_env(|env| env.frame_named_target(name))
}

/// `postMessage` from the running realm to frame `args[0]` (message,
/// targetOrigin, transfer follow).
pub(crate) fn post_to_frame(realm: &mut Realm, args: &[Value]) -> JsResult<Value> {
    api_call(realm, "postToFrame", args)
}

/// Deliver a message posted by another frame: a `MessageEvent` on window.
pub(crate) fn deliver(realm: &mut Realm, data: &str, origin: &str, source: u64, remote: bool) -> JsResult<Value> {
    api_call(realm, "deliver", &[Value::str(data), Value::str(origin), Value::Number(source as f64), Value::Bool(remote)])
}

fn to_id(realm: &mut Realm, v: Value) -> JsResult<Option<u64>> {
    let n = realm.to_number(v)?;
    Ok(if n.is_finite() && n >= 0.0 { Some(n as u64) } else { None })
}

fn id_value(id: Option<u64>) -> Value {
    Value::Number(id.map(|i| i as f64).unwrap_or(-1.0))
}

rabbithole_tls::thread_local! {
    /// Some realm called into a same-origin frame's realm since the last
    /// microtask checkpoint (see [`checkpoint`]).
    static FOREIGN_CALLS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Microtask checkpoint of the realm running now: frames it called into
/// run theirs too (same-origin frames share one event loop).
pub(crate) fn checkpoint() {
    if FOREIGN_CALLS.with(|f| f.replace(false)) && crate::env::env_active() {
        with_env(|env| env.frame_checkpoint());
    }
}

/// Run `call` in the realm of same-origin frame `id` (None when the frame
/// cannot be scripted from this realm).
pub(crate) fn call_frame(id: u64, call: crate::FrameCall) -> Option<crate::FrameReply> {
    let r = with_env(|env| env.frame_call(id, call));
    if r.is_some() {
        FOREIGN_CALLS.with(|f| f.set(true));
    }
    r
}

/// A parent realm's request, in this (the frame's) realm.
pub(crate) fn foreign(realm: &mut Realm, call: crate::FrameCall) -> crate::FrameReply {
    use crate::{FrameCall, FrameReply};
    let r = match call {
        FrameCall::Dispatch { node, iface, ty, init } => {
            let n = crate::host::wrap(realm, crate::host::NodeRef::main(node));
            api_call(realm, "foreignDispatch", &[n, Value::str(&iface), Value::str(&ty), Value::str(&init)])
        }
        FrameCall::Method { node, name } => {
            let n = crate::host::wrap(realm, crate::host::NodeRef::main(node));
            realm.invoke(n, &name, &[]).map(|_| Value::Undefined)
        }
        FrameCall::Focus { node, prevent_scroll } => {
            let n = crate::host::wrap(realm, crate::host::NodeRef::main(node));
            let _root = realm.root(n.clone());
            let options = prevent_scroll.then(|| {
                crate::host::object_from(realm, vec![("preventScroll", Value::Bool(true))])
            });
            let _options_root = options.as_ref().map(|value| realm.root(value.clone()));
            realm.invoke(n, "focus", options.as_slice()).map(|_| Value::Undefined)
        }
        FrameCall::GetGlobal { name } => api_call(realm, "foreignGet", &[Value::str(&name)]),
        FrameCall::FrameElement => {
            return match with_env(|env| env.frame_element()) {
                Some((parent, node)) => FrameReply::FrameElement { parent, node },
                None => FrameReply::Undefined,
            };
        }
        FrameCall::SetGlobal { name, value } => api_call(realm, "foreignSet", &[Value::str(&name), Value::str(&value)]),
        FrameCall::HasGlobal { name } => api_call(realm, "foreignHas", &[Value::str(&name)]),
        FrameCall::CallGlobal { name, args } => api_call(realm, "foreignCall", &[Value::str(&name), Value::str(&args)]),
        FrameCall::History { replace, args } => api_call(realm, "foreignHistory", &[Value::Bool(replace), Value::str(&args)]),
        FrameCall::Document { op } => return crate::docparser::foreign_op(realm, op),
        FrameCall::RunScripts { nodes } => {
            for node in nodes {
                crate::node::run_script_element(realm, crate::host::NodeRef::main(node));
            }
            Ok(Value::Undefined)
        }
    };
    match r {
        Err(e) => FrameReply::Error(realm.error_to_string(&e)),
        Ok(v) => match v.v() {
            rabbithole_js::V::Bool(b) => FrameReply::Bool(b),
            rabbithole_js::V::Undefined => FrameReply::Undefined,
            rabbithole_js::V::String(s) => FrameReply::Value(s.to_rust_string()),
            // foreignGet/foreignCall use an empty array for a function.
            rabbithole_js::V::Object(o) if realm.obj(o).is_array() => FrameReply::Function,
            rabbithole_js::V::Object(_) => match crate::host::node_of(realm, &v) {
                Some(n) if n.doc == 0 => FrameReply::Node(n.node, with_env(|env| env.doc().live_point_identity())),
                Some(n) => crate::AuxiliaryDocument::lookup(n.doc)
                    .map_or(FrameReply::Undefined, |doc| FrameReply::AuxiliaryNode(doc,n.node)),
                None => crate::SharedRange::export(realm,v).map_or(FrameReply::Undefined,FrameReply::Range),
            },
            _ => FrameReply::Undefined,
        },
    }
}

/// A reply from another realm as a value of this one.
fn reply_value(realm: &mut Realm, id: u64, r: Option<crate::FrameReply>) -> JsResult<Value> {
    use crate::FrameReply;
    match r {
        None | Some(FrameReply::Undefined) => Ok(Value::Undefined),
        Some(FrameReply::Bool(b)) => Ok(Value::Bool(b)),
        Some(FrameReply::Node(node, document)) => {
            let Some(doc) = crate::host::frame_doc_ref(id) else { return Ok(Value::Null) };
            if crate::host::frame_document_identity(doc).as_ref() != Some(&document) {
                return Ok(Value::Null);
            }
            Ok(crate::host::wrap(realm, crate::host::NodeRef { doc, node }))
        }
        Some(FrameReply::FrameElement { parent, node }) => {
            let doc = if with_env(|env| env.frame_id()) == parent {
                0
            } else {
                let Some(doc) = crate::host::frame_doc_ref(parent) else { return Ok(Value::Null) };
                doc
            };
            Ok(crate::host::wrap(realm, crate::host::NodeRef { doc, node }))
        }
        Some(FrameReply::AuxiliaryNode(doc,node)) => {
            let local = crate::host::NodeRef { doc: doc.local_id(), node };
            Ok(crate::host::wrap(realm,local))
        }
        Some(FrameReply::Range(range)) => range.wrapper(realm),
        Some(FrameReply::Function) => Ok(Value::str("\u{0}function")),
        Some(FrameReply::Value(s)) => Ok(Value::str(&s)),
        Some(FrameReply::Error(m)) => Err(realm.throw_type_error(&m)),
    }
}

/// `post(targetId, serializedData, targetOrigin)`.
/// Base64 of an ArrayBuffer's bytes: far smaller and faster to parse than a JSON array of numbers.
fn encode_record(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    Ok(Value::String(rabbithole_js::builtins::json::encode_record(realm, &arg(args, 0))?))
}

fn decode_record(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(V::String(text)) = args.first().map(Value::v) else { return Err(realm.throw_type_error("Invalid serialized record")); };
    rabbithole_js::builtins::json::decode_record(realm, &text)
}

/// The kind of object structured cloning is looking at, from its internal
/// slots. Nothing a script defines on the object changes the answer.
fn brand_of(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    use rabbithole_js::ObjectKind as K;
    let Some(mut id) = args.first().and_then(Value::as_object) else { return Ok(Value::str("Object")) };
    if realm.obj(id).class_name() == Some("DOMException") {
        return Ok(Value::str("DOMException"));
    }
    let mut proxied = false;
    while let K::Proxy { target, revoked: false, .. } = &realm.obj(id).kind {
        id = *target;
        proxied = true;
    }
    // FileList is serializable and keeps its indexed values in host data.
    let file_list = realm.obj(id).class_name() == Some("FileList");
    let name = match &realm.obj(id).kind {
        K::Array { .. } => "Array",
        _ if proxied => "Object",
        K::Boolean(_) => "Boolean",
        K::Number(_) => "Number",
        K::String(_) => "String",
        K::BigInt(_) => "BigInt",
        K::Date(_) => "Date",
        K::RegExp(_) => "RegExp",
        K::Map(_) => "Map",
        K::Set(_) => "Set",
        K::Error => "Error",
        K::ArrayBuffer(buffer) if buffer.block.is_none() => "ArrayBuffer",
        K::ArrayBuffer(_) => "SharedArrayBuffer",
        K::DataView(_) => "DataView",
        K::TypedArray(view) => return Ok(Value::str(view.kind.name())),
        // Internal slots and platform objects that are not serializable.
        K::WeakMap(_) | K::WeakSet(_) | K::Promise(_) | K::Generator(_) | K::Symbol(_) | K::ArrayIterator { .. }
        | K::MapIterator { .. } | K::StringIterator { .. } | K::RegExpStringIterator { .. } | K::ForInIterator(_)
        | K::Slots(_) | K::ModuleNamespace(_) => "Unclonable",
        // A compiled module is the one serializable WebAssembly object.
        K::Host(_) if rabbithole_wasm_js::module_binary(realm, &Value::Object(id)).is_some() => "WebAssembly.Module",
        K::Host(_) if !file_list => "Unclonable",
        _ => "Object",
    };
    Ok(Value::str(name))
}

/// The handle under which this realm's agent cluster keeps the Module `value`.
fn serialize_module(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(bytes) = rabbithole_wasm_js::module_binary(realm, &arg(args, 0)) else {
        return Err(realm.throw_type_error("Not a WebAssembly.Module"));
    };
    let cluster = state().borrow().agent_cluster.clone();
    if let Some(handle) = cluster.handle_of(&bytes) {
        return Ok(Value::str(&handle));
    }
    // Unguessable by the random part; never given twice by the number,
    // whatever the source of randomness does.
    static KEPT: AtomicU64 = AtomicU64::new(0);
    let mut random = [0u8; 16];
    crate::webcrypto::fill_random(realm, &mut random)?;
    let random: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let handle = format!("{random}-{:x}", KEPT.fetch_add(1, Ordering::Relaxed));
    let Some(handle) = cluster.keep(&bytes, handle) else {
        let message = "Failed to execute 'postMessage': WebAssembly.Module could not be cloned: too many bytes of modules are kept for messages.";
        return Err(crate::misc::dom_exception(realm, "DataCloneError", message));
    };
    Ok(Value::str(&handle))
}

/// The Module behind a handle of this realm's agent cluster; any other handle
/// throws (the receiver gets `messageerror`).
fn deserialize_module(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(V::String(handle)) = args.first().map(Value::v) else { return Err(realm.throw_type_error("Invalid serialized WebAssembly.Module")); };
    let cluster = state().borrow().agent_cluster.clone();
    let Some(bytes) = cluster.module(&handle.to_rust_string()) else {
        return Err(realm.throw_type_error("WebAssembly.Module from another agent cluster"));
    };
    rabbithole_wasm_js::module_from_clone(realm, &bytes)
}

/// An ArrayBuffer from a decoded list of bytes.
fn deserialize_byte_list(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(list) = args.first().and_then(Value::as_object) else { return Err(realm.throw_type_error("Invalid serialized bytes")); };
    let length = match &realm.obj(list).kind {
        rabbithole_js::ObjectKind::Array { length, .. } => *length,
        _ => return Err(realm.throw_type_error("Invalid serialized bytes")),
    };
    let mut bytes = Vec::with_capacity(length as usize);
    for i in 0..length {
        let item = realm.get_own_property(list, &rabbithole_js::PropertyKey::index(i)).map(|p| p.value);
        bytes.push(item.and_then(|v| v.as_number()).unwrap_or(0.0) as i64 as u8);
    }
    Ok(crate::fetch::make_array_buffer(realm, bytes))
}

fn serialize_bytes(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let bytes = crate::fetch::buffer_source_bytes(realm, &args.first().cloned().unwrap_or(Value::Undefined), "Failed to serialize an ArrayBuffer")?;
    Ok(Value::str(&rabbithole_net::transport::base64_encode(&bytes)))
}

fn deserialize_bytes(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(V::String(encoded)) = args.first().map(Value::v) else { return Err(realm.throw_type_error("Invalid serialized ArrayBuffer")); };
    let Some(bytes) = rabbithole_net::base64_decode(&encoded.to_rust_string()) else { return Err(realm.throw_type_error("Invalid serialized ArrayBuffer bytes")); };
    Ok(crate::fetch::make_array_buffer(realm, bytes))
}

fn native_post(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(target) = to_id(realm, arg(args, 0))? else { return Ok(Value::Undefined) };
    let data = realm.to_rust_string(arg(args, 1))?;
    let origin = realm.to_rust_string(arg(args, 2))?;
    with_env(|env| env.post_message(target, data, origin));
    Ok(Value::Undefined)
}

/// `info(id, what, index)`: frame tree queries (`id` < 0 = this frame).
fn native_info(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = match to_id(realm, arg(args, 0))? {
        Some(i) => i,
        None => with_env(|env| env.frame_id()),
    };
    let what = realm.to_rust_string(arg(args, 1))?;
    Ok(match what.as_str() {
        "self" => Value::Number(id as f64),
        "sharedEnabled" => Value::Bool(with_env(|env| env.shared_frame_agents())),
        "cachedProxy" => cached_proxy(realm, id).unwrap_or(Value::Undefined),
        "cacheProxy" => {
            if let (Some(proxy), Some(target)) = (arg(args, 2).as_object(), arg(args, 3).as_object()) {
                cache_proxy(realm, id, proxy, target, &arg(args, 4));
            }
            Value::Undefined
        }
        // The current global backing a same-agent WindowProxy.
        "shared" => bound_shared_realm(realm, id, &arg(args, 2))
            .or_else(|| shared_realm(realm, id))
            .map_or(Value::Null, |index| Value::Object(realm.realm_global(index))),
        "observeWindow" => {
            let value = arg(args, 2);
            if let Some(frame) = proxy_frame(realm, &value) {
                return window_for(realm, Some(frame));
            }
            value
        }
        "parent" => id_value(with_env(|env| {
            env.frame_exists(id).then(|| env.frame_parent(id).unwrap_or(id))
        })),
        "top" => id_value(with_env(|env| {
            if !env.frame_exists(id) {
                return None;
            }
            let mut cur = id;
            for _ in 0..32 {
                let Some(parent) = env.frame_parent(cur) else { break };
                cur = parent;
            }
            Some(cur)
        })),
        "isAux" => Value::Bool(with_env(|env| env.frame_is_aux(id))),
        "opener" => id_value(with_env(|env| env.frame_opener(id))),
        "close" => {
            with_env(|env| env.close_aux_window(id));
            Value::Undefined
        }
        "setName" => {
            let name = realm.to_rust_string(arg(args, 2))?;
            with_env(|env| env.set_aux_window_name(id, &name));
            Value::Undefined
        }
        "disown" => {
            with_env(|env| env.disown_aux_window(id));
            Value::Undefined
        }
        "length" => Value::Number(with_env(|env| env.frame_children(id)).len() as f64),
        "child" => {
            let i = realm.to_number(arg(args, 2))?;
            let kids = with_env(|env| env.frame_children(id));
            id_value(if i >= 0.0 { kids.get(i as usize).copied() } else { None })
        }
        "closed" => Value::Bool(!with_env(|env| env.frame_exists(id))),
        "portNavigation" => id_value(with_env(|env| env.frame_remote_navigation(id))),
        "href" => Value::str(&with_env(|env| env.frame_url(id)).unwrap_or_default()),
        "document" => frame_document_value(realm, id),
        "crossOrigin" => Value::Bool(with_env(|env| env.frame_cross_origin(id))),
        "watchProxyDocument" => watch_proxy_document(realm, id),
        "proxyDocument" => proxy_document_value(realm, id, &arg(args, 2)),
        "frameElement" => match call_frame(id, crate::FrameCall::FrameElement) {
            Some(reply @ crate::FrameReply::FrameElement { .. }) => reply_value(realm, id, Some(reply))?,
            _ => Value::Null,
        },
        "abortSignal" => crate::misc::frame_abort_signal(realm, id, arg(args, 2)),
        "name" => match with_env(|env| env.frame_name_of(id)) {
            Some(n) => Value::str(&n),
            None => Value::Null,
        },
        "named" => {
            let name = realm.to_rust_string(arg(args, 2))?;
            id_value(with_env(|env| env.frame_named_child(id, &name)))
        }
        // Same-origin frames: `contentWindow[key]` and calls of its
        // functions run in the frame's realm.
        "global" => {
            let name = realm.to_rust_string(arg(args, 2))?;
            let r = call_frame(id, crate::FrameCall::GetGlobal { name });
            reply_value(realm, id, r)?
        }
        "set" => {
            let name = realm.to_rust_string(arg(args, 2))?;
            let value = realm.to_rust_string(arg(args, 3))?;
            let r = call_frame(id, crate::FrameCall::SetGlobal { name, value });
            reply_value(realm, id, r)?
        }
        "has" => {
            let name = realm.to_rust_string(arg(args, 2))?;
            let r = call_frame(id, crate::FrameCall::HasGlobal { name });
            reply_value(realm, id, r)?
        }
        "call" => {
            let name = realm.to_rust_string(arg(args, 2))?;
            let a = realm.to_rust_string(arg(args, 3))?;
            let r = call_frame(id, crate::FrameCall::CallGlobal { name, args: a });
            reply_value(realm, id, r)?
        }
        "history" => {
            let replace = realm.to_boolean(&arg(args, 2));
            let args = realm.to_rust_string(arg(args, 3))?;
            let r = call_frame(id, crate::FrameCall::History { replace, args });
            reply_value(realm, id, r)?
        }
        "navigate" => {
            let url = realm.to_rust_string(arg(args, 2))?;
            with_env(|env| env.navigate_frame(id, &url, None));
            Value::Undefined
        }
        "reload" => {
            let url = realm.to_rust_string(arg(args, 2))?;
            with_env(|env| env.reload_frame(id, &url));
            Value::Undefined
        }
        _ => Value::Undefined,
    })
}

#[cfg(test)]
mod bridge_namespace_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn namespace_uses_exact_strings_and_never_wraps_or_reuses_an_id() {
        let counter = AtomicU64::new((1u64 << 53) + 1);
        assert_eq!(next_bridge_namespace(&counter).as_deref(), Some("9007199254740993"));
        assert_eq!(next_bridge_namespace(&counter).as_deref(), Some("9007199254740994"));
        // Local fixture counter: never mutate the process-global allocator
        // or interfere with concurrently running ScriptHost tests.
        let exhausted = AtomicU64::new(u64::MAX - 1);
        assert_eq!(next_bridge_namespace(&exhausted), Some((u64::MAX - 1).to_string()));
        assert_eq!(next_bridge_namespace(&exhausted), None);
        assert_eq!(next_bridge_namespace(&exhausted), None);
        assert_eq!(exhausted.load(Ordering::Relaxed), u64::MAX);
    }
}

#[cfg(test)]
mod proxy_document_tests {
    use super::*;
    use crate::tests::{run, setup, MockEnv};
    use crate::ScriptHost;
    use crate::tests_event_lifetime::{end_collection, start_collection};

    /// A document that a window proxy is given while a collection is under way stays with the proxy,
    /// also when the realm of the document is ending.
    #[test]
    fn a_proxy_keeps_a_document_it_is_given_during_a_collection() {
        let (mut env, mut host) = setup("<body></body>");
        let agent = host.agent();
        let mut frame_env = MockEnv::new("<body></body>");
        let mut frame = ScriptHost::new_in_agent(&mut frame_env, &agent);
        let (serial, identity) = (frame.realm_serial(), frame_env.doc.weak_identity());
        let binding = Rc::new(FrameProxyDocument::new(1, None));
        binding.commit_shared(Some(identity.clone()));
        let made: Result<_, String> = host.enter(&mut env, |realm| {
            let token = realm.new_object();
            let root = realm.root_object(token);
            let slot = PropertyKey::Symbol(state().borrow().frame_proxy_lifetime);
            let realm_slot = crate::agent::document_realm_anchor_key(realm);
            let owner = crate::agent::table(realm).unwrap().agent.clone();
            let observer = Rc::new(SharedProxyDocumentObserver { agent: owner, token, slot: slot.clone(), realm_slot });
            binding.shared_observers.borrow_mut().push(Rc::downgrade(&observer));
            realm.set_host_data(token, Box::new(FrameProxyDocumentToken { binding: binding.clone(), shared: Some(observer) }), rabbithole_js::Holds::Kept);
            Ok((root, token, slot))
        });
        let (_root, token, slot) = made.unwrap();
        run(&mut env, &mut host, "var kept = []; for (let i = 0; i < 300000; i++) kept.push({ other: i });");
        frame.retire_document(std::mem::replace(&mut frame_env.doc, rabbithole_dom::Document::new()));
        drop(frame);
        end_collection(&mut env, &mut host);
        start_collection(&mut env, &mut host);
        binding.bind_shared_document(&identity, serial, &agent);
        assert!(host.realm().gc_in_progress(), "the collection has ended: nothing is tested");
        end_collection(&mut env, &mut host);
        let document = host.realm().get_own_property(token, &slot).unwrap().value.as_object().expect("a document was handed over");
        assert!(host.realm().heap.try_get(document).is_some(), "the proxy names a document that is gone");
    }

    /// Between two steps of a sweep the object of an entry can be gone while its marker is not:
    /// the cache says then that it has none.
    #[test]
    fn a_bridged_object_that_the_sweep_has_freed_is_not_found() {
        use rabbithole_js::heap::GcBudget;
        let (mut env, mut host) = setup("<body></body>");
        let cache = BridgeObjectCache::default();
        let tested: Result<(), String> = host.enter(&mut env, |realm| {
            let key = PropertyKey::Symbol(state().borrow().frame_proxy_lifetime);
            realm.heap.finish_cycle();
            // The sweep goes up the table: the marker has to lie well above the object.
            let mut made: Vec<_> = (0..5000).map(|_| realm.new_object()).collect();
            made.sort_unstable();
            let object = made[0];
            cache_bridge_object(realm, &cache, key.clone(), 7, object, object);
            let marker = cache.borrow()[&7].marker;
            assert!(marker.0 > object.0 + 1000, "the marker does not lie above the object: nothing is tested");
            assert!(cached_bridge_object(realm, &cache, &key, 7).is_some());
            // A collection that finds everything but the object and its marker in use.
            realm.heap.finish_cycle();
            let roots: Vec<_> = (0..realm.heap.len() as u32).map(ObjectId).filter(|&o| o != object && o != marker && realm.heap.try_get_cached(o).is_some()).collect();
            realm.heap.start_cycle(&roots);
            assert!(realm.heap.mark_step(&mut GcBudget::unlimited()));
            while realm.heap.try_get_cached(object).is_some() {
                assert!(!realm.heap.sweep_step(&mut GcBudget::units(64)), "the sweep has ended: nothing is tested");
            }
            assert!(cache.borrow()[&7].lifetime.upgrade().is_some(), "the marker is gone too: nothing is tested");
            assert!(cached_bridge_object(realm, &cache, &key, 7).is_none());
            realm.heap.finish_cycle();
            assert!(cache.borrow().is_empty(), "the entry stays without its marker");
            Ok(())
        });
        tested.unwrap();
    }
}
