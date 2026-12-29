//! Local Network Access for browser windows (WICG draft, section 2).
//! The agent's public-only egress policy is independent of these grants.
//! A requested URL, including a literal, is never proof of a page's space.

use crate::client::CancelToken;
use crate::{Initiator, Url};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU8, Ordering};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Condvar, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

/// The peer that supplied the response determines its address space.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum AddressSpace {
    Public,
    Local,
    Loopback,
}

impl AddressSpace {
    /// https://wicg.github.io/local-network-access/#ip-address-space
    /// The table differs from the special-use addresses blocked in agent mode.
    pub fn of(ip: IpAddr) -> Self {
        use AddressSpace::*;
        match ip.to_canonical() {
            IpAddr::V4(ip) => match ip.octets() {
                [127, ..] | [0, 0, 0, 0] | [198, 18..=19, ..] => Loopback,
                [0 | 10, ..] | [100, 64..=127, ..] | [169, 254, ..]
                | [172, 16..=31, ..] | [192, 168, ..] => Local,
                _ => Public,
            },
            IpAddr::V6(ip) => {
                if ip == Ipv6Addr::UNSPECIFIED || ip == Ipv6Addr::LOCALHOST {
                    return Loopback;
                }
                let s = ip.segments();
                match (s[0], s[1]) {
                    (0xfc00..=0xfdff | 0xfe80..=0xfeff, _) | (0x2001, 0xdb8) | (0x3fff, 0..=0xfff) => Local,
                    // Common translation and transition prefixes can reach
                    // IPv4 services even on an IPv6-only interface.
                    (0x64, 0xff9b) if s[2..6] == [0; 4] => Self::embedded(s[6], s[7]),
                    (0x2002, _) => Self::embedded(s[1], s[2]),
                    _ => Public,
                }
            }
        }
    }

    fn embedded(hi: u16, lo: u16) -> Self {
        Self::of(Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo)).into())
    }

    pub fn feature(self) -> &'static str {
        match self {
            Self::Local => "local-network",
            Self::Loopback => "loopback-network",
            Self::Public => "",
        }
    }
}

/// Where an answer comes from, as far as this browser can tell.
///
/// Behind a proxy the name is not resolved here: that would tell the local
/// DNS what the user visits, and some networks let only the proxy resolve.
/// Only what the host itself says is then known: an address, or a `.local`
/// name (`localhost` never goes to a proxy). LIMIT: a public name that points
/// at a local address is not seen there; the proxy decides whom it reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Peer {
    Address(IpAddr),
    Proxied(AddressSpace),
}

impl Peer {
    pub fn behind_proxy(host: &str) -> Self {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        match host.trim_start_matches('[').trim_end_matches(']').parse() {
            Ok(ip) => Self::Address(ip),
            Err(_) if crate::cookies::is_loopback_host(&host) => Self::Proxied(AddressSpace::Loopback),
            Err(_) if host.ends_with(".local") => Self::Proxied(AddressSpace::Local),
            Err(_) => Self::Proxied(AddressSpace::Public),
        }
    }

    pub fn space(self) -> AddressSpace {
        match self {
            Self::Address(ip) => AddressSpace::of(ip),
            Self::Proxied(space) => space,
        }
    }

    /// May a stored answer from here serve a request to `url` now? One that
    /// came another way (through a proxy or not) says nothing about this one.
    pub(crate) fn still_describes(self, url: &Url) -> bool {
        if crate::transport::proxy_for(&url.scheme, &url.host).is_some() {
            self == Self::behind_proxy(&url.host)
        } else {
            matches!(self, Self::Address(_))
        }
    }
}

impl From<IpAddr> for Peer {
    fn from(ip: IpAddr) -> Self { Self::Address(ip) }
}

const PROXIED: [(&str, AddressSpace); 3] =
    [("proxy:public", AddressSpace::Public), ("proxy:local", AddressSpace::Local), ("proxy:loopback", AddressSpace::Loopback)];

/// As the disk cache keeps it.
impl std::fmt::Display for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Address(ip) => ip.fmt(f),
            Self::Proxied(space) => f.write_str(PROXIED.iter().find(|(_, s)| s == space).map_or("", |(name, _)| name)),
        }
    }
}

impl std::str::FromStr for Peer {
    type Err = std::net::AddrParseError;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match PROXIED.iter().find(|(name, _)| *name == text) {
            Some((_, space)) => Ok(Self::Proxied(*space)),
            None => text.parse().map(Self::Address),
        }
    }
}

/// Only a declaration of intent for mixed content. The resolved endpoint
/// must still match, even for cached responses and pooled connections.
pub fn declared_local(url: &Url) -> bool {
    let host = url.host.trim_end_matches('.');
    let literal = host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>();
    host.ends_with(".local") || literal.is_ok_and(|ip| AddressSpace::of(ip) == AddressSpace::Local)
}

/// Additional Permissions Policy restrictions inside one renderer. They
/// can only remove features from a browser-approved document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Restrictions {
    pub deny_local: bool,
    pub deny_loopback: bool,
}

impl Restrictions {
    pub fn include(&mut self, other: Self) {
        self.deny_local |= other.deny_local;
        self.deny_loopback |= other.deny_loopback;
    }

    pub fn denies(self, space: AddressSpace) -> bool {
        match space {
            AddressSpace::Public => false,
            AddressSpace::Local => self.deny_local,
            AddressSpace::Loopback => self.deny_loopback,
        }
    }
}

/// A question may wait for the user while the frame navigates, even to
/// the same origin. It must not keep the previous document alive.
#[derive(Clone, Debug, Default)]
pub struct PermissionScope {
    pub request: Option<CancelToken>,
    document: Option<Weak<Document>>,
}

impl PermissionScope {
    pub fn is_cancelled(&self) -> bool {
        self.request.as_ref().is_some_and(CancelToken::is_cancelled)
            || self.document.as_ref().is_some_and(|doc| doc.strong_count() == 0)
    }

    /// The user put the question off: this document does not ask it again.
    pub fn put_off(&self, space: AddressSpace) {
        if let Some(doc) = self.document.as_ref().and_then(Weak::upgrade) {
            doc.put_off.fetch_or(1 << space as u8, Ordering::SeqCst);
        }
    }

    pub fn is_put_off(&self, space: AddressSpace) -> bool {
        self.document.as_ref().and_then(Weak::upgrade).is_some_and(|doc| doc.has_put_off(space))
    }
}

/// A request for permission, produced in the browser after resolution.
/// The renderer never supplies the stored decision or the address space.
pub trait Permission: Send + Sync {
    /// A Permissions API query must never trigger the connection prompt.
    /// None means there is no user decision yet.
    fn decision(&self, _origin: &str, _space: AddressSpace) -> Option<bool> { Some(false) }

    /// Speculation and retries after a grant can only consult existing
    /// decisions. The implementation must fail closed on cancellation.
    fn allows(&self, origin: &str, space: AddressSpace, may_prompt: bool, scope: &PermissionScope) -> bool;

    /// May a bare connection find out, before the user is asked, whether
    /// somebody serves there at all? Many pages look for an app that few have.
    fn may_probe(&self) -> bool { true }
}

/// Of one page, frames included: how many addresses it may look for with a
/// question ahead, and how many connections do so at once.
const MOST_PROBED: usize = 32;
const PROBES_AT_ONCE: usize = 2;
/// Of the whole browser, and how long one waits for its turn.
const ALL_PROBES_AT_ONCE: usize = 8;
const PROBE_TURN: Duration = Duration::from_secs(5);

/// The connections that only find out whether somebody serves at an address.
/// With no bounds a page could learn from them who is on the network.
#[derive(Default)]
struct Probes(Mutex<(usize, BTreeSet<SocketAddr>)>);

/// (Held while any [`Probes`] change.)
static ALL_PROBES: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

pub(crate) struct Probe(Arc<Probes>);

impl Probes {
    fn claim(self: &Arc<Self>, target: SocketAddr, gone: impl Fn() -> bool) -> Option<Probe> {
        let end = Instant::now() + PROBE_TURN;
        let mut all = ALL_PROBES.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if gone() || Instant::now() >= end { return None; }
            {
                let mut own = self.0.lock().unwrap_or_else(|e| e.into_inner());
                let (running, targets) = &mut *own;
                if targets.len() >= MOST_PROBED && !targets.contains(&target) { return None; }
                if *running < PROBES_AT_ONCE && *all < ALL_PROBES_AT_ONCE {
                    targets.insert(target);
                    *running += 1;
                    *all += 1;
                    return Some(Probe(self.clone()));
                }
            }
            all = ALL_PROBES.1.wait_timeout(all, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let mut all = ALL_PROBES.0.lock().unwrap_or_else(|e| e.into_inner());
        *all -= 1;
        self.0.0.lock().unwrap_or_else(|e| e.into_inner()).0 -= 1;
        ALL_PROBES.1.notify_all();
    }
}

#[derive(Clone, Debug)]
struct Document {
    origin: String,
    space: AddressSpace,
    /// Its origin is opaque: `origin` only says where its response came from,
    /// and no permission is for it.
    opaque: bool,
    local: bool,
    loopback: bool,
    /// The spaces whose question the user put off, one bit each. Shared with
    /// the blank windows and frames that act for this document.
    put_off: Arc<AtomicU8>,
}

impl Document {
    fn has_put_off(&self, space: AddressSpace) -> bool {
        self.put_off.load(Ordering::SeqCst) & (1 << space as u8) != 0
    }

    fn restricted(&self, restrictions: Restrictions) -> Self {
        Self {
            local: self.local && !restrictions.deny_local,
            loopback: self.loopback && !restrictions.deny_loopback,
            ..self.clone()
        }
    }
}

/// Browser-owned provenance of a document, shared by its loader clones
/// (including worker loaders). Each frame receives its own document cell.
#[derive(Clone, Default)]
pub struct LocalNetwork {
    document: Arc<RwLock<Option<Arc<Document>>>>,
    permission: Option<Arc<dyn Permission>>,
    restrictions: Restrictions,
    /// The service worker scripts this tab fetched and where each came from
    /// the last time. A registration lives as long as the tab's renderer, and
    /// so does this record.
    workers: Arc<Mutex<BTreeMap<String, AddressSpace>>>,
    /// The frames that share the document's loader, by the origin of their
    /// responses: where those came from. An origin seen in two spaces has the
    /// most public one. The next document starts with none.
    frames: Arc<Mutex<BTreeMap<String, AddressSpace>>>,
    /// Shared by a page and its frames; the next page starts with none.
    probes: Arc<Probes>,
    framed: bool,
}

/// More scripts (or origins of frames) than this from one tab, and none of
/// them says anything.
const MOST_WORKERS: usize = 256;

/// What stands for the user's own files, whose origin says nothing.
const FILES: &str = "file://";

/// The name a document's response goes by here.
fn source_name(url: &Url) -> Option<String> {
    if url.scheme == "file" { return Some(FILES.into()); }
    url.is_http().then(|| url.origin())
}

fn note(known: &Mutex<BTreeMap<String, AddressSpace>>, name: String, space: impl FnOnce(Option<AddressSpace>) -> AddressSpace) {
    let mut known = known.lock().unwrap_or_else(|e| e.into_inner());
    if known.len() >= MOST_WORKERS && !known.contains_key(&name) {
        known.values_mut().for_each(|space| *space = AddressSpace::Public);
    } else {
        let space = space(known.get(&name).copied());
        known.insert(name, space);
    }
}

impl std::fmt::Debug for LocalNetwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalNetwork").finish_non_exhaustive()
    }
}

impl LocalNetwork {
    pub fn new(permission: Arc<dyn Permission>) -> Self {
        Self { permission: Some(permission), ..Self::default() }
    }

    /// A frame starts with its owner's policy for its first navigation.
    /// Its own response must never replace that of the parent.
    pub fn child(&self) -> Self {
        Self {
            document: Arc::new(RwLock::new(self.current().map(Arc::new))),
            permission: self.permission.clone(),
            restrictions: self.restrictions,
            workers: Arc::default(),
            // (A frame of this document may be the one that asks for it.)
            frames: Arc::new(Mutex::new(self.frames.lock().unwrap_or_else(|e| e.into_inner()).clone())),
            probes: self.probes.clone(),
            framed: true,
        }
    }

    /// Apply to a loader clone. Restrictions travel down the frame tree
    /// without changing the owner or its other children.
    pub(crate) fn restrict(&mut self, restrictions: Restrictions) {
        self.restrictions.include(restrictions);
    }

    /// A new renderer starts the first navigation on behalf of the
    /// previous document. Keep the receiver's own prompt and lifetime.
    pub fn inherit(&self, parent: &Self) {
        let source = parent.current().map(Arc::new);
        self.replace(source);
    }

    fn replace(&self, document: Option<Arc<Document>>) {
        if !self.framed { self.probes.0.lock().unwrap_or_else(|e| e.into_inner()).1.clear(); }
        self.frames.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *self.document.write().unwrap_or_else(|e| e.into_inner()) = document;
    }

    fn current(&self) -> Option<Document> {
        self.document.read().ok()?.as_deref().map(|doc| doc.restricted(self.restrictions))
    }

    pub fn represents(&self, client: &Initiator) -> bool {
        matches!(client, Initiator::Page(url) if self.current().is_some_and(|d| !d.opaque && d.origin == url.origin()))
    }

    /// Whether this tab was given something `client` came with.
    pub fn knows(&self, client: &Initiator) -> bool {
        self.represents(client) || self.space_of(client).is_some()
    }

    /// Report a decision only for the current document and a feature
    /// enabled by its secure context and policy.
    pub fn decision(&self, origin: &str, target: AddressSpace) -> Option<bool> {
        let eligible = |doc: &Document| doc.origin == origin && match target {
            AddressSpace::Public => false,
            AddressSpace::Local => doc.local,
            AddressSpace::Loopback => doc.loopback,
        };
        let Some(doc) = self.current().filter(eligible) else { return Some(false) };
        self.permission.as_ref().map_or(Some(false), |p| p.decision(origin, target))
            .or_else(|| doc.has_put_off(target).then_some(false))
    }

    /// Called only on a trusted response, after the browser has checked
    /// framing, the ancestor chain and Permissions Policy. Missing evidence
    /// (e.g. a synthetic response) never establishes a local exemption.
    pub fn delivered(&self, url: &Url, peer: Option<Peer>, local: bool, loopback: bool) {
        self.establish(url, peer.map_or(AddressSpace::Public, Peer::space), local, loopback);
    }

    fn establish(&self, url: &Url, space: AddressSpace, local: bool, loopback: bool) {
        let doc = url.is_http().then(|| Document {
            origin: url.origin(),
            space,
            opaque: false,
            local: local && url.scheme == "https",
            loopback: loopback && url.scheme == "https",
            put_off: Arc::default(),
        });
        self.replace(doc.map(Arc::new));
    }

    /// The document is one of the user's own files: it is of this device.
    /// Only for a file the browser itself let the tab show.
    pub fn delivered_file(&self) {
        self.replace(Some(Arc::new(Document {
            origin: FILES.into(),
            space: AddressSpace::Loopback,
            opaque: true,
            local: false,
            loopback: false,
            put_off: Arc::default(),
        })));
    }

    /// The document's origin turned out opaque (a sandbox). It stays as local
    /// as its response, and can be given no permission.
    pub fn make_opaque(&self) {
        let mut document = self.document.write().unwrap_or_else(|e| e.into_inner());
        if let Some(doc) = document.as_deref().filter(|doc| !doc.opaque) {
            *document = Some(Arc::new(Document { opaque: true, local: false, loopback: false, ..doc.clone() }));
        }
    }

    /// A frame of the document was given the response at `url`.
    pub(crate) fn frame_delivered(&self, url: &Url, peer: Option<Peer>) {
        let Some(name) = source_name(url) else { return };
        let space = peer.map_or(AddressSpace::Public, Peer::space);
        note(&self.frames, name, |before| before.map_or(space, |before| before.min(space)));
    }

    /// The space of a client that is not the document itself, from what this
    /// tab was given: a frame's response, the document's for one without an
    /// origin of its own, or else the script of the worker that made it.
    fn space_of(&self, client: &Initiator) -> Option<AddressSpace> {
        let name = source_name(client.creator()?)?;
        let frame = self.frames.lock().unwrap_or_else(|e| e.into_inner()).get(&name).copied();
        let document = self.current().filter(|doc| matches!(client, Initiator::Opaque(_)) && doc.origin == name).map(|doc| doc.space);
        frame.into_iter().chain(document).min().or_else(|| self.known_worker_space(&name))
    }

    /// `client` was given the service worker script `url`. The script's own
    /// response decides the worker's address space (Service Workers, "Update":
    /// the worker's policy container is made from it), and each update decides
    /// anew. A public document that may reach a local address does not make a
    /// local worker of what it finds there: that would be more than the grant.
    pub(crate) fn worker_script(&self, client: &Initiator, url: &Url, peer: Option<Peer>) {
        let asker = match client {
            Initiator::Page(_) if self.represents(client) => self.current().map(|doc| doc.space),
            Initiator::Page(_) => self.space_of(client),
            _ => None,
        };
        let space = match (asker, peer) {
            (Some(asker), Some(peer)) if asker != AddressSpace::Public => peer.space(),
            _ => AddressSpace::Public,
        };
        note(&self.workers, url.without_fragment().to_string(), |_| space);
    }

    /// The address space of the service workers of `origin`. Which of them
    /// answered only the renderer knows: the most public one counts. Public
    /// too when none is known.
    pub fn worker_space(&self, origin: &str) -> AddressSpace {
        self.known_worker_space(origin).unwrap_or(AddressSpace::Public)
    }

    fn known_worker_space(&self, origin: &str) -> Option<AddressSpace> {
        self.workers.lock().unwrap_or_else(|e| e.into_inner()).iter()
            .filter(|(script, _)| Url::parse_absolute(script).is_some_and(|url| url.origin() == origin))
            .map(|(_, space)| *space).min()
    }

    /// The document at `url` came from a service worker, which may have made
    /// it itself: it has the worker's address space, or that of the answer the
    /// worker was given for this load if that is more public.
    pub fn delivered_by_worker(&self, url: &Url, answer: Option<AddressSpace>, local: bool, loopback: bool) {
        let space = answer.into_iter().fold(self.worker_space(&url.origin()), AddressSpace::min);
        self.establish(url, space, local, loopback);
    }

    pub fn forget_document(&self) {
        self.replace(None);
    }

    /// The load of a tab's own document, whoever asked for it: local network
    /// access does not cover those. Only the browser knows a request is one.
    pub(crate) fn main_navigation(&self, cancel: Option<&CancelToken>) -> Check {
        Check { source: Source::Main, ..self.request(&Initiator::default(), false, cancel) }
    }

    /// That load when a service worker makes the request. The worker reads
    /// the answer, so it goes by where its script came from (`redirected`: a
    /// public server sent the load here), or else as any other request.
    pub(crate) fn passed_on(&self, client: &Initiator, url: &Url, redirected: bool, cancel: Option<&CancelToken>) -> Check {
        let mut check = self.request(client, true, cancel);
        if !redirected && !matches!(check.source, Source::User) && self.worker_space(&url.origin()) != AddressSpace::Public {
            check.source = Source::Local;
        }
        check
    }

    /// Bind permissions to the origin that the browser actually loaded.
    /// Only a browser-issued navigation may speak on behalf of the user.
    pub(crate) fn request(&self, client: &Initiator, navigation: bool, cancel: Option<&CancelToken>) -> Check {
        let mut scope = PermissionScope { request: cancel.cloned(), document: None };
        let source = match client {
            Initiator::Browser if navigation => Source::User,
            Initiator::Opaque(Some(u)) if navigation && Initiator::is_browser_page(u) => Source::User,
            _ => {
                let current = self.document.read().ok().and_then(|doc| doc.clone());
                scope.document = current.as_ref().map(Arc::downgrade);
                match current.filter(|doc| !doc.opaque && matches!(client, Initiator::Page(url) if url.origin() == doc.origin)) {
                    Some(doc) if doc.space == AddressSpace::Public => Source::Web(doc.restricted(self.restrictions)),
                    Some(_) => Source::Local,
                    // (What a public frame of this renderer may ask for only
                    // the renderer knows: nothing, then.)
                    None if self.space_of(client).is_some_and(|space| space != AddressSpace::Public) => Source::Local,
                    None => Source::Unknown,
                }
            }
        };
        Check {
            source,
            permission: self.permission.clone(),
            scope,
            may_prompt: true,
            expected: None,
            probes: self.probes.clone(),
        }
    }
}

/// A snapshot of the initiator. It cannot change while the request waits
/// for DNS, an idle socket, another redirect, or a permission decision.
#[derive(Clone, Debug)]
enum Source {
    User,
    /// A tab's own document is loaded.
    Main,
    Local,
    Web(Document),
    Unknown,
}

#[derive(Clone)]
pub(crate) struct Check {
    source: Source,
    permission: Option<Arc<dyn Permission>>,
    scope: PermissionScope,
    may_prompt: bool,
    expected: Option<AddressSpace>,
    probes: Arc<Probes>,
}

pub(crate) const DENIED: &str = "Local network access denied";
/// Nobody serves at the address the user would have been asked about.
pub(crate) const NOBODY: &str = "connection refused";

/// A filtering resolver answers with "no address" for the hosts it blocks.
/// Nobody serves there: that is no question.
fn nowhere(peer: Peer) -> bool {
    matches!(peer, Peer::Address(ip) if ip.to_canonical().is_unspecified())
}

impl Check {
    pub(crate) fn quiet(mut self) -> Self {
        self.may_prompt = false;
        self
    }

    /// Only a site eligible for the permission can defer mixed-content
    /// blocking until the network layer has an actual address.
    pub(crate) fn mixed_target(&self, url: &Url, hint: Option<AddressSpace>) -> Option<AddressSpace> {
        let Source::Web(doc) = &self.source else { return None };
        if !doc.local || !matches!(url.scheme.as_str(), "http" | "ws") {
            return None;
        }
        (hint == Some(AddressSpace::Local) || (hint.is_none() && declared_local(url)))
            .then_some(AddressSpace::Local)
    }

    /// A mixed-content exception is conditional on the actual peer.
    pub(crate) fn expecting(mut self, expected: Option<AddressSpace>) -> Self {
        self.expected = expected;
        self
    }

    pub(crate) fn matches(&self, peer: impl Into<Peer>) -> bool {
        self.expected.is_none_or(|space| peer.into().space() == space)
    }

    /// Unattributed pooled sockets cannot be used in a protected request.
    pub(crate) fn permits_peer(&self, peer: Option<Peer>) -> bool {
        peer.is_some_and(|peer| self.allows(peer))
    }

    pub(crate) fn allows(&self, peer: impl Into<Peer>) -> bool {
        let peer = peer.into();
        if !self.matches(peer) || self.scope.request.as_ref().is_some_and(CancelToken::is_cancelled) {
            return false;
        }
        let space = peer.space();
        if space == AddressSpace::Public { return true; }
        if self.scope.is_cancelled() { return false; }
        match &self.source {
            Source::User | Source::Main | Source::Local => true,
            Source::Unknown => false,
            Source::Web(doc) => {
                let allowed = if space == AddressSpace::Local { doc.local } else { doc.loopback };
                let may_prompt = self.may_prompt && !nowhere(peer) && !doc.has_put_off(space);
                allowed && self.permission.as_ref().is_some_and(|p| {
                    p.allows(&doc.origin, space, may_prompt, &self.scope)
                }) && !self.scope.is_cancelled()
            }
        }
    }

    /// Whether `allows` would put a question to the user, one that waits for
    /// somebody to serve at the address.
    pub(crate) fn asks_about(&self, peer: impl Into<Peer>) -> bool {
        let peer = peer.into();
        let Source::Web(doc) = &self.source else { return false };
        let space = peer.space();
        let eligible = match space {
            AddressSpace::Public => false,
            AddressSpace::Local => doc.local,
            AddressSpace::Loopback => doc.loopback,
        };
        eligible && self.may_prompt && self.matches(peer) && !self.gone() && !nowhere(peer) && !doc.has_put_off(space)
            && self.permission.as_ref().is_some_and(|p| p.may_probe() && p.decision(&doc.origin, space).is_none())
    }

    pub(crate) fn gone(&self) -> bool {
        self.scope.is_cancelled()
    }

    /// A turn to look for somebody at `target`, while the page is there.
    pub(crate) fn probe(&self, target: SocketAddr) -> Option<Probe> {
        self.probes.claim(target, || self.gone())
    }

    /// An address typed into the browser authorizes the initial load.
    /// Once a public response sends it elsewhere, that server must have
    /// permission to reach a local target, even on a renderer handoff.
    pub(crate) fn redirected(&mut self, from: &Url, peer: Option<Peer>) -> bool {
        if matches!(self.source, Source::User) && peer.is_none_or(|peer| peer.space() == AddressSpace::Public) {
            self.source = Source::Web(Document {
                origin: from.origin(),
                space: AddressSpace::Public,
                opaque: false,
                local: from.scheme == "https",
                loopback: from.scheme == "https",
                put_off: Arc::default(),
            });
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use AddressSpace::*;

    fn ip(value: &str) -> IpAddr { value.parse().unwrap() }
    fn at(value: &str) -> Option<Peer> { Some(value.parse().unwrap()) }
    fn url(value: &str) -> Url { Url::parse_absolute(value).unwrap() }

    #[test]
    fn classifies_the_endpoint_including_mapped_ipv4_and_prefix_edges() {
        for (want, addrs) in [
            (Loopback, &["127.255.255.255", "0.0.0.0", "198.18.0.1", "198.19.255.255", "::1", "::", "::ffff:127.0.0.1"][..]),
            (Local, &["0.0.0.1", "10.0.0.1", "100.64.0.1", "100.127.255.255", "169.254.1.1",
                "172.16.0.1", "172.31.255.255", "192.168.1.8", "::ffff:192.168.1.1", "64:ff9b::a00:1",
                "2002:c0a8:101::1", "fc00::1", "fdff::", "fe80::", "febf::1", "fec0::1", "feff::1", "2001:db8::1", "3fff:fff::1"][..]),
            (Public, &["100.63.255.255", "100.128.0.0", "172.15.255.255", "172.32.0.0", "198.20.0.1",
                "192.0.2.1", "::ffff:192.0.2.1", "fe7f::1", "3fff:1000::1", "2001:db9::1"][..]),
        ] {
            for addr in addrs {
                assert_eq!(AddressSpace::of(ip(addr)), want, "{addr}");
            }
        }
    }

    struct Grant(AtomicBool);
    impl Permission for Grant {
        fn allows(&self, origin: &str, space: AddressSpace, _: bool, _: &PermissionScope) -> bool {
            origin == "https://page.test" && space == Local && self.0.load(SeqCst)
        }
    }

    #[test]
    fn the_source_is_the_loaded_document_and_grants_can_be_revoked() {
        let grants = Arc::new(Grant(AtomicBool::new(true)));
        let policy = LocalNetwork::new(grants.clone());
        let page = url("https://page.test/path");
        let target = ip("10.0.0.5");
        let check = || policy.request(&Initiator::of(&page), false, None);
        assert!(!check().allows(target));
        policy.delivered(&page, at("192.0.2.1"), true, true);
        let earlier = check();
        assert!(earlier.allows(target));
        assert!(!earlier.allows(ip("::1")));
        grants.0.store(false, SeqCst);
        assert!(!earlier.allows(target));
        policy.delivered(&page, Some(target.into()), false, false);
        assert!(check().allows(ip("::1")));
        assert!(!policy.request(&Initiator::Browser, false, None).allows(target));
        assert!(!policy.request(&Initiator::of(&url("https://other.test")), false, None).allows(target));
        let frame = policy.child();
        frame.delivered(&page, at("192.0.2.1"), true, true);
        assert!(!frame.request(&Initiator::of(&page), false, None).allows(target));
        assert!(check().allows(target));
        let local = check();
        policy.forget_document();
        assert!(!check().allows(target));
        assert!(!local.allows(target));
    }

    #[test]
    fn a_restricted_loader_and_its_workers_cannot_use_the_owners_grant() {
        let mut owner = crate::Fetcher::isolated();
        let authority = LocalNetwork::new(Arc::new(Grant(AtomicBool::new(true))));
        let page = url("https://page.test/");
        let client = Initiator::of(&page);
        authority.delivered(&page, at("192.0.2.1"), true, true);
        owner.local_network = Some(authority);
        let mut child = owner.clone();
        child.restrict_local_network(Restrictions { deny_local: true, deny_loopback: false });
        let mut worker = child.clone();
        worker.restrict_local_network(Restrictions { deny_local: false, deny_loopback: true });
        let request = |f: &crate::Fetcher| f.local_network.as_ref().unwrap().request(&client, false, None);
        let local = ip("10.0.0.8");
        assert!(request(&owner).allows(local));
        assert!(!request(&child).allows(local));
        assert!(!request(&worker).allows(local));
        assert!(request(&worker).allows(ip("192.0.2.2")));
        assert!(request(&child).mixed_target(&url("http://10.0.0.8/"), None).is_none());
        let replacement = LocalNetwork::new(Arc::new(Grant(AtomicBool::new(true))));
        replacement.inherit(child.local_network.as_ref().unwrap());
        assert!(!replacement.request(&client, false, None).allows(local));
        assert!(request(&owner).allows(local));
    }

    #[test]
    fn permission_answer_cannot_outlive_a_same_origin_document_replacement() {
        struct Replace(RwLock<Option<LocalNetwork>>);
        impl Permission for Replace {
            fn allows(&self, _: &str, _: AddressSpace, may_prompt: bool, scope: &PermissionScope) -> bool {
                assert!(may_prompt && !scope.is_cancelled());
                let tab = self.0.write().unwrap().take().unwrap();
                tab.delivered(&url("https://page.test/reload"), at("192.0.2.3"), true, true);
                assert!(scope.is_cancelled());
                true
            }
        }
        let asker = Arc::new(Replace(RwLock::new(None)));
        let tab = LocalNetwork::new(asker.clone());
        *asker.0.write().unwrap() = Some(tab.clone());
        let page = url("https://page.test/");
        tab.delivered(&page, at("192.0.2.1"), true, true);
        let frame = tab.child();
        let other = LocalNetwork::default();
        other.inherit(&tab);
        let request = tab.request(&Initiator::of(&page), false, None);
        assert!(!request.allows(ip("192.168.1.1")));
        assert!(request.scope.is_cancelled());
        assert!(request.allows(ip("192.0.2.1"))); // Public keepalive.
        assert!(frame.represents(&Initiator::of(&page)));
        assert!(other.represents(&Initiator::of(&page)));
    }

    #[test]
    fn a_host_blocked_by_the_resolver_is_no_question_for_the_user() {
        struct Asks(AtomicBool);
        impl Permission for Asks {
            fn allows(&self, _: &str, _: AddressSpace, may_prompt: bool, _: &PermissionScope) -> bool {
                self.0.fetch_or(may_prompt, SeqCst);
                false
            }
        }
        let asks = Arc::new(Asks(AtomicBool::new(false)));
        let policy = LocalNetwork::new(asks.clone());
        let page = url("https://page.test/");
        policy.delivered(&page, at("192.0.2.1"), true, true);
        let check = policy.request(&Initiator::of(&page), false, None);
        for nowhere in ["0.0.0.0", "::", "::ffff:0.0.0.0"] {
            assert!(!check.allows(ip(nowhere)));
        }
        assert!(!asks.0.load(SeqCst));
        assert!(!check.allows(ip("127.0.0.1")));
        assert!(asks.0.load(SeqCst));
    }

    #[test]
    fn behind_a_proxy_only_what_the_host_says_is_known() {
        let policy = LocalNetwork::new(Arc::new(Grant(AtomicBool::new(false))));
        let page = url("https://page.test/");
        policy.delivered(&page, Some(Peer::behind_proxy("page.test")), true, true);
        let check = policy.request(&Initiator::of(&page), false, None);
        for (host, space) in [("site.test", Public), ("192.0.2.8", Public), ("10.0.0.5", Local), ("[fd00::2]", Local),
            ("printer.local", Local), ("Printer.LOCAL.", Local), ("localhost", Loopback), ("a.localhost", Loopback), ("[::1]", Loopback)] {
            let peer = Peer::behind_proxy(host);
            assert_eq!(peer.space(), space, "{host}");
            assert_eq!(check.allows(peer), space == Public, "{host}");
            assert_eq!(peer.to_string().parse(), Ok(peer));
        }
        assert!("proxy:other".parse::<Peer>().is_err());
        // Without a proxy such an answer describes nothing.
        assert!(!Peer::behind_proxy("localhost").still_describes(&url("https://localhost/")));
        assert!(at("127.0.0.1").unwrap().still_describes(&url("https://localhost/")));
    }

    #[test]
    fn a_document_from_a_worker_has_the_address_space_of_its_script() {
        let policy = LocalNetwork::new(Arc::new(Grant(AtomicBool::new(false))));
        let (page, script) = (url("https://page.test/"), url("https://page.test/sw.js#x"));
        let client = Initiator::of(&page);
        let local = || policy.request(&client, false, None).allows(ip("::1"));
        // Unknown: public, which may ask for what it may have.
        policy.delivered_by_worker(&page, None, true, true);
        assert!(!local() && policy.represents(&client));
        policy.delivered(&page, at("10.0.0.5"), false, false);
        policy.worker_script(&client, &script, at("10.0.0.5"));
        for (answer, stays) in [(None, true), (Some(Local), true), (Some(Loopback), true), (Some(Public), false)] {
            policy.delivered(&page, at("10.0.0.5"), false, false);
            policy.delivered_by_worker(&page, answer, false, false);
            assert_eq!(local(), stays, "{answer:?}");
        }
        // Not for another origin, another tab, or a frame.
        assert_eq!(policy.worker_space("https://page.test:8443"), Public);
        assert_eq!(policy.child().worker_space("https://page.test"), Public);
        // One of two is public, then an update comes from a public address.
        policy.delivered(&page, at("10.0.0.5"), false, false);
        let other = url("https://page.test/other.js");
        policy.worker_script(&client, &other, at("192.0.2.1"));
        assert_eq!(policy.worker_space("https://page.test"), Public);
        policy.worker_script(&client, &other, at("10.0.0.5"));
        assert_eq!(policy.worker_space("https://page.test"), Local);
        policy.worker_script(&client, &script, at("192.0.2.1"));
        policy.delivered_by_worker(&page, None, false, false);
        assert!(!local());
        // A public page's grant, or a script asked for by somebody else, makes
        // no local worker.
        policy.worker_script(&client, &script, at("10.0.0.5"));
        assert_eq!(policy.worker_space("https://page.test"), Public);
        policy.delivered(&page, at("10.0.0.5"), false, false);
        policy.worker_script(&Initiator::of(&url("https://b.test/")), &script, at("10.0.0.5"));
        assert_eq!(policy.worker_space("https://page.test"), Public);
        policy.worker_script(&client, &script, at("10.0.0.5"));
        assert_eq!(policy.worker_space("https://page.test"), Local);
        for n in 0..MOST_WORKERS { policy.worker_script(&client, &url(&format!("https://page.test/{n}.js")), at("10.0.0.5")); }
        assert_eq!(policy.worker_space("https://page.test"), Public, "too many to say");
    }

    #[test]
    fn a_client_that_is_not_the_document_goes_by_the_response_it_came_with() {
        let policy = LocalNetwork::new(Arc::new(Grant(AtomicBool::new(true))));
        let (page, frame) = (url("https://page.test/a"), url("https://frame.test/b"));
        let opaque = |url: &Url| Initiator::Opaque(Some(url.clone()));
        let local = |by: &LocalNetwork, client: &Initiator| by.request(client, false, None).allows(ip("10.0.0.5"));
        policy.delivered(&page, at("10.0.0.1"), true, true);
        assert!(local(&policy, &opaque(&page)), "a sandboxed document of the page's address");
        assert!(!local(&policy, &Initiator::of(&frame)) && !local(&policy, &opaque(&frame)), "not seen");
        assert!(!local(&policy, &Initiator::Opaque(None)));
        policy.frame_delivered(&frame, at("10.0.0.2"));
        assert!(local(&policy, &Initiator::of(&frame)) && local(&policy, &opaque(&frame)));
        assert!(local(&policy.child(), &Initiator::of(&frame)), "a frame of the frame");
        assert!(!policy.represents(&Initiator::of(&frame)));
        // Its service worker is as local as it is.
        policy.worker_script(&Initiator::of(&frame), &url("https://frame.test/sw.js"), at("10.0.0.2"));
        assert_eq!(policy.worker_space("https://frame.test"), Local);
        policy.frame_delivered(&frame, at("192.0.2.1"));
        policy.frame_delivered(&frame, at("10.0.0.2"));
        assert!(!local(&policy, &Initiator::of(&frame)) && !local(&policy, &opaque(&frame)), "the most public one");
        // The next document knows nothing of the frames before it.
        policy.frame_delivered(&url("https://other.test/"), at("10.0.0.2"));
        policy.delivered(&page, at("192.0.2.1"), true, true);
        assert!(!local(&policy, &Initiator::of(&url("https://other.test/"))));
        // A permission is the origin's: an opaque one has none.
        assert!(local(&policy, &Initiator::of(&page)) && !local(&policy, &opaque(&page)));
        policy.make_opaque();
        assert!(!local(&policy, &Initiator::of(&page)) && !local(&policy, &opaque(&page)));
        assert!(!policy.represents(&Initiator::of(&page)));
        policy.delivered(&page, at("10.0.0.1"), true, true);
        policy.make_opaque();
        assert!(local(&policy, &opaque(&page)) && !local(&policy, &Initiator::of(&page)));
        let file = url("file:///home/a.html");
        assert!(!local(&policy, &opaque(&file)));
        policy.delivered_file();
        assert!(local(&policy, &opaque(&file)) && !local(&policy, &opaque(&page)) && !local(&policy, &Initiator::Opaque(None)));
    }

    #[test]
    fn a_load_a_worker_passes_on_goes_by_its_script() {
        let policy = LocalNetwork::new(Arc::new(Grant(AtomicBool::new(false))));
        let (page, own) = (url("https://page.test/"), url("https://device.test/x"));
        let passes = |redirected| policy.passed_on(&Initiator::of(&page), &own, redirected, None).allows(ip("10.0.0.5"));
        assert!(!passes(false), "no script is known");
        policy.delivered(&own, at("10.0.0.5"), true, true);
        policy.worker_script(&Initiator::of(&own), &url("https://device.test/sw.js"), at("10.0.0.5"));
        assert!(passes(false) && !passes(true));
        policy.worker_script(&Initiator::of(&own), &url("https://device.test/sw.js"), at("192.0.2.1"));
        assert!(!passes(false));
        assert!(policy.passed_on(&Initiator::Browser, &own, false, None).allows(ip("10.0.0.5")));
    }

    #[test]
    fn a_question_put_off_is_not_asked_again_by_the_same_document() {
        struct Asks(AtomicBool);
        impl Permission for Asks {
            fn decision(&self, _: &str, _: AddressSpace) -> Option<bool> { None }
            fn allows(&self, _: &str, space: AddressSpace, may_prompt: bool, scope: &PermissionScope) -> bool {
                if may_prompt {
                    self.0.store(true, SeqCst);
                    scope.put_off(space);
                }
                false
            }
        }
        let asks = Arc::new(Asks(AtomicBool::new(false)));
        let policy = LocalNetwork::new(asks.clone());
        let page = url("https://page.test/");
        policy.delivered(&page, at("192.0.2.1"), true, true);
        let asked = |by: &LocalNetwork, to: &str| {
            assert!(!by.request(&Initiator::of(&page), false, None).allows(ip(to)));
            asks.0.swap(false, SeqCst)
        };
        assert_eq!(policy.decision("https://page.test", Local), None);
        assert!(asked(&policy, "10.0.0.5"));
        assert!(!asked(&policy, "10.0.0.6") && !asked(&policy.child(), "10.0.0.5"));
        assert_eq!(policy.decision("https://page.test", Local), Some(false));
        assert!(asked(&policy, "127.0.0.1"), "another kind of target");
        policy.delivered(&page, at("192.0.2.1"), true, true);
        assert!(asked(&policy, "10.0.0.5"), "a new document");
    }

    #[test]
    fn ws_local_names_only_defer_mixed_content_until_the_peer_is_known() {
        let policy = LocalNetwork::new(Arc::new(Grant(AtomicBool::new(true))));
        let page = url("https://page.test/");
        policy.delivered(&page, at("192.0.2.1"), true, true);
        let check = policy.request(&Initiator::of(&page), false, None);
        for name in ["ws://device.local./", "ws://10.2.3.4/", "ws://[fd00::2]/"] {
            let expected = check.mixed_target(&url(name), None);
            assert_eq!(expected, Some(Local));
            let socket = check.clone().expecting(expected);
            assert!(socket.allows(ip("10.2.3.4")));
            assert!(!socket.allows(ip("192.0.2.1")));
            assert!(!socket.allows(ip("::1")));
        }
        assert_eq!(check.mixed_target(&url("ws://local.test/"), None), None);
        policy.delivered(&page, at("192.0.2.1"), false, true);
        let restricted = policy.request(&Initiator::of(&page), false, None);
        assert_eq!(restricted.mixed_target(&url("ws://device.local/"), None), None);
    }

    #[test]
    fn no_insecure_or_undelegated_prompt_and_no_guessing_from_the_name() {
        struct NoPrompt;
        impl Permission for NoPrompt {
            fn allows(&self, _: &str, _: AddressSpace, _: bool, _: &PermissionScope) -> bool {
                panic!("unexpected permission request")
            }
        }
        let policy = LocalNetwork::new(Arc::new(NoPrompt));
        for (name, enabled) in [("http://insecure.test/", true), ("https://disabled.test/", false)] {
            let page = url(name);
            policy.delivered(&page, at("192.0.2.1"), enabled, enabled);
            let request = policy.request(&Initiator::of(&page), false, None);
            assert!(request.allows(ip("192.0.2.1")));
            assert!(!request.allows(ip("169.254.2.3")));
            assert!(!request.allows(ip("::1")));
        }
        let mut typed = policy.request(&Initiator::Browser, true, None);
        assert!(typed.allows(ip("::1")));
        typed.redirected(&url("http://page.test/"), at("192.0.2.1"));
        assert!(!typed.allows(ip("::1")));
        assert!(!typed.expecting(Some(Local)).allows(ip("192.0.2.1")));
    }
}
