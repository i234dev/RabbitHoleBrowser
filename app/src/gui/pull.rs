//! Pull to refresh: a finger that goes down on a page at its very top and
//! drags on downwards pulls the whole page with it, against resistance. The
//! gap above shows a refresh icon; let go past the threshold, the page loads
//! again while the icon turns in a smaller gap, let go before, the page
//! returns.
//!
//! The page takes no part: it does not scroll, lay out or paint. Its last
//! picture is drawn lower ([`App::picture_area`]) and hears nothing.
//!
//! Nothing here depends on the platform; the finger comes from `android.rs`,
//! the only one that begins a pull. Without one `App::pull` is `None` and
//! costs a look at it.

use super::chrome::pal;
use super::App;
use rabbithole_engine::gfx::{Color, FillRule, Paint, PathSeg, Point, Rect};
use std::time::{Duration, Instant};

/// How far (dp) the page goes at most, and what of the finger's way it follows
/// at first.
const REACH: f32 = 160.0;
const FOLLOW: f32 = 0.6;
/// Let go with the page at least this low (dp), and it loads again.
pub const ARMED_AT: f32 = 64.0;
/// The gap (dp) while the icon turns.
pub const REFRESH_GAP: f32 = 56.0;
/// The page moves to where it belongs after the finger lifted.
const SETTLE: Duration = Duration::from_millis(220);
/// The icon turns at least this long, and no longer than that whatever the load does.
const TURN_MIN: Duration = Duration::from_millis(600);
const TURN_MAX: Duration = Duration::from_secs(10);
/// A turn of the icon, and the time between two of its pictures.
const TURN: f32 = 0.9;
const TURN_STEP: Duration = Duration::from_millis(33);
/// The icon's radius (dp).
const ICON: f32 = 9.0;

/// Where the page is (dp) for a finger that went `travel` dp down.
pub fn resist(travel: f32) -> f32 {
    REACH * (1.0 - (-travel.max(0.0) * FOLLOW / REACH).exp())
}

/// What is known of a drag as it may become a pull.
#[derive(Debug, Clone, Copy, Default)]
pub struct Drag {
    /// From where the finger went down.
    pub dx: f32,
    pub dy: f32,
    /// The top of the page was on screen as it went down.
    pub from_top: bool,
    /// The page was told of the finger and left the drag to the browser.
    pub browsers: bool,
    /// Another finger is or was down with it.
    pub paired: bool,
    /// A scroller lies under the finger, as far as the frame on screen says.
    pub over_scroller: bool,
    /// The page's word on whether a pull there moves the page itself.
    pub pulls_page: Option<bool>,
    /// A document of another process took the finger: the frame on screen
    /// cannot speak for it.
    pub in_frame: bool,
    /// `overscroll-behavior` of the root, and `overflow: hidden`.
    pub kept: bool,
    pub locked: bool,
    /// A page control, a scrollbar or the like follows the finger.
    pub holds: bool,
    pub fullscreen: bool,
    /// A menu, a list, the browser's own question or field, or the keyboard.
    pub covered: bool,
    /// Nothing to load again: one of the browser's pages, or no page.
    pub no_reload: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Pull,
    /// The page has yet to say; ask again as long as the finger goes down.
    Ask,
    No(Why),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Direction,
    NotAtTop,
    PageOwned,
    Fingers,
    Scroller,
    Overscroll,
    /// The page does not let itself be scrolled.
    Locked,
    Held,
    Fullscreen,
    Covered,
    NoReload,
}

impl Drag {
    /// Is it a pull? Asked once the browser has the drag.
    pub fn verdict(&self) -> Verdict {
        let no = [
            (!(self.dy > 0.0 && self.dy > self.dx.abs() * 1.5), Why::Direction),
            (!self.from_top, Why::NotAtTop),
            (!self.browsers, Why::PageOwned),
            (self.paired, Why::Fingers),
            (self.kept, Why::Overscroll),
            (self.locked, Why::Locked),
            (self.holds, Why::Held),
            (self.fullscreen, Why::Fullscreen),
            (self.covered, Why::Covered),
            (self.no_reload, Why::NoReload),
            (self.pulls_page == Some(false), Why::Scroller),
        ];
        if let Some(&(_, why)) = no.iter().find(|n| n.0) {
            return Verdict::No(why);
        }
        // A page too busy to answer can still be pulled where nothing but it scrolls.
        if self.pulls_page.is_none() && (self.over_scroller || self.in_frame) { Verdict::Ask } else { Verdict::Pull }
    }

    /// What the record says of a finger that went down and pulled nothing.
    /// (One that goes up scrolls: nobody expects a pull of it.)
    pub fn refused(&self) -> Option<Why> {
        match self.verdict() {
            Verdict::No(why) if self.dy > 0.0 => Some(why),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// The finger is down.
    Held,
    /// Going back, for nothing or when the load is on its way.
    Returning,
    /// The page loads again.
    Refreshing,
}

#[derive(Debug, Clone)]
pub struct Pull {
    stage: Stage,
    /// The finger's way down (dp), never negative.
    travel: f32,
    /// Where the page was (dp) when the stage began, and when that was.
    from: f32,
    since: Instant,
    /// The user asked for less motion: the page does not glide.
    calm: bool,
    /// Where the page is drawn (dp): the same for a whole frame.
    shown: f32,
}

impl Pull {
    pub fn new(now: Instant, calm: bool) -> Pull {
        Pull { stage: Stage::Held, travel: 0.0, from: 0.0, since: now, calm, shown: 0.0 }
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    pub fn shown(&self) -> f32 {
        self.shown
    }

    pub fn armed(&self) -> bool {
        self.stage == Stage::Held && self.shown >= ARMED_AT
    }

    /// The finger went `dy` dp on. What it went up beyond where the pull began
    /// is left for the page to scroll: the pull is over then.
    pub fn drag(&mut self, dy: f32) -> f32 {
        if self.stage != Stage::Held || !dy.is_finite() {
            return 0.0;
        }
        let to = self.travel + dy;
        self.travel = to.max(0.0);
        self.shown = resist(self.travel);
        to.min(0.0)
    }

    /// The finger lifted. True: load the page again.
    pub fn release(&mut self, now: Instant) -> bool {
        let armed = self.armed();
        if self.stage == Stage::Held {
            self.go(if armed { Stage::Refreshing } else { Stage::Returning }, now);
        }
        armed
    }

    /// Put away, whatever it was doing.
    pub fn cancel(&mut self, now: Instant) {
        if self.stage != Stage::Returning {
            self.go(Stage::Returning, now);
        }
    }

    fn go(&mut self, stage: Stage, now: Instant) {
        (self.stage, self.from, self.since) = (stage, self.shown, now);
    }

    /// Time goes on; `under_way`: the load has not brought a page yet. False
    /// when nothing is left to show.
    pub fn step(&mut self, now: Instant, under_way: bool) -> bool {
        let mut age = now.saturating_duration_since(self.since);
        if self.stage == Stage::Refreshing && age >= TURN_MIN && (!under_way || age >= TURN_MAX) {
            self.go(Stage::Returning, now);
            age = Duration::ZERO;
        }
        let to = match self.stage {
            Stage::Held => return true,
            Stage::Returning => 0.0,
            Stage::Refreshing => REFRESH_GAP,
        };
        let left = if self.calm { 0.0 } else { (1.0 - age.as_secs_f32() / SETTLE.as_secs_f32()).max(0.0) };
        self.shown = to + (self.from - to) * left * left * left;
        self.stage == Stage::Refreshing || left > 0.0
    }

    /// The time to the next picture; `None` while the finger decides.
    pub fn next_step(&self, now: Instant) -> Option<Duration> {
        match self.stage {
            Stage::Held => None,
            Stage::Refreshing if self.calm || now.saturating_duration_since(self.since) >= SETTLE => Some(TURN_STEP),
            _ => Some(Duration::from_millis(8)),
        }
    }
}

/// The pull of a window and what it belongs to.
#[derive(Debug, Clone)]
#[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))] // (Never made there.)
pub(crate) struct Pulled {
    pub pull: Pull,
    tab: u64,
    width: u32,
    /// The document that is loaded again: its content thread and number.
    document: (u64, u64),
}

impl App {
    /// The page area where the page is drawn: lower while it is pulled down.
    pub(crate) fn picture_area(&self) -> Rect {
        let area = self.chrome().page_area();
        let down = self.pull_offset().min((area.h - 1.0).max(0.0));
        Rect::new(area.x, area.y + down, area.w, area.h - down)
    }

    /// How far down the page is drawn (whole device px).
    pub(crate) fn pull_offset(&self) -> f32 {
        self.pull.as_ref().map_or(0.0, |p| (p.pull.shown * self.ui_scale()).round())
    }

    /// The same for a new press: where the page is that it lands on. (The
    /// finger that pulls keeps its place on the page area.)
    pub(crate) fn pull_offset_for_press(&self) -> f32 {
        if self.pull.as_ref().is_some_and(|p| p.pull.stage != Stage::Held) { self.pull_offset() } else { 0.0 }
    }

    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn pull_held(&self) -> bool {
        self.pull.as_ref().is_some_and(|p| p.pull.stage == Stage::Held)
    }

    /// Is the top of the page on screen?
    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn page_at_top(&self) -> bool {
        self.tab().is_some_and(|t| t.scroll.1 <= 0.01 && t.visual.y <= 0.01)
    }

    /// What the window and its tab say of a drag; the caller adds what it
    /// knows of the finger.
    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn pull_state(&self) -> Drag {
        let Some(tab) = self.tab() else { return Drag { no_reload: true, ..Default::default() } };
        let own = tab.current_url.as_ref().is_none_or(|u| !(u.is_http() || matches!(u.scheme.as_str(), "file" | "data" | "blob")));
        Drag {
            kept: tab.state.overscroll_kept,
            locked: tab.state.scroll_lock_y,
            holds: self.pull.is_some() || self.scrollbar_drag.is_some() || self.mouse_down.is_some() || self.tab_drag.is_some(),
            fullscreen: self.fullscreen || self.page_fullscreen || tab.state.fullscreen,
            covered: self.pull_covered() || self.ui_focus != super::UiFocus::Page,
            no_reload: own || tab.isolation_notice.is_some(),
            ..Default::default()
        }
    }

    /// [`App::pull_state`] with what is known of the point `css` where the
    /// finger went down; `said`: the page's answer to it.
    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn pull_state_at(&self, css: (f32, f32), said: Option<bool>) -> Drag {
        let state = self.pull_state();
        let Some(tab) = self.tab() else { return state };
        let (in_frame, pulls_page) = tab.embeds.pull_word(tab.frame.as_ref(), css, tab.scroll, said);
        let over_scroller = tab.frame.as_ref().is_none_or(|f| f.scroll_container_at_axis(css, tab.scroll, true));
        Drag { in_frame, pulls_page, over_scroller, ..state }
    }

    fn pull_covered(&self) -> bool {
        self.menu.is_some() || self.dropdown.is_some() || self.context_menu.is_some() || self.sign_in().is_some() || self.app_ask().is_some() || self.network_prompt.is_some()
    }

    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn begin_pull(&mut self, calm: bool) {
        let width = self.window_size().width;
        let Some(tab) = self.tab() else { return };
        self.pull = Some(Pulled { pull: Pull::new(Instant::now(), calm), tab: tab.id, width, document: (0, 0) });
        self.scroll_anim = None;
    }

    /// The finger went `dy` px on; what is left for the page to scroll.
    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn drag_pull(&mut self, dy: f32) -> f32 {
        let s = self.ui_scale();
        let Some(p) = self.pull.as_mut() else { return dy };
        let rest = p.pull.drag(dy / s) * s;
        if rest < 0.0 {
            self.pull = None;
        }
        self.request_redraw();
        rest
    }

    /// The finger lifted.
    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn release_pull(&mut self) {
        let Some(p) = self.pull.as_mut() else { return };
        if p.pull.release(Instant::now()) {
            super::crash::event(format_args!("pull to refresh"));
            let document = self.shown_document();
            if let Some(p) = self.pull.as_mut() {
                p.document = document;
            }
            self.reload(false);
        }
        self.request_redraw();
    }

    /// The finger was lost or is not alone: the page returns. A page that is
    /// being loaded again already goes on.
    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn cancel_pull(&mut self) {
        if let Some(p) = self.pull.as_mut().filter(|p| p.pull.stage == Stage::Held) {
            p.pull.cancel(Instant::now());
            self.request_redraw();
        }
    }

    fn shown_document(&self) -> (u64, u64) {
        self.tab().map_or((0, 0), |t| (t.content.as_ref().map_or(0, |c| c.epoch), t.document))
    }

    /// Advance the pull; called before each frame and wake-up (which draws).
    pub(crate) fn tick_pull(&mut self) {
        if self.pull.is_none() {
            return;
        }
        let shown = self.shown_document();
        let (id, loading, moved, notice) = self.tab().map_or((0, false, false, false), |t| (t.id, t.is_loading(), t.scroll.1 > 0.01, t.isolation_notice.is_some() || t.state.fullscreen));
        let (width, covered) = (self.window_size().width, self.pull_covered());
        let away = self.hidden || self.suspended_at.is_some() || self.page_fullscreen || self.fullscreen || notice;
        let Some(p) = self.pull.as_mut() else { return };
        // Another page, another window or none: at once.
        if away || p.tab != id || p.width != width {
            self.pull = None;
            return self.request_redraw();
        }
        let now = Instant::now();
        if covered || (moved && p.pull.stage == Stage::Held) {
            p.pull.cancel(now);
        }
        let arrived = shown.1 != 0 && shown != p.document;
        if !p.pull.step(now, loading && !arrived) {
            self.pull = None;
            self.request_redraw();
        }
    }

    /// When the pull wants its next picture.
    pub(crate) fn pull_wakeup(&self) -> Option<Instant> {
        let now = Instant::now();
        self.pull.as_ref().and_then(|p| p.pull.next_step(now)).map(|d| now + d)
    }

    /// The gap over a pulled page and the icon in it. `area`: where the page is.
    pub(crate) fn draw_pull(&mut self, area: Rect) {
        let Some(p) = self.pull.as_ref().map(|p| p.pull.clone()) else { return };
        let whole = self.chrome().page_area();
        let gap = Rect::new(whole.x, whole.y, whole.w, area.y - whole.y);
        if gap.h < 1.0 {
            return;
        }
        let s = self.ui_scale();
        let bg = self.tab().and_then(|t| t.frame.as_ref()).map(|f| f.background).filter(|c| c.a > 0).unwrap_or(pal().page_bg).with_alpha(255);
        // Legible on the page's color, whatever the theme is.
        let light = 0.299 * bg.r as f32 + 0.587 * bg.g as f32 + 0.114 * bg.b as f32 > 140.0;
        let ink = if light { Color::rgb(0x24, 0x37, 0x46) } else { Color::rgb(0xf0, 0xf7, 0xf9) };
        let progress = (p.shown / ARMED_AT).clamp(0.0, 1.0);
        let turning = p.stage == Stage::Refreshing;
        let ready = turning || p.armed();
        let turn = if turning { p.since.elapsed().as_secs_f32() / TURN } else { progress * 0.5 };
        let arc = if turning { 0.75 } else { 0.8 * progress };
        // It comes down from under the toolbar with the page, then stays in the middle.
        let center = (gap.x + gap.w / 2.0, area.y - (REFRESH_GAP * s / 2.0).max(gap.h / 2.0));
        self.canvas.push_clip(gap);
        self.canvas.fill_rect(gap, bg);
        draw_arrow(&mut self.canvas, center, ICON * s, 2.2 * s, turn, arc, !turning, ink.with_alpha(if ready { 255 } else { 130 }));
        self.canvas.pop_clip();
    }
}

/// An open circle of `arc` turns from `turn` on, with an arrow's head at its end.
#[allow(clippy::too_many_arguments)]
fn draw_arrow(canvas: &mut rabbithole_engine::gfx::Canvas, (cx, cy): (f32, f32), radius: f32, width: f32, turn: f32, arc: f32, head: bool, color: Color) {
    const PIECES: usize = 40;
    if arc <= 0.02 {
        return;
    }
    let at = |t: f32, r: f32| {
        let a = (turn + t) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
        (cx + a.cos() * r, cy + a.sin() * r)
    };
    // One shape: pieces drawn one over another would show in a translucent color.
    let pieces = ((PIECES as f32 * arc).ceil() as usize).max(2);
    let mut points: Vec<(f32, f32)> = Vec::with_capacity(2 * pieces + 4);
    points.extend((0..=pieces).map(|i| at(arc * i as f32 / pieces as f32, radius + width / 2.0)));
    if head {
        let ahead = 0.13 * arc.min(1.0) / 0.8;
        points.extend([at(arc, radius + width * 1.9), at(arc + ahead, radius), at(arc, radius - width * 1.9)]);
    }
    points.extend((0..=pieces).rev().map(|i| at(arc * i as f32 / pieces as f32, radius - width / 2.0)));
    let path: Vec<PathSeg> = points.iter().enumerate()
        .map(|(i, &(x, y))| if i == 0 { PathSeg::MoveTo(Point { x, y }) } else { PathSeg::LineTo(Point { x, y }) })
        .chain([PathSeg::Close]).collect();
    canvas.fill_path(&path, FillRule::NonZero, &Paint::Solid(color));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::snapshots::headless_app;
    use crate::gui::tab::Tab;
    use rabbithole_engine::net::Url;

    /// A drag straight down from the top of a page that has nothing against it.
    fn good() -> Drag {
        Drag { dy: 30.0, from_top: true, browsers: true, pulls_page: Some(true), ..Default::default() }
    }

    fn after(t: Instant, ms: u64) -> Instant {
        t + Duration::from_millis(ms)
    }

    /// The way of a finger that lowers the page to `dp`.
    fn travel(dp: f32) -> f32 {
        -(1.0 - dp / REACH).ln() * REACH / FOLLOW
    }

    #[test]
    fn a_drag_down_from_the_top_pulls() {
        assert_eq!(good().verdict(), Verdict::Pull);
        assert_eq!(Drag { dx: 10.0, ..good() }.verdict(), Verdict::Pull);
    }

    #[test]
    fn what_must_not_pull() {
        for (drag, why) in [
            (Drag { dy: -30.0, ..good() }, Why::Direction),
            (Drag { dx: 25.0, ..good() }, Why::Direction),
            (Drag { dy: 0.0, ..good() }, Why::Direction),
            (Drag { from_top: false, ..good() }, Why::NotAtTop),
            (Drag { browsers: false, ..good() }, Why::PageOwned),
            (Drag { paired: true, ..good() }, Why::Fingers),
            (Drag { pulls_page: Some(false), ..good() }, Why::Scroller),
            (Drag { kept: true, ..good() }, Why::Overscroll),
            (Drag { locked: true, ..good() }, Why::Locked),
            (Drag { holds: true, ..good() }, Why::Held),
            (Drag { fullscreen: true, ..good() }, Why::Fullscreen),
            (Drag { covered: true, ..good() }, Why::Covered),
            (Drag { no_reload: true, ..good() }, Why::NoReload),
        ] {
            assert_eq!(drag.verdict(), Verdict::No(why), "{drag:?}");
        }
    }

    #[test]
    fn a_silent_page_is_asked_again_only_where_something_in_it_may_scroll() {
        let silent = Drag { pulls_page: None, ..good() };
        assert_eq!(silent.verdict(), Verdict::Pull);
        assert_eq!(Drag { over_scroller: true, ..silent }.verdict(), Verdict::Ask);
        assert_eq!(Drag { in_frame: true, ..silent }.verdict(), Verdict::Ask);
        assert_eq!(Drag { over_scroller: true, ..good() }.verdict(), Verdict::Pull, "the page said it is at its top");
        assert_eq!(Drag { over_scroller: true, dy: -1.0, ..silent }.verdict(), Verdict::No(Why::Direction));
    }

    #[test]
    fn a_refusal_is_told_only_of_a_finger_that_goes_down() {
        assert_eq!(good().refused(), None);
        assert_eq!(Drag { locked: true, ..good() }.refused(), Some(Why::Locked));
        assert_eq!(Drag { dx: 300.0, ..good() }.refused(), Some(Why::Direction));
        assert_eq!(Drag { dy: -40.0, locked: true, ..good() }.refused(), None);
        assert_eq!(Drag { over_scroller: true, pulls_page: None, ..good() }.refused(), None, "still asking");
    }

    #[test]
    fn the_page_follows_with_resistance() {
        assert_eq!(resist(0.0), 0.0);
        assert_eq!(resist(-5.0), 0.0);
        let mut last = 0.0;
        for way in [10.0, 50.0, 100.0, 300.0, 1000.0] {
            let at = resist(way);
            assert!(at > last && at < way * FOLLOW + 0.01 && at <= REACH, "{way}: {at}");
            last = at;
        }
    }

    #[test]
    fn let_go_past_the_threshold_it_loads_and_the_gap_stays_until_a_page_comes() {
        let t = Instant::now();
        let mut p = Pull::new(t, false);
        assert_eq!(p.drag(travel(ARMED_AT) + 40.0), 0.0);
        assert!(p.armed());
        // Held still it stays where it is, and asks for no picture.
        assert!(p.step(after(t, 5000), false) && p.armed());
        assert_eq!(p.next_step(t), None);
        let up = after(t, 5000);
        assert!(p.release(up));
        assert!(!p.release(up), "once");
        assert!(p.step(after(up, 100), true));
        assert!(p.shown() > REFRESH_GAP);
        assert!(p.step(after(up, 3000), true));
        assert_eq!((p.stage(), p.shown()), (Stage::Refreshing, REFRESH_GAP));
        assert!(p.step(after(up, 3010), false));
        assert_eq!(p.stage(), Stage::Returning);
        assert!(!p.step(after(up, 3500), false));
        assert_eq!(p.shown(), 0.0);
    }

    #[test]
    fn a_load_that_ends_at_once_or_never_does_not_hold_the_gap() {
        for (under_way, open, over) in [(false, 500, 700), (true, 9_900, 10_100)] {
            let t = Instant::now();
            let mut p = Pull::new(t, false);
            p.drag(400.0);
            assert!(p.release(t));
            assert!(p.step(after(t, open), under_way));
            assert_eq!(p.stage(), Stage::Refreshing);
            assert!(p.step(after(t, over), under_way));
            assert_eq!(p.stage(), Stage::Returning);
            assert!(!p.step(after(t, over + 300), under_way));
        }
    }

    #[test]
    fn let_go_early_or_dragged_back_up_nothing_loads() {
        let t = Instant::now();
        let mut p = Pull::new(t, false);
        p.drag(travel(ARMED_AT) - 5.0);
        assert!(!p.release(t));
        assert!(p.step(after(t, 100), false) && p.shown() > 0.0);
        assert!(!p.step(after(t, 400), false));

        let mut p = Pull::new(t, false);
        p.drag(300.0);
        assert!(p.armed());
        assert_eq!(p.drag(-280.0), 0.0);
        assert!(!p.armed() && p.shown() > 0.0);
        assert_eq!(p.drag(-50.0), -30.0, "the rest is the page's to scroll");
        assert_eq!(p.shown(), 0.0);
        assert!(!p.release(t));
    }

    #[test]
    fn a_cancelled_pull_returns_and_loads_nothing() {
        let t = Instant::now();
        let mut p = Pull::new(t, false);
        p.drag(400.0);
        p.cancel(t);
        assert!(!p.armed() && !p.release(t));
        assert_eq!(p.drag(50.0), 0.0, "the finger has it no longer");
        assert!(!p.step(after(t, 300), false));
    }

    #[test]
    fn with_less_motion_the_page_does_not_glide() {
        let t = Instant::now();
        let mut p = Pull::new(t, true);
        p.drag(400.0);
        assert!(p.release(t) && p.step(t, true));
        assert_eq!(p.shown(), REFRESH_GAP);
        p.cancel(after(t, 700));
        assert!(!p.step(after(t, 700), true));
        assert_eq!(p.shown(), 0.0);
    }

    fn app(url: &str) -> App {
        let mut app = headless_app("pull");
        let mut tab = Tab::new(77);
        tab.current_url = Url::parse(url);
        app.tabs.push(tab);
        app.active = app.tabs.len() - 1;
        app.ui_focus = crate::gui::UiFocus::Page;
        app
    }

    #[test]
    fn the_window_says_what_forbids_a_pull() {
        let forbids = |app: &App| {
            let state = app.pull_state();
            Drag { dy: 30.0, from_top: app.page_at_top(), browsers: true, pulls_page: Some(true), ..state }.verdict()
        };
        let mut a = app("https://example.test/");
        assert_eq!(forbids(&a), Verdict::Pull);
        let at = a.active;
        a.tabs[at].scroll.1 = 5.0;
        assert_eq!(forbids(&a), Verdict::No(Why::NotAtTop));
        a.tabs[at].scroll.1 = 0.0;
        a.tabs[at].visual = crate::gui::visual::Visual { scale: 2.0, x: 0.0, y: 30.0 };
        assert_eq!(forbids(&a), Verdict::No(Why::NotAtTop), "zoomed in, below its top");
        a.tabs[at].visual.y = 0.0;
        assert_eq!(forbids(&a), Verdict::Pull, "zoomed in, at its top");
        a.tabs[at].state.overscroll_kept = true;
        assert_eq!(forbids(&a), Verdict::No(Why::Overscroll));
        a.tabs[at].state.overscroll_kept = false;
        a.tabs[at].state.scroll_lock_y = true;
        assert_eq!(forbids(&a), Verdict::No(Why::Locked));
        a.tabs[at].state.scroll_lock_y = false;
        a.page_fullscreen = true;
        assert_eq!(forbids(&a), Verdict::No(Why::Fullscreen));
        a.page_fullscreen = false;
        a.ui_focus = crate::gui::UiFocus::Url;
        assert_eq!(forbids(&a), Verdict::No(Why::Covered));
        a.ui_focus = crate::gui::UiFocus::Page;
        a.begin_pull(false);
        assert_eq!(forbids(&a), Verdict::No(Why::Held), "one at a time");
        for url in ["about:home", "about:settings", "about:blank", "rabbithole://x/"] {
            assert_eq!(forbids(&app(url)), Verdict::No(Why::NoReload), "{url}");
        }
    }

    /// A sheet that locks the page keeps it from being pulled; taken away, a
    /// pull loads the page again.
    #[test]
    fn a_page_freed_from_an_overlay_can_be_pulled() {
        use rabbithole_engine::{Engine, Viewport};
        let html = format!("{}<style>.stop-scroll {{ overscroll-behavior: contain }}</style>", include_str!("../../../tests/pages/overlays/sheet-open.html"));
        let mut engine = Engine::new_bundled_fonts_only();
        engine.scripting = true;
        let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 400.0, height: 700.0 });
        engine.tick(&mut page);
        let mut a = app("https://example.test/");
        let at = a.active;
        let mut verdict = |page: &rabbithole_engine::Page| {
            a.tabs[at].state.overscroll_kept = engine.overscroll_kept(page);
            a.tabs[at].state.scroll_lock_y = engine.viewport_scroll_lock(page).1;
            let said = Some(engine.pull_reaches_page(page, (200.0, 100.0), (200.0, 100.0)));
            Drag { dy: 30.0, from_top: a.page_at_top(), browsers: true, pulls_page: said, ..a.pull_state() }.verdict()
        };
        assert_eq!(verdict(&page), Verdict::No(Why::Overscroll));
        engine.remove_overlays(&mut page, false);
        assert_eq!(verdict(&page), Verdict::Pull);
        engine.show_overlays(&mut page);
        assert_eq!(verdict(&page), Verdict::No(Why::Overscroll));
    }

    #[test]
    fn a_pulled_page_is_drawn_lower_and_goes_back_whatever_happens() {
        let mut a = app("https://example.test/");
        let area = a.chrome().page_area();
        assert_eq!(a.picture_area(), area);
        assert_eq!(a.pull_wakeup(), None);
        let view = a.view_for(a.active);
        let pull = |a: &mut App| {
            a.begin_pull(false);
            assert_eq!(a.drag_pull(100.0), 0.0);
            assert!(a.picture_area().y > area.y);
        };
        pull(&mut a);
        assert_eq!(a.picture_area().bottom(), area.bottom());
        assert!(a.view_for(a.active) == view, "the page keeps its size");
        // The finger that pulls keeps its place; a later press lands on what it shows.
        let at = winit::dpi::PhysicalPosition::new(200.0, area.y as f64 + 150.0);
        assert_eq!(a.to_css(at), Some((200.0, 150.0)));
        a.cancel_pull();
        let down = a.pull_offset();
        assert!(down > 0.0 && !a.pull_held());
        assert_eq!(a.to_css(at), Some((200.0, 150.0 - down)));
        assert!(a.pull_wakeup().is_some());

        a.pull = None;
        pull(&mut a);
        a.windowless_size = winit::dpi::PhysicalSize::new(800, 1200);
        a.tick_pull();
        assert!(a.pull.is_none(), "the phone turned");
        a.begin_pull(false);
        a.hidden = true;
        a.tick_pull();
        assert!(a.pull.is_none(), "the app is out of view");
        a.hidden = false;
        a.begin_pull(false);
        a.tabs.push(Tab::new(78));
        a.active = a.tabs.len() - 1;
        a.tick_pull();
        assert!(a.pull.is_none(), "another tab");
        a.begin_pull(false);
        a.drag_pull(300.0);
        let at = a.active;
        a.tabs[at].scroll.1 = 40.0;
        a.tick_pull();
        assert!(a.pull.is_some() && !a.pull_held(), "a script scrolled the page");
    }
}
