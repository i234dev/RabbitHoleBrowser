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
//! Both are off unless the variable is set; when off the cost is one
//! `OnceLock` read per exchange.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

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
        let _ = writeln!(out, "{MAGIC}\n{}\n{}\n{}\n{}\n{}", escape(&method.to_ascii_uppercase()), escape(url), r.status, escape(&r.reason), r.headers.len());
        for (k, v) in &r.headers {
            let _ = writeln!(out, "{}\t{}", escape(k), escape(v));
        }
        let _ = writeln!(out, "{}", r.body.len());
        out.extend_from_slice(&r.body);
        let path = self.file_for(method, url);
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, &out).is_ok() {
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
}
