//! Permissions Policy: the `Permissions-Policy` response header and the
//! `allow` attribute of frames, evaluated for one feature.

use crate::frames::is_opaque_origin;
use std::collections::HashMap;

#[derive(Debug, PartialEq)]
pub(crate) enum Item {
    Star,
    SelfOrigin,
    Src,
    Origin(String),
}

/// Split at `sep` outside parentheses and double quotes.
fn split_top(text: &str, sep: char) -> Vec<&str> {
    let (mut out, mut depth, mut quoted, mut start) = (Vec::new(), 0i32, false, 0usize);
    for (i, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            c if c == sep && !quoted && depth == 0 => {
                out.push(&text[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

fn item(token: &str) -> Option<Item> {
    let t = token.trim();
    Some(match t {
        "*" => Item::Star,
        "self" | "'self'" => Item::SelfOrigin,
        "src" | "'src'" => Item::Src,
        "'none'" | "none" => return None,
        _ => Item::Origin(t.trim_matches('"').trim_end_matches('/').to_ascii_lowercase()),
    })
}

/// The header's dictionary: feature -> allowlist (empty: `()`, nobody).
pub(crate) fn parse_header(header: &str) -> HashMap<String, Vec<Item>> {
    let mut out = HashMap::new();
    for member in split_top(header, ',') {
        let Some((name, value)) = member.split_once('=') else { continue };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        let inner = value.strip_prefix('(').and_then(|v| v.split_once(')')).map(|(v, _)| v).unwrap_or(value);
        let items = inner.split_ascii_whitespace().filter_map(item).collect();
        out.insert(name, items);
    }
    out
}

/// The same origin. The serialization "null" stands for any opaque origin,
/// so it is never equal to anything, itself included; an opaque origin that
/// is to be recognized comes as `null#<id>` (see `frames::policy_origin`).
fn same(a: &str, b: &str) -> bool {
    a == b && a != "null"
}

/// Does an allowlist entry naming `listed` cover `origin`? An opaque origin
/// is covered by no written one.
fn names(listed: &str, origin: &str) -> bool {
    !is_opaque_origin(origin) && listed == origin.to_ascii_lowercase()
}

/// Does the document's own header enable `feature` for `origin`?
pub(crate) fn header_allows(header: Option<&str>, feature: &str, origin: &str, document_origin: &str, default_self: bool) -> bool {
    match header.map(parse_header).and_then(|mut m| m.remove(feature)) {
        None => !default_self || same(origin, document_origin),
        Some(items) => items.iter().any(|i| match i {
            Item::Star => true,
            Item::SelfOrigin => same(origin, document_origin),
            Item::Src => false,
            Item::Origin(o) => names(o, origin),
        }),
    }
}

/// Does the frame's `allow` attribute enable `feature` for the document in
/// it (`child_origin`) embedded by a document of `parent_origin`?
/// `declared_origin` is the one the element names for its document (`'src'`,
/// which a bare entry means too): a document that navigated elsewhere does
/// not keep what was delegated.
pub(crate) fn container_allows(allow: Option<&str>, feature: &str, parent_origin: &str, child_origin: &str, declared_origin: &str, default_self: bool) -> bool {
    let directive = allow.and_then(|a| {
        a.split(';').map(str::trim).find(|d| d.split_ascii_whitespace().next().is_some_and(|n| n.eq_ignore_ascii_case(feature)))
    });
    let Some(directive) = directive else { return !default_self || same(child_origin, parent_origin) };
    let is_src = || match is_opaque_origin(declared_origin) {
        true => is_opaque_origin(child_origin),
        false => same(child_origin, declared_origin),
    };
    let values: Vec<&str> = directive.split_ascii_whitespace().skip(1).collect();
    if values.is_empty() {
        return is_src();
    }
    values.iter().any(|v| match item(v) {
        Some(Item::Star) => true,
        Some(Item::Src) => is_src(),
        Some(Item::SelfOrigin) => same(child_origin, parent_origin),
        Some(Item::Origin(o)) => names(&o, child_origin),
        None => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_and_allow_attribute() {
        let h = Some("camera=(), geolocation=(self \"https://a.test\"), web-share=*");
        assert!(!header_allows(h, "camera", "https://x.test", "https://x.test", true));
        assert!(header_allows(h, "geolocation", "https://a.test", "https://x.test", true));
        assert!(header_allows(h, "geolocation", "https://x.test", "https://x.test", true));
        assert!(!header_allows(h, "geolocation", "https://b.test", "https://x.test", true));
        assert!(header_allows(h, "web-share", "https://b.test", "https://x.test", true));
        // Undeclared: the default allowlist.
        assert!(header_allows(None, "camera", "https://x.test", "https://x.test", true));
        assert!(!header_allows(None, "camera", "https://y.test", "https://x.test", true));
        assert!(header_allows(None, "sync-xhr", "https://y.test", "https://x.test", false));
        let allow = Some("camera 'self'; microphone *; web-share https://c.test; geolocation 'none'; fullscreen");
        let at = |feature, child| container_allows(allow, feature, "https://p.test", child, "https://c.test", true);
        assert!(at("camera", "https://p.test"));
        assert!(!at("camera", "https://c.test"));
        assert!(at("microphone", "https://c.test"));
        assert!(at("web-share", "https://c.test"));
        assert!(!at("geolocation", "https://p.test"));
        assert!(at("fullscreen", "https://c.test"));
        assert!(!container_allows(None, "camera", "https://p.test", "https://c.test", "https://c.test", true));
        assert!(container_allows(None, "camera", "https://p.test", "https://p.test", "https://c.test", true));
    }

    #[test]
    fn a_bare_entry_and_src_cover_the_declared_origin_only() {
        for allow in ["camera", "camera 'src'", "camera src"] {
            let at = |child, declared| container_allows(Some(allow), "camera", "https://p.test", child, declared, true);
            assert!(at("https://c.test", "https://c.test"), "{allow}");
            assert!(!at("https://evil.test", "https://c.test"), "{allow}");
            assert!(!at("https://p.test", "https://c.test"), "{allow}");
            assert!(!at("null#4", "https://c.test"), "{allow}");
            assert!(!at("https://c.test", "null"), "{allow}");
            assert!(at("null#4", "null"), "{allow}");
        }
        assert!(container_allows(Some("camera *"), "camera", "https://p.test", "https://evil.test", "https://c.test", true));
    }

    #[test]
    fn opaque_origins_never_match_by_their_serialization() {
        let at = |allow, parent, child| container_allows(allow, "camera", parent, child, "https://c.test", true);
        assert!(!at(Some("camera 'self'"), "null", "null"));
        assert!(!at(Some("camera null"), "https://p.test", "null#4"));
        assert!(!at(Some("camera \"null\""), "https://p.test", "null"));
        assert!(!at(None, "null", "null"));
        // An inherited opaque origin is the same one.
        assert!(at(None, "null#2", "null#2"));
        assert!(!at(None, "null#2", "null#3"));
        assert!(!header_allows(None, "camera", "null", "null", true));
        assert!(!header_allows(Some("camera=self"), "camera", "null", "null", true));
        assert!(!header_allows(Some("camera=(\"null\")"), "camera", "null#4", "https://p.test", true));
        assert!(header_allows(None, "camera", "null#2", "null#2", true));
    }
}
