//! The worker's side of pinch zoom: what part of the page the screen shows,
//! told to the page's scripts, and when its sharp picture (`detail.rs`) is
//! painted.

use super::{FromContent, Overlays, Worker};
use crate::gui::content::detail::{self, Detail, Marks};
use crate::gui::content::tiles::SCALES;
use crate::gui::content::{Frame, ViewSize};
use crate::gui::visual::{SavedVisual, Visual};
use rabbithole_engine::dom::NodeId;
use rabbithole_engine::gfx::{Canvas, Rect};
use std::hash::{Hash, Hasher};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// After this long without a move the ring around the screen is painted, and
/// the fixed boxes where the page now has them.
const QUIET: Duration = Duration::from_millis(120);

#[derive(Default)]
pub(super) struct Zoom {
    pub visual: Visual,
    /// Two fingers are on the page: the window scales the picture it has.
    pub pinching: bool,
    /// A script moved the screen; the window has not answered yet.
    asked: bool,
    /// This is a frame of another process on a page magnified by so much, of
    /// whose viewport this part is on screen. (Its scripts are not told: a
    /// frame has a visual viewport of its own.)
    frame: Option<(f32, Rect)>,
    pub detail: Detail,
    /// When the picture may be completed.
    quiet_at: Option<Instant>,
    /// The next paint is the one after the quiet time.
    complete: bool,
}

impl Zoom {
    /// `generations`: the counter that numbers the tiles of the tab.
    pub fn new(generations: Arc<AtomicU64>) -> Zoom {
        Zoom { detail: Detail::new(generations), ..Zoom::default() }
    }

    /// A new document: unzoomed.
    pub fn reset(&mut self) {
        self.detail.clear();
        *self = Zoom { detail: std::mem::take(&mut self.detail), frame: self.frame, ..Zoom::default() };
    }

    /// Use the same fit as the UI before the page handles the resize.
    /// The UI still sends its final gesture and offset, including any
    /// adjustment for the anchor in the new layout.
    pub fn refit(&mut self, page: &mut rabbithole_engine::Page, old: ViewSize, view: ViewSize, min: f32, max: f32) {
        let fitted = SavedVisual::new(self.visual, Some(old)).in_view(view, (min, view.relative_max(max)))
            .clamped((view.viewport.width, view.viewport.height));
        if fitted != self.visual {
            self.visual = fitted;
            self.asked = true;
            page.refit_visual(fitted.scale, fitted.x, fitted.y);
        }
    }

    /// Is a sharp picture wanted?
    pub fn on(&self) -> bool {
        self.visual.zoomed() || self.frame.is_some()
    }

    /// Time until the picture is completed.
    pub fn quiet_in(&self) -> Option<Duration> {
        self.quiet_at.map(|at| at.saturating_duration_since(Instant::now()))
    }
}

impl Worker {
    /// The UI shows another part of the layout viewport, or shows it larger.
    pub(super) fn on_visual_viewport(&mut self, visual: Visual, pinching: bool) {
        let vp = self.view.viewport;
        let visual = visual.clamped((vp.width, vp.height));
        // (The page's own idea of it may be what a script asked for.)
        let asked = std::mem::take(&mut self.zoom.asked);
        if !asked && (visual, pinching) == (self.zoom.visual, self.zoom.pinching) {
            return;
        }
        let moved = asked || visual != self.zoom.visual;
        self.zoom.visual = visual;
        self.zoom.pinching = pinching;
        if !visual.zoomed() {
            self.zoom.quiet_at = None;
            if !self.zoom.detail.is_empty() {
                self.zoom.detail.clear();
                self.dirty = true;
            }
        } else {
            self.zoomed_page_moved();
        }
        if let Some(page) = self.page.as_mut().filter(|_| moved) {
            let out = self.engine.set_visual_viewport(page, visual.scale, visual.x, visual.y);
            self.apply_outcome(out);
        }
    }

    /// The page this frame is on is magnified, or not any more.
    pub(super) fn on_sharpen(&mut self, scale: f32, seen: Rect) {
        let vp = self.view.viewport;
        let seen = seen.intersect(&Rect::new(0.0, 0.0, vp.width, vp.height));
        self.zoom.frame = (scale.is_finite() && scale > 1.0 && !seen.is_empty()).then(|| (scale.min(10.0), seen));
        if self.zoom.on() {
            self.zoomed_page_moved();
        } else {
            self.zoom.quiet_at = None;
            if !self.zoom.detail.is_empty() {
                self.zoom.detail.clear();
                self.dirty = true;
            }
        }
    }

    /// The page scrolled or the screen moved over it: paint at once what the
    /// picture lacks, the rest when it is quiet.
    pub(super) fn zoomed_page_moved(&mut self) {
        if !self.zoom.on() || self.zoom.pinching {
            return;
        }
        self.zoom.quiet_at = Some(Instant::now() + QUIET);
        if self.zoom.detail.lacks(&self.on_screen(), self.detail_scale()) {
            self.dirty = true;
        }
    }

    /// Called on every turn: the quiet time is over.
    pub(super) fn complete_detail(&mut self) {
        if self.active && self.page.is_some() && self.zoom.quiet_in().is_some_and(|d| d.is_zero()) {
            self.zoom.quiet_at = None;
            self.zoom.complete = true;
            self.dirty = true;
        }
    }

    /// A script moved the screen over the layout viewport: the window follows.
    pub(super) fn move_visual(&mut self, x: f32, y: f32) {
        self.zoom.asked = true;
        self.send(FromContent::VisualTo { x, y });
    }

    /// The page was laid out again in another width: a zoomed screen goes on
    /// showing what it did.
    pub(super) fn show_anchor(&mut self, anchor: rabbithole_engine::ScreenAnchor) {
        let Some(page) = self.page.as_mut() else { return };
        let Some((x, y)) = page.show_anchor(anchor) else { return };
        if let Some((x, y)) = page.take_visual_move() {
            self.move_visual(x, y);
        }
        self.set_scroll(x, y);
    }

    /// Bring `r` on screen for the user, when the page is zoomed (the page
    /// itself has scrolled already).
    pub(super) fn reveal(&self, r: Rect) {
        if self.zoom.visual.zoomed() {
            self.send(FromContent::Reveal(r));
        }
    }

    fn detail_scale(&self) -> f32 {
        // (No larger than a frame may be: the window magnifies the rest.)
        (self.view.scale * self.zoom.frame.map_or(self.zoom.visual.scale, |f| f.0)).min(*SCALES.end())
    }

    /// What the screen shows of the document (CSS px).
    fn on_screen(&self) -> Rect {
        let vp = self.view.viewport;
        self.zoom.frame.map_or_else(|| self.zoom.visual.rect((vp.width, vp.height)), |f| f.1).translate(self.scroll.0, self.scroll.1)
    }

    /// Add the sharp picture of what is on screen to a frame just painted.
    pub(super) fn paint_detail(&mut self, frame: &mut Frame) {
        // (Only a frame of tiles has room for it.)
        if !self.zoom.on() || !self.tile_transport {
            return;
        }
        let mut detail = std::mem::take(&mut self.zoom.detail);
        let ring = std::mem::take(&mut self.zoom.complete);
        if let Some(page) = self.page.as_ref() {
            let (key, rects) = self.marks();
            let paint = |c: &mut Canvas, s: f32, origin: (f32, f32), fixed_at: (f32, f32)| self.paint_overlays_at(c, s, Overlays::All, origin, fixed_at);
            detail.update(&detail::Input {
                list: &page.display_list,
                fonts: &page.fonts,
                background: page.background,
                scale: self.detail_scale(),
                scroll: self.scroll,
                seen: self.on_screen(),
                ring,
                pinching: self.zoom.pinching,
                depends_on_scroll: page.layout.depends_on_page_scroll(),
                marks: Marks { key, rects, paint: &paint },
            });
            let loose = !frame.has_moving_layers() && detail::has_pinned(&page.display_list);
            if !detail.is_empty() {
                detail.attach(frame, loose);
            }
        }
        if !self.zoom.pinching && detail.wants_ring() && self.zoom.quiet_at.is_none() {
            self.zoom.quiet_at = Some(Instant::now() + QUIET);
        }
        self.zoom.detail = detail;
    }

    /// The highlights, rings and carets [`Worker::paint_overlays`] draws: a
    /// number that changes with them, and where they are in the document.
    fn marks(&self) -> (u64, Vec<Rect>) {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let mut rects = Vec::new();
        let Some(page) = self.page.as_ref() else { return (0, rects) };
        let edited = self.edit.as_ref().map(|e| e.node);
        let nodes: [Option<NodeId>; 3] = [self.inspect, edited, Self::ring_node(self.focus, edited, page)];
        for (i, node) in nodes.into_iter().enumerate() {
            let Some((n, r)) = node.and_then(|n| page.rect_of(n).map(|r| (n, r))) else { continue };
            let r = if super::in_fixed(page, n) { r.translate(self.scroll.0, self.scroll.1) } else { r };
            i.hash(&mut h);
            // (Rings are stroked outside the box.)
            rects.push(Rect::new(r.x - 8.0, r.y - 8.0, r.w + 16.0, r.h + 16.0));
        }
        if let Some(e) = &self.edit {
            (e.buf.caret, e.buf.selection()).hash(&mut h);
        }
        if let Some((_, r)) = self.engine.text_caret(page).filter(|_| self.edit.is_none()) {
            rects.push(r);
        }
        rects.extend(self.engine.field_marks(page).into_iter().flat_map(|marks| marks.composed));
        if !self.find.query.is_empty() {
            self.find.current.hash(&mut h);
            rects.extend(&self.find.matches);
        }
        for r in &rects {
            [r.x, r.y, r.w, r.h].map(f32::to_bits).hash(&mut h);
        }
        (h.finish(), rects)
    }
}
