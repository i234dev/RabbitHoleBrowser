//! `CSSStyleRule.selectorText` uses the CSSOM serialization of a selector
//! (Selectors 4 §19): canonical spacing, quoted attribute values, clamped
//! `An+B` values.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

fn selector_texts(rules: &[&str]) -> String {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let mut page = e.load_html("<!doctype html><style></style><div></div>", Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    let list = rules.iter().map(|r| format!("{r:?}")).collect::<Vec<_>>().join(",");
    let js = format!(
        "const sheet = document.querySelector('style').sheet; [{list}].map(s => {{ try {{ sheet.insertRule(s + ' {{ color: green }}', sheet.cssRules.length); return sheet.cssRules[sheet.cssRules.length - 1].selectorText; }} catch (err) {{ return 'invalid'; }} }}).join(' | ')"
    );
    e.eval_in_page(&mut page, &js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

#[test]
fn selector_text_is_canonical() {
    let out = selector_texts(&["div ol>li p", "[att=val]", "a[hreflang|='en']", ":is(div )", ":not([disabled],[selected])", ":is(,,,)", "a+b~c"]);
    assert_eq!(
        out,
        "div ol > li p | [att=\"val\"] | a[hreflang|=\"en\"] | :is(div) | :not([disabled], [selected]) | :is(, , , ) | a + b ~ c"
    );
}

#[test]
fn large_an_plus_b_values_are_clamped() {
    let out = selector_texts(&[":nth-child(99999999999999999999)", ":nth-child(99999999999999999999n)", ":nth-child(2n+99999999999999999999)", ":nth-child(n-+1)"]);
    assert_eq!(out, ":nth-child(2147483647) | :nth-child(2147483647n) | :nth-child(2n+2147483647) | invalid");
}
