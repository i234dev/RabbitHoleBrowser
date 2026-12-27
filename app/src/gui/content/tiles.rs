//! Tile transport (`RH_TILES=1`, off with `RH_TILES_NO_TRANSPORT=1`).
//!
//! A frame of a tiled page carries its base layer as a grid of 256 x 256
//! device pixel tiles instead of one canvas. The grid is anchored at the
//! page's device origin, so a scroll moves nothing and a repaint changes
//! the tiles it touches and no others. A [`TiledFrame`] lists every tile of
//! the window the frame covers: a tile is shared pixels (an `Arc`, handed
//! over without a copy inside a process), a solid colour, or `Unchanged`
//! (the receiver already holds this generation of the tile: only the wire
//! between processes uses it). Presenting needs nothing but the frame.
//!
//! The receiving side keeps a [`TileStore`](super::tile_store::TileStore)
//! that tells what changed between frames (window damage, counters).

use super::frame::{Pixels, PixelSource};
use rabbithole_engine::gfx::{Canvas, Color, Rect};
use rabbithole_engine::layout::display_list::StickyAnchor;
use rabbithole_engine::layout::paint::{LayerMotion, LiveBackdrop, MAX_LIVE_PIXELS, PageLayer, TileRef, TILE_SIZE};
use std::cmp::Ordering;
use std::sync::Arc;

/// Pixels in a tile.
pub const TILE_PIXELS: usize = (TILE_SIZE * TILE_SIZE) as usize;
/// Bytes of a tile's pixels (one transport slot).
pub const TILE_BYTES: usize = TILE_PIXELS * 4;
const TS: i32 = TILE_SIZE as i32;

/// Most layers a tree may list, and the largest grid coordinate and tile
/// count a frame may name (the renderer is not trusted).
pub const MAX_LAYERS: usize = 64;
/// The scales a frame may have been painted at.
pub const SCALES: std::ops::RangeInclusive<f32> = rabbithole_engine::PhoneViewport::SCALES;
pub const MAX_COORD: i32 = 4096;
/// The farthest a layer may be moved (device px), and the sharp picture of a
/// zoomed page, whose tiles count from a corner that goes along with it.
const MAX_OFFSET: u32 = 1 << 20;
const MAX_DETAIL_OFFSET: u32 = 1 << 28;
pub const MAX_TILES: usize = 4096;

/// Where a tile lies: the layer and the column and row of the layer's grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileKey {
    pub layer: u16,
    pub col: i32,
    pub row: i32,
}

impl Ord for TileKey {
    fn cmp(&self, o: &TileKey) -> Ordering {
        (self.layer, self.row, self.col).cmp(&(o.layer, o.row, o.col))
    }
}

impl PartialOrd for TileKey {
    fn partial_cmp(&self, o: &TileKey) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// The pixels of one tile (premultiplied ARGB, row-major, 256 x 256): an
/// owned vector, or a window on memory another process filled.
#[derive(Clone)]
pub enum TileBuf {
    Owned(Arc<Vec<u32>>),
    /// A tile in a shared source, at this pixel offset.
    View(Arc<dyn PixelSource>, usize),
}

impl TileBuf {
    /// Owned pixels; `None` unless there are exactly a tile's worth.
    pub fn owned(px: Arc<Vec<u32>>) -> Option<TileBuf> {
        (px.len() == TILE_PIXELS).then_some(TileBuf::Owned(px))
    }

    /// A tile at pixel `offset` of `source`; `None` when it does not fit.
    pub fn view(source: Arc<dyn PixelSource>, offset: usize) -> Option<TileBuf> {
        let end = offset.checked_add(TILE_PIXELS)?;
        (end <= source.pixels().len()).then_some(TileBuf::View(source, offset))
    }

    pub fn as_slice(&self) -> &[u32] {
        match self {
            TileBuf::Owned(v) => &v[..TILE_PIXELS],
            // The source may shrink under a hostile peer only if it is
            // not a mapping of fixed size; `view` checked the fit.
            TileBuf::View(s, off) => s.pixels().get(*off..*off + TILE_PIXELS).unwrap_or(&[]),
        }
    }

    /// Do both hold the very same memory?
    pub fn same(&self, other: &TileBuf) -> bool {
        match (self, other) {
            (TileBuf::Owned(a), TileBuf::Owned(b)) => Arc::ptr_eq(a, b),
            (TileBuf::View(a, x), TileBuf::View(b, y)) => x == y && std::ptr::eq(a.pixels().as_ptr(), b.pixels().as_ptr()),
            _ => false,
        }
    }
}

#[derive(Clone)]
pub enum TileData {
    Pixels(TileBuf),
    /// One colour all over (`0x00RRGGBB` as in canvas pixels).
    Solid(u32),
    /// The receiver holds this generation already.
    Unchanged,
}

#[derive(Clone)]
pub struct TileUpdate {
    pub key: TileKey,
    /// Per tab, increases whenever the tile is rastered again.
    pub gen: u64,
    pub data: TileData,
    /// How the pixels came from earlier generations by patching in place
    /// (`None`: a full raster, or nothing is known): see [`PatchStep`].
    pub patch: Option<Arc<[PatchStep]>>,
}

/// A changed part of a tile in tile pixels (left, top, right, bottom; the end
/// excluded), inside `0..=256`, never empty.
pub type PatchRect = (u16, u16, u16, u16);

/// Is `r` a non-empty rectangle inside a tile?
pub fn patch_rect_valid(r: PatchRect) -> bool {
    r.0 < r.2 && r.1 < r.3 && r.2 <= TILE_SIZE as u16 && r.3 <= TILE_SIZE as u16
}

/// The smallest rectangle holding both.
pub fn patch_rect_union(a: PatchRect, b: PatchRect) -> PatchRect {
    (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
}

/// One patch: generation `gen` is generation `base` with `rect` rastered
/// again and every other pixel of the tile equal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatchStep {
    pub base: u64,
    pub gen: u64,
    pub rect: PatchRect,
}

/// Most steps of a patch chain kept for a tile.
pub const MAX_PATCH_STEPS: usize = 8;

/// The changed part of a tile that holds generation `held`, to show
/// generation `gen`: the union of the rectangles of the steps of `chain`
/// from `held` on. `None` unless the chain is whole between the two (each
/// step starts where the one before ended, with valid rectangles, and the
/// last one ends at `gen`).
pub fn patch_since(chain: &[PatchStep], held: u64, gen: u64) -> Option<PatchRect> {
    let start = chain.iter().position(|s| s.base == held)?;
    let steps = &chain[start..];
    let mut rect: Option<PatchRect> = None;
    let mut at = held;
    for s in steps {
        if s.base != at || s.gen <= s.base || !patch_rect_valid(s.rect) {
            return None;
        }
        at = s.gen;
        rect = Some(rect.map_or(s.rect, |r| patch_rect_union(r, s.rect)));
    }
    if at == gen { rect } else { None }
}

/// Is `chain` a usable history of a tile that ends at generation `gen`:
/// not empty, each step starting where the one before ended, rectangles
/// inside the tile?
pub fn patch_chain_valid(chain: &[PatchStep], gen: u64) -> bool {
    let Some(last) = chain.last() else { return false };
    last.gen == gen
        && chain.len() <= MAX_PATCH_STEPS
        && chain.iter().all(|s| s.base < s.gen && patch_rect_valid(s.rect))
        && chain.windows(2).all(|w| w[0].gen == w[1].base)
}

/// The chain of a tile once a receiver that held generation `old_gen`
/// (with the chain `old`, ending there) is given the valid chain `new`: the
/// steps join when `new` has a step that starts at `old_gen`, else only `new`
/// is known. At most [`MAX_PATCH_STEPS`] steps are kept (the oldest go first).
pub fn patch_chain_join(old: &[PatchStep], old_gen: u64, new: &[PatchStep]) -> Vec<PatchStep> {
    let mut v: Vec<PatchStep> = match new.iter().position(|s| s.base == old_gen) {
        Some(j) if old.last().is_some_and(|l| l.gen == old_gen) => old.iter().chain(&new[j..]).copied().collect(),
        _ => new.to_vec(),
    };
    if v.len() > MAX_PATCH_STEPS {
        v.drain(..v.len() - MAX_PATCH_STEPS);
    }
    v
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileLayerKind {
    Base,
    Fixed,
    Sticky,
    Scroller,
    /// Document content a compositor moves and fades by itself (`props`):
    /// rastered at its rest position, without its animated transform and
    /// opacity.
    Animated,
    /// The sharp picture of a zoomed page (`detail.rs`): the last layer,
    /// opaque, on a page grid of its own `scale` (device px per CSS px, as
    /// `f32` bits). `loose`: it only holds at the scroll of the frame.
    Detail { scale: u32, loose: bool },
}

impl TileLayerKind {
    /// Not a layer of the page at the frame's scale: whoever walks those
    /// leaves it out.
    pub fn is_detail(&self) -> bool {
        matches!(self, TileLayerKind::Detail { .. })
    }
}

/// What a compositor does to an [`TileLayerKind::Animated`] layer. The
/// layer's tiles are the element at its rest position, fully opaque as
/// painted; showing the layer means moving them by `transform` and fading
/// them by `opacity`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayerProps {
    /// A 2D affine map `[a, b, c, d, e, f]` of device px of the page grid
    /// (the coordinates of `LayerInfo::origin_dev`): a point `(x, y)` of the
    /// rest position lands at `(a*x + c*y + e, b*x + d*y + f)`. The
    /// element's transform origin is folded in; the identity is
    /// `[1, 0, 0, 1, 0, 0]`.
    pub transform: [f32; 6],
    /// Group opacity, 0 to 1.
    pub opacity: f32,
}

impl LayerProps {
    pub const IDENTITY: LayerProps = LayerProps { transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], opacity: 1.0 };

    /// Finite, bounded numbers and an opacity in range: all a frame may carry.
    pub fn valid(&self) -> bool {
        self.transform.iter().all(|v| v.is_finite() && v.abs() <= 16_777_216.0) && self.opacity.is_finite() && (0.0..=1.0).contains(&self.opacity)
    }

    /// The bounds (left, top, right, bottom, page-grid device px) of a layer
    /// whose ink lies in `b` at rest, once moved: the box of the corners, a
    /// pixel wider each way for the resampling.
    pub fn map_bounds(&self, b: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
        let [a, bb, c, d, e, f] = self.transform;
        let pts = [(b.0, b.1), (b.2, b.1), (b.0, b.3), (b.2, b.3)].map(|(x, y)| (a * x as f32 + c * y as f32 + e, bb * x as f32 + d * y as f32 + f));
        let lo = |k: usize| pts.iter().map(|p| if k == 0 { p.0 } else { p.1 }).fold(f32::INFINITY, f32::min);
        let hi = |k: usize| pts.iter().map(|p| if k == 0 { p.0 } else { p.1 }).fold(f32::NEG_INFINITY, f32::max);
        let cl = |v: f32| v.clamp(-1.0e9, 1.0e9) as i32;
        (cl(lo(0).floor()) - 1, cl(lo(1).floor()) - 1, cl(hi(0).ceil()) + 1, cl(hi(1).ceil()) + 1)
    }
}

/// One layer of the tree. Layer 0 is the page (opaque, `Base`). The layers
/// above it are transparent (premultiplied ARGB, absent tiles draw nothing):
/// `Fixed` (a grid in viewport pixels, it never moves), `Scroller`
/// (document content above a fixed or sticky run: it moves with the page) and
/// `Sticky` (document pixels moved by `offset_dev`, and by the change of the
/// box's own displacement at present time, from `sticky`).
#[derive(Clone, Debug, PartialEq)]
pub struct LayerInfo {
    pub id: u16,
    pub kind: TileLayerKind,
    /// Device position on the page of the top-left corner of the window
    /// the layer shows (the grid is anchored at the page's device origin).
    pub origin_dev: (i32, i32),
    pub size_dev: (u32, u32),
    /// Translation the compositor applies to the layer (integer device
    /// px; zero for the base, which scrolls through the frame's origin).
    pub offset_dev: (i32, i32),
    /// Every pixel of the layer is opaque: a plain copy composites it.
    pub opaque: bool,
    /// A sticky layer: where the box lies, to place it for a scroll the
    /// frame was not painted at (`None` for the other kinds).
    pub sticky: Option<StickyAnchor>,
    /// An `Animated` layer's compositor properties (`None` for the other
    /// kinds). These change without any tile changing: a frame's tiles and
    /// a later `FromContent::LayerProps` carry them apart.
    pub props: Option<LayerProps>,
    /// A `Fixed` or `Sticky` layer: a box of what is shown below the layer that is filtered before the
    /// layer is painted over it.
    pub backdrop: Option<Arc<LiveBackdrop>>,
}

impl LayerInfo {
    /// Inclusive column and row ranges of the tiles the window touches.
    pub fn grid(&self) -> (i32, i32, i32, i32) {
        let (x0, y0) = self.origin_dev;
        let (w, h) = (self.size_dev.0 as i64, self.size_dev.1 as i64);
        let c1 = (x0 as i64 + w - 1).div_euclid(TS as i64) as i32;
        let r1 = (y0 as i64 + h - 1).div_euclid(TS as i64) as i32;
        (x0.div_euclid(TS), c1, y0.div_euclid(TS), r1)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayerTree {
    /// In paint order.
    pub layers: Vec<LayerInfo>,
    pub scale: f32,
    pub background: Color,
}

/// The tiles of a frame.
#[derive(Clone)]
pub struct TiledFrame {
    pub tree: Arc<LayerTree>,
    /// Sorted by key, one per tile of each layer's window.
    pub updates: Vec<TileUpdate>,
    /// The base layer's window as one canvas, kept by the window's side
    /// ([`TiledFrame::retain_page`]) so that showing the frame is one copy.
    pub page: Option<Arc<Pixels>>,
}

/// Most pixels of a retained page canvas (device px).
const MAX_RETAINED_PX: usize = 12 << 20;

impl TiledFrame {
    pub fn new(tree: Arc<LayerTree>, mut updates: Vec<TileUpdate>) -> TiledFrame {
        updates.sort_by_key(|u| u.key);
        TiledFrame { tree, updates, page: None }
    }

    /// Keep the base layer's window as one canvas, made from the one the
    /// frame before kept (`prev`): moved by the rows the window moved, with
    /// the tiles of `changed` drawn again and the rows it newly reaches
    /// drawn. A frame that lacks a tile of its window keeps none (showing it
    /// then fills what has no tile first). `tree_changed`: the scale or the
    /// layers differ from the frame before.
    pub fn retain_page(&mut self, prev: Option<&mut TiledFrame>, changed: &[TileKey], tree_changed: bool) {
        self.page = None;
        let (w, h) = self.tree.layers[0].size_dev;
        let (x0, y0) = self.tree.layers[0].origin_dev;
        if w == 0 || h == 0 || w as usize * h as usize > MAX_RETAINED_PX || !self.covers(0, (0, 0, w as i32, h as i32)) {
            return;
        }
        let old = if tree_changed { None } else { prev.and_then(|p| p.page.take().map(|pg| (pg, p.tree.layers[0].origin_dev))) };
        let (data, dy) = match old {
            Some((pg, (px, py))) if (pg.width, pg.height) == (w, h) && px == x0 && (y0 - py).unsigned_abs() < h => {
                let data = match Arc::try_unwrap(pg) {
                    Ok(p) => p.data,
                    Err(a) => a.data.clone(),
                };
                let v: Vec<u32> = match data {
                    super::frame::PixelData::Owned(v) => v,
                    other => other.to_vec(),
                };
                (v, Some(y0 - py))
            }
            _ => (vec![0u32; w as usize * h as usize], None),
        };
        let mut c = Canvas::from_pixels(w, h, data);
        let wi = w as usize;
        let exposed = match dy {
            None => (0, h as i32),
            Some(0) => (0, 0),
            Some(d) if d > 0 => {
                c.data.copy_within(d as usize * wi.., 0);
                (h as i32 - d, h as i32)
            }
            Some(d) => {
                let n = (-d) as usize;
                c.data.copy_within(..(h as usize - n) * wi, n * wi);
                (0, -d)
            }
        };
        if exposed.0 < exposed.1 {
            self.blit(0, &mut c, 0, 0, (0, exposed.0, w as i32, exposed.1));
        }
        if dy.is_some() {
            for k in changed.iter().filter(|k| k.layer == 0) {
                let (tx, ty) = (k.col * TS - x0, k.row * TS - y0);
                self.blit(0, &mut c, 0, 0, (tx, ty, tx + TS, ty + TS));
            }
        }
        self.page = Some(Arc::new(Pixels::from_canvas(&mut c)));
    }

    /// Is the frame well formed (what a decoder checks)? Layers and tile
    /// counts in range, keys strictly increasing and inside their layer's
    /// window, windows of sane size.
    pub fn valid(&self) -> bool {
        if !tree_valid(&self.tree) || self.updates.len() > MAX_TILES {
            return false;
        }
        let mut prev: Option<TileKey> = None;
        for u in &self.updates {
            if prev.is_some_and(|p| p >= u.key) {
                return false;
            }
            prev = Some(u.key);
            if !key_in_window(&self.tree, u.key) {
                return false;
            }
            if let TileData::Pixels(b) = &u.data {
                if b.as_slice().len() != TILE_PIXELS {
                    return false;
                }
            }
        }
        true
    }

    pub fn tile(&self, key: TileKey) -> Option<&TileUpdate> {
        self.updates.binary_search_by(|u| u.key.cmp(&key)).ok().map(|i| &self.updates[i])
    }

    /// Bytes of tile pixels the frame holds.
    pub fn bytes(&self) -> usize {
        self.updates.iter().filter(|u| matches!(u.data, TileData::Pixels(_))).count() * TILE_BYTES
    }

    /// Tiles of `layer` the window touches (`Some(false)` for a tile the
    /// frame lacks).
    fn layer_tiles(&self, layer: usize) -> impl Iterator<Item = ((i32, i32), Option<&TileUpdate>)> + '_ {
        let (c0, c1, r0, r1) = self.tree.layers[layer].grid();
        (r0..=r1).flat_map(move |r| (c0..=c1).map(move |c| ((c, r), self.tile(TileKey { layer: layer as u16, col: c, row: r }))))
    }

    /// Does every tile of the window that `clip` (pixels of the window,
    /// relative to its top-left corner) reaches have pixels (or a colour)?
    pub fn covers(&self, layer: usize, clip: (i32, i32, i32, i32)) -> bool {
        let info = &self.tree.layers[layer];
        let (x0, y0) = info.origin_dev;
        let (cx0, cy0, cx1, cy1) = clip;
        let (cx0, cy0) = (cx0.max(0), cy0.max(0));
        let (cx1, cy1) = (cx1.min(info.size_dev.0 as i32), cy1.min(info.size_dev.1 as i32));
        if cx0 >= cx1 || cy0 >= cy1 {
            return true;
        }
        self.layer_tiles(layer).all(|((c, r), u)| {
            let (tx, ty) = (c * TS - x0, r * TS - y0);
            let outside = tx >= cx1 || tx + TS <= cx0 || ty >= cy1 || ty + TS <= cy0;
            outside || u.is_some_and(|u| !matches!(u.data, TileData::Unchanged))
        })
    }

    /// Copy the part of the layer's window inside `clip` (window pixels
    /// relative to its top-left corner) to `dst`, whose pixel (`x`, `y`)
    /// shows the window's top-left corner. Tiles that have no pixels are
    /// left as they are.
    pub fn blit(&self, layer: usize, dst: &mut Canvas, x: i32, y: i32, clip: (i32, i32, i32, i32)) {
        let info = &self.tree.layers[layer];
        let (x0, y0) = info.origin_dev;
        let (cx0, cy0, cx1, cy1) = clip;
        let (cx0, cy0) = (cx0.max(0).max(-x), cy0.max(0).max(-y));
        let (cx1, cy1) = (cx1.min(info.size_dev.0 as i32).min(dst.width as i32 - x), cy1.min(info.size_dev.1 as i32).min(dst.height as i32 - y));
        if cx0 >= cx1 || cy0 >= cy1 {
            return;
        }
        let dw = dst.width as usize;
        let (c0, c1, r0, r1) = info.grid();
        let ts = TILE_SIZE as usize;
        // Row by row of the window, across the tiles of a tile row: the
        // destination is written in order (a tile at a time strides through
        // a window as tall as the screen, a page of memory per row).
        // (destination column, width, offset in the tile row, the tile's pixels or colour)
        let mut segs: Vec<(usize, usize, usize, Result<&[u32], u32>)> = Vec::with_capacity((c1 - c0 + 1).max(0) as usize);
        for r in r0..=r1 {
            let ty = r * TS - y0;
            let (b0, b1) = (ty.max(cy0), (ty + TS).min(cy1));
            if b0 >= b1 {
                continue;
            }
            segs.clear();
            for c in c0..=c1 {
                let tx = c * TS - x0;
                let (a0, a1) = (tx.max(cx0), (tx + TS).min(cx1));
                if a0 >= a1 {
                    continue;
                }
                let src = match self.tile(TileKey { layer: layer as u16, col: c, row: r }).map(|u| &u.data) {
                    Some(TileData::Solid(p)) => Err(*p),
                    Some(TileData::Pixels(b)) if b.as_slice().len() == TILE_PIXELS => Ok(b.as_slice()),
                    _ => continue,
                };
                segs.push(((a0 + x) as usize, (a1 - a0) as usize, (a0 - tx) as usize, src));
            }
            for py in b0..b1 {
                let row = (py + y) as usize * dw;
                let tile_row = (py - ty) as usize * ts;
                for &(dx, n, off, src) in &segs {
                    let d = row + dx;
                    match src {
                        Err(p) => dst.data[d..d + n].fill(p),
                        Ok(px) => dst.data[d..d + n].copy_from_slice(&px[tile_row + off..tile_row + off + n]),
                    }
                }
            }
        }
    }

    /// [`TiledFrame::blit`] of layer 0 one tile at a time (a measurement
    /// variant: `RH_TILES_BLITBENCH=1`).
    pub fn blit_tile_major(&self, dst: &mut Canvas, x: i32, y: i32, clip: (i32, i32, i32, i32)) {
        let info = &self.tree.layers[0];
        let (x0, y0) = info.origin_dev;
        let (cx0, cy0, cx1, cy1) = clip;
        let (cx0, cy0) = (cx0.max(0).max(-x), cy0.max(0).max(-y));
        let (cx1, cy1) = (cx1.min(info.size_dev.0 as i32).min(dst.width as i32 - x), cy1.min(info.size_dev.1 as i32).min(dst.height as i32 - y));
        let dw = dst.width as usize;
        for u in self.updates.iter().filter(|u| u.key.layer == 0) {
            let (tx, ty) = (u.key.col * TS - x0, u.key.row * TS - y0);
            let (a0, a1) = (tx.max(cx0), (tx + TS).min(cx1));
            let (b0, b1) = (ty.max(cy0), (ty + TS).min(cy1));
            if a0 >= a1 || b0 >= b1 {
                continue;
            }
            let n = (a1 - a0) as usize;
            for py in b0..b1 {
                let d = (py + y) as usize * dw + (a0 + x) as usize;
                match &u.data {
                    TileData::Solid(p) => dst.data[d..d + n].fill(*p),
                    TileData::Pixels(b) => {
                        let s = (py - ty) as usize * TILE_SIZE as usize + (a0 - tx) as usize;
                        if let Some(src) = b.as_slice().get(s..s + n) {
                            dst.data[d..d + n].copy_from_slice(src);
                        }
                    }
                    TileData::Unchanged => {}
                }
            }
        }
    }

    /// Composite the transparent layer `layer` (premultiplied ARGB, source
    /// over) onto `dst` like [`TiledFrame::blit`] copies the base: the part
    /// of its window inside `clip` (window pixels), whose top-left corner is
    /// at (`x`, `y`) of `dst`. Absent tiles draw nothing.
    pub fn blend(&self, layer: usize, dst: &mut Canvas, x: i32, y: i32, clip: (i32, i32, i32, i32)) {
        let info = &self.tree.layers[layer];
        let (x0, y0) = info.origin_dev;
        let (cx0, cy0, cx1, cy1) = clip;
        let (cx0, cy0) = (cx0.max(0).max(-x), cy0.max(0).max(-y));
        let (cx1, cy1) = (cx1.min(info.size_dev.0 as i32).min(dst.width as i32 - x), cy1.min(info.size_dev.1 as i32).min(dst.height as i32 - y));
        if cx0 >= cx1 || cy0 >= cy1 {
            return;
        }
        let dw = dst.width as usize;
        for ((c, r), u) in self.layer_tiles(layer) {
            let Some(u) = u else { continue };
            let (tx, ty) = (c * TS - x0, r * TS - y0);
            let (a0, a1) = (tx.max(cx0), (tx + TS).min(cx1));
            let (b0, b1) = (ty.max(cy0), (ty + TS).min(cy1));
            if a0 >= a1 || b0 >= b1 {
                continue;
            }
            let n = (a1 - a0) as usize;
            for py in b0..b1 {
                let d = (py + y) as usize * dw + (a0 + x) as usize;
                let out = &mut dst.data[d..d + n];
                match &u.data {
                    TileData::Solid(p) => out.iter_mut().for_each(|o| over(o, *p)),
                    TileData::Pixels(b) => {
                        let s = (py - ty) as usize * TILE_SIZE as usize + (a0 - tx) as usize;
                        if let Some(src) = b.as_slice().get(s..s + n) {
                            out.iter_mut().zip(src).for_each(|(o, &p)| over(o, p));
                        }
                    }
                    TileData::Unchanged => {}
                }
            }
        }
    }

    /// Page-grid bounds (left, top, right, bottom, device px) of the tiles of
    /// `layer` that hold pixels, clipped to its window.
    pub fn layer_ink_bounds(&self, layer: usize) -> Option<(i32, i32, i32, i32)> {
        let info = self.tree.layers.get(layer)?;
        let (x0, y0) = info.origin_dev;
        let (w, h) = (info.size_dev.0 as i32, info.size_dev.1 as i32);
        let mut bbox: Option<(i32, i32, i32, i32)> = None;
        for ((c, r), u) in self.layer_tiles(layer) {
            if !u.is_some_and(|u| !matches!(u.data, TileData::Unchanged)) {
                continue;
            }
            let (tx, ty) = ((c * TS - x0).max(0), (r * TS - y0).max(0));
            let (tx1, ty1) = ((c * TS + TS - x0).min(w), (r * TS + TS - y0).min(h));
            if tx < tx1 && ty < ty1 {
                bbox = Some(bbox.map_or((tx, ty, tx1, ty1), |b| (b.0.min(tx), b.1.min(ty), b.2.max(tx1), b.3.max(ty1))));
            }
        }
        bbox.map(|b| (b.0 + x0, b.1 + y0, b.2 + x0, b.3 + y0))
    }

    /// The ink of layer `layer` as one buffer: the bounding box of its tiles
    /// that hold pixels (clipped to its window), premultiplied ARGB, with
    /// transparent where no tile has any. Returns the buffer, its size and the
    /// page-grid position of its top-left pixel; `None` when the layer is empty.
    pub fn layer_ink(&self, layer: usize) -> Option<(Vec<u32>, (u32, u32), (i32, i32))> {
        let info = &self.tree.layers[layer];
        let (x0, y0) = info.origin_dev;
        let (w, h) = (info.size_dev.0 as i32, info.size_dev.1 as i32);
        let mut bbox: Option<(i32, i32, i32, i32)> = None;
        for ((c, r), u) in self.layer_tiles(layer) {
            if !u.is_some_and(|u| !matches!(u.data, TileData::Unchanged)) {
                continue;
            }
            let (tx, ty) = ((c * TS - x0).max(0), (r * TS - y0).max(0));
            let (tx1, ty1) = ((c * TS + TS - x0).min(w), (r * TS + TS - y0).min(h));
            if tx >= tx1 || ty >= ty1 {
                continue;
            }
            bbox = Some(bbox.map_or((tx, ty, tx1, ty1), |b| (b.0.min(tx), b.1.min(ty), b.2.max(tx1), b.3.max(ty1))));
        }
        let (bx0, by0, bx1, by1) = bbox?;
        let (bw, bh) = ((bx1 - bx0) as u32, (by1 - by0) as u32);
        let mut c = Canvas::new(bw, bh);
        c.data.fill(0);
        self.blit(layer, &mut c, -bx0, -by0, (bx0, by0, bx1, by1));
        Some((c.data, (bw, bh), (x0 + bx0, y0 + by0)))
    }

    /// Composite the `Animated` layer `layer` over `dst` as a compositor
    /// would: its tiles moved and faded by `props` (see
    /// [`super::animated::blend_with_props`]). `base` is where the page
    /// grid's origin lies in `dst`; only pixels inside `clip` (dst px) are written.
    pub fn blend_animated(&self, layer: usize, dst: &mut Canvas, base: (i32, i32), props: &LayerProps, clip: (i32, i32, i32, i32)) {
        let Some((px, size, origin)) = self.layer_ink(layer) else { return };
        super::animated::blend_with_props(dst, &px, size, origin, base, props, clip);
    }

    /// The transparent layers of the frame as `PageLayer`s (a frame sent
    /// the old way, or shown by a peer without tiles): the bands the layer
    /// tiles hold, moved by `offset_dev`, for the page scroll `scroll` the
    /// frame was painted at.
    pub fn page_layers(&self, scroll: (f32, f32)) -> Vec<Arc<PageLayer>> {
        self.numbered_page_layers(scroll, |_| None).into_iter().map(|(_, layer)| layer).collect()
    }

    /// [`Self::page_layers`], each with the number of its layer in the tree.
    /// `still(i)` gives a picture of the box filtered below layer `i`.
    pub fn numbered_page_layers(&self, scroll: (f32, f32), still: impl Fn(usize) -> Option<PageLayer>) -> Vec<(usize, Arc<PageLayer>)> {
        use rabbithole_engine::layout::StickyPatch;
        use rabbithole_engine::style::{Edges, Length};
        let mut out = Vec::new();
        for (i, info) in self.tree.layers.iter().enumerate().skip(1) {
            if info.kind == TileLayerKind::Animated || info.kind.is_detail() {
                continue;
            }
            let mut stills = Vec::new();
            if info.backdrop.is_some() {
                stills.extend(still(i).filter(|l| !l.is_empty()));
            }
            let motion = match (info.kind, &info.sticky) {
                (TileLayerKind::Fixed, _) => LayerMotion::Fixed,
                (TileLayerKind::Sticky, Some(a)) => {
                    let [top, right, bottom, left] = a.inset.map(|v| v.map_or(Length::Auto, Length::Px));
                    let patch = StickyPatch { item: 0, scope: 0, margin_rect: a.margin, border_rect: a.border, cb: a.container, inset: Edges { top, right, bottom, left }, bounds: a.border, port: None };
                    LayerMotion::Sticky { patch, viewport: a.viewport, at: scroll }
                }
                _ => LayerMotion::Scroll,
            };
            out.extend(stills.into_iter().map(|l| {
                let mut l = l;
                l.motion = motion;
                (i, Arc::new(l))
            }));
            let (w, h) = info.size_dev;
            // The window's pixels, placed at its corner's position on the frame.
            let layer = PageLayer::from_tile_rows(w, h, info.origin_dev, TILE_SIZE, motion, |c, r| match self.tile(TileKey { layer: i as u16, col: c, row: r }).map(|u| &u.data) {
                Some(TileData::Solid(p)) => TileRef::Solid(*p),
                Some(TileData::Pixels(b)) => TileRef::Pixels(b.as_slice()),
                _ => TileRef::Empty,
            });
            let layer = if info.offset_dev == (0, 0) { layer } else { layer.offset_by(info.offset_dev.0 as f32, info.offset_dev.1 as f32) };
            if !layer.is_empty() {
                out.push((i, Arc::new(layer)));
            }
        }
        out
    }

    /// The pixel at (`x`, `y`) of layer `layer`'s window, if the frame has it.
    #[cfg(test)]
    pub fn pixel(&self, layer: usize, x: u32, y: u32) -> Option<u32> {
        let info = self.tree.layers.get(layer)?;
        if x >= info.size_dev.0 || y >= info.size_dev.1 {
            return None;
        }
        let (px, py) = (info.origin_dev.0 as i64 + x as i64, info.origin_dev.1 as i64 + y as i64);
        let u = self.tile(TileKey { layer: layer as u16, col: px.div_euclid(TS as i64) as i32, row: py.div_euclid(TS as i64) as i32 })?;
        match &u.data {
            TileData::Solid(c) => Some(*c),
            TileData::Pixels(b) => b.as_slice().get(py.rem_euclid(TS as i64) as usize * TILE_SIZE as usize + px.rem_euclid(TS as i64) as usize).copied(),
            TileData::Unchanged => None,
        }
    }

    /// Layer `layer`'s window as one canvas (a frame sent the old way, a
    /// screenshot, a test). Tiles the frame lacks are `fill`.
    pub fn compose(&self, layer: usize, fill: u32) -> Pixels {
        let info = &self.tree.layers[layer];
        let (w, h) = info.size_dev;
        let mut c = Canvas::new(w, h);
        c.data.fill(fill);
        self.blit(layer, &mut c, 0, 0, (0, 0, w as i32, h as i32));
        Pixels::from_canvas(&mut c)
    }

    /// Device rows of the window `[0, size.1)` that hold a tile the frame
    /// lacks, inside the part `[top, bottom)`: how much of that band shows
    /// nothing yet.
    pub fn missing_rows(&self, layer: usize, top: i32, bottom: i32) -> i32 {
        let info = &self.tree.layers[layer];
        let y0 = info.origin_dev.1;
        let (top, bottom) = (top.max(0), bottom.min(info.size_dev.1 as i32));
        let mut rows: Vec<(i32, i32)> = Vec::new();
        for ((_, r), u) in self.layer_tiles(layer) {
            if u.is_some_and(|u| !matches!(u.data, TileData::Unchanged)) {
                continue;
            }
            let (a, b) = ((r * TS - y0).max(top), (r * TS + TS - y0).min(bottom));
            if a < b && !rows.contains(&(a, b)) {
                rows.push((a, b));
            }
        }
        rows.iter().map(|(a, b)| b - a).sum()
    }

    /// Device pixels of the rows `top..bottom` of `layer` that lie in tiles it has no pixels for.
    pub fn missing_area(&self, layer: usize, top: i32, bottom: i32) -> i64 {
        let info = &self.tree.layers[layer];
        let (x0, y0) = info.origin_dev;
        let (top, bottom, width) = (top.max(0), bottom.min(info.size_dev.1 as i32), info.size_dev.0 as i32);
        self.layer_tiles(layer)
            .filter(|(_, u)| !u.is_some_and(|u| !matches!(u.data, TileData::Unchanged)))
            .map(|((c, r), _)| {
                let rows = (r * TS + TS - y0).min(bottom) - (r * TS - y0).max(top);
                let cols = (c * TS + TS - x0).min(width) - (c * TS - x0).max(0);
                rows.max(0) as i64 * cols.max(0) as i64
            })
            .sum()
    }
}

/// Premultiplied source-over of one pixel (what `PageLayer` composites
/// with, bit for bit).
#[inline]
fn over(dst: &mut u32, src: u32) {
    let a = src >> 24;
    if a == 0 {
        return;
    }
    if a == 255 {
        *dst = src & 0xffffff;
        return;
    }
    let channel = |shift: u32| (((src >> shift) & 255) + (((*dst >> shift) & 255) * (255 - a) + 127) / 255).min(255);
    *dst = (channel(16) << 16) | (channel(8) << 8) | channel(0);
}

/// Is the tree something a frame may carry: layers numbered in order, in
/// range, with windows of sane size and position?
pub fn tree_valid(tree: &LayerTree) -> bool {
    if tree.layers.is_empty() || tree.layers.len() > MAX_LAYERS || !SCALES.contains(&tree.scale) {
        return false;
    }
    let filtered = tree.layers.iter().filter_map(|l| l.backdrop.as_ref()).fold(0u64, |n, b| n.saturating_add(b.pixels(tree.scale)));
    filtered <= MAX_LIVE_PIXELS && tree.layers.iter().enumerate().all(|(i, l)| {
        l.id as usize == i
            && (1..=16384).contains(&l.size_dev.0)
            && (1..=16384).contains(&l.size_dev.1)
            && l.origin_dev.0.unsigned_abs() <= (MAX_COORD * TS) as u32
            && l.origin_dev.1.unsigned_abs() <= (MAX_COORD * TS) as u32
            && l.offset_dev.0.unsigned_abs().max(l.offset_dev.1.unsigned_abs()) <= if matches!(l.kind, TileLayerKind::Detail { .. }) { MAX_DETAIL_OFFSET } else { MAX_OFFSET }
            && (l.kind == TileLayerKind::Sticky) == l.sticky.is_some()
            && l.sticky.as_ref().map_or(true, anchor_valid)
            && (i == 0) == (l.kind == TileLayerKind::Base)
            && (l.kind == TileLayerKind::Animated) == l.props.is_some()
            && match l.kind {
                TileLayerKind::Detail { scale, .. } => i + 1 == tree.layers.len() && detail_scale_valid(f32::from_bits(scale), tree.scale),
                _ => true,
            }
            && l.props.as_ref().map_or(true, LayerProps::valid)
            && l.backdrop.as_ref().map_or(true, |b| (l.kind == TileLayerKind::Fixed && l.origin_dev == (0, 0) || l.kind == TileLayerKind::Sticky) && b.valid(l.size_dev))
    })
}

/// May a frame of scale `frame` have a sharp picture of scale `scale`? (A
/// page is shown 1 to 10 times as large as it was painted.)
pub fn detail_scale_valid(scale: f32, frame: f32) -> bool {
    SCALES.contains(&scale) && (0.99..=10.1).contains(&(scale / frame))
}

/// Is a sticky anchor something a frame may carry (finite, bounded numbers,
/// a viewport with an area)?
pub fn anchor_valid(a: &StickyAnchor) -> bool {
    let ok = |v: f32| v.is_finite() && v.abs() <= 16_777_216.0;
    let rect = |r: &Rect| ok(r.x) && ok(r.y) && ok(r.w) && ok(r.h) && r.w >= 0.0 && r.h >= 0.0;
    rect(&a.border) && rect(&a.margin) && rect(&a.container)
        && ok(a.viewport.0) && ok(a.viewport.1) && a.viewport.0 > 0.0 && a.viewport.1 > 0.0
        && a.inset.iter().all(|v| v.map_or(true, ok))
}

/// Does `key` name a tile of the window of its layer?
pub fn key_in_window(tree: &LayerTree, key: TileKey) -> bool {
    let Some(l) = tree.layers.get(key.layer as usize) else { return false };
    let (c0, c1, r0, r1) = l.grid();
    key.col >= c0 && key.col <= c1 && key.row >= r0 && key.row <= r1
}

/// A tile rectangle (device px on the page).
pub fn tile_rect(key: TileKey) -> Rect {
    Rect::new((key.col * TS) as f32, (key.row * TS) as f32, TS as f32, TS as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn tile(fill: u32) -> TileBuf {
        TileBuf::owned(Arc::new(vec![fill; TILE_PIXELS])).unwrap()
    }

    fn tree(origin: (i32, i32), size: (u32, u32)) -> Arc<LayerTree> {
        Arc::new(LayerTree { layers: vec![LayerInfo { id: 0, kind: TileLayerKind::Base, origin_dev: origin, size_dev: size, offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None }], scale: 1.0, background: Color::WHITE })
    }

    fn full(tree: &Arc<LayerTree>, f: impl Fn(i32, i32) -> TileData) -> TiledFrame {
        let (c0, c1, r0, r1) = tree.layers[0].grid();
        let mut v = Vec::new();
        for r in r0..=r1 {
            for c in c0..=c1 {
                v.push(TileUpdate { key: TileKey { layer: 0, col: c, row: r }, gen: 1, data: f(c, r), patch: None });
            }
        }
        TiledFrame::new(tree.clone(), v)
    }

    /// A frame whose tile (c, r) shows version `ver(c, r)`: its pixels follow from both.
    fn versioned(tree: &Arc<LayerTree>, ver: &dyn Fn(i32, i32) -> u32) -> TiledFrame {
        let (c0, c1, r0, r1) = tree.layers[0].grid();
        let mut v = Vec::new();
        for r in r0..=r1 {
            for c in c0..=c1 {
                let seed = (c * 7919 + r * 104729) as u32 ^ ver(c, r).wrapping_mul(2654435761);
                let px: Vec<u32> = (0..TILE_PIXELS as u32).map(|i| (seed ^ i.wrapping_mul(40503)) & 0xff_ffff).collect();
                v.push(TileUpdate { key: TileKey { layer: 0, col: c, row: r }, gen: ver(c, r) as u64, data: TileData::Pixels(TileBuf::owned(Arc::new(px)).unwrap()), patch: None });
            }
        }
        TiledFrame::new(tree.clone(), v)
    }

    fn step(base: u64, gen: u64, rect: PatchRect) -> PatchStep {
        PatchStep { base, gen, rect }
    }

    #[test]
    fn patch_since_joins_the_steps_from_the_held_generation() {
        let chain = [step(5, 6, (0, 0, 10, 10)), step(6, 9, (20, 30, 40, 50))];
        assert_eq!(patch_since(&chain, 5, 9), Some((0, 0, 40, 50)));
        assert_eq!(patch_since(&chain, 6, 9), Some((20, 30, 40, 50)));
        // Not a generation the chain starts from, or not the one it ends at.
        assert_eq!(patch_since(&chain, 7, 9), None);
        assert_eq!(patch_since(&chain, 9, 9), None);
        assert_eq!(patch_since(&chain, 5, 8), None);
        // A gap, a backwards step and hostile rectangles make it unusable.
        assert_eq!(patch_since(&[step(5, 6, (0, 0, 1, 1)), step(7, 8, (0, 0, 1, 1))], 5, 8), None);
        assert_eq!(patch_since(&[step(5, 5, (0, 0, 1, 1))], 5, 5), None);
        assert_eq!(patch_since(&[step(5, 6, (0, 0, 257, 1))], 5, 6), None);
        assert_eq!(patch_since(&[step(5, 6, (3, 0, 3, 1))], 5, 6), None);
        assert_eq!(patch_since(&[step(5, 6, (9, 0, 3, 1))], 5, 6), None);
    }

    #[test]
    fn a_chain_grows_from_where_it_ended_and_restarts_otherwise() {
        let a = step(5, 6, (0, 0, 10, 10));
        let b = step(6, 7, (5, 5, 20, 20));
        let chain = patch_chain_join(&[a], 6, &[b]);
        assert_eq!(chain, vec![a, b]);
        // The receiver holds another generation than the chain ends at: only the new step is known.
        assert_eq!(patch_chain_join(&[a], 4, &[b]), vec![b]);
        assert_eq!(patch_chain_join(&[], 6, &[b]), vec![b]);
        assert_eq!(patch_chain_join(&[a], 6, &[step(8, 9, (0, 0, 1, 1))]), vec![step(8, 9, (0, 0, 1, 1))]);
        // Bounded.
        let mut c = vec![step(0, 1, (0, 0, 1, 1))];
        for g in 1..30u64 {
            c = patch_chain_join(&c, g, &[step(g, g + 1, (0, 0, 1, 1))]);
        }
        assert_eq!(c.len(), MAX_PATCH_STEPS);
        assert_eq!(c.last().unwrap().gen, 30);
        assert_eq!(patch_since(&c, 29, 30), Some((0, 0, 1, 1)));
        assert_eq!(patch_since(&c, 2, 30), None);
        // A longer chain (a tile patched several times before it was sent) joins from the step the receiver holds.
        let long = [step(1, 2, (0, 0, 4, 4)), step(2, 3, (8, 8, 9, 9)), step(3, 4, (1, 1, 2, 2))];
        assert!(patch_chain_valid(&long, 4));
        assert_eq!(patch_chain_join(&[step(0, 1, (0, 0, 1, 1))], 2, &long[1..]), long[1..].to_vec());
        assert_eq!(patch_chain_join(&[step(0, 1, (0, 0, 1, 1)), step(1, 2, (0, 0, 4, 4))], 2, &long[1..]), vec![step(0, 1, (0, 0, 1, 1)), step(1, 2, (0, 0, 4, 4)), long[1], long[2]]);
        // Validity: it must end at the generation, be whole and inside the tile.
        assert!(!patch_chain_valid(&long, 5));
        assert!(!patch_chain_valid(&[], 5));
        assert!(!patch_chain_valid(&[step(1, 2, (0, 0, 4, 4)), step(3, 4, (0, 0, 4, 4))], 4));
        assert!(!patch_chain_valid(&[step(1, 2, (0, 0, 4, 400))], 2));
        assert!(!patch_chain_valid(&[step(2, 2, (0, 0, 4, 4))], 2));
    }

    #[test]
    fn a_retained_page_follows_scrolls_and_changed_tiles_exactly() {
        let size = (600u32, 700u32);
        let mut prev: Option<TiledFrame> = None;
        // (origin, tiles whose version goes up)
        let steps: [((i32, i32), &[(i32, i32)]); 8] = [
            ((0, 0), &[]),
            ((0, 0), &[(1, 1)]),
            ((0, 120), &[(0, 2)]),
            ((0, 120), &[(2, 0), (0, 3)]),
            ((0, 40), &[]),
            ((0, 400), &[(1, 1)]),
            ((0, 1700), &[]),
            ((30, 1700), &[(1, 6)]),
        ];
        let mut bumped: std::collections::HashMap<(i32, i32), u32> = std::collections::HashMap::new();
        for (n, (origin, bump)) in steps.iter().enumerate() {
            for k in *bump {
                *bumped.entry(*k).or_insert(0) += 1;
            }
            let t = tree(*origin, size);
            let mut f = versioned(&t, &|c, r| 1 + bumped.get(&(c, r)).copied().unwrap_or(0));
            let changed: Vec<TileKey> = match &prev {
                Some(p) => f.updates.iter().filter(|u| p.tile(u.key).map_or(true, |o| o.gen != u.gen)).map(|u| u.key).collect(),
                None => f.updates.iter().map(|u| u.key).collect(),
            };
            f.retain_page(prev.as_mut(), &changed, false);
            let page = f.page.clone().expect("a full frame keeps its page");
            let want = f.compose(0, 0);
            assert!(page.data[..] == want.data[..], "step {n}: the kept page differs from the tiles");
            prev = Some(f);
        }
        // A frame lacking a tile keeps no page.
        let t = tree((0, 0), size);
        let mut f = versioned(&t, &|_, _| 1);
        f.updates.pop();
        f.retain_page(prev.as_mut(), &[], false);
        assert!(f.page.is_none());
    }

    #[test]
    fn grid_covers_the_window_and_blit_places_each_tile() {
        let t = tree((100, 200), (300, 300));
        assert_eq!(t.layers[0].grid(), (0, 1, 0, 1));
        let f = full(&t, |c, r| TileData::Solid((c * 10 + r + 1) as u32));
        assert!(f.valid());
        let px = f.compose(0, 0);
        // Window pixel (0,0) is page pixel (100,200): tile (0,0).
        assert_eq!(px.data[0], 1);
        // Page x 256 is window x 156; page y 256 is window y 56.
        assert_eq!(px.data[56 * 300 + 156], 12);
        assert_eq!(px.data[55 * 300 + 155], 1);
        assert_eq!(px.data[299 * 300 + 299], 12);
    }

    #[test]
    fn a_missing_tile_is_not_covered_and_leaves_the_destination() {
        let t = tree((0, 0), (512, 256));
        let mut f = full(&t, |_, _| TileData::Solid(7));
        f.updates.remove(1);
        assert!(!f.covers(0, (0, 0, 512, 256)));
        assert!(f.covers(0, (0, 0, 256, 256)));
        let mut c = Canvas::new(512, 256);
        c.data.fill(9);
        f.blit(0, &mut c, 0, 0, (0, 0, 512, 256));
        assert_eq!((c.data[0], c.data[300]), (7, 9));
        assert_eq!(f.missing_rows(0, 0, 256), 256);
    }

    #[test]
    fn blit_is_clipped_to_the_destination() {
        let t = tree((0, 0), (300, 300));
        let f = full(&t, |c, _| TileData::Solid(c as u32 + 1));
        let mut c = Canvas::new(50, 50);
        f.blit(0, &mut c, -20, -10, (0, 0, 300, 300));
        assert_eq!(c.data[0], 1);
        f.blit(0, &mut c, 40, 40, (0, 0, 300, 300));
        assert_eq!(c.data[49 * 50 + 49], 1);
    }

    #[test]
    fn hostile_frames_are_invalid() {
        let t = tree((0, 0), (300, 300));
        let good = full(&t, |_, _| TileData::Solid(1));
        assert!(good.valid());
        let mut dup = good.clone();
        dup.updates[1].key = dup.updates[0].key;
        assert!(!dup.valid());
        let mut outside = good.clone();
        outside.updates[0].key.col = 99;
        assert!(!outside.valid());
        let mut layer = good.clone();
        layer.updates[0].key.layer = 3;
        assert!(!layer.valid());
        let mut tree2 = (*t).clone();
        tree2.layers[0].size_dev = (0, 10);
        assert!(!TiledFrame { tree: Arc::new(tree2), updates: Vec::new(), page: None }.valid());
        let mut tree3 = (*t).clone();
        tree3.scale = f32::NAN;
        assert!(!TiledFrame { tree: Arc::new(tree3), updates: good.updates.clone(), page: None }.valid());
        assert!(TileBuf::owned(Arc::new(vec![0; 10])).is_none());
    }
}
