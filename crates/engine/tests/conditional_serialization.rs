//! CSSOM serialization in conditional rules.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

#[test]
fn rule_text_gives_zero_lengths_a_unit_and_keeps_style_values() {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    let mut page = e.load_html(
        "<!doctype html><style>@supports (width: 0) { dfn { width:0; margin-left: 0; z-index: 0 } } @container style(--a:2.100  ) { }</style>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    let text = e.eval_in_page(&mut page, "const r = document.styleSheets[0].cssRules; [r[0].cssText.replace(/\\s+/g, ' '), r[1].conditionText].join('|')");
    assert_eq!(text.trim_matches(|c| c == '\'' || c == '"'), "@supports (width: 0) { dfn { width: 0px; margin-left: 0px; z-index: 0; } }|style(--a: 2.100)");
}

#[test]
fn style_ranges_take_var_fallbacks() {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    let mut page = e.load_html(
        "<!doctype html><style>#c { --x: 11px } @container style(var(--unknown, 20px) > 10px) { #t { --a: yes } } @container style(var(--x, 5px) > 10px) { #t { --b: yes } }</style><div id=c><div id=t></div></div>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    let text = e.eval_in_page(&mut page, "const s = getComputedStyle(t); [s.getPropertyValue('--a'), s.getPropertyValue('--b')].join()");
    assert_eq!(text.trim_matches(|c| c == '\'' || c == '"'), "yes,yes");
}
