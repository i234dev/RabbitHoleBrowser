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

#[cfg(test)]
mod tests {
    use super::*;

    /// `checkPublicSuffix` vectors of the official test_psl.txt (ASCII
    /// ones; null inputs and Unicode forms left out).
    const VECTORS: &[(&str, Option<&str>)] = &[
        ("COM", None),
        ("example.COM", Some("example.com")),
        ("WwW.example.COM", Some("example.com")),
        (".com", None),
        (".example", None),
        (".example.com", None),
        (".example.example", None),
        ("example", None),
        ("example.example", Some("example.example")),
        ("b.example.example", Some("example.example")),
        ("a.b.example.example", Some("example.example")),
        ("biz", None),
        ("domain.biz", Some("domain.biz")),
        ("b.domain.biz", Some("domain.biz")),
        ("a.b.domain.biz", Some("domain.biz")),
        ("com", None),
        ("example.com", Some("example.com")),
        ("b.example.com", Some("example.com")),
        ("a.b.example.com", Some("example.com")),
        ("uk.com", None),
        ("example.uk.com", Some("example.uk.com")),
        ("b.example.uk.com", Some("example.uk.com")),
        ("a.b.example.uk.com", Some("example.uk.com")),
        ("test.ac", Some("test.ac")),
        ("mm", None),
        ("c.mm", None),
        ("b.c.mm", Some("b.c.mm")),
        ("a.b.c.mm", Some("b.c.mm")),
        ("jp", None),
        ("test.jp", Some("test.jp")),
        ("www.test.jp", Some("test.jp")),
        ("ac.jp", None),
        ("test.ac.jp", Some("test.ac.jp")),
        ("www.test.ac.jp", Some("test.ac.jp")),
        ("kyoto.jp", None),
        ("test.kyoto.jp", Some("test.kyoto.jp")),
        ("ide.kyoto.jp", None),
        ("b.ide.kyoto.jp", Some("b.ide.kyoto.jp")),
        ("a.b.ide.kyoto.jp", Some("b.ide.kyoto.jp")),
        ("c.kobe.jp", None),
        ("b.c.kobe.jp", Some("b.c.kobe.jp")),
        ("a.b.c.kobe.jp", Some("b.c.kobe.jp")),
        ("city.kobe.jp", Some("city.kobe.jp")),
        ("www.city.kobe.jp", Some("city.kobe.jp")),
        ("ck", None),
        ("test.ck", None),
        ("b.test.ck", Some("b.test.ck")),
        ("a.b.test.ck", Some("b.test.ck")),
        ("www.ck", Some("www.ck")),
        ("www.www.ck", Some("www.ck")),
        ("us", None),
        ("test.us", Some("test.us")),
        ("www.test.us", Some("test.us")),
        ("ak.us", None),
        ("test.ak.us", Some("test.ak.us")),
        ("www.test.ak.us", Some("test.ak.us")),
        ("k12.ak.us", None),
        ("test.k12.ak.us", Some("test.k12.ak.us")),
        ("www.test.k12.ak.us", Some("test.k12.ak.us")),
        ("xn--85x722f.com.cn", Some("xn--85x722f.com.cn")),
        ("xn--85x722f.xn--55qx5d.cn", Some("xn--85x722f.xn--55qx5d.cn")),
        ("www.xn--85x722f.xn--55qx5d.cn", Some("xn--85x722f.xn--55qx5d.cn")),
        ("shishi.xn--55qx5d.cn", Some("shishi.xn--55qx5d.cn")),
        ("xn--55qx5d.cn", None),
        ("xn--85x722f.xn--fiqs8s", Some("xn--85x722f.xn--fiqs8s")),
        ("www.xn--85x722f.xn--fiqs8s", Some("xn--85x722f.xn--fiqs8s")),
        ("shishi.xn--fiqs8s", Some("shishi.xn--fiqs8s")),
        ("xn--fiqs8s", None),
    ];

    #[test]
    fn official_vectors() {
        for (host, want) in VECTORS {
            assert_eq!(registrable_domain(host).as_deref(), *want, "{host}");
        }
    }

    #[test]
    fn common_suffixes() {
        assert_eq!(registrable_domain("www.example.co.uk").as_deref(), Some("example.co.uk"));
        assert_eq!(registrable_domain("a.b.example.com.au").as_deref(), Some("example.com.au"));
        assert_eq!(registrable_domain("example.org").as_deref(), Some("example.org"));
        assert_eq!(public_suffix("www.example.co.uk").as_deref(), Some("co.uk"));
        assert!(is_public_suffix("co.uk") && is_public_suffix("com") && !is_public_suffix("example.com"));
    }

    #[test]
    fn private_section_hosting_domains() {
        assert_eq!(registrable_domain("a.b.github.io").as_deref(), Some("b.github.io"));
        assert_eq!(registrable_domain("b.github.io").as_deref(), Some("b.github.io"));
        assert_eq!(registrable_domain("github.io"), None);
        assert!(is_public_suffix("github.io"));
        assert_ne!(registrable_domain("x.blogspot.com"), registrable_domain("y.blogspot.com"));
    }

    #[test]
    fn wildcard_and_exception() {
        // `*.ck` with the exception `!www.ck`.
        assert_eq!(registrable_domain("a.b.ck").as_deref(), Some("a.b.ck"));
        assert_eq!(registrable_domain("b.ck"), None);
        assert!(is_public_suffix("b.ck"));
        assert_eq!(registrable_domain("www.ck").as_deref(), Some("www.ck"));
        assert_eq!(registrable_domain("x.www.ck").as_deref(), Some("www.ck"));
        assert_eq!(public_suffix("x.www.ck").as_deref(), Some("ck"));
    }

    #[test]
    fn not_domain_names() {
        assert_eq!(registrable_domain("127.0.0.1"), None);
        assert_eq!(registrable_domain("[::1]"), None);
        assert_eq!(registrable_domain("1.2.3"), None);
        assert_eq!(registrable_domain(""), None);
        assert_eq!(registrable_domain("a..com"), None);
        assert_eq!(registrable_domain("example.com.").as_deref(), Some("example.com"));
        assert_eq!(registrable_domain("EXAMPLE.Com").as_deref(), Some("example.com"));
        assert_eq!(registrable_domain("localhost"), None);
        assert_eq!(registrable_domain("a.localhost").as_deref(), Some("a.localhost"));
    }

    #[test]
    fn parse_cost_and_size() {
        let t = std::time::Instant::now();
        let r = parse(DATA);
        let dt = t.elapsed();
        let n = r.normal.len() + r.wildcard.len() + r.exception.len();
        // Table entries are (&str = 16 bytes) plus one control byte, at up to
        // 7/8 load: an upper-bound estimate of the heap held by the sets.
        let cap = r.normal.capacity() + r.wildcard.capacity() + r.exception.capacity();
        println!("psl: {n} rules parsed in {dt:?}, ~{} KiB of hash tables ({} bytes of data)", cap * 17 / 1024, DATA.len());
        assert!(n > 9000);
    }
}
