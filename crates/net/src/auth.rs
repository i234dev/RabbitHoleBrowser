//! HTTP authentication (RFC 9110 §11): the Basic (RFC 7617) and Digest
//! (RFC 7616) schemes, the names and passwords in use and the question to the
//! user.
//!
//! Passwords are kept in memory only, by the process that talks to the
//! network. When to ask and what to send them to is decided in `fetch`.

use crate::headers::native_response_value;
use crate::transport::base64_encode;
use crate::url::{site_of, Url};
use std::collections::HashMap;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Bounds of what a server may make us remember.
const MAX_ENTRIES: usize = 200;
/// Of these, what the pages of one site may fill.
const MAX_ENTRIES_OF_SITE: usize = 20;
const MAX_PATHS: usize = 10;
const MAX_CHALLENGE: usize = 16 * 1024;
/// How long a request waits for the answer given to another one.
const WAIT_TIME: Duration = Duration::from_secs(600);

#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub user: String,
    pub password: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credentials(..)")
    }
}

impl Credentials {
    /// None for text no scheme can carry (RFC 7617 §2).
    pub fn new(user: &str, password: &str) -> Option<Credentials> {
        let clean = |s: &str| s.len() <= 4096 && !s.chars().any(char::is_control);
        (clean(user) && clean(password)).then(|| Credentials { user: user.into(), password: password.into() })
    }

    /// The user name and password written in `url`.
    pub fn of_url(url: &Url) -> Option<Credentials> {
        if url.username.is_empty() && url.password.is_empty() {
            return None;
        }
        Credentials::new(&crate::url::percent_decode(&url.username), &crate::url::percent_decode(&url.password))
    }

    /// Those of a `Basic` header value.
    pub(crate) fn of_basic(value: &str) -> Option<Credentials> {
        let text = crate::fetch::base64_decode(value.strip_prefix("Basic ")?)?;
        let text = String::from_utf8(text).ok()?;
        let (user, password) = text.split_once(':').unwrap_or((&text, ""));
        Credentials::new(user, password)
    }
}

/// What the user is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthQuestion {
    /// Who asks: the origin (`https://a.test:8443`), or `host:port` of a proxy.
    pub host: String,
    pub proxy: bool,
    /// Nobody on the way can read the answer.
    pub encrypted: bool,
    /// The last answer was not accepted.
    pub again: bool,
    /// For the page the tab goes to, not for a part of the one it shows.
    pub navigation: bool,
    /// The user started that navigation.
    pub by_user: bool,
}

/// Asks the user and waits for the answer (None: no).
pub trait AuthPrompt: Send + Sync {
    fn ask(&self, question: &AuthQuestion) -> Option<Credentials>;
    /// The tab the question is shown in. Its requests for one protection space
    /// share a question; another tab, where nobody would see it, has its own.
    fn tab(&self) -> u64 {
        0
    }
    /// Nobody waits for the request any more.
    fn gone(&self) -> bool {
        false
    }
}

impl std::fmt::Debug for dyn AuthPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("dyn AuthPrompt")
    }
}

// -------------------------------------------------------------- challenges

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Hash {
    Md5,
    Sha256,
}

impl Hash {
    fn hex(self, data: &str) -> String {
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        match self {
            Hash::Md5 => hex(&md5(data.as_bytes())),
            Hash::Sha256 => hex(&sha256(data.as_bytes())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Digest {
    nonce: String,
    opaque: Option<String>,
    hash: Hash,
    session: bool,
    /// The algorithm as the server wrote it.
    algorithm: Option<String>,
    /// `qop=auth`; false for the form of RFC 2069.
    qop: bool,
    user_hash: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Challenge {
    pub(crate) realm: String,
    /// None: Basic.
    digest: Option<Digest>,
    /// The password was right, the nonce too old.
    pub(crate) stale: bool,
}

type Parameters = Vec<(String, String)>;

/// Reads the comma-separated list of challenges, whose own parameters are
/// separated by commas as well. Stops at the first thing it cannot read.
fn parse(value: &str) -> Vec<(String, Parameters)> {
    fn token(s: &str) -> usize {
        s.bytes().take_while(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(b)).count()
    }
    let ows = |s: &str| s.len() - s.trim_start_matches([' ', '\t']).len();
    let mut found: Vec<(String, Parameters)> = Vec::new();
    let mut rest = value;
    loop {
        rest = rest.trim_start_matches([' ', '\t', ',']);
        let n = token(rest);
        if n == 0 || found.len() > 16 {
            return found;
        }
        let (name, after) = rest.split_at(n);
        let spaces = ows(after);
        if let Some(mut text) = after[spaces..].strip_prefix('=').filter(|_| !found.is_empty()) {
            // A parameter of the last challenge.
            text = &text[ows(text)..];
            let value = if let Some(quoted) = text.strip_prefix('"') {
                let (mut out, mut escaped, mut end) = (String::new(), false, None);
                for (i, c) in quoted.char_indices() {
                    match c {
                        _ if escaped => { out.push(c); escaped = false; }
                        '\\' => escaped = true,
                        '"' => { end = Some(i + 1); break; }
                        c => out.push(c),
                    }
                }
                let Some(end) = end else {
                    // An open quote: nothing said for this challenge holds.
                    found.pop();
                    return found;
                };
                rest = &quoted[end..];
                out
            } else {
                let end = text.find([',', ' ', '\t']).unwrap_or(text.len());
                rest = &text[end..];
                text[..end].to_string()
            };
            if let Some((_, parameters)) = found.last_mut() {
                parameters.push((name.to_ascii_lowercase(), value));
            }
            continue;
        }
        found.push((name.to_ascii_lowercase(), Vec::new()));
        rest = &after[spaces..];
        // A token68 (as Negotiate has), which nothing here needs.
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || "-._~+/".contains(c))).unwrap_or(rest.len());
        let padded = end + rest[end..].bytes().take_while(|b| *b == b'=').count();
        let tail = rest[padded..].trim_start_matches([' ', '\t']);
        if spaces > 0 && padded > 0 && (tail.is_empty() || tail.starts_with(',')) {
            rest = tail;
        }
    }
}

impl Challenge {
    fn read(scheme: &str, parameters: &Parameters) -> Option<Challenge> {
        let get = |name: &str| parameters.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        let realm = get("realm").unwrap_or_default();
        match scheme {
            "basic" => Some(Challenge { realm, digest: None, stale: false }),
            "digest" => {
                let algorithm = get("algorithm");
                let (hash, session) = match algorithm.as_deref().unwrap_or("MD5").to_ascii_uppercase().as_str() {
                    "MD5" => (Hash::Md5, false),
                    "MD5-SESS" => (Hash::Md5, true),
                    "SHA-256" => (Hash::Sha256, false),
                    "SHA-256-SESS" => (Hash::Sha256, true),
                    _ => return None,
                };
                let qop = match get("qop") {
                    Some(list) if list.split(',').any(|q| q.trim().eq_ignore_ascii_case("auth")) => true,
                    // Only auth-int, which nothing in use asks for alone.
                    Some(list) if !list.trim().is_empty() => return None,
                    _ => false,
                };
                let yes = |name: &str| get(name).is_some_and(|v| v.eq_ignore_ascii_case("true"));
                let digest = Digest { nonce: get("nonce")?, opaque: get("opaque"), hash, session, algorithm, qop, user_hash: yes("userhash") };
                Some(Challenge { realm, digest: Some(digest), stale: yes("stale") })
            }
            _ => None,
        }
    }

    /// The strongest challenge in the `name` headers we can answer.
    pub(crate) fn best(headers: &[(String, String)], name: &str) -> Option<Challenge> {
        let mut best: Option<Challenge> = None;
        for (_, value) in headers.iter().filter(|(k, v)| k.eq_ignore_ascii_case(name) && v.len() <= MAX_CHALLENGE).take(16) {
            for (scheme, parameters) in parse(&native_response_value(value)) {
                let Some(challenge) = Challenge::read(&scheme, &parameters) else { continue };
                let strength = |c: &Challenge| c.digest.as_ref().map(|d| d.hash);
                if best.as_ref().is_none_or(|b| strength(&challenge) > strength(b)) {
                    best = Some(challenge);
                }
            }
        }
        best
    }

    pub(crate) fn is_digest(&self) -> bool {
        self.digest.is_some()
    }

    fn same_nonce(&self, other: &Challenge) -> bool {
        matches!((&self.digest, &other.digest), (Some(a), Some(b)) if a.nonce == b.nonce)
    }

    /// The `Authorization` value for the `count`th request with this nonce.
    fn answer(&self, who: &Credentials, method: &str, target: &str, count: u32, cnonce: &str) -> String {
        let Some(d) = &self.digest else {
            return format!("Basic {}", base64_encode(format!("{}:{}", who.user, who.password).as_bytes()));
        };
        let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let h = |s: String| d.hash.hex(&s);
        let mut secret = h(format!("{}:{}:{}", who.user, self.realm, who.password));
        if d.session {
            secret = h(format!("{secret}:{}:{cnonce}", d.nonce));
        }
        let request = h(format!("{method}:{target}"));
        let response = if d.qop {
            h(format!("{secret}:{}:{count:08x}:{cnonce}:auth:{request}", d.nonce))
        } else {
            h(format!("{secret}:{}:{request}", d.nonce))
        };
        let user = if d.user_hash { h(format!("{}:{}", who.user, self.realm)) } else { who.user.clone() };
        let mut out = format!("Digest username={}, realm={}, nonce={}, uri={}, response=\"{response}\"", quote(&user), quote(&self.realm), quote(&d.nonce), quote(target));
        if let Some(algorithm) = &d.algorithm {
            out.push_str(&format!(", algorithm={algorithm}"));
        }
        if let Some(opaque) = &d.opaque {
            out.push_str(&format!(", opaque={}", quote(opaque)));
        }
        if d.qop {
            out.push_str(&format!(", qop=auth, nc={count:08x}"));
        }
        if d.qop || d.session {
            out.push_str(&format!(", cnonce=\"{cnonce}\""));
        }
        if d.user_hash {
            out.push_str(", userhash=true");
        }
        out
    }
}

fn cnonce() -> String {
    let mut bytes = [0u8; 16];
    // (Without randomness the answer is still right, only easier to replay
    // for a server that chose the nonce; it is the server's own.)
    let _ = rabbithole_sandbox::random_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The path of the request line.
pub(crate) fn target(url: &Url) -> String {
    let path = if url.path.is_empty() { "/" } else { &url.path };
    match &url.query {
        Some(query) => format!("{path}?{query}"),
        None => path.to_string(),
    }
}

/// The directory of `url`, which with all below it belongs to the same
/// protection space (RFC 7617 §2.2).
fn directory(url: &Url) -> &str {
    url.path.rfind('/').map_or("/", |i| &url.path[..=i])
}

// ------------------------------------------------------------------- store

/// A protection space as one top-level site sees it. What the user gave on a
/// page of one site is not sent when another site's page asks for the same
/// address.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Space {
    pub(crate) partition: String,
    pub(crate) origin: String,
    pub(crate) realm: String,
}

struct Entry {
    space: Space,
    challenge: Challenge,
    credentials: Credentials,
    /// Given for Digest: never sent readable (Basic) without asking again.
    digest: bool,
    count: u32,
    paths: Vec<String>,
}

/// An answer that was sent, to know what a refusal is about.
#[derive(Debug, Clone)]
pub(crate) struct Sent {
    pub(crate) header: String,
    pub(crate) realm: String,
    pub(crate) credentials: Credentials,
    /// Before the server asked.
    pub(crate) ahead: bool,
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    asking: Vec<(Space, u64)>,
    /// How often the user said no, by space and tab.
    refusals: HashMap<(Space, u64), u64>,
}

impl State {
    /// Keep `entry`, whose space has no other. A site makes room among its own.
    fn keep(&mut self, entry: Entry) {
        let same = |e: &Entry| e.space.partition == entry.space.partition;
        if self.entries.iter().filter(|e| same(e)).count() >= MAX_ENTRIES_OF_SITE {
            if let Some(at) = self.entries.iter().position(same) { self.entries.remove(at); }
        }
        if self.entries.len() >= MAX_ENTRIES { self.entries.remove(0); }
        self.entries.push(entry);
    }
}

/// The passwords of one profile's session, shared by its fetchers.
#[derive(Default)]
pub struct AuthStore {
    state: Mutex<State>,
    answered: Condvar,
}

impl std::fmt::Debug for AuthStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthStore(..)")
    }
}

/// Lets the others go on even if asking panics.
struct Asking<'a>(&'a AuthStore, &'a (Space, u64), bool);

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.asking.retain(|place| place != self.1);
        if !self.2 {
            if state.refusals.len() >= MAX_ENTRIES {
                state.refusals.clear();
            }
            *state.refusals.entry(self.1.clone()).or_default() += 1;
        }
        drop(state);
        self.0.answered.notify_all();
    }
}

impl AuthStore {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.state().entries.is_empty()
    }

    /// The answer to send with a request before it is asked for: only below a
    /// directory the server asked for.
    pub(crate) fn ahead(&self, partition: &str, url: &Url, method: &str, target: &str) -> Option<Sent> {
        let (origin, path) = (url.origin(), directory(url));
        let mut state = self.state();
        let depth = |e: &Entry| {
            let own = e.space.partition == partition && e.space.origin == origin;
            own.then(|| e.paths.iter().filter(|p| path.starts_with(p.as_str())).map(String::len).max()).flatten()
        };
        let (_, at) = state.entries.iter().enumerate().filter_map(|(i, e)| Some((depth(e)?, i))).max()?;
        let e = &mut state.entries[at];
        e.count = e.count.saturating_add(1);
        let header = e.challenge.answer(&e.credentials, method, target, e.count, &cnonce());
        Some(Sent { header, realm: e.space.realm.clone(), credentials: e.credentials.clone(), ahead: true })
    }

    /// The answer to `challenge`, remembered for what follows.
    pub(crate) fn answer(&self, space: &Space, url: &Url, challenge: &Challenge, who: Credentials, method: &str, target: &str) -> Sent {
        let mut state = self.state();
        let mut entry = match state.entries.iter().position(|e| e.space == *space) {
            Some(at) => state.entries.remove(at),
            None => Entry { space: space.clone(), challenge: challenge.clone(), credentials: who.clone(), digest: true, count: 0, paths: Vec::new() },
        };
        if entry.credentials != who || !entry.challenge.same_nonce(challenge) {
            entry.count = 0;
        }
        entry.digest = challenge.is_digest() && (entry.digest || entry.credentials != who);
        entry.challenge = challenge.clone();
        entry.credentials = who.clone();
        entry.count = entry.count.saturating_add(1);
        let path = directory(url).to_string();
        if !entry.paths.iter().any(|p| path.starts_with(p.as_str())) {
            entry.paths.retain(|p| !p.starts_with(&path));
            if entry.paths.len() >= MAX_PATHS { entry.paths.remove(0); }
            entry.paths.push(path);
        }
        let header = challenge.answer(&who, method, target, entry.count, &cnonce());
        state.keep(entry);
        Sent { header, realm: space.realm.clone(), credentials: who, ahead: false }
    }

    /// The server did not take `who`.
    pub(crate) fn reject(&self, space: &Space, who: &Credentials) {
        self.state().entries.retain(|e| e.space != *space || e.credentials != *who);
    }

    /// Credentials for `space` other than `bad`: known ones or, when `prompt`
    /// may ask, the user's. Requests for one space ask once between them.
    /// `digest`: the server's challenge is one; what was given for a Digest is
    /// no answer to a Basic one, which whoever is in between could have made.
    pub(crate) fn find(&self, space: &Space, digest: bool, bad: Option<&Credentials>, prompt: Option<(&dyn AuthPrompt, &AuthQuestion)>) -> Option<Credentials> {
        let started = Instant::now();
        let mut state = self.state();
        let place = (space.clone(), prompt.map_or(0, |(prompt, _)| prompt.tab()));
        let refusals = |state: &State| state.refusals.get(&place).copied().unwrap_or(0);
        let before = refusals(&state);
        let (prompt, question) = loop {
            if let Some(e) = state.entries.iter().find(|e| e.space == *space && Some(&e.credentials) != bad && (digest || !e.digest)) {
                return Some(e.credentials.clone());
            }
            let asks = prompt?;
            if refusals(&state) != before || asks.0.gone() || started.elapsed() > WAIT_TIME {
                return None;
            }
            if !state.asking.contains(&place) {
                state.asking.push(place.clone());
                break asks;
            }
            state = self.answered.wait_timeout(state, Duration::from_millis(200)).unwrap_or_else(|e| e.into_inner()).0;
        };
        drop(state);
        let mut asking = Asking(self, &place, false);
        let answer = prompt.ask(question);
        if let Some(who) = &answer {
            asking.2 = true;
            // For those who wait. The challenge is replaced when it is used.
            let mut state = self.state();
            state.entries.retain(|e| e.space != *space);
            let challenge = Challenge { realm: space.realm.clone(), digest: None, stale: false };
            state.keep(Entry { space: space.clone(), challenge, credentials: who.clone(), digest, count: 0, paths: Vec::new() });
        }
        answer
    }

    pub fn clear(&self) {
        let mut state = self.state();
        state.entries.clear();
        state.refusals.clear();
    }

    /// Forget what was given to the site of `host`, or on its pages.
    pub fn clear_host(&self, host: &str) {
        let site = site_of(host);
        let of = |origin: &str| Url::parse_absolute(origin).is_some_and(|url| site_of(&url.host) == site);
        let mut state = self.state();
        let page = |partition: &str| partition.split_once("://").is_some_and(|(_, page)| page == site);
        state.entries.retain(|e| !page(&e.space.partition) && !of(&e.space.origin));
    }
}

// ------------------------------------------------------------------ hashes

fn sha256(data: &[u8]) -> Vec<u8> {
    use rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256;
    match TLS13_AES_128_GCM_SHA256 {
        rustls::SupportedCipherSuite::Tls13(suite) => suite.common.hash_provider.hash(data).as_ref().to_vec(),
        #[allow(unreachable_patterns)]
        _ => unreachable!("a TLS 1.3 suite"),
    }
}

/// MD5 (RFC 1321), for Digest servers that know nothing better.
fn md5(data: &[u8]) -> [u8; 16] {
    const SHIFT: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    static SINES: std::sync::LazyLock<[u32; 64]> = std::sync::LazyLock::new(|| std::array::from_fn(|i| (((i + 1) as f64).sin().abs() * 4_294_967_296.0) as u32));
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 { message.push(0); }
    message.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_le_bytes());
    let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    for block in message.chunks_exact(64) {
        let word = |i: usize| u32::from_le_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let sum = a.wrapping_add(f).wrapping_add(SINES[i]).wrapping_add(word(g));
            (a, d, c, b) = (d, c, b, b.wrapping_add(sum.rotate_left(SHIFT[i / 16][i % 4])));
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) { *s = s.wrapping_add(v); }
    }
    let mut out = [0; 16];
    for (chunk, s) in out.chunks_exact_mut(4).zip(state) { chunk.copy_from_slice(&s.to_le_bytes()); }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn u(url: &str) -> Url {
        Url::parse_absolute(url).unwrap()
    }

    fn who(user: &str, password: &str) -> Credentials {
        Credentials::new(user, password).unwrap()
    }

    fn best(values: &[&str]) -> Option<Challenge> {
        let headers: Vec<_> = values.iter().map(|v| ("www-authenticate".to_string(), v.to_string())).collect();
        Challenge::best(&headers, "WWW-Authenticate")
    }

    #[test]
    fn hashes_match_the_published_values() {
        assert_eq!(Hash::Md5.hex(""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(Hash::Md5.hex("message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(Hash::Md5.hex(&"1234567890".repeat(8)), "57edf4a22be3c955ac49da2e2107b67a");
        assert_eq!(Hash::Sha256.hex("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn digest_answers_match_the_examples_of_the_standards() {
        // RFC 7616 §3.9.1, both algorithms.
        let challenge = |algorithm: &str| format!("Digest realm=\"http-auth@example.org\", qop=\"auth, auth-int\", algorithm={algorithm}, nonce=\"7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v\", opaque=\"FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS\"");
        let cnonce = "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ";
        for (algorithm, response) in [("MD5", "8ca523f5e9506fed4657c9700eebdbec"), ("SHA-256", "753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1")] {
            let answer = best(&[&challenge(algorithm)]).unwrap().answer(&who("Mufasa", "Circle of Life"), "GET", "/dir/index.html", 1, cnonce);
            assert!(answer.contains(&format!("response=\"{response}\"")), "{answer}");
            assert!(answer.contains("qop=auth, nc=00000001") && answer.contains("opaque=\"FQhe/"), "{answer}");
        }
        // RFC 2069 as corrected by its erratum: no qop.
        let old = best(&["Digest realm=\"testrealm@host.com\", nonce=\"dcd98b7102dd2f0e8b11d0f600bfb0c093\", opaque=\"5ccc069c403ebaf9f0171e9517f40e41\""]).unwrap();
        let answer = old.answer(&who("Mufasa", "CircleOfLife"), "GET", "/dir/index.html", 1, "x");
        assert!(answer.contains("response=\"1949323746fe6a43ef61f9606e7febea\"") && !answer.contains("nc=") && !answer.contains("cnonce="), "{answer}");
    }

    #[test]
    fn the_strongest_scheme_we_know_is_chosen() {
        let realm = |values: &[&str]| best(values).map(|c| (c.realm.clone(), c.is_digest()));
        assert_eq!(realm(&["Basic realm=\"a, b=\\\"c\\\"\""]), Some(("a, b=\"c\"".into(), false)));
        assert_eq!(realm(&["bAsIc"]), Some((String::new(), false)));
        assert_eq!(realm(&["Newauth realm=\"apps\", type=1, title=\"Login to \\\"apps\\\"\", Basic realm=\"simple\""]), Some(("simple".into(), false)));
        assert_eq!(realm(&["Negotiate", "NTLM TlRMTVNTUAAC==, Basic realm=x"]), Some(("x".into(), false)));
        assert_eq!(realm(&["Basic realm=b", "Digest realm=d, nonce=n"]), Some(("d".into(), true)));
        assert_eq!(best(&["Digest realm=five, nonce=n, Digest realm=two, nonce=n, algorithm=SHA-256"]).unwrap().realm, "two");
        for none in ["", ",,", "=", "Bearer realm=x", "Negotiate abc=", "Digest realm=x", "Digest realm=x, nonce=n, algorithm=SHA-512-256", "Digest realm=x, nonce=n, qop=auth-int", "Basic realm=\"open"] {
            assert_eq!(best(&[none]), None, "{none:?}");
        }
        assert_eq!(best(&[&format!("Basic realm=\"{}\"", "x".repeat(MAX_CHALLENGE))]), None);
        // Nothing a server writes makes this fail.
        for junk in ["Basic realm=\"\\", "Digest ,,,=\"", "a b c d e", "Basic é=\"ñ\"", "Basic realm=é, x"] {
            best(&[junk]);
        }
    }

    #[test]
    fn quotes_and_control_characters_cannot_leave_their_field() {
        let c = best(&["Digest realm=\"a\\\"b\", nonce=\"n\\\\\""]).unwrap();
        let answer = c.answer(&who("x\", evil=\"1", "p"), "GET", "/", 1, "c");
        assert!(answer.starts_with("Digest username=\"x\\\", evil=\\\"1\", realm=\"a\\\"b\", nonce=\"n\\\\\""), "{answer}");
        assert_eq!(Credentials::new("a\r\nX: y", "p"), None);
        assert_eq!(Credentials::of_url(&u("http://a%0d%0aX:p@h.test/")), None);
        assert_eq!(format!("{:?}", who("secret", "secret")), "Credentials(..)");
    }

    #[test]
    fn passwords_go_ahead_only_below_their_directory_and_for_their_own_page() {
        let store = AuthStore::default();
        let c = best(&["Basic realm=r"]).unwrap();
        let space = |partition: &str| Space { partition: partition.into(), origin: "https://a.test".into(), realm: "r".into() };
        let url = u("https://a.test/in/side/page?q");
        store.answer(&space("https://a.test"), &url, &c, who("u", "p"), "GET", "/in/side/page?q");
        let ahead = |partition: &str, url: &str| store.ahead(partition, &u(url), "GET", "/").map(|s| s.header);
        assert_eq!(ahead("https://a.test", "https://a.test/in/side/").as_deref(), Some("Basic dTpw"));
        assert!(ahead("https://a.test", "https://a.test/in/side/deep/er").is_some());
        for (partition, url) in [("https://a.test", "https://a.test/in/other"), ("https://a.test", "https://a.test/in/sidecar/x"), ("https://a.test", "https://a.test/"), ("https://a.test", "http://a.test/in/side/"),
            ("https://a.test", "https://a.test:8443/in/side/"), ("https://a.test", "https://b.a.test/in/side/"), ("http://a.test", "https://a.test/in/side/"), ("https://evil.test", "https://a.test/in/side/")] {
            assert_eq!(ahead(partition, url), None, "{partition} {url}");
        }
        // Another password in use is not taken away by a refusal of the old.
        store.reject(&space("https://a.test"), &who("u", "old"));
        assert!(ahead("https://a.test", "https://a.test/in/side/").is_some());
        store.reject(&space("https://a.test"), &who("u", "p"));
        assert_eq!(ahead("https://a.test", "https://a.test/in/side/"), None);
        for clear in [AuthStore::clear as fn(&AuthStore), |s| s.clear_host("www.a.test")] {
            store.answer(&space("https://a.test"), &url, &c, who("u", "p"), "GET", "/");
            clear(&store);
            assert_eq!(ahead("https://a.test", "https://a.test/in/side/"), None);
        }
    }

    #[test]
    fn a_site_cannot_push_out_the_passwords_of_another() {
        let store = AuthStore::default();
        let url = u("https://a.test/");
        let space = |partition: &str, realm: String| Space { partition: partition.into(), origin: "https://a.test".into(), realm };
        let basic = |realm: &str| Challenge { realm: realm.into(), digest: None, stale: false };
        store.answer(&space("https://a.test", "r".into()), &url, &basic("r"), who("u", "p"), "GET", "/");
        for i in 0..MAX_ENTRIES {
            let realm = format!("r{i}");
            store.answer(&space("https://e.test", realm.clone()), &url, &basic(&realm), who("x", "y"), "GET", "/");
        }
        let known = |partition: &str, realm: &str| store.find(&space(partition, realm.into()), false, None, None).is_some();
        assert!(known("https://a.test", "r"));
        // Its own oldest went.
        assert!(known("https://e.test", "r199") && known("https://e.test", "r180") && !known("https://e.test", "r179"));
        assert_eq!(store.state().entries.len(), 1 + MAX_ENTRIES_OF_SITE);
    }

    #[test]
    fn a_nonce_is_counted() {
        let store = AuthStore::default();
        let space = Space { partition: "a.test".into(), origin: "https://a.test".into(), realm: "r".into() };
        let c = best(&["Digest realm=r, nonce=one, qop=auth"]).unwrap();
        let url = u("https://a.test/");
        assert!(store.answer(&space, &url, &c, who("u", "p"), "GET", "/").header.contains("nc=00000001"));
        assert!(store.ahead("a.test", &url, "GET", "/").unwrap().header.contains("nc=00000002"));
        assert!(store.answer(&space, &url, &c, who("u", "p"), "GET", "/").header.contains("nc=00000003"));
        let c = best(&["Digest realm=r, nonce=two, qop=auth"]).unwrap();
        assert!(store.answer(&space, &url, &c, who("u", "p"), "GET", "/").header.contains("nc=00000001"));
    }

    /// Asks in the tab `.0`, which says `.1`.
    struct InTab(u64, Option<Credentials>, AtomicUsize);

    impl AuthPrompt for InTab {
        fn ask(&self, _: &AuthQuestion) -> Option<Credentials> {
            self.2.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(400));
            self.1.clone()
        }
        fn tab(&self) -> u64 {
            self.0
        }
    }

    #[test]
    fn a_tab_does_not_wait_for_the_question_of_another() {
        let store = Arc::new(AuthStore::default());
        let tabs: Vec<_> = [None, Some(who("u", "p"))].into_iter().enumerate().map(|(n, answer)| {
            let (store, prompt) = (store.clone(), Arc::new(InTab(n as u64, answer, AtomicUsize::new(0))));
            let asked = prompt.clone();
            (asked, std::thread::spawn(move || {
                let space = Space { partition: "https://a".into(), origin: "https://a".into(), realm: "r".into() };
                let question = AuthQuestion { host: "https://a".into(), proxy: false, encrypted: true, again: false, navigation: true, by_user: true };
                store.find(&space, false, None, Some((&*prompt, &question)))
            }))
        }).collect();
        let answers: Vec<_> = tabs.into_iter().map(|(prompt, thread)| (thread.join().unwrap(), prompt.2.load(Ordering::SeqCst))).collect();
        assert_eq!(answers, [(None, 1), (Some(who("u", "p")), 1)]);
    }

    struct Slow(AtomicUsize, Option<Credentials>);

    impl AuthPrompt for Slow {
        fn ask(&self, _: &AuthQuestion) -> Option<Credentials> {
            self.0.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(300));
            self.1.clone()
        }
    }

    #[test]
    fn requests_of_one_space_ask_once_and_share_the_answer_or_the_refusal() {
        for answer in [Some(who("u", "p")), None] {
            let (store, prompt) = (Arc::new(AuthStore::default()), Arc::new(Slow(AtomicUsize::new(0), answer.clone())));
            let threads: Vec<_> = (0..6).map(|_| {
                let (store, prompt) = (store.clone(), prompt.clone());
                std::thread::spawn(move || {
                    let space = Space { partition: "a".into(), origin: "https://a".into(), realm: "r".into() };
                    let question = AuthQuestion { host: "https://a".into(), proxy: false, encrypted: true, again: false, navigation: false, by_user: false };
                    store.find(&space, false, None, Some((&*prompt, &question)))
                })
            }).collect();
            // (All six start well within the time the first one asks.)
            for thread in threads {
                assert_eq!(thread.join().unwrap(), answer);
            }
            assert_eq!(prompt.0.load(Ordering::SeqCst), 1);
        }
    }
}
