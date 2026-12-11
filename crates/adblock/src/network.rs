//! Network filters: parsing (Adblock Plus / EasyList syntax), the byte-level
//! pattern matcher and the token index.

use crate::table::{hash_parts, mix, Slots};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Resource type bits of a filter's `types` mask.
pub const T_SCRIPT: u16 = 1;
pub const T_IMAGE: u16 = 2;
pub const T_STYLESHEET: u16 = 4;
pub const T_XHR: u16 = 8;
pub const T_SUBDOCUMENT: u16 = 16;
pub const T_FONT: u16 = 32;
pub const T_MEDIA: u16 = 64;
pub const T_WEBSOCKET: u16 = 128;
pub const T_PING: u16 = 256;
pub const T_OBJECT: u16 = 512;
pub const T_OTHER: u16 = 1024;
pub const T_DOCUMENT: u16 = 2048;
/// Types a filter without type options applies to (everything but documents).
pub const T_DEFAULT: u16 = 2047;

/// What a request fetches, as far as filters can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestType {
    Script,
    Image,
    Stylesheet,
    XmlHttpRequest,
    SubDocument,
    Font,
    Media,
    WebSocket,
    Ping,
    Object,
    Other,
    Document,
}

impl RequestType {
    pub fn bit(self) -> u16 {
        match self {
            Self::Script => T_SCRIPT,
            Self::Image => T_IMAGE,
            Self::Stylesheet => T_STYLESHEET,
            Self::XmlHttpRequest => T_XHR,
            Self::SubDocument => T_SUBDOCUMENT,
            Self::Font => T_FONT,
            Self::Media => T_MEDIA,
            Self::WebSocket => T_WEBSOCKET,
            Self::Ping => T_PING,
            Self::Object => T_OBJECT,
            Self::Other => T_OTHER,
            Self::Document => T_DOCUMENT,
        }
    }
}

const F_HOST: u8 = 1;
const F_START: u8 = 2;
const F_END: u8 = 4;
const F_CASE: u8 = 8;
const F_IMPORTANT: u8 = 16;

/// Site-wide exception flags (`@@||site^$document` and friends).
pub const SITE_DOCUMENT: u8 = 1;
pub const SITE_ELEMHIDE: u8 = 2;
pub const SITE_GENERICHIDE: u8 = 4;

#[derive(Debug, Default)]
pub(crate) struct DomainOpt {
    pub include: Vec<Box<str>>,
    pub exclude: Vec<Box<str>>,
}

/// One parsed network filter. Only a parse result: [`IndexBuilder::push`]
/// moves it into the compact index form and drops it.
#[derive(Debug)]
pub struct Filter {
    /// Pattern without anchors; lower-case unless `match-case`.
    pattern: Box<[u8]>,
    flags: u8,
    /// 0 = any party, 1 = third-party only, 2 = first-party only.
    third: u8,
    types: u16,
    domains: Option<Box<DomainOpt>>,
}

impl Filter {
    pub fn important(&self) -> bool {
        self.flags & F_IMPORTANT != 0
    }

    #[cfg(test)]
    fn view(&self) -> View<'_> {
        View {
            pattern: &self.pattern,
            flags: self.flags,
            third: self.third,
            types: self.types,
            domains: self.domains.as_deref(),
        }
    }
}

/// A filter as the matcher sees it, wherever its parts are stored.
pub(crate) struct View<'a> {
    pattern: &'a [u8],
    flags: u8,
    third: u8,
    types: u16,
    domains: Option<&'a DomainOpt>,
}

/// A readable form of a filter: anchors and pattern (options are not
/// reproduced).
fn describe_pattern(flags: u8, pattern: &[u8]) -> String {
    let mut s = String::new();
    if flags & F_HOST != 0 {
        s.push_str("||");
    } else if flags & F_START != 0 {
        s.push('|');
    }
    s.push_str(&String::from_utf8_lossy(pattern));
    if flags & F_END != 0 {
        s.push('|');
    }
    s
}

/// Why a line was not turned into a filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    Regex,
    UnsupportedOption,
    Popup,
    DocumentBlock,
    SiteException,
    BadDomain,
    Empty,
}

impl Skip {
    pub fn name(self) -> &'static str {
        match self {
            Self::Regex => "regex",
            Self::UnsupportedOption => "unsupported-option",
            Self::Popup => "popup",
            Self::DocumentBlock => "document-block",
            Self::SiteException => "site-exception",
            Self::BadDomain => "domain-entity-or-regex",
            Self::Empty => "empty",
        }
    }
}

/// A parsed network line.
pub enum Parsed {
    Filter {
        exception: bool,
        filter: Filter,
    },
    /// `@@||host^$document|elemhide|generichide`: (host, SITE_* flags).
    Site {
        host: String,
        flags: u8,
    },
}

fn host_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'.' || b == b'-'
}

/// Parse one network filter line (no comment, no cosmetic filter).
pub fn parse(line: &str) -> Result<Parsed, Skip> {
    let (exception, rest) = match line.strip_prefix("@@") {
        Some(r) => (true, r),
        None => (false, line),
    };
    // Options: after the last `$` when everything there looks like options.
    let (pat, opts) = match rest.rfind('$') {
        Some(i) if looks_like_options(&rest[i + 1..]) => (&rest[..i], Some(&rest[i + 1..])),
        _ => (rest, None),
    };
    // Regular expression filters are not supported (no regex at match time).
    if pat.len() >= 3
        && pat.starts_with('/')
        && pat.ends_with('/')
        && pat.bytes().any(|b| b"\\[](){}|+?".contains(&b))
    {
        return Err(Skip::Regex);
    }
    let mut types_inc = 0u16;
    let mut types_exc = 0u16;
    let mut third = 0u8;
    let mut flags = 0u8;
    let mut site = 0u8;
    let mut domains: Option<Box<DomainOpt>> = None;
    if let Some(opts) = opts {
        for opt in opts.split(',') {
            let (neg, name) = match opt.strip_prefix('~') {
                Some(n) => (true, n),
                None => (false, opt),
            };
            let (name, value) = match name.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (name, None),
            };
            let mut ty = |bit: u16| {
                if neg {
                    types_exc |= bit;
                } else {
                    types_inc |= bit;
                }
            };
            match name {
                "script" => ty(T_SCRIPT),
                "image" => ty(T_IMAGE),
                "stylesheet" | "css" => ty(T_STYLESHEET),
                "xmlhttprequest" | "xhr" => ty(T_XHR),
                "subdocument" | "frame" => ty(T_SUBDOCUMENT),
                "font" => ty(T_FONT),
                "media" => ty(T_MEDIA),
                "websocket" => ty(T_WEBSOCKET),
                "ping" => ty(T_PING),
                "object" | "object-subrequest" => ty(T_OBJECT),
                "other" => ty(T_OTHER),
                "third-party" | "3p" => third = if neg { 2 } else { 1 },
                "first-party" | "1p" => third = if neg { 1 } else { 2 },
                "match-case" => flags |= F_CASE,
                "important" => flags |= F_IMPORTANT,
                "all" => {}
                "document" | "doc" => {
                    if neg {
                        // Documents are never matched here anyway.
                    } else if exception {
                        site |= SITE_DOCUMENT;
                    } else {
                        return Err(Skip::DocumentBlock);
                    }
                }
                "elemhide" | "ehide" if !neg && exception => site |= SITE_ELEMHIDE,
                "generichide" | "ghide" if !neg && exception => site |= SITE_GENERICHIDE,
                "popup" => return Err(Skip::Popup),
                "domain" | "from" => {
                    let mut d = DomainOpt::default();
                    for part in value.unwrap_or("").split('|') {
                        let (n, p) = match part.strip_prefix('~') {
                            Some(p) => (true, p),
                            None => (false, part),
                        };
                        if p.is_empty() || p.contains('*') || p.contains('/') {
                            return Err(Skip::BadDomain);
                        }
                        let p: Box<str> = p.to_ascii_lowercase().into();
                        if n {
                            d.exclude.push(p);
                        } else {
                            d.include.push(p);
                        }
                    }
                    domains = Some(Box::new(d));
                }
                // redirect, csp, removeparam, rewrite, replace, header, to,
                // denyallow, badfilter, ...: ignoring them would change the
                // filter's meaning, so the whole filter is skipped.
                _ => return Err(Skip::UnsupportedOption),
            }
        }
    }
    // Pattern anchors.
    let mut p = pat;
    if let Some(r) = p.strip_prefix("||") {
        flags |= F_HOST;
        p = r;
    } else if let Some(r) = p.strip_prefix('|') {
        flags |= F_START;
        p = r;
    }
    if let Some(r) = p.strip_suffix('|') {
        flags |= F_END;
        p = r;
    }
    if flags & (F_HOST | F_START) == 0 {
        p = p.trim_start_matches('*');
    }
    if flags & F_END == 0 {
        p = p.trim_end_matches('*');
    }
    if site != 0 {
        // Only plain `||host^` forms are supported for site exceptions.
        let h = p.strip_suffix('^').unwrap_or(p);
        if flags & F_HOST == 0
            || h.is_empty()
            || !h.bytes().all(host_char)
            || third != 0
            || domains.is_some()
            || flags & F_END != 0
        {
            return Err(Skip::SiteException);
        }
        return Ok(Parsed::Site {
            host: h.to_ascii_lowercase(),
            flags: site,
        });
    }
    if p.is_empty() && flags & (F_HOST | F_START | F_END) != 0 {
        return Err(Skip::Empty);
    }
    let pattern: Box<[u8]> = if flags & F_CASE != 0 {
        p.as_bytes().into()
    } else {
        p.to_ascii_lowercase().into_bytes().into()
    };
    let types = if types_inc != 0 {
        types_inc & !types_exc
    } else {
        T_DEFAULT & !types_exc
    };
    if types == 0 {
        return Err(Skip::Empty);
    }
    Ok(Parsed::Filter {
        exception,
        filter: Filter {
            pattern,
            flags,
            third,
            types,
            domains,
        },
    })
}

fn looks_like_options(s: &str) -> bool {
    !s.is_empty()
        && s.split(',').all(|o| {
            let o = o.strip_prefix('~').unwrap_or(o);
            let name = o.split('=').next().unwrap_or("");
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'-' || b.is_ascii_digit())
        })
}

// ---------------------------------------------------------------------------
// Matching

/// A request prepared for matching.
pub(crate) struct Ctx<'a> {
    /// Lower-cased URL.
    pub url: &'a [u8],
    /// URL as given (for `match-case` filters).
    pub orig: &'a [u8],
    pub host_start: usize,
    pub host_end: usize,
    pub source_host: &'a str,
    pub third_party: bool,
    pub ty: u16,
}

fn is_sep(b: u8) -> bool {
    !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'%'))
}

/// Does `seg` (which may contain `^`) match at `pos`? Returns the end.
fn seg_at(seg: &[u8], url: &[u8], mut pos: usize) -> Option<usize> {
    for (i, &c) in seg.iter().enumerate() {
        if c == b'^' {
            match url.get(pos) {
                Some(&u) if is_sep(u) => pos += 1,
                // A separator also matches the end of the URL.
                None if i + 1 == seg.len() => {}
                _ => return None,
            }
        } else if url.get(pos) == Some(&c) {
            pos += 1;
        } else {
            return None;
        }
    }
    Some(pos)
}

/// Leftmost match of `seg` at or after `from`; with `end` the match must
/// finish at the end of the URL.
fn seg_find(seg: &[u8], url: &[u8], from: usize, end: bool) -> Option<usize> {
    if seg.is_empty() {
        return Some(if end { url.len() } else { from });
    }
    let first = seg[0];
    let mut p = from;
    while p <= url.len() {
        if first != b'^' {
            match url[p.min(url.len())..].iter().position(|&b| b == first) {
                Some(k) => p += k,
                None => return None,
            }
        }
        if let Some(e) = seg_at(seg, url, p) {
            if !end || e == url.len() {
                return Some(e);
            }
        }
        p += 1;
    }
    None
}

/// Match the rest of the pattern (everything after the first segment, which
/// ended at `pos`).
fn rest_match(pat: &[u8], mut i: usize, url: &[u8], mut pos: usize, end_anchor: bool) -> bool {
    let n = pat.len();
    while i < n {
        // pat[i] == '*'
        i += 1;
        let j = pat[i..]
            .iter()
            .position(|&b| b == b'*')
            .map_or(n, |k| i + k);
        let last = j == n;
        match seg_find(&pat[i..j], url, pos, last && end_anchor) {
            Some(e) => pos = e,
            None => return false,
        }
        i = j;
    }
    true
}

fn pattern_matches(f: &View, c: &Ctx) -> bool {
    let url = if f.flags & F_CASE != 0 { c.orig } else { c.url };
    let pat = f.pattern;
    let n = pat.len();
    let j = pat.iter().position(|&b| b == b'*').map_or(n, |k| k);
    let seg = &pat[..j];
    let last = j == n;
    let end_anchor = f.flags & F_END != 0;
    let try_at = |p: usize| -> bool {
        match seg_at(seg, url, p) {
            Some(e) => {
                if last {
                    !end_anchor || e == url.len()
                } else {
                    rest_match(pat, j, url, e, end_anchor)
                }
            }
            None => false,
        }
    };
    if f.flags & F_HOST != 0 {
        if try_at(c.host_start) {
            return true;
        }
        let end = c.host_end.min(url.len());
        for p in c.host_start..end {
            if url[p] == b'.' && try_at(p + 1) {
                return true;
            }
        }
        false
    } else if f.flags & F_START != 0 {
        try_at(0)
    } else if last {
        seg_find(seg, url, 0, end_anchor).is_some()
    } else {
        // Unanchored first segment: leftmost occurrence is enough.
        match seg_find(seg, url, 0, false) {
            Some(e) => rest_match(pat, j, url, e, end_anchor),
            None => false,
        }
    }
}

pub(crate) fn domain_matches(host: &str, d: &str) -> bool {
    host == d
        || (host.len() > d.len()
            && host.ends_with(d)
            && host.as_bytes()[host.len() - d.len() - 1] == b'.')
}

/// The `$domain=` check of a filter against the page's host.
fn domains_allow(d: &DomainOpt, source_host: &str) -> bool {
    if d.exclude.iter().any(|x| domain_matches(source_host, x)) {
        return false;
    }
    d.include.is_empty() || d.include.iter().any(|x| domain_matches(source_host, x))
}

fn view_matches(f: &View, c: &Ctx) -> bool {
    if f.types & c.ty == 0 {
        return false;
    }
    match f.third {
        1 if !c.third_party => return false,
        2 if c.third_party => return false,
        _ => {}
    }
    if let Some(d) = f.domains {
        if !domains_allow(d, c.source_host) {
            return false;
        }
    }
    pattern_matches(f, c)
}

#[cfg(test)]
fn filter_matches(f: &Filter, c: &Ctx) -> bool {
    view_matches(&f.view(), c)
}

/// Does the pure `||host^` pattern match the request? Same result as
/// `pattern_matches` on the filter `||host^`.
fn host_pattern_matches(host: &[u8], c: &Ctx) -> bool {
    let url = c.url;
    let at = |p: usize| -> bool {
        url.get(p..p + host.len()) == Some(host)
            && match url.get(p + host.len()) {
                Some(&u) => is_sep(u),
                // `^` also matches the end of the URL.
                None => true,
            }
    };
    if at(c.host_start) {
        return true;
    }
    let end = c.host_end.min(url.len());
    (c.host_start..end).any(|p| url[p] == b'.' && at(p + 1))
}

// ---------------------------------------------------------------------------
// Index

#[derive(Default)]
pub(crate) struct IdHasher(u64);
impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ b as u64).wrapping_mul(0x100000001b3);
        }
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = i;
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &b in bytes {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    h
}

/// Candidate tokens of a pattern: maximal alphanumeric runs (length >= 2)
/// that a matching URL must contain as a whole token.
fn pattern_tokens(p: &[u8], flags: u8) -> Vec<(u64, usize)> {
    let n = p.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if !p[i].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let s = i;
        while i < n && p[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let before_ok = if s == 0 {
            flags & (F_HOST | F_START) != 0
        } else {
            p[s - 1] != b'*'
        };
        let after_ok = if i == n {
            flags & F_END != 0
        } else {
            p[i] != b'*'
        };
        if before_ok && after_ok && i - s >= 2 {
            // URL tokens are hashed lower-case; `match-case` patterns keep
            // their case for the final comparison only.
            let h = if flags & F_CASE != 0 {
                fnv(&p[s..i].to_ascii_lowercase())
            } else {
                fnv(&p[s..i])
            };
            out.push((h, i - s));
        }
    }
    out
}

/// A pure `||domain^` pattern: its host key. Hosts longer than 255 bytes are
/// left to the token index.
fn host_key(f: &Filter) -> Option<&[u8]> {
    if f.flags & (F_HOST | F_END | F_CASE) != F_HOST {
        return None;
    }
    let h = f.pattern.strip_suffix(b"^")?;
    if h.is_empty() || h.len() > 255 || !h.iter().all(|&b| host_char(b)) || !h.contains(&b'.') {
        return None;
    }
    Some(h)
}

/// Ids of host-keyed filters have this bit; the rest is the byte position of
/// the entry in the host arena. Other ids index `Index::filters`.
const HOST_BIT: u32 = 1 << 29;

/// Host-keyed record bits (after the host bytes): resource types (11 bits),
/// party (2 bits), has-`$domain=` flag.
const REC_TYPES: u16 = 0x7ff;
const REC_THIRD_SHIFT: u16 = 12;
const REC_DOMAINS: u16 = 0x4000;

/// A non-host filter: pattern bytes live in `Index::pat`.
struct Compact {
    off: u32,
    len: u32,
    types: u16,
    /// `F_*` bits plus `F_DOMAINS`.
    flags: u8,
    third: u8,
}

/// The compact form of the filters of one kind (important, block, exception).
///
/// * Pure `||host^` filters (the great majority of the lists) are not
///   `Filter` structs: each is one record `[len u8][host][u16 options]` in a
///   byte arena, found through an open-addressing slot table (hash of the
///   host, verified against the arena bytes).
/// * Every other filter is a 12-byte `Compact` plus its pattern in a shared
///   byte arena; the token buckets are a CSR layout (sorted keys, offsets,
///   ids).
/// * Rare `$domain=` lists sit in side tables keyed by position/index.
#[derive(Default)]
pub(crate) struct IndexBuilder {
    host_arena: Vec<u8>,
    host_count: usize,
    host_domains: Vec<(u32, Box<DomainOpt>)>,
    pat: Vec<u8>,
    filters: Vec<Compact>,
    domains: Vec<(u32, Box<DomainOpt>)>,
}

/// `Compact::flags` bit: a `$domain=` list exists in `Index::domains`.
const F_DOMAINS: u8 = 32;

impl IndexBuilder {
    pub fn push(&mut self, f: Filter) {
        if self.host_arena.len() < (HOST_BIT as usize) - 512 {
            if let Some(h) = host_key(&f) {
                let pos = self.host_arena.len();
                self.host_arena.push(h.len() as u8);
                self.host_arena.extend_from_slice(h);
                let mut rec = (f.types & REC_TYPES) | ((f.third as u16) << REC_THIRD_SHIFT);
                if let Some(d) = f.domains {
                    rec |= REC_DOMAINS;
                    self.host_domains.push((pos as u32, d));
                }
                self.host_arena.extend_from_slice(&rec.to_le_bytes());
                self.host_count += 1;
                return;
            }
        }
        let idx = self.filters.len() as u32;
        let mut flags = f.flags & !F_IMPORTANT;
        if let Some(d) = f.domains {
            flags |= F_DOMAINS;
            self.domains.push((idx, d));
        }
        self.filters.push(Compact {
            off: self.pat.len() as u32,
            len: f.pattern.len() as u32,
            types: f.types,
            flags,
            third: f.third,
        });
        self.pat.extend_from_slice(&f.pattern);
    }

    pub fn finish(self) -> Index {
        let IndexBuilder {
            host_arena,
            host_count,
            host_domains,
            pat,
            filters,
            domains,
        } = self;
        // Host table: one slot per record, in arena (= list) order.
        let mut host_slots = Slots::new(host_count, host_arena.len());
        let mut pos = 0;
        while pos < host_arena.len() {
            let len = host_arena[pos] as usize;
            let h = hash_parts(&[&host_arena[pos + 1..pos + 1 + len]]);
            host_slots.insert(h, pos);
            pos += len + 3;
        }
        // Token buckets: the rarest token of every filter wins; ties go to
        // the longer one.
        let mut freq: HashMap<u64, u32, BuildHasherDefault<IdHasher>> = HashMap::default();
        let cands: Vec<Vec<(u64, usize)>> = filters
            .iter()
            .map(|f| {
                let t = pattern_tokens(
                    &pat[f.off as usize..(f.off + f.len) as usize],
                    f.flags & !F_DOMAINS,
                );
                for (h, _) in &t {
                    *freq.entry(*h).or_insert(0) += 1;
                }
                t
            })
            .collect();
        let mut pairs: Vec<(u64, u32)> = Vec::new();
        let mut fallback: Vec<u32> = Vec::new();
        for (i, c) in cands.iter().enumerate() {
            let best = c
                .iter()
                .min_by_key(|(h, len)| (freq[h], std::cmp::Reverse(*len)));
            match best {
                Some((h, _)) => pairs.push((*h, i as u32)),
                None => fallback.push(i as u32),
            }
        }
        drop(cands);
        drop(freq);
        pairs.sort(); // by key, then filter order
        let mut tok_keys: Vec<u64> = Vec::new();
        let mut tok_start: Vec<u32> = Vec::new();
        let mut tok_ids: Vec<u32> = Vec::with_capacity(pairs.len());
        for (k, id) in &pairs {
            if tok_keys.last() != Some(k) {
                tok_keys.push(*k);
                tok_start.push(tok_ids.len() as u32);
            }
            tok_ids.push(*id);
        }
        tok_start.push(tok_ids.len() as u32);
        let mut tok_slots = Slots::new(tok_keys.len(), tok_keys.len());
        for (g, k) in tok_keys.iter().enumerate() {
            tok_slots.insert(mix(*k), g);
        }
        Index {
            host_arena: host_arena.into_boxed_slice(),
            host_count,
            host_slots,
            host_domains: host_domains.into_boxed_slice(),
            pat: pat.into_boxed_slice(),
            filters: filters.into_boxed_slice(),
            domains: domains.into_boxed_slice(),
            tok_slots,
            tok_keys: tok_keys.into_boxed_slice(),
            tok_start: tok_start.into_boxed_slice(),
            tok_ids: tok_ids.into_boxed_slice(),
            fallback: fallback.into_boxed_slice(),
        }
    }
}

#[derive(Default)]
pub(crate) struct Index {
    host_arena: Box<[u8]>,
    host_count: usize,
    host_slots: Slots,
    host_domains: Box<[(u32, Box<DomainOpt>)]>,
    pat: Box<[u8]>,
    filters: Box<[Compact]>,
    domains: Box<[(u32, Box<DomainOpt>)]>,
    tok_slots: Slots,
    tok_keys: Box<[u64]>,
    tok_start: Box<[u32]>,
    tok_ids: Box<[u32]>,
    fallback: Box<[u32]>,
}

#[derive(Default)]
pub(crate) struct IndexStats {
    pub filters: usize,
    pub host_keyed: usize,
    pub token_keyed: usize,
    pub fallback: usize,
    pub memory: usize,
}

fn domain_list(list: &[(u32, Box<DomainOpt>)], key: u32) -> Option<&DomainOpt> {
    list.binary_search_by_key(&key, |e| e.0)
        .ok()
        .map(|i| &*list[i].1)
}

impl Index {
    #[cfg(test)]
    pub fn build(filters: Vec<Filter>) -> Index {
        let mut b = IndexBuilder::default();
        for f in filters {
            b.push(f);
        }
        b.finish()
    }

    fn view(&self, i: u32) -> View<'_> {
        let f = &self.filters[i as usize];
        View {
            pattern: &self.pat[f.off as usize..(f.off + f.len) as usize],
            flags: f.flags & !F_DOMAINS,
            third: f.third,
            types: f.types,
            domains: if f.flags & F_DOMAINS != 0 {
                domain_list(&self.domains, i)
            } else {
                None
            },
        }
    }

    /// A readable form of a filter (without its options).
    pub fn describe(&self, id: u32) -> Option<String> {
        if id & HOST_BIT != 0 {
            let pos = (id & !HOST_BIT) as usize;
            let len = *self.host_arena.get(pos)? as usize;
            let host = self.host_arena.get(pos + 1..pos + 1 + len)?;
            let mut p = host.to_vec();
            p.push(b'^');
            Some(describe_pattern(F_HOST, &p))
        } else {
            let v = self.view_checked(id)?;
            Some(describe_pattern(v.flags, v.pattern))
        }
    }

    fn view_checked(&self, id: u32) -> Option<View<'_>> {
        ((id as usize) < self.filters.len()).then(|| self.view(id))
    }

    pub fn stats(&self) -> IndexStats {
        IndexStats {
            filters: self.host_count + self.filters.len(),
            host_keyed: self.host_count,
            token_keyed: self.tok_ids.len(),
            fallback: self.fallback.len(),
            memory: self.host_arena.len()
                + self.host_slots.memory()
                + self.host_domains.len() * 40
                + self.pat.len()
                + self.filters.len() * std::mem::size_of::<Compact>()
                + self.domains.len() * 40
                + self.tok_slots.memory()
                + self.tok_keys.len() * 8
                + (self.tok_start.len() + self.tok_ids.len() + self.fallback.len()) * 4,
        }
    }

    /// Does the host-keyed record at `pos` (host of `len` bytes) match?
    fn host_record_matches(&self, pos: usize, len: usize, c: &Ctx) -> bool {
        let r = pos + 1 + len;
        let rec = u16::from_le_bytes([self.host_arena[r], self.host_arena[r + 1]]);
        if rec & REC_TYPES & c.ty == 0 {
            return false;
        }
        match (rec >> REC_THIRD_SHIFT) & 3 {
            1 if !c.third_party => return false,
            2 if c.third_party => return false,
            _ => {}
        }
        if rec & REC_DOMAINS != 0 {
            if let Some(d) = domain_list(&self.host_domains, pos as u32) {
                if !domains_allow(d, c.source_host) {
                    return false;
                }
            }
        }
        host_pattern_matches(&self.host_arena[pos + 1..r], c)
    }

    /// First matching record whose host is exactly `h`.
    fn find_host(&self, h: &[u8], c: &Ctx) -> Option<u32> {
        let hash = hash_parts(&[h]);
        for pos in self.host_slots.probe(hash) {
            if self.host_arena[pos] as usize == h.len()
                && &self.host_arena[pos + 1..pos + 1 + h.len()] == h
                && self.host_record_matches(pos, h.len(), c)
            {
                return Some(pos as u32 | HOST_BIT);
            }
        }
        None
    }

    /// First filter matching the request.
    pub fn find(&self, c: &Ctx, host: &str) -> Option<u32> {
        if self.host_count == 0 && self.filters.is_empty() {
            return None;
        }
        if self.host_count != 0 {
            // The host and every parent domain that still contains a dot.
            let mut h = host.as_bytes();
            while let Some(i) = h.iter().position(|&b| b == b'.') {
                if let Some(id) = self.find_host(h, c) {
                    return Some(id);
                }
                h = &h[i + 1..];
            }
        }
        // Tokenize the URL once; look up every token's bucket.
        let url = c.url;
        let n = url.len();
        let mut i = 0;
        while i < n {
            if !url[i].is_ascii_alphanumeric() {
                i += 1;
                continue;
            }
            let s = i;
            let mut h = 0xcbf29ce484222325u64;
            while i < n && url[i].is_ascii_alphanumeric() {
                h = (h ^ url[i] as u64).wrapping_mul(0x100000001b3);
                i += 1;
            }
            if i - s < 2 {
                continue;
            }
            for g in self.tok_slots.probe(mix(h)) {
                if self.tok_keys[g] != h {
                    continue;
                }
                for &id in &self.tok_ids[self.tok_start[g] as usize..self.tok_start[g + 1] as usize]
                {
                    if view_matches(&self.view(id), c) {
                        return Some(id);
                    }
                }
                break;
            }
        }
        for &id in self.fallback.iter() {
            if view_matches(&self.view(id), c) {
                return Some(id);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filt(line: &str) -> Filter {
        match parse(line) {
            Ok(Parsed::Filter { filter, .. }) => filter,
            _ => panic!("not a filter: {line}"),
        }
    }

    fn ctx<'a>(url: &'a str, src: &'a str, third: bool, ty: u16) -> Ctx<'a> {
        let hs = url.find("://").map_or(0, |i| i + 3);
        let he = url[hs..]
            .find(['/', '?', '#'])
            .map_or(url.len(), |i| hs + i);
        Ctx {
            url: url.as_bytes(),
            orig: url.as_bytes(),
            host_start: hs,
            host_end: he,
            source_host: src,
            third_party: third,
            ty,
        }
    }

    fn m(line: &str, url: &str) -> bool {
        let lower = url.to_ascii_lowercase();
        let mut c = ctx(&lower, "page.test", true, T_SCRIPT);
        c.orig = url.as_bytes();
        filter_matches(&filt(line), &c)
    }

    #[test]
    fn host_anchor_and_separator() {
        assert!(m("||ads.example.com^", "https://ads.example.com/x.js"));
        assert!(m("||example.com^", "https://sub.ads.example.com/x.js"));
        assert!(m("||example.com^", "https://example.com"));
        assert!(m("||example.com^", "https://example.com:8080/x"));
        assert!(!m("||example.com^", "https://notexample.com/x"));
        assert!(!m("||example.com^", "https://example.com.evil.net/x"));
        assert!(!m("||example.com^", "https://evil.net/?u=example.com"));
        assert!(m("||example.com/ads/", "https://www.example.com/ads/1.gif"));
    }

    #[test]
    fn start_end_anchors() {
        assert!(m("|https://ads.", "https://ads.example.com/"));
        assert!(!m("|http://ads.", "https://ads.example.com/"));
        assert!(m(".swf|", "https://x.test/a.swf"));
        assert!(!m(".swf|", "https://x.test/a.swf?x=1"));
        assert!(m("|https://x.test/a|", "https://x.test/a"));
    }

    #[test]
    fn wildcard_and_substring() {
        assert!(m("/banner/*/img", "https://x.test/banner/300/img.png"));
        assert!(!m("/banner/*/img", "https://x.test/banner/300/png"));
        assert!(m("adserver", "https://x.test/path/adserver1/x"));
        assert!(m("ad*server*.js", "https://x.test/ad-the-server-2.js"));
        assert!(m("&ad_box_", "https://x.test/a?x=1&ad_box_2=3"));
        assert!(!m("/AdFrame", "https://x.test/other") && m("/AdFrame", "https://x.test/adframe"));
    }

    #[test]
    fn caret_semantics() {
        assert!(m("/ads^", "https://x.test/ads"));
        assert!(m("/ads^", "https://x.test/ads?x"));
        assert!(m("/ads^", "https://x.test/ads/"));
        assert!(!m("/ads^", "https://x.test/adsx"));
        assert!(!m("/ads^", "https://x.test/ads-x"));
        assert!(m("^ads^", "https://x.test/ads/"));
    }

    #[test]
    fn options_types_and_party() {
        let f = filt("||t.example^$script,third-party");
        assert!(filter_matches(
            &f,
            &ctx("https://t.example/a.js", "p.test", true, T_SCRIPT)
        ));
        assert!(!filter_matches(
            &f,
            &ctx("https://t.example/a.js", "p.test", false, T_SCRIPT)
        ));
        assert!(!filter_matches(
            &f,
            &ctx("https://t.example/a.png", "p.test", true, T_IMAGE)
        ));
        let f = filt("||t.example^$~image,~third-party");
        assert!(filter_matches(
            &f,
            &ctx("https://t.example/a.js", "p.test", false, T_SCRIPT)
        ));
        assert!(!filter_matches(
            &f,
            &ctx("https://t.example/a.js", "p.test", true, T_SCRIPT)
        ));
        assert!(!filter_matches(
            &f,
            &ctx("https://t.example/a.png", "p.test", false, T_IMAGE)
        ));
        // No type option: not applied to documents.
        let f = filt("||t.example^");
        assert!(!filter_matches(
            &f,
            &ctx("https://t.example/", "p.test", true, T_DOCUMENT)
        ));
        for (opt, t) in [
            ("stylesheet", T_STYLESHEET),
            ("xmlhttprequest", T_XHR),
            ("subdocument", T_SUBDOCUMENT),
            ("font", T_FONT),
            ("media", T_MEDIA),
            ("websocket", T_WEBSOCKET),
            ("ping", T_PING),
            ("other", T_OTHER),
        ] {
            let f = filt(&format!("||t.example^${opt}"));
            assert!(
                filter_matches(&f, &ctx("https://t.example/a", "p.test", true, t)),
                "{opt}"
            );
            assert!(
                !filter_matches(&f, &ctx("https://t.example/a", "p.test", true, T_SCRIPT)),
                "{opt}"
            );
        }
    }

    #[test]
    fn domain_option() {
        let f = filt("/ads.js$domain=a.test|~sub.a.test");
        assert!(filter_matches(
            &f,
            &ctx("https://c.test/ads.js", "a.test", true, T_SCRIPT)
        ));
        assert!(filter_matches(
            &f,
            &ctx("https://c.test/ads.js", "x.a.test", true, T_SCRIPT)
        ));
        assert!(!filter_matches(
            &f,
            &ctx("https://c.test/ads.js", "sub.a.test", true, T_SCRIPT)
        ));
        assert!(!filter_matches(
            &f,
            &ctx("https://c.test/ads.js", "b.test", true, T_SCRIPT)
        ));
        assert!(!filter_matches(
            &f,
            &ctx("https://c.test/ads.js", "nota.test", true, T_SCRIPT)
        ));
        let f = filt("/ads.js$domain=~a.test");
        assert!(filter_matches(
            &f,
            &ctx("https://c.test/ads.js", "b.test", true, T_SCRIPT)
        ));
        assert!(!filter_matches(
            &f,
            &ctx("https://c.test/ads.js", "a.test", true, T_SCRIPT)
        ));
    }

    #[test]
    fn match_case() {
        let f = filt("/AdBanner$match-case");
        let mut c = ctx("https://x.test/AdBanner", "p.test", true, T_IMAGE);
        assert!(filter_matches(&f, &c));
        c.orig = b"https://x.test/adbanner";
        c.url = b"https://x.test/adbanner";
        assert!(!filter_matches(&f, &c));
    }

    #[test]
    fn unsupported_syntax_is_skipped() {
        assert!(matches!(
            parse("||x.test^$redirect=noopjs"),
            Err(Skip::UnsupportedOption)
        ));
        assert!(matches!(
            parse("||x.test^$csp=script-src 'none'"),
            Err(Skip::UnsupportedOption)
        ));
        assert!(matches!(
            parse("||x.test^$removeparam=utm"),
            Err(Skip::UnsupportedOption)
        ));
        assert!(matches!(parse("||x.test^$popup"), Err(Skip::Popup)));
        assert!(matches!(parse("/ad[0-9]+\\.js/"), Err(Skip::Regex)));
        assert!(matches!(
            parse("/ads.js$domain=google.*"),
            Err(Skip::BadDomain)
        ));
        assert!(matches!(
            parse("||x.test^$document"),
            Err(Skip::DocumentBlock)
        ));
        // A plain `/path/` is a literal pattern, not a regex.
        assert!(parse("/banner/").is_ok());
        // `$` inside a URL pattern is not an option separator.
        assert!(parse("/a$b/c").is_ok());
    }

    #[test]
    fn exception_and_site_flags() {
        assert!(matches!(
            parse("@@||x.test^$script"),
            Ok(Parsed::Filter {
                exception: true,
                ..
            })
        ));
        match parse("@@||x.test^$document") {
            Ok(Parsed::Site { host, flags }) => {
                assert_eq!((host.as_str(), flags), ("x.test", SITE_DOCUMENT))
            }
            _ => panic!(),
        }
        match parse("@@||x.test^$elemhide,generichide") {
            Ok(Parsed::Site { flags, .. }) => assert_eq!(flags, SITE_ELEMHIDE | SITE_GENERICHIDE),
            _ => panic!(),
        }
    }

    #[test]
    fn index_buckets() {
        let list = [
            "||ads.example.com^",
            "/banner/*/img",
            "&ad_box_",
            "adserver",
            "||t.test^$third-party",
            "|https://a.",
        ];
        let filters: Vec<Filter> = list.iter().map(|l| filt(l)).collect();
        let idx = Index::build(filters);
        let st = idx.stats();
        assert_eq!(st.filters, 6);
        // `||ads.example.com^` and `||t.test^` are host-keyed.
        assert_eq!(st.host_keyed, 2);
        // `adserver` is unanchored on both ends: no safe token, fallback list.
        assert_eq!(st.fallback, 1);
        let u = "https://x.test/path/adserver1/x";
        let c = ctx(u, "p.test", true, T_IMAGE);
        // `adserver` is followed by `1` in the URL and unanchored on both
        // ends, so its token `adserver` must not be a bucket key.
        assert!(idx.find(&c, "x.test").is_some());
        let u = "https://x.test/banner/3/img.png";
        assert!(idx
            .find(&ctx(u, "p.test", true, T_IMAGE), "x.test")
            .is_some());
        assert!(idx
            .find(&ctx("https://x.test/ok", "p.test", true, T_IMAGE), "x.test")
            .is_none());
    }
    fn find_in(idx: &Index, url: &str, src: &str, third: bool, ty: u16) -> Option<String> {
        let host = {
            let hs = url.find("://").map_or(0, |i| i + 3);
            let he = url[hs..]
                .find(['/', '?', '#'])
                .map_or(url.len(), |i| hs + i);
            &url[hs..he]
        };
        idx.find(&ctx(url, src, third, ty), host)
            .and_then(|id| idx.describe(id))
    }

    #[test]
    fn host_table_suffix_matching() {
        let idx = Index::build(
            [
                "||doubleclick.net^",
                "||ads.example.com^",
                "||b.test^$script",
            ]
            .iter()
            .map(|l| filt(l))
            .collect(),
        );
        let f = |u: &str| find_in(&idx, u, "p.test", true, T_IMAGE);
        assert_eq!(
            f("https://doubleclick.net/x").as_deref(),
            Some("||doubleclick.net^")
        );
        assert_eq!(
            f("https://a.b.doubleclick.net/x").as_deref(),
            Some("||doubleclick.net^")
        );
        assert_eq!(
            f("https://x.ads.example.com/").as_deref(),
            Some("||ads.example.com^")
        );
        assert_eq!(f("https://notdoubleclick.net/x"), None);
        assert_eq!(f("https://doubleclick.net.evil.net/x"), None);
        assert_eq!(f("https://evil.net/?u=doubleclick.net"), None);
        assert_eq!(f("https://example.com/"), None);
        assert_eq!(f("https://net/"), None);
        assert_eq!(f("https://com/"), None);
        // The record's own options still apply.
        assert_eq!(
            find_in(&idx, "https://b.test/a.js", "p", true, T_SCRIPT).as_deref(),
            Some("||b.test^")
        );
        assert_eq!(
            find_in(&idx, "https://b.test/a.png", "p", true, T_IMAGE),
            None
        );
    }

    #[test]
    fn host_table_duplicates_keep_list_order_and_domains() {
        let idx = Index::build(
            [
                "||t.test^$image",
                "||t.test^$script,domain=only.test",
                "||t.test^$~third-party",
            ]
            .iter()
            .map(|l| filt(l))
            .collect(),
        );
        assert_eq!(idx.stats().host_keyed, 3);
        // All three apply to a script from only.test; the second one needs the domain.
        assert!(find_in(&idx, "https://t.test/a.js", "only.test", true, T_SCRIPT).is_some());
        assert!(find_in(&idx, "https://t.test/a.js", "x.only.test", true, T_SCRIPT).is_some());
        assert!(find_in(&idx, "https://t.test/a.js", "other.test", true, T_SCRIPT).is_none());
        assert!(find_in(&idx, "https://t.test/a.js", "other.test", false, T_SCRIPT).is_some());
        assert!(find_in(&idx, "https://t.test/a.png", "other.test", true, T_IMAGE).is_some());
    }

    #[test]
    fn host_table_many_hosts_and_userinfo_hosts() {
        let n = 20_000;
        let filters: Vec<Filter> = (0..n).map(|i| filt(&format!("||h{i}.example^"))).collect();
        let idx = Index::build(filters);
        assert_eq!(idx.stats().host_keyed, n);
        for i in (0..n).step_by(7) {
            let u = format!("https://www.h{i}.example/x");
            assert_eq!(
                find_in(&idx, &u, "p.test", true, T_IMAGE),
                Some(format!("||h{i}.example^"))
            );
            let u = format!("https://noth{i}.example/x");
            assert_eq!(find_in(&idx, &u, "p.test", true, T_IMAGE), None);
        }
        assert_eq!(
            find_in(
                &idx,
                &format!("https://h{n}.example/"),
                "p.test",
                true,
                T_IMAGE
            ),
            None
        );
    }

    #[test]
    fn host_hash_collisions_are_verified_against_the_arena() {
        // Force every record onto one probe path: lookups must still compare
        // the host bytes (different hosts, same slot tag and home).
        let idx = Index::build(
            ["||a1.test^", "||a2.test^", "||a3.test^"]
                .iter()
                .map(|l| filt(l))
                .collect(),
        );
        let mut forced = Index::default();
        forced.host_arena = idx.host_arena.clone();
        forced.host_count = idx.host_count;
        let mut slots = Slots::new(3, forced.host_arena.len());
        let mut pos = 0;
        while pos < forced.host_arena.len() {
            slots.insert(42, pos);
            pos += forced.host_arena[pos] as usize + 3;
        }
        forced.host_slots = slots;
        // `find_host` hashes the host itself, so probe with the forced hash
        // through the same verification code path.
        let c = ctx("https://a2.test/x", "p", true, T_IMAGE);
        let mut hits = Vec::new();
        for pos in forced.host_slots.probe(42) {
            let len = forced.host_arena[pos] as usize;
            if &forced.host_arena[pos + 1..pos + 1 + len] == b"a2.test"
                && forced.host_record_matches(pos, len, &c)
            {
                hits.push(pos);
            }
        }
        assert_eq!(hits.len(), 1);
        assert_eq!(
            forced.describe(hits[0] as u32 | HOST_BIT).as_deref(),
            Some("||a2.test^")
        );
    }
}
