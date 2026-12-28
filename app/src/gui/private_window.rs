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
            assert!(private.autocookies.sites.is_empty());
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
