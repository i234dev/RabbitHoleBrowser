//! The network broker seam: a renderer-like `Fetcher` (no cookies, cache or
//! blocker of its own) whose network and `file:` access goes through a
//! `LocalNetworkBroker` over a browser-side `Fetcher`, with
//! `forbid_direct_network()` in force for the whole process. This file is
//! its own test binary because the switch is process-wide; the broker's
//! calls run in `transport::browser_side()` scopes, which is the only
//! exemption.

use rabbithole_net::fetch::ApiBodyStream;
use rabbithole_net::websocket::{accept_key, read_frame};
use rabbithole_net::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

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
}

impl Server {
    fn url(&self, path: &str) -> Url {
        Url::parse_absolute(&format!("http://127.0.0.1:{}{}", self.port, path)).unwrap()
    }
    fn requests(&self) -> Vec<Req> {
        self.log.lock().unwrap().clone()
    }
}

fn read_request(r: &mut BufReader<TcpStream>) -> Option<Req> {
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

fn serve(handler: Handler) -> Server {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(Vec::new()));
    let log2 = log.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(s) = s else { continue };
            let (h, log) = (handler.clone(), log2.clone());
            std::thread::spawn(move || {
                let mut w = s.try_clone().unwrap();
                let mut r = BufReader::new(s);
                while let Some(req) = read_request(&mut r) {
                    log.lock().unwrap().push(req.clone());
                    let (status, headers, body) = h(&req);
                    let mut out = format!("HTTP/1.1 {status} X\r\n");
                    for (k, v) in &headers {
                        out.push_str(&format!("{k}: {v}\r\n"));
                    }
                    out.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
                    let mut bytes = out.into_bytes();
                    if status != 304 && status != 204 {
                        bytes.extend_from_slice(&body);
                    }
                    let _ = w.write_all(&bytes);
                }
            });
        }
    });
    Server { port, log }
}

fn hv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

fn forbid() {
    static ONCE: Once = Once::new();
    ONCE.call_once(rabbithole_net::transport::forbid_direct_network);
}

/// A browser-side fetcher with a jar, and a renderer-like fetcher over it.
fn pair() -> (Fetcher, Fetcher, Arc<Mutex<CookieJar>>) {
    forbid();
    let jar = Arc::new(Mutex::new(CookieJar::new()));
    let mut browser = Fetcher::isolated();
    browser.timeout = Duration::from_secs(5);
    browser.cookies = Some(jar.clone());
    let mut renderer = Fetcher::isolated();
    renderer.timeout = Duration::from_secs(5);
    renderer.block_trackers = false;
    renderer.network_broker = Some(Arc::new(LocalNetworkBroker { fetcher: browser.clone() }));
    (browser, renderer, jar)
}

type BodyChunk = Result<Vec<u8>, FetchError>;

/// Total bytes of a body read chunk by chunk until EOF.
fn read_all(body: &ApiBodyStream) -> usize {
    let mut total = 0;
    loop {
        let c: BodyChunk = body.read().recv_timeout(Duration::from_secs(5)).unwrap();
        let c = c.unwrap();
        if c.is_empty() {
            return total;
        }
        assert!(c.len() <= 32 * 1024);
        total += c.len();
    }
}

#[test]
fn plain_get_and_post_go_through_the_broker() {
    let (_browser, renderer, _) = pair();
    let srv = serve(Arc::new(|r: &Req| (200, hv(&[("content-type", "text/plain"), ("x-m", &r.method)]), r.body.clone())));
    let r = renderer.request(&Request::get(srv.url("/a"))).unwrap();
    assert_eq!((r.status, r.content_type.as_str()), (200, "text/plain"));
    assert_eq!(r.headers.iter().find(|(k, _)| k == "x-m").map(|(_, v)| v.as_str()), Some("GET"));
    let r = renderer.request(&Request::post(srv.url("/p"), Body::text("text/plain", "hello body"))).unwrap();
    assert_eq!(r.body, b"hello body");
    let seen = srv.requests();
    assert_eq!(seen.len(), 2);
    assert_eq!((seen[1].method.as_str(), seen[1].body.as_slice()), ("POST", b"hello body".as_slice()));
}

#[test]
fn direct_connect_is_refused_but_the_broker_still_works() {
    let (_browser, renderer, _) = pair();
    let srv = serve(Arc::new(|_| (200, vec![], b"ok".to_vec())));
    let c = rabbithole_net::transport::connect("http", "127.0.0.1", srv.port, rabbithole_net::transport::Alpn::Http1, Duration::from_secs(2));
    assert_eq!(c.err().map(|e| e.kind()), Some(std::io::ErrorKind::PermissionDenied));
    assert!(rabbithole_net::transport::resolve("127.0.0.1", 80).is_err());
    // A plain (non-brokered) fetcher on this thread cannot reach the server.
    let mut direct = Fetcher::isolated();
    direct.timeout = Duration::from_secs(2);
    assert!(direct.request(&Request::get(srv.url("/"))).is_err());
    assert_eq!(srv.requests().len(), 0, "nothing reached the server directly");
    // The renderer-like fetcher gets through the broker.
    assert_eq!(renderer.request(&Request::get(srv.url("/"))).unwrap().body, b"ok");
    // The exemption is per thread: a thread the guard did not mark is refused.
    let blocked = std::thread::spawn(|| rabbithole_net::transport::check_direct_network().is_err()).join().unwrap();
    assert!(blocked);
    let guard = rabbithole_net::transport::browser_side();
    assert!(rabbithole_net::transport::check_direct_network().is_ok());
    drop(guard);
    assert!(rabbithole_net::transport::check_direct_network().is_err());
}

#[test]
fn cross_site_redirect_cookies_land_in_the_browser_jar_only() {
    let (_browser, renderer, jar) = pair();
    let b = serve(Arc::new(|r: &Req| match r.path.as_str() {
        "/final" => (200, hv(&[("set-cookie", "b=2; Path=/"), ("cache-control", "no-store")]), b"end".to_vec()),
        _ => (200, hv(&[("cache-control", "no-store")]), b"again".to_vec()),
    }));
    let b_url = b.url("/final").to_string();
    // `localhost` and `127.0.0.1` are different sites.
    let a = serve(Arc::new(move |_| (302, hv(&[("location", &b_url), ("set-cookie", "a=1; Path=/")]), Vec::new())));
    let first = Url::parse_absolute(&format!("http://localhost:{}/start", a.port)).unwrap();
    let r = renderer.request(&Request::get(first)).unwrap();
    assert_eq!(r.body, b"end");
    let names: Vec<String> = {
        let mut n: Vec<_> = jar.lock().unwrap().cookies().iter().map(|c| c.name.clone()).collect();
        n.sort();
        n
    };
    assert_eq!(names, ["a", "b"]);
    // The renderer holds nothing, and the browser attaches the cookie.
    assert!(renderer.cookies.is_none());
    assert_eq!(renderer.script_cookies(&b.url("/x")), "");
    renderer.request(&Request::get(b.url("/other"))).unwrap();
    assert_eq!(b.requests().last().unwrap().header("cookie"), Some("b=2"));
}

#[test]
fn cors_is_enforced_in_the_browser() {
    let (_browser, renderer, _) = pair();
    let page = serve(Arc::new(|_| (200, vec![], Vec::new())));
    let other = serve(Arc::new(|r: &Req| match r.path.as_str() {
        "/open" => (200, hv(&[("access-control-allow-origin", "*")]), b"yes".to_vec()),
        _ => (200, vec![], b"no".to_vec()),
    }));
    let origin = Url::parse_absolute(&format!("http://127.0.0.1:{}/", page.port)).unwrap();
    let mut req = Request::get(other.url("/closed")).with_mode(RequestMode::Cors, CredentialsMode::SameOrigin);
    req.set_client(rabbithole_net::Initiator::of(&origin));
    assert!(matches!(renderer.fetch_api(&req), Err(FetchError::Cors(_))));
    let mut req = Request::get(other.url("/open")).with_mode(RequestMode::Cors, CredentialsMode::SameOrigin);
    req.set_client(rabbithole_net::Initiator::of(&origin));
    let r = renderer.fetch_api(&req).unwrap();
    assert_eq!((r.response.body.as_slice(), r.kind), (b"yes".as_slice(), ResponseType::Cors));
}

#[test]
fn tracker_requests_are_blocked_by_the_browser() {
    let (browser, renderer, _) = pair();
    let mut req = Request::get(Url::parse_absolute("https://www.google-analytics.com/analytics.js").unwrap()).with_dest(Destination::Script);
    req.set_client(rabbithole_net::Initiator::of(&Url::parse_absolute("https://news.example/").unwrap()));
    assert!(!renderer.block_trackers);
    assert!(matches!(renderer.request(&req), Err(FetchError::Blocked(_))));
    assert_eq!(browser.blocked_requests.load(Ordering::Relaxed), 1);
    assert_eq!(renderer.blocked_requests.load(Ordering::Relaxed), 0);
}

#[test]
fn http_cache_is_the_browsers() {
    let (browser, renderer, _) = pair();
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let srv = serve(Arc::new(move |_| {
        h.fetch_add(1, Ordering::SeqCst);
        (200, hv(&[("cache-control", "max-age=300")]), b"cached".to_vec())
    }));
    assert_eq!(renderer.request(&Request::get(srv.url("/c"))).unwrap().body, b"cached");
    assert_eq!(renderer.request(&Request::get(srv.url("/c"))).unwrap().body, b"cached");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(browser.stats().contains("cache hits 1"), "{}", browser.stats());
    assert!(renderer.stats().contains("cache hits 0") && renderer.stats().contains("connections 0"), "{}", renderer.stats());
}

/// A server that streams `chunks` 16 KiB pieces slowly; `broken` is set when
/// a write fails (the client went away).
fn slow_server(chunks: usize, broken: Arc<AtomicBool>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(s) = s else { continue };
            let broken = broken.clone();
            std::thread::spawn(move || {
                let mut w = s.try_clone().unwrap();
                let mut r = BufReader::new(s);
                let _ = read_request(&mut r);
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nCache-Control: no-store\r\nContent-Length: {}\r\n\r\n", chunks * 16384);
                if w.write_all(head.as_bytes()).is_err() {
                    return;
                }
                for _ in 0..chunks {
                    if w.write_all(&[7u8; 16384]).is_err() {
                        broken.store(true, Ordering::SeqCst);
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
        }
    });
    port
}

#[test]
fn streamed_body_is_read_in_chunks_and_can_be_cancelled() {
    let (_browser, renderer, _) = pair();
    // Complete stream.
    let port = slow_server(8, Arc::new(AtomicBool::new(false)));
    let url = Url::parse_absolute(&format!("http://127.0.0.1:{port}/s")).unwrap();
    let r = renderer.fetch_api_stream_async(Request::get(url).from_client(rabbithole_net::Initiator::Browser)).recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert_eq!(r.head.response.status, 200);
    let body = r.body.unwrap();
    assert_eq!(read_all(&body), 8 * 16384);
    // Cancelled half way: the browser closes the socket.
    let broken = Arc::new(AtomicBool::new(false));
    let port = slow_server(20_000, broken.clone());
    let url = Url::parse_absolute(&format!("http://127.0.0.1:{port}/s")).unwrap();
    let r = renderer.fetch_api_stream_async(Request::get(url).from_client(rabbithole_net::Initiator::Browser)).recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    let body = r.body.unwrap();
    for _ in 0..3 {
        let c = body.read().recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(!c.is_empty() && c.len() <= 32 * 1024);
    }
    body.cancel();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !broken.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(broken.load(Ordering::SeqCst), "the browser side stopped the transfer");
}

#[test]
fn request_stream_and_event_source_work_through_the_broker() {
    let (_browser, renderer, _) = pair();
    let srv = serve(Arc::new(|r: &Req| match r.path.as_str() {
        "/events" => (200, hv(&[("content-type", "text/event-stream"), ("cache-control", "no-cache")]), b"id: 1\ndata: one\n\n".to_vec()),
        _ => (200, hv(&[("content-type", "text/plain")]), vec![b'x'; 100_000]),
    }));
    let mut s = renderer.request_stream(&Request::get(srv.url("/big"))).unwrap();
    assert_eq!((s.status, s.content_length), (200, Some(100_000)));
    let mut got = Vec::new();
    s.reader.read_to_end(&mut got).unwrap();
    assert_eq!(got.len(), 100_000);
    let page = srv.url("/page");
    let es = EventSource::connect(&renderer, &srv.url("/events"), false, Some(&page), &rabbithole_net::Initiator::of(&page), None).unwrap();
    let t = Duration::from_secs(5);
    assert_eq!(es.next_event(t), Some(SseEvent::Open));
    assert!(matches!(es.next_event(t), Some(SseEvent::Message { ref data, .. }) if data == "one"));
    es.close();
}

#[test]
fn file_urls_are_read_by_the_browser() {
    let (_browser, renderer, _) = pair();
    let dir = std::env::temp_dir().join(format!("rabbithole-broker-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("page.html"), "<p>hi</p>").unwrap();
    let u = Url::parse_absolute(&format!("file://{}/page.html", dir.display())).unwrap();
    let r = renderer.fetch(&u).unwrap();
    assert_eq!((r.content_type.as_str(), r.body.as_slice()), ("text/html", b"<p>hi</p>".as_slice()));
    // fetch_api and request_stream reach it the same way.
    assert_eq!(renderer.fetch_api(&Request::get(u.clone()).from_client(rabbithole_net::Initiator::Browser)).unwrap().response.body, b"<p>hi</p>");
    // data: and about: need no I/O and stay local.
    assert_eq!(renderer.fetch(&Url::parse_absolute("data:,x").unwrap()).unwrap().body, b"x");
    assert!(renderer.fetch(&Url::parse_absolute("about:blank").unwrap()).unwrap().body.is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn download_is_refused_with_a_broker() {
    let (_browser, renderer, _) = pair();
    let srv = serve(Arc::new(|_| (200, vec![], b"file".to_vec())));
    let dest = std::env::temp_dir().join(format!("rabbithole-broker-dl-{}", std::process::id()));
    let r = renderer.download(&Request::get(srv.url("/f")), &dest, |_, _| true);
    assert!(matches!(r, Err(FetchError::Other(_))));
    assert!(!dest.exists());
    assert_eq!(srv.requests().len(), 0);
}

fn ws_server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(s) = s else { continue };
            std::thread::spawn(move || {
                let mut w = s.try_clone().unwrap();
                let mut r = BufReader::new(s);
                let req = read_request(&mut r).unwrap();
                let key = req.header("sec-websocket-key").unwrap().to_string();
                let cookie = req.header("cookie").unwrap_or("").to_string();
                let resp = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", accept_key(&key));
                w.write_all(resp.as_bytes()).unwrap();
                let send = |w: &mut TcpStream, op: u8, data: &[u8]| {
                    let mut f = vec![0x80 | op, data.len() as u8];
                    f.extend_from_slice(data);
                    w.write_all(&f).unwrap();
                };
                send(&mut w, 0x1, format!("cookie:{cookie}").as_bytes());
                loop {
                    let Ok(fr) = read_frame(&mut r, 1 << 20) else { break };
                    match fr.opcode {
                        0x1 => send(&mut w, 0x1, &fr.payload),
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
fn websocket_echo_through_the_broker() {
    let (_browser, renderer, jar) = pair();
    let port = ws_server();
    let url = Url::parse_absolute(&format!("ws://127.0.0.1:{port}/chat")).unwrap();
    // The browser's jar supplies the handshake cookie; the renderer has none.
    jar.lock().unwrap().store_from_script(&url_http(port), "ws=1; path=/");
    let ws = WebSocket::connect(&renderer, &url, &[], &rabbithole_net::Initiator::of(&url_http(port)), None).unwrap();
    let t = Duration::from_secs(5);
    assert_eq!(ws.next_event(t), Some(WsEvent::Open { protocol: String::new(), extensions: String::new() }));
    assert_eq!(ws.next_event(t), Some(WsEvent::Message(WsMessage::Text("cookie:ws=1".into()))));
    ws.send_text("héllo").unwrap();
    assert_eq!(ws.next_event(t), Some(WsEvent::Message(WsMessage::Text("héllo".into()))));
    ws.close(Some(1000), "bye").unwrap();
    assert_eq!(ws.next_event(t), Some(WsEvent::Close { code: 1000, reason: "bye".into(), was_clean: true }));
}

fn url_http(port: u16) -> Url {
    Url::parse_absolute(&format!("http://127.0.0.1:{port}/")).unwrap()
}

#[test]
fn websocket_without_a_broker_is_refused_after_forbid() {
    forbid();
    let port = ws_server();
    let mut f = Fetcher::isolated();
    f.timeout = Duration::from_secs(2);
    let url = Url::parse_absolute(&format!("ws://127.0.0.1:{port}/")).unwrap();
    let ws = WebSocket::connect(&f, &url, &[], &rabbithole_net::Initiator::Browser, None).unwrap();
    assert!(matches!(ws.next_event(Duration::from_secs(5)), Some(WsEvent::Error(_))));
}
