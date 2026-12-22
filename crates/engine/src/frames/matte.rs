//! Mattes for remote frames the owner paints over (see [`RemoteMatte`]).
//!
//! The owner paints each remote frame's box with an opaque marker image. When
//! anything is painted above that image (a translucent mask, a gradient, an
//! opacity group, a rounded clip, a blend mode) the pixels are no longer the
//! marker. Painting is linear in the colour of the frame, so rastering the
//! owner twice, once with the placeholder black and once white, yields the
//! frame's coverage: `pixel = K + T * child`.
//!
//! A frame that only the plain marker rule can serve (nothing above it) costs
//! one walk over the display list and nothing else.
//!
//! A frame inside local same-origin child pages is painted inside their raster
//! images, not in this page's display list. Its matte (see `nested_*`) is made
//! by rastering the innermost child twice (the frame's placeholder black,
//! white), each page around it with its child's image swapped for that, and
//! this page twice with the outermost child's image swapped, so it composes all
//! the levels at once (as many as frames may nest). Under a rotation, scale or
//! skew anywhere on the way the matte's `xform` composes the maps.
use super::*;
use rabbithole_layout::{DisplayItem, HitScope};
use rabbithole_style::multiply_matrix;

/// Most occluder rectangles of one matte; beyond that the whole matte counts.
const MAX_OCCLUDERS: usize = 256;

type Matrix = [f32; 6];

fn wanted(f: &ChildFrame) -> bool { f.remote.is_some() && f.pending.is_none() && !f.stale && f.image.is_some() }

/// A local child (not a popup or script-only document) with a raster that has
/// remote frames of its own, or of local children like it.
fn nested_host(f: &ChildFrame) -> bool {
    f.remote.is_none() && !f.popup && !f.script_only && f.image.is_some()
        && f.page.as_ref().is_some_and(|p| p.frames.children.iter().any(|f| wanted(f) || nested_host(f)))
}

/// What a `remote_frame_mattes` answer depends on: the display list (its
/// rebuild counters), the raster geometry and the viewport.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct MatteKey { list: (u64, u64), scale: u32, scroll: (u32, u32), viewport: (u32, u32), nested: u64 }

/// Most stand-in rasters of local children kept per page, and their total bytes: a
/// raster is the child's whole box at device scale (4-8 MB at scale 2-2.625).
pub(super) const STAND_IN_ENTRIES: usize = 2;
pub(super) const STAND_IN_BYTES: usize = 16 << 20;

fn stand_in_bytes(image: &Image) -> usize { image.rgba.len() }

/// Keeps `image` as the most recently used entry, evicting the least recently used
/// ones until at most [`STAND_IN_ENTRIES`] fit in [`STAND_IN_BYTES`]. An image larger
/// than the budget is not kept (its matte is built uncached).
fn keep_stand_in(stands: &mut Vec<(StandInKey, Arc<Image>)>, key: StandInKey, image: Arc<Image>) {
    let bytes = stand_in_bytes(&image);
    if bytes > STAND_IN_BYTES { return; }
    let mut total: usize = stands.iter().map(|(_, i)| stand_in_bytes(i)).sum();
    while !stands.is_empty() && (stands.len() >= STAND_IN_ENTRIES || total + bytes > STAND_IN_BYTES) {
        total -= stand_in_bytes(&stands[0].1);
        stands.remove(0);
    }
    stands.push((key, image));
}

/// What a nested stand-in raster of a local child depends on.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct StandInKey { child: usize, stamp: u64, scale: u32, marker: usize, rgb: [u8; 3] }

pub(super) struct MatteCache { key: MatteKey, mattes: Vec<RemoteMatte> }

struct Cand {
    id: u64,
    node: NodeId,
    image: Arc<Image>,
    /// Visible clip in viewport device px (unrounded, within the viewport).
    clip: Rect,
    /// The frame's placement origin in viewport device px.
    origin: (i32, i32),
    /// The frame takes the pointer where it lies (its layer is interactive).
    live: bool,
    /// A frame inside a local child: `image` is then the child's raster (what
    /// this page paints) and `node` the child's element.
    nested: Option<Nested>,
}

struct Nested {
    /// Index of the local child in `frames.children`.
    child: usize,
    /// From that child down to the page that holds the frame: the index of
    /// each further local child. Empty for a frame of the child itself.
    path: Vec<usize>,
    /// The frame's placeholder in that page's display list.
    marker: Arc<Image>,
    /// Where the child places the frame in its own viewport (device px).
    origin: (i32, i32),
    /// The child's own matte of the frame (child device px), when it has one.
    inner: Option<RemoteMatte>,
}

/// A scope of the list that can change what a frame inside it shows.
struct Scope { start: usize, altering: bool, id: u32 }

#[derive(Default)]
struct Walk {
    scroll: (f32, f32),
    scale: f32,
    transforms: Vec<Matrix>,
    fixed: bool,
    /// Inside a 3D group: coordinates are not tracked, any overlap is assumed.
    unknown: usize,
    scopes: Vec<Scope>,
    /// Candidates whose placeholder has been painted, in paint order.
    seen: Vec<usize>,
    found: Vec<bool>,
    altered: Vec<bool>,
    covered: Vec<bool>,
    /// A picture that can change behind an unchanged list was seen.
    animated: bool,
    next_scope: u32,
    /// Non-translation transforms currently open.
    skewed: usize,
    /// Per candidate: the ids of the scopes enclosing its placeholder.
    stack: Vec<Vec<u32>>,
    /// Per candidate: only plain opaque-coverage rects drew over it so far.
    plain: Vec<bool>,
    /// Per candidate: those rects (device px) and colours, in paint order.
    rects: Vec<Vec<(Rect, rabbithole_gfx::Color)>>,
    /// Per candidate: where the placeholder is painted (device px), when it can be known.
    placed: Vec<Option<Rect>>,
    /// Per candidate: the device bounds of everything but plain rects drawn before its
    /// placeholder, near its clip (anywhere: unbounded).
    under: Vec<Vec<Rect>>,
    /// Per candidate: the map from the child's raster (device px) to the
    /// viewport (device px) when the placeholder is drawn under a rotation,
    /// scale or skew.
    warp: Vec<Option<Matrix>>,
}

impl Walk {
    fn device(&self, r: Rect) -> Rect {
        let mut m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        for t in &self.transforms { m = multiply_matrix(m, *t); }
        if !self.fixed { m = multiply_matrix([1.0, 0.0, 0.0, 1.0, -self.scroll.0, -self.scroll.1], m); }
        if m.iter().any(|v| !v.is_finite()) { return Rect::new(f32::MIN / 4.0, f32::MIN / 4.0, f32::MAX / 2.0, f32::MAX / 2.0); }
        let b = rabbithole_gfx::path::transform_rect_bounds(&m, r);
        Rect::new(b.x * self.scale, b.y * self.scale, b.w * self.scale, b.h * self.scale)
    }

    /// Child raster px (device scale, origin at the corner of `rect`) to viewport device px
    /// for an image of `rect` drawn now: the CSS transform's linear part and the corner's image.
    fn child_map(&self, rect: Rect) -> Option<Matrix> {
        let mut m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        for t in &self.transforms { m = multiply_matrix(m, *t); }
        if !self.fixed { m = multiply_matrix([1.0, 0.0, 0.0, 1.0, -self.scroll.0, -self.scroll.1], m); }
        let f = [m[0], m[1], m[2], m[3], self.scale * (m[0] * rect.x + m[2] * rect.y + m[4]), self.scale * (m[1] * rect.x + m[3] * rect.y + m[5])];
        f.iter().all(|v| v.is_finite() && v.abs() < 1e7).then_some(f)
    }

    /// Something is drawn in `bounds` (None: anywhere) after the frames seen so far.
    /// `plain`: the item is a square cornered `Rect` of that colour, which a
    /// frame fully under it can compose analytically.
    fn draws(&mut self, cands: &[Cand], bounds: Option<Rect>, plain: Option<rabbithole_gfx::Color>) {
        let area = match bounds { Some(b) if self.unknown == 0 => Some(self.device(b)), _ => None };
        for i in 0..self.seen.len() {
            let c = self.seen[i];
            if area.is_some_and(|a| a.intersect(&cands[c].clip).is_empty()) { continue; }
            self.covered[c] = true;
            // The item is drawn inside scopes that also enclose the frame (so
            // they cannot cut it inside the frame's clip) and under plain translations.
            let ids = &self.stack[c];
            let simple = self.unknown == 0 && self.skewed == 0 && self.scopes.len() <= ids.len()
                && self.scopes.iter().zip(ids).all(|(s, &id)| s.id == id);
            match (plain, area) {
                (Some(color), Some(a)) if simple => { if color.a > 0 { self.rects[c].push((a, color)); } }
                _ => self.plain[c] = false,
            }
        }
    }

    /// Something that is not a plain rect is drawn in `bounds` (None: anywhere) before
    /// the placeholders not yet seen: what may show beyond their edges.
    fn before(&mut self, cands: &[Cand], bounds: Option<Rect>) {
        let area = match bounds { Some(b) if self.unknown == 0 => self.device(b), _ => Rect::new(f32::MIN / 4.0, f32::MIN / 4.0, f32::MAX / 2.0, f32::MAX / 2.0) };
        for c in 0..cands.len() {
            if self.found[c] { continue; }
            let k = cands[c].clip;
            if !area.intersect(&Rect::new(k.x - 4.0, k.y - 4.0, k.w + 8.0, k.h + 8.0)).is_empty() { self.under[c].push(area); }
        }
    }

    /// Whether everything drawn under frame `c` that is not a plain rect lies inside `inner`
    /// or away from `region` (device px), so that the pixels around `inner` show nothing
    /// but plain rects and the placeholder and can be rastered in bands.
    fn clear_of_bands(&self, c: usize, (x0, y0, x1, y1): (i32, i32, i32, i32), (ix0, iy0, ix1, iy1): (i32, i32, i32, i32)) -> bool {
        let region = Rect::new(x0 as f32 - 1.0, y0 as f32 - 1.0, (x1 - x0) as f32 + 2.0, (y1 - y0) as f32 + 2.0);
        self.under[c].iter().all(|r| {
            r.intersect(&region).is_empty() || (r.x >= ix0 as f32 + 1.0 && r.y >= iy0 as f32 + 1.0 && r.right() <= ix1 as f32 - 1.0 && r.bottom() <= iy1 as f32 - 1.0)
        })
    }

    fn open(&mut self, altering: bool) {
        self.next_scope += 1;
        self.scopes.push(Scope { start: self.seen.len(), altering, id: self.next_scope });
    }

    fn close(&mut self, altering: bool) {
        let Some(scope) = self.scopes.pop() else { return };
        if scope.altering || altering {
            for &c in &self.seen[scope.start..] { self.altered[c] = true; }
        }
    }

    fn walk(&mut self, cands: &[Cand], items: &[DisplayItem]) {
        use DisplayItem as D;
        for item in items {
            match item {
                D::PushClip(_) => self.open(false),
                D::PushClipRounded(..) | D::PushClipPath { .. } => self.open(true),
                D::PushLayer(_) => self.open(false),
                D::PushTransform(m) => {
                    self.transforms.push(*m);
                    let translation = m[0] == 1.0 && m[1] == 0.0 && m[2] == 0.0 && m[3] == 1.0;
                    if !translation { self.skewed += 1; }
                    self.open(!translation);
                }
                D::PopClip => self.close(false),
                D::PopTransform => {
                    if let Some(m) = self.transforms.pop() {
                        if !(m[0] == 1.0 && m[1] == 0.0 && m[2] == 0.0 && m[3] == 1.0) { self.skewed = self.skewed.saturating_sub(1); }
                    }
                    self.close(false);
                }
                D::PopLayer(opacity) => self.close(*opacity < 1.0),
                // Masks and blend modes alter the layer they belong to.
                D::LayerMask(_) | D::MaskComposite(_) | D::LayerBlend(_) => {
                    if let Some(top) = self.scopes.last_mut() { top.altering = true; }
                }
                D::PushFixed => self.fixed = true,
                D::PopFixed => self.fixed = false,
                D::Filtered { items, .. } | D::Blended { items, .. } | D::Isolated { items, .. } => {
                    self.before(cands, rabbithole_layout::display_item_bounds(item));
                    self.draws(cands, rabbithole_layout::display_item_bounds(item), None);
                    self.open(true);
                    self.walk(cands, items);
                    self.close(true);
                }
                D::Transform3d(group) => {
                    self.before(cands, None);
                    self.draws(cands, None, None);
                    self.unknown += 1;
                    self.open(true);
                    self.walk(cands, &group.items);
                    self.close(true);
                    self.unknown -= 1;
                }
                D::Image { image, .. } | D::ImageTiled { image, .. } if image.is_animated() || image.video_frame => {
                    self.animated = true;
                    self.before(cands, rabbithole_layout::display_item_bounds(item));
                    self.draws(cands, rabbithole_layout::display_item_bounds(item), None);
                }
                D::Rect { rect, color, radius } if *radius <= 0.5 => self.draws(cands, Some(*rect), Some(*color)),
                D::Image { image, opacity, rect, .. } if cands.iter().any(|c| Arc::ptr_eq(&c.image, image)) => {
                  // Several frames of one local child share its raster.
                  for c in (0..cands.len()).filter(|&c| Arc::ptr_eq(&cands[c].image, image)) {
                    self.found[c] = true;
                    self.stack[c] = self.scopes.iter().map(|s| s.id).collect();
                    // Painted unscaled-grid snapped at scale 1, as it is, fractional otherwise.
                    self.placed[c] = (self.unknown == 0 && self.skewed == 0).then(|| {
                        let r = self.device(*rect);
                        if self.scale == 1.0 {
                            let (x0, y0, x1, y1) = (r.x + 0.5, r.y + 0.5, r.right() + 0.5, r.bottom() + 0.5);
                            let (x0, y0, x1, y1) = (x0.floor(), y0.floor(), x1.floor(), y1.floor());
                            Rect::new(x0, y0, x1 - x0, y1 - y0)
                        } else { r }
                    });
                    self.warp[c] = (self.unknown == 0 && self.skewed > 0).then(|| self.child_map(*rect)).flatten();
                    if let (Some(m), Some(_)) = (self.warp[c], cands[c].nested.as_ref()) {
                        // A child's raster has whole pixels: it is stretched onto its box.
                        let (kx, ky) = (rect.w * self.scale / image.width.max(1) as f32, rect.h * self.scale / image.height.max(1) as f32);
                        self.warp[c] = Some([m[0] * kx, m[1] * kx, m[2] * ky, m[3] * ky, m[4], m[5]]);
                    }
                    if *opacity < 1.0 { self.altered[c] = true; }
                    self.seen.push(c);
                  }
                }
                other => {
                    if let Some(bounds) = rabbithole_layout::display_item_bounds(other) {
                        // Scope openers have bounds too but draw nothing themselves.
                        self.before(cands, Some(bounds));
                        self.draws(cands, Some(bounds), None);
                    }
                }
            }
        }
    }
}

/// Swap the placeholder for `with` wherever the list (or a group in it) draws it.
fn swap(items: &mut [DisplayItem], target: &Arc<Image>, with: &Arc<Image>) {
    for item in items {
        match item {
            DisplayItem::Image { image, .. } if Arc::ptr_eq(image, target) => *image = Arc::clone(with),
            DisplayItem::Filtered { items, .. } | DisplayItem::Blended { items, .. } | DisplayItem::Isolated { items, .. } => swap(items, target, with),
            DisplayItem::Transform3d(group) => swap(&mut group.items, target, with),
            _ => {}
        }
    }
}

/// `(pixel, tint, channels differ)` of the matte for the owner's pixel painted
/// with the frame black (`b`) and white (`wh`).
fn matte_pixel(b: u32, wh: u32) -> (u32, u32, bool) {
    let t = [16u32, 8, 0].map(|s| ((wh >> s) & 255).saturating_sub((b >> s) & 255));
    let mean = (t[0] + t[1] + t[2] + 1) / 3;
    ((mean << 24) | (b & 0x00ff_ffff), (t[0] << 16) | (t[1] << 8) | t[2], t.iter().max().unwrap() - t.iter().min().unwrap() > 2)
}

/// The canvas' blend of `src` with 8-bit `alpha` over an opaque pixel
/// (rabbithole_gfx's `blend`, which a fully covered pixel of `fill_rect` uses).
fn blend(dst: u32, src: rabbithole_gfx::Color, alpha: u32) -> u32 {
    if alpha >= 255 { return src.to_u32(); }
    if alpha == 0 { return dst; }
    let inv = 255 - alpha;
    let ch = |s: u32, d: u32| (s * alpha + d * inv + 127) / 255;
    (ch(src.r as u32, (dst >> 16) & 255) << 16) | (ch(src.g as u32, (dst >> 8) & 255) << 8) | ch(src.b as u32, dst & 255)
}

/// When the rects drawn over a frame each cover its whole region (with a
/// pixel to spare, so that snapping and coverage cannot reach a pixel of it),
/// every pixel of the matte is the same: the rects composed over black and
/// over white, in paint order, with the canvas' own 8-bit arithmetic. The
/// region must also be the clip exactly, and lie inside the painted
/// placeholder, so that no pixel of it is partly covered.
fn uniform_matte(rects: &[(Rect, rabbithole_gfx::Color)], clip: Rect, placed: Option<Rect>, (x0, y0, x1, y1): (i32, i32, i32, i32), viewport: (u32, u32)) -> Option<(u32, u32)> {
    let whole = |a: f32, b: i32| (a - b as f32).abs() < 1e-3;
    if !(whole(clip.x, x0) && whole(clip.y, y0) && whole(clip.right(), x1) && whole(clip.bottom(), y1)) { return None; }
    let (x0, y0, x1, y1) = (x0 as f32, y0 as f32, x1 as f32, y1 as f32);
    // The painted placeholder must cover every pixel of the region fully.
    let p = placed?;
    if !(p.x <= x0 && p.y <= y0 && p.right() >= x1 && p.bottom() >= y1) { return None; }
    let (vw, vh) = (viewport.0 as f32, viewport.1 as f32);
    for (r, _) in rects {
        // A side at the viewport edge only has to reach it.
        let left = r.x <= x0 - 1.0 || (x0 <= 0.0 && r.x <= 0.0);
        let top = r.y <= y0 - 1.0 || (y0 <= 0.0 && r.y <= 0.0);
        let right = r.right() >= x1 + 1.0 || (x1 >= vw && r.right() >= x1);
        let bottom = r.bottom() >= y1 + 1.0 || (y1 >= vh && r.bottom() >= y1);
        if !(left && top && right && bottom) { return None; }
    }
    let over = |start: u32| rects.iter().fold(start, |v, (_, c)| blend(v, *c, c.a as u32));
    Some((over(0), over(0x00ff_ffff)))
}

/// Margin (device px) kept between the uniform interior of a matte and every
/// edge of the painted placeholder or the visible clip. The placeholder is
/// painted at its fractional position while the clip follows the rounded
/// placement (half a pixel apart at most), and antialiasing reaches a pixel
/// beyond an edge.
const EDGE_MARGIN: i32 = 2;

/// [`uniform_matte`] for a clip that does not land on whole device pixels (a
/// phone's scale, a fractional scroll): the pixels at least [`EDGE_MARGIN`]
/// inside the placeholder and the clip, and covered with a pixel to spare by
/// every rect, are all the same `(black, white)` pair; the band around them
/// is left to the caller to raster. Returns that interior `(x0, y0, x1, y1)`.
fn uniform_interior(rects: &[(Rect, rabbithole_gfx::Color)], clip: Rect, placed: Option<Rect>, region: (i32, i32, i32, i32), viewport: (u32, u32)) -> Option<((i32, i32, i32, i32), (u32, u32))> {
    let p = placed?;
    let (vw, vh) = (viewport.0 as f32, viewport.1 as f32);
    // A side that both extend past the viewport edge needs no margin there.
    let lo = |c: f32, q: f32| if c <= 0.0 && q <= 0.0 { i32::MIN } else { c.max(q).ceil() as i32 + EDGE_MARGIN };
    let hi = |c: f32, q: f32, v: f32| if c >= v && q >= v { i32::MAX } else { c.min(q).floor() as i32 - EDGE_MARGIN };
    let x0 = lo(clip.x, p.x).max(region.0);
    let y0 = lo(clip.y, p.y).max(region.1);
    let x1 = hi(clip.right(), p.right(), vw).min(region.2);
    let y1 = hi(clip.bottom(), p.bottom(), vh).min(region.3);
    if x1 <= x0 || y1 <= y0 { return None; }
    let (fx0, fy0, fx1, fy1) = (x0 as f32, y0 as f32, x1 as f32, y1 as f32);
    for (r, _) in rects {
        let left = r.x <= fx0 - 1.0 || (fx0 <= 0.0 && r.x <= 0.0);
        let top = r.y <= fy0 - 1.0 || (fy0 <= 0.0 && r.y <= 0.0);
        let right = r.right() >= fx1 + 1.0 || (fx1 >= vw && r.right() >= fx1);
        let bottom = r.bottom() >= fy1 + 1.0 || (fy1 >= vh && r.bottom() >= fy1);
        if !(left && top && right && bottom) { return None; }
    }
    let over = |start: u32| rects.iter().fold(start, |v, (_, c)| blend(v, *c, c.a as u32));
    Some(((x0, y0, x1, y1), (over(0), over(0x00ff_ffff))))
}

pub(super) fn invert(m: Matrix) -> Option<Matrix> {
    let det = m[0] * m[3] - m[1] * m[2];
    if det == 0.0 || !det.is_finite() { return None; }
    let (a, b, c, d) = (m[3] / det, -m[1] / det, -m[2] / det, m[0] / det);
    Some([a, b, c, d, -(a * m[4] + c * m[5]), -(b * m[4] + d * m[5])])
}

fn outward(r: Rect) -> (i32, i32, i32, i32) {
    (r.x.floor() as i32, r.y.floor() as i32, r.right().ceil() as i32, r.bottom().ceil() as i32)
}

impl Page {
    /// The painted rectangle of a hit entry in viewport device px: through
    /// its scopes outwards (clips intersect, translations and transforms move
    /// the bounding box), then the scroll unless it is viewport-fixed.
    fn hit_device_rect(&self, entry: &rabbithole_layout::HitEntry, scale: f32, scroll: (f32, f32)) -> Option<Rect> {
        let hits = &self.display_list.hits;
        let mut rect = entry.rect;
        let mut scope = entry.scope;
        let mut fixed = false;
        while let Some(index) = scope {
            let item = hits.scopes.get(index as usize)?;
            match item.scope {
                HitScope::Clip(bounds) => rect = rect.intersect(&bounds),
                HitScope::Shape { bounds, .. } => rect = rect.intersect(&bounds),
                HitScope::Sticky { delta: (x, y), .. } => rect = rect.translate(x, y),
                HitScope::Transform(None) => return None,
                HitScope::Transform(Some(inverse)) => {
                    let forward = invert(inverse)?;
                    rect = rabbithole_gfx::path::transform_rect_bounds(&forward, rect);
                }
                HitScope::Fixed => { fixed = true; break; }
            }
            if rect.is_empty() { return None; }
            scope = item.parent;
        }
        let (dx, dy) = if fixed { (0.0, 0.0) } else { scroll };
        Some(Rect::new((rect.x - dx) * scale, (rect.y - dy) * scale, rect.w * scale, rect.h * scale)).filter(|r| !r.is_empty())
    }

    pub(super) fn compute_frame_mattes(&mut self, scale: f32, scroll: (f32, f32), viewport_dev: (u32, u32), analytic: bool) -> Vec<RemoteMatte> {
        if viewport_dev.0 == 0 || viewport_dev.1 == 0 || !scale.is_finite() || scale <= 0.0
            || !self.frames.children.iter().any(|f| (wanted(f) || nested_host(f)) && self.doc.is_connected(f.node)) {
            return Vec::new();
        }
        let key = MatteKey {
            list: (self.incr.generation(), self.incr.stats.paint_only_patches),
            scale: scale.to_bits(), scroll: (scroll.0.to_bits(), scroll.1.to_bits()), viewport: viewport_dev,
            nested: self.nested_stamp(),
        };
        if !analytic { return self.build_frame_mattes(scale, scroll, viewport_dev, false).0; }
        if let Some(cache) = self.frames.matte_cache.as_ref().filter(|c| c.key == key) {
            return cache.mattes.clone();
        }
        self.frames.matte_cache = None;
        let (mattes, cacheable) = self.build_frame_mattes(scale, scroll, viewport_dev, true);
        if cacheable { self.frames.matte_cache = Some(MatteCache { key, mattes: mattes.clone() }); }
        mattes
    }

    /// The mattes, and whether they stay valid while the display list does not change.
    fn build_frame_mattes(&mut self, scale: f32, scroll: (f32, f32), viewport_dev: (u32, u32), analytic: bool) -> (Vec<RemoteMatte>, bool) {
        let none = (Vec::new(), true);
        let view = Rect::new(0.0, 0.0, viewport_dev.0 as f32, viewport_dev.1 as f32);
        let layers = self.remote_frame_layers();
        let mut cands: Vec<Cand> = Vec::new();
        for frame in &self.frames.children {
            if !wanted(frame) || !self.doc.is_connected(frame.node) { continue; }
            let Some(layer) = layers.iter().find(|l| l.id == frame.id) else { continue };
            if layer.clip.is_empty() { continue; }
            // Where the browser puts the frame (surface.rs placement()).
            let delta = layer.anchor.offset(scroll);
            let x = ((layer.rect.x - (scroll.0 - delta.0)) * scale).round();
            let y = ((layer.rect.y - (scroll.1 - delta.1)) * scale).round();
            let visible = Rect::new(x + (layer.clip.x - layer.rect.x) * scale, y + (layer.clip.y - layer.rect.y) * scale, layer.clip.w * scale, layer.clip.h * scale).intersect(&view);
            if visible.is_empty() { continue; }
            cands.push(Cand { id: frame.id, node: frame.node, image: frame.image.clone().unwrap(), clip: visible, origin: (x as i32, y as i32), live: layer.interactive, nested: None });
        }
        self.nested_cands(&mut cands, &layers, scale, scroll, view);
        if !cands.iter().any(|c| c.nested.is_some()) { self.frames.nested_stand_ins.clear(); }
        if cands.is_empty() { return none; }

        let mut walk = Walk { scroll, scale, found: vec![false; cands.len()], altered: vec![false; cands.len()], covered: vec![false; cands.len()], stack: vec![Vec::new(); cands.len()], plain: vec![true; cands.len()], rects: vec![Vec::new(); cands.len()], placed: vec![None; cands.len()], under: vec![Vec::new(); cands.len()], warp: vec![None; cands.len()], ..Walk::default() };
        walk.walk(&cands, &self.display_list.items);

        // Owner elements above the frame that receive pointer events.
        let hits = &self.display_list.hits;
        let mut occluders: Vec<Vec<Rect>> = vec![Vec::new(); cands.len()];
        for (k, cand) in cands.iter().enumerate() {
            let Some(own) = hits.entries.iter().rposition(|e| e.node == cand.node) else { continue };
            for entry in &hits.entries[own + 1..] {
                if entry.node == cand.node || self.is_flat_ancestor(entry.node, cand.node) { continue; }
                if let Some(r) = self.hit_device_rect(entry, scale, scroll) {
                    let r = r.intersect(&cand.clip);
                    if !r.is_empty() { occluders[k].push(r); }
                }
            }
        }

        // A local child drawn turned or with a warped frame inside: the map from its
        // raster to this viewport (device px).
        let into_view = |walk: &Walk, k: usize| walk.warp[k].or_else(|| walk.placed[k].map(|p| [1.0, 0.0, 0.0, 1.0, p.x, p.y]));

        // What the local child puts above its own remote frame occludes it too.
        for (k, cand) in cands.iter().enumerate() {
            let Some(n) = cand.nested.as_ref() else { continue };
            let (Some(inner), Some(map)) = (n.inner.as_ref(), into_view(&walk, k)) else { continue };
            for &(ox, oy, w, h) in &inner.occluders {
                let (x, y) = (n.origin.0 + inner.offset.0 + ox, n.origin.1 + inner.offset.1 + oy);
                let r = rabbithole_gfx::path::transform_rect_bounds(&map, Rect::new(x as f32, y as f32, w as f32, h as f32)).intersect(&cand.clip);
                if !r.is_empty() { occluders[k].push(r); }
            }
        }

        // A frame the owner hides completely or in part still takes the pointer, as in other
        // browsers, unless a clip-path or rounded shape cuts it (the owner has it there).
        let shaped: Vec<bool> = cands.iter().map(|c| {
            let hit = hits.entries.iter().rev().find(|e| e.node == c.node).or_else(|| hits.passive_frame(c.node));
            hit.is_none_or(|e| hits.shaped(e.scope)) || self.styles.get(c.node).is_some_and(|st| st.border_radius > 0.0)
        }).collect();
        // A live frame whose placeholder is never painted (opacity 0 skips the subtree) needs no raster:
        // its matte is one run and the browser leaves the owner's pixels alone.
        let blind = |k: usize| !walk.found[k] && cands[k].live && cands[k].nested.is_none() && !shaped[k];
        let mut needed: Vec<usize> = (0..cands.len()).filter(|&k| blind(k) || walk.found[k] && (walk.warp[k].is_some() || walk.altered[k] || walk.covered[k] || !occluders[k].is_empty() || cands[k].nested.as_ref().is_some_and(|n| n.inner.is_some()))).collect();
        needed.retain(|&k| !cands[k].clip.is_empty());
        if needed.is_empty() { return none; }

        let background = self.background;
        let mut canvas = Canvas::new(1, 1);
        // Band rasters walk only the items that reach them: an index of the list, kept while the list is.
        let list_key = (self.incr.generation(), self.incr.stats.paint_only_patches);
        let mut index = if analytic { self.frames.matte_index.take().filter(|(k, _)| *k == list_key).map(|(_, i)| i) } else { None };
        let mut out = Vec::new();
        for k in needed {
            let cand = &cands[k];
            let (x0, y0, x1, y1) = outward(cand.clip);
            let (x0, y0) = (x0.max(0), y0.max(0));
            let (x1, y1) = (x1.min(viewport_dev.0 as i32), y1.min(viewport_dev.1 as i32));
            if x1 <= x0 || y1 <= y0 { continue; }
            let (w, h) = ((x1 - x0) as u32, (y1 - y0) as u32);
            let region = Rect::new(x0 as f32, y0 as f32, w as f32, h as f32);
            if blind(k) {
                let mut occ = occluder_rects(&occluders[k], (x0, y0, x1, y1));
                occ.shrink_to_fit();
                out.push(RemoteMatte {
                    id: cand.id, offset: (x0 - cand.origin.0, y0 - cand.origin.1), width: w, height: h,
                    pixels: MattePixels::from_runs(vec![((w * h), 0)]).unwrap(), tint: None, occluders: occ, xform: None, through: MatteThrough::Blind,
                });
                continue;
            }
            let exact = analytic && !walk.altered[k] && walk.plain[k] && walk.warp[k].is_none() && cand.nested.is_none();
            let uniform = if exact { uniform_matte(&walk.rects[k], cand.clip, walk.placed[k], (x0, y0, x1, y1), viewport_dev) } else { None };
            let n = (w * h) as usize;
            let (pixels, tint): (MattePixels, Option<MattePixels>) = if let Some((black, white)) = uniform {
                let (p, t, tinted) = matte_pixel(black, white);
                (MattePixels::from_runs(vec![(n as u32, p)]).unwrap(), tinted.then(|| MattePixels::from_runs(vec![(n as u32, t)]).unwrap()))
            } else if let Some(banded) = exact.then(|| uniform_interior(&walk.rects[k], cand.clip, walk.placed[k], (x0, y0, x1, y1), viewport_dev)).flatten()
                .filter(|(inner, _)| walk.clear_of_bands(k, (x0, y0, x1, y1), *inner))
                .and_then(|(inner, pair)| {
                    let ix = index.get_or_insert_with(|| rabbithole_layout::ItemIndex::build(&self.display_list));
                    let ix: &rabbithole_layout::ItemIndex = ix;
                    self.banded_matte(&mut canvas, cand, (x0, y0, x1, y1), inner, pair, scale, scroll, background, ix)
                }) {
                (banded, None)
            } else {
                let (Some(black), Some(white)) = (self.raster_cand(&mut canvas, cand, [0, 0, 0], region, scale, scroll, background, analytic, walk.placed[k]), self.raster_cand(&mut canvas, cand, [255, 255, 255], region, scale, scroll, background, analytic, walk.placed[k])) else { continue };
                let mut pixels = MatteBuilder::default();
                let mut tint = MatteBuilder::default();
                let mut tinted = false;
                // Equal (black, white) pairs make one run: decide once per run.
                let (mut pair, mut count, mut word) = (None, 0u32, (0u32, 0u32));
                for (&b, &wh) in black.iter().zip(&white) {
                    if pair != Some((b, wh)) {
                        pixels.push(word.0, count);
                        tint.push(word.1, count);
                        let (p, t, d) = matte_pixel(b, wh);
                        tinted |= d;
                        (pair, count, word) = (Some((b, wh)), 0, (p, t));
                    }
                    count += 1;
                }
                pixels.push(word.0, count);
                tint.push(word.1, count);
                (pixels.finish(), tinted.then(|| tint.finish()))
            };
            // The frame shows exactly as painted: the plain marker rule serves it.
            // A warped frame always needs its map, whatever the pixels say.
            // Pixels relative to the placement origin in, the frame's box out.
            let at_origin = [1.0, 0.0, 0.0, 1.0, cand.origin.0 as f32, cand.origin.1 as f32];
            let map = match &cand.nested {
                None => walk.warp[k].and_then(invert).map(|inv| multiply_matrix(inv, at_origin)),
                Some(n) => {
                    let inner = n.inner.as_ref().and_then(|m| m.xform);
                    (inner.is_some() || walk.warp[k].is_some()).then(|| into_view(&walk, k).and_then(invert)).flatten().map(|inv| {
                        // Viewport to the child's viewport, then to the frame's box.
                        let to_box = [1.0, 0.0, 0.0, 1.0, -n.origin.0 as f32, -n.origin.1 as f32];
                        let to_box = inner.map_or(to_box, |a| multiply_matrix(a, to_box));
                        multiply_matrix(to_box, multiply_matrix(inv, at_origin))
                    })
                }
            };
            let xform = map.filter(|a| a.iter().all(|v| v.is_finite() && v.abs() < 1e7));
            let through = if xform.is_none() && cand.nested.is_none() && !shaped[k] && cand.live && pixels.runs().iter().any(|r| r.1 >> 24 == 0) { MatteThrough::Clear } else { MatteThrough::No };
            let trivial = xform.is_none() && pixels.runs().iter().all(|r| r.1 == 0xff00_0000);
            let mut occ = occluder_rects(&occluders[k], (x0, y0, x1, y1));
            if trivial && occ.is_empty() { continue; }
            occ.shrink_to_fit();
            out.push(RemoteMatte {
                id: cand.id,
                offset: (x0 - cand.origin.0, y0 - cand.origin.1),
                width: w, height: h,
                pixels,
                tint,
                occluders: occ,
                xform,
                through,
            });
        }
        if let Some(ix) = index { self.frames.matte_index = Some((list_key, ix)); }
        (out, !walk.animated)
    }

    fn is_flat_ancestor(&self, node: NodeId, of: NodeId) -> bool {
        let mut n = self.doc.flat_parent(of);
        while let Some(p) = n {
            if p == node { return true; }
            n = self.doc.flat_parent(p);
        }
        false
    }

    /// The display list rastered over each of `regions` (device px, whole
    /// numbers) with the frame's placeholder painted `rgb`, like the browser's
    /// page raster: white, then the page background, then the items at the
    /// painted scroll. Returns each region's pixels, row-major. The
    /// placeholder is restored before return.
    #[allow(clippy::too_many_arguments)]
    fn raster_regions(&mut self, canvas: &mut Canvas, cand: &Cand, rgb: [u8; 3], regions: &[Rect], scale: f32, scroll: (f32, f32), background: rabbithole_gfx::Color, index: Option<&rabbithole_layout::ItemIndex>) -> Vec<Vec<u32>> {
        let stand_in = solid(&cand.image, rgb);
        self.raster_regions_with(canvas, &cand.image, stand_in, regions, scale, scroll, background, index, 0.0)
    }

    /// [`Page::raster_regions`] with `stand_in` painted wherever the list draws `target`.
    ///
    /// `nudge` moves the canvas' grid by that many device px. A child raster is
    /// placed at `round(origin)`, and a canvas whose origin is a whole number of
    /// pixels away rounds an exact half the other way once the value is negative
    /// (halves go away from zero); a nudge past the float's step keeps the
    /// full paint's choice.
    #[allow(clippy::too_many_arguments)]
    fn raster_regions_with(&mut self, canvas: &mut Canvas, target: &Arc<Image>, stand_in: Arc<Image>, regions: &[Rect], scale: f32, scroll: (f32, f32), background: rabbithole_gfx::Color, index: Option<&rabbithole_layout::ItemIndex>, nudge: f32) -> Vec<Vec<u32>> {
        swap(&mut self.display_list.items, target, &stand_in);
        self.frames.matte_rasters += regions.len() as u64;
        let mut out = Vec::with_capacity(regions.len());
        for region in regions {
            // A canvas of the region alone, its pixel grid shifted by whole device
            // pixels so that everything lands where the full raster puts it.
            let (x0, y0, w, h) = (region.x as i32, region.y as i32, region.w as u32, region.h as u32);
            if canvas.width != w || canvas.height != h { canvas.resize(w, h); }
            canvas.clear(rabbithole_gfx::Color::WHITE);
            if background.a > 0 { canvas.fill_rect(Rect::new(0.0, 0.0, w as f32, h as f32), background); }
            canvas.push_transform([scale, 0.0, 0.0, scale, -(x0 as f32) + nudge, -(y0 as f32) + nudge]);
            // paint_items culls with a view that is a superset of the area in user
            // space (CSS px less scroll) and of the canvas in device px.
            let user = Rect::new(region.x / scale, region.y / scale, region.w / scale, region.h / scale);
            let device = Rect::new(0.0, 0.0, w as f32, h as f32);
            match index {
                // Only the items that can reach the region, culled as tiles are.
                Some(ix) => {
                    let m = rabbithole_layout::paint::CULL_MARGIN;
                    let cull = Rect::new(user.x - m, user.y - m, user.w + 2.0 * m, user.h + 2.0 * m);
                    rabbithole_layout::paint::paint_items_indexed(ix, &self.display_list.items, canvas, &self.fonts, scroll.0, scroll.1, cull, (0.0, 0.0));
                }
                None => rabbithole_layout::paint::paint_items(&self.display_list.items, canvas, &self.fonts, scroll.0, scroll.1, user.union(&device), (0.0, 0.0)),
            }
            canvas.pop_transform();
            out.push(canvas.data.clone());
        }
        swap(&mut self.display_list.items, &stand_in, target);
        out
    }

    /// The matte of a region whose `inner` rectangle is the uniform
    /// `(black, white)` pair and whose surrounding band (a few pixels wide,
    /// along the fractional edges) is rastered. None when the band is tinted.
    #[allow(clippy::too_many_arguments)]
    fn banded_matte(&mut self, canvas: &mut Canvas, cand: &Cand, (x0, y0, x1, y1): (i32, i32, i32, i32), (ix0, iy0, ix1, iy1): (i32, i32, i32, i32), (black, white): (u32, u32), scale: f32, scroll: (f32, f32), background: rabbithole_gfx::Color, index: &rabbithole_layout::ItemIndex) -> Option<MattePixels> {
        let (w, ih) = (x1 - x0, iy1 - iy0);
        // Top, bottom, left and right bands, the left and right ones between them.
        let bands = [(x0, y0, w, iy0 - y0), (x0, iy1, w, y1 - iy1), (x0, iy0, ix0 - x0, ih), (ix1, iy0, x1 - ix1, ih)];
        let regions: Vec<Rect> = bands.iter().filter(|b| b.2 > 0 && b.3 > 0).map(|b| Rect::new(b.0 as f32, b.1 as f32, b.2 as f32, b.3 as f32)).collect();
        let mut words: [Vec<u32>; 2] = [Vec::new(), Vec::new()];
        for (slot, rgb) in [[0u8, 0, 0], [255, 255, 255]].into_iter().enumerate() {
            words[slot] = self.raster_regions(canvas, cand, rgb, &regions, scale, scroll, background, Some(index)).into_iter().flatten().collect();
        }
        let mut edge = Vec::with_capacity(words[0].len());
        for (&b, &wh) in words[0].iter().zip(&words[1]) {
            let (p, _, tinted) = matte_pixel(b, wh);
            if tinted { return None; }
            edge.push(p);
        }
        let (inner, _, tinted) = matte_pixel(black, white);
        if tinted { return None; }
        // Cursor into the concatenated bands, which follow the order of `bands`.
        let sizes: Vec<usize> = bands.iter().map(|b| if b.2 > 0 && b.3 > 0 { (b.2 * b.3) as usize } else { 0 }).collect();
        let starts = [0, sizes[0], sizes[0] + sizes[1], sizes[0] + sizes[1] + sizes[2]];
        let mut out = MatteBuilder::default();
        let row = |out: &mut MatteBuilder, from: usize, len: i32| for &p in &edge[from..from + len as usize] { out.push(p, 1); };
        for y in y0..y1 {
            if y < iy0 { row(&mut out, starts[0] + ((y - y0) * w) as usize, w); }
            else if y >= iy1 { row(&mut out, starts[1] + ((y - iy1) * w) as usize, w); }
            else {
                row(&mut out, starts[2] + ((y - iy0) * (ix0 - x0)) as usize, ix0 - x0);
                out.push(inner, (ix1 - ix0) as u32);
                row(&mut out, starts[3] + ((y - iy0) * (x1 - ix1)) as usize, x1 - ix1);
            }
        }
        Some(out.finish())
    }

    /// The region of a candidate's raster with its frame painted `rgb`.
    fn raster_cand(&mut self, canvas: &mut Canvas, cand: &Cand, rgb: [u8; 3], region: Rect, scale: f32, scroll: (f32, f32), background: rabbithole_gfx::Color, analytic: bool, placed: Option<Rect>) -> Option<Vec<u32>> {
        let Some(n) = &cand.nested else { return Some(self.raster_regions(canvas, cand, rgb, &[region], scale, scroll, background, None).remove(0)) };
        let child_image = self.raster_local_child(n, &cand.image, rgb, scale, analytic)?;
        // The child's raster can be drawn resampled (at a fractional position):
        // a pixel on the region's border then reads outside it. Raster a margin
        // and crop it, so those pixels see the same neighbours as the full paint.
        const MARGIN: i32 = 2;
        let wide = Rect::new(region.x - MARGIN as f32, region.y - MARGIN as f32, region.w + 2.0 * MARGIN as f32, region.h + 2.0 * MARGIN as f32);
        // Painted at whole device pixels the raster is copied, not resampled: no half to round
        // either way, and the nudge would only force the slow resampling path.
        // Under a transform (no `placed`) the raster is resampled either way.
        let nudge = if placed.is_none_or(|r| r.x == r.x.trunc() && r.y == r.y.trunc()) { 0.0 } else { 0.002 };
        let all = self.raster_regions_with(canvas, &cand.image, child_image, &[wide], scale, scroll, background, None, nudge).remove(0);
        let (w, h) = (region.w as usize, region.h as usize);
        let stride = w + 2 * MARGIN as usize;
        let mut out = Vec::with_capacity(w * h);
        for row in 0..h { let at = (row + MARGIN as usize) * stride + MARGIN as usize; out.extend_from_slice(&all[at..at + w]); }
        Some(out)
    }

    /// The local child's raster (like `Engine::render_frame`) with the
    /// placeholder of the remote frame inside it painted `rgb`. None when a
    /// raster would not have the size of the one its owner paints.
    /// `analytic_cache` off (the raster reference) never reuses a stand-in raster.
    fn raster_local_child(&mut self, n: &Nested, shown: &Arc<Image>, rgb: [u8; 3], scale: f32, analytic_cache: bool) -> Option<Arc<Image>> {
        let c = self.frames.children.get_mut(n.child)?;
        // The stand-in raster depends on the child alone (with what is in it), not
        // on this page's scroll or list: keep it while the child, the scale and the
        // placeholder stay. Only the outermost child's raster is kept.
        let key = StandInKey { child: n.child, stamp: tree_stamp(c), scale: scale.to_bits(), marker: Arc::as_ptr(&n.marker) as usize, rgb };
        if analytic_cache {
            let stands = &mut self.frames.nested_stand_ins;
            // Most recently used last: a hit moves to the back.
            if let Some(at) = stands.iter().position(|(k, _)| *k == key) { let hit = stands.remove(at); let image = Arc::clone(&hit.1); stands.push(hit); return Some(image); }
        }
        let (image, animated) = stand_in_raster(c, shown, &n.path, &n.marker, rgb, scale)?;
        if analytic_cache && !animated {
            // Older answers for this placeholder are stale.
            self.frames.nested_stand_ins.retain(|(k, _)| !(k.child == key.child && k.marker == key.marker && k.rgb == key.rgb));
            keep_stand_in(&mut self.frames.nested_stand_ins, key, Arc::clone(&image));
        }
        Some(image)
    }

    /// The remote frames in this page and in its local children that can get a
    /// matte: id, placeholder and the local children leading to each.
    fn remote_markers(&self, path: &mut Vec<usize>, out: &mut Vec<(u64, Arc<Image>, Vec<usize>)>) {
        for (i, f) in self.frames.children.iter().enumerate() {
            if !self.doc.is_connected(f.node) { continue; }
            if wanted(f) {
                out.push((f.id, f.image.clone().unwrap(), path.clone()));
            } else if nested_host(f) {
                let Some(page) = f.page.as_ref() else { continue };
                path.push(i);
                page.remote_markers(path, out);
                path.pop();
            }
        }
    }

    /// What the nested mattes depend on beyond this page's own list: each
    /// local child's raster, scroll and display list.
    fn nested_stamp(&self) -> u64 {
        let mut h = 0u64;
        for f in self.frames.children.iter().filter(|f| nested_host(f)) {
            h = (h.rotate_left(7) ^ tree_stamp(f)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        h
    }

    /// Candidates for the remote frames of local children whose raster this
    /// page paints at plain translations, in this page's viewport device px.
    fn nested_cands(&mut self, cands: &mut Vec<Cand>, layers: &[RemoteFrame], scale: f32, scroll: (f32, f32), view: Rect) {
        for bi in 0..self.frames.children.len() {
            let host = &self.frames.children[bi];
            if !nested_host(host) || !self.doc.is_connected(host.node) { continue; }
            // A raster this page has not picked up yet (the child changed
            // since) is not what it paints: the next paint makes the matte.
            if host.unpainted || host.page.as_ref().is_some_and(|p| frames_unpainted(p)) { continue; }
            let (node, shown, size) = (host.node, host.image.clone().unwrap(), host.size);
            let Some(child) = self.frames.children[bi].page.as_mut() else { continue };
            // The child's own mattes (its device px), for its frames it alters.
            let (cw, ch) = ((size.0 * scale).ceil().clamp(1.0, MAX_RASTER) as u32, (size.1 * scale).ceil().clamp(1.0, MAX_RASTER) as u32);
            let own_scroll = child.page_scroll;
            let mattes = child.compute_frame_mattes(scale, own_scroll, (cw, ch), true);
            let own_layers = child.remote_frame_layers();
            let mut frames = Vec::new();
            child.remote_markers(&mut Vec::new(), &mut frames);
            for (id, marker, path) in frames {
                let Some(layer) = layers.iter().find(|l| l.id == id) else { continue };
                if layer.clip.is_empty() { continue; }
                // Where the browser puts the frame (surface.rs placement()).
                let delta = layer.anchor.offset(scroll);
                let x = ((layer.rect.x - (scroll.0 - delta.0)) * scale).round();
                let y = ((layer.rect.y - (scroll.1 - delta.1)) * scale).round();
                let visible = Rect::new(x + (layer.clip.x - layer.rect.x) * scale, y + (layer.clip.y - layer.rect.y) * scale, layer.clip.w * scale, layer.clip.h * scale).intersect(&view);
                if visible.is_empty() { continue; }
                let own = mattes.iter().find(|m| m.id == id).cloned();
                let Some(there) = own_layers.iter().find(|l| l.id == id) else { continue };
                let delta = there.anchor.offset(own_scroll);
                let inner_origin = (((there.rect.x - (own_scroll.0 - delta.0)) * scale).round() as i32, ((there.rect.y - (own_scroll.1 - delta.1)) * scale).round() as i32);
                cands.push(Cand { id, node, image: shown.clone(), clip: visible, origin: (x as i32, y as i32), live: false, nested: Some(Nested { child: bi, path, marker, origin: inner_origin, inner: own }) });
            }
        }
    }
}

/// What a local child's own raster depends on: its raster, scroll and display list.
fn child_stamp(f: &ChildFrame) -> u64 {
    let Some(child) = f.page.as_ref() else { return 0 };
    let image = f.image.as_ref().map_or(0, |i| Arc::as_ptr(i) as usize as u64);
    let mut h = 0u64;
    for v in [image, f.unpainted as u64, child.incr.generation(), child.incr.stats.paint_only_patches, child.page_scroll.0.to_bits() as u64, child.page_scroll.1.to_bits() as u64] {
        h = (h.rotate_left(7) ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    h
}

/// [`child_stamp`] with those of the local children inside it that lead to
/// remote frames.
fn tree_stamp(f: &ChildFrame) -> u64 {
    let inner = f.page.as_ref().map_or(0, |p| p.nested_stamp());
    (child_stamp(f).rotate_left(7) ^ inner).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

/// The raster of the local child `c` (whose owner paints `shown`) with the
/// placeholder `marker`, found through the local children at `path`, painted
/// `rgb`; and whether any raster on the way may change behind its list.
fn stand_in_raster(c: &mut ChildFrame, shown: &Arc<Image>, path: &[usize], marker: &Arc<Image>, rgb: [u8; 3], scale: f32) -> Option<(Arc<Image>, bool)> {
    let pw = (c.size.0 * scale).ceil().clamp(1.0, MAX_RASTER) as u32;
    let ph = (c.size.1 * scale).ceil().clamp(1.0, MAX_RASTER) as u32;
    if (pw, ph) != (shown.width, shown.height) { return None; }
    let child = c.page.as_mut()?;
    // What this page paints differently, and as what.
    let (target, stand_in, inner_animated) = match path.split_first() {
        None => (Arc::clone(marker), solid(marker, rgb), false),
        Some((&next, rest)) => {
            let inner = child.frames.children.get_mut(next)?;
            let target = inner.image.clone()?;
            let (image, animated) = stand_in_raster(inner, &target, rest, marker, rgb, scale)?;
            (target, image, animated)
        }
    };
    let animated = inner_animated || list_animated(&child.display_list.items);
    swap(&mut child.display_list.items, &target, &stand_in);
    let mut canvas = Canvas::new(pw, ph);
    // As `Engine::render_scaled` starts: white, then an opaque background.
    canvas.clear(rabbithole_gfx::Color::WHITE);
    if child.background.a == 255 { canvas.fill_rect(Rect::new(0.0, 0.0, pw as f32, ph as f32), child.background); }
    let (sx, sy) = child.page_scroll;
    canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
    rabbithole_layout::paint(&child.display_list, &mut canvas, &child.fonts, sx, sy);
    canvas.pop_transform();
    swap(&mut child.display_list.items, &stand_in, &target);
    let mut image = (**shown).clone();
    image.rgba = Arc::new(canvas.to_rgba8());
    Some((Arc::new(image), animated))
}

/// Whether the list draws a picture that can change behind an unchanged list.
fn list_animated(items: &[DisplayItem]) -> bool {
    items.iter().any(|item| match item {
        DisplayItem::Image { image, .. } | DisplayItem::ImageTiled { image, .. } => image.is_animated() || image.video_frame,
        DisplayItem::Filtered { items, .. } | DisplayItem::Blended { items, .. } | DisplayItem::Isolated { items, .. } => list_animated(items),
        DisplayItem::Transform3d(group) => list_animated(&group.items),
        _ => false,
    })
}

/// An opaque image of `rgb` the size of `like`.
fn solid(like: &Arc<Image>, rgb: [u8; 3]) -> Arc<Image> {
    let mut image = (**like).clone();
    image.rgba = Arc::new([rgb[0], rgb[1], rgb[2], 255].repeat((image.width * image.height) as usize));
    Arc::new(image)
}

/// Occluders relative to the matte `(x0, y0, x1, y1)`: rounded outward,
/// without duplicates or rectangles inside another; the whole matte when
/// there are more than [`MAX_OCCLUDERS`].
fn occluder_rects(rects: &[Rect], (x0, y0, x1, y1): (i32, i32, i32, i32)) -> Vec<(i32, i32, u32, u32)> {
    let mut out: Vec<(i32, i32, i32, i32)> = Vec::new();
    for r in rects {
        let (a, b, c, d) = outward(*r);
        let (a, b, c, d) = (a.max(x0) - x0, b.max(y0) - y0, c.min(x1) - x0, d.min(y1) - y0);
        if c <= a || d <= b { continue; }
        if out.iter().any(|o| o.0 <= a && o.1 <= b && o.2 >= c && o.3 >= d) { continue; }
        out.retain(|o| !(a <= o.0 && b <= o.1 && c >= o.2 && d >= o.3));
        out.push((a, b, c, d));
    }
    if out.len() > MAX_OCCLUDERS { out = vec![(0, 0, x1 - x0, y1 - y0)]; }
    out.into_iter().map(|(a, b, c, d)| (a, b, (c - a) as u32, (d - b) as u32)).collect()
}
