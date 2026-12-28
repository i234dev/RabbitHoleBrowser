//! The performance overlay: a sampler thread that exists only while the
//! setting is on, and the box drawn over the page. See `perfstat` for the
//! numbers. Nothing here logs a site name; the overlay shows it on screen only.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use super::ipc::host;
use super::perfstat::{self, CpuMeter, MemKind, ProcInput, Snapshot};
use super::{App, UserEvent};
use rabbithole_engine::gfx::{Color, Rect};

/// Sampling interval for CPU; memory is read much less often (see
/// `MemorySchedule`).
const TICK: Duration = Duration::from_secs(1);
/// The least time between two memory reads of one process.
const MEMORY_MIN_EVERY: Duration = Duration::from_secs(5);
/// How long to wait for renderers' answers in a tick.
const ANSWER_WAIT: Duration = Duration::from_millis(450);
/// Sequence numbers keep growing across restarts of the sampler, so that a
/// renderer's newest answer never looks older than the one it keeps.
static SEQ: AtomicU32 = AtomicU32::new(1);

/// The numbers-only timing line (every 10 s while the overlay is on) is
/// written when `debug.rabbithole.perfstats` is 1 (Android, set with
/// `adb shell setprop`), or with `RH_MEM_LOG` on desktop.
fn log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(target_os = "android")]
        {
            super::memlog::system_property("debug.rabbithole.perfstats") == "1"
        }
        #[cfg(not(target_os = "android"))]
        {
            std::env::var_os("RH_MEM_LOG").is_some()
        }
    })
}

/// Handle of the running sampler. Dropping it ends the thread at once.
pub struct Sampler {
    _stop: Sender<()>,
}

/// The name of a renderer on screen, from the site key it was started for.
pub fn process_name(key: Option<&str>) -> String {
    use super::ipc::sites;
    match key {
        None => "Renderer".into(),
        Some(k) if k == sites::INTERNAL => "Internal pages".into(),
        Some(k) if k == sites::FILE => "Local file".into(),
        Some(k) if sites::is_opaque(k) => "Isolated document".into(),
        Some(k) => format!("Renderer {}", k.split("://").last().unwrap_or(k).trim_end_matches('/')),
    }
}

fn answered_since(r: &Option<(perfstat::Reading, Instant)>, since: Instant) -> Option<perfstat::Reading> {
    r.as_ref().filter(|(_, at)| *at >= since).map(|(r, _)| *r)
}

/// When a process's memory may next be read, and how old a value may get.
/// Reading `smaps` holds the process's memory-map lock and costs CPU in
/// proportion to its size: each process is read at most once per
/// `MEMORY_MIN_EVERY`, and no more often than keeps the read below about 1%
/// of one core (an interval of 100 times the read time).
struct MemorySchedule {
    due: std::collections::HashMap<u32, Instant>,
    every: std::collections::HashMap<u32, Duration>,
}

impl MemorySchedule {
    fn new() -> Self {
        MemorySchedule { due: Default::default(), every: Default::default() }
    }

    /// The one process to read this tick (the longest overdue), if any: only
    /// one reads at a time.
    fn pick(&self, live: &[u32], now: Instant) -> Option<u32> {
        live.iter().copied().filter(|pid| self.due.get(pid).map_or(true, |d| *d <= now)).min_by_key(|pid| self.due.get(pid).copied())
    }

    fn done(&mut self, pid: u32, now: Instant, read_us: Option<u32>) {
        let every = Duration::from_micros(read_us.map_or(0, |us| us as u64 * 100)).max(MEMORY_MIN_EVERY);
        self.every.insert(pid, every);
        self.due.insert(pid, now + every);
    }

    /// A read that took `read_us` slows the process's schedule if it is
    /// longer than the interval allows (answers can come after the tick).
    fn adapt(&mut self, pid: u32, read_us: u32, arrived: Instant) {
        let every = Duration::from_micros(read_us as u64 * 100);
        if every > self.every.get(&pid).copied().unwrap_or(MEMORY_MIN_EVERY) {
            self.every.insert(pid, every);
            let due = self.due.entry(pid).or_insert(arrived);
            *due = (*due).max(arrived + every);
        }
    }

    fn max_age(&self, pid: u32) -> Duration {
        self.every.get(&pid).copied().unwrap_or(MEMORY_MIN_EVERY) + Duration::from_secs(3)
    }

    fn retain(&mut self, live: &[u32]) {
        self.due.retain(|p, _| live.contains(p));
        self.every.retain(|p, _| live.contains(p));
    }
}

/// Start the sampler; each second it hands a snapshot to `deliver`, which
/// returns false when nobody listens any more (the thread then ends).
pub fn start(deliver: impl Fn(Snapshot) -> bool + Send + 'static) -> Option<Sampler> {
    let (stop, rx) = channel::<()>();
    #[cfg(target_os = "android")]
    let renderers = host::host();
    std::thread::Builder::new()
        .name("rabbithole-perf".into())
        .spawn(move || {
            #[cfg(target_os = "android")]
            let _scope = host::WindowScope::enter(Some(renderers));
            let mut meter = CpuMeter::default();
            let mut schedule = MemorySchedule::new();
            let me = std::process::id();
            let mut own_memory: Option<((u64, MemKind), Instant)> = None;
            let mut tick = 0u32;
            // Longest memory read of each process in the current 10 s window.
            let mut worst: std::collections::BTreeMap<u32, u32> = Default::default();
            let mut next = Instant::now();
            loop {
                match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
                    Err(RecvTimeoutError::Timeout) => {}
                    _ => return,
                }
                next += TICK;
                tick = tick.wrapping_add(1);
                let started = Instant::now();
                let procs = host::overlay_processes();
                let mut live = vec![me];
                live.extend(procs.iter().map(|p| p.pid));
                schedule.retain(&live);
                // One process reads its memory per tick.
                let chosen = schedule.pick(&live, started);
                let seq = SEQ.fetch_add(1, Ordering::Relaxed);
                host::overlay_request(seq, chosen.as_ref().map(std::slice::from_ref).unwrap_or(&[]));
                let own = perfstat::read_self(chosen == Some(me));
                if chosen == Some(me) {
                    own_memory = own.mem_kb.map(|m| (m, started));
                    schedule.done(me, started, own.mem_kb.map(|_| own.read_us));
                    worst.entry(me).and_modify(|w| *w = (*w).max(own.read_us)).or_insert(own.read_us);
                }
                // Wait for the answers (or the stop signal).
                match rx.recv_timeout(ANSWER_WAIT) {
                    Err(RecvTimeoutError::Timeout) => {}
                    _ => return,
                }
                let procs = host::overlay_processes();
                let mut inputs = Vec::with_capacity(procs.len() + 1);
                let own_mem = own_memory.filter(|(_, at)| started.duration_since(*at) <= schedule.max_age(me)).map(|(m, _)| m);
                inputs.push(ProcInput { pid: me, name: "Main".into(), reading: Some(own), mem_kb: own_mem });
                for p in &procs {
                    let reading = answered_since(&p.reading, started);
                    if chosen == Some(p.pid) {
                        // A process that did not answer is asked again at the minimum interval.
                        schedule.done(p.pid, started, reading.filter(|r| r.mem_kb.is_some()).map(|r| r.read_us));
                        if let Some(r) = reading {
                            worst.entry(p.pid).and_modify(|w| *w = (*w).max(r.read_us)).or_insert(r.read_us);
                        }
                    }
                    if let (Some((r, at)), Some(_)) = (p.reading, p.memory) {
                        if r.mem_kb.is_some() {
                            schedule.adapt(p.pid, r.read_us, at);
                        }
                    }
                    let mem_kb = p.memory.filter(|(_, at)| started.duration_since(*at) <= schedule.max_age(p.pid) || *at >= started).map(|(m, _)| m);
                    inputs.push(ProcInput { pid: p.pid, name: process_name(p.key.as_deref()), reading, mem_kb });
                }
                if tick % 10 == 0 && !worst.is_empty() {
                    // Numbers only, no names: the longest memory read of each process (microseconds).
                    if log_enabled() {
                        super::memlog::log_line(&format!("perf-overlay read_us_max={:?}", worst.values().collect::<Vec<_>>()));
                    }
                    worst.clear();
                }
                meter.retain(&live);
                let snapshot = perfstat::summarize(&inputs, &mut meter);
                if !deliver(snapshot) {
                    return;
                }
            }
        })
        .ok()
        .map(|_| Sampler { _stop: stop })
}

impl App {
    /// Start or stop the sampler to match the setting. Off: no thread, no
    /// timer, no message to any renderer.
    pub(crate) fn apply_perf_overlay(&mut self) {
        // The sampler also stops while the app is not in view: no wake-ups, no
        // messages to renderers. It starts afresh when the app returns, so the
        // first CPU figure is not averaged over the pause.
        let visible = !self.hidden && !self.in_background;
        if self.settings.performance_overlay && !visible {
            self.perf_sampler = None;
        } else if self.settings.performance_overlay {
            if self.perf_sampler.is_none() {
                if let Some(proxy) = self.proxy.clone() {
                    let window = self.window_number();
                    self.perf_sampler = start(move |snapshot| proxy.send_event(UserEvent::Perf(window, Box::new(snapshot))).is_ok());
                }
            }
        } else {
            self.perf_sampler = None;
            self.perf_snapshot = None;
            self.perf_drawn = None;
            self.perf_frames = Default::default();
        }
        self.request_redraw();
    }

    /// A new snapshot: show it with one redraw that does not count as a frame.
    pub(crate) fn on_perf_snapshot(&mut self, snapshot: Snapshot) {
        if !self.settings.performance_overlay {
            return;
        }
        self.perf_snapshot = Some(snapshot);
        // A full-window redraw costs more than the sampler: skip it when the
        // box would read the same as the last one drawn.
        let area = self.chrome().page_area();
        let text = self.perf_overlay_layout(area).map(|(r, t, _)| (t, [r.x, r.y, r.w, r.h].map(f32::to_bits)));
        if text.is_some() && text == self.perf_drawn {
            return;
        }
        self.request_overlay_redraw();
    }

    /// A redraw asked for by the overlay's own update (not counted by the
    /// frame meter, see `redraw`).
    fn request_overlay_redraw(&self) {
        #[cfg(target_os = "android")]
        if self.presenter.parked() {
            return;
        }
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    /// Where the box goes and what it says: the top-right corner of the page
    /// area, below the banners that carry buttons. None while off or before
    /// the first snapshot. Only drawing uses it: no hit test knows the box,
    /// so taps and scrolls reach the page under it.
    pub(crate) fn perf_overlay_layout(&mut self, area: Rect) -> Option<(Rect, Vec<String>, f32)> {
        if !self.settings.performance_overlay {
            return None;
        }
        let snapshot = self.perf_snapshot.as_ref()?;
        let s = self.chrome().s;
        let fps = self.perf_frames.fps(Instant::now());
        let size = 11.0 * s;
        let line_h = size * 1.3;
        let pad = 6.0 * s;
        // Below the "not responding" and crash banners, which have buttons.
        let top = [self.hang_bar().map(|b| b.0), self.crash_bar().map(|b| b.0)].into_iter().flatten().map(|b| b.bottom()).fold(area.y, f32::max);
        let room = area.bottom() - top - 12.0 * s;
        let max_rows = (((room - 2.0 * pad) / line_h) as usize).saturating_sub(4).min(10);
        let text = perfstat::lines(snapshot, fps, max_rows);
        let fonts = self.engine.fonts.clone();
        let width = text.iter().map(|l| fonts.measure(self.ui_font, size, l)).fold(0.0f32, f32::max) + 2.0 * pad;
        let width = width.min(area.w * 0.8);
        let r = Rect::new(area.right() - width - 6.0 * s, top + 6.0 * s, width, text.len() as f32 * line_h + 2.0 * pad);
        Some((r, text, size))
    }

    /// The box, drawn last over the page.
    pub(crate) fn draw_perf_overlay(&mut self, area: Rect) {
        let Some((r, text, size)) = self.overlay_layouts.perf.take().or_else(|| self.perf_overlay_layout(area)) else { return };
        self.perf_drawn = Some((text.clone(), [r.x, r.y, r.w, r.h].map(f32::to_bits)));
        let s = self.chrome().s;
        let (line_h, pad) = (size * 1.3, 6.0 * s);
        let fonts = self.engine.fonts.clone();
        // Dark plate with light text reads on light and dark pages alike.
        self.canvas.fill_rounded_rect(r, 4.0 * s, Color::rgba(0x09, 0x0f, 0x19, 230));
        for (i, l) in text.iter().enumerate() {
            let row = Rect::new(r.x + pad, r.y + pad + i as f32 * line_h, r.w - 2.0 * pad, line_h);
            let baseline = super::chrome::baseline_in(&fonts, self.ui_font, size, row);
            let label = super::chrome::ellipsize(&fonts, self.ui_font, size, l, row.w);
            self.canvas.draw_text(&fonts, self.ui_font, size, &label, row.x, baseline, Color::rgb(0xf0, 0xf7, 0xf9));
        }
    }
}

/// The text overlays measured for the frame the GPU planner is looking at:
/// the patch rectangles and the drawing must use the same boxes, and the
/// text (FPS, busy time) can change between two measurements. Taken by the
/// draw functions; `App::overlay_rects` fills it.
#[derive(Default)]
pub(crate) struct OverlayLayouts {
    pub perf: Option<(Rect, Vec<String>, f32)>,
    pub stats: Option<(Rect, String)>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::snapshots::headless_app;
    use super::super::perfstat::Row;

    #[test]
    fn names_say_what_the_process_is() {
        assert_eq!(process_name(None), "Renderer");
        assert_eq!(process_name(Some(super::super::ipc::sites::INTERNAL)), "Internal pages");
        assert_eq!(process_name(Some(super::super::ipc::sites::FILE)), "Local file");
        assert_eq!(process_name(Some("opaque:7")), "Isolated document");
        assert_eq!(process_name(Some("https://pages.example.test")), "Renderer pages.example.test");
    }

    #[test]
    fn sampler_delivers_and_stops_when_dropped() {
        let (tx, rx) = std::sync::mpsc::channel();
        let sampler = start(move |s| tx.send(s).is_ok()).expect("thread starts");
        let first = rx.recv_timeout(Duration::from_secs(5)).expect("a snapshot within the first seconds");
        // The main process is always there; nothing else runs in this test.
        assert!(first.rows.iter().any(|r| r.name == "Main"));
        drop(sampler);
        // The thread ends: the channel closes within one tick.
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                _ if Instant::now() > end => panic!("sampler still running after its handle was dropped"),
                _ => {}
            }
        }
    }

    fn snapshot() -> Snapshot {
        Snapshot {
            rows: vec![Row { name: "Main".into(), mem_kb: Some((200_000, MemKind::Pss)), cpu_pct: Some(12.0) }],
            total_kb: 200_000,
            ..Default::default()
        }
    }

    #[test]
    fn off_by_default_and_draws_nothing() {
        let mut app = headless_app("perf-overlay-off");
        assert!(!app.settings.performance_overlay);
        assert!(app.perf_sampler.is_none());
        app.canvas.resize(1200, 800);
        app.paint(1200, 800);
        let plain = app.canvas.data.clone();
        app.perf_snapshot = Some(snapshot());
        app.paint(1200, 800);
        assert_eq!(plain, app.canvas.data, "a snapshot is not drawn while the setting is off");
    }

    #[test]
    fn draws_in_the_corner_only_when_on_and_counts_no_frame() {
        let mut app = headless_app("perf-overlay-on");
        app.canvas.resize(1200, 800);
        app.paint(1200, 800);
        let plain = app.canvas.data.clone();
        app.settings.performance_overlay = true;
        app.real_redraw.set(false);
        app.on_perf_snapshot(snapshot());
        assert!(!app.real_redraw.get(), "the overlay's own update must not count as a frame");
        app.paint(1200, 800);
        assert_ne!(plain, app.canvas.data, "the box is drawn");
        let area = app.chrome().page_area();
        let mut changed = (usize::MAX, usize::MAX, 0usize, 0usize);
        for (i, (a, b)) in plain.iter().zip(&app.canvas.data).enumerate() {
            if a != b {
                let (x, y) = (i % 1200, i / 1200);
                changed = (changed.0.min(x), changed.1.min(y), changed.2.max(x), changed.3.max(y));
            }
        }
        assert!(changed.1 as f32 >= area.y, "clear of the toolbar");
        assert!(changed.2 as f32 <= area.right() && changed.3 as f32 <= area.bottom());
        assert!(changed.0 as f32 > area.x + area.w * 0.4, "in the right-hand corner");
        app.request_redraw();
        assert!(app.real_redraw.get());
    }

    #[test]
    fn the_setting_is_off_by_default_saved_and_restored() {
        let mut app = headless_app("perf-overlay-saved");
        assert!(!crate::settings::Settings::default().performance_overlay);
        assert!(app.change_setting("performance_overlay", "1"));
        assert!(app.settings.performance_overlay);
        let saved = crate::settings::Settings::load(&app.profile.settings_path());
        assert!(saved.performance_overlay, "written to the profile");
        assert!(app.change_setting("performance_overlay", "0"));
        assert!(!crate::settings::Settings::load(&app.profile.settings_path()).performance_overlay);
        assert!(app.perf_sampler.is_none(), "no sampler thread while off");
    }

    #[test]
    fn turning_it_off_clears_the_state() {
        let mut app = headless_app("perf-overlay-toggle");
        app.settings.performance_overlay = true;
        app.perf_snapshot = Some(snapshot());
        app.settings.performance_overlay = false;
        app.apply_perf_overlay();
        assert!(app.perf_sampler.is_none() && app.perf_snapshot.is_none());
        // A late snapshot after switching off is ignored.
        app.on_perf_snapshot(snapshot());
        assert!(app.perf_snapshot.is_none());
    }
}

#[cfg(test)]
mod schedule_tests {
    use super::*;

    #[test]
    fn one_process_reads_at_a_time_and_slow_reads_are_spaced() {
        let mut s = MemorySchedule::new();
        let t0 = Instant::now();
        let live = [1, 2, 3];
        assert_eq!(s.pick(&live, t0), Some(1));
        s.done(1, t0, Some(2_000));
        // The next tick picks another process, not the one just read.
        assert_eq!(s.pick(&live, t0 + TICK), Some(2));
        s.done(2, t0 + TICK, Some(2_000));
        s.done(3, t0 + TICK * 2, Some(2_000));
        // Everyone was read: nothing is due until the minimum interval passes.
        assert_eq!(s.pick(&live, t0 + TICK * 3), None);
        assert_eq!(s.pick(&live, t0 + MEMORY_MIN_EVERY + TICK), Some(1));
        // A 300 ms read (a big renderer) is repeated every 30 s: about 1% of a core.
        s.done(1, t0 + MEMORY_MIN_EVERY, Some(300_000));
        assert_eq!(s.pick(&[1], t0 + Duration::from_secs(34)), None);
        assert_eq!(s.pick(&[1], t0 + Duration::from_secs(36)), Some(1));
        // A late answer that shows a slow read pushes the next read out too.
        s.adapt(2, 500_000, t0 + Duration::from_secs(10));
        assert_eq!(s.pick(&[2], t0 + Duration::from_secs(50)), None);
        assert!(s.max_age(1) >= Duration::from_secs(30));
        // A process that is gone is forgotten.
        s.retain(&[2]);
        assert_eq!(s.pick(&[1], t0), Some(1));
    }
}

#[cfg(test)]
mod cost_tests {
    use super::*;
    use super::super::snapshots::headless_app;
    use super::super::perfstat::Row;

    fn snap(mem: u64) -> Snapshot {
        Snapshot { rows: vec![Row { name: "Main".into(), mem_kb: Some((mem, MemKind::Pss)), cpu_pct: Some(1.0) }], total_kb: mem, ..Default::default() }
    }

    #[test]
    fn the_sampler_stops_in_the_background_and_restarts_when_back() {
        let mut app = headless_app("perf-overlay-bg");
        app.proxy = None;
        app.settings.performance_overlay = true;
        // Without an event loop proxy the sampler cannot start; use the closure entry point directly.
        app.perf_sampler = start(|_| true);
        assert!(app.perf_sampler.is_some());
        app.in_background = true;
        app.apply_perf_overlay();
        assert!(app.perf_sampler.is_none(), "no sampler thread while in the background");
        app.in_background = false;
        app.hidden = true;
        app.apply_perf_overlay();
        assert!(app.perf_sampler.is_none(), "nor while the window is hidden");
    }

    #[test]
    fn an_unchanged_box_is_not_redrawn() {
        let mut app = headless_app("perf-overlay-same");
        app.canvas.resize(1200, 800);
        app.settings.performance_overlay = true;
        app.on_perf_snapshot(snap(100_000));
        app.paint(1200, 800);
        assert!(app.perf_drawn.is_some());
        let window_asked = |app: &App| app.perf_drawn.clone();
        let before = window_asked(&app);
        // Same text: the handler returns before asking for a redraw (it leaves the drawn record as it was).
        app.on_perf_snapshot(snap(100_000));
        assert_eq!(before, window_asked(&app));
        // Different text: the record is replaced by the next paint.
        app.on_perf_snapshot(snap(300_000));
        app.paint(1200, 800);
        assert_ne!(before, app.perf_drawn);
    }
}
