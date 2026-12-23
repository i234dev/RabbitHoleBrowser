//! Admission and recovery for site-bound top-level documents. A denied
//! navigation must not reach the old worker, even during a redirect.

use std::time::Duration;

use super::{sites, App, ContentHandle, Request, ToContent, Url};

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
            let cands: Vec<Option<Candidate<'_>>> = self.tabs.iter().enumerate().map(|(i, t)| {
                let content = t.content.as_ref().filter(|_| !t.discarded);
                let protected = i == self.active || Some(i) == requester;
                content.filter(|_| protected || !tried.contains(&t.id)).map(|c| Candidate { key: c.site(), stamp: t.last_used })
            }).collect();
            let protected: Vec<usize> = std::iter::once(self.active).chain(requester).collect();
            let unit = eviction_unit(&cands, &protected);
            if unit.is_empty() {
                return false;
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

    /// An embedded document of the active page found its pool full: discard
    /// the least recently used background tabs that keep cross-site frames
    /// (each page's frames have processes of their own) until it can start.
    /// The tree of the active tab is detached by the caller.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub(super) fn make_room_for_frame(&mut self, tab: u64, epoch: u64, key: &str, partition: u64) -> bool {
        if !self.evict_on_full {
            return false;
        }
        loop {
            let victim = self.tabs.iter().enumerate()
                .filter(|(i, t)| *i != self.active && !t.discarded && t.embeds.live_frames().next().is_some())
                .min_by_key(|(_, t)| t.last_used)
                .map(|(i, _)| i);
            let Some(idx) = victim else { return false };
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
        let live = tab.current_url.as_ref().is_some_and(|url| {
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

    /// A browser-generated page carries the address it represents. A web
    /// document outside its site, on the other hand, must be retired. Only
    /// an idempotent navigation may be corrected and only once.
    pub(super) fn commit_needs_swap(&mut self, idx: usize, url: &Url, push_history: bool, source: &crate::profile::EntrySource) -> bool {
        if !sites::active() {
            return false;
        }
        let tab = &mut self.tabs[idx];
        let generated = tab.generated_docs > 0;
        tab.generated_docs = tab.generated_docs.saturating_sub(1);
        // Never turn a claimed local commit into a browser-initiated retry
        // or a new history entry that would authorize an arbitrary file.
        if url.scheme == "file" && (tab.content.as_ref().and_then(ContentHandle::site) != Some(sites::FILE)
            || !tab.loading.as_ref().or(tab.current_url.as_ref()).is_some_and(|requested| {
                requested.without_fragment() == url.without_fragment()
            })) {
            self.stop_site_navigation(idx, Notice::WrongSite, None, false);
            return true;
        }
        let key = sites::commit_swap(tab.content.as_ref().and_then(ContentHandle::site), url, generated);
        let Some(key) = key else {
            tab.redirect_swapped = false;
            return false;
        };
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
