//! The visual viewport: the part of the layout viewport a zoomed page shows
//! on screen (pinch zoom).
//!
//! The layout viewport is what it always was (`Tab::scroll`, the size
//! `App::css_viewport` gives, where fixed boxes sit): zooming in moves a
//! smaller window over it and relayouts nothing. Everything the page is told
//! stays in layout viewport coordinates; only what turns window positions
//! into page positions and back ([`App::to_css`], [`App::doc_to_screen`]) and
//! the drawing of the page know of the zoom. At scale 1, which is always the
//! case on the desktop, nothing here does anything.

use super::content::{ToContent, ViewSize};
use super::App;
use rabbithole_engine::gfx::Rect;

type Point = (f32, f32);

/// The largest pinch zoom of a page that sets no limit.
pub const MAX_SCALE: f32 = 5.0;

/// Where the screen lies on the layout viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Visual {
    /// Magnification of the fitted picture, 1 or more.
    pub scale: f32,
    /// Offset (CSS px) inside the layout viewport.
    pub x: f32,
    pub y: f32,
}

/// A pinch is relative to the base picture. Two pictures of the same
/// document can have different fits if the phone turned in the meantime.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SavedVisual {
    visual: Visual,
    layout_scale: f32,
    width: f32,
}

impl SavedVisual {
    pub fn new(visual: Visual, view: Option<ViewSize>) -> Self {
        Self {
            visual,
            layout_scale: view.and_then(|v| v.viewport_meta).unwrap_or(1.0),
            width: view.map_or(0.0, |v| v.viewport.width),
        }
    }

    /// A page still at its initial fit follows the window. After a pinch
    /// preserve the apparent scale and the middle of the screen's top edge.
    pub fn in_view(self, view: ViewSize, (min, max): Point) -> Visual {
        let fit = view.viewport_meta.unwrap_or(1.0);
        let old = self.visual;
        if !old.zoomed() || fit == self.layout_scale || (fit >= 1.0 && self.layout_scale >= 1.0) {
            return old;
        }
        let scale = (old.scale * self.layout_scale / fit).clamp(min, max);
        let x = old.x + (self.width / old.scale - view.viewport.width / scale) * 0.5;
        Visual { scale, x, y: old.y }
    }
}

impl Default for Visual {
    fn default() -> Visual {
        Visual { scale: 1.0, x: 0.0, y: 0.0 }
    }
}

impl Visual {
    pub fn zoomed(&self) -> bool {
        self.scale > 1.0
    }

    /// The part of a `vp` layout viewport that is on screen.
    pub fn rect(&self, vp: Point) -> Rect {
        Rect::new(self.x, self.y, vp.0 / self.scale, vp.1 / self.scale)
    }

    /// Numbers a page may be told and a picture drawn with: a scale from 1 to
    /// 10 and an offset that keeps the screen inside the layout viewport.
    pub fn clamped(self, vp: Point) -> Visual {
        let scale = if self.scale.is_finite() { self.scale.clamp(1.0, 10.0) } else { 1.0 };
        // (So close to 1 that no pixel moves: not zoomed.)
        if scale < 1.0 + 1e-3 {
            return Visual::default();
        }
        let room = |size: f32| (size - size / scale).max(0.0);
        let at = |v: f32, max: f32| if v.is_finite() { v.clamp(0.0, max) } else { 0.0 };
        Visual { scale, x: at(self.x, room(vp.0)), y: at(self.y, room(vp.1)) }
    }

    /// A point of the screen (CSS px of an unzoomed page, from the page
    /// area's corner) in the layout viewport.
    pub fn to_layout(&self, p: Point) -> Point {
        (p.0 / self.scale + self.x, p.1 / self.scale + self.y)
    }

    /// The inverse of [`Visual::to_layout`].
    pub fn to_screen(&self, p: Point) -> Point {
        ((p.0 - self.x) * self.scale, (p.1 - self.y) * self.scale)
    }

    /// Move the screen over the layout viewport by up to (`dx`, `dy`) page CSS
    /// px, and what is left for the page to scroll.
    pub fn pan(self, dx: f32, dy: f32, vp: Point) -> (Visual, Point) {
        let (x, y) = (self.x + dx, self.y + dy);
        let v = Visual { x, y, ..self }.clamped(vp);
        (v, (x - v.x, y - v.y))
    }

    /// Zoom to `scale` so that what lies under the screen point `from` ends
    /// under `to` (both as in [`Visual::to_layout`]): two fingers zoom about
    /// the point between them and drag the page along. What the edges of the
    /// layout viewport leave of the drag is for the page to scroll.
    pub fn zoom_about(self, scale: f32, from: Point, to: Point, vp: Point) -> (Visual, Point) {
        let p = self.to_layout(from);
        let scale = scale.clamp(1.0, 10.0);
        let (x, y) = (p.0 - to.0 / scale, p.1 - to.1 / scale);
        let v = Visual { scale, x, y }.clamped(vp);
        (v, (x - v.x, y - v.y))
    }

    /// The offset that shows `r` (layout viewport CSS px): the present one
    /// when it is on screen already, else with `r` in the middle; its start
    /// when it does not fit.
    pub fn revealing(self, r: Rect, vp: Point) -> Visual {
        let axis = |at: f32, size: f32, start: f32, len: f32| {
            if start >= at && start + len <= at + size {
                at
            } else if len > size {
                start
            } else {
                start + (len - size) / 2.0
            }
        };
        let shown = self.rect(vp);
        Visual { x: axis(shown.x, shown.w, r.x, r.w), y: axis(shown.y, shown.h, r.y, r.h), ..self }.clamped(vp)
    }
}

impl App {
    /// The visual viewport of the active tab.
    pub(crate) fn visual(&self) -> Visual {
        self.tab().map(|t| t.visual).unwrap_or_default()
    }

    fn viewport_size(&self, idx: usize) -> Point {
        let vp = self.view_for(idx).viewport;
        (vp.width, vp.height)
    }

    /// Show another part of the layout viewport of the active tab, or show it
    /// larger. `pinching`: two fingers are at it, so the page is not asked for
    /// a sharp picture yet. False when nothing changed.
    pub(crate) fn set_visual(&mut self, visual: Visual, pinching: bool) -> bool {
        let vp = self.viewport_size(self.active);
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        let visual = visual.clamped(vp);
        let moved = tab.visual != visual;
        if !moved && tab.pinching == pinching {
            return false;
        }
        tab.visual = visual;
        tab.pinching = pinching;
        tab.send(ToContent::VisualViewport { scale: visual.scale, x: visual.x, y: visual.y, pinching });
        if moved {
            self.request_redraw();
        }
        moved
    }

    /// A user's scroll by (`dx`, `dy`) page CSS px from the page position
    /// `from`: the screen moves over the layout viewport first and the page
    /// scrolls by what is left, as in Chrome. The new page position; the
    /// caller remembers it (the page's echo of a scroll lags behind a finger).
    pub(crate) fn pan_viewports(&mut self, from: Point, dx: f32, dy: f32) -> Point {
        let visual = self.visual();
        let (mut dx, mut dy) = (dx, dy);
        if visual.zoomed() {
            let vp = self.viewport_size(self.active);
            let (next, rest) = visual.pan(dx, dy, vp);
            let pinching = self.tab().is_some_and(|t| t.pinching);
            self.set_visual(next, pinching);
            (dx, dy) = rest;
        }
        self.scroll_layout(from, dx, dy)
    }

    /// Scroll the page (the layout viewport) by the user's hand.
    pub(super) fn scroll_layout(&mut self, from: Point, dx: f32, dy: f32) -> Point {
        let (x, y) = from;
        let vp = self.css_viewport();
        let Some(tab) = self.tab() else { return from };
        let (mx, my) = (tab.max_scroll_x(vp.width), tab.max_scroll(vp.height));
        // A viewport locked with `overflow: hidden` does not follow the finger.
        let (lx, ly) = (tab.state.scroll_lock_x, tab.state.scroll_lock_y);
        let next = (if lx { x } else { (x + dx).clamp(tab.min_scroll_x(), mx.max(0.0)) }, if ly { y } else { (y + dy).clamp(0.0, my.max(0.0)) });
        self.set_scroll(next.0, next.1);
        next
    }

    /// Two fingers moved: zoom by `ratio`, if the page may be zoomed, about
    /// the point between them, which went from `from` to `to` (window px). The
    /// page scrolls from `scroll` by what the visual viewport cannot move; its
    /// new position.
    pub(crate) fn pinch_by(&mut self, scroll: Point, ratio: f32, from: Point, to: Point) -> Point {
        let (area, s) = (self.chrome().page_area(), self.page_scale());
        let at = |p: Point| ((p.0 - area.x) / s, (p.1 - area.y) / s);
        let vp = self.viewport_size(self.active);
        let Some(tab) = self.tab() else { return scroll };
        let (visual, (min, max)) = (tab.visual, tab.zoom_limits());
        let scale = (visual.scale * ratio).clamp(min, max);
        if let Some(tab) = self.tab_mut().filter(|_| max > min) {
            tab.zoomed_by_hand = true;
        }
        let (next, rest) = visual.zoom_about(scale, at(from), at(to), vp);
        self.set_visual(next, true);
        if rest == (0.0, 0.0) { scroll } else { self.scroll_layout(scroll, rest.0, rest.1) }
    }

    /// The fingers lifted: the page paints what is on screen sharp.
    pub(crate) fn end_pinch(&mut self) {
        // (Whichever tab they were on.)
        for tab in self.tabs.iter_mut().filter(|t| t.pinching) {
            tab.pinching = false;
            let Visual { scale, x, y } = tab.visual;
            tab.send(ToContent::VisualViewport { scale, x, y, pinching: false });
        }
    }

    /// A document opens at its initial scale or as it was left. Refit a
    /// zoomed page if the layout itself changed scale on a resize.
    pub(crate) fn fit_visual(&mut self, idx: usize, before: Option<ViewSize>) {
        let view = self.view_for(idx);
        let vp = (view.viewport.width, view.viewport.height);
        let active = idx == self.active;
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        let (min, max) = tab.zoom_limits();
        let mut wanted = tab.visual;
        if tab.zoomed_by_hand && before.is_some() {
            wanted = SavedVisual::new(wanted, before).in_view(view, (min, max));
        }
        // (The first state of a document says how; a script may change it.)
        if tab.state.zoom_max > 0.0 && !tab.zoomed_by_hand {
            let initial = tab.state.zoom_initial;
            let initial = if initial.is_finite() { initial.clamp(min, max) } else { min };
            if tab.opened_at != Some(initial) {
                let first = tab.opened_at.replace(initial).is_none();
                wanted = Visual { scale: initial, x: 0.0, y: 0.0 };
                if let Some(left) = tab.restore_visual.take().filter(|_| first) {
                    wanted = left.in_view(view, (min, max));
                    let fitted = Visual { scale: wanted.scale.clamp(min, max), ..wanted }.clamped(vp);
                    // On a taller display some of the old visual offset
                    // may now have to be reached by scrolling the page.
                    if wanted.y > fitted.y && !tab.state.manual_scroll {
                        let scroll = tab.restore_scroll.get_or_insert((0.0, 0.0));
                        scroll.1 += wanted.y - fitted.y;
                        tab.restores_entry = true;
                    }
                    tab.zoomed_by_hand = true;
                }
            }
        }
        let fitted = Visual { scale: wanted.scale.clamp(min, max), ..wanted }.clamped(vp);
        if fitted != tab.visual {
            tab.visual = fitted;
            tab.send(ToContent::VisualViewport { scale: fitted.scale, x: fitted.x, y: fitted.y, pinching: tab.pinching });
            if active {
                self.request_redraw();
            }
        }
    }

    /// A script moved the screen over the layout viewport. (Not from under two
    /// fingers.)
    pub(crate) fn move_visual(&mut self, idx: usize, x: f32, y: f32) {
        let (vp, active) = (self.viewport_size(idx), idx == self.active);
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        if !tab.pinching {
            tab.visual = Visual { x, y, ..tab.visual }.clamped(vp);
        }
        // (Echoed in any case, for both sides to agree.)
        let Visual { scale, x, y } = tab.visual;
        tab.send(ToContent::VisualViewport { scale, x, y, pinching: tab.pinching });
        if active {
            self.request_redraw();
        }
    }

    /// The page brought `r` (document CSS px) into its viewport for the user
    /// (a match of the find bar, a focused field): it must be on screen too.
    pub(crate) fn reveal_on_screen(&mut self, idx: usize, r: Rect) {
        let vp = self.viewport_size(idx);
        let Some(tab) = self.tabs.get(idx) else { return };
        if idx != self.active || !tab.visual.zoomed() || tab.pinching {
            return;
        }
        let next = tab.visual.revealing(r.translate(-tab.scroll.0, -tab.scroll.1), vp);
        self.set_visual(next, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VP: Point = (400.0, 800.0);

    fn near(a: Point, b: Point) {
        assert!((a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3, "{a:?} is not {b:?}");
    }

    #[test]
    fn a_manual_zoom_means_the_same_size_on_a_different_fit() {
        let before = ViewSize::new(900, 1600, 2.5).with_wide_viewport();
        let after = ViewSize::new(1600, 900, 2.5).with_wide_viewport();
        let limits = (1.0, after.relative_max(MAX_SCALE));
        let v = Visual { scale: 3.0, x: 320.0, y: 80.0 };
        let now = SavedVisual::new(v, Some(before)).in_view(after, limits);
        near((v.scale * before.scale, v.x + 490.0 / v.scale), (now.scale * after.scale, now.x + 490.0 / now.scale));
        assert_eq!(now.y, v.y);
        assert_eq!(before.relative_max(MAX_SCALE), 10.0);
        assert!((after.relative_max(MAX_SCALE) * after.viewport_meta.unwrap() - MAX_SCALE).abs() < 1e-5);
        let unzoomed = Visual::default();
        assert_eq!(SavedVisual::new(unzoomed, Some(after)).in_view(before, limits), unzoomed);
    }

    #[test]
    fn the_point_between_the_fingers_stays_under_them() {
        let (v, rest) = Visual::default().zoom_about(2.0, (100.0, 300.0), (100.0, 300.0), VP);
        assert_eq!((v.scale, rest), (2.0, (0.0, 0.0)));
        near(v.to_layout((100.0, 300.0)), (100.0, 300.0));
        // The fingers drag the page while they zoom.
        let (w, rest) = v.zoom_about(3.0, (100.0, 300.0), (150.0, 260.0), VP);
        near(w.to_layout((150.0, 260.0)), (100.0, 300.0));
        assert_eq!(rest, (0.0, 0.0));
        near(w.to_screen(w.to_layout((37.0, 410.0))), (37.0, 410.0));
    }

    #[test]
    fn the_screen_never_leaves_the_layout_viewport_and_the_rest_scrolls_the_page() {
        let v = Visual { scale: 2.0, x: 150.0, y: 390.0 };
        let (w, rest) = v.pan(80.0, 30.0, VP);
        assert_eq!((w.x, w.y), (200.0, 400.0));
        near(rest, (30.0, 20.0));
        let (w, rest) = v.pan(-10.0, -400.0, VP);
        assert_eq!((w.x, w.y), (140.0, 0.0));
        near(rest, (0.0, -10.0));
        // Zooming out at an edge pulls the screen back inside.
        let (w, _) = Visual { scale: 2.0, x: 200.0, y: 400.0 }.zoom_about(1.25, (0.0, 0.0), (0.0, 0.0), VP);
        near((w.x, w.y), (80.0, 160.0));
        assert_eq!(v.zoom_about(0.5, (0.0, 0.0), (0.0, 0.0), VP).0, Visual::default());
    }

    #[test]
    fn hostile_or_tiny_numbers_are_no_zoom() {
        for scale in [f32::NAN, f32::INFINITY, -3.0, 0.0, 1.0, 1.0005] {
            assert_eq!(Visual { scale, x: 9.0, y: f32::NAN }.clamped(VP).scale, 1.0, "{scale}");
        }
        assert_eq!(Visual { scale: 2.0, x: f32::NAN, y: f32::INFINITY }.clamped(VP), Visual { scale: 2.0, x: 0.0, y: 0.0 });
    }

    #[test]
    fn revealing_moves_only_what_is_off_screen() {
        let v = Visual { scale: 2.0, x: 50.0, y: 100.0 };
        assert_eq!(v.revealing(Rect::new(60.0, 120.0, 30.0, 20.0), VP), v);
        let w = v.revealing(Rect::new(300.0, 120.0, 40.0, 20.0), VP);
        assert_eq!((w.x, w.y), (200.0, 100.0), "the middle, held by the edge");
        let w = v.revealing(Rect::new(60.0, 600.0, 300.0, 20.0), VP);
        assert_eq!((w.x, w.y), (60.0, 400.0), "too wide: its start");
    }
}
