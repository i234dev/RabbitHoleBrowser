use super::tests::{run, setup};

/// Walk by siblings, and what every held list says.
const HELPERS: &str = r#"
    var walk = (n) => { const all = []; for (let c = n.firstChild; c; c = c.nextSibling) all.push(c); return all; };
    var same = (list, n) => { const all = walk(n); return list.length === all.length && all.every((c, i) => list[i] === c && list.item(i) === c); };
    var tag = (n) => n.localName || n.nodeName;
"#;

/// A list that a loop goes through shows what the loop does to it.
#[test]
fn child_list_loops_see_changes() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, HELPERS);
    run(&mut env, &mut host, r#"
        var loops = {
            of: (l, f) => { for (const c of l) f(c); },
            values: (l, f) => { for (const c of l.values()) f(c); },
            entries: (l, f) => { for (const [, c] of l.entries()) f(c); },
            keys: (l, f) => { for (const i of l.keys()) f(l[i]); },
            each: (l, f) => l.forEach(f),
            index: (l, f) => { for (let i = 0; i < l.length; i++) f(l[i]); },
            item: (l, f) => { for (let i = 0; l.item(i); i++) f(l.item(i)); },
        };
        var parents = {
            html: () => document.createElement('div'),
            inside: () => document.body.appendChild(document.createElement('div')),
            xml: () => new DOMParser().parseFromString('<r/>', 'text/xml').documentElement,
            fragment: () => document.createDocumentFragment(),
            shadow: () => document.createElement('div').attachShadow({ mode: 'open' }),
        };
        var changes = {
            next: (p, c) => tag(c) === 'a' && c.nextSibling.remove(),
            self: (p, c) => tag(c) === 'b' && p.removeChild(c),
            earlier: (p, c) => tag(c) === 'c' && p.firstChild.remove(),
            append: (p, c) => tag(c) === 'd' && p.append(p.ownerDocument.createElement('e')),
        };
        function result(parent, loop, change) {
            const p = parents[parent](), seen = [];
            for (const n of 'abcd') p.appendChild(p.ownerDocument.createElement(n));
            loops[loop](p.childNodes, (c) => { seen.push(tag(c)); changes[change](p, c); });
            return seen.join('');
        }
    "#);
    // (forEach goes no further than the length it began with, as in other browsers.)
    for (change, expected, each) in [("next", "acd", "acd"), ("self", "abd", "abd"), ("earlier", "abc", "abc"), ("append", "abcde", "abcd")] {
        let out = run(&mut env, &mut host, &format!("for (const p in parents) for (const l in loops) {{ const r = result(p, l, '{change}'), want = l === 'each' ? '{each}' : '{expected}'; if (r !== want) console.log(p, l, r); }}"));
        assert!(out.is_empty(), "{change}: {out:?}");
    }
}

/// What was read before a change shows it without being asked for again.
#[test]
fn child_list_in_hand_follows_every_way_to_change() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, HELPERS);
    let out = run(&mut env, &mut host, r#"
        const x = () => document.createElement('x'), other = new DOMParser().parseFromString('<p>1<i>2</i></p>', 'text/html');
        const range = (p, a, b) => { const r = document.createRange(); r.setStart(p, a); r.setEnd(p, b); return r; };
        const ways = {
            appendChild: (p) => p.appendChild(x()),
            insertBefore: (p) => p.insertBefore(x(), p.children[1]),
            moveWithin: (p) => p.insertBefore(p.lastChild, p.firstChild),
            removeChild: (p) => p.removeChild(p.children[1]),
            replaceChild: (p) => p.replaceChild(x(), p.children[1]),
            replaceChildren: (p) => p.replaceChildren('t', x()),
            remove: (p) => p.firstElementChild.remove(),
            before: (p) => p.children[1].before('t', x()),
            after: (p) => p.children[1].after(x(), 't'),
            replaceWith: (p) => p.children[1].replaceWith(x(), 't', x()),
            fragment: (p) => { const f = document.createDocumentFragment(), l = f.childNodes; f.append(x(), 't', x()); if (l.length !== 3) throw 'fragment'; p.prepend(f); if (l.length) throw 'fragment left'; },
            textContent: (p) => { p.textContent = 'x'; },
            empty: (p) => { p.textContent = ''; },
            innerHTML: (p) => { p.innerHTML = 'a<b>c</b>d<i></i>'; },
            outerHTML: (p) => { p.children[1].outerHTML = '<u></u>t<u></u>'; },
            insertAdjacentHTML: (p) => { p.insertAdjacentHTML('beforeend', '<u></u>t'); p.children[0].insertAdjacentHTML('beforebegin', 't<u></u>'); },
            normalize: (p) => { p.append('a', 'b', '', 'c'); p.normalize(); },
            splitText: (p) => p.appendChild(document.createTextNode('split')).splitText(2),
            deleteContents: (p) => range(p, 1, 3).deleteContents(),
            extractContents: (p) => range(p, 0, 2).extractContents(),
            surroundContents: (p) => range(p, 1, 3).surroundContents(x()),
            insertNode: (p) => range(p, 1, 1).insertNode(x()),
            adoptOut: (p) => other.adoptNode(p.firstChild),
            moveOut: (p) => other.body.append(p.firstChild, p.firstChild),
            moveIn: (p) => p.prepend(other.body.firstChild),
            many: (p) => { const f = document.createDocumentFragment(); for (let i = 0; i < 100; i++) f.append(x()); p.append(f); },
        };
        for (const inside of [false, true]) for (const way in ways) {
            const p = document.createElement('div');
            p.innerHTML = '<a></a>1<b></b>2<c></c>3<d></d>';
            if (inside) document.body.append(p);
            const list = p.childNodes;
            ways[way](p);
            if (!same(list, p) || p.childNodes !== list) console.log(way, inside, list.length, walk(p).length);
        }
    "#);
    assert!(out.is_empty(), "{out:?}");
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// The list goes with its node to other documents, and comes back.
#[test]
fn child_list_follows_adoption() {
    let (mut env, mut host) = setup("<body><p id=p><a></a>t<b></b></p></body>");
    run(&mut env, &mut host, HELPERS);
    let out = run(&mut env, &mut host, r#"
        const p = document.getElementById('p'), list = p.childNodes, inner = p.firstChild.childNodes, own = new DOMParser().parseFromString('<r/>', 'text/xml');
        list.mark = 1;
        for (const doc of [own, document, document.implementation.createHTMLDocument(''), document]) {
            doc.documentElement.append(p);
            p.append(doc.createElement('c'));
            p.firstChild.append('deep');
            p.childNodes[1].remove();
            p.insertBefore(doc.createTextNode('u'), p.childNodes[1]);
            console.log(p.childNodes === list, same(list, p), p.firstChild.childNodes === inner, same(inner, p.firstChild), list.mark, p.ownerDocument === doc);
        }
    "#);
    assert_eq!(out, vec!["true true true true 1 true"; 4]);
}

/// Reactions and listeners that run before a native function returns.
#[test]
fn child_list_is_right_inside_reactions_and_events() {
    let (mut env, mut host) = setup("<body><div id=d></div></body>");
    run(&mut env, &mut host, HELPERS);
    let out = run(&mut env, &mut host, r#"
        const d = document.getElementById('d'), list = d.childNodes, seen = [];
        const look = (what) => seen.push(what + list.length + same(list, d));
        customElements.define('x-a', class extends HTMLElement {
            connectedCallback() { look('in'); if (list.length < 3) d.append('t'); look('then'); }
            disconnectedCallback() { look('out'); }
        });
        d.append(document.createElement('x-a'), document.createElement('x-a'));
        d.innerHTML = '<x-a></x-a><i></i>';
        d.replaceChildren();
        d.innerHTML = '<input>';
        d.firstChild.addEventListener('blur', () => look('blur'));
        d.firstChild.focus();
        d.firstChild.remove();
        look('end');
        console.log(seen.join());
    "#);
    assert_eq!(out.len(), 1, "{out:?}");
    assert!(!out[0].contains("false"), "{out:?}");
}

/// A list that an element of the parser reads before it has children gets each of them once.
#[test]
fn child_list_of_an_element_the_parser_makes() {
    let (mut env, mut host) = setup("<script id=def></script><x-early id=a>one <b>two</b></x-early><p id=b></p>");
    host.set_current_script(env.doc.element_by_id("def"));
    run(&mut env, &mut host, HELPERS);
    let out = run(&mut env, &mut host, r#"
        const seen = [];
        let made, connected;
        customElements.define('x-early', class extends HTMLElement {
            constructor() { super(); made = this.childNodes; seen.push(made.length); }
            connectedCallback() { connected = this.childNodes; seen.push(connected.length, document.body.childNodes.length); }
        });
        const a = document.querySelector('x-early');
        console.log(seen.join(), a.childNodes.length, made === a.childNodes, connected === made, same(made, a), same(document.body.childNodes, document.body));
    "#);
    assert_eq!(out, ["0,0,1 2 true true true true"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// 300 trees that change at random, with a list in hand of every node.
#[test]
fn child_lists_at_random() {
    let seeds: u32 = std::env::var("RH_FUZZ_SEEDS").ok().and_then(|n| n.parse().ok()).unwrap_or(60);
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, HELPERS);
    run(&mut env, &mut host, r#"
        function play(seed) {
            let state = seed * 2654435761 >>> 0 || 1;
            const rnd = (n) => { state ^= state << 13; state >>>= 0; state ^= state >>> 17; state ^= state << 5; state >>>= 0; return state % n; };
            const docs = [document, new DOMParser().parseFromString('<p>x</p>', 'text/html')], held = new Map(), log = [];
            const hold = (n) => { held.set(n, n.childNodes); return n; };
            const make = () => rnd(4) ? hold(docs[rnd(2)].createElement('abcd'[rnd(4)])) : document.createTextNode('t' + rnd(9));
            const roots = [hold(document.createElement('div')), hold(document.createDocumentFragment()), hold(docs[1].body), hold(document.createElement('div').attachShadow({ mode: 'open' }))];
            if (rnd(2)) document.body.append(roots[0]);
            const parents = () => [...held.keys()], any = (a) => a[rnd(a.length)];
            const kid = (p) => p.childNodes.length ? p.childNodes[rnd(p.childNodes.length)] : null;
            const ops = [
                ['append', (p) => p.append(make(), make())], ['prepend', (p) => p.prepend(make())],
                ['insert', (p) => p.insertBefore(make(), kid(p))], ['remove', (p) => kid(p)?.remove()],
                ['move', (p) => p.insertBefore(any(parents()), kid(p))], ['replace', (p) => { const k = kid(p); if (k) p.replaceChild(make(), k); }],
                ['html', (p) => { p.innerHTML = '<i>1</i>2<b></b>'; for (const c of walk(p)) if (c.nodeType === 1) hold(c); }], ['text', (p) => { p.textContent = rnd(2) ? 'x' : ''; }],
                ['fragment', (p) => { const f = hold(document.createDocumentFragment()); for (let i = rnd(30); i--;) f.append(make()); p.insertBefore(f, kid(p)); }],
                ['normalize', (p) => p.normalize()], ['range', (p) => { const r = document.createRange(); r.setStart(p, rnd(p.childNodes.length + 1)); r.setEnd(p, p.childNodes.length); rnd(2) ? r.deleteContents() : r.extractContents(); }],
                ['children', (p) => p.replaceChildren(make(), 'z', make())], ['around', (p) => { const k = kid(p); if (k) { k.before(make()); k.after(make()); } }],
            ];
            for (let i = 0; i < 40; i++) {
                const [name, op] = any(ops), p = any(parents());
                log.push(name);
                try { op(p); } catch (e) { if (!(e instanceof DOMException)) throw e; log.push(e.name); }
                for (const [n, list] of held) if (!same(list, n) || n.childNodes !== list) { console.log(seed, log.join(), tag(n), list.length, walk(n).length); return; }
            }
            roots[0].remove();
        }
    "#);
    for seed in 1..=seeds {
        let out = run(&mut env, &mut host, &format!("play({seed});"));
        assert!(out.is_empty(), "{out:?}");
        assert!(env.errors().is_empty(), "seed {seed}: {:?}", env.errors());
        if seed % 10 == 0 { host.gc(); }
    }
}
