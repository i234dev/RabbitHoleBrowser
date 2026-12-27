//! Frames of other processes on a zoomed page. The page's picture shows them
//! magnified; once nothing moves, each is asked for a sharp picture of what
//! is on screen of it (`content/detail.rs`), and the CPU draws that over the
//! magnified one. While fingers move the page it is shown without.

use super::{Frame, Route, ToContent, Tree, CHILD};
use crate::gui::gpu::scene::IRect;
use crate::gui::magnify::{sharp, Magnify};
use crate::gui::App;
use rabbithole_engine::gfx::{Canvas, Rect};
use std::time::{Duration, Instant};

/// Nothing moved for this long: at rest.
const REST: Duration = Duration::from_millis(120);

/// The zoom and place a page was last drawn at, and since when.
#[derive(Default)]
pub(in crate::gui) struct Rest {
    at: Option<(u64, [f32; 5])>,
    since: Option<Instant>,
    /// The frames were asked for their pictures here.
    asked: bool,
}

/// A rectangle of the picture in whole px, inside.
fn whole(r: Rect) -> IRect {
    let (x, y) = (r.x.ceil() as i32, r.y.ceil() as i32);
    IRect::new(x, y, r.right().floor() as i32 - x, r.bottom().floor() as i32 - y)
}

impl Tree {
    /// The frames on screen that show whole pixels of their own, and where
    /// their viewport starts in the picture and what shows of them.
    fn shown(&self) -> impl Iterator<Item = (usize, (f32, f32), Rect)> + '_ {
        self.nodes.iter().enumerate().filter_map(|(i, node)| {
            let doc = node.document.as_ref()?;
            let p = self.display.layer(Route::of(&doc.handle)).filter(|p| p.warp.is_none())?;
            (doc.view.scale == doc.view.device_scale).then_some((i, p.origin, p.clip))
        })
    }

    /// Ask every frame for the sharp picture of what is on screen of it;
    /// `None`: the page is not zoomed, they can forget theirs.
    fn sharpen(&mut self, m: Option<&Magnify>) {
        let mut wanted = vec![None; self.nodes.len()];
        if let Some(m) = m {
            let screen = m.visible();
            let screen = Rect::new(screen.x as f32, screen.y as f32, screen.w as f32, screen.h as f32);
            for (i, (x, y), clip) in self.shown() {
                let s = self.nodes[i].document.as_ref().map_or(1.0, |d| d.view.device_scale);
                let seen = clip.intersect(&screen).translate(-x, -y);
                if !seen.is_empty() {
                    wanted[i] = Some((m.k, Rect::new(seen.x / s, seen.y / s, seen.w / s, seen.h / s)));
                }
            }
        }
        for (node, wanted) in self.nodes.iter_mut().zip(wanted) {
            let Some(doc) = node.document.as_mut().filter(|d| d.sharpened != wanted) else { continue };
            doc.sharpened = wanted;
            let (scale, seen) = wanted.unwrap_or((1.0, Rect::default()));
            doc.handle.send(ToContent::Sharpen { scale, seen });
        }
    }

    /// Is there a sharp picture of a frame to draw?
    pub(in crate::gui) fn has_sharp(&self) -> bool {
        self.nodes.iter().filter_map(|n| n.document.as_ref()).any(|d| d.sharpened.is_some()
            && d.frame.as_ref().and_then(|f| f.tiles.as_ref()).is_some_and(|t| t.tree.layers.last().is_some_and(|l| l.kind.is_detail())))
    }

    /// Draw the frames' sharp pictures over the magnified page, where the
    /// frame is what shows. `present` has just composed the picture.
    pub(in crate::gui) fn draw_sharp(&self, dst: &mut Canvas, m: &Magnify, root: &Frame) {
        for (i, origin, clip) in self.shown() {
            let node = &self.nodes[i];
            let Some(doc) = node.document.as_ref() else { continue };
            let Some(frame) = doc.frame.as_ref().filter(|f| f.scroll == doc.scroll && f.video.is_empty()) else { continue };
            // (Pixels the owner's layers changed are not the frame's own.)
            let owner = if node.owner.tab & CHILD == 0 { Some(root) } else {
                self.position(node.owner).and_then(|i| self.nodes[i].document.as_ref()?.frame.as_ref())
            };
            if owner.is_none_or(|f| f.mattes.iter().any(|x| x.id == node.spec.id)) { continue; }
            let area = whole(m.to_window(clip)).intersect(&m.area);
            if area.is_empty() { continue; }
            let corner = m.to_picture((area.x as f32, area.y as f32));
            let own = Magnify { area, k: m.k, at: (corner.0 - origin.0, corner.1 - origin.1) };
            let Some(token) = self.display.layer(Route::of(&doc.handle)).map(|p| p.token()) else { continue };
            if let Some(s) = sharp(frame, &own, doc.scroll, doc.view.scale, &[]) {
                s.draw_where(dst, |x, y| {
                    let (px, py) = m.to_picture((x as f32 + 0.5, y as f32 + 0.5));
                    self.display.owner(px, py) == Some(token)
                });
            }
        }
    }
}

impl App {
    /// Does nothing move on the active tab's zoomed page?
    pub(in crate::gui) fn zoom_rests(&self) -> bool {
        self.rest.asked && self.zoom_place() == self.rest.at
    }

    fn zoom_place(&self) -> Option<(u64, [f32; 5])> {
        let tab = self.tab().filter(|t| t.visual.zoomed() && !t.pinching && t.embeds.has_nodes())?;
        Some((tab.id, [tab.visual.scale, tab.visual.x, tab.visual.y, tab.scroll.0, tab.scroll.1]))
    }

    /// Called on every turn of the loop.
    pub(in crate::gui) fn tick_frames_rest(&mut self) {
        let at = self.zoom_place();
        if at != self.rest.at {
            let was = self.rest.asked;
            self.rest = Rest { at, since: at.map(|_| Instant::now()), asked: false };
            if was {
                self.request_redraw();
            }
        }
        // (A page may be unzoomed, or left, with its frames still zoomed.)
        for tab in self.tabs.iter_mut().filter(|t| !t.visual.zoomed()) {
            tab.embeds.sharpen(None);
        }
        if at.is_some() && self.rest.since.is_some_and(|t| t.elapsed() >= REST) {
            let m = self.magnify(self.canvas.width, self.canvas.height);
            let i = self.active;
            self.tabs[i].embeds.sharpen(m.as_ref());
            if !std::mem::replace(&mut self.rest.asked, true) && self.tabs[i].embeds.has_sharp() {
                self.request_redraw();
            }
        }
    }

    /// When the page will be at rest, if it is not yet.
    pub(in crate::gui) fn frames_rest_at(&self) -> Option<Instant> {
        self.rest.since.filter(|_| !self.rest.asked).map(|t| t + REST)
    }
}
