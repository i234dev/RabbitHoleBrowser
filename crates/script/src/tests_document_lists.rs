//! `document.forms` and the like are one live object each, right after any
//! change; `getElementsByName` and missing globals follow the DOM.
use crate::tests::{run, setup};

/// Compares every list with a walk over the document, by identity.
const CHECK: &str = r#"
    globalThis.walk = (test) => {
        const out = [];
        (function go(n) { for (let c = n.firstChild; c; c = c.nextSibling) { if (c.nodeType === 1 && test(c)) out.push(c); go(c); } })(document);
        return out;
    };
    globalThis.tests = {
        forms: (e) => e.localName === 'form', images: (e) => e.localName === 'img', scripts: (e) => e.localName === 'script',
        embeds: (e) => e.localName === 'embed', anchors: (e) => e.localName === 'a' && e.hasAttribute('name'),
        links: (e) => (e.localName === 'a' || e.localName === 'area') && e.hasAttribute('href'),
    };
    globalThis.kept = {};
    for (const k in tests) kept[k] = document[k];
    globalThis.check = (what) => {
        const same = (a, b) => a.length === b.length && b.every((e, i) => a[i] === e);
        for (const k in tests) {
            const want = walk(tests[k]);
            // The kept object without asking the document again, and then through it.
            if (kept[k].length !== want.length || !want.every((e, i) => kept[k].item(i) === e)) console.log(what + ': kept ' + k);
            if (document[k] !== kept[k]) console.log(what + ': another object for ' + k);
            if (!same(document[k], want)) console.log(what + ': ' + k);
            if (!same([...document[k]], want)) console.log(what + ': iterating ' + k);
        }
        for (const n of ['one', 'two', 'three', '', 'nobody']) {
            if (!same(document.getElementsByName(n), walk((e) => e.getAttribute('name') === n))) console.log(what + ': name ' + n);
        }
        for (const n of ['one', 'two', 'three']) {
            const want = walk((e) => e.localName === 'form' && (e.id === n || e.getAttribute('name') === n))[0];
            if (document.forms[n] !== want) console.log(what + ': forms.' + n);
            if (document.forms.namedItem(n) !== (want || null)) console.log(what + ': namedItem ' + n);
        }
    };
"#;

const PAGE: &str = "<body><div id=box><form name=one></form><p><form id=two></form></p></div><a name=one>1</a><a href=x>2</a><img name=two><div id=other></div></body>";

#[test]
fn document_lists_are_one_live_object_each_after_every_change() {
    let (mut env, mut host) = setup(PAGE);
    let out = run(
        &mut env,
        &mut host,
        &(CHECK.to_string()
            + r#"
        check('start');
        const box = document.getElementById('box'), other = document.getElementById('other');
        const first = document.forms[0];
        first.setAttribute('name', 'three'); check('name changed');
        first.removeAttribute('name'); check('name removed');
        first.id = 'one'; check('id set');
        first.name = 'one'; check('name by property');
        other.appendChild(first); check('moved');
        box.insertBefore(first, box.firstChild); check('moved back');
        box.remove(); check('subtree removed');
        other.appendChild(box); check('subtree back');
        other.innerHTML = '<form name=three><input name=one></form><a href=y name=two>3</a><embed name=one>'; check('innerHTML');
        other.outerHTML = '<div id=other><form></form></div>'; check('outerHTML');
        document.body.insertAdjacentHTML('beforeend', '<area href=z><img name=three>'); check('insertAdjacentHTML');
        document.links[0].removeAttribute('href'); check('href removed');
        document.body.replaceChildren(); check('emptied');
        const f = document.createElement('form'); f.name = 'two'; check('made, not inserted');
        document.body.append(f, f.cloneNode(true)); check('appended with a clone');
        f.remove(); f.name = 'one'; document.body.prepend(f); check('renamed while out');
        const host = document.createElement('div'); document.body.append(host);
        host.attachShadow({ mode: 'open' }).innerHTML = '<form name=three></form>'; check('in a shadow tree');
        const s = document.createElement('script'); s.type = 'x'; document.body.append(s); check('script');
        console.log('end');
    "#),
    );
    assert_eq!(out, ["end"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// 500 steps, 50 to a script: the time a script may take is for each of them,
/// and all in one were too much for a slow machine.
#[test]
fn random_changes_keep_the_document_lists_right() {
    let (mut env, mut host) = setup(PAGE);
    let start = CHECK.to_string()
        + r#"
        globalThis.seed = 7; globalThis.rnd = (n) => (seed = (seed * 48271) % 2147483647) % n;
        globalThis.names = ['one', 'two', 'three', '']; globalThis.tags = ['form', 'a', 'img', 'embed', 'area', 'div', 'input'];
        globalThis.out = [];
        globalThis.steps = (from, to) => { for (let i = from; i < to; i++) {
            const all = [...document.body.querySelectorAll('*')], e = all.length ? all[rnd(all.length)] : null;
            const place = e && rnd(3) ? e : document.body;
            const k = rnd(8);
            if (k < 3) { const n = document.createElement(tags[rnd(tags.length)]); if (rnd(2)) n.setAttribute('name', names[rnd(4)]); if (rnd(2)) n.setAttribute('href', 'x'); place.append(n); }
            else if (k === 3 && e) { e.remove(); out.push(e); }
            else if (k === 4 && out.length) place.prepend(out.splice(rnd(out.length), 1)[0]);
            else if (k === 5 && e) rnd(2) ? e.setAttribute('name', names[rnd(4)]) : e.removeAttribute('name');
            else if (k === 6 && e && !e.contains(place)) place.append(e);
            else if (k === 7 && e) rnd(2) ? e.id = names[rnd(3)] : e.toggleAttribute('href');
            check('step ' + i);
        } };
        console.log('ready');
    "#;
    assert_eq!(run(&mut env, &mut host, &start), ["ready"]);
    for from in (0..500).step_by(50) {
        let to = from + 50;
        let out = run(&mut env, &mut host, &format!("steps({from}, {to}); console.log('done ' + {to});"));
        assert_eq!(out, [format!("done {to}")]);
    }
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn document_lists_stay_through_collection_and_are_private() {
    let (mut env, mut host) = setup(PAGE);
    run(&mut env, &mut host, "document.forms.mark = 5; void 0;");
    host.gc();
    let out = run(&mut env, &mut host, "console.log(document.forms.mark, document.forms.length); console.log(Object.getOwnPropertySymbols(document).length, Object.getOwnPropertyNames(document).filter((n) => n === 'forms').length);");
    assert_eq!(out, ["5 2", "0 0"]);
}

#[test]
fn get_elements_by_name_is_a_live_node_list_of_html_elements() {
    let (mut env, mut host) = setup("<body><div id=box><input name=x id=a></div><input name=y id=b><svg><rect name=x id=s></rect></svg></body>");
    let out = run(
        &mut env,
        &mut host,
        r#"
        const list = document.getElementsByName('x');
        const ids = () => { const out = []; for (let i = 0; i < list.length; i++) out.push(list[i].id); return out.join(); };
        console.log(list instanceof NodeList, list instanceof HTMLCollection, Object.prototype.toString.call(list), typeof list.namedItem, typeof list.forEach);
        console.log(document.getElementsByName('x') === list, document.getElementsByName('y') === list);
        console.log(ids(), list.a);
        const box = document.getElementById('box'), a = document.getElementById('a'), b = document.getElementById('b');
        const c = document.createElement('input'); c.id = 'c'; c.name = 'x';
        box.append(c); console.log(ids());
        document.body.prepend(c); console.log(ids());
        c.remove(); console.log(ids(), list.item(1));
        b.setAttribute('name', 'x'); console.log(ids());
        b.name = 'z'; console.log(ids());
        b.name = 'x'; console.log(ids());
        b.setAttribute('name', 'X'); console.log(ids());
        b.setAttribute('name', 'x'); console.log(ids());
        b.removeAttribute('name'); console.log(ids());
        const svg = document.createElementNS('http://www.w3.org/2000/svg', 'a'); svg.setAttribute('name', 'x'); box.append(svg); console.log(ids());
        a.removeAttribute('name'); console.log(list.length, list.item(0), list[0]);
        const empty = document.getElementsByName('');
        console.log(empty.length);
        b.setAttribute('name', ''); console.log(empty.length, empty[0].id);
    "#,
    );
    assert_eq!(
        out,
        [
            "true false [object NodeList] undefined function",
            "true false",
            "a undefined",
            "a,c",
            "c,a",
            "a null",
            "a,b",
            "a",
            "a,b",
            "a",
            "a,b",
            "a",
            "a",
            "0 null undefined",
            "0",
            "1 b",
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn get_elements_by_name_shrinks_while_iterated_and_keeps_its_object() {
    let (mut env, mut host) = setup("<body><a name=k id=one></a><a name=k id=two></a><a name=k id=three></a></body>");
    let out = run(
        &mut env,
        &mut host,
        r#"
        const k = document.getElementsByName('k');
        k.mark = 5;
        const seen = [];
        for (const e of k) { seen.push(e.id); e.removeAttribute('name'); }
        console.log(seen.join(), k.length, k[0].id);
        while (k.length) k[0].remove();
        console.log(k.length, [...k].length, document.body.children.length);
        for (let i = 0; i < 200; i++) document.getElementsByName('n' + i);
        document.body.innerHTML = '<a name=k></a>';
        console.log(k.length, document.getElementsByName('k').length);
    "#,
    );
    assert_eq!(out, ["one,three 1 two", "0 0 2", "1 1"]);
    host.gc();
    let out = run(&mut env, &mut host, "const l = document.getElementsByName('k'); l.mark = 7; void 0;");
    assert!(out.is_empty(), "{out:?}");
    host.gc();
    let out = run(&mut env, &mut host, "console.log(document.getElementsByName('k').mark, Object.getOwnPropertySymbols(document).length);");
    assert_eq!(out, ["7 0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// A global nobody defined is looked up among the names of the document.
#[test]
fn missing_globals_follow_the_names_in_the_document() {
    let (mut env, mut host) = setup(PAGE);
    let out = run(
        &mut env,
        &mut host,
        r#"
        const f = document.forms[0];
        console.log(typeof window.nobody, window.one === f, window.two === document.getElementById('two'));
        f.setAttribute('name', 'nobody');
        console.log(window.nobody === f, typeof window.one);
        f.remove();
        console.log(typeof window.nobody, 'nobody' in window);
        document.body.innerHTML = '<img name=nobody>';
        console.log(window.nobody === document.images[0]);
    "#,
    );
    assert_eq!(out, ["undefined true true", "true undefined", "undefined false", "true"]);
}
