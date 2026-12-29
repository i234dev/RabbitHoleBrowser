//! "Remove intrusive overlays" in the menu, and the notice of what came of
//! it. The page's process does the work and only answers what it was asked:
//! an answer nobody waits for changes nothing here.

use std::time::Instant;

use rabbithole_engine::gfx::Rect;
use rabbithole_engine::overlays::Left;

use super::chrome::{Action, MenuItem, TOAST_H};
use super::content::{OverlaysDone, ToContent};
use super::popup::{NOTICE_GUARD, NOTICE_LIFE};
use super::App;

/// What the user asked of the document a tab shows.
#[derive(Default)]
pub struct Overlays {
    /// Number of the last question, never used again.
    last: u32,
    /// The document the tab shows: the epoch of its process and its number
    /// there (`FromContent::Committed`); each process counts from the start.
    shown: (u64, u32),
    /// The question that has no answer yet.
    asked: Option<u32>,
    /// Something is hidden, or the page freed.
    removed: bool,
    notice: Option<Notice>,
}

struct Notice {
    text: &'static str,
    button: Option<Button>,
    made: Instant,
}

/// What the button of the notice does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Button {
    Undo,
    /// Hide also what could not be looked at.
    Anyway,
}

impl Button {
    pub(super) fn label(self) -> &'static str {
        match self {
            Button::Undo => "Undo",
            Button::Anyway => "Hide",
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
        self.notice = Some(Notice { text: "Nothing removed: the page changed", button: None, made: Instant::now() });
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
        self.asked = Some(self.last);
        self.last
    }

    /// The answer to question `ask`; whether it was waited for.
    fn answer(&mut self, ask: u32, done: OverlaysDone) -> bool {
        if self.asked != Some(ask) { return false; }
        self.asked = None;
        let removed = done.hidden || done.freed;
        self.removed |= removed;
        let button = match done.left {
            _ if removed => Some(Button::Undo),
            Some(Left::Frame | Left::Large) => Some(Button::Anyway),
            _ => None,
        };
        self.notice = Some(Notice { text: text(done), button, made: Instant::now() });
        true
    }

    fn shown(&self) -> Option<&Notice> {
        self.notice.as_ref().filter(|n| n.made.elapsed() < NOTICE_LIFE)
    }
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
        if self.tab().is_some_and(|t| t.overlays.removed) {
            items.push(MenuItem::new("Show removed overlays", Action::ShowOverlays));
        }
        items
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

    pub(super) fn overlays_done(&mut self, idx: usize, ask: u32, done: OverlaysDone) {
        if self.tabs[idx].overlays.answer(ask, done) && idx == self.active { self.request_redraw(); }
    }

    /// When the notice on screen goes.
    pub(super) fn overlay_notice_until(&self) -> Option<Instant> {
        self.tab()?.overlays.shown().map(|n| n.made + NOTICE_LIFE)
    }

    /// The notice, its text and its button, below the one of the pop-ups.
    pub(super) fn overlay_bar(&self, area: Rect) -> Option<(Rect, &'static str, Option<(Rect, Button)>)> {
        let notice = self.tab()?.overlays.shown()?;
        let s = self.chrome().s;
        let w = (area.w - 32.0 * s).min(360.0 * s);
        let h = if cfg!(target_os = "android") { 44.0 } else { TOAST_H } * s;
        let top = self.popup_bar(area).map_or_else(|| self.notices_top(area), |(bar, _)| bar.bottom() + 6.0 * s);
        let bar = Rect::new(area.x + (area.w - w) / 2.0, top, w, h);
        Some((bar, notice.text, notice.button.map(|b| (Rect::new(bar.right() - 72.0 * s, bar.y, 72.0 * s, h), b))))
    }

    /// A press at (x, y) of the window: true when the notice takes it.
    pub(super) fn press_overlay_bar(&mut self, x: f32, y: f32, left: bool) -> bool {
        let Some((bar, _, button)) = self.overlay_bar(self.chrome().page_area()) else { return false };
        if !bar.contains(x, y) { return false; }
        let settled = self.tab().and_then(|t| t.overlays.shown()).is_some_and(|n| n.made.elapsed() >= NOTICE_GUARD);
        match button.filter(|(r, _)| left && settled && r.contains(x, y)) {
            Some((_, Button::Undo)) => self.show_overlays(),
            Some((_, Button::Anyway)) => {
                // (Asked once.)
                if let Some(tab) = self.tabs.get_mut(self.active) { tab.overlays.notice = None; }
                self.remove_overlays(true);
                self.request_redraw();
            }
            None => {}
        }
        true
    }

    #[cfg(test)]
    pub(super) fn overlay_notice_for_test(&mut self) {
        let overlays = &mut self.tabs[self.active].overlays;
        let ask = overlays.ask();
        overlays.answer(ask, OverlaysDone { hidden: true, ..Default::default() });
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

    const DONE: OverlaysDone = OverlaysDone { hidden: true, freed: true, consent: false, left: None };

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
        app.overlays_done(idx, 0, DONE);
        app.overlays_done(idx, 1, DONE);
        assert!(app.overlay_bar(area).is_none() && !app.tabs[idx].overlays.removed, "nothing asked");
        app.remove_overlays(false);
        let ask = app.tabs[idx].overlays.asked.unwrap();
        app.overlays_done(idx, ask + 1, DONE);
        assert!(app.overlay_bar(area).is_none());
        app.overlays_done(idx, ask, DONE);
        assert_eq!(app.overlay_bar(area).unwrap().1, "Overlay removed, scrolling restored");
        app.age_overlay_notice(NOTICE_LIFE);
        app.overlays_done(idx, ask, DONE);
        assert!(app.overlay_bar(area).is_none(), "answered once");
        // An answer that comes when there is another document is of the last one.
        app.remove_overlays(false);
        let ask = app.tabs[idx].overlays.asked.unwrap();
        app.tabs[idx].new_document();
        assert_eq!(app.overlay_bar(area).unwrap().1, "Nothing removed: the page changed");
        app.overlays_done(idx, ask, DONE);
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
        assert!(app.overlay_bar(area).unwrap().1.starts_with("Nothing removed") && app.tabs[idx].overlays.asked.is_none());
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
            let ask = app.tabs[idx].overlays.asked.unwrap();
            app.overlays_done(idx, ask, OverlaysDone { left: Some(left), ..Default::default() });
            let (_, text, button) = app.overlay_bar(area).unwrap();
            let (r, button) = button.unwrap();
            assert!(text.ends_with("Hide anyway?") && button == Button::Anyway && !app.tabs[idx].overlays.removed);
            app.age_overlay_notice(Duration::from_secs(1));
            assert!(app.press_overlay_bar(r.x + 5.0, r.y + 5.0, true));
            assert!(app.tabs[idx].overlays.asked == Some(ask + 1) && app.overlay_bar(area).is_none());
        }
    }

    #[test]
    fn the_notice_undoes_and_leaves_the_page_the_rest() {
        let mut app = app("overlays-undo");
        let (idx, area) = (app.active, app.chrome().page_area());
        assert_eq!(labels(&app), [("Remove intrusive overlays".to_string(), true)]);
        app.remove_overlays(false);
        let ask = app.tabs[idx].overlays.asked.unwrap();
        app.overlays_done(idx, ask, DONE);
        assert_eq!(labels(&app).last().unwrap().0, "Show removed overlays");
        let (bar, _, undo) = app.overlay_bar(area).unwrap();
        let (undo, button) = undo.unwrap();
        assert_eq!(button, Button::Undo);
        let (x, y) = (undo.x + undo.w / 2.0, undo.y + undo.h / 2.0);
        assert!(app.over_page_bar(x, y) && !app.press_overlay_bar(x, bar.bottom() + 5.0, true));
        assert!(app.press_overlay_bar(x, y, true) && app.tabs[idx].overlays.removed, "too new for a press");
        app.age_overlay_notice(Duration::from_secs(1));
        assert!(app.press_overlay_bar(bar.x + 5.0, y, true) && app.tabs[idx].overlays.removed, "beside the button");
        assert!(app.press_overlay_bar(x, y, true) && !app.tabs[idx].overlays.removed);
        assert!(app.overlay_bar(area).is_none() && labels(&app).len() == 1);
        app.tabs[idx].current_url = Url::parse("about:settings");
        assert_eq!(labels(&app), [("Remove intrusive overlays".to_string(), false)]);
    }

    #[test]
    fn the_notice_says_what_was_not_done() {
        let left = |left| text(OverlaysDone { left, ..Default::default() });
        assert_eq!(left(None), "Nothing to remove on this page");
        assert!([Left::SignIn, Left::Typed, Left::Opened].into_iter().all(|l| left(Some(l)).starts_with("Not removed: ")));
        assert_eq!(text(OverlaysDone { consent: true, ..DONE }), "Cookie dialog hidden, not answered");
    }
}
