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
    /// The question that has no answer yet.
    asked: Option<u32>,
    /// Something is hidden, or the page freed.
    removed: bool,
    notice: Option<Notice>,
}

struct Notice {
    text: &'static str,
    undo: bool,
    made: Instant,
}

impl Overlays {
    /// Another document: nothing was asked of it.
    pub(super) fn new_document(&mut self) {
        *self = Overlays { last: self.last, ..Default::default() };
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
        let undo = done.hidden || done.freed;
        self.removed |= undo;
        self.notice = Some(Notice { text: text(done), undo, made: Instant::now() });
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

    pub(super) fn remove_overlays(&mut self) {
        if self.active_web_site().is_none() { return; }
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let ask = tab.overlays.ask();
        tab.send(ToContent::RemoveOverlays { ask });
    }

    pub(super) fn show_overlays(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        tab.overlays.new_document();
        tab.send(ToContent::ShowOverlays);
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
    pub(super) fn overlay_bar(&self, area: Rect) -> Option<(Rect, &'static str, Option<Rect>)> {
        let notice = self.tab()?.overlays.shown()?;
        let s = self.chrome().s;
        let w = (area.w - 32.0 * s).min(360.0 * s);
        let h = if cfg!(target_os = "android") { 44.0 } else { TOAST_H } * s;
        let top = self.popup_bar(area).map_or_else(|| self.notices_top(area), |(bar, _)| bar.bottom() + 6.0 * s);
        let bar = Rect::new(area.x + (area.w - w) / 2.0, top, w, h);
        Some((bar, notice.text, notice.undo.then(|| Rect::new(bar.right() - 72.0 * s, bar.y, 72.0 * s, h))))
    }

    /// A press at (x, y) of the window: true when the notice takes it.
    pub(super) fn press_overlay_bar(&mut self, x: f32, y: f32, left: bool) -> bool {
        let Some((bar, _, undo)) = self.overlay_bar(self.chrome().page_area()) else { return false };
        if !bar.contains(x, y) { return false; }
        let settled = self.tab().and_then(|t| t.overlays.shown()).is_some_and(|n| n.made.elapsed() >= NOTICE_GUARD);
        if left && settled && undo.is_some_and(|r| r.contains(x, y)) { self.show_overlays(); }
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
        app.remove_overlays();
        let ask = app.tabs[idx].overlays.asked.unwrap();
        app.overlays_done(idx, ask + 1, DONE);
        assert!(app.overlay_bar(area).is_none());
        app.overlays_done(idx, ask, DONE);
        assert_eq!(app.overlay_bar(area).unwrap().1, "Overlay removed, scrolling restored");
        app.age_overlay_notice(NOTICE_LIFE);
        app.overlays_done(idx, ask, DONE);
        assert!(app.overlay_bar(area).is_none(), "answered once");
        // An answer that comes when there is another document is of the last one.
        app.remove_overlays();
        let ask = app.tabs[idx].overlays.asked.unwrap();
        app.tabs[idx].new_document();
        app.overlays_done(idx, ask, DONE);
        assert!(!app.tabs[idx].overlays.removed);
    }

    #[test]
    fn the_notice_undoes_and_leaves_the_page_the_rest() {
        let mut app = app("overlays-undo");
        let (idx, area) = (app.active, app.chrome().page_area());
        assert_eq!(labels(&app), [("Remove intrusive overlays".to_string(), true)]);
        app.remove_overlays();
        let ask = app.tabs[idx].overlays.asked.unwrap();
        app.overlays_done(idx, ask, DONE);
        assert_eq!(labels(&app).last().unwrap().0, "Show removed overlays");
        let (bar, _, undo) = app.overlay_bar(area).unwrap();
        let undo = undo.unwrap();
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
