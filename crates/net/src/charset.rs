//! Bytes -> String with charset detection (BOM, HTTP header hint,
//! `<meta charset>` sniffing, UTF-8 validation, Windows-1252 fallback).

use crate::encoding::{bom_sniff, Encoding};

/// Decode `body` to text. `hint` is the charset from the HTTP header.
/// Order: byte order mark, the hint, `<meta charset>` in the first 2 KiB,
/// then UTF-8 when the bytes are valid UTF-8, else windows-1252.
pub fn decode_text(body: &[u8], hint: Option<&str>) -> String {
    decode_text_with_encoding(body, hint).0
}

/// [`decode_text`], also returning the encoding used (its name).
pub fn decode_text_with_encoding(body: &[u8], hint: Option<&str>) -> (String, &'static str) {
    decode_document(body, hint, None)
}

/// Decode an HTML document: [`decode_text_with_encoding`], where an HTTP
/// charset that is not an encoding label counts as none, and a document
/// that declares no encoding takes `inherited` (its same-origin parent's).
pub fn decode_document(body: &[u8], hint: Option<&str>, inherited: Option<&str>) -> (String, &'static str) {
    if let Some((enc, n)) = bom_sniff(body) {
        return (enc.decode_without_bom(&body[n..]), enc.name());
    }
    let hint = hint.map(|h| h.trim().trim_matches(|c| c == '"' || c == '\'')).filter(|h| Encoding::for_label(h).is_some());
    let (label, utf16_markup) = match hint {
        Some(h) => (Some(h.to_string()), false),
        None => match sniff_declared(body) {
            Some((l, u)) => (Some(l), u),
            None => (inherited.map(str::to_string), false),
        },
    };
    if let Some(mut enc) = label.as_deref().and_then(Encoding::for_label) {
        // A document's encoding is never UTF-16 from a label alone
        // (HTML "get an encoding" for meta: UTF-16 means UTF-8), nor
        // `replacement` for text that is plainly UTF-8.
        if hint.is_none() && !utf16_markup && (enc == Encoding::UTF_16BE || enc == Encoding::UTF_16LE) {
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

/// The encoding a document declares in its first bytes, as Blink and
/// WebKit find it: an XML declaration's `encoding` (also honored in
/// HTML), then `<meta charset>` / `<meta http-equiv=content-type>` found
/// by tokenizing the start of the document (skipping comments and the
/// contents of `<title>`, `<script>`, `<style>`, ...) for 1024 bytes and
/// beyond while still in the head; `None` when there is none.
pub fn sniff_meta_charset(head: &[u8]) -> Option<String> {
    sniff_declared(head).map(|(label, _)| label)
}

/// [`sniff_meta_charset`], also telling whether the encoding was detected
/// from UTF-16 markup (`<?x` as UTF-16 code units), which keeps UTF-16.
fn sniff_declared(bytes: &[u8]) -> Option<(String, bool)> {
    if bytes.starts_with(b"<\0?\0x\0") {
        return Some(("utf-16le".into(), true));
    }
    if bytes.starts_with(b"\0<\0?\0x") {
        return Some(("utf-16be".into(), true));
    }
    let xml = xml_declaration_encoding(bytes);
    meta_scan(bytes).or(xml).map(|label| (label, false))
}

/// The `encoding` of an XML declaration that starts the bytes (Blink's
/// `FindXMLEncoding`: case-sensitive, quoted, no space inside the quotes).
fn xml_declaration_encoding(bytes: &[u8]) -> Option<String> {
    if !bytes.starts_with(b"<?xml") {
        return None;
    }
    let decl = &bytes[..bytes.iter().position(|&b| b == b'>')?];
    let mut pos = find(decl, b"encoding")? + b"encoding".len();
    let skip_ws = |pos: &mut usize| while *pos < decl.len() && decl[*pos] <= b' ' { *pos += 1; };
    skip_ws(&mut pos);
    if decl.get(pos) != Some(&b'=') {
        return None;
    }
    pos += 1;
    skip_ws(&mut pos);
    let quote = *decl.get(pos)?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let start = pos + 1;
    let len = decl[start..].iter().position(|&b| b == quote)?;
    let label = std::str::from_utf8(&decl[start..start + len]).ok()?;
    // (Blink does not trim the label.)
    (!label.starts_with(|c: char| c.is_ascii_whitespace()) && !label.ends_with(|c: char| c.is_ascii_whitespace()) && Encoding::for_label(label).is_some())
        .then(|| label.to_string())
}

/// Blink's `HTMLMetaCharsetParser`: tokenize until a `<meta>` names a
/// supported encoding, or until 1024 bytes are consumed once a tag that
/// does not belong in the head was seen.
fn meta_scan(bytes: &[u8]) -> Option<String> {
    const UNCONDITIONAL: usize = 1024;
    // (Bounded: a head of inline scripts does not scan a whole document.)
    let bytes = &bytes[..bytes.len().min(64 * 1024)];
    let lower = |b: u8| b.to_ascii_lowercase();
    let mut pos = 0;
    let mut in_head = true;
    while pos < bytes.len() {
        if !in_head && pos >= UNCONDITIONAL {
            return None;
        }
        if bytes[pos] != b'<' {
            // A text token runs to the next `<`.
            pos = bytes[pos..].iter().position(|&b| b == b'<').map_or(bytes.len(), |o| pos + o);
            continue;
        }
        let rest = &bytes[pos..];
        if rest.starts_with(b"<!--") {
            // `<!-->` and `<!--->` are empty comments.
            let body = pos + 4;
            pos = if bytes[body..].starts_with(b">") { body + 1 } else if bytes[body..].starts_with(b"->") { body + 2 } else {
                find(&bytes[body..], b"-->").map_or(bytes.len(), |o| body + o + 3)
            };
            continue;
        }
        if rest.starts_with(b"<!") || rest.starts_with(b"<?") {
            pos = bytes[pos..].iter().position(|&b| b == b'>').map_or(bytes.len(), |o| pos + o + 1);
            continue;
        }
        let end_tag = rest.starts_with(b"</");
        let name_start = pos + if end_tag { 2 } else { 1 };
        if !bytes.get(name_start).is_some_and(|b| b.is_ascii_alphabetic()) {
            if end_tag && bytes.get(name_start) == Some(&b'>') {
                pos = name_start + 1;
            } else if end_tag {
                // `</` + non-letter: a bogus comment.
                pos = bytes[pos..].iter().position(|&b| b == b'>').map_or(bytes.len(), |o| pos + o + 1);
            } else {
                pos += 1;
            }
            continue;
        }
        let (name, attrs, next) = scan_tag(bytes, name_start);
        pos = next;
        if !end_tag {
            if name == "meta" {
                if let Some(label) = meta_encoding(&attrs) {
                    return Some(label);
                }
            }
            // The tokenizer state the tag switches to: skip to its end tag.
            let raw = matches!(name.as_str(), "title" | "textarea" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript" | "script");
            if name == "plaintext" {
                return None;
            }
            if raw {
                let mut i = pos;
                pos = bytes.len();
                while let Some(o) = find(&bytes[i..], b"</") {
                    let at = i + o + 2;
                    let candidate = &bytes[at..bytes.len().min(at + name.len())];
                    let follows = bytes.get(at + name.len()).copied();
                    if candidate.len() == name.len() && candidate.iter().map(|&b| lower(b)).eq(name.bytes())
                        && matches!(follows, None | Some(b'\t' | b'\n' | b'\x0c' | b'\r' | b' ' | b'/' | b'>')) {
                        pos = at - 2;
                        break;
                    }
                    i = at;
                }
            }
        }
        if !matches!(name.as_str(), "script" | "noscript" | "style" | "link" | "meta" | "object" | "title" | "base")
            && (end_tag || !matches!(name.as_str(), "html" | "head")) {
            in_head = false;
        }
    }
    None
}

/// A tag's lower-case name and attributes (values with character
/// references decoded) from the name at `start`; also the position after
/// the tag.
fn scan_tag(bytes: &[u8], start: usize) -> (String, Vec<(String, String)>, usize) {
    let is_ws = |b: u8| matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ');
    let mut i = start;
    while i < bytes.len() && !is_ws(bytes[i]) && bytes[i] != b'/' && bytes[i] != b'>' {
        i += 1;
    }
    let name: String = bytes[start..i].iter().map(|&b| b.to_ascii_lowercase() as char).collect();
    let mut attrs = Vec::new();
    loop {
        while i < bytes.len() && (is_ws(bytes[i]) || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            return (name, attrs, i);
        }
        if bytes[i] == b'>' {
            return (name, attrs, i + 1);
        }
        let n0 = i;
        i += 1;
        while i < bytes.len() && !is_ws(bytes[i]) && !matches!(bytes[i], b'/' | b'>' | b'=') {
            i += 1;
        }
        let attr: String = bytes[n0..i].iter().map(|&b| b.to_ascii_lowercase() as char).collect();
        let mut j = i;
        while j < bytes.len() && is_ws(bytes[j]) {
            j += 1;
        }
        let mut value = Vec::new();
        if bytes.get(j) == Some(&b'=') {
            j += 1;
            while j < bytes.len() && is_ws(bytes[j]) {
                j += 1;
            }
            match bytes.get(j) {
                Some(&q) if q == b'"' || q == b'\'' => {
                    let v0 = j + 1;
                    let len = bytes[v0..].iter().position(|&b| b == q).unwrap_or(bytes.len() - v0);
                    value.extend_from_slice(&bytes[v0..v0 + len]);
                    j = (v0 + len + 1).min(bytes.len());
                }
                _ => {
                    let v0 = j;
                    while j < bytes.len() && !is_ws(bytes[j]) && bytes[j] != b'>' {
                        j += 1;
                    }
                    value.extend_from_slice(&bytes[v0..j]);
                }
            }
            i = j;
        }
        if !attrs.iter().any(|(n, _): &(String, String)| *n == attr) {
            attrs.push((attr, decode_references(&value)));
        }
    }
}

/// Bytes as Latin-1 text with numeric and the basic named character
/// references decoded (enough for encoding labels).
fn decode_references(v: &[u8]) -> String {
    let text: String = v.iter().map(|&b| b as char).collect();
    if !text.contains('&') {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let tail = &rest[1..];
        let numeric = tail.strip_prefix('#').and_then(|t| {
            let (digits, radix) = match t.strip_prefix(['x', 'X']) { Some(h) => (h, 16), None => (t, 10) };
            let n = digits.find(|c: char| !c.is_digit(radix)).unwrap_or(digits.len());
            let c = u32::from_str_radix(&digits[..n], radix).ok().and_then(char::from_u32)?;
            let used = 1 + (t.len() - digits.len()) + n + usize::from(digits[n..].starts_with(';'));
            (n > 0).then_some((c, used))
        });
        let named = [("amp;", '&'), ("lt;", '<'), ("gt;", '>'), ("quot;", '"'), ("apos;", '\'')].iter().find(|(n, _)| tail.starts_with(n)).map(|(n, c)| (*c, n.len()));
        match numeric.or(named) {
            Some((c, used)) => {
                out.push(c);
                rest = &rest[1 + used..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The supported encoding label a `<meta>` declares (HTML "prescan":
/// `charset`, or `http-equiv=content-type` with a `content` charset).
fn meta_encoding(attrs: &[(String, String)]) -> Option<String> {
    let get = |n: &str| attrs.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
    let label = match get("charset") {
        Some(c) => c.to_string(),
        None => {
            if !get("http-equiv").is_some_and(|h| h.eq_ignore_ascii_case("content-type")) {
                return None;
            }
            content_charset(get("content")?)?
        }
    };
    Encoding::for_label(&label).is_some().then_some(label.trim().to_ascii_lowercase())
}

/// HTML "extract a character encoding from a meta element".
fn content_charset(content: &str) -> Option<String> {
    let lower = content.to_ascii_lowercase();
    let mut from = 0;
    loop {
        let at = from + lower[from..].find("charset")?;
        let mut i = at + 7;
        let b = lower.as_bytes();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b.get(i) != Some(&b'=') {
            from = at + 7;
            continue;
        }
        i += 1;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let v = &content[i..];
        return match v.as_bytes().first() {
            Some(&q) if q == b'"' || q == b'\'' => v[1..].find(q as char).map(|e| v[1..1 + e].to_string()),
            Some(_) => Some(v.split(|c: char| c.is_ascii_whitespace() || c == ';').next().unwrap_or("").to_string()).filter(|s| !s.is_empty()),
            None => None,
        };
    }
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

    #[test]
    fn meta_scan_follows_the_tokenizer() {
        // Comments, titles and scripts hide a meta; references decode.
        assert_eq!(sniff_meta_charset(b"<!--<meta charset=koi8-r>--><META CHARSET = iso-8859-5 >").as_deref(), Some("iso-8859-5"));
        assert_eq!(sniff_meta_charset(b"<title><meta charset=koi8-r></title>"), None);
        assert_eq!(sniff_meta_charset(b"<script>'<meta charset=koi8-r>'</script>"), None);
        assert_eq!(sniff_meta_charset(b"<meta charset=\"&#119;indows-1251\">").as_deref(), Some("windows-1251"));
        // A bogus label does not stop the scan.
        assert_eq!(sniff_meta_charset(b"<meta charset=bogus><meta charset=windows-1251>").as_deref(), Some("windows-1251"));
        // Past 1024 bytes, only while in the head.
        let pad = " ".repeat(1100);
        assert_eq!(sniff_meta_charset(format!("<head>{pad}<meta charset=windows-1251>").as_bytes()).as_deref(), Some("windows-1251"));
        assert_eq!(sniff_meta_charset(format!("<head></head>{pad}<meta charset=windows-1251>").as_bytes()), None);
        // XML declarations; a meta after them wins.
        assert_eq!(sniff_meta_charset(b"<?xml version=\"1.0\" encoding=\"windows-1251\"?><p>").as_deref(), Some("windows-1251"));
        assert_eq!(sniff_meta_charset(b"<?xml encoding=\" windows-1251 \"?>"), None);
        assert_eq!(sniff_meta_charset(b"<?XML encoding=\"windows-1251\"?>"), None);
        assert_eq!(sniff_meta_charset(b"<?xml encoding=\"windows-1251\"?><meta charset=windows-1253>").as_deref(), Some("windows-1253"));
        let (_, enc) = decode_text_with_encoding(b"<\0?\0x\0m\0l\0", None);
        assert_eq!(enc, "UTF-16LE");
    }
}
