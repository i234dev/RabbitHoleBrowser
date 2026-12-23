//! The live view must answer only the person who was given its URL, not a web
//! page in their browser (DNS rebinding), and must not be tied up by a client.
use rabbithole_agent::live::Live;
use rabbithole_engine::{Engine, Viewport};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const CAPTION: &str = "CAPTION-MARKER private tab";

struct View {
    live: Live,
    address: SocketAddr,
    /// `/TOKEN/`
    base: String,
    png: Vec<u8>,
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    raw: Vec<u8>,
}

impl Reply {
    fn all(&self, name: &str) -> Vec<&str> {
        self.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect()
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn view() -> View {
    let live = Live::start(0).unwrap();
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(3, 2, image::Rgba([0, 128, 0, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    live.publish(png.clone(), CAPTION.into());
    let rest = live.url.strip_prefix("http://").unwrap();
    let slash = rest.find('/').unwrap();
    let address = rest[..slash].parse().unwrap();
    let base = rest[slash..].to_string();
    View { live, address, base, png }
}

fn connect(address: SocketAddr) -> TcpStream {
    let s = TcpStream::connect(address).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.set_write_timeout(Some(Duration::from_secs(20))).unwrap();
    s
}

/// Read until the server closes (or resets) the connection.
fn read_reply(s: &mut TcpStream) -> Reply {
    let mut raw = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted) => break,
            Err(e) => panic!("the server kept the connection open: {e}"),
        }
    }
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n");
    let (head, body) = match split {
        Some(i) => (String::from_utf8_lossy(&raw[..i]).into_owned(), raw[i + 4..].to_vec()),
        None => (String::new(), Vec::new()),
    };
    let mut lines = head.split("\r\n");
    let status = lines.next().and_then(|l| l.split(' ').nth(1)).and_then(|c| c.parse().ok()).unwrap_or(0);
    let headers = lines.filter_map(|l| l.split_once(':')).map(|(n, v)| (n.to_string(), v.trim().to_string())).collect();
    Reply { status, headers, body, raw }
}

impl View {
    fn host(&self) -> String {
        format!("Host: {}", self.address)
    }

    fn send(&self, request_line: &str, headers: &[&str]) -> Reply {
        let mut request = format!("{request_line}\r\n");
        for h in headers {
            request.push_str(h);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        let mut s = connect(self.address);
        let _ = s.write_all(request.as_bytes());
        read_reply(&mut s)
    }

    fn get(&self, path: &str, extra: &[&str]) -> Reply {
        let host = self.host();
        let mut headers = vec![host.as_str()];
        headers.extend_from_slice(extra);
        self.send(&format!("GET {path} HTTP/1.1"), &headers)
    }

    fn paths(&self) -> [String; 3] {
        [self.base.clone(), format!("{}status", self.base), format!("{}frame.png?v=1", self.base)]
    }

    fn assert_no_leak(&self, r: &Reply, what: &str) {
        assert!(!contains(&r.raw, b"CAPTION-MARKER"), "{what}: caption leaked");
        assert!(!contains(&r.raw, &self.png[..8]), "{what}: image leaked");
    }

    fn assert_refused(&self, r: &Reply, status: u16, what: &str) {
        self.assert_no_leak(r, what);
        assert_eq!(r.status, status, "{what}: {}", String::from_utf8_lossy(&r.raw));
        assert!(r.body.is_empty(), "{what}: refusal has a body");
        assert_common_headers(r, what);
    }
}

fn assert_common_headers(r: &Reply, what: &str) {
    for (name, value) in [
        ("Cache-Control", "no-store"),
        ("X-Content-Type-Options", "nosniff"),
        ("Referrer-Policy", "no-referrer"),
        ("Cross-Origin-Resource-Policy", "same-origin"),
        ("X-Frame-Options", "DENY"),
    ] {
        assert_eq!(r.all(name), [value], "{what}: {name}");
    }
    assert!(!r.headers.iter().any(|(n, _)| n.to_ascii_lowercase().starts_with("access-control-")), "{what}: CORS header");
}

#[test]
fn url_carries_a_fresh_random_token() {
    let a = view();
    let b = view();
    for v in [&a, &b] {
        assert_eq!(v.live.url, format!("http://{}{}", v.address, v.base));
        assert!(v.address.ip().is_loopback());
        let token = v.base.strip_prefix('/').unwrap().strip_suffix('/').unwrap_or("");
        assert!(token.len() >= 32 && token.bytes().all(|b| b.is_ascii_hexdigit()), "token: {token:?}");
    }
    assert_ne!(a.base, b.base);
}

#[test]
fn page_status_and_frame_are_served_with_protective_headers() {
    let v = view();
    let [page, status, frame] = v.paths();
    let r = v.get(&page, &["Sec-Fetch-Site: none"]);
    assert_eq!(r.status, 200);
    assert_common_headers(&r, "page");
    assert_eq!(r.all("Content-Type"), ["text/html; charset=utf-8"]);
    let html = String::from_utf8(r.body.clone()).unwrap();
    let csp = r.all("Content-Security-Policy");
    assert_eq!(csp.len(), 1);
    let nonce = csp[0].split("'nonce-").nth(1).and_then(|s| s.split('\'').next()).expect("nonce");
    assert!(nonce.len() >= 32);
    for directive in ["default-src 'none'", "img-src 'self'", "connect-src 'self'", "frame-ancestors 'none'", "base-uri 'none'", "form-action 'none'"] {
        assert!(csp[0].split(';').any(|d| d.trim() == directive), "missing {directive}: {}", csp[0]);
    }
    assert!(csp[0].contains(&format!("script-src 'nonce-{nonce}'")) && csp[0].contains(&format!("style-src 'nonce-{nonce}'")));
    assert!(!csp[0].contains("unsafe"));
    assert!(html.contains(&format!("<script nonce=\"{nonce}\">")) && html.contains(&format!("<style nonce=\"{nonce}\">")));
    assert!(html.contains("'status'") && html.contains("'frame.png?v='"), "relative URLs: {html}");
    assert!(!html.contains(CAPTION));

    let origin = format!("Origin: http://{}", v.address);
    for extra in [vec![], vec!["Sec-Fetch-Site: same-origin"], vec![origin.as_str(), "Sec-Fetch-Site: same-origin"]] {
        let r = v.get(&status, &extra);
        assert_eq!(r.status, 200, "{extra:?}");
        assert_common_headers(&r, "status");
        assert_eq!(r.body, format!("1\n{CAPTION}").into_bytes());
        let r = v.get(&frame, &extra);
        assert_eq!(r.status, 200, "{extra:?}");
        assert_common_headers(&r, "frame");
        assert_eq!(r.all("Content-Type"), ["image/png"]);
        assert_eq!(r.body, v.png);
    }
    let lower = format!("host:   {}  ", v.address);
    assert_eq!(v.send(&format!("GET {status} HTTP/1.1"), &[&lower]).status, 200);
}

#[test]
fn paths_without_the_token_get_an_empty_404() {
    let v = view();
    let token = v.base.trim_matches('/');
    let mut wrong = token.to_string();
    let last = wrong.pop();
    wrong.push(if last == Some('0') { '1' } else { '0' });
    let mut paths: Vec<String> = ["/", "/status", "/frame.png", "/frame.png?v=1", "/favicon.ico", "/x/status"].map(String::from).to_vec();
    paths.extend([
        format!("/{wrong}/"),
        format!("/{wrong}/status"),
        format!("/{wrong}/frame.png"),
        format!("/{}/status", &token[..token.len().saturating_sub(1)]),
        format!("/{token}0/status"),
        format!("/status?{token}"),
        format!("{}other", v.base),
        format!("{}statusx", v.base),
    ]);
    for path in paths {
        v.assert_refused(&v.get(&path, &[]), 404, &path);
    }
}

#[test]
fn only_one_exact_host_is_accepted() {
    let v = view();
    let port = v.address.port();
    let good = v.host();
    let bad: Vec<Vec<String>> = vec![
        vec![],
        vec![format!("Host: localhost:{port}")],
        vec![format!("Host: rebound.example.test:{port}")],
        vec!["Host: 127.0.0.1".into()],
        vec![format!("Host: 127.0.0.1:{}", port ^ 1)],
        vec![format!("Host: 127.0.0.1.:{port}")],
        vec![format!("Host: [::1]:{port}")],
        vec![good.clone(), good.clone()],
        vec![good.clone(), "Host: rebound.example.test".into()],
        vec!["Host: rebound.example.test".into(), good.clone()],
    ];
    for path in v.paths() {
        for headers in &bad {
            let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
            v.assert_refused(&v.send(&format!("GET {path} HTTP/1.1"), &headers), 403, &format!("{path} {headers:?}"));
        }
        for target in [format!("http://{}{path}", v.address), format!("http://rebound.example.test{path}")] {
            v.assert_refused(&v.send(&format!("GET {target} HTTP/1.1"), &[&good]), 403, &target);
        }
    }
}

#[test]
fn a_foreign_origin_is_refused() {
    let v = view();
    let own = format!("Origin: http://{}", v.address);
    let cases: Vec<Vec<String>> = vec![
        vec!["Origin: null".into()],
        vec!["Origin: http://rebound.example.test".into()],
        vec![format!("Origin: https://{}", v.address)],
        vec![format!("Origin: http://localhost:{}", v.address.port())],
        vec![format!("Origin: http://{}/", v.address)],
        vec![own.clone(), own.clone()],
        vec![own.clone(), "Origin: null".into()],
    ];
    for path in v.paths() {
        for extra in &cases {
            let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
            v.assert_refused(&v.get(&path, &extra), 403, &format!("{path} {extra:?}"));
        }
        assert_eq!(v.get(&path, &[&own]).status, 200, "{path}");
    }
}

#[test]
fn a_cross_site_fetch_is_refused() {
    let v = view();
    for path in v.paths() {
        for extra in [
            &["Sec-Fetch-Site: cross-site"][..],
            &["Sec-Fetch-Site: same-site"],
            &["Sec-Fetch-Site: same-origin", "Sec-Fetch-Site: cross-site"],
            &["sec-fetch-site: none", "Sec-Fetch-Site: none"],
        ] {
            v.assert_refused(&v.get(&path, extra), 403, &format!("{path} {extra:?}"));
        }
        for extra in [&["Sec-Fetch-Site: same-origin"][..], &["Sec-Fetch-Site: none"]] {
            assert_eq!(v.get(&path, extra).status, 200, "{path} {extra:?}");
        }
    }
}

#[test]
fn only_get_is_allowed() {
    let v = view();
    let host = v.host();
    for path in v.paths() {
        for method in ["POST", "HEAD", "PUT", "DELETE", "OPTIONS", "get"] {
            v.assert_refused(&v.send(&format!("{method} {path} HTTP/1.1"), &[&host]), 405, &format!("{method} {path}"));
        }
    }
}

#[test]
fn an_oversized_head_is_refused() {
    let v = view();
    let status = &v.paths()[1];
    let endless_line = format!("GET {status} HTTP/1.1\r\n{}\r\nX-Long: {}", v.host(), "a".repeat(17 * 1024));
    let many_lines = format!("GET {status} HTTP/1.1\r\n{}\r\n{}\r\n", v.host(), "X-A: bbbbbbbbbbbbbbbbbbbbbbbb\r\n".repeat(600));
    for request in [endless_line, many_lines] {
        let mut s = connect(v.address);
        let started = Instant::now();
        let _ = s.write_all(request.as_bytes());
        let r = read_reply(&mut s);
        v.assert_no_leak(&r, "oversized head");
        assert!(r.status == 431 || r.raw.is_empty(), "{}", r.status);
        assert!(started.elapsed() < Duration::from_secs(4), "the size limit did not apply before the time limit");
    }
}

/// The whole head has one deadline, so sending a byte now and then does not help.
#[test]
fn a_slow_drip_is_cut_off() {
    let v = view();
    let mut s = connect(v.address);
    s.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    let request = format!("GET {} HTTP/1.1\r\n{}\r\n", v.paths()[1], v.host());
    let mut bytes = request.bytes().chain(std::iter::repeat(b'x'));
    let started = Instant::now();
    let mut raw = Vec::new();
    loop {
        assert!(started.elapsed() < Duration::from_secs(12), "a dripping client is still connected");
        if s.write_all(&[bytes.next().unwrap()]).is_err() {
            break;
        }
        let mut chunk = [0; 512];
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    assert!(!contains(&raw, b"CAPTION-MARKER"));
}

#[test]
fn stalled_connections_are_limited_and_expire() {
    let v = view();
    let mut held: Vec<TcpStream> = (0..80).map(|_| connect(v.address)).collect();
    std::thread::sleep(Duration::from_millis(500));
    let mut open = 0;
    for s in &mut held {
        s.set_nonblocking(true).unwrap();
        let mut chunk = [0; 512];
        if matches!(s.read(&mut chunk), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock) {
            open += 1;
        }
    }
    assert!(open <= 32, "{open} stalled connections are all being served");
    // The silent ones are dropped after their deadline, although still open here.
    let started = Instant::now();
    loop {
        let r = v.get(&v.paths()[1], &[]);
        if r.status == 200 {
            break;
        }
        v.assert_no_leak(&r, "over the limit");
        assert!(started.elapsed() < Duration::from_secs(12), "stalled connections never expired");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Any page in the person's browser can open connections here without the
/// token. That must neither shut the viewer out nor cut off a reply to them.
#[test]
fn a_flood_of_idle_connections_does_not_starve_the_viewer() {
    let v = view();
    let large: Vec<u8> = (0..8 << 20).map(|i| (i % 251) as u8).collect();
    v.live.publish(large.clone(), CAPTION.into());
    // A reply in progress, not read until the flood has passed over it.
    let mut frame = connect(v.address);
    write!(frame, "GET {} HTTP/1.1\r\n{}\r\n\r\n", v.paths()[2], v.host()).unwrap();
    let mut first = [0; 1];
    frame.read_exact(&mut first).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let opened = Arc::new(AtomicUsize::new(0));
    let flood: Vec<_> = (0..2)
        .map(|_| {
            let (address, stop, opened) = (v.address, stop.clone(), opened.clone());
            std::thread::spawn(move || {
                // Keep every connection the server still holds, as a hostile page would.
                let mut held: Vec<TcpStream> = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    if let Ok(s) = TcpStream::connect_timeout(&address, Duration::from_secs(1)) {
                        opened.fetch_add(1, Ordering::Relaxed);
                        if s.set_nonblocking(true).is_ok() && held.len() < 200 {
                            held.push(s);
                        }
                    }
                    held.retain_mut(|s| matches!(s.read(&mut [0; 512]), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
                    std::thread::sleep(Duration::from_millis(1));
                }
            })
        })
        .collect();
    let started = Instant::now();
    while opened.load(Ordering::Relaxed) < 200 {
        assert!(started.elapsed() < Duration::from_secs(10), "the flood did not get going");
        std::thread::sleep(Duration::from_millis(5));
    }

    let before = opened.load(Ordering::Relaxed);
    for poll in 0..30 {
        // Like the page itself, ask again if a request is lost.
        let asked = Instant::now();
        loop {
            let r = v.get(&v.paths()[1], &[]);
            if r.status == 200 {
                assert_eq!(r.body, format!("2\n{CAPTION}").into_bytes());
                break;
            }
            assert!(asked.elapsed() < Duration::from_secs(2), "poll {poll} got no answer: {}", r.status);
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let during = opened.load(Ordering::Relaxed) - before;
    stop.store(true, Ordering::Relaxed);
    for t in flood {
        t.join().unwrap();
    }
    assert!(during >= 200, "only {during} connections during the polls");

    let mut raw = first.to_vec();
    frame.read_to_end(&mut raw).unwrap();
    assert!(raw.ends_with(&large), "the reply in progress was cut off at {} bytes", raw.len());
}

/// A browser may open connections ahead of need and say nothing on them.
#[test]
fn spare_idle_connections_are_harmless_and_dropped_soon() {
    let v = view();
    let mut spare: Vec<TcpStream> = (0..6).map(|_| connect(v.address)).collect();
    let started = Instant::now();
    for path in v.paths() {
        assert_eq!(v.get(&path, &[]).status, 200, "{path}");
    }
    for s in &mut spare {
        assert!(read_reply(s).raw.is_empty());
    }
    assert!(started.elapsed() < Duration::from_secs(4), "silent connections are kept too long");
}

/// The printed URL, opened as it is, polls and shows what was published.
#[test]
fn the_printed_url_works_in_the_engine() {
    let v = view();
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load(&v.live.url, Viewport { width: 800.0, height: 600.0 }).unwrap();
    let mut shown = |caption: &str| {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            engine.tick(&mut page);
            let state = engine.eval_in_page(&mut page, "document.getElementById('c').textContent + '|' + document.getElementById('f').naturalWidth");
            if state.contains(caption) && state.contains("|3") {
                return;
            }
            assert!(Instant::now() < end, "live page shows {state}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    shown(CAPTION);
    v.live.publish(v.png.clone(), "SECOND-CAPTION".into());
    shown("SECOND-CAPTION");
}
