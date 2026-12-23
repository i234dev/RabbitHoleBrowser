//! Opaque Response Blocking (ORB, the proposed Fetch successor of
//! Chromium's CORB): a cross-origin response that a `no-cors` request got must
//! not reach the page when its type is one a page cannot use but could steal
//! (HTML, XML, JSON, documents), because the bytes would sit in the renderer's
//! memory even though scripts cannot read an opaque response.
//!
//! The desktop broker uses [`MediaRanges::gate_protected`] before sending
//! even a response head to an untrusted process. It checks signatures,
//! enforces the media request state and asks a separate sandbox to validate
//! the whole source of ambiguous responses. Bodies that cannot be classified
//! within its limits are refused. See [the proposal](https://whatpr.org/fetch/1442.html#opaque-response-safelist-check).
//!
//! The optional in-process check ([`gate`], also used by [`decide`] for
//! fixtures via [`classify_head`] and [`classify_body`]) is a prefix filter.
//! That simpler path has no process boundary or isolated parser.
//!
//! Where it applies: a request whose mode is `no-cors`, or one made without a
//! mode by an element (`<img>`, `<script>`, `<link rel=stylesheet>`, `<audio>`,
//! `<video>`, fonts), whose response (anywhere along its redirects) is
//! cross-origin to the request's initiator. Navigations (`document`, `frame`,
//! `iframe`) and `cors`/`same-origin` requests are never touched.
//!
//! The prefix filter's rules, by the response's `Content-Type` (Fetch's last valid MIME type
//! across repeated and comma-separated field values):
//!
//! - documents and archives (PDF, zip, gzip, office, `text/csv`,
//!   `text/event-stream`, protobuf, multipart): blocked;
//! - HTML, XML (also `+xml`, not `image/svg+xml`) and JSON (also `+json`):
//!   blocked with `nosniff`, with a non-2xx status or when partial; otherwise
//!   blocked if the body looks like HTML, XML or JSON, or is empty (a mislabeled
//!   image or script passes, as in CORB);
//! - `text/plain` and unknown types: blocked on error, or when they look like
//!   HTML, XML or JSON. With `nosniff`, only image or media signatures on
//!   unknown types pass;
//! - no `Content-Type`: with `nosniff` or an error status only an image,
//!   audio or video signature passes;
//! - JavaScript, SVG, font loads and wasm: checked for anti-hijacking prefixes.
//!   Images, audio and video also undergo the document checks. Nonzero ranges
//!   require an audio or video element with a previously recognized start
//!   for the same resource and initiator (see [`MediaRanges`]);
//! - CSS: allowed.
//!
//! What blocking means here: the request fails with a network error. A
//! `fetch(url, {mode: "no-cors"})` rejects with a `TypeError` and an element
//! fires `error`; no head and no body byte reaches the page. (Chromium's CORB
//! instead returned an empty body with the headers stripped; the ORB
//! specification uses the network error.)
//!
//! Differences from the [Fetch ORB proposal](https://whatpr.org/fetch/1442.html#opaque-response-safelist-check):
//! the prefix filter is a denylist with bounded document checks. Font element loads
//! and plain text that passes the checks are supported for compatibility. Scripts
//! are not validated by a JavaScript parse (a script labeled as HTML passes
//! when its start is not HTML); the JSON check scans syntax in the first window
//! instead of parsing the whole body; and for a script a leading `<!--` is not
//! taken for HTML (HTML/JavaScript polyglots).
//!
//! `RH_ORB=1` makes thread mode (where the browser and the page are one
//! process) apply [`gate`] to its own responses, so the behavior can be tested
//! without renderer processes.

use crate::cors::RequestMode;
use crate::Initiator;
use crate::fetch::{Destination, Request};
use crate::url::Url;
use std::collections::HashMap;
use std::io::{self, Read};
use std::sync::Mutex;

mod protected;
pub use protected::MAX_SCRIPT_BYTES;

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
    /// Require an image, audio or video signature.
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
    /// Who the request is made for
    /// (counts as cross-origin).
    pub client: &'a Initiator,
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
    Svg,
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

fn content_type(headers: &[(String, String)]) -> String {
    // Match the type extracted by Fetch, including quoted commas, invalid
    // values and repeated fields. A different first field must not decide ORB.
    let values = headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.as_str());
    crate::mime::from_content_type_headers(values)
}

fn kind_of(headers: &[(String, String)], dest: Destination) -> Kind {
    let mime = content_type(headers);
    let e = mime.split(';').next().unwrap_or("");
    if e.is_empty() {
        return Kind::Missing;
    }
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
        "image/svg+xml" => return Kind::Svg,
        "application/vnd.ms-fontobject" => return Kind::Font,
        // Manifests and captions are never images. Keep the legacy image
        // check in effect here, before forwarding any bytes to a renderer.
        "application/dash+xml" | "application/vnd.apple.mpegurl" | "audio/mpegurl" | "text/vtt" if dest == Destination::Image => return Kind::Document,
        "application/dash+xml" if matches!(dest, Destination::Audio | Destination::Video) => return Kind::Other,
        "application/pdf" | "application/zip" | "application/x-zip-compressed" | "application/gzip" | "application/x-gzip"
        | "application/x-rar-compressed" | "application/vnd.rar" | "application/x-7z-compressed" | "application/rtf"
        | "application/msexcel" | "application/mspowerpoint" | "application/msword" | "application/msword-template"
        | "application/vnd.ces-quickpoint" | "application/vnd.ces-quicksheet" | "application/vnd.ces-quickword"
        | "application/vnd.msword" | "application/vnd.presentation-openxml" | "application/vnd.presentation-openxmlm"
        | "application/vnd.spreadsheet-openxml" | "application/vnd.wordprocessing-openxml"
        | "application/x-protobuf" | "application/x-protobuffer" | "multipart/byteranges" | "multipart/signed"
        | "text/csv" | "text/event-stream" => return Kind::Document,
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

/// The legacy image-only check also runs in thread mode without full ORB.
/// Keep its document and nosniff decisions consistent with the broker.
pub(crate) fn blocks_image_headers(headers: &[(String, String)]) -> bool {
    match kind_of(headers, Destination::Image) {
        Kind::Document => true,
        Kind::Html | Kind::Json | Kind::Xml => is_nosniff(headers),
        _ => false,
    }
}

fn decimal(value: &str) -> Option<u64> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// A single, satisfiable byte range (RFC 9110 §14.4). The start alone
/// cannot establish that the response begins at byte zero.
fn content_range(headers: &[(String, String)]) -> Option<(u64, Option<u64>)> {
    let mut fields = headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("content-range"));
    let value = fields.next()?.1.trim_matches([' ', '\t']);
    let (unit, spec) = value.split_once(' ')?;
    if fields.next().is_some() || !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (span, total) = spec.split_once('/')?;
    let (start, end) = span.split_once('-')?;
    let (start, end) = (decimal(start)?, decimal(end)?);
    let length = end.checked_sub(start)?.checked_add(1)?;
    let total = if total == "*" { None } else { Some(decimal(total)?) };
    if total.is_some_and(|t| t <= end) {
        return None;
    }
    for (_, value) in headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("content-length")) {
        if decimal(value.trim_matches([' ', '\t']))? != length {
            return None;
        }
    }
    Some((start, total))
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
    match meta.client {
        Initiator::Page(init) => meta.url_list.iter().any(|u| origins_differ(init, u)),
        _ => !meta.url_list.is_empty(),
    }
}

/// The check on the head. Only [`MediaRanges`] can authorize a subsequent
/// nonzero range for a previously identified audio or video resource.
pub fn classify_head(meta: &Meta, prior_range_allowed: bool) -> HeadVerdict {
    let kind = kind_of(meta.headers, meta.dest);
    let nosniff = is_nosniff(meta.headers);
    let ok = (200..300).contains(&meta.status);
    let partial = meta.status == 206;
    if partial && (!matches!(kind, Kind::Js | Kind::Css) || matches!(meta.dest, Destination::Audio | Destination::Video)) {
        let Some((start, _)) = content_range(meta.headers) else { return HeadVerdict::Block };
        if start != 0 {
            let eligible = matches!(kind, Kind::Media | Kind::Other | Kind::Missing) || (kind == Kind::PlainText && !nosniff);
            return if prior_range_allowed && eligible && matches!(meta.dest, Destination::Audio | Destination::Video) {
                HeadVerdict::Allow
            } else {
                HeadVerdict::Block
            };
        }
    }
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
            } else if nosniff {
                HeadVerdict::Sniff(Sniff::Media)
            } else {
                HeadVerdict::Sniff(Sniff::Ambiguous)
            }
        }
        Kind::Missing => {
            if nosniff || !ok {
                HeadVerdict::Sniff(Sniff::Media)
            } else if matches!(meta.dest, Destination::Audio | Destination::Video) {
                HeadVerdict::Sniff(Sniff::Ambiguous)
            } else {
                HeadVerdict::Allow
            }
        }
        Kind::Css => HeadVerdict::Allow,
        Kind::Image | Kind::Media => HeadVerdict::Sniff(Sniff::Ambiguous),
        Kind::Font if meta.dest != Destination::Font => HeadVerdict::Block,
        Kind::Js | Kind::Svg | Kind::Font | Kind::Wasm => HeadVerdict::Sniff(Sniff::Breaker),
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

/// ISO base media also carries still images. The box marker by itself
/// neither identifies a movie nor proves that the box is well formed.
fn iso_brand(b: &[u8]) -> Option<&[u8]> {
    let size = u32::from_be_bytes(b.get(..4)?.try_into().ok()?);
    if size < 16 || size % 4 != 0 || size as usize > b.len() || b.get(4..8)? != b"ftyp" {
        return None;
    }
    b.get(8..12)
}

/// Evidence for subsequent audio/video ranges. Image signatures, arbitrary
/// bytes with a media label and a response that merely passed ORB do not count.
fn sniffs_as_audio_or_video(b: &[u8]) -> bool {
    if let Some(brand) = iso_brand(b) {
        return matches!(&brand[..3], b"iso" | b"mp4" | b"M4A" | b"M4V" | b"3gp" | b"3g2" | b"cmf")
            || matches!(brand, b"dash" | b"qt  " | b"avc1" | b"MSNV" | b"F4V ");
    }
    if b.len() >= 12 && b.starts_with(b"RIFF") {
        return matches!(&b[8..12], b"WAVE" | b"AVI ");
    }
    if b.starts_with(b"\x1a\x45\xdf\xa3") {
        let header = &b[..b.len().min(64)];
        return header.windows(4).any(|s| s == b"webm") || header.windows(8).any(|s| s == b"matroska");
    }
    b.starts_with(b"OggS\0") || b.starts_with(b"fLaC") || b.starts_with(b"MThd")
        || (b.starts_with(b"ID3") && matches!(b.get(3), Some(2..=4)))
        || (b.len() >= 4 && b[0] == 0xff && matches!(b[1], 0xfa | 0xfb | 0xf2 | 0xf3 | 0xf1 | 0xf9))
        || (b.len() >= 12 && b.starts_with(b"FORM") && matches!(&b[8..12], b"AIFF" | b"AIFC"))
}

/// Is this the start of an image, audio or video file?
pub fn sniffs_as_media(b: &[u8]) -> bool {
    let images: &[&[u8]] = &[b"\x89PNG", b"\xFF\xD8\xFF", b"GIF87a", b"GIF89a", b"BM", b"\x00\x00\x01\x00"];
    images.iter().any(|s| b.starts_with(s)) || sniffs_as_audio_or_video(b)
        || (b.len() >= 12 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP")
        || matches!(iso_brand(b), Some(b"avif" | b"avis" | b"heic" | b"heix" | b"mif1"))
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

fn read_prefix(body: &mut dyn Read) -> Result<(Vec<u8>, bool), GateError> {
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
    Ok((head, complete))
}

/// What [`gate`] returns for an allowed response.
pub struct Passed {
    pub body: Box<dyn Read + Send>,
    /// ORB looked at this response (it was a cross-origin no-cors one).
    pub checked: bool,
    /// Proof for the first range, before the sniffed bytes are replayed.
    media_start: bool,
}

/// Apply ORB to a response. A response ORB does not apply to, or decides by its
/// head alone, passes (or fails) without reading its body. Otherwise the first
/// [`SNIFF_WINDOW`] bytes (or the whole body when it is shorter) are read
/// before anything is handed on, and replayed in front of the rest.
pub fn gate(meta: &Meta, body: Box<dyn Read + Send>, prior_range_allowed: bool) -> Result<Passed, GateError> {
    if !applies(meta) {
        return Ok(Passed { body, checked: false, media_start: false });
    }
    match classify_head(meta, prior_range_allowed) {
        HeadVerdict::Allow => Ok(Passed { body, checked: true, media_start: false }),
        HeadVerdict::Block => Err(GateError::Blocked(block_reason(meta))),
        HeadVerdict::Sniff(sniff) => {
            let mut body = body;
            let (head, complete) = read_prefix(&mut body)?;
            match classify_body(sniff, meta.dest, &head, complete) {
                Verdict::Block => Err(GateError::Blocked(match sniff {
                    Sniff::Breaker => "the body starts with a JSON anti-hijacking prefix",
                    Sniff::Media => "unconfirmed response without an image or media signature",
                    _ => "the body looks like HTML, XML or JSON (or is empty)",
                })),
                Verdict::Allow => {
                    let media_start = matches!(meta.dest, Destination::Audio | Destination::Video)
                        && matches!(meta.status, 200 | 206) && matches!(sniff, Sniff::Media | Sniff::Ambiguous)
                        && sniffs_as_audio_or_video(&head);
                    Ok(Passed { body: Box::new(Replay { head, pos: 0, rest: body }), checked: true, media_start })
                }
            }
        }
    }
}

/// Bounded state for the native media player's range requests. The browser
/// supplies a tab/epoch and credentials partition, thread mode uses its
/// network context. Neither exposes a renderer-controlled "subsequent" flag.
#[derive(Default)]
pub struct MediaRanges<S> {
    entries: Mutex<HashMap<MediaResource<S>, Representation>>,
}

#[derive(PartialEq, Eq, Hash)]
struct MediaResource<S> {
    scope: S,
    origin: String,
    destination: &'static str,
    requested: Url,
    final_url: Url,
}

#[derive(PartialEq, Eq)]
struct Representation {
    mime: String,
    etag: Option<String>,
    length: Option<u64>,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum MediaRequest {
    Other,
    Initial,
    Subsequent,
}

impl<S: Eq + std::hash::Hash> MediaRanges<S> {
    /// Only a recognized prefix of the same GET can authorize a matching
    /// seek. Never hold the entries lock while reading from the network.
    pub fn gate(&self, scope: S, req: &Request, meta: &Meta, body: Box<dyn Read + Send>) -> Result<Passed, GateError> {
        self.with_ranges(scope, req, meta, |media| gate(meta, body, media == MediaRequest::Subsequent))
    }

    // Only browser-owned state supplies a media grant.
    fn with_ranges(
        &self, scope: S, req: &Request, meta: &Meta,
        check: impl FnOnce(MediaRequest) -> Result<Passed, GateError>,
    ) -> Result<Passed, GateError> {
        const MAX_MEDIA: usize = 256;
        // The broker classifies all untyped subresources as no-cors.
        // Only the original request distinguishes a native media element
        // from explicit Fetch. The latter must never obtain a seek grant.
        if !matches!(meta.dest, Destination::Audio | Destination::Video) || req.mode.is_some() || !applies(meta)
            || req.dest != meta.dest || req.method != "GET" || req.body.is_some()
        {
            return check(MediaRequest::Other);
        }
        // An opaque document is known by the URL it descends from, which is
        // never an origin's key; one without such a URL gets no grant.
        let client = match meta.client {
            Initiator::Page(url) => Some(url.origin()),
            Initiator::Opaque(Some(creator)) => Some(format!("opaque {creator}")),
            _ => None,
        };
        let (Some(client), Some(target)) = (client, meta.url_list.last()) else {
            return check(MediaRequest::Other);
        };
        let key = MediaResource {
            scope,
            origin: client,
            destination: meta.dest.as_str(),
            requested: req.url.without_fragment(),
            final_url: target.without_fragment(),
        };
        let mut ranges = req.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("range"));
        let requested = match ranges.next() {
            None => Some(0),
            Some((_, value)) if ranges.next().is_none() => crate::cors::simple_range_start(value.as_bytes()),
            _ => None,
        };
        let entries = || self.entries.lock().unwrap_or_else(|e| e.into_inner());
        // A fresh start invalidates the previous grant, including when the
        // new response is later refused or its prefix fails to read.
        if requested == Some(0) || meta.status != 206 {
            entries().remove(&key);
        }
        let (start, length) = if meta.status == 206 {
            let range = content_range(meta.headers).ok_or(GateError::Blocked("invalid media Content-Range"))?;
            if requested != Some(range.0) {
                return Err(GateError::Blocked("media range does not match the request"));
            }
            range
        } else {
            (0, header(meta.headers, "content-length").and_then(decimal))
        };
        let representation = Representation {
            mime: content_type(meta.headers).split(';').next().unwrap_or("").to_owned(),
            etag: header(meta.headers, "etag").map(str::to_owned),
            length,
        };
        let prior = start != 0 && entries().get(&key) == Some(&representation);
        let passed = check(if prior { MediaRequest::Subsequent } else { MediaRequest::Initial })?;
        if requested == Some(0) && passed.media_start {
            let mut entries = entries();
            if entries.len() >= MAX_MEDIA {
                entries.clear();
            }
            entries.insert(key, representation);
        }
        Ok(passed)
    }
}

fn block_reason(meta: &Meta) -> &'static str {
    match kind_of(meta.headers, meta.dest) {
        Kind::Html => "HTML response to a cross-origin no-cors request that cannot be confirmed",
        Kind::Json => "JSON response to a cross-origin no-cors request that cannot be confirmed",
        Kind::Xml => "XML response to a cross-origin no-cors request that cannot be confirmed",
        Kind::Document => "document response to a cross-origin no-cors request",
        Kind::Font => "font response to a non-font cross-origin no-cors request",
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

#[cfg(test)]
mod tests {
    use super::*;
    use Destination::*;
    use Verdict::{Allow, Block};

    fn u(s: &str) -> Url {
        Url::parse_absolute(s).unwrap()
    }

    fn hdrs(h: &[(&str, &str)]) -> Vec<(String, String)> {
        h.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// A cross-origin request for `dest` (no mode: an element) and its response.
    struct Case {
        mode: Option<RequestMode>,
        dest: Destination,
        init: &'static str,
        url: &'static str,
        status: u16,
        headers: Vec<(String, String)>,
    }

    impl Case {
        fn new(dest: Destination, content_type: &str, status: u16) -> Case {
            Case { mode: None, dest, init: "https://a.test/", url: "https://b.test/x", status, headers: hdrs(&[("content-type", content_type)]) }
        }
        fn untyped(dest: Destination, status: u16) -> Case {
            Case { mode: None, dest, init: "https://a.test/", url: "https://b.test/x", status, headers: Vec::new() }
        }
        fn mode(mut self, m: RequestMode) -> Case {
            self.mode = Some(m);
            self
        }
        fn url(mut self, url: &'static str) -> Case {
            self.url = url;
            self
        }
        fn header(mut self, k: &str, v: &str) -> Case {
            self.headers.push((k.to_string(), v.to_string()));
            self
        }
        fn nosniff(self) -> Case {
            self.header("x-content-type-options", "nosniff")
        }
        fn run(&self, body: &[u8]) -> Verdict {
            self.run_prior(body, false)
        }
        fn run_prior(&self, body: &[u8], prior: bool) -> Verdict {
            let init = u(self.init);
            let list = [u(self.url)];
            let meta = Meta { mode: self.mode, dest: self.dest, client: &Initiator::of(&init), url_list: &list, status: self.status, headers: &self.headers };
            decide(&meta, body, prior)
        }
    }

    #[test]
    fn labeled_documents_are_blocked_when_the_body_confirms_or_is_empty() {
        let cases: &[(&str, &[u8], Verdict)] = &[
            ("text/html", b"<!doctype html><p>x", Block),
            ("text/html; charset=utf-8", b"  <HTML>", Block),
            ("application/xhtml+xml", b"<html xmlns=...>", Block),
            ("application/json", b"{\"a\": 1}", Block),
            ("text/json", b"[1, 2]", Block),
            ("application/vnd.api+json", b"{\"a\": 1}", Block),
            ("application/json; charset=utf-8", b"{}", Block),
            ("APPLICATION/JSON", b"{}", Block),
            ("application/json", b"\"a string\"", Block),
            ("application/json", b"123", Block),
            ("application/json", b"", Block),
            ("text/html", b"", Block),
            ("text/xml", b"<?xml version=\"1.0\"?><a/>", Block),
            ("application/xml", b"<?xml?>", Block),
            ("application/atom+xml", b"<?xml version=\"1.0\"?><feed/>", Block),
            ("application/rss+xml", b"<?xml?><rss/>", Block),
            ("application/dash+xml", b"<?xml?><MPD/>", Block),
            ("application/dash+xml", b"", Block),
            // A mislabeled image or script is not a document (as in CORB).
            ("text/html", b"\x89PNG\r\n\x1a\n", Allow),
            ("text/html", b"window.x = 1;", Allow),
            ("application/json", b"var x = 1;", Allow),
            ("application/json", b"\xFF\xFEv\0a\0r\0", Allow),
            ("text/xml", b"GIF89a", Allow),
        ];
        for (ct, body, want) in cases {
            for dest in [Image, Script, Style] {
                assert_eq!(Case::new(dest, ct, 200).run(body), *want, "{ct} {:?} for {dest:?}", String::from_utf8_lossy(body));
            }
        }
    }

    #[test]
    fn usable_types_pass_by_their_label() {
        let cases: &[(Destination, &str, &[u8])] = &[
            (Image, "image/svg+xml", b"<svg></svg>"),
            (Image, "image/svg+xml", b"<!DOCTYPE html><svg/>"),
            (Image, "image/svg+xml", b"<?xml version=\"1.0\"?><svg/>"),
            (Image, "image/png", b"\x89PNG"),
            (Image, "image/jpeg", b"\xFF\xD8\xFF"),
            (Image, "image/x-unknown", b"abc"),
            (Script, "text/javascript", b"var a = 1;"),
            (Script, "application/javascript", b"var a = 1;"),
            (Script, "application/x-javascript", b"var a = 1;"),
            (Script, "text/ecmascript", b"var a = 1;"),
            (Script, "text/javascript1.5", b"var a = 1;"),
            (Script, "text/javascript; charset=utf-8", b"var a = 1;"),
            (Script, "text/javascript", b"<!--\nvar a = 1;"),
            (Style, "text/css", b"a{}"),
            (Style, "text/css", b")]}'\n#header { color: red; }"),
            (Font, "font/woff2", b"wOF2"),
            (Font, "application/font-woff", b"wOFF"),
            (Font, "application/vnd.ms-fontobject", b"x"),
            (Audio, "audio/mpeg", b"ID3"),
            (Video, "video/mp4", b"ftyp"),
            (Script, "application/wasm", b"\0asm"),
            (Audio, "application/ogg", b"OggS"),
        ];
        for (dest, ct, body) in cases {
            assert_eq!(Case::new(*dest, ct, 200).run(body), Allow, "{ct} for {dest:?}");
        }
    }

    #[test]
    fn json_anti_hijacking_prefixes_block_any_type_but_css() {
        for ct in ["text/html", "text/xml", "text/json", "text/plain", "application/javascript", "image/png", "image/svg+xml", "application/pdf", "application/zip", "application/octet-stream"] {
            for prefix in [&b")]}'"[..], b"{}&&", b"{} &&", b"for(;;);", b"  \n)]}'\n{\"a\":1}"] {
                assert_eq!(Case::new(Script, ct, 200).run(prefix), Block, "{ct} {:?}", String::from_utf8_lossy(prefix));
            }
        }
        assert_eq!(Case::new(Style, "text/css", 200).run(b")]}'\n{}\n#header { color: red; }"), Allow);
        assert_eq!(Case::new(Script, "text/plain", 200).run(b"for(var i;;);"), Allow);
    }

    #[test]
    fn same_origin_cors_and_navigations_are_never_touched() {
        let json = "application/json";
        assert_eq!(Case::new(Image, json, 200).url("https://a.test/data").run(b"{}"), Allow, "same origin");
        assert_eq!(Case::new(Empty, json, 200).mode(RequestMode::Cors).run(b"{\"a\":1}"), Allow, "cors");
        assert_eq!(Case::new(Empty, json, 200).mode(RequestMode::SameOrigin).run(b"{\"a\":1}"), Allow, "same-origin mode");
        assert_eq!(Case::new(Document, "text/html", 200).run(b"<html>"), Allow, "document");
        assert_eq!(Case::new(IFrame, "text/html", 200).nosniff().run(b"<html>"), Allow, "iframe");
        assert_eq!(Case::new(Frame, "text/html", 200).mode(RequestMode::NoCors).run(b"<html>"), Allow, "frame");
        assert_eq!(Case::new(Worker, json, 200).run(b"{}"), Allow, "workers are cors");
        assert_eq!(Case::new(Empty, json, 200).run(b"{}"), Allow, "no mode and no element destination");
        assert_eq!(Case::new(Empty, json, 200).mode(RequestMode::NoCors).run(b"{}"), Block, "fetch no-cors");
        assert_eq!(Case::new(Image, json, 200).url("https://a.test:8443/x").run(b"{}"), Block, "a port is another origin");
        assert_eq!(Case::new(Image, json, 200).url("http://a.test/x").run(b"{}"), Block, "a scheme is another origin");
        assert_eq!(Case::new(Image, json, 200).url("https://sub.a.test/x").run(b"{}"), Block, "a subdomain is another origin");
    }

    #[test]
    fn redirect_chains_that_left_the_origin_stay_opaque() {
        let init = u("https://a.test/");
        let list = [u("https://a.test/r"), u("https://b.test/x"), u("https://a.test/final")];
        let headers = hdrs(&[("content-type", "application/json")]);
        let meta = Meta { mode: Some(RequestMode::NoCors), dest: Empty, client: &Initiator::of(&init), url_list: &list, status: 200, headers: &headers };
        assert_eq!(decide(&meta, b"{}", false), Block);
        let same = [u("https://a.test/r"), u("https://a.test/final")];
        let meta = Meta { url_list: &same, ..meta };
        assert_eq!(decide(&meta, b"{}", false), Allow);
    }

    #[test]
    fn unknown_initiator_counts_as_cross_origin() {
        let list = [u("https://b.test/x")];
        let headers = hdrs(&[("content-type", "text/html")]);
        let meta = Meta { mode: None, dest: Image, client: &Initiator::Browser, url_list: &list, status: 200, headers: &headers };
        assert_eq!(decide(&meta, b"<html>", false), Block);
        let opaque = u("about:blank");
        let opaque = Initiator::of(&opaque);
        let meta = Meta { client: &opaque, ..meta };
        assert_eq!(decide(&meta, b"<html>", false), Block, "a null origin matches nothing");
    }

    #[test]
    fn plain_text_and_unknown_types_are_sniffed() {
        for ct in ["text/plain", "application/octet-stream", "x/x", "application/x-www-form-urlencoded", "application/jsonp", "text/x-json", "application/json+blah", "text/blahxml"] {
            let c = Case::new(Script, ct, 200);
            assert_eq!(c.run(b"alert(1)"), Allow, "{ct}");
            assert_eq!(c.run(b"  \n<!DOCTYPE html><html>"), Block, "{ct}");
            assert_eq!(c.run(b"<?xml version=\"1.0\"?><a/>"), Block, "{ct}");
            assert_eq!(c.run(b"{\"a\": 1}"), Block, "{ct}");
            assert_eq!(c.run(b"[1, 2, 3]"), Block, "{ct}");
            assert_eq!(c.run(b""), Allow, "{ct}: an empty body has nothing to leak");
            assert_eq!(c.run(b"\x89PNG\r\n"), Allow, "{ct}");
        }
        let c = Case::new(Script, "text/plain", 200);
        assert_eq!(c.run(b"<html><body>"), Block);
        assert_eq!(c.run(b"<HTML>"), Block);
        assert_eq!(c.run(b"\xEF\xBB\xBF{\"a\": 1}"), Block, "a BOM is skipped");
        assert_eq!(c.run(b"/* css */ a { color: red }"), Allow);
        assert_eq!(c.run(b"<notatag>"), Allow);
        assert_eq!(c.run(b"<abbr>"), Allow, "only the known document tags");
        assert_eq!(c.run(b"var x = [1, 2].map(f);"), Allow);
    }

    #[test]
    fn missing_types_are_allowed_unless_nosniff() {
        let none = Case::untyped(Image, 200);
        assert_eq!(none.run(b"<html>"), Allow, "no label, nothing to confirm (as the specification)");
        assert_eq!(none.run(b"{\"secret\":true}"), Allow);
        let empty = Case::new(Image, "", 200);
        assert_eq!(empty.run(b"<!DOCTYPE html>\n<svg/>"), Allow);
        let weird = Case::new(Image, "garbage", 200);
        assert_eq!(weird.run(b"{}"), Allow, "a type that is no type is a missing one");
        // nosniff: only a media signature passes.
        assert_eq!(Case::untyped(Image, 200).nosniff().run(b"\x89PNG\r\n\x1a\n"), Allow);
        assert_eq!(Case::untyped(Image, 200).nosniff().run(b"{\"secret\":true}"), Block);
        assert_eq!(Case::untyped(Script, 200).nosniff().run(b"alert(1)"), Block);
        assert_eq!(Case::untyped(Video, 200).nosniff().run(b"\0\0\0\x18ftypmp42"), Block, "truncated box");
        assert_eq!(Case::untyped(Video, 200).nosniff().run(b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom"), Allow);
        assert_eq!(Case::untyped(Image, 200).nosniff().run(b"RIFF\x24\0\0\0WEBPVP8 "), Allow);
        assert_eq!(Case::untyped(Image, 200).nosniff().run(b"GIF89a"), Allow);
    }

    #[test]
    fn nosniff_blocks_confirmable_types_outright() {
        for (ct, body) in [("text/plain", &b"alert(1)"[..]), ("text/html", b"\x89PNG"), ("application/json", b"var x;"), ("text/xml", b"x"), ("application/blah+json", b"x")] {
            assert_eq!(Case::new(Image, ct, 200).nosniff().run(body), Block, "{ct}");
        }
        let c = Case::new(Script, "text/plain", 200).header("X-Content-Type-Options", "NoSniff, other");
        assert_eq!(c.run(b"alert(1)"), Block);
        let c = Case::new(Script, "text/plain", 200).header("x-content-type-options", "other");
        assert_eq!(c.run(b"alert(1)"), Allow);
        // Known safe types and recognizable images stay allowed.
        assert_eq!(Case::new(Script, "text/javascript", 200).nosniff().run(b"alert(1)"), Allow);
        assert_eq!(Case::new(Image, "image/png", 200).nosniff().run(b"\x89PNG"), Allow);
        assert_eq!(Case::new(Image, "application/octet-stream", 200).nosniff().run(b"\x89PNG"), Allow);
        assert_eq!(Case::new(Image, "application/octet-stream", 200).nosniff().run(b"var x = 1;"), Block);
        assert_eq!(Case::new(Image, "application/dash+xml", 200).nosniff().run(b"\x89PNG"), Block);
        assert_eq!(Case::new(Image, "application/dash+xml", 200).run(b"<?xml version=\"1.0\"?><svg/>"), Block, "an SVG served as a DASH manifest");
    }

    #[test]
    fn documents_and_archives_are_blocked() {
        for ct in [
            "application/pdf",
            "application/zip",
            "application/x-zip-compressed",
            "application/msword",
            "application/msword-template",
            "application/msexcel",
            "application/mspowerpoint",
            "application/vnd.ces-quickpoint",
            "application/vnd.ces-quicksheet",
            "application/vnd.ces-quickword",
            "application/vnd.msword",
            "application/vnd.presentation-openxml",
            "application/vnd.presentation-openxmlm",
            "application/vnd.spreadsheet-openxml",
            "application/vnd.wordprocessing-openxml",
            "application/vnd.ms-excel",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "application/gzip",
            "application/x-gzip",
            "application/x-rar-compressed",
            "application/vnd.oasis.opendocument.text",
            "application/x-protobuf",
            "application/x-protobuffer",
            "multipart/byteranges",
            "multipart/signed",
            "text/csv",
            "text/event-stream",
        ] {
            assert_eq!(Case::new(Script, ct, 200).run(b"var a = 1;"), Block, "{ct}");
            assert!(blocks_image_headers(&hdrs(&[("Content-Type", ct)])), "{ct}");
        }
    }

    #[test]
    fn image_only_exclusions_and_non_font_requests_are_checked_before_ipc() {
        // WPT fetch/orb/tentative/{img-mime-types-coverage,known-mime-type}.
        for ct in ["application/dash+xml", "application/vnd.apple.mpegurl", "audio/mpegurl", "text/vtt"] {
            assert_eq!(Case::new(Image, ct, 200).nosniff().run(b"GIF89a"), Block, "{ct}");
            assert!(blocks_image_headers(&hdrs(&[("content-type", ct)])), "{ct}");
        }
        assert_eq!(Case::new(Video, "application/vnd.apple.mpegurl", 200).run(b"#EXTM3U\n"), Allow);
        assert_eq!(Case::new(Script, "application/dash+xml", 200).run(b"var x = 1;"), Allow);
        assert_eq!(Case::new(Script, "application/dash+xml", 200).nosniff().run(b"var x = 1;"), Block);
        assert_eq!(Case::new(Empty, "font/ttf", 200).mode(RequestMode::NoCors).run(b"\0\x01\0\0"), Block);
        assert_eq!(Case::new(Font, "font/ttf", 200).run(b"\0\x01\0\0"), Allow);
        assert_eq!(Case::new(Empty, "font/ttf", 200).mode(RequestMode::Cors).run(b"\0\x01\0\0"), Allow);
    }

    #[test]
    fn image_and_media_labels_do_not_override_document_signatures() {
        for ct in ["image/png", "audio/mpeg", "video/mp4"] {
            for body in [&b"<!doctype html>"[..], b"<?xml version='1.0'?>", br#"{"value":1}"#] {
                assert_eq!(Case::new(Image, ct, 200).run(body), Block, "{ct}");
            }
        }
        assert_eq!(Case::new(Image, "image/svg+xml", 200).run(b"<?xml version='1.0'?><svg/>"), Allow);
        assert_eq!(Case::untyped(Image, 404).run(b"<html>"), Block);
    }

    #[test]
    fn error_statuses() {
        assert_eq!(Case::new(Image, "text/html", 404).run(b"<p>"), Block);
        assert_eq!(Case::new(Script, "application/json", 500).run(b"var a;"), Block, "a protected label with an error status");
        assert_eq!(Case::new(Script, "text/plain", 404).run(b"not found"), Block, "an error body of an ambiguous type");
        assert_eq!(Case::new(Script, "application/json", 302).run(b"{}"), Block);
        assert_eq!(Case::untyped(Image, 403).run(b"GIF89a"), Allow, "no type: nothing to confirm");
        // A usable type is harmless whatever the status.
        assert_eq!(Case::new(Image, "image/png", 404).run(b"\x89PNG"), Allow);
        assert_eq!(Case::new(Script, "text/javascript", 500).run(b"x"), Allow);
    }

    #[test]
    fn partial_responses() {
        // Images and media: only from byte 0, or after an allowed range of the same URL.
        let mid = Case::new(Video, "video/mp4", 206).header("content-range", "bytes 1000-1999/5000");
        assert_eq!(mid.run(b"mdat"), Block);
        assert_eq!(mid.run_prior(b"mdat", true), Allow);
        let start = Case::new(Video, "video/mp4", 206).header("content-range", "bytes 0-999/5000");
        assert_eq!(start.run(b"ftypmp42"), Allow);
        let img = Case::new(Empty, "image/png", 206).mode(RequestMode::NoCors);
        assert_eq!(img.run(b"\x89PNG"), Block, "no Content-Range: cannot tell where it starts");
        assert_eq!(img.header("content-range", "bytes 10-99/1010").run(b"abc"), Block);
        // An ambiguous type needs the start of the file (to sniff) or a prior range of a media element.
        let octet = Case::new(Video, "application/octet-stream", 206).header("content-range", "bytes 1000-1999/5000");
        assert_eq!(octet.run(b"mdat"), Block);
        assert_eq!(octet.run_prior(b"mdat", true), Allow);
        let octet0 = Case::new(Video, "application/octet-stream", 206).header("content-range", "bytes 0-999/5000");
        assert_eq!(octet0.run(b"ftypmp42"), Allow);
        assert_eq!(octet0.run(b"<html>"), Block);
        // A prior range does not unlock other destinations.
        let script = Case::new(Script, "application/octet-stream", 206).header("content-range", "bytes 5-9/10");
        assert_eq!(script.run_prior(b"abcde", true), Block);
        // A protected label is blocked even when partial.
        assert_eq!(Case::new(Video, "application/json", 206).header("content-range", "bytes 0-3/10").run(b"{}"), Block);
    }

    #[test]
    fn a_partial_response_needs_one_valid_content_range() {
        // WPT fetch/orb/tentative/content-range.sub.any.js and malformed
        // variants. Never infer a zero offset from a prefix of a bad field.
        let image = || Case::new(Empty, "image/png", 206).mode(RequestMode::NoCors);
        for bad in [
            "bytes 0", "bytes 0-", "bytes0-9/10", "bytes +0-9/10", "bytes 0--9/10", "bytes 0-9/9",
            "bytes 9-0/10", "bytes 0-9/0", "bytes 0-9/", "bytes 0-0/1 trailing", "bytes 0-0/1, bytes 1-2/3",
            "bytes */10", "bytes 0-18446744073709551615/*", "bytes 0-9/18446744073709551616",
        ] {
            assert_eq!(image().header("Content-Range", bad).run(b"GIF89a"), Block, "{bad}");
            assert_eq!(Case::new(Video, "video/mp4", 206).header("Content-Range", bad).run_prior(b"tail", true), Block, "{bad}");
        }
        assert_eq!(image().header("Content-Range", "bytes 0-5/10").header("content-range", "bytes 0-5/10").run(b"GIF89a"), Block);
        assert_eq!(image().header("Content-Range", "bytes 0-5/10").header("Content-Length", "4").run(b"GIF89a"), Block);
        assert_eq!(image().header("Content-Range", "Bytes 0-5/*").header("Content-Length", "6").run(b"GIF89a"), Allow);
        assert_eq!(image().header("Content-Range", "bytes 1-6/10").run_prior(b"GIF89a", true), Block);
        assert_eq!(Case::untyped(Image, 206).run(b"GIF89a"), Block);
        assert_eq!(Case::untyped(Script, 206).header("Content-Range", "bytes 1-2/3").run(b"ok"), Block);
    }

    #[test]
    fn subsequent_ranges_require_a_matching_request_and_recognized_prefix() {
        let ranges = MediaRanges::<u8>::default();
        let init = u("https://a.test/");
        let list = [u("https://b.test/movie")];
        let req = |offset| Request::get(list[0].clone()).with_dest(Video).with_header("Range", &format!("bytes={offset}-"));
        let run = |scope, req: Request, range, etag, bytes: &[u8]| {
            let headers = hdrs(&[("Content-Type", "application/octet-stream"), ("Content-Range", range), ("ETag", etag)]);
            let meta = Meta { mode: None, dest: req.dest, client: &Initiator::of(&init), url_list: &list, status: 206, headers: &headers };
            let passed = ranges.gate(scope, &req, &meta, Box::new(io::Cursor::new(bytes.to_vec())))?;
            let mut out = Vec::new();
            passed.body.take(64).read_to_end(&mut out).unwrap();
            Ok::<_, GateError>(out)
        };
        let first = "bytes 0-15/20";
        let next = "bytes 16-19/20";
        let tail = || run(1, req(16), next, "\"a\"", b"tail");
        let blocked = |result| assert!(matches!(result, Err(GateError::Blocked(_))));
        blocked(tail());
        for prefix in [b"GIF89a0123456789", b"\0\0\0\x10ftypavif\0\0\0\0", b"xxxxftypisom\0\0\0\0", b"arbitrary prefix"] {
            assert_eq!(run(1, req(0), first, "\"a\"", prefix).unwrap(), prefix);
            blocked(tail());
        }
        let movie = b"\0\0\0\x10ftypisom\0\0\0\0";
        assert_eq!(run(1, req(0), first, "\"a\"", movie).unwrap(), movie);
        blocked(run(2, req(16), next, "\"a\"", b"tail"));
        blocked(run(1, req(16).with_dest(Audio), next, "\"a\"", b"tail"));
        blocked(run(1, req(16), next, "\"b\"", b"tail"));
        blocked(run(1, req(16), "bytes 16-19/21", "\"a\"", b"tail"));
        blocked(run(1, req(15), next, "\"a\"", b"tail"));
        blocked(run(1, req(16).with_header("Range", "bytes=1-"), next, "\"a\"", b"tail"));
        assert_eq!(tail().unwrap(), b"tail");
        // A new refused start must not leave the previous grant active.
        blocked(run(1, req(0), first, "\"a\"", b"<html>not media!"));
        blocked(tail());
    }

    #[test]
    fn an_opaque_document_seeks_only_what_it_or_its_creators_url_started() {
        let ranges = MediaRanges::<u8>::default();
        let list = [u("https://b.test/movie")];
        let run = |scope, client: &Initiator, offset: u64, range, bytes: &[u8]| {
            let req = Request::get(list[0].clone()).with_dest(Video).with_header("Range", &format!("bytes={offset}-"));
            let headers = hdrs(&[("Content-Type", "application/octet-stream"), ("Content-Range", range), ("ETag", "\"a\"")]);
            let meta = Meta { mode: None, dest: Video, client, url_list: &list, status: 206, headers: &headers };
            ranges.gate(scope, &req, &meta, Box::new(io::Cursor::new(bytes.to_vec()))).map(drop)
        };
        let movie = b"\0\0\0\x10ftypisom\0\0\0\0";
        let (first, next) = ("bytes 0-15/20", "bytes 16-19/20");
        let frame = Initiator::Opaque(Some(u("https://a.test/frame")));
        let other = Initiator::Opaque(Some(u("https://a.test/other")));
        let page = Initiator::of(&u("https://a.test/"));
        run(1, &frame, 0, first, movie).unwrap();
        run(1, &frame, 16, next, b"tail").unwrap();
        assert!(run(1, &other, 16, next, b"tail").is_err(), "another creator");
        assert!(run(2, &frame, 16, next, b"tail").is_err(), "another tab");
        assert!(run(1, &page, 16, next, b"tail").is_err(), "a document with an origin");
        assert!(run(1, &Initiator::default(), 16, next, b"tail").is_err(), "nobody");
        run(1, &Initiator::default(), 0, first, movie).unwrap();
        assert!(run(1, &Initiator::default(), 16, next, b"tail").is_err(), "nobody is never a key");
    }

    #[test]
    fn audio_and_video_signatures_are_distinct_from_still_images() {
        for prefix in [&b"ID3\x04"[..], b"OggS\0", b"fLaC", b"RIFF\0\0\0\0WAVE", b"\x1aE\xdf\xa3\x9fB\x82\x84webm", b"\0\0\0\x10ftypM4A \0\0\0\0", b"\0\0\0\x10ftypiso5\0\0\0\0"] {
            assert!(sniffs_as_audio_or_video(prefix), "{prefix:?}");
        }
        for prefix in [&b"GIF89a"[..], b"RIFF\0\0\0\0WEBP", b"\0\0\0\x10ftypavif\0\0\0\0", b"\x89PNG\r\n\x1a\n"] {
            assert!(sniffs_as_media(prefix));
            assert!(!sniffs_as_audio_or_video(prefix));
        }
    }

    #[test]
    fn fetch_extracts_the_last_valid_content_type_before_orb() {
        let c = Case::new(Image, "text/css", 200).header("Content-Type", "text/html");
        assert_eq!(c.run(b"<html>"), Block);
        let c = Case::new(Script, "text/javascript", 200).header("content-type", "application/json, */*, invalid").nosniff();
        assert_eq!(c.run(b"var x;"), Block);
        let c = Case::new(Image, r#"image/png; a="foo,bar", application/pdf"#, 200);
        assert_eq!(c.run(b"GIF89a"), Block);
        let c = Case::new(Script, "application/json", 200).header("content-type", r#"text/javascript; a="x,application/pdf""#).nosniff();
        assert_eq!(c.run(b"var x;"), Allow);
        let c = Case::new(Image, "text/html", 200).header("content-type", "image/svg+xml").nosniff();
        assert_eq!(c.run(b"<svg/>"), Allow);
    }

    #[test]
    fn script_polyglots_pass_but_html_with_a_leading_comment_does_not_elsewhere() {
        let polyglot: &[u8] = b"<!--/*--><html><body><script type=\"text/javascript\"><!--//*/\nwindow.x = true;\n//--></script></body></html>";
        assert_eq!(Case::new(Script, "text/html", 200).run(polyglot), Allow, "a polyglot as a script");
        assert_eq!(Case::new(Script, "text/html", 200).run(b"<!-- comment --> <script type='text/javascript'>\n//<![CDATA[\nwindow.y = 1;\n//]]>--></script>"), Allow);
        assert_eq!(Case::new(Image, "text/html", 200).run(polyglot), Block, "not as an image");
        assert_eq!(Case::new(Image, "text/plain", 200).run(b"<!-- a --> <html>"), Block);
        assert_eq!(Case::new(Image, "text/plain", 200).run(b"<!-- never ends"), Block, "an open comment counts as HTML");
        assert_eq!(Case::new(Image, "text/plain", 200).run(b"<!-- a --> var x"), Allow);
    }

    #[test]
    fn only_the_sniff_window_is_looked_at() {
        let c = Case::new(Script, "text/plain", 200);
        let mut late = vec![b' '; SNIFF_WINDOW];
        late.extend_from_slice(b"<html>");
        assert_eq!(c.run(&late), Allow, "past the window");
        let mut inside = vec![b' '; 100];
        inside.extend_from_slice(b"<html>");
        assert_eq!(c.run(&inside), Block);
    }

    #[test]
    fn html_xml_and_media_sniffers() {
        assert!(sniffs_as_html(b"<!-- a --> <html>", false));
        assert!(sniffs_as_html(b"<!-- a --><!-- b --><div>", false));
        assert!(!sniffs_as_html(b"<!-- a --> var x", false));
        assert!(sniffs_as_html(b"<!-->\n<p>", false), "the shortest comment");
        assert!(!sniffs_as_html(b"<!-- a --> <html>", true));
        assert!(sniffs_as_html(b"<script>", true));
        assert!(sniffs_as_xml(b"\n <?xml version"));
        assert!(!sniffs_as_xml(b"<xml>"));
        assert!(sniffs_as_media(b"\x89PNG\r\n"));
        assert!(sniffs_as_media(b"RIFF\0\0\0\0WAVEfmt "));
        assert!(!sniffs_as_media(b"RIFF\0\0\0\0ZZZZ"));
        assert!(!sniffs_as_media(b"{\"a\":1}"));
        assert!(!sniffs_as_media(b""));
    }

    #[test]
    fn json_scanner_cases() {
        assert!(sniffs_as_json(b"{}"));
        assert!(sniffs_as_json(b"[]"));
        assert!(sniffs_as_json(b"{\"a\": [1, 2, {\"b\": null}], \"c\": \"d\\\"e\"}"));
        assert!(sniffs_as_json(b"[1, -2.5e3, true, false, null, \"x\"]"));
        assert!(sniffs_as_json(b"{\"a\": \"cut in the middle of a str"), "a valid prefix");
        assert!(sniffs_as_json(b"[1, 2,"), "a valid prefix");
        assert!(sniffs_as_json(b"{"), "one open brace");
        assert!(!sniffs_as_json(b"{a: 1}"), "unquoted key is JavaScript");
        assert!(!sniffs_as_json(b"[1, 2].forEach(f)"));
        assert!(!sniffs_as_json(b"{ foo(); }"));
        assert!(!sniffs_as_json(b"[1 2]"));
        assert!(!sniffs_as_json(b"{\"a\" 1}"));
        assert!(!sniffs_as_json(b"function f() {}"));
        assert!(!sniffs_as_json(b"\"just a string\""), "scalars are not sniffed (only a JSON label counts them)");
        assert!(!sniffs_as_json(b""));
        // Deep nesting does not overflow the stack.
        let deep = vec![b'['; 100_000];
        assert!(sniffs_as_json(&deep));
    }

    #[test]
    fn gate_reads_nothing_for_head_only_decisions() {
        struct Panics;
        impl Read for Panics {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                panic!("the body must not be read for a head-only decision");
            }
        }
        let init = u("https://a.test/");
        let list = [u("https://b.test/x")];
        let css = hdrs(&[("content-type", "text/css")]);
        let meta = Meta { mode: None, dest: Style, client: &Initiator::of(&init), url_list: &list, status: 200, headers: &css };
        assert!(gate(&meta, Box::new(Panics), false).is_ok());
        let pdf = hdrs(&[("content-type", "application/pdf")]);
        let meta = Meta { headers: &pdf, ..meta };
        assert!(matches!(gate(&meta, Box::new(Panics), false), Err(GateError::Blocked(_))));
        let missing = hdrs(&[]);
        let meta = Meta { headers: &missing, ..meta };
        assert!(gate(&meta, Box::new(Panics), false).is_ok(), "no type, no nosniff: allowed by the head");
        let same = [u("https://a.test/x")];
        let meta = Meta { url_list: &same, headers: &pdf, ..meta };
        assert!(gate(&meta, Box::new(Panics), false).is_ok(), "same origin: nothing is read");
        let cors = Meta { mode: Some(RequestMode::Cors), url_list: &list, ..meta };
        assert!(gate(&cors, Box::new(Panics), false).is_ok(), "cors: nothing is read");
    }

    #[test]
    fn gate_sniffs_and_replays_the_whole_body() {
        let init = u("https://a.test/");
        let list = [u("https://b.test/x")];
        let plain = hdrs(&[("content-type", "text/plain")]);
        let meta = Meta { mode: None, dest: Script, client: &Initiator::of(&init), url_list: &list, status: 200, headers: &plain };
        let mut data = b"console.log(1);".to_vec();
        data.resize(data.len() + 5000, b'x');
        let passed = gate(&meta, Box::new(io::Cursor::new(data.clone())), false).ok().unwrap();
        assert!(passed.checked);
        let mut out = Vec::new();
        let mut body = passed.body;
        body.read_to_end(&mut out).unwrap();
        assert_eq!(out, data, "the sniffed prefix and the rest come out in order");
        let blocked = gate(&meta, Box::new(io::Cursor::new(b"{\"k\":1}".to_vec())), false);
        assert!(matches!(blocked, Err(GateError::Blocked(_))));
        // A usable type is read ahead for the anti-hijacking prefix too, and replayed.
        let js = hdrs(&[("content-type", "text/javascript")]);
        let meta = Meta { headers: &js, ..meta };
        let hijack = gate(&meta, Box::new(io::Cursor::new(b")]}'\n{\"k\":1}".to_vec())), false);
        assert!(matches!(hijack, Err(GateError::Blocked(_))));
        let passed = gate(&meta, Box::new(io::Cursor::new(data.clone())), false).ok().unwrap();
        let mut out = Vec::new();
        let mut body = passed.body;
        body.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
        // A body that fails while being sniffed is an error, not a pass.
        struct Fails;
        impl Read for Fails {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("boom"))
            }
        }
        assert!(matches!(gate(&meta, Box::new(Fails), false), Err(GateError::Read(_))));
    }

    #[test]
    fn gate_reads_across_short_reads() {
        struct OneByte(Vec<u8>, usize);
        impl Read for OneByte {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                if self.1 >= self.0.len() || out.is_empty() {
                    return Ok(0);
                }
                out[0] = self.0[self.1];
                self.1 += 1;
                Ok(1)
            }
        }
        let init = u("https://a.test/");
        let list = [u("https://b.test/x")];
        let plain = hdrs(&[("content-type", "text/plain")]);
        let meta = Meta { mode: None, dest: Script, client: &Initiator::of(&init), url_list: &list, status: 200, headers: &plain };
        assert!(matches!(gate(&meta, Box::new(OneByte(b"   {\"a\":1}".to_vec(), 0)), false), Err(GateError::Blocked(_))));
        assert!(gate(&meta, Box::new(OneByte(b"   var a;".to_vec(), 0)), false).is_ok());
        let json = hdrs(&[("content-type", "application/json")]);
        let meta = Meta { headers: &json, ..meta };
        assert!(matches!(gate(&meta, Box::new(OneByte(Vec::new(), 0)), false), Err(GateError::Blocked(_))), "an empty JSON body is blocked once it is known to be complete");
    }

    #[test]
    fn classification_costs_microseconds() {
        // Not a benchmark with a threshold that can flake: a loose bound that
        // still catches an accidental quadratic scan. The numbers go to the log.
        let init = u("https://a.test/");
        let list = [u("https://b.test/x")];
        let plain = hdrs(&[("content-type", "text/plain")]);
        let meta = Meta { mode: None, dest: Script, client: &Initiator::of(&init), url_list: &list, status: 200, headers: &plain };
        let mut body = b"var x = 1;\n".to_vec();
        body.resize(SNIFF_WINDOW, b'a');
        let n = 20_000;
        let start = std::time::Instant::now();
        for _ in 0..n {
            assert_eq!(decide(&meta, &body, false), Allow);
        }
        let per = start.elapsed() / n;
        eprintln!("ORB decide() on a 1 KiB ambiguous body: {per:?} per response");
        assert!(per < std::time::Duration::from_millis(1), "{per:?}");
    }
}
