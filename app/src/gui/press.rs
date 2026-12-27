//! The pressed state of the play button of a blocked video. A tap on the
//! button is acknowledged at once by the app's own thread: the page may keep
//! its thread busy for many seconds before it handles the tap, and the user
//! would otherwise see nothing happen. The state is only an acknowledgement;
//! the page-side check decides what the tap does (see `media.js`).
//!
//! Where the buttons are comes with each frame (`Frame::blocked_buttons`), so
//! no answer from the page is needed at tap time. The state lasts until the
//! frame no longer lists the button (the video showed its first picture, or it
//! failed, or the page changed), the page reports that it took the tap itself
//! (`FromContent::PressRejected`), the page navigates, its process dies, or
//! [`PRESS_LIMIT`] passes.

use super::App;
use rabbithole_engine::gfx::{Color, Rect};
use std::time::{Duration, Instant};

/// The most a pressed state is kept (the video may take 25 s to start).
pub(crate) const PRESS_LIMIT: Duration = Duration::from_secs(60);
/// The ring moves one step this often (a full-window redraw is costly).
pub(crate) const RING_STEP: Duration = Duration::from_millis(250);
const DOTS: u32 = 8;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ButtonPress {
    pub tab_id: u64,
    /// The button's touch target in document CSS px (as the last frame lists it).
    pub target: Rect,
    pub since: Instant,
}

fn contains(r: &Rect, x: f32, y: f32) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

impl ButtonPress {
    pub(crate) fn expired(&self, now: Instant) -> bool {
        now.duration_since(self.since) >= PRESS_LIMIT
    }

    /// Which of the ring's dots is brightest after `elapsed`.
    pub(crate) fn phase(elapsed: Duration) -> u32 {
        (elapsed.as_millis() / RING_STEP.as_millis()) as u32 % DOTS
    }
}

impl App {
    /// The listed play-button target under a page point (viewport CSS px) of
    /// the active tab.
    pub(crate) fn blocked_button_at(&self, css: (f32, f32)) -> Option<Rect> {
        let tab = self.tab()?;
        let frame = tab.frame.as_ref()?;
        let (dx, dy) = (css.0 + tab.scroll.0, css.1 + tab.scroll.1);
        frame.blocked_buttons.iter().map(|(r, _)| *r).find(|r| contains(r, dx, dy))
    }

    /// A press on `target` of the active tab is waiting for the page.
    pub(crate) fn press_pending_at(&self, target: Rect) -> bool {
        let Some(tab) = self.tab() else { return false };
        self.button_press.as_ref().is_some_and(|p| p.tab_id == tab.id && p.target == target && !p.expired(Instant::now()))
    }

    pub(crate) fn begin_button_press(&mut self, target: Rect) {
        let Some(tab) = self.tab() else { return };
        self.button_press = Some(ButtonPress { tab_id: tab.id, target, since: Instant::now() });
        self.request_redraw();
    }

    pub(crate) fn clear_button_press(&mut self) {
        if self.button_press.take().is_some() {
            self.request_redraw();
        }
    }

    /// A frame of tab `tab_id` arrived: the press goes on only while the frame
    /// still lists the button, and follows it if the page moved it.
    pub(crate) fn press_after_frame(&mut self, tab_id: u64) {
        let Some(p) = self.button_press.clone() else { return };
        if p.tab_id != tab_id {
            return;
        }
        let Some(frame) = self.tabs.iter().find(|t| t.id == tab_id).and_then(|t| t.frame.as_ref()) else {
            return self.clear_button_press();
        };
        let (cx, cy) = (p.target.x + p.target.w / 2.0, p.target.y + p.target.h / 2.0);
        match frame.blocked_buttons.iter().map(|(r, _)| *r).find(|r| contains(r, cx, cy)) {
            Some(r) => {
                if r != p.target {
                    self.button_press = Some(ButtonPress { target: r, ..p });
                }
            }
            None => self.clear_button_press(),
        }
    }

    /// The disc of the pressed state around the button at `r` (screen px):
    /// the ring and its dots lie inside it, so it bounds everything drawn.
    pub(crate) fn press_disc(r: Rect) -> Rect {
        let side = r.w.min(r.h);
        let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        Rect::new(cx - side * 0.45, cy - side * 0.45, side * 0.9, side * 0.9)
    }

    /// The pixels the pressed state touches right now (None: it is not drawn).
    pub(crate) fn press_rect(&self) -> Option<Rect> {
        let p = self.button_press.as_ref()?;
        if self.tab().map(|t| t.id) != Some(p.tab_id) || p.expired(Instant::now()) {
            return None;
        }
        Some(Self::press_disc(self.doc_to_screen(p.target)))
    }

    /// The pressed state over the page, below banners and menus.
    pub(crate) fn draw_button_press(&mut self, area: Rect) {
        let Some(p) = self.button_press.clone() else { return };
        if self.tab().map(|t| t.id) != Some(p.tab_id) || p.expired(Instant::now()) {
            return;
        }
        let r = self.doc_to_screen(p.target);
        let side = r.w.min(r.h);
        let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let disc = Self::press_disc(r);
        self.canvas.push_clip(area);
        self.canvas.fill_rounded_rect(disc, disc.w / 2.0, Color::rgba(255, 255, 255, 70));
        let phase = ButtonPress::phase(p.since.elapsed());
        let ring = side * 0.30;
        let dot = (side * 0.09).max(2.0);
        for k in 0..DOTS {
            let angle = (k as f32) * std::f32::consts::TAU / DOTS as f32;
            let (x, y) = (cx + ring * angle.cos(), cy + ring * angle.sin());
            // The dot at `phase` is the brightest; the ones behind it fade.
            let behind = (DOTS + phase - k) % DOTS;
            let alpha = 255u32.saturating_sub(behind * 30) as u8;
            self.canvas.fill_rounded_rect(Rect::new(x - dot / 2.0, y - dot / 2.0, dot, dot), dot / 2.0, Color::rgba(255, 255, 255, alpha));
        }
        self.canvas.pop_clip();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::content::{Frame, Pixels};
    use crate::gui::snapshots::headless_app;
    use crate::gui::tab::Tab;
    use std::sync::Arc;

    fn frame_with(buttons: Vec<(Rect, bool)>) -> Frame {
        Frame {
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            remote_revision: 0,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            mattes: Default::default(),
            backdrop: Default::default(),
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            unders: Default::default(),
            seq: 1,
            canvas: Arc::new(Pixels::from_slice(1, 1, &[PAGE])),
            tiles: None,
            origin: (0.0, 0.0),
            scale: 1.0,
            scroll: (0.0, 0.0),
            content: (1200.0, 3000.0), min_scroll_x: 0.0,
            background: Color::rgb(0x20, 0x20, 0x20),
            #[cfg(target_os = "android")]
            hold_scroll: false,
            #[cfg(target_os = "android")]
            remote_revision: 0,
            layers: Vec::new(),
            video: Vec::new(),
            raster_timing: None,
            scroll_containers: Arc::new(Vec::new()), touch_areas: Default::default(),
            blocked_buttons: Arc::new(buttons),
        }
    }

    /// An app with one tab (id returned) showing a frame that lists `buttons`.
    fn app_with(buttons: Vec<(Rect, bool)>) -> (App, u64) {
        let mut app = headless_app("press");
        let id = app.next_tab_id;
        app.next_tab_id += 1;
        let mut t = Tab::new(id);
        t.frame = Some(frame_with(buttons));
        app.tabs.push(t);
        app.active = app.tabs.len() - 1;
        (app, id)
    }

    /// A dark page, so that the translucent white disc shows on it.
    const PAGE: u32 = 0xff202020;
    const BUTTON: Rect = Rect { x: 300.0, y: 200.0, w: 54.0, h: 54.0 };

    #[test]
    fn the_ring_steps_four_times_a_second_and_wraps() {
        assert_eq!(ButtonPress::phase(Duration::ZERO), 0);
        assert_eq!(ButtonPress::phase(Duration::from_millis(249)), 0);
        assert_eq!(ButtonPress::phase(Duration::from_millis(250)), 1);
        assert_eq!(ButtonPress::phase(Duration::from_millis(250 * 8)), 0);
    }

    #[test]
    fn a_press_expires_after_the_limit() {
        let p = ButtonPress { tab_id: 1, target: BUTTON, since: Instant::now() - PRESS_LIMIT - Duration::from_secs(1) };
        assert!(p.expired(Instant::now()));
        let fresh = ButtonPress { since: Instant::now(), ..p };
        assert!(!fresh.expired(Instant::now()));
    }

    #[test]
    fn a_listed_button_is_found_at_a_tap_and_nothing_is_found_without_one() {
        let (mut app, _) = app_with(vec![(BUTTON, false)]);
        assert_eq!(app.blocked_button_at((320.0, 220.0)), Some(BUTTON));
        assert_eq!(app.blocked_button_at((10.0, 10.0)), None);
        // The page scroll moves the document under the viewport point.
        app.tabs[0].scroll = (0.0, 100.0);
        assert_eq!(app.blocked_button_at((320.0, 120.0)), Some(BUTTON));
        // No blocked video: nothing to find, nothing pending, no timer.
        let (app, _) = app_with(Vec::new());
        assert_eq!(app.blocked_button_at((320.0, 220.0)), None);
        assert!(app.button_press.is_none());
        assert!(app.next_wakeup().is_none(), "no wake-up without a pending press");
    }

    #[test]
    fn a_pending_press_swallows_a_second_tap_only_on_the_same_button() {
        let (mut app, _) = app_with(vec![(BUTTON, false)]);
        assert!(!app.press_pending_at(BUTTON));
        app.begin_button_press(BUTTON);
        assert!(app.press_pending_at(BUTTON));
        assert!(!app.press_pending_at(Rect::new(0.0, 0.0, 48.0, 48.0)));
        // After the limit a tap is forwarded again.
        app.button_press.as_mut().unwrap().since = Instant::now() - PRESS_LIMIT - Duration::from_secs(1);
        assert!(!app.press_pending_at(BUTTON));
    }

    #[test]
    fn the_press_ends_when_a_frame_no_longer_lists_the_button_and_follows_a_moved_one() {
        let (mut app, id) = app_with(vec![(BUTTON, false)]);
        app.begin_button_press(BUTTON);
        // The page started the video: the frame lists the button as starting.
        app.tabs[0].frame = Some(frame_with(vec![(BUTTON, true)]));
        app.press_after_frame(id);
        assert!(app.button_press.is_some(), "kept while the video starts");
        // The page moved it a little: the ring follows.
        let moved = Rect::new(300.0, 215.0, 54.0, 54.0);
        app.tabs[0].frame = Some(frame_with(vec![(moved, true)]));
        app.press_after_frame(id);
        assert_eq!(app.button_press.as_ref().map(|p| p.target), Some(moved));
        // The first picture showed: the frame no longer lists it.
        app.tabs[0].frame = Some(frame_with(Vec::new()));
        app.press_after_frame(id);
        assert!(app.button_press.is_none());
        // A frame of another tab changes nothing.
        let (mut app, id) = app_with(vec![(BUTTON, false)]);
        app.begin_button_press(BUTTON);
        app.tabs[0].frame = Some(frame_with(Vec::new()));
        app.press_after_frame(id + 99);
        assert!(app.button_press.is_some());
    }

    #[test]
    fn the_press_ends_when_the_page_takes_the_tap_navigates_or_dies() {
        use crate::gui::content::FromContent;
        // Messages from a content thread count only with its current epoch.
        let _guard = crate::gui::snapshots::lock();
        let mut app = headless_app("press-ends");
        let idx = app.new_tab(Some("data:text/html,x"), false);
        app.active = idx;
        let id = app.tabs[idx].id;
        app.tabs[idx].frame = Some(frame_with(vec![(BUTTON, false)]));
        let epoch = |app: &App| app.tabs[idx].content.as_ref().unwrap().epoch;
        app.begin_button_press(BUTTON);
        let e = epoch(&app);
        app.on_content(None, id, e, FromContent::PressRejected);
        assert!(app.button_press.is_none(), "the page handled the tap itself");
        app.begin_button_press(BUTTON);
        app.on_content(None, id, e, FromContent::Crashed("renderer gone".into()));
        assert!(app.button_press.is_none(), "the renderer died");
        // A crash replaces the content thread: the new epoch speaks now.
        let e = epoch(&app);
        app.begin_button_press(BUTTON);
        app.on_content(None, id, e, FromContent::Committed { load: 0, url: rabbithole_engine::net::Url::parse("https://example.test/next").unwrap(), title: String::new(), push_history: true, source: Default::default(), opaque: false });
        assert!(app.button_press.is_none(), "the page navigated");
    }

    #[test]
    fn the_pressed_state_is_drawn_at_once_and_the_ring_wakes_the_app_four_times_a_second() {
        let (mut app, _) = app_with(vec![(BUTTON, false)]);
        let area = app.chrome().page_area();
        let before = {
            app.paint(1200, 800);
            app.canvas.data.clone()
        };
        app.begin_button_press(BUTTON);
        app.paint(1200, 800);
        let r = app.doc_to_screen(BUTTON);
        let at = |c: &rabbithole_engine::gfx::Canvas| c.data[(r.y + r.h / 2.0) as usize * c.width as usize + (r.x + r.w / 2.0) as usize];
        assert_ne!(at(&app.canvas), before[(r.y + r.h / 2.0) as usize * app.canvas.width as usize + (r.x + r.w / 2.0) as usize], "the disc is on the button");
        let wake = app.next_wakeup().expect("a pending press wakes the app");
        let in_ms = wake.saturating_duration_since(Instant::now()).as_millis();
        assert!(in_ms >= 150 && in_ms <= RING_STEP.as_millis(), "{in_ms} ms: at most four redraws a second");
        let _ = area;
    }
}
