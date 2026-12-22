//! Connections: DNS (with a small cache), TCP connect, TLS (see [`crate::tls`]) with
//! ALPN, HTTP proxies from the environment, and a thread-safe split of a
//! TLS stream into independent read/write halves (for HTTP/2 and
//! WebSocket, where one thread reads while others write).

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::access::AccessPolicy;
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
static LOOPBACK_TLS: OnceLock<TlsConfigs> = OnceLock::new();

/// Install the certificate authority for a local test server. Its chain,
/// validity interval and server name are verified as usual.
pub fn install_loopback_ca(pem: &[u8]) -> io::Result<()> {
    use rustls::pki_types::{pem::PemObject, CertificateDer};
    let cert = CertificateDer::from_pem_slice(pem).map_err(io::Error::other)?;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert).map_err(io::Error::other)?;
    LOOPBACK_TLS.set(make_configs(roots)).map_err(|_| io::Error::new(io::ErrorKind::AlreadyExists, "loopback authority already configured"))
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

fn tls_config(host: &str, peer: SocketAddr, alpn: Alpn) -> Arc<Config> {
    static PUBLIC_TLS: OnceLock<TlsConfigs> = OnceLock::new();
    let local = LOOPBACK_TLS.get().filter(|_| local_tls_endpoint(host, peer));
    let (both, h1) = local.unwrap_or_else(|| PUBLIC_TLS.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        make_configs(roots)
    }));
    match alpn {
        Alpn::H2OrHttp1 => both.clone(),
        Alpn::Http1 => h1.clone(),
    }
}

// ------------------------------------------------------------------ DNS

fn dns_cache() -> &'static Mutex<HashMap<(String, u16), (Vec<SocketAddr>, Instant)>> {
    static C: OnceLock<Mutex<HashMap<(String, u16), (Vec<SocketAddr>, Instant)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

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
    if let Some((addrs, t)) = dns_cache().lock().unwrap().get(&key) {
        if t.elapsed() < DNS_TTL {
            return Ok(addrs.clone());
        }
    }
    let addrs: Vec<SocketAddr> = (host_clean, port).to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("no addresses for {host}")));
    }
    dns_cache().lock().unwrap().insert(key, (addrs.clone(), Instant::now()));
    Ok(addrs)
}

fn forget_dns(host: &str, port: u16) {
    dns_cache().lock().unwrap().remove(&(host.to_ascii_lowercase(), port));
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

/// Open a TCP connection, trying each address in turn (IPv4 and IPv6
/// interleaved, so a broken family does not cost the whole timeout).
pub fn tcp_connect(host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
    tcp_connect_with(host, port, timeout, None)
}

/// [`tcp_connect`], only to addresses `access` allows. The check is made on
/// the very address passed to `connect`, so neither DNS rebinding nor an
/// unusual spelling of the host can get past it.
fn tcp_connect_with(host: &str, port: u16, timeout: Duration, access: Option<&AccessPolicy>) -> io::Result<TcpStream> {
    check_direct_network()?;
    let mut addrs = resolve(host, port)?;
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
    let per_try = if ordered.len() > 1 { timeout.min(Duration::from_secs(4)).max(Duration::from_millis(500)) } else { timeout };
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    for addr in ordered {
        match TcpStream::connect_timeout(&addr, per_try) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    forget_dns(host, port);
    Err(last)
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

/// Open a CONNECT tunnel through `proxy` to `host:port`.
fn connect_tunnel(proxy: &Proxy, host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
    let mut s = tcp_connect(&proxy.host, proxy.port, timeout)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    let mut req = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n");
    if let Some(a) = &proxy.auth {
        req.push_str(&format!("Proxy-Authorization: {a}\r\n"));
    }
    req.push_str("\r\n");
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
                let shared = Arc::new(SplitShared { tls: None, wsock: Mutex::new(s) });
                Ok((ReadHalf { shared: shared.clone(), sock: r, plain: Vec::new(), pos: 0, eof: false }, WriteHalf { shared }))
            }
            Stream::Tls(t) => {
                let TlsStream { core, sock, plain, pos, .. } = *t;
                let r = sock.try_clone()?;
                let shared = Arc::new(SplitShared { tls: Some(Mutex::new(core)), wsock: Mutex::new(sock) });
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
fn check_proxy_target(access: &AccessPolicy, host: &str, port: u16) -> io::Result<()> {
    match resolve(host, port) {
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
    check_direct_network()?;
    let secure = scheme == "https" || scheme == "wss";
    let proxy = proxy_for(scheme, host);
    if let (Some(_), Some(access)) = (&proxy, access) {
        check_proxy_target(access, host, port)?;
    }
    let (tcp, via_proxy) = match (&proxy, secure) {
        (Some(p), true) => (connect_tunnel(p, host, port, timeout)?, false),
        (Some(p), false) => (tcp_connect(&p.host, p.port, timeout)?, true),
        (None, _) => (tcp_connect_with(host, port, timeout, access)?, false),
    };
    tcp.set_read_timeout(Some(timeout))?;
    tcp.set_write_timeout(Some(timeout))?;
    if !secure {
        return Ok(Connected { stream: Stream::Plain(tcp), h2: false, via_proxy });
    }
    let name = host.trim_start_matches('[').trim_end_matches(']');
    let mut core = Core::new(&tls_config(host, tcp.peer_addr()?, alpn), name)?;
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
    Ok(Connected { stream: Stream::Tls(Box::new(TlsStream { core, sock: tcp, plain: Vec::new(), pos: 0, out })), h2, via_proxy })
}

// ---------------------------------------------------------------- split

struct SplitShared {
    tls: Option<Mutex<Core>>,
    /// Socket used for writing; its lock also orders TLS records.
    wsock: Mutex<TcpStream>,
}

impl SplitShared {
    /// Encrypt (if TLS) and send `data`. Lock order: socket, then TLS.
    fn send(&self, data: &[u8]) -> io::Result<()> {
        let mut sock = self.wsock.lock().unwrap();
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

    /// Shut down both directions of the socket (wakes a blocked reader).
    pub fn shutdown(&self) {
        if let Ok(s) = self.shared.wsock.lock() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }

    pub fn set_write_timeout(&self, t: Option<Duration>) {
        if let Ok(s) = self.shared.wsock.lock() {
            let _ = s.set_write_timeout(t);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
