//! Two logical windows in Android's single activity. The browser data for
//! each is owned by a different App, as it is in desktop private windows.

use super::{App, GuiOptions, Sink};
use crate::profile::PrivateProfile;

impl App {
    /// Start from a fresh directory, even for sites with exceptions in
    /// the normal profile. Inherit just the user's general preferences,
    /// a copy of the bookmarks and the read-only filter lists.
    fn private_browser(&self, owner: &PrivateProfile, sink: Sink) -> App {
        let options = GuiOptions { private: true, new_window: true, from_page: None };
        let mut settings = self.settings.clone();
        settings.restore_session = false;
        settings.download_dir.clear();
        settings.ask_download = true;
        let mut app = App::with_settings(vec!["about:home".into()], options, owner.profile(), sink, settings);
        app.bookmarks = self.bookmarks.clone();
        app.lists_dir = self.lists_dir.clone();
        app.engine.console_to_stderr = false;
        // Android notification IDs are scoped to the package. No download
        // records, controls or filenames are shared.
        app.next_download_id = self.next_download_id.clone();
        app
    }
}

/// Only a confirmed request may switch windows. Ticket zero always
/// belongs to the normal window, including while it waits for protection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Screen {
    #[default]
    Normal,
    Protecting(i64),
    Private(i64),
    Redrawing(i64),
}

impl Screen {
    fn window(self) -> i64 {
        match self {
            Self::Private(id) => id,
            _ => 0,
        }
    }

    // The in-process paint helper indexes mail by (tab, epoch), without
    // an event sink. Reserve a different range on every private opening,
    // including while a worker of the previous one is winding down.
    fn first_epoch(self) -> u64 {
        ((self.window() as u64) << 32) | 1
    }

    fn confirm(&mut self, ticket: i64, ready: bool) -> bool {
        if *self != Self::Protecting(ticket) { return false; }
        *self = if ready { Self::Private(ticket) } else { Self::Normal };
        ready
    }

    pub(super) fn returning(self) -> Option<i64> {
        if let Self::Redrawing(ticket) = self { Some(ticket) } else { None }
    }

    /// An unsuccessful post or a late notification from a previous switch
    /// leaves the window protected.
    fn posted(&mut self, ticket: i64) -> bool {
        if self.returning() != Some(ticket) { return false; }
        *self = Self::Normal;
        true
    }
}

#[cfg(target_os = "android")]
pub(super) struct Parked {
    normal: Box<App>,
    renderers: super::ipc::host::WindowScope,
    owner: PrivateProfile,
}

#[cfg(target_os = "android")]
use super::{android, crash, gpu, ipc, memlog, proxy_sink, UserEvent};

#[cfg(target_os = "android")]
impl App {
    pub(super) fn window_number(&self) -> i64 {
        self.screen.window()
    }

    /// A message (including a download, popup or login prompt) must go to
    /// the App which created its sink. Tab numbers start at one in each.
    pub(super) fn in_window(&mut self, window: i64, run: impl FnOnce(&mut App)) {
        if window == self.window_number() {
            run(self);
        } else if window == 0 {
            if let Some(parked) = &mut self.parked {
                let _scope = parked.renderers.parent();
                parked.normal.toolbar_cache.invalidate();
                run(&mut parked.normal);
            }
        }
        // A message from an already closed window is dropped here.
    }

    pub(super) fn request_private_window(&mut self) {
        use std::sync::atomic::{AtomicI64, Ordering};
        static NEXT: AtomicI64 = AtomicI64::new(1);
        if self.screen != Screen::Normal || self.is_backgrounded() { return; }
        let ticket = NEXT.fetch_add(1, Ordering::Relaxed);
        self.screen = Screen::Protecting(ticket);
        if !android::protect_private_window(ticket) {
            self.private_window_ready(ticket, false);
        }
    }

    pub(super) fn private_window_ready(&mut self, ticket: i64, ready: bool) {
        if self.screen != Screen::Protecting(ticket) { return; }
        let proxy = self.proxy.clone();
        let ready = ready && !self.is_backgrounded() && self.window.is_some() && proxy.is_some();
        let owner = ready.then(PrivateProfile::new).and_then(Result::ok);
        if !self.screen.confirm(ticket, owner.is_some()) {
            android::release_private_window(ticket);
            self.set_status("Could not open a protected private window");
            return;
        }
        let (Some(owner), Some(proxy)) = (owner, proxy) else { return };
        let protected = std::mem::take(&mut self.screen);
        // Finish the normal session before suppressing diagnostics. Its
        // marker remains "background" if Android kills the process now.
        self.prepare_window_switch();
        self.enter_background("normal window parked");
        // Make space in the activity's finite service pool, while keeping
        // the front tab and any unsent work.
        self.discard_for(super::TrimResponse::DiscardBackground);
        self.save_downloads();
        crash::set_private_window(true);
        let renderers = ipc::host::WindowScope::private();
        let mut private = self.private_browser(&owner, proxy_sink(proxy.clone(), ticket));
        memlog::apply_device_limits(&private.engine.loader);
        private.proxy = Some(proxy);
        private.screen = protected;
        private.next_epoch = protected.first_epoch();
        private.os_dark = self.os_dark;
        self.pass_window(&mut private);
        let normal = Box::new(std::mem::replace(self, private));
        self.parked = Some(Parked { normal, renderers, owner });
        self.apply_theme();
        self.apply_perf_overlay();
        self.open_initial_tabs();
        self.request_redraw();
    }

    fn prepare_window_switch(&mut self) {
        self.cancel_touch();
        self.touch = Default::default();
        self.close_popups();
        self.clear_button_press();
        self.mouse_down = None;
        self.modifiers = Default::default();
        self.sync_compositor(false);
        if let Some(window) = &self.window {
            #[cfg(not(target_os = "android"))]
            window.set_ime_allowed(false);
            window.set_ime_purpose(winit::window::ImePurpose::Normal);
        }
        if self.page_fullscreen { self.leave_page_fullscreen(); }
        self.windowless_size = self.window_size();
        self.presenter.change_window();
        gpu::scene::clear_window_ink();
    }

    /// Activity resources move, browser data stays behind. The native
    /// window may have disappeared while closing in the background.
    fn pass_window(&mut self, next: &mut App) {
        next.window = self.window.take();
        next.surface = self.surface.take();
        next.presenter = std::mem::take(&mut self.presenter);
        next.presenter.cover(android::reveal_content);
        next.surface_geometry = None;
        next.hidden = self.hidden;
        self.hidden = true;
        next.forget_android_window();
        next.toolbar_cache.invalidate();
        next.line_strip = None;
        next.line_due.set(false);
        next.wake_at = None;
    }

    /// Finish the input callback against the window where it began.
    pub(super) fn close_private_window(&mut self) {
        let Screen::Private(ticket) = self.screen else { return };
        android::wake(UserEvent::Task(Box::new(move |app| app.restore_normal_window(ticket))));
    }

    fn restore_normal_window(&mut self, ticket: i64) {
        if self.screen != Screen::Private(ticket) { return; }
        let Some(Parked { mut normal, renderers, owner }) = self.parked.take() else { return };
        self.prepare_window_switch();
        if let Some(prompt) = self.save_prompt.take() {
            let _ = prompt.reply.send(None);
        }
        for item in self.downloads.active() {
            item.control.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.tabs.clear();
        let dark = self.os_dark;
        self.pass_window(&mut normal);
        *self = *normal;
        drop(renderers);
        drop(owner);
        self.screen = Screen::Redrawing(ticket);
        crash::set_private_window(false);
        self.note_tab_urls();
        rabbithole_engine::tiles::set_setting(self.settings.tiled_rendering);
        gpu::set_setting(self.settings.gpu_compositing);
        self.apply_theme();
        // The pages of this window have not heard if the system changed.
        self.set_os_dark(dark);
        if self.tabs.is_empty() { self.new_tab(None, false); }
        self.enter_foreground();
        self.sync_view(self.active);
        self.update_title();
        self.open_pending_web_links();
        self.request_redraw();
    }
}

#[cfg(target_os = "android")]
impl Screen {
    pub(super) fn full_frame_posted(&mut self) {
        if let Some(ticket) = self.returning() {
            if self.posted(ticket) { android::release_private_window(ticket); }
        }
    }

    pub(super) fn notify_post(ticket: i64) {
        android::wake(UserEvent::Task(Box::new(move |app| {
            if app.screen.posted(ticket) { android::release_private_window(ticket); }
        })));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autocookies::SiteRule;
    use crate::profile::Session;
    use rabbithole_engine::net::Url;
    use std::sync::Arc;

    fn sink() -> Sink {
        Arc::new(|_, _, _| {})
    }

    fn discarded(app: &mut App, url: &str) {
        let i = app.insert_discarded_tab(0);
        app.restore_tab_state_opt(i, &Session::from_urls(&[url], 0).tabs[0], false);
    }

    #[test]
    fn only_a_protected_window_can_display_private_frames() {
        let mut screen = Screen::Protecting(1);
        assert!(!screen.confirm(1, false));
        assert_eq!(screen, Screen::Normal);
        screen = Screen::Protecting(2);
        assert!(!screen.confirm(1, true));
        assert_eq!(screen.window(), 0);
        assert!(screen.confirm(2, true));
        assert_eq!(screen.window(), 2);
        assert!(!screen.posted(2));
        assert_ne!(screen.first_epoch(), Screen::Normal.first_epoch());
        assert_ne!(screen.first_epoch(), Screen::Private(1).first_epoch());
        screen = Screen::Redrawing(2);
        assert_eq!(screen.window(), 0);
        assert_eq!(screen.returning(), Some(2));
        assert!(!screen.confirm(2, true));
        assert!(!screen.posted(1));
        assert!(screen.posted(2));
        assert!(!screen.posted(2));
        assert_eq!(screen.returning(), None);
    }

    #[test]
    fn a_private_download_needs_its_own_confirmation_and_cannot_pick_a_path() {
        use crate::gui::{loader::DownloadEvent, UiFocus};
        let owner = PrivateProfile::new().unwrap();
        let normal = App::new(Vec::new(), GuiOptions::default(), owner.profile(), sink());
        let scratch = PrivateProfile::new().unwrap();
        let mut private = normal.private_browser(&scratch, sink());
        private.force_mobile = true;
        discarded(&mut private, "https://file.test/");
        private.settings.ask_download = false;
        private.settings.download_dir = owner.profile().dir.display().to_string();
        let prefs = private.download_prefs();
        assert!(prefs.ask && private.content_settings().ask_download);
        assert!(prefs.dir.starts_with(&scratch.profile().dir));
        let ask = |app: &mut App, name: &str| {
            let (reply, rx) = std::sync::mpsc::channel();
            app.on_download(DownloadEvent::Ask {
                url: "https://file.test/a".into(), suggested: prefs.dir.join(name), reply,
            });
            rx
        };
        private.ui_focus = UiFocus::Page;
        let first = ask(&mut private, "one.bin");
        assert_eq!(ask(&mut private, "two.bin").try_recv().unwrap(), None);
        assert_eq!(private.save_prompt.as_ref().unwrap().field.text, "one.bin");
        assert!(private.ui_focus == UiFocus::Page);
        private.answer_save_prompt(false);
        assert_eq!(first.try_recv().unwrap(), None);
        assert!(!prefs.dir.exists());
        let second = ask(&mut private, "three.bin");
        for bad in ["../other", "/outside", "..", ""] {
            private.save_prompt.as_mut().unwrap().field.set_text(bad);
            private.answer_save_prompt(true);
            assert!(second.try_recv().is_err());
        }
        private.save_prompt.as_mut().unwrap().field.set_text("keep.bin");
        private.answer_save_prompt(true);
        assert_eq!(second.try_recv().unwrap(), Some(prefs.dir.join("keep.bin")));
        assert!(prefs.dir.is_dir());
        drop(private);
        drop(scratch);
        assert!(!prefs.dir.exists());
    }

    #[test]
    fn only_the_normal_window_can_be_restored() {
        let owner = PrivateProfile::new().unwrap();
        let profile = owner.profile();
        let mut normal = App::new(Vec::new(), GuiOptions::default(), profile.clone(), sink());
        let visible = "https://normal.test/";
        let secret = "https://secret.test/only-here";
        discarded(&mut normal, visible);
        normal.save_session();
        normal.history.add(visible, "Title");
        normal.settings.homepage = visible.into();
        normal.autoplay_sites.sites.insert("normal.test".into());
        normal.adblock_sites.sites.insert("normal.test".into());
        normal.overlay_keep.turn_on("normal.test", "normal.test", &[".wall".to_string()]);
        normal.autocookies.set_rule("normal.test", Some(SiteRule::Accept));
        let url = Url::parse_absolute(visible).unwrap();
        normal.cookies.lock().unwrap().store_from_script(&url, "k=normal");
        normal.engine.local_storage.lock().unwrap().set(visible, "k", Some("normal"));
        normal.browsing_contexts.session(1).lock().unwrap().set(visible, "k", Some("normal"));

        for _ in 0..2 {
            let scratch = PrivateProfile::new().unwrap();
            let dir = scratch.profile().dir;
            let mut private = normal.private_browser(&scratch, sink());
            assert!(private.options.private && !private.is_main_window());
            assert!(!private.settings.restore_session);
            assert_eq!(private.start_urls, ["about:home"]);
            assert!(private.history.entries.is_empty() && private.downloads.items.is_empty());
            assert!(private.autoplay_sites.sites.is_empty() && private.adblock_sites.sites.is_empty());
            assert!(private.autocookies.sites.is_empty() && private.overlay_keep == Default::default());
            assert!(private.cookies.lock().unwrap().is_empty());
            assert!(private.engine.service_workers.cache_storage().path().is_none());
            assert!(private.engine.indexed_db.origins().is_empty());
            let (a, b) = (&private.engine.loader.fetcher, &normal.engine.loader.fetcher);
            assert!(!Arc::ptr_eq(&a.net, &b.net) && !Arc::ptr_eq(&a.hsts, &b.hsts));
            assert!(!Arc::ptr_eq(&a.auth, &b.auth));
            let local = private.engine.local_storage.clone();
            let session = private.browsing_contexts.session(1);
            for area in [&local, &session] {
                let mut area = area.lock().unwrap();
                assert!(area.get(visible, "k").is_none());
                area.set(visible, "k", Some("private"));
                area.save().unwrap();
            }
            private.cookies.lock().unwrap().store_from_script(&url, "k=private");
            private.autocookies.set_rule("secret.test", Some(SiteRule::Reject));
            private.save_autocookies();
            assert!(private.change_setting("homepage", secret));
            private.bookmarks.toggle(secret, "Private");
            private.save_bookmarks();
            private.refresh_bookmarks();
            assert!(private.bookmarks.contains(secret));
            discarded(&mut private, secret);
            private.save_session();
            private.save_cookies();
            private.save_downloads();
            private.save_zoom();
            assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
            drop(private);
            drop(scratch);
            assert!(!dir.exists());
        }

        assert_eq!(normal.settings.homepage, visible);
        assert!(!normal.bookmarks.contains(secret));
        assert_eq!(normal.cookies.lock().unwrap().script_cookies(&url), "k=normal");
        assert_eq!(normal.engine.local_storage.lock().unwrap().get(visible, "k").as_deref(), Some("normal"));
        assert_eq!(normal.browsing_contexts.session(1).lock().unwrap().get(visible, "k").as_deref(), Some("normal"));
        assert_eq!(Session::load(&profile.session_path()).tabs[0].history, [visible]);
    }
}
