//! Admission and recovery for site-bound top-level documents. A denied
//! navigation must not reach the old worker, even during a redirect.

use std::time::{Duration, Instant};

use super::{app_links, embedded::Give, sites, App, ContentHandle, Request, ToContent, Url};

/// How long a freed renderer may take to leave the pool before the next
/// victim is tried.
const EVICTION_WAIT: Duration = Duration::from_millis(1000);

/// What eviction needs to know about one tab: the site key of its renderer
/// (None: no renderer or not eligible) and when it was last in use.
#[derive(Clone, Copy, Debug)]
pub(super) struct Candidate<'a> {
    pub key: Option<&'a str>,
    pub stamp: u64,
}

/// Tabs on one web key share a renderer process; every other key (opaque,
/// file, none) gives a tab a process of its own.
fn shared_key(key: Option<&str>) -> Option<&str> {
    key.filter(|k| !sites::is_opaque(k) && *k != sites::FILE)
}

/// The tabs to discard together to free one process: the least recently used
/// unit. `cands[i]` is None for a tab that owns no renderer (or must not be
/// tried). Tabs in `protected` and every tab on a key they use are kept.
pub(super) fn eviction_unit(cands: &[Option<Candidate<'_>>], protected: &[usize]) -> Vec<usize> {
    let guarded: Vec<&str> = protected.iter().filter_map(|i| cands.get(*i)?.as_ref()?.key).filter_map(|k| shared_key(Some(k))).collect();
    // (shared key, members, newest use of any member)
    let mut units: Vec<(Option<&str>, Vec<usize>, u64)> = Vec::new();
    for (i, cand) in cands.iter().enumerate() {
        let Some(cand) = cand.as_ref().filter(|_| !protected.contains(&i)) else { continue };
        let key = shared_key(cand.key);
        if key.is_some_and(|k| guarded.contains(&k)) {
            continue;
        }
        match units.iter_mut().find(|u| key.is_some() && u.0 == key) {
            Some(unit) => {
                unit.1.push(i);
                unit.2 = unit.2.max(cand.stamp);
            }
            None => units.push((key, vec![i], cand.stamp)),
        }
    }
    units.into_iter().min_by_key(|u| u.2).map(|u| u.1).unwrap_or_default()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Notice {
    Full,
    Redirects,
    WrongSite,
    /// Android paints an isolated renderer failure itself, from a fixed
    /// browser-selected label. Never from page, URL or IPC text.
    #[cfg(target_os = "android")]
    Process(super::ipc::recovery::Notice),
}

impl Notice {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Full => sites::FULL,
            Self::Redirects => "Too many redirects",
            Self::WrongSite => "Site change stopped",
            #[cfg(target_os = "android")]
            Self::Process(notice) => notice.title,
        }
    }

    pub(super) fn hint(self) -> &'static str {
        match self {
            Self::Full => if cfg!(target_os = "android") { "Close a tab from another site, then tap Retry." } else { "Close a site, then try again." },
            Self::Redirects => "Check the address and try again.",
            Self::WrongSite => "Go back or enter a new address.",
            #[cfg(target_os = "android")]
            Self::Process(notice) => notice.hint,
        }
    }

    /// Map a renderer failure reported by the host to a native notice.
    #[cfg(target_os = "android")]
    pub(super) fn from_reason(reason: &str) -> Self {
        use super::ipc::recovery;
        match reason {
            sites::FULL => Self::Full,
            recovery::REDIRECTS => Self::Redirects,
            recovery::SITE => Self::WrongSite,
            _ => Self::Process(recovery::Notice::from_reason(reason)),
        }
    }
}

impl App {
    /// Reserve the destination before dropping a live browsing context.
    /// No request, including a form body, can be sent on failure.
    pub(crate) fn ensure_process(&mut self, idx: usize, key: Option<String>) -> bool {
        let Some(tab) = self.tabs.get(idx) else { return false };
        let Some(content) = tab.content.as_ref() else { return false };
        let Some(key) = key else { return true };
        if key != sites::FILE && content.process_hosts(&key) {
            return true;
        }
        let tab_id = tab.id;
        // A background tab that already shows a document never evicts.
        let may_evict = idx == self.active || (tab.document == 0 && tab.frame.is_none());
        if !sites::can_start(tab_id, self.next_epoch, Some(&key)) && !(may_evict && self.make_room(tab_id, &key)) {
            return false;
        }
        let view = self.view_for(idx);
        let Some(handle) = self.spawn_context_content(tab_id, view, None, Some(key)) else { return false };
        self.replace_renderer(idx, Some((handle, view)));
        true
    }

    /// Admission of `key` for `tab_id` failed on a full pool: discard the least
    /// recently used background tabs (their URL and scroll stay, they reload
    /// when shown) until it can start. Only when `evict_on_full` is set.
    pub(super) fn make_room(&mut self, tab_id: u64, key: &str) -> bool {
        if !self.evict_on_full {
            return false;
        }
        let mut tried: Vec<u64> = Vec::new();
        loop {
            let requester = self.tab_index(tab_id);
            let protected: Vec<usize> = self.tabs.iter().enumerate()
                .filter(|(i, t)| *i == self.active || Some(*i) == requester || t.holds_user_work())
                .map(|(i, _)| i).collect();
            let cands: Vec<Option<Candidate<'_>>> = self.tabs.iter().enumerate().map(|(i, t)| {
                let content = t.content.as_ref().filter(|_| !t.discarded);
                content.filter(|_| protected.contains(&i) || !tried.contains(&t.id)).map(|c| Candidate { key: c.site(), stamp: t.last_used })
            }).collect();
            let unit = eviction_unit(&cands, &protected);
            if unit.is_empty() {
                // All of them hold the user's work: none is given up for a
                // new page, which gets a place over the limit while there is memory.
                // (The page in front, without such work, goes as soon as the
                // new tab takes its place: that one starts on the browser's own page.)
                let waits = key != sites::INTERNAL && requester.is_none()
                    && self.tabs.get(self.active).is_some_and(|t| !t.discarded && !t.holds_user_work());
                let lent = !waits && super::memlog::memory_left() && sites::lend_place();
                self.places_lent |= lent;
                return lent && sites::can_start(tab_id, self.next_epoch, Some(key));
            }
            for idx in unit {
                let id = self.tabs[idx].id;
                tried.push(id);
                #[cfg(target_os = "android")]
                log::info!("isolation evicted tab={id} for={tab_id}");
                super::crash::event(format_args!("isolation evicted tab {id} for {tab_id}"));
                self.discard_tab(idx);
            }
            if sites::wait_admission(tab_id, self.next_epoch, Some(key), EVICTION_WAIT) {
                return true;
            }
        }
    }

    /// Pages over the limit: discard a background tab as soon as one has no
    /// work of the user. One at a time, its process takes a moment to end.
    pub(crate) fn give_places_back(&mut self) {
        if !self.places_lent || self.place_freed.is_some_and(|at| at.elapsed() < 2 * EVICTION_WAIT) {
            return;
        }
        self.places_lent = sites::take_places_back();
        if !self.places_lent {
            return;
        }
        let protected: Vec<usize> = self.tabs.iter().enumerate()
            .filter(|(i, t)| *i == self.active || t.holds_user_work()).map(|(i, _)| i).collect();
        let cands: Vec<Option<Candidate<'_>>> = self.tabs.iter()
            .map(|t| t.content.as_ref().filter(|_| !t.discarded).map(|c| Candidate { key: c.site(), stamp: t.last_used })).collect();
        for idx in eviction_unit(&cands, &protected) {
            super::crash::event(format_args!("isolation evicted tab {idx} over the limit"));
            self.discard_tab(idx);
            self.place_freed = Some(Instant::now());
        }
    }

    /// Release the frames of one process of a tab behind, if `give` lets them go.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn release_frames_behind(&mut self, idx: usize, give: Give) -> bool {
        let mut tree = std::mem::take(&mut self.tabs[idx].embeds);
        let released = tree.release_process(self, idx, give);
        self.tabs[idx].embeds = tree;
        released
    }

    /// Sandboxed frames have a share of their own. No page is discarded for
    /// one: the least recently used tab behind that holds such frames
    /// releases those that can load again as they were. True if one did.
    pub(super) fn release_opaque_behind(&mut self) -> bool {
        if !self.evict_on_full { return false; }
        let mut order: Vec<usize> = (0..self.tabs.len())
            .filter(|&i| i != self.active && !self.tabs[i].discarded && self.tabs[i].embeds.has_opaque_frames()).collect();
        order.sort_by_key(|&i| self.tabs[i].last_used);
        order.into_iter().any(|i| {
            let mut tree = std::mem::take(&mut self.tabs[i].embeds);
            let released = tree.release_opaque(self, i);
            self.tabs[i].embeds = tree;
            released > 0
        })
    }

    /// An embedded document of the active page found its pool full: discard
    /// the least recently used background tabs that keep cross-site frames
    /// (each page's frames have processes of their own) until it can start.
    /// The tree of the active tab is detached by the caller. `cost`: the most
    /// a frame behind may lose for it.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub(super) fn make_room_for_frame(&mut self, tab: u64, epoch: u64, key: &str, partition: u64, cost: Give) -> bool {
        if !self.evict_on_full {
            return false;
        }
        loop {
            let victim = self.tabs.iter().enumerate()
                .filter(|(i, t)| *i != self.active && !t.discarded && !t.holds_user_work() && t.embeds.live_frames().next().is_some())
                .min_by_key(|(_, t)| t.last_used)
                .map(|(i, _)| i);
            let Some(idx) = victim else {
                // Tabs with the user's work keep their page, not the frames
                // that have no part in it: those load again when shown. What
                // the user wrote in a frame goes when nothing else is left: a
                // sign-in or a payment in front could not open for ever.
                let mut order: Vec<usize> = (0..self.tabs.len()).filter(|&i| i != self.active && !self.tabs[i].discarded).collect();
                order.sort_by_key(|&i| self.tabs[i].last_used);
                let gives = [Give::Untouched, Give::Touched, Give::Typed, Give::Unsaved].into_iter().filter(|g| *g <= cost);
                for (give, &i) in gives.flat_map(|give| order.iter().map(move |i| (give, i))) {
                    while self.release_frames_behind(i, give) {
                        if sites::wait_until(EVICTION_WAIT, || sites::can_start_frame(tab, epoch, key, partition)) { return true; }
                        // Slow to go: nobody else gives anything up for it.
                        // The refused frame opens when the place is free.
                        if sites::frame_place_is_coming(tab, epoch, key, partition) { return false; }
                    }
                }
                return false;
            };
            let id = self.tabs[idx].id;
            #[cfg(target_os = "android")]
            log::info!("isolation evicted tab={id} for frames of the active page");
            super::crash::event(format_args!("isolation evicted tab {id} for frames"));
            self.discard_tab(idx);
            if !self.tabs[idx].discarded {
                // Nothing to reload: drop only its frames.
                self.tabs[idx].embeds = Default::default();
            }
            if sites::wait_until(EVICTION_WAIT, || sites::can_start_frame(tab, epoch, key, partition)) {
                return true;
            }
        }
    }

    /// The browser draws this message itself. No web process, including
    /// the attempted target, can supply the message or receive user input.
    pub(super) fn stop_site_navigation(&mut self, idx: usize, notice: Notice, retry: Option<Url>, push: bool) {
        self.replace_renderer(idx, None);
        let tab = &mut self.tabs[idx];
        tab.initial_get = None;
        tab.handoffs = 0;
        tab.redirect_swapped = false;
        tab.isolation_notice = Some(notice);
        // On Android the tab keeps its own title: the notice is not a page.
        if !cfg!(target_os = "android") {
            tab.title = notice.title().to_owned();
        }
        tab.retry_push = retry.is_some() && push;
        tab.current_url = retry.or_else(|| tab.current_url.take());
        // The Android notice keeps an address for Reload, even before a commit.
        #[cfg(target_os = "android")]
        if tab.current_url.is_none() { tab.current_url = Some(super::about_url()); }
        if idx == self.active {
            self.url_edited = false;
            self.sync_url_field();
            self.update_title();
        }
    }

    pub(super) fn prepare_site_navigation(&mut self, idx: usize, req: &Request, push: bool) -> bool {
        let tab = &self.tabs[idx];
        let redirect = req.navigation_redirect.is_some();
        let handoffs = sites::handoffs(tab.handoffs, redirect);
        let swap = tab.content.as_ref().and_then(|c| {
            let loaded = tab.current_url.is_some() || tab.loading.is_some();
            if loaded && req.url.scheme == "file" && c.site() == Some(sites::FILE) && !c.permits_file(&req.url) {
                // A new explicit selection must retire the previous authority.
                Some(sites::FILE.into())
            } else {
                sites::navigation_swap(c.site(), &req.url, loaded)
            }
        });
        if let Some(n) = handoffs {
            if self.ensure_process(idx, swap) {
                let tab = &mut self.tabs[idx];
                tab.handoffs = n;
                if !redirect {
                    tab.initial_get = (req.method == "GET").then(|| req.url.clone());
                    tab.retry_push = push && tab.initial_get.is_some();
                }
                return true;
            }
        }
        let notice = if handoffs.is_none() { Notice::Redirects } else { Notice::Full };
        let tab = &mut self.tabs[idx];
        // (A chain without an end is an error to show, whatever the tab shows.)
        let live = handoffs.is_some() && tab.current_url.as_ref().is_some_and(|url| {
            (url.is_http() || url.scheme == "file")
                && tab.content.as_ref().is_some_and(|c| c.process_hosts(&sites::key_for_url(url)))
        });
        if live {
            // A rejected form stays editable. A broker redirect has already
            // stopped the old fetch, so remove only that pending navigation.
            if redirect {
                tab.loading = None;
                tab.load_started = None;
                tab.load_phase = None;
                tab.initial_get = None;
            }
            if idx == self.active {
                self.url_edited = false;
                self.sync_url_field();
                self.set_status(format!("{} — {}", notice.title(), notice.hint()));
            }
        } else {
            let retry = if redirect { tab.initial_get.take() } else { (req.method == "GET").then(|| req.url.clone()) };
            self.stop_site_navigation(idx, notice, retry, push);
        }
        false
    }

    /// Ask for a page of another site while the tab keeps the one it shows
    /// (see `ipc::host::early`). False: the renderer goes first, as when there
    /// is nothing to keep or no room for the new process yet.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub(super) fn ask_early(&mut self, idx: usize, req: &Request, push: bool) -> bool {
        use super::ipc::host::{ahead, early};
        let Some(tab) = self.tabs.get(idx) else { return false };
        let shows = tab.frame.is_some() && tab.leaving.is_none() && !tab.discarded && tab.isolation_notice.is_none();
        let Some(content) = tab.content.as_ref().filter(|_| shows && req.url.is_http()) else { return false };
        let key = sites::key_for_url(&req.url);
        if content.process_hosts(&key) || !sites::can_start(tab.id, self.next_epoch, Some(&key)) { return false; }
        let redirect = req.navigation_redirect.is_some();
        let Some(handoffs) = sites::handoffs(tab.handoffs, redirect) else { return false };
        let to = early::ForTab {
            tab: tab.id,
            epoch: content.epoch,
            home: content.site().map(str::to_string),
            handoffs,
            fetcher: self.early_fetcher(content),
            settings: self.content_settings(),
            next_download_id: self.next_download_id.clone(),
            sink: self.sink.clone(),
        };
        // A load of the page's own site that has no document yet is over.
        let other = !redirect && tab.early.is_none() && tab.loading.is_some();
        let by_page = tab.by_page;
        let (tab_id, view) = (tab.id, self.view_for(idx));
        let Some(mut asked) = early::start(req.clone(), push, by_page, to) else { return false };
        // (Before a request this one replaces gives up its process: it may be the same.)
        // Not for a page that goes elsewhere by itself: it could do so all the time.
        if (!by_page || req.user_activation) && ahead::worth(&req.url) {
            asked.ahead = ahead::start(key, self.content_config(tab_id, view, None, None));
        }
        let Some(tab) = self.tabs.get(idx) else { return false };
        if other { tab.send(ToContent::Stop); }
        let tab = &mut self.tabs[idx];
        tab.handoffs = handoffs;
        if !redirect {
            tab.initial_get = (req.method == "GET").then(|| req.url.clone());
            tab.retry_push = push && tab.initial_get.is_some();
        }
        self.begin_tab_navigation(idx, req.url.clone(), &req.method);
        self.tabs[idx].early = Some(asked);
        true
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn early_fetcher(&self, content: &super::content::ContentHandle) -> rabbithole_engine::net::Fetcher {
        let mut fetcher = self.engine.loader.fetcher.clone();
        if let Some(network) = &content.local_network {
            fetcher.local_network = Some(network.child());
        }
        fetcher.observer = None;
        fetcher.timing = None;
        fetcher.log = None;
        fetcher.network_broker = None;
        fetcher.cookie_broker = None;
        fetcher.accept_language = self.content_settings().accept_language;
        fetcher
    }

    /// The answer to [`Self::ask_early`]: now the tab changes its renderer, or
    /// keeps its page if no document came.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub(super) fn on_arrived(&mut self, tab_id: u64, arrived: super::ipc::host::early::Arrived) {
        use super::ipc::host::early;
        let Some(idx) = self.tab_index(tab_id) else { return };
        let Some(asked) = self.tabs[idx].early.take_if(|asked| asked.token == arrived.token) else { return };
        let answer = match arrived.end {
            early::End::Document(answer) => answer,
            early::End::Nothing => return self.no_document(idx),
            early::End::App(request) => {
                self.load_over(idx);
                return self.app_link(idx, *request, app_links::By::Redirect);
            }
            early::End::Refused(form) => {
                self.tabs[idx].send(ToContent::FormRefused(form));
                return self.no_document(idx);
            }
            early::End::TooMany => {
                let retry = self.tabs[idx].initial_get.take();
                return self.stop_site_navigation(idx, Notice::Redirects, retry, asked.push_history);
            }
        };
        let (req, push) = (answer.request.clone(), asked.push_history);
        let started = self.tabs[idx].load_started;
        self.wake_tab(idx, false);
        // (The next count adds this hop itself.)
        self.tabs[idx].handoffs = arrived.handoffs.saturating_sub(req.navigation_redirect.is_some() as u8);
        // The picture of the page stays until the next page has one.
        let tab = &mut self.tabs[idx];
        let epoch = tab.content.as_ref().map(|c| c.epoch);
        // (Out of view the next page may not paint: see `Tab::stale`.)
        if tab.stale { tab.drop_picture(); }
        let picture = tab.frame.take().map(|frame| (frame, tab.scroll));
        let ready = self.prepare_site_navigation(idx, &req, push);
        let tab = &mut self.tabs[idx];
        let same = tab.content.as_ref().map(|c| c.epoch) == epoch;
        if let Some((frame, scroll)) = picture.filter(|_| same || ready) {
            if same {
                tab.frame = Some(frame);
                tab.scroll = scroll;
            } else {
                tab.keep_leaving(frame, scroll);
            }
        }
        if !ready {
            // (What the tab showed is still there, or a notice is.)
            tab.loading = None;
            tab.load_started = None;
            tab.forget_traversal();
            if idx == self.active { self.sync_url_field(); }
            self.request_redraw();
            return;
        }
        let tab = &mut self.tabs[idx];
        tab.generated_docs = 0;
        tab.redirect_swapped = false;
        tab.keep_source = false;
        tab.nav_not_replayable = !matches!(req.method.as_str(), "GET" | "HEAD");
        tab.loading = Some(req.url.clone());
        tab.load_started = started;
        // (Without a process it asks again itself.)
        if let Some((pid, epoch)) = tab.content.as_ref().and_then(|c| Some((c.binding_id()?, c.epoch))) {
            answer.offer((pid, tab_id, epoch));
        }
        tab.send(ToContent::Navigate { request: req, push_history: push });
        self.request_redraw();
    }

    /// Take down the pictures of pages left too long ago (see
    /// [`super::tab::Leaving`]); when the next one is due.
    pub(super) fn expire_leaving(&mut self) -> Option<Instant> {
        let now = Instant::now();
        for idx in 0..self.tabs.len() {
            if self.tabs[idx].leaving.as_ref().is_none_or(|l| l.until > now) { continue; }
            self.tabs[idx].drop_leaving();
            if idx == self.active { self.request_redraw(); }
        }
        self.tabs.iter().filter_map(|tab| Some(tab.leaving.as_ref()?.until)).min()
    }

    /// The navigation of tab `idx` ended without a document: what it shows
    /// stays. A tab that shows nothing, opened for this, has no use any more.
    pub(super) fn no_document(&mut self, idx: usize) {
        self.load_over(idx);
        // (While the user is asked about the link it was opened for, it waits.)
        if self.tabs[idx].app_ask.is_none() && self.close_if_empty(idx) { return; }
        if idx == self.active { self.sync_url_field(); }
        self.request_redraw();
    }

    /// The load of tab `idx` is over, and what it shows stays.
    pub(super) fn load_over(&mut self, idx: usize) {
        let tab = &mut self.tabs[idx];
        tab.loading = None;
        tab.load_started = None;
        tab.handoffs = 0;
        tab.initial_get = None;
        // (The document that stays was loaded by its address.)
        tab.nav_not_replayable = false;
        tab.forget_traversal();
        tab.drop_leaving();
    }

    /// Close tab `idx` if it was opened for a link and shows nothing.
    pub(super) fn close_if_empty(&mut self, idx: usize) -> bool {
        let tab = &self.tabs[idx];
        let empty = tab.document == 0 || tab.initial_blank && tab.history.len() <= 1;
        let close = tab.for_link && empty && self.tabs.len() > 1;
        if close {
            self.close_tab_keep_app(idx);
            // (Nothing to open again.)
            self.closed.pop();
        }
        close
    }

    /// A browser-generated page carries the address it represents. A web
    /// document outside its site, on the other hand, must be retired. Only
    /// an idempotent navigation may be corrected and only once.
    pub(super) fn commit_needs_swap(&mut self, idx: usize, url: &Url, push_history: bool, source: &crate::profile::EntrySource) -> bool {
        if !sites::active() {
            return false;
        }
        let tab = &mut self.tabs[idx];
        // (Of an earlier load than the one the tab waits for.)
        let late = tab.content.as_ref().is_some_and(ContentHandle::behind);
        let generated = tab.generated_docs > 0;
        tab.generated_docs = tab.generated_docs.saturating_sub(1);
        // Never turn a claimed local commit into a browser-initiated retry
        // or a new history entry that would authorize an arbitrary file.
        if url.scheme == "file" && (tab.content.as_ref().and_then(ContentHandle::site) != Some(sites::FILE)
            || !tab.loading.as_ref().or(tab.current_url.as_ref()).is_some_and(|requested| {
                requested.without_fragment() == url.without_fragment()
            }) && !(late && tab.content.as_ref().is_some_and(|c| c.permits_file(url)))) {
            if late { return true; }
            self.stop_site_navigation(idx, Notice::WrongSite, None, false);
            return true;
        }
        let key = sites::commit_swap(tab.content.as_ref().and_then(ContentHandle::site), url, generated);
        let Some(key) = key else {
            tab.redirect_swapped = false;
            return false;
        };
        // (To load it again would end the load the tab waits for.)
        if late { return true; }
        if tab.nav_not_replayable || tab.redirect_swapped {
            self.stop_site_navigation(idx, Notice::WrongSite, None, false);
            return true;
        }
        if !self.ensure_process(idx, Some(key)) {
            self.stop_site_navigation(idx, Notice::Full, Some(url.clone()), push_history);
            return true;
        }
        let tab = &mut self.tabs[idx];
        tab.redirect_swapped = true;
        tab.loading = Some(url.clone());
        // The same load again, for whom it was made.
        tab.send(ToContent::Navigate { request: source.request(url.clone()), push_history });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "https://a.test";
    const B: &str = "https://b.test";
    const C: &str = "https://c.test";

    fn cand(key: &str, stamp: u64) -> Option<Candidate<'_>> {
        Some(Candidate { key: Some(key), stamp })
    }

    #[test]
    fn eviction_takes_the_least_recently_used_tab() {
        let tabs = [cand(A, 5), cand(B, 2), cand(C, 9), cand("https://d.test", 7)];
        assert_eq!(eviction_unit(&tabs, &[2]), vec![1]);
    }

    #[test]
    fn eviction_skips_the_active_tab_and_the_requester() {
        let tabs = [cand(A, 1), cand(B, 2), cand(C, 3)];
        assert_eq!(eviction_unit(&tabs, &[0, 1]), vec![2]);
        assert!(eviction_unit(&tabs[..2], &[0, 1]).is_empty());
    }

    #[test]
    fn eviction_groups_tabs_sharing_a_process_by_their_newest_use() {
        // A is shared by tabs 0 and 2: the unit is as recent as its newest tab.
        let tabs = [cand(A, 1), cand(B, 4), cand(A, 6), cand(C, 5)];
        assert_eq!(eviction_unit(&tabs, &[3]), vec![1]);
        let tabs = [cand(A, 1), cand(B, 4), cand(A, 2), cand(C, 5)];
        assert_eq!(eviction_unit(&tabs, &[3]), vec![0, 2]);
    }

    #[test]
    fn eviction_keeps_every_key_the_active_tab_also_uses() {
        // Freeing tab 1 would free nothing: the active tab shares its process.
        let tabs = [cand(A, 9), cand(A, 1), cand(B, 3)];
        assert_eq!(eviction_unit(&tabs, &[0]), vec![2]);
    }

    #[test]
    fn eviction_gives_opaque_file_and_keyless_tabs_their_own_unit() {
        let key = |k| Some(Candidate { key: k, stamp: 0 });
        let mut tabs = [key(Some(sites::FILE)), key(Some(sites::FILE)), key(None), key(Some("opaque:1")), key(Some("opaque:1"))];
        for (i, t) in tabs.iter_mut().enumerate() {
            t.as_mut().unwrap().stamp = i as u64 + 1;
        }
        assert_eq!(eviction_unit(&tabs, &[]), vec![0]);
        assert_eq!(eviction_unit(&tabs[3..], &[]), vec![0]);
    }

    #[test]
    fn eviction_finds_nothing_without_a_candidate() {
        assert!(eviction_unit(&[], &[0]).is_empty());
        assert!(eviction_unit(&[None, cand(A, 1), None], &[1]).is_empty());
    }
}
