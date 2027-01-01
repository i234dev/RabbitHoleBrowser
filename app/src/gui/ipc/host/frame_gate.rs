//! Renderer network boundary. A browser-issued embedded load
//! is one-use and carries no authority to open a tab or start a download.
//! Local frame redirects stop before the first foreign hop.

use rabbithole_engine::net::Initiator;
use super::{lock, policy::{NetPlan, Scope}, FetchError, Request, ToContent, Url};
use crate::gui::ipc::embedding::{self, Embedding, Sender};
use rabbithole_engine::script::WindowPolicy;
use rabbithole_engine::{FeatureSet, ALL_FEATURES};
use rabbithole_engine::net::{cors, mime::is_http_token, Destination, RedirectHandoff, RequestMode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

fn denied() -> FetchError {
    FetchError::Other("navigation refused by the browser".into())
}

/// Only NavWatch can report an HTTP redirect, directly to the browser
/// event sink. An ordinary renderer navigation starts a new chain.
pub(super) fn renderer_event_allowed(msg: &super::FromContent) -> bool {
    !matches!(msg, super::FromContent::Navigate { request, .. } | super::FromContent::OpenTab(request)
        | super::FromContent::NavigateTop(request) if request.navigation_redirect.is_some())
}

/// Downloads are handled by the browser. The browser also owns the full
/// exception lists. Page code needs only the policies for its site.
pub(super) fn settings_for_site(mut settings: super::ContentSettings, key: Option<&str>) -> super::ContentSettings {
    let site = key.and_then(|key| key.strip_prefix("https://").or_else(|| key.strip_prefix("http://")));
    settings.download_dir.clear();
    settings.adblock_allowed.retain(|allowed| Some(allowed.as_str()) == site);
    settings.autoplay_allowed.retain(|allowed| Some(allowed.as_str()) == site);
    settings.overlays.retain(|chosen, _| Some(chosen.as_str()) == site);
    settings.consent.sites.retain(|host, _| {
        site.is_some_and(|s| rabbithole_engine::net::site_of(host) == s)
    });
    settings
}

// One document per embedded epoch. A response belongs to exactly one
// outstanding browser-issued navigation. Stop and shutdown revoke it.
#[derive(Default)]
enum Grant {
    #[default]
    Idle,
    Requested(Box<Request>),
    Fetching,
    Approved(Url),
}

pub(super) struct EmbeddedTab {
    params: Embedding,
    grant: Mutex<Grant>,
    /// The permissions policy of the approved document. Nothing until then.
    document: Mutex<Sender>,
    fullscreen: AtomicBool,
}

/// The joined `Permissions-Policy` header, as the engine reads it.
fn policy_header(headers: &[(String, String)]) -> Option<String> {
    let values: Vec<&str> = headers.iter().filter(|(name, _)| name.eq_ignore_ascii_case("permissions-policy")).map(|(_, v)| v.as_str()).collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// What a delivered document's headers say.
#[derive(Clone, Default)]
struct Header {
    permissions: Option<String>,
    window: WindowPolicy,
    /// It goes to a file: no document comes of it.
    saved: bool,
}

/// The browser's record of a top-level tab's policy headers: what it delivered
/// last, and what the committed document came with.
#[derive(Default)]
pub(super) struct DocumentPolicy {
    delivered: Option<(Url, Header)>,
    committed: Option<(String, Header)>,
    /// The document of `delivered` has said that it is there.
    announced: bool,
    /// Some document has committed here, whatever it was.
    started: bool,
}

impl DocumentPolicy {
    fn delivered(&mut self, url: &Url, headers: &[(String, String)]) {
        let named = |name: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
        let saved = rabbithole_engine::is_download(named("content-disposition"), named("content-type").unwrap_or(""));
        self.announced = false;
        self.delivered = Some((url.clone(), Header { permissions: policy_header(headers), window: WindowPolicy::from_headers(headers, url), saved }));
    }

    /// What a window that the document now starting at `url` opens takes from
    /// it, as far as the browser knows: by the same rules as [`Self::commit`],
    /// which comes after.
    pub(super) fn window(&mut self, url: &Url) -> WindowPolicy {
        self.announced |= !url.is_blank_document();
        match &self.delivered {
            Some((_, header)) if !header.saved => header.window.clone(),
            _ => self.committed.as_ref().filter(|(known, _)| *known == url.origin()).map(|(_, header)| header.window.clone()).unwrap_or_default(),
        }
    }

    /// What the document that now asks for a window has at least, for one that
    /// does not say it is there. Until it says so it may be the one delivered
    /// last or the one before: both count.
    pub(super) fn asking(&self) -> WindowPolicy {
        let mut out = WindowPolicy::default();
        if self.delivered.is_some() && self.announced { return out; }
        let delivered = self.delivered.as_ref().map(|(_, header)| header).filter(|header| !header.saved);
        for header in self.committed.iter().map(|(_, header)| header).chain(delivered) {
            // (A `<meta>` may have changed the referrer policy since.)
            out.add(WindowPolicy { referrer: None, ..header.window.clone() });
        }
        out
    }

    /// A document delivered since the last commit is this one, whatever the
    /// renderer calls it. Without one (service worker, generated page) a
    /// same-origin document keeps the header, another origin has none.
    /// Only the first blank in a browser-reserved popup may keep the
    /// creator's network provenance without a response of its own.
    pub(super) fn commit(&mut self, url: &Url, initial_blank: bool) -> bool {
        let origin = url.origin();
        let first = !std::mem::replace(&mut self.started, true);
        let inherited = initial_blank && first && self.delivered.is_none() && url.is_blank_document();
        let network_response = self.delivered.as_ref().is_some_and(|(source, _)| source.origin() == origin);
        self.committed = match self.delivered.take() {
            Some((_, header)) if !header.saved => Some((origin, header)),
            // (A file that was saved since says nothing of this document.)
            _ => self.committed.take().filter(|(known, _)| *known == origin),
        };
        inherited || network_response
    }

    /// A top-level document has no containers: all features are its to pass
    /// on, as far as its header goes.
    pub(super) fn sender(&self) -> Sender {
        Sender { granted: ALL_FEATURES, header: self.committed.as_ref().and_then(|(_, header)| header.permissions.clone()) }
    }
}

impl EmbeddedTab {
    pub(super) fn new(params: Embedding) -> Self {
        Self { params, grant: Mutex::default(), document: Mutex::default(), fullscreen: AtomicBool::new(false) }
    }

    pub(super) fn origin_sandboxed(&self) -> bool {
        self.params.origin_sandboxed
    }

    pub(super) fn top(&self) -> Option<Url> {
        self.params.ancestors.last().and_then(|origin| embedding::origin_url(origin))
    }

    pub(super) fn note_sent(&self, msg: &ToContent) {
        let next = match msg {
            ToContent::Navigate { request, .. } => Grant::Requested(Box::new(request.clone())),
            ToContent::Stop | ToContent::Shutdown => Grant::Idle,
            _ => return,
        };
        *lock(&self.grant) = next;
    }

    /// The renderer supplies only the correlation. Use the complete
    /// browser-issued request, including method, body and initiator.
    fn authorized(&self, req: &Request) -> Result<Request, FetchError> {
        let mut grant = lock(&self.grant);
        let Grant::Requested(p) = &*grant else { return Err(denied()) };
        if p.url != req.url || p.method != req.method || p.dest != Destination::IFrame || p.dest != req.dest {
            return Err(denied());
        }
        let Grant::Requested(request) = std::mem::replace(&mut *grant, Grant::Fetching) else { unreachable!() };
        Ok(*request)
    }

    pub(super) fn guard_redirects(&self, req: &mut Request) {
        let policy = self.params.frame_policy.clone();
        let owner = self.params.ancestors[0].clone();
        let Some(redirect) = req.redirect_handoff.take() else { return };
        req.redirect_handoff = Some(RedirectHandoff(Arc::new(move |next| {
            // (Nothing is shown in the frame: its policy has no say.)
            if next.request.url.leaves_browser() { return crate::gui::app_links::taken(&next.request.url) && (redirect.0)(next); }
            !embedding::clean_url(&next.request.url)
                || !rabbithole_engine::allows_frame_target(&policy, &owner, &next.request.url, true)
                || (redirect.0)(next)
        })));
    }

    pub(super) fn sender(&self) -> Sender {
        lock(&self.document).clone()
    }

    /// May the approved document cover the screen?
    pub(super) fn may_fullscreen(&self) -> bool {
        self.fullscreen.load(Ordering::Relaxed)
    }

    /// Decide what the frames above give the document at `url`, from the
    /// browser's record of the owner and its report of the frame elements.
    fn delegate(&self, url: &Url, headers: &[(String, String)]) -> FeatureSet {
        let delegation = &self.params.delegation;
        let origin = if self.origin_sandboxed() { "null".to_owned() } else { url.origin() };
        let granted = rabbithole_engine::delegated_features(delegation.owner.granted, delegation.owner.header.as_deref(),
            &delegation.containers, &self.params.ancestors, &origin);
        let header = policy_header(headers);
        let own = rabbithole_engine::own_features(granted, header.as_deref(), &origin);
        let fullscreen = rabbithole_engine::feature_bit("fullscreen").is_some_and(|(bit, _)| own & bit != 0);
        self.fullscreen.store(fullscreen, Ordering::Relaxed);
        *lock(&self.document) = Sender { granted, header };
        granted
    }

    fn approve(&self, url: &Url, headers: &[(String, String)]) -> Result<FeatureSet, FetchError> {
        let valid = embedding::clean_url(url)
            && rabbithole_engine::allows_frame_target(&self.params.frame_policy, &self.params.ancestors[0], url, true)
            && rabbithole_engine::allows_frame_response(url, headers, &self.params.ancestors, self.origin_sandboxed());
        let mut grant = lock(&self.grant);
        if !matches!(&*grant, Grant::Fetching) { return Err(denied()); }
        if !valid {
            *grant = Grant::Idle;
            return Err(denied());
        }
        *grant = Grant::Approved(url.clone());
        Ok(self.delegate(url, headers))
    }

    pub(super) fn take_commit(&self, url: &Url) -> bool {
        let Grant::Approved(approved) = std::mem::take(&mut *lock(&self.grant)) else { return false };
        embedding::clean_url(url) && approved.without_fragment() == url.without_fragment()
    }
}

pub(super) fn authorized_request(
    process: &super::Process,
    tab: Option<&super::TabEntryRef>,
    main: bool,
    req: Request,
) -> Result<Request, FetchError> {
    if !main { return Ok(req); }
    let entry = &tab.ok_or_else(denied)?.entry;
    match (&entry.embedded, process.partition) {
        (Some(child), Some(partition)) if child.params.partition == partition => child.authorized(&req),
        (None, None) if req.dest == Destination::Document => Ok(req),
        _ => Err(denied()),
    }
}

/// Treat the renderer as an untrusted source of HTTP syntax even for
/// browser-initiated downloads. Validate before any transport sees the data.
pub(super) fn clean_transport(plan: &mut NetPlan) -> Result<(), FetchError> {
    let req = &mut plan.request;
    let field = |value: &[u8]| value.iter().copied().all(|b| (b >= 32 && b != 127) || b == b'\t');
    if !embedding::clean_url(&req.url)
        || ["CONNECT", "TRACE", "TRACK"].iter().any(|m| req.method.eq_ignore_ascii_case(m))
        || req.headers.iter().any(|(name, value)| !is_http_token(name) || !field(value.as_bytes()))
        || req.body.as_ref().is_some_and(|b| b.content_type.bytes().any(|b| b < 32 || b == 127)) {
        return Err(denied());
    }
    req.headers.retain(|(name, _)| !cors::is_forbidden_request_header(name)
        && (plan.credentials || !name.eq_ignore_ascii_case("authorization")));
    Ok(())
}

/// A WebSocket handshake has no CORS response check. Do not send an
/// unrelated site's Origin, even on a connection without credentials.
pub(super) fn socket_allowed(scope: &Scope, url: &Url, protocols: &[String], client: &Initiator) -> bool {
    url.username.is_empty() && url.password.is_empty() && url.fragment.is_none() && url.is_canonical()
        && !url.port.is_some_and(rabbithole_engine::net::url::is_bad_port)
        && protocols.iter().all(|protocol| is_http_token(protocol))
        && (!scope.is_opaque_frame() || matches!(client, Initiator::Opaque(_)))
        && client.creator().is_some_and(|origin| embedding::clean_url(origin) && scope.allows_navigation(origin))
}

pub(super) struct Boundary {
    scope: Scope,
    navigation: bool,
    main: bool,
    moved: Arc<Mutex<Option<Url>>>,
    /// The request was for an opaque client that named nobody the process
    /// may speak for.
    pub(super) renamed_opaque: bool,
}

impl Boundary {
    pub(super) fn install(scope: Scope, plan: &mut NetPlan, main: bool) -> Result<Self, FetchError> {
        #[cfg(test)]
        if !scope.restrict {
            // The unbound broker fixtures never have a site to check.
            return Ok(Self { scope, navigation: false, main: false, moved: Arc::default(), renamed_opaque: false });
        }
        clean_transport(plan)?;
        let req = &mut plan.request;
        let navigation = req.dest.is_navigation();
        let moved = Arc::new(Mutex::new(None));
        let mut renamed_opaque = false;
        if !navigation && req.mode == Some(RequestMode::Navigate) { return Err(denied()); }
        if navigation {
            // An opaque document cannot load a second local document.
            // Every real navigation goes back through the browser's tree.
            if (scope.is_opaque_frame() && (!main || req.dest != Destination::IFrame))
                || !scope.allows_navigation(&req.url)
                || (main && req.dest == Destination::IFrame && req.redirect_handoff.is_none()) {
                return Err(denied());
            }
            if req.redirect_handoff.is_none() {
                let allowed = scope.clone();
                let captured = moved.clone();
                let frame = matches!(req.dest, Destination::Frame | Destination::IFrame);
                let get = req.method == "GET" && req.body.is_none();
                req.redirect_handoff = Some(RedirectHandoff(Arc::new(move |next| {
                    let url = &next.request.url;
                    if url.leaves_browser() {
                        let app = frame && crate::gui::app_links::taken(url);
                        if app { *lock(&captured) = Some(url.clone()); }
                        return app;
                    }
                    if allowed.hosts(url) && embedding::clean_url(url) { return false; }
                    if frame && get && next.request.method == "GET" && next.request.body.is_none()
                        && embedding::clean_url(url) {
                        *lock(&captured) = Some(url.clone());
                    }
                    true
                })));
            }
        } else if scope.is_opaque_frame() {
            // plan_net has already set the opaque client and removed the
            // referrer. Keep user information out of redirect URLs as well.
            req.redirect_handoff = Some(RedirectHandoff(Arc::new(|next| !embedding::clean_url(&next.request.url))));
        } else {
            // A foreign, forged initiator must not turn a cross-site response
            // into a same-origin one for either CORS or ORB.
            let valid = |url: &Url| embedding::clean_url(url) && scope.hosts(url);
            // An opaque client stays opaque; only its attribution changes.
            // (The process of the user's files has no other name than theirs.)
            let file = matches!(req.client(), Initiator::Opaque(Some(url)) if url.scheme == "file") && super::policy::allow_file(&scope);
            if !file && !req.client().creator().is_some_and(valid) {
                renamed_opaque = !matches!(req.client(), Initiator::Page(_));
                let client = match (req.client(), scope.primary_url()) {
                    (Initiator::Page(_), Some(primary)) => Initiator::of(&primary),
                    (_, primary) => Initiator::Opaque(primary),
                };
                req.set_client(client);
            }
            if req.referer.as_ref().is_some_and(|url| !valid(url)) { req.referer = None; }
        }
        Ok(Self { scope, navigation, main, moved, renamed_opaque })
    }

    pub(super) fn redirect_error(&self, error: FetchError) -> FetchError {
        match lock(&self.moved).take() {
            Some(url) => FetchError::Other(format!("{}{url}", rabbithole_engine::REMOTE_FRAME_REDIRECT)),
            None => error,
        }
    }

    pub(super) fn allows_chain(&self, final_url: &Url, chain: &[Url]) -> bool {
        !self.navigation || std::iter::once(final_url).chain(chain.iter())
            .all(|url| embedding::clean_url(url) && self.scope.allows_navigation(url))
    }

    /// For the main response of an embedded document, its features.
    pub(super) fn approve_delivery(
        &self, url: &Url, peer: Option<rabbithole_engine::net::local_network::Peer>, status: u16,
        headers: &[(String, String)], tab: Option<&super::TabEntryRef>,
    ) -> Result<Option<FeatureSet>, FetchError> {
        let Some(entry) = tab.filter(|_| self.main).map(|t| &t.entry) else { return Ok(None) };
        let (granted, ancestors) = match &entry.embedded {
            Some(child) => (Some(child.approve(url, headers)?), child.params.ancestors.as_slice()),
            None => {
                if matches!(status, 204 | 205) { return Ok(None); }
                lock(&entry.policy).delivered(url, headers);
                (None, &[][..])
            }
        };
        let sandboxed = entry.embedded.as_ref().is_some_and(EmbeddedTab::origin_sandboxed);
        lock(&entry.document).delivered(url, sandboxed || rabbithole_engine::response_is_opaque(headers, url));
        let network = lock(&entry.loader).fetcher.local_network.clone();
        if let Some(network) = network {
            crate::gui::local_network::delivered(&network, url, peer, headers, granted.unwrap_or(ALL_FEATURES), ancestors);
            if sandboxed { network.make_opaque(); }
        }
        Ok(granted)
    }
}

#[cfg(test)]
mod tests;
