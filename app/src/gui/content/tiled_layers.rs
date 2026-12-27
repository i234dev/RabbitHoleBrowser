//! The tiled fixed, sticky and scrolling layers of the page (`RH_TILES=1`,
//! off with `RH_TILES_NO_LAYERS=1`).
//!
//! The layer plan splits the display list into runs that move differently
//! while the UI scrolls: viewport-fixed boxes, sticky boxes and the document
//! content painted above them. Each run is a transparent layer, cut into
//! 256 x 256 device pixel tiles of premultiplied ARGB:
//!
//! * a fixed run lives on a grid of viewport pixels and never moves;
//! * a scrolling run (document content above a fixed or sticky run) lives
//!   on the page's grid, like the base;
//! * a sticky run lives on the page's grid as painted at one scroll
//!   position. The box moves by the change of its displacement: tiles are
//!   kept and the window the frame shows slides over the grid (the box is
//!   painted again only when the move is not a whole number of device
//!   pixels at the same sub-pixel phase).
//!
//! Damage is per run: the run's items are compared with the ones the tiles
//! were rastered from and only the tiles the difference touches are
//! rastered again, so a change inside a whole-page fixed wrapper costs the
//! tiles it touches, not the layer. Tiles nothing can reach are empty and
//! cost no raster; tiles an opaque rectangle covers cost one raster.
//!
//! A tile is rastered over black and over white (see
//! `rabbithole_layout::paint::raster_layer_pixels`): the canvas has no alpha
//! channel and every primitive blends into it, so a direct premultiplied
//! raster would be a second implementation of all of them.

use super::tiled_scrollers::{scroll_diff, split_run, Piece, ScrollerPiece};
use super::tiles::{LayerInfo, LayerProps, TileBuf, TileData, TileKey, TileLayerKind, TileUpdate, TILE_BYTES};
use rabbithole_engine::gfx::{Canvas, FontContext, Rect};
use rabbithole_engine::UnderItems;
use rabbithole_engine::layout::display_list::StickyAnchor;
use rabbithole_engine::layout::paint::parallel::{raster_tiles, OwnedSource, TileJob, TileSource};
use rabbithole_engine::layout::paint::pool::{Priority, RasterPool};
use rabbithole_engine::layout::paint::{
    MAX_LIVE_PIXELS,
    live_parts, live_sticky, live_sticky_box, LiveBackdrop,
    layer_tile_is_blank, raster_tile_indexed, sticky_shift, LayerMotion, LayerTile, PageLayer, TileRect, TileRef, TileView, TILE_SIZE,
};
use rabbithole_engine::layout::DisplayList;
use rabbithole_engine::layout::{items_damage, AnimatedRun, DisplayItem, ItemIndex, LayerKind, ScrollerSpan, StickyPatch};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

const TS: i32 = TILE_SIZE as i32;
/// Antialiasing and glyph overhang added around damage before it is mapped to tiles.
const DAMAGE_MARGIN: i64 = 2;
/// Tiles of all layers past which the page is not tiled this way. (A count of
/// the tiles that could hold ink, not of the ones that do: most are empty.)
const MAX_TILES: usize = 4096;
/// Pixel bytes of the tiles of all layers one tab keeps (tiles of one colour and empty tiles
/// are free). Past it the tiles far from the viewport are let go of; when what is near does not
/// fit either, the layers are painted the old way for a while. On Android a frame lists
/// the base's tiles and these: together they must fit the 192 slots of a
/// tab's tile grants ([`share_pixels`]), and the tiles the UI process copies count against its
/// snapshot budget.
#[cfg(target_os = "android")]
const MAX_PIXEL_BYTES: usize = 16 << 20;
#[cfg(not(target_os = "android"))]
const MAX_PIXEL_BYTES: usize = usize::MAX;
/// Paints a page that went over the budget is declined before the layers try again.
const DECLINE_PAINTS: u32 = 120;
/// Tiles of the sticky boxes of one page that are painted whole, wherever the page is.
const WHOLE_STICKY_TILES: i32 = 24;
/// Plans over the budget remembered.
const DECLINED_PLANS: usize = 4;

/// The kinds of a plan's runs: another plan may fit where this one did not (an animation that
/// starts or ends moves the whole page from the base to a layer and back).
fn shape(runs: &[(LayerKind, Range<usize>)]) -> Vec<u8> {
    runs.iter().map(|(k, _)| match k {
        LayerKind::Scroll => 0, LayerKind::Fixed => 1, LayerKind::FixedBackdrop => 2,
        LayerKind::Sticky(_) => 3, LayerKind::StickyBackdrop(_) => 4, LayerKind::Animated(_) => 5,
    }).collect()
}

/// Plans that went over the budget, and the paints each is still declined for.
#[derive(Default)]
struct Declined(Vec<(Vec<u8>, u32)>);

impl Declined {
    fn add(&mut self, shape: Vec<u8>) {
        self.0.retain(|(s, _)| *s != shape);
        if self.0.len() == DECLINED_PLANS { self.0.remove(0); }
        self.0.push((shape, DECLINE_PAINTS));
    }

    fn has(&self, shape: &[u8]) -> bool {
        self.0.iter().any(|(s, _)| s == shape)
    }

    /// Is this paint of `shape` declined? Counts it.
    fn holds(&mut self, shape: &[u8]) -> bool {
        let Some(i) = self.0.iter().position(|(s, _)| s == shape) else { return false };
        self.0[i].1 -= 1;
        if self.0[i].1 == 0 { self.0.remove(i); }
        true
    }
}

#[cfg(test)]
mod far_scroller_tests {
    use super::*;
    use rabbithole_engine::gfx::Color;

    #[test]
    fn a_scroller_outside_the_canvas_does_not_make_the_others_raster_again() {
        let rect = |r: Rect| DisplayItem::Rect { rect: r, color: Color::rgb(200, 10, 10), radius: 0.0 };
        // A header, a scroller at 3000 px and what follows it.
        let clip = Rect::new(0.0, 3000.0, 300.0, 200.0);
        let page = |scrolled: f32| (
            vec![
                rect(Rect::new(10.0, 10.0, 200.0, 40.0)),
                DisplayItem::PushClip(clip),
                rect(Rect::new(20.0 - scrolled, 3020.0, 900.0, 100.0)),
                DisplayItem::PopClip,
                rect(Rect::new(10.0, 3300.0, 200.0, 40.0)),
            ],
            [ScrollerSpan { id: 7, item: 1, end: 3, clip, offset: (scrolled, 0.0) }],
        );
        let fonts = FontContext::new();
        let mut layers = TiledLayers::new(Default::default());
        layers.scrollers = true;
        let paint = |layers: &mut TiledLayers, scrolled: f32, y: i32| {
            let (items, scrollers) = page(scrolled);
            let runs = [(LayerKind::Scroll, 0..items.len())];
            let mut work = LayerWork::default();
            let frames = layers.update(&LayerInput {
                items: &items, sticky: &[], runs: &runs, fonts: &fonts, font_generation: (0, 0), scale: 1.0, viewport_dev: (400, 600),
                canvas: Window { origin: (0, y), size: (400, 1000) }, scrollers: &scrollers, animated: None, content: (400.0, 5000.0), min_scroll_x: 0.0,
                page_scroll: (0.0, y as f32), viewport_css: (400.0, 600.0), backdrops: false, gpu: false, cpu_parts: Vec::new(),
            }, &mut work);
            (work.rastered + work.empty, work.reused, frames.iter().any(|f| layers.runs[f.run].scroller.is_some()))
        };
        let first = paint(&mut layers, 0.0, 0);
        assert!(first.0 > 0 && !first.2, "{first:?}");
        assert_eq!(paint(&mut layers, 0.0, 0), (0, first.0, false), "the same page again");
        // Scrolled by a script while nobody sees it.
        assert_eq!(paint(&mut layers, 40.0, 0), (0, first.0, false));
        // In the canvas it is rastered as it is now, and gone from it again it leaves nothing.
        let mut new = TiledLayers::new(Default::default());
        new.scrollers = true;
        let shown = paint(&mut layers, 40.0, 2800);
        assert!(shown.2);
        assert_eq!(shown.0 + shown.1, paint(&mut new, 40.0, 2800).0);
        assert_eq!(paint(&mut layers, 40.0, 2800).0, 0);
        assert!(!paint(&mut layers, 40.0, 0).2);
        assert!(paint(&mut layers, 40.0, 2800).2);
    }
}

#[cfg(test)]
mod declined_tests {
    use super::*;

    #[test]
    fn layers_of_two_viewports_fit_beside_a_base_that_shows_its_own() {
        for (w, h) in [(1080, 1692), (1080, 1800), (1080, 2076), (1200, 2300)] {
            let shown = super::super::tiled::shown_bytes(w, h);
            let limit = share_pixels(shown);
            let rows = |h: u32| h.div_ceil(TILE_SIZE) as usize + 1;
            assert!(limit >= w.div_ceil(TILE_SIZE) as usize * rows(2 * h) * TILE_BYTES, "{w}x{h}: {} MB", limit >> 20);
            assert!(shown + limit <= SLOT_PIXELS, "{w}x{h}");
        }
    }

    #[test]
    fn a_plan_over_the_budget_does_not_keep_another_from_being_tried() {
        let mut d = Declined::default();
        let runs = |kinds: &[LayerKind]| shape(&kinds.iter().map(|k| (*k, 0..1)).collect::<Vec<_>>());
        let (moving, still) = (runs(&[LayerKind::Animated(0), LayerKind::Scroll, LayerKind::Fixed]), runs(&[LayerKind::Fixed, LayerKind::Scroll]));
        d.add(moving.clone());
        assert!(!d.holds(&still) && d.has(&moving));
        for _ in 0..DECLINE_PAINTS { assert!(d.holds(&moving)); }
        assert!(!d.holds(&moving), "tried again after a while");
        for i in 0..20u8 { d.add(vec![i]); }
        assert_eq!(d.0.len(), DECLINED_PLANS);
        assert!(d.has(&[19]) && !d.has(&[0]));
    }
}

/// Most of the viewport (percent) the boxes the browser's CPU filters for each picture may cover.
const MAX_LIVE_PERCENT: u64 = 40;
/// The same where they are only sometimes the CPU's: one over the whole viewport besides those
/// (a dialog), which is still less work for the CPU there than a paint of the page here.
const MAX_SHARED_PERCENT: u64 = 100 + MAX_LIVE_PERCENT;

/// Does a GPU draw what is around the boxes of a page, in the browser? (`embedded`: the document
/// is in a frame, which the CPU always draws.)
pub(super) fn gpu_draws(embedded: bool) -> bool {
    #[cfg(test)]
    let android = GPU_TEST.load(Ordering::Relaxed) == 1;
    #[cfg(not(test))]
    let android = cfg!(target_os = "android");
    android && !embedded
}

#[cfg(test)]
static GPU_TEST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(cfg!(target_os = "android") as u8);

/// Tests: does a GPU draw the window of pages painted from now on (`None`: as on this platform)?
#[cfg(test)]
pub(super) fn set_gpu_test_override(draws: Option<bool>) {
    GPU_TEST.store(draws.unwrap_or(cfg!(target_os = "android")) as u8, Ordering::Relaxed);
}

/// Something in the page that the CPU draws even then (a frame of another site, a video), in CSS
/// px of the page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum CpuPart {
    Page(Rect),
    /// It stays in the viewport, there.
    Fixed(Rect),
    /// It moves in some other way.
    Anywhere,
}

/// Device pixels filtered for one picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Work {
    all: u64,
    /// Those the CPU may have to do: a box is its work while it draws any part of what is below.
    shared: u64,
    /// Those only the CPU does.
    cpu: u64,
}

impl Work {
    /// Of `boxes`, each with where it lies in the viewport (device px).
    fn of<'a>(boxes: impl Iterator<Item = (&'a LiveBackdrop, Rect)>, input: &LayerInput) -> Work {
        boxes.fold(Work::default(), |w, (b, at)| {
            let n = b.pixels(input.scale);
            let gpu = input.gpu && b.gpu_blur(b.w.min(b.h), input.scale).is_some();
            let alone = gpu && !input.meets_cpu_part(b, at);
            Work { all: w.all + n, shared: w.shared + if alone { 0 } else { n }, cpu: w.cpu + if gpu { 0 } else { n } }
        })
    }

    /// Most of it for a page in a viewport of `size` device px: below what the browser refuses.
    fn room(size: (u32, u32)) -> Work {
        let view = size.0 as u64 * size.1 as u64;
        Work { all: MAX_LIVE_PIXELS, shared: view * MAX_SHARED_PERCENT / 100, cpu: view * MAX_LIVE_PERCENT / 100 }
    }

    /// What is left after `other`, when it fits.
    fn less(self, other: Work) -> Option<Work> {
        Some(Work { all: self.all.checked_sub(other.all)?, shared: self.shared.checked_sub(other.shared)?, cpu: self.cpu.checked_sub(other.cpu)? })
    }
}

/// Layers (plan runs and scrollers cut out of them) of one page.
pub(super) const MAX_PIECES: usize = 48;
/// Largest distance, in device px, of a scroller's contents from the position
/// its tiles were rastered at: a scroller that moved further is rastered again.
const MAX_SLIDE: i32 = 1 << 17;
/// How far from a whole device pixel a scroll step may be and still slide the tiles.
const PHASE_TOL: f32 = 0.01;

#[derive(Clone)]
enum Content {
    Empty,
    Solid(u32),
    Pixels(Arc<Vec<u32>>),
    /// Let go of for the budget (far from the viewport): rastered again when the viewport comes near.
    Dropped,
}

#[derive(Clone)]
struct Tile {
    gen: u64,
    content: Content,
    /// The part of the tile (grid px: x0, y0, x1, y1) that was rastered from
    /// every item that can reach it. A scroller's tile is rastered from a
    /// list that lacks what the page cut away (items outside the page), so
    /// only that part may be shown later, when the window slides over it.
    valid: [i32; 4],
}

/// What one update did, for the counters.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct LayerWork {
    /// Tiles rastered (not empty, not reused).
    pub rastered: u32,
    /// Tiles of the windows that kept their raster.
    pub reused: u32,
    /// Tiles nothing can reach (no raster).
    pub empty: u32,
    pub raster_ns: u64,
    /// Runs with any tile rastered.
    pub runs_rastered: u32,
}

/// Where a sticky run's tiles were rastered: the state its items carry.
#[derive(Clone, Copy, PartialEq)]
struct StickyBase {
    patch: StickyPatch,
    viewport: (f32, f32),
    at: (f32, f32),
    shift: (f32, f32),
}

/// What the window of the tiles is made of (a change drops the tiles).
#[derive(Clone, Copy, PartialEq)]
struct RunKey {
    kind: u8,
    width: u32,
    scale: f32,
    fonts: (u64, u64),
}

struct Run {
    kind: LayerKind,
    key: RunKey,
    /// The items the tiles were rastered from (a sticky run: with the
    /// displacement it was rastered at).
    items: Arc<Vec<DisplayItem>>,
    index: Option<Arc<ItemIndex>>,
    tiles: HashMap<(i32, i32), Tile>,
    base: Option<StickyBase>,
    /// The layer as `PageLayer` bands, kept while nothing changed.
    page_layer: Option<(Arc<PageLayer>, PageKey)>,
    /// Tiles of this run were rastered since `page_layer` was made.
    version: u64,
    /// Is it a scroller cut out of a plan run?
    cut: bool,
    /// That scroller (its items hold its contents); none while it is outside the canvas.
    scroller: Option<ScrollerRun>,
    /// A fixed run that reads what is below it: what it read, and what it gave.
    backdrop: Option<(Vec<u32>, PageLayer)>,
    /// The box the compositor filters below this layer.
    live: Option<Arc<LiveBackdrop>>,
    /// Its window is all it paints.
    whole: bool,
    /// A sticky run's box of that kind, and the items it was found for.
    filtered: Option<Filtered>,
}

/// The box a sticky run filters, on the grid of the run's tiles.
struct Filtered {
    over: Arc<Vec<DisplayItem>>,
    filter: DisplayItem,
    found: Option<((i32, i32), LiveBackdrop)>,
}

/// Where a scroller's tiles were rastered.
#[derive(Clone, Copy)]
struct ScrollerRun {
    /// The scroll offset (CSS px) the tiles' grid is anchored at.
    base: (f32, f32),
    /// The offset of the items the run holds.
    at: (f32, f32),
    /// The scroller's items inside the run's items.
    inner: (usize, usize),
}

#[derive(Clone, Copy, PartialEq)]
struct PageKey {
    version: u64,
    origin: (i32, i32),
    size: (u32, u32),
    offset: (i32, i32),
    motion: LayerMotion,
}

/// The window of a run that a frame shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Window {
    /// Grid position of the window's top-left corner.
    pub origin: (i32, i32),
    pub size: (u32, u32),
}

/// (`RH_TILES_NO_LIVEBLUR=1`: the page's thread paints what is below such a box, as it was then.)
fn live_backdrops_on() -> bool {
    rabbithole_engine::tiles::feature("LIVEBLUR")
}

pub(super) struct TiledLayers {
    runs: Vec<Run>,
    /// Numbers the tiles, with one counter for all the layers of the tab's
    /// frames: no number is ever used twice, so a receiver that keeps tiles by
    /// key and generation is never fooled by a layer that changed kind.
    gen: Arc<AtomicU64>,
    pub totals: LayerWork,
    /// Are the scrollers layers of their own? Read once, as the worker starts: a plan whose
    /// pieces change under the tiles starts them over.
    scrollers: bool,
    /// Most pixel bytes the tiles of all runs may hold.
    limit: usize,
    /// The last update left more than `limit` bytes (until the next reset).
    over: bool,
    /// The plans that went over the budget.
    declined: std::cell::RefCell<Declined>,
    /// What is left of [`WHOLE_STICKY_TILES`] in this update.
    whole_room: i32,
    /// The shape of the plan last updated.
    shape: Vec<u8>,
    /// The parts of the runs that read what is below them, as last cut.
    live: Vec<LiveRun>,
}

/// A fixed run cut for a compositor that filters what is below it by itself.
struct LiveRun {
    items: Vec<DisplayItem>,
    key: RunKey,
    height: u32,
    /// `None`: it has an effect only a paint of the frame below it can give.
    parts: Option<LiveParts>,
}

/// The items of each part, and the box filtered below it.
type LiveParts = Vec<(Vec<DisplayItem>, Option<Arc<LiveBackdrop>>)>;

/// The inputs of one paint.
pub(super) struct LayerInput<'a> {
    /// The page's display list items and its page-scrolled sticky boxes.
    pub items: &'a [DisplayItem],
    pub sticky: &'a [StickyPatch],
    pub runs: &'a [(LayerKind, Range<usize>)],
    pub fonts: &'a FontContext,
    pub font_generation: (u64, u64),
    pub scale: f32,
    /// Device size of the viewport (the window of a fixed run).
    pub viewport_dev: (u32, u32),
    /// The page canvas' window on the page's grid.
    pub canvas: Window,
    /// The scroll containers of the display list (the plan's runs are cut around them).
    pub scrollers: &'a [ScrollerSpan],
    /// The animated runs of the display list, when a compositor shows the
    /// page: a plan run `Animated(n)` is then rastered once from the neutral
    /// items of `animated[n]` and carries the run's transform and opacity as
    /// [`LayerProps`]. `None`: such a run is painted as it is, like a scrolling run.
    pub animated: Option<&'a [AnimatedRun]>,
    /// The size of the document (CSS px): what the list's items are culled against.
    pub content: (f32, f32),
    /// The document's left edge (CSS px, 0 or negative).
    pub min_scroll_x: f32,
    /// Page scroll and viewport in CSS px (a sticky box's place).
    pub page_scroll: (f32, f32),
    pub viewport_css: (f32, f32),
    /// Can a fixed run read what is below it from the tiles of the frame ([`TiledLayers::fill_backdrop`])?
    pub backdrops: bool,
    /// Does a GPU filter what it can of what is below its boxes, but where it meets `cpu_parts`?
    pub gpu: bool,
    pub cpu_parts: Vec<CpuPart>,
}

impl LayerInput<'_> {
    /// The rows of the page (device px) the viewport shows.
    fn view_rows(&self) -> (i32, i32) {
        let top = (self.page_scroll.1 * self.scale).round() as i32;
        (top, top + self.viewport_dev.1 as i32)
    }

    /// How far rows `top..bottom` of the page (device px) are from the viewport.
    fn distance(&self, top: i32, bottom: i32) -> i32 {
        let (a, b) = self.view_rows();
        (a - bottom).max(top - b).max(0)
    }

    /// Can a scroll of the page bring something the CPU draws to box `b`, at `at` in the viewport
    /// (device px)?
    fn meets_cpu_part(&self, b: &LiveBackdrop, at: Rect) -> bool {
        let blur: f32 = b.filters.iter().map(|f| if let rabbithole_engine::style::FilterOp::Blur(v) = f { v * self.scale } else { 0.0 }).sum();
        // (And a pixel for places that are not whole.)
        let near = at.inset(-blur - 1.0, -blur - 1.0, -blur - 1.0, -blur - 1.0);
        let most = |content: f32, view: f32| (content - view).max(0.0);
        let (right, down) = (most(self.content.0, self.viewport_css.0), most(self.content.1, self.viewport_css.1));
        self.cpu_parts.iter().any(|part| {
            let r = match *part {
                CpuPart::Anywhere => return true,
                CpuPart::Fixed(r) => r,
                // All the places it has as the page scrolls from one end to the other.
                CpuPart::Page(r) => Rect::new(r.x - right, r.y - down, r.w + right - self.min_scroll_x.min(0.0), r.h + down),
            };
            !Rect::new(r.x * self.scale, r.y * self.scale, r.w * self.scale, r.h * self.scale).intersect(&near).is_empty()
        })
    }

    /// Tiles nearer to the viewport than this are never let go of.
    fn near(&self) -> i32 {
        (self.viewport_dev.1 as i32 / 2).max(TS)
    }
}

/// Most pixel bytes the layers' tiles may hold beside a base that needs `base` bytes, and the most
/// the base may then hold: the frame's tiles must fit a tab's slots, less a few that change hands.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn share_pixels(base: usize) -> usize {
    SLOT_PIXELS.saturating_sub(base).clamp(16 << 20, 36 << 20)
}

/// Pixel bytes of the slots a tab's frame can fill.
pub(super) const SLOT_PIXELS: usize = 46 << 20;

/// One run after an update: what a frame needs of it.
#[derive(Clone)]
pub(super) struct RunFrame {
    /// The run (a plan run or a scroller cut out of one) the layer shows.
    pub run: usize,
    pub kind: TileLayerKind,
    pub window: Window,
    /// Where the window's corner lies on the frame (device px): zero for a
    /// run's own window, the scroller's box for a scroller.
    pub offset: (i32, i32),
    pub sticky: Option<StickyAnchor>,
    pub motion: LayerMotion,
    /// An `Animated` layer's properties at this paint, and its index in the display list's animated runs.
    pub props: Option<LayerProps>,
    pub animated: Option<usize>,
}

/// Why the page cannot be tiled this way.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decline {
    Kind,
    Whole,
    Anchor,
    Size,
    /// The last paint held more pixels than the budget allows.
    Budget,
}

impl TiledLayers {
    /// `gen`: the counter the tiles take their numbers from.
    pub fn new(gen: Arc<AtomicU64>) -> TiledLayers {
        TiledLayers { runs: Vec::new(), gen, totals: LayerWork::default(), scrollers: scrollers_on(), limit: pixel_limit(), over: false, declined: Default::default(), whole_room: 0, shape: Vec::new(), live: Vec::new() }
    }

    pub fn reset(&mut self) {
        self.runs.clear();
        self.over = false;
    }

    /// Is `runs` a plan of the shape last updated?
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn same_shape(&self, runs: &[(LayerKind, Range<usize>)]) -> bool {
        shape(runs) == self.shape
    }

    /// Bytes of the pixels the tiles of all runs hold now.
    pub fn pixel_bytes(&self) -> usize {
        self.runs.iter().flat_map(|r| r.tiles.values()).filter(|t| matches!(t.content, Content::Pixels(_))).count() * TILE_BYTES
    }

    /// Did the last update leave more pixels than the budget allows? The tiles
    /// are dropped and the layers declined for a while (`check` says `Budget`),
    /// so the page is painted the old way.
    pub fn over_budget(&mut self) -> bool {
        if !self.over && self.pixel_bytes() > self.limit {
            #[cfg(target_os = "android")]
            crate::gui::memlog::log_line(&format!("layers over the budget: {} KiB of {} KiB; runs {:?}", self.pixel_bytes() >> 10, self.limit >> 10, self.runs.iter().map(|r| (r.kind, r.whole, r.tiles.values().filter(|t| matches!(t.content, Content::Pixels(_))).count())).collect::<Vec<_>>()));
            self.over = true;
            self.declined.borrow_mut().add(self.shape.clone());
        }
        if self.over {
            self.runs.clear();
        }
        self.over
    }

    /// Counts the tiles rastered: it differs between two calls when a tile
    /// of any run changed.
    pub fn generation(&self) -> u64 {
        self.gen.load(Ordering::SeqCst)
    }

    fn next_gen(gen: &AtomicU64) -> u64 {
        gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Most pixel bytes the tiles may hold from now on (a test's own limit stays).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn set_limit(&mut self, bytes: usize) {
        if LIMIT_TEST.load(Ordering::Relaxed) == 0 {
            self.limit = bytes;
        }
    }

    /// Can the plan's runs be tiled? (Backdrop runs, 3D planes and anchors
    /// that cannot be described are painted the old way.)
    pub fn check(&self, input: &LayerInput) -> Result<(), Decline> {
        if self.declined.borrow_mut().holds(&shape(input.runs)) { return Err(Decline::Budget); }
        self.fits(input)
    }

    /// Like [`TiledLayers::check`], without counting a paint of a declined page.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn would_take(&self, input: &LayerInput) -> bool {
        !self.declined.borrow().has(&shape(input.runs)) && self.fits(input).is_ok()
    }

    fn fits(&self, input: &LayerInput) -> Result<(), Decline> {
        let mut tiles = 0usize;
        for (kind, range) in input.runs {
            match kind {
                LayerKind::Fixed | LayerKind::Scroll => {}
                LayerKind::StickyBackdrop(_) if !input.backdrops || !live_backdrops_on() || live_sticky(&input.items[range.clone()]).is_none() => return Err(Decline::Kind),
                LayerKind::Sticky(n) | LayerKind::StickyBackdrop(n) => {
                    let Some(p) = input.sticky.get(*n) else { return Err(Decline::Anchor) };
                    if p.port.is_some() || p.viewport_anchor(input.viewport_css).is_none() || !matches!(input.items.get(range.start), Some(DisplayItem::PushTransform(_))) {
                        return Err(Decline::Anchor);
                    }
                }
                // (Filled once the frame below it is there; its effects need no tile of their own.)
                LayerKind::FixedBackdrop if input.backdrops => {}
                LayerKind::FixedBackdrop => return Err(Decline::Kind),
                // (An animated run a compositor cannot move is painted as it is, like a scrolling run.)
                LayerKind::Animated(_) => {}
            }
            if !matches!(kind, LayerKind::FixedBackdrop | LayerKind::StickyBackdrop(_)) && super::tiled::needs_whole_paint(&input.items[range.clone()]) {
                return Err(Decline::Whole);
            }
            let (w, h) = if matches!(kind, LayerKind::Fixed | LayerKind::FixedBackdrop) { input.viewport_dev } else { input.canvas.size };
            // A scroller cut out of the run is a layer of its own (the window of the run at most, twice more for the pieces around it).
            let cuts = if self.scrollers { input.scrollers.iter().filter(|s| s.item >= range.start && s.end < range.end).map(|s| s.id).collect::<std::collections::HashSet<_>>().len().min(8) } else { 0 };
            tiles += ((w as usize).div_ceil(TILE_SIZE as usize) + 1) * ((h as usize).div_ceil(TILE_SIZE as usize) + 1) * (1 + 2 * cuts);
        }
        if tiles > MAX_TILES {
            return Err(Decline::Size);
        }
        Ok(())
    }

    /// Bring every run's tiles up to date. Returns, per layer, its window
    /// and motion; the tiles are read with [`TiledLayers::updates`] and
    /// [`TiledLayers::page_layer`]. A plan run that holds scrollers is cut
    /// into pieces (the scrollers and what is around them), each of them a
    /// run of its own.
    pub fn update(&mut self, input: &LayerInput, work: &mut LayerWork) -> Vec<RunFrame> {
        self.shape = shape(input.runs);
        self.whole_room = WHOLE_STICKY_TILES;
        let cut = self.scrollers && !input.scrollers.is_empty();
        let mut pieces: Vec<Piece> = Vec::with_capacity(input.runs.len());
        let mut live = Vec::new();
        // What the browser may filter for one picture of the page.
        let mut room = Work::room(input.viewport_dev);
        // By piece: the filter of a sticky run, and its place among the items.
        let mut filters: Vec<Option<(usize, DisplayItem)>> = Vec::new();
        // By piece: the animation a compositor moves it by. (Another run may be cut into many pieces.)
        let mut props: Vec<Option<(usize, LayerProps)>> = Vec::new();
        for (n, (kind, range)) in input.runs.iter().enumerate() {
            let items = &input.items[range.clone()];
            if let (LayerKind::Animated(k), Some(runs)) = (kind, input.animated) {
                // Rastered without the transform and opacity the compositor applies.
                if let (Some(run), Some(values)) = (runs.get(*k), animated_props(input, runs, *k, range)) {
                    props.resize(pieces.len(), None);
                    props.push(Some((*k, values)));
                    pieces.push(Piece { kind: *kind, items: std::borrow::Cow::Owned(run.neutral_items(input.items)), scroller: None, live: None });
                    continue;
                }
            }
            if *kind == LayerKind::FixedBackdrop {
                let left = MAX_PIECES.saturating_sub(pieces.len() + (input.runs.len() - n - 1));
                let parts = self.live_run(items, input, &mut live).filter(|p| p.len() <= left);
                if let Some((parts, rest)) = parts.and_then(|p| Some((p, room.less(Work::of(p.iter().filter_map(|p| p.1.as_deref()).map(|b| (b, b.rect((0, 0)))), input))?))) {
                    room = rest;
                    pieces.extend(parts.iter().map(|(items, live)| Piece { kind: LayerKind::Fixed, items: std::borrow::Cow::Owned(items.clone()), scroller: None, live: live.clone() }));
                    continue;
                }
            }
            if let (LayerKind::StickyBackdrop(n), Some(at)) = (kind, live_sticky(items)) {
                // (Its filter is the compositor's; the rest is a sticky run like any other.)
                let mut over = items.to_vec();
                let filter = over.remove(at);
                filters.resize(pieces.len(), None);
                filters.push(Some((at, filter)));
                pieces.push(Piece { kind: LayerKind::Sticky(*n), items: std::borrow::Cow::Owned(over), scroller: None, live: None });
                continue;
            }
            if cut && *kind != LayerKind::FixedBackdrop {
                // Room for this run's pieces, leaving one for each run after it.
                let left = MAX_PIECES.saturating_sub(pieces.len() + (input.runs.len() - n - 1));
                pieces.extend(split_run(*kind, items, range.start, input.scrollers, left.max(1)));
            } else {
                pieces.push(Piece { kind: *kind, items: std::borrow::Cow::Borrowed(items), scroller: None, live: None });
            }
        }
        self.live = live;
        // Runs are matched by position and kind; any other plan starts over. (A scroller far from
        // the viewport is in the plan too: with one, no paint kept a tile of the last.)
        let same_plan = self.runs.len() == pieces.len() && self.runs.iter().zip(&pieces).all(|(r, p)| r.kind == p.kind && r.cut == p.scroller.is_some());
        if !same_plan {
            self.runs.clear();
        }
        let mut frames = Vec::with_capacity(pieces.len());
        for (i, piece) in pieces.into_iter().enumerate() {
            if self.runs.len() <= i {
                self.runs.push(Run { kind: piece.kind, key: RunKey { kind: 255, width: 0, scale: 0.0, fonts: (0, 0) }, items: Arc::default(), index: None, tiles: HashMap::new(), base: None, page_layer: None, version: 0, cut: piece.scroller.is_some(), scroller: None, backdrop: None, live: None, whole: false, filtered: None });
            }
            self.runs[i].live = piece.live;
            let f = match piece.scroller {
                Some(sc) => self.update_scroller(i, piece.items, sc, input, work),
                None if piece.kind == LayerKind::FixedBackdrop => Some(self.update_backdrop(i, &piece.items, input)),
                None => {
                    let mut f = self.update_run(i, piece.kind, &piece.items, filters.get(i).and_then(Option::as_ref), input, work);
                    if let Some((at, filter)) = filters.get_mut(i).and_then(Option::take) { self.place_filter(i, at, filter, &f, input); }
                    if let Some((n, values)) = props.get(i).copied().flatten() {
                        f.kind = TileLayerKind::Animated;
                        f.props = Some(values);
                        f.animated = Some(n);
                    }
                    Some(f)
                }
            };
            frames.extend(f);
        }
        // The boxes of sticky runs are known only now: past what is left, the page paints them.
        // (They move over the viewport.)
        let view = Rect::new(0.0, 0.0, input.viewport_dev.0 as f32, input.viewport_dev.1 as f32);
        let stuck = Work::of(self.runs.iter().filter(|r| r.filtered.is_some()).filter_map(|r| r.live.as_deref()).map(|b| (b, view)), input);
        if room.less(stuck).is_none() {
            self.over = true;
            self.declined.borrow_mut().add(self.shape.clone());
        }
        self.let_go_far(&frames, input);
        self.totals.rastered += work.rastered;
        self.totals.reused += work.reused;
        self.totals.empty += work.empty;
        self.totals.raster_ns += work.raster_ns;
        self.totals.runs_rastered += work.runs_rastered;
        frames
    }

    /// The box sticky run `i` filters, for its window in `f`.
    fn place_filter(&mut self, i: usize, at: usize, filter: DisplayItem, f: &RunFrame, input: &LayerInput) {
        let run = &mut self.runs[i];
        let known = run.filtered.as_ref().is_some_and(|k| Arc::ptr_eq(&k.over, &run.items) && DisplayList::same_fixed_items(std::slice::from_ref(&k.filter), std::slice::from_ref(&filter)));
        if !known {
            // (As its tiles were rastered: what moves the run since moves the box with them.)
            let mut items = run.items.to_vec();
            items.insert(at, filter.clone());
            let shift = run.base.map_or((0.0, 0.0), |b| b.shift);
            run.filtered = Some(Filtered { over: run.items.clone(), filter, found: live_sticky_box(&items, at, shift, input.scale, input.fonts) });
        }
        let found = run.filtered.as_ref().and_then(|k| k.found.as_ref());
        run.live = found.and_then(|((x, y), b)| b.placed((x - f.window.origin.0, y - f.window.origin.1), f.window.size)).map(Arc::new);
    }

    /// The parts of a fixed run that reads what is below it, when the compositor can filter that
    /// itself. (Boxes that cover much of the viewport together are left to the paint: filtering
    /// them for each picture on the screen would cost more than the picture.)
    fn live_run<'a>(&mut self, items: &[DisplayItem], input: &LayerInput, kept: &'a mut Vec<LiveRun>) -> Option<&'a LiveParts> {
        if !live_backdrops_on() { return None; }
        let key = RunKey { kind: 6, width: input.viewport_dev.0, scale: input.scale, fonts: input.font_generation };
        let old = self.live.iter().position(|l| l.key == key && l.height == input.viewport_dev.1 && DisplayList::same_fixed_items(&l.items, items));
        let run = match old {
            Some(i) => self.live.swap_remove(i),
            None => {
                let parts = live_parts(items, input.viewport_dev, input.scale, input.fonts)
                    .filter(|parts| !parts.iter().any(|p| super::tiled::needs_whole_paint(&p.0) || p.1.as_ref().is_some_and(|b| !b.valid(input.viewport_dev))));
                LiveRun { items: items.to_vec(), key, height: input.viewport_dev.1, parts: parts.map(|p| p.into_iter().map(|(items, b)| (items, b.map(Arc::new))).collect()) }
            }
        };
        kept.push(run);
        kept.last().and_then(|l| l.parts.as_ref())
    }

    /// `filter`: that of a sticky run, which the compositor applies, and its place among the items.
    fn update_run(&mut self, i: usize, kind: LayerKind, items: &[DisplayItem], filter: Option<&(usize, DisplayItem)>, input: &LayerInput, work: &mut LayerWork) -> RunFrame {
        let s = input.scale;
        let run = &mut self.runs[i];
        let size = if kind == LayerKind::Fixed { input.viewport_dev } else { input.canvas.size };
        let key = RunKey { kind: match kind { LayerKind::Fixed => 0, LayerKind::Scroll => 1, LayerKind::Animated(_) => 4, _ => 2 }, width: size.0, scale: s, fonts: input.font_generation };
        if run.key != key {
            run.tiles.clear();
            run.items = Arc::default();
            run.index = None;
            run.base = None;
            run.key = key;
            run.version += 1;
        }
        // The window of this run on its own grid.
        let mut origin = if kind == LayerKind::Fixed { (0, 0) } else { input.canvas.origin };
        let mut anchor = None;
        let mut motion = if kind == LayerKind::Fixed { LayerMotion::Fixed } else { LayerMotion::Scroll };
        // What the items changed: everything, or these rectangles; or nothing.
        let mut invalidate: Option<Option<Vec<Rect>>> = None;
        let mut base = run.base;
        if let LayerKind::Sticky(n) = kind {
            let patch = input.sticky[n];
            let at = input.page_scroll;
            motion = LayerMotion::Sticky { patch, viewport: input.viewport_css, at };
            anchor = patch.viewport_anchor(input.viewport_css);
            let shift = sticky_shift(motion, (0.0, 0.0), s);
            let same_inside = !run.items.is_empty() && run.items.len() == items.len()
                && matches!(items[0], DisplayItem::PushTransform(_)) && matches!(run.items[0], DisplayItem::PushTransform(_))
                && DisplayList::same_fixed_items(&run.items[1..], &items[1..]);
            // Painted at `old`, shown for the scroll now: a move by whole device pixels at the same phase keeps the raster.
            let moved = run.base.filter(|_| same_inside).and_then(|old| {
                let rect = |at: (f32, f32), v: (f32, f32)| Rect::new(at.0, at.1, v.0, v.1);
                let d0 = old.patch.offset(rect(old.at, old.viewport));
                let d1 = patch.offset(rect(at, input.viewport_css));
                let dx = (d1.0 - d0.0) * s + shift.0 - old.shift.0;
                let dy = (d1.1 - d0.1) * s + shift.1 - old.shift.1;
                let (rx, ry) = (dx.round(), dy.round());
                (old.patch == patch && old.viewport == input.viewport_css && (dx - rx).abs() < 1e-3 && (dy - ry).abs() < 1e-3 && rx.abs() < 1e6 && ry.abs() < 1e6)
                    .then_some((rx as i32, ry as i32))
            });
            match moved {
                Some((rx, ry)) => origin = (input.canvas.origin.0 - rx, input.canvas.origin.1 - ry),
                None => {
                    invalidate = Some(None);
                    base = Some(StickyBase { patch, viewport: input.viewport_css, at, shift });
                }
            }
        } else if run.items.is_empty() {
            invalidate = Some(None);
        } else if !DisplayList::same_fixed_items(&run.items, items) {
            invalidate = Some(items_damage(&run.items, items, (0.0, 0.0)));
        }
        let mut window = Window { origin, size };
        let mut offset = (0, 0);
        // Damage: drop the tiles it touches (or all of them).
        match &invalidate {
            Some(None) => run.tiles.clear(),
            Some(Some(rects)) => {
                'rects: for r in rects {
                    if !(r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()) {
                        run.tiles.clear();
                        break 'rects;
                    }
                    let sd = s as f64;
                    let (x0, y0) = ((r.x as f64 * sd).floor() as i64 - DAMAGE_MARGIN, (r.y as f64 * sd).floor() as i64 - DAMAGE_MARGIN);
                    let (x1, y1) = ((r.right() as f64 * sd).ceil() as i64 + DAMAGE_MARGIN, (r.bottom() as f64 * sd).ceil() as i64 + DAMAGE_MARGIN);
                    let (c0, c1) = (x0.div_euclid(TS as i64), (x1 - 1).div_euclid(TS as i64));
                    let (r0, r1) = (y0.div_euclid(TS as i64), (y1 - 1).div_euclid(TS as i64));
                    if (c1 - c0 + 1).saturating_mul(r1 - r0 + 1) > 4096 {
                        run.tiles.clear();
                        break 'rects;
                    }
                    for row in r0..=r1 {
                        for col in c0..=c1 {
                            run.tiles.remove(&(col as i32, row as i32));
                        }
                    }
                }
            }
            None => {}
        }
        if invalidate.is_some() {
            run.items = Arc::new(items.to_vec());
            run.index = None;
            run.base = base;
            run.version += 1;
        }
        // A sticky box the page has scrolled away from comes back at once (a header, at the top): when
        // it is not big its window is all of it, not the rows around the viewport.
        run.whole = false;
        if matches!(kind, LayerKind::Sticky(_)) {
            let shift = run.base.map_or((0.0, 0.0), |b| b.shift);
            let bounds = match filter {
                Some((at, f)) => {
                    let mut all = run.items.to_vec();
                    all.insert(*at, f.clone());
                    ItemIndex::build_items(&all, &[]).bounds()
                }
                None => run.index.get_or_insert_with(|| Arc::new(ItemIndex::build_items(&run.items, &[]))).bounds(),
            };
            if let Some(b) = bounds.filter(|b| [b.x, b.y, b.w, b.h].iter().all(|v| (v * s).abs() < 1e6)) {
                let (x0, x1) = (((b.x * s + shift.0).floor() as i32).max(origin.0), ((b.right() * s + shift.0).ceil() as i32).min(origin.0 + size.0 as i32));
                let (y0, y1) = ((b.y * s + shift.1).floor() as i32, (b.bottom() * s + shift.1).ceil() as i32);
                let tiles = if x1 > x0 && y1 > y0 { ((x1 - 1).div_euclid(TS) - x0.div_euclid(TS) + 1) * ((y1 - 1).div_euclid(TS) - y0.div_euclid(TS) + 1) } else { i32::MAX };
                if tiles <= self.whole_room {
                    self.whole_room -= tiles;
                    run.whole = true;
                    offset = (x0 - origin.0, y0 - origin.1);
                    window = Window { origin: (x0, y0), size: ((x1 - x0) as u32, (y1 - y0) as u32) };
                }
            }
        }
        let origin = window.origin;
        // Tiles under the window.
        let (col0, row0) = (origin.0.div_euclid(TS), origin.1.div_euclid(TS));
        let (col1, row1) = ((origin.0 + window.size.0 as i32 - 1).div_euclid(TS), (origin.1 + window.size.1 as i32 - 1).div_euclid(TS));
        run.tiles.retain(|&(c, r), _| c >= col0 && c <= col1 && r >= row0 && r <= row1);
        let mut jobs: Vec<TileJob> = Vec::new();
        let mut tags: Vec<(i32, i32)> = Vec::new();
        for row in row0..=row1 {
            for col in col0..=col1 {
                let near = |row: i32| {
                    let top = row * TS - origin.1 + input.canvas.origin.1;
                    kind == LayerKind::Fixed || run.whole || input.distance(top, top + TS) < input.near()
                };
                if run.tiles.get(&(col, row)).is_some_and(|t| !matches!(t.content, Content::Dropped) || !near(row)) {
                    work.reused += 1;
                    continue;
                }
                jobs.push(TileJob { rect: TileRect::new(col * TS, row * TS, TILE_SIZE, TILE_SIZE), priority: Priority::Fixed });
                tags.push((col, row));
            }
        }
        if !jobs.is_empty() {
            let t = Instant::now();
            if run.index.is_none() {
                run.index = Some(Arc::new(ItemIndex::build_items(&run.items, &[])));
            }
            let index = run.index.clone().expect("index");
            let view = TileView::layer(s, run.base.map_or((0.0, 0.0), |b| b.shift));
            let pixels = raster(&run.items, &index, input.fonts, &view, &jobs);
            let mut any = false;
            for ((col, row), px) in tags.into_iter().zip(pixels) {
                let content = match LayerTile::classify(Arc::try_unwrap(px).unwrap_or_else(|a| (*a).clone())) {
                    LayerTile::Empty => { work.empty += 1; Content::Empty }
                    LayerTile::Solid(p) => { work.rastered += 1; any = true; Content::Solid(p) }
                    LayerTile::Pixels(v) => { work.rastered += 1; any = true; Content::Pixels(Arc::new(v)) }
                };
                run.tiles.insert((col, row), Tile { gen: Self::next_gen(&self.gen), content, valid: [col * TS, row * TS, col * TS + TS, row * TS + TS] });
            }
            // (Empty tiles count as new generations too: a frame lists only tiles with ink, so an
            // emptied tile changes what is listed.)
            run.version += 1;
            if any {
                work.runs_rastered += 1;
            }
            work.raster_ns += t.elapsed().as_nanos() as u64;
        }
        RunFrame { run: i, kind: match kind { LayerKind::Fixed => TileLayerKind::Fixed, LayerKind::Scroll | LayerKind::Animated(_) => TileLayerKind::Scroller, _ => TileLayerKind::Sticky }, window, offset, sticky: anchor, motion, props: None, animated: None }
    }

    /// A scroller's tiles: a grid anchored to its contents and a window, the
    /// scroller's box, that slides over it as the scroller scrolls. The tiles
    /// a step leaves under the window keep their pixels; the ones it exposes
    /// (and the ones that changed) are rastered again. A step that is not a
    /// whole number of device pixels, or an item list that cannot be lined up
    /// with the last one, starts the grid over.
    fn update_scroller(&mut self, i: usize, items: std::borrow::Cow<[DisplayItem]>, sc: ScrollerPiece, input: &LayerInput, work: &mut LayerWork) -> Option<RunFrame> {
        let s = input.scale;
        let fixed = self.runs[i].kind == LayerKind::Fixed;
        // The window: the box in whole device px, inside what the run shows.
        let (cx0, cy0) = ((sc.clip.x * s).floor() as i64, (sc.clip.y * s).floor() as i64);
        let (cx1, cy1) = ((sc.clip.right() * s).ceil() as i64, (sc.clip.bottom() * s).ceil() as i64);
        let (rx0, ry0, rx1, ry1) = if fixed {
            (0i64, 0i64, input.viewport_dev.0 as i64, input.viewport_dev.1 as i64)
        } else {
            let o = input.canvas.origin;
            (o.0 as i64, o.1 as i64, o.0 as i64 + input.canvas.size.0 as i64, o.1 as i64 + input.canvas.size.1 as i64)
        };
        let (wx0, wy0, wx1, wy1) = (cx0.max(rx0), cy0.max(ry0), cx1.min(rx1), cy1.min(ry1));
        let run = &mut self.runs[i];
        if wx0 >= wx1 || wy0 >= wy1 || wx1 - wx0 > 16384 || wy1 - wy0 > 16384 {
            run.tiles.clear();
            run.items = Arc::default();
            run.index = None;
            run.scroller = None;
            run.page_layer = None;
            run.version += 1;
            return None;
        }
        let key = RunKey { kind: 3, width: 0, scale: s, fonts: input.font_generation };
        if run.key != key {
            run.tiles.clear();
            run.items = Arc::default();
            run.index = None;
            run.scroller = None;
            run.key = key;
            run.version += 1;
        }
        let o = sc.offset;
        // The slide since the grid was anchored, in whole device px.
        let mut d = (0i32, 0i32);
        let mut rebase = run.scroller.is_none();
        if let Some(st) = run.scroller {
            let (fx, fy) = ((o.0 - st.base.0) * s, (o.1 - st.base.1) * s);
            let (rx, ry) = (fx.round(), fy.round());
            if (fx - rx).abs() > PHASE_TOL || (fy - ry).abs() > PHASE_TOL || rx.abs() > MAX_SLIDE as f32 || ry.abs() > MAX_SLIDE as f32 {
                rebase = true;
            } else {
                d = (rx as i32, ry as i32);
            }
        }
        // What changed: everything, or these rectangles (CSS px, in the items' coordinates now).
        let mut damage: Option<Vec<Rect>> = None;
        if !rebase {
            let st = run.scroller.expect("anchored");
            let (a, b) = (st.inner, sc.inner);
            let same_scopes = a.0 == b.0 && run.items.len() - a.1 == items.len() - b.1 && DisplayList::same_fixed_items(&run.items[..a.0], &items[..b.0]);
            if same_scopes {
                let (old_in, new_in) = (&run.items[a.0..a.1], &items[b.0..b.1]);
                // Not scrolled since: what changed is found the way a run's is.
                damage = if o == st.at { items_damage(old_in, new_in, (0.0, 0.0)) } else { None };
                if damage.is_none() {
                    damage = scroll_diff(old_in, new_in, -(o.0 - st.at.0), -(o.1 - st.at.1));
                }
            }
            if damage.as_ref().is_some_and(|r| r.is_empty()) && o == st.at {
                // Nothing moved or changed: the old items stay.
            } else {
                run.items = Arc::new(items.into_owned());
                run.index = None;
            }
        } else {
            run.items = Arc::new(items.into_owned());
            run.index = None;
        }
        match (&damage, rebase) {
            (Some(rects), false) => {
                if invalidate_rects(&mut run.tiles, rects, s, d) {
                    run.version += 1;
                }
            }
            _ => {
                if !run.tiles.is_empty() {
                    run.version += 1;
                }
                run.tiles.clear();
                d = (0, 0);
            }
        }
        run.scroller = Some(ScrollerRun { base: if rebase || damage.is_none() { o } else { run.scroller.map_or(o, |st| st.base) }, at: o, inner: sc.inner });
        let origin = ((wx0 + d.0 as i64) as i32, (wy0 + d.1 as i64) as i32);
        let size = ((wx1 - wx0) as u32, (wy1 - wy0) as u32);
        let window = Window { origin, size };
        // What the page's list holds, in grid px: its items outside this were cut away.
        let cull = if fixed {
            [0i64, 0, input.viewport_dev.0 as i64, input.viewport_dev.1 as i64]
        } else {
            [(input.min_scroll_x * s).floor() as i64, 0, (input.content.0 * s).ceil() as i64, (input.content.1 * s).ceil() as i64]
        };
        let cull = [cull[0] + d.0 as i64, cull[1] + d.1 as i64, cull[2] + d.0 as i64, cull[3] + d.1 as i64];
        let (col0, row0) = (origin.0.div_euclid(TS), origin.1.div_euclid(TS));
        let (col1, row1) = ((origin.0 + size.0 as i32 - 1).div_euclid(TS), (origin.1 + size.1 as i32 - 1).div_euclid(TS));
        run.tiles.retain(|&(c, r), _| c >= col0 && c <= col1 && r >= row0 && r <= row1);
        let win = [origin.0, origin.1, origin.0 + size.0 as i32, origin.1 + size.1 as i32];
        let mut jobs: Vec<TileJob> = Vec::new();
        let mut tags: Vec<(i32, i32)> = Vec::new();
        for row in row0..=row1 {
            for col in col0..=col1 {
                let t = [col * TS, row * TS, col * TS + TS, row * TS + TS];
                let need = [t[0].max(win[0]), t[1].max(win[1]), t[2].min(win[2]), t[3].min(win[3])];
                let top = row * TS - origin.1 + (wy0 as i32);
                let far = !fixed && input.distance(top, top + TS) >= input.near();
                if let Some(tile) = run.tiles.get(&(col, row)).filter(|t| !matches!(t.content, Content::Dropped) || far) {
                    let v = tile.valid;
                    if v[0] <= need[0] && v[1] <= need[1] && v[2] >= need[2] && v[3] >= need[3] {
                        work.reused += 1;
                        continue;
                    }
                }
                jobs.push(TileJob { rect: TileRect::new(t[0], t[1], TILE_SIZE, TILE_SIZE), priority: Priority::Fixed });
                tags.push((col, row));
            }
        }
        if !jobs.is_empty() {
            let t0 = Instant::now();
            if run.index.is_none() {
                run.index = Some(Arc::new(ItemIndex::build_items(&run.items, &[])));
            }
            let index = run.index.clone().expect("index");
            let view = TileView::layer(s, (d.0 as f32, d.1 as f32));
            let pixels = raster(&run.items, &index, input.fonts, &view, &jobs);
            let mut any = false;
            for ((col, row), px) in tags.into_iter().zip(pixels) {
                let t = [col * TS, row * TS, col * TS + TS, row * TS + TS];
                let known = [t[0].max(cull[0] as i32), t[1].max(cull[1] as i32), t[2].min(cull[2] as i32), t[3].min(cull[3] as i32)];
                let seen = [t[0].max(win[0]), t[1].max(win[1]), t[2].min(win[2]), t[3].min(win[3])];
                let valid = [known[0].min(seen[0]), known[1].min(seen[1]), known[2].max(seen[2]), known[3].max(seen[3])];
                let content = match LayerTile::classify(Arc::try_unwrap(px).unwrap_or_else(|a| (*a).clone())) {
                    LayerTile::Empty => { work.empty += 1; Content::Empty }
                    LayerTile::Solid(p) => { work.rastered += 1; any = true; Content::Solid(p) }
                    LayerTile::Pixels(v) => { work.rastered += 1; any = true; Content::Pixels(Arc::new(v)) }
                };
                run.tiles.insert((col, row), Tile { gen: Self::next_gen(&self.gen), content, valid });
            }
            run.version += 1;
            if any {
                work.runs_rastered += 1;
            }
            work.raster_ns += t0.elapsed().as_nanos() as u64;
        }
        Some(RunFrame {
            run: i,
            kind: if fixed { TileLayerKind::Fixed } else { TileLayerKind::Scroller },
            window,
            offset: (
                (wx0 - if fixed { 0 } else { input.canvas.origin.0 as i64 }) as i32,
                (wy0 - if fixed { 0 } else { input.canvas.origin.1 as i64 }) as i32,
            ),
            sticky: None,
            motion: if fixed { LayerMotion::Fixed } else { LayerMotion::Scroll },
            props: None,
            animated: None,
        })
    }

    /// A fixed run that reads the pixels below it: its tiles stay until [`TiledLayers::fill_backdrop`]
    /// has the frame below.
    fn update_backdrop(&mut self, i: usize, items: &[DisplayItem], input: &LayerInput) -> RunFrame {
        let run = &mut self.runs[i];
        let key = RunKey { kind: 5, width: input.viewport_dev.0, scale: input.scale, fonts: input.font_generation };
        let window = Window { origin: (0, 0), size: input.viewport_dev };
        if run.key != key || !DisplayList::same_fixed_items(&run.items, items) {
            run.items = Arc::new(items.to_vec());
            run.key = key;
            run.backdrop = None;
        }
        RunFrame { run: i, kind: TileLayerKind::Fixed, window, offset: (0, 0), sticky: None, motion: LayerMotion::Fixed, props: None, animated: None }
    }

    /// Does the layer `f` read what is below it?
    pub fn reads_below(&self, f: &RunFrame) -> bool {
        self.runs.get(f.run).is_some_and(|r| r.kind == LayerKind::FixedBackdrop)
    }

    /// Bring the tiles of a layer that [reads what is below it](TiledLayers::reads_below) up to date.
    /// `below` composes the viewport under it, at least inside the given rectangles (device px).
    /// Returns whether it had to be painted.
    pub fn fill_backdrop(&mut self, f: &RunFrame, scale: f32, fonts: &FontContext, below: impl FnOnce(&[Rect]) -> Canvas) -> bool {
        let Some(run) = self.runs.get_mut(f.run) else { return false };
        let (w, h) = f.window.size;
        let regions = PageLayer::fixed_backdrop_regions(&run.items, w, h, scale);
        let below = below(&regions);
        let read = PageLayer::fixed_backdrop_reads(&run.items, scale, &below);
        if run.backdrop.as_ref().is_some_and(|(old, _)| *old == read) {
            return false;
        }
        if run.backdrop.is_some() {
            // The same items over other pixels: only what the effects draw is another.
            if let Some((area, px)) = PageLayer::fixed_backdrop_effects(&run.items, &regions, scale, fonts, &below) {
                if patch_tiles(run, &regions, (w, h), area, &px, &self.gen) { run.version += 1; }
                if let Some(b) = &mut run.backdrop { b.0 = read; }
                return true;
            }
        }
        let layer = PageLayer::fixed_backdrop(&run.items, w, h, scale, fonts, &below, run.backdrop.as_ref().map(|(_, l)| l));
        let ts = TILE_SIZE as usize;
        let mut changed = false;
        for row in 0..(h as usize).div_ceil(ts) {
            for col in 0..(w as usize).div_ceil(ts) {
                let mut px = vec![0u32; ts * ts];
                for (r, band) in layer.band_list() {
                    let (width, pixels) = band.parts();
                    let (top, x0) = (r.y as usize, col * ts);
                    let n = ts.min(width.saturating_sub(x0));
                    for y in top.max(row * ts)..(top + pixels.len() / width.max(1)).min(row * ts + ts) {
                        let (from, to) = ((y - top) * width + x0, (y - row * ts) * ts);
                        px[to..to + n].copy_from_slice(&pixels[from..from + n]);
                    }
                }
                let content = match LayerTile::classify(px) {
                    LayerTile::Empty => Content::Empty,
                    LayerTile::Solid(p) => Content::Solid(p),
                    LayerTile::Pixels(v) => Content::Pixels(Arc::new(v)),
                };
                let key = (col as i32, row as i32);
                let same = match (run.tiles.get(&key).map(|t| &t.content), &content) {
                    (Some(Content::Empty), Content::Empty) => true,
                    (Some(Content::Solid(a)), Content::Solid(b)) => a == b,
                    (Some(Content::Pixels(a)), Content::Pixels(b)) => a == b,
                    _ => false,
                };
                if !same {
                    let (x, y) = (key.0 * TS, key.1 * TS);
                    run.tiles.insert(key, Tile { gen: Self::next_gen(&self.gen), content, valid: [x, y, x + TS, y + TS] });
                    changed = true;
                }
            }
        }
        run.tiles.retain(|&(c, r), _| (c as usize * ts) < w as usize && (r as usize * ts) < h as usize);
        run.version += changed as u64;
        run.backdrop = Some((read, layer));
        true
    }

    /// Over the budget: drop the pixels farthest from the viewport of what scrolls with the page,
    /// as far as [`LayerInput::near`]. What is near, fixed or moved by a compositor stays.
    fn let_go_far(&mut self, frames: &[RunFrame], input: &LayerInput) {
        let held = self.pixel_bytes();
        if held <= self.limit {
            return;
        }
        let mut far: Vec<(i32, usize, (i32, i32))> = Vec::new();
        for f in frames.iter().filter(|f| matches!(f.kind, TileLayerKind::Scroller | TileLayerKind::Sticky) && !self.runs[f.run].whole) {
            for (&key, t) in &self.runs[f.run].tiles {
                let top = key.1 * TS - f.window.origin.1 + input.canvas.origin.1 + f.offset.1;
                let distance = input.distance(top, top + TS);
                if matches!(t.content, Content::Pixels(_)) && distance >= input.near() {
                    far.push((distance, f.run, key));
                }
            }
        }
        far.sort_unstable_by(|a, b| b.cmp(a));
        for (_, run, key) in far.into_iter().take((held - self.limit).div_ceil(TILE_BYTES)) {
            let run = &mut self.runs[run];
            if let Some(t) = run.tiles.get_mut(&key) {
                t.content = Content::Dropped;
                t.gen = Self::next_gen(&self.gen);
                run.version += 1;
            }
        }
    }

    /// The tiles of run `i` with ink, as a frame lists them for layer `id`.
    pub fn updates(&self, f: &RunFrame, id: u16) -> Vec<TileUpdate> {
        let Some(run) = self.runs.get(f.run) else { return Vec::new() };
        let mut out = Vec::new();
        for (&(col, row), t) in &run.tiles {
            let data = match &t.content {
                Content::Empty | Content::Dropped => continue,
                Content::Solid(p) => TileData::Solid(*p),
                Content::Pixels(a) => match TileBuf::owned(a.clone()) {
                    Some(b) => TileData::Pixels(b),
                    None => continue,
                },
            };
            out.push(TileUpdate { key: TileKey { layer: id, col, row }, gen: t.gen, data, patch: None });
        }
        out
    }

    /// Run `i` as a `PageLayer` over the window `f` (the same Arc while nothing changed).
    pub fn page_layer(&mut self, f: &RunFrame) -> Option<Arc<PageLayer>> {
        let run = self.runs.get_mut(f.run)?;
        let key = PageKey { version: run.version, origin: f.window.origin, size: f.window.size, offset: f.offset, motion: f.motion };
        if let Some((l, k)) = &run.page_layer {
            if *k == key {
                return (!l.is_empty()).then(|| l.clone());
            }
        }
        let tiles = &run.tiles;
        let layer = PageLayer::from_tile_rows(f.window.size.0, f.window.size.1, f.window.origin, TILE_SIZE, f.motion, |c, r| match tiles.get(&(c, r)).map(|t| &t.content) {
            Some(Content::Solid(p)) => TileRef::Solid(*p),
            Some(Content::Pixels(a)) => TileRef::Pixels(a),
            _ => TileRef::Empty,
        });
        let layer = Arc::new(if f.offset == (0, 0) { layer } else { layer.offset_by(f.offset.0 as f32, f.offset.1 as f32) });
        run.page_layer = Some((layer.clone(), key));
        (!layer.is_empty()).then_some(layer)
    }

    /// The items layer `f` was painted from, for what lies under a remote
    /// frame in it. `None` when it holds none, and for a layer whose pixels lie
    /// where its items do not (one the compositor animates, a scroller).
    pub fn under_items(&self, f: &RunFrame, plan: &[(LayerKind, Range<usize>)]) -> Option<UnderItems> {
        let run = self.runs.get(f.run)?;
        if f.animated.is_some() || run.scroller.is_some() || !run.items.iter().any(|i| matches!(i, DisplayItem::Image { image, .. } if image.frame_raster)) { return None; }
        if self.runs.len() == plan.len() { return Some(UnderItems::Range(plan[f.run].1.clone())); }
        // A plan run cut around its scrollers. (A sticky one may have moved since.)
        (!matches!(run.kind, LayerKind::Sticky(_))).then(|| UnderItems::Cut(run.items.to_vec()))
    }

    /// What the tiles of the layers that scroll with the page like the base are rastered from (the
    /// layers of `frames` by id, with fonts for `area`, device px of the page): see [`super::far`].
    pub fn far_sources(&mut self, frames: &[RunFrame], scale: f32, fonts: &FontContext, area: TileRect) -> Vec<(u16, OwnedSource)> {
        let mut out = Vec::new();
        for (i, f) in frames.iter().enumerate() {
            let Some(run) = self.runs.get_mut(f.run) else { continue };
            if f.kind != TileLayerKind::Scroller || run.scroller.is_some() || run.base.is_some() || f.offset != (0, 0) {
                continue;
            }
            let index = run.index.get_or_insert_with(|| Arc::new(ItemIndex::build_items(&run.items, &[]))).clone();
            let job = TileJob { rect: area, priority: Priority::Behind };
            out.push((i as u16 + 1, OwnedSource::prepare(run.items.clone(), index, TileView::layer(scale, (0.0, 0.0)), fonts, &[job])));
        }
        out
    }

    /// The tiles let go of, as the keys a frame would list them under.
    pub fn dropped(&self, frames: &[RunFrame]) -> Vec<TileKey> {
        frames.iter().enumerate().flat_map(|(i, f)| self.runs[f.run].tiles.iter()
            .filter(|(_, t)| matches!(t.content, Content::Dropped))
            .map(move |(&(col, row), _)| TileKey { layer: i as u16 + 1, col, row })).collect()
    }

    /// The `LayerInfo` of run `i` as layer `id` of a tree.
    pub fn info(&self, f: &RunFrame, id: u16) -> LayerInfo {
        LayerInfo { id, kind: f.kind, origin_dev: f.window.origin, size_dev: f.window.size, offset_dev: f.offset, opaque: false, sticky: f.sticky, props: f.props, backdrop: self.runs[f.run].live.clone() }
    }
}

/// The compositor properties of plan run `n` (an `Animated` run of
/// `range`): its transform and opacity in the display list, the transform
/// in device px of the page grid. `None` when the run cannot be shown that
/// way: the items do not have the recorded shape, the numbers are not
/// finite, the transform is singular, or the element's rest bounds are not
/// inside the window the layer's tiles cover (what lies outside is never
/// rastered, so moving it into view would show it cut).
fn animated_props(input: &LayerInput, runs: &[AnimatedRun], n: usize, range: &Range<usize>) -> Option<LayerProps> {
    let run = runs.get(n)?;
    if run.start != range.start || run.end != range.end || range.end > input.items.len() {
        return None;
    }
    let (m, opacity) = run.values(input.items)?;
    let s = input.scale;
    let transform = [m[0], m[1], m[2], m[3], m[4] * s, m[5] * s];
    let props = LayerProps { transform, opacity };
    if !props.valid() || (m[0] * m[3] - m[1] * m[2]).abs() < 1e-9 {
        return None;
    }
    // The rest bounds (the group's bounds, in the element's own coordinates).
    let DisplayItem::PushLayer(b) = input.items.get(run.layer)? else { return None };
    let (w, o) = (input.canvas.size, input.canvas.origin);
    let (x0, y0, x1, y1) = ((b.x * s).floor(), (b.y * s).floor(), (b.right() * s).ceil(), (b.bottom() * s).ceil());
    let inside = x0 >= o.0 as f32 && y0 >= o.1 as f32 && x1 <= o.0 as f32 + w.0 as f32 && y1 <= o.1 as f32 + w.1 as f32;
    inside.then_some(props)
}

/// Drop the tiles the rectangles (CSS px in the run's items' coordinates;
/// `shift` device px to the grid) touch. Returns whether any was dropped.
fn invalidate_rects(tiles: &mut HashMap<(i32, i32), Tile>, rects: &[Rect], s: f32, shift: (i32, i32)) -> bool {
    let before = tiles.len();
    let sd = s as f64;
    for r in rects {
        if !(r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()) {
            tiles.clear();
            return true;
        }
        let (x0, y0) = ((r.x as f64 * sd).floor() as i64 + shift.0 as i64 - DAMAGE_MARGIN, (r.y as f64 * sd).floor() as i64 + shift.1 as i64 - DAMAGE_MARGIN);
        let (x1, y1) = ((r.right() as f64 * sd).ceil() as i64 + shift.0 as i64 + DAMAGE_MARGIN, (r.bottom() as f64 * sd).ceil() as i64 + shift.1 as i64 + DAMAGE_MARGIN);
        let (c0, c1) = (x0.div_euclid(TS as i64), (x1 - 1).div_euclid(TS as i64));
        let (r0, r1) = (y0.div_euclid(TS as i64), (y1 - 1).div_euclid(TS as i64));
        if (c1 - c0 + 1).saturating_mul(r1 - r0 + 1) > 4096 {
            tiles.clear();
            return true;
        }
        for row in r0..=r1 {
            for col in c0..=c1 {
                tiles.remove(&(col as i32, row as i32));
            }
        }
    }
    tiles.len() != before
}

/// Put the pixels `px` of `area` that lie in `regions`, opaque, into the tiles of `run`, a layer that
/// lies on the viewport (`size` device px). Returns whether a tile changed.
fn patch_tiles(run: &mut Run, regions: &[Rect], size: (u32, u32), area: Rect, px: &[u32], gen: &AtomicU64) -> bool {
    let (ax, ay, aw) = (area.x as i32, area.y as i32, area.w as usize);
    let boxes: Vec<[i32; 4]> = regions.iter().map(|r| [r.x.floor() as i32, r.y.floor() as i32, (r.right().ceil() as i32).min(size.0 as i32), (r.bottom().ceil() as i32).min(size.1 as i32)]).collect();
    let mut changed = false;
    for row in ay.div_euclid(TS)..=(ay + area.h as i32 - 1).div_euclid(TS) {
        for col in ax.div_euclid(TS)..=(ax + aw as i32 - 1).div_euclid(TS) {
            let (tx, ty) = (col * TS, row * TS);
            let mut tile: Option<Vec<u32>> = None;
            for b in &boxes {
                let (x0, x1) = (b[0].max(tx).max(ax), b[2].min(tx + TS).min(ax + aw as i32));
                if x0 >= x1 { continue; }
                for y in b[1].max(ty).max(ay)..b[3].min(ty + TS).min(ay + area.h as i32) {
                    let tile = tile.get_or_insert_with(|| match run.tiles.get(&(col, row)).map(|t| &t.content) {
                        Some(Content::Pixels(p)) => (**p).clone(),
                        Some(Content::Solid(p)) => vec![*p; (TS * TS) as usize],
                        _ => vec![0; (TS * TS) as usize],
                    });
                    let from = (y - ay) as usize * aw + (x0 - ax) as usize;
                    let to = ((y - ty) * TS + x0 - tx) as usize;
                    let n = (x1 - x0) as usize;
                    for (o, p) in tile[to..to + n].iter_mut().zip(&px[from..from + n]) { *o = p & 0xff_ffff | 0xff00_0000; }
                }
            }
            let Some(tile) = tile else { continue };
            let content = match LayerTile::classify(tile) {
                LayerTile::Empty => Content::Empty,
                LayerTile::Solid(p) => Content::Solid(p),
                LayerTile::Pixels(v) => Content::Pixels(Arc::new(v)),
            };
            let same = matches!((run.tiles.get(&(col, row)).map(|t| &t.content), &content), (Some(Content::Pixels(a)), Content::Pixels(b)) if a == b)
                || matches!((run.tiles.get(&(col, row)).map(|t| &t.content), &content), (Some(Content::Solid(a)), Content::Solid(b)) if a == b);
            if !same {
                run.tiles.insert((col, row), Tile { gen: TiledLayers::next_gen(gen), content, valid: [tx, ty, tx + TS, ty + TS] });
                changed = true;
            }
        }
    }
    changed
}

/// Raster `jobs` of a layer's run. A tile that nothing is drawn in comes without pixels: a run can
/// be the size of the page and hold one small box, and making and reading a megabyte of nothing for
/// each of the others took longer than the painting.
fn raster(items: &[DisplayItem], index: &ItemIndex, fonts: &FontContext, view: &TileView, jobs: &[TileJob]) -> Vec<Arc<Vec<u32>>> {
    let blank: Vec<bool> = jobs.iter().map(|j| layer_tile_is_blank(index, j.rect, view)).collect();
    let drawn: Vec<TileJob> = jobs.iter().zip(&blank).filter(|(_, b)| !**b).map(|(j, _)| *j).collect();
    let mut pixels = if drawn.is_empty() { Vec::new() } else { raster_drawn(items, index, fonts, view, &drawn) }.into_iter();
    blank.iter().map(|b| if *b { Arc::default() } else { pixels.next().expect("a tile for each job") }).collect()
}

/// [`raster`] of tiles something may be drawn in: in the raster pool when there is more
/// than one and the pool has threads, else here.
fn raster_drawn(items: &[DisplayItem], index: &ItemIndex, fonts: &FontContext, view: &TileView, jobs: &[TileJob]) -> Vec<Arc<Vec<u32>>> {
    let pool = RasterPool::global();
    let here = |j: &TileJob| Arc::new(raster_tile_indexed(items, index, j.rect, view, fonts).data);
    if pool.threads() > 0 && jobs.len() > 1 && rabbithole_engine::tiles::feature("POOL") {
        let fast = rabbithole_engine::layout::paint::fast_images();
        let src = TileSource { items, index: Some(index), view: *view, fast: fast.as_ref() };
        let (done, _) = raster_tiles(pool, &src, fonts, jobs);
        return done.into_iter().zip(jobs).map(|(d, j)| d.pixels.unwrap_or_else(|_| here(j))).collect();
    }
    jobs.iter().map(here).collect()
}

static LAYERS_TEST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Tests: force the tiled layers on or off (`None`: as the environment says).
#[cfg(test)]
pub(super) fn set_layers_test_override(on: Option<bool>) {
    LAYERS_TEST.store(match on { None => 0, Some(true) => 1, Some(false) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// Are the layers tiled when the base is (`RH_TILES=1`, not switched off by `RH_TILES_NO_LAYERS=1`)?
pub(super) fn layers_on() -> bool {
    match LAYERS_TEST.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return super::tiled::base_on(),
        2 => return false,
        _ => {}
    }
    super::tiled::base_on() && rabbithole_engine::tiles::feature("LAYERS")
}

static LIMIT_TEST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Tests: the pixel budget of layers started from now on (`None`: the platform's).
#[cfg(test)]
pub(super) fn set_pixel_limit_test_override(bytes: Option<usize>) {
    LIMIT_TEST.store(bytes.map_or(0, |b| b.max(1)), std::sync::atomic::Ordering::Relaxed);
}

fn pixel_limit() -> usize {
    match LIMIT_TEST.load(std::sync::atomic::Ordering::Relaxed) {
        0 => MAX_PIXEL_BYTES,
        n => n,
    }
}

static SCROLLERS_TEST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Tests: force the tiled scrollers on or off (`None`: as the environment says).
#[cfg(test)]
pub(super) fn set_scrollers_test_override(on: Option<bool>) {
    SCROLLERS_TEST.store(match on { None => 0, Some(true) => 1, Some(false) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// Are overflow scrollers layers of their own when the layers are tiled
/// (not switched off by `RH_TILES_NO_SCROLLERS=1`)?
pub(super) fn scrollers_on() -> bool {
    match SCROLLERS_TEST.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    rabbithole_engine::tiles::feature("SCROLLERS")
}

#[cfg(test)]
mod raster_tests {
    use super::*;

    #[test]
    fn tiles_with_nothing_in_them_come_without_pixels() {
        use rabbithole_engine::gfx::Color;
        // A small box at the bottom of a run as tall as six tiles (and one at a tile's edge).
        let rect = |x: f32, y: f32| DisplayItem::Rect { rect: Rect::new(x, y, 20.0, 10.0), color: Color::rgb(200, 0, 0), radius: 0.0 };
        let ts = TILE_SIZE as f32;
        let items = [rect(30.0, 5.0 * ts + 40.0), rect(30.0, 2.0 * ts - 5.0)];
        let index = ItemIndex::build_items(&items, &[]);
        let fonts = FontContext::new();
        let view = TileView::layer(1.0, (0.0, 0.0));
        let jobs: Vec<TileJob> = (0..6).map(|row| TileJob { rect: TileRect::new(0, row * TS, TILE_SIZE, TILE_SIZE), priority: Priority::Fixed }).collect();
        let done = raster(&items, &index, &fonts, &view, &jobs);
        assert_eq!(done.iter().map(|p| p.is_empty()).collect::<Vec<_>>(), [true, false, false, true, true, false]);
        for (px, job) in done.into_iter().zip(&jobs) {
            // What the whole raster says of the tile.
            let whole = LayerTile::classify(raster_tile_indexed(&items, &index, job.rect, &view, &fonts).data);
            assert_eq!(LayerTile::classify(Arc::unwrap_or_clone(px)), whole);
            assert_eq!(whole == LayerTile::Empty, layer_tile_is_blank(&index, job.rect, &view));
        }
    }
}
