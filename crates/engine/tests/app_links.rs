//! Links to other programs from frames: the frame keeps its document and the
//! embedder gets the request, if the sandbox allows it.

use rabbithole_engine::net::{RedirectMode, Url};
use rabbithole_engine::{Engine, Viewport};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

/// What comes out for a page with `body` after `script`: the address, and
/// whether something else may be loaded instead.
fn asked(app_links: bool, body: &str, script: &str) -> Vec<(String, bool)> {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.app_links = app_links;
    let mut page = engine.load_html(body, Url::parse_absolute("https://a.test/").unwrap(), VIEW);
    let (_, outcome) = engine.eval_with_outcome(&mut page, script);
    assert!(outcome.navigation.is_none());
    let mut requests = outcome.new_windows;
    for _ in 0..20 {
        let outcome = engine.tick(&mut page);
        assert!(outcome.navigation.is_none());
        requests.extend(outcome.new_windows);
    }
    requests.into_iter().map(|r| (r.url.to_string(), r.redirect != RedirectMode::Error)).collect()
}

#[test]
fn a_frame_that_goes_to_another_program_keeps_its_document() {
    let link = "someapp://open?x=1";
    let set = format!("var f = document.querySelector('iframe'); f.src = '{link}'; 1");
    assert_eq!(asked(true, "<iframe></iframe>", &set), [(link.to_string(), true)]);
    assert_eq!(asked(true, &format!("<iframe src='{link}'></iframe>"), "1"), [(link.to_string(), true)]);
    let inside = format!("document.querySelector('iframe').contentWindow.location.href = '{link}'; 1");
    assert_eq!(asked(true, "<iframe></iframe>", &inside), [(link.to_string(), true)]);
    assert!(asked(false, "<iframe></iframe>", &set).is_empty(), "an embedder that does not take them");
}

#[test]
fn a_sandboxed_frame_needs_leave_to_go_to_another_program() {
    for (tokens, asks, instead) in [
        ("allow-scripts allow-same-origin", false, false),
        ("allow-top-navigation-to-custom-protocols", true, false),
        ("allow-top-navigation", true, false),
        ("allow-popups", true, false),
        ("allow-popups allow-popups-to-escape-sandbox", true, true),
        // (Only with a press in the page, which is not there.)
        ("allow-top-navigation-by-user-activation", false, false),
    ] {
        let got = asked(true, &format!("<iframe sandbox='{tokens}' src='someapp:x'></iframe>"), "1");
        let expected: Vec<_> = asks.then(|| ("someapp:x".to_string(), instead)).into_iter().collect();
        assert_eq!(got, expected, "{tokens}");
    }
}

#[test]
fn an_intent_form_keeps_what_it_asks_for() {
    let form = "<form action='intent://pay#Intent;scheme=someapp;end'><input name=a value=1></form>";
    let mut engine = Engine::new_bundled_fonts_only();
    engine.app_links = true;
    let mut page = engine.load_html(form, Url::parse_absolute("https://a.test/").unwrap(), VIEW);
    let (_, outcome) = engine.eval_with_outcome(&mut page, "document.querySelector('form').submit(); 1");
    let navigation = outcome.navigation.or_else(|| engine.tick(&mut page).navigation).unwrap();
    assert_eq!(navigation.request.url.to_string(), "intent://pay?a=1#Intent;scheme=someapp;end");
}
