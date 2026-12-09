//! Cosmetic (element hiding) filters: `##selector`, `domain##selector`
//! and `#@#` exceptions.

use crate::network::domain_matches;
use std::collections::{HashMap, HashSet};

/// Generic selectors without a class or id key are applied to every page;
/// when a list set has more than this many, none of them is applied (the
/// style cost on every element of every page is not worth it).
pub const MAX_UNKEYED_GENERIC: usize = 500;

/// Whether generic selectors without a class/id key (`div[data-ad]`,
/// `a[href*="/ads/"]`, ...) are applied at all. Off by default: every one
/// of them is matched against every element on every style recalculation
/// of every page. Turn on only after measuring their count and cost
/// (`bench` prints the count).
pub const INCLUDE_UNKEYED_GENERIC: bool = false;

/// A cosmetic line, split.
pub(crate) struct CosmeticLine<'a> {
    pub exception: bool,
    pub domains: &'a str,
    pub selector: &'a str,
}

pub(crate) enum CosmeticParse<'a> {
    /// Not a cosmetic line.
    No,
    Line(CosmeticLine<'a>),
    /// Cosmetic syntax this engine does not implement (procedural,
    /// scriptlet, style injection, ...).
    Unsupported,
}

/// Recognise a cosmetic line.
pub(crate) fn parse_line(line: &str) -> CosmeticParse<'_> {
    let b = line.as_bytes();
    // First `#` that starts a separator: `##`, `#@#`, `#?#`, `#$#`, `#%#`, `#@?#`, ...
    let mut i = 0;
    let mut found = None;
    while i < b.len() {
        if b[i] == b'#' {
            let mut j = i + 1;
            if b.get(j) == Some(&b'@') {
                j += 1;
            }
            if matches!(b.get(j), Some(b'?' | b'$' | b'%')) {
                j += 1;
            }
            if b.get(j) == Some(&b'#') {
                found = Some((i, j + 1));
                break;
            }
        }
        i += 1;
    }
    let Some((s, e)) = found else {
        return CosmeticParse::No;
    };
    let sep = &line[s..e];
    let selector = &line[e..];
    let domains = &line[..s];
    if sep != "##" && sep != "#@#" {
        return CosmeticParse::Unsupported;
    }
    // Domain part must look like a domain list (not a URL pattern with `#`).
    if domains.bytes().any(|c| {
        !(c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b',' | b'~' | b'*' | b'_'))
    }) {
        return CosmeticParse::No;
    }
    if selector.is_empty() || unsupported_selector(selector) {
        return CosmeticParse::Unsupported;
    }
    CosmeticParse::Line(CosmeticLine {
        exception: sep == "#@#",
        domains,
        selector,
    })
}

fn unsupported_selector(s: &str) -> bool {
    const BAD: &[&str] = &[
        ":has-text(",
        ":-abp-",
        ":-ext-",
        ":xpath(",
        ":matches-",
        ":upward(",
        ":min-text-length(",
        ":others(",
        ":watch-attr(",
        ":remove(",
        ":style(",
        ":contains(",
        ":nth-ancestor(",
        ":if(",
        ":if-not(",
        ":not-has",
        "+js(",
    ];
    BAD.iter().any(|p| s.contains(p))
}

/// A class or id every element matched by `sel` ... or one of its ancestors
/// must carry, so the document must contain it for the selector to match.
/// `None` for selector lists and selectors without such a key.
pub fn selector_key(sel: &str) -> Option<String> {
    let b = sel.as_bytes();
    let (mut paren, mut bracket) = (0i32, false);
    let mut quote = 0u8;
    let mut key = None;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == b'\\' {
                i += 1;
            } else if c == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' | b'\'' => quote = c,
            b'[' => bracket = true,
            b']' => bracket = false,
            b'(' => paren += 1,
            b')' => paren -= 1,
            b',' if paren == 0 && !bracket => return None,
            b'\\' => i += 1,
            b'.' | b'#' if paren == 0 && !bracket => {
                let s = i + 1;
                let mut j = s;
                while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_' || b[j] == b'-')
                {
                    j += 1;
                }
                let escaped = b.get(j) == Some(&b'\\');
                if j > s && !b[s].is_ascii_digit() && !escaped {
                    key = Some(format!("{}{}", c as char, &sel[s..j]));
                }
                i = j;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    key
}

#[derive(Default)]
pub(crate) struct Cosmetics {
    selectors: Vec<Box<str>>,
    keyed: HashMap<Box<str>, Vec<u32>>,
    unkeyed: Vec<u32>,
    /// Generic selectors that exclude some domains (`~a.test##.ad`).
    generic_excl: HashMap<u32, Vec<Box<str>>>,
    specific: HashMap<Box<str>, Vec<u32>>,
    /// Specific selectors with extra excluded domains.
    specific_excl: HashMap<u32, Vec<Box<str>>>,
    /// `#@#` exceptions: selector text -> domains ("" = everywhere).
    exceptions: HashMap<Box<str>, Vec<Box<str>>>,
    pub generic_count: usize,
    pub specific_count: usize,
    pub exception_count: usize,
}

#[derive(Default)]
pub(crate) struct CosmeticBuilder {
    c: Cosmetics,
    intern: HashMap<String, u32>,
}

impl CosmeticBuilder {
    fn id(&mut self, sel: &str) -> u32 {
        if let Some(&i) = self.intern.get(sel) {
            return i;
        }
        let i = self.c.selectors.len() as u32;
        self.c.selectors.push(sel.into());
        self.intern.insert(sel.to_string(), i);
        i
    }

    /// Add a parsed line. `Err(())` when the domain list uses entities.
    pub fn add(&mut self, l: &CosmeticLine) -> Result<(), ()> {
        let mut inc: Vec<Box<str>> = Vec::new();
        let mut exc: Vec<Box<str>> = Vec::new();
        for d in l.domains.split(',').filter(|d| !d.is_empty()) {
            if d.contains('*') {
                return Err(());
            }
            let (neg, d) = match d.strip_prefix('~') {
                Some(d) => (true, d),
                None => (false, d),
            };
            let d: Box<str> = d.to_ascii_lowercase().into();
            if neg {
                exc.push(d);
            } else {
                inc.push(d);
            }
        }
        if l.exception {
            if !exc.is_empty() {
                return Err(());
            }
            let e = self.c.exceptions.entry(l.selector.into()).or_default();
            if inc.is_empty() {
                e.push("".into());
            } else {
                e.extend(inc);
            }
            self.c.exception_count += 1;
            return Ok(());
        }
        let id = self.id(l.selector);
        if inc.is_empty() {
            match selector_key(l.selector) {
                Some(k) => self.c.keyed.entry(k.into()).or_default().push(id),
                None => self.c.unkeyed.push(id),
            }
            if !exc.is_empty() {
                self.c.generic_excl.entry(id).or_default().extend(exc);
            }
            self.c.generic_count += 1;
        } else {
            for d in inc {
                self.c.specific.entry(d).or_default().push(id);
            }
            if !exc.is_empty() {
                self.c.specific_excl.entry(id).or_default().extend(exc);
            }
            self.c.specific_count += 1;
        }
        Ok(())
    }

    pub fn finish(mut self) -> Cosmetics {
        for v in self.c.keyed.values_mut() {
            v.sort_unstable();
            v.dedup();
        }
        self.c.unkeyed.sort_unstable();
        self.c.unkeyed.dedup();
        self.c.selectors.shrink_to_fit();
        self.c
    }
}

/// Class names and ids present in a document.
#[derive(Default, Debug)]
pub struct DocKeys {
    pub classes: HashSet<String>,
    pub ids: HashSet<String>,
}

impl Cosmetics {
    /// Could any selector apply to a page of `host`?
    pub(crate) fn possible(&self, host: &str) -> bool {
        if !self.keyed.is_empty() || (INCLUDE_UNKEYED_GENERIC && !self.unkeyed.is_empty()) {
            return true;
        }
        let mut h = host;
        loop {
            if self.specific.contains_key(h) {
                return true;
            }
            match h.find('.') {
                Some(i) => h = &h[i + 1..],
                None => return false,
            }
        }
    }

    pub(crate) fn unkeyed_count(&self) -> usize {
        self.unkeyed.len()
    }

    pub(crate) fn memory(&self) -> usize {
        self.selectors.iter().map(|s| s.len() + 16).sum::<usize>()
            + self
                .keyed
                .iter()
                .map(|(k, v)| k.len() + 16 + 24 + v.len() * 4)
                .sum::<usize>()
            + self
                .specific
                .iter()
                .map(|(k, v)| k.len() + 16 + 24 + v.len() * 4)
                .sum::<usize>()
            + self
                .exceptions
                .iter()
                .map(|(k, v)| k.len() + 16 + 24 + v.iter().map(|d| d.len() + 16).sum::<usize>())
                .sum::<usize>()
            + self.unkeyed.len() * 4
    }

    fn excepted(&self, sel: &str, host: &str) -> bool {
        match self.exceptions.get(sel) {
            Some(ds) => ds.iter().any(|d| d.is_empty() || domain_matches(host, d)),
            None => false,
        }
    }

    /// Selectors to hide on a page of `host`: domain-specific ones, plus
    /// (unless `generic` is false) generic ones whose class or id occurs in
    /// `keys`, plus the unkeyed generic ones when they are few enough.
    pub fn select(&self, host: &str, keys: &DocKeys, generic: bool) -> Vec<String> {
        let mut ids: Vec<u32> = Vec::new();
        // Domain-specific: the host and every parent domain.
        let mut h = host;
        loop {
            if let Some(v) = self.specific.get(h) {
                for &i in v {
                    let blocked = self
                        .specific_excl
                        .get(&i)
                        .is_some_and(|ex| ex.iter().any(|d| domain_matches(host, d)));
                    if !blocked {
                        ids.push(i);
                    }
                }
            }
            match h.find('.') {
                Some(i) => h = &h[i + 1..],
                None => break,
            }
        }
        if generic {
            let mut push_key = |k: String| {
                if let Some(v) = self.keyed.get(k.as_str()) {
                    for &i in v {
                        let blocked = self
                            .generic_excl
                            .get(&i)
                            .is_some_and(|ex| ex.iter().any(|d| domain_matches(host, d)));
                        if !blocked {
                            ids.push(i);
                        }
                    }
                }
            };
            for c in &keys.classes {
                push_key(format!(".{c}"));
            }
            for i in &keys.ids {
                push_key(format!("#{i}"));
            }
            if INCLUDE_UNKEYED_GENERIC && self.unkeyed.len() <= MAX_UNKEYED_GENERIC {
                for &i in &self.unkeyed {
                    let blocked = self
                        .generic_excl
                        .get(&i)
                        .is_some_and(|ex| ex.iter().any(|d| domain_matches(host, d)));
                    if !blocked {
                        ids.push(i);
                    }
                }
            }
        }
        ids.sort_unstable();
        ids.dedup();
        ids.into_iter()
            .map(|i| &*self.selectors[i as usize])
            .filter(|s| !self.excepted(s, host))
            .map(str::to_string)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(lines: &[&str]) -> Cosmetics {
        let mut b = CosmeticBuilder::default();
        for l in lines {
            match parse_line(l) {
                CosmeticParse::Line(cl) => b.add(&cl).unwrap(),
                _ => panic!("not cosmetic: {l}"),
            }
        }
        b.finish()
    }

    fn keys(classes: &[&str], ids: &[&str]) -> DocKeys {
        DocKeys {
            classes: classes.iter().map(|s| s.to_string()).collect(),
            ids: ids.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn keys_of_selectors() {
        assert_eq!(selector_key(".ad-banner").as_deref(), Some(".ad-banner"));
        assert_eq!(
            selector_key("div#top > .promo a").as_deref(),
            Some(".promo")
        );
        assert_eq!(selector_key("a[href*=\".ad\"]"), None);
        assert_eq!(selector_key("div:not(.x)"), None);
        assert_eq!(selector_key(".a, .b"), None);
        assert_eq!(selector_key("#ad_slot"), Some("#ad_slot".into()));
        assert_eq!(selector_key(".a\\:b"), None);
    }

    #[test]
    fn generic_needs_key_in_document() {
        let c = build(&["##.ad-banner", "###sponsor", "##div[data-ad]"]);
        // Unkeyed generic selectors are off by default.
        assert_eq!(
            c.select("x.test", &keys(&[], &[]), true).len(),
            INCLUDE_UNKEYED_GENERIC as usize
        );
        let mut s = c.select("x.test", &keys(&["ad-banner", "other"], &["sponsor"]), true);
        s.sort();
        let mut want = vec!["#sponsor", ".ad-banner"];
        if INCLUDE_UNKEYED_GENERIC {
            want.push("div[data-ad]");
        }
        assert_eq!(s, want);
        assert!(c
            .select("x.test", &keys(&["ad-banner"], &[]), false)
            .is_empty());
    }

    #[test]
    fn specific_domains_and_exclusions() {
        let c = build(&[
            "a.test##.promo",
            "a.test,~sub.a.test##.side",
            "~b.test###gen",
        ]);
        let k = keys(&[], &["gen"]);
        assert_eq!(
            c.select("a.test", &k, true),
            vec![".promo", ".side", "#gen"]
        );
        assert_eq!(
            c.select("www.a.test", &k, true),
            vec![".promo", ".side", "#gen"]
        );
        assert_eq!(c.select("sub.a.test", &k, true), vec![".promo", "#gen"]);
        assert!(c.select("b.test", &k, true).is_empty());
    }

    #[test]
    fn exceptions() {
        let c = build(&["##.ad", "a.test#@#.ad", "b.test##.x", "#@#.x"]);
        let k = keys(&["ad"], &[]);
        assert!(c.select("a.test", &k, true).is_empty());
        assert_eq!(c.select("c.test", &k, true), vec![".ad"]);
        // `.x` is excepted everywhere; the generic `.ad` still applies.
        assert_eq!(c.select("b.test", &k, true), vec![".ad"]);
    }

    #[test]
    fn unsupported_cosmetic_syntax() {
        for l in [
            "a.test#?#div:has(> .x)",
            "a.test#$#body{x:y}",
            "a.test#%#//scriptlet('x')",
            "a.test##+js(aopr, x)",
            "a.test##div:has-text(Ad)",
            "##.x:-abp-contains(a)",
            "a.test#@$#x",
        ] {
            assert!(matches!(parse_line(l), CosmeticParse::Unsupported), "{l}");
        }
        assert!(matches!(parse_line("||x.test^$script"), CosmeticParse::No));
        assert!(matches!(parse_line("/path#frag"), CosmeticParse::No));
        let mut b = CosmeticBuilder::default();
        if let CosmeticParse::Line(l) = parse_line("google.*##.ad") {
            assert!(b.add(&l).is_err());
        } else {
            panic!();
        }
    }
}
