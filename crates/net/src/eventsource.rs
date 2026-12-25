//! EventSource (server-sent events, HTML 9.2) client with a poll-based
//! API: connects on a background thread, parses the `text/event-stream`
//! format incrementally and reconnects (with `Last-Event-ID`) after the
//! retry delay when the stream drops.

use crate::cache::CacheMode;
use crate::Initiator;
use crate::cors::{CredentialsMode, RequestMode};
use crate::fetch::{Destination, Fetcher, Request};
use crate::url::Url;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub const CONNECTING: u8 = 0;
pub const OPEN: u8 = 1;
pub const CLOSED: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseEvent {
    Open,
    /// A dispatched event (`type` is "message" unless `event:` set it).
    Message { event: String, data: String, last_event_id: String, origin: String },
    /// Connection problem; `reconnecting` tells whether it retries.
    Error { reconnecting: bool, message: String },
}

type Waker = Arc<dyn Fn() + Send + Sync>;

struct Shared {
    state: AtomicU8,
    closed: AtomicBool,
    /// Ends the wait before a reconnection.
    lock: Mutex<()>,
    close: Condvar,
    waker: Option<Waker>,
}

impl Shared {
    /// Wait for `time`, or until the source is closed.
    fn rest(&self, time: Duration) {
        let guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.close.wait_timeout_while(guard, time, |_| !self.closed.load(Ordering::SeqCst));
    }
}

pub struct EventSource {
    shared: Arc<Shared>,
    events: Receiver<SseEvent>,
    url: Url,
    with_credentials: bool,
}

/// Incremental `text/event-stream` parser.
#[derive(Debug, Default)]
pub struct SseParser {
    line: Vec<u8>,
    last_was_cr: bool,
    data: String,
    event: String,
    pub last_event_id: String,
    /// The "last event ID buffer": applied to `last_event_id` only when an event is dispatched.
    id_buffer: Option<String>,
    /// New reconnection time requested by `retry:`.
    pub retry: Option<u64>,
    bom_checked: bool,
    /// Leading bytes held back while they could still be a split byte order mark.
    bom_pending: Vec<u8>,
}

/// One dispatched event from the parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEvent {
    pub event: String,
    pub data: String,
    pub id: String,
}

impl SseParser {
    pub fn new() -> SseParser {
        SseParser::default()
    }

    /// Start a new response: pending lines, data and the id buffer are discarded.
    pub fn reset_stream(&mut self) {
        self.line.clear();
        self.last_was_cr = false;
        self.data.clear();
        self.event.clear();
        self.id_buffer = None;
        self.bom_checked = false;
        self.bom_pending.clear();
    }

    /// Feed bytes; returns the events completed by them.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<ParsedEvent> {
        let mut out = Vec::new();
        let joined;
        let mut bytes = bytes;
        if !self.bom_checked && !bytes.is_empty() {
            const BOM: [u8; 3] = [0xef, 0xbb, 0xbf];
            self.bom_pending.extend_from_slice(bytes);
            if self.bom_pending.len() < 3 && BOM.starts_with(&self.bom_pending) {
                return out;
            }
            self.bom_checked = true;
            let mut pending = std::mem::take(&mut self.bom_pending);
            if pending.starts_with(&BOM) {
                pending.drain(..3);
            }
            joined = pending;
            bytes = &joined;
        }
        for &b in bytes {
            if b == b'\n' && self.last_was_cr {
                self.last_was_cr = false;
                continue;
            }
            self.last_was_cr = b == b'\r';
            if b == b'\n' || b == b'\r' {
                let line = String::from_utf8_lossy(&std::mem::take(&mut self.line)).into_owned();
                if let Some(ev) = self.process_line(&line) {
                    out.push(ev);
                }
            } else {
                self.line.push(b);
            }
        }
        out
    }

    fn process_line(&mut self, line: &str) -> Option<ParsedEvent> {
        if line.is_empty() {
            // Dispatch.
            if let Some(id) = self.id_buffer.clone() {
                self.last_event_id = id;
            }
            if self.data.is_empty() {
                self.event.clear();
                return None;
            }
            let mut data = std::mem::take(&mut self.data);
            if data.ends_with('\n') {
                data.pop();
            }
            let event = std::mem::take(&mut self.event);
            return Some(ParsedEvent { event: if event.is_empty() { "message".into() } else { event }, data, id: self.last_event_id.clone() });
        }
        if line.starts_with(':') {
            return None; // comment
        }
        let (field, value) = match line.find(':') {
            Some(i) => {
                let v = &line[i + 1..];
                (&line[..i], v.strip_prefix(' ').unwrap_or(v))
            }
            None => (line, ""),
        };
        match field {
            "event" => self.event = value.to_string(),
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
            }
            "id" => {
                if !value.contains('\0') {
                    self.id_buffer = Some(value.to_string());
                }
            }
            "retry" => {
                if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
                    self.retry = value.parse().ok();
                }
            }
            _ => {}
        }
        None
    }
}

impl EventSource {
    /// Start an EventSource for `url`. `initiator` is the document URL
    /// (origin for CORS, referrer). Returns immediately; events arrive
    /// via `poll`. `waker` (else the fetcher's signal) is called when
    /// an event is queued.
    pub fn connect(fetcher: &Fetcher, url: &Url, with_credentials: bool, referrer: Option<&Url>, client: &Initiator, waker: Option<Waker>) -> Result<EventSource, String> {
        if !url.is_http() {
            return Err(format!("SyntaxError: unsupported EventSource URL scheme '{}'", url.scheme));
        }
        let waker = waker.or_else(|| fetcher.signal.clone().map(|signal| Arc::new(move || signal.notify()) as Waker));
        let shared = Arc::new(Shared { state: AtomicU8::new(CONNECTING), closed: AtomicBool::new(false), lock: Mutex::new(()), close: Condvar::new(), waker });
        let (tx, events) = channel();
        let mut f = fetcher.clone();
        // Streams can be quiet for a long time between events.
        f.timeout = f.timeout.max(Duration::from_secs(120));
        f.idle_timeout = f.idle_timeout.max(f.timeout);
        f.max_body = usize::MAX;
        let sh = shared.clone();
        let u = url.clone();
        let init = referrer.cloned();
        let client = client.clone();
        std::thread::Builder::new()
            .name("rh-eventsource".into())
            .spawn(move || run(f, u, with_credentials, init, client, sh, tx))
            .map_err(|e| e.to_string())?;
        Ok(EventSource { shared, events, url: url.clone(), with_credentials })
    }

    pub fn url(&self) -> &Url {
        &self.url
    }

    pub fn with_credentials(&self) -> bool {
        self.with_credentials
    }

    pub fn ready_state(&self) -> u8 {
        self.shared.state.load(Ordering::SeqCst)
    }

    /// Drain pending events (never blocks).
    pub fn poll(&self) -> Vec<SseEvent> {
        if self.shared.closed.load(Ordering::SeqCst) {
            // Events after close() are not delivered.
            let _ = self.events.try_iter().count();
            return Vec::new();
        }
        self.events.try_iter().collect()
    }

    pub fn next_event(&self, timeout: Duration) -> Option<SseEvent> {
        self.events.recv_timeout(timeout).ok()
    }

    pub fn close(&self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        drop(self.shared.lock.lock().unwrap_or_else(|e| e.into_inner()));
        self.shared.close.notify_all();
        self.shared.state.store(CLOSED, Ordering::SeqCst);
    }
}

impl Drop for EventSource {
    fn drop(&mut self) {
        self.close();
    }
}

fn emit(sh: &Shared, tx: &Sender<SseEvent>, ev: SseEvent) {
    if sh.closed.load(Ordering::SeqCst) {
        return;
    }
    let _ = tx.send(ev);
    if let Some(w) = &sh.waker {
        w();
    }
}

fn run(fetcher: Fetcher, url: Url, with_credentials: bool, referrer: Option<Url>, client: Initiator, sh: Arc<Shared>, tx: Sender<SseEvent>) {
    let mut parser = SseParser::new();
    let mut retry_ms: u64 = 3000;
    let mut current = url.clone();
    loop {
        if sh.closed.load(Ordering::SeqCst) {
            return;
        }
        let mut req = Request::get(current.clone())
            .with_dest(Destination::Empty)
            .with_mode(RequestMode::Cors, if with_credentials { CredentialsMode::Include } else { CredentialsMode::SameOrigin })
            .with_cache_mode(CacheMode::NoStore)
            // `Cache-Control: no-cache` comes with the no-store cache mode; as an author
            // header it would be a non-safelisted one and force a CORS preflight.
            .with_header("Accept", "text/event-stream");
        req.set_client(client.clone());
        req.referer = referrer.clone();
        if !parser.last_event_id.is_empty() {
            req = req.with_header("Last-Event-ID", &parser.last_event_id);
        }
        let reconnect = match fetcher.request_stream(&req) {
            Ok(resp) => {
                if resp.status != 200 {
                    sh.state.store(CLOSED, Ordering::SeqCst);
                    emit(&sh, &tx, SseEvent::Error { reconnecting: false, message: format!("EventSource's response has a status ({}) that is not 200", resp.status) });
                    return;
                }
                if resp.content_type != "text/event-stream" {
                    sh.state.store(CLOSED, Ordering::SeqCst);
                    emit(&sh, &tx, SseEvent::Error { reconnecting: false, message: format!("EventSource's response has a MIME type (\"{}\") that is not \"text/event-stream\"", resp.content_type) });
                    return;
                }
                current = resp.url.clone();
                if sh.closed.load(Ordering::SeqCst) {
                    return;
                }
                sh.state.store(OPEN, Ordering::SeqCst);
                parser.reset_stream();
                emit(&sh, &tx, SseEvent::Open);
                let mut reader = resp.reader;
                let mut buf = [0u8; 16 * 1024];
                loop {
                    if sh.closed.load(Ordering::SeqCst) {
                        return;
                    }
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            for ev in parser.feed(&buf[..n]) {
                                emit(&sh, &tx, SseEvent::Message { event: ev.event, data: ev.data, last_event_id: ev.id, origin: current.origin() });
                            }
                            if let Some(r) = parser.retry.take() {
                                retry_ms = r;
                            }
                        }
                    }
                }
                true
            }
            Err(crate::fetch::FetchError::Cors(m)) => {
                if std::env::var_os("RH_DEBUG_NET").is_some() {
                    eprintln!("[eventsource] {current}: CORS failure: {m}");
                }
                sh.state.store(CLOSED, Ordering::SeqCst);
                emit(&sh, &tx, SseEvent::Error { reconnecting: false, message: m });
                return;
            }
            Err(e) => {
                if std::env::var_os("RH_DEBUG_NET").is_some() {
                    eprintln!("[eventsource] {current}: {e}");
                }
                true
            }
        };
        if !reconnect || sh.closed.load(Ordering::SeqCst) {
            return;
        }
        sh.state.store(CONNECTING, Ordering::SeqCst);
        emit(&sh, &tx, SseEvent::Error { reconnecting: true, message: "connection lost; reconnecting".into() });
        sh.rest(Duration::from_millis(retry_ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_ends_the_wait_before_a_reconnection() {
        let shared = Arc::new(Shared { state: AtomicU8::new(CONNECTING), closed: AtomicBool::new(false), lock: Mutex::new(()), close: Condvar::new(), waker: None });
        let start = std::time::Instant::now();
        shared.rest(Duration::from_millis(30));
        assert!(start.elapsed() >= Duration::from_millis(30));
        let (_, events) = channel();
        let source = EventSource { shared: shared.clone(), events, url: Url::parse_absolute("http://a.test/").unwrap(), with_credentials: false };
        let resting = std::thread::spawn(move || shared.rest(Duration::from_secs(60)));
        std::thread::sleep(Duration::from_millis(20));
        source.close();
        resting.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn parser() {
        let mut p = SseParser::new();
        let evs = p.feed(b"\xef\xbb\xbfdata: hello\r\ndata:world\n\n: comment\nevent: ping\nid: 7\ndata\n\nretry: 1500\n");
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0], ParsedEvent { event: "message".into(), data: "hello\nworld".into(), id: String::new() });
        assert_eq!(evs[1], ParsedEvent { event: "ping".into(), data: String::new(), id: "7".into() });
        assert_eq!(p.retry, Some(1500));
        // Split across feeds and CR line endings.
        let mut p = SseParser::new();
        assert!(p.feed(b"data: a").is_empty());
        let evs = p.feed(b"bc\r\r");
        assert_eq!(evs[0].data, "abc");
        // No data -> no event.
        let mut p = SseParser::new();
        assert!(p.feed(b"event: x\n\n").is_empty());
        let evs = p.feed(b"data: y\n\n");
        assert_eq!(evs[0].event, "message");
        // A byte order mark split across chunks is still dropped.
        let mut p = SseParser::new();
        assert!(p.feed(b"\xef").is_empty());
        let evs = p.feed(b"\xbb\xbfdata:1\n\n");
        assert_eq!(evs[0].data, "1");
        // An id with no dispatch after it does not become the last event ID.
        let mut p = SseParser::new();
        let evs = p.feed(b"data:a\n\nid:t\ndata:b");
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].id, "");
        assert_eq!(p.last_event_id, "");
    }
}
