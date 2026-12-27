//! Idle-time heap compaction: runs only as the tail of a requested idle
//! collection (see `Realm::request_idle_gc` / `Realm::gc_idle`), never in
//! the slices the allocator paces, so running programs never pay for it.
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
/// Elements of one array, or entries of one map, between two looks at the budget.
const PART: usize = 2048;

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

/// State of a pass in progress (kept by the realm between slices).
pub struct Compactor {
    cursor: usize,
    /// Elements (or entries) already walked of the object at `cursor`, when a slice ended inside
    /// it. The program may have changed it since, or another object may have its slot: what is
    /// skipped then stays as it is.
    inside: usize,
    /// Also flush cold code (only when no frame runs at any slice).
    pub flush: bool,
    table: HashMap<u64, JsStr, FxBuild>,
    pub stats: CompactStats,
}

impl Default for Compactor {
    fn default() -> Self {
        Compactor::new()
    }
}

impl Compactor {
    /// Drop the table of canonical strings (the walk's position stays).
    pub(crate) fn forget_strings(&mut self) {
        if !self.table.is_empty() {
            self.table = HashMap::default();
        }
    }
    pub fn new() -> Compactor {
        Compactor { cursor: 0, inside: 0, flush: false, table: HashMap::default(), stats: CompactStats::default() }
    }
}

/// The key of a text of `len` units in the table. Its low bits choose the place there, so they
/// come from the hash (whose lowest bit is always set): with the length in them, all the texts of
/// a length had one place, and an array of 70,000 of them took a third of a second.
fn table_key(hash: u32, len: usize) -> u64 {
    (len as u64) << 31 | (hash >> 1) as u64
}

/// The part of `len` elements to walk from `from` on, and whether it is the last one.
fn part(from: usize, len: usize) -> (std::ops::Range<usize>, bool) {
    let from = from.min(len);
    let to = len.min(from + PART);
    (from..to, to == len)
}

/// Make `v`, when it is a short flat string, the shared instance of its text.
fn share(table: &mut HashMap<u64, JsStr, FxBuild>, stats: &mut CompactStats, v: &mut Value) {
    let s = match v.v() {
        V::String(s) if s.len() <= MAX_DEDUP_UNITS => s.clone(),
        _ => return,
    };
    // Ropes that were not read yet are left alone (not flattened here).
    let Some(units) = s.census_units() else { return };
    let key = table_key(s.hash32(), units.len());
    if let Some(canon) = table.get_mut(&key) {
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
    } else if table.len() < MAX_TABLE {
        table.insert(key, s);
    }
}

impl Heap {
    /// Compact objects from the cursor on until the budget is spent;
    /// returns whether the whole table was walked.
    pub(crate) fn compact_step(&mut self, c: &mut Compactor, budget: &mut GcBudget) -> bool {
        if budget.exhausted() {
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
        let now = self.gc_cycles;
        while c.cursor < self.objects.len() {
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
            let mut work = 1;
            // Where to go on in this object, if there is more of it than one part.
            let mut rest = None;
            if from == 0 {
                stats.objects += 1;
                work += o.props.len() / 8;
                o.props.compact_values(&mut |v| share(table, stats, v));
                stats.props_bytes += o.props.trim_values();
            }
            match &mut o.kind {
                ObjectKind::Array { elements, .. } => {
                    let (range, last) = part(from, elements.len());
                    work += range.len() / 8;
                    if !last {
                        rest = Some(range.end);
                    }
                    for v in &mut elements[range] {
                        share(table, stats, v);
                    }
                    let (len, cap) = (elements.len(), elements.capacity());
                    if last && cap > len + len / 2 && cap - len >= 4 {
                        elements.shrink_to_fit();
                        stats.array_bytes += (cap - elements.capacity()) * std::mem::size_of::<Value>();
                    }
                }
                ObjectKind::Function(cl) => {
                    if *flush && flush_closure(cl, FlushRule::idle(now)) {
                        stats.code_flushed += 1;
                        // Call-site caches point at the code just let go.
                        *flushed = true;
                    }
                }
                ObjectKind::Scope(s) => {
                    work += s.slots.len() / 8;
                    for v in s.slots.iter_mut() {
                        share(table, stats, v);
                    }
                }
                ObjectKind::Map(m) | ObjectKind::Set(m) => {
                    let (range, last) = part(from, m.entries.len());
                    work += range.len() / 4;
                    if !last {
                        rest = Some(range.end);
                    }
                    for (k, v) in m.entries[range].iter_mut().flatten() {
                        share(table, stats, k);
                        share(table, stats, v);
                    }
                }
                _ => {}
            }
            if let Some(at) = rest {
                (c.cursor, c.inside) = (i, at);
            }
            if budget.spend(work) {
                return false;
            }
        }
        c.stats.table_entries = c.table.len();
        true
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
