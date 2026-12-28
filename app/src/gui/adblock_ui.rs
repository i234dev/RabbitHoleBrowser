//! Ad and tracker blocking in the UI: the per-site switch in the main menu,
//! the filter-list section of `about:settings` and the list update.

use super::chrome::Action;
use super::pages::AdblockSection;
use super::{App, UserEvent};
use crate::gui::chrome::MenuItem;
use rabbithole_engine::net::{blocker, site_of};
use std::time::Duration;

impl App {
    /// The registrable site of the active tab when it shows a web page.
    pub(crate) fn active_web_site(&self) -> Option<String> {
        let u = self.tab()?.current_url.as_ref()?;
        u.is_http().then(|| site_of(&u.host))
    }

    /// The main-menu entry for ads and trackers: per site on web pages,
    /// the global switch elsewhere (internal pages are never blocked).
    pub(crate) fn ads_menu_item(&self) -> MenuItem {
        if !self.settings.block_trackers {
            return MenuItem::new("Block ads & trackers (off everywhere)", Action::ToggleTrackerBlocking);
        }
        match self.active_web_site() {
            Some(site) if self.adblock_sites.sites.contains(&site) => MenuItem::new("Ads & trackers: allowed on this site", Action::ToggleSiteAds),
            Some(_) => {
                let n = self.tab().map(|t| t.state.blocked).unwrap_or(0);
                let label = if n > 0 { format!("Ads & trackers: blocked on this site ({n})") } else { "Ads & trackers: blocked on this site".to_string() };
                MenuItem::new(&label, Action::ToggleSiteAds)
            }
            None => MenuItem::new("Allow ads & trackers", Action::ToggleTrackerBlocking),
        }
    }

    /// Switch the blocker for the current site and reload the tab.
    pub(crate) fn toggle_site_ads(&mut self) {
        let Some(site) = self.active_web_site() else { return };
        let allowed = if self.adblock_sites.sites.remove(&site) {
            false
        } else {
            self.adblock_sites.sites.insert(site.clone());
            true
        };
        self.save_adblock_sites();
        self.broadcast_settings();
        self.set_status(if allowed { format!("Ads and trackers allowed on {site}") } else { format!("Ads and trackers blocked on {site}") });
        self.reload_tab(self.active);
    }

    /// The main-menu entry for video autoplay on the current web page.
    pub(crate) fn autoplay_menu_item(&self) -> MenuItem {
        match self.active_web_site() {
            Some(site) if self.autoplay_sites.sites.contains(&site) => MenuItem::new("Video autoplay: allowed on this site", Action::ToggleSiteAutoplay),
            Some(_) => MenuItem::new("Video autoplay: blocked (tap to play)", Action::ToggleSiteAutoplay),
            None => MenuItem::new("Video autoplay: blocked (tap to play)", Action::ToggleSiteAutoplay).disabled(true),
        }
    }

    /// Allow or block video autoplay for the current site and reload the tab.
    pub(crate) fn toggle_site_autoplay(&mut self) {
        let Some(site) = self.active_web_site() else { return };
        let allowed = if self.autoplay_sites.sites.remove(&site) {
            false
        } else {
            self.autoplay_sites.sites.insert(site.clone());
            true
        };
        if !self.options.private {
            self.autoplay_sites.save(&self.profile.autoplay_sites_path());
        }
        self.broadcast_settings();
        self.set_status(if allowed { format!("Video autoplay allowed on {site}") } else { format!("Video autoplay blocked on {site}") });
        self.reload_tab(self.active);
    }

    /// Private windows keep the list in memory only.
    fn save_adblock_sites(&self) {
        if !self.options.private {
            self.adblock_sites.save(&self.profile.adblock_sites_path());
        }
    }

    /// What `about:settings` shows about the blocker.
    pub(crate) fn adblock_section(&self) -> AdblockSection {
        AdblockSection {
            lists: blocker::list_status(&self.lists_dir),
            sites: self.adblock_sites.sites.iter().cloned().collect(),
            updating: self.adblock_updating,
            private: self.options.private,
        }
    }

    /// `rabbithole://adblock/<verb>`; returns a notice for the settings page.
    pub(crate) fn adblock_action(&mut self, verb: &str, arg: Option<&str>) -> Option<String> {
        match verb {
            "remove" => {
                let site = arg.unwrap_or_default().to_string();
                if self.adblock_sites.sites.remove(&site) {
                    self.save_adblock_sites();
                    self.broadcast_settings();
                    Some(format!("Removed the blocking exception for {site} (reload its tabs to apply)"))
                } else {
                    None
                }
            }
            "update" => self.update_filter_lists(),
            _ => None,
        }
    }

    fn update_filter_lists(&mut self) -> Option<String> {
        if self.options.private {
            return Some("Filter lists cannot be updated from a private window".into());
        }
        if self.adblock_updating {
            return Some("An update is already running".into());
        }
        let proxy = self.proxy.clone()?;
        let window = self.window_number();
        self.adblock_updating = true;
        let mut fetcher = self.engine.loader.fetcher.clone();
        fetcher.timeout = Duration::from_secs(60);
        fetcher.max_body = fetcher.max_body.max(32 << 20);
        let dir = self.profile.dir.clone();
        let _ = std::thread::Builder::new().name("adblock-update".into()).spawn(move || {
            let results = blocker::download_lists(&fetcher, &dir);
            let msg = summarize_update(&results);
            let _ = proxy.send_event(UserEvent::window_task(window, move |app: &mut App| {
                app.adblock_updating = false;
                app.finish_filter_update(&msg);
            }));
        });
        Some("Updating filter lists…".into())
    }

    fn finish_filter_update(&mut self, msg: &str) {
        self.set_status(msg.to_string());
        for i in 0..self.tabs.len() {
            let on_settings = self.tabs[i].current_url.as_ref().map(|u| u.scheme == "about" && u.path == "settings").unwrap_or(false);
            if on_settings {
                let url = self.tabs[i].current_url.clone().unwrap();
                self.show_about_page_with(i, &url, false, Some(msg));
            }
        }
    }
}

impl App {
    /// "Add to home screen": ask the page for its manifest and icon links.
    pub(crate) fn add_to_home_screen(&mut self) {
        #[cfg(target_os = "android")]
        {
            if self.active_web_site().is_none() {
                self.set_status("Only web pages can be added to the home screen");
            } else if !super::android::can_pin_shortcut() {
                self.set_status("This launcher cannot pin shortcuts");
            } else {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.shortcut_asked = true;
                }
                self.send_active(super::content::ToContent::ShortcutLinks);
                self.set_status("Preparing the shortcut…");
            }
        }
        #[cfg(not(target_os = "android"))]
        self.set_status("Add to home screen is only available on Android");
    }

    /// A tab's answer to the shortcut the user asked for, about the page the
    /// browser knows it shows. None when nothing was asked.
    pub(crate) fn asked_shortcut(&mut self, idx: usize, mut links: super::shortcut::PageLinks) -> Option<super::shortcut::PageLinks> {
        let tab = self.tabs.get_mut(idx)?;
        if !std::mem::take(&mut tab.shortcut_asked) {
            return None;
        }
        links.page = tab.current_url.clone().filter(rabbithole_engine::net::Url::is_http)?;
        Some(links)
    }

    /// The page's links arrived: fetch the manifest and icon off the UI
    /// thread, then ask the launcher to pin the shortcut.
    pub(crate) fn pin_shortcut(
        &mut self, links: super::shortcut::PageLinks,
        network: Option<rabbithole_engine::net::local_network::LocalNetwork>,
    ) {
        let Some(proxy) = self.proxy.clone() else { return };
        let window = self.window_number();
        let fetcher = self.engine.loader.fetcher.clone();
        let _ = std::thread::Builder::new().name("pin-shortcut".into()).spawn(move || {
            let mut fetcher = fetcher;
            if let Some(network) = network { fetcher.local_network = Some(network); }
            let sc = super::shortcut::build(&fetcher, &links);
            let _ = proxy.send_event(UserEvent::window_task(window, move |app: &mut App| {
                #[cfg(target_os = "android")]
                {
                    let ok = super::android::pin_shortcut(&sc.id, &sc.label, &sc.url, &sc.icon.argb, sc.icon.w as i32, sc.icon.h as i32);
                    app.set_status(if ok { format!("Adding “{}” to the home screen", sc.label) } else { "The launcher did not accept the shortcut".to_string() });
                }
                #[cfg(not(target_os = "android"))]
                app.set_status(format!("Shortcut for {} ready ({}x{} icon)", sc.label, sc.icon.w, sc.icon.h));
            }));
        });
    }
}

/// One line for the notice: each list's new version or the reason it failed.
pub(crate) fn summarize_update(results: &[(&'static str, Result<String, String>)]) -> String {
    let parts: Vec<String> = results
        .iter()
        .map(|(name, r)| match r {
            Ok(v) => format!("{name} updated to {v}"),
            Err(e) => format!("{name} not updated ({e})"),
        })
        .collect();
    parts.join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_summary_lists_both_outcomes() {
        let r = vec![("easylist", Ok("202612091200".to_string())), ("easyprivacy", Err("HTTP 503".to_string()))];
        assert_eq!(summarize_update(&r), "easylist updated to 202612091200; easyprivacy not updated (HTTP 503)");
    }
}
