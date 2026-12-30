//! `::slotted()` and an element that comes through several slots: a component
//! that hands its own slot on to another one (a gallery built on a strip).

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 400.0, height: 600.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// Two components: the shadow tree of `x-gallery` has an `x-strip` around its
/// slots, and `strip` is the sheet of the inner one.
fn gallery(strip: &str, own: &str, light: &str) -> String {
    format!("<!doctype html><style>body {{ margin: 0 }}</style><x-gallery id=g>{light}</x-gallery><script>
        const define = (name, html) => customElements.define(name, class extends HTMLElement {{
            constructor() {{ super(); this.attachShadow({{ mode: 'open' }}).innerHTML = html }}
        }});
        define('x-card', '<style>:host {{ display: block; margin-top: 7px; padding-top: 7px !important }}</style><slot></slot>');
        define('x-strip', `<style>{strip}</style><div id=in><slot></slot></div>`);
        define('x-gallery', `<style>{own}</style><x-strip id=s><slot id=named name=strip></slot><slot id=rest></slot></x-strip>`);
        const css = (id, name) => getComputedStyle(document.getElementById(id))[name];
        const inner = () => g.shadowRoot.getElementById('s').shadowRoot;
        </script>")
}

#[test]
fn a_component_styles_what_another_one_hands_on_to_it() {
    let strip = "::slotted(ul) { margin: 0; padding: 0 } ::slotted(figure) { margin: 0; position: absolute; inset: 0 } ::slotted(figure)::before { content: 'x'; color: rgb(1, 2, 3) }";
    let (e, mut page) = load(&gallery(strip, "", "<ul slot=strip id=u><li>one</ul><figure id=f>two</figure>"));
    assert_eq!(eval(&e, &mut page, "[css('u', 'marginTop'), css('u', 'paddingLeft'), css('f', 'marginLeft'), css('f', 'position')].join(' ')"), "0px 0px 0px absolute");
    assert_eq!(eval(&e, &mut page, "getComputedStyle(f, '::before').color"), "rgb(1, 2, 3)");
    // Where they are, not only what they say.
    assert_eq!(eval(&e, &mut page, "var r = u.getBoundingClientRect(), q = f.getBoundingClientRect(); [r.x, r.y, r.width, q.x, q.y].join(' ')"), "0 0 400 0 0");
}

#[test]
fn the_outer_tree_wins_and_the_inner_one_when_important() {
    let strip = "::slotted(*) { margin-top: 1px; margin-left: 1px; margin-right: 1px !important; padding-top: 1px !important; padding-left: 1px }";
    let own = "::slotted(*) { margin-left: 2px; margin-right: 2px !important }";
    let (e, mut page) = load(&gallery(strip, own, "<x-card id=c>card</x-card>").replace("body {", "x-card { padding-left: 3px } body {"));
    let read = "['marginTop', 'marginLeft', 'marginRight', 'paddingTop', 'paddingLeft'].map(n => css('c', n)).join(' ')";
    // `:host` of the card (7px) is the innermost: it loses to every
    // `::slotted()`, and wins when important.
    assert_eq!(eval(&e, &mut page, read), "1px 2px 1px 7px 3px");
}

#[test]
fn a_layer_rolls_back_in_its_own_tree() {
    let strip = "@layer a, b; @layer a { ::slotted(p) { margin-top: 4px } } @layer b { ::slotted(p) { margin-top: 5px } }";
    let own = "@layer a, b; @layer b { ::slotted(p) { margin-top: revert-layer } }";
    let (e, mut page) = load(&gallery(strip, own, "<p id=p>text</p>"));
    assert_eq!(eval(&e, &mut page, "css('p', 'marginTop')"), "5px");
}

#[test]
fn what_changes_in_the_inner_tree_reaches_the_element() {
    let strip = ".on ::slotted(p) { margin-top: 1px } slot[name=x]::slotted(p) { margin-left: 2px } ::slotted(.k) { margin-right: 3px } :host([wide]) ::slotted(p) { padding-left: 4px }";
    let (e, mut page) = load(&gallery(strip, "", "<p id=p>text</p>").replace("body {", "p { margin: 0 } body {"));
    // (The page's own rule is of the outer tree and would win.)
    let (e2, mut page2) = load(&gallery(strip, "", "<b id=p>text</b>").replace("(p)", "(b)"));
    let read = "['marginTop', 'marginLeft', 'marginRight', 'paddingLeft'].map(n => css('p', n)).join(' ')";
    assert_eq!(eval(&e, &mut page, &format!("inner().getElementById('in').className = 'on'; {read}")), "0px 0px 0px 0px");
    assert_eq!(eval(&e2, &mut page2, read), "0px 0px 0px 0px");
    for (change, expected) in [
        ("inner().getElementById('in').className = 'on'", "1px 0px 0px 0px"),
        ("p.className = 'k'", "1px 0px 3px 0px"),
        ("g.shadowRoot.getElementById('s').setAttribute('wide', '')", "1px 0px 3px 4px"),
        ("inner().querySelector('slot').name = 'x'; g.shadowRoot.getElementById('rest').slot = 'x'", "1px 2px 3px 4px"),
        ("inner().querySelector('style').textContent = '::slotted(b) { margin-top: 9px }'", "9px 0px 0px 0px"),
        ("inner().adoptedStyleSheets = [new CSSStyleSheet()]; inner().adoptedStyleSheets[0].replaceSync('::slotted(b) { margin-left: 8px }')", "9px 8px 0px 0px"),
        ("p.slot = 'none'; p.offsetTop; p.slot = 'strip'; g.shadowRoot.getElementById('named').slot = 'x'", "9px 8px 0px 0px"),
    ] {
        assert_eq!(eval(&e2, &mut page2, &format!("{change}; {read}")), expected, "{change}");
    }
}

/// Three components, each handing its slot on to the next, and the sheet of
/// the innermost. `more` is added to its slot as fallback content.
const THREE: &str = "<!doctype html><style>body { margin: 0 }</style><main id=m></main><script>
    const define = (name, html) => customElements.define(name, class extends HTMLElement {
        constructor() { super(); this.attachShadow({ mode: 'open' }).innerHTML = html }
    });
    define('x-c', `<style>::slotted(*) { margin-top: 5px; padding-left: 6px !important } ::slotted(b) { margin-left: 3px }</style><slot><b id=fall>fallback</b></slot>`);
    define('x-b', `<style>::slotted(*) { margin-top: 4px; padding-left: 7px !important }</style><x-c><slot></slot></x-c>`);
    define('x-a', `<x-b><slot></slot></x-b>`);
    const post = () => { const e = document.createElement('x-a'); e.innerHTML = '<ul><li>one</ul>'; m.append(e); return e.firstChild };
    const said = e => { const s = getComputedStyle(e); return s.marginTop + ' ' + s.paddingLeft + ' ' + s.marginLeft };
    const down = (e, ...names) => names.reduce((at, name) => at.shadowRoot.querySelector(name), e);
    </script>";

#[test]
fn three_components_deep_and_for_posts_that_are_added() {
    let (e, mut page) = load(THREE);
    // The middle tree is outside the inner one: its normal margin wins, and
    // the inner one's important padding.
    assert_eq!(eval(&e, &mut page, "var first = post(); said(first)"), "4px 6px 0px");
    e.relayout_only(&mut page);
    // Added when there are others already, together and one by one.
    assert_eq!(eval(&e, &mut page, "var more = [post(), post(), post()]; more.map(said).join('|')"), ["4px 6px 0px"; 3].join("|"));
    assert_eq!(eval(&e, &mut page, "var last = post(); said(last) + '|' + said(first)"), "4px 6px 0px|4px 6px 0px");
}

#[test]
fn fallback_content_is_not_slotted_and_slots_can_come_and_go() {
    let (e, mut page) = load(THREE);
    // Nothing given to the innermost: its fallback shows, which its own
    // `::slotted()` does not name.
    assert_eq!(eval(&e, &mut page, "var c = document.createElement('x-c'); m.append(c); said(c.shadowRoot.getElementById('fall'))"), "0px 0px 0px");
    assert_eq!(eval(&e, &mut page, "var u = post(), b = down(u.parentNode, 'x-b'), slot = b.querySelector('slot'); said(u)"), "4px 6px 0px");
    // The slot between the first two goes: the list is not shown at all.
    assert_eq!(eval(&e, &mut page, "slot.remove(); u.getClientRects().length"), "0");
    assert_eq!(eval(&e, &mut page, "b.append(slot); said(u)"), "4px 6px 0px");
    // Without the middle one's slot the innermost has no part in it.
    assert_eq!(eval(&e, &mut page, "var strip = b.shadowRoot.querySelector('x-c'), last = strip.firstChild; b.shadowRoot.append(last); said(u)"), "4px 7px 0px");
    assert_eq!(eval(&e, &mut page, "strip.append(last); said(u)"), "4px 6px 0px");
    // Given to another component, and back in the page.
    assert_eq!(eval(&e, &mut page, "c.append(u); said(u)"), "5px 6px 0px");
    assert_eq!(eval(&e, &mut page, "m.append(u); said(u)"), "16px 40px 0px");
}

#[test]
fn the_page_and_an_inner_sheet_turn_round_when_important() {
    let html = THREE.replace("body {", "ul { margin-top: 1px; padding-left: 2px !important } body {");
    let (e, mut page) = load(&html);
    assert_eq!(eval(&e, &mut page, "said(post())"), "1px 6px 0px");
}

#[test]
fn a_slot_that_is_handed_on_is_not_content_itself() {
    let (e, mut page) = load(&gallery("::slotted(*) { margin-top: 5px } ::slotted(slot) { color: red }", "", "<b id=b>text</b><b id=fall slot=other>not shown</b>")
        .replace("<slot id=rest></slot>", "<slot id=rest></slot><slot id=empty name=empty><b id=back>fallback</b></slot>"));
    assert_eq!(eval(&e, &mut page, "const within = id => { const s = getComputedStyle(g.shadowRoot.getElementById(id)); return s.marginTop + ' ' + s.color }; css('b', 'marginTop') + '|' + css('b', 'color')"), "5px|rgb(0, 0, 0)");
    assert_eq!(eval(&e, &mut page, "within('rest') + '|' + within('back')"), "0px rgb(0, 0, 0)|0px rgb(0, 0, 0)");
}
