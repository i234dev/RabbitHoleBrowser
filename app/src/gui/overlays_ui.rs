//! "Remove intrusive overlays" in the menu, and the notice of what came of
//! it. The page's process does the work and only answers what it was asked:
//! an answer nobody waits for changes nothing here.
//!
//! "Always on this site" is kept here too ([`Kept`]). Which site that is says
//! the browser, from the address it knows the tab to show; the rules a page's
//! process offers for it are read again as if a stranger had written them,
//! and nothing is kept until the user presses.

use std::time::Instant;

use rabbithole_engine::gfx::Rect;
use rabbithole_engine::net::site_of;
use rabbithole_engine::overlays::{rules::{Rule, Rules, MAX_RULE, MAX_TEXT}, valid_rule, Left, MOST_RULES};

use super::chrome::{Action, MenuItem, TOAST_H};
use super::content::{OverlaysDone, ToContent};
use super::pages::OverlaySection;
use super::popup::{NOTICE_GUARD, NOTICE_LIFE};
use super::App;
use crate::profile::{AdblockSites, Profile};

/// What the user keeps: the sites, and the rules for them and for others.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Kept {
    sites: AdblockSites,
    rules: Rules,
}

impl Kept {
    pub(super) fn load(profile: &Profile) -> Kept {
        Kept { sites: AdblockSites::load(&profile.overlay_sites_path()), rules: read_rules(&profile.overlay_rules_path()).map(|r| r.0).unwrap_or_default() }
    }

    fn save(&self, profile: &Profile) {
        self.sites.save(&profile.overlay_sites_path());
        let _ = std::fs::write(profile.overlay_rules_path(), self.rules.serialize());
    }

    /// What the pages' processes are told, each only of its own site
    /// (`frame_gate::settings_for_site`).
    pub(super) fn told(&self) -> std::collections::BTreeMap<String, String> {
        self.sites.sites.iter().map(|site| (site.clone(), self.rules.for_site(site).serialize())).collect()
    }

    /// Choose `site`, with what its page offered.
    /// (For the `host` that offered it: it does not speak for the others.)
    pub(super) fn turn_on(&mut self, site: &str, host: &str, offered: &[String]) {
        self.sites.sites.insert(site.to_string());
        for rule in offered.iter().filter_map(|act| Rule::new(host, act, &valid_rule)) { self.rules.add(rule); }
    }
}

/// An answer that takes longer than this is of no use to who asked.
const ANSWER: std::time::Duration = std::time::Duration::from_secs(10);

/// The rules in a file, however it is written, and the lines that are none.
fn read_rules(path: &std::path::Path) -> std::io::Result<(Rules, usize)> {
    use std::io::Read;
    let mut bytes = Vec::new();
    // (One byte more: it says that there is more.)
    std::fs::File::open(path)?.take(MAX_TEXT as u64 + 1).read_to_end(&mut bytes)?;
    Ok(Rules::parse(&String::from_utf8_lossy(&bytes), &valid_rule))
}

/// What the user asked of the document a tab shows.
#[derive(Default)]
pub struct Overlays {
    /// Number of the last question, never used again.
    last: u32,
    /// The document the tab shows: the epoch of its process and its number
    /// there (`FromContent::Committed`); each process counts from the start.
    shown: (u64, u32),
    /// The question that has no answer yet, and when it was put to the
    /// process of that epoch.
    asked: Option<(u64, u32, Instant)>,
    /// Something is hidden, or the page freed.
    removed: bool,
    /// Rules the page offered for that, and its host when it did, which is
    /// all they are for.
    offered: Vec<String>,
    offered_by: Option<String>,
    notice: Option<Notice>,
}

struct Notice {
    text: &'static str,
    buttons: Vec<Button>,
    made: Instant,
}

/// What the button of the notice does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Button {
    Undo,
    /// Hide also what could not be looked at.
    Anyway,
    /// From now on without being asked, on this site.
    Always,
}

/// The notice on screen.
pub(super) struct OverlayBar {
    pub(super) bar: Rect,
    /// Where the text goes.
    pub(super) line: Rect,
    pub(super) text: &'static str,
    pub(super) buttons: Vec<(Rect, Button)>,
}

impl Button {
    pub(super) fn label(self) -> &'static str {
        match self {
            Button::Undo => "Undo",
            Button::Anyway => "Hide",
            Button::Always => "Always on this site",
        }
    }
}

impl Overlays {
    /// Another document: nothing was asked of it, and what was asked of the
    /// last one is not done to it.
    pub(super) fn new_document(&mut self) {
        let late = self.asked.is_some();
        self.forget();
        if late { self.say_changed(); }
    }

    fn say_changed(&mut self) {
        self.notice = Some(Notice { text: "Nothing removed: the page changed", buttons: Vec::new(), made: Instant::now() });
    }

    /// The document that is now shown.
    pub(super) fn committed(&mut self, epoch: u64, load: u32) {
        self.shown = (epoch, load);
    }

    fn forget(&mut self) {
        *self = Overlays { last: self.last, shown: self.shown, ..Default::default() };
    }

    fn ask(&mut self) -> u32 {
        self.last = self.last.wrapping_add(1);
        self.asked = Some((self.shown.0, self.last, Instant::now()));
        self.last
    }

    /// Its tab came to the screen: who comes to it has the whole time to read
    /// the notice, and no press on its way to it counts.
    pub(super) fn seen(&mut self) {
        if self.shown().is_some() {
            if let Some(n) = &mut self.notice { n.made = Instant::now(); }
        }
    }

    /// The answer to question `ask`; whether it was waited for.
    /// `from`: the epoch of the process and the question. `host`: of the page,
    /// when the site can be kept.
    fn answer(&mut self, from: (u64, u32), done: OverlaysDone, rules: Vec<String>, host: Option<String>, always: bool) -> bool {
        let Some((.., at)) = self.asked.filter(|&(epoch, ask, _)| (epoch, ask) == from) else { return false };
        self.asked = None;
        if at.elapsed() >= ANSWER { return false; }
        if self.offered_by != host {
            self.offered.clear();
            self.offered_by = host;
        }
        let removed = done.hidden || done.freed;
        self.removed |= removed;
        for rule in rules.into_iter().take(MOST_RULES).filter(|_| self.offered_by.is_some()) {
            if rule.len() <= MAX_RULE && self.offered.len() < 2 * MOST_RULES && !self.offered.contains(&rule) { self.offered.push(rule); }
        }
        let buttons = match done.left {
            _ if removed && always && !done.once => vec![Button::Always, Button::Undo],
            _ if removed => vec![Button::Undo],
            Some(Left::Frame | Left::Large) => vec![Button::Anyway],
            _ => Vec::new(),
        };
        self.notice = Some(Notice { text: text(done), buttons, made: Instant::now() });
        true
    }

    fn shown(&self) -> Option<&Notice> {
        self.notice.as_ref().filter(|n| n.made.elapsed() < NOTICE_LIFE)
    }
}

/// The host of a page as its rules name it: the same with and without `www`.
fn host_of(url: &rabbithole_engine::net::Url) -> String {
    let host = url.host.trim_end_matches('.').to_ascii_lowercase();
    match host.strip_prefix("www.") { Some(rest) if rest.contains('.') => rest.to_string(), _ => host }
}

fn text(done: OverlaysDone) -> &'static str {
    match done {
        OverlaysDone { hidden: true, consent: true, .. } => "Cookie dialog hidden, not answered",
        OverlaysDone { hidden: true, freed: true, .. } => "Overlay removed, scrolling restored",
        OverlaysDone { hidden: true, .. } => "Overlay removed",
        OverlaysDone { freed: true, .. } => "Scrolling restored",
        OverlaysDone { left: Some(Left::SignIn), .. } => "Not removed: it is a sign-in or a payment",
        OverlaysDone { left: Some(Left::Typed), .. } => "Not removed: it has text you typed",
        OverlaysDone { left: Some(Left::Opened), .. } => "Not removed: you opened it, close it there",
        OverlaysDone { left: Some(Left::Frame), .. } => "Unreadable frame. Hide anyway?",
        OverlaysDone { left: Some(Left::Large), .. } => "Too large to check. Hide anyway?",
        _ => "Nothing to remove on this page",
    }
}

impl App {
    /// The entries of the main menu.
    pub(super) fn overlay_menu_items(&self) -> Vec<MenuItem> {
        let mut items = vec![MenuItem::new("Remove intrusive overlays", Action::RemoveOverlays).disabled(self.active_web_site().is_none())];
        let removed = self.tab().is_some_and(|t| t.overlays.removed || t.state.overlays_removed);
        if removed {
            items.push(MenuItem::new("Show removed overlays", Action::ShowOverlays));
        }
        let site = self.overlay_site();
        let on = site.as_ref().is_some_and(|s| self.overlay_keep.sites.sites.contains(s));
        // (The menu is long: only where there is something to say of it.)
        if !on && !removed { return items; }
        let label = if on { "Always remove overlays on this site: on" } else { "Always remove overlays on this site: off" };
        items.push(MenuItem::new(label, Action::ToggleSiteOverlays).disabled(site.is_none()));
        items
    }

    /// The site the document on screen may speak for. One with an opaque
    /// origin (a sandboxed one) does not, whatever its address.
    fn overlay_site(&self) -> Option<String> {
        if self.tab()?.opaque { return None; }
        self.active_web_site()
    }

    /// The host of the page on screen, for rules.
    fn page_host(&self) -> Option<String> {
        self.overlay_site()?;
        self.tab()?.current_url.as_ref().map(host_of)
    }

    /// "Always on this site", on or off. The pages that are open follow.
    pub(super) fn toggle_site_overlays(&mut self) {
        let Some(site) = self.overlay_site() else { return };
        let on = !self.overlay_keep.sites.sites.contains(&site);
        self.always_remove_overlays(&site, on);
    }

    fn always_remove_overlays(&mut self, site: &str, on: bool) {
        let here = self.page_host();
        let offer = self.tab().filter(|t| here.is_some() && t.overlays.offered_by == here).map(|t| t.overlays.offered.clone()).unwrap_or_default();
        let host = here.unwrap_or_default();
        self.keep_overlays(|kept| {
            if on { kept.turn_on(site, &host, &offer); } else { kept.sites.sites.remove(site); }
        });
        if !on { self.show_overlays(); }
        self.set_status(if on { format!("Overlays are removed always on {site}") } else { format!("Overlays are no longer removed on {site}") });
    }

    /// Change what is kept. (Another window may have changed it as well. A
    /// private one keeps it until it is closed.)
    fn keep_overlays(&mut self, change: impl FnOnce(&mut Kept)) {
        if !self.options.private { self.overlay_keep = Kept::load(&self.profile); }
        change(&mut self.overlay_keep);
        if !self.options.private { self.overlay_keep.save(&self.profile); }
        self.broadcast_settings();
    }

    /// What `about:settings` shows.
    pub(super) fn overlay_section(&self) -> OverlaySection {
        let Kept { sites, rules } = &self.overlay_keep;
        let sites: Vec<(String, Vec<String>)> = sites.sites.iter().map(|s| (s.clone(), rules.for_site(s).iter().map(|r| r.to_string()).collect())).collect();
        let idle = rules.iter().filter(|r| !sites.iter().any(|(site, _)| r.is_about(site))).count();
        OverlaySection { sites, idle, private: self.options.private }
    }

    /// `rabbithole://overlays/<verb>`; returns a notice for the settings page.
    /// Rules come from the file `path` or, if there is any, from `text`.
    pub(super) fn overlay_action(&mut self, verb: &str, arg: Option<&str>, path: Option<&str>, text: Option<&str>) -> Option<String> {
        match verb {
            "remove" => {
                let site = arg.filter(|s| self.overlay_keep.sites.sites.contains(*s))?.to_string();
                self.keep_overlays(|kept| {
                    kept.sites.sites.remove(&site);
                    kept.rules.forget_site(&site);
                });
                Some(format!("Overlays are no longer removed on {site}, and its rules are forgotten"))
            }
            "export" if !self.options.private => {
                let target = super::downloads::unique_path(&self.download_dir(), "overlay-rules.txt");
                Some(match std::fs::write(&target, self.overlay_keep.rules.serialize()) {
                    // (The folder of the app is out of the user's reach.)
                    #[cfg(target_os = "android")]
                    Ok(()) => {
                        self.publish_export(target);
                        format!("Exporting {} rules to the Downloads folder", self.overlay_keep.rules.len())
                    }
                    #[cfg(not(target_os = "android"))]
                    Ok(()) => format!("Exported {} rules to {}", self.overlay_keep.rules.len(), target.display()),
                    Err(e) => format!("Export failed: {e}"),
                })
            }
            "import" => {
                let path = path.unwrap_or_default().trim().trim_matches('"').to_string();
                let text = text.filter(|t| !t.trim().is_empty() && t.len() <= MAX_TEXT);
                let read = match text {
                    Some(text) => Ok(Rules::parse(text, &valid_rule)),
                    None => read_rules(std::path::Path::new(&path)),
                };
                Some(match read {
                    Ok((rules, mut refused)) => {
                        let mut new = 0;
                        self.keep_overlays(|kept| for rule in rules.iter() {
                            if kept.rules.add(rule.clone()) { new += 1; } else if !kept.rules.iter().any(|r| r == rule) { refused += 1; }
                        });
                        format!("Imported {new} new rules; {refused} lines are not supported or do not fit")
                    }
                    Err(e) => format!("Could not read \u{201c}{path}\u{201d}: {e}"),
                })
            }
            _ => None,
        }
    }

    /// Put a file of the browser's in the Downloads folder of the phone.
    #[cfg(target_os = "android")]
    fn publish_export(&mut self, file: std::path::PathBuf) {
        let Some(proxy) = self.proxy.clone() else { return };
        let id = self.next_download_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // (Android 8 and 9 ask the user first; the copy waits for the answer.)
        super::android::prepare_downloads(false);
        std::thread::spawn(move || {
            let name = file.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let said = match super::android::publish_download(id, &file, &name, false) {
                Ok(p) => format!("Saved {name} to {}", p.location),
                Err(e) => format!("Export failed: {e}"),
            };
            let _ = std::fs::remove_file(&file);
            let _ = proxy.send_event(super::UserEvent::Task(Box::new(move |app: &mut App| app.set_status(said))));
        });
    }

    /// `anyway`: the user was told that it cannot be looked at whole.
    pub(super) fn remove_overlays(&mut self, anyway: bool) {
        if self.active_web_site().is_none() { return; }
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        // (Another process has the tab, and what is on screen is of the last.)
        if tab.content.as_ref().is_some_and(|c| c.epoch != tab.overlays.shown.0) {
            tab.overlays.say_changed();
            self.request_redraw();
            return;
        }
        let (ask, load) = (tab.overlays.ask(), tab.overlays.shown.1);
        tab.send(ToContent::RemoveOverlays { ask, load, anyway });
    }

    pub(super) fn show_overlays(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        tab.overlays.forget();
        if tab.content.as_ref().is_none_or(|c| c.epoch == tab.overlays.shown.0) {
            tab.send(ToContent::ShowOverlays { load: tab.overlays.shown.1 });
        }
        self.request_redraw();
    }

    pub(super) fn overlays_done(&mut self, idx: usize, from: (u64, u32), done: OverlaysDone, rules: Vec<String>) {
        // (Offered where it can be kept, and once.)
        let tab = &self.tabs[idx];
        let url = tab.current_url.as_ref().filter(|u| u.is_http() && !tab.opaque);
        let always = url.is_some_and(|u| !self.overlay_keep.sites.sites.contains(&site_of(&u.host)));
        let host = url.map(host_of);
        if self.tabs[idx].overlays.answer(from, done, rules, host, always) && idx == self.active { self.request_redraw(); }
    }

    /// When the notice on screen goes.
    pub(super) fn overlay_notice_until(&self) -> Option<Instant> {
        self.tab()?.overlays.shown().map(|n| n.made + NOTICE_LIFE)
    }

    /// The notice, below the one of the pop-ups. With two buttons on a narrow
    /// window they go below the text.
    pub(super) fn overlay_bar(&self, area: Rect) -> Option<OverlayBar> {
        let notice = self.tab()?.overlays.shown()?;
        let s = self.chrome().s;
        let two = notice.buttons.len() > 1;
        let most = if two { 560.0 } else { 360.0 } * s;
        let w = (area.w - 32.0 * s).min(most);
        let row = if cfg!(target_os = "android") { 44.0 } else { TOAST_H } * s;
        let stacked = two && w < most;
        let top = self.popup_bar(area).map_or_else(|| self.notices_top(area), |(bar, _)| bar.bottom() + 6.0 * s);
        let bar = Rect::new(area.x + (area.w - w) / 2.0, top, w, if stacked { 2.0 * row } else { row });
        let y = bar.bottom() - row;
        let mut right = bar.right();
        let mut buttons: Vec<(Rect, Button)> = Vec::new();
        for &b in notice.buttons.iter().rev() {
            let w = match b {
                Button::Always if stacked => right - bar.x,
                Button::Always => 170.0 * s,
                _ if stacked => w * 0.35,
                _ => 72.0 * s,
            };
            right -= w;
            buttons.push((Rect::new(right, y, w, row), b));
        }
        Some(OverlayBar { bar, line: Rect::new(bar.x, bar.y, w, row), text: notice.text, buttons })
    }

    /// A press at (x, y) of the window: true when the notice takes it.
    pub(super) fn press_overlay_bar(&mut self, x: f32, y: f32, left: bool) -> bool {
        let Some(OverlayBar { bar, buttons, .. }) = self.overlay_bar(self.chrome().page_area()) else { return false };
        if !bar.contains(x, y) { return false; }
        let settled = self.tab().and_then(|t| t.overlays.shown()).is_some_and(|n| n.made.elapsed() >= NOTICE_GUARD);
        let Some(&(_, button)) = buttons.iter().find(|(r, _)| left && settled && r.contains(x, y)) else { return true };
        // (Asked once.)
        if let Some(tab) = self.tabs.get_mut(self.active) { tab.overlays.notice = None; }
        match button {
            Button::Undo => self.show_overlays(),
            Button::Anyway => self.remove_overlays(true),
            Button::Always => if let Some(site) = self.overlay_site() { self.always_remove_overlays(&site, true); },
        }
        self.request_redraw();
        true
    }

    #[cfg(test)]
    pub(super) fn overlay_notice_for_test(&mut self) {
        let overlays = &mut self.tabs[self.active].overlays;
        let ask = overlays.ask();
        overlays.answer((overlays.shown.0, ask), OverlaysDone { hidden: true, ..Default::default() }, Vec::new(), None, true);
    }

    #[cfg(test)]
    pub(super) fn age_overlay_notice(&mut self, by: std::time::Duration) {
        let idx = self.active;
        if let Some(n) = self.tabs[idx].overlays.notice.as_mut() { n.made -= by; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::snapshots::headless_app;
    use crate::gui::tab::Tab;
    use rabbithole_engine::net::Url;
    use std::time::Duration;

    const DONE: OverlaysDone = OverlaysDone { hidden: true, freed: true, consent: false, once: false, left: None };

    fn app(tag: &str) -> App {
        let mut app = headless_app(tag);
        let mut tab = Tab::new(7);
        tab.current_url = Url::parse("https://a.test/page");
        app.tabs.push(tab);
        app.active = app.tabs.len() - 1;
        app
    }

    fn labels(app: &App) -> Vec<(String, bool)> {
        app.overlay_menu_items().into_iter().map(|i| (i.label, i.enabled)).collect()
    }

    #[test]
    fn only_the_answer_that_was_asked_for_counts() {
        let mut app = app("overlays-ask");
        let (idx, area) = (app.active, app.chrome().page_area());
        app.overlays_done(idx, (0, 0), DONE, vec![".wall".into()]);
        app.overlays_done(idx, (0, 1), DONE, vec![".wall".into()]);
        assert!(app.overlay_bar(area).is_none() && !app.tabs[idx].overlays.removed, "nothing asked");
        app.remove_overlays(false);
        let ask = app.tabs[idx].overlays.asked.unwrap().1;
        app.overlays_done(idx, (0, ask + 1), DONE, Vec::new());
        assert!(app.overlay_bar(area).is_none());
        app.overlays_done(idx, (0, ask), DONE, Vec::new());
        assert_eq!(app.overlay_bar(area).unwrap().text, "Overlay removed, scrolling restored");
        app.age_overlay_notice(NOTICE_LIFE);
        app.overlays_done(idx, (0, ask), DONE, Vec::new());
        assert!(app.overlay_bar(area).is_none(), "answered once");
        // An answer that comes when there is another document is of the last one.
        app.remove_overlays(false);
        let ask = app.tabs[idx].overlays.asked.unwrap().1;
        app.tabs[idx].new_document();
        assert_eq!(app.overlay_bar(area).unwrap().text, "Nothing removed: the page changed");
        app.overlays_done(idx, (0, ask), DONE, Vec::new());
        assert!(!app.tabs[idx].overlays.removed);
        app.tabs[idx].new_document();
        assert!(app.overlay_bar(area).is_none(), "nothing was asked of that one");
    }

    /// The first document of every process has the same number.
    #[test]
    fn a_wish_for_the_page_of_the_last_process_is_not_sent_to_the_next() {
        use crate::gui::content::ContentHandle;
        let mut app = app("overlays-process");
        let (idx, area) = (app.active, app.chrome().page_area());
        let wishes = |sent: Vec<ToContent>| sent.into_iter().filter(|m| matches!(m, ToContent::RemoveOverlays { load: 1, .. } | ToContent::ShowOverlays { load: 1 })).count();
        let (first, sent) = ContentHandle::detached(7, 1, None);
        app.tabs[idx].content = Some(first);
        app.tabs[idx].overlays.committed(1, 1);
        app.remove_overlays(false);
        app.show_overlays();
        assert_eq!(wishes(sent()), 2);
        let (second, sent) = ContentHandle::detached(7, 2, None);
        app.tabs[idx].content = Some(second);
        app.remove_overlays(false);
        assert!(app.overlay_bar(area).unwrap().text.starts_with("Nothing removed") && app.tabs[idx].overlays.asked.is_none());
        app.show_overlays();
        assert_eq!(wishes(sent()), 0);
        app.tabs[idx].overlays.committed(2, 1);
        app.remove_overlays(false);
        assert_eq!(wishes(sent()), 1);
    }

    #[test]
    fn what_cannot_be_looked_at_is_hidden_when_the_user_says_so() {
        let mut app = app("overlays-anyway");
        let (idx, area) = (app.active, app.chrome().page_area());
        for left in [Left::Frame, Left::Large] {
            app.remove_overlays(false);
            let ask = app.tabs[idx].overlays.asked.unwrap().1;
            app.overlays_done(idx, (0, ask), OverlaysDone { left: Some(left), ..Default::default() }, Vec::new());
            let OverlayBar { text, buttons, .. } = app.overlay_bar(area).unwrap();
            let (r, button) = buttons[0];
            assert!(text.ends_with("Hide anyway?") && button == Button::Anyway && !app.tabs[idx].overlays.removed);
            app.age_overlay_notice(Duration::from_secs(1));
            assert!(app.press_overlay_bar(r.x + 5.0, r.y + 5.0, true));
            assert!(app.tabs[idx].overlays.asked.unwrap().1 == ask + 1 && app.overlay_bar(area).is_none());
        }
    }

    #[test]
    fn the_notice_undoes_and_leaves_the_page_the_rest() {
        let mut app = app("overlays-undo");
        let (idx, area) = (app.active, app.chrome().page_area());
        assert_eq!(labels(&app), [("Remove intrusive overlays".to_string(), true)]);
        app.remove_overlays(false);
        let ask = app.tabs[idx].overlays.asked.unwrap().1;
        app.overlays_done(idx, (0, ask), DONE, Vec::new());
        assert_eq!((labels(&app)[1].0.as_str(), labels(&app)[2].0.as_str()), ("Show removed overlays", "Always remove overlays on this site: off"));
        let OverlayBar { bar, line, buttons, .. } = app.overlay_bar(area).unwrap();
        let undo = buttons.iter().find(|b| b.1 == Button::Undo).unwrap().0;
        let (x, y) = (undo.x + undo.w / 2.0, undo.y + undo.h / 2.0);
        assert!(app.over_page_bar(x, y) && !app.press_overlay_bar(x, bar.bottom() + 5.0, true));
        assert!(app.press_overlay_bar(x, y, true) && app.tabs[idx].overlays.removed, "too new for a press");
        app.age_overlay_notice(Duration::from_secs(1));
        assert!(app.press_overlay_bar(line.x + 5.0, line.y + 5.0, true) && app.tabs[idx].overlays.removed, "beside the button");
        assert!(app.press_overlay_bar(x, y, true) && !app.tabs[idx].overlays.removed);
        assert!(app.overlay_bar(area).is_none() && labels(&app).len() == 1);
        app.tabs[idx].current_url = Url::parse("about:settings");
        assert!(labels(&app).iter().all(|(_, enabled)| !enabled));
    }

    #[test]
    fn the_notice_says_what_was_not_done() {
        let left = |left| text(OverlaysDone { left, ..Default::default() });
        assert_eq!(left(None), "Nothing to remove on this page");
        assert!([Left::SignIn, Left::Typed, Left::Opened].into_iter().all(|l| left(Some(l)).starts_with("Not removed: ")));
        assert_eq!(text(OverlaysDone { consent: true, ..DONE }), "Cookie dialog hidden, not answered");
    }

    fn press(app: &mut App, wanted: Button) {
        app.age_overlay_notice(Duration::from_secs(1));
        let area = app.chrome().page_area();
        let (r, _) = app.overlay_bar(area).unwrap().buttons.into_iter().find(|b| b.1 == wanted).unwrap();
        assert!(app.press_overlay_bar(r.x + 3.0, r.y + 3.0, true));
    }

    fn remove(app: &mut App, done: OverlaysDone, rules: &[&str]) {
        let idx = app.active;
        app.remove_overlays(false);
        let ask = app.tabs[idx].overlays.asked.unwrap().1;
        app.overlays_done(idx, (0, ask), done, rules.iter().map(|r| r.to_string()).collect());
    }

    fn kept(app: &App) -> (Vec<(String, String)>, String) {
        (app.content_settings().overlays.into_iter().collect(), std::fs::read_to_string(app.profile.overlay_rules_path()).unwrap_or_default())
    }

    #[test]
    fn a_site_is_kept_with_its_rules_when_the_user_says_always() {
        let mut app = app("overlays-always");
        remove(&mut app, DONE, &[".wall", "+js(rh-unlock-scroll)"]);
        assert_eq!(kept(&app), (vec![], String::new()), "not before");
        press(&mut app, Button::Always);
        let rules = "a.test##.wall\na.test##+js(rh-unlock-scroll)\n".to_string();
        assert_eq!(kept(&app), (vec![("a.test".to_string(), rules.clone())], rules.clone()));
        assert_eq!(labels(&app).last().unwrap().0, "Always remove overlays on this site: on");
        assert_eq!(Kept::load(&app.profile), app.overlay_keep, "after a restart");
        // It is not offered again, and can be left. The rules wait.
        remove(&mut app, DONE, &[".wall"]);
        assert!(app.overlay_bar(app.chrome().page_area()).unwrap().buttons.iter().all(|b| b.1 == Button::Undo));
        app.toggle_site_overlays();
        assert_eq!(kept(&app), (vec![], rules));
        assert_eq!((app.overlay_section().sites.len(), app.overlay_section().idle), (0, 2));
        app.toggle_site_overlays();
        assert!(app.overlay_action("remove", Some("other.test"), None, None).is_none());
        app.overlay_action("remove", Some("a.test"), None, None).unwrap();
        assert_eq!(kept(&app), (vec![], String::new()));
    }

    /// What a page's process says is taken for what a stranger says.
    #[test]
    fn what_a_page_offers_is_for_its_own_site_and_nothing_but_a_rule() {
        let mut app = app("overlays-forged");
        let idx = app.active;
        // Unasked: nothing to press, nothing kept.
        app.overlays_done(idx, (0, 1), DONE, vec![".wall".into()]);
        app.toggle_site_overlays();
        assert_eq!(kept(&app).1, "");
        app.toggle_site_overlays();
        let long = format!(".{}", "x".repeat(600));
        let forged = [".a\nb.test##.b", "b.test##.b", "*", "html", "body", ".c{}*", ".d, body", "+js(other)", &long, ".fine"];
        remove(&mut app, DONE, &forged);
        press(&mut app, Button::Always);
        // (No more are read than may be offered.)
        assert_eq!(kept(&app), (vec![("a.test".to_string(), String::new())], String::new()));
        app.toggle_site_overlays();
        app.tabs[idx].new_document();
        remove(&mut app, DONE, &forged[5..]);
        press(&mut app, Button::Always);
        assert_eq!(kept(&app).1, "a.test##.fine\n");
    }

    #[test]
    fn a_document_that_cannot_speak_for_its_address_is_offered_nothing() {
        let mut app = app("overlays-opaque");
        let idx = app.active;
        app.tabs[idx].opaque = true;
        remove(&mut app, DONE, &[".wall"]);
        assert_eq!(app.overlay_bar(app.chrome().page_area()).unwrap().buttons.len(), 1);
        app.toggle_site_overlays();
        assert_eq!(kept(&app).0, []);
        assert!(!labels(&app).last().unwrap().1);
        // Nor is a cookie dialog kept hidden.
        app.tabs[idx].opaque = false;
        remove(&mut app, OverlaysDone { once: true, ..DONE }, &[]);
        assert_eq!(app.overlay_bar(app.chrome().page_area()).unwrap().buttons.len(), 1);
    }

    /// What was offered for one page is not kept for the next one.
    #[test]
    fn the_rules_of_a_page_go_with_it() {
        let mut app = app("overlays-next");
        let idx = app.active;
        remove(&mut app, DONE, &[".wall"]);
        app.tabs[idx].new_document();
        app.tabs[idx].current_url = Url::parse("https://b.test/");
        app.toggle_site_overlays();
        assert_eq!(kept(&app), (vec![("b.test".to_string(), String::new())], String::new()));
    }

    #[test]
    fn a_private_window_leaves_no_trace() {
        let mut app = app("overlays-private");
        app.options.private = true;
        remove(&mut app, DONE, &[".wall"]);
        press(&mut app, Button::Always);
        let (told, saved) = kept(&app);
        assert_eq!((told, saved.as_str()), (vec![("a.test".to_string(), "a.test##.wall\n".to_string())], ""));
        assert!(!app.profile.overlay_sites_path().exists());
        assert!(app.overlay_action("export", None, None, None).is_none());
    }

    #[test]
    fn rules_are_imported_without_choosing_a_site() {
        let mut app = app("overlays-import");
        let file = app.profile.dir.join("rules of mine.txt");
        std::fs::write(&file, b"! mine\nb.test##.wall\nb.test##.wall\n||ads.test^\nb.test##.x:has-text(a)\nb.test##\xff\xfe\n##.all\nb.test##body\n").unwrap();
        let said = app.overlay_action("import", None, Some(&format!("\"{}\"", file.display())), Some("  ")).unwrap();
        assert!(said.starts_with("Imported 1 new rules; 5 "), "{said}");
        assert_eq!(kept(&app), (vec![], "b.test##.wall\n".to_string()));
        assert!(app.overlay_action("import", None, Some("/nowhere"), None).unwrap().starts_with("Could not read"));
        // Or as they are pasted, which is what there is on a phone.
        let said = app.overlay_action("import", None, Some(""), Some("c.test##.wall\r\nb.test##.wall\r\nnothing")).unwrap();
        assert!(said.starts_with("Imported 1 new rules; 1 "), "{said}");
        app.settings.download_dir = app.profile.dir.display().to_string();
        assert!(app.overlay_action("export", None, None, None).unwrap().starts_with("Exported 2 rules"));
        assert_eq!(std::fs::read_to_string(app.profile.dir.join("overlay-rules.txt")).unwrap(), "b.test##.wall\nc.test##.wall\n");
    }

    #[test]
    fn the_notice_fits_a_phone() {
        let mut app = app("overlays-narrow");
        remove(&mut app, DONE, &[".wall"]);
        for w in [320.0, 1200.0] {
            let OverlayBar { bar, line, buttons, .. } = app.overlay_bar(Rect::new(0.0, 0.0, w * app.chrome().s, 600.0)).unwrap();
            assert_eq!(buttons.len(), 2);
            assert!(buttons.iter().all(|(r, _)| r.x >= bar.x - 0.1 && r.right() <= bar.right() + 0.1 && r.bottom() <= bar.bottom() + 0.1 && r.w >= 70.0));
            assert!(buttons[1].0.right() <= buttons[0].0.x + 0.1 && (w > 400.0 || buttons[0].0.y >= line.bottom() - 0.1));
        }
    }

    fn offers(app: &App) -> usize { app.tab().unwrap().overlays.offered.len() }

    /// The browser can show the address of another site before a document of
    /// it comes, and in place of one.
    #[test]
    fn what_one_site_offered_is_not_kept_for_the_next_address() {
        let mut app = app("overlays-stopped");
        let (idx, area) = (app.active, app.chrome().page_area());
        remove(&mut app, DONE, &[".wall"]);
        assert_eq!(offers(&app), 1);
        app.stop_site_navigation(idx, crate::gui::site_navigation::Notice::Full, Url::parse("https://b.test/"), true);
        assert!(app.overlay_bar(area).is_none() && offers(&app) == 0);
        app.toggle_site_overlays();
        assert_eq!(kept(&app).1, "");
        // Nor if the address alone is another one.
        app.toggle_site_overlays();
        remove(&mut app, DONE, &[".wall"]);
        app.tabs[idx].current_url = Url::parse("https://c.test/");
        press(&mut app, Button::Always);
        assert_eq!(kept(&app).1, "");
    }

    #[test]
    fn only_the_process_that_was_asked_can_answer_and_in_time() {
        let mut app = app("overlays-epoch");
        let (idx, area) = (app.active, app.chrome().page_area());
        app.remove_overlays(false);
        let ask = app.tabs[idx].overlays.asked.unwrap().1;
        app.overlays_done(idx, (1, ask), DONE, vec![".wall".into()]);
        assert!(app.overlay_bar(area).is_none() && offers(&app) == 0);
        app.tabs[idx].overlays.asked.as_mut().unwrap().2 -= ANSWER;
        app.overlays_done(idx, (0, ask), DONE, vec![".wall".into()]);
        assert!(app.overlay_bar(area).is_none() && offers(&app) == 0, "too late");
    }

    #[test]
    fn a_notice_of_a_tab_that_comes_to_the_screen_is_new() {
        let mut app = app("overlays-behind");
        remove(&mut app, DONE, &[".wall"]);
        app.age_overlay_notice(Duration::from_secs(3));
        let idx = app.active;
        app.tabs[idx].overlays.seen();
        let buttons = app.overlay_bar(app.chrome().page_area()).unwrap().buttons;
        let r = buttons.iter().find(|b| b.1 == Button::Always).unwrap().0;
        assert!(app.press_overlay_bar(r.x + 3.0, r.y + 3.0, true));
        assert_eq!(kept(&app).0, [], "a press on its way");
        press(&mut app, Button::Always);
        assert_eq!(kept(&app).0.len(), 1);
    }

    #[test]
    fn a_host_offers_rules_for_itself() {
        let mut app = app("overlays-host");
        let idx = app.active;
        for (url, rule) in [("https://one.a.test/", "one.a.test##.wall\n"), ("https://www.a.test/", "a.test##.wall\n")] {
            app.tabs[idx].new_document();
            app.tabs[idx].current_url = Url::parse(url);
            remove(&mut app, DONE, &[".wall"]);
            press(&mut app, Button::Always);
            assert_eq!(kept(&app), (vec![("a.test".to_string(), rule.to_string())], rule.to_string()));
            app.overlay_action("remove", Some("a.test"), None, None).unwrap();
        }
    }
}
