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
//! An interned string (the thread's unique instance of its text) is never
//! replaced, and is preferred as the canonical instance of its text.

use super::*;
use crate::value::FxBuild;
use std::collections::HashMap;

/// Longest string (in code units) considered for sharing.
const MAX_DEDUP_UNITS: usize = 256;
/// Most distinct strings the table remembers (bounds the pass's memory).
const MAX_TABLE: usize = 1 << 21;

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
}

/// State of a pass in progress (kept by the realm between slices).
pub struct Compactor {
    cursor: usize,
    table: HashMap<u64, JsStr, FxBuild>,
    pub stats: CompactStats,
}

impl Default for Compactor {
    fn default() -> Self {
        Compactor::new()
    }
}

impl Compactor {
    pub fn new() -> Compactor {
        Compactor { cursor: 0, table: HashMap::default(), stats: CompactStats::default() }
    }
}

/// Make `v`, when it is a short flat string, the shared instance of its text.
fn share(table: &mut HashMap<u64, JsStr, FxBuild>, stats: &mut CompactStats, v: &mut Value) {
    let s = match v.v() {
        V::String(s) if s.len() <= MAX_DEDUP_UNITS => s.clone(),
        _ => return,
    };
    // Ropes that were not read yet are left alone (not flattened here).
    let Some(units) = s.census_units() else { return };
    let key = ((s.hash32() as u64) << 32) | units.len() as u64;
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
        while c.cursor < self.objects.len() {
            let i = c.cursor;
            c.cursor += 1;
            let Some(o) = self.objects[i].as_mut() else {
                if budget.spend(1) {
                    return false;
                }
                continue;
            };
            let Compactor { table, stats, .. } = c;
            stats.objects += 1;
            let mut work = 1 + o.props.len() / 8;
            o.props.compact_values(&mut |v| share(table, stats, v));
            stats.props_bytes += o.props.trim_values();
            match &mut o.kind {
                ObjectKind::Array { elements, .. } => {
                    work += elements.len() / 8;
                    for v in elements.iter_mut() {
                        share(table, stats, v);
                    }
                    let (len, cap) = (elements.len(), elements.capacity());
                    if cap > len + len / 2 && cap - len >= 4 {
                        elements.shrink_to_fit();
                        stats.array_bytes += (cap - elements.capacity()) * std::mem::size_of::<Value>();
                    }
                }
                ObjectKind::Scope(s) => {
                    work += s.slots.len() / 8;
                    for v in s.slots.iter_mut() {
                        share(table, stats, v);
                    }
                }
                ObjectKind::Map(m) | ObjectKind::Set(m) => {
                    work += m.entries.len() / 4;
                    for (k, v) in m.entries.iter_mut().flatten() {
                        share(table, stats, k);
                        share(table, stats, v);
                    }
                }
                _ => {}
            }
            if budget.spend(work) {
                return false;
            }
        }
        c.stats.table_entries = c.table.len();
        true
    }
}
