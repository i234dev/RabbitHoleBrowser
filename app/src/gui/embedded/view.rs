//! Composition happens after the top raster, before any browser chrome.
//! Child frames are never sent back to a parent renderer.

use super::placeholder::{Hole, Key, PLACEHOLDERS};
use super::{Frame, Route, Tree, CHILD};
use crate::gui::frame_surface::{placement, Surface};
use rabbithole_engine::gfx::{Canvas, Rect};

#[derive(Clone, Copy)]
pub(super) struct Placement {
    pub route: Route,
    pub origin: (f32, f32),
    pub interactive: bool,
    pub(super) clip: Rect,
    pub(super) scroll: (f32, f32),
    revision: u64,
    token: u8,
    /// The frame is drawn rotated, scaled or skewed: the map from device px
    /// relative to `origin` to the child's box (see `RemoteMatte::xform`).
    pub(super) warp: Option<[f32; 6]>,
}

#[derive(Default)]
pub(super) struct Display {
    valid: bool,
    scale: f32,
    area: Rect,
    scroll: (f32, f32),
    surface: Surface,
    layers: Vec<Placement>,
    holes: Vec<Hole>,
    scratch: Scratch,
}

/// What was painted into the one existing child canvas. No frame or
/// renderer-owned pixels are retained here. The parent may change
/// independently, so ownership and hit testing are rebuilt on every draw.
#[derive(Clone, Copy, PartialEq)]
struct ChildView {
    route: Route,
    seq: u64,
    visible: Rect,
    scroll: (f32, f32),
    scale: f32,
}

#[derive(Default)]
struct Scratch {
    canvas: Option<Canvas>,
    painted: Option<ChildView>,
}

impl Scratch {
    fn pixels(&mut self, (w, h): (u32, u32), view: Option<ChildView>, paint: impl FnOnce(&mut Canvas)) -> &Canvas {
        let dst = self.canvas.get_or_insert_with(|| Canvas::new(w, h));
        if dst.width != w || dst.height != h {
            // Only the visible part is read. Surface::put checks all bounds again.
            dst.width = w;
            dst.height = h;
            dst.data.resize(w as usize * h as usize, 0xffffff);
            self.painted = None;
        }
        if view.is_none() || view != self.painted {
            paint(dst);
            self.painted = view;
        }
        dst
    }
}

impl Placement {
    pub(super) fn token(&self) -> u8 { self.token }
}

impl Display {
    /// Whose pixel is at a point of the picture (device px)?
    pub(super) fn owner(&self, x: f32, y: f32) -> Option<u8> {
        if self.valid { self.surface.hit(x, y) } else { None }
    }

    /// Do not depend on the renderer advancing its sequence number.
    pub(super) fn frame_changed(&mut self, route: Route) {
        if self.scratch.painted.is_some_and(|v| v.route == route) {
            self.scratch.painted = None;
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.valid = false;
        self.layers.clear();
        self.holes.clear();
    }

    pub(super) fn holes(&self) -> &[Hole] { &self.holes }

    /// The topmost placeholder under a point in page CSS px.
    pub(super) fn hole_at(&self, x: f32, y: f32, scroll: (f32, f32)) -> Option<Hole> {
        if !self.current(scroll) { return None; }
        let (px, py) = (self.area.x + x * self.scale, self.area.y + y * self.scale);
        self.holes.iter().rev().find(|h| h.rect.contains(px, py)).copied()
    }

    /// No composition is available while an IME resize or a layout
    /// update is waiting for its matching raster.
    pub(super) fn interactive(&self, route: Route) -> Option<bool> {
        self.valid.then(|| self.layer(route).is_some_and(|p| p.interactive))
    }

    pub(super) fn layer(&self, route: Route) -> Option<Placement> {
        self.layers.iter().find(|p| p.route == route).copied()
    }

    /// A composition of one frame per entry, `side` px square at the top left
    /// of a page at scale 1, each owned by the entry before it (the first by
    /// the page) and drawn over it, with the warp its owner draws it with.
    #[cfg(test)]
    pub(super) fn staged(frames: &[(Route, Option<[f32; 6]>)], side: u32) -> Display {
        let mut page = Canvas::new(side, side);
        let area = Rect::new(0.0, 0.0, side as f32, side as f32);
        let mut display = Display { valid: true, scale: 1.0, area, ..Display::default() };
        page.data.fill(1);
        assert!(display.surface.reset(&page));
        for (at, &(route, warp)) in frames.iter().enumerate() {
            let token = at as u8 + 1;
            let mut child = Canvas::new(side, side);
            child.data.fill(u32::from(token) + 1);
            assert!(display.surface.put(&mut page, &child, (0.0, 0.0), area, u32::from(token), token - 1, token));
            display.layers.push(Placement { route, origin: (0.0, 0.0), clip: area, scroll: (0.0, 0.0), interactive: true, revision: 0, token, warp });
        }
        display
    }

    pub(super) fn point(&self, p: Placement, x: f32, y: f32) -> (f32, f32) {
        if let Some(a) = p.warp {
            let (u, v) = (self.area.x + x * self.scale - p.origin.0, self.area.y + y * self.scale - p.origin.1);
            return ((a[0] * u + a[2] * v + a[4]) / self.scale, (a[1] * u + a[3] * v + a[5]) / self.scale);
        }
        (x - (p.origin.0 - self.area.x) / self.scale, y - (p.origin.1 - self.area.y) / self.scale)
    }

    /// Convert a child document point back into root viewport coordinates.
    /// The original layer must still own that pixel on the composed surface.
    pub(super) fn exposed(&self, route: Route, point: (f32, f32)) -> Option<f32> {
        // Child points do not map back through a warp (no controls, no IME anchors).
        let p = self.layer(route).filter(|p| p.interactive && p.warp.is_none())?;
        let x = p.origin.0 + (point.0 - p.scroll.0) * self.scale;
        let y = p.origin.1 + (point.1 - p.scroll.1) * self.scale;
        (self.valid && self.surface.hit(x, y)? == p.token).then_some((y - self.area.y) / self.scale)
    }

    /// Convert document CSS coordinates to the physical pixels actually
    /// exposed through every ancestor. A partial control may survive a scroll.
    pub(super) fn control(&self, route: Route, rect: Rect) -> Option<(Rect, Rect)> {
        if !self.valid || rect.is_empty() || ![rect.x, rect.y, rect.w, rect.h, rect.right(), rect.bottom()]
            .iter().all(|v| v.is_finite()) { return None; }
        let p = self.layer(route).filter(|p| p.interactive && p.warp.is_none())?;
        let screen = Rect::new(
            p.origin.0 + (rect.x - p.scroll.0) * self.scale,
            p.origin.1 + (rect.y - p.scroll.1) * self.scale,
            rect.w * self.scale, rect.h * self.scale,
        );
        if ![screen.x, screen.y, screen.right(), screen.bottom()].iter().all(|v| v.is_finite()) { return None; }
        let visible = screen.intersect(&p.clip);
        if visible.w < 1.0 || visible.h < 1.0 || !self.surface.owns(p.token, visible) { return None; }
        Some((visible, p.clip))
    }

    pub(super) fn owns(&self, route: Route, rect: Rect) -> bool {
        self.valid && self.layer(route).is_some_and(|p| p.interactive && self.surface.owns(p.token, rect))
    }

    pub(super) fn document_point(&self, p: Placement, x: f32, y: f32) -> (f32, f32) {
        let (x, y) = self.point(p, x, y);
        (x + p.scroll.0, y + p.scroll.1)
    }

    pub(super) fn current(&self, scroll: (f32, f32)) -> bool {
        self.valid && self.scroll == scroll
    }

    pub(super) fn hit(&self, x: f32, y: f32, scroll: (f32, f32)) -> Option<Placement> {
        if !self.valid || self.scroll != scroll { return None; }
        let token = self.surface.hit(self.area.x + x * self.scale, self.area.y + y * self.scale)?;
        if token == 0 { return None; }
        self.layers.iter().find(|p| p.token == token).copied()
    }

    fn bytes(&self) -> usize {
        self.surface.bytes() + self.scratch.canvas.as_ref().map_or(0, |c| c.data.capacity() * 4)
    }
}

/// Android may keep a flattened raster at its painted scroll while fixed
/// content would otherwise move with the compositor. Desktop never holds.
#[cfg(target_os = "android")]
fn placement_scroll(frame: &Frame, scroll: (f32, f32)) -> (f32, f32) {
    if frame.hold_scroll { frame.scroll } else { scroll }
}

#[cfg(not(target_os = "android"))]
fn placement_scroll(_frame: &Frame, scroll: (f32, f32)) -> (f32, f32) { scroll }

impl Tree {
    pub(in crate::gui) fn present(&mut self, root: &Frame, dst: &mut Canvas, area: Rect, scroll: (f32, f32), scale: f32) {
        let display = &mut self.display;
        display.invalidate();
        if self.nodes.is_empty() {
            if display.scratch.canvas.is_some() { *display = Display::default(); }
            return;
        }
        if root.remote_revision != self.root_revision || (root.scale - scale).abs() >= 0.001
            || area.is_empty() || !display.surface.reset(dst) { return; }
        display.area = area;
        display.scale = scale;
        display.scroll = placement_scroll(root, scroll);
        display.valid = true;

        // A node is appended only after its owner exists. The ownership
        // buffer also prevents overlapping siblings from claiming pixels
        // that have already been replaced by another document.
        for (index, node) in self.nodes.iter().enumerate() {
            if node.spec.clip.is_empty() { continue; }
            let Some(doc) = node.document.as_ref() else { continue };
            let Some(frame) = doc.frame.as_ref() else { continue };
            let raster = doc.view.scale;
            if (frame.scale - raster).abs() >= 0.001 || (doc.view.device_scale - scale).abs() >= 0.001 { continue; }
            let parent = if node.owner.tab & CHILD != 0 {
                // A frame is placed by moving it from its owner's corner. Inside a
                // rotated, scaled or skewed owner that would draw it, and give it
                // the pointer, where it is not: it shows and takes nothing.
                let Some(layer) = display.layer(node.owner).filter(|p| p.warp.is_none()) else { continue };
                layer
            } else {
                Placement {
                    route: node.owner, origin: (area.x, area.y), clip: area,
                    scroll: display.scroll, interactive: true, revision: root.remote_revision, token: 0, warp: None,
                }
            };
            let (expected, owner_frame) = if parent.token == 0 {
                (self.root_revision, root)
            } else {
                let Some(owner) = self.nodes[parent.token as usize - 1].document.as_ref() else { continue };
                let Some(frame) = owner.frame.as_ref() else { continue };
                (owner.revision, frame)
            };
            if parent.revision != expected { continue; }
            let baked_at = (!owner_frame.has_moving_layers()).then_some(owner_frame.scroll);
            let ((x, y), clip) = placement(node.spec.rect, node.spec.clip, node.spec.anchor,
                parent.origin, parent.scroll, parent.clip, scale, baked_at);
            let clip = clip.intersect(&area);
            if clip.is_empty() { continue; }

            let (w, h) = (doc.view.width, doc.view.height);
            let route = Route::of(&doc.handle);
            // Paint just the source pixels needed for the device clip.
            // A large child can have a smaller backing store than its box.
            let target = if raster == scale { (w, h) } else {
                ((node.spec.rect.w * scale).round().max(1.0) as u32, (node.spec.rect.h * scale).round().max(1.0) as u32)
            };
            let (sx, sy) = (w as f32 / target.0 as f32, h as f32 / target.1 as f32);
            // The matte, if any, says how the owner combined the frame with its own layers.
            let matte = owner_frame.mattes.iter().find(|m| m.id == node.spec.id);
            let warp = matte.and_then(|m| m.xform);
            // Turned, and the owner sent no map for it: moving it into place would misplace it.
            if node.spec.warped && warp.is_none() { continue; }
            // A warped frame is sampled anywhere in its box.
            let visible = if warp.is_some() { Rect::new(0.0, 0.0, w as f32, h as f32) } else {
                Rect::new(((clip.x - x) * sx).floor() - 1.0, ((clip.y - y) * sy).floor() - 1.0,
                    (clip.w * sx).ceil() + 3.0, (clip.h * sy).ceil() + 3.0)
            };
            // A video can advance without a new frame from the renderer.
            let view = frame.video.is_empty().then_some(ChildView { route, seq: frame.seq, visible, scroll: doc.scroll, scale: raster });
            let scratch = display.scratch.pixels((w, h), view, |dst| {
                frame.present_within(dst, Rect::new(0.0, 0.0, w as f32, h as f32), visible, doc.scroll, raster);
            });
            let token = (index + 1) as u8;
            let marker = rabbithole_engine::remote_frame_color(node.spec.id);
            // Under the owner's own translucent layers the marker is not intact:
            // the owner's matte says what it became. Only documents with
            // children of their own need the per-pixel record for them.
            let record = (matte.is_some() || display.surface.is_planar(parent.token)) && self.nodes.iter().any(|n| n.owner == route);
            let (owned, composed) = match (matte, warp) {
                (Some(matte), Some(_)) => display.surface.put_warped(dst, scratch, target, (x, y), clip, marker, parent.token, token, matte),
                _ => display.surface.put_composed(dst, scratch, target, (x, y), clip, marker, parent.token, token, matte, record),
            };
            if composed {
                display.layers.push(Placement {
                    route, origin: (x, y), clip,
                    scroll: placement_scroll(frame, doc.scroll), revision: frame.remote_revision,
                    interactive: node.spec.interactive && parent.interactive && owned, token, warp,
                });
            }
        }
        if PLACEHOLDERS { self.collect_holes(root, area, scale); }
    }

    /// The rectangles of the page area (device px) in which `present` may
    /// replace marker pixels: the clips of the top-level children that have a
    /// frame (nested ones lie inside them). The GPU path composes the page
    /// on the CPU there only, so that `present` finds the markers.
    pub(in crate::gui) fn patch_rects(&self, root: &Frame, area: Rect, scroll: (f32, f32), scale: f32) -> Vec<Rect> {
        let mut out = Vec::new();
        if self.nodes.is_empty() || root.remote_revision != self.root_revision || (root.scale - scale).abs() >= 0.001 || area.is_empty() {
            return out;
        }
        let scroll = placement_scroll(root, scroll);
        let baked_at = (!root.has_moving_layers()).then_some(root.scroll);
        for node in &self.nodes {
            if node.owner.tab & CHILD != 0 || node.spec.clip.is_empty() || node.document.as_ref().is_none_or(|d| d.frame.is_none()) { continue; }
            let (_, clip) = placement(node.spec.rect, node.spec.clip, node.spec.anchor, (area.x, area.y), scroll, area, scale, baked_at);
            let clip = clip.intersect(&area);
            if !clip.is_empty() { out.push(clip); }
        }
        out
    }

    /// Placeholders sit where the live child would have been drawn.
    fn collect_holes(&mut self, root: &Frame, area: Rect, scale: f32) {
        let display = &mut self.display;
        for node in &self.nodes {
            let Some(stopped) = node.stopped.as_ref().filter(|_| node.document.is_none()) else { continue };
            if node.spec.clip.is_empty() { continue; }
            let (origin, pclip, pscroll, baked_at) = if node.owner.tab & CHILD != 0 {
                let Some(layer) = display.layer(node.owner).filter(|p| p.warp.is_none()) else { continue };
                let Some(owner) = self.nodes.iter().find(|n| n.route() == Some(node.owner)).and_then(|n| n.document.as_ref()) else { continue };
                let Some(frame) = owner.frame.as_ref() else { continue };
                if layer.revision != owner.revision { continue; }
                (layer.origin, layer.clip, layer.scroll, (!frame.has_moving_layers()).then_some(frame.scroll))
            } else {
                if root.remote_revision != self.root_revision { continue; }
                (( area.x, area.y), area, display.scroll, (!root.has_moving_layers()).then_some(root.scroll))
            };
            let ((x, y), clip) = placement(node.spec.rect, node.spec.clip, node.spec.anchor, origin, pscroll, pclip, scale, baked_at);
            let rect = Rect::new(x, y, node.spec.rect.w * scale, node.spec.rect.h * scale)
                .intersect(&clip.intersect(&area));
            if rect.is_empty() { continue; }
            display.holes.push(Hole { key: Key::of(node), rect, kind: stopped.kind, retry: stopped.retry.is_some() });
        }
    }

    pub(in crate::gui) fn bytes(&self) -> usize {
        self.display.bytes() + self.nodes.iter().filter_map(|n| n.document.as_ref()?.frame.as_ref())
            .map(|f| f.canvas.data.len() * 4).sum::<usize>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::embedded::{placeholder::Kind, Route};

    #[test]
    fn only_a_matching_static_view_reuses_the_child_pixels() {
        let mut d = Display::default();
        let route = Route { tab: 1, epoch: 2 };
        let visible = Rect::new(0.0, 0.0, 4.0, 3.0);
        let first = ChildView { route, seq: 5, visible, scroll: (0.0, 0.0), scale: 1.0 };
        let size = (4, 3);
        let fill = |n| move |c: &mut Canvas| c.data.fill(n);
        d.scratch.pixels(size, Some(first), fill(1));
        d.frame_changed(Route { tab: 1, epoch: 3 });
        let pixels = d.scratch.pixels(size, Some(first), |_| panic!("same frame"));
        assert_eq!(pixels.data, vec![1; 12]);
        d.frame_changed(route);
        assert_eq!(d.scratch.pixels(size, Some(first), fill(2)).data[0], 2);
        for changed in [
            ChildView { seq: 6, ..first },
            ChildView { route: Route { tab: 1, epoch: 3 }, ..first },
            ChildView { visible: Rect::new(1.0, 0.0, 3.0, 3.0), ..first },
            ChildView { scroll: (0.0, 1.0), ..first },
            ChildView { scale: 1.5, ..first },
        ] {
            assert_eq!(d.scratch.pixels(size, Some(changed), fill(3)).data[0], 3);
            assert_eq!(d.scratch.pixels(size, Some(first), fill(2)).data[0], 2);
        }
        assert_eq!(d.scratch.pixels((6, 3), Some(first), fill(4)).data, vec![4; 18]);
        // Live pictures are always repainted and replace the old view.
        assert_eq!(d.scratch.pixels(size, None, fill(5)).data[0], 5);
        assert_eq!(d.scratch.pixels(size, None, fill(6)).data[0], 6);
        assert_eq!(d.scratch.pixels(size, Some(first), fill(7)).data[0], 7);
    }

    #[test]
    fn cached_pixels_cannot_reclaim_a_marker_now_covered_by_the_parent() {
        let mut d = Display::default();
        let mut dst = Canvas::new(3, 1);
        let clip = Rect::new(0.0, 0.0, 3.0, 1.0);
        let view = ChildView {
            route: Route { tab: 4, epoch: 7 }, seq: 3, visible: clip, scroll: (0.0, 0.0), scale: 1.0,
        };
        for parent in [[1, 1, 1], [1, 2, 1]] {
            dst.data.copy_from_slice(&parent);
            assert!(d.surface.reset(&dst));
            let child = d.scratch.pixels((3, 1), Some(view), |c| {
                assert_eq!(parent, [1, 1, 1]);
                c.data.fill(3);
            });
            assert!(d.surface.put(&mut dst, child, (0.0, 0.0), clip, 1, 0, 1));
            assert_eq!(d.surface.hit(1.0, 0.0), Some(u8::from(parent[1] == 1)));
        }
        assert_eq!(dst.data, vec![3, 2, 3]);
    }

    #[test]
    fn placeholder_hit_uses_page_css_coordinates_and_the_painted_scroll() {
        let key = Key { owner: Route { tab: 1, epoch: 2 }, id: 3, navigation: 4 };
        let mut d = Display::default();
        d.valid = true;
        d.scale = 2.0;
        d.area = Rect::new(0.0, 100.0, 400.0, 400.0);
        d.scroll = (0.0, 50.0);
        d.holes.push(Hole { key, rect: Rect::new(20.0, 140.0, 100.0, 60.0), kind: Kind::ProcessLimit, retry: true });
        // CSS (30, 30) is device (60, 160) inside the rect.
        assert_eq!(d.hole_at(30.0, 30.0, (0.0, 50.0)).map(|h| h.key), Some(key));
        assert!(d.hole_at(30.0, 30.0, (0.0, 60.0)).is_none(), "stale scroll");
        assert!(d.hole_at(200.0, 30.0, (0.0, 50.0)).is_none());
        d.invalidate();
        assert!(d.hole_at(30.0, 30.0, (0.0, 50.0)).is_none());
    }
}
