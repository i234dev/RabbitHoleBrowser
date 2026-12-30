//! Sheets that several components share: each has them in its own order.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(script: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let html = format!("<!doctype html><body><script>
        const rule = n => `:host {{ order: ${{n}} }} p {{ order: ${{n}} }}`;
        const sheet = n => {{ const s = new CSSStyleSheet(); s.replaceSync(rule(n)); return s }};
        const make = (html, ...sheets) => {{
            const e = document.createElement('div'), root = e.attachShadow({{ mode: 'open' }});
            root.innerHTML = html + '<p>text</p>';
            root.adoptedStyleSheets = sheets;
            document.body.append(e);
            return e;
        }};
        const style = n => `<style>${{rule(n)}}</style>`;
        const said = (...all) => all.map(e => getComputedStyle(e).order + getComputedStyle(e.shadowRoot.querySelector('p')).order).join(' ');
        const a = sheet(1), b = sheet(2);
        {script}</script>");
    let page = e.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 400.0, height: 300.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

#[test]
fn components_have_the_same_sheets_in_another_order() {
    let (e, mut page) = load("const x = make('', a, b), y = make('', b, a);");
    assert_eq!(eval(&e, &mut page, "said(x, y)"), "22 11");
    assert_eq!(eval(&e, &mut page, "y.shadowRoot.adoptedStyleSheets = [a, b]; x.shadowRoot.adoptedStyleSheets = [b, a]; said(x, y)"), "11 22");
    assert_eq!(eval(&e, &mut page, "a.replaceSync(rule(3)); said(x, y)"), "33 22");
}

#[test]
fn an_adopted_sheet_seen_before_still_comes_after_the_style_elements() {
    let (e, mut page) = load("const x = make('', a), y = make(style(8), b), z = make(style(8), a);");
    assert_eq!(eval(&e, &mut page, "said(x, y, z)"), "11 22 11");
    // Added to one that has another already.
    assert_eq!(eval(&e, &mut page, "y.shadowRoot.adoptedStyleSheets = [b, a]; said(x, y, z)"), "11 11 11");
}

#[test]
fn style_elements_with_the_same_text_are_in_the_order_of_their_tree() {
    let (e, mut page) = load("const x = make(style(1) + style(2)), y = make(style(2) + style(1)), z = make(style(2) + style(1) + style(2));");
    assert_eq!(eval(&e, &mut page, "said(x, y, z)"), "22 11 22");
}
