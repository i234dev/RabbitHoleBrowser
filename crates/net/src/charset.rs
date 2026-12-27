//! Bytes -> String with charset detection (BOM, HTTP header hint,
//! `<meta charset>` sniffing, UTF-8 validation, Windows-1252 fallback).

use crate::encoding::{bom_sniff, Encoding};

/// Normalize a classic script element's fallback once, when it is prepared.
/// Only names from the Encoding Standard table can enter a request. Bound
/// the input before the label lookup allocates a lower-case copy.
pub fn script_encoding(label: &str) -> Option<&'static str> {
    script_label(label).map(Encoding::name)
}

fn script_label(label: &str) -> Option<Encoding> {
    let label = label.trim_matches(['\t', '\n', '\x0c', '\r', ' ']);
    if label.len() > 64 {
        return None;
    }
    Encoding::for_label(label)
}

/// Shared by the opaque-response check and classic script execution. A
/// script never gets HTML meta sniffing. Keep the existing UTF-8 / legacy
/// byte fallback when no usable label is available.
pub fn decode_script(body: &[u8], http_charset: Option<&str>, fallback: Option<&str>) -> String {
    if let Some((enc, n)) = bom_sniff(body) {
        return enc.decode_without_bom(&body[n..]);
    }
    if let Some(enc) = http_charset.and_then(script_label).or_else(|| fallback.and_then(script_label)) {
        return enc.decode_without_bom(body);
    }
    match std::str::from_utf8(body) {
        Ok(s) => s.to_owned(),
        Err(_) => Encoding::WINDOWS_1252.decode_without_bom(body),
    }
}

/// Decode `body` to text. `hint` is the charset from the HTTP header.
/// Order: byte order mark, the hint, `<meta charset>` in the first 2 KiB,
/// then UTF-8 when the bytes are valid UTF-8, else windows-1252.
pub fn decode_text(body: &[u8], hint: Option<&str>) -> String {
    decode_text_with_encoding(body, hint).0
}

/// [`decode_text`], also returning the encoding used (its name).
pub fn decode_text_with_encoding(body: &[u8], hint: Option<&str>) -> (String, &'static str) {
    if let Some((enc, n)) = bom_sniff(body) {
        return (enc.decode_without_bom(&body[n..]), enc.name());
    }
    let label = hint.map(|h| h.trim().trim_matches(|c| c == '"' || c == '\'').to_string()).or_else(|| sniff_meta_charset(&body[..body.len().min(2048)]));
    if let Some(mut enc) = label.as_deref().and_then(Encoding::for_label) {
        // A document's encoding is never UTF-16 from a label alone
        // (HTML "get an encoding" for meta: UTF-16 means UTF-8), nor
        // `replacement` for text that is plainly UTF-8.
        if hint.is_none() && (enc == Encoding::UTF_16BE || enc == Encoding::UTF_16LE) {
            enc = Encoding::UTF_8;
        }
        if enc.name() == "x-user-defined" && hint.is_none() {
            enc = Encoding::WINDOWS_1252;
        }
        return (enc.decode_without_bom(body), enc.name());
    }
    match std::str::from_utf8(body) {
        Ok(s) => (s.to_string(), "UTF-8"),
        Err(_) => (Encoding::WINDOWS_1252.decode_without_bom(body), "windows-1252"),
    }
}

/// [`decode_text_with_encoding`] for a document that arrives in pieces: the
/// pieces' texts together are the text the whole body gives.
pub struct TextStream {
    hint: Option<String>,
    /// Bytes not decoded yet: the start, until the encoding is known, and the
    /// first bytes of a UTF-8 character.
    held: Vec<u8>,
    state: StreamState,
}

enum StreamState {
    /// Waiting for a byte order mark or a `<meta charset>`.
    Start,
    /// UTF-8. `guessed`: nothing said so, it only looked like it so far.
    Utf8 { guessed: bool },
    Other(crate::encoding::Decoder),
}

/// The text was taken for UTF-8 and is not: decode the whole body instead.
#[derive(Debug, PartialEq, Eq)]
pub struct NotUtf8;

impl TextStream {
    /// `hint` is the charset of the HTTP header.
    pub fn new(hint: Option<&str>) -> TextStream {
        TextStream { hint: hint.map(str::to_owned), held: Vec::new(), state: StreamState::Start }
    }

    /// Append the text of `bytes` to `out`, as far as it is certain. After an
    /// error the stream is of no more use.
    pub fn push(&mut self, bytes: &[u8], out: &mut String) -> Result<(), NotUtf8> {
        self.held.extend_from_slice(bytes);
        self.decode(false, out)
    }

    /// The end of the body: append the rest and name the encoding.
    pub fn finish(mut self, out: &mut String) -> Result<&'static str, NotUtf8> {
        self.decode(true, out)?;
        Ok(self.encoding())
    }

    /// The name of the encoding of the text so far.
    pub fn encoding(&self) -> &'static str {
        match &self.state {
            StreamState::Other(decoder) => decoder.encoding().name(),
            _ => Encoding::UTF_8.name(),
        }
    }

    fn decode(&mut self, last: bool, out: &mut String) -> Result<(), NotUtf8> {
        if matches!(self.state, StreamState::Start) && !self.start(last) {
            return Ok(());
        }
        match &mut self.state {
            StreamState::Start => {}
            StreamState::Other(decoder) => {
                let _ = decoder.decode(&self.held, last, false, out);
                self.held.clear();
            }
            StreamState::Utf8 { guessed } => {
                let mut from = 0;
                loop {
                    let error = match std::str::from_utf8(&self.held[from..]) {
                        Ok(text) => {
                            out.push_str(text);
                            from = self.held.len();
                            break;
                        }
                        Err(error) => error,
                    };
                    let good = from + error.valid_up_to();
                    out.push_str(std::str::from_utf8(&self.held[from..good]).unwrap_or_default());
                    from = good;
                    let bad = match error.error_len() {
                        Some(n) => n,
                        // The rest of the character may still come.
                        None if !last => break,
                        None => self.held.len() - good,
                    };
                    if *guessed {
                        return Err(NotUtf8);
                    }
                    out.push('\u{fffd}');
                    from += bad;
                }
                self.held.drain(..from);
            }
        }
        Ok(())
    }

    /// Settle the encoding, by the rules of [`decode_text_with_encoding`].
    /// False: more bytes are needed.
    fn start(&mut self, last: bool) -> bool {
        if self.held.len() < 3 && !last {
            return false;
        }
        let (enc, guessed) = if let Some((enc, n)) = bom_sniff(&self.held) {
            self.held.drain(..n);
            (enc, false)
        } else {
            let label = match &self.hint {
                Some(hint) => Some(hint.trim().trim_matches(|c| c == '"' || c == '\'').to_string()),
                None => {
                    // Whole tags only: half a label names another encoding.
                    let head = &self.held[..self.held.len().min(2048)];
                    let whole = if last || self.held.len() >= 2048 { head.len() } else { head.iter().rposition(|&b| b == b'>').map_or(0, |at| at + 1) };
                    let found = sniff_meta_charset(&head[..whole]);
                    if found.is_none() && !last && self.held.len() < 2048 {
                        return false;
                    }
                    found
                }
            };
            match label.as_deref().and_then(Encoding::for_label) {
                Some(enc) if self.hint.is_none() && (enc == Encoding::UTF_16BE || enc == Encoding::UTF_16LE) => (Encoding::UTF_8, false),
                Some(enc) if self.hint.is_none() && enc.name() == "x-user-defined" => (Encoding::WINDOWS_1252, false),
                Some(enc) => (enc, false),
                None => (Encoding::UTF_8, true),
            }
        };
        self.state = if enc == Encoding::UTF_8 { StreamState::Utf8 { guessed } } else { StreamState::Other(enc.new_decoder()) };
        true
    }
}

/// Whether `body` decodes without errors in the encoding named `name` (as
/// chosen by [`decode_text_with_encoding`]; a byte order mark is skipped).
/// XML treats malformed input as a fatal well-formedness error (XML 1.0
/// §4.3.3), where HTML decoding substitutes U+FFFD.
pub fn decodes_cleanly(body: &[u8], name: &str) -> bool {
    let (enc, body) = match bom_sniff(body) {
        Some((enc, n)) => (enc, &body[n..]),
        None => match Encoding::for_label(name) {
            Some(enc) => (enc, body),
            None => return true,
        },
    };
    if enc == Encoding::UTF_8 {
        return std::str::from_utf8(body).is_ok();
    }
    let mut out = String::with_capacity(body.len());
    enc.new_decoder().decode(body, true, true, &mut out).is_ok()
}

/// Decode a style sheet (CSS Syntax 3 §3.2): byte order mark, then the
/// HTTP charset, then an `@charset "...";` rule at the very start (UTF-16
/// labels mean UTF-8 there), then as [`decode_text`] without a hint.
pub fn decode_css(body: &[u8], hint: Option<&str>) -> String {
    if bom_sniff(body).is_some() {
        return decode_text(body, None);
    }
    if let Some(enc) = hint.map(|h| h.trim().trim_matches(|c| c == '"' || c == '\'')).and_then(Encoding::for_label) {
        return enc.decode_without_bom(body);
    }
    const PREFIX: &[u8] = b"@charset \"";
    if body.starts_with(PREFIX) {
        let rest = &body[PREFIX.len()..body.len().min(1024)];
        if let Some(end) = rest.windows(2).position(|w| w == b"\";") {
            if let Some(mut enc) = std::str::from_utf8(&rest[..end]).ok().and_then(Encoding::for_label) {
                if enc == Encoding::UTF_16BE || enc == Encoding::UTF_16LE {
                    enc = Encoding::UTF_8;
                }
                return enc.decode_without_bom(body);
            }
        }
    }
    match std::str::from_utf8(body) {
        Ok(s) => s.to_string(),
        Err(_) => Encoding::WINDOWS_1252.decode_without_bom(body),
    }
}

/// Look for `<meta charset=...>` / `http-equiv` content-type in the first
/// 2 KiB of an HTML document.
pub fn sniff_meta_charset(head: &[u8]) -> Option<String> {
    let head = &head[..head.len().min(2048)];
    let lower: Vec<u8> = head.iter().map(|b| b.to_ascii_lowercase()).collect();
    let mut pos = 0;
    while let Some(off) = find(&lower[pos..], b"<meta") {
        let start = pos + off;
        let end = find(&lower[start..], b">").map(|e| start + e).unwrap_or(lower.len());
        let tag = &lower[start..end];
        if let Some(c) = find(tag, b"charset") {
            let mut i = c + b"charset".len();
            while i < tag.len() && tag[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < tag.len() && tag[i] == b'=' {
                i += 1;
                while i < tag.len() && (tag[i].is_ascii_whitespace() || tag[i] == b'"' || tag[i] == b'\'') {
                    i += 1;
                }
                let vstart = i;
                while i < tag.len()
                    && !tag[i].is_ascii_whitespace()
                    && !matches!(tag[i], b'"' | b'\'' | b';' | b'/' | b'>')
                {
                    i += 1;
                }
                if i > vstart {
                    return Some(String::from_utf8_lossy(&tag[vstart..i]).into_owned());
                }
            }
        }
        pos = end;
    }
    None
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod css_tests {
    use super::decode_css;

    #[test]
    fn css_encoding_from_http_then_at_charset() {
        // "\u{3042}" in Shift_JIS is 0x82 0xA0.
        let sjis = b"@charset \"windows-1252\"; .\x82\xa0 {}";
        assert!(decode_css(sjis, Some("Shift_JIS")).contains('\u{3042}'));
        let at = b"@charset \"shift_jis\"; .\x82\xa0 {}";
        assert!(decode_css(at, None).contains('\u{3042}'));
        // UTF-16 labels in @charset mean UTF-8.
        assert_eq!(decode_css("@charset \"UTF-16LE\"; .\u{e9} {}".as_bytes(), None), "@charset \"UTF-16LE\"; .\u{e9} {}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_script_encoding_is_canonical_and_bounded() {
        assert_eq!(script_encoding("\t UtF-16 \n"), Some("UTF-16LE"));
        assert_eq!(script_encoding("latin1"), Some("windows-1252"));
        assert_eq!(script_encoding("utf-16\r\nX-Header: value"), None);
        assert_eq!(script_encoding(&"A".repeat(8192)), None);
        for name in crate::encoding::NAMES {
            assert_eq!(script_encoding(name), Some(name));
        }
    }

    #[test]
    fn classic_script_bom_then_http_then_element_without_html_sniffing() {
        let le = b"x\0=\x001\0";
        assert_eq!(decode_script(le, None, Some("UTF-16LE")), "x=1");
        assert_eq!(decode_script(le, Some("bad-label"), Some("utf-16")), "x=1");
        assert_eq!(decode_script(le, Some("utf-16"), Some("utf-8")), "x=1");
        assert_eq!(decode_script(b"\xfe\xff\0x\0=\x001", Some("utf-8"), Some("utf-16le")), "x=1");
        assert_eq!(decode_script(b"\xef\xbb\xbfx=1", Some("utf-16be"), Some("windows-1252")), "x=1");
        assert_eq!(decode_script(b"'\x80'", None, None), "'€'");
        assert_eq!(decode_script(b"'\x80'", Some("utf-8"), Some("windows-1252")), "'\u{fffd}'");
        let js = "// <meta charset=windows-1252>\n'€'";
        assert_eq!(decode_script(js.as_bytes(), None, None), js);
    }

    #[test]
    fn utf8_and_bom() {
        assert_eq!(decode_text("héllo".as_bytes(), None), "héllo");
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice("x".as_bytes());
        assert_eq!(decode_text(&bom, Some("iso-8859-1")), "x");
        // UTF-16LE BOM
        let mut u16le = vec![0xFF, 0xFE];
        for u in "hi".encode_utf16() {
            u16le.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_text(&u16le, None), "hi");
        let mut u16be = vec![0xFE, 0xFF];
        for u in "hi".encode_utf16() {
            u16be.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(decode_text(&u16be, None), "hi");
    }

    #[test]
    fn strict_decoding_check() {
        assert!(decodes_cleanly("caf\u{e9}".as_bytes(), "UTF-8"));
        assert!(!decodes_cleanly(b"invalid \xbf byte", "UTF-8"));
        assert!(decodes_cleanly(b"\xbf", "windows-1252"));
        assert!(!decodes_cleanly(b"\x82", "Shift_JIS"));
        // A byte order mark selects the encoding.
        assert!(decodes_cleanly(&[0xEF, 0xBB, 0xBF, b'x'], "windows-1252"));
    }

    #[test]
    fn latin1_fallback_and_hint() {
        let bytes = [b'c', b'a', b'f', 0xE9, b' ', 0x80];
        assert_eq!(decode_text(&bytes, None), "café €");
        assert_eq!(decode_text(&bytes, Some("ISO-8859-1")), "café €");
        assert_eq!(decode_text(&[0xA4], Some("iso-8859-15")), "€");
        assert_eq!(decode_text(&[0xA4], Some("latin1")), "¤");
        // Hint is honoured even for valid UTF-8 bytes.
        assert_eq!(decode_text("é".as_bytes(), Some("windows-1252")), "Ã©");
        // Unknown label with valid utf-8
        assert_eq!(decode_text("é".as_bytes(), Some("x-made-up")), "é");
        assert_eq!(decode_text(&[0x82, 0xA0], Some("shift_jis")), "あ");
        assert_eq!(decode_text(&[0xA4, 0xA2], Some("euc-jp")), "あ");
        assert_eq!(decode_text(&[0xB0, 0xA1], Some("euc-kr")), "가");
        assert_eq!(decode_text(&[0xA4, 0x40], Some("big5")), "一");
        assert_eq!(decode_text(&[0x81, 0x30, 0x81, 0x30], Some("gb18030")), "\u{80}");
        assert_eq!(decode_text(&[0xE4, 0xF6], Some("koi8-r")), "ДЖ");
        assert_eq!(decode_text(b"\x1b$B$\"\x1b(B", Some("iso-2022-jp")), "あ");
    }

    #[test]
    fn meta_sniffing() {
        let html = b"<!doctype html><html><head><META  CHARSET = 'ISO-8859-1' ><title>x</title>";
        assert_eq!(sniff_meta_charset(html).as_deref(), Some("iso-8859-1"));
        let html = b"<meta http-equiv=\"Content-Type\" content=\"text/html; charset=windows-1252\">";
        assert_eq!(sniff_meta_charset(html).as_deref(), Some("windows-1252"));
        let html = b"<meta name=viewport content=width=device-width><meta charset=utf-8>";
        assert_eq!(sniff_meta_charset(html).as_deref(), Some("utf-8"));
        assert_eq!(sniff_meta_charset(b"<p>no meta</p>"), None);
        let doc = b"<meta charset=iso-8859-1><p>caf\xe9</p>";
        assert_eq!(decode_text(doc, None), "<meta charset=iso-8859-1><p>café</p>");
    }

    /// Whatever the pieces, the stream gives what the whole body gives, or
    /// says that it cannot.
    #[test]
    fn a_stream_of_pieces_reads_like_the_whole_body() {
        let filler = "<p>x</p>".repeat(300);
        let cases: Vec<(Vec<u8>, Option<&str>, bool)> = vec![
            (Vec::new(), None, true),
            (b"x".to_vec(), None, true),
            ("caf\u{e9} \u{20ac} \u{1f600}".into(), None, true),
            ("caf\u{e9} \u{20ac} \u{1f600}".into(), Some("utf-8"), true),
            // Errors and a character cut short, in declared UTF-8.
            (b"a\xe2\x28b\xff\xf0\x9f\x98 c\xe2\x82".to_vec(), Some("utf-8"), true),
            (b"\xef\xbb\xbfcaf\xc3\xa9".to_vec(), Some("iso-8859-1"), true),
            (b"\xff\xfeh\0i\0".to_vec(), None, true),
            (b"<meta charset=iso-8859-1><p>caf\xe9</p>".to_vec(), None, true),
            (b"<meta charset='shift_jis'><p>\x82\xa0</p>".to_vec(), None, true),
            (b"<meta charset=utf-16><p>caf\xc3\xa9</p>".to_vec(), None, true),
            (b"<meta charset=nonsense><p>caf\xc3\xa9</p>".to_vec(), None, true),
            (format!("{filler}<meta charset=iso-8859-1>caf\u{e9}").into(), None, true),
            // Nobody said UTF-8, and it is not.
            ([filler.as_bytes(), b"caf\xe9"].concat(), None, false),
        ];
        for (body, hint, streams) in cases {
            let whole = decode_text_with_encoding(&body, hint);
            for size in [1, 2, 3, 7, 1000, body.len().max(1)] {
                let mut text = String::new();
                let mut stream = TextStream::new(hint);
                let pushed = body.chunks(size).try_for_each(|piece| stream.push(piece, &mut text));
                let end = pushed.and_then(|()| stream.finish(&mut text));
                let at = format!("{:?} in pieces of {size}", String::from_utf8_lossy(&body[..body.len().min(40)]));
                assert_eq!(end.is_ok(), streams, "{at}");
                if let Ok(encoding) = end {
                    assert_eq!((text, encoding), whole, "{at}");
                }
            }
        }
    }

    /// What was certain is given at once: a request can follow from it.
    #[test]
    fn a_stream_does_not_hold_certain_text_back() {
        let mut text = String::new();
        let mut stream = TextStream::new(Some("utf-8"));
        stream.push(b"<link href=a.css>\xc3", &mut text).unwrap();
        assert_eq!(text, "<link href=a.css>");
        let mut stream = TextStream::new(None);
        text.clear();
        stream.push(b"<title>a</title><meta char", &mut text).unwrap();
        assert_eq!(text, "");
        stream.push(b"set=utf-8><link href=a.css>", &mut text).unwrap();
        assert!(text.ends_with("<link href=a.css>"));
    }
}
