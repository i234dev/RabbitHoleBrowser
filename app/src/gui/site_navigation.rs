//! Admission and recovery for site-bound top-level documents. A denied
//! navigation must not reach the old worker, even during a redirect.

use super::{sites, App, ContentHandle, Request, ToContent, Url};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Notice {
    Full,
    Redirects,
    WrongSite,
}

impl Notice {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Full => sites::FULL,
            Self::Redirects => "Too many redirects",
            Self::WrongSite => "Site change stopped",
        }
    }

    pub(super) fn hint(self) -> &'static str {
        match self {
            Self::Full => "Close a site, then try again.",
            Self::Redirects => "Check the address and try again.",
            Self::WrongSite => "Go back or enter a new address.",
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
        if !sites::can_start(tab_id, self.next_epoch, Some(&key)) {
            return false;
        }
        let view = self.view_for(idx);
        let Some(handle) = self.spawn_context_content(tab_id, view, None, Some(key)) else { return false };
        let tab = &mut self.tabs[idx];
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        { tab.embeds = Default::default(); }
        tab.content = Some(handle);
        if let Some(frame) = &mut tab.frame { frame.video.clear(); }
        tab.view = Some(view);
        tab.load_phase = None;
        tab.hang_dismissed = None;
        tab.generated_docs = 0;
        tab.send(ToContent::SetActive(idx == self.active));
        true
    }

    /// The browser draws this message itself. No web process, including
    /// the attempted target, can supply the message or receive user input.
    pub(super) fn stop_site_navigation(&mut self, idx: usize, notice: Notice, retry: Option<Url>, push: bool) {
        let tab = &mut self.tabs[idx];
        tab.content = None;
        tab.discarded = true;
        tab.frame = None;
        tab.view = None;
        tab.loading = None;
        tab.load_started = None;
        tab.load_phase = None;
        tab.hang_dismissed = None;
        tab.generated_docs = 0;
        tab.initial_get = None;
        tab.handoffs = 0;
        tab.redirect_swapped = false;
        tab.reset_page_state();
        tab.isolation_notice = Some(notice);
        tab.title = notice.title().to_owned();
        tab.retry_push = retry.is_some() && push;
        tab.current_url = retry.or_else(|| tab.current_url.take());
        if idx == self.active {
            self.scroll_anim = None;
            self.scrollbar_drag = None;
            self.url_edited = false;
            self.sync_url_field();
            self.update_title();
            self.apply_cursor();
        }
        self.request_redraw();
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
    pub(super) fn commit_needs_swap(&mut self, idx: usize, url: &Url, push_history: bool) -> bool {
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
        tab.send(ToContent::Navigate { request: Request::get(url.clone()), push_history });
        true
    }
}
