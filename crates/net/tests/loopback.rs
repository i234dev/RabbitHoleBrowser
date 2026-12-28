//! Integration tests against local loopback servers: HTTP/1.1 keep-alive
//! and content codings, HTTP cache revalidation, CORS, redirect modes,
//! WebSocket echo, EventSource, and HTTP/2 (h2c prior knowledge) with
//! multiplexing, flow control, CONTINUATION, GOAWAY and fallback.

use rabbithole_net::h2::{frame, hpack};
use rabbithole_net::websocket::{accept_key, encode_frame, read_frame};
use rabbithole_net::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ------------------------------------------------------------ h1 server

#[derive(Debug, Clone)]
struct Req {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Req {
    fn header(&self, n: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.as_str())
    }
}

type Handler = Arc<dyn Fn(&Req) -> (u16, Vec<(String, String)>, Vec<u8>) + Send + Sync>;

struct Server {
    port: u16,
    log: Arc<Mutex<Vec<Req>>>,
    conns: Arc<AtomicUsize>,
}

impl Server {
    fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    fn url(&self, path: &str) -> Url {
        Url::parse_absolute(&format!("{}{}", self.origin(), path)).unwrap()
    }
    fn requests(&self) -> Vec<Req> {
        self.log.lock().unwrap().clone()
    }
}

fn read_h1_request(r: &mut BufReader<TcpStream>) -> Option<Req> {
    let mut line = String::new();
    if r.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = Vec::new();
    loop {
        let mut l = String::new();
        r.read_line(&mut l).ok()?;
        let l = l.trim_end();
        if l.is_empty() {
            break;
        }
        let (k, v) = l.split_once(':')?;
        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
    }
    let len = headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse::<usize>().ok()).unwrap_or(0);
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).ok()?;
    Some(Req { method, path, headers, body })
}

fn write_h1_response(s: &mut TcpStream, status: u16, headers: &[(String, String)], body: &[u8], head_only: bool) {
    let mut out = format!("HTTP/1.1 {status} X\r\n");
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-length") || k.eq_ignore_ascii_case("transfer-encoding")) {
        out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    if !head_only && status != 304 && status != 204 {
        bytes.extend_from_slice(body);
    }
    let _ = s.write_all(&bytes);
}

fn serve(handler: Handler) -> Server {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(Vec::new()));
    let conns = Arc::new(AtomicUsize::new(0));
    let (log2, conns2) = (log.clone(), conns.clone());
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(s) = s else { continue };
            // Keep repeated small fixture responses independent of the
            // platform's Nagle/delayed-ACK interaction, as the client does.
            s.set_nodelay(true).unwrap();
            conns2.fetch_add(1, Ordering::SeqCst);
            let (h, log) = (handler.clone(), log2.clone());
            std::thread::spawn(move || {
                let mut w = s.try_clone().unwrap();
                let mut r = BufReader::new(s);
                while let Some(req) = read_h1_request(&mut r) {
                    log.lock().unwrap().push(req.clone());
                    let (st, hs, body) = h(&req);
                    write_h1_response(&mut w, st, &hs, &body, req.method == "HEAD");
                }
            });
        }
    });
    Server { port, log, conns }
}

fn hv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

fn fetcher() -> Fetcher {
    let mut f = Fetcher::isolated();
    f.timeout = Duration::from_secs(5);
    f.cookies = Some(Arc::new(Mutex::new(CookieJar::new())));
    f
}

// ---------------------------------------------------------------- tests

#[test]
fn a_basic_challenge_is_answered_with_the_credentials_of_the_url() {
    let server = serve(Arc::new(|request| match request.header("authorization") {
        Some(value) => (200, hv(&[("cache-control", "no-store")]), value.as_bytes().to_vec()),
        None => (401, hv(&[("www-authenticate", "Basic realm=\"test\""), ("cache-control", "no-store")]), b"no".to_vec()),
    }));
    let fetcher = fetcher();
    let url = Url::parse_absolute(&format!("http://user:p%40ss@127.0.0.1:{}/x", server.port)).unwrap();
    let response = fetcher.fetch(&url).unwrap();
    assert_eq!(response.status, 200);
    // base64("user:p@ss")
    assert_eq!(String::from_utf8_lossy(&response.body), "Basic dXNlcjpwQHNz");
    assert_eq!(server.requests().len(), 2);
    // Remembered for what is beside it; to who was given none the 401 stays.
    assert_eq!(fetcher.fetch(&server.url("/y")).unwrap().status, 200);
    fetcher.auth.clear();
    let plain = fetcher.fetch(&server.url("/y")).unwrap();
    assert_eq!(plain.status, 401);
}

#[test]
fn small_unread_fetch_bodies_release_http1_slots() {
    let server = serve(Arc::new(|request| {
        (200, hv(&[("cache-control", "no-store")]), request.path.as_bytes().to_vec())
    }));
    let fetcher = fetcher();
    let mut bodies = Vec::new();
    // Eight unread bodies exceed the six HTTP/1 connections per origin.
    let deadline = Duration::from_secs(2);
    for index in 0..8 {
        let path = format!("/body/{index}");
        let request = Request::get(server.url(&path)).from_client(rabbithole_net::Initiator::Browser);
        let response = fetcher.fetch_api_stream_async(request).recv_timeout(deadline).unwrap().unwrap();
        assert_eq!(response.head.response.status, 200);
        bodies.push((path, response.body.unwrap()));
    }
    let (_, first) = bodies.remove(0);
    first.cancel();
    for (path, body) in bodies {
        let mut bytes = Vec::new();
        loop {
            let chunk = body.read().recv_timeout(deadline).unwrap().unwrap();
            if chunk.is_empty() { break; }
            bytes.extend_from_slice(&chunk);
        }
        assert_eq!(bytes, path.as_bytes());
    }
}

#[test]
fn small_unread_close_framed_fetch_bodies_release_http1_slots() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for socket in listener.incoming().take(8) {
            let mut socket = BufReader::new(socket.unwrap());
            let request = read_h1_request(&mut socket).unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{}",
                request.path,
            );
            socket.get_mut().write_all(response.as_bytes()).unwrap();
        }
    });
    let fetcher = fetcher();
    let deadline = Duration::from_secs(2);
    let mut bodies = Vec::new();
    for index in 0..8 {
        let path = format!("/body/{index}");
        let url = Url::parse_absolute(&format!("{origin}{path}")).unwrap();
        let response = fetcher.fetch_api_stream_async(Request::get(url).from_client(rabbithole_net::Initiator::Browser))
            .recv_timeout(deadline).unwrap().unwrap();
        assert_eq!(response.head.response.status, 200);
        bodies.push((path, response.body.unwrap()));
    }
    for (path, body) in bodies {
        let mut bytes = Vec::new();
        loop {
            let chunk = body.read().recv_timeout(deadline).unwrap().unwrap();
            if chunk.is_empty() {
                break;
            }
            bytes.extend_from_slice(&chunk);
        }
        assert_eq!(bytes, path.as_bytes());
    }
    server.join().unwrap();
}

#[test]
fn close_framed_fetch_reads_partial_data_and_cancels_the_transport() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = Url::parse_absolute(&format!("http://{}/body", listener.local_addr().unwrap())).unwrap();
    let deadline = Duration::from_secs(2);
    let (release_tail, wait_for_reader) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket.set_nodelay(true).unwrap();
        socket.set_read_timeout(Some(deadline)).unwrap();
        let mut socket = BufReader::new(socket);
        read_h1_request(&mut socket).unwrap();
        let socket = socket.get_mut();
        socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nfirst").unwrap();
        wait_for_reader.recv_timeout(deadline).unwrap();
        socket.write_all(b"tail").unwrap();
        match socket.read(&mut [0u8; 1]) {
            Ok(0) => {}
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
            other => panic!("expected client to close the connection, got {other:?}"),
        }
    });
    let response = fetcher().fetch_api_stream_async(Request::get(url).from_client(rabbithole_net::Initiator::Browser))
        .recv_timeout(deadline).unwrap().unwrap();
    let body = response.body.unwrap();
    let mut prefix = Vec::new();
    while prefix.len() < b"first".len() {
        let chunk = body.read().recv_timeout(deadline).unwrap().unwrap();
        assert!(!chunk.is_empty());
        prefix.extend_from_slice(&chunk);
    }
    assert_eq!(prefix.as_slice(), b"first");
    release_tail.send(()).unwrap();
    let mut tail = Vec::new();
    while tail.len() < b"tail".len() {
        let chunk = body.read().recv_timeout(deadline).unwrap().unwrap();
        assert!(!chunk.is_empty());
        tail.extend_from_slice(&chunk);
    }
    assert_eq!(tail.as_slice(), b"tail");
    let pending = body.read();
    body.cancel();
    let outcome = pending.recv_timeout(deadline).unwrap();
    assert!(outcome.is_err() || outcome.unwrap().is_empty());
    server.join().unwrap();
}

#[test]
fn http1_keepalive_codings_and_headers() {
    let srv = serve(Arc::new(|req: &Req| {
        let text = format!("hello from {}", req.path).repeat(50);
        match req.path.as_str() {
            "/gzip" => {
                let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(text.as_bytes()).unwrap();
                (200, hv(&[("content-encoding", "gzip"), ("content-type", "text/plain")]), e.finish().unwrap())
            }
            "/deflate-raw" => {
                let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(text.as_bytes()).unwrap();
                (200, hv(&[("content-encoding", "deflate")]), e.finish().unwrap())
            }
            "/zlib" => {
                let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(text.as_bytes()).unwrap();
                (200, hv(&[("content-encoding", "deflate")]), e.finish().unwrap())
            }
            "/zstd" => (200, hv(&[("content-encoding", "zstd")]), ruzstd::encoding::compress_to_vec(text.as_bytes(), ruzstd::encoding::CompressionLevel::Fastest)),
            "/chunked" => (200, hv(&[("transfer-encoding", "chunked")]), b"5\r\nhello\r\n0\r\n\r\n".to_vec()),
            "/empty-gzip" => (204, hv(&[("content-encoding", "gzip")]), vec![]),
            "/cookie" => (200, hv(&[("set-cookie", "sid=42; Path=/")]), b"ok".to_vec()),
            _ => (200, hv(&[("content-type", "text/plain; charset=utf-8")]), text.into_bytes()),
        }
    }));
    let f = fetcher();
    for p in ["/gzip", "/deflate-raw", "/zlib", "/zstd", "/plain"] {
        let r = f.request(&Request::get(srv.url(p)).with_cache_mode(CacheMode::NoStore)).unwrap();
        assert_eq!(String::from_utf8(r.body).unwrap(), format!("hello from {p}").repeat(50), "{p}");
    }
    let r = f.request(&Request::get(srv.url("/chunked"))).unwrap();
    assert_eq!(r.body, b"hello");
    let r = f.request(&Request::get(srv.url("/empty-gzip"))).unwrap_or_else(|e| panic!("{e}"));
    assert!(r.body.is_empty());
    // Sequential requests reuse one keep-alive connection.
    assert_eq!(srv.conns.load(Ordering::SeqCst), 1, "{}", f.stats());
    // Cookies round-trip; Chrome-like headers.
    f.request(&Request::get(srv.url("/cookie"))).unwrap();
    f.request(&Request::get(srv.url("/after")).with_dest(Destination::Image).with_referer(srv.url("/page?x=1"))).unwrap();
    let last = srv.requests().pop().unwrap();
    assert_eq!(last.header("cookie"), Some("sid=42"));
    assert_eq!(last.header("sec-fetch-dest"), Some("image"));
    assert_eq!(last.header("sec-fetch-site"), Some("same-origin"));
    assert_eq!(last.header("referer"), Some(format!("{}/page?x=1", srv.origin()).as_str()));
    assert_eq!(last.header("accept-encoding"), Some("gzip, deflate, br, zstd"));
    assert!(last.header("user-agent").unwrap().contains("Chrome/"));
}

/// Codings as browsers decode them over the wire: a second
/// `Content-Encoding` field line stacks its coding (CDNs append one), a
/// gzip body followed by padding, chunked transfer of a coded body, and an
/// empty coded body on a POST answer.
#[test]
fn stacked_and_sloppy_content_codings() {
    let text = "coded response body ".repeat(80);
    let gz = |data: &[u8]| {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    };
    let zl = |data: &[u8]| {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    };
    let stacked = gz(&zl(text.as_bytes()));
    let mut padded = gz(text.as_bytes());
    padded.extend_from_slice(&[0, 0, 0, 0]);
    let chunked = {
        let body = gz(text.as_bytes());
        let mut c = Vec::new();
        for part in body.chunks(7) {
            c.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
            c.extend_from_slice(part);
            c.extend_from_slice(b"\r\n");
        }
        c.extend_from_slice(b"0\r\n\r\n");
        c
    };
    let srv = serve(Arc::new(move |req: &Req| match req.path.as_str() {
        "/stacked" => (200, hv(&[("content-encoding", "deflate"), ("Content-Encoding", "gzip")]), stacked.clone()),
        "/padded" => (200, hv(&[("content-encoding", "gzip")]), padded.clone()),
        "/chunked" => (200, hv(&[("content-encoding", "gzip"), ("transfer-encoding", "chunked")]), chunked.clone()),
        _ => (400, hv(&[("content-encoding", "br")]), vec![0x3b]),
    }));
    let f = fetcher();
    for p in ["/stacked", "/padded", "/chunked"] {
        let r = f.request(&Request::get(srv.url(p)).from_client(rabbithole_net::Initiator::Browser).with_cache_mode(CacheMode::NoStore)).unwrap_or_else(|e| panic!("{p}: {e}"));
        assert_eq!(String::from_utf8(r.body).unwrap(), text, "{p}");
    }
    let mut post = Request::post(srv.url("/report"), Body { content_type: "text/plain".into(), data: b"x".to_vec() }).from_client(rabbithole_net::Initiator::Browser);
    post.mode = Some(RequestMode::Cors);
    let r = f.fetch_api(&post).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!((r.response.status, r.response.body.len()), (400, 0));
}

#[test]
fn duplicate_urls_in_a_batch_are_fetched_once() {
    let srv = serve(Arc::new(|req: &Req| (200, hv(&[("cache-control", "no-store")]), req.path.clone().into_bytes())));
    let f = fetcher();
    let font = srv.url("/icons.woff");
    let other = srv.url("/other.woff");
    let urls = vec![font.clone(), font.clone(), other.clone(), font.clone(), other];
    let res = f.fetch_many_for(&urls, 6, Destination::Font, None);
    assert_eq!(res.len(), 5);
    let bodies: Vec<String> = res.iter().map(|r| String::from_utf8_lossy(&r.as_ref().unwrap().body).into_owned()).collect();
    assert_eq!(bodies, ["/icons.woff", "/icons.woff", "/other.woff", "/icons.woff", "/other.woff"]);
    let hits = srv.requests().iter().filter(|r| r.path == "/icons.woff").count();
    assert_eq!(hits, 1, "one request per distinct URL");
    assert_eq!(srv.requests().len(), 2);
}

#[test]
fn parallel_requests_respect_per_host_limit() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (a, p) = (active.clone(), peak.clone());
    let srv = serve(Arc::new(move |_req: &Req| {
        let n = a.fetch_add(1, Ordering::SeqCst) + 1;
        p.fetch_max(n, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(30));
        a.fetch_sub(1, Ordering::SeqCst);
        (200, hv(&[("cache-control", "no-store")]), b"x".to_vec())
    }));
    let f = fetcher();
    let urls: Vec<Url> = (0..30).map(|i| srv.url(&format!("/r{i}"))).collect();
    let res = f.fetch_many_for(&urls, 8, Destination::Image, None);
    assert_eq!(res.len(), urls.len());
    for response in &res {
        assert_eq!(response.as_ref().unwrap().body, b"x");
    }
    assert_eq!(srv.requests().len(), urls.len());
    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert!(peak.load(Ordering::SeqCst) <= 6, "peak {}", peak.load(Ordering::SeqCst));
    assert!(peak.load(Ordering::SeqCst) >= 4, "peak {}", peak.load(Ordering::SeqCst));
    // Peak concurrency and complete responses verify parallel progress without
    // imposing a wall-clock throughput threshold on shared CI runners.
    // Priority: when queued behind the limit, CSS goes before images.
    let order = Arc::new(Mutex::new(Vec::new()));
    let o2 = order.clone();
    let srv = serve(Arc::new(move |req: &Req| {
        o2.lock().unwrap().push(req.path.clone());
        std::thread::sleep(Duration::from_millis(20));
        (200, hv(&[("cache-control", "no-store")]), b"x".to_vec())
    }));
    let mut reqs: Vec<Request> = (0..12).map(|i| Request::get(srv.url(&format!("/img{i}"))).with_dest(Destination::Image)).collect();
    reqs.push(Request::get(srv.url("/style")).with_dest(Destination::Style));
    let _ = f.request_many(&reqs, 1);
    let pos = order.lock().unwrap().iter().position(|p| p == "/style").unwrap();
    // Up to 6 images may already be in flight (the per-host limit) before
    // the CSS request is queued; it must be the next one to start.
    assert!(pos <= 6, "CSS started at position {pos}");
}

#[test]
fn http_cache_revalidation() {
    let srv = serve(Arc::new(|req: &Req| match req.path.as_str() {
        "/etag" => {
            if req.header("if-none-match") == Some("\"v1\"") {
                (304, hv(&[("etag", "\"v1\""), ("cache-control", "max-age=0")]), vec![])
            } else {
                (200, hv(&[("etag", "\"v1\""), ("cache-control", "max-age=0"), ("content-type", "text/css")]), b"body{}".to_vec())
            }
        }
        "/fresh" => (200, hv(&[("cache-control", "public, max-age=600")]), b"fresh".to_vec()),
        "/lm" => {
            if req.header("if-modified-since").is_some() {
                (304, vec![], vec![])
            } else {
                (200, hv(&[("last-modified", "Mon, 01 Jan 2001 00:00:00 GMT"), ("cache-control", "no-cache")]), b"lm".to_vec())
            }
        }
        "/nostore" => (200, hv(&[("cache-control", "no-store")]), b"n".to_vec()),
        "/vary" => {
            let lang = req.header("accept-language").unwrap_or("").to_string();
            (200, hv(&[("cache-control", "max-age=600"), ("vary", "Accept-Language")]), lang.into_bytes())
        }
        "/post" => (303, hv(&[("location", "/fresh")]), vec![]),
        _ => (404, vec![], vec![]),
    }));
    let f = fetcher();
    let count = |p: &str| srv.requests().iter().filter(|r| r.path == p).count();
    // ETag revalidation: second fetch sends If-None-Match, gets 304, body from cache.
    assert_eq!(f.fetch(&srv.url("/etag")).unwrap().body, b"body{}");
    let r = f.fetch(&srv.url("/etag")).unwrap();
    assert_eq!(r.body, b"body{}");
    assert_eq!(r.status, 200);
    assert_eq!(r.content_type, "text/css");
    let reqs: Vec<Req> = srv.requests().into_iter().filter(|r| r.path == "/etag").collect();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[1].header("if-none-match"), Some("\"v1\""));
    // Fresh: served from cache without a request.
    f.fetch(&srv.url("/fresh")).unwrap();
    assert_eq!(f.fetch(&srv.url("/fresh")).unwrap().body, b"fresh");
    assert_eq!(count("/fresh"), 1);
    // Reload mode bypasses; no-store mode does not store.
    f.request(&Request::get(srv.url("/fresh")).with_cache_mode(CacheMode::Reload)).unwrap();
    assert_eq!(count("/fresh"), 2);
    // Last-Modified + no-cache: always revalidated.
    f.fetch(&srv.url("/lm")).unwrap();
    assert_eq!(f.fetch(&srv.url("/lm")).unwrap().body, b"lm");
    assert!(srv.requests().iter().filter(|r| r.path == "/lm").nth(1).unwrap().header("if-modified-since").is_some());
    // no-store never cached.
    f.fetch(&srv.url("/nostore")).unwrap();
    f.fetch(&srv.url("/nostore")).unwrap();
    assert_eq!(count("/nostore"), 2);
    // Vary: distinct entries per Accept-Language.
    let mut es = f.clone();
    es.accept_language = "es".into();
    let mut en = f.clone();
    en.accept_language = "en".into();
    assert_eq!(es.fetch(&srv.url("/vary")).unwrap().body, b"es");
    assert_eq!(en.fetch(&srv.url("/vary")).unwrap().body, b"en");
    assert_eq!(es.fetch(&srv.url("/vary")).unwrap().body, b"es");
    assert_eq!(count("/vary"), 2);
    // A POST invalidates; its 303 is followed with GET.
    let r = f.request(&Request::post(srv.url("/post"), Body::text("text/plain", "x"))).unwrap();
    assert_eq!(r.body, b"fresh");
    // Disk cache in a temporary directory survives a new context.
    let dir = std::env::temp_dir().join(format!("rh-net-disk-{}", std::process::id()));
    let mk = || {
        let mut c = HttpCache::with_disk(1 << 20, &dir, 1 << 24);
        c.persist_loopback = true;
        Arc::new(NetContext::new(Some(Arc::new(c))))
    };
    let f1 = fetcher().with_context(mk());
    f1.fetch(&srv.url("/fresh")).unwrap();
    let before = count("/fresh");
    let f2 = fetcher().with_context(mk());
    assert_eq!(f2.fetch(&srv.url("/fresh")).unwrap().body, b"fresh");
    assert_eq!(count("/fresh"), before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn orb_inspects_the_original_body_before_filtering_sync_fetch_and_cached_responses() {
    let page = serve(Arc::new(|_| (200, vec![], vec![])));
    let api = serve(Arc::new(|req| {
        let body = if req.path == "/data" { &br#"{"value":1}"#[..] } else { b"window.value = 1;" };
        (200, hv(&[("Content-Type", "text/plain"), ("Cache-Control", "max-age=600")]), body.to_vec())
    }));
    let mut f = fetcher();
    f.orb = true;
    let get = |path| Request::get(api.url(path)).with_referer(page.url("/")).with_dest(Destination::Empty).with_mode(RequestMode::NoCors, CredentialsMode::Omit);
    for _ in 0..2 {
        assert!(matches!(f.fetch_api(&get("/data")), Err(FetchError::Other(why)) if why.contains("ORB")));
        let mut allowed = f.request_stream(&get("/script")).unwrap();
        assert_eq!(allowed.status, 0);
        assert!(allowed.headers.is_empty());
        assert_eq!(allowed.content_length, None);
        assert_eq!(allowed.reader.read(&mut [0; 1]).unwrap(), 0);
    }
    assert_eq!(api.requests().len(), 2, "the second pair came from the HTTP cache");
}

#[test]
fn orb_media_ranges_are_scoped_to_the_brokers_network_context() {
    let page = serve(Arc::new(|_| (200, vec![], vec![])));
    let api = serve(Arc::new(|req| {
        let (range, bytes): (&str, &[u8]) = match req.header("range") {
            Some("bytes=0-") => ("bytes 0-15/20", b"\0\0\0\x10ftypisom\0\0\0\0"),
            _ => ("bytes 16-19/20", b"tail"),
        };
        (206, hv(&[("Content-Type", "video/mp4"), ("Content-Range", range)]), bytes.to_vec())
    }));
    let brokered = || {
        let mut browser = fetcher();
        browser.orb = true;
        let mut client = fetcher();
        client.network_broker = Some(Arc::new(LocalNetworkBroker { fetcher: browser }));
        client
    };
    let get = |start| Request::get(api.url("/movie")).with_dest(Destination::Video).with_referer(page.url("/")).with_header("Range", &format!("bytes={start}-"));
    let f = brokered();
    assert!(matches!(f.request(&get(16)), Err(FetchError::Other(why)) if why.contains("ORB")));
    assert_eq!(f.request(&get(0)).unwrap().body, b"\0\0\0\x10ftypisom\0\0\0\0");
    assert!(matches!(brokered().request(&get(16)), Err(FetchError::Other(why)) if why.contains("ORB")));
    assert_eq!(f.clone().request(&get(16)).unwrap().body, b"tail");
}

#[test]
fn cors_semantics() {
    let page = serve(Arc::new(|_req: &Req| (200, vec![], b"page".to_vec())));
    let api = serve(Arc::new(|req: &Req| {
        let origin = req.header("origin").unwrap_or("").to_string();
        match req.path.as_str() {
            "/open" => (200, hv(&[("access-control-allow-origin", "*"), ("x-hidden", "1"), ("x-shown", "2"), ("access-control-expose-headers", "X-Shown")]), b"open".to_vec()),
            "/closed" => (200, vec![], b"secret".to_vec()),
            "/creds" => (200, hv(&[("access-control-allow-origin", &origin), ("access-control-allow-credentials", "true"), ("set-cookie", "c=1; SameSite=None; Secure")]), b"creds".to_vec()),
            "/put" if req.method == "OPTIONS" => (
                204,
                hv(&[("access-control-allow-origin", &origin), ("access-control-allow-methods", "PUT"), ("access-control-allow-headers", "x-token, content-type"), ("access-control-max-age", "60")]),
                vec![],
            ),
            "/put" => (200, hv(&[("access-control-allow-origin", &origin)]), req.body.clone()),
            "/redir" => (302, hv(&[("location", "/open"), ("access-control-allow-origin", "*")]), vec![]),
            _ => (404, vec![], vec![]),
        }
    }));
    let f = fetcher();
    let doc = page.url("/index.html");
    let api_req = |p: &str| Request::get(api.url(p)).with_dest(Destination::Empty).with_referer(doc.clone()).with_mode(RequestMode::Cors, CredentialsMode::SameOrigin);
    // Simple cross-origin GET with ACAO *.
    let r = f.fetch_api(&api_req("/open")).unwrap();
    assert_eq!(r.kind, ResponseType::Cors);
    assert_eq!(r.response.body, b"open");
    assert!(r.response.header("x-shown").is_some() && r.response.header("x-hidden").is_none());
    let sent = api.requests().pop().unwrap();
    assert_eq!(sent.header("origin"), Some(page.origin().as_str()));
    assert_eq!(sent.header("sec-fetch-mode"), Some("cors"));
    // Missing ACAO: network error.
    assert!(matches!(f.fetch_api(&api_req("/closed")), Err(FetchError::Cors(_))));
    // no-cors: opaque.
    let r = f.fetch_api(&api_req("/closed").with_mode(RequestMode::NoCors, CredentialsMode::Include)).unwrap();
    assert_eq!(r.kind, ResponseType::Opaque);
    assert_eq!(r.response.status, 0);
    assert!(r.response.body.is_empty() && r.response.headers.is_empty());
    // same-origin mode to a cross-origin URL fails; same-origin is basic.
    assert!(f.fetch_api(&api_req("/open").with_mode(RequestMode::SameOrigin, CredentialsMode::SameOrigin)).is_err());
    let r = f.fetch_api(&Request::get(page.url("/x")).with_referer(doc.clone()).with_mode(RequestMode::Cors, CredentialsMode::SameOrigin)).unwrap();
    assert_eq!(r.kind, ResponseType::Basic);
    // Credentials: include needs ACAC + exact origin; * is rejected.
    let r = f.fetch_api(&api_req("/creds").with_mode(RequestMode::Cors, CredentialsMode::Include)).unwrap();
    assert_eq!(r.response.body, b"creds");
    assert!(f.fetch_api(&api_req("/open").with_mode(RequestMode::Cors, CredentialsMode::Include)).is_err());
    // Non-simple request: preflight, then the actual PUT; cached after.
    let mut put = api_req("/put").with_header("X-Token", "abc");
    put.method = "PUT".into();
    put.body = Some(Body::text("application/json", "{\"a\":1}"));
    let r = f.fetch_api(&put).unwrap();
    assert_eq!(r.response.body, b"{\"a\":1}");
    let log = api.requests();
    let n = log.len();
    assert_eq!(log[n - 2].method, "OPTIONS");
    assert_eq!(log[n - 2].header("access-control-request-method"), Some("PUT"));
    assert_eq!(log[n - 2].header("access-control-request-headers"), Some("content-type,x-token"));
    assert_eq!(log[n - 1].method, "PUT");
    f.fetch_api(&put).unwrap();
    assert_eq!(api.requests().iter().filter(|r| r.method == "OPTIONS").count(), 1, "preflight cached");
    // Disallowed header: preflight rejects.
    let mut bad = put.clone();
    bad.url = api.url("/put");
    bad.headers.push(("X-Other".into(), "1".into()));
    assert!(matches!(f.fetch_api(&bad), Err(FetchError::Cors(_))));
    // Redirect modes.
    let r = f.fetch_api(&api_req("/redir").with_redirect(RedirectMode::Manual)).unwrap();
    assert_eq!(r.kind, ResponseType::OpaqueRedirect);
    assert_eq!(r.response.status, 0);
    assert!(f.fetch_api(&api_req("/redir").with_redirect(RedirectMode::Error)).is_err());
    let r = f.fetch_api(&api_req("/redir")).unwrap();
    assert!(r.redirected);
    assert_eq!(r.response.body, b"open");
    // Forbidden headers set by script are dropped.
    f.fetch_api(&api_req("/open").with_header("Cookie", "evil=1").with_header("Sec-Fetch-Site", "none")).unwrap();
    let sent = api.requests().pop().unwrap();
    assert_ne!(sent.header("cookie"), Some("evil=1"));
    assert_eq!(sent.header("sec-fetch-site"), Some("same-site"));
}

#[test]
fn referrer_policy_and_origin_on_navigation_post() {
    let srv = serve(Arc::new(|_req: &Req| (200, vec![], b"ok".to_vec())));
    let other = serve(Arc::new(|_req: &Req| (200, vec![], b"ok".to_vec())));
    let f = fetcher();
    let doc = srv.url("/a/page?secret=1");
    // Cross-origin: only the origin (strict-origin-when-cross-origin).
    f.request(&Request::get(other.url("/x")).with_dest(Destination::Image).with_referer(doc.clone())).unwrap();
    assert_eq!(other.requests().pop().unwrap().header("referer"), Some(format!("{}/", srv.origin()).as_str()));
    // no-referrer.
    f.request(&Request::get(other.url("/y")).with_dest(Destination::Image).with_referer(doc.clone()).with_referrer_policy(ReferrerPolicy::NoReferrer)).unwrap();
    assert!(other.requests().pop().unwrap().header("referer").is_none());
    // Form POST navigation sends Origin.
    f.request(&Request::post(other.url("/form"), Body::form(&[("a".into(), "b".into())])).with_referer(doc)).unwrap();
    let r = other.requests().pop().unwrap();
    assert_eq!(r.header("origin"), Some(srv.origin().as_str()));
    assert_eq!(r.body, b"a=b");
    assert_eq!(r.header("sec-fetch-mode"), Some("navigate"));
}

#[test]
fn bot_profile_robots_and_request_log() {
    let srv = serve(Arc::new(|req: &Req| match req.path.as_str() {
        "/robots.txt" => (200, hv(&[("content-type", "text/plain")]), b"User-agent: *\nDisallow: /\n\nUser-agent: RabbitHoleBot\nDisallow: /private\n".to_vec()),
        "/api" => (200, hv(&[("content-type", "application/json")]), b"{\"a\":1}".to_vec()),
        _ => (200, hv(&[("content-type", "text/html")]), b"<p>hi".to_vec()),
    }));
    // Browser profile (default): Chrome UA + client hints, robots ignored.
    let f = fetcher();
    f.request(&Request::get(srv.url("/private/x"))).unwrap();
    let r = srv.requests().pop().unwrap();
    assert!(r.header("user-agent").unwrap().contains("Chrome/"));
    assert!(r.header("sec-ch-ua").is_some());
    // Bot profile: honest UA, no client hints, robots.txt respected.
    let mut f = fetcher();
    f.set_header_profile(HeaderProfile::Bot);
    let log = NetLog::new();
    f.log = Some(log.clone());
    f.request(&Request::get(srv.url("/public"))).unwrap();
    let r = srv.requests().pop().unwrap();
    let ua = r.header("user-agent").unwrap();
    assert!(ua.starts_with("Mozilla/5.0 (compatible; RabbitHoleBot/") && ua.contains("RabbitHole/"), "{ua}");
    assert!(r.headers.iter().all(|(k, _)| !k.starts_with("sec-ch-ua")));
    let err = f.request(&Request::get(srv.url("/private/page"))).unwrap_err();
    assert!(matches!(err, FetchError::Robots(_)), "{err}");
    assert!(err.to_string().contains("robots.txt"));
    // Subresources and API calls are not subject to robots.txt.
    f.request(&Request::get(srv.url("/private/img")).with_dest(Destination::Image)).unwrap();
    let robots_fetches = srv.requests().iter().filter(|r| r.path == "/robots.txt").count();
    assert_eq!(robots_fetches, 1, "robots.txt is cached per origin");
    // The log has method/url/status/type/size and keeps API bodies.
    f.fetch_api(&Request::get(srv.url("/api")).with_referer(srv.url("/public"))).unwrap();
    let entries = log.entries();
    let api = entries.iter().find(|e| e.url.ends_with("/api")).unwrap();
    assert_eq!(api.kind(), "fetch");
    assert_eq!(api.status, Some(200));
    assert_eq!(api.size, Some(7));
    assert_eq!(api.body.as_deref().map(|b| b.as_slice()), Some(&b"{\"a\":1}"[..]));
    assert!(entries.iter().any(|e| e.url.ends_with("/public") && e.kind() == "document"));
    assert!(log.in_flight().is_empty());
    // Switching back restores the browser identity.
    f.set_header_profile(HeaderProfile::Browser);
    f.request(&Request::get(srv.url("/private/page"))).unwrap();
}

// ------------------------------------------------------------ websocket

fn ws_server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(s) = s else { continue };
            std::thread::spawn(move || {
                let mut w = s.try_clone().unwrap();
                let mut r = BufReader::new(s);
                let req = read_h1_request(&mut r).unwrap();
                let key = req.header("sec-websocket-key").unwrap().to_string();
                let proto = req.header("sec-websocket-protocol").map(|p| p.split(',').next().unwrap().trim().to_string());
                let mut resp = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n", accept_key(&key));
                if let Some(p) = &proto {
                    resp.push_str(&format!("Sec-WebSocket-Protocol: {p}\r\n"));
                }
                resp.push_str("\r\n");
                w.write_all(resp.as_bytes()).unwrap();
                // Server frames are unmasked: build them by hand.
                let send = |w: &mut TcpStream, op: u8, data: &[u8]| {
                    let mut f = vec![0x80 | op];
                    if data.len() < 126 {
                        f.push(data.len() as u8);
                    } else if data.len() <= 0xffff {
                        f.push(126);
                        f.extend_from_slice(&(data.len() as u16).to_be_bytes());
                    } else {
                        f.push(127);
                        f.extend_from_slice(&(data.len() as u64).to_be_bytes());
                    }
                    f.extend_from_slice(data);
                    w.write_all(&f).unwrap();
                };
                send(&mut w, 0x9, b"ping!");
                loop {
                    let Ok(fr) = read_frame(&mut r, 1 << 20) else { break };
                    match fr.opcode {
                        0x1 | 0x2 => send(&mut w, fr.opcode, &fr.payload),
                        0xA => send(&mut w, 0x1, b"got pong"),
                        0x8 => {
                            send(&mut w, 0x8, &fr.payload);
                            break;
                        }
                        _ => {}
                    }
                }
            });
        }
    });
    port
}

#[test]
fn websocket_echo() {
    let port = ws_server();
    let f = fetcher();
    let url = Url::parse_absolute(&format!("ws://127.0.0.1:{port}/chat")).unwrap();
    let page = Url::parse_absolute(&format!("http://127.0.0.1:{port}/")).unwrap();
    let ws = WebSocket::connect(&f, &url, &["chat".to_string(), "superchat".to_string()], &rabbithole_net::Initiator::of(&page), None).unwrap();
    assert_eq!(ws.ready_state(), rabbithole_net::websocket::CONNECTING);
    assert!(ws.send_text("too early").is_err());
    let t = Duration::from_secs(5);
    assert_eq!(ws.next_event(t), Some(WsEvent::Open { protocol: "chat".into(), extensions: String::new() }));
    assert_eq!(ws.protocol(), "chat");
    // The server pinged us; our pong triggers a text reply.
    assert_eq!(ws.next_event(t), Some(WsEvent::Message(WsMessage::Text("got pong".into()))));
    ws.send_text("héllo").unwrap();
    assert_eq!(ws.next_event(t), Some(WsEvent::Message(WsMessage::Text("héllo".into()))));
    let big: Vec<u8> = (0..70000u32).map(|i| i as u8).collect();
    ws.send_binary(&big).unwrap();
    assert_eq!(ws.next_event(t), Some(WsEvent::Message(WsMessage::Binary(big))));
    assert!(ws.close(Some(1001), "").is_err(), "1001 is reserved for user agents");
    ws.close(Some(1000), "bye").unwrap();
    assert_eq!(ws.next_event(t), Some(WsEvent::Close { code: 1000, reason: "bye".into(), was_clean: true }));
    assert_eq!(ws.ready_state(), rabbithole_net::websocket::CLOSED);
    assert_eq!(ws.buffered_amount(), 0);
    // A failed handshake: Error then Close 1006.
    let srv = serve(Arc::new(|_r: &Req| (404, vec![], vec![])));
    let bad = Url::parse_absolute(&format!("ws://127.0.0.1:{}/", srv.port)).unwrap();
    let ws = WebSocket::connect(&f, &bad, &[], &rabbithole_net::Initiator::Browser, None).unwrap();
    assert!(matches!(ws.next_event(t), Some(WsEvent::Error(_))));
    assert!(matches!(ws.next_event(t), Some(WsEvent::Close { code: 1006, was_clean: false, .. })));
    assert!(WebSocket::connect(&f, &Url::parse_absolute("ftp://x/").unwrap(), &[], &rabbithole_net::Initiator::Browser, None).is_err());
}

// ---------------------------------------------------------- eventsource

#[test]
fn event_source_stream_and_reconnect() {
    let srv = serve(Arc::new(|req: &Req| {
        if req.path == "/bad" {
            return (200, hv(&[("content-type", "text/plain")]), b"no".to_vec());
        }
        let body = if req.header("last-event-id") == Some("2") { "data: resumed\n\n".to_string() } else { "retry: 100\n: hi\nid: 1\ndata: one\n\nevent: custom\nid: 2\ndata: two\ndata: lines\n\n".to_string() };
        (200, hv(&[("content-type", "text/event-stream"), ("connection", "close"), ("cache-control", "no-cache")]), body.into_bytes())
    }));
    let f = fetcher();
    let page = srv.url("/page");
    let es = EventSource::connect(&f, &srv.url("/events"), false, Some(&page), &rabbithole_net::Initiator::of(&page), None).unwrap();
    let t = Duration::from_secs(5);
    assert_eq!(es.next_event(t), Some(SseEvent::Open));
    let origin = srv.origin();
    assert_eq!(es.next_event(t), Some(SseEvent::Message { event: "message".into(), data: "one".into(), last_event_id: "1".into(), origin: origin.clone() }));
    assert_eq!(es.next_event(t), Some(SseEvent::Message { event: "custom".into(), data: "two\nlines".into(), last_event_id: "2".into(), origin: origin.clone() }));
    assert!(matches!(es.next_event(t), Some(SseEvent::Error { reconnecting: true, .. })));
    assert_eq!(es.next_event(t), Some(SseEvent::Open));
    assert!(matches!(es.next_event(t), Some(SseEvent::Message { ref data, .. }) if data == "resumed"));
    es.close();
    assert_eq!(es.ready_state(), rabbithole_net::eventsource::CLOSED);
    let reqs = srv.requests();
    assert_eq!(reqs[0].header("accept"), Some("text/event-stream"));
    // Wrong MIME type: error without reconnection.
    let es = EventSource::connect(&f, &srv.url("/bad"), false, Some(&page), &rabbithole_net::Initiator::of(&page), None).unwrap();
    assert!(matches!(es.next_event(t), Some(SseEvent::Error { reconnecting: false, .. })));
}

#[test]
fn cross_origin_event_source_needs_no_preflight() {
    let page_server = serve(Arc::new(|_r: &Req| (200, vec![], vec![])));
    let page = page_server.url("/page");
    let allow = page_server.origin();
    let srv = serve(Arc::new(move |req: &Req| {
        if req.method == "OPTIONS" {
            return (204, hv(&[("access-control-allow-origin", &allow), ("access-control-allow-credentials", "true")]), vec![]);
        }
        (200, hv(&[("content-type", "text/event-stream"), ("access-control-allow-origin", &allow), ("access-control-allow-credentials", "true")]), b"data: x\n\n".to_vec())
    }));
    let f = fetcher();
    let es = EventSource::connect(&f, &srv.url("/events"), true, Some(&page), &rabbithole_net::Initiator::of(&page), None).unwrap();
    let t = Duration::from_secs(5);
    assert_eq!(es.next_event(t), Some(SseEvent::Open));
    assert!(matches!(es.next_event(t), Some(SseEvent::Message { ref data, .. }) if data == "x"));
    es.close();
    let reqs = srv.requests();
    assert!(reqs.iter().all(|r| r.method == "GET"), "no preflight expected: {reqs:?}");
    assert_eq!(reqs[0].header("cache-control"), Some("no-cache"));
}

// ------------------------------------------------------------ h2 server

#[derive(Clone, Copy, PartialEq)]
enum H2Mode {
    Normal,
    /// GOAWAY after the first response.
    GoAway,
    /// Send a protocol violation right away.
    Broken,
}

struct H2Server {
    port: u16,
    conns: Arc<AtomicUsize>,
    h1_requests: Arc<AtomicUsize>,
}

fn h2_server(mode: H2Mode) -> H2Server {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let conns = Arc::new(AtomicUsize::new(0));
    let h1 = Arc::new(AtomicUsize::new(0));
    let (c2, h1b) = (conns.clone(), h1.clone());
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(s) = s else { continue };
            let n = c2.fetch_add(1, Ordering::SeqCst);
            let h1c = h1b.clone();
            std::thread::spawn(move || h2_conn(s, mode, n, h1c));
        }
    });
    H2Server { port, conns, h1_requests: h1 }
}

fn h2_conn(s: TcpStream, mode: H2Mode, conn_no: usize, h1: Arc<AtomicUsize>) {
    let mut w = s.try_clone().unwrap();
    let mut r = BufReader::new(s);
    let mut pre = [0u8; 24];
    {
        let buf = r.fill_buf().unwrap();
        if !buf.starts_with(b"PRI") {
            // HTTP/1.1 fallback connection.
            while let Some(req) = read_h1_request(&mut r) {
                h1.fetch_add(1, Ordering::SeqCst);
                write_h1_response(&mut w, 200, &hv(&[("x-proto", "h1")]), format!("h1 {}", req.path).as_bytes(), false);
            }
            return;
        }
    }
    r.read_exact(&mut pre).unwrap();
    assert_eq!(&pre, frame::PREFACE);
    let send = |w: &mut TcpStream, f: frame::Frame| {
        let _ = w.write_all(&f.to_bytes());
    };
    if mode == H2Mode::Broken {
        send(&mut w, frame::Frame::new(frame::DATA, 0, 0, b"bad".to_vec()));
        std::thread::sleep(Duration::from_millis(200));
        return;
    }
    send(&mut w, frame::settings_frame(&[(frame::SETTINGS_MAX_CONCURRENT_STREAMS, 50), (frame::SETTINGS_HEADER_TABLE_SIZE, 1024)]));
    let mut dec = hpack::Decoder::new(65536);
    let mut enc = hpack::Encoder::new(4096);
    let mut pending: std::collections::HashMap<u32, (Vec<(String, String)>, Vec<u8>)> = Default::default();
    let mut block: Option<(u32, bool, Vec<u8>)> = None;
    let mut served = 0;
    loop {
        let Ok(f) = frame::Frame::read(&mut r, 1 << 20) else { return };
        let mut complete: Option<u32> = None;
        match f.kind {
            frame::SETTINGS if !f.has(frame::FLAG_ACK) => send(&mut w, frame::Frame::new(frame::SETTINGS, frame::FLAG_ACK, 0, vec![])),
            frame::HEADERS | frame::CONTINUATION => {
                let (id, end, mut b) = match block.take() {
                    Some(x) => x,
                    None => (f.stream, f.has(frame::FLAG_END_STREAM), Vec::new()),
                };
                b.extend_from_slice(if f.kind == frame::HEADERS { f.header_block_fragment().unwrap() } else { &f.payload });
                if f.has(frame::FLAG_END_HEADERS) {
                    let hs = dec.decode(&b).expect("hpack");
                    pending.insert(id, (hs, Vec::new()));
                    if end {
                        complete = Some(id);
                    }
                } else {
                    block = Some((id, end, b));
                }
            }
            frame::DATA => {
                let len = f.payload.len() as u32;
                if let Some(p) = pending.get_mut(&f.stream) {
                    p.1.extend_from_slice(&f.payload);
                }
                if len > 0 {
                    send(&mut w, frame::window_update(0, len));
                    send(&mut w, frame::window_update(f.stream, len));
                }
                if f.has(frame::FLAG_END_STREAM) {
                    complete = Some(f.stream);
                }
            }
            frame::PING if !f.has(frame::FLAG_ACK) => send(&mut w, frame::Frame::new(frame::PING, frame::FLAG_ACK, 0, f.payload.clone())),
            _ => {}
        }
        let Some(id) = complete else { continue };
        let (hs, body) = pending.remove(&id).unwrap();
        let path = hs.iter().find(|(k, _)| k == ":path").unwrap().1.clone();
        let method = hs.iter().find(|(k, _)| k == ":method").unwrap().1.clone();
        let resp_body: Vec<u8> = match path.as_str() {
            "/big" => (0..300_000u32).map(|i| (i % 251) as u8).collect(),
            "/echo" => body.clone(),
            p => format!("{method} {p} conn{conn_no}").into_bytes(),
        };
        let mut rh = vec![(":status".to_string(), "200".to_string()), ("x-proto".to_string(), "h2".to_string()), ("content-length".to_string(), resp_body.len().to_string())];
        if path == "/bigheaders" {
            rh.push(("x-big".into(), "v".repeat(40_000)));
        }
        let blk = enc.encode(&rh);
        let mut out = Vec::new();
        frame::header_frames(id, &blk, false, 16384, None, &mut out);
        let _ = w.write_all(&out);
        for (i, chunk) in resp_body.chunks(16384).enumerate() {
            let last = (i + 1) * 16384 >= resp_body.len();
            send(&mut w, frame::Frame::new(frame::DATA, if last { frame::FLAG_END_STREAM } else { 0 }, id, chunk.to_vec()));
        }
        if resp_body.is_empty() {
            send(&mut w, frame::Frame::new(frame::DATA, frame::FLAG_END_STREAM, id, vec![]));
        }
        served += 1;
        if mode == H2Mode::GoAway && served == 1 {
            send(&mut w, frame::goaway(id, frame::NO_ERROR, b""));
            std::thread::sleep(Duration::from_millis(100));
            return;
        }
    }
}

fn h2_fetcher(port: u16) -> Fetcher {
    let f = fetcher();
    f.set_h2_prior_knowledge(&format!("http://127.0.0.1:{port}"));
    f
}

struct DeviceGrant(std::sync::atomic::AtomicBool);

impl local_network::Permission for DeviceGrant {
    fn allows(&self, origin: &str, space: local_network::AddressSpace, _: bool, scope: &local_network::PermissionScope) -> bool {
        !scope.is_cancelled() && origin == "https://page.test" && space == local_network::AddressSpace::Loopback
            && self.0.load(Ordering::SeqCst)
    }
}

fn public_document(f: &mut Fetcher) -> (Initiator, Arc<DeviceGrant>) {
    let grant = Arc::new(DeviceGrant(false.into()));
    let authority = local_network::LocalNetwork::new(grant.clone());
    let page = Url::parse_absolute("https://page.test/").unwrap();
    authority.delivered(&page, Some("192.0.2.3".parse().unwrap()), true, true);
    f.block_trackers = false;
    f.local_network = Some(authority);
    (Initiator::of(&page), grant)
}

#[test]
fn local_access_is_checked_before_preflight_workers_frames_and_websocket_handshakes() {
    let server = serve(Arc::new(|_| (200, vec![], b"ok".to_vec())));
    let mut f = fetcher();
    let (page, _) = public_document(&mut f);
    let req = Request::get(server.url("/")).from_client(page.clone()).with_cache_mode(CacheMode::NoStore);
    let denied = |r: Request| {
        assert!(matches!(f.request(&r), Err(FetchError::Other(why)) if why == "Local network access denied"));
    };
    for dest in [Destination::Image, Destination::IFrame, Destination::Frame, Destination::Script,
        Destination::Worker, Destination::SharedWorker] {
        denied(req.clone().with_dest(dest));
    }
    denied(req.clone().with_dest(Destination::Worker).with_metadata("serviceworker", None));
    let api = req.clone().with_dest(Destination::Empty).with_header("X-Example", "value");
    assert!(matches!(f.fetch_api(&api), Err(FetchError::Other(why)) if why == "Local network access denied"));
    let ws = WebSocket::connect(&f, &server.url("/socket"), &[], &page, None).unwrap();
    assert!(matches!(ws.next_event(Duration::from_secs(5)), Some(WsEvent::Error(why)) if why == "Local network access denied"));
    assert_eq!(server.conns.load(Ordering::SeqCst), 0);
    assert!(server.requests().is_empty());

    // A user navigation may open the router. A second request from that
    // local document does not need a grant from a public site.
    let local = server.url("/");
    f.request(&req.clone().from_client(Initiator::Browser)).unwrap();
    f.local_network.as_ref().unwrap().delivered(&local, Some("127.0.0.1".parse().unwrap()), false, false);
    f.request(&req.from_client(Initiator::of(&local)).with_dest(Destination::Image)).unwrap();
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn revoking_permission_also_blocks_idle_http1_and_existing_http2_streams() {
    let h1 = serve(Arc::new(|_| (200, vec![], b"ok".to_vec())));
    let h2 = h2_server(H2Mode::Normal);
    let h2_url = Url::parse_absolute(&format!("http://127.0.0.1:{}/asset", h2.port)).unwrap();
    for (mut f, url, connections) in [
        (fetcher(), h1.url("/asset"), &h1.conns),
        (h2_fetcher(h2.port), h2_url, &h2.conns),
    ] {
        let (page, grant) = public_document(&mut f);
        let req = Request::get(url).from_client(page).with_dest(Destination::Image).with_cache_mode(CacheMode::NoStore);
        grant.0.store(true, Ordering::SeqCst);
        for _ in 0..2 {
            assert_eq!(f.request(&req).unwrap().status, 200);
        }
        grant.0.store(false, Ordering::SeqCst);
        assert!(matches!(f.request(&req), Err(FetchError::Other(why)) if why == "Local network access denied"));
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }
    assert_eq!(h1.requests().len(), 2);
    assert_eq!(h2.h1_requests.load(Ordering::SeqCst), 0);
}

#[test]
fn http2_multiplexing_flow_control_continuation() {
    let srv = h2_server(H2Mode::Normal);
    let f = h2_fetcher(srv.port);
    let base = format!("http://127.0.0.1:{}", srv.port);
    let urls: Vec<Url> = (0..40).map(|i| Url::parse_absolute(&format!("{base}/r{i}")).unwrap()).collect();
    let res = f.fetch_many_for(&urls, 8, Destination::Image, None);
    for (i, r) in res.iter().enumerate() {
        let r = r.as_ref().unwrap();
        assert_eq!(String::from_utf8_lossy(&r.body), format!("GET /r{i} conn0"));
        assert_eq!(r.header("x-proto"), Some("h2"));
    }
    assert_eq!(srv.conns.load(Ordering::SeqCst), 1, "all streams on one connection: {}", f.stats());
    // Large response body (receive flow control) and large request body
    // (send flow control: the server's initial window is 65535).
    let big = f.fetch(&Url::parse_absolute(&format!("{base}/big")).unwrap()).unwrap();
    assert_eq!(big.body.len(), 300_000);
    assert!(big.body.iter().enumerate().all(|(i, b)| *b == (i % 251) as u8));
    let payload: Vec<u8> = (0..200_000u32).map(|i| (i % 7) as u8).collect();
    let echo = f.request(&Request::post(Url::parse_absolute(&format!("{base}/echo")).unwrap(), Body { content_type: "application/octet-stream".into(), data: payload.clone() })).unwrap();
    assert_eq!(echo.body, payload);
    // Header block split over CONTINUATION frames.
    let bh = f.fetch(&Url::parse_absolute(&format!("{base}/bigheaders")).unwrap()).unwrap();
    assert_eq!(bh.header("x-big").map(|v| v.len()), Some(40_000));
    assert!(f.stats().contains("h2 requests"), "{}", f.stats());
}

#[test]
fn http2_goaway_retries_on_new_connection() {
    let srv = h2_server(H2Mode::GoAway);
    let f = h2_fetcher(srv.port);
    let base = format!("http://127.0.0.1:{}", srv.port);
    for i in 0..4 {
        let r = f.fetch(&Url::parse_absolute(&format!("{base}/g{i}")).unwrap()).unwrap();
        assert!(String::from_utf8_lossy(&r.body).starts_with(&format!("GET /g{i} conn")));
    }
    assert!(srv.conns.load(Ordering::SeqCst) >= 4);
}

#[test]
fn http2_protocol_error_falls_back_to_http1() {
    let srv = h2_server(H2Mode::Broken);
    let f = h2_fetcher(srv.port);
    let r = f.fetch(&Url::parse_absolute(&format!("http://127.0.0.1:{}/x", srv.port)).unwrap()).unwrap();
    assert_eq!(r.body, b"h1 /x");
    assert_eq!(r.header("x-proto"), Some("h1"));
    assert_eq!(srv.h1_requests.load(Ordering::SeqCst), 1);
    assert!(f.stats().contains("h2 fallbacks 1"), "{}", f.stats());
    // Later requests go straight to HTTP/1.1.
    f.fetch(&Url::parse_absolute(&format!("http://127.0.0.1:{}/y", srv.port)).unwrap()).unwrap();
    assert_eq!(srv.h1_requests.load(Ordering::SeqCst), 2);
}

#[test]
fn script_destinations_refuse_media_and_csv_types() {
    let srv = serve(Arc::new(|r: &Req| {
        let ct = r.path.trim_start_matches("/?type=").replace("%2F", "/");
        (200, vec![("Content-Type".into(), ct)], b"1".to_vec())
    }));
    let f = Fetcher::isolated();
    for (ct, blocked) in [("image/png", true), ("audio/x", true), ("VIDEO/whatever", true), ("text/csv", true), ("text/plain", false), ("text/html", false)] {
        let script = f.request(&Request::get(srv.url(&format!("/?type={ct}"))).from_client(rabbithole_net::Initiator::Browser).with_dest(Destination::Script));
        assert_eq!(script.is_err(), blocked, "{ct}");
        // Other destinations are not affected.
        assert!(f.request(&Request::get(srv.url(&format!("/?type={ct}"))).from_client(rabbithole_net::Initiator::Browser).with_dest(Destination::Image)).is_ok(), "{ct}");
    }
}

#[test]
fn fetch_metadata_only_reaches_trustworthy_urls() {
    let srv = serve(Arc::new(|_: &Req| (200, vec![], b"ok".to_vec())));
    let f = Fetcher::isolated();
    f.request(&Request::get(srv.url("/a")).with_dest(Destination::Image)).unwrap();
    assert_eq!(srv.requests().pop().unwrap().header("sec-fetch-dest"), Some("image"));
    let ext = Url::parse_absolute("http://example.test/").unwrap();
    let h = browser_headers(Destination::Image, "GET", &ext, &rabbithole_net::Initiator::Browser, "en");
    assert!(!h.iter().any(|(k, _)| k.starts_with("Sec-Fetch")), "{h:?}");
    let secure = Url::parse_absolute("https://example.test/").unwrap();
    let h = browser_headers(Destination::Image, "GET", &secure, &rabbithole_net::Initiator::Browser, "en");
    assert!(h.iter().any(|(k, v)| k == "Sec-Fetch-Dest" && v == "image"), "{h:?}");
}

#[test]
fn mixed_content_is_blocked_or_upgraded() {
    // `mixed.test` resolves to this server but is not potentially
    // trustworthy, like a remote http:// origin.
    let _ = transport::install_test_hosts(&["mixed.test"]);
    let srv = serve(Arc::new(|_: &Req| (200, vec![("Content-Type".into(), "text/plain".into())], b"ok".to_vec())));
    let url = Url::parse_absolute(&format!("http://mixed.test:{}/x", srv.port)).unwrap();
    let secure = Url::parse_absolute("https://secure.test/page").unwrap();
    let f = Fetcher::isolated();
    let from_secure = |dest| Request::get(url.clone()).with_dest(dest).with_referer(secure.clone());
    for dest in [Destination::Script, Destination::Style, Destination::Empty, Destination::IFrame, Destination::Worker] {
        let err = f.request(&from_secure(dest)).unwrap_err().to_string();
        assert!(err.contains("Mixed Content"), "{dest:?}: {err}");
    }
    assert!(srv.requests().is_empty());
    // Images, audio and video are requested over https instead (this
    // plain-text server cannot answer the TLS handshake).
    for dest in [Destination::Image, Destination::Audio, Destination::Video] {
        let err = f.request(&from_secure(dest)).unwrap_err().to_string();
        assert!(!err.contains("Mixed Content"), "{dest:?}: {err}");
    }
    assert!(srv.requests().is_empty());
    // Top-level navigations and insecure clients are not mixed content.
    assert_eq!(f.request(&from_secure(Destination::Document)).unwrap().body, b"ok");
    let insecure = Url::parse_absolute("http://plain.test/page").unwrap();
    assert_eq!(f.request(&Request::get(url.clone()).with_dest(Destination::Script).with_referer(insecure)).unwrap().body, b"ok");
    assert_eq!(srv.requests().len(), 2);
}

#[test]
fn responses_keep_the_reason_phrase() {
    let srv = serve(Arc::new(|_: &Req| (200, vec![("Content-Type".into(), "text/plain".into())], b"ok".to_vec())));
    let f = Fetcher::isolated();
    // The test server answers "HTTP/1.1 <status> X".
    assert_eq!(f.request(&Request::get(srv.url("/a")).from_client(rabbithole_net::Initiator::Browser)).unwrap().status_text.as_deref(), Some("X"));
    let api = f.fetch_api(&Request::get(srv.url("/b")).from_client(rabbithole_net::Initiator::Browser).with_mode(RequestMode::Cors, CredentialsMode::SameOrigin)).unwrap();
    assert_eq!(api.response.status_text.as_deref(), Some("X"));
    assert_eq!(fetch(&Url::parse_absolute("data:,x").unwrap()).unwrap().status_text, None);
}

// ----------------------------------------------------------- live tests

fn live(url: &str) -> (Response, String) {
    let f = Fetcher::isolated();
    let r = f.fetch(&Url::parse_absolute(url).unwrap()).unwrap_or_else(|e| panic!("{url}: {e}"));
    (r, f.stats())
}

#[test]
#[ignore]
fn live_http2_google() {
    let (r, stats) = live("https://www.google.com/");
    assert_eq!(r.status, 200);
    assert!(String::from_utf8_lossy(&r.body).to_ascii_lowercase().contains("<html"));
    assert!(stats.contains("h2 requests 1"), "{stats}");
}

#[test]
#[ignore]
fn live_http2_cloudflare_and_wikipedia() {
    for u in ["https://www.cloudflare.com/", "https://en.wikipedia.org/wiki/HTTP/2"] {
        let (r, stats) = live(u);
        assert_eq!(r.status, 200, "{u}");
        assert!(r.body.len() > 10_000, "{u}");
        assert!(!stats.contains("h2 requests 0"), "{u}: {stats}");
    }
}

#[test]
#[ignore]
fn live_websocket_echo() {
    let f = Fetcher::isolated();
    let ws = WebSocket::connect(&f, &Url::parse_absolute("wss://echo.websocket.org/").unwrap(), &[], &rabbithole_net::Initiator::Browser, None).unwrap();
    let t = Duration::from_secs(10);
    assert!(matches!(ws.next_event(t), Some(WsEvent::Open { .. })));
    // The server greets first, then echoes.
    let _greeting = ws.next_event(t);
    ws.send_text("rabbithole").unwrap();
    assert_eq!(ws.next_event(t), Some(WsEvent::Message(WsMessage::Text("rabbithole".into()))));
}

#[test]
fn origin_only_initiator_preserves_cors_and_samesite_without_a_referrer() {
    // This source is inert metadata; only the loopback destination is contacted.
    let source = Url::parse_absolute("http://source.example.test/").unwrap();
    let origin = source.origin();
    let allow = origin.clone();
    let server = serve(Arc::new(move |req: &Req| match req.path.as_str() {
        "/set" => (200, hv(&[("set-cookie", "strict=one; SameSite=Strict; Path=/")]), b"set".to_vec()),
        "/allowed" => (200, hv(&[("access-control-allow-origin", &allow), ("access-control-allow-credentials", "true")]), b"allowed".to_vec()),
        _ => (200, vec![], b"closed".to_vec()),
    }));
    let f = fetcher();
    f.request(&Request::get(server.url("/set"))).unwrap();
    let mut request = Request::get(server.url("/allowed")).with_dest(Destination::Empty).with_mode(RequestMode::Cors, CredentialsMode::Include);
    request.set_client(rabbithole_net::Initiator::of(&source));
    request.referrer_policy = ReferrerPolicy::NoReferrer;
    assert_eq!(f.fetch_api(&request).unwrap().kind, ResponseType::Cors);
    let sent = server.requests().pop().unwrap();
    assert_eq!(sent.header("origin"), Some(origin.as_str()));
    assert_eq!(sent.header("sec-fetch-site"), Some("cross-site"));
    assert_eq!(sent.header("referer"), None);
    assert_eq!(sent.header("cookie"), None, "NoReferrer must not turn cross-site into a browser-initiated same-site request");
    request.url = server.url("/closed");
    assert!(matches!(f.fetch_api(&request), Err(FetchError::Cors(_))), "missing referrer must not bypass CORS when an initiator exists");
    f.request(&Request::get(server.url("/baseline")).from_client(rabbithole_net::Initiator::Browser)).unwrap();
    assert_eq!(server.requests().pop().unwrap().header("cookie"), Some("strict=one"), "positive control: Strict cookie was stored and same-site requests still send it");
}

#[test]
fn referrer_follow_discards_hidden_source_across_weaker_redirect_policy() {
    let a_origin = Arc::new(Mutex::new(String::new()));
    let b_origin = Arc::new(Mutex::new(String::new()));
    let target_b = b_origin.clone();
    let a = serve(Arc::new(move |request: &Req| {
        if request.path == "/seed" { return (200, hv(&[("set-cookie", "strict=one; SameSite=Strict; Path=/")]), b"ok".to_vec()); }
        if let Some(case) = request.path.strip_prefix("/start/") {
            let policy = if case == "none" { "no-referrer" } else { "strict-origin" };
            return (302, vec![("location".into(), format!("{}/bounce/{case}", target_b.lock().unwrap())), ("referrer-policy".into(), policy.into())], Vec::new());
        }
        (200, Vec::new(), b"ok".to_vec())
    }));
    *a_origin.lock().unwrap() = a.origin();
    let target_a = a_origin.clone();
    let b = serve(Arc::new(move |request: &Req| {
        if let Some(case) = request.path.strip_prefix("/bounce/") {
            return (302, vec![("location".into(), format!("{}/final/{case}", target_a.lock().unwrap())), ("referrer-policy".into(), "unsafe-url".into())], Vec::new());
        }
        (200, Vec::new(), b"ok".to_vec())
    }));
    *b_origin.lock().unwrap() = b.origin().replace("127.0.0.1", "localhost");
    let mut fetcher = fetcher();
    fetcher.cookies = Some(Arc::new(Mutex::new(CookieJar::new())));
    fetcher.request(&Request::get(a.url("/seed"))).unwrap();
    let source = a.url("/private-source?query=secret-value#hidden");
    fetcher.request(&Request::get(a.url("/control")).with_referer(source.clone()).with_referrer_policy(ReferrerPolicy::UnsafeUrl)).unwrap();
    let control = a.requests().into_iter().find(|r| r.path == "/control").unwrap();
    assert_eq!(control.header("referer"), Some(format!("{}/private-source?query=secret-value", a.origin()).as_str()));
    assert_eq!(control.header("cookie"), Some("strict=one"));
    for case in ["none", "origin"] {
        fetcher.request(&Request::get(a.url(&format!("/start/{case}"))).with_referer(source.clone())).unwrap();
    }
    let seen = a.requests();
    let final_refs: Vec<_> = ["none", "origin"].into_iter().map(|case| seen.iter().find(|r| r.path == format!("/final/{case}")).unwrap().header("referer").map(str::to_string)).collect();
    assert_eq!(final_refs, [None, Some(format!("{}/", a.origin()))], "unsafe-url must not restore a source discarded at an earlier redirect");
    for request in seen.iter().filter(|r| r.path.starts_with("/final/")) {
        assert_eq!(request.header("sec-fetch-site"), Some("cross-site"));
        assert_eq!(request.header("cookie"), None, "referrer privacy must not turn the redirect chain into same-site");
    }
    let seen = b.requests();
    assert_eq!(seen.iter().find(|r| r.path == "/bounce/none").unwrap().header("referer"), None);
    assert_eq!(seen.iter().find(|r| r.path == "/bounce/origin").unwrap().header("referer"), Some(format!("{}/", a.origin()).as_str()));
}

#[test]
fn referrer_follow_preflight_uses_remaining_source_and_preserves_request_origin() {
    let a_origin = Arc::new(Mutex::new(String::new()));
    let b_origin = Arc::new(Mutex::new(String::new()));
    let target_b = b_origin.clone();
    let a = serve(Arc::new(move |request: &Req| {
        let mut headers = hv(&[("access-control-allow-methods", "GET"), ("access-control-allow-headers", "x-probe"), ("access-control-allow-credentials", "true")]);
        headers.push(("access-control-allow-origin".into(), request.header("origin").unwrap_or("null").into()));
        if request.path == "/start" { headers.extend([("location".into(), format!("{}/bounce", target_b.lock().unwrap())), ("referrer-policy".into(), "strict-origin".into())]); return (302, headers, Vec::new()); }
        (200, headers, b"ok".to_vec())
    }));
    *a_origin.lock().unwrap() = a.origin();
    let target_a = a_origin.clone();
    let b = serve(Arc::new(move |request: &Req| {
        let mut headers = hv(&[("access-control-allow-methods", "GET"), ("access-control-allow-headers", "x-probe"), ("access-control-allow-credentials", "true")]);
        headers.push(("access-control-allow-origin".into(), request.header("origin").unwrap_or("null").into()));
        if request.method != "OPTIONS" { headers.extend([("location".into(), format!("{}/final", target_a.lock().unwrap())), ("referrer-policy".into(), "unsafe-url".into())]); return (302, headers, Vec::new()); }
        (200, headers, Vec::new())
    }));
    *b_origin.lock().unwrap() = b.origin().replace("127.0.0.1", "localhost");
    let request = Request::get(a.url("/start")).with_referer(a.url("/private-source?query=secret-value#hidden")).with_header("X-Probe", "yes").with_dest(Destination::Empty).with_mode(RequestMode::Cors, CredentialsMode::Include);
    assert_eq!(fetcher().fetch_api(&request).unwrap().kind, ResponseType::Cors);
    let seen = a.requests();
    let final_requests: Vec<_> = seen.iter().filter(|r| r.path == "/final").collect();
    assert!(final_requests.iter().any(|r| r.method == "OPTIONS"), "real preflight required");
    assert!(final_requests.iter().any(|r| r.method == "GET"));
    for request in final_requests {
        assert_eq!(request.header("referer"), Some(format!("{}/", a.origin()).as_str()), "both OPTIONS and GET must use the irreversibly filtered source");
        assert_eq!(request.header("origin"), Some("null"), "redirect-origin taint must remain unchanged");
    }
    let seen = b.requests();
    assert!(seen.iter().any(|r| r.method == "OPTIONS"));
    assert!(seen.iter().all(|r| r.header("origin") == Some(a.origin().as_str())), "original CORS identity must survive source filtering");
}

// ------------------------------------------------- SSO (Cloudflare Access-like)

/// An identity-aware proxy flow over three sites served by one loopback
/// server (`*.localhost` always resolves to loopback and is a secure
/// context, as in Chrome): the app redirects to the access team domain,
/// whose login *redirect* sets the CSRF cookie and sends the browser to the
/// identity provider; the IdP returns to the callback with a cross-site
/// `form_post` (or a 302 GET), and the callback needs the cookie.
struct Sso {
    srv: Server,
}

const CSRF_VALUE: &str = "\"v1|state-1234\"";

impl Sso {
    fn new() -> Sso {
        let port: Arc<Mutex<u16>> = Arc::new(Mutex::new(0));
        let p = port.clone();
        let srv = serve(Arc::new(move |req: &Req| {
            let port = *p.lock().unwrap();
            let host = req.header("host").unwrap_or("").split(':').next().unwrap_or("").to_string();
            let path = req.path.split('?').next().unwrap_or("").to_string();
            let cookie = req.header("cookie").unwrap_or("").to_string();
            let has = |pair: &str| cookie.split("; ").any(|c| c == pair);
            let html = |body: &str| (200, hv(&[("content-type", "text/html")]), body.as_bytes().to_vec());
            let redirect = |to: String, cookies: &[String]| {
                let mut h = vec![("location".to_string(), to)];
                h.extend(cookies.iter().map(|c| ("set-cookie".to_string(), c.clone())));
                (302, h, Vec::new())
            };
            let long = "x".repeat(3000);
            match (host.as_str(), path.as_str()) {
                ("app.localhost", "/") if has("CF_Authorization=app-token") => html("welcome"),
                ("app.localhost", "/") => redirect(format!("http://team.access.localhost:{port}/cdn-cgi/access/login/app.localhost?redirect_url=%2F"), &[]),
                ("app.localhost", "/cdn-cgi/access/authorized") => redirect("/".into(), &["CF_Authorization=app-token; Path=/; HttpOnly; Secure; SameSite=Lax".into()]),
                ("team.access.localhost", "/cdn-cgi/access/login/app.localhost") => redirect(
                    format!("http://accounts.idp.localhost:{port}/o/oauth2/auth?state=1234&redirect_uri=callback"),
                    &[
                        format!("CF_Session={CSRF_VALUE}; Path=/; Expires=Wed, 21 Oct 2099 07:28:00 GMT; HttpOnly; Secure; SameSite=None"),
                        "CF_Big=".to_string() + &long + "; Path=/; Secure; SameSite=None; HttpOnly",
                        "CF_Chips=1; Path=/; Secure; SameSite=None; Partitioned".into(),
                        "__Host-cf_nonce=n1; Path=/; Secure; SameSite=Lax".into(),
                        "cf_default=1; Path=/".into(),
                        // Path defaults to the directory of the request
                        // path: never sent to /cdn-cgi/access/callback.
                        "cf_scoped=1".into(),
                    ],
                ),
                ("team.access.localhost", "/cdn-cgi/access/callback") => {
                    if !has(&format!("CF_Session={CSRF_VALUE}")) {
                        return (403, hv(&[("content-type", "text/plain")]), b"Forbidden: no CSRF value available in the session cookie".to_vec());
                    }
                    redirect(
                        format!("http://app.localhost:{port}/cdn-cgi/access/authorized?token=t"),
                        &["CF_Authorization=team-token; Path=/; HttpOnly; Secure; SameSite=None".into(), "CF_Session=; Path=/; Max-Age=0; Secure; SameSite=None".into()],
                    )
                }
                ("accounts.idp.localhost", "/o/oauth2/auth") => html("<form method=post action=callback>"),
                _ => (404, vec![], b"not found".to_vec()),
            }
        }));
        *port.lock().unwrap() = srv.port;
        Sso { srv }
    }
    fn url(&self, host: &str, path: &str) -> Url {
        Url::parse_absolute(&format!("http://{host}:{}{path}", self.srv.port)).unwrap()
    }
    fn last(&self, host: &str, path: &str) -> Req {
        self.srv.requests().into_iter().rev().find(|r| r.path.split('?').next() == Some(path) && r.header("host").is_some_and(|h| h.starts_with(host))).unwrap_or_else(|| panic!("no request to {host}{path}"))
    }
}

fn sso_login(callback_post: bool) {
    let sso = Sso::new();
    let f = fetcher();
    // Typed URL: browser-initiated navigation through two redirects.
    let r = f.request(&Request::get(sso.url("app.localhost", "/"))).unwrap();
    assert_eq!(r.url.host, "accounts.idp.localhost", "redirect chain ends at the IdP");
    {
        let jar = f.cookies.as_ref().unwrap().lock().unwrap();
        let names: Vec<&str> = jar.cookies().iter().map(|c| c.name.as_str()).collect();
        for n in ["CF_Session", "CF_Big", "CF_Chips", "__Host-cf_nonce", "cf_default", "cf_scoped"] {
            assert!(names.contains(&n), "Set-Cookie of the 302 stored before following it: {n} missing from {names:?}");
        }
    }
    let idp_page = r.url.clone();
    // The user signs in at the IdP (its own same-site POSTs), then the IdP
    // sends the browser back to the callback.
    let callback = sso.url("team.access.localhost", "/cdn-cgi/access/callback");
    let req = if callback_post {
        Request::post(callback, Body::form(&[("code".into(), "c0de".into()), ("state".into(), "1234".into())])).with_referer(idp_page.clone())
    } else {
        let mut u = callback;
        u.query = Some("code=c0de&state=1234".into());
        Request::get(u).with_referer(idp_page.clone())
    };
    let r = f.request(&req).unwrap();
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.body, b"welcome");
    assert_eq!(r.url.host, "app.localhost");
    let cb = sso.last("team.access.localhost", "/cdn-cgi/access/callback");
    let cookie = cb.header("cookie").unwrap_or("");
    assert!(cookie.contains(&format!("CF_Session={CSRF_VALUE}")), "quoted value sent verbatim: {cookie}");
    assert!(cookie.contains(&format!("CF_Big={}", "x".repeat(3000))), "long values survive");
    assert!(cookie.contains("CF_Chips=1"), "partitioned cookie of the same top-level site: {cookie}");
    assert!(!cookie.contains("cf_scoped"), "default-path of the login URL: {cookie}");
    // Lax cookies ride a cross-site top-level GET, not a cross-site POST;
    // unspecified SameSite (Lax by default) also rides a POST for two
    // minutes after creation, as in Chrome.
    assert_eq!(cookie.contains("__Host-cf_nonce=n1"), !callback_post, "{cookie}");
    assert!(cookie.contains("cf_default=1"), "{cookie}");
    assert_eq!(cb.header("sec-fetch-site"), Some("cross-site"));
    if callback_post {
        assert_eq!(cb.method, "POST");
        assert_eq!(cb.header("origin"), Some(idp_page.origin().as_str()));
        assert_eq!(cb.body, b"code=c0de&state=1234");
    }
    // The 302 GET after the POST reaches the app with its Lax cookie set
    // on the previous hop of the same (cross-site initiated) chain.
    let app = sso.last("app.localhost", "/");
    assert!(app.header("cookie").is_some_and(|c| c.contains("CF_Authorization=app-token")));
    assert!(!app.header("cookie").unwrap().contains("team-token"), "host-only cookies stay on their host");
    let jar = f.cookies.as_ref().unwrap().lock().unwrap();
    assert!(!jar.cookies().iter().any(|c| c.name == "CF_Session"), "Max-Age=0 on a redirect deletes");
}

#[test]
fn sso_cross_site_form_post_callback_gets_csrf_cookie() {
    sso_login(true);
}

#[test]
fn sso_redirect_get_callback_gets_csrf_cookie() {
    sso_login(false);
}

#[test]
fn localhost_subdomains_resolve_to_loopback_and_are_separate_sites() {
    let srv = serve(Arc::new(|req: &Req| (200, hv(&[("set-cookie", "s=1; Secure; SameSite=None")]), req.header("host").unwrap_or("").as_bytes().to_vec())));
    let f = fetcher();
    let u = Url::parse_absolute(&format!("http://a.b.localhost:{}/", srv.port)).unwrap();
    let r = f.request(&Request::get(u.clone())).unwrap();
    assert_eq!(r.body, format!("a.b.localhost:{}", srv.port).as_bytes());
    assert_eq!(f.cookies.as_ref().unwrap().lock().unwrap().len(), 1, "*.localhost is a secure context for Secure cookies");
    assert_ne!(url::site_of("a.b.localhost"), url::site_of("c.localhost"));
}

#[test]
fn set_cookie_on_a_304_revalidation_is_stored() {
    let srv = serve(Arc::new(|req: &Req| {
        if req.header("if-none-match") == Some("\"v1\"") {
            return (304, hv(&[("etag", "\"v1\""), ("set-cookie", "fresh=2; Path=/")]), Vec::new());
        }
        (200, hv(&[("etag", "\"v1\""), ("cache-control", "no-cache"), ("content-type", "text/plain"), ("set-cookie", "first=1; Path=/")]), b"body".to_vec())
    }));
    let f = fetcher();
    assert_eq!(f.request(&Request::get(srv.url("/r"))).unwrap().body, b"body");
    let r = f.request(&Request::get(srv.url("/r"))).unwrap();
    assert_eq!((r.status, r.body.as_slice()), (200, b"body".as_slice()), "served from the revalidated cache entry");
    assert_eq!(srv.requests().len(), 2);
    let jar = f.cookies.as_ref().unwrap().lock().unwrap();
    assert_eq!(jar.header_for(&srv.url("/")).as_deref(), Some("first=1; fresh=2"));
}

#[test]
fn post_navigation_redirected_across_origins_sends_origin_null() {
    let target: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let t = target.clone();
    let hop = serve(Arc::new(move |_req: &Req| (307, hv(&[("location", &format!("{}/final", t.lock().unwrap()))]), Vec::new())));
    let end = serve(Arc::new(|_req: &Req| (200, hv(&[("content-type", "text/plain")]), b"ok".to_vec())));
    *target.lock().unwrap() = end.origin().replace("127.0.0.1", "localhost");
    let doc = Url::parse_absolute("http://idp.localhost:9/page").unwrap();
    let f = fetcher();
    f.request(&Request::post(hop.url("/cb"), Body::form(&[("a".into(), "b".into())])).with_referer(doc)).unwrap();
    assert_eq!(hop.requests()[0].header("origin"), Some("http://idp.localhost:9"));
    let last = end.requests().pop().unwrap();
    assert_eq!((last.method.as_str(), last.body.as_slice()), ("POST", b"a=b".as_slice()), "307 keeps method and body");
    assert_eq!(last.header("origin"), Some("null"), "redirected away from a cross-origin URL: tainted origin");
}

// ------------------------------------------------------ cookie broker

/// Runs the same cookie scenario against a fetcher using the jar directly
/// (`broker == false`) or a `LocalCookieBroker` over the jar. Returns the
/// `Cookie` header the server saw per request, the stored cookies and
/// `document.cookie` as scripts see it.
fn broker_scenario(broker: bool) -> (Vec<(String, Option<String>)>, Vec<(String, String, bool, String)>, String) {
    let server = serve(Arc::new(|req| match req.path.as_str() {
        "/set" => (
            200,
            hv(&[
                ("set-cookie", "sid=1; Path=/"),
                ("set-cookie", "hidden=2; Path=/; HttpOnly"),
                ("set-cookie", "lax=3; Path=/; SameSite=Lax"),
                ("set-cookie", "strict=4; Path=/; SameSite=Strict"),
            ]),
            b"ok".to_vec(),
        ),
        "/r1" => (302, hv(&[("location", "/r2"), ("set-cookie", "a=1; Path=/")]), Vec::new()),
        "/r2" => (302, hv(&[("location", "/final"), ("set-cookie", "b=2; Path=/")]), Vec::new()),
        _ => (200, hv(&[("cache-control", "no-store")]), b"end".to_vec()),
    }));
    let jar = Arc::new(Mutex::new(CookieJar::new()));
    let mut f = Fetcher::isolated();
    f.timeout = Duration::from_secs(5);
    if broker {
        f.cookie_broker = Some(Arc::new(LocalCookieBroker(jar.clone())));
    } else {
        f.cookies = Some(jar.clone());
    }
    f.request(&Request::get(server.url("/set")).from_client(rabbithole_net::Initiator::Browser)).unwrap();
    f.request(&Request::get(server.url("/r1")).from_client(rabbithole_net::Initiator::Browser)).unwrap();
    f.request(&Request::get(server.url("/final")).from_client(rabbithole_net::Initiator::Browser)).unwrap();
    // Cross-site contexts: a top-level navigation and a subresource.
    let other = Url::parse_absolute("http://other.test/").unwrap();
    f.request(&Request::get(server.url("/final")).with_referer(other.clone())).unwrap();
    f.request(&Request::get(server.url("/final")).with_referer(other).with_dest(Destination::Image)).unwrap();
    let seen = server.requests().into_iter().map(|r| (r.path.clone(), r.header("cookie").map(str::to_string))).collect();
    let mut stored: Vec<_> = jar.lock().unwrap().cookies().iter().map(|c| (c.name.clone(), c.value.clone(), c.http_only, c.same_site.clone())).collect();
    stored.sort();
    let script = f.script_cookies(&server.url("/final"));
    (seen, stored, script)
}

#[test]
fn cookie_broker_matches_direct_jar() {
    let direct = broker_scenario(false);
    let brokered = broker_scenario(true);
    assert_eq!(direct, brokered);
    let (seen, stored, script) = brokered;
    assert_eq!(stored.len(), 6, "{stored:?}");
    // Plain Set-Cookie and the redirect chain: later hops see earlier cookies.
    assert_eq!(seen[0].1, None);
    assert_eq!(seen[1].1.as_deref(), Some("sid=1; hidden=2; lax=3; strict=4"));
    assert_eq!(seen[2].1.as_deref(), Some("sid=1; hidden=2; lax=3; strict=4; a=1"));
    assert_eq!(seen[3].1.as_deref(), Some("sid=1; hidden=2; lax=3; strict=4; a=1; b=2"));
    // Same-site request: everything. Cross-site top-level GET: no Strict.
    assert_eq!(seen[4].1.as_deref(), Some("sid=1; hidden=2; lax=3; strict=4; a=1; b=2"));
    assert!(seen[5].1.as_deref().is_some_and(|c| !c.contains("strict=") && c.contains("lax=3")), "{:?}", seen[5]);
    // Cross-site subresource: neither Lax nor Strict (unspecified counts as Lax).
    assert_eq!(seen[6].1, None);
    // HttpOnly is not visible to scripts.
    assert!(!script.contains("hidden"), "{script}");
    assert!(script.contains("sid=1"), "{script}");
}

#[test]
fn cookie_broker_script_cookies_round_trip() {
    let jar = Arc::new(Mutex::new(CookieJar::new()));
    let mut f = Fetcher::isolated();
    f.cookie_broker = Some(Arc::new(LocalCookieBroker(jar.clone())));
    let url = Url::parse_absolute("http://127.0.0.1:1/page").unwrap();
    f.store_script_cookie(&url, "js=1; path=/");
    assert_eq!(f.script_cookies(&url), "js=1");
    assert_eq!(jar.lock().unwrap().header_for(&url).as_deref(), Some("js=1"));
    // Without a jar or broker nothing is stored and nothing is read.
    let bare = Fetcher::isolated();
    bare.store_script_cookie(&url, "x=1");
    assert_eq!(bare.script_cookies(&url), "");
}

// ------------------------------------------------- long-poll idle timeout

/// One-shot server: reads the request head, optionally sends response
/// headers right away, stays silent for `silence`, then sends the rest.
fn silent_server(headers_first: bool, silence: Duration) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        while let Ok((mut s, _)) = listener.accept() {
            std::thread::spawn(move || {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let _ = read_h1_request(&mut r);
                if headers_first {
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Type: text/plain\r\nAccess-Control-Allow-Origin: *\r\n\r\n");
                    let _ = s.flush();
                }
                std::thread::sleep(silence);
                if !headers_first {
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Type: text/plain\r\nAccess-Control-Allow-Origin: *\r\n\r\n");
                }
                let _ = s.write_all(b"done");
                let _ = s.flush();
            });
        }
    });
    port
}

fn api_get(port: u16) -> Request {
    let doc = Url::parse_absolute("http://127.0.0.1:1/").unwrap();
    Request::get(Url::parse_absolute(&format!("http://127.0.0.1:{port}/channel")).unwrap())
        .with_dest(Destination::Empty)
        .with_referer(doc)
        .with_mode(RequestMode::Cors, CredentialsMode::SameOrigin)
}

#[test]
fn script_request_silent_longer_than_the_plain_timeout_succeeds() {
    for headers_first in [false, true] {
        let port = silent_server(headers_first, Duration::from_millis(1800));
        let mut f = Fetcher::isolated();
        f.timeout = Duration::from_millis(600);
        f.idle_timeout = Duration::from_secs(5);
        let r = f.fetch_api(&api_get(port)).unwrap_or_else(|e| panic!("headers_first={headers_first}: {e:?}"));
        assert_eq!(r.response.body, b"done");
    }
}

#[test]
fn script_request_silent_past_the_idle_timeout_fails() {
    for headers_first in [false, true] {
        let port = silent_server(headers_first, Duration::from_millis(3000));
        let mut f = Fetcher::isolated();
        f.timeout = Duration::from_millis(300);
        f.idle_timeout = Duration::from_millis(900);
        let started = std::time::Instant::now();
        assert!(f.fetch_api(&api_get(port)).is_err(), "headers_first={headers_first}");
        assert!(started.elapsed() < Duration::from_millis(2500));
    }
}

#[test]
fn plain_subresource_keeps_the_short_timeout() {
    let port = silent_server(false, Duration::from_millis(1800));
    let mut f = Fetcher::isolated();
    f.timeout = Duration::from_millis(500);
    f.idle_timeout = Duration::from_secs(5);
    let url = Url::parse_absolute(&format!("http://127.0.0.1:{port}/x")).unwrap();
    assert!(f.request(&Request::get(url).with_dest(Destination::Image)).is_err());
}

#[test]
fn cancelling_a_request_waiting_for_its_head_returns_promptly() {
    let port = silent_server(false, Duration::from_secs(20));
    let mut f = Fetcher::isolated();
    f.timeout = Duration::from_secs(5);
    f.idle_timeout = Duration::from_secs(60);
    let token = CancelToken::new();
    let mut req = api_get(port);
    req.cancel = Some(token.clone());
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        token.cancel();
    });
    let started = std::time::Instant::now();
    assert!(f.fetch_api(&req).is_err());
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    canceller.join().unwrap();
}

#[test]
fn a_batch_without_a_page_is_not_the_users_own_navigation() {
    let srv = serve(Arc::new(|_: &Req| (200, hv(&[("cache-control", "no-store")]), b"x".to_vec())));
    let f = fetcher();
    let url = srv.url("/x");
    f.cookies.as_ref().unwrap().lock().unwrap().store_from_headers(&url, &["s=1; SameSite=Strict; Path=/".into()]);
    f.fetch_many_for(std::slice::from_ref(&url), 1, Destination::Image, None).pop().unwrap().unwrap();
    assert_eq!(srv.requests()[0].header("cookie"), None);
}

#[test]
fn a_url_list_request_checks_the_client_before_a_local_file() {
    let path = std::env::temp_dir().join(format!("rh-url-list-{}.txt", std::process::id()));
    std::fs::write(&path, "local").unwrap();
    let url = Url::parse_absolute(&format!("file:///{}", path.to_string_lossy().replace('\\', "/").trim_start_matches('/'))).unwrap();
    let got = fetcher().request_with_url_list(&Request::get(url));
    let _ = std::fs::remove_file(&path);
    assert!(got.is_err(), "a client nobody named read a file");
}

#[test]
fn mixed_content_is_blocked_for_an_opaque_client_with_a_secure_creator() {
    let creator = Url::parse_absolute("https://a.test/").unwrap();
    let req = Request::get(Url::parse_absolute("http://b.invalid/s.js").unwrap()).with_dest(Destination::Script)
        .from_client(rabbithole_net::Initiator::Opaque(Some(creator)));
    let error = fetcher().request(&req).unwrap_err().to_string();
    assert!(error.contains("Mixed Content"), "{error}");
}
