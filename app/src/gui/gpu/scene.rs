//! The compositing plan of one window frame: which textured or solid
//! rectangles of the page the GPU draws, in order, and when it must not
//! (the CPU composes the page area instead). Pure logic over the frame the
//! window is about to show; no GL, no `&App`, and the plan is `Send`.
//!
//! Positions come from [`Frame::placement`], [`Frame::painted_origin`],
//! [`Frame::tile_layer_origin`] and [`PageLayer::position`], the functions
//! [`Frame::present`] itself uses, and every clip repeats the integer
//! arithmetic of the CPU blits, so a software execution of a plan equals the
//! CPU composition pixel for pixel (the oracle tests in `exec.rs`).
//!
//! The decision "may the GPU draw this page" is an allow-list: anything the
//! caller does not vouch for through [`Clearances`] sends the frame to the
//! CPU, whose composed page area is then uploaded as the window texture.

use super::sprites;
use crate::gui::content::tiles::{tree_valid, PatchStep, TileData, TileLayerKind, TILE_PIXELS};
use crate::gui::content::{clip_ints, Frame, TileBuf, TileKey};
use crate::gui::magnify::{Magnify, Sharp};
use rabbithole_engine::gfx::{Color, Rect};
use rabbithole_engine::layout::paint::{LiveBackdrop, LiveBlur, PageLayer, TILE_SIZE};
use std::collections::HashSet;
use std::sync::Arc;

const TS: i32 = TILE_SIZE as i32;

/// Identifies a tab in the cache (its textures are dropped with it).
pub type TabId = u64;

/// Integer rectangle in device px.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl IRect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> IRect {
        IRect { x, y, w, h }
    }
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    pub fn intersect(&self, o: &IRect) -> IRect {
        let (x0, y0) = (self.x.max(o.x), self.y.max(o.y));
        let (x1, y1) = (self.right().min(o.right()), self.bottom().min(o.bottom()));
        IRect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
    }
    pub fn intersects(&self, o: &IRect) -> bool {
        !self.intersect(o).is_empty()
    }
    pub fn grow(&self, by: i32) -> IRect {
        IRect::new(self.x - by, self.y - by, self.w + 2 * by, self.h + 2 * by)
    }
    fn from_ints((x0, y0, x1, y1): (i32, i32, i32, i32)) -> IRect {
        IRect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
    }
}

/// What a quad shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TexKey {
    /// A 256 x 256 tile of a tab's frame.
    Tile { tab: TabId, key: TileKey },
    /// A cell (at most 256 x 256 px) of one raster band of a [`PageLayer`]:
    /// the layer is named by the address of its `Arc` (the cache holds a
    /// `Weak` so that the address cannot be reused while it is cached).
    Piece { layer: usize, band: u32, col: u16, row: u16 },
    /// A scrollbar part (see `sprites.rs`).
    Sprite(sprites::SpriteKey),
    /// A cell of an animated layer's ink (see [`InkBuf`]); `sig` names the
    /// tiles it was cut from.
    Ink { tab: TabId, layer: u16, sig: u64, col: u16, row: u16 },
}

/// Texels a cell of an animated layer's ink shows (the slice holds 256: one
/// more at each end than a pixel of a bilinear tap needs on its own).
pub const CELL: i32 = 254;

/// The ink of an animated layer as one buffer (what `TiledFrame::layer_ink`
/// returns), cut into cells on demand. Cell (`col`, `row`) holds the 256
/// texels from ink position (`col * 254 - 1`, `row * 254 - 1`) on, so that a
/// pixel whose bilinear taps start at texel `i` in [`col * 254 - 1`,
/// `col * 254 + 253`) finds both taps of each axis in it. Texels outside the
/// buffer are transparent.
pub struct InkBuf {
    pub px: Vec<u32>,
    pub size: (u32, u32),
    /// Page-grid device px of the buffer's top-left pixel.
    pub origin: (i32, i32),
}

impl InkBuf {
    pub fn cell_pixels(&self, col: i32, row: i32) -> Vec<u32> {
        let (sw, sh) = (self.size.0 as i32, self.size.1 as i32);
        let (x0, y0) = (col * CELL - 1, row * CELL - 1);
        let mut out = vec![0u32; 256 * 256];
        for ky in 0..256i32 {
            let y = y0 + ky;
            if y < 0 || y >= sh {
                continue;
            }
            let (a, b) = (x0.max(0), (x0 + 256).min(sw));
            if a >= b {
                continue;
            }
            let src = &self.px[(y * sw + a) as usize..(y * sw + b) as usize];
            out[(ky * 256 + (a - x0)) as usize..(ky * 256 + (b - x0)) as usize].copy_from_slice(src);
        }
        out
    }
}

/// Where a pixel of an animated quad finds its texels: the inverse of the
/// layer's map (as `animated::blend_with_props` computes it) and what places
/// the ink in the window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Xf {
    /// `[ia, ib, ic, id, ie, if]`: page grid -> rest position.
    pub inv: [f32; 6],
    /// Where the page grid's origin is in the window canvas.
    pub base: (i32, i32),
    /// Page-grid position of the ink buffer's top-left pixel.
    pub origin: (i32, i32),
    /// Ink position of the first texel of the cell.
    pub cell: (i32, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// One colour: `0x00RRGGBB` with [`Blend::Opaque`], premultiplied ARGB
    /// with [`Blend::Over`].
    Solid(u32),
    /// A texture slot of the cache (raw `u32` pixels as the rasterizer
    /// wrote them).
    Tex(TexKey),
    /// The window texture holds the chrome and the CPU-composed patches,
    /// or the entire page on a CPU frame. The quad reads the same window
    /// position.
    Window,
    /// What is drawn before it, blurred for box `n` of [`ScenePlan::backdrops`].
    Backdrop(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blend {
    /// Replace: the alpha of the source is ignored.
    Opaque,
    /// Premultiplied source-over.
    Over,
}

/// A rectangle drawn at whole device px, 1:1 (nearest sampling is exact).
/// `dest` is already clipped: it lies inside the target and the page area
/// (or, for [`Source::Window`], in the chrome or a patch), and `src` is the texel of the
/// texture (cell, tile, sprite) that its top-left pixel shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quad {
    pub source: Source,
    pub dest: IRect,
    pub src: (i32, i32),
    pub blend: Blend,
    /// Group opacity of a faded animated layer (1.0: none).
    pub opacity: f32,
    /// Resample the cell by this map (animated layers moved by more than whole
    /// pixels); `dest` is then the part of the window it may reach, and `src`
    /// is unused.
    pub xf: Option<Xf>,
}

/// Why the GPU does not draw the page area of a frame itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuReason {
    /// The tab shows no frame yet.
    NoFrame,
    /// The base layer is a canvas (flattened or untiled frame).
    CanvasFrame,
    InvalidTree,
    /// A cross-site frame is embedded and its pixels cannot be patched in
    /// (they cover too much of the page, or the caller did not vouch).
    Embeds,
    /// A video picture is composited into the page right now and the
    /// patch did not apply (it covers too much of the page).
    Video,
    /// The caller did not prove this overlay absent.
    Unproven(&'static str),
    /// The target size is unusable (zero, or a destroyed window's).
    Target,
    /// The texture cache could not hold what the page area shows.
    CacheFull,
}

impl CpuReason {
    /// A counter name.
    pub fn label(&self) -> &'static str {
        match self {
            CpuReason::NoFrame => "no-frame",
            CpuReason::CanvasFrame => "canvas-frame",
            CpuReason::InvalidTree => "invalid-tree",
            CpuReason::Embeds => "embeds",
            CpuReason::Video => "video",
            CpuReason::Unproven(n) => n,
            CpuReason::Target => "target",
            CpuReason::CacheFull => "cache-full",
        }
    }
}

/// What the caller knows is NOT painted into the page area by the CPU. Every
/// field defaults to false (unproven): the GPU draws only when all are true.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Clearances {
    /// No live cross-site child frame in the tab.
    pub no_embeds: bool,
    /// No embedded-frame placeholder panels or select popups.
    pub no_placeholders: bool,
    pub no_isolation_notice: bool,
    pub no_button_press: bool,
    /// No hang or crash notice bar.
    pub no_notice_bars: bool,
    pub no_toasts: bool,
    /// No menu, dropdown, context menu or suggestion list.
    pub no_popups: bool,
    /// No stats, perf or status overlay over the page.
    pub no_debug_overlays: bool,
}

impl Clearances {
    /// Everything proven absent (tests).
    pub fn all() -> Clearances {
        Clearances { no_embeds: true, no_placeholders: true, no_isolation_notice: true, no_button_press: true, no_notice_bars: true, no_toasts: true, no_popups: true, no_debug_overlays: true }
    }

    /// The first overlay the caller did not vouch for.
    pub fn first_unproven(&self) -> Option<CpuReason> {
        if !self.no_embeds {
            return Some(CpuReason::Embeds);
        }
        let list: [(bool, &'static str); 7] = [
            (self.no_placeholders, "placeholders"),
            (self.no_isolation_notice, "isolation-notice"),
            (self.no_button_press, "button-press"),
            (self.no_notice_bars, "notice-bars"),
            (self.no_toasts, "toasts"),
            (self.no_popups, "popups"),
            (self.no_debug_overlays, "debug-overlays"),
        ];
        list.into_iter().find(|(ok, _)| !ok).map(|(_, n)| CpuReason::Unproven(n))
    }
}

/// What the plan needs to know about the frame, apart from its tiles.
#[derive(Debug, Clone, Copy)]
pub struct Facts {
    pub has_frame: bool,
    pub tiled: bool,
    pub tree_ok: bool,
    /// The tree has an animated layer without usable properties.
    pub animated: bool,
    /// `frame.video` is non-empty and `Frame::present` would composite it
    /// (the scroll and the zoom are the ones the frame was painted for), or a
    /// box of the frame filters what is shown below it.
    pub video_now: bool,
}

/// Decide whether the CPU must compose the page area (`None`: the GPU may).
pub fn cpu_reason(f: &Facts, clear: &Clearances) -> Option<CpuReason> {
    if !f.has_frame {
        return Some(CpuReason::NoFrame);
    }
    if !f.tiled {
        return Some(CpuReason::CanvasFrame);
    }
    if !f.tree_ok {
        return Some(CpuReason::InvalidTree);
    }
    if f.animated {
        return Some(CpuReason::Unproven("animated-layers"));
    }
    if !clear.no_embeds {
        return Some(CpuReason::Embeds);
    }
    if f.video_now {
        return Some(CpuReason::Video);
    }
    clear.first_unproven()
}

/// The scrollbar thumb to draw over the page (the one overlay the GPU draws).
#[derive(Debug, Clone, Copy)]
pub struct ThumbSpec {
    /// `PageScrollbar::thumb`, device px.
    pub rect: Rect,
    pub color: Color,
}

#[derive(Debug, Clone, Copy)]
pub struct SceneConfig {
    /// Tiles within this many px of the page area are kept resident (and
    /// uploaded) before they scroll in, while the upload budget allows.
    pub prefetch_px: i32,
}

impl Default for SceneConfig {
    fn default() -> Self {
        SceneConfig { prefetch_px: TS }
    }
}

pub struct SceneInput<'a> {
    pub frame: Option<&'a Frame>,
    pub scroll: (f32, f32),
    pub scale: f32,
    /// The page area (`Chrome::page_area`), device px.
    pub area: Rect,
    /// The window canvas (content rect) size.
    pub target: (u32, u32),
    pub tab: TabId,
    pub clear: Clearances,
    pub thumb: Option<ThumbSpec>,
    pub patch: PatchInfo<'a>,
    /// The page is zoomed (pinch zoom), with the sharp tiles there are.
    pub zoom: Option<(Magnify, Option<Sharp<'a>>)>,
}

/// Rectangles of the page area the CPU composes while the GPU draws the
/// rest (see `patch.rs`); they are drawn from the window texture, over the
/// page. The default patches nothing and vouches for nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct PatchInfo<'a> {
    /// Whole device px inside the page area, merged (the caller composed
    /// them in the window canvas).
    pub rects: &'a [IRect],
    /// The rectangles include every place a video picture is composited.
    pub video_patched: bool,
}

/// A tile the frame shows, with the pixels to upload when the cache lacks
/// this version of it.
#[derive(Clone)]
pub struct NeededTile {
    pub key: TileKey,
    pub gen: u64,
    pub buf: TileBuf,
    /// Seen in the page area (else only a prefetch).
    pub visible: bool,
    /// The patches in place that led to `gen` (see `TileUpdate::patch`): a
    /// texture of an earlier generation needs only the changed part.
    pub patch: Option<Arc<[PatchStep]>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NeededPiece {
    /// Index into [`Needed::layers`].
    pub layer: usize,
    pub band: u32,
    pub col: u16,
    pub row: u16,
    /// Size of the cell (up to 256 x 256).
    pub w: u16,
    pub h: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NeededCell {
    /// Index into [`Needed::inks`].
    pub ink: usize,
    pub key: TexKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NeededSprite {
    pub key: sprites::SpriteKey,
}

/// The textures a plan draws from.
#[derive(Default, Clone)]
pub struct Needed {
    pub tab: TabId,
    pub tiles: Vec<NeededTile>,
    pub layers: Vec<Arc<PageLayer>>,
    pub pieces: Vec<NeededPiece>,
    pub sprites: Vec<NeededSprite>,
    pub inks: Vec<Arc<InkBuf>>,
    pub cells: Vec<NeededCell>,
}

impl Needed {
    /// Textures the frame being drawn needs resident at once.
    pub fn pinned(&self) -> usize {
        self.tiles.iter().filter(|t| t.visible).count() + self.pieces.len() + self.sprites.len() + self.cells.len()
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PlanStats {
    pub quads: u32,
    pub tile_quads: u32,
    pub solid_quads: u32,
    pub piece_quads: u32,
    /// Tiles the frame lists without pixels (they show the background).
    pub absent: u32,
    /// Rectangles the CPU composed (cross-site children, video) drawn from
    /// the window texture over the page.
    pub patch_quads: u32,
}

/// A box that shows what is below it filtered (see [`Source::Backdrop`]).
#[derive(Clone)]
pub struct PlanBackdrop {
    /// The part of it in the page area: what the blur reads.
    pub dest: IRect,
    pub blur: LiveBlur,
    /// The box, where its layer's corner lies and the scale, for the CPU.
    pub live: Arc<LiveBackdrop>,
    pub at: (i32, i32),
    pub scale: f32,
}

#[derive(Clone)]
pub struct ScenePlan {
    pub target: (u32, u32),
    /// The page area in whole device px: what `Frame::present` writes.
    pub area: IRect,
    /// In paint order. When `cpu` is set: one opaque window quad.
    pub quads: Vec<Quad>,
    pub needed: Needed,
    pub backdrops: Vec<PlanBackdrop>,
    /// `Some`: the CPU composes the page area (it must run `Frame::present`
    /// into the window canvas) and the window texture shows it.
    pub cpu: Option<CpuReason>,
    pub stats: PlanStats,
    /// `Some`: `quads` draw the unmagnified page into a texture, and the
    /// window shows this.
    pub zoom: Option<ZoomPlan>,
}

/// How the window shows a zoomed page.
#[derive(Clone)]
pub struct ZoomPlan {
    pub magnify: Magnify,
    /// Drawn after the magnified page: the chrome, the sharp tiles, the thumb.
    pub quads: Vec<Quad>,
}

/// The plan that shows the window texture as it is: the CPU composed the
/// page area into it (and `area` is where, as the plan reports it).
pub fn cpu_plan(target: (u32, u32), area: IRect, reason: CpuReason) -> ScenePlan {
    ScenePlan::cpu(target, area, reason)
}

impl ScenePlan {
    fn cpu(target: (u32, u32), area: IRect, reason: CpuReason) -> ScenePlan {
        let full = IRect::new(0, 0, target.0 as i32, target.1 as i32);
        let quads = if full.is_empty() { Vec::new() } else { vec![window_quad(full)] };
        ScenePlan { target, area, quads, needed: Needed::default(), backdrops: Vec::new(), cpu: Some(reason), stats: PlanStats::default(), zoom: None }
    }

    /// The quads that read the window texture.
    pub fn window_quads(&self) -> impl Iterator<Item = &Quad> + Clone {
        self.quads.iter().chain(self.zoom.iter().flat_map(|z| &z.quads)).filter(|q| q.source == Source::Window)
    }
}

fn window_quad(dest: IRect) -> Quad {
    Quad { source: Source::Window, dest, src: (dest.x, dest.y), blend: Blend::Opaque, opacity: 1.0, xf: None }
}

// The UI builds plans for one window at a time. This scratch cache can
// retain layer pixels even after the last page and GPU texture are gone.
type InkEntry = (TabId, u16, u64, Option<Arc<InkBuf>>);
static INK: std::sync::Mutex<Vec<InkEntry>> = std::sync::Mutex::new(Vec::new());

#[cfg(any(test, target_os = "android"))]
pub(in crate::gui) fn clear_window_ink() {
    INK.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
#[test]
fn switching_profiles_releases_cached_animation_pixels() {
    let ink = Arc::new(InkBuf { px: vec![42], size: (1, 1), origin: (0, 0) });
    let pixels = Arc::downgrade(&ink);
    INK.lock().unwrap().push((u64::MAX, 0, 7, Some(ink)));
    clear_window_ink();
    assert!(pixels.upgrade().is_none());
}

/// The ink buffer of an animated layer and a signature of the tiles it was
/// made from, kept while the same tiles are shown (assembling it copies the
/// layer's tiles).
fn ink_of(tab: TabId, t: &crate::gui::content::TiledFrame, layer: usize) -> Option<(Arc<InkBuf>, u64)> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let info = &t.tree.layers[layer];
    (info.origin_dev, info.size_dev).hash(&mut h);
    let start = t.updates.partition_point(|u| (u.key.layer as usize) < layer);
    for u in t.updates[start..].iter().take_while(|u| u.key.layer as usize == layer) {
        (u.key.col, u.key.row, u.gen).hash(&mut h);
        match &u.data {
            TileData::Pixels(b) => (1u8, b.as_slice().as_ptr() as usize).hash(&mut h),
            TileData::Solid(p) => (2u8, *p).hash(&mut h),
            TileData::Unchanged => 3u8.hash(&mut h),
        }
    }
    let sig = h.finish();
    let mut memo = INK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(m) = memo.iter().find(|m| m.0 == tab && m.1 == layer as u16 && m.2 == sig) {
        return m.3.clone().map(|i| (i, sig));
    }
    let ink = t.layer_ink(layer).map(|(px, size, origin)| Arc::new(InkBuf { px, size, origin }));
    if memo.len() >= 8 {
        memo.remove(0);
    }
    memo.push((tab, layer as u16, sig, ink.clone()));
    ink.map(|i| (i, sig))
}

/// Largest window edge the GPU path accepts (a destroyed Android window
/// reports a negative error code as its size).
pub const MAX_TARGET_EDGE: u32 = 32768;

/// Collects the quads of one plan.
struct Builder {
    tab: TabId,
    area: IRect,
    prefetch: IRect,
    quads: Vec<Quad>,
    needed: Needed,
    stats: PlanStats,
    seen_tiles: HashSet<TileKey>,
    seen_pieces: HashSet<(usize, u32, u16, u16)>,
    seen_sprites: HashSet<sprites::SpriteKey>,
    seen_cells: HashSet<TexKey>,
    backdrops: Vec<PlanBackdrop>,
}

impl Builder {
    /// `dest` (whole px) shows `src` of the texture at its top-left corner;
    /// keep the part inside `clip`.
    fn push(&mut self, source: Source, dest: IRect, src: (i32, i32), clip: IRect, blend: Blend) -> bool {
        let r = dest.intersect(&clip);
        if r.is_empty() {
            return false;
        }
        let src = (src.0 + r.x - dest.x, src.1 + r.y - dest.y);
        self.quads.push(Quad { source, dest: r, src, blend, opacity: 1.0, xf: None });
        self.stats.quads += 1;
        true
    }

    /// The tiles of layer `layer` of the frame, the window's corner at
    /// (`x`, `y`): the base replaces what is below (`Blend::Opaque`), the
    /// others composite.
    fn tiles(&mut self, frame: &Frame, layer: usize, (x, y): (i32, i32), blend: Blend) {
        let Some(t) = frame.tiles.as_ref() else { return };
        let info = &t.tree.layers[layer];
        let (x0, y0) = info.origin_dev;
        // The part of the window that shows: inside the page area and the
        // window (as `TiledFrame::blit` and `blend` clip).
        let window = IRect::new(x, y, info.size_dev.0 as i32, info.size_dev.1 as i32);
        let clip = window.intersect(&self.area);
        let near = window.intersect(&self.prefetch);
        // Sorted by (layer, row, col): the layer's tiles are contiguous.
        let start = t.updates.partition_point(|u| (u.key.layer as usize) < layer);
        for u in t.updates[start..].iter().take_while(|u| u.key.layer as usize == layer) {
            let rect = IRect::new(x + u.key.col * TS - x0, y + u.key.row * TS - y0, TS, TS);
            let visible = rect.intersects(&clip);
            match &u.data {
                TileData::Solid(p) => {
                    if !visible {
                        continue;
                    }
                    // A layer's colour is premultiplied ARGB: nothing to draw
                    // for alpha 0. The base's is a plain colour.
                    if blend == Blend::Over && p >> 24 == 0 {
                        continue;
                    }
                    let c = if blend == Blend::Opaque { p & 0xff_ffff } else { *p };
                    if self.push(Source::Solid(c), rect, (0, 0), clip, blend) {
                        self.stats.solid_quads += 1;
                    }
                }
                TileData::Pixels(buf) if buf.as_slice().len() == TILE_PIXELS => {
                    let wanted = visible || (layer == 0 && rect.intersects(&near));
                    if !wanted {
                        continue;
                    }
                    let key = TexKey::Tile { tab: self.tab, key: u.key };
                    if visible && self.push(Source::Tex(key), rect, (0, 0), clip, blend) {
                        self.stats.tile_quads += 1;
                    }
                    if self.seen_tiles.insert(u.key) {
                        self.needed.tiles.push(NeededTile { key: u.key, gen: u.gen, buf: buf.clone(), visible, patch: u.patch.clone() });
                    } else if visible {
                        if let Some(n) = self.needed.tiles.iter_mut().find(|n| n.key == u.key) {
                            n.visible = true;
                        }
                    }
                }
                // Without pixels: the frame shows nothing there.
                _ => {
                    if visible && layer == 0 {
                        self.stats.absent += 1;
                    }
                }
            }
        }
    }

    /// What is below the box, filtered, where the box shows it.
    fn backdrop(&mut self, live: &Arc<LiveBackdrop>, at: (i32, i32), blur: LiveBlur, scale: f32) {
        let whole = whole_px(live.rect(at));
        let dest = whole.intersect(&self.area);
        if dest.is_empty() {
            return;
        }
        let source = Source::Backdrop(self.backdrops.len() as u16);
        for &(x, y, w, h, c) in &blur.cover {
            let r = IRect::new(whole.x + x as i32, whole.y + y as i32, w as i32, h as i32);
            let first = self.quads.len();
            if self.push(source, r, (r.x, r.y), dest, if c == 255 { Blend::Opaque } else { Blend::Over }) {
                self.quads[first].opacity = c as f32 / 255.0;
            }
        }
        self.backdrops.push(PlanBackdrop { dest, blur, live: live.clone(), at, scale });
    }

    /// One `PageLayer` placed with its corner at `at`, clipped like
    /// `PageLayer::paint` (which truncates, it does not round).
    fn page_layer(&mut self, layer: &Arc<PageLayer>, area: Rect, at: (f32, f32), target: (u32, u32)) {
        let win = Rect::new(0.0, 0.0, target.0 as f32, target.1 as f32);
        for band in layer.solid_bands() {
            let (top, rows, width, color) = band.parts();
            let rect = Rect::new(at.0, at.1 + top as f32, width as f32, rows as f32);
            let clip = rect.intersect(&area).intersect(&win);
            if clip.is_empty() {
                continue;
            }
            let (left, right) = (clip.x as usize, (clip.right() as usize).min(target.0 as usize));
            if left >= right {
                continue;
            }
            let (y0, y1) = (clip.y as usize, (clip.bottom() as usize).min(target.1 as usize));
            if y1 <= y0 {
                continue;
            }
            let dest = IRect::new(left as i32, y0 as i32, (right - left) as i32, (y1 - y0) as i32);
            if self.push(Source::Solid(color), dest, (0, 0), IRect::new(0, 0, target.0 as i32, target.1 as i32), Blend::Over) {
                self.stats.solid_quads += 1;
            }
        }
        let mut layer_index: Option<usize> = None;
        for (bi, (bounds, band)) in layer.band_list().iter().enumerate() {
            let (width, pixels) = band.parts();
            let rows = pixels.len() / width.max(1);
            let dest = bounds.translate(at.0, at.1);
            let band_rect = Rect::new(dest.x, dest.y, width as f32, rows as f32);
            let clip = dest.intersect(&area).intersect(&band_rect).intersect(&win);
            if clip.is_empty() {
                continue;
            }
            let x0 = clip.x as usize;
            let n = (clip.right() as usize).saturating_sub(x0);
            let (y0, y1) = (clip.y as usize, clip.bottom() as usize);
            if n == 0 || y1 <= y0 {
                continue;
            }
            // The band pixels that land there (as `RasterForeground::paint`
            // indexes them).
            let (sx, sy) = (x0 as i32 - dest.x as i32, y0 as i32 - dest.y as i32);
            let local = IRect::new(sx, sy, n as i32, (y1 - y0) as i32).intersect(&IRect::new(0, 0, width as i32, rows as i32));
            if local.is_empty() {
                continue;
            }
            let origin = (x0 as i32 + (local.x - sx), y0 as i32 + (local.y - sy));
            let li = *layer_index.get_or_insert_with(|| {
                self.needed.layers.push(layer.clone());
                self.needed.layers.len() - 1
            });
            let addr = Arc::as_ptr(layer) as usize;
            for pr in (local.y / TS)..=((local.bottom() - 1) / TS) {
                for pc in (local.x / TS)..=((local.right() - 1) / TS) {
                    let cell = IRect::new(pc * TS, pr * TS, (width as i32 - pc * TS).min(TS), (rows as i32 - pr * TS).min(TS));
                    let part = local.intersect(&cell);
                    if part.is_empty() {
                        continue;
                    }
                    let dest = IRect::new(origin.0 + part.x - local.x, origin.1 + part.y - local.y, part.w, part.h);
                    let key = TexKey::Piece { layer: addr, band: bi as u32, col: pc as u16, row: pr as u16 };
                    let all = IRect::new(0, 0, target.0 as i32, target.1 as i32);
                    if self.push(Source::Tex(key), dest, (part.x - cell.x, part.y - cell.y), all, Blend::Over) {
                        self.stats.piece_quads += 1;
                    }
                    if self.seen_pieces.insert((addr, bi as u32, pc as u16, pr as u16)) {
                        self.needed.pieces.push(NeededPiece { layer: li, band: bi as u32, col: pc as u16, row: pr as u16, w: cell.w as u16, h: cell.h as u16 });
                    }
                }
            }
        }
    }

    /// An animated layer: its ink as cells, drawn copied (a whole-pixel move)
    /// or resampled (any other), faded by its opacity.
    fn animated(&mut self, tab: TabId, t: &crate::gui::content::TiledFrame, layer: usize, grid: (i32, i32), p: &crate::gui::content::tiles::LayerProps) {
        use crate::gui::content::animated::{fade_of, whole_translation};
        let op = fade_of(p);
        if op == 0 || !p.valid() {
            return;
        }
        let Some((ink, sig)) = ink_of(tab, t, layer) else { return };
        let (sw, sh) = (ink.size.0 as i32, ink.size.1 as i32);
        let opacity = op as f32 / 255.0;
        let mut used = false;
        let mut cell_key = |s: &mut Builder, c: i32, r: i32| {
            let key = TexKey::Ink { tab, layer: layer as u16, sig, col: c as u16, row: r as u16 };
            if s.seen_cells.insert(key) {
                if !used {
                    used = true;
                    s.needed.inks.push(ink.clone());
                }
                s.needed.cells.push(NeededCell { ink: s.needed.inks.len() - 1, key });
            }
            key
        };
        let clip = self.area;
        if let Some((tx, ty)) = whole_translation(p) {
            let (dx, dy) = (ink.origin.0 + grid.0 + tx, ink.origin.1 + grid.1 + ty);
            for r in 0..(sh + CELL - 1) / CELL {
                for c in 0..(sw + CELL - 1) / CELL {
                    let cell = IRect::new(dx + c * CELL, dy + r * CELL, CELL.min(sw - c * CELL), CELL.min(sh - r * CELL));
                    let vis = cell.intersect(&clip);
                    if vis.is_empty() {
                        continue;
                    }
                    let key = cell_key(self, c, r);
                    // Texel 1 of the cell is ink column `c * CELL`.
                    self.quads.push(Quad { source: Source::Tex(key), dest: vis, src: (1 + vis.x - cell.x, 1 + vis.y - cell.y), blend: Blend::Over, opacity, xf: None });
                    self.stats.quads += 1;
                    self.stats.piece_quads += 1;
                }
            }
            return;
        }
        let [a, bb, c, d, e, f] = p.transform;
        let det = a * d - bb * c;
        if det.abs() < 1e-12 {
            return;
        }
        let (ia, ib, ic, id) = (d / det, -bb / det, -c / det, a / det);
        let (ie, iff) = (-(ia * e + ic * f), -(ib * e + id * f));
        let inv = [ia, ib, ic, id, ie, iff];
        // Cells whose first tap lies in [col * CELL - 1, col * CELL + 253).
        for r in 0..=(sh / CELL) {
            for col in 0..=(sw / CELL) {
                let (u0, v0) = ((col * CELL - 1) as f32 + 0.5, (r * CELL - 1) as f32 + 0.5);
                let corners = [(0.0, 0.0), (CELL as f32, 0.0), (0.0, CELL as f32), (CELL as f32, CELL as f32)].map(|(x, y)| {
                    let (gx, gy) = (ink.origin.0 as f32 + u0 + x, ink.origin.1 as f32 + v0 + y);
                    (a * gx + c * gy + e + grid.0 as f32, bb * gx + d * gy + f + grid.1 as f32)
                });
                let lo = |k: usize| corners.iter().map(|p| if k == 0 { p.0 } else { p.1 }).fold(f32::INFINITY, f32::min);
                let hi = |k: usize| corners.iter().map(|p| if k == 0 { p.0 } else { p.1 }).fold(f32::NEG_INFINITY, f32::max);
                let (x0, y0) = (lo(0).floor() as i64 - 1, lo(1).floor() as i64 - 1);
                let (x1, y1) = (hi(0).ceil() as i64 + 1, hi(1).ceil() as i64 + 1);
                let bound = IRect::new(x0.clamp(-1 << 20, 1 << 20) as i32, y0.clamp(-1 << 20, 1 << 20) as i32, (x1 - x0).clamp(0, 1 << 21) as i32, (y1 - y0).clamp(0, 1 << 21) as i32);
                let dest = bound.intersect(&clip);
                if dest.is_empty() {
                    continue;
                }
                let key = cell_key(self, col, r);
                let xf = Xf { inv, base: grid, origin: ink.origin, cell: (col * CELL - 1, r * CELL - 1) };
                self.quads.push(Quad { source: Source::Tex(key), dest, src: (0, 0), blend: Blend::Over, opacity, xf: Some(xf) });
                self.stats.quads += 1;
                self.stats.piece_quads += 1;
            }
        }
    }

    /// The sharp tiles of a zoomed page, in window px.
    fn sharp(&mut self, s: &Sharp) {
        for p in &s.pieces {
            let (source, tile) = match &p.tile.data {
                TileData::Solid(c) => (Source::Solid(c & 0xff_ffff), false),
                TileData::Pixels(b) if b.as_slice().len() == TILE_PIXELS => {
                    if self.seen_tiles.insert(p.tile.key) {
                        self.needed.tiles.push(NeededTile { key: p.tile.key, gen: p.tile.gen, buf: b.clone(), visible: true, patch: None });
                    }
                    (Source::Tex(TexKey::Tile { tab: self.tab, key: p.tile.key }), true)
                }
                _ => continue,
            };
            let xf = (tile && s.k != 1.0).then(|| {
                // From the tile's (rounded) corner in the window to its px.
                let i = 1.0 / s.k;
                let off = |v: i32, at: f32, whole: i32| (whole as f32 - at) * i - v as f32;
                let (x, y) = p.page;
                Xf { inv: [i, 0.0, 0.0, i, off(x, s.at.0, p.whole.x), off(y, s.at.1, p.whole.y)], base: (p.whole.x, p.whole.y), origin: (0, 0), cell: (0, 0) }
            });
            self.quads.push(Quad { source, dest: p.part, src: (p.part.x - p.whole.x, p.part.y - p.whole.y), blend: Blend::Opaque, opacity: 1.0, xf });
            self.stats.quads += 1;
            if tile {
                self.stats.tile_quads += 1;
            } else {
                self.stats.solid_quads += 1;
            }
        }
    }

    fn sprite(&mut self, key: sprites::SpriteKey, dest: IRect) {
        let all = self.area;
        if self.push(Source::Tex(TexKey::Sprite(key)), dest, (0, 0), all, Blend::Over) && self.seen_sprites.insert(key) {
            self.needed.sprites.push(NeededSprite { key });
        }
    }

    /// The scrollbar thumb, snapped to whole px (the CPU path paints it
    /// anti-aliased at a fractional position: a sub-pixel difference of an
    /// overlay, the one place the GPU path is not bit-identical).
    fn thumb(&mut self, spec: &ThumbSpec) {
        let r = spec.rect;
        let rect = IRect::new(r.x.round() as i32, r.y.round() as i32, r.w.round() as i32, r.h.round() as i32);
        if rect.w <= 0 || rect.h <= 0 || spec.color.a == 0 || rect.w > 256 || !rect.intersects(&self.area) {
            return;
        }
        let cap = (rect.w + 1) / 2;
        if rect.h <= 2 * cap {
            self.sprite(sprites::SpriteKey::new(rect.w, rect.h, spec.color, sprites::Part::Whole), rect);
            return;
        }
        let (w, color) = (rect.w, spec.color);
        let top = IRect::new(rect.x, rect.y, w, cap);
        let bottom = IRect::new(rect.x, rect.bottom() - cap, w, cap);
        let middle = IRect::new(rect.x, rect.y + cap, w, rect.h - 2 * cap);
        self.sprite(sprites::SpriteKey::new(w, 2 * cap, color, sprites::Part::Top), top);
        let fill = sprites::straight_colour(w, color);
        let area = self.area;
        if self.push(Source::Solid(fill), middle, (0, 0), area, Blend::Over) {
            self.stats.solid_quads += 1;
        }
        self.sprite(sprites::SpriteKey::new(w, 2 * cap, color, sprites::Part::Bottom), bottom);
    }
}

fn whole_px(r: Rect) -> IRect {
    IRect::new(r.x as i32, r.y as i32, r.w as i32, r.h as i32)
}

/// The blur the GPU makes of what is below a box shown in `r` of a page area; `None`: the CPU does.
pub fn gpu_blur(live: &LiveBackdrop, r: Rect, area: Rect, scale: f32) -> Option<LiveBlur> {
    let seen = r.intersect(&area);
    if !super::blur::enabled() || seen.is_empty() {
        return None;
    }
    live.gpu_blur((seen.w.min(seen.h) as u32).max(1), scale)
}

/// Plan the window frame. Never fails: a frame the GPU may not draw comes
/// back as a CPU plan (`cpu` set).
pub fn plan(inp: &SceneInput, cfg: &SceneConfig) -> ScenePlan {
    let (w, h) = inp.target;
    let none = IRect::new(0, 0, 0, 0);
    if w == 0 || h == 0 || w > MAX_TARGET_EDGE || h > MAX_TARGET_EDGE {
        return ScenePlan::cpu(inp.target, none, CpuReason::Target);
    }
    let Some(ints) = clip_ints(w, h, inp.area) else {
        return ScenePlan::cpu(inp.target, none, CpuReason::Target);
    };
    let area = IRect::from_ints(ints);
    let frame = inp.frame;
    let tiles = frame.and_then(|f| f.tiles.as_ref());
    let facts = Facts {
        has_frame: frame.is_some(),
        tiled: tiles.is_some(),
        tree_ok: tiles.is_some_and(|t| tree_valid(&t.tree)),
        animated: tiles.is_some_and(|t| t.tree.layers.iter().any(|l| l.kind == TileLayerKind::Animated && !l.props.is_some_and(|p| p.valid()))),
        video_now: !inp.patch.video_patched && frame.is_some_and(|f| !f.video.is_empty() && inp.scroll == f.scroll && inp.scale == f.scale || f.cpu_backdrop_rects(inp.area, inp.scroll, inp.scale).iter().any(|r| !r.is_empty())),
    };
    if let Some(reason) = cpu_reason(&facts, &inp.clear) {
        return ScenePlan::cpu(inp.target, area, reason);
    }
    let (Some(frame), Some(t)) = (frame, tiles) else { unreachable!("cpu_reason checked the frame") };
    // Zoomed: only what is on screen of the layout viewport is needed.
    // (A box that filters what is below it reads all of that.)
    let page_area = inp.zoom.as_ref().map_or(area, |(m, _)| {
        let v = m.visible().intersect(&area);
        let r = frame.with_backdrops(inp.area, (0, 0), Rect::new(v.x as f32, v.y as f32, v.w as f32, v.h as f32), inp.scroll, inp.scale);
        let (x, y) = (r.x.floor() as i32, r.y.floor() as i32);
        IRect::new(x, y, r.right().ceil() as i32 - x, r.bottom().ceil() as i32 - y).intersect(&area)
    });
    let mut b = Builder {
        tab: inp.tab,
        area: page_area,
        prefetch: page_area.grow(cfg.prefetch_px.max(0)),
        quads: Vec::new(),
        needed: Needed { tab: inp.tab, ..Needed::default() },
        stats: PlanStats::default(),
        seen_tiles: HashSet::new(),
        seen_pieces: HashSet::new(),
        seen_sprites: HashSet::new(),
        seen_cells: HashSet::new(),
        backdrops: Vec::new(),
    };
    let target_rect = IRect::new(0, 0, w as i32, h as i32);
    // What the CPU painted outside the page area: chrome.
    for strip in [
        IRect::new(0, 0, w as i32, area.y),
        IRect::new(0, area.bottom(), w as i32, h as i32 - area.bottom()),
        IRect::new(0, area.y, area.x, area.h),
        IRect::new(area.right(), area.y, w as i32 - area.right(), area.h),
    ] {
        let s = strip.intersect(&target_rect);
        if !s.is_empty() {
            b.quads.push(window_quad(s));
            b.stats.quads += 1;
        }
    }
    let chrome = if inp.zoom.is_some() { std::mem::take(&mut b.quads) } else { Vec::new() };
    // The page background where the frame has no pixels.
    let covers = frame.covers_area(w, h, inp.area, inp.scroll, inp.scale);
    if !covers {
        let bg = if frame.background.a > 0 { Color { a: 255, ..frame.background } } else { Color::WHITE };
        b.push(Source::Solid(bg.to_u32()), page_area, (0, 0), page_area, Blend::Opaque);
        b.stats.solid_quads += 1;
    }
    let (s, fx, fy) = frame.placement(inp.area, inp.scroll, inp.scale);
    let base = (fx as i32, fy as i32);
    b.tiles(frame, 0, base, Blend::Opaque);
    let painted = frame.painted_origin(inp.area, s);
    for (i, info) in t.tree.layers.iter().enumerate().skip(1) {
        if info.kind == TileLayerKind::Base || info.kind.is_detail() {
            continue;
        }
        if info.kind == TileLayerKind::Animated {
            // On the page grid: the grid's origin lies where the base's window corner does, less that corner's grid position.
            let o = t.tree.layers[0].origin_dev;
            let grid = (base.0 - o.0 + info.offset_dev.0, base.1 - o.1 + info.offset_dev.1);
            if let Some(p) = &info.props {
                b.animated(inp.tab, t, i, grid, p);
            }
            continue;
        }
        let at = frame.tile_layer_origin(info, inp.area, base, painted, inp.scroll, s);
        if let Some(live) = &info.backdrop {
            // (One the CPU composes is drawn over it all, from the window texture.)
            let r = live.rect(at);
            let px = whole_px(r).intersect(&area);
            let patched = inp.patch.rects.iter().any(|p| p.intersect(&px) == px);
            if let Some(blur) = gpu_blur(live, r, inp.area, s).filter(|_| !patched) {
                b.backdrop(live, at, blur, s);
            }
        }
        b.tiles(frame, i, at, Blend::Over);
    }
    let (canvas, painted) = ((base.0 as f32, base.1 as f32), (painted.0 as f32, painted.1 as f32));
    for layer in &frame.layers {
        let at = layer.position(inp.area, canvas, painted, inp.scroll, s);
        b.page_layer(layer, inp.area, at, inp.target);
    }
    // The CPU order is page, scrollbar thumb, then what the CPU composed in
    // the page area (children, video, overlays): the GPU thumb goes under the
    // patches, and inside a patch the canvas holds the CPU thumb.
    if let Some(thumb) = inp.thumb.as_ref().filter(|_| inp.zoom.is_none()) {
        b.thumb(thumb);
    }
    for r in inp.patch.rects {
        let d = r.intersect(&page_area).intersect(&target_rect);
        if !d.is_empty() {
            b.quads.push(window_quad(d));
            b.stats.quads += 1;
            b.stats.patch_quads += 1;
        }
    }
    let zoom = inp.zoom.as_ref().map(|(magnify, sharp)| {
        let page = std::mem::replace(&mut b.quads, chrome);
        b.area = area;
        if let Some(s) = sharp {
            b.sharp(s);
        }
        // The thumb goes over all of the page.
        if let Some(thumb) = &inp.thumb {
            b.thumb(thumb);
        }
        ZoomPlan { magnify: *magnify, quads: std::mem::replace(&mut b.quads, page) }
    });
    ScenePlan { target: inp.target, area, quads: b.quads, needed: b.needed, backdrops: b.backdrops, cpu: None, stats: b.stats, zoom }
}
