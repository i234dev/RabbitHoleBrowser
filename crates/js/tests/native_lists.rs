//! Lists of values that native code has made stay alive while script runs, with the engine's
//! allocator installed as in the browser.

use rabbithole_js::alloc::RhAlloc;
use rabbithole_js::{PropertyKey, Realm, Value};
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;

#[global_allocator]
static ALLOC: RhAlloc = RhAlloc;

fn realm() -> Realm {
    static STRESS: Once = Once::new();
    // (Before any realm of this process.)
    STRESS.call_once(|| {
        std::env::set_var("RH_GC_STRESS", "1");
        let scan = std::env::var("RH_TEST_LISTS_SCAN").unwrap_or("1".into());
        assert!(scan != "0" || cfg!(feature = "gc-detector"), "only a build with the feature gc-detector can leave the stack out");
        std::env::set_var("RH_GC_SCAN", scan);
    });
    let mut realm = Realm::new();
    realm.eval("function junk() { var j = []; for (var q = 0; q < 100; q++) j.push({ q: q, a: [q] }); return j.length; }", "lists.js").unwrap();
    realm.eval("for (var i = 0; i < 8; i++) junk()", "lists.js").unwrap();
    realm
}

fn make(realm: &mut Realm, n: usize) -> Value {
    realm.eval(&format!("({{ n: {n} }})"), "lists.js").unwrap()
}

fn is(realm: &Realm, v: &Value, n: usize) -> bool {
    let id = v.as_object().unwrap();
    realm.heap.try_get_cached(id).and_then(|o| o.props.get(&PropertyKey::str("n"))).is_some_and(|p| p.value.as_number() == Some(n as f64))
}

/// Write over what calls that ended left on the stack.
#[inline(never)]
fn wipe() {
    black_box(&mut [0u64; 4096]);
}

/// `n` objects that only the list has (the ids of the last ones could be elsewhere too).
#[inline(never)]
fn list(realm: &mut Realm, n: usize) -> Vec<Value> {
    (0..n).map(|i| make(realm, i)).collect()
}

fn missing(realm: &Realm, list: &[Value]) -> Vec<usize> {
    list.iter().enumerate().filter(|(i, v)| !is(realm, v, *i)).map(|(i, _)| i).collect()
}

#[inline(never)]
fn a_list(realm: &mut Realm, n: usize) -> Vec<usize> {
    realm.gc_enabled = false;
    let values = black_box(list(realm, n));
    realm.gc_enabled = true;
    wipe();
    for _ in 0..3 {
        realm.eval("junk()", "lists.js").unwrap();
    }
    missing(realm, &values)
}

/// An iterator by value over the list, half way.
#[inline(never)]
fn an_iterator(realm: &mut Realm, n: usize) -> bool {
    realm.gc_enabled = false;
    let mut values = black_box(list(realm, n)).into_iter();
    realm.gc_enabled = true;
    wipe();
    let mut i = 0;
    while let Some(v) = values.next() {
        realm.eval("junk()", "lists.js").unwrap();
        if !is(realm, &v, i) {
            return false;
        }
        i += 1;
    }
    i == n
}

/// A closure with values of its own, in a box.
#[inline(never)]
fn a_closure(realm: &mut Realm) -> bool {
    let (a, b) = (make(realm, 1), make(realm, 2));
    let check: Box<dyn Fn(&Realm) -> bool> = black_box(Box::new(move |r| is(r, &a, 1) && is(r, &b, 2)));
    wipe();
    realm.eval("junk(); junk()", "lists.js").unwrap();
    check(realm)
}

#[test]
fn lists_up_to_the_size_of_a_block_stay_alive() {
    let mut r = realm();
    for n in [1, 2, 5, 16, 33, 64, 100, 128] {
        assert_eq!(a_list(&mut r, n), Vec::<usize>::new(), "of {n}");
    }
    for n in [1, 7, 40] {
        assert!(an_iterator(&mut r, n), "iterator of {n}");
    }
    assert!(a_closure(&mut r));
}

/// `n` arguments in a list with room for `room`, in a call whose first step runs script.
#[inline(never)]
fn a_call(realm: &mut Realm, n: usize, room: usize, construct: bool) -> bool {
    let name = if construct { "construct" } else { "apply" };
    let f = realm.eval(&format!(
        "new Proxy(function (...a) {{ var ok = a.length === {n} && a.every((x, i) => x.n === i); return {construct} ? {{ ok }} : ok; }}, {{ get {name}() {{ junk(); junk(); }} }})"
    ), "lists.js").unwrap();
    let f = realm.root(f);
    realm.gc_enabled = false;
    let mut args = Vec::with_capacity(room);
    args.extend(list(realm, n));
    let args = black_box(args);
    assert!(args.capacity() >= room);
    realm.gc_enabled = true;
    wipe();
    let r = if construct { realm.construct(f.value(), &args, Value::Undefined) } else { realm.call(f.value(), Value::Undefined, &args) };
    let r = r.map_err(|e| realm.error_to_string(&e)).unwrap();
    let ok = if construct { realm.get_str(r, "ok").unwrap() } else { r };
    assert!(realm.native_roots.is_empty());
    ok == Value::Bool(true)
}

#[test]
fn arguments_stay_alive_in_lists_of_any_length() {
    let mut r = realm();
    // (A list that grows by one has room for twice as many.)
    for (n, room) in [(1, 4), (3, 4), (64, 64), (64, 126), (65, 128), (66, 130), (100, 198), (128, 128), (128, 254), (129, 129), (300, 512), (2000, 2000)] {
        for construct in [false, true] {
            assert!(a_call(&mut r, n, room, construct), "{n} in {room}, construct {construct}");
        }
    }
}

/// The buffer that calls take their arguments in is used again, by longer and shorter lists.
#[test]
fn arguments_stay_alive_in_a_buffer_used_before() {
    let mut r = realm();
    let out = r.eval("
        function o(i) { return { n: i }; }
        function sum(...a) { junk(); return a.reduce((s, x) => s + x.n, 0); }
        var p = new Proxy(sum, { get apply() { junk(); } }), P = new Proxy(function (...a) { this.s = sum(...a); }, { get construct() { junk(); }, get(t, k, r) { junk(); return Reflect.get(t, k, r); } });
        var long = []; for (var i = 0; i < 200; i++) long.push(o(1));
        var call = [1, 3, 40, 63, 64, 65, 90, 128, 129, 200].map(n => new Function('p', 'P', 'o', 'return [p(' + Array(n).fill('o(1)') + '), new P(' + Array(n).fill('o(1)') + ').s]'));
        var b = p.bind(null, ...long.slice(0, 65)), out = [];
        for (var c of call) { out.push(c(p, P, o).join('/'), p(o(2), o(3)), p(...long), p(o(4)), b(o(5)), new P(o(6)).s); }
        out.join()", "lists.js").map_err(|e| r.error_to_string(&e)).unwrap();
    let want: Vec<String> = [1, 3, 40, 63, 64, 65, 90, 128, 129, 200].iter().map(|n| format!("{n}/{n},5,200,4,70,6")).collect();
    assert_eq!(out.as_str().unwrap().to_rust_string(), want.join(","));
}

/// While other threads allocate, free and give chunks back.
#[test]
fn lists_stay_alive_while_chunks_come_and_go() {
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        for t in 0..2usize {
            let stop = &stop;
            s.spawn(move || {
                rabbithole_js::alloc::enable_for_this_thread();
                let mut round = t;
                while !stop.load(Ordering::Relaxed) {
                    round += 1;
                    let blocks: Vec<Vec<u64>> = (0..3000).map(|i| vec![round as u64; 1 + (i + round) % 120]).collect();
                    drop(black_box(blocks));
                    rabbithole_js::alloc::reclaim();
                }
            });
        }
        let lost = std::panic::catch_unwind(|| {
            let mut r = realm();
            (0..12).flat_map(|i| a_list(&mut r, 20 + 9 * i)).count()
        });
        stop.store(true, Ordering::Relaxed);
        assert_eq!(lost.expect("the lists"), 0);
    });
}
