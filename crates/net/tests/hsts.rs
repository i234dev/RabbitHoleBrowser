//! Strict Transport Security: which requests leave in clear text.

#[path = "support/dual.rs"]
mod dual;

use dual::{answer, fetcher, serve, serve_as, Server};
use rabbithole_net::{Body, Destination, Fetcher, Initiator, RedirectHandoff, Request, Url, WebSocket};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const STRICT: &str = "Strict-Transport-Security: max-age=1000";
const ALL: &str = "Strict-Transport-Security: max-age=1000; includeSubDomains";

fn typed(url: Url) -> Request {
    Request::get(url).from_client(Initiator::Browser)
}

fn part(url: Url, dest: Destination, page: &Url) -> Request {
    Request::get(url).with_dest(dest).from_client(Initiator::of(page))
}

/// Whether each request since the last look came encrypted.
fn encrypted(server: &Server) -> Vec<bool> {
    server.seen().iter().map(|r| r.tls).collect()
}

fn know(f: &Fetcher, host: &str) {
    f.hsts.note(&Url::parse_absolute(&format!("https://{host}/")).unwrap(), "max-age=1000; includeSubDomains");
}

#[test]
fn a_host_that_asked_for_https_is_never_asked_in_clear_text_again() {
    let server = serve(|r| answer("200 OK", if r.path == "/off" { &["Strict-Transport-Security: max-age=0"] } else { &[ALL] }, "x"));
    let f = fetcher();
    // Said without encryption it counts for nothing.
    f.request(&typed(server.url("http", "a.test", "/"))).unwrap();
    f.request(&typed(server.url("http", "a.test", "/"))).unwrap();
    assert_eq!(encrypted(&server), [false, false]);
    f.request(&typed(server.url("https", "a.test", "/"))).unwrap();
    let answer = f.request(&typed(server.url("http", "x.a.test", "/p?q#f"))).unwrap();
    assert_eq!((answer.url.scheme.as_str(), answer.url.host.as_str()), ("https", "x.a.test"));
    // A window of its own knows nothing of it.
    fetcher().request(&typed(server.url("http", "a.test", "/"))).unwrap();
    assert_eq!(encrypted(&server), [true, true, false]);
    f.request(&typed(server.url("http", "a.test", "/off"))).unwrap();
    f.request(&typed(server.url("http", "a.test", "/off"))).unwrap();
    assert_eq!(encrypted(&server), [true, false]);
}

#[test]
fn a_connection_with_a_bad_certificate_teaches_nothing_and_has_no_way_past() {
    let bad = serve_as(false, |_| answer("200 OK", &[STRICT], "x"));
    let f = fetcher();
    assert!(f.request(&typed(bad.url("https", "a.test", "/"))).is_err());
    assert!(f.hsts.is_empty());
    // Known already: the error stays, clear text is not tried instead.
    know(&f, "a.test");
    assert!(f.request(&typed(bad.url("http", "a.test", "/"))).is_err());
    assert!(bad.seen().is_empty());
}

#[test]
fn every_hop_of_a_redirect_is_looked_up() {
    let server = serve(|r| match (r.host(), r.path.as_str()) {
        ("a.test", "/go") => answer("307 Temporary Redirect", &[&format!("Location: http://b.test:{}/end", r.header("host").unwrap().split(':').nth(1).unwrap())], ""),
        _ => answer("200 OK", &[], "end"),
    });
    let f = fetcher();
    know(&f, "b.test");
    let mut form = typed(server.url("http", "a.test", "/go"));
    form.method = "POST".into();
    form.body = Some(Body { content_type: "text/plain".into(), data: b"secret=1".to_vec() });
    assert_eq!(f.request(&form).unwrap().url.scheme, "https");
    let seen = server.seen();
    assert_eq!(seen.iter().map(|r| (r.tls, r.method.as_str(), r.body.as_str())).collect::<Vec<_>>(), [(false, "POST", "secret=1"), (true, "POST", "secret=1")]);
}

#[test]
fn the_browser_hears_of_the_new_address_before_anything_is_sent() {
    let server = serve(|_| answer("200 OK", &[], "x"));
    let f = fetcher();
    know(&f, "a.test");
    let next: Arc<Mutex<Vec<(u16, Url)>>> = Arc::default();
    let heard = next.clone();
    let mut request = typed(server.url("http", "a.test", "/p#f"));
    request.redirect_handoff = Some(RedirectHandoff(Arc::new(move |n| { heard.lock().unwrap().push((n.status, n.request.url.clone())); true })));
    assert!(f.request(&request).is_err());
    assert_eq!(*next.lock().unwrap(), [(307, server.url("https", "a.test", "/p#f"))]);
    assert!(server.seen().is_empty());
}

#[test]
fn other_sites_neither_read_nor_write_what_is_known_of_a_host() {
    let server = serve(|_| answer("200 OK", &[ALL], "x"));
    let mut f = fetcher();
    let page = server.url("http", "a.test", "/");
    // Written: only by the page's own site.
    f.request(&part(server.url("https", "b.test", "/i"), Destination::Image, &page)).unwrap();
    assert!(f.hsts.is_empty());
    f.request(&part(server.url("https", "x.a.test", "/i"), Destination::Image, &page)).unwrap();
    assert_eq!(f.hsts.len(), 1);
    server.seen();
    // Read: the same.
    know(&f, "b.test");
    f.request(&part(server.url("http", "b.test", "/i"), Destination::Image, &page)).unwrap();
    f.request(&part(server.url("http", "x.a.test", "/i"), Destination::Image, &page)).unwrap();
    f.request(&part(server.url("http", "b.test", "/f"), Destination::IFrame, &page)).unwrap();
    assert_eq!(encrypted(&server), [false, true, false]);
    // A frame of the other site speaks for the tab it is in, not for itself.
    f.top_page = Some(page.clone());
    f.request(&part(server.url("http", "b.test", "/i"), Destination::Image, &server.url("http", "b.test", "/f"))).unwrap();
    assert_eq!(encrypted(&server), [false]);
    // Nor does what an `<embed>` calls a document.
    f.framed = true;
    f.request(&part(server.url("http", "b.test", "/e"), Destination::Document, &page)).unwrap();
    assert_eq!(encrypted(&server), [false]);
    f.framed = false;
    // The user going there does.
    f.request(&Request::get(server.url("http", "b.test", "/")).from_client(Initiator::of(&page))).unwrap();
    assert_eq!(encrypted(&server), [true]);
}

#[test]
fn an_insecure_part_of_a_secure_page_stays_blocked() {
    let server = serve(|_| answer("200 OK", &[], "x"));
    let f = fetcher();
    know(&f, "a.test");
    let page = server.url("https", "a.test", "/");
    let error = f.request(&part(server.url("http", "a.test", "/s.js"), Destination::Script, &page)).unwrap_err().to_string();
    assert!(error.contains("Mixed Content"), "{error}");
    assert!(server.seen().is_empty());
}

#[test]
fn an_answer_from_the_cache_says_nothing_new() {
    let server = serve(|_| answer("200 OK", &[STRICT, "Cache-Control: max-age=1000"], "x"));
    let f = fetcher();
    let url = server.url("https", "a.test", "/");
    f.request(&typed(url.clone())).unwrap();
    assert_eq!(f.hsts.len(), 1);
    f.hsts.clear();
    f.request(&typed(url)).unwrap();
    assert_eq!(server.seen().len(), 1, "the second came from the cache");
    assert!(f.hsts.is_empty());
}

#[test]
fn sockets_of_a_known_host_are_encrypted() {
    let server = serve(|_| answer("400 Bad Request", &[], ""));
    let f = fetcher();
    let page = Initiator::of(&server.url("http", "a.test", "/"));
    let open = |url: Url| {
        let socket = WebSocket::connect(&f, &url, &[], &page, None).unwrap();
        socket.next_event(Duration::from_secs(10)).expect("an answer");
        encrypted(&server)
    };
    assert_eq!(open(server.url("ws", "a.test", "/s")), [false]);
    know(&f, "a.test");
    know(&f, "b.test");
    assert_eq!(open(server.url("ws", "a.test", "/s")), [true]);
    assert_eq!(open(server.url("ws", "b.test", "/s")), [false], "another site's");
}
