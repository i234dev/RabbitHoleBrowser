//! Live boundary points and NodeIterator positions for the JavaScript
//! `Range` / `NodeIterator` implementations (`js/dom.js`).
//!
//! The positions are stored in the node's [`Document`] (see
//! `rabbithole_dom::live`), so every tree and character-data mutation keeps
//! them up to date (DOM §5.5 "live ranges", §6.1 "pre-removing steps").
//! A JavaScript handle object owns its slot; when the collector frees the
//! handle the slot is released lazily.

use crate::host::*;
use rabbithole_js::V;
use rabbithole_dom::{BoundaryPoint, Document, DocumentWeak, IteratorPosition};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use rabbithole_js::{JsResult, Realm, Value, CONFIGURABLE, ENUMERABLE};
use std::cell::RefCell;

/// Slots of collected handles of one realm: (is iterator, doc, slot).
///
/// Per realm, not per thread: `doc` numbers are the realm's own (its main
/// document is 0, its `DOMParser` documents 1, 2, ...), and the realms of
/// a page's frames and of the next page in the tab share the thread. A
/// thread-wide list let one realm release another realm's slots, in a
/// document it doesn't have.
pub(crate) type FreedSlots = std::rc::Rc<RefCell<Vec<(bool, u32, usize, Option<DocumentWeak>)>>>;

/// All wrappers of a live point have one owner. Its native slot can move
/// when a detached boundary subtree is adopted into a different document.
#[derive(Clone)]
struct LivePoint(Rc<RefCell<PointOwner>>);

struct PointOwner {
    location: PointLocation,
    shared_id: Option<u64>,
}

struct PointLocation {
    auxiliary: Option<crate::AuxiliaryDocument>,
    frame_arena: Option<FrameDocument>,
    frame: u64,
    doc: u32,
    slot: usize,
    freed: FreedSlots,
    identity: DocumentWeak,
}

type PointsBySlot = HashMap<usize, Weak<RefCell<PointOwner>>>;

rabbithole_tls::thread_local! {
    // Document identities are arena identities, independent of which realm's
    // local number was used to address a document from a same-origin frame.
    static POINT_OWNERS: RefCell<HashMap<DocumentWeak, PointsBySlot>> = RefCell::new(HashMap::new());
}

impl PointLocation {
    fn new(doc: u32, slot: usize, identity: DocumentWeak) -> Self {
        Self {
            auxiliary: crate::AuxiliaryDocument::lookup(doc),
            frame_arena: FrameDocument::lookup(doc),
            frame: crate::env::with_env(|env| env.frame_id()),
            doc,
            slot,
            freed: freed_slots(),
            identity,
        }
    }

    fn local_doc(&self) -> Option<u32> {
        if let Some(arena) = &self.frame_arena {
            return Some(arena.local_doc());
        }
        if Rc::ptr_eq(&self.freed, &state().borrow().live_freed) {
            return Some(self.doc);
        }
        if let Some(arena) = &self.auxiliary {
            return Some(arena.local_id());
        }
        let target = if self.doc == 0 {
            self.frame
        } else {
            frame_id_of(self.doc)?
        };
        let here = crate::env::with_env(|env| env.frame_id());
        if target == here {
            Some(0)
        } else {
            frame_doc_ref(target)
        }
    }

    fn unregister(&self) {
        let _ = POINT_OWNERS.try_with(|owners| {
            let mut owners = owners.borrow_mut();
            if let Some(slots) = owners.get_mut(&self.identity) {
                slots.remove(&self.slot);
                if slots.is_empty() {
                    owners.remove(&self.identity);
                }
            }
        });
    }
}

impl Drop for PointOwner {
    fn drop(&mut self) {
        let location = &self.location;
        location.unregister();
        let auxiliary = location.auxiliary.clone().or_else(|| location.frame_arena.as_ref()?.retired());
        if let Some(arena) = auxiliary {
            if arena.try_write(|doc| doc.remove_live_point(location.slot)).is_some() {
                return;
            }
        }
        if let Ok(mut freed) = location.freed.try_borrow_mut() {
            freed.push((false, location.doc, location.slot, Some(location.identity.clone())));
        }
    }
}

impl LivePoint {
    fn new(doc: u32, slot: usize, identity: DocumentWeak) -> Self {
        let point = Self(Rc::new(RefCell::new(PointOwner {
            location: PointLocation::new(doc, slot, identity),
            shared_id: None,
        })));
        point.register();
        point
    }

    fn register(&self) {
        let owner = self.0.borrow();
        let location = &owner.location;
        POINT_OWNERS.with(|owners| {
            owners.borrow_mut().entry(location.identity.clone()).or_default()
                .insert(location.slot, Rc::downgrade(&self.0));
        });
    }

    fn position(&self) -> Option<(u32, usize, BoundaryPoint)> {
        let owner = self.0.borrow();
        let location = &owner.location;
        let doc = location.local_doc()?;
        with_doc(doc, |d| {
            if !location.identity.is_for_live_points(d) {
                return None;
            }
            Some((doc, location.slot, d.live_point(location.slot)?))
        })
    }

    fn relocate(&self, from_doc: u32, to_doc: u32, point: BoundaryPoint) {
        let (slot, identity) = with_doc(to_doc, |doc| (doc.add_live_point(point), doc.live_point_identity()));
        {
            let mut owner = self.0.borrow_mut();
            let previous = &owner.location;
            previous.unregister();
            with_doc(from_doc, |doc| doc.remove_live_point(previous.slot));
            let mut location = PointLocation::new(to_doc, slot, identity);
            if to_doc == 0 && owner.shared_id.is_some() {
                location.frame_arena = crate::env::with_env(|env| env.frame_document_handle(env.frame_id()))
                    .filter(|arena| arena.matches(&location.identity));
            }
            owner.location = location;
        }
        self.register();
    }

    fn wrapper(&self, realm: &mut Realm) -> Value {
        let object = realm.new_object_with_proto(Some(proto("__LiveBoundary")));
        realm.set_host_data(object, Box::new(self.clone()), rabbithole_js::Holds::Node);
        Value::Object(object)
    }

    /// The opposite side of the frame bridge can still hold this point
    /// after the context replaces its document. Keep the matching arena.
    fn retain_frame_arena(&self) {
        let mut owner = self.0.borrow_mut();
        let location = &mut owner.location;
        if location.frame_arena.is_none() {
            location.frame_arena = location.local_doc()
                .and_then(FrameDocument::lookup)
                .filter(|arena| arena.matches(&location.identity));
        }
    }

    fn shared_id(&self) -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        *self.0.borrow_mut().shared_id.get_or_insert_with(|| NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

/// Move points whose containers remain in the adopted subtree after removal
/// steps. This applies to already-detached subtrees; removal from a parent
/// takes attached points out of the subtree before adoption.
pub(crate) fn adopt_live_points(moves: &[(NodeRef, NodeRef)]) {
    let Some(&(from, to)) = moves.first() else { return };
    let pending = with_doc(from.doc, |doc| {
        if doc.live_points.is_empty() {
            return Vec::new();
        }
        let identity = doc.live_point_identity();
        POINT_OWNERS.with(|owners| {
            let owners = owners.borrow();
            let Some(slots) = owners.get(&identity) else { return Vec::new() };
            let nodes: HashMap<_, _> = moves.iter().map(|(from, to)| (from.node, to.node)).collect();
            slots.iter().filter_map(|(&slot, owner)| {
                let point = doc.live_point(slot)?;
                let node = *nodes.get(&point.node)?;
                Some((LivePoint(owner.upgrade()?), BoundaryPoint { node, offset: point.offset }))
            }).collect()
        })
    });
    for (owner, point) in pending {
        owner.relocate(from.doc, to.doc, point);
    }
}

#[derive(Clone)]
pub struct SharedRange { start: LivePoint, end: LivePoint }

impl PartialEq for SharedRange {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.start.0,&other.start.0) && Rc::ptr_eq(&self.end.0,&other.end.0)
    }
}

impl std::fmt::Debug for SharedRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("SharedRange") }
}

impl SharedRange {
    fn cache() -> (crate::frames::BridgeObjectCache, rabbithole_js::PropertyKey) {
        let st = state();
        let mut st = st.borrow_mut();
        let key = rabbithole_js::PropertyKey::Symbol(st.shared_range_lifetime);
        let cache = st.shared_ranges.get_or_insert_with(Default::default).clone();
        (cache, key)
    }

    pub(crate) fn export(realm: &mut Realm, range: Value) -> Option<Self> {
        let factory = state().borrow().factories.get("rangePoints")?.clone();
        let _range = realm.root(range.clone());
        let handles = realm.call(factory, Value::Undefined, std::slice::from_ref(&range)).ok()?;
        if !handles.is_object() { return None; }
        let _handles = realm.root(handles.clone());
        let a = realm.get_str(handles.clone(), "0").ok()?;
        let b = realm.get_str(handles, "1").ok()?;
        let shared = Self {
            start: realm.host_data::<LivePoint>(a.as_object()?)?.clone(),
            end: realm.host_data::<LivePoint>(b.as_object()?)?.clone(),
        };
        let id = shared.start.shared_id();
        shared.end.shared_id();
        let object = range.as_object()?;
        let (cache, key) = Self::cache();
        if crate::frames::cached_bridge_object(realm, &cache, &key, id).and_then(|v| v.as_object()) != Some(object) {
            crate::frames::cache_bridge_object(realm, &cache, key, id, object, object);
        }
        Some(shared)
    }

    pub(crate) fn wrapper(&self, realm: &mut Realm) -> JsResult<Value> {
        let id = self.start.shared_id();
        let (cache, key) = Self::cache();
        if let Some(wrapper) = crate::frames::cached_bridge_object(realm, &cache, &key, id) {
            return Ok(wrapper);
        }
        let factory = state().borrow().factories.get("sharedRange").cloned();
        let Some(factory) = factory else { return Ok(Value::Undefined) };
        self.start.retain_frame_arena();
        self.end.retain_frame_arena();
        let a = self.start.wrapper(realm);
        let _start = realm.root(a.clone());
        let b = self.end.wrapper(realm);
        let wrapper = realm.call(factory, Value::Undefined, &[a,b])?;
        if let Some(object) = wrapper.as_object() {
            crate::frames::cache_bridge_object(realm, &cache, key, id, object, object);
        }
        Ok(wrapper)
    }
}

/// A live NodeIterator position owned by a JS handle.
struct IterHandle {
    doc: u32,
    slot: usize,
    freed: FreedSlots,
}

impl Drop for IterHandle {
    fn drop(&mut self) {
        if let Ok(mut f) = self.freed.try_borrow_mut() {
            f.push((true, self.doc, self.slot, None));
        }
    }
}

fn freed_slots() -> FreedSlots {
    state().borrow().live_freed.clone()
}

/// Release the slots of this realm's collected handles.
fn purge() {
    let freed = std::mem::take(&mut *freed_slots().borrow_mut());
    for (iter, doc, slot, identity) in freed {
        with_doc(doc, |d| {
            if identity.is_some_and(|id| !id.is_for_live_points(d)) { return; }
            if iter { d.remove_live_iterator(slot) } else { d.remove_live_point(slot) }
        });
    }
}

fn node_arg(realm: &mut Realm, v: &Value) -> JsResult<NodeRef> {
    match node_of(realm, v) {
        Some(n) => Ok(n),
        None => Err(realm.throw_type_error("parameter 1 is not of type 'Node'.")),
    }
}

fn offset_arg(realm: &mut Realm, v: Value) -> JsResult<usize> {
    Ok(realm.to_number(v)? as i64 as u32 as usize)
}

fn handle_obj(realm: &mut Realm, this: &Value) -> JsResult<rabbithole_js::ObjectId> {
    match this.v() {
        V::Object(o) if realm.host_data::<LivePoint>(o).is_some() || realm.host_data::<IterHandle>(o).is_some() => Ok(o),
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

// ---------------------------------------------------------- boundary points

/// Range insertion must validate the original reference child before it
/// splits a text node, which would otherwise already mutate live ranges.
fn check_range_insertion(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let parent = node_arg(realm, &arg(args, 0))?;
    let child = node_arg(realm, &arg(args, 1))?;
    let reference = node_arg(realm, &arg(args, 2))?;
    crate::node::ensure_insert_validity(realm, parent, child, Some(reference.node), false)?;
    Ok(Value::Undefined)
}

/// `liveBoundary(node, offset)`: a handle whose `node` / `offset` follow
/// DOM mutations.
fn live_boundary(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    purge();
    let n = node_arg(realm, &arg(args, 0))?;
    let offset = offset_arg(realm, arg(args, 1))?;
    let (slot, identity) = with_doc(n.doc, |doc| {
        (doc.add_live_point(BoundaryPoint { node: n.node, offset }), doc.live_point_identity())
    });
    Ok(LivePoint::new(n.doc, slot, identity).wrapper(realm))
}

fn point(realm: &mut Realm, this: &Value) -> JsResult<(rabbithole_js::ObjectId, u32, usize, BoundaryPoint)> {
    let o = handle_obj(realm, this)?;
    let Some(handle) = realm.host_data::<LivePoint>(o) else {
        return Err(realm.throw_type_error("Illegal invocation"));
    };
    handle.position().map(|(doc, slot, point)| (o, doc, slot, point)).ok_or_else(||
        crate::misc::dom_exception(realm, "InvalidStateError", "The range's document is unavailable."))
}

/// Read the live handles directly so layout tracks mutations and adoption.
fn range_client_rects(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    use crate::element::{dom_rect, rect_list};
    let (_, doc, _, start) = point(realm, &arg(args, 0))?;
    let (_, other, _, end) = point(realm, &arg(args, 1))?;
    let frame = frame_id_of(doc);
    if doc != other || (doc != 0 && frame.is_none()) {
        return rect_list(realm, Vec::new());
    }
    let boxes = crate::env::with_env(|env| env.range_client_rects(frame, start, end));
    let rects = boxes.into_iter().map(|r| dom_rect(realm, r.x, r.y, r.w, r.h)).collect();
    rect_list(realm, rects)
}

fn boundary_node_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let (_, doc, _, p) = point(realm, &this)?;
    Ok(wrap(realm, NodeRef { doc, node: p.node }))
}

fn boundary_node_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let (o, doc, slot, p) = point(realm, &this)?;
    let n = node_arg(realm, &arg(args, 0))?;
    let new_point = BoundaryPoint { node: n.node, offset: p.offset };
    if n.doc == doc {
        with_doc(doc, |doc| doc.set_live_point(slot, new_point));
    } else if let Some(handle) = realm.host_data::<LivePoint>(o) {
        handle.relocate(doc, n.doc, new_point);
    }
    Ok(Value::Undefined)
}

fn boundary_offset_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let (_, _, _, p) = point(realm, &this)?;
    Ok(Value::Number(p.offset as f64))
}

fn boundary_offset_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let (_, doc, slot, p) = point(realm, &this)?;
    let offset = offset_arg(realm, arg(args, 0))?;
    with_doc(doc, |d| d.set_live_point(slot, BoundaryPoint { node: p.node, offset }));
    Ok(Value::Undefined)
}

// ------------------------------------------------------ iterator positions

/// `liveIteratorPosition(root, node, before)`: a NodeIterator position
/// (`node`, `before`) that follows the pre-removing steps.
fn live_iterator_position(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    purge();
    let root = node_arg(realm, &arg(args, 0))?;
    let n = node_arg(realm, &arg(args, 1))?;
    let before = realm.to_boolean(&arg(args, 2));
    let node = if n.doc == root.doc { n.node } else { root.node };
    let slot = with_doc(root.doc, |d| d.add_live_iterator(IteratorPosition { root: root.node, node, before }));
    let o = realm.new_object_with_proto(Some(proto("__LiveIteratorPosition")));
    realm.set_host_data(o, Box::new(IterHandle { doc: root.doc, slot, freed: freed_slots() }), rabbithole_js::Holds::Node);
    Ok(Value::Object(o))
}

fn iter_pos(realm: &mut Realm, this: &Value) -> JsResult<(u32, usize, IteratorPosition)> {
    let o = handle_obj(realm, this)?;
    let Some(h) = realm.host_data::<IterHandle>(o) else { return Err(realm.throw_type_error("Illegal invocation")) };
    let (doc, slot) = (h.doc, h.slot);
    let p = with_doc(doc, |d| d.live_iterator(slot)).unwrap_or(IteratorPosition { root: Document::ROOT, node: Document::ROOT, before: true });
    Ok((doc, slot, p))
}

fn iter_node_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let (doc, _, p) = iter_pos(realm, &this)?;
    Ok(wrap(realm, NodeRef { doc, node: p.node }))
}

fn iter_node_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let (doc, slot, p) = iter_pos(realm, &this)?;
    let n = node_arg(realm, &arg(args, 0))?;
    if n.doc == doc {
        with_doc(doc, |d| d.set_live_iterator(slot, IteratorPosition { node: n.node, ..p }));
    }
    Ok(Value::Undefined)
}

fn iter_before_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let (_, _, p) = iter_pos(realm, &this)?;
    Ok(Value::Bool(p.before))
}

fn iter_before_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let (doc, slot, p) = iter_pos(realm, &this)?;
    let before = realm.to_boolean(&arg(args, 0));
    with_doc(doc, |d| d.set_live_iterator(slot, IteratorPosition { before, ..p }));
    Ok(Value::Undefined)
}

// ------------------------------------------------------------ selection

/// A handle object owning an existing live point slot of document `doc`.
fn adopt_point(realm: &mut Realm, doc: u32, slot: usize) -> Value {
    let identity = with_doc(doc, |doc| doc.live_point_identity());
    LivePoint::new(doc, slot, identity).wrapper(realm)
}

/// `selectionSync(document, knownGeneration)`: `null` when its selection
/// still has the range the caller knows, else `[generation]` (empty) or
/// `[generation, startHandle, endHandle, backward]`: handles owning the
/// selection's boundary points, for a new `Range` object.
fn selection_sync(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let doc = node_arg(realm, &arg(args, 0))?.doc;
    let known = realm.to_number(arg(args, 1))?;
    let generation = with_doc(doc, |d| d.selection_generation());
    if known == generation as f64 {
        return Ok(Value::Null);
    }
    purge();
    let (generation, sel) = with_doc(doc, |d| (d.selection_generation(), d.selection_slots()));
    let Some(sel) = sel else {
        return Ok(array(realm, vec![Value::Number(generation as f64)]));
    };
    let (start, end, generation) = if sel.owned {
        with_doc(doc, |d| d.disown_selection_slots());
        (sel.start, sel.end, generation)
    } else {
        // Slots of a Range this realm doesn't know: copy the points.
        with_doc(doc, |d| {
            let (a, b) = (d.live_point(sel.start), d.live_point(sel.end));
            let a = d.add_live_point(a.unwrap_or(BoundaryPoint { node: Document::ROOT, offset: 0 }));
            let b = d.add_live_point(b.unwrap_or(BoundaryPoint { node: Document::ROOT, offset: 0 }));
            let g = d.set_selection_slots(a, b, sel.backward);
            (a, b, g)
        })
    };
    let a = adopt_point(realm, doc, start);
    let b = adopt_point(realm, doc, end);
    Ok(array(realm, vec![Value::Number(generation as f64), a, b, Value::Bool(sel.backward)]))
}

/// `selectionSet(document, startHandle, endHandle, backward)`: make a
/// `Range`'s boundary points the document's selection (`null`: empty
/// selection). Returns the new generation.
fn selection_set(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let doc = node_arg(realm, &arg(args, 0))?.doc;
    let args = &args[1.min(args.len())..];
    let a = arg(args, 0);
    if matches!(a, Value::Null | Value::Undefined) {
        let generation = with_doc(doc, |d| {
            d.clear_selection();
            d.selection_generation()
        });
        return Ok(Value::Number(generation as f64));
    }
    let (_, da, sa, _) = point(realm, &a)?;
    let (_, db, sb, _) = point(realm, &arg(args, 1))?;
    let backward = realm.to_boolean(&arg(args, 2));
    if da != doc || db != doc {
        return Err(realm.throw_type_error("selection range of another document"));
    }
    let generation = with_doc(doc, |d| d.set_selection_slots(sa, sb, backward));
    Ok(Value::Number(generation as f64))
}

/// `selectionText(document)`: rendered text when available. With no
/// layout in this realm, filter inert text in the selection's document.
fn selection_text(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let doc = node_arg(realm, &arg(args, 0))?.doc;
    if doc == 0 {
        if let Some(text) = crate::env::with_env(|env| env.selection_text()) {
            return Ok(Value::str(&text));
        }
    }

    Ok(with_doc(doc, |doc| {
        let Some(sel) = doc.selection() else { return Value::Null };
        let mut ranges = doc.text_in_range(sel.start, sel.end);
        let unfiltered_len = ranges.len();
        ranges.retain(|&(node, _, _)| !doc.is_inert(node));
        if ranges.len() == unfiltered_len {
            return Value::Null; // Use the ordinary Range stringifier in JavaScript.
        }

        let mut units = Vec::new();
        for (node, start, end) in ranges {
            if let Some(text) = doc.text(node) {
                units.extend(text.encode_utf16().skip(start).take(end - start));
            }
        }
        Value::String(rabbithole_js::JsStr::from_units(units))
    }))
}

fn textarea_selection_text(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if node_arg(realm, &arg(args, 0))?.doc != 0 {
        return Ok(Value::str(""));
    }
    let Some(focused) = state().borrow().focused else { return Ok(Value::str("")); };
    Ok(with_doc(0, |doc| {
        let is_textarea = doc.element(focused).is_some_and(|element| {
            element.ns == rabbithole_dom::Namespace::Html && element.tag == "textarea"
        });
        if !is_textarea || doc.tree_root(focused) != Document::ROOT {
            return Value::str("");
        }
        let selection = doc.control_selection(focused);
        if selection.start == selection.end {
            return Value::str("");
        }
        let value = doc.control_value(focused).map(str::to_owned).unwrap_or_else(|| doc.text_content(focused));
        let units = value.encode_utf16().skip(selection.start).take(selection.end - selection.start).collect();
        Value::String(rabbithole_js::JsStr::from_units(units))
    }))
}

/// `caretPositionFromPoint(x, y)`: `[textNode, offset]` nearest to a
/// viewport point, or `null`.
fn caret_position_from_point(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let x = realm.to_number(arg(args, 0))? as f32;
    let y = realm.to_number(arg(args, 1))? as f32;
    match crate::env::with_env(|env| env.caret_position(x, y)) {
        Some((node, offset)) => {
            let n = wrap(realm, NodeRef { doc: 0, node });
            Ok(array(realm, vec![n, Value::Number(offset as f64)]))
        }
        None => Ok(Value::Null),
    }
}

/// `setHighlights(flat)`: the registered custom highlights for painting,
/// flattened as `name, priority, count` followed by `count` ranges of five
/// values: `0, startHandle, _, endHandle, _` for a live `Range` or
/// `1, startNode, startOffset, endNode, endOffset` for a `StaticRange`.
fn set_highlights(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    use rabbithole_dom::{CustomHighlight, HighlightRange};
    let flat = arg(args, 0);
    let len_v = realm.get_str(flat.clone(), "length")?;
    let len = realm.to_number(len_v)?.max(0.0) as usize;
    let mut items = Vec::with_capacity(len);
    for i in 0..len {
        items.push(realm.get_str(flat.clone(), &i.to_string())?);
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 <= items.len() {
        let name = realm.to_rust_string(items[i].clone())?;
        let priority = realm.to_number(items[i + 1].clone())? as i32;
        let count = realm.to_number(items[i + 2].clone())? as usize;
        i += 3;
        let mut ranges = Vec::new();
        for _ in 0..count {
            if i + 5 > items.len() {
                break;
            }
            let kind = realm.to_number(items[i].clone())?;
            if kind == 0.0 {
                if let (Ok((_, 0, a, _)), Ok((_, 0, b, _))) = (point(realm, &items[i + 1]), point(realm, &items[i + 3])) {
                    ranges.push(HighlightRange::Live(a, b));
                }
            } else if let (Some(a), Some(b)) = (node_of(realm, &items[i + 1]), node_of(realm, &items[i + 3])) {
                if a.doc == 0 && b.doc == 0 {
                    let so = realm.to_number(items[i + 2].clone())? as usize;
                    let eo = realm.to_number(items[i + 4].clone())? as usize;
                    ranges.push(HighlightRange::Static(BoundaryPoint { node: a.node, offset: so }, BoundaryPoint { node: b.node, offset: eo }));
                }
            }
            i += 5;
        }
        out.push(CustomHighlight { name, priority, ranges });
    }
    with_doc(0, |d| d.set_custom_highlights(out));
    Ok(Value::Undefined)
}

/// Add `liveBoundary` / `liveIteratorPosition` to the `__rhNative` object.
pub(crate) fn install(realm: &mut Realm, natives: rabbithole_js::ObjectId) {
    const ACC: u8 = CONFIGURABLE | ENUMERABLE;
    let bp = realm.new_object();
    realm.define_accessor(bp, "node", Some(boundary_node_get), Some(boundary_node_set), ACC);
    realm.define_accessor(bp, "offset", Some(boundary_offset_get), Some(boundary_offset_set), ACC);
    realm.extra_roots.push(Value::Object(bp));
    state().borrow_mut().protos.insert("__LiveBoundary", bp);
    let ip = realm.new_object();
    realm.define_accessor(ip, "node", Some(iter_node_get), Some(iter_node_set), ACC);
    realm.define_accessor(ip, "before", Some(iter_before_get), Some(iter_before_set), ACC);
    realm.extra_roots.push(Value::Object(ip));
    state().borrow_mut().protos.insert("__LiveIteratorPosition", ip);
    realm.define_method(natives, "checkRangeInsertion", 3, check_range_insertion);
    realm.define_method(natives, "liveBoundary", 2, live_boundary);
    realm.define_method(natives, "rangeClientRects", 2, range_client_rects);
    realm.define_method(natives, "liveIteratorPosition", 3, live_iterator_position);
    realm.define_method(natives, "selectionSync", 2, selection_sync);
    realm.define_method(natives, "selectionSet", 4, selection_set);
    realm.define_method(natives, "selectionText", 1, selection_text);
    realm.define_method(natives, "textareaSelectionText", 1, textarea_selection_text);
    realm.define_method(natives, "caretPositionFromPoint", 2, caret_position_from_point);
    realm.define_method(natives, "setHighlights", 1, set_highlights);
}
