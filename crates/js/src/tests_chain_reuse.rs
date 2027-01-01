//! A property access that was remembered for a prototype chain is looked up again when the objects
//! of that chain are gone and their table entries belong to other objects.

use crate::realm::Realm;

/// `first()` uses `site` with a chain that only it has, and returns the prototype; `make(i)` makes the
/// prototype of a new chain, with which `second(p, i)` uses `site` and returns what is wrong, or nothing. Calls with other shapes of receiver come
/// between when `many` is set.
fn looked_up_again(program: &str) {
    let mut wrong = Vec::new();
    for jit in [None, Some(0), Some(3)] {
        if jit.is_some() && !cfg!(feature = "jit") {
            continue;
        }
        for many in [false, true] {
            let mut realm = Realm::new();
            #[cfg(feature = "jit")]
            match jit {
                Some(t) => realm.set_jit(true, t),
                None => realm.set_jit(false, 0),
            }
            let source = format!(
                "var kept = [], others = [], n = 0, lasting = {{}};
                 for (let i = 0; i < 24; i++) others.push(() => {{ const o = Object.create(null); o['s' + i] = 1; return o; }});
                 {program}
                 function other() {{ if ({many}) site(others[n++ % 24]()); }}
                 function start() {{ var p; for (var i = 0; i < 300; i++) {{ other(); p = first(p); }} return p; }}
                 function again() {{ for (var i = 0; i < 4000; i++) kept.push(make(i));
                     for (i = 0; i < 4000; i++) {{ other(); var w = second(kept[i], i); if (w !== undefined) return i + ': ' + w; }} return 'right'; }}
                 second(make(0), 0);"
            );
            realm.eval(&source, "chain.js").unwrap();
            for round in 0..3 {
                realm.gc();
                let gone = realm.eval("start()", "chain.js").unwrap().as_object().unwrap();
                let _ = realm.eval("0", "chain.js");
                realm.gc();
                assert!(realm.heap.try_get_cached(gone).is_none(), "still alive: nothing is tested");
                let answer = realm.eval("again()", "chain.js").unwrap();
                let answer = answer.as_str().unwrap().to_rust_string();
                if answer != "right" {
                    wrong.push(format!("compiler {jit:?}, many shapes {many}, round {round}: {answer}"));
                } else {
                    assert!(realm.heap.try_get_cached(gone).is_some() || std::env::var_os("RH_GC_QUARANTINE").is_some(), "the entry was not used again: nothing is tested");
                }
                let _ = realm.eval("kept = []", "chain.js");
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_property_that_was_missing_is_found_on_a_new_chain() {
    looked_up_again(
        "function site(o) { return o.k; }
         function first(p) { p = p || { z: 1 }; if (site(Object.create(p)) !== undefined) throw 1; return p; }
         function make(i) { return { k: i }; }
         function second(p, i) { var got = site(Object.create(p)); if (got !== i) return String(got); }",
    );
}

#[test]
fn a_property_of_a_deep_chain_is_read_from_a_new_chain() {
    looked_up_again(
        "lasting.k = 'old';
         function site(o) { return o.k; }
         function first(p) { p = p || Object.create(Object.create(lasting)); if (site(Object.create(p)) !== 'old') throw 1; return p; }
         function make(i) { return { k: i }; }
         function second(p, i) { var got = site(Object.create(p)); if (got !== i) return String(got); }",
    );
}

#[test]
fn a_property_is_not_added_below_a_new_setter() {
    looked_up_again(
        "var called = '', fresh = { set(v) { called = 'new'; } }, like = {}; like.k = 1; // (keeps the shape)
         function site(o) { o.k = 1; }
         function first(p) { p = p || Object.create({ z: 1 }); site(Object.create(p)); return p; }
         function make() { return Object.defineProperty({}, 'k', fresh); }
         function second(p) { var o = Object.create(p); called = 'none'; site(o);
           if (called !== 'new' || Object.keys(o).length) return 'setter ' + called + ', keys ' + Object.keys(o); }",
    );
}

#[test]
fn a_property_is_not_added_below_a_new_read_only_one() {
    looked_up_again(
        "var fixed = { value: 'fixed' }, like = {}; like.k = 1; // (keeps the shape)
         function site(o) { o.k = 1; }
         function first(p) { p = p || Object.create({ z: 1 }); site(Object.create(p)); return p; }
         function make() { return Object.defineProperty({}, 'k', fixed); }
         function second(p) { var o = Object.create(p); site(o);
           if (o.k !== 'fixed') return String(o.k); }",
    );
}

#[test]
fn the_setter_of_a_new_chain_is_called() {
    looked_up_again(
        "var called = '', fresh = { set(v) { called = 'new'; } };
         Object.defineProperty(lasting, 'k', { set(v) { called = 'old'; } });
         function site(o) { o.k = 1; }
         function first(p) { p = p || Object.create(Object.create(lasting)); site(Object.create(p)); return p; }
         function make() { return Object.defineProperty({}, 'k', fresh); }
         function second(p) { called = 'none'; site(Object.create(p));
           if (called !== 'new') return called; }",
    );
}
