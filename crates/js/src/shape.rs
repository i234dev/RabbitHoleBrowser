//! Hidden classes ("shapes") and the object property storage built on them.
//!
//! Objects with few properties share an immutable [`Shape`] describing their
//! key layout (keys in insertion order → slot index) and keep only a
//! `Vec<Property>` of values. Adding a property follows a transition to a
//! child shape, so objects built the same way end up with the same shape,
//! which is what lets the interpreter's inline caches replace a property
//! lookup by a shape-id comparison plus an indexed load.
//!
//! Shapes record keys only; property attributes live with the values (an
//! attribute change does not change the shape, and caches re-check the
//! attributes they depend on).
//!
//! Objects with many properties, or from which a property was deleted,
//! switch to dictionary mode (insertion-ordered entries plus a hash index).
//! A dictionary gets a fresh id on every change of its key set, so a cached
//! id is still proof that a key is absent or at a known index.

use crate::heap::Property;
use crate::value::{FxBuild, JsStr, PropertyKey};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::rc::{Rc, Weak};

rabbithole_tls::thread_local! {
    /// Property vectors of collected objects, reused by new objects (saves
    /// an allocation per object for short-lived ones).
    static VALUE_POOL: RefCell<Vec<Vec<Property>>> = const { RefCell::new(Vec::new()) };
    /// Exact-capacity vectors of functions (capacity 2 and 3), see
    /// [`PropertyMap::with_shape_exact`].
    static EXACT_POOL: RefCell<[Vec<Vec<Property>>; 2]> = const { RefCell::new([Vec::new(), Vec::new()]) };
}

/// Drop the recycled property vectors of this thread (memory trim).
pub(crate) fn clear_value_pool() {
    let pool = VALUE_POOL.with(|p| std::mem::take(&mut *p.borrow_mut()));
    drop(pool);
    let exact = EXACT_POOL.with(|p| std::mem::take(&mut *p.borrow_mut()));
    drop(exact);
}

/// An empty property vector, recycled when possible.
#[inline]
fn fresh_values() -> Vec<Property> {
    VALUE_POOL.with(|p| p.borrow_mut().pop()).unwrap_or_else(|| Vec::with_capacity(4))
}

/// Largest number of properties kept in shape mode.
pub const MAX_SHAPED: usize = 128;
/// Id of the empty root shape.
pub const ROOT_SHAPE_ID: u32 = 1;
/// Id of the shape of plain functions whose `prototype` object is not
/// created yet (see [`lazy_fn_shape`]).
pub const LAZY_FN_SHAPE_ID: u32 = 2;
/// Arrays and boxed strings already have an own `length` outside the map.
const LENGTH_ROOT_ID: u32 = 3;
/// First id handed out by [`fresh_id`].
const FIRST_FRESH_ID: u32 = 4;
/// Shapes up to this size are searched linearly (larger ones use an index).
const LINEAR_LOOKUP: usize = 8;

rabbithole_tls::thread_local! {
    static NEXT_ID: Cell<u32> = const { Cell::new(FIRST_FRESH_ID) };
    static ROOT: Rc<Shape> = Shape::empty_root(ROOT_SHAPE_ID);
    static LENGTH_ROOT: Rc<Shape> = Shape::empty_root(LENGTH_ROOT_ID);
}

/// A fresh id for a shape or a dictionary key set (0 is reserved as "no
/// id"). Ids are unique until they run out: the counter then stops at
/// `u32::MAX` instead of wrapping, every map made from then on carries that
/// id, and nothing is cached for any of them (see [`ids_exhausted`]), so no
/// cache holds an id that two layouts share. This is only safe together with
/// `PropertyMap::resync`, which advances the prototype epoch on key-set
/// changes whatever the ids are: once the ids have stopped, every later
/// change keeps the same id.
pub fn fresh_id() -> u32 {
    NEXT_ID.with(|n| {
        let id = n.get();
        n.set(id.saturating_add(1));
        id
    })
}

/// The ids have run out (see [`fresh_id`]): maps made from now on share one
/// id, so the inline caches and the other shape-keyed memos do not fill.
pub fn ids_exhausted() -> bool {
    NEXT_ID.with(|n| n.get() == u32::MAX)
}

/// Test hook: set the next id. Callers run in a process of their own.
#[doc(hidden)]
pub fn set_next_id_for_tests(v: u32) {
    NEXT_ID.with(|n| n.set(v));
}

/// The children of a shape with more than 16 of them, by key and by id
/// (see [`Shape::transition_to`]). Few shapes have that many, so the two
/// tables are not part of every shape.
#[derive(Default)]
struct ManyTransitions {
    map: HashMap<PropertyKey, Weak<Shape>, FxBuild>,
    by_id: HashMap<u32, Weak<Shape>, FxBuild>,
}

struct Transitions {
    /// (key, child, child's id). Empty once `many` is in use.
    small: Vec<(PropertyKey, Weak<Shape>, u32)>,
    many: Option<Box<ManyTransitions>>,
    /// Every key in `small` is an interned string (an interned key that
    /// matches none by identity matches none).
    small_interned: bool,
}

impl Default for Transitions {
    fn default() -> Self {
        Transitions { small: Vec::new(), many: None, small_interned: true }
    }
}

/// Identity word of a key for [`Shape::ids`] (0 for symbols).
#[inline(always)]
fn id_word(key: &PropertyKey) -> u64 {
    match key {
        PropertyKey::String(s) => s.bits(),
        PropertyKey::Symbol(_) => 0,
    }
}

#[inline(always)]
fn interned_string(key: &PropertyKey) -> bool {
    matches!(key, PropertyKey::String(s) if s.is_interned())
}

pub struct Shape {
    pub id: u32,
    len: u32,
    /// Identity words of the first keys (string handles; 0 for symbols):
    /// the usual lookup compares these without leaving the shape.
    ids: [u64; LINEAR_LOOKUP],
    /// Every key is an interned string.
    all_interned: bool,
    /// Key storage shared along a linear transition chain; this shape's
    /// keys are `keys[..len]`.
    keys: Rc<RefCell<Vec<PropertyKey>>>,
    /// Keeps the transition path alive (so equal layouts keep equal ids).
    #[allow(dead_code)]
    parent: Option<Rc<Shape>>,
    transitions: RefCell<Transitions>,
    /// Slot of each key of `keys` (shared with it along the chain, so an
    /// object built one property at a time indexes each key once).
    index: Rc<RefCell<KeyIndex>>,
}

/// Hash index of a shared key vector: the slots of its first `built`
/// keys. A key appears once in the vector (it is appended only to the
/// shape at the end of it, for a key that shape lacks), so a shape of
/// length `len` has the key iff its slot is below `len`.
#[derive(Default)]
struct KeyIndex {
    map: HashMap<PropertyKey, u32, FxBuild>,
    built: usize,
}

impl std::fmt::Debug for Shape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Shape#{}({})", self.id, self.len)
    }
}

#[inline]
fn key_eq(a: &PropertyKey, b: &PropertyKey) -> bool {
    match (a, b) {
        (PropertyKey::String(x), PropertyKey::String(y)) => x == y,
        (PropertyKey::Symbol(x), PropertyKey::Symbol(y)) => x == y,
        _ => false,
    }
}

rabbithole_tls::thread_local! {
    static LAZY_FN: OnceCell<Rc<Shape>> = const { OnceCell::new() };
}

/// The shape of a plain function whose `prototype` property is pending:
/// the keys of `ln` (`length`, `name`) under the reserved id
/// [`LAZY_FN_SHAPE_ID`], reached by no transition. Such a function must be
/// given its prototype (`Realm::materialize_prototype`) before its key set
/// is read or changed, or `prototype` is looked up on it; everything else
/// (its `length` and `name`, inherited properties, inline caches for other
/// keys) works on this shape as on any other.
pub fn lazy_fn_shape(ln: &Rc<Shape>) -> Rc<Shape> {
    LAZY_FN.with(|c| {
        c.get_or_init(|| {
            Rc::new(Shape {
                id: LAZY_FN_SHAPE_ID,
                len: ln.len,
                ids: ln.ids,
                all_interned: ln.all_interned,
                keys: ln.keys.clone(),
                parent: ln.parent.clone(),
                transitions: RefCell::new(Transitions::default()),
                // Same key vector as `ln`: share its key index.
                index: ln.index.clone(),
            })
        })
        .clone()
    })
}

/// Is `key` the string `prototype`?
#[inline]
pub fn is_prototype_key(key: &PropertyKey) -> bool {
    matches!(key, PropertyKey::String(s) if s.eq_str("prototype"))
}

impl Shape {
    fn empty_root(id: u32) -> Rc<Shape> {
        Rc::new(Shape {
            id,
            len: 0,
            ids: [0; LINEAR_LOOKUP],
            all_interned: true,
            keys: Rc::new(RefCell::new(Vec::new())),
            parent: None,
            transitions: RefCell::new(Transitions::default()),
            index: Rc::default(),
        })
    }

    pub fn root() -> Rc<Shape> {
        ROOT.with(|r| r.clone())
    }

    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// Slot of `key`, if present.
    pub fn find(&self, key: &PropertyKey) -> Option<u32> {
        let n = self.len as usize;
        if n <= LINEAR_LOOKUP {
            // Identity first: interned names usually match by pointer.
            if let PropertyKey::String(k) = key {
                let b = k.bits();
                if let Some(i) = self.ids[..n].iter().position(|&w| w == b) {
                    return Some(i as u32);
                }
                // Interned names differ from each other by identity.
                if self.all_interned && k.is_interned() {
                    return None;
                }
            }
            let keys = self.keys.borrow();
            return keys[..n].iter().position(|x| key_eq(x, key)).map(|i| i as u32);
        }
        let mut index = self.index.borrow_mut();
        if index.built < n {
            let keys = self.keys.borrow();
            let KeyIndex { map, built } = &mut *index;
            map.reserve(keys.len() - *built);
            for (i, k) in keys.iter().enumerate().skip(*built) {
                map.insert(k.clone(), i as u32);
            }
            *built = keys.len();
        }
        index.map.get(key).copied().filter(|&i| i < self.len)
    }

    pub fn key_at(&self, slot: usize) -> PropertyKey {
        self.keys.borrow()[slot].clone()
    }

    pub fn keys(&self) -> Vec<PropertyKey> {
        self.keys.borrow()[..self.len as usize].to_vec()
    }

    /// The child shape with `key` appended (created on first use).
    pub fn add(self: &Rc<Shape>, key: &PropertyKey) -> Rc<Shape> {
        if let Some(s) = self.lookup_transition(key) {
            return s;
        }
        let n = self.len as usize;
        let (keys, index) = {
            let mut shared = self.keys.borrow_mut();
            if shared.len() == n {
                shared.push(key.clone());
                (self.keys.clone(), self.index.clone())
            } else {
                let mut v = Vec::with_capacity(n + 4);
                v.extend_from_slice(&shared[..n]);
                v.push(key.clone());
                (Rc::new(RefCell::new(v)), Rc::default())
            }
        };
        let mut ids = self.ids;
        if n < LINEAR_LOOKUP {
            ids[n] = id_word(key);
        }
        let child = Rc::new(Shape {
            id: fresh_id(),
            len: self.len + 1,
            ids,
            all_interned: self.all_interned && interned_string(key),
            keys,
            parent: Some(self.clone()),
            transitions: RefCell::new(Transitions::default()),
            index,
        });
        let mut t = self.transitions.borrow_mut();
        let t = &mut *t;
        let weak = Rc::downgrade(&child);
        match &mut t.many {
            Some(m) => {
                m.map.insert(key.clone(), weak.clone());
                if m.by_id.len() >= 2 * m.map.len() + 16 {
                    m.by_id.retain(|_, w| w.strong_count() > 0);
                }
                m.by_id.insert(child.id, weak);
            }
            None => {
                if t.small.len() >= 16 {
                    t.small.retain(|(_, w, _)| w.strong_count() > 0);
                }
                if t.small.len() >= 16 {
                    let mut m = Box::<ManyTransitions>::default();
                    for (k, w, id) in std::mem::take(&mut t.small) {
                        m.by_id.insert(id, w.clone());
                        m.map.insert(k, w);
                    }
                    m.map.insert(key.clone(), weak.clone());
                    m.by_id.insert(child.id, weak);
                    t.many = Some(m);
                } else {
                    t.small_interned &= interned_string(key);
                    // Most shapes have a single child: no room for four.
                    if t.small.capacity() == 0 {
                        t.small.reserve_exact(1);
                    }
                    t.small.push((key.clone(), weak, child.id));
                }
            }
        }
        child
    }

    /// An existing transition for string key `key` (no key construction).
    #[inline]
    pub fn lookup_transition_str(&self, key: &JsStr) -> Option<Rc<Shape>> {
        let t = self.transitions.borrow();
        if t.many.is_none() {
            for (x, w, _) in t.small.iter() {
                if let PropertyKey::String(s) = x {
                    if s.ptr_eq(key) {
                        return w.upgrade();
                    }
                }
            }
        }
        drop(t);
        self.lookup_transition(&PropertyKey::String(key.clone()))
    }

    /// An existing transition for `key`.
    #[inline]
    pub fn lookup_transition(&self, key: &PropertyKey) -> Option<Rc<Shape>> {
        let t = self.transitions.borrow();
        match &t.many {
            Some(m) => m.map.get(key).and_then(|w| w.upgrade()),
            None => {
                if let PropertyKey::String(k) = key {
                    for (x, w, _) in t.small.iter() {
                        if let PropertyKey::String(s) = x {
                            if s.ptr_eq(k) {
                                return w.upgrade();
                            }
                        }
                    }
                    if t.small_interned && k.is_interned() {
                        return None;
                    }
                }
                t.small.iter().find(|(x, _, _)| key_eq(x, key)).and_then(|(_, w, _)| w.upgrade())
            }
        }
    }

    /// The child shape with id `id` (a transition recorded by an inline
    /// cache by its target's id: ids are never reused, so the child with
    /// that id is the transition for the cached key).
    #[inline]
    pub fn transition_to(&self, id: u32) -> Option<Rc<Shape>> {
        let t = self.transitions.borrow();
        if let Some(m) = &t.many {
            return m.by_id.get(&id).and_then(|w| w.upgrade());
        }
        t.small.iter().find(|(_, _, c)| *c == id).and_then(|(_, w, _)| w.upgrade())
    }
}

#[derive(Debug, Clone)]
struct Dict {
    id: u32,
    entries: Vec<Option<(PropertyKey, Property)>>,
    index: HashMap<PropertyKey, usize, FxBuild>,
}

/// The storage of a map: a shape (shape mode) or a dictionary, behind one
/// pointer word. Which one is held is a bit of [`PropertyMap::bits`]
/// (`BIT_DICT`); this union is only read through [`ReprPtr::get`] and
/// [`ReprPtr::get_mut`] with that bit.
union ReprPtr {
    shaped: ManuallyDrop<Rc<Shape>>,
    dict: ManuallyDrop<Box<Dict>>,
}

/// Shared view of the storage of a map.
enum Repr<'a> {
    Shaped(&'a Rc<Shape>),
    Dict(&'a Box<Dict>),
}

/// Mutable view of the storage of a map.
enum ReprMut<'a> {
    Shaped(&'a mut Rc<Shape>),
    Dict(&'a mut Box<Dict>),
}

impl ReprPtr {
    #[inline(always)]
    fn get(&self, dict: bool) -> Repr<'_> {
        // SAFETY: `dict` is the tag kept in step with the variant written.
        unsafe {
            if dict {
                Repr::Dict(&self.dict)
            } else {
                Repr::Shaped(&self.shaped)
            }
        }
    }

    #[inline(always)]
    fn get_mut(&mut self, dict: bool) -> ReprMut<'_> {
        // SAFETY: as in `get`.
        unsafe {
            if dict {
                ReprMut::Dict(&mut self.dict)
            } else {
                ReprMut::Shaped(&mut self.shaped)
            }
        }
    }

    /// Drop the variant `dict` names; the caller overwrites or forgets
    /// the union afterwards.
    #[inline]
    unsafe fn drop_variant(&mut self, dict: bool) {
        // SAFETY: the caller passes the tag of the variant held.
        unsafe {
            if dict {
                ManuallyDrop::drop(&mut self.dict);
            } else {
                ManuallyDrop::drop(&mut self.shaped);
            }
        }
    }
}

/// `PropertyMap::bits`: a cached prototype chain relies on the map.
const BIT_IN_CHAIN: u8 = 1;
/// The storage is a dictionary.
const BIT_DICT: u8 = 2;
/// The object is extensible.
const BIT_EXTENSIBLE: u8 = 4;
/// A host object with indexed properties.
const BIT_INDEXED: u8 = 8;
/// The bits that belong to the object rather than to the storage.
const OBJECT_BITS: u8 = BIT_EXTENSIBLE | BIT_INDEXED;

macro_rules! dict {
    ($s:expr) => {
        ($s.bits.get() & BIT_DICT != 0)
    };
}

/// Read-only view of a property map's storage for the memory census.
pub(crate) enum MapView<'a> {
    Shaped { shape: &'a Rc<Shape>, values: &'a [Property], capacity: usize },
    Dict { entries: &'a [Option<(PropertyKey, Property)>], entries_capacity: usize, index_capacity: usize },
}

impl PropertyMap {
    pub(crate) fn census_view(&self) -> MapView<'_> {
        match self.repr.get(dict!(self)) {
            Repr::Shaped(s) => MapView::Shaped { shape: s, values: &self.values, capacity: self.values.capacity() },
            Repr::Dict(d) => MapView::Dict { entries: &d.entries, entries_capacity: d.entries.capacity(), index_capacity: d.index.capacity() },
        }
    }
}

/// What the thread's shape tree holds (see [`shape_census`]).
#[derive(Debug, Default, Clone)]
pub struct ShapeCensus {
    /// Live shapes reachable from the root through transitions.
    pub shapes: usize,
    /// `size_of::<Shape>()` for each (the `Rc` header included).
    pub shape_bytes: usize,
    /// Distinct shared key vectors and their capacity in bytes.
    pub key_vecs: usize,
    pub key_bytes: usize,
    /// Distinct key indexes (hash maps) and their estimated bytes.
    pub indexes: usize,
    pub index_bytes: usize,
    /// Transition tables (small vectors, hash maps, by-id maps) in bytes.
    pub transition_bytes: usize,
    /// Longest shape.
    pub max_len: usize,
}

/// Walk both shape trees of this thread, once per shape. Key
/// vectors and key indexes are shared along transition chains and counted
/// once by pointer. `on_key` sees every key string of every distinct key
/// vector (so the caller can count the strings).
pub fn shape_census(on_key: &mut dyn FnMut(&JsStr)) -> ShapeCensus {
    use std::collections::HashSet;
    let mut c = ShapeCensus::default();
    let mut seen_keys: HashSet<usize> = HashSet::new();
    let mut seen_idx: HashSet<usize> = HashSet::new();
    let mut stack = vec![Shape::root(), LENGTH_ROOT.with(Rc::clone)];
    while let Some(sh) = stack.pop() {
        c.shapes += 1;
        c.shape_bytes += std::mem::size_of::<Shape>() + 2 * std::mem::size_of::<usize>();
        c.max_len = c.max_len.max(sh.len as usize);
        if seen_keys.insert(Rc::as_ptr(&sh.keys) as usize) {
            let k = sh.keys.borrow();
            c.key_vecs += 1;
            c.key_bytes += k.capacity() * std::mem::size_of::<PropertyKey>() + std::mem::size_of::<RefCell<Vec<PropertyKey>>>() + 2 * std::mem::size_of::<usize>();
            for key in k.iter() {
                if let PropertyKey::String(s) = key {
                    on_key(s);
                }
            }
        }
        if seen_idx.insert(Rc::as_ptr(&sh.index) as usize) {
            let ix = sh.index.borrow();
            c.indexes += 1;
            c.index_bytes += std::mem::size_of::<RefCell<KeyIndex>>() + ix.map.capacity() * (std::mem::size_of::<(PropertyKey, u32)>() + 1);
        }
        let t = sh.transitions.borrow();
        c.transition_bytes += t.small.capacity() * std::mem::size_of::<(PropertyKey, Weak<Shape>, u32)>();
        if let Some(m) = &t.many {
            c.transition_bytes += std::mem::size_of::<ManyTransitions>();
            c.transition_bytes += m.map.capacity() * (std::mem::size_of::<(PropertyKey, Weak<Shape>)>() + 1);
            c.transition_bytes += m.by_id.capacity() * (std::mem::size_of::<(u32, Weak<Shape>)>() + 1);
        }
        for (_, w, _) in t.small.iter() {
            if let Some(ch) = w.upgrade() {
                stack.push(ch);
            }
        }
        if let Some(m) = &t.many {
            for w in m.map.values() {
                if let Some(ch) = w.upgrade() {
                    stack.push(ch);
                }
            }
        }
    }
    c
}

/// Iterator over the properties of a [`PropertyMap`] in insertion order
/// (allocates nothing).
pub enum PropIter<'a> {
    Shaped(std::iter::Zip<std::slice::Iter<'a, PropertyKey>, std::slice::Iter<'a, Property>>),
    Dict(std::slice::Iter<'a, Option<(PropertyKey, Property)>>),
}

impl<'a> Iterator for PropIter<'a> {
    type Item = (&'a PropertyKey, &'a Property);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            PropIter::Shaped(it) => it.next(),
            PropIter::Dict(it) => it.find_map(|e| e.as_ref().map(|(k, p)| (k, p))),
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            PropIter::Shaped(it) => it.size_hint(),
            PropIter::Dict(it) => (0, it.size_hint().1),
        }
    }
}

/// Insertion-ordered property storage (shape mode or dictionary mode).
///
/// The object's own flags (extensible, indexed host object, [[IsHTMLDDA]],
/// class tag) share this struct's padding, which keeps an object table
/// entry small; see [`crate::heap::Object`].
pub struct PropertyMap {
    repr: ReprPtr,
    /// Values of a shape-mode map (empty in dictionary mode). Outside the
    /// enum so that native code can find them at a fixed offset.
    values: Vec<Property>,
    /// Copy of the shape / dictionary id (read by every inline cache
    /// check without dereferencing the shape).
    sid: u32,
    /// `BIT_IN_CHAIN` (some inline cache relies on this object as a member
    /// of a prototype chain: key-set changes advance [`proto_epoch`]),
    /// `BIT_DICT`, `BIT_EXTENSIBLE`, `BIT_INDEXED`.
    bits: Cell<u8>,
    /// [[IsHTMLDDA]] (a byte of its own: native code tests it).
    htmldda: bool,
    /// `Object.prototype.toString` tag override (see `Object::class_name`).
    class_tag: u16,
}

impl Drop for PropertyMap {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: the tag says which variant is held; it is dropped once.
        unsafe { self.repr.drop_variant(dict!(self)) }
    }
}

impl Clone for PropertyMap {
    fn clone(&self) -> PropertyMap {
        let repr = match self.repr.get(dict!(self)) {
            Repr::Shaped(s) => ReprPtr { shaped: ManuallyDrop::new(Rc::clone(s)) },
            Repr::Dict(d) => ReprPtr { dict: ManuallyDrop::new(d.clone()) },
        };
        PropertyMap { repr, values: self.values.clone(), sid: self.sid, bits: self.bits.clone(), htmldda: self.htmldda, class_tag: self.class_tag }
    }
}

impl std::fmt::Debug for PropertyMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PropertyMap").field("len", &self.len()).field("sid", &self.sid).field("dict", &dict!(self)).finish()
    }
}

/// Advanced whenever an object that a deep prototype-chain inline cache
/// went through changes its key set or prototype (see
/// [`PropertyMap::mark_in_chain`]); such caches are valid while it is
/// unchanged.
static PROTO_EPOCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

#[inline(always)]
/// Address of the prototype epoch counter (read by native code).
pub(crate) fn proto_epoch_addr() -> usize {
    &PROTO_EPOCH as *const std::sync::atomic::AtomicU32 as usize
}

pub fn proto_epoch() -> u32 {
    PROTO_EPOCH.load(std::sync::atomic::Ordering::Relaxed)
}

/// The epoch value at which prototype-chain and global caches are off. The
/// counter stops here instead of wrapping: no cache is ever filled while it
/// reads this value, so none holds it and every epoch check fails from then
/// on (the interpreter and native code compare it for equality only).
pub const PROTO_EPOCH_OFF: u32 = u32::MAX;

/// The epoch to stamp into a cache being filled, or `None` once the counter
/// has stopped (see [`PROTO_EPOCH_OFF`]). Callers read it once and use that
/// value, so a cache can never be stamped with the stopped value.
#[inline(always)]
pub fn cacheable_epoch() -> Option<u32> {
    let e = proto_epoch();
    (e != PROTO_EPOCH_OFF).then_some(e)
}

#[inline(never)]
pub fn bump_proto_epoch() {
    // A compare-exchange loop: the increment is applied only to a value
    // below the limit, so concurrent bumps cannot carry the counter past
    // it (a plain `fetch_add` could wrap to 0 when threads race at the end).
    let _ = PROTO_EPOCH.fetch_update(std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed, |e| (e != PROTO_EPOCH_OFF).then(|| e + 1));
}

/// Test hook: put the counter at `v`. Caches filled earlier may validate
/// against a repeated value, so callers run in a process of their own.
#[doc(hidden)]
pub fn set_proto_epoch_for_tests(v: u32) {
    PROTO_EPOCH.store(v, std::sync::atomic::Ordering::Relaxed);
}

impl Default for PropertyMap {
    fn default() -> Self {
        PropertyMap::new()
    }
}

impl PropertyMap {
    /// Offsets of the shape id and of the shape-mode values (a
    /// `Vec<Property>`) in the map, for native code.
    #[cfg(feature = "jit")]
    pub(crate) const SID_OFFSET: usize = std::mem::offset_of!(PropertyMap, sid);
    #[cfg(feature = "jit")]
    pub(crate) const VALUES_OFFSET: usize = std::mem::offset_of!(PropertyMap, values);
    /// Offset of the [[IsHTMLDDA]] byte.
    #[cfg(feature = "jit")]
    pub(crate) const HTMLDDA_OFFSET: usize = std::mem::offset_of!(PropertyMap, htmldda);

    #[inline]
    fn set_dict_bit(&mut self, on: bool) {
        let b = self.bits.get();
        self.bits.set(if on { b | BIT_DICT } else { b & !BIT_DICT });
    }

    /// Replace the storage by `shape`. The new variant and its tag are in
    /// place before the old one is dropped, so a panicking drop cannot
    /// leave the map naming a variant that is already gone.
    fn set_shaped(&mut self, shape: Rc<Shape>) {
        let was_dict = dict!(self);
        let mut old = std::mem::replace(&mut self.repr, ReprPtr { shaped: ManuallyDrop::new(shape) });
        self.set_dict_bit(false);
        // SAFETY: `old` holds the variant `was_dict` names and is dropped once.
        unsafe { old.drop_variant(was_dict) };
    }

    /// Replace the storage by a dictionary (see [`PropertyMap::set_shaped`]).
    fn set_dict(&mut self, d: Box<Dict>) {
        let was_dict = dict!(self);
        let mut old = std::mem::replace(&mut self.repr, ReprPtr { dict: ManuallyDrop::new(d) });
        self.set_dict_bit(true);
        // SAFETY: as in `set_shaped`.
        unsafe { old.drop_variant(was_dict) };
    }

    /// Install `new` as the keys and values, keeping the object's own
    /// flags (extensible, indexed, [[IsHTMLDDA]], class tag) and its
    /// watched state. The values buffer is always a new one, so a watched
    /// map advances the prototype epoch whatever the new id is.
    pub fn replace_keeping_flags(&mut self, new: PropertyMap) {
        let mut new = new;
        let watched = self.in_chain();
        let keep = OBJECT_BITS | if watched { BIT_IN_CHAIN } else { 0 };
        new.bits.set((new.bits.get() & !keep) | (self.bits.get() & keep));
        new.htmldda = self.htmldda;
        new.class_tag = self.class_tag;
        if watched {
            bump_proto_epoch();
        }
        *self = new;
    }

    #[inline(always)]
    pub fn extensible(&self) -> bool {
        self.bits.get() & BIT_EXTENSIBLE != 0
    }
    #[inline]
    pub fn set_extensible(&mut self, on: bool) {
        let b = self.bits.get();
        self.bits.set(if on { b | BIT_EXTENSIBLE } else { b & !BIT_EXTENSIBLE });
    }
    #[inline(always)]
    pub fn indexed(&self) -> bool {
        self.bits.get() & BIT_INDEXED != 0
    }
    #[inline]
    pub fn set_indexed(&mut self, on: bool) {
        let b = self.bits.get();
        self.bits.set(if on { b | BIT_INDEXED } else { b & !BIT_INDEXED });
    }
    #[inline(always)]
    pub fn htmldda(&self) -> bool {
        self.htmldda
    }
    #[inline]
    pub fn set_htmldda(&mut self, on: bool) {
        self.htmldda = on;
    }
    #[inline(always)]
    pub fn class_tag(&self) -> u16 {
        self.class_tag
    }
    #[inline]
    pub fn set_class_tag(&mut self, tag: u16) {
        self.class_tag = tag;
    }

    pub fn new() -> PropertyMap {
        Self::for_object(false)
    }

    /// The same prototype and named slots need not mean the same lookup:
    /// an array can have the prototype of an ordinary object whose `length`
    /// is inherited. Separate transition trees keep that distinction even
    /// after adding identical keys, without another guard on each cache hit.
    #[inline]
    pub(crate) fn for_object(virtual_length: bool) -> PropertyMap {
        let shape = if virtual_length { LENGTH_ROOT.with(Rc::clone) } else { Shape::root() };
        let sid = shape.id;
        PropertyMap { repr: ReprPtr { shaped: ManuallyDrop::new(shape) }, values: Vec::new(), sid, bits: Cell::new(BIT_EXTENSIBLE), htmldda: false, class_tag: 0 }
    }

    /// A map in shape mode with `values` for the keys of `shape`, in order
    /// (objects created with a known layout skip the transitions).
    pub fn with_shape(shape: Rc<Shape>, props: &[Property]) -> PropertyMap {
        debug_assert_eq!(shape.len(), props.len());
        let mut values = fresh_values();
        values.extend_from_slice(props);
        let sid = shape.id;
        PropertyMap { repr: ReprPtr { shaped: ManuallyDrop::new(shape) }, values, sid, bits: Cell::new(BIT_EXTENSIBLE), htmldda: false, class_tag: 0 }
    }

    /// Like [`PropertyMap::with_shape`], with room for exactly `props` and
    /// `spare` more properties instead of the pooled four-slot vector. For
    /// layouts known in advance whose objects are numerous (functions).
    pub fn with_shape_exact(shape: Rc<Shape>, props: &[Property], spare: usize) -> PropertyMap {
        debug_assert_eq!(shape.len(), props.len());
        let cap = props.len() + spare;
        let mut values = if (2..=3).contains(&cap) { EXACT_POOL.with(|p| p.borrow_mut()[cap - 2].pop()) } else { None }.unwrap_or_else(|| Vec::with_capacity(cap));
        values.extend_from_slice(props);
        let sid = shape.id;
        PropertyMap { repr: ReprPtr { shaped: ManuallyDrop::new(shape) }, values, sid, bits: Cell::new(BIT_EXTENSIBLE), htmldda: false, class_tag: 0 }
    }

    /// Make room for `total` properties in one step (when the object is
    /// about to get that many), instead of the doubling growth from four.
    pub fn reserve_total(&mut self, total: usize) {
        let have = self.values.capacity();
        if total > have {
            self.values.reserve_exact(total - self.values.len());
        }
    }

    /// Shape id (shape mode) or key-set id (dictionary mode). Inline caches
    /// rely on it: in dictionary mode the id changes whenever the key set
    /// changes, and entry indices (slots) are stable while it does not.
    #[inline(always)]
    pub fn shape_id(&self) -> u32 {
        self.sid
    }

    /// Take the new shape or dictionary id. A watched map (see
    /// [`PropertyMap::mark_in_chain`]) advances the prototype epoch when its
    /// id changed or when `moved`: the key set changed or the storage may
    /// have been reallocated. The epoch must not depend on the ids differing,
    /// because caches keep raw pointers into the storage.
    #[inline]
    fn resync(&mut self, moved: bool) {
        let sid = match self.repr.get(dict!(self)) {
            Repr::Shaped(shape) => shape.id,
            Repr::Dict(d) => d.id,
        };
        if (moved || sid != self.sid) && self.bits.get() & BIT_IN_CHAIN != 0 {
            bump_proto_epoch();
        }
        self.sid = sid;
    }

    /// Mark the object as part of a cached prototype chain (see
    /// [`proto_epoch`]).
    #[inline]
    pub fn mark_in_chain(&self) {
        self.bits.set(self.bits.get() | BIT_IN_CHAIN);
    }

    #[inline]
    pub fn in_chain(&self) -> bool {
        self.bits.get() & BIT_IN_CHAIN != 0
    }

    #[inline]
    pub fn is_dict(&self) -> bool {
        dict!(self)
    }

    /// A plain function's map whose `prototype` is still pending (see
    /// [`lazy_fn_shape`]).
    #[inline(always)]
    pub fn is_lazy_fn(&self) -> bool {
        self.sid == LAZY_FN_SHAPE_ID
    }

    /// End the pending state: switch to `full` (the lazy shape's keys plus
    /// `prototype`) with `prototype` as the new last value.
    pub fn end_lazy_fn(&mut self, full: Rc<Shape>, prototype: Property) {
        debug_assert!(self.is_lazy_fn() && full.len() == self.values.len() + 1);
        self.set_shaped(full);
        self.values.push(prototype);
        self.resync(true);
    }

    /// Checks (debug builds) that a pending function map is not asked about
    /// `prototype` before it has one.
    #[inline(always)]
    fn check_lazy_key(&self, key: &PropertyKey) {
        debug_assert!(!(self.is_lazy_fn() && is_prototype_key(key)), "`prototype` looked up on a function before it was created");
    }

    pub fn shape(&self) -> Option<&Rc<Shape>> {
        match self.repr.get(dict!(self)) {
            Repr::Shaped(shape) => Some(shape),
            Repr::Dict(_) => None,
        }
    }

    pub fn len(&self) -> usize {
        match self.repr.get(dict!(self)) {
            Repr::Shaped(_) => self.values.len(),
            Repr::Dict(d) => d.index.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Slot of `key`: value index (shape mode) or entry index (dictionary).
    #[inline]
    pub fn find_slot(&self, key: &PropertyKey) -> Option<u32> {
        self.check_lazy_key(key);
        match self.repr.get(dict!(self)) {
            Repr::Shaped(shape) => shape.find(key),
            Repr::Dict(d) => d.index.get(key).map(|&i| i as u32),
        }
    }

    /// The property in `slot` (a slot obtained for the current shape id).
    #[inline(always)]
    pub fn slot(&self, slot: u32) -> Option<&Property> {
        match self.repr.get(dict!(self)) {
            Repr::Shaped(_) => self.values.get(slot as usize),
            Repr::Dict(d) => d.entries.get(slot as usize).and_then(|e| e.as_ref()).map(|(_, p)| p),
        }
    }

    #[inline]
    pub fn slot_mut(&mut self, slot: u32) -> Option<&mut Property> {
        match self.repr.get_mut(dict!(self)) {
            ReprMut::Shaped(_) => self.values.get_mut(slot as usize),
            ReprMut::Dict(d) => d.entries.get_mut(slot as usize).and_then(|e| e.as_mut()).map(|(_, p)| p),
        }
    }

    /// Dictionary mode: the property at entry `slot` if its key is `key`
    /// (entry indices survive unrelated insertions, so this validates a
    /// cached index without hashing).
    #[inline]
    pub fn dict_slot_if(&self, slot: u32, key: &JsStr) -> Option<&Property> {
        match self.repr.get(dict!(self)) {
            Repr::Dict(d) => match d.entries.get(slot as usize) {
                Some(Some((PropertyKey::String(k), p))) if k == key => Some(p),
                _ => None,
            },
            Repr::Shaped(_) => None,
        }
    }

    #[inline]
    pub fn dict_slot_if_mut(&mut self, slot: u32, key: &JsStr) -> Option<&mut Property> {
        match self.repr.get_mut(dict!(self)) {
            ReprMut::Dict(d) => match d.entries.get_mut(slot as usize) {
                Some(Some((PropertyKey::String(k), p))) if k == key => Some(p),
                _ => None,
            },
            ReprMut::Shaped(_) => None,
        }
    }

    #[inline]
    pub fn get(&self, key: &PropertyKey) -> Option<&Property> {
        self.check_lazy_key(key);
        match self.repr.get(dict!(self)) {
            Repr::Shaped(shape) => shape.find(key).map(|i| &self.values[i as usize]),
            Repr::Dict(d) => d.index.get(key).and_then(|&i| d.entries[i].as_ref().map(|(_, p)| p)),
        }
    }

    pub fn get_mut(&mut self, key: &PropertyKey) -> Option<&mut Property> {
        self.check_lazy_key(key);
        match self.repr.get_mut(dict!(self)) {
            ReprMut::Shaped(shape) => match shape.find(key) {
                Some(i) => Some(&mut self.values[i as usize]),
                None => None,
            },
            ReprMut::Dict(d) => match d.index.get(key) {
                Some(&i) => d.entries[i].as_mut().map(|(_, p)| p),
                None => None,
            },
        }
    }

    pub fn contains(&self, key: &PropertyKey) -> bool {
        self.find_slot(key).is_some()
    }

    pub fn insert(&mut self, key: PropertyKey, prop: Property) {
        // Replacing the value of an existing key moves nothing and keeps the
        // caches; a new key (or the switch to a dictionary) does.
        let before = (self.len(), self.is_dict());
        self.insert_inner(key, prop);
        let moved = (self.len(), self.is_dict()) != before;
        self.resync(moved);
    }

    fn insert_inner(&mut self, key: PropertyKey, prop: Property) {
        let values = &mut self.values;
        match self.repr.get_mut(dict!(self)) {
            ReprMut::Shaped(shape) => {
                if let Some(i) = shape.find(&key) {
                    values[i as usize] = prop;
                    return;
                }
                debug_assert!(shape.id != LAZY_FN_SHAPE_ID, "property added to a function before its `prototype`");
                if values.len() < MAX_SHAPED {
                    *shape = shape.add(&key);
                    if values.capacity() == 0 {
                        *values = fresh_values();
                    }
                    values.push(prop);
                    return;
                }
                self.to_dict();
                self.insert_inner(key, prop);
            }
            ReprMut::Dict(d) => {
                if let Some(&i) = d.index.get(&key) {
                    // Same key set: cached entry indices stay valid.
                    d.entries[i] = Some((key, prop));
                } else {
                    d.id = fresh_id();
                    d.index.insert(key.clone(), d.entries.len());
                    d.entries.push(Some((key, prop)));
                }
            }
        }
    }

    /// Append a property known to be absent (inline-cache transition): the
    /// caller has checked that the current shape transitions to `next` by
    /// adding exactly this key.
    #[inline]
    pub fn push_with_shape(&mut self, next: Rc<Shape>, prop: Property) {
        debug_assert!(!self.is_lazy_fn(), "property added to a function before its `prototype`");
        if let ReprMut::Shaped(shape) = self.repr.get_mut(dict!(self)) {
            let values = &mut self.values;
            if self.bits.get() & BIT_IN_CHAIN != 0 {
                bump_proto_epoch();
            }
            self.sid = next.id;
            *shape = next;
            if values.capacity() == 0 {
                *values = fresh_values();
            }
            values.push(prop);
        }
    }

    /// Drop backing keys and values of a dead dictionary together. A
    /// sparse hash index must also be empty before a large table drops.
    #[inline]
    pub(crate) fn release_part(&mut self, count: usize) -> bool {
        let ReprMut::Dict(d) = self.repr.get_mut(dict!(self)) else { return false };
        if d.entries.is_empty() || (d.entries.len() <= count && d.index.capacity() <= count * 2) {
            return false;
        }
        let Dict { entries, index, .. } = &mut **d;
        let keep = entries.len().saturating_sub(count);
        for (key, _) in entries.drain(keep..).flatten() {
            index.remove(&key);
        }
        true
    }

    /// Give the storage of a dead object back for reuse (the map is left
    /// empty).
    pub fn recycle(&mut self) {
        if let ReprMut::Shaped(_) = self.repr.get_mut(dict!(self)) {
            let values = &mut self.values;
            let cap = values.capacity();
            if (2..=3).contains(&cap) {
                let mut v = std::mem::take(values);
                v.clear();
                EXACT_POOL.with(|p| {
                    let mut p = p.borrow_mut();
                    if p[cap - 2].len() < 4096 {
                        p[cap - 2].push(v);
                    }
                });
            } else if (4..=16).contains(&cap) {
                let mut v = std::mem::take(values);
                v.clear();
                VALUE_POOL.with(|p| {
                    let mut p = p.borrow_mut();
                    if p.len() < 4096 {
                        p.push(v);
                    }
                });
            }
        }
    }

    pub fn remove(&mut self, key: &PropertyKey) -> Option<Property> {
        let r = self.remove_inner(key);
        let moved = r.is_some();
        self.resync(moved);
        r
    }

    fn remove_inner(&mut self, key: &PropertyKey) -> Option<Property> {
        debug_assert!(!self.is_lazy_fn(), "property deleted from a function before its `prototype` exists");
        if let ReprMut::Shaped(shape) = self.repr.get_mut(dict!(self)) {
            let values = &mut self.values;
            let i = shape.find(key)? as usize;
            // Deleting the last added property returns to the parent layout.
            if i + 1 == values.len() {
                if let Some(parent) = &shape.parent {
                    let parent = parent.clone();
                    *shape = parent;
                    return values.pop();
                }
            }
            self.to_dict();
        }
        match self.repr.get_mut(dict!(self)) {
            ReprMut::Dict(d) => {
                let i = d.index.remove(key)?;
                d.id = fresh_id();
                let out = d.entries[i].take().map(|(_, p)| p);
                if d.entries.len() > 32 && d.index.len() * 2 < d.entries.len() {
                    let old = std::mem::take(&mut d.entries);
                    d.index.clear();
                    for e in old.into_iter().flatten() {
                        d.index.insert(e.0.clone(), d.entries.len());
                        d.entries.push(Some(e));
                    }
                }
                out
            }
            ReprMut::Shaped(_) => None,
        }
    }

    fn to_dict(&mut self) {
        if let ReprMut::Shaped(shape) = self.repr.get_mut(dict!(self)) {
            let keys = shape.keys();
            let values = std::mem::take(&mut self.values);
            let mut index = HashMap::with_capacity_and_hasher(keys.len(), FxBuild::default());
            let mut entries = Vec::with_capacity(keys.len());
            for (k, p) in keys.into_iter().zip(values) {
                index.insert(k.clone(), entries.len());
                entries.push(Some((k, p)));
            }
            self.set_dict(Box::new(Dict { id: fresh_id(), entries, index }));
        }
    }

    /// Give an exotic object a key-set identity no ordinary shape can share.
    pub(crate) fn use_dictionary_storage(&mut self) {
        self.to_dict();
        self.resync(true);
    }

    /// Keys in spec order: integer indices ascending, then strings in
    /// insertion order, then symbols in insertion order.
    pub fn keys(&self) -> Vec<PropertyKey> {
        debug_assert!(!self.is_lazy_fn(), "keys of a function listed before its `prototype` exists");
        // Usually every key is a plain string name: insertion order is
        // already the answer.
        let plain = |k: &PropertyKey| matches!(k, PropertyKey::String(s) if s.as_array_index().is_none());
        if self.iter().all(|(k, _)| plain(k)) {
            let mut out = Vec::with_capacity(self.len());
            out.extend(self.iter().map(|(k, _)| k.clone()));
            return out;
        }
        let mut ints: Vec<(u32, PropertyKey)> = Vec::new();
        let mut strs = Vec::new();
        let mut syms = Vec::new();
        for (k, _) in self.iter() {
            match k {
                PropertyKey::Symbol(_) => syms.push(k.clone()),
                PropertyKey::String(s) => match s.as_array_index() {
                    Some(i) => ints.push((i, k.clone())),
                    None => strs.push(k.clone()),
                },
            }
        }
        ints.sort_by_key(|(i, _)| *i);
        let mut out: Vec<PropertyKey> = ints.into_iter().map(|(_, k)| k).collect();
        out.extend(strs);
        out.extend(syms);
        out
    }

    pub fn iter(&self) -> PropIter<'_> {
        match self.repr.get(dict!(self)) {
            Repr::Shaped(shape) => {
                let values = &self.values;
                // The shared key storage is append-only: keys[..len] stay valid
                // while this shape (and hence this borrow) is alive.
                let keys = shape.keys.as_ptr();
                // SAFETY: elements below `len` are never moved or dropped
                // while the shape lives; pushes may reallocate the Vec, so
                // collect references through a snapshot of the pointer
                // only for the duration of this borrow of `self` (no shape
                // transition can happen while `self` is borrowed).
                let slice: &[PropertyKey] = unsafe { &(&*keys)[..values.len()] };
                PropIter::Shaped(slice.iter().zip(values.iter()))
            }
            Repr::Dict(d) => PropIter::Dict(d.entries.iter()),
        }
    }

    /// Number of backing slots, including deleted dictionary entries. The
    /// collector budgets these even when they have no value left to visit.
    #[inline]
    pub(crate) fn value_slots(&self) -> usize {
        match self.repr.get(dict!(self)) {
            Repr::Shaped(_) => self.values.len(),
            Repr::Dict(d) => d.entries.len(),
        }
    }

    /// Visit every property value (insertion order).
    #[inline]
    pub fn for_each_value(&self, f: impl FnMut(&Property)) {
        self.visit_values(0..self.value_slots(), f);
    }

    #[inline]
    pub(crate) fn visit_values(&self, range: std::ops::Range<usize>, mut f: impl FnMut(&Property)) {
        match self.repr.get(dict!(self)) {
            Repr::Shaped(_) => self.values[range].iter().for_each(f),
            Repr::Dict(d) => {
                for (_, p) in d.entries[range].iter().flatten() {
                    f(p);
                }
            }
        }
    }

    /// Start loading the property storage (collector look-ahead).
    #[inline(always)]
    pub(crate) fn prefetch(&self) {
        match self.repr.get(dict!(self)) {
            Repr::Shaped(_) => {
                if self.values.capacity() != 0 {
                    crate::alloc::prefetch(self.values.as_ptr());
                }
            }
            Repr::Dict(d) => crate::alloc::prefetch(&**d),
        }
    }

    /// Visit one range of backing slots. Accessor getter and setter
    /// references are objects, so string sharing leaves them alone.
    pub(crate) fn compact_values(&mut self, range: std::ops::Range<usize>, f: &mut dyn FnMut(&mut crate::value::Value)) {
        match self.repr.get_mut(dict!(self)) {
            ReprMut::Shaped(_) => self.values[range].iter_mut().for_each(|p| f(&mut p.value)),
            ReprMut::Dict(d) => {
                for (_, p) in d.entries[range].iter_mut().flatten() {
                    f(&mut p.value);
                }
            }
        }
    }

    /// Idle compaction: give back the unused room of the shape-mode value
    /// vector when it is large enough to matter (two or more spare slots,
    /// or any spare slot in a map of four or more). Functions still waiting
    /// for their `prototype` keep their room. Returns the bytes released.
    /// Nothing relies on the capacity: additions push through `Vec` (the
    /// native fast paths only read the pointer and the length); a watched
    /// map advances the prototype epoch when its buffer shrinks, because
    /// caches keep pointers into it.
    pub(crate) fn trim_values(&mut self) -> usize {
        if dict!(self) || self.is_lazy_fn() {
            return 0;
        }
        let (len, cap) = (self.values.len(), self.values.capacity());
        if cap >= len + 2 || (cap > len && len >= 4) {
            self.values.shrink_to_fit();
            let freed = cap - self.values.capacity();
            if freed > 0 && self.bits.get() & BIT_IN_CHAIN != 0 {
                // The buffer may have moved: native caches hold raw pointers
                // into the values of a watched map (the global object) and
                // validate them only against this epoch.
                bump_proto_epoch();
            }
            return freed * std::mem::size_of::<Property>();
        }
        0
    }

    pub fn values_mut(&mut self) -> Box<dyn Iterator<Item = &mut Property> + '_> {
        match self.repr.get_mut(dict!(self)) {
            ReprMut::Shaped(_) => Box::new(self.values.iter_mut()),
            ReprMut::Dict(d) => Box::new(d.entries.iter_mut().flatten().map(|(_, p)| p)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Value;

    #[test]
    fn mem_realm_shapes_are_small_and_keep_no_spare_transitions() {
        let key = |i: usize| PropertyKey::str(&format!("memRealmChild{i}"));
        let a = Shape::root().add(&PropertyKey::str("memRealmParent"));
        let first = a.add(&key(0));
        assert_eq!(a.transitions.borrow().small.capacity(), 1);
        assert!(std::mem::size_of::<Shape>() <= 160, "{}", std::mem::size_of::<Shape>());
        // Past the small table, every child is still found by key and by id.
        let mut children = vec![first];
        children.extend((1..40).map(|i| a.add(&key(i))));
        for (i, child) in children.iter().enumerate() {
            assert_eq!(a.lookup_transition(&key(i)).map(|s| s.id), Some(child.id));
            assert_eq!(a.transition_to(child.id).map(|s| s.id), Some(child.id));
        }
    }

    /// Whether `f` leaves the epoch alone at least once in many tries. The
    /// epoch is process-wide and other tests of the suite advance it, so a
    /// single comparison could fail for a reason that is not `f`; code that
    /// advanced it on every call would fail all the tries.
    fn epoch_stays(mut f: impl FnMut()) -> bool {
        (0..1000).any(|_| {
            let e = proto_epoch();
            f();
            proto_epoch() == e
        })
    }

    fn key(i: usize) -> PropertyKey {
        PropertyKey::str(&format!("k{i}"))
    }

    #[test]
    fn exact_capacity_maps_hold_no_spare_room() {
        let root = Shape::root();
        let ln = root.add(&key(0)).add(&key(1));
        let m = PropertyMap::with_shape_exact(ln.clone(), &[prop(0), prop(1)], 0);
        match m.census_view() {
            MapView::Shaped { capacity, .. } => assert_eq!(capacity, 2),
            _ => panic!("shape mode expected"),
        }
        let m = PropertyMap::with_shape_exact(ln, &[prop(0), prop(1)], 1);
        match m.census_view() {
            MapView::Shaped { capacity, .. } => assert_eq!(capacity, 3),
            _ => panic!("shape mode expected"),
        }
    }
    #[test]
    fn reserve_total_sizes_the_vector_in_one_step() {
        let mut m = PropertyMap::new();
        m.reserve_total(6);
        match m.census_view() {
            MapView::Shaped { capacity, .. } => assert_eq!(capacity, 6),
            _ => panic!("shape mode expected"),
        }
        m.reserve_total(2);
        match m.census_view() {
            MapView::Shaped { capacity, .. } => assert_eq!(capacity, 6),
            _ => panic!("shape mode expected"),
        }
    }
    fn prop(i: usize) -> Property {
        Property::data(Value::Number(i as f64), 0)
    }

    /// Native caches keep raw pointers into a watched map's values: moving
    /// them (a trim) must advance the epoch those caches check.
    /// Other tests advance the same counter, so this only checks that it moved.
    #[test]
    fn trim_of_a_watched_map_advances_the_epoch() {
        let mut m = PropertyMap::new();
        for i in 0..5 {
            m.insert(key(i), prop(i));
        }
        m.mark_in_chain();
        let e = proto_epoch();
        assert!(m.trim_values() > 0);
        assert_ne!(proto_epoch(), e);
    }

    /// Every transition of the storage union with all flags set: shape
    /// mode, the 128 to 129 switch to a dictionary, clones of both,
    /// replacement of one variant by the other, take/swap/recycle. Meant
    /// to be run under Miri (`cargo +nightly miri test -p rabbithole-js
    /// --lib shape::`); under a plain run it checks the flags.
    #[test]
    fn union_transitions_under_miri() {
        let mut m = PropertyMap::new();
        m.set_extensible(false);
        m.set_indexed(true);
        m.set_htmldda(true);
        m.set_class_tag(u16::MAX);
        m.mark_in_chain();
        for i in 0..=MAX_SHAPED {
            m.insert(key(i), prop(i));
            if i == MAX_SHAPED - 1 {
                // The last shape-mode state, and its clone.
                assert!(!m.is_dict());
                let c = m.clone();
                assert!(!c.is_dict() && c.len() == MAX_SHAPED && c.in_chain());
            }
            if i % 32 == 0 {
                let c = m.clone();
                assert_eq!(c.len(), i + 1);
            }
        }
        // The 129th key switched to a dictionary: flags unchanged.
        assert!(m.is_dict() && m.len() == MAX_SHAPED + 1);
        assert!(!m.extensible() && m.indexed() && m.htmldda() && m.in_chain());
        assert_eq!(m.class_tag(), u16::MAX);
        let mut c = m.clone();
        assert!(c.is_dict() && !c.extensible() && c.indexed() && c.htmldda() && c.in_chain());
        assert_eq!(c.class_tag(), u16::MAX);
        c.remove(&key(3));
        assert!(m.contains(&key(3)) && !c.contains(&key(3)));
        let old = std::mem::take(&mut c);
        drop(old);
        assert!(c.is_empty() && !c.is_dict());
        std::mem::swap(&mut c, &mut m);
        assert!(c.is_dict() && !m.is_dict());
        // A dictionary replaced by a shape (and then by a dictionary again).
        c.set_shaped(Shape::root());
        c.resync(true);
        assert!(!c.is_dict());
        c.set_dict(Box::new(Dict { id: fresh_id(), entries: Vec::new(), index: HashMap::default() }));
        assert!(c.is_dict());
        c.set_shaped(Shape::root());
        m.insert(key(0), prop(0));
        m.remove(&key(0));
        m.recycle();
        // Dictionary switch by request, then a replacement keeps the flags.
        let mut d = PropertyMap::new();
        d.set_extensible(false);
        d.mark_in_chain();
        d.insert(key(1), prop(1));
        d.use_dictionary_storage();
        assert!(d.is_dict() && d.in_chain() && !d.extensible());
        let e = proto_epoch();
        d.replace_keeping_flags(PropertyMap::new());
        assert!(!d.is_dict() && d.in_chain() && !d.extensible());
        assert_ne!(proto_epoch(), e);
    }

    /// The watched bit survives clone, the dictionary switch and a
    /// replacement; an unwatched map stays unwatched.
    #[test]
    fn watched_bit_survives_clone_switch_and_replace() {
        let mut m = PropertyMap::new();
        m.insert(key(0), prop(0));
        assert!(!m.in_chain() && !m.clone().in_chain());
        m.mark_in_chain();
        assert!(m.clone().in_chain());
        m.use_dictionary_storage();
        assert!(m.in_chain() && m.clone().in_chain());
        m.replace_keeping_flags(PropertyMap::with_shape(Shape::root(), &[]));
        assert!(m.in_chain());
        let mut u = PropertyMap::new();
        u.replace_keeping_flags(PropertyMap::new());
        assert!(!u.in_chain());
    }

    /// A watched map advances the epoch whenever its key set or storage
    /// changes, even if the new id happens to equal the old one (the id
    /// counter wrapped to the same value). Replacing the value of an existing
    /// key still does not advance it.
    #[test]
    fn watched_map_advances_the_epoch_when_the_id_repeats() {
        let k = |s: &str| PropertyKey::str(s);
        // Dictionary mode: the next id handed out is the map's own.
        let mut d = PropertyMap::new();
        d.insert(k("rep_d0"), prop(0));
        d.use_dictionary_storage();
        d.mark_in_chain();
        let id = d.shape_id();
        super::NEXT_ID.with(|n| n.set(id));
        let e = proto_epoch();
        d.insert(k("rep_d1"), prop(1));
        assert_eq!(d.shape_id(), id, "the id repeated");
        assert_ne!(proto_epoch(), e, "dictionary: a new key must advance the epoch");
        // Shape mode: a new child shape gets the current shape's id.
        let mut m = PropertyMap::new();
        m.insert(k("rep_s0"), prop(0));
        m.mark_in_chain();
        let id = m.shape_id();
        super::NEXT_ID.with(|n| n.set(id));
        let e = proto_epoch();
        m.insert(k("rep_s1"), prop(1));
        assert_eq!(m.shape_id(), id, "the id repeated");
        assert_ne!(proto_epoch(), e, "shape mode: a new key must advance the epoch");
        // An existing key's value changes without moving anything.
        assert!(
            epoch_stays(|| {
                m.insert(k("rep_s0"), prop(5));
                d.insert(k("rep_d0"), prop(5));
            }),
            "replacing a value must keep the caches"
        );
    }

    /// Replacing a watched map by one with the same shape still advances the
    /// epoch (its values buffer is new); an unwatched map does not.
    #[test]
    fn replacing_a_watched_map_advances_the_epoch_even_with_the_same_shape() {
        let mut w = PropertyMap::new();
        w.mark_in_chain();
        let e = proto_epoch();
        w.replace_keeping_flags(PropertyMap::new());
        assert_ne!(proto_epoch(), e, "watched: the epoch must advance");
        let mut u = PropertyMap::new();
        assert!(epoch_stays(|| u.replace_keeping_flags(PropertyMap::new())), "unwatched: nothing to invalidate");
    }
}
