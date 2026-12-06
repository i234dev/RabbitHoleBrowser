//! Content Security Policy `style-src` for `<style>` elements and `style`
//! attributes, and Subresource Integrity for stylesheet links.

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

const READ: &str = "var cs = getComputedStyle(document.getElementById('a')); cs.marginLeft + '|' + cs.color";

#[test]
fn style_src_self_refuses_inline_styles_and_attributes() {
    let (e, mut page) = load(
        "<!doctype html><meta http-equiv=Content-Security-Policy content=\"style-src 'self'\"><style>#a{margin-left:2px}</style><div id=a style=\"color:red\">x</div>",
    );
    assert_eq!(eval(&e, &mut page, READ), "0px|rgb(0, 0, 0)");
    // The attribute stays in the DOM; CSSOM writes unblock it.
    assert_eq!(eval(&e, &mut page, "var a = document.getElementById('a'); a.getAttribute('style') + '|' + a.style.length"), "color:red|0");
    assert_eq!(eval(&e, &mut page, "a.style.color = 'blue'; getComputedStyle(a).color"), "rgb(0, 0, 255)");
}

#[test]
fn style_src_unsafe_inline_applies_inline_styles_and_attributes() {
    let (e, mut page) = load(
        "<!doctype html><meta http-equiv=Content-Security-Policy content=\"style-src 'unsafe-inline'\"><style>#a{margin-left:2px}</style><div id=a style=\"color:red\">x</div>",
    );
    assert_eq!(eval(&e, &mut page, READ), "2px|rgb(255, 0, 0)");
}

#[test]
fn style_element_nonce_and_stylesheet_integrity() {
    let (e, mut page) = load(
        "<!doctype html><meta http-equiv=Content-Security-Policy content=\"style-src 'nonce-n1'\"><style nonce=n1>#a{margin-left:2px}</style><style nonce=zz>#a{padding-left:9px}</style><div id=a>x</div>",
    );
    assert_eq!(eval(&e, &mut page, "var cs = getComputedStyle(document.getElementById('a')); cs.marginLeft + '|' + cs.paddingLeft"), "2px|0px");

    let css = "data:text/css,%23a%7Bmargin-left%3A5px%7D";
    let good = "sha256-hCcWF+6IARHcyvDT/MbbhQia3cOy+lVv5Yb01U/c2pA=";
    for (integrity, expected) in [(good, "5px"), ("sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=", "0px"), ("", "5px"), ("unknown-abc", "5px")] {
        let (e, mut page) = load(&format!("<!doctype html><link rel=stylesheet href=\"{css}\" integrity=\"{integrity}\"><div id=a>x</div>"));
        assert_eq!(eval(&e, &mut page, "getComputedStyle(document.getElementById('a')).marginLeft"), expected, "integrity={integrity:?}");
    }
}

#[test]
fn integrity_decision() {
    let url = Url::parse("https://cdn.test/a.css").unwrap();
    let origin = Url::parse("https://example.test/").unwrap();
    let meta = "sha256-hCcWF+6IARHcyvDT/MbbhQia3cOy+lVv5Yb01U/c2pA=";
    let body = b"#a{margin-left:5px}";
    let ok = |crossorigin: Option<&str>, acao: Option<&str>, acac: Option<&str>| rabbithole_engine::sri_allows(meta, crossorigin, &url, Some(&origin), Some((acao, acac)), body);
    assert!(!ok(None, Some("*"), None));
    assert!(ok(Some(""), Some("*"), None));
    assert!(ok(Some(""), Some("https://example.test"), None));
    assert!(!ok(Some(""), Some("https://other.test"), None));
    assert!(!ok(Some("use-credentials"), Some("https://example.test"), None));
    assert!(ok(Some("use-credentials"), Some("https://example.test"), Some("true")));
    assert!(rabbithole_engine::sri_allows("", None, &url, Some(&origin), None, b"x"));
}
