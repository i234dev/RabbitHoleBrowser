//! Cross-site subframes (desktop and Android). A tab owns a bounded tree of content
//! handles. All routing keys, process selection, storage, composition and
//! user input remain in the browser. The parent renderer gets a WindowProxy,
//! a load notification and checked messages, never the child's raster or DOM.

mod controls;
mod input;
mod placeholder;
mod ports;
mod route;
pub(super) mod sharp;
mod view;

pub(super) use controls::Select;
pub(super) use input::FieldFrame;
pub(super) use placeholder::Kind;
use placeholder::{load_failure, Stopped};

use super::App;
use super::content::{ContentConfig, ContentHandle, Frame, FromContent, OrientationLock, PageState, ToContent, ViewSize};
use super::ipc::{embedding::{self, Delegation, Embedding, Snapshot}, sites};
use rabbithole_engine::{LocalStorage, RemoteFrame, RemoteMessage};
use rabbithole_engine::net::{CookieJar, NetContext, Request, Url};
use rabbithole_engine::script::{CacheStorage, IndexedDbRegistry};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CHILD: u64 = 1 << 63;
const MAX_DOCUMENTS: usize = 10;
const MAX_PARTITIONS: usize = 8;
const MAX_VIEW_PIXELS: u64 = 3 * 1024 * 1024;
const MAX_TREE_PIXELS: u64 = 6 * 1024 * 1024;
/// Messages kept for a frame that is being restored.
const MAX_HELD_MESSAGES: usize = 16;
/// A document younger than this is never released.
const MIN_FRAME_AGE: Duration = Duration::from_secs(5);
/// How long a sandboxed frame waits for the processes that are leaving, and
/// how often it looks.
const PLACE_WAIT: Duration = Duration::from_secs(1);
const PLACE_LOOK: Duration = Duration::from_millis(16);
/// How often a frame the full pool refused looks for a free place.
const BLOCKED_LOOK: Duration = Duration::from_secs(2);
const FRAME_LOAD_TIMEOUT: Duration = Duration::from_secs(60);
/// How long an owner has to show the frame element fullscreen.
const FULLSCREEN_TIMEOUT: Duration = Duration::from_secs(5);

/// Unlike renderer-local frame ids, these pairs are never recycled.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Route {
    tab: u64,
    epoch: u64,
}

impl Route {
    fn of(handle: &ContentHandle) -> Self {
        Self { tab: handle.tab_id, epoch: handle.epoch }
    }
}

/// No reference to the profile's network, cookie, storage or database
/// objects. The partition lasts for the enclosing top document only.
struct Resources {
    net: Arc<NetContext>,
    cookies: Option<Arc<Mutex<CookieJar>>>,
    local: Arc<Mutex<LocalStorage>>,
    session: Arc<Mutex<LocalStorage>>,
    indexed_db: IndexedDbRegistry,
    cache_storage: CacheStorage,
}

impl Resources {
    fn new(block_cookies: bool) -> Self {
        Self {
            net: Arc::new(NetContext::new(None)),
            cookies: (!block_cookies).then(|| Arc::new(Mutex::new(CookieJar::new()))),
            local: Arc::default(),
            session: Arc::default(),
            indexed_db: IndexedDbRegistry::default(),
            cache_storage: CacheStorage::default(),
        }
    }

    fn config(&self, app: &App, site: String, embedding: Embedding, view: ViewSize) -> ContentConfig {
        let mut loader = app.engine.loader.clone();
        let fetcher = &mut loader.fetcher;
        fetcher.net = self.net.clone();
        fetcher.cookies = self.cookies.clone();
        fetcher.headers.clear();
        fetcher.cookie_broker = None;
        fetcher.network_broker = None;
        fetcher.blocked_requests = Arc::default();
        fetcher.log = None;
        fetcher.timing = None;
        fetcher.observer = None;
        // As its cookies: what the user gave on the page around it is not its.
        fetcher.auth = Arc::default();
        fetcher.auth_prompt = None;
        ContentConfig {
            window_context: None,
            loader,
            settings: app.content_settings(),
            local_storage: self.local.clone(),
            session_storage: self.session.clone(),
            indexed_db: self.indexed_db.clone(),
            cache_storage: self.cache_storage.clone(),
            next_download_id: app.next_download_id.clone(),
            view,
            system_fonts: true,
            console_to_stderr: false,
            download: None,
            site: Some(site),
            embedding: Some(embedding),
        }
    }
}

struct Document {
    handle: ContentHandle,
    url: Option<Url>,
    view: ViewSize,
    /// The owner's pixels per layout pixel before any surface budget cut.
    /// Fitting a wide document changes this independently of screen density.
    owner_scale: f32,
    scroll: (f32, f32),
    frame: Option<Frame>,
    /// The zoom, and the part on screen (viewport CSS px), it was asked to
    /// paint a sharp picture for.
    sharpened: Option<(f32, rabbithole_engine::gfx::Rect)>,
    state: PageState,
    /// Told by this document of itself.
    text_field: Option<Box<super::content::FieldText>>,
    revision: u64,
    handoffs: u8,
    /// The GET that started this document, for a placeholder retry.
    retry: Option<Request>,
    /// The user sent input to this document (it may hold state a reload loses).
    touched: std::cell::Cell<bool>,
    /// The URL of the first commit (after redirects); a different current URL
    /// means the page moved itself (history, location) and a reload would lose that.
    first_url: Option<Url>,
    /// When this document started (a young frame is never released).
    started: Instant,
}

/// The owner's navigation identifies its src or form submission. An
/// embedded document may subsequently navigate itself without changing
/// that identity. Redirects belong to the same load, including its budget.
struct FrameLoad {
    document: u64,
    deadline: Option<Instant>,
}

impl FrameLoad {
    fn new(now: Instant) -> Self {
        Self { document: 0, deadline: Some(now + FRAME_LOAD_TIMEOUT) }
    }

    fn navigate(&mut self, redirected: bool, now: Instant) -> bool {
        if self.deadline.is_some_and(|end| end <= now) { return false; }
        if redirected { return self.deadline.is_some(); }
        self.document += 1;
        // A new document that replaces a pending one cannot indefinitely
        // extend the owner's initial load delay.
        self.deadline.get_or_insert(now + FRAME_LOAD_TIMEOUT);
        true
    }

    fn finish(&mut self) -> Option<u64> {
        self.deadline.take().map(|_| self.document)
    }
}

/// A remote document's fullscreen element needs its frame element to be
/// fullscreen too, in a renderer only the browser can reach.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Fullscreen {
    #[default]
    None,
    /// The owner was told; its snapshot does not show it yet.
    Asked,
    Shown,
    /// The owner left it; the document was told to.
    Leaving,
}

#[derive(Debug, PartialEq, Eq)]
enum FullscreenStep {
    Owner(bool),
    ExitDocument,
}

impl Fullscreen {
    /// `wants`: the document has a fullscreen element (and may, see
    /// `host.rs`). `shown`: the frame element is fullscreen in the owner.
    fn next(self, wants: bool, shown: bool) -> (Self, Option<FullscreenStep>) {
        match self {
            Self::None if wants => (Self::Asked, Some(FullscreenStep::Owner(true))),
            Self::Asked | Self::Shown if !wants => (Self::None, Some(FullscreenStep::Owner(false))),
            Self::Asked if shown => (Self::Shown, None),
            Self::Shown if !shown => (Self::Leaving, Some(FullscreenStep::ExitDocument)),
            Self::Leaving if !wants => (Self::None, None),
            same => (same, None),
        }
    }
}

struct Node {
    owner: Route,
    spec: RemoteFrame,
    /// What the next document of this frame may be delegated: the browser's
    /// record of the owner, and the frame elements as the owner reports them.
    delegation: Delegation,
    /// How far the document's own fullscreen has reached the owner.
    fullscreen: Fullscreen,
    /// When an owner that was asked and has not shown it is given up on.
    fullscreen_deadline: Option<Instant>,
    /// Keep a tombstone after a denial, crash or failed bind. A repaint may
    /// update geometry but must never trigger another POST or restart loop.
    document: Option<Document>,
    load: FrameLoad,
    /// Why there is no document, when a placeholder should say so.
    stopped: Option<Stopped>,
    /// Not near the viewport: not shown, and throttled in its renderer
    /// (no animation ticks, no paints, no frames sent).
    far: bool,
    /// Last measured distance to the viewport (CSS px).
    distance: f32,
    /// Much farther (over a screen and a half): may be released under
    /// memory pressure and is restored on the way back.
    distant: bool,
    /// Released under memory pressure; the request restores it when the
    /// frame comes back near the viewport (or a message needs it).
    evicted: Option<Request>,
    /// Messages for an evicted frame, delivered once it has loaded.
    held: Vec<RemoteMessage>,
    /// Being restored after an eviction: messages wait for its load.
    restoring: bool,
    /// A sandboxed frame's next document, until a process leaves its place.
    /// The one it replaces has no say any more, as if it were gone.
    waiting: Option<Waiting>,
}

struct Waiting {
    request: Request,
    handoffs: u8,
    tab: u64,
    until: Instant,
}

#[cfg(test)]
rabbithole_tls::thread_local! {
    /// How often a sandboxed frame of this thread's browser had to wait.
    pub(super) static WAITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Where a sandboxed frame can go now.
enum Place {
    Free,
    /// A process is leaving.
    Soon,
    Full,
}

impl Node {
    /// Composited and active (not clipped away, not far from the viewport).
    fn shown(&self) -> bool {
        !self.spec.clip.is_empty() && !self.far
    }

    fn route(&self) -> Option<Route> {
        self.document.as_ref().map(|d| Route::of(&d.handle))
    }
    fn matches(&self, owner: Route, id: u64, navigation: u64) -> bool {
        self.owner == owner && self.spec.id == id && self.spec.navigation == navigation
    }
}

/// A src change can produce an empty snapshot while the engine advances
/// the navigation. Keep only the browser's tab number for admission while
/// the old forwarder drains. No handle, request or permission survives.
struct Departure {
    owner: Route,
    id: u64,
    navigation: u64,
    tab: u64,
}

#[derive(Default)]
struct Departures(VecDeque<Departure>);

impl Departures {
    fn record(&mut self, departure: Departure) {
        if self.0.len() == embedding::MAX_FRAMES { self.0.pop_front(); }
        self.0.push_back(departure);
    }

    fn forget_owner(&mut self, owner: Route) {
        self.0.retain(|d| d.owner != owner);
    }

    fn tab_for(&mut self, owner: Route, id: u64, navigation: u64, epoch: u64) -> Option<u64> {
        let Some(i) = self.0.iter().position(|d| d.owner == owner && d.id == id) else {
            return Some(CHILD | epoch);
        };
        // The engine issues increasing navigation serials within an owner.
        if navigation <= self.0[i].navigation { return None; }
        self.0.remove(i).map(|d| d.tab)
    }
}

/// The name each frame has now, if its document changed it: the next document
/// of the frame gets that one, unless the page gave the frame another.
#[derive(Default)]
struct Names(Vec<Name>);

struct Name {
    owner: Route,
    id: u64,
    /// Of the name the page gave.
    given: u64,
    now: String,
}

impl Names {
    fn hash(name: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        name.hash(&mut hasher);
        hasher.finish()
    }

    fn changed(&mut self, spec: &RemoteFrame, owner: Route, now: String) {
        let old = self.0.iter().position(|n| n.owner == owner && n.id == spec.id).map(|i| self.0.remove(i));
        let given = old.map_or_else(|| Self::hash(&spec.name), |n| n.given);
        if self.0.len() == embedding::MAX_FRAMES { self.0.remove(0); }
        let kept: usize = self.0.iter().map(|n| n.now.len()).sum();
        let now = if kept + now.len() > embedding::MAX_PAGE_NAMES { String::new() } else { now };
        self.0.push(Name { owner, id: spec.id, given, now });
    }

    /// For a navigation the page starts, with the name it gives.
    fn next(&mut self, owner: Route, id: u64, given: &str) -> Option<String> {
        let i = self.0.iter().position(|n| n.owner == owner && n.id == id)?;
        if self.0[i].given != Self::hash(given) {
            self.0.remove(i);
            return None;
        }
        Some(self.0[i].now.clone())
    }

    /// For one the document of the frame starts.
    fn now(&self, owner: Route, id: u64) -> Option<&String> {
        self.0.iter().find(|n| n.owner == owner && n.id == id).map(|n| &n.now)
    }
}

#[derive(Default)]
pub(super) struct Tree {
    /// Secret key of the descendant proofs, random per tree (OS-seeded SipHash).
    key: std::collections::hash_map::RandomState,
    /// Message budget per sending renderer epoch, with its last use.
    budgets: std::cell::RefCell<HashMap<u64, (route::Bucket, Instant)>>,
    ports: ports::Table,
    peers: HashMap<u64, Vec<Route>>,
    partition: u64,
    root_revision: u64,
    resources: HashMap<String, Resources>,
    nodes: Vec<Node>,
    departures: Departures,
    names: Names,
    input: input::Input,
    display: view::Display,
    /// The user has just pressed a refused frame to open it.
    asked: bool,
}

fn next_epoch(app: &mut App) -> u64 {
    let epoch = app.next_epoch;
    app.next_epoch += 1;
    epoch
}

/// A frame that does not start leaves a line in the page's console.
/// The Android lab reads the log. Desktop has no log backend here.
fn skipped(app: &mut App, idx: usize, node: &Node, reason: &str) {
    #[cfg(target_os = "android")]
    log::info!("isolation embedded skipped reason={reason} owner={} id={}", node.owner.tab, node.spec.id);
    let why = match reason {
        "policy" => "the policy of the page or its sandbox does not allow it",
        "size" => "too many frames, or too large for what is left of the page's budget",
        "partitions" => "the page has frames of too many sites",
        "processes" => "all the processes for frames are in use",
        other => other,
    };
    let url = node.spec.request.url.origin();
    if let Some(tab) = app.tabs.get_mut(idx) { tab.console.push("warn", format!("Frame of {url} not loaded: {why}")); }
}

fn pixels(view: ViewSize) -> u64 {
    u64::from(view.width) * u64::from(view.height)
}

// Use the last view sent to the root renderer. In a headless window
// its real dimensions and scale can differ from the default window.
fn root_view(app: &App, idx: usize) -> ViewSize {
    app.tabs[idx].view.unwrap_or_else(|| app.view_for(idx))
}

/// The view of a frame's document, painted with at most `limit` pixels.
fn frame_view(frame: &RemoteFrame, root: ViewSize, limit: u64) -> Option<ViewSize> {
    let scale = root.scale;
    let (w, h) = ((frame.rect.w * scale).round(), (frame.rect.h * scale).round());
    if !(0.1..=16.0).contains(&scale) || !w.is_finite() || !h.is_finite() || w < 0.0 || h < 0.0 {
        return None;
    }
    let mut view = ViewSize::new(w as u32, h as u32, scale);
    if root.viewport_meta.is_some_and(|zoom| zoom < 1.0) {
        // Only the root page fits the phone. Keep a child at its CSS box
        // size, independent of rounding to raster pixels and surface limits.
        view.viewport.width = frame.rect.w.max(1.0);
        view.viewport.height = frame.rect.h.max(1.0);
        view.device_scale = root.device_scale;
        view.screen = root.screen.or(Some((root.width, root.height)));
    }
    if w <= 4096.0 && h <= 4096.0 && pixels(view) <= limit {
        return Some(view);
    }

    // A dialog on a dense display, a long list of comments: too large to be
    // painted sharp, so with fewer pixels rather than not at all.
    // Preserve the logical viewport and the device scale across resizes.
    let ratio = (limit as f64 / pixels(view) as f64).sqrt()
        .min(4096.0 / f64::from(view.width.max(view.height)));
    view.width = ((f64::from(view.width) * ratio) as u32).max(1);
    view.height = ((f64::from(view.height) * ratio) as u32).max(1);
    view.scale *= ratio as f32;
    (view.scale >= 0.1 && pixels(view) <= limit).then_some(view)
}

impl Tree {
    /// Is any cross-site child frame known? (The GPU compositor leaves the
    /// page to the CPU then: the children are found by marker pixels.)
    pub(in crate::gui) fn has_nodes(&self) -> bool {
        !self.nodes.is_empty()
    }

    /// The session driver can verify process separation without exposing
    /// any child DOM, storage, request URL or pixels to the parent document.
    pub(super) fn live_frames(&self) -> impl Iterator<Item = (&ContentHandle, bool)> {
        self.nodes.iter().filter_map(|n| {
            let doc = n.document.as_ref()?;
            Some((&doc.handle, doc.url.is_some() && doc.frame.is_some()))
        })
    }

    #[cfg(test)]
    pub(super) fn waiting_frames(&self) -> usize {
        self.nodes.iter().filter(|n| n.waiting.is_some()).count()
    }

    /// Whether a sandboxed frame has a process of its own here.
    pub(super) fn has_opaque_frames(&self) -> bool {
        self.nodes.iter().any(|n| n.spec.origin_sandboxed && n.document.is_some())
    }

    fn position(&self, route: Route) -> Option<usize> {
        self.nodes.iter().position(|node| node.route() == Some(route))
    }

    fn handle<'a>(&'a self, app: &'a App, idx: usize, route: Route) -> Option<&'a ContentHandle> {
        if route.tab & CHILD != 0 {
            self.nodes[self.position(route)?].document.as_ref().map(|d| &d.handle)
        } else {
            app.tabs.get(idx)?.content.as_ref().filter(|h| Route::of(h) == route)
        }
    }

    fn complete(&mut self, app: &App, idx: usize, pos: usize) {
        let node = &mut self.nodes[pos];
        let Some(document) = node.load.finish() else { return };
        let (owner, id, navigation) = (node.owner, node.spec.id, node.spec.navigation);
        if let Some(target) = self.handle(app, idx, owner) {
            target.send(ToContent::RemoteLoaded { id, navigation, document });
        }
    }

    fn detach(&mut self, route: Route) {
        self.input.revoke(route);
        self.display.invalidate();
        let mut pending = vec![route];
        while let Some(owner) = pending.pop() {
            self.departures.forget_owner(owner);
            self.names.0.retain(|n| n.owner != owner);
            self.ports.detach(owner);
            self.peers.remove(&owner.epoch);
            self.nodes.retain(|node| {
                if node.owner != owner { return true; }
                if let Some(child) = node.route() {
                    self.input.revoke(child);
                    pending.push(child);
                }
                false
            });
        }
        if self.exiting_frame().is_some_and(|r| self.position(r).is_none() || r == route) {
            self.cancel_fullscreen_exit();
        }
        if !self.peers.is_empty() { self.sibling_views(None); }
    }

    /// Stop and remember why. The tombstone semantics are unchanged.
    fn fail(&mut self, app: &App, idx: usize, pos: usize, kind: Kind, request: Option<&Request>) {
        let retry = request.or(self.nodes[pos].document.as_ref().and_then(|d| d.retry.as_ref())).cloned();
        self.stop(app, idx, pos);
        self.nodes[pos].stopped = Some(Stopped::new(kind, retry.as_ref()));
    }

    fn stop(&mut self, app: &App, idx: usize, pos: usize) {
        self.nodes[pos].stopped = None;
        self.nodes[pos].evicted = None;
        self.nodes[pos].restoring = false;
        self.nodes[pos].waiting = None;
        self.nodes[pos].held.clear();
        self.leave_fullscreen(app, idx, pos);
        self.complete(app, idx, pos);
        if let Some(previous) = self.nodes[pos].document.take() {
            self.detach(Route::of(&previous.handle));
        }
    }

    /// Carry the fullscreen state of the document in `pos` to its owner, and
    /// the owner's back to it.
    fn sync_fullscreen(&mut self, app: &App, idx: usize, pos: usize) {
        let node = &self.nodes[pos];
        let wants = node.document.as_ref().is_some_and(|d| d.state.fullscreen);
        // An owner that hides the element it shows gives the window back.
        if wants && node.fullscreen == Fullscreen::Shown && node.spec.rect.is_empty() {
            return self.revoke_fullscreen(app, idx, pos);
        }
        let (next, step) = node.fullscreen.next(wants, node.spec.fullscreen);
        if node.fullscreen == Fullscreen::Shown && next != Fullscreen::Shown {
            self.begin_fullscreen_exit();
        } else if next == Fullscreen::Asked && node.fullscreen != next {
            self.cancel_fullscreen_exit();
        }
        if next != node.fullscreen {
            self.nodes[pos].fullscreen_deadline = (next == Fullscreen::Asked).then(|| Instant::now() + FULLSCREEN_TIMEOUT);
        }
        self.nodes[pos].fullscreen = next;
        match step {
            Some(FullscreenStep::Owner(on)) => self.tell_owner_fullscreen(app, idx, pos, on),
            Some(FullscreenStep::ExitDocument) => {
                if let Some(document) = &self.nodes[pos].document { document.handle.send(ToContent::ExitFullscreen); }
            }
            None => {}
        }
    }

    /// Take fullscreen back from a document that keeps asking for it.
    fn revoke_fullscreen(&mut self, app: &App, idx: usize, pos: usize) {
        self.leave_fullscreen(app, idx, pos);
        self.nodes[pos].fullscreen = Fullscreen::Leaving;
        if let Some(document) = &self.nodes[pos].document { document.handle.send(ToContent::ExitFullscreen); }
    }

    /// Owners that were asked and did not show their frame element in time.
    fn expire_fullscreen(&mut self, app: &App, idx: usize, now: Instant) {
        for pos in 0..self.nodes.len() {
            if self.nodes[pos].fullscreen_deadline.is_some_and(|end| end <= now) { self.revoke_fullscreen(app, idx, pos); }
        }
    }

    /// The document that asked for fullscreen is going away.
    fn leave_fullscreen(&mut self, app: &App, idx: usize, pos: usize) {
        self.nodes[pos].fullscreen_deadline = None;
        if matches!(std::mem::take(&mut self.nodes[pos].fullscreen), Fullscreen::Asked | Fullscreen::Shown) {
            self.tell_owner_fullscreen(app, idx, pos, false);
        }
    }

    fn tell_owner_fullscreen(&self, app: &App, idx: usize, pos: usize, on: bool) {
        let node = &self.nodes[pos];
        if let Some(owner) = self.handle(app, idx, node.owner) {
            owner.send(ToContent::RemoteFullscreen { id: node.spec.id, navigation: node.spec.navigation, on });
        }
    }

    /// The first frame the browser covers the window for. Its record, not
    /// the owner's report of an element being fullscreen.
    fn covering(&self) -> Option<usize> {
        self.nodes.iter().position(|n| matches!(n.fullscreen, Fullscreen::Asked | Fullscreen::Shown))
    }

    /// Tell the page and every frame that covers the window to leave it.
    fn exit_fullscreen(&self, root: Option<&ContentHandle>) {
        self.begin_fullscreen_exit();
        let frames = self.nodes.iter().filter(|n| matches!(n.fullscreen, Fullscreen::Asked | Fullscreen::Shown))
            .filter_map(|n| n.document.as_ref().map(|d| &d.handle));
        for handle in root.into_iter().chain(frames) { handle.send(ToContent::ExitFullscreen); }
    }

    /// Whether a shown fullscreen document of another process has a keyboard lock.
    pub(super) fn fullscreen_keyboard_lock(&self) -> bool {
        self.nodes.iter().filter(|n| n.fullscreen == Fullscreen::Shown).filter_map(|n| n.document.as_ref()).any(|d| d.state.keyboard_lock)
    }

    /// The orientation a shown fullscreen document of another process locked.
    pub(super) fn fullscreen_orientation(&self) -> OrientationLock {
        self.nodes.iter().filter(|n| n.fullscreen == Fullscreen::Shown)
            .filter_map(|n| Some(n.document.as_ref()?.state.orientation))
            .find(|&o| o != OrientationLock::None).unwrap_or_default()
    }

    /// The view of the document in `pos`, in the pixels the others leave.
    fn view_of(&self, pos: usize, root: ViewSize) -> Option<ViewSize> {
        let (mut left, mut count) = (MAX_TREE_PIXELS, 1);
        // One frame covering the window does not give way to what it covers.
        if self.covering() != Some(pos) {
            for doc in self.nodes.iter().enumerate().filter(|(index, _)| *index != pos).filter_map(|(_, node)| node.document.as_ref()) {
                left = left.saturating_sub(pixels(doc.view));
                count += 1;
            }
        }
        if count > MAX_DOCUMENTS { return None; }
        frame_view(&self.nodes[pos].spec, root, left.min(MAX_VIEW_PIXELS))
    }

    /// Never sleeps: an advertisement that changes every few seconds must not
    /// hold the thread that draws the window.
    fn place_for_opaque(&self, app: &mut App, idx: usize, tab: u64) -> Place {
        let (epoch, partition) = (app.next_epoch, self.partition);
        if sites::can_start_frame(tab, epoch, sites::OPAQUE, partition) { return Place::Free; }
        if sites::opaque_place_is_coming(tab, epoch, partition) || idx == app.active && app.release_opaque_behind() {
            Place::Soon
        } else { Place::Full }
    }

    /// Start the sandboxed frames whose place is free. Those with none to
    /// come, or after `PLACE_WAIT`, stay empty. True if one does.
    fn start_waiting(&mut self, app: &mut App, idx: usize, now: Instant) -> bool {
        let mut refused = false;
        let waiting: Vec<_> = self.nodes.iter().filter(|n| n.waiting.is_some()).map(placeholder::Key::of).collect();
        for key in waiting {
            let Some(pos) = self.nodes.iter().position(|n| placeholder::Key::of(n) == key) else { continue };
            let Some((tab, until)) = self.nodes[pos].waiting.as_ref().map(|w| (w.tab, w.until)) else { continue };
            match self.place_for_opaque(app, idx, tab) {
                Place::Soon if now < until => continue,
                Place::Free => {
                    let Some(Waiting { request, handoffs, .. }) = &self.nodes[pos].waiting else { continue };
                    let (request, handoffs) = (request.clone(), *handoffs);
                    self.launch(app, idx, pos, request, handoffs);
                }
                _ => {
                    let request = self.nodes[pos].waiting.take().map(|w| w.request);
                    self.fail(app, idx, pos, Kind::ProcessLimit, request.as_ref());
                    refused = true;
                }
            }
        }
        refused
    }

    fn launch(&mut self, app: &mut App, idx: usize, pos: usize, request: Request, handoffs: u8) {
        // One attempt at a time for each frame: this one.
        let waited = self.nodes[pos].waiting.take();
        // Whatever happens next, the document that asked for fullscreen goes.
        self.leave_fullscreen(app, idx, pos);
        let spec = &self.nodes[pos].spec;
        let site = sites::key_for_url(&request.url);
        if (spec.forms_disabled && request.method != "GET")
            || !rabbithole_engine::allows_frame_target(&spec.frame_policy, &spec.ancestors[0], &request.url, handoffs != 0) {
            skipped(app, idx, &self.nodes[pos], "policy");
            self.stop(app, idx, pos);
            return;
        }
        let root = root_view(app, idx);
        let Some(view) = self.view_of(pos, root) else {
            skipped(app, idx, &self.nodes[pos], "size");
            self.stop(app, idx, pos);
            return;
        };
        if !spec.origin_sandboxed && !self.resources.contains_key(&site) && self.resources.len() >= MAX_PARTITIONS {
            skipped(app, idx, &self.nodes[pos], "partitions");
            self.stop(app, idx, pos);
            return;
        }
        let epoch = next_epoch(app);
        // A child-initiated navigation already has a live route. For a
        // parent-initiated change, recover the same frame's admission slot.
        // Both paths start a new epoch with a fresh browser-issued grant.
        let tab = if let Some(old) = self.nodes[pos].route() {
            old.tab
        } else if let Some(waited) = &waited {
            waited.tab
        } else if let Some(tab) = self.departures.tab_for(self.nodes[pos].owner, spec.id, spec.navigation, epoch) {
            tab
        } else {
            self.stop(app, idx, pos);
            return;
        };
        if spec.origin_sandboxed {
            match self.place_for_opaque(app, idx, tab) {
                Place::Free => {}
                Place::Soon => {
                    let until = waited.map_or_else(|| Instant::now() + PLACE_WAIT, |w| w.until);
                    self.nodes[pos].waiting = Some(Waiting { request, handoffs, tab, until });
                    #[cfg(test)]
                    WAITS.with(|n| n.set(n.get() + 1));
                    return;
                }
                Place::Full => {
                    #[cfg(target_os = "android")]
                    log::info!("isolation embedded admission rejected tab={tab} epoch={epoch} site-limit");
                    skipped(app, idx, &self.nodes[pos], "processes");
                    self.fail(app, idx, pos, Kind::ProcessLimit, Some(&request));
                    return;
                }
            }
        }
        let spec = &self.nodes[pos].spec;
        let embedding = Embedding {
            name: spec.name.clone(),
            margins: spec.margins,
            partition: self.partition,
            ancestors: spec.ancestors.clone(),
            origin_sandboxed: spec.origin_sandboxed,
            sandbox_flags: spec.sandbox_flags,
            scripts_disabled: spec.scripts_disabled,
            forms_disabled: spec.forms_disabled,
            popups_disabled: spec.popups_disabled,
            frame_policy: spec.frame_policy.clone(),
            delegation: self.nodes[pos].delegation.clone(),
        };
        // Keep the number of live frame documents within the budget: release
        // the farthest frames the user has not touched before starting this one.
        self.enforce_budget(app, idx, Some(pos), 1);
        // Match Host::start. Only ordinary documents can join a renderer.
        if !embedding.origin_sandboxed && idx == app.active && !sites::can_start_frame(tab, epoch, &site, self.partition) {
            app.make_room_for_frame(tab, epoch, &site, self.partition, self.may_cost());
        }
        let mut config = if embedding.origin_sandboxed {
            // The one document owns the resources. Nothing is retained in
            // the tree for a second frame, reload or redirect handoff.
            Resources::new(true).config(app, site, embedding, view)
        } else {
            self.resources.entry(site.clone())
                .or_insert_with(|| Resources::new(app.settings.block_third_party_cookies))
                .config(app, site, embedding, view)
        };
        let source = self.nodes[pos].route()
            .and_then(|route| self.handle(app, idx, route))
            .filter(|handle| handle.local_network.as_ref().is_some_and(|n| n.knows(request.client())))
            .or_else(|| self.handle(app, idx, self.nodes[pos].owner));
        config.loader.fetcher.local_network = source.and_then(|h| h.local_network.as_ref())
            .map(|n| n.child()).or_else(|| app.engine.loader.fetcher.local_network.as_ref().map(|_| Default::default()));
        config.settings.dark = self.nodes[pos].spec.dark;
        let handle = ContentHandle::spawn(tab, epoch, config, app.sink.clone());
        let Some(binding) = handle.binding_id() else {
            let full = handle.admission_rejected();
            #[cfg(target_os = "android")]
            if full {
                log::info!("isolation embedded admission rejected tab={tab} epoch={epoch} site-limit");
            } else {
                log::info!("isolation embedded start failed tab={tab} epoch={epoch}");
            }
            skipped(app, idx, &self.nodes[pos], if full { "processes" } else { "its process did not start" });
            let kind = if full { Kind::ProcessLimit } else { Kind::Unavailable };
            self.fail(app, idx, pos, kind, Some(&request));
            return;
        };
        let visible = idx == app.active && !app.in_background && self.nodes[pos].shown();
        // The Android lab reads these lines. Desktop has no log backend here.
        #[cfg(target_os = "android")]
        log::info!("isolation embedded start id={binding} tab={tab} epoch={epoch} owner={} depth={} visible={visible}",
            self.nodes[pos].owner.tab, self.nodes[pos].spec.ancestors.len());
        #[cfg(not(target_os = "android"))]
        let _ = binding;
        let old = self.nodes[pos].document.replace(Document {
            handle, view, owner_scale: root.scale, url: None, state: PageState::default(), text_field: None, scroll: (0.0, 0.0),
            frame: None, sharpened: None, revision: 0, handoffs, retry: (request.method == "GET").then(|| request.clone()),
            touched: Default::default(), first_url: None, started: Instant::now(),
        });
        let current = self.nodes[pos].route().unwrap();
        if !self.nodes[pos].spec.origin_sandboxed {
            self.sibling_views(Some((current, request.url.origin())));
        }
        let handle = &self.nodes[pos].document.as_ref().unwrap().handle;
        handle.send(ToContent::SetActive(visible));
        if idx != app.active || app.in_background || self.nodes[pos].far { handle.send(ToContent::Throttle(true)); }
        handle.send(ToContent::Navigate { request, push_history: false });
        if let Some(old) = old {
            self.detach(Route::of(&old.handle));
        }
    }

    fn resize(&mut self, app: &App, idx: usize, pos: usize, prev_hidden: bool) {
        if self.nodes[pos].document.is_none() { return; }
        let root = root_view(app, idx);
        let Some(view) = self.view_of(pos, root) else {
            self.stop(app, idx, pos);
            return;
        };
        let node = &mut self.nodes[pos];
        let hidden = !node.shown();
        let doc = node.document.as_mut().unwrap();
        doc.owner_scale = root.scale;
        if view != doc.view {
            doc.view = view;
            doc.frame = None;
            doc.handle.send(ToContent::Resize(view));
        }
        if hidden || !node.spec.interactive {
            self.input.revoke(Route::of(&doc.handle));
            self.input.exit.revoke(Route::of(&doc.handle));
        }
        if prev_hidden != hidden {
            let active = !hidden && idx == app.active && !app.in_background;
            doc.handle.send(ToContent::SetActive(active));
            // A frame nobody can see animates at the throttled rate, however near it is.
            doc.handle.send(ToContent::Throttle(!active));
            if hidden { doc.frame = None; }
        }
    }

    pub(super) fn sync_scale(&mut self, app: &App, idx: usize) {
        self.display.invalidate();
        for pos in (0..self.nodes.len()).rev() {
            let Some(node) = self.nodes.get(pos) else { continue };
            self.resize(app, idx, pos, !node.shown());
        }
    }
}

impl Tree {
    /// The new frames of a document that may have none stay empty, and it does
    /// not wait for them.
    fn refuse_frames(&self, app: &App, idx: usize, owner: Route, snapshot: &Snapshot) {
        let Some(handle) = self.handle(app, idx, owner) else { return };
        for frame in snapshot.frames.iter().filter(|frame| !frame.placement_only) {
            handle.send(ToContent::RemoteLoaded { id: frame.id, navigation: frame.navigation, document: 0 });
        }
    }

    /// Accept changes only from a live, committed owner. The inherited
    /// suffix of the ancestor chain is the browser's own record.
    fn snapshot(&mut self, app: &mut App, idx: usize, owner: Route, snapshot: Snapshot) {
        let (url, inherited, scripts_disabled, forms_disabled, popups_disabled, apps_disabled, top_disabled, top_unasked, sandbox_flags) = if owner.tab & CHILD != 0 {
            let Some(pos) = self.position(owner) else { return };
            let node = &mut self.nodes[pos];
            // Only tuple origins can authenticate an ancestor chain. An
            // opaque document cannot name its URL as the owner of a tree.
            if node.spec.origin_sandboxed { return self.refuse_frames(app, idx, owner, &snapshot); }
            let Some(document) = &mut node.document else { return };
            let Some(url) = &document.url else { return };
            if snapshot.revision <= document.revision { return; }
            document.revision = snapshot.revision;
            (url.clone(), node.spec.ancestors.clone(), node.spec.scripts_disabled, node.spec.forms_disabled, node.spec.popups_disabled, node.spec.apps_disabled,
                node.spec.top_disabled, node.spec.top_unasked, node.spec.sandbox_flags)
        } else {
            let Some(url) = app.tabs[idx].current_url.clone() else { return };
            if app.tabs[idx].opaque { return self.refuse_frames(app, idx, owner, &snapshot); }
            if !embedding::clean_url(&url) || snapshot.revision <= self.root_revision
                || self.handle(app, idx, owner).and_then(|h| h.site()) != Some(sites::key_for_url(&url).as_str()) {
                return;
            }
            self.root_revision = snapshot.revision;
            if self.partition == 0 { self.partition = next_epoch(app); }
            (url, Vec::new(), false, false, false, false, false, true, 0)
        };
        self.display.invalidate();
        for pos in 0..self.nodes.len() {
            let node = &self.nodes[pos];
            if node.owner == owner && !snapshot.frames.iter().any(|f| node.matches(owner, f.id, f.navigation)) {
                self.leave_fullscreen(app, idx, pos);
            }
        }
        let mut removed = Vec::new();
        self.nodes.retain(|node| {
            if node.owner != owner || snapshot.frames.iter().any(|f| node.matches(owner, f.id, f.navigation)) {
                return true;
            }
            let route = node.route();
            if let Some(tab) = route.map(|route| route.tab).or(node.waiting.as_ref().map(|w| w.tab)) {
                self.departures.record(Departure { owner, id: node.spec.id, navigation: node.spec.navigation, tab });
            }
            removed.extend(route);
            false
        });
        for route in removed { self.detach(route); }

        for mut frame in snapshot.frames {
            // One element per document of the owner's renderer on the chain,
            // or the report delegates nothing.
            let containers = std::mem::take(&mut frame.containers);
            let delegation = Delegation {
                owner: snapshot.sender.clone(),
                containers: if containers.len() + inherited.len() == frame.ancestors.len() { containers } else { Vec::new() },
            };
            frame.scripts_disabled |= scripts_disabled;
            frame.forms_disabled |= forms_disabled;
            frame.sandbox_flags |= sandbox_flags;
            let block_tabs = rabbithole_engine::script::SANDBOX_KEEP_IN_POPUPS | rabbithole_engine::script::SANDBOX_NO_POPUPS;
            frame.popups_disabled |= popups_disabled || frame.sandbox_flags & block_tabs != 0;
            frame.apps_disabled |= apps_disabled;
            frame.top_disabled |= top_disabled || frame.sandbox_flags & rabbithole_engine::script::SANDBOX_NO_TOP_NAVIGATION != 0;
            frame.top_unasked &= top_unasked;
            // A warped frame's clip is the bounding box of its transformed box: it is
            // bounded by the owner's area when composing, and pixels still need the marker.
            if !frame.warped { frame.clip = frame.clip.intersect(&frame.rect); }
            if let Some(pos) = self.nodes.iter().position(|n| n.matches(owner, frame.id, frame.navigation)) {
                let hidden = !self.nodes[pos].shown();
                let spec = &mut self.nodes[pos].spec;
                // A request, policy or owner change needs a fresh navigation.
                // (The name and the source lists came with the navigation.)
                if !frame.placement_only || spec.ancestors != frame.ancestors || spec.scripts_disabled != frame.scripts_disabled
                    || spec.origin_sandboxed != frame.origin_sandboxed || spec.sandbox_flags != frame.sandbox_flags
                    || spec.forms_disabled != frame.forms_disabled || spec.popups_disabled != frame.popups_disabled || spec.apps_disabled != frame.apps_disabled || spec.top_disabled != frame.top_disabled || spec.top_unasked != frame.top_unasked || spec.request.url != frame.request.url
                    || spec.request.method != frame.request.method {
                    self.stop(app, idx, pos);
                    continue;
                }
                self.nodes[pos].delegation = delegation;
                let spec = &mut self.nodes[pos].spec;
                spec.rect = frame.rect;
                spec.clip = frame.clip;
                spec.anchor = frame.anchor;
                spec.interactive = frame.interactive;
                spec.warped = frame.warped;
                spec.fullscreen = frame.fullscreen;
                let dark = (spec.dark != frame.dark).then_some(frame.dark);
                spec.dark = frame.dark;
                if let (Some(dark), Some(doc)) = (dark, self.nodes[pos].document.as_ref()) {
                    doc.handle.send(ToContent::Theme(dark));
                }
                self.resize(app, idx, pos, hidden);
                if pos < self.nodes.len() { self.sync_fullscreen(app, idx, pos); }
                continue;
            }

            // A previously detached frame has no outstanding navigation.
            // A layout update cannot recreate it or resubmit its form.
            if frame.placement_only { continue; }
            let chain_ok = embedding::valid_chain(&frame.ancestors, &url, &inherited);
            let request = frame.ancestors.first()
                .filter(|_| chain_ok && (frame.origin_sandboxed || sites::key_for_url(&frame.request.url) != sites::key_for_url(&url)))
                .and_then(|origin| embedding::navigation(&frame.request, origin, frame.origin_sandboxed));
            let bytes = |policy: &[String]| policy.iter().map(String::len).sum::<usize>();
            let policies = self.nodes.iter().map(|n| bytes(&n.spec.frame_policy)).sum::<usize>() + bytes(&frame.frame_policy);
            if policies > embedding::MAX_PAGE_POLICIES {
                let line = format!("Frame of {} not loaded: the frames of the page have too much in their Content Security Policies", frame.request.url.origin());
                app.tabs[idx].console.push("warn", line);
            }
            if self.nodes.len() >= embedding::MAX_FRAMES || policies > embedding::MAX_PAGE_POLICIES || request.is_none() {
                if let Some(handle) = self.handle(app, idx, owner) {
                    handle.send(ToContent::RemoteLoaded { id: frame.id, navigation: frame.navigation, document: 0 });
                }
                continue;
            }
            // One copy of any POST lives only in the pending navigation.
            Arc::make_mut(&mut frame.request).body = None;
            frame.placement_only = true;
            if let Some(name) = self.names.next(owner, frame.id, &frame.name) { frame.name = name; }
            // Kept for a reload of the frame, so all of the page's count.
            let names: usize = self.nodes.iter().map(|n| n.spec.name.len()).sum();
            if names + frame.name.len() > embedding::MAX_PAGE_NAMES {
                frame.name = String::new();
                let line = format!("Frame of {} starts without its name: the frames of the page have too much in their names", frame.request.url.origin());
                app.tabs[idx].console.push("warn", line);
            }
            let pos = self.nodes.len();
            self.nodes.push(Node { owner, spec: frame, delegation, fullscreen: Default::default(), fullscreen_deadline: None, document: None, load: FrameLoad::new(Instant::now()), stopped: None, far: false, distant: false, distance: 0.0, evicted: None, held: Vec::new(), restoring: false, waiting: None });
            self.launch(app, idx, pos, request.unwrap(), 0);
        }
    }

    /// The browser supplies both endpoints. No renderer-supplied origin is
    /// accepted as the sender's identity on either side of postMessage.
    /// Keyed proof that this browser issued `target`'s epoch to `owner`.
    fn proof(&self, owner: Route, target: Route) -> u64 {
        use std::hash::BuildHasher;
        self.key.hash_one((1u8, owner.tab, owner.epoch, target.tab, target.epoch))
    }

    /// Per-receiver mask of the epochs it is handed.
    fn mask(&self, owner: Route) -> u64 {
        use std::hash::BuildHasher;
        self.key.hash_one((2u8, owner.tab, owner.epoch))
    }

    fn links(&self) -> Vec<route::Link<'_>> {
        self.nodes.iter().map(|n| route::Link {
            owner: n.owner, route: n.route(), id: n.spec.id, navigation: n.spec.navigation,
            ancestors: &n.spec.ancestors,
            // The browser fixes this at launch. An opaque document never
            // speaks for its URL, even when it came from the owner's site.
            origin: n.document.as_ref().and_then(|d| d.url.as_ref()).map(|u| {
                if n.spec.origin_sandboxed { "null".to_owned() } else { u.origin() }
            }),
        }).collect()
    }

    /// The view carries only the names the common owner gave the frames
    /// and handles scoped to the two document epochs. Seed the new worker
    /// before running its first script. Other workers learn about it only
    /// after commit. Rebuild views only on a document change, never on a
    /// placement or paint update.
    fn sibling_views(&mut self, starting: Option<(Route, String)>) {
        if self.nodes.len() < 2 && self.peers.is_empty() { return; }
        let mut views = std::mem::take(&mut self.peers);
        let mut links = self.links();
        if let Some((receiver, origin)) = &starting {
            if let Some(item) = links.iter_mut().find(|l| l.route == Some(*receiver)) {
                item.origin = Some(origin.clone());
            }
        }
        for (i, link) in links.iter().enumerate() {
            let Some(receiver) = link.route else { continue };
            if starting.as_ref().is_some_and(|(r, _)| *r != receiver) { continue; }
            let Some(origin) = link.origin.as_ref() else { continue };
            if self.nodes[i].spec.origin_sandboxed { continue; }
            let Some(document) = &self.nodes[i].document else { continue };
            let mut members = Vec::new();
            for (j, other) in links.iter().enumerate() {
                if let Some(route) = other.route {
                    if route::peers(&links, i, j) { members.push((j, route)); }
                }
            }
            if members.len() < 2 || members.iter().all(|(j, _)| self.nodes[*j].spec.name.is_empty()) {
                if views.remove(&receiver.epoch).is_none() { continue; }
                members.clear();
            } else {
                let routes = members.iter().map(|(_, r)| *r).collect::<Vec<_>>();
                if views.get(&receiver.epoch) == Some(&routes) { continue; }
                views.insert(receiver.epoch, routes);
            }
            let peers = members.iter().filter_map(|&(j, r)| {
                let token = if r == receiver { 0 } else { self.proof(receiver, r) };
                if r != receiver && token == 0 { return None; }
                let name = Some(&self.nodes[j].spec.name).filter(|n| n.len() <= embedding::MAX_SIBLING_NAME).cloned().unwrap_or_default();
                Some(rabbithole_engine::RemoteSibling { token, name })
            }).collect();
            document.handle.send(ToContent::RemoteSiblings { origin: origin.clone(), peers });
        }
        self.peers = views;
    }

    fn within_budget(&self, sender: Route) -> bool {
        let now = Instant::now();
        let mut buckets = self.budgets.borrow_mut();
        if buckets.len() > 4 * embedding::MAX_FRAMES && !buckets.contains_key(&sender.epoch) {
            buckets.retain(|_, (_, at)| now.saturating_duration_since(*at) < Duration::from_secs(10));
        }
        let (bucket, at) = buckets.entry(sender.epoch).or_insert_with(|| (route::Bucket::new(now), now));
        *at = now;
        bucket.take(now)
    }

    fn message(&mut self, app: &App, idx: usize, sender: Route, mut message: RemoteMessage) {
        let upwards = message.id == 0 && message.navigation == 0;
        // Cheap rejections first: an unknown sender costs no tree walk.
        let known = if upwards { self.nodes.iter().any(|n| n.route() == Some(sender)) }
            else { self.nodes.iter().any(|n| n.owner == sender) };
        if !known || !self.within_budget(sender) { return; }
        // A frame that exchanged messages has state a reload would lose.
        let exchanged = if upwards { self.nodes.iter().find(|n| n.route() == Some(sender)) }
            else { self.nodes.iter().find(|n| n.matches(sender, message.id, message.navigation)) };
        if let Some(child) = exchanged.and_then(|n| n.document.as_ref()) { child.touched.set(true); }
        let links = self.links();
        let plan = if message.sibling != 0 {
            if !upwards || message.hop != 0 || message.desc != 0 || message.proof != 0 || message.frame != 0 { return; }
            let Some((plan, reply)) = route::sibling(&links, sender, message.sibling, &|a, b| self.proof(a, b)) else { return };
            if !self.peers.get(&sender.epoch).is_some_and(|peers| peers.contains(&plan.dest))
                || !self.peers.get(&plan.dest.epoch).is_some_and(|peers| peers.contains(&sender)) { return; }
            if let Some(doc) = self.position(plan.dest).and_then(|i| self.nodes[i].document.as_ref()) { doc.touched.set(true); }
            message.sibling = reply;
            Some(plan)
        } else if upwards {
            route::upwards(&links, sender, message.hop, &|owner, target| self.proof(owner, target), &|owner| self.mask(owner))
        } else {
            route::downwards(&links, sender, message.id, message.navigation, message.desc, message.proof, message.hop,
                &|owner, target| self.proof(owner, target), &|owner| self.mask(owner))
        };
        let Some(plan) = plan else { return };
        // A nonzero local frame id addresses a same-origin document in
        // the embedded renderer. An isolated frame has no such document.
        if message.frame != 0 && (plan.from == "null" || plan.to == "null") { return; }
        if !embedding::message_allowed(&message.target_origin, &plan.from, &plan.to) { return; }
        if self.ports.relay(sender, &plan, &mut message).is_none() { return; }
        let Some(target) = self.handle(app, idx, plan.dest) else { return };
        let message = RemoteMessage {
            id: plan.id, navigation: plan.navigation, hop: plan.hop, desc: plan.desc, proof: plan.proof, ..message
        };
        target.send(ToContent::RemoteMessage { message, origin: plan.from });
    }

    fn navigate(&mut self, app: &mut App, idx: usize, pos: usize, request: Request) {
        let node = &self.nodes[pos];
        let Some(child) = &node.document else { return };
        let redirected = request.navigation_redirect.is_some();
        if redirected && child.url.is_some() { return; }
        let Some(handoffs) = sites::handoffs(child.handoffs, redirected) else {
            self.stop(app, idx, pos);
            return;
        };
        let initiator = match &child.url {
            Some(url) => url.origin(),
            None if redirected => node.spec.ancestors[0].clone(),
            None => return,
        };
        let Some(mut next) = embedding::navigation(&request, &initiator, node.spec.origin_sandboxed) else {
            if redirected { self.stop(app, idx, pos); }
            return;
        };
        if !self.nodes[pos].load.navigate(redirected, Instant::now()) {
            self.stop(app, idx, pos);
            return;
        }
        if redirected {
            // Redirect metadata may only make this less privileged.
            next.navigation_redirect = Some(rabbithole_engine::net::NavigationRedirectContext::from_parts("cross-site", false));
        }
        let node = &self.nodes[pos];
        if let Some(name) = self.names.now(node.owner, node.spec.id).cloned() {
            self.nodes[pos].spec.name = name;
        }
        // Every real navigation gets a fresh epoch, even within the same
        // site. Delayed input and queued replies cannot cross it.
        self.launch(app, idx, pos, next, handoffs);
    }

    /// How far (CSS px) a root-owned frame is from the viewport; 0 when it
    /// follows the viewport or lives inside another frame.
    fn distance(node: &Node, scroll: (f32, f32), viewport: (f32, f32)) -> f32 {
        if node.owner.tab & CHILD != 0 || node.spec.anchor != rabbithole_engine::RemoteAnchor::Document {
            return 0.0;
        }
        let r = node.spec.rect;
        let gap = |start: f32, len: f32, view: f32| {
            let (a, b) = (start, start + len);
            if b < 0.0 { -b } else if a > view { a - view } else { 0.0 }
        };
        gap(r.x - scroll.0, r.w, viewport.0).max(gap(r.y - scroll.1, r.h, viewport.1))
    }

    /// The frame of the page with the text field that has the keyboard, in it
    /// or in a frame of its own.
    fn typed_in(&self) -> Option<usize> {
        let mut route = self.input.typed_in()?;
        self.nodes[self.position(route)?].document.as_ref()?.text_field.as_ref()?;
        loop {
            let pos = self.position(route)?;
            if self.nodes[pos].owner.tab & CHILD == 0 { return Some(pos); }
            route = self.nodes[pos].owner;
        }
    }

    /// A frame more than a third of a screen from the viewport is far (it
    /// stops being drawn and is throttled); it is near again within a
    /// quarter, so there is no flicker at the border. Evictable and
    /// restorable distances use one and a half and one screen heights.
    pub(super) fn balance(&mut self, app: &mut App, idx: usize) {
        let view = root_view(app, idx).viewport;
        let (vw, vh) = (view.width.max(1.0), view.height.max(1.0));
        let scroll = app.tabs[idx].scroll;
        let active = idx == app.active && !app.in_background;
        let mut restore = Vec::new();
        let typed = self.typed_in();
        for pos in 0..self.nodes.len() {
            let node = &mut self.nodes[pos];
            let d = Self::distance(node, scroll, (vw, vh));
            node.distance = d;
            // (The keyboard of a phone makes the window short: what is typed in stays.)
            let far = next_far(node.far, d, vh) && typed != Some(pos);
            node.distant = next_distant(node.distant, d, vh);
            if far != node.far {
                node.far = far;
                self.display.invalidate();
                if let Some(doc) = node.document.as_mut() {
                    doc.handle.send(ToContent::SetActive(active && !far && !node.spec.clip.is_empty()));
                    doc.handle.send(ToContent::Throttle(far || !active));
                    if far {
                        doc.frame = None;
                        self.input.revoke(Route::of(&doc.handle));
                        self.input.exit.revoke(Route::of(&doc.handle));
                    }
                }
            }
            if active && !node.distant && node.document.is_none() && node.evicted.is_some() { restore.push(pos); }
        }
        self.enforce_budget(app, idx, None, 0);
        for pos in restore { self.restore(app, idx, pos); }
    }

    /// Frames that may be released now: root-owned, committed, started over
    /// five seconds ago and with no frames of their own. `Give` says what else.
    /// Position, distance, request.
    fn release_candidates(&self, skip: Option<usize>, give: Give) -> Vec<(usize, f32, Request)> {
        let now = Instant::now();
        let mut found = Vec::new();
        for (pos, node) in self.nodes.iter().enumerate() {
            if Some(pos) == skip || node.waiting.is_some() || !(node.distant || give != Give::Distant) || node.owner.tab & CHILD != 0 { continue; }
            let Some(doc) = node.document.as_ref() else { continue };
            if doc.state.audible || doc.state.typed && give < Give::Typed || now.duration_since(doc.started) < MIN_FRAME_AGE { continue; }
            // It is loading (a form it sent, perhaps) or fills the window.
            if give >= Give::Touched && (node.load.deadline.is_some() || node.fullscreen != Fullscreen::None) { continue; }
            if self.nodes.iter().any(|n| n.owner == Route::of(&doc.handle)) { continue; }
            let Some(request) = doc.retry.clone().filter(|_| doc.url.is_some()) else { continue };
            let moved = doc.url.as_ref().is_none_or(|u| doc.first_url.as_ref().is_none_or(|f| f.to_string() != u.to_string()));
            let (touched, scroll, focused) = if give >= Give::Touched { (false, (0.0, 0.0), false) }
                else { (doc.touched.get(), doc.scroll, doc.state.focused || doc.state.editing) };
            if give != Give::Unsaved && reload_loses_state(touched, scroll, focused, doc.state.media, moved, token_like(&request.url)) { continue; }
            found.push((pos, node.distance, request));
        }
        found
    }

    fn release_frame(&mut self, app: &App, idx: usize, pos: usize, request: Request, reason: &str) {
        #[cfg(target_os = "android")]
        log::info!("isolation embedded evicted id={} reason={reason}", self.nodes[pos].spec.id);
        #[cfg(not(target_os = "android"))]
        let _ = reason;
        // Frames of their own were ruled out, so no other index moves.
        self.stop(app, idx, pos);
        self.nodes[pos].evicted = Some(request);
    }

    /// A document of another process holds the user's input or is playing.
    pub(super) fn holds_user_work(&self) -> bool {
        self.nodes.iter().filter_map(|n| n.document.as_ref()).any(|d| d.state.holds_user_work())
    }

    /// Memory pressure: release every candidate.
    fn evict_far(&mut self, app: &App, idx: usize) -> usize {
        let candidates = self.release_candidates(None, Give::Distant);
        let count = candidates.len();
        for (pos, _, request) in candidates { self.release_frame(app, idx, pos, request, "pressure"); }
        count
    }

    /// The tab is behind and a process of its frames is wanted: release the
    /// frames of one, if all of them may go. The others keep what they hold.
    pub(super) fn release_process(&mut self, app: &App, idx: usize, give: Give) -> bool {
        let unit = self.process_to_release(give);
        for (pos, request) in &unit { self.release_frame(app, idx, *pos, request.clone(), "pressure"); }
        !unit.is_empty()
    }

    /// The frames of one site in a page share a process; a sandboxed one has
    /// its own.
    fn process_to_release(&self, give: Give) -> Vec<(usize, Request)> {
        let candidates = self.release_candidates(None, give);
        let shares = |a: usize, b: usize| {
            let site = |i: usize| self.nodes[i].document.as_ref().and_then(|d| d.handle.site());
            a == b || !self.nodes[a].spec.origin_sandboxed && !self.nodes[b].spec.origin_sandboxed && site(a) == site(b)
        };
        let live: Vec<usize> = (0..self.nodes.len()).filter(|&i| self.nodes[i].document.is_some()).collect();
        let whole = candidates.iter().find(|(pos, ..)| live.iter().all(|&i| !shares(*pos, i) || candidates.iter().any(|(c, ..)| *c == i)));
        let Some(&(first, ..)) = whole else { return Vec::new() };
        candidates.into_iter().filter(|(pos, ..)| shares(first, *pos)).map(|(pos, _, request)| (pos, request)).collect()
    }

    /// What tabs behind may lose for a frame of this page. Not what the user
    /// wrote for one more advertisement: only for the first frame, or when the
    /// user presses the refused one.
    fn may_cost(&self) -> Give {
        if self.asked { Give::Unsaved }
        else if self.nodes.iter().all(|n| n.document.is_none()) { Give::Typed }
        else { Give::Touched }
    }

    /// The same for its sandboxed frames alone.
    pub(super) fn release_opaque(&mut self, app: &App, idx: usize) -> usize {
        let mut candidates = self.release_candidates(None, Give::Untouched);
        candidates.retain(|(pos, ..)| self.nodes[*pos].spec.origin_sandboxed);
        let count = candidates.len();
        for (pos, _, request) in candidates { self.release_frame(app, idx, pos, request, "pressure"); }
        count
    }

    /// Keep live frame documents (plus `extra` about to start) within the budget by
    /// releasing the farthest candidates. Nothing happens when no frame qualifies.
    fn enforce_budget(&mut self, app: &App, idx: usize, skip: Option<usize>, extra: usize) {
        let live = self.nodes.iter().enumerate().filter(|(i, n)| Some(*i) != skip && n.document.is_some()).count();
        let excess = (live + extra).saturating_sub(frame_budget(super::memlog::total_ram_kb()));
        if excess == 0 { return; }
        let candidates = self.release_candidates(skip, Give::Distant);
        let chosen = farthest_first(candidates.iter().map(|(pos, d, _)| (*pos, *d)).collect(), excess);
        for pos in chosen {
            if let Some((_, _, request)) = candidates.iter().find(|(p, _, _)| *p == pos) {
                self.release_frame(app, idx, pos, request.clone(), "budget");
            }
        }
    }

    fn restore(&mut self, app: &mut App, idx: usize, pos: usize) {
        let Some(request) = self.nodes[pos].evicted.take() else { return };
        #[cfg(target_os = "android")]
        log::info!("isolation embedded restored owner={} id={}", self.nodes[pos].owner.tab, self.nodes[pos].spec.id);
        self.nodes[pos].restoring = true;
        self.launch(app, idx, pos, request.clone(), 0);
        // A launch that was refused leaves the retry placeholder, not a blank.
        let node = &mut self.nodes[pos];
        if node.document.is_none() && node.waiting.is_none() {
            node.restoring = false;
            node.held.clear();
            if node.stopped.is_none() { node.stopped = Some(Stopped::new(Kind::Unavailable, Some(&request))); }
        }
    }

    /// A message for an evicted frame restores it; a message for a frame that
    /// is being restored waits. Both are delivered, in order, once it has loaded.
    fn deliver(&mut self, app: &mut App, idx: usize, sender: Route, message: RemoteMessage) {
        let upwards = message.id == 0 && message.navigation == 0;
        let target = (!upwards).then(|| self.nodes.iter().position(|n| n.matches(sender, message.id, message.navigation))).flatten();
        let Some(pos) = target.filter(|&pos| must_hold(&self.nodes[pos])) else { return self.message(app, idx, sender, message) };
        if self.nodes[pos].held.len() < MAX_HELD_MESSAGES { self.nodes[pos].held.push(message); }
        if self.nodes[pos].evicted.is_some() { self.restore(app, idx, pos); }
    }

    fn event(&mut self, app: &mut App, idx: usize, sender: Route, msg: FromContent) {
        let Some(pos) = self.position(sender) else { return };
        if self.nodes[pos].waiting.is_some() { return; }
        let origin_sandboxed = self.nodes[pos].spec.origin_sandboxed;
        let Some(doc) = self.nodes[pos].document.as_mut() else { return };
        if !doc.handle.accept_load(&msg) { return; }
        let active = idx == app.active && !app.in_background;
        match msg {
            FromContent::RemoteFrames(snapshot) => self.snapshot(app, idx, sender, snapshot),
            FromContent::RemoteMessage(message) => self.message(app, idx, sender, message),
            FromContent::Committed { url, opaque, .. } => {
                if opaque != origin_sandboxed || doc.url.is_some() || !embedding::clean_url(&url)
                    || doc.handle.site() != Some(sites::key_for_url(&url).as_str()) {
                    self.stop(app, idx, pos);
                    return;
                }
                doc.first_url = Some(url.clone());
                doc.url = Some(url);
                doc.handoffs = 0;
                self.sibling_views(None);
                #[cfg(target_os = "android")]
                log::info!("isolation embedded committed tab={} epoch={}", sender.tab, sender.epoch);
            }
            FromContent::Loading { phase: None, .. } => {
                if doc.url.is_some() {
                    self.complete(app, idx, pos);
                    self.nodes[pos].restoring = false;
                    let held = std::mem::take(&mut self.nodes[pos].held);
                    let owner = self.nodes[pos].owner;
                    for message in held { self.message(app, idx, owner, message); }
                } else {
                    #[cfg(target_os = "android")]
                    log::info!("isolation embedded load failed tab={} epoch={}", sender.tab, sender.epoch);
                    match load_failure(false) {
                        Some(kind) => self.fail(app, idx, pos, kind, None),
                        None => self.stop(app, idx, pos),
                    }
                    self.retry_one_blocked(app, idx);
                }
            }
            FromContent::Frame(frame) if doc.url.is_some() => {
                #[cfg(target_os = "android")]
                if doc.frame.is_none() {
                    log::info!("isolation embedded frame tab={} epoch={}", sender.tab, sender.epoch);
                }
                self.display.frame_changed(sender);
                doc.frame = Some(frame);
                // A frame clipped away entirely is inactive and shows nothing:
                // its updates need no redraw.
                if active && !self.nodes[pos].spec.clip.is_empty() { app.request_redraw(); }
                return;
            }
            FromContent::VideoReady | FromContent::RasterReleased | FromContent::RasterQuiet => {}
            FromContent::TextField(field) => {
                doc.text_field = field;
                return;
            }
            FromContent::State(state) => {
                doc.state = state;
                self.sync_fullscreen(app, idx, pos);
            }
            FromContent::TouchAck { seq, prevented, touch_action, listening } => {
                // Only the document that took the finger can answer for it.
                #[cfg(target_os = "android")]
                if active && self.accepts_touch_ack(Some(sender)) {
                    app.touch_ack(seq, prevented, touch_action, listening);
                }
                #[cfg(not(target_os = "android"))]
                if active && self.accepts_touch_ack(Some(sender)) {
                    app.touch_answers.push((seq, prevented, touch_action));
                }
                #[cfg(not(target_os = "android"))]
                let _ = listening;
                return;
            }
            FromContent::SelectDropdown { node, options, rect } if active => {
                self.open_select(app, sender, node, options, rect);
            }
            FromContent::ContextMenu { field: Some(menu), .. } if active => {
                if let Some(frame) = self.take_field_menu(sender) { app.open_field_menu(menu, Some(frame)); }
            }
            FromContent::Clipboard(text) if active => {
                if self.take_copy(sender) { app.clipboard_set(&text); }
            }
            FromContent::UrlChanged { url, .. } | FromContent::HistoryTraversed { url, .. } => {
                if sites::same_document_url(doc.url.as_ref(), &url) { doc.url = Some(url); }
                return;
            }
            FromContent::ScrollTo { x, y } => { doc.scroll_to(x, y); }
            FromContent::ScrollBy { dx, dy, .. } if active => self.scroll_by(app, pos, dx, dy),
            FromContent::FrameName(name) => {
                let node = &self.nodes[pos];
                self.names.changed(&node.spec, node.owner, name);
                return;
            }
            FromContent::Navigate { request, .. } => self.navigate(app, idx, pos, request),
            // The host has rebuilt it from this frame's document and matched
            // it with the user's input.
            FromContent::NavigateTop(request) => {
                let spec = &self.nodes[pos].spec;
                if spec.top_disabled || !(request.user_activation || spec.top_unasked) || !request.url.is_http()
                    || !crate::gui::client_may_open(request.client(), &request.url) { return; }
                // As the page's own link, by the same way and with its checks.
                let Some(epoch) = app.tabs[idx].content.as_ref().map(|page| page.epoch) else { return };
                (app.sink)(app.tabs[idx].id, epoch, FromContent::Navigate { request, push_history: true });
                return;
            }
            FromContent::OpenTab(mut request) if crate::gui::app_links::taken(&request.url) => {
                let spec = &self.nodes[pos].spec;
                // (What it may not open itself is not opened instead of the program.)
                if spec.popups_disabled { request.redirect = rabbithole_engine::net::RedirectMode::Error; }
                if !spec.apps_disabled { app.app_link(idx, request, crate::gui::app_links::By::Frame); }
            }
            FromContent::OpenTab(request) => {
                if self.nodes[pos].spec.popups_disabled || !crate::gui::client_may_open(request.client(), &request.url) {
                    return;
                }
                app.open_page_tab(idx, request);
            }
            FromContent::PopupBlocked(Some(mut request)) => {
                // (A sandbox that allows no popups refuses them in silence.)
                let spec = &self.nodes[pos].spec;
                let link = crate::gui::app_links::taken(&request.url);
                if link && spec.popups_disabled { request.redirect = rabbithole_engine::net::RedirectMode::Error; }
                if !(if link { spec.apps_disabled } else { spec.popups_disabled }) {
                    let mut blocked = crate::gui::popup::Blocked::default();
                    blocked.add(1, Some(request));
                    app.popup_blocked(idx, blocked);
                }
            }
            FromContent::Crashed(_) => {
                #[cfg(target_os = "android")]
                log::info!("isolation embedded stopped tab={} epoch={}", sender.tab, sender.epoch);
                match load_failure(doc.url.is_some()) {
                    Some(kind) => self.fail(app, idx, pos, kind, None),
                    None => self.stop(app, idx, pos),
                }
                self.retry_one_blocked(app, idx);
            }
            // No access to top-level actions, the clipboard unasked, dialogs, downloads,
            // history, chrome, external intents or orientation control.
            _ => return,
        }
        if active { app.request_redraw(); }
    }

    pub(super) fn drop_rasters(&mut self) {
        self.cancel_fullscreen_exit();
        self.display = view::Display::default();
        for doc in self.nodes.iter_mut().filter_map(|n| n.document.as_mut()) {
            doc.frame = None;
        }
    }

    /// A profile change can retire embedded workers while their owner is
    /// still loading. Complete its outstanding loads once and revoke input
    /// without redirecting queued keys or pointer releases to the root.
    fn retire(&mut self, app: &App, idx: usize) {
        self.cancel_fullscreen_exit();
        for pos in 0..self.nodes.len() {
            self.leave_fullscreen(app, idx, pos);
            if self.nodes[pos].owner.tab & CHILD == 0 { self.complete(app, idx, pos); }
            if let Some(route) = self.nodes[pos].route() { self.input.revoke(route); }
        }
        self.display = view::Display::default();
        self.nodes.clear();
        self.departures = Departures::default();
        self.resources.clear();
        self.partition = 0;
        // Keep the root revision. A late snapshot must not replay a POST.
    }

    fn includes_host(&self, top: Option<&Url>, host: &str) -> bool {
        let domain = rabbithole_engine::net::site_of(host);
        top.is_some_and(|url| rabbithole_engine::net::site_of(&url.host) == domain)
            || self.resources.keys().any(|key| key.split_once("://").is_some_and(|(_, site)| site == domain))
    }
}

impl App {
    /// Release a stalled child's load delay even if its process never
    /// replies. Stopping an ancestor can remove several expired nodes.
    pub(super) fn check_embedded_loads(&mut self) -> Option<Instant> {
        self.balance_embedded();
        let now = Instant::now();
        let expired = |n: &Node| n.load.deadline.is_some_and(|end| end <= now);
        for idx in 0..self.tabs.len() {
            if !self.tabs[idx].embeds.nodes.iter().any(expired) { continue; }
            self.with_embeds(idx, |tree, app| {
                while let Some(pos) = tree.nodes.iter().position(expired) {
                    tree.stop(app, idx, pos);
                }
            });
            if idx == self.active { self.request_redraw(); }
        }
        for idx in 0..self.tabs.len() {
            if !self.tabs[idx].embeds.nodes.iter().any(|n| n.waiting.is_some()) { continue; }
            let mut refused = false;
            self.with_embeds(idx, |tree, app| refused = tree.start_waiting(app, idx, now));
            if refused && idx == self.active { self.request_redraw(); }
        }
        let blocked = !self.in_background && self.retry_blocked_frame();
        for idx in 0..self.tabs.len() {
            if !self.tabs[idx].embeds.nodes.iter().any(|n| n.fullscreen_deadline.is_some_and(|end| end <= now)) { continue; }
            self.with_embeds(idx, |tree, app| tree.expire_fullscreen(app, idx, now));
        }
        self.tabs.iter().flat_map(|tab| &tab.embeds.nodes)
            .flat_map(|n| [n.load.deadline, n.fullscreen_deadline, n.waiting.as_ref().map(|_| now + PLACE_LOOK)]).flatten()
            .chain(self.tabs.iter().filter_map(|tab| tab.embeds.exit_deadline(now)))
            .chain(blocked.then_some(now + BLOCKED_LOOK)).min()
    }

    /// Take the tree out while handling the event so starting or closing
    /// workers cannot alias a borrow of the owning tab.
    pub(super) fn with_embeds(&mut self, idx: usize, f: impl FnOnce(&mut Tree, &mut App)) {
        let mut tree = std::mem::take(&mut self.tabs[idx].embeds);
        f(&mut tree, self);
        tree.update_focus(&mut self.tabs[idx].state);
        self.tabs[idx].embeds = tree;
        if idx == self.active {
            if let Some((dx, dy)) = self.tabs[idx].embeds.take_root_scroll() {
                // During an Android drag or fling the rest of the gesture
                // latches to the page, as for an inner scroll container.
                #[cfg(target_os = "android")]
                if self.chain_touch_scroll(dx, dy) { return; }
                self.scroll_by(dx, dy);
            }
        }
    }

    pub(super) fn clear_embedded_storage(&mut self, host: Option<&str>) {
        for idx in 0..self.tabs.len() {
            let tab = &self.tabs[idx];
            if tab.embeds.resources.is_empty() { continue; }
            if let Some(host) = host {
                if !tab.embeds.includes_host(tab.current_url.as_ref(), host) {
                    // A subresource of a different embedded site may have
                    // set cookies for this host in its temporary jar.
                    for bucket in tab.embeds.resources.values() {
                        if let Some(jar) = &bucket.cookies {
                            jar.lock().unwrap_or_else(|e| e.into_inner()).clear_host(host);
                        }
                    }
                    continue;
                }
            }
            self.with_embeds(idx, |tree, app| tree.retire(app, idx));
        }
    }

    pub(super) fn refresh_embedded_cookies(&mut self) {
        let blocked = self.settings.block_third_party_cookies;
        for idx in 0..self.tabs.len() {
            if self.tabs[idx].embeds.resources.values().any(|r| r.cookies.is_some() == blocked) {
                self.with_embeds(idx, |tree, app| tree.retire(app, idx));
            }
        }
    }

    pub(super) fn on_embedded(&mut self, tab: u64, epoch: u64, msg: FromContent) {
        let sender = Route { tab, epoch };
        let Some(idx) = self.tabs.iter().position(|t| t.embeds.position(sender).is_some()) else { return };
        self.with_embeds(idx, |tree, app| tree.event(app, idx, sender, msg));
    }

    pub(super) fn on_remote_frames(&mut self, idx: usize, tab: u64, epoch: u64, snapshot: Snapshot) {
        self.with_embeds(idx, |tree, app| tree.snapshot(app, idx, Route { tab, epoch }, snapshot));
        if idx == self.active { self.request_redraw(); }
    }

    pub(super) fn on_remote_message(&mut self, idx: usize, tab: u64, epoch: u64, message: RemoteMessage) {
        self.with_embeds(idx, |tree, app| tree.deliver(app, idx, Route { tab, epoch }, message));
    }

    /// Under memory pressure: release frames far from the viewport that the
    /// user never touched. They come back, reloaded, when the viewport nears.
    pub(super) fn evict_far_frames(&mut self) {
        for idx in 0..self.tabs.len() {
            if !self.tabs[idx].embeds.nodes.iter().any(|n| n.distant && n.document.is_some()) { continue; }
            self.with_embeds(idx, |tree, app| { tree.evict_far(app, idx); });
        }
    }

    /// Follow the active tab's scroll: far frames stop being shown and are
    /// throttled in their renderers; frames evicted earlier return when near.
    pub(super) fn balance_embedded(&mut self) {
        let idx = self.active;
        if idx >= self.tabs.len() || self.tabs[idx].embeds.nodes.is_empty() { return; }
        self.with_embeds(idx, |tree, app| tree.balance(app, idx));
    }
}

pub(super) fn child_id(tab: u64) -> bool { tab & CHILD != 0 }

#[cfg(test)]
impl Tree {
    /// As if the user had pressed its frames, written in them or let them sound.
    pub(in crate::gui) fn used_for_test(&mut self, typed: bool, audible: bool) {
        for doc in self.nodes.iter_mut().filter_map(|n| n.document.as_mut()) {
            doc.touched.set(true);
            (doc.state.typed, doc.state.audible) = (typed, audible);
        }
    }

    /// A tree holding one loaded frame document (tests of what the tree sends its frames).
    pub(in crate::gui) fn with_frame_for_test(handle: ContentHandle) -> Tree {
        use rabbithole_engine::{gfx::Rect, RemoteAnchor};
        let url = Url::parse_absolute("https://child.test/").unwrap();
        let rect = Rect::new(0.0, 0.0, 300.0, 200.0);
        let spec = RemoteFrame {
            name: String::new(),
            id: 1, navigation: 1, request: Arc::new(Request::get(url.clone())), placement_only: false, anchor: RemoteAnchor::Document,
            rect, clip: rect, interactive: true, warped: false, ancestors: Vec::new(), frame_policy: Vec::new(), scripts_disabled: false,
            margins: Default::default(), forms_disabled: false, origin_sandboxed: false, sandbox_flags: 0, popups_disabled: false, apps_disabled: false, top_disabled: false, top_unasked: false, containers: Vec::new(), fullscreen: false, dark: false,
        };
        let document = Document {
            handle, owner_scale: 1.0, url: Some(url.clone()), view: ViewSize::new(300, 200, 1.0), scroll: (0.0, 0.0), sharpened: None, frame: None,
            state: PageState::default(), text_field: None, revision: 0, handoffs: 0, retry: None, touched: std::cell::Cell::new(false),
            first_url: Some(url), started: Instant::now(),
        };
        let owner = Route { tab: 1, epoch: 2 };
        let node = Node { owner, spec, delegation: Delegation::default(), fullscreen: Default::default(), fullscreen_deadline: None, document: Some(document), load: FrameLoad::new(Instant::now()), stopped: None, far: false, distant: false, distance: 0.0, evicted: None, held: Vec::new(), restoring: false, waiting: None };
        Tree { nodes: vec![node], ..Tree::default() }
    }
}

/// Live frame documents one page may keep: RAM in GB plus one, from 3 to 8.
fn frame_budget(ram_kb: Option<u64>) -> usize {
    let gb = ram_kb.map_or(4, |kb| (kb as f64 / 1_048_576.0).round() as usize);
    (gb + 1).clamp(3, 8)
}

/// The `n` positions with the largest distance.
fn farthest_first(mut candidates: Vec<(usize, f32)>, n: usize) -> Vec<usize> {
    candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
    candidates.into_iter().take(n).map(|(pos, _)| pos).collect()
}

/// Far from the viewport: over a third of a screen away; near again within a quarter.
fn next_far(was: bool, distance: f32, viewport_height: f32) -> bool {
    if was { distance > viewport_height * 0.25 } else { distance > viewport_height * 0.35 }
}

/// Distant (evictable): over a screen and a half away; back within a screen.
fn next_distant(was: bool, distance: f32, viewport_height: f32) -> bool {
    if was { distance > viewport_height } else { distance > viewport_height * 1.5 }
}

/// Which frames give their places, each step with those of the one before.
/// None of them is one that sounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Give {
    /// Over a screen and a half from the viewport, with no state a reload
    /// would lose (input, own scroll, focus, media, messages exchanged with the
    /// owner, a URL the page changed, a one-time token).
    Distant,
    /// Of a tab behind, distant or not.
    Untouched,
    /// The user pressed or scrolled them, or they and their page talked.
    Touched,
    /// Also what the user wrote in them is lost.
    Typed,
    /// Any but those: a page the frame went on to, a payment half done, a
    /// call without sound. They start again from their first address.
    Unsaved,
}

/// A reload would lose something the user or the page did.
fn reload_loses_state(touched: bool, scroll: (f32, f32), editing_or_focus: bool, media: bool, moved: bool, token: bool) -> bool {
    touched || scroll != (0.0, 0.0) || editing_or_focus || media || moved || token
}

/// Messages for this frame wait: it is evicted, restoring, or has not committed a document yet.
fn must_hold(node: &Node) -> bool {
    node.evicted.is_some() || node.restoring || node.waiting.is_some() || node.document.as_ref().is_some_and(|d| d.url.is_none())
}

/// A URL that is probably good once: a parameter named like a token,
/// signature, session or key (whole names, so `zipcode` does not count).
fn token_like(url: &Url) -> bool {
    let url = url.to_string();
    let Some((_, query)) = url.split_once('?') else { return false };
    let query = query.split('#').next().unwrap_or("");
    query.split('&').any(|pair| {
        let name = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
        ["token", "access_token", "id_token", "sig", "signature", "session", "sessionid", "auth", "nonce", "key", "apikey", "api_key", "code", "secret", "jwt"]
            .contains(&name.as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_of_another_site_has_no_store_of_the_pages() {
        let mut app = crate::gui::snapshots::headless_app("frame-stores");
        let idx = crate::gui::snapshots::tab(&mut app, "A", "https://a.test/");
        let embedding = Embedding {
            name: String::new(), partition: 9, ancestors: vec!["https://a.test".into()], origin_sandboxed: false, sandbox_flags: 0, scripts_disabled: false, margins: Default::default(), forms_disabled: false,
            popups_disabled: false, frame_policy: Vec::new(), delegation: Default::default(),
        };
        let config = Resources::new(false).config(&app, "https://b.test".into(), embedding, app.view_for(idx));
        let (page, frame) = (&app.engine.loader.fetcher, &config.loader.fetcher);
        assert!(!Arc::ptr_eq(&page.auth, &frame.auth));
        assert!(!Arc::ptr_eq(page.cookies.as_ref().unwrap(), frame.cookies.as_ref().unwrap()));
    }

    #[test]
    fn fullscreen_follows_the_document_up_and_the_owner_down() {
        use Fullscreen::{Asked, Leaving, Shown};
        let none = Fullscreen::None;
        assert_eq!(none.next(false, true), (none, None), "the owner's own");
        assert_eq!(none.next(true, false), (Asked, Some(FullscreenStep::Owner(true))));
        assert_eq!(Asked.next(true, false), (Asked, None), "not painted yet");
        assert_eq!(Asked.next(true, true), (Shown, None));
        assert_eq!(Asked.next(false, false), (none, Some(FullscreenStep::Owner(false))));
        assert_eq!(Shown.next(false, true), (none, Some(FullscreenStep::Owner(false))));
        assert_eq!(Shown.next(true, false), (Leaving, Some(FullscreenStep::ExitDocument)));
        assert_eq!(Leaving.next(true, false), (Leaving, None), "asked once");
        assert_eq!(Leaving.next(false, false), (none, None));
    }

    /// One granted frame, shown fullscreen by the page that owns it.
    struct Covering {
        app: App,
        tree: Tree,
        /// What the browser sends the owner and the framed document.
        owner: Box<dyn Fn() -> Vec<ToContent>>,
        child: Box<dyn Fn() -> Vec<ToContent>>,
        route: Route,
    }

    impl Covering {
        fn new(tag: &str) -> Self {
            let mut app = crate::gui::snapshots::headless_app(tag);
            let (owner, to_owner) = ContentHandle::detached(1, 2, Some(sites::key_for_url(&Url::parse_absolute("https://parent.test/").unwrap())));
            let (child, to_child) = ContentHandle::detached(CHILD | 3, 3, None);
            let route = Route::of(&child);
            let mut tab = crate::gui::tab::Tab::new(1);
            tab.content = Some(owner);
            app.tabs.push(tab);
            app.active = app.tabs.len() - 1;
            let mut tree = Tree::with_frame_for_test(child);
            tree.nodes[0].spec.ancestors = vec!["https://parent.test".into()];
            tree.partition = 1;
            Covering { app, tree, owner: Box::new(to_owner), child: Box::new(to_child), route }
        }

        fn state(&mut self, sender: Route, fullscreen: bool) {
            let state = PageState { fullscreen, ..PageState::default() };
            let idx = self.app.active;
            self.tree.event(&mut self.app, idx, sender, FromContent::State(state));
        }

        /// The document asks and the owner's next layout shows it.
        fn show(&mut self) {
            self.state(self.route, true);
            assert_eq!(self.told_owner(), [true]);
            self.tree.nodes[0].spec.fullscreen = true;
            self.state(self.route, true);
            assert_eq!(self.tree.nodes[0].fullscreen, Fullscreen::Shown);
        }

        /// The fullscreen requests the owner got since the last look.
        fn told_owner(&self) -> Vec<bool> {
            (self.owner)().iter().filter_map(|m| match m { ToContent::RemoteFullscreen { on, .. } => Some(*on), _ => None }).collect()
        }

        fn child_told_to_exit(&self) -> bool {
            (self.child)().iter().any(|m| matches!(m, ToContent::ExitFullscreen))
        }
    }

    #[test]
    fn only_the_frame_the_browser_covers_the_window_for_leaves_the_pixel_budget() {
        use rabbithole_engine::{gfx::Rect, RemoteAnchor};
        let large = ViewSize::new(2048, 1536, 2.0);
        let mut covering = Covering::new("fs-budget");
        for _ in 0..2 {
            let mut node = node_at(Route { tab: 1, epoch: 2 }, Rect::new(0.0, 0.0, 1024.0, 768.0), RemoteAnchor::Document);
            // The owner calls all of its frames fullscreen.
            node.spec.fullscreen = true;
            covering.tree.nodes.push(node);
        }
        covering.tree.nodes[0].document.as_mut().unwrap().view = ViewSize::new(2048, 2560, 1.0);
        let root = ViewSize::new(1200, 800, 2.0);
        let less = covering.tree.view_of(1, root).unwrap();
        assert!(less.scale < 2.0 && pixels(less) <= MAX_TREE_PIXELS - 2048 * 2560, "a report is not the browser's state");
        assert_eq!(less.viewport, large.viewport);
        covering.tree.nodes[1].fullscreen = Fullscreen::Asked;
        covering.tree.nodes[2].fullscreen = Fullscreen::Shown;
        assert_eq!(covering.tree.view_of(1, root), Some(large));
        assert_eq!(covering.tree.view_of(2, root), Some(less), "one frame at a time");
        covering.tree.nodes[0].document.as_mut().unwrap().view = ViewSize::new(2048, 3072, 1.0);
        assert_eq!(covering.tree.view_of(2, root), None, "nothing is left");
    }

    #[test]
    fn what_the_user_typed_in_a_frame_of_another_process_counts_for_the_tab() {
        let _renderers = crate::gui::content::StandInRenderers::new();
        let mut covering = Covering::new("frame-typed");
        assert!(!covering.tree.holds_user_work());
        let (idx, route) = (covering.app.active, covering.route);
        covering.tree.event(&mut covering.app, idx, route, FromContent::State(PageState { typed: true, ..PageState::default() }));
        assert!(covering.tree.holds_user_work());
    }

    #[test]
    fn a_frame_is_not_far_while_its_field_has_the_keyboard() {
        use rabbithole_engine::{gfx::Rect, ime::TextInput};
        let mut covering = Covering::new("frame-keyboard");
        let (idx, route) = (covering.app.active, covering.route);
        covering.tree.nodes[0].spec.rect = Rect::new(0.0, 5000.0, 100.0, 50.0);
        let field = crate::gui::content::FieldText { field: 1, session: 0, n: 0, input: TextInput::default() };
        covering.tree.event(&mut covering.app, idx, route, FromContent::TextField(Some(Box::new(field))));
        covering.tree.input.focus_for_test(route);
        covering.tree.balance(&mut covering.app, idx);
        assert!(!covering.tree.nodes[0].far);
        covering.tree.event(&mut covering.app, idx, route, FromContent::TextField(None));
        covering.tree.balance(&mut covering.app, idx);
        assert!(covering.tree.nodes[0].far);
    }

    #[test]
    fn releasing_distant_frames_preserves_user_work() {
        let (handle, _rx) = ContentHandle::detached(CHILD | 1, 1, None);
        let mut tree = Tree::with_frame_for_test(handle);
        let node = &mut tree.nodes[0];
        node.distant = true;
        let doc = node.document.as_mut().unwrap();
        doc.started = Instant::now() - MIN_FRAME_AGE;
        doc.retry = Some(Request::get(doc.url.clone().unwrap()));
        assert_eq!(tree.release_candidates(None, Give::Distant).len(), 1);
        // On the screen of a tab behind: only when its place is wanted.
        tree.nodes[0].distant = false;
        assert!(tree.release_candidates(None, Give::Distant).is_empty());
        assert_eq!(tree.release_candidates(None, Give::Untouched).len(), 1);
        tree.nodes[0].distant = true;
        for typed in [true, false] {
            tree.nodes[0].document.as_mut().unwrap().state = PageState { typed, audible: !typed, ..PageState::default() };
            assert!(tree.release_candidates(None, Give::Distant).is_empty() && tree.release_candidates(None, Give::Untouched).is_empty());
        }
    }

    #[test]
    fn frames_with_user_state_give_their_places_in_order() {
        let (handle, _rx) = ContentHandle::detached(CHILD | 1, 1, None);
        let mut tree = Tree::with_frame_for_test(handle);
        let node = &mut tree.nodes[0];
        node.load.deadline = None;
        let doc = node.document.as_mut().unwrap();
        doc.started = Instant::now() - MIN_FRAME_AGE;
        doc.retry = Some(Request::get(doc.url.clone().unwrap()));
        let given = |tree: &Tree| [Give::Distant, Give::Untouched, Give::Touched, Give::Typed, Give::Unsaved].map(|g| tree.release_candidates(None, g).len());
        assert_eq!(given(&tree), [0, 1, 1, 1, 1]);
        let doc = tree.nodes[0].document.as_mut().unwrap();
        doc.touched.set(true);
        doc.scroll = (0.0, 40.0);
        assert_eq!(given(&tree), [0, 0, 1, 1, 1]);
        tree.nodes[0].document.as_mut().unwrap().state.typed = true;
        assert_eq!(given(&tree), [0, 0, 0, 1, 1]);
        tree.nodes[0].document.as_mut().unwrap().state.media = true;
        assert_eq!(given(&tree), [0, 0, 0, 0, 1], "a silent call");
        tree.nodes[0].document.as_mut().unwrap().state.media = false;
        tree.nodes[0].load.deadline = Some(Instant::now());
        assert_eq!(given(&tree), [0; 5], "it is sending a form");
        tree.nodes[0].load.deadline = None;
        tree.nodes[0].fullscreen = Fullscreen::Shown;
        assert_eq!(given(&tree), [0; 5]);
        tree.nodes[0].fullscreen = Fullscreen::None;
        tree.nodes[0].document.as_mut().unwrap().state.audible = true;
        assert_eq!(given(&tree), [0; 5]);
    }

    /// Frames of one site share a process: one that has to stay keeps both,
    /// and otherwise both go and those of other processes stay.
    #[test]
    fn frames_give_whole_processes_one_at_a_time() {
        let frame = |n: u64| {
            let (handle, _rx) = ContentHandle::detached(CHILD | n, n, None);
            let mut node = Tree::with_frame_for_test(handle).nodes.remove(0);
            node.load.deadline = None;
            let doc = node.document.as_mut().unwrap();
            doc.started = Instant::now() - MIN_FRAME_AGE;
            doc.retry = Some(Request::get(doc.url.clone().unwrap()));
            doc.state.typed = true;
            node
        };
        let (handle, _rx) = ContentHandle::detached(CHILD | 9, 9, None);
        let mut tree = Tree::with_frame_for_test(handle);
        tree.nodes = vec![frame(1), frame(2), frame(3), frame(4)];
        for sandboxed in [2, 3] { tree.nodes[sandboxed].spec.origin_sandboxed = true; }
        let unit = |tree: &Tree| tree.process_to_release(Give::Typed).into_iter().map(|(pos, _)| pos).collect::<Vec<_>>();
        assert_eq!(unit(&tree), [0, 1]);
        tree.nodes[1].document.as_mut().unwrap().state.audible = true;
        assert_eq!(unit(&tree), [2], "the first alone would leave its process");
        assert_eq!(tree.may_cost(), Give::Touched);
        tree.asked = true;
        assert_eq!(tree.may_cost(), Give::Unsaved);
        tree.asked = false;
        for node in &mut tree.nodes { node.document = None; }
        assert_eq!(tree.may_cost(), Give::Typed);
    }

    /// `window.name` belongs to the frame, not to the document or its site.
    #[test]
    fn the_next_document_of_a_frame_gets_the_name_it_has_now() {
        let _renderers = crate::gui::content::StandInRenderers::new();
        let mut covering = Covering::new("frame-name");
        let idx = covering.app.active;
        covering.tree.nodes[0].spec.name = "x".repeat(20_000);
        let go = |covering: &mut Covering| {
            let request = Request::get(Url::parse_absolute("https://127.0.0.1:1/next").unwrap());
            covering.tree.event(&mut covering.app, idx, covering.route, FromContent::Navigate { request, push_history: true });
        };
        covering.tree.event(&mut covering.app, idx, covering.route, FromContent::FrameName(String::new()));
        go(&mut covering);
        assert_eq!(covering.tree.nodes[0].spec.name, "", "a name the document took away reaches no other site");
        let owner = covering.tree.nodes[0].owner;
        let id = covering.tree.nodes[0].spec.id;
        assert_eq!(covering.tree.names.next(owner, id, &"x".repeat(20_000)).as_deref(), Some(""), "nor when the page moves the frame");
        assert_eq!(covering.tree.names.next(owner, id, "another"), None, "the page gave it a new one");
        assert_eq!(covering.tree.names.now(owner, id), None);
    }

    #[test]
    fn the_names_kept_for_a_page_have_a_limit() {
        let (handle, _rx) = ContentHandle::detached(CHILD | 9, 9, None);
        let mut tree = Tree::with_frame_for_test(handle);
        let (owner, mut spec) = (tree.nodes[0].owner, tree.nodes[0].spec.clone());
        for id in 1..=embedding::MAX_FRAMES as u64 + 5 {
            spec.id = id;
            tree.names.changed(&spec, owner, "x".repeat(1024 * 1024));
        }
        assert_eq!(tree.names.0.len(), embedding::MAX_FRAMES);
        assert!(tree.names.0.iter().map(|n| n.now.len()).sum::<usize>() <= embedding::MAX_PAGE_NAMES);
        tree.detach(owner);
        assert!(tree.names.0.is_empty());
    }

    #[test]
    fn a_new_document_in_the_frame_does_not_inherit_fullscreen() {
        let _renderers = crate::gui::content::StandInRenderers::new();
        let mut covering = Covering::new("fs-navigate");
        covering.show();
        let request = Request::get(Url::parse_absolute("https://127.0.0.1:1/next").unwrap());
        let idx = covering.app.active;
        covering.tree.event(&mut covering.app, idx, covering.route, FromContent::Navigate { request, push_history: true });
        // Before the new document has said anything.
        assert_eq!(covering.told_owner(), [false]);
        let next = covering.tree.nodes[0].route().expect("the new document");
        assert_ne!(next, covering.route);
        // What the old document still had on the way changes nothing.
        covering.state(covering.route, true);
        assert_eq!(covering.told_owner(), Vec::<bool>::new());
        assert!(!covering.tree.nodes[0].document.as_ref().unwrap().state.fullscreen);
    }

    #[test]
    fn removing_hiding_or_crashing_a_fullscreen_frame_gives_the_window_back() {
        let mut covering = Covering::new("fs-crash");
        covering.show();
        let idx = covering.app.active;
        covering.tree.event(&mut covering.app, idx, covering.route, FromContent::Crashed("test".into()));
        assert_eq!(covering.told_owner(), [false]);
        assert_eq!(covering.tree.covering(), None);

        let mut covering = Covering::new("fs-remove");
        covering.show();
        let idx = covering.app.active;
        covering.app.tabs[idx].current_url = Some(Url::parse_absolute("https://parent.test/").unwrap());
        let owner = Route { tab: 1, epoch: 2 };
        covering.tree.snapshot(&mut covering.app, idx, owner, Snapshot { revision: 1, frames: Vec::new(), sender: Default::default() });
        assert!(covering.tree.nodes.is_empty());
        assert_eq!(covering.told_owner(), [false]);

        let mut covering = Covering::new("fs-hide");
        covering.show();
        covering.tree.nodes[0].spec.rect = Default::default();
        covering.state(covering.route, true);
        assert_eq!(covering.told_owner(), [false]);
        assert!(covering.child_told_to_exit());
    }

    #[test]
    fn an_owner_that_never_shows_the_frame_is_given_up_on() {
        let mut covering = Covering::new("fs-timeout");
        covering.state(covering.route, true);
        assert_eq!(covering.told_owner(), [true]);
        let end = covering.tree.nodes[0].fullscreen_deadline.expect("a bounded wait");
        let idx = covering.app.active;
        covering.tree.expire_fullscreen(&covering.app, idx, end - Duration::from_millis(1));
        assert!(!covering.child_told_to_exit());
        covering.tree.expire_fullscreen(&covering.app, idx, end);
        assert_eq!(covering.told_owner(), [false]);
        assert!(covering.child_told_to_exit());
        assert_eq!(covering.tree.covering(), None);
        // The document complies; it may ask again.
        covering.state(covering.route, false);
        covering.state(covering.route, true);
        assert_eq!(covering.told_owner(), [true]);
    }

    #[test]
    fn child_loads_complete_once_per_document_with_one_deadline_across_redirects() {
        let start = Instant::now();
        let mut load = FrameLoad::new(start);
        assert_eq!(load.finish(), Some(0));
        assert_eq!(load.finish(), None);
        assert!(load.navigate(false, start));
        assert!(load.navigate(true, start + Duration::from_secs(1)));
        assert!(!load.navigate(true, start + FRAME_LOAD_TIMEOUT));
        assert_eq!(load.finish(), Some(1));
        assert_eq!(load.deadline, None);
        assert_eq!(load.finish(), None);
    }

    #[test]
    fn only_a_new_navigation_of_the_same_frame_can_reclaim_a_departing_tab() {
        let owner = Route { tab: 1, epoch: 2 };
        let mut slots = Departures::default();
        slots.record(Departure { owner, id: 3, navigation: 4, tab: CHILD | 5 });
        assert_eq!(slots.tab_for(Route { epoch: 6, ..owner }, 3, 7, 8), Some(CHILD | 8));
        assert_eq!(slots.tab_for(owner, 9, 10, 11), Some(CHILD | 11));
        assert_eq!(slots.tab_for(owner, 3, 4, 12), None);
        assert_eq!(slots.tab_for(owner, 3, 2, 13), None);
        assert_eq!(slots.tab_for(owner, 3, 14, 15), Some(CHILD | 5));
        assert_eq!(slots.tab_for(owner, 3, 16, 17), Some(CHILD | 17));
    }

    #[test]
    fn departing_slots_are_bounded_and_forgotten_with_their_owner() {
        let owner = Route { tab: CHILD | 1, epoch: 2 };
        let mut slots = Departures::default();
        for id in 1..=embedding::MAX_FRAMES as u64 + 1 {
            slots.record(Departure { owner, id, navigation: 1, tab: CHILD | id });
        }
        assert_eq!(slots.tab_for(owner, 1, 2, 100), Some(CHILD | 100));
        slots.forget_owner(owner);
        assert_eq!(slots.tab_for(owner, 2, 3, 101), Some(CHILD | 101));
    }

    fn node_at(owner: Route, rect: rabbithole_engine::gfx::Rect, anchor: rabbithole_engine::RemoteAnchor) -> Node {
        let url = Url::parse_absolute("https://child.test/").unwrap();
        let spec = RemoteFrame {
            name: String::new(),
            id: 1, navigation: 1, request: Arc::new(Request::get(url)), placement_only: true, anchor, rect, clip: rect,
            interactive: true, warped: false, ancestors: Vec::new(), frame_policy: Vec::new(), scripts_disabled: false,
            margins: Default::default(), forms_disabled: false, origin_sandboxed: false, sandbox_flags: 0, popups_disabled: false, apps_disabled: false, top_disabled: false, top_unasked: false, containers: Vec::new(), fullscreen: false, dark: false,
        };
        Node { owner, spec, delegation: Default::default(), fullscreen: Default::default(), fullscreen_deadline: None, document: None, load: FrameLoad::new(Instant::now()), stopped: None, far: false, distant: false, distance: 0.0, evicted: None, held: Vec::new(), restoring: false, waiting: None }
    }

    #[test]
    fn only_the_owner_fits_the_phone_and_the_child_keeps_its_density() {
        use rabbithole_engine::{gfx::Rect, RemoteAnchor};
        let root = Route { tab: 1, epoch: 2 };
        let node = node_at(root, Rect::new(0.0, 0.0, 301.25, 117.5), RemoteAnchor::Document);
        let display = ViewSize::new(900, 1600, 2.5).with_screen(900, 1800).with_wide_viewport();
        let child = frame_view(&node.spec, display, MAX_VIEW_PIXELS).unwrap();
        assert_eq!(child.viewport_meta, None);
        assert_eq!(child.device_scale, 2.5);
        assert_eq!(child.screen_css(), Some((360.0, 720.0)));
        assert_eq!(child.scale, display.scale);
        assert_eq!((child.viewport.width, child.viewport.height), (301.25, 117.5));
        let smaller = frame_view(&node.spec, display, pixels(child) / 2).unwrap();
        assert_eq!(smaller.viewport, child.viewport);
        assert_eq!(smaller.device_scale, child.device_scale);
        assert!(smaller.scale < child.scale);
    }

    #[test]
    fn screen_sized_child_on_a_dense_display_keeps_its_css_viewport() {
        use rabbithole_engine::{gfx::Rect, RemoteAnchor};
        let root = Route { tab: 1, epoch: 2 };
        let node = node_at(root, Rect::new(0.0, 0.0, 1440.0, 800.0), RemoteAnchor::Viewport);
        let display = ViewSize::new(2880, 1600, 2.0);
        let view = frame_view(&node.spec, display, MAX_VIEW_PIXELS).expect("a full viewport must remain usable");
        assert!(pixels(view) <= MAX_VIEW_PIXELS);
        assert_eq!((view.viewport.width, view.viewport.height), (1440.0, 800.0));
        assert_eq!(view.device_scale, 2.0);
        assert!(view.scale < view.device_scale);
        assert!(view.width <= 4096 && view.height <= 4096);
        // Nor is one that reaches beyond the window left out.
        assert_eq!(frame_view(&node.spec, ViewSize::new(2400, 1400, 2.0), MAX_VIEW_PIXELS), Some(view));
        let ordinary = ViewSize::new(1440, 800, 1.0);
        assert_eq!(frame_view(&node.spec, ordinary, MAX_VIEW_PIXELS), Some(ordinary));

        for (w, h, scale) in [(2400, 1400, 2.0), (3024, 1764, 2.0), (3840, 2160, 1.0), (5120, 2880, 2.0)] {
            let display = ViewSize::new(w, h, scale);
            let rect = Rect::new(0.0, 0.0, display.viewport.width, display.viewport.height);
            let child = frame_view(&node_at(root, rect, RemoteAnchor::Viewport).spec, display, MAX_VIEW_PIXELS).unwrap();
            assert!(pixels(child) <= MAX_VIEW_PIXELS && child.width <= 4096 && child.height <= 4096);
            assert_eq!(child.viewport, display.viewport);
            assert_eq!(child.device_scale, display.device_scale);
        }
    }

    #[test]
    fn large_views_still_obey_the_surface_and_scale_bounds() {
        use rabbithole_engine::{gfx::Rect, RemoteAnchor};
        let root = Route { tab: 1, epoch: 2 };
        let mut display = ViewSize::new(6144, 2048, 2.0);
        let view = |w, h, v| {
            let frame = node_at(root, Rect::new(0.0, 0.0, w, h), RemoteAnchor::Document);
            frame_view(&frame.spec, v, MAX_VIEW_PIXELS)
        };
        // One surface fits exactly. The next row needs a smaller raster.
        assert_eq!(view(1024.0, 768.0, display), Some(ViewSize::new(2048, 1536, 2.0)));
        assert!(view(1024.0, 768.5, display).unwrap().scale < 2.0);
        let strip = view(3072.0, 25.0, display).unwrap();
        assert_eq!(strip.width, 4096);
        assert!(strip.height > 0 && pixels(strip) <= MAX_VIEW_PIXELS);
        for v in [f32::NAN, f32::INFINITY, -1.0, f32::MAX] {
            assert!(view(v, 20.0, display).is_none());
            assert!(view(20.0, v, display).is_none());
        }
        for scale in [f32::NAN, f32::INFINITY, -1.0, 0.0, 0.05, 17.0] {
            display.scale = scale;
            assert!(view(20.0, 20.0, display).is_none());
        }
        assert!(view(100_000.0, 100_000.0, ViewSize::new(100_000, 100_000, 1.0)).is_none());
    }

    #[test]
    fn distance_counts_only_root_owned_document_anchored_frames() {
        use rabbithole_engine::{gfx::Rect, RemoteAnchor};
        let root = Route { tab: 1, epoch: 2 };
        let view = (400.0, 800.0);
        let at = |y: f32, anchor, scroll: f32| Tree::distance(&node_at(root, Rect::new(0.0, y, 300.0, 300.0), anchor), (0.0, scroll), view);
        assert_eq!(at(700.0, RemoteAnchor::Document, 0.0), 0.0);
        assert_eq!(at(5000.0, RemoteAnchor::Document, 0.0), 4200.0);
        assert_eq!(at(100.0, RemoteAnchor::Document, 3000.0), 2600.0);
        assert_eq!(at(5000.0, RemoteAnchor::Viewport, 0.0), 0.0);
        let nested = node_at(Route { tab: CHILD | 3, epoch: 4 }, Rect::new(0.0, 5000.0, 300.0, 300.0), RemoteAnchor::Document);
        assert_eq!(Tree::distance(&nested, (0.0, 0.0), view), 0.0);
        let shown = node_at(root, Rect::new(0.0, 5000.0, 300.0, 300.0), RemoteAnchor::Document);
        assert!(shown.shown());
        let mut far = shown;
        far.far = true;
        assert!(!far.shown());
    }

    #[test]
    fn messages_wait_while_a_frame_is_evicted_or_restoring() {
        use rabbithole_engine::{gfx::Rect, RemoteAnchor};
        let mut node = node_at(Route { tab: 1, epoch: 2 }, Rect::new(0.0, 0.0, 10.0, 10.0), RemoteAnchor::Document);
        assert!(!must_hold(&node));
        node.restoring = true;
        assert!(must_hold(&node), "a restoring frame has no committed document yet");
        node.restoring = false;
        node.evicted = Some(Request::get(Url::parse_absolute("https://child.test/").unwrap()));
        assert!(must_hold(&node));
    }

    #[test]
    fn far_and_distant_have_hysteresis_and_state_blocks_reloads() {
        assert!(!next_far(false, 100.0, 800.0) && next_far(false, 300.0, 800.0));
        assert!(next_far(true, 250.0, 800.0), "still far between a quarter and a third");
        assert!(!next_far(true, 150.0, 800.0));
        assert!(!next_distant(false, 1000.0, 800.0) && next_distant(false, 1300.0, 800.0));
        assert!(next_distant(true, 900.0, 800.0) && !next_distant(true, 700.0, 800.0));
        assert!(!reload_loses_state(false, (0.0, 0.0), false, false, false, false));
        for (t, s, f, m, mv, k) in [(true, (0., 0.), false, false, false, false), (false, (0., 5.), false, false, false, false),
            (false, (0., 0.), true, false, false, false), (false, (0., 0.), false, true, false, false),
            (false, (0., 0.), false, false, true, false), (false, (0., 0.), false, false, false, true)] {
            assert!(reload_loses_state(t, s, f, m, mv, k));
        }
    }

    #[test]
    fn budget_follows_ram_and_releases_the_farthest_frames_first() {
        assert_eq!(frame_budget(Some(2 * 1_048_576)), 3);
        assert_eq!(frame_budget(Some(4 * 1_048_576)), 5);
        assert_eq!(frame_budget(Some(6 * 1_048_576)), 7);
        assert_eq!(frame_budget(Some(16 * 1_048_576)), 8);
        assert_eq!(frame_budget(Some(1_048_576)), 3);
        assert_eq!(frame_budget(None), 5);
        let candidates = vec![(0, 2000.0), (3, 9000.0), (5, 4000.0), (7, 1500.0)];
        assert_eq!(farthest_first(candidates.clone(), 2), vec![3, 5]);
        assert_eq!(farthest_first(candidates.clone(), 0), Vec::<usize>::new());
        assert_eq!(farthest_first(candidates, 9), vec![3, 5, 0, 7]);
    }

    #[test]
    fn one_time_token_urls_are_not_reloadable() {
        let url = |s: &str| Url::parse_absolute(s).unwrap();
        assert!(!token_like(&url("https://child.test/embed/1?lang=en")));
        assert!(token_like(&url("https://child.test/embed?Token=abc")));
        assert!(token_like(&url("https://child.test/e?x=1&sig=ff")));
        assert!(!token_like(&url("https://child.test/e?zipcode=90210&monkey=1")));
        assert!(token_like(&url("https://child.test/e?a=1&code=xyz#frag")));
    }
}
