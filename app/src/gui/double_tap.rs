//! A double tap fits a text block to the screen, up to its natural size.
//! A second tap shows the whole layout again. This applies to reduced pages
//! even when their content fits within 980 CSS px, and also to pages that
//! overflow and have no phone viewport. Only those pages wait for two taps.

use super::content::ToContent;
use super::visual::Visual;
use super::App;
use rabbithole_engine::gfx::Rect;
use std::time::{Duration, Instant};

type Point = (f32, f32);

/// A second tap comes this soon.
#[cfg(target_os = "android")]
pub(super) const TIMEOUT: Duration = Duration::from_millis(300);
/// And this near (logical px).
#[cfg(target_os = "android")]
pub(super) const SLOP: f32 = 100.0;

const DURATION: Duration = Duration::from_millis(250);
/// Unzoomed text is legible; a double tap shows it this much larger.
const LEGIBLE: f32 = 1.2;

/// A scale and the point of the document at the screen's corner (CSS px).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shown {
    pub scale: f32,
    pub corner: Point,
}

/// The page on its way from one zoom to another.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ZoomAnim {
    tab: u64,
    since: Instant,
    from: Shown,
    to: Shown,
}

impl ZoomAnim {
    fn at(&self, now: Instant) -> (Shown, bool) {
        let t = (now.saturating_duration_since(self.since).as_secs_f32() / DURATION.as_secs_f32()).min(1.0);
        if t >= 1.0 {
            return (self.to, true);
        }
        let e = t * t * (3.0 - 2.0 * t);
        let mix = |a: f32, b: f32| a + (b - a) * e;
        // Even in how much is on screen, so that the point both ends share
        // stays where it is.
        let scale = 1.0 / mix(1.0 / self.from.scale, 1.0 / self.to.scale);
        (Shown { scale, corner: (mix(self.from.corner.0, self.to.corner.0), mix(self.from.corner.1, self.to.corner.1)) }, false)
    }
}

/// Choose a scale relative to the fitted layout. `base` is the reduction
/// already applied to the page. A normal page starts at one.
fn target(now: Shown, tap: Point, block: Option<Rect>, last: Option<f32>, (min, max): (f32, f32), vp: Point, page: Point, base: f32) -> Shown {
    let fit = block.filter(|b| b.w > 0.0 && b.h > 0.0).map(|b| {
        // Five px of screen beside it, or two, as far as the page goes.
        let margin = |px: f32| (px * b.w / (vp.0 * base)).floor();
        let (mut left, mut right) = (margin(5.0), margin(5.0));
        if left > b.x {
            left = b.x.max(0.0);
            right = left.max(margin(2.0));
        }
        let room = (page.0 - b.right()).max(0.0);
        if right > room {
            right = room;
            left = left.min(right.max(margin(2.0)));
        }
        let mut scale = (vp.0 / (b.w + left + right)).min(1.0 / base);
        if now.scale < min * LEGIBLE {
            scale = scale.max(min * LEGIBLE);
        }
        (Rect::new(b.x - left, b.y, b.w + left + right, b.h), scale.clamp(min, max))
    });
    let again = last.is_some_and(|l| (l - now.scale).abs() < 1e-3 && (l - min).abs() > 1e-3);
    let clamp = |scale: f32, corner: Point| {
        let axis = |at: f32, page: f32, vp: f32| at.clamp(0.0, (page - vp / scale).max(0.0));
        Shown { scale, corner: (axis(corner.0, page.0, vp.0), axis(corner.1, page.1, vp.1)) }
    };
    match fit {
        Some((b, scale)) if !again && (scale - now.scale).abs() >= 0.01 => {
            let (w, h) = (vp.0 / scale, vp.1 / scale);
            // In the middle: the block when it fits, else the tap. (One whose
            // width gave the scale fits, whatever the rounding.)
            let x = if b.w <= w + 0.01 { b.x + b.w / 2.0 } else { tap.0 };
            let y = if b.h <= h + 0.01 { b.y + b.h / 2.0 } else { tap.1 };
            clamp(scale, (x - w / 2.0, y - h / 2.0))
        }
        // Out, about the tap.
        _ => {
            let k = now.scale / min;
            clamp(min, (tap.0 - (tap.0 - now.corner.0) * k, tap.1 - (tap.1 - now.corner.1) * k))
        }
    }
}

impl App {
    /// Does a double tap zoom the active tab's page?
    pub(crate) fn double_tap_zooms(&self) -> bool {
        let view = self.view_for(self.active);
        self.tab().is_some_and(|t| t.state.double_tap && t.can_pinch()
            && (view.viewport_meta.is_some_and(|zoom| zoom < 1.0) || t.content_size().0 > view.viewport.width + 0.15))
    }

    /// A double tap at a point of the layout viewport (CSS px): the page says
    /// what block is there.
    pub(crate) fn double_tap(&mut self, x: f32, y: f32) {
        if let Some(tab) = self.tab_mut() {
            tab.double_tapped = Some((x + tab.scroll.0, y + tab.scroll.1));
            tab.send(ToContent::BlockAt { x, y });
        }
    }

    /// The page's answer (document CSS px).
    pub(crate) fn double_tap_block(&mut self, idx: usize, block: Option<Rect>) {
        let view = self.view_for(self.active);
        let (vp, base) = (view.viewport, view.viewport_meta.unwrap_or(1.0).min(1.0));
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        let Some(tap) = tab.double_tapped.take() else { return };
        if idx != self.active || !self.double_tap_zooms() {
            return;
        }
        let tab = &mut self.tabs[idx];
        let from = Shown { scale: tab.visual.scale, corner: (tab.scroll.0 + tab.visual.x, tab.scroll.1 + tab.visual.y) };
        let block = block.filter(|b| [b.x, b.y, b.w, b.h].iter().all(|v| v.is_finite()));
        let to = target(from, tap, block, tab.double_tap_scale, tab.zoom_limits(), (vp.width, vp.height), tab.content_size(), base);
        tab.double_tap_scale = Some(to.scale);
        tab.zoomed_by_hand = true;
        self.scroll_anim = None;
        self.zoom_anim = Some(ZoomAnim { tab: self.tabs[idx].id, since: Instant::now(), from, to });
        self.request_redraw();
    }

    /// Advance the zoom; called on every turn of the loop.
    pub(crate) fn tick_zoom(&mut self) {
        let Some(a) = self.zoom_anim else { return };
        if self.tab().is_none_or(|t| t.id != a.tab) {
            return self.stop_zoom();
        }
        let (at, done) = a.at(Instant::now());
        let scroll = self.tab().map_or((0.0, 0.0), |t| t.scroll);
        let vp = self.css_viewport();
        let wanted = Visual { scale: at.scale, x: at.corner.0 - scroll.0, y: at.corner.1 - scroll.1 };
        let (visual, rest) = wanted.pan(0.0, 0.0, (vp.width, vp.height));
        self.set_visual(visual, true);
        if rest != (0.0, 0.0) {
            self.scroll_layout(scroll, rest.0, rest.1);
        }
        if done {
            self.stop_zoom();
        }
        self.request_redraw();
    }

    /// The zoom ends where it is (a finger came down, or it is there).
    pub(crate) fn stop_zoom(&mut self) {
        if self.zoom_anim.take().is_some() {
            self.end_pinch();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VP: Point = (360.0, 640.0);
    const PAGE: Point = (800.0, 3000.0);
    const LIMITS: Point = (1.0, 5.0);

    #[test]
    fn a_double_tap_zooms_in_on_the_block_and_the_next_one_out() {
        let block = Some(Rect::new(400.0, 1000.0, 200.0, 100.0));
        let now = Shown { scale: 1.0, corner: (300.0, 800.0) };
        let to = target(now, (450.0, 1050.0), block, None, LIMITS, VP, PAGE, 1.0);
        assert_eq!(to.scale, 1.2);
        // The block is in the middle of the screen (300 x 533 CSS px now).
        assert!((to.corner.0 - 350.0).abs() < 1.0 && (to.corner.1 - (1050.0 - 640.0 / 2.4)).abs() < 1.0, "{to:?}");
        let out = target(to, (450.0, 1050.0), block, Some(1.2), LIMITS, VP, PAGE, 1.0);
        assert_eq!(out.scale, 1.0);
        // The tapped point stays under the finger.
        let at = |s: Shown| ((450.0 - s.corner.0) * s.scale, (1050.0 - s.corner.1) * s.scale);
        assert!((at(out).0 - at(to).0).abs() < 0.1 && (at(out).1 - at(to).1).abs() < 0.1);
    }

    #[test]
    fn a_page_zoomed_far_in_goes_back_to_legible_text() {
        let block = Some(Rect::new(0.0, 1000.0, 200.0, 2000.0));
        let now = Shown { scale: 4.0, corner: (20.0, 1500.0) };
        let to = target(now, (50.0, 1550.0), block, None, LIMITS, VP, PAGE, 1.0);
        assert_eq!((to.scale, to.corner.0), (1.0, 0.0));
        assert_eq!(to.corner.1, 1550.0 - 320.0, "a block taller than the screen: the tap is in the middle");
        // Nothing there: out.
        assert_eq!(target(now, (50.0, 1550.0), None, None, LIMITS, VP, PAGE, 1.0).scale, 1.0);
        // The page's own limits hold.
        assert_eq!(target(Shown { scale: 2.0, ..now }, (50.0, 1550.0), block, None, (2.0, 5.0), VP, PAGE, 1.0).scale, 2.4);
    }

    #[test]
    fn tap_fits_a_column_on_a_reduced_page_and_tapping_again_shows_everything() {
        let page = (980.0, 4000.0);
        let vp = (980.0, 1742.0);
        let base = 360.0 / 980.0;
        let now = Shown { scale: 1.0, corner: (0.0, 0.0) };
        let tap = (720.0, 1120.0);
        let column = Some(Rect::new(500.0, 990.0, 460.0, 400.0));
        let to = target(now, tap, column, None, LIMITS, vp, page, base);
        assert!(to.scale > 2.0 && to.scale < 2.14);
        assert!(to.corner.0 < 500.0 && to.corner.0 + vp.0 / to.scale > 960.0);
        let out = target(to, tap, column, Some(to.scale), LIMITS, vp, page, base);
        assert_eq!((out.scale, out.corner.0), (1.0, 0.0));
        let small = Some(Rect::new(640.0, 990.0, 150.0, 400.0));
        let to = target(now, tap, small, None, LIMITS, vp, page, base);
        assert!((to.scale * base - 1.0).abs() < 1e-5);
    }

    #[test]
    fn the_way_there_keeps_the_common_point_still() {
        let a = ZoomAnim { tab: 1, since: Instant::now(), from: Shown { scale: 1.0, corner: (0.0, 0.0) }, to: Shown { scale: 2.0, corner: (100.0, 50.0) } };
        // Document point (200, 100) is at (200, 100) on screen at both ends.
        for ms in [0, 60, 125, 200, 250, 900] {
            let (s, done) = a.at(a.since + Duration::from_millis(ms));
            assert!(((200.0 - s.corner.0) * s.scale - 200.0).abs() < 0.01 && ((100.0 - s.corner.1) * s.scale - 100.0).abs() < 0.01, "{ms}: {s:?}");
            assert_eq!(done, ms >= 250);
        }
    }
}
