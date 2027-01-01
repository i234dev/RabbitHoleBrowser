//! Values an instruction still needs stay alive while script that it calls (a setter, a trap, an
//! accessor, a conversion) runs: the same programs give the same results with the collector off and
//! collecting at every safe point (full and incremental), interpreted and compiled.

use crate::realm::{Realm, GC_STRESS_FULL, GC_STRESS_INCREMENTAL};

/// Allocates past several collections; `o(i)` makes a fresh object.
const PRELUDE: &str = r#"
    function junk() { var j = []; for (var q = 0; q < 150; q++) j.push({ q: q, a: [q] }); return j.length; }
    function o(i) { return { n: i, v: 'v' + i, w: [i] }; }
    function show(x) { return x === undefined ? 'undefined' : x.n + x.v + x.w[0]; }
    var out = [];
"#;

fn run(src: &str, stress: u8, gc: bool, jit: Option<u32>) -> String {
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
    let r = realm.eval(&format!("{PRELUDE}\n{src}\nout.join()"), "operand_gc.js");
    realm.run_jobs();
    let r = r.and_then(|first| {
        // What jobs added, too.
        let all = realm.eval("out.join()", "operand_gc.js")?;
        Ok(if all.as_str().map(|s| s.len()) > first.as_str().map(|s| s.len()) { all } else { first })
    });
    assert!(realm.native_roots.is_empty(), "roots left behind by:\n{src}");
    assert_eq!(realm.gc_block, 0);
    match r {
        Ok(v) => format!("ok {}", realm.to_string(v).map(|s| s.to_rust_string()).unwrap_or_default()),
        Err(e) => format!("error {}", realm.error_to_string(&e)),
    }
}

fn same(src: &str) {
    let plain = run(src, 0, false, None);
    assert!(plain.starts_with("ok") && plain.len() > 8 && !plain.contains("undefined"), "the program itself fails: {plain}\n{src}");
    let mut wrong = Vec::new();
    for (stress, label) in [(GC_STRESS_FULL, "full"), (GC_STRESS_INCREMENTAL, "incremental")] {
        for jit in [None, Some(0), Some(3)] {
            if jit.is_some() && !cfg!(feature = "jit") {
                continue;
            }
            let got = std::panic::catch_unwind(|| run(src, stress, true, jit)).unwrap_or_else(|p| {
                let text = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()));
                format!("panic: {}", text.unwrap_or_default())
            });
            if got != plain {
                wrong.push(format!("{label}, compiler {jit:?}: {got}"));
            }
        }
    }
    assert!(wrong.is_empty(), "expected {plain}\n{}\nfor:\n{src}", wrong.join("\n"));
}

// ---- the value of an assignment expression while its setter runs

#[test]
fn assignment_to_a_private_setter_keeps_its_value() {
    same("class C { set #p(a) { a = null; junk(); } m(i) { var r = (this.#p = o(i)); return show(r); } }
          var c = new C(); for (var i = 0; i < 8; i++) out.push(c.m(i));");
}

#[test]
fn assignment_to_an_inherited_setter_through_super_keeps_its_value() {
    same("class B { set x(a) { a = null; junk(); } } class D extends B { m(i) { var r = (super.x = o(i)); return show(r); } }
          var d = new D(); for (var i = 0; i < 8; i++) out.push(d.m(i));");
}

#[test]
fn assignment_to_a_computed_super_property_keeps_its_value() {
    same("class B { set x(a) { a = null; junk(); } } class D extends B { m(k, i) { var r = (super[k] = o(i)); return show(r); } }
          var d = new D(); for (var i = 0; i < 8; i++) out.push(d.m('x', i));");
}

#[test]
fn assignment_inside_with_keeps_its_value() {
    same("var w = { set x(a) { a = null; junk(); } };
          function m(i) { var r; with (w) { r = (x = o(i)); } return show(r); }
          for (var i = 0; i < 8; i++) out.push(m(i));");
}

// ---- arguments, receiver and callee while a handler or a `prototype` lookup runs

const CTOR: &str = "class C { constructor(a) { this.got = show(a); } }
    var P = new Proxy(C, { get(t, k, r) { junk(); return Reflect.get(t, k, r); } });";

#[test]
fn constructing_through_a_proxy_keeps_the_arguments() {
    same(&format!("{CTOR} for (var i = 0; i < 8; i++) out.push(new P(o(i)).got);"));
}

#[test]
fn constructing_through_a_proxy_with_spread_keeps_the_arguments() {
    same(&format!("{CTOR} for (var i = 0; i < 8; i++) out.push(new P(...[o(i)]).got);"));
}

#[test]
fn super_calls_with_a_proxy_as_new_target_keep_the_arguments() {
    same(&format!("{CTOR} class D extends C {{ constructor(i) {{ super(o(i)); }} }} class S extends C {{ constructor(i) {{ super(...[o(i)]); }} }}
          var h = {{ get(t, k, r) {{ junk(); return Reflect.get(t, k, r); }} }}, PD = new Proxy(D, h), PS = new Proxy(S, h);
          for (var i = 0; i < 8; i++) out.push(new PD(i).got, new PS(i).got);"));
}

#[test]
fn super_calls_to_a_proxy_parent_keep_the_arguments() {
    same(&format!("{CTOR} class D extends P {{ constructor(i) {{ super(o(i)); }} }} class S extends P {{ constructor(i) {{ super(...[o(i)]); }} }} class N extends P {{}}
          for (var i = 0; i < 8; i++) out.push(new D(i).got, new S(i).got, new N(o(i)).got);"));
}

#[test]
fn constructing_a_proxy_whose_handler_has_accessors_keeps_everything() {
    same("class C { constructor(a) { this.got = show(a); } }
          function H() { return { get construct() { junk(); return undefined; } }; }
          function T() { return { get construct() { junk(); return function (t, args, nt) { junk(); return { got: show(args[0]) }; }; } }; }
          var P = new Proxy(C, H()), Q = new Proxy(C, T());
          for (var i = 0; i < 8; i++) out.push(new P(o(i)).got, new Q(o(i)).got, new (new Proxy(C, H()))(o(i)).got, new (new Proxy(C, T()))(o(i)).got);");
}

const CALL: &str = "function f(a) { return show(a); }
    function H() { return { get apply() { junk(); return undefined; } }; }
    function T() { return { get apply() { junk(); return function (t, self, args) { junk(); return t(args[0]); }; } }; }
    var p = new Proxy(f, H()), q = new Proxy(f, T());";

#[test]
fn calling_a_proxy_keeps_the_arguments() {
    same(&format!("{CALL} for (var i = 0; i < 8; i++) out.push(p(o(i)), q(o(i)));"));
}

#[test]
fn calling_a_proxy_with_spread_keeps_the_arguments() {
    same(&format!("{CALL} for (var i = 0; i < 8; i++) out.push(p(...[o(i)]), q(...[o(i)]));"));
}

#[test]
fn calling_a_proxy_that_nothing_else_refers_to_keeps_its_target() {
    same(&format!("{CALL} function g(i) {{ return function (a) {{ return show(a) + i; }}; }}
          for (var i = 0; i < 8; i++) out.push(new Proxy(g(i), H())(o(i)), new Proxy(g(i), T())(o(i)));"));
}

#[test]
fn calling_a_proxy_keeps_the_receiver() {
    same(&format!("{CALL} var m = new Proxy(function () {{ return show(this); }}, H());
          function r(i) {{ var x = o(i); x.m = m; return x; }}
          for (var i = 0; i < 8; i++) out.push(r(i).m());"));
}

#[test]
fn calling_a_proxy_through_builtins_keeps_the_arguments() {
    same(&format!("{CALL} for (var i = 0; i < 8; i++) out.push(p.apply(null, [o(i)]), p.call(null, o(i)), p.bind(null, o(i))(), Reflect.apply(p, null, [o(i)]), [o(i)].map(x => p(x))[0]);"));
}

// ---- operands of other instructions while they run script

const TEMP: &str = "function key(k) { return { toString: () => { junk(); return k; } }; }
    function acc(x, k, v) { Object.defineProperty(x, k, { enumerable: true, configurable: true, get: () => { junk(); return v; } }); return x; }
    function pass(t) { return new Proxy(t, { get(t, k, r) { t = t; r = null; junk(); return t[k]; }, ownKeys(t) { junk(); return Reflect.ownKeys(t); },
      has(t, k) { junk(); return k in t; }, getOwnPropertyDescriptor(t, k) { junk(); return Reflect.getOwnPropertyDescriptor(t, k); } }); }";

fn temp(src: &str) {
    same(&format!("{TEMP}\nfor (var i = 0; i < 8; i++) {{ {src} }}"));
}

#[test]
fn in_keeps_its_object_while_the_key_is_converted() {
    temp("out.push(key('n') in o(i), key('z') in o(i));");
}

#[test]
fn delete_keeps_its_object_while_the_key_is_converted() {
    temp("out.push(delete o(i)[key('n')]); 'use strict'; out.push(delete Object.freeze(o(i))[key('n')]);");
}

#[test]
fn element_access_keeps_its_operands_while_the_key_is_converted() {
    temp("out.push(o(i)[key('v')]); var r = (o(i)[key('x')] = o(i)); out.push(show(r)); var t = o(i); t[key('n')] += 1; t[key('n')]++; out.push(t.n); [t[key('q')]] = [o(i)]; out.push(show(t.q));");
}

#[test]
fn super_element_access_keeps_its_base_while_the_key_is_converted() {
    same(&format!("{TEMP} class D {{ m() {{ return super[{{ toString: () => {{ Object.setPrototypeOf(D.prototype, null); junk(); return 'z'; }} }}]; }}
            s(i) {{ var r = (super[{{ toString: () => {{ Object.setPrototypeOf(this, D.prototype); Object.setPrototypeOf(D.prototype, null); junk(); return 'z'; }} }}] = o(i)); return show(r); }} }}
          for (var i = 0; i < 8; i++) {{ Object.setPrototypeOf(D.prototype, {{ z: 'z' + i }}); out.push(D.prototype.m.call({{}})); Object.setPrototypeOf(D.prototype, {{ z: 'z' + i }}); out.push(new D().s(i)); }}"));
}

#[test]
fn arguments_access_keeps_the_arguments_while_the_key_is_converted() {
    temp("out.push((function () { return show(arguments[key('0')]) + arguments[key('length')]; })(o(i), i));");
}

#[test]
fn instanceof_keeps_its_operands_while_the_method_is_looked_up() {
    temp("var C = function () {}; out.push(new C() instanceof acc(C, Symbol.hasInstance, undefined));
          var P = C.prototype; out.push(Object.create(P) instanceof acc(Object.setPrototypeOf(C.bind(), null), Symbol.hasInstance, undefined));
          out.push(o(i) instanceof acc({}, Symbol.hasInstance, x => show(x)));");
}

#[test]
fn conversions_keep_their_object_between_methods() {
    temp("out.push(`${{ toString: () => { junk(); return {}; }, valueOf: () => 's' + i }}`);
          out.push(+{ valueOf: () => { junk(); return {}; }, toString: () => '' + i });
          out.push(-acc({ valueOf: () => i + 1 }, Symbol.toPrimitive, undefined));
          out.push(acc({ valueOf: () => i, toString: () => 'x' }, Symbol.toPrimitive, undefined) + acc({ valueOf: () => i }, Symbol.toPrimitive, undefined));");
}

#[test]
fn conversion_of_one_operand_keeps_the_other() {
    temp("out.push({ valueOf: () => { junk(); return i; } } + { valueOf: () => i * 2 }, { valueOf: () => { junk(); return i; } } < { valueOf: () => i * 2 }, { valueOf: () => { junk(); return 7; } } * { valueOf: () => i });");
}

#[test]
fn iteration_keeps_the_iterable_while_its_method_is_looked_up() {
    temp("var it = x => acc(x, Symbol.iterator, function () { var me = this; return { k: 0, next() { return { done: this.k > 1, value: me.n + this.k++ }; } }; });
          out.push([...it(o(i))].join('/')); for (var q of it(o(i))) out.push(q); var [a, b] = it(o(i)); out.push(a + b);");
}

#[test]
fn leaving_an_iteration_keeps_the_iterator_while_return_is_looked_up() {
    temp("var it = () => ({ [Symbol.iterator]: () => acc({ n: i, next: () => ({ done: false, value: 1 }) }, 'return', function () { out.push('r' + this.n); return {}; }) });
          for (var q of it()) break; var [a] = it(); try { for (var q of it()) throw 1; } catch (e) {}");
}

#[test]
fn spreading_an_object_keeps_it_while_its_accessors_run() {
    temp("var s = { ...acc(acc(o(i), 'a', 1), 'b', 2), z: 1 }; out.push(Object.keys(s).join('') + s.b + s.n);
          var { a, ...rest } = acc(acc(o(i), 'a', 1), 'b', 2); out.push(Object.keys(rest).join('') + a);
          out.push(Object.keys({ ...pass(o(i)) }).join(''));");
}

#[test]
fn for_in_keeps_the_object_while_its_traps_run() {
    temp("for (var k in pass(o(i))) out.push(k);
          for (var k in new Proxy({ a: 1 }, { getPrototypeOf() { junk(); return pass(o(i)); } })) out.push(k);");
}

#[test]
fn extending_keeps_the_superclass_while_its_prototype_is_looked_up() {
    temp("var C = class { m() { return 'm' + i; } static s() { return 's' + i; } };
          class D extends pass(class extends C {}) {} out.push(D.s(), new D().m());
          class E extends acc((function () {}).bind(), 'prototype', { m: () => 'p' + i }) {} out.push(E.prototype.m());");
}

const GEN: &str = "function run(g, how, v) { var r = []; r.push(g.next()); try { r.push(g[how](v)); } catch (e) { r.push({ value: e, done: 'e' }); } return r; }";

#[test]
fn delegating_keeps_the_received_value_and_the_result() {
    temp(&format!("{GEN}
          var d = x => ({{ [Symbol.iterator]: () => x }}), g = function* (x) {{ return yield* d(x); }};
          var r = run(g(acc({{ next: () => ({{ done: false, value: 0 }}) }}, 'return', undefined)), 'return', o(i)); out.push(show(r[1].value));
          r = run(g(acc({{ next: () => ({{ done: false, value: 0 }}) }}, 'throw', function (x) {{ return {{ done: true, value: x }}; }})), 'throw', o(i)); out.push(show(r[1].value));
          r = g({{ next: () => acc({{ value: i }}, 'done', true) }}).next(); out.push(r.value);
          r = g({{ next: () => acc(acc({{}}, 'value', o(i)), 'done', false) }}).next(); out.push(show(r.value));"));
}

#[test]
fn async_iteration_keeps_the_iterator_while_next_is_looked_up() {
    temp("(async i => { for await (var x of { [Symbol.asyncIterator]: () => acc({ n: i, k: 0 }, 'next', function () { return { done: !(this.k++ <= 1), value: this.n }; }) }) out.push('a' + x); })(i);
          (async i => { for await (var x of acc({ n: i }, Symbol.asyncIterator, function () { var k = 0, n = this.n; return { next: () => ({ done: k++ > 1, value: n }) }; })) out.push('b' + x); })(i);
          (async function* (i) { yield* { [Symbol.asyncIterator]: () => ({ next: () => acc(acc({}, 'value', i), 'done', true) }) }; out.push('c' + i); })(i).next();");
}

#[test]
fn import_keeps_its_promise_and_options_while_the_specifier_is_converted() {
    temp("import(key('none' + i), acc({}, 'with', acc({}, 'type', 1))).catch(e => out.push(e.name + i));
          import(key('none' + i), 5).then(null, e => out.push(e.name + i));");
}

#[test]
fn proxy_operations_keep_their_target_and_results() {
    temp("var slow = new Proxy({}, { getOwnPropertyDescriptor() { junk(); }, isExtensible(t) { junk(); return true; }, getPrototypeOf(t) { junk(); return null; } });
          out.push(show(new Proxy(slow, { get: () => o(i) }).z));
          out.push(Object.keys({ ...new Proxy({ n: i, v: 1 }, { ownKeys: () => acc(acc({ 1: 'v' }, 0, 'n'), 'length', 2) }) }).join(''));
          out.push({ ...new Proxy({ n: 9 }, { getOwnPropertyDescriptor: () => acc(acc({ configurable: true }, 'value', o(i)), 'enumerable', true) }) }.n);
          for (var k in new Proxy(slow, { ownKeys: () => [], getPrototypeOf: () => ({ ['p' + i]: 1 }) })) out.push(k);
          var b = Object.create(new Proxy({ z: i }, { get: (t, k) => { var r = t[k]; t = null; Object.setPrototypeOf(b, null); junk(); return 'g' + r; } })); out.push(b.z);
          var h = Object.create(new Proxy({ z: i }, { has: (t, k) => { t = null; Object.setPrototypeOf(h, null); junk(); return false; } })); out.push('z' in h);
          var C = function () {}; out.push(Object.create(new Proxy(slow, { getPrototypeOf: () => C.prototype })) instanceof C);");
}

#[test]
fn the_async_context_survives_the_jobs_it_waits_for() {
    for stress in [GC_STRESS_FULL, GC_STRESS_INCREMENTAL] {
        let mut realm = Realm::new();
        realm.gcx.stress = stress;
        realm.eval(&format!("{PRELUDE} Promise.resolve().then(junk).then(junk); (async () => {{ await null; junk(); junk(); }})();"), "ctx.js").unwrap();
        let ctx = realm.new_object();
        realm.async_ctx = crate::value::Value::Object(ctx);
        realm.run_jobs();
        assert!(realm.heap.try_get(ctx).is_some_and(|o| o.props.is_empty()));
        assert_eq!(realm.async_ctx.as_object(), Some(ctx));
    }
}

#[test]
fn spreading_into_an_array_keeps_the_iterator_between_steps() {
    temp("var it = () => ({ [Symbol.iterator]: () => { var k = 0; return { next: () => acc({ value: i + k }, 'done', k++ > 2) }; } });
          out.push([...it()].join('/'), Math.max(...it()), [0, ...it(), ...it()].length);");
}

#[test]
fn iterating_a_delegating_generator_keeps_the_result_it_hands_on() {
    temp("var g = function* () { yield* { [Symbol.iterator]: () => { var k = 0; return { next: () => { var r = { value: o(i + k) }, n = 0, d = k++ > 1; return acc2(r, () => { if (n++) junk(); return d; }); } }; } }; };
          function acc2(x, f) { Object.defineProperty(x, 'done', { get: f }); return x; }
          for (var x of g()) out.push(show(x));");
}

#[test]
fn stepping_an_array_iterator_keeps_the_array_while_its_length_is_read() {
    temp("var n = 0, inner = false, it, len = () => { if (n++ === 1) { inner = true; it.next(); inner = false; junk(); } return inner ? 0 : 2; };
          it = (() => [][Symbol.iterator].call(Object.defineProperty({ 0: 'a' + i, 1: 'b' + i }, 'length', { get: len })))();
          var r = []; for (var x of it) r.push(x); out.push(r.join('/'));");
}

#[test]
fn array_methods_keep_the_wrapper_of_a_primitive_receiver() {
    temp("Object.defineProperty(Number.prototype, 'length', { configurable: true, get: () => { junk(); return 1; } }); Object.defineProperty(Number.prototype, 0, { configurable: true, get: () => 'e' });
          out.push([].map.call(i, (e, k, a) => e + typeof a + (a + 1)).join(), [].reduce.call(i, (r, e, k, a) => r + e + a, 's'), [].filter.call(i, (e, k, a) => a + 1 > 0).join());
          delete Number.prototype.length; delete Number.prototype[0];");
}

/// What a built-in returns stays alive while the work that it asked for runs.
#[test]
fn the_result_of_a_builtin_survives_the_work_after_it() {
    for stress in [GC_STRESS_FULL, GC_STRESS_INCREMENTAL] {
        let mut realm = Realm::new();
        let f = realm.new_native_function("make", 0, |realm, _, _| {
            crate::realm::request_post_native();
            let o = realm.new_object();
            realm.define_property(o, "n", crate::Value::Number(7.0), crate::heap::ALL);
            Ok(crate::Value::Object(o))
        });
        realm.set_gc_safe(f);
        realm.define_global("make", crate::Value::Object(f));
        realm.eval(PRELUDE, "operand_gc.js").unwrap();
        realm.post_native = Some(|realm| {
            let hook = realm.post_native.take();
            realm.eval("for (var i = 0; i < 20; i++) junk(); 0", "operand_gc.js").unwrap();
            realm.post_native = hook;
        });
        realm.gcx.stress = stress;
        let r = realm.eval("make().n", "operand_gc.js").map_err(|e| realm.error_to_string(&e));
        assert_eq!(r.unwrap().as_number(), Some(7.0));
    }
}

// ---- values defined or stored while a proxy is asked

#[test]
fn defining_a_field_on_a_proxy_keeps_its_value() {
    temp("class A { constructor(p) { return p; } } class B extends A { f = o(i); ['g' + i] = o(i + 1); }
          var b = new B(new Proxy({}, acc({}, 'defineProperty', undefined))); out.push(show(b.f), show(b['g' + i]));");
}

#[test]
fn mapping_into_a_proxy_keeps_the_mapped_value() {
    temp("class L extends Array { static get [Symbol.species]() { return function () { return new Proxy([], acc({}, 'defineProperty', undefined)); }; } }
          var r = L.from([1, 2]).map((x) => o(i + x)); out.push(show(r[0]), show(r[1]));");
}

#[test]
fn a_strict_assignment_keeps_its_value_while_the_global_is_asked_for_the_name() {
    temp("if (!i) Object.setPrototypeOf(globalThis, new Proxy(Object.getPrototypeOf(globalThis), { has(t, k) { if (k !== 'late') return k in t; junk(); return true; } }));
          (function () { 'use strict'; late = o(i); })(); out.push(show(globalThis.late)); delete globalThis.late;");
}

// ---- a value assigned inside `with` that only the instruction has

const ASKED: &str = "var p = new Proxy({}, { has(t, k) { if (k !== 'x' && k !== 'y') return false; junk(); return true; } });";

#[test]
fn the_value_of_a_loop_head_inside_with_is_kept() {
    same(&format!("{ASKED} function* g() {{ for (var i = 0; i < 8; i++) yield o(i); }}
          with (p) {{ for (x of g()) out.push(show(p.x)); }}"));
}

#[test]
fn the_rest_of_an_object_pattern_inside_with_is_kept() {
    same(&format!("{ASKED} for (var i = 0; i < 8; i++) {{ with (p) {{ ({{ ...x }} = o(i)); }} out.push(show(p.x)); }}"));
}

#[test]
fn a_member_of_an_object_pattern_with_a_rest_inside_with_is_kept() {
    same(&format!("{ASKED} for (var i = 0; i < 8; i++) {{ with (p) {{ ({{ ['a']: x, ...y }} = {{ get a() {{ return o(i); }}, get n() {{ return i; }} }}); }} out.push(show(p.x) + p.y.n); }}"));
}
