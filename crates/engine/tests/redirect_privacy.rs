//! A redirect's target is not told to the page: violations name the URL the
//! page asked for and errors read the same whatever the response was.

use rabbithole_engine::{Engine, Viewport};
use std::time::{Duration, Instant};

#[path = "../../../app/tests/support/redirect_site.rs"]
mod redirect_site;

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

/// `window.result` of the page once it is set.
fn result(url: &str) -> String {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load(url, VIEW).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let _ = engine.tick(&mut page);
        let result = engine.eval_in_page(&mut page, "window.result").trim_matches(['\'', '"']).to_string();
        if result != "pending" || Instant::now() >= deadline {
            return result;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn violations(target_host: &str) {
    let site = redirect_site::start(target_host);
    assert_eq!(result(&format!("{}/violations", site.origin)), redirect_site::expected_violations());
    site.assert_reports(7);
}

#[test]
fn violations_after_a_same_site_redirect_name_the_request() {
    violations("127.0.0.1");
}

#[test]
fn violations_after_a_cross_site_redirect_name_the_request() {
    violations("localhost");
}

#[test]
fn fetch_errors_read_the_same() {
    for target_host in ["127.0.0.1", "localhost"] {
        let site = redirect_site::start(target_host);
        assert_eq!(result(&format!("{}/errors", site.origin)), redirect_site::EXPECTED_ERRORS, "{target_host}");
    }
}

#[test]
fn other_requests_tell_nothing_of_a_redirect() {
    for target_host in ["127.0.0.1", "localhost"] {
        let site = redirect_site::start(target_host);
        assert_eq!(result(&format!("{}/others", site.origin)), redirect_site::EXPECTED_OTHERS, "{target_host}");
        let reports = site.reports.lock().unwrap();
        assert!(reports.iter().all(|r| !r.contains("secret")), "{reports:?}");
    }
}

#[test]
fn a_controlled_page_checks_the_policy_after_a_redirect() {
    for target_host in ["127.0.0.1", "localhost"] {
        let site = redirect_site::start(target_host);
        assert_eq!(result(&format!("{}/controlled", site.origin)), redirect_site::EXPECTED_CONTROLLED, "{target_host}");
        site.assert_reports(2);
    }
}

/// Markup requests are checked before they are sent, so whatever is
/// reported or raised names what the page wrote.
#[test]
fn markup_requests_tell_nothing_of_a_redirect() {
    for target_host in ["127.0.0.1", "localhost"] {
        let site = redirect_site::start(target_host);
        let told = result(&format!("{}/elements", site.origin));
        assert!(told != "pending" && !told.contains("secret"), "{target_host}: {told}");
        let reports = site.reports.lock().unwrap();
        assert!(reports.iter().all(|r| !r.contains("secret")), "{reports:?}");
    }
}
