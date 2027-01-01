//! Composition happens after the top raster, before any browser chrome.
//! Child frames are never sent back to a parent renderer.

use super::placeholder::{Hole, Key, Kind, Place, PLACEHOLDERS};
use super::{Frame, Node, Route, Tree, CHILD, MAX_TREE_PIXELS};
use crate::gui::content::{cpu_filters, Backdrop};
use crate::gui::frame_surface::{page_corner, painted, placement, Surface};
use rabbithole_engine::gfx::{Canvas, Rect};

#[derive(Clone, Copy)]
pub(super) struct Placement {
    pub route: Route,
    pub origin: (f32, f32),
    pub interactive: bool,
    pub(super) clip: Rect,
    /// The pixels that are the frame's alone (see `frame_surface::painted`).
    painted: Rect,
    pub(super) scroll: (f32, f32),
    pub(super) revision: u64,
    token: u8,
    /// The frame is drawn rotated, scaled or skewed: the map from device px
    /// relative to `origin` to the child's box (see `RemoteMatte::xform`).
    pub(super) warp: Option<[f32; 6]>,
    /// The frame's owner shows through it.
    clear: bool,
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
    /// Boxes that show the page for want of a picture, and who owns each: the
    /// token its pixels have, and the owner's.
    empty: Vec<(u8, u8)>,
    /// Frames scrolled out of the window, or without a picture for now. They
    /// keep the keyboard.
    away: Vec<Route>,
    /// An exposed marker of the player just leaving fullscreen, awaiting
    /// its own smaller picture. Ordinary hit tests still pass through it.
    gap: Option<Placement>,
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
    /// For a frame its owner shows through: the owner's frame, its scroll and
    /// where the child lies on it.
    under: Option<(Route, u64, (f32, f32), (i32, i32))>,
}

#[derive(Default)]
struct Scratch {
    canvas: Option<Canvas>,
    painted: Option<ChildView>,
    /// Pixels the CPU filtered for it.
    filtered: u64,
    /// Where the document last asked about hides its owner whatever that shows
    /// (its `under` is left out). Empty when nothing worth it.
    solid: Option<(ChildView, Rect)>,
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
            let before = cpu_filters::spent();
            paint(dst);
            let after = cpu_filters::spent();
            self.filtered = after.pixels.saturating_sub(before.pixels);
            // (With a box left out it is only good for this picture.)
            self.painted = view.filter(|_| after.refused == before.refused);
        } else {
            cpu_filters::count(self.filtered);
        }
        dst
    }

    /// [`Scratch::pixels`] for a document its owner shows through, painted in `whole` by `paint`
    /// (the owner and the document, within a clip). When only the owner changed since the last
    /// picture (a page scrolls under a dialog), what the document hides is there already.
    /// `document` paints the document alone.
    fn pixels_over(&mut self, (w, h): (u32, u32), view: ChildView, whole: Rect, paint: impl Fn(&mut Canvas, Rect), document: impl Fn(&mut Canvas)) -> &Canvas {
        let alone = |v: ChildView| ChildView { under: None, ..v };
        let kept = self.canvas.as_ref().is_some_and(|c| (c.width, c.height) == (w, h))
            && self.painted.is_some_and(|p| p != view && alone(p) == alone(view));
        if !kept {
            return self.pixels((w, h), Some(view), |dst| paint(dst, whole));
        }
        let known = self.solid.filter(|s| s.0 == alone(view)).map(|s| s.1);
        let Some(solid) = known else {
            self.solid = Some((alone(view), solid_box((w, h), whole, document)));
            return self.pixels((w, h), Some(view), |dst| paint(dst, whole));
        };
        self.pixels((w, h), Some(view), |dst| {
            for part in around(whole, solid) { paint(dst, part); }
        })
    }
}

/// What is left of `whole` without `hole`, a part of it: above, below and beside it.
fn around(whole: Rect, hole: Rect) -> impl Iterator<Item = Rect> {
    let parts = if hole.is_empty() { [whole, Rect::default(), Rect::default(), Rect::default()] } else {
        [Rect::new(whole.x, whole.y, whole.w, hole.y - whole.y), Rect::new(whole.x, hole.bottom(), whole.w, whole.bottom() - hole.bottom()),
            Rect::new(whole.x, hole.y, hole.x - whole.x, hole.h), Rect::new(hole.right(), hole.y, whole.right() - hole.right(), hole.h)]
    };
    parts.into_iter().filter(|r| !r.is_empty())
}

/// The largest box of whole [`CELL`]s within `whole` where `document` paints the same over black and over
/// white: what is below it does not show there.
fn solid_box((w, h): (u32, u32), whole: Rect, document: impl Fn(&mut Canvas)) -> Rect {
    const CELL: usize = 16;
    let over = |color: u32| {
        let mut c = Canvas::new(w, h);
        c.data.fill(color);
        document(&mut c);
        c
    };
    let (black, white) = (over(0), over(0xff_ffff));
    let (x0, y0) = (whole.x.max(0.0).ceil() as usize, whole.y.max(0.0).ceil() as usize);
    let (columns, rows) = ((whole.right().min(w as f32) as usize).saturating_sub(x0) / CELL, (whole.bottom().min(h as f32) as usize).saturating_sub(y0) / CELL);
    // For each row of cells: how many solid ones there are above each cell, and the largest box that ends in it.
    let (mut heights, mut best) = (vec![0usize; columns], (0, 0, 0, 0, 0));
    for row in 0..rows {
        let mut solid = vec![true; columns];
        for y in y0 + row * CELL..y0 + (row + 1) * CELL {
            let line = y * w as usize + x0..y * w as usize + x0 + columns * CELL;
            for (cell, (a, b)) in solid.iter_mut().zip(black.data[line.clone()].chunks_exact(CELL).zip(white.data[line].chunks_exact(CELL))) {
                *cell = *cell && a.iter().zip(b).all(|(a, b)| (a ^ b) & 0xff_ffff == 0);
            }
        }
        for (height, solid) in heights.iter_mut().zip(solid) { *height = if solid { *height + 1 } else { 0 }; }
        for left in 0..columns {
            let mut low = usize::MAX;
            for (right, height) in heights.iter().enumerate().skip(left) {
                low = low.min(*height);
                if low * (columns - left) <= best.0 { break; }
                let cells = low * (right + 1 - left);
                if cells > best.0 { best = (cells, left, row + 1 - low, right + 1 - left, low); }
            }
        }
    }
    let (_, left, top, across, down) = best;
    Rect::new((x0 + left * CELL) as f32, (y0 + top * CELL) as f32, (across * CELL) as f32, (down * CELL) as f32)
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
        if self.scratch.solid.is_some_and(|v| v.0.route == route) {
            self.scratch.solid = None;
        }
    }

    pub(super) fn invalidate(&mut self) {
        // Keep the token-to-route map with the pixels until the next reset.
        // Only a pending fullscreen exit can use it, to pin a destination.
        self.valid = false;
    }

    pub(super) fn holes(&self) -> &[Hole] {
        if self.valid { &self.holes } else { &[] }
    }

    /// The placeholder that shows at a point in page CSS px. Where the page
    /// covers it, the point is the page's.
    pub(super) fn hole_at(&self, x: f32, y: f32, scroll: (f32, f32)) -> Option<Hole> {
        if !self.current(scroll) { return None; }
        let (px, py) = (self.area.x + x * self.scale, self.area.y + y * self.scale);
        self.hole_of(px, py).copied()
    }

    /// No composition is available while an IME resize or a layout
    /// update is waiting for its matching raster.
    fn hole_of(&self, px: f32, py: f32) -> Option<&Hole> {
        let token = self.surface.hit(px, py).filter(|&token| token != 0)?;
        self.holes.iter().find(|h| h.place.token == token && h.rect.contains(px, py))
    }

    pub(super) fn interactive(&self, route: Route) -> Option<bool> {
        self.valid.then(|| self.layer(route).is_some_and(|p| p.interactive))
    }

    #[cfg(test)]
    pub(super) fn put_away(&mut self, route: Route) {
        self.away.push(route);
    }

    pub(super) fn is_away(&self, route: Route) -> bool {
        self.valid && self.away.contains(&route)
    }

    pub(super) fn layer(&self, route: Route) -> Option<Placement> {
        if !self.valid { return None; }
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
            display.layers.push(Placement { route, origin: (0.0, 0.0), clip: area, painted: area, scroll: (0.0, 0.0), interactive: true, revision: 0, token, warp, clear: false });
        }
        display
    }

    /// A frame with the box `rect` (CSS px) in a page shown in `area` at
    /// `scale` and scrolled to `scroll`. Something of the page covers the
    /// device pixels `over` (x, y, w, h).
    #[cfg(test)]
    pub(super) fn staged_at(route: Route, rect: Rect, area: Rect, scroll: (f32, f32), scale: f32, over: [usize; 4]) -> Display {
        let (width, height) = (area.right().ceil() as usize, area.bottom().ceil() as usize);
        let mut page = Canvas::new(width as u32, height as u32);
        let mut display = Display { valid: true, scale, area, ..Display::default() };
        let mark = rabbithole_engine::remote_frame_color(1);
        page.data.fill(1);
        assert!(display.surface.reset(&page));
        // The marker as the page paints it: mixed where the box covers a pixel in part.
        let left = area.x.floor() + rect.x * scale - (scroll.0 * scale).round();
        let top = area.y.floor() + rect.y * scale - (scroll.1 * scale).round();
        let part = |at: usize, from: f32, size: f32| ((at as f32 + 1.0).min(from + size) - (at as f32).max(from)).clamp(0.0, 1.0);
        for y in 0..height {
            for x in 0..width {
                let cover = part(x, left, rect.w * scale) * part(y, top, rect.h * scale);
                if cover > 0.0 { page.data[y * width + x] = if cover > 0.998 { mark } else { 2 }; }
            }
        }
        for row in over[1]..over[1] + over[3] { page.data[row * width + over[0]..][..over[2]].fill(1); }
        let mut child = Canvas::new((rect.w * scale).round() as u32, (rect.h * scale).round() as u32);
        child.data.fill(5);
        let anchor = rabbithole_engine::RemoteAnchor::Document;
        let (origin, clip) = placement(rect, rect, anchor, page_corner(area), scroll, area, scale, None);
        let painted = painted(rect, rect, anchor, page_corner(area), scroll, scale, None);
        assert!(display.surface.put(&mut page, &child, origin, clip, mark, 0, 1));
        display.layers.push(Placement { route, origin, clip, painted, scroll: (0.0, 0.0), interactive: true, revision: 0, token: 1, warp: None, clear: false });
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
        if visible.w < 1.0 || visible.h < 1.0 { return None; }
        // A pixel at an edge of the frame that its box covers in part shows the
        // page too and is the page's, also under a control that reaches it.
        // Every other one must be the frame's.
        let (x, y) = (p.clip.x.ceil(), p.clip.y.ceil());
        let whole = Rect::new(x, y, p.clip.right().floor() - x, p.clip.bottom().floor() - y).intersect(&p.painted);
        if !self.surface.owns(p.token, visible.intersect(&whole)) { return None; }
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
        let mut token = self.surface.hit(self.area.x + x * self.scale, self.area.y + y * self.scale)?;
        // (An owner comes before its frames.)
        while let Some(&(_, owner)) = self.empty.iter().find(|e| e.0 == token) { token = owner; }
        if token == 0 { return None; }
        self.layers.iter().find(|p| p.token == token).copied()
    }

    /// The last picture can identify a press even between two layouts.
    /// A current hit test after composition is still required for delivery.
    pub(super) fn exit_pixel(&self, route: Route, (x, y): (f32, f32), scroll: (f32, f32)) -> Option<Placement> {
        if self.scroll != scroll { return None; }
        let (px, py) = (self.area.x + x * self.scale, self.area.y + y * self.scale);
        if !self.area.contains(px, py) || self.hole_of(px, py).is_some() { return None; }
        let token = self.surface.hit(px, py)?;
        self.layers.iter().chain(self.gap.iter())
            .find(|p| p.token == token && p.route == route && p.interactive).copied()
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

/// Most device pixels of a box that shows the page while its document has no
/// picture: what a document may have.
const MAX_EMPTY_PIXELS: u64 = MAX_TREE_PIXELS;

/// Whether the owner may show through `frame`, the last one of the document in
/// the frame `spec`: it has no background of its own, and its color scheme is
/// that of the frame's element (CSS Color Adjustment 1). Only the browser
/// knows both; neither process is told.
pub(super) fn shown_clear(spec: &rabbithole_engine::RemoteFrame, frame: &Frame) -> Option<()> {
    (frame.backdrop == Backdrop::Clear { dark: spec.dark }).then_some(())
}

/// The documents already composed, for what lies under the next one.
struct Owner<'a> {
    nodes: &'a [Node],
    layers: &'a [Placement],
    root: &'a Frame,
    area: Rect,
    scroll: (f32, f32),
    scale: f32,
}

impl Owner<'_> {
    /// Paint into `dst`, whose corner lies at `corner` of the window, what the
    /// document at `owner` (its frame `frame`) shows under one of its frames.
    fn paint_under(&self, dst: &mut Canvas, owner: Placement, frame: &Frame, corner: (i32, i32), clip: Rect, under: &rabbithole_engine::RemoteUnder) {
        if owner.token == 0 {
            frame.present_under(dst, self.area, clip, corner, self.scroll, self.scale, true, under);
            return;
        }
        // (The scratch canvas keeps the pixels of the child before: never leave them.)
        let node = &self.nodes[owner.token as usize - 1];
        let through = owner.clear.then(|| {
            let (at, above) = if node.owner.tab & CHILD == 0 { (None, self.root) } else {
                let at = self.layers.iter().find(|p| p.route == node.owner).copied()?;
                (Some(at), self.nodes[at.token as usize - 1].document.as_ref()?.frame.as_ref()?)
            };
            Some((at, above, above.unders.iter().find(|u| u.id == node.spec.id)?))
        }).flatten();
        if let Some((at, above, patch)) = through {
            let at = at.unwrap_or(Placement { token: 0, ..owner });
            self.paint_under(dst, at, above, corner, clip, patch);
        }
        let Some(doc) = node.document.as_ref() else {
            dst.fill_rect(clip, rabbithole_engine::gfx::Color::WHITE);
            return;
        };
        let area = Rect::new(0.0, 0.0, doc.view.width as f32, doc.view.height as f32);
        let from = (corner.0 - owner.origin.0.round() as i32, corner.1 - owner.origin.1.round() as i32);
        frame.present_under(dst, area, clip, from, doc.scroll, self.scale, through.is_none(), under);
    }
}

impl Node {
    /// Could it be written in, were it in the window?
    fn takes_keys(&self) -> bool {
        self.shown() && self.spec.interactive && !self.spec.warped && self.document.as_ref().is_some_and(|d| d.url.is_some())
    }
}

impl Tree {
    pub(in crate::gui) fn present(&mut self, root: &Frame, dst: &mut Canvas, area: Rect, scroll: (f32, f32), scale: f32) {
        let exiting = self.exiting_frame();
        let display = &mut self.display;
        display.invalidate();
        if self.nodes.is_empty() {
            if display.scratch.canvas.is_some() { *display = Display::default(); }
            return;
        }
        if root.remote_revision != self.root_revision || (root.scale - scale).abs() >= 0.001
            || area.is_empty() || !display.surface.reset(dst) { return; }
        display.layers.clear();
        display.holes.clear();
        display.empty.clear();
        display.away.clear();
        display.gap = None;
        display.area = area;
        display.scale = scale;
        display.scroll = placement_scroll(root, scroll);
        display.valid = true;

        // A node is appended only after its owner exists. The ownership
        // buffer also prevents overlapping siblings from claiming pixels
        // that have already been replaced by another document.
        for (index, node) in self.nodes.iter().enumerate() {
            if node.spec.clip.is_empty() {
                // Its owner clips it, or leaves out what is below a window
                // that the on-screen keyboard made short.
                let window = (area.w / scale, area.h / scale);
                let document = node.document.as_ref().is_some_and(|d| d.url.is_some());
                let out = |scroll| Tree::distance(node, scroll, window) > 0.0;
                if document && !node.spec.warped && (out(display.scroll) || out(root.scroll)) { display.away.extend(node.route()); }
                continue;
            }
            // The document and its picture for the box it has now.
            let ready = node.document.as_ref().and_then(|doc| Some((doc, doc.frame.as_ref()?)))
                .filter(|(doc, frame)| (frame.scale - doc.view.scale).abs() < 0.001 && (doc.owner_scale - scale).abs() < 0.001);
            let parent = if node.owner.tab & CHILD != 0 {
                // A frame is placed by moving it from its owner's corner. Inside a
                // rotated, scaled or skewed owner that would draw it, and give it
                // the pointer, where it is not: it shows and takes nothing.
                let Some(layer) = display.layer(node.owner).filter(|p| p.warp.is_none()) else {
                    if display.away.contains(&node.owner) && node.takes_keys() { display.away.extend(node.route()); }
                    continue;
                };
                layer
            } else {
                Placement {
                    route: node.owner, origin: page_corner(area), clip: area, painted: area,
                    scroll: display.scroll, interactive: true, revision: root.remote_revision, token: 0, warp: None, clear: false,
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
            let painted = painted(node.spec.rect, node.spec.clip, node.spec.anchor, parent.origin, parent.scroll, scale, baked_at);
            let clip = clip.intersect(&area);
            if clip.is_empty() {
                if parent.interactive && node.takes_keys() { display.away.extend(node.route()); }
                continue;
            }

            // The matte, if any, says how the owner combined the frame with its own layers.
            let matte = owner_frame.mattes.iter().find(|m| m.id == node.spec.id);
            let warp = matte.and_then(|m| m.xform);
            let marker = rabbithole_engine::remote_frame_color(node.spec.id);
            let corner = (x.round() as i32, y.round() as i32);
            let patch = owner_frame.unders.iter().find(|u| u.id == node.spec.id).filter(|_| warp.is_none() && !node.spec.warped);
            let Some((doc, frame)) = ready else {
                // (A new picture is due: the keyboard waits for it.)
                if parent.interactive && node.takes_keys() { display.away.extend(node.route()); }
                // (Its box is painted when the documents are in place.)
                if PLACEHOLDERS && node.placeholder().is_some() { continue; }
                // The owner shows through a box that has no picture. If the
                // player is resizing, retain the identity of its marker too.
                let gap = node.document.as_ref().filter(|d| {
                    exiting == Some(Route::of(&d.handle)) && d.url.is_some()
                        && node.shown() && node.spec.interactive && parent.interactive && !node.spec.warped && warp.is_none()
                });
                if patch.is_none() && gap.is_none() { continue; }
                let size = ((node.spec.rect.w * scale).round().max(1.0) as u32, (node.spec.rect.h * scale).round().max(1.0) as u32);
                if u64::from(size.0) * u64::from(size.1) > MAX_EMPTY_PIXELS { continue; }
                let token = (index + 1) as u8;
                let (owned, composed) = if let Some(patch) = patch {
                    let (nodes, layers) = (&self.nodes, &display.layers);
                    let scratch = display.scratch.pixels(size, None, |dst| {
                        let visible = Rect::new((clip.x - x).floor() - 1.0, (clip.y - y).floor() - 1.0, clip.w.ceil() + 3.0, clip.h.ceil() + 3.0);
                        let visible = visible.intersect(&Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32));
                        Owner { nodes, layers, root, area, scroll, scale }.paint_under(dst, parent, owner_frame, corner, visible, patch);
                    });
                    display.surface.put_composed(dst, scratch, size, (x, y), clip, marker, parent.token, token, matte, false)
                } else {
                    let marked = matte.is_none() && display.surface.mark_gap(dst, size, (x, y), clip, marker, parent.token, token);
                    (marked, marked)
                };
                if composed { display.empty.push((token, parent.token)); }
                if let Some(doc) = gap.filter(|_| owned) {
                    display.gap = Some(Placement {
                        route: Route::of(&doc.handle), origin: (x, y), interactive: true, clip, painted,
                        scroll: doc.scroll, revision: doc.revision, token, warp: None, clear: false,
                    });
                }
                continue;
            };
            let raster = doc.view.scale;
            let (w, h) = (doc.view.width, doc.view.height);
            let route = Route::of(&doc.handle);
            // Paint just the source pixels needed for the device clip.
            // A large child can have a smaller backing store than its box.
            let target = if raster == scale { (w, h) } else {
                ((node.spec.rect.w * scale).round().max(1.0) as u32, (node.spec.rect.h * scale).round().max(1.0) as u32)
            };
            let (sx, sy) = (w as f32 / target.0 as f32, h as f32 / target.1 as f32);
            // Turned, and the owner sent no map for it: moving it into place would misplace it.
            if node.spec.warped && warp.is_none() { continue; }
            // A warped frame is sampled anywhere in its box.
            let visible = if warp.is_some() { Rect::new(0.0, 0.0, w as f32, h as f32) } else {
                Rect::new(((clip.x - x) * sx).floor() - 1.0, ((clip.y - y) * sy).floor() - 1.0,
                    (clip.w * sx).ceil() + 3.0, (clip.h * sy).ceil() + 3.0)
            };
            // What the owner painted under a frame without a background: the frame is
            // painted over that instead of its own opaque base. (At another raster scale,
            // turned, or until the owner tells, it shows opaque.)
            let under = shown_clear(&node.spec, frame).filter(|_| target == (w, h) && raster == scale).and(patch);
            let scroll_of_owner = if parent.token == 0 { scroll } else {
                self.nodes[parent.token as usize - 1].document.as_ref().map_or((0.0, 0.0), |d| d.scroll)
            };
            // A video can advance without a new frame from the renderer.
            let still = frame.video.is_empty() && (under.is_none() || !parent.clear && owner_frame.is_still());
            let view = still.then(|| ChildView {
                route, seq: frame.seq, visible, scroll: doc.scroll, scale: raster,
                under: under.map(|_| (node.owner, owner_frame.seq, scroll_of_owner, corner)),
            });
            let (nodes, layers) = (&self.nodes, &display.layers);
            let whole = Rect::new(0.0, 0.0, w as f32, h as f32);
            let paint = |dst: &mut Canvas, visible: Rect| match under {
                Some(under) => {
                    Owner { nodes, layers, root, area, scroll, scale }.paint_under(dst, parent, owner_frame, corner, visible.intersect(&whole), under);
                    frame.present_over(dst, whole, visible, doc.scroll, raster);
                }
                // Its own scheme's canvas, which the element does not have.
                None if frame.backdrop == Backdrop::Clear { dark: true } => {
                    let [r, g, b] = rabbithole_engine::DARK_CANVAS;
                    dst.fill_rect(whole, rabbithole_engine::gfx::Color::rgb(r, g, b));
                    frame.present_over(dst, whole, visible, doc.scroll, raster);
                }
                None => { frame.present_within(dst, whole, visible, doc.scroll, raster); }
            };
            let scratch = match view {
                // (A layer that reads what is below it is drawn whole, and one the browser moves is elsewhere each time.)
                Some(view) if under.is_some() && parent.token == 0 && frame.is_still() && frame.filters_nothing() && owner_frame.filters_nothing() =>
                    display.scratch.pixels_over((w, h), view, visible.intersect(&whole), paint, |dst| frame.present_over(dst, whole, visible, doc.scroll, raster)),
                _ => display.scratch.pixels((w, h), view, |dst| paint(dst, visible)),
            };
            let token = (index + 1) as u8;
            // Under the owner's own translucent layers the marker is not intact:
            // the owner's matte says what it became. Only documents with
            // children of their own need the per-pixel record for them.
            let record = (matte.is_some() || display.surface.is_planar(parent.token)) && self.nodes.iter().any(|n| n.owner == route);
            let (owned, composed) = match (matte, warp) {
                (Some(matte), Some(_)) => display.surface.put_warped(dst, scratch, target, (x, y), clip, marker, parent.token, token, matte),
                _ => display.surface.put_composed(dst, scratch, target, (x, y), clip, marker, parent.token, token, matte, record),
            };
            if !owned && (root.scroll.0 - scroll.0).abs().max((root.scroll.1 - scroll.1).abs()) > 0.01 && parent.interactive && node.takes_keys() {
                // Not covered: the page's picture is of before a scroll.
                display.away.push(route);
            }
            if composed {
                display.layers.push(Placement {
                    route, origin: (x, y), clip, painted,
                    scroll: placement_scroll(frame, doc.scroll), revision: frame.remote_revision,
                    interactive: node.spec.interactive && parent.interactive && owned, token, warp, clear: under.is_some(),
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
            if node.owner.tab & CHILD != 0 || node.spec.clip.is_empty() || node.document.as_ref().is_none_or(|d| d.frame.is_none()) && !root.unders.iter().any(|u| u.id == node.spec.id) { continue; }
            let (_, clip) = placement(node.spec.rect, node.spec.clip, node.spec.anchor, page_corner(area), scroll, area, scale, baked_at);
            let clip = clip.intersect(&area);
            if !clip.is_empty() { out.push(clip); }
        }
        out
    }

    /// Compose the placeholders of the last picture into the pixels that the
    /// page left to their frames, as it would be done with a document: fixed
    /// bars, menus and dialogs of the page stay above them. `draw` paints one
    /// box, whose visible part is the rectangle.
    pub(super) fn paint_holes(&mut self, root: &Frame, dst: &mut Canvas, draw: impl Fn(&mut Canvas, Rect, Kind, bool)) {
        let display = &mut self.display;
        if !display.valid { return; }
        for hole in &display.holes {
            let Place { origin, size, clip, owner, token } = hole.place;
            let frame = if owner == 0 { Some(root) } else {
                self.nodes.get(owner as usize - 1).and_then(|n| n.document.as_ref()?.frame.as_ref())
            };
            let Some(frame) = frame else { continue };
            let matte = frame.mattes.iter().find(|m| m.id == hole.key.id);
            let whole = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
            let turned = matte.filter(|m| m.xform.is_some());
            // The same whole pixels that the surface writes.
            let (x, y) = (origin.0.round(), origin.1.round());
            let (left, top) = (clip.x.ceil().max(x), clip.y.ceil().max(y));
            let part = Rect::new(left - x, top - y, clip.right().floor() - left, clip.bottom().floor() - top).intersect(&whole);
            let part = if turned.is_some() { whole } else { part };
            if part.is_empty() { continue; }
            let picture = display.scratch.pixels(size, None, |canvas| draw(canvas, part, hole.kind, hole.retry));
            let marker = rabbithole_engine::remote_frame_color(hole.key.id);
            if let Some(matte) = turned {
                display.surface.put_warped(dst, picture, size, origin, clip, marker, owner, token, matte);
            } else {
                display.surface.put_composed(dst, picture, size, origin, clip, marker, owner, token, matte, false);
            }
        }
    }

    /// Placeholders sit where the live child would have been drawn.
    fn collect_holes(&mut self, root: &Frame, area: Rect, scale: f32) {
        let display = &mut self.display;
        for (index, node) in self.nodes.iter().enumerate() {
            let Some(stopped) = node.placeholder() else { continue };
            if node.spec.clip.is_empty() { continue; }
            let (owner, origin, pclip, pscroll, baked_at) = if node.owner.tab & CHILD != 0 {
                let Some(layer) = display.layer(node.owner).filter(|p| p.warp.is_none()) else { continue };
                let Some(owner) = self.nodes.iter().find(|n| n.route() == Some(node.owner)).and_then(|n| n.document.as_ref()) else { continue };
                let Some(frame) = owner.frame.as_ref() else { continue };
                if layer.revision != owner.revision { continue; }
                if node.spec.warped && !frame.mattes.iter().any(|m| m.id == node.spec.id && m.xform.is_some()) { continue; }
                (layer.token, layer.origin, layer.clip, layer.scroll, (!frame.has_moving_layers()).then_some(frame.scroll))
            } else {
                if root.remote_revision != self.root_revision { continue; }
                if node.spec.warped && !root.mattes.iter().any(|m| m.id == node.spec.id && m.xform.is_some()) { continue; }
                (0, page_corner(area), area, display.scroll, (!root.has_moving_layers()).then_some(root.scroll))
            };
            let ((x, y), clip) = placement(node.spec.rect, node.spec.clip, node.spec.anchor, origin, pscroll, pclip, scale, baked_at);
            let clip = clip.intersect(&area);
            // (The clip of a turned box is around it all.)
            let rect = if node.spec.warped { clip } else { Rect::new(x, y, node.spec.rect.w * scale, node.spec.rect.h * scale).intersect(&clip) };
            let size = ((node.spec.rect.w * scale).round().max(1.0) as u32, (node.spec.rect.h * scale).round().max(1.0) as u32);
            if rect.is_empty() || u64::from(size.0) * u64::from(size.1) > MAX_EMPTY_PIXELS { continue; }
            let place = Place { origin: (x, y), size, clip, owner, token: (index + 1) as u8 };
            display.holes.push(Hole { key: Key::of(node), rect, kind: stopped.kind, retry: stopped.retry.is_some(), place });
        }
    }

    pub(in crate::gui) fn bytes(&self) -> usize {
        self.display.bytes() + self.nodes.iter().filter_map(|n| n.document.as_ref()?.frame.as_ref())
            .map(|f| f.canvas.data.len() * 4).sum::<usize>()
    }
}

#[cfg(test)]
mod clear_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::embedded::Route;

    #[test]
    fn only_a_matching_static_view_reuses_the_child_pixels() {
        let mut d = Display::default();
        let route = Route { tab: 1, epoch: 2 };
        let visible = Rect::new(0.0, 0.0, 4.0, 3.0);
        let first = ChildView { route, seq: 5, visible, scroll: (0.0, 0.0), scale: 1.0, under: None };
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
            route: Route { tab: 4, epoch: 7 }, seq: 3, visible: clip, scroll: (0.0, 0.0), scale: 1.0, under: None,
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
        // The page is 400 by 500 device pixels. A bar of its own covers the lower half of the box.
        let (mut page, rect) = (Canvas::new(400, 500), Rect::new(20.0, 140.0, 100.0, 60.0));
        let marker = rabbithole_engine::remote_frame_color(3);
        page.data.fill(1);
        for y in 140..170 { page.data[y * 400 + 20..][..100].fill(marker); }
        assert!(d.surface.reset(&page));
        let place = Place { origin: (20.0, 140.0), size: (100, 60), clip: rect, owner: 0, token: 1 };
        d.holes.push(Hole { key, rect, kind: Kind::ProcessLimit, retry: true, place });
        assert!(d.hole_at(30.0, 30.0, (0.0, 50.0)).is_none(), "not painted yet");
        let mut picture = Canvas::new(100, 60);
        picture.data.fill(7);
        assert!(d.surface.put(&mut page, &picture, place.origin, rect, marker, 0, 1));
        // CSS (30, 30) is device (60, 160) inside the rect.
        assert_eq!(d.hole_at(30.0, 30.0, (0.0, 50.0)).map(|h| h.key), Some(key));
        assert!(d.hole_at(30.0, 30.0, (0.0, 60.0)).is_none(), "stale scroll");
        assert!(d.hole_at(200.0, 30.0, (0.0, 50.0)).is_none());
        // CSS (30, 40) is device (60, 180): in the box, under the bar of the page.
        assert!(d.hole_at(30.0, 40.0, (0.0, 50.0)).is_none(), "the page's own content");
        d.invalidate();
        assert!(d.hole_at(30.0, 30.0, (0.0, 50.0)).is_none());
    }
}
