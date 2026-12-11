//! Opaque Response Blocking (ORB, the Fetch standard's successor of
//! Chromium's CORB): a cross-origin response that a `no-cors` request got must
//! not reach the page when its type is one a page cannot use but could steal
//! (HTML, XML, JSON, documents), because the bytes would sit in the renderer's
//! memory even though scripts cannot read an opaque response.
//!
//! This module is pure (no I/O except [`gate`], which reads the first bytes of
//! a body). The decision has two steps:
//!
//! 1. [`classify_head`], from the request and the response head (status,
//!    `Content-Type`, `X-Content-Type-Options`, `Content-Range`): allow, block,
//!    or look at the first bytes;
//! 2. [`classify_body`], from the first [`SNIFF_WINDOW`] bytes: HTML, XML and
//!    JSON (with the anti-hijacking prefixes `)]}'`, `{}&&`, `{} &&`,
//!    `for(;;);`) are blocked, everything else is allowed.
//!
//! Where it applies: a request whose mode is `no-cors`, or one made without a
//! mode by an element (`<img>`, `<script>`, `<link rel=stylesheet>`, `<audio>`,
//! `<video>`, fonts), whose response (anywhere along its redirects) is
//! cross-origin to the request's initiator. Navigations (`document`, `frame`,
//! `iframe`) and `cors`/`same-origin` requests are never touched.
//!
//! The rules, by the response's `Content-Type`:
//!
//! - documents and archives (PDF, zip, gzip, office, `text/csv`,
//!   `text/event-stream`, protobuf, multipart): blocked;
//! - HTML, XML (also `+xml`, not `image/svg+xml`) and JSON (also `+json`):
//!   blocked with `nosniff`, with a non-2xx status or when partial; otherwise
//!   blocked if the body looks like HTML, XML or JSON, or is empty (a mislabeled
//!   image or script passes, as in CORB);
//! - `text/plain` and unknown types: blocked with `nosniff` or an error
//!   status; otherwise blocked only if the body looks like HTML, XML or JSON;
//! - no `Content-Type`: allowed, but with `nosniff` only an image, audio or
//!   video signature passes;
//! - JavaScript, images, audio, video, fonts and wasm: allowed unless the
//!   body starts with a JSON anti-hijacking prefix; a 206 range of an image or
//!   media response is allowed only when it starts at byte 0 or an earlier
//!   range of the same URL was allowed;
//! - CSS: allowed.
//!
//! What blocking means here: the request fails with a network error. A
//! `fetch(url, {mode: "no-cors"})` rejects with a `TypeError` and an element
//! fires `error`; no head and no body byte reaches the page. (Chromium's CORB
//! instead returned an empty body with the headers stripped; the ORB
//! specification uses the network error.)
//!
//! Differences from the ORB specification: it is an allowlist there (a
//! `text/plain` or font response is blocked; here it passes unless it looks
//! like HTML, XML or JSON, as in CORB, which is what real sites need); scripts
//! are not validated by a JavaScript parse (a script labeled as HTML passes
//! when its start is not HTML); the JSON check scans syntax in the first window
//! instead of parsing the whole body; and for a script a leading `<!--` is not
//! taken for HTML (HTML/JavaScript polyglots).
//!
//! `RH_ORB=1` makes thread mode (where the browser and the page are one
//! process) apply [`gate`] to its own responses, so the behavior can be tested
//! without renderer processes.

use crate::cors::RequestMode;
use crate::fetch::Destination;
use crate::url::Url;
use std::io::{self, Read};

/// Bytes of the body looked at when the type alone is not enough.
pub const SNIFF_WINDOW: usize = 1024;

/// What to look for in the first bytes of a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sniff {
    /// An HTML or XML label: block if the body looks like HTML, XML or JSON,
    /// or is empty.
    Markup,
    /// A JSON label: as `Markup`, and any JSON value counts.
    Json,
    /// Plain text or an unknown label: block if it looks like HTML, XML or JSON.
    Ambiguous,
    /// A type that is fine by its label: block only a JSON anti-hijacking prefix.
    Breaker,
    /// No label and `nosniff`: allow only an image, audio or video signature.
    Media,
}

/// The answer of the head check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadVerdict {
    Allow,
    Block,
    /// Decide from the first bytes ([`classify_body`]).
    Sniff(Sniff),
}

/// Allow or block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Block,
}

/// What the check needs to know about a request and its response.
#[derive(Debug, Clone, Copy)]
pub struct Meta<'a> {
    pub mode: Option<RequestMode>,
    pub dest: Destination,
    /// The request's origin (initiator, else the referer); None: unknown
    /// (counts as cross-origin).
    pub initiator: Option<&'a Url>,
    /// Every URL of the redirect chain, the last one is the response's.
    pub url_list: &'a [Url],
    pub status: u16,
    /// Response headers with lower-cased names.
    pub headers: &'a [(String, String)],
}

/// The kinds of `Content-Type` ORB tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Html,
    Json,
    Xml,
    /// Documents and archives: never something a no-cors consumer can use.
    Document,
    PlainText,
    Js,
    Css,
    Image,
    Media,
    Font,
    Wasm,
    /// Any other type.
    Other,
    /// No usable `Content-Type`.
    Missing,
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn is_js(essence: &str) -> bool {
    matches!(
        essence,
        "text/javascript" | "application/javascript" | "application/x-javascript" | "text/ecmascript" | "application/ecmascript" | "application/x-ecmascript" | "text/jscript" | "text/livescript" | "text/x-javascript" | "text/x-ecmascript"
    ) || essence.strip_prefix("text/javascript").is_some_and(|rest| matches!(rest, "1.0" | "1.1" | "1.2" | "1.3" | "1.4" | "1.5"))
}

fn kind_of(headers: &[(String, String)]) -> Kind {
    let Some(value) = header(headers, "content-type") else { return Kind::Missing };
    let essence = value.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if essence.is_empty() || !essence.contains('/') {
        return Kind::Missing;
    }
    let e = essence.as_str();
    if is_js(e) {
        return Kind::Js;
    }
    match e {
        "text/html" | "application/xhtml+xml" => return Kind::Html,
        "text/css" => return Kind::Css,
        "text/plain" => return Kind::PlainText,
        "text/xml" | "application/xml" => return Kind::Xml,
        "text/json" | "application/json" => return Kind::Json,
        "application/wasm" => return Kind::Wasm,
        "application/ogg" => return Kind::Media,
        "image/svg+xml" => return Kind::Image,
        "application/vnd.ms-fontobject" => return Kind::Font,
        // A DASH manifest is an XML document a media element's player fetches.
        "application/dash+xml" => return Kind::Other,
        "application/pdf" | "application/zip" | "application/x-zip-compressed" | "application/gzip" | "application/x-gzip" | "application/x-rar-compressed" | "application/vnd.rar" | "application/x-7z-compressed" | "application/msword" | "application/rtf"
        | "application/x-protobuf" | "multipart/byteranges" | "multipart/signed" | "text/csv" | "text/event-stream" => return Kind::Document,
        _ => {}
    }
    if e.ends_with("+json") {
        return Kind::Json;
    }
    if e.ends_with("+xml") {
        return Kind::Xml;
    }
    if e.starts_with("image/") {
        return Kind::Image;
    }
    if e.starts_with("audio/") || e.starts_with("video/") {
        return Kind::Media;
    }
    if e.starts_with("font/") || e.starts_with("application/font-") || e.starts_with("application/x-font-") {
        return Kind::Font;
    }
    if e.starts_with("application/vnd.ms-") || e.starts_with("application/vnd.openxmlformats-officedocument.") || e.starts_with("application/vnd.oasis.opendocument.") {
        return Kind::Document;
    }
    Kind::Other
}

fn is_nosniff(headers: &[(String, String)]) -> bool {
    // The first comma-separated value of the first header (Fetch "determine nosniff").
    header(headers, "x-content-type-options").is_some_and(|v| v.split(',').next().unwrap_or("").trim().eq_ignore_ascii_case("nosniff"))
}

/// First byte of a `Content-Range: bytes a-b/c` value; None when absent or malformed.
fn range_start(headers: &[(String, String)]) -> Option<u64> {
    let v = header(headers, "content-range")?.trim();
    let rest = v.strip_prefix("bytes")?.trim_start();
    rest.split('-').next()?.trim().parse().ok()
}

fn origins_differ(a: &Url, b: &Url) -> bool {
    let (a, b) = (a.origin(), b.origin());
    a == "null" || b == "null" || a != b
}

/// Does ORB look at this response at all?
pub fn applies(meta: &Meta) -> bool {
    if meta.dest.is_navigation() {
        return false;
    }
    let element = match meta.mode {
        Some(RequestMode::NoCors) => true,
        // An element load made without a Fetch mode is a no-cors load.
        None => matches!(meta.dest, Destination::Image | Destination::Style | Destination::Script | Destination::Audio | Destination::Video | Destination::Font),
        Some(_) => false,
    };
    if !element {
        return false;
    }
    // Cross-origin to the initiator anywhere along the redirect chain (the
    // response is then opaque even if the chain came back).
    match meta.initiator {
        None => !meta.url_list.is_empty(),
        Some(init) => meta.url_list.iter().any(|u| origins_differ(init, u)),
    }
}

/// The check on the head. `prior_range_allowed`: an earlier response for the
/// same URL passed the check as a media response (lets later 206 ranges of an
/// image or media response through, since they do not start at byte 0).
pub fn classify_head(meta: &Meta, prior_range_allowed: bool) -> HeadVerdict {
    let kind = kind_of(meta.headers);
    let nosniff = is_nosniff(meta.headers);
    let ok = (200..300).contains(&meta.status);
    let partial = meta.status == 206;
    let from_start = range_start(meta.headers) == Some(0);
    match kind {
        Kind::Document => HeadVerdict::Block,
        Kind::Html | Kind::Xml | Kind::Json => {
            if nosniff || !ok || partial {
                HeadVerdict::Block
            } else if kind == Kind::Json {
                HeadVerdict::Sniff(Sniff::Json)
            } else {
                HeadVerdict::Sniff(Sniff::Markup)
            }
        }
        Kind::PlainText | Kind::Other => {
            if (nosniff && kind == Kind::PlainText) || !ok {
                HeadVerdict::Block
            } else if partial && !from_start {
                // The window would not be the start of the document.
                if prior_range_allowed && matches!(meta.dest, Destination::Audio | Destination::Video | Destination::Image) { HeadVerdict::Allow } else { HeadVerdict::Block }
            } else {
                HeadVerdict::Sniff(Sniff::Ambiguous)
            }
        }
        Kind::Missing => {
            if nosniff {
                HeadVerdict::Sniff(Sniff::Media)
            } else {
                HeadVerdict::Allow
            }
        }
        Kind::Css => HeadVerdict::Allow,
        Kind::Image | Kind::Media if partial && !from_start && !prior_range_allowed => HeadVerdict::Block,
        Kind::Js | Kind::Image | Kind::Media | Kind::Font | Kind::Wasm => HeadVerdict::Sniff(Sniff::Breaker),
    }
}

fn skip_ws_bom(b: &[u8]) -> &[u8] {
    let b = b.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(b);
    let n = b.iter().take_while(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n' | 0x0c)).count();
    &b[n..]
}

fn starts_with_ci(b: &[u8], p: &[u8]) -> bool {
    b.len() >= p.len() && b[..p.len()].eq_ignore_ascii_case(p)
}

/// Does the text start like an HTML document? (Chromium's `SniffForHTML`:
/// leading comments are skipped; a comment that does not end in the window
/// counts as HTML.) With `script`, a leading `<!--` is not HTML: it is also
/// the start of a JavaScript line comment, and HTML/JavaScript polyglots
/// exist.
pub fn sniffs_as_html(bytes: &[u8], script: bool) -> bool {
    const TAGS: [&[u8]; 16] = [
        b"<!doctype html", b"<html", b"<head", b"<script", b"<iframe", b"<h1", b"<div", b"<font", b"<table", b"<a", b"<style", b"<title", b"<b", b"<body", b"<br", b"<p",
    ];
    let mut rest = skip_ws_bom(bytes);
    loop {
        if starts_with_ci(rest, b"<!--") {
            if script {
                return false;
            }
            // The search starts inside the opener so that `<!-->` is a comment.
            match rest.windows(3).skip(2).position(|w| w == b"-->") {
                Some(at) => {
                    rest = skip_ws_bom(&rest[at + 2 + 3..]);
                    continue;
                }
                None => return true,
            }
        }
        return TAGS.iter().any(|t| starts_with_ci(rest, t) && rest.get(t.len()).is_some_and(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n' | 0x0c | b'>' | b'/')));
    }
}

/// Does the text start like an XML document?
pub fn sniffs_as_xml(bytes: &[u8]) -> bool {
    starts_with_ci(skip_ws_bom(bytes), b"<?xml")
}

/// A JSON anti-hijacking prefix (what servers put before JSON so that a
/// `<script>` cannot read it).
pub fn has_json_breaker(bytes: &[u8]) -> bool {
    let rest = skip_ws_bom(bytes);
    rest.starts_with(b")]}'") || rest.starts_with(b"{}&&") || rest.starts_with(b"{} &&") || rest.starts_with(b"for(;;);")
}

/// Result of scanning JSON: a value ended, the window ended inside a valid
/// prefix, or a syntax error.
#[derive(Debug, PartialEq, Eq)]
enum Scan {
    Done(usize),
    Truncated,
    Invalid,
}

fn json_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

fn json_string(b: &[u8], mut i: usize) -> Scan {
    // b[i] is the opening quote.
    i += 1;
    while i < b.len() {
        match b[i] {
            b'"' => return Scan::Done(i + 1),
            b'\\' => {
                if i + 1 >= b.len() {
                    return Scan::Truncated;
                }
                i += 2;
            }
            c if c < 0x20 => return Scan::Invalid,
            _ => i += 1,
        }
    }
    Scan::Truncated
}

fn json_value(b: &[u8], i: usize, depth: usize) -> Scan {
    if depth > 64 {
        // Deeply nested: treat as JSON, which is what it is in all likelihood.
        return Scan::Truncated;
    }
    let i = json_ws(b, i);
    let Some(&c) = b.get(i) else { return Scan::Truncated };
    match c {
        b'"' => json_string(b, i),
        b'-' | b'0'..=b'9' => {
            let mut j = i + 1;
            while j < b.len() && matches!(b[j], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
                j += 1;
            }
            if j >= b.len() {
                Scan::Truncated
            } else {
                Scan::Done(j)
            }
        }
        b't' | b'f' | b'n' => {
            let lit: &[u8] = match c {
                b't' => b"true",
                b'f' => b"false",
                _ => b"null",
            };
            let have = &b[i..];
            if have.len() < lit.len() {
                if lit.starts_with(have) { Scan::Truncated } else { Scan::Invalid }
            } else if &have[..lit.len()] == lit {
                Scan::Done(i + lit.len())
            } else {
                Scan::Invalid
            }
        }
        b'[' => {
            let mut j = json_ws(b, i + 1);
            if j >= b.len() {
                return Scan::Truncated;
            }
            if b[j] == b']' {
                return Scan::Done(j + 1);
            }
            loop {
                match json_value(b, j, depth + 1) {
                    Scan::Done(end) => j = json_ws(b, end),
                    other => return other,
                }
                match b.get(j) {
                    None => return Scan::Truncated,
                    Some(b',') => j += 1,
                    Some(b']') => return Scan::Done(j + 1),
                    Some(_) => return Scan::Invalid,
                }
            }
        }
        b'{' => {
            let mut j = json_ws(b, i + 1);
            if j >= b.len() {
                return Scan::Truncated;
            }
            if b[j] == b'}' {
                return Scan::Done(j + 1);
            }
            loop {
                j = json_ws(b, j);
                match b.get(j) {
                    None => return Scan::Truncated,
                    Some(b'"') => {}
                    Some(_) => return Scan::Invalid,
                }
                match json_string(b, j) {
                    Scan::Done(end) => j = json_ws(b, end),
                    other => return other,
                }
                match b.get(j) {
                    None => return Scan::Truncated,
                    Some(b':') => j += 1,
                    Some(_) => return Scan::Invalid,
                }
                match json_value(b, j, depth + 1) {
                    Scan::Done(end) => j = json_ws(b, end),
                    other => return other,
                }
                match b.get(j) {
                    None => return Scan::Truncated,
                    Some(b',') => j += 1,
                    Some(b'}') => return Scan::Done(j + 1),
                    Some(_) => return Scan::Invalid,
                }
            }
        }
        _ => Scan::Invalid,
    }
}

/// Does the text start like a JSON object or array, or carry a JSON
/// anti-hijacking prefix? An object or array counts when it is valid as far as
/// the window goes.
pub fn sniffs_as_json(bytes: &[u8]) -> bool {
    if has_json_breaker(bytes) {
        return true;
    }
    let rest = skip_ws_bom(bytes);
    if !matches!(rest.first(), Some(b'{' | b'[')) {
        return false;
    }
    match json_value(rest, 0, 0) {
        Scan::Invalid => false,
        Scan::Truncated => true,
        // A whole value followed by anything but white space is not JSON.
        Scan::Done(end) => json_ws(rest, end) >= rest.len(),
    }
}

/// Does the text start with any JSON value (also a string, number or literal)?
fn starts_json_value(bytes: &[u8]) -> bool {
    let rest = skip_ws_bom(bytes);
    !rest.is_empty() && json_value(rest, 0, 0) != Scan::Invalid
}

/// Is this the start of an image, audio or video file?
pub fn sniffs_as_media(b: &[u8]) -> bool {
    let sigs: [&[u8]; 14] = [
        b"\x89PNG", b"\xFF\xD8\xFF", b"GIF87a", b"GIF89a", b"BM", b"\x00\x00\x01\x00", b"ID3", b"OggS", b"fLaC", b"\x1A\x45\xDF\xA3", b"\xFF\xFB", b"\xFF\xF3", b"\xFF\xF2", b"MThd",
    ];
    if sigs.iter().any(|s| b.starts_with(s)) {
        return true;
    }
    // RIFF containers (WebP, WAV, AVI) and ISO base media (`ftyp` at 4).
    (b.len() >= 12 && &b[..4] == b"RIFF" && matches!(&b[8..12], b"WEBP" | b"WAVE" | b"AVI "))
        || (b.len() >= 8 && &b[4..8] == b"ftyp")
}

/// The check on the first bytes, for a [`HeadVerdict::Sniff`]. `bytes` is the
/// start of the body (at most [`SNIFF_WINDOW`] bytes are looked at);
/// `complete`: the body ended within them.
pub fn classify_body(sniff: Sniff, dest: Destination, bytes: &[u8], complete: bool) -> Verdict {
    let window = &bytes[..bytes.len().min(SNIFF_WINDOW)];
    let script = dest == Destination::Script;
    let blocked = match sniff {
        Sniff::Breaker => has_json_breaker(window),
        Sniff::Media => !sniffs_as_media(window),
        Sniff::Ambiguous => sniffs_as_html(window, script) || sniffs_as_xml(window) || sniffs_as_json(window),
        Sniff::Markup => (complete && bytes.is_empty()) || sniffs_as_html(window, script) || sniffs_as_xml(window) || sniffs_as_json(window),
        Sniff::Json => (complete && bytes.is_empty()) || sniffs_as_html(window, script) || sniffs_as_xml(window) || sniffs_as_json(window) || starts_json_value(window),
    };
    if blocked {
        Verdict::Block
    } else {
        Verdict::Allow
    }
}

/// Both steps at once, for a body that is already in memory (`body` is all of
/// it).
pub fn decide(meta: &Meta, body: &[u8], prior_range_allowed: bool) -> Verdict {
    if !applies(meta) {
        return Verdict::Allow;
    }
    match classify_head(meta, prior_range_allowed) {
        HeadVerdict::Allow => Verdict::Allow,
        HeadVerdict::Block => Verdict::Block,
        HeadVerdict::Sniff(sniff) => classify_body(sniff, meta.dest, body, body.len() <= SNIFF_WINDOW),
    }
}

/// Why [`gate`] did not hand the response on.
#[derive(Debug)]
pub enum GateError {
    /// ORB blocked the response (the reason is for logs).
    Blocked(&'static str),
    /// The body failed while the first bytes were read.
    Read(io::Error),
}

/// A body whose first bytes were read ahead.
struct Replay {
    head: Vec<u8>,
    pos: usize,
    rest: Box<dyn Read + Send>,
}

impl Read for Replay {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos < self.head.len() {
            let n = out.len().min(self.head.len() - self.pos);
            out[..n].copy_from_slice(&self.head[self.pos..self.pos + n]);
            self.pos += n;
            return Ok(n);
        }
        self.rest.read(out)
    }
}

/// What [`gate`] returns for an allowed response.
pub struct Passed {
    pub body: Box<dyn Read + Send>,
    /// ORB looked at this response (it was a cross-origin no-cors one).
    pub checked: bool,
}

/// Apply ORB to a response. A response ORB does not apply to, or decides by its
/// head alone, passes (or fails) without reading its body. Otherwise the first
/// [`SNIFF_WINDOW`] bytes (or the whole body when it is shorter) are read
/// before anything is handed on, and replayed in front of the rest.
pub fn gate(meta: &Meta, body: Box<dyn Read + Send>, prior_range_allowed: bool) -> Result<Passed, GateError> {
    if !applies(meta) {
        return Ok(Passed { body, checked: false });
    }
    match classify_head(meta, prior_range_allowed) {
        HeadVerdict::Allow => Ok(Passed { body, checked: true }),
        HeadVerdict::Block => Err(GateError::Blocked(block_reason(meta))),
        HeadVerdict::Sniff(sniff) => {
            let mut body = body;
            let mut head = vec![0u8; SNIFF_WINDOW];
            let mut have = 0;
            let mut complete = false;
            while have < SNIFF_WINDOW {
                match body.read(&mut head[have..]) {
                    Ok(0) => {
                        complete = true;
                        break;
                    }
                    Ok(n) => have += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(GateError::Read(e)),
                }
            }
            head.truncate(have);
            match classify_body(sniff, meta.dest, &head, complete) {
                Verdict::Block => Err(GateError::Blocked(match sniff {
                    Sniff::Breaker => "the body starts with a JSON anti-hijacking prefix",
                    Sniff::Media => "nosniff response without a type, and not an image or media file",
                    _ => "the body looks like HTML, XML or JSON (or is empty)",
                })),
                Verdict::Allow => Ok(Passed { body: Box::new(Replay { head, pos: 0, rest: body }), checked: true }),
            }
        }
    }
}

fn block_reason(meta: &Meta) -> &'static str {
    match kind_of(meta.headers) {
        Kind::Html => "HTML response to a cross-origin no-cors request that cannot be confirmed",
        Kind::Json => "JSON response to a cross-origin no-cors request that cannot be confirmed",
        Kind::Xml => "XML response to a cross-origin no-cors request that cannot be confirmed",
        Kind::Document => "document response to a cross-origin no-cors request",
        _ if meta.status == 206 => "partial response that cannot be checked",
        _ if !(200..300).contains(&meta.status) => "error response of an unconfirmed type",
        _ => "nosniff response of an unconfirmed type",
    }
}

/// Is `RH_ORB` set (thread mode applies ORB to its own responses)?
pub fn enabled_by_env() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("RH_ORB").is_ok_and(|v| !v.is_empty() && v != "0"))
}
