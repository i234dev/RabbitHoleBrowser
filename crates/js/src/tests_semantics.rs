//! Scope and expression regressions reduced from standard conformance cases.
use crate::Realm;

fn evaluate(source: &str) -> String {
    let mut realm = Realm::new();
    // Jobs can collect the completion value (notably the deferred
    // toString objects used by the async cases), so keep it in the root set.
    let result = match realm.eval(source, "semantics.js") {
        Ok(value) => Ok(realm.root(value)),
        Err(error) => Err(realm.root(error)),
    };
    realm.run_jobs();
    match result {
        Ok(value) => realm.to_rust_string(value.value()).unwrap(),
        Err(error) => panic!("{} threw: {}", source, realm.error_to_string(&error.value())),
    }
}

#[test]
fn annexb_block_functions_can_replace_implicit_arguments() {
    for parameters in ["", "x"] {
        let source = format!(r#"
          (function({parameters}) {{
            const original=arguments;
            let inside;
            {{ inside=arguments(); function arguments(){{return 'block';}} }}
            return [Object.prototype.toString.call(arguments),arguments===original,inside].join(':');
          }})()
        "#);
        assert_eq!(evaluate(&source), "[object Function]:false:block", "params={parameters}");
    }
}

#[test]
fn annexb_arguments_copies_respect_body_functions_and_formal_parameters() {
    for (parameters, actual, expected) in [
        ("", "", "block"),
        ("...rest", "", "block"),
        ("{x}", "{}", "block"),
        ("[x]", "[]", "block"),
        ("x=1", "", "block"),
        ("{x=1}", "{}", "block"),
        ("[x=1]", "[]", "block"),
        ("{['x']:x}", "{}", "block"),
    ] {
        let source = format!(r#"
          (function({parameters}) {{
            function arguments() {{return 'top';}}
            {{ function arguments(){{return 'block';}} }}
            return arguments();
          }})({actual})
        "#);
        assert_eq!(evaluate(&source), expected, "params={parameters}");
    }
    assert_eq!(evaluate("(function(arguments){ { function arguments(){return 'block';} } return arguments; })('parameter')"), "parameter");
    assert_eq!(evaluate("(function({arguments}){ { function arguments(){return 'block';} } return arguments; })({arguments:'pattern'})"), "pattern");
    assert_eq!(evaluate("(function(arguments='default'){ { function arguments(){return 'block';} } return arguments; })()"), "default");
    assert_eq!(evaluate("(function(){let arguments='lexical'; {function arguments(){return 'block';}} return arguments;})()"), "lexical");
}

#[test]
fn exponentiation_accepts_update_expressions_with_right_associativity() {
    for (expression, initial, expected) in [
        ("--base ** 2", 4, "9:3"),
        ("++base ** 2", 4, "25:5"),
        ("base++ ** 2", 4, "16:5"),
        ("base-- ** 2", 4, "16:3"),
        ("--base ** --base ** 2", 4, "81:2"),
        ("++base ** ++base ** 2", 2, "43046721:4"),
        ("base++ ** base++ ** 2", 4, "1125899906842624:6"),
    ] {
        let source = format!("var base={initial}; [({expression}),base].join(':')");
        assert_eq!(evaluate(&source), expected, "expression={expression}");
    }
}

#[test]
fn exponentiation_rejects_unparenthesized_unary_bases() {
    for expression in ["-base ** 2", "+base ** 2", "!base ** 2", "typeof base ** 2", "-++base ** 2", "void base++ ** 2"] {
        assert!(crate::parser::parse_program(expression, false).is_err(), "accepted {expression}");
    }
    assert_eq!(evaluate("var base=4; [(-base) ** 2, base ** -2, ++base ** -2].join(':')"), "16:0.0625:0.04");
}

#[test]
fn for_using_iterable_observes_head_binding_tdz() {
    for declaration in ["using", "await using"] {
        let source = format!(r#"
          var outcome='pending';
          async function check() {{
            let resource=[null];
            let error='none';
            try {{ for ({declaration} resource of resource) {{}} }}
            catch(e) {{ error=e.name; }}
            return error+':'+resource.length;
          }}
          check().then(value=>{{outcome=value;}});
          ({{toString(){{return outcome;}}}})
        "#);
        assert_eq!(evaluate(&source), "ReferenceError:1", "declaration={declaration}");
    }
}

#[test]
fn for_using_iterable_closure_keeps_the_uninitialized_head_binding() {
    for declaration in ["using", "await using"] {
        let source = format!(r#"
          var outcome='pending';
          async function check() {{
            let resource='outer';
            let read;
            for ({declaration} resource of (read=()=>resource,[null])) {{}}
            try {{ read(); return 'no error'; }}
            catch(e) {{ return e.name+':'+resource; }}
          }}
          check().then(value=>{{outcome=value;}});
          ({{toString(){{return outcome;}}}})
        "#);
        assert_eq!(evaluate(&source), "ReferenceError:outer", "declaration={declaration}");
    }
}

#[test]
fn for_using_disposes_once_and_preserves_iteration_closures_on_continue_and_break() {
    for (loop_kind, declaration) in [("for", "using"), ("for", "await using"), ("for await", "using"), ("for await", "await using")] {
        let source = format!(r#"
          var outcome='pending';
          async function check() {{
            const events=[], reads=[];
            const resources=[1,2,3].map(id=>({{
              id,
              [Symbol.dispose](){{events.push(this.id);}},
              [Symbol.asyncDispose](){{events.push(this.id);return Promise.resolve();}}
            }}));
            {loop_kind} ({declaration} resource of resources) {{
              reads.push(()=>resource.id);
              if (resource.id===1) continue;
              break;
            }}
            return events.join(',')+':'+reads.map(read=>read()).join(',');
          }}
          check().then(value=>{{outcome=value;}});
          ({{toString(){{return outcome;}}}})
        "#);
        assert_eq!(evaluate(&source), "1,2:1,2", "{loop_kind} ({declaration})");
    }
}

#[test]
fn duplicate_parameter_last_missing_argument_overwrites_earlier_value() {
    for (actual, expected) in [("1,2", "undefined"), ("1,2,3,4", "4"), ("1,2,3,undefined", "undefined"), ("", "undefined")] {
        assert_eq!(evaluate(&format!("(function(x,a,b,x){{return x;}})({actual})")), expected);
        assert_eq!(evaluate(&format!("(function(x,a,b,x){{return ()=>x;}})({actual})()")), expected);
    }
    assert_eq!(evaluate("(function(x,a,b,x){x=5;return [x,arguments[0],arguments.length].join(':');})(1,2)"), "5:1:2");
}

#[test]
fn anonymous_class_static_fields_resolve_the_outer_binding_in_its_tdz() {
    for reference in ["Outer", "eval('Outer')"] {
        let source = format!(r#"
          (function() {{
            try {{ let Outer=class {{static field={reference};}}; return 'no error'; }}
            catch(e) {{ return e.name; }}
          }})()
        "#);
        assert_eq!(evaluate(&source), "ReferenceError", "reference={reference}");
    }
}

#[test]
fn inferred_class_names_preserve_outer_closures_and_explicit_class_bindings() {
    for reference in ["Outer", "eval('Outer')"] {
        let source = format!(r#"
          (function() {{
            let Outer=class {{static read=()=>{reference};}};
            const Original=Outer, name=Outer.name;
            Outer=null;
            return [name,Original.read()===null].join(':');
          }})()
        "#);
        assert_eq!(evaluate(&source), "Outer:true", "reference={reference}");
    }
    assert_eq!(evaluate(r#"
      (function(){
        let Outer=class Inner {static read=()=>Inner;};
        const Original=Outer, name=Outer.name;
        Outer=null;
        return [name,Original.read()===Original].join(':');
      })()
    "#), "Inner:true");
    assert_eq!(evaluate(r#"
      (function(){
        class Outer {static read=()=>Outer;}
        const Original=Outer;
        Outer=null;
        return Original.read()===Original;
      })()
    "#), "true");
}

#[test]
fn var_arguments_reuses_the_implicit_object_before_its_initializer() {
    assert_eq!(evaluate("(function(){return typeof arguments;var arguments='later';})(1,2)"), "object");
    assert_eq!(evaluate("(function(){var arguments;return ()=>arguments[0];})(42)()"), "42");
    assert_eq!(evaluate("(function(a=1){var arguments;return arguments.length;})(1,2)"), "2");
    assert_eq!(evaluate("(function(a){var arguments;arguments[0]=7;return a;})(1)"), "7");
    assert_eq!(evaluate("(function(){var arguments=['replacement'];return arguments[0];})(42)"), "replacement");
}

#[test]
fn var_arguments_respects_explicit_parameter_and_body_bindings() {
    assert_eq!(evaluate("(function(arguments){var arguments;return arguments;})('parameter')"), "parameter");
    assert_eq!(evaluate("(function({arguments}){var arguments;return arguments;})({arguments:'pattern'})"), "pattern");
    assert_eq!(evaluate("(function(){var arguments;function arguments(){return 'function';}return arguments();})()"), "function");
    assert_eq!(evaluate("(function(){const original=arguments;return [((arguments)=>{var arguments;return arguments;})('arrow'),arguments===original].join(':');})(1)"), "arrow:true");
}

#[test]
fn string_literal_expression_continues_across_line_terminators() {
    for whitespace in ["\t", "\u{b}", "\u{c}", " ", "\u{a0}", "\n", "\r", "\u{2028}", "\u{2029}", "\t\u{b}\u{c} \u{a0}\n\r\u{2028}\u{2029}"] {
        assert_eq!(evaluate(&format!("'MAX_VALUE'{whitespace}in{whitespace}Number")), "true", "whitespace={whitespace:?}");
    }
}

#[test]
fn use_strict_is_a_directive_only_when_it_is_the_whole_statement() {
    assert_eq!(evaluate("(function(){'use strict'\n+1;return this===globalThis;})()"), "true");
    assert_eq!(evaluate("(function(){'use strict'\n[0];return this===globalThis;})()"), "true");
    assert_eq!(evaluate("(function(a,a){'use strict'\n+1;return a;})(1,2)"), "2");
    assert_eq!(evaluate("(function(){'use strict'\n;return this===undefined;})()"), "true");
    assert!(crate::parser::parse_program("'\\1';'use strict';", false).is_err());
    assert!(crate::parser::parse_program("'\\1'\n+1;'use strict';", false).is_ok());
}

/// Plain functions get their `prototype` object on first need; every way
/// of observing it must see the object the function was created with.
#[test]
fn function_prototype_created_on_demand_is_observably_eager() {
    let cases: &[(&str, &str)] = &[
        // Key order and attributes.
        ("function f(){} Reflect.ownKeys(f).join()", "length,name,prototype"),
        ("function f(){} f.x=1; Object.getOwnPropertyNames(f).join()", "length,name,prototype,x"),
        ("function f(){} Object.defineProperty(f,'y',{value:2}); Reflect.ownKeys(f).join()", "length,name,prototype,y"),
        ("function f(){} delete f.name; Reflect.ownKeys(f).join()", "length,prototype"),
        ("function f(){} delete f.length; f.z=1; Reflect.ownKeys(f).join()", "name,prototype,z"),
        ("function f(){} var d=Object.getOwnPropertyDescriptor(f,'prototype'); [d.writable,d.enumerable,d.configurable,typeof d.value].join()", "true,false,false,object"),
        // Identity, constructor link, realm prototype.
        ("function f(){} f.prototype===f.prototype && f.prototype.constructor===f && Object.getPrototypeOf(f.prototype)===Object.prototype", "true"),
        ("function f(){} var o=new f(); Object.getPrototypeOf(o)===f.prototype", "true"),
        ("function f(){} var o=new f(); o instanceof f", "true"),
        ("function f(){} ({}) instanceof f", "false"),
        ("function f(){} 'prototype' in f && f.hasOwnProperty('prototype') && Object.hasOwn(f,'prototype')", "true"),
        ("function f(){} var o=Object.create(f); [o.prototype===f.prototype, 'prototype' in o].join()", "true,true"),
        ("function f(){} var o=Object.create(f); o.prototype=5; [o.prototype, typeof f.prototype, Object.getOwnPropertyNames(o).join()].join()", "5,object,prototype"),
        // Stores and deletes.
        ("function f(){} f.prototype={a:1}; new f().a", "1"),
        ("function f(){} f.prototype=7; Object.getPrototypeOf(new f())===Object.prototype", "true"),
        ("function f(){} [delete f.prototype, 'prototype' in f].join()", "false,true"),
        ("'use strict'; function f(){} Object.freeze(f); Object.isFrozen(f) && Object.getOwnPropertyDescriptor(f,'prototype').writable===false", "true"),
        ("function f(){} Object.preventExtensions(f); [Object.isFrozen(f), typeof f.prototype, Object.isExtensible(f)].join()", "false,object,false"),
        ("function f(){} Object.seal(f); Object.getOwnPropertyDescriptor(f,'prototype').configurable", "false"),
        // Enumeration and inline caches.
        ("function f(){} var k=[]; for (var p in f) k.push(p); k.length + ':' + Object.keys(f).length", "0:0"),
        ("function mk(){ return function(){}; } var r=[]; for (var i=0;i<20;i++){ var g=mk(); r.push(g.length, g.name===''); if (i%3==0) r.push(typeof g.prototype); } r.join().length > 0 && mk().prototype !== mk().prototype", "true"),
        ("function mk(){ return function(){}; } var s=0; for (var i=0;i<50;i++){ var g=mk(); g.k=i; s+=g.k; if (i>40) s+=Object.keys(g).length; } s", "1234"),
        ("function mk(){ return function(){}; } var ok=true; for (var i=0;i<50;i++){ var g=mk(); var p=g.prototype; ok = ok && p.constructor===g && Reflect.ownKeys(g).join()==='length,name,prototype'; } ok", "true"),
        ("var fs=[]; for (var i=0;i<30;i++) fs.push(function(){}); fs.map(function(f,i){ return i%2 ? f.prototype.constructor===f : f.call.length; }).join().length > 0 && fs.every(function(f){ return Reflect.ownKeys(f).length===3; })", "true"),
        // Names set from keys keep the function lazy but observable.
        ("var o={['k'+1]: function(){}}; [o.k1.name, Reflect.ownKeys(o.k1).join()].join(':')", "k1:length,name,prototype"),
        // Private fields stamped on a function through a returning base.
        ("class B { constructor(o){ return o; } } class S extends B { #x=1; static has(o){ return #x in o; } } var f=function(){}; new S(f); [S.has(f), Reflect.ownKeys(f).join()].join(':')", "true:length,name,prototype"),
        // Generators keep their eager prototype; arrows and methods have none.
        ("function* g(){} [Object.getPrototypeOf(g.prototype)===Object.getPrototypeOf(g).prototype, (()=>1).hasOwnProperty('prototype'), ({m(){}}).m.hasOwnProperty('prototype')].join()", "true,false,false"),
    ];
    for (src, want) in cases {
        assert_eq!(evaluate(src), *want, "{src}");
    }
}

#[test]
fn property_descriptors_read_inherited_and_accessor_fields() {
    // Plain literals, then fields from Object.prototype, getters and
    // other prototypes: every field is read through [[HasProperty]] /
    // [[Get]] in specification order.
    let source = r#"
      const log = [];
      const o = {};
      Object.defineProperty(o, 'a', { value: 1, enumerable: true });
      const d1 = JSON.stringify(Object.getOwnPropertyDescriptor(o, 'a'));
      Object.prototype.enumerable = true;
      Object.defineProperty(o, 'b', { value: 2 });
      delete Object.prototype.enumerable;
      const d2 = Object.getOwnPropertyDescriptor(o, 'b').enumerable;
      const desc = { get value() { log.push('value'); return 3; }, get writable() { log.push('writable'); return true; }, get enumerable() { log.push('enumerable'); return 0; } };
      Object.defineProperty(o, 'c', desc);
      const d3 = JSON.stringify(Object.getOwnPropertyDescriptor(o, 'c'));
      Object.defineProperty(o, 'd', Object.create({ get: function () { return 4; } }));
      const d4 = o.d;
      let e1 = '';
      try { Object.defineProperty(o, 'e', { get: 1 }); } catch (e) { e1 = e.constructor.name; }
      let e2 = '';
      try { Object.defineProperty(o, 'f', { get() {}, value: 1 }); } catch (e) { e2 = e.constructor.name; }
      const arr = [];
      arr.value = 5;
      Object.defineProperty(o, 'g', arr);
      [d1, d2, log.join(), d3, d4, e1, e2, o.g].join('|')
    "#;
    assert_eq!(
        evaluate(source),
        r#"{"value":1,"writable":false,"enumerable":true,"configurable":false}|true|enumerable,value,writable|{"value":3,"writable":true,"enumerable":false,"configurable":false}|4|TypeError|TypeError|5"#
    );
}

#[test]
fn shapes_sharing_a_key_chain_find_only_their_own_keys() {
    // Objects built through the same transitions share the key vector
    // and its index; branches and deletions start their own.
    let source = r#"
      const make = (n, tag) => { const o = {}; for (let i = 0; i < n; i++) o['k' + i] = tag + i; return o; };
      const big = make(40, 'b');
      const small = make(12, 's');
      const out = [];
      out.push('k30' in small, small.k11, big.k39, Object.keys(small).length);
      delete big.k39;
      big.other = 1;
      const again = make(40, 'a');
      out.push('k39' in big, big.other, again.k39, 'other' in again);
      const branch = make(20, 'x');
      branch.z = 'z';
      out.push(branch.z, 'z' in make(30, 'y'), make(30, 'y').k25);
      out.join()
    "#;
    assert_eq!(evaluate(source), "false,s11,b39,12,false,1,a39,false,z,false,y25");
}

#[test]
fn arrows_in_functions_of_a_derived_constructor_have_the_function_s_this() {
    let run = |body: &str| evaluate(&format!(
        "var r = []; class A {{ constructor() {{ this.k = 'A'; }} }} \
         class B extends A {{ constructor() {{ super(); this.k = 'B'; const o = {{ k: 'o' }}; {body} }} }} new B(); r.join()"
    ));
    // (Each function is compiled at its first call, its arrows after it.)
    assert_eq!(run("function f() { const n = () => this.k; return n(); } r.push(f.call(o));"), "o");
    assert_eq!(run("const f = function () { return (() => () => this.k)()(); }; r.push(f.call(o));"), "o");
    assert_eq!(run("function f() { return eval('this.k') + (() => eval('this.k'))(); } r.push(f.call(o));"), "oo");
    assert_eq!(run("const m = { k: 'm', g() { return (() => this.k)(); } }; r.push(m.g());"), "m");
    assert_eq!(run("class C { constructor() { this.k = 'C'; } y = 'y'; x = (() => this.y)(); g() { return (() => this.k)(); } static s() { return (() => this === C)(); } } const c = new C(); r.push(c.x, c.g(), C.s());"), "y,C,true");
    assert_eq!(run("const p = () => { function f() { return (() => this.k)(); } return f.call(o); }; r.push(p());"), "o");
    // The constructor's own arrows keep its `this`, those within a function called before super() too.
    assert_eq!(run("r.push((() => (() => this.k)())(), eval('(() => this.k)()'));"), "B,B");
    assert_eq!(evaluate(
        "var r = []; class A {} class B extends A { constructor() { const o = { k: 'o' }; function f() { return (() => this.k)(); } r.push(f.call(o)); \
         const g = () => { super(); this.k = 'B'; }; g(); r.push((() => this.k)(), f.call(o)); } } new B(); r.join()"), "o,B,o");
}
