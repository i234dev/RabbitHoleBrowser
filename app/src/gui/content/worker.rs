//! The content thread of a tab: owns the engine and the page, runs loads,
//! scripts, timers and input handling, and paints frames.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rabbithole_engine::dom::{ControlDirection, ControlSelection, Document, NodeId};
use rabbithole_engine::gfx::{Canvas, Color, Rect};
use rabbithole_engine::layout::{DisplayItem, DisplayList, LayerKind, LayerPlan, LayoutBox};
use rabbithole_engine::net::{Request, Url};
use rabbithole_engine::script::EventInit;
use rabbithole_engine::scripting::{input_event_init, input_init, key_fires_keypress, key_init, plain_init};
use rabbithole_engine::consent::{ConsentDriver, ConsentReport, ConsentStep};
use rabbithole_engine::{ClickAction, ControlKind, Engine, Modifiers, Page, ScriptOutcome};

use super::frame::{Frame, Pixels, VideoLayer};
use rabbithole_engine::layout::paint::{paint_items, paint_items_region, LayerMotion, PageLayer};
use super::{now_ms, ContentConfig, ContentSettings, DomRow, FromContent, Inbox, KeyInput, NodeDetails, OrientationLock, PageState, Sink, ToContent, ViewSize};
use crate::gui::chrome::{ACCENT, FIND_CURRENT, FIND_MATCH, SELECTION, TEXT};
use crate::gui::input::TextBuffer;
use crate::gui::loader::{self, DownloadPrefs, LoadJob, LoadOutcome, LoadResult};
use crate::gui::pages;
use crate::gui::scrollstats::{self, C as Stat};

/// Overscan above and below the viewport, in viewport heights.
const OVERSCAN: f32 = 0.5;
/// While scrolling, the same total overscan is split unevenly: more painted
/// margin ahead in the scroll direction (a fling reaches it later) and less
/// behind. `OVERSCAN_AHEAD + OVERSCAN_BEHIND` equals `2 * OVERSCAN`, so the
/// canvas is no larger than at rest.
const OVERSCAN_AHEAD: f32 = 0.75;
const OVERSCAN_BEHIND: f32 = 0.25;
/// Repaint once less than this fraction of the ahead margin is left.
const AHEAD_REPAINT_FRACTION: f32 = 0.5;
/// A scroll direction is trusted for this long after the last scroll.
const SCROLL_DIR_TTL: Duration = Duration::from_millis(500);
/// Load-time scripts run in slices of about this long; the frame is
/// painted and input handled between slices.
const SCRIPT_SLICE: Duration = Duration::from_millis(50);
/// Longest garbage collector step taken from idle time: input waits at
/// most this long.
const IDLE_GC_STEP: Duration = Duration::from_millis(4);
/// Longest slice of the old page's teardown taken in a turn that has other
/// work (scripts running, messages handled): small, but every turn takes
/// one, so the teardown always finishes.
const BUSY_TEARDOWN_STEP: Duration = Duration::from_millis(2);
/// A teardown still running this long after the navigation takes slices of
/// [`ESCALATED_TEARDOWN_STEP`] in busy turns.
const TEARDOWN_ESCALATE_AFTER: Duration = Duration::from_secs(3);
const ESCALATED_TEARDOWN_STEP: Duration = Duration::from_millis(8);
/// The deferred post-load memory reclaim waits for this long without user
/// input (it cannot be interrupted once started).
const SETTLE_QUIET: Duration = Duration::from_millis(500);
/// After this long the settle stops waiting for the idle collection and for
/// the page to stop running scripts (busy pages would starve it): it runs
/// at the first input-quiet turn, collecting synchronously if needed.
const SETTLE_MAX: Duration = Duration::from_secs(5);

/// What the deferred settle should do now.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum SettleStep {
    Wait,
    /// Run the reclaim; `forced`: the idle collection did not finish, so
    /// collect synchronously first.
    Run { forced: bool },
}

/// Decide the settle step from the time since the load ended, the time
/// since the last user input, whether idle collector work (may be stale
/// when the loop had no idle time) remains, and whether scripts or a
/// deferred tick are running.
fn settle_step(since: Duration, quiet: Duration, gc_more: bool, busy: bool) -> SettleStep {
    if quiet < SETTLE_QUIET {
        return SettleStep::Wait;
    }
    if since >= SETTLE_MAX {
        return SettleStep::Run { forced: gc_more };
    }
    if gc_more || busy {
        return SettleStep::Wait;
    }
    SettleStep::Run { forced: false }
}

/// A post-load memory settle waiting for its idle collection to finish and
/// for the user to stop interacting.
struct SettlePending {
    /// When the UI asked (the load ended).
    since: Instant,
    /// How long requesting the idle collection took.
    request: Duration,
}

/// Messages that mean the user is interacting.
fn is_user_input(m: &ToContent) -> bool {
    matches!(
        m,
        ToContent::Scroll { .. }
            | ToContent::PointerMove { .. }
            | ToContent::PointerLeave { .. }
            | ToContent::PointerDown { .. }
            | ToContent::PointerUp { .. }
            | ToContent::Wheel { .. }
            | ToContent::TouchScroll { .. }
            | ToContent::Key(_)
            | ToContent::Text(_)
    )
}
/// Pointer travel (device px) that turns a press into a drag.
const DRAG_THRESHOLD: f32 = 4.0;
/// Minimum interval between `scroll` events (one per frame).
const SCROLL_EVENT_INTERVAL: Duration = Duration::from_millis(16);

/// A text control being edited.
struct ControlEdit {
    node: NodeId,
    buf: TextBuffer,
    max_len: Option<usize>,
    /// Value when editing started (`change` fires on blur if it differs).
    initial: String,
}

impl ControlEdit {
    fn selection(&self) -> ControlSelection {
        let (start, end, backward) = self.buf.utf16_selection();
        let direction = if start == end {
            ControlDirection::None
        } else if backward {
            ControlDirection::Backward
        } else {
            ControlDirection::Forward
        };
        ControlSelection { start, end, direction }
    }
}

#[derive(Clone, Copy)]
enum ControlAction<'a> {
    Insert(&'a str),
    Backspace(bool),
    Delete(bool),
    Cut,
}

/// A primary/auxiliary button press on the page.
struct Press {
    button: u8,
    /// Viewport position of the press (CSS px).
    start: (f32, f32),
    /// Text control whose caret / selection a drag moves.
    control: Option<NodeId>,
    dragged: bool,
    click_count: u8,
}

#[derive(Default)]
struct Find {
    query: String,
    matches: Vec<Rect>,
    current: usize,
}

/// The last painted page pixels (without overlays), reused by the next
/// paint: scrolling shifts them and only the exposed strip is rastered;
/// page changes repaint only the damaged regions.
struct PaintCache {
    fixed_split: Option<usize>,
    fixed_scroll: Option<(f32, f32)>,
    canvas: Canvas,
    origin: (f32, f32),
    scale: f32,
}

/// A layer of the last frame, reused while its inputs paint the same pixels.
struct CachedLayer {
    kind: LayerKind,
    motion: LayerMotion,
    /// Raster size, scale, font generation, canvas origin and fixed origin.
    key: (u32, u32, f32, (u64, u64), (f32, f32), (f32, f32)),
    items: Vec<DisplayItem>,
    layer: Arc<PageLayer>,
}

/// Paint statistics (tests, `RH_DEBUG_CONTENT`).
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct PaintStats {
    pub full: u64,
    pub partial: u64,
    /// Device pixels rastered by partial paints.
    pub partial_area: u64,
    /// Time spent in `paint_frame` up to handing the frame over (ns).
    pub nanos: u64,
}

/// Partial (incremental) paints done by all content threads.
pub(crate) static PARTIAL_PAINTS: AtomicU64 = AtomicU64::new(0);

/// Paint statistics per tab id, for tests that tell partial from full paints.
#[cfg(test)]
pub(crate) static TEST_PAINT_STATS: std::sync::Mutex<Vec<(u64, PaintStats)>> = std::sync::Mutex::new(Vec::new());

/// What the last frame covered.
struct Painted {
    covered: Rect,
    scroll: (f32, f32),
    scale: f32,
    /// The display list depends on the scroll position (fixed / sticky).
    scroll_dependent: bool,
}

pub(super) fn run(tab_id: u64, epoch: u64, config: ContentConfig, sink: Sink, rx: Receiver<Inbox>, tx: Sender<Inbox>, busy: Arc<AtomicU64>) {
    // A Rust panic anywhere in the page's engine (parsing, style, layout,
    // a VM bug) ends only this tab's thread: the UI is told so it can show
    // a crash page and start a fresh content thread.
    let window_context = config.window_context.clone();
    let crash_sink = sink.clone();
    let crash_busy = busy.clone();
    let r = rabbithole_js::panics::catch(move || {
        // Phones can rotate: a fullscreen page may lock the orientation.
        rabbithole_engine::script::set_orientation_supported(cfg!(target_os = "android"));
        let mut w = Worker::new(tab_id, epoch, config, sink, tx, busy);
        w.main_loop(rx);
    });
    if let Some(binding) = window_context { binding.renderer_gone(); }
    if let Err((msg, loc)) = r {
        crash_busy.store(0, Ordering::Relaxed);
        let at = if loc.is_empty() { String::new() } else { format!(" at {loc}") };
        eprintln!("rabbithole: tab {tab_id} crashed: {msg}{at}");
        crash_sink(tab_id, epoch, FromContent::Crashed(format!("{msg}{at}")));
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
#[path = "remote.rs"]
mod remote;

struct Worker {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    remote: remote::State,
    tab_id: u64,
    epoch: u64,
    sink: Sink,
    tx: Sender<Inbox>,
    busy: Arc<AtomicU64>,
    config: ContentConfig,
    engine: Engine,
    page: Option<Page>,
    /// Incremented per navigation; stale load results are dropped.
    generation: u64,
    /// Load in flight: request URL and whether it adds a history entry.
    pending: Option<(Url, bool)>,
    /// Local realm operation; it is never sent to a loader/network thread.
    service_worker_navigation: Option<rabbithole_engine::PendingServiceWorkerNavigation>,
    navigation_client: Option<(u64, rabbithole_engine::script::ServiceWorkerClient)>,
    /// The committed page waits for its script sources.
    awaiting_scripts: bool,
    /// Load-time scripts are running in slices (since when).
    running_scripts: Option<Instant>,
    /// The last turn skipped running timers to paint first.
    tick_deferred: bool,
    /// Load phase after the commit (None: finished).
    load_phase: Option<&'static str>,
    view: ViewSize,
    active: bool,
    scroll: (f32, f32),
    edit: Option<ControlEdit>,
    /// Inside `end_edit`: don't let script focus sync restart the edit.
    ending_edit: bool,
    focus: Option<NodeId>,
    press: Option<Press>,
    find: Find,
    last_scroll_dispatch: Instant,
    settle_pending: Option<SettlePending>,
    /// When the last document was committed, until its first frame is sent
    /// (Android memory diagnostics).
    #[cfg(target_os = "android")]
    commit_at: Option<Instant>,
    last_input: Instant,
    /// The last idle collector step left work.
    gc_more: bool,
    /// Heaps of replaced pages wait to be freed in slices
    /// (`rabbithole_js::heap::teardown_step`).
    teardown_more: bool,
    /// A navigation happened: once its old page is gone, trim the caches
    /// it held and give the allocator's free memory back (off the
    /// critical path).
    post_navigation_due: Option<Instant>,
    /// A background reclaim could not start because another one was running:
    /// (what asked for it, since when); tried again when it ends.
    reclaim_retry: Option<(&'static str, Instant)>,
    /// A `scroll` event was throttled: fire it once the interval passes
    /// (the last position of a gesture must reach scroll listeners and
    /// IntersectionObservers).
    scroll_event_pending: bool,
    /// Vertical direction of the last page scroll (-1 up, 1 down, 0 none)
    /// and when it happened: the overscan is biased ahead of it.
    scroll_dir: i8,
    scroll_dir_at: Instant,
    /// Tests: paint as before pixel reuse and directional overscan.
    legacy_scroll: bool,
    dirty: bool,
    frame_seq: u64,
    painted: Option<Painted>,
    cache: Option<PaintCache>,
    layer_cache: Vec<CachedLayer>,
    fixed_trace: Option<&'static str>,
    paint_stats: PaintStats,
    /// Node outlined for the devtools Elements view.
    inspect: Option<NodeId>,
    sent_hover: (&'static str, Option<Url>),
    sent_state: PageState,
    /// Whether keyboard scrolling starts in an inner scroller, for the
    /// (scroll target, layout generation) it was computed for.
    inner_scroll_target: bool,
    inner_scroll_key: Option<(Option<NodeId>, u64)>,
    sent_title: String,
    /// Value of the loader's blocked-request counter at the last navigation.
    blocked_base: u64,
    /// Was the full filter engine ready at the last top-level navigation?
    blocker_ready: bool,
    sent_favicon: usize,
    /// Handles the cookie-consent dialog of the current page.
    consent: Option<ConsentDriver>,
    /// Recent successful consent clicks per host (reload-loop guard).
    consent_recent: Vec<(String, Instant)>,
    quit: bool,
}

impl Worker {
    fn new(tab_id: u64, epoch: u64, config: ContentConfig, sink: Sink, tx: Sender<Inbox>, busy: Arc<AtomicU64>) -> Worker {
        // The JS heap of a page that is replaced is freed in slices from the
        // loop (see `teardown_slice`), not in the navigation's turn.
        rabbithole_js::heap::defer_teardown(true);
        let mut engine = if config.system_fonts { Engine::new() } else { Engine::new_bundled_fonts_only() };
        engine.window_context = config.window_context.as_ref().map(|binding| binding.context());
        engine.loader = config.loader.clone();
        // A counter of its own: the menu shows what this tab blocked.
        engine.loader.fetcher.blocked_requests = Arc::new(AtomicU64::new(0));
        // Progressive loading: paint before images and scripts arrive.
        engine.loader.prefetch_images = false;
        engine.loader.defer_scripts = true;
        engine.console_to_stderr = config.console_to_stderr;
        engine.share_local_storage(config.local_storage.clone());
        engine.indexed_db = config.indexed_db.clone();
        if let Err(error) = engine.service_workers.configure_cache_storage(config.cache_storage.clone()) {
            eprintln!("RabbitHole tab Cache Storage: {error}");
        }
        engine.set_device_pixel_ratio(config.view.scale);
        let view = config.view;
        let mut w = Worker {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            remote: remote::State::configure(&mut engine, &config),
            tab_id,
            epoch,
            sink,
            tx,
            busy,
            config,
            engine,
            page: None,
            generation: 0,
            pending: None,
            service_worker_navigation: None,
            navigation_client: None,
            awaiting_scripts: false,
            running_scripts: None,
            tick_deferred: false,
            load_phase: None,
            view,
            active: false,
            scroll: (0.0, 0.0),
            edit: None,
            ending_edit: false,
            focus: None,
            press: None,
            find: Find::default(),
            last_scroll_dispatch: Instant::now(),
            settle_pending: None,
            #[cfg(target_os = "android")]
            commit_at: None,
            last_input: Instant::now(),
            gc_more: false,
            teardown_more: false,
            post_navigation_due: None,
            reclaim_retry: None,
            scroll_event_pending: false,
            scroll_dir: 0,
            scroll_dir_at: Instant::now(),
            legacy_scroll: false,
            dirty: false,
            frame_seq: 0,
            painted: None,
            cache: None,
            layer_cache: Vec::new(),
            fixed_trace: None,
            paint_stats: PaintStats::default(),
            inspect: None,
            sent_hover: ("default", None),
            sent_state: PageState::default(),
            inner_scroll_target: false,
            inner_scroll_key: None,
            sent_title: String::new(),
            blocked_base: 0,
            blocker_ready: false,
            sent_favicon: 0,
            consent: None,
            consent_recent: Vec::new(),
            quit: false,
        };
        // Network log for the devtools (per tab: this thread's fetcher).
        let (sink, tab_id, epoch) = (w.sink.clone(), w.tab_id, w.epoch);
        w.engine.loader.fetcher.observer = Some(rabbithole_engine::net::NetObserver(Arc::new(move |ev: &rabbithole_engine::net::NetEvent| sink(tab_id, epoch, FromContent::Network(ev.clone())))));
        let settings = w.config.settings.clone();
        w.apply_settings(settings);
        if w.config.window_context.as_ref().is_some_and(|binding| binding.initial_blank) {
            w.show_html("<!doctype html><html><head></head><body></body></html>", Url::parse_absolute("about:blank").unwrap(), false);
        }
        w
    }

    fn send(&self, msg: FromContent) {
        (self.sink)(self.tab_id, self.epoch, msg);
    }

    // ------------------------------------------------------------ the loop

    fn main_loop(&mut self, rx: Receiver<Inbox>) {
        loop {
            self.busy.store(0, Ordering::Relaxed);
            let wake = self.next_wakeup();
            // Idle: garbage collector work in short steps, messages first.
            // A settle past its deadline runs before further idle collection.
            let overdue = matches!(self.settle_step(), SettleStep::Run { forced: true });
            let first = if !overdue && (self.idle_teardown(wake) || self.idle_gc(wake)) {
                match rx.try_recv() {
                    Ok(m) => Some(m),
                    Err(TryRecvError::Empty) => continue,
                    Err(TryRecvError::Disconnected) => return,
                }
            } else if let SettleStep::Run { forced } = self.settle_step() {
                match rx.try_recv() {
                    Ok(m) => Some(m),
                    Err(TryRecvError::Empty) => {
                        self.finish_settle(forced);
                        continue;
                    }
                    Err(TryRecvError::Disconnected) => return,
                }
            } else {
                match wake {
                Some(d) => match rx.recv_timeout(d) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => return,
                },
                }
            };
            self.busy.store(now_ms(), Ordering::Relaxed);
            let timed_out = first.is_none();
            let mut batch: Vec<Inbox> = first.into_iter().collect();
            while let Ok(m) = rx.try_recv() {
                batch.push(m);
            }
            let t0 = Instant::now();
            let cpu0 = if debug_content() { rabbithole_js::realm::thread_cpu_time() } else { None };
            let mut messages_start = t0;
            if self.tick_deferred {
                // Timers held back last turn (a frame went out first) run
                // before anything that arrived since.
                self.tick_deferred = false;
                self.tick_if_due(true);
                if debug_content() {
                    messages_start = Instant::now();
                }
            }
            for m in coalesce(batch) {
                match m {
                    Inbox::Ui(msg) => {
                        if is_user_input(&msg) {
                            self.last_input = Instant::now();
                        }
                        self.handle(msg)
                    }
                    Inbox::ContextHandoff(_) => unreachable!("handoffs use the browser forwarder"),
                    Inbox::Load { generation, result } => self.on_load(generation, result),
                }
                if self.quit {
                    return;
                }
            }
            self.poll_service_worker_navigation();
            let t1 = Instant::now();
            self.flush_scroll_event();
            let t2 = Instant::now();
            if self.running_scripts.is_some() && t1 - t0 < SCRIPT_SLICE {
                self.continue_scripts();
            }
            // After a long stretch of event handlers or scripts, paint and
            // send a frame first: due timers run at the start of the next
            // turn, before the messages that arrived meanwhile.
            if t0.elapsed() < SCRIPT_SLICE {
                self.tick_if_due(timed_out);
            } else {
                self.tick_deferred = true;
            }
            self.consent_tick();
            self.send_session_changes();
            let t3 = Instant::now();
            self.flush();
            if self.teardown_more {
                // A teardown older than this takes bigger slices.
                let old = self.post_navigation_due.is_some_and(|t| t.elapsed() > TEARDOWN_ESCALATE_AFTER);
                self.teardown_slice(if old { ESCALATED_TEARDOWN_STEP } else { BUSY_TEARDOWN_STEP });
            } else if self.post_navigation_due.is_some_and(|t| t.elapsed() > TEARDOWN_ESCALATE_AFTER) {
                // A busy page never gave idle time for it.
                self.finish_navigation();
            }
            if debug_content() && t0.elapsed() > Duration::from_millis(100) {
                let ms = |a: Instant, b: Instant| (b - a).as_secs_f64() * 1000.0;
                let cpu = match (cpu0, rabbithole_js::realm::thread_cpu_time()) {
                    (Some(a), Some(b)) => (b.saturating_sub(a)).as_secs_f64() * 1000.0,
                    _ => -1.0,
                };
                eprintln!(
                    "[content] busy {:.0} ms (cpu {:.0} ms): messages {:.0}, scroll event {:.0}, tick {:.0}, flush/paint {:.0}, deferred tick {:.0}",
                    ms(t0, Instant::now()),
                    cpu,
                    ms(messages_start, t1),
                    ms(t1, t2),
                    ms(t2, t3),
                    ms(t3, Instant::now()),
                    ms(t0, messages_start)
                );
            }
        }
    }

    /// Teardown of replaced pages while nothing is due for at least a
    /// millisecond, in slices of at most [`IDLE_GC_STEP`]; returns whether
    /// it did some and more remains. Also runs what waits for the teardown
    /// to be done.
    fn idle_teardown(&mut self, wake: Option<Duration>) -> bool {
        let step = match wake {
            Some(d) if d < Duration::from_millis(1) => return false,
            Some(d) => d.min(IDLE_GC_STEP),
            None => IDLE_GC_STEP,
        };
        if self.teardown_more {
            self.teardown_slice(step);
            return self.teardown_more;
        }
        if self.post_navigation_due.is_some() {
            self.finish_navigation();
        } else if self.reclaim_retry.is_some() && !rabbithole_js::alloc::background_reclaim_running() {
            self.retry_reclaim();
        }
        false
    }

    /// Start the allocator's background reclaim; when another one is
    /// running, ask for it again once that ends (`reclaim_retry`).
    fn start_reclaim(&mut self, what: &'static str, since: Instant) -> bool {
        let tab = self.tab_id;
        let done = move |st: rabbithole_js::alloc::ReclaimStats, took: Duration| {
            crate::gui::memlog::log_line(&format!("{what} tab={tab} reclaim={st:?} in {took:?} (background, {:?} after the request)", since.elapsed()));
            crate::gui::memlog::purge();
        };
        // After a navigation only the old page's quarantined blocks (and
        // the shared pool) are taken: the cache keeps serving the new page.
        let started = if what == "navigated" {
            rabbithole_js::alloc::reclaim_quarantine_in_background(done)
        } else {
            rabbithole_js::alloc::reclaim_in_background(done)
        };
        if started {
            self.reclaim_retry = None;
        } else if rabbithole_js::alloc::background_reclaim_running() {
            self.reclaim_retry = Some((what, since));
        }
        started
    }

    fn retry_reclaim(&mut self) {
        if let Some((what, since)) = self.reclaim_retry.take() {
            let started = self.start_reclaim(what, since);
            crate::gui::memlog::log_line(&format!("{what} tab={} reclaim retried started={started}", self.tab_id));
        }
    }

    /// Free parked heaps for at most `step`.
    fn teardown_slice(&mut self, step: Duration) {
        // Only what the teardown frees is quarantined: the new page's own
        // garbage stays reusable, so it does not spread over fresh chunks.
        rabbithole_js::alloc::quarantine_frees(true);
        self.teardown_more = rabbithole_js::heap::teardown_step(Instant::now() + step);
        rabbithole_js::alloc::quarantine_frees(false);
        if !self.teardown_more {
            if let Some(st) = rabbithole_js::heap::take_teardown_stats() {
                crate::gui::memlog::log_line(&format!(
                    "teardown tab={} heaps={} slots={} slices={} total={:?} max_slice={:?} since_nav={:?}",
                    self.tab_id, st.heaps, st.slots, st.slices, st.total, st.max_slice,
                    self.post_navigation_due.map(|t| t.elapsed())
                ));
            }
            self.finish_navigation();
        }
    }

    /// The replaced page is gone (or was small): free what it held in the
    /// shared caches and hand the allocator's free memory to the system,
    /// the latter on a thread of its own.
    fn finish_navigation(&mut self) {
        let Some(since) = self.post_navigation_due.take() else { return };
        let t = Instant::now();
        // What the teardown quarantined is taken by the reclaim below.
        #[cfg(target_os = "android")]
        {
            // The previous page's images are no longer held: let the shared
            // cache's budget evict them.
            self.engine.loader.trim_image_cache(false);
            self.engine.loader.trim_caches(false);
        }
        let trims = t.elapsed();
        let started = self.start_reclaim("navigated", since);
        crate::gui::memlog::log_line(&format!("navigated tab={} trims={trims:?} reclaim_started={started} total={:?}", self.tab_id, t.elapsed()));
    }

    /// Collector work while nothing is due for at least a millisecond, in
    /// steps of at most [`IDLE_GC_STEP`]; returns whether it did some and
    /// more remains (the loop then checks for messages and comes back).
    fn idle_gc(&mut self, wake: Option<Duration>) -> bool {
        let step = match wake {
            // No idle time: `gc_more` keeps its last value (possibly stale);
            // the settle's deadline covers that.
            Some(d) if d < Duration::from_millis(1) => return false,
            Some(d) => d.min(IDLE_GC_STEP),
            None => IDLE_GC_STEP,
        };
        let Some(page) = self.page.as_mut() else { return false };
        self.gc_more = self.engine.idle_gc(page, Instant::now() + step);
        self.gc_more
    }

    fn settle_step(&self) -> SettleStep {
        match &self.settle_pending {
            None => SettleStep::Wait,
            Some(p) => settle_step(p.since.elapsed(), self.last_input.elapsed(), self.gc_more, self.running_scripts.is_some() || self.tick_deferred || self.teardown_more),
        }
    }

    /// The deferred half of `Settle`: give the allocator's free memory back
    /// (after a synchronous collection when `forced`). The reclaim must run
    /// on this thread (it uses the thread's allocator cache); the purge is
    /// process-wide and runs on a short-lived thread.
    fn finish_settle(&mut self, forced: bool) {
        let Some(p) = self.settle_pending.take() else { return };
        let tg = Instant::now();
        if forced {
            // Past the deadline with collector work left: go on in steps
            // (this runs again at the next quiet turn) rather than one
            // synchronous collection of a heavy page.
            if let Some(page) = self.page.as_mut() {
                self.gc_more = self.engine.idle_gc(page, Instant::now() + IDLE_GC_STEP);
            } else {
                self.gc_more = false;
            }
            if self.gc_more {
                self.settle_pending = Some(p);
                return;
            }
        }
        let gc = tg.elapsed();
        let t = Instant::now();
        let started = self.start_reclaim("settle", p.since);
        if !started {
            // Another reclaim is running (it is tried again when it ends);
            // purge what the allocator already returned.
            let _ = std::thread::Builder::new().name("purge".into()).spawn(crate::gui::memlog::purge);
        }
        crate::gui::memlog::log_line(&format!(
            "settle tab={} gc_request={:?} reclaim_started={started} in {:?} since_load_end={:?} forced={forced} gc={gc:?}",
            self.tab_id,
            p.request,
            t.elapsed(),
            p.since.elapsed()
        ));
    }

    /// How long to wait for messages before running timers.
    fn next_wakeup(&self) -> Option<Duration> {
        if self.running_scripts.is_some() || self.tick_deferred {
            return Some(Duration::ZERO);
        }
        let mut wait: Option<f64> = self.service_worker_navigation.as_ref().map(|_| 10.0);
        if let Some(due) = self.page.as_ref().and_then(|p| p.next_script_due()) {
            let now = self.engine.start.elapsed().as_secs_f64() * 1000.0;
            let left = (due - now).max(0.0);
            wait = Some(wait.map(|w| w.min(left)).unwrap_or(left));
        }
        if self.load_phase.is_some() && !self.awaiting_scripts {
            // Watch for the end of image or embedded document loading.
            wait = Some(wait.map(|w| w.min(200.0)).unwrap_or(200.0));
        }
        if let Some(next) = self.consent.as_ref().and_then(|d| d.next).filter(|_| !self.awaiting_scripts && self.running_scripts.is_none()) {
            let left = next.saturating_duration_since(Instant::now()).as_secs_f64() * 1000.0;
            wait = Some(wait.map(|w| w.min(left)).unwrap_or(left));
        }
        if let Some(p) = &self.settle_pending {
            // Come back when the quiet period ends, and at the deadline
            // (even while collector work remains).
            let mut left = SETTLE_QUIET.saturating_sub(self.last_input.elapsed());
            if left.is_zero() {
                left = SETTLE_MAX.saturating_sub(p.since.elapsed());
            }
            if !left.is_zero() {
                let ms = left.as_secs_f64() * 1000.0;
                wait = Some(wait.map(|w| w.min(ms)).unwrap_or(ms));
            }
        }
        if self.scroll_event_pending {
            let left = SCROLL_EVENT_INTERVAL.saturating_sub(self.last_scroll_dispatch.elapsed()).as_secs_f64() * 1000.0;
            wait = Some(wait.map(|w| w.min(left)).unwrap_or(left));
        }
        wait.map(|ms| Duration::from_micros((ms * 1000.0) as u64))
    }

    /// Run due timers and polls. On a timed wakeup, allow for frame,
    /// stylesheet and font polling deadlines that move with the clock.
    fn tick_if_due(&mut self, woken: bool) {
        let Some(page) = self.page.as_mut() else { return };
        let Some(due) = page.next_script_due() else { return };
        let now = self.engine.start.elapsed().as_secs_f64() * 1000.0;
        if due > now + if woken { 30.0 } else { 0.5 } {
            return;
        }
        let st = if self.active { scrollstats::start() } else { None };
        let out = self.engine.tick(page);
        self.apply_outcome(out);
        if st.is_some() {
            scrollstats::count(Stat::TickN);
        }
        scrollstats::end(Stat::TickUs, st);
    }

    /// Scroll the container under viewport point (x, y) by (dx, dy); when
    /// it cannot move, the UI scrolls the page instead (`ScrollBy`).
    fn scroll_under(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        let doc = (x + self.scroll.0, y + self.scroll.1);
        let (scrolled, container) = match self.page.as_mut() {
            Some(page) => {
                let container = page.layout.scroll_container_under(&page.doc, doc, (x, y)).map(|i| i.node);
                let moved = self.engine.scroll_at_view(page, doc, (x, y), dx, dy);
                (moved, container)
            }
            None => (false, None),
        };
        if scrolled {
            self.dirty = true;
            // The container fires `scroll` (not bubbling); its
            // IntersectionObservers re-check.
            if let Some(node) = container {
                self.dispatch_to(node, "scroll", EventInit::simple(false, false));
                self.after_script_activity();
            }
        } else {
            self.send(FromContent::ScrollBy { dx, dy });
        }
    }

    fn remaining_load_phase(&self) -> Option<&'static str> {
        let page = self.page.as_ref()?;
        // For an embedded document, ending progress also dispatches load
        // on its owner's iframe. The parser can finish before eager
        // descendants, asynchronous scripts and other blocking resources.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.config.embedding.is_some() {
            return (!page.document_load_complete()).then_some("Loading");
        }
        (page.images_in_flight() > 0).then_some("Loading images")
    }

    /// Send what changed: console lines, state, title, favicon, progress
    /// and a new frame.
    fn flush(&mut self) {
        let Some(page) = self.page.as_mut() else { return };
        let (scroll_lock_x, scroll_lock_y) = self.engine.viewport_scroll_lock(page);
        let lines = page.take_console();
        let favicon = page.favicon();
        let key_listeners = page.script.host.as_ref().map(|h| h.any_listener_for("keydown") || h.any_listener_for("keyup") || h.any_listener_for("keypress")).unwrap_or(false);
        let (wheel_listeners, wheel_blocking) = self.engine.wheel_listeners(page);
        // Focus inside a frame: keys belong to the page, not to UI scrolling.
        let frame_focus = self.engine.keyboard_goes_to_frame(page);
        let key = (page.pointer.scroll_target, page.incr.generation());
        if self.inner_scroll_key != Some(key) {
            self.inner_scroll_key = Some(key);
            self.inner_scroll_target = page.keyboard_scroll_target_is_inner();
        }
        let inner_scroll_target = self.inner_scroll_target;
        // The orientation lock lives while the page is fullscreen.
        let fullscreen = page.fullscreen_active();
        if !fullscreen {
            rabbithole_engine::script::clear_orientation_lock();
        }
        let orientation = if fullscreen { OrientationLock::parse(rabbithole_engine::script::orientation_lock().as_deref()) } else { OrientationLock::None };
        let console_lines = lines;
        let state = PageState {
            editing: self.edit.is_some(), key_listeners, focused: self.focus.is_some() || frame_focus,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            focus_control: self.embedded_control(),
            has_selection: self.has_selection(), wheel_listeners, wheel_blocking, scroll_lock_x, scroll_lock_y,
            inner_scroll_target, blocked: self.blocked_here(), fullscreen, orientation,
        };
        if !console_lines.is_empty() {
            self.send(FromContent::Console(console_lines));
        }
        if state != self.sent_state {
            self.sent_state = state;
            self.send(FromContent::State(state));
        }
        let fav = favicon.as_ref().map(|f| Arc::as_ptr(f) as usize).unwrap_or(0);
        if fav != self.sent_favicon {
            self.sent_favicon = fav;
            self.send(FromContent::Favicon(favicon));
        }
        if matches!(self.load_phase, Some("Loading images" | "Loading")) && self.remaining_load_phase().is_none() {
            self.load_phase = None;
            self.send(FromContent::Loading(None));
        }
        if self.dirty && self.active {
            // "Update the rendering": observers see this frame's layout and
            // what their callbacks change is in the frame painted now.
            if let Some(page) = self.page.as_mut() {
                let st = scrollstats::start();
                let out = self.engine.update_rendering(page);
                self.apply_outcome(out);
                scrollstats::end(Stat::RenderUs, st);
            }
        }
        // A hidden owner still has live child contexts. Active paints
        // sample after preparing the display list for that raster.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if !self.active || !self.dirty {
            self.sync_remote_frames();
        }
        if self.dirty && self.active && self.page.is_some() {
            self.paint();
        }
    }

    // ------------------------------------------------------------ messages

    fn handle(&mut self, msg: ToContent) {
        match msg {
            ToContent::Navigate { request, push_history } => self.navigate(request, push_history),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::RemoteLoaded { id, navigation, document } => {
                let Some(page) = self.page.as_mut() else { return };
                let out = self.engine.remote_document_loaded(page, id, navigation, document);
                self.apply_outcome(out);
            }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::RemoteMessage { message, origin } => {
                let Some(page) = self.page.as_mut() else { return };
                let out = self.engine.deliver_remote_message(page, message, origin);
                self.apply_outcome(out);
            }
            ToContent::ContextNavigate { id, ticket, request, replace, blank, javascript_origin } => {
                let Some(binding) = self.config.window_context.clone().filter(|binding| binding.id == id) else { return };
                if !binding.acknowledge(ticket) { return; }
                if let Some(seed) = blank {
                    self.generation += 1;
                    self.service_worker_navigation = None;
                    self.navigation_client = None;
                    self.pending = None;
                    if !binding.prepare_blank(seed) { return; }
                    self.show_html("<!doctype html><html><head></head><body></body></html>", request.url, !replace);
                } else {
                    // The owner already checked scheme/familiarity and bounded
                    // this command. Avoid moving large URLs into the UI queue.
                    if request.url.scheme == "javascript" {
                        if javascript_origin.as_ref().is_some_and(|key| binding.allow_javascript(key)) { self.handle(ToContent::JavascriptUrl(request.url)); }
                    }
                    else { self.send(FromContent::Loading(Some("Loading"))); self.navigate(request, !replace); }
                }
            }
            ToContent::ContextMessage { id, ticket, message } => {
                let Some(binding) = self.config.window_context.as_ref().filter(|binding| binding.id == id) else { return };
                if !binding.acknowledge(ticket) { return; }
                if let Some(page) = self.page.as_mut() {
                    let out = self.engine.deliver_window_message(page, &message);
                    self.apply_outcome(out);
                }
            }
            ToContent::LoadHtml { html, url, push_history } => {
                self.generation += 1;
                self.service_worker_navigation = None;
                self.navigation_client = None;
                self.pending = None;
                self.show_html(&html, url, push_history);
            }
            ToContent::TraverseSameDocument(url) => self.traverse_same_document(url),
            ToContent::Stop => {
                self.service_worker_navigation = None;
                self.navigation_client = None;
                if self.pending.take().is_some() || self.awaiting_scripts || self.load_phase.is_some() {
                    self.generation += 1;
                    self.awaiting_scripts = false;
                    self.load_phase = None;
                    self.send(FromContent::Loading(None));
                    self.send(FromContent::Status("Stopped".into()));
                }
            }
            ToContent::TrimMemory => self.trim_memory(),
            ToContent::Settle => {
                // The collection runs in idle steps of the main loop and the
                // allocator reclaim follows once it is done and the user has
                // been quiet (see `finish_settle`).
                let t = Instant::now();
                if let Some(page) = self.page.as_mut() {
                    self.engine.request_idle_gc(page);
                }
                self.gc_more = true;
                self.settle_pending = Some(SettlePending { since: t, request: t.elapsed() });
            }
            ToContent::MemReport(label) => self.mem_report(label),
            ToContent::Resize(view) => self.resize(view),
            ToContent::SetActive(active) => {
                self.active = active;
                if active {
                    self.dirty = true;
                }
                // The Android browser already owns a snapshot of the last
                // frame. Keep the document alive, but not a second raster
                // cache in each hidden process. SetActive(true) repaints.
                #[cfg(target_os = "android")]
                if !active && crate::lab::isolated_browser() {
                    self.drop_paint_cache();
                }
            }
            ToContent::Scroll { x, y } => self.on_ui_scroll(x, y),
            ToContent::PointerMove { x, y, mods } => self.pointer_move(x, y, mods),
            ToContent::PointerLeave { mods } => self.pointer_leave(mods),
            ToContent::PointerDown { x, y, button, mods, click_count } => self.pointer_down(x, y, button, mods, click_count),
            ToContent::PointerUp { x, y, button, mods, inside } => self.pointer_up(x, y, button, mods, inside),
            ToContent::Wheel { x, y, dx, dy, mods, scrolled: ui_scrolled } => {
                // Scripts see the wheel first and may cancel the scroll
                // (custom zoom / pan widgets, carousels, maps).
                let prevented = self.page_op(|engine, page| engine.wheel(page, x, y, dx, dy, mods)).unwrap_or(false);
                if prevented || ui_scrolled {
                    return;
                }
                self.scroll_under(x, y, dx, dy);
            }
            ToContent::TouchScroll { x, y, dx, dy } => self.scroll_under(x, y, dx, dy),
            ToContent::Key(k) => self.key(&k),
            ToContent::Text(text) => {
                // This message carries committed text, not IME preedit.
                self.edit_control(ControlAction::Insert(&text), "insertText", Some(&text));
            }
            ToContent::Find(query) => {
                self.find.query = query;
                self.find.current = 0;
                self.refresh_find(true);
            }
            ToContent::FindStep(delta) => self.find_step(delta),
            ToContent::ExitFullscreen => {
                if self.page.as_mut().is_some_and(|p| p.exit_fullscreen_all()) {
                    self.dirty = true;
                    self.after_script_activity();
                }
            }
            ToContent::FindClose => {
                self.find = Find::default();
                self.dirty = true;
            }
            ToContent::SelectOption { node, index } => {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                if self.config.embedding.is_some() {
                    let Some((focused, _)) = self.embedded_control() else { return };
                    let Some(page) = &self.page else { return };
                    if node != focused || !page.doc.is_element(node, "select")
                        || !page.doc.select_options(node).get(index).is_some_and(|&n| !page.doc.option_disabled(n)) {
                        return;
                    }
                }
                self.mutate_page(|p| p.select_option(node, index));
                self.dispatch_to(node, "input", input_init(None));
                self.dispatch_to(node, "change", plain_init(false));
            }
            ToContent::CopySelection => {
                let serial = self.engine.clipboard_serial();
                let mods = Modifiers { ctrl: true, ..Default::default() };
                if let Some(out) = self.page.as_mut().and_then(|p| self.engine.clipboard_key_default(p, "c", mods, Some(""))) {
                    if let Some(text) = self.engine.copied_text_since(serial) { self.send(FromContent::Clipboard(text)); }
                    self.apply_outcome(out);
                } else if let Some(text) = self.selection_text() {
                    self.send(FromContent::Clipboard(text));
                }
            }
            ToContent::Eval(src) => {
                let (result, out) = match self.page.as_mut() {
                    Some(page) => self.engine.eval_with_outcome(page, &src),
                    None => ("(no page)".to_string(), ScriptOutcome::default()),
                };
                self.apply_outcome(out);
                if let Some(page) = self.page.as_mut() {
                    let lines = page.take_console();
                    if !lines.is_empty() {
                        self.send(FromContent::Console(lines));
                    }
                }
                self.send(FromContent::EvalResult(result));
                self.after_script_activity();
            }
            ToContent::JavascriptUrl(url) => {
                if let Some(page) = self.page.as_mut() {
                    let _ = crate::scripting::run_javascript_url(&self.engine, page, &url);
                    self.after_script_activity();
                }
            }
            ToContent::ShortcutLinks => {
                if let Some(page) = self.page.as_ref() {
                    let links = crate::gui::shortcut::scan_page(page);
                    self.send(FromContent::ShortcutLinks(links));
                }
            }
            ToContent::ShowText => {
                let (u, t) = self.page.as_ref().map(|p| (p.url.to_string(), p.text())).unwrap_or_default();
                let html = pages::text_page(&u, &t);
                self.generation += 1;
                self.service_worker_navigation = None;
                self.navigation_client = None;
                self.pending = None;
                self.show_html(&html, crate::gui::about_page("text"), true);
            }
            ToContent::ShowReader { source, push_history } => self.show_reader(source, push_history),
            ToContent::Settings(s) => self.apply_settings(s),
            ToContent::PrintPdf(path) => self.print_pdf(path),
            ToContent::InspectTree => self.send_dom_tree(),
            ToContent::CopyElements => {
                // The inspector rows are a shortened view, not the document.
                // Serialize on demand, including hidden/script/style/template
                // contents, attributes and text without any UI row/length cap.
                let html = self.page.as_ref().map(|page| page.doc.serialize(rabbithole_engine::dom::Document::ROOT, false));
                self.send(FromContent::ElementsHtml(html));
            }
            ToContent::InspectNode(node) => self.inspect_node(node),
            ToContent::InspectAt { x, y } => {
                let node = self.page.as_ref().and_then(|p| p.node_at_viewport(x, y));
                self.send_dom_tree();
                self.inspect_node(node);
            }
            ToContent::SaveUrl(url) => {
                let referer = self.page.as_ref().map(|p| p.url.clone());
                let mut req = Request::get(url);
                if let Some(r) = referer {
                    req = req.with_referer(r);
                }
                if let Some(hook) = &self.config.download {
                    // The owner of the downloads (the browser process) fetches and saves it.
                    hook(req);
                    return;
                }
                let sink = self.sink.clone();
                let (tab_id, epoch) = (self.tab_id, self.epoch);
                loader::spawn_download(self.engine.loader.clone(), req, self.download_prefs(), move |d| sink(tab_id, epoch, FromContent::Download(d)));
            }
            ToContent::Shutdown => self.quit = true,
            ToContent::Crash => panic!("deliberate content thread crash"),
            #[cfg(test)]
            ToContent::RepaintEveryScroll => self.legacy_scroll = true,
            #[cfg(test)]
            ToContent::TestVideoFrame { id, in_frame, phase } => {
                if let Some(page) = self.page.as_mut() {
                    self.engine.feed_test_video(page, in_frame, &id, phase);
                    self.dirty = true;
                    self.after_script_activity();
                }
            }
        }
    }

    fn apply_settings(&mut self, s: ContentSettings) {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        let s = if self.config.embedding.as_ref().is_some_and(|e| e.scripts_disabled) {
            ContentSettings { javascript: false, ..s }
        } else { s };
        self.engine.scripting = s.javascript;
        self.engine.loader.load_scripts = s.javascript;
        self.engine.loader.load_images = s.images;
        self.engine.loader.fetcher.accept_language = s.accept_language.clone();
        let policy_changed = s.consent != self.config.settings.consent;
        self.config.settings = s;
        let current = self.page.as_ref().map(|p| p.url.clone()).or_else(|| self.pending.as_ref().map(|(u, _)| u.clone()));
        match current {
            Some(url) => {
                let base = self.blocked_base;
                self.set_blocking_for(&url);
                self.blocked_base = base;
            }
            None => self.engine.loader.fetcher.block_trackers = self.config.settings.block_trackers,
        }
        if policy_changed {
            // A new mode applies to the page on screen right away.
            let choice = self.page.as_ref().and_then(|p| self.consent_choice(p));
            match choice {
                None => self.consent = None,
                Some(c) if self.consent.as_ref().map(|d| d.choice != c || d.finished()).unwrap_or(true) => {
                    self.consent = Some(ConsentDriver::new(c, Instant::now()));
                }
                _ => {}
            }
        }
    }

    fn download_prefs(&self) -> DownloadPrefs {
        DownloadPrefs { dir: self.config.settings.download_dir.clone(), ask: self.config.settings.ask_download, next_id: self.config.next_download_id.clone() }
    }

    // ------------------------------------------------------------ devtools

    /// The DOM as indented rows (elements and non-blank text).
    fn send_dom_tree(&mut self) {
        let Some(page) = self.page.as_ref() else { return };
        let doc = &page.doc;
        let mut rows = Vec::new();
        fn walk(doc: &rabbithole_engine::dom::Document, n: NodeId, depth: usize, rows: &mut Vec<DomRow>) {
            if rows.len() >= 5000 {
                return;
            }
            if let Some(e) = doc.element(n) {
                let mut label = format!("<{}", e.tag);
                for (k, v) in e.attrs.iter().take(6) {
                    let v: String = v.chars().take(60).collect();
                    label.push_str(&format!(" {k}=\"{v}\""));
                }
                label.push('>');
                rows.push(DomRow { node: n, depth, label, is_text: false });
                if matches!(e.tag.as_str(), "script" | "style") {
                    return;
                }
                for c in doc.children(n) {
                    walk(doc, c, depth + 1, rows);
                }
            } else if let Some(t) = doc.text(n) {
                let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
                if !t.is_empty() {
                    let mut label: String = t.chars().take(80).collect();
                    if t.chars().count() > 80 {
                        label.push('…');
                    }
                    rows.push(DomRow { node: n, depth, label: format!("\"{label}\""), is_text: true });
                }
            } else {
                for c in doc.children(n) {
                    walk(doc, c, depth, rows);
                }
            }
        }
        walk(doc, rabbithole_engine::dom::Document::ROOT, 0, &mut rows);
        self.send(FromContent::DomTree(rows));
    }

    fn inspect_node(&mut self, node: Option<NodeId>) {
        // Text nodes are inspected through their parent element.
        let node = node.map(|n| if self.page.as_ref().map(|p| p.doc.element(n).is_none()).unwrap_or(false) { self.page.as_ref().and_then(|p| p.doc.parent(n)).unwrap_or(n) } else { n });
        self.inspect = node;
        self.dirty = true;
        let Some(n) = node else {
            self.send(FromContent::NodeDetails(NodeDetails::default()));
            return;
        };
        let Some(page) = self.page.as_mut() else { return };
        let rect = page.rect_of(n);
        let attrs = page.doc.element(n).map(|e| e.attrs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()).unwrap_or_default();
        let styles = self.engine.computed_style_now(page, n).map(|cs| super::style_summary(&cs, rect)).unwrap_or_default();
        if let Some(r) = rect {
            self.scroll_into_view(r);
        }
        self.send(FromContent::NodeDetails(NodeDetails { node: Some(n), styles, attrs }));
    }

    /// "Print": rasterize the page into A4 pages and write a PDF.
    fn print_pdf(&mut self, path: std::path::PathBuf) {
        let Some(page) = self.page.as_mut() else { return };
        // Everything is printed: no painted-area shortcut.
        page.incr.present_area = None;
        self.engine.present(page);
        let t = Instant::now();
        let pages = crate::gui::pdf::paginate(&page.display_list, &page.fonts, page.viewport.width, page.content_height(), page.background, 2.0);
        let title = if page.title.trim().is_empty() { page.url.to_string() } else { page.title.trim().to_string() };
        let pdf = crate::gui::pdf::write_pdf(&pages, crate::gui::pdf::A4, &title);
        debug_time("print to PDF", t);
        let msg = match std::fs::write(&path, pdf) {
            Ok(()) => format!("Saved PDF ({} page{}): {}", pages.len(), if pages.len() == 1 { "" } else { "s" }, path.display()),
            Err(e) => format!("Could not save the PDF: {e}"),
        };
        self.send(FromContent::Status(msg));
    }

    // ---------------------------------------------------------- navigation

    /// Requests blocked in this tab since its last top-level navigation.
    fn blocked_here(&self) -> u64 {
        self.engine.loader.fetcher.blocked_requests.load(Ordering::Relaxed).saturating_sub(self.blocked_base)
    }

    /// Blocking follows the top-level site: the loader (and so every
    /// subresource, frame and cosmetic filter of the document) is set up
    /// before the document request. Called for each top-level navigation.
    fn set_blocking_for(&mut self, url: &Url) {
        let s = &self.config.settings;
        let blocking = crate::profile::blocking_for(s.block_trackers, &s.adblock_allowed, url);
        // Images fetched under other rules (the other blocking state, or the
        // start-up fallback list) must not be reused by this page.
        let ready = blocking && rabbithole_engine::net::blocker::engine_ready();
        if self.engine.loader.fetcher.block_trackers != blocking || self.blocker_ready != ready {
            self.engine.loader.clear_image_cache();
        }
        self.blocker_ready = ready;
        self.engine.loader.fetcher.block_trackers = blocking;
        self.blocked_base = self.engine.loader.fetcher.blocked_requests.load(Ordering::Relaxed);
    }

    fn navigate(&mut self, request: Request, push_history: bool) {
        self.set_blocking_for(&request.url);
        // Tell the old page it is going away.
        if let Some(page) = self.page.as_mut() {
            if page.has_scripts() {
                for ev in ["beforeunload", "pagehide", "unload"] {
                    let _ = self.engine.dispatch_window_event(page, ev);
                }
            }
        }
        self.generation += 1;
        self.service_worker_navigation = None;
        self.navigation_client = None;
        self.pending = Some((request.url.clone(), push_history));
        self.awaiting_scripts = false;
        self.running_scripts = None;
        self.load_phase = None;
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.config.embedding.is_some() {
            // The browser validates the grant and response before releasing
            // bytes. A local service worker cannot intercept this navigation.
            if !self.allows_embedded_navigation(&request) {
                self.reject_embedding();
                return;
            }
            self.spawn_navigation_loader(request, None);
            return;
        }
        match self.engine.begin_service_worker_navigation(request.clone(), self.view.viewport) {
            Ok(Some(navigation)) => { self.service_worker_navigation = Some(navigation); return; }
            Ok(None) => {},
            Err(error) => { self.on_load(self.generation, LoadResult::Loaded(Err(error.to_string()))); return; }
        }
        self.spawn_navigation_loader(request, None);
    }

    fn poll_service_worker_navigation(&mut self) {
        let Some(mut navigation) = self.service_worker_navigation.take() else { return };
        match self.engine.poll_service_worker_navigation(&mut navigation) {
            std::task::Poll::Pending => self.service_worker_navigation = Some(navigation),
            std::task::Poll::Ready(Ok(result)) => {
                let console = navigation.take_console();
                if !console.is_empty() { self.send(FromContent::Console(console)); }
                let request = Request::get(result.response.url.clone());
                self.navigation_client = Some((self.generation, result.client));
                self.spawn_navigation_loader(request, Some(result.response));
            }
            std::task::Poll::Ready(Err(error)) => self.on_load(self.generation, LoadResult::Loaded(Err(error.to_string()))),
        }
    }

    fn spawn_navigation_loader(&mut self, request: Request, response: Option<rabbithole_engine::net::Response>) {
        let job = LoadJob {
            loader: self.engine.loader.clone(),
            request,
            response,
            viewport: self.view.viewport,
            downloads: self.download_prefs(),
            download_hook: self.config.download.clone(),
        };
        let generation = self.generation;
        let tx = self.tx.clone();
        let sink = self.sink.clone();
        let (tab_id, epoch) = (self.tab_id, self.epoch);
        loader::spawn(
            job,
            move |result| {
                let _ = tx.send(Inbox::Load { generation, result });
            },
            move |d| sink(tab_id, epoch, FromContent::Download(d)),
        );
    }

    fn on_load(&mut self, generation: u64, result: LoadResult) {
        if generation != self.generation {
            return; // stale (stopped or superseded)
        }
        match result {
            LoadResult::Loaded(Ok(LoadOutcome::Page(loaded))) => {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                if !self.engine.allows_remote_response(&loaded) {
                    self.reject_embedding();
                    return;
                }
                let push = self.pending.take().map(|(_, p)| p).unwrap_or(true);
                let t = Instant::now();
                let mut page = self.engine.build_page_unscripted(*loaded, self.view.viewport);
                if let Some((generation, client)) = self.navigation_client.take() {
                    if generation == self.generation { self.engine.bind_service_worker_navigation_client(&mut page, client); }
                }
                debug_time("build (style + layout)", t);
                self.awaiting_scripts = true;
                self.install(page, push);
                // First paint now, before the scripts arrive and run.
                self.flush();
            }
            LoadResult::Loaded(Ok(LoadOutcome::Download)) => {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                if self.config.embedding.is_some() {
                    self.reject_embedding();
                    return;
                }
                self.navigation_client = None;
                let url = self.pending.take().map(|(u, _)| u.to_string()).unwrap_or_default();
                self.send(FromContent::Loading(None));
                self.send(FromContent::Status(format!("Downloading {url}")));
            }
            LoadResult::Loaded(Err(e)) if e.contains(loader::MOVED_MARKER) => {
                // The browser moved this navigation to another process: it
                // is not an error and shows nothing here (the UI replaces
                // this content).
                self.navigation_client = None;
                self.pending = None;
            }
            LoadResult::Loaded(Err(e)) => {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                if self.config.embedding.is_some() {
                    self.reject_embedding();
                    return;
                }
                self.navigation_client = None;
                let (url, push) = self.pending.take().unwrap_or_else(|| (crate::gui::about_url(), true));
                let html = pages::error_page(&url.to_string(), &e);
                self.show_html(&html, url, push);
            }
            LoadResult::Scripts(scripts) => {
                if !self.awaiting_scripts {
                    return;
                }
                self.awaiting_scripts = false;
                self.send(FromContent::Loading(Some("Running scripts")));
                let Some(page) = self.page.as_mut() else { return };
                page.scripts = scripts;
                self.engine.start_page_load_scripts(page);
                self.running_scripts = Some(Instant::now());
                self.continue_scripts();
            }
        }
    }

    /// Run the next slice of load-time scripts; once they are all done,
    /// finish the load (outcome, title, image phase, fragment).
    fn continue_scripts(&mut self) {
        let Some(started) = self.running_scripts else { return };
        let Some(page) = self.page.as_mut() else {
            self.running_scripts = None;
            return;
        };
        if !self.engine.continue_page_load(page, Some(SCRIPT_SLICE)) {
            // Paint what the scripts built so far and handle input before
            // the next slice.
            self.dirty = true;
            return;
        }
        self.running_scripts = None;
        debug_time("scripts", started);
        if let Some(d) = self.consent.as_mut() {
            d.extend_watch(Instant::now());
        }
        let out = self.take_load_outcome();
        self.dirty = true;
        self.update_title();
        self.load_phase = self.remaining_load_phase();
        self.send(FromContent::Loading(self.load_phase));
        if self.scroll == (0.0, 0.0) {
            if let Some(f) = self.page.as_ref().and_then(|p| p.url.fragment.clone()) {
                self.scroll_to_fragment(&f);
            }
        }
        self.apply_outcome(out);
    }

    /// Show generated HTML (internal and error pages).
    fn show_html(&mut self, html: &str, url: Url, push_history: bool) {
        let page = self.engine.load_html(html, url, self.view.viewport);
        self.awaiting_scripts = false;
        self.install(page, push_history);
        let out = self.take_load_outcome();
        self.update_title();
        self.send(FromContent::Loading(None));
        self.apply_outcome(out);
    }

    /// What the page's load-time scripts asked for.
    fn take_load_outcome(&mut self) -> ScriptOutcome {
        let Some(page) = self.page.as_mut() else { return ScriptOutcome::default() };
        let navigation = self.engine.take_page_navigation(page);
        let new_windows = std::mem::take(&mut page.script.new_windows);
        let dialogs = std::mem::take(&mut page.script.dialogs);
        let scroll_to = page.requested_scroll.take();
        ScriptOutcome { navigation, new_windows, dialogs, scroll_to, ..Default::default() }
    }

    fn drop_paint_cache(&mut self) {
        self.cache = None;
        self.layer_cache.clear();
        self.painted = None;
        self.dirty = true;
    }

    /// Free what can be rebuilt: paint caches, shared images no page holds,
    /// script garbage, and the allocator's free lists.
    fn trim_memory(&mut self) {
        // Background state: finish the old pages' teardown now.
        rabbithole_js::heap::teardown_finish();
        rabbithole_js::alloc::quarantine_frees(false);
        self.teardown_more = false;
        self.post_navigation_due = None;
        self.drop_paint_cache();
        let freed_images = self.engine.loader.trim_image_cache(true);
        self.engine.loader.trim_caches(true);
        self.engine.fonts.trim_memory();
        let t0 = std::time::Instant::now();
        // Compaction stalls this thread for up to a few seconds on a large
        // heap: only while the tab is not shown (app hidden or background tab).
        let compact = !self.active;
        let freed_objects = self.page.as_mut().map(|p| if compact { p.compact_garbage() } else { p.collect_garbage() }).unwrap_or(0);
        crate::gui::memlog::log_line(&format!("trim script heap collected (compacted={compact}) in {:?}", t0.elapsed()));
        rabbithole_js::trim_thread_caches();
        let st = rabbithole_js::alloc::reclaim_stats();
        crate::gui::memlog::log_line(&format!("trim reclaim={st:?}"));
        crate::gui::memlog::log_line(&format!("trim tab={} freed_images={} freed_js_objects={freed_objects}", self.tab_id, crate::gui::memlog::fmt_mb(freed_images)));
        crate::gui::memlog::purge();
        self.mem_report("after trim");
    }

    /// One `rh-mem` line for this tab.
    fn mem_report(&mut self, label: &str) {
        use crate::gui::memlog::fmt_mb;
        let m = self.page.as_mut().map(|p| p.memory_report()).unwrap_or_default();
        let (cn, cb, cun, cub) = self.engine.loader.image_cache_stats();
        let (ff, fb, gn, gb) = self.engine.fonts.memory_report();
        let paint = self.cache.as_ref().map(|c| c.canvas.data.len() * 4).unwrap_or(0);
        let layers: usize = self.layer_cache.iter().map(|c| c.layer.approx_bytes()).sum();
        crate::gui::memlog::log_line(&format!("{label} tab={} caches {}", self.tab_id, self.engine.loader.cache_report()));
        if let Some(page) = self.page.as_mut().filter(|_| crate::gui::memlog::census_enabled()) {
            // On demand only (a report was asked for): walks the whole heap.
            let c = page.memory_census();
            for (name, js) in &c.js {
                crate::gui::memlog::log_line(&format!("{label} tab={} js[{name}] {}", self.tab_id, js.one_line()));
                for l in js.detail_lines() {
                    crate::gui::memlog::log_line(&format!("{label} tab={} js[{name}] {l}", self.tab_id));
                }
            }
            for l in c.lines().into_iter().filter(|l| !l.starts_with("js[")) {
                crate::gui::memlog::log_line(&format!("{label} tab={} {l}", self.tab_id));
            }
        }
        crate::gui::memlog::log_line(&format!(
            "{label} tab={} page_images={} px={} anim={} cache_images={cn} cache={} cache_unref={cun}/{} js_live={} js_slots={} live_pages={} live_realms={} thread_net={} proc_live={} fonts={ff}/{} glyphs={gn}/{} paint_canvas={} layers~{} dl_items={}",
            self.tab_id, m.images, fmt_mb(m.image_bytes), fmt_mb(m.anim_bytes), fmt_mb(cb), fmt_mb(cub), m.js_live_objects, m.js_slots,
            rabbithole_engine::LIVE_PAGES.load(Ordering::Relaxed), rabbithole_engine::LIVE_REALMS.load(Ordering::Relaxed),
            fmt_mb(m.thread_bytes.max(0) as usize), fmt_mb(m.process_bytes.max(0) as usize), fmt_mb(fb), fmt_mb(gb), fmt_mb(paint), fmt_mb(layers), m.display_items
        ));
    }

    /// A new document replaces the old one.
    fn install(&mut self, page: Page, push_history: bool) {
        self.running_scripts = None;
        // The old page's settle is moot; the new load asks again.
        self.settle_pending = None;
        self.edit = None;
        self.focus = None;
        self.press = None;
        self.find.matches.clear();
        self.find.current = 0;
        self.scroll = (0.0, 0.0);
        self.painted = None;
        self.cache = None;
        self.layer_cache.clear();
        self.fixed_trace = None;
        self.inspect = None;
        self.sent_hover = ("default", None);
        let title = if page.title.trim().is_empty() { page.url.to_string() } else { page.title.trim().to_string() };
        self.sent_title = title.clone();
        self.load_phase = if self.awaiting_scripts { Some("Loading scripts") } else { None };
        // The UI resets its copy of the page state when it sees `Committed`:
        // forget what was sent so the new document's state is sent again
        // even when it equals the old one's.
        self.sent_state = PageState::default();
        self.inner_scroll_key = None;
        #[cfg(target_os = "android")]
        {
            self.commit_at = Some(Instant::now());
            self.remote.reset();
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        self.remote.reset();
        self.send(FromContent::Committed { url: page.url.clone(), title, push_history });
        self.send(FromContent::Hover { cursor: "default", link: None });
        let fragment = page.url.fragment.clone();
        self.consent = self.consent_choice(&page).map(|c| ConsentDriver::new(c, Instant::now()));
        // The old page goes now, except the objects of its JS heap, which
        // wait in the graveyard to be freed in slices (see `teardown_slice`).
        let t_drop = Instant::now();
        // What the old page frees is kept apart from what the new page
        // allocates (see `quarantine_frees`) until the reclaim takes it.
        // The blocks the old page freed before (its garbage) are set aside
        // too, so the new page does not fill the old page's chunks.
        rabbithole_js::alloc::quarantine_cache();
        rabbithole_js::alloc::quarantine_frees(true);
        drop(self.page.replace(page));
        rabbithole_js::alloc::quarantine_frees(false);
        let dropped = t_drop.elapsed();
        self.teardown_more = rabbithole_js::heap::teardown_pending();
        self.post_navigation_due = Some(Instant::now());
        crate::gui::memlog::log_line(&format!("navigated drop_old={dropped:?} tab={} graveyard={}", self.tab_id, self.teardown_more));
        if let Some(binding) = &self.config.window_context { binding.ready(); }
        self.dirty = true;
        if let Some(f) = fragment {
            self.scroll_to_fragment(&f);
        }
        if !self.find.query.is_empty() {
            self.refresh_find(false);
        }
    }

    // ------------------------------------------------------ cookie dialogs

    /// What to do with this page's consent dialog (None: leave it alone).
    fn consent_choice(&self, page: &Page) -> Option<rabbithole_engine::consent::Choice> {
        if !matches!(page.url.scheme.as_str(), "http" | "https") {
            return None;
        }
        let host = page.url.host.clone();
        // Reload-loop guard: a site that keeps showing its dialog after
        // three handled ones within a minute is left alone.
        let recent = self.consent_recent.iter().filter(|(h, t)| *h == host && t.elapsed() < Duration::from_secs(60)).count();
        if recent >= 3 {
            return None;
        }
        self.config.settings.consent.choice_for(&host)
    }

    /// Run the consent driver when due.
    fn consent_tick(&mut self) {
        if self.awaiting_scripts || self.running_scripts.is_some() {
            return;
        }
        let Some(mut d) = self.consent.take() else { return };
        let now = Instant::now();
        if d.next.map(|n| n > now).unwrap_or(true) {
            self.consent = Some(d);
            return;
        }
        let Some(page) = self.page.as_mut() else { return };
        let step = d.step(&self.engine, page, now);
        match step {
            ConsentStep::Idle => self.consent = Some(d),
            ConsentStep::Finished(r) => {
                self.consent = Some(d);
                self.report_consent(r);
            }
            ConsentStep::Clicked { action, outcome } => {
                self.dirty = true;
                let leaves = outcome.navigation.is_some() || matches!(action, ClickAction::Navigate { new_tab: false, .. } | ClickAction::Submit { .. });
                let report = if leaves { d.navigated() } else { None };
                self.consent = Some(d);
                if let Some(r) = report {
                    self.report_consent(r);
                }
                self.apply_outcome(outcome);
                match action {
                    ClickAction::Navigate { url, new_tab: false } => self.follow_link(url, false),
                    ClickAction::Submit { form, submitter } => self.submit_form(submitter.unwrap_or(form), submitter),
                    _ => {}
                }
                self.after_script_activity();
            }
        }
    }

    fn report_consent(&mut self, r: ConsentReport) {
        let Some(page) = self.page.as_ref() else { return };
        let Some(choice) = self.consent.as_ref().map(|d| d.choice) else { return };
        use rabbithole_engine::consent::ConsentOutcome;
        let host = page.url.host.clone();
        if matches!(r.outcome, ConsentOutcome::Accepted | ConsentOutcome::Rejected) {
            self.consent_recent.retain(|(_, t)| t.elapsed() < Duration::from_secs(60));
            self.consent_recent.push((host.clone(), Instant::now()));
        }
        let ev = crate::autocookies::ConsentEvent { host, url: page.url.to_string(), outcome: r.outcome, choice, button: r.button, vendor: r.vendor, in_frame: r.in_frame, steps: r.steps };
        self.send(FromContent::Consent(ev));
    }

    /// Reader view of `source` (see `gui::reader_page`): extracted from the
    /// page when it is the original document, from the cache on reloads;
    /// without either, the original page is loaded instead.
    fn show_reader(&mut self, source: Url, push_history: bool) {
        use crate::gui::reader_page as rp;
        let html = match rp::resolve(self.page.as_ref(), &source) {
            rp::Reader::Article(a) => rp::article_html(&a, &source),
            rp::Reader::Unavailable => rp::unavailable_html(&source),
            rp::Reader::Missing => return self.navigate(Request::get(source), push_history),
        };
        let Some(address) = Url::parse(&rp::address(&source)) else { return };
        self.generation += 1;
        self.service_worker_navigation = None;
        self.navigation_client = None;
        self.pending = None;
        self.show_html(&html, address, push_history);
    }

    fn update_title(&mut self) {
        let Some(page) = self.page.as_ref() else { return };
        let t = page.doc.title().map(|t| t.trim().to_string()).unwrap_or_default();
        if !t.is_empty() && t != self.sent_title {
            self.sent_title = t.clone();
            self.send(FromContent::Title(t));
        }
    }

    // ------------------------------------------------------------- viewing

    fn resize(&mut self, view: ViewSize) {
        if view == self.view {
            return;
        }
        #[cfg(target_os = "android")]
        let before = self.view;
        #[cfg(target_os = "android")]
        let field = self.edit.as_ref().map(|edit| edit.node).filter(|&node| {
            if !self.active || !keyboard_shrink(before, view) { return false; }
            let Some(page) = self.page.as_ref() else { return false };
            let visible = Rect::new(self.scroll.0, self.scroll.1, before.viewport.width, before.viewport.height);
            page.layout.near_scrollports(&page.doc, node, visible, 0.0)
        });
        let scale_changed = (view.scale - self.view.scale).abs() > 1e-4;
        self.view = view;
        if scale_changed {
            self.engine.set_device_pixel_ratio(view.scale);
        }
        let Some(page) = self.page.as_mut() else { return };
        let resized = page.viewport != view.viewport;
        if resized || scale_changed {
            self.engine.relayout(page, view.viewport);
            self.engine.flush_display_list(page);
            self.adopt_anchor_scroll();
        }
        self.dirty = true;
        if resized {
            self.dispatch_window("resize");
        }
        let (x, y) = self.scroll;
        self.set_scroll(x, y);
        // Android adjustResize can cover a field that was visible at tap
        // time. Recheck focus and geometry after the page's resize handlers.
        #[cfg(target_os = "android")]
        if let Some(node) = field.filter(|&n| self.edit.as_ref().is_some_and(|e| e.node == n)) {
            self.reveal_edit_after_resize(node);
        }
        if !self.find.query.is_empty() {
            self.refresh_find(false);
        }
    }

    #[cfg(target_os = "android")]
    fn reveal_edit_after_resize(&mut self, node: NodeId) {
        let Some(page) = self.page.as_ref() else { return };
        let Some(rect) = page.layout_rect_of(node) else { return };
        let (x, y) = self.scroll;
        let Some(target) = keyboard_scroll_y(rect, y, self.view.viewport.height) else { return };
        if self.engine.viewport_scroll_lock(page).1 { return; }
        // A document scroll cannot reliably reposition a fixed or sticky
        // control. Its layout coordinates can differ from its visual ones.
        let mut ancestor = Some(node);
        while let Some(n) = ancestor {
            use rabbithole_engine::style::Position;
            if page.styles.get(n).is_some_and(|s| matches!(s.position, Position::Fixed | Position::Sticky)) {
                return;
            }
            ancestor = page.doc.flat_parent(n);
        }
        self.set_scroll(x, target);
    }

    fn max_scroll(&self) -> (f32, f32) {
        let vp = self.view.viewport;
        match self.page.as_ref() {
            Some(p) => ((p.content_width() - vp.width).max(0.0), (p.content_height() - vp.height).max(0.0)),
            None => (0.0, 0.0),
        }
    }

    /// The UI scrolled the page.
    fn on_ui_scroll(&mut self, x: f32, y: f32) {
        let (mx, my) = self.max_scroll();
        let (x, y) = (x.clamp(0.0, mx), y.clamp(0.0, my));
        if (x, y) == self.scroll {
            return;
        }
        if y != self.scroll.1 {
            self.scroll_dir = if y > self.scroll.1 { 1 } else { -1 };
            self.scroll_dir_at = Instant::now();
        }
        self.scroll = (x, y);
        if let Some(page) = self.page.as_mut() {
            self.engine.set_page_scroll(page, x, y);
        }
        if self.needs_repaint_at_scroll() {
            self.dirty = true;
        }
        self.dispatch_scroll_event();
    }

    /// Scroll requested by the page itself (keys, find, focus, scripts):
    /// apply it and tell the UI.
    fn set_scroll(&mut self, x: f32, y: f32) {
        let (mx, my) = self.max_scroll();
        let (x, y) = (x.clamp(0.0, mx), y.clamp(0.0, my));
        if (x, y) == self.scroll {
            return;
        }
        self.scroll = (x, y);
        if let Some(page) = self.page.as_mut() {
            self.engine.set_page_scroll(page, x, y);
        }
        self.dirty = true;
        self.send(FromContent::ScrollTo { x, y });
        // Coordinates change now; scroll is an event-loop notification. A
        // handler can request another position after >16ms: dispatching here
        // would recursively enter it again from apply_outcome, before input,
        // painting or load-time script continuation can get another turn.
        self.scroll_event_pending = true;
    }

    fn dispatch_scroll_event(&mut self) {
        if self.last_scroll_dispatch.elapsed() >= SCROLL_EVENT_INTERVAL {
            self.scroll_event_pending = false;
            self.last_scroll_dispatch = Instant::now();
            let st = if self.active { scrollstats::start() } else { None };
            self.dispatch_window("scroll");
            if st.is_some() {
                scrollstats::count(Stat::ScrollEvN);
            }
            scrollstats::end(Stat::ScrollEvUs, st);
        } else {
            self.scroll_event_pending = true;
        }
    }

    /// Fire a throttled `scroll` event when its time has come.
    fn flush_scroll_event(&mut self) {
        if self.scroll_event_pending && self.last_scroll_dispatch.elapsed() >= SCROLL_EVENT_INTERVAL {
            self.dispatch_scroll_event();
        }
    }

    /// Does the last frame still show the viewport at the current scroll?
    fn needs_repaint_at_scroll(&self) -> bool {
        let Some(p) = &self.painted else { return true };
        if p.scroll_dependent || (p.scale - self.view.scale).abs() > 1e-4 || p.scroll.0 != self.scroll.0 {
            return true;
        }
        let vh = self.view.viewport.height;
        // Margin that must remain painted in each direction. Scrolling in a
        // direction asks for half of the ahead margin (so the next paint
        // starts early and is partial); nothing is asked behind.
        let (top_slack, bottom_slack) = match self.scroll_dir {
            1 => (0.0, vh * OVERSCAN_AHEAD * AHEAD_REPAINT_FRACTION),
            -1 => (vh * OVERSCAN_AHEAD * AHEAD_REPAINT_FRACTION, 0.0),
            _ => (vh * OVERSCAN * 0.25, vh * OVERSCAN * 0.25),
        };
        let (top, bottom) = (self.scroll.1, self.scroll.1 + vh);
        let content_h = self.page.as_ref().map(|p| p.content_height()).unwrap_or(0.0);
        let c = p.covered;
        // Keep some painted margin in the scroll direction, unless the
        // frame already reaches the document's edge.
        let top_ok = top - top_slack >= c.y || c.y <= 0.0;
        let bottom_ok = bottom + bottom_slack <= c.bottom() || c.bottom() >= content_h - 0.5;
        let visible = top >= c.y && bottom <= c.bottom() + 0.5;
        !(top_ok && bottom_ok && visible)
    }

    /// A layout moved the page to keep its scroll anchor in place (CSS
    /// Scroll Anchoring): follow it and tell the UI. The engine queues the
    /// `scroll` event.
    fn adopt_anchor_scroll(&mut self) {
        let Some(page) = self.page.as_mut() else { return };
        if !std::mem::take(&mut page.scroll_anchored) {
            return;
        }
        let (x, y) = page.page_scroll;
        if (x, y) == self.scroll {
            return;
        }
        self.scroll = (x, y);
        self.dirty = true;
        self.send(FromContent::ScrollTo { x, y });
    }

    /// Ensure a document rect is visible (vertically).
    fn scroll_into_view(&mut self, r: Rect) {
        let vh = self.view.viewport.height;
        let (sx, sy) = self.scroll;
        if r.y < sy {
            self.set_scroll(sx, r.y - 20.0);
        } else if r.bottom() > sy + vh {
            self.set_scroll(sx, r.bottom() - vh + 20.0);
        }
    }

    fn scroll_to_fragment(&mut self, fragment: &str) {
        // An element named by the fragment wins over the special `top`.
        if let Some(y) = self.page.as_ref().and_then(|p| p.fragment_scroll(fragment)) {
            self.set_scroll(0.0, y);
        }
    }

    // ------------------------------------------------------------ painting

    fn paint(&mut self) {
        let t = Instant::now();
        let st = scrollstats::start();
        self.paint_frame();
        scrollstats::end_paint(st);
        debug_time("paint", t);
    }

    fn paint_frame(&mut self) {
        let paint_start = Instant::now();
        // Layout first: scroll anchoring may move the viewport.
        let st = scrollstats::start();
        if let Some(page) = self.page.as_mut() {
            self.engine.flush_display_list(page);
        }
        scrollstats::end(Stat::LayoutUs, st);
        self.adopt_anchor_scroll();
        let Some(page) = self.page.as_mut() else { return };
        let video_paint = page.video_paint_start();
        let _perf = (page.incr.video_frame_pending || page.frames_video_pending()).then(|| {
            rabbithole_engine::script::perf::add(rabbithole_engine::script::perf::Counter::Paints, 1);
            rabbithole_engine::script::perf::timer(rabbithole_engine::script::perf::Counter::PaintNs)
        });
        // Child frames are rasterized now, when a frame is shown.
        // Frames and SVGs beyond the painted canvas (plus a viewport of slack
        // on each side) keep their last raster until they come near.
        let (psx, psy) = self.scroll;
        let pvp = self.view.viewport;
        page.incr.present_area = Some(Rect::new(psx - pvp.width, psy - pvp.height, pvp.width * 3.0, pvp.height * 3.0));
        let present_t = scrollstats::start();
        self.engine.present(page);
        scrollstats::end(Stat::PresentUs, present_t);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        self.sync_remote_frames();
        self.dirty = false;
        let page = self.page.as_mut().expect("page");
        let present_end = video_paint.map(|_| Instant::now());
        let s = self.view.scale;
        let vp = self.view.viewport;
        let (sx, sy) = self.scroll;
        let content_h = page.content_height().max(vp.height);
        // More margin ahead of a scroll in progress than behind it.
        let dir = if self.scroll_dir_at.elapsed() < SCROLL_DIR_TTL && !self.legacy_scroll && !legacy_scroll_paint() { self.scroll_dir } else { 0 };
        let (margin_top, margin_bottom) = match dir {
            1 => (OVERSCAN_BEHIND, OVERSCAN_AHEAD),
            -1 => (OVERSCAN_AHEAD, OVERSCAN_BEHIND),
            _ => (OVERSCAN, OVERSCAN),
        };
        let (margin_top, margin_bottom) = (vp.height * margin_top, vp.height * margin_bottom);
        // The canvas origin sits on a whole device pixel, so moving it
        // shifts the old pixels exactly.
        let oy = ((sy - margin_top).max(0.0) * s).floor() / s;
        // Near the top the margin that does not fit above goes below, so
        // the canvas keeps its height and its pixels stay reusable.
        let span = vp.height + margin_top + margin_bottom;
        let bottom = (oy + span).max(sy + vp.height + margin_bottom).min(content_h.max(sy + vp.height));
        let max_h = self.view.height as f32 * (1.0 + 2.0 * OVERSCAN) + 2.0;
        // (A whole number of device rows within float error stays that
        // number: the canvas keeps its height as the origin moves.)
        let rows = (bottom - oy) * s;
        let rows = if (rows - rows.round()).abs() < 1e-3 { rows.round() } else { rows.ceil() };
        let h = rows.clamp(1.0, max_h.min(16384.0)) as u32;
        let w = self.view.width.max(1);
        let origin = (sx, oy);
        let fixed = page.layout.has_sticky_or_fixed();
        // Fixed and sticky boxes (and what is painted above them) become
        // layers the UI can keep in place while it scrolls the canvas.
        // (`RH_NO_PAGE_LAYERS` paints a single canvas, for comparisons.)
        let layered = (!page.display_list.fixed_bounds.is_empty() || page.display_list.sticky.iter().any(|p| p.port.is_none()))
            && !no_page_layers();
        let plan_t = scrollstats::start();
        let plan = if layered { page.display_list.layer_plan() } else { Err("no-fixed") };
        // A transparent, viewport-sized container says little about the
        // ink in it. Stage its fixed runs before splitting the base. This
        // lets a separate sticky bar keep its motion on a sparse page.
        #[cfg(target_os = "android")]
        let mut staged = Vec::new();
        #[cfg(target_os = "android")]
        let plan = plan.and_then(|plan| {
            if crate::lab::isolated() {
                // A fixed child can't follow a marker baked into a moving
                // clip. Present that paint atomically with its placement.
                if self.remote.has_fixed_child() && !fixed_in_own_layers(&page.display_list, &plan) {
                    return Err("nested-fixed-frame");
                }
                if self.remote.has_sticky_child() && !layers_are_scroll_free(&page.display_list, &plan) {
                    return Err("nested-sticky-frame");
                }
                staged = stage_mobile_layers(&page.display_list, &plan, self.view, &page.fonts, &self.layer_cache)?;
            }
            Ok(plan)
        });
        let independent = plan.as_ref().is_ok_and(|p| layers_are_scroll_free(&page.display_list, p));
        // A marker baked into a moving clip cannot move independently of
        // that clip. Use one raster in that case, so the browser can apply
        // the painted scroll offset to all its children's anchors.
        // Android uses the finer fixed and sticky checks above.
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let plan = if plan.is_ok() && !independent && self.remote.has_anchored_child() {
            Err("nested-frame")
        } else { plan };
        scrollstats::end(Stat::PlanUs, plan_t);
        if layered {
            let reason = plan.as_ref().err().copied().unwrap_or("promoted");
            if self.fixed_trace != Some(reason) {
                if std::env::var_os("RH_FIXED_LAYER_TRACE").is_some() {
                    eprintln!("rh_fixed_layer tab={} reason={reason}", self.tab_id);
                }
                self.fixed_trace = Some(reason);
            }
        } else { self.fixed_trace = None; }
        if layered && scrollstats::on() {
            match &plan {
                Ok(p) => scrollstats::trace(&format!("plan layers={} base={} items={} sticky={} fixed_groups={} kinds={:?}", p.layers.len(), p.base, page.display_list.items.len(), page.display_list.sticky.len(), page.display_list.fixed_bounds.len(),
                    p.layers.iter().map(|l| format!("{:?}:{}", l.0, l.1.len())).take(20).collect::<Vec<_>>())),
                Err(why) => scrollstats::trace(&format!("plan fallback={why} items={} sticky={} fixed_groups={}", page.display_list.items.len(), page.display_list.sticky.len(), page.display_list.fixed_bounds.len())),
            }
        }
        let plan = plan.ok();
        // Can pixels of the previous frame be shifted and reused when the
        // page scrolls? Not with fixed backgrounds (the list is rebuilt per
        // scroll position) or fixed / sticky content outside its own layer
        // (it would be painted for one scroll position inside the canvas).
        let has_page_fixed = !page.display_list.fixed_bounds.is_empty() || page.display_list.sticky.iter().any(|p| p.port.is_none());
        let nested_sticky = has_nested_sticky(&page.display_list);
        let scroll_free = !page.layout.depends_on_page_scroll() && !self.legacy_scroll && !legacy_scroll_paint();
        let reusable = scroll_free && match &plan {
            Some(_) => independent,
            None => !has_page_fixed,
        };
        // A layer that reads the pixels below it is a snapshot of one scroll
        // position: it must be painted again as the page scrolls.
        let backdrop = plan.as_ref().is_some_and(|p| p.layers.iter().any(|l| matches!(l.0, LayerKind::FixedBackdrop | LayerKind::StickyBackdrop(_))));
        let scroll_dependent = fixed && (!reusable || backdrop);
        let fixed_split = plan.as_ref().map(|p| p.base);
        let base_end = fixed_split.unwrap_or(page.display_list.items.len());
        let fixed_origin = (sx - origin.0, sy - origin.1);
        let raster_view = Rect::new(0.0, 0.0, w as f32, h as f32);
        let background = page.background;
        // Without reusable pixels the damage is relative to the viewport.
        let fixed_scroll = (fixed && !reusable).then_some(self.scroll);
        // Damage is relative to the viewport when fixed items are present.
        let damage_origin = fixed_scroll.unwrap_or(origin);
        let video_update = page.incr.video_frame_pending;

        // With fixed/sticky items only reuse pixels for an unmoved viewport.
        // `partial`: the cached pixels brought up to date; `spare`: a
        // canvas of the right size to repaint fully.
        let base_t = scrollstats::start();
        let mut partial: Option<Canvas> = None;
        let mut spare: Option<Canvas> = None;
        // How the base pixels were brought up to date: rows shifted and
        // device rows repainted. Layers anchored to the document follow.
        let mut update: Option<(i64, Vec<Rect>)> = None;
        let mut old_origin = None;
        if let Some(c) = self.cache.take() {
            old_origin = Some(c.origin);
            let can_reuse = c.fixed_split == fixed_split && c.fixed_scroll == fixed_scroll && (fixed_scroll.is_none() || (video_update && c.origin == origin));
            let compatible = can_reuse && s >= 1.0 && (c.scale - s).abs() < 1e-4 && c.canvas.width == w && c.canvas.height == h && c.origin.0 == origin.0;
            let shift = (origin.1 - c.origin.1) * s;
            let dy = shift.round() as i64;
            let exact = (shift - dy as f32).abs() < 0.01 && dy.unsigned_abs() < h as u64;
            let old_damage_origin = c.fixed_scroll.unwrap_or(c.origin);
            let damage = if compatible && exact { self.engine.paint_damage_since(page, old_damage_origin) } else { None };
            if scrollstats::on() {
                scrollstats::trace(&format!("reuse depends_on_scroll={} layers_free={} scroll_free={scroll_free} reusable={reusable} backdrop={backdrop} fixed_scroll={} split_same={} can_reuse={can_reuse} compatible={compatible} exact={exact} dy={dy} canvas={}x{} want={w}x{h} scale_same={} origin_x_same={} damage={}",
                    page.layout.depends_on_page_scroll(), plan.as_ref().map_or(false, |p| layers_are_scroll_free(&page.display_list, p)),
                    fixed_scroll.is_some(), c.fixed_split == fixed_split, c.canvas.width, c.canvas.height, (c.scale - s).abs() < 1e-4, c.origin.0 == origin.0, damage.as_ref().map_or("none".to_string(), |d| format!("{}r/{:.0}css2", d.len(), d.iter().map(|r| r.w * r.h).sum::<f32>()))));
            }
            if scrollstats::on() && damage.is_none() && compatible && exact {
                scrollstats::trace(&format!("damage-none {}", self.engine.paint_damage_diag(page, old_damage_origin)));
            }
            let mut cv = c.canvas;
            match damage {
                Some(damage) => {
                    shift_rows(&mut cv, dy);
                    // Damage (CSS px relative to the old origin) → device px now.
                    let mut regions: Vec<Rect> = damage.iter().map(|r| Rect::new(r.x * s, (r.y + old_damage_origin.1 - origin.1) * s, r.w * s, r.h * s)).collect();
                    if dy > 0 {
                        regions.push(Rect::new(0.0, (h as i64 - dy) as f32, w as f32, dy as f32));
                    } else if dy < 0 {
                        regions.push(Rect::new(0.0, 0.0, w as f32, (-dy) as f32));
                    }
                    let full = Rect::new(0.0, 0.0, w as f32, h as f32);
                    let regions: Vec<Rect> = rabbithole_engine::layout::merge_damage(regions)
                        .into_iter()
                        .map(|r| r.intersect(&full))
                        .filter(|r| !r.is_empty())
                        .map(|r| Rect::new(r.x.floor(), r.y.floor(), r.right().ceil() - r.x.floor(), r.bottom().ceil() - r.y.floor()))
                        .collect();
                    let area: f32 = regions.iter().map(|r| r.w * r.h).sum();
                    if area <= 0.6 * w as f32 * h as f32 {
                        for r in &regions {
                            cv.push_clip(*r);
                            cv.fill_rect(*r, Color::WHITE);
                            if background.a > 0 {
                                cv.fill_rect(*r, background);
                            }
                            cv.pop_clip();
                            cv.push_transform([s, 0.0, 0.0, s, 0.0, 0.0]);
                            let css = Rect::new(r.x / s, r.y / s, r.w / s, r.h / s);
                            paint_items_region(&page.display_list.items[..base_end], &mut cv, &page.fonts, origin.0, origin.1, css, fixed_origin);
                            cv.pop_transform();
                        }
                        scrollstats::count(Stat::Partial);
                        self.paint_stats.partial += 1;
                        self.paint_stats.partial_area += area as u64;
                        PARTIAL_PAINTS.fetch_add(1, Ordering::Relaxed);
                        update = Some((dy, regions));
                        partial = Some(cv);
                    } else {
                        spare = Some(cv);
                    }
                }
                None => {
                    if cv.width == w && cv.height == h {
                        spare = Some(cv);
                    }
                }
            }
        }
        let partial_paint = partial.is_some();
        let mut cv = match partial {
            Some(c) => c,
            None => {
                let mut cv = spare.unwrap_or_else(|| Canvas::new(w, h));
                cv.clear(Color::WHITE);
                if background.a > 0 {
                    cv.fill_rect(Rect::new(0.0, 0.0, w as f32, h as f32), background);
                }
                // Fixed content (interleaved in stacking order) is painted
                // where the viewport is inside the overscanned canvas.
                cv.push_transform([s, 0.0, 0.0, s, 0.0, 0.0]);
                paint_items(&page.display_list.items[..base_end], &mut cv, &page.fonts, origin.0, origin.1, raster_view, fixed_origin);
                cv.pop_transform();
                scrollstats::count(Stat::Full);
                self.paint_stats.full += 1;
                cv
            }
        };
        scrollstats::end(Stat::BaseUs, base_t);
        let copy_t = scrollstats::start();
        // With layers, UI highlights are layers too and the frame's pixels
        // are a plain copy of the page canvas; otherwise they are painted
        // over a copy.
        let (mut frame_canvas, frame_pixels) = match &plan {
            Some(_) => (Canvas::new(1, 1), Some(Pixels::from_slice(w, h, &cv.data))),
            // One pass over the page canvas (no fill before the copy).
            None => (Canvas::from_pixels(w, h, cv.data.clone()), None),
        };
        // Layers anchored to the document can follow the canvas too.
        let layer_update = update.as_ref().filter(|_| {
            let (Some(plan), Some(old)) = (&plan, old_origin) else { return false };
            self.layer_cache.iter().all(|c| matches!(c.kind, LayerKind::Fixed | LayerKind::Scroll | LayerKind::Sticky(_)) && c.key.0 == w && c.key.2 == s
                && (c.motion == LayerMotion::Fixed || c.key.4 == old))
                && self.layer_cache.iter().map(|c| c.kind).eq(plan.layers.iter().map(|l| l.0).filter(|k| !matches!(k, LayerKind::FixedBackdrop | LayerKind::StickyBackdrop(_))))
        });
        scrollstats::end(Stat::CopyUs, copy_t);
        if scrollstats::on() {
            scrollstats::trace(&format!("layer_update={} base_update={} cache_kinds_ok={}", layer_update.is_some(), update.is_some(), self.layer_cache.len()));
        }
        let layers_t = scrollstats::start();
        let mut layers = Vec::new();
        let mut cache = Vec::new();
        if let Some(plan) = &plan {
            let fonts = page.fonts.selection_generation();
            let viewport = (page.viewport.width, page.viewport.height);
            for (kind, range) in &plan.layers {
                let items = &page.display_list.items[range.clone()];
                let kind = *kind;
                if kind == LayerKind::FixedBackdrop {
                    // Depends on the pixels below: painted every frame.
                    let t = Instant::now();
                    let below = viewport_below(&cv, background, origin, (sx, sy), s, self.view.height, &layers);
                    let layer = PageLayer::fixed_backdrop(items, w, self.view.height, s, &page.fonts, &below);
                    debug_time("fixed backdrop layer", t);
                    if !layer.is_empty() { layers.push(Arc::new(layer)); }
                    continue;
                }
                if let LayerKind::StickyBackdrop(n) = kind {
                    // Depends on the pixels below: painted every frame.
                    let t = Instant::now();
                    let below = canvas_below(&cv, fixed_origin, s, (sx, sy), &layers);
                    let motion = LayerMotion::Sticky { patch: page.display_list.sticky[n], viewport, at: page.page_scroll };
                    let layer = PageLayer::scrolling_backdrop(items, w, h, s, &page.fonts, origin, fixed_origin, motion, &below);
                    debug_time("sticky backdrop layer", t);
                    if !layer.is_empty() { layers.push(Arc::new(layer)); }
                    continue;
                }
                let (motion, key) = match kind {
                    LayerKind::Fixed | LayerKind::FixedBackdrop => (LayerMotion::Fixed, (w, self.view.height, s, fonts, (0.0, 0.0), (0.0, 0.0))),
                    LayerKind::Scroll => (LayerMotion::Scroll, (w, h, s, fonts, origin, fixed_origin)),
                    LayerKind::Sticky(n) | LayerKind::StickyBackdrop(n) => (LayerMotion::Sticky { patch: page.display_list.sticky[n], viewport, at: page.page_scroll }, (w, h, s, fonts, origin, fixed_origin)),
                };
                // Consume each budgeted fixed run exactly once, including
                // cache hits. Never re-rasterize a checked run unbounded.
                #[cfg(target_os = "android")]
                let prepared = if kind == LayerKind::Fixed { staged.pop() } else { None };
                #[cfg(not(target_os = "android"))]
                let prepared = None;
                let reuse = prepared.or_else(|| self.layer_cache.iter()
                    .find(|c| c.motion == motion && c.key == key && DisplayList::same_fixed_items(&c.items, items))
                    .map(|c| c.layer.clone()));
                let moved = || -> Option<Arc<PageLayer>> {
                    // The same run of the previous frame, shifted with the canvas.
                    let (dy, regions) = layer_update?;
                    if kind != LayerKind::Scroll { return None; }
                    // (The kinds match one by one, and `cache` holds the layers so far.)
                    let old = self.layer_cache.get(cache.len())?;
                    if old.key.1 != h || old.key.3 != fonts { return None; }
                    let mut rows: Vec<(u32, u32)> = regions.iter().map(|r| (r.y.max(0.0) as u32, (r.bottom().ceil().max(0.0) as u32).min(h))).filter(|r| r.0 < r.1).collect();
                    rows.sort_unstable();
                    let mut merged: Vec<(u32, u32)> = Vec::new();
                    for r in rows {
                        match merged.last_mut() {
                            Some(m) if r.0 <= m.1 => m.1 = m.1.max(r.1),
                            _ => merged.push(r),
                        }
                    }
                    Some(Arc::new(old.layer.shifted(w, h, *dy, &merged, |canvas, a, b| {
                        // Rows `a..b` of the canvas, painted at the top of the strip.
                        canvas.push_transform([s, 0.0, 0.0, s, 0.0, -(a as f32)]);
                        let view = Rect::new(0.0, a as f32 / s - 2.0, w as f32 / s, (b - a) as f32 / s + 4.0);
                        paint_items(items, canvas, &page.fonts, origin.0, origin.1, view, fixed_origin);
                        canvas.pop_transform();
                    })))
                };
                // The same sticky run, only moved with the page: the old
                // raster at its new place when that gives the same pixels.
                let sticky_moved = || -> Option<Arc<PageLayer>> {
                    let LayerKind::Sticky(n) = kind else { return None };
                    if nested_sticky || page.display_list.sticky.get(n)?.item != range.start { return None; }
                    let old = self.layer_cache.iter().find(|c| c.kind == kind && c.key.0 == w && c.key.2 == s && c.key.3 == fonts)?;
                    let same = items.len() == old.items.len() && !items.is_empty()
                        && matches!(items[0], DisplayItem::PushTransform(_)) && matches!(old.items[0], DisplayItem::PushTransform(_))
                        && DisplayList::same_fixed_items(&old.items[1..], &items[1..]);
                    if !same { return None; }
                    old.layer.sticky_moved(&old.items, old.key.4, old.key.1, origin, h, motion, s).map(Arc::new)
                };
                let trace_t = scrollstats::start();
                if trace_t.is_some() { rabbithole_engine::layout::paint::start_item_profile(); }
                let mut how = "reuse";
                let reuse = reuse.or_else(|| { let moved = sticky_moved(); if moved.is_some() { how = "sticky-moved"; } moved });
                let layer = match reuse {
                    Some(layer) => layer,
                    None if motion == LayerMotion::Fixed => { how = "fixed"; Arc::new(PageLayer::fixed(items, w, self.view.height, s, &page.fonts)) }
                    None => match moved() {
                        Some(layer) => { how = "moved"; layer }
                        None => { how = "raster"; Arc::new(PageLayer::scrolling(items, w, h, s, &page.fonts, origin, fixed_origin, motion)) }
                    },
                };
                if let Some(t) = trace_t {
                    trace_layer(kind, how, items.len(), t.elapsed(), rabbithole_engine::layout::paint::take_item_profile());
                }
                if !layer.is_empty() { layers.push(layer.clone()); }
                cache.push(CachedLayer { kind, motion, key, items: items.to_vec(), layer });
            }
        }
        self.layer_cache = cache;
        scrollstats::end(Stat::LayersUs, layers_t);
        let tail_t = scrollstats::start();
        let raster_end = video_paint.map(|_| Instant::now());
        self.engine.mark_painted(page, damage_origin);
        page.incr.video_frame_pending = false;
        // UI highlights and carets go above the page's own layers.
        if plan.is_none() {
            self.paint_overlays(&mut frame_canvas, Overlays::All, origin, (origin.0 - sx, origin.1 - sy));
        } else {
            // Rings of fixed elements stay with them; the rest scrolls.
            for (part, height, motion) in [(Overlays::Scrolling, h, LayerMotion::Scroll), (Overlays::Fixed, self.view.height, LayerMotion::Fixed)] {
                let Some((top, bottom)) = self.overlay_rows(part, origin, (0.0, 0.0), height) else { continue };
                let dy = top as f32 / s;
                let overlays = PageLayer::from_rows(w, top, bottom - top, motion, |c| self.paint_overlays(c, part, (origin.0, origin.1 + dy), (0.0, dy)));
                if !overlays.is_empty() { layers.push(Arc::new(overlays)); }
            }
        }
        // Content above sticky boxes moves with the canvas. Where no
        // fixed or sticky layer below it can ever draw, it joins the
        // frame's pixels: the same picture at every scroll, with fewer
        // layer pixels to send and to composite on each UI frame.
        #[cfg(target_os = "android")]
        let no_layers = layers.is_empty();
        #[cfg(target_os = "android")]
        let mut merged = false;
        #[cfg(target_os = "android")]
        let frame_pixels = match frame_pixels {
            Some(Pixels { width, height, data: super::frame::PixelData::Owned(data) }) if layers.iter().any(|l| l.motion == LayerMotion::Scroll) => {
                merged = true;
                let t = scrollstats::start();
                let before: usize = layers.iter().map(|l| l.approx_bytes()).sum();
                let mut canvas = Canvas::from_pixels(width, height, data);
                layers = merge_scroll_layers(&mut canvas, std::mem::take(&mut layers), s, nested_sticky);
                if let Some(t) = t {
                    let after: usize = layers.iter().map(|l| l.approx_bytes()).sum();
                    let kept: Vec<String> = layers.iter().map(|l| format!("{}:{}", match l.motion { LayerMotion::Fixed => "F", LayerMotion::Scroll => "S", LayerMotion::Sticky { .. } => "K" }, l.approx_bytes() >> 10)).collect();
                    scrollstats::trace(&format!("merge layers={} kib={}->{} kept={} nested={nested_sticky} ms={:.1}", layers.len(), before >> 10, after >> 10, kept.join(","), t.elapsed().as_secs_f64() * 1000.0));
                }
                Some(Pixels::from_canvas(&mut canvas))
            }
            other => other,
        };
        // Several smaller layers can also exceed a mobile frame budget.
        // Flatten them at the painted scroll offset before encoding. Leave
        // the base cache clean and force repaint when the viewport moves.
        // Narrower bands may still fit.
        #[cfg(target_os = "android")]
        if crate::lab::isolated() && !mobile_layers_fit(&layers) {
            layers = layers.iter().map(|l| Arc::new(l.cropped())).collect();
        }
        #[cfg(target_os = "android")]
        let flattened = crate::lab::isolated() && !mobile_layers_fit(&layers);
        #[cfg(target_os = "android")]
        if scrollstats::on() && flattened {
            scrollstats::trace(&format!("flatten kib={}", layers.iter().map(|l| l.approx_bytes()).sum::<usize>() >> 10));
        }
        #[cfg(target_os = "android")]
        let (frame_pixels, scroll_dependent) = if flattened {
            // Over the merged rows when there are any.
            let mut canvas = match frame_pixels {
                Some(Pixels { width, height, data: super::frame::PixelData::Owned(data) }) if merged => {
                    let mut canvas = Canvas::from_pixels(width, height, data);
                    paint_layers_at_scroll(&mut canvas, fixed_origin, s, (sx, sy), &layers);
                    canvas
                }
                _ => canvas_below(&cv, fixed_origin, s, (sx, sy), &layers),
            };
            layers.clear();
            // The flattened raster supersedes the layers in this frame.
            // The cached rasters still let the next paint move or reuse
            // them instead of painting every layer again, within a bound
            // on what this process keeps between paints.
            if self.layer_cache.iter().map(|c| c.layer.approx_bytes()).sum::<usize>() > FLATTENED_CACHE_BYTES {
                self.layer_cache.clear();
            }
            (Some(Pixels::from_canvas(&mut canvas)), true)
        } else {
            (frame_pixels, scroll_dependent)
        };
        // Merged rows move with the canvas exactly as their layers did:
        // only a flattened frame (or one without layers) is held.
        #[cfg(target_os = "android")]
        let hold_scroll = crate::lab::isolated() && has_page_fixed && (no_layers || flattened) && scroll_dependent;
        self.cache = Some(PaintCache { fixed_split, fixed_scroll, canvas: std::mem::replace(&mut cv, Canvas::new(1, 1)), origin, scale: s });

        let page = self.page.as_mut().expect("page");
        let mut containers = Vec::new();
        collect_scroll_containers(&page.layout.root, false, &mut containers);
        collect_frame_containers(page, (0.0, 0.0), None, &mut containers);
        let covered = Rect::new(origin.0, origin.1, w as f32 / s, h as f32 / s);
        self.frame_seq += 1;
        let viewport = Rect::new(sx, sy, vp.width, vp.height);
        // The inspector, find bar and text edits are painted over the page
        // and would be covered by a video layer. A focus ring only matters
        // when it overlaps a video (a tapped control often keeps focus).
        let video: Vec<VideoLayer> = if self.inspect.is_none() && self.edit.is_none() && self.find.query.is_empty() {
            let ring = Self::ring_node(self.focus, self.edit.as_ref().map(|e| e.node), page).and_then(|n| page.rect_of(n)).map(|r| Rect::new(r.x - 4.0, r.y - 4.0, r.w + 8.0, r.h + 8.0));
            let planes = page.video_planes_in_raster(viewport, s, origin.1);
            // A fixed element reports page coordinates of the scrolled view.
            let covered_by_ring = ring.is_some_and(|r| planes.iter().any(|(p, _, _)|
                !r.intersect(&p.clip).is_empty() || !r.translate(sx, sy).intersect(&p.clip).is_empty()));
            if covered_by_ring {
                rabbithole_engine::script::perf::note_layer_reject("focus-ring-over-video");
                page.clear_video_layers();
                Vec::new()
            } else {
                planes.into_iter().map(|(plane, reader, size)| {
                    let sink = self.sink.clone();
                    let (tab, epoch) = (self.tab_id, self.epoch);
                    VideoLayer::new(plane, reader, size, move || sink(tab, epoch, FromContent::VideoReady))
                }).collect()
            }
        } else {
            rabbithole_engine::script::perf::note_layer_reject("inspector-edit-or-find-bar");
            page.clear_video_layers();
            Vec::new()
        };
        scrollstats::end(Stat::TailUs, tail_t);
        let pixels_t = scrollstats::start();
        let canvas = Arc::new(frame_pixels.unwrap_or_else(|| Pixels::from_canvas(&mut frame_canvas)));
        scrollstats::end(Stat::CopyUs, pixels_t);
        let tail2_t = scrollstats::start();
        let frame = Frame {
            #[cfg(target_os = "android")]
            hold_scroll,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            remote_revision: self.remote.revision,
            layers,
            raster_timing: page.raster_video_timing(viewport),
            video,
            seq: self.frame_seq,
            canvas,
            origin,
            scale: s,
            scroll: (sx, sy),
            content: (page.content_width(), page.content_height()),
            background: if page.background.a > 0 { page.background } else { Color::WHITE },
            scroll_containers: Arc::new(containers),
        };
        self.paint_stats.nanos += paint_start.elapsed().as_nanos() as u64;
        #[cfg(test)]
        {
            let mut all = TEST_PAINT_STATS.lock().unwrap();
            all.retain(|e| e.0 != self.tab_id);
            all.push((self.tab_id, self.paint_stats));
        }
        self.painted = Some(Painted { covered, scroll: (sx, sy), scale: s, scroll_dependent });
        scrollstats::end(Stat::TailUs, tail2_t);
        self.send(FromContent::Frame(frame));
        scrollstats::content_report();
        #[cfg(target_os = "android")]
        if let Some(at) = self.commit_at.take() {
            crate::gui::memlog::log_line(&format!("first_paint commit_to_frame={:?}", at.elapsed()));
        }
        if let (Some(start), Some(present), Some(raster)) = (video_paint, present_end, raster_end) {
            let end = Instant::now();
            self.page.as_mut().unwrap().finish_video_paint(video_paint);
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            eprintln!("rh_video gui partial={partial_paint} fixed={fixed} present_ms={:.3} raster_ms={:.3} deliver_ms={:.3}",
                      ms(present - start), ms(raster - present), ms(end - raster));
        }
    }

    /// Where the rectangle of an overlay for `node` goes: relative to
    /// `origin` (document) or to `fixed_at` (viewport, for fixed
    /// elements), or nowhere for the other `part`.
    fn overlay_origin(&self, page: &Page, node: Option<NodeId>, part: Overlays, origin: (f32, f32), fixed_at: (f32, f32)) -> Option<(f32, f32)> {
        let fixed = node.is_some_and(|n| in_fixed(page, n));
        match part {
            Overlays::All => Some(if fixed { fixed_at } else { origin }),
            Overlays::Scrolling => (!fixed).then_some(origin),
            Overlays::Fixed => fixed.then_some(fixed_at),
        }
    }

    /// The canvas rows (device px) [`Worker::paint_overlays`] can draw on.
    fn overlay_rows(&self, part: Overlays, origin: (f32, f32), fixed_at: (f32, f32), h: u32) -> Option<(u32, u32)> {
        let page = self.page.as_ref()?;
        let s = self.view.scale;
        let mut rects: Vec<Rect> = Vec::new();
        let mut add = |node: Option<NodeId>, r: Option<Rect>| {
            if let (Some(r), Some(o)) = (r, self.overlay_origin(page, node, part, origin, fixed_at)) {
                rects.push(r.translate(-o.0, -o.1));
            }
        };
        add(self.inspect, self.inspect.and_then(|n| page.rect_of(n)));
        add(self.edit.as_ref().map(|e| e.node), self.edit.as_ref().and_then(|e| page.rect_of(e.node)));
        let ring = Self::ring_node(self.focus, self.edit.as_ref().map(|e| e.node), page);
        add(ring, ring.and_then(|n| page.rect_of(n)));
        if !self.find.query.is_empty() {
            for r in &self.find.matches { add(None, Some(*r)); }
        }
        let b = rects.into_iter().reduce(|a, b| a.union(&b))?;
        // The focus ring is stroked outside the element.
        let y0 = (b.y * s - 8.0).floor().clamp(0.0, h as f32) as u32;
        let y1 = (b.bottom() * s + 8.0).ceil().clamp(0.0, h as f32) as u32;
        (y1 > y0).then_some((y0, y1))
    }

    /// The element the UI draws a focus ring around: the focused element
    /// when it matches `:focus-visible` (keyboard focus, text entry; not a
    /// tap on a button), except a text control being edited (it has its own
    /// frame) and a frame owner, whose document draws any ring it needs.
    /// Painting and the video-layer check both use this.
    fn ring_node(focus: Option<NodeId>, edit: Option<NodeId>, page: &Page) -> Option<NodeId> {
        let n = focus?;
        if edit == Some(n) || Engine::is_frame_owner(page, n) {
            return None;
        }
        let visible = if page.state.focused == Some(n) { page.state.focus_visible } else { page.focus_should_be_visible(n) };
        // A page that turned its focus outline off (`outline: none`, as
        // players do for the element they focus with a script) shows none.
        let outlined = page.styles.get(n).is_none_or(|s| s.outline_auto || s.outline_style != rabbithole_engine::style::computed::BorderStyle::None);
        (visible && outlined).then_some(n)
    }

    /// Selection, find highlights, focus ring and caret.
    fn paint_overlays(&self, canvas: &mut Canvas, part: Overlays, origin: (f32, f32), fixed_at: (f32, f32)) {
        let Some(page) = self.page.as_ref() else { return };
        let s = self.view.scale;
        let place = |node: Option<NodeId>, r: Rect| {
            self.overlay_origin(page, node, part, origin, fixed_at).map(|o| Rect::new((r.x - o.0) * s, (r.y - o.1) * s, r.w * s, r.h * s))
        };
        if let Some(r) = self.inspect.and_then(|n| page.rect_of(n).and_then(|r| place(Some(n), r))) {
            canvas.fill_rect(r, rabbithole_engine::gfx::Color::rgba(0x6f, 0xa8, 0xdc, 110));
            canvas.stroke_rect(r, [1.0; 4], [rabbithole_engine::gfx::Color::rgb(0x1a, 0x73, 0xe8); 4], [0; 4], 0.0);
        }
        // The selection inside the text control being edited (document
        // selections are painted with the page).
        if let Some((edit, (a, b))) = self.edit.as_ref().and_then(|e| e.buf.selection().map(|r| (e, r))) {
            if let Some(screen) = page.rect_of(edit.node).and_then(|r| place(Some(edit.node), r)) {
                let x0 = page.caret_x(&page.fonts, edit.node, a).unwrap_or(0.0);
                let x1 = page.caret_x(&page.fonts, edit.node, b).unwrap_or(x0);
                let pad = (3.0 * s).min(screen.h / 4.0);
                canvas.fill_rect(Rect::new(screen.x + x0 * s, screen.y + pad, ((x1 - x0) * s).max(1.0), (screen.h - 2.0 * pad).max(2.0)), SELECTION);
            }
        }
        if !self.find.query.is_empty() {
            for (i, r) in self.find.matches.iter().enumerate() {
                if let Some(r) = place(None, *r) {
                    canvas.fill_rect(r, if i == self.find.current { FIND_CURRENT } else { FIND_MATCH });
                }
            }
        }
        if let Some(n) = Self::ring_node(self.focus, self.edit.as_ref().map(|e| e.node), page) {
            if let Some(r) = page.rect_of(n).and_then(|r| place(Some(n), r)) {
                canvas.stroke_rect(Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0), [2.0; 4], [ACCENT; 4], [0; 4], 3.0);
            }
        }
        if let Some(edit) = &self.edit {
            if let Some(screen) = page.rect_of(edit.node).and_then(|r| place(Some(edit.node), r)) {
                let rel = page.caret_x(&page.fonts, edit.node, edit.buf.caret).unwrap_or(4.0);
                let cx = screen.x + rel * s;
                let pad = (3.0 * s).min(screen.h / 4.0);
                canvas.stroke_rect(screen, [1.5; 4], [ACCENT; 4], [0; 4], 2.0);
                canvas.fill_rect(Rect::new(cx, screen.y + pad, (1.0 * s).max(1.0), (screen.h - 2.0 * pad).max(2.0)), TEXT);
            }
        }
    }

    // -------------------------------------------------------------- events

    /// Dispatch an event to a node and apply the outcome. Returns
    /// (default prevented, navigated).
    fn dispatch_to(&mut self, node: NodeId, event_type: &str, init: EventInit) -> (bool, bool) {
        let Some(page) = self.page.as_mut() else { return (false, false) };
        if !page.has_scripts() {
            return (false, false);
        }
        let out = self.engine.dispatch_event(page, node, event_type, init);
        let r = (out.default_prevented, out.navigation.is_some());
        self.apply_outcome(out);
        r
    }

    fn dispatch_window(&mut self, event_type: &str) {
        let Some(page) = self.page.as_mut() else { return };
        if !page.has_scripts() {
            return;
        }
        let out = self.engine.dispatch_window_event(page, event_type);
        self.apply_outcome(out);
    }

    fn page_op<R>(&mut self, f: impl FnOnce(&Engine, &mut Page) -> (R, ScriptOutcome)) -> Option<R> {
        let page = self.page.as_mut()?;
        let (r, out) = f(&self.engine, page);
        self.apply_outcome(out);
        Some(r)
    }

    fn after_script_activity(&mut self) {
        let Some(page) = self.page.as_mut() else { return };
        let out = self.engine.tick(page);
        self.apply_outcome(out);
    }

    /// Apply what scripts asked for: repaint, navigation, new tabs,
    /// dialogs, scrolling.
    fn apply_outcome(&mut self, out: ScriptOutcome) {
        self.adopt_anchor_scroll();
        if out.relayout {
            self.dirty = true;
            if let Some(page) = self.page.as_mut() {
                let (x, y) = self.scroll;
                self.engine.set_page_scroll(page, x, y);
            }
            let (x, y) = self.scroll;
            let (mx, my) = self.max_scroll();
            if x > mx || y > my {
                self.set_scroll(x.min(mx), y.min(my));
            }
            if !self.find.query.is_empty() {
                self.refresh_find(false);
            }
            self.update_title();
        }
        for u in out.new_windows {
            self.send(FromContent::OpenTab(u));
        }
        for d in out.dialogs {
            let note = match d.kind {
                "confirm" => format!("confirm: {}  (answered OK)", d.message),
                "prompt" => format!("prompt: {}  (cancelled)", d.message),
                _ => format!("alert: {}", d.message),
            };
            self.send(FromContent::Dialog(note));
        }
        if let Some((x, y)) = out.scroll_to {
            // Script scrolls: the engine queues their `scroll` event itself.
            let pending = self.scroll_event_pending;
            self.set_scroll(x, y);
            self.scroll_event_pending = pending;
        }
        if let Some(nav) = out.navigation {
            // A fragment of the current document stays in it (HTML
            // "navigate to a fragment"): no reload.
            // The same URL again is a reload (`location.reload()`).
            if self.navigate_to_fragment(&nav.request, !nav.replace, false) {
                return;
            }
            self.end_edit();
            self.send(FromContent::Navigate { request: nav.request, push_history: !nav.replace });
            return;
        }
        self.sync_script_focus();
        self.sync_edit_from_page();
    }

    // ------------------------------------------------------------- pointer

    fn pointer_move(&mut self, x: f32, y: f32, mods: Modifiers) {
        let scale = self.view.scale;
        let doc = (x + self.scroll.0, y + self.scroll.1);
        if let Some(p) = self.press.as_mut() {
            if p.button == 0 {
                let dist = ((x - p.start.0).powi(2) + (y - p.start.1).powi(2)).sqrt() * scale;
                if dist > DRAG_THRESHOLD {
                    p.dragged = true;
                }
                if let Some(c) = p.control.filter(|_| p.dragged) {
                    // Selecting inside the text control being edited.
                    if self.edit.as_ref().is_some_and(|e| e.node == c) {
                        self.place_caret_from_click(c, doc, true);
                    }
                    self.page_op(|engine, page| ((), engine.pointer_move(page, x, y, mods)));
                    return;
                }
            }
        }
        // Hover state + pointer/mouse events from the same hit test as clicks.
        self.page_op(|engine, page| ((), engine.pointer_move(page, x, y, mods)));
        let Some(page) = self.page.as_ref() else { return };
        // Cursor and link from the innermost document under the pointer
        // (iframes included).
        let rabbithole_engine::frames::HoverInfo { cursor, link } = page.hover_info(x, y);
        if (cursor, &link) != (self.sent_hover.0, &self.sent_hover.1) {
            self.sent_hover = (cursor, link.clone());
            self.send(FromContent::Hover { cursor, link });
        }
    }

    /// The pointer left the page: clear `:hover` and the cursor/link info.
    fn pointer_leave(&mut self, mods: Modifiers) {
        self.page_op(|engine, page| ((), engine.pointer_leave(page, mods)));
        if self.sent_hover != ("default", None) {
            self.sent_hover = ("default", None);
            self.send(FromContent::Hover { cursor: "default", link: None });
        }
    }

    // ----------------------------------------------------------- selection

    /// Whether the document has a non-collapsed selection.
    fn has_selection(&self) -> bool {
        self.page.as_ref().and_then(|p| p.doc.selection()).is_some_and(|s| !s.is_collapsed())
    }

    /// The selected text (for copying).
    fn selection_text(&self) -> Option<String> {
        if !self.has_selection() {
            return None;
        }
        let page = self.page.as_ref()?;
        let text = page.selection_text(&page.fonts);
        (!text.is_empty()).then_some(text)
    }

    /// Change the document selection; when it changed, repaint and fire
    /// `selectionchange`.
    fn change_selection(&mut self, f: impl FnOnce(&mut Page)) {
        let Some(page) = self.page.as_mut() else { return };
        let before = (page.doc.selection(), page.doc.selection_generation());
        f(page);
        if (page.doc.selection(), page.doc.selection_generation()) == before {
            return;
        }
        if self.engine.sync_selection(page) {
            self.dirty = true;
        }
        self.dispatch_to(Document::ROOT, "selectionchange", plain_init(false));
    }

    fn pointer_down(&mut self, x: f32, y: f32, button: u8, mods: Modifiers, click_count: u8) {
        let Some(page) = self.page.as_ref() else { return };
        let doc = (x + self.scroll.0, y + self.scroll.1);
        // Leaving a text control being edited: commit it (change + blur)
        // before the press moves focus elsewhere.
        let pre_control = page.node_at_viewport(x, y).and_then(|n| page.control_of(n));
        let editing = self.edit.as_ref().map(|e| e.node);
        if editing.is_some() && editing != pre_control {
            self.end_edit();
        }
        let down = self
            .page_op(|engine, page| {
                let mut d = engine.pointer_down_counted(page, x, y, button, mods, click_count);
                let out = std::mem::take(&mut d.outcome);
                (d, out)
            })
            .unwrap_or_default();
        let node = down.target;
        let link = node.and_then(|n| self.page.as_ref().and_then(|p| p.link_of(n)));

        if button == 2 {
            if down.context_menu_prevented {
                // With no native menu taking over, deliver the release too.
                self.press = Some(Press { button, start: (x, y), control: None, dragged: false, click_count });
            } else {
                if let Some(page) = self.page.as_mut() {
                    page.pointer.down = None;
                }
                let image = node.and_then(|n| self.page.as_ref().and_then(|p| image_of(p, n)));
                let has_selection = self.has_selection();
                self.send(FromContent::ContextMenu { link, image, has_selection });
            }
            return;
        }
        if button == 1 {
            // auxclick (and opening the link in a new tab) on release.
            self.press = Some(Press { button, start: (x, y), control: None, dragged: false, click_count });
            return;
        }
        if button != 0 {
            return;
        }
        // Form controls react on press (editing, dropdowns); activation
        // (checkbox toggles, submit, reset) happens with the click.
        let control = node.and_then(|n| self.page.as_ref().and_then(|p| p.control_of(n)));
        if let Some(c) = control {
            let kind = self.page.as_ref().map(|p| p.control_kind(c)).unwrap_or(ControlKind::Other);
            match kind {
                ControlKind::Text | ControlKind::Password | ControlKind::TextArea | ControlKind::Other => {
                    if !down.prevented {
                        let editing_already = self.edit.as_ref().is_some_and(|e| e.node == c);
                        self.begin_edit(c);
                        self.place_caret_from_click(c, doc, mods.shift && editing_already);
                        if let Some(edit) = self.edit.as_mut() {
                            if click_count >= 3 {
                                edit.buf.select_all();
                            } else if click_count == 2 {
                                // The word around the caret.
                                edit.buf.move_left(false, true);
                                edit.buf.move_right(true, true);
                            }
                        }
                        if click_count >= 2 {
                            self.publish_edit_selection();
                        }
                    }
                    let control = (!down.prevented && click_count < 2).then_some(c);
                    self.press = Some(Press { button, start: (x, y), control, dragged: false, click_count });
                    return;
                }
                ControlKind::Select => {
                    self.end_edit();
                    if !down.prevented {
                        self.open_select_dropdown(c);
                    }
                    self.press = Some(Press { button, start: (x, y), control: None, dragged: false, click_count });
                    return;
                }
                ControlKind::File => self.send(FromContent::Status("File uploads are not supported yet".into())),
                _ => {}
            }
        }
        self.end_edit();
        if self.focus.take().is_some() {
            self.dirty = true;
        }
        self.press = Some(Press { button, start: (x, y), control: None, dragged: false, click_count });
    }

    fn pointer_up(&mut self, x: f32, y: f32, button: u8, mods: Modifiers, inside: bool) {
        let Some(p) = self.press.take() else { return };
        if p.button != button {
            return;
        }
        // A drag-selection release still gets pointerup/mouseup, no click.
        if p.dragged {
            if let Some(page) = self.page.as_mut() {
                page.pointer.down = None;
            }
        }
        if !inside {
            if let Some(page) = self.page.as_mut() {
                page.pointer.down = None;
                page.state.active = None;
            }
            return;
        }
        let Some(up) = self.page_op(|engine, page| {
            let mut u = engine.pointer_up_counted(page, x, y, button, mods, p.click_count);
            let out = std::mem::take(&mut u.outcome);
            (u, out)
        }) else {
            return;
        };
        match up.action {
            ClickAction::Navigate { url, new_tab } => self.follow_link(url, new_tab),
            ClickAction::Submit { form, submitter } => self.submit_form(submitter.unwrap_or(form), submitter),
            ClickAction::FocusControl(c) => match self.page.as_ref().map(|p| p.control_kind(c)) {
                Some(ControlKind::Select) => self.open_select_dropdown(c),
                Some(ControlKind::Text | ControlKind::Password | ControlKind::TextArea | ControlKind::Other) => self.begin_edit(c),
                _ => {}
            },
            ClickAction::Changed => self.dirty = true,
            ClickAction::None => {}
        }
    }

    fn follow_link(&mut self, link: Url, new_tab: bool) {
        if new_tab {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            if self.config.embedding.is_some() { return; }
            self.send(FromContent::OpenTab(link));
            return;
        }
        let Some(page) = self.page.as_ref() else { return };
        let request = Request::get(link).with_referer(page.url.clone()).with_referrer_policy(page.referrer_policy);
        if self.navigate_to_fragment(&request, true, true) {
            return;
        }
        self.send(FromContent::Navigate { request, push_history: true });
    }

    /// Navigate the current document to a fragment of itself when
    /// `request` is one (a GET of the document's current URL with a
    /// fragment): scroll, `hashchange`, and the new URL for the UI.
    /// Returns false for any other navigation, and for the current URL
    /// itself unless `same_url` (a link to the fragment already shown).
    fn navigate_to_fragment(&mut self, request: &Request, push_history: bool, same_url: bool) -> bool {
        let Some(page) = self.page.as_mut() else { return false };
        let url = request.url.clone();
        let current = page.location_url();
        if request.method != "GET" || request.body.is_some() || url.fragment.is_none() || url.without_fragment() != current.without_fragment() || (!same_url && url == current) {
            return false;
        }
        // Navigating to the URL already shown replaces its entry.
        let push = push_history && url != current;
        let Some(out) = self.engine.navigate_fragment(page, url.clone(), push, false) else { return false };
        self.dirty = true;
        if let Some(f) = &url.fragment {
            self.scroll_to_fragment(f);
        }
        self.send(FromContent::UrlChanged { url, push_history: push });
        self.apply_outcome(out);
        true
    }

    /// Back/forward between entries of the current document.
    fn traverse_same_document(&mut self, url: Url) {
        let Some(page) = self.page.as_mut() else { return };
        match self.engine.navigate_fragment(page, url.clone(), false, true) {
            Some(out) => {
                self.dirty = true;
                if let Some(f) = &url.fragment {
                    self.scroll_to_fragment(f);
                }
                self.apply_outcome(out);
            }
            // Not this document after all: load the entry.
            None => self.send(FromContent::Navigate { request: Request::get(url), push_history: false }),
        }
    }

    /// Tell the UI where the page's scripts moved the document
    /// (`pushState`, fragment navigations) and which history traversals
    /// they asked for.
    fn send_session_changes(&mut self) {
        let Some(page) = self.page.as_mut() else { return };
        for change in page.take_session_changes() {
            match change {
                rabbithole_engine::script::SessionChange::Url { url, replace } => {
                    if let Some(url) = Url::parse(&url) {
                        self.send(FromContent::UrlChanged { url, push_history: !replace });
                    }
                }
                rabbithole_engine::script::SessionChange::Go(delta) => self.send(FromContent::HistoryGo(delta)),
                rabbithole_engine::script::SessionChange::Traversed { delta, url } => {
                    if let Some(url) = Url::parse(&url) {
                        self.send(FromContent::HistoryTraversed { delta, url });
                    }
                }
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn embedded_control(&self) -> Option<(NodeId, Rect)> {
        self.config.embedding.as_ref()?;
        let page = self.page.as_ref()?;
        let node = self.edit.as_ref().map(|edit| edit.node).or(self.focus)?;
        let rect = page.layout_rect_of(node)?;
        if page.doc.form_control_disabled(node) || page.doc.is_inert(node) { return None; }
        let view = self.view.viewport;
        let visible = rect.intersect(&Rect::new(self.scroll.0, self.scroll.1, view.width, view.height));
        if visible.is_empty() { return None; }
        let x = visible.x + visible.w * 0.5 - self.scroll.0;
        let y = visible.y + visible.h * 0.5 - self.scroll.1;
        let hit = page.node_at_viewport(x, y)?;
        (page.control_of(hit) == Some(node)).then_some((node, rect))
    }

    fn open_select_dropdown(&mut self, select: NodeId) {
        let Some(page) = self.page.as_ref() else { return };
        let options: Vec<(String, bool, bool)> = page.select_options(select).into_iter().map(|(label, _, selected, disabled)| (label, selected, disabled)).collect();
        if options.is_empty() {
            return;
        }
        let rect = page.rect_of(select).unwrap_or_default();
        self.focus = Some(select);
        self.dirty = true;
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.config.embedding.is_some() {
            // Publish the focused control before the popup request. Painting
            // and selection both verify it against the browser composition.
            let Some(control) = self.embedded_control().filter(|c| *c == (select, rect)) else { return };
            self.sent_state.focus_control = Some(control);
            self.sent_state.focused = true;
            self.sent_state.editing = false;
            self.send(FromContent::State(self.sent_state));
        }
        self.send(FromContent::SelectDropdown { node: select, options, rect });
    }

    // --------------------------------------------------------------- forms

    /// Apply a DOM mutation and restyle.
    fn mutate_page(&mut self, f: impl FnOnce(&mut Page)) {
        let Some(page) = self.page.as_mut() else { return };
        f(page);
        self.engine.restyle(page);
        let (x, y) = self.scroll;
        self.engine.set_page_scroll(page, x, y);
        self.dirty = true;
    }

    fn begin_edit(&mut self, node: NodeId) {
        let Some(page) = self.page.as_mut() else { return };
        let text = page.control_text(node);
        let max_len = page.max_length(node);
        // Focus (with focus/focusin events) unless the press already did.
        let out = self.engine.focus_element(page, Some(node));
        self.edit = Some(ControlEdit { node, buf: TextBuffer::new(&text), max_len, initial: text });
        self.focus = Some(node);
        self.dirty = true;
        self.apply_outcome(out);
    }

    fn end_edit(&mut self) {
        let Some(edit) = self.edit.take() else { return };
        self.focus = None;
        self.dirty = true;
        self.ending_edit = true;
        if edit.buf.text != edit.initial {
            self.dispatch_to(edit.node, "change", plain_init(false));
        }
        // Blur (blur/focusout) unless focus already moved elsewhere.
        self.page_op(|engine, page| {
            let out = if page.state.focused == Some(edit.node) { engine.focus_element(page, None) } else { ScriptOutcome::default() };
            ((), out)
        });
        self.ending_edit = false;
        self.sync_script_focus();
        self.sync_edit_from_page();
    }

    /// Follow focus moved by scripts (`el.focus()`, a click handler that
    /// focuses the real `<input>` under a decorated field, `blur()`): a
    /// focused text control takes the keyboard like a clicked one, and the
    /// edit ends when scripts move focus away.
    fn sync_script_focus(&mut self) {
        if self.ending_edit {
            return;
        }
        let Some(page) = self.page.as_ref() else { return };
        // A removed element no longer has focus (the focus fixup rule).
        let focused = page.state.focused.filter(|&n| page.doc.is_connected(n));
        // Its ring is painted with the frame.
        if self.focus != focused {
            self.dirty = true;
        }
        self.focus = focused;
        let editing = self.edit.as_ref().map(|e| e.node);
        if focused == editing {
            return;
        }
        let editable = focused.filter(|&n| {
            matches!(page.control_kind(n), ControlKind::Text | ControlKind::Password | ControlKind::TextArea)
                && page.doc.attr(n, "disabled").is_none()
        });
        if editing.is_some() {
            // Focus already left the control: commit it (change) without
            // another blur.
            self.end_edit();
            if self.edit.is_some() {
                return;
            }
        }
        let Some(page) = self.page.as_ref() else { return };
        if let Some(n) = editable.filter(|&n| page.state.focused == Some(n)) {
            let text = page.control_text(n);
            let len = text.len();
            self.edit = Some(ControlEdit { node: n, buf: TextBuffer::new(&text), max_len: page.max_length(n), initial: text });
            if let Some(e) = self.edit.as_mut() {
                e.buf.set_caret(len, false);
            }
            self.focus = Some(n);
                self.dirty = true;
        }
    }

    /// Push the edit buffer into the DOM.
    fn commit_edit(&mut self, input_type: &str, data: Option<&str>) {
        let Some(edit) = self.edit.as_ref() else { return };
        let node = edit.node;
        let ControlSelection { start, end, direction } = edit.selection();
        if let Some(page) = self.page.as_mut() {
            let owner = page.doc.supports_control_selection(node) && page.doc.begin_edit(node, input_type == "insertText");
            page.set_control_text(node, &edit.buf.text);
            page.doc.set_control_selection(node, start, end, direction);
            if owner { page.doc.end_edit(); }
            self.engine.restyle(page);
            let (x, y) = self.scroll;
            self.engine.set_page_scroll(page, x, y);
        }
        self.dirty = true;
        self.dispatch_to(node, "input", input_event_init(input_type, data, false));
    }

    /// Script setters and native navigation share the same control state.
    fn sync_edit_from_page(&mut self) {
        let (Some(page), Some(edit)) = (self.page.as_mut(), self.edit.as_mut()) else { return };
        let now = page.control_text(edit.node);
        if edit.buf.text != now { edit.buf.set_text(&now); }
        edit.max_len = page.max_length(edit.node);
        if page.doc.control_selections.contains_key(&edit.node) {
            let selection = page.doc.control_selection(edit.node);
            edit.buf.set_utf16_selection(selection.start, selection.end, selection.direction == ControlDirection::Backward);
        } else {
            let (start, end, _) = edit.buf.utf16_selection();
            page.doc.set_control_selection(edit.node, start, end, ControlDirection::None);
        }
    }

    fn publish_edit_selection(&mut self) {
        let (Some(page), Some(edit)) = (self.page.as_mut(), self.edit.as_ref()) else { return };
        let ControlSelection { start, end, direction } = edit.selection();
        page.doc.set_control_selection(edit.node, start, end, direction);
    }

    /// All native text mutations share the same cancelable default action.
    /// Handlers may replace the value, move focus, or make a control read-only.
    fn edit_control(&mut self, action: ControlAction<'_>, input_type: &str, data: Option<&str>) {
        self.sync_edit_from_page();
        let Some(node) = self.edit.as_ref().map(|e| e.node) else { return };
        let cutting = matches!(action, ControlAction::Cut);
        let allowed = |worker: &Self| worker.control_is_mutable(node)
            && (!cutting || worker.page.as_ref().map(|p| p.control_kind(node) != ControlKind::Password).unwrap_or(false));
        if !allowed(self) {
            return;
        }
        let (prevented, navigated) = self.dispatch_to(node, "beforeinput", input_event_init(input_type, data, true));
        if prevented || navigated || self.edit.as_ref().map(|e| e.node) != Some(node) || !allowed(self) {
            return;
        }
        let edit = self.edit.as_mut().expect("same edit after beforeinput");
        let before = edit.buf.text.clone();
        let mut clipboard = None;
        match action {
            ControlAction::Insert(text) => edit.buf.insert(text, edit.max_len),
            ControlAction::Backspace(word) => edit.buf.backspace(word),
            ControlAction::Delete(word) => edit.buf.delete(word),
            ControlAction::Cut => {
                clipboard = edit.buf.selected_text().map(str::to_string);
                edit.buf.delete_selection();
            }
        }
        self.dirty = true;
        if edit.buf.text == before {
            self.publish_edit_selection();
            return;
        }
        if let Some(text) = clipboard {
            self.send(FromContent::Clipboard(text));
        }
        self.commit_edit(input_type, data);
    }

    /// Read-only controls keep their caret and selection, but user input
    /// must not change their value. Read the live DOM after script handlers.
    fn control_is_mutable(&self, node: NodeId) -> bool {
        self.page.as_ref().map(|page| page.doc.attr(node, "readonly").is_none() && page.doc.attr(node, "disabled").is_none()).unwrap_or(false)
    }

    fn place_caret_from_click(&mut self, control: NodeId, doc: (f32, f32), extend: bool) {
        let Some(page) = self.page.as_ref() else { return };
        let Some(rect) = page.rect_of(control) else { return };
        let text = page.control_text(control);
        let rel_x = doc.0 - rect.x;
        let mut best = text.len();
        let mut best_d = f32::MAX;
        for (i, _) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
            if let Some(cx) = page.caret_x(&page.fonts, control, i) {
                let d = (cx - rel_x).abs();
                if d < best_d {
                    best_d = d;
                    best = i;
                }
            }
        }
        if let Some(edit) = self.edit.as_mut() {
            edit.buf.set_caret(best, extend);
        }
        self.publish_edit_selection();
        self.dirty = true;
    }

    /// Submit the form containing `control`.
    fn submit_form(&mut self, control: NodeId, submitter: Option<NodeId>) {
        let _ = self.page_op(|engine, page| {
            let outcome = if let Some(button) = submitter {
                if let Some(form) = page.form_of(button) {
                    engine.submit_form_from_user(page, form, Some(button))
                } else {
                    ScriptOutcome::default()
                }
            } else {
                engine.implicit_form_submit(page, control)
            };
            ((), outcome)
        });
    }

    fn toggle_control_with_events(&mut self, node: NodeId) {
        self.mutate_page(|p| p.toggle_control(node));
        self.dispatch_to(node, "input", input_init(None));
        self.dispatch_to(node, "change", plain_init(false));
    }

    /// Move keyboard focus to the next/previous link or control.
    fn focus_next(&mut self, forward: bool) {
        let Some(page) = self.page.as_ref() else { return };
        let doc = &page.doc;
        let current = self.edit.as_ref().map(|e| e.node).or(self.focus);
        let Some(next) = page.next_sequential_focus(current, forward) else { return };
        let kind = page.control_kind(next);
        let rect = page.rect_of(next);
        let interactive = rabbithole_engine::forms::is_interactive(doc, next);
        self.end_edit();
        if matches!(kind, ControlKind::Text | ControlKind::Password | ControlKind::TextArea | ControlKind::Other) && interactive {
            self.begin_edit(next);
        } else {
            self.focus = Some(next);
                self.page_op(|engine, page| ((), engine.focus_element(page, Some(next))));
        }
        if let Some(r) = rect {
            self.scroll_into_view(r);
        }
        self.dirty = true;
    }

    // ---------------------------------------------------------------- keys

    /// Send `keydown`/`keyup` to the page (focused element, else `body`).
    /// Returns true when a listener called `preventDefault()`.
    fn page_key_event(&mut self, k: &KeyInput) -> bool {
        // Keys go into a focused iframe's document.
        let copying = k.pressed && (k.mods.ctrl || k.mods.meta) && !k.mods.alt && !k.mods.shift && matches!(k.key.as_str(), "c" | "C" | "x" | "X");
        let serial = copying.then(|| self.engine.clipboard_serial());
        let routed = self.page.as_mut().and_then(|page| self.engine.frame_key_event_with_paste(page, &k.key, &k.code, k.pressed, k.mods, Some(k.clipboard.as_deref().unwrap_or(""))));
        if let Some(out) = routed {
            if let Some(text) = serial.and_then(|old| self.engine.copied_text_since(old)) { self.send(FromContent::Clipboard(text)); }
            self.apply_outcome(out);
            return k.key != "Tab";
        }
        let Some(page) = self.page.as_ref() else { return false };
        if !page.has_scripts() {
            return false;
        }
        let Some(target) = self.focus.or_else(|| page.doc.body()) else { return false };
        let m = k.mods;
        let init = key_init(&k.key, &k.code, m.ctrl, m.shift, m.alt, m.meta, k.repeat);
        let (prevented, navigated) = self.dispatch_to(target, if k.pressed { "keydown" } else { "keyup" }, init);
        if prevented || navigated || !k.pressed || !key_fires_keypress(&k.key, m.ctrl, m.meta) {
            return prevented || navigated;
        }
        let init = key_init(&k.key, &k.code, m.ctrl, m.shift, m.alt, m.meta, k.repeat);
        let (prevented, navigated) = self.dispatch_to(target, "keypress", init);
        prevented || navigated
    }

    fn key(&mut self, k: &KeyInput) {
        if !k.pressed {
            let prevented = self.page_key_event(k);
            if let Some(out) = self.page.as_mut().and_then(|page| self.engine.summary_key_default(page, &k.key, false, prevented, k.mods)) {
                self.apply_outcome(out);
            }
            return;
        }
        // Keyboard input: focus moved from now on matches `:focus-visible`.
        if !(k.mods.ctrl || k.mods.alt || k.mods.meta) {
            if let Some(page) = self.page.as_mut() {
                page.pointer.pointer_modality = false;
            }
        }
        if self.page_key_event(k) {
            return;
        }
        if (k.mods.ctrl || k.mods.meta) && !k.mods.alt && matches!(k.key.as_str(), "c" | "C" | "x" | "X" | "v" | "V") {
            let serial = self.engine.clipboard_serial();
            if let Some(out) = self.page.as_mut().and_then(|p| self.engine.clipboard_key_default(p, &k.key, k.mods, Some(k.clipboard.as_deref().unwrap_or("")))) {
                if matches!(k.key.as_str(), "c" | "C" | "x" | "X") {
                    if let Some(text) = self.engine.copied_text_since(serial) { self.send(FromContent::Clipboard(text)); }
                }
                self.apply_outcome(out);
                self.sync_edit_from_page();
                self.dirty = true;
                return;
            }
        }
        if let Some(edit) = self.page.as_mut().and_then(|p| self.engine.editable_key_default(p, &k.key, k.mods)) {
            self.apply_outcome(edit);
            self.dirty = true;
            return;
        }
        if let Some(out) = self.page.as_mut().and_then(|page| self.engine.summary_key_default(page, &k.key, true, false, k.mods)) {
            self.apply_outcome(out);
            return;
        }
        // Escape closes the topmost modal dialog (after its `cancel`).
        if k.key == "Escape" && self.page_op(|engine, page| engine.cancel_modal(page).map_or((false, ScriptOutcome::default()), |o| (true, o))).unwrap_or(false) {
            self.dirty = true;
            return;
        }
        if self.edit.is_some() {
            self.control_key(k);
        } else {
            self.page_key(k);
        }
    }

    fn control_key(&mut self, k: &KeyInput) {
        self.sync_edit_from_page();
        let ctrl = k.mods.ctrl || k.mods.meta;
        let shift = k.mods.shift;
        let Some(node) = self.edit.as_ref().map(|e| e.node) else { return };
        let Some(page) = self.page.as_ref() else { return };
        // keydown may change type or readonly while a buffer is active.
        let kind = page.control_kind(node);
        match k.key.as_str() {
            "Enter" => {
                if kind == ControlKind::TextArea && !ctrl {
                    self.edit_control(ControlAction::Insert("\n"), "insertLineBreak", None);
                } else {
                    self.submit_form(node, None);
                }
            }
            "Escape" => self.end_edit(),
            "Tab" => self.focus_next(!shift),
            "Backspace" => self.edit_control(ControlAction::Backspace(ctrl), if ctrl { "deleteWordBackward" } else { "deleteContentBackward" }, None),
            "Delete" => self.edit_control(ControlAction::Delete(ctrl), if ctrl { "deleteWordForward" } else { "deleteContentForward" }, None),
            "ArrowLeft" => { self.edit.as_mut().unwrap().buf.move_left(shift, ctrl); self.publish_edit_selection(); }
            "ArrowRight" => { self.edit.as_mut().unwrap().buf.move_right(shift, ctrl); self.publish_edit_selection(); }
            "Home" => { self.edit.as_mut().unwrap().buf.home(shift); self.publish_edit_selection(); }
            "End" => { self.edit.as_mut().unwrap().buf.end(shift); self.publish_edit_selection(); }
            " " if !ctrl => self.edit_control(ControlAction::Insert(" "), "insertText", Some(" ")),
            key if ctrl && key.chars().count() == 1 => match key.to_lowercase().as_str() {
                "a" => { self.edit.as_mut().unwrap().buf.select_all(); self.publish_edit_selection(); }
                "c" if kind != ControlKind::Password => {
                    if let Some(text) = self.edit.as_ref().and_then(|e| e.buf.selected_text()).map(str::to_string) {
                        self.send(FromContent::Clipboard(text));
                    }
                }
                "x" => self.edit_control(ControlAction::Cut, "deleteByCut", None),
                "v" => {
                    if let Some(text) = &k.clipboard {
                        self.edit_control(ControlAction::Insert(text), "insertFromPaste", Some(text));
                    }
                }
                _ => {}
            },
            _ => {
                if let Some(text) = k.text.as_ref().filter(|t| !t.chars().any(|c| c.is_control())) {
                    if !ctrl {
                        self.edit_control(ControlAction::Insert(text), "insertText", Some(text));
                    }
                }
            }
        }
        self.dirty = true;
    }

    /// Keyboard scrolling (the engine picks the scroll target: focused
    /// or last pressed element, its scroll containers, the viewport).
    fn key_scroll(&mut self, k: &KeyInput) {
        let (key, mods) = (k.key.clone(), k.mods);
        if self.page_op(|engine, page| engine.keyboard_scroll(page, &key, mods)).unwrap_or(false) {
            self.dirty = true;
        }
    }

    fn page_key(&mut self, k: &KeyInput) {
        let ctrl = k.mods.ctrl || k.mods.meta;
        let shift = k.mods.shift;
        if let Some(out) = self.page.as_mut().and_then(|page| self.engine.document_selection_key_default(page, &k.key, k.mods)) {
            self.apply_outcome(out);
            return;
        }
        match k.key.as_str() {
            "ArrowDown" | "ArrowUp" | "ArrowLeft" | "ArrowRight" | "PageDown" | "PageUp" | "Home" | "End" => self.key_scroll(k),
            " " => {
                let focused_checkbox = self.focus.filter(|&n| self.page.as_ref().map(|p| matches!(p.control_kind(n), ControlKind::Checkbox | ControlKind::Radio)).unwrap_or(false));
                if let Some(n) = focused_checkbox {
                    self.toggle_control_with_events(n);
                } else {
                    self.key_scroll(k);
                }
            }
            "Backspace" => self.send(FromContent::History(if shift { 1 } else { -1 })),
            "Tab" => self.focus_next(!shift),
            "Enter" => {
                let Some(n) = self.focus else { return };
                if let Some(out) = self.page.as_mut().and_then(|page| self.engine.button_enter_default(page, n, k.mods)) {
                    self.apply_outcome(out);
                    return;
                }
                let link = self.page.as_ref().and_then(|p| p.link_of(n));
                if let Some(l) = link {
                    self.follow_link(l, ctrl);
                } else if let Some(kind) = self.page.as_ref().map(|p| p.control_kind(n)) {
                    match kind {
                        ControlKind::Checkbox | ControlKind::Radio => self.toggle_control_with_events(n),
                        ControlKind::Select => self.open_select_dropdown(n),
                        _ => {}
                    }
                }
            }
            "Escape" => {
                if self.has_selection() {
                    self.change_selection(|page| page.doc.clear_selection());
                }
                self.focus = None;
                self.dirty = true;
            }
            key if ctrl && key.eq_ignore_ascii_case("c") => {
                if let Some(text) = self.selection_text() {
                    self.send(FromContent::Clipboard(text));
                }
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------- find

    fn refresh_find(&mut self, scroll: bool) {
        let matches = match self.page.as_ref() {
            Some(p) if !self.find.query.is_empty() => p.find_text(&p.fonts, &self.find.query),
            _ => Vec::new(),
        };
        self.find.current = self.find.current.min(matches.len().saturating_sub(1));
        self.find.matches = matches;
        self.dirty = true;
        self.send(FromContent::FindResult { count: self.find.matches.len(), current: self.find.current });
        if scroll {
            if let Some(r) = self.find.matches.get(self.find.current).copied() {
                self.scroll_into_view(r);
            }
        }
    }

    fn find_step(&mut self, delta: isize) {
        let n = self.find.matches.len();
        if n == 0 {
            return;
        }
        self.find.current = ((self.find.current as isize + delta).rem_euclid(n as isize)) as usize;
        let r = self.find.matches[self.find.current];
        self.send(FromContent::FindResult { count: n, current: self.find.current });
        self.scroll_into_view(r);
        self.dirty = true;
    }
}

fn debug_content() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RH_DEBUG_CONTENT").is_some())
}

/// `RH_DEBUG_CONTENT=1`: log how long content-thread steps take.
/// Which UI overlays to paint.
#[derive(Clone, Copy, PartialEq)]
enum Overlays {
    All,
    /// Those of document content.
    Scrolling,
    /// Those of viewport-fixed elements.
    Fixed,
}

/// Most layer raster bytes kept between paints after a frame had to be
/// flattened (Android).
#[cfg(target_os = "android")]
const FLATTENED_CACHE_BYTES: usize = 64 << 20;

/// Does a sticky box sit inside another one? Its own travel then adds to
/// its ancestor's.
fn has_nested_sticky(list: &DisplayList) -> bool {
    use rabbithole_engine::layout::HitScope;
    list.sticky.iter().any(|p| !matches!(list.hits.scopes.get(p.scope as usize).map(|n| n.scope), Some(HitScope::Sticky { ancestor: None, .. })))
}

/// How far a sticky layer painted at its `at` scroll can move (device px,
/// up then down): its box stays inside its containing block, on the
/// sides its insets pull it to.
#[cfg(any(test, target_os = "android"))]
fn sticky_travel(patch: &rabbithole_engine::layout::StickyPatch, viewport: (f32, f32), at: (f32, f32), scale: f32) -> Option<(i64, i64)> {
    let now = patch.offset(Rect::new(at.0, at.1, viewport.0, viewport.1)).1;
    // A top inset moves it down, a bottom inset up.
    let low = if patch.inset.bottom.resolve(viewport.1).is_some() { (patch.cb.y - patch.margin_rect.y).min(0.0) } else { 0.0 };
    let high = if patch.inset.top.resolve(viewport.1).is_some() { (patch.cb.bottom() - patch.margin_rect.bottom()).max(0.0) } else { 0.0 };
    let (up, down) = ((low.min(now) - now) * scale, (high.max(now) - now) * scale);
    (up.is_finite() && down.is_finite() && up.abs() < 1e7 && down.abs() < 1e7).then(|| (up.floor() as i64, down.ceil() as i64))
}

/// Composite the rows of scroll-motion layers into `canvas` (the frame's
/// pixels) wherever no layer below them can draw at any scroll, and keep
/// the other rows as layers. A fixed layer can reach every row. A sticky
/// layer reaches the rows of its ink moved by its possible travel, plus
/// rounding. The z-order of every pixel is unchanged.
#[cfg(any(test, target_os = "android"))]
fn merge_scroll_layers(canvas: &mut Canvas, layers: Vec<Arc<PageLayer>>, scale: f32, nested_sticky: bool) -> Vec<Arc<PageLayer>> {
    let mut covered: Vec<(i64, i64)> = Vec::new();
    let mut everywhere = false;
    let mut out = Vec::with_capacity(layers.len());
    for layer in layers {
        let motion = layer.motion;
        match motion {
            LayerMotion::Scroll if !everywhere => {
                covered.sort_unstable();
                let mut joined: Vec<(i64, i64)> = Vec::with_capacity(covered.len());
                for &(a, b) in &covered {
                    match joined.last_mut() {
                        Some(last) if a <= last.1 => last.1 = last.1.max(b),
                        _ => joined.push((a, b)),
                    }
                }
                covered = joined;
                match layer.merge_rows_outside(canvas, &covered) {
                    Some(kept) => if !kept.is_empty() { out.push(Arc::new(kept)) },
                    None => out.push(layer),
                }
            }
            LayerMotion::Sticky { patch, viewport, at } if !everywhere && !nested_sticky && patch.port.is_none() => {
                match sticky_travel(&patch, viewport, at, scale) {
                    Some((up, down)) => covered.extend(layer.ink_rows().into_iter().map(|(a, b)| (a + up - 2, b + down + 2))),
                    None => everywhere = true,
                }
                out.push(layer);
            }
            _ => {
                everywhere = true;
                out.push(layer);
            }
        }
    }
    out
}

#[cfg(any(test, target_os = "android"))]
fn mobile_layers_fit(layers: &[Arc<PageLayer>]) -> bool {
    let mut budget = super::MobileLayerBudget::new();
    layers.iter().all(|layer| budget.charge(layer).is_some())
}

/// Budget the fixed runs of potentially large overlays before painting
/// the base. Keep the runs in reverse order for popping, including cache hits.
#[cfg(any(test, target_os = "android"))]
fn stage_mobile_layers(list: &DisplayList, plan: &LayerPlan, view: ViewSize, fonts: &rabbithole_engine::gfx::FontContext, cache: &[CachedLayer])
    -> Result<Vec<Arc<PageLayer>>, &'static str>
{
    let vp = view.viewport;
    let viewport = Rect::new(0.0, 0.0, vp.width, vp.height);
    if !list.fixed_bounds.iter().any(|r| {
        let visible = r.intersect(&viewport);
        visible.w * visible.h >= vp.width * vp.height * 0.5
    }) {
        return Ok(Vec::new());
    }
    let key = (view.width.max(1), view.height, view.scale, fonts.selection_generation(), (0.0, 0.0), (0.0, 0.0));
    let mut budget = super::MobileLayerBudget::new();
    let mut staged = Vec::new();
    for (kind, range) in &plan.layers {
        if *kind == LayerKind::FixedBackdrop { return Err("large-backdrop"); }
        if *kind != LayerKind::Fixed { continue; }
        let items = &list.items[range.clone()];
        let reuse = cache.iter().find(|c| c.motion == LayerMotion::Fixed && c.key == key && DisplayList::same_fixed_items(&c.items, items));
        let layer = match reuse {
            Some(c) => c.layer.clone(),
            None => Arc::new(PageLayer::fixed_bounded(items, key.0, key.1, key.2, fonts, budget.remaining()).ok_or("large-overlay")?),
        };
        budget.charge(&layer).ok_or("large-overlay")?;
        staged.push(layer);
    }
    staged.reverse();
    Ok(staged)
}

#[test]
fn merged_scroll_rows_compose_like_their_layers_at_every_scroll() {
    use rabbithole_engine::layout::StickyPatch;
    use rabbithole_engine::layout::paint::RasterForeground;
    use rabbithole_engine::style::{Edges, Length};
    let (w, h) = (8u32, 120u32);
    // Rows `rows` of a full-width layer, opaque or half transparent.
    let layer = |motion, rows: &[(u32, u32, u32)]| {
        let bands = rows.iter().map(|&(top, n, color)| (Rect::new(0.0, top as f32, w as f32, n as f32),
            RasterForeground::from_parts(w as usize, vec![color; (w * n) as usize]).unwrap())).collect();
        Arc::new(PageLayer::from_bands(motion, bands).unwrap())
    };
    // A box stuck to the top of a 30 px viewport inside rows 0..60.
    let patch = StickyPatch {
        item: 0, scope: 0,
        margin_rect: Rect::new(0.0, 10.0, 8.0, 10.0), border_rect: Rect::new(0.0, 10.0, 8.0, 10.0), cb: Rect::new(0.0, 0.0, 8.0, 60.0),
        inset: Edges { top: Length::Px(0.0), right: Length::Auto, bottom: Length::Auto, left: Length::Auto },
        bounds: Rect::new(0.0, 10.0, 8.0, 10.0), port: None,
    };
    let sticky = LayerMotion::Sticky { patch, viewport: (8.0, 30.0), at: (0.0, 0.0) };
    let layers = vec![
        layer(sticky, &[(10, 10, 0xffff_0000)]),
        layer(LayerMotion::Scroll, &[(0, 4, 0x8000_8000), (40, 6, 0xff00_ff00), (70, 10, 0xff00_00ff), (100, 5, 0x8010_1010)]),
        layer(LayerMotion::Fixed, &[(0, 3, 0xff12_3456)]),
        layer(LayerMotion::Scroll, &[(90, 4, 0xff65_4321)]),
    ];
    let base = Canvas::from_pixels(w, h, (0..w * h).map(|i| i.wrapping_mul(2654435761) & 0xffffff).collect());
    let mut canvas = Canvas::from_pixels(w, h, base.data.clone());
    let merged = merge_scroll_layers(&mut canvas, layers.clone(), 1.0, false);
    // The sticky box can reach rows 8..62 (down to the end of its
    // containing block, plus rounding): those rows of the first scroll
    // layer stay a layer, the others joined the canvas. Nothing above
    // the fixed layer moved into the canvas.
    assert_eq!(merged.len(), 4);
    assert_eq!(merged[1].ink_rows(), vec![(40, 46)]);
    assert!(Arc::ptr_eq(&merged[3], &layers[3]));
    let total = |l: &[Arc<PageLayer>]| l.iter().map(|l| l.approx_bytes()).sum::<usize>();
    assert!(total(&merged) < total(&layers));
    let show = |canvas: &Canvas, layers: &[Arc<PageLayer>], scroll: f32| {
        let mut out = Canvas::new(w, 30);
        let area = Rect::new(0.0, 0.0, w as f32, 30.0);
        out.blit(canvas, 0, -(scroll as i32));
        for l in layers {
            l.paint(&mut out, area, l.position(area, (0.0, -scroll), (0.0, 0.0), (0.0, scroll), 1.0));
        }
        out.data
    };
    for scroll in [0.0, 5.0, 12.0, 25.0, 38.0, 41.0, 50.0, 64.0, 77.0, 90.0] {
        assert_eq!(show(&canvas, &merged, scroll), show(&base, &layers, scroll), "scroll {scroll}");
    }
    // A nested sticky box can move further: nothing joins the canvas
    // above it.
    let mut other = Canvas::from_pixels(w, h, base.data.clone());
    let kept = merge_scroll_layers(&mut other, layers.clone(), 1.0, true);
    assert_eq!(other.data, base.data);
    assert!(kept.iter().zip(&layers).all(|(a, b)| Arc::ptr_eq(a, b)));
}

#[test]
fn large_fixed_tint_keeps_scrollable_layers_with_bounded_composition_work() {
    let view = ViewSize::new(1080, 2000, 2.0);
    let fonts = rabbithole_engine::gfx::FontContext::new();
    let rect = Rect::new(0.0, 0.0, 540.0, 1000.0);
    let list = DisplayList {
        items: vec![
            DisplayItem::PushFixed,
            DisplayItem::Rect { rect, color: Color::rgba(15, 35, 23, 102), radius: 0.0 },
            DisplayItem::PopFixed,
        ],
        fixed_bounds: vec![rect],
        ..Default::default()
    };
    let plan = list.layer_plan().unwrap();
    let layers = stage_mobile_layers(&list, &plan, view, &fonts, &[]).unwrap();
    assert_eq!(layers.len(), 1);
    let tint = &layers[0];
    assert!(!tint.is_empty() && tint.approx_bytes() < 1024);
    assert!(mobile_layers_fit(&layers));
    // Both layers together would exceed the fill area, including when
    // a cache hit makes the second layer inexpensive to store.
    assert!(!mobile_layers_fit(&[tint.clone(), tint.clone()]));
}

#[test]
fn large_fixed_bounds_only_spend_the_mobile_budget_on_visible_rows() {
    let view = ViewSize::new(1080, 1920, 2.0);
    let fonts = rabbithole_engine::gfx::FontContext::new();
    let full = Rect::new(0.0, 0.0, 540.0, 960.0);
    let make = |height| DisplayList {
        items: vec![
            DisplayItem::PushFixed,
            DisplayItem::Rect { rect: Rect::new(0.0, 0.0, 260.0, height), color: Color::WHITE, radius: 0.0 },
            DisplayItem::PopFixed,
            DisplayItem::Rect { rect: full, color: Color::BLACK, radius: 0.0 },
            DisplayItem::PushFixed,
            DisplayItem::Rect { rect: Rect::new(0.0, 720.0, 200.0, 150.0), color: Color::WHITE, radius: 0.0 },
            DisplayItem::PopFixed,
        ],
        fixed_bounds: vec![full, full],
        ..Default::default()
    };
    let sparse = make(32.0);
    let plan = sparse.layer_plan().unwrap();
    let mut staged = stage_mobile_layers(&sparse, &plan, view, &fonts, &[]).unwrap();
    assert_eq!(staged.len(), 2);
    let layer = staged.pop().unwrap();
    assert_eq!(layer.approx_bytes(), 1080 * 64 * 4);
    let last = staged.pop().unwrap();
    assert_eq!(last.approx_bytes(), 1080 * 300 * 4);
    let cached = [CachedLayer {
        kind: LayerKind::Fixed, motion: LayerMotion::Fixed,
        key: (1080, 1920, 2.0, fonts.selection_generation(), (0.0, 0.0), (0.0, 0.0)),
        items: sparse.items[4..].to_vec(), layer: last.clone(),
    }];
    let reused = stage_mobile_layers(&sparse, &plan, view, &fonts, &cached).unwrap();
    assert!(Arc::ptr_eq(&reused[0], &last));
    // Both layers individually fit. Together they would exceed 8 MiB.
    let larger = make(900.0);
    assert_eq!(stage_mobile_layers(&larger, &plan, view, &fonts, &[]).unwrap_err(), "large-overlay");
    assert_eq!(stage_mobile_layers(&larger, &plan, view, &fonts, &cached).unwrap_err(), "large-overlay");
    let opaque = make(960.0);
    assert_eq!(stage_mobile_layers(&opaque, &plan, view, &fonts, &[]).unwrap_err(), "large-overlay");
}

/// Does every fixed or page-sticky box of `list` have a layer of its own in
/// `plan`, so that the base canvas and the document layers do not depend on
/// the page scroll? (A fixed box nested in a clip, or a sticky box that is
/// not the first item of its layer, is painted for one scroll position
/// inside the layer it is in.)
fn layers_are_scroll_free(list: &DisplayList, plan: &LayerPlan) -> bool {
    if !fixed_in_own_layers(list, plan) { return false; }
    // Every page-scrolled sticky box starts a sticky run of its own.
    list.sticky.iter().filter(|p| p.port.is_none()).all(|p| {
        plan.layers.iter().any(|(kind, range)| matches!(kind, LayerKind::Sticky(n) | LayerKind::StickyBackdrop(n) if list.sticky[*n].item == p.item) && range.start == p.item)
    }) && {
        // ... and no fixed box hides inside a sticky run.
        let sticky_runs = plan.layers.iter().filter(|l| matches!(l.0, LayerKind::Sticky(_) | LayerKind::StickyBackdrop(_)));
        sticky_runs.into_iter().all(|(_, r)| !list.items[r.clone()].iter().any(|i| matches!(i, DisplayItem::PushFixed)))
    }
}

/// Every `PushFixed` must be covered by a fixed run (in paint order).
fn fixed_in_own_layers(list: &DisplayList, plan: &LayerPlan) -> bool {
    let mut runs = plan.layers.iter().filter(|l| matches!(l.0, LayerKind::Fixed | LayerKind::FixedBackdrop))
        .map(|l| &l.1).peekable();
    for (i, item) in list.items.iter().enumerate() {
        if !matches!(item, DisplayItem::PushFixed) { continue; }
        while runs.next_if(|r| r.end <= i).is_some() {}
        if !runs.peek().is_some_and(|r| r.contains(&i)) { return false; }
    }
    true
}

#[test]
fn a_fixed_marker_inside_a_moving_clip_cannot_use_another_fixed_run() {
    use DisplayItem::{PushClip, PopClip, PushFixed, PopFixed};
    let clip = Rect::new(0.0, 0.0, 240.0, 180.0);
    let list = |items| DisplayList { items, fixed_bounds: vec![clip, clip], ..Default::default() };
    let mixed = list(vec![PushFixed, PopFixed, PushClip(clip), PushFixed, PopFixed, PopClip]);
    let safe = list(vec![PushFixed, PopFixed, PushFixed, PushClip(clip), PopClip, PopFixed]);
    assert!(!fixed_in_own_layers(&mixed, &mixed.layer_plan().unwrap()));
    assert!(fixed_in_own_layers(&safe, &safe.layer_plan().unwrap()));
}

/// A keyboard reduces the available height at the same width and zoom.
#[cfg(any(target_os = "android", test))]
fn keyboard_shrink(old: ViewSize, new: ViewSize) -> bool {
    old.width == new.width && new.height < old.height && (old.scale - new.scale).abs() <= 1e-4
}

/// Leave a little room below the input, without scrolling the top of
/// a tall text area out of view. All three arguments are in CSS pixels.
#[cfg(any(target_os = "android", test))]
fn keyboard_scroll_y(rect: Rect, top: f32, height: f32) -> Option<f32> {
    (rect.w > 0.0 && rect.h > 0.0 && rect.y > top && rect.bottom() > top + height)
        .then(|| (rect.bottom() - height + 20.0).min(rect.y))
}

/// An embedded field may lie inside a frame whose own viewport never
/// changes. Reveal only the point actually tapped by the user. The
/// renderer cannot supply a rectangle or ask the browser to scroll.
#[cfg(any(test, target_os = "android"))]
pub(in crate::gui) fn embedded_keyboard_scroll(old: ViewSize, view: ViewSize, top: f32, hit_y: f32) -> Option<f32> {
    if !keyboard_shrink(old, view) || !(0.0..old.viewport.height).contains(&hit_y) { return None; }
    keyboard_scroll_y(Rect::new(0.0, top + hit_y - 18.0, 1.0, 36.0), top, view.viewport.height)
}

#[test]
fn embedded_keyboard_reveals_only_a_previously_visible_point_on_a_height_change() {
    let full = ViewSize::new(720, 1200, 2.0);
    let short = ViewSize::new(720, 600, 2.0);
    assert_eq!(embedded_keyboard_scroll(full, short, 21.0, 369.0), Some(128.0));
    for hit_y in [0.0, 120.0, 600.0, -4.0, f32::NAN] {
        assert!(embedded_keyboard_scroll(full, short, 21.0, hit_y).is_none());
    }
    assert!(embedded_keyboard_scroll(full, ViewSize::new(1200, 720, 2.0), 0.0, 450.0).is_none());
    assert!(embedded_keyboard_scroll(full, ViewSize::new(720, 600, 3.0), 0.0, 450.0).is_none());
}

#[test]
fn keyboard_only_reveals_covered_fields_when_the_view_shrinks() {
    let full = ViewSize::new(720, 1200, 2.0);
    let short = ViewSize::new(720, 600, 2.0);
    assert!(keyboard_shrink(full, short));
    assert!(!keyboard_shrink(short, full));
    assert!(!keyboard_shrink(full, ViewSize::new(1200, 720, 2.0)));
    assert!(!keyboard_shrink(full, ViewSize::new(720, 600, 3.0)));
    let input = Rect::new(5.0, 500.0, 100.0, 40.0);
    assert_eq!(keyboard_scroll_y(input, 100.0, full.viewport.height), None);
    assert_eq!(keyboard_scroll_y(input, 100.0, short.viewport.height), Some(260.0));
    assert_eq!(keyboard_scroll_y(input, 260.0, short.viewport.height), None);
    let tall = Rect::new(5.0, 140.0, 100.0, 500.0);
    assert_eq!(keyboard_scroll_y(tall, 100.0, 300.0), Some(140.0));
    assert_eq!(keyboard_scroll_y(tall, 140.0, 300.0), None);
}

/// Is `node` inside a viewport-fixed box (laid out in viewport
/// coordinates)?
fn in_fixed(page: &Page, node: NodeId) -> bool {
    let mut cur = Some(node);
    while let Some(n) = cur {
        if page.layout.box_of(&page.doc, n).is_some_and(|b| b.node == Some(n) && b.fixed && b.flow == rabbithole_engine::layout::tree::Flow::Absolute) {
            return true;
        }
        cur = page.doc.flat_parent(n);
    }
    false
}

/// The page as the UI shows it at the frame's scroll (`w`×`height` device
/// px): the canvas `cv` painted at `origin` and the layers above it.
fn viewport_below(cv: &Canvas, background: Color, origin: (f32, f32), scroll: (f32, f32), s: f32, height: u32, layers: &[Arc<PageLayer>]) -> Canvas {
    let w = cv.width;
    let mut below = Canvas::new(w, height);
    below.clear(Color::WHITE);
    if background.a > 0 {
        below.fill_rect(Rect::new(0.0, 0.0, w as f32, height as f32), background);
    }
    let at = (((origin.0 - scroll.0) * s).round(), ((origin.1 - scroll.1) * s).round());
    // (The canvas is as wide as the viewport and starts at its left.)
    let dy = at.1 as i64;
    let width = w as usize;
    for y in 0..height as i64 {
        let sy = y - dy;
        if sy < 0 || sy >= cv.height as i64 { continue; }
        let (d, src) = (y as usize * width, sy as usize * width);
        below.data[d..d + width].copy_from_slice(&cv.data[src..src + width]);
    }
    let area = Rect::new(0.0, 0.0, w as f32, height as f32);
    for layer in layers {
        layer.paint(&mut below, area, layer.position(area, at, at, scroll, s));
    }
    below
}

/// The page canvas with `layers` composited where they show at the
/// frame's own scroll (canvas coordinates).
fn canvas_below(cv: &Canvas, fixed_origin: (f32, f32), s: f32, scroll: (f32, f32), layers: &[Arc<PageLayer>]) -> Canvas {
    let mut below = Canvas::new(cv.width, cv.height);
    below.data.copy_from_slice(&cv.data);
    paint_layers_at_scroll(&mut below, fixed_origin, s, scroll, layers);
    below
}

/// Composite `layers` onto a page canvas where they show at the frame's
/// own scroll (canvas coordinates).
fn paint_layers_at_scroll(below: &mut Canvas, fixed_origin: (f32, f32), s: f32, scroll: (f32, f32), layers: &[Arc<PageLayer>]) {
    let area = Rect::new(0.0, 0.0, below.width as f32, below.height as f32);
    let fixed_at = ((fixed_origin.0 * s).round(), (fixed_origin.1 * s).round());
    for layer in layers {
        let at = if layer.motion == LayerMotion::Fixed { fixed_at } else { layer.position(area, (0.0, 0.0), (0.0, 0.0), scroll, s) };
        layer.paint(below, area, at);
    }
}

/// `RH_LEGACY_SCROLL_PAINT` paints scrolling pages with fixed content as
/// before pixel reuse and directional overscan (for comparisons).
fn legacy_scroll_paint() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RH_LEGACY_SCROLL_PAINT").is_some())
}

fn no_page_layers() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("RH_NO_PAGE_LAYERS").is_some())
}

/// `rh-scroll layer ...` diagnostics: how a layer of the plan was produced,
/// and for rasters the per-variant paint cost and the slowest items.
fn trace_layer(kind: LayerKind, how: &str, items: usize, took: Duration, profile: Option<rabbithole_engine::layout::paint::ItemProfile>) {
    if how == "reuse" && took.as_millis() < 5 { return; }
    let mut line = format!("layer kind={kind:?} how={how} items={items} ms={:.1}", took.as_secs_f64() * 1000.0);
    if let Some(p) = profile.filter(|p| !p.by_kind.is_empty()) {
        let mut v: Vec<_> = p.by_kind.iter().collect();
        v.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
        for (name, (n, us)) in v.into_iter().take(8) {
            line += &format!(" | {name} n={n} ms={:.1}", *us as f64 / 1000.0);
        }
        for (us, name, dbg) in &p.slowest {
            line += &format!(" || slow {name} ms={:.1} {dbg}", *us as f64 / 1000.0);
        }
    }
    scrollstats::trace(&line);
}

fn debug_time(what: &str, since: Instant) {
    if debug_content() {
        eprintln!("[content {:?}] {what}: {:.1} ms", std::thread::current().name().unwrap_or("?"), since.elapsed().as_secs_f64() * 1000.0);
    }
}

/// Drop messages superseded by a later one of the same kind right after
/// them (pointer moves, scrolls, resizes): the content thread catches up
/// with the latest state instead of replaying every step.
fn coalesce(batch: Vec<Inbox>) -> Vec<Inbox> {
    fn kind(m: &Inbox) -> u8 {
        match m {
            Inbox::Ui(ToContent::PointerMove { .. }) => 1,
            Inbox::Ui(ToContent::Scroll { .. }) => 2,
            Inbox::Ui(ToContent::Resize(_)) => 3,
            _ => 0,
        }
    }
    let mut out: Vec<Inbox> = Vec::with_capacity(batch.len());
    for m in batch {
        let k = kind(&m);
        if k != 0 && out.last().map(kind) == Some(k) {
            out.pop();
        }
        out.push(m);
    }
    out
}

#[cfg(test)]
pub(super) fn coalesce_for_tests(batch: Vec<Inbox>) -> Vec<Inbox> {
    coalesce(batch)
}

/// Scroll containers that can scroll (for the UI's wheel routing).
fn collect_scroll_containers(b: &LayoutBox, fixed: bool, out: &mut Vec<super::frame::ScrollContainer>) {
    if out.len() >= 256 {
        return;
    }
    let fixed = fixed || b.fixed;
    if b.scroll_container {
        let pr = b.padding_rect();
        let (can_x, can_y) = (overflows(b.scroll_width, pr.w), overflows(b.scroll_height, pr.h));
        if can_x || can_y {
            out.push((pr, fixed, can_x, can_y));
        }
    }
    for c in &b.children {
        collect_scroll_containers(c, fixed, out);
    }
}

/// Scrollable regions inside child frames, in the top document's
/// coordinates: the child document itself when it overflows its iframe and
/// its inner scroll containers, each clipped to the iframe's content box.
/// `origin` maps the page's document coordinates to the top document's;
/// `clip` is the visible region of the page in those coordinates.
fn collect_frame_containers(page: &Page, origin: (f32, f32), clip: Option<Rect>, out: &mut Vec<super::frame::ScrollContainer>) {
    for (r, child) in page.frame_pages() {
        if out.len() >= 256 {
            return;
        }
        let area = Rect::new(r.x + origin.0, r.y + origin.1, r.w, r.h);
        let area = match clip {
            Some(c) => match intersect(area, c) {
                Some(a) => a,
                None => continue,
            },
            None => area,
        };
        let (can_x, can_y) = frame_can_scroll((child.content_width(), child.content_height()), (child.viewport.width, child.viewport.height));
        if can_x || can_y {
            out.push((area, false, can_x, can_y));
        }
        // The child's document coordinates map into the top document by
        // the iframe's box, less the child's own scroll.
        let to_top = (r.x + origin.0 - child.page_scroll.0, r.y + origin.1 - child.page_scroll.1);
        let mut inner = Vec::new();
        collect_scroll_containers(&child.layout.root, false, &mut inner);
        for (cr, _, cx, cy) in inner {
            let moved = Rect::new(cr.x + to_top.0, cr.y + to_top.1, cr.w, cr.h);
            if let Some(a) = intersect(moved, area) {
                out.push((a, false, cx, cy));
            }
        }
        collect_frame_containers(child, to_top, Some(area), out);
    }
}

/// Overflow (CSS px) below which a container or frame is not offered to
/// touch drags: embeds are often a pixel or two taller than their box, and
/// a finger on them must scroll the page, not stall on a few pixels.
const MIN_TOUCH_OVERFLOW: f32 = 4.0;

fn overflows(content: f32, viewport: f32) -> bool {
    content > viewport + MIN_TOUCH_OVERFLOW
}

/// Can a document of `content` size scroll in a viewport of `viewport`
/// size along x / y.
fn frame_can_scroll(content: (f32, f32), viewport: (f32, f32)) -> (bool, bool) {
    (overflows(content.0, viewport.0), overflows(content.1, viewport.1))
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let (r, bt) = (a.right().min(b.right()), a.bottom().min(b.bottom()));
    (r > x && bt > y).then(|| Rect::new(x, y, r - x, bt - y))
}

/// Move the rows of a canvas up by `dy` device rows (down when negative):
/// the content of a scroll by `dy`.
fn shift_rows(c: &mut Canvas, dy: i64) {
    let (w, h) = (c.width as usize, c.height as i64);
    if dy == 0 || dy.abs() >= h {
        return;
    }
    if dy > 0 {
        let d = dy as usize * w;
        c.data.copy_within(d.., 0);
    } else {
        let d = (-dy) as usize * w;
        let n = c.data.len() - d;
        c.data.copy_within(..n, d);
    }
}

#[cfg(test)]
pub(super) fn shift_rows_for_tests(c: &mut Canvas, dy: i64) {
    shift_rows(c, dy)
}

/// The image (`<img src>`) under a node, resolved.
fn image_of(page: &Page, node: NodeId) -> Option<Url> {
    let img = page.doc.ancestor_or_self(node, |n| page.doc.is_element(n, "img"))?;
    let src = page.doc.attr(img, "src")?;
    if src.trim().is_empty() {
        return None;
    }
    page.resolve(src)
}

#[cfg(test)]
mod settle_tests {
    use super::*;
    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn settle_waits_for_quiet_idle_and_idle_gc() {
        assert_eq!(settle_step(MS(100), MS(10), false, false), SettleStep::Wait, "input recent");
        assert_eq!(settle_step(MS(100), MS(600), true, false), SettleStep::Wait, "collection running");
        assert_eq!(settle_step(MS(100), MS(600), false, true), SettleStep::Wait, "scripts running");
        assert_eq!(settle_step(MS(100), MS(600), false, false), SettleStep::Run { forced: false });
    }

    #[test]
    fn settle_deadline_forces_even_when_busy() {
        assert_eq!(settle_step(MS(5000), MS(600), true, true), SettleStep::Run { forced: true });
        assert_eq!(settle_step(MS(5000), MS(600), false, true), SettleStep::Run { forced: false });
        assert_eq!(settle_step(MS(9000), MS(100), true, true), SettleStep::Wait, "still waits for input to stop");
        assert_eq!(settle_step(MS(4999), MS(600), true, false), SettleStep::Wait);
    }
}
