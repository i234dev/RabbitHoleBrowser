//! Regressions for css-text behaviour found by the WPT run.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

#[test]
fn word_wrap_is_a_legacy_name_alias_of_overflow_wrap() {
    let (e, mut page) = load("<!doctype html><div id=d style='word-wrap: break-word; overflow-wrap: break-word'></div>");
    let js = "const d = document.getElementById('d'); [d.style.cssText, d.style.wordWrap, d.style.overflowWrap, getComputedStyle(d).wordWrap].join('|')";
    assert_eq!(eval(&e, &mut page, js), "overflow-wrap: break-word;|break-word|break-word|break-word");
}

#[test]
fn text_justify_distribute_is_an_alias_of_inter_character() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = "const d = document.getElementById('d'); d.style.textJustify = 'distribute'; d.style.textJustify";
    assert_eq!(eval(&e, &mut page, js), "inter-character");
}
