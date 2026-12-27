//! Record and replay of HTTP exchanges, a test and measurement tool.
//!
//! `RH_NET_RECORD=<dir>` stores every network exchange (one file per method
//! and URL: status, reason, headers, body). The body is stored after the
//! transfer and content codings were decoded, and the headers are kept as
//! received (the HTTP cache stores responses the same way), so a replayed
//! response is already decoded.
//!
//! `RH_NET_REPLAY=<dir>` serves only from such a directory and never opens a
//! connection. A request without an exact match falls back to the same
//! method and URL without the query string, then to the same method and
//! path on any host, then to a network error.
//!
//! Cookies are never stored: `Set-Cookie` and `Set-Cookie2` response headers
//! are dropped on record (request headers are not stored at all). The
//! recording directory and its files are readable by the current user only
//! on Unix. Response bodies are stored, so record only pages you may keep.
//!
//! Both are off unless the variable is set; when off the cost is one
//! `OnceLock` read per exchange.
//!
//! `RH_NET_REPLAY_DELAY="<round trip ms>/<Mbit per s>"` (replay only) puts a
//! virtual network in front of the recording, see [`Network`].

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A recorded exchange.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Recorded {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Responses over this size are not recorded.
const MAX_BODY: usize = 64 << 20;
const MAGIC: &str = "RHREC1";

fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c => o.push(c),
        }
    }
    o
}

fn unescape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            o.push(c);
            continue;
        }
        match it.next() {
            Some('n') => o.push('\n'),
            Some('r') => o.push('\r'),
            Some('t') => o.push('\t'),
            Some(c) => o.push(c),
            None => o.push('\\'),
        }
    }
    o
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    h
}

fn key_exact(method: &str, url: &str) -> String {
    format!("{} {}", method.to_ascii_uppercase(), url)
}

/// The URL up to the query (or fragment).
fn without_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

/// The path of an absolute URL (no query).
fn path_of(url: &str) -> &str {
    let u = without_query(url);
    match u.find("://") {
        Some(i) => match u[i + 3..].find('/') {
            Some(j) => &u[i + 3 + j..],
            None => "/",
        },
        None => u,
    }
}

/// A directory of recorded exchanges.
pub(crate) struct Store {
    dir: PathBuf,
    /// Replay indexes (empty when only recording): exact, without query, path.
    exact: HashMap<String, PathBuf>,
    noquery: HashMap<String, PathBuf>,
    path: HashMap<String, PathBuf>,
    lock: Mutex<()>,
}

impl Store {
    /// Open `dir` for recording (created when missing).
    pub(crate) fn for_recording(dir: &Path) -> Store {
        let _ = std::fs::create_dir_all(dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        Store { dir: dir.to_path_buf(), exact: HashMap::new(), noquery: HashMap::new(), path: HashMap::new(), lock: Mutex::new(()) }
    }

    /// Open `dir` for replay: reads each file's head to build the indexes.
    pub(crate) fn for_replay(dir: &Path) -> Store {
        let mut s = Store { dir: dir.to_path_buf(), exact: HashMap::new(), noquery: HashMap::new(), path: HashMap::new(), lock: Mutex::new(()) };
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "rec")).collect()).unwrap_or_default();
        files.sort();
        for f in files {
            let Ok(file) = std::fs::File::open(&f) else { continue };
            let mut head = Vec::new();
            // The two lines after the magic are the method and the URL.
            let mut r = std::io::BufReader::new(file).take(16 * 1024);
            let mut buf = Vec::new();
            if r.read_to_end(&mut buf).is_err() {
                continue;
            }
            head.extend_from_slice(&buf);
            let text = String::from_utf8_lossy(&head);
            let mut lines = text.lines();
            if lines.next() != Some(MAGIC) {
                continue;
            }
            let (Some(method), Some(url)) = (lines.next(), lines.next()) else { continue };
            let (method, url) = (unescape(method), unescape(url));
            s.exact.insert(key_exact(&method, &url), f.clone());
            s.noquery.entry(key_exact(&method, without_query(&url))).or_insert_with(|| f.clone());
            s.path.entry(key_exact(&method, path_of(&url))).or_insert(f);
        }
        s
    }

    fn file_for(&self, method: &str, url: &str) -> PathBuf {
        self.dir.join(format!("{:016x}.rec", fnv(&key_exact(method, url))))
    }

    /// Store an exchange (the last one for a method and URL wins).
    pub(crate) fn record(&self, method: &str, url: &str, r: &Recorded) {
        let _g = self.lock.lock().unwrap();
        let mut out = Vec::with_capacity(r.body.len() + 512);
        let headers: Vec<&(String, String)> = r.headers.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("set-cookie") && !k.eq_ignore_ascii_case("set-cookie2")).collect();
        let _ = writeln!(out, "{MAGIC}\n{}\n{}\n{}\n{}\n{}", escape(&method.to_ascii_uppercase()), escape(url), r.status, escape(&r.reason), headers.len());
        for (k, v) in headers {
            let _ = writeln!(out, "{}\t{}", escape(k), escape(v));
        }
        let _ = writeln!(out, "{}", r.body.len());
        out.extend_from_slice(&r.body);
        let path = self.file_for(method, url);
        let tmp = path.with_extension("tmp");
        #[cfg(unix)]
        let written = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).and_then(|mut f| f.write_all(&out))
        };
        #[cfg(not(unix))]
        let written = std::fs::write(&tmp, &out);
        if written.is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    /// The recorded exchange for a request, with the fallbacks in the
    /// module docs.
    pub(crate) fn find(&self, method: &str, url: &str) -> Option<Recorded> {
        let url = url.split('#').next().unwrap_or(url);
        let path = self
            .exact
            .get(&key_exact(method, url))
            .or_else(|| self.noquery.get(&key_exact(method, without_query(url))))
            .or_else(|| self.path.get(&key_exact(method, path_of(url))))?;
        load(path)
    }
}

fn load(path: &Path) -> Option<Recorded> {
    let data = std::fs::read(path).ok()?;
    let mut pos = 0usize;
    let mut line = || -> Option<String> {
        let rest = &data[pos..];
        let n = rest.iter().position(|b| *b == b'\n')?;
        let s = String::from_utf8_lossy(&rest[..n]).into_owned();
        pos += n + 1;
        Some(s)
    };
    if line()? != MAGIC {
        return None;
    }
    let _method = line()?;
    let _url = line()?;
    let status: u16 = line()?.parse().ok()?;
    let reason = unescape(&line()?);
    let n: usize = line()?.parse().ok()?;
    let mut headers = Vec::with_capacity(n);
    for _ in 0..n {
        let l = line()?;
        let (k, v) = l.split_once('\t')?;
        headers.push((unescape(k), unescape(v)));
    }
    let len: usize = line()?.parse().ok()?;
    let body = data.get(pos..pos + len)?.to_vec();
    Some(Recorded { status, reason, headers, body })
}

/// Reads a body to its end, then stores the exchange.
pub(crate) struct RecordTee {
    pub inner: Box<dyn Read + Send>,
    buf: Option<Vec<u8>>,
    store: &'static Store,
    method: String,
    url: String,
    status: u16,
    reason: String,
    headers: Vec<(String, String)>,
}

impl RecordTee {
    pub(crate) fn new(inner: Box<dyn Read + Send>, store: &'static Store, method: &str, url: &str, status: u16, reason: &str, headers: &[(String, String)]) -> RecordTee {
        RecordTee { inner, buf: Some(Vec::new()), store, method: method.into(), url: url.into(), status, reason: reason.into(), headers: headers.to_vec() }
    }
}

impl Read for RecordTee {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        match self.inner.read(out) {
            Ok(0) => {
                if let Some(body) = self.buf.take() {
                    self.store.record(&self.method, &self.url, &Recorded { status: self.status, reason: self.reason.clone(), headers: std::mem::take(&mut self.headers), body });
                }
                Ok(0)
            }
            Ok(n) => {
                if let Some(b) = &mut self.buf {
                    if b.len() + n > MAX_BODY {
                        self.buf = None;
                    } else {
                        b.extend_from_slice(&out[..n]);
                    }
                }
                Ok(n)
            }
            Err(e) => {
                self.buf = None;
                Err(e)
            }
        }
    }
}

/// The recording store (`RH_NET_RECORD`).
pub(crate) fn recorder() -> Option<&'static Store> {
    static S: OnceLock<Option<Store>> = OnceLock::new();
    S.get_or_init(|| std::env::var_os("RH_NET_RECORD").filter(|v| !v.is_empty()).map(|d| Store::for_recording(Path::new(&d)))).as_ref()
}

/// The replay store (`RH_NET_REPLAY`).
pub(crate) fn replayer() -> Option<&'static Store> {
    static S: OnceLock<Option<Store>> = OnceLock::new();
    S.get_or_init(|| std::env::var_os("RH_NET_REPLAY").filter(|v| !v.is_empty()).map(|d| Store::for_replay(Path::new(&d)))).as_ref()
}

/// Time for the virtual network; tests inject their own.
pub(crate) trait Clock: Send + Sync {
    /// Time since a fixed origin.
    fn now(&self) -> Duration;
    fn sleep(&self, d: Duration);
}

struct WallClock(Instant);

impl Clock for WallClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// Bytes are handed to the reader in pieces of this size (an HTTP/2 frame).
const PIECE: f64 = 16384.0;

/// One response body on the link: bytes on the wire and how many arrived.
struct Flow {
    id: u64,
    start: f64,
    len: f64,
    got: f64,
}

/// The state of the link and of the connections; times in seconds.
#[derive(Default)]
struct Link {
    at: f64,
    last_id: u64,
    flows: Vec<Flow>,
    /// Per origin: when its connection is ready for requests.
    ready: HashMap<String, f64>,
}

impl Link {
    /// A request at `now`: the id of its body and when its first byte comes.
    /// The first one to an origin connects (TCP, and TLS 1.3 when `secure`),
    /// one round trip each; requests that arrive meanwhile wait for that.
    /// Connections then stay open, without a limit of requests (as HTTP/2).
    fn request(&mut self, now: f64, rtt: f64, origin: &str, secure: bool, len: usize) -> (u64, f64) {
        let ready = *self.ready.entry(origin.to_string()).or_insert(now + rtt * if secure { 2.0 } else { 1.0 });
        let first = ready.max(now) + rtt;
        self.last_id += 1;
        self.flows.push(Flow { id: self.last_id, start: first, len: len as f64, got: 0.0 });
        (self.last_id, first)
    }

    /// The transfers running now: their number, the fewest bytes one still
    /// needs, and when the next one begins.
    fn running(&self) -> (usize, f64, f64) {
        let (mut n, mut left, mut next) = (0, f64::INFINITY, f64::INFINITY);
        for f in &self.flows {
            if f.start > self.at {
                next = next.min(f.start);
            } else if f.got < f.len {
                n += 1;
                left = left.min(f.len - f.got);
            }
        }
        (n, left, next)
    }

    /// Let the bytes arrive up to `to`. All running transfers get the same
    /// share of `rate` (bytes per second) whatever their priority. Bytes
    /// arrive whether or not somebody reads them, as into a socket buffer.
    fn advance(&mut self, to: f64, rate: f64) {
        while self.at < to {
            let (n, left, next) = self.running();
            if n == 0 {
                self.at = next.min(to);
                continue;
            }
            let each = rate / n as f64;
            let end = to.min(next).min(self.at + left / each);
            let got = (end - self.at) * each;
            let at = self.at;
            for f in self.flows.iter_mut().filter(|f| f.start <= at && f.got < f.len) {
                f.got += got;
                if f.len - f.got < 0.5 {
                    f.got = f.len;
                }
            }
            self.at = end;
        }
    }
}

/// A slow network in front of the replay: a round trip per request, two more
/// for a new https connection (one for http), and one bandwidth shared fairly
/// by all bodies. Not modelled: name lookup, slow start, uploads, header
/// bytes, the six connections of HTTP/1.1.
pub(crate) struct Network {
    rtt: f64,
    rate: f64,
    clock: Box<dyn Clock>,
    link: Mutex<Link>,
}

impl Network {
    /// From `"<round trip ms>/<Mbit per s>"`, such as `150/10`.
    fn parse(spec: &str, clock: Box<dyn Clock>) -> Option<Network> {
        let (ms, mbit) = spec.split_once('/')?;
        let (ms, mbit): (f64, f64) = (ms.trim().parse().ok()?, mbit.trim().parse().ok()?);
        if !(ms >= 0.0 && ms <= 60_000.0 && mbit > 0.0 && mbit.is_finite()) {
            return None;
        }
        Some(Network { rtt: ms / 1000.0, rate: mbit * 125_000.0, clock, link: Mutex::new(Link::default()) })
    }

    /// The link, brought up to the present.
    fn link(&self) -> std::sync::MutexGuard<'_, Link> {
        let mut link = self.link.lock().unwrap();
        link.advance(self.clock.now().as_secs_f64(), self.rate);
        link
    }

    /// Send a request whose recorded answer is `headers` and `body`: waits
    /// until the first byte and returns the body as it arrives.
    pub(crate) fn exchange(self: &Arc<Self>, origin: &str, secure: bool, headers: &[(String, String)], body: Vec<u8>) -> Box<dyn Read + Send> {
        // Sized before the request is timed: compressing is not the network.
        let wire = wire_len(headers, &body);
        let (id, first) = {
            let mut link = self.link();
            let now = link.at;
            link.request(now, self.rtt, origin, secure, wire)
        };
        let head = Duration::from_secs_f64(first).saturating_sub(self.clock.now());
        self.clock.sleep(head);
        Box::new(Arriving { net: self.clone(), id, body, pos: 0 })
    }
}

/// The bytes a body took on the wire. The recording holds it decoded: for a
/// compressed one that is the length the server declared, else what gzip
/// makes of it.
fn wire_len(headers: &[(String, String)], body: &[u8]) -> usize {
    fn value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
        headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim())
    }
    if value(headers, "content-encoding").is_none_or(|v| v.is_empty() || v.eq_ignore_ascii_case("identity")) {
        return body.len();
    }
    let declared = value(headers, "content-length").and_then(|v| v.parse::<usize>().ok());
    let packed = declared.or_else(|| {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(body).ok()?;
        Some(gz.finish().ok()?.len())
    });
    packed.unwrap_or(body.len()).min(body.len())
}

/// A body coming through the virtual network.
struct Arriving {
    net: Arc<Network>,
    id: u64,
    body: Vec<u8>,
    pos: usize,
}

impl Read for Arriving {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() || self.pos == self.body.len() {
            return Ok(0);
        }
        loop {
            let wait = {
                let link = self.net.link();
                let Some(f) = link.flows.iter().find(|f| f.id == self.id) else { return Ok(0) };
                let done = f.got >= f.len;
                // Whole pieces only, until the last one.
                let whole = (f.got / PIECE).floor() * PIECE;
                let end = if done { self.body.len() } else { (self.body.len() as f64 * whole / f.len) as usize };
                if end > self.pos {
                    let n = out.len().min(end - self.pos);
                    out[..n].copy_from_slice(&self.body[self.pos..self.pos + n]);
                    self.pos += n;
                    return Ok(n);
                }
                // Until the piece is here, or the shares change before that.
                let (n, left, next) = link.running();
                let need = (whole + PIECE).min(f.len) - f.got;
                let flowing = if n == 0 { f64::INFINITY } else { need.min(left) * n as f64 / self.net.rate };
                flowing.min(next - link.at)
            };
            // The extra microsecond is over a byte: rounding cannot stall.
            let wait = if wait.is_finite() { wait.max(0.0) } else { 0.0 };
            self.net.clock.sleep(Duration::from_secs_f64(wait) + Duration::from_micros(1));
        }
    }
}

impl Drop for Arriving {
    fn drop(&mut self) {
        // A dropped body frees its share of the link.
        if let Ok(mut link) = self.net.link.lock() {
            link.advance(self.net.clock.now().as_secs_f64(), self.net.rate);
            link.flows.retain(|f| f.id != self.id);
        }
    }
}

/// The virtual network (`RH_NET_REPLAY_DELAY`).
pub(crate) fn network() -> Option<&'static Arc<Network>> {
    static S: OnceLock<Option<Arc<Network>>> = OnceLock::new();
    S.get_or_init(|| {
        let spec = std::env::var("RH_NET_REPLAY_DELAY").ok().filter(|v| !v.is_empty())?;
        let net = Network::parse(&spec, Box::new(WallClock(Instant::now())));
        if net.is_none() {
            eprintln!("RH_NET_REPLAY_DELAY: expected <round trip ms>/<Mbit per s>, got {spec:?}");
        }
        net.map(Arc::new)
    })
    .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rh-rec-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn page(body: &str) -> Recorded {
        Recorded { status: 200, reason: "OK".into(), headers: vec![("content-type".into(), "text/html; charset=utf-8".into()), ("x-note".into(), "a\tb\nc\\d".into())], body: body.as_bytes().to_vec() }
    }

    #[test]
    fn record_then_replay_with_fallbacks() {
        let dir = tmp("fallbacks");
        let rec = Store::for_recording(&dir);
        rec.record("GET", "https://pages.test/index.html?a=1", &page("<p>one</p>"));
        rec.record("GET", "https://pages.test/app.js", &Recorded { status: 200, reason: String::new(), headers: vec![], body: vec![0, 1, 2, 255, b'\n', 10] });
        rec.record("POST", "https://pages.test/api", &page("{}"));
        let rep = Store::for_replay(&dir);
        // Exact, with the headers escaped and restored.
        let r = rep.find("get", "https://pages.test/index.html?a=1").unwrap();
        assert_eq!(r, page("<p>one</p>"));
        // Cookies are never stored.
        let mut with_cookie = page("<p>c</p>");
        with_cookie.headers.push(("Set-Cookie".into(), "id=secret".into()));
        rec.record("GET", "https://pages.test/c", &with_cookie);
        let c = Store::for_replay(&dir).find("GET", "https://pages.test/c").unwrap();
        assert!(c.headers.iter().all(|(k, _)| !k.eq_ignore_ascii_case("set-cookie")));
        // Another query string, then another host with the same path.
        assert_eq!(rep.find("GET", "https://pages.test/index.html?a=2&b=3").unwrap().body, b"<p>one</p>");
        assert_eq!(rep.find("GET", "https://cdn.test/index.html").unwrap().body, b"<p>one</p>");
        // Binary body, fragment ignored.
        assert_eq!(rep.find("GET", "https://pages.test/app.js#x").unwrap().body, vec![0, 1, 2, 255, b'\n', 10]);
        // The method must match; unknown paths are a miss.
        assert!(rep.find("GET", "https://pages.test/api").is_none());
        assert!(rep.find("POST", "https://pages.test/api").is_some());
        assert!(rep.find("GET", "https://pages.test/missing").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tee_stores_the_decoded_body_at_the_end() {
        let dir = tmp("tee");
        let store: &'static Store = Box::leak(Box::new(Store::for_recording(&dir)));
        let mut t = RecordTee::new(Box::new(std::io::Cursor::new(b"hello world".to_vec())), store, "GET", "https://pages.test/x", 200, "OK", &[("content-type".into(), "text/plain".into())]);
        let mut buf = [0u8; 4];
        assert!(Store::for_replay(&dir).find("GET", "https://pages.test/x").is_none());
        while t.read(&mut buf).unwrap() > 0 {}
        let got = Store::for_replay(&dir).find("GET", "https://pages.test/x").unwrap();
        assert_eq!(got.body, b"hello world");
        assert_eq!(got.headers[0].0, "content-type");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A clock that only moves when somebody sleeps.
    #[derive(Clone, Default)]
    struct FakeClock(Arc<Mutex<Duration>>);

    impl Clock for FakeClock {
        fn now(&self) -> Duration {
            *self.0.lock().unwrap()
        }
        fn sleep(&self, d: Duration) {
            *self.0.lock().unwrap() += d;
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn virtual_network_charges_round_trips_per_connection() {
        let mut link = Link::default();
        let rtt = 0.1;
        // A new https origin: TCP, TLS, request.
        assert!(close(link.request(0.0, rtt, "https://a.test", true, 1).1, 0.3));
        // While it connects, another request waits for the connection.
        assert!(close(link.request(0.05, rtt, "https://a.test", true, 1).1, 0.3));
        // Then one round trip.
        assert!(close(link.request(1.0, rtt, "https://a.test", true, 1).1, 1.1));
        assert!(close(link.request(1.0, rtt, "http://b.test", false, 1).1, 1.2));
    }

    #[test]
    fn virtual_network_shares_the_bandwidth_fairly() {
        let mut link = Link::default();
        // No round trips, 1000 bytes per second.
        link.request(0.0, 0.0, "https://a.test", true, 1000);
        link.request(0.0, 0.0, "https://b.test", true, 500);
        let got = |l: &Link| l.flows.iter().map(|f| f.got).collect::<Vec<_>>();
        link.advance(0.5, 1000.0);
        assert!(close(got(&link)[0], 250.0) && close(got(&link)[1], 250.0));
        // The short one is done at 1 s, the long one then has the link alone.
        link.advance(1.25, 1000.0);
        assert!(close(got(&link)[0], 750.0) && close(got(&link)[1], 500.0));
        // A later one takes half from its first byte on.
        link.request(1.25, 0.0, "https://a.test", true, 1000);
        link.advance(1.75, 1000.0);
        assert!(close(got(&link)[0], 1000.0) && close(got(&link)[2], 250.0));
    }

    #[test]
    fn virtual_network_body_arrives_in_pieces() {
        let clock = FakeClock::default();
        let net = Arc::new(Network::parse("100/8", Box::new(clock.clone())).unwrap());
        // 8 Mbit/s: 1 000 000 bytes per second.
        let body: Vec<u8> = (0..100_000u32).map(|i| i as u8).collect();
        let mut r = net.exchange("https://a.test", true, &[], body.clone());
        assert!(close(clock.now().as_secs_f64(), 0.3));
        let (mut got, mut buf) = (Vec::new(), vec![0u8; 1 << 20]);
        let n = r.read(&mut buf).unwrap();
        assert_eq!(n, PIECE as usize);
        assert!(close(clock.now().as_secs_f64(), 0.3 + PIECE / 1e6));
        got.extend_from_slice(&buf[..n]);
        r.read_to_end(&mut got).unwrap();
        assert_eq!(got, body);
        assert!(close(clock.now().as_secs_f64(), 0.4));
        // Bytes keep arriving while nobody reads.
        let mut r = net.exchange("https://a.test", true, &[], body.clone());
        clock.sleep(Duration::from_secs(1));
        let t = clock.now();
        assert_eq!(r.read(&mut buf).unwrap(), body.len());
        assert_eq!(clock.now(), t);
    }

    #[test]
    fn virtual_network_spec_and_wire_size() {
        let parse = |s| Network::parse(s, Box::new(FakeClock::default()));
        assert!(parse("150/10").is_some_and(|n| close(n.rtt, 0.15) && close(n.rate, 1_250_000.0)));
        assert!(parse("150").is_none() && parse("150/0").is_none() && parse("-1/10").is_none());
        let h = |v: &[(&str, &str)]| v.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>();
        let body = vec![b'a'; 10_000];
        assert_eq!(wire_len(&h(&[("content-length", "7")]), &body), 10_000);
        assert_eq!(wire_len(&h(&[("content-encoding", "br"), ("content-length", "700")]), &body), 700);
        assert!(wire_len(&h(&[("content-encoding", "gzip")]), &body) < 200);
    }
}
