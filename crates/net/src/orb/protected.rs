//! The desktop browser's opaque-response gate. The parser is supplied by the
//! broker so that reading the network and parsing JavaScript never need to
//! occur in the same privilege domain.

use super::*;
use crate::cors::ResponseType;
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Maximum decoded source bytes sent to an isolated syntax checker.
pub const MAX_SCRIPT_BYTES: usize = 2 * 1024 * 1024;
const MAX_PENDING: usize = 16;
static PENDING: AtomicUsize = AtomicUsize::new(0);

/// Reserve across all renderers. Keep the reservation until the buffered
/// source has actually been dropped, even if the IPC consumer stops reading.
struct Source(Cursor<Vec<u8>>);

impl Source {
    fn collect(prefix: Vec<u8>, mut body: impl Read, complete: bool) -> Result<Self, GateError> {
        let mut source = Self(Cursor::new(prefix));
        // Drop releases this slot on every return, including rejection.
        if PENDING.fetch_add(1, Ordering::Relaxed) >= MAX_PENDING {
            return Err(GateError::Blocked("too many pending script checks"));
        }
        if complete { return Ok(source); }
        let bytes = source.0.get_mut();
        let mut chunk = [0; 8192];
        loop {
            let remaining = MAX_SCRIPT_BYTES - bytes.len();
            let limit = chunk.len().min(remaining + 1);
            match body.read(&mut chunk[..limit]) {
                Ok(0) => break,
                Ok(n) if n > remaining => return Err(GateError::Blocked("unconfirmed script exceeds the size limit")),
                Ok(n) => {
                    // Grow geometrically, keeping the capacity bounded even
                    // when short reads split the source at odd offsets.
                    if bytes.len() + n > bytes.capacity() {
                        let needed = (bytes.len() + n).next_power_of_two();
                        bytes.try_reserve_exact(needed - bytes.len())
                            .map_err(|_| GateError::Blocked("cannot reserve script buffer"))?;
                    }
                    bytes.extend_from_slice(&chunk[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(GateError::Read(e)),
            }
        }
        Ok(source)
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        PENDING.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Read for Source {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.0.read(out)
    }
}

impl<S: Eq + std::hash::Hash> MediaRanges<S> {
    /// Apply the broker policy before delivery. Only the complete source of
    /// a possible classic script reaches the supplied syntax check. It must
    /// reject JSON, syntax errors and any failure of the isolated checker.
    pub fn gate_protected(
        &self, scope: S, req: &Request, meta: &Meta, kind: ResponseType, body: Box<dyn Read + Send>,
        validates_script: impl FnOnce(&[u8], Option<&str>) -> bool,
    ) -> Result<Passed, GateError> {
        let opaque_only = kind == ResponseType::Opaque && req.mode == Some(RequestMode::NoCors)
            && req.dest == Destination::Empty && meta.dest == Destination::Empty;
        self.with_ranges(scope, req, meta, |media| check(meta, body, media, opaque_only, validates_script))
    }
}

fn check(
    meta: &Meta, mut body: Box<dyn Read + Send>, media: MediaRequest, opaque_only: bool,
    validates_script: impl FnOnce(&[u8], Option<&str>) -> bool,
) -> Result<Passed, GateError> {
    if !applies(meta) {
        return Ok(Passed { body, checked: false, media_start: false });
    }
    let kind = kind_of(meta.headers, meta.dest);
    match classify_head(meta, media == MediaRequest::Subsequent) {
        HeadVerdict::Block => return Err(GateError::Blocked(block_reason(meta))),
        HeadVerdict::Allow if kind != Kind::Missing || media == MediaRequest::Subsequent => {
            return Ok(Passed { body, checked: true, media_start: false });
        }
        // Even when the type is missing, check the request state before
        // deciding whether any bytes can be shared.
        HeadVerdict::Allow | HeadVerdict::Sniff(_) => {}
    }
    let (head, complete) = read_prefix(&mut body)?;
    if has_json_breaker(&head) {
        return Err(GateError::Blocked("the body starts with a JSON anti-hijacking prefix"));
    }
    let playable = sniffs_as_audio_or_video(&head);
    let pass = |head, body, media_start| Ok(Passed {
        body: Box::new(Replay { head, pos: 0, rest: body }), checked: true, media_start,
    });
    if matches!(kind, Kind::Js | Kind::Svg) {
        return pass(head, body, false);
    }
    if playable || media != MediaRequest::Other {
        if !playable || media != MediaRequest::Initial || !matches!(meta.status, 200 | 206) {
            return Err(GateError::Blocked("unconfirmed audio or video request"));
        }
        return pass(head, body, true);
    }
    if sniffs_as_media(&head) && (!head.starts_with(b"\x89PNG") || head.starts_with(b"\x89PNG\r\n\x1a\n")) {
        return pass(head, body, false);
    }
    // Preserve native font and Wasm loads only with matching signatures.
    if kind == Kind::Font && meta.dest == Destination::Font && matches!(head.get(..4), Some(b"wOFF" | b"wOF2" | b"OTTO" | b"ttcf" | b"\0\x01\0\0"))
        || kind == Kind::Wasm && head.starts_with(b"\0asm\x01\0\0\0")
    {
        return pass(head, body, false);
    }
    if matches!(kind, Kind::Image | Kind::Media | Kind::Font | Kind::Wasm)
        || is_nosniff(meta.headers) || !(200..300).contains(&meta.status)
    {
        return Err(GateError::Blocked("unconfirmed response type or status"));
    }
    if kind == Kind::Missing && opaque_only {
        // Fetch permits a successful response without a usable MIME type.
        // Only acknowledge the request if the real network response is
        // opaque. Discard its bytes here as well as filtering them at IPC.
        // An element load, which needs bytes, must still be identified.
        return Ok(Passed { body: Box::new(io::empty()), checked: true, media_start: false });
    }
    if (complete && head.is_empty()) || sniffs_as_html(&head, meta.dest == Destination::Script)
        || sniffs_as_xml(&head) || sniffs_as_json(&head)
    {
        return Err(GateError::Blocked("empty or recognizable document response"));
    }
    let source = Source::collect(head, body, complete)?;
    let charset = crate::mime::charset(&content_type(meta.headers));
    if !validates_script(source.0.get_ref(), charset.as_deref()) {
        return Err(GateError::Blocked("response could not be verified as a non-JSON script"));
    }
    Ok(Passed { body: Box::new(source), checked: true, media_start: false })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Destination::*;

    fn classify(
        mime: &str, dest: Destination, status: u16, body: impl Read + Send + 'static,
        validate: impl FnOnce(&[u8], Option<&str>) -> bool,
    ) -> Result<Passed, GateError> {
        let url = Url::parse_absolute("https://cdn.test/resource").unwrap();
        let init = Url::parse_absolute("https://origin.test/").unwrap();
        let mut req = Request::get(url.clone()).with_dest(dest);
        if dest == Empty { req.mode = Some(RequestMode::NoCors); }
        let headers = if mime.is_empty() { vec![] } else { vec![("content-type".into(), mime.into())] };
        let meta = Meta {
            mode: Some(RequestMode::NoCors), dest, client: &crate::Initiator::of(&init),
            url_list: &[url], status, headers: &headers,
        };
        MediaRanges::default().gate_protected((), &req, &meta, ResponseType::Basic, Box::new(body), validate)
    }

    fn never(_: &[u8], _: Option<&str>) -> bool {
        panic!("this case should be decided without a script parser")
    }

    #[test]
    fn ambiguous_responses_wait_for_the_whole_source_and_replay_it_exactly() {
        let mut source = vec![b' '; SNIFF_WINDOW * 3];
        source.extend_from_slice(b"'use strict'; window.ok = true;");
        let mut result = classify("application/json; charset=utf-16", Script, 200, Cursor::new(source.clone()), |s, enc| {
            assert_eq!(enc, Some("utf-16"));
            s == source
        }).unwrap();
        let mut read = Vec::new();
        result.body.read_to_end(&mut read).unwrap();
        assert_eq!(source, read);
        for mime in ["", "text/plain", "application/octet-stream", "application/json", "text/html"] {
            let mut hidden = vec![b' '; SNIFF_WINDOW * 3];
            hidden.extend_from_slice(br#"{"value":100}"#);
            let mut called = false;
            let response = classify(mime, Empty, 200, Cursor::new(hidden.clone()), |bytes, label| {
                assert_eq!(bytes, hidden);
                assert!(label.is_none());
                called = true;
                false
            });
            assert!(called && matches!(response, Err(GateError::Blocked(_))), "{mime}");
        }
    }

    #[test]
    fn the_source_limit_and_late_read_errors_fail_closed() {
        let at_limit = io::repeat(b'a').take(MAX_SCRIPT_BYTES as u64);
        assert!(classify("text/plain", Script, 200, at_limit, |b, _| b.len() == MAX_SCRIPT_BYTES).is_ok());
        let over_limit = io::repeat(b'a').take(MAX_SCRIPT_BYTES as u64 + 1);
        assert!(matches!(classify("text/plain", Script, 200, over_limit, never), Err(GateError::Blocked(_))));
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::from(io::ErrorKind::ConnectionReset))
            }
        }
        let late = io::repeat(b'a').take(SNIFF_WINDOW as u64 + 2).chain(Broken);
        assert!(matches!(classify("text/plain", Script, 200, late, never), Err(GateError::Read(_))));
    }

    #[test]
    fn missing_mime_can_acknowledge_an_opaque_fetch_without_handing_out_bytes() {
        let url = Url::parse_absolute("https://cdn.test/resource").unwrap();
        let init = Url::parse_absolute("https://owner.test/").unwrap();
        let mut req = Request::get(url.clone()).with_dest(Empty);
        req.mode = Some(RequestMode::NoCors);
        let mut meta = Meta {
            mode: req.mode, dest: Empty, client: &crate::Initiator::of(&init),
            url_list: &[url], status: 200, headers: &[],
        };
        let gate = |meta: &Meta, kind| {
            let body = Box::new(Cursor::new(&br#"{"value":100}"#[..]));
            MediaRanges::default().gate_protected((), &req, meta, kind, body, never)
        };
        let mut result = gate(&meta, ResponseType::Opaque).unwrap();
        assert_eq!(result.body.read(&mut [0; 1]).unwrap(), 0);
        assert!(gate(&meta, ResponseType::Basic).is_err());
        meta.status = 404;
        assert!(gate(&meta, ResponseType::Opaque).is_err());
        meta.status = 200;
        let headers = [("x-content-type-options".into(), "nosniff".into())];
        meta.headers = &headers;
        assert!(gate(&meta, ResponseType::Opaque).is_err());
    }

    #[test]
    fn require_media_signatures_for_the_right_request_state() {
        let movie: &[u8] = b"\x00\x00\x00\x10ftypmp42\x00\x00\x00\x00";
        let png: &[u8] = b"\x89PNG\r\n\x1a\n";
        for dest in [Image, Empty, Script] {
            assert!(classify("video/mp4", dest, 200, movie, never).is_err());
            assert!(classify("image/png", dest, 200, png, never).is_ok());
        }
        for dest in [Audio, Video] {
            assert!(classify("video/mp4", dest, 200, movie, never).unwrap().media_start);
            for status in [201, 202, 204, 301, 404] {
                assert!(classify("video/mp4", dest, status, movie, never).is_err());
            }
            assert!(classify("application/octet-stream", dest, 200, png, never).is_err());
        }
        for mime in ["image/png", "video/mp4", "audio/mp3", "application/wasm"] {
            assert!(classify(mime, Image, 200, &b"not a picture"[..], never).is_err());
        }
        assert!(classify("font/woff2", Font, 200, &b"not a font"[..], never).is_err());
        assert!(classify("font/woff2", Font, 200, &b"wOF2data"[..], never).is_ok());
        assert!(classify("image/png", Image, 200, &b"\x89PNG"[..], never).is_err());
    }
}
