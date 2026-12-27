//! HTTP Strict Transport Security (RFC 6797): the hosts that asked to be
//! reached over HTTPS only.
//!
//! The store only answers "is this address to be upgraded" and "a host said
//! this". Who may ask and who may tell (a list of host names can carry an
//! identifier from site to site) is decided by [`crate::Fetcher`].

use crate::url::{site_of, Url};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// Longest time a host is remembered without being visited again.
const MAX_AGE: u64 = 365 * 24 * 3600;
const MAX_HOSTS: usize = 10_000;
const MAX_PER_SITE: usize = 100;
/// A larger file is not one of ours.
const MAX_FILE: u64 = 8 << 20;

/// Top-level domains whose registries want HTTPS for every name below them:
/// the entries without a dot of Chromium's `transport_security_state_static.json`
/// at commit 1fad90b6937e (14 December 2026; see THIRD_PARTY_NOTICES). Sorted.
/// The other entries of that file, single sites, are not here.
const SECURE_DOMAINS: &[&str] = &[
    "amazon", "android", "app", "audible", "azure", "bank", "bing", "boo", "channel", "chrome", "dad", "day", "dev",
    "eat", "esq", "fire", "fly", "foo", "fujitsu", "gle", "gmail", "google", "hangout", "here", "hotmail", "imdb",
    "ing", "insurance", "kindle", "meet", "meme", "microsoft", "mov", "new", "nexus", "office", "page", "phd", "play",
    "prime", "prof", "rsvp", "search", "silk", "skype", "web", "windows", "xbox", "xn--cckwcxetd", "xn--jlq480n2rg",
    "youtube", "zappos", "zip",
];

/// Whether the domain of `url` is one of [`SECURE_DOMAINS`]. The same for
/// everybody, it says nothing about the user: it holds for any request. A name
/// without a dot is a machine of the local network, not such a domain.
fn in_secure_domain(host: &str) -> bool {
    host.rsplit_once('.').is_some_and(|(_, last)| SECURE_DOMAINS.binary_search(&last).is_ok())
}

/// The secure address for `url` if its top-level domain has no other.
pub(crate) fn upgrade_by_domain(url: &Url) -> Option<Url> {
    matches!(url.scheme.as_str(), "http" | "ws").then(|| host_name(&url.host)).flatten().filter(|host| in_secure_domain(host))?;
    Some(secure(url))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Policy {
    /// Unix seconds.
    expires: u64,
    include_subdomains: bool,
}

#[derive(Debug, Default)]
struct State {
    hosts: HashMap<String, Policy>,
    /// Hosts changed here since the last [`HstsStore::sync`].
    touched: HashSet<String>,
    /// Everything was cleared since the last sync.
    cleared: bool,
}

/// The known hosts of one profile, shared by its fetchers.
#[derive(Debug, Default)]
pub struct HstsStore(Mutex<State>);

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The name a policy is kept under: a DNS name, lower case, without the final
/// dot. None for IP addresses and for the names of this machine.
fn host_name(host: &str) -> Option<String> {
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    let usable = !host.is_empty() && host.len() <= 253 && !host.contains(|c: char| c == '[' || c == ':' || c.is_whitespace() || c.is_control())
        && host.parse::<std::net::IpAddr>().is_err()
        && host != "localhost" && !host.ends_with(".localhost");
    usable.then_some(host)
}

/// `url` (`http:` or `ws:`) with its secure scheme.
fn secure(url: &Url) -> Url {
    let mut url = url.clone();
    url.scheme = if url.scheme == "ws" { "wss".into() } else { "https".into() };
    // Port 80 (never written in a parsed URL) becomes 443, others stay.
    url.port = url.port.filter(|p| *p != 80 && *p != 443);
    url
}

/// A `Strict-Transport-Security` value: (max-age, includeSubDomains). None
/// when the header does not follow the grammar of RFC 6797 §6.1: it is then
/// ignored as a whole.
fn parse(value: &str) -> Option<(u64, bool)> {
    let ows = |c: char| c == ' ' || c == '\t';
    let (mut max_age, mut subdomains) = (None, false);
    let mut seen: Vec<String> = Vec::new();
    for directive in split_directives(value)? {
        let directive = directive.trim_matches(ows);
        if directive.is_empty() {
            continue;
        }
        let (name, value) = match directive.split_once('=') {
            Some((name, value)) => (name.trim_matches(ows), Some(value.trim_matches(ows))),
            None => (directive, None),
        };
        if !crate::mime::is_http_token(name) {
            return None;
        }
        let value = match value {
            Some(value) if value.starts_with('"') => Some(value.strip_prefix('"')?.strip_suffix('"')?),
            Some(value) if !crate::mime::is_http_token(value) => return None,
            other => other,
        };
        let name = name.to_ascii_lowercase();
        if seen.contains(&name) {
            return None;
        }
        match name.as_str() {
            "max-age" => {
                let digits = value.filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))?;
                // (More digits than fit are a very long time.)
                max_age = Some(digits.parse::<u64>().unwrap_or(u64::MAX).min(MAX_AGE));
            }
            "includesubdomains" if value.is_some() => return None,
            "includesubdomains" => subdomains = true,
            _ => {}
        }
        seen.push(name);
    }
    Some((max_age?, subdomains))
}

/// Split at the semicolons outside quoted strings. None: an open quote.
fn split_directives(value: &str) -> Option<Vec<&str>> {
    let (mut parts, mut start, mut quoted, mut escaped) = (Vec::new(), 0, false, false);
    for (i, c) in value.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => {
                parts.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&value[start..]);
    (!quoted).then_some(parts)
}

impl State {
    fn remove(&mut self, host: &str) {
        if self.hosts.remove(host).is_some() {
            self.touched.insert(host.to_string());
        }
    }

    fn insert(&mut self, host: String, policy: Policy) {
        let known = self.hosts.contains_key(&host);
        if !known {
            let site = site_of(&host);
            let mut own: Vec<(u64, String)> = self.hosts.iter().filter(|(h, _)| h.ends_with(&site) && site_of(h) == site).map(|(h, p)| (p.expires, h.clone())).collect();
            if own.len() >= MAX_PER_SITE {
                own.sort_unstable();
                self.remove(&own[0].1);
            } else if self.hosts.len() >= MAX_HOSTS {
                self.make_room();
            }
        }
        self.touched.insert(host.clone());
        self.hosts.insert(host, policy);
    }

    /// Drop an entry of the site that has most, so that no site can push out
    /// the entry of another by filling the store.
    fn make_room(&mut self) {
        let time = now();
        let old: Vec<String> = self.hosts.iter().filter(|(_, p)| p.expires <= time).map(|(h, _)| h.clone()).collect();
        if !old.is_empty() {
            old.iter().for_each(|host| self.remove(host));
            return;
        }
        let mut sites: HashMap<String, usize> = HashMap::new();
        for host in self.hosts.keys() {
            *sites.entry(site_of(host)).or_default() += 1;
        }
        let Some((site, _)) = sites.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0))) else { return };
        let first = self.hosts.iter().filter(|(h, _)| site_of(h) == site).min_by_key(|(_, p)| p.expires).map(|(h, _)| h.clone());
        if let Some(host) = first {
            self.remove(&host);
        }
    }

    fn known(&self, host: &str, time: u64) -> bool {
        let mut name = host;
        loop {
            if self.hosts.get(name).is_some_and(|p| p.expires > time && (p.include_subdomains || name.len() == host.len())) {
                return true;
            }
            match name.split_once('.') {
                Some((_, parent)) if !parent.is_empty() => name = parent,
                _ => return false,
            }
        }
    }
}

impl HstsStore {
    pub fn new() -> HstsStore {
        HstsStore::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `url` answered with this header value over a verified connection.
    pub fn note(&self, url: &Url, header: &str) {
        if !matches!(url.scheme.as_str(), "https" | "wss") {
            return;
        }
        let (Some(host), Some((max_age, include_subdomains))) = (host_name(&url.host), parse(header)) else { return };
        let mut state = self.state();
        if max_age == 0 {
            state.remove(&host);
        } else {
            state.insert(host, Policy { expires: now() + max_age, include_subdomains });
        }
    }

    /// The secure address to use instead of `url` (`http:` or `ws:`), when its
    /// host is a known one.
    pub fn upgrade(&self, url: &Url) -> Option<Url> {
        if !matches!(url.scheme.as_str(), "http" | "ws") {
            return None;
        }
        let host = host_name(&url.host)?;
        let known = in_secure_domain(&host) || self.state().known(&host, now());
        known.then(|| secure(url))
    }

    pub fn len(&self) -> usize {
        self.state().hosts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        *self.state() = State { cleared: true, ..State::default() };
    }

    /// Forget `host`, its subdomains and the parents that speak for it.
    pub fn clear_host(&self, host: &str) {
        let Some(host) = host_name(host) else { return };
        let under = |a: &str, b: &str| a == b || a.strip_suffix(b).is_some_and(|rest| rest.ends_with('.'));
        let mut state = self.state();
        let gone: Vec<String> = state.hosts.keys().filter(|h| under(h, &host) || under(&host, h)).cloned().collect();
        gone.iter().for_each(|host| state.remove(host));
    }

    /// The store saved at `path` (empty when there is none).
    pub fn load(path: &Path) -> HstsStore {
        let hosts = read(path).ok().flatten().unwrap_or_default();
        HstsStore(Mutex::new(State { hosts, ..State::default() }))
    }

    /// Bring the store and its file together. Other windows of the profile
    /// write the same file: their changes come in, those made here go out.
    pub fn sync(&self, path: &Path) -> io::Result<()> {
        let mut state = self.state();
        let disk = if state.cleared { None } else { read(path)? };
        if let Some(mut disk) = disk {
            for host in &state.touched {
                match state.hosts.get(host) {
                    Some(policy) => { disk.insert(host.clone(), *policy); }
                    None => { disk.remove(host); }
                }
            }
            state.hosts = disk;
            while state.hosts.len() > MAX_HOSTS {
                state.make_room();
            }
        }
        if !state.cleared && state.touched.is_empty() {
            return Ok(());
        }
        let time = now();
        let mut lines: Vec<String> = state.hosts.iter().filter(|(_, p)| p.expires > time)
            .map(|(host, p)| format!("{host}\t{}\t{}\n", p.expires, u8::from(p.include_subdomains))).collect();
        lines.sort_unstable();
        crate::storage_io::atomic_write(path, |file| file.write_all(lines.concat().as_bytes()))?;
        state.touched.clear();
        state.cleared = false;
        Ok(())
    }
}

/// The hosts in the file at `path`; None when there is no file. Lines that
/// make no sense are left out, and all after as many as we write ourselves.
fn read(path: &Path) -> io::Result<Option<HashMap<String, Policy>>> {
    match std::fs::metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(meta) if meta.len() > MAX_FILE => return Ok(Some(HashMap::new())),
        Ok(_) => {}
    }
    let bytes = std::fs::read(path)?;
    let time = now();
    let line = |line: &str| {
        let mut fields = line.split('\t');
        let (host, expires, subdomains) = (fields.next()?, fields.next()?, fields.next()?);
        let host = host_name(host).filter(|name| name == host)?;
        let expires = expires.parse::<u64>().ok().filter(|e| *e > time)?.min(time + MAX_AGE);
        Some((host, Policy { expires, include_subdomains: subdomains == "1" }))
    };
    Ok(Some(String::from_utf8_lossy(&bytes).lines().filter_map(line).take(MAX_HOSTS).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(url: &str) -> Url {
        Url::parse_absolute(url).unwrap()
    }

    fn upgraded(store: &HstsStore, url: &str) -> Option<String> {
        store.upgrade(&u(url)).map(|url| url.to_string())
    }

    #[test]
    fn the_header_follows_the_grammar_or_counts_for_nothing() {
        for (value, want) in [
            ("max-age=31536000", Some((31536000, false))),
            ("max-age=\"100\" ; includeSubDomains", Some((100, true))),
            (" INCLUDESUBDOMAINS;Max-Age = 5;", Some((5, true))),
            ("max-age=5; preload; future=\"a;b=\\\"c\"", Some((5, false))),
            (";;max-age=0;;", Some((0, false))),
            ("max-age=99999999999999999999999999", Some((MAX_AGE, false))),
            ("", None),
            ("includeSubDomains", None),
            ("max-age", None),
            ("max-age=", None),
            ("max-age=-1", None),
            ("max-age=1.5", None),
            ("max-age=5, max-age=6", None),
            ("max-age=5; max-age=6", None),
            ("max-age=5; includeSubDomains; includesubdomains", None),
            ("max-age=5; includeSubDomains=1", None),
            ("max-age=\"5", None),
            ("max-age=5; b@d=1", None),
        ] {
            assert_eq!(parse(value), want, "{value:?}");
        }
    }

    #[test]
    fn hosts_are_upgraded_exactly_or_under_a_parent_that_says_so() {
        let store = HstsStore::new();
        store.note(&u("https://a.test/"), "max-age=1000");
        store.note(&u("https://all.test./x"), "max-age=1000; includeSubDomains");
        assert_eq!(upgraded(&store, "http://a.test/p?q#f").as_deref(), Some("https://a.test/p?q#f"));
        assert_eq!(upgraded(&store, "http://A.test.:8080/").as_deref(), Some("https://a.test.:8080/"));
        assert_eq!(upgraded(&store, "http://a.test:443/").as_deref(), Some("https://a.test/"));
        assert_eq!(upgraded(&store, "ws://x.y.all.test/s").as_deref(), Some("wss://x.y.all.test/s"));
        for other in ["http://sub.a.test/", "http://notall.test/", "http://test/", "https://a.test/", "ftp://a.test/"] {
            assert_eq!(upgraded(&store, other), None, "{other}");
        }
        // A nearer host without subdomains does not hide its parent.
        store.note(&u("https://x.all.test/"), "max-age=1000");
        assert!(upgraded(&store, "http://y.x.all.test/").is_some());
    }

    #[test]
    fn only_secure_answers_of_named_hosts_count_and_zero_takes_back() {
        let store = HstsStore::new();
        for url in ["http://a.test/", "https://192.0.2.1/", "https://[2001:db8::1]/", "https://localhost/", "https://b.localhost/"] {
            store.note(&u(url), "max-age=1000; includeSubDomains");
        }
        assert!(store.is_empty());
        store.note(&u("https://a.test/"), "max-age=1000");
        store.note(&u("https://a.test/"), "nonsense");
        assert_eq!(store.len(), 1, "a bad header changes nothing");
        store.note(&u("https://a.test/"), "max-age=0");
        assert_eq!(upgraded(&store, "http://a.test/"), None);
    }

    #[test]
    fn domains_that_are_secure_as_a_whole_need_no_visit() {
        assert!(SECURE_DOMAINS.windows(2).all(|pair| pair[0] < pair[1]), "sorted, for the search");
        let store = HstsStore::new();
        assert_eq!(upgraded(&store, "http://x.example.dev:8080/").as_deref(), Some("https://x.example.dev:8080/"));
        assert_eq!(upgraded(&store, "ws://example.APP./s").as_deref(), Some("wss://example.app./s"));
        for other in ["http://office/", "http://example.dev.test/", "http://exampledev/", "http://127.0.0.1/", "https://example.dev/"] {
            assert_eq!(upgraded(&store, other), None, "{other}");
            assert_eq!(upgrade_by_domain(&u(other)), None, "{other}");
        }
        store.note(&u("https://example.dev/"), "max-age=0");
        assert!(upgraded(&store, "http://example.dev/").is_some() && upgrade_by_domain(&u("http://example.dev/")).is_some());
    }

    #[test]
    fn an_expired_host_is_an_ordinary_one() {
        let store = HstsStore::new();
        store.state().hosts.insert("a.test".into(), Policy { expires: now(), include_subdomains: true });
        assert_eq!(upgraded(&store, "http://a.test/"), None);
    }

    #[test]
    fn a_site_full_of_names_pushes_out_only_its_own() {
        let store = HstsStore::new();
        store.note(&u("https://bank.test/"), "max-age=10");
        for i in 0..MAX_PER_SITE * 3 {
            store.note(&u(&format!("https://n{i}.flood.test/")), "max-age=100000");
        }
        assert_eq!(store.len(), MAX_PER_SITE + 1);
        assert!(upgraded(&store, "http://bank.test/").is_some());
        // Nor by many sites: the one with most goes first.
        {
            let mut state = store.state();
            for i in 0.. {
                if state.hosts.len() >= MAX_HOSTS { break; }
                state.hosts.insert(format!("s{i}.test"), Policy { expires: now() + 10_000, include_subdomains: false });
            }
        }
        store.note(&u("https://one-more.test/"), "max-age=100000");
        assert_eq!(store.len(), MAX_HOSTS);
        assert!(upgraded(&store, "http://bank.test/").is_some());
    }

    #[test]
    fn a_file_of_too_many_hosts_is_cut_while_it_is_read() {
        let dir = std::env::temp_dir().join(format!("rh-hsts-long-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hsts.txt");
        let expires = now() + 1000;
        std::fs::write(&path, (0..MAX_HOSTS + 500).map(|n| format!("h{n}.test\t{expires}\t0\n")).collect::<String>()).unwrap();
        assert_eq!(HstsStore::load(&path).len(), MAX_HOSTS);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn windows_of_a_profile_share_a_file_and_clearing_leaves_no_name_in_it() {
        let dir = std::env::temp_dir().join(format!("rh-hsts-{}", std::process::id()));
        let path = dir.join("hsts.txt");
        let _ = std::fs::remove_dir_all(&dir);
        let one = HstsStore::load(&path);
        one.sync(&path).unwrap();
        assert!(!path.exists(), "nothing to say, nothing written");
        one.note(&u("https://a.test/"), "max-age=1000; includeSubDomains");
        one.sync(&path).unwrap();
        let two = HstsStore::load(&path);
        assert!(upgraded(&two, "http://x.a.test/").is_some());
        two.note(&u("https://b.test/"), "max-age=1000");
        one.note(&u("https://c.test/"), "max-age=1000");
        two.sync(&path).unwrap();
        one.sync(&path).unwrap();
        two.sync(&path).unwrap();
        assert_eq!((one.len(), two.len()), (3, 3));
        // One window forgets a host, the other hears of it.
        one.clear_host("x.a.test");
        one.sync(&path).unwrap();
        two.sync(&path).unwrap();
        assert_eq!(upgraded(&two, "http://a.test/"), None);
        assert_eq!(two.len(), 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        two.clear();
        two.sync(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
        one.sync(&path).unwrap();
        assert!(one.is_empty());
        // Damage: what can be read stays.
        std::fs::write(&path, format!("a.test\t{}\t0\n\u{0}\nb.test\tx\t1\n127.0.0.1\t{}\t1\nc.test\t1\t1\nd.test", now() + 50, now() + 50)).unwrap();
        assert_eq!(HstsStore::load(&path).len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
