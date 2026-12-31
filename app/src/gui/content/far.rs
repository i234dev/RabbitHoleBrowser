//! Tiles beyond what the page's thread has painted (`RH_TILES_NO_FAR=1`: off).
//!
//! The UI scrolls a page without asking the page's thread, but only that thread
//! paints. While it runs a long script the page moves past the painted rows
//! and shows nothing. After each tiled paint the page's thread leaves here the
//! frame it sent and what its tiles were rastered from (a snapshot of the
//! display list, its index and its fonts). A thread of this module hears every
//! scroll the UI sends. When the page's thread is busy and the viewport leaves
//! the painted rows, it rasters the missing tiles of the base layer from the
//! snapshot and sends the same frame with its window moved. The next frame of
//! the page's thread replaces it.
//!
//! What keeps the two senders apart: frames leave under one lock (`State`);
//! tile generations come from one counter; and between [`Far::begin_paint`] and
//! [`Far::end_paint`] nothing is sent from here. So a generation taken for a tile here is
//! always older than those of a later paint, and the browser never sees one go back.
//!
//! The layers above the base that scroll with it are painted the same way.
//! Scrollers and sticky boxes keep the tiles they have.

use super::tiles::{LayerProps, TileBuf, TileData, TileKey, TileLayerKind, TileUpdate, TiledFrame};
use super::{now_ms, Frame, FromContent, Sink, ToContent};
use rabbithole_engine::layout::paint::parallel::{raster_tiles_prepared, OwnedSource, TileJob, TileSource};
use rabbithole_engine::layout::paint::pool::{Priority, RasterPool};
use rabbithole_engine::layout::paint::{LayerMotion, TileRect, TILE_SIZE};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const TS: i32 = TILE_SIZE as i32;
/// The page's thread is left alone for this long: most tasks end sooner and paint themselves.
const PATIENCE_MS: u64 = 24;
/// How often a viewport without tiles is looked at again while the page's thread may still paint it.
const POLL: Duration = Duration::from_millis(8);
/// Looks at an idle page's thread before leaving the scroll to it (it paints on its own).
const IDLE_LOOKS: u32 = 12;
/// Most margin tiles rastered at once, so that a new scroll position is not kept waiting.
const MARGIN_JOBS: usize = 10;
/// Most tiles with pixels in a frame: they must fit the slots of a tab (see `ipc::tile_pool`), less a few that change hands.
const MAX_PIXEL_TILES: usize = if cfg!(target_os = "android") { 184 } else { 368 };
/// A scroll goes on for this long after its last message, as far as the margin is concerned.
const SCROLLING: Duration = Duration::from_millis(1000);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the tiles are rastered from.
pub(super) struct Source {
    pub source: OwnedSource,
    /// The layers that scroll like the base, by their id in the frame they come from.
    pub layers: Vec<(u16, OwnedSource)>,
    /// The kinds of that frame's layers above the base: the ids mean the same in a frame with the same ones.
    pub kinds: Vec<TileLayerKind>,
    /// Device rows of the page the fonts were prepared for.
    pub rows: (i32, i32),
}

impl Source {
    fn of(&self, layer: u16) -> Option<&OwnedSource> {
        if layer == 0 { return Some(&self.source); }
        self.layers.iter().find(|(id, _)| *id == layer).map(|(_, s)| s)
    }
}

struct Current {
    frame: Frame,
    /// The base's tiles as the page's thread sent them. It goes on using them, so one that left
    /// the window comes back as it was: rastered again here it would be newer than the page's.
    painted: HashMap<TileKey, TileUpdate>,
    /// Tile rows of that frame: a layer's tile it lacks there holds nothing, unless it was let go of.
    rows: (i32, i32),
    let_go: Vec<TileKey>,
    /// Is `painted` filled? (Most frames are never looked at here.)
    ready: bool,
    /// Tiles of layers found empty here.
    empty: HashSet<TileKey>,
    /// Height of the viewport, device px.
    view: i32,
    /// Height of the page, device px.
    page: i32,
    /// Scrolls of the page (device px) at which the sticky boxes painted into the layers that
    /// move with the base are where they were painted.
    still: (i32, i32),
}

impl Current {
    fn prepare(&mut self) {
        if std::mem::replace(&mut self.ready, true) { return; }
        self.painted = self.frame.tiles.iter().flat_map(|t| &t.updates).filter(|u| !matches!(u.data, TileData::Unchanged)).map(|u| (u.key, u.clone())).collect();
    }
}

#[derive(Default)]
struct State {
    /// The frame the browser has, when its window can be moved from here.
    current: Option<Current>,
    source: Option<Arc<Source>>,
    painting: bool,
    /// Frames were sent from here since the last paint.
    sent: bool,
    /// Changes with everything the page's thread does here.
    stamp: u64,
}

#[derive(Default)]
struct Mail {
    /// Where the UI has the page (CSS px), and the direction it came from.
    scroll: (f32, f32),
    dir: i32,
    fresh: bool,
    /// When the UI last scrolled: only then is the margin worth rastering here.
    scrolled: Option<Instant>,
    /// The view changed or the tab is hidden: wait for the page's next frame.
    stopped: bool,
    closed: bool,
}

pub(super) struct Far {
    tab: u64,
    epoch: u64,
    busy: Arc<AtomicU64>,
    sink: Sink,
    generations: Arc<AtomicU64>,
    state: Mutex<State>,
    mail: Mutex<Mail>,
    wake: Condvar,
    /// Why rows on screen were last left without pixels (scroll stats).
    said: Mutex<&'static str>,
    #[cfg(test)]
    looks: AtomicU64,
}

/// How many times the helper of a tab has looked for something to paint.
#[cfg(test)]
pub(super) fn looks(tab: u64) -> u64 {
    lock(&TABS).iter().filter(|(k, _)| k.0 == tab).map(|(_, f)| f.looks.load(Ordering::SeqCst)).sum()
}

static TABS: Mutex<Vec<((u64, u64), Arc<Far>)>> = Mutex::new(Vec::new());

/// A message of the UI on its way to a tab's thread (called wherever they are
/// queued; never blocks on a paint).
pub(in crate::gui) fn note(tab: u64, epoch: u64, msg: &ToContent) {
    let stop = match msg {
        ToContent::Scroll { .. } => false,
        ToContent::Resize(_) | ToContent::SetActive(_) | ToContent::Navigate { .. } | ToContent::LoadHtml { .. } | ToContent::TrimMemory | ToContent::Compositor(_) | ToContent::Shutdown => true,
        _ => return,
    };
    let Some(far) = lock(&TABS).iter().find(|(k, _)| *k == (tab, epoch)).map(|(_, f)| f.clone()) else { return };
    let mut mail = lock(&far.mail);
    match msg {
        ToContent::Scroll { x, y } if !stop => {
            if *y != mail.scroll.1 { mail.dir = if *y > mail.scroll.1 { 1 } else { -1 }; }
            mail.scroll = (*x, *y);
            mail.fresh = true;
            mail.scrolled = Some(Instant::now());
            far.wake.notify_one();
        }
        _ => mail.stopped = true,
    }
}

/// The page's thread's handle: the helper ends with it.
pub(super) struct Handle(Arc<Far>);

impl std::ops::Deref for Handle {
    type Target = Far;
    fn deref(&self) -> &Far { &self.0 }
}

impl Drop for Handle {
    fn drop(&mut self) {
        lock(&TABS).retain(|(_, f)| !Arc::ptr_eq(f, &self.0));
        lock(&self.0.mail).closed = true;
        self.0.wake.notify_one();
        self.0.clear();
    }
}

/// The helper of a tab, or `None` when it is switched off or cannot run.
pub(super) fn start(tab: u64, epoch: u64, busy: Arc<AtomicU64>, sink: Sink, generations: Arc<AtomicU64>) -> Option<Handle> {
    if !super::tiled::transport_on() || !rabbithole_engine::tiles::feature("FAR") {
        return None;
    }
    let far = Arc::new(Far { tab, epoch, busy, sink, generations, state: Mutex::default(), mail: Mutex::default(), wake: Condvar::new(), said: Mutex::new(""), #[cfg(test)] looks: AtomicU64::new(0) });
    let run = far.clone();
    std::thread::Builder::new().name("rabbithole-far".into()).spawn(move || run.run()).ok()?;
    lock(&TABS).push(((tab, epoch), far.clone()));
    Some(Handle(far))
}

/// Can the window of this frame be moved without the page's thread? Everything
/// but the base's tiles must be placed by the UI for any scroll.
fn movable(frame: &Frame) -> bool {
    #[cfg(target_os = "android")]
    if frame.hold_scroll { return false; }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    if !frame.mattes.is_empty() { return false; }
    frame.tiles.is_some() && frame.layers.iter().all(|l| l.motion == LayerMotion::Fixed)
}

/// Without the sharp picture of a zoomed screen: it is on a grid of its own, for the place
/// it was painted at. The page's thread paints another one.
fn without_detail(mut frame: Frame) -> Frame {
    if let Some(t) = frame.tiles.as_mut() {
        if let Some(id) = t.tree.layers.last().filter(|l| matches!(l.kind, TileLayerKind::Detail { .. })).map(|l| l.id) {
            let mut tree = (*t.tree).clone();
            tree.layers.pop();
            let mut updates = std::mem::take(&mut t.updates);
            updates.retain(|u| u.key.layer != id);
            *t = TiledFrame::new(Arc::new(tree), updates);
        }
    }
    frame
}

impl Far {
    /// The page's thread starts to change its tiles: nothing is sent from here
    /// until [`Far::end_paint`]. Lets go of the last frame's pixels (a tile nobody
    /// else holds is patched in place). Were frames sent from here since the last paint? Then the base's
    /// tiles the browser got with them and that the page's thread has not (`held`) are returned: the page may
    /// have changed since the list they were rastered from.
    pub fn begin_paint(&self, held: impl Fn(TileKey) -> bool) -> Option<Vec<TileUpdate>> {
        let mut st = lock(&self.state);
        st.painting = true;
        st.stamp += 1;
        let last = st.current.take();
        st.sent.then(|| last.and_then(|c| c.frame.tiles).map_or(Vec::new(), |t| t.updates.iter().filter(|u| u.key.layer == 0 && !held(u.key)).cloned().collect()))
    }

    /// The page's thread moves the animated layers of frame `seq`: a frame sent from here later has
    /// them where they are now.
    pub fn layer_props(&self, seq: u64, props: Vec<(u16, LayerProps)>, send: impl FnOnce(Vec<(u16, LayerProps)>)) {
        let mut st = lock(&self.state);
        if let Some(cur) = &mut st.current { cur.frame.apply_layer_props(seq, &props); }
        send(props);
    }

    /// Frames went out from here since the last paint: what the page's thread
    /// last sent is not what the browser shows.
    pub fn sent(&self) -> bool {
        lock(&self.state).sent
    }

    /// The paint is over. `frame` is what the browser has (or gets from `send`); `whole`: its base was
    /// painted as one canvas, with what the tiles do not hold.
    pub fn end_paint(&self, frame: &Frame, whole: bool, view_rows: i32, still: (f32, f32), let_go: Vec<TileKey>, send: Option<Box<dyn FnOnce() + '_>>) {
        let mut st = lock(&self.state);
        let last = (!whole && movable(frame)).then(|| without_detail(frame.clone()));
        st.current = last.map(|frame| Current {
            painted: HashMap::new(), ready: false,
            rows: frame.tiles.as_ref().map_or((0, 0), |t| { let g = t.tree.layers[0].grid(); (g.2, g.3) }),
            let_go,
            empty: HashSet::new(),
            view: view_rows, page: (frame.content.1 * frame.scale).ceil() as i32,
            still: ((still.0 * frame.scale).ceil() as i32, (still.1 * frame.scale).floor() as i32), frame,
        });
        if let Some(send) = send {
            send();
            st.sent = false;
        }
        st.painting = false;
        st.stamp += 1;
        drop(st);
        let mut mail = lock(&self.mail);
        mail.stopped = false;
        // The UI may have moved on while this was painted, or while nothing was sent from here.
        // Where nobody scrolls there is nothing to look for: the next scroll wakes the helper.
        if mail.scroll != frame.scroll || mail.scrolled.is_some_and(|at| at.elapsed() < SCROLLING) {
            mail.fresh = true;
            self.wake.notify_one();
        }
    }

    /// Has the UI scrolled a moment ago?
    pub fn scrolling(&self) -> bool {
        lock(&self.mail).scrolled.is_some_and(|at| at.elapsed() < SCROLLING)
    }

    /// What the base's tiles are rastered from now on.
    pub fn publish(&self, source: Source) {
        let mut st = lock(&self.state);
        st.source = Some(Arc::new(source));
        st.stamp += 1;
    }

    /// Another page, or the tab's pixels are released.
    pub fn clear(&self) {
        let mut st = lock(&self.state);
        st.current = None;
        st.source = None;
        st.stamp += 1;
    }

    /// The page's thread moved the page itself; the UI will follow.
    pub fn moved(&self, scroll: (f32, f32)) {
        let mut mail = lock(&self.mail);
        mail.scroll = scroll;
        mail.dir = 0;
    }

    fn run(&self) {
        loop {
            {
                let mut mail = lock(&self.mail);
                while !mail.fresh && !mail.closed {
                    mail = self.wake.wait(mail).unwrap_or_else(|e| e.into_inner());
                }
                if mail.closed { return; }
                mail.fresh = false;
            }
            let mut idle = 0;
            loop {
                let (scroll, dir, moving) = {
                    let mail = lock(&self.mail);
                    if mail.closed { return; }
                    if mail.stopped { break; }
                    (mail.scroll, mail.dir, mail.scrolled.is_some_and(|at| at.elapsed() < SCROLLING))
                };
                match self.step(scroll, dir, moving) {
                    Step::Done => break,
                    Step::Again => {}
                    Step::Wait { busy } => {
                        idle = if busy { 0 } else { idle + 1 };
                        if idle > IDLE_LOOKS { break; }
                        let mail = lock(&self.mail);
                        drop(self.wake.wait_timeout(mail, POLL));
                    }
                }
            }
        }
    }

    /// Scroll stats: what keeps the rows shown at `y` without pixels, when that changes. `st`: held.
    fn say(&self, st: &State, y: f32, why: &'static str) {
        if !crate::gui::scrollstats::on() { return; }
        let lack = st.current.as_ref().map_or(-1.0, |c| c.frame.missing_px(c.view as f32 / c.frame.scale, y, c.frame.scale));
        let why = if lack == 0.0 { "nothing" } else { why };
        let mut said = lock(&self.said);
        if *said == why { return; }
        *said = why;
        let rows = st.source.as_ref().map(|s| s.rows);
        crate::gui::scrollstats::trace(&format!("rows missing={lack:.0} why={why} y={y:.0} known={rows:?} busy={}", match self.busy.load(Ordering::SeqCst) { 0 => 0, at => now_ms().saturating_sub(at) }));
    }

    fn step(&self, scroll: (f32, f32), dir: i32, moving: bool) -> Step {
        #[cfg(test)]
        self.looks.fetch_add(1, Ordering::SeqCst);
        let since = self.busy.load(Ordering::SeqCst);
        let busy = since != 0;
        let (stamp, source, plan) = {
            let mut st = lock(&self.state);
            // (What is missing is worked out only for a thread that will not paint it in time.)
            if !st.painting && st.current.is_some() && st.source.is_some() && (!busy || now_ms().saturating_sub(since) < PATIENCE_MS) {
                self.say(&st, scroll.1, if busy { "to paint" } else { "idle thread" });
                return Step::Wait { busy };
            }
            if !st.painting { if let Some(cur) = st.current.as_mut() { cur.prepare(); } }
            if st.painting { self.say(&st, scroll.1, "painting"); return Step::Wait { busy: true }; }
            let (Some(cur), Some(source)) = (&st.current, &st.source) else {
                self.say(&st, scroll.1, if st.current.is_none() { "no frame to move" } else { "no list" });
                return Step::Wait { busy: false };
            };
            let tiles = cur.frame.tiles.as_ref().expect("movable");
            let view = &source.source.view;
            if scroll.0 != cur.frame.scroll.0 || view.scale != tiles.tree.scale { self.say(&st, scroll.1, "another scale"); return Step::Done; }
            let Some(plan) = plan(cur, tiles, scroll.1, dir, moving, &source) else { self.say(&st, scroll.1, "beyond the list"); return Step::Done };
            self.say(&st, scroll.1, "to paint");
            (st.stamp, source.clone(), plan)
        };
        let mut done = Vec::new();
        for (id, jobs) in &plan.jobs {
            let src = source.of(*id).expect("planned from it");
            let missed = src.fonts.misses();
            let from = TileSource { items: &src.items, index: Some(&src.index), view: src.view, fast: src.fast.as_ref() };
            done.extend(raster_tiles_prepared(RasterPool::global(), &from, &src.fonts, jobs).0.into_iter().map(|d| (*id, d)));
            if src.fonts.misses() != missed {
                // The snapshot lacks a font here: only the page's thread can paint this.
                self.say(&lock(&self.state), scroll.1, "a font");
                return Step::Done;
            }
        }
        let mut st = lock(&self.state);
        if st.painting || st.stamp != stamp || lock(&self.mail).stopped {
            return Step::Again;
        }
        // (The page's thread looks at `sent` after it has said it is idle.)
        if self.busy.load(Ordering::SeqCst) == 0 { return Step::Wait { busy: false }; }
        let Some(cur) = &mut st.current else { return Step::Done };
        let mut fresh = plan.back;
        for (layer, d) in done {
            // (A tile that cannot be rastered would be asked for again and again.)
            let Ok(pixels) = d.pixels else { return Step::Done };
            let key = TileKey { layer, col: d.rect.x.div_euclid(TS), row: d.rect.y.div_euclid(TS) };
            let data = match pixels.first() {
                Some(&p) if layer != 0 && p >> 24 == 0 && pixels.iter().all(|&q| q == p) => {
                    cur.empty.insert(key);
                    continue;
                }
                Some(&p) if pixels.iter().all(|&q| q == p) => TileData::Solid(p),
                _ => match TileBuf::owned(pixels) { Some(b) => TileData::Pixels(b), None => return Step::Done },
            };
            let gen = self.generations.fetch_add(1, Ordering::SeqCst) + 1;
            fresh.push(TileUpdate { key, gen, data, patch: None });
        }
        move_window(&mut cur.frame, plan.top, &plan.ids, plan.view, fresh);
        let frame = cur.frame.clone();
        (self.sink)(self.tab, self.epoch, FromContent::Frame(frame));
        st.sent = true;
        st.stamp += 1;
        Step::Again
    }
}

enum Step {
    /// The viewport and its margin are painted, or this is not for us.
    Done,
    /// Look at once.
    Again,
    Wait { busy: bool },
}

struct Plan {
    /// Device row of the page the window starts at.
    top: i32,
    /// Tiles of the page's own frame that come into the window again.
    back: Vec<TileUpdate>,
    /// By layer.
    jobs: Vec<(u16, Vec<TileJob>)>,
    /// The layers whose windows move, the base among them, and the viewport's rows.
    ids: Vec<u16>,
    view: (i32, i32),
}

/// The next tiles to raster for a viewport at `y` (CSS px): the missing ones it
/// shows, else (`moving`: the UI scrolls) some of the margin around it. `None`: nothing is missing, or
/// rows outside `known` would be needed.
fn plan(cur: &Current, tiles: &TiledFrame, y: f32, dir: i32, moving: bool, source: &Source) -> Option<Plan> {
    let base = &tiles.tree.layers[0];
    let ((x0, y0), (w, h)) = (base.origin_dev, (base.size_dev.0 as i32, base.size_dev.1 as i32));
    let last_top = (cur.page - h).max(0);
    let view_top = ((y * tiles.tree.scale).round() as i32).clamp(0, (cur.page - cur.view).max(0));
    let view = (view_top, view_top + cur.view);
    // Move the window only when the viewport comes near its end: half of the free rows.
    let slack = (h - cur.view).max(0) / 4;
    let near = (view.0 - slack).max(0) < y0 || (view.1 + slack).min(cur.page) > y0 + h;
    let top = if near {
        let free = (h - cur.view).max(0);
        let above = if dir >= 0 { free / 4 } else { free - free / 4 };
        let top = (view.0 - above).clamp(0, last_top);
        // At every scroll the window serves the sticky boxes in it must be where the list has them.
        let (from, to) = (cur.still.0, cur.still.1.saturating_sub(free));
        if view.0 < cur.still.0 || view.0 > cur.still.1 || from > to { return None; }
        top.clamp(from, to)
    } else { y0 };
    let (c0, c1) = (x0.div_euclid(TS), (x0 + w - 1).div_euclid(TS));
    let (r0, r1) = (top.div_euclid(TS), (top + h - 1).div_euclid(TS));
    let (mut missing, mut back) = (Vec::new(), Vec::new());
    let known = source.rows;
    let mut ids = vec![0];
    if tiles.tree.layers[1..].iter().map(|l| l.kind).eq(source.kinds.iter().copied()) {
        ids.extend(source.layers.iter().map(|(id, _)| *id).filter(|&id| tiles.tree.layers.get(id as usize).is_some_and(|l| l.origin_dev == base.origin_dev && l.size_dev == base.size_dev && l.offset_dev == (0, 0))));
    }
    for (row, col, layer) in (r0..=r1).flat_map(|r| (c0..=c1).map(move |c| (r, c))).flat_map(|(r, c)| ids.iter().map(move |&l| (r, c, l))) {
        {
            let key = TileKey { layer, col, row };
            if tiles.tile(key).is_some_and(|u| !matches!(u.data, TileData::Unchanged)) { continue; }
            if let Some(u) = cur.painted.get(&key) {
                back.push(u.clone());
                continue;
            }
            if layer != 0 && (cur.empty.contains(&key) || ((cur.rows.0..=cur.rows.1).contains(&row) && !cur.let_go.contains(&key))) { continue; }
            let (a, b) = (row * TS, row * TS + TS);
            if a < known.0 || b > known.1 { continue; }
            let distance = if b <= view.0 { view.0 - b + 1 } else if a >= view.1 { a - view.1 + 1 } else { 0 };
            missing.push((distance, layer, TileJob { rect: TileRect::new(col * TS, a, TILE_SIZE, TILE_SIZE), priority: if distance == 0 { Priority::Visible } else { Priority::Ahead } }));
        }
    }
    missing.sort_by_key(|(d, ..)| *d);
    let seen = missing.iter().filter(|(d, ..)| *d == 0).count();
    if seen == 0 && back.is_empty() && !moving { return None; }
    // (A full frame has no room for the margin.)
    let full = tiles.updates.iter().filter(|u| matches!(u.data, TileData::Pixels(_))).count() + MARGIN_JOBS > MAX_PIXEL_TILES;
    let mut jobs: Vec<(u16, Vec<TileJob>)> = Vec::new();
    for (_, layer, job) in missing.into_iter().take(if seen > 0 { seen } else if moving && !full { MARGIN_JOBS } else { 0 }) {
        match jobs.iter_mut().find(|(id, _)| *id == layer) {
            Some((_, all)) => all.push(job),
            None => jobs.push((layer, vec![job])),
        }
    }
    (!jobs.is_empty() || !back.is_empty()).then_some(Plan { top, back, jobs, ids, view })
}

/// Put the windows of the layers `ids` at device row `top` with the tiles they had there and
/// `fresh`. The other layers stay where they are on the page and the screen.
fn move_window(frame: &mut Frame, top: i32, ids: &[u16], view: (i32, i32), fresh: Vec<TileUpdate>) {
    let Some(tiles) = frame.tiles.as_mut() else { return };
    let mut tree = (*tiles.tree).clone();
    let moved = top - tree.layers[0].origin_dev.1;
    for l in &mut tree.layers {
        if ids.contains(&l.id) {
            l.origin_dev.1 = top;
            continue;
        }
        // (An animated layer is placed on the page's grid, a fixed one on the screen; the others from the window's corner.)
        if !matches!(l.kind, TileLayerKind::Fixed | TileLayerKind::Animated) { l.offset_dev.1 -= moved; }
    }
    let (c0, c1, r0, r1) = tree.layers[0].grid();
    let mut moving: HashMap<TileKey, TileUpdate> = HashMap::new();
    let mut updates = Vec::with_capacity(tiles.updates.len() + fresh.len());
    for u in std::mem::take(&mut tiles.updates).into_iter().chain(fresh) {
        if !ids.contains(&u.key.layer) {
            updates.push(u);
        } else if (c0..=c1).contains(&u.key.col) && (r0..=r1).contains(&u.key.row) {
            moving.insert(u.key, u);
        }
    }
    let mut moving: Vec<TileUpdate> = moving.into_values().collect();
    let pixels = |all: &[TileUpdate]| all.iter().filter(|u| matches!(u.data, TileData::Pixels(_))).count();
    let mut over = (pixels(&updates) + pixels(&moving)).saturating_sub(MAX_PIXEL_TILES);
    if over > 0 {
        // The tiles farthest from the viewport make room.
        moving.sort_by_key(|u| std::cmp::Reverse((view.0 - (u.key.row + 1) * TS).max(u.key.row * TS - view.1)));
        moving.retain(|u| {
            let go = over > 0 && matches!(u.data, TileData::Pixels(_));
            over -= go as usize;
            !go
        });
    }
    updates.extend(moving);
    let scale = tree.scale;
    *tiles = TiledFrame::new(Arc::new(tree), updates);
    if moved != 0 { frame.origin.1 = top as f32 / scale; }
}
