//! `sessionStorage` belongs to the browsing context, not to one document: it
//! is still there when the context shows another page of the same origin.

use rabbithole_engine::{net::Url, Engine, Page, Viewport};
use std::time::{Duration, Instant};

fn engine() -> Engine {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine
}

fn page(engine: &mut Engine, at: &str, body: &str) -> Page {
    engine.load_html(&format!("<!doctype html><body>{body}"), Url::parse(at).unwrap(), Viewport { width: 800.0, height: 600.0 })
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

#[test]
fn a_later_document_of_the_same_origin_reads_the_session_area() {
    let mut engine = engine();
    let mut first = page(&mut engine, "http://a.example.test/one", "<p>one");
    eval(&engine, &mut first, "sessionStorage.setItem('k', 'v'); sessionStorage.setItem('gone', 'x'); sessionStorage.removeItem('gone')");
    drop(first);
    let mut second = page(&mut engine, "http://a.example.test/two", "<script>window.atLoad = sessionStorage.getItem('k')</script>");
    assert_eq!(eval(&engine, &mut second, "[window.atLoad, sessionStorage.length, sessionStorage.getItem('gone')].join()"), "v,1,");
    eval(&engine, &mut second, "sessionStorage.clear()");
    drop(second);
    let mut third = page(&mut engine, "http://a.example.test/three", "<p>three");
    assert_eq!(eval(&engine, &mut third, "String(sessionStorage.length)"), "0");
}

#[test]
fn each_origin_keeps_its_own_area() {
    let mut engine = engine();
    let mut a = page(&mut engine, "http://a.example.test/", "<p>a");
    eval(&engine, &mut a, "sessionStorage.setItem('k', 'a')");
    for other in ["https://a.example.test/", "http://a.example.test:81/", "http://b.example.test/"] {
        let mut b = page(&mut engine, other, "<p>b");
        assert_eq!(eval(&engine, &mut b, "String(sessionStorage.getItem('k'))"), "null", "{other}");
        eval(&engine, &mut b, "sessionStorage.setItem('k', 'b')");
    }
    let mut again = page(&mut engine, "http://a.example.test/", "<p>a");
    assert_eq!(eval(&engine, &mut again, "sessionStorage.getItem('k')"), "a");
}

#[test]
fn the_quota_counts_what_earlier_documents_stored() {
    let mut engine = engine();
    let mut first = page(&mut engine, "http://a.example.test/", "<p>one");
    // The area holds 5 MiB characters.
    assert_eq!(eval(&engine, &mut first, "sessionStorage.setItem('big', 'x'.repeat(3 * 1024 * 1024)); 'stored'"), "stored");
    let mut second = page(&mut engine, "http://a.example.test/", "<p>two");
    assert_eq!(eval(&engine, &mut second, "try { sessionStorage.setItem('more', 'x'.repeat(3 * 1024 * 1024)); 'stored' } catch (e) { e.name }"), "QuotaExceededError");
}

#[test]
fn another_engine_is_another_session() {
    let mut one = engine();
    let mut a = page(&mut one, "http://a.example.test/", "<p>a");
    eval(&one, &mut a, "sessionStorage.setItem('k', 'v')");
    let mut two = engine();
    let mut b = page(&mut two, "http://a.example.test/", "<p>a");
    assert_eq!(eval(&two, &mut b, "String(sessionStorage.getItem('k'))"), "null");
}

/// A page that can open windows, holding `k` = `v`.
fn opener() -> (Engine, Page) {
    let mut engine = engine();
    engine.aux_windows = true;
    let mut a = page(&mut engine, "http://a.example.test/", "<p>a");
    eval(&engine, &mut a, "sessionStorage.setItem('k', 'v'); localStorage.setItem('k', 'l')");
    (engine, a)
}

#[test]
fn a_window_with_an_opener_starts_with_a_copy() {
    let (engine, mut a) = opener();
    let js = "window.w = window.open(''); \
        const first = w.sessionStorage.getItem('k'); \
        sessionStorage.setItem('k', 'opener'); sessionStorage.setItem('later', 'x'); \
        w.sessionStorage.setItem('k', 'popup'); \
        [first, w.sessionStorage.getItem('k'), w.sessionStorage.getItem('later'), sessionStorage.getItem('k')].join()";
    assert_eq!(eval(&engine, &mut a, js), "v,popup,,opener");
}

#[test]
fn reopening_a_named_window_copies_nothing() {
    let (engine, mut a) = opener();
    let js = "window.w = window.open('', 'n'); w.sessionStorage.setItem('k', 'own'); \
        sessionStorage.setItem('k', 'changed'); \
        window.open('', 'n').sessionStorage.getItem('k')";
    assert_eq!(eval(&engine, &mut a, js), "own");
}

#[test]
fn session_storage_events_stay_in_their_tab() {
    let (engine, mut a) = opener();
    eval(&engine, &mut a, "window.got = []; addEventListener('storage', e => got.push((e.storageArea === localStorage ? 'local:' : 'session:') + e.newValue)); \
        window.w = window.open(''); w.sessionStorage.setItem('k', 's'); w.localStorage.setItem('k', 'm')");
    let deadline = Instant::now() + Duration::from_secs(10);
    // The localStorage event, queued after the other, marks the end.
    while !eval(&engine, &mut a, "got.join()").contains("local:m") {
        assert!(Instant::now() < deadline, "no localStorage event: {}", eval(&engine, &mut a, "got.join()"));
        engine.tick(&mut a);
    }
    assert_eq!(eval(&engine, &mut a, "got.join()"), "local:m");
}

#[test]
fn many_origins_share_one_tabs_limit() {
    let mut engine = engine();
    // Each origin may hold 5 MiB characters and the tab 25 MiB.
    let fill = "try { sessionStorage.setItem('k', 'x'.repeat(5 * 1024 * 1024 - 100)); 'stored' } catch (e) { e.name }";
    for n in 0..5 {
        let mut page = page(&mut engine, &format!("http://o{n}.example.test/"), "<p>");
        assert_eq!(eval(&engine, &mut page, fill), "stored", "origin {n}");
    }
    let mut sixth = page(&mut engine, "http://o5.example.test/", "<p>");
    assert_eq!(eval(&engine, &mut sixth, fill), "QuotaExceededError");
    assert_eq!(eval(&engine, &mut sixth, "sessionStorage.setItem('small', 's'); 'stored'"), "stored");
    let mut first = page(&mut engine, "http://o0.example.test/", "<p>");
    eval(&engine, &mut first, "sessionStorage.clear()");
    let mut sixth = page(&mut engine, "http://o5.example.test/", "<p>");
    assert_eq!(eval(&engine, &mut sixth, fill), "stored", "cleared room is free again");
}
