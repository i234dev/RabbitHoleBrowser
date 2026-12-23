//! Forged requests against what a renderer may ask for and what it gets back.
//! Own pages live on `127.0.0.1`, the other site on `localhost`.

use super::*;
use rabbithole_engine::net::{RedirectMode, ResponseType};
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

/// Closing with a body unread would reset the connection under the answer.
fn drain_body(head: &str, stream: &mut TcpStream) {
    let length = header_of(head, "content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let _ = std::io::Read::read_exact(stream, &mut vec![0; length]);
}

/// The other site. `allow` is the origin `/cors` and `/font-own` admit.
fn other_server(allow: Arc<Mutex<String>>, seen: Seen) -> u16 {
    serve_conn(move |head, mut stream| {
        drain_body(&head, &mut stream);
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
            drain_body(&head, &mut stream);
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

    fn arrived(&self) -> usize {
        self.seen.lock().unwrap().len()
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

#[test]
fn untyped_cross_origin_requests_are_plain_element_loads() {
    let r = Rig::new();
    let (own, other) = (r.own.clone(), r.other.clone());
    let target = || r.request(&format!("{other}/image"), Destination::Image);
    let method = |m: &str| {
        let mut req = target();
        req.method = m.into();
        req
    };
    let body = |mut req: Request| {
        req.body = Some(rabbithole_engine::net::Body { content_type: "text/plain".into(), data: b"x".to_vec() });
        req
    };
    let refused: Vec<(&str, Request)> = vec![
        ("POST", body(method("POST"))),
        ("PUT", body(method("PUT"))),
        ("DELETE", method("DELETE")),
        ("HEAD", method("HEAD")),
        ("GET with a body", body(target())),
        ("custom header", target().with_header("X-Token", "1")),
        ("authorization", target().with_header("Authorization", "Basic eDp5")),
        ("content type", target().with_header("Content-Type", "application/json")),
        ("manual redirect", target().with_redirect(RedirectMode::Manual)),
        ("error redirect", target().with_redirect(RedirectMode::Error)),
    ];
    for (what, req) in refused {
        let before = r.arrived();
        let result = r.fetch(req);
        assert!(matches!(&result, Err(FetchError::Other(m)) if m.contains("refused by the browser")), "{what}: {:?}", result.map(|x| x.0.status));
        assert_eq!(r.arrived(), before, "{what}: nothing is sent");
    }
    // What media and element loads send.
    let req = target().with_header("Range", "bytes=0-").with_header("Accept", "*/*");
    assert_eq!(r.fetch(req).expect("a plain load").1, PNG);
    // A same-origin request with its own headers may not carry them away.
    let before = r.arrived();
    let req = r.request(&format!("{own}away/image"), Destination::Image).with_header("X-Token", "1");
    let (head, _) = r.fetch(req).expect("the redirect itself");
    assert_eq!(head.status, 302);
    assert_eq!(r.arrived(), before, "not followed");
}

#[test]
fn no_cors_requests_lose_the_headers_a_page_cannot_set() {
    let r = Rig::new();
    let other = r.other.clone();
    let req = r.request(&format!("{other}/image"), Destination::Empty).with_mode(RequestMode::NoCors, CredentialsMode::Include)
        .with_header("X-Token", "1").with_header("Authorization", "Basic eDp5").with_header("Accept-Language", "es");
    r.fetch(req).expect("an opaque answer");
    let seen = r.seen.lock().unwrap();
    let head = &seen.last().expect("sent").2;
    assert!(head.contains("accept-language: es"), "{head}");
    assert!(!head.contains("x-token") && !head.contains("authorization"), "{head}");
    drop(seen);
    // The body's type is a header too.
    let post = |url: String, content_type: &str, redirect| {
        let mut req = r.request(&url, Destination::Empty).with_mode(RequestMode::NoCors, CredentialsMode::Include).with_redirect(redirect);
        req.method = "POST".into();
        req.body = Some(rabbithole_engine::net::Body { content_type: content_type.into(), data: b"{}".to_vec() });
        r.fetch(req).unwrap_or_else(|e| panic!("{content_type}: {e}"));
    };
    let last = |seen: &Seen| seen.lock().unwrap().last().expect("sent").2.clone();
    for content_type in ["application/json", "application/csp-report"] {
        post(format!("{other}/image"), content_type, RedirectMode::Follow);
        assert!(!last(&r.seen).contains("content-type:"), "{content_type}: {}", last(&r.seen));
    }
    post(format!("{other}/image"), "text/plain;charset=UTF-8", RedirectMode::Follow);
    assert!(last(&r.seen).contains("content-type: text/plain;charset=utf-8"), "{}", last(&r.seen));
    // A violation report to the page's own server, as the engine sends it.
    post(format!("{}page", r.own), "application/csp-report", RedirectMode::Error);
    assert!(last(&r.own_seen).contains("content-type: application/csp-report"), "{}", last(&r.own_seen));
}

#[test]
fn cross_origin_fonts_need_the_servers_permission() {
    let r = Rig::new();
    let (own, other) = (r.own.clone(), r.other.clone());
    let font = |url: String| r.request(&url, Destination::Font);
    for path in ["font", "font-wrong"] {
        let result = r.fetch(font(format!("{other}/{path}")));
        assert!(result.is_err(), "{path}: {:?}", result.map(|x| x.1));
    }
    let result = r.fetch(font(format!("{own}away/font")));
    assert!(result.is_err(), "after a redirect: {:?}", result.map(|x| x.1));
    for url in [format!("{other}/font-star"), format!("{other}/font-own"), format!("{own}font"), format!("{own}away/font-star")] {
        assert_eq!(r.fetch(font(url.clone())).unwrap_or_else(|e| panic!("{url}: {e}")).1, b"wOF2font");
    }
    // A sandboxed document loading from its own server, as the engine allows.
    let mut sandboxed = font(format!("{own}font"));
    sandboxed = sandboxed.from_client(Initiator::Opaque(Some(u(&own))));
    assert_eq!(r.fetch(sandboxed).expect("own server").1, b"wOF2font");
}

#[test]
fn a_cross_origin_answer_outside_cors_carries_only_what_the_loaders_read() {
    let r = Rig::new();
    let (own, other) = (r.own.clone(), r.other.clone());
    let (head, _) = r.fetch(r.request(&format!("{other}/script"), Destination::Script)).unwrap();
    let mut got = names(&head);
    got.sort();
    assert_eq!(got, ["content-length", "content-type", "timing-allow-origin"]);
    // A CORS answer is cut to the safelisted and exposed names here too.
    let req = r.request(&format!("{other}/cors"), Destination::Empty).with_mode(RequestMode::Cors, CredentialsMode::SameOrigin);
    let (head, _) = r.fetch(req).unwrap();
    let mut got = names(&head);
    got.sort();
    assert_eq!(got, ["content-length", "content-type"]);
    for (url, dest) in [(format!("{own}script"), Destination::Script), (format!("{own}page"), Destination::Document)] {
        let (head, _) = r.fetch(r.request(&url, dest)).unwrap();
        assert!(names(&head).iter().any(|n| n == "x-secret"), "{url}: {:?}", names(&head));
    }
}

/// Every mode, destination, redirect mode, credentials mode and claimed
/// client, against a resource without CORS permission (`/secret`), the same
/// behind a redirect from an own URL, and a picture without it.
#[test]
fn no_forged_combination_reads_another_origin() {
    let r = Rig::new();
    let (own, other) = (r.own.clone(), r.other.clone());
    let modes = [None, Some(RequestMode::Cors), Some(RequestMode::NoCors), Some(RequestMode::SameOrigin), Some(RequestMode::Navigate)];
    let dests = {
        use Destination::*;
        [Document, Frame, IFrame, Image, Style, Script, Worker, SharedWorker, AudioWorklet, PaintWorklet, Font, Audio, Video, Empty]
    };
    let redirects = [RedirectMode::Follow, RedirectMode::Error, RedirectMode::Manual];
    let credentials = [CredentialsMode::Omit, CredentialsMode::SameOrigin, CredentialsMode::Include];
    let clients = [
        ("own", Initiator::of(&u(&own))),
        ("foreign", Initiator::of(&u(&other))),
        ("opaque", Initiator::Opaque(Some(u(&own)))),
        ("browser", Initiator::Browser),
        ("missing", Initiator::default()),
    ];
    let (mut wrong, mut pictures) = (Vec::new(), 0);
    for mode in modes {
        for dest in dests {
            for redirect in redirects {
                for credential in credentials {
                    for (name, client) in &clients {
                        for url in [format!("{other}/secret"), format!("{own}away/secret"), format!("{other}/image")] {
                            let mut req = Request::get(u(&url)).with_dest(dest).with_redirect(redirect).from_client(client.clone());
                            req.mode = mode;
                            req.credentials = credential;
                            let Ok((head, body)) = r.fetch(req) else { continue };
                            // The own URL's redirect response is the own server's.
                            if head.status == 302 || body.is_empty() && head.headers.is_empty() {
                                continue;
                            }
                            // A picture reaches the renderer that draws it.
                            let element = url.ends_with("/image") && mode.is_none() && !dest.is_navigation() && head.kind == ResponseType::Basic;
                            if element {
                                pictures += 1;
                            } else {
                                wrong.push(format!("{url} {mode:?} {dest:?} {redirect:?} {credential:?} {name}: {:?}", head.kind));
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} combinations, first: {:#?}", wrong.len(), &wrong[..wrong.len().min(12)]);
    assert!(pictures > 0, "element loads still work");
}

#[test]
fn a_page_uses_a_cross_origin_font_only_with_permission_in_both_modes() {
    const FONT: &[u8] = include_bytes!("../../../../../../assets/fonts/DejaVuSansMono.ttf");
    let other = serve_conn(|head, mut stream| {
        let extra = if path_of(&head) == "/allowed" { "Access-Control-Allow-Origin: *\r\n" } else { "" };
        respond(&mut stream, "font/ttf", extra, FONT);
    });
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let record = asked.clone();
    let port = serve_conn(move |head, mut stream| {
        let path = path_of(&head);
        record.lock().unwrap().push(path.clone());
        if path == "/local" {
            return respond(&mut stream, "font/ttf", "", FONT);
        }
        if let Some(target) = [("/moved", "plain"), ("/shared", "allowed")].iter().find(|(from, _)| *from == path).map(|(_, to)| to) {
            return redirect(&mut stream, "", &format!("http://localhost:{other}/{target}"));
        }
        let mut page = String::from("<!doctype html><body>");
        for (family, url) in [("plain", format!("http://localhost:{other}/plain")), ("allowed", format!("http://localhost:{other}/allowed")), ("moved", "/moved".into()), ("shared", "/shared".into()), ("local", "/local".into())] {
            page += &format!("<style>@font-face{{font-family:{family};src:url({url}) format('truetype')}}</style><p><span style='font:40px {family}'>iiiiiiiiii</span></p>");
        }
        respond(&mut stream, "text/html", "", page.as_bytes());
    });
    let url = format!("http://127.0.0.1:{port}/");
    // Ten narrow letters are wide only in the monospaced face.
    let used = "[...document.querySelectorAll('span')].map((s,i)=>'plain,allowed,moved,shared,local'.split(',')[i]+'='+(s.getBoundingClientRect().width>200)).join()";
    let settled = |handle: &ContentHandle, rx: &Received| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !eval(handle, rx, used).contains("allowed=true") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_secs(1));
        eprintln!("fonts: asked {:?} widths {}", asked.lock().unwrap(), eval(handle, rx, "[...document.querySelectorAll('span')].map(s=>s.getBoundingClientRect().width).join()"));
        eval(handle, rx, used)
    };

    let (cfg, _jar) = cfg_with_jar();
    let (sink, rx) = sink();
    let thread = ContentHandle::spawn(1, 1, cfg.clone(), sink);
    assert!(thread.renderer_pid().is_none());
    thread.send(ToContent::SetActive(true));
    navigate(&thread, &url);
    let in_thread = settled(&thread, &rx);

    let t = TestHost::new(ProcessModel::Site, 12);
    let (handle, rx) = t.spawn_with(1, 1, Some(KEY_127), cfg);
    navigate(&handle, &url);
    let in_process = settled(&handle, &rx);

    eprintln!("fonts: thread {in_thread}; process {in_process}");
    for seen in [&in_thread, &in_process] {
        assert_eq!(seen.trim_matches('\''), "plain=false,allowed=true,moved=false,shared=true,local=true");
    }
}
