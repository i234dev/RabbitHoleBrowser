//! Object model and garbage-collected heap.

use crate::bytecode::FunctionCode;
use crate::value::V;
use crate::value::{BigInt, JsStr, ObjectId, SymbolId, Value};
use crate::vm::Frame;
use std::any::Any;
use std::rc::Rc;

pub const WRITABLE: u8 = 1;
pub const ENUMERABLE: u8 = 2;
pub const CONFIGURABLE: u8 = 4;
pub const ACCESSOR: u8 = 8;
pub const ALL: u8 = WRITABLE | ENUMERABLE | CONFIGURABLE;
/// Built-in methods: writable + configurable, not enumerable.
pub const HIDDEN: u8 = WRITABLE | CONFIGURABLE;

/// Getter / setter pair of an accessor property (a decoded view).
#[derive(Clone, Debug)]
pub struct Accessors {
    pub getter: Option<Value>,
    pub setter: Option<Value>,
}

/// No setter in `Property::setter_id`.
const NO_SETTER: u32 = u32::MAX;

/// A property slot: 16 bytes. A data property holds its value in `value`.
/// An accessor property (`ACCESSOR` flag) keeps its getter function in
/// `value` (`Undefined` when absent) and its setter function as an object
/// id in `setter_id` (`NO_SETTER` when absent): getters and setters are
/// always function objects, so no allocation is needed. Code reading
/// `value` must check `ACCESSOR` first.
#[derive(Clone, Debug)]
pub struct Property {
    pub value: Value,
    setter_id: u32,
    pub flags: u8,
}

const _: () = assert!(std::mem::size_of::<Property>() == 16);

/// What a read of an absent property finds (inline caches of misses).
pub(crate) static ABSENT_PROPERTY: Property = Property { value: Value::Undefined, setter_id: NO_SETTER, flags: 0 };

impl Property {
    #[inline]
    pub fn data(value: Value, flags: u8) -> Property {
        Property { value, setter_id: NO_SETTER, flags: flags & !ACCESSOR }
    }
    pub fn accessor(getter: Option<Value>, setter: Option<Value>, flags: u8) -> Property {
        let mut p = Property { value: Value::Undefined, setter_id: NO_SETTER, flags: (flags & !WRITABLE) | ACCESSOR };
        p.set_getter(getter);
        p.set_setter(setter);
        p
    }
    /// The getter function of an accessor property, if any.
    #[inline]
    pub fn getter(&self) -> Option<&Value> {
        if self.flags & ACCESSOR != 0 && !self.value.is_undefined() {
            Some(&self.value)
        } else {
            None
        }
    }
    /// The setter function of an accessor property, if any.
    #[inline]
    pub fn setter(&self) -> Option<Value> {
        if self.flags & ACCESSOR != 0 && self.setter_id != NO_SETTER {
            Some(Value::Object(ObjectId(self.setter_id)))
        } else {
            None
        }
    }
    pub fn getter_cloned(&self) -> Option<Value> {
        self.getter().cloned()
    }
    pub fn setter_cloned(&self) -> Option<Value> {
        self.setter()
    }
    /// Raw setter object id, for the collector (`None` when absent).
    #[inline]
    pub(crate) fn setter_object(&self) -> Option<ObjectId> {
        if self.setter_id != NO_SETTER {
            Some(ObjectId(self.setter_id))
        } else {
            None
        }
    }
    pub fn set_getter(&mut self, g: Option<Value>) {
        self.value = match g {
            Some(v) if v.as_object().is_some() => v,
            _ => Value::Undefined,
        };
    }
    pub fn set_setter(&mut self, s: Option<Value>) {
        self.setter_id = s.and_then(|v| v.as_object()).map_or(NO_SETTER, |o| o.0);
    }
    pub fn is_accessor(&self) -> bool {
        self.flags & ACCESSOR != 0
    }
    pub fn writable(&self) -> bool {
        self.flags & WRITABLE != 0
    }
    pub fn enumerable(&self) -> bool {
        self.flags & ENUMERABLE != 0
    }
    pub fn configurable(&self) -> bool {
        self.flags & CONFIGURABLE != 0
    }
}

pub use crate::shape::PropertyMap;

pub type NativeFn = fn(&mut crate::realm::Realm, Value, &[Value]) -> Result<Value, Value>;

pub struct NativeFunction {
    pub func: NativeFn,
    pub name: JsStr,
    pub data: Option<Rc<dyn Any>>,
    /// Values kept alive for the native (e.g. captured JS callbacks).
    pub captures: Vec<Value>,
    pub is_constructor: bool,
    /// Built-ins the interpreter computes inline on `CallR` when the
    /// arguments are simple (see `vm::INTRINSIC_*`); 0 for the others.
    pub intrinsic: u8,
    /// The garbage collector may run while this native calls back into
    /// JavaScript: it keeps every object it holds across such calls
    /// reachable from its receiver, its arguments (rooted for the duration
    /// of the call) or [`crate::Realm::native_root`] slots. Other natives
    /// hold values the collector cannot see, so collection waits until
    /// they return.
    pub gc_safe: bool,
    /// Index of the realm the function belongs to (its [[Realm]]): calls
    /// run with that realm's intrinsics and global object.
    pub realm: u16,
}

impl std::fmt::Debug for NativeFunction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NativeFunction({})", self.name)
    }
}

/// A function closure: 32 bytes. The rarely used parts live in `extra`.
#[derive(Debug)]
pub struct Closure {
    pub code: Rc<FunctionCode>,
    pub scope: Option<ObjectId>,
    pub home_object: Option<ObjectId>,
    /// Present only when one of its values is not `undefined`.
    pub extra: Option<Box<ClosureExtra>>,
}

const _: () = assert!(std::mem::size_of::<Closure>() == 32);

/// The lexical environment of arrows and the field initializer of class
/// constructors. `Undefined` means absent in every slot.
#[derive(Debug)]
pub struct ClosureExtra {
    /// Lexical `this` for arrows.
    pub this_value: Value,
    /// Lexical `new.target` for arrows.
    pub new_target: Value,
    /// Lexical `arguments` object for arrows (if any).
    pub arguments: Value,
    /// Instance field initializer (class constructors).
    pub fields: Value,
}

impl Closure {
    pub fn new(code: Rc<FunctionCode>, scope: Option<ObjectId>) -> Closure {
        Closure { code, scope, home_object: None, extra: None }
    }
    fn extra_mut(&mut self) -> &mut ClosureExtra {
        self.extra.get_or_insert_with(|| Box::new(ClosureExtra { this_value: Value::Undefined, new_target: Value::Undefined, arguments: Value::Undefined, fields: Value::Undefined }))
    }
    /// Set the lexical environment of an arrow (undefined parts cost nothing).
    pub fn set_lexical(&mut self, this_value: Value, new_target: Value, arguments: Option<Value>) {
        let arguments = arguments.unwrap_or(Value::Undefined);
        if this_value.is_undefined() && new_target.is_undefined() && arguments.is_undefined() {
            return;
        }
        let e = self.extra_mut();
        e.this_value = this_value;
        e.new_target = new_target;
        e.arguments = arguments;
    }
    pub fn set_fields(&mut self, f: Value) {
        self.extra_mut().fields = f;
    }
    /// Lexical `this` of an arrow (`undefined` when none).
    pub fn this_value(&self) -> Value {
        self.extra.as_ref().map_or(Value::Undefined, |e| e.this_value.clone())
    }
    pub fn new_target(&self) -> Value {
        self.extra.as_ref().map_or(Value::Undefined, |e| e.new_target.clone())
    }
    pub fn arguments(&self) -> Option<Value> {
        self.extra.as_ref().map(|e| e.arguments.clone()).filter(|v| !v.is_undefined())
    }
    pub fn has_arguments(&self) -> bool {
        self.extra.as_ref().is_some_and(|e| !e.arguments.is_undefined())
    }
    pub fn fields(&self) -> Option<Value> {
        self.extra.as_ref().map(|e| e.fields.clone()).filter(|v| !v.is_undefined())
    }
}

#[derive(Debug)]
pub struct BoundFunction {
    pub target: ObjectId,
    pub this: Value,
    pub args: Vec<Value>,
}

#[derive(Debug)]
pub struct ScopeData {
    pub slots: ScopeSlots,
    pub parent: Option<ObjectId>,
    /// Slot names (for TDZ error messages); `None` for function scopes,
    /// whose names live on the `FunctionCode`.
    pub names: Option<Rc<Vec<JsStr>>>,
}

/// The fixed-size slot array of a scope, stored right after its
/// [`ScopeData`] in the same allocation (see [`ScopeBox`]). Native code
/// reads `ptr` and `len` (see `jit::layout`).
#[repr(C)]
pub struct ScopeSlots {
    ptr: std::ptr::NonNull<Value>,
    len: usize,
}

impl ScopeSlots {
    /// Word indices of the slots pointer and of the length (`repr(C)`).
    #[cfg(feature = "jit")]
    pub(crate) const WORDS: (usize, usize) = (0, 1);
}

impl std::ops::Deref for ScopeSlots {
    type Target = [Value];
    #[inline(always)]
    fn deref(&self) -> &[Value] {
        // SAFETY: `ptr` points to `len` initialized values owned by the
        // enclosing `ScopeBox` allocation.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl std::ops::DerefMut for ScopeSlots {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [Value] {
        // SAFETY: as in `deref`; `&mut self` gives exclusive access.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl std::fmt::Debug for ScopeSlots {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// An owned [`ScopeData`] and its slots in one allocation (a scope per
/// call is common enough that a box plus a slot vector cost twice).
pub struct ScopeBox(std::ptr::NonNull<ScopeData>);

impl ScopeBox {
    /// Header layout and the offset of the slots after it.
    #[inline(always)]
    fn layout(n: usize) -> (std::alloc::Layout, usize) {
        let (l, off) = std::alloc::Layout::new::<ScopeData>().extend(std::alloc::Layout::array::<Value>(n).expect("scope size")).expect("scope size");
        (l.pad_to_align(), off)
    }

    /// A scope of `n` slots, each `undefined`.
    #[inline]
    pub fn new(n: usize, parent: Option<ObjectId>, names: Option<Rc<Vec<JsStr>>>) -> ScopeBox {
        // SAFETY: every slot is written before the box exists.
        unsafe { Self::build(n, parent, names, |p| for i in 0..n { std::ptr::write(p.add(i), Value::Undefined) }) }
    }

    /// A scope holding `values`.
    pub fn from_values(values: Vec<Value>, parent: Option<ObjectId>, names: Option<Rc<Vec<JsStr>>>) -> ScopeBox {
        let n = values.len();
        // SAFETY: the values are moved into the `n` slots.
        unsafe {
            Self::build(n, parent, names, |p| {
                for (i, v) in values.into_iter().enumerate() {
                    std::ptr::write(p.add(i), v);
                }
            })
        }
    }

    /// A copy of this scope (same parent and names, cloned values).
    pub fn copy(&self) -> ScopeBox {
        let src: &[Value] = &self.slots;
        // SAFETY: each slot is written with a clone of the source slot.
        unsafe {
            Self::build(src.len(), self.parent, self.names.clone(), |p| {
                for (i, v) in src.iter().enumerate() {
                    std::ptr::write(p.add(i), v.clone());
                }
            })
        }
    }

    /// SAFETY: `init` must initialize all `n` slots.
    #[inline(always)]
    unsafe fn build(n: usize, parent: Option<ObjectId>, names: Option<Rc<Vec<JsStr>>>, init: impl FnOnce(*mut Value)) -> ScopeBox {
        let (layout, off) = Self::layout(n);
        let base = std::alloc::alloc(layout);
        if base.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        let slots = base.add(off) as *mut Value;
        init(slots);
        let head = base as *mut ScopeData;
        std::ptr::write(head, ScopeData { slots: ScopeSlots { ptr: std::ptr::NonNull::new_unchecked(slots), len: n }, parent, names });
        ScopeBox(std::ptr::NonNull::new_unchecked(head))
    }
}

impl std::ops::Deref for ScopeBox {
    type Target = ScopeData;
    #[inline(always)]
    fn deref(&self) -> &ScopeData {
        // SAFETY: the box owns a live `ScopeData`.
        unsafe { self.0.as_ref() }
    }
}

impl std::ops::DerefMut for ScopeBox {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut ScopeData {
        // SAFETY: the box owns a live `ScopeData`; `&mut self` is exclusive.
        unsafe { self.0.as_mut() }
    }
}

impl Drop for ScopeBox {
    fn drop(&mut self) {
        // SAFETY: the allocation was made by `build` with the layout for
        // `len` slots; values and header are dropped once, then freed.
        unsafe {
            let head = self.0.as_ptr();
            let n = (*head).slots.len;
            std::ptr::drop_in_place(std::ptr::slice_from_raw_parts_mut((*head).slots.ptr.as_ptr(), n));
            std::ptr::drop_in_place(&mut (*head).names);
            std::alloc::dealloc(head as *mut u8, Self::layout(n).0);
        }
    }
}

impl std::fmt::Debug for ScopeBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratorState {
    SuspendedStart,
    SuspendedYield,
    Executing,
    Completed,
}

#[derive(Debug)]
pub struct GeneratorData {
    pub state: GeneratorState,
    pub frame: Option<Box<Frame>>,
    pub is_async: bool,
    /// For async functions: the promise resolved on completion.
    pub promise: Option<ObjectId>,
    /// Async generator request queue: (kind, value, promise capability)
    pub queue: std::collections::VecDeque<(GenRequestKind, Value, ObjectId)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenRequestKind {
    Next,
    Return,
    Throw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromiseState {
    Pending,
    Fulfilled,
    Rejected,
}

#[derive(Debug, Clone)]
pub struct PromiseReaction {
    /// Called with the settled value; `None` means pass-through.
    pub handler: Option<Value>,
    /// Derived promise capability (promise, resolve, reject).
    pub capability: Option<(Value, Value, Value)>,
    /// Native continuation (used by await / host): receives the value.
    pub native: Option<(crate::heap::NativeFn, Value)>,
    /// The native continuation lets the collector run while it calls into script (see `NativeFunction::gc_safe`).
    pub native_gc_safe: bool,
    /// True for reject reactions (pass-through rethrows).
    pub is_reject: bool,
    /// The realm's host-defined async context when the reaction was created
    /// (see `Realm::async_ctx`); it is current while the reaction runs.
    pub ctx: Value,
}

#[derive(Debug)]
pub struct PromiseData {
    pub state: PromiseState,
    pub value: Value,
    pub fulfill_reactions: Vec<PromiseReaction>,
    pub reject_reactions: Vec<PromiseReaction>,
    pub handled: bool,
    /// Already announced to the host as an unhandled rejection (so a later
    /// handler must be announced as `rejectionhandled`).
    pub reported: bool,
    /// Once rejected: the reason is a muted script's (see [`crate::muted`]).
    /// Until then: a muted script made the promise.
    pub muted: bool,
    /// Identity of the realm that registered an unhandled rejection.
    /// The host checkpoint may run later with a different document active.
    pub rejection_realm: u32,
}

/// The key a Map/Set stores for `k`: -0 becomes +0 (SameValueZero keys).
#[inline]
pub fn normalize_key(k: Value) -> Value {
    match k.v() {
        V::Number(n) if n == 0.0 => Value::Number(0.0),
        V::Empty => Value::Undefined,
        _ => k,
    }
}

#[inline(always)]
fn mix64(x: u64) -> u32 {
    let x = (x ^ (x >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    ((x >> 32) ^ x) as u32
}

/// Hash of a (normalized) key, consistent with [`key_eq`]: numbers by
/// value (all NaNs alike), strings by contents (cached per string),
/// objects / symbols / other primitives by identity.
#[inline]
pub fn hash_key(k: &Value) -> u32 {
    match k.v() {
        V::Number(n) => mix64(if n.is_nan() { f64::NAN.to_bits() } else { n.to_bits() }),
        V::String(s) => s.hash32(),
        V::BigInt(b) => {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            b.hash(&mut h);
            mix64(h.finish())
        }
        _ => mix64(k.bits()),
    }
}

/// SameValueZero on normalized keys.
#[inline]
pub fn key_eq(a: &Value, b: &Value) -> bool {
    if a.bits() == b.bits() {
        return true;
    }
    match (a.v(), b.v()) {
        (V::Number(x), V::Number(y)) => x == y || (x.is_nan() && y.is_nan()),
        (V::String(x), V::String(y)) => x == y,
        (V::BigInt(x), V::BigInt(y)) => x == y,
        _ => false,
    }
}

/// `index` of a finished `MapIterator` (it stays done).
pub const MAP_ITER_DONE: usize = usize::MAX;

const SLOT_EMPTY: u32 = u32::MAX;
const SLOT_DELETED: u32 = u32::MAX - 1;

/// Map / Set storage: entries in insertion order (`None` for deleted
/// ones, so iterators keep their positions) indexed by an open-addressing
/// hash table of entry numbers. Lookups allocate nothing. Deleted entries
/// are compacted away once they are the majority and no iteration is in
/// progress (see `iterators`).
#[derive(Debug, Default, Clone)]
pub struct MapData {
    pub entries: Vec<Option<(Value, Value)>>,
    hashes: Vec<u32>,
    table: Vec<u32>,
    live: usize,
    table_deleted: usize,
    /// Unfinished iterators and running `forEach` loops over this
    /// collection: entry positions must stay put while there are any.
    pub iterators: u32,
}

impl MapData {
    /// Entry number and table slot of `k` (normalized), if present.
    #[inline]
    fn find(&self, k: &Value, h: u32) -> Option<(usize, usize)> {
        if self.table.is_empty() {
            return None;
        }
        let mask = self.table.len() - 1;
        let mut i = h as usize & mask;
        loop {
            let e = self.table[i];
            if e == SLOT_EMPTY {
                return None;
            }
            if e != SLOT_DELETED && self.hashes[e as usize] == h {
                if let Some((key, _)) = &self.entries[e as usize] {
                    if key_eq(key, k) {
                        return Some((e as usize, i));
                    }
                }
            }
            i = (i + 1) & mask;
        }
    }

    fn lookup(&self, k: &Value) -> Option<(usize, usize)> {
        let k = match k.v() {
            V::Number(n) if n == 0.0 => Value::Number(0.0),
            V::Empty => Value::Undefined,
            _ => k.clone(),
        };
        let h = hash_key(&k);
        self.find(&k, h)
    }

    fn rebuild(&mut self, cap: usize) {
        self.table.clear();
        self.table.resize(cap, SLOT_EMPTY);
        self.table_deleted = 0;
        let mask = cap - 1;
        for (e, entry) in self.entries.iter().enumerate() {
            if entry.is_some() {
                let mut i = self.hashes[e] as usize & mask;
                while self.table[i] != SLOT_EMPTY {
                    i = (i + 1) & mask;
                }
                self.table[i] = e as u32;
            }
        }
    }

    pub fn get(&self, k: &Value) -> Option<&Value> {
        let (e, _) = self.lookup(k)?;
        self.entries[e].as_ref().map(|(_, v)| v)
    }
    pub fn has(&self, k: &Value) -> bool {
        self.lookup(k).is_some()
    }
    /// Add or update; an existing entry keeps its key and position.
    pub fn set(&mut self, k: Value, v: Value) {
        let k = normalize_key(k);
        let h = hash_key(&k);
        if let Some((e, _)) = self.find(&k, h) {
            if let Some(entry) = &mut self.entries[e] {
                entry.1 = v;
            }
            return;
        }
        if (self.live + self.table_deleted + 1) * 2 > self.table.len() {
            self.compact_if_sparse();
            let want = ((self.live + 1) * 2).next_power_of_two().max(8);
            let cap = if want > self.table.len() { want } else { self.table.len() };
            self.rebuild(cap);
        }
        let e = self.entries.len() as u32;
        if e >= SLOT_DELETED {
            return;
        }
        self.entries.push(Some((k, v)));
        self.hashes.push(h);
        let mask = self.table.len() - 1;
        let mut i = h as usize & mask;
        while self.table[i] != SLOT_EMPTY && self.table[i] != SLOT_DELETED {
            i = (i + 1) & mask;
        }
        if self.table[i] == SLOT_DELETED {
            self.table_deleted -= 1;
        }
        self.table[i] = e;
        self.live += 1;
    }
    pub fn delete(&mut self, k: &Value) -> bool {
        match self.lookup(k) {
            Some((e, slot)) => {
                self.entries[e] = None;
                self.table[slot] = SLOT_DELETED;
                self.table_deleted += 1;
                self.live -= 1;
                self.compact_if_sparse();
                true
            }
            None => false,
        }
    }
    /// Remove every entry. With iterations in progress the positions stay
    /// (as deleted entries), so iterators see entries added afterwards.
    pub fn clear(&mut self) {
        if self.iterators == 0 {
            self.entries.clear();
            self.hashes.clear();
            self.table.clear();
        } else {
            for e in self.entries.iter_mut() {
                *e = None;
            }
            let cap = self.table.len();
            self.table.clear();
            self.table.resize(cap, SLOT_EMPTY);
        }
        self.live = 0;
        self.table_deleted = 0;
    }
    pub fn size(&self) -> usize {
        self.live
    }
    /// Drop deleted entries when they are the majority and nothing
    /// iterates (positions change).
    pub fn compact_if_sparse(&mut self) {
        let dead = self.entries.len() - self.live;
        if self.iterators != 0 || dead < 16 || dead * 2 < self.entries.len() {
            return;
        }
        let mut w = 0;
        for r in 0..self.entries.len() {
            if self.entries[r].is_some() {
                self.entries.swap(w, r);
                self.hashes[w] = self.hashes[r];
                w += 1;
            }
        }
        self.entries.truncate(w);
        self.hashes.truncate(w);
        self.entries.shrink_to(w * 2);
        self.hashes.shrink_to(w * 2);
        let cap = (w * 2).next_power_of_two().max(8);
        self.rebuild(cap);
    }
    /// Unpin a collector cursor without running a full table rebuild in
    /// the last slice. A later insertion or deletion may compact a sparse
    /// ordered Map as usual.
    fn end_gc_iteration(&mut self) {
        self.iterators = self.iterators.saturating_sub(1);
    }

    /// Weak collections have no observable insertion order. Walking
    /// backwards lets us fill a hole from the already inspected tail,
    /// updating the hash index before the program runs again. Entries
    /// appended between slices are live for this cycle.
    fn sweep_weak(&mut self, range: std::ops::Range<usize>, marks: &[u8]) {
        for i in range.rev() {
            if let Some((key, _)) = &self.entries[i] {
                if !key.as_object().is_some_and(|id| marks.get(id.0 as usize) == Some(&WHITE)) {
                    continue;
                }
                let (_, slot) = self.find(key, self.hashes[i]).expect("indexed weak key");
                self.table[slot] = SLOT_DELETED;
                self.table_deleted += 1;
                self.entries[i] = None;
                self.live -= 1;
            }
            if self.iterators != 1 {
                continue;
            }
            let last = self.entries.len() - 1;
            if let Some((key, _)) = &self.entries[last] {
                let (_, slot) = self.find(key, self.hashes[last]).expect("indexed weak tail");
                self.table[slot] = i as u32;
            }
            self.entries.swap_remove(i);
            self.hashes.swap_remove(i);
        }
    }

    fn trim_weak(&mut self) {
        let n = self.entries.len();
        if self.iterators != 0 || self.entries.capacity() <= n * 2 + 16 {
            return;
        }
        self.entries.shrink_to(n * 2);
        self.hashes.shrink_to(n * 2);
        // Rebuild here only if the entire remainder fits in one part.
        if n <= WEAK_PART {
            self.table = Vec::new();
            self.rebuild((n * 2).next_power_of_two().max(8));
        }
    }

    /// A copy without deleted entries or iteration state.
    pub fn snapshot(&self) -> MapData {
        let mut d = MapData::default();
        for (k, v) in self.entries.iter().flatten() {
            d.set(k.clone(), v.clone());
        }
        d
    }
    /// An iteration over the entries starts / ends (see `iterators`).
    pub fn iteration_started(&mut self) {
        self.iterators += 1;
    }
    pub fn iteration_ended(&mut self) {
        self.iterators = self.iterators.saturating_sub(1);
        self.compact_if_sparse();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedArrayKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
    Float16,
}

impl TypedArrayKind {
    pub fn element_size(&self) -> usize {
        match self {
            TypedArrayKind::Int8 | TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped => 1,
            TypedArrayKind::Int16 | TypedArrayKind::Uint16 | TypedArrayKind::Float16 => 2,
            TypedArrayKind::Int32 | TypedArrayKind::Uint32 | TypedArrayKind::Float32 => 4,
            _ => 8,
        }
    }
    /// BigInt64Array / BigUint64Array (content type BigInt).
    #[inline]
    pub fn is_bigint(&self) -> bool {
        matches!(self, TypedArrayKind::BigInt64 | TypedArrayKind::BigUint64)
    }
    pub fn name(&self) -> &'static str {
        match self {
            TypedArrayKind::Int8 => "Int8Array",
            TypedArrayKind::Uint8 => "Uint8Array",
            TypedArrayKind::Uint8Clamped => "Uint8ClampedArray",
            TypedArrayKind::Int16 => "Int16Array",
            TypedArrayKind::Uint16 => "Uint16Array",
            TypedArrayKind::Int32 => "Int32Array",
            TypedArrayKind::Uint32 => "Uint32Array",
            TypedArrayKind::Float32 => "Float32Array",
            TypedArrayKind::Float64 => "Float64Array",
            TypedArrayKind::BigInt64 => "BigInt64Array",
            TypedArrayKind::BigUint64 => "BigUint64Array",
            TypedArrayKind::Float16 => "Float16Array",
        }
    }
}

/// A typed array or DataView: a window on an `ArrayBuffer` object.
#[derive(Debug, Clone, Copy)]
pub struct TypedArrayData {
    /// Element type (`Uint8` for a DataView).
    pub kind: TypedArrayKind,
    pub buffer: ObjectId,
    pub byte_offset: usize,
    /// Element count (byte count for a DataView); `None` for a view that
    /// tracks the length of a resizable buffer.
    pub fixed_length: Option<usize>,
}

impl TypedArrayData {
    /// Current length in elements for a buffer of `buf_len` bytes; `None`
    /// when the view is out of bounds (IsTypedArrayOutOfBounds /
    /// IsViewOutOfBounds). A detached buffer has `buf_len` 0.
    #[inline]
    pub fn length_in(&self, buf_len: usize) -> Option<usize> {
        let es = self.kind.element_size();
        match self.fixed_length {
            Some(n) => {
                if self.byte_offset + n * es <= buf_len {
                    Some(n)
                } else {
                    None
                }
            }
            None => {
                if self.byte_offset <= buf_len {
                    Some((buf_len - self.byte_offset) / es)
                } else {
                    None
                }
            }
        }
    }
}

/// The storage of an `ArrayBuffer` / `SharedArrayBuffer` object.
#[derive(Debug)]
pub struct ArrayBufferData {
    /// The bytes; hosts (WebAssembly memories) may share the `Rc`. For a
    /// `SharedArrayBuffer` this vector aliases [`ArrayBufferData::block`]
    /// and never frees it (see the `Drop` impl).
    pub bytes: Rc<std::cell::RefCell<Vec<u8>>>,
    /// `Some(max)` for a resizable (growable, when shared) buffer.
    pub max_byte_length: Option<usize>,
    pub shared: bool,
    pub detached: bool,
    pub immutable: bool,
    /// Memory of a `SharedArrayBuffer`, shared with other agents (threads).
    pub block: Option<std::sync::Arc<SharedBlock>>,
}

impl ArrayBufferData {
    pub fn new(bytes: Vec<u8>) -> Box<ArrayBufferData> {
        Self::from_rc(Rc::new(std::cell::RefCell::new(bytes)))
    }
    pub fn from_rc(bytes: Rc<std::cell::RefCell<Vec<u8>>>) -> Box<ArrayBufferData> {
        Box::new(ArrayBufferData { bytes, max_byte_length: None, shared: false, detached: false, immutable: false, block: None })
    }
    /// A `SharedArrayBuffer` over `block` (growable when `max` is set).
    pub fn shared(block: std::sync::Arc<SharedBlock>, max: Option<usize>) -> Box<ArrayBufferData> {
        // SAFETY: the vector aliases the block's allocation (capacity =
        // the block's capacity, length = its current length, initialised:
        // the block is zeroed); it is never grown past that capacity and
        // never deallocated (ArrayBufferData::drop forgets it).
        let v = unsafe { Vec::from_raw_parts(block.as_ptr(), block.len(), block.capacity()) };
        let mut d = Self::new(v);
        d.shared = true;
        d.max_byte_length = max;
        d.block = Some(block);
        d
    }
    /// Bring the local view of a shared buffer's length up to date with
    /// growth by other agents.
    #[inline]
    pub fn sync_shared_len(&self) {
        if let Some(block) = &self.block {
            let n = block.len();
            if let Ok(mut b) = self.bytes.try_borrow_mut() {
                if b.len() < n {
                    // SAFETY: n <= capacity, and bytes up to n are zeroed or written.
                    unsafe { b.set_len(n) };
                }
            }
        }
    }
}

impl Drop for ArrayBufferData {
    fn drop(&mut self) {
        if self.block.is_none() {
            return;
        }
        // The vector does not own the shared allocation: forget it. If the
        // cell is somehow borrowed, keep the whole Rc alive instead (leak,
        // never free memory another agent uses).
        match self.bytes.try_borrow_mut() {
            Ok(mut b) => std::mem::forget(std::mem::take(&mut *b)),
            Err(_) => std::mem::forget(self.bytes.clone()),
        }
    }
}

/// The memory of a `SharedArrayBuffer`: one zeroed allocation of the
/// buffer's maximum size, shared by every agent holding the buffer. Its
/// current length only grows.
pub struct SharedBlock {
    ptr: std::ptr::NonNull<u8>,
    cap: usize,
    len: std::sync::atomic::AtomicUsize,
}

// SAFETY: the block is plain memory; concurrent access goes through
// atomic operations (Atomics) or racy byte copies, as in any engine.
unsafe impl Send for SharedBlock {}
unsafe impl Sync for SharedBlock {}

impl std::fmt::Debug for SharedBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SharedBlock({} of {})", self.len(), self.cap)
    }
}

impl SharedBlock {
    /// A zeroed block of `len` bytes that can grow to `cap`; None when the
    /// memory is not available.
    pub fn new(len: usize, cap: usize) -> Option<std::sync::Arc<SharedBlock>> {
        let cap = cap.max(len);
        let ptr = if cap == 0 {
            std::ptr::NonNull::dangling()
        } else {
            // 16-byte aligned so every element is aligned for atomics.
            let layout = std::alloc::Layout::from_size_align(cap, 16).ok()?;
            // SAFETY: non-zero size.
            std::ptr::NonNull::new(unsafe { std::alloc::alloc_zeroed(layout) })?
        };
        Some(std::sync::Arc::new(SharedBlock { ptr, cap, len: std::sync::atomic::AtomicUsize::new(len) }))
    }
    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }
    pub fn len(&self) -> usize {
        self.len.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn capacity(&self) -> usize {
        self.cap
    }
    /// Grow to `new_len` (never shrinks). Err(current) when `new_len` is
    /// smaller than the current length; false-y on exceeding capacity.
    pub fn grow_to(&self, new_len: usize) -> Result<(), usize> {
        use std::sync::atomic::Ordering;
        let mut cur = self.len.load(Ordering::SeqCst);
        loop {
            if new_len < cur || new_len > self.cap {
                return Err(cur);
            }
            match self.len.compare_exchange(cur, new_len, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Ok(()),
                Err(c) => cur = c,
            }
        }
    }
}

impl Drop for SharedBlock {
    fn drop(&mut self) {
        if self.cap > 0 {
            // SAFETY: allocated in `new` with this layout.
            unsafe { std::alloc::dealloc(self.ptr.as_ptr(), std::alloc::Layout::from_size_align(self.cap, 16).unwrap()) };
        }
    }
}

/// The parameter map of a mapped arguments object: index `i` reads and
/// writes slot `slots[i]` of the function scope `scope` while mapped
/// ([`ArgMap::UNMAPPED`] once deleted, redefined as an accessor or made
/// non-writable).
#[derive(Debug)]
pub struct ArgMap {
    pub scope: ObjectId,
    pub slots: Vec<u32>,
}

impl ArgMap {
    pub const UNMAPPED: u32 = u32::MAX;
}

#[derive(Debug)]
pub struct RegExpData {
    /// Compiled program, shared by every RegExp with the same source and
    /// flags (see `builtins::regexp::compiled`).
    pub regex: Rc<crate::regex::Regex>,
    /// `source` (EscapeRegExpPattern of the original source).
    pub source: JsStr,
    pub flags: JsStr,
    /// [[OriginalSource]].
    pub original_source: JsStr,
    /// [[LegacyFeaturesEnabled]] (Annex B `compile`): created by %RegExp% itself.
    pub legacy: bool,
    /// [[Realm]]: the realm whose %RegExp% created it.
    pub realm: u16,
}

/// The internal shape of an object.
pub enum ObjectKind {
    Ordinary,
    /// Dense elements (`Value::Empty` = hole). `length` may exceed
    /// `elements.len()` for sparse arrays whose extra indices live in the
    /// property map.
    Array { elements: Vec<Value>, length: u32 },
    Function(Box<Closure>),
    Native(Box<NativeFunction>),
    Bound(Box<BoundFunction>),
    Scope(ScopeBox),
    Error,
    Arguments,
    /// A sloppy function's arguments object whose index properties alias
    /// the parameters (see `Realm::create_arguments_object`).
    MappedArguments(Box<ArgMap>),
    Boolean(bool),
    Number(f64),
    String(JsStr),
    Symbol(SymbolId),
    BigInt(Rc<BigInt>),
    Date(f64),
    RegExp(Box<RegExpData>),
    Map(Box<MapData>),
    Set(Box<MapData>),
    WeakMap(Box<MapData>),
    WeakSet(Box<MapData>),
    Generator(Box<GeneratorData>),
    Promise(Box<PromiseData>),
    ArrayBuffer(Box<ArrayBufferData>),
    TypedArray(Box<TypedArrayData>),
    DataView(Box<TypedArrayData>),
    Proxy { target: ObjectId, handler: ObjectId, revoked: bool },
    /// Iterator over array/string/map/set/arguments
    ArrayIterator { target: Value, index: u32, kind: u8 },
    MapIterator { target: ObjectId, index: usize, kind: u8 },
    StringIterator { string: JsStr, index: usize },
    RegExpStringIterator { regexp: ObjectId, string: JsStr, global: bool, unicode: bool, done: bool },
    /// For-in key enumeration state
    /// `shape`: the receiver's shape id when the keys were collected by the
    /// fast path (while it is unchanged no key can have been deleted); 0
    /// means every key is re-checked with `[[HasProperty]]`.
    ForInIterator(Box<ForInState>),
    /// Host-defined (DOM nodes etc.)
    Host(Box<dyn Any>),
    /// Reference to a module's top-level binding (an import resolved at
    /// link time). Never exposed to scripts: it lives in import slots and
    /// in namespace getters, and is dereferenced on every read so imports
    /// are live bindings.
    ModuleBinding { scope: ObjectId, slot: u32, name: JsStr },
    /// A module namespace object: its exports are stored as accessors
    /// over the live bindings but behave as writable, non-configurable
    /// data properties (see `Realm::namespace_get_own`).
    /// The deferred namespace also carries the module to evaluate on access.
    ModuleNamespace(Option<crate::modules::ModuleId>),
    /// Internal slots of natively implemented built-ins (iterator helpers,
    /// disposable stacks, ...); `SlotData::tag` says which.
    Slots(Box<SlotData>),
}

/// Generic internal-slot storage: `values` are fixed per-tag slots, `list`
/// a variable-length list; both are traced by the GC.
#[derive(Default)]
pub struct SlotData {
    pub tag: u8,
    pub kind: u8,
    pub state: u8,
    pub num: [f64; 2],
    pub values: Vec<Value>,
    pub list: Vec<Value>,
}

impl std::fmt::Debug for ObjectKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl ObjectKind {
    #[inline]
    pub(crate) fn has_virtual_length(&self) -> bool {
        matches!(self, Self::Array { .. } | Self::String(_))
    }

    pub fn name(&self) -> &'static str {
        match self {
            ObjectKind::Ordinary => "Object",
            ObjectKind::Array { .. } => "Array",
            ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::Bound(_) => "Function",
            ObjectKind::Scope(_) => "Scope",
            ObjectKind::Error => "Error",
            ObjectKind::Arguments | ObjectKind::MappedArguments(_) => "Arguments",
            ObjectKind::Boolean(_) => "Boolean",
            ObjectKind::Number(_) => "Number",
            ObjectKind::String(_) => "String",
            ObjectKind::Symbol(_) => "Symbol",
            ObjectKind::BigInt(_) => "BigInt",
            ObjectKind::Date(_) => "Date",
            ObjectKind::RegExp(_) => "RegExp",
            ObjectKind::Map(_) => "Map",
            ObjectKind::Set(_) => "Set",
            ObjectKind::WeakMap(_) => "WeakMap",
            ObjectKind::WeakSet(_) => "WeakSet",
            ObjectKind::Generator(_) => "Generator",
            ObjectKind::Promise(_) => "Promise",
            ObjectKind::ArrayBuffer(_) => "ArrayBuffer",
            ObjectKind::TypedArray(_) => "TypedArray",
            ObjectKind::DataView(_) => "DataView",
            ObjectKind::Proxy { .. } => "Proxy",
            ObjectKind::ArrayIterator { .. } => "Array Iterator",
            ObjectKind::MapIterator { .. } => "Map Iterator",
            ObjectKind::StringIterator { .. } => "String Iterator",
            ObjectKind::RegExpStringIterator { .. } => "RegExp String Iterator",
            ObjectKind::ForInIterator(_) => "ForIn Iterator",
            ObjectKind::Host(_) => "Object",
            ObjectKind::ModuleBinding { .. } => "ModuleBinding",
            ObjectKind::ModuleNamespace(_) => "Module",
            ObjectKind::Slots(_) => "Object",
        }
    }
    pub fn is_callable(&self) -> bool {
        matches!(self, ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::Bound(_))
    }
}

/// An object table entry's payload. The flags every object has
/// (`extensible`, `class_tag`, `htmldda`, `indexed`) live in the padding of
/// [`PropertyMap`], reached through the accessors below, so the object is
/// 80 bytes (see the `object_size` test).
pub struct Object {
    pub proto: Option<ObjectId>,
    pub props: PropertyMap,
    pub kind: ObjectKind,
}

/// Indexed property getter for host objects (WebIDL legacy platform
/// objects with an indexed getter and no indexed setter, e.g.
/// `DOMTokenList`), installed once by the embedder. For a `Host` object
/// whose `indexed` flag is set, array-index keys are answered by `get`
/// at every access (live), as read-only, enumerable, configurable own
/// properties that cannot be defined, written or deleted; `len` bounds
/// them for key enumeration. Every other key, and every other object,
/// takes the ordinary paths.
#[derive(Clone, Copy)]
pub struct IndexedHostHook {
    pub get: fn(&dyn Any, u32) -> Option<Value>,
    pub len: fn(&dyn Any) -> u32,
}

static INDEXED_HOST_HOOK: std::sync::OnceLock<IndexedHostHook> = std::sync::OnceLock::new();

/// Install the indexed host hook (the first call wins).
pub fn set_indexed_host_hook(hook: IndexedHostHook) {
    let _ = INDEXED_HOST_HOOK.set(hook);
}

impl Object {
    /// Item `i` of an indexed host object (None: no such own property).
    #[cold]
    pub fn indexed_item(&self, i: u32) -> Option<Value> {
        match (&self.kind, INDEXED_HOST_HOOK.get()) {
            (ObjectKind::Host(d), Some(h)) if self.indexed() => (h.get)(&**d, i),
            _ => None,
        }
    }
    /// Number of indexed properties of an indexed host object.
    #[cold]
    pub fn indexed_len(&self) -> u32 {
        match (&self.kind, INDEXED_HOST_HOOK.get()) {
            (ObjectKind::Host(d), Some(h)) if self.indexed() => (h.len)(&**d),
            _ => 0,
        }
    }
}

impl Object {
    /// Start loading the separately allocated parts the collector will
    /// read (sweep look-ahead): the property storage and the boxed kind.
    #[inline(always)]
    fn prefetch_parts(&self) {
        use crate::alloc::prefetch;
        self.props.prefetch();
        match &self.kind {
            ObjectKind::Array { elements, .. } if elements.capacity() != 0 => prefetch(elements.as_ptr()),
            ObjectKind::Function(c) => prefetch(&**c),
            ObjectKind::Scope(s) => prefetch(&**s),
            ObjectKind::Native(n) => prefetch(&**n),
            ObjectKind::Bound(b) => prefetch(&**b),
            ObjectKind::Promise(p) => prefetch(&**p),
            ObjectKind::Generator(g) => prefetch(&**g),
            ObjectKind::Map(m) | ObjectKind::Set(m) => prefetch(&**m),
            ObjectKind::ForInIterator(f) => prefetch(&**f),
            ObjectKind::Slots(d) => prefetch(&**d),
            _ => {}
        }
    }

    /// Second step of [`Object::prefetch_parts`]: what the boxed kind
    /// points to (read once the box itself is loaded).
    #[inline(always)]
    fn prefetch_inner_parts(&self) {
        use crate::alloc::prefetch;
        match &self.kind {
            ObjectKind::Scope(s) if s.slots.len() > 3 => prefetch(s.slots.as_ptr().wrapping_add(4)),
            ObjectKind::Function(c) => prefetch(std::rc::Rc::as_ptr(&c.code)),
            _ => {}
        }
    }

    /// [[Extensible]].
    #[inline(always)]
    pub fn extensible(&self) -> bool {
        self.props.extensible()
    }
    #[inline]
    pub fn set_extensible(&mut self, on: bool) {
        self.props.set_extensible(on);
    }
    /// [[IsHTMLDDA]] (`document.all`): falsy, `typeof` "undefined", loosely
    /// equal to null and undefined (see [`crate::Realm::make_htmldda`]).
    #[inline(always)]
    pub fn htmldda(&self) -> bool {
        self.props.htmldda()
    }
    #[inline]
    pub fn set_htmldda(&mut self, on: bool) {
        self.props.set_htmldda(on);
    }
    /// A host object that supports indexed properties (see
    /// [`IndexedHostHook`]); only consulted for array-index keys.
    #[inline(always)]
    pub fn indexed(&self) -> bool {
        self.props.indexed()
    }
    #[inline]
    pub fn set_indexed(&mut self, on: bool) {
        self.props.set_indexed(on);
    }
    #[inline]
    pub fn new(proto: Option<ObjectId>, kind: ObjectKind) -> Object {
        Object { proto, props: PropertyMap::for_object(kind.has_virtual_length()), kind }
    }
    /// `Object.prototype.toString` tag override for host objects.
    pub fn class_name(&self) -> Option<&'static str> {
        class_name_of(self.props.class_tag())
    }
    pub fn set_class_name(&mut self, name: &str) {
        self.props.set_class_tag(intern_class_name(name));
    }
    /// Change the prototype (`[[SetPrototypeOf]]` without checks); keeps
    /// prototype-chain inline caches honest.
    #[inline]
    pub fn set_proto(&mut self, proto: Option<ObjectId>) {
        if self.props.in_chain() && self.proto != proto {
            crate::shape::bump_proto_epoch();
        }
        self.proto = proto;
    }
    pub fn is_callable(&self) -> bool {
        match &self.kind {
            ObjectKind::Proxy { target: _, .. } => true, // refined by Realm::is_callable
            k => k.is_callable(),
        }
    }
    pub fn is_array(&self) -> bool {
        matches!(self.kind, ObjectKind::Array { .. })
    }
    pub fn array_elements(&self) -> Option<&Vec<Value>> {
        match &self.kind {
            ObjectKind::Array { elements, .. } => Some(elements),
            _ => None,
        }
    }
}

rabbithole_tls::thread_local! {
    /// Debug aid (RH_DEBUG_GC): what each freed slot held.
    static FREED_INFO: std::cell::RefCell<std::collections::HashMap<u32, String>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Interned host class names (few dozen; shared by all threads).
static CLASS_NAMES: std::sync::RwLock<Vec<&'static str>> = std::sync::RwLock::new(Vec::new());

/// The tag of a class name (interned once: objects carry two bytes).
pub fn intern_class_name(name: &str) -> u16 {
    if let Some(i) = CLASS_NAMES.read().unwrap_or_else(|e| e.into_inner()).iter().position(|n| *n == name) {
        return i as u16 + 1;
    }
    let mut names = CLASS_NAMES.write().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = names.iter().position(|n| *n == name) {
        return i as u16 + 1;
    }
    if names.len() >= u16::MAX as usize - 1 {
        return 0;
    }
    names.push(Box::leak(name.to_string().into_boxed_str()));
    names.len() as u16
}

fn class_name_of(tag: u16) -> Option<&'static str> {
    if tag == 0 {
        return None;
    }
    CLASS_NAMES.read().unwrap_or_else(|e| e.into_inner()).get(tag as usize - 1).copied()
}

/// Do not let a single dead array, dictionary or map run all its value
/// destructors in one step. The dead object is detached before yielding.
const DROP_PART: usize = 128;

impl Object {
    fn release_payload(&mut self, budget: &mut GcBudget) -> bool {
        #[inline]
        fn release<T>(values: &mut Vec<T>) -> bool {
            if values.len() <= DROP_PART {
                return false;
            }
            values.truncate(values.len() - DROP_PART);
            true
        }

        loop {
            let more = self.props.release_part(DROP_PART) || match &mut self.kind {
                ObjectKind::Array { elements, .. } => release(elements),
                ObjectKind::Native(n) => release(&mut n.captures),
                ObjectKind::Bound(b) => release(&mut b.args),
                ObjectKind::Map(m) | ObjectKind::Set(m) | ObjectKind::WeakMap(m) | ObjectKind::WeakSet(m) => release(&mut m.entries),
                ObjectKind::Generator(g) => {
                    if g.queue.len() > DROP_PART {
                        g.queue.truncate(g.queue.len() - DROP_PART);
                        true
                    } else {
                        g.frame.as_mut().and_then(|fr| fr.extra.as_mut()).is_some_and(|e| release(&mut e.saved))
                    }
                }
                ObjectKind::Promise(p) => release(&mut p.fulfill_reactions) || release(&mut p.reject_reactions),
                ObjectKind::Slots(d) => release(&mut d.values) || release(&mut d.list),
                ObjectKind::ForInIterator(it) => release(&mut it.keys),
                _ => false,
            };
            if !more {
                self.props.recycle();
                return true;
            }
            if budget.spend(DROP_PART / 8) || budget.exhausted() {
                return false;
            }
        }
    }
}

/// State of a `for-in` enumeration.
#[derive(Debug)]
pub struct ForInState {
    pub keys: Vec<JsStr>,
    pub index: usize,
    pub object: Option<ObjectId>,
    /// The receiver's shape id when the keys were collected by the fast
    /// path (while it is unchanged no key can have been deleted); 0 means
    /// every key is re-checked with `[[HasProperty]]`.
    pub shape: u32,
}

/// Bytes of one heap slot (an object's inline part).
/// A reference to a freed (or never allocated) object: a bug, reported
/// with what is known about the object (kept out of line so that
/// [`Heap::get`] inlines).
#[cold]
#[inline(never)]
fn freed_object(id: ObjectId) -> ! {
    let info = FREED_INFO.with(|m| m.borrow().get(&id.0).cloned()).unwrap_or_default();
    panic!("use of freed object #{} {}", id.0, info)
}

#[path = "census.rs"]
mod census;
pub use census::{CodeCensus, HeapCensus, CB};
#[path = "compact.rs"]
mod compact;
pub use compact::{flush_enabled, flush_stress_enabled, CompactStats, Compactor};
pub(crate) use compact::{code_is_cold, flush_closure, FlushRule};

pub const SLOT_BYTES: usize = std::mem::size_of::<Option<Object>>();

// Colours of the collector (`Heap::marks`, meaningful during a cycle).
/// Not reached (yet); freed by the sweep if it stays so.
const WHITE: u8 = 0;
/// Reached, waiting in the grey stack to be scanned.
const GREY: u8 = 1;
/// A weak collection scanned by the marker: its entries wait for the
/// ephemeron pass.
const BLACK_WEAK: u8 = 2;
/// Scanned (or allocated during the cycle): nothing left to do.
pub(crate) const BLACK: u8 = 3;
/// An empty slot. The sweep skips it without reading the object table
/// and allocation changes its colour when the id becomes live again.
const FREE: u8 = 4;

const WEAK_PART: usize = 128;

#[derive(Default)]
struct WeakWalk {
    index: usize,
    /// Exclusive upper bound of the remaining entries in a pinned map.
    before: Option<usize>,
}

/// Where the incremental collector is (see [`Heap::start_cycle`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GcPhase {
    Idle,
    Marking,
    Sweeping,
}

/// How much one collector step may do: a number of work units (objects
/// scanned or slots swept) and/or a deadline.
#[derive(Debug, Clone, Copy)]
pub struct GcBudget {
    units: usize,
    deadline: Option<std::time::Instant>,
}

impl GcBudget {
    /// Units between two looks at the clock when the deadline is near; far from it
    /// [`GcBudget::NEAR`] the looks are [`GcBudget::FAR_CHECK`] units apart. (Reading the clock is
    /// a system call on some phones: every 64 objects it cost as much as a tenth of the marking.)
    const CHECK: usize = 64;
    const FAR_CHECK: usize = 512;
    const NEAR: std::time::Duration = std::time::Duration::from_micros(400);
    pub fn unlimited() -> GcBudget {
        GcBudget { units: usize::MAX, deadline: None }
    }
    pub fn units(n: usize) -> GcBudget {
        GcBudget { units: n.max(1), deadline: None }
    }
    pub fn until(deadline: std::time::Instant) -> GcBudget {
        GcBudget { units: Self::CHECK, deadline: Some(deadline) }
    }
    /// Check at phase boundaries as well as inside long loops. A root
    /// snapshot or the preceding phase may have used the whole slice.
    #[inline]
    pub(crate) fn exhausted(&self) -> bool {
        self.units == 0 || self.deadline.is_some_and(|d| std::time::Instant::now() >= d)
    }

    /// Spend `n` units; `true` when the budget is exhausted.
    #[inline]
    fn spend(&mut self, n: usize) -> bool {
        if self.units > n {
            self.units -= n;
            return false;
        }
        let left = self.deadline.map_or(std::time::Duration::ZERO, |d| d.saturating_duration_since(std::time::Instant::now()));
        if left.is_zero() {
            self.units = 0;
            return true;
        }
        self.units = if left > Self::NEAR { Self::FAR_CHECK } else { Self::CHECK };
        false
    }
}

/// An ordinary table growth step leaves at least half the allocation
/// allowance for incremental work, even on a small device.
const MAX_GROW_BYTES: usize = crate::realm::GC_EMERGENCY_BYTES / 2;

/// Slots to add to a table (of `slot_bytes` a slot) holding `cap`: half as
/// many again, at least 1024, at most [`MAX_GROW_BYTES`] worth.
fn grow_step(cap: usize, slot_bytes: usize) -> usize {
    (cap / 2).max(1024).min((MAX_GROW_BYTES / slot_bytes.max(1)).max(1024))
}

/// A collection cycle ([`Heap::start_cycle`]) greys the roots, then marks
/// in steps ([`Heap::mark_step`]) interleaved with the program, then sweeps
/// in steps ([`Heap::sweep_step`]). Marking is snapshot-at-the-beginning:
/// everything reachable when the cycle started, plus everything allocated
/// since (black or outside the remaining sweep), survives. Every change
/// to an object goes through [`Heap::get_mut`] / [`Heap::try_get_mut`]
/// (or native code that checks [`Heap::marking`] and takes those paths
/// while it is set), whose write barrier scans an unscanned object before
/// it can lose a reference. Roots are not barriered: they are part of the
/// snapshot. Slots freed by a sweep are reused only once it finishes (and
/// `collections` moves), so ids stay unique within a cycle.
pub struct Heap {
    objects: Vec<Option<Object>>,
    /// Descending. Allocate at the back and trim at the front.
    free: std::collections::VecDeque<u32>,
    marks: Vec<u8>,
    /// A trim ([`Heap::shrink_slots`], [`Heap::trim_slots`]) was asked for
    /// while a cycle was running and has not happened yet.
    trim_pending: bool,
    /// The write barrier is armed (the cycle is marking); read by native
    /// code, which then leaves stores to the helpers.
    pub(crate) marking: bool,
    phase: GcPhase,
    grey: Vec<u32>,
    /// Snapshot roots, activated weak realms and values waiting on a key.
    pending_roots: Vec<std::vec::IntoIter<ObjectId>>,
    /// Grey object suspended inside a variable-length field.
    tracing: Option<(u32, usize)>,
    /// Weak collections scanned by the marker (ephemeron pass).
    weak: Vec<u32>,
    weak_walk: WeakWalk,
    /// A growing tree keeps inserting and disposing of pending keys
    /// incremental too, including a long chain of keys in reverse order.
    ephemerons: std::collections::BTreeMap<u32, Vec<ObjectId>>,
    /// Sweep position and end (the table length when marking finished).
    sweep_at: usize,
    sweep_end: usize,
    /// Private until the collection generation advances. During merging
    /// the first part holds pending new holes, the suffix is the result.
    swept: std::collections::VecDeque<u32>,
    sweep_freed: usize,
    merged: usize,
    /// At most one dead object with values still to release.
    dropping: Option<Box<Object>>,
    pub allocated_since_gc: usize,
    pub live_count: usize,
    /// Objects allocated since the heap was made (pacing).
    pub allocated_total: usize,
    /// Objects freed by the last finished cycle.
    pub last_freed: usize,
    /// Collections finished so far (object ids are only reused after one).
    pub collections: u32,
    /// Full collections finished so far (never bumped otherwise): the clock
    /// of code flushing (`FunctionCode::last_run`).
    pub gc_cycles: u32,
    /// Roots of the realms that live only while one of their functions
    /// does (see [`Heap::set_weak_realms`]), by realm index; taken (and
    /// marked) when the marker reaches a function of that realm.
    weak_realms: Vec<Option<Vec<ObjectId>>>,
    /// Weak realms the last finished marking did not reach (see
    /// [`Heap::take_dead_realms`]).
    dead_realms: Vec<u16>,
}

impl Default for Heap {
    fn default() -> Self {
        Self::new()
    }
}

fn is_weak_kind(k: &ObjectKind) -> bool {
    matches!(k, ObjectKind::WeakMap(_) | ObjectKind::WeakSet(_))
}

/// Grey `id` if it is white (allocated-black and out-of-range ids are left).
#[inline(always)]
fn shade(marks: &mut [u8], grey: &mut Vec<u32>, id: ObjectId) {
    if let Some(m) = marks.get_mut(id.0 as usize) {
        if *m == WHITE {
            *m = GREY;
            grey.push(id.0);
        }
    }
}

impl Heap {
    /// Offset of the object table (a `Vec<Option<Object>>`) in the heap,
    /// for native code.
    #[cfg(feature = "jit")]
    pub(crate) const OBJECTS_OFFSET: usize = std::mem::offset_of!(Heap, objects);
    /// Offset of [`Heap::marking`] (one byte), for native code.
    #[cfg(feature = "jit")]
    pub(crate) const MARKING_OFFSET: usize = std::mem::offset_of!(Heap, marking);
    /// Offset of the mark bytes (a `Vec<u8>`, one per object table slot
    /// while a cycle runs), for native code.
    #[cfg(feature = "jit")]
    pub(crate) const MARKS_OFFSET: usize = std::mem::offset_of!(Heap, marks);

    pub fn new() -> Heap {
        Heap {
            objects: Vec::with_capacity(1024),
            free: Default::default(),
            marks: Vec::new(),
            trim_pending: false,
            marking: false,
            phase: GcPhase::Idle,
            grey: Vec::new(),
            pending_roots: Vec::new(),
            tracing: None,
            weak: Vec::new(),
            weak_walk: WeakWalk::default(),
            ephemerons: Default::default(),
            sweep_at: 0,
            sweep_end: 0,
            swept: Default::default(),
            sweep_freed: 0,
            merged: 0,
            dropping: None,
            allocated_since_gc: 0,
            live_count: 0,
            allocated_total: 0,
            last_freed: 0,
            collections: 1,
            gc_cycles: 0,
            weak_realms: Vec::new(),
            dead_realms: Vec::new(),
        }
    }

    /// Realms (by index) whose roots are marked only if the cycle reaches
    /// one of their functions (a frame's realm whose document is gone: it
    /// lives while something can still run its code). Set before
    /// [`Heap::start_cycle`]; realms left unreached are reported by
    /// [`Heap::take_dead_realms`].
    pub fn set_weak_realms(&mut self, realms: Vec<(u16, Vec<ObjectId>)>) {
        self.weak_realms.clear();
        for (r, roots) in realms {
            let r = r as usize;
            if self.weak_realms.len() <= r {
                self.weak_realms.resize_with(r + 1, || None);
            }
            self.weak_realms[r] = Some(roots);
        }
    }

    /// Weak realms the last finished marking did not reach: their roots
    /// were not marked, so their records must never be traced again.
    pub fn take_dead_realms(&mut self) -> Vec<u16> {
        std::mem::take(&mut self.dead_realms)
    }

    pub fn alloc(&mut self, obj: Object) -> ObjectId {
        self.allocated_since_gc += 1;
        self.allocated_total += 1;
        self.live_count += 1;
        let i = if let Some(i) = self.free.pop_back() {
            self.objects[i as usize] = Some(obj);
            self.marks[i as usize] = WHITE;
            i
        } else {
            if self.objects.len() == self.objects.capacity() {
                self.grow();
            }
            self.objects.push(Some(obj));
            (self.objects.len() - 1) as u32
        };
        // The sweep has already prepared earlier slots for the next
        // cycle. New slots past its end are outside this collection.
        let index = i as usize;
        if self.marking || (self.phase == GcPhase::Sweeping && (self.sweep_at..self.sweep_end).contains(&index)) {
            self.alloc_black(index);
        }
        ObjectId(i)
    }

    /// Objects allocated during a cycle survive it.
    #[cold]
    fn alloc_black(&mut self, i: usize) {
        if i >= self.marks.len() {
            let need = i + 1 - self.marks.len();
            if self.marks.capacity() - self.marks.len() < need {
                self.marks.reserve_exact(need.max(grow_step(self.marks.capacity(), 1)));
            }
            self.marks.resize(i + 1, WHITE);
        }
        self.marks[i] = BLACK;
    }

    /// Make room for more slots: grow by half (at most [`MAX_GROW_BYTES`] of
    /// table per step), or (when that much memory is not available) in
    /// smaller steps; out of memory, unwind with a panic (a catchable error
    /// at the nearest native call or host entry point) instead of aborting
    /// the process.
    #[cold]
    fn grow(&mut self) {
        let cap = self.objects.capacity();
        let step = grow_step(cap, SLOT_BYTES);
        for extra in [step, step / 4, step / 16, 1024] {
            if extra > 0 && self.objects.try_reserve_exact(extra).is_ok() {
                return;
            }
        }
        panic!("out of memory: the JavaScript heap cannot grow past {cap} objects");
    }

    #[inline]
    pub fn get(&self, id: ObjectId) -> &Object {
        match self.objects.get(id.0 as usize).and_then(|o| o.as_ref()) {
            Some(o) => o,
            None => freed_object(id),
        }
    }

    /// The object, for changing it (runs the write barrier while marking).
    #[inline]
    pub fn get_mut(&mut self, id: ObjectId) -> &mut Object {
        self.barrier(id);
        self.objects[id.0 as usize].as_mut().expect("use of freed object")
    }

    #[inline]
    pub fn try_get_mut(&mut self, id: ObjectId) -> Option<&mut Object> {
        self.barrier(id);
        self.objects.get_mut(id.0 as usize).and_then(|o| o.as_mut())
    }

    #[inline]
    pub fn try_get(&self, id: ObjectId) -> Option<&Object> {
        self.objects.get(id.0 as usize).and_then(|o| o.as_ref())
    }

    /// Fetch a weakly cached object while it can still be recovered. The
    /// caller must verify that the slot has not been reused first.
    pub fn upgrade_weak(&mut self, id: ObjectId) -> Option<Value> {
        self.try_get(id)?;
        if self.phase == GcPhase::Sweeping && self.unswept_white(id.0 as usize) {
            return None;
        }
        let value = Value::Object(id);
        self.shade_value(&value);
        Some(value)
    }

    /// Write barrier: while marking, an object about to change is scanned
    /// first if it was not yet (snapshot at the beginning: the references
    /// it held when the cycle started are kept). Callers that write into
    /// an object without [`Heap::get_mut`] must call it first.
    #[inline(always)]
    pub fn barrier(&mut self, id: ObjectId) {
        if self.marking {
            if let Some(&m) = self.marks.get(id.0 as usize) {
                if m != BLACK {
                    self.barrier_slow(id.0 as usize);
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn barrier_slow(&mut self, i: usize) {
        let Heap { objects, marks, grey, .. } = self;
        if marks[i] == BLACK_WEAK {
            return;
        }
        let Some(obj) = objects[i].as_ref() else { return };
        // WeakMap.set and delete shade the previous entry separately.
        // A paused scan has already protected its prefix.
        let from = self.tracing.filter(|(id, _)| *id as usize == i).map_or(0, |(_, at)| at);
        visit_refs_part(obj, &mut TraceWindow::new(from, usize::MAX), &mut |id| shade(marks, grey, id));
        self.scanned(i);
    }

    /// While marking: keep `v` for this cycle. For values about to be
    /// dropped from a structure the barrier does not see through (the
    /// entries of weak collections).
    #[inline]
    pub fn shade_value(&mut self, v: &Value) {
        if self.marking {
            if let Some(id) = v.as_object() {
                shade(&mut self.marks, &mut self.grey, id);
            }
        }
    }

    /// Objects in use. A sweep under way has emptied the slots it freed but
    /// only takes them off `live_count` when it ends, so they are not counted.
    pub fn live_objects(&self) -> usize {
        self.live_count.saturating_sub(self.sweep_freed)
    }

    pub fn len(&self) -> usize {
        self.objects.len()
    }

    /// Slots the object table has room for.
    pub fn slot_capacity(&self) -> usize {
        self.objects.capacity()
    }

    /// Free the heap in pieces: drop objects from the end of the table
    /// until `deadline` (the clock is read every [`DRAIN_CHUNK`] slots) and
    /// return whether some are left. Objects refer to each other by id, so
    /// the order does not matter; the heap must not be used afterwards
    /// except to drain it further or to drop it (at any point). Meant for
    /// a heap of a realm that is gone (see [`defer_teardown`]).
    pub fn drain_step(&mut self, deadline: std::time::Instant) -> bool {
        #[cfg(feature = "jit")]
        let _defer = crate::jit::DeferCode::begin();
        self.marking = false;
        self.phase = GcPhase::Idle;
        self.grey = Vec::new();
        self.weak = Vec::new();
        let mut budget = GcBudget::until(deadline);
        if !self.resume_drop(&mut budget) {
            return true;
        }
        while self.ephemerons.pop_first().is_some() {
            if budget.spend(1) {
                return true;
            }
        }
        self.pending_roots = Vec::new();
        self.tracing = None;
        self.swept = Default::default();
        self.sweep_freed = 0;
        self.merged = 0;
        while !self.objects.is_empty() {
            let keep = self.objects.len().saturating_sub(DRAIN_CHUNK);
            self.objects.truncate(keep);
            if std::time::Instant::now() >= deadline {
                break;
            }
        }
        // A heap draining in pieces would otherwise keep its whole table
        // until the last piece: give back what the drained tail frees.
        if self.objects.capacity() > 2 * self.objects.len() + 4 * DRAIN_CHUNK {
            self.objects.shrink_to(self.objects.len() + self.objects.len() / 8);
        }
        if self.objects.is_empty() {
            self.objects = Vec::new();
            self.marks = Vec::new();
            self.free = Default::default();
            self.live_count = 0;
            return false;
        }
        true
    }

    /// Drop the empty tail and give back all spare capacity (explicit
    /// memory trim). The host uses `trim_step` between tasks.
    pub fn shrink_slots(&mut self) {
        self.trim_step(true, &mut GcBudget::unlimited());
    }

    /// A trim was interrupted or refused during a cycle.
    pub fn trim_pending(&self) -> bool {
        self.trim_pending
    }

    /// Keep a little spare capacity after an ordinary collection.
    /// Returns the bytes of table capacity released.
    pub fn trim_slots(&mut self) -> usize {
        let before = self.objects.capacity();
        self.trim_step(false, &mut GcBudget::unlimited());
        before.saturating_sub(self.objects.capacity()) * SLOT_BYTES
    }

    /// Remove slots and their free-list entries together. If the program
    /// fills a low hole or grows the table after a yield, the next call
    /// checks the new tail. No object id moves.
    pub(crate) fn trim_step(&mut self, exact: bool, budget: &mut GcBudget) -> bool {
        self.trim_pending = true;
        if self.phase != GcPhase::Idle || budget.exhausted() {
            return false;
        }
        let mut removed = 0usize;
        while matches!(self.objects.last(), Some(None)) {
            self.objects.pop();
            self.marks.truncate(self.objects.len());
            let slot = self.free.pop_front();
            debug_assert_eq!(slot, Some(self.objects.len() as u32));
            removed += 1;
            if removed % 16 == 0 && budget.spend(1) {
                return false;
            }
        }
        let n = self.objects.len();
        let keep = if exact { n } else { n + n / 8 };
        let limit = if exact { n } else { keep + keep / 8 };
        if self.objects.capacity() > limit {
            self.objects.shrink_to(keep);
            if budget.exhausted() {
                return false;
            }
        }
        if self.marks.capacity() > limit {
            self.marks.shrink_to(keep);
            if budget.exhausted() {
                return false;
            }
        }
        if exact {
            self.free.shrink_to_fit();
            self.grey = Vec::new();
            self.weak = Vec::new();
            self.pending_roots = Vec::new();
        } else if self.free.capacity() > 2 * self.free.len() + 1024 {
            self.free.shrink_to(self.free.len() + self.free.len() / 8);
        }
        if exact || self.swept.capacity() > 2 * n + 1024 {
            self.swept = Default::default();
        }
        self.trim_pending = false;
        true
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    pub fn phase(&self) -> GcPhase {
        self.phase
    }

    /// Start a collection cycle: everything reachable from `roots` now (or
    /// allocated from now on) survives it. Finishes a cycle in progress
    /// first.
    pub fn start_cycle(&mut self, roots: &[ObjectId]) {
        self.begin_cycle();
        for &id in roots {
            shade(&mut self.marks, &mut self.grey, id);
        }
    }

    /// The realm has already made an independent copy of the roots.
    pub(crate) fn start_snapshot(&mut self, roots: Vec<ObjectId>) {
        self.begin_cycle();
        self.pending_roots.push(roots.into_iter());
    }

    fn begin_cycle(&mut self) {
        if self.phase != GcPhase::Idle {
            self.finish_cycle();
        }
        // The previous sweep reset survivors and recorded every hole.
        // Only slots appended since then need fresh mark bytes.
        self.marks.reserve_exact(self.objects.len().saturating_sub(self.marks.len()));
        self.marks.resize(self.objects.len(), WHITE);
        self.grey.clear();
        debug_assert!(self.weak.is_empty() && self.ephemerons.is_empty());
        self.weak_walk = WeakWalk::default();
        debug_assert!(self.pending_roots.is_empty() && self.tracing.is_none());
        self.allocated_since_gc = 0;
        self.phase = GcPhase::Marking;
        self.marking = true;
    }

    /// Called once for every object the marker or the pre-write barrier
    /// finishes. A function reached by the barrier also keeps its realm.
    fn scanned(&mut self, i: usize) {
        let obj = self.objects[i].as_ref().unwrap();
        if !self.weak_realms.is_empty() {
            let r = match &obj.kind {
                ObjectKind::Function(c) => c.code.realm.get() as usize,
                ObjectKind::Native(nf) => nf.realm as usize,
                _ => usize::MAX,
            };
            if let Some(roots) = self.weak_realms.get_mut(r).and_then(Option::take) {
                self.pending_roots.push(roots.into_iter());
            }
        }
        if !self.ephemerons.is_empty() {
            if let Some(values) = self.ephemerons.remove(&(i as u32)) {
                if values.len() == 1 {
                    shade(&mut self.marks, &mut self.grey, values[0]);
                } else {
                    self.pending_roots.push(values.into_iter());
                }
            }
        }
        if is_weak_kind(&obj.kind) {
            self.marks[i] = BLACK_WEAK;
            self.weak.push(i as u32);
        } else {
            self.marks[i] = BLACK;
        }
    }

    /// The snapshot itself is atomic. Only its owned ids cross slices.
    fn shade_roots(&mut self, budget: &mut GcBudget) -> bool {
        while let Some(roots) = self.pending_roots.last_mut() {
            let n = TRACE_PART.min(roots.len());
            for id in roots.by_ref().take(n) {
                shade(&mut self.marks, &mut self.grey, id);
            }
            if roots.len() == 0 {
                self.pending_roots.pop();
            }
            let work = (n / 16).max(usize::from(!self.pending_roots.is_empty()));
            if budget.spend(work) || (n == TRACE_PART && budget.exhausted()) {
                return false;
            }
        }
        true
    }

    fn trace_grey(&mut self, i: usize, mut from: usize, budget: &mut GcBudget) -> bool {
        // A pre-write barrier since the last slice traced the old contents
        // in full. The saved position then has no meaning in the new ones.
        if self.marks[i] != GREY {
            return !budget.spend(1);
        }
        let Some(obj) = self.objects[i].as_ref() else {
            self.marks[i] = BLACK;
            return !budget.spend(1);
        };
        loop {
            let mut part = TraceWindow::new(from, TRACE_PART);
            let mut edges = 1usize;
            visit_refs_part(obj, &mut part, &mut |id| {
                edges += 1;
                shade(&mut self.marks, &mut self.grey, id)
            });
            let work = 1 + edges.max(TRACE_PART - part.left) / 16;
            if !part.more {
                self.scanned(i);
                return !budget.spend(work);
            }
            from += TRACE_PART;
            if budget.spend(work) || budget.exhausted() {
                self.tracing = Some((i as u32, from));
                return false;
            }
        }
    }

    /// Keep a short prefetch queue. On a yield only the id and offset of
    /// the partially traced object survive, plus the grey ids on the stack.
    fn drain_grey(&mut self, budget: &mut GcBudget) -> bool {
        if let Some((id, from)) = self.tracing.take() {
            if !self.trace_grey(id as usize, from, budget) {
                return false;
            }
        }
        const QUEUE: usize = 16;
        const QUEUE_PARTS: usize = 8;
        let mut queue = [0u32; QUEUE];
        let (mut head, mut len) = (0usize, 0usize);
        loop {
            while len < QUEUE {
                let Some(j) = self.grey.pop() else { break };
                let slot: *const Option<Object> = &self.objects[j as usize];
                crate::alloc::prefetch(slot);
                crate::alloc::prefetch((slot as *const u8).wrapping_add(64));
                queue[(head + len) % QUEUE] = j;
                len += 1;
            }
            if len == 0 {
                return true;
            }
            if len > QUEUE_PARTS {
                if let Some(o) = &self.objects[queue[(head + QUEUE_PARTS) % QUEUE] as usize] {
                    o.prefetch_parts();
                }
            }
            let i = queue[head] as usize;
            head = (head + 1) % QUEUE;
            len -= 1;
            if !self.trace_grey(i, 0, budget) {
                for k in 0..len {
                    self.grey.push(queue[(head + k) % QUEUE]);
                }
                return false;
            }
        }
    }

    /// Scan weak collections once in each phase. During marking, values
    /// with a white key wait for `scanned` to activate them. A key that
    /// was already grey or black keeps its value immediately. Weak sets
    /// have no separate value. Sweeping runs before any mark is reset.
    fn visit_weak(&mut self, budget: &mut GcBudget) -> bool {
        while let Some(&id) = self.weak.get(self.weak_walk.index) {
            let mut work = 1;
            let mut more = false;
            if let Some(Object { kind: ObjectKind::WeakMap(m) | ObjectKind::WeakSet(m), .. }) = &mut self.objects[id as usize] {
                // Use MapData's iterator pin to prevent a script's delete
                // or rehash from shifting the entries before our cursor.
                let end = match self.weak_walk.before {
                    Some(end) => end.min(m.entries.len()),
                    None => {
                        m.iteration_started();
                        m.entries.len()
                    }
                };
                let begin = end.saturating_sub(WEAK_PART);
                work += (end - begin) / 4;
                if self.marking {
                    for (key, value) in m.entries[begin..end].iter().flatten() {
                        let Some(vid) = value.as_object() else { continue };
                        if self.marks.get(vid.0 as usize) != Some(&WHITE) {
                            continue;
                        }
                        if let Some(kid) = key.as_object() {
                            if kid == vid {
                                continue;
                            }
                            match self.marks.get(kid.0 as usize).copied() {
                                Some(WHITE) => {
                                    self.ephemerons.entry(kid.0).or_default().push(vid);
                                    continue;
                                }
                                None | Some(FREE) => continue,
                                _ => {}
                            }
                        }
                        shade(&mut self.marks, &mut self.grey, vid);
                    }
                } else {
                    m.sweep_weak(begin..end, &self.marks);
                }
                more = begin != 0;
                if more {
                    self.weak_walk.before = Some(begin);
                } else {
                    m.end_gc_iteration();
                    if !self.marking {
                        m.trim_weak();
                    }
                }
            }
            if !more {
                self.weak_walk.index += 1;
                self.weak_walk.before = None;
            }
            if budget.spend(work) || (work > 1 && budget.exhausted()) {
                return false;
            }
        }
        true
    }

    /// Mark within `budget`; `true` once marking is complete (the cycle
    /// then sweeps).
    pub fn mark_step(&mut self, budget: &mut GcBudget) -> bool {
        if self.phase != GcPhase::Marking {
            return true;
        }
        if budget.exhausted() {
            return false;
        }
        loop {
            if !self.shade_roots(budget) || !self.drain_grey(budget) {
                return false;
            }
            if !self.pending_roots.is_empty() {
                continue;
            }
            if !self.visit_weak(budget) {
                return false;
            }
            if self.grey.is_empty() {
                break;
            }
        }
        self.weak_walk = WeakWalk::default();
        self.marking = false;
        self.phase = GcPhase::Sweeping;
        // Weak realms whose functions were not reached.
        for (r, roots) in self.weak_realms.iter_mut().enumerate() {
            if roots.take().is_some() {
                self.dead_realms.push(r as u16);
            }
        }
        self.weak_realms.clear();
        self.sweep_at = 0;
        self.sweep_end = self.objects.len();
        debug_assert!(self.swept.is_empty() && self.sweep_freed == 0 && self.merged == 0);
        true
    }

    /// Old and newly freed slots are both descending. Merge their high
    /// ends into the back of `swept`, leaving low old slots available to
    /// allocations between slices. The merged suffix remains private
    /// until the collection counter invalidates cached ids.
    fn merge_step(&mut self, budget: &mut GcBudget) -> bool {
        if self.swept.is_empty() {
            return true;
        }
        if self.merged != 0 || !self.free.is_empty() {
            while self.merged < self.swept.len() || !self.free.is_empty() {
                let slot = if self.merged == self.swept.len() || self.free.front() > self.swept.front() {
                    self.free.pop_front().unwrap()
                } else {
                    self.swept.pop_front().unwrap()
                };
                self.swept.push_back(slot);
                self.merged += 1;
                if self.merged % 16 == 0 && budget.spend(1) {
                    return false;
                }
            }
        }
        std::mem::swap(&mut self.free, &mut self.swept);
        self.merged = 0;
        true
    }

    /// During sweeping, marks behind the cursor already belong to the
    /// next cycle. An object appended past the snapshot survives as well.
    #[inline]
    fn unswept_white(&self, i: usize) -> bool {
        (self.sweep_at..self.sweep_end).contains(&i) && self.marks[i] == WHITE
    }

    fn resume_drop(&mut self, budget: &mut GcBudget) -> bool {
        if let Some(dead) = self.dropping.as_mut() {
            if !dead.release_payload(budget) {
                return false;
            }
            self.dropping = None;
            if budget.exhausted() {
                return false;
            }
        }
        true
    }

    /// Sweep within `budget`: free unmarked objects, drop the entries of
    /// weak collections whose keys died. `true` once the cycle is done.
    pub fn sweep_step(&mut self, budget: &mut GcBudget) -> bool {
        match self.phase {
            GcPhase::Idle => return true,
            GcPhase::Marking => return false,
            GcPhase::Sweeping => {}
        }
        if budget.exhausted() {
            return false;
        }
        let debug = std::env::var_os("RH_DEBUG_GC").is_some();
        #[cfg(feature = "jit")]
        let _defer = crate::jit::DeferCode::begin();
        if !self.resume_drop(budget) {
            return false;
        }
        // Unreached keys can no longer wake up. Drop pending lists in
        // small batches before visiting weak entries with the final colours.
        while self.ephemerons.pop_first().is_some() {
            if budget.spend(1) {
                return false;
            }
        }
        if !self.weak.is_empty() {
            if !self.visit_weak(budget) {
                return false;
            }
            self.weak.clear();
        }
        // Look-ahead (in slots) of the prefetches of what dead objects
        // own: freeing them reads their scattered parts, which would
        // otherwise each miss the cache in turn.
        const AHEAD: usize = 16;
        const AHEAD_INNER: usize = 8;
        while self.sweep_at < self.sweep_end {
            let i = self.sweep_at;
            self.sweep_at += 1;
            // The weak pass already removed dead keys. Only dead objects
            // need their slot, even in a table with many empty slots.
            match self.marks[i] {
                FREE | BLACK | BLACK_WEAK => {
                    if self.marks[i] != FREE {
                        self.marks[i] = WHITE;
                    }
                    if budget.spend(1) {
                        return false;
                    }
                    continue;
                }
                _ => {}
            }
            // The slots themselves, further ahead (the look-ahead above
            // reads them).
            if self.marks.get(i + 2 * AHEAD).is_some_and(|&m| m == WHITE) {
                crate::alloc::prefetch(self.objects.as_ptr().wrapping_add(i + 2 * AHEAD));
            }
            if i + AHEAD < self.sweep_end && self.marks[i + AHEAD] == WHITE {
                if let Some(o) = &self.objects[i + AHEAD] {
                    o.prefetch_parts();
                }
            }
            if i + AHEAD_INNER < self.sweep_end && self.marks[i + AHEAD_INNER] == WHITE {
                if let Some(o) = &self.objects[i + AHEAD_INNER] {
                    o.prefetch_inner_parts();
                }
            }
            if self.objects[i].is_none() {
                continue;
            }
            if self.marks[i] == WHITE {
                // Unfinished iterators that die end their iteration.
                if let Some(Object { kind: ObjectKind::MapIterator { target, index, .. }, .. }) = &self.objects[i] {
                    let t = target.0 as usize;
                    if *index != MAP_ITER_DONE && !self.unswept_white(t) {
                        if let Some(Object { kind: ObjectKind::Map(m) | ObjectKind::Set(m) | ObjectKind::WeakMap(m) | ObjectKind::WeakSet(m), .. }) = self.objects.get_mut(t).and_then(Option::as_mut) {
                            m.end_gc_iteration();
                        }
                    }
                }
                let slot = &mut self.objects[i];
                if debug {
                    let o = slot.as_ref().unwrap();
                    let keys: Vec<String> = o.props.iter().take(6).map(|(k, _)| format!("{k:?}")).collect();
                    FREED_INFO.with(|m| m.borrow_mut().insert(i as u32, format!("{} {:?} props={:?}", o.kind.name(), o.class_name(), keys)));
                }
                self.marks[i] = FREE;
                self.swept.push_front(i as u32);
                self.sweep_freed += 1;
                if !slot.as_mut().unwrap().release_payload(budget) {
                    self.dropping = slot.take().map(Box::new);
                    return false;
                }
                *slot = None;
            }
            if budget.spend(1) {
                return false;
            }
        }
        if budget.exhausted() || !self.merge_step(budget) {
            return false;
        }
        let freed = std::mem::take(&mut self.sweep_freed);
        self.live_count -= freed;
        self.last_freed = freed;
        self.collections = self.collections.saturating_add(1);
        self.gc_cycles = self.gc_cycles.wrapping_add(1);
        self.phase = GcPhase::Idle;
        true
    }

    /// Run the cycle in progress to its end; returns the objects it freed.
    pub fn finish_cycle(&mut self) -> usize {
        if self.phase == GcPhase::Idle {
            return 0;
        }
        self.mark_step(&mut GcBudget::unlimited());
        self.sweep_step(&mut GcBudget::unlimited());
        self.last_freed
    }

    /// Run a whole collection now. `roots` must contain every externally
    /// reachable object id; everything else reachable is found by tracing.
    pub fn collect(&mut self, roots: &[ObjectId]) -> usize {
        let stats = crate::gcstats::enabled();
        self.finish_cycle();
        let t0 = std::time::Instant::now();
        self.start_cycle(roots);
        self.mark_step(&mut GcBudget::unlimited());
        let t1 = std::time::Instant::now();
        self.sweep_step(&mut GcBudget::unlimited());
        if stats {
            crate::gcstats::record_phase(1, t1 - t0);
            crate::gcstats::record_phase(3, t1.elapsed());
        }
        self.last_freed
    }

}

/// Number of backing slots between time checks inside a single object.
/// Count holes and non-object values too, even if none of them call `f`.
const TRACE_PART: usize = 256;

/// A window on the concatenation of an object's variable-length fields.
/// A resumed visit can skip entire earlier fields in constant time. Fixed
/// edges (prototype, parent scope, etc.) may be shaded again harmlessly.
struct TraceWindow {
    skip: usize,
    left: usize,
    more: bool,
}

impl TraceWindow {
    fn new(skip: usize, left: usize) -> Self {
        Self { skip, left, more: false }
    }

    #[inline]
    fn take(&mut self, len: usize) -> std::ops::Range<usize> {
        let start = self.skip.min(len);
        self.skip -= start;
        let count = self.left.min(len - start);
        self.left -= count;
        self.more |= start + count < len;
        start..start + count
    }
}

/// Call `f` with every object directly referenced by `obj` (strong
/// references: the entries of weak collections are left out).
#[inline]
pub fn visit_refs(obj: &Object, f: &mut impl FnMut(ObjectId)) {
    visit_refs_part(obj, &mut TraceWindow::new(0, usize::MAX), f);
}

#[inline]
fn visit_refs_part(obj: &Object, part: &mut TraceWindow, f: &mut impl FnMut(ObjectId)) {
    #[inline(always)]
    fn val(f: &mut impl FnMut(ObjectId), v: &Value) {
        if let Some(o) = v.as_object() {
            f(o);
        }
    }
    if let Some(p) = obj.proto {
        f(p);
    }
    obj.props.visit_values(part.take(obj.props.value_slots()), |p| {
        val(f, &p.value);
        if let Some(o) = p.setter_object() {
            f(o);
        }
    });
    match &obj.kind {
        ObjectKind::Array { elements, .. } => {
            for v in &elements[part.take(elements.len())] {
                val(f, v);
            }
        }
        ObjectKind::Function(c) => {
            if let Some(s) = c.scope {
                f(s);
            }
            if let Some(h) = c.home_object {
                f(h);
            }
            if let Some(e) = &c.extra {
                val(f, &e.this_value);
                val(f, &e.new_target);
                val(f, &e.arguments);
                val(f, &e.fields);
            }
        }
        ObjectKind::Native(n) => {
            for v in &n.captures[part.take(n.captures.len())] {
                val(f, v);
            }
        }
        ObjectKind::Bound(b) => {
            f(b.target);
            val(f, &b.this);
            for v in &b.args[part.take(b.args.len())] {
                val(f, v);
            }
        }
        ObjectKind::Scope(s) => {
            if let Some(p) = s.parent {
                f(p);
            }
            for v in &s.slots[part.take(s.slots.len())] {
                val(f, v);
            }
        }
        ObjectKind::Map(m) | ObjectKind::Set(m) => {
            for (k, v) in m.entries[part.take(m.entries.len())].iter().flatten() {
                val(f, k);
                val(f, v);
            }
        }
        // Ephemerons: an entry keeps its value alive only while its key is
        // alive otherwise (see `Heap::mark_step`).
        ObjectKind::WeakMap(_) | ObjectKind::WeakSet(_) => {}
        ObjectKind::Generator(g) => {
            if let Some(fr) = &g.frame {
                visit_frame_part(fr, part, f);
            }
            if let Some(p) = g.promise {
                f(p);
            }
            for (_, v, p) in g.queue.range(part.take(g.queue.len())) {
                val(f, v);
                f(*p);
            }
        }
        ObjectKind::Promise(p) => {
            val(f, &p.value);
            let fulfill = &p.fulfill_reactions[part.take(p.fulfill_reactions.len())];
            let reject = &p.reject_reactions[part.take(p.reject_reactions.len())];
            for r in fulfill.iter().chain(reject) {
                visit_reaction(r, f);
            }
        }
        ObjectKind::TypedArray(t) | ObjectKind::DataView(t) => f(t.buffer),
        ObjectKind::Proxy { target, handler, .. } => {
            f(*target);
            f(*handler);
        }
        ObjectKind::ArrayIterator { target, .. } => val(f, target),
        ObjectKind::MapIterator { target, .. } => f(*target),
        ObjectKind::RegExpStringIterator { regexp, .. } => f(*regexp),
        ObjectKind::ForInIterator(s) => {
            if let Some(o) = s.object {
                f(o);
            }
        }
        ObjectKind::ModuleBinding { scope, .. } => f(*scope),
        ObjectKind::MappedArguments(m) => f(m.scope),
        ObjectKind::Slots(d) => {
            let values = &d.values[part.take(d.values.len())];
            let list = &d.list[part.take(d.list.len())];
            for v in values.iter().chain(list) {
                val(f, v);
            }
        }
        _ => {}
    }
}

/// Objects referenced by a suspended frame (see [`trace_frame`]).
pub fn visit_frame(fr: &Frame, f: &mut impl FnMut(ObjectId)) {
    visit_frame_part(fr, &mut TraceWindow::new(0, usize::MAX), f);
}

fn visit_frame_part(fr: &Frame, part: &mut TraceWindow, f: &mut impl FnMut(ObjectId)) {
    let mut val = |v: &Value| {
        if let Some(o) = v.as_object() {
            f(o);
        }
    };
    val(&Value::Object(fr.scope));
    val(&fr.this);
    if let Some(func) = fr.func {
        val(&Value::Object(func));
    }
    val(&fr.new_target);
    if let Some(e) = &fr.extra {
        if let Some(a) = &e.arguments_obj {
            val(a);
        }
        if let Some(g) = e.generator {
            val(&Value::Object(g));
        }
        val(&e.completion);
        for v in &e.saved[part.take(e.saved.len())] {
            val(v);
        }
    }
}

/// Collect every value directly referenced by `obj`.
pub fn trace_object(obj: &Object, out: &mut Vec<Value>) {
    visit_refs(obj, &mut |id| out.push(Value::Object(id)));
}

/// An asynchronous context is a strong edge of the reaction throughout
/// its lifetime, both on a pending promise and in the job queue.
#[inline]
pub(crate) fn visit_reaction(r: &PromiseReaction, f: &mut impl FnMut(ObjectId)) {
    let mut visit = |v: &Value| {
        if let Some(id) = v.as_object() {
            f(id);
        }
    };
    if let Some(v) = &r.handler {
        visit(v);
    }
    if let Some((a, b, c)) = &r.capability {
        visit(a);
        visit(b);
        visit(c);
    }
    if let Some((_, v)) = &r.native {
        visit(v);
    }
    visit(&r.ctx);
}

pub fn trace_reaction(r: &PromiseReaction, out: &mut Vec<Value>) {
    visit_reaction(r, &mut |id| out.push(Value::Object(id)));
}

/// Active frames keep values on the realm stack. Suspended frames
/// carry their own saved slots.
pub fn trace_frame(f: &Frame, out: &mut Vec<Value>) {
    visit_frame(f, &mut |id| out.push(Value::Object(id)));
}

/// Slots dropped between two clock reads by [`Heap::drain_step`].
pub const DRAIN_CHUNK: usize = 64;

/// Heaps smaller than this many slots are freed with their realm.
const DEFER_MIN_SLOTS: usize = 20_000;

/// Teardown work done since the graveyard was last empty.
#[derive(Clone, Copy, Debug, Default)]
pub struct TeardownStats {
    /// Heaps that went through the graveyard.
    pub heaps: usize,
    pub slots: usize,
    pub slices: usize,
    pub total: std::time::Duration,
    pub max_slice: std::time::Duration,
}

/// Other passive memory of a replaced page (its document, styles, layout)
/// that the embedder's code frees in pieces: see [`park_passive`].
pub trait Passive {
    /// Free some of it until `deadline`; returns whether some is left.
    fn step(&mut self, deadline: std::time::Instant) -> bool;
}

#[derive(Default)]
struct Graveyard {
    heaps: Vec<Heap>,
    passive: Vec<Box<dyn Passive>>,
    stats: TeardownStats,
    finished: Option<TeardownStats>,
}

rabbithole_tls::thread_local! {
    static DEFER_TEARDOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static GRAVEYARD: std::cell::RefCell<Graveyard> = std::cell::RefCell::new(Graveyard::default());
}

/// From now on (on this thread) the heap of a large realm that is dropped
/// is not freed right away but parked, to be freed in slices by
/// [`teardown_step`] (the embedder must call it; heaps left at thread exit
/// are dropped with the thread). Everything else of the realm is dropped
/// as usual, only the objects (and what they own) wait.
pub fn defer_teardown(on: bool) {
    DEFER_TEARDOWN.with(|d| d.set(on));
}

/// A realm is being dropped: park its heap if deferral is on and it is big.
pub(crate) fn park(heap: &mut Heap) {
    if heap.len() < DEFER_MIN_SLOTS || !DEFER_TEARDOWN.try_with(|d| d.get()).unwrap_or(false) {
        return;
    }
    let corpse = std::mem::replace(heap, Heap::new());
    let _ = GRAVEYARD.try_with(|g| match g.try_borrow_mut() {
        Ok(mut g) => {
            g.stats.heaps += 1;
            g.stats.slots += corpse.len();
            g.heaps.push(corpse);
        }
        // Dropped from inside a teardown step: free it now.
        Err(_) => drop(corpse),
    });
}

/// Is deferral on for this thread (see [`defer_teardown`])?
pub fn teardown_deferred() -> bool {
    DEFER_TEARDOWN.try_with(|d| d.get()).unwrap_or(false)
}

/// Hand `p` to the graveyard to be freed in slices by [`teardown_step`]
/// (dropped at once when deferral is off or the graveyard is in use).
pub fn park_passive(p: Box<dyn Passive>) {
    if !teardown_deferred() {
        return;
    }
    let _ = GRAVEYARD.try_with(|g| match g.try_borrow_mut() {
        Ok(mut g) => g.passive.push(p),
        Err(_) => drop(p),
    });
}

/// Bytes of object-table capacity held by heaps parked for teardown on this
/// thread (not part of any realm's census), and how many heaps.
pub fn teardown_table_bytes() -> (usize, usize) {
    GRAVEYARD
        .try_with(|g| g.try_borrow().map_or((0, 0), |g| (g.heaps.iter().map(|h| h.objects.capacity() * SLOT_BYTES + h.marks.capacity()).sum(), g.heaps.len())))
        .unwrap_or((0, 0))
}

/// Is something waiting to be freed?
pub fn teardown_pending() -> bool {
    GRAVEYARD.try_with(|g| g.try_borrow().map_or(true, |g| !g.heaps.is_empty() || !g.passive.is_empty())).unwrap_or(false)
}

/// Free parked heaps until `deadline`; returns whether some work is left.
/// When the last heap is gone the statistics of the whole teardown are
/// available from [`take_teardown_stats`].
pub fn teardown_step(deadline: std::time::Instant) -> bool {
    let t0 = std::time::Instant::now();
    // The borrow is released while objects drop (their destructors may
    // drop realms, which park or free theirs).
    let heap = GRAVEYARD.try_with(|g| g.try_borrow_mut().ok().and_then(|mut g| g.heaps.pop())).ok().flatten();
    if let Some(mut heap) = heap {
        let more = heap.drain_step(deadline);
        if more {
            let _ = GRAVEYARD.try_with(|g| g.borrow_mut().heaps.push(std::mem::replace(&mut heap, Heap::new())));
        }
        drop(heap);
    } else if std::time::Instant::now() < deadline {
        let passive = GRAVEYARD.try_with(|g| g.try_borrow_mut().ok().and_then(|mut g| g.passive.pop())).ok().flatten();
        if let Some(mut p) = passive {
            if p.step(deadline) {
                let _ = GRAVEYARD.try_with(|g| g.borrow_mut().passive.push(p));
            }
        }
    }
    #[cfg(feature = "jit")]
    let mut left = crate::jit::release_deferred_code(Some(deadline));
    #[cfg(not(feature = "jit"))]
    let mut left = false;
    let _ = GRAVEYARD.try_with(|g| {
        let mut g = g.borrow_mut();
        let d = t0.elapsed();
        g.stats.slices += 1;
        g.stats.total += d;
        g.stats.max_slice = g.stats.max_slice.max(d);
        left |= !g.heaps.is_empty() || !g.passive.is_empty();
        if !left {
            g.finished = Some(std::mem::take(&mut g.stats));
        }
    });
    left
}

/// Free everything parked now.
pub fn teardown_finish() {
    while teardown_step(std::time::Instant::now() + std::time::Duration::from_secs(3600)) {}
}

/// The statistics of the last finished teardown, once (None: none finished
/// since the last call).
pub fn take_teardown_stats() -> Option<TeardownStats> {
    GRAVEYARD.try_with(|g| g.try_borrow_mut().ok().and_then(|mut g| g.finished.take())).ok().flatten()
}

#[cfg(test)]
mod object_layout_tests {
    use super::*;
    use crate::shape::PropertyMap;

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn object_slot_size() {
        assert_eq!(std::mem::size_of::<PropertyMap>(), 40);
        assert_eq!(std::mem::size_of::<Object>(), 80);
        assert_eq!(std::mem::size_of::<Option<Object>>(), 80);
    }

    #[test]
    fn object_flags_live_in_the_property_map() {
        let mut o = Object::new(None, ObjectKind::Ordinary);
        assert!(o.extensible() && !o.indexed() && !o.htmldda() && o.class_name().is_none());
        o.set_extensible(false);
        o.set_indexed(true);
        o.set_htmldda(true);
        o.set_class_name("Probe");
        assert!(!o.extensible() && o.indexed() && o.htmldda());
        assert_eq!(o.class_name(), Some("Probe"));
        // Switching to dictionary storage and back to other keys keeps them.
        o.props.use_dictionary_storage();
        assert!(o.props.is_dict() && !o.extensible() && o.indexed() && o.htmldda());
        let copy = o.props.clone();
        assert!(copy.is_dict() && !copy.extensible() && copy.class_tag() == o.props.class_tag());
        o.props.replace_keeping_flags(PropertyMap::new());
        assert!(!o.props.is_dict() && !o.extensible() && o.indexed() && o.htmldda());
        assert_eq!(o.class_name(), Some("Probe"));
    }
}

#[cfg(test)]
mod slot_tests {
    use super::*;

    fn plain(heap: &mut Heap) -> ObjectId {
        heap.alloc(Object::new(None, ObjectKind::Ordinary))
    }

    #[test]
    fn roots_can_wait_across_a_mutation_and_an_allocation() {
        let mut heap = Heap::new();
        let last = plain(&mut heap);
        let roots: Vec<_> = (0..TRACE_PART * 3).map(|_| plain(&mut heap)).collect();
        let tail = *roots.last().unwrap();
        heap.get_mut(tail).proto = Some(last);
        heap.start_snapshot(roots);
        assert!(!heap.mark_step(&mut GcBudget::units(1)));
        assert_eq!(heap.marks[tail.0 as usize], WHITE);
        heap.get_mut(tail).proto = None;
        let fresh = plain(&mut heap);
        heap.finish_cycle();
        assert!(heap.try_get(tail).is_some());
        assert!(heap.try_get(last).is_some());
        assert!(heap.try_get(fresh).is_some());
        heap.collect(&[tail]);
        assert!(heap.try_get(last).is_none());
        assert!(heap.try_get(fresh).is_none());
    }

    #[test]
    fn a_paused_array_stays_grey_until_the_pre_write_barrier() {
        let mut heap = Heap::new();
        let first = plain(&mut heap);
        let last = plain(&mut heap);
        let mut elements = vec![Value::Undefined; TRACE_PART * 4];
        elements[0] = Value::Object(first);
        *elements.last_mut().unwrap() = Value::Object(last);
        let array = heap.alloc(Object::new(None, ObjectKind::Array { length: elements.len() as u32, elements }));
        heap.start_cycle(&[array]);
        assert!(!heap.mark_step(&mut GcBudget::units(1)));
        assert_eq!(heap.tracing, Some((array.0, TRACE_PART)));
        assert_eq!(heap.marks[array.0 as usize], GREY);
        assert_eq!(heap.marks[last.0 as usize], WHITE);
        heap.get_mut(array).kind = ObjectKind::Ordinary;
        assert_eq!(heap.marks[array.0 as usize], BLACK);
        heap.finish_cycle();
        assert!(heap.try_get(first).is_some());
        assert!(heap.try_get(last).is_some());
        assert_eq!(heap.collect(&[array]), 2);
    }

    #[test]
    fn scan_resumes_across_dictionary_and_map_boundaries() {
        use crate::value::PropertyKey;
        let mut heap = Heap::new();
        let setter = plain(&mut heap);
        let key = plain(&mut heap);
        let target = plain(&mut heap);
        let mut entries = MapData::default();
        for i in 0..TRACE_PART * 2 {
            entries.set(Value::Number(i as f64), Value::Undefined);
        }
        entries.set(Value::Object(key), Value::Object(target));
        let mut o = Object::new(None, ObjectKind::Map(Box::new(entries)));
        for i in 0..TRACE_PART + 11 {
            o.props.insert(PropertyKey::from(format!("v{i}").as_str()), Property::data(Value::Undefined, ALL));
        }
        o.props.insert(PropertyKey::from("set"), Property::accessor(None, Some(Value::Object(setter)), ALL));
        let id = heap.alloc(o);
        heap.start_cycle(&[id]);
        for n in 1..=3 {
            assert!(!heap.mark_step(&mut GcBudget::units(1)));
            assert_eq!(heap.tracing, Some((id.0, TRACE_PART * n)));
        }
        heap.finish_cycle();
        for edge in [setter, key, target] {
            assert!(heap.try_get(edge).is_some());
        }
    }

    #[test]
    fn ephemeron_chain_wakes_across_parts_and_a_write_barrier() {
        let mut heap = Heap::new();
        let chain: Vec<_> = (0..WEAK_PART * 4).map(|_| plain(&mut heap)).collect();
        let mut entries = MapData::default();
        for pair in chain.windows(2) {
            entries.set(Value::Object(pair[0]), Value::Object(pair[1]));
        }
        let map = heap.alloc(Object::new(None, ObjectKind::WeakMap(Box::new(entries))));
        heap.start_cycle(&[map]);
        // Only the map, then the last part of the entries. Its white keys
        // are waiting. Turn one of them black without using the grey stack.
        assert!(!heap.mark_step(&mut GcBudget::units(1)));
        assert!(!heap.mark_step(&mut GcBudget::units(1)));
        let split = chain.len() - WEAK_PART;
        assert!(heap.ephemerons.contains_key(&chain[split].0));
        heap.barrier(chain[split]);
        while !heap.mark_step(&mut GcBudget::units(1)) {}
        while !heap.sweep_step(&mut GcBudget::units(1)) {}
        assert!(heap.try_get(chain[split - 1]).is_none());
        for &id in &chain[split..] {
            assert!(heap.try_get(id).is_some());
        }
        let ObjectKind::WeakMap(m) = &heap.get(map).kind else { unreachable!() };
        assert_eq!(m.iterators, 0);
        assert_eq!(m.size(), WEAK_PART - 1);
        assert_eq!(m.get(&Value::Object(chain[split])).and_then(|v| v.as_object()), Some(chain[split + 1]));
        // No chain can retain itself once the initial key is gone.
        assert_eq!(heap.collect(&[map]), WEAK_PART);
    }

    #[test]
    fn weak_walk_survives_deletion_rehash_and_addition_between_steps() {
        let mut heap = Heap::new();
        let keys: Vec<_> = (0..WEAK_PART * 4).map(|_| plain(&mut heap)).collect();
        let live = keys[1];
        let value = plain(&mut heap);
        let mut entries = MapData::default();
        for &key in &keys {
            entries.set(Value::Object(key), Value::Object(value));
        }
        let map = heap.alloc(Object::new(None, ObjectKind::WeakMap(Box::new(entries))));
        heap.start_cycle(&[live, map]);
        assert!(!heap.mark_step(&mut GcBudget::units(2)));
        assert!(!heap.mark_step(&mut GcBudget::units(1)));
        let added = plain(&mut heap);
        let ObjectKind::WeakMap(m) = &mut heap.get_mut(map).kind else { unreachable!() };
        assert_eq!(m.iterators, 1);
        for &id in &keys[2..] {
            m.delete(&Value::Object(id));
        }
        m.set(Value::Object(added), Value::Undefined);
        while !heap.mark_step(&mut GcBudget::units(1)) {}
        while heap.weak_walk.before.is_none() {
            assert!(!heap.sweep_step(&mut GcBudget::units(1)));
        }
        assert!(heap.upgrade_weak(keys[0]).is_none());
        let next = plain(&mut heap);
        let ObjectKind::WeakMap(m) = &mut heap.get_mut(map).kind else { unreachable!() };
        m.set(Value::Object(next), Value::Object(added));
        while !heap.sweep_step(&mut GcBudget::units(1)) {}
        let ObjectKind::WeakMap(m) = &heap.get(map).kind else { unreachable!() };
        assert_eq!(m.iterators, 0);
        assert_eq!(m.size(), 3);
        assert_eq!(m.get(&Value::Object(live)).and_then(|v| v.as_object()), Some(value));
        assert!(m.has(&Value::Object(added)));
        assert!(m.has(&Value::Object(next)));
        assert!(heap.try_get(value).is_some());
    }

    #[test]
    fn weak_set_sweep_is_interruptible_and_keeps_moved_keys_indexed() {
        let mut heap = Heap::new();
        let keys: Vec<_> = (0..WEAK_PART * 4).map(|_| plain(&mut heap)).collect();
        let mut entries = MapData::default();
        for &id in &keys {
            entries.set(Value::Object(id), Value::Object(id));
        }
        let set = heap.alloc(Object::new(None, ObjectKind::WeakSet(Box::new(entries))));
        let mut roots: Vec<_> = keys.iter().step_by(5).copied().collect();
        roots.push(set);
        heap.start_cycle(&roots);
        assert!(heap.mark_step(&mut GcBudget::unlimited()));
        assert!(!heap.sweep_step(&mut GcBudget::units(1)));
        let ObjectKind::WeakSet(m) = &heap.get(set).kind else { unreachable!() };
        assert_eq!(m.iterators, 1);
        assert!(m.size() > roots.len() && m.size() < keys.len());
        heap.finish_cycle();
        let ObjectKind::WeakSet(m) = &heap.get(set).kind else { unreachable!() };
        assert_eq!(m.iterators, 0);
        assert_eq!(m.size(), roots.len() - 1);
        for (i, &id) in keys.iter().enumerate() {
            assert_eq!(m.has(&Value::Object(id)), i % 5 == 0);
        }
    }

    #[test]
    fn large_dead_payload_yields_without_leaving_a_recoverable_slot() {
        use crate::value::PropertyKey;
        let mut heap = Heap::new();
        let size = DROP_PART * 4;
        let mut obj = Object::new(None, ObjectKind::Array {
            length: size as u32,
            elements: vec![Value::str("element"); size],
        });
        for i in 0..size {
            obj.props.insert(PropertyKey::from(format!("v{i}").as_str()), Property::data(Value::str("field"), ALL));
        }
        let dead = heap.alloc(obj);
        heap.start_cycle(&[]);
        assert!(heap.mark_step(&mut GcBudget::unlimited()));
        assert!(!heap.sweep_step(&mut GcBudget::units(1)));
        assert!(heap.dropping.is_some());
        assert_eq!(heap.live_objects(), 0);
        assert!(heap.upgrade_weak(dead).is_none());
        let next = plain(&mut heap);
        assert_ne!(next, dead);
        let mut steps = 0;
        while !heap.sweep_step(&mut GcBudget::units(1)) {
            steps += 1;
        }
        assert!(steps >= 5);
        assert!(heap.dropping.is_none());
        assert!(heap.try_get(next).is_some());
        assert_eq!(plain(&mut heap), dead);
    }

    #[test]
    fn merge_keeps_the_free_list_descending() {
        let mut heap = Heap::new();
        heap.free = [90, 70, 50, 10].into();
        heap.swept = [95, 80, 60, 5].into();
        assert!(heap.merge_step(&mut GcBudget::unlimited()));
        assert_eq!(heap.free.iter().copied().collect::<Vec<_>>(), vec![95, 90, 80, 70, 60, 50, 10, 5]);
        assert!(heap.swept.is_empty());
        heap.swept = [3, 2, 1].into();
        assert!(heap.merge_step(&mut GcBudget::unlimited()));
        assert_eq!(heap.free.iter().copied().collect::<Vec<_>>(), vec![95, 90, 80, 70, 60, 50, 10, 5, 3, 2, 1]);
    }

    #[test]
    fn allocation_during_sweep_and_merge_never_reuses_a_new_hole() {
        let mut heap = Heap::new();
        let ids: Vec<_> = (0..96).map(|_| plain(&mut heap)).collect();
        let odd: Vec<_> = ids.iter().skip(1).step_by(2).copied().collect();
        assert_eq!(heap.collect(&odd), 48);
        let generation = heap.collections;
        heap.start_cycle(&[ids[1]]);
        assert!(heap.mark_step(&mut GcBudget::unlimited()));
        assert!(!heap.sweep_step(&mut GcBudget::units(4)));
        assert!(heap.upgrade_weak(ids[1]).is_some());
        assert!(heap.upgrade_weak(ids[5]).is_none());
        // Two old holes behind the cursor, one ahead of it.
        assert_eq!([plain(&mut heap), plain(&mut heap), plain(&mut heap)], [ids[0], ids[2], ids[4]]);
        assert!(!heap.sweep_step(&mut GcBudget::units(92)));
        assert!(!heap.sweep_step(&mut GcBudget::units(1)));
        assert!(heap.merged > 0);
        assert_eq!(heap.live_objects(), 4);
        assert_eq!(heap.collections, generation);
        assert_eq!(plain(&mut heap), ids[6]);
        assert_eq!(heap.finish_cycle(), 47);
        assert_eq!(heap.live_objects(), 5);
        assert_ne!(heap.collections, generation);
        assert_eq!(plain(&mut heap), ids[3]);
        assert_eq!(heap.collect(&[]), 6);
        for id in ids {
            assert_eq!(plain(&mut heap), id);
        }
    }

    #[test]
    fn an_interrupted_trim_can_span_another_cycle() {
        let mut heap = Heap::new();
        let ids: Vec<_> = (0..96).map(|_| plain(&mut heap)).collect();
        heap.collect(&[ids[0]]);
        assert!(!heap.trim_step(true, &mut GcBudget::units(1)));
        assert!(heap.trim_pending() && heap.len() < ids.len() && heap.len() > 2);
        let fresh = plain(&mut heap);
        assert_eq!(fresh, ids[1]);
        heap.collect(&[fresh]);
        while !heap.trim_step(true, &mut GcBudget::units(1)) {}
        assert_eq!(heap.len(), 2);
        assert_eq!(plain(&mut heap), ids[0]);
        assert!(!heap.trim_pending());
        assert_eq!(heap.collect(&[]), 2);
    }

    /// After a cycle the lowest free slots are reused first, the table's
    /// tail empties and can be trimmed without moving a live object.
    #[test]
    fn low_slots_first_then_trim_the_tail() {
        let mut heap = Heap::new();
        let ids: Vec<ObjectId> = (0..10_000).map(|_| plain(&mut heap)).collect();
        // Keep every 10th object among the first 1000 and nothing above.
        let keep: Vec<ObjectId> = ids.iter().copied().take(1000).filter(|i| i.0 % 10 == 0).collect();
        heap.collect(&keep);
        assert_eq!(heap.live_count, keep.len());
        // New objects take the lowest free slots.
        let a = plain(&mut heap);
        let b = plain(&mut heap);
        assert_eq!((a.0, b.0), (1, 2));
        let live_top = heap.objects.iter().rposition(|o| o.is_some()).unwrap();
        let released = heap.trim_slots();
        assert_eq!(heap.len(), live_top + 1);
        assert!(heap.objects.capacity() <= (live_top + 1) * 3 / 2 + 1, "{} slots, capacity {}", heap.len(), heap.objects.capacity());
        assert!(released > 0);
        assert!(heap.free.iter().all(|&i| (i as usize) < heap.len()));
        assert!(heap.free.iter().zip(heap.free.iter().skip(1)).all(|(a, b)| a > b));
        // The survivors are where they were, and allocation still works.
        for k in &keep {
            assert!(heap.objects[k.0 as usize].is_some());
        }
        let c = plain(&mut heap);
        assert_eq!(c.0, 3);
        heap.collect(&keep.iter().copied().chain([a, b, c]).collect::<Vec<_>>());
        assert_eq!(heap.live_count, keep.len() + 3);
    }

    /// A trim asked for during a cycle is remembered and done afterwards;
    /// it really gives the capacity back.
    #[test]
    fn refused_trim_is_retried_and_releases_capacity() {
        let mut heap = Heap::new();
        let ids: Vec<ObjectId> = (0..200_000).map(|_| plain(&mut heap)).collect();
        let keep: Vec<ObjectId> = ids[..1000].to_vec();
        heap.start_cycle(&keep);
        assert_ne!(heap.phase(), GcPhase::Idle);
        heap.shrink_slots();
        assert!(heap.trim_pending());
        assert_eq!(heap.trim_slots(), 0);
        heap.finish_cycle();
        assert!(heap.trim_pending());
        let before = heap.slot_capacity();
        heap.trim_slots();
        assert!(!heap.trim_pending());
        let n = heap.len();
        assert!(heap.slot_capacity() < before / 10, "{} of {before}", heap.slot_capacity());
        assert!(heap.slot_capacity() <= n + n / 4 + 8, "capacity {} for {n} slots", heap.slot_capacity());
        assert!(heap.marks.capacity() <= n + n / 4 + 8);
    }

    /// The table grows by half (not double) and never by more than the cap
    /// per step; the marks follow the table's length without doubling.
    #[test]
    fn table_grows_by_half() {
        assert_eq!(grow_step(0, 80), 1024);
        assert_eq!(grow_step(10_000, 80), 5_000);
        assert_eq!(grow_step(100_000_000, 80), MAX_GROW_BYTES / 80);
        let mut heap = Heap::new();
        let ids: Vec<ObjectId> = (0..100_000).map(|_| plain(&mut heap)).collect();
        let cap = heap.objects.capacity();
        assert!(cap >= 100_000 && cap < 100_000 * 3 / 2 + 2048, "capacity {cap}");
        heap.collect(&ids);
        heap.start_cycle(&ids);
        assert!(heap.marks.capacity() <= heap.objects.len() + heap.objects.len() / 8, "marks capacity {}", heap.marks.capacity());
    }

    /// The size of a table slot is what the memory report multiplies by the
    /// table length: keep it from growing unnoticed.
    #[test]
    fn object_slot_size_does_not_grow() {
        use std::mem::size_of;
        eprintln!(
            "Object={} Option<Object>={} PropertyMap={} ObjectKind={} Property={} Value={}",
            size_of::<Object>(),
            size_of::<Option<Object>>(),
            size_of::<crate::shape::PropertyMap>(),
            size_of::<ObjectKind>(),
            size_of::<Property>(),
            size_of::<Value>()
        );
        assert!(size_of::<Option<Object>>() <= 96);
    }
}
