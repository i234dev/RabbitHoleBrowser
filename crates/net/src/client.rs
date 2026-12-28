//! Connection management: per-origin HTTP/2 connections (one shared,
//! multiplexed connection per origin, discovered via ALPN), pooled
//! HTTP/1.1 keep-alive connections with a bounded number per host, a
//! priority-ordered wait queue for those slots, and fallback to HTTP/1.1
//! on any HTTP/2 protocol failure.

use crate::access::AccessPolicy;
use crate::local_network::{Check, DENIED};
use crate::h1::{self, H1Body, H1Conn};
use crate::h2::{H2Conn, H2Error, StreamPriority};
use crate::transport::{self, Alpn, Stream};
use crate::url::Url;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{self, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Request priority (Chrome's net priorities). Higher is more urgent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    Lowest = 0,
    Low = 1,
    Medium = 2,
    High = 3,
    Highest = 4,
}

impl Priority {
    pub(crate) fn h2(self, incremental: bool) -> StreamPriority {
        let (weight, urgency) = match self {
            Priority::Highest => (256, 0),
            Priority::High => (220, 1),
            Priority::Medium => (183, 2),
            Priority::Low => (147, 3),
            Priority::Lowest => (110, 4),
        };
        StreamPriority { weight, urgency, incremental }
    }
}

/// One request as it goes on the wire.
pub struct WireRequest<'a> {
    pub method: &'a str,
    pub url: &'a Url,
    /// Headers in send order (no Host / Content-Length / Connection).
    pub headers: &'a [(String, crate::RequestHeaderValue)],
    pub body: Option<&'a [u8]>,
    pub priority: Priority,
    /// Image-like resources are delivered incrementally (RFC 9218).
    pub incremental: bool,
    /// Longest silence while waiting for the response head or between body
    /// reads. `None` uses the request timeout.
    pub read_timeout: Option<Duration>,
    pub cancel: Option<&'a CancelToken>,
}

pub struct WireResponse {
    pub(crate) peer: Option<std::net::IpAddr>,
    pub status: u16,
    /// HTTP/1 reason phrase ("" over HTTP/2).
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Box<dyn Read + Send>,
    /// "h2" or "http/1.1".
    pub protocol: &'static str,
    pub(crate) h1_framing: Option<h1::Framing>,
    pub(crate) body_abort: Option<BodyAbort>,
}

type AbortRead = Box<dyn FnOnce() + Send>;

#[derive(Clone)]
pub(crate) struct BodyAbort(Arc<Mutex<Option<AbortRead>>>);

impl BodyAbort {
    pub(crate) fn new(abort: impl FnOnce() + Send + 'static) -> Self {
        Self(Arc::new(Mutex::new(Some(Box::new(abort)))))
    }

    pub(crate) fn cancel(self) {
        let mut abort = self.0.lock().unwrap();
        if let Some(action) = abort.take() {
            action();
        }
    }

    /// Disarm cancellation before the HTTP/1 connection can enter the pool.
    fn finish(self) -> bool {
        self.0.lock().unwrap().take().is_some()
    }
}

/// Lets the owner of a request abandon it while it waits for the response
/// head (connect and head wait cannot otherwise be interrupted). Cancelling
/// after the head arrived or the request finished does nothing.
#[derive(Clone, Default)]
pub struct CancelToken(Arc<CancelState>);

#[derive(Default)]
struct CancelState {
    cancelled: std::sync::atomic::AtomicBool,
    action: Mutex<Option<AbortRead>>,
}

impl std::fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CancelToken")
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::SeqCst);
        let action = self.0.action.lock().unwrap().take();
        if let Some(action) = action {
            action();
        }
    }

    /// Mark the request immediately. Closing a transport may wait for its
    /// writer, so a tab being torn down need not do that on the UI thread.
    pub fn cancel_in_background(&self) {
        if self.0.cancelled.swap(true, Ordering::SeqCst) { return; }
        if self.0.action.lock().unwrap().is_some() {
            let token = self.clone();
            if std::thread::Builder::new().spawn(move || token.cancel()).is_err() {
                self.cancel();
            }
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }

    /// Arm `action` for the head wait; runs at once if already cancelled.
    pub(crate) fn arm(&self, action: impl FnOnce() + Send + 'static) {
        let mut slot = self.0.action.lock().unwrap();
        if self.is_cancelled() {
            drop(slot);
            action();
        } else {
            *slot = Some(Box::new(action));
        }
    }

    /// Wake a transport waiting for the response head, including a broker
    /// waiting across IPC. One wait at a time owns this token. Dropping the
    /// guard detaches the callback before the body changes hands.
    #[must_use]
    pub fn on_cancel(&self, action: impl FnOnce() + Send + 'static) -> impl Drop + '_ {
        struct Waiting<'a>(&'a CancelToken);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) { self.0.disarm(); }
        }
        self.arm(action);
        Waiting(self)
    }

    /// The head arrived: later cancellation must not touch the connection.
    pub(crate) fn disarm(&self) {
        self.0.action.lock().unwrap().take();
    }
}

/// Waits for the first byte of a cancellable request's response. Cancelling
/// shuts the socket down, which ends the wait. That does not wake a blocked
/// read on Windows, where the wait is cut in short slices to check `token`.
/// Returns at once when the response already started (buffered bytes) and
/// leaves the socket's read timeout at `limit`.
fn await_response_start(io: &mut io::BufReader<Stream>, token: &CancelToken, limit: Duration) -> io::Result<()> {
    let slice = if cfg!(windows) { Duration::from_millis(50) } else { limit };
    if !io.buffer().is_empty() {
        return Ok(());
    }
    if let Stream::Tls(t) = io.get_mut() {
        // Decrypted bytes the socket no longer shows.
        if t.has_pending() {
            return Ok(());
        }
    }
    let tcp = io.get_ref().tcp();
    let started = Instant::now();
    let mut probe = [0u8; 1];
    let result = loop {
        if token.is_cancelled() {
            break Err(io::Error::other("request cancelled"));
        }
        let left = limit.saturating_sub(started.elapsed());
        if left.is_zero() {
            break Err(io::Error::new(io::ErrorKind::TimedOut, "no response"));
        }
        let _ = tcp.set_read_timeout(Some(left.min(slice)));
        match tcp.peek(&mut probe) {
            // Data or end of stream: the head read takes it from here.
            Ok(_) => break Ok(()),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => continue,
            Err(e) => break Err(e),
        }
    };
    let _ = tcp.set_read_timeout(Some(limit));
    result
}

#[derive(Debug)]
pub enum ClientError {
    Timeout,
    Io(String),
    /// Refused by the access policy; the text is the whole message.
    Blocked(String),
    /// The proxy asks who we are (its response headers).
    ProxyAuth(Vec<(String, String)>),
}

/// No pool locks may be held here. Access can change while a connection
/// is idle, or between two streams on one HTTP/2 session.
fn verify_peer(check: Option<&Check>, peer: Option<std::net::IpAddr>) -> Result<(), ClientError> {
    if check.is_some_and(|c| !c.permits_peer(peer)) {
        return Err(ClientError::Blocked(DENIED.into()));
    }
    Ok(())
}

impl From<io::Error> for ClientError {
    fn from(e: io::Error) -> Self {
        if let Some(message) = transport::refusal(&e) {
            ClientError::Blocked(message)
        } else if let Some(headers) = transport::proxy_challenge(&e) {
            ClientError::ProxyAuth(headers)
        } else if e.kind() == io::ErrorKind::TimedOut || e.kind() == io::ErrorKind::WouldBlock {
            ClientError::Timeout
        } else {
            ClientError::Io(e.to_string())
        }
    }
}

/// Counters for diagnostics and benchmarks.
#[derive(Debug, Default)]
pub struct Stats {
    pub h2_requests: AtomicU64,
    pub h1_requests: AtomicU64,
    pub connections: AtomicU64,
    pub h2_connections: AtomicU64,
    pub h2_fallbacks: AtomicU64,
    pub retries: AtomicU64,
    pub cache_hits: AtomicU64,
    pub cache_revalidated: AtomicU64,
    pub cache_misses: AtomicU64,
}

impl Stats {
    pub fn snapshot(&self) -> String {
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        format!(
            "h2 requests {}, h1 requests {}, connections {} ({} h2), h2 fallbacks {}, retries {}, cache hits {}, revalidated {}, misses {}",
            g(&self.h2_requests),
            g(&self.h1_requests),
            g(&self.connections),
            g(&self.h2_connections),
            g(&self.h2_fallbacks),
            g(&self.retries),
            g(&self.cache_hits),
            g(&self.cache_revalidated),
            g(&self.cache_misses)
        )
    }
}

#[derive(Debug, Default)]
struct OriginInfo {
    /// Never offer h2 again (protocol failure / HTTP_1_1_REQUIRED).
    no_h2: bool,
    /// The server answered with HTTP/1.1 last time.
    is_h1: bool,
    /// A connection whose protocol is not yet known is being set up.
    connecting: bool,
    /// A connection is being made ahead of its first request: requests wait
    /// for it instead of opening their own.
    preconnecting: bool,
}

/// Dropped when a preconnect has ended, or was not started.
pub type Hold = Box<dyn std::any::Any + Send>;

/// Held by the thread of a preconnect: ends the wait however it ends.
struct Preconnecting {
    client: Arc<Client>,
    key: String,
    /// What the caller counts it by.
    _hold: Hold,
}

impl Drop for Preconnecting {
    fn drop(&mut self) {
        let mut o = self.client.origins.lock().unwrap();
        let info = o.entry(self.key.clone()).or_default();
        info.preconnecting = false;
        info.connecting = false;
        drop(o);
        self.client.origins_cv.notify_all();
    }
}

/// A connection being made for a request that also takes one that another
/// request is done with, whichever is there first. Guarded by `Client::idle`,
/// whose condition variable tells of either.
#[derive(Default)]
struct Dial {
    made: Option<std::io::Result<transport::Connected>>,
    /// The request went on without it: the connection is for the pool. Until
    /// then it counts as one of the host's.
    left: Option<SlotGuard>,
}

// -------------------------------------------------------------- limiter

#[derive(Default)]
struct HostSlots {
    active: usize,
    /// (Reverse priority, sequence): smallest = next to run.
    waiters: BTreeSet<(u8, u64)>,
}

/// Bounded HTTP/1.1 connections per host with a priority wait queue.
struct Limiter {
    st: Mutex<(HashMap<String, HostSlots>, u64)>,
    cv: Condvar,
    per_host: usize,
}

struct SlotGuard {
    limiter: Arc<Client>,
    key: String,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let l = &self.limiter.limiter;
        let mut st = l.st.lock().unwrap();
        if let Some(h) = st.0.get_mut(&self.key) {
            h.active = h.active.saturating_sub(1);
            if h.active == 0 && h.waiters.is_empty() {
                st.0.remove(&self.key);
            }
        }
        drop(st);
        l.cv.notify_all();
    }
}

// --------------------------------------------------------------- client

pub struct Client {
    h2: Mutex<HashMap<String, H2Conn>>,
    idle: Mutex<HashMap<String, Vec<H1Conn>>>,
    idle_cv: Condvar,
    origins: Mutex<HashMap<String, OriginInfo>>,
    origins_cv: Condvar,
    limiter: Limiter,
    /// Plain-http origins spoken to with HTTP/2 prior knowledge (tests).
    pub(crate) h2c: Mutex<HashSet<String>>,
    pub stats: Stats,
    /// Applied to every new connection, so pools belong to one policy.
    access: Option<Arc<AccessPolicy>>,
    pub(crate) transport: Arc<transport::State>,
    /// One-shot scheduling control; absent from production builds.
    #[cfg(test)]
    after_h2_miss: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// The same, run by a preconnect before it connects and by the first
    /// request that waits for one.
    #[cfg(test)]
    before_preconnect: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(test)]
    on_preconnect_wait: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Run by a [`Dial`] before it connects.
    #[cfg(test)]
    before_dial: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Client")
    }
}

fn origin_key(url: &Url) -> String {
    format!("{}://{}:{}", url.scheme, url.host.to_ascii_lowercase(), url.port.or(url.default_port()).unwrap_or(0))
}

const IDLE_LIMIT: Duration = Duration::from_secs(90);
const MAX_IDLE_PER_HOST: usize = 6;

impl Client {
    pub fn new(per_host: usize) -> Client {
        Client {
            h2: Mutex::new(HashMap::new()),
            idle: Mutex::new(HashMap::new()),
            idle_cv: Condvar::new(),
            origins: Mutex::new(HashMap::new()),
            origins_cv: Condvar::new(),
            limiter: Limiter { st: Mutex::new((HashMap::new(), 0)), cv: Condvar::new(), per_host: per_host.max(1) },
            h2c: Mutex::new(HashSet::new()),
            stats: Stats::default(),
            access: None,
            transport: transport::shared_state().clone(),
            #[cfg(test)]
            after_h2_miss: Mutex::new(None),
            #[cfg(test)]
            before_preconnect: Mutex::new(None),
            #[cfg(test)]
            on_preconnect_wait: Mutex::new(None),
            #[cfg(test)]
            before_dial: Mutex::new(None),
        }
    }

    /// A client whose connections obey `access`.
    pub(crate) fn restricted(per_host: usize, access: Arc<AccessPolicy>) -> Client {
        Client { access: Some(access), ..Client::new(per_host) }
    }

    /// Whether `url`'s origin currently has a usable HTTP/2 connection
    /// (so many requests can be in flight at once).
    pub fn has_h2(&self, url: &Url) -> bool {
        self.h2.lock().unwrap().get(&origin_key(url)).map(|c| c.is_usable()).unwrap_or(false)
    }

    /// Drop every pooled connection.
    pub fn clear(&self) {
        for (_, c) in self.h2.lock().unwrap().drain() {
            c.close();
        }
        self.idle.lock().unwrap().clear();
        self.origins.lock().unwrap().clear();
    }

    fn acquire_slot(self: &Arc<Self>, key: &str, prio: Priority, timeout: Duration, cancel: Option<&CancelToken>) -> Result<SlotGuard, ClientError> {
        let l = &self.limiter;
        let mut wake = None;
        let deadline = Instant::now() + timeout;
        let mut st = l.st.lock().unwrap();
        st.1 += 1;
        let ticket = (4 - prio as u8, st.1);
        st.0.entry(key.to_string()).or_default().waiters.insert(ticket);
        loop {
            let h = st.0.get_mut(key).unwrap();
            if cancel.is_some_and(CancelToken::is_cancelled) {
                h.waiters.remove(&ticket);
                if h.active == 0 && h.waiters.is_empty() { st.0.remove(key); }
                drop(st);
                l.cv.notify_all();
                return Err(ClientError::Io("request cancelled".into()));
            }
            if h.active < l.per_host && h.waiters.iter().next() == Some(&ticket) {
                h.waiters.remove(&ticket);
                h.active += 1;
                drop(st);
                // Others may be eligible too (more free slots).
                l.cv.notify_all();
                return Ok(SlotGuard { limiter: self.clone(), key: key.to_string() });
            }
            let now = Instant::now();
            if now >= deadline {
                h.waiters.remove(&ticket);
                drop(st);
                l.cv.notify_all();
                return Err(ClientError::Timeout);
            }
            if let Some(token) = cancel.filter(|_| wake.is_none()) {
                // Only register for a real wait. The callback may run
                // immediately, so release the lock and recheck afterwards.
                drop(st);
                let client = self.clone();
                wake = Some(token.on_cancel(move || {
                    drop(client.limiter.st.lock().unwrap());
                    client.limiter.cv.notify_all();
                }));
                st = l.st.lock().unwrap();
                continue;
            }
            st = l.cv.wait_timeout(st, deadline - now).unwrap().0;
        }
    }

    fn take_idle(&self, key: &str) -> Option<H1Conn> {
        Self::pop_idle(&mut self.idle.lock().unwrap(), key)
    }

    fn pop_idle(idle: &mut HashMap<String, Vec<H1Conn>>, key: &str) -> Option<H1Conn> {
        let list = idle.get_mut(key)?;
        while let Some(c) = list.pop() {
            if c.idle_since.elapsed() < IDLE_LIMIT {
                return Some(c);
            }
        }
        None
    }

    fn put_idle(&self, key: &str, conn: H1Conn) {
        let mut idle = self.idle.lock().unwrap();
        let list = idle.entry(key.to_string()).or_default();
        list.retain(|c| c.idle_since.elapsed() < IDLE_LIMIT);
        if list.len() < MAX_IDLE_PER_HOST {
            list.push(conn);
            self.idle_cv.notify_all();
        }
    }

    /// Whether a request other than the one asking is at work on an HTTP/1.1
    /// connection to this origin, which it may be done with soon.
    fn others_at_work(&self, key: &str) -> bool {
        self.limiter.st.lock().unwrap().0.get(key).is_some_and(|h| h.active > 1)
    }

    /// Connect for `req`, or take the connection that another request is done
    /// with before that: over HTTP/1.1 a new one costs its round trips first.
    /// The connection being made then goes to the pool.
    fn connect_or_reuse(self: &Arc<Self>, url: &Url, key: &str, alpn: Alpn, timeout: Duration, cancel: Option<&CancelToken>, check: Option<&Check>) -> Result<Result<H1Conn, transport::Connected>, ClientError> {
        let port = url.port.or(url.default_port()).unwrap_or(80);
        // (A thread that may not connect fails here as it would there.)
        transport::check_direct_network()?;
        let dial = Arc::new(Mutex::new(Dial::default()));
        let (client, ours, scheme, host, name) = (self.clone(), dial.clone(), url.scheme.clone(), url.host.clone(), key.to_string());
        let permission = check.cloned();
        let started = std::thread::Builder::new().name("rabbithole-dial".into()).spawn(move || {
            // The request was allowed to connect (above).
            let _browser = transport::browser_side();
            #[cfg(test)]
            {
                let hook = client.before_dial.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            let made = transport::connect_in(&client.transport, &scheme, &host, port, alpn, timeout, client.access.as_deref(), permission.as_ref());
            let idle = client.idle.lock().unwrap();
            let mut dial = ours.lock().unwrap();
            let Some(slot) = dial.left.take() else {
                dial.made = Some(made);
                client.idle_cv.notify_all();
                return;
            };
            drop((dial, idle));
            if let Some(connected) = made.ok().filter(|c| !c.h2) {
                client.stats.connections.fetch_add(1, Ordering::Relaxed);
                let mut conn = H1Conn::from_connected(connected);
                // (As one made ahead: the server may drop it unused.)
                conn.reused = true;
                client.put_idle(&name, conn);
            }
            drop(slot);
        });
        if started.is_err() {
            return Ok(Err(transport::connect_in(&self.transport, &url.scheme, &url.host, port, alpn, timeout, self.access.as_deref(), check)?));
        }
        let deadline = Instant::now() + timeout;
        let mut idle = self.idle.lock().unwrap();
        loop {
            let leave = || dial.lock().unwrap().left = Some(SlotGuard { limiter: self.clone(), key: key.to_string() }.claim());
            if let Some(made) = dial.lock().unwrap().made.take() {
                return Ok(Err(made?));
            }
            if let Some(conn) = Self::pop_idle(&mut idle, key) {
                leave();
                return Ok(Ok(conn));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || cancel.is_some_and(CancelToken::is_cancelled) {
                leave();
                return Err(if left.is_zero() { ClientError::Timeout } else { ClientError::Io("request cancelled".into()) });
            }
            idle = self.idle_cv.wait_timeout(idle, left.min(Duration::from_millis(50))).unwrap().0;
        }
    }

    fn live_h2(&self, key: &str) -> Option<H2Conn> {
        let mut map = self.h2.lock().unwrap();
        match map.get(key) {
            Some(c) if c.is_usable() => Some(c.clone()),
            Some(_) => {
                map.remove(key);
                None
            }
            None => None,
        }
    }

    fn mark_no_h2(&self, key: &str) {
        self.stats.h2_fallbacks.fetch_add(1, Ordering::Relaxed);
        if let Some(c) = self.h2.lock().unwrap().remove(key) {
            c.close();
        }
        let mut o = self.origins.lock().unwrap();
        let info = o.entry(key.to_string()).or_default();
        info.no_h2 = true;
        info.is_h1 = true;
        drop(o);
        self.origins_cv.notify_all();
    }

    fn finish_discovery(&self, key: &str, is_h1: bool) {
        let mut o = self.origins.lock().unwrap();
        let info = o.entry(key.to_string()).or_default();
        info.connecting = false;
        if is_h1 {
            info.is_h1 = true;
        }
        drop(o);
        self.origins_cv.notify_all();
    }

    /// Make, on a thread of its own, the connection the first request to
    /// `url`'s origin will take from the pool: TCP and TLS, nothing of any
    /// request. `false` when there is nothing to do: one can be used or is
    /// being made, or a proxy stands in between. The caller has made every
    /// other check a request would pass.
    #[cfg(test)]
    pub(crate) fn preconnect(self: &Arc<Self>, url: &Url, timeout: Duration, hold: Hold) -> bool {
        self.preconnect_checked(url, timeout, hold, None)
    }

    pub(crate) fn preconnect_checked(self: &Arc<Self>, url: &Url, timeout: Duration, hold: Hold, check: Option<Check>) -> bool {
        if transport::proxy_for(&url.scheme, &url.host).is_some() {
            return false;
        }
        let key = origin_key(url);
        {
            // Claimed here, before returning: a request made next must wait.
            let mut o = self.origins.lock().unwrap();
            let info = o.entry(key.clone()).or_default();
            if info.connecting || info.preconnecting || self.live_h2(&key).is_some() || self.has_connection_h1(&key) {
                return false;
            }
            info.preconnecting = true;
            info.connecting = true;
        }
        let claim = Preconnecting { client: self.clone(), key, _hold: hold };
        let url = url.clone();
        // A thread that cannot start drops the closure, and the claim with it.
        std::thread::Builder::new()
            .name("rabbithole-preconnect".into())
            .spawn(move || {
                // The caller was allowed to connect; the exemption of a
                // browser-side thread is not inherited.
                let _browser = transport::browser_side();
                // Whole, so that it is dropped here and not before.
                let claim = claim;
                claim.client.connect_ahead(&url, &claim.key, timeout, check.as_ref());
            })
            .is_ok()
    }

    /// An HTTP/1.1 connection waiting in the pool or busy with a request.
    fn has_connection_h1(&self, key: &str) -> bool {
        let idle = self.idle.lock().unwrap().get(key).is_some_and(|list| list.iter().any(|c| c.idle_since.elapsed() < IDLE_LIMIT));
        idle || self.limiter.st.lock().unwrap().0.get(key).is_some_and(|h| h.active > 0)
    }

    /// The work of [`Client::preconnect_checked`]. A failure is left for the request
    /// to meet and report.
    fn connect_ahead(&self, url: &Url, key: &str, timeout: Duration, check: Option<&Check>) {
        #[cfg(test)]
        {
            let hook = self.before_preconnect.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        let no_h2 = self.origins.lock().unwrap().get(key).is_some_and(|o| o.no_h2);
        let h2c = url.scheme == "http" && self.h2c.lock().unwrap().contains(key);
        let port = url.port.or(url.default_port()).unwrap_or(80);
        let alpn = if no_h2 { Alpn::Http1 } else { Alpn::H2OrHttp1 };
        let Ok(connected) = transport::connect_in(&self.transport, &url.scheme, &url.host, port, alpn, timeout, self.access.as_deref(), check) else { return };
        self.stats.connections.fetch_add(1, Ordering::Relaxed);
        if (connected.h2 || (h2c && !no_h2)) && !connected.via_proxy {
            if let Ok(h2) = H2Conn::from_connected(connected, timeout.max(Duration::from_secs(1))) {
                self.stats.h2_connections.fetch_add(1, Ordering::Relaxed);
                let old = self.h2.lock().unwrap().insert(key.to_string(), h2);
                if let Some(old) = old {
                    old.close();
                }
            }
            return;
        }
        let mut conn = H1Conn::from_connected(connected);
        // A server may drop a connection nobody used: the request that finds
        // it closed retries on a new one, as with any pooled connection.
        conn.reused = true;
        self.put_idle(key, conn);
        if url.scheme == "https" {
            self.origins.lock().unwrap().entry(key.to_string()).or_default().is_h1 = true;
        }
    }

    /// Wait while a preconnect to this origin is on its way.
    fn await_preconnect(&self, key: &str, deadline: Instant, cancel: Option<&CancelToken>) -> Result<(), ClientError> {
        let mut o = self.origins.lock().unwrap();
        while o.get(key).is_some_and(|info| info.preconnecting) {
            #[cfg(test)]
            {
                let hook = self.on_preconnect_wait.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(ClientError::Io("request cancelled".into()));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ClientError::Timeout);
            }
            o = self.origins_cv.wait_timeout(o, left.min(Duration::from_millis(50))).unwrap().0;
        }
        Ok(())
    }

    /// Send a request, choosing HTTP/2 or HTTP/1.1, with retries on
    /// stale connections and fallback after HTTP/2 failures.
    pub fn send(self: &Arc<Self>, req: &WireRequest, timeout: Duration) -> Result<WireResponse, ClientError> {
        self.send_inner(req, timeout, false, None)
    }

    pub(crate) fn send_cancellable(self: &Arc<Self>, req: &WireRequest, timeout: Duration) -> Result<WireResponse, ClientError> {
        self.send_inner(req, timeout, true, None)
    }

    pub(crate) fn send_inner(self: &Arc<Self>, req: &WireRequest, timeout: Duration, cancellable: bool, check: Option<&Check>) -> Result<WireResponse, ClientError> {
        let key = origin_key(req.url);
        let h2c = req.url.scheme == "http" && self.h2c.lock().unwrap().contains(&key);
        let h2_possible = req.url.scheme == "https" || h2c;
        let deadline = Instant::now() + timeout;
        let mut last_err = ClientError::Io("no attempt".into());
        for _attempt in 0..5 {
            if req.cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(ClientError::Io("request cancelled".into()));
            }
            if Instant::now() >= deadline {
                return Err(ClientError::Timeout);
            }
            self.await_preconnect(&key, deadline, req.cancel)?;
            let mut discovering = false;
            if h2_possible {
                if let Some(conn) = self.live_h2(&key) {
                    verify_peer(check, conn.peer)?;
                    match self.send_h2(&conn, req, cancellable, timeout) {
                        Ok(r) => return Ok(r),
                        Err(H2Error::Retryable(m)) => {
                            self.stats.retries.fetch_add(1, Ordering::Relaxed);
                            last_err = ClientError::Io(m);
                            continue;
                        }
                        Err(H2Error::Protocol(m)) => {
                            self.mark_no_h2(&key);
                            last_err = ClientError::Io(m);
                            continue;
                        }
                        Err(H2Error::Http11Required) => {
                            self.mark_no_h2(&key);
                            continue;
                        }
                        Err(H2Error::Timeout) => return Err(ClientError::Timeout),
                        Err(e) => return Err(ClientError::Io(e.to_string())),
                    }
                }
                // No HTTP/2 connection: if the origin's protocol is being
                // discovered by another request, wait for it (so all
                // requests share the one h2 connection).
                #[cfg(test)]
                {
                    let hook = self.after_h2_miss.lock().unwrap().take();
                    if let Some(hook) = hook {
                        hook();
                    }
                }
                let mut wake = None;
                let mut o = self.origins.lock().unwrap();
                // The fast-path miss can precede another thread publishing
                // h2 and clearing `connecting`. Recheck before claiming
                // discovery, or we would replace that live connection.
                if self.live_h2(&key).is_some() {
                    drop(o);
                    continue;
                }
                loop {
                    if req.cancel.is_some_and(CancelToken::is_cancelled) {
                        return Err(ClientError::Io("request cancelled".into()));
                    }
                    let info = o.entry(key.clone()).or_default();
                    if info.no_h2 || info.is_h1 {
                        break;
                    }
                    if !info.connecting {
                        info.connecting = true;
                        discovering = true;
                        break;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(ClientError::Timeout);
                    }
                    if let Some(token) = req.cancel.filter(|_| wake.is_none()) {
                        drop(o);
                        let client = self.clone();
                        wake = Some(token.on_cancel(move || {
                            drop(client.origins.lock().unwrap());
                            client.origins_cv.notify_all();
                        }));
                        o = self.origins.lock().unwrap();
                    } else {
                        o = self.origins_cv.wait_timeout(o, deadline - now).unwrap().0;
                    }
                    if self.h2.lock().unwrap().get(&key).map(|c| c.is_usable()).unwrap_or(false) {
                        break;
                    }
                }
                drop(o);
                if !discovering && self.live_h2(&key).is_some() {
                    continue;
                }
            }
            match self.send_h1_or_discover(req, &key, h2c, discovering, deadline, cancellable, check) {
                Ok(Some(r)) => return Ok(r),
                Ok(None) => continue, // got an h2 connection, or stale reuse: retry
                Err(e) => return Err(e),
            }
        }
        Err(last_err)
    }

    fn send_h2(&self, conn: &H2Conn, req: &WireRequest, cancellable: bool, timeout: Duration) -> Result<WireResponse, H2Error> {
        let authority = req.url.host_with_port();
        let mut path = if req.url.path.is_empty() { "/".to_string() } else { req.url.path.clone() };
        if let Some(q) = &req.url.query {
            path.push('?');
            path.push_str(q);
        }
        let prio = req.priority.h2(req.incremental);
        let mut headers = req.headers.to_vec();
        headers.push(("priority".into(), format!("u={}{}", prio.urgency, if prio.incremental { ", i" } else { "" }).into()));
        if let Some(b) = req.body {
            headers.push(("content-length".into(), b.len().to_string().into()));
        }
        let r = conn.send_request(req.method, &req.url.scheme, &authority, &path, &headers, req.body, Some(prio), req.read_timeout.unwrap_or(timeout), req.cancel)?;
        self.stats.h2_requests.fetch_add(1, Ordering::Relaxed);
        let body_abort = cancellable.then(|| BodyAbort::new(r.body.cancel_action()));
        Ok(WireResponse { peer: conn.peer, status: r.status, reason: String::new(), headers: r.headers, body: Box::new(r.body), protocol: "h2", h1_framing: None, body_abort })
    }

    /// HTTP/1.1 path. When `discovering`, the new connection's ALPN result
    /// decides the origin's protocol; an h2 result is registered and
    /// `Ok(None)` asks the caller to retry over it.
    fn send_h1_or_discover(self: &Arc<Self>, req: &WireRequest, key: &str, h2c: bool, discovering: bool, deadline: Instant, cancellable: bool, check: Option<&Check>) -> Result<Option<WireResponse>, ClientError> {
        let timeout = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        // Discovery connections do not wait for an HTTP/1.1 slot.
        let slot = if discovering {
            None
        } else {
            Some(self.acquire_slot(key, req.priority, timeout, req.cancel)?)
        };
        let reused = if discovering { None } else { self.take_idle(key) };
        let no_h2 = self.origins.lock().unwrap().get(key).map(|o| o.no_h2).unwrap_or(false);
        let alpn = if no_h2 { Alpn::Http1 } else { Alpn::H2OrHttp1 };
        let (reused, connected) = if reused.is_none() && !discovering && self.others_at_work(key) {
            match self.connect_or_reuse(req.url, key, alpn, timeout, req.cancel, check)? {
                Ok(conn) => (Some(conn), None),
                Err(connected) => (None, Some(connected)),
            }
        } else {
            (reused, None)
        };
        let mut conn = match reused {
            Some(c) => c,
            None => {
                let port = req.url.port.or(req.url.default_port()).unwrap_or(80);
                let connected = match connected {
                    Some(connected) => Ok(connected),
                    None => transport::connect_in(&self.transport, &req.url.scheme, &req.url.host, port, alpn, timeout, self.access.as_deref(), check),
                };
                let connected = match connected {
                    Ok(c) => c,
                    Err(e) => {
                        if discovering {
                            self.finish_discovery(key, false);
                        }
                        return Err(e.into());
                    }
                };
                self.stats.connections.fetch_add(1, Ordering::Relaxed);
                if (connected.h2 || (h2c && !no_h2)) && !connected.via_proxy {
                    let timeout_cfg = timeout.max(Duration::from_secs(1));
                    match H2Conn::from_connected(connected, timeout_cfg) {
                        Ok(h2) => {
                            self.stats.h2_connections.fetch_add(1, Ordering::Relaxed);
                            let old = self.h2.lock().unwrap().insert(key.to_string(), h2);
                            if let Some(old) = old {
                                old.close();
                            }
                            if discovering {
                                self.finish_discovery(key, false);
                            }
                            drop(slot);
                            return Ok(None);
                        }
                        Err(e) => {
                            if discovering {
                                self.finish_discovery(key, false);
                            }
                            self.mark_no_h2(key);
                            return Err(e.into());
                        }
                    }
                }
                if discovering {
                    self.finish_discovery(key, true);
                }
                H1Conn::from_connected(connected)
            }
        };
        let slot = match slot {
            Some(s) => s,
            // The discovering request turned out to be HTTP/1.1: it holds
            // a slot like any other (may briefly exceed the limit by one).
            None => SlotGuard { limiter: self.clone(), key: key.to_string() }.claim(),
        };
        let peer = conn.peer;
        verify_peer(check, peer)?;
        let was_reused = conn.reused;
        conn.io.get_ref().set_timeouts(Some(req.read_timeout.unwrap_or(timeout)), Some(timeout));
        if let Some(token) = req.cancel {
            if let Ok(socket) = conn.io.get_ref().tcp().try_clone() {
                token.arm(move || {
                    let _ = socket.shutdown(std::net::Shutdown::Both);
                });
            }
        }
        let proxy_auth = if conn.via_proxy { transport::proxy_for(&req.url.scheme, &req.url.host).and_then(|p| transport::proxy_authorization(&self.transport, &p, req.method, &h1::absolute_target(req.url))) } else { None };
        let read_timeout = req.read_timeout.unwrap_or(timeout);
        let head = h1::write_request(&mut conn, req.method, req.url, req.headers, req.body, proxy_auth.as_deref())
            .and_then(|_| match req.cancel {
                Some(token) => await_response_start(&mut conn.io, token, read_timeout),
                None => Ok(()),
            })
            .and_then(|_| h1::read_head_byte_strings(&mut conn.io));
        let head = match head {
            Ok(Some(h)) => h,
            Ok(None) | Err(_) if was_reused => {
                // Stale keep-alive connection: retry on a fresh one.
                self.stats.retries.fetch_add(1, Ordering::Relaxed);
                return Ok(None);
            }
            Ok(None) => return Err(ClientError::Io("server closed the connection without a response".into())),
            Err(e) => return Err(e.into()),
        };
        if let Some(token) = req.cancel {
            token.disarm();
            // A cancellation that took the socket just before disarm can
            // still shut it down. Never put that connection in the pool.
            if token.is_cancelled() {
                return Err(ClientError::Io("request cancelled".into()));
            }
        }
        self.stats.h1_requests.fetch_add(1, Ordering::Relaxed);
        let framing = h1::framing(req.method, &head);
        let reusable = h1::keep_alive(&head, framing);
        let body_abort = if cancellable && framing != h1::Framing::Empty {
            conn.io.get_ref().tcp().try_clone().ok().map(|socket| BodyAbort::new(move || {
                let _ = socket.shutdown(std::net::Shutdown::Both);
            }))
        } else {
            None
        };
        let finish_abort = body_abort.clone();
        let me = self.clone();
        let k = key.to_string();
        let body = H1Body::new(
            conn,
            framing,
            reusable,
            Box::new(move |c| {
                let reusable = finish_abort.is_none_or(BodyAbort::finish);
                if reusable {
                    if let Some(c) = c {
                        me.put_idle(&k, c);
                    }
                }
                drop(slot);
            }),
        );
        Ok(Some(WireResponse { peer, status: head.status, reason: head.reason, headers: head.headers, body: Box::new(body), protocol: "http/1.1", h1_framing: Some(framing), body_abort }))
    }
}

impl SlotGuard {
    /// Count this guard as an active slot (for a connection opened
    /// outside the queue).
    fn claim(self) -> SlotGuard {
        let l = &self.limiter.limiter;
        l.st.lock().unwrap().0.entry(self.key.clone()).or_default().active += 1;
        self
    }
}

/// Plain-TCP stream (for tests that speak h2c).
#[allow(dead_code)]
pub(crate) fn plain(stream: std::net::TcpStream) -> Stream {
    Stream::Plain(stream)
}

#[cfg(test)]
mod tests;
