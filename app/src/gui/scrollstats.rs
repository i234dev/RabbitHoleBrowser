//! Scroll performance measurements, off by default.
//!
//! Android: `adb shell setprop debug.rabbithole.scrollstats 1` (re-read every
//! few seconds, no restart needed). Desktop: `RH_SCROLL_STATS=1`. While
//! scrolling, one `rh-scroll ...` line per second goes to logcat (tag
//! RabbitHole) or stderr. When off, every hook is one relaxed atomic load.
//!
//! UI side (per period): `frames` redraws and their duration (mean/p95/max
//! ms), `cb` redraws where the viewport reached outside the painted canvas
//! (count/worst missing device px), `lat` ms from a scroll message to the first
//! frame painted at or past that position (mean/p95/count; `unans` = messages
//! that never got such a frame within 1.5 s, normal when the canvas is reused),
//! `stall` the longest UI event handler and its kind.
//! `cb_top`/`cb_bottom` count redraws that reached past each corresponding
//! painted edge. A redraw can contribute to both counts.
//!
//! Content side (period sums, ms): `full`/`part` paints, `paint` total (sum/worst), of
//! which `layout` (display list flush), `base` (canvas raster), `layers`,
//! `copy` (frame copy and pixel conversion); `scrollev` scroll event handlers,
//! `tick` timers/rAF/image installs, `render` update-the-rendering, `img`
//! image installs (count/ms, included in `tick`). The rest of `paint`:
//! `present` (child frames), `plan` (fixed/sticky layer planning), `tail`
//! (overlays, scroll containers, video planes and the frame struct).
//! Within `base`, `base_shift` measures movement of reused rows, and
//! `base_replay` measures clearing and repainting `base_pixels` device pixels.
//!
//! UI redraw split (`ui ...`, ms per redraw): `clear` canvas clear, `frame`
//! page composition (base blit, layers, video), `chrome` scrollbar, bars and
//! popups, `tabs`/`tool` of which tab bar and toolbar (`toolhit` redraws that reused the saved bars), `lock`/`copy`/`post` the window-buffer lock, pixel copy and
//! unlock-and-post (queue wait shows up in `lock`).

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
    crate::gui::memlog::system_property("debug.rabbithole.scrollstats") == "1"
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
    BaseShiftUs,
    BaseReplayUs,
    BasePaintPixels,
}
const NC: usize = C::BasePaintPixels as usize + 1;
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

/// Like [`end`] for the paint total: also keeps the worst paint.
#[inline]
pub fn end_paint(t: Option<Instant>) {
    if let Some(t) = t {
        let us = t.elapsed().as_micros() as u64;
        VALUES[C::PaintUs as usize].fetch_add(us, Relaxed);
        VALUES[C::PaintMaxUs as usize].fetch_max(us, Relaxed);
    }
}

pub fn end_base_replay(t: Option<Instant>, pixels: u64) {
    if let Some(t) = t {
        end(C::BaseReplayUs, Some(t));
        VALUES[C::BasePaintPixels as usize].fetch_add(pixels, Relaxed);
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
    cb_top: u32,
    cb_bottom: u32,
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
            cb_top: 0,
            cb_bottom: 0,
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
    /// of painted canvas.
    pub fn redraw(&mut self, ms: f32, (top, bottom): (f32, f32)) {
        if !on() {
            return;
        }
        if self.frames.len() < 2048 {
            self.frames.push(ms);
        }
        if top + bottom > 0.5 {
            self.cb_frames += 1;
            self.cb_max_px = self.cb_max_px.max(top + bottom);
        }
        self.cb_top += u32::from(top > 0.5);
        self.cb_bottom += u32::from(bottom > 0.5);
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
            "dt={dt:.1}s sends={} frames={} ui_ms={fm:.1}/{fp:.1}/{fx:.1} cb={}/{:.0}px lat_ms={lm:.1}/{lp:.1}({}) unans={} stall={:.1}({}) | full={full} part={part} paint={:.1}/{:.1} layout={:.1} base={:.1} layers={:.1} copy={:.1} scrollev={}/{:.1} tick={}/{:.1} render={:.1} img={}/{:.1} present={:.1} plan={:.1} tail={:.1}",
            self.sends,
            self.frames.len(),
            self.cb_frames,
            self.cb_max_px,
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
        );
        let n = self.frames.len().max(1) as f32;
        let per = |c: C| take(c) as f32 / 1000.0 / n;
        let line = format!("{line} | ui_split uclear={:.1} uframe={:.1} uchrome={:.1} ulock={:.1} ucopy={:.1} upost={:.1} utabs={:.1} utool={:.1} utoolhit={}", per(C::UiClearUs), per(C::UiFrameUs), per(C::UiChromeUs), per(C::UiLockUs), per(C::UiCopyUs), per(C::UiPostUs), per(C::UiTabBarUs), per(C::UiToolbarUs), take(C::UiToolbarHits));
        let line = format!("{line} | cb_top={} cb_bottom={} base_shift={:.1} base_replay={:.1} base_pixels={}",
            self.cb_top, self.cb_bottom, ms(C::BaseShiftUs), ms(C::BaseReplayUs), take(C::BasePaintPixels));
        log_line(&line);
        self.reset();
    }

    fn reset(&mut self) {
        self.period_start = Instant::now();
        self.sends = 0;
        self.frames.clear();
        self.cb_frames = 0;
        self.cb_max_px = 0.0;
        self.cb_top = 0;
        self.cb_bottom = 0;
        self.lat.clear();
        self.unanswered = 0;
        self.stall = (0.0, "");
        for c in [C::Full, C::Partial, C::PaintUs, C::PaintMaxUs, C::LayoutUs, C::BaseUs, C::LayersUs, C::CopyUs, C::ScrollEvN, C::ScrollEvUs, C::TickN, C::TickUs, C::RenderUs, C::PresentUs, C::PlanUs, C::TailUs, C::UiClearUs, C::UiFrameUs, C::UiChromeUs, C::UiLockUs, C::UiCopyUs, C::UiPostUs, C::UiTabBarUs, C::UiToolbarUs, C::UiToolbarHits, C::BaseShiftUs, C::BaseReplayUs, C::BasePaintPixels] {
            take(c);
        }
        rabbithole_engine::IMAGE_INSTALLS.store(0, Relaxed);
        rabbithole_engine::IMAGE_INSTALL_US.store(0, Relaxed);
    }
}

fn take_keep(c: C) -> u64 {
    VALUES[c as usize].load(Relaxed)
}
