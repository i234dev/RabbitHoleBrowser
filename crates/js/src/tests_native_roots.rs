//! What native code holds in locals, saved registers and short lists stays alive while script runs:
//! a cycle that starts with something running takes its roots from the native stack as well, one
//! that starts with nothing running does not.

use crate::heap::GcPhase;
use crate::realm::{Realm, GC_STRESS_FULL, GC_STRESS_INCREMENTAL};
use crate::value::{ObjectId, PropertyKey, Value};
use std::hint::black_box;

const JUNK: &str = "function junk() { var j = []; for (var q = 0; q < 200; q++) j.push({ q: q, a: [q] }); return j.length; }";

fn realm(stress: u8, scan: bool, jit: Option<u32>) -> Realm {
    let mut realm = Realm::new();
    realm.gcx.stress = stress;
    realm.gcx.scan = scan;
    #[cfg(feature = "gc-detector")]
    if !scan {
        // (What is lost here is lost on purpose: not for the reports of the test mode.)
        realm.heap.set_quarantine(None);
    }
    #[cfg(feature = "jit")]
    match jit {
        Some(t) => realm.set_jit(true, t),
        None => realm.set_jit(false, 0),
    }
    #[cfg(not(feature = "jit"))]
    let _ = jit;
    realm.eval(JUNK, "native_roots.js").unwrap();
    // (The environment may have had a cycle start while the realm was made, and another owed.)
    realm.gc();
    realm
}

fn make(realm: &mut Realm, n: u32) -> ObjectId {
    realm.eval(&format!("({{ n: {n}, w: ['w' + {n}] }})"), "native_roots.js").unwrap().as_object().unwrap()
}

/// `id` is still the object `make` made with `n`.
fn is(realm: &Realm, id: ObjectId, n: u32) -> bool {
    realm.heap.try_get_cached(id).and_then(|o| o.props.get(&PropertyKey::str("n"))).is_some_and(|p| p.value.as_number() == Some(n as f64))
}

/// Script that collects, called from some frames further down.
#[inline(never)]
fn collect_below(realm: &mut Realm, depth: usize) -> usize {
    let pad = black_box([depth; 24]);
    if depth > 0 {
        return collect_below(realm, depth - 1) + black_box(pad[depth % 24]) - depth;
    }
    let cycles = realm.heap.gc_cycles;
    for _ in 0..4 {
        realm.eval("junk()", "native_roots.js").unwrap();
    }
    assert!(!realm.gcx.scan || crate::conservative::stack_top().is_none() || realm.heap.gc_cycles > cycles, "nothing was collected");
    0
}

/// One way to hold objects over a collection; says whether all of them are still there.
type Holder = fn(&mut Realm) -> bool;

/// Write over what calls that ended left on the stack.
#[inline(never)]
fn wipe() {
    black_box(&mut [0u64; 2048]);
}

#[inline(never)]
fn an_id(realm: &mut Realm) -> bool {
    let id = make(realm, 7);
    wipe();
    collect_below(realm, 12);
    is(realm, id, 7)
}

#[inline(never)]
fn a_value(realm: &mut Realm) -> bool {
    let v = Value::Object(make(realm, 8));
    wipe();
    collect_below(realm, 12);
    is(realm, v.as_object().unwrap(), 8)
}

#[inline(never)]
fn an_option(realm: &mut Realm) -> bool {
    let id = black_box(Some(make(realm, 9)));
    wipe();
    collect_below(realm, 12);
    id.is_some_and(|id| is(realm, id, 9))
}

#[inline(never)]
fn a_struct(realm: &mut Realm) -> bool {
    struct Held {
        flag: u8,
        first: ObjectId,
        name: Option<&'static str>,
        second: Value,
    }
    let held = black_box(Held { flag: 1, first: make(realm, 10), name: Some("x"), second: Value::Object(make(realm, 11)) });
    wipe();
    collect_below(realm, 12);
    held.flag == 1 && held.name.is_some() && is(realm, held.first, 10) && is(realm, held.second.as_object().unwrap(), 11)
}

/// More than the registers there are: some are in registers, some on the stack.
#[inline(never)]
fn many(realm: &mut Realm) -> bool {
    let (a, b, c, d) = (make(realm, 20), make(realm, 21), make(realm, 22), make(realm, 23));
    let (e, f, g, h) = (make(realm, 24), make(realm, 25), make(realm, 26), make(realm, 27));
    let (i, j, k, l) = (make(realm, 28), make(realm, 29), make(realm, 30), make(realm, 31));
    wipe();
    collect_below(realm, 0);
    is(realm, a, 20) && is(realm, b, 21) && is(realm, c, 22) && is(realm, d, 23) && is(realm, e, 24) && is(realm, f, 25)
        && is(realm, g, 26) && is(realm, h, 27) && is(realm, i, 28) && is(realm, j, 29) && is(realm, k, 30) && is(realm, l, 31)
}

/// In a loop, as the body of an iteration over things the host has.
#[inline(never)]
fn in_a_loop(realm: &mut Realm) -> bool {
    let mut last = make(realm, 40);
    for n in 41..46 {
        collect_below(realm, 3);
        if !is(realm, last, n - 1) {
            return false;
        }
        last = make(realm, n);
    }
    is(realm, last, 45)
}

const HOLDERS: [(&str, Holder); 6] = [("id", an_id), ("value", a_value), ("option", an_option), ("struct", a_struct), ("many", many), ("loop", in_a_loop)];

fn all_kept(stress: u8, jit: Option<u32>) -> Vec<String> {
    let mut lost = Vec::new();
    for (name, hold) in HOLDERS {
        let mut r = realm(stress, true, jit);
        if !hold(&mut r) {
            lost.push(format!("{name}: stress {stress}, compiler {jit:?}"));
        }
    }
    lost
}

#[test]
fn values_in_locals_of_native_code_stay_alive() {
    let mut lost = Vec::new();
    for stress in [GC_STRESS_FULL, GC_STRESS_INCREMENTAL] {
        for jit in [None, Some(0), Some(3)] {
            if jit.is_none() || cfg!(feature = "jit") {
                lost.extend(all_kept(stress, jit));
            }
        }
    }
    assert!(lost.is_empty(), "{}", lost.join("\n"));
}

/// The tests above hold nothing that is a root for another reason.
#[test]
fn without_the_stack_the_same_values_are_not_roots() {
    for (name, hold) in HOLDERS {
        assert!(!hold(&mut realm(GC_STRESS_FULL, false, None)), "{name} is kept by something else");
    }
}

#[test]
fn a_thread_reads_its_own_stack() {
    let threads: Vec<_> = (0..3).map(|_| std::thread::Builder::new().stack_size(4 << 20).spawn(|| all_kept(GC_STRESS_FULL, None)).unwrap()).collect();
    for t in threads {
        assert_eq!(t.join().unwrap(), Vec::<String>::new());
    }
}

/// Two realms nested on one thread: the values held for the outer one stay.
#[test]
fn a_realm_running_inside_another_reads_the_same_stack() {
    let mut outer = realm(GC_STRESS_FULL, true, None);
    let id = make(&mut outer, 50);
    let mut inner = realm(GC_STRESS_FULL, true, None);
    assert!(an_id(&mut inner) && an_id(&mut outer));
    assert!(is(&outer, id, 50));
}

#[test]
fn with_nothing_running_the_roots_are_exact() {
    let mut r = realm(0, true, None);
    let id = make(&mut r, 60);
    r.gc();
    assert_eq!(r.gcx.stack_roots, 0);
    assert!(!r.heap.in_use(id), "a local of the host kept it");
    // While script runs they are more.
    r.gcx.stress = GC_STRESS_FULL;
    for _ in 0..8 {
        r.eval("junk()", "native_roots.js").unwrap();
    }
    assert!(r.gcx.stack_roots > 0);
}

struct Hidden;
impl Hidden {
    fn new() -> Hidden {
        crate::stack::hide_bounds(true);
        Hidden
    }
}
impl Drop for Hidden {
    fn drop(&mut self) {
        crate::stack::hide_bounds(false);
    }
}

#[test]
fn where_the_stack_is_unknown_a_cycle_waits_until_nothing_runs() {
    let _hidden = Hidden::new();
    for stress in [GC_STRESS_FULL, GC_STRESS_INCREMENTAL] {
        let mut r = realm(stress, true, None);
        let cycles = r.heap.gc_cycles;
        assert!(an_id(&mut r) && many(&mut r));
        assert!(r.heap.gc_cycles == cycles && r.heap.phase() == GcPhase::Idle);
        let live = r.heap.live_objects();
        r.gc();
        assert!(r.heap.gc_cycles > cycles && r.heap.live_objects() < live);
    }
}

/// ... and a script that allocates without end is stopped, with the memory back afterwards.
#[test]
fn where_the_stack_is_unknown_endless_allocation_is_stopped() {
    let _hidden = Hidden::new();
    let mut r = realm(0, true, None);
    r.gcx.blocked_bytes = 64 << 20;
    let e = r.eval("for (;;) ({ a: [1] })", "native_roots.js").expect_err("it ends");
    assert!(r.error_to_string(&e).contains("Out of memory"));
    r.terminating = false;
    let live = r.heap.live_objects();
    assert!(r.gc_idle(std::time::Instant::now() + std::time::Duration::from_secs(60)) || r.heap.live_objects() < live / 10);
    assert!(r.heap.live_objects() < live / 10);
    assert_eq!(r.eval("junk()", "native_roots.js").unwrap().as_number(), Some(200.0));
}

/// A number on the stack that equals an object's keeps it in every cycle that starts under script.
/// One cycle with exact roots follows, in idle time or between tasks, and only one.
#[test]
fn a_cycle_with_exact_roots_follows_one_that_read_the_stack() {
    for idle in [true, false] {
        let mut r = realm(0, true, None);
        let id = make(&mut r, 7);
        let number = black_box([id.0 as u64; 3]);
        for _ in 0..3 {
            let before = r.heap.gc_cycles;
            r.request_collection();
            while r.heap.gc_cycles == before || r.gc_in_progress() {
                r.eval("junk()", "native_roots.js").unwrap();
            }
            assert!(r.stack_was_read() && is(&r, id, 7));
        }
        assert!(r.exact_cycle_pending());
        let more = |r: &mut Realm| {
            if idle {
                while r.gc_idle(std::time::Instant::now() + std::time::Duration::from_millis(20)) {}
            } else {
                std::thread::sleep(std::time::Duration::from_millis(260));
                // (A slice ends by the clock: on a loaded machine the cycle needs several times as many.)
                for n in 0..100_000 {
                    r.gc_after_task();
                    if n >= 1000 && !r.exact_cycle_pending() {
                        break;
                    }
                }
            }
        };
        more(&mut r);
        assert!(!r.heap.in_use(id), "the number still keeps it (idle: {idle})");
        black_box(&number);
        let cycles = r.heap.gc_cycles;
        assert!(!r.exact_cycle_pending());
        more(&mut r);
        assert_eq!(r.heap.gc_cycles, cycles);
    }
}

/// While that cycle is owed, the next one that is due under script waits for the end of the task
/// and has exact roots; a task that goes on allocating is not left without one.
#[test]
fn the_next_cycle_waits_for_the_end_of_the_task() {
    let mut r = realm(0, true, None);
    // (The room that a busy script gets between two cycles depends on how long they take.)
    r.gc_headroom_enabled = false;
    let id = make(&mut r, 7);
    let number = black_box([id.0 as u64; 3]);
    let before = r.heap.gc_cycles;
    r.request_collection();
    while r.heap.gc_cycles == before || r.gc_in_progress() {
        r.eval("junk()", "native_roots.js").unwrap();
    }
    assert!(r.stack_was_read() && r.exact_cycle_pending());
    let before = r.heap.gc_cycles;
    r.request_collection();
    r.eval("junk()", "native_roots.js").unwrap();
    assert!(r.heap.gc_cycles == before && !r.gc_in_progress() && is(&r, id, 7));
    // (No 250 ms: it was due.)
    for _ in 0..1000 {
        r.gc_after_task();
    }
    assert!(r.heap.gc_cycles == before + 1 && !r.heap.in_use(id) && !r.exact_cycle_pending());
    black_box(&number);
    // One long task: cycles start in it all the same.
    let before = r.heap.gc_cycles;
    r.eval("for (let i = 0; i < 20000; i++) junk();", "native_roots.js").unwrap();
    assert!(r.heap.gc_cycles > before + 2, "{} cycles", r.heap.gc_cycles - before);
}

/// What only a number on the stack keeps is told apart from what script uses.
#[test]
fn what_only_the_stack_keeps_is_told_apart() {
    let mut r = realm(0, true, None);
    let host = |r: &mut Realm, n: u32| {
        let o = r.new_object();
        r.set_slot(o, Box::new(n));
        o
    };
    let (used, left) = (host(&mut r, 1), host(&mut r, 2));
    r.define_global("used", Value::Object(used));
    let number = black_box([left.0 as u64; 3]);
    r.gcx.stack_roots = 1;
    let mut seen: Vec<u32> = Vec::new();
    r.for_each_kept_by_stack(&[], &mut |data| seen.extend(data.downcast_ref::<u32>()));
    assert_eq!(seen, [2]);
    seen.clear();
    r.for_each_kept_by_stack(&[Value::Object(left)], &mut |data| seen.extend(data.downcast_ref::<u32>()));
    assert!(seen.is_empty() && r.heap.in_use(left));
    black_box(&number);
}

/// Idle time that ends a cycle that read the stack has more to do: the host may sleep after it.
#[test]
fn idle_time_goes_on_to_the_cycle_that_is_owed() {
    let mut r = realm(0, true, None);
    let id = make(&mut r, 7);
    let number = black_box([id.0 as u64; 3]);
    r.eval("var kept = []; for (let i = 0; i < 30000; i++) kept.push({ i, a: [i] });", "native_roots.js").unwrap();
    while r.gc_in_progress() {
        r.eval("junk()", "native_roots.js").unwrap();
    }
    while r.gc_idle(std::time::Instant::now() + std::time::Duration::from_millis(20)) {}
    assert!(!r.exact_cycle_pending());
    let id = { let _ = id; make(&mut r, 8) };
    let number = black_box([number[0], id.0 as u64, id.0 as u64]);
    r.gcx.slice = std::time::Duration::ZERO;
    r.request_collection();
    while !r.gc_in_progress() {
        r.eval("junk()", "native_roots.js").unwrap();
    }
    assert!(r.stack_was_read() && r.exact_cycle_pending());
    while r.gc_idle(std::time::Instant::now() + std::time::Duration::from_millis(20)) {}
    assert!(!r.exact_cycle_pending() && !r.heap.in_use(id), "idle time ended with a cycle owed");
    black_box(&number);
}

/// A collection asked for in idle time has exact roots, also when a cycle that read the stack was
/// under way: that one does not stand for it.
#[test]
fn a_cycle_under_way_is_not_the_one_asked_for() {
    let mut r = realm(0, true, None);
    let id = make(&mut r, 7);
    let number = black_box([id.0 as u64; 3]);
    r.gcx.slice = std::time::Duration::ZERO;
    r.request_collection();
    while !r.gc_in_progress() {
        r.eval("junk()", "native_roots.js").unwrap();
    }
    assert!(r.stack_was_read());
    r.request_idle_gc();
    while r.gc_idle(std::time::Instant::now() + std::time::Duration::from_millis(20)) {}
    assert!(!r.heap.in_use(id) && !r.exact_cycle_pending() && !r.idle_gc_requested() && !r.gc_in_progress());
    black_box(&number);
}

/// After a burst one more cycle lets the end of the table go; the one owed after a cycle that read
/// the stack does not take its place.
#[test]
fn the_cycle_owed_is_not_the_one_that_follows_a_burst() {
    let mut r = realm(0, true, None);
    r.gc_followup_enabled = true;
    r.gc_enabled = false;
    let id = make(&mut r, 7);
    let number = black_box([id.0 as u64; 3]);
    r.eval("var k = []; for (let i = 0; i < 150000; i++) k.push({ i }); k = null;", "native_roots.js").unwrap();
    r.gc_enabled = true;
    let before = r.heap.gc_cycles;
    r.request_collection();
    while r.heap.gc_cycles == before || r.gc_in_progress() {
        r.eval("junk()", "native_roots.js").unwrap();
    }
    assert!(r.stack_was_read() && r.exact_cycle_pending() && r.gc_followup_pending());
    r.hasten_exact_cycle();
    while r.exact_cycle_pending() {
        r.gc_after_task();
    }
    assert!(!r.heap.in_use(id) && r.gc_followup_pending());
    while r.gc_idle(std::time::Instant::now() + std::time::Duration::from_millis(20)) {}
    assert!(!r.gc_followup_pending() && !r.exact_cycle_pending());
    black_box(&number);
}
