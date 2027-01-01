//! Shadow DOM (`attachShadow`, `ShadowRoot`, slots, `slotchange`) and the
//! custom element registry with its lifecycle reactions (upgrade,
//! connected / disconnected / attributeChanged callbacks).
//!
//! The shadow trees themselves live in the DOM crate (`Document::
//! attach_shadow`, flat-tree helpers) so style and layout render them.

use crate::host::*;
use crate::node::{self, ChildListChange};
use rabbithole_dom::{valid_custom_element_name, CustomElementRegistry as RegistryBinding, Document, DocumentWeak, NodeId, ShadowInfo, StableNode};
use rabbithole_js::{JsResult, ObjectId, PropertyKey, Realm, Root, Value, CONFIGURABLE, ENUMERABLE};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

const ACC: u8 = CONFIGURABLE | ENUMERABLE;

/// A queued custom element reaction (run by [`drain_ce_reactions`]).
#[derive(Debug)]
pub enum CeReaction {
    Upgrade {
        node: NodeRef,
        target: StableNode,
        definition: Rc<CeDefinition>,
        keepalive: Root,
    },
    /// Connection of an element that was already custom when inserted.
    Connected(NodeRef),
    Disconnected(NodeRef),
    Moved(NodeRef),
    /// Moved from document `.1` to document `.2` (document ids).
    Adopted(NodeRef, u32, u32),
    Attr(NodeRef, String, Option<String>, Option<String>),
}

impl CeReaction {
    fn upgrade(realm: &mut Realm, node: NodeRef, definition: Rc<CeDefinition>) -> Self {
        let target = with_doc(node.doc, |doc| doc.stable_node(node.node));
        let keepalive = realm.root_object(definition.keepalive);
        Self::Upgrade { node, target, definition, keepalive }
    }

    fn target_mut(&mut self) -> &mut NodeRef {
        match self {
            Self::Upgrade { node, .. } | Self::Connected(node) | Self::Disconnected(node) | Self::Moved(node)
            | Self::Adopted(node, ..) | Self::Attr(node, ..) => node,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum LifecycleCallback {
    Connected,
    Disconnected,
    ConnectedMove,
    Adopted,
    AttributeChanged,
}

impl LifecycleCallback {
    const ALL: [Self; 5] = [Self::Connected, Self::Disconnected, Self::ConnectedMove, Self::Adopted, Self::AttributeChanged];

    fn name(self) -> &'static str {
        match self {
            Self::Connected => "connectedCallback",
            Self::Disconnected => "disconnectedCallback",
            Self::ConnectedMove => "connectedMoveCallback",
            Self::Adopted => "adoptedCallback",
            Self::AttributeChanged => "attributeChangedCallback",
        }
    }
}

/// A custom element definition. It retains the lifecycle callbacks read
/// at definition time, even if the prototype changes later.
#[derive(Debug)]
pub struct CeDefinition {
    pub name: String,
    pub ctor: Value,
    pub extends: Option<String>,
    pub observed: Vec<String>,
    callbacks: [Option<Value>; LifecycleCallback::ALL.len()],
    /// Ordinary JS edges keep the callbacks and constructor with their
    /// registry or any reachable instance. A retired realm can then die
    /// once neither is reachable from another realm.
    keepalive: ObjectId,
    instance_key: PropertyKey,
    /// `static disabledFeatures` contains "shadow": no attachShadow().
    pub disable_shadow: bool,
}

impl CeDefinition {
    pub(crate) fn call_callback(&self, realm: &mut Realm, element: &Value, callback: LifecycleCallback, args: &[Value]) {
        if let Some(function) = &self.callbacks[callback as usize] {
            if let Err(error) = realm.call(function.clone(), element.clone(), args) {
                report_callback_exception(realm, function.as_object().expect("registered callback"), error, callback.name());
            }
        }
    }

    pub(crate) fn retain_on_instance(&self, realm: &mut Realm, instance: ObjectId) {
        realm.define_property(instance, self.instance_key.clone(), Value::Object(self.keepalive), 0);
    }

    pub(crate) fn clear_from_instance(&self, realm: &mut Realm, instance: ObjectId) {
        let edge = realm.get_own_property(instance, &self.instance_key);
        if edge.is_some_and(|edge| edge.value.as_object() == Some(self.keepalive)) {
            realm.define_property(instance, self.instance_key.clone(), Value::Null, 0);
        }
    }
}

/// Read the definition retained by this instance. Its original realm may
/// outlive its document and the instance may now belong to another document.
pub(crate) fn instance_is_form_associated(realm: &mut Realm, instance: ObjectId) -> bool {
    let key = PropertyKey::Symbol(crate::agent::custom_element_definition_key(realm));
    realm.get_own_property(instance, &key)
        .and_then(|property| property.value.as_object())
        .is_some_and(|definition| {
            realm.get_own_property(definition, &PropertyKey::str("formAssociated")).is_some()
        })
}

#[derive(Default)]
pub(crate) struct RegistryDefinitions {
    pub definitions: HashMap<String, std::rc::Rc<CeDefinition>>,
    waiters: HashMap<String, (ObjectId, ObjectId)>,
    defining: bool,
}

struct Registry {
    definitions: Rc<RefCell<RegistryDefinitions>>,
    object: ObjectId,
    references: ObjectId,
    scoped: Option<u64>,
    agent: *const Realm,
    /// Arena identity prevents navigation from replacing an associated document.
    documents: RefCell<Vec<(DocumentWeak, HeldNode)>>,
}

/// Registry selected by the element when an upgrade starts. A registry in
/// another heap cannot contain a constructor of this heap.
pub(crate) struct ConstructionRegistry {
    pub(crate) binding: RegistryBinding,
    registry: Option<Rc<Registry>>,
    _root: Option<Root>,
}

impl ConstructionRegistry {
    pub(crate) fn definition(&self, queued: &CeDefinition, constructor: ObjectId) -> Option<Rc<CeDefinition>> {
        let registry = self.registry.as_ref()?.definitions.borrow();
        let matches = |definition: &&Rc<CeDefinition>| definition.ctor.as_object() == Some(constructor);
        registry.definitions.get(&queued.name).filter(matches)
            .or_else(|| registry.definitions.values().find(matches)).cloned()
    }
}

rabbithole_tls::thread_local! {
    static SCOPED_REGISTRIES: RefCell<HashMap<u64, Weak<Registry>>> = RefCell::default();
}

impl Drop for Registry {
    fn drop(&mut self) {
        if let Some(id) = self.scoped {
            let _ = SCOPED_REGISTRIES.try_with(|registries| registries.borrow_mut().remove(&id));
        }
    }
}

#[derive(Default)]
pub struct ShadowState {
    pub ce_queue: Vec<CeReaction>,
    pub(crate) global_registry: std::rc::Rc<std::cell::RefCell<RegistryDefinitions>>,
    /// Definition of each constructed element, independent of later `is`
    /// attribute changes and of the document it moves to.
    pub instances: HashMap<NodeRef, std::rc::Rc<CeDefinition>>,
    /// Last known assigned nodes per slot (for `slotchange`).
    pub slot_cache: HashMap<NodeRef, Vec<NodeId>>,
    /// Shadow roots whose slot assignment may have changed.
    pub slots_dirty: Vec<NodeRef>,
    /// Manually assigned nodes (`slotAssignment: "manual"`).
    pub manual: HashMap<NodeRef, Vec<NodeRef>>,
    /// A `slotchange` listener exists: slot assignments are compared at
    /// each mutation (DOM "signal a slot change"), not only at the next
    /// checkpoint, so slots that change and leave the tree in one task
    /// still fire.
    pub slotchange_listened: bool,
    /// Slots signalled since the last delivery, in order.
    pub signal_slots: Vec<NodeRef>,
    /// Custom elements defined in another realm's registry and adopted into
    /// one of this realm's documents (same-origin frames): an element keeps
    /// its definition.
    pub foreign_defs: HashMap<NodeRef, std::rc::Rc<CeDefinition>>,
}

fn sstate<R>(f: impl FnOnce(&mut ShadowState) -> R) -> R {
    let st = state();
    let mut st = st.borrow_mut();
    f(&mut st.shadow)
}

// ------------------------------------------------------------- helpers

pub(crate) fn is_shadow_root(n: NodeRef) -> bool {
    with_doc(n.doc, |doc| doc.is_shadow_root(n.node))
}

pub(crate) fn shadow_info(root: NodeRef) -> Option<ShadowInfo> {
    with_doc(root.doc, |doc| doc.shadow_info.get(&root.node).copied())
}

/// The definition that applies to element `n` (autonomous by tag, or a
/// customized built-in through `is`).
pub(crate) fn definition_for(n: NodeRef) -> Option<std::rc::Rc<CeDefinition>> {
    if let Some(def) = sstate(|s| s.instances.get(&n).cloned()) {
        return Some(def);
    }
    with_doc(n.doc, |doc| definition_at(doc, n))
}

fn definition_at(doc: &Document, n: NodeRef) -> Option<std::rc::Rc<CeDefinition>> {
    let element = doc.element(n.node).filter(|el| el.ns == rabbithole_dom::Namespace::Html)?;
    let is = doc.custom_element_is(n.node);
    match doc.custom_element_registry(n.node) {
        RegistryBinding::Scoped(id) => {
            let registry = scoped_registry(id)?;
            let definition = lookup_definition(&registry.definitions.borrow(), &element.tag, is);
            definition
        }
        RegistryBinding::Global => sstate(|s| definition_in(s, n, &element.tag, is)),
        RegistryBinding::Null { .. } => None,
    }
}

pub(crate) fn any_definitions() -> bool {
    sstate(|s| !s.global_registry.borrow().definitions.is_empty() || !s.foreign_defs.is_empty())
        || SCOPED_REGISTRIES.with(|registries| {
            registries.borrow().values().filter_map(Weak::upgrade)
                .any(|registry| registry.agent == crate::agent::active().agent && !registry.definitions.borrow().definitions.is_empty())
        })
}

/// The definition of custom element `n` in a realm's shadow state: its
/// own (adopted from another realm), else its registry's by name.
pub(crate) fn definition_in(s: &ShadowState, n: NodeRef, tag: &str, is: Option<&str>) -> Option<std::rc::Rc<CeDefinition>> {
    if let Some(d) = s.foreign_defs.get(&n) {
        return Some(d.clone());
    }
    lookup_definition(&s.global_registry.borrow(), tag, is)
}

fn lookup_definition(registry: &RegistryDefinitions, tag: &str, is: Option<&str>) -> Option<Rc<CeDefinition>> {
    match registry.definitions.get(tag) {
        Some(d) if d.extends.is_none() => Some(d.clone()),
        _ => is.and_then(|is| registry.definitions.get(is)).filter(|d| d.extends.as_deref() == Some(tag)).cloned(),
    }
}

pub(crate) fn parser_constructs_element(doc: &Document, n: NodeId) -> bool {
    doc.is_connected(n) && definition_at(doc, NodeRef::main(n)).is_some()
}

/// Connected to its document (the main one, a frame's, or one created by
/// script: custom element callbacks run in all of them).
fn is_connected(n: NodeRef) -> bool {
    with_doc(n.doc, |doc| doc.is_connected(n.node))
}

/// Elements of the shadow-including subtree rooted at `n`.
fn subtree_elements(n: NodeRef) -> Vec<NodeRef> {
    with_doc(n.doc, |doc| doc.shadow_including_descendants(n.node).into_iter().filter(|&d| doc.element(d).map(|e| !e.tag.starts_with('#')).unwrap_or(false)).map(|d| NodeRef { doc: n.doc, node: d }).collect())
}

// ------------------------------------------------- mutation notifications

/// Called for every child-list mutation (from `node::record_child_list`):
/// queue custom element reactions and slot re-assignment checks.
pub(crate) fn on_child_list(realm: &mut Realm, parent: NodeRef, added: &[NodeRef], removed: &[NodeRef], change: ChildListChange) -> bool {
    let moving = change == ChildListChange::Move;
    let cloned = change == ChildListChange::ClonedReplacement;
    let defs = !moving && any_definitions();
    let has_shadow = with_doc(parent.doc, |doc| !doc.shadow_roots.is_empty());
    if !defs && !has_shadow {
        return false;
    }
    let connected = is_connected(parent);
    if defs && (connected || cloned) {
        let mut q = Vec::new();
        if connected {
            for r in removed {
                for e in subtree_elements(*r) {
                    if state().borrow().ce_upgraded.contains(&e) {
                        q.push(CeReaction::Disconnected(e));
                    }
                }
            }
        }
        let removal_count = q.len();
        for a in added {
            for e in subtree_elements(*a) {
                // (Elements of documents without a browsing context are not
                // upgraded there; those already upgraded get callbacks.)
                if connected && state().borrow().ce_upgraded.contains(&e) {
                    q.push(CeReaction::Connected(e));
                } else if e.doc == 0 {
                    if let Some(definition) = definition_for(e) {
                        q.push(CeReaction::upgrade(realm, e, definition));
                    }
                }
            }
        }
        if cloned {
            // Cloning enqueues upgrades before replace-all enqueues the old
            // children's disconnections. A connected clone's upgrade also
            // delivers its connection before moving to the next element.
            q.rotate_left(removal_count);
        }
        if !q.is_empty() {
            sstate(|s| s.ce_queue.extend(q));
        }
    }
    if has_shadow {
        if (!added.is_empty() || !removed.is_empty()) && with_doc(parent.doc, |doc| {
            doc.is_element(parent.node, "slot") && doc.containing_shadow_root(parent.node).is_some()
                && doc.assigned_nodes(parent.node).is_empty()
        }) {
            signal_slot(parent);
        }
        // Children of a host changed → its slots; slots added/removed inside
        // a shadow tree → that tree's slots.
        let roots: Vec<NodeId> = with_doc(parent.doc, |doc| {
            let mut v = Vec::new();
            if let Some(r) = doc.shadow_root(parent.node) {
                v.push(r);
            }
            if let Some(r) = doc.containing_shadow_root(parent.node) {
                let touches_slot = added.iter().chain(removed).any(|n| doc.descendants(n.node).any(|d| doc.is_element(d, "slot")));
                if touches_slot {
                    v.push(r);
                }
            }
            v
        });
        let eager = sstate(|s| s.slotchange_listened);
        if eager {
            // Slots leaving a shadow tree lose their assigned nodes.
            let gone: Vec<NodeRef> = with_doc(parent.doc, |doc| {
                let old_root = doc.containing_shadow_root(parent.node);
                if old_root.is_none() {
                    return Vec::new();
                }
                removed.iter().flat_map(|n| doc.descendants(n.node)
                    .filter(|&d| doc.is_element(d, "slot") && (!moving || doc.containing_shadow_root(d) != old_root))
                    .map(|d| NodeRef { doc: parent.doc, node: d }).collect::<Vec<_>>()).collect()
            });
            for slot in gone {
                let had = sstate(|s| s.slot_cache.insert(slot, Vec::new())).is_some_and(|v| !v.is_empty());
                if had {
                    signal_slot(slot);
                }
            }
        }
        for r in roots {
            let root = NodeRef { doc: parent.doc, node: r };
            if eager { signal_changed_slots(root) } else { mark_slots_dirty(root) }
        }
    }
    has_shadow
}

/// Connected-move steps queue work in shadow-including tree order. Each
/// custom element falls back to one disconnect/connect pair if no dedicated
/// callback was registered.
pub(crate) fn queue_moved(root: NodeRef) {
    if !any_definitions() || !is_connected(root) {
        return;
    }
    let moved = subtree_elements(root);
    let host = state();
    let mut st = host.borrow_mut();
    for element in moved {
        if st.ce_upgraded.contains(&element) {
            st.shadow.ce_queue.push(CeReaction::Moved(element));
            rabbithole_js::request_post_native();
        }
    }
}

/// DOM "signal a slot change" for `slot`.
fn signal_slot(slot: NodeRef) {
    sstate(|s| {
        if !s.signal_slots.contains(&slot) {
            s.signal_slots.push(slot);
        }
    });
}

/// Compare the slots of shadow root `root` with their last known assigned
/// nodes now, signalling those that changed.
fn signal_changed_slots(root: NodeRef) {
    let slots: Vec<(NodeRef, Vec<NodeId>)> = with_doc(root.doc, |doc| {
        if !doc.is_shadow_root(root.node) {
            return Vec::new();
        }
        doc.descendants(root.node).filter(|&d| doc.is_element(d, "slot")).map(|s| (NodeRef { doc: root.doc, node: s }, doc.assigned_nodes(s))).collect()
    });
    for (slot, now) in slots {
        let prev = sstate(|s| s.slot_cache.insert(slot, now.clone())).unwrap_or_default();
        if prev != now {
            signal_slot(slot);
        }
    }
}

/// A `slotchange` listener was added: from now on assignments are compared
/// eagerly (the roots changed so far are brought up to date first).
pub(crate) fn note_slotchange_listener() {
    let first = sstate(|s| !std::mem::replace(&mut s.slotchange_listened, true));
    if first {
        let dirty = sstate(|s| std::mem::take(&mut s.slots_dirty));
        for root in dirty {
            signal_changed_slots(root);
        }
    }
}

/// Called after an attribute change.
pub(crate) fn on_attribute(n: NodeRef, name: &str, old: Option<String>, new: Option<&str>) {
    if name == "type" && old.as_deref() != new {
        crate::input_value::type_changed(n, old.as_deref(), new);
    }
    if (name == "crossorigin" || name == "referrerpolicy") && n.doc == 0 {
        crate::element::img_fetch_attribute_changed(n, name, old.as_deref(), new);
    }
    if name == "nonce" {
        crate::reflect::nonce_attribute_changed(n, new);
    }
    if state().borrow().ce_upgraded.contains(&n) {
        // Only observed attributes get a reaction (checked again when it runs).
        let observed = definition_for(n).map(|d| d.observed.iter().any(|o| o.as_str() == name || o.eq_ignore_ascii_case(name))).unwrap_or(false);
        if observed {
            sstate(|s| s.ce_queue.push(CeReaction::Attr(n, name.to_string(), old.clone(), new.map(|v| v.to_string()))));
            rabbithole_js::request_post_native();
        }
    }
    if name == "slot" || name == "name" {
        let root = with_doc(n.doc, |doc| {
            if doc.shadow_roots.is_empty() {
                return None;
            }
            if name == "slot" {
                doc.parent(n.node).and_then(|p| doc.shadow_root(p))
            } else if doc.is_element(n.node, "slot") {
                doc.containing_shadow_root(n.node)
            } else {
                None
            }
        });
        if let Some(r) = root {
            let root = NodeRef { doc: n.doc, node: r };
            if sstate(|s| s.slotchange_listened) { signal_changed_slots(root) } else { mark_slots_dirty(root) }
            rabbithole_js::request_post_native();
        }
    }
}

/// Move pending reactions to the adopted wrappers and queue adoption.
pub(crate) fn queue_adopted(moves: &[(NodeRef, NodeRef)]) {
    let st = state();
    let mut st = st.borrow_mut();
    if !st.shadow.ce_queue.is_empty() {
        let identities: HashMap<_, _> = moves.iter().copied().collect();
        for reaction in &mut st.shadow.ce_queue {
            let target = reaction.target_mut();
            if let Some(&repointed) = identities.get(target) {
                *target = repointed;
            }
        }
    }
    for (from, to) in moves {
        if st.ce_upgraded.contains(to) {
            st.shadow.ce_queue.push(CeReaction::Adopted(*to, from.doc, to.doc));
            rabbithole_js::request_post_native();
        }
    }
}

/// Construct the element whose start tag just paused a script-created
/// parser. The provisional token node has not been reported to observers.
/// The constructor sees the preceding tree, before this element, its
/// attributes, or its following content enter it.
pub(crate) fn parser_construct_element(realm: &mut Realm, node: NodeId) {
    let n = NodeRef::main(node);
    let Some(def) = definition_for(n) else { return };
    let (parent, before) = with_doc(0, |doc| (doc.parent(node), doc.next_sibling(node)));
    let el = construct_parser_token(realm, n, &def, false);
    let _el_root = realm.root(el.clone());
    let live_node = node_of(realm, &el).unwrap_or(n);
    if let Some(parent) = parent.filter(|_| live_node == n) {
        with_doc(0, |doc| {
            if doc.parent(node).is_none() {
                let before = before.filter(|&sibling| doc.parent(sibling) == Some(parent));
                doc.insert_before(parent, node, before);
            }
        });
    }
}

/// Construct a parser token before exposing its attributes or connection.
fn construct_parser_token(realm: &mut Realm, n: NodeRef, def: &Rc<CeDefinition>, directly_construct: bool) -> Value {
    let attributes = with_doc(n.doc, |doc| {
        let attributes = doc.element(n.node).expect("parser custom element").attrs.clone();
        doc.detach(n.node);
        for (name, _) in &attributes {
            doc.set_attr(n.node, name, None);
        }
        attributes
    });
    state().borrow_mut().throw_on_dynamic_markup += 1;
    let el = if directly_construct {
        crate::host::construct_autonomous_parser_element(realm, n, def)
    } else {
        crate::host::upgrade_custom_element(realm, n, def, true)
    };
    let _el_root = realm.root(el.clone());
    let live_node = node_of(realm, &el).unwrap_or(n);
    for (name, value) in attributes {
        crate::element::set_attribute(realm, live_node, &name, Some(&value));
    }
    drain_ce_reactions(realm);
    state().borrow_mut().throw_on_dynamic_markup -= 1;
    el
}

/// The initial load already has an allocated DOM snapshot. For a token
/// after the defining script, stage its original children separately so
/// construction, attributes and connection run before its contents arrive.
fn construct_snapshot_element(realm: &mut Realm, n: NodeRef, def: &Rc<CeDefinition>) -> bool {
    if !crate::host::is_later_parser_snapshot_node(n) {
        return false;
    }
    let host = state();
    let snapshot = {
        let host = host.borrow();
        // Lookup and collection code can create a wrapper for a pre-parsed
        // token. Wrapper identity is independent from construction state.
        if host.ce_upgraded.contains(&n) || host.ce_failed.contains(&n) {
            return false;
        }
        with_doc(n.doc, |doc| {
            // These are already-visible positions in the snapshot. Its
            // temporary removal must not collapse their boundary offsets.
            if doc.has_live_positions() {
                return None;
            }
            let parent = doc.parent(n.node)?;
            let before = doc.next_sibling(n.node);
            let mut children = Vec::new();
            let mut next = None;
            let mut child = doc.last_child(n.node);
            while let Some(node) = child {
                child = doc.prev_sibling(node);
                let child = NodeRef { doc: n.doc, node };
                if node > n.node && node < host.parser_snapshot_nodes && !host.wrappers.contains_key(&child) {
                    children.push((child, next));
                    doc.detach(node);
                } else {
                    next = Some(node);
                }
            }
            // A retained wrapper or declarative shadow root already has
            // observable identity in the snapshot. Upgrade it in place.
            let directly_construct = doc.is_html && def.extends.is_none()
                && doc.custom_element_registry(n.node) == RegistryBinding::Global
                && !host.wrappers.contains_key(&n)
                && crate::agent::table(realm).is_none_or(|agent| agent.ce_constructing.is_empty())
                && doc.shadow_root(n.node).is_none();
            Some((parent, before, children, directly_construct))
        })
    };
    let Some((parent, before, children, directly_construct)) = snapshot else { return false };
    let previous_cursor = host.borrow_mut().parser_snapshot_cursor.replace(n.node);
    crate::child_lists::parser_moved(realm);

    let el = construct_parser_token(realm, n, def, directly_construct);
    let _el_root = realm.root(el.clone());
    let live_node = node_of(realm, &el).unwrap_or(n);
    if live_node == n || directly_construct && live_node.doc == n.doc {
        // A customized built-in constructor can insert itself elsewhere.
        // The parser still inserts the token at its original location.
        node::remove_node(realm, live_node);
        let inserted = with_doc(n.doc, |doc| {
            let before = before.filter(|&sibling| doc.parent(sibling) == Some(parent));
            doc.insert_before(parent, live_node.node, before);
            doc.parent(live_node.node) == Some(parent)
        });
        if inserted {
            node::record_child_list(realm, NodeRef { doc: n.doc, node: parent }, vec![live_node], Vec::new());
            drain_ce_reactions(realm);
        }
    }
    for (child, before) in children.into_iter().rev() {
        // Re-read the wrapper, since connection may have adopted the token.
        let live_node = node_of(realm, &el).unwrap_or(n);
        let child = node::adopt(realm, child, live_node.doc);
        let inserted = with_doc(live_node.doc, |doc| {
            let before = before.filter(|&sibling| live_node.doc == n.doc && doc.parent(sibling) == Some(live_node.node));
            doc.insert_before(live_node.node, child.node, before);
            doc.parent(child.node) == Some(live_node.node)
        });
        if inserted {
            node::record_child_list(realm, live_node, vec![child], Vec::new());
        }
    }
    host.borrow_mut().parser_snapshot_cursor = previous_cursor;
    crate::child_lists::parser_moved(realm);
    true
}

pub(crate) fn queue_upgrades(realm: &mut Realm, n: NodeRef) {
    if !any_definitions() || (n.doc != 0 && !with_doc(n.doc, |doc| doc.has_custom_element_registry_associations())) {
        return;
    }
    let mut q = Vec::new();
    for e in subtree_elements(n) {
        let eligible = e.doc == 0 || with_doc(e.doc, |doc| matches!(doc.custom_element_registry(e.node), RegistryBinding::Scoped(_)));
        if eligible {
            if let Some(definition) = definition_for(e) {
                q.push(CeReaction::upgrade(realm, e, definition));
            }
        }
    }
    sstate(|s| s.ce_queue.extend(q));
}

fn mark_slots_dirty(root: NodeRef) {
    sstate(|s| {
        if !s.slots_dirty.contains(&root) {
            s.slots_dirty.push(root);
        }
    });
}

// ------------------------------------------------------- reactions

fn ready_ce_reactions(realm: &Realm) -> Vec<CeReaction> {
    let pending = sstate(|state| std::mem::take(&mut state.ce_queue));
    let Some(agent) = crate::agent::table(realm) else { return pending };
    if agent.ce_constructing.is_empty() || pending.is_empty() {
        return pending;
    }
    let constructing: Vec<_> = agent.ce_constructing.iter()
        .filter_map(|entry| node_of(realm, &Value::Object(entry.wrapper)))
        .collect();
    let mut ready = Vec::new();
    let mut deferred = Vec::new();
    for mut reaction in pending {
        if constructing.contains(reaction.target_mut()) {
            deferred.push(reaction);
        } else {
            ready.push(reaction);
        }
    }
    sstate(|state| state.ce_queue.extend(deferred));
    ready
}

enum CallbackArguments {
    None,
    Adoption(Root, Root),
    Attribute(String, Option<String>, Option<String>),
}

enum ReadyReaction {
    Upgrade {
        target: StableNode,
        definition: Rc<CeDefinition>,
        keepalive: Root,
    },
    Callback {
        element: Root,
        definition: Rc<CeDefinition>,
        name: LifecycleCallback,
        arguments: CallbackArguments,
    },
}

impl ReadyReaction {
    fn prepare(realm: &mut Realm, reaction: CeReaction) -> Option<Self> {
        let (node, name) = match reaction {
            CeReaction::Upgrade { target, definition, keepalive, .. } => {
                return Some(Self::Upgrade { target, definition, keepalive });
            }
            CeReaction::Connected(node) => (node, LifecycleCallback::Connected),
            CeReaction::Disconnected(node) => (node, LifecycleCallback::Disconnected),
            CeReaction::Moved(node) => (node, LifecycleCallback::ConnectedMove),
            CeReaction::Adopted(node, ..) => (node, LifecycleCallback::Adopted),
            CeReaction::Attr(node, ..) => (node, LifecycleCallback::AttributeChanged),
        };
        if !state().borrow().ce_upgraded.contains(&node) {
            return None;
        }
        let definition = definition_for(node)?;
        let has_callback = |name| definition.callbacks[name as usize].is_some();
        if !has_callback(name) && !(matches!(name, LifecycleCallback::ConnectedMove)
            && (has_callback(LifecycleCallback::Disconnected) || has_callback(LifecycleCallback::Connected))) {
            return None;
        }
        if let CeReaction::Attr(_, attribute, ..) = &reaction {
            if !definition.observed.iter().any(|name| name.eq_ignore_ascii_case(attribute)) {
                return None;
            }
        }
        // A callback earlier in the batch can adopt this wrapper or retire
        // a document it uses. Keep the receiver and arguments until delivery.
        let element = wrap(realm, node);
        let element = realm.root_object(element.as_object()?);
        let arguments = match reaction {
            CeReaction::Adopted(_, from, to) => {
                let old_doc = wrap(realm, NodeRef { doc: from, node: Document::ROOT });
                let old_doc = realm.root(old_doc);
                let new_doc = wrap(realm, NodeRef { doc: to, node: Document::ROOT });
                CallbackArguments::Adoption(old_doc, realm.root(new_doc))
            }
            CeReaction::Attr(_, attribute, old, new) => CallbackArguments::Attribute(attribute, old, new),
            _ => CallbackArguments::None,
        };
        Some(Self::Callback { element, definition, name, arguments })
    }

    fn receiver(&self) -> Option<ObjectId> {
        match self {
            Self::Upgrade { .. } => None,
            Self::Callback { element, .. } => element.object(),
        }
    }

    fn invoke(self, realm: &mut Realm) {
        let (element, definition, name, arguments) = match self {
            Self::Upgrade { target, definition, keepalive: _keepalive } => {
                if let Some(node) = resolve_node_location(realm, &target.location()) {
                    invoke_upgrade(realm, node, &definition);
                }
                return;
            }
            Self::Callback { element, definition, name, arguments } => (element, definition, name, arguments),
        };
        let callback = |realm: &mut Realm, name, args: &[Value]| definition.call_callback(realm, &element.value(), name, args);
        match arguments {
            CallbackArguments::Adoption(old, new) => callback(realm, name, &[old.value(), new.value()]),
            CallbackArguments::Attribute(attribute, old, new) => {
                let v = |value: Option<String>| value.as_deref().map(Value::str).unwrap_or(Value::Null);
                callback(realm, name, &[Value::str(&attribute), v(old), v(new), Value::Null]);
            }
            CallbackArguments::None => {
                if matches!(name, LifecycleCallback::ConnectedMove) && definition.callbacks[name as usize].is_none() {
                    callback(realm, LifecycleCallback::Disconnected, &[]);
                    callback(realm, LifecycleCallback::Connected, &[]);
                } else {
                    callback(realm, name, &[]);
                }
            }
        }
    }
}

fn invoke_upgrade(realm: &mut Realm, node: NodeRef, definition: &Rc<CeDefinition>) {
    // A descendant can have been upgraded by an earlier reaction.
    let already_processed = {
        let host = state();
        let host = host.borrow();
        host.ce_upgraded.contains(&node) || host.ce_failed.contains(&node)
    };
    if already_processed {
        return;
    }
    let connected = is_connected(node);
    if connected && construct_snapshot_element(realm, node, definition) {
        return;
    }
    let element = crate::host::upgrade_custom_element(realm, node, definition, false);
    if connected {
        let live_node = node_of(realm, &element).unwrap_or(node);
        if state().borrow().ce_upgraded.contains(&live_node) {
            definition.call_callback(realm, &element, LifecycleCallback::Connected, &[]);
        }
    }
}

type ReactionBatch = Rc<RefCell<VecDeque<ReadyReaction>>>;

#[derive(Clone, Default)]
pub(crate) struct ActiveCeBatches(Rc<RefCell<Vec<ReactionBatch>>>);

struct ActiveCeBatch {
    stack: ActiveCeBatches,
    reactions: ReactionBatch,
}

impl ActiveCeBatch {
    fn new(stack: ActiveCeBatches, reactions: VecDeque<ReadyReaction>) -> Self {
        let reactions = Rc::new(RefCell::new(reactions));
        stack.0.borrow_mut().push(reactions.clone());
        Self { stack, reactions }
    }

    fn next(&self) -> Option<ReadyReaction> {
        let receiver = self.reactions.borrow().front()?.receiver();
        if let Some(receiver) = receiver {
            let batches = self.stack.0.borrow();
            for batch in batches.iter().take_while(|batch| !Rc::ptr_eq(batch, &self.reactions)) {
                let mut reactions = batch.borrow_mut();
                if let Some(index) = reactions.iter().position(|reaction| reaction.receiver() == Some(receiver)) {
                    // The new callback stays pending while the earlier one
                    // runs, so a third level of reentry still finds it.
                    return reactions.remove(index);
                }
            }
        }
        self.reactions.borrow_mut().pop_front()
    }
}

impl Drop for ActiveCeBatch {
    fn drop(&mut self) {
        let batch = self.stack.0.borrow_mut().pop();
        debug_assert!(batch.as_ref().is_some_and(|batch| Rc::ptr_eq(batch, &self.reactions)));
    }
}

/// Run queued custom element reactions (upgrades and callbacks).
pub(crate) fn drain_ce_reactions(realm: &mut Realm) {
    crate::child_lists::follow(realm);
    for _ in 0..64 {
        let pending = ready_ce_reactions(realm);
        if pending.is_empty() {
            break;
        }
        let reactions: VecDeque<_> = pending.into_iter().filter_map(|reaction| ReadyReaction::prepare(realm, reaction)).collect();
        if reactions.is_empty() {
            continue;
        }
        let stack = crate::agent::table(realm).map(|agent| agent.ce_active_batches.clone()).unwrap_or_default();
        let batch = ActiveCeBatch::new(stack, reactions);
        while let Some(reaction) = batch.next() {
            reaction.invoke(realm);
        }
    }
}

/// Snapshot the signalled slots before delivering mutation observers.
pub(crate) fn take_slot_changes() -> Vec<NodeRef> {
    let roots = sstate(|s| std::mem::take(&mut s.slots_dirty));
    let mut changed: Vec<NodeRef> = Vec::new();
    for root in roots {
        let slots: Vec<(NodeRef, Vec<NodeId>)> = with_doc(root.doc, |doc| {
            if !doc.is_shadow_root(root.node) {
                return Vec::new();
            }
            doc.descendants(root.node).filter(|&d| doc.is_element(d, "slot")).map(|s| (NodeRef { doc: root.doc, node: s }, doc.assigned_nodes(s))).collect()
        });
        for (slot, now) in slots {
            let prev = sstate(|s| s.slot_cache.insert(slot, now.clone())).unwrap_or_default();
            if prev != now {
                changed.push(slot);
            }
        }
    }
    let signalled = sstate(|s| std::mem::take(&mut s.signal_slots));
    for slot in signalled {
        if !changed.contains(&slot) {
            changed.push(slot);
        }
    }
    changed
}

pub(crate) fn dispatch_slot_changes(realm: &mut Realm, changed: Vec<NodeRef>) {
    for slot in changed {
        crate::events::dispatch(realm, TargetKey::Node(slot), "slotchange", crate::EventInit::simple(true, false), false);
    }
}

/// Deliver pending `slotchange` events at a host checkpoint.
pub(crate) fn check_slots(realm: &mut Realm) {
    dispatch_slot_changes(realm, take_slot_changes());
}

pub(crate) fn has_pending_slot_checks() -> bool {
    sstate(|s| !s.slots_dirty.is_empty() || !s.signal_slots.is_empty())
}

pub(crate) fn has_pending_reactions() -> bool {
    sstate(|s| !s.ce_queue.is_empty())
}

// --------------------------------------------------------- attachShadow

fn e_attach_shadow(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "attachShadow")?;
    let init = arg(args, 0);
    let mode = dict_str(realm, &init, "mode")?;
    let open = match mode.as_deref() {
        Some("open") => true,
        Some("closed") => false,
        _ => return Err(realm.throw_type_error("Failed to execute 'attachShadow' on 'Element': The provided value is not a valid enum value of type ShadowRootMode.")),
    };
    let manual = match dict_str(realm, &init, "slotAssignment")?.as_deref() {
        Some("manual") => true,
        None | Some("named") => false,
        Some(_) => return Err(realm.throw_type_error("The provided slotAssignment is not a valid SlotAssignmentMode.")),
    };
    if !with_doc(n.doc, |doc| doc.can_host_shadow(n.node)) {
        return Err(crate::misc::dom_exception(realm, "NotSupportedError", &format!("Failed to execute 'attachShadow' on 'Element': This element does not support attachShadow")));
    }
    if definition_for(n).is_some_and(|d| d.disable_shadow) {
        return Err(crate::misc::dom_exception(realm, "NotSupportedError", "Failed to execute 'attachShadow' on 'Element': Shadow root is disabled for this custom element."));
    }
    // A declarative shadow root (`<template shadowrootmode>`) of the same
    // mode is taken over: emptied and returned.
    let declarative = with_doc(n.doc, |doc| doc.shadow_root(n.node).and_then(|r| doc.shadow_info.get(&r).filter(|info| info.declarative).map(|info| (r, info.open))));
    if let Some((r, was_open)) = declarative {
        if was_open == open {
            with_doc(n.doc, |doc| {
                doc.shadow_info.get_mut(&r).unwrap().declarative = false;
                doc.clear_children(r);
            });
            if n.doc == 0 {
                mark_dirty();
            }
            return Ok(wrap(realm, NodeRef { doc: n.doc, node: r }));
        }
    }
    if with_doc(n.doc, |doc| doc.shadow_root(n.node).is_some()) {
        return Err(crate::misc::dom_exception(realm, "NotSupportedError", "Failed to execute 'attachShadow' on 'Element': Shadow root cannot be created on a host which already hosts a shadow tree."));
    }
    let info = ShadowInfo {
        open, declarative: false,
        available_to_internals: state().borrow().ce_upgraded.contains(&n),
        delegates_focus: dict_bool(realm, &init, "delegatesFocus")?.unwrap_or(false),
        manual,
        clonable: dict_bool(realm, &init, "clonable")?.unwrap_or(false),
        serializable: dict_bool(realm, &init, "serializable")?.unwrap_or(false),
        keep_registry_null: false,
    };
    let reference = dict_value(realm, &init, "referenceTarget")?;
    let reference = if reference.is_nullish() { None } else { Some(realm.to_rust_string(reference)?) };
    let registry = registry_creation_option(realm, n.doc, &init, false)?;
    let root = with_doc(n.doc, |doc| {
        let root = doc.attach_shadow(n.node);
        doc.shadow_info.insert(root, info);
        doc.set_shadow_reference_target(root, reference);
        doc.set_custom_element_registry(root, registry);
        NodeRef { doc: n.doc, node: root }
    });
    if n.doc == 0 {
        mark_dirty();
    }
    Ok(wrap(realm, root))
}

fn e_shadow_root(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "shadowRoot")?;
    let root = with_doc(n.doc, |doc| doc.shadow_root(n.node));
    match root {
        Some(r) => {
            let r = NodeRef { doc: n.doc, node: r };
            if shadow_info(r).map(|i| i.open).unwrap_or(true) {
                Ok(wrap(realm, r))
            } else {
                Ok(Value::Null)
            }
        }
        None => Ok(Value::Null),
    }
}

pub(crate) fn internals_shadow_root(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &arg(args, 0), "shadowRoot")?;
    let upgraded = state().borrow().ce_upgraded.contains(&n);
    let root = with_doc(n.doc, |doc| doc.shadow_root(n.node).filter(|root| {
        // Closed root access needs a real custom element instance. An
        // open root is already visible on the target element.
        doc.shadow_info.get(root).is_none_or(|info| info.open || (upgraded && info.available_to_internals))
    }));
    Ok(wrap_opt(realm, n.doc, root))
}

/// `Element.assignedSlot` / `Text.assignedSlot` (null for closed trees).
fn n_assigned_slot(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "assignedSlot")?;
    match assigned_slot(n) {
        Some(s) => {
            let root = with_doc(n.doc, |doc| doc.containing_shadow_root(s.node)).map(|r| NodeRef { doc: n.doc, node: r });
            if root.and_then(shadow_info).map(|i| i.open).unwrap_or(true) {
                Ok(wrap(realm, s))
            } else {
                Ok(Value::Null)
            }
        }
        None => Ok(Value::Null),
    }
}

/// The slot `n` is assigned to (named or manual assignment).
pub(crate) fn assigned_slot(n: NodeRef) -> Option<NodeRef> {
    with_doc(n.doc, |doc| doc.assigned_slot(n.node)).map(|s| NodeRef { doc: n.doc, node: s })
}

/// Assigned nodes of a slot (manual or by name).
pub(crate) fn assigned_nodes(slot: NodeRef) -> Vec<NodeRef> {
    with_doc(slot.doc, |doc| doc.assigned_nodes(slot.node).into_iter().map(|c| NodeRef { doc: slot.doc, node: c }).collect())
}

fn flatten_assigned(slot: NodeRef) -> Vec<NodeRef> {
    with_doc(slot.doc, |doc| {
        let mut out = Vec::new();
        let mut pending = vec![slot.node];
        while let Some(node) = pending.pop() {
            if doc.is_element(node, "slot") && doc.containing_shadow_root(node).is_some() {
                let assigned = doc.assigned_nodes(node);
                let slottables = if assigned.is_empty() {
                    doc.children(node).filter(|&child| doc.is_slottable(child)).collect()
                } else {
                    assigned
                };
                pending.extend(slottables.into_iter().rev());
            } else {
                out.push(NodeRef { doc: slot.doc, node });
            }
        }
        out
    })
}

fn slot_nodes(realm: &mut Realm, this: &Value, args: &[Value], elements_only: bool) -> JsResult<Vec<NodeRef>> {
    let n = this_node(realm, this, "assignedNodes")?;
    let flatten = dict_bool(realm, &arg(args, 0), "flatten")?.unwrap_or(false);
    let in_shadow = with_doc(n.doc, |doc| doc.containing_shadow_root(n.node).is_some());
    let mut out = if flatten {
        if in_shadow { flatten_assigned(n) } else { Vec::new() }
    } else {
        assigned_nodes(n)
    };
    if elements_only {
        out.retain(|x| with_doc(x.doc, |doc| doc.element(x.node).is_some()));
    }
    Ok(out)
}

fn slot_assigned_nodes(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let v = slot_nodes(realm, &this, args, false)?;
    let vals: Vec<Value> = v.into_iter().map(|n| wrap(realm, n)).collect();
    Ok(realm.new_array_value(vals))
}

fn slot_assigned_elements(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let v = slot_nodes(realm, &this, args, true)?;
    let vals: Vec<Value> = v.into_iter().map(|n| wrap(realm, n)).collect();
    Ok(realm.new_array_value(vals))
}

fn slot_assign(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let slot = this_node(realm, &this, "assign")?;
    if !with_doc(slot.doc, |doc| doc.is_element(slot.node, "slot")) {
        return Err(realm.throw_type_error("Illegal invocation: not a slot element"));
    }
    let mut unique = HashSet::default();
    let mut nodes = Vec::new();
    for a in args {
        let Some(node) = node_of(realm, a).filter(|n| with_doc(n.doc, |doc| doc.is_slottable(n.node))) else {
            return Err(realm.throw_type_error("Failed to execute 'assign' on 'HTMLSlotElement': parameter is not of type 'Element' or 'Text'."));
        };
        if unique.insert(node) {
            nodes.push(node);
        }
    }
    let updates = sstate(|s| {
        let mut updates = Vec::new();
        s.manual.retain(|&other, list| {
            if other == slot {
                return true;
            }
            let before = list.len();
            list.retain(|node| !unique.contains(node));
            if list.len() != before {
                updates.push((other, list.clone()));
            }
            !list.is_empty()
        });
        if s.manual.get(&slot).map_or(&[][..], Vec::as_slice) != nodes.as_slice() {
            if nodes.is_empty() {
                s.manual.remove(&slot);
            } else {
                s.manual.insert(slot, nodes.clone());
            }
            updates.push((slot, nodes));
        }
        updates
    });
    project_manual_slots(updates);
    schedule_microtask_work(realm);
    Ok(Value::Undefined)
}

fn project_manual_slots(updates: Vec<(NodeRef, Vec<NodeRef>)>) {
    let mut dirty = false;
    let mut roots = Vec::new();
    for (slot, nodes) in updates {
        let local = nodes.into_iter().filter(|node| node.doc == slot.doc).map(|node| node.node).collect();
        let root = with_doc(slot.doc, |doc| {
            if slot.node >= doc.nodes.len() {
                return None;
            }
            dirty |= doc.set_manual_slot_nodes(slot.node, local);
            doc.containing_shadow_root(slot.node).map(|node| NodeRef { doc: slot.doc, node })
        });
        if let Some(root) = root {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    roots.sort_by_key(|root| (root.doc, root.node));
    for root in roots {
        signal_changed_slots(root);
    }
    if dirty {
        mark_dirty();
    }
}

/// Adoption keeps manual assignments between the same node objects even if
/// they only become effective when both objects are back in the same tree.
pub(crate) fn repoint_manual_slots(moves: &[(NodeRef, NodeRef)]) {
    let updates = sstate(|s| {
        if s.manual.is_empty() {
            return Vec::new();
        }
        let identities: HashMap<_, _> = moves.iter().copied().collect();
        let mut updates = Vec::new();
        let mut moved = Vec::new();
        s.manual.retain(|&slot, nodes| {
            let mut changed = false;
            for node in nodes.iter_mut() {
                if let Some(&new) = identities.get(node) {
                    *node = new;
                    changed = true;
                }
            }
            if let Some(&new) = identities.get(&slot) {
                updates.push((slot, Vec::new()));
                moved.push((new, std::mem::take(nodes)));
                false
            } else {
                if changed {
                    updates.push((slot, nodes.clone()));
                }
                true
            }
        });
        for (slot, nodes) in moved {
            s.manual.insert(slot, nodes.clone());
            updates.push((slot, nodes));
        }
        updates
    });
    project_manual_slots(updates);
}

// ------------------------------------------------------------ ShadowRoot

fn this_root(realm: &mut Realm, this: &Value) -> JsResult<NodeRef> {
    let n = this_node(realm, this, "ShadowRoot")?;
    if !is_shadow_root(n) {
        return Err(realm.throw_type_error("Illegal invocation: not a ShadowRoot"));
    }
    Ok(n)
}

fn sr_mode(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = this_root(realm, &this)?;
    Ok(Value::str(if shadow_info(r).map(|i| i.open).unwrap_or(true) { "open" } else { "closed" }))
}

fn sr_host(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = this_root(realm, &this)?;
    let h = with_doc(r.doc, |doc| doc.shadow_host(r.node));
    Ok(wrap_opt(realm, r.doc, h))
}

fn global_registry_owner(realm: &mut Realm, doc: u32) -> Option<Rc<RefCell<HostState>>> {
    // Adoption changes the owner document without changing the wrapper's
    // realm. Use the document's native registry, even if a page replaces
    // the public window property.
    if doc == 0 {
        Some(state())
    } else if let Some(frame) = frame_id_of(doc) {
        // The separate-agent document bridge exposes its wrapper's registry.
        Some(shared_frame_registry_owner(realm, frame).unwrap_or_else(state))
    } else {
        AuxiliaryDocument::lookup(doc).or_else(|| FrameDocument::lookup(doc)?.retired())
            .and_then(|document| crate::agent::table(realm)?.entries.iter().flatten()
                .find(|entry| entry.retired.as_ref() == Some(&document))
                .map(|entry| entry.state.clone()))
    }
}

fn shared_frame_registry_owner(realm: &mut Realm, frame: u64) -> Option<Rc<RefCell<HostState>>> {
    let index = crate::frames::shared_realm(realm, frame)?;
    let entry = crate::agent::table(realm)?.entries.get(index as usize)?.as_ref()?;
    Some(entry.state.clone())
}

pub(crate) fn construction_registry(realm: &mut Realm, node: NodeRef) -> Option<ConstructionRegistry> {
    let binding = with_doc(node.doc, |doc| doc.custom_element_registry(node.node));
    let registry = match binding {
        RegistryBinding::Scoped(id) => scoped_registry(id),
        RegistryBinding::Null { .. } => return None,
        RegistryBinding::Global => {
            let owner = match frame_id_of(node.doc) {
                Some(frame) => shared_frame_registry_owner(realm, frame),
                None => global_registry_owner(realm, node.doc),
            };
            owner.and_then(|owner| {
                let object = *owner.borrow().protos.get("__customElements")?;
                let object = crate::agent::object_of_state(realm, object)?;
                realm.host_data::<Rc<Registry>>(object).cloned()
            })
        }
    };
    let root = registry.as_ref().map(|registry| realm.root_object(registry.object));
    Some(ConstructionRegistry { binding, registry, _root: root })
}

pub(crate) fn custom_element_registry_value(realm: &mut Realm, node: NodeRef) -> Value {
    let binding = with_doc(node.doc, |doc| doc.custom_element_registry(node.node));
    match binding {
        RegistryBinding::Scoped(id) => scoped_registry(id).map(|registry| registry.object),
        RegistryBinding::Null { .. } => None,
        RegistryBinding::Global => global_registry_owner(realm, node.doc)
            .and_then(|owner| owner.borrow().protos.get("__customElements").copied())
            .and_then(|object| crate::agent::object_of_state(realm, object)),
    }.map_or(Value::Null, Value::Object)
}

fn sr_custom_element_registry(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let root = this_root(realm, &this)?;
    Ok(custom_element_registry_value(realm, root))
}

fn e_custom_element_registry(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = this_node(realm, &this, "customElementRegistry")?;
    if !with_doc(node.doc, |doc| doc.element(node.node).is_some_and(|e| !e.tag.starts_with('#'))) {
        return Err(realm.throw_type_error("Illegal invocation: not an Element"));
    }
    Ok(custom_element_registry_value(realm, node))
}

fn sr_delegates_focus(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = this_root(realm, &this)?;
    Ok(Value::Bool(shadow_info(r).map(|i| i.delegates_focus).unwrap_or(false)))
}

fn sr_slot_assignment(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = this_root(realm, &this)?;
    Ok(Value::str(if shadow_info(r).map(|i| i.manual).unwrap_or(false) { "manual" } else { "named" }))
}

fn sr_clonable(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = this_root(realm, &this)?;
    Ok(Value::Bool(shadow_info(r).map(|i| i.clonable).unwrap_or(false)))
}

fn sr_serializable(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = this_root(realm, &this)?;
    Ok(Value::Bool(shadow_info(r).map(|i| i.serializable).unwrap_or(false)))
}

fn sr_inner_html_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = this_root(realm, &this)?;
    crate::element::fragment_serialize(realm, r, false)
}

fn sr_inner_html_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let r = this_root(realm, &this)?;
    let html = crate::element::html_sink_arg(realm, args, 0, "ShadowRoot innerHTML")?;
    node::set_inner_html(realm, r, &html)?;
    drain_ce_reactions(realm);
    Ok(Value::Undefined)
}

fn sr_active_element(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = this_root(realm, &this)?;
    let Some(f) = document_focused_node(r.doc) else { return Ok(Value::Null) };
    // Retarget the document's connected focus against this shadow root.
    let target = with_doc(r.doc, |doc| {
        if !doc.is_connected(f) {
            return None;
        }
        let target = retarget(doc, f, r.node);
        (target != r.node && doc.tree_root(target) == r.node).then_some(target)
    });
    Ok(wrap_opt(realm, r.doc, target))
}

/// HTML's "retarget A against B".
pub(crate) fn retarget(doc: &Document, mut a: NodeId, b: NodeId) -> NodeId {
    loop {
        let root = doc.tree_root(a);
        if !doc.is_shadow_root(root) || doc.is_shadow_including_inclusive_ancestor(root, b) {
            return a;
        }
        match doc.shadow_host(root) {
            Some(h) => a = h,
            None => return a,
        }
    }
}

#[allow(dead_code)]
fn sr_get_html(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    sr_inner_html_get(realm, this, &[])
}

fn sr_style_sheets(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = this_root(realm, &this)?;
    let nodes: Vec<NodeRef> = with_doc(r.doc, |doc| {
        doc.descendants(r.node)
            .filter(|&n| doc.blocked_sheets.is_empty() || !doc.blocked_sheets.contains(&n))
            .filter(|&n| doc.is_element(n, "style") || (doc.is_element(n, "link") && doc.attr(n, "rel").map(|v| v.to_ascii_lowercase().contains("stylesheet")).unwrap_or(false)))
            .map(|n| NodeRef { doc: r.doc, node: n })
            .collect()
    });
    let mut sheets = Vec::new();
    for n in nodes {
        let w = wrap(realm, n);
        let s = realm.get_str(w, "sheet")?;
        if !s.is_null() && !s.is_undefined() {
            sheets.push(s);
        }
    }
    Ok(realm.new_array_value(sheets))
}

fn sr_element_from_point(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let root = this_root(realm, &this)?;
    crate::document::elements_at_point(realm, root, args, false)
}

fn sr_elements_from_point(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let root = this_root(realm, &this)?;
    crate::document::elements_at_point(realm, root, args, true)
}

fn sr_null(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Null)
}

fn sr_get_selection(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let w = Value::Object(state().borrow().window);
    let f = realm.get_str(w.clone(), "getSelection")?;
    realm.call(f, w, &[])
}

fn sr_get_animations(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(realm.new_array_value(vec![]))
}

// ---------------------------------------------------- custom elements

fn registry_receiver(realm: &mut Realm, this: &Value) -> JsResult<Rc<Registry>> {
    this.as_object().and_then(|object| realm.host_data::<Rc<Registry>>(object)).cloned()
        .ok_or_else(|| realm.throw_type_error("Illegal invocation: not a CustomElementRegistry"))
}

fn scoped_registry(id: u64) -> Option<Rc<Registry>> {
    SCOPED_REGISTRIES.with(|registries| registries.borrow().get(&id).and_then(Weak::upgrade))
        .filter(|registry| registry.agent == crate::agent::active().agent)
}

pub(crate) fn retain_registry_in_document(realm: &mut Realm, doc: u32, binding: RegistryBinding) {
    let RegistryBinding::Scoped(id) = binding else { return };
    let Some(registry) = scoped_registry(id) else { return };
    let identity = with_doc(doc, |doc| doc.live_point_identity());
    if registry.documents.borrow().iter().any(|(known, _)| *known == identity) {
        return;
    }
    registry.documents.borrow_mut().push((identity, HeldNode::new(NodeRef { doc, node: Document::ROOT })));
    if let Some(owner) = global_registry_owner(realm, doc) {
        add_root(realm, owner.borrow().root_array, &Value::Object(registry.object));
    } else {
        root_value(realm, &Value::Object(registry.object));
    }
}

pub(crate) fn retain_registry_on_wrapper(realm: &mut Realm, node: NodeRef, wrapper: ObjectId) {
    let binding = with_doc(node.doc, |doc| doc.custom_element_registry(node.node));
    let RegistryBinding::Scoped(id) = binding else { return };
    let Some(registry) = scoped_registry(id) else { return };
    let _root = realm.root_object(wrapper);
    let key = PropertyKey::Symbol(crate::agent::custom_element_registry_key(realm));
    realm.define_property(wrapper, key, Value::Object(registry.object), 0);
}

pub(crate) fn document_registry_binding(realm: &mut Realm, doc: u32) -> RegistryBinding {
    let binding = with_doc(doc, |doc| doc.custom_element_registry(Document::ROOT));
    if binding == RegistryBinding::Global && global_registry_owner(realm, doc).is_none() {
        RegistryBinding::Null { keep: false }
    } else {
        binding
    }
}

pub(crate) fn registry_creation_option(realm: &mut Realm, doc: u32, options: &Value, customized_builtin: bool) -> JsResult<RegistryBinding> {
    let option = dict_value(realm, options, "customElementRegistry")?;
    if option.is_undefined() {
        let binding = document_registry_binding(realm, doc);
        retain_registry_in_document(realm, doc, binding);
        return Ok(binding);
    }
    if customized_builtin {
        return Err(crate::misc::dom_exception(realm, "NotSupportedError", "An element cannot specify both is and customElementRegistry."));
    }
    if matches!(option.v(), rabbithole_js::V::Null) {
        return Ok(RegistryBinding::Null { keep: false });
    }
    let binding = registry_binding_from_value(realm, doc, &option)?;
    retain_registry_in_document(realm, doc, binding);
    Ok(binding)
}

pub(crate) fn registry_binding_from_value(realm: &mut Realm, doc: u32, option: &Value) -> JsResult<RegistryBinding> {
    let registry = registry_receiver(realm, option)?;
    if let Some(id) = registry.scoped {
        return Ok(RegistryBinding::Scoped(id));
    }
    let owner = custom_element_registry_value(realm, NodeRef { doc, node: Document::ROOT });
    if !realm.strict_equals(option, &owner) {
        return Err(crate::misc::dom_exception(realm, "NotSupportedError", "The global registry belongs to another document."));
    }
    Ok(RegistryBinding::Global)
}

fn bind_registry(realm: &mut Realm, object: ObjectId, definitions: Rc<RefCell<RegistryDefinitions>>, scoped: bool) {
    let _root = realm.root_object(object);
    let references = realm.new_array(Vec::new());
    let key = PropertyKey::Symbol(crate::agent::custom_element_definition_key(realm));
    realm.define_property(object, key, Value::Object(references), 0);
    let scoped = scoped.then(crate::agent::next_serial);
    let registry = Rc::new(Registry { object, definitions, references, scoped, agent: realm, documents: RefCell::default() });
    if let Some(id) = scoped {
        SCOPED_REGISTRIES.with(|registries| registries.borrow_mut().insert(id, Rc::downgrade(&registry)));
    }
    realm.set_host_data(object, Box::new(registry), rabbithole_js::Holds::Kept);
}

fn ce_registry_ctor(realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    if realm.new_target().is_undefined() {
        return Err(realm.throw_type_error("CustomElementRegistry requires construction with new"));
    }
    let prototype = realm.proto_from_new_target(proto("CustomElementRegistry"));
    let object = realm.new_object_with_proto(Some(prototype));
    realm.set_class_name(object, "CustomElementRegistry");
    bind_registry(realm, object, Default::default(), true);
    Ok(Value::Object(object))
}

fn ce_define(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let registry = registry_receiver(realm, &this)?;
    let _registry_root = realm.root(this);
    let name = arg_str(realm, args, 0)?;
    let ctor = arg(args, 1);
    // HTML "define" in specification order.
    if !realm.is_constructor(&ctor) {
        return Err(realm.throw_type_error("Failed to execute 'define' on 'CustomElementRegistry': The provided callback is not a constructor."));
    }
    if !valid_custom_element_name(&name) {
        return Err(crate::misc::dom_exception(realm, "SyntaxError", &format!("Failed to execute 'define' on 'CustomElementRegistry': \"{name}\" is not a valid custom element name")));
    }
    let dup = {
        let state = registry.definitions.borrow();
        state.definitions.contains_key(&name) || state.definitions.values().any(|d| realm.strict_equals(&d.ctor, &ctor))
    };
    if dup {
        return Err(crate::misc::dom_exception(realm, "NotSupportedError", &format!("Failed to execute 'define' on 'CustomElementRegistry': the name \"{name}\" has already been used with this registry")));
    }
    let extends = dict_str(realm, &arg(args, 2), "extends")?.map(|e| e.to_ascii_lowercase());
    if let Some(ext) = &extends {
        if registry.scoped.is_some() || valid_custom_element_name(ext) || crate::host::element_class(ext, false).0 == "HTMLUnknownElement" {
            return Err(crate::misc::dom_exception(realm, "NotSupportedError", &format!("Failed to execute 'define' on 'CustomElementRegistry': \"{ext}\" is not a valid element to extend")));
        }
    }
    if registry.definitions.borrow().defining {
        return Err(crate::misc::dom_exception(realm, "NotSupportedError", "Failed to execute 'define' on 'CustomElementRegistry': an element definition is running."));
    }
    registry.definitions.borrow_mut().defining = true;
    let read = (|| -> JsResult<_> {
        let prototype = realm.get_str(ctor.clone(), "prototype")?;
        if !prototype.is_object() {
            return Err(realm.throw_type_error("Failed to execute 'define' on 'CustomElementRegistry': The prototype of the constructor is not an object."));
        }
        let _prototype_root = realm.root(prototype.clone());
        let mut callbacks = [const { None }; LifecycleCallback::ALL.len()];
        for callback in LifecycleCallback::ALL {
            let cb = callback.name();
            let v = realm.get_str(prototype.clone(), cb)?;
            if v.is_undefined() { continue; }
            if !realm.is_callable(&v) {
                return Err(realm.throw_type_error(&format!("Failed to execute 'define' on 'CustomElementRegistry': The '{cb}' callback is not a function.")));
            }
            callbacks[callback as usize] = Some(realm.root(v));
        }
        let mut observed = Vec::new();
        if callbacks[LifecycleCallback::AttributeChanged as usize].is_some() {
            let observed_v = realm.get_str(ctor.clone(), "observedAttributes")?;
            if !observed_v.is_undefined() {
                for v in realm.iterate_to_vec(observed_v)? {
                    observed.push(realm.to_rust_string(v)?);
                }
            }
        }
        let mut disable_shadow = false;
        let disabled = realm.get_str(ctor.clone(), "disabledFeatures")?;
        if !disabled.is_undefined() {
            for v in realm.iterate_to_vec(disabled)? {
                disable_shadow |= realm.to_rust_string(v)? == "shadow";
            }
        }
        let fa = realm.get_str(ctor.clone(), "formAssociated")?;
        let form_associated = realm.to_boolean(&fa);
        if form_associated {
            for cb in ["formAssociatedCallback", "formResetCallback", "formDisabledCallback", "formStateRestoreCallback"] {
                let v = realm.get_str(prototype.clone(), cb)?;
                if !v.is_undefined() && !realm.is_callable(&v) {
                    return Err(realm.throw_type_error(&format!("Failed to execute 'define' on 'CustomElementRegistry': The '{cb}' callback is not a function.")));
                }
            }
        }
        Ok((observed, disable_shadow, form_associated, callbacks))
    })();
    registry.definitions.borrow_mut().defining = false;
    let (observed, disable_shadow, form_associated, pending_callbacks) = read?;
    let callbacks = pending_callbacks.each_ref().map(|callback| callback.as_ref().map(|root| root.value()));
    // The RAII roots protect reads through user-defined getters. Transfer
    // them to the registry's traced JS roots before dropping them.
    let values = std::iter::once(ctor.clone()).chain(callbacks.iter().flatten().cloned()).collect();
    let keepalive = realm.new_array(values);
    if form_associated {
        realm.define_property(keepalive, "formAssociated", Value::Bool(true), 0);
    }
    add_root(realm, registry.references, &Value::Object(keepalive));
    drop(pending_callbacks);
    let instance_key = PropertyKey::Symbol(crate::agent::custom_element_definition_key(realm));
    let def = CeDefinition {
        name: name.clone(),
        ctor: ctor.clone(),
        extends: extends.clone(),
        observed,
        callbacks,
        keepalive,
        instance_key,
        disable_shadow,
    };
    registry.definitions.borrow_mut().definitions.insert(name.clone(), Rc::new(def));
    // Upgrade connected candidates in shadow-including tree order.
    let documents: Vec<NodeRef> = if registry.scoped.is_some() {
        registry.documents.borrow().iter().filter_map(|(identity, doc)| {
            let doc = doc.resolve(realm)?;
            with_doc(doc.doc, |doc| identity.is_for_live_points(doc)).then_some(doc)
        }).collect()
    } else {
        vec![NodeRef::main(Document::ROOT)]
    };
    let binding = registry.scoped.map_or(RegistryBinding::Global, RegistryBinding::Scoped);
    for document in documents {
        let candidates: Vec<NodeRef> = with_doc(document.doc, |doc| {
            doc.shadow_including_descendants(Document::ROOT).into_iter()
                // (The name first: few elements have it, and the registry is a table to look in.)
                .filter(|&n| match &extends {
                    None => doc.tag(n) == Some(name.as_str()),
                    Some(ext) => doc.tag(n) == Some(ext.as_str()) && doc.custom_element_is(n) == Some(name.as_str()),
                } && doc.custom_element_registry(n) == binding)
                .map(|node| NodeRef { doc: document.doc, node }).collect()
        });
        let upgrades: Vec<_> = candidates.into_iter().filter_map(|candidate| {
            let definition = definition_for(candidate)?;
            Some(CeReaction::upgrade(realm, candidate, definition))
        }).collect();
        sstate(|s| s.ce_queue.extend(upgrades));
    }
    drain_ce_reactions(realm);
    // Resolve whenDefined promises.
    let waiter = registry.definitions.borrow_mut().waiters.remove(&name);
    if let Some((promise, resolve)) = waiter {
        let resolved = realm.call(Value::Object(resolve), Value::Undefined, &[ctor.clone()]);
        remove_root(realm, registry.references, &Value::Object(resolve));
        remove_root(realm, registry.references, &Value::Object(promise));
        resolved?;
    }
    Ok(Value::Undefined)
}

fn ce_get(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let registry = registry_receiver(realm, &this)?;
    let _root = realm.root(this);
    let name = arg_str(realm, args, 0)?;
    let result = registry.definitions.borrow().definitions.get(&name).map(|d| d.ctor.clone());
    Ok(result.unwrap_or(Value::Undefined))
}

fn ce_get_name(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let registry = registry_receiver(realm, &this)?;
    let c = arg(args, 0);
    for d in registry.definitions.borrow().definitions.values() {
        if realm.strict_equals(&d.ctor, &c) {
            return Ok(Value::str(&d.name));
        }
    }
    Ok(Value::Null)
}

fn ce_when_defined(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let registry = registry_receiver(realm, &this)?;
    let _root = realm.root(this);
    let name = arg_str(realm, args, 0)?;
    if let Some(&(promise, _)) = registry.definitions.borrow().waiters.get(&name) {
        return Ok(Value::Object(promise));
    }
    let (p, resolve, reject) = realm.new_promise();
    let _promise_root = realm.root_object(p);
    if !valid_custom_element_name(&name) {
        let e = crate::misc::dom_exception(realm, "SyntaxError", &format!("\"{name}\" is not a valid custom element name"));
        realm.call(Value::Object(reject), Value::Undefined, &[e])?;
        return Ok(Value::Object(p));
    }
    let existing = registry.definitions.borrow().definitions.get(&name).map(|d| d.ctor.clone());
    match existing {
        Some(c) => {
            realm.call(Value::Object(resolve), Value::Undefined, &[c])?;
        }
        None => {
            add_root(realm, registry.references, &Value::Object(p));
            add_root(realm, registry.references, &Value::Object(resolve));
            registry.definitions.borrow_mut().waiters.insert(name, (p, resolve));
        }
    }
    Ok(Value::Object(p))
}

fn ce_upgrade(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let registry = registry_receiver(realm, &this)?;
    let Some(n) = node_of(realm, &arg(args, 0)) else {
        return Err(realm.throw_type_error("Failed to execute 'upgrade' on 'CustomElementRegistry': parameter 1 is not of type 'Node'."));
    };
    let binding = registry.scoped.map_or(RegistryBinding::Global, RegistryBinding::Scoped);
    let candidates = subtree_elements(n).into_iter().filter(|&node| {
        with_doc(node.doc, |doc| doc.custom_element_registry(node.node) == binding)
    }).collect();
    upgrade_registry_candidates(realm, candidates);
    Ok(Value::Undefined)
}

fn ce_initialize(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let registry = registry_receiver(realm, &this)?;
    let _root = realm.root(this);
    let Some(root) = node_of(realm, &arg(args, 0)) else {
        return Err(realm.throw_type_error("Failed to execute 'initialize' on 'CustomElementRegistry': parameter 1 is not of type 'Node'."));
    };
    let document = NodeRef { doc: root.doc, node: Document::ROOT };
    let document_registry = custom_element_registry_value(realm, document);
    if registry.scoped.is_none() && (root.node == Document::ROOT || document_registry.as_object() != Some(registry.object)) {
        return Err(crate::misc::dom_exception(realm, "NotSupportedError", "A global registry can initialize only nodes in its document."));
    }
    let binding = registry.scoped.map_or(RegistryBinding::Global, RegistryBinding::Scoped);
    let no_global = global_registry_owner(realm, root.doc).is_none();
    let is_null = |old: RegistryBinding| old.is_null() || old == RegistryBinding::Global && no_global;
    let (assigned, candidates) = with_doc(root.doc, |doc| {
        let mut assigned = Vec::new();
        let mut candidates = Vec::new();
        if (root.node == Document::ROOT || doc.is_shadow_root(root.node)) && is_null(doc.custom_element_registry(root.node)) {
            doc.set_custom_element_registry(root.node, binding);
            if let Some(info) = doc.shadow_info.get_mut(&root.node) {
                info.keep_registry_null = false;
            }
            assigned.push(root);
        }
        // Initialization visits the DOM subtree, leaving nested shadow
        // roots with their own independent association.
        let elements: Vec<_> = doc.descendants(root.node)
            .filter(|&node| doc.element(node).is_some_and(|e| !e.tag.starts_with('#')))
            .collect();
        for node in elements {
            let n = NodeRef { doc: root.doc, node };
            let old = doc.custom_element_registry(node);
            if is_null(old) {
                doc.set_custom_element_registry(node, binding);
                assigned.push(n);
            }
            if doc.custom_element_registry(node) == binding {
                candidates.push(n);
            }
        }
        (assigned, candidates)
    });
    if !assigned.is_empty() {
        retain_registry_in_document(realm, root.doc, binding);
    }
    for node in assigned {
        let wrapper = state().borrow().wrappers.get(&node).copied();
        if let Some(wrapper) = wrapper.and_then(|id| realm.heap.upgrade_weak(id)).and_then(|value| value.as_object()) {
            retain_registry_on_wrapper(realm, node, wrapper);
        }
    }
    upgrade_registry_candidates(realm, candidates);
    Ok(Value::Undefined)
}

fn upgrade_registry_candidates(realm: &mut Realm, candidates: Vec<NodeRef>) {
    let mut reactions = Vec::new();
    for node in candidates {
        let registered = {
            let host = state();
            let host = host.borrow();
            host.ce_upgraded.contains(&node) || host.ce_failed.contains(&node)
        };
        if registered || node.doc != 0 && is_connected(node)
            && !with_doc(node.doc, |doc| matches!(doc.custom_element_registry(node.node), RegistryBinding::Scoped(_))) {
            continue;
        }
        if let Some(definition) = definition_for(node) {
            reactions.push(CeReaction::upgrade(realm, node, definition));
        }
    }
    sstate(|state| state.ce_queue.extend(reactions));
    drain_ce_reactions(realm);
}

// -------------------------------------------------------- scheduling

/// Share the DOM mutation notification microtask with mutation observers.
pub(crate) fn schedule_microtask_work(realm: &mut Realm) {
    if has_pending_slot_checks() {
        state().borrow_mut().schedule_mutation_job(realm);
    }
}

/// [`rabbithole_js::Realm::post_native`] hook: reactions queued by the DOM
/// method that just returned.
pub(crate) fn run_pending_reactions(realm: &mut Realm) {
    crate::child_lists::follow(realm);
    if has_pending_reactions() {
        drain_ce_reactions(realm);
    }
    schedule_microtask_work(realm);
    crate::media::run_pending(realm);
}

/// Run pending work now (entry points / after mutating natives).
pub(crate) fn flush(realm: &mut Realm) {
    if has_pending_reactions() {
        drain_ce_reactions(realm);
    }
    schedule_microtask_work(realm);
}

// --------------------------------------------------------------- install

pub(crate) fn install(realm: &mut Realm) {
    let el = proto("Element");
    realm.define_method(el, "attachShadow", 1, e_attach_shadow);
    realm.define_accessor(el, "shadowRoot", Some(e_shadow_root), None, ACC);
    realm.define_accessor(el, "customElementRegistry", Some(e_custom_element_registry), None, ACC);
    realm.define_accessor(el, "assignedSlot", Some(n_assigned_slot), None, ACC);
    let text = proto("Text");
    realm.define_accessor(text, "assignedSlot", Some(n_assigned_slot), None, ACC);

    let sr = define_class(realm, "ShadowRoot", Some("DocumentFragment"), illegal_ctor);
    for (name, g) in [
        ("mode", sr_mode as rabbithole_js::NativeFn),
        ("host", sr_host),
        ("customElementRegistry", sr_custom_element_registry),
        ("delegatesFocus", sr_delegates_focus),
        ("slotAssignment", sr_slot_assignment),
        ("clonable", sr_clonable),
        ("serializable", sr_serializable),
        ("activeElement", sr_active_element),
        ("styleSheets", sr_style_sheets),
        ("pointerLockElement", sr_null),
        ("pictureInPictureElement", sr_null),
    ] {
        realm.define_accessor(sr, name, Some(g), None, ACC);
    }
    realm.define_accessor(sr, "innerHTML", Some(sr_inner_html_get), Some(sr_inner_html_set), ACC);
    realm.define_method(sr, "getHTML", 0, crate::element::get_html);
    realm.define_method(sr, "elementFromPoint", 2, sr_element_from_point);
    realm.define_method(sr, "elementsFromPoint", 2, sr_elements_from_point);
    realm.define_method(sr, "getSelection", 0, sr_get_selection);
    realm.define_method(sr, "getAnimations", 0, sr_get_animations);
    crate::events::install_handler_props(realm, sr, &["slotchange"]);

    let slot = proto("HTMLSlotElement");
    realm.define_method(slot, "assignedNodes", 0, slot_assigned_nodes);
    realm.define_method(slot, "assignedElements", 0, slot_assigned_elements);
    realm.define_method(slot, "assign", 0, slot_assign);
    crate::element::reflect(realm, slot, "name", "name", crate::element::Reflect::Str);

    let reg_proto = define_class(realm, "CustomElementRegistry", None, ce_registry_ctor);
    realm.define_method(reg_proto, "define", 2, ce_define);
    realm.define_method(reg_proto, "get", 1, ce_get);
    realm.define_method(reg_proto, "getName", 1, ce_get_name);
    realm.define_method(reg_proto, "whenDefined", 1, ce_when_defined);
    realm.define_method(reg_proto, "upgrade", 1, ce_upgrade);
    realm.define_method(reg_proto, "initialize", 1, ce_initialize);
    let reg = realm.new_object_with_proto(Some(reg_proto));
    realm.set_class_name(reg, "CustomElementRegistry");
    bind_registry(realm, reg, sstate(|s| s.global_registry.clone()), false);
    let g = realm.global();
    realm.define_property(g, "customElements", Value::Object(reg), ACC);
    crate::host::keep_by_name(realm, "__customElements", reg);
}
