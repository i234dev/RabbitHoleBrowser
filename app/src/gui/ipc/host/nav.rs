//! Top-level navigations through the network broker (`NetStartNav`): what the
//! browser does with them before the renderer sees anything.
//!
//! - **Cross-site redirects.** The broker runs the redirect loop. When a hop's
//!   target belongs to a site the renderer's process does not host, the loop
//!   stops there ([`NavWatch::handoff`]): the browser tells the tab's UI to
//!   navigate to the target with the request the redirect rules give (method,
//!   body, referrer, `Sec-Fetch-Site` state), which swaps the tab to the right
//!   process like any other cross-site navigation, and ends the renderer's
//!   fetch with `loader::MOVED_MARKER`. The target is requested once, by the
//!   new process; the old one never receives a document of the target's site.
//! - **Downloads.** The response head is judged with the loader's own rule
//!   (`rabbithole_engine::is_download`). A download goes to the download
//!   manager with the stream already open (one request, no body reaches the
//!   renderer) and the renderer's fetch ends with `loader::DOWNLOAD_TAKEN_MARKER`.
//!
//! - **Service workers.** A renderer follows the redirects of a navigation its
//!   service worker answers itself. It reports the first one that leaves its
//!   site ([`redirected`]); who asked, and how, comes from the browser's record.
//!
//! The UI is the only authority for what a tab navigates to: a redirect is
//! only handed over when the request matches the navigation the browser itself
//! last sent to that tab (`ToContent::Navigate`/`ContextNavigate`), and not
//! when anything else was sent to the tab since.

use super::*;

use rabbithole_engine::net::local_network::AddressSpace;
use rabbithole_engine::net::{BrokeredResponse, RedirectHandoff, ReferrerPolicy};

/// What the browser last asked a tab to load.
#[derive(Default)]
pub(super) struct NavState {
    /// Counts the messages that start, replace or cancel a load.
    seq: u64,
    /// The navigation in flight: its URL and whether it adds a history entry.
    pending: Option<(Url, bool)>,
}

/// Remember what the UI sends a tab (called for every message to the tab).
pub(super) fn note_sent(entry: &TabEntry, msg: &ToContent) {
    let (url, push_history) = match msg {
        ToContent::Navigate { request, push_history } => (Some(request.url.clone()), *push_history),
        ToContent::ContextNavigate { request, replace, .. } => (Some(request.url.clone()), !*replace),
        ToContent::LoadHtml { .. } | ToContent::Stop | ToContent::ShowReader { .. } | ToContent::ShowText { .. } | ToContent::TraverseSameDocument(_) => (None, false),
        _ => return,
    };
    let mut state = lock(&entry.nav);
    state.seq += 1;
    state.pending = url.map(|url| (url, push_history));
}

/// A service worker of the renderer's site answered the navigation in flight
/// with a redirect to `url`: the navigation of the tab that a redirect the
/// broker saw itself would give, once.
pub(super) fn redirected(entry: &TabEntry, url: &Url, policy: ReferrerPolicy, scope: &Scope) -> Option<FromContent> {
    if entry.embedded.is_some() {
        return None;
    }
    let network = lock(&entry.loader).fetcher.local_network.clone();
    // A new order can arrive between checking the report and taking its
    // pending redirect. Hold the same locks in the same order as the sender.
    let document = lock(&entry.document);
    if document.loads.seen() != document.loads.sent() { return None; }
    let (issued, request) = {
        let origin = document.issued_origin()?;
        let worker = network.map_or(AddressSpace::Public, |network| network.worker_space(&origin));
        document.redirected(url, policy, worker, scope)?
    };
    let (_, push_history) = lock(&entry.nav).pending.take_if(|(pending, _)| same_target(pending, &issued))?;
    Some(FromContent::Navigate { request, push_history })
}

/// The same navigation target, fragments aside.
pub(super) fn same_target(a: &Url, b: &Url) -> bool {
    a.without_fragment().to_string() == b.without_fragment().to_string()
}

/// What the browser watches for one top-level navigation of a tab.
pub(super) struct NavWatch {
    entry: Arc<TabEntry>,
    process: Arc<Process>,
    tab: u64,
    epoch: u64,
    /// `Some((push_history, seq))` when the navigation is the one the browser
    /// sent the tab (a redirect may be handed over); `seq` is the tab's
    /// counter at that time.
    redirect: Option<(bool, u64)>,
    /// The request a handed-off redirect asked for.
    moved: Mutex<Option<Request>>,
    /// Who asked, for a response that turns out to be a download.
    source: crate::profile::EntrySource,
}

/// Start watching the navigation `req` of tab `(tab, epoch)`. None: no such
/// tab (it is gone, the browser has nothing to tell).
pub(super) fn watch(process: &Arc<Process>, tab: u64, epoch: u64, req: &Request) -> Option<Arc<NavWatch>> {
    let entry = process.entry(tab, epoch)?;
    let redirect = if process.restrict {
        let mut state = lock(&entry.nav);
        match state.pending.take() {
            Some((url, push_history)) if same_target(&url, &req.url) => Some((push_history, state.seq)),
            other => {
                state.pending = other;
                None
            }
        }
    } else {
        None
    };
    let source = crate::profile::EntrySource::of(req);
    Some(Arc::new(NavWatch { entry, process: process.clone(), tab, epoch, redirect, moved: Mutex::new(None), source }))
}

impl NavWatch {
    /// The redirect hook for the navigation's request, when its redirects may
    /// be handed over: a hop to a site the process does not host stops the
    /// fetch and keeps the request the redirect asks for.
    pub(super) fn handoff(self: &Arc<Self>) -> Option<RedirectHandoff> {
        self.redirect?;
        let (watch, scope) = (self.clone(), self.process.scope());
        Some(RedirectHandoff(Arc::new(move |next| {
            if crate::gui::app_links::taken(&next.request.url) {
                *lock(&watch.moved) = Some(next.request.clone());
                return true;
            }
            if !matches!(next.request.url.scheme.as_str(), "http" | "https") || scope.allows_navigation(&next.request.url) {
                return false;
            }
            *lock(&watch.moved) = Some(next.request.clone());
            true
        })))
    }

    /// The fetch failed with `error`: when it stopped at a handed-off redirect
    /// tell the UI to navigate to the target and return the error the
    /// renderer's load must end with; otherwise `error` unchanged.
    pub(super) fn settle(&self, error: FetchError) -> FetchError {
        let Some(next) = lock(&self.moved).take() else { return error };
        let Some((push_history, seq)) = self.redirect else { return error };
        let app = next.url.leaves_browser();
        // The UI replaces this navigation, the redirect replaces its history
        // entry (or adds the one the navigation would have added). Nothing
        // else must have been sent to the tab meanwhile.
        if lock(&self.entry.nav).seq == seq && self.process.entry(self.tab, self.epoch).is_some() {
            let msg = if app && self.entry.embedded.is_some() {
                // (No press is known to be this frame's: its document is new.)
                FromContent::PopupBlocked(Some(next))
            } else {
                if !app { eprintln!("rabbithole: renderer {}: {} redirects to another site: moving the tab", self.process.pid, next.method); }
                FromContent::Navigate { request: next, push_history }
            };
            (self.entry.sink)(self.tab, self.epoch, msg);
        }
        FetchError::Other(if app { loader::LEFT_MARKER } else { loader::MOVED_MARKER }.into())
    }

    /// Is this response a download (the loader's rule)?
    pub(super) fn is_download(&self, response: &BrokeredResponse) -> bool {
        is_download(response)
    }

    /// Hand the open response to the download manager.
    pub(super) fn save(&self, response: BrokeredResponse) {
        let settings = lock(&self.entry.settings).clone();
        save(response, self.source.clone(), &settings, &self.entry.next_download_id, &self.entry.sink, (self.tab, self.epoch));
    }
}

/// Is this response a download (the loader's rule)?
pub(super) fn is_download(response: &BrokeredResponse) -> bool {
    let (disposition, content_type) = response.disposition_and_type();
    rabbithole_engine::is_download(disposition.as_deref(), &content_type)
}

/// Hand an open response to the download manager.
pub(super) fn save(response: BrokeredResponse, source: crate::profile::EntrySource, settings: &ContentSettings, next_id: &Arc<AtomicU64>, sink: &Sink, (tab, epoch): (u64, u64)) {
    let prefs = DownloadPrefs { dir: settings.download_dir.clone(), ask: settings.ask_download, next_id: next_id.clone() };
    let sink = sink.clone();
    loader::spawn_save_stream(response.into_streamed(), source, prefs, move |d| sink(tab, epoch, FromContent::Download(d)));
}
