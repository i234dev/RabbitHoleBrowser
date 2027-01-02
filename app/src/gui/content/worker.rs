//! The content thread of a tab: owns the engine and the page, runs loads,
//! scripts, timers and input handling, and paints frames.

use crate::profile::EntrySource;
use rabbithole_engine::net::ReferrerPolicy;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rabbithole_engine::dom::{ControlDirection, ControlSelection, Document, NodeId};
use rabbithole_engine::field_menu::{FieldEdit, FieldMenu, MenuField};
use rabbithole_engine::ime::{FieldMarks, ImeEdit};
use rabbithole_engine::gfx::{Canvas, Color, Rect};
use rabbithole_engine::layout::tree::clamp_scroll;
use rabbithole_engine::layout::{DisplayItem, DisplayList, LayerKind, LayerPlan, LayoutBox};
use rabbithole_engine::net::csp::RefusedForm;
use rabbithole_engine::net::wake::NetworkSignal;
use rabbithole_engine::net::Initiator;
use rabbithole_engine::net::{CancelToken, Request, Url};
use rabbithole_engine::script::EventInit;
use rabbithole_engine::scripting::{input_event_init, input_init, key_fires_keypress, key_init, plain_init};
use rabbithole_engine::consent::{ConsentDriver, ConsentReport, ConsentStep};
use rabbithole_engine::{ClickAction, ControlKey, ControlKind, Engine, Modifiers, Page, ScriptOutcome, ScrollInput, ScrollStep};

use super::frame::{Backdrop, Frame, Pixels, VideoLayer};
use super::tiled;
use super::tiled_layers;
use rabbithole_engine::layout::paint::{paint_items, paint_items_region, LayerMotion, PageLayer};
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
use rabbithole_engine::{UnderCanvas, UnderItems, UnderRun};
use super::{now_ms, ContentConfig, ContentSettings, DomRow, FieldText, FromContent, Inbox, KeyInput, NodeDetails, OrientationLock, PageState, Sink, ToContent, TouchPhase as ToContentTouch, ViewSize};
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
/// With no scroll message for this long the videos on screen get their live layers again. A frame
/// shows them only at the scroll it was painted at, so while the page moves nobody would see them,
/// and what is painted around each one (its part on screen is another in every frame) is not cheap.
const VIDEO_REST: Duration = Duration::from_millis(150);
/// Velocity-aware margins (tiles on, as tiles in the frame; `RH_TILES_NO_AHEAD=1` / `debug.rabbithole.tno_ahead=1`
/// restores the fixed margins above).
///
/// At rest the margin is `REST_MARGIN` viewport heights on both sides. While
/// scrolling, `SCROLL_BEHIND` stays behind and the margin ahead grows with the
/// scroll speed: `REST_MARGIN` plus what the speed covers in `LOOKAHEAD` seconds,
/// at most `MAX_AHEAD` (see [`max_ahead_vh`]), and not past the predicted end of
/// a fling (`FLING_GLIDE` is the UI's fling time constant) plus half a viewport.
/// The margin is quantized to `AHEAD_STEP` and only grows during a gesture, so
/// the canvas changes its size a few times per fling, not at every frame.
const REST_MARGIN: f32 = 0.75;
const SCROLL_BEHIND: f32 = 0.25;
const LOOKAHEAD: f32 = 0.4;
const FLING_GLIDE: f32 = 0.58;
const AHEAD_STEP: f32 = 0.25;
/// Ask for a repaint once the painted margin ahead falls below this fraction of the target.
const AHEAD_KEEP: f32 = 0.75;
/// When a scroll has ended, top the margins up to the rest margin unless this fraction of it is painted both ways.
const REST_KEEP: f32 = 0.9;
/// Speeds are estimated from scroll messages at least this far apart; a gap as long as the one that
/// ends a scroll restarts the estimate. (Shorter gaps are the tab's own turns: the messages of a
/// long one are read in one burst after it, and the next burst's first message measures them.)
const VEL_MIN_DT: Duration = Duration::from_millis(4);
const VEL_MAX_DT: Duration = SCROLL_DIR_TTL;
const VEL_ALPHA: f32 = 0.4;
/// Viewports each way that [`super::far`] can paint without this thread.
const FAR_REACH: f32 = 20.0;
/// Preparing that costs at most one part in this many of the thread's time.
const FAR_REST: u32 = 100;
/// And while nobody scrolls it is done this often at most.
const FAR_IDLE: Duration = Duration::from_millis(500);

/// Largest margin ahead, in viewport heights. A tile row of the A50 (1080 px
/// wide: five 256 px tiles) is 1.3 MB, a viewport 2100 px = 9 rows: with
/// 2.0 the window is 3.25 viewports (about 37 MB of tiles at most); with
/// 1.5 (devices of 4.5 GB or less) 2.75 viewports (about 32 MB).
pub(super) fn max_ahead_vh() -> f32 {
    static MAX: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        let low = cfg!(target_os = "android") && crate::gui::memlog::total_ram_kb().is_some_and(|kb| kb <= 4_500_000);
        if low { 1.5 } else { 2.0 }
    })
}

/// Tests: tabs that run with the kill switch (the environment is process-wide).
#[cfg(test)]
pub(super) static NO_AHEAD_TABS: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn no_ahead_for_tests(tab: u64) -> bool {
    NO_AHEAD_TABS.lock().unwrap_or_else(|e| e.into_inner()).contains(&tab)
}

#[cfg(not(test))]
fn no_ahead_for_tests(_tab: u64) -> bool {
    false
}

/// The margin ahead, in viewport heights, for a scroll speed of `v` css px/s.
pub(super) fn ahead_target_vh(v: f32, vh: f32, max_ahead: f32) -> f32 {
    let v = v.abs();
    if vh <= 0.0 {
        return REST_MARGIN;
    }
    let want = REST_MARGIN + v * LOOKAHEAD / vh;
    let end = v * FLING_GLIDE / vh + 0.5;
    let want = want.min(end.max(REST_MARGIN));
    ((want.clamp(REST_MARGIN, max_ahead) / AHEAD_STEP).ceil() * AHEAD_STEP).min(max_ahead)
}
/// Load-time scripts run in slices of about this long; the frame is
/// painted and input handled between slices.
const SCRIPT_SLICE: Duration = Duration::from_millis(50);
/// After a turn this long the frame waits one more, which takes only the
/// messages that arrived meanwhile: a tap comes before what may be another
/// long stretch of style, layout and paint.
const LONG_STRETCH: Duration = Duration::from_millis(500);
/// Longest garbage collector step taken from idle time: input waits at
/// most this long.
const IDLE_GC_STEP: Duration = Duration::from_millis(4);
/// Longest slice of the old page's teardown taken in a turn that has other
/// work (scripts running, messages handled): small, but every turn takes
/// one, so the teardown always finishes.
const BUSY_TEARDOWN_STEP: Duration = Duration::from_millis(2);

/// How long the pages of removed frames wait for idle time before busy
/// turns free them too.
const PARKED_FRAMES_WAIT: Duration = Duration::from_secs(2);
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

/// A page hidden for this long rests. Less, and a user going from one tab to
/// another and back would see its images come sharp again.
const REST_AFTER: Duration = Duration::from_secs(20);

/// Without a frame for this long, the buffers a burst of tiles needed go back (a bit more than what
/// the transport calls unused).
const QUIET_AFTER: Duration = Duration::from_millis(2500);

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
            | ToContent::Touch { .. }
            | ToContent::TouchPointerCancel { .. }
            | ToContent::VisualViewport { .. }
            | ToContent::BlockAt { .. }
            | ToContent::Key(_)
            | ToContent::Text(_)
            | ToContent::EditField(_)
            | ToContent::Ime { .. }
    )
}
/// How soon a tab whose turn to reclaim memory has not come looks again: the
/// first time, and at most. Between them it waits as long as it has waited.
const RECLAIM_LOOK: Duration = Duration::from_millis(100);
const RECLAIM_LOOK_MOST: Duration = Duration::from_secs(3);
/// Pointer travel (device px) that turns a press into a drag.
const DRAG_THRESHOLD: f32 = 4.0;
/// Minimum interval between `scroll` events (one per frame).
const SCROLL_EVENT_INTERVAL: Duration = Duration::from_millis(16);
/// A sleep up to this long goes on when a result of the network arrives.
const NETWORK_REST: Duration = Duration::from_millis(10);
/// How long the messages of a connection wait for one another.
const NETWORK_BATCH: Duration = Duration::from_millis(16);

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
    /// Items after the base of the layer plan (the fixed layers' part of
    /// the list). Its length, not an index: images arriving before it
    /// shift the index and leave the cached base pixels valid.
    fixed_tail: Option<usize>,
    /// Where the base ends in the list and what runs follow it: while both are the same, a run
    /// that gained or lost items (a fixed bar's contents changing) leaves the base pixels valid.
    fixed_split: Option<(usize, Vec<LayerKind>)>,
    fixed_scroll: Option<(f32, f32)>,
    /// The sticky boxes painted into it (or into a layer that scrolls with it) as content that
    /// does not move: where each is laid out and how far it was displaced.
    stuck: Vec<(Rect, (f32, f32))>,
    /// Painted for a document whose every item is in the layers.
    clear: bool,
    canvas: CacheCanvas,
    origin: (f32, f32),
    scale: f32,
}

/// The cached canvas: owned, or shared with the frame sent from it.
enum CacheCanvas {
    Own(Canvas),
    Shared { width: u32, height: u32, buf: Arc<super::frame::SharedBuf> },
    /// No pixels: the base layer went out as tiles (`tiled::transport_on`),
    /// the tiles are the base's own. Zero-sized to every pixel consumer.
    Tiled { width: u32, height: u32 },
}

impl CacheCanvas {
    fn width(&self) -> u32 { match self { CacheCanvas::Own(c) => c.width, CacheCanvas::Shared { width, .. } => *width, CacheCanvas::Tiled { .. } => 0 } }
    fn height(&self) -> u32 { match self { CacheCanvas::Own(c) => c.height, CacheCanvas::Shared { height, .. } => *height, CacheCanvas::Tiled { .. } => 0 } }
    fn bytes(&self) -> usize { match self { CacheCanvas::Own(c) => c.data.len() * 4, CacheCanvas::Shared { buf, .. } => buf.0.len() * 4, CacheCanvas::Tiled { .. } => 0 } }
    /// The size of the window the tiles of the last paint covered.
    fn tiled_size(&self) -> Option<(u32, u32)> { match self { CacheCanvas::Tiled { width, height } => Some((*width, *height)), _ => None } }

    /// A canvas to repaint from scratch: nothing is copied for it.
    fn into_spare(self) -> Option<Canvas> {
        match self {
            CacheCanvas::Own(c) => Some(c),
            CacheCanvas::Shared { width, height, buf } => Arc::try_unwrap(buf).ok().map(|b| Canvas::from_pixels(width, height, b.0)),
            CacheCanvas::Tiled { .. } => None,
        }
    }

    /// The canvas to paint on. A shared buffer comes back without a copy
    /// unless a frame (still queued or on screen) holds it: then it is copied.
    fn into_canvas(self) -> Canvas {
        match self {
            CacheCanvas::Own(c) => c,
            CacheCanvas::Shared { width, height, buf } => {
                let data = match Arc::try_unwrap(buf) {
                    Ok(b) => b.0,
                    Err(buf) => {
                        scrollstats::add(Stat::CopyBytes, buf.0.len() as u64 * 4);
                        buf.0.clone()
                    }
                };
                Canvas::from_pixels(width, height, data)
            }
            CacheCanvas::Tiled { width, height } => Canvas::new(width, height),
        }
    }
}

/// Frames take the paint cache's pixels instead of copying them
/// (`RH_TILES=1`, off with `RH_TILES_NO_COPY=1`).
fn share_canvas() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| rabbithole_engine::tiles::feature("COPY"))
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

/// A fixed layer that reads what is below it, with the pixels it read:
/// reused while both its items and those pixels are the same.
struct CachedBackdrop {
    /// Raster size, scale and font generation.
    key: (u32, u32, f32, (u64, u64)),
    items: Vec<DisplayItem>,
    /// Where the page was, and the layers under this one.
    at: ((f32, f32), (f32, f32)),
    under: Vec<Arc<PageLayer>>,
    read: Vec<u32>,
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
    /// Fixed layers rastered from their items (not reused or moved).
    pub layer_rasters: u64,
    /// Of those, fixed layers brought up to date by painting only the damaged rectangles again.
    pub layer_patches: u64,
    /// Device pixels the fixed layer rasters covered (a whole layer, or the rectangles of a patch).
    pub layer_raster_area: u64,
    /// Fixed layers with a backdrop effect rastered.
    pub backdrop_rasters: u64,
    /// Paints whose frame equalled the one already sent, so none was sent.
    pub skipped: u64,
    /// Of those, paints that ended before any raster work: the page still painted the list of
    /// the last frame.
    pub unchanged: u64,
    /// Paints made while animation steps were throttled (the paint before it saw no change).
    pub throttled: u64,
    /// Paints that drew some images with the quicker animated scaling.
    pub fast_scale_paints: u64,
    /// Repaints at full quality dropped the pixel caches (an animated scale settled).
    pub scale_cache_drops: u64,
    /// Tiles rastered, and tiles of the canvas found up to date (`RH_TILES`).
    pub tiles_rastered: u64,
    pub tiles_reused: u64,
    /// Time spent rastering tiles (ns).
    pub tile_nanos: u64,
    /// Paints whose base canvas was made from tiles.
    pub tiled_paints: u64,
    /// Tiles rastered in the background that a paint took in, and times the item index was built.
    pub tiles_arrived: u64,
    pub index_builds: u64,
    /// Tiles rastered before a frame went out (the rest of `tiles_rastered` came from the background).
    pub tiles_sync: u64,
    /// Tiles of fixed, sticky and scrolling layers rastered, and paints that showed such layers.
    pub layer_tiles_rastered: u64,
    pub layer_tiles_reused: u64,
    pub tiled_layer_paints: u64,
    /// With a compositor: animation ticks that only sent new layer properties
    /// (no display list comparison against a raster, no tiles), those among them
    /// that sent nothing (the properties had not changed), and paints (frames)
    /// made while some element's animation was promoted to a layer.
    pub props_ticks: u64,
    pub props_unchanged: u64,
    pub raster_ticks: u64,
    /// Pieces of text looked at to place the caret of an editable element.
    pub caret_looks: u64,
}

/// What a tick may follow with new layer properties: the last frame sent
/// that had animated layers, and the paint it was made for.
struct AnimFollow {
    seq: u64,
    /// (layer id of the frame's tree, index into the display list's animated runs).
    layers: Vec<(u16, usize)>,
    /// Properties the UI has now, per layer.
    props: Vec<super::tiles::LayerProps>,
    scroll: (f32, f32),
    scale: f32,
    size: (u32, u32),
    remote_revision: u64,
    marks: Option<FieldMarks>,
}

/// Partial (incremental) paints done by all content threads.
pub(crate) static PARTIAL_PAINTS: AtomicU64 = AtomicU64::new(0);

/// Paint statistics per tab id, for tests that tell partial from full paints.
#[cfg(test)]
/// Main-loop turns per tab (tests: a hidden tab must not spin).
#[cfg(test)]
pub(crate) static TEST_LOOP_TURNS: std::sync::Mutex<Vec<(u64, u64)>> = std::sync::Mutex::new(Vec::new());

/// The sleeps a tab's loop asked for, as (from, to), of the tabs a test lists here (tests: how long the browser
/// waited by its own choice, whatever the machine added). Never by the time of day: a machine that sets its
/// clock would move a sleep over the script that ran after it.
#[cfg(test)]
pub(crate) static TEST_SLEEPS: std::sync::Mutex<Vec<(u64, Vec<(Instant, Instant)>)>> = std::sync::Mutex::new(Vec::new());

/// Whether pages were still parked to be freed the last time each tab went
/// to sleep, of the tabs a test lists here.
#[cfg(test)]
pub(crate) static TEST_PARKED: std::sync::Mutex<Vec<(u64, Option<bool>)>> = std::sync::Mutex::new(Vec::new());

/// Notes one sleep for [`TEST_SLEEPS`] when it ends.
#[cfg(test)]
struct Asleep { tab: u64, asked: Option<Duration>, at: Instant }

#[cfg(test)]
impl Asleep {
    fn new(tab: u64, asked: Option<Duration>) -> Asleep {
        let mut parked = TEST_PARKED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = parked.iter_mut().find(|e| e.0 == tab) { e.1 = Some(rabbithole_js::heap::teardown_pending()); }
        drop(parked);
        Asleep { tab, asked, at: Instant::now() }
    }
}

#[cfg(test)]
impl Drop for Asleep {
    fn drop(&mut self) {
        let slept = self.at.elapsed();
        // (Woken late, the rest was not asked for.)
        let to = self.at + self.asked.map_or(slept, |d| d.min(slept));
        let mut all = TEST_SLEEPS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = all.iter_mut().find(|e| e.0 == self.tab) { e.1.push((self.at, to)); }
    }
}

/// Whether a tab that is hidden releases its raster memory: on the isolated
/// Android browser (it keeps a snapshot of the last frame and copies every
/// tile it takes). Elsewhere the browser may still show the renderer's shared
/// tile slots and a desktop tab switch should stay instant, so the pixels stay.
fn release_hidden_raster_on(tab: u64) -> bool {
    #[cfg(test)]
    if TEST_RELEASE_HIDDEN.lock().unwrap().contains(&tab) {
        return true;
    }
    #[cfg(target_os = "android")]
    return crate::lab::isolated_browser();
    #[cfg(not(target_os = "android"))]
    {
        let _ = tab;
        false
    }
}

/// Tests: the tabs that release as an isolated Android tab does, and what the worker still
/// held after it did: (tab, tile pool bytes before, tile pool bytes after, layer tile bytes after).
#[cfg(test)]
pub(crate) static TEST_RELEASE_HIDDEN: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
/// The reclaims done so far: tab, what for.
#[cfg(test)]
pub(super) static TEST_RECLAIMED: std::sync::Mutex<Vec<(u64, &str)>> = std::sync::Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) static TEST_RETAINED: std::sync::Mutex<Vec<(u64, usize, usize, usize)>> = std::sync::Mutex::new(Vec::new());

pub(crate) static TEST_PAINT_STATS: std::sync::Mutex<Vec<(u64, PaintStats)>> = std::sync::Mutex::new(Vec::new());

/// What the last frame sent to the UI looked like, to recognise a paint that
/// would send the same frame again (timers and animations that change nothing visible).
struct LastSent {
    /// The frame's layers (a reused layer keeps its `Arc`; held so an address is never reused).
    layers: Vec<Arc<PageLayer>>,
    origin: (f32, f32),
    scale: f32,
    scroll: (f32, f32),
    content: (f32, f32),
    background: Color,
    remote_revision: u64,
    /// The owner's mattes: a different matte is a different frame even when every pixel is equal.
    mattes: Arc<Vec<rabbithole_engine::RemoteMatte>>,
    backdrop: Backdrop,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    unders: Arc<Vec<rabbithole_engine::RemoteUnder>>,
    containers: Arc<Vec<super::frame::ScrollContainer>>,
    /// Nothing was drawn over the page (a caret in the pixels is no damage when it goes).
    bare: bool,
    /// The tiles of the frame: the store's generation counter, the window's
    /// device origin and size.
    tiles: Option<(u64, (i32, i32), (u32, u32), Vec<((i32, i32), (u32, u32), Option<super::tiles::LayerProps>, Option<Arc<rabbithole_engine::layout::paint::LiveBackdrop>>)>)>,
}

/// What the last frame was made from besides the display list, to know before a paint
/// that it would make the same frame (see [`Worker::frame_still_shows`]).
struct ShownFrom {
    size: (u32, u32),
    viewport: (f32, f32),
    scale: f32,
    scroll: (f32, f32),
    margins: (f32, f32),
    scroll_dir: i32,
    fonts: (u64, u64),
    remote_revision: u64,
    content: (f32, f32),
    min_scroll_x: f32,
    background: Color,
    /// Has fixed or sticky boxes; is laid out for the scroll position.
    fixed: (bool, bool),
    containers: Arc<Vec<super::frame::ScrollContainer>>,
    buttons: Arc<Vec<(Rect, bool)>>,
    /// [`rabbithole_engine::IncrementalState::generation`] the last three were read at.
    generation: u64,
    /// The caret drawn over the page.
    marks: Option<FieldMarks>,
}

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
        let loader = w.engine.loader.clone();
        drop(w);
        loader.forget_unused_images();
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
#[path = "form_sync.rs"]
mod form_sync;

#[path = "zoomed.rs"]
mod zoomed;

/// Stopping, replacing or dropping a pending navigation must also wake
/// the loader while it is waiting for its response.
struct PendingNavigation {
    url: Url,
    push_history: bool,
    cancel: CancelToken,
}

impl Drop for PendingNavigation {
    fn drop(&mut self) { self.cancel.cancel_in_background(); }
}

struct Worker {
    /// Tests: who waits for the tab to be idle (see `ToContent::TestIdle`).
    #[cfg(test)]
    idle_waiters: Vec<(std::sync::mpsc::Sender<Result<(), &'static str>>, bool)>,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    remote: remote::State,
    tab_id: u64,
    epoch: u64,
    /// Paints rows the UI scrolls to while this thread is busy.
    far: Option<super::far::Handle>,
    /// The rows `far` can paint, and when it may be given another state of the page.
    far_rows: Option<(i32, i32)>,
    far_due: Instant,
    /// The state of the page as last painted, when `far` has not been given it yet.
    far_next: Option<FarNext>,
    /// Generation of the layers' tiles in what it was given.
    far_layers: u64,
    sink: Sink,
    tx: Sender<Inbox>,
    busy: Arc<AtomicU64>,
    config: ContentConfig,
    engine: Engine,
    page: Option<Page>,
    /// Incremented per navigation; stale load results are dropped.
    generation: u64,
    pending: Option<PendingNavigation>,
    /// Local realm operation; it is never sent to a loader/network thread.
    service_worker_navigation: Option<rabbithole_engine::PendingServiceWorkerNavigation>,
    /// Who started the navigation a service worker is answering.
    navigation_initiator: Initiator,
    /// Who asked for the document being loaded, for its history entry.
    committing: EntrySource,
    navigation_client: Option<(u64, rabbithole_engine::script::ServiceWorkerClient)>,
    /// The generation of the committed page: its script sources can arrive
    /// while a later navigation still waits for its answer.
    document_generation: u64,
    /// The committed page waits for its script sources.
    awaiting_scripts: bool,
    /// Load-time scripts are running in slices (since when). They rest while
    /// a navigation waits for its answer (see [`Worker::load_scripts_due`]).
    running_scripts: Option<Instant>,
    /// The last turn skipped running timers to paint first.
    tick_deferred: bool,
    /// The frame of the last turn is due in this one (see [`LONG_STRETCH`]).
    frame_held: bool,
    /// Load phase after the commit (None: finished).
    load_phase: Option<&'static str>,
    /// Messages read that start or end a load (see `ContentHandle`).
    loads: u32,
    /// Order whose progress the installed document reports. The next
    /// navigation can be pending while the old page finishes its scripts.
    document_load: u32,
    /// The number the document on screen was committed with.
    committed_load: u32,
    view: ViewSize,
    active: bool,
    /// Offscreen embedded document (see `ToContent::Throttle`).
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)), allow(dead_code))]
    throttled: bool,
    /// The document has been told it is hidden (`document.hidden`).
    page_hidden: bool,
    scroll: (f32, f32),
    edit: Option<ControlEdit>,
    /// Inside `end_edit`: don't let script focus sync restart the edit.
    ending_edit: bool,
    focus: Option<NodeId>,
    press: Option<Press>,
    find: Find,
    last_scroll_dispatch: Instant,
    /// Positions sent to the UI that it has not repeated yet.
    asked_scrolls: std::collections::VecDeque<(f32, f32)>,
    settle_pending: Option<SettlePending>,
    /// When a page that was hidden goes to rest (see `rest`).
    rest_due: Option<Instant>,
    /// Its images are at rest until the first paint after it is shown again.
    resting: bool,
    /// When the transport hears that no frame of tiles was sent for a while.
    quiet_due: Option<Instant>,
    /// Shown again with nothing painted: the screen first, the rows around it after.
    returning: bool,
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
    /// Since when, for pages of removed frames.
    parked_since: Option<Instant>,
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
    /// Containers scrolled since the last rendering update, in the order
    /// first scrolled: each is owed one `scroll` event.
    scrolled_containers: Vec<NodeId>,
    /// Vertical direction of the last page scroll (-1 up, 1 down, 0 none)
    /// and when it happened: the overscan is biased ahead of it.
    scroll_dir: i8,
    scroll_dir_at: Instant,
    /// Estimated vertical scroll velocity (css px/s, signed; moving average over the
    /// scroll messages), the scroll not yet counted in it, and when it was last updated.
    scroll_v: f32,
    vel_dy: f32,
    vel_at: Instant,
    /// Margin ahead (viewport heights) of the gesture in progress; only grows until it ends.
    ahead_level: f32,
    /// Velocity-aware margins on (tiles on and no kill switch).
    ahead_on: bool,
    /// Tests: paint as before pixel reuse and directional overscan.
    legacy_scroll: bool,
    dirty: bool,
    frame_seq: u64,
    /// Play buttons of blocked videos listed in the last frame: (video, touch target in document px).
    blocked_buttons: Vec<(NodeId, Rect)>,
    /// The field whose menu the UI shows.
    menu_field: Option<MenuField>,
    /// The field the on-screen keyboard was told of, and what of it.
    text_field: Option<(MenuField, Box<FieldText>)>,
    text_fields: u64,
    /// The last edit it sent: its session and number.
    ime_seen: (u64, u32),
    painted: Option<Painted>,
    last_sent: Option<LastSent>,
    /// Set with `last_sent` when that frame showed the page alone (no highlight, caret or
    /// ring, no video, no picture drawn in a hurry).
    shown_from: Option<ShownFrom>,
    /// Consecutive paints that changed no pixel.
    quiet_paints: u32,
    /// The last frame has no video layers because the page was scrolling (see [`VIDEO_REST`]).
    videos_put_off: bool,
    /// The user has sent input to this renderer.
    interacted: bool,
    forms: form_sync::FormSync,
    cache: Option<PaintCache>,
    /// Drawn size of each image item at the last paint, and when it last changed.
    image_sizes: std::collections::HashMap<(usize, u32), ([f32; 4], Option<Instant>)>,
    /// The last paint drew some images with the quicker scaling.
    fast_images_active: bool,
    /// When the quicker scaling ends (a repaint at full quality is due then).
    scale_anim_until: Option<Instant>,
    /// Items per image at the last paint (a changed count restarts that image's tracking).
    image_counts: std::collections::HashMap<usize, u32>,
    /// The tiled base layer (`RH_TILES=1`): the tiles the base canvas is composited from.
    tiles: tiled::TiledBase,
    /// Tiles rastered in the background are waiting to be taken in by a paint.
    tiles_wake: bool,
    /// Sends [`Inbox::Network`] when a result of the network arrives.
    network: NetworkSignal,
    /// Its arrivals when the last tick began.
    network_seen: u64,
    /// Is the base layer made from tiles? Read once, when the tab starts.
    tiled_base: bool,
    /// Do frames carry the base layer as tiles (`RH_TILES_NO_TRANSPORT=1` off)? Read once, when the tab starts.
    tile_transport: bool,
    /// The fixed, sticky and scrolling layers made from tiles (`RH_TILES_NO_LAYERS=1` off). Read once.
    tiled_layers_on: bool,
    /// Where the last frame had pictures of a video for the browser to draw (CSS px of the page).
    video_places: Vec<Rect>,
    layer_tiles: tiled_layers::TiledLayers,
    /// Keeps the numbers of the tiles in the frames sent in order.
    numbers: super::numbers::Numbers,
    /// The UI shows pages through a compositor that moves and fades animated layers itself
    /// (`ToContent::Compositor`; tests and benchmarks may force it with `RH_GPU_FAKE_COMPOSITOR=1`).
    compositor: bool,
    /// A flick was handed to a snapping scroller (`ToContent::ScrollFling`).
    flung: bool,
    anim_follow: Option<AnimFollow>,
    layer_cache: Vec<CachedLayer>,
    /// The fixed runs the mobile layer budget last turned down.
    #[cfg(any(test, target_os = "android"))]
    over_budget: Option<OverBudget>,
    backdrop_cache: Vec<CachedBackdrop>,
    fixed_trace: Option<&'static str>,
    /// Why the last paint had layers that are no tiles.
    painted_whole: Option<String>,
    paint_stats: PaintStats,
    /// Node outlined for the devtools Elements view.
    inspect: Option<NodeId>,
    sent_hover: (&'static str, Option<Url>),
    sent_state: PageState,
    /// Pinch zoom: what the screen shows and its sharp picture.
    zoom: zoomed::Zoom,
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
    /// The touch areas of the last frame painted (see `Frame::touch_areas`).
    sent_touch_areas: Arc<rabbithole_engine::TouchAreas>,
    /// Handles the cookie-consent dialog of the current page.
    consent: Option<ConsentDriver>,
    /// Recent successful consent clicks per host (reload-loop guard).
    consent_recent: Vec<(String, Instant)>,
    quit: bool,
}

/// What [`super::far`] is given of a paint, once there is time.
struct FarNext {
    /// The display list painted, by its place in memory and its length.
    items: (usize, usize),
    base_end: usize,
    /// Device rows of the page to prepare fonts for.
    rows: (i32, i32),
    /// Generation of the layers' tiles.
    layers: u64,
    x: i32,
    width: u32,
    scale: f32,
    background: Color,
    frames: Vec<tiled_layers::RunFrame>,
}

impl Worker {
    fn new(tab_id: u64, epoch: u64, config: ContentConfig, sink: Sink, tx: Sender<Inbox>, busy: Arc<AtomicU64>) -> Worker {
        // The JS heap of a page that is replaced is freed in slices from the
        // loop (see `teardown_slice`), not in the navigation's turn.
        rabbithole_js::heap::defer_teardown(true);
        // The tiles switches below are read once per tab: give them this tab's setting first.
        rabbithole_engine::tiles::set_setting(config.settings.tiles);
        let mut engine = if config.system_fonts { Engine::new() } else { Engine::new_bundled_fonts_only() };
        engine.system_generics = config.system_fonts;
        engine.window_context = config.window_context.as_ref().map(|binding| binding.context());
        engine.loader = config.loader.clone();
        let downloads = tx.clone();
        engine.link_download = Some(Box::new(move |req| {
            // Script alone must never save a file to disk.
            if req.user_activation {
                let _ = downloads.send(Inbox::Download(req));
            }
        }));
        // Far-away images load with the page: deferring them repaints the page
        // fully on scroll (the scroll reuse tests), so the app turns it off. The
        // engine's own image tests switch it on where they need it.
        engine.loader.defer_offscreen_images = false;
        engine.app_links = crate::gui::app_links::ON;
        engine.frame_caret = Some(TEXT);
        // A counter of its own: the menu shows what this tab blocked.
        engine.loader.fetcher.blocked_requests = Arc::new(AtomicU64::new(0));
        // Progressive loading: paint before images and scripts arrive.
        engine.loader.prefetch_images = false;
        engine.loader.defer_scripts = true;
        engine.console_to_stderr = config.console_to_stderr;
        engine.share_local_storage(config.local_storage.clone());
        engine.share_session_storage(config.session_storage.clone());
        engine.indexed_db = config.indexed_db.clone();
        if let Err(error) = engine.service_workers.configure_cache_storage(config.cache_storage.clone()) {
            eprintln!("RabbitHole tab Cache Storage: {error}");
        }
        engine.set_device_pixel_ratio(config.view.device_scale);
        engine.set_screen_size(config.view.screen_css());
        engine.set_prefers_dark(config.settings.dark);
        let network = {
            let tx = std::sync::Mutex::new(tx.clone());
            NetworkSignal::new(move || {
                let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(Inbox::Network);
            })
        };
        engine.loader.fetcher.signal = Some(network.clone());
        engine.viewport_meta = config.view.viewport_meta;
        let view = config.view;
        // A batch of tiles rastered in the background asks for a paint when it is done.
        let mut tiles = tiled::TiledBase::new();
        let wake_tx = std::sync::Mutex::new(tx.clone());
        tiles.set_waker(move || {
            let _ = wake_tx.lock().unwrap_or_else(|e| e.into_inner()).send(Inbox::TilesReady);
        });
        let generations = tiles.generations();
        // (One counter: a number names one content of a tile, whoever painted it.)
        let layer_tiles = tiled_layers::TiledLayers::new(generations.clone());
        let far = super::far::start(tab_id, epoch, busy.clone(), sink.clone(), generations.clone());
        let mut w = Worker {
            far,
            far_rows: None,
            far_due: Instant::now(),
            far_next: None,
            far_layers: 0,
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
            navigation_initiator: Initiator::default(),
            committing: EntrySource::default(),
            navigation_client: None,
            #[cfg(test)]
            idle_waiters: Vec::new(),
            document_generation: 0,
            awaiting_scripts: false,
            running_scripts: None,
            tick_deferred: false,
            frame_held: false,
            load_phase: None,
            loads: 0,
            document_load: 0,
            committed_load: 0,
            view,
            active: false,
            throttled: false,
            page_hidden: false,
            scroll: (0.0, 0.0),
            edit: None,
            ending_edit: false,
            focus: None,
            press: None,
            find: Find::default(),
            last_scroll_dispatch: Instant::now(),
            asked_scrolls: Default::default(),
            settle_pending: None,
            rest_due: None,
            resting: false,
            quiet_due: None,
            returning: false,
            #[cfg(target_os = "android")]
            commit_at: None,
            last_input: Instant::now(),
            gc_more: false,
            teardown_more: false,
            parked_since: None,
            post_navigation_due: None,
            reclaim_retry: None,
            scroll_event_pending: false,
            scrolled_containers: Vec::new(),
            scroll_dir: 0,
            scroll_dir_at: Instant::now(),
            scroll_v: 0.0,
            vel_dy: 0.0,
            vel_at: Instant::now(),
            ahead_level: REST_MARGIN,
            ahead_on: rabbithole_engine::tiles::feature("AHEAD") && tiled::base_on() && tiled::transport_on() && !no_ahead_for_tests(tab_id),
            legacy_scroll: false,
            dirty: false,
            frame_seq: 0,
            blocked_buttons: Vec::new(),
            menu_field: None,
            text_field: None,
            text_fields: 0,
            ime_seen: (0, 0),
            painted: None,
            last_sent: None,
            shown_from: None,
            quiet_paints: 0,
            videos_put_off: false,
            interacted: false,
            forms: Default::default(),
            cache: None,
            image_sizes: Default::default(),
            fast_images_active: false,
            scale_anim_until: None,
            image_counts: Default::default(),
            tiles,
            tiles_wake: false,
            network,
            network_seen: 0,
            tiled_base: tiled::base_on(),
            tile_transport: tiled::transport_on(),
            tiled_layers_on: tiled_layers::layers_on(),
            video_places: Vec::new(),
            layer_tiles,
            numbers: super::numbers::Numbers::new(generations.clone()),
            compositor: fake_compositor(),
            flung: false,
            anim_follow: None,
            layer_cache: Vec::new(),
            #[cfg(any(test, target_os = "android"))]
            over_budget: None,
            backdrop_cache: Vec::new(),
            fixed_trace: None,
            painted_whole: None,
            paint_stats: PaintStats::default(),
            inspect: None,
            sent_hover: ("default", None),
            sent_state: PageState::default(),
            zoom: zoomed::Zoom::new(generations.clone()),
            inner_scroll_target: false,
            inner_scroll_key: None,
            sent_title: String::new(),
            blocked_base: 0,
            blocker_ready: false,
            sent_favicon: 0,
            sent_touch_areas: Default::default(),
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
        // (Before the page is left: the next one may be in another process.)
        if matches!(msg, FromContent::Navigate { .. } | FromContent::HistoryGo(_) | FromContent::History(_)) {
            self.send_form_state(true);
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            self.send_frame_name();
        }
        (self.sink)(self.tab_id, self.epoch, msg);
    }

    // ------------------------------------------------------------ the loop

    fn main_loop(&mut self, rx: Receiver<Inbox>) {
        loop {
            #[cfg(test)]
            { let mut t = TEST_LOOP_TURNS.lock().unwrap(); match t.iter_mut().find(|e| e.0 == self.tab_id) { Some(e) => e.1 += 1, None => t.push((self.tab_id, 1)) } }
            self.busy.store(0, Ordering::SeqCst);
            // The browser shows another window of the page than this thread sent, painted from a state that may be old.
            // (Nothing more is sent from there now that this thread is idle.)
            if self.far.as_ref().is_some_and(|f| f.sent()) { self.dirty = true; }
            self.publish_far();
            self.pool_return();
            self.rest_if_due();
            if self.quiet_due.is_some_and(|at| at <= Instant::now()) {
                self.quiet_due = None;
                self.send(FromContent::RasterQuiet);
            }
            let wake = self.sleep_time();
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
                #[cfg(test)]
                let _asleep = Asleep::new(self.tab_id, wake);
                match wake {
                Some(d) => match rx.recv_timeout(d) {
                    // (What arrived is due now, or a little later when more came just before it.)
                    Ok(Inbox::Network) => continue,
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match rx.recv() {
                    Ok(Inbox::Network) => continue,
                    Ok(m) => Some(m),
                    Err(_) => return,
                },
                }
            };
            self.busy.store(now_ms(), Ordering::SeqCst);
            super::hang::task_started();
            let timed_out = first.is_none();
            let mut batch: Vec<Inbox> = first.into_iter().collect();
            while let Ok(m) = rx.try_recv() {
                batch.push(m);
            }
            let t0 = Instant::now();
            let cpu0 = if debug_content() { rabbithole_js::realm::thread_cpu_time() } else { None };
            let mut messages_start = t0;
            // At most one animation frame per turn: scrolling must not
            // start one where this counter has already moved.
            let frames = self.animation_frames();
            let mut scrolls_delivered = false;
            let held = std::mem::take(&mut self.frame_held);
            if self.tick_deferred && !held {
                // Timers held back last turn (a frame went out first) run
                // before anything that arrived since.
                self.tick_deferred = false;
                if self.scrolled_containers.is_empty() {
                    self.tick_if_due(true);
                } else {
                    self.deliver_container_scrolls();
                    scrolls_delivered = true;
                }
                if debug_content() {
                    messages_start = Instant::now();
                }
            }
            for m in coalesce(batch) {
                match m {
                    // (Not through `handle`: waiting changes nothing about the page or its frames.)
                    #[cfg(test)]
                    Inbox::Ui(ToContent::TestIdle { reply, timers }) => self.idle_waiters.push((reply, timers)),
                    Inbox::Ui(msg) => {
                        if matches!(msg, ToContent::PointerDown { .. } | ToContent::PointerUp { .. } | ToContent::Key(_) | ToContent::Text(_) | ToContent::SelectOption { .. } | ToContent::EditField(_) | ToContent::Ime { .. } | ToContent::Touch { .. }) {
                            self.forms.input = true;
                        }
                        if is_user_input(&msg) {
                            self.interacted = true;
                            self.last_input = Instant::now();
                        }
                        self.handle(msg)
                    }
                    Inbox::ContextHandoff(_) => unreachable!("handoffs use the browser forwarder"),
                    Inbox::Load { generation, result } => self.on_load(generation, result),
                    Inbox::Download(req) => self.download(req),
                    Inbox::TilesReady => self.tiles_wake = true,
                    // `next_wakeup` sees what arrived.
                    Inbox::Network => {}
                }
                if self.quit {
                    return;
                }
            }
            self.poll_service_worker_navigation();
            // Every queued scroll step has been applied: the containers get
            // their events and one rendering update, unless a frame already
            // ran in this turn (then in the next one).
            if !self.scrolled_containers.is_empty() && self.animation_frames() == frames {
                self.deliver_container_scrolls();
                scrolls_delivered = true;
            }
            let t1 = Instant::now();
            self.flush_scroll_event();
            let t2 = Instant::now();
            if !held && self.load_scripts_due() && t1 - t0 < SCRIPT_SLICE {
                self.continue_scripts();
            }
            // After a long stretch of event handlers or scripts, paint and
            // send a frame first: due timers run at the start of the next
            // turn, before the messages that arrived meanwhile.
            if held || t0.elapsed() >= SCRIPT_SLICE {
                self.tick_deferred = true;
            } else {
                if !scrolls_delivered || self.animation_frames() == frames {
                    self.tick_if_due(timed_out);
                }
                if timed_out && !self.find.query.is_empty() && self.page.as_ref().and_then(|p| p.find_retry_in()).is_some_and(|d| d.is_zero()) {
                    self.refresh_find(false);
                }
            }
            self.consent_tick();
            self.overlays_tick();
            self.send_session_changes();
            let t3 = Instant::now();
            if !held && t3 - t0 >= LONG_STRETCH {
                self.frame_held = true;
            } else {
                self.flush();
            }
            // Pages of frames that went are parked as well. They wait for a
            // quiet moment, unless none comes: scripts that take frames in
            // and out are busy with something else just then.
            if !self.teardown_more && rabbithole_js::heap::teardown_pending() {
                self.teardown_more = true;
                self.parked_since = Some(Instant::now());
            }
            if self.teardown_more && (self.post_navigation_due.is_some() || self.parked_since.is_none_or(|t| t.elapsed() > PARKED_FRAMES_WAIT)) {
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
            #[cfg(test)]
            self.answer_idle_waiters();
        }
    }

    /// Tests: what is still to be done before the frame the UI has is the last one.
    #[cfg(test)]
    fn not_idle(&self, timers: bool) -> Option<&'static str> {
        let page = self.page.as_ref();
        let shown = self.active && page.is_some();
        // What makes the loop come back at once (a script slice, a deferred tick, and whatever else is
        // added to `next_wakeup`). Without `timers`, not for a timer or frame that is due.
        let timer_due = self.tick_deferred || page.and_then(|p| p.next_script_due()).is_some_and(|due| due <= self.engine.start.elapsed().as_secs_f64() * 1000.0);
        let due_now = self.next_wakeup() == Some(Duration::ZERO) && (timers || !timer_due);
        [
            (due_now, "work due at once"),
            (self.running_scripts.is_some() || self.awaiting_scripts, "scripts"),
            (self.pending.is_some() || self.service_worker_navigation.is_some(), "a navigation"),
            (self.load_phase.is_some() || self.remaining_load_phase().is_some(), "loading (images still in flight)"),
            (self.scroll_event_pending, "a scroll event"),
            (timers && page.is_some_and(|p| p.next_script_due().is_some()), "a timer or an animation frame"),
            (timers && page.is_some_and(|p| p.waits_for_network()), "a result of the network"),
            (shown && self.dirty, "a paint"),
            (shown && self.tiles_wake, "tiles to take in"),
            (shown && self.tiles.pending() > 0, "tiles rastering in the background"),
            (shown && self.tiles.retry_in().is_some(), "margin tiles not started"),
            (shown && self.ahead_on && self.scroll_dir != 0, "the margins after a scroll"),
            (shown && self.scale_anim_until.is_some(), "a scale animation"),
        ]
        .into_iter()
        .find_map(|(left, what)| left.then_some(what))
    }

    #[cfg(test)]
    fn answer_idle_waiters(&mut self) {
        // (Work of the loop itself, not of a turn: no turn would follow to answer again.)
        if !self.idle_waiters.is_empty() {
            self.far_due = Instant::now();
            self.publish_far();
        }
        for (reply, timers) in std::mem::take(&mut self.idle_waiters) {
            let left = self.not_idle(timers);
            if reply.send(left.map_or(Ok(()), Err)).is_ok() && left.is_some() {
                self.idle_waiters.push((reply, timers));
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

    /// Give memory the page freed (frames removed, collections, other
    /// threads' cached blocks) back to the OS once enough of it piled up:
    /// the allocator decides (see `pool_return_tick`); this only logs.
    fn pool_return(&mut self) {
        let tab = self.tab_id;
        let since = Instant::now();
        rabbithole_js::alloc::pool_return_tick(move |st, took| {
            crate::gui::memlog::log_line(&format!("pool-return tab={tab} reclaim={st:?} in {took:?} (background, {:?} after the request)", since.elapsed()));
            crate::gui::memlog::purge();
        });
    }

    /// Start the allocator's background reclaim; when another one is
    /// running, ask for it again once that ends (`reclaim_retry`).
    fn start_reclaim(&mut self, what: &'static str, since: Instant) -> bool {
        let tab = self.tab_id;
        let done = move |st: rabbithole_js::alloc::ReclaimStats, took: Duration| {
            #[cfg(test)]
            TEST_RECLAIMED.lock().unwrap().push((tab, what));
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
        // (Without a navigation no reclaim follows to take it: a removed
        // frame's memory is for the page to use again.)
        rabbithole_js::alloc::quarantine_frees(self.post_navigation_due.is_some());
        self.teardown_more = rabbithole_js::heap::teardown_step(Instant::now() + step);
        rabbithole_js::alloc::quarantine_frees(false);
        if !self.teardown_more {
            self.parked_since = None;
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
            Some(p) => settle_step(p.since.elapsed(), self.last_input.elapsed(), self.gc_more, self.load_scripts_due() || self.tick_deferred || self.frame_held || self.teardown_more),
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

    /// An embedded document that is not shown (far from the viewport, or its
    /// tab is in the background) stops animation frames and batches timers.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn apply_offscreen(&mut self) {
        // A hidden embedded document is throttled even before the browser's own
        // throttle message arrives (it follows SetActive on the same route).
        // A hidden top-level tab is throttled the same way (unless RH_BG_THROTTLE=0).
        let hidden_tab = !self.active && bg_throttle_on();
        let offscreen = (self.config.embedding.is_some() && (self.throttled || !self.active)) || hidden_tab;
        let Some(page) = self.page.as_mut() else { return };
        page.set_offscreen(offscreen);
        if hidden_tab != self.page_hidden {
            self.page_hidden = hidden_tab;
            let out = self.engine.set_page_visibility(page, hidden_tab);
            self.apply_outcome(out);
        } else if hidden_tab {
            // A page loaded while hidden starts out hidden (no event).
            let _ = self.engine.set_page_visibility(page, true);
        }
    }

    /// [`Self::next_wakeup`] when the loop goes to sleep. A sleep longer than
    /// [`NETWORK_REST`] ends with the next result of the network, a shorter
    /// one does not. When results have arrived since the last tick, that holds
    /// for the whole [`NETWORK_BATCH`] they may wait for: a burst takes one
    /// message for each delivery and not one for each result.
    fn sleep_time(&self) -> Option<Duration> {
        let wait = self.next_wakeup();
        let rest = if self.network.arrivals() != self.network_seen { NETWORK_BATCH } else { NETWORK_REST };
        // (A script of the load that waits for its modules goes on at once.)
        if wait.is_some_and(|d| d <= rest) && !self.page.as_ref().is_some_and(Page::waits_for_script) {
            return wait;
        }
        // From here on a result sends a message. One that came before it is
        // seen by the second look.
        self.network.listen();
        self.next_wakeup()
    }

    /// How long to wait for messages before running timers.
    fn next_wakeup(&self) -> Option<Duration> {
        if self.load_scripts_due() || self.tick_deferred || self.frame_held || (!self.scrolled_containers.is_empty() && self.page.is_some()) {
            return Some(Duration::ZERO);
        }
        let mut wait: Option<f64> = self.service_worker_navigation.as_ref().map(|navigation| {
            let now = self.engine.start.elapsed().as_secs_f64() * 1000.0;
            (navigation.next_due(now) - now).max(0.0)
        });
        if let Some(due) = self.forms.due {
            let left = due.saturating_duration_since(Instant::now()).as_secs_f64() * 1000.0;
            wait = Some(wait.map_or(left, |w| w.min(left)));
        }
        if let Some(t) = self.scale_anim_until.filter(|_| self.active) {
            let left = t.saturating_duration_since(Instant::now()).as_secs_f64() * 1000.0;
            wait = Some(wait.map_or(left, |w| w.min(left)));
        }
        if let Some(due) = self.page.as_ref().and_then(|p| p.next_script_due()) {
            let now = self.engine.start.elapsed().as_secs_f64() * 1000.0;
            let left = (due - now).max(0.0);
            wait = Some(wait.map(|w| w.min(left)).unwrap_or(left));
        }
        if let Some(next) = self.consent.as_ref().and_then(|d| d.next).filter(|_| !self.awaiting_scripts && self.running_scripts.is_none()) {
            let left = next.saturating_duration_since(Instant::now()).as_secs_f64() * 1000.0;
            wait = Some(wait.map(|w| w.min(left)).unwrap_or(left));
        }
        if let Some(at) = self.overlays_due() {
            let ms = at.saturating_duration_since(Instant::now()).as_secs_f64() * 1000.0;
            wait = Some(wait.map(|w| w.min(ms)).unwrap_or(ms));
        }
        if let Some(at) = self.quiet_due {
            let ms = at.saturating_duration_since(Instant::now()).as_secs_f64() * 1000.0 + 1.0;
            wait = Some(wait.map(|w| w.min(ms)).unwrap_or(ms));
        }
        if let Some((_, since)) = self.reclaim_retry {
            // Another tab's reclaim is running, and does not wake this one.
            let ms = since.elapsed().clamp(RECLAIM_LOOK, RECLAIM_LOOK_MOST).as_secs_f64() * 1000.0;
            wait = Some(wait.map(|w| w.min(ms)).unwrap_or(ms));
        }
        if let Some(d) = rabbithole_js::alloc::pool_return_due() {
            let ms = d.as_secs_f64() * 1000.0;
            wait = Some(wait.map(|w| w.min(ms)).unwrap_or(ms));
        }
        if let Some(at) = self.rest_due {
            let ms = at.saturating_duration_since(Instant::now()).as_secs_f64() * 1000.0 + 1.0;
            wait = Some(wait.map(|w| w.min(ms)).unwrap_or(ms));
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
        if let Some(d) = self.tiles.retry_in().filter(|_| self.active && self.page.is_some()) {
            // The list has changed lately: come back when it has been quiet long enough to rasterize the margin.
            let ms = d.as_secs_f64() * 1000.0;
            wait = Some(wait.map(|w| w.min(ms)).unwrap_or(ms));
        }
        if let Some(d) = self.zoom.quiet_in().filter(|_| self.active && self.page.is_some()) {
            let ms = d.as_secs_f64() * 1000.0;
            wait = Some(wait.map(|w| w.min(ms)).unwrap_or(ms));
        }
        if self.ahead_on && self.scroll_dir != 0 && self.active && self.page.is_some() {
            // Come back when the scroll has ended, to prepaint the margins of a page at rest.
            let ms = SCROLL_DIR_TTL.saturating_sub(self.scroll_dir_at.elapsed()).as_secs_f64() * 1000.0 + 1.0;
            wait = Some(wait.map(|w| w.min(ms)).unwrap_or(ms));
        }
        if self.videos_put_off && self.active {
            let ms = VIDEO_REST.saturating_sub(self.scroll_dir_at.elapsed()).as_secs_f64() * 1000.0 + 1.0;
            wait = Some(wait.map(|w| w.min(ms)).unwrap_or(ms));
        }
        // A search has a change in skipped contents to read later.
        if let Some(d) = self.page.as_ref().filter(|_| !self.find.query.is_empty()).and_then(|p| p.find_retry_in()) {
            let ms = d.as_secs_f64() * 1000.0;
            wait = Some(wait.map(|w| w.min(ms)).unwrap_or(ms));
        }
        if self.far_next.is_some() && self.active && !self.dirty {
            let ms = self.far_due.saturating_duration_since(Instant::now()).as_secs_f64() * 1000.0;
            wait = Some(wait.map(|w| w.min(ms)).unwrap_or(ms));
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
        // A tab nobody sees paints nothing: its animations step at the throttled rate.
        if !self.active && !anim_throttle_off() { page.anim.throttle_ms = ANIM_QUIET_MS; }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        let embedded = self.config.embedding.is_some();
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
        let embedded = false;
        page.anim.pace_ms = anim_pace_ms(embedded, self.interacted, embed_anim_fps());
        // A tick that only sends layer properties costs no raster, so nothing slows it: cap it at the UI's frame rate.
        if self.compositor && self.anim_follow.is_some() {
            page.anim.pace_ms = page.anim.pace_ms.max(1000.0 / 60.0);
        }
        self.network_seen = self.network.arrivals();
        let out = self.engine.tick(page);
        self.apply_outcome(out);
        if st.is_some() {
            scrollstats::count(Stat::TickN);
        }
        scrollstats::end(Stat::TickUs, st);
    }

    /// Scroll what is under viewport point (x, y) by (dx, dy); when nothing
    /// there can move, the UI scrolls the page instead (`ScrollBy`).
    fn scroll_under(&mut self, x: f32, y: f32, dx: f32, dy: f32, precise: bool, input: ScrollInput) {
        let step = self.page.as_mut().map_or(ScrollStep::Free, |page| self.engine.user_scroll_step(page, (x, y), dx, dy, input));
        match step {
            ScrollStep::Moved(container) => {
                self.dirty = true;
                // The container fires `scroll` in the next rendering update,
                // once however many steps were queued.
                if let Some(node) = container.filter(|n| !self.scrolled_containers.contains(n)) {
                    self.scrolled_containers.push(node);
                }
            }
            ScrollStep::Kept => {}
            ScrollStep::Free => self.send(FromContent::ScrollBy { dx, dy, precise }),
        }
    }

    fn animation_frames(&self) -> u64 {
        self.page.as_ref().map_or(0, |p| p.animation_frame_serial())
    }

    /// The rendering update owed to scrolled containers: one `scroll` event
    /// (not bubbling) each, then their IntersectionObservers re-check.
    fn deliver_container_scrolls(&mut self) {
        // Taken first: a handler that scrolls again is served by a later turn.
        for node in std::mem::take(&mut self.scrolled_containers) {
            if self.page.as_ref().is_some_and(|p| p.doc.is_connected(node)) {
                self.dispatch_to(node, "scroll", EventInit::simple(false, false));
            }
        }
        self.after_script_activity();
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
        // A meta edited by script takes effect before the next picture,
        // even in a hidden tab or when JavaScript did not read geometry.
        if self.view.viewport_meta.is_some() {
            self.resize(self.view);
        }
        if let Some(text) = self.engine.take_script_copy() {
            self.send(FromContent::Clipboard(text));
        }
        self.sync_form_state();
        let Some(page) = self.page.as_mut() else { return };
        let (scroll_lock_x, scroll_lock_y) = self.engine.viewport_scroll_lock(page);
        let overscroll_kept = self.engine.overscroll_kept(page);
        let closable = self.engine.has_close_target(page);
        let lines = page.take_console();
        let favicon = page.favicon();
        let key_listeners = page.script.host.as_ref().map(|h| h.any_listener_for("keydown") || h.any_listener_for("keyup") || h.any_listener_for("keypress")).unwrap_or(false);
        let (wheel_listeners, wheel_blocking) = self.engine.wheel_listeners(page);
        let (touch_blocking, touch_listeners) = self.engine.touch_listeners(page);
        let touch_blocking = touch_blocking || self.engine.uses_touch_action(page);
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
        let media = page.media_active();
        let (typed, audible) = (page.holds_user_entry(), page.media_audible());
        if !fullscreen {
            rabbithole_engine::script::clear_orientation_lock();
            rabbithole_engine::script::clear_keyboard_lock();
        }
        let orientation = if fullscreen { OrientationLock::parse(rabbithole_engine::script::orientation_lock().as_deref()) } else { OrientationLock::None };
        let console_lines = lines;
        let (zoom, manual_scroll) = (self.engine.pinch_zoom_limits(page), page.manual_scroll_restoration);
        let wide_viewport = page.wide_viewport();
        let overlays_removed = self.engine.overlays_removed(page);
        if overlays_removed && (touch_blocking || wheel_blocking) { page.note_overlay_listeners(); }
        let state = PageState {
            editing: self.edit.is_some(), key_listeners, focused: self.focus.is_some() || frame_focus,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            focus_control: self.embedded_control(),
            has_selection: self.has_selection(), wheel_listeners, wheel_blocking, touch_blocking, touch_listeners, scroll_lock_x, scroll_lock_y, overscroll_kept,
            inner_scroll_target, blocked: self.blocked_here(), fullscreen, media, orientation,
            keyboard_lock: fullscreen && rabbithole_engine::script::keyboard_lock(),
            typed, audible,
            zoom_max: zoom.max,
            zoom_min: zoom.min,
            zoom_initial: zoom.initial,
            zoom_layout: zoom.layout,
            wide_viewport,
            manual_scroll,
            overlays_removed,
            double_tap: !zoom.for_phones,
            closable,
        };
        if !console_lines.is_empty() {
            self.send(FromContent::Console(console_lines));
        }
        if state != self.sent_state {
            self.sent_state = state;
            self.send(FromContent::State(state));
        }
        self.report_text_field();
        let fav = favicon.as_ref().map(|f| Arc::as_ptr(f) as usize).unwrap_or(0);
        if fav != self.sent_favicon {
            self.sent_favicon = fav;
            self.send(FromContent::Favicon(favicon));
        }
        if matches!(self.load_phase, Some("Loading images" | "Loading")) && self.remaining_load_phase().is_none() {
            self.load_phase = None;
            // (The loading line is the navigation's now.)
            if !self.navigating() { self.send(FromContent::Loading { load: self.document_load, phase: None }); }
        }
        if self.active && self.scale_anim_until.is_some_and(|t| Instant::now() >= t) {
            self.dirty = true;
        }
        self.complete_detail();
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
        // A resize handler or an observer can edit the meta again. Process
        // that change next turn instead of painting with mismatched scales
        // or dispatching resize recursively.
        if self.view.viewport_meta.is_some() && self.page.as_ref().is_some_and(|page| self.view.for_page(page) != self.view) {
            self.tick_deferred = true;
            return;
        }
        // A hidden owner still has live child contexts. Active paints
        // sample after preparing the display list for that raster.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if !self.active || !self.dirty {
            self.sync_remote_frames();
        }
        self.settle_scroll();
        // A listener added or removed changes no pixel: the frame with the
        // new touch areas still has to go out.
        if !self.dirty && self.active && self.painted.is_some()
            && self.page.as_ref().is_some_and(|p| self.engine.touch_areas(p) != self.sent_touch_areas)
        {
            (self.dirty, self.last_sent, self.anim_follow) = (true, None, None);
        }
        if self.dirty && self.active && self.page.is_some() {
            self.tiles_wake = false;
            self.paint();
        } else if (self.tiles_wake || self.tiles.retry_in().is_some_and(|d| d.is_zero())) && self.active && self.page.is_some() {
            // Tiles the background rastered: a paint takes them in and sends them.
            self.tiles_wake = false;
            self.paint();
        }
    }

    // ------------------------------------------------------------ messages

    fn handle(&mut self, msg: ToContent) {
        if msg.is_load() {
            // In this process the worker reads the registry's own channel.
            // Across IPC the browser's forwarder counts the order instead.
            if msg.context_load() {
                if let Some(loads) = self.config.window_context.as_ref().and_then(|b| b.loads.as_ref()) {
                    loads.context_sent(self.loads);
                }
            }
            self.loads = self.loads.wrapping_add(1);
            self.send(FromContent::LoadSeen(self.loads));
        }
        // Whatever the UI asked, it gets a fresh frame for the next paint.
        self.last_sent = None;
        // (A pointer that moves without changing the page leaves its animated layers to the compositor.)
        if !matches!(msg, ToContent::PointerMove { .. } | ToContent::PointerLeave { .. }) {
            self.anim_follow = None;
        }
        // Input and navigation end the throttling of animations at once.
        if matches!(msg, ToContent::Scroll { .. } | ToContent::PointerMove { .. } | ToContent::PointerLeave { .. } | ToContent::PointerDown { .. }
            | ToContent::PointerUp { .. } | ToContent::Wheel { .. } | ToContent::TouchScroll { .. } | ToContent::Touch { .. }
            | ToContent::TouchPointerCancel { .. } | ToContent::Key(_) | ToContent::Text(_)
            | ToContent::Find(_) | ToContent::FindStep(_) | ToContent::SelectOption { .. } | ToContent::EditField(_) | ToContent::Ime { .. } | ToContent::Resize(_) | ToContent::SetActive(_)
            | ToContent::Navigate { .. } | ToContent::LoadHtml { .. } | ToContent::TraverseSameDocument(_) | ToContent::Eval(_)) {
            self.quiet_paints = 0;
            if let Some(page) = self.page.as_mut() { page.anim.throttle_ms = 0.0; }
        }
        match msg {
            ToContent::Compositor(on) => {
                let on = on || fake_compositor();
                if self.compositor != on {
                    self.compositor = on;
                    // The animated layers appear or go away: paint the page again.
                    self.drop_paint_cache();
                    self.layer_tiles.reset();
                }
            }
            ToContent::Navigate { request, push_history } => self.navigate(request, push_history),
            ToContent::RestoreForm { url, controls } => self.forms.incoming = Some((url, controls)),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::Throttle(on) => {
                self.throttled = on;
                self.apply_offscreen();
            }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::RemoteLoaded { id, navigation, document } => {
                let Some(page) = self.page.as_mut() else { return };
                let out = self.engine.remote_document_loaded(page, id, navigation, document);
                self.apply_outcome(out);
            }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::FrameGrant(features) => self.engine.set_remote_grant(features),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::RemoteFullscreen { id, navigation, on } => {
                let Some(page) = self.page.as_mut() else { return };
                if self.engine.set_remote_frame_fullscreen(page, id, navigation, on) {
                    self.dirty = true;
                    self.after_script_activity();
                }
            }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::RemoteSiblings { origin, peers } => self.engine.set_remote_siblings(origin, peers),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::RemoteMessage { message, origin } => {
                let Some(page) = self.page.as_mut() else { return };
                let out = self.engine.deliver_remote_message(page, message, origin);
                self.apply_outcome(out);
            }
            ToContent::ContextNavigate { id, ticket, request, replace, blank, javascript_origin } => {
                let Some(binding) = self.config.window_context.clone().filter(|binding| binding.id == id) else { return };
                if !binding.acknowledge(ticket) { return; }
                if blank.is_some() {
                    self.generation += 1;
                    self.service_worker_navigation = None;
                    self.navigation_client = None;
                    self.pending = None;
                    if !binding.prepare_blank(ticket) { return; }
                    self.show_html("<!doctype html><html><head></head><body></body></html>", request.url, !replace);
                } else {
                    // The owner already checked scheme/familiarity and bounded
                    // this command. Avoid moving large URLs into the UI queue.
                    if request.url.scheme == "javascript" {
                        if javascript_origin.is_some() && binding.allow_javascript(ticket) { self.handle(ToContent::JavascriptUrl(request.url)); }
                    }
                    else { self.send(FromContent::Loading { load: self.loads, phase: Some("Loading") }); self.navigate(request, !replace); }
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
                self.committing = EntrySource::default();
                self.show_html(&html, url, push_history);
            }
            ToContent::TraverseSameDocument(url) => self.traverse_same_document(url),
            ToContent::Stop => {
                self.document_load = self.loads;
                self.service_worker_navigation = None;
                self.navigation_client = None;
                let navigating = self.pending.take().is_some();
                if navigating || self.awaiting_scripts || self.load_phase.is_some() {
                    self.generation += 1;
                    // (What a navigation held back is stopped with it.)
                    // (So are the scripts still to come.)
                    if navigating || self.page.as_ref().is_some_and(Page::waits_for_script) { self.running_scripts = None; }
                    self.awaiting_scripts = false;
                    if self.running_scripts.is_none() {
                        if let Some(page) = self.page.as_mut() { self.engine.stop_page_scripts(page); }
                    }
                    self.load_phase = None;
                    self.send(FromContent::Loading { load: self.document_load, phase: None });
                    self.send(FromContent::Status("Stopped".into()));
                }
            }
            ToContent::TrimMemory => self.trim_memory(),
            ToContent::Settle => self.request_settle(),
            ToContent::MemReport(label) => self.mem_report(label),
            ToContent::ForgetStorage => {
                for store in [&self.engine.local_storage, &self.engine.session_storage] {
                    if let Ok(mut store) = store.lock() { store.forget(); }
                }
            }
            ToContent::Resize(view) => self.resize(view),
            ToContent::VisualViewport { scale, x, y, pinching } => self.on_visual_viewport(crate::gui::visual::Visual { scale, x, y }, pinching),
            ToContent::Sharpen { scale, seen } => self.on_sharpen(scale, seen),
            ToContent::BlockAt { x, y } => {
                let block = self.page.as_ref().and_then(|p| p.block_at_viewport(x, y));
                self.send(FromContent::BlockAt(block));
            }
            ToContent::SetActive(active) => {
                self.returning = active && (self.returning || !self.active && self.page.is_some() && release_hidden_raster_on(self.tab_id));
                self.active = active;
                rabbithole_engine::script::set_page_hidden(!active);
                if !active {
                    self.send_form_state(true);
                    self.reset_scale_tracking();
                }
                self.apply_offscreen();
                if !active {
                    // What the hidden tab gives up below stays resident in the
                    // allocator (S8 idle renderers held ~20 MB free) until a purge.
                    crate::gui::memlog::purge_later();
                }
                if active {
                    self.dirty = true;
                }
                self.rest_due = (!active && release_hidden_raster_on(self.tab_id)).then(|| Instant::now() + REST_AFTER);
                // The Android browser already owns a snapshot of the last
                // frame. Keep the document alive, but not a second raster
                // cache (paint canvas, tile pool, layer tiles) in each hidden
                // process. SetActive(true) repaints everything.
                if !active && release_hidden_raster_on(self.tab_id) {
                    #[cfg(test)]
                    let held = self.tiles.bytes();
                    self.release_raster();
                    #[cfg(test)]
                    {
                        let mut all = TEST_RETAINED.lock().unwrap();
                        all.retain(|e| e.0 != self.tab_id);
                        all.push((self.tab_id, held, self.tiles.bytes(), self.layer_tiles.pixel_bytes()));
                    }
                    self.send(FromContent::RasterReleased);
                    // The freed pages go back to the OS a moment from now, off this thread.
                    crate::gui::memlog::purge_later();
                }
            }
            ToContent::Scroll { x, y } => self.on_ui_scroll(x, y),
            ToContent::ScrollHeld(held) => {
                if !held { self.flung = false; }
                if let Some(page) = self.page.as_mut() { self.engine.hold_user_scroll(page, held); }
            }
            ToContent::ScrollFling { dx, dy } => {
                self.flung = (dx, dy) != (0.0, 0.0) && self.page.as_mut().is_some_and(|page| self.engine.fling_user_scroll(page, dx, dy));
            }
            ToContent::TouchScroll { .. } if self.flung => {}
            ToContent::PointerMove { x, y, mods } => self.pointer_move(x, y, mods),
            ToContent::PointerLeave { mods } => self.pointer_leave(mods),
            ToContent::PointerDown { x, y, button, mods, click_count } => self.pointer_down(x, y, button, mods, click_count),
            ToContent::PointerUp { x, y, button, mods, inside } => self.pointer_up(x, y, button, mods, inside),
            ToContent::Wheel { x, y, dx, dy, mods, scrolled: ui_scrolled, precise } => {
                // Scripts see the wheel first and may cancel the scroll
                // (custom zoom / pan widgets, carousels, maps).
                let prevented = self.page_op(|engine, page| engine.wheel(page, x, y, dx, dy, mods)).unwrap_or(false);
                if prevented || ui_scrolled {
                    return;
                }
                self.scroll_under(x, y, dx, dy, precise, ScrollInput::Wheel);
            }
            ToContent::TouchScroll { x, y, dx, dy } => self.scroll_under(x, y, dx, dy, false, ScrollInput::Touch),
            ToContent::Touch { seq, phase, id, x, y, mods, cancelable } => self.touch(seq, phase, id, x, y, mods, cancelable),
            ToContent::TouchPointerCancel { id, mods } => {
                self.page_op(|engine, page| ((), engine.touch_pointer_cancel(page, id, mods)));
            }
            #[cfg(test)]
            ToContent::TestTouchCompat => {
                if let Some(page) = self.page.as_mut() { page.pointer.touch_compat = true; }
            }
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
            ToContent::CloseRequest => { self.close_top(); }
            ToContent::ExitFullscreen => {
                if self.page.as_mut().is_some_and(|p| p.exit_fullscreen_all()) {
                    // Said now: a press that waits behind this may cover the
                    // window again before the next report.
                    if self.sent_state.fullscreen {
                        (self.sent_state.fullscreen, self.sent_state.keyboard_lock, self.sent_state.orientation) = (false, false, OrientationLock::None);
                        self.send(FromContent::State(self.sent_state));
                    }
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
            ToContent::EditField(edit) => self.field_edit(edit),
            ToContent::Ime { field, session, n, edit } => {
                self.ime_seen = (session, n);
                // (Meant for a field that lost the focus since: for nobody.)
                if self.text_field.as_ref().is_some_and(|(_, known)| known.field == field) { self.ime_edit(&edit); }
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
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::FormRefused(form) => self.form_refused(&form),
            ToContent::ShortcutLinks => {
                if let Some(page) = self.page.as_ref() {
                    let links = crate::gui::shortcut::scan_page(page);
                    self.send(FromContent::ShortcutLinks(links));
                }
            }
            // (The page went while the wish was on its way.)
            ToContent::RemoveOverlays { load, .. } | ToContent::ShowOverlays { load } if load != self.committed_load => {}
            ToContent::RemoveOverlays { ask, anyway, .. } => {
                let removed = self.page.as_mut().map(|page| self.engine.remove_overlays(page, anyway)).unwrap_or_default();
                self.dirty = true;
                if let Some(y) = removed.scroll_to { self.set_scroll(self.scroll.0, y); }
                let done = super::OverlaysDone { hidden: removed.hidden > 0, freed: removed.freed, consent: removed.consent, once: removed.once, left: removed.left };
                // (What says of cookies is for the user to answer each time.)
                let rules = self.page.as_ref().filter(|_| (done.hidden || done.freed) && !done.once).map(|page| self.engine.overlay_rules(page)).unwrap_or_default();
                self.send(FromContent::OverlaysDone { ask, done, rules });
            }
            ToContent::ShowOverlays { .. } => {
                let at = self.page.as_mut().and_then(|page| self.engine.show_overlays(page));
                self.dirty = true;
                if let Some((x, y)) = at { self.set_scroll(x, y); }
            }
            ToContent::ShowText { push_history } => {
                let (u, t) = self.page.as_ref().map(|p| (p.url.to_string(), p.text())).unwrap_or_default();
                let html = pages::text_page(&u, &t);
                self.generation += 1;
                self.service_worker_navigation = None;
                self.navigation_client = None;
                self.pending = None;
                self.committing = EntrySource::default();
                self.show_html(&html, crate::gui::about_page("text"), push_history);
            }
            ToContent::ShowReader { source, push_history, client } => self.show_reader(source, push_history, client),
            ToContent::Settings(s) => self.apply_settings(s),
            ToContent::Theme(dark) => self.apply_theme(dark),
            ToContent::PrintPdf => self.print_pdf(),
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
                let mut req = Request::get(url);
                if let Some(page) = self.page.as_ref() {
                    req = req.with_referer(page.navigation_source_url()).from_client(page.client()).with_referrer_policy(page.referrer_policy);
                }
                self.download(req);
            }
            ToContent::Shutdown => {
                // Closing the tab unloads its document: pagehide/unload
                // handlers and fetchLater() requests get their turn. The
                // script that was running may have been stopped for it.
                rabbithole_js::StopSignal::clear_here();
                let _cap = rabbithole_js::realm::WallDeadlineGuard::new(Instant::now() + super::CLOSE_GRACE);
                if let Some(page) = self.page.as_mut().filter(|page| page.has_scripts()) {
                    self.engine.unload_page(page);
                }
                self.quit = true;
            }
            ToContent::Crash => panic!("deliberate content thread crash"),
            #[cfg(test)]
            ToContent::TestIdle { .. } => unreachable!("taken by the loop"),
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

    fn embedded(&self) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        return self.config.embedding.is_some();
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
        false
    }

    /// The page on screen takes the new preference at once.
    fn apply_theme(&mut self, dark: bool) {
        self.engine.set_prefers_dark(dark);
        let Some(page) = self.page.as_mut() else { return };
        if self.engine.update_color_scheme(page) {
            self.engine.flush_display_list(page);
            self.adopt_anchor_scroll();
            self.dirty = true;
        }
    }

    fn apply_settings(&mut self, s: ContentSettings) {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        let s = if self.config.embedding.as_ref().is_some_and(|e| e.scripts_disabled) {
            ContentSettings { javascript: false, ..s }
        } else { s };
        if !self.embedded() {
            self.apply_theme(s.dark);
        }
        rabbithole_engine::tiles::set_setting(s.tiles);
        self.engine.scripting = s.javascript;
        self.engine.loader.load_scripts = s.javascript;
        self.engine.loader.load_images = s.images;
        self.engine.loader.fetcher.accept_language = s.accept_language.clone();
        let policy_changed = s.consent != self.config.settings.consent;
        let overlays = rabbithole_engine::overlays::Sites::new(&s.overlays);
        if overlays != *self.engine.loader.overlay_sites {
            self.engine.loader.overlay_sites = Arc::new(overlays);
            if let Some(page) = self.page.as_mut() {
                self.engine.overlay_sites_changed(page);
                self.dirty = true;
            }
        }
        self.config.settings = s;
        let current = self.page.as_ref().map(|p| p.url.clone()).or_else(|| self.pending.as_ref().map(|nav| nav.url.clone()));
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

    fn download(&self, req: Request) {
        if let Some(hook) = &self.config.download {
            // The browser process owns the download and its settings.
            hook(req);
            return;
        }
        let sink = self.sink.clone();
        let (tab_id, epoch) = (self.tab_id, self.epoch);
        loader::spawn_download(self.engine.loader.clone(), req, self.download_prefs(), move |d| sink(tab_id, epoch, FromContent::Download(d)));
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

    /// "Print": rasterize the page into A4 pages and send them as a PDF.
    fn print_pdf(&mut self) {
        /// (A message has a limit.)
        const PART: usize = 4 << 20;
        let Some(page) = self.page.as_mut() else { return self.send(FromContent::Pdf { bytes: Vec::new(), pages: Some(0) }) };
        // Everything is printed: no painted-area shortcut, and nothing
        // left out for being far from view.
        self.engine.render_whole_page(page, true);
        page.incr.present_area = None;
        // The caret of a frame is for the screen alone: the next paint draws it again.
        let caret = self.engine.frame_caret.take();
        self.engine.present_everything(page);
        self.engine.frame_caret = caret;
        self.dirty = true;
        let t = Instant::now();
        let pages = crate::gui::pdf::paginate(&page.display_list, &page.fonts, page.viewport.width, page.content_height(), page.background, 2.0);
        let title = if page.title.trim().is_empty() { page.url.to_string() } else { page.title.trim().to_string() };
        let pdf = crate::gui::pdf::write_pdf(&pages, crate::gui::pdf::A4, &title);
        self.engine.render_whole_page(page, false);
        debug_time("print to PDF", t);
        let last = pdf.len().div_ceil(PART) - 1;
        for (i, part) in pdf.chunks(PART).enumerate() {
            self.send(FromContent::Pdf { bytes: part.to_vec(), pages: (i == last).then_some(pages.len() as u32) });
        }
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
        self.engine.loader.fetcher.top_page = Some(url.clone());
        // Images fetched under other rules (the other blocking state, or the
        // start-up fallback list) must not be reused by this page.
        let ready = blocking && rabbithole_engine::net::blocker::engine_ready();
        if self.engine.loader.fetcher.block_trackers != blocking || self.blocker_ready != ready {
            self.engine.loader.clear_image_cache();
        }
        self.blocker_ready = ready;
        self.engine.loader.fetcher.block_trackers = blocking;
        self.blocked_base = self.engine.loader.fetcher.blocked_requests.load(Ordering::Relaxed);
        // Video autoplay follows the top-level site too.
        let autoplay = url.is_http() && !s.autoplay_allowed.is_empty() && s.autoplay_allowed.contains(&rabbithole_engine::net::site_of(&url.host));
        rabbithole_engine::script::set_autoplay_allowed(autoplay);
    }

    fn navigate(&mut self, mut request: Request, push_history: bool) {
        self.forms.navigating();
        self.set_blocking_for(&request.url);
        // Tell the old page it is going away.
        if let Some(page) = self.page.as_mut() {
            if page.has_scripts() {
                let _ = self.engine.dispatch_window_event(page, "beforeunload");
            }
        }
        // It stays, whole, until the answer brings a document: a download or
        // a response without content leaves it as it was.
        self.generation += 1;
        self.service_worker_navigation = None;
        self.navigation_client = None;
        let cancel = CancelToken::new();
        request.cancel = Some(cancel.clone());
        self.pending = Some(PendingNavigation { url: request.url.clone(), push_history, cancel });
        self.committing = EntrySource::of(&request);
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
        match self.engine.begin_service_worker_navigation(request.clone(), self.view.for_navigation().viewport) {
            Ok(Some(navigation)) => {
                self.navigation_initiator = request.client().clone();
                self.service_worker_navigation = Some(navigation);
                return;
            }
            Ok(None) => {},
            Err(error) => { self.on_load(self.generation, LoadResult::Loaded(Err(error.to_string()))); return; }
        }
        self.spawn_navigation_loader(request, None);
    }

    fn poll_service_worker_navigation(&mut self) {
        let Some(mut navigation) = self.service_worker_navigation.take() else { return };
        match self.engine.poll_service_worker_navigation(&mut navigation) {
            std::task::Poll::Pending => {
                let site = self.config.site.as_deref();
                let away = navigation.redirected().filter(|(url, _)| site.is_some_and(|site| crate::gui::ipc::sites::key_for_url(url) != site) || url.leaves_browser());
                let Some((url, referrer_policy)) = away.map(|(url, policy)| (url.clone(), policy)) else {
                    self.service_worker_navigation = Some(navigation);
                    return;
                };
                // The browser goes on with it, in a process for that site.
                let console = navigation.take_console();
                if !console.is_empty() { self.send(FromContent::Console(console)); }
                let pending = self.pending.take();
                if url.leaves_browser() {
                    match (self.config.site.is_some(), pending) {
                        (false, Some(asked)) => {
                            let mut request = Request::get(asked.url.clone());
                            request.leave_browser(&asked.url, &url);
                            self.send(FromContent::Navigate { request, push_history: asked.push_history });
                        }
                        _ => self.send(FromContent::Redirected { load: self.loads, url, referrer_policy }),
                    }
                    self.stay_on_page();
                    return;
                }
                self.send(FromContent::Redirected { load: self.loads, url, referrer_policy });
            }
            std::task::Poll::Ready(Ok(result)) => {
                let console = navigation.take_console();
                if !console.is_empty() { self.send(FromContent::Console(console)); }
                let request = Request::get(result.response.url.clone()).from_client(self.navigation_initiator.clone());
                self.navigation_client = Some((self.generation, result.client));
                self.spawn_navigation_loader(request, Some(result.response));
            }
            std::task::Poll::Ready(Err(error)) => self.on_load(self.generation, LoadResult::Loaded(Err(error.to_string()))),
        }
    }

    fn spawn_navigation_loader(&mut self, mut request: Request, response: Option<rabbithole_engine::net::Response>) {
        let view = self.view.for_navigation();
        let mut loader = self.engine.loader.clone();
        loader.phone_viewport = view.phone();
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.config.embedding.is_some() {
            loader.phone_viewport = None;
        }
        let sink = self.sink.clone();
        let (tab_id, epoch) = (self.tab_id, self.epoch);
        // (With a process of its own the browser watches the redirects.)
        if crate::gui::app_links::ON && self.config.site.is_none() && request.redirect_handoff.is_none() {
            let (sink, push_history) = (sink.clone(), self.pending.as_ref().is_none_or(|nav| nav.push_history));
            request.redirect_handoff = Some(rabbithole_engine::net::RedirectHandoff(Arc::new(move |next| {
                let app = next.request.url.leaves_browser();
                if app { sink(tab_id, epoch, FromContent::Navigate { request: next.request.clone(), push_history }); }
                app
            })));
        }
        let job = LoadJob {
            loader,
            request,
            response,
            viewport: view.viewport,
            downloads: self.download_prefs(),
            download_hook: self.config.download.clone(),
        };
        let generation = self.generation;
        let tx = self.tx.clone();
        loader::spawn(
            job,
            move |result| {
                let _ = tx.send(Inbox::Load { generation, result });
            },
            move |d| sink(tab_id, epoch, FromContent::Download(d)),
        );
    }

    /// The new order kept the page. Its remaining work now belongs to that
    /// order, including any script sources still on the way.
    fn stay_on_page(&mut self) {
        self.document_load = self.loads;
        self.send(FromContent::NoDocument { load: self.loads });
        self.send(FromContent::Loading { load: self.document_load, phase: self.load_phase });
    }

    fn on_load(&mut self, generation: u64, result: LoadResult) {
        let current = if matches!(result, LoadResult::Scripts(_) | LoadResult::Script(_)) { self.document_generation } else { self.generation };
        if generation != current {
            return; // stale (stopped or superseded)
        }
        match result {
            LoadResult::Loaded(Ok(LoadOutcome::Page(mut loaded))) => {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                if !self.engine.allows_remote_response(&loaded) {
                    self.reject_embedding();
                    return;
                }
                let push = self.pending.take().map(|nav| nav.push_history).unwrap_or(true);
                self.leave_page();
                self.begin_view();
                loaded.resize_phone(self.view.phone());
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
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            LoadResult::Loaded(Ok(LoadOutcome::NoContent)) if self.config.embedding.is_some() => {
                // (The frame's process has nothing else to show.)
                let (url, push) = self.pending.take().map(|nav| (nav.url.clone(), nav.push_history)).unwrap_or_else(|| (crate::gui::about_url(), true));
                self.show_html("<!doctype html>", url, push);
            }
            LoadResult::Loaded(Ok(outcome @ (LoadOutcome::Download | LoadOutcome::NoContent))) => {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                if self.config.embedding.is_some() {
                    self.reject_embedding();
                    return;
                }
                self.navigation_client = None;
                let url = self.pending.take().map(|nav| nav.url.to_string()).unwrap_or_default();
                self.stay_on_page();
                if matches!(outcome, LoadOutcome::Download) { self.send(FromContent::Status(format!("Downloading {url}"))); }
            }
            LoadResult::Loaded(Err(e)) if self.config.embedding.is_none()
                && (e.contains(loader::LEFT_MARKER) || self.config.site.is_none() && e.contains(rabbithole_engine::net::REDIRECT_HANDED_OFF)) => {
                // The browser asks the user about another program.
                self.navigation_client = None;
                self.pending = None;
                self.stay_on_page();
            }
            LoadResult::Loaded(Err(e)) if e.contains(loader::MOVED_MARKER) => {
                // The browser moved this navigation to another process: it
                // is not an error and shows nothing here (the UI replaces
                // this content).
                self.navigation_client = None;
                self.pending = None;
            }
            LoadResult::Loaded(Err(e)) if self.config.embedding.is_none() && RefusedForm::parse(&e).is_some() => {
                self.navigation_client = None;
                self.pending = None;
                self.stay_on_page();
                if let Some(form) = RefusedForm::parse(&e) { self.form_refused(&form); }
            }
            LoadResult::Loaded(Err(e)) => {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                if self.config.embedding.is_some() {
                    self.reject_embedding();
                    return;
                }
                self.navigation_client = None;
                let (url, push) = self.pending.take().map(|nav| (nav.url.clone(), nav.push_history)).unwrap_or_else(|| (crate::gui::about_url(), true));
                let html = pages::error_page(&url.to_string(), &e);
                self.show_html(&html, url, push);
            }
            LoadResult::Scripts(scripts) => {
                if !self.awaiting_scripts {
                    return;
                }
                self.awaiting_scripts = false;
                self.load_phase = Some("Running scripts");
                if !self.navigating() { self.send(FromContent::Loading { load: self.document_load, phase: self.load_phase }); }
                let Some(page) = self.page.as_mut() else { return };
                page.scripts = scripts;
                self.engine.start_page_load_scripts(page);
                self.running_scripts = Some(Instant::now());
                self.continue_scripts();
            }
            LoadResult::Script(script) => {
                // (None: the load was stopped.)
                if self.running_scripts.is_none() { return; }
                let Some(page) = self.page.as_mut() else { return };
                self.engine.script_arrived(page, *script);
                // The loop runs it, if its turn has come.
            }
        }
    }

    /// A navigation waits for its answer.
    fn navigating(&self) -> bool {
        self.pending.is_some() || self.service_worker_navigation.is_some()
    }

    /// Load-time scripts are to run now: not those of a page that is about to
    /// be left, unless it stays after all, and not while the next is to come.
    fn load_scripts_due(&self) -> bool {
        self.running_scripts.is_some() && !self.navigating() && !self.page.as_ref().is_some_and(Page::waits_for_script)
    }

    /// Another document takes the place of this one.
    fn leave_page(&mut self) {
        self.send_form_state(true);
        if let Some(page) = self.page.as_mut().filter(|page| page.has_scripts()) {
            self.engine.unload_page(page);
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
        self.send(FromContent::Loading { load: self.document_load, phase: self.load_phase });
        if self.scroll == (0.0, 0.0) {
            if let Some(f) = self.page.as_ref().and_then(|p| p.url.fragment.clone()) {
                self.scroll_to_fragment(&f);
            }
        }
        self.apply_outcome(out);
    }

    /// Show generated HTML (internal and error pages).
    fn show_html(&mut self, html: &str, url: Url, push_history: bool) {
        self.leave_page();
        self.begin_view();
        let page = self.engine.load_html(html, url, self.view.viewport);
        self.awaiting_scripts = false;
        self.install(page, push_history);
        let out = self.take_load_outcome();
        self.update_title();
        self.send(FromContent::Loading { load: self.document_load, phase: None });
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

    /// Forget which images were being scaled (hidden tab, new page): nothing is due, and the next paint
    /// is at full quality.
    fn reset_scale_tracking(&mut self) {
        if self.fast_images_active {
            self.cache = None;
            self.layer_cache.clear();
            self.backdrop_cache.clear();
            self.tiles.reset();
            self.layer_tiles.reset();
        }
        self.fast_images_active = false;
        self.scale_anim_until = None;
        self.image_sizes.clear();
        self.image_counts.clear();
    }

    /// Forget what this tab rastered: the paint caches, the base tile pool,
    /// the tiles of the raster layers and the engine's record of the last
    /// canvas. Nothing here is shared with the browser: a frame already sent
    /// owns its own `Arc`s of the pixels (freed when it is dropped) and the
    /// browser shows its own snapshot. The page is dirty, the engine has no
    /// canvas to patch and the tile stores are empty, so the next paint
    /// rasters everything from the display list.
    fn release_raster(&mut self) {
        self.drop_paint_cache();
        self.tiles.reset();
        self.layer_tiles.reset();
        self.zoom.detail.clear();
        if let Some(page) = self.page.as_mut() {
            page.incr.forget_canvas();
        }
    }

    fn drop_paint_cache(&mut self) {
        self.forget_far();
        self.anim_follow = None;
        self.reset_scale_tracking();
        self.cache = None;
        self.layer_cache.clear();
        self.backdrop_cache.clear();
        self.painted = None;
        self.dirty = true;
    }

    fn forget_far(&mut self) {
        self.far_rows = None;
        self.far_next = None;
        self.far_due = Instant::now();
        if let Some(far) = &self.far { far.clear(); }
    }

    /// Give `far` the page as it was last painted.
    fn publish_far(&mut self) {
        if self.far_next.is_none() || self.dirty || Instant::now() < self.far_due { return; }
        let (Some(next), Some(page), Some(far)) = (self.far_next.take(), self.page.as_ref(), self.far.as_ref()) else { return };
        let list = &page.display_list;
        // (Another list: the paint that shows it leaves its own state.)
        if next.items != (list.items.as_ptr() as usize, list.items.len()) { return; }
        let t = Instant::now();
        let sticky: Vec<usize> = list.sticky.iter().map(|p| p.item).filter(|&i| i < next.base_end).collect();
        let source = super::far::Source {
            source: self.tiles.far_source(&list.items[..next.base_end], &sticky, &page.fonts, (next.scale, next.background), (next.x, next.width), next.rows),
            layers: self.layer_tiles.far_sources(&next.frames, next.scale, &page.fonts, rabbithole_engine::layout::paint::TileRect::new(next.x, next.rows.0, next.width, (next.rows.1 - next.rows.0).max(1) as u32)),
            kinds: next.frames.iter().map(|f| f.kind).collect(),
            rows: next.rows,
        };
        far.publish(source);
        self.far_rows = Some(next.rows);
        self.far_layers = next.layers;
        // A page that changes all the time gives this a small part of its time.
        let rest = t.elapsed() * FAR_REST;
        self.far_due = Instant::now() + if far.scrolling() { rest } else { rest.max(FAR_IDLE) };
    }

    /// The page has been hidden for a while: the pixels of images away from the
    /// screen go (the encoded bytes stay), and what scripts left since the
    /// load is collected in idle steps and handed back.
    fn rest_if_due(&mut self) {
        if self.active || !self.rest_due.is_some_and(|at| at <= Instant::now()) { return; }
        if self.load_phase.is_some() || self.awaiting_scripts || self.running_scripts.is_some() {
            self.rest_due = Some(Instant::now() + REST_AFTER);
            return;
        }
        self.rest_due = None;
        let Some(page) = self.page.as_mut() else { return };
        self.engine.rest_images(page, true);
        self.resting = true;
        self.request_settle();
    }

    /// The collection runs in idle steps of the main loop and the allocator
    /// reclaim follows once it is done and the user has been quiet (see
    /// `finish_settle`).
    fn request_settle(&mut self) {
        let t = Instant::now();
        if let Some(page) = self.page.as_mut() {
            self.engine.request_idle_gc(page);
        }
        self.gc_more = true;
        self.settle_pending = Some(SettlePending { since: t, request: t.elapsed() });
    }

    /// Free what can be rebuilt: paint caches, shared images no page holds,
    /// script garbage, and the allocator's free lists.
    fn trim_memory(&mut self) {
        // Background state: finish the old pages' teardown now.
        rabbithole_js::heap::teardown_finish();
        rabbithole_js::alloc::quarantine_frees(false);
        self.teardown_more = false;
        self.post_navigation_due = None;
        let image_trim = Instant::now();
        // A tab switch can reuse layer runs. On a trim release the worker's
        // previous display items before checking image ownership.
        self.release_raster();
        let freed_images = self.engine.loader.trim_image_cache(true);
        let image_trim_us = image_trim.elapsed().as_micros();
        self.engine.loader.trim_caches(true);
        self.engine.fonts.trim_memory();
        let t0 = std::time::Instant::now();
        // Compaction stalls this thread for up to a few seconds on a large
        // heap: only while the tab is not shown (app hidden or background tab).
        let compact = !self.active;
        let freed_objects = self.page.as_mut().map(|p| if compact { p.compact_garbage() } else { p.collect_garbage() }).unwrap_or(0);
        crate::gui::memlog::log_line(&format!("trim script heap collected (compacted={compact}) in {:?}", t0.elapsed()));
        rabbithole_js::trim_thread_caches();
        // Never waited for: Android also asks for this as the app comes back,
        // and with many tabs in one process the page in front then stood
        // still for seconds behind the reclaims of the others.
        self.start_reclaim("trim", t0);
        crate::gui::memlog::log_line(&format!("trim tab={} freed_images={} freed_js_objects={freed_objects} image_trim_us={image_trim_us}", self.tab_id, crate::gui::memlog::fmt_mb(freed_images)));
        crate::gui::memlog::purge();
        self.mem_report("after trim");
    }

    /// One `rh-mem` line for this tab.
    fn mem_report(&mut self, label: &str) {
        use crate::gui::memlog::fmt_mb;
        let m = self.page.as_mut().map(|p| p.memory_report()).unwrap_or_default();
        let (cn, cb, cun, cub) = self.engine.loader.image_cache_stats();
        let (ff, fb, gn, gb) = self.engine.fonts.memory_report();
        let paint = self.cache.as_ref().map(|c| c.canvas.bytes()).unwrap_or(0) + self.zoom.detail.bytes();
        let layers: usize = self.layer_cache.iter().map(|c| c.layer.approx_bytes()).sum::<usize>()
            + self.backdrop_cache.iter().map(|c| c.layer.approx_bytes() + c.read.len() * 4).sum::<usize>();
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
            "{label} tab={} page_images={} px={} anim={} cache_images={cn} cache={} cache_unref={cun}/{} js_live={} js_slots={} msg_modules={} live_pages={} live_realms={} thread_net={} proc_live={} fonts={ff}/{} glyphs={gn}/{} paint_canvas={} layers~{} dl_items={}",
            self.tab_id, m.images, fmt_mb(m.image_bytes), fmt_mb(m.anim_bytes), fmt_mb(cb), fmt_mb(cub), m.js_live_objects, m.js_slots, fmt_mb(m.message_module_bytes),
            rabbithole_engine::LIVE_PAGES.load(Ordering::Relaxed), rabbithole_engine::LIVE_REALMS.load(Ordering::Relaxed),
            fmt_mb(m.thread_bytes.max(0) as usize), fmt_mb(m.process_bytes.max(0) as usize), fmt_mb(fb), fmt_mb(gb), fmt_mb(paint), fmt_mb(layers), m.display_items
        ));
    }

    /// A new document replaces the old one.
    fn install(&mut self, page: Page, push_history: bool) {
        self.view = self.view.for_page(&page);
        self.engine.viewport_meta = self.view.viewport_meta;
        // Android sends touch gestures as touch events. The engine then
        // keeps the pointer calls for hover and the compatibility mouse
        // events of a tap.
        #[cfg(target_os = "android")]
        let page = {
            let mut page = page;
            page.pointer.touch_compat = true;
            page
        };
        let mut page = page;
        self.forms.install(&mut page);
        self.document_generation = self.generation;
        self.document_load = self.loads;
        self.running_scripts = None;
        // The old page's settle is moot; the new load asks again.
        self.settle_pending = None;
        self.edit = None;
        self.focus = None;
        self.press = None;
        self.find.matches.clear();
        self.find.current = 0;
        self.scroll = (0.0, 0.0);
        self.zoom.reset();
        self.scrolled_containers.clear();
        self.asked_scrolls.clear();
        self.forget_far();
        if let Some(far) = &self.far { far.moved((0.0, 0.0)); }
        self.painted = None;
        self.reset_scale_tracking();
        self.cache = None;
        self.layer_cache.clear();
        self.backdrop_cache.clear();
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
        self.committed_load = self.document_load;
        self.send(FromContent::Committed { load: self.committed_load, url: page.url.clone(), title, push_history, source: self.committing.clone(), opaque: matches!(page.client(), rabbithole_engine::net::Initiator::Opaque(_)) });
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
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        self.apply_offscreen();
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

    /// When to look for what came over the page. Not while it is loading its
    /// scripts, nor before its cookie dialog had its answer.
    fn overlays_due(&self) -> Option<Instant> {
        if !self.active || self.awaiting_scripts || self.running_scripts.is_some() || self.consent.as_ref().is_some_and(|d| !d.finished() && d.next.is_some()) { return None; }
        self.page.as_ref()?.overlay_look_due()
    }

    fn overlays_tick(&mut self) {
        let now = Instant::now();
        if self.overlays_due().is_none_or(|at| at > now) { return; }
        let Some(page) = self.page.as_mut() else { return };
        if let Some(removed) = self.engine.look_for_overlays(page, now) {
            self.dirty = true;
            if let Some(y) = removed.scroll_to { self.set_scroll(self.scroll.0, y); }
        }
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
                    ClickAction::Navigate { url, new_tab: false, referrer_policy } => self.follow_link(url, false, referrer_policy),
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
    fn show_reader(&mut self, source: Url, push_history: bool, client: Initiator) {
        use crate::gui::reader_page as rp;
        let html = match rp::resolve(self.page.as_ref(), &source) {
            rp::Reader::Article(a) => rp::article_html(&a, &source),
            rp::Reader::Unavailable => rp::unavailable_html(&source),
            rp::Reader::Missing => return self.navigate(Request::get(source).from_client(client), push_history),
        };
        let Some(address) = Url::parse(&rp::address(&source)) else { return };
        self.generation += 1;
        self.service_worker_navigation = None;
        self.navigation_client = None;
        self.pending = None;
        // Loading this entry again is still for whoever asked.
        self.committing = EntrySource { client, referrer: None };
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

    /// Start the next document without carrying over the last one's layout.
    /// No resize event belongs to the departing page.
    fn begin_view(&mut self) {
        self.view = self.view.for_navigation();
        self.engine.viewport_meta = self.view.viewport_meta;
    }

    fn resize(&mut self, view: ViewSize) {
        // A state or commit from an earlier turn may still be on the way
        // through the browser. The document decides the fit at the new size.
        let view = if let Some(page) = self.page.as_mut() {
            page.resize_phone(view.phone());
            view.for_page(page)
        } else {
            view
        };
        if view == self.view {
            return;
        }
        let before = self.view;
        #[cfg(target_os = "android")]
        let field = self.edit.as_ref().map(|edit| edit.node).filter(|&node| {
            if !self.active || !keyboard_shrink(before, view) { return false; }
            let Some(page) = self.page.as_ref() else { return false };
            let visible = Rect::new(self.scroll.0, self.scroll.1, before.viewport.width, before.viewport.height);
            page.layout.near_scrollports(&page.doc, node, visible, 0.0, self.scroll)
        });
        let scale_changed = (view.device_scale - self.view.device_scale).abs() > 1e-4;
        let screen_changed = view.screen_css() != self.view.screen_css();
        let resized = self.view.viewport != view.viewport;
        let layout_scale_changed = self.view.viewport_meta != view.viewport_meta;
        self.view = view;
        self.engine.viewport_meta = view.viewport_meta;
        if scale_changed {
            self.engine.set_device_pixel_ratio(view.device_scale);
        }
        if screen_changed {
            self.engine.set_screen_size(view.screen_css());
        }
        let Some(page) = self.page.as_mut() else { return };
        // Geometry reads in the script that changed the meta may already
        // have forced layout. Report resize against the previous view.
        if page.viewport != view.viewport || scale_changed || layout_scale_changed || (screen_changed && page.phone_layout().is_some()) {
            let turned = page.viewport.width != view.viewport.width || layout_scale_changed;
            let anchor = page.screen_anchor().filter(|a| turned && !in_fixed(page, a.node));
            if layout_scale_changed && (before.viewport_meta.is_some_and(|s| s < 1.0) || view.viewport_meta.is_some_and(|s| s < 1.0)) {
                let limits = self.engine.pinch_zoom_limits(page);
                self.zoom.refit(page, before, view, limits.min, limits.max);
            }
            self.engine.relayout(page, view.viewport);
            self.engine.flush_display_list(page);
            self.adopt_anchor_scroll();
            if let Some(anchor) = anchor {
                self.show_anchor(anchor);
            }
        }
        self.dirty = true;
        if resized {
            self.dispatch_window("resize");
        } else {
            if layout_scale_changed {
                self.dispatch_window("rh-visualresize");
            }
            if scale_changed || screen_changed {
                self.dispatch_window("rh-mediachange");
            }
        }
        let (x, y) = self.scroll;
        self.set_scroll(x, y);
        // Android adjustResize can cover a field that was visible at tap
        // time. Recheck focus and geometry after the page's resize handlers.
        #[cfg(target_os = "android")]
        if let Some(node) = field.filter(|&n| self.edit.as_ref().is_some_and(|e| e.node == n)) {
            self.reveal_edit_after_resize(node);
        } else if self.edit.is_none() && self.active && keyboard_shrink(before, view) {
            // An editable element or a field in a frame: its caret, if it was in view.
            let caret = self.page.as_ref().and_then(|p| self.engine.text_caret(p));
            if caret.is_some_and(|(_, c)| c.y >= self.scroll.1 && c.y < self.scroll.1 + before.viewport.height) { self.reveal_caret(); }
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
        let Some(target) = keyboard_scroll_y(rect, y, self.view.viewport.height) else {
            if !in_fixed(page, node) { self.reveal(rect); }
            return;
        };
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
        self.reveal(rect);
    }

    /// The far end of the page's scroll range on each axis; the origin is 0.
    /// Negative on x for `vertical-rl` documents: clamp with `clamp_scroll`.
    fn scroll_end(&self) -> (f32, f32) {
        self.page.as_ref().map_or((0.0, 0.0), |p| p.viewport_scroll_end())
    }

    /// The UI scrolled the page.
    fn on_ui_scroll(&mut self, x: f32, y: f32) {
        let (end_x, end_y) = self.scroll_end();
        let (x, y) = (clamp_scroll(x, end_x), clamp_scroll(y, end_y));
        // The UI repeats what the page asked for. A repetition with a newer
        // request behind it is out of date, and none is a scroll of the user.
        let echo = self.asked_scrolls.iter().position(|&asked| asked == (x, y));
        if let Some(i) = echo {
            self.asked_scrolls.drain(..=i);
            if !self.asked_scrolls.is_empty() {
                return;
            }
        }
        if (x, y) == self.scroll {
            return;
        }
        if y != self.scroll.1 {
            let dir = if y > self.scroll.1 { 1 } else { -1 };
            let dy = y - self.scroll.1;
            let flipped = dir != self.scroll_dir;
            if flipped || dy.abs() > self.view.viewport.height * 1.5 {
                // A new direction, or a jump (a script, an anchor): no speed to learn from it.
                self.reset_scroll_estimate();
            } else {
                self.update_velocity(dy);
            }
            self.scroll_dir = dir;
            self.scroll_dir_at = Instant::now();
        }
        self.scroll = (x, y);
        if let Some(page) = self.page.as_mut() {
            if echo.is_some() {
                self.engine.set_page_scroll(page, x, y);
            } else {
                self.engine.user_scroll_page(page, x, y);
            }
        }
        if self.needs_repaint_at_scroll() {
            self.dirty = true;
        }
        self.zoomed_page_moved();
        self.dispatch_scroll_event();
    }

    /// Scroll requested by the page itself (keys, find, focus, scripts):
    /// apply it and tell the UI.
    fn set_scroll(&mut self, x: f32, y: f32) {
        let (end_x, end_y) = self.scroll_end();
        let (x, y) = (clamp_scroll(x, end_x), clamp_scroll(y, end_y));
        if (x, y) == self.scroll {
            return;
        }
        self.scroll = (x, y);
        if let Some(page) = self.page.as_mut() {
            self.engine.set_page_scroll(page, x, y);
        }
        self.dirty = true;
        self.ask_scroll(x, y);
        // Coordinates change now; scroll is an event-loop notification. A
        // handler can request another position after >16ms: dispatching here
        // would recursively enter it again from apply_outcome, before input,
        // painting or load-time script continuation can get another turn.
        self.scroll_event_pending = true;
    }

    /// Ask the UI to scroll the page; it repeats the position as a `Scroll`.
    fn ask_scroll(&mut self, x: f32, y: f32) {
        if self.asked_scrolls.len() == 8 {
            self.asked_scrolls.pop_front();
        }
        self.asked_scrolls.push_back((x, y));
        if let Some(far) = &self.far { far.moved((x, y)); }
        self.send(FromContent::ScrollTo { x, y });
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

    /// Forget the velocity and the margin of the gesture.
    fn reset_scroll_estimate(&mut self) {
        self.scroll_v = 0.0;
        self.vel_dy = 0.0;
        self.vel_at = Instant::now();
        self.ahead_level = REST_MARGIN;
    }

    /// The page scrolls right now: the frame painted for this position is shown at another one.
    fn scrolls_now(&self) -> bool {
        self.scroll_dir != 0 && self.scroll_dir_at.elapsed() < VIDEO_REST
    }

    /// Fold a scroll of `dy` css px into the velocity estimate and raise the margin ahead.
    fn update_velocity(&mut self, dy: f32) {
        let now = Instant::now();
        self.vel_dy += dy;
        let dt = now.duration_since(self.vel_at);
        if dt > VEL_MAX_DT {
            // A pause: start again from this message.
            self.scroll_v = 0.0;
            self.vel_dy = 0.0;
            self.vel_at = now;
            self.ahead_level = REST_MARGIN;
            return;
        }
        if dt < VEL_MIN_DT {
            return;
        }
        let inst = (self.vel_dy / dt.as_secs_f32()).clamp(-8000.0, 8000.0);
        self.scroll_v += VEL_ALPHA * (inst - self.scroll_v);
        self.vel_dy = 0.0;
        self.vel_at = now;
        let vh = self.view.viewport.height;
        let level = ahead_target_vh(self.scroll_v, vh, max_ahead_vh());
        self.ahead_level = self.ahead_level.max(level);
        scrollstats::set(Stat::VelEst, self.scroll_v.abs() as u64);
    }

    /// The scroll ended (no message for [`SCROLL_DIR_TTL`]): go back to the margins of a page
    /// at rest, and repaint when the last frame has less margin than that.
    fn settle_scroll(&mut self) {
        if self.videos_put_off && self.active && !self.scrolls_now() {
            self.videos_put_off = false;
            self.dirty = true;
        }
        if self.scroll_dir == 0 || self.scroll_dir_at.elapsed() < SCROLL_DIR_TTL {
            return;
        }
        self.scroll_dir = 0;
        self.reset_scroll_estimate();
        scrollstats::set(Stat::VelEst, 0);
        if self.ahead_on && self.active && self.page.is_some() && self.needs_repaint_at_scroll() {
            self.dirty = true;
        }
    }

    /// Margins (top, bottom) in viewport heights the next paint should have.
    fn margins(&self) -> (f32, f32) {
        if self.returning { return (0.0, 0.0); }
        let live = self.scroll_dir_at.elapsed() < SCROLL_DIR_TTL && !self.legacy_scroll && !legacy_scroll_paint();
        let dir = if live { self.scroll_dir } else { 0 };
        if !self.ahead_on {
            return match dir {
                1 => (OVERSCAN_BEHIND, OVERSCAN_AHEAD),
                -1 => (OVERSCAN_AHEAD, OVERSCAN_BEHIND),
                _ => (OVERSCAN, OVERSCAN),
            };
        }
        let ahead = self.ahead_level.clamp(REST_MARGIN, max_ahead_vh());
        match dir {
            1 => (SCROLL_BEHIND, ahead),
            -1 => (ahead, SCROLL_BEHIND),
            _ => (REST_MARGIN, REST_MARGIN),
        }
    }

    /// Does the last frame still show the viewport at the current scroll?
    fn needs_repaint_at_scroll(&self) -> bool {
        let Some(p) = &self.painted else { return true };
        if p.scroll_dependent || tiled::is_still(self.tab_id) || (p.scale - self.view.scale).abs() > 1e-4 || p.scroll.0 != self.scroll.0 {
            return true;
        }
        let vh = self.view.viewport.height;
        // Margin that must remain painted in each direction. Scrolling in a
        // direction asks for half of the ahead margin (so the next paint
        // starts early and is partial); nothing is asked behind.
        let (top_slack, bottom_slack) = if self.ahead_on {
            // Margin that must remain painted: [`AHEAD_KEEP`] of the target ahead (so the
            // next paint starts while the old margin is still in front of the viewport),
            // and [`REST_KEEP`] of the rest margin both ways once the scroll has ended.
            let (mt, mb) = self.margins();
            match self.scroll_dir {
                1 => (0.0, vh * mb * AHEAD_KEEP),
                -1 => (vh * mt * AHEAD_KEEP, 0.0),
                _ => (vh * REST_MARGIN * REST_KEEP, vh * REST_MARGIN * REST_KEEP),
            }
        } else {
            match self.scroll_dir {
                1 => (0.0, vh * OVERSCAN_AHEAD * AHEAD_REPAINT_FRACTION),
                -1 => (vh * OVERSCAN_AHEAD * AHEAD_REPAINT_FRACTION, 0.0),
                _ => (vh * OVERSCAN * 0.25, vh * OVERSCAN * 0.25),
            }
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
        self.ask_scroll(x, y);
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
        self.reveal(r);
    }

    fn scroll_to_fragment(&mut self, fragment: &str) {
        // An element named by the fragment wins over the special `top`.
        let engine = &self.engine;
        if let Some(y) = self.page.as_mut().and_then(|p| engine.fragment_scroll(p, fragment)) {
            // A zoomed screen moves to it over the layout viewport first.
            let (visual, vp) = (self.zoom.visual, self.view.viewport);
            let (seen, rest) = visual.pan(0.0, y - self.scroll.1 - visual.y, (vp.width, vp.height));
            if seen != visual {
                self.move_visual(seen.x, seen.y);
            }
            self.set_scroll(0.0, if visual.zoomed() { self.scroll.1 + rest.1 } else { y });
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

    /// May promoted animations (a compositor shows them as layers) be used? Only where the
    /// frame can carry tile layers.
    fn animated_layers_possible(&self) -> bool {
        // (The sharp picture of a zoomed page is painted whole, so its animations are too.)
        self.compositor && self.tiled_layers_on && self.tiled_base && self.tile_transport && !self.zoom.on()
    }

    /// With a compositor: when nothing but the properties of the frame's animated layers changed
    /// since it was painted, send them and nothing else. True when it took the paint.
    /// `RH_ANIM_FOLLOW_TRACE=1`: why a tick painted instead of following (a number per refusal site).
    fn follow_refused(tab: u64, site: u32) -> bool {
        if std::env::var_os("RH_ANIM_FOLLOW_TRACE").is_some() {
            eprintln!("anim_follow refused at {site} tab={tab}");
        }
        false
    }

    fn follow_animation(&mut self) -> bool {
        let Some(fol) = self.anim_follow.as_ref() else { return if self.compositor { Self::follow_refused(self.tab_id, 0) } else { false } };
        if !self.animated_layers_possible() || !self.active || self.fast_images_active || self.scale_anim_until.is_some() {
            return Self::follow_refused(self.tab_id, 1);
        }
        let Some(page) = self.page.as_mut() else { return Self::follow_refused(self.tab_id, 99) };
        let same_view = self.scroll == fol.scroll && (self.view.scale - fol.scale).abs() < 1e-4 && (self.view.width, self.view.height) == (fol.size.0, fol.size.1)
            && self.inspect.is_none() && self.edit.is_none() && self.find.query.is_empty();
        if !same_view || Self::ring_node(self.focus, None, page).is_some() || self.engine.root_marks(page) != fol.marks {
            return Self::follow_refused(self.tab_id, 2);
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.remote.revision != fol.remote_revision {
            return Self::follow_refused(self.tab_id, 3);
        }
        if page.frames_video_pending() || !self.engine.only_animation_changed(page) {
            return Self::follow_refused(self.tab_id, 4);
        }
        // Every animated run must be a layer the compositor moves: the pixels of another one are in tiles that follow its values.
        if page.display_list.animated.len() != fol.layers.len() {
            return Self::follow_refused(self.tab_id, 5);
        }
        let s = fol.scale;
        let mut changed = Vec::new();
        let mut now = Vec::with_capacity(fol.layers.len());
        for (k, &(id, n)) in fol.layers.iter().enumerate() {
            let Some(run) = page.display_list.animated.get(n) else { return Self::follow_refused(self.tab_id, 99) };
            let Some((m, opacity)) = run.values(&page.display_list.items) else { return Self::follow_refused(self.tab_id, 99) };
            let props = super::tiles::LayerProps { transform: [m[0], m[1], m[2], m[3], m[4] * s, m[5] * s], opacity };
            if !props.valid() || (m[0] * m[3] - m[1] * m[2]).abs() < 1e-9 {
                return Self::follow_refused(self.tab_id, 6);
            }
            if props != fol.props[k] {
                changed.push((id, props));
            }
            now.push(props);
        }
        let seq = fol.seq;
        self.dirty = false;
        // Nothing here costs a raster: the animation runs at its own pace.
        self.quiet_paints = 0;
        page.anim.throttle_ms = 0.0;
        self.paint_stats.props_ticks += 1;
        #[cfg(test)]
        {
            let mut all = TEST_PAINT_STATS.lock().unwrap();
            all.retain(|e| e.0 != self.tab_id);
            all.push((self.tab_id, self.paint_stats));
        }
        if changed.is_empty() {
            self.paint_stats.props_unchanged += 1;
        } else {
            if let Some(f) = self.anim_follow.as_mut() {
                f.props = now;
            }
            let send = |props| self.send(FromContent::LayerProps { seq, props });
            match &self.far {
                Some(far) => far.layer_props(seq, changed, send),
                None => send(changed),
            }
        }
        true
    }

    /// Would painting now make the frame the UI already has? Asked before any raster work, with
    /// everything a frame is made from: the display list (the very items of the last paint, those
    /// of fixed and sticky layers included, or others whose changes lie outside all that is painted), the view, the scroll, the tiles still to come and what
    /// travels beside the pixels. Scripts that restyle something nobody sees, many times a
    /// second, otherwise cost a whole paint each time.
    fn frame_still_shows(&mut self) -> bool {
        if skip_send_off() || early_skip_off() || self.last_sent.is_none() || self.cache.is_none() || self.painted.is_none() {
            return false;
        }
        let margins = self.margins();
        let dir = if self.scroll_dir_at.elapsed() < SCROLL_DIR_TTL && !self.legacy_scroll && !legacy_scroll_paint() { self.scroll_dir as i32 } else { 0 };
        // (Tiles of the margin that came, or are due, are taken in by a paint.)
        if self.fast_images_active || self.scale_anim_until.is_some() || self.tiles.pending() > 0 || self.tiles.retry_in().is_some()
            || self.inspect.is_some() || self.edit.is_some() || !self.find.query.is_empty() {
            return false;
        }
        let Some(page) = self.page.as_mut() else { return false };
        let Some(was) = self.shown_from.as_mut() else { return false };
        if self.engine.root_marks(page) != was.marks { return false; }
        let vp = self.view.viewport;
        if was.size != (self.view.width, self.view.height) || was.viewport != (vp.width, vp.height) || was.scale != self.view.scale
            || was.scroll != self.scroll || was.margins != margins || was.scroll_dir != dir || was.fonts != page.fonts.selection_generation()
            || was.background != page.background || was.content != (page.content_width(), page.content_height())
            || was.min_scroll_x != page.viewport_scroll_end().0.min(0.0)
            // (A compositor may have moved the animated layers on since the frame.)
            || (self.compositor && !page.display_list.animated.is_empty())
            || page.has_video_sources() || page.frames_video_pending() || Self::ring_node(self.focus, None, page).is_some() {
            return false;
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if was.remote_revision != self.remote.revision {
            return false;
        }
        if !self.engine.painted_list_still_shows(page) {
            // (Where a list changed costs a comparison that the paint makes again: it is asked
            // only when the paint before this one found nothing to do.)
            if self.quiet_paints == 0 {
                return false;
            }
            let (Some(painted), Some(cache)) = (&self.painted, &self.cache) else { return false };
            let view = Rect::new(self.scroll.0, self.scroll.1, vp.width, vp.height);
            if !self.engine.changes_are_unseen(page, painted.covered, view, cache.fixed_tail.unwrap_or(0)) {
                return false;
            }
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.remote.has_children() {
            let mattes = page.remote_frame_mattes(self.view.scale, self.scroll, (self.view.width, self.view.height));
            if self.last_sent.as_ref().is_none_or(|l| *l.mattes != mattes) {
                return false;
            }
        }
        // The list is the same; the boxes behind it may not be.
        let generation = page.incr.generation();
        if was.generation != generation {
            if was.fixed != (page.layout.has_sticky_or_fixed(), page.layout.depends_on_page_scroll()) {
                return false;
            }
            let mut containers = Vec::new();
            collect_scroll_containers(&page.layout.root, false, &mut containers);
            collect_frame_containers(page, (0.0, 0.0), None, &mut containers);
            let mut buttons = Vec::new();
            collect_blocked_buttons(page, &mut buttons);
            if *was.containers != containers || !was.buttons.iter().copied().eq(buttons.iter().map(|(_, r, s)| (*r, *s))) {
                return false;
            }
            self.blocked_buttons = buttons.iter().map(|(n, r, _)| (*n, *r)).collect();
            was.generation = generation;
        } else if !page.frame_pages().is_empty() || !was.buttons.is_empty() {
            // (A child document scrolls, and a video starts, without a layout of this one.)
            let mut containers = Vec::new();
            collect_scroll_containers(&page.layout.root, false, &mut containers);
            collect_frame_containers(page, (0.0, 0.0), None, &mut containers);
            let mut buttons = Vec::new();
            collect_blocked_buttons(page, &mut buttons);
            if *was.containers != containers || !was.buttons.iter().copied().eq(buttons.iter().map(|(_, r, s)| (*r, *s))) {
                return false;
            }
        }
        true
    }

    fn paint_frame(&mut self) {
        let paint_start = Instant::now();
        let want_layers = self.animated_layers_possible();
        let from_dirty = self.dirty;
        if let Some(page) = self.page.as_mut() {
            self.engine.set_compositor_layers(page, want_layers);
        }
        let pp_on = paint_prof_level() > 0;
        let pp_items = paint_prof_level() > 1;
        let mut pp = PaintProf::default();
        // Layout first: scroll anchoring may move the viewport.
        let st = scrollstats::start();
        if let Some(page) = self.page.as_mut() {
            self.engine.flush_display_list(page);
        }
        scrollstats::end(Stat::LayoutUs, st);
        pp.layout_us = paint_start.elapsed().as_micros() as u64;
        self.adopt_anchor_scroll();
        // (Not after a tile arrived from the background: that paint sends it.)
        if from_dirty && self.follow_animation() {
            return;
        }
        let Some(page) = self.page.as_mut() else { return };
        // Images whose drawn size is changing (an animated scale) are drawn with the quicker
        // bilinear scaling until their size has stayed put for SCALE_SETTLE; the paint after
        // that repaints everything at full quality.
        let (fast_set, until) = track_image_scales(&mut self.image_sizes, &mut self.image_counts, &page.display_list.items, Instant::now());
        let fast_now = !fast_set.is_empty() && !no_scale_anim_quality();
        if fast_now { self.paint_stats.fast_scale_paints += 1; }
        if self.fast_images_active && !fast_now {
            self.paint_stats.scale_cache_drops += 1;
            self.layer_cache.clear();
            self.backdrop_cache.clear();
            // Tiles drawn with the quicker scaling (pool or tab thread: the set goes with the raster jobs)
            // must not outlive it either: they are rastered exact again. Those a window shows stay until then.
            if self.cache.as_ref().is_some_and(|c| c.canvas.tiled_size().is_some()) {
                self.tiles.mark_stale();
            } else {
                self.cache = None;
                self.tiles.reset();
            }
            self.layer_tiles.reset();
        }
        self.fast_images_active = fast_now;
        self.scale_anim_until = until;
        rabbithole_engine::layout::paint::set_fast_images(fast_now.then(|| std::sync::Arc::new(fast_set)));
        struct FastImages;
        impl Drop for FastImages { fn drop(&mut self) { rabbithole_engine::layout::paint::set_fast_images(None); } }
        let _fast_images = FastImages;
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
        let pp_t = Instant::now();
        self.engine.present(page);
        pp.present_us = pp_t.elapsed().as_micros() as u64;
        scrollstats::end(Stat::PresentUs, present_t);
        // Every region of this paint shows the same frame of an animated image.
        let _frames = self.engine.paint_snapshot(page);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        self.sync_remote_frames();
        self.dirty = false;
        if video_paint.is_none() && self.frame_still_shows() {
            self.quiet_paints = self.quiet_paints.saturating_add(1);
            if let Some(page) = self.page.as_mut() {
                if page.anim.throttle_ms > 0.0 { self.paint_stats.throttled += 1; }
                page.anim.throttle_ms = if self.quiet_paints >= 2 && !anim_throttle_off() { ANIM_QUIET_MS } else { 0.0 };
            }
            self.paint_stats.skipped += 1;
            self.paint_stats.unchanged += 1;
            self.paint_stats.nanos += paint_start.elapsed().as_nanos() as u64;
            #[cfg(test)]
            {
                let mut all = TEST_PAINT_STATS.lock().unwrap();
                all.retain(|e| e.0 != self.tab_id);
                all.push((self.tab_id, self.paint_stats));
            }
            if pp_on {
                pp.reason = "unchanged";
                pp.skipped = true;
                pp.partial = true;
                pp.total_us = paint_start.elapsed().as_micros() as u64;
                pp.emit();
            }
            return;
        }
        let margins_now = self.margins();
        let page = self.page.as_mut().expect("page");
        let present_end = video_paint.map(|_| Instant::now());
        let s = self.view.scale;
        let vp = self.view.viewport;
        let (sx, sy) = self.scroll;
        let content_h = page.content_height().max(vp.height);
        // More margin ahead of a scroll in progress than behind it.
        let dir = if self.scroll_dir_at.elapsed() < SCROLL_DIR_TTL && !self.legacy_scroll && !legacy_scroll_paint() { self.scroll_dir } else { 0 };
        let (margin_top, margin_bottom) = margins_now;
        scrollstats::set(Stat::AheadVh, (margin_top.max(margin_bottom) * 100.0) as u64);
        let (margin_top, margin_bottom) = (vp.height * margin_top, vp.height * margin_bottom);
        // The canvas origin sits on a whole device pixel, so moving it
        // shifts the old pixels exactly.
        let oy = ((sy - margin_top).max(0.0) * s).floor() / s;
        // Near the top the margin that does not fit above goes below, so
        // the canvas keeps its height and its pixels stay reusable.
        let span = vp.height + margin_top + margin_bottom;
        let bottom = (oy + span).max(sy + vp.height + margin_bottom).min(content_h.max(sy + vp.height));
        let max_h = self.view.height as f32 * if self.ahead_on { 1.0 + (max_ahead_vh() + SCROLL_BEHIND).max(2.0 * REST_MARGIN) } else { 1.0 + 2.0 * OVERSCAN } + 2.0;
        // (A whole number of device rows within float error stays that
        // number: the canvas keeps its height as the origin moves.)
        let rows = (bottom - oy) * s;
        let rows = if (rows - rows.round()).abs() < 1e-3 { rows.round() } else { rows.ceil() };
        let h = rows.clamp(1.0, max_h.min(16384.0)) as u32;
        let w = self.view.width.max(1);
        let origin = (sx, oy);
        // (A background in the text or a fixed box placed by an anchor on the page may be all there is
        // that the scroll moves.)
        let fixed = page.layout.has_sticky_or_fixed() || page.layout.depends_on_page_scroll() || page.layout.viewport_anchored;
        // Fixed and sticky boxes (and what is painted above them) become
        // layers the UI can keep in place while it scrolls the canvas.
        // (`RH_NO_PAGE_LAYERS` paints a single canvas, for comparisons.)
        let layered = (!page.display_list.fixed_bounds.is_empty() || page.display_list.sticky.iter().any(|p| p.port.is_none()) || !page.display_list.animated.is_empty())
            && !no_page_layers();
        // An embedded document without an opaque background sends every pixel
        // in premultiplied layers, over a canvas that holds nothing of it: the
        // browser can then put it over what its owner painted there. It
        // depends on the document alone. One whose effects read the pixels
        // below them (backdrop-filter, blend modes) is sent opaque, painted as
        // always: in layers of their own they would read only the document's
        // pixels, not the white the frame is seen on today.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        let embedded = self.config.embedding.is_some();
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
        let embedded = false;
        let clear = embedded && page.background.a < 255 && !reads_below(&page.display_list.items);
        if self.cache.as_ref().is_some_and(|c| c.clear != clear) {
            self.cache = None;
            self.layer_cache.clear();
            self.backdrop_cache.clear();
            self.tiles.reset();
            self.layer_tiles.reset();
        }
        let plan_t = scrollstats::start();
        // Layers that are tiles cost no raster per run and frame: such a page may be cut finer.
        let plan_limit = if self.tiled_layers_on && self.tiled_base { tiled_layers::MAX_PIECES } else { LayerPlan::MAX_LAYERS };
        // Sticky boxes that do not move at any scroll this canvas serves are content like any
        // other: an advertisement as tall as its container inside a clip made each step of a
        // scroll paint the whole page.
        let still = page.display_list.still_sticky(sx, (oy.min(sy), (oy + h as f32 / s - vp.height).max(sy)), (page.viewport.width, page.viewport.height));
        let plan = if layered {
            page.display_list.layer_plan_with_limit(plan_limit).or_else(|why| if why == "too-many-layers" { page.display_list.layer_plan_around(plan_limit, &still) } else { Err(why) })
        } else { Err("no-fixed") };
        let nested_sticky = has_nested_sticky(&page.display_list, &still);
        let scroll_free = !page.layout.depends_on_page_scroll() && !page.layout.viewport_anchored && !self.legacy_scroll && !legacy_scroll_paint();
        // The canvas origin is on a whole device pixel: tiles can be cut at it.
        let whole_origin = ((origin.0 * s) - (origin.0 * s).round()).abs() < 1e-3;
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
                if self.remote.has_sticky_child() && !layers_are_scroll_free(&page.display_list, &plan, &still) {
                    return Err("nested-sticky-frame");
                }
                // Layers that are tiles are bounded by the tile budgets, not by this one: only a
                // plan the layer tiles decline is staged (and flattened when it does not fit).
                let tiled = self.tiled_layers_on && self.tiled_base && scroll_free && whole_origin && !nested_sticky
                    && layers_are_scroll_free(&page.display_list, &plan, &still)
                    && self.layer_tiles.would_take(&tiled_layers::LayerInput {
                        backdrops: self.tile_transport && backdrop_tiles() && !tiled::needs_whole_paint_base(&page.display_list.items[..plan.base]),
                        ..tiled_layer_input(page, &plan.layers, s, (w, self.view.height), (w, h), origin, None)
                    });
                if !tiled {
                    staged = stage_mobile_layers(&page.display_list, &plan, self.view, &page.fonts, &self.layer_cache, &mut self.paint_stats, &mut self.over_budget)?;
                }
            }
            Ok(plan)
        });
        let mut independent = plan.as_ref().is_ok_and(|p| layers_are_scroll_free(&page.display_list, p, &still));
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
        // Android merges the leading scrolling runs into the base pixels anyway (a canvas frame); a plan
        // that has a backdrop layer cannot have tiles for them, so they join the base tiles instead.
        #[cfg(target_os = "android")]
        let plan = plan.map(|p| if self.tiled_layers_on && self.tiled_base && crate::lab::isolated() { fold_leading_scroll_layers(p) } else { p });
        let has_page_fixed = !page.display_list.fixed_bounds.is_empty() || page.display_list.sticky.iter().any(|p| p.port.is_none());
        // Nothing stays in the base of a clear document, with or without a plan.
        let plan = if clear {
            let plan = layers_only(plan, page.display_list.items.len(), plan_limit);
            // (The whole list in one scrolling layer: a fixed box in it may be
            // inside a group, where the runs are not looked for.)
            independent = layers_are_scroll_free(&page.display_list, &plan, &still) && !(has_page_fixed && plan.layers.iter().all(|l| l.0 == LayerKind::Scroll));
            Some(plan)
        } else {
            plan
        };
        let plan_is_some = plan.is_some();
        // Can pixels of the previous frame be shifted and reused when the
        // page scrolls? Not with fixed backgrounds (the list is rebuilt per
        // scroll position) or fixed / sticky content outside its own layer
        // (it would be painted for one scroll position inside the canvas).
        let reusable = scroll_free && match &plan {
            Some(_) => independent,
            None => page.display_list.fixed_bounds.is_empty() && page.display_list.sticky.iter().zip(&still).all(|(p, s)| p.port.is_some() || *s),
        };
        // The sticky boxes painted as content are still at the scrolls this canvas serves, but may
        // have been somewhere else at those of the last one. The list says nothing of it (its
        // items are moved in place): what holds them is painted again.
        let in_content: Vec<bool> = if reusable {
            page.display_list.sticky.iter().enumerate().map(|(n, p)| p.port.is_none()
                && !plan.as_ref().is_some_and(|plan| plan.layers.iter().any(|l| matches!(l.0, LayerKind::Sticky(k) | LayerKind::StickyBackdrop(k) if k == n)))).collect()
        } else { Vec::new() };
        let stuck = page.display_list.sticky_places(&in_content);
        let elsewhere = !stuck.is_empty() && self.cache.as_ref().is_some_and(|c| {
            stuck.iter().any(|(at, by)| c.stuck.iter().any(|(a, _)| a == at) && !c.stuck.contains(&(*at, *by)))
        });
        if elsewhere {
            self.cache = None;
            self.layer_cache.clear();
            self.backdrop_cache.clear();
            self.tiles.reset();
            self.layer_tiles.reset();
            (self.far_rows, self.far_next) = (None, None);
            if let Some(far) = &self.far { far.clear(); }
        }
        // Other threads may move the window of this frame only where they stay as they are.
        let still_at = if stuck.is_empty() || self.far.is_none() { (0.0, f32::MAX) } else {
            page.display_list.still_range(sx, (oy.min(sy), (oy + h as f32 / s - vp.height).max(sy)), content_h, (page.viewport.width, page.viewport.height), &in_content)
        };
        // A layer that reads the pixels below it is a snapshot of one scroll
        // position: it must be painted again as the page scrolls.
        let backdrop = plan.as_ref().is_some_and(|p| p.layers.iter().any(|l| matches!(l.0, LayerKind::FixedBackdrop | LayerKind::StickyBackdrop(_))));
        let scroll_dependent = fixed && (!reusable || backdrop);
        let fixed_split = plan.as_ref().map(|p| p.base);
        let fixed_tail = fixed_split.map(|b| page.display_list.items.len().saturating_sub(b));
        let split_kinds = plan.as_ref().map(|p| (p.base, p.layers.iter().map(|l| l.0).collect::<Vec<_>>()));
        // The base pixels stay valid when the items after the base are as many as before (images
        // arriving before the split shift it), or the split is where it was and the same runs
        // follow it (the items of a run changed: the damage of the list holds what to paint again).
        let same_split = |c: &PaintCache| c.fixed_tail == fixed_tail || (split_kinds.is_some() && c.fixed_split == split_kinds && !no_split_reuse());
        // The canvas of the base is also valid when the same kinds of runs follow the base wherever the
        // split lies now: the damage of the whole list holds what to paint again (items of the page
        // and of a run changing in the same frame move the split and the run's size at once).
        let same_kinds = |c: &PaintCache| same_split(c) || (split_kinds.is_some() && c.fixed_split.as_ref().map(|k| &k.1) == split_kinds.as_ref().map(|k| &k.1) && !no_kind_reuse());
        let base_end = fixed_split.unwrap_or(page.display_list.items.len());
        let fixed_origin = (sx - origin.0, sy - origin.1);
        let raster_view = Rect::new(0.0, 0.0, w as f32, h as f32);
        // As it shows; the list paints a translucent one itself. What the base
        // of a clear document is filled with over white: nothing.
        let background = if clear { Color::TRANSPARENT } else { over_white(page.background) };
        let list_paints_it = page.background.a < 255;
        // Without reusable pixels the damage is relative to the viewport.
        let fixed_scroll = (fixed && !reusable).then_some(self.scroll);
        // Damage is relative to the viewport when fixed items are present.
        let damage_origin = fixed_scroll.unwrap_or(origin);
        let video_update = page.incr.video_frame_pending;

        // With fixed/sticky items only reuse pixels for an unmoved viewport.
        // `partial`: the cached pixels brought up to date; `spare`: a
        // canvas of the right size to repaint fully.
        let mut from_far = Vec::new();
        if let Some(tiles) = self.far.as_ref().and_then(|far| far.begin_paint(|k| self.tiles.holds((k.col, k.row)))) {
            // Frames of its own have gone out: the last one sent from here is not what is shown.
            self.last_sent = None;
            from_far = tiles;
        }
        let base_t = scrollstats::start();
        let pp_base_t = Instant::now();
        if pp_items { rabbithole_engine::layout::paint::start_item_profile(); }
        pp.items = page.display_list.items.len() as u32;
        if pp_items {
            pp.head = page.display_list.items.iter().take(8).map(rabbithole_engine::layout::paint::item_kind_name).collect::<Vec<_>>().join(",");
            pp.fixed_pushes = page.display_list.items.iter().filter(|i| matches!(i, DisplayItem::PushFixed)).count() as u32;
            pp.head += &format!(" first_rect={:?}", page.display_list.items.get(1).map(|i| match i { DisplayItem::Rect { rect, color, .. } => format!("{}x{}@{},{} a={}", rect.w, rect.h, rect.x, rect.y, color.a), _ => "-".into() }));
        }
        pp.canvas = (w, h);
        pp.whole_base = tiled::needs_whole_paint_base(&page.display_list.items[..base_end]);
        if std::env::var_os("RH_TILE_CENSUS").is_some() && tiled::needs_whole_paint(&page.display_list.items[..base_end]) {
            static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
            let line = rabbithole_engine::layout::paint::census(&page.display_list.items[..base_end]);
            if let Ok(mut last) = LAST.lock() {
                if *last != line {
                    eprintln!("rh-census {line}");
                    *last = line;
                }
            }
        }
        let mut partial: Option<Canvas> = None;
        let mut spare: Option<Canvas> = None;
        // How the base pixels were brought up to date: rows shifted and
        // device rows repainted. Layers anchored to the document follow.
        let mut update: Option<(i64, Vec<Rect>)> = None;
        let independent_before = self.cache.as_ref().is_some_and(|c| c.fixed_scroll.is_none());
        let mut old_origin = None;
        // The plan's runs from tiles: each is a transparent layer with its own tile grid.
        let mut tile_layers: Option<Vec<tiled_layers::RunFrame>> = None;
        if let Some(p) = plan.as_ref().filter(|_| self.tiled_layers_on && self.tiled_base && reusable && !nested_sticky && whole_origin) {
            // The base must come as tiles too, or the frame cannot carry layers a compositor moves.
            let animated = (want_layers && !tiled::needs_whole_paint_base(&page.display_list.items[..base_end])).then_some(&page.display_list.animated[..]);
            let mut input = tiled_layer_input(page, &p.layers, s, (w, self.view.height), (w, h), origin, animated);
            input.gpu = tiled_layers::gpu_draws(embedded);
            if input.gpu {
                input.cpu_parts = self.remote.places().chain(self.video_places.iter().map(|r| tiled_layers::CpuPart::Page(*r))).collect();
            }
            input.backdrops = self.tile_transport && backdrop_tiles() && !tiled::needs_whole_paint_base(&page.display_list.items[..base_end]);
            // The base, the layers and the sharp picture of a zoomed page share the slots of the tab.
            #[cfg(target_os = "android")]
            {
                // (Not what the base holds: its margins make room below. And that says nothing when
                // content has just moved between it and the layers.)
                let base = if self.layer_tiles.same_shape(&p.layers) { self.tiles.bytes().min(tiled::shown_bytes(w, self.view.height)) } else { 0 };
                self.layer_tiles.set_limit(tiled_layers::share_pixels(base + self.zoom.detail.bytes()));
            }
            let fits = self.layer_tiles.check(&input);
            if let (Err(why), true) = (&fits, scrollstats::on()) {
                scrollstats::trace(&format!("layer tiles declined: {why:?}; {}", rabbithole_engine::layout::paint::census(&page.display_list.items[base_end..])));
            }
            if fits.is_ok() {
                let mut work = tiled_layers::LayerWork::default();
                let frames = self.layer_tiles.update(&input, &mut work);
                self.paint_stats.layer_tiles_rastered += work.rastered as u64;
                self.paint_stats.layer_tiles_reused += work.reused as u64;
                self.paint_stats.layer_rasters += work.runs_rastered as u64;
                self.paint_stats.tiled_layer_paints += 1;
                self.paint_stats.tile_nanos += work.raster_ns;
                scrollstats::add(Stat::TilesRastered, work.rastered as u64);
                scrollstats::add(Stat::TilesReused, work.reused as u64);
                scrollstats::add(Stat::TileRasterUs, work.raster_ns / 1000);
                if scrollstats::on() {
                    scrollstats::trace(&format!("layers hold {} KiB of {} KiB, the base {} KiB", self.layer_tiles.pixel_bytes() >> 10, self.layer_tiles.limit() >> 10, self.tiles.bytes() >> 10));
                }
                // Holding more pixels than the budget allows: the layers are painted the old way for a while.
                if self.layer_tiles.over_budget() {
                    if scrollstats::on() { scrollstats::trace("layer tiles over budget"); }
                } else {
                    tile_layers = Some(frames);
                }
            }
        }
        #[cfg(target_os = "android")]
        if layered && self.active {
            // (Such a page scrolls at the pace of its thread: said once each time it starts.)
            let why = match (&tile_layers, &plan) {
                (Some(_), _) => None,
                (None, None) => Some(format!("no plan: {}", self.fixed_trace.unwrap_or_default())),
                (None, Some(p)) => Some(format!("tiles={} free={reusable} nested={nested_sticky} whole={whole_origin} layers={}", self.tiled_layers_on && self.tiled_base, p.layers.len())),
            };
            if why.is_some() != self.painted_whole.is_some() {
                crate::gui::memlog::log_line(&format!("layers without tiles: {} (held {} KiB, limit {} KiB, base {} KiB)", why.as_deref().unwrap_or("no longer"), self.layer_tiles.pixel_bytes() >> 10, self.layer_tiles.limit() >> 10, self.tiles.bytes() >> 10));
            }
            self.painted_whole = why;
        }
        if tile_layers.is_none() {
            self.layer_tiles.reset();
        }
        // The base canvas from tiles: pages whose base does not move with the
        // scroll, that need nothing a tile cannot see, at a whole device origin.
        let tiled_ok = reusable && self.tiled_base && (base_end > 0 || tile_layers.is_some())
            && ((origin.0 * s) - (origin.0 * s).round()).abs() < 1e-3
            && !tiled::needs_whole_paint_base(&page.display_list.items[..base_end]);
        let mut fresh_tiled: Option<Canvas> = None;
        // Nothing is painted over the page's pixels but layers (the UI's
        // highlights, rings and carets are layers with a plan; without one,
        // only an idle overlay set leaves the pixels alone).
        let only_marks = self.inspect.is_none() && self.edit.is_none() && self.find.query.is_empty()
            && Self::ring_node(self.focus, None, page).is_none();
        let marks = if only_marks { self.engine.root_marks(page) } else { None };
        // (A caret above or below all that is painted draws nothing.)
        let reach = (sy - (margins_now.0 + 1.0) * vp.height, sy + (margins_now.1 + 2.0) * vp.height);
        let overlays_idle = only_marks && marks.as_ref().is_none_or(|m| !in_fixed(page, m.node)
            && m.caret.iter().chain(&m.composed).all(|r| r.bottom() < reach.0 || r.y > reach.1));
        // The base goes out as tiles, not composited into a canvas: nothing
        // below draws over them, and a backdrop layer takes only its own rows from them.
        // Android merges the rows of content above sticky boxes into the base's pixels, which
        // tiles do not hold: a page with such layers as bands is sent as a canvas (layers that
        // are tiles travel in the frame and need no merge).
        let merges_into_base = cfg!(target_os = "android") && !clear && tile_layers.is_none() && plan.as_ref().is_some_and(|p| p.layers.iter().any(|l| matches!(l.0, LayerKind::Scroll | LayerKind::Animated(_))));
        // (A backdrop layer reads only the rows under it: those are composed from the tiles below,
        // and the layer travels beside them.)
        let transport = tiled_ok && self.tile_transport && (backdrop_tiles() || !backdrop) && (plan.is_some() || overlays_idle) && !merges_into_base;
        // Where a compositor filters what is below every such layer, the frame is good at any scroll
        // its window covers.
        let filtered_live = transport && tile_layers.as_ref().is_some_and(|frames| !frames.iter().any(|f| self.layer_tiles.reads_below(f)));
        let scroll_dependent = scroll_dependent && !(reusable && filtered_live);
        if scrollstats::on() && !transport {
            scrollstats::trace(&format!("notransport nested_sticky={nested_sticky} want_tiles={} reusable={reusable} tiled_base={} base_end={} tl={} whole_origin={} whole_paint={} tt={} bd={backdrop} plan={} idle={overlays_idle} merges={merges_into_base} legacy={} over={}", self.tiled_layers_on, self.tiled_base, base_end, tile_layers.is_some(), whole_origin, tiled::needs_whole_paint(&page.display_list.items[..base_end]), self.tile_transport, plan.is_some(), self.legacy_scroll, self.layer_tiles.over_budget()));
        }
        // (tiles, device origin of the window): what the frame carries.
        let mut exported: Option<(Vec<super::tiles::TileUpdate>, (i32, i32))> = None;
        if !tiled_ok {
            // Painted another way: what the tiles hold is out of date.
            self.tiles.reset();
        }
        self.tiles.set_compose(!transport);
        if tiled_ok {
            let dev_origin = ((origin.0 * s).round() as i32, (origin.1 * s).round() as i32);
            let mut canvas = None;
            let mut reuse = None;
            let mut damage = None;
            let mut list_changed = true;
            let mut same_grid = false;
            if let Some(c) = self.cache.take() {
                old_origin = Some(c.origin);
                // Tiles that travel as tiles keep their pixels when the window changes its height (the
                // margins change with the speed of the scroll); a canvas must keep its size to be reused.
                let same_size = if transport { c.canvas.tiled_size().is_some_and(|(cw, ch)| cw == w && (ch == h || self.ahead_on)) } else { c.canvas.width() == w && c.canvas.height() == h };
                let kinds = same_kinds(&c);
                let same = (kinds || (transport && !no_split_reuse())) && c.fixed_scroll == fixed_scroll && (c.scale - s).abs() < 1e-4
                    && same_size && c.origin.0 == origin.0
                    && self.tiles.canvas_origin().is_some_and(|o| o == ((c.origin.0 * s).round() as i32, (c.origin.1 * s).round() as i32));
                same_grid = same && transport;
                if same {
                    let dy = (dev_origin.1 - (c.origin.1 * s).round() as i32) as i64;
                    // Another plan: what was in the base may be in a layer now and the other way round (a header
                    // that turns sticky). The base is then compared with what the base was.
                    let was = if kinds { self.engine.paint_damage_detail(page, c.origin) } else { self.engine.paint_damage_of_base(page, c.origin, c.fixed_split.as_ref().map(|k| k.0), base_end) };
                    damage = was.map(|(d, changed)| {
                        list_changed = changed;
                        d.into_iter().map(|r| Rect::new(r.x + c.origin.0, r.y + c.origin.1, r.w, r.h)).collect::<Vec<_>>()
                    });
                    pp.reason = if damage.is_some() { "tiles" } else { "tiles-damage-none" };
                    pp.dy = dy;
                    if transport {
                        // The tiles are the base's pixels: nothing to shift.
                        if dy.unsigned_abs() < h as u64 {
                            reuse = Some(dy);
                        }
                    } else {
                        let mut cv = c.canvas.into_canvas();
                        if dy.unsigned_abs() < h as u64 {
                            shift_rows(&mut cv, dy);
                            reuse = Some(dy);
                        }
                        canvas = Some(cv);
                    }
                } else {
                    pp.reason = "tiles-incompatible";
                    canvas = c.canvas.into_spare();
                }
            }
            let sticky: Vec<usize> = page.display_list.sticky.iter().map(|p| p.item).filter(|&i| i < base_end).collect();
            let input = tiled::Input {
                items: &page.display_list.items[..base_end],
                sticky,
                fonts: &page.fonts,
                scale: s,
                origin: dev_origin,
                size: (w, h),
                background,
                list_paints_it,
                damage: if reuse.is_some() { damage } else { None },
                focus_row: ((sy + vp.height / 2.0) * s) as i32,
                view_rows: ((sy * s).floor() as i32, ((sy + vp.height) * s).ceil() as i32),
                scroll_dir: dir as i32,
                list_changed,
            };
            if self.ahead_on {
                // Keep the pixels of the viewport and of the margin the scroll wants ahead (and a little behind).
                let (mt, mb) = margins_now;
                let vh_dev = vp.height * s;
                let protect = (input.view_rows.0 - (mt * vh_dev) as i32, input.view_rows.1 + (mb * vh_dev) as i32);
                let base_budget = tiled::budget_for((w, h));
                #[cfg(target_os = "android")]
                let base_budget = base_budget.min(tiled_layers::SLOT_PIXELS.saturating_sub(self.zoom.detail.bytes() + if tile_layers.is_some() { self.layer_tiles.pixel_bytes() } else { 0 }));
                self.tiles.set_limits(base_budget, Some(protect));
            }
            let canvas = if transport { Canvas::new(1, 1) } else { canvas.filter(|c| c.width == w && c.height == h).unwrap_or_else(|| Canvas::new(w, h)) };
            let list_changed_now = input.damage.is_none() || (input.list_changed && input.damage.as_ref().is_some_and(|d| !d.is_empty()));
            if same_grid { self.tiles.adopt(from_far); }
            let out = self.tiles.update(canvas, reuse, &input);
            if transport {
                exported = Some((self.tiles.export(dev_origin, (w, h)), dev_origin));
                if self.far.is_some() && content_h > vp.height {
                    // What the rows a long fling can reach are painted from, prepared once this thread has nothing else to do.
                    let reach = (vp.height * s * FAR_REACH) as i32;
                    let page_rows = (content_h * s).ceil() as i32 + tiled::TILE as i32;
                    let rows = ((input.view_rows.0 - reach).max(0).div_euclid(tiled::TILE as i32) * tiled::TILE as i32, (input.view_rows.1 + reach).min(page_rows));
                    // Again when the page changed or the scroll nears their end.
                    let known = self.far_rows.is_some_and(|(a, b)| rows.0 >= a - reach / 2 && rows.1 <= b + reach / 2);
                    let layers = tile_layers.as_ref().map_or(0, |_| self.layer_tiles.generation());
                    let same = known && self.far_next.is_none() && !list_changed_now && layers == self.far_layers;
                    self.far_next = (!same).then(|| FarNext {
                        items: (page.display_list.items.as_ptr() as usize, page.display_list.items.len()),
                        base_end, rows, layers,
                        x: input.origin.0, width: w, scale: s, background: input.background,
                        frames: tile_layers.clone().unwrap_or_default(),
                    });
                }
            }
            scrollstats::add(Stat::TilesRastered, out.work.rastered as u64);
            scrollstats::add(Stat::TilesReused, out.work.reused as u64);
            scrollstats::add(Stat::AheadPending, out.work.pending as u64);
            scrollstats::add(Stat::TilesProgressive, out.work.progressive as u64);
            scrollstats::add(Stat::TileRasterUs, out.work.raster_ns / 1000);
            scrollstats::add(Stat::TileIndexUs, out.work.index_ns / 1000);
            self.paint_stats.tiles_rastered += out.work.rastered as u64;
            self.paint_stats.tiles_reused += out.work.reused as u64;
            self.paint_stats.tile_nanos += out.work.raster_ns;
            self.paint_stats.tiled_paints += 1;
            self.paint_stats.tiles_arrived += out.work.arrived as u64;
            self.paint_stats.tiles_sync += out.work.sync as u64;
            self.paint_stats.index_builds += out.work.index_built as u64;
            match reuse {
                Some(dy) => {
                    let area: f32 = out.regions.iter().map(|r| r.w * r.h).sum();
                    pp.area = area as u64;
                    pp.regions = out.regions.len() as u32;
                    scrollstats::count(Stat::Partial);
                    self.paint_stats.partial += 1;
                    self.paint_stats.partial_area += area as u64;
                    PARTIAL_PAINTS.fetch_add(1, Ordering::Relaxed);
                    update = Some((dy, out.regions));
                    partial = Some(out.canvas);
                }
                None => {
                    if pp.reason.is_empty() { pp.reason = "tiles-new"; }
                    fresh_tiled = Some(out.canvas);
                }
            }
        } else if let Some(c) = self.cache.take() {
            old_origin = Some(c.origin);
            // With content that follows the scroll position the pixels can only be
            // kept while the viewport stays where it was (a video frame, a timer or an
            // animation changed the page, not the scroll): the damage is then relative
            // to that same viewport, and the canvas has not moved.
            let can_reuse = same_kinds(&c) && c.fixed_scroll == fixed_scroll
                && (fixed_scroll.is_none() || ((video_update || !no_fixed_scroll_reuse()) && c.origin == origin));
            // A canvas of another height (the margins follow the speed of the scroll) keeps the
            // rows both canvases cover: only the rows it did not have are painted.
            let old_h = c.canvas.height();
            let compatible = can_reuse && s >= 1.0 && (c.scale - s).abs() < 1e-4 && c.canvas.width() == w && old_h > 0 && c.origin.0 == origin.0
                && (old_h == h || !no_canvas_reshape());
            let shift = (origin.1 - c.origin.1) * s;
            let dy = shift.round() as i64;
            let exact = (shift - dy as f32).abs() < 0.01 && dy.unsigned_abs() < h.min(old_h) as u64;
            let old_damage_origin = c.fixed_scroll.unwrap_or(c.origin);
            let damage = if compatible && exact {
                // Only the rows the canvas will hold are painted; pieces moving elsewhere do not count.
                let window = Rect::new(-16.0, (origin.1 - old_damage_origin.1) - 16.0, w as f32 / s + 32.0, h as f32 / s + 32.0);
                self.engine.paint_damage_since_in(page, old_damage_origin, window)
            } else {
                None
            };
            pp.reason = if !can_reuse { "no-reuse" } else if !compatible { "incompatible" } else if !exact { "inexact-shift" } else if damage.is_none() { "damage-none" } else { "damage" };
            pp.dy = dy;
            if scrollstats::on() {
                scrollstats::trace(&format!("reuse depends_on_scroll={} layers_free={} scroll_free={scroll_free} reusable={reusable} backdrop={backdrop} fixed_scroll={} split_same={} can_reuse={can_reuse} compatible={compatible} exact={exact} dy={dy} canvas={}x{} want={w}x{h} scale_same={} origin_x_same={} damage={}",
                    page.layout.depends_on_page_scroll(), plan.as_ref().map_or(false, |p| layers_are_scroll_free(&page.display_list, p, &still)),
                    fixed_scroll.is_some(), same_split(&c), c.canvas.width(), c.canvas.height(), (c.scale - s).abs() < 1e-4, c.origin.0 == origin.0, damage.as_ref().map_or("none".to_string(), |d| format!("{}r/{:.0}css2", d.len(), d.iter().map(|r| r.w * r.h).sum::<f32>()))));
            }
            if scrollstats::on() && damage.is_none() && compatible && exact {
                scrollstats::trace(&format!("damage-none {}", self.engine.paint_damage_diag(page, old_damage_origin)));
            }
            let cv = c.canvas;
            match damage {
                Some(damage) => {
                    let mut cv = cv.into_canvas();
                    let exposed = reshape_rows(&mut cv, dy, h);
                    // Damage (CSS px relative to the old origin) → device px now.
                    let mut regions: Vec<Rect> = damage.iter().map(|r| Rect::new(r.x * s, (r.y + old_damage_origin.1 - origin.1) * s, r.w * s, r.h * s)).collect();
                    // The rows the old pixels do not reach.
                    for (top, bottom) in exposed {
                        regions.push(Rect::new(0.0, top as f32, w as f32, (bottom - top) as f32));
                    }
                    let full = Rect::new(0.0, 0.0, w as f32, h as f32);
                    let mut regions = rabbithole_engine::layout::merge_damage(regions);
                    if dy != 0 || old_h != h {
                        // The rows a scroll exposes may cut a 3D group, which is painted in one piece.
                        let css = |r: &Rect| Rect::new(r.x / s, r.y / s, r.w / s, r.h / s);
                        let kept = Rect::new(0.0, -dy as f32, w as f32, old_h as f32);
                        regions = rabbithole_engine::layout::hold_groups_moved(&page.display_list.items[..base_end], regions.iter().map(css).collect(), origin, Some((css(&kept), css(&full))))
                            .map_or(vec![full], |held| held.iter().map(|r| Rect::new(r.x * s, r.y * s, r.w * s, r.h * s)).collect());
                    }
                    let regions: Vec<Rect> = regions
                        .into_iter()
                        .map(|r| r.intersect(&full))
                        .filter(|r| !r.is_empty())
                        .map(|r| Rect::new(r.x.floor(), r.y.floor(), r.right().ceil() - r.x.floor(), r.bottom().ceil() - r.y.floor()))
                        .collect();
                    let area: f32 = regions.iter().map(|r| r.w * r.h).sum();
                    pp.area = area as u64;
                    pp.regions = regions.len() as u32;
                    if area > 0.6 * w as f32 * h as f32 { pp.reason = "area>0.6"; }
                    if area <= 0.6 * w as f32 * h as f32 {
                        for r in &regions {
                            cv.push_clip(*r);
                            cv.fill_rect(*r, Color::WHITE);
                            if !list_paints_it {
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
                    if cv.width() == w && cv.height() == h {
                        spare = cv.into_spare();
                    }
                }
            }
        }
        let partial_paint = partial.is_some();
        // Partial paint with no device row to repaint and no shift: every base
        // pixel (and every fixed pixel) is as it was.
        let no_pixel_damage = !no_damage_off() && update.as_ref().is_some_and(|(dy, regions)| *dy == 0 && regions.is_empty());
        // Paints that change no pixel: animations nobody can see. Let them advance
        // less often until a paint changes something (or the UI sends a message).
        if page.anim.throttle_ms > 0.0 { self.paint_stats.throttled += 1; }
        self.quiet_paints = if no_pixel_damage && partial_paint { self.quiet_paints.saturating_add(1) } else { 0 };
        page.anim.throttle_ms = if self.quiet_paints >= 2 && !anim_throttle_off() { ANIM_QUIET_MS } else { 0.0 };
        pp.partial = partial_paint;
        if pp.reason.is_empty() { pp.reason = "no-cache"; }
        let mut cv = match partial {
            Some(c) => c,
            None if fresh_tiled.is_some() => {
                scrollstats::count(Stat::Full);
                self.paint_stats.full += 1;
                fresh_tiled.take().expect("tiled canvas")
            }
            None => {
                let mut cv = spare.unwrap_or_else(|| Canvas::new(w, h));
                cv.clear(Color::WHITE);
                if !list_paints_it {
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
        pp.base_us = pp_base_t.elapsed().as_micros() as u64;
        if pp_items { pp.profile = rabbithole_engine::layout::paint::take_item_profile(); }
        let pp_copy_t = Instant::now();
        let copy_t = scrollstats::start();
        // With layers, UI highlights are layers too and the frame's pixels
        // are a plain copy of the page canvas; otherwise they are painted
        // over a copy.
        // A paint with no pixel to change and nothing drawn over the page, after a frame
        // the UI has, may need no frame at all: its pixels are copied only if it does.
        let defer_copy = !transport && plan.is_none() && !self.zoom.on() && no_pixel_damage && partial_paint && overlays_idle && !skip_send_off()
            && video_paint.is_none() && !video_update && self.last_sent.as_ref().is_some_and(|l| l.layers.is_empty());
        // The frame can use the cache's own pixels when nothing is painted over
        // them (layers carry the overlays; with no plan an idle overlay set
        // draws nothing): no copy at all.
        let share_base = !transport && share_canvas() && (plan.is_some() || overlays_idle);
        let (mut frame_canvas, frame_pixels) = match &plan {
            _ if defer_copy || share_base || transport => (Canvas::new(1, 1), None),
            Some(_) => {
                scrollstats::add(Stat::CopyBytes, cv.data.len() as u64 * 4);
                (Canvas::new(1, 1), Some(Pixels::from_slice(w, h, &cv.data)))
            }
            // One pass over the page canvas (no fill before the copy).
            None => {
                scrollstats::add(Stat::CopyBytes, cv.data.len() as u64 * 4);
                (Canvas::from_pixels(w, h, cv.data.clone()), None)
            }
        };
        // Layers anchored to the document can follow the canvas too.
        let layer_update = update.as_ref().filter(|_| {
            let (Some(plan), Some(old)) = (&plan, old_origin) else { return false };
            self.layer_cache.iter().all(|c| matches!(c.kind, LayerKind::Fixed | LayerKind::Scroll | LayerKind::Sticky(_)) && c.key.0 == w && c.key.2 == s
                && (c.motion == LayerMotion::Fixed || c.key.4 == old))
                && self.layer_cache.iter().map(|c| c.kind).eq(plan.layers.iter().map(|l| l.0).filter(|k| !matches!(k, LayerKind::FixedBackdrop | LayerKind::StickyBackdrop(_))))
        });
        scrollstats::end(Stat::CopyUs, copy_t);
        pp.copy_us = pp_copy_t.elapsed().as_micros() as u64;
        pp.layers_n = plan.as_ref().map_or(0, |p| p.layers.len() as u32);
        if scrollstats::on() {
            scrollstats::trace(&format!("layer_update={} base_update={} cache_kinds_ok={}", layer_update.is_some(), update.is_some(), self.layer_cache.len()));
        }
        let layers_t = scrollstats::start();
        let pp_layers_t = Instant::now();
        let mut layers = Vec::new();
        let mut cache = Vec::new();
        let mut backdrops = std::mem::take(&mut self.backdrop_cache);
        // Which items went into which layer of the frame (counted from the base), for
        // what lies under its remote frames.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        let unders_due = self.remote.has_children();
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        let mut under_runs = if unders_due { vec![UnderRun { items: UnderItems::Range(0..base_end), layer: 0, motion: LayerMotion::Scroll }] } else { Vec::new() };
        if let Some(frames) = &tile_layers {
            // Tiled layers: bands over the canvas, or tiles in the frame.
            if !transport {
                for f in frames.iter() {
                    if let Some(l) = self.layer_tiles.page_layer(f) {
                        layers.push(l);
                        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                        if let (true, Some(p)) = (unders_due, &plan) {
                            under_runs.extend(self.layer_tiles.under_items(f, &p.layers).map(|items| UnderRun { items, layer: layers.len() as u16, motion: f.motion }));
                        }
                    }
                }
            }
        }
        // With the base as tiles, the rows a backdrop layer reads come from them (no canvas exists).
        let below_tiles = (transport && backdrop && tile_layers.is_none()).then(|| {
            let (updates, dev_origin) = exported.as_ref().expect("exported tiles");
            super::tiles::TiledFrame::new(tile_tree(*dev_origin, (w, h), s, background), updates.clone())
        });
        if let Some(plan) = plan.as_ref().filter(|_| tile_layers.is_none()) {
            let fonts = page.fonts.selection_generation();
            let viewport = (page.viewport.width, page.viewport.height);
            for (kind, range) in &plan.layers {
                let items = &page.display_list.items[range.clone()];
                let kind = *kind;
                if kind == LayerKind::FixedBackdrop {
                    // Depends on the pixels below: painted again when they change.
                    let t = Instant::now();
                    let bd_t = Instant::now();
                    let key = (w, self.view.height, s, fonts);
                    let at = (origin, (sx, sy));
                    let old = backdrops.iter().position(|c| c.key == key && DisplayList::same_fixed_items(&c.items, items)).map(|i| backdrops.swap_remove(i));
                    // Nothing changed below it: neither the page's pixels nor its place nor the layers between.
                    let untouched = no_pixel_damage && partial_paint && video_paint.is_none() && !video_update
                        && old.as_ref().is_some_and(|c| c.at == at && c.under.len() == layers.len() && c.under.iter().zip(&layers).all(|(a, b)| Arc::ptr_eq(a, b)));
                    let below = || match &below_tiles {
                        Some(tf) => viewport_below_tiles(tf, background, origin, (sx, sy), s, (w, self.view.height), &layers),
                        None => viewport_below(&cv, background, origin, (sx, sy), s, self.view.height, &layers),
                    };
                    let (how, cached) = match old {
                        Some(c) if untouched => {
                            if verify_backdrops() {
                                assert!(PageLayer::fixed_backdrop_reads(items, s, &below()) == c.read, "the page changed under a backdrop layer without damage");
                            }
                            ("fixed backdrop layer, untouched", c)
                        }
                        old => {
                            let below = below();
                            let read = PageLayer::fixed_backdrop_reads(items, s, &below);
                            let (how, layer) = match old {
                                Some(c) if c.read == read => ("fixed backdrop layer, same below", c.layer),
                                old => {
                                    self.paint_stats.backdrop_rasters += 1;
                                    let before = old.as_ref().map(|c| &*c.layer);
                                    (if before.is_some() { "fixed backdrop layer, effects only" } else { "fixed backdrop layer" },
                                        Arc::new(PageLayer::fixed_backdrop(items, w, self.view.height, s, &page.fonts, &below, before)))
                                }
                            };
                            (how, CachedBackdrop { key, items: items.to_vec(), at, under: layers.clone(), read, layer })
                        }
                    };
                    debug_time(how, t);
                    pp.backdrop_us += bd_t.elapsed().as_micros() as u64;
                    if !cached.layer.is_empty() { layers.push(cached.layer.clone()); }
                    self.backdrop_cache.push(cached);
                    continue;
                }
                if let LayerKind::StickyBackdrop(n) = kind {
                    // Depends on the pixels below: painted every frame.
                    let t = Instant::now();
                    let bd_t = Instant::now();
                    let motion = LayerMotion::Sticky { patch: page.display_list.sticky[n], viewport, at: page.page_scroll };
                    let layer = PageLayer::scrolling_backdrop_rows(items, w, h, s, &page.fonts, origin, fixed_origin, motion, |top, bottom| {
                        let mut below = match &below_tiles {
                            Some(tf) => tile_rows(tf, background, w, top, bottom),
                            None => {
                                let from = top as usize * w as usize;
                                let to = bottom as usize * w as usize;
                                Canvas::from_pixels(w, bottom - top, cv.data[from..to].to_vec())
                            }
                        };
                        paint_layer_rows(&mut below, top, fixed_origin, s, (sx, sy), &layers);
                        below
                    });
                    debug_time("sticky backdrop layer", t);
                    pp.backdrop_us += bd_t.elapsed().as_micros() as u64;
                    if !layer.is_empty() { layers.push(Arc::new(layer)); }
                    continue;
                }
                let (motion, key) = match kind {
                    LayerKind::Fixed | LayerKind::FixedBackdrop => (LayerMotion::Fixed, (w, self.view.height, s, fonts, (0.0, 0.0), (0.0, 0.0))),
                    LayerKind::Scroll | LayerKind::Animated(_) => (LayerMotion::Scroll, (w, h, s, fonts, origin, fixed_origin)),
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
                // The display list changed but no pixel did (the damage of this
                // paint is empty, and the cached layers are the previous paint's,
                // one for one): the same raster still shows the layer. That damage is
                // what the page's canvas shows of it: a fixed run lies on the viewport,
                // outside the canvas once the page has scrolled, so what its own items
                // changed there is looked at too.
                let no_damage_reuse = |reuse: Option<Arc<PageLayer>>| -> Option<Arc<PageLayer>> {
                    if reuse.is_some() || !no_pixel_damage || kind != LayerKind::Fixed { return reuse; }
                    let old = self.layer_cache.get(cache.len())?;
                    let animated = items.iter().any(|i| matches!(i, DisplayItem::Image { image, .. } | DisplayItem::ImageTiled { image, .. } if image.is_animated()));
                    if old.kind != kind || old.motion != motion || old.key != key || animated { return None; }
                    let seen = Rect::new(-2.0 / s, -2.0 / s, (w as f32 + 4.0) / s, (self.view.height as f32 + 4.0) / s);
                    let unseen = |r: &Rect| r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite() && r.intersect(&seen).is_empty();
                    rabbithole_engine::layout::items_damage(&old.items, items, (0.0, 0.0))?.iter().all(unseen).then(|| old.layer.clone())
                };
                let reuse = no_damage_reuse(reuse);
                let moved = || -> Option<Arc<PageLayer>> {
                    // The same run of the previous frame, shifted with the canvas.
                    if kind != LayerKind::Scroll { return None; }
                    let old = self.layer_cache.get(cache.len())?;
                    if old.kind != kind || old.key.0 != w || old.key.2 != s || old.key.3 != fonts { return None; }
                    // Base tiles can be newly exposed or evicted even where
                    // this document layer still has all its pixels. Prefer the
                    // damage of this independent run over the base tile grid.
                    let own = if reusable && independent_before && !nested_sticky && old_origin == Some(old.key.4) {
                        scroll_layer_rows((&old.items, old.key.4, old.key.1), (items, origin, h), s)
                    } else { None };
                    let (dy, rows) = if let Some(shift) = own {
                        shift
                    } else {
                        let (dy, regions) = layer_update.filter(|_| old.key.1 == h)?;
                        let rows = regions.iter().map(|r| (r.y.max(0.0) as u32, (r.bottom().ceil().max(0.0) as u32).min(h))).filter(|r| r.0 < r.1).collect();
                        (*dy, rows)
                    };
                    let rows = hold_group_rows(items, rows, origin, dy, (old.key.1, h), w, s)?;
                    Some(Arc::new(old.layer.shifted(w, h, dy, &rows, |canvas, a, b| {
                        PageLayer::paint_scroll_rows(items, canvas, a, b, s, &page.fonts, origin, fixed_origin);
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
                    None if motion == LayerMotion::Fixed => {
                        self.paint_stats.layer_rasters += 1;
                        // Only what changed since the cached raster of this run, when that gives the same pixels.
                        let patched = self.layer_cache.get(cache.len())
                            .filter(|c| c.kind == kind && c.motion == motion && c.key == key)
                            .and_then(|c| c.layer.fixed_patched(&c.items, items, w, self.view.height, s, &page.fonts));
                        match patched {
                            Some((layer, area)) => {
                                how = "patched";
                                self.paint_stats.layer_patches += 1;
                                self.paint_stats.layer_raster_area += area;
                                if scrollstats::on() { scrollstats::trace(&format!("layer patched area={area} of={}", u64::from(w) * u64::from(self.view.height))); }
                                Arc::new(layer)
                            }
                            None => {
                                how = "fixed";
                                self.paint_stats.layer_raster_area += u64::from(w) * u64::from(self.view.height);
                                Arc::new(PageLayer::fixed(items, w, self.view.height, s, &page.fonts))
                            }
                        }
                    }
                    None => match moved() {
                        Some(layer) => { how = "moved"; layer }
                        None => { how = "raster"; Arc::new(PageLayer::scrolling(items, w, h, s, &page.fonts, origin, fixed_origin, motion)) }
                    },
                };
                if let Some(t) = trace_t {
                    trace_layer(kind, how, items.len(), t.elapsed(), rabbithole_engine::layout::paint::take_item_profile());
                }
                if !layer.is_empty() {
                    layers.push(layer.clone());
                    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                    if unders_due { under_runs.push(UnderRun { items: UnderItems::Range(range.clone()), layer: layers.len() as u16, motion }); }
                }
                cache.push(CachedLayer { kind, motion, key, items: items.to_vec(), layer });
            }
        }
        self.layer_cache = cache;
        scrollstats::end(Stat::LayersUs, layers_t);
        pp.layers_us = pp_layers_t.elapsed().as_micros() as u64;
        let pp_tail_t = Instant::now();
        let tail_t = scrollstats::start();
        let raster_end = video_paint.map(|_| Instant::now());
        self.engine.mark_painted(page, damage_origin);
        if let Some(ms) = tail_t.map(|t| t.elapsed().as_secs_f64() * 1000.0).filter(|&ms| ms > 4.0) { scrollstats::trace(&format!("mark painted ms={ms:.1}")); }
        page.incr.video_frame_pending = false;
        // UI highlights and carets go above the page's own layers. A frame with
        // any of them, or with layers merged or flattened into its pixels, is
        // never taken for a repeat of the last one.
        let mut pure_frame = plan.is_some() || defer_copy || transport;
        if defer_copy || (transport && plan.is_none()) {
        } else if plan.is_none() {
            self.paint_overlays(&mut frame_canvas, Overlays::All, origin, (origin.0 - sx, origin.1 - sy));
        } else {
            // Rings of fixed elements stay with them; the rest scrolls.
            for (part, height, motion) in [(Overlays::Scrolling, h, LayerMotion::Scroll), (Overlays::Fixed, self.view.height, LayerMotion::Fixed)] {
                let Some((top, bottom)) = self.overlay_rows(part, origin, (0.0, 0.0), height) else { continue };
                pure_frame = false;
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
        let no_layers = layers.is_empty() && tile_layers.is_none();
        // Layers beyond the mobile budget are flattened into the base's pixels (below). A tile
        // frame has none: compose them from the tiles this once, and send the frame as a canvas.
        // (Not when the plan's layers are tiles, animated ones included: they travel in the frame,
        // and their budget is the layer pixel budget.)
        #[cfg(target_os = "android")]
        let mut frame_pixels = frame_pixels;
        #[cfg(target_os = "android")]
        if exported.is_some() && tile_layers.is_none() && crate::lab::isolated() && !mobile_layers_fit(&layers) {
            if let Some((updates, dev_origin)) = exported.take() {
                let background = if background.a > 0 { background } else { Color::WHITE };
                let composed = super::tiles::TiledFrame::new(tile_tree(dev_origin, (w, h), s, background), updates).compose(0, Color { a: 255, ..background }.to_u32());
                if let super::frame::PixelData::Owned(data) = &composed.data {
                    cv = Canvas::from_pixels(w, h, data.clone());
                }
                frame_pixels = Some(composed);
                pure_frame = false;
            }
        }
        #[cfg(target_os = "android")]
        let mut merged = false;
        #[cfg(target_os = "android")]
        let frame_pixels = if !clear && share_base && !defer_copy && plan.is_some() && frame_pixels.is_none() && scroll_rows_can_merge(&layers, nested_sticky) {
            // Merging paints into the frame's pixels: they need their own copy.
            // (Not when every scrolling layer lies above a layer that can draw
            // anywhere, such as a fixed header: nothing would be merged.)
            scrollstats::add(Stat::CopyBytes, cv.data.len() as u64 * 4);
            Some(Pixels::from_slice(w, h, &cv.data))
        } else {
            frame_pixels
        };
        #[cfg(target_os = "android")]
        let frame_pixels = match frame_pixels {
            Some(Pixels { width, height, data: super::frame::PixelData::Owned(data) }) if !clear && layers.iter().any(|l| l.motion == LayerMotion::Scroll) => {
                merged = true;
                pure_frame = false;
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
        if tile_layers.is_none() && crate::lab::isolated() && !mobile_layers_fit(&layers) {
            layers = layers.iter().map(|l| Arc::new(l.cropped())).collect();
        }
        #[cfg(target_os = "android")]
        let flattened = tile_layers.is_none() && crate::lab::isolated() && !mobile_layers_fit(&layers);
        #[cfg(target_os = "android")]
        if flattened { pure_frame = false; }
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
                self.backdrop_cache.clear();
            }
            (Some(Pixels::from_canvas(&mut canvas)), true)
        } else {
            (frame_pixels, scroll_dependent)
        };
        // Merged rows move with the canvas exactly as their layers did:
        // only a flattened frame (or one without layers) is held.
        #[cfg(target_os = "android")]
        let hold_scroll = crate::lab::isolated() && has_page_fixed && (no_layers || flattened) && scroll_dependent;
        // The bands of a clear document travel inside the frame message, which
        // is bounded: past the bound, they are flattened and sent opaque.
        let oversized = clear && exported.is_none() && layers.iter().map(|l| l.approx_bytes()).sum::<usize>() > CLEAR_LAYER_BYTES;
        let (frame_pixels, scroll_dependent) = if oversized {
            pure_frame = false;
            let mut canvas = canvas_below(&cv, fixed_origin, s, (sx, sy), &layers);
            let moving = layers.iter().any(|l| l.motion != LayerMotion::Scroll);
            layers.clear();
            (Some(Pixels::from_canvas(&mut canvas)), scroll_dependent || moving)
        } else {
            (frame_pixels, scroll_dependent)
        };
        #[cfg(target_os = "android")]
        let whole = !flattened && !oversized;
        #[cfg(not(target_os = "android"))]
        let whole = !oversized;
        let mut cache_canvas = std::mem::replace(&mut cv, Canvas::new(1, 1));
        // The frame and the cache hold one buffer; the next paint takes it back
        // once the frame is gone.
        let shared_buf = ((defer_copy || share_base) && !transport && frame_pixels.is_none()).then(|| Arc::new(super::frame::SharedBuf(std::mem::take(&mut cache_canvas.data))));
        let cache_canvas = match &shared_buf {
            Some(buf) => CacheCanvas::Shared { width: cache_canvas.width, height: cache_canvas.height, buf: buf.clone() },
            None if transport => CacheCanvas::Tiled { width: w, height: h },
            None => CacheCanvas::Own(cache_canvas),
        };
        self.cache = Some(PaintCache { fixed_tail, fixed_split: split_kinds, fixed_scroll, stuck, clear, canvas: cache_canvas, origin, scale: s });

        let put_off = transport && self.scrolls_now() && self.page.as_ref().is_some_and(|p| p.has_video_sources());
        let page = self.page.as_mut().expect("page");
        let mut buttons = Vec::new();
        collect_blocked_buttons(page, &mut buttons);
        self.blocked_buttons = buttons.iter().map(|(n, r, _)| (*n, *r)).collect();
        let blocked_buttons: Vec<(Rect, bool)> = buttons.iter().map(|(_, r, s)| (*r, *s)).collect();
        let mut containers = Vec::new();
        collect_scroll_containers(&page.layout.root, false, &mut containers);
        collect_frame_containers(page, (0.0, 0.0), None, &mut containers);
        let touch_areas = self.engine.touch_areas(page);
        self.sent_touch_areas = touch_areas.clone();
        let covered = Rect::new(origin.0, origin.1, w as f32 / s, h as f32 / s);
        self.frame_seq += 1;
        let viewport = Rect::new(sx, sy, vp.width, vp.height);
        // The inspector, find bar and text edits are painted over the page
        // and would be covered by a video layer. A focus ring only matters
        // when it overlaps a video (a tapped control often keeps focus).
        self.videos_put_off = put_off && page.hold_video_layers();
        let video: Vec<VideoLayer> = if self.videos_put_off {
            Vec::new()
        } else if self.inspect.is_none() && self.edit.is_none() && self.find.query.is_empty() {
            let ring = Self::ring_node(self.focus, self.edit.as_ref().map(|e| e.node), page).and_then(|n| page.rect_of(n)).map(|r| Rect::new(r.x - 4.0, r.y - 4.0, r.w + 8.0, r.h + 8.0));
            let planes_t = scrollstats::start();
            let planes = page.video_planes_in_raster(viewport, s, origin.1);
            if let Some(ms) = planes_t.map(|t| t.elapsed().as_secs_f64() * 1000.0).filter(|&ms| ms > 4.0) {
                scrollstats::trace(&format!("video planes={} ms={ms:.1} clips={:?}", planes.len(), planes.iter().map(|p| p.0.device_clip()).collect::<Vec<_>>()));
            }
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
        self.video_places = video.iter().map(VideoLayer::place).collect();
        scrollstats::end(Stat::TailUs, tail_t);
        let pixels_t = scrollstats::start();
        let canvas = Arc::new(match (&shared_buf, defer_copy) {
            (_, true) => Pixels::from_slice(1, 1, &[0]),
            (None, false) if exported.is_some() => Pixels::default(),
            (Some(buf), false) => Pixels::from_shared(w, h, buf.clone()),
            (None, false) => frame_pixels.unwrap_or_else(|| {
                Pixels::from_canvas(&mut frame_canvas)
            }),
        });
        scrollstats::end(Stat::CopyUs, pixels_t);
        let tail2_t = scrollstats::start();
        // Under the owner's own translucent layers the markers are changed:
        // ship how, over this viewport, with the frame they belong to.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        let mattes = if self.remote.has_children() {
            Arc::new(page.remote_frame_mattes(s, (sx, sy), (self.view.width, self.view.height)))
        } else {
            Arc::default()
        };
        // What lies under the remote frames inside their own layers, for those without a background.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        let unders = if unders_due {
            if let (true, Some(frames), Some(p)) = (transport, &tile_layers, &plan) {
                under_runs.extend(frames.iter().enumerate().filter_map(|(i, f)| {
                    self.layer_tiles.under_items(f, &p.layers).map(|items| UnderRun { items, layer: i as u16 + 1, motion: f.motion })
                }));
            }
            #[cfg(target_os = "android")]
            if flattened {
                // Everything went into the base, at the painted scroll.
                under_runs = vec![UnderRun { items: UnderItems::Range(0..page.display_list.items.len()), layer: 0, motion: LayerMotion::Scroll }];
            } else if merged {
                // Rows of some layers went into the base: which ones is not known here.
                under_runs.clear();
            }
            // The bands went into one canvas.
            if oversized { under_runs.clear(); }
            let canvas = UnderCanvas { scale: s, scroll: (sx, sy), origin, size: (w, h), viewport: (self.view.width, self.view.height), fill: if list_paints_it { Color::TRANSPARENT } else { background } };
            Arc::new(page.remote_frame_unders(canvas, &under_runs))
        } else {
            Arc::default()
        };
        let mut frame = Frame {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            mattes,
            // A frame with a video is sent opaque: its picture is composited
            // over the layers against an opaque page.
            backdrop: if clear && whole && video.is_empty() {
                let dark = page.doc.html_element().and_then(|html| page.styles.get(html)).is_some_and(|s| s.color_scheme_dark);
                Backdrop::Clear { dark }
            } else {
                Backdrop::Opaque
            },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            unders,
            #[cfg(target_os = "android")]
            hold_scroll,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            remote_revision: self.remote.revision,
            layers,
            raster_timing: page.raster_video_timing(viewport),
            video,
            seq: self.frame_seq,
            canvas,
            tiles: exported.take().map(|(mut updates, dev_origin)| {
                let mut infos = vec![super::tiles::LayerInfo { id: 0, kind: super::tiles::TileLayerKind::Base, origin_dev: dev_origin, size_dev: (w, h), offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None }];
                for (i, f) in tile_layers.iter().flatten().enumerate() {
                    infos.push(self.layer_tiles.info(f, i as u16 + 1));
                    updates.extend(self.layer_tiles.updates(f, i as u16 + 1));
                }
                super::tiles::TiledFrame::new(Arc::new(super::tiles::LayerTree {
                    layers: infos,
                    scale: s,
                    background: if background.a > 0 { background } else { Color::WHITE },
                }), updates)
            }),
            origin,
            scale: s,
            scroll: (sx, sy),
            content: (page.content_width(), page.content_height()),
            min_scroll_x: page.viewport_scroll_end().0.min(0.0),
            background: if background.a > 0 { background } else { Color::WHITE },
            scroll_containers: Arc::new(containers),
            touch_areas,
            blocked_buttons: Arc::new(blocked_buttons),
        };
        // Layers that read what is below them, from the frame's own tiles.
        for (i, f) in tile_layers.iter().flatten().enumerate() {
            if !self.layer_tiles.reads_below(f) { continue; }
            let bd_t = Instant::now();
            let id = i + 1;
            if self.layer_tiles.fill_backdrop(f, s, &page.fonts, |rects| frame.compose_below(id, f.window.size, rects)) {
                self.paint_stats.backdrop_rasters += 1;
            }
            if let Some(t) = frame.tiles.as_mut() {
                let mut updates = std::mem::take(&mut t.updates);
                updates.retain(|u| u.key.layer as usize != id);
                updates.extend(self.layer_tiles.updates(f, id as u16));
                *t = super::tiles::TiledFrame::new(t.tree.clone(), updates);
            }
            pp.backdrop_us += bd_t.elapsed().as_micros() as u64;
        }
        // (Only what the tiles hold can be painted by `far`.)
        let whole = frame.tiles.is_none();
        self.paint_detail(&mut frame);
        if let Some(t) = frame.tiles.as_mut() {
            self.numbers.settle(t);
        }
        let page = self.page.as_mut().expect("page");
        self.paint_stats.caret_looks = page.incr.caret_looks.get();
        self.paint_stats.nanos += paint_start.elapsed().as_nanos() as u64;
        #[cfg(test)]
        {
            let mut all = TEST_PAINT_STATS.lock().unwrap();
            all.retain(|e| e.0 != self.tab_id);
            all.push((self.tab_id, self.paint_stats));
        }
        self.painted = Some(Painted { covered, scroll: (sx, sy), scale: s, scroll_dependent });
        scrollstats::end(Stat::TailUs, tail2_t);
        pp.tail_us = pp_tail_t.elapsed().as_micros() as u64;
        // A frame equal to the one the UI already has (same pixels, layers,
        // scroll, size and children) is not sent again: timers and animations
        // that change nothing visible would copy a whole frame for nothing.
        let sig = LastSent {
            layers: frame.layers.clone(),
            origin: frame.origin, scale: frame.scale, scroll: frame.scroll, content: frame.content, background: frame.background,
            remote_revision: frame_remote_revision(&frame), mattes: frame_mattes(&frame), containers: frame.scroll_containers.clone(),
            backdrop: frame.backdrop,
            bare: overlays_idle,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            unders: frame.unders.clone(),
            tiles: frame.tiles.as_ref().map(|t| (self.tiles.generation(), t.tree.layers[0].origin_dev, t.tree.layers[0].size_dev, t.tree.layers.iter().map(|l| (l.origin_dev, l.size_dev, l.props, l.backdrop.clone())).collect())),
        };
        let same_as_sent = pure_frame && no_pixel_damage && partial_paint && (plan_is_some || defer_copy || transport) && video_paint.is_none() && !video_update && frame.video.is_empty() && frame.raster_timing.is_none()
            && !skip_send_off()
            && self.last_sent.as_ref().is_some_and(|l| l.layers.len() == sig.layers.len() && l.layers.iter().zip(&sig.layers).all(|(a, b)| Arc::ptr_eq(a, b)) && l.tiles == sig.tiles && l.origin == sig.origin && l.scale == sig.scale && l.scroll == sig.scroll
                && l.content == sig.content && l.background == sig.background && l.remote_revision == sig.remote_revision
                && (Arc::ptr_eq(&l.mattes, &sig.mattes) || *l.mattes == *sig.mattes)
                && l.backdrop == sig.backdrop && l.bare == sig.bare && same_unders(l, &sig)
                && (Arc::ptr_eq(&l.containers, &sig.containers) || *l.containers == *sig.containers));
        if same_as_sent {
            self.frame_seq -= 1;
            self.paint_stats.skipped += 1;
            #[cfg(test)]
            {
                let mut all = TEST_PAINT_STATS.lock().unwrap();
                all.retain(|e| e.0 != self.tab_id);
                all.push((self.tab_id, self.paint_stats));
            }
            pp.skipped = true;
            // (What the browser has: the layers' steps are addressed to that frame.)
            frame.seq = self.frame_seq;
            if let Some(far) = &self.far { far.end_paint(&frame, whole, self.view.height as i32, still_at, self.layer_tiles.dropped(tile_layers.as_deref().unwrap_or_default()), None); }
            pp.total_us = paint_start.elapsed().as_micros() as u64;
            if pp_on { pp.emit(); }
            return;
        }
        if defer_copy {
            // The frame differs from the last one in something besides pixels: it still carries them.
            if let Some(buf) = &shared_buf {
                frame.canvas = Arc::new(Pixels::from_shared(w, h, buf.clone()));
            } else {
                scrollstats::add(Stat::CopyBytes, w as u64 * h as u64 * 4);
                let data = match self.cache.as_ref().map(|c| &c.canvas) {
                    Some(CacheCanvas::Own(c)) => c.data.clone(),
                    Some(CacheCanvas::Shared { buf, .. }) => buf.0.clone(),
                    Some(CacheCanvas::Tiled { .. }) | None => Vec::new(),
                };
                let mut copy = Canvas::from_pixels(w, h, data);
                frame.canvas = Arc::new(Pixels::from_canvas(&mut copy));
            }
        }
        self.last_sent = Some(sig);
        self.shown_from = (only_marks && !self.fast_images_active && frame.video.is_empty() && frame.raster_timing.is_none()).then(|| ShownFrom {
            size: (self.view.width, self.view.height),
            viewport: (vp.width, vp.height),
            scale: s,
            scroll: (sx, sy),
            margins: margins_now,
            scroll_dir: dir as i32,
            fonts: page.fonts.selection_generation(),
            remote_revision: frame_remote_revision(&frame),
            content: frame.content,
            min_scroll_x: frame.min_scroll_x,
            background: page.background,
            fixed: (page.layout.has_sticky_or_fixed(), page.layout.depends_on_page_scroll()),
            containers: frame.scroll_containers.clone(),
            buttons: frame.blocked_buttons.clone(),
            generation: page.incr.generation(),
            marks: marks.clone(),
        });
        // A frame whose animated layers a compositor moves: later ticks may follow it with properties alone.
        self.anim_follow = None;
        if want_layers && !page.display_list.animated.is_empty() {
            self.paint_stats.raster_ticks += 1;
        }
        if let (Some(t), Some(frames)) = (frame.tiles.as_ref(), tile_layers.as_ref()) {
            let layers: Vec<(u16, usize)> = frames.iter().enumerate().filter_map(|(i, f)| f.animated.map(|n| (i as u16 + 1, n))).collect();
            let props: Vec<super::tiles::LayerProps> = layers.iter().filter_map(|(id, _)| t.tree.layers.get(*id as usize).and_then(|l| l.props)).collect();
            if !layers.is_empty() && props.len() == layers.len() {
                self.anim_follow = Some(AnimFollow { seq: frame.seq, layers, props, scroll: (sx, sy), scale: s, size: (self.view.width, self.view.height), remote_revision: frame_remote_revision(&frame), marks });
            }
        }
        tiled::note_still(self.tab_id, false);
        if frame.tiles.is_some() && cfg!(not(target_os = "macos")) { self.quiet_due = Some(Instant::now() + QUIET_AFTER); }
        let pp_send_t = Instant::now();
        match &self.far {
            Some(far) => {
                let (sink, tab, epoch, out) = (&self.sink, self.tab_id, self.epoch, frame.clone());
                far.end_paint(&frame, whole, self.view.height as i32, still_at, self.layer_tiles.dropped(tile_layers.as_deref().unwrap_or_default()), Some(Box::new(move || sink(tab, epoch, FromContent::Frame(out)))));
            }
            None => self.send(FromContent::Frame(frame)),
        }
        if std::mem::take(&mut self.returning) { self.dirty = true; }
        // What the screen shows kept its pixels: the others are decoded
        // after this frame, not beside it.
        if self.active && std::mem::take(&mut self.resting) {
            if let Some(page) = self.page.as_mut() { self.engine.rest_images(page, false); }
        }
        pp.send_us = pp_send_t.elapsed().as_micros() as u64;
        pp.total_us = paint_start.elapsed().as_micros() as u64;
        if pp_on { pp.emit(); }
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
        if self.edit.is_none() {
            if let Some(m) = self.engine.root_marks(page) { add(Some(m.node), m.caret); }
        }
        if let Some(marks) = self.engine.root_marks(page) {
            for r in marks.composed { add(Some(marks.node), Some(r)); }
        }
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
        self.paint_overlays_at(canvas, self.view.scale, part, origin, fixed_at);
    }

    /// [`Worker::paint_overlays`] on a canvas of `s` device px per CSS px.
    fn paint_overlays_at(&self, canvas: &mut Canvas, s: f32, part: Overlays, origin: (f32, f32), fixed_at: (f32, f32)) {
        let Some(page) = self.page.as_ref() else { return };
        // Lines that are so many device px wide grow with a pinch zoom.
        let line = s / self.view.scale;
        let place = |node: Option<NodeId>, r: Rect| {
            self.overlay_origin(page, node, part, origin, fixed_at).map(|o| Rect::new((r.x - o.0) * s, (r.y - o.1) * s, r.w * s, r.h * s))
        };
        if let Some(r) = self.inspect.and_then(|n| page.rect_of(n).and_then(|r| place(Some(n), r))) {
            canvas.fill_rect(r, rabbithole_engine::gfx::Color::rgba(0x6f, 0xa8, 0xdc, 110));
            canvas.stroke_rect(r, [line; 4], [rabbithole_engine::gfx::Color::rgb(0x1a, 0x73, 0xe8); 4], [0; 4], 0.0);
        }
        // The selection inside the text control being edited (document
        // selections are painted with the page).
        if let Some((edit, (a, b))) = self.edit.as_ref().and_then(|e| e.buf.selection().map(|r| (e, r))) {
            if page.control_kind(edit.node) == ControlKind::TextArea {
                let shown = page.rect_of(edit.node).unwrap_or_default();
                for r in page.textarea_selection(&page.fonts, edit.node, a, b) {
                    if let Some(r) = place(Some(edit.node), r.intersect(&shown)) { canvas.fill_rect(r, SELECTION); }
                }
            } else if let Some(screen) = page.rect_of(edit.node).and_then(|r| place(Some(edit.node), r)) {
                let pad = (3.0 * s).min(screen.h / 4.0);
                for (x0, x1) in page.control_spans(&page.fonts, edit.node, a, b) {
                    canvas.fill_rect(Rect::new(screen.x + x0 * s, screen.y + pad, ((x1 - x0) * s).max(1.0), (screen.h - 2.0 * pad).max(2.0)), SELECTION);
                }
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
                canvas.stroke_rect(Rect::new(r.x - 2.0 * line, r.y - 2.0 * line, r.w + 4.0 * line, r.h + 4.0 * line), [2.0 * line; 4], [ACCENT; 4], [0; 4], 3.0 * line);
            }
        }
        if let Some(marks) = self.engine.root_marks(page) {
            for r in marks.composed {
                if let Some(r) = place(Some(marks.node), r) { canvas.fill_rect(r, marks.color); }
            }
        }
        // The caret of an editable element, or of a field in a frame.
        if self.edit.is_none() {
            if let Some(c) = self.engine.root_marks(page).and_then(|m| place(Some(m.node), m.caret?)) {
                canvas.fill_rect(Rect { w: s.max(1.0), ..c }, TEXT);
            }
        }
        if let Some(edit) = &self.edit {
            let area = page.rect_of(edit.node);
            if let Some(screen) = area.and_then(|r| place(Some(edit.node), r)) {
                canvas.stroke_rect(screen, [1.5 * line; 4], [ACCENT; 4], [0; 4], 2.0 * line);
                if page.control_kind(edit.node) == ControlKind::TextArea {
                    let caret = page.textarea_caret(&page.fonts, edit.node, edit.buf.caret).map(|c| Rect { w: 1.0, ..c }.intersect(&area.unwrap_or_default()));
                    if let Some(c) = caret.filter(|c| !c.is_empty()).and_then(|c| place(Some(edit.node), c)) {
                        canvas.fill_rect(Rect { w: s.max(1.0), ..c }, TEXT);
                    }
                } else {
                    let rel = page.caret_x(&page.fonts, edit.node, edit.buf.caret).unwrap_or(4.0);
                    let pad = (3.0 * s).min(screen.h / 4.0);
                    canvas.fill_rect(Rect::new(screen.x + rel * s, screen.y + pad, (1.0 * s).max(1.0), (screen.h - 2.0 * pad).max(2.0)), TEXT);
                }
            }
        }
    }

    // -------------------------------------------------------------- events

    /// Dispatch an event to a node and apply the outcome. Returns
    /// (default prevented, navigated).
    fn dispatch_to(&mut self, node: NodeId, event_type: &str, init: EventInit) -> (bool, bool) {
        let Some(page) = self.page.as_mut() else { return (false, false) };
        // (Without scripts no event reaches the engine, which notes the others.)
        if event_type == "input" {
            page.doc.note_user_entry(node);
        }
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
            let (end_x, end_y) = self.scroll_end();
            let (nx, ny) = (clamp_scroll(x, end_x), y.min(end_y));
            if (nx, ny) != (x, y) {
                self.set_scroll(nx, ny);
            }
            if !self.find.query.is_empty() {
                self.refresh_find(false);
            }
        }
        let titled = self.page.as_mut().is_some_and(|page| std::mem::take(&mut page.script.title_set));
        if out.relayout || titled {
            self.update_title();
        }
        for request in out.new_windows {
            self.send(FromContent::OpenTab(request));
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
        if let Some((x, y)) = out.visual_to {
            self.move_visual(x, y);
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

    /// One finger event (see `ToContent::Touch`). A cancelable `Start` or
    /// `Move` is always answered, even without a page, so the UI never has
    /// to wait for its timeout on a page that is gone.
    #[allow(clippy::too_many_arguments)]
    fn touch(&mut self, seq: u32, phase: ToContentTouch, id: u32, x: f32, y: f32, mods: Modifiers, cancelable: bool) {
        use rabbithole_engine::TouchPhase as P;
        let engine_phase = match phase {
            ToContentTouch::Start => P::Start,
            ToContentTouch::Move => P::Move,
            ToContentTouch::End => P::End,
            ToContentTouch::Cancel => P::Cancel,
        };
        let answer = cancelable && matches!(phase, ToContentTouch::Start | ToContentTouch::Move);
        let result = self.page_op(|engine, page| {
            let mut r = engine.touch(page, engine_phase, id, x, y, mods, cancelable);
            let out = std::mem::take(&mut r.outcome);
            let mut bits = crate::gui::touch::action_bits(r.touch_action);
            // (Asked as the finger goes down: what it scrolls later does not count.)
            if answer && engine_phase == P::Start {
                if engine.pull_reaches_page(page, (x, y)) { bits |= crate::gui::touch::TOUCH_PULLS_PAGE; }
            }
            ((r.prevented, bits, answer && engine.touch_listening(page, id)), out)
        });
        if answer {
            let (prevented, touch_action, listening) = result.unwrap_or((false, crate::gui::touch::TOUCH_ACTION_AUTO, false));
            self.send(FromContent::TouchAck { seq, prevented, touch_action, listening });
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
        // The word being composed ends where it is.
        let composing = self.engine.is_composing(page);
        if composing {
            self.ime_edit(&ImeEdit::Finish);
        }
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
                // A long press of a finger on a text field: its own menu.
                let touch = self.page.as_ref().is_some_and(|p| p.pointer.touch_compat);
                let field = if touch { self.press_field(x, y) } else { None };
                self.send(FromContent::ContextMenu { link, image, has_selection, field });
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

    /// Tell the browser of the text field that has the keyboard, when it or
    /// its text changed. Only where a finger writes: with an on-screen keyboard.
    fn report_text_field(&mut self) {
        let Some(page) = self.page.as_ref().filter(|p| p.pointer.touch_compat) else { return };
        let now = self.engine.text_field(page);
        let field = match (&now, &self.text_field) {
            (Some((field, _)), Some((old, known))) if field.is(old) => known.field,
            (None, None) => return,
            _ => { self.text_fields += 1; self.text_fields }
        };
        let (session, n) = self.ime_seen;
        let now = now.map(|(at, input)| (at, Box::new(FieldText { field, session, n, input })));
        if now.as_ref().map(|t| &t.1) != self.text_field.as_ref().map(|t| &t.1) {
            self.send(FromContent::TextField(now.as_ref().map(|t| t.1.clone())));
            self.dirty = true;
        }
        self.text_field = now;
    }

    fn ime_edit(&mut self, edit: &ImeEdit) {
        let _ = self.page_op(|engine, page| ((), engine.ime_edit(page, edit)));
        self.sync_edit_from_page();
        self.dirty = true;
        if *edit == ImeEdit::Finish { return; }
        self.reveal_caret();
    }

    fn reveal_caret(&mut self) {
        let Some(page) = self.page.as_ref() else { return };
        let Some((node, caret)) = self.engine.text_caret(page) else { return };
        if !in_fixed(page, node) { self.scroll_into_view(caret); }
    }

    /// Focus the text field under a long press, and say what its menu offers.
    fn press_field(&mut self, x: f32, y: f32) -> Option<FieldMenu> {
        self.menu_field = None;
        if let Some(control) = self.page.as_ref()?.text_control_at(x, y) {
            let had_focus = self.edit.as_ref().map(|e| e.node) == Some(control);
            if !had_focus {
                self.begin_edit(control);
            }
            self.sync_edit_from_page();
            let edit = self.edit.as_ref().filter(|e| e.node == control)?;
            if !had_focus || edit.buf.selected_text().is_none() {
                self.place_caret_from_click(control, (x + self.scroll.0, y + self.scroll.1), false);
            }
        } else {
            let out = self.engine.press_field(self.page.as_mut()?, x, y)?;
            self.apply_outcome(out);
        }
        self.dirty = true;
        self.offer_field_menu()
    }

    fn offer_field_menu(&mut self) -> Option<FieldMenu> {
        let (field, menu) = self.engine.field_menu(self.page.as_ref()?)?;
        self.menu_field = Some(field);
        Some(menu)
    }

    /// The user chose `edit` in the menu of a field. Another field, which a
    /// script may have focused since, does not get it.
    fn field_edit(&mut self, edit: FieldEdit) {
        let Some(meant) = self.menu_field.take() else { return };
        let now = self.page.as_ref().and_then(|p| self.engine.field_menu(p));
        if !now.is_some_and(|(field, _)| field.is(&meant)) {
            return;
        }
        let all = edit == FieldEdit::SelectAll;
        if self.edit.is_some() {
            let (key, clipboard) = match edit {
                FieldEdit::Cut => ("x", None),
                FieldEdit::Copy => ("c", None),
                FieldEdit::Paste(text) => ("v", Some(text)),
                FieldEdit::SelectAll => ("a", None),
            };
            let k = KeyInput { key: key.into(), mods: Modifiers { ctrl: true, ..Default::default() }, pressed: true, clipboard, ..Default::default() };
            if all || !self.clipboard_default(&k) {
                self.control_key(&k);
            }
        } else {
            let serial = self.engine.clipboard_serial();
            let Some(page) = self.page.as_mut() else { return };
            let out = self.engine.field_edit(page, &edit);
            if matches!(edit, FieldEdit::Cut | FieldEdit::Copy) {
                if let Some(text) = self.engine.copied_text_since(serial) { self.send(FromContent::Clipboard(text)); }
            }
            self.apply_outcome(out);
        }
        self.dirty = true;
        // The menu stays for what was selected.
        if all {
            if let Some(field) = self.offer_field_menu() {
                self.send(FromContent::ContextMenu { link: None, image: None, has_selection: false, field: Some(field) });
            }
        }
    }

    fn pointer_up(&mut self, x: f32, y: f32, button: u8, mods: Modifiers, inside: bool) {
        // A release on the play button of a blocked video: once the page has
        // handled it, tell the UI whether our handler started the video (the
        // UI keeps its pressed state until the first picture) or the page took
        // the tap (the UI drops it).
        let hit = (button == 0 && inside).then(|| {
            let (sx, sy) = self.page.as_ref().map(|p| p.page_scroll).unwrap_or((0.0, 0.0));
            let (dx, dy) = (x + sx, y + sy);
            self.blocked_buttons.iter().find(|(_, r)| dx >= r.x && dx < r.x + r.w && dy >= r.y && dy < r.y + r.h).map(|(n, _)| *n)
        }).flatten();
        self.pointer_up_inner(x, y, button, mods, inside);
        if let Some(node) = hit {
            let starting = self.page.as_ref().and_then(|p| p.doc.media_ui.get(&node)).is_some_and(|u| u.starting);
            if !starting {
                self.send(FromContent::PressRejected);
            }
        }
    }

    fn pointer_up_inner(&mut self, x: f32, y: f32, button: u8, mods: Modifiers, inside: bool) {
        let Some(p) = self.press.take() else { return };
        if p.button != button {
            return;
        }
        // A drag-selection release still gets pointerup/mouseup, no click.
        if p.dragged {
            if let Some(page) = self.page.as_mut().filter(|page| !page.slider_held()) {
                page.pointer.down = None;
            }
        }
        if !inside {
            if let Some(page) = self.page.as_mut() {
                page.pointer.down = None;
                page.state.active = None;
            }
            self.page_op(|engine, page| ((), engine.cancel_slider(page)));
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
            ClickAction::Navigate { url, new_tab, referrer_policy } => self.follow_link(url, new_tab, referrer_policy),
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

    fn follow_link(&mut self, link: Url, new_tab: bool, referrer_policy: Option<ReferrerPolicy>) {
        let Some(page) = self.page.as_ref() else { return };
        // The link's `rel=noreferrer` or `referrerpolicy` over the document's.
        let request = Request::get(link).with_referer(page.navigation_source_url()).from_client(page.client()).with_referrer_policy(referrer_policy.unwrap_or(page.referrer_policy));
        if new_tab {
            self.send(FromContent::OpenTab(request));
            return;
        }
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
            None => self.send(FromContent::ReloadEntry(url)),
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
        // A slider takes the focus but no typing.
        if page.is_slider(node) {
            let out = self.engine.focus_element(page, Some(node));
            self.focus = Some(node);
            self.dirty = true;
            self.apply_outcome(out);
            return;
        }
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
                && page.doc.attr(n, "disabled").is_none() && !page.is_slider(n)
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
        if page.rect_of(control).is_none() { return; }
        let best = page.control_index_at(control, doc.0, doc.1);
        if let Some(edit) = self.edit.as_mut() {
            edit.buf.set_caret(best, extend);
        }
        self.publish_edit_selection();
        self.dirty = true;
    }

    fn form_refused(&mut self, form: &RefusedForm) {
        let _ = self.page_op(|engine, page| ((), engine.report_refused_form(page, form)));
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
        let moves = k.pressed && (k.key.starts_with("Arrow") || matches!(k.key.as_str(), "Home" | "End" | "PageUp" | "PageDown"));
        let caret = |w: &Self| w.page.as_ref().and_then(|page| w.engine.text_caret(page));
        let before = if moves { caret(self) } else { None };
        let routed = self.page.as_mut().and_then(|page| self.engine.frame_key_event_with_paste(page, &k.key, &k.code, k.pressed, k.mods, Some(k.clipboard.as_deref().unwrap_or(""))));
        if let Some(out) = routed {
            if let Some(text) = serial.and_then(|old| self.engine.copied_text_since(old)) { self.send(FromContent::Clipboard(text)); }
            self.apply_outcome(out);
            // (The frame shows the caret, but this page may not show that part of it.)
            if moves && caret(self) != before { self.reveal_caret(); }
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
        if (k.mods.ctrl || k.mods.meta) && !k.mods.alt && matches!(k.key.as_str(), "c" | "C" | "x" | "X" | "v" | "V") && self.clipboard_default(k) {
            return;
        }
        if let Some(edit) = self.page.as_mut().and_then(|p| self.engine.editable_key_default(p, &k.key, k.mods)) {
            self.apply_outcome(edit);
            self.dirty = true;
            return;
        }
        if let Some(out) = self.page.as_mut().and_then(|page| self.engine.caret_key_default(page, &k.key, k.mods)) {
            self.apply_outcome(out);
            self.sync_edit_from_page();
            self.dirty = true;
            self.reveal_caret();
            return;
        }
        if let Some(out) = self.page.as_mut().and_then(|page| self.engine.summary_key_default(page, &k.key, true, false, k.mods)) {
            self.apply_outcome(out);
            return;
        }
        // A search field with text takes Escape first: it is cleared.
        if k.key == "Escape" && self.clear_search() {
            return;
        }
        // Escape closes the topmost modal dialog (after its `cancel`).
        if k.key == "Escape" && self.close_top() { return; }
        if self.control_default(k) {
            return;
        }
        if self.edit.is_some() {
            self.control_key(k);
        } else {
            self.page_key(k);
        }
    }

    /// The user asks to close what is on top in the page. Whether there was something.
    fn close_top(&mut self) -> bool {
        let closed = self.page_op(|engine, page| engine.cancel_modal(page).map_or((false, ScriptOutcome::default()), |o| (true, o))).unwrap_or(false);
        if closed { self.dirty = true; }
        closed
    }

    /// Copy, cut or paste as the document does it. False: it does not, and
    /// a field edited here may.
    fn clipboard_default(&mut self, k: &KeyInput) -> bool {
        let serial = self.engine.clipboard_serial();
        let Some(out) = self.page.as_mut().and_then(|p| self.engine.clipboard_key_default(p, &k.key, k.mods, Some(k.clipboard.as_deref().unwrap_or("")))) else { return false };
        if matches!(k.key.as_str(), "c" | "C" | "x" | "X") {
            if let Some(text) = self.engine.copied_text_since(serial) { self.send(FromContent::Clipboard(text)); }
        }
        self.apply_outcome(out);
        self.sync_edit_from_page();
        self.dirty = true;
        true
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
            "Tab" => self.focus_next(!shift),
            "Backspace" => self.edit_control(ControlAction::Backspace(ctrl), if ctrl { "deleteWordBackward" } else { "deleteContentBackward" }, None),
            "Delete" => self.edit_control(ControlAction::Delete(ctrl), if ctrl { "deleteWordForward" } else { "deleteContentForward" }, None),
            // (The caret goes no further.)
            "ArrowUp" | "ArrowDown" | "PageUp" | "PageDown" => return self.key_scroll(k),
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

    /// Sliders, number fields, radio buttons and drop-downs act on keys.
    fn control_default(&mut self, k: &KeyInput) -> bool {
        let Some(node) = self.edit.as_ref().map(|e| e.node).or(self.focus) else { return false };
        let Some(page) = self.page.as_mut() else { return false };
        match self.engine.control_key_default(page, node, &k.key, k.mods) {
            None => return false,
            Some(ControlKey::OpenList) => self.open_select_dropdown(node),
            Some(ControlKey::Done(out)) => {
                self.apply_outcome(out);
                self.sync_edit_from_page();
                // `change` has been reported: not again on blur.
                if let Some(edit) = self.edit.as_mut() {
                    edit.initial = edit.buf.text.clone();
                }
                self.dirty = true;
            }
        }
        true
    }

    fn clear_search(&mut self) -> bool {
        self.sync_edit_from_page();
        let Some(node) = self.edit.as_ref().filter(|e| !e.buf.text.is_empty()).map(|e| e.node) else { return false };
        let search = self.page.as_ref().is_some_and(|p| p.doc.attr(node, "type").is_some_and(|t| t.eq_ignore_ascii_case("search")));
        if !search || !self.control_is_mutable(node) {
            return false;
        }
        let edit = self.edit.as_mut().expect("the field just read");
        edit.buf.set_text("");
        // A later blur has nothing to report with `change`.
        edit.initial.clear();
        self.commit_edit("", None);
        self.dispatch_to(node, "search", plain_init(false));
        true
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
                let link = self.page.as_ref().and_then(|p| Some((p.link_of(n)?, p.link_referrer_policy_of(n))));
                if let Some((l, policy)) = link {
                    self.follow_link(l, ctrl, policy);
                } else if let Some(kind) = self.page.as_ref().map(|p| p.control_kind(n)) {
                    match kind {
                        ControlKind::Checkbox | ControlKind::Radio => self.toggle_control_with_events(n),
                        ControlKind::Select => self.open_select_dropdown(n),
                        _ => {}
                    }
                }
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
        // (An empty query ends the search of skipped contents.)
        let matches = match self.page.as_mut() {
            Some(p) => self.engine.find_in_page(p, &self.find.query),
            None => Vec::new(),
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

/// The layer tree of a frame whose base layer is tiles: the base layer's window.
/// A page's background as it shows on white (or none).
fn over_white(c: Color) -> Color {
    let mix = |v: u8| ((v as u32 * c.a as u32 + 255 * (255 - c.a as u32) + 127) / 255) as u8;
    if c.a == 0 { c } else { Color { r: mix(c.r), g: mix(c.g), b: mix(c.b), a: 255 } }
}

fn tile_tree(dev_origin: (i32, i32), size: (u32, u32), scale: f32, background: Color) -> Arc<super::tiles::LayerTree> {
    Arc::new(super::tiles::LayerTree {
        layers: vec![super::tiles::LayerInfo { id: 0, kind: super::tiles::TileLayerKind::Base, origin_dev: dev_origin, size_dev: size, offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None }],
        scale,
        background,
    })
}

/// The inputs of the layer tiles for a plan's runs: the page, the window of the canvas
/// (`size` device px at `origin` CSS px) and the viewport in device px.
fn tiled_layer_input<'a>(page: &'a Page, runs: &'a [(LayerKind, std::ops::Range<usize>)], scale: f32, viewport_dev: (u32, u32), size: (u32, u32), origin: (f32, f32), animated: Option<&'a [rabbithole_engine::layout::AnimatedRun]>) -> tiled_layers::LayerInput<'a> {
    tiled_layers::LayerInput {
        items: &page.display_list.items,
        sticky: &page.display_list.sticky,
        runs,
        fonts: &page.fonts,
        font_generation: page.fonts.selection_generation(),
        scale,
        viewport_dev,
        canvas: tiled_layers::Window { origin: ((origin.0 * scale).round() as i32, (origin.1 * scale).round() as i32), size },
        scrollers: &page.display_list.scrollers,
        animated,
        content: (page.content_width(), page.content_height()),
        min_scroll_x: page.viewport_scroll_end().0.min(0.0),
        page_scroll: page.page_scroll,
        viewport_css: (page.viewport.width, page.viewport.height),
        backdrops: false,
        gpu: false,
        cpu_parts: Vec::new(),
    }
}

/// Most raster bytes the layers of a clear document may put in its frame.
const CLEAR_LAYER_BYTES: usize = 48 << 20;

/// Does anything of the list read the pixels below it in other layers?
/// (A group paints its items apart: what they read stays inside it.)
fn reads_below(items: &[DisplayItem]) -> bool {
    items.iter().any(|item| matches!(item, DisplayItem::BackdropFilter { .. } | DisplayItem::LayerBlend(_) | DisplayItem::Blended { .. })
        || matches!(item, DisplayItem::Transform3d(g) if g.blend != 0))
}

/// `plan` with every item of a list of `items` in its layers and none in the
/// base: what was the base becomes the first, scrolling, layer. Without a plan,
/// or without room for one more layer (`limit`), the whole list is one.
fn layers_only(plan: Option<LayerPlan>, items: usize, limit: usize) -> LayerPlan {
    if let Some(mut plan) = plan {
        if plan.base == 0 { return plan; }
        if plan.layers.len() < limit {
            plan.layers.insert(0, (LayerKind::Scroll, 0..plan.base));
            plan.base = 0;
            return plan;
        }
    }
    LayerPlan { base: 0, layers: vec![(LayerKind::Scroll, 0..items)] }
}

/// Does a sticky box sit inside another one? Its own travel then adds to
/// its ancestor's. (Not the ones that are `still`: neither moves.)
fn has_nested_sticky(list: &DisplayList, still: &[bool]) -> bool {
    use rabbithole_engine::layout::HitScope;
    list.sticky.iter().zip(still).any(|(p, still)| !still && !matches!(list.hits.scopes.get(p.scope as usize).map(|n| n.scope), Some(HitScope::Sticky { ancestor: None, .. })))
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

/// Whether [`merge_scroll_layers`] could merge any rows of `layers` into the
/// frame's pixels: some scrolling layer lies below every layer that can draw
/// anywhere (a fixed layer, or a sticky one with no bounded travel).
#[cfg(any(test, target_os = "android"))]
fn scroll_rows_can_merge(layers: &[Arc<PageLayer>], nested_sticky: bool) -> bool {
    for layer in layers {
        match layer.motion {
            LayerMotion::Scroll => return true,
            LayerMotion::Sticky { patch, .. } if !nested_sticky && patch.port.is_none() => {
                // Its travel may cover only some rows: later scrolling layers may merge.
                return true;
            }
            _ => return false,
        }
    }
    false
}

/// A plan with a backdrop layer: the runs of scrolling content (scrolled with the page, animated or not) that
/// lead its layers, below every fixed or sticky layer, are painted into the base (the pixels they would be
/// merged into), so the base can still travel as tiles. Other plans are as they were.
#[cfg(any(test, target_os = "android"))]
fn fold_leading_scroll_layers(mut plan: LayerPlan) -> LayerPlan {
    if !plan.layers.iter().any(|l| matches!(l.0, LayerKind::FixedBackdrop | LayerKind::StickyBackdrop(_))) {
        return plan;
    }
    let lead = plan.layers.iter().take_while(|l| matches!(l.0, LayerKind::Scroll | LayerKind::Animated(_))).count();
    if lead == 0 { return plan; }
    plan.base = plan.layers[lead - 1].1.end;
    plan.layers.drain(..lead);
    plan
}

#[cfg(any(test, target_os = "android"))]
fn mobile_layers_fit(layers: &[Arc<PageLayer>]) -> bool {
    let mut budget = super::MobileLayerBudget::new();
    layers.iter().all(|layer| budget.charge(layer).is_some())
}

/// Fixed runs that did not fit the mobile layer budget. Finding that out takes a raster of the
/// whole viewport, so the answer is kept for as long as only the pictures in the runs change (a
/// canvas that draws every frame): the paint goes straight to the single canvas. (Pixels that
/// would now fit only mean the canvas goes on being used: the same picture.)
#[cfg(any(test, target_os = "android"))]
struct OverBudget {
    key: (u32, u32, f32, (u64, u64), (f32, f32), (f32, f32)),
    /// The runs, their pictures replaced by an empty one (not to keep old pixels alive).
    runs: Vec<Vec<DisplayItem>>,
}

/// The same items but for the pixels of the pictures they draw.
#[cfg(any(test, target_os = "android"))]
fn same_but_pictures(a: &[DisplayItem], b: &[DisplayItem]) -> bool {
    use DisplayItem as D;
    a.len() == b.len() && a.iter().zip(b).all(|pair| match pair {
        (D::Image { rect: r1, src: s1, opacity: o1, zoom: z1, pixelated: p1, .. }, D::Image { rect: r2, src: s2, opacity: o2, zoom: z2, pixelated: p2, .. }) =>
            (r1, s1, o1, z1, p1) == (r2, s2, o2, z2, p2),
        (D::ImageTiled { area: a1, origin: g1, tile: t1, repeat_x: x1, repeat_y: y1, opacity: o1, zoom: z1, pixelated: p1, .. },
         D::ImageTiled { area: a2, origin: g2, tile: t2, repeat_x: x2, repeat_y: y2, opacity: o2, zoom: z2, pixelated: p2, .. }) =>
            (a1, g1, t1, x1, y1, o1, z1, p1) == (a2, g2, t2, x2, y2, o2, z2, p2),
        (a, b) => DisplayList::same_fixed_items(std::slice::from_ref(a), std::slice::from_ref(b)),
    })
}

/// (`RH_NO_BUDGET_MEMORY=1` rasters the fixed runs every time.)
#[cfg(any(test, target_os = "android"))]
fn budget_memory_off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("RH_NO_BUDGET_MEMORY").is_some())
}

/// Budget the fixed runs of potentially large overlays before painting
/// the base. Keep the runs in reverse order for popping, including cache hits.
#[cfg(any(test, target_os = "android"))]
fn stage_mobile_layers(list: &DisplayList, plan: &LayerPlan, view: ViewSize, fonts: &rabbithole_engine::gfx::FontContext, cache: &[CachedLayer], stats: &mut PaintStats, over_budget: &mut Option<OverBudget>)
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
    // A run that reads what is below it rules layers out: say so before rastering the others.
    let off = budget_memory_off();
    if !off && plan.layers.iter().any(|l| l.0 == LayerKind::FixedBackdrop) { return Err("large-backdrop"); }
    let key = (view.width.max(1), view.height, view.scale, fonts.selection_generation(), (0.0, 0.0), (0.0, 0.0));
    let runs = || plan.layers.iter().filter(|l| l.0 == LayerKind::Fixed).map(|l| &list.items[l.1.clone()]);
    if !off && over_budget.as_ref().is_some_and(|o| o.key == key && o.runs.len() == runs().count() && o.runs.iter().zip(runs()).all(|(a, b)| same_but_pictures(a, b))) {
        return Err("large-overlay");
    }
    let turned_down = || {
        let empty = Arc::new(rabbithole_engine::gfx::Image::new(1, 1, vec![0; 4]));
        let runs = runs().map(|run| run.iter().cloned().map(|mut item| {
            if let DisplayItem::Image { image, .. } | DisplayItem::ImageTiled { image, .. } = &mut item { *image = empty.clone(); }
            item
        }).collect()).collect();
        Some(OverBudget { key, runs })
    };
    let mut budget = super::MobileLayerBudget::new();
    let mut staged = Vec::new();
    // The fixed runs of the previous paint, in order.
    let mut previous = cache.iter().filter(|c| c.kind == LayerKind::Fixed);
    for (kind, range) in &plan.layers {
        if *kind == LayerKind::FixedBackdrop { return Err("large-backdrop"); }
        if *kind != LayerKind::Fixed { continue; }
        let items = &list.items[range.clone()];
        let reuse = cache.iter().find(|c| c.motion == LayerMotion::Fixed && c.key == key && DisplayList::same_fixed_items(&c.items, items));
        let previous = previous.next().filter(|c| c.motion == LayerMotion::Fixed && c.key == key);
        let layer = match reuse {
            Some(c) => c.layer.clone(),
            None => match previous.and_then(|c| c.layer.fixed_patched(&c.items, items, key.0, key.1, key.2, fonts)) {
                Some((layer, area)) => {
                    if scrollstats::on() { scrollstats::trace(&format!("staged layer patched area={area}")); }
                    stats.layer_patches += 1;
                    stats.layer_raster_area += area;
                    Arc::new(layer)
                }
                None => {
                    stats.layer_raster_area += u64::from(key.0) * u64::from(key.1);
                    match PageLayer::fixed_bounded(items, key.0, key.1, key.2, fonts, budget.remaining()) {
                        Some(layer) => Arc::new(layer),
                        None => { *over_budget = turned_down(); return Err("large-overlay"); }
                    }
                }
            },
        };
        if budget.charge(&layer).is_none() { *over_budget = turned_down(); return Err("large-overlay"); }
        staged.push(layer);
    }
    *over_budget = None;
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
fn scroll_layers_above_a_fixed_layer_need_no_merge_copy() {
    use rabbithole_engine::layout::paint::RasterForeground;
    let (w, h) = (8u32, 120u32);
    let layer = |motion, top: u32, n: u32| {
        let band = (Rect::new(0.0, top as f32, w as f32, n as f32), RasterForeground::from_parts(w as usize, vec![0xff00_ff00; (w * n) as usize]).unwrap());
        Arc::new(PageLayer::from_bands(motion, vec![band]).unwrap())
    };
    // A box animated above a fixed header: the merge would keep every layer.
    let layers = vec![layer(LayerMotion::Fixed, 0, 4), layer(LayerMotion::Scroll, 60, 10)];
    assert!(!scroll_rows_can_merge(&layers, false));
    let base = Canvas::from_pixels(w, h, (0..w * h).collect());
    let mut canvas = Canvas::from_pixels(w, h, base.data.clone());
    let kept = merge_scroll_layers(&mut canvas, layers.clone(), 1.0, false);
    assert_eq!(canvas.data, base.data);
    assert!(kept.len() == layers.len() && kept.iter().zip(&layers).all(|(a, b)| Arc::ptr_eq(a, b)));
    // Below the fixed layer (or with none) the rows can join the frame's pixels.
    assert!(scroll_rows_can_merge(&[layer(LayerMotion::Scroll, 60, 10), layer(LayerMotion::Fixed, 0, 4)], false));
    assert!(!scroll_rows_can_merge(&[layer(LayerMotion::Fixed, 0, 4)], false));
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
    let layers = stage_mobile_layers(&list, &plan, view, &fonts, &[], &mut PaintStats::default(), &mut None).unwrap();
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
    let mut staged = stage_mobile_layers(&sparse, &plan, view, &fonts, &[], &mut PaintStats::default(), &mut None).unwrap();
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
    let reused = stage_mobile_layers(&sparse, &plan, view, &fonts, &cached, &mut PaintStats::default(), &mut None).unwrap();
    assert!(Arc::ptr_eq(&reused[0], &last));
    // Both layers individually fit. Together they would exceed 8 MiB.
    let larger = make(900.0);
    assert_eq!(stage_mobile_layers(&larger, &plan, view, &fonts, &[], &mut PaintStats::default(), &mut None).unwrap_err(), "large-overlay");
    assert_eq!(stage_mobile_layers(&larger, &plan, view, &fonts, &cached, &mut PaintStats::default(), &mut None).unwrap_err(), "large-overlay");
    let opaque = make(960.0);
    assert_eq!(stage_mobile_layers(&opaque, &plan, view, &fonts, &[], &mut PaintStats::default(), &mut None).unwrap_err(), "large-overlay");
}

#[test]
fn a_small_change_in_a_staged_fixed_run_is_patched() {
    let view = ViewSize::new(1080, 1920, 2.0);
    let fonts = rabbithole_engine::gfx::FontContext::new();
    let full = Rect::new(0.0, 0.0, 540.0, 960.0);
    let make = |color| DisplayList {
        items: vec![
            DisplayItem::PushFixed,
            DisplayItem::Rect { rect: Rect::new(0.0, 0.0, 260.0, 300.0), color: Color::WHITE, radius: 0.0 },
            DisplayItem::Rect { rect: Rect::new(20.0, 40.0, 50.0, 50.0), color, radius: 0.0 },
            DisplayItem::PopFixed,
        ],
        fixed_bounds: vec![full],
        ..Default::default()
    };
    let (old, new) = (make(Color::BLACK), make(Color::rgb(200, 0, 0)));
    let plan = old.layer_plan().unwrap();
    let mut stats = PaintStats::default();
    let first = stage_mobile_layers(&old, &plan, view, &fonts, &[], &mut stats, &mut None).unwrap().remove(0);
    let cached = [CachedLayer {
        kind: LayerKind::Fixed, motion: LayerMotion::Fixed,
        key: (1080, 1920, 2.0, fonts.selection_generation(), (0.0, 0.0), (0.0, 0.0)),
        items: old.items.clone(), layer: first,
    }];
    let mut stats = PaintStats::default();
    let patched = stage_mobile_layers(&new, &plan, view, &fonts, &cached, &mut stats, &mut None).unwrap().remove(0);
    assert_eq!(stats.layer_patches, 1);
    assert!(stats.layer_raster_area < 120 * 120);
    let want = stage_mobile_layers(&new, &plan, view, &fonts, &[], &mut stats, &mut None).unwrap().remove(0);
    let show = |layer: &PageLayer| {
        let mut canvas = Canvas::new(1080, 1920);
        layer.paint(&mut canvas, Rect::new(0.0, 0.0, 1080.0, 1920.0), (0.0, 0.0));
        canvas.data
    };
    assert_eq!(show(&patched), show(&want));
}

#[test]
fn a_fixed_run_over_budget_is_not_rastered_again_for_a_new_picture() {
    let view = ViewSize::new(1080, 2400, 2.0);
    let fonts = rabbithole_engine::gfx::FontContext::new();
    let full = Rect::new(0.0, 0.0, 540.0, 1200.0);
    // (One column short of the width: its rows are no single colour to store compactly.)
    let picture = |v: u8, height: f32| DisplayItem::Image {
        rect: Rect::new(0.0, 0.0, 539.0, height), src: Rect::new(0.0, 0.0, 2.0, 2.0),
        image: Arc::new(rabbithole_engine::gfx::Image::new(2, 2, vec![v; 16])), opacity: 1.0, zoom: 1.0, pixelated: false,
    };
    let make = |v, backdrop: bool, height: f32| {
        let mut items = vec![DisplayItem::PushFixed, picture(v, height), DisplayItem::PopFixed];
        if backdrop {
            items.extend([DisplayItem::Rect { rect: full, color: Color::BLACK, radius: 0.0 }, DisplayItem::PushFixed,
                DisplayItem::BackdropFilter { rect: Rect::new(0.0, 0.0, 540.0, 60.0), radii: [(0.0, 0.0); 4], filters: vec![rabbithole_engine::style::FilterOp::Blur(4.0)], svg: None },
                DisplayItem::PopFixed]);
        }
        DisplayList { items, fixed_bounds: vec![full], ..Default::default() }
    };
    let mut stats = PaintStats::default();
    let mut memory = None;
    let mut ask = |list: &DisplayList, stats: &mut PaintStats| {
        let plan = list.layer_plan().unwrap();
        stage_mobile_layers(list, &plan, view, &fonts, &[], stats, &mut memory).map(|l| l.len())
    };
    let screen = 1080 * 2400;
    assert_eq!(ask(&make(1, false, 1200.0), &mut stats), Err("large-overlay"));
    assert_eq!(stats.layer_raster_area, screen);
    assert_eq!(ask(&make(200, false, 1200.0), &mut stats), Err("large-overlay"));
    assert_eq!(stats.layer_raster_area, screen, "rastered again to be turned down again");
    // Another geometry is measured again.
    assert_eq!(ask(&make(200, false, 40.0), &mut stats), Ok(1));
    assert_eq!(stats.layer_raster_area, 2 * screen);
    // A run that reads the pixels below it rules layers out before any raster.
    let mut stats = PaintStats::default();
    let with_backdrop = make(1, true, 40.0);
    assert_eq!(ask(&with_backdrop, &mut stats), Err("large-backdrop"));
    assert_eq!(stats.layer_raster_area, 0);
}

#[test]
fn leading_scroll_runs_of_a_backdrop_plan_join_the_base() {
    let plan = |kinds: Vec<LayerKind>| {
        let mut at = 100;
        LayerPlan { base: at, layers: kinds.into_iter().map(|k| { let r = at..at + 10; at += 10; (k, r) }).collect() }
    };
    let backdrop = plan(vec![LayerKind::Animated(0), LayerKind::Scroll, LayerKind::Fixed, LayerKind::StickyBackdrop(0)]);
    let folded = fold_leading_scroll_layers(backdrop.clone());
    assert_eq!(folded.base, 120);
    assert_eq!(folded.layers.iter().map(|l| l.0).collect::<Vec<_>>(), [LayerKind::Fixed, LayerKind::StickyBackdrop(0)]);
    assert_eq!(folded.layers[0].1, 120..130);
    // Scrolling runs above a fixed layer stay layers.
    let above = plan(vec![LayerKind::Fixed, LayerKind::Scroll, LayerKind::FixedBackdrop]);
    assert_eq!(fold_leading_scroll_layers(above.clone()), above);
    // Without a backdrop layer the plan is untouched (they are tiles of their own).
    let plain = plan(vec![LayerKind::Animated(0), LayerKind::Fixed]);
    assert_eq!(fold_leading_scroll_layers(plain.clone()), plain);
}

/// A document layer is independent of the canvas beneath it. Even if that
/// canvas lost its tiles (e.g. the overscan changed height, or a hover added
/// items), the old layer can supply its overlapping rows. Damage in both item
/// runs is measured in CSS pixels relative to the *new* origin.
fn scroll_layer_rows(
    old: (&[DisplayItem], (f32, f32), u32),
    new: (&[DisplayItem], (f32, f32), u32),
    scale: f32,
) -> Option<(i64, Vec<(u32, u32)>)> {
    let (before, from, old_h) = old;
    let (items, to, h) = new;
    let row = |y: f32| {
        let v = y * scale;
        (v.is_finite() && (v - v.round()).abs() < 1e-3).then_some(v.round() as i32)
    };
    if from.0 != to.0 { return None; }
    let dy = i64::from(row(to.1)?) - i64::from(row(from.1)?);
    let start = (-dy).max(0);
    let end = (i64::from(old_h) - dy).min(i64::from(h));
    if start >= end { return None; }
    let mut rows = Vec::new();
    if start > 0 { rows.push((0, start as u32)); }
    if end < i64::from(h) { rows.push((end as u32, h)); }
    for r in rabbithole_engine::layout::items_damage(before, items, to)? {
        // Include antialiasing and edge snapping around the changed pixels.
        let a = (r.y * scale).floor() - 2.;
        let b = (r.bottom() * scale).ceil() + 2.;
        if !a.is_finite() || !b.is_finite() { return None; }
        let (a, b) = (a.max(0.) as u32, (b as u32).min(h));
        if a < b { rows.push((a, b)); }
    }
    Some((dy, rows))
}

#[test]
fn scroll_layer_matches_a_full_paint_when_the_overlap_and_display_list_change() {
    use rabbithole_engine::gfx::FontContext;
    let fonts = FontContext::new();
    let w = 146;
    let rect = |x, y, w, h, color| DisplayItem::Rect { rect: Rect::new(x, y, w, h), color, radius: 0. };
    let mut items = vec![rect(1., 0., 48., 800., Color::rgba(25, 45, 54, 190))];
    for i in 0..24 {
        items.push(rect(2., (i * 32) as f32, 36., 8., Color::rgb(i * 7, 42, 114)));
    }
    items.push(DisplayItem::Filtered {
        bounds: Rect::new(8., 116., 22., 79.),
        filters: vec![rabbithole_engine::style::FilterOp::DropShadow {
            x: 3., y: 13., blur: 20., color: Color::rgba(0, 0, 0, 200), current: false,
        }],
        svg: None, items: vec![rect(8., 116., 22., 79., Color::BLACK)],
    });
    let mut updated = items.clone();
    updated.insert(4, rect(36., 112., 32., 8., Color::BLACK));
    updated[6] = rect(20., 132., 16., 28., Color::WHITE);
    for s in [1.0, 1.25, 2.0, 2.625] {
        for (from, to, old_h, h, before, now) in [
            (24., 56., 620, 480, &items, &updated),
            (56., 24., 480, 620, &updated, &items),
            (24., 24., 400, 440, &items, &items),
            (24., 24., 440, 400, &items, &items),
            (24., 24., 640, 640, &items, &updated),
            (24., 24. + 13. / s, 640, 600, &updated, &items),
        ] {
            let from = (0., from);
            let to = (0., to);
            let (dy, mut rows) = scroll_layer_rows((before, from, old_h), (now, to, h), s).unwrap();
            merge_layer_rows(&mut rows);
            assert!(rows.iter().map(|(a, b)| b - a).sum::<u32>() < h);
            let paint = |items: &[DisplayItem], height, origin| PageLayer::scrolling(items, w, height, s, &fonts, origin, (0., 0.), LayerMotion::Scroll);
            let moved = paint(before, old_h, from).shifted(w, h, dy, &rows, |cv, a, b| {
                PageLayer::paint_scroll_rows(now, cv, a, b, s, &fonts, to, (0., 0.));
            });
            let pixels = |layer: PageLayer| {
                let mut cv = Canvas::new(w, h);
                layer.paint(&mut cv, Rect::new(0., 0., w as f32, h as f32), (0., 0.));
                cv.data
            };
            let (got, want) = (pixels(moved), pixels(paint(now, h, to)));
            let diff = got.iter().zip(&want).position(|(a, b)| a != b);
            assert_eq!(diff.map(|i| (i % w as usize, i / w as usize, got[i], want[i])), None, "scale {s} dy {dy} rows {rows:?}");
        }
    }
    for to in [(0., 600.), (1., 0.), (0., 1.25)] {
        assert!(scroll_layer_rows((&items, (0., 0.), 600), (&items, to, 400), 1.).is_none());
    }
}

/// Rows are as wide as the layer: a 3D group beside the damage was cut by them, once per damaged
/// strip, and sampled on another grid than in a whole paint.
#[test]
fn rows_of_a_layer_do_not_cut_the_3d_groups_beside_the_damage() {
    use rabbithole_engine::gfx::{mat4, FontContext};
    use rabbithole_engine::layout::{planes_painted, Group3d};
    let fonts = FontContext::new();
    let w = 400;
    let rect = |x, y, w, h, color| DisplayItem::Rect { rect: Rect::new(x, y, w, h), color, radius: 0. };
    // A card of 160 x `h` at (200, y), turned about its middle and seen in perspective.
    let card = |y: f32, h: f32, color| {
        let (cx, cy) = (280.0, y + h / 2.0);
        let turned = mat4::mul(&mat4::perspective(Some(500.0)), &mat4::rotate(0.0, 1.0, 0.0, 0.8));
        let matrix = mat4::mul(&mat4::translate(cx, cy, 0.0), &mat4::mul(&turned, &mat4::translate(-cx, -cy, 0.0)));
        let stripes = (0..12).map(|i| rect(200., y + i as f32 * h / 12., 160., h / 24., Color::rgb(i * 20, 90, 160)));
        DisplayItem::Transform3d(Box::new(Group3d { matrix, backface_hidden: false, preserve: false, blend: 0, items: std::iter::once(rect(200., y, 160., h, color)).chain(stripes).collect() }))
    };
    let list = |a, b| vec![rect(0., 0., 60., 900., Color::rgb(230, 230, 240)), card(20., 300., Color::WHITE), card(420., 90., Color::WHITE), card(560., 200., Color::WHITE), rect(10., 60., 40., 20., a), rect(10., 200., 40., 20., b)];
    let (before, now) = (list(Color::WHITE, Color::WHITE), list(Color::BLACK, Color::rgb(200, 0, 0)));
    for s in [1.0, 2.0, 2.625] {
        let device = |v: f32| (v * s).round() as u32;
        for (from, to, old_h, h) in [(0., 0., 640., 640.), (0., 40., 640., 640.), (80., 0., 640., 640.), (0., 0., 480., 640.), (0., 0., 640., 480.)] {
            let (from, to, old_h, h, w) = ((0., from), (0., to), device(old_h), device(h), device(w as f32));
            let paint = |items: &[DisplayItem], height, origin| PageLayer::scrolling(items, w, height, s, &fonts, origin, (0., 0.), LayerMotion::Scroll);
            let pixels = |layer: PageLayer| {
                let mut cv = Canvas::new(w, h);
                layer.paint(&mut cv, Rect::new(0., 0., w as f32, h as f32), (0., 0.));
                cv.data
            };
            let old = paint(&before, old_h, from);
            let n = planes_painted();
            let want = pixels(paint(&now, h, to));
            let whole = planes_painted() - n;
            let (dy, rows) = scroll_layer_rows((&before, from, old_h), (&now, to, h), s).unwrap();
            let rows = hold_group_rows(&now, rows, to, dy, (old_h, h), w, s).unwrap();
            let n = planes_painted();
            let got = pixels(old.shifted(w, h, dy, &rows, |cv, a, b| PageLayer::paint_scroll_rows(&now, cv, a, b, s, &fonts, to, (0., 0.))));
            let planes = planes_painted() - n;
            assert!(planes <= whole, "scale {s}, {from:?} to {to:?}: {planes} planes for rows {rows:?}, {whole} for the whole layer");
            let bad = got.iter().zip(&want).filter(|(a, b)| a != b).count();
            assert_eq!(bad, 0, "scale {s}, {from:?} to {to:?}, rows {rows:?}: pixels that differ from a whole paint");
        }
    }
    // Damage that meets no group paints none.
    let (dy, rows) = scroll_layer_rows((&before, (0., 330.), 60), (&list(Color::WHITE, Color::WHITE), (0., 330.), 60), 1.).unwrap();
    assert!(hold_group_rows(&before, rows, (0., 330.), dy, (60, 60), w, 1.).unwrap().is_empty());
}

/// The rows to paint of a layer with 3D groups: rows are as wide as the layer and may cut a group
/// that lies beside the damage, which is painted in one piece or not at all. `None`: paint the
/// layer whole. (`heights`: of the old layer and of the new one, which starts `dy` rows further down.)
fn hold_group_rows(items: &[DisplayItem], mut rows: Vec<(u32, u32)>, origin: (f32, f32), dy: i64, heights: (u32, u32), w: u32, s: f32) -> Option<Vec<(u32, u32)>> {
    merge_layer_rows(&mut rows);
    let band = |a: f32, b: f32| Rect::new(0.0, a / s, w as f32 / s, (b - a) / s);
    let rects: Vec<Rect> = rows.iter().map(|&(a, b)| band(a as f32, b as f32)).collect();
    let windows = (band(-dy as f32, heights.0 as f32 - dy as f32), band(0.0, heights.1 as f32));
    let held = rabbithole_engine::layout::hold_groups_moved(items, rects.clone(), origin, (dy != 0 || heights.0 != heights.1).then_some(windows))?;
    if held == rects { return Some(rows); }
    rows.extend(held.iter().map(|r| ((r.y * s).floor().max(0.0) as u32, ((r.bottom() * s).ceil().max(0.0) as u32).min(heights.1))).filter(|r| r.0 < r.1));
    merge_layer_rows(&mut rows);
    Some(rows)
}

fn merge_layer_rows(rows: &mut Vec<(u32, u32)>) {
    rows.sort_unstable();
    rows.dedup_by(|next, previous| {
        if next.0 > previous.1 { return false; }
        previous.1 = previous.1.max(next.1);
        true
    });
}

/// Does every fixed or page-sticky box of `list` have a layer of its own in
/// `plan`, so that the base canvas and the document layers do not depend on
/// the page scroll? (A fixed box nested in a clip, or a sticky box that is
/// not the first item of its layer, is painted for one scroll position
/// inside the layer it is in, unless it is `still` at all of them.)
fn layers_are_scroll_free(list: &DisplayList, plan: &LayerPlan, still: &[bool]) -> bool {
    if !fixed_in_own_layers(list, plan) { return false; }
    // Every page-scrolled sticky box starts a sticky run of its own.
    list.sticky.iter().zip(still).filter(|(p, still)| p.port.is_none() && !**still).all(|(p, _)| {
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
    let at = (((origin.0 - scroll.0) * s).round(), super::frame::canvas_offset(origin.1, scroll.1, s));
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

/// Tests and debug builds, and runs with `RH_VERIFY_BACKDROPS=1`: read what is under a backdrop
/// layer also when nothing is said to have changed there, and compare.
fn verify_backdrops() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| cfg!(any(test, debug_assertions)) || std::env::var("RH_VERIFY_BACKDROPS").is_ok_and(|v| v == "1"))
}

/// Whether a plan with backdrop layers may travel as tiles (`RH_NO_BACKDROP_TILES=1`: as a canvas).
fn backdrop_tiles() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RH_NO_BACKDROP_TILES").is_none())
}

/// Canvas rows `[top, bottom)` of the tiles' window (`w` wide), on the page background.
fn tile_rows(tf: &super::tiles::TiledFrame, background: Color, w: u32, top: u32, bottom: u32) -> Canvas {
    let mut c = Canvas::new(w, bottom - top);
    c.clear(Color::WHITE);
    if background.a > 0 {
        c.fill_rect(Rect::new(0.0, 0.0, w as f32, (bottom - top) as f32), background);
    }
    tf.blit(0, &mut c, 0, -(top as i32), (0, top as i32, w as i32, bottom as i32));
    c
}

/// [`viewport_below`] with the canvas' rows taken from tiles.
fn viewport_below_tiles(tf: &super::tiles::TiledFrame, background: Color, origin: (f32, f32), scroll: (f32, f32), s: f32, size: (u32, u32), layers: &[Arc<PageLayer>]) -> Canvas {
    let (w, height) = size;
    let mut below = Canvas::new(w, height);
    below.clear(Color::WHITE);
    if background.a > 0 {
        below.fill_rect(Rect::new(0.0, 0.0, w as f32, height as f32), background);
    }
    let at = (((origin.0 - scroll.0) * s).round(), super::frame::canvas_offset(origin.1, scroll.1, s));
    // (The canvas is as wide as the viewport and starts at its left.)
    tf.blit(0, &mut below, 0, at.1 as i32, (0, 0, w as i32, tf.tree.layers[0].size_dev.1 as i32));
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
    paint_layer_rows(below, 0, fixed_origin, s, scroll, layers);
}

/// The canvas covers device rows starting at `top`. Compute the position
/// in the original coordinates and translate only the final blit.
fn paint_layer_rows(below: &mut Canvas, top: u32, fixed_origin: (f32, f32), s: f32, scroll: (f32, f32), layers: &[Arc<PageLayer>]) {
    let area = Rect::new(0.0, 0.0, below.width as f32, below.height as f32);
    let fixed_at = ((fixed_origin.0 * s).round(), (fixed_origin.1 * s).round());
    for layer in layers {
        let at = if layer.motion == LayerMotion::Fixed { fixed_at } else { layer.position(area, (0.0, 0.0), (0.0, 0.0), scroll, s) };
        layer.paint(below, area, (at.0, at.1 - top as f32));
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
    /// (kind, finger): kind 0 never coalesces.
    fn kind(m: &Inbox) -> (u8, u32) {
        match m {
            Inbox::Ui(ToContent::PointerMove { .. }) => (1, 0),
            Inbox::Ui(ToContent::Scroll { .. }) => (2, 0),
            Inbox::Ui(ToContent::Resize(_)) => (3, 0),
            Inbox::Ui(ToContent::VisualViewport { .. }) => (5, 0),
            // Non-cancelable moves of one finger (the browser took the
            // gesture): none is answered, the latest says it all. A
            // cancelable one needs its own answer and always stays.
            Inbox::Ui(ToContent::Touch { phase: ToContentTouch::Move, cancelable: false, id, .. }) => (4, *id),
            _ => (0, 0),
        }
    }
    let mut out: Vec<Inbox> = Vec::with_capacity(batch.len());
    for m in batch {
        let k = kind(&m);
        if k.0 != 0 && out.last().map(kind) == Some(k) {
            out.pop();
        }
        out.push(m);
    }
    out
}

#[cfg(test)]
pub(super) fn is_user_input_for_tests(m: &ToContent) -> bool {
    is_user_input(m)
}

#[cfg(test)]
pub(super) fn coalesce_for_tests(batch: Vec<Inbox>) -> Vec<Inbox> {
    coalesce(batch)
}

/// The play buttons of blocked videos the UI may acknowledge at once: (video,
/// touch target in document px, starting). The target is where the button is
/// painted (through transformed ancestors and scrolled containers), so the UI
/// can follow it from the page scroll alone. None inside `position: fixed`,
/// none outside the window a screen above and below the viewport, and only
/// where the button's centre is visible (nothing painted over it).
fn collect_blocked_buttons(page: &Page, out: &mut Vec<(NodeId, Rect, bool)>) {
    if page.doc.media_ui.values().all(|u| !u.blocked) {
        return;
    }
    // (Few: looked through for each box, where a hash of every box's node cost far more.)
    let blocked: Vec<NodeId> = page.doc.media_ui.iter().filter(|(_, u)| u.blocked).map(|(n, _)| *n).collect();
    fn walk(b: &LayoutBox, fixed: bool, page: &Page, blocked: &[NodeId], out: &mut Vec<(NodeId, Rect, bool)>) {
        if out.len() >= BLOCKED_BUTTONS_MAX {
            return;
        }
        let fixed = fixed || b.fixed;
        if let Some(n) = b.node.filter(|n| !fixed && blocked.contains(n)) {
            if let Some(u) = page.doc.media_ui.get(&n) {
                if page.doc.attr(n, "controls").is_none() {
                    if let Some(target) = page.video_button_target(n) {
                        let (sx, sy) = page.page_scroll;
                        let (cx, cy) = (target.x + target.w / 2.0 - sx, target.y + target.h / 2.0 - sy);
                        let vh = page.viewport.height;
                        if cy > -vh && cy < 2.0 * vh && page.video_button_visible_at(n, cx, cy) {
                            out.push((n, target, u.starting));
                        }
                    }
                }
            }
        }
        for c in &b.children {
            walk(c, fixed, page, blocked, out);
        }
    }
    walk(&page.layout.root, false, page, &blocked, out);
}

/// The most play buttons a frame lists (the host accepts 64).
const BLOCKED_BUTTONS_MAX: usize = 32;

/// Scroll containers that can scroll (for the UI's wheel routing).
fn collect_scroll_containers(b: &LayoutBox, fixed: bool, out: &mut Vec<super::frame::ScrollContainer>) {
    if out.len() >= 256 {
        return;
    }
    b.visit_user_scroll_containers(|info, in_fixed, seen| {
        let (x, y) = info.user_axes;
        let pr = info.viewport;
        let can_x = x && overflows(info.content_width, pr.w);
        let can_y = y && overflows(info.content_height, pr.h);
        if can_x || can_y {
            out.push((seen, fixed || in_fixed, can_x, can_y));
        }
        out.len() < 256
    });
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

/// Reuse the pixels of a canvas for one of height `new_h` whose rows are the old ones moved up by
/// `dy` device rows (down when negative): the rows both cover are kept, the device row ranges
/// that are not covered (to be painted) are returned. `shift_rows` for an unchanged height.
/// (`dy` must be less than both heights.)
fn reshape_rows(c: &mut Canvas, dy: i64, new_h: u32) -> Vec<(u32, u32)> {
    let (w, old_h) = (c.width as usize, c.height as i64);
    let new_hi = new_h as i64;
    if old_h == new_hi {
        shift_rows(c, dy);
        return match dy {
            0 => Vec::new(),
            d if d > 0 => vec![((new_hi - d) as u32, new_h)],
            d => vec![(0, (-d) as u32)],
        };
    }
    // New rows [from, to) show old rows [from + dy, to + dy).
    let (from, to) = ((-dy).max(0), new_hi.min(old_h - dy));
    if new_hi > old_h {
        c.data.resize(w * new_h as usize, 0xffffff);
    }
    if to > from {
        c.data.copy_within(((from + dy) as usize * w)..((to + dy) as usize * w), from as usize * w);
    }
    if new_hi < old_h {
        c.data.truncate(w * new_h as usize);
    }
    c.height = new_h;
    let mut exposed = Vec::new();
    if from > 0 { exposed.push((0, from.min(new_hi) as u32)); }
    if to < new_hi { exposed.push((to.max(0) as u32, new_h)); }
    exposed
}

fn no_split_reuse() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("RH_NO_SPLIT_REUSE").is_some())
}

fn no_kind_reuse() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("RH_NO_KIND_REUSE").is_some())
}

fn no_canvas_reshape() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("RH_NO_CANVAS_RESHAPE").is_some())
}

#[cfg(test)]
mod reshape_tests {
    use super::*;

    fn canvas(h: u32) -> Canvas {
        Canvas::from_pixels(3, h, (0..3 * h).map(|i| i / 3).collect())
    }

    /// Row `y` of the result is old row `y + dy` where the old canvas has one; the rest is exposed.
    #[test]
    fn reshaped_rows_are_the_old_rows_moved_and_the_rest_is_exposed() {
        for old_h in [6u32, 10] {
            for new_h in [4u32, 6, 10, 13] {
                for dy in -(old_h.min(new_h) as i64 - 1)..old_h.min(new_h) as i64 {
                    let mut c = canvas(old_h);
                    let exposed = reshape_rows(&mut c, dy, new_h);
                    assert_eq!((c.height, c.data.len()), (new_h, 3 * new_h as usize));
                    for y in 0..new_h as i64 {
                        let old = y + dy;
                        let covered = !exposed.iter().any(|&(a, b)| (a as i64..b as i64).contains(&y));
                        assert_eq!(covered, old >= 0 && old < old_h as i64, "old {old_h} new {new_h} dy {dy} row {y} exposed {exposed:?}");
                        if covered {
                            assert_eq!(&c.data[y as usize * 3..y as usize * 3 + 3], &[old as u32; 3], "old {old_h} new {new_h} dy {dy} row {y}");
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod cache_canvas_tests {
    use super::*;
    use super::super::frame::SharedBuf;

    #[test]
    fn a_shared_cache_canvas_comes_back_without_a_copy_once_its_frame_is_gone() {
        let buf = Arc::new(SharedBuf(vec![7u32; 12]));
        let ptr = buf.0.as_ptr();
        let frame = Pixels::from_shared(4, 3, buf.clone());
        assert_eq!(&frame.data[..], &[7u32; 12][..]);
        let cache = CacheCanvas::Shared { width: 4, height: 3, buf };
        // The frame still holds it: the canvas is a copy.
        let copy = cache.into_canvas();
        assert_ne!(copy.data.as_ptr(), ptr);
        assert_eq!(copy.data, vec![7u32; 12]);
        drop(frame);
        // With the frame gone the very same memory is painted on.
        let buf = Arc::new(SharedBuf(copy.data));
        let ptr = buf.0.as_ptr();
        let frame = Pixels::from_shared(4, 3, buf.clone());
        let cache = CacheCanvas::Shared { width: 4, height: 3, buf };
        drop(frame);
        assert_eq!(cache.bytes(), 48);
        let canvas = cache.into_canvas();
        assert_eq!(canvas.data.as_ptr(), ptr);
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
    fn embedded_animation_cap_defaults_to_30_fps_and_can_be_overridden() {
        assert_eq!(parse_embed_fps(None), Some(30.0));
        assert_eq!(parse_embed_fps(Some("")), Some(30.0));
        assert_eq!(parse_embed_fps(Some("20")), Some(20.0));
        assert_eq!(parse_embed_fps(Some("0")), None);
        assert_eq!(parse_embed_fps(Some("off")), None);
        assert_eq!(parse_embed_fps(Some("junk")), Some(30.0));
        // Cross-origin embedded, untouched: the default pace; nothing else.
        assert!((anim_pace_ms(true, false, parse_embed_fps(None)) - 1000.0 / 30.0).abs() < 1e-9);
        assert_eq!(anim_pace_ms(false, false, parse_embed_fps(None)), 0.0);
        assert_eq!(anim_pace_ms(true, true, parse_embed_fps(None)), 0.0);
    }

    #[test]
    fn animation_pace_applies_only_to_untouched_embedded_frames_when_set() {
        assert_eq!(anim_pace_ms(true, false, None), 0.0, "off when the setting is off");
        assert_eq!(anim_pace_ms(false, false, Some(30.0)), 0.0, "top-level pages are never paced");
        assert_eq!(anim_pace_ms(true, true, Some(30.0)), 0.0, "interaction lifts the cap");
        assert!((anim_pace_ms(true, false, Some(30.0)) - 33.333).abs() < 0.01);
        assert_eq!(anim_pace_ms(true, false, Some(0.0)), 0.0);
    }

    #[test]
    fn settle_deadline_forces_even_when_busy() {
        assert_eq!(settle_step(MS(5000), MS(600), true, true), SettleStep::Run { forced: true });
        assert_eq!(settle_step(MS(5000), MS(600), false, true), SettleStep::Run { forced: false });
        assert_eq!(settle_step(MS(9000), MS(100), true, true), SettleStep::Wait, "still waits for input to stop");
        assert_eq!(settle_step(MS(4999), MS(600), true, false), SettleStep::Wait);
    }
}


/// 0 off, 1 phase timings, 2 also per-item-kind costs of the base raster (adds overhead).
fn paint_prof_level() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let v = std::env::var("RH_PAINT_PROF").ok();
        #[cfg(target_os = "android")]
        let v = v.or_else(|| Some(crate::gui::memlog::system_property("debug.rabbithole.paintprof")).filter(|p| !p.is_empty()));
        v.map_or(0, |v| v.parse().unwrap_or(1))
    })
}

/// One paint's cost split (diagnostics, `RH_PAINT_PROF`): numbers and kinds only.
#[derive(Default)]
struct PaintProf {
    layout_us: u64, present_us: u64, base_us: u64, copy_us: u64, layers_us: u64, tail_us: u64, send_us: u64, total_us: u64,
    head: String, fixed_pushes: u32, skipped: bool, items: u32, canvas: (u32, u32), reason: &'static str, dy: i64, area: u64, regions: u32, partial: bool, layers_n: u32, backdrop_us: u64, whole_base: bool,
    profile: Option<rabbithole_engine::layout::paint::ItemProfile>,
}

impl PaintProf {
    fn emit(&self) {
        let mut line = format!(
            "rh-paintprof {}{} reason={} canvas={}x{} area={} regions={} dy={} items={} layers={} total={:.2} layout={:.2} present={:.2} base={:.2} copy={:.2} layers_ms={:.2} backdrop_ms={:.2} whole_base={} tail={:.2} send={:.2}",
            if self.partial { "part" } else { "full" }, if self.skipped { "-skipped" } else { "" }, self.reason, self.canvas.0, self.canvas.1, self.area, self.regions, self.dy, self.items, self.layers_n,
            self.total_us as f64 / 1e3, self.layout_us as f64 / 1e3, self.present_us as f64 / 1e3, self.base_us as f64 / 1e3, self.copy_us as f64 / 1e3,
            self.layers_us as f64 / 1e3, self.backdrop_us as f64 / 1e3, self.whole_base, self.tail_us as f64 / 1e3, self.send_us as f64 / 1e3);
        if !self.head.is_empty() { line += &format!(" head=[{}] pushfixed={}", self.head, self.fixed_pushes); }
        if let Some(p) = &self.profile {
            let mut v: Vec<_> = p.by_kind.iter().collect();
            v.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
            for (name, (n, us)) in v.into_iter().take(10) {
                line += &format!(" | {name} n={n} ms={:.2}", *us as f64 / 1e3);
            }
        }
        #[cfg(target_os = "android")]
        log::info!("{line}");
        #[cfg(not(target_os = "android"))]
        eprintln!("{line}");
    }
}

fn no_damage_off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("RH_NO_DAMAGE_LAYER_REUSE").is_some())
}

/// `RH_NO_EARLY_SKIP=1`: a paint of an unchanged page does its work and finds out at the end.
fn early_skip_off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("RH_NO_EARLY_SKIP").is_some())
}

fn skip_send_off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("RH_NO_SKIP_SEND").is_some())
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn same_unders(a: &LastSent, b: &LastSent) -> bool { Arc::ptr_eq(&a.unders, &b.unders) || *a.unders == *b.unders }
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
fn same_unders(_: &LastSent, _: &LastSent) -> bool { true }

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn frame_remote_revision(f: &Frame) -> u64 { f.remote_revision }
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn frame_mattes(f: &Frame) -> Arc<Vec<rabbithole_engine::RemoteMatte>> { f.mattes.clone() }
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
fn frame_mattes(_: &Frame) -> Arc<Vec<rabbithole_engine::RemoteMatte>> { Arc::default() }
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
fn frame_remote_revision(_: &Frame) -> u64 { 0 }

fn no_fixed_scroll_reuse() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("RH_NO_FIXED_SCROLL_REUSE").is_some())
}

/// Minimum interval between animation steps (ms) for a page that has not
/// received input, given a frame-rate cap: only frames embedded in another
/// page are capped, and only when `fps` is set.
fn anim_pace_ms(embedded: bool, interacted: bool, fps: Option<f64>) -> f64 {
    match fps {
        Some(fps) if embedded && !interacted && fps > 0.0 => 1000.0 / fps,
        _ => 0.0,
    }
}

/// Frame rate of CSS animations in embedded frames nobody has interacted
/// with, when nothing overrides it.
const EMBED_ANIM_FPS: f64 = 30.0;

/// The cap for `setting` (`RH_EMBED_ANIM_FPS`, or on Android the property
/// `debug.rabbithole.embedfps`): unset or empty is the default, `0` or
/// `off` turns it off, a number of at least 1 replaces it.
fn parse_embed_fps(setting: Option<&str>) -> Option<f64> {
    match setting.map(str::trim) {
        None | Some("") => Some(EMBED_ANIM_FPS),
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") => None,
        Some(v) => v.parse::<f64>().ok().filter(|f| *f >= 1.0).or(Some(EMBED_ANIM_FPS)),
    }
}

/// Cap on CSS animation steps in embedded frames nobody has interacted with
/// (30 fps unless overridden). Video, media and animated images are not
/// stepped by it.
fn embed_anim_fps() -> Option<f64> {
    static FPS: std::sync::OnceLock<Option<f64>> = std::sync::OnceLock::new();
    *FPS.get_or_init(|| {
        let v = std::env::var("RH_EMBED_ANIM_FPS").ok();
        #[cfg(target_os = "android")]
        let v = v.or_else(|| Some(crate::gui::memlog::system_property("debug.rabbithole.embedfps")));
        parse_embed_fps(v.as_deref())
    })
}

/// Longest interval between animation steps while the paints they cause change nothing (ms).
const ANIM_QUIET_MS: f64 = 100.0;

/// `RH_GPU_FAKE_COMPOSITOR=1` (Android: `debug.rabbithole.ton_fakecomp` = 1, with the tiles on): act
/// as if the UI had a compositor (benchmarks and tests; the frames then carry animated layers that
/// only a compositor, or `Frame::present`, draws right).
fn fake_compositor() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RH_GPU_FAKE_COMPOSITOR").is_some_and(|v| v == "1") || rabbithole_engine::tiles::opt_in("FAKECOMP"))
}

/// Background tabs are throttled like in other browsers (`RH_BG_THROTTLE=0`
/// or `debug.rabbithole.bgthrottle=0` turns it off).
fn bg_throttle_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let v = std::env::var("RH_BG_THROTTLE").ok();
        #[cfg(target_os = "android")]
        let v = v.or_else(|| Some(crate::gui::memlog::system_property("debug.rabbithole.bgthrottle")).filter(|p| !p.is_empty()));
        v.as_deref() != Some("0")
    })
}

fn anim_throttle_off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("RH_NO_ANIM_THROTTLE").is_some() || option_env!("RH_NO_ANIM_THROTTLE").is_some())
}

/// How long an image's drawn size must stay unchanged before it is drawn at full quality again.
const SCALE_SETTLE: Duration = Duration::from_millis(200);

fn no_scale_anim_quality() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("RH_NO_SCALE_ANIM_QUALITY").is_some())
}

/// Update the remembered drawn size of every image item; return the images (by address) whose size
/// changed within SCALE_SETTLE, and when the last of them settles.
fn track_image_scales(sizes: &mut std::collections::HashMap<(usize, u32), ([f32; 4], Option<Instant>)>, counts: &mut std::collections::HashMap<usize, u32>, items: &[DisplayItem], now: Instant)
    -> (std::collections::HashSet<usize>, Option<Instant>) {
    // Items per image: when the count changes (an item added or removed) the "nth item" keys no longer
    // mean the same items, so that image starts again instead of looking like a size change.
    let mut now_counts: std::collections::HashMap<usize, u32> = Default::default();
    for item in items {
        if let DisplayItem::Image { image, .. } = item {
            if image.vector.is_none() { *now_counts.entry(Arc::as_ptr(image) as usize).or_insert(0) += 1; }
        }
    }
    for (p, n) in &now_counts {
        if counts.get(p) != Some(n) { sizes.retain(|k, _| k.0 != *p); }
    }
    *counts = now_counts;
    let mut seen: std::collections::HashMap<usize, u32> = Default::default();
    let mut live: std::collections::HashSet<(usize, u32)> = Default::default();
    let mut set = std::collections::HashSet::new();
    let mut until: Option<Instant> = None;
    for item in items {
        let DisplayItem::Image { rect, src, image, .. } = item else { continue };
        if image.vector.is_some() { continue; }
        let p = Arc::as_ptr(image) as usize;
        let n = seen.entry(p).or_insert(0);
        let key = (p, *n);
        *n += 1;
        live.insert(key);
        // The drawn scale changes with the rect or with the source part shown (a clipped background).
        let size = [rect.w, rect.h, src.w, src.h];
        let e = sizes.entry(key).or_insert((size, None));
        if e.0.iter().zip(&size).any(|(a, b)| (a - b).abs() > 0.01) {
            e.0 = size;
            e.1 = Some(now);
        }
        if let Some(t) = e.1 {
            if now.duration_since(t) < SCALE_SETTLE {
                set.insert(p);
                let end = t + SCALE_SETTLE;
                until = Some(until.map_or(end, |u| u.max(end)));
            }
        }
    }
    sizes.retain(|k, _| live.contains(k));
    (set, until)
}
