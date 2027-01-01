//! HTTP/1.1 client framing (RFC 9112): request serialization, response
//! head parsing, Content-Length / chunked / close-delimited bodies, and
//! keep-alive hand-back of the connection when a body is fully read.

use crate::transport::Stream;
use crate::url::Url;
use crate::RequestHeaderValue;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::time::{Duration, Instant};

pub struct H1Conn {
    pub(crate) peer: Option<crate::local_network::Peer>,
    pub io: BufReader<Stream>,
    /// Plain-HTTP request through a proxy: absolute-form request target.
    pub via_proxy: bool,
    pub idle_since: Instant,
    /// Served at least one request before (may have gone stale).
    pub reused: bool,
}

impl H1Conn {
    pub(crate) fn from_connected(c: crate::transport::Connected) -> Self {
        let mut conn = Self::new(c.stream, c.via_proxy);
        conn.peer = c.peer;
        conn
    }

    pub fn new(stream: Stream, via_proxy: bool) -> H1Conn {
        H1Conn { peer: None, io: BufReader::with_capacity(32 * 1024, stream), via_proxy, idle_since: Instant::now(), reused: false }
    }
}

/// The request target for a proxy. A user name and password in the URL are
/// not the proxy's business.
pub(crate) fn absolute_target(url: &Url) -> String {
    let mut url = url.without_fragment();
    url.username.clear();
    url.password.clear();
    url.to_string()
}

/// The request target for the server itself.
pub(crate) fn origin_target(url: &Url) -> String {
    let mut target = if url.path.is_empty() { "/".to_string() } else { url.path.clone() };
    if let Some(q) = &url.query {
        target.push('?');
        target.push_str(q);
    }
    target
}

/// A request line has two spaces and one end: no part of it may hold another.
pub(crate) fn check_request_line(target: &str, host: &str) -> io::Result<()> {
    if target.bytes().chain(host.bytes()).any(|b| b <= b' ' || b == 0x7f) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid character in the address of a request"));
    }
    Ok(())
}

/// Serialize and send a request. `headers` must not contain Host,
/// Content-Length or Connection.
pub fn write_request(conn: &mut H1Conn, method: &str, url: &Url, headers: &[(String, RequestHeaderValue)], body: Option<&[u8]>, proxy_auth: Option<&str>) -> io::Result<()> {
    let target = if conn.via_proxy { absolute_target(url) } else { origin_target(url) };
    check_request_line(&target, &url.host_with_port())?;
    let mut buf = Vec::with_capacity(512);
    buf.extend_from_slice(method.as_bytes());
    buf.push(b' ');
    buf.extend_from_slice(target.as_bytes());
    buf.extend_from_slice(b" HTTP/1.1\r\nHost: ");
    buf.extend_from_slice(url.host_with_port().as_bytes());
    buf.extend_from_slice(b"\r\nConnection: keep-alive\r\n");
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("host") || name.eq_ignore_ascii_case("content-length") || name.eq_ignore_ascii_case("connection") {
            continue;
        }
        if !crate::headers::valid_wire_header(name, value.as_bytes()) {
            continue;
        }
        buf.extend_from_slice(name.as_bytes());
        buf.extend_from_slice(b": ");
        buf.extend_from_slice(value.as_bytes());
        buf.extend_from_slice(b"\r\n");
    }
    if let Some(auth) = proxy_auth.filter(|_| conn.via_proxy) {
        buf.extend_from_slice(b"Proxy-Authorization: ");
        buf.extend_from_slice(auth.as_bytes());
        buf.extend_from_slice(b"\r\n");
    }
    match body {
        Some(body) => write!(buf, "Content-Length: {}\r\n", body.len())?,
        None if matches!(method, "POST" | "PUT" | "PATCH") => buf.extend_from_slice(b"Content-Length: 0\r\n"),
        None => {}
    }
    buf.extend_from_slice(b"\r\n");
    let stream = conn.io.get_mut();
    match body {
        Some(b) if b.len() <= 64 * 1024 => {
            buf.extend_from_slice(b);
            stream.write_all(&buf)?;
        }
        Some(b) => {
            stream.write_all(&buf)?;
            stream.write_all(b)?;
        }
        None => stream.write_all(&buf)?,
    }
    stream.flush()
}

/// Parsed response head.
#[derive(Debug)]
pub struct Head {
    pub status: u16,
    /// The reason phrase of the status line.
    pub reason: String,
    pub headers: Vec<(String, String)>,
    /// HTTP/1.0 response (no keep-alive unless asked).
    pub http10: bool,
}

impl Head {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

/// A line of a response head (ending in LF): a CR anywhere but right
/// before that LF, or a NUL byte, makes the response a network error (as
/// in browsers; lenient parsing of them enables response splitting).
fn check_head_line(line: &[u8]) -> io::Result<()> {
    let body = line.strip_suffix(b"\n").unwrap_or(line);
    let body = body.strip_suffix(b"\r").unwrap_or(body);
    if body.iter().any(|&b| b == b'\r' || b == 0) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bare CR or NUL in response head"));
    }
    Ok(())
}

/// The longest response head: blank lines before it, status line and fields.
const MAX_HEAD: usize = 256 * 1024;
/// How many interim responses may come before the final one.
const MAX_INTERIM: usize = 100;
/// How long one head may take from its first byte to its last.
const HEAD_TIME: Duration = Duration::from_secs(60);

/// The lines of one response head, within its limits of size and time.
struct HeadLines<'a> {
    io: &'a mut BufReader<Stream>,
    total: usize,
    time: Duration,
    deadline: Option<Instant>,
}

impl HeadLines<'_> {
    /// Replace `line` by the next one, its LF included. It is shorter when
    /// the connection ends, and then empty.
    fn next(&mut self, line: &mut Vec<u8>) -> io::Result<()> {
        line.clear();
        loop {
            let available = match self.io.fill_buf() {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                r => r?,
            };
            if available.is_empty() {
                return Ok(());
            }
            if Instant::now() > *self.deadline.get_or_insert_with(|| Instant::now() + self.time) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "response head took too long"));
            }
            let end = available.iter().position(|&b| b == b'\n').map(|at| at + 1);
            let n = end.unwrap_or(available.len());
            self.total += n;
            if self.total > MAX_HEAD {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "response head too large"));
            }
            line.extend_from_slice(&available[..n]);
            self.io.consume(n);
            if end.is_some() {
                return Ok(());
            }
        }
    }
}

/// Read a response head, skipping interim 1xx responses (except 101).
/// Returns `Ok(None)` when the connection was closed before any byte.
pub fn read_head(io: &mut BufReader<Stream>) -> io::Result<Option<Head>> {
    Ok(read_head_byte_strings(io)?.map(|mut head| {
        head.headers = crate::headers::native_response_headers(head.headers);
        head
    }))
}

pub(crate) fn read_head_byte_strings(io: &mut BufReader<Stream>) -> io::Result<Option<Head>> {
    read_head_within(io, HEAD_TIME)
}

fn read_head_within(io: &mut BufReader<Stream>, time: Duration) -> io::Result<Option<Head>> {
    fn trim_ows(mut value: &[u8]) -> &[u8] {
        while value.first().is_some_and(|byte| matches!(*byte, b' ' | b'\t')) { value = &value[1..]; }
        while value.last().is_some_and(|byte| matches!(*byte, b' ' | b'\t')) { value = &value[..value.len() - 1]; }
        value
    }

    for _ in 0..=MAX_INTERIM {
        let mut lines = HeadLines { io: &mut *io, total: 0, time, deadline: None };
        let mut line = Vec::new();
        // Status line (tolerate leading blank lines).
        loop {
            lines.next(&mut line)?;
            if line.is_empty() {
                if lines.total == 0 {
                    return Ok(None);
                }
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed in response head"));
            }
            // Stray CRLFs between responses are skipped; a bare LF, or any other
            // leading whitespace, is not part of a valid status line.
            if line != b"\r\n" {
                break;
            }
        }
        check_head_line(&line)?;
        let status_line = String::from_utf8_lossy(&line).trim_end().to_string();
        let mut parts = status_line.splitn(3, ' ');
        let version = parts.next().unwrap_or("");
        if !version.starts_with("HTTP/") {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("bad status line: {status_line:.80}")));
        }
        // `HTTP/1.x`, one SP, a status code of one to three digits and then
        // SP (and the reason phrase) or the end of the line.
        let version_ok = version.len() == 8 && version.starts_with("HTTP/") && version.as_bytes()[5].is_ascii_digit() && version.as_bytes()[6] == b'.' && version.as_bytes()[7].is_ascii_digit();
        if !version_ok {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("bad status line: {status_line:.80}")));
        }
        let code = parts.next().unwrap_or("");
        if code.is_empty() || code.len() > 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad status code"));
        }
        let status: u16 = code.parse().map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad status code"))?;
        let reason = parts.next().unwrap_or("").to_string();
        let mut headers: Vec<(String, String)> = Vec::new();
        loop {
            lines.next(&mut line)?;
            if line.is_empty() {
                // A close after the status line ends the head, as in
                // browsers (servers and `.asis` files omit the blank line).
                break;
            }
            check_head_line(&line)?;
            let line = line.strip_suffix(b"\n").unwrap_or(&line);
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                break;
            }
            if matches!(line[0], b' ' | b'\t') {
                // Obsolete line folding still preserves each value octet; with
                // no header to continue, the line is invalid.
                let Some(last) = headers.last_mut() else {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "response header line starts with whitespace"));
                };
                last.1.push(' ');
                last.1.push_str(&crate::headers::byte_string(trim_ows(line)));
                continue;
            }
            // Every other line is `name: value` with a token as the name.
            let Some(colon) = line.iter().position(|&byte| byte == b':') else {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "response header line without a colon"));
            };
            let name = &line[..colon];
            let token = |b: &u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(b);
            if name.is_empty() || !name.iter().all(token) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid response header name"));
            }
            let name = String::from_utf8_lossy(name).to_ascii_lowercase();
            let value = crate::headers::byte_string(trim_ows(&line[colon + 1..]));
            headers.push((name, value));
        }
        if (100..200).contains(&status) && status != 101 {
            continue;
        }
        return Ok(Some(Head { status, reason, headers, http10: version == "HTTP/1.0" }));
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, "too many interim responses"))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Framing {
    Empty,
    Length(u64),
    Chunked,
    Close,
}

/// How the body of `head` (answering `method`) is delimited.
pub fn framing(method: &str, head: &Head) -> Framing {
    if method == "HEAD" || head.status == 204 || head.status == 304 || (100..200).contains(&head.status) {
        return Framing::Empty;
    }
    if let Some(te) = head.get("transfer-encoding") {
        if te.to_ascii_lowercase().split(',').any(|t| t.trim_matches([' ', '\t']) == "chunked") {
            return Framing::Chunked;
        }
        return Framing::Close;
    }
    if let Some(cl) = head.get("content-length") {
        // Duplicate identical values ("5, 5") are tolerated.
        let first = cl.split(',').next().unwrap_or("").trim_matches([' ', '\t']);
        if let Ok(n) = first.parse::<u64>() {
            return if n == 0 { Framing::Empty } else { Framing::Length(n) };
        }
    }
    Framing::Close
}

/// Whether the connection may be reused after this response.
pub fn keep_alive(head: &Head, framing: Framing) -> bool {
    if framing == Framing::Close {
        return false;
    }
    let conn = head.get("connection").map(|c| c.to_ascii_lowercase()).unwrap_or_default();
    if head.http10 {
        conn.contains("keep-alive")
    } else {
        !conn.split(',').any(|t| t.trim_matches([' ', '\t']) == "close")
    }
}

type DoneFn = Box<dyn FnOnce(Option<H1Conn>) + Send>;

/// Response body reader; hands the connection back via `on_done` once
/// the body is complete (or `None` if it must not be reused).
pub struct H1Body {
    conn: Option<H1Conn>,
    framing: Framing,
    /// Bytes left in the current chunk / body.
    remaining: u64,
    /// Chunked: need to read the next chunk-size line.
    need_size: bool,
    finished: bool,
    reusable: bool,
    on_done: Option<DoneFn>,
}

impl H1Body {
    pub fn new(conn: H1Conn, framing: Framing, reusable: bool, on_done: DoneFn) -> H1Body {
        let remaining = match framing {
            Framing::Length(n) => n,
            _ => 0,
        };
        let mut b = H1Body { conn: Some(conn), framing, remaining, need_size: true, finished: false, reusable, on_done: Some(on_done) };
        if framing == Framing::Empty {
            b.finish(true);
        }
        b
    }

    fn finish(&mut self, clean: bool) {
        self.finished = true;
        if let Some(done) = self.on_done.take() {
            let conn = self.conn.take().filter(|_| clean && self.reusable).map(|mut c| {
                c.idle_since = Instant::now();
                c.reused = true;
                c
            });
            done(conn);
        }
    }

    fn read_line(io: &mut BufReader<Stream>) -> io::Result<String> {
        let mut line = Vec::new();
        let n = io.by_ref().take(4096).read_until(b'\n', &mut line)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed in chunked body"));
        }
        Ok(String::from_utf8_lossy(&line).trim().to_string())
    }

    fn read_inner(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished || buf.is_empty() {
            return Ok(0);
        }
        let io = &mut self.conn.as_mut().ok_or_else(|| io::Error::new(io::ErrorKind::Other, "connection gone"))?.io;
        match self.framing {
            Framing::Empty => Ok(0),
            Framing::Close => {
                let n = io.read(buf)?;
                if n == 0 {
                    self.finish(false);
                }
                Ok(n)
            }
            Framing::Length(_) => {
                let want = buf.len().min(self.remaining.min(usize::MAX as u64) as usize);
                let n = io.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed before end of body"));
                }
                self.remaining -= n as u64;
                if self.remaining == 0 {
                    self.finish(true);
                }
                Ok(n)
            }
            Framing::Chunked => {
                if self.need_size {
                    let line = Self::read_line(io)?;
                    let size_str = line.split(';').next().unwrap_or("").trim();
                    let size = u64::from_str_radix(size_str, 16).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, format!("bad chunk size {line:.40}")))?;
                    if size == 0 {
                        // Trailers until a blank line.
                        loop {
                            let t = Self::read_line(io)?;
                            if t.is_empty() {
                                break;
                            }
                        }
                        self.finish(true);
                        return Ok(0);
                    }
                    self.remaining = size;
                    self.need_size = false;
                }
                let want = buf.len().min(self.remaining.min(usize::MAX as u64) as usize);
                let n = io.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed in chunk"));
                }
                self.remaining -= n as u64;
                if self.remaining == 0 {
                    let crlf = Self::read_line(io)?;
                    if !crlf.is_empty() {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "missing CRLF after chunk"));
                    }
                    self.need_size = true;
                }
                Ok(n)
            }
        }
    }
}

impl Read for H1Body {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.read_inner(buf) {
            Ok(0) if !self.finished && self.framing == Framing::Chunked => {
                // A zero-size chunk was consumed by read_inner; report EOF.
                Ok(0)
            }
            Err(e) => {
                self.finished = true;
                self.reusable = false;
                if let Some(done) = self.on_done.take() {
                    done(None);
                }
                Err(e)
            }
            r => r,
        }
    }
}

impl Drop for H1Body {
    fn drop(&mut self) {
        if let Some(done) = self.on_done.take() {
            // Body not fully read: the connection cannot be reused.
            done(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn serve_once(response: impl AsRef<[u8]> + Send + 'static) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            // A refused response is not read to its end.
            let _ = s.write_all(response.as_ref());
        });
        port
    }

    #[test]
    fn a_request_line_holds_no_control_characters_or_spaces() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let own = Url::parse_absolute(&format!("http://127.0.0.1:{port}/x?y")).unwrap();
        let sent = |via_proxy: bool, change: &dyn Fn(&mut Url)| {
            let c = crate::transport::connect("http", "127.0.0.1", port, crate::transport::Alpn::Http1, std::time::Duration::from_secs(5)).unwrap();
            let (mut server, _) = listener.accept().unwrap();
            let mut url = own.clone();
            change(&mut url);
            let mut conn = H1Conn::new(c.stream, via_proxy);
            let result = write_request(&mut conn, "GET", &url, &[], None, None);
            drop(conn);
            let mut text = String::new();
            server.read_to_string(&mut text).unwrap();
            assert_eq!(result.is_ok(), !text.is_empty());
            text
        };
        assert!(sent(false, &|_| ()).starts_with("GET /x?y HTTP/1.1\r\n"));
        for via_proxy in [false, true] {
            for bad in [" ", "\r\n", "\t", "\0", "\x7f"] {
                assert_eq!(sent(via_proxy, &|url| url.path = format!("/a{bad}b")), "", "{bad:?}");
                assert_eq!(sent(via_proxy, &|url| url.query = Some(format!("a{bad}b"))), "", "{bad:?}");
                assert_eq!(sent(via_proxy, &|url| url.host = format!("a{bad}b")), "", "{bad:?}");
            }
        }
    }

    fn get(port: u16) -> (Head, Vec<u8>, bool) {
        let c = crate::transport::connect("http", "127.0.0.1", port, crate::transport::Alpn::Http1, Duration::from_secs(5)).unwrap();
        let mut conn = H1Conn::new(c.stream, false);
        let url = Url::parse_absolute(&format!("http://127.0.0.1:{port}/x")).unwrap();
        write_request(&mut conn, "GET", &url, &[], None, None).unwrap();
        let head = read_head(&mut conn.io).unwrap().unwrap();
        let fr = framing("GET", &head);
        let ka = keep_alive(&head, fr);
        let returned = Arc::new(Mutex::new(false));
        let r2 = returned.clone();
        let mut body = H1Body::new(conn, fr, ka, Box::new(move |c| *r2.lock().unwrap() = c.is_some()));
        let mut out = Vec::new();
        body.read_to_end(&mut out).unwrap();
        drop(body);
        let r = *returned.lock().unwrap();
        (head, out, r)
    }

    #[test]
    fn chunked_with_trailers_and_interim() {
        let port = serve_once(b"HTTP/1.1 103 Early Hints\r\nLink: </a.css>\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nX-Folded: a\r\n b\r\n\r\n5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nTrailer: x\r\n\r\n");
        let (head, body, reused) = get(port);
        assert_eq!(head.status, 200);
        assert_eq!(head.get("x-folded"), Some("a b"));
        assert_eq!(body, b"hello world");
        assert!(reused);
    }

    #[test]
    fn content_length_and_close() {
        let port = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabcEXTRA");
        let (_, body, reused) = get(port);
        assert_eq!(body, b"abc");
        assert!(reused);
        let port = serve_once(b"HTTP/1.0 200 OK\r\n\r\nuntil close");
        let (head, body, reused) = get(port);
        assert!(head.http10);
        assert_eq!(body, b"until close");
        assert!(!reused);
    }

    #[test]
    fn close_after_header_lines_ends_the_head() {
        let port = serve_once(b"HTTP/1.1 444 HI\ndouble-trouble:\ndouble-trouble:\n");
        let (head, body, _) = get(port);
        assert_eq!(head.status, 444);
        assert_eq!(head.headers, vec![("double-trouble".to_string(), String::new()), ("double-trouble".to_string(), String::new())]);
        assert!(body.is_empty());
    }

    #[test]
    fn bare_cr_or_nul_in_head_is_an_error() {
        assert!(check_head_line(b"HTTP/1.1 200 OK\r\n").is_ok());
        assert!(check_head_line(b"X: y\n").is_ok());
        assert!(check_head_line(b"HTTP/1.1 200 OK\r\r\n").is_err());
        assert!(check_head_line(b"X: a\rb\r\n").is_err());
        assert!(check_head_line(b"X: a\0b\r\n").is_err());
    }

    fn head_result(response: impl AsRef<[u8]> + Send + 'static) -> io::Result<Option<Head>> {
        let port = serve_once(response);
        let c = crate::transport::connect("http", "127.0.0.1", port, crate::transport::Alpn::Http1, Duration::from_secs(5)).unwrap();
        let mut conn = H1Conn::new(c.stream, false);
        let url = Url::parse_absolute(&format!("http://127.0.0.1:{port}/x")).unwrap();
        write_request(&mut conn, "GET", &url, &[], None, None).unwrap();
        read_head(&mut conn.io)
    }

    #[test]
    fn malformed_heads_are_network_errors() {
        for bad in [
            &b"\nHTTP/1.1 200 OK\r\nA: b\r\n\r\n"[..],
            b"HTTP/1.1 1000 BOO\nA: b\n\n",
            b"HTTP/1.1 0200 BOO\nA: b\n\n",
            b"HTTP/1.1 200\tOK\r\nA: b\r\n\r\n",
            b"HTTP/1.1  200 OK\r\nA: b\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nA\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nA : b\r\n\r\n",
            b"HTTP/1.1 200 OK\r\n A: b\r\n\r\n",
        ] {
            assert!(head_result(bad).is_err(), "{:?}", String::from_utf8_lossy(bad));
        }
        let head = head_result(b"HTTP/1.1 77 HI\r\nA: b\r\n c\r\n\r\n").unwrap().unwrap();
        assert_eq!((head.status, head.reason.as_str()), (77, "HI"));
        assert_eq!(head.get("a"), Some("b c"));
    }

    #[test]
    fn a_head_has_a_limit_of_256_kib_in_all() {
        // `long` fills the head up to `size` bytes.
        type Part = fn(usize) -> String;
        let heads: [(&str, &str, Part, &str); 3] = [
            ("blank lines", "", |n| "\r\n".repeat(n / 2), "HTTP/1.1 200 OK!\r\nA: b\r\n\r\n"),
            ("status line", "HTTP/1.1 200 ", |n| "x".repeat(n), "\r\nA: b\r\n\r\n"),
            ("field", "HTTP/1.1 200 OK\r\nA: b\r\nC: ", |n| "x".repeat(n), "\r\n\r\n"),
        ];
        for (name, before, long, after) in heads {
            let head = |size: usize| [before, &long(size - before.len() - after.len()), after].concat();
            let allowed = head(MAX_HEAD);
            assert_eq!(allowed.len(), MAX_HEAD, "{name}");
            let read = head_result(allowed).unwrap_or_else(|e| panic!("{name}: {e}")).unwrap();
            assert_eq!((read.status, read.get("a")), (200, Some("b")), "{name}");
            assert_eq!(head_result(head(MAX_HEAD + 2)).unwrap_err().kind(), io::ErrorKind::InvalidData, "{name}");
        }
    }

    #[test]
    fn interim_responses_are_limited() {
        let after = |interim: usize| "HTTP/1.1 102 Processing\r\n\r\n".repeat(interim) + "HTTP/1.1 200 OK\r\n\r\n";
        assert_eq!(head_result(after(MAX_INTERIM)).unwrap().unwrap().status, 200);
        assert_eq!(head_result(after(MAX_INTERIM + 1)).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_head_has_a_limit_of_time() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            // The time counts from the first byte.
            std::thread::sleep(Duration::from_millis(600));
            s.write_all(b"HTTP/1.1 200 OK\r\n\r\nHTTP/1.1 200 OK\r\n").unwrap();
            for _ in 0..200 {
                std::thread::sleep(Duration::from_millis(50));
                if s.write_all(b"A: b\r\n").is_err() {
                    break;
                }
            }
        });
        let c = crate::transport::connect("http", "127.0.0.1", port, crate::transport::Alpn::Http1, Duration::from_secs(5)).unwrap();
        let mut conn = H1Conn::new(c.stream, false);
        let limit = Duration::from_millis(500);
        assert_eq!(read_head_within(&mut conn.io, limit).unwrap().unwrap().status, 200);
        assert_eq!(read_head_within(&mut conn.io, limit).unwrap_err().kind(), io::ErrorKind::TimedOut);
        drop(conn);
        server.join().unwrap();
    }
}
