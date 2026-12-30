//! `childNodes`: one live NodeList per node.
//!
//! The list is an array, so that compiled code reads its length and its
//! elements in place. It cannot ask the document when it is read, so the
//! document notes what happens to the children of nodes with a list
//! ([`rabbithole_dom::Document::watch_children`]), and the list follows before script goes on:
//! when a native function returns ([`rabbithole_js::Realm::follow_native`]),
//! before an event is delivered, and when the host enters script.
//!
//! The documents of bridged frames have other heaps that change them. Their
//! lists are looked through when `childNodes` is read, by the document's epoch.

use crate::host::{children_visible, is_bridged_doc, state, with_doc, wrap, HostState, NodeRef, FRAME_DOC};
use rabbithole_dom::child_lists::{changes_wait, drop_changes, queue_change, take_changes, ChildChange};
use rabbithole_dom::NodeId;
use rabbithole_js::{ObjectId, ObjectKind, Realm, Value};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// The list of a node that nobody tells of changes, and the epoch of the
/// document that it was made of.
#[derive(Clone, Copy, Debug)]
pub struct Unwatched {
    pub(crate) array: ObjectId,
    epoch: u64,
}

struct Listed {
    array: ObjectId,
    /// The node as the realm with this state knows it.
    node: NodeRef,
    state: Weak<RefCell<HostState>>,
}

/// The lists that documents watch for. The number of one is its place, and
/// above it how often that place was given before.
#[derive(Default)]
struct Lists {
    places: Vec<(u32, Option<Listed>)>,
    free: Vec<u32>,
}

impl Lists {
    fn add(&mut self, list: Listed) -> u64 {
        let at = self.free.pop().unwrap_or_else(|| {
            self.places.push((0, None));
            self.places.len() as u32 - 1
        });
        let place = &mut self.places[at as usize];
        place.1 = Some(list);
        u64::from(place.0) << 32 | u64::from(at)
    }

    fn get(&mut self, number: u64) -> Option<&mut Listed> {
        let (times, list) = self.places.get_mut(number as u32 as usize)?;
        list.as_mut().filter(|_| u64::from(*times) == number >> 32)
    }

    fn retain(&mut self, stays: impl Fn(&Listed) -> bool) {
        for (at, (times, list)) in self.places.iter_mut().enumerate() {
            if list.take_if(|list| !stays(list)).is_some() {
                *times = times.wrapping_add(1);
                self.free.push(at as u32);
            }
        }
    }

    /// The lists of the realm with the state `of`.
    fn of(&self, of: &Rc<RefCell<HostState>>) -> Vec<(NodeRef, ObjectId)> {
        self.places.iter().filter_map(|(_, list)| list.as_ref()).filter(|list| std::ptr::eq(list.state.as_ptr(), Rc::as_ptr(of))).map(|list| (list.node, list.array)).collect()
    }
}

rabbithole_tls::thread_local! {
    static LISTS: RefCell<Lists> = RefCell::new(Lists::default());
    /// Room for the changes at hand.
    static CHANGES: Cell<Vec<(u64, ChildChange)>> = const { Cell::new(Vec::new()) };
}

pub(crate) fn install(realm: &mut Realm) {
    realm.follow_native = Some(follow_changes);
    rabbithole_dom::child_lists::on_change(rabbithole_js::request_follow_native);
}

/// `node.childNodes`; `this` is its wrapper.
pub(crate) fn child_nodes(realm: &mut Realm, node: NodeRef, this: &Value) -> Value {
    // (Not the nodes of another realm that is gone, nor those of bridged frames.)
    if node.doc & FRAME_DOC != 0 { return unwatched_child_nodes(realm, node, this); }
    follow(realm);
    if let Some(number) = with_doc(node.doc, |doc| doc.child_list(node.node)) {
        let list = LISTS.with(|lists| lists.borrow_mut().get(number).map(|list| list.array));
        // (It may be dead, not yet forgotten: of a wrapper before this one.)
        if let Some(list) = list.and_then(|list| realm.heap.upgrade_weak(list)) { return list; }
    }
    let (list, array) = new_list(realm, node);
    crate::host::keep_on_node(realm, node, Some(this), array);
    let number = LISTS.with(|lists| lists.borrow_mut().add(Listed { array, node, state: Rc::downgrade(&state()) }));
    with_doc(node.doc, |doc| doc.watch_children(node.node, number));
    list
}

fn new_list(realm: &mut Realm, node: NodeRef) -> (Value, ObjectId) {
    let values = children_visible(node).into_iter().map(|child| wrap(realm, child)).collect();
    let list = crate::node::node_list_from_values(realm, values);
    let array = list.as_object().expect("a list is an object");
    realm.set_host_keyed(array);
    (list, array)
}

fn unwatched_child_nodes(realm: &mut Realm, node: NodeRef, this: &Value) -> Value {
    let epoch = with_doc(node.doc, |doc| doc.epoch());
    let array = match crate::host::unwatched_child_list(realm, node) {
        Some(list) if list.epoch == epoch => return Value::Object(list.array),
        Some(list) => {
            refill(realm, list.array, node);
            list.array
        }
        None => {
            let (_, array) = new_list(realm, node);
            if is_bridged_doc(node.doc) {
                crate::host::root_frame_wrapper(realm, node.doc, array);
            } else {
                crate::host::keep_on_node(realm, node, Some(this), array);
            }
            array
        }
    };
    state().borrow_mut().child_lists.insert(node, Unwatched { array, epoch });
    Value::Object(array)
}

/// Let the lists show the changes that wait.
#[inline]
pub(crate) fn follow(realm: &mut Realm) {
    if changes_wait() { follow_changes(realm); }
}

#[inline(never)]
fn follow_changes(realm: &mut Realm) {
    let mut changes = CHANGES.take();
    if !take_changes(&mut changes) { return; }
    // (Stable: those of one list stay in order.)
    if changes.len() > 1 { changes.sort_by_key(|&(number, _)| number); }
    let active = state();
    let mut elsewhere = Vec::new();
    for changes in changes.chunk_by(|a, b| a.0 == b.0) {
        let number = changes[0].0;
        let Some((array, node, owner)) = LISTS.with(|lists| lists.borrow_mut().get(number).map(|list| {
            let here = std::ptr::eq(list.state.as_ptr(), Rc::as_ptr(&active));
            (list.array, list.node, (!here).then(|| list.state.clone()))
        })) else { continue };
        let index = match owner {
            None => realm.current_realm,
            Some(owner) => {
                let Some(owner) = owner.upgrade() else { continue };
                let Some(index) = realm_of(realm, &owner) else {
                    // It is of another agent, which this one interrupted.
                    elsewhere.extend_from_slice(changes);
                    continue;
                };
                index
            }
        };
        // (It may be dead, not yet forgotten.)
        if realm.heap.upgrade_weak(array).is_none() { continue; }
        if index == realm.current_realm {
            apply(realm, &active, array, node, changes);
        } else {
            realm.in_realm(index, |realm| apply(realm, &state(), array, node, changes));
        }
    }
    elsewhere.into_iter().for_each(|(number, change)| queue_change(number, change));
    changes.clear();
    CHANGES.set(changes);
}

/// The realm of this agent with the state `of`.
fn realm_of(realm: &Realm, of: &Rc<RefCell<HostState>>) -> Option<u16> {
    let entries = &crate::agent::table(realm)?.entries;
    entries.iter().position(|entry| entry.as_ref().is_some_and(|entry| Rc::ptr_eq(&entry.state, of))).map(|index| index as u16)
}

/// Do to the list `array` of `node`, in its own realm, what was done to the children.
fn apply(realm: &mut Realm, state: &RefCell<HostState>, array: ObjectId, node: NodeRef, changes: &[(u64, ChildChange)]) {
    // (A child that was added can have left again, even for another document: another change tells.)
    let sure = changes.len() == 1;
    let one_by_one = (node.doc != 0 || state.borrow().parser_snapshot_cursor.is_none())
        && changes.iter().all(|(_, change)| apply_one(realm, state, array, node, *change, sure));
    if !one_by_one { refill(realm, array, node); }
}

/// `false`: the list is not what it was before this change.
fn apply_one(realm: &mut Realm, state: &RefCell<HostState>, array: ObjectId, node: NodeRef, change: ChildChange, sure: bool) -> bool {
    match change {
        ChildChange::Many => false,
        ChildChange::Added { child, prev } => {
            if !sure && with_doc(node.doc, |doc| doc.parent(child)) != Some(node.node) { return false; }
            let Some(at) = place_after(realm, state, array, node, prev, 0) else { return false };
            let child = NodeRef { doc: node.doc, node: child };
            let known = state.borrow().wrappers.get(&child).copied();
            let child = match known {
                Some(wrapper) => {
                    let wrapper = Value::Object(wrapper);
                    realm.heap.shade_value(&wrapper);
                    wrapper
                }
                None => wrap(realm, child),
            };
            let ObjectKind::Array { elements, length } = &mut realm.obj_mut(array).kind else { return false };
            if at == elements.len() { elements.push(child) } else { elements.insert(at, child) }
            *length += 1;
            true
        }
        ChildChange::Removed { prev } => {
            let Some(at) = place_after(realm, state, array, node, prev, 1) else { return false };
            let ObjectKind::Array { elements, length } = &mut realm.obj_mut(array).kind else { return false };
            if at >= elements.len() { return false; }
            elements.remove(at);
            *length -= 1;
            true
        }
    }
}

/// The place in the list after the node `prev`; most often `from_end` places from its end.
fn place_after(realm: &Realm, state: &RefCell<HostState>, array: ObjectId, node: NodeRef, prev: Option<NodeId>, from_end: usize) -> Option<usize> {
    let ObjectKind::Array { elements, length } = &realm.obj(array).kind else { return None };
    // (`length` is ahead when script wrote to it.)
    if *length as usize != elements.len() { return None; }
    let Some(prev) = prev else { return Some(0) };
    let is_prev = |id: ObjectId| realm.host_data::<crate::host::HeldNode>(id).is_some_and(|held| held.node == NodeRef { doc: node.doc, node: prev });
    if let Some(at) = elements.len().checked_sub(from_end + 1) {
        if elements[at].as_object().is_some_and(is_prev) { return Some(at + 1); }
    }
    let prev = state.borrow().wrappers.get(&NodeRef { doc: node.doc, node: prev }).copied()?;
    elements.iter().rposition(|element| element.as_object() == Some(prev)).map(|at| at + 1)
}

fn refill(realm: &mut Realm, array: ObjectId, node: NodeRef) {
    let values: Vec<Value> = children_visible(node).into_iter().map(|child| wrap(realm, child)).collect();
    if let ObjectKind::Array { elements, length } = &mut realm.obj_mut(array).kind {
        *length = values.len() as u32;
        *elements = values;
    }
}

/// Other nodes of the main document are visible now: the parser moved on, or
/// is shown at an earlier place while one of its elements is made.
pub(crate) fn parser_moved(realm: &mut Realm) {
    // (What waits is among what is read here: it must not be added twice.)
    follow(realm);
    let lists = LISTS.with(|lists| lists.borrow().of(&state()));
    for (node, array) in lists.into_iter().filter(|(node, _)| node.doc == 0) {
        if realm.heap.upgrade_weak(array).is_some() { refill(realm, array, node); }
    }
}

/// The nodes `moves` went from one document to another, which its realm (with
/// the state `owner`) knows as `owned`: their lists go with them.
pub(crate) fn moved(moves: &[(NodeRef, NodeRef)], owned: u32, owner: &Rc<RefCell<HostState>>) {
    let Some(&(from, to)) = moves.first() else { return };
    // (A bridged document has none, and gets none.)
    if is_bridged_doc(from.doc) || !with_doc(from.doc, |doc| doc.has_child_lists()) { return; }
    let lists: Vec<_> = with_doc(from.doc, |doc| moves.iter().filter_map(|(from, to)| Some((to.node, doc.unwatch_children(from.node)?))).collect());
    if owned & FRAME_DOC != 0 { return; }
    for &(node, number) in &lists {
        let known = LISTS.with(|lists| lists.borrow_mut().get(number).map(|list| {
            list.node = NodeRef { doc: owned, node };
            list.state = Rc::downgrade(owner);
        }));
        if known.is_none() { continue; }
        with_doc(to.doc, |doc| doc.watch_children(node, number));
        // What waits was told of the node where it was.
        drop_changes(number);
        queue_change(number, ChildChange::Many);
    }
}

/// The objects `dead` of the agent with these states are gone.
pub(crate) fn forget(states: &[Rc<RefCell<HostState>>], dead: &crate::host::HashSet<ObjectId>) {
    LISTS.with(|lists| lists.borrow_mut().retain(|list| {
        list.state.upgrade().is_some_and(|state| !dead.contains(&list.array) || !states.iter().any(|s| Rc::ptr_eq(s, &state)))
    }));
}

/// For tests: every list of this realm shows the children of its node.
pub(crate) fn check(realm: &mut Realm) {
    #[cfg(not(test))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("RH_VERIFY_CHILD_LISTS").is_some()) { return; }
    }
    follow(realm);
    let lists = LISTS.with(|lists| lists.borrow().of(&state()));
    for (node, array) in lists {
        if realm.heap.upgrade_weak(array).is_none() { continue; }
        let children: Vec<_> = children_visible(node).into_iter().map(|child| wrap(realm, child).as_object()).collect();
        let shown: Vec<_> = realm.obj(array).array_elements().expect("a list is an array").iter().map(Value::as_object).collect();
        assert_eq!(shown, children, "the list of {node:?}");
    }
}
