//! Built-ins that call back into script let the collector run while the callback does (they are `gc_safe`):
//! the same programs give the same results with the collector off, collecting at every safe point (full
//! and incremental), and with a full collection forced where the built-in holds values in Rust
//! (`Realm::test_collect_here` points 6 and up); with the baseline compiler too.

use crate::realm::{Realm, GC_STRESS_FULL, GC_STRESS_INCREMENTAL, HOOK_COLLECTS};
use std::cell::RefCell;
use std::rc::Rc;

fn run(src: &str, stress: u8, gc: bool, jit: Option<u32>) -> String {
    HOOK_COLLECTS.with(|c| c.set([0; 16]));
    let mut realm = Realm::new();
    realm.gc_enabled = gc;
    realm.gcx.stress = stress;
    #[cfg(feature = "jit")]
    match jit {
        Some(t) => realm.set_jit(true, t),
        None => realm.set_jit(false, 0),
    }
    #[cfg(not(feature = "jit"))]
    let _ = jit;
    let out = Rc::new(RefCell::new(String::new()));
    let o = out.clone();
    realm.set_console_sink(Box::new(move |_, msg| {
        o.borrow_mut().push_str(&msg);
        o.borrow_mut().push('\n');
    }));
    let r = realm.eval(src, "callback_gc.js");
    realm.run_jobs();
    let head = match r {
        Ok(v) => format!("ok {}", realm.to_string(v).map(|s| s.to_rust_string()).unwrap_or_default()),
        Err(e) => format!("error {}", realm.error_to_string(&e)),
    };
    let console = out.borrow().clone();
    format!("{head}\n{console}")
}

/// `point`: the hook point that must really see a collection (a built-in that blocks the collector
/// above it would let the test pass while testing nothing).
fn same(src: &str, point: usize) {
    let plain = run(src, 0, false, None);
    assert!(plain.starts_with("ok"), "the program itself fails:\n{plain}");
    for (stress, label) in [(GC_STRESS_FULL, "full"), (GC_STRESS_INCREMENTAL, "incremental")] {
        assert_eq!(run(src, stress, true, None), plain, "{label} stress differs for:\n{src}");
        if stress == GC_STRESS_FULL {
            let made = HOOK_COLLECTS.with(|c| c.get());
            assert!(made[point] > 0, "{label} stress: no collection at point {point} ({made:?}); the built-in blocks the collector:\n{src}");
        }
        #[cfg(feature = "jit")]
        for t in [0, 3] {
            assert_eq!(run(src, stress, true, Some(t)), plain, "{label} stress with the baseline compiler (threshold {t}) differs for:\n{src}");
        }
    }
}

#[test]
fn map_and_set_for_each_survive_callbacks_that_allocate_and_mutate() {
    same(
        r#"
        var out = [];
        var m = new Map(), s = new Set();
        for (var i = 0; i < 40; i++) { m.set({ k: i }, [i, 'v' + i]); s.add({ s: i }); }
        var seen = 0;
        m.forEach(function (v, k, map) {
          var junk = [];
          for (var q = 0; q < 200; q++) junk.push({ q: q, a: [q] });
          seen += v[0] + k.k + junk[9].q;
          if (k.k === 5) map.delete(k);
          if (k.k === 7) map.set({ k: 100 }, ['late', 'x']);
          if (k.k === 9) map.clear();
        });
        out.push('map ' + seen + ' ' + m.size);
        var total = 0;
        s.forEach(function (v, k, set) {
          var g = []; for (var q = 0; q < 200; q++) g.push([q, v.s]);
          total += g.length + v.s;
          if (v.s % 10 === 3) set.delete(v);
          if (v.s === 12) set.add({ s: 500 });
        });
        out.push('set ' + total + ' ' + s.size);
        // A thrown error from the callback leaves the iteration state sane.
        var m2 = new Map([[1, { a: 1 }], [2, { a: 2 }]]);
        try { m2.forEach(function (v) { var j = []; for (var q = 0; q < 300; q++) j.push({ q: q }); if (v.a === 1) throw new Error('stop' + j.length); }); } catch (e) { out.push(e.message); }
        m2.set(3, { a: 3 }); m2.delete(1);
        out.push([...m2.keys()].join());
        console.log(out.join('|'));
        "done"
        "#,
        6,
    );
}

#[test]
fn array_from_keeps_what_the_mapper_the_iterator_and_the_getters_produce() {
    same(
        r#"
        var out = [];
        function junk(n) { var j = []; for (var q = 0; q < 150; q++) j.push({ q: q, n: [n] }); return j; }
        // An array-like with a mapper that allocates.
        var like = { length: 30 };
        var a = Array.from(like, function (v, i) { var j = junk(i); return { i: i, last: j[149].q, arr: [i, i + 1] }; });
        out.push(a.length + ':' + a[17].i + ':' + a[29].arr[1]);
        // An array-like whose elements are getters that allocate.
        var g = { length: 12 };
        for (var i = 0; i < 12; i++) (function (i) { Object.defineProperty(g, i, { get: function () { junk(i); return { v: i }; } }); })(i);
        out.push(Array.from(g, function (x) { junk(1); return x.v * 2; }).join(','));
        // A user iterator: its next() allocates, its results' done/value are getters.
        var iterable = {};
        iterable[Symbol.iterator] = function () {
          var n = 0;
          return { next: function () {
            junk(n);
            var r = { get done() { junk(n); return n >= 25; }, get value() { junk(n); return { n: n++ }; } };
            return r;
          } };
        };
        var b = Array.from(iterable);
        out.push(b.length + ':' + b[24].n);
        var c = Array.from(iterable, function (v, i) { junk(i); return [v.n, i]; });
        out.push(c.length + ':' + c[24].join('/'));
        // A subclass constructor: elements are defined on the object it returns.
        function Sub() { var arr = []; arr.tag = junk(0).length; return arr; }
        Sub.from = Array.from;
        var d = Sub.from({ length: 6, 0: 'a', 1: 'b', 2: 'c', 3: 'd', 4: 'e', 5: 'f' }, function (v, i) { junk(i); return v + i; });
        out.push(d.length + ':' + d.join('') + ':' + d.tag);
        // An error from the mapper stops it.
        try { Array.from(iterable, function (v, i) { junk(i); if (i === 7) throw new Error('mapper' + i); return i; }); } catch (e) { out.push(e.message); }
        console.log(out.join('|'));
        "done"
        "#,
        7,
    );
}

#[test]
fn array_from_on_a_subclass_keeps_the_iterator_method_while_its_constructor_runs() {
    // `Array.from.call(Ctor, src)`: the constructor allocates (and can collect) before the iterator method
    // that a getter produced is called; the method is held by Rust only.
    same(
        r#"
        var out = [];
        function junk(n) { var j = []; for (var q = 0; q < 250; q++) j.push({ q: q, n: [n] }); return j; }
        function Ctor() { junk(1); var o = []; o.made = junk(2).length; return o; }
        for (var round = 0; round < 4; round++) {
          var src = { get [Symbol.iterator]() {
            var fresh = function () { var n = 0; return { next: function () { junk(n); return { done: n >= 5, value: n++ }; } }; };
            return fresh;
          } };
          var r = Array.from.call(Ctor, src);
          out.push(r.length + ':' + r.made + ':' + r.join(''));
        }
        console.log(out.join('|'));
        "done"
        "#,
        7,
    );
}

#[test]
fn a_mapper_error_survives_closing_a_generator_whose_finally_allocates() {
    same(
        r#"
        var out = [];
        function junk(n) { var j = []; for (var q = 0; q < 250; q++) j.push({ q: q, n: [n] }); return j; }
        function* gen() { try { yield 1; yield 2; yield 3; } finally { junk(9); out.push('closed'); } }
        for (var i = 0; i < 4; i++) {
          try {
            Array.from(gen(), function (v) { junk(v); if (v === 2) { var e = new Error('mapper' + i + ':' + junk(3).length); e.extra = junk(4); throw e; } return v; });
          } catch (e) { out.push(e.message + ':' + e.extra.length); }
        }
        console.log(out.join('|'));
        "done"
        "#,
        7,
    );
}

#[test]
fn reflect_get_keeps_its_target_key_and_receiver_while_getters_and_traps_allocate() {
    same(
        r#"
        var out = [];
        function junk(n) { var j = []; for (var q = 0; q < 250; q++) j.push({ q: q, n: [n] }); return j; }
        var proto = { get viaProto() { junk(1); return this.tag + ':' + junk(2).length; } };
        var target = Object.create(proto, { tag: { value: 't0' } });
        Object.defineProperty(target, 'own', { get: function () { junk(3); return [this.tag, junk(4)[7].q]; } });
        var px = new Proxy(target, { get: function (t, k, r) { junk(5); return k === 'p' ? junk(6)[9].n[0] + ':' + r.tag : Reflect.get(t, k, r); } });
        for (var i = 0; i < 6; i++) {
          var recv = { tag: 'r' + i + ':' + junk(7).length };
          out.push(Reflect.get(target, 'viaProto', recv));
          out.push(Reflect.get(target, 'own', recv).join('/'));
          out.push(Reflect.get(px, 'p', recv));
          out.push(Reflect.get(px, 'viaProto'));
          var key = { toString: function () { junk(8); return 'own'; } };
          out.push(Reflect.get(target, key).length);
        }
        console.log(out.join('|'));
        "done"
        "#,
        6,
    );
}

const JUNK: &str = "function junk(n) { var j = []; for (var q = 0; q < 120; q++) j.push({ q: q, n: [n, 'x' + q] }); return j; }";

#[test]
fn string_replace_with_a_replacer_function_survives_callbacks_that_allocate() {
    same(
        &format!(
            r#"
        {JUNK}
        var out = [];
        var big = 'ab-'.repeat(2000) + 'needle' + '-cd'.repeat(2000);
        var r = big.replace('needle', function (m, pos, whole) {{ var j = junk(pos); return '[' + m + pos + whole.length + j[119].q + ']'; }});
        out.push(r.length + ':' + r.indexOf('[needle6000') + ':' + r.slice(5990, 6020));
        // An object returned by the replacer is converted by its toString, which allocates too.
        var o = 'xyz'.replace('y', function () {{ return {{ toString: function () {{ junk(1); return 'Y' + junk(2).length; }} }}; }});
        out.push(o);
        // No match: the replacer is never called.
        out.push('abc'.replace('zz', function () {{ throw new Error('no'); }}));
        // A replacer that throws leaves the realm usable.
        try {{ 'abc'.replace('b', function () {{ junk(3); throw new Error('boom' + junk(4).length); }}); }} catch (e) {{ out.push(e.message); }}
        // The pattern and the receiver are objects converted by script.
        var pat = {{ toString: function () {{ junk(5); return 'b'; }} }};
        var recv = {{ toString: function () {{ junk(6); return 'abcb'; }} }};
        out.push(String.prototype.replace.call(recv, pat, function (m, p) {{ junk(7); return m.toUpperCase() + p; }}));
        // Surrogate pairs and an empty pattern.
        out.push('a\u{{1F600}}b'.replace('', function (m, p, w) {{ junk(8); return '<' + p + '>'; }}));
        out.push('a\u{{1F600}}b'.replace('\u{{1F600}}', function (m, p) {{ junk(9); return m + m + p; }}).length);
        console.log(out.join('|'));
        "done"
        "#
        ),
        8,
    );
}

#[test]
fn string_replace_all_with_a_replacer_function_survives_callbacks_that_allocate() {
    same(
        &format!(
            r#"
        {JUNK}
        var out = [];
        var big = 'one two '.repeat(300);
        var seen = 0;
        var r = big.replaceAll('two', function (m, pos, whole) {{ var j = junk(pos); seen += j[5].q; return {{ toString: function () {{ junk(1); return '2@' + pos; }} }}; }});
        out.push(r.length + ':' + seen + ':' + r.slice(0, 30));
        // An empty pattern matches between every code unit.
        out.push('abc'.replaceAll('', function (m, p, w) {{ junk(p); return '|' + p; }}));
        out.push('a.b.c'.replaceAll('.', function (m, p) {{ junk(2); return '[' + p + ']'; }}));
        // The callback calls replaceAll again on the same strings.
        out.push('aXbXc'.replaceAll('X', function (m, p, w) {{ junk(p); return w.replaceAll('b', function () {{ junk(3); return 'B'; }}).length; }}));
        try {{ 'qq'.replaceAll('q', function (m, p) {{ junk(4); if (p === 1) throw new Error('at' + p); return 'z'; }}); }} catch (e) {{ out.push(e.message); }}
        console.log(out.join('|'));
        "done"
        "#
        ),
        9,
    );
}

#[test]
fn regexp_replace_with_a_replacer_function_survives_callbacks_that_allocate() {
    same(
        &format!(
            r#"
        {JUNK}
        var out = [];
        var big = 'k1=v1;'.repeat(1200);
        var n = 0;
        var r = big.replace(/(\w+)=(\w+)/g, function (m, k, v, pos, whole) {{ var j = junk(pos); n += j[7].q; return v + '=' + k + (pos % 7); }});
        out.push(r.length + ':' + n + ':' + r.slice(0, 24));
        // Named groups: the groups object is passed last.
        out.push('2024-05-17'.replace(/(?<y>\d+)-(?<m>\d+)-(?<d>\d+)/, function () {{
          var g = arguments[arguments.length - 1]; junk(1);
          return g.d + '/' + g.m + '/' + g.y + ':' + arguments.length;
        }}));
        // Unmatched groups are undefined; empty matches advance (unicode and not).
        out.push('abc'.replace(/(x)?/g, function (m, g, p) {{ junk(p); return '<' + g + p + '>'; }}));
        out.push('a\u{{1F600}}b'.replace(/(?:)/gu, function (m, p) {{ junk(p); return '.' + p; }}));
        out.push('a\u{{1F600}}b'.replace(/(?:)/g, function (m, p) {{ junk(p); return '.' + p; }}).length);
        // A callback that moves lastIndex of the regexp being replaced.
        var rx = /a/g;
        out.push('banana'.replace(rx, function (m, p) {{ junk(p); rx.lastIndex = 5; return 'A' + p; }}) + rx.lastIndex);
        // Non-global and sticky.
        out.push('xaay'.replace(/a+/, function (m, p) {{ junk(p); return m.length + '@' + p; }}));
        var st = /b/y; st.lastIndex = 1;
        out.push('abc'.replace(st, function (m, p) {{ junk(p); return 'B' + p; }}));
        // The replacer returns an object converted by script.
        out.push('1-2-3'.replace(/\d/g, function (m) {{ return {{ valueOf: function () {{ return 1; }}, toString: function () {{ junk(2); return '#' + m + junk(3).length; }} }}; }}));
        // replaceAll with a global regexp.
        out.push('p q p'.replaceAll(/p/g, function (m, pos) {{ junk(pos); return 'P' + pos; }}));
        console.log(out.join('|'));
        "done"
        "#
        ),
        10,
    );
}

#[test]
fn regexp_replace_through_the_generic_path_keeps_its_results_and_groups_rooted() {
    // A user `exec` (or a modified prototype) takes the spec path: the result arrays are held by Rust
    // across the other `exec` calls and the replacer.
    same(
        &format!(
            r#"
        {JUNK}
        var out = [];
        var rx = /(?<w>\w)(\d)?/g;
        var calls = 0;
        var native = RegExp.prototype.exec;
        rx.exec = function (s) {{
          calls++;
          junk(calls);
          var r = native.call(this, s);
          if (r) {{ r.extra = junk(calls)[3].n; r[0] = r[0]; }}
          return r;
        }};
        var r = 'a1 b2 c d4'.replace(rx, function (m, w, d, pos, whole, groups) {{
          junk(pos);
          return '(' + m + ':' + w + ':' + d + ':' + pos + ':' + groups.w + ')';
        }});
        out.push(r + ':' + calls);
        // `groups` as a primitive is wrapped for the substitution.
        var rx2 = /b/g;
        rx2.exec = function (s) {{ junk(1); var r = native.call(this, s); if (r) r.groups = 'zz'; return r; }};
        out.push('abab'.replace(rx2, '[$<length>]'));
        // Many matches, results all held at once.
        var rx3 = /\d/g;
        rx3.exec = function (s) {{ var r = native.call(this, s); if (r) r[0] = r[0]; junk(0); return r; }};
        var seen = [];
        var big = '1234567890'.repeat(40);
        out.push(big.replace(rx3, function (m, p) {{ junk(p); seen.push(p); return '_'; }}).length + ':' + seen.length);
        // A modified prototype exec.
        var saved = RegExp.prototype.exec;
        RegExp.prototype.exec = function (s) {{ junk(1); return saved.call(this, s); }};
        try {{ out.push('xyx'.replace(/x/g, function (m, p) {{ junk(p); return 'X' + p; }})); }} finally {{ RegExp.prototype.exec = saved; }}
        console.log(out.join('|'));
        "done"
        "#
        ),
        11,
    );
}

/// These built-ins call into script with objects in lists that are no roots, so no collection may run
/// until they return.
#[test]
fn built_ins_with_lists_of_bare_objects_block_the_collector() {
    let mut realm = crate::Realm::new();
    let mut marked = Vec::new();
    for name in ["structuredClone", "Array.prototype.toLocaleString"] {
        let id = realm.eval(name, "built_ins.js").ok().and_then(|f| f.as_object()).unwrap_or_else(|| panic!("no {name}"));
        let crate::ObjectKind::Native(native) = &realm.obj(id).kind else { panic!("{name} is no built-in") };
        if native.gc_safe {
            marked.push(name);
        }
    }
    assert!(marked.is_empty(), "root what these hold first: {marked:?}");
}
