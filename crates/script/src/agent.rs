//! Similar-origin window agents: browsing contexts of one origin in one
//! page share an agent (one JS heap, one job queue, one execution context
//! stack), each with its own realm (global object, intrinsics, bindings).
//!
//! The agent is a [`Realm`] with several ECMAScript realms (see
//! `rabbithole_js::realms`). Each realm belongs to one [`crate::ScriptHost`]
//! (one document): its [`HostState`] and the engine environment of its
//! frame. Objects of one realm are used directly by the others; when a
//! function of another realm runs, the interpreter switches the running
//! realm and [`on_realm_switch`] makes that realm's host state the active
//! one and records its frame, so the natives it calls reach its own
//! document ([`crate::env::with_env`] asks the engine for that frame's
//! environment when it is not on the stack, see `HostEnv::with_frame_env`).
//!
//! A realm whose document went away (frame removed or navigated) stays in
//! the agent: its objects remain usable, but its natives get an
//! environment without a document ([`DetachedEnv`]) and never the document
//! that replaced it.
//!
//! Single-realm agents pay nothing: the interpreter never switches realms,
//! and entry points only compare one serial number.

use crate::env::HostEnv;
use crate::host::HostState;
use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::Rect;
use rabbithole_js::{JsStr, PropertyKey, Realm, SymbolId, Value};
use rabbithole_net::{Request, Response, Url};
use rabbithole_style::ComputedStyle;
use std::cell::{Cell, RefCell, UnsafeCell};
use std::rc::Rc;

/// A shared JavaScript agent (see the module documentation). Cloning it
/// shares the same agent.
#[derive(Clone)]
pub struct Agent(pub(crate) Rc<AgentCell>);

pub(crate) struct AgentCell {
    realm: UnsafeCell<Realm>,
}

impl Agent {
    pub(crate) fn new(realm: Realm) -> Agent {
        let agent = Agent(Rc::new(AgentCell { realm: UnsafeCell::new(realm) }));
        let r = agent.realm_mut();
        r.host_data = Some(Box::new(AgentTable { agent: Rc::downgrade(&agent.0), ..Default::default() }));
        r.on_realm_switch = Some(on_realm_switch);
        r.foreign_native = Some(around_foreign_native);
        r.on_realm_collected = Some(on_realm_collected);
        r.on_keyed_collected = Some(crate::host::forget_objects);
        agent
    }

    /// A new agent for a page's documents. Its first realm is claimed by
    /// the first host created in it (`ScriptHost::new_in_agent`), so the
    /// agent of a document can exist before its realm (a same-origin frame
    /// that runs scripts before its parent does joins it).
    pub fn new_for_page() -> Agent {
        let mut realm = Realm::new();
        realm.set_task_budget(Some(crate::task_budget()));
        realm.set_watchdog_grace(Some(crate::task_grace()));
        Agent::new(realm)
    }

    /// The agent's interpreter.
    ///
    /// The agent runs on one thread and its entry points nest: an inner
    /// entry (a frame's realm created or scripted while another realm of
    /// the agent runs a native) uses the interpreter while the outer entry
    /// is suspended inside that native, exactly like re-entrant calls
    /// through the engine environment.
    #[allow(clippy::mut_from_ref)]
    pub(crate) fn realm_mut(&self) -> &mut Realm {
        // SAFETY: single-threaded (the Rc is !Send); see above for nesting.
        unsafe { &mut *self.0.realm.get() }
    }

    pub(crate) fn realm_ptr(&self) -> *const Realm {
        self.0.realm.get() as *const Realm
    }

    /// Do two handles name the same agent?
    pub fn same(&self, other: &Agent) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// Number of realms ever created in this agent.
    pub fn realm_count(&self) -> usize {
        self.realm_mut().realm_count()
    }
}

/// One realm of an agent.
pub(crate) struct RealmEntry {
    pub(crate) state: Rc<RefCell<HostState>>,
    pub(crate) frame: u64,
    pub(crate) serial: u64,
    /// The document of this realm is still the one of its frame.
    pub(crate) attached: bool,
    /// The document this realm had when its frame dropped it (see
    /// `ScriptHost::retire_document`): its nodes stay usable.
    pub(crate) retired: Option<crate::host::AuxiliaryDocument>,
    pub(crate) template_frames: RefCell<crate::templates::FrameRetentions>,
}

/// The realms of an agent, by realm index (kept in `Realm::host_data`).
#[derive(Default)]
pub(crate) struct AgentTable {
    pub(crate) agent: std::rc::Weak<AgentCell>,
    document_realm_anchor: Option<SymbolId>,
    pub(crate) entries: Vec<Option<RealmEntry>>,
    pub(crate) ce_constructing: Vec<crate::host::CustomElementConstruction>,
    pub(crate) ce_active_batches: crate::shadow::ActiveCeBatches,
    // The heap's symbol table lasts as long as the agent.
    custom_element_definition_key: Option<SymbolId>,
    custom_element_registry_key: Option<SymbolId>,
    pub(crate) form_submission_value_key: Option<SymbolId>,
    pub(crate) window_proxy_context: Option<SymbolId>,
    template_fragment_document: Option<SymbolId>,
    pub(crate) live_range_states: Option<rabbithole_js::ObjectId>,
    /// Symbols the built-in scripts key their internal state with, shared
    /// by every realm of the agent (`__rhNative.agentSymbol`): a method of
    /// one realm then works on an object of another, as for platform
    /// objects.
    pub(crate) agent_symbols: std::collections::HashMap<String, SymbolId>,
    pub(crate) agent_private_symbols: std::collections::HashMap<String, SymbolId>,
}

/// A private symbol shared by every realm of the agent: Request, Response
/// and Headers slots written by one frame must be readable by another's
/// `fetch` or constructors.
pub(crate) fn shared_private_symbol(realm: &mut Realm, name: &str) -> SymbolId {
    if let Some(id) = table(realm).and_then(|t| t.agent_private_symbols.get(name).copied()) { return id; }
    let id = realm.new_private_symbol(JsStr::new(name));
    if let Some(t) = table_mut(realm) { t.agent_private_symbols.insert(name.to_string(), id); }
    id
}

pub(crate) fn table(realm: &Realm) -> Option<&AgentTable> {
    realm.host_data.as_ref()?.downcast_ref::<AgentTable>()
}

pub(crate) fn table_mut(realm: &mut Realm) -> Option<&mut AgentTable> {
    realm.host_data.as_mut()?.downcast_mut::<AgentTable>()
}

pub(crate) fn document_realm_anchor_key(realm: &mut Realm) -> PropertyKey {
    if let Some(key) = table(realm).and_then(|table| table.document_realm_anchor) {
        return PropertyKey::Symbol(key);
    }
    let key = realm.new_private_symbol(JsStr::new("Document.ownerRealm"));
    table_mut(realm).expect("script agent").document_realm_anchor = Some(key);
    PropertyKey::Symbol(key)
}

pub(crate) fn custom_element_definition_key(realm: &mut Realm) -> SymbolId {
    if let Some(key) = table(realm).and_then(|table| table.custom_element_definition_key) {
        return key;
    }
    let key = realm.new_private_symbol(JsStr::new("CustomElement.definition"));
    table_mut(realm).expect("script agent").custom_element_definition_key = Some(key);
    key
}

pub(crate) fn custom_element_registry_key(realm: &mut Realm) -> SymbolId {
    if let Some(key) = table(realm).and_then(|table| table.custom_element_registry_key) {
        return key;
    }
    let key = realm.new_private_symbol(JsStr::new("CustomElement.registry"));
    table_mut(realm).expect("script agent").custom_element_registry_key = Some(key);
    key
}

/// Is more than one realm living in this agent?
#[inline]
pub(crate) fn multi_realm(realm: &Realm) -> bool {
    realm.realm_count() > 1
}

static NEXT_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A process-wide unique id for a new realm of a host.
pub(crate) fn next_serial() -> u64 {
    NEXT_SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The realm whose natives run now: its serial and frame, and the agent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Active {
    pub(crate) serial: u64,
    pub(crate) frame: u64,
    pub(crate) agent: *const Realm,
}

impl Active {
    const NONE: Active = Active { serial: 0, frame: 0, agent: std::ptr::null() };
}

rabbithole_tls::thread_local! {
    static ACTIVE: Cell<Active> = const { Cell::new(Active::NONE) };
}

#[inline]
pub(crate) fn active() -> Active {
    ACTIVE.with(|a| a.get())
}

/// Makes a realm the active one for the duration of an entry point.
pub(crate) struct ActiveGuard(Active);

impl ActiveGuard {
    pub(crate) fn enter(now: Active) -> ActiveGuard {
        ActiveGuard(ACTIVE.with(|a| a.replace(now)))
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let saved = self.0;
        ACTIVE.with(|a| a.set(saved));
    }
}

/// `Realm::on_realm_switch`: the running realm changed inside an entry
/// point of this agent; make its host state and frame the active ones.
fn on_realm_switch(realm: &mut Realm) {
    let me = realm as *const Realm;
    if active().agent != me {
        // Not inside an entry point of this agent (setup, embedder access).
        return;
    }
    let Some(t) = table(realm) else { return };
    let Some(Some(e)) = t.entries.get(realm.current_realm as usize) else { return };
    let now = Active { serial: e.serial, frame: e.frame, agent: me };
    crate::host::replace_active_state(e.state.clone());
    ACTIVE.with(|a| a.set(now));
}

/// `Realm::foreign_native`: a native of another realm than its caller's
/// runs (a parent script calling a frame document's methods, or the other
/// way around). Its frame's environment is set up once around the whole
/// call, so the natives it runs in turn (listeners dispatching into the
/// frame's DOM) find it on the stack instead of asking the engine each
/// time.
pub(crate) fn around_foreign_native<R>(realm: &mut Realm, call: &mut dyn FnMut(&mut Realm) -> R) -> R {
    match with_active_frame(realm, call) {
        Some(result) => result,
        // The frame's document is gone (or not reachable). Natives can
        // fall back to their detached environments.
        None => call(realm),
    }
}

/// Enter the live document of the current realm without falling back to
/// a retired document when its frame cannot be reached.
pub(crate) fn with_active_frame<R>(realm: &mut Realm, call: &mut dyn FnMut(&mut Realm) -> R) -> Option<R> {
    let now = active();
    if now.agent != realm as *const Realm || crate::env::env_on_stack(now.serial) {
        return Some(call(realm));
    }
    let mut out = None;
    crate::env::with_top_env(|outer| {
        outer.with_frame_env(now.frame, now.serial, &mut |env| {
            let _g = crate::env::EnvGuard::enter(env, now.serial);
            out = Some(call(realm));
        })
    });
    out
}

/// The realm an object was created in, as far as it can be told: a
/// function's own realm, else the realm whose `Object.prototype` or
/// `Function.prototype` its prototype chain reaches (the running realm
/// when neither tells).
pub(crate) fn object_realm(realm: &mut Realm, mut o: rabbithole_js::ObjectId) -> u16 {
    if realm.obj(o).is_callable() {
        if let Ok(r) = realm.function_realm(o) {
            return r;
        }
    }
    for _ in 0..10_000 {
        for r in 0..realm.realm_count() as u16 {
            let i = realm.realm_intrinsics(r);
            if i.object_proto == o || i.function_proto == o {
                return r;
            }
        }
        match realm.obj(o).proto {
            Some(p) => o = p,
            None => break,
        }
    }
    realm.current_realm
}

/// Is the callback object `v` of a realm whose document is no longer fully
/// active (WebIDL "call a user object's operation" / "invoke a callback
/// function" do nothing then)? Only asked with several realms.
pub(crate) fn callback_inactive(realm: &mut Realm, v: &Value) -> bool {
    let rabbithole_js::V::Object(o) = v.v() else { return false };
    let r = object_realm(realm, o);
    r != realm.current_realm && !realm_fully_active(realm, r)
}

/// Is the document of realm `index` fully active (still the document of
/// a frame whose element is in its parent's document)?
pub(crate) fn realm_fully_active(realm: &Realm, index: u16) -> bool {
    let Some(e) = table(realm).and_then(|t| t.entries.get(index as usize)).and_then(Option::as_ref) else { return true };
    if !e.attached {
        // A retired realm can run its own pagehide/unload while the engine
        // has put its exact document back on the stack. A replacement page
        // with the same frame id must never activate the old realm.
        return e.serial == active().serial && crate::env::env_on_stack(e.serial)
            && crate::env::with_env(|env| env.has_browsing_context());
    }
    let frame = e.frame;
    if frame == active().frame {
        crate::env::with_env(|env| env.has_browsing_context())
    } else {
        crate::env::with_env(|env| env.frame_fully_active(frame))
    }
}

/// Is `serial` the realm of an attached document in the running agent?
pub(crate) fn realm_attached(realm: &Realm, serial: u64) -> bool {
    table(realm).is_some_and(|t| t.entries.iter().flatten().any(|e| e.serial == serial && e.attached))
}

/// The entry of the realm with this serial.
pub(crate) fn entry_index(realm: &Realm, serial: u64) -> Option<u16> {
    table(realm)?.entries.iter().position(|e| e.as_ref().is_some_and(|e| e.serial == serial)).map(|i| i as u16)
}

/// The environment of a realm whose document is gone: no document (an
/// empty one), nothing reaches the frame's current document; time,
/// randomness and logging come from the environment that is running.
pub(crate) struct DetachedEnv<'a> {
    pub(crate) outer: &'a mut dyn HostEnv,
    pub(crate) doc: DetachedDoc<'a>,
}

/// The document of a detached realm: the one it had, or an empty one.
pub(crate) enum DetachedDoc<'a> {
    Retired(std::cell::RefMut<'a, Document>),
    Empty(Document),
}

/// The retired document of the realm `active` names, if any.
pub(crate) fn retired_document(active: Active) -> Option<crate::host::AuxiliaryDocument> {
    if active.agent.is_null() {
        return None;
    }
    // SAFETY: `active.agent` is the agent of the running entry point,
    // alive (and only read here) while it runs.
    let realm = unsafe { &*active.agent };
    table(realm)?.entries.iter().flatten().find(|e| e.serial == active.serial)?.retired.clone()
}

impl HostEnv for DetachedEnv<'_> {
    fn doc(&mut self) -> &mut Document {
        match &mut self.doc {
            DetachedDoc::Retired(d) => d,
            DetachedDoc::Empty(d) => d,
        }
    }
    fn document_url(&self) -> Url {
        Url::parse_absolute("about:blank").expect("about:blank parses")
    }
    fn base_url(&self) -> Url {
        self.document_url()
    }
    fn security_origin(&self) -> String {
        "null".to_string()
    }
    fn frame_id(&self) -> u64 {
        u64::MAX
    }
    fn has_browsing_context(&self) -> bool {
        false
    }
    fn frame_exists(&self, _id: u64) -> bool {
        false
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
        (0.0, 0.0)
    }
    fn scroll(&self) -> (f32, f32) {
        (0.0, 0.0)
    }
    fn set_scroll(&mut self, _x: f32, _y: f32) {}
    fn fetch(&mut self, _req: Request) -> Result<Response, String> {
        Err("the document of this realm is gone".to_string())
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
    fn log(&mut self, level: &str, msg: &str) {
        self.outer.log(level, msg)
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
}

// ------------------------------------------------ nodes across realms

use crate::host::{frame_id_of, HeldNode, NodeRef, TargetKey, FRAME_DOC};

/// `n` (a node relative to the running realm) relative to realm entry
/// `e`'s documents, if `e` can name its document.
fn relative_to(e: &RealmEntry, n: NodeRef, current_retired: Option<&crate::host::AuxiliaryDocument>) -> Option<NodeRef> {
    let active = active();
    let doc = if n.doc == 0 && active.serial == e.serial {
        0
    } else if n.doc == 0 && current_retired.is_none() {
        if active.frame >= FRAME_DOC as u64 {
            return None;
        }
        FRAME_DOC | active.frame as u32
    } else if n.doc & FRAME_DOC != 0 {
        if e.attached && frame_id_of(n.doc) == Some(e.frame) { 0 } else { n.doc }
    } else {
        let aux = if n.doc == 0 { current_retired.cloned() } else { crate::host::AuxiliaryDocument::lookup(n.doc) }?;
        if e.retired.as_ref() == Some(&aux) {
            // Retirement preserves the original document's wrapper keys.
            0
        } else {
            // A realm that never named this document has no wrappers or
            // listeners to move. Do not retain the arena in that realm.
            let st = e.state.try_borrow().ok()?;
            st.extra_docs.iter().position(|d| *d == aux)? as u32 + 1
        }
    };
    Some(NodeRef { doc, node: n.node })
}

/// A shared auxiliary document may be known by a different number in
/// each realm. Prefer the realm with its document wrapper, or the realm
/// already wrapping its nodes if the document has not been exposed yet.
pub(crate) fn auxiliary_owner(
    realm: &Realm,
    auxiliary: &crate::host::AuxiliaryDocument,
    node: NodeId,
) -> Option<(usize, NodeRef)> {
    let entries = &table(realm)?.entries;
    if let Some(owner) = entries.iter().position(|entry| {
        entry.as_ref().and_then(|entry| entry.retired.as_ref()) == Some(auxiliary)
    }) {
        return Some((owner, NodeRef::main(node)));
    }
    let mut known_owner = None;
    for (index, entry) in entries.iter().enumerate() {
        let Some(entry) = entry else { continue };
        let Ok(state) = entry.state.try_borrow() else { continue };
        let Some(doc) = state.extra_docs.iter().position(|doc| doc == auxiliary) else { continue };
        let doc = doc as u32 + 1;
        let owner = (index, NodeRef { doc, node });
        if state.wrappers.contains_key(&NodeRef { doc, node: Document::ROOT }) {
            return Some(owner);
        }
        if known_owner.is_none() && entry.attached && state.wrappers.keys().any(|node| node.doc == doc) {
            known_owner = Some(owner);
        }
    }
    known_owner
}

/// The realm whose state keeps the wrapper and listeners of node `n`
/// (relative to the running realm): the realm of its document when known
/// in this agent, else the running one. Its index and `n` relative to it.
fn owner_of(realm: &Realm, n: NodeRef) -> Option<(usize, NodeRef)> {
    let t = table(realm)?;
    if let Some(frame) = frame_id_of(n.doc) {
        if let Some(i) = t.entries.iter().position(|e| e.as_ref().is_some_and(|e| e.attached && e.frame == frame)) {
            return Some((i, NodeRef::main(n.node)));
        }
    }
    if let Some(auxiliary) = crate::host::AuxiliaryDocument::lookup(n.doc) {
        if let Some(owner) = auxiliary_owner(realm, &auxiliary, n.node) {
            return Some(owner);
        }
    }
    let me = active().serial;
    let i = t.entries.iter().position(|e| e.as_ref().is_some_and(|e| e.serial == me))?;
    Some((i, n))
}

/// The object that the state of some realm of the agent names by `id`, for use in the running one.
/// The realm of that state can be ending: its objects then last only if the collection under way
/// hears of them here (none: it has already given the object up).
pub(crate) fn object_of_state(realm: &mut Realm, id: rabbithole_js::ObjectId) -> Option<rabbithole_js::ObjectId> {
    realm.heap.upgrade_weak(id)?.as_object()
}

/// The wrapper node `n` (relative to the running realm) has in the agent,
/// whichever realm keeps it.
pub(crate) fn wrapper_of(realm: &mut Realm, n: NodeRef) -> Option<rabbithole_js::ObjectId> {
    if !multi_realm(realm) {
        let wrapper = crate::host::state().borrow().wrappers.get(&n).copied()?;
        return object_of_state(realm, wrapper);
    }
    let (index, owned) = owner_of(realm, n)?;
    let wrapper = {
        let entry = table(realm)?.entries.get(index)?.as_ref()?;
        let state = entry.state.try_borrow().ok()?;
        state.wrappers.get(&owned).copied()?
    };
    object_of_state(realm, wrapper)
}

/// Read a node's current document from its wrapper, which is repointed
/// during adoption even when the wrapper itself is already on an event path.
pub(crate) fn node_document_fully_active(realm: &Realm, node: &Value) -> bool {
    let Some(held) = crate::host::host_obj(realm, node).and_then(|id| realm.host_data::<HeldNode>(id)) else {
        return false;
    };
    let owner = if held.node.doc == 0 {
        // The binding already names its exact document by realm serial.
        // No auxiliary document alias is needed to check an old owner.
        if held.serial == active().serial { Some(realm.current_realm) } else { entry_index(realm, held.serial) }
    } else {
        held.resolve(realm).and_then(|node| owner_of(realm, node)).map(|(index, _)| index as u16)
    };
    owner.is_some_and(|owner| realm_fully_active(realm, owner))
}

pub(crate) fn template_attachment_owner(realm: &Realm, host: NodeRef) -> Option<&RealmEntry> {
    let table = table(realm)?;
    if let Some(auxiliary) = crate::host::AuxiliaryDocument::lookup(host.doc) {
        // An auxiliary template can have a wrapper even before anyone
        // obtained a wrapper for its owner document.
        for entry in table.entries.iter().flatten() {
            if entry.retired.as_ref() == Some(&auxiliary) {
                return Some(entry);
            }
            let Ok(state) = entry.state.try_borrow() else { continue };
            if let Some(index) = state.extra_docs.iter().position(|doc| *doc == auxiliary) {
                if state.wrappers.contains_key(&NodeRef { doc: index as u32 + 1, node: host.node }) {
                    return Some(entry);
                }
            }
        }
    }
    let (index, _) = owner_of(realm, host)?;
    table.entries.get(index)?.as_ref()
}

/// A reachable fragment wrapper keeps its current shared owner realm.
/// The template edge itself only holds the native arena.
pub(crate) fn update_template_fragment_document(realm: &mut Realm, node: NodeRef) {
    if !multi_realm(realm) {
        return;
    }
    let Some((index, owned)) = owner_of(realm, node) else { return };
    let Some(entry) = table(realm).and_then(|table| table.entries[index].as_ref()) else { return };
    let (wrapper, document) = {
        let Ok(state) = entry.state.try_borrow() else { return };
        let Some(&wrapper) = state.wrappers.get(&owned) else { return };
        let document = (owned.doc == 0 && entry.attached).then_some(state.document_obj);
        (wrapper, document)
    };
    let key = match table(realm).and_then(|table| table.template_fragment_document) {
        Some(key) => key,
        None if document.is_some() => {
            let key = realm.new_private_symbol(rabbithole_js::JsStr::new("HTMLTemplateElement contents owner"));
            table_mut(realm).unwrap().template_fragment_document = Some(key);
            key
        }
        None => return,
    };
    realm.define_property(wrapper, rabbithole_js::PropertyKey::Symbol(key), document.map_or(rabbithole_js::Value::Null, rabbithole_js::Value::Object), 0);
}

/// Nodes moved between documents' arenas while several realms share the
/// agent: every realm's wrapper, listeners and inline handlers of each
/// moved node follow it, into the state of the realm owning its new
/// document (one wrapper per node in the agent; see `owner_of`).
pub(crate) fn repoint_shared(realm: &mut Realm, moves: &[(NodeRef, NodeRef)], removed_from_connected_tree: bool) {
    let Some(&(first_from, first_to)) = moves.first() else { return };
    let Some((dest, dest_sample)) = owner_of(realm, first_to) else { return };
    let source = owner_of(realm, first_from);
    let current_retired = table(realm).and_then(|t| t.entries.get(realm.current_realm as usize)?.as_ref()?.retired.clone());
    // A node keeps the realm it was created in: one moving to a document of
    // another realm before any script saw it gets its wrapper (from its
    // creation realm) now.
    if let Some((src, src_sample)) = source.filter(|(src, _)| *src != dest) {
        for &(from, _) in moves {
            let src_ref = NodeRef { doc: src_sample.doc, node: from.node };
            let wrapped = table(realm).and_then(|t| t.entries[src].as_ref()).is_none_or(|e| e.state.try_borrow().map_or(true, |st| st.wrappers.contains_key(&src_ref)));
            if !wrapped {
                realm.in_realm(src as u16, |r| {
                    crate::host::wrap(r, src_ref);
                });
            }
        }
    }
    // Every move in this adoption has the same source and destination
    // documents. Resolve document ownership and aliases once per subtree.
    let Some(t) = table(realm) else { return };
    let Some(destination) = t.entries[dest].as_ref() else { return };
    let (destination_state, destination_serial) = (destination.state.clone(), destination.serial);
    let source_realms: Vec<_> = t.entries.iter().enumerate().filter_map(|(index, entry)| {
        let entry = entry.as_ref()?;
        let alias = relative_to(entry, first_from, current_retired.as_ref())?;
        Some((index, alias.doc, entry.state.clone()))
    }).collect();
    let removed_in_foreign_realm = removed_from_connected_tree
        && source.is_some_and(|(source, _)| source != realm.current_realm as usize);
    for &(from, to) in moves {
        let dest_ref = NodeRef { doc: dest_sample.doc, node: to.node };
        let mut upgraded = false;
        let mut failed = false;
        let mut definition = None;
        let mut wrapper = None;
        let mut listeners = Vec::new();
        let mut counts = Vec::new();
        let mut handlers = Vec::new();
        for (index, doc, state) in &source_realms {
            let from_e = NodeRef { doc: *doc, node: from.node };
            let Ok(mut st) = state.try_borrow_mut() else { continue };
            st.render.node_adopted(from_e);
            if let Some(obj) = st.wrappers.remove(&from_e) {
                wrapper = Some((*index, obj));
            }
            let mut look_up_definition = false;
            if st.ce_upgraded.remove(&from_e) {
                upgraded = true;
                let instance = st.shadow.instances.remove(&from_e);
                if definition.is_none() {
                    definition = instance;
                    look_up_definition = definition.is_none();
                }
            }
            let foreign_definition = st.shadow.foreign_defs.remove(&from_e);
            if st.ce_failed.remove(&from_e) {
                failed = true;
            }
            let key = TargetKey::Node(from_e);
            if let Some(l) = st.listeners.remove(&key) {
                for listener in &l {
                    if let Some(((_, ty), count)) = st.listener_counts.remove_entry(&(key, listener.ty.clone())) {
                        counts.push((ty, count));
                    }
                }
                listeners.extend(l);
            }
            let hs: Vec<(NodeRef, String)> = st.inline_handlers.keys().filter(|(k, _)| *k == from_e).cloned().collect();
            for k in hs {
                if let Some(h) = st.inline_handlers.remove(&k) {
                    handlers.push((k.1, h));
                }
            }
            drop(st);
            if let Some(foreign) = foreign_definition {
                definition = Some(foreign);
            } else if look_up_definition {
                definition = crate::host::with_doc(to.doc, |doc| {
                    let element = doc.element(to.node).filter(|e| e.ns == rabbithole_dom::Namespace::Html)?;
                    crate::shadow::definition_in(&state.borrow().shadow, from_e, &element.tag, doc.custom_element_is(to.node))
                });
            }
        }
        let Ok(mut st) = destination_state.try_borrow_mut() else { continue };
        if let Some((source, obj)) = wrapper {
            let target = crate::host::host_obj(realm, &Value::Object(obj)).unwrap_or(obj);
            if let Some(h) = realm.host_data_mut::<HeldNode>(target) {
                let changed_owner = h.serial != destination_serial;
                let uses_realm_roots = !crate::host::is_bridged_doc(h.node.doc) && !crate::host::is_bridged_doc(dest_ref.doc);
                h.move_to(dest_ref, destination_serial);
                if changed_owner {
                    // The creation realm's prototype stays on an adopted node.
                    // Trace its current owner separately, replacing any old edge.
                    let key = document_realm_anchor_key(realm);
                    let anchor = Value::Object(realm.realm_intrinsics(dest as u16).function_proto);
                    realm.heap.shade_value(&anchor);
                    realm.define_property(target, key, anchor, 0);
                }
                if uses_realm_roots {
                    realm.move_host_root(obj, source as u16, dest as u16);
                }
            }
            st.wrappers.insert(dest_ref, obj);
        }
        if upgraded {
            st.ce_upgraded.insert(dest_ref);
            // Removal inspected the active realm's registry. A custom
            // element owned by a different realm needs its disconnection
            // in the destination queue before adoption and connection.
            if removed_in_foreign_realm {
                st.shadow.ce_queue.push(crate::shadow::CeReaction::Disconnected(dest_ref));
            }
            if let Some(d) = definition {
                st.shadow.instances.insert(dest_ref, d.clone());
                // (The destination realm's registry may define the same
                // name differently: the element keeps its own definition.)
                if !st.shadow.global_registry.borrow().definitions.get(&d.name).is_some_and(|own| std::rc::Rc::ptr_eq(own, &d)) {
                    st.shadow.foreign_defs.insert(dest_ref, d);
                }
            }
        }
        if failed {
            st.ce_failed.insert(dest_ref);
        }
        let key = TargetKey::Node(dest_ref);
        if !listeners.is_empty() {
            st.listeners.entry(key).or_default().extend(listeners);
        }
        for (ty, c) in counts {
            *st.listener_counts.entry((key, ty)).or_insert(0) += c;
        }
        for (ty, h) in handlers {
            st.inline_handlers.insert((dest_ref, ty), h);
        }
    }
    crate::child_lists::moved(moves, dest_sample.doc, &destination_state);
}

/// Run `native` for `this` in the realm of `this`'s node wrapper (whose
/// state keeps the node's listeners, and whose documents the node belongs
/// to) when that is not the running realm: `addEventListener` of another
/// realm stores listeners with the node; Document factory methods create
/// nodes in the node document's realm (DOM "create a node"), not in the
/// realm of the method. None when the running realm is the wrapper's.
pub(crate) fn in_node_realm(realm: &mut Realm, this: &Value, args: &[Value], native: fn(&mut Realm, Value, &[Value]) -> rabbithole_js::JsResult<Value>) -> Option<rabbithole_js::JsResult<Value>> {
    let id = crate::host::host_obj(realm, this)?;
    if multi_realm(realm) && id != realm.global() {
        // The global of another realm: `EventTarget.prototype` methods of
        // a frame, called on this page's window (scripts that keep a
        // pristine copy of the natives from a hidden iframe), act on the
        // window's own listeners.
        let current = realm.current_realm;
        if let Some(owner) = (0..realm.realm_count() as u16).find(|&r| r != current && realm.realm_global(r) == id) {
            let this = this.clone();
            return Some(realm.in_realm(owner, |r| native(r, this, args)));
        }
    }
    let held = realm.host_data::<HeldNode>(id)?;
    if held.serial == active().serial || !multi_realm(realm) {
        return None;
    }
    let owner = table(realm)?.entries.iter().position(|e| e.as_ref().is_some_and(|e| e.serial == held.serial && (e.attached || e.retired.is_some())))?;
    if owner == realm.current_realm as usize {
        return None;
    }
    let this = this.clone();
    Some(realm.in_realm(owner as u16, |r| native(r, this, args)))
}

/// A callable from a retired prototype can still operate on a node in a
/// live document. Use a live node's exact owner, so the retired arena is
/// named as an auxiliary document and the live arena remains accessible.
pub(crate) fn in_adopted_node_realm(
    realm: &mut Realm,
    this: &Value,
    args: &[Value],
    node_arguments: &[Value],
    native: fn(&mut Realm, Value, &[Value]) -> rabbithole_js::JsResult<Value>,
) -> Option<rabbithole_js::JsResult<Value>> {
    if !multi_realm(realm) {
        return None;
    }
    let entries = &table(realm)?.entries;
    entries.get(realm.current_realm as usize)?.as_ref()?.retired.as_ref()?;
    let live_owner = |node: &Value| {
        let id = crate::host::host_obj(realm, node)?;
        // An inline style declaration has its own Web IDL brand, but follows
        // the element into the same live document during adoption.
        let held = realm.host_data::<HeldNode>(id).or_else(|| crate::cssom::inline_style_node(realm, id))?;
        entries.iter().position(|entry| {
            entry.as_ref().is_some_and(|entry| entry.attached && entry.serial == held.serial)
        })
    };
    let owner = live_owner(this).or_else(|| node_arguments.iter().find_map(live_owner))?;
    Some(realm.in_realm(owner as u16, |r| native(r, this.clone(), args)))
}

/// A read through a node's original prototype must follow the node
/// when it was adopted and its creation document has since retired.
/// Keep the normal entry point for all other calls, including reads
/// of nodes that still belong to the retired document.
macro_rules! node_read {
    ($read:path) => {
        |realm, this, args| {
            match $crate::agent::in_adopted_node_realm(realm, &this, args, &[], $read) {
                Some(result) => result,
                None => $read(realm, this, args),
            }
        }
    };
}
pub(crate) use node_read;

/// The document of a realm sharing an agent went away (its host is
/// dropped while other realms live on): its listeners and timers are
/// released, also from the targets that keep them (what else calls back
/// stays rooted with the realm). The realm's objects stay usable, its
/// nodes are those of its retired document.
pub(crate) fn release_document(realm: &mut Realm, state: &Rc<RefCell<HostState>>) {
    let Ok(mut st) = state.try_borrow_mut() else { return };
    crate::host::unlink_listeners(realm, &st);
    st.focused = None;
    st.listeners.clear();
    st.listener_counts.clear();
    st.inline_handlers.clear();
    st.timers.clear();
    st.rafs.clear();
    // Nothing serves these once the document is gone, and their roots
    // would keep the realm, which keeps this state.
    let imports = st.modules.take_imports();
    let reactions = std::mem::take(&mut st.shadow.ce_queue);
    drop(st);
    drop((imports, reactions));
}

/// The host objects that live with the realm of `st`: its setup's roots, node wrappers and prototypes.
fn host_objects(st: &HostState) -> std::collections::HashSet<rabbithole_js::ObjectId> {
    let mut own: std::collections::HashSet<rabbithole_js::ObjectId> = st.own_roots.iter().copied().collect();
    own.extend(st.wrappers.values().copied());
    own.extend(st.protos.values().copied());
    own.extend(st.child_lists.values().map(|list| list.array));
    own.insert(st.root_array);
    own.insert(st.document_obj);
    own
}

/// The roots that the setup of the realm `serial` left from `start` on, without
/// those of other realms made meanwhile (a frame's setup can need the realm of
/// its parent): these must outlive this one.
pub(crate) fn setup_roots(realm: &Realm, start: usize, serial: u64) -> Vec<rabbithole_js::ObjectId> {
    let table = table(realm);
    // (The first realm of an agent makes the map of live ranges, which stays with the agent.)
    let mut others: std::collections::HashSet<rabbithole_js::ObjectId> = table.and_then(|table| table.live_range_states).into_iter().collect();
    for entry in table.iter().flat_map(|table| table.entries.iter().flatten()).filter(|entry| entry.serial > serial) {
        others.extend(host_objects(&entry.state.borrow()));
    }
    realm.extra_roots.get(start..).unwrap_or(&[]).iter().filter_map(|v| v.as_object()).filter(|id| !others.contains(id)).collect()
}

/// The host of realm `index` is gone: the realm (and the host objects that
/// live with it: its setup's roots, node wrappers, prototypes) lives on
/// only while something can still run its code (see
/// `Realm::set_realm_weak`).
pub(crate) fn make_weak(realm: &mut Realm, index: u16, state: &Rc<RefCell<HostState>>) {
    let Ok(st) = state.try_borrow() else { return };
    let own = host_objects(&st);
    drop(st);
    realm.extra_roots.retain(|v| !v.as_object().is_some_and(|o| own.contains(&o)));
    realm.set_realm_weak(index, own.into_iter().collect());
    // What the realm keeps outside the heap until it is collected (its
    // retired document, styles, layout and frame state): counted towards
    // the next collection, so pages dropping frames in a loop collect them.
    realm.note_external_bytes(WEAK_REALM_HOST_BYTES);
}

/// Estimate of the host memory a dropped frame's realm keeps (measured at
/// about 10 MB for a small same-origin frame).
const WEAK_REALM_HOST_BYTES: isize = 8 << 20;

/// `Realm::on_realm_collected`: nothing can run a realm's code any more;
/// drop its host state.
fn on_realm_collected(realm: &mut Realm, index: u16) {
    if let Some(t) = table_mut(realm) {
        if let Some(e) = t.entries.get_mut(index as usize) {
            *e = None;
        }
    }
}
