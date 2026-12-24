//! Scroll performance measurements, off by default.
//!
//! Android browser and preview: `adb shell setprop debug.rabbithole.scrollstats 1`
//! (re-read every few seconds, no restart needed). Both lab APKs enable the
//! UI counters automatically. Desktop: `RH_SCROLL_STATS=1`. While
//! scrolling, one `rh-scroll ...` line per second goes to logcat (tag
//! RabbitHole) or stderr. When off, every hook is one relaxed atomic load.
//!
//! UI side (per period): `frames` redraws and their duration (mean/p95/max
//! ms), `cb` redraws where the viewport reached outside the painted canvas
//! (count/worst missing device px), `lat` ms from a scroll message to the first
//! frame painted at or past that position (mean/p95/count; `unans` = messages
//! that never got such a frame within 1.5 s, normal when the canvas is reused),
//! `stall` the longest UI event handler and its kind.
//!
//! Content side (period sums, ms): `full`/`part` paints, `paint` total (sum/worst), of
//! which `layout` (display list flush), `base` (canvas raster), `layers`,
//! `copy` (frame copy and pixel conversion); `scrollev` scroll event handlers,
//! `tick` timers/rAF/image installs, `render` update-the-rendering, `img`
//! image installs (count/ms, included in `tick`). The rest of `paint`:
//! `present` (child frames), `plan` (fixed/sticky layer planning), `tail`
//! (overlays, scroll containers, video planes and the frame struct).
//!
//! UI redraw split (`ui ...`, ms per redraw): `clear` canvas clear, `frame`
//! page composition (base blit, layers, video), `chrome` scrollbar, bars and
//! popups, `embed` of `frame` the embedded documents of other sites,
//! `tabs`/`tool` of chrome the tab bar and toolbar (`toolhit` redraws that
//! reused the saved bars). Android window buffer, ms per presented frame
//! (`upresented`, on the present thread unless `debug.rabbithole.presentsync`
//! is 1): `lock`/`copy`/`post` the lock, pixel copy and unlock-and-post,
//! `lockcpu`/`postcpu` the CPU time of the thread inside lock and post (the
//! rest waits for a free buffer or the queue). `udropped` frames replaced
//! before they were presented, `udeferred` redraws postponed until a canvas
//! buffer came back from the present thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

static ON: AtomicBool = AtomicBool::new(false);
static LAST_CHECK_MS: AtomicU64 = AtomicU64::new(u64::MAX);

/// Whether the statistics are on.
#[inline]
pub fn on() -> bool {
    ON.load(Relaxed)
}

/// Re-read the switch (cheap; at most once per 3 s). UI thread.
pub fn refresh() {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let last = LAST_CHECK_MS.load(Relaxed);
    if last != u64::MAX && now.saturating_sub(last) < 3000 {
        return;
    }
    LAST_CHECK_MS.store(now, Relaxed);
    ON.store(read_switch(), Relaxed);
}

#[cfg(target_os = "android")]
fn read_switch() -> bool {
    // Both lab modes always measure the UI. The browser and preview use
    // the device property for on-demand measurements.
    crate::lab::enabled() || crate::gui::memlog::system_property("debug.rabbithole.scrollstats") == "1"
}

#[cfg(not(target_os = "android"))]
fn read_switch() -> bool {
    std::env::var_os("RH_SCROLL_STATS").is_some()
}

fn log_line(line: &str) {
    #[cfg(target_os = "android")]
    log::info!("rh-scroll {line}");
    #[cfg(not(target_os = "android"))]
    eprintln!("rh-scroll {line}");
}

/// A free-form diagnostic line (only when on).
pub fn trace(line: &str) {
    if on() {
        log_line(line);
    }
}

static CONTENT_PROCESS: AtomicBool = AtomicBool::new(false);
static CONTENT_LAST_MS: AtomicU64 = AtomicU64::new(0);

/// Mark this process as a renderer: no UI report collects its content
/// counters, so [`content_report`] logs them.
pub fn content_process() {
    CONTENT_PROCESS.store(true, Relaxed);
}

/// Renderer processes: log the content counters (`rh-scroll content
/// ...`, same fields as the UI line) at most once per second. Called by
/// the content thread after a paint. Re-reads the switch like [`refresh`].
pub fn content_report() {
    if !CONTENT_PROCESS.load(Relaxed) {
        return;
    }
    refresh();
    if !on() {
        return;
    }
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1;
    let last = CONTENT_LAST_MS.load(Relaxed);
    if last == 0 {
        CONTENT_LAST_MS.store(now, Relaxed);
        return;
    }
    if now.saturating_sub(last) < 1000 || CONTENT_LAST_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let ms = |c: C| take(c) as f32 / 1000.0;
    let line = format!(
        "content dt={:.1}s full={} part={} paint={:.1}/{:.1} layout={:.1} base={:.1} layers={:.1} copy={:.1} scrollev={}/{:.1} tick={}/{:.1} render={:.1} img={}/{:.1} js={:.1}/{:.1} present={:.1} plan={:.1} tail={:.1} cbytes={} tiles={}/{} tile_ms={:.1} index_ms={:.2} ahead={}/{}/{}/{} aheadvh={} vel={}",
        (now - last) as f32 / 1000.0,
        take(C::Full),
        take(C::Partial),
        ms(C::PaintUs),
        take(C::PaintMaxUs) as f32 / 1000.0,
        ms(C::LayoutUs),
        ms(C::BaseUs),
        ms(C::LayersUs),
        ms(C::CopyUs),
        take(C::ScrollEvN),
        ms(C::ScrollEvUs),
        take(C::TickN),
        ms(C::TickUs),
        ms(C::RenderUs),
        rabbithole_engine::IMAGE_INSTALLS.swap(0, Relaxed),
        rabbithole_engine::IMAGE_INSTALL_US.swap(0, Relaxed) as f32 / 1000.0,
        rabbithole_engine::SCRIPT_TIMER_US.swap(0, Relaxed) as f32 / 1000.0,
        rabbithole_engine::SCRIPT_TIMER_MAX_US.swap(0, Relaxed) as f32 / 1000.0,
        ms(C::PresentUs),
        ms(C::PlanUs),
        ms(C::TailUs),
        take(C::CopyBytes),
        take(C::TilesRastered),
        take(C::TilesReused),
        ms(C::TileRasterUs),
        ms(C::TileIndexUs),
        take(C::AheadPending),
        take(C::TilesProgressive),
        take(C::BatchesDropped),
        take(C::TilesEvicted),
        take_keep(C::AheadVh),
        take_keep(C::VelEst),
    );
    log_line(&line);
}

/// Content-side counters.
#[derive(Clone, Copy)]
pub enum C {
    Full,
    Partial,
    PaintUs,
    PaintMaxUs,
    LayoutUs,
    BaseUs,
    LayersUs,
    CopyUs,
    ScrollEvN,
    ScrollEvUs,
    TickN,
    TickUs,
    RenderUs,
    PresentUs,
    PlanUs,
    TailUs,
    UiClearUs,
    UiFrameUs,
    UiChromeUs,
    UiLockUs,
    UiCopyUs,
    UiPostUs,
    UiTabBarUs,
    UiToolbarUs,
    UiToolbarHits,
    UiLockCpuUs,
    UiPostCpuUs,
    UiPresented,
    UiDropped,
    UiDeferred,
    UiEmbedUs,
    CopyBytes,
    UiWinBytes,
    TilesRastered,
    TilesReused,
    TileRasterUs,
    /// UI side: tiles taken with new pixels, tiles already held, bytes of
    /// the new ones, and window px of the damage the tiles give.
    TilesSent,
    TilesSame,
    TileBytes,
    TileDamagePx,
    /// UI side: time copying the tiles of a frame to the window canvas and
    /// the minor page faults the UI thread took meanwhile.
    UiBlitUs,
    UiBlitFaults,
    /// Content side: time building the item index of the tiled base.
    TileIndexUs,
    /// Measurement variants of the tile copy (see `blit_bench`).
    UiBlitBUs,
    UiBlitCUs,
    UiBlitDUs,
    /// UI side: time keeping the window's copy of the page when a frame arrives.
    UiRetainUs,
    /// Present thread: CPU time of a whole present (either path) and GPU
    /// presents that failed and fell back to the CPU.
    UiPresCpuUs,
    UiGpuFallbacks,
    /// GPU tile path: frames drawn from tiles, tiles uploaded, bytes, draws and texture binds.
    UiGpuFrames,
    UiGpuUploads,
    UiGpuUpBytes,
    UiGpuDraws,
    UiGpuBinds,
    /// Of the uploads, those of a changed part of a tile, and their bytes.
    UiGpuPartUp,
    UiGpuPartBytes,
    /// Content side, tiled base: margin tiles still missing when a frame went out; margin tiles
    /// taken in before their batch was done; batches dropped by a list change; tiles whose
    /// pixels the budget let go; the margin ahead (viewport heights x 100, last paint) and the
    /// estimated scroll speed (css px/s, last estimate).
    AheadPending,
    TilesProgressive,
    BatchesDropped,
    TilesEvicted,
    AheadVh,
    VelEst,
}
const NC: usize = C::VelEst as usize + 1;
#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicU64 = AtomicU64::new(0);
static VALUES: [AtomicU64; NC] = [ZERO; NC];

/// Start a timer (only when on).
#[inline]
pub fn start() -> Option<Instant> {
    if on() { Some(Instant::now()) } else { None }
}

/// Add the time since `t` (from [`start`]) to a microsecond counter.
#[inline]
pub fn end(c: C, t: Option<Instant>) {
    if let Some(t) = t {
        VALUES[c as usize].fetch_add(t.elapsed().as_micros() as u64, Relaxed);
    }
}

/// Add `us` microseconds to a counter (only when on).
#[inline]
pub fn add(c: C, us: u64) {
    if on() {
        VALUES[c as usize].fetch_add(us, Relaxed);
    }
}

/// Like [`end`] for the paint total: also keeps the worst paint.
#[inline]
pub fn end_paint(t: Option<Instant>) {
    if let Some(t) = t {
        let us = t.elapsed().as_micros() as u64;
        VALUES[C::PaintUs as usize].fetch_add(us, Relaxed);
        VALUES[C::PaintMaxUs as usize].fetch_max(us, Relaxed);
    }
}

/// Set a gauge (only when on); it reads 0 again after a report.
#[inline]
pub fn set(c: C, v: u64) {
    if on() {
        VALUES[c as usize].store(v, Relaxed);
    }
}

/// Count an event (only when on).
#[inline]
pub fn count(c: C) {
    if on() {
        VALUES[c as usize].fetch_add(1, Relaxed);
    }
}

fn take(c: C) -> u64 {
    VALUES[c as usize].swap(0, Relaxed)
}

fn stats(v: &mut [f32]) -> (f32, f32, f32) {
    if v.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let mean = v.iter().sum::<f32>() / v.len() as f32;
    let p95 = v[((v.len() as f32 * 0.95).ceil() as usize).clamp(1, v.len()) - 1];
    (mean, p95, v[v.len() - 1])
}

/// UI-side state of the current period.
pub struct ScrollStats {
    period_start: Instant,
    sends: u32,
    frames: Vec<f32>,
    cb_frames: u32,
    cb_max_px: f32,
    /// Sum over the redraws of the share of the view without pixels, and the redraws with more
    /// than a quarter and more than half of it missing.
    blank_sum: f32,
    blank_quarter: u32,
    blank_half: u32,
    /// The part of `blank_sum` beyond the painted canvas.
    blank_edge: f32,
    lat: Vec<f32>,
    unanswered: u32,
    pending: VecDeque<(Instant, f32, bool)>,
    last_sent_y: f32,
    stall: (f32, &'static str),
}

impl ScrollStats {
    pub fn new() -> ScrollStats {
        ScrollStats {
            period_start: Instant::now(),
            sends: 0,
            frames: Vec::new(),
            cb_frames: 0,
            cb_max_px: 0.0,
            blank_sum: 0.0,
            blank_quarter: 0,
            blank_half: 0,
            blank_edge: 0.0,
            lat: Vec::new(),
            unanswered: 0,
            pending: VecDeque::new(),
            last_sent_y: 0.0,
            stall: (0.0, ""),
        }
    }

    /// A `Scroll` message to the content thread, for vertical position `y`.
    pub fn sent(&mut self, y: f32) {
        if !on() {
            return;
        }
        self.sends += 1;
        if self.pending.len() >= 128 {
            self.pending.pop_front();
            self.unanswered += 1;
        }
        self.pending.push_back((Instant::now(), y, y >= self.last_sent_y));
        self.last_sent_y = y;
    }

    /// A frame painted for vertical scroll `y` arrived.
    pub fn frame_arrived(&mut self, y: f32) {
        if !on() {
            return;
        }
        let now = Instant::now();
        let lat = &mut self.lat;
        self.pending.retain(|&(t, at, down)| {
            if (down && y >= at) || (!down && y <= at) {
                if lat.len() < 2048 {
                    lat.push(now.duration_since(t).as_secs_f32() * 1000.0);
                }
                false
            } else {
                true
            }
        });
    }

    /// A window redraw took `ms`; the viewport lacked `missing_px` device px
    /// of painted canvas and `share` (0 to 1) of its area, `edge` of it beyond the canvas.
    pub fn redraw(&mut self, ms: f32, missing_px: f32, (share, edge): (f32, f32)) {
        if !on() {
            return;
        }
        if self.frames.len() < 2048 {
            self.frames.push(ms);
        }
        if missing_px > 0.5 {
            self.cb_frames += 1;
            self.cb_max_px = self.cb_max_px.max(missing_px);
        }
        self.blank_sum += share;
        self.blank_edge += edge;
        self.blank_quarter += u32::from(share > 0.25);
        self.blank_half += u32::from(share > 0.5);
    }

    /// A UI event handler ran for `ms`.
    pub fn stall(&mut self, kind: &'static str, ms: f32) {
        if on() && ms > self.stall.0 {
            self.stall = (ms, kind);
        }
    }

    /// Log the period line when a second has passed and something scrolled.
    pub fn report(&mut self) {
        refresh();
        if !on() || self.period_start.elapsed() < Duration::from_secs(1) {
            return;
        }
        let dt = self.period_start.elapsed().as_secs_f32();
        let (full, part) = (take_keep(C::Full), take_keep(C::Partial));
        let paints = full + part;
        if self.sends == 0 && paints == 0 {
            // Idle: drop what accumulated (chrome redraws) and start over.
            self.reset();
            return;
        }
        let ms = |c: C| take(c) as f32 / 1000.0;
        let (fm, fp, fx) = stats(&mut self.frames);
        let (lm, lp, _) = stats(&mut self.lat);
        let now = Instant::now();
        let before = self.pending.len();
        self.pending.retain(|&(t, _, _)| now.duration_since(t) < Duration::from_millis(1500));
        self.unanswered += (before - self.pending.len()) as u32;
        let line = format!(
            "dt={dt:.1}s sends={} frames={} ui_ms={fm:.1}/{fp:.1}/{fx:.1} cb={}/{:.0}px blank={:.1}/{}/{}/{:.1} lat_ms={lm:.1}/{lp:.1}({}) unans={} stall={:.1}({}) | full={full} part={part} paint={:.1}/{:.1} layout={:.1} base={:.1} layers={:.1} copy={:.1} scrollev={}/{:.1} tick={}/{:.1} render={:.1} img={}/{:.1} present={:.1} plan={:.1} tail={:.1} cbytes={} tiles={}/{} tile_ms={:.1} index_ms={:.2} ahead={}/{}/{}/{} aheadvh={} vel={}",
            self.sends,
            self.frames.len(),
            self.cb_frames,
            self.cb_max_px,
            100.0 * self.blank_sum / self.frames.len().max(1) as f32,
            self.blank_quarter,
            self.blank_half,
            100.0 * self.blank_edge / self.frames.len().max(1) as f32,
            self.lat.len(),
            self.unanswered,
            self.stall.0,
            self.stall.1,
            ms(C::PaintUs),
            take(C::PaintMaxUs) as f32 / 1000.0,
            ms(C::LayoutUs),
            ms(C::BaseUs),
            ms(C::LayersUs),
            ms(C::CopyUs),
            take(C::ScrollEvN),
            ms(C::ScrollEvUs),
            take(C::TickN),
            ms(C::TickUs),
            ms(C::RenderUs),
            rabbithole_engine::IMAGE_INSTALLS.swap(0, Relaxed),
            rabbithole_engine::IMAGE_INSTALL_US.swap(0, Relaxed) as f32 / 1000.0,
            ms(C::PresentUs),
            ms(C::PlanUs),
            ms(C::TailUs),
            take(C::CopyBytes),
            take(C::TilesRastered),
            take(C::TilesReused),
            ms(C::TileRasterUs),
            ms(C::TileIndexUs),
            take(C::AheadPending),
            take(C::TilesProgressive),
            take(C::BatchesDropped),
            take(C::TilesEvicted),
            take_keep(C::AheadVh),
            take_keep(C::VelEst),
        );
        let n = self.frames.len().max(1) as f32;
        let per = |c: C| take(c) as f32 / 1000.0 / n;
        let presented = take(C::UiPresented);
        let np = presented.max(1) as f32;
        let pp = |c: C| take(c) as f32 / 1000.0 / np;
        let line = format!("{line} | ui_split uclear={:.1} uframe={:.1} uembed={:.1} uchrome={:.1} ulock={:.1} ucopy={:.1} upost={:.1} utabs={:.1} utool={:.1} utoolhit={} ulockcpu={:.1} upostcpu={:.1} upresented={presented} udropped={} udeferred={} winbytes={} tsent={} tsame={} tbytes={} tdmg={} ublit={:.2} ufault={:.1} ublitB={:.2} ublitC={:.2} ublitD={:.2} uretain={:.2} upres={:.1} gpufb={} gpuframes={} gpuup={} gpubytes={} gpudraws={} gpubinds={} gpupartup={} gpupartbytes={} gpupaths={}", per(C::UiClearUs), per(C::UiFrameUs), per(C::UiEmbedUs), per(C::UiChromeUs), pp(C::UiLockUs), pp(C::UiCopyUs), pp(C::UiPostUs), per(C::UiTabBarUs), per(C::UiToolbarUs), take(C::UiToolbarHits), pp(C::UiLockCpuUs), pp(C::UiPostCpuUs), take(C::UiDropped), take(C::UiDeferred), take(C::UiWinBytes), take(C::TilesSent), take(C::TilesSame), take(C::TileBytes), take(C::TileDamagePx), per(C::UiBlitUs), take(C::UiBlitFaults) as f32 / 1000.0 / n, per(C::UiBlitBUs), per(C::UiBlitCUs), per(C::UiBlitDUs), per(C::UiRetainUs), pp(C::UiPresCpuUs), take(C::UiGpuFallbacks), take(C::UiGpuFrames), take(C::UiGpuUploads), take(C::UiGpuUpBytes), take(C::UiGpuDraws), take(C::UiGpuBinds), take(C::UiGpuPartUp), take(C::UiGpuPartBytes), super::gpu::ui::take_paths());
        log_line(&line);
        self.reset();
    }

    fn reset(&mut self) {
        self.period_start = Instant::now();
        self.sends = 0;
        self.frames.clear();
        self.cb_frames = 0;
        self.cb_max_px = 0.0;
        self.blank_sum = 0.0;
        self.blank_quarter = 0;
        self.blank_half = 0;
        self.blank_edge = 0.0;
        self.lat.clear();
        self.unanswered = 0;
        self.stall = (0.0, "");
        for c in [C::Full, C::Partial, C::PaintUs, C::PaintMaxUs, C::LayoutUs, C::BaseUs, C::LayersUs, C::CopyUs, C::ScrollEvN, C::ScrollEvUs, C::TickN, C::TickUs, C::RenderUs, C::PresentUs, C::PlanUs, C::TailUs, C::UiClearUs, C::UiFrameUs, C::UiChromeUs, C::UiLockUs, C::UiCopyUs, C::UiPostUs, C::UiTabBarUs, C::UiToolbarUs, C::UiToolbarHits, C::UiLockCpuUs, C::UiPostCpuUs, C::UiPresented, C::UiDropped, C::UiDeferred, C::UiEmbedUs, C::CopyBytes, C::UiWinBytes, C::TilesRastered, C::TilesReused, C::TileRasterUs, C::TilesSent, C::TilesSame, C::TileBytes, C::TileDamagePx, C::UiBlitUs, C::UiBlitFaults, C::TileIndexUs, C::UiBlitBUs, C::UiBlitCUs, C::UiBlitDUs, C::UiRetainUs, C::UiPresCpuUs, C::UiGpuFallbacks, C::UiGpuFrames, C::UiGpuUploads, C::UiGpuUpBytes, C::UiGpuDraws, C::UiGpuBinds, C::UiGpuPartUp, C::UiGpuPartBytes, C::AheadPending, C::TilesProgressive, C::BatchesDropped, C::TilesEvicted] {
            take(c);
        }
        rabbithole_engine::IMAGE_INSTALLS.store(0, Relaxed);
        rabbithole_engine::IMAGE_INSTALL_US.store(0, Relaxed);
    }
}

fn take_keep(c: C) -> u64 {
    VALUES[c as usize].load(Relaxed)
}

/// Minor page faults of the calling thread so far (0 where unknown).
pub fn thread_minor_faults() -> u64 {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        const RUSAGE_THREAD: libc::c_int = 1;
        // SAFETY: getrusage fills a plain struct we own.
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrusage(RUSAGE_THREAD, &mut ru) } == 0 {
            return ru.ru_minflt as u64;
        }
    }
    0
}
