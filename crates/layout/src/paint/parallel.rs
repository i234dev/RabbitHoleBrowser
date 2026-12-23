//! Rastering tiles in the raster pool.
//!
//! A tile job paints one tile of a display list into its own canvas and hands
//! back its pixels as shared data (a `Canvas` is not `Send`: every job builds
//! its own). Jobs read the list, its [`ItemIndex`] and a [`RasterFonts`]
//! snapshot; they never touch the page's `FontContext`.
//!
//! Fonts and misses. The snapshot is prepared on the calling thread, once for
//! all jobs of a call, over the union of the jobs' cull rectangles (the same
//! cull `paint_item` applies, shadows included), so a miss is a bug of the
//! preparation, not something that happens on a normal page. When
//! `RasterFonts::misses` is not zero after the jobs ran, the call cannot say
//! which tiles drew with the wrong face, so it throws the pixels away and
//! rasters every tile again on the calling thread with the real
//! `FontContext` (slow, exact, counted in [`RasterReport::redone_with_context`]).
//!
//! Failures. A job that panics leaves no pixels; the call rasters it again on
//! the calling thread, and a tile that panics there too is reported as
//! [`TileFailed`] for the caller to paint another way.
//!
//! Two entries: [`raster_tiles`] borrows everything and returns when all
//! tiles are done (the frame's urgent tiles); [`spawn_tiles`] takes shared
//! ownership and returns a [`TileBatch`] whose less urgent tiles finish in the
//! background (prepaint).

use super::pool::{Group, Priority, RasterPool};
use super::{prepare_raster_fonts, raster_tile, raster_tile_indexed, TileRect, TileView, CULL_MARGIN};
use crate::display_list::DisplayItem;
use crate::item_index::ItemIndex;
use rabbithole_gfx::{FontContext, RasterFonts, Rect, TextRaster};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// One tile to raster and how urgent it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TileJob {
    pub rect: TileRect,
    pub priority: Priority,
}

/// The pixels of a rastered tile (`rect.w * rect.h`, opaque).
pub type TilePixels = Arc<Vec<u32>>;

/// The tile could not be rastered (its paint panicked, also when tried again).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileFailed;

/// A finished job.
#[derive(Debug, Clone)]
pub struct TileDone {
    /// Position in the jobs the call was given.
    pub job: usize,
    pub rect: TileRect,
    pub pixels: Result<TilePixels, TileFailed>,
}

/// What a call had to do beyond rastering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RasterReport {
    pub tiles: usize,
    /// Lookups the font snapshot missed (see the module docs).
    pub misses: usize,
    /// Every tile was rastered again with the page's `FontContext`.
    pub redone_with_context: bool,
    /// Tiles rastered again on the calling thread after a panic in a job.
    pub retried: usize,
    /// Tiles that failed for good.
    pub failed: usize,
}

/// What the tiles are tiles of.
#[derive(Clone, Copy)]
pub struct TileSource<'a> {
    /// A balanced run of display items (a layer, or the whole list).
    pub items: &'a [DisplayItem],
    /// An index built over `items` (`None`: walk all of them for each tile).
    pub index: Option<&'a ItemIndex>,
    pub view: TileView,
    /// Images drawn with the quicker scaling in this frame (see `paint::set_fast_images`): installed
    /// around every tile, so pool and calling threads agree. `None`: exact scaling.
    pub fast: Option<&'a super::FastImageSet>,
}

/// Test hooks: a tile at this `x` panics when rastered on a pool thread
/// (`i32::MIN`: none); with [`INJECT_PANIC_ALWAYS`] on every thread.
#[doc(hidden)]
pub static INJECT_PANIC_X: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(i32::MIN);
#[doc(hidden)]
pub static INJECT_PANIC_ALWAYS: AtomicBool = AtomicBool::new(false);

fn raster_pixels(items: &[DisplayItem], index: Option<&ItemIndex>, rect: TileRect, view: &TileView, fast: Option<&super::FastImageSet>, fonts: &dyn TextRaster) -> Vec<u32> {
    #[cfg(test)]
    tests::hold_caller_until_a_pool_panic(rect);
    if rect.x == INJECT_PANIC_X.load(Ordering::Relaxed) && (INJECT_PANIC_ALWAYS.load(Ordering::Relaxed) || std::thread::current().name().is_some_and(|n| n.starts_with("rh-raster"))) {
        panic!("injected tile panic");
    }
    let canvas = super::with_fast_images(fast, || match index {
        Some(ix) => raster_tile_indexed(items, ix, rect, view, fonts),
        None => raster_tile(items, rect, view, fonts),
    });
    canvas.data
}

/// The area the jobs' cull rectangles cover, in CSS px (what to prepare
/// fonts for).
fn cull_union(jobs: &[TileJob], view: &TileView) -> Rect {
    let s = view.scale;
    // A transparent layer paints its items shifted by `layer_shift` device px: the tile shows what is `shift` before it.
    let (sx, sy) = view.layer_shift.unwrap_or((0.0, 0.0));
    let mut it = jobs.iter().map(|j| {
        Rect::new(
            (j.rect.x as f32 - sx) / s - CULL_MARGIN,
            (j.rect.y as f32 - sy) / s - CULL_MARGIN,
            j.rect.w as f32 / s + 2.0 * CULL_MARGIN,
            j.rect.h as f32 / s + 2.0 * CULL_MARGIN,
        )
    });
    let Some(first) = it.next() else { return Rect::new(0.0, 0.0, 0.0, 0.0) };
    it.fold(first, |a, b| {
        let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
        let (x1, y1) = (a.right().max(b.right()), a.bottom().max(b.bottom()));
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    })
}

/// Raster `jobs` of `src` in the pool and return when all are done, in the
/// order of `jobs`. Fonts are prepared from `fonts` here (see the module docs).
pub fn raster_tiles(pool: &RasterPool, src: &TileSource, fonts: &FontContext, jobs: &[TileJob]) -> (Vec<TileDone>, RasterReport) {
    let view = &src.view;
    let rf = prepare_raster_fonts(src.items, fonts, view.scroll.0, view.scroll.1, cull_union(jobs, view), view.fixed_origin);
    raster_tiles_checked(pool, src, fonts, &rf, jobs)
}

/// [`raster_tiles`] with the font snapshot given: when it missed lookups, all
/// tiles are rastered again with `fonts` (see the module docs).
pub fn raster_tiles_checked(pool: &RasterPool, src: &TileSource, fonts: &FontContext, rf: &RasterFonts, jobs: &[TileJob]) -> (Vec<TileDone>, RasterReport) {
    let (mut done, mut report) = raster_tiles_prepared(pool, src, rf, jobs);
    report.misses = rf.misses();
    if report.misses > 0 {
        // Not knowing which tiles missed: all of them again, as the single
        // thread paints.
        report.redone_with_context = true;
        report.retried = 0;
        report.failed = 0;
        for d in &mut done {
            d.pixels = redo(src, d.rect, fonts, &mut report);
        }
    }
    (done, report)
}

fn redo(src: &TileSource, rect: TileRect, fonts: &dyn TextRaster, report: &mut RasterReport) -> Result<TilePixels, TileFailed> {
    match catch_unwind(AssertUnwindSafe(|| raster_pixels(src.items, src.index, rect, &src.view, src.fast, fonts))) {
        Ok(p) => Ok(Arc::new(p)),
        Err(_) => {
            report.failed += 1;
            Err(TileFailed)
        }
    }
}

/// [`raster_tiles`] with fonts prepared by the caller; misses are not handled
/// (see `RasterFonts::misses`). Panicking jobs are retried on this thread.
pub fn raster_tiles_prepared(pool: &RasterPool, src: &TileSource, fonts: &RasterFonts, jobs: &[TileJob]) -> (Vec<TileDone>, RasterReport) {
    let slots: Vec<Mutex<Option<Vec<u32>>>> = jobs.iter().map(|_| Mutex::new(None)).collect();
    pool.scope(|scope| {
        for (job, slot) in jobs.iter().zip(&slots) {
            let (rect, src) = (job.rect, *src);
            scope.spawn(job.priority, move || {
                let pixels = raster_pixels(src.items, src.index, rect, &src.view, src.fast, fonts);
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(pixels);
            });
        }
    });
    let mut report = RasterReport { tiles: jobs.len(), ..Default::default() };
    let done = jobs
        .iter()
        .zip(slots)
        .enumerate()
        .map(|(i, (job, slot))| {
            let pixels = match slot.into_inner().unwrap_or_else(|e| e.into_inner()) {
                Some(p) => Ok(Arc::new(p)),
                None => {
                    report.retried += 1;
                    redo(src, job.rect, fonts, &mut report)
                }
            };
            TileDone { job: i, rect: job.rect, pixels }
        })
        .collect::<Vec<_>>();
    (done, report)
}

/// Everything a background job reads, shared.
pub struct OwnedSource {
    pub items: Arc<Vec<DisplayItem>>,
    pub index: Arc<ItemIndex>,
    pub view: TileView,
    pub fonts: Arc<RasterFonts>,
    /// See [`TileSource::fast`].
    pub fast: Option<super::FastImageSet>,
}

impl OwnedSource {
    /// Prepare fonts for `jobs` from `fonts` (on this thread, see the module docs).
    pub fn prepare(items: Arc<Vec<DisplayItem>>, index: Arc<ItemIndex>, view: TileView, fonts: &FontContext, jobs: &[TileJob]) -> OwnedSource {
        let rf = prepare_raster_fonts(&items, fonts, view.scroll.0, view.scroll.1, cull_union(jobs, &view), view.fixed_origin);
        OwnedSource { items, index, view, fonts: Arc::new(rf), fast: None }
    }

    /// Raster one tile on this thread, with any fonts.
    pub fn raster_with(&self, rect: TileRect, fonts: &dyn TextRaster) -> Result<TilePixels, TileFailed> {
        catch_unwind(AssertUnwindSafe(|| raster_pixels(&self.items, Some(&self.index), rect, &self.view, self.fast.as_ref(), fonts))).map(Arc::new).map_err(|_| TileFailed)
    }
}

/// Tiles rastering in the pool for as long as the batch lives: see
/// [`spawn_tiles`].
pub struct TileBatch {
    group: Group,
    source: Arc<OwnedSource>,
    jobs: Vec<TileJob>,
    results: Arc<Mutex<Vec<(usize, Option<Vec<u32>>)>>>,
    cancelled: Arc<AtomicBool>,
    delivered: Vec<bool>,
}

/// Called when the last tile of a batch has been rastered (on the pool
/// thread that rastered it), so its owner can come and fetch the tiles.
pub type BatchNotify = Arc<dyn Fn() + Send + Sync>;

/// Queue `jobs` of `source` and return at once.
pub fn spawn_tiles(pool: &RasterPool, source: Arc<OwnedSource>, jobs: Vec<TileJob>) -> TileBatch {
    spawn_tiles_notify(pool, source, jobs, None)
}

/// [`spawn_tiles`] that calls `notify` once, after the last tile that was
/// not cancelled has been rastered.
pub fn spawn_tiles_notify(pool: &RasterPool, source: Arc<OwnedSource>, jobs: Vec<TileJob>, notify: Option<BatchNotify>) -> TileBatch {
    spawn_tiles_inner(pool, source, jobs, notify, None)
}

/// [`spawn_tiles_notify`] that calls `notify` after every tile instead of once at the
/// end, so its owner can take tiles in as they finish (it decides how often to act:
/// `notify` runs on the pool thread that rastered the tile; the second argument is
/// `true` for the last tile of the batch, which must not be skipped).
pub fn spawn_tiles_progress(pool: &RasterPool, source: Arc<OwnedSource>, jobs: Vec<TileJob>, notify: Arc<dyn Fn(bool) + Send + Sync>) -> TileBatch {
    spawn_tiles_inner(pool, source, jobs, None, Some(notify))
}

fn spawn_tiles_inner(pool: &RasterPool, source: Arc<OwnedSource>, jobs: Vec<TileJob>, notify: Option<BatchNotify>, progress: Option<Arc<dyn Fn(bool) + Send + Sync>>) -> TileBatch {
    let group = pool.group();
    let results = Arc::new(Mutex::new(Vec::with_capacity(jobs.len())));
    let cancelled = Arc::new(AtomicBool::new(false));
    let left = Arc::new(std::sync::atomic::AtomicUsize::new(jobs.len()));
    for (i, job) in jobs.iter().enumerate() {
        let (src, results, cancelled, rect) = (Arc::clone(&source), Arc::clone(&results), Arc::clone(&cancelled), job.rect);
        let (left, notify, progress) = (Arc::clone(&left), notify.clone(), progress.clone());
        group.spawn(job.priority, move || {
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            // A panic leaves no pixels: `take_done` rasters that tile again on the caller's thread.
            let pixels = catch_unwind(AssertUnwindSafe(|| raster_pixels(&src.items, Some(&src.index), rect, &src.view, src.fast.as_ref(), &*src.fonts))).ok();
            results.lock().unwrap_or_else(|e| e.into_inner()).push((i, pixels));
            let last = left.fetch_sub(1, Ordering::AcqRel) == 1;
            if let Some(p) = &progress {
                p(last);
            }
            if last {
                if let Some(n) = &notify {
                    n();
                }
            }
        });
    }
    let delivered = vec![false; jobs.len()];
    TileBatch { group, source, jobs, results, cancelled, delivered }
}

impl TileBatch {
    /// Tiles not finished yet (queued or running).
    pub fn pending(&self) -> usize {
        self.group.pending()
    }

    /// Wait for the tiles of `priority` and more urgent ones, rastering them
    /// on this thread when no pool thread has taken them.
    pub fn wait_through(&self, priority: Priority) {
        self.group.wait_through(priority);
    }

    /// Stop tiles not started yet (the page moved on); the ones running
    /// finish and are dropped.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    /// Lookups the batch's fonts missed so far.
    pub fn misses(&self) -> usize {
        self.source.fonts.misses()
    }

    /// The tiles finished since the last call. When the font snapshot missed
    /// something, these are rastered again here with `fonts`, the page's
    /// context (see the module docs). A job that panicked has no tile to
    /// give: [`TileBatch::finish`] rasters those again.
    pub fn take_done(&mut self, fonts: &FontContext) -> Vec<TileDone> {
        let mut got: Vec<(usize, Option<Vec<u32>>)> = std::mem::take(&mut *self.results.lock().unwrap_or_else(|e| e.into_inner()));
        got.sort_by_key(|(i, _)| *i);
        let missed = self.misses() > 0;
        let mut out = Vec::with_capacity(got.len());
        for (i, p) in got {
            self.delivered[i] = true;
            let rect = self.jobs[i].rect;
            let pixels = match p {
                Some(p) if !missed => Ok(Arc::new(p)),
                _ => self.source.raster_with(rect, fonts),
            };
            out.push(TileDone { job: i, rect, pixels });
        }
        out
    }

    /// Wait for everything and return the tiles not given out yet, including
    /// those whose job panicked (rastered again here, `Err` when that fails
    /// too). A cancelled batch gives out nothing more.
    pub fn finish(&mut self, fonts: &FontContext) -> Vec<TileDone> {
        self.group.wait_through(Priority::Behind);
        let mut done = self.take_done(fonts);
        if !self.cancelled.load(Ordering::Relaxed) {
            for i in 0..self.jobs.len() {
                if !self.delivered[i] {
                    self.delivered[i] = true;
                    let rect = self.jobs[i].rect;
                    done.push(TileDone { job: i, rect, pixels: self.source.raster_with(rect, fonts) });
                }
            }
        }
        done
    }
}

impl Drop for TileBatch {
    fn drop(&mut self) {
        self.cancel();
        self.group.cancel_queued();
    }
}

#[allow(dead_code)]
fn _assert_send_sync() {
    fn check<T: Send + Sync>() {}
    check::<OwnedSource>();
    check::<RasterFonts>();
    check::<ItemIndex>();
    check::<TileView>();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_gfx::{Color, FontId};

    /// The panic hooks are process-wide, so every test that rasters on a
    /// pool takes this lock and cannot see another test's injected panic.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Set: a thread outside the pool waits at the first tile with the injected
    /// panic until a pool thread has taken another one of them. Without it, a
    /// busy machine can let the calling thread raster every tile by itself.
    static HOLD_CALLER: AtomicBool = AtomicBool::new(false);

    pub(super) fn hold_caller_until_a_pool_panic(rect: TileRect) {
        if rect.x != INJECT_PANIC_X.load(Ordering::Relaxed) {
            return;
        }
        if std::thread::current().name().is_some_and(|n| n.starts_with("rh-raster")) {
            HOLD_CALLER.store(false, Ordering::Release);
            return;
        }
        let start = std::time::Instant::now();
        while HOLD_CALLER.load(Ordering::Acquire) && start.elapsed() < std::time::Duration::from_secs(60) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn items() -> Vec<DisplayItem> {
        let mut v = vec![DisplayItem::Rect { rect: Rect::new(0.0, 0.0, 600.0, 300.0), color: Color::rgb(240, 240, 255), radius: 0.0 }];
        for i in 0..12 {
            v.push(DisplayItem::Text {
                x: 10.0 + 40.0 * i as f32, y: 30.0 + 20.0 * i as f32, font: FontId(0), size: 16.0, color: Color::BLACK, text: format!("Tile text {i}"),
                letter_spacing: 0.0, word_spacing: 0.0, shadows: Box::default(), stroke: None, small_caps: false, oblique: false,
            });
        }
        v
    }

    fn jobs() -> Vec<TileJob> {
        let mut j = Vec::new();
        for ty in 0..3 {
            for tx in 0..4 {
                j.push(TileJob { rect: TileRect::new(tx * 64, ty * 64, 64, 64), priority: [Priority::Fixed, Priority::Visible, Priority::Ahead, Priority::Behind][(tx + ty) as usize % 4] });
            }
        }
        j
    }

    #[test]
    fn raster_workers_share_outlines_for_stroked_and_justified_glyphs() {
        let _serial = serial();
        let fonts = FontContext::new();
        let mut items = items();
        for (i, item) in items.iter_mut().enumerate() {
            if let DisplayItem::Text { stroke, color, small_caps, oblique, letter_spacing, word_spacing, .. } = item {
                *stroke = Some(crate::tree::GlyphStroke { width: 1.5, color: Color::BLACK, first: i % 2 == 0 });
                *color = Color::TRANSPARENT;
                *small_caps = i % 2 == 1;
                *oblique = i % 3 == 0;
                *letter_spacing = 0.5;
                *word_spacing = 2.0;
            }
        }
        let index = ItemIndex::build_items(&items, &[]);
        let src = TileSource { items: &items, index: Some(&index), view: TileView::new(1.5), fast: None };
        let pool = RasterPool::new(2);
        let (done, report) = raster_tiles(&pool, &src, &fonts, &jobs());
        assert_eq!((report.misses, report.retried, report.failed, report.redone_with_context), (0, 0, 0, false));
        let mut ink = false;
        for tile in done {
            let reference = raster_tile_indexed(&items, &index, tile.rect, &src.view, &fonts);
            ink |= reference.data.iter().any(|pixel| *pixel & 0x00ff_ffff == 0);
            assert_eq!(**tile.pixels.as_ref().unwrap(), reference.data);
        }
        assert!(ink);
    }

    #[test]
    fn panics_and_misses_fall_back_to_the_tab_thread() {
        let _serial = serial();
        let fonts = FontContext::new();
        let items = items();
        let index = ItemIndex::build_items(&items, &[]);
        let src = TileSource { items: &items, index: Some(&index), view: TileView::new(1.5), fast: None };
        let jobs = jobs();
        let reference: Vec<Vec<u32>> = jobs.iter().map(|j| raster_tile_indexed(&items, &index, j.rect, &src.view, &fonts).data).collect();
        let pool = RasterPool::new(2);
        INJECT_PANIC_X.store(i32::MIN, Ordering::Relaxed);
        INJECT_PANIC_ALWAYS.store(false, Ordering::Relaxed);

        // Plain: identical to the tab thread's own paint.
        let (done, report) = raster_tiles(&pool, &src, &fonts, &jobs);
        assert_eq!((report.misses, report.retried, report.failed, report.redone_with_context), (0, 0, 0, false));
        for (d, r) in done.iter().zip(&reference) {
            assert_eq!(**d.pixels.as_ref().unwrap(), *r);
        }

        // A panic on pool threads: retried on this thread, same pixels, pool alive.
        INJECT_PANIC_X.store(64, Ordering::Relaxed);
        HOLD_CALLER.store(true, Ordering::Release);
        let (done, report) = raster_tiles(&pool, &src, &fonts, &jobs);
        assert!(!HOLD_CALLER.swap(false, Ordering::AcqRel), "no pool thread took a tile");
        assert_eq!(report.failed, 0);
        assert!(report.retried > 0);
        for (d, r) in done.iter().zip(&reference) {
            assert_eq!(**d.pixels.as_ref().unwrap(), *r);
        }
        assert!(pool.stats().panics > 0);

        // A panic everywhere: those tiles fail, the others are fine.
        INJECT_PANIC_ALWAYS.store(true, Ordering::Relaxed);
        let (done, report) = raster_tiles(&pool, &src, &fonts, &jobs);
        INJECT_PANIC_X.store(i32::MIN, Ordering::Relaxed);
        INJECT_PANIC_ALWAYS.store(false, Ordering::Relaxed);
        assert_eq!(report.failed, 3);
        for (d, r) in done.iter().zip(&reference) {
            if d.rect.x == 64 {
                assert!(d.pixels.is_err());
            } else {
                assert_eq!(**d.pixels.as_ref().unwrap(), *r);
            }
        }
        let (done, _) = raster_tiles(&pool, &src, &fonts, &jobs);
        assert!(done.iter().all(|d| d.pixels.is_ok()), "the pool still works");

        // A snapshot prepared for nothing misses every text: all tiles are
        // rastered again with the context, so the pixels are still right.
        let empty = prepare_raster_fonts(&[], &fonts, 0.0, 0.0, Rect::new(0.0, 0.0, 1.0, 1.0), (0.0, 0.0));
        let (done, report) = raster_tiles_checked(&pool, &src, &fonts, &empty, &jobs);
        assert!(report.misses > 0 && report.redone_with_context, "{report:?}");
        for (d, r) in done.iter().zip(&reference) {
            assert_eq!(**d.pixels.as_ref().unwrap(), *r);
        }
    }

    #[test]
    fn a_background_batch_gives_the_urgent_tiles_first_and_the_rest_later() {
        let _serial = serial();
        let fonts = FontContext::new();
        let items = Arc::new(items());
        let index = Arc::new(ItemIndex::build_items(&items, &[]));
        let view = TileView::new(1.0);
        let jobs = jobs();
        let reference: Vec<Vec<u32>> = jobs.iter().map(|j| raster_tile_indexed(&items, &index, j.rect, &view, &fonts).data).collect();
        for threads in [0, 2] {
            let pool = RasterPool::new(threads);
            let source = Arc::new(OwnedSource::prepare(Arc::clone(&items), Arc::clone(&index), view, &fonts, &jobs));
            let mut batch = spawn_tiles(&pool, source, jobs.clone());
            batch.wait_through(Priority::Visible);
            let urgent = batch.take_done(&fonts);
            let want = jobs.iter().filter(|j| j.priority <= Priority::Visible).count();
            assert!(urgent.len() >= want, "{} of {want}", urgent.len());
            let mut all = urgent;
            all.extend(batch.finish(&fonts));
            all.sort_by_key(|d| d.job);
            assert_eq!(all.len(), jobs.len());
            for (d, r) in all.iter().zip(&reference) {
                assert_eq!(**d.pixels.as_ref().unwrap(), *r, "{threads} threads");
            }
            assert_eq!(batch.pending(), 0);
        }
    }

    #[test]
    fn a_dropped_batch_is_cancelled() {
        let _serial = serial();
        let fonts = FontContext::new();
        let items = Arc::new(items());
        let index = Arc::new(ItemIndex::build_items(&items, &[]));
        let jobs = jobs();
        let pool = RasterPool::new(0);
        let source = Arc::new(OwnedSource::prepare(items, index, TileView::new(1.0), &fonts, &jobs));
        let batch = spawn_tiles(&pool, Arc::clone(&source), jobs);
        assert_eq!(pool.queued(), 12);
        drop(batch);
        assert_eq!(pool.queued(), 0, "queued work of a dropped batch is discarded");
        assert_eq!(Arc::strong_count(&source), 1, "and lets go of the shared source");
    }

    #[test]
    fn a_batch_tells_its_owner_once_when_it_is_done() {
        let _serial = serial();
        let fonts = FontContext::new();
        let items = Arc::new(items());
        let index = Arc::new(ItemIndex::build_items(&items, &[]));
        let jobs = jobs();
        let pool = RasterPool::new(2);
        let source = Arc::new(OwnedSource::prepare(items, index, TileView::new(1.0), &fonts, &jobs));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let mut batch = spawn_tiles_notify(&pool, source, jobs.clone(), Some(Arc::new(move || { c.fetch_add(1, Ordering::SeqCst); })));
        batch.wait_through(Priority::Behind);
        assert_eq!(batch.take_done(&fonts).len(), jobs.len());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_progress_batch_tells_its_owner_after_every_tile_and_marks_the_last() {
        let _serial = serial();
        let fonts = FontContext::new();
        let items = Arc::new(items());
        let index = Arc::new(ItemIndex::build_items(&items, &[]));
        let jobs = jobs();
        let pool = RasterPool::new(2);
        let source = Arc::new(OwnedSource::prepare(items, index, TileView::new(1.0), &fonts, &jobs));
        let (calls, lasts) = (Arc::new(std::sync::atomic::AtomicUsize::new(0)), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        let (c, l) = (Arc::clone(&calls), Arc::clone(&lasts));
        let mut batch = spawn_tiles_progress(&pool, source, jobs.clone(), Arc::new(move |last| {
            c.fetch_add(1, Ordering::SeqCst);
            if last {
                l.fetch_add(1, Ordering::SeqCst);
            }
        }));
        batch.wait_through(Priority::Behind);
        assert_eq!(batch.take_done(&fonts).len(), jobs.len());
        assert_eq!(calls.load(Ordering::SeqCst), jobs.len());
        assert_eq!(lasts.load(Ordering::SeqCst), 1);
    }

    /// A smooth image drawn smaller than it is: the quicker bilinear scaling and the exact one differ.
    fn scaled_image() -> (Vec<DisplayItem>, usize) {
        let (w, h) = (200u32, 200u32);
        let mut rgba = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
                rgba.extend_from_slice(&[(fx * 255.0) as u8, (fy * 255.0) as u8, (((fx * 40.0).sin() * 0.5 + 0.5) * 255.0) as u8, 255]);
            }
        }
        let image = Arc::new(rabbithole_gfx::image::Image::new(w, h, rgba));
        let key = Arc::as_ptr(&image) as usize;
        let rect = Rect::new(0.0, 0.0, 130.0, 130.0);
        let src = Rect::new(0.0, 0.0, w as f32, h as f32);
        (vec![DisplayItem::Image { rect, src, image, opacity: 1.0, zoom: 1.0, pixelated: false }], key)
    }

    fn grid_jobs() -> Vec<TileJob> {
        (0..3).flat_map(|ty| (0..3).map(move |tx| TileJob { rect: TileRect::new(tx * 64, ty * 64, 64, 64), priority: Priority::Visible })).collect()
    }

    #[test]
    fn pool_tiles_use_the_fast_images_of_their_job() {
        let _serial = serial();
        let fonts = FontContext::new();
        let (items, key) = scaled_image();
        let index = ItemIndex::build_items(&items, &[]);
        let jobs = grid_jobs();
        let view = TileView::new(1.0);
        let set: crate::paint::FastImageSet = Arc::new(std::iter::once(key).collect());
        // The tab thread never has the set: only the jobs carry it.
        assert!(crate::paint::fast_images().is_none());
        let exact: Vec<Vec<u32>> = jobs.iter().map(|j| raster_tile_indexed(&items, &index, j.rect, &view, &fonts).data).collect();
        let fast: Vec<Vec<u32>> = crate::paint::with_fast_images(Some(&set), || jobs.iter().map(|j| raster_tile_indexed(&items, &index, j.rect, &view, &fonts).data).collect());
        assert!(crate::paint::fast_images().is_none(), "the set is put back");
        assert_ne!(exact, fast, "the test image must scale differently when fast");

        let pool = RasterPool::new(2);
        let run = |fast_set: Option<&crate::paint::FastImageSet>| {
            let src = TileSource { items: &items, index: Some(&index), view, fast: fast_set };
            let (done, report) = raster_tiles(&pool, &src, &fonts, &jobs);
            assert_eq!((report.retried, report.failed), (0, 0));
            done.into_iter().map(|d| (*d.pixels.unwrap()).clone()).collect::<Vec<_>>()
        };
        assert_eq!(run(Some(&set)), fast, "pool tiles are drawn fast when the job says so");
        assert_eq!(run(None), exact, "and exact afterwards: nothing is left installed on pool threads");
        assert_eq!(run(Some(&set)), fast);
        assert_eq!(run(None), exact);

        // Background batches: wait without helping, so pool threads raster every tile.
        let items = Arc::new(items);
        let index = Arc::new(index);
        for (fast_set, want) in [(Some(set.clone()), &fast), (None, &exact)] {
            let mut source = OwnedSource::prepare(Arc::clone(&items), Arc::clone(&index), view, &fonts, &jobs);
            source.fast = fast_set;
            let mut batch = spawn_tiles(&pool, Arc::new(source), jobs.clone());
            let start = std::time::Instant::now();
            while batch.pending() > 0 && start.elapsed() < std::time::Duration::from_secs(20) {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let mut done = batch.take_done(&fonts);
            done.sort_by_key(|d| d.job);
            assert_eq!(done.len(), jobs.len());
            for d in done {
                assert_eq!(*d.pixels.unwrap(), want[d.job]);
            }
        }
    }
}
