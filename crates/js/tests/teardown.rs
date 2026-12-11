//! A heap is freed in bounded slices (`Heap::drain_step`), also when it was
//! parked by a dropped realm (`heap::defer_teardown`), and it can be
//! dropped at any point of the way.
use rabbithole_js::heap::{self, Heap};
use rabbithole_js::Realm;
use std::time::{Duration, Instant};

/// Objects of every boxed kind, many of them.
const SRC: &str = r#"
var keep = [];
function* gen() { yield 1; yield 2; }
for (var i = 0; i < 6000; i++) {
  var m = new Map([[i, 'v' + i]]), s = new Set([i, 'x' + i]);
  var wm = new WeakMap(), ws = new WeakSet(), k = {};
  wm.set(k, i); ws.add(k);
  var g = gen(); g.next();
  var p = Promise.resolve(i);
  var o = { a: i, b: 'str' + i, c: [i, i + 1], f: function () { return i; } };
  keep.push(m, s, wm, ws, g, p, o, /re(\d+)/g, new Uint8Array(16), new ArrayBuffer(8), new DataView(new ArrayBuffer(4)),
            new Proxy(o, {}), new Date(i), Symbol('s' + i), BigInt(i), new Error('e' + i), [m, s].values(), 'abc'.matchAll(/b/g),
            (function () { return arguments; })(i), o.f.bind(null), new Number(i), new String('s' + i), new Boolean(true));
}
for (var j = 0; j < 30000; j++) keep.push({ n: j });
keep.length
"#;

fn big_realm() -> Realm {
    let mut realm = Realm::new();
    realm.eval(SRC, "teardown.js").unwrap_or_else(|e| panic!("{}", realm.error_to_string(&e)));
    realm
}

fn take_heap(realm: &mut Realm) -> Heap {
    std::mem::replace(&mut realm.heap, Heap::new())
}

#[test]
fn drain_in_slices_frees_every_kind_of_object() {
    let mut realm = big_realm();
    let mut h = take_heap(&mut realm);
    drop(realm);
    let total = h.len();
    assert!(total > 100_000, "{total} slots");
    let mut slices = 0;
    let mut max = Duration::ZERO;
    loop {
        let t = Instant::now();
        let more = h.drain_step(t + Duration::from_millis(1));
        max = max.max(t.elapsed());
        slices += 1;
        if !more {
            break;
        }
        assert!(h.len() < total, "no progress");
    }
    assert_eq!(h.len(), 0);
    assert!(slices > 1, "one slice for {total} slots");
    eprintln!("{total} slots in {slices} slices, max {max:?}");
    // A slice ends within a chunk's time after its deadline.
    assert!(max < Duration::from_millis(40), "slice of {max:?}");
}

#[test]
fn a_partly_drained_heap_can_be_dropped() {
    let mut realm = big_realm();
    let mut h = take_heap(&mut realm);
    drop(realm);
    let total = h.len();
    // Deadline already passed: one chunk goes.
    assert!(h.drain_step(Instant::now()));
    assert!(h.len() < total && h.len() > total / 2);
    // Drained a little more, then dropped.
    h.drain_step(Instant::now() + Duration::from_millis(2));
    drop(h);
}

#[test]
fn a_dropped_realm_parks_its_heap_until_stepped() {
    heap::defer_teardown(true);
    let realm = big_realm();
    drop(realm);
    heap::defer_teardown(false);
    assert!(heap::teardown_pending());
    let mut steps = 0;
    while heap::teardown_step(Instant::now() + Duration::from_millis(2)) {
        steps += 1;
        assert!(steps < 100_000);
    }
    assert!(!heap::teardown_pending());
    let stats = heap::take_teardown_stats().expect("a finished teardown");
    assert_eq!(stats.heaps, 1);
    assert!(stats.slots > 100_000 && stats.slices > 1, "{stats:?}");
    assert!(heap::take_teardown_stats().is_none());
}

#[test]
fn small_heaps_and_disabled_deferral_free_at_once() {
    let realm = big_realm();
    drop(realm);
    assert!(!heap::teardown_pending());
    heap::defer_teardown(true);
    let mut small = Realm::new();
    small.eval("var a = [1, 2, 3]", "small.js").unwrap();
    drop(small);
    heap::defer_teardown(false);
    assert!(!heap::teardown_pending());
}

#[test]
fn parked_heaps_are_dropped_with_the_thread() {
    std::thread::spawn(|| {
        heap::defer_teardown(true);
        drop(big_realm());
        assert!(heap::teardown_pending());
        // The thread ends with the heap parked.
    })
    .join()
    .unwrap();
}

#[test]
fn finish_drains_everything() {
    heap::defer_teardown(true);
    drop(big_realm());
    drop(big_realm());
    heap::defer_teardown(false);
    assert!(heap::teardown_pending());
    heap::teardown_finish();
    assert!(!heap::teardown_pending());
    assert_eq!(heap::take_teardown_stats().unwrap().heaps, 2);
}
