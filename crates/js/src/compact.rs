//! Heap compaction runs between tasks, with no script frame or native
//! holding a pointer into a buffer. A pass follows a requested idle cycle
//! or a paced collection of a large heap.
//!
//! A cursor walks the object table in time-boxed slices and, for each live
//! object,
//!
//! * replaces strings stored as values (property values, array elements,
//!   scope slots, Map/Set entries) by the first equal string seen, so that
//!   the many short equal strings built by concatenation share one
//!   allocation (property keys are never touched);
//! * gives back the unused room of property vectors and array element
//!   vectors.
//!
//! No collection is in progress while it runs (the sweep has finished) but
//! the program runs between slices: objects may be created, changed or
//! freed in between, so the cursor only walks the table by index and
//! tolerates empty slots and a table that grew or shrank.
//!
//! Replacing a stored string by an equal one is unobservable: strings have
//! no identity in JavaScript, every comparison, hash and map lookup of the
//! engine goes by contents (`JsStr: PartialEq` compares units after the
//! handle bits), and identity (`bits()` / `ptr_eq`) is used only as a fast
//! path for property keys and inline-cache keys, which are not touched here.
//! The same walk also flushes cold compiled code (see [`flush_closure`]).
//!
//! An interned string (the thread's unique instance of its text) is never
//! replaced, and is preferred as the canonical instance of its text.

use super::*;
use crate::value::FxBuild;
use std::collections::HashMap;

/// Longest string (in code units) considered for sharing.
const MAX_DEDUP_UNITS: usize = 256;
/// Most distinct strings the table remembers (bounds the pass's memory).
const MAX_TABLE: usize = 1 << 21;
/// Backing slots of a single object between clock checks.
const PART: usize = 128;

/// What a compaction pass achieved.
#[derive(Debug, Default, Clone, Copy)]
pub struct CompactStats {
    /// Objects visited.
    pub objects: usize,
    /// Stored strings replaced by an equal shared one.
    pub strings_shared: usize,
    /// Distinct strings remembered at the end.
    pub table_entries: usize,
    /// Bytes released from property vectors.
    pub props_bytes: usize,
    /// Bytes released from array element vectors.
    pub array_bytes: usize,
    /// Closures put back on their lazy function (cold code flushed).
    pub code_flushed: usize,
}

/// Compiled code that did not start for this many full collections is cold.
pub const FLUSH_AGE: u32 = 2;

/// Whether cold code is flushed (`RH_NO_FLUSH` turns it off).
pub fn flush_enabled() -> bool {
    rabbithole_tls::thread_local!(static ON: bool = std::env::var_os("RH_NO_FLUSH").is_none());
    ON.with(|o| *o)
}

/// Whether cold code is flushed at every collection whatever its age
/// (`RH_FLUSH_STRESS`, for tests): see [`Realm::flush_stress`].
pub fn flush_stress_enabled() -> bool {
    rabbithole_tls::thread_local!(static ON: bool = std::env::var_os("RH_FLUSH_STRESS").is_some());
    ON.with(|o| *o)
}

/// What decides whether a closure's code goes back to its lazy function.
#[derive(Clone, Copy)]
pub(crate) struct FlushRule<'a> {
    /// `Heap::gc_cycles` now.
    pub now: u32,
    /// Collections the code must not have started for.
    pub min_age: u32,
    /// Also flush code that has native code (the age cannot be trusted for
    /// it: inline native calls do not stamp it; stress mode only).
    pub native: bool,
    /// Code that frames run right now (never flushed).
    pub running: &'a [usize],
}

impl<'a> FlushRule<'a> {
    pub(crate) fn idle(now: u32) -> FlushRule<'static> {
        FlushRule { now, min_age: FLUSH_AGE, native: false, running: &[] }
    }
}

/// Whether `code`, which closures run, can go back to its lazy function:
/// compiled from one, not run for `min_age` collections, with nothing
/// that outlives a recompilation (generator and async frames suspended
/// anywhere point into their closure's code; template objects are keyed by
/// the code; native code can run without the interpreter noticing).
pub(crate) fn code_is_cold(code: &FunctionCode, rule: FlushRule) -> bool {
    code.lazy.is_none()
        && code.origin.get().is_some()
        && !code.flags.is_generator
        && !code.flags.is_async
        && code.templates.is_empty()
        && code.eval_sites.is_empty()
        && (rule.native || !code.has_native_code())
        && rule.now.wrapping_sub(code.last_run.get()) >= rule.min_age
        && !rule.running.contains(&(code as *const FunctionCode as usize))
}

/// Put closure `cl` back on its lazy function when its code is cold: the
/// next call compiles it again, and the bytecode (with its caches) is freed
/// once no closure keeps it. Only valid when no frame runs the code (the
/// idle collector and explicit trims run with none; stress mode passes the
/// code of its frames) and followed by a bump of `Heap::collections`
/// (call-site caches point at the code).
pub(crate) fn flush_closure(cl: &mut Closure, rule: FlushRule) -> bool {
    if !code_is_cold(&cl.code, rule) {
        return false;
    }
    let Some(origin) = cl.code.origin.get().cloned() else { return false };
    cl.code = origin;
    true
}

impl Heap {
    /// Flush the cold code of every closure (see [`flush_closure`]); returns
    /// how many closures went back to their lazy function. No frame may be
    /// running.
    pub fn flush_cold_code(&mut self) -> usize {
        self.flush_with(FlushRule::idle(self.gc_cycles))
    }

    pub(crate) fn flush_with(&mut self, rule: FlushRule) -> usize {
        let mut n = 0;
        for o in self.objects.iter_mut().flatten() {
            if let ObjectKind::Function(cl) = &mut o.kind {
                if flush_closure(cl, rule) {
                    n += 1;
                }
            }
        }
        if n > 0 {
            self.collections = self.collections.saturating_add(1);
        }
        n
    }
}

/// Keep hash-table growth and destruction local to a small shard. The
/// high bits pick the shard and the low bits still spread equal-length
/// texts over its buckets. No shard can grow to the size of the heap.
const SHARD_BITS: usize = 12;
const SHARDS: usize = 1 << SHARD_BITS;

#[derive(Default)]
struct Strings {
    shards: Vec<HashMap<u64, JsStr, FxBuild>>,
    entries: usize,
}

impl Strings {
    fn release(&mut self, budget: &mut GcBudget) -> bool {
        if budget.exhausted() {
            return false;
        }
        while let Some(shard) = self.shards.pop() {
            let n = shard.len();
            self.entries -= n;
            drop(shard);
            if budget.spend(1 + n / 4) || (n >= PART && budget.exhausted()) {
                return false;
            }
        }
        true
    }
}

impl Passive for Strings {
    fn step(&mut self, deadline: std::time::Instant) -> bool {
        !self.release(&mut GcBudget::until(deadline))
    }
}

/// State of a pass in progress (kept by the realm between slices).
pub struct Compactor {
    cursor: usize,
    /// Snapshot bounds keep the pass finite when the program appends to
    /// the heap or an array faster than the collector visits it.
    end: Option<usize>,
    inside: usize,
    inside_end: usize,
    /// Also flush cold code (only when no frame runs at any slice).
    pub flush: bool,
    table: Strings,
    forgetting: bool,
    finishing: bool,
    pub stats: CompactStats,
}

impl Default for Compactor {
    fn default() -> Self {
        Compactor::new()
    }
}

impl Drop for Compactor {
    fn drop(&mut self) {
        // Navigation can interrupt a pass before its normal release.
        if self.table.entries > PART && teardown_deferred() {
            park_passive(Box::new(std::mem::take(&mut self.table)));
        }
    }
}

impl Compactor {
    /// A collection interrupted the walk. The strings are strong handles.
    /// Release them under the next compaction budget before using the table.
    pub(crate) fn forget_strings(&mut self) {
        self.forgetting = !self.table.shards.is_empty();
    }

    pub(crate) fn restart(&mut self, flush: bool) {
        self.forget_strings();
        self.finishing = false;
        self.flush = flush;
        self.cursor = 0;
        self.end = None;
        self.inside = 0;
        self.inside_end = 0;
        self.stats = CompactStats::default();
    }

    pub fn new() -> Compactor {
        Compactor {
            cursor: 0,
            end: None,
            inside: 0,
            inside_end: 0,
            flush: false,
            table: Strings::default(),
            forgetting: false,
            finishing: false,
            stats: CompactStats::default(),
        }
    }
}

/// The key of a text of `len` units in the table. Its low bits choose the place there, so they
/// come from the hash (whose lowest bit is always set): with the length in them, all the texts of
/// a length had one place, and an array of 70,000 of them took a third of a second.
fn table_key(hash: u32, len: usize) -> u64 {
    (len as u64) << 31 | (hash >> 1) as u64
}

/// Make `v`, when it is a short flat string, the shared instance of its text.
fn share(table: &mut Strings, stats: &mut CompactStats, v: &mut Value) {
    let s = match v.v() {
        V::String(s) if s.len() <= MAX_DEDUP_UNITS => s.clone(),
        _ => return,
    };
    // Ropes that were not read yet are left alone (not flattened here).
    let Some(units) = s.census_units() else { return };
    let hash = s.hash32();
    let key = table_key(hash, units.len());
    if table.shards.is_empty() {
        table.shards.resize_with(SHARDS, HashMap::default);
    }
    let shard = &mut table.shards[(hash >> (32 - SHARD_BITS)) as usize];
    if let Some(canon) = shard.get_mut(&key) {
        if canon.bits() == s.bits() {
            return;
        }
        // Same hash and length but other contents: keep the first one.
        if canon.census_units() != Some(units) {
            return;
        }
        if s.is_interned() {
            if !canon.is_interned() {
                *canon = s;
            }
        } else {
            *v = Value::String(canon.clone());
            stats.strings_shared += 1;
        }
    } else if shard.len() < MAX_TABLE / SHARDS {
        shard.insert(key, s);
        table.entries += 1;
    }
}

impl Heap {
    /// Compact objects from the cursor on until the budget is spent;
    /// returns whether the whole table was walked.
    pub(crate) fn compact_step(&mut self, c: &mut Compactor, budget: &mut GcBudget) -> bool {
        if self.phase != GcPhase::Idle || budget.exhausted() {
            return false;
        }
        let mut flushed = false;
        let done = self.compact_walk(c, budget, &mut flushed);
        if flushed {
            self.collections = self.collections.saturating_add(1);
        }
        done
    }

    fn compact_walk(&mut self, c: &mut Compactor, budget: &mut GcBudget, flushed: &mut bool) -> bool {
        if c.finishing {
            return c.table.release(budget);
        }
        if c.forgetting {
            if !c.table.release(budget) {
                return false;
            }
            c.forgetting = false;
        }
        let now = self.gc_cycles;
        let end = (*c.end.get_or_insert(self.objects.len())).min(self.objects.len());
        while c.cursor < end {
            let i = c.cursor;
            c.cursor += 1;
            let from = std::mem::take(&mut c.inside);
            let Some(o) = self.objects[i].as_mut() else {
                if budget.spend(1) {
                    return false;
                }
                continue;
            };
            let Compactor { table, stats, flush, .. } = c;
            let props = o.props.value_slots();
            if from == 0 {
                stats.objects += 1;
                c.inside_end = props + match &o.kind {
                    ObjectKind::Array { elements, .. } => elements.len(),
                    ObjectKind::Scope(s) => s.slots.len(),
                    ObjectKind::Map(m) | ObjectKind::Set(m) => m.entries.len(),
                    _ => 0,
                };
            }
            // Only indices cross a yield. A changed or recycled object
            // may get less sharing, but every range uses its current size.
            let mut part = TraceWindow::new(from, PART.min(c.inside_end.saturating_sub(from)));
            let range = part.take(props);
            let mut work = 1 + range.len() / 4;
            if !range.is_empty() {
                o.props.compact_values(range, &mut |v| share(table, stats, v));
            }
            if from == 0 {
                stats.props_bytes += o.props.trim_values();
            }
            let at_end = from + PART >= c.inside_end;
            match &mut o.kind {
                ObjectKind::Array { elements, .. } => {
                    let range = part.take(elements.len());
                    work += range.len() / 4;
                    for v in &mut elements[range] {
                        share(table, stats, v);
                    }
                    let (len, cap) = (elements.len(), elements.capacity());
                    if (at_end || !part.more) && cap > len + len / 2 && cap - len >= 4 {
                        elements.shrink_to_fit();
                        stats.array_bytes += (cap - elements.capacity()) * std::mem::size_of::<Value>();
                    }
                }
                ObjectKind::Function(cl) => {
                    if *flush && (at_end || !part.more) && flush_closure(cl, FlushRule::idle(now)) {
                        stats.code_flushed += 1;
                        // Invalidate call-site caches even when this slice yields.
                        *flushed = true;
                    }
                }
                ObjectKind::Scope(s) => {
                    let range = part.take(s.slots.len());
                    work += range.len() / 4;
                    for v in &mut s.slots[range] {
                        share(table, stats, v);
                    }
                }
                ObjectKind::Map(m) | ObjectKind::Set(m) => {
                    let range = part.take(m.entries.len());
                    work += range.len() / 2;
                    for (k, v) in m.entries[range].iter_mut().flatten() {
                        share(table, stats, k);
                        share(table, stats, v);
                    }
                }
                _ => {}
            }
            if part.more && !at_end {
                (c.cursor, c.inside) = (i, from + PART);
            }
            if budget.spend(work) || (work >= PART / 4 && budget.exhausted()) {
                return false;
            }
        }
        c.stats.table_entries = c.table.entries;
        c.finishing = true;
        c.table.release(budget)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::BuildHasher;

    /// Texts of the same length have places of their own in the table.
    #[test]
    fn texts_of_one_length_are_spread_over_the_table() {
        let places: std::collections::HashSet<u64> = (0..20_000u32)
            .map(|i| JsStr::from(format!("id-{i:08}").as_str()))
            .map(|s| FxBuild::default().hash_one(table_key(s.hash32(), s.len())) & 0xffff)
            .collect();
        // (20,000 at random in 65,536 places: 17,200 different ones.)
        assert!(places.len() > 10_000, "{} places", places.len());
    }

    /// Slices that ended inside an object, and what the pass did.
    fn walk(realm: &mut crate::Realm, units: usize, between: &mut dyn FnMut(&mut crate::Realm, usize)) -> (usize, CompactStats) {
        // The script that built the test data may have yielded mid-cycle.
        if realm.gc_in_progress() {
            realm.gc();
        }
        let mut c = Compactor::new();
        let (mut slices, mut inside) = (0, 0);
        while !realm.heap.compact_step(&mut c, &mut GcBudget::units(units)) {
            slices += 1;
            inside += (c.inside > 0) as usize;
            between(realm, slices);
        }
        (inside, c.stats)
    }

    const MAKE: &str = "var list = [], map = new Map(); for (var i = 0; i < 50000; i++) { list.push('value ' + (i % 25000)); map.set(i, 'entry ' + (i % 10000)); }\
        for (var i = 0; i < 50000; i++) { list[i].charCodeAt(0); map.get(i).charCodeAt(0); }";
    const RIGHT: &str = "var bad = 0; for (var i = 0; i < 50000; i++) { if (list[i] !== 'value ' + (i % 25000)) bad++; if (map.get(i) !== 'entry ' + (i % 10000)) bad++; } bad";

    #[test]
    fn one_cursor_covers_dictionary_slots_and_scope_values() {
        use crate::value::PropertyKey;
        let mut heap = Heap::new();
        let n = 3 * PART + 9;
        let slots = (0..n).map(|_| Value::str("repeat")).collect();
        let mut o = Object::new(None, ObjectKind::Scope(ScopeBox::from_values(slots, None, None)));
        for i in 0..n {
            o.props.insert(PropertyKey::from(format!("v{i}").as_str()), Property::data(Value::str("repeat"), ALL));
        }
        heap.alloc(o);
        let mut c = Compactor::new();
        for part in 1..=6 {
            assert!(!heap.compact_step(&mut c, &mut GcBudget::units(1)));
            assert_eq!(c.inside, part * PART);
        }
        assert!(heap.compact_step(&mut c, &mut GcBudget::unlimited()));
        assert_eq!(c.stats.objects, 1);
        assert_eq!(c.stats.strings_shared, 2 * n - 1);
        assert_eq!(c.stats.table_entries, 1);
        assert!(c.table.shards.is_empty());
    }

    #[test]
    fn a_pass_can_finish_while_the_array_and_heap_keep_growing() {
        let mut heap = Heap::new();
        let n = PART * 3;
        let a = heap.alloc(Object::new(None, ObjectKind::Array { length: n as u32, elements: vec![Value::Undefined; n] }));
        let mut c = Compactor::new();
        let mut steps = 0;
        while !heap.compact_step(&mut c, &mut GcBudget::units(1)) {
            steps += 1;
            assert!(steps <= 4);
            let ObjectKind::Array { elements, length } = &mut heap.get_mut(a).kind else { unreachable!() };
            elements.resize(elements.len() + PART * 2, Value::Undefined);
            *length = elements.len() as u32;
            heap.alloc(Object::new(None, ObjectKind::Ordinary));
        }
        assert_eq!(c.stats.objects, 1);
    }

    #[test]
    fn canonical_strings_are_released_in_steps_after_interruption_and_completion() {
        let mut heap = Heap::new();
        let elements: Vec<_> = (0..PART * 4).map(|i| Value::str(&format!("item-{i}"))).collect();
        let id = heap.alloc(Object::new(None, ObjectKind::Array { length: elements.len() as u32, elements }));
        let mut c = Compactor::new();
        assert!(!heap.compact_step(&mut c, &mut GcBudget::units(1)));
        assert_eq!(c.inside, PART);
        let entries = c.table.entries;
        assert!(entries > 0);
        c.forget_strings();
        heap.collect(&[id]);
        assert_eq!(c.table.entries, entries);
        assert!(!heap.compact_step(&mut c, &mut GcBudget::units(1)));
        assert_eq!(c.inside, PART);
        assert!(!c.table.shards.is_empty() && c.table.shards.len() < SHARDS);
        while !c.finishing {
            assert!(!heap.compact_step(&mut c, &mut GcBudget::units(64)));
        }
        assert!(c.stats.table_entries > 0);
        assert!(!c.table.shards.is_empty());
        assert!(heap.compact_step(&mut c, &mut GcBudget::unlimited()));
        assert!(c.table.shards.is_empty());
    }

    /// A slice ends inside a large array or map, and the next one goes on there.
    #[test]
    fn a_large_object_is_walked_in_parts() {
        let mut realm = crate::Realm::new();
        realm.eval(MAKE, "make").unwrap();
        let (inside, stats) = walk(&mut realm, 1, &mut |_, _| {});
        assert!(inside >= 2 * (50_000 / PART), "{inside} slices ended inside an object");
        assert!(inside >= 40, "a part is too large for a short slice: {inside}");
        assert!(stats.strings_shared >= 25_000 + 40_000, "{stats:?}");
        let v = realm.eval(RIGHT, "right").unwrap();
        assert_eq!(realm.to_string(v).unwrap().to_rust_string(), "0");
    }

    /// The program changes the array between the slices that walk it, or drops it.
    #[test]
    fn a_large_object_changes_while_it_is_walked() {
        for change in ["list.length = 10", "list.length = 0; list = null; map = null", "for (var i = 0; i < 9000; i++) list.push('more ' + i)", "list.splice(0, 30000)", "map.clear()"] {
            let mut realm = crate::Realm::new();
            realm.eval(MAKE, "make").unwrap();
            let mut left = 6;
            walk(&mut realm, 1, &mut |realm, slices| {
                if slices % 9 == 0 && left > 0 {
                    left -= 1;
                    realm.eval(&format!("try {{ {change} }} catch (e) {{}} 0"), "change").unwrap();
                    realm.gc();
                }
            });
            let v = realm.eval("(list || []).every(function (s) { return typeof s == 'string' && / [0-9]+$/.test(s) })", "check").unwrap();
            assert_eq!(realm.to_string(v).unwrap().to_rust_string(), "true", "{change}");
        }
    }
}
