//! The Public Suffix List (<https://publicsuffix.org>), embedded in the
//! binary: public suffixes and registrable domains (eTLD+1).
//!
//! The data is `crates/net/data/public_suffix_list.dat`, regenerated with
//! `python3 -B scripts/update-public-suffix-list.py`. It holds the ICANN and
//! PRIVATE sections together (so `user.example-hosting.test`-style hosting
//! domains are separate sites, as in other browsers), with rules already in
//! punycode: callers pass ASCII hosts as produced by the URL parser. The file
//! is parsed once, lazily, into hash sets that borrow from the embedded text.

use std::collections::HashSet;
use std::sync::OnceLock;

static DATA: &str = include_str!("../data/public_suffix_list.dat");

struct Rules {
    /// Plain rules (`co.uk`).
    normal: HashSet<&'static str>,
    /// Wildcard rules without the `*.` (`ck` for `*.ck`).
    wildcard: HashSet<&'static str>,
    /// Exception rules without the `!` (`www.ck` for `!www.ck`).
    exception: HashSet<&'static str>,
}

fn rules() -> &'static Rules {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES.get_or_init(|| parse(DATA))
}

fn parse(data: &'static str) -> Rules {
    let mut r = Rules { normal: HashSet::new(), wildcard: HashSet::new(), exception: HashSet::new() };
    for line in data.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if let Some(e) = line.strip_prefix('!') {
            r.exception.insert(e);
        } else if let Some(w) = line.strip_prefix("*.") {
            r.wildcard.insert(w);
        } else {
            r.normal.insert(line);
        }
    }
    r
}

/// Byte offsets of the start of the public suffix and, when the host has
/// one more label, of the registrable domain. `host` must be lower-case,
/// without a trailing dot, and have no empty label (checked here).
fn split(host: &str) -> Option<(usize, Option<usize>)> {
    if host.is_empty() || host.split('.').any(str::is_empty) {
        return None;
    }
    let r = rules();
    // Offsets of every label start, left (longest suffix) to right.
    let starts = || std::iter::once(0).chain(host.match_indices('.').map(|(i, _)| i + 1));
    // The suffix start for the matching rule. An exception rule prevails
    // and the suffix is the rule minus its first label; otherwise the
    // longest matching normal or wildcard rule; otherwise the default
    // rule `*` (the last label).
    let mut suffix = None;
    for off in starts() {
        if r.exception.contains(&host[off..]) {
            suffix = Some(host[off..].find('.').map_or(host.len(), |i| off + i + 1));
            break;
        }
    }
    if suffix.is_none() {
        for off in starts() {
            let s = &host[off..];
            // `*.x` matches `s` when `s` has exactly one label more than `x`.
            let wild = s.find('.').is_some_and(|i| r.wildcard.contains(&s[i + 1..]));
            if r.normal.contains(s) || wild {
                suffix = Some(off);
                break;
            }
        }
    }
    // Default rule `*`: the last label.
    let suffix = suffix.unwrap_or_else(|| host.rfind('.').map_or(0, |i| i + 1));
    if suffix == 0 {
        return Some((0, None));
    }
    // The registrable domain adds the label before the suffix.
    let before = &host[..suffix - 1];
    let reg = before.rfind('.').map_or(0, |i| i + 1);
    Some((suffix, Some(reg)))
}

/// A host that ends in an all-digit label is not a domain name.
fn is_numeric_tld(host: &str) -> bool {
    let last = host.rsplit('.').next().unwrap_or("");
    !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit())
}

fn normalized(host: &str) -> std::borrow::Cow<'_, str> {
    let h = host.strip_suffix('.').unwrap_or(host);
    if h.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(h.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(h)
    }
}

/// The registrable domain (public suffix plus one label) of an ASCII host,
/// lower-cased, or `None` when the host is a public suffix, an IP address,
/// or not a domain name.
pub fn registrable_domain(host: &str) -> Option<String> {
    let h = normalized(host);
    if h.starts_with('[') || h.parse::<std::net::IpAddr>().is_ok() || is_numeric_tld(&h) {
        return None;
    }
    let (_, reg) = split(&h)?;
    reg.map(|i| h[i..].to_string())
}

/// The public suffix of an ASCII host, lower-cased (`co.uk` for
/// `www.example.co.uk`), or `None` for IP addresses and malformed hosts.
/// Unlisted top-level domains count as public suffixes (the default rule).
pub fn public_suffix(host: &str) -> Option<String> {
    let h = normalized(host);
    if h.starts_with('[') || h.parse::<std::net::IpAddr>().is_ok() || is_numeric_tld(&h) {
        return None;
    }
    let (s, _) = split(&h)?;
    Some(h[s..].to_string())
}

/// True when the whole host is a public suffix (`co.uk`, `com`).
pub fn is_public_suffix(host: &str) -> bool {
    let h = normalized(host);
    if h.starts_with('[') || h.parse::<std::net::IpAddr>().is_ok() || is_numeric_tld(&h) {
        return false;
    }
    matches!(split(&h), Some((0, _)))
}
