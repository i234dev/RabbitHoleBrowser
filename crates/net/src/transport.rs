//! Connections: DNS (with a small cache), TCP connect, TLS (see [`crate::tls`]) with
//! ALPN, HTTP proxies from the environment, and a thread-safe split of a
//! TLS stream into independent read/write halves (for HTTP/2 and
//! WebSocket, where one thread reads while others write).

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::access::AccessPolicy;
use crate::local_network::{AddressSpace, Check, Peer};
use crate::tls::{make_configs, Config, Core};

/// Application protocols we offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Alpn {
    /// `h2`, then `http/1.1`.
    H2OrHttp1,
    /// `http/1.1` only (after an HTTP/2 failure, and for WebSocket).
    Http1,
}

type TlsConfigs = (Arc<Config>, Arc<Config>);
static LOOPBACK_ROOTS: OnceLock<rustls::RootCertStore> = OnceLock::new();

/// These belong to the same partition as the connection pool. In particular
/// a TLS ticket can identify a previous visit even without any cookies.
#[derive(Default)]
pub(crate) struct State {
    dns: Mutex<HashMap<(String, u16), (Vec<SocketAddr>, Instant)>>,
    tls: OnceLock<TlsConfigs>,
    loopback_tls: OnceLock<TlsConfigs>,
    pub(crate) proxy_logins: crate::auth::AuthStore,
}

pub(crate) fn shared_state() -> &'static Arc<State> {
    static STATE: OnceLock<Arc<State>> = OnceLock::new();
    STATE.get_or_init(Default::default)
}

/// Install the certificate authority for a local test server. Its chain,
/// validity interval and server name are verified as usual.
pub fn install_loopback_ca(pem: &[u8]) -> io::Result<()> {
    use rustls::pki_types::{pem::PemObject, CertificateDer};
    let cert = CertificateDer::from_pem_slice(pem).map_err(io::Error::other)?;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert).map_err(io::Error::other)?;
    LOOPBACK_ROOTS.set(roots).map_err(|_| io::Error::new(io::ErrorKind::AlreadyExists, "loopback authority already configured"))
}

/// Domains (with their subdomains) that a test runner maps to the
/// loopback interface, like the `web-platform.test` hosts entries that
/// wptserve expects. Empty unless a runner installs them.
static TEST_HOSTS: OnceLock<Vec<String>> = OnceLock::new();

/// Resolve `domains` and all their subdomains to 127.0.0.1 in this
/// process, without DNS (for test runners such as `rh-wpt --wptserve`;
/// normal browsing never installs any). Can be set once.
pub fn install_test_hosts(domains: &[&str]) -> io::Result<()> {
    let list: Vec<String> = domains.iter().map(|d| d.trim_end_matches('.').to_ascii_lowercase()).filter(|d| !d.is_empty()).collect();
    TEST_HOSTS.set(list).map_err(|_| io::Error::new(io::ErrorKind::AlreadyExists, "test hosts already configured"))
}

/// Is `host` one of the installed test domains or a subdomain of one?
pub fn is_test_host(host: &str) -> bool {
    let Some(domains) = TEST_HOSTS.get() else { return false };
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    domains.iter().any(|d| h == *d || h.strip_suffix(d.as_str()).is_some_and(|rest| rest.ends_with('.')))
}

fn local_tls_endpoint(host: &str, peer: SocketAddr) -> bool {
    peer.ip().is_loopback() && (crate::cookies::is_loopback_host(host) || is_test_host(host))
}

fn tls_config(state: &State, host: &str, peer: SocketAddr, alpn: Alpn) -> Arc<Config> {
    let (both, h1) = if let Some(roots) = LOOPBACK_ROOTS.get().filter(|_| local_tls_endpoint(host, peer)) {
        state.loopback_tls.get_or_init(|| make_configs(roots.clone()))
    } else {
        state.tls.get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            make_configs(roots)
        })
    };
    match alpn {
        Alpn::H2OrHttp1 => both.clone(),
        Alpn::Http1 => h1.clone(),
    }
}

// ------------------------------------------------------------------ DNS


const DNS_TTL: Duration = Duration::from_secs(60);

/// Development-only DNS override read once from `RH_HOST_RESOLVER_RULES`,
/// a comma-separated list of `MAP <pattern> <ip>` rules as in Chrome's
/// `--host-resolver-rules`: the pattern is `*`, `*.suffix` or a host name.
/// The first matching rule wins. Unset: no effect.
fn host_resolver_rule(host: &str) -> Option<std::net::IpAddr> {
    static RULES: OnceLock<Vec<(String, std::net::IpAddr)>> = OnceLock::new();
    let rules = RULES.get_or_init(|| {
        let Ok(spec) = std::env::var("RH_HOST_RESOLVER_RULES") else { return Vec::new() };
        spec.split(',')
            .filter_map(|r| {
                let mut it = r.split_whitespace();
                if !it.next()?.eq_ignore_ascii_case("MAP") {
                    return None;
                }
                let pat = it.next()?.to_ascii_lowercase();
                let ip = it.next()?.parse().ok()?;
                Some((pat, ip))
            })
            .collect()
    });
    rules.iter().find(|(pat, _)| pat == "*" || pat == host || pat.strip_prefix("*.").is_some_and(|suffix| host.len() > suffix.len() && host.ends_with(suffix) && host.as_bytes()[host.len() - suffix.len() - 1] == b'.')).map(|(_, ip)| *ip)
}

static FORBID_DIRECT: AtomicBool = AtomicBool::new(false);

rabbithole_tls::thread_local! {
    static BROWSER_SIDE: std::cell::Cell<u32> = std::cell::Cell::new(0);
}

/// Refuse every direct network access from now on, process-wide: DNS
/// resolution, `connect` and WebRTC UDP binding return an error. A
/// sandboxed renderer calls it before entering the OS sandbox, so a code
/// path that bypasses the network broker fails loudly instead of reaching
/// the network. Threads inside a [`browser_side`] scope are exempt (the
/// in-process `LocalNetworkBroker`, for tests); the real browser process
/// never calls this function, so it is unaffected. There is no way back.
pub fn forbid_direct_network() {
    FORBID_DIRECT.store(true, Ordering::SeqCst);
}

/// Whether direct network access is currently refused on this thread.
pub fn direct_network_forbidden() -> bool {
    FORBID_DIRECT.load(Ordering::SeqCst) && BROWSER_SIDE.with(|c| c.get()) == 0
}

/// `Err` when [`forbid_direct_network`] applies to this thread.
pub fn check_direct_network() -> io::Result<()> {
    if crate::rec::replayer().is_some() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "network access is off while replaying a recording (RH_NET_REPLAY)"));
    }
    if direct_network_forbidden() {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "direct network access is forbidden in this process (use the network broker)"))
    } else {
        Ok(())
    }
}

/// Marks the current thread as browser side until dropped (nesting is fine).
/// Only the thread itself is exempt: threads it spawns are not.
pub struct BrowserSideGuard(());

pub fn browser_side() -> BrowserSideGuard {
    BROWSER_SIDE.with(|c| c.set(c.get() + 1));
    BrowserSideGuard(())
}

impl Drop for BrowserSideGuard {
    fn drop(&mut self) {
        BROWSER_SIDE.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// Resolve `host:port` (cached for a minute).
pub fn resolve(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    resolve_in(shared_state(), host, port)
}

fn resolve_in(state: &State, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    check_direct_network()?;
    let host_clean = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host_clean.parse::<std::net::IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let lower = host_clean.trim_end_matches('.').to_ascii_lowercase();
    // "Let localhost be localhost": `localhost` and `*.localhost` always
    // resolve to loopback, never through DNS (RFC 6761 §6.3, as Chrome
    // and Firefox do). Local multi-site setups and tests rely on it.
    if lower == "localhost" || lower.ends_with(".localhost") {
        return Ok(vec![SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), port), SocketAddr::new(std::net::Ipv6Addr::LOCALHOST.into(), port)]);
    }
    if is_test_host(&lower) {
        return Ok(vec![SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), port)]);
    }
    if let Some(ip) = host_resolver_rule(&lower) {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let key = (lower, port);
    if let Some((addrs, t)) = state.dns.lock().unwrap().get(&key) {
        if t.elapsed() < DNS_TTL {
            return Ok(addrs.clone());
        }
    }
    let addrs: Vec<SocketAddr> = (host_clean, port).to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("no addresses for {host}")));
    }
    state.dns.lock().unwrap().insert(key, (addrs.clone(), Instant::now()));
    Ok(addrs)
}

/// The address that answered leads the next connections to its host, so only
/// the first ones meet those that do not.
fn prefer_address(state: &State, host: &str, port: u16, won: SocketAddr) {
    let key = (host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase(), port);
    if let Some((addrs, _)) = state.dns.lock().unwrap().get_mut(&key) {
        if let Some(at) = addrs.iter().position(|a| *a == won) {
            addrs[..=at].rotate_right(1);
        }
    }
}

fn forget_dns(state: &State, host: &str, port: u16) {
    state.dns.lock().unwrap().remove(&(host.to_ascii_lowercase(), port));
}

/// A connection an [`AccessPolicy`] refused.
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

fn refused(host: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, Refused(AccessPolicy::refused_address(host)))
}

/// The policy's message, when `e` is a refused connection.
pub(crate) fn refusal(e: &io::Error) -> Option<String> {
    e.get_ref().and_then(|inner| inner.downcast_ref::<Refused>()).map(|r| r.0.clone())
}

/// Open a TCP connection, racing the addresses (IPv4 and IPv6 interleaved,
/// started [`ATTEMPT_DELAY`] apart: a broken one costs that, not its timeout).
pub fn tcp_connect(host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
    tcp_connect_with(shared_state(), host, port, timeout, None, None)
}

fn local_refusal() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, Refused(crate::local_network::DENIED.into()))
}

/// Use the very answers that will be raced. A mixed DNS answer should not
/// prompt when it has a public route. Never grant a second address space
/// just because the user granted the first one.
///
/// A question about an address where nobody serves would be one for nothing:
/// it fails first, as any connection to it.
fn permitted_targets(host: &str, mut ordered: Vec<SocketAddr>, check: Option<&Check>) -> io::Result<Vec<SocketAddr>> {
    let Some(check) = check else { return Ok(ordered) };
    ordered.retain(|a| check.matches(a.ip()));
    let first = ordered.first().ok_or_else(local_refusal)?.ip();
    let quiet = check.clone().quiet();
    if !ordered.iter().any(|a| quiet.allows(a.ip())) {
        let near: Vec<_> = ordered.iter().copied().filter(|a| AddressSpace::of(a.ip()) == AddressSpace::of(first)).collect();
        if check.asks_about(first) && !somebody_serves(host, &near, check) {
            return Err(io::Error::new(io::ErrorKind::ConnectionRefused, Refused(crate::local_network::NOBODY.into())));
        }
        if !check.allows(first) { return Err(local_refusal()); }
    }
    ordered.retain(|a| quiet.allows(a.ip()));
    if ordered.is_empty() { return Err(local_refusal()); }
    Ok(ordered)
}

/// How long the address of a question may take to accept a connection.
const PROBE_LIMIT: Duration = Duration::from_millis(1500);

/// Does somebody accept connections at one of `addrs` (of one host, checked,
/// and all of one address space)? Nothing is sent, and the connection closes
/// at once: the request makes its own if the user allows it. No means refused,
/// too late, or no turn for this page: they are told apart by nobody.
pub(crate) fn somebody_serves(host: &str, addrs: &[SocketAddr], check: &Check) -> bool {
    let addrs = &addrs[..addrs.len().min(MAX_ADDRESSES)];
    let Some(turn) = addrs.first().and_then(|first| check.probe(*first)) else { return false };
    // (The user answered another request while this one waited.)
    if !check.asks_about(addrs[0].ip()) { return true; }
    let page = check.clone();
    let found = race(addrs, attempts(), host, ATTEMPT_DELAY, PROBE_LIMIT, PROBE_LIMIT, move |addr, limit| {
        if page.gone() { return Err(io::ErrorKind::ConnectionAborted.into()); }
        let made = TcpStream::connect_timeout(&addr, limit)?;
        // A free port of this device may be given to the connection itself.
        if made.local_addr()? == made.peer_addr()? { return Err(io::ErrorKind::ConnectionRefused.into()); }
        Ok(())
    });
    drop(turn);
    found.is_ok()
}

/// The same for a stored answer that came from `peer`: would the user be asked
/// about it with nobody there?
pub(crate) fn asks_for_nobody(url: &crate::Url, peer: Peer, check: &Check) -> bool {
    let Peer::Address(ip) = peer else { return false };
    let port = url.port.or(url.default_port()).unwrap_or(80);
    check.asks_about(peer) && !somebody_serves(&url.host, &[SocketAddr::new(ip, port)], check)
}

/// [`tcp_connect`], only to addresses `access` allows. The check is made on
/// the very address passed to `connect`, so neither DNS rebinding nor an
/// unusual spelling of the host can get past it.
fn tcp_connect_with(state: &State, host: &str, port: u16, timeout: Duration, access: Option<&AccessPolicy>, check: Option<&Check>) -> io::Result<TcpStream> {
    // Here, on the caller's thread: the threads of the race only connect.
    check_direct_network()?;
    let ordered = attempt_order(host, resolve_in(state, host, port)?, access)?;
    let mut ordered = permitted_targets(host, ordered, check)?;
    ordered.truncate(MAX_ADDRESSES);
    let per_try = if ordered.len() > 1 { timeout.min(Duration::from_secs(4)).max(Duration::from_millis(500)) } else { timeout };
    let verify = check.cloned().map(Check::quiet);
    let connected = race(&ordered, attempts(), host, ATTEMPT_DELAY, per_try, timeout.max(per_try), move |addr, limit| {
        if verify.as_ref().is_some_and(|c| !c.allows(addr.ip())) {
            return Err(local_refusal());
        }
        TcpStream::connect_timeout(&addr, limit)
    });
    match connected {
        Ok(s) => {
            let _ = s.set_nodelay(true);
            if let Some(won) = s.peer_addr().ok().filter(|won| ordered[0] != *won) {
                prefer_address(state, host, port, won);
            }
            Ok(s)
        }
        Err(e) => {
            forget_dns(state, host, port);
            Err(e)
        }
    }
}

/// The addresses to try: those `access` allows, the two families taking turns,
/// the one the resolver put first leading.
fn attempt_order(host: &str, mut addrs: Vec<SocketAddr>, access: Option<&AccessPolicy>) -> io::Result<Vec<SocketAddr>> {
    if let Some(access) = access {
        addrs.retain(|a| access.check_addr(*a));
        if addrs.is_empty() {
            return Err(refused(host));
        }
    }
    let (v6, v4): (Vec<SocketAddr>, Vec<SocketAddr>) = addrs.iter().partition(|a| a.is_ipv6());
    let mut ordered = Vec::with_capacity(addrs.len());
    let first_v6 = addrs.first().map(|a| a.is_ipv6()).unwrap_or(false);
    let (a, b) = if first_v6 { (v6, v4) } else { (v4, v6) };
    for i in 0..a.len().max(b.len()) {
        if let Some(x) = a.get(i) {
            ordered.push(*x);
        }
        if let Some(x) = b.get(i) {
            ordered.push(*x);
        }
    }
    Ok(ordered)
}

/// How long an attempt runs alone before the next one starts (RFC 8305).
const ATTEMPT_DELAY: Duration = Duration::from_millis(250);

/// The addresses of a host that one connection tries, and how many of them at
/// the same time.
const MAX_ADDRESSES: usize = 8;
const MAX_AT_ONCE: usize = 3;

/// The attempts under way in this process, those that lost included until they
/// end: six connections to a host with all of theirs, and as many hosts as a
/// page has on a network where the first address never answers.
const MAX_ATTEMPTS: usize = 192;
const MAX_ATTEMPTS_PER_HOST: usize = 18;

#[derive(Default)]
struct Attempts(Mutex<(usize, HashMap<String, usize>)>);

fn attempts() -> &'static Arc<Attempts> {
    static ATTEMPTS: OnceLock<Arc<Attempts>> = OnceLock::new();
    ATTEMPTS.get_or_init(Arc::default)
}

/// One of the [`Attempts`], until it is dropped.
struct Attempt(Arc<Attempts>, String);

impl Attempts {
    fn claim(self: &Arc<Attempts>, host: &str) -> Option<Attempt> {
        let host = host.to_ascii_lowercase();
        let mut under_way = self.0.lock().unwrap();
        let (all, hosts) = &mut *under_way;
        if *all >= MAX_ATTEMPTS || hosts.get(&host).is_some_and(|n| *n >= MAX_ATTEMPTS_PER_HOST) {
            return None;
        }
        *all += 1;
        *hosts.entry(host.clone()).or_default() += 1;
        Some(Attempt(self.clone(), host))
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let mut under_way = self.0 .0.lock().unwrap();
        let (all, hosts) = &mut *under_way;
        *all -= 1;
        if let Some(n) = hosts.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                hosts.remove(&self.1);
            }
        }
    }
}

/// `connect` to `addrs` as RFC 8305 says: in order, the next one `delay` after
/// the last or as soon as one fails, the first success winning. No attempt
/// gets more than `per_try` nor runs past `limit` from now. One that loses
/// ends by its own timeout and what it opened is dropped. The error is that of
/// the last failure.
///
/// No more than [`MAX_AT_ONCE`] run together, each one of `attempts`. With none
/// to be had the next waits, or, if nothing of this race runs, is made on this
/// thread: the addresses are then tried in turn.
fn race<T: Send + 'static>(
    addrs: &[SocketAddr],
    attempts: &Arc<Attempts>,
    host: &str,
    delay: Duration,
    per_try: Duration,
    limit: Duration,
    connect: impl Fn(SocketAddr, Duration) -> io::Result<T> + Send + Sync + 'static,
) -> io::Result<T> {
    if let [only] = addrs {
        return connect(*only, per_try);
    }
    let connect = Arc::new(connect);
    let (tx, rx) = mpsc::channel();
    let deadline = Instant::now() + limit;
    let mut waiting = addrs.iter().copied().peekable();
    let mut running = 0usize;
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let slot = if running < MAX_AT_ONCE && waiting.peek().is_some() { attempts.claim(host) } else { None };
        if let Some(addr) = waiting.next_if(|_| !left.is_zero() && (slot.is_some() || running == 0)) {
            let timeout = per_try.min(left);
            let started = slot.is_some_and(|slot| {
                let (tx, attempt) = (tx.clone(), connect.clone());
                std::thread::Builder::new().name("rabbithole-connect".into()).spawn(move || {
                    let result = attempt(addr, timeout);
                    drop(slot);
                    // Nobody listens once another attempt won: the socket closes here.
                    let _ = tx.send(result);
                }).is_ok()
            });
            if started {
                running += 1;
            } else {
                match connect(addr, timeout) {
                    Ok(won) => return Ok(won),
                    Err(e) => {
                        last = e;
                        continue;
                    }
                }
            }
        }
        if running == 0 {
            return Err(last);
        }
        // With all started, or as many as may run, there is only the end of
        // one to wait for (each attempt is bounded by the limit; the margin
        // lets its own error arrive).
        let wait = if waiting.peek().is_some() && running < MAX_AT_ONCE && !left.is_zero() { delay } else { left + Duration::from_millis(100) };
        match rx.recv_timeout(wait) {
            Ok(Ok(won)) => return Ok(won),
            Ok(Err(e)) => {
                running -= 1;
                last = e;
            }
            Err(_) if Instant::now() >= deadline => return Err(io::Error::new(io::ErrorKind::TimedOut, "connection timed out")),
            Err(_) => {}
        }
    }
}

// ---------------------------------------------------------------- proxy

/// An HTTP proxy from `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Proxy {
    pub host: String,
    pub port: u16,
    /// `Proxy-Authorization` value for `user:pass@` proxies.
    pub auth: Option<String>,
}

fn env_any(names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| std::env::var(n).ok()).filter(|v| !v.trim().is_empty())
}

/// The proxy to use for `scheme://host`, honouring `NO_PROXY`.
pub fn proxy_for(scheme: &str, host: &str) -> Option<Proxy> {
    let raw = if scheme == "https" || scheme == "wss" {
        env_any(&["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"])
    } else {
        env_any(&["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"])
    }?;
    if let Some(no) = env_any(&["NO_PROXY", "no_proxy"]) {
        let h = host.to_ascii_lowercase();
        for pat in no.split(',').map(|p| p.trim().trim_start_matches('*').to_ascii_lowercase()) {
            if pat.is_empty() {
                continue;
            }
            if pat == "*" {
                return None;
            }
            let p = pat.trim_start_matches('.');
            if h == p || h.ends_with(&format!(".{p}")) {
                return None;
            }
        }
    }
    if crate::cookies::is_loopback_host(host) || is_test_host(host) {
        return None;
    }
    let rest = raw.trim();
    let rest = match rest.split_once("://") {
        Some((s, r)) if s.eq_ignore_ascii_case("http") => r,
        Some(_) => return None, // only HTTP proxies (no SOCKS)
        None => rest,
    };
    let rest = rest.trim_end_matches('/');
    let (auth, hostport) = match rest.rsplit_once('@') {
        Some((a, h)) => (Some(format!("Basic {}", base64_encode(crate::url::percent_decode(a).as_bytes()))), h),
        None => (None, rest),
    };
    let (h, p) = match hostport.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => (h.to_string(), p.parse().ok()?),
        _ => (hostport.to_string(), 80),
    };
    Some(Proxy { host: h, port: p, auth })
}

/// Standard base64 with padding.
pub fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Forget the default profile's proxy credentials.
pub fn forget_proxy_logins() {
    shared_state().proxy_logins.clear();
}

impl Proxy {
    /// A proxy as the store of passwords names it.
    pub(crate) fn url(&self) -> Option<crate::Url> {
        crate::Url::parse_absolute(&format!("http://{}:{}/", self.host, self.port))
    }
}

/// The `Proxy-Authorization` value for a request to `proxy`.
pub(crate) fn proxy_authorization(state: &State, proxy: &Proxy, method: &str, target: &str) -> Option<String> {
    proxy.url().and_then(|url| state.proxy_logins.ahead("", &url, method, target)).map(|sent| sent.header).or_else(|| proxy.auth.clone())
}

/// A proxy that asks for a user name and password before it opens a tunnel.
#[derive(Debug)]
struct ProxyChallenge(Vec<(String, String)>);

impl std::fmt::Display for ProxyChallenge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(PROXY_ASKS)
    }
}

impl std::error::Error for ProxyChallenge {}

/// The error of a request a proxy did not let through.
pub(crate) const PROXY_ASKS: &str = "the proxy asks for a user name and password";

/// The response headers of the proxy, when `e` is its question.
pub(crate) fn proxy_challenge(e: &io::Error) -> Option<Vec<(String, String)>> {
    e.get_ref().and_then(|inner| inner.downcast_ref::<ProxyChallenge>()).map(|c| c.0.clone())
}

/// Open a CONNECT tunnel through `proxy` to `host:port`.
fn connect_tunnel(state: &State, proxy: &Proxy, host: &str, port: u16, timeout: Duration, target: Option<(&Check, Peer)>) -> io::Result<TcpStream> {
    crate::h1::check_request_line("", host)?;
    let mut s = tcp_connect_with(state, &proxy.host, proxy.port, timeout, None, None)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    let mut req = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n");
    if let Some(a) = proxy_authorization(state, proxy, "CONNECT", &format!("{host}:{port}")) {
        req.push_str(&format!("Proxy-Authorization: {a}\r\n"));
    }
    req.push_str("\r\n");
    if target.is_some_and(|(c, peer)| !c.clone().quiet().allows(peer)) {
        return Err(local_refusal());
    }
    s.write_all(req.as_bytes())?;
    // Read the response head byte by byte (it is tiny) so no tunnelled
    // bytes are consumed.
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if s.read(&mut b)? == 0 || head.len() > 16 * 1024 {
            return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "proxy closed the CONNECT tunnel"));
        }
        head.push(b[0]);
    }
    let line = String::from_utf8_lossy(&head);
    let code = line.split_whitespace().nth(1).and_then(|c| c.parse::<u16>().ok()).unwrap_or(0);
    if code == 407 {
        let headers = line.lines().skip(1).filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
        return Err(io::Error::new(io::ErrorKind::ConnectionRefused, ProxyChallenge(headers)));
    }
    if !(200..300).contains(&code) {
        return Err(io::Error::new(io::ErrorKind::ConnectionRefused, format!("proxy CONNECT failed: {}", line.lines().next().unwrap_or(""))));
    }
    Ok(s)
}

// --------------------------------------------------------------- stream

/// A TLS connection over a socket: the sans-IO [`Core`] plus the socket
/// it is pumped through.
pub struct TlsStream {
    core: Core,
    sock: TcpStream,
    plain: Vec<u8>,
    pos: usize,
    out: Vec<u8>,
}

impl TlsStream {
    /// Decrypted bytes waiting to be read (the socket no longer shows them).
    pub(crate) fn has_pending(&self) -> bool {
        self.pos < self.plain.len() || self.core.has_plain()
    }

    /// Write the ciphertext the TLS engine has queued.
    fn flush_out(&mut self) -> io::Result<()> {
        self.out.clear();
        self.core.take_out(&mut self.out);
        if self.out.is_empty() {
            Ok(())
        } else {
            self.sock.write_all(&self.out)
        }
    }
}

/// A connected byte stream (plain TCP or TLS).
pub enum Stream {
    Plain(TcpStream),
    Tls(Box<TlsStream>),
}

impl Stream {
    pub fn tcp(&self) -> &TcpStream {
        match self {
            Stream::Plain(s) => s,
            Stream::Tls(t) => &t.sock,
        }
    }

    pub fn set_timeouts(&self, read: Option<Duration>, write: Option<Duration>) {
        let _ = self.tcp().set_read_timeout(read);
        let _ = self.tcp().set_write_timeout(write);
    }

    /// Split into independently usable read and write halves.
    pub fn split(self) -> io::Result<(ReadHalf, WriteHalf)> {
        match self {
            Stream::Plain(s) => {
                let r = s.try_clone()?;
                let shared = Arc::new(SplitShared { tls: None, control: s.try_clone()?, wsock: Mutex::new(s) });
                Ok((ReadHalf { shared: shared.clone(), sock: r, plain: Vec::new(), pos: 0, eof: false }, WriteHalf { shared }))
            }
            Stream::Tls(t) => {
                let TlsStream { core, sock, plain, pos, .. } = *t;
                let r = sock.try_clone()?;
                let shared = Arc::new(SplitShared { tls: Some(Mutex::new(core)), control: sock.try_clone()?, wsock: Mutex::new(sock) });
                Ok((ReadHalf { shared: shared.clone(), sock: r, plain, pos, eof: false }, WriteHalf { shared }))
            }
        }
    }
}

/// Read from a socket, retrying when a signal interrupts a timed read.
fn read_retry(sock: &mut TcpStream, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match sock.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            r => break r,
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => read_retry(s, buf),
            Stream::Tls(t) => loop {
                if t.pos < t.plain.len() {
                    let n = buf.len().min(t.plain.len() - t.pos);
                    buf[..n].copy_from_slice(&t.plain[t.pos..t.pos + n]);
                    t.pos += n;
                    return Ok(n);
                }
                t.plain.clear();
                t.pos = 0;
                let t = &mut **t;
                t.core.take_plain(&mut t.plain);
                if !t.plain.is_empty() {
                    continue;
                }
                // Servers often close without close_notify; that is EOF too.
                if t.core.peer_closed() {
                    return Ok(0);
                }
                let mut raw = [0u8; 16 * 1024];
                let n = read_retry(&mut t.sock, &mut raw)?;
                t.core.feed(&raw[..n], n == 0)?;
                t.flush_out()?;
            },
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(t) => {
                t.core.write_plain(buf)?;
                t.flush_out()?;
                Ok(buf.len())
            }
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(t) => t.flush_out(),
        }
    }
}

/// Result of `connect`.
pub struct Connected {
    /// The target, never the forwarding proxy's address.
    pub(crate) peer: Option<Peer>,
    pub stream: Stream,
    /// The server selected `h2` via ALPN.
    pub h2: bool,
    /// Requests go to an HTTP proxy in absolute form (plain http via proxy).
    pub via_proxy: bool,
}

/// Refuse a proxied request whose target is local. The proxy resolves names
/// itself, so this is best effort for them: a name is refused when any of its
/// addresses known here is local, and left to the proxy when it does not
/// resolve here.
fn check_proxy_target(state: &State, access: &AccessPolicy, host: &str, port: u16) -> io::Result<()> {
    match resolve_in(state, host, port) {
        Ok(addrs) if !addrs.iter().all(|a| access.check_addr(*a)) => Err(refused(host)),
        _ => Ok(()),
    }
}

/// Connect to `scheme://host:port`: TCP (possibly via a proxy), then TLS
/// for https/wss with the given ALPN offer.
pub fn connect(scheme: &str, host: &str, port: u16, alpn: Alpn, timeout: Duration) -> io::Result<Connected> {
    connect_with(scheme, host, port, alpn, timeout, None)
}

/// [`connect`] under an [`AccessPolicy`]. A proxy from the environment was
/// chosen by the operator, so its own address is not checked; the target is
/// (see `check_proxy_target`).
pub fn connect_with(scheme: &str, host: &str, port: u16, alpn: Alpn, timeout: Duration, access: Option<&AccessPolicy>) -> io::Result<Connected> {
    connect_in(shared_state(), scheme, host, port, alpn, timeout, access, None)
}

pub(crate) fn connect_in(state: &State, scheme: &str, host: &str, port: u16, alpn: Alpn, timeout: Duration, access: Option<&AccessPolicy>, check: Option<&Check>) -> io::Result<Connected> {
    check_direct_network()?;
    let secure = scheme == "https" || scheme == "wss";
    let proxy = proxy_for(scheme, host);
    if let (Some(_), Some(access)) = (&proxy, access) {
        check_proxy_target(state, access, host, port)?;
    }
    let (tcp, via_proxy, peer) = match &proxy {
        Some(p) => {
            // The name goes to the proxy unresolved (see `Peer`).
            let peer = Peer::behind_proxy(host);
            if check.is_some_and(|c| !c.allows(peer)) {
                return Err(local_refusal());
            }
            if secure {
                (connect_tunnel(state, p, host, port, timeout, check.map(|c| (c, peer)))?, false, peer)
            } else {
                (tcp_connect_with(state, &p.host, p.port, timeout, None, None)?, true, peer)
            }
        }
        None => {
            let tcp = tcp_connect_with(state, host, port, timeout, access, check)?;
            let peer = Peer::from(tcp.peer_addr()?.ip());
            if check.is_some_and(|c| !c.clone().quiet().allows(peer)) {
                return Err(local_refusal());
            }
            (tcp, false, peer)
        }
    };
    let peer = Some(peer);
    tcp.set_read_timeout(Some(timeout))?;
    tcp.set_write_timeout(Some(timeout))?;
    if !secure {
        return Ok(Connected { peer, stream: Stream::Plain(tcp), h2: false, via_proxy });
    }
    let name = host.trim_start_matches('[').trim_end_matches(']');
    let mut core = Core::new(&tls_config(state, host, tcp.peer_addr()?, alpn), name)?;
    let mut tcp = tcp;
    let mut out = Vec::new();
    let hs = |e: io::Error| io::Error::new(e.kind(), format!("TLS handshake with {host}: {e}"));
    loop {
        out.clear();
        core.take_out(&mut out);
        if !out.is_empty() {
            tcp.write_all(&out).map_err(hs)?;
        }
        if !core.is_handshaking() {
            break;
        }
        let mut raw = [0u8; 16 * 1024];
        let n = read_retry(&mut tcp, &mut raw).map_err(hs)?;
        if n == 0 {
            return Err(hs(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed during the TLS handshake")));
        }
        core.feed(&raw[..n], false).map_err(hs)?;
    }
    let h2 = core.is_h2();
    Ok(Connected { peer, stream: Stream::Tls(Box::new(TlsStream { core, sock: tcp, plain: Vec::new(), pos: 0, out })), h2, via_proxy })
}

// ---------------------------------------------------------------- split

struct SplitShared {
    tls: Option<Mutex<Core>>,
    /// Socket used for writing; its lock also orders TLS records.
    wsock: Mutex<TcpStream>,
    /// The same socket, for what does not wait for a writer.
    control: TcpStream,
}

impl SplitShared {
    /// Encrypt (if TLS) and send `data`. Lock order: socket, then TLS.
    fn send(&self, data: &[u8]) -> io::Result<()> {
        self.send_on(&mut self.wsock.lock().unwrap(), data)
    }

    fn send_on(&self, sock: &mut TcpStream, data: &[u8]) -> io::Result<()> {
        match &self.tls {
            None => sock.write_all(data),
            Some(tls) => {
                let mut out = Vec::with_capacity(data.len() + 64);
                {
                    let mut core = tls.lock().unwrap();
                    if !data.is_empty() {
                        core.write_plain(data)?;
                    }
                    core.take_out(&mut out);
                }
                sock.write_all(&out)
            }
        }
    }
}

/// Reading side of a split stream.
pub struct ReadHalf {
    shared: Arc<SplitShared>,
    sock: TcpStream,
    plain: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl ReadHalf {
    pub fn set_read_timeout(&self, t: Option<Duration>) {
        let _ = self.sock.set_read_timeout(t);
    }
}

impl Read for ReadHalf {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.pos < self.plain.len() {
                let n = buf.len().min(self.plain.len() - self.pos);
                buf[..n].copy_from_slice(&self.plain[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            if self.eof {
                return Ok(0);
            }
            self.plain.clear();
            self.pos = 0;
            let mut raw = [0u8; 32 * 1024];
            // A signal (e.g. a profiler's timer) interrupts timed reads even
            // with SA_RESTART: retry them.
            let n = loop {
                match self.sock.read(&mut raw) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    r => break r?,
                }
            };
            let Some(tls) = &self.shared.tls else {
                if n == 0 {
                    self.eof = true;
                    return Ok(0);
                }
                self.plain.extend_from_slice(&raw[..n]);
                continue;
            };
            let mut needs_write = false;
            {
                let mut core = tls.lock().unwrap();
                core.feed(&raw[..n], n == 0)?;
                core.take_plain(&mut self.plain);
                if core.peer_closed() {
                    self.eof = true;
                }
                needs_write = needs_write || core.wants_write();
            }
            if needs_write {
                // e.g. a TLS 1.3 KeyUpdate response.
                self.shared.send(&[])?;
            }
            if n == 0 {
                self.eof = true;
            }
        }
    }
}

/// Writing side of a split stream; cloneable and usable from any thread.
#[derive(Clone)]
pub struct WriteHalf {
    shared: Arc<SplitShared>,
}

impl WriteHalf {
    /// Write all of `data` atomically with respect to other writers.
    pub fn send(&self, data: &[u8]) -> io::Result<()> {
        self.shared.send(data)
    }

    /// The last words on a connection about to be shut down: sent if the
    /// other writers and the socket leave room for them within `LAST_WAIT`.
    pub fn send_last(&self, data: &[u8]) -> io::Result<()> {
        const LAST_WAIT: Duration = Duration::from_millis(100);
        self.set_write_timeout(Some(LAST_WAIT));
        let end = Instant::now() + LAST_WAIT;
        loop {
            if let Ok(mut sock) = self.shared.wsock.try_lock() {
                return self.shared.send_on(&mut sock, data);
            }
            if Instant::now() >= end {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Shut down both directions of the socket (wakes a blocked reader or
    /// writer).
    pub fn shutdown(&self) {
        let _ = self.shared.control.shutdown(std::net::Shutdown::Both);
    }

    pub fn set_write_timeout(&self, t: Option<Duration>) {
        let _ = self.shared.control.set_write_timeout(t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_permission_filters_each_racing_address_before_dial() {
        use crate::local_network::LocalNetwork;
        use crate::{Initiator, Url};
        let page = Url::parse_absolute("https://page.test/").unwrap();
        let authority = LocalNetwork::default();
        authority.delivered(&page, Some("192.0.2.3".parse().unwrap()), true, true);
        let check = authority.request(&Initiator::of(&page), false, None);
        let public = "192.0.2.8:443".parse().unwrap();
        let local = "10.0.0.1:443".parse().unwrap();
        let device = "[::ffff:127.0.0.1]:443".parse().unwrap();
        assert_eq!(permitted_targets("h", vec![local, public, device], Some(&check)).unwrap(), vec![public]);
        let error = permitted_targets("h", vec![device, local], Some(&check)).unwrap_err();
        assert_eq!(refusal(&error).as_deref(), Some(crate::local_network::DENIED));
        let user = authority.request(&Initiator::Browser, true, None).expecting(Some(AddressSpace::Local));
        assert_eq!(permitted_targets("h", vec![device, public, local], Some(&user)).unwrap(), vec![local]);
        assert!(permitted_targets("h", vec![public], Some(&user)).is_err());
    }

    #[test]
    fn fixture_authorities_require_a_loopback_name_and_peer() {
        let local = "[::1]:8443".parse().unwrap();
        let remote = "192.0.2.3:8443".parse().unwrap();
        assert!(local_tls_endpoint("one.two.localhost.", local));
        assert!(local_tls_endpoint("127.0.0.1", local));
        assert!(!local_tls_endpoint("one.localhost.example", local));
        assert!(!local_tls_endpoint("localhost", remote));
        assert!(install_loopback_ca(b"invalid PEM").is_err());
        assert!(!local_tls_endpoint("web-platform.test", local));
        install_test_hosts(&["web-platform.test", "not-web-platform.test."]).unwrap();
        assert!(local_tls_endpoint("www1.WEB-platform.test.", local));
        assert!(local_tls_endpoint("not-web-platform.test", local));
        assert!(!local_tls_endpoint("web-platform.test", remote));
        assert!(!is_test_host("evil-web-platform.test"));
        assert!(!is_test_host("web-platform.test.example"));
        let addrs = resolve("xn--lve-6lad.web-platform.test", 8443).unwrap();
        assert_eq!(addrs, vec![SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), 8443)]);
    }

    #[test]
    fn b64() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"user:pass"), "dXNlcjpwYXNz");
    }

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn families_take_turns_and_a_refused_address_is_never_tried() {
        let [a, b, c, d] = ["[2001:db8::1]:80", "[2001:db8::2]:80", "192.0.2.1:80", "192.0.2.2:80"].map(addr);
        assert_eq!(attempt_order("h", vec![a, b, c, d], None).unwrap(), [a, c, b, d]);
        assert_eq!(attempt_order("h", vec![c, d, a], None).unwrap(), [c, a, d]);
        let public = addr("127.0.0.1:8001");
        let policy = AccessPolicy::new(false, false, Vec::new()).with_test_public(vec![public]);
        let found = vec![addr("10.0.0.1:80"), public, addr("[::1]:80")];
        assert_eq!(attempt_order("h", found, Some(&policy)).unwrap(), [public]);
        let e = attempt_order("h", vec![addr("10.0.0.1:80")], Some(&policy)).unwrap_err();
        assert!(refusal(&e).is_some(), "{e}");
    }

    #[test]
    fn a_hanging_address_is_passed_after_the_delay_not_after_its_timeout() {
        let (hanging, good) = (addr("192.0.2.1:80"), addr("192.0.2.2:80"));
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let started = Instant::now();
        // A sequential connect would sit on the first until `held` gave up and
        // only then start the second, so the release below would find nobody.
        let won = race(&[hanging, good], &Arc::default(), "h", ATTEMPT_DELAY, Duration::from_secs(20), Duration::from_secs(20), move |a, _| {
            if a == hanging {
                let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(20));
                return Err(io::Error::new(io::ErrorKind::TimedOut, "hung"));
            }
            Ok(a)
        });
        assert_eq!(won.unwrap(), good);
        assert!(started.elapsed() >= ATTEMPT_DELAY);
        assert!(started.elapsed() < Duration::from_secs(10));
        release.send(()).expect("the first attempt is still waiting");
    }

    #[test]
    fn a_failure_starts_the_next_address_at_once() {
        let addrs = ["192.0.2.1:80", "192.0.2.2:80", "192.0.2.3:80"].map(addr);
        let tried = Arc::new(Mutex::new(Vec::new()));
        let seen = tried.clone();
        let started = Instant::now();
        // With a delay this long only the failures can start the others.
        let long = Duration::from_secs(20);
        let e = race::<()>(&addrs, &Arc::default(), "h", long, long, long, move |a, _| {
            seen.lock().unwrap().push(a);
            Err(io::Error::new(io::ErrorKind::ConnectionRefused, format!("refused {a}")))
        })
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(*tried.lock().unwrap(), addrs);
        assert_eq!(e.to_string(), "refused 192.0.2.3:80");
    }

    #[test]
    fn the_race_ends_with_its_time() {
        let addrs = ["192.0.2.1:80", "192.0.2.2:80", "192.0.2.3:80"].map(addr);
        let given = Arc::new(Mutex::new(Vec::new()));
        let seen = given.clone();
        let limit = Duration::from_millis(600);
        let started = Instant::now();
        let e = race::<()>(&addrs, &Arc::default(), "h", ATTEMPT_DELAY, limit, limit, move |_, timeout| {
            seen.lock().unwrap().push(timeout);
            std::thread::sleep(timeout);
            Err(io::Error::new(io::ErrorKind::TimedOut, "connection timed out"))
        })
        .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        // In turn they would take three times as long.
        assert!(started.elapsed() < limit * 2);
        // The later ones were given only what was left.
        let given = given.lock().unwrap();
        assert!(given.iter().all(|t| *t <= limit) && given[1..].iter().all(|t| *t < limit), "{given:?}");
    }

    /// However many addresses hang, few are tried together, and one that
    /// works is reached once a place is free.
    #[test]
    fn few_attempts_of_a_connection_run_together() {
        let addrs: Vec<SocketAddr> = (1..=5).map(|n| addr(&format!("192.0.2.{n}:80"))).collect();
        let good = addrs[4];
        let (running, most) = (Arc::new(Mutex::new(0usize)), Arc::new(Mutex::new(0usize)));
        let (now, top) = (running.clone(), most.clone());
        let (step, long) = (Duration::from_millis(5), Duration::from_secs(20));
        let won = race(&addrs, &Arc::default(), "h", step, Duration::from_millis(500), long, move |a, timeout| {
            {
                let mut n = now.lock().unwrap();
                *n += 1;
                let mut top = top.lock().unwrap();
                *top = (*top).max(*n);
            }
            if a != good {
                std::thread::sleep(timeout);
            }
            *now.lock().unwrap() -= 1;
            if a == good { Ok(a) } else { Err(io::Error::new(io::ErrorKind::TimedOut, "hung")) }
        });
        assert_eq!(won.unwrap(), good);
        assert_eq!(*most.lock().unwrap(), MAX_AT_ONCE);
    }

    #[test]
    fn attempts_are_limited_per_host_and_in_all() {
        let attempts: Arc<Attempts> = Arc::default();
        let mut held: Vec<Attempt> = (0..MAX_ATTEMPTS_PER_HOST).map(|_| attempts.claim("a.test").unwrap()).collect();
        assert!(attempts.claim("A.test").is_none(), "the host has all of its own");
        // Its next connection tries the addresses in turn, on its own thread.
        let addrs = ["192.0.2.1:80", "192.0.2.2:80"].map(addr);
        let long = Duration::from_secs(20);
        let me = std::thread::current().id();
        let won = race(&addrs, &attempts, "a.test", long, long, long, move |a, _| {
            assert_eq!(std::thread::current().id(), me);
            if a == addrs[0] { Err(io::Error::new(io::ErrorKind::ConnectionRefused, "refused")) } else { Ok(a) }
        });
        assert_eq!(won.unwrap(), addrs[1]);
        while let Some(attempt) = attempts.claim(&format!("h{}.test", held.len())) {
            held.push(attempt);
        }
        assert_eq!(held.len(), MAX_ATTEMPTS);
        held.clear();
        assert!(attempts.claim("a.test").is_some());
        let left = attempts.0.lock().unwrap();
        assert!(left.0 == 0 && left.1.is_empty());
    }

    #[test]
    fn private_transports_keep_names_tickets_and_logins_with_the_pool() {
        let normal = crate::NetContext::shared();
        let private = crate::Fetcher::isolated();
        let next = crate::Fetcher::isolated();
        let state = &private.net.client.transport;
        let other = &next.net.client.transport;
        assert!(Arc::ptr_eq(&normal.client.transport, shared_state()));
        assert!(Arc::ptr_eq(state, &private.clone().net.client.transport));
        assert!(!Arc::ptr_eq(state, shared_state()));
        assert!(!std::ptr::eq(&state.proxy_logins, &other.proxy_logins));
        let peer = addr("192.0.2.1:443");
        let key = ("one.test".to_string(), 443);
        state.dns.lock().unwrap().insert(key.clone(), (vec![peer], Instant::now()));
        assert!(!other.dns.lock().unwrap().contains_key(&key));
        let config = |s: &State| tls_config(s, "one.test", peer, Alpn::H2OrHttp1);
        assert!(Arc::ptr_eq(&config(state), &config(state)));
        assert!(!Arc::ptr_eq(&config(state), &config(other)));
    }

    #[test]
    fn the_address_that_answered_leads_the_next_time() {
        let [a, b, c] = ["[2001:db8::1]:80", "192.0.2.1:80", "192.0.2.2:80"].map(addr);
        shared_state().dns.lock().unwrap().insert(("answered.test".into(), 80), (vec![a, b, c], Instant::now()));
        prefer_address(shared_state(), "Answered.test.", 80, c);
        assert_eq!(resolve("answered.test", 80).unwrap(), [c, a, b]);
        prefer_address(shared_state(), "answered.test", 80, addr("192.0.2.9:80"));
        assert_eq!(attempt_order("h", resolve("answered.test", 80).unwrap(), None).unwrap(), [c, a, b]);
    }

    #[test]
    fn split_plain_roundtrip() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 5];
            s.read_exact(&mut b).unwrap();
            s.write_all(&b).unwrap();
        });
        let c = connect("http", "127.0.0.1", port, Alpn::Http1, Duration::from_secs(5)).unwrap();
        let (mut r, w) = c.stream.split().unwrap();
        w.send(b"hello").unwrap();
        let mut b = [0u8; 5];
        r.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"hello");
        t.join().unwrap();
    }

    #[test]
    fn a_connection_shuts_down_while_a_writer_holds_it() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let c = connect("http", "127.0.0.1", l.local_addr().unwrap().port(), Alpn::Http1, Duration::from_secs(5)).unwrap();
        let (mut r, w) = c.stream.split().unwrap();
        let (done_tx, done) = std::sync::mpsc::channel();
        let other = w.clone();
        let writer = w.shared.wsock.lock().unwrap();
        let t = std::thread::spawn(move || {
            other.shutdown();
            let _ = done_tx.send(());
        });
        let in_time = done.recv_timeout(Duration::from_secs(5));
        drop(writer);
        t.join().unwrap();
        in_time.expect("shut down without the writer");
        assert_eq!(r.read(&mut [0; 1]).unwrap(), 0);
    }
}
