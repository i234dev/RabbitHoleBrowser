//! Composition happens after the top raster, before any browser chrome.
//! Child frames are never sent back to a parent renderer.

use super::{Frame, Route, Tree, CHILD};
use crate::gui::frame_surface::{placement, Surface};
use rabbithole_engine::gfx::{Canvas, Rect};

#[derive(Clone, Copy)]
pub(super) struct Placement {
    pub route: Route,
    pub origin: (f32, f32),
    pub interactive: bool,
    clip: Rect,
    pub(super) scroll: (f32, f32),
    revision: u64,
    token: u8,
}

#[derive(Default)]
pub(super) struct Display {
    valid: bool,
    scale: f32,
    area: Rect,
    scroll: (f32, f32),
    surface: Surface,
    layers: Vec<Placement>,
    scratch: Option<Canvas>,
}

impl Display {
    pub(super) fn invalidate(&mut self) {
        self.valid = false;
        self.layers.clear();
    }

    /// No composition is available while an IME resize or a layout
    /// update is waiting for its matching raster.
    pub(super) fn interactive(&self, route: Route) -> Option<bool> {
        self.valid.then(|| self.layer(route).is_some_and(|p| p.interactive))
    }

    pub(super) fn layer(&self, route: Route) -> Option<Placement> {
        self.layers.iter().find(|p| p.route == route).copied()
    }

    pub(super) fn point(&self, p: Placement, x: f32, y: f32) -> (f32, f32) {
        (x - (p.origin.0 - self.area.x) / self.scale, y - (p.origin.1 - self.area.y) / self.scale)
    }

    /// Convert a child document point back into root viewport coordinates.
    /// The original layer must still own that pixel on the composed surface.
    pub(super) fn exposed(&self, route: Route, point: (f32, f32)) -> Option<f32> {
        let p = self.layer(route).filter(|p| p.interactive)?;
        let x = p.origin.0 + (point.0 - p.scroll.0) * self.scale;
        let y = p.origin.1 + (point.1 - p.scroll.1) * self.scale;
        (self.valid && self.surface.hit(x, y)? == p.token).then_some((y - self.area.y) / self.scale)
    }

    /// Convert document CSS coordinates to the physical pixels actually
    /// exposed through every ancestor. A partial control may survive a scroll.
    pub(super) fn control(&self, route: Route, rect: Rect) -> Option<(Rect, Rect)> {
        if !self.valid || rect.is_empty() || ![rect.x, rect.y, rect.w, rect.h, rect.right(), rect.bottom()]
            .iter().all(|v| v.is_finite()) { return None; }
        let p = self.layer(route).filter(|p| p.interactive)?;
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
        self.surface.bytes() + self.scratch.as_ref().map_or(0, |c| c.data.capacity() * 4)
    }
}

impl Tree {
    pub(in crate::gui) fn present(&mut self, root: &Frame, dst: &mut Canvas, area: Rect, scroll: (f32, f32), scale: f32) {
        let display = &mut self.display;
        display.invalidate();
        if self.nodes.is_empty() {
            if display.scratch.is_some() { *display = Display::default(); }
            return;
        }
        if root.remote_revision != self.root_revision || (root.scale - scale).abs() >= 0.001
            || area.is_empty() || !display.surface.reset(dst) { return; }
        display.area = area;
        display.scale = scale;
        display.scroll = scroll;
        display.valid = true;

        // A node is appended only after its owner exists. The ownership
        // buffer also prevents overlapping siblings from claiming pixels
        // that have already been replaced by another document.
        for (index, node) in self.nodes.iter().enumerate() {
            if node.spec.clip.is_empty() { continue; }
            let Some(doc) = node.document.as_ref() else { continue };
            let Some(frame) = doc.frame.as_ref() else { continue };
            if (frame.scale - scale).abs() >= 0.001 || (doc.view.scale - scale).abs() >= 0.001 { continue; }
            let parent = if node.owner.tab & CHILD != 0 {
                let Some(layer) = display.layer(node.owner) else { continue };
                layer
            } else {
                Placement {
                    route: node.owner, origin: (area.x, area.y), clip: area,
                    scroll: display.scroll, interactive: true, revision: root.remote_revision, token: 0,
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
            let baked_at = owner_frame.layers.is_empty().then_some(owner_frame.scroll);
            let ((x, y), clip) = placement(node.spec.rect, node.spec.clip, node.spec.anchor,
                parent.origin, parent.scroll, parent.clip, scale, baked_at);
            let clip = clip.intersect(&area);
            if clip.is_empty() { continue; }

            let (w, h) = (doc.view.width, doc.view.height);
            let scratch = display.scratch.get_or_insert_with(|| Canvas::new(w, h));
            if scratch.width != w || scratch.height != h {
                scratch.resize(w, h);
            }
            frame.present(scratch, Rect::new(0.0, 0.0, w as f32, h as f32), doc.scroll, scale);
            let token = (index + 1) as u8;
            let marker = rabbithole_engine::remote_frame_color(node.spec.id);
            if display.surface.put(dst, scratch, (x, y), clip, marker, parent.token, token) {
                display.layers.push(Placement {
                    route: Route::of(&doc.handle), origin: (x, y), clip,
                    scroll: doc.scroll, revision: frame.remote_revision,
                    interactive: node.spec.interactive && parent.interactive, token,
                });
            }
        }
    }

    pub(in crate::gui) fn bytes(&self) -> usize {
        self.display.bytes() + self.nodes.iter().filter_map(|n| n.document.as_ref()?.frame.as_ref())
            .map(|f| f.canvas.data.len() * 4).sum::<usize>()
    }
}
