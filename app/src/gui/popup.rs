//! Tabs a page asks for. One takes a press of the user the browser itself has
//! seen, and one press opens one tab; the others are blocked, with a small
//! notice that lets the user open the first of them after all.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::gfx::Rect;
use rabbithole_engine::net::Request;

use super::content::{KeyInput, ToContent};
use super::tab::{is_passive_key, ACTIVATION};
use super::{app_links, chrome, client_may_open, App};

/// How long a followed link may take to ask for its tab: a page can be busy
/// when the user clicks. (`window.open` has `ACTIVATION`, from when the page
/// heard of the press.)
pub(super) const LINK_ACTIVATION: Duration = Duration::from_secs(30);
/// How long the notice stays, from the first window it is about.
pub(super) const NOTICE_LIFE: Duration = Duration::from_secs(8);
/// A page that goes on trying gets no second notice this soon after the first.
const NOTICE_REST: Duration = Duration::from_secs(60);
/// The notice may appear under a finger already on its way down.
pub(super) const NOTICE_GUARD: Duration = Duration::from_millis(500);

/// The user's last press in a tab, over its document or one of its frames.
#[derive(Clone, Copy, Debug)]
pub struct Press {
    pub at: Instant,
    /// The middle button, or Ctrl or Cmd held: a tab it opens stays in the
    /// background, unless Shift is held too.
    pub background: bool,
}

impl Press {
    fn of(msg: &ToContent, at: Option<Instant>) -> Option<Press> {
        let (mods, middle) = match msg {
            ToContent::PointerDown { button: button @ (0 | 1), mods, .. } => (mods, *button == 1),
            ToContent::Key(KeyInput { pressed: true, key, mods, .. }) if !is_passive_key(key) => (mods, false),
            _ => return None,
        };
        Some(Press { at: at.unwrap_or_else(Instant::now), background: (middle || mods.ctrl || mods.meta) && !mods.shift })
    }
}

/// The browser's own record of the last press in a tab that has not opened a
/// tab yet. Noted before the page hears of the press; no page has a say in it.
/// Shared with the threads that answer the renderers.
#[derive(Default)]
pub struct Presses(Mutex<Option<Press>>);

impl Presses {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Press>> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[cfg(test)]
    pub fn note(&self, msg: &ToContent) -> Option<Press> {
        self.note_at(msg, None)
    }

    /// Record a press just before dispatch. Time held by the browser while
    /// waiting for the right frame still counts against its lifetime.
    pub(super) fn note_at(&self, msg: &ToContent, at: Option<Instant>) -> Option<Press> {
        let press = Press::of(msg, at);
        if press.is_some() {
            *self.lock() = press;
        } else if matches!(msg, ToContent::PointerUp { .. }) {
            // A click comes with the release, however long the button was held.
            if let Some(press) = self.lock().as_mut() { press.at = at.unwrap_or_else(Instant::now); }
        }
        press
    }

    /// Spend the last press, if it is no older than `within`.
    pub fn take(&self, within: Duration) -> Option<Press> {
        self.lock().take().filter(|press| press.at.elapsed() < within)
    }

    /// When the last press was, if it is no older than `within`. It is not spent.
    pub fn last(&self, within: Duration) -> Option<Instant> {
        self.lock().map(|press| press.at).filter(|at| at.elapsed() < within)
    }

    /// What the press of `at` opened is closed unused: the press counts
    /// again, unless there was another one since.
    pub fn give_back(&self, at: Instant) {
        self.lock().get_or_insert(Press { at, background: false });
    }

    /// A press of the user that no page hears of, for a tab behind.
    pub fn grant(&self) {
        *self.lock() = Some(Press { at: Instant::now(), background: true });
    }

    pub fn forget(&self) {
        *self.lock() = None;
    }

    /// The press was `by` earlier.
    #[cfg(test)]
    pub fn age(&self, by: Duration) {
        if let Some(press) = self.lock().as_mut() { press.at -= by; }
    }
}

/// Windows of one document that were blocked.
#[derive(Default)]
pub struct Blocked {
    pub count: u32,
    /// The first of them that "Open" can open.
    pub request: Option<Request>,
}

impl Blocked {
    pub fn add(&mut self, count: u32, request: Option<Request>) {
        self.count = self.count.saturating_add(count);
        if self.request.is_none() {
            self.request = request.filter(|r| (r.url.is_http() || app_links::taken(&r.url)) && client_may_open(r.client(), &r.url));
        }
    }
}

/// The notice of one document.
pub struct Notice {
    blocked: Blocked,
    made: Instant,
    /// When its tab was on screen first.
    since: Option<Instant>,
    closed: bool,
}

impl Notice {
    fn shown(&self, now: Instant) -> bool {
        !self.closed && self.since.is_some_and(|at| now.saturating_duration_since(at) < NOTICE_LIFE)
    }

    /// Its tab came to the screen.
    pub(super) fn seen(&mut self) {
        if self.since.is_none() && self.made.elapsed() < NOTICE_REST { self.since = Some(Instant::now()); }
    }

    pub fn text(&self) -> String {
        match self.blocked.count {
            0 | 1 if self.blocked.request.as_ref().is_some_and(|r| app_links::taken(&r.url)) => "Link to an app blocked".to_string(),
            0 | 1 => "Pop-up blocked".to_string(),
            n if n > 99 => "Pop-ups blocked (99+)".to_string(),
            n => format!("Pop-ups blocked ({n})"),
        }
    }
}

impl App {
    /// The page of tab `idx` asked for windows without a press.
    pub(super) fn popup_blocked(&mut self, idx: usize, blocked: Blocked) {
        let Some(tab) = self.tabs.get_mut(idx).filter(|_| blocked.count > 0) else { return };
        if tab.popup_notice.as_ref().is_some_and(|n| n.made.elapsed() >= NOTICE_REST) { tab.popup_notice = None; }
        let notice = tab.popup_notice.get_or_insert_with(|| Notice { blocked: Blocked::default(), made: Instant::now(), since: None, closed: false });
        notice.blocked.add(blocked.count, blocked.request);
        if idx != self.active { return; }
        notice.seen();
        if notice.shown(Instant::now()) { self.request_redraw(); }
    }

    /// The notice on screen, if there is one.
    pub(super) fn popup_notice(&self) -> Option<&Notice> {
        self.tab()?.popup_notice.as_ref().filter(|n| n.shown(Instant::now()))
    }

    /// The window is painted: with a notice, one is due when its time is up.
    /// (A fixed time: other events do not put it off as they do a timer.)
    pub(super) fn popup_notice_painted(&mut self) {
        let popup = self.popup_notice().and_then(|n| n.since).map(|at| at + NOTICE_LIFE);
        self.popup_redraw = popup.into_iter().chain(self.overlay_notice_until()).min();
    }

    /// Ask for the redraw that takes the notice off the screen, and again
    /// until there was one; whether it was asked for now.
    pub(super) fn expire_popup_notice(&mut self, now: Instant) -> bool {
        if self.popup_redraw.is_none_or(|due| now < due) { return false; }
        self.popup_redraw = Some(now + Duration::from_millis(500));
        self.request_redraw();
        true
    }

    /// The notice and its button, at the top of the page area.
    pub(super) fn popup_bar(&self, area: Rect) -> Option<(Rect, Option<Rect>)> {
        let notice = self.popup_notice()?;
        let s = self.chrome().s;
        let w = (area.w - 32.0 * s).min(300.0 * s);
        let h = if cfg!(target_os = "android") { 44.0 } else { chrome::TOAST_H } * s;
        let bar = Rect::new(area.x + (area.w - w) / 2.0, self.notices_top(area), w, h);
        let open = notice.blocked.request.is_some().then(|| Rect::new(bar.right() - 72.0 * s, bar.y, 72.0 * s, h));
        Some((bar, open))
    }

    /// Where the notices begin: below the bars that go over the top of the page.
    pub(super) fn notices_top(&self, area: Rect) -> f32 {
        let bars = [self.hang_bar().map(|b| b.0), self.crash_bar().map(|b| b.0)];
        bars.into_iter().flatten().map(|b| b.bottom()).fold(area.y, f32::max) + 8.0 * self.chrome().s
    }

    /// Is (x, y) on a bar the browser shows over the page? The page does not
    /// hear of a finger there.
    #[cfg(any(test, target_os = "android"))]
    pub(super) fn over_page_bar(&self, x: f32, y: f32) -> bool {
        let area = self.chrome().page_area();
        let bars = [self.hang_bar().map(|b| b.0), self.crash_bar().map(|b| b.0), self.popup_bar(area).map(|b| b.0), self.overlay_bar(area).map(|b| b.bar)];
        self.network_prompt.is_some() || self.dialog_covers(x, y) || bars.iter().flatten().any(|bar| bar.contains(x, y))
    }

    /// A press at (x, y) of the window: true when the notice takes it.
    pub(super) fn press_popup_bar(&mut self, x: f32, y: f32, left: bool) -> bool {
        let Some((bar, open)) = self.popup_bar(self.chrome().page_area()) else { return false };
        if !bar.contains(x, y) { return false; }
        if left && open.is_some_and(|r| r.contains(x, y)) && self.popup_notice().and_then(|n| n.since).is_some_and(|at| at.elapsed() >= NOTICE_GUARD) {
            self.open_blocked_popup();
        }
        true
    }

    /// The user's press for this one address: as a link of the page.
    pub(super) fn open_blocked_popup(&mut self) {
        let idx = self.active;
        let Some(notice) = self.tabs.get_mut(idx).and_then(|t| t.popup_notice.as_mut()) else { return };
        notice.closed = true;
        if let Some(request) = notice.blocked.request.take() {
            if app_links::taken(&request.url) {
                self.app_link(idx, request, app_links::By::User);
            } else {
                self.open_link_tab(idx, request, true);
            }
        }
        self.request_redraw();
    }

    #[cfg(test)]
    pub(super) fn active_notice_is_new(&mut self) {
        let idx = self.active;
        self.tabs[idx].popup_notice.as_mut().unwrap().since = Some(Instant::now());
    }

    #[cfg(test)]
    pub(super) fn age_popup_notice(&mut self, by: Duration) {
        let idx = self.active;
        if let Some(n) = self.tabs[idx].popup_notice.as_mut() {
            n.made -= by;
            n.since = n.since.map(|at| at - by);
        }
    }
}

/// The record of a tab without a registry (tests, benches).
pub(super) fn own() -> Arc<Presses> {
    Arc::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_engine::net::{Initiator, Url};
    use rabbithole_engine::Modifiers;

    #[test]
    fn the_notice_opens_only_what_a_link_of_the_page_may() {
        let page = Url::parse_absolute("https://site.test/page").unwrap();
        let request = |url: &str| Request::get(Url::parse_absolute(url).unwrap()).from_client(Initiator::of(&page));
        let mut blocked = Blocked::default();
        for url in ["file:///secret.txt", "about:blank", "data:text/html,x", "javascript:alert(1)"] {
            blocked.add(1, Some(request(url)));
            assert!(blocked.request.is_none(), "{url}");
        }
        blocked.add(1, Some(request("https://first.test/")));
        blocked.add(u32::MAX, Some(request("https://second.test/")));
        assert_eq!((blocked.count, blocked.request.unwrap().url.to_string().as_str()), (u32::MAX, "https://first.test/"));
    }

    #[test]
    fn a_press_opens_one_tab_and_lasts_until_its_release() {
        let presses = Presses::default();
        let mods = Modifiers { ctrl: true, ..Default::default() };
        let up = ToContent::PointerUp { x: 1.0, y: 1.0, button: 0, mods, inside: true };
        assert!(presses.note(&up).is_none() && presses.take(ACTIVATION).is_none(), "a release alone");
        presses.note(&ToContent::PointerDown { x: 1.0, y: 1.0, button: 0, mods, click_count: 1 });
        presses.lock().as_mut().unwrap().at -= ACTIVATION * 2;
        presses.note(&up);
        assert!(presses.take(ACTIVATION).is_some_and(|press| press.background));
        assert!(presses.take(ACTIVATION).is_none(), "spent");
        presses.note(&ToContent::PointerDown { x: 1.0, y: 1.0, button: 2, mods, click_count: 1 });
        presses.note(&ToContent::PointerMove { x: 1.0, y: 1.0, mods });
        assert!(presses.take(ACTIVATION).is_none(), "no press");
    }
}
