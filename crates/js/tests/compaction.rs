//! The idle compaction pass (`Realm::compact_now`, and the slices that
//! follow a requested idle cycle): it must change memory, never behaviour.

use rabbithole_js::Realm;
use std::time::{Duration, Instant};

fn realm(jit: bool) -> Realm {
    let mut r = Realm::new();
    r.set_console_sink(Box::new(|_, _| {}));
    #[cfg(feature = "jit")]
    r.set_jit(jit, 0);
    let _ = jit;
    r
}

fn modes() -> Vec<bool> {
    if cfg!(feature = "jit") {
        vec![false, true]
    } else {
        vec![false]
    }
}

fn show(r: &mut Realm, src: &str) -> String {
    match r.eval(src, "t.js") {
        Ok(v) => r.to_string(v).map(|s| s.to_rust_string()).unwrap_or_else(|_| "tostring error".into()),
        Err(e) => format!("error {}", r.error_to_string(&e)),
    }
}

fn stress() -> bool {
    ["RH_GC_STRESS", "RH_NO_GC"].iter().any(|k| std::env::var_os(k).is_some()) || std::env::var("RH_GC_INCREMENTAL").is_ok_and(|v| v == "0")
}

const BUILD: &str = r#"
function mk(i) { return "item" + (i % 50) + "-" + "x".repeat(3); }
var objs = [];
for (var i = 0; i < 400; i++) objs.push({ id: i, name: mk(i), tag: "t" + (i % 7) });
var arr = [];
for (var i = 0; i < 300; i++) arr.push("v" + (i % 11));
var m = new Map(), st = new Set();
for (var i = 0; i < 100; i++) { m.set("k" + (i % 13), "val" + (i % 5)); st.add("s" + (i % 9)); }
var rope = ""; for (var i = 0; i < 40; i++) rope += "ab";
var holder = { r: rope, s: "tail" + 1 };
function mkscope() { var a = "sc" + (1 + 1), b = "sc" + 2; return function () { return a + "|" + b + "|" + (a === b) + "|" + (a < b); }; }
var f = mkscope();
"built"
"#;

const CHECK: &str = r#"
var out = [];
out.push(objs[0].name === objs[50].name, objs[0].name === "item0-xxx", objs[3].name < objs[4].name, objs[3].name + "!");
var seen = {};
for (var i = 0; i < objs.length; i++) seen[objs[i].name] = (seen[objs[i].name] || 0) + 1;
out.push(Object.keys(seen).length, seen["item7-xxx"]);
out.push(arr[0] === arr[11], arr[5] + arr[16], arr.indexOf("v3"), arr.lastIndexOf("v3"));
out.push(m.get("k4"), m.get("k17"), m.size, st.has("s3"), st.size, m.has("k" + 12));
out.push(holder.r === "ab".repeat(40), holder.r.length, holder.s === "tail1", (holder.r + holder.s).length);
out.push(f());
out.push(JSON.stringify(objs[2]), objs.map(function (o) { return o.tag; }).sort().join("").length);
var k = "tag"; out.push(objs[8][k], objs[8]["na" + "me"]);
out.join(",")
"#;

fn expected() -> String {
    let mut r = realm(false);
    show(&mut r, BUILD);
    show(&mut r, CHECK)
}

#[test]
fn sharing_strings_keeps_program_behaviour() {
    let want = expected();
    for jit in modes() {
        let mut r = realm(jit);
        assert_eq!(show(&mut r, BUILD), "built");
        let stats = r.compact_now();
        assert!(stats.strings_shared > 100, "expected shared strings, got {stats:?}");
        assert_eq!(show(&mut r, CHECK), want, "jit={jit}");
        // Run it again after a second pass and a normal collection.
        r.compact_now();
        r.gc();
        assert_eq!(show(&mut r, CHECK), want, "jit={jit} second pass");
    }
}

#[test]
fn shared_strings_stay_independent_values() {
    for jit in modes() {
        let mut r = realm(jit);
        show(&mut r, r#"var a = { s: "x" + 1 }, b = { s: "x" + 1 }, c = [ "x" + 1 ]; var keyed = {}; keyed[a.s] = 1;"#);
        r.compact_now();
        let got = show(&mut r, r#"a.s = a.s + "y"; var o = [a.s, b.s, c[0], keyed[b.s], keyed[c[0]], a.s === b.s, b.s === c[0]]; b.s += "z"; o.push(c[0], b.s, a.s); o.join()"#);
        assert_eq!(got, "x1y,x1,x1,1,1,false,true,x1,x1z,x1y", "jit={jit}");
    }
}

#[test]
fn property_vectors_trim_then_grow() {
    // Hot loops add properties to trimmed objects (the native code's add
    // paths run with threshold 0): the first addition reallocates, the
    // results do not change.
    let setup = r#"
        var pool = [];
        for (var i = 0; i < 300; i++) pool.push({ a: i, b: i * 2 });
        for (var i = 0; i < 300; i++) { var o = {}; o.p = i; o.q = i; o.r = i; o.s = i; o.t = i; o.u = i; o.v = i; pool.push(o); delete o.u; }
        "ok""#;
    let work = r#"
        function grow(o, i) { o.c = i; o.d = i + 1; o.e = i + 2; return o.a + o.c + o.d + o.e; }
        var total = 0;
        for (var i = 0; i < 300; i++) total += grow(pool[i], i);
        for (var i = 300; i < 600; i++) { var o = pool[i]; o.w = i; o.x = i; o.y = i; total += o.w + o.x + o.y + o.p; }
        total + ":" + pool[5].e + ":" + Object.keys(pool[400]).join("")
    "#;
    let mut base = realm(false);
    show(&mut base, setup);
    let want = show(&mut base, work);
    for jit in modes() {
        let mut r = realm(jit);
        assert_eq!(show(&mut r, setup), "ok");
        let stats = r.compact_now();
        assert!(stats.props_bytes > 0, "expected trimmed property vectors, got {stats:?}");
        assert_eq!(show(&mut r, work), want, "jit={jit}");
    }
}

#[test]
fn arrays_trim_then_push() {
    let setup = r#"
        var arrs = [];
        for (var i = 0; i < 100; i++) { var a = []; for (var j = 0; j < 40; j++) a.push(j); a.length = 5; arrs.push(a); }
        "ok""#;
    let work = r#"
        function fill(a, n) { for (var j = 0; j < n; j++) a.push(j * 2); return a.length; }
        var t = 0;
        for (var i = 0; i < arrs.length; i++) { t += fill(arrs[i], 50 + i % 3); t += arrs[i][7] + arrs[i][2]; }
        t + ":" + arrs[1].slice(3, 9).join("-")
    "#;
    let mut base = realm(false);
    show(&mut base, setup);
    let want = show(&mut base, work);
    for jit in modes() {
        let mut r = realm(jit);
        assert_eq!(show(&mut r, setup), "ok");
        let stats = r.compact_now();
        assert!(stats.array_bytes > 0, "expected trimmed arrays, got {stats:?}");
        assert_eq!(show(&mut r, work), want, "jit={jit}");
    }
}

#[test]
fn slices_tolerate_changes_between_them() {
    if stress() {
        eprintln!("skipped: idle collection is disabled by the GC environment");
        return;
    }
    let want = expected();
    for jit in modes() {
        let mut r = realm(jit);
        show(&mut r, BUILD);
        // Garbage the cycle will free, and objects made and dropped between slices.
        show(&mut r, "for (var i = 0; i < 20000; i++) { var junk = { a: 'j' + (i % 5), b: [i] }; }");
        r.request_idle_gc();
        let start = Instant::now();
        let mut calls = 0;
        loop {
            let more = r.gc_idle(Instant::now() + Duration::from_micros(400));
            calls += 1;
            // The program runs between slices.
            show(&mut r, "objs.push({ id: -1, name: mk(3), tag: 'between' }); objs.pop(); for (var i = 0; i < 300; i++) { var t = { n: 'item' + (i % 50) + '-xxx' }; } arr.push('v1'); arr.pop(); 0");
            if !more {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "compaction did not finish");
        }
        assert!(calls >= 1);
        assert!(r.last_compaction().is_some_and(|s| s.objects > 400));
        assert_eq!(show(&mut r, CHECK), want, "jit={jit}");
    }
}

#[test]
fn only_a_requested_cycle_compacts() {
    if stress() {
        return;
    }
    let mut r = realm(false);
    show(&mut r, BUILD);
    // Idle time without a request does nothing, and an allocation-paced
    // collection never compacts.
    assert!(!r.gc_idle(Instant::now() + Duration::from_millis(20)));
    show(&mut r, "for (var i = 0; i < 400000; i++) { var junk = { a: 'j' + (i % 5) }; }");
    r.gc();
    assert!(r.last_compaction().is_none());
    r.request_idle_gc();
    while r.gc_idle(Instant::now() + Duration::from_millis(20)) {}
    assert!(r.last_compaction().is_some());
}

#[test]
fn paced_compaction_between_tasks_survives_heavy_mutation() {
    if stress() || std::env::var_os("RH_NO_PACED_COMPACT").is_some() {
        return;
    }
    for jit in modes() {
        let mut r = realm(jit);
        let build = r#"
var keep = [], arrs = [];
for (var i = 0; i < 150000; i++) keep.push({ id: i, name: "nm" + (i % 10) + "-" + (i % 3), tags: [] });
for (var i = 0; i < 2000; i++) arrs.push(["a" + (i % 5), "b" + (i % 7)]);
var sum = 0;
"built"
"#;
        assert_eq!(show(&mut r, build), "built");
        // Each task allocates garbage (paced cycles, then a compaction pass)
        // and mutates strings, properties and arrays that the pass walks;
        // idle slices run between the tasks.
        let task = r#"
for (var round = 0; round < 6; round++) {
  for (var j = 0; j < 5000; j++) { var o = { a: j, b: [j] }; sum += o.b[0] & 1; }
  for (var i = round; i < keep.length; i += 97) {
    var k = keep[i];
    k.name = "nm" + (i % 10) + "-" + (i % 3);
    k.tags.push("t" + (i % 4)); if (k.tags.length > 3) k.tags.shift();
    k["p" + (i % 5)] = "v" + (i % 6);
  }
  for (var i = 0; i < arrs.length; i++) { var a = arrs[i]; a.push("c" + (i % 3)); a[0] = a[0] + "!"; if (a.length > 6) a.length = 2; a[1] = a[1].slice(0, 2); }
}
sum
"#;
        let mut shared = 0;
        for _ in 0..40 {
            let _ = show(&mut r, task);
            // Idle time after each task; a finished cycle ends one call, so
            // keep offering the rest of the window.
            let until = Instant::now() + Duration::from_millis(25);
            while Instant::now() < until {
                r.gc_idle(until);
            }
            if let Some(s) = r.last_compaction() {
                shared = s.strings_shared;
            }
        }
        assert!(shared > 0, "no compaction pass finished; pacing {:?} compaction {:?}", r.gc_pacing_report(), r.last_compaction());
        let check = r#"
var same = keep[0].name === keep[30].name, ok = keep[7].name === "nm7-1";
var distinct = {}; for (var i = 0; i < keep.length; i++) distinct[keep[i].name] = 1;
var tl = 0; for (var i = 0; i < keep.length; i++) tl += keep[i].tags.length;
var bad = 0; for (var i = 0; i < arrs.length; i++) { var a = arrs[i]; if (typeof a[0] !== "string" || a[0].charAt(0) !== "a" || a.length > 8) bad++; }
[same, ok, Object.keys(distinct).length, tl > 0, bad, keep[149999].name].join(",")
"#;
        assert_eq!(show(&mut r, check), "true,true,30,true,0,nm9-2");
    }
}

/// A heap that stays as it is is walked once, however many collections run; one whose objects
/// were made again is walked again.
#[test]
fn an_unchanged_heap_is_not_compacted_again() {
    if stress() || std::env::var_os("RH_NO_PACED_COMPACT").is_some() {
        return;
    }
    for jit in modes() {
        let mut r = realm(jit);
        assert_eq!(show(&mut r, "var keep = []; for (var i = 0; i < 150000; i++) keep.push({ id: i, name: 'nm' + (i % 10) }); 'built'"), "built");
        let settle = |r: &mut Realm| {
            for _ in 0..4 {
                r.gc();
                for _ in 0..2000 { if !r.gc_idle(Instant::now() + Duration::from_millis(20)) { break; } }
            }
        };
        settle(&mut r);
        let first = r.compaction_passes();
        assert!(first >= 1, "no pass: {:?}", r.gc_pacing_report());
        for _ in 0..3 { settle(&mut r); }
        assert_eq!(r.compaction_passes(), first, "nothing was made since");
        assert_eq!(show(&mut r, "for (var n = 0; n < 2; n++) keep = keep.map(function (o) { return { id: o.id, name: 'nm' + (o.id % 10) } }); keep.length"), "150000");
        settle(&mut r);
        assert!(r.compaction_passes() > first, "every object is a new one");
    }
}
