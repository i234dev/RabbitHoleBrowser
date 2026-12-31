//! The tiled base layer of the page (`RH_TILES=1`, off with
//! `RH_TILES_NO_BASE=1`).
//!
//! The page's base layer is cut into a grid of 256 x 256 device pixel
//! tiles anchored at the document origin (device pixel (0, 0) of the page
//! at the current scale). A tile is rastered from the display list (through
//! the item index, so a tile costs what lies in it, not what lies in the
//! page) and kept as a solid colour or as shared pixels. Scrolling moves
//! nothing: the canvas the worker sends is a window on the grid, and only
//! tiles the window newly reaches are rastered. A display list change
//! invalidates the tiles its damage touches and no others.
//!
//! Only the tiles that meet the viewport are rastered before a frame goes
//! out. The rest of the canvas (the prepaint margin, 0.75 of a viewport
//! ahead of a scroll and 0.25 behind it) is rastered in the raster pool in
//! the background, from a shared snapshot of the display list; the tiles are
//! folded into the canvas by the next paint, which a wake-up asks for when a
//! batch is done. A batch belongs to one state of the list: any change of the
//! page drops the batches, so a tile of an older list is never shown.
//! (`RH_TILES_NO_PREPAINT=1`: every tile of the canvas is rastered first.)
//!
//! In this phase the tiles are still composited into the worker's paint
//! canvas (the frame, the IPC and the UI are unchanged); the tile store is
//! the structure the later phases send and upload.

use rabbithole_engine::gfx::{Canvas, Color, FontContext, Rect};
use rabbithole_engine::layout::paint::parallel::{raster_tiles, spawn_tiles_progress, OwnedSource, TileBatch, TileJob, TileSource};
use rabbithole_engine::layout::paint::pool::{Priority, RasterPool};
use rabbithole_engine::layout::paint::{raster_tile_indexed, TileRect, TileView, TILE_SIZE};
use rabbithole_engine::layout::{DisplayItem, ItemIndex};
use super::tiles::{patch_chain_join, PatchStep, TileBuf, TileData, TileKey, TileUpdate};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use crate::gui::scrollstats::{self, C as Stat};
use std::sync::Arc;
use std::time::Instant;

/// Tabs whose last frame went out as one canvas though it had boxes that filter what is below
/// them where it is shown: that canvas is good at one scroll only.
static STILL: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

/// The last frame of `tab` was [flattened](super::Frame::flattened) (`still`), or a new one is painted.
pub(crate) fn note_still(tab: u64, still: bool) {
    let mut tabs = STILL.lock().unwrap_or_else(|e| e.into_inner());
    tabs.retain(|t| *t != tab);
    if still { tabs.push(tab); }
}

pub(super) fn is_still(tab: u64) -> bool {
    STILL.lock().unwrap_or_else(|e| e.into_inner()).contains(&tab)
}

/// Margin, in device px, added around damage before it is mapped to tiles
/// (antialiasing and glyph overhang).
const DAMAGE_MARGIN: i64 = 2;

/// Pixels of non-solid tiles one tab keeps.
#[cfg(target_os = "android")]
pub(super) const BUDGET_BYTES: usize = 32 << 20;
#[cfg(not(target_os = "android"))]
pub(super) const BUDGET_BYTES: usize = 96 << 20;

/// The most pixels one tab keeps for a window of `size` device px: every tile of the window (and a
/// row more each way for the tiles it straddles) at 4 bytes a pixel, plus two rows of slack, within
/// 48 MB (36 MB on devices of 4.5 GB or less; the default elsewhere). At 1080 x 2100 px (viewport) with
/// a margin of up to 2 viewports ahead that is 37 MB.
pub(super) fn budget_for(size: (u32, u32)) -> usize {
    let ts = TILE_SIZE;
    let (cols, rows) = (size.0.div_ceil(ts) as usize + 1, size.1.div_ceil(ts) as usize + 1);
    let cap = if cfg!(target_os = "android") {
        if crate::gui::memlog::total_ram_kb().is_some_and(|kb| kb <= 4_500_000) { 36 << 20 } else { 48 << 20 }
    } else {
        BUDGET_BYTES
    };
    ((cols * (rows + 2)) * TILE_BYTES).clamp(16 << 20, cap)
}

/// Bytes of the tiles a viewport `width` by `height` device px needs, with a row more each way than
/// those it can touch.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn shown_bytes(width: u32, height: u32) -> usize {
    (width.div_ceil(TILE_SIZE) as usize + 1) * (height.div_ceil(TILE_SIZE) as usize + 3) * TILE_BYTES
}

/// Side of a tile, device px.
pub(super) const TILE: u32 = TILE_SIZE;
const TILE_BYTES: usize = (TILE_SIZE * TILE_SIZE * 4) as usize;
/// All of a tile, in its own pixels.
const WHOLE: (i32, i32, i32, i32) = (0, 0, TILE_SIZE as i32, TILE_SIZE as i32);

/// What a tile shows.
#[derive(Clone)]
pub(super) enum Content {
    /// One colour all over (`0x00RRGGBB`): no pixels kept.
    Solid(u32),
    /// 256 x 256 opaque pixels.
    Pixels(Arc<Vec<u32>>),
    /// Valid, but the pixels were let go to stay within the budget (the
    /// canvas of the last paint still shows them).
    Dropped,
}

#[derive(Clone)]
pub(super) struct Tile {
    /// Counts the times a tile of this store was rastered.
    pub gen: u64,
    pub content: Content,
    /// Part of the tile (tile pixels: x0, y0, x1, y1) that damage made stale
    /// and that is rastered again: at the next paint where the page is shown,
    /// in the background elsewhere. Until then the tile keeps what it showed:
    /// the UI may have scrolled to it already.
    pub dirty: Option<(i32, i32, i32, i32)>,
    /// The patches in place that led to `gen` (empty after a full raster):
    /// what a receiver that holds an earlier generation has to redraw.
    pub patches: Vec<PatchStep>,
}

/// Counters over the life of a store.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct TileTotals {
    pub rastered: u64,
    pub reused: u64,
    pub raster_ns: u64,
    /// Tiles the background rastered that a paint took in.
    pub arrived: u64,
    /// Tiles rastered before a frame went out.
    pub sync: u64,
    /// Times the item index was built.
    pub index_builds: u64,
}

/// One paint's work, for the counters.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct TileWork {
    pub rastered: u32,
    pub reused: u32,
    pub solid: u32,
    pub raster_ns: u64,
    /// Tiles (or parts of tiles) rastered before the frame went out.
    pub sync: u32,
    /// Tiles taken in from the background.
    pub arrived: u32,
    /// Of those, tiles taken in while the rest of their batch was still rastering.
    pub progressive: u32,
    /// Tiles still rastering in the background after this paint.
    pub pending: u32,
    pub index_built: bool,
    pub index_ns: u64,
}

/// The inputs of one paint of the base layer.
pub(super) struct Input<'a> {
    /// The base layer's items (a balanced run of the display list).
    pub items: &'a [DisplayItem],
    /// Positions in `items` of the sticky transforms (see `ItemIndex::build_items`).
    pub sticky: Vec<usize>,
    /// The page's fonts (the pool's workers paint from a snapshot of them).
    pub fonts: &'a FontContext,
    pub scale: f32,
    /// Device position of the canvas' top-left corner on the page.
    pub origin: (i32, i32),
    pub size: (u32, u32),
    /// As it shows on white.
    pub background: Color,
    /// The list paints it (it is translucent): not under the list as well.
    pub list_paints_it: bool,
    /// Damage in document CSS px; `None`: everything may have changed.
    pub damage: Option<Vec<Rect>>,
    /// Device row of the viewport's middle on the page (what the budget
    /// keeps tiles nearest to).
    pub focus_row: i32,
    /// Device rows of the viewport on the page: the tiles that meet them are
    /// rastered before the frame goes, the others of the canvas in the background.
    pub view_rows: (i32, i32),
    /// Scroll direction (1 down, -1 up, 0 none): the margin ahead goes first.
    pub scroll_dir: i32,
    /// Did the display list change since the last paint? (`false`: only
    /// animated pictures stepped inside an equal list, so the item index holds.)
    pub list_changed: bool,
}

/// The result of a paint.
pub(super) struct Output {
    pub canvas: Canvas,
    /// Device rectangles of the canvas that changed (rows exposed by the
    /// scroll and tiles rastered). The whole canvas when it was built anew.
    pub regions: Vec<Rect>,
    pub work: TileWork,
}

/// Tiles rastering in the background for one state of the list.
struct Pending {
    batch: TileBatch,
    /// Per job: the tile and whether the job is the stale part of a tile.
    tags: Vec<((i32, i32), bool)>,
    /// Jobs not taken in yet.
    left: usize,
    /// Device rectangles that pictures stepped over since the batch started
    /// (the list is the same, the pictures behind it are not): a tile that
    /// meets one is not taken in.
    stale: Vec<(i64, i64, i64, i64)>,
    /// The list changed (with damage) since the batch started: its tiles come from the older
    /// list, which only the tiles that damage did not touch may still be shown from, and the
    /// store's index is not the batch's (a job that failed is not rastered again here).
    rebased: bool,
}

/// Wake-ups for tiles that finished come at most this often (the last tile of a batch always wakes).
const WAKE_GAP_MS: u64 = 12;

/// How long the list must stay unchanged before the margin is rastered in the
/// background (a page that changes all the time would only throw the work away).
const QUIET: std::time::Duration = std::time::Duration::from_millis(120);
/// Changed places remembered one by one within `QUIET`; more are taken together.
const HOT_MAX: usize = 256;

pub(super) struct TiledBase {
    tiles: HashMap<(i32, i32), Tile>,
    scale: f32,
    background: Color,
    list_paints_it: bool,
    /// Where the canvas of the last paint lay on the page.
    canvas_origin: Option<(i32, i32)>,
    index: Option<Arc<ItemIndex>>,
    /// The list's items, shared with the background jobs (copied when the
    /// first batch of a list state starts).
    snapshot: Option<Arc<Vec<DisplayItem>>>,
    batches: Vec<Pending>,
    /// Tiles in `batches` not taken in yet (tile, is a stale part).
    in_flight: HashSet<((i32, i32), bool)>,
    /// Raster the margin in the background (`RH_TILES_NO_PREPAINT=1`: no).
    prepaint: bool,
    quiet: std::time::Duration,
    /// The last change that did not say where it was: the whole margin waits.
    last_change: Instant,
    /// When the first of the waiting margin tiles may be rastered.
    quiet_at: Option<Instant>,
    /// Margin tiles are missing and no batch was started yet (the list changed lately).
    deferred: bool,
    /// For the next update (see [`TiledBase::adopt`]).
    adopted: Vec<TileUpdate>,
    /// Where the page changed lately (device rectangles cut to the window, and when): margin tiles
    /// in them wait until they have been quiet, the others do not.
    hot: Vec<((i64, i64, i64, i64), Instant)>,
    /// Set when a batch is done and the owner was told; cleared by the paint that takes it in.
    woken: Arc<AtomicBool>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    /// When (ms since the first wake-up) the owner was last woken for a tile.
    last_wake: Arc<AtomicU64>,
    /// The margin work of this phase (tiles taken in as they finish, nearest first, batches kept across
    /// small list changes) is on; `RH_TILES_NO_AHEAD=1` takes the margin in whole batches as before.
    ahead: bool,
    /// Pixels the store keeps (non-solid tiles) when it composes the canvas, and the device rows
    /// of the page it must keep tiles in (viewport plus the margin wanted ahead): eviction takes
    /// tiles outside them first, behind the scroll before ahead of it.
    budget: usize,
    protect: Option<(i32, i32)>,
    /// Raster the tiles of a paint in the process' raster pool
    /// (`RH_TILES_NO_POOL=1`: all on the tab thread).
    use_pool: bool,
    /// Composite the tiles into the canvas `update` is given. Off when the
    /// tiles themselves are sent (`export`): the canvas is not touched.
    compose: bool,
    /// The last generation given to a tile (shared with everything else that numbers tiles of the tab's frames).
    gen: Arc<AtomicU64>,
    pub totals: TileTotals,
}

impl TiledBase {
    pub fn new() -> TiledBase {
        TiledBase { tiles: HashMap::new(), scale: 0.0, background: Color::WHITE, list_paints_it: false, canvas_origin: None, index: None, snapshot: None, batches: Vec::new(), in_flight: HashSet::new(), prepaint: rabbithole_engine::tiles::feature("PREPAINT"), quiet: QUIET, last_change: Instant::now(), quiet_at: None, deferred: false, adopted: Vec::new(), hot: Vec::new(), woken: Arc::new(AtomicBool::new(false)), waker: None, last_wake: Arc::new(AtomicU64::new(0)), ahead: rabbithole_engine::tiles::feature("AHEAD"), budget: BUDGET_BYTES, protect: None, use_pool: rabbithole_engine::tiles::feature("POOL"), compose: true, gen: Arc::new(AtomicU64::new(0)), totals: TileTotals::default() }
    }

    /// Ask `wake` to be called (from a pool thread) when a background batch is done.
    pub fn set_waker(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        self.waker = Some(Arc::new(wake));
    }

    /// Bytes of pixels to keep and the page rows to keep them for (see the fields).
    pub fn set_limits(&mut self, budget: usize, protect: Option<(i32, i32)>) {
        self.budget = budget.max(TILE_BYTES);
        self.protect = protect;
    }

    /// Tiles still rastering in the background.
    pub fn pending(&self) -> usize {
        self.in_flight.len()
    }

    /// Prepaint with the pool's threads, when there are any.
    pub fn set_prepaint(&mut self, on: bool) {
        self.prepaint = on;
    }

    /// Time until the margin may be rastered, when a paint should come back for it.
    pub fn retry_in(&self) -> Option<std::time::Duration> {
        self.deferred.then(|| self.quiet_at.map_or(self.quiet, |at| at.saturating_duration_since(Instant::now())))
    }

    #[cfg(test)]
    fn set_quiet(&mut self, quiet: std::time::Duration) {
        self.quiet = quiet;
    }

    fn drop_batches(&mut self) {
        if !self.batches.is_empty() {
            scrollstats::count(Stat::BatchesDropped);
        }
        self.batches.clear();
        self.in_flight.clear();
    }

    /// Forget every tile (the page was painted another way, or changed beyond
    /// what damage can tell).
    pub fn reset(&mut self) {
        self.tiles.clear();
        self.adopted.clear();
        self.canvas_origin = None;
        self.index = None;
        self.snapshot = None;
        self.deferred = false;
        self.hot.clear();
        self.drop_batches();
    }

    /// Where the canvas of the last paint lay on the page.
    pub fn canvas_origin(&self) -> Option<(i32, i32)> {
        self.canvas_origin
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    /// Hand the tiles over instead of compositing them into a canvas: the
    /// canvas passed to `update` is left alone, and every tile under the
    /// window keeps its pixels.
    pub fn set_compose(&mut self, on: bool) {
        if self.compose != on {
            self.compose = on;
            // The pixels of the other mode's canvas are not ours to rely on.
            self.reset();
        }
    }

    /// The counter `gen` has reached: it differs between two calls when a
    /// tile was rastered in between.
    pub fn generation(&self) -> u64 {
        self.gen.load(Ordering::SeqCst)
    }

    /// The counter behind [`TiledBase::generation`].
    pub fn generations(&self) -> Arc<AtomicU64> {
        self.gen.clone()
    }

    fn next_gen(&self) -> u64 {
        self.gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// What the tiles are rastered from (`items`, the list last painted), with fonts for the device
    /// `rows` of the page; `across`: its left edge and width.
    pub fn far_source(&mut self, items: &[DisplayItem], sticky: &[usize], fonts: &FontContext, (scale, background): (f32, Color), across: (i32, u32), rows: (i32, i32)) -> OwnedSource {
        let list = self.snapshot.get_or_insert_with(|| Arc::new(items.to_vec())).clone();
        let index = self.index.get_or_insert_with(|| Arc::new(ItemIndex::build_items(items, sticky))).clone();
        let view = TileView { scale, scroll: (0.0, 0.0), fixed_origin: (0.0, 0.0), background, layer_shift: None };
        let all = TileJob { rect: TileRect::new(across.0, rows.0, across.1, (rows.1 - rows.0).max(1) as u32), priority: Priority::Behind };
        OwnedSource::prepare(list, index, view, fonts, &[all])
    }

    /// Every tile under the `size` window at device `origin`, in the form a
    /// frame carries. Tiles the store lacks or let go of are left out.
    pub fn export(&self, origin: (i32, i32), size: (u32, u32)) -> Vec<TileUpdate> {
        let ts = TILE_SIZE as i32;
        let (col0, col1) = (origin.0.div_euclid(ts), (origin.0 + size.0 as i32 - 1).div_euclid(ts));
        let (row0, row1) = (origin.1.div_euclid(ts), (origin.1 + size.1 as i32 - 1).div_euclid(ts));
        let mut out = Vec::new();
        for row in row0..=row1 {
            for col in col0..=col1 {
                let Some(t) = self.tiles.get(&(col, row)) else { continue };
                let data = match &t.content {
                    Content::Solid(p) => TileData::Solid(*p),
                    Content::Pixels(a) => match TileBuf::owned(a.clone()) {
                        Some(b) => TileData::Pixels(b),
                        None => continue,
                    },
                    Content::Dropped => continue,
                };
                let patch = (!t.patches.is_empty() && matches!(data, TileData::Pixels(_))).then(|| Arc::from(&t.patches[..]));
                out.push(TileUpdate { key: TileKey { layer: 0, col, row }, gen: t.gen, data, patch });
            }
        }
        out
    }

    /// Tiles held (tests, diagnostics).
    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    /// Bytes of pixels held.
    pub fn bytes(&self) -> usize {
        self.tiles.values().filter(|t| matches!(t.content, Content::Pixels(_))).count() * TILE_BYTES
    }

    pub fn holds(&self, key: (i32, i32)) -> bool {
        self.tiles.contains_key(&key)
    }

    /// Tiles the window shows already, rastered elsewhere from the page as it was: the next update keeps
    /// the ones it lacks until they are rastered here.
    pub fn adopt(&mut self, tiles: Vec<TileUpdate>) {
        self.adopted = tiles;
    }

    fn take_adopted(&mut self) {
        for u in std::mem::take(&mut self.adopted) {
            let content = match u.data {
                TileData::Solid(p) => Content::Solid(p),
                TileData::Pixels(TileBuf::Owned(a)) => Content::Pixels(a),
                _ => continue,
            };
            self.tiles.entry((u.key.col, u.key.row)).or_insert(Tile { gen: u.gen, content, dirty: Some(WHOLE), patches: Vec::new() });
        }
    }

    /// The page is the same but its tiles are to be rastered again: they are kept until then.
    pub fn mark_stale(&mut self) {
        self.all_stale();
        self.drop_batches();
    }

    /// Every tile is stale.
    fn all_stale(&mut self) {
        self.tiles.retain(|_, t| !matches!(t.content, Content::Dropped));
        self.tiles.values_mut().for_each(|t| t.dirty = Some(WHOLE));
    }

    /// Bring the tiles under the canvas up to date and the canvas with them.
    /// `canvas` holds the pixels of the previous paint already moved to the
    /// new origin (`reuse`: the rows it moved by), or is any canvas of the
    /// right size (`reuse` is `None`: it is filled completely).
    pub fn update(&mut self, mut canvas: Canvas, reuse: Option<i64>, input: &Input) -> Output {
        let ts = TILE_SIZE as i32;
        let (w, h) = input.size;
        let (x0, y0) = input.origin;
        let mut reuse = reuse.filter(|_| self.canvas_origin.is_some());
        if self.scale != input.scale || self.background != input.background || self.list_paints_it != input.list_paints_it {
            self.reset();
            reuse = None;
        }
        self.scale = input.scale;
        self.background = input.background;
        self.list_paints_it = input.list_paints_it;
        if reuse.is_none() || !self.compose {
            // Dropped tiles have no pixels to put on a canvas built anew (or to send).
            self.tiles.retain(|_, t| !matches!(t.content, Content::Dropped));
        }
        // Tiles under the canvas.
        let col0 = x0.div_euclid(ts);
        let col1 = (x0 + w as i32 - 1).div_euclid(ts);
        let row0 = y0.div_euclid(ts);
        let row1 = (y0 + h as i32 - 1).div_euclid(ts);
        let within = |c: i32, r: i32| c >= col0 && c <= col1 && r >= row0 && r <= row1;
        self.tiles.retain(|&(c, r), _| within(c, r));
        self.adopted.retain(|u| within(u.key.col, u.key.row));
        // Damage: the tiles it touches are stale.
        let changed = match &input.damage {
            None => {
                // (Without a canvas to go on from the tiles may be of another page.)
                if reuse.is_some() { self.all_stale() } else { self.tiles.clear() }
                true
            }
            Some(d) => {
                let mut any = false;
                for r in d {
                    any = true;
                    if !(r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()) {
                        self.all_stale();
                        break;
                    }
                    let s = input.scale as f64;
                    let dx0 = (r.x as f64 * s).floor() as i64 - DAMAGE_MARGIN;
                    let dy0 = (r.y as f64 * s).floor() as i64 - DAMAGE_MARGIN;
                    let dx1 = (r.right() as f64 * s).ceil() as i64 + DAMAGE_MARGIN;
                    let dy1 = (r.bottom() as f64 * s).ceil() as i64 + DAMAGE_MARGIN;
                    let (c0, c1) = ((dx0.div_euclid(ts as i64)).max(col0 as i64), ((dx1 - 1).div_euclid(ts as i64)).min(col1 as i64));
                    let (r0, r1) = ((dy0.div_euclid(ts as i64)).max(row0 as i64), ((dy1 - 1).div_euclid(ts as i64)).min(row1 as i64));
                    for row in r0..=r1 {
                        for col in c0..=c1 {
                            let key = (col as i32, row as i32);
                            // The damaged part of the tile, in tile pixels.
                            let (tx, ty) = (col * ts as i64, row * ts as i64);
                            let part = ((dx0 - tx).max(0) as i32, (dy0 - ty).max(0) as i32, (dx1 - tx).min(ts as i64) as i32, (dy1 - ty).min(ts as i64) as i32);
                            let Some(t) = self.tiles.get_mut(&key) else { continue };
                            let merged = match t.dirty {
                                Some(d) => (d.0.min(part.0), d.1.min(part.1), d.2.max(part.2), d.3.max(part.3)),
                                None => part,
                            };
                            let area = (merged.2 - merged.0) as i64 * (merged.3 - merged.1) as i64;
                            // Little of the tile, with its pixels at hand: raster only that.
                            // Else the whole tile again.
                            if matches!(t.content, Content::Dropped) {
                                self.tiles.remove(&key);
                            } else {
                                t.dirty = Some(if area * 2 > ts as i64 * ts as i64 { WHOLE } else { merged });
                            }
                        }
                    }
                }
                any
            }
        };
        let list_changed = input.list_changed || input.damage.is_none();
        if changed {
            // Damage as device rectangles (None: it cannot be trusted to say what changed).
            let rects: Option<Vec<(i64, i64, i64, i64)>> = input.damage.as_ref().filter(|d| d.iter().all(|r| r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite())).map(|d| {
                let s = input.scale as f64;
                d.iter()
                    .map(|r| ((r.x as f64 * s).floor() as i64 - DAMAGE_MARGIN, (r.y as f64 * s).floor() as i64 - DAMAGE_MARGIN, (r.right() as f64 * s).ceil() as i64 + DAMAGE_MARGIN, (r.bottom() as f64 * s).ceil() as i64 + DAMAGE_MARGIN))
                    .collect()
            });
            // Where the page changes the margin waits for quiet: a tile that an animation touches at
            // every step would be rastered again and again before anybody sees it, each time with a
            // paint to take it in. The rest of the margin does not wait. Damage outside the window (an
            // animation the page has scrolled away from) costs nothing here.
            let now = Instant::now();
            let quiet = self.quiet;
            self.hot.retain(|(_, at)| now.saturating_duration_since(*at) < quiet);
            match &rects {
                Some(rects) if self.ahead => {
                    let (x1, y1) = (x0 as i64 + w as i64, y0 as i64 + h as i64);
                    let inside = rects.iter().map(|&(a, b, c, e)| (a.max(x0 as i64), b.max(y0 as i64), c.min(x1), e.min(y1))).filter(|r| r.0 < r.2 && r.1 < r.3);
                    if self.hot.len() + rects.len() <= HOT_MAX {
                        self.hot.extend(inside.map(|r| (r, now)));
                    } else if let Some(all) = inside.reduce(|p, q| (p.0.min(q.0), p.1.min(q.1), p.2.max(q.2), p.3.max(q.3))) {
                        self.hot.push((all, now));
                    }
                }
                _ if list_changed => self.last_change = now,
                _ => {}
            }
            if list_changed {
                // What the background rastered was rastered from the list as it was. When damage says
                // where the list changed, the tiles it does not touch are the same in both lists (the
                // rule that keeps the tiles already in the store): those may still be taken in.
                match rects {
                    Some(r) if self.ahead && !self.batches.is_empty() => {
                        for p in &mut self.batches {
                            p.stale.extend(r.iter().copied());
                            p.rebased = true;
                        }
                    }
                    _ => self.drop_batches(),
                }
                self.index = None;
                self.snapshot = None;
            } else if let Some(r) = rects {
                // Only pictures stepped: batches go on, but not with tiles that meet them.
                for p in &mut self.batches {
                    p.stale.extend(r.iter().copied());
                }
            }
        }
        self.take_adopted();
        // Rows of the canvas without pixels yet.
        let exposed: Vec<(u32, u32)> = match reuse {
            None => vec![(0, h)],
            Some(dy) if dy > 0 => vec![(h - (dy as u32).min(h), h)],
            Some(dy) if dy < 0 => vec![(0, ((-dy) as u32).min(h))],
            Some(_) => Vec::new(),
        };
        let mut regions: Vec<Rect> = exposed.iter().map(|&(a, b)| Rect::new(0.0, a as f32, w as f32, (b - a) as f32)).collect();
        let view = TileView { scale: input.scale, scroll: (0.0, 0.0), fixed_origin: (0.0, 0.0), background: if input.list_paints_it { Color::TRANSPARENT } else { input.background }, layer_shift: None };
        let mut work = TileWork::default();
        // The tiles this paint rasters, all at once: whole tiles (missing, or
        // let go of and wanted again) and the stale parts of tiles. Nearest the
        // viewport's middle first.
        let mut full: HashMap<(i32, i32), Arc<Vec<u32>>> = HashMap::new();
        let mut patch: HashMap<(i32, i32), Arc<Vec<u32>>> = HashMap::new();
        // Tiles the background finished since the last paint.
        self.wake_clear();
        for mut p in std::mem::take(&mut self.batches) {
            let mut done = p.batch.take_done(input.fonts);
            if p.batch.pending() == 0 {
                // Nothing runs any more: jobs that never gave pixels are rastered here.
                done.extend(p.batch.finish(input.fonts));
            }
            for d in done {
                p.left = p.left.saturating_sub(1);
                let (key, is_patch) = p.tags[d.job];
                self.in_flight.remove(&(key, is_patch));
                if key.0 < col0 || key.0 > col1 || key.1 < row0 || key.1 > row1 {
                    continue;
                }
                let (rx0, ry0, rx1, ry1) = (d.rect.x as i64, d.rect.y as i64, d.rect.x as i64 + d.rect.w as i64, d.rect.y as i64 + d.rect.h as i64);
                if p.stale.iter().any(|&(a, b, c, e)| a < rx1 && c > rx0 && b < ry1 && e > ry0) {
                    continue;
                }
                let (tx, ty) = (key.0 * ts, key.1 * ts);
                let usable = match self.tiles.get(&key) {
                    None => !is_patch,
                    Some(t) if is_patch => t.dirty == Some((d.rect.x - tx, d.rect.y - ty, d.rect.x - tx + d.rect.w as i32, d.rect.y - ty + d.rect.h as i32)),
                    Some(t) => matches!(t.content, Content::Dropped) || t.dirty == Some(WHOLE),
                };
                if !usable {
                    continue;
                }
                let px = match d.pixels {
                    Ok(px) => px,
                    Err(_) => {
                        // (A batch of an older list has no index to raster from here: the tile is asked for again.)
                        let Some(ix) = self.index.clone().filter(|_| !p.rebased) else { continue };
                        Arc::new(raster_tile_indexed(input.items, &ix, d.rect, &view, input.fonts).data)
                    }
                };
                work.arrived += 1;
                if p.left > 0 || p.batch.pending() > 0 {
                    work.progressive += 1;
                }
                // (A tile asked for whole and adopted since is stale as a whole.)
                if is_patch || self.tiles.get(&key).is_some_and(|t| t.dirty.is_some()) { patch.insert(key, px); } else { full.insert(key, px); }
            }
            if p.left > 0 {
                self.batches.push(p);
            }
        }
        let background_ok = self.prepaint && self.use_pool && RasterPool::global().threads() > 0;
        {
            let mut jobs: Vec<TileJob> = Vec::new();
            let mut tags: Vec<((i32, i32), bool)> = Vec::new();
            // Margin tiles to raster in the background: (priority class, distance from the viewport, job, tag).
            let mut later_all: Vec<(u8, i32, TileJob, ((i32, i32), bool))> = Vec::new();
            for row in row0..=row1 {
                for col in col0..=col1 {
                    let (tx, ty) = (col * ts, row * ts);
                    let (cy0, cy1) = ((ty - y0).max(0), (ty + ts - y0).min(h as i32));
                    let (cx0, cx1) = ((tx - x0).max(0), (tx + ts - x0).min(w as i32));
                    if cx0 >= cx1 || cy0 >= cy1 {
                        continue;
                    }
                    let key = (col, row);
                    let want = match self.tiles.get(&key) {
                        None => (!full.contains_key(&key)).then(|| (TileRect::new(tx, ty, TILE_SIZE, TILE_SIZE), false)),
                        Some(t) => {
                            if let Some((px0, py0, px1, py1)) = t.dirty {
                                (!patch.contains_key(&key)).then(|| (TileRect::new(tx + px0, ty + py0, (px1 - px0) as u32, (py1 - py0) as u32), true))
                            } else if matches!(t.content, Content::Dropped) && exposed.iter().any(|&(a, b)| (a as i32).max(cy0) < (b as i32).min(cy1)) {
                                (!full.contains_key(&key)).then(|| (TileRect::new(tx, ty, TILE_SIZE, TILE_SIZE), false))
                            } else {
                                None
                            }
                        }
                    };
                    let Some((rect, is_patch)) = want else { continue };
                    let (ry0, ry1) = (rect.y, rect.y + rect.h as i32);
                    let visible = ry1 > input.view_rows.0 && ry0 < input.view_rows.1;
                    if visible || !background_ok {
                        jobs.push(TileJob { rect, priority: Priority::Visible });
                        tags.push((key, is_patch));
                    } else if !self.in_flight.contains(&(key, is_patch)) && !(rect.w == TILE_SIZE && rect.h == TILE_SIZE && self.in_flight.contains(&(key, false))) {
                        let ahead = input.scroll_dir == 0 || (input.scroll_dir > 0) == (ry0 >= input.view_rows.1);
                        let dist = if ry0 >= input.view_rows.1 { ry0 - input.view_rows.1 } else { input.view_rows.0 - ry1 };
                        later_all.push((ahead as u8 ^ 1, dist.max(0), TileJob { rect, priority: if ahead { Priority::Ahead } else { Priority::Behind } }, (key, is_patch)));
                    }
                }
            }
            // The pool runs a priority's jobs in the order they were queued: nearest the viewport first.
            if self.ahead {
                later_all.sort_by_key(|&(class, dist, _, _)| (class, dist));
            }
            let (later, later_tags): (Vec<TileJob>, Vec<((i32, i32), bool)>) = later_all.into_iter().map(|(_, _, j, t)| (j, t)).unzip();
            if (!jobs.is_empty() || !later.is_empty()) && self.index.is_none() {
                let t = Instant::now();
                self.index = Some(Arc::new(ItemIndex::build_items(input.items, &input.sticky)));
                work.index_ns = t.elapsed().as_nanos() as u64;
                self.totals.index_builds += 1;
                work.index_built = true;
            }
            work.sync = jobs.len() as u32;
            if !jobs.is_empty() {
                let t = Instant::now();
                let done = raster_jobs(self.use_pool, self.index.as_ref().expect("index"), input, &view, &jobs);
                work.raster_ns += t.elapsed().as_nanos() as u64;
                for ((key, is_patch), px) in tags.into_iter().zip(done) {
                    if is_patch { patch.insert(key, px); } else { full.insert(key, px); }
                }
            }
            self.deferred = false;
            if !later.is_empty() {
                let now = Instant::now();
                let whole = self.last_change + self.quiet;
                let mut quiet_at = None;
                let (calm, calm_tags): (Vec<TileJob>, Vec<((i32, i32), bool)>) = later
                    .into_iter()
                    .zip(later_tags)
                    .filter(|(j, _)| {
                        let (x, y) = (j.rect.x as i64, j.rect.y as i64);
                        let touched = self.hot.iter().filter(|((a, b, c, e), _)| *a < x + j.rect.w as i64 && *c > x && *b < y + j.rect.h as i64 && *e > y).map(|(_, at)| *at + self.quiet);
                        let at = touched.fold(whole, |last, at| last.max(at));
                        if at > now {
                            quiet_at = Some(quiet_at.map_or(at, |first: Instant| first.min(at)));
                        }
                        at <= now
                    })
                    .unzip();
                self.deferred = quiet_at.is_some();
                self.quiet_at = quiet_at;
                if !calm.is_empty() {
                    self.spawn_batch(input, &view, calm, calm_tags);
                }
            }
        }
        for row in row0..=row1 {
            for col in col0..=col1 {
                // The tile's rectangle on the canvas, cut to it.
                let (tx, ty) = (col * ts, row * ts);
                let (cx0, cy0) = ((tx - x0).max(0), (ty - y0).max(0));
                let (cx1, cy1) = ((tx + ts - x0).min(w as i32), (ty + ts - y0).min(h as i32));
                if cx0 >= cx1 || cy0 >= cy1 {
                    continue;
                }
                let key = (col, row);
                let mut rastered = false;
                if !self.tiles.contains_key(&key) && !full.contains_key(&key) {
                    // Rastering in the background: the rows the canvas has no
                    // pixels for show the page's background until it arrives.
                    let rows: Vec<(i32, i32)> = if reuse.is_none() {
                        vec![(cy0, cy1)]
                    } else {
                        exposed.iter().map(|&(a, b)| ((a as i32).max(cy0), (b as i32).min(cy1))).filter(|r| r.0 < r.1).collect()
                    };
                    for (ry0, ry1) in rows {
                        let r = Rect::new(cx0 as f32, ry0 as f32, (cx1 - cx0) as f32, (ry1 - ry0) as f32);
                        canvas.fill_rect(r, Color::WHITE);
                        if input.background.a > 0 {
                            canvas.fill_rect(r, input.background);
                        }
                    }
                    work.pending += 1;
                    continue;
                }
                if !self.tiles.contains_key(&key) {
                    let data = full.remove(&key).expect("rastered");
                    let content = content_of(data);
                    let gen = self.next_gen();
                    self.tiles.insert(key, Tile { gen, content, dirty: None, patches: Vec::new() });
                    work.rastered += 1;
                    rastered = true;
                }
                // Damage left part of the tile stale: raster just that part
                // over the tile's pixels and show it on the canvas.
                let mut patched = false;
                if !rastered {
                    if let Some((px0, py0, px1, py1)) = self.tiles.get_mut(&key).filter(|_| patch.contains_key(&key)).and_then(|t| t.dirty.take()) {
                        let part = patch.remove(&key).expect("patched");
                        let gen = self.next_gen();
                        let tile = self.tiles.get_mut(&key).expect("tile");
                        if (px0, py0, px1, py1) == WHOLE {
                            tile.content = content_of(part);
                            tile.patches.clear();
                        } else {
                            let mut pixels = match std::mem::replace(&mut tile.content, Content::Dropped) {
                                Content::Pixels(a) => Arc::try_unwrap(a).unwrap_or_else(|a| (*a).clone()),
                                Content::Solid(p) => vec![p; (TILE_SIZE * TILE_SIZE) as usize],
                                Content::Dropped => unreachable!("dropped tiles are removed by damage"),
                            };
                            let pw = (px1 - px0) as usize;
                            for r in 0..(py1 - py0) as usize {
                                let dst = (py0 as usize + r) * TILE_SIZE as usize + px0 as usize;
                                pixels[dst..dst + pw].copy_from_slice(&part[r * pw..(r + 1) * pw]);
                            }
                            tile.content = Content::Pixels(Arc::new(pixels));
                            let (base, old) = (tile.gen, std::mem::take(&mut tile.patches));
                            tile.patches = patch_chain_join(&old, base, &[PatchStep { base, gen, rect: (px0 as u16, py0 as u16, px1 as u16, py1 as u16) }]);
                        }
                        tile.gen = gen;
                        let (bx0, bx1) = ((tx + px0 - x0).max(0), (tx + px1 - x0).min(w as i32));
                        let (by0, by1) = ((ty + py0 - y0).max(0), (ty + py1 - y0).min(h as i32));
                        if bx0 < bx1 && by0 < by1 {
                            if self.compose {
                                blit(&mut canvas, &self.tiles[&key], (tx, ty), (x0, y0), (bx0, bx1), (by0, by1));
                            }
                            regions.push(Rect::new(bx0 as f32, by0 as f32, (bx1 - bx0) as f32, (by1 - by0) as f32));
                        }
                        work.rastered += 1;
                        patched = true;
                    }
                }
                let tile = &self.tiles[&key];
                if matches!(tile.content, Content::Solid(_)) && rastered {
                    work.solid += 1;
                }
                // What the canvas lacks of this tile: all of it when rastered,
                // else the part in the exposed rows.
                let rows: Vec<(i32, i32)> = if rastered {
                    vec![(cy0, cy1)]
                } else {
                    exposed.iter().map(|&(a, b)| ((a as i32).max(cy0), (b as i32).min(cy1))).filter(|r| r.0 < r.1).collect()
                };
                if !rastered {
                    if rows.is_empty() {
                        if !patched {
                            work.reused += 1;
                        }
                        continue;
                    }
                    // A tile whose pixels were let go and that the canvas
                    // does not hold: raster it again.
                    if matches!(tile.content, Content::Dropped) && !full.contains_key(&key) {
                        // Rastering in the background: fill the rows as above.
                        for (ry0, ry1) in rows {
                            let r = Rect::new(cx0 as f32, ry0 as f32, (cx1 - cx0) as f32, (ry1 - ry0) as f32);
                            canvas.fill_rect(r, Color::WHITE);
                            if input.background.a > 0 {
                                canvas.fill_rect(r, input.background);
                            }
                        }
                        work.pending += 1;
                        continue;
                    } else if matches!(tile.content, Content::Dropped) {
                        self.tiles.remove(&key);
                        let data = full.remove(&key).expect("rastered");
                        let content = content_of(data);
                        let gen = self.next_gen();
                        self.tiles.insert(key, Tile { gen, content, dirty: None, patches: Vec::new() });
                        work.rastered += 1;
                    } else if !patched {
                        work.reused += 1;
                    }
                }
                let tile = &self.tiles[&key];
                if self.compose {
                    for (ry0, ry1) in rows {
                        blit(&mut canvas, tile, (tx, ty), (x0, y0), (cx0, cx1), (ry0, ry1));
                    }
                }
                if rastered {
                    regions.push(Rect::new(cx0 as f32, cy0 as f32, (cx1 - cx0) as f32, (cy1 - cy0) as f32));
                }
            }
        }
        if self.compose {
            self.enforce_budget(input.focus_row, input.scroll_dir);
        }
        self.canvas_origin = Some((x0, y0));
        self.totals.arrived += work.arrived as u64;
        self.totals.sync += work.sync as u64;
        self.totals.rastered += work.rastered as u64;
        self.totals.reused += work.reused as u64;
        self.totals.raster_ns += work.raster_ns;
        Output { canvas, regions, work }
    }

    fn wake_clear(&self) {
        self.woken.store(false, Ordering::SeqCst);
    }

    /// Start rastering `jobs` in the background, from the list as it is now.
    fn spawn_batch(&mut self, input: &Input, view: &TileView, jobs: Vec<TileJob>, tags: Vec<((i32, i32), bool)>) {
        let items = self.snapshot.get_or_insert_with(|| Arc::new(input.items.to_vec())).clone();
        let index = Arc::clone(self.index.as_ref().expect("index"));
        let mut source = OwnedSource::prepare(items, index, *view, input.fonts, &jobs);
        // The quicker image scaling of this frame goes with the jobs: pool threads do not see ours.
        source.fast = rabbithole_engine::layout::paint::fast_images();
        let source = Arc::new(source);
        let (woken, waker, last_wake, progressive) = (Arc::clone(&self.woken), self.waker.clone(), Arc::clone(&self.last_wake), self.ahead);
        // Every tile that finishes asks for a paint to take it in, but not more often than
        // `WAKE_GAP_MS` (the last tile of the batch always does), and not while the owner
        // has been told and has not painted yet.
        let notify: Arc<dyn Fn(bool) + Send + Sync> = Arc::new(move |last: bool| {
            static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
            let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1;
            let prev = last_wake.load(Ordering::Relaxed);
            if !last && (!progressive || (prev != 0 && now.saturating_sub(prev) < WAKE_GAP_MS)) {
                return;
            }
            last_wake.store(now, Ordering::Relaxed);
            if !woken.swap(true, Ordering::SeqCst) {
                if let Some(w) = &waker {
                    w();
                }
            }
        });
        for t in &tags {
            self.in_flight.insert(*t);
        }
        let left = jobs.len();
        let batch = spawn_tiles_progress(RasterPool::global(), source, jobs, notify);
        self.batches.push(Pending { batch, tags, left, stale: Vec::new(), rebased: false });
    }

    /// Let go of the pixels of tiles until the store is within the budget. Tiles outside the
    /// protected rows go first (behind the scroll before ahead of it, farthest first); tiles in
    /// them only when that is not enough (farthest from `focus_row` first).
    fn enforce_budget(&mut self, focus_row: i32, scroll_dir: i32) {
        let used = self.bytes();
        let budget = self.budget;
        if used <= budget {
            return;
        }
        let ts = TILE_SIZE as i32;
        let protect = self.protect;
        let mut far: Vec<((i32, i32), u8, i64)> = self
            .tiles
            .iter()
            .filter(|(_, t)| matches!(t.content, Content::Pixels(_)))
            .map(|(&k, _)| {
                let (top, bottom) = (k.1 * ts, k.1 * ts + ts);
                let d = ((top + ts / 2) as i64 - focus_row as i64).abs();
                let class = match protect {
                    Some((p0, p1)) if bottom > p0 && top < p1 => 2,
                    Some((p0, p1)) => {
                        let behind = if scroll_dir > 0 { bottom <= p0 } else if scroll_dir < 0 { top >= p1 } else { true };
                        if behind { 0 } else { 1 }
                    }
                    None => 0,
                };
                (k, class, d)
            })
            .collect();
        far.sort_by_key(|&(_, class, d)| (class, std::cmp::Reverse(d)));
        let mut over = used - budget;
        for (k, _, _) in far {
            if over == 0 {
                break;
            }
            if let Some(t) = self.tiles.get_mut(&k) {
                if t.dirty.is_some() {
                    // (The canvas has it as it was: it is not to be taken from there.)
                    self.tiles.remove(&k);
                } else {
                    t.content = Content::Dropped;
                }
                scrollstats::count(Stat::TilesEvicted);
            }
            over = over.saturating_sub(TILE_BYTES);
        }
    }
}

/// The pixels of a whole tile.
fn content_of(data: Arc<Vec<u32>>) -> Content {
    match data.first() {
        Some(&p) if data.iter().all(|&q| q == p) => Content::Solid(p),
        _ => Content::Pixels(data),
    }
}

/// Raster `jobs` (tiles of the base layer): in the raster pool with a
/// snapshot of the fonts when there is more than one tile and the pool has
/// threads, else one after the other on this thread with the page's own
/// fonts. A tile the pool could not raster is rastered here.
fn raster_jobs(use_pool: bool, index: &ItemIndex, input: &Input, view: &TileView, jobs: &[TileJob]) -> Vec<Arc<Vec<u32>>> {
    let pool = RasterPool::global();
    let here = |j: &TileJob| Arc::new(raster_tile_indexed(input.items, index, j.rect, view, input.fonts).data);
    // The pool prepares the fonts from a walk over the whole list: not worth
    // it for a few small parts of tiles (an animation's step).
    let area: u64 = jobs.iter().map(|j| j.rect.w as u64 * j.rect.h as u64).sum();
    if use_pool && pool.threads() > 0 && jobs.len() > 1 && area >= 2 * (TILE_SIZE as u64) * (TILE_SIZE as u64) {
        let fast = rabbithole_engine::layout::paint::fast_images();
        let src = TileSource { items: input.items, index: Some(index), view: *view, fast: fast.as_ref() };
        let (done, _) = raster_tiles(pool, &src, input.fonts, jobs);
        return done.into_iter().zip(jobs).map(|(d, j)| d.pixels.unwrap_or_else(|_| here(j))).collect();
    }
    jobs.iter().map(here).collect()
}

/// Copy rows `ys` (canvas rows) of the part of `tile` within canvas columns `xs`.
fn blit(canvas: &mut Canvas, tile: &Tile, tile_at: (i32, i32), origin: (i32, i32), xs: (i32, i32), ys: (i32, i32)) {
    let cw = canvas.width as usize;
    let n = (xs.1 - xs.0) as usize;
    for y in ys.0..ys.1 {
        let dst = y as usize * cw + xs.0 as usize;
        match &tile.content {
            Content::Solid(p) => canvas.data[dst..dst + n].fill(*p),
            Content::Pixels(px) => {
                let (sx, sy) = ((xs.0 + origin.0 - tile_at.0) as usize, (y + origin.1 - tile_at.1) as usize);
                let src = sy * TILE_SIZE as usize + sx;
                canvas.data[dst..dst + n].copy_from_slice(&px[src..src + n]);
            }
            Content::Dropped => {}
        }
    }
}

pub(super) use rabbithole_engine::layout::paint::{needs_whole_paint, needs_whole_paint_base};

static NO_WIRE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// This process cannot send tiles to the browser (a renderer on a platform
/// without the tile wire): frames carry canvases.
#[allow(dead_code)]
pub(super) fn disable_transport() {
    NO_WIRE.store(true, std::sync::atomic::Ordering::Relaxed);
}

static TRANSPORT_TEST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Tests: force tile transport on or off (`None`: as the environment says).
#[cfg(test)]
pub(super) fn set_transport_test_override(on: Option<bool>) {
    TRANSPORT_TEST.store(match on { None => 0, Some(true) => 1, Some(false) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// Do frames carry the tiled base as tiles (`RH_TILES=1`, not switched off by
/// `RH_TILES_NO_TRANSPORT=1` or `RH_TILES_NO_BASE=1`)?
pub(super) fn transport_on() -> bool {
    if NO_WIRE.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    match TRANSPORT_TEST.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return base_on(),
        2 => return false,
        _ => {}
    }
    base_on() && rabbithole_engine::tiles::feature("TRANSPORT")
}

/// Is the tiled base on (`RH_TILES=1`, not switched off by `RH_TILES_NO_BASE=1`)?
pub(super) fn base_on() -> bool {
    rabbithole_engine::tiles::feature("BASE")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_engine::gfx::FontContext;
    use rabbithole_engine::layout::paint::{raster_whole, TileView};
    use rabbithole_engine::gfx::FontId;

    fn items(tint: u8) -> Vec<DisplayItem> {
        let mut v = Vec::new();
        for i in 0..60 {
            let y = 10.0 + i as f32 * 33.3;
            v.push(DisplayItem::Rect { rect: Rect::new(5.5, y, 200.0 + (i % 7) as f32 * 13.0, 28.0), color: Color::rgb((i * 4) as u8, tint, 200 - i as u8), radius: if i % 3 == 0 { 6.0 } else { 0.0 } });
            v.push(DisplayItem::Text { x: 12.3, y: y + 20.0, font: FontId(0), size: 15.0, color: Color::BLACK, text: format!("row {i}"), letter_spacing: 0.0, word_spacing: 0.0, shadows: Box::default(), stroke: None, small_caps: false, oblique: false });
        }
        v
    }

    /// The `size` window at device `origin` of the whole paint.
    fn window(whole: &Canvas, origin: (i32, i32), size: (u32, u32)) -> Vec<u32> {
        let mut out = Vec::new();
        for y in 0..size.1 as usize {
            let row = (origin.1 as usize + y) * whole.width as usize + origin.0 as usize;
            out.extend_from_slice(&whole.data[row..row + size.0 as usize]);
        }
        out
    }

    fn run(scale: f32) {
        let fonts = FontContext::new();
        let size = (300u32, 700u32);
        let items0 = items(90);
        let tall = (2100.0 * scale) as u32;
        let view = TileView::new(scale);
        let whole = raster_whole(&items0, 300, tall, &view, &fonts);
        let mut store = TiledBase::new();
        let input = |origin: (i32, i32), damage: Option<Vec<Rect>>, list: &'static [DisplayItem]| Input { items: list, sticky: Vec::new(), fonts: &fonts, scale, origin, size, background: Color::WHITE, list_paints_it: false, damage, focus_row: origin.1 + 350, view_rows: (origin.1, origin.1 + size.1 as i32), scroll_dir: 0, list_changed: true };
        let list0: &'static [DisplayItem] = Box::leak(items0.clone().into_boxed_slice());
        // First paint: every tile under the canvas is rastered.
        let o0 = (0, 0);
        let out = store.update(Canvas::new(size.0, size.1), None, &input(o0, None, list0));
        assert_eq!(out.canvas.data, window(&whole, o0, size), "first paint");
        let n0 = out.work.rastered;
        assert_eq!(n0 as usize, store.len());
        // Scroll by a few rows: only the tiles of the new row are rastered.
        let mut canvas = out.canvas;
        let mut at = o0;
        for dy in [137i32, 3, -40, 311, -400, 900] {
            let to = (0, (at.1 + dy).max(0));
            let moved = (to.1 - at.1) as i64;
            super::super::worker::shift_rows_for_tests(&mut canvas, moved);
            let out = store.update(canvas, Some(moved), &input(to, Some(Vec::new()), list0));
            assert_eq!(out.canvas.data, window(&whole, to, size), "scroll {at:?} -> {to:?}");
            if moved.abs() < size.1 as i64 {
                assert!(out.work.rastered <= 6, "scroll by {moved} rastered {} tiles", out.work.rastered);
            }
            canvas = out.canvas;
            at = to;
        }
    }

    #[test]
    fn tiles_composite_to_the_whole_paint_at_scale_one() {
        run(1.0);
    }

    #[test]
    fn tiles_composite_to_the_whole_paint_at_a_fractional_scale() {
        run(2.625);
    }

    #[test]
    fn damage_rasters_only_the_tiles_it_touches() {
        let fonts = FontContext::new();
        let scale = 2.625;
        let size = (300u32, 700u32);
        let items0 = items(90);
        let list0: &'static [DisplayItem] = Box::leak(items0.clone().into_boxed_slice());
        // One rectangle changes colour.
        let mut items1 = items0.clone();
        let idx = 2 * 20;
        let rect = match &items1[idx] {
            DisplayItem::Rect { rect, .. } => *rect,
            _ => unreachable!(),
        };
        items1[idx] = DisplayItem::Rect { rect, color: Color::rgb(250, 10, 10), radius: 0.0 };
        let list1: &'static [DisplayItem] = Box::leak(items1.clone().into_boxed_slice());
        let view = TileView::new(scale);
        let tall = (2100.0 * scale) as u32;
        let whole1 = raster_whole(&items1, 300, tall, &view, &fonts);
        let origin = (0, (rect.y * scale) as i32 - 200);
        let mut store = TiledBase::new();
        let mk = |list: &'static [DisplayItem], damage: Option<Vec<Rect>>| Input { items: list, sticky: Vec::new(), fonts: &fonts, scale, origin, size, background: Color::WHITE, list_paints_it: false, damage, focus_row: origin.1 + 350, view_rows: (origin.1, origin.1 + size.1 as i32), scroll_dir: 0, list_changed: true };
        let first = store.update(Canvas::new(size.0, size.1), None, &mk(list0, None));
        let total = first.work.rastered;
        assert!(total >= 6);
        let before = store.export(origin, size);
        let out = store.update(first.canvas, Some(0), &mk(list1, Some(vec![rect])));
        assert_eq!(out.canvas.data, window(&whole1, origin, size), "after the change");
        // What was patched in place says where it differs from the generation before; a full raster says nothing.
        let after = store.export(origin, size);
        let (mut patched, mut whole_again) = (0, 0);
        for u in &after {
            let old = before.iter().find(|o| o.key == u.key).expect("the tile was there");
            if old.gen == u.gen {
                assert!(u.patch.is_none());
                continue;
            }
            let (TileData::Pixels(a), TileData::Pixels(b)) = (&old.data, &u.data) else { whole_again += 1; assert!(u.patch.is_none()); continue };
            match &u.patch {
                None => whole_again += 1,
                Some(chain) => {
                    patched += 1;
                    let r = super::super::tiles::patch_since(chain, old.gen, u.gen).expect("the chain leads from the generation before");
                    assert!(super::super::tiles::patch_rect_valid(r));
                    for (i, (x, y)) in a.as_slice().iter().zip(b.as_slice()).enumerate() {
                        let (px, py) = ((i % 256) as u16, (i / 256) as u16);
                        let inside = px >= r.0 && px < r.2 && py >= r.1 && py < r.3;
                        assert!(inside || x == y, "pixel ({px}, {py}) differs outside the patch {r:?}");
                    }
                }
            }
        }
        assert!(patched >= 1, "a small change patches a tile in place ({whole_again} rastered whole)");
        assert!(out.work.rastered >= 1 && out.work.rastered <= 4, "{} of {total} tiles rastered", out.work.rastered);
        assert_eq!(out.work.rastered + out.work.reused, total, "every tile of the canvas is accounted for");
        // Nothing changed: nothing is rastered.
        let out = store.update(out.canvas, Some(0), &mk(list1, Some(Vec::new())));
        assert_eq!(out.work.rastered, 0);
        assert_eq!(out.work.reused, total);
    }

    /// Take the margin in through paints that find nothing else to do, until it is all there.
    fn settle_margin(store: &mut TiledBase, mut canvas: Canvas, input: &dyn Fn() -> Input<'static>) -> (Canvas, usize) {
        let mut paints = 0;
        for _ in 0..2000 {
            let out = store.update(canvas, Some(0), &input());
            canvas = out.canvas;
            paints += 1;
            if out.work.pending == 0 {
                return (canvas, paints);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("the background never finished");
    }

    #[test]
    fn the_margin_is_rastered_in_the_background_and_ends_equal_to_the_whole_paint() {
        if RasterPool::global().threads() == 0 {
            return;
        }
        let fonts: &'static FontContext = Box::leak(Box::new(FontContext::new()));
        let size = (300u32, 900u32);
        let list: &'static [DisplayItem] = Box::leak(items(90).into_boxed_slice());
        let whole = raster_whole(list, 300, 2100, &TileView::new(1.0), fonts);
        let mut store = TiledBase::new();
        store.set_prepaint(true);
        store.use_pool = true;
        let origin = (0, 0);
        // The viewport is the rows 300 - 600 of a canvas of 900.
        let input = |origin: (i32, i32), dir: i32| Input { items: list, sticky: Vec::new(), fonts, scale: 1.0, origin, size, background: Color::WHITE, list_paints_it: false, damage: Some(Vec::new()), focus_row: origin.1 + 450, view_rows: (origin.1 + 300, origin.1 + 600), scroll_dir: dir, list_changed: false };
        let mut first = input(origin, 1);
        first.damage = None;
        let out = store.update(Canvas::new(size.0, size.1), None, &first);
        assert_eq!((out.work.sync, out.work.pending), (4, 4), "the viewport's tiles first, the margin's in the background: {:?}", out.work);
        let w = window(&whole, origin, size);
        let visible = |c: &Canvas| (300 * 300..600 * 300).all(|i| c.data[i] == w[i]);
        assert!(visible(&out.canvas), "the viewport rows are not ready");
        let rastered_first = out.work.rastered;
        let (canvas, paints) = settle_margin(&mut store, out.canvas, &|| input(origin, 1));
        assert_eq!(canvas.data, w, "the margin differs from the whole paint after {paints} paints");
        assert!(store.totals.arrived > 0 && store.pending() == 0);
        assert_eq!(store.len() as u64, store.totals.rastered, "every tile was rastered once ({rastered_first} before the frame)");
        assert_eq!(store.totals.index_builds, 1, "one index for the list");
        // Nothing more to do: a paint is free.
        let out = store.update(canvas, Some(0), &input(origin, 1));
        assert_eq!((out.work.rastered, out.work.sync, out.work.pending), (0, 0, 0));
        // Scrolling into what was prepainted rastered nothing before the frame.
        let mut canvas = out.canvas;
        super::super::worker::shift_rows_for_tests(&mut canvas, 200);
        let mut moved = input((0, 200), 1);
        moved.damage = Some(Vec::new());
        let out = store.update(canvas, Some(200), &moved);
        assert_eq!(out.work.sync, 0, "a scroll within the prepainted rows rastered {} tiles first", out.work.sync);
        let (canvas, _) = settle_margin(&mut store, out.canvas, &|| input((0, 200), 1));
        assert_eq!(canvas.data, window(&whole, (0, 200), size));
    }

    #[test]
    fn a_change_of_the_list_drops_the_background_work() {
        if RasterPool::global().threads() == 0 {
            return;
        }
        let fonts: &'static FontContext = Box::leak(Box::new(FontContext::new()));
        let size = (300u32, 900u32);
        let list0: &'static [DisplayItem] = Box::leak(items(90).into_boxed_slice());
        let mut items1 = items(90);
        for it in items1.iter_mut() {
            if let DisplayItem::Rect { color, .. } = it {
                *color = Color::rgb(color.r / 2, 200, color.b);
            }
        }
        let list1: &'static [DisplayItem] = Box::leak(items1.clone().into_boxed_slice());
        let whole1 = raster_whole(&items1, 300, 2100, &TileView::new(1.0), fonts);
        let mut store = TiledBase::new();
        store.set_prepaint(true);
        store.use_pool = true;
        let mk = |list: &'static [DisplayItem], damage: Option<Vec<Rect>>| Input { items: list, sticky: Vec::new(), fonts, scale: 1.0, origin: (0, 0), size, background: Color::WHITE, list_paints_it: false, damage, focus_row: 450, view_rows: (300, 600), scroll_dir: 1, list_changed: true };
        let out = store.update(Canvas::new(size.0, size.1), None, &mk(list0, None));
        assert!(out.work.pending > 0);
        // The whole page changes while the margin of the old list is rastering.
        let everything = Rect::new(0.0, 0.0, 300.0, 2100.0);
        let out = store.update(out.canvas, Some(0), &mk(list1, Some(vec![everything])));
        let (canvas, _) = settle_margin(&mut store, out.canvas, &|| mk(list1, Some(Vec::new())));
        assert_eq!(canvas.data, window(&whole1, (0, 0), size), "pixels of the old list are on the canvas");
    }

    /// A tile that changed and whose old pixels are let go of before the new ones are there.
    #[test]
    fn a_changed_tile_let_go_of_by_the_budget_is_rastered_again() {
        if RasterPool::global().threads() == 0 {
            return;
        }
        let fonts: &'static FontContext = Box::leak(Box::new(FontContext::new()));
        let size = (300u32, 1500u32);
        let list0: &'static [DisplayItem] = Box::leak(items(90).into_boxed_slice());
        let mut changed = items(90);
        changed.push(DisplayItem::Rect { rect: Rect::new(20.0, 1400.0, 60.0, 40.0), color: Color::rgb(230, 50, 50), radius: 0.0 });
        let list1: &'static [DisplayItem] = Box::leak(changed.into_boxed_slice());
        let new = raster_whole(list1, 300, 2100, &TileView::new(1.0), fonts);
        let mk = |list: &'static [DisplayItem], view: (i32, i32), damage: Option<Vec<Rect>>| Input { items: list, sticky: Vec::new(), fonts, scale: 1.0, origin: (0, 0), size, background: Color::WHITE, list_paints_it: false, damage, focus_row: 100, view_rows: view, scroll_dir: 0, list_changed: true };
        for damage in [Rect::new(20.0, 1400.0, 60.0, 40.0), Rect::new(0.0, 1290.0, 300.0, 240.0)] {
            let mut store = TiledBase::new();
            store.set_prepaint(true);
            store.use_pool = true;
            let out = store.update(Canvas::new(size.0, size.1), None, &mk(list0, (0, 1500), None));
            store.set_limits(4 * TILE_BYTES, None);
            let out = store.update(out.canvas, Some(0), &mk(list1, (0, 200), Some(vec![damage])));
            assert!(store.bytes() <= 4 * TILE_BYTES);
            // The page scrolls there: painted at once.
            let out = store.update(out.canvas, Some(0), &mk(list1, (1300, 1500), Some(Vec::new())));
            assert_eq!(out.canvas.data, window(&new, (0, 0), size));
        }
    }

    /// The UI may have scrolled further than the page knows, to tiles the page rasters in the background:
    /// one that changed is shown as it was until its new pixels are there, however much of it changed.
    #[test]
    fn a_changed_tile_beside_the_viewport_is_shown_as_it_was_until_it_is_ready() {
        if RasterPool::global().threads() == 0 {
            return;
        }
        let fonts: &'static FontContext = Box::leak(Box::new(FontContext::new()));
        let size = (300u32, 1500u32);
        let list0: &'static [DisplayItem] = Box::leak(items(90).into_boxed_slice());
        let list1: &'static [DisplayItem] = Box::leak(items(20).into_boxed_slice());
        let (old, new) = (raster_whole(list0, 300, 2100, &TileView::new(1.0), fonts), raster_whole(list1, 300, 2100, &TileView::new(1.0), fonts));
        let shown = |store: &TiledBase| -> Vec<u32> {
            let mut c = Canvas::new(size.0, size.1);
            c.data.fill(0x00ff_00ff);
            for u in store.export((0, 0), size) {
                let content = match &u.data {
                    TileData::Solid(p) => Content::Solid(*p),
                    TileData::Pixels(b) => Content::Pixels(Arc::new(b.as_slice().to_vec())),
                    TileData::Unchanged => continue,
                };
                let at = (u.key.col * 256, u.key.row * 256);
                let tile = Tile { gen: u.gen, content, dirty: None, patches: Vec::new() };
                blit(&mut c, &tile, at, (0, 0), (at.0, (at.0 + 256).min(300)), (at.1, (at.1 + 256).min(1500)));
            }
            c.data
        };
        for damage in [Some(vec![Rect::new(0.0, 0.0, 300.0, 2100.0)]), Some(vec![Rect::new(f32::NAN, 0.0, 1.0, 1.0)]), None] {
            let mut store = TiledBase::new();
            store.set_prepaint(true);
            store.use_pool = true;
            store.ahead = true;
            store.set_compose(false);
            let mk = |list: &'static [DisplayItem], view: (i32, i32), damage: Option<Vec<Rect>>| Input { items: list, sticky: Vec::new(), fonts, scale: 1.0, origin: (0, 0), size, background: Color::WHITE, list_paints_it: false, damage, focus_row: 750, view_rows: view, scroll_dir: 1, list_changed: true };
            // Everything painted once; then the page changes while it shows only its middle.
            store.update(Canvas::new(1, 1), None, &mk(list0, (0, 1500), None));
            assert_eq!(shown(&store), window(&old, (0, 0), size));
            let held = store.len();
            store.update(Canvas::new(1, 1), Some(0), &mk(list1, (600, 700), damage.clone()));
            assert_eq!(store.len(), held, "no tile more, none less");
            let now = shown(&store);
            let row = |c: &[u32], y: usize| c[y * 300..(y + 1) * 300].to_vec();
            assert_eq!(row(&now, 650), row(&new.data, 650), "what the page shows is new");
            assert_eq!(row(&now, 20), row(&old.data, 20), "above: as it was");
            assert_eq!(row(&now, 1420), row(&old.data, 1420), "below: as it was");
            pass_quiet(&mut store);
            let until = Instant::now() + std::time::Duration::from_secs(20);
            while shown(&store) != window(&new, (0, 0), size) {
                assert!(Instant::now() < until, "never ready");
                std::thread::sleep(std::time::Duration::from_millis(5));
                pass_quiet(&mut store);
                store.update(Canvas::new(1, 1), Some(0), &mk(list1, (600, 700), Some(Vec::new())));
            }
            // Another page, another scale: nothing of before.
            store.update(Canvas::new(1, 1), None, &mk(list0, (600, 700), None));
            assert_ne!(row(&shown(&store), 20), row(&new.data, 20));
        }
    }

    #[test]
    fn a_step_of_an_animated_picture_keeps_the_item_index() {
        let fonts: &'static FontContext = Box::leak(Box::new(FontContext::new()));
        let size = (300u32, 700u32);
        let list: &'static [DisplayItem] = Box::leak(items(90).into_boxed_slice());
        let mut store = TiledBase::new();
        let mk = |damage: Option<Vec<Rect>>, list_changed: bool| Input { items: list, sticky: Vec::new(), fonts, scale: 1.0, origin: (0, 0), size, background: Color::WHITE, list_paints_it: false, damage, focus_row: 350, view_rows: (0, 700), scroll_dir: 0, list_changed };
        let out = store.update(Canvas::new(size.0, size.1), None, &mk(None, true));
        assert_eq!(store.totals.index_builds, 1);
        let r = Rect::new(20.0, 40.0, 60.0, 40.0);
        let out = store.update(out.canvas, Some(0), &mk(Some(vec![r]), false));
        assert_eq!(store.totals.index_builds, 1, "the index was built again for a picture step");
        assert_eq!((out.work.rastered, out.work.sync), (1, 1), "{:?}", out.work);
        // A change of the list does.
        store.update(out.canvas, Some(0), &mk(Some(vec![r]), true));
        assert_eq!(store.totals.index_builds, 2);
    }

    /// The page has not changed for the whole quiet period, without waiting for it.
    fn pass_quiet(store: &mut TiledBase) {
        store.last_change = Instant::now() - store.quiet;
        store.hot.clear();
    }

    /// A page whose list changes at every paint, each time after a quiet period: `small` damage is a 64 px square that moves, else the
    /// whole page. Returns the store, the last list and the canvas after 30 changes.
    fn keep_changing(small: bool) -> (TiledBase, &'static [DisplayItem], Canvas, Vec<bool>) {
        let fonts: &'static FontContext = Box::leak(Box::new(FontContext::new()));
        let scale = 2.625f32;
        let size = (1080u32, 2400u32);
        let mut store = TiledBase::new();
        store.set_prepaint(true);
        store.use_pool = true;
        store.ahead = true;
        // Far more than a paint takes on a busy machine: only `pass_quiet` ends the period.
        store.set_quiet(std::time::Duration::from_secs(60));
        let mk = |x: f32| -> &'static [DisplayItem] {
            let mut v = items(90);
            v.push(DisplayItem::Rect { rect: Rect::new(x, 300.0, 60.0, 60.0), color: Color::rgb(230, 50, 50), radius: 0.0 });
            Box::leak(v.into_boxed_slice())
        };
        let input = |list: &'static [DisplayItem], damage: Option<Vec<Rect>>, changed: bool| Input { items: list, sticky: Vec::new(), fonts, scale, origin: (0, 0), size, background: Color::WHITE, list_paints_it: false, damage, focus_row: 900, view_rows: (0, 1800), scroll_dir: 0, list_changed: changed };
        let mut list = mk(100.0);
        let out = store.update(Canvas::new(size.0, size.1), None, &input(list, None, true));
        let mut canvas = out.canvas;
        let mut x = 100.0;
        let mut started = Vec::new();
        for _ in 0..30 {
            let old = x;
            x = 100.0 + ((x - 100.0 + 7.0) % 400.0);
            list = mk(x);
            let damage = if small { Rect::new(old.min(x) - 2.0, 298.0, (old - x).abs() + 64.0, 64.0) } else { Rect::new(0.0, 0.0, 1080.0, 2100.0) };
            pass_quiet(&mut store);
            let out = store.update(canvas, Some(0), &input(list, Some(vec![damage]), true));
            started.push(!store.batches.is_empty());
            canvas = out.canvas;
        }
        (store, list, canvas, started)
    }

    #[test]
    fn a_page_that_changes_everywhere_starts_no_background_work_until_it_is_quiet() {
        if RasterPool::global().threads() == 0 {
            return;
        }
        let (mut store, list, canvas, started) = keep_changing(false);
        assert!(started.iter().all(|s| !s) && store.retry_in().is_some(), "a batch was started for a list that keeps changing");
        // Quiet: the margin is rastered and ends equal to the whole paint of the last list.
        pass_quiet(&mut store);
        let fonts: &'static FontContext = Box::leak(Box::new(FontContext::new()));
        let scale = 2.625f32;
        let size = (1080u32, 2400u32);
        let (canvas, _) = settle_margin(&mut store, canvas, &|| Input { items: list, sticky: Vec::new(), fonts, scale, origin: (0, 0), size, background: Color::WHITE, list_paints_it: false, damage: Some(Vec::new()), focus_row: 900, view_rows: (0, 1800), scroll_dir: 0, list_changed: false });
        let whole = raster_whole(list, 1080, (2100.0 * scale) as u32, &TileView::new(scale), fonts);
        assert_eq!(canvas.data, window(&whole, (0, 0), size));
    }

    #[test]
    fn a_page_with_a_small_moving_part_fills_its_margin_while_it_changes() {
        if RasterPool::global().threads() == 0 {
            return;
        }
        let (mut store, list, canvas, started) = keep_changing(true);
        // The margin does not wait for quiet: a batch started at once, and tiles it had rastered from
        // older lists were kept where the damage did not touch them (the count of batches dropped
        // by list changes stays far below the number of changes).
        assert!(started[0], "no batch started for a page with small damage");
        let fonts: &'static FontContext = Box::leak(Box::new(FontContext::new()));
        let scale = 2.625f32;
        let size = (1080u32, 2400u32);
        let (canvas, _) = settle_margin(&mut store, canvas, &|| Input { items: list, sticky: Vec::new(), fonts, scale, origin: (0, 0), size, background: Color::WHITE, list_paints_it: false, damage: Some(Vec::new()), focus_row: 900, view_rows: (0, 1800), scroll_dir: 0, list_changed: false });
        // Whatever came from batches of older lists, the canvas is the last list's whole paint.
        let whole = raster_whole(list, 1080, (2100.0 * scale) as u32, &TileView::new(scale), fonts);
        assert_eq!(canvas.data, window(&whole, (0, 0), size));
    }

    /// Ten changes of a list, each with `damage` (CSS px at scale 1), seen by a 300 x 900 window at
    /// row `top` whose viewport is its rows 300 - 600. Returns the paints after which the margin
    /// tiles (rows 0 - 256 and 768 - 900 of the window) were in the background or had arrived, and
    /// how many of the two rows of them the last canvas shows as the whole paint does.
    fn changing_under(top: i32, damage: Rect) -> (usize, [bool; 2]) {
        let fonts: &'static FontContext = Box::leak(Box::new(FontContext::new()));
        let size = (300u32, 900u32);
        let list: &'static [DisplayItem] = Box::leak(items(90).into_boxed_slice());
        let mut store = TiledBase::new();
        store.set_prepaint(true);
        store.use_pool = true;
        store.ahead = true;
        let input = |damage: Option<Vec<Rect>>| Input { items: list, sticky: Vec::new(), fonts, scale: 1.0, origin: (0, top), size, background: Color::WHITE, list_paints_it: false, damage, focus_row: top + 450, view_rows: (top + 300, top + 600), scroll_dir: 1, list_changed: true };
        let mut canvas = store.update(Canvas::new(size.0, size.1), None, &input(None)).canvas;
        let mut busy_paints = 0;
        std::thread::sleep(QUIET);
        for _ in 0..10 {
            let out = store.update(canvas, Some(0), &input(Some(vec![damage])));
            canvas = out.canvas;
            busy_paints += usize::from(!store.batches.is_empty() || out.work.arrived > 0 || store.totals.arrived > 0);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let whole = raster_whole(list, 300, 2100, &TileView::new(1.0), fonts);
        let w = window(&whole, (0, top), size);
        let same = |a: usize, b: usize| canvas.data[a * 300..b * 300] == w[a * 300..b * 300];
        (busy_paints, [same(0, 256), same(768, 900)])
    }

    #[test]
    fn an_animation_scrolled_out_of_the_window_does_not_hold_the_margin_back() {
        if RasterPool::global().threads() == 0 {
            return;
        }
        // A large picture far above the window steps at every paint (more often than `QUIET`).
        let (paints, margin) = changing_under(1000, Rect::new(0.0, 0.0, 300.0, 600.0));
        assert!(paints >= 9 && margin == [true, true], "margin painted after {paints} of 10 changes: {margin:?}");
    }

    #[test]
    fn margin_tiles_an_animation_touches_are_not_rastered_at_every_step() {
        if RasterPool::global().threads() == 0 {
            return;
        }
        let fonts: &'static FontContext = Box::leak(Box::new(FontContext::new()));
        let size = (300u32, 900u32);
        let list: &'static [DisplayItem] = Box::leak(items(90).into_boxed_slice());
        let mut store = TiledBase::new();
        store.set_prepaint(true);
        store.use_pool = true;
        store.ahead = true;
        let input = |damage: Option<Vec<Rect>>| Input { items: list, sticky: Vec::new(), fonts, scale: 1.0, origin: (0, 0), size, background: Color::WHITE, list_paints_it: false, damage, focus_row: 450, view_rows: (300, 600), scroll_dir: 0, list_changed: true };
        let canvas = store.update(Canvas::new(size.0, size.1), None, &input(None)).canvas;
        std::thread::sleep(QUIET);
        let (mut canvas, _) = settle_margin(&mut store, canvas, &|| input(Some(Vec::new())));
        // A small part of the margin above the viewport steps, page and scroll at rest.
        let (mut arrived, mut started) = (0, 0);
        for _ in 0..20 {
            let out = store.update(canvas, Some(0), &input(Some(vec![Rect::new(20.0, 40.0, 60.0, 60.0)])));
            canvas = out.canvas;
            arrived += out.work.arrived;
            started += usize::from(!store.batches.is_empty());
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        assert_eq!((arrived, started), (0, 0), "the margin was rastered while it kept changing");
        assert!(store.retry_in().is_some(), "and nothing comes back for it");
        std::thread::sleep(QUIET);
        let (canvas, _) = settle_margin(&mut store, canvas, &|| input(Some(Vec::new())));
        assert_eq!(canvas.data, window(&raster_whole(list, 300, 2100, &TileView::new(1.0), fonts), (0, 0), size));
    }

    #[test]
    fn a_large_part_that_keeps_changing_leaves_the_rest_of_the_margin_to_be_rastered() {
        if RasterPool::global().threads() == 0 {
            return;
        }
        // The top 500 rows of the window change at every paint: a good part of the canvas.
        let (paints, margin) = changing_under(0, Rect::new(0.0, 0.0, 300.0, 500.0));
        assert!(paints >= 9, "no background work after {paints} of 10 changes");
        assert_eq!(margin, [false, true], "the untouched margin rows are painted, the changing ones wait for quiet");
    }

    #[test]
    fn margin_jobs_go_nearest_the_viewport_first_whatever_the_direction() {
        if RasterPool::global().threads() == 0 {
            return;
        }
        let fonts: &'static FontContext = Box::leak(Box::new(FontContext::new()));
        let size = (300u32, 2100u32);
        let list: &'static [DisplayItem] = Box::leak(items(90).into_boxed_slice());
        for dir in [1, -1] {
            let mut store = TiledBase::new();
            store.set_prepaint(true);
            store.use_pool = true;
            store.ahead = true;
            store.set_quiet(std::time::Duration::ZERO);
            let view = (900, 1200);
            let input = Input { items: list, sticky: Vec::new(), fonts, scale: 1.0, origin: (0, 0), size, background: Color::WHITE, list_paints_it: false, damage: None, focus_row: 1050, view_rows: view, scroll_dir: dir, list_changed: true };
            std::thread::sleep(std::time::Duration::from_millis(2));
            store.update(Canvas::new(size.0, size.1), None, &input);
            let dist = |t: &((i32, i32), bool)| {
                let (top, bottom) = (t.0 .1 * 256, t.0 .1 * 256 + 256);
                if top >= view.1 { top - view.1 } else { view.0 - bottom }
            };
            let tags: Vec<_> = store.batches.iter().flat_map(|b| b.tags.iter().copied()).collect();
            assert!(tags.len() > 4, "dir {dir}: {} tiles", tags.len());
            // The side the scroll goes to comes first, each side nearest first.
            let ahead_n = tags.iter().take_while(|t| (dir > 0) == (t.0 .1 * 256 >= view.1)).count();
            assert!(ahead_n > 0, "dir {dir}: the margin ahead is queued first");
            assert!(tags[..ahead_n].windows(2).all(|w| dist(&w[0]) <= dist(&w[1])), "dir {dir}: ahead tiles are not nearest first: {tags:?}");
            assert!(tags[ahead_n..].windows(2).all(|w| dist(&w[0]) <= dist(&w[1])), "dir {dir}: behind tiles are not nearest first: {tags:?}");
        }
    }

    #[test]
    fn the_budget_lets_go_of_tiles_behind_the_scroll_before_those_ahead_and_keeps_the_protected_rows() {
        let fonts = FontContext::new();
        let size = (300u32, 2100u32);
        let list: &'static [DisplayItem] = Box::leak(items(90).into_boxed_slice());
        let mut store = TiledBase::new();
        store.set_prepaint(false);
        let view = (900, 1200);
        let input = Input { items: list, sticky: Vec::new(), fonts: &fonts, scale: 1.0, origin: (0, 0), size, background: Color::WHITE, list_paints_it: false, damage: None, focus_row: 1050, view_rows: view, scroll_dir: 1, list_changed: true };
        store.update(Canvas::new(size.0, size.1), None, &input);
        let pixels = |s: &TiledBase| s.tiles.iter().filter(|(_, t)| matches!(t.content, Content::Pixels(_))).count();
        let before = pixels(&store);
        assert!(before >= 6, "{before} tiles with pixels");
        // Protect the viewport and 600 rows ahead; three tiles' pixels too many.
        store.set_limits(TILE_BYTES * (before - 3), Some((900, 1800)));
        store.enforce_budget(1050, 1);
        let dropped: Vec<(i32, i32)> = store.tiles.iter().filter(|(_, t)| matches!(t.content, Content::Dropped)).map(|(&k, _)| k).collect();
        assert_eq!(dropped.len(), 3, "{dropped:?}");
        // Tiles behind the scroll (above the viewport) went, none of the protected rows.
        assert!(dropped.iter().all(|k| k.1 * 256 + 256 <= 900), "tiles ahead or in view were let go: {dropped:?}");
        // Going the other way, the tiles below go first.
        let mut store = TiledBase::new();
        store.set_prepaint(false);
        store.update(Canvas::new(size.0, size.1), None, &Input { scroll_dir: -1, ..input });
        store.set_limits(TILE_BYTES * (before - 3), Some((300, 1200)));
        store.enforce_budget(1050, -1);
        let dropped: Vec<(i32, i32)> = store.tiles.iter().filter(|(_, t)| matches!(t.content, Content::Dropped)).map(|(&k, _)| k).collect();
        assert_eq!(dropped.len(), 3, "{dropped:?}");
        assert!(dropped.iter().all(|k| k.1 * 256 >= 1200), "behind a scroll up is below the viewport: {dropped:?}");
    }

    #[test]
    fn a_tile_over_the_budget_is_let_go_and_rastered_again_when_needed() {
        let fonts = FontContext::new();
        let size = (300u32, 700u32);
        let list: &'static [DisplayItem] = Box::leak(items(90).into_boxed_slice());
        let input = |origin: (i32, i32), damage| Input { items: list, sticky: Vec::new(), fonts: &fonts, scale: 1.0, origin, size, background: Color::WHITE, list_paints_it: false, damage, focus_row: origin.1, view_rows: (origin.1, origin.1 + size.1 as i32), scroll_dir: 0, list_changed: true };
        let whole = raster_whole(list, 300, 2100, &TileView::new(1.0), &fonts);
        let mut store = TiledBase::new();
        let out = store.update(Canvas::new(size.0, size.1), None, &input((0, 0), None));
        let mut canvas = out.canvas;
        // Let every pixel go: the canvas still shows them, and the tiles are valid.
        for t in store.tiles.values_mut() {
            if matches!(t.content, Content::Pixels(_)) {
                t.content = Content::Dropped;
            }
        }
        let out = store.update(canvas, Some(0), &input((0, 0), Some(Vec::new())));
        assert_eq!(out.work.rastered, 0);
        canvas = out.canvas;
        // Scrolling exposes rows of dropped tiles: they are rastered again.
        super::super::worker::shift_rows_for_tests(&mut canvas, 200);
        let out = store.update(canvas, Some(200), &input((0, 200), Some(Vec::new())));
        assert!(out.work.rastered > 0);
        assert_eq!(out.canvas.data, window(&whole, (0, 200), size));
    }

    #[test]
    fn pages_with_a_backdrop_or_a_3d_transform_are_painted_whole() {
        let plain = vec![DisplayItem::Rect { rect: Rect::new(0.0, 0.0, 10.0, 10.0), color: Color::BLACK, radius: 0.0 }];
        assert!(!needs_whole_paint(&plain));
        let backdrop = vec![DisplayItem::Isolated { bounds: Rect::new(0.0, 0.0, 10.0, 10.0), items: vec![DisplayItem::BackdropFilter { rect: Rect::new(0.0, 0.0, 10.0, 10.0), radii: rabbithole_engine::gfx::Radii::default(), filters: Vec::new(), svg: None }] }];
        assert!(needs_whole_paint(&backdrop));
    }
}
