//! Live view: a tiny local HTTP server so a human can watch the agent's
//! tab (the latest frame is re-rendered after every tool call).
//!
//! The view shows private content, and a web page in that human's normal
//! browser can reach 127.0.0.1 (through DNS rebinding it can even read the
//! replies). So a request needs the random token of the printed URL, and must
//! name this server as its own host and origin.
//!
//! Such a page can also open connections without limit. Those that have not
//! shown the token share one thread and a few places, the oldest making way for
//! the newest, so they cannot keep the viewer out.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Request line and headers together.
const MAX_HEAD: usize = 16 * 1024;
/// For the whole head, however slowly it arrives.
const HEAD_TIME: Duration = Duration::from_secs(1);
/// For what a refused client is still sending.
const DRAIN_TIME: Duration = Duration::from_secs(1);
const REPLY_TIME: Duration = Duration::from_secs(10);
/// Connections that have not passed the checks.
const MAX_PENDING: usize = 32;
/// Replies being written to holders of the token.
const MAX_SERVING: usize = 16;
/// Accepted before the pending ones are read again, so that each of them gets
/// more than one chance before newer ones push it out.
const ACCEPT_BATCH: usize = MAX_PENDING / 2;

#[derive(Default)]
struct Shared {
    png: Vec<u8>,
    caption: String,
    version: u64,
}

/// A running live-view server.
pub struct Live {
    shared: Arc<Mutex<Shared>>,
    pub url: String,
}

const PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>RabbitHole agent — live</title>
<style nonce="NONCE">body{margin:0;background:#1e1e1e;color:#ddd;font:13px system-ui,sans-serif}#c{padding:6px 10px;white-space:pre-wrap}img{display:block;max-width:100%;border-top:1px solid #444}</style></head>
<body><div id="c">waiting for the agent…</div><img id="f" alt="">
<script nonce="NONCE">
let v=-1;
document.getElementById('f').onerror=()=>{v=-1};
async function poll(){try{const r=await fetch('status');if(r.ok){const t=await r.text();const i=t.indexOf('\n');const nv=parseInt(t.slice(0,i));if(nv!==v){v=nv;document.getElementById('c').textContent=t.slice(i+1);document.getElementById('f').src='frame.png?v='+nv;}}}catch(e){}setTimeout(poll,500);}
poll();
</script></body></html>"#;

/// What every request is checked against.
struct Expected {
    host: String,
    origin: String,
    /// `/TOKEN/`
    base: String,
}

struct Reply {
    status: &'static str,
    content_type: Option<&'static str>,
    csp: Option<String>,
    body: Vec<u8>,
}

impl Reply {
    fn refuse(status: &'static str) -> Reply {
        Reply { status, content_type: None, csp: None, body: Vec::new() }
    }

    fn ok(content_type: &'static str, body: Vec<u8>) -> Reply {
        Reply { status: "200 OK", content_type: Some(content_type), csp: None, body }
    }
}

/// A connection that holds no more than a place in the queue.
struct Pending {
    stream: TcpStream,
    head: Vec<u8>,
    deadline: Instant,
    /// Set once refused: how much more input to discard.
    drain: Option<usize>,
}

/// A reply being written; gives its place back when dropped.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Live {
    /// Start listening on 127.0.0.1 (`port` 0 = any free port).
    pub fn start(port: u16) -> Result<Live, String> {
        let token = random_hex()?;
        let l = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("cannot open live view port: {e}"))?;
        let addr = l.local_addr().map_err(|e| e.to_string())?;
        let expected = Arc::new(Expected { host: addr.to_string(), origin: format!("http://{addr}"), base: format!("/{token}/") });
        let url = format!("{}{}", expected.origin, expected.base);
        let shared = Arc::new(Mutex::new(Shared::default()));
        let s2 = shared.clone();
        std::thread::spawn(move || accept(l, expected, s2));
        Ok(Live { shared, url })
    }

    /// Publish a new frame.
    pub fn publish(&self, png: Vec<u8>, caption: String) {
        if let Ok(mut s) = self.shared.lock() {
            s.png = png;
            s.caption = caption;
            s.version += 1;
        }
    }
}

/// 128 random bits.
fn random_hex() -> Result<String, String> {
    let mut buf = [0u8; 16];
    rabbithole_engine::scripting::fill_random(&mut buf).map_err(|e| format!("live view needs secure randomness: {e}"))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Accept connections and read their heads, all on this one thread.
fn accept(listener: TcpListener, expected: Arc<Expected>, shared: Arc<Mutex<Shared>>) {
    let serving = Arc::new(AtomicUsize::new(0));
    let mut pending: VecDeque<Pending> = VecDeque::new();
    loop {
        // With nothing to watch, sleep in `accept`; otherwise only look.
        let _ = listener.set_nonblocking(!pending.is_empty());
        let mut accepted = 0;
        while accepted < ACCEPT_BATCH {
            let stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(e) => {
                    if e.kind() != ErrorKind::WouldBlock {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    break;
                }
            };
            accepted += 1;
            let _ = listener.set_nonblocking(true);
            if stream.set_nonblocking(true).is_err() {
                continue;
            }
            let c = Pending { stream, head: Vec::new(), deadline: Instant::now() + HEAD_TIME, drain: None };
            // A request that is already here is answered before anything can push it out.
            if let Some(c) = advance(c, &expected, &shared, &serving) {
                if pending.len() >= MAX_PENDING {
                    pending.pop_front();
                }
                pending.push_back(c);
            }
        }
        for _ in 0..pending.len() {
            let Some(c) = pending.pop_front() else { break };
            if let Some(c) = advance(c, &expected, &shared, &serving) {
                pending.push_back(c);
            }
        }
        if accepted == 0 && !pending.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Take in what has arrived, without waiting. `None` when this thread is done
/// with the connection.
fn advance(mut c: Pending, expected: &Expected, shared: &Arc<Mutex<Shared>>, serving: &Arc<AtomicUsize>) -> Option<Pending> {
    if Instant::now() >= c.deadline {
        return None;
    }
    let mut chunk = [0; 1024];
    loop {
        let room = match c.drain {
            Some(left) => left,
            None => MAX_HEAD - c.head.len(),
        }
        .min(chunk.len());
        if room == 0 {
            return None;
        }
        let n = match c.stream.read(&mut chunk[..room]) {
            Ok(0) => return None,
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => return Some(c),
            Err(_) => return None,
        };
        if let Some(left) = &mut c.drain {
            *left -= n;
            continue;
        }
        let from = c.head.len().saturating_sub(3);
        c.head.extend_from_slice(&chunk[..n]);
        let new = &c.head[from..];
        let complete = new.windows(4).any(|w| w == b"\r\n\r\n") || new.windows(2).any(|w| w == b"\n\n");
        let reply = if complete {
            answer(&c.head, expected, shared)
        } else if c.head.len() == MAX_HEAD {
            Reply::refuse("431 Request Header Fields Too Large")
        } else {
            continue;
        };
        if reply.status != "200 OK" {
            return Some(refuse(c, &reply));
        }
        // Only this thread adds, so the limit cannot be overshot.
        if serving.load(Ordering::SeqCst) >= MAX_SERVING {
            return Some(refuse(c, &Reply::refuse("503 Service Unavailable")));
        }
        serving.fetch_add(1, Ordering::SeqCst);
        let slot = Slot(serving.clone());
        let _ = std::thread::Builder::new().spawn(move || {
            let _slot = slot;
            if c.stream.set_nonblocking(false).is_ok() {
                send(&mut c.stream, &reply);
            }
        });
        return None;
    }
}

/// Refusals are a few hundred bytes: they fit in the socket's buffer.
fn refuse(mut c: Pending, reply: &Reply) -> Pending {
    send(&mut c.stream, reply);
    // Closing with unread input resets the connection, which can lose the reply.
    let _ = c.stream.shutdown(Shutdown::Write);
    c.head = Vec::new();
    c.drain = Some(4 * MAX_HEAD);
    c.deadline = Instant::now() + DRAIN_TIME;
    c
}

fn answer(head: &[u8], expected: &Expected, shared: &Mutex<Shared>) -> Reply {
    let text = String::from_utf8_lossy(head);
    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let request: Vec<&str> = lines.next().unwrap_or("").split(' ').collect();
    let &[method, target, version] = request.as_slice() else { return Reply::refuse("400 Bad Request") };
    if !version.starts_with("HTTP/1.") {
        return Reply::refuse("400 Bad Request");
    }
    let (mut hosts, mut origins, mut sites) = (Vec::new(), Vec::new(), Vec::new());
    for line in lines.take_while(|l| !l.is_empty()) {
        let Some((name, value)) = line.split_once(':') else { return Reply::refuse("400 Bad Request") };
        if name.is_empty() || name.contains([' ', '\t']) {
            return Reply::refuse("400 Bad Request");
        }
        let value = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("host") {
            hosts.push(value);
        } else if name.eq_ignore_ascii_case("origin") {
            origins.push(value);
        } else if name.eq_ignore_ascii_case("sec-fetch-site") {
            sites.push(value);
        }
    }
    let host_ok = hosts.len() == 1 && hosts[0] == expected.host && target.starts_with('/');
    let origin_ok = origins.len() <= 1 && origins.iter().all(|o| *o == expected.origin);
    let site_ok = sites.len() <= 1 && sites.iter().all(|s| matches!(*s, "same-origin" | "none"));
    if !(host_ok && origin_ok && site_ok) {
        return Reply::refuse("403 Forbidden");
    }
    if method != "GET" {
        return Reply::refuse("405 Method Not Allowed");
    }
    let path = target.split('?').next().unwrap_or("").as_bytes();
    let base = expected.base.as_bytes();
    if path.len() < base.len() || !same_secret(&path[..base.len()], base) {
        return Reply::refuse("404 Not Found");
    }
    match &path[base.len()..] {
        b"" => page(),
        b"status" => Reply::ok("text/plain; charset=utf-8", shared.lock().map(|s| format!("{}\n{}", s.version, s.caption).into_bytes()).unwrap_or_default()),
        b"frame.png" => Reply::ok("image/png", shared.lock().map(|s| s.png.clone()).unwrap_or_default()),
        _ => Reply::refuse("404 Not Found"),
    }
}

/// Equality of two slices of one length, in a time that does not tell how much matched.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    std::hint::black_box(a.iter().zip(b).fold(0, |diff, (x, y)| diff | (x ^ y))) == 0
}

fn page() -> Reply {
    let Ok(nonce) = random_hex() else { return Reply::refuse("500 Internal Server Error") };
    let csp = format!("default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; img-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'");
    Reply { csp: Some(csp), ..Reply::ok("text/html; charset=utf-8", PAGE.replace("NONCE", &nonce).into_bytes()) }
}

fn send(stream: &mut TcpStream, reply: &Reply) {
    let mut head = format!(
        "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: same-origin\r\nX-Frame-Options: DENY\r\n",
        reply.status,
        reply.body.len()
    );
    if let Some(ct) = reply.content_type {
        head.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    if let Some(csp) = &reply.csp {
        head.push_str(&format!("Content-Security-Policy: {csp}\r\n"));
    }
    head.push_str("\r\n");
    let deadline = Instant::now() + REPLY_TIME;
    for mut part in [head.as_bytes(), &reply.body] {
        while !part.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || stream.set_write_timeout(Some(left)).is_err() {
                return;
            }
            match stream.write(part) {
                Ok(0) | Err(_) => return,
                Ok(n) => part = &part[n..],
            }
        }
    }
}
