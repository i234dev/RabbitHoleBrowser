//! The unitless length quirk (CSS Values 4, appendix C): a quirks mode
//! document reads `width: 10` as `10px` in the listed properties, and a
//! standards mode document never does.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 1000.0, height: 600.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// `[id property]` pairs read from the computed style, joined with `|`.
fn computed(e: &Engine, page: &mut Page, pairs: &[(&str, &str)]) -> String {
    let list: Vec<String> = pairs.iter().map(|(id, p)| format!("getComputedStyle(document.getElementById('{id}')).getPropertyValue('{p}')")).collect();
    eval(e, page, &format!("[{}].join('|')", list.join(",")))
}

/// `display: none` keeps computed widths and insets as specified.
const BODY: &str = r#"<style>
div { display: none; }
#a { position: relative; width: 10; margin: 1 2 3 4; padding: 5; border-style: solid; border-width: 6 7; text-indent: -4; top: 0; left: +1.5; font-size: 20 }
#b { width: calc(10); height: -5; margin-left: calc(2 * 3); --n: 10; padding-left: var(--n) }
#c { border-radius: 10; flex-basis: 10; margin-inline-start: 10; border: solid 10; line-height: 2; opacity: 1; z-index: 3 }
@supports (width: 10) { #s { height: 9px } }
</style>
<link rel=stylesheet href="data:text/css,%23l%7Bwidth:11%7D">
<div id=a></div><div id=b></div><div id=c></div><div id=s></div><div id=l></div>
<div id=t style="width: 15; margin: -5; height: 0"></div><div id=e></div><div id=y></div>"#;

const SHEET: &[(&str, &str)] = &[
    ("a", "width"), ("a", "margin-top"), ("a", "margin-right"), ("a", "margin-bottom"), ("a", "margin-left"),
    ("a", "padding-left"), ("a", "border-top-width"), ("a", "border-left-width"), ("a", "text-indent"),
    ("a", "top"), ("a", "left"), ("a", "font-size"), ("l", "width"),
    ("t", "width"), ("t", "margin-top"), ("t", "height"),
    // (`@supports (width: 10)` holds in a quirks sheet.)
    ("s", "height"),
];

const REFUSED: &[(&str, &str)] = &[
    ("b", "width"), ("b", "height"), ("b", "margin-left"), ("b", "padding-left"),
    ("c", "border-top-left-radius"), ("c", "flex-basis"), ("c", "margin-left"), ("c", "border-top-style"),
    ("c", "opacity"), ("c", "z-index"),
];

#[test]
fn a_quirks_document_reads_unitless_lengths_in_sheets_and_attributes() {
    let (e, mut page) = load(BODY);
    assert_eq!(eval(&e, &mut page, "document.compatMode"), "BackCompat");
    assert_eq!(computed(&e, &mut page, SHEET), "10px|1px|2px|3px|4px|5px|6px|7px|-4px|0px|1.5px|20px|11px|15px|-5px|0px|9px");
    // calc(), negative sizes, var() of a number and unlisted properties
    // take no quirk: all read as in standards mode.
    let (se, mut standards) = load(&format!("<!DOCTYPE html>{BODY}"));
    assert_eq!(computed(&e, &mut page, REFUSED), computed(&se, &mut standards, REFUSED));
    assert_ne!(computed(&e, &mut page, &[("b", "width")]), "10px");
    assert_ne!(computed(&e, &mut page, &[("b", "margin-left")]), "6px");
    assert_eq!(computed(&e, &mut page, &[("b", "height"), ("c", "opacity"), ("c", "z-index")]), "auto|1|3");
    let r = eval(&e, &mut page, "const r = document.styleSheets[0].cssRules; \
        [r[1].style.width, r[1].style.marginLeft, r[3].style.lineHeight, r[3].style.opacity, r[3].style.zIndex].join('|')");
    assert_eq!(r, "10px|4px|2|1|3");
}

#[test]
fn a_standards_document_refuses_unitless_lengths() {
    let (e, mut page) = load(&format!("<!DOCTYPE html>{BODY}"));
    assert_eq!(computed(&e, &mut page, SHEET), "auto|0px|0px|0px|0px|0px|3px|3px|0px|0px|auto|16px|auto|auto|0px|0px|auto");
    let r = eval(&e, &mut page, "const s = document.getElementById('e').style; \
        s.left = '10'; s.setProperty('width', '10'); \
        [getComputedStyle(document.getElementById('e')).left, getComputedStyle(document.getElementById('e')).width].join('|')");
    assert_eq!(r, "auto|auto");
}

#[test]
fn a_quirks_document_reads_unitless_lengths_set_by_script() {
    let (e, mut page) = load(BODY);
    let r = eval(&e, &mut page, "const el = document.getElementById('e'), s = el.style; \
        s.left = '10'; const left = s.left + ' ' + el.getAttribute('style'); \
        s.setProperty('margin', '10'); const margin = s.marginTop; \
        s.cssText = 'width: 10; height: 16'; const text = s.width + ' ' + s.height; \
        el.setAttribute('style', 'padding: 4'); \
        [left, margin, text, s.paddingTop, getComputedStyle(el).paddingTop].join('|')");
    assert_eq!(r, "10px left: 10px;|10px|10px 16px|4px|4px");
    let r = eval(&e, &mut page, "const sheet = document.styleSheets[0]; \
        sheet.insertRule('#y { width: 12 }', sheet.cssRules.length); \
        const rule = sheet.cssRules[sheet.cssRules.length - 1]; const width = rule.style.width; \
        rule.style.height = '13'; rule.style.setProperty('top', '14'); \
        const cs = getComputedStyle(document.getElementById('y')); \
        [width, rule.style.height, rule.style.top, cs.width, cs.height].join('|')");
    assert_eq!(r, "12px|13px|14px|12px|13px");
}

#[test]
fn constructed_sheets_and_css_supports_take_no_quirk() {
    let (e, mut page) = load("<div id=y style='display: none'></div>");
    let r = eval(&e, &mut page, "const c = new CSSStyleSheet(); c.replaceSync('#y { width: 14 } @supports (width: 10) { #y { max-width: 9px } }'); \
        document.adoptedStyleSheets = [c]; \
        const parsed = getComputedStyle(document.getElementById('y')).width; \
        c.cssRules[0].style.height = '15'; \
        [parsed, getComputedStyle(document.getElementById('y')).maxWidth, getComputedStyle(document.getElementById('y')).height, CSS.supports('width', '10'), CSS.supports('(width: 10)')].join('|')");
    assert_eq!(r, "auto|none|auto|false|false");
}
