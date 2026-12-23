//! Forged requests against what a renderer gets back.
//! Own pages live on `127.0.0.1`, the other site on `localhost`.

use super::*;
use rabbithole_engine::net::RedirectMode;
use std::io::Write as _;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x01\0\0\0\x01\x08\x02\0\0\0";

/// `(method, path, head)` of every request that arrived.
type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

fn method_of(head: &str) -> String {
    head.split_whitespace().next().unwrap_or_default().to_string()
}

fn redirect(stream: &mut TcpStream, extra: &str, to: &str) {
    let _ = stream.write_all(format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n").as_bytes());
}

const EXTRA: &str = "X-Secret: 1\r\nServer: s\r\nTiming-Allow-Origin: *\r\nCache-Control: no-store\r\n";

/// The other site. `allow` is the origin `/cors` and `/font-own` admit.
fn other_server(allow: Arc<Mutex<String>>, seen: Seen) -> u16 {
    serve_conn(move |head, mut stream| {
        let path = path_of(&head);
        seen.lock().unwrap().push((method_of(&head), path.clone(), head.to_ascii_lowercase()));
        let allow = allow.lock().unwrap().clone();
        match path.split('?').next().unwrap_or("") {
            "/secret" => respond(&mut stream, "application/json", EXTRA, br#"{"secret":1}"#),
            "/cors" => respond(&mut stream, "application/json", &format!("Access-Control-Allow-Origin: {allow}\r\nAccess-Control-Allow-Credentials: true\r\n"), br#"{"shared":1}"#),
            "/image" => respond(&mut stream, "image/png", EXTRA, PNG),
            "/script" => respond(&mut stream, "text/javascript", EXTRA, b"window.a = 1;"),
            "/font" => respond(&mut stream, "font/woff2", "", b"wOF2font"),
            "/font-star" => respond(&mut stream, "font/woff2", "Access-Control-Allow-Origin: *\r\n", b"wOF2font"),
            "/font-own" => respond(&mut stream, "font/woff2", &format!("Access-Control-Allow-Origin: {allow}\r\n"), b"wOF2font"),
            "/font-wrong" => respond(&mut stream, "font/woff2", "Access-Control-Allow-Origin: http://example.test\r\n", b"wOF2font"),
            _ => respond(&mut stream, "text/plain", "", b"ok"),
        }
    })
}

struct Rig {
    raw: Raw,
    /// The process's own origin, ending in `/`.
    own: String,
    other: String,
    seen: Seen,
    own_seen: Seen,
    jar: Arc<Mutex<CookieJar>>,
    next: std::cell::Cell<u64>,
    _process: Arc<Process>,
}

impl Rig {
    fn new() -> Rig {
        let seen: Seen = Arc::default();
        let own_seen: Seen = Arc::default();
        let allow = Arc::new(Mutex::new(String::new()));
        let other = format!("http://localhost:{}", other_server(allow.clone(), seen.clone()));
        let (record, target) = (own_seen.clone(), other.clone());
        let port = serve_conn(move |head, mut stream| {
            let path = path_of(&head);
            record.lock().unwrap().push((method_of(&head), path.clone(), head.to_ascii_lowercase()));
            let name = path.trim_start_matches('/').split('/').next().unwrap_or("").to_string();
            let cookie = format!("Set-Cookie: {name}=1; Path=/\r\nSet-Cookie2: two=2\r\n");
            match name.as_str() {
                // `/away/<path>` leaves for the other site.
                "away" => redirect(&mut stream, &cookie, &format!("{target}/{}", path.trim_start_matches("/away/"))),
                "moved" => redirect(&mut stream, &cookie, "/script"),
                "script" => respond(&mut stream, "text/javascript", &format!("{cookie}{EXTRA}"), b"window.a = 1;"),
                "font" => respond(&mut stream, "font/woff2", &cookie, b"wOF2font"),
                _ => respond(&mut stream, "text/html", &format!("{cookie}{EXTRA}"), b"<!doctype html>"),
            }
        });
        let own = format!("http://127.0.0.1:{port}/");
        *allow.lock().unwrap() = own.trim_end_matches('/').to_string();
        let (cfg, jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        Rig { raw: Raw::new(end), own, other, seen, own_seen, jar, next: std::cell::Cell::new(1), _process: process }
    }

    fn fetch(&self, req: Request) -> Result<(NetHeadData, Vec<u8>), FetchError> {
        let id = self.next.get();
        self.next.set(id + 1);
        self.raw.fetch(id, req)
    }

    fn request(&self, url: &str, dest: Destination) -> Request {
        Request::get(u(url)).with_dest(dest).from_client(Initiator::of(&u(&self.own)))
    }
}

fn names(head: &NetHeadData) -> Vec<String> {
    head.headers.iter().map(|(name, _)| name.to_ascii_lowercase()).collect()
}

#[test]
fn response_cookies_are_stored_and_never_sent_to_the_renderer() {
    let r = Rig::new();
    let own = r.own.clone();
    let mut navigate = r.request(&format!("{own}page-nav"), Destination::IFrame);
    navigate.mode = Some(RequestMode::Navigate);
    let cases: Vec<(&str, Request)> = vec![
        ("page-image", r.request(&format!("{own}page-image"), Destination::Image)),
        ("page-empty", r.request(&format!("{own}page-empty"), Destination::Empty)),
        ("page-document", r.request(&format!("{own}page-document"), Destination::Document)),
        ("page-nav", navigate),
        ("page-manual", r.request(&format!("{own}page-manual"), Destination::Document).with_redirect(RedirectMode::Manual)),
        ("page-cors", r.request(&format!("{own}page-cors"), Destination::Empty).with_mode(RequestMode::Cors, CredentialsMode::Include)),
        ("page-nocors", r.request(&format!("{own}page-nocors"), Destination::Empty).with_mode(RequestMode::NoCors, CredentialsMode::Include)),
        ("page-same", r.request(&format!("{own}page-same"), Destination::Empty).with_mode(RequestMode::SameOrigin, CredentialsMode::Include)),
        ("moved", r.request(&format!("{own}moved"), Destination::Script)),
        // The redirect response itself, to a navigation and to a subresource.
        ("moved", r.request(&format!("{own}moved"), Destination::Document).with_redirect(RedirectMode::Manual)),
        ("moved", r.request(&format!("{own}moved"), Destination::Script).with_redirect(RedirectMode::Manual)),
    ];
    for (cookie, req) in cases {
        let what = format!("{cookie} {:?} {:?} {:?}", req.dest, req.mode, req.redirect);
        r.jar.lock().unwrap().clear();
        let (head, _) = r.fetch(req).unwrap_or_else(|e| panic!("{what}: {e}"));
        let leaked: Vec<String> = names(&head).into_iter().filter(|n| n.starts_with("set-cookie")).collect();
        assert!(leaked.is_empty(), "{what}: {leaked:?}");
        assert!(r.jar.lock().unwrap().script_cookies(&u(&own)).contains(&format!("{cookie}=1")), "{what}: the browser stores it");
    }
}
