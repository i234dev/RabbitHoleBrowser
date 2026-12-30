//! What the user has the browser hide changes no other element's style:
//! neither a removal nor a rule, in whatever tree, there already or to come.

use std::sync::Arc;

use rabbithole_engine::net::Url;
use rabbithole_engine::overlays::Sites;
use rabbithole_engine::{Engine, Page, Viewport};

/// A list of galleries as component libraries write them: a reset in a layer
/// that all trees adopt, one sheet more in each, slotted figures.
const PAGE: &str = "<!doctype html><style>@layer base, parts; @layer parts { figure { margin: 3px } li { color: rgb(1, 2, 3) } } @layer base { figure, ul { margin: 7px; padding: 0 } }
    body { margin: 0 } x-gallery { display: block; width: 300px }</style><main id=main><p>What the people who sell these things wrote about them, which is longer than any wall: this one, that one and the other one, with their sizes, their colours, how much they weigh and where they were made, and then how to wash them and what to do when they break.</p></main><script>
    const sheet = css => { const s = new CSSStyleSheet(); s.replaceSync(css); return s; };
    const reset = sheet('@layer reset, theme; @layer theme { ul { margin: 0; padding: 0; list-style: none; display: flex } } @layer reset { ul { margin: 9px; padding: 9px } ::slotted(*) { margin: 11px } }');
    const mine = sheet('ul { gap: 4px } li { flex: 0 0 100%; position: relative } ::slotted(li) { margin: 0; list-style: none; flex: 0 0 100% } ::slotted(figure) { margin: 0; position: absolute; inset: 0 } figure { margin: 0 }');
    const last = sheet('ul { gap: 8px } ::slotted(li) { padding: 2px }');
    customElements.define('x-gallery', class extends HTMLElement { connectedCallback() {
        const r = this.attachShadow({ mode: this.id === 'closed' ? 'closed' : 'open' }); (window.trees ||= []).push(r);
        r.adoptedStyleSheets = [reset, mine, last];
        r.innerHTML = '<style>.own { border: 1px solid }</style><ul class=own><slot></slot><li><figure><slot name=photo></slot></figure></li></ul><div class=app-wall-like>x</div>'; } });
    const add = (id, wait) => { const g = document.createElement('x-gallery'); g.id = id; if (!wait) g.innerHTML = '<li>one</li><li>two</li><figure slot=photo><img width=10 height=10></figure>'; main.append(g); return g; };
    const main = document.getElementById('main'); add('first'); add('closed'); add('empty', true);
    const all = () => { const out = [], P = ['display', 'margin', 'padding', 'gap', 'listStyleType', 'position', 'inset', 'flex', 'color', 'borderTopWidth', 'width', 'height'];
        const walk = (n, at) => { let i = 0; for (const e of n.children) { const p = at + '/' + e.localName + i++; if (e.className === 'app-wall' || e.localName === 'script' || e.localName === 'style') continue; const s = getComputedStyle(e); out.push(p + ' ' + P.map(k => s[k]).join('|')); walk(e, p); } };
        walk(document.body, ''); trees.forEach((t, i) => walk(t, 'tree' + i)); return out.join('\\n'); };
    </script>";
const WALL: &str = "<div class=app-wall style='position:fixed;inset:0;background:#fff;z-index:99'><p>Get the app to go on</p><button>Open the app</button></div>";
/// What the page does later on.
const LATER: &[&str] = &[
    "add('late')",
    "document.getElementById('empty').innerHTML = '<li>slotted later</li><figure slot=photo>photo</figure>'",
    "trees[0].adoptedStyleSheets = [last, reset, mine]",
    "trees[1].adoptedStyleSheets.push(sheet('@layer theme { ul { padding: 5px } } li { margin: 6px }'))",
    "mine.replaceSync('::slotted(li) { margin: 1px } ul { gap: 2px }')",
    "add('last').shadowRoot.querySelector('ul').insertAdjacentHTML('beforeend', '<li>x</li>')",
    "{ const h = document.createElement('div'); h.innerHTML = '<ul><li>in</li></ul>'; main.append(h); const r = h.attachShadow({ mode: 'open' }); trees.push(r); r.innerHTML = '<style>::slotted(ul) { margin: 0; padding: 0 }</style><slot></slot>'; }",
];

fn load(rules: &[&str]) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let text: String = rules.iter().map(|r| format!("example.test##{r}\n")).collect();
    if !rules.is_empty() { e.loader.overlay_sites = Arc::new(Sites::new([(&"example.test".to_string(), &text)])); }
    let mut page = e.load_html(&format!("{PAGE}{WALL}"), Url::parse("https://example.test/").unwrap(), Viewport { width: 400.0, height: 700.0 });
    e.tick(&mut page);
    e.restyle(&mut page);
    (e, page)
}

fn styles(e: &Engine, page: &mut Page) -> Vec<String> {
    e.restyle(page);
    let all = e.eval_in_page(page, "all()");
    let all: Vec<String> = all.trim_matches(|c| c == '\'' || c == '"').replace("\\n", "\n").lines().map(str::to_string).collect();
    assert!(all.len() > 20, "{all:?}");
    all
}

fn same(what: &str, when: &str, plain: &[String], now: &[String]) {
    assert_eq!(plain.len(), now.len(), "{what}, {when}");
    for (a, b) in plain.iter().zip(now) { assert_eq!(a, b, "{what}, {when}"); }
}

fn check(what: &str, rules: &[&str], by_hand: bool) {
    let (plain_e, mut plain) = load(&[]);
    let (e, mut page) = load(rules);
    if by_hand { assert_eq!(e.remove_overlays(&mut page, false).hidden, 1); }
    assert!(e.overlays_removed(&page), "{what}");
    same(what, "at once", &styles(&plain_e, &mut plain), &styles(&e, &mut page));
    for step in LATER {
        for (e, page) in [(&plain_e, &mut plain), (&e, &mut page)] {
            e.eval_in_page(page, &format!("{step}; 0"));
            e.tick(page);
        }
        same(what, step, &styles(&plain_e, &mut plain), &styles(&e, &mut page));
    }
}

#[test]
fn a_removal_changes_no_style_in_or_around_a_shadow_tree() {
    check("removal", &[], true);
}

#[test]
fn a_rule_changes_no_style_in_or_around_a_shadow_tree() {
    check("rule", &[".app-wall"], false);
    // One that names a custom element, and one for something of a tree.
    check("rules", &[".app-wall", "x-wall", "x-gallery > .promo", ".own > .promo:first-child"], false);
}

/// The gallery is as its author wrote it: the test above would not see a
/// fault that is there with and without the user's rules.
#[test]
fn the_galleries_are_right_to_begin_with() {
    for rules in [&[][..], &[".app-wall"]] {
        let (e, mut page) = load(rules);
        let of = |page: &mut Page, js: &str| e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string();
        let ul = "(() => { const s = getComputedStyle(trees[0].querySelector('ul')); return [s.display, s.marginTop, s.paddingTop, s.rowGap, s.listStyleType].join(' '); })()";
        assert_eq!(of(&mut page, ul), "flex 0px 0px 8px none");
        // The document's own rules win over `::slotted()`, unlayered or not.
        let fig = "(() => { const s = getComputedStyle(document.querySelector('#first > figure')); return [s.marginTop, s.position, s.left].join(' '); })()";
        assert_eq!(of(&mut page, fig), "3px absolute 0px");
        let li = "(() => { const s = getComputedStyle(document.querySelector('#first > li')); return [s.marginTop, s.paddingTop, s.listStyleType, s.color].join(' '); })()";
        assert_eq!(of(&mut page, li), "0px 2px none rgb(1, 2, 3)");
    }
}
