//! JavaScript integration: the engine implements [`HostEnv`] for a page and
//! drives the [`ScriptHost`] (script execution at load, timers, events).

use crate::frames::FrameNavigation;
use crate::{Engine, Loader, Page, ScriptSource, Viewport};
use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::Rect;
use rabbithole_layout::tree::clamp_scroll;
use rabbithole_net::{Initiator, FetchError, ReferrerPolicy, Request, Response, Url};
use rabbithole_script::{DispatchResult, EventDetail, EventInit, HostEnv, ScriptHost};
use rabbithole_style::ComputedStyle;
use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError};

/// A navigation requested by a script (`location.href = …`, `form.submit()`).
#[derive(Debug, Clone)]
pub struct PendingNavigation {
    pub request: Request,
    pub replace: bool,
    pub reload_srcdoc: bool,
}

/// A dialog a script asked for (`alert`, `confirm`, `prompt`).
#[derive(Debug, Clone)]
pub struct Dialog {
    pub kind: &'static str,
    pub message: String,
}

/// How script dialogs are answered. The default (used by the GUI) accepts
/// `confirm()` and cancels `prompt()`; embedders such as the agent
/// interface set their own policy per page.
#[derive(Debug, Clone)]
pub struct DialogPolicy {
    /// Return value of `confirm()`.
    pub confirm: bool,
    /// Answer to `prompt()`: `None` cancels, `Some("")` accepts the
    /// default value, `Some(text)` answers `text`.
    pub prompt: Option<String>,
}

impl Default for DialogPolicy {
    fn default() -> Self {
        DialogPolicy { confirm: true, prompt: None }
    }
}

/// Script-related state kept on a page.
#[derive(Default)]
pub struct ScriptState {
    /// Form state of this history entry, put back once the document has
    /// loaded, before `pageshow`.
    pub form_restore: Vec<crate::SavedControl>,
    /// It has changed controls (the embedder takes note).
    pub form_restored: bool,
    pub(crate) service_worker_client: Option<rabbithole_script::ServiceWorkerClient>,
    pub host: Option<ScriptHost>,
    /// Documents that left this page's frames (iframe removed or replaced)
    /// and still owe their `pagehide` and `unload`: run once no script of
    /// this page is on the stack.
    pub(crate) leaving: Vec<crate::frames::LeavingDocument>,
    frame_task_scope: OnceCell<Rc<()>>,
    /// The agent of `host`'s realm, also while the host runs (taken out of
    /// `host`): same-origin frames created meanwhile join it.
    pub(crate) agent: Option<rabbithole_script::Agent>,
    /// `host`'s realm serial (see `ScriptHost::realm_serial`), also while
    /// it runs.
    pub(crate) realm_serial: Option<u64>,
    /// The address `history` last gave this document, also while the host
    /// runs.
    pub(crate) history_url: Option<String>,
    console_busy: bool,
    /// DOM changed by scripts since the last style/layout.
    pub dom_dirty: bool,
    pub pending_navigation: Option<PendingNavigation>,
    /// Transient user activation of this document lasts until then.
    pub(crate) user_activation_until: Option<std::time::Instant>,
    /// A press of the user is being acted on. A document without scripts has
    /// no record of it above.
    pub(crate) user_press: bool,
    pub(crate) meta_refresh_dirty: bool,
    pub(crate) declarative_refresh_document: Option<rabbithole_dom::DocumentWeak>,
    pub new_windows: Vec<Request>,
    pub console: Vec<(String, String)>,
    pub dialogs: Vec<Dialog>,
    /// A script set `document.title`, which alone moves nothing on the page.
    /// The embedder takes it when it shows the title.
    pub title_set: bool,
    pub scripts_ran: bool,
    /// The document's scripts (or, without any, the end of its parsing) are
    /// still to come: see [`Page::holds_image_event`].
    pub(crate) before_scripts: bool,
    /// The next script to run that blocks the parser, and the number of
    /// nodes the document had before any script ran.
    pub(crate) parser_waits_at: Option<(NodeId, usize)>,
    /// A load-time script is running. Only it takes the document for as long
    /// as the parser had come: what is painted before and between scripts
    /// goes by the viewport tags already known.
    pub(crate) load_script_runs: bool,
    /// Loading state belongs to the document, including documents without JS.
    pub(crate) load_complete: bool,
    pub(crate) waiting_for_load: bool,
    /// The window's `load` event is due and starts the next tick: this one
    /// had already run for [`LOAD_TURN`] when nothing delayed it any more.
    pub(crate) load_held: bool,
    /// All the load-time scripts ran, for so long that DOMContentLoaded starts
    /// the next turn ([`PARSED_TURN`]).
    pub(crate) parsed_held: bool,
    /// Page scripts not run yet (load-time scripts run in slices, see
    /// [`Engine::run_page_scripts_for`]).
    pub(crate) pending_scripts: Option<std::collections::VecDeque<crate::ScriptSource>>,
    async_scripts: Option<Box<AsyncScriptLoads>>,
    /// The next load-time script is a module, and what it imports is on its way.
    graph_waits: bool,
    /// Answers given to `confirm()` / `prompt()`.
    pub dialog_policy: DialogPolicy,
    /// `<link>` elements whose `load`/`error` event was queued, with the
    /// resource URL it was for (a new `href` fires again).
    pub link_loads: HashMap<NodeId, String>,
    /// For the links of `link_loads`: a hash of what their key there was made from (attributes,
    /// base URL, origin). While it is the same the URL is not resolved again.
    pub(crate) link_sources: HashMap<NodeId, u64>,
    /// State of the document when [`Engine::queue_link_events`] last found
    /// nothing waiting, and whether it saw an image preload.
    pub(crate) links_seen: Option<(u64, bool)>,
    /// The same when only sheets still on their way were left: their keys in the sheet cache.
    pub(crate) links_wait: Option<(u64, bool, Vec<String>)>,
    /// How often [`Engine::queue_link_events`] went through the document, for tests.
    pub link_scans: u64,
    /// The fetched sheet of each loaded stylesheet link, by cache key: held
    /// for CSSOM while the shared cache is trimmed.
    linked_sheets: HashMap<NodeId, (String, std::sync::Arc<crate::CssSheet>)>,
    /// `load`/`error` events for `<link>` elements, fired on the next tick.
    pub link_events: Vec<(NodeId, &'static str)>,
    /// A script-created parser of this (frame) document finished and its
    /// window fired `load`: the iframe element in the parent fires `load`
    /// on the parent's next tick.
    pub frame_load_pending: bool,
    /// The initial about:blank load, before initial insertion or a task
    /// delivers it. Kept separate from a script-created parser's load.
    pub frame_initial_load_pending: bool,
    /// A script moved the document's scroll position: `scroll` fires at
    /// the document (bubbling to the window) on the next task turn, once
    /// per turn however many times the position changed.
    pub scroll_event_pending: bool,
    /// The viewport size of this frame document when it last had its
    /// `resize` steps run (a top-level window's `resize` comes from the
    /// embedder). A later size fires `resize` at the window (HTML "update
    /// the rendering"), which also makes its media query lists report.
    pub resize_seen: Option<(f32, f32)>,
    /// The color scheme changed: media query lists look again.
    pub media_changed: bool,
    /// An instant viewport scroll completed and its `scrollend` is pending.
    scrollend_event_pending: bool,
    /// Pending instant scrolls of elements, ordered by first movement.
    element_scrolls: Option<Box<ElementScrolls>>,
    /// A style update found that this focused element no longer renders.
    pub(crate) focus_fixup_pending: Option<NodeId>,
    /// Tracks long scheduled script work in this frame.
    hog: FrameHog,
}

/// Ordered scroll targets for one document. Pure viewport updates keep
/// the existing allocation-free path. Mixed updates insert the document
/// at its first change relative to the elements (CSSOM View §13).
struct ElementScrolls {
    document: rabbithole_dom::DocumentWeak,
    targets: Vec<NodeId>,
    seen: std::collections::HashSet<NodeId>,
    /// Targets the user is scrolling: their `scrollend` comes when that ends.
    going_on: Vec<NodeId>,
}

impl ElementScrolls {
    fn push(&mut self, node: NodeId) {
        // A single target needs no hash table.
        if self.targets.is_empty() || (self.targets[0] != node && self.seen.insert(node)) {
            self.targets.push(node);
        }
    }

    fn contains(&self, node: NodeId) -> bool {
        self.targets.first() == Some(&node) || self.seen.contains(&node)
    }
}

impl ScriptState {
    /// A scroll of `node` that starts and ends here: `scroll` and `scrollend` are due.
    pub(crate) fn queue_element_scroll(&mut self, doc: &Document, node: NodeId) {
        self.element_scrolls_of(doc, node).going_on.retain(|&n| n != node);
    }

    /// A step of a scroll of `node` by the user: only `scroll` is due.
    pub(crate) fn queue_user_scroll(&mut self, doc: &Document, node: NodeId) {
        let known = self.element_scrolls.as_ref().is_some_and(|s| s.document.is_for(doc) && s.contains(node));
        let pending = self.element_scrolls_of(doc, node);
        if !known {
            pending.going_on.push(node);
        }
    }

    fn element_scrolls_of(&mut self, doc: &Document, node: NodeId) -> &mut ElementScrolls {
        if self.element_scrolls.as_ref().is_some_and(|s| !s.document.is_for(doc)) {
            self.element_scrolls = None;
        }
        let pending = self.element_scrolls.get_or_insert_with(|| Box::new(ElementScrolls {
            document: doc.weak_identity(),
            targets: Vec::new(),
            seen: Default::default(),
            going_on: Vec::new(),
        }));
        if self.scroll_event_pending {
            pending.push(Document::ROOT);
        }
        pending.push(node);
        pending
    }

    /// Input can deliver a scroll immediately before the scheduled
    /// turn. It supersedes the queued position and its completion.
    fn consume_element_scroll(&mut self, node: NodeId) {
        if let Some(pending) = &mut self.element_scrolls {
            if pending.contains(node) {
                pending.targets.retain(|&n| n != node);
                pending.seen.remove(&node);
                pending.going_on.retain(|&n| n != node);
                if pending.targets.is_empty() {
                    self.element_scrolls = None;
                }
            }
        }
    }
}

/// A tick of a frame at least this long counts as hogging the content
/// thread (a watchdog stop always does).
const HOG_TICK: std::time::Duration = std::time::Duration::from_millis(250);
/// Strikes are forgotten after this long without a new one.
const HOG_FORGET: std::time::Duration = std::time::Duration::from_secs(30);
/// At most this long between two ticks of a frame that hogged.
const HOG_MAX_DEFER_MS: f64 = 3000.0;

/// Throttling state for a frame whose scheduled script work runs long.
/// After a strike the frame's tasks run with a
/// smaller watchdog budget (1 s after one strike, 250 ms after two or more)
/// and its next tick waits four times as long as the hog took (at most 3 s),
/// so the content thread keeps painting and answering input.
#[derive(Default)]
struct FrameHog {
    strikes: u32,
    last: Option<std::time::Instant>,
    /// Engine clock (ms) before which the frame's tick does not run again.
    defer_until: f64,
}

impl FrameHog {
    fn strikes(&self) -> u32 {
        match self.last {
            Some(t) if t.elapsed() < HOG_FORGET => self.strikes,
            _ => 0,
        }
    }

    /// Watchdog budget for the frame's tasks, when it is not the default.
    fn task_budget(&self) -> Option<std::time::Duration> {
        match self.strikes() {
            0 => None,
            1 => Some(std::time::Duration::from_secs(1)),
            _ => Some(std::time::Duration::from_millis(250)),
        }
    }

    /// A tick of the frame took `spent` (`aborted`: the watchdog stopped a
    /// task in it) and ended at `now_ms` on the engine clock.
    fn record(&mut self, spent: std::time::Duration, aborted: bool, now_ms: f64) {
        if spent < HOG_TICK && !aborted {
            return;
        }
        self.strikes = (self.strikes() + 1).min(8);
        self.last = Some(std::time::Instant::now());
        self.defer_until = now_ms + (spent.as_secs_f64() * 4000.0).min(HOG_MAX_DEFER_MS);
    }

    /// The frame's tick must wait until this engine time (ms), if it hogged.
    fn deferred_until(&self) -> Option<f64> {
        (self.strikes() > 0).then_some(self.defer_until)
    }
}

impl ScriptState {
    /// Actual watchdog aborts in this page's main script realm, including
    /// microtasks and event handlers. Unlike per-task timeout state, the
    /// counter survives later scripts, readiness events and checkpoints.
    pub fn watchdog_abort_count(&self) -> u64 {
        self.host.as_ref().map_or(0, ScriptHost::watchdog_abort_count)
    }

    /// Tasks in this page's main script realm that exceeded their watchdog
    /// budget, including those whose first (catchable) timeout error was
    /// handled by the page. Never less than [`Self::watchdog_abort_count`].
    pub fn watchdog_expiry_count(&self) -> u64 {
        self.host.as_ref().map_or(0, ScriptHost::watchdog_expiry_count)
    }
}

struct AsyncScriptFetch {
    scripts: Vec<ScriptSource>,
    response: Receiver<crate::early::Answer>,
}

/// Async scripts share a fetch per URL and fallback encoding.
struct AsyncScriptLoads {
    /// Bound to the document, like the loader of its other scripts.
    loader: Loader,
    initiator: Url,
    queued: VecDeque<(Url, Vec<ScriptSource>)>,
    in_flight: Vec<AsyncScriptFetch>,
    ready: VecDeque<ScriptSource>,
    /// Modules whose imports are on their way.
    waiting: Vec<ScriptSource>,
    /// Another script ran before all of `waiting` were looked at.
    recheck: bool,
    next_poll: f64,
    look: rabbithole_net::wake::Look,
}

impl AsyncScriptLoads {
    fn new(scripts: Vec<ScriptSource>, loader: Loader) -> Option<Self> {
        let mut loads = Self {
            initiator: loader.initiator.clone()?,
            loader,
            queued: VecDeque::new(),
            in_flight: Vec::new(),
            ready: VecDeque::new(),
            waiting: Vec::new(),
            recheck: false,
            next_poll: 0.0,
            look: Default::default(),
        };
        let mut indices = HashMap::new();
        for script in scripts {
            let Some(url) = script.url.as_ref().filter(|_| !script.fetched && !script.failed && script.source.is_empty()) else {
                loads.ready.push_back(script);
                continue;
            };
            let index = *indices.entry((url.clone(), script.script_encoding, script.cors)).or_insert_with(|| {
                let i = loads.queued.len();
                loads.queued.push_back((url.clone(), Vec::new()));
                i
            });
            loads.queued[index].1.push(script);
        }
        loads.start_fetches();
        Some(loads)
    }

    fn start_fetches(&mut self) {
        const MAX_CONCURRENT_SCRIPTS: usize = 6;
        while self.in_flight.len() < MAX_CONCURRENT_SCRIPTS {
            let Some((url, scripts)) = self.queued.pop_front() else { break };
            // Grouped by what the request depends on: any of them will do.
            let response = self.loader.fetch_async_script(url, &self.initiator, &scripts[0]);
            self.in_flight.push(AsyncScriptFetch { scripts, response });
            // (An early request may have its answer already.)
            self.look.again();
        }
    }

    fn poll(&mut self, now: f64) {
        if self.in_flight.is_empty() || now < self.next_poll || !self.look.stale() {
            return;
        }
        self.look.take(self.loader.fetcher.signal.as_ref());
        self.next_poll = now + 5.0;
        let ready = &mut self.ready;
        self.in_flight.retain_mut(|fetch| {
            let result = match fetch.response.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => Err(FetchError::Other("async script download interrupted".to_owned())),
            };
            let origin = self.loader.document_origin(&self.initiator);
            let result = result.map(|(response, _)| response);
            for mut script in fetch.scripts.drain(..) {
                script.finish_fetch(&result, &origin);
                ready.push_back(script);
            }
            false
        });
        self.start_fetches();
    }

    fn is_empty(&self) -> bool {
        self.queued.is_empty() && self.in_flight.is_empty() && self.ready.is_empty() && self.waiting.is_empty()
    }

    fn next_due(&self) -> Option<f64> {
        if !self.ready.is_empty() {
            return Some(0.0);
        }
        if self.recheck {
            return Some(0.0);
        }
        (!self.in_flight.is_empty() && self.look.stale()).then_some(self.next_poll)
    }
}

/// Size limit of one storage area (an origin's local storage, or its
/// session storage in one browsing context): 5 Mi UTF-16 code units of
/// keys and values, as in other engines.
pub const STORAGE_QUOTA: usize = 5 * 1024 * 1024;

fn storage_units(s: &str) -> usize {
    if s.is_ascii() { s.len() } else { s.encode_utf16().count() }
}

/// What one tab's `sessionStorage` may hold over all origins, and all tabs
/// together, in UTF-16 units; each entry also counts [`SESSION_ENTRY_COST`].
pub const SESSION_TAB_QUOTA: usize = 25 * 1024 * 1024;
const SESSION_TOTAL_QUOTA: usize = 100 * 1024 * 1024;
const SESSION_ENTRY_COST: usize = 32;
/// The most a renderer may add on one answer, unless one entry needs more.
const SESSION_ROOM: usize = 1024 * 1024;
/// How long room given to a renderer is kept from the others. The renderer
/// stops using it much sooner.
const SESSION_ROOM_KEPT: std::time::Duration = std::time::Duration::from_secs(5);

/// What one entry counts against the session limits.
fn session_cost(key: &str, value: &str) -> usize {
    storage_units(key) + storage_units(value) + SESSION_ENTRY_COST
}

/// Who room was given to: a renderer process, and the tab and epoch it asked for.
pub type SessionWriter = (u32, u64, u64);

struct SessionGrant {
    writer: SessionWriter,
    store: u64,
    origin: String,
    units: usize,
    at: std::time::Instant,
}

/// What all session stores that count together hold, and the room renderers
/// were given and have not used yet.
#[derive(Default)]
pub struct SessionTotal {
    used: std::sync::atomic::AtomicUsize,
    stores: std::sync::atomic::AtomicU64,
    grants: std::sync::Mutex<Vec<SessionGrant>>,
}

/// The share of a tab's session store in the limits over all origins. The
/// overall limit is shared by all tabs, private ones included.
#[derive(Default)]
struct SessionBudget {
    used: usize,
    /// This store among those of `total`.
    store: u64,
    /// Shared by every session store that counts towards the same total.
    total: std::sync::Arc<SessionTotal>,
}

impl SessionBudget {
    fn change(&mut self, from: usize, to: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        self.used = self.used + to - from;
        self.total.used.fetch_add(to, Relaxed);
        self.total.used.fetch_sub(from, Relaxed);
    }

    fn over(&self, from: usize, to: usize) -> bool {
        let total = self.total.used.load(std::sync::atomic::Ordering::Relaxed);
        to > from && (self.used + to - from > SESSION_TAB_QUOTA || total + to - from > SESSION_TOTAL_QUOTA)
    }
}

impl Drop for SessionBudget {
    fn drop(&mut self) {
        self.change(self.used, 0);
    }
}

/// Origin-scoped `localStorage`, shared by all pages of an engine and
/// optionally persisted to a file.
#[derive(Default)]
pub struct LocalStorage {
    data: HashMap<String, HashMap<String, String>>,
    path: Option<std::path::PathBuf>,
    dirty: bool,
    /// Brokered mode: the browser process owns the data. Origins are loaded
    /// on first access and every change is written through.
    broker: Option<std::sync::Arc<dyn rabbithole_script::StorageBroker>>,
    loaded: std::collections::HashSet<String>,
    /// Set for a `sessionStorage` store: the limits over all its origins.
    budget: Option<SessionBudget>,
    /// The units in the area of the origin written last, so that writes in a
    /// loop do not count it each time. None after any change but `set`.
    measured: Option<(String, usize)>,
}

impl LocalStorage {
    /// An empty `sessionStorage` store. Stores given the same `total` share
    /// the limit over all of them.
    pub fn session(total: std::sync::Arc<SessionTotal>) -> LocalStorage {
        let store = total.stores.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        LocalStorage { budget: Some(SessionBudget { used: 0, store, total }), ..Default::default() }
    }

    /// Another, empty session store under the same total limit.
    pub fn empty_session(&self) -> LocalStorage {
        LocalStorage::session(self.budget.as_ref().map(|budget| budget.total.clone()).unwrap_or_default())
    }

    /// An unshared session store holding what `origin`'s area holds now: what a
    /// window opened with an opener starts with.
    pub fn copy_origin(&mut self, origin: &str) -> LocalStorage {
        self.ensure(origin);
        let mut copy = self.empty_session();
        copy.take_copy(origin, self.data.get(origin));
        copy
    }

    /// Copy `area` into this session store as `origin`'s, unless all session
    /// stores together have no room for the whole of it: it stays empty then.
    fn take_copy(&mut self, origin: &str, area: Option<&HashMap<String, String>>) {
        let (Some(area), Some(budget)) = (area, &self.budget) else { return };
        let cost: usize = area.iter().map(|(key, value)| session_cost(key, value)).sum();
        let given: usize = {
            let mut grants = budget.total.grants.lock().unwrap_or_else(|e| e.into_inner());
            grants.retain(|grant| grant.at.elapsed() < SESSION_ROOM_KEPT);
            grants.iter().map(|grant| grant.units).sum()
        };
        if budget.over(0, cost + given) {
            return;
        }
        for (key, value) in area {
            self.set(origin, key, Some(value));
        }
    }

    /// An unshared copy of every area of this session store (a duplicated tab).
    pub fn copy_all(&self) -> LocalStorage {
        let mut copy = self.empty_session();
        for (origin, area) in &self.data {
            copy.take_copy(origin, Some(area));
        }
        copy
    }

    /// Drop what a brokered store has cached, so that it asks the browser
    /// again (browsing data was cleared there). Other stores keep their data.
    pub fn forget(&mut self) {
        if self.broker.is_some() {
            self.data.clear();
            self.loaded.clear();
            self.measured = None;
        }
    }

    /// Whether an entry counting `cost` under `key` would take this store, or
    /// all session stores together, past their limit.
    pub fn over_session_limit(&mut self, origin: &str, key: &str, cost: usize) -> bool {
        self.ensure(origin);
        let old = self.data.get(origin).and_then(|area| area.get(key)).map_or(0, |value| session_cost(key, value));
        if let Some(broker) = &self.broker {
            return cost > old && broker.local_over_limit(origin, cost - old);
        }
        self.budget.as_ref().is_some_and(|budget| budget.over(old, cost))
    }

    /// Storage with no file access: data comes from and goes to `broker`,
    /// per origin. [`LocalStorage::save`] does nothing in this mode.
    pub fn with_broker(broker: std::sync::Arc<dyn rabbithole_script::StorageBroker>) -> LocalStorage {
        LocalStorage { broker: Some(broker), ..Default::default() }
    }

    /// Load `origin` from the broker the first time it is used.
    fn ensure(&mut self, origin: &str) {
        let Some(broker) = &self.broker else { return };
        if self.loaded.contains(origin) {
            return;
        }
        let area: HashMap<String, String> = broker.local_load(origin).into_iter().collect();
        self.loaded.insert(origin.to_string());
        self.measured = None;
        if !area.is_empty() {
            self.data.insert(origin.to_string(), area);
        }
    }

    /// Every key and value of `origin`'s area.
    pub fn entries(&mut self, origin: &str) -> Vec<(String, String)> {
        self.ensure(origin);
        self.data.get(origin).map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default()
    }

    pub fn load(path: std::path::PathBuf) -> LocalStorage {
        let mut ls = LocalStorage { path: Some(path.clone()), ..Default::default() };
        if let Ok(text) = std::fs::read_to_string(&path) {
            ls.read_contents(&text);
        }
        ls
    }

    /// Read the profile file once and keep the data in memory only: the
    /// result has no save path, so nothing ever writes it back (renderer
    /// processes, whose changes are not persisted).
    pub fn load_read_only(path: &std::path::Path) -> LocalStorage {
        let mut ls = LocalStorage::default();
        if let Ok(text) = std::fs::read_to_string(path) {
            ls.read_contents(&text);
        }
        ls
    }

    pub fn save(&mut self) -> std::io::Result<()> {
        let Some(path) = &self.path else { return Ok(()) };
        if !self.dirty {
            return Ok(());
        }
        self.write_snapshot(path)?;
        self.dirty = false;
        Ok(())
    }

    fn read_contents(&mut self, text: &str) {
        for line in text.lines() {
            let mut parts = line.splitn(3, '\t');
            if let (Some(origin), Some(key), Some(value)) = (parts.next(), parts.next(), parts.next()) {
                // "null" is no origin: such an area is neither read nor written back.
                if origin == "null" {
                    continue;
                }
                self.data.entry(origin.to_string()).or_default().insert(unescape(key), unescape(value));
            }
        }
    }

    /// Export the current data, including storage that normally lives in memory.
    pub fn write_snapshot(&self, path: &std::path::Path) -> std::io::Result<()> {
        use std::io::Write;

        let mut out = String::new();
        // (An origin has no control characters; a text with one would end its
        // column or its line.)
        for (o, m) in self.data.iter().filter(|(o, _)| !o.chars().any(|c| c.is_ascii_control())) {
            for (k, v) in m {
                out.push_str(&format!("{}\t{}\t{}\n", o, escape(k), escape(v)));
            }
        }
        rabbithole_net::storage_io::atomic_write(path, |file| file.write_all(out.as_bytes()))
    }

    /// Restore a saved session while retaining this storage area's persistence.
    pub fn restore_snapshot(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        if self.broker.is_some() {
            // A brokered renderer has no file access; the browser restores its own data.
            return Ok(());
        }
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut restored = LocalStorage { path: self.path.clone(), dirty: true, ..Default::default() };
        restored.read_contents(&text);
        restored.save()?;
        *self = restored;
        Ok(())
    }

    /// How much `writer`, which needs `growth` units now, may add to `origin`'s
    /// area in this session store before it asks again; none when they do not
    /// fit. The answer replaces the writer's last one. What it gives is not
    /// given to others, so a write within it is not refused when it arrives.
    pub fn session_room(&mut self, writer: SessionWriter, origin: &str, growth: usize) -> Option<usize> {
        // (An entry's own cost is no part of the area's quota.)
        let area = STORAGE_QUOTA.saturating_sub(self.units(origin)) + SESSION_ENTRY_COST;
        let budget = self.budget.as_ref()?;
        let total = budget.total.used.load(std::sync::atomic::Ordering::Relaxed);
        let mut grants = budget.total.grants.lock().unwrap_or_else(|e| e.into_inner());
        grants.retain(|grant| grant.writer != writer && grant.at.elapsed() < SESSION_ROOM_KEPT);
        let given = |of: &dyn Fn(&SessionGrant) -> bool| grants.iter().filter(|grant| of(grant)).map(|grant| grant.units).sum::<usize>();
        let free = area.saturating_sub(given(&|grant| grant.store == budget.store && grant.origin == origin))
            .min(SESSION_TAB_QUOTA.saturating_sub(budget.used + given(&|grant| grant.store == budget.store)))
            .min(SESSION_TOTAL_QUOTA.saturating_sub(total + given(&|_| true)));
        let units = (growth <= free).then(|| growth.max((free / 8).min(SESSION_ROOM)))?;
        grants.push(SessionGrant { writer, store: budget.store, origin: origin.to_string(), units, at: std::time::Instant::now() });
        Some(units)
    }

    /// Set `key` for `writer`, unless that passes a limit. What it adds comes
    /// out of the room the writer was given.
    pub fn session_set(&mut self, writer: SessionWriter, origin: &str, key: &str, value: &str) -> bool {
        if self.exceeds_quota(origin, key, value) {
            return false;
        }
        let old = self.data.get(origin).and_then(|area| area.get(key)).map_or(0, |old| session_cost(key, old));
        let growth = session_cost(key, value).saturating_sub(old);
        self.set(origin, key, Some(value));
        if let Some(budget) = &self.budget {
            let mut grants = budget.total.grants.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(grant) = grants.iter_mut().find(|grant| grant.writer == writer && grant.origin == origin) {
                grant.units = grant.units.saturating_sub(growth);
            }
        }
        true
    }

    pub fn get(&mut self, origin: &str, key: &str) -> Option<String> {
        self.ensure(origin);
        self.data.get(origin)?.get(key).cloned()
    }

    pub fn set(&mut self, origin: &str, key: &str, value: Option<&str>) {
        self.ensure(origin);
        if let Some(broker) = &self.broker {
            broker.local_set(origin, key, value);
        }
        let old = match value {
            Some(v) => self.data.entry(origin.to_string()).or_default().insert(key.to_string(), v.to_string()),
            None => {
                let old = self.data.get_mut(origin).and_then(|area| area.remove(key));
                // No empty areas stay behind.
                if self.data.get(origin).is_some_and(HashMap::is_empty) {
                    self.data.remove(origin);
                }
                old
            }
        };
        if let Some((_, units)) = self.measured.as_mut().filter(|(of, _)| of == origin) {
            let count = |v: &str| storage_units(key) + storage_units(v);
            *units = *units + value.map_or(0, count) - old.as_deref().map_or(0, count);
        }
        if let Some(budget) = &mut self.budget {
            budget.change(old.map_or(0, |old| session_cost(key, &old)), value.map_or(0, |v| session_cost(key, v)));
        }
        self.dirty = true;
    }

    pub fn keys(&mut self, origin: &str) -> Vec<String> {
        self.ensure(origin);
        self.data.get(origin).map(|m| m.keys().cloned().collect()).unwrap_or_default()
    }

    fn usage_bytes(&mut self, origin: &str) -> usize {
        self.ensure(origin);
        self.data.get(origin).map_or(0, |area| {
            area.iter().map(|(key, value)| (storage_units(key) + storage_units(value)) * 2).sum()
        })
    }

    /// The units in `origin`'s area as it is here.
    fn units(&mut self, origin: &str) -> usize {
        if let Some((_, units)) = self.measured.as_ref().filter(|(of, _)| of == origin) {
            return *units;
        }
        let units = self.data.get(origin).map_or(0, |area| area.iter().map(|(key, value)| storage_units(key) + storage_units(value)).sum());
        self.measured = Some((origin.to_string(), units));
        units
    }

    /// Whether setting `key` to `value` would take the origin's area past
    /// [`STORAGE_QUOTA`].
    pub fn exceeds_quota(&mut self, origin: &str, key: &str, value: &str) -> bool {
        self.ensure(origin);
        let added = storage_units(key) + storage_units(value);
        let old = self.data.get(origin).and_then(|area| area.get(key)).map_or(0, |old| storage_units(key) + storage_units(old));
        self.units(origin) - old + added > STORAGE_QUOTA
            || (self.budget.is_some() || self.broker.is_some()) && self.over_session_limit(origin, key, session_cost(key, value))
    }

    pub fn clear_origin(&mut self, origin: &str) {
        if let Some(broker) = &self.broker {
            broker.local_clear(origin);
            self.loaded.insert(origin.to_string());
        }
        let removed = self.data.remove(origin);
        self.measured = None;
        if let (Some(budget), Some(area)) = (&mut self.budget, removed) {
            budget.change(area.iter().map(|(key, value)| session_cost(key, value)).sum(), 0);
        }
        self.dirty = true;
    }

    /// Origins with stored data (brokered mode: only origins loaded so far).
    pub fn origins(&self) -> Vec<String> {
        self.data.iter().filter(|(_, m)| !m.is_empty()).map(|(o, _)| o.clone()).collect()
    }

    /// Forget everything (clear browsing data).
    pub fn clear_all(&mut self) {
        if let Some(broker) = &self.broker {
            // The renderer cannot enumerate the browser's origins; it clears
            // the ones it has seen.
            for origin in self.loaded.iter() {
                broker.local_clear(origin);
            }
        }
        self.data.clear();
        self.measured = None;
        if let Some(budget) = &mut self.budget {
            budget.change(budget.used, 0);
        }
        self.dirty = true;
    }
}

#[cfg(test)]
mod session_store_tests {
    use super::*;

    #[test]
    fn all_session_stores_together_have_a_limit() {
        let total = std::sync::Arc::new(SessionTotal::default());
        let mut one = LocalStorage::session(total.clone());
        let mut two = LocalStorage::session(total.clone());
        // As if other tabs held all but 100 units.
        total.used.store(SESSION_TOTAL_QUOTA - 100, std::sync::atomic::Ordering::Relaxed);
        assert!(!one.exceeds_quota("o", "k", "v"));
        one.set("o", "k", Some(&"v".repeat(60)));
        assert!(two.exceeds_quota("o", "k", "v"), "the other store sees what the first took");
        assert!(!one.exceeds_quota("o", "k", "shorter"), "replacing with less always fits");
        drop(one);
        assert!(!two.exceeds_quota("o", "k", "v"), "a closed tab gives its share back");
    }

    /// Writers that use all the room they are given, in turn and to the last
    /// unit, are never refused, and none gets past a limit.
    #[test]
    fn room_given_to_one_writer_is_not_given_to_another() {
        let total = std::sync::Arc::new(SessionTotal::default());
        for free in [100, 5000, 3 * SESSION_ROOM] {
            let mut stores: Vec<_> = (0..20).map(|_| LocalStorage::session(total.clone())).collect();
            // As if other tabs held the rest; these 20 want far more than is left.
            total.used.store(SESSION_TOTAL_QUOTA - free, std::sync::atomic::Ordering::Relaxed);
            let mut wrote = 0;
            for round in 0..60 {
                // Two writers in each store; all ask before anyone writes.
                let rooms: Vec<_> = (0..40).map(|i| stores[i / 2].session_room((1, i as u64, 1), "o", 40)).collect();
                for (i, room) in rooms.into_iter().enumerate() {
                    let Some(room) = room else { continue };
                    let key = format!("{round:02}{i:02}");
                    let value = "v".repeat(room - SESSION_ENTRY_COST - key.len());
                    assert!(stores[i / 2].session_set((1, i as u64, 1), "o", &key, &value), "{free}: {round} {i} {room}");
                    wrote += room;
                }
            }
            assert!(wrote <= free && wrote + 40 > free, "{wrote} of {free}");
            drop(stores);
            total.grants.lock().unwrap().clear();
            total.used.store(0, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Neither windows opened with an opener nor duplicated tabs take what is
    /// left past the limit, nor the room a writer was given.
    #[test]
    fn a_copy_that_does_not_fit_stays_empty() {
        let total = std::sync::Arc::new(SessionTotal::default());
        let used = || total.used.load(std::sync::atomic::Ordering::Relaxed);
        let mut tab = LocalStorage::session(total.clone());
        tab.set("a", "1", Some("v"));
        tab.set("a", "2", Some("v"));
        tab.set("b", "k", Some("v"));
        let (area, all) = (2 * session_cost("k", "v"), 3 * session_cost("k", "v"));
        let left = |free: usize| total.used.store(SESSION_TOTAL_QUOTA - free, std::sync::atomic::Ordering::Relaxed);
        left(area);
        let mut opened = tab.copy_origin("a");
        assert_eq!((opened.keys("a").len(), used()), (2, SESSION_TOTAL_QUOTA));
        assert!(tab.copy_origin("a").data.is_empty() && tab.copy_all().data.is_empty(), "full");
        drop(opened);
        left(area - 1);
        assert!(tab.copy_origin("a").data.is_empty(), "all of an area or nothing");
        left(all - 1);
        let copy = tab.copy_all();
        assert!(copy.data.values().map(HashMap::len).sum::<usize>() < 3 && used() <= SESSION_TOTAL_QUOTA);
        drop(copy);
        left(all);
        assert_eq!(tab.copy_all().data.len(), 2);
        tab.session_room((1, 1, 1), "a", all - area + 1).unwrap();
        assert!(tab.copy_origin("a").data.is_empty(), "the rest is given away");
        left(all);
    }

    #[test]
    fn room_ends_at_each_limit_and_after_its_time() {
        let total = std::sync::Arc::new(SessionTotal::default());
        let mut store = LocalStorage::session(total.clone());
        let (one, two) = ((1, 1, 1), (2, 1, 1));
        assert_eq!(store.session_room(one, "o", 1), Some(5 * SESSION_ROOM / 8 + 4), "an eighth of the area");
        let whole = STORAGE_QUOTA + SESSION_ENTRY_COST;
        assert_eq!(store.session_room(one, "o", whole), Some(whole), "its own room is not in the way");
        assert_eq!(store.session_room(one, "o", whole + 1), None);
        assert_eq!(store.session_room(one, "o", whole), Some(whole));
        assert_eq!(store.session_room(two, "o", 33), None, "the area is given away");
        assert!(store.session_room(two, "p", 33).is_some());
        assert!(!store.session_set(two, "o", "k", &"v".repeat(STORAGE_QUOTA)), "the area's own limit");
        assert!(store.session_set(two, "o", "k", "v"));
        assert_eq!(total.grants.lock().unwrap().iter().find(|grant| grant.writer == one).unwrap().units, whole);
        for grant in total.grants.lock().unwrap().iter_mut() {
            grant.at = std::time::Instant::now().checked_sub(SESSION_ROOM_KEPT).unwrap();
        }
        assert!(store.session_room(two, "o", 33).is_some(), "too old to count");
        total.used.store(SESSION_TOTAL_QUOTA, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(store.session_room(two, "o", 1), None);
        total.used.store(0, std::sync::atomic::Ordering::Relaxed);
        store.budget.as_mut().unwrap().used = SESSION_TAB_QUOTA;
        assert_eq!(store.session_room(two, "o", 1), None);
        store.budget.as_mut().unwrap().used = 0;
    }

    #[test]
    fn the_area_quota_follows_every_change() {
        let mut store = LocalStorage::default();
        let half = "h".repeat(STORAGE_QUOTA / 2 - 1);
        assert!(!store.exceeds_quota("a", "1", &half));
        store.set("a", "1", Some(&half));
        assert!(!store.exceeds_quota("a", "2", &half), "exactly full");
        store.set("a", "2", Some(&half));
        assert!(store.exceeds_quota("a", "3", ""), "one unit more");
        assert!(!store.exceeds_quota("b", "3", &half), "another area");
        assert!(store.exceeds_quota("a", "3", ""));
        assert!(!store.exceeds_quota("a", "1", &half), "the same size again");
        assert!(store.exceeds_quota("a", "1", &format!("{half}h")));
        store.set("a", "1", Some("\u{20ac}"));
        assert!(!store.exceeds_quota("a", "3", &half[2..]), "units, not bytes");
        assert!(store.exceeds_quota("a", "3", &half[1..]));
        store.set("a", "2", None);
        store.set("a", "2", None);
        assert!(!store.exceeds_quota("a", "3", &format!("{half}{}", &half[..half.len() - 1])));
        assert!(store.exceeds_quota("a", "3", &format!("{half}{half}")));
        store.clear_origin("a");
        assert!(!store.exceeds_quota("a", "3", &format!("{half}{half}h")));
        store.set("a", "3", Some(&half));
        store.clear_all();
        assert!(!store.exceeds_quota("a", "3", &format!("{half}{half}h")));
        assert!(store.exceeds_quota("a", "3", &format!("{half}{half}hh")));
    }

    #[test]
    fn emptied_and_copied_areas_keep_the_count() {
        let total = std::sync::Arc::new(SessionTotal::default());
        let used = || total.used.load(std::sync::atomic::Ordering::Relaxed);
        let mut store = LocalStorage::session(total.clone());
        store.set("a", "k", Some("vv"));
        store.set("b", "k", Some("v"));
        store.set("c", "gone", None);
        let both = used();
        let copy = store.copy_all();
        assert_eq!(used(), 2 * both);
        drop(copy);
        store.set("a", "k", None);
        store.clear_origin("b");
        assert_eq!(used(), 0);
        assert!(store.data.is_empty(), "no empty maps stay");
    }
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n")
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('\\') => out.push('\\'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The engine-side implementation of [`HostEnv`] for one page.
pub struct EngineEnv<'a> {
    pub engine: &'a Engine,
    pub page: &'a mut Page,
}

impl EngineEnv<'_> {
    /// The engine's fetcher for requests of this document.
    fn page_fetcher(&self) -> rabbithole_net::Fetcher {
        let mut fetcher = self.engine.loader.fetcher.clone();
        fetcher.local_files = crate::page_files(self.page.local_files);
        fetcher.restrict_local_network(self.page.network_restrictions);
        crate::report_timings_to(&mut fetcher, &self.page.resource_timings);
        fetcher
    }

    /// Layout for a geometry query on `node`, which lays skipped contents
    /// out when it is in them.
    fn layout_for_geometry(&mut self, node: NodeId) {
        self.ensure_layout();
        // (There is a client rectangle exactly when there is one in the
        // document; this one is kept, and does not walk the ancestors.)
        if self.page.layout_rect_of(node).is_none() {
            self.engine.lay_out_skipped(self.page, node);
            self.engine.lay_out_hidden(self.page, node);
        }
    }

    /// A frame is as large as its owner's layout makes it: bring that up to
    /// date, then take the frame's content box as the viewport.
    fn sync_frame_viewport(&mut self) {
        if let Some(&owner) = crate::frames::ancestors().first() {
            // SAFETY: the ancestors are live while this child runs; the
            // borrow does not outlive this call.
            let owner = unsafe { &mut *owner };
            let id = self.page.frame_id;
            if let Some(i) = owner.frames.children.iter().position(|c| c.id == id) {
                if owner.script.dom_dirty {
                    owner.script.dom_dirty = false;
                    self.engine.flush_layout(owner);
                }
                let node = owner.frames.children[i].node;
                if let Some(r) = owner.frame_content_rect(node) {
                    let vp = Viewport { width: r.w.max(1.0), height: r.h.max(1.0) };
                    if self.page.viewport != vp {
                        self.page.note_viewport_change();
                        self.page.viewport = vp;
                        self.page.script.dom_dirty = true;
                        let c = &mut owner.frames.children[i];
                        c.size = (r.w.max(0.0), r.h.max(0.0));
                        c.dirty = true;
                    }
                }
            }
        }
    }

    fn scriptable_frame_page_exists(&mut self, id: u64) -> bool {
        crate::frames::ancestor_page(id).is_some()
            || crate::frames::find_frame_page_mut(self.page, id).is_some()
            || crate::frames::detached_page(id).is_some()
    }

    fn scriptable_frame_page(&mut self, id: u64) -> Option<&mut Page> {
        let shared = self.engine.shared_frame_agents;
        let origin = crate::frames::frame_access_origin(self.page, shared)?;
        if let Some(anc) = crate::frames::ancestor_page(id) {
            // The parent / top document (or a sibling frame's), reached
            // while this frame runs detached from it.
            if crate::frames::frame_access_origin(anc, shared).as_ref() != Some(&origin) {
                return None;
            }
            anc.script.dom_dirty = true;
            return Some(anc);
        }
        let own = self.page.frame_id;
        let child = if crate::frames::find_frame_page_mut(self.page, id).is_some() {
            crate::frames::find_frame_page_mut(self.page, id)?
        } else {
            // A frame below this document running detached right now (its
            // realm shares the agent of the script calling here).
            crate::frames::detached_page(id).filter(|p| p.frame_id != own)?
        };
        if crate::frames::frame_access_origin(child, shared).as_ref() != Some(&origin) {
            return None;
        }
        // The caller may change it: restyle the frame on the next sync.
        child.script.dom_dirty = true;
        Some(child)
    }

    fn navigate_form_request(&mut self, form: NodeId, submitter: Option<NodeId>, request: Option<Request>) {
        let Some(request) = request else { return };
        if self.page.refuses_local(&request.url) {
            return;
        }
        // The data is on its way: the document holds it no longer.
        self.page.doc.forget_user_entries(form);
        let doc = &self.page.doc;
        let target = submitter.and_then(|node| doc.attr(node, "formtarget")).or_else(|| doc.attr(form, "target")).filter(|name| !name.is_empty()).map(str::to_owned);
        let rel = doc.attr(form, "rel").unwrap_or("").to_owned();
        if let Some(name) = target.as_deref().filter(|name| !name.starts_with('_')) {
            // An iframe of this document first: it may have no frame yet.
            let child = doc.descendants(Document::ROOT).find(|&node| {
                matches!(doc.tag(node), Some("iframe" | "frame")) && doc.attr(node, "name") == Some(name)
            }).filter(|_| self.page.frame_name.as_deref() != Some(name));
            if let Some(node) = child {
                if self.ensure_frame(node).is_some() {
                    self.engine.load_frame_request(self.page, node, request);
                }
                return;
            }
            // The lookup links and `window.open` use. A form asking for no
            // opener still reaches a popup, but no other frame.
            let found = if !rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("noopener") || t.eq_ignore_ascii_case("noreferrer")) {
                self.frame_named_target(name)
            } else {
                self.engine.frames.borrow().named_aux(name).filter(|_| !self.page.frame_sandboxed)
            };
            match found {
                Some(id) if id == self.page.frame_id => {
                    self.page.script.pending_navigation = Some(PendingNavigation { request, replace: false, reload_srcdoc: false });
                    return;
                }
                Some(id) => {
                    if rabbithole_script::allowed_by_sandboxing(self, id) { self.load_aux_request(id, request); }
                    return;
                }
                None => {}
            }
        }
        // `_parent` and `_top`: a frame ancestor (a popup is its own top).
        if let Some(lower) = target.as_deref().map(str::to_ascii_lowercase).filter(|t| t == "_parent" || t == "_top") {
            let own = self.page.frame_id;
            let mut id = own;
            for _ in 0..32 {
                let Some(parent) = self.frame_parent(id) else { break };
                id = parent;
                if lower == "_parent" { break; }
            }
            if id != own {
                if rabbithole_script::allowed_by_sandboxing(self, id) { self.load_aux_request(id, request); }
                return;
            }
        }
        // A new popup: `_blank`, or a name nothing answers to. Without
        // `rel=opener`, `_blank` forms open with no opener.
        let blank = target.as_deref().is_some_and(|name| name.eq_ignore_ascii_case("_blank"));
        let fresh = blank || target.as_deref().is_some_and(|name| !name.starts_with('_'));
        if fresh && self.page.frame_sandbox_flags & rabbithole_script::SANDBOX_NO_POPUPS != 0 {
            return;
        }
        if fresh && self.engine.aux_windows && !self.engine.has_remote_parent() {
            let has = |token: &str| rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case(token));
            let noopener = has("noopener") || has("noreferrer") || (blank && !has("opener"));
            let name = if blank { "" } else { target.as_deref().unwrap_or("") };
            if let Some(id) = self.engine.create_aux_frame(self.page, name, (!noopener).then_some(self.page.frame_id), &Default::default()) {
                self.load_aux_request(id, request);
                return;
            }
        }
        self.page.script.pending_navigation = Some(PendingNavigation { request, replace: false, reload_srcdoc: false });
    }

    fn with_frame_layout<T>(&mut self, frame: Option<u64>, read: impl FnOnce(&Page) -> Option<T>) -> Option<T> {
        self.with_frame_layout_mut(frame, |page| read(page))
    }

    pub(crate) fn with_frame_layout_mut<T>(&mut self, frame: Option<u64>, read: impl FnOnce(&mut Page) -> Option<T>) -> Option<T> {
        let Some(id) = frame.filter(|&id| id != self.page.frame_id) else {
            self.ensure_layout();
            return read(self.page);
        };
        self.ensure_layout();
        self.engine.update_frame_viewport(self.page, id);
        let origin = crate::frames::page_origin(self.page);
        if let Some(anc) = crate::frames::ancestor_page(id) {
            if crate::frames::page_origin(anc) != origin { return None; }
            self.engine.flush_layout(anc);
            return read(anc);
        }
        let child = crate::frames::find_frame_page_mut(self.page, id)?;
        if crate::frames::page_origin(child) != origin { return None; }
        self.engine.flush_layout(child);
        read(child)
    }

    fn custom_property(
        page: &Page,
        node: NodeId,
        pseudo: Option<rabbithole_css::PseudoElement>,
        name: &str,
    ) -> Option<Vec<rabbithole_css::Token>> {
        // (An animated unregistered property has been through the cascade.)
        if pseudo.is_none() && page.incr.style_engine().is_some_and(|s| s.registrations().contains_key(name)) {
            if let Some(tokens) = page.styles.get(node).and_then(|s| s.registered_value(name)) {
                return Some(tokens.to_vec());
            }
        }
        let style = page.incr.style_engine()?;
        match pseudo {
            Some(pseudo) => style.pseudo_custom_property(node, pseudo, name),
            None => style.custom_property(node, name),
        }
    }
}

/// What a document with the serialized origin `origin` may see of one of
/// its requests (times in ms since `clock`).
fn resource_timing_record(e: rabbithole_net::TimingEvent, origin: &str, clock: std::time::Instant) -> rabbithole_script::ResourceTiming {
    let ms = |at: std::time::Instant| at.saturating_duration_since(clock).as_secs_f64() * 1000.0;
    let readable = e.cors_same_origin(origin);
    let detail = (e.status != 0 && e.timing_allowed(origin)).then(|| rabbithole_script::TimingDetail {
        redirected: e.redirected,
        body_size: e.content_length.unwrap_or(0),
        content_encoding: e.content_encoding.clone(),
    });
    rabbithole_script::ResourceTiming {
        name: e.request_url.to_string(),
        initiator_type: if e.beacon { "beacon" } else { match e.dest {
            rabbithole_net::Destination::Image => "img",
            rabbithole_net::Destination::Style => "link",
            rabbithole_net::Destination::Script => "script",
            rabbithole_net::Destination::Font => "css",
            rabbithole_net::Destination::IFrame => "iframe",
            rabbithole_net::Destination::Frame => "frame",
            rabbithole_net::Destination::Audio => "audio",
            rabbithole_net::Destination::Video => "video",
            _ => "other",
        } },
        render_blocking: e.render_blocking,
        start_ms: ms(e.started),
        response_ms: ms(e.response_at),
        status: if readable { e.status } else { 0 },
        content_type: if readable { e.content_type } else { String::new() },
        detail,
    }
}

impl HostEnv for EngineEnv<'_> {
    fn pointer_active(&mut self, frame: Option<u64>, id: i32) -> bool {
        let page = match frame {
            Some(frame) if frame != self.page.frame_id => self.scriptable_frame_page(frame),
            _ => Some(&mut *self.page),
        };
        id == 1 || page.is_some_and(|page| page.pointer.touch.pointer_active(id))
    }

    fn pending_pointer_capture(&mut self, frame: Option<u64>, id: i32) -> Option<NodeId> {
        let page = match frame {
            Some(id) if id != self.page.frame_id => self.scriptable_frame_page(id)?,
            _ => &mut *self.page,
        };
        match page.pointer.touch.parked(id) {
            Some(finger) => finger.pending.filter(|&node| page.doc.is_connected(node)),
            None => page.doc.pending_pointer_capture(),
        }
    }

    fn set_pointer_capture(&mut self, frame: Option<u64>, id: i32, node: NodeId) {
        let page = match frame {
            Some(id) if id != self.page.frame_id => self.scriptable_frame_page(id),
            _ => Some(&mut *self.page),
        };
        let Some(page) = page else { return };
        if let Some(finger) = page.pointer.touch.parked(id) {
            if !finger.pointer_cancelled {
                finger.pending = Some(node);
            }
        } else if page.pointer.pressed || page.pointer.touch.pointer_active_any() {
            page.doc.set_pending_pointer_capture(Some(node));
        }
    }

    fn release_pointer_capture(&mut self, frame: Option<u64>, id: i32, node: NodeId) {
        let page = match frame {
            Some(id) if id != self.page.frame_id => self.scriptable_frame_page(id),
            _ => Some(&mut *self.page),
        };
        let Some(page) = page else { return };
        if let Some(finger) = page.pointer.touch.parked(id) {
            finger.pending = finger.pending.filter(|&pending| pending != node);
        } else if page.doc.pending_pointer_capture() == Some(node) {
            page.doc.set_pending_pointer_capture(None);
        }
    }

    fn indexed_db_registry(&self) -> Option<rabbithole_script::IndexedDbRegistry> {
        Some(self.engine.indexed_db.clone())
    }
    fn service_worker_client(&self) -> Option<rabbithole_script::ServiceWorkerClient> { self.page.script.service_worker_client.clone() }
    fn service_worker_registry(&self) -> Option<rabbithole_script::ServiceWorkerRegistry> {
        Some(self.engine.service_workers.clone())
    }
    fn doc(&mut self) -> &mut Document {
        &mut self.page.doc
    }
    fn document_url(&self) -> Url {
        self.page.url.clone()
    }
    fn referrer_policy(&self) -> rabbithole_net::ReferrerPolicy { self.page.referrer_policy }
    fn document_referrer(&self) -> String { self.page.referrer.clone() }
    fn frame_referrer(&mut self, id: u64) -> Option<String> {
        if id == self.page.frame_id {
            return Some(self.page.referrer.clone());
        }
        self.scriptable_frame_page(id).map(|page| page.referrer.clone())
    }
    fn csp_headers(&self) -> Vec<(String, bool)> { self.page.csp_headers.clone() }
    fn reporting_endpoints(&self) -> Vec<(String, String)> { self.page.reporting_endpoints.clone() }
    fn document_is_complete(&self) -> bool { self.page.script.load_complete }
    fn document_is_interactive(&self) -> bool { self.page.script.waiting_for_load }
    fn security_origin(&self) -> String { crate::frames::serialize_origin(&crate::frames::page_origin(self.page)) }
    fn linked_sheet(&mut self, frame: Option<u64>, node: NodeId) -> rabbithole_script::LinkedSheet {
        use rabbithole_script::LinkedSheet;
        let loader = &self.engine.loader;
        let (load_stylesheets, caches) = (loader.load_stylesheets, loader.caches.clone());
        let page = match frame {
            None => &*self.page,
            Some(id) => match self.scriptable_frame_page(id) {
                Some(page) => &*page,
                None => return LinkedSheet::NotLoaded,
            },
        };
        let doc = &page.doc;
        if !doc.is_element(node, "link") || doc.blocked_sheets.contains(&node) || !doc.attr(node, "rel").is_some_and(|rel| rel.split_ascii_whitespace().any(|r| r.eq_ignore_ascii_case("stylesheet"))) {
            return LinkedSheet::NotLoaded;
        }
        let Some(url) = doc.attr(node, "href").and_then(|href| page.base_url.join(href)) else { return LinkedSheet::NotLoaded };
        if !load_stylesheets {
            return LinkedSheet::Text("".into());
        }
        if url.scheme == "file" && !page.local_files {
            return LinkedSheet::NotLoaded;
        }
        let origin = crate::frames::serialize_origin(&crate::frames::page_origin(page));
        let cors = crate::link_cors(&url, doc.attr(node, "crossorigin"));
        let key = crate::page_css_key(page, &url, cors);
        let held = || page.script.linked_sheets.get(&node).filter(|(k, _)| *k == key).map(|(_, sheet)| sheet.clone());
        let Some(sheet) = caches.lock().unwrap().css.get(&key).cloned().or_else(held) else { return LinkedSheet::NotLoaded };
        // A failed load leaves a sheet without rules, opaque unless the link
        // names the document's own origin.
        if sheet.failed {
            return if url.scheme == "data" || url.origin() == origin { LinkedSheet::Text("".into()) } else { LinkedSheet::NotReadable };
        }
        let readable = sheet.readable_by(&url, cors, &origin, page.local_files);
        // A sheet refused by its integrity metadata is not used at all.
        if let Some(meta) = doc.attr(node, "integrity").filter(|m| !m.trim().is_empty()) {
            if sheet.integrity(meta, readable) != Some(true) {
                return LinkedSheet::NotLoaded;
            }
        }
        if !readable {
            return LinkedSheet::NotReadable;
        }
        LinkedSheet::Text(sheet.applicable(doc.quirks_mode == rabbithole_dom::QuirksMode::Quirks, &origin).unwrap_or_else(|| "".into()))
    }
    fn imported_sheet(&mut self, frame: Option<u64>, node: NodeId, url: &str, modifiers: &rabbithole_css::UrlModifiers, source: &str) -> rabbithole_script::LinkedSheet {
        use rabbithole_script::LinkedSheet;
        let loader = &self.engine.loader;
        let (load_stylesheets, caches) = (loader.load_stylesheets, loader.caches.clone());
        let page = match frame {
            None => &*self.page,
            Some(id) => match self.scriptable_frame_page(id) {
                Some(page) => &*page,
                None => return LinkedSheet::NotLoaded,
            },
        };
        let Some(url) = Url::parse_absolute(url) else { return LinkedSheet::NotLoaded };
        let origin = crate::frames::serialize_origin(&crate::frames::page_origin(page));
        let source = Url::parse_absolute(source);
        let document = page.srcdoc.as_ref().map_or(&page.url, |s| &s.fallback_base);
        let request = crate::CssRequest::import(url.clone(), source.as_ref().unwrap_or(document), Some(modifiers), false);
        // Keep opaque imports closed without probing another document's cache.
        let foreign = !matches!(url.scheme.as_str(), "data" | "file") && url.origin() != origin;
        if foreign && request.cors.is_none() {
            return LinkedSheet::NotReadable;
        }
        if page.doc.blocked_sheets.contains(&node) || url.scheme == "file" && !page.local_files {
            return LinkedSheet::NotLoaded;
        }
        if !load_stylesheets {
            return LinkedSheet::Text("".into());
        }
        let sheet = caches.lock().unwrap().css.get(&request.key(&origin)).cloned();
        match sheet {
            None => LinkedSheet::NotLoaded,
            Some(sheet) if sheet.failed && foreign => LinkedSheet::NotReadable,
            Some(sheet) if sheet.failed => LinkedSheet::Text("".into()),
            Some(sheet) if !sheet.readable_by(&url, request.cors, &origin, page.local_files) => LinkedSheet::NotReadable,
            Some(sheet) => LinkedSheet::Text(sheet.applicable(page.doc.quirks_mode == rabbithole_dom::QuirksMode::Quirks, &origin).unwrap_or_else(|| "".into())),
        }
    }
    fn opaque_origin(&self) -> bool { self.page.frame_origin_sandboxed }
    fn author_scripts_disabled(&self) -> bool { self.page.frame_scripts_disabled }
    fn storage_denied(&self) -> bool { crate::frames::storage_origin(self.page).is_none() }
    fn origin_identity(&self) -> String { crate::frames::page_origin(self.page) }
    fn sandbox_flags(&self) -> u32 { self.page.frame_sandbox_flags }
    fn cross_origin_to_top(&self) -> bool {
        // (The ancestors' origins, nearest first; none for a top-level document.)
        let own = crate::frames::page_origin(self.page);
        self.page.frame_ancestor_origins.last().is_some_and(|top| crate::frames::is_opaque_origin(&own) || *top != own)
    }
    fn sandboxed(&self) -> bool { self.page.frame_sandboxed }
    fn has_transient_activation(&self) -> bool {
        self.page.user_activation_active()
    }
    fn frame_cross_origin(&mut self, id: u64) -> bool {
        id != self.page.frame_id && self.scriptable_frame_page_exists(id) && self.scriptable_frame_page(id).is_none()
    }
    fn window_context(&self) -> Option<rabbithole_script::WindowContext> {
        if self.page.frame_depth == 0 && !self.engine.has_remote_parent() { self.engine.window_context.clone() } else { None }
    }
    fn base_url(&self) -> Url {
        // The document base URL follows the current `<base href>` (scripts
        // add and change it); only the head is searched, which is where
        // base elements live in practice and keeps this cheap.
        let doc = &self.page.doc;
        let inherited = if self.page.url.scheme == "about" {
            doc.fallback_base.as_deref().and_then(Url::parse_absolute)
        } else {
            None
        };
        if let Some(head) = doc.head() {
            if let Some(b) = doc.children(head).find(|&c| doc.is_element(c, "base") && doc.attr(c, "href").is_some()) {
                // (An about:blank or srcdoc document resolves it against its
                // fallback base URL, its creator's; data: and javascript:
                // base URLs are ignored.)
                let fallback = inherited.as_ref().unwrap_or(&self.page.url);
                if let Some(u) = doc.attr(b, "href").and_then(|h| fallback.join(h.trim())).filter(|u| !matches!(u.scheme.as_str(), "data" | "javascript")) {
                    return u;
                }
            }
        }
        inherited.unwrap_or_else(|| self.page.base_url.clone())
    }
    fn mark_dom_dirty(&mut self) {
        self.page.script.dom_dirty = true;
        self.engine.retire_detached_frames(self.page);
        if self.engine.shared_frame_agents && !self.page.frames.children.is_empty() {
            self.engine.frames.borrow_mut().forget_disconnected_focus(self.page.frame_id, &self.page.doc);
        }
    }
    fn retire_detached_frames(&mut self, owner_frame: Option<u64>) {
        let engine = self.engine;
        if let Some(owner) = owner_frame.filter(|&owner| owner != self.page.frame_id) {
            if let Some(owner_page) = self.scriptable_frame_page(owner) {
                engine.retire_detached_frames(owner_page);
            }
        } else {
            engine.retire_detached_frames(self.page);
        }
    }
    fn font_loads_pending(&mut self) -> bool {
        // Install what arrived meanwhile (scripts poll this while waiting).
        if self.page.resources_in_flight() {
            self.engine.poll_resources(self.page);
        }
        self.page.resources_in_flight()
    }
    fn load_font_families(&mut self, families: Vec<String>) {
        let fresh = families.into_iter().filter(|f| self.page.resources.requested.insert(f.clone())).count();
        if fresh > 0 {
            self.engine.flush_style(self.page);
            self.engine.load_added_fonts(self.page, true);
        }
    }
    fn web_animations(&mut self, registry: &rabbithole_script::WebAnimations) {
        if !self.page.anim.script.as_ref().is_some_and(|r| Rc::ptr_eq(r, registry)) {
            self.page.anim.script = Some(registry.clone());
        }
    }
    fn web_animation_style(&mut self, node: NodeId, order: u64) -> Option<Rc<ComputedStyle>> {
        self.ensure_layout();
        self.engine.script_animation_style(self.page, node, order)
    }
    fn css_animations(&mut self) -> Vec<rabbithole_script::CssAnimationInfo> {
        if self.page.script.dom_dirty {
            // Style changes start and stop CSS animations.
            let t = std::time::Instant::now();
            self.engine.flush_style(self.page);
            rabbithole_script::exclude_from_watchdog(t.elapsed());
        }
        self.engine.css_animation_infos(self.page)
    }
    fn css_animation(&mut self, id: u64) -> Option<rabbithole_script::CssAnimationInfo> {
        self.engine.css_animation_info(self.page, id)
    }
    fn set_css_animation(&mut self, id: u64, start: Option<f64>, hold: Option<f64>, rate: f64) {
        self.set_css_animation_at(id, start, hold, rate, self.now_ms());
    }
    fn set_css_animation_at(&mut self, id: u64, start: Option<f64>, hold: Option<f64>, rate: f64, sample_ms: f64) {
        if self.engine.set_css_animation(self.page, id, start, hold, rate, sample_ms) {
            self.page.script.dom_dirty = true;
        }
    }
    fn caret_position(&mut self, x: f32, y: f32) -> Option<(NodeId, usize)> {
        self.ensure_layout();
        let fonts = self.page.fonts.clone();
        let (sx, sy) = self.page.page_scroll;
        self.page.position_at(&fonts, x + sx, y + sy).map(|p| (p.node, p.offset))
    }
    fn selection_text(&mut self) -> Option<String> {
        self.ensure_layout();
        let fonts = self.page.fonts.clone();
        Some(self.page.selection_text(&fonts))
    }
    fn record_remembered_sizes(&mut self) {
        // Last remembered sizes (CSS Sizing 4 §6.3), at the rendering step.
        if !self.page.styles.any_cis_auto && self.page.doc.remembered_sizes.is_empty() {
            return;
        }
        self.ensure_layout();
        let page = &mut *self.page;
        let has_auto = |s: &rabbithole_style::ComputedStyle| s.contain_intrinsic_width_auto || s.contain_intrinsic_height_auto;
        let mut map = std::mem::take(&mut page.doc.remembered_sizes);
        let styles = &page.styles;
        let doc = &page.doc;
        let before = map.clone();
        map.retain(|&n, _| doc.is_connected(n) && styles.get(n).is_some_and(|s| has_auto(s)));
        for node in 0..styles.styles.len() {
            let Some(style) = styles.styles[node].as_ref().filter(|s| has_auto(s)) else { continue };
            if style.content_visibility_hidden {
                continue;
            }
            let Some(b) = page.layout.box_of(doc, node) else { continue };
            let (mut w, mut h) = (b.content_rect.w, b.content_rect.h);
            if b.style.layout_transposed || page.layout.box_turned(doc, node) {
                std::mem::swap(&mut w, &mut h);
            }
            // (The element's own style is physical.)
            let (auto_w, auto_h) = (style.contain_intrinsic_width_auto, style.contain_intrinsic_height_auto);
            let mut e = map.get(&node).copied().unwrap_or((None, None));
            e.0 = if auto_w { Some(w) } else { None };
            e.1 = if auto_h { Some(h) } else { None };
            if e == (None, None) {
                map.remove(&node);
            } else {
                map.insert(node, e);
            }
        }
        let changed = map != before;
        page.doc.remembered_sizes = map;
        if changed {
            page.script.dom_dirty = true;
        }
    }
    fn view_transition(&mut self, op: &str) -> Result<bool, String> {
        match op {
            "capture-old" => self.engine.vt_capture_old(self.page).map(|()| false),
            "capture-new" => self.engine.vt_capture_new(self.page).map(|()| false),
            "running" => self.engine.vt_running(self.page),
            "end" | "skip" => {
                self.engine.vt_end(self.page);
                Ok(false)
            }
            _ => Err(format!("TypeError: unknown view transition operation {op}")),
        }
    }
    fn rendered_stamp(&mut self) -> Option<u64> {
        self.ensure_layout();
        let incr = &self.page.incr;
        let s = &incr.stats;
        // (Any change of a style or a box makes layout run, any other change
        // of the painting builds the display list again.)
        (incr.layout_current() && !incr.dl_dirty).then_some(s.layout_full + s.layout_incremental + s.display_lists)
    }
    fn ensure_layout(&mut self) {
        if self.page.frame_depth > 0 {
            self.sync_frame_viewport();
        }
        if self.page.anim.script.is_some() && self.engine.sync_script_animations(self.page) {
            self.page.script.dom_dirty = true;
        }
        // A CSS animation can damage layout without a DOM mutation.
        // Geometry reads in this frame must already see its new boxes.
        if self.page.script.dom_dirty || !self.page.incr.layout_current() {
            self.page.script.dom_dirty = false;
            let t = std::time::Instant::now();
            // Style + layout only; the display list waits for paint.
            self.engine.flush_layout(self.page);
            // Elements styled for the first time get their script effects.
            if self.page.anim.script.is_some() && self.engine.sync_script_animations(self.page) {
                self.engine.flush_layout(self.page);
            }
            // The browser's own work does not count against the script.
            rabbithole_script::exclude_from_watchdog(t.elapsed());
            if std::env::var_os("RH_DEBUG_SCRIPTS").is_some() {
                eprintln!("[layout] forced restyle+layout {:?}", t.elapsed());
            }
        }
        // A selection or focus change makes elements relevant at once.
        if self.page.incr.has_content_auto && self.engine.content_relevancy_stale(self.page) {
            self.engine.update_content_relevancy(self.page);
        }
    }
    fn node_rect(&mut self, node: NodeId) -> Option<Rect> {
        self.layout_for_geometry(node);
        let r = self.page.layout_rect_of(node);
        // A box broken across columns has its unfragmented size here.
        r.map(|r| self.page.layout.unfragmented_rect(&self.page.doc, node).unwrap_or(r))
    }
    fn node_fragments_size(&mut self, node: NodeId) -> Option<(f32, f32)> {
        self.ensure_layout();
        let rects = self.page.layout.fragment_rects(&self.page.doc, node)?;
        let union = rects.into_iter().reduce(|a, b| a.union(&b))?;
        Some((union.w, union.h))
    }
    fn svg_image_size(&mut self, node: NodeId) -> Option<(f32, f32)> {
        self.ensure_layout();
        let page = &self.page;
        let doc = &page.doc;
        if let Some(root) = doc.ancestor_or_self(node, |id| page.incr.svg_trees.contains_key(&id)) {
            let svg = page.incr.svg_trees.get(&root)?;
            if let (Some(tree), Some(layout)) = (&svg.tree, page.layout.box_of(doc, root)) {
                let zoom = page.styles.get(root).map_or(1.0, |s| s.effective_zoom);
                if svg.kind.resized(layout.content_rect, zoom).is_none() {
                    return tree.image_size(node);
                }
            }
        }
        let viewport = rabbithole_svg::element_viewport(doc, node, |root| {
            let content = page.layout.box_of(doc, root)?.content_rect;
            let zoom = page.styles.get(root)?.effective_zoom;
            Some((content.w / zoom, content.h / zoom))
        });
        rabbithole_svg::data_image_size(doc, node, page.styles.get(node)?, viewport)
    }
    fn svg_text_metrics(&mut self, node: NodeId, range: std::ops::Range<usize>, point: Option<rabbithole_gfx::Point>)
        -> Option<rabbithole_gfx::font::SvgTextMetrics>
    {
        self.ensure_layout();
        let page = &self.page;
        let root = page.doc.ancestor_or_self(node, |id| page.incr.svg_trees.contains_key(&id))?;
        let svg = page.incr.svg_trees.get(&root)?;
        // Content skipped by `content-visibility` has no box. Its text is
        // still measured, from the tree the last layout produced, so that a
        // forced query agrees with the one made once it is visible.
        let zoom = page.styles.get(root).map_or(1.0, |style| style.effective_zoom);
        let resized = page.layout.box_of(&page.doc, root)
            .and_then(|b| svg.kind.resized(b.content_rect, zoom));
        // As for hit testing, a script can query the new geometry before
        // the next paint. Do not mark the previous raster as up to date.
        let fresh;
        let tree = match &svg.tree {
            Some(tree) if resized.is_none() => tree.as_ref(),
            _ => {
                let viewport = resized.unwrap_or(svg.kind).viewport();
                fresh = crate::build_inline_svg(&page.doc, &page.styles, root, viewport, None)?;
                &fresh
            }
        };
        tree.measure_text(&page.fonts, &page.doc, node, range, point)
    }
    fn svg_viewport(&mut self, node: NodeId) -> Option<(f32, f32)> {
        self.ensure_layout();
        let page = &self.page;
        // A hidden ancestor suppresses the used value. The ancestor box
        // alone is not the geometry of the element.
        page.layout_rect_of(node)?;
        rabbithole_svg::element_viewport(&page.doc, node, |root| {
            let content = page.layout.box_of(&page.doc, root)?.content_rect;
            Some((content.w, content.h))
        })
    }
    fn pseudo_box(&mut self, node: NodeId, pseudo: rabbithole_css::PseudoElement) -> Option<rabbithole_script::PseudoBox> {
        self.ensure_layout();
        let (b, rect) = self.page.layout.pseudo_box(node, pseudo).filter(|(b, _)| b.kind != rabbithole_layout::BoxKind::Inline)?;
        let (margin, padding) = crate::geometry::box_edges(b);
        Some(rabbithole_script::PseudoBox { rect, margin, padding })
    }
    fn geometry(
        &mut self,
        from: rabbithole_script::geometry::Node,
        to: Option<rabbithole_script::geometry::Node>,
        points: Option<&[[f64; 2]]>,
    ) -> Result<Vec<[f64; 2]>, rabbithole_script::geometry::Error> {
        crate::geometry::convert(self, from, to, points)
    }
    fn has_offset_box(&mut self, frame: Option<u64>, node: NodeId) -> bool {
        self.with_frame_layout(frame, |page| {
            Some(page.layout_rect_of(node).is_some()
                || (page.styles.get(node).is_some_and(|s| s.display == rabbithole_style::Display::Inline)
                    && page.layout.has_inline_box(&page.doc, node)))
        }).unwrap_or(false)
    }
    fn first_inline_box(&mut self, node: NodeId) -> Option<Rect> {
        self.ensure_layout();
        self.page.layout.first_inline_box(&self.page.doc, node)
    }
    fn offset_adjustment(&mut self, frame: Option<u64>, node: NodeId, parent: Option<NodeId>) -> (f32, f32) {
        self.with_frame_layout(frame, |page| {
            if page.scroll_offsets.is_empty() && page.styles.get(node).is_none_or(|s| s.position != rabbithole_style::Position::Sticky) {
                return Some((0.0, 0.0));
            }
            Some(page.layout.offset_adjustment(&page.doc, &page.styles, node, parent, page.page_scroll))
        }).unwrap_or_default()
    }
    fn range_client_rects(&mut self, frame: Option<u64>, start: rabbithole_dom::BoundaryPoint, end: rabbithole_dom::BoundaryPoint) -> Vec<Rect> {
        self.with_frame_layout(frame, |page| Some(page.range_client_rects(start, end))).unwrap_or_default()
    }
    fn node_client_rects(&mut self, node: NodeId) -> Vec<Rect> {
        self.layout_for_geometry(node);
        self.page.client_rects_of(node)
    }
    fn node_client_rect(&mut self, node: NodeId) -> Option<Rect> {
        self.layout_for_geometry(node);
        self.page.client_rect_of(node)
    }
    fn elements_from_point(&mut self, x: f32, y: f32) -> Option<Vec<NodeId>> {
        self.ensure_layout();
        let t = std::time::Instant::now();
        self.engine.flush_display_list(self.page);
        rabbithole_script::exclude_from_watchdog(t.elapsed());
        if x < 0.0 || y < 0.0 || x > self.page.viewport.width || y > self.page.viewport.height {
            return Some(Vec::new());
        }
        Some(self.page.nodes_at_viewport(x, y))
    }
    fn ex_height(&mut self, node: NodeId) -> Option<f32> {
        let s = self.computed_style(node)?;
        let _fonts = rabbithole_style::values::scope_unit_fonts(Some(self.page.fonts.clone()), rabbithole_style::values::font_unit_skip(&self.page.styles.font_faces));
        Some(rabbithole_style::values::font_units(&s).1 * s.computed_font_size())
    }
    fn write_edit_clipboard(&mut self, text: String, html: Option<String>) {
        let mut clipboard = self.engine.edit_clipboard.borrow_mut();
        clipboard.text = text;
        clipboard.html = html;
    }
    fn copy_to_system(&mut self, text: &str) {
        self.engine.edit_clipboard.borrow_mut().script_copy = Some(text.to_string());
    }
    fn read_edit_clipboard(&mut self) -> Option<(String, Option<String>)> {
        let clipboard = self.engine.edit_clipboard.borrow();
        Some((clipboard.text.clone(), clipboard.html.clone()))
    }
    fn author_white_space(&mut self, frame: Option<u64>, node: NodeId) -> bool {
        let read = |page: &Page| {
            let se = page.incr.style_engine()?;
            let opts = rabbithole_style::StyleOptions {
                state: &page.state, resolve_url: &crate::resolve_url, document_base: &page.base_url.to_string(),
            };
            Some(se.author_white_space(&page.doc, &opts, &page.styles, node))
        };
        if frame.is_none() {
            self.engine.flush_style(self.page);
            return read(self.page).unwrap_or(false);
        }
        self.with_frame_layout(frame, read).unwrap_or(false)
    }
    fn style_chain_without_flush(&mut self, node: NodeId) -> Option<Vec<(NodeId, Rc<ComputedStyle>)>> {
        // (Clean styles are read from the last flush.)
        if !self.page.script.dom_dirty || self.page.anim.script.is_some() {
            return None;
        }
        self.engine.style_chain_without_flush(self.page, node)
    }
    fn computed_style(&mut self, node: NodeId) -> Option<Rc<ComputedStyle>> {
        if self.page.frame_depth > 0 {
            self.sync_frame_viewport();
        }
        let r = if self.page.script.dom_dirty {
            // Scripts often interleave style writes and reads. Flush the
            // pending styles and measure layout only when required.
            let t = std::time::Instant::now();
            let r = self.engine.computed_style_now(self.page, node);
            rabbithole_script::exclude_from_watchdog(t.elapsed());
            if std::env::var_os("RH_DEBUG_SCRIPTS").is_some() {
                eprintln!("[layout] style_chain {:?}", t.elapsed());
            }
            r
        } else {
            None
        };
        if self.page.anim.script.is_some() && self.engine.sync_script_animations(self.page) {
            // Animated styles are patched in place; layout follows at the
            // next geometry query or paint.
            self.page.script.dom_dirty = true;
            return self.page.styles.get(node).cloned().or(r);
        }
        if r.is_some() {
            return r;
        }
        self.page.styles.get(node).cloned().or_else(|| self.engine.unrendered_style(self.page, node))
    }
    fn computed_custom_property(&mut self, node: NodeId, pseudo: Option<rabbithole_css::PseudoElement>, name: &str) -> Option<Vec<rabbithole_css::Token>> {
        self.engine.flush_computed_style(self.page);
        if self.page.anim.script.is_some() && self.engine.sync_script_animations(self.page) {
            self.page.script.dom_dirty = true;
        }
        if pseudo.is_none() && self.page.doc.element(node).is_some() && self.page.styles.get(node).is_none() {
            // Inside a `display: none` subtree: computed from the chain.
            let page = &*self.page;
            if let Some(se) = page.incr.style_engine() {
                let opts = rabbithole_style::StyleOptions {
                    state: &page.state, resolve_url: &crate::resolve_url, document_base: &page.base_url.to_string(),
                };
                if let Some(value) = se.unrendered_custom_property(&page.doc, &opts, &page.styles, node, name) {
                    return value;
                }
            }
        }
        Self::custom_property(self.page, node, pseudo, name)
    }
    fn computed_custom_property_names(&mut self, node: NodeId, pseudo: Option<rabbithole_css::PseudoElement>) -> Vec<Rc<str>> {
        self.engine.flush_computed_style(self.page);
        self.page.incr.style_engine().map_or_else(Vec::new, |se| se.custom_property_names(node, pseudo))
    }
    fn computed_pseudo_style(&mut self, node: NodeId, pseudo: rabbithole_css::PseudoElement) -> Option<Rc<ComputedStyle>> {
        use rabbithole_css::PseudoElement::*;
        self.engine.flush_computed_style(self.page);
        // Script animations of pseudo-elements take effect on the read.
        if self.page.anim.script.is_some() && self.engine.sync_script_animations(self.page) {
            self.page.script.dom_dirty = true;
        }
        let styles = &self.page.styles;
        match pseudo {
            Carousel(c) => {
                // (States come from the last layout.)
                self.engine.flush_layout(self.page);
                let page = &*self.page;
                let se = page.incr.style_engine()?;
                let base = page.base_url.to_string();
                let opts = rabbithole_style::StyleOptions { state: &page.state, resolve_url: &crate::resolve_url, document_base: &base };
                se.carousel_computed(&page.doc, &opts, &page.styles, node, c.part, &page.carousel.states)
            }
            Placeholder | SliderThumb | ProgressValue | FileSelectorButton => styles.marker.get(node)?.clone(),
            Backdrop if self.page.doc.top_layer.contains(&node) => styles.marker.get(node)?.clone(),
            Selection | TargetText | SearchText | SpellingError | GrammarError | Highlight(_) => {
                let page = &*self.page;
                let se = page.incr.style_engine()?;
                // History is private: script sees every link as unvisited.
                let state = rabbithole_css::MatchState { visited: Default::default(), ..page.state.clone() };
                let opts = rabbithole_style::StyleOptions {
                    state: &state, resolve_url: &crate::resolve_url, document_base: &page.base_url.to_string(),
                };
                se.highlight_computed(&page.doc, &opts, &page.styles, node, pseudo)
            }
            ViewTransition(atom) => {
                if self.page.doc.html_element() != Some(node) {
                    return None;
                }
                // (A restyle since the last frame may have replaced them.)
                self.engine.vt_update_styles(self.page);
                let page = &*self.page;
                if let Some(active) = self.engine.vt_pseudo_style(page, atom) {
                    return Some(active);
                }
                let se = page.incr.style_engine()?;
                let opts = rabbithole_style::StyleOptions {
                    state: &page.state, resolve_url: &crate::resolve_url, document_base: &page.base_url.to_string(),
                };
                let mut style = se.view_transition_computed(&page.doc, &opts, &page.styles, node, atom)?;
                // While a transition runs, a part it does not have gets no
                // animation from the user agent.
                if page.anim.vt.is_some() && style.animations.iter().any(|a| a.name.starts_with("-ua-")) {
                    let animations = &mut Rc::make_mut(&mut style).animations;
                    animations.retain(|a| !a.name.starts_with("-ua-"));
                }
                Some(style)
            }
            Before | After | Backdrop => styles.pseudo(node, pseudo).cloned().or_else(|| {
                // No box: the style the rules give it all the same.
                let page = &*self.page;
                let se = page.incr.style_engine()?;
                let opts = rabbithole_style::StyleOptions {
                    state: &page.state, resolve_url: &crate::resolve_url, document_base: &page.base_url.to_string(),
                };
                se.pseudo_computed_without_box(&page.doc, &opts, &page.styles, node, pseudo)
            }),
            // An outside marker is a block container, though no rule says
            // so (CSS Lists 3 §3.1); it is painted beside its list item.
            Marker => {
                let mut style = styles.pseudo(node, pseudo)?.clone();
                let outside = styles.get(node).is_some_and(|s| s.list_style_position == rabbithole_style::ListStylePosition::Outside);
                if outside && style.display == rabbithole_style::Display::Inline {
                    Rc::make_mut(&mut style).display = rabbithole_style::Display::InlineBlock;
                }
                Some(style)
            }
            _ => styles.pseudo(node, pseudo).cloned(),
        }
    }
    fn anchor_style(&mut self, frame: Option<u64>, node: NodeId, pseudo: Option<rabbithole_css::PseudoElement>) -> Option<Rc<ComputedStyle>> {
        self.with_frame_layout(frame,|page| page.layout.resolved_anchor_styles.get(&(node,pseudo)).cloned())
    }
    fn used_grid_tracks(&mut self, node: NodeId, rows: bool) -> Option<Rc<rabbithole_style::UsedGridTrackList>> {
        self.ensure_layout();
        self.page.layout.used_grid_tracks(&self.page.doc, node, rows)
    }
    fn used_box_edges(&mut self, node: NodeId) -> Option<([f32; 4], [f32; 4])> {
        self.ensure_layout();
        let (b, _) = self.page.layout.box_in_document(&self.page.doc, node)?;
        Some(crate::geometry::box_edges(b))
    }
    fn scrollbar_space(&mut self, node: NodeId) -> (f32, f32) {
        if !rabbithole_layout::classic_scrollbars() {
            return (0.0, 0.0);
        }
        self.ensure_layout();
        if node == rabbithole_dom::Document::ROOT {
            return self.page.layout.root.scrollbar_space().1;
        }
        let edges = self.page.layout.box_in_document(&self.page.doc, node).map(|(b, _)| b.scrollbar_space().0);
        edges.map_or((0.0, 0.0), |[t, r, b, l]| (l + r, t + b))
    }
    fn element_scroll(&mut self, node: NodeId) -> Option<((f32, f32), (f32, f32))> {
        self.ensure_layout();
        self.engine.element_scroll(self.page, node)
    }
    fn element_scrollport(&mut self, node: NodeId) -> Option<(Rect, (f32, f32))> {
        self.ensure_layout();
        let (b, port, axes) = self.page.layout.scrollport(&self.page.doc, node)?;
        b.scroll_container.then(|| (port, axes.to_physical(b.scroll_offset)))
    }
    fn has_scrollable_region(&mut self, node: NodeId) -> bool {
        self.ensure_layout();
        let Some(b) = self.page.layout.box_of(&self.page.doc, node) else { return false };
        let (x, y) = b.user_scroll_axes();
        if !x && !y {
            return false;
        }
        let port = b.padding_rect();
        if x && b.scroll_width > port.w + 0.5 || y && b.scroll_height > port.h + 0.5 {
            return true;
        }
        // Negative margins can let a descendant extend a scroll range.
        let (w, h) = super::scrolling_area(b);
        x && w > port.w + 0.5 || y && h > port.h + 0.5
    }
    fn element_scroll_offset(&mut self, node: NodeId) -> Option<(f32, f32)> {
        self.ensure_layout();
        // Reading an offset applies a pending anchoring adjustment (CSS
        // Scroll Anchoring 1 §2.2); other forced layouts leave it for the
        // next rendering update, so that changes undone in the same task
        // move nothing.
        if !self.page.element_anchors.is_empty() {
            self.engine.settle_scroll_anchoring(self.page);
        }
        self.engine.read_element_offset(self.page, node)
    }
    fn set_element_scroll(&mut self, node: NodeId, x: f32, y: f32) -> bool {
        self.ensure_layout();
        if self.engine.script_element_scroll(self.page, node, x, y) {
            return false;
        }
        let t = std::time::Instant::now();
        let moved = self.engine.set_element_scroll(self.page, node, x, y);
        if moved {
            self.page.script.queue_element_scroll(&self.page.doc, node);
        }
        rabbithole_script::exclude_from_watchdog(t.elapsed());
        moved
    }
    fn document_scroll_size(&mut self) -> Option<(f32, f32)> {
        self.ensure_layout();
        let vp = self.page.viewport;
        let width = self.page.content_width().max(vp.width) + self.page.layout.scroll_left;
        Some((width, self.page.content_height().max(vp.height)))
    }
    fn viewport(&self) -> (f32, f32) {
        let vp = self.page.layout_viewport();
        (vp.width, vp.height)
    }
    fn device_pixel_ratio(&self) -> f32 {
        self.engine.device_pixel_ratio
    }
    fn color_scheme(&self) -> rabbithole_css::media::ColorScheme {
        self.page.color_scheme()
    }
    fn screen_size(&self) -> Option<(f32, f32)> {
        self.engine.screen_size.or_else(|| self.page.visual.phone.map(crate::PhoneViewport::screen_css))
    }
    fn fresh_viewport(&mut self) -> (f32, f32) {
        self.sync_frame_viewport();
        self.viewport()
    }
    fn manual_scroll_restoration(&self) -> bool {
        self.page.manual_scroll_restoration
    }
    fn set_manual_scroll_restoration(&mut self, manual: bool) {
        self.page.manual_scroll_restoration = manual;
    }
    fn inner_size(&mut self) -> (f32, f32) {
        let size = self.fresh_viewport();
        self.engine.inner_size(self.page, size)
    }
    fn layout_zoom(&self) -> f32 {
        if let Some(layout) = self.page.phone_layout() {
            return layout.zoom;
        }
        let top = self.engine.frames.borrow().parent(self.page.frame_id).is_none();
        self.engine.viewport_meta.filter(|_| top).unwrap_or(1.0)
    }
    fn visual_viewport(&self) -> (f32, f32, f32) {
        self.page.visual.state()
    }
    fn show_from(&mut self, x: f32, y: f32) -> (f32, f32) {
        self.page.show_from(x, y)
    }
    fn scroll(&self) -> (f32, f32) {
        self.page.page_scroll
    }
    fn set_scroll_relative(&mut self, by: bool) {
        self.page.scroll_by = by;
    }
    fn settle_content_relevancy(&mut self) {
        if self.page.incr.has_content_auto {
            self.ensure_layout();
        }
    }
    fn scroll_preview(&mut self, on: bool) {
        if on {
            self.page.scroll_preview = Some(Vec::new());
        } else {
            self.engine.end_scroll_preview(self.page);
        }
    }
    fn scroll_mark(&mut self) -> u64 {
        self.page.mark_scrolls()
    }
    fn scrolls_since(&self, mark: u64) -> Vec<u64> {
        self.page.scrolls_since(mark)
    }
    fn scroll_outcome(&self, serial: u64) -> Option<bool> {
        self.page.scroll_outcome(serial)
    }
    fn scrolled_into_view(&mut self, node: NodeId) {
        self.engine.target_scroll_markers(self.page, node);
    }
    fn set_scroll_behavior(&mut self, b: rabbithole_script::ScrollBehavior) {
        self.page.script_scroll_behavior = b;
    }
    fn scroll_settled(&mut self) -> (f32, f32) {
        self.ensure_layout();
        self.engine.settle_scroll_anchoring(self.page);
        if crate::snap::root_snap_type(self.page) != self.page.snap_root {
            self.engine.resnap_after_layout(self.page);
        }
        self.page.page_scroll
    }
    fn set_scroll(&mut self, x: f32, y: f32) {
        // Instant: scripts see the new position right away (clamped to the
        // scrollable area); the embedder follows `scroll_to`.
        self.ensure_layout();
        let (end_x, end_y) = self.page.viewport_scroll_end();
        let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
        let (x, y) = (clamp_scroll(finite(x), end_x), clamp_scroll(finite(y), end_y));
        let from = self.page.scroll_by.then_some(self.page.page_scroll);
        let (x, y) = self.engine.snap_position(self.page, None, (x, y), from);
        if self.engine.script_viewport_scroll(self.page, (x, y), from.is_some()) {
            return;
        }
        self.engine.set_instant_page_scroll(self.page, x, y);
        if let Some(from) = from {
            self.engine.viewport_scroll_motion(self.page, from);
        }
        self.page.requested_scroll = Some((x, y));
    }
    fn fetch(&mut self, mut req: Request) -> Result<Response, String> {
        self.stamp_client(&mut req);
        if self.page.refuses_local(&req.url) {
            return Err(rabbithole_net::local_refusal(&req.url));
        }
        if !req.url.is_http() && req.url.scheme != "data" && req.url.scheme != "file" {
            return Err(format!("unsupported scheme {}", req.url.scheme));
        }
        // Waiting for the network is not script time.
        let t = std::time::Instant::now();
        let r = self.page_fetcher().request(&req).map_err(|e| e.to_string());
        rabbithole_script::exclude_from_watchdog(t.elapsed());
        r
    }
    fn request_fetcher(&mut self, req: &mut Request) -> Option<rabbithole_net::Fetcher> {
        self.stamp_client(req);
        Some(self.page_fetcher())
    }
    fn detached_fetcher(&mut self) -> Option<rabbithole_net::Fetcher> {
        // Not this page's fetcher: no local files, no timing observer.
        let mut fetcher = self.engine.loader.fetcher.clone();
        fetcher.local_files = crate::page_files(false);
        fetcher.restrict_local_network(self.page.network_restrictions);
        fetcher.timing = None;
        Some(fetcher)
    }
    fn fetch_background(&mut self, mut req: Request) -> Option<std::sync::mpsc::Receiver<Result<Response, String>>> {
        self.stamp_client(&mut req);
        if !req.url.is_http() {
            return None;
        }
        let fetcher = self.page_fetcher();
        let (tx, rx) = rabbithole_net::wake::wake_channel(fetcher.signal.as_ref());
        std::thread::spawn(move || {
            let _ = tx.send(fetcher.request(&req).map_err(|e| e.to_string()));
        });
        Some(rx)
    }
    fn fetch_background_xhr(&mut self, mut req: Request) -> Option<std::sync::mpsc::Receiver<(std::time::Instant, Result<Response, String>)>> {
        self.stamp_client(&mut req);
        if !req.url.is_http() {
            return None;
        }
        let fetcher = self.page_fetcher();
        let (tx, rx) = rabbithole_net::wake::wake_channel(fetcher.signal.as_ref());
        std::thread::spawn(move || {
            let result = fetcher.request(&req).map_err(|error| error.to_string());
            let _ = tx.send((std::time::Instant::now(), result));
        });
        Some(rx)
    }
    fn fetch_background_stream(&mut self, mut req: Request) -> Option<std::sync::mpsc::Receiver<Result<rabbithole_net::fetch::ApiStreamResponse, rabbithole_net::fetch::FetchError>>> {
        self.stamp_client(&mut req);
        req.url.is_http().then(|| self.page_fetcher().fetch_api_stream_async(req))
    }
    fn media_fetcher(&mut self) -> Option<rabbithole_net::Fetcher> {
        Some(self.page_fetcher())
    }
    fn network_signal(&self) -> Option<rabbithole_net::wake::NetworkSignal> {
        self.engine.loader.fetcher.signal.clone()
    }
    fn client(&mut self) -> Initiator {
        self.page.client()
    }
    fn open_websocket(&mut self, url: Url, protocols: Vec<String>) -> Option<Result<rabbithole_net::WebSocket, String>> {
        let client = self.page.client();
        self.open_websocket_for(url, protocols, &client)
    }
    fn open_websocket_for(&mut self, url: Url, protocols: Vec<String>, client: &Initiator) -> Option<Result<rabbithole_net::WebSocket, String>> {
        Some(rabbithole_net::WebSocket::connect(&self.page_fetcher(), &url, &protocols, client, None))
    }
    fn open_event_source(&mut self, url: Url, with_credentials: bool) -> Option<Result<rabbithole_net::EventSource, String>> {
        let client = self.page.client();
        self.open_event_source_for(url, with_credentials, &client)
    }
    fn open_event_source_for(&mut self, url: Url, with_credentials: bool, client: &Initiator) -> Option<Result<rabbithole_net::EventSource, String>> {
        Some(rabbithole_net::EventSource::connect(&self.page_fetcher(), &url, with_credentials, Some(&self.page.url), client, None))
    }
    fn image_pixels(&mut self, node: NodeId, honor_orientation: bool) -> Option<(u32, u32, Vec<u8>)> {
        let img = self.canvas_image(node, honor_orientation)?;
        Some((img.width, img.height, img.pixels().to_vec()))
    }
    fn canvas_image(&mut self, node: NodeId, honor_orientation: bool) -> Option<std::sync::Arc<rabbithole_gfx::Image>> {
        // A display variant is decoded again at full size first.
        let img = self.engine.full_image_for_script(self.page, node)?;
        // Only images turned by their EXIF orientation look at the style.
        if let Some(raw) = img.unoriented.as_ref().filter(|_| honor_orientation) {
            if self.computed_style(node).is_some_and(|s| s.image_orientation_none) {
                return Some(raw.clone());
            }
        }
        Some(img)
    }
    fn image_readable(&mut self, node: NodeId, credentials: Option<bool>, video: Option<bool>) -> bool {
        let origin = self.security_origin();
        // (A dropped decode comes back first.) A video's frame answers for
        // its player (`video`), and without that answer is not readable; any
        // other picture answers for the response it was decoded from, and
        // unknown is not readable either.
        let Some(image) = self.engine.full_image_for_script(self.page, node) else { return false };
        if image.video_frame {
            return video == Some(true);
        }
        video != Some(false) && image.access.as_ref().is_some_and(|a| a.readable_by(&origin, credentials))
    }
    fn set_canvas_surface(&mut self, node: NodeId, surface: u32, width: u32, height: u32) -> bool {
        crate::present::canvas_surface_shown(self.page, node, surface, width, height);
        true
    }
    fn set_video_image(&mut self, node: NodeId, width: u32, height: u32, rgba: Vec<u8>, reader: rabbithole_script::VideoReader) {
        self.set_shared_video_image(node, width, height, std::sync::Arc::new(rgba), reader);
    }
    fn set_shared_video_image(&mut self, node: NodeId, width: u32, height: u32, rgba: std::sync::Arc<Vec<u8>>, reader: rabbithole_script::VideoReader) {
        self.page.track_video(node, reader);
        self.engine.replace_video_frame(self.page, node, width, height, rgba);
    }
    fn video_layered(&mut self, node: NodeId, width: u32, height: u32, reader: &rabbithole_script::VideoReader) -> bool {
        self.page.video_layered(node, (width, height), reader)
    }
    fn reset_video_picture(&mut self, node: NodeId) {
        self.page.reset_video_picture(node);
    }
    fn video_near_viewport(&mut self, node: NodeId) -> bool {
        self.page.video_near_viewport(node)
    }
    fn canvas_near_viewport(&mut self, node: NodeId) -> bool {
        self.page.canvas_near_viewport(node)
    }
    fn video_button_drawn(&mut self, node: NodeId) -> bool {
        self.page.video_button_target(node).is_some()
    }
    fn video_button_hit(&mut self, node: NodeId, x: f32, y: f32) -> bool {
        self.page.video_button_visible_at(node, x, y)
    }
    fn trace_video_frame(&mut self, node: NodeId, timing: rabbithole_script::FrameTiming) {
        self.page.trace_video_source(node, &timing);
        self.page.incr.video_timings.retain(|(n, _)| *n != node);
        self.page.incr.video_timings.push((node, timing));
    }
    fn set_canvas_image(&mut self, node: NodeId, width: u32, height: u32, rgba: Option<Vec<u8>>) {
        self.page.incr.pending_canvases.retain(|c| c.0 != node);
        match rgba {
            Some(rgba) => {
                self.page.images.insert(node, std::sync::Arc::new(rabbithole_gfx::Image::new(width, height, rgba)));
            }
            None => {
                self.page.images.remove(&node);
            }
        }
        self.page.script.dom_dirty = true;
    }
    fn font_context(&mut self) -> Option<std::rc::Rc<rabbithole_gfx::FontContext>> {
        Some(self.page.fonts.clone())
    }
    fn set_user_activation(&mut self, remaining_ms: f64) {
        self.page.script.user_activation_until = (remaining_ms > 0.0).then(|| std::time::Instant::now() + std::time::Duration::from_millis(remaining_ms as u64));
    }
    fn refuses_local(&mut self, url: &Url) -> bool {
        self.page.refuses_local(url)
    }
    fn download_link(&mut self, url: Url, policy: rabbithole_net::ReferrerPolicy) {
        if self.page.refuses_local(&url) {
            return;
        }
        let active = self.page.script.user_activation_until.is_some_and(|until| until > std::time::Instant::now());
        let request = Request::get(url).with_dest(rabbithole_net::Destination::Empty)
            .with_referer(self.page.navigation_source_url()).from_client(self.page.client()).with_referrer_policy(policy).with_user_activation(active);
        if let Some(download) = &self.engine.link_download {
            download(request);
        } else {
            let _ = self.fetch_background(request);
        }
    }
    fn navigate(&mut self, url: Url, replace: bool) {
        self.navigate_link(url, replace, None);
    }
    fn navigate_link(&mut self, url: Url, replace: bool, policy: Option<ReferrerPolicy>) {
        if self.page.refuses_local(&url) {
            return;
        }
        let policy = policy.unwrap_or(self.page.referrer_policy);
        self.page.script.pending_navigation = Some(PendingNavigation {
            request: Request::get(url).with_referer(self.page.navigation_source_url()).from_client(self.page.client()).with_referrer_policy(policy).with_user_activation(self.page.user_activation_active()),
            replace,
            reload_srcdoc: false,
        });
    }
    fn reload_document(&mut self, url: Url) {
        if url.is_blank_document() && crate::frames::initial_lazy_navigation_pending(self.page.frame_id) {
            return;
        }
        self.navigate(url, true);
        if let Some(nav) = self.page.script.pending_navigation.as_mut() {
            nav.reload_srcdoc = self.page.srcdoc.is_some();
        }
    }
    fn indicate_fragment(&mut self, fragment: &str) {
        if self.page.set_target(Some(fragment)) {
            self.page.script.dom_dirty |= self.page.has_dynamic_rules;
        }
        self.ensure_layout();
        if let Some(y) = self.page.fragment_scroll(fragment) {
            let (x, y) = match self.page.visual.zoomed {
                Some((_, x, _)) => self.page.show_from(self.page.page_scroll.0 + x, y),
                None => (0.0, y),
            };
            self.set_scroll(x, y);
        }
    }
    fn history_url_changed(&mut self, url: &str) {
        if !Url::parse(url).is_some_and(|url| rabbithole_script::can_rewrite_url(&self.page.url, &url)) {
            return;
        }
        self.engine.frames.borrow_mut().history_url_changed(self.page.frame_id, url);
        self.page.script.history_url = Some(url.to_string());
        let current = &self.page.url;
        if current.is_http() {
            if let Some(base) = Url::parse(url).filter(|base| {
                base.scheme == current.scheme && base.host == current.host && base.port == current.port
            }) {
                self.page.frames.set_lazy_history_base(base);
            }
        }
    }
    fn document_open_url_changed(&mut self, frame: Option<u64>, url: &Url) -> bool {
        let engine = self.engine;
        let page = match frame {
            Some(id) if self.frame_fully_active(id) => {
                let Some(page) = self.scriptable_frame_page(id) else { return false };
                page
            }
            None if self.has_browsing_context() => &mut *self.page,
            _ => return false,
        };
        let href = url.to_string();
        // The document keeps its origin, which until now its URL may have given.
        if page.frame_origin.is_none() && url.origin() != page.url.origin() {
            page.frame_origin = Some(crate::frames::page_origin(page));
        }
        page.url = url.clone();
        if url.scheme != "about" {
            page.base_url = url.clone();
        }
        page.doc.url = Some(href.clone());
        page.script.history_url = Some(href.clone());
        if url.is_http() {
            page.frames.set_lazy_history_base(url.clone());
        }
        engine.frames.borrow_mut().history_url_changed(page.frame_id, &href);
        true
    }
    fn submission_url(&mut self, form: NodeId, submitter: Option<NodeId>, entries: Option<&[(String, rabbithole_script::FormSubmissionValue)]>) -> Option<Url> {
        // (A `javascript:` action does nothing here, but a policy may name it.)
        let doc = &self.page.doc;
        let action = submitter.and_then(|node| doc.attr(node, "formaction")).or_else(|| doc.attr(form, "action"));
        if let Some(url) = action.and_then(Url::parse_absolute).filter(|url| url.scheme == "javascript") {
            return Some(url);
        }
        crate::forms::unchecked_request(self.page, form, submitter, &|_| Vec::new(), entries).map(|request| request.url)
    }
    fn submit_form(&mut self, form: NodeId, submitter: Option<NodeId>) {
        let request = crate::forms::submission_request(self.page, form, submitter, &|_| Vec::new());
        self.navigate_form_request(form, submitter, request);
    }
    fn submit_form_entries(&mut self, form: NodeId, submitter: Option<NodeId>, entries: &[(String, rabbithole_script::FormSubmissionValue)]) {
        let request = crate::forms::submit_request_with_entries(self.page, form, submitter, &|_| Vec::new(), Some(entries));
        self.navigate_form_request(form, submitter, request);
    }
    fn cookies(&mut self, url: &Url) -> String {
        // (The browser checks the site only: the path is this process's word until the browser keeps
        // a record of every document's address, frames included.)
        let inherited = crate::frames::inherited_url(self.page);
        self.engine.loader.fetcher.script_cookies(inherited.as_ref().unwrap_or(url))
    }
    fn set_cookie(&mut self, url: &Url, value: &str) {
        let inherited = crate::frames::inherited_url(self.page);
        self.engine.loader.fetcher.store_script_cookie(inherited.as_ref().unwrap_or(url), value);
    }
    fn storage_get(&mut self, local: bool, key: &str) -> Option<String> {
        let origin = crate::frames::storage_origin(self.page)?;
        self.storage_area(local).lock().unwrap().get(&origin, key)
    }

    fn local_storage_estimate(&mut self, origin: &str) -> (usize, usize) {
        let usage = self.engine.local_storage.lock().unwrap().usage_bytes(origin);
        (usage, STORAGE_QUOTA * 2)
    }
    fn storage_set(&mut self, local: bool, key: &str, value: Option<&str>) {
        let Some(origin) = crate::frames::storage_origin(self.page) else { return };
        let old = self.storage_get(local, key);
        if old.as_deref() == value {
            return;
        }
        self.storage_area(local).lock().unwrap().set(&origin, key, value);
        self.notify_storage(local, Some(key.to_string()), old, value.map(str::to_string));
    }
    fn storage_exceeds_quota(&mut self, local: bool, key: &str, value: &str) -> bool {
        let Some(origin) = crate::frames::storage_origin(self.page) else { return false };
        self.storage_area(local).lock().unwrap().exceeds_quota(&origin, key, value)
    }
    fn storage_clear(&mut self, local: bool) {
        let keys = self.storage_keys(local);
        if keys.is_empty() {
            return;
        }
        let Some(origin) = crate::frames::storage_origin(self.page) else { return };
        let area = self.storage_area(local);
        let mut store = area.lock().unwrap();
        if local {
            for k in &keys {
                store.set(&origin, k, None);
            }
        } else {
            store.clear_origin(&origin);
        }
        drop(store);
        self.notify_storage(local, None, None, None);
    }
    fn storage_keys(&mut self, local: bool) -> Vec<String> {
        let Some(origin) = crate::frames::storage_origin(self.page) else { return Vec::new() };
        self.storage_area(local).lock().unwrap().keys(&origin)
    }
    fn log(&mut self, level: &str, msg: &str) {
        if self.engine.console_to_stderr {
            eprintln!("[js:{level}] {msg}");
        }
        if self.page.script.console.len() < 2000 {
            self.page.script.console.push((level.to_string(), msg.to_string()));
        }
    }
    fn alert(&mut self, msg: &str) {
        if self.page.frame_sandbox_flags & rabbithole_script::SANDBOX_NO_MODALS != 0 { return; }
        self.page.script.dialogs.push(Dialog { kind: "alert", message: msg.to_string() });
    }
    fn confirm(&mut self, msg: &str) -> bool {
        if self.page.frame_sandbox_flags & rabbithole_script::SANDBOX_NO_MODALS != 0 { return false; }
        self.page.script.dialogs.push(Dialog { kind: "confirm", message: msg.to_string() });
        self.page.script.dialog_policy.confirm
    }
    fn prompt(&mut self, msg: &str, default: &str) -> Option<String> {
        if self.page.frame_sandbox_flags & rabbithole_script::SANDBOX_NO_MODALS != 0 { return None; }
        self.page.script.dialogs.push(Dialog { kind: "prompt", message: msg.to_string() });
        match &self.page.script.dialog_policy.prompt {
            Some(t) if t.is_empty() => Some(default.to_string()),
            other => other.clone(),
        }
    }
    fn user_agent(&self) -> String {
        self.engine.loader.fetcher.user_agent.clone()
    }
    fn accept_language(&self) -> String {
        self.engine.loader.fetcher.accept_language.clone()
    }
    fn title_changed(&mut self, title: &str) {
        self.page.title = title.to_string();
        self.page.script.title_set = true;
    }
    fn now_ms(&self) -> f64 {
        self.engine.start.elapsed().as_secs_f64() * 1000.0
    }
    fn random_bytes(&mut self, buf: &mut [u8]) -> std::io::Result<()> {
        fill_random(buf)
    }
    fn open_window(&mut self, url: Url, noreferrer: bool) {
        let policy = if noreferrer { ReferrerPolicy::NoReferrer } else { self.page.referrer_policy };
        let request = Request::get(url).with_referer(self.page.navigation_source_url()).from_client(self.page.client()).with_referrer_policy(policy);
        self.page.script.new_windows.push(request);
    }
    fn image_src_changed(&mut self, node: NodeId) -> bool {
        self.page.image_state.script_changed(node);
        self.page.script.dom_dirty = true;
        true
    }
    fn image_load_now(&mut self, node: NodeId) {
        self.page.image_state.force_load(node);
        self.page.script.dom_dirty = true;
    }
    fn image_state(&mut self, node: NodeId) -> Option<(u32, u32, bool, String)> {
        let i = self.engine.available_image(self.page, node).unwrap_or_else(|| self.page.image_info(node));
        Some((i.natural_width, i.natural_height, i.complete, i.current_src))
    }
    fn frame_id(&self) -> u64 {
        self.page.frame_id
    }
    fn has_browsing_context(&self) -> bool {
        if self.page.frame_depth == 0 {
            return true;
        }
        if !self.engine.frames.borrow().exists(self.page.frame_id) {
            return false;
        }
        let Some(&parent) = crate::frames::ancestors().first() else { return true };
        // SAFETY: see `frames::ancestor_page`; only read here.
        let parent = unsafe { &*parent };
        match parent.frames.children.iter().find(|c| c.id == self.page.frame_id) {
            Some(c) => c.attached(&parent.doc),
            None => true,
        }
    }
    fn frame_parent(&self, id: u64) -> Option<u64> {
        let registry = self.engine.frames.borrow();
        // An auxiliary context is top-level for scripts.
        if registry.is_aux(id) { return None; }
        registry.parent(id).or_else(|| self.engine.remote_parent_id(id))
    }
    fn frame_children(&self, id: u64) -> Vec<u64> {
        if id == self.page.frame_id {
            return self.page.frames.children.iter().filter(|c| !c.popup).map(|c| c.id).collect();
        }
        self.engine.frames.borrow().children(id)
    }
    fn frame_remote_navigation(&self, id: u64) -> Option<u64> {
        self.page.frames.children.iter().find(|c| c.id == id)?.remote_navigation()
    }
    fn frame_exists(&self, id: u64) -> bool {
        if id == self.page.frame_id {
            return self.has_browsing_context();
        }
        self.engine.frames.borrow().exists(id)
    }
    fn frame_fully_active(&self, id: u64) -> bool {
        fn active_in(page: &Page, id: u64) -> Option<bool> {
            for c in &page.frames.children {
                let connected = c.attached(&page.doc);
                if c.id == id {
                    return Some(connected);
                }
                if let Some(r) = c.page.as_deref().and_then(|p| active_in(p, id)) {
                    return Some(r && connected);
                }
            }
            None
        }
        if id == self.page.frame_id {
            return self.has_browsing_context();
        }
        self.engine.frames.borrow().exists(id) && active_in(self.page, id).unwrap_or(true)
    }
    fn active_frame_task_scope(&self, id: u64) -> Option<std::rc::Weak<()>> {
        fn active_frame(page: &Page, id: u64) -> Option<&Page> {
            if page.frame_id == id {
                return Some(page);
            }
            page.frames.children.iter()
                .filter(|c| c.attached(&page.doc))
                .filter_map(|c| c.page.as_deref())
                .find_map(|p| active_frame(p, id))
        }

        let mut branch = &*self.page;
        let mut owner = active_frame(branch, id);
        // Script entry takes the running child out of its parent's slot.
        // Check that each such link is still connected and look for owners
        // outside the running branch as we walk back up the tree.
        for ancestor in crate::frames::ancestors() {
            // SAFETY: live until the running child is restored to its slot.
            let ancestor = unsafe { &*ancestor };
            if !ancestor.frames.children.iter().any(|c| c.id == branch.frame_id && c.attached(&ancestor.doc)) {
                owner = None;
            }
            owner = owner.or_else(|| active_frame(ancestor, id));
            branch = ancestor;
        }
        let owner = owner?;
        (crate::frames::page_origin(owner) == crate::frames::page_origin(self.page))
            .then(|| Rc::downgrade(owner.script.frame_task_scope.get_or_init(Rc::default)))
    }
    fn frame_url(&self, id: u64) -> Option<String> {
        if id == self.page.frame_id {
            return Some(self.page.url.to_string());
        }
        self.engine.frames.borrow().url(id)
    }
    fn navigate_frame(&mut self, id: u64, url: &str, link_policy: Option<ReferrerPolicy>) {
        if self.engine.is_remote_ancestor(id) {
            let Some(u) = self.page.resolve(url) else { return };
            // Not a navigation of that page: it stays, whoever asks.
            if self.engine.app_links && u.leaves_browser() {
                let flags = self.page.frame_sandbox_flags;
                let request = Request::get(u).with_referer(self.page.navigation_source_url()).from_client(self.page.client())
                    .with_referrer_policy(link_policy.unwrap_or(self.page.referrer_policy)).with_user_activation(self.page.user_activation_active());
                if crate::frames::sandbox_opens_apps(flags, request.user_activation) { self.page.script.new_windows.push(request); }
            } else if rabbithole_script::allowed_by_sandboxing(self, id) {
                let request = Request::get(u).with_referer(self.page.navigation_source_url()).from_client(self.page.client())
                    .with_referrer_policy(link_policy.unwrap_or(self.page.referrer_policy)).with_user_activation(self.page.user_activation_active());
                self.engine.ask_for_top(id, request);
            }
            return;
        }
        if !rabbithole_script::allowed_by_sandboxing(self, id) { return; }
        if let Some(u) = self.page.resolve(url) {
            if self.page.refuses_local(&u) {
                return;
            }
            if id == self.page.frame_id {
                self.navigate_link(u, false, link_policy);
            } else if self.engine.frames.borrow().is_aux(id) {
                let policy = link_policy.unwrap_or(self.page.referrer_policy);
                let referrer = Some(self.page.navigation_source_url());
                self.navigate_aux(id, u, referrer, policy);
            } else {
                let navigation = if u.scheme == "javascript" {
                    FrameNavigation::Navigate(u)
                } else {
                    let request = Request::get(u).with_referer(self.page.navigation_source_url()).from_client(self.page.client())
                        .with_referrer_policy(link_policy.unwrap_or(self.page.referrer_policy)).with_user_activation(self.page.user_activation_active());
                    FrameNavigation::Load(Box::new(request))
                };
                self.queue_frame_navigation(id, navigation);
            }
        }
    }
    fn reload_frame(&mut self, id: u64, url: &str) {
        let Some(url) = self.page.resolve(url) else { return };
        self.queue_frame_navigation(id, FrameNavigation::ReloadSrcdoc(url));
    }
    fn frame_of_element(&self, node: NodeId) -> Option<u64> {
        self.page.frames.get(node).map(|c| c.id)
    }
    fn ensure_frame_in(&mut self, owner: u64, node: NodeId) -> Option<u64> {
        if owner == self.page.frame_id { return self.ensure_frame(node); }
        let engine = self.engine;
        let origin = crate::frames::frame_access_origin(self.page, engine.shared_frame_agents)?;
        let owner_page = if let Some(ancestor) = crate::frames::ancestor_page(owner) { ancestor }
            else { crate::frames::find_frame_page_mut(self.page, owner)? };
        if crate::frames::frame_access_origin(owner_page, engine.shared_frame_agents).as_ref() != Some(&origin)
            || !owner_page.doc.is_connected(node) { return None; }
        engine.retire_detached_frames(owner_page);
        if let Some(child) = owner_page.frames.get(node) { return Some(child.id); }
        engine.create_blank_frame(owner_page, node)
    }
    fn frame_document(&mut self, id: u64) -> Option<&mut Document> {
        self.scriptable_frame_page(id).map(|page| &mut page.doc)
    }
    fn unloading_frame_document(&mut self, id: u64, arena: &rabbithole_script::AuxiliaryDocument) -> Option<&mut Document> {
        let page = if id == self.page.frame_id { &mut *self.page } else { crate::frames::detached_page(id)? };
        match &page.unload_arena {
            Some(crate::UnloadArena::Running(current)) if current == arena => Some(&mut page.doc),
            _ => None,
        }
    }
    fn frame_document_handle(&mut self, id: u64) -> Option<rabbithole_script::FrameDocument> {
        if self.engine.shared_frame_agents { return None; }
        let page = if id == self.page.frame_id { &mut *self.page } else { self.scriptable_frame_page(id)? };
        page.bridged_frame_document()
    }
    fn frame_proxy_document(&mut self, id: u64) -> Option<Rc<rabbithole_script::FrameProxyDocument>> {
        let engine = self.engine;
        let origin = self.frame_proxy_access_origin();
        let binding = engine.frames.borrow_mut().observe_frame_document(id, origin)?;
        if binding.awaiting_document() {
            if let Some(page) = self.scriptable_frame_page(id) {
                if crate::frames::frame_access_origin(page, true).as_deref().is_some_and(|origin| binding.observes(origin)) {
                    engine.initialize_frame_proxy_document(page, &binding);
                }
            }
        }
        Some(binding)
    }
    fn frame_proxy_access_origin(&self) -> Option<String> {
        self.has_browsing_context().then(|| crate::frames::frame_access_origin(self.page, true)).flatten()
    }
    fn frame_computed_style(&mut self, id: u64, node: NodeId) -> Option<Rc<ComputedStyle>> {
        // The frame's media queries depend on its size, which depends on
        // this document's layout.
        self.ensure_layout();
        self.engine.update_frame_viewport(self.page, id);
        let origin = crate::frames::page_origin(self.page);
        if let Some(anc) = crate::frames::ancestor_page(id) {
            if crate::frames::page_origin(anc) != origin {
                return None;
            }
            if anc.script.dom_dirty {
                return self.engine.computed_style_now(anc, node);
            }
            return anc.styles.get(node).cloned();
        }
        let child = crate::frames::find_frame_page_mut(self.page, id)?;
        if crate::frames::page_origin(child) != origin {
            return None;
        }
        if child.script.dom_dirty {
            return self.engine.computed_style_now(child, node);
        }
        child.styles.get(node).cloned().or_else(|| self.engine.unrendered_style(child, node))
    }
    fn frame_computed_custom_property(
        &mut self,
        id: u64,
        node: NodeId,
        pseudo: Option<rabbithole_css::PseudoElement>,
        name: &str,
    ) -> Option<Vec<rabbithole_css::Token>> {
        self.with_frame_layout(Some(id), |page| Self::custom_property(page, node, pseudo, name))
    }
    fn frame_viewport(&mut self, id: u64) -> Option<(f32, f32)> {
        self.ensure_layout();
        self.engine.update_frame_viewport(self.page, id);
        let origin = crate::frames::page_origin(self.page);
        let child = crate::frames::find_frame_page_mut(self.page, id)?;
        (crate::frames::page_origin(child) == origin).then_some((child.viewport.width, child.viewport.height))
    }
    fn frame_node_rect(&mut self, id: u64, node: NodeId) -> Option<Rect> {
        self.ensure_layout();
        self.engine.update_frame_viewport(self.page, id);
        let origin = crate::frames::page_origin(self.page);
        let child = crate::frames::find_frame_page_mut(self.page, id)?;
        if crate::frames::page_origin(child) != origin {
            return None;
        }
        self.engine.flush_layout(child);
        child.layout_rect_of(node)
    }
    fn frame_node_client_rect(&mut self, id: u64, node: NodeId) -> Option<Rect> {
        self.with_frame_layout(Some(id), |page| {
            let (sx, sy) = page.page_scroll;
            page.client_rect_of(node).map(|rect| rect.translate(-sx, -sy))
        })
    }
    fn frame_node_client_rects(&mut self, id: u64, node: NodeId) -> Vec<Rect> {
        self.with_frame_layout(Some(id), |page| {
            let (sx, sy) = page.page_scroll;
            let mut rects = page.client_rects_of(node);
            for rect in &mut rects { *rect = rect.translate(-sx, -sy); }
            Some(rects)
        }).unwrap_or_default()
    }
    fn frame_used_grid_tracks(&mut self, id: u64, node: NodeId, rows: bool) -> Option<Rc<rabbithole_style::UsedGridTrackList>> {
        self.with_frame_layout(Some(id), |page| page.layout.used_grid_tracks(&page.doc,node,rows))
    }
    fn ensure_frame(&mut self, node: NodeId) -> Option<u64> {
        if !self.page.doc.is_connected(node) {
            return None;
        }
        self.engine.create_blank_frame(self.page, node)
    }
    fn frame_name(&self) -> Option<String> {
        self.page.frame_name.clone()
    }
    fn frame_name_of(&self, id: u64) -> Option<String> {
        if let Some(c) = self.page.frames.children.iter().find(|c| c.id == id && !c.popup) {
            return self.page.doc.attr(c.node, "name").map(|s| s.to_string());
        }
        self.engine.frames.borrow().name(id)
    }
    fn frame_named_child(&self, id: u64, name: &str) -> Option<u64> {
        if id == self.page.frame_id {
            return self.page.frames.children.iter().find(|c| !c.popup && self.page.doc.attr(c.node, "name") == Some(name)).map(|c| c.id);
        }
        self.engine.frames.borrow().named_child(id, name)
    }
    fn frame_named_target(&self, name: &str) -> Option<u64> {
        crate::frames::named_target(self.engine, self.page, name)
    }
    fn open_aux_window(&mut self, request: rabbithole_script::AuxWindowOpen) -> Option<u64> {
        if !self.engine.aux_windows || self.engine.has_remote_parent() { return None; }
        let name = if request.name.eq_ignore_ascii_case("_blank") { String::new() } else { request.name.clone() };
        let opener = (!request.noopener).then_some(self.page.frame_id);
        let id = self.engine.create_aux_frame(self.page, &name, opener, &request.geometry)?;
        if request.noreferrer {
            if let Some(blank) = crate::frames::find_frame_page_mut(self.page, id) {
                blank.referrer.clear();
            }
        }
        if let Some(url) = request.url {
            let (referrer, policy) = if request.noreferrer { (None, ReferrerPolicy::NoReferrer) } else { (Some(self.page.navigation_source_url()), request.referrer_policy.unwrap_or(self.page.referrer_policy)) };
            self.navigate_aux(id, url, referrer, policy);
        }
        Some(id)
    }
    fn window_bars_visible(&self) -> bool {
        self.engine.frames.borrow().window_bars_visible(self.page.frame_id)
    }
    fn window_screen_position(&self) -> (i32, i32) {
        self.engine.frames.borrow().window_screen_position(self.page.frame_id)
    }
    fn frame_is_aux(&self, id: u64) -> bool {
        self.engine.frames.borrow().is_aux(id)
    }
    fn frame_opener(&self, id: u64) -> Option<u64> {
        self.engine.frames.borrow().opener(id)
    }
    fn close_aux_window(&mut self, id: u64) {
        if self.engine.frames.borrow_mut().close_aux(id) {
            crate::frames::set_mail_pending();
        }
    }
    fn set_aux_window_name(&mut self, id: u64, name: &str) {
        self.engine.frames.borrow_mut().set_aux_name(id, name);
    }
    fn disown_aux_window(&mut self, id: u64) {
        self.engine.frames.borrow_mut().disown_aux(id);
    }
    fn frame_element(&mut self) -> Option<(u64, NodeId)> {
        // The parent is the nearest page on the ancestor stack.
        let parent = crate::frames::ancestors().into_iter().next()?;
        // SAFETY: live while this frame runs (see `frames::ancestor_page`).
        let parent = unsafe { &*parent };
        if crate::frames::page_origin(parent) != crate::frames::page_origin(self.page) {
            return None;
        }
        let node = parent.frames.children.iter().find(|c| c.id == self.page.frame_id)?.node;
        Some((parent.frame_id, node))
    }
    fn deferred_fetch_pool(&self) -> (u64, usize) {
        use rabbithole_script::{DEFERRED_MINIMAL_QUOTA, DEFERRED_TOP_LEVEL_QUOTA};
        let own = crate::frames::page_origin(self.page);
        // Documents same-origin with the top-level one share its quota.
        match crate::frames::ancestors().last() {
            None => (self.page.frame_id, DEFERRED_TOP_LEVEL_QUOTA),
            // SAFETY: live while this frame runs (see `frames::ancestor_page`).
            Some(&top) => {
                let top = unsafe { &*top };
                if !self.engine.has_remote_parent() && !self.page.frame_origin_sandboxed && crate::frames::page_origin(top) == own && own != "null" {
                    (top.frame_id, DEFERRED_TOP_LEVEL_QUOTA)
                } else {
                    (self.page.frame_id, DEFERRED_MINIMAL_QUOTA)
                }
            }
        }
    }
    fn permissions_policy_allows(&mut self, feature: &str, default_self: bool) -> bool {
        use crate::permissions_policy::{header_allows, step_allows};
        // Under a parent in another process the browser says what this
        // renderer's root got; nothing until it does.
        if self.engine.has_remote_parent() && !self.engine.remote_grant(feature) { return false; }
        let own = crate::frames::policy_origin(self.page);
        // The document's own header, then for each container up the tree its
        // `allow` attribute and the parent's header (for the child's origin).
        let mut ok = header_allows(self.page.permissions_policy.as_deref(), feature, &own, &own, default_self);
        let mut child: *const Page = self.page;
        for parent in crate::frames::ancestors() {
            // SAFETY: live while this frame runs (see `frames::ancestor_page`).
            let (parent, page) = unsafe { (&*parent, &*child) };
            let Some(node) = parent.frames.children.iter().find(|c| c.id == page.frame_id).map(|c| c.node) else { return false };
            let (parent_origin, child_origin) = (crate::frames::policy_origin(parent), crate::frames::policy_origin(page));
            let declared = crate::frames::declared_frame_origin(parent, node);
            ok = ok && step_allows(feature, default_self, parent.permissions_policy.as_deref(), &parent_origin,
                parent.doc.attr(node, "allow").as_deref(), parent.doc.attr(node, "allowfullscreen").is_some(), &declared, &child_origin);
            if !ok { return false; }
            child = parent;
        }
        ok
    }
    fn frame_visible_in_top(&mut self) -> Option<[f32; 8]> {
        let parents = crate::frames::ancestors();
        if parents.is_empty() {
            return None;
        }
        let own = self.page.viewport;
        let mut vis = (0.0f32, 0.0f32, own.width, own.height);
        let mut org = (0.0f32, 0.0f32);
        let (mut top_w, mut top_h) = (own.width, own.height);
        let mut child: *const Page = self.page;
        for parent in parents {
            // SAFETY: ancestors are live for the duration of the child's call.
            let (parent, page) = unsafe { (&*parent, &*child) };
            let node = parent.frames.children.iter().find(|c| c.id == page.frame_id)?.node;
            let r = parent.frame_content_rect(node)?;
            let (sx, sy) = parent.page_scroll;
            let (cx, cy) = (r.x - sx, r.y - sy);
            vis = (vis.0 + cx, vis.1 + cy, vis.2 + cx, vis.3 + cy);
            org = (org.0 + cx, org.1 + cy);
            vis = (vis.0.max(0.0), vis.1.max(0.0), vis.2.min(parent.viewport.width), vis.3.min(parent.viewport.height));
            top_w = parent.viewport.width;
            top_h = parent.viewport.height;
            child = parent;
        }
        Some([vis.0 - org.0, vis.1 - org.1, vis.2 - org.0, vis.3 - org.1, org.0, org.1, top_w, top_h])
    }
    fn fullscreen_allowed(&mut self) -> bool {
        self.permissions_policy_allows("fullscreen", true)
    }
    fn post_message(&mut self, target: u64, data: String, target_origin: String) {
        self.queue_message(target, data, target_origin);
    }
    fn frame_call(&mut self, id: u64, call: rabbithole_script::FrameCall) -> Option<rabbithole_script::FrameReply> {
        self.engine.call_in_frame(self.page, id, call)
    }
    fn frame_checkpoint(&mut self) {
        self.engine.frame_microtasks(self.page);
    }
    fn shared_frame_agents(&self) -> bool {
        self.engine.shared_frame_agents
    }
    fn frame_realm(&mut self, id: u64) -> Option<u64> {
        if !self.shared_frame_agents() {
            return None;
        }
        if id == self.page.frame_id {
            return self.page.script.realm_serial;
        }
        let origin = crate::frames::frame_access_origin(self.page, true)?;
        let engine = self.engine;
        let mut get = |p: &mut Page| -> Option<u64> {
            if crate::frames::frame_access_origin(p, true).as_ref() != Some(&origin) {
                return None;
            }
            // A document without scripts of its own (the initial
            // about:blank) gets its realm when another realm first
            // reaches it.
            if p.script.realm_serial.is_none() && !p.script.scripts_ran && engine.scripting {
                engine.ensure_script_host(p);
            }
            p.script.realm_serial
        };
        if let Some(anc) = crate::frames::ancestor_page(id) {
            return get(anc);
        }
        if let Some(detached) = crate::frames::detached_page(id) {
            return get(detached);
        }
        engine.with_frame(self.page, id, &mut get).flatten()
    }
    fn with_frame_env(&mut self, frame: u64, serial: u64, f: &mut dyn FnMut(&mut dyn HostEnv)) -> bool {
        if frame == self.page.frame_id {
            return false;
        }
        let branch = {
            let registry = self.engine.frames.borrow();
            match registry.common_frame_ancestor(self.page.frame_id, frame) {
                Some(owner) if owner == self.page.frame_id => Some(&mut *self.page),
                Some(owner) => crate::frames::active_frame_ancestor(owner),
                // A suspended document can have lost its slot in a
                // callback. Its ancestor guards still keep the surviving
                // owners alive while that entry point unwinds.
                None if !registry.exists(self.page.frame_id) && registry.exists(frame) => {
                    std::iter::successors(Some(frame), |&id| registry.parent(id))
                        .find_map(crate::frames::active_frame_ancestor)
                }
                None => None,
            }
        };
        let Some(branch) = branch else { return false };
        let detached = branch.frame_id != frame;
        let engine = self.engine;
        // A navigation the frame's realm starts from another frame's script
        // (`frame.contentWindow.location.href = ...`) is a navigation of
        // that frame, as through `navigate_frame`.
        let mut run = |page: &mut Page| {
            if !page.script.host.as_ref().is_some_and(|host| host.realm_serial() == serial) {
                return None;
            }
            let before = page.script.pending_navigation.is_some();
            let epoch = page.doc.epoch();
            let generation = page.incr.generation();
            let scroll = page.page_scroll;
            {
                let mut env = EngineEnv { engine, page };
                f(&mut env);
            }
            if detached && page.doc.epoch() != epoch {
                page.script.dom_dirty = true;
            }
            let repaint = page.script.dom_dirty || page.incr.dirty() || page.incr.generation() != generation
                || page.page_scroll != scroll || page.incr.canvas_drawn || page.incr.video_frame_pending;
            let navigation = if before {
                None
            } else {
                page.script.pending_navigation.take().map(|nav| (nav, page.doc.live_point_identity()))
            };
            Some((navigation, repaint))
        };
        let result = if detached {
            // `with_frame` keeps the resident Page alive outside its slot
            // while a callback can remove or replace that slot.
            let result = engine.with_frame(branch, frame, &mut run).flatten();
            if result.as_ref().is_some_and(|(_, repaint)| *repaint) {
                // Invalidate the raster only for work that changed the frame.
                let _ = crate::frames::find_frame_page_mut(branch, frame);
            }
            result
        } else {
            run(branch)
        };
        let Some((navigation, _)) = result else { return false };
        if let Some((nav, document)) = navigation {
            if document.is_active_frame_document() {
                self.queue_frame_navigation(frame, nav.into());
            }
        }
        true
    }
    fn document_load_complete(&mut self) {
        self.ensure_layout();
        self.page.resources.background = true;
        self.page.script.load_complete = true;
        self.page.cosmetic_rescan = true;
        if self.page.frame_depth > 0 {
            self.page.script.frame_load_pending = true;
        }
    }
    fn document_load_started(&mut self) {
        self.page.resources.background = false;
        self.page.script.waiting_for_load = false;
        self.page.script.async_scripts = None;
        self.page.script.load_complete = false;
        self.page.script.frame_load_pending = false;
        self.page.script.frame_initial_load_pending = false;
    }
    fn take_initial_frame_load(&mut self, node: NodeId) -> bool {
        self.page.frames.children.iter_mut().find(|c| c.node == node).and_then(|c| c.page.as_mut()).map(|p| std::mem::take(&mut p.script.frame_initial_load_pending)).unwrap_or(false)
    }
    fn selector_state(&mut self, frame: Option<u64>) -> rabbithole_css::MatchState {
        let frame_id = frame.unwrap_or(self.page.frame_id);
        let state = if let Some(id) = frame {
            let origin = crate::frames::page_origin(self.page);
            let target = crate::frames::ancestor_page(id).or_else(|| crate::frames::find_frame_page_mut(self.page, id));
            let Some(target) = target.filter(|p| crate::frames::page_origin(p) == origin) else {
                return Default::default();
            };
            &target.state
        } else {
            &self.page.state
        };
        // History is private. Script selector APIs always see links as unvisited.
        let registry = self.engine.frames.borrow();
        let focused = if registry.document_has_focus(frame_id) {
            registry.focused_node(frame_id).unwrap_or(state.focused)
        } else {
            None
        };
        rabbithole_css::MatchState {
            content_relevant: state.content_relevant.clone(),
            focused, focus_visible: state.focus_visible && state.focused == focused, active: state.active,
            hovered: state.hovered, target_id: state.target_id.clone(), scroll_markers: state.scroll_markers.clone(), ..Default::default()
        }
    }

    fn focused_node(&mut self, frame: Option<u64>) -> Option<Option<NodeId>> {
        Some(match frame {
            Some(id) if id != self.page.frame_id => {
                let focus = self.engine.frames.borrow().focused_node(id);
                focus.unwrap_or_else(|| self.selector_state(Some(id)).focused)
            }
            _ => self.engine.focused_node(self.page),
        })
    }

    fn focused_context(&self, frame: Option<u64>) -> Option<u64> {
        self.engine.frames.borrow().focused_context(frame.unwrap_or(self.page.frame_id))
    }

    fn take_composition(&mut self, node: NodeId) -> Option<String> { self.page.take_composition(node) }

    fn local_focused_node(&mut self) -> Option<NodeId> {
        self.engine.frames.borrow().local_focused_node(self.page.frame_id)
            .filter(|&node| self.page.doc.is_connected(node))
    }

    fn select_focus_context(&mut self, selected: bool) {
        self.engine.frames.borrow_mut().select_shared_focus(self.page.frame_id, selected);
    }

    fn is_active_focus_document(&mut self, serial: u64, document: &rabbithole_dom::DocumentWeak) -> bool {
        if self.page.script.realm_serial != Some(serial) || !document.is_for(&self.page.doc) {
            return false;
        }
        let registry = self.engine.frames.borrow();
        let mut frame = self.page.frame_id;
        if !registry.exists(frame) {
            return false;
        }
        while let Some(parent) = registry.parent(frame) {
            let Some(owner) = registry.frame_owner(frame) else { return false };
            let Some(page) = crate::frames::ancestor_page(parent) else { return false };
            if !page.frames.children.iter().any(|child| child.id == frame && child.node == owner && child.attached(&page.doc)) {
                return false;
            }
            frame = parent;
        }
        true
    }

    fn focus_is_in_descendant(&self) -> bool {
        self.engine.frames.borrow().focus_is_in_descendant(self.page.frame_id)
    }

    fn document_has_focus(&self, frame: Option<u64>) -> bool {
        let frame = frame.unwrap_or(self.page.frame_id);
        self.frame_exists(frame) && self.engine.frames.borrow().document_has_focus(frame)
    }

    fn focus_node(&mut self, node: Option<NodeId>) {
        use rabbithole_script::focus::FocusUpdate;
        let update = if node.is_some() { FocusUpdate::ActivateContext } else { FocusUpdate::ClearElement };
        self.update_focus(node, update);
    }

    fn update_focus(&mut self, node: Option<NodeId>, update: rabbithole_script::focus::FocusUpdate) {
        let node = {
            let mut registry = self.engine.frames.borrow_mut();
            registry.update_focus(self.page.frame_id, node, update);
            if registry.document_has_focus(self.page.frame_id) { node } else { None }
        };
        let visible = node.map(|n| self.page.focus_should_be_visible(n)).unwrap_or(false);
        if self.page.state.focused != node {
            self.page.doc.break_edit_group();
            self.page.pointer.sequential_focus_start = None;
            // (A focus ring comes from the user agent's own rules.)
            self.page.script.dom_dirty |= self.page.has_dynamic_rules || visible || self.page.state.focus_visible;
        }
        self.page.doc.focus_editing_host(node);
        self.page.state.focused = node;
        self.page.state.focus_visible = visible;
    }
}

impl EngineEnv<'_> {
    /// The `localStorage` or `sessionStorage` areas, per origin.
    fn storage_area(&self, local: bool) -> std::sync::Arc<std::sync::Mutex<LocalStorage>> {
        if local { self.engine.local_storage.clone() } else { self.engine.session_storage_of(self.page.frame_id) }
    }

    /// Queue `storage` events for the other same-origin documents of this
    /// browsing context tree (HTML "broadcast"); `key` None: cleared.
    fn notify_storage(&mut self, local: bool, key: Option<String>, old: Option<String>, new: Option<String>) {
        // (A page without frames has no other document to tell.)
        if self.page.frames.children.is_empty() && crate::frames::ancestors().is_empty() {
            return;
        }
        let Some(origin) = crate::frames::storage_origin(self.page) else { return };
        let notice = crate::frames::StorageNotice { from: self.page.frame_id, origin, local, key, old, new, url: self.page.url.to_string() };
        self.engine.frames.borrow_mut().storage.push(notice);
        crate::frames::set_mail_pending();
    }
}

/// Use only the operating system source. A failed request must never
/// return weaker bytes to Web Crypto or other consumers of random data.
pub use rabbithole_sandbox::random_bytes as fill_random;

/// Result of a script-driven interaction step.
#[derive(Debug, Default)]
pub struct ScriptOutcome {
    /// Styles/layout were recomputed (repaint needed).
    pub relayout: bool,
    /// A listener called `preventDefault()`.
    pub default_prevented: bool,
    /// A navigation requested by scripts.
    pub navigation: Option<PendingNavigation>,
    /// `window.open` requests.
    pub new_windows: Vec<Request>,
    /// Dialogs requested by scripts.
    pub dialogs: Vec<Dialog>,
    /// Scroll position requested by scripts.
    pub scroll_to: Option<(f32, f32)>,
    /// Offset of the visual viewport requested by scripts (a zoomed page).
    pub visual_to: Option<(f32, f32)>,
}

/// A tick that ran this long leaves the `load` event to the next one.
const LOAD_TURN: std::time::Duration = std::time::Duration::from_millis(50);

/// Load-time scripts that ran this long while parsing leave DOMContentLoaded to the next
/// turn. (After less, a frame in between would only show a page half made.)
const PARSED_TURN: std::time::Duration = std::time::Duration::from_millis(500);

/// Calls of the engine's task pump (a measure of how often a page is woken).
pub static TICK_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Engine {
    /// Run classic and deferred scripts, then fire DOMContentLoaded.
    /// Pending async scripts and their load events finish in later ticks.
    pub fn run_page_scripts(&self, page: &mut Page) -> ScriptOutcome {
        if !self.begin_page_scripts(page) {
            return ScriptOutcome::default();
        }
        loop {
            if let Some(out) = self.run_page_scripts_for(page, None) {
                return out;
            }
        }
    }

    /// Start running the page's load-time scripts: create the script host
    /// and queue classic and deferred scripts. Async downloads start here
    /// and complete independently. Returns false when there is nothing
    /// to run. Continue with
    /// [`Engine::run_page_scripts_for`].
    pub fn begin_page_scripts(&self, page: &mut Page) -> bool {
        if !self.scripting || page.script.scripts_ran || (self.frame_isolation.is_some() && page.frame_scripts_disabled) {
            return false;
        }
        page.script.scripts_ran = true;
        page.script.before_scripts = false;
        page.script.load_complete = false;
        let scripts = std::mem::take(&mut page.scripts);
        // A same-origin frame, a message or a service worker client may have
        // asked for the realm before the scripts arrived.
        let host = page.script.host.take().unwrap_or_else(|| self.new_script_host(page));
        page.script.host = Some(host);
        // Parser resources can finish before the realm exists. Publish
        // their timings before scripts can clear the buffer or observe it.
        self.deliver_resource_timings(page);
        let mut classic = Vec::new();
        let mut deferred = Vec::new();
        let mut asyncs = Vec::new();
        for s in scripts {
            // Inline scripts without code do nothing; external ones still
            // get their `load` (empty file) or `error` (failed fetch) event.
            if s.source.trim().is_empty() && s.url.is_none() {
                continue;
            }
            if s.runs_during_parse() {
                classic.push(s);
            } else if s.is_async && s.url.is_some() {
                page.doc.script_started.insert(s.node);
                asyncs.push(s);
            } else {
                // The parser has started it: a script that changes its
                // source or moves it before it runs does not start it again.
                page.doc.script_started.insert(s.node);
                deferred.push(s);
            }
        }
        if !asyncs.is_empty() {
            page.script.async_scripts = AsyncScriptLoads::new(asyncs, self.loader.bound_to(page)).map(Box::new);
        }
        page.script.pending_scripts = Some(classic.into_iter().chain(deferred).collect());
        page.script.graph_waits = false;
        true
    }

    /// Give a loaded page that had no scripts of its own a script host
    /// (its realm), as after a completed load.
    pub(crate) fn ensure_script_host(&self, page: &mut Page) {
        if self.frame_isolation.is_some() && page.frame_scripts_disabled { return; }
        if page.script.host.is_some() || page.script.realm_serial.is_some() || page.script.scripts_ran || page.script.pending_scripts.is_some() {
            return;
        }
        // The scripts of a page built before they arrived are still to run.
        if page.scripts.is_empty() {
            page.script.scripts_ran = true;
            page.script.before_scripts = false;
            page.script.load_complete = !page.script.waiting_for_load;
        }
        page.script.resize_seen = Some((page.viewport.width, page.viewport.height));
        let host = self.new_script_host(page);
        page.script.host = Some(host);
    }

    /// Create the script host (realm) of `page`'s document. A frame joins
    /// the agent of its nearest ancestor of the same (non-opaque) origin:
    /// same-origin documents of a page share objects directly (see
    /// `rabbithole_script::Agent`); any other document gets its own agent.
    pub(crate) fn new_script_host(&self, page: &mut Page) -> ScriptHost {
        // An agent made for this document by a same-origin frame that ran
        // first (its first realm is this document's), or an ancestor's.
        let agent = page.script.agent.clone().filter(|_| page.script.realm_serial.is_none()).or_else(|| self.shared_agent_for(page));
        let mut host = {
            let mut env = EngineEnv { engine: self, page };
            match &agent {
                Some(agent) => ScriptHost::new_in_agent(&mut env, agent),
                None => ScriptHost::new(&mut env),
            }
        };
        // A static document can receive focus before a script host exists.
        host.set_focused(self.focused_node(page));
        page.script.agent = Some(host.agent());
        page.script.realm_serial = Some(host.realm_serial());
        self.bind_shared_frame_proxy_documents(page);
        host
    }

    fn shared_agent_for(&self, page: &Page) -> Option<rabbithole_script::Agent> {
        if page.frame_depth == 0 || !self.shared_frame_agents {
            return None;
        }
        let origin = crate::frames::frame_access_origin(page, true)?;
        for p in crate::frames::ancestors() {
            // SAFETY: live while this frame is processed (see
            // `frames::ancestor_page`); only read here.
            let p = unsafe { &*p };
            if p.frame_id == page.frame_id || crate::frames::frame_access_origin(p, true).as_ref() != Some(&origin) {
                continue;
            }
            if let Some(agent) = &p.script.agent {
                return Some(agent.clone());
            }
        }
        // No same-origin ancestor has scripts yet: make the agent of the
        // nearest one now, its document's realm comes when it needs one.
        for p in crate::frames::ancestors() {
            // SAFETY: as above; the ancestor is only reachable here while
            // this frame is processed detached from it.
            let p = unsafe { &mut *p };
            if p.frame_id != page.frame_id && crate::frames::frame_access_origin(p, true).as_ref() == Some(&origin) && p.script.realm_serial.is_none() {
                let agent = rabbithole_script::Agent::new_for_page();
                p.script.agent = Some(agent.clone());
                return Some(agent);
            }
        }
        None
    }

    /// The load was stopped: no more of its scripts run, and nothing waits for
    /// them any longer.
    pub fn stop_page_scripts(&self, page: &mut Page) {
        page.advance_parser_position(None);
    }

    /// Are load-time scripts still waiting to run?
    pub fn page_scripts_pending(&self, page: &Page) -> bool {
        page.script.pending_scripts.is_some()
    }

    /// A load-time script that [`Page::waits_for_script`] may be about has
    /// its source, or failed.
    pub fn script_arrived(&self, page: &mut Page, script: ScriptSource) {
        let queued = page.script.pending_scripts.iter_mut().flatten().find(|s| s.node == script.node && s.is_coming());
        if let Some(place) = queued {
            *place = script;
        }
    }

    /// Run queued load-time scripts until `slice` has passed or the next one
    /// is still to come, a module's imports included ([`Engine::script_arrived`]; at least one;
    /// `None`: all of them). The event loop can paint and handle input
    /// between slices, as a parser yielding between scripts would. Returns
    /// the outcome once the last classic or deferred script ran and
    /// DOMContentLoaded fired; None while those scripts or the event remain.
    pub fn run_page_scripts_for(&self, page: &mut Page, slice: Option<std::time::Duration>) -> Option<ScriptOutcome> {
        let mut queue = page.script.pending_scripts.take()?;
        let Some(mut host) = page.script.host.take() else {
            return Some(ScriptOutcome::default());
        };
        let start = std::time::Instant::now();
        let parsed = {
            let mut env = EngineEnv { engine: self, page };
            // Watchdog: each script, listener and microtask checkpoint is a
            // task with its own budget (rabbithole_script::task_budget, plus
            // 2 s per MB for scripts; forced layout and synchronous loads
            // do not count), so a runaway script is stopped without failing
            // the scripts after it.
            env.page.script.graph_waits = false;
            let mut while_parsing = false;
            loop {
                // The next in order is not here: what came after it waits.
                if slice.is_some() && queue.front().is_some_and(ScriptSource::is_coming) {
                    break;
                }
                if slice.is_some() && Self::module_graph_coming(&mut host, &mut env, &mut queue) {
                    env.page.script.graph_waits = true;
                    break;
                }
                let Some(s) = queue.pop_front() else { break };
                let blocking = s.runs_during_parse();
                while_parsing = blocking;
                Self::run_load_time_script(&mut host, &mut env, s);
                if blocking {
                    let next = queue.front().filter(|script| script.runs_during_parse()).map(|script| script.node);
                    env.page.advance_parser_position(next);
                    if env.page.frames.advance_parser_lazy_frames(next) {
                        // Capture each parser span after the previous
                        // script and its jobs, before the next script.
                        env.page.script.host = Some(host);
                        self.sync_frames(env.page);
                        host = env.page.script.host.take().expect("frame reconciliation retains the script host");
                    }
                }
                if slice.is_some_and(|d| start.elapsed() >= d) && !queue.is_empty() {
                    break;
                }
            }
            // DOMContentLoaded is a task of its own (HTML "the end", step 6): after a long
            // script the event loop gets a turn first. (Not after a deferred script: there other
            // browsers fire it at once, and pages know no frame in between.)
            let parsed = queue.is_empty() && !(while_parsing && slice.is_some() && start.elapsed() >= PARSED_TURN);
            if parsed {
                host.document_parsed(&mut env);
            }
            host.realm().set_deadline(None);
            parsed
        };
        page.script.parsed_held = !parsed && queue.is_empty();
        page.script.host = Some(host);
        if parsed {
            Some(self.finish_parsed_document(page))
        } else {
            // The embedder paints what the scripts built so far (painting
            // flushes style and layout); requests made by the scripts stay
            // on the page for the final settle.
            page.script.pending_scripts = Some(queue);
            None
        }
    }

    /// What a script is called: an inline one after its document.
    fn script_name(script: &ScriptSource, page: &Page) -> String {
        script.url.as_ref().map(|u| u.to_string()).unwrap_or_else(|| format!("{}#inline", page.url))
    }

    /// Content Security Policy (script-src-elem) for parser-inserted scripts,
    /// asked once: a blocked external script fails, a blocked inline one does
    /// not run.
    fn prepare_script(host: &mut ScriptHost, env: &mut EngineEnv<'_>, script: &mut ScriptSource) {
        if std::mem::replace(&mut script.prepared, true) {
            return;
        }
        if !script.failed && script.node != Document::ROOT && host.csp_blocks_script(env, script.node, script.url.as_ref(), &script.source) {
            if script.url.is_some() {
                script.failed = true;
            } else {
                script.source.clear();
            }
        }
    }

    /// What the imports of a script that may run depend on.
    fn note_script(host: &mut ScriptHost, page: &Page, script: &ScriptSource, name: &str) {
        if script.node != Document::ROOT {
            host.note_script_nonce(name, script.node, &page.doc);
        }
        if script.is_module && script.url.is_some() && script.cors == Some(true) {
            host.include_module_credentials(name);
        }
    }

    /// Whether module script `script`, which is here itself, waits for a module
    /// it imports. The first call requests them.
    fn waits_for_imports(host: &mut ScriptHost, env: &mut EngineEnv<'_>, script: &mut ScriptSource) -> bool {
        if !script.is_module || script.failed || script.node == Document::ROOT {
            return false;
        }
        Self::prepare_script(host, env, script);
        if script.failed || script.source.is_empty() {
            return false;
        }
        let name = Self::script_name(script, env.page);
        Self::note_script(host, env.page, script, &name);
        host.module_graph_coming(env, script.node, &script.source, &name, script.url.is_some())
    }

    /// Whether the first of `queue` is a module script that waits for what it
    /// imports. The modules after it get theirs meanwhile.
    fn module_graph_coming(host: &mut ScriptHost, env: &mut EngineEnv<'_>, queue: &mut VecDeque<ScriptSource>) -> bool {
        if queue.front().is_none_or(|s| !s.is_module) {
            return false;
        }
        let mut waits = queue.iter_mut().filter(|s| !s.is_coming()).map(|s| Self::waits_for_imports(host, env, s));
        let first = waits.next().unwrap_or(false);
        waits.for_each(drop);
        first
    }

    /// Look whether the next load-time script has its imports now.
    fn poll_script_graph(&self, page: &mut Page) {
        let Some(mut host) = page.script.host.take() else { return };
        let mut queue = page.script.pending_scripts.take();
        let waits = queue.as_mut().is_some_and(|queue| Self::module_graph_coming(&mut host, &mut EngineEnv { engine: self, page }, queue));
        host.realm().set_deadline(None);
        page.script.pending_scripts = queue;
        page.script.graph_waits = waits;
        page.script.host = Some(host);
    }

    fn run_load_time_script(host: &mut ScriptHost, env: &mut EngineEnv<'_>, script: ScriptSource) {
        let name = Self::script_name(&script, env.page);
        let debug = std::env::var_os("RH_DEBUG_SCRIPTS").is_some();
        if debug {
            eprintln!("[script] start {name} ({} bytes)", script.source.len());
        }
        let t = std::time::Instant::now();
        let async_document = (script.is_async && script.url.is_some()).then(|| env.page.doc.weak_identity());
        if async_document.is_some() {
            host.set_running_async_script(true);
        }
        if script.is_module {
            host.mark_script_ran(script.node);
            host.set_current_script(None);
        } else {
            host.set_current_script(Some(script.node));
        }
        env.page.set_load_script_runs(true);
        let mut script = script;
        Self::prepare_script(host, env, &mut script);
        let mut fetched = !script.failed;
        if !script.failed {
            Self::note_script(host, env.page, &script, &name);
            if script.node != Document::ROOT {
                if script.url.is_none() {
                    if let Some(text) = rabbithole_script::js::srcshare::share_large(&script.source) {
                        env.page.doc.share_script_text(script.node, text);
                    }
                }
            }
            if script.is_module {
                fetched = host.run_module_element(env, script.node, &script.source, &name, script.url.is_some());
            } else if script.opaque {
                let _ = host.run_muted_script(env, &script.source, &name);
            } else {
                let _ = host.run_script(env, &script.source, &name, false);
            }
            // The checkpoint that ends a classic script still has it as
            // `document.currentScript` (HTML, "execute the script element").
            if !script.is_module {
                host.run_jobs(env);
            }
        }
        host.set_current_script(None);
        host.run_jobs(env);
        if async_document.is_some() {
            host.set_running_async_script(false);
        }
        // An external script fires its load/error event once its result
        // and the microtask checkpoint have run; an inline module only fires
        // error, for an import that could not be fetched.
        if (script.url.is_some() || (script.is_module && !script.failed && !fetched)) && script.node != Document::ROOT
            && async_document.is_none_or(|doc| doc.is_for(&env.page.doc))
        {
            let event_type = if fetched { "load" } else { "error" };
            host.realm().begin_task();
            host.dispatch_event(env, script.node, event_type, EventInit::simple(false, false));
            host.run_jobs(env);
        }
        env.page.set_load_script_runs(false);
        if debug {
            eprintln!("[script] done  {name} in {:?}", t.elapsed());
        }
    }

    fn tick_async_scripts(&self, page: &mut Page) -> ScriptOutcome {
        if (page.script.pending_scripts.is_some() && !page.waits_for_script()) || page.script.host.is_none() {
            return ScriptOutcome::default();
        }
        if page.script.async_scripts.is_none() {
            return ScriptOutcome::default();
        }
        let Some(loads) = page.script.async_scripts.as_mut() else { return ScriptOutcome::default() };
        let now = self.start.elapsed().as_secs_f64() * 1000.0;
        loads.poll(now);
        let mut candidates = std::mem::take(&mut loads.waiting);
        candidates.extend(loads.ready.pop_front());
        if candidates.is_empty() {
            return ScriptOutcome::default();
        }
        let mut host = page.script.host.take().expect("checked above");
        // The first that has its imports runs; the others wait for theirs.
        let mut next = None;
        let mut waiting = Vec::new();
        for mut script in candidates {
            if next.is_some() || Self::waits_for_imports(&mut host, &mut EngineEnv { engine: self, page }, &mut script) {
                waiting.push(script);
            } else {
                next = Some(script);
            }
        }
        if let Some(loads) = page.script.async_scripts.as_mut() {
            loads.recheck = next.is_some() && !waiting.is_empty();
            loads.waiting = waiting;
        }
        let Some(script) = next else {
            host.realm().set_deadline(None);
            page.script.host = Some(host);
            return ScriptOutcome::default();
        };
        Self::run_load_time_script(&mut host, &mut EngineEnv { engine: self, page }, script);
        host.realm().set_deadline(None);
        page.script.host = Some(host);
        if page.script.async_scripts.as_deref().is_some_and(AsyncScriptLoads::is_empty) {
            page.script.async_scripts = None;
        }
        self.settle(page, false)
    }

    /// Complete a document that did not need a load-time script queue.
    /// A realm created by an early console evaluation still receives its
    /// real ready/load events once; a later realm starts already complete.
    pub(crate) fn complete_document_without_scripts(&self, page: &mut Page) -> ScriptOutcome {
        if page.script.load_complete || page.script.waiting_for_load { return ScriptOutcome::default(); }
        if let Some(mut host) = page.script.host.take() {
            host.document_parsed(&mut EngineEnv { engine: self, page });
            page.script.host = Some(host);
        }
        self.finish_parsed_document(page)
    }

    /// Initial parser work (including its script and microtask checkpoints)
    /// and dynamic DOM insertion only enqueue candidates. Focus is applied
    /// after a layout opportunity, once per top-level document.
    fn flush_document_autofocus(&self, page: &mut Page) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        if page.frame_depth != 0 || !page.doc.has_autofocus_candidates() {
            return out;
        }
        if page.script.pending_navigation.is_some() {
            return out;
        }
        let fragment = page.location_url().fragment;
        if page.state.focused.is_some() || fragment.as_deref().is_some_and(|fragment| {
            page.anchor_node(&rabbithole_net::percent_decode(fragment)).is_some()
        }) {
            page.doc.stop_document_autofocus();
            return out;
        }

        self.flush_style(page);
        if page.incr.dirty() {
            self.relayout_only(page);
            out.relayout = true;
        }
        let candidates = page.doc.take_autofocus_candidates();
        if let Some(target) = candidates.into_iter().find_map(|node| page.document_autofocus_target(node)) {
            // Focus listeners can open dialogs, insert further candidates or
            // navigate. Consume document autofocus before firing them.
            page.doc.stop_document_autofocus();
            out.merge(self.focus_element(page, Some(target)));
        }
        out
    }

    fn finish_parsed_document(&self, page: &mut Page) -> ScriptOutcome {
        // The initial layout discovered parser-inserted frames. Include
        // children added or removed by scripts and DOMContentLoaded listeners.
        page.frames.advance_parser_lazy_frames(None);
        page.script.before_scripts = false;
        page.advance_parser_position(None);
        self.sync_frames(page);
        let mut out = self.flush_document_autofocus(page);
        // Prefetched images are already available, but their listeners
        // must run before the window and owning iframe report completion.
        out.merge(self.fire_image_events(page, true));
        // Images inserted by scripts (or DOMContentLoaded listeners) start
        // their requests once styled: they delay the load event too. (Frame
        // documents are styled by their owner, which knows their visibility
        // for lazy loading.)
        if page.frame_depth == 0 {
            self.restyle(page);
        }
        if page.has_load_delaying_resource() {
            page.script.waiting_for_load = true;
            // (A style that is added while an inserted script is awaited does
            // not hold the thread; `load` waits for it too.)
            page.resources.background |= page.inserted_scripts_wait();
            out.merge(self.settle(page, false));
        } else {
            out.merge(self.finish_window_load(page));
        }
        out
    }

    fn finish_window_load(&self, page: &mut Page) -> ScriptOutcome {
        page.script.load_complete = true;
        page.cosmetic_rescan = true;
        if let Some(early) = page.early.take() {
            early.clear();
        }
        let restore = std::mem::take(&mut page.script.form_restore);
        let Some(mut host) = page.script.host.take() else {
            page.script.form_restored = page.restore_form_state(&restore);
            page.resources.background = true;
            return ScriptOutcome::default();
        };
        {
            host.fire_load(&mut EngineEnv { engine: self, page });
            // As Chrome: after `load`, before `pageshow`, without events.
            if !restore.is_empty() {
                page.script.form_restored = page.restore_form_state(&restore);
            }
            let mut env = EngineEnv { engine: self, page };
            host.fire_pageshow(&mut env);
            host.run_jobs(&mut env);
        }
        page.script.host = Some(host);
        let out = self.settle(page, false);
        // From now on stylesheets and fonts load in the background (as
        // browsers, resources requested before `load` delay it).
        page.resources.background = page.script.load_complete;
        out
    }

    /// Run due timers, rAF callbacks and microtasks. Call from the UI loop;
    /// `Page::next_script_due` says when the next call is needed.
    pub fn tick(&self, page: &mut Page) -> ScriptOutcome {
        let out = self.tick_tasks(page, None).1;
        if let Some(host) = page.script.host.as_mut() {
            host.gc_after_task();
        }
        out
    }

    /// HTML "update the rendering" before painting a frame: the Resize /
    /// Intersection observer steps run against the current layout (when
    /// observers are active and something changed), and what their
    /// callbacks change is restyled, so the painted frame never shows the
    /// state before them. Embedders call this right before painting.
    pub fn update_rendering(&self, page: &mut Page) -> ScriptOutcome {
        page.styles.position_memory.get_mut().record();
        let mut out = ScriptOutcome::default();
        if page.autofocus_due() {
            out.merge(self.flush_document_autofocus(page));
        }
        // Relevancy is determined as the rendering updates.
        if self.content_relevancy_stale(page) && self.update_content_relevancy(page) {
            self.rebuild_display_list(page);
        }
        out.merge(self.fire_content_visibility_events(page));
        self.update_scroll_states(page);
        out.merge(self.fire_snap_events(page));
        let Some(mut host) = page.script.host.take() else {
            return out;
        };
        let now = self.start.elapsed().as_secs_f64() * 1000.0;
        let ran = {
            let mut env = EngineEnv { engine: self, page };
            let ran = host.update_rendering(&mut env, now);
            host.realm().set_deadline(None);
            ran
        };
        page.script.host = Some(host);
        if ran {
            out.merge(self.settle(page, false));
        }
        out
    }

    fn flush_focus_fixup(&self, page: &mut Page) -> ScriptOutcome {
        if page.script.focus_fixup_pending.is_none() {
            return ScriptOutcome::default();
        }
        // A later script or microtask may have moved focus or made the
        // element visible again since the synchronous style update.
        self.flush_style(page);
        if let Some(node) = page.script.focus_fixup_pending.take() {
            if page.state.focused == Some(node) && page.doc.is_connected(node) && !page.focus_target_is_rendered(node) {
                return self.focus_element(page, None);
            }
        }
        ScriptOutcome::default()
    }

    /// Resource Timing: hand the document's finished fetches to it (one
    /// lock when nothing finished). What the document may see of each is
    /// decided here, before any script.
    pub(crate) fn deliver_resource_timings(&self, page: &mut Page) {
        // Without a realm yet, the records wait for it (the queue is bounded
        // and goes with the document).
        if page.script.host.is_none() {
            return;
        }
        let events = {
            let mut queue = page.resource_timings.lock().unwrap();
            if queue.is_empty() {
                return;
            }
            std::mem::take(&mut **queue)
        };
        let Some(mut host) = page.script.host.take() else { return };
        let origin = crate::frames::serialize_origin(&crate::frames::page_origin(page));
        let records: Vec<_> = events.into_iter().map(|e| resource_timing_record(e, &origin, self.start)).collect();
        {
            let mut env = EngineEnv { engine: self, page };
            host.deliver_resource_timings(&mut env, &records);
        }
        page.script.host = Some(host);
    }

    fn tick_tasks(&self, page: &mut Page, console_deadline: Option<std::time::Instant>) -> (Result<(), String>, ScriptOutcome) {
        let tick_start = std::time::Instant::now();
        // Only DOMContentLoaded is left of the load-time scripts ([`PARSED_TURN`]):
        // it comes before the timers and answers that became due meanwhile.
        if page.script.parsed_held && console_deadline.is_none() {
            return (Ok(()), ScriptOutcome::default());
        }
        // The `load` event held back last time: a task of its own, before
        // whatever became due since. (Something requested in between can
        // delay it again.)
        if std::mem::take(&mut page.script.load_held) && console_deadline.is_none()
            && page.script.waiting_for_load && !page.has_load_delaying_resource()
        {
            TICK_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            page.push_geometry_stamp();
            page.script.waiting_for_load = false;
            return (Ok(()), self.finish_window_load(page));
        }
        // A script's load/error handler can read its timing. Poll responses
        // first so none arriving after the timing drain can run this tick.
        if let Some(host) = page.script.host.as_mut() {
            host.poll_script_fetches(self.loader.fetcher.signal.as_ref());
        }
        TICK_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        page.styles.position_memory.get_mut().record();
        page.push_geometry_stamp();
        self.deliver_resource_timings(page);
        // Images first: install finished background loads, fire their
        // events and advance animations.
        let mut images_changed = self.poll_images(page);
        let installed = images_changed;
        // Stylesheets and web fonts that arrived (or font block periods
        // that ended).
        if self.poll_resources(page) {
            images_changed = true;
        }
        let mut img_out = ScriptOutcome::default();
        if images_changed {
            self.relayout_only(page);
            self.shrink_oversized_images(page);
        }
        if installed {
            use std::sync::atomic::Ordering::Relaxed;
            crate::IMAGE_INSTALLS.fetch_add(1, Relaxed);
            crate::IMAGE_INSTALL_US.fetch_add(tick_start.elapsed().as_micros() as u64, Relaxed);
        }
        // Events queued by fetches finished now, or by sources installed
        // straight from the cache during an earlier restyle.
        if images_changed || !page.image_state.events.is_empty() {
            img_out = self.fire_image_events(page, false);
        }
        if self.advance_animations(page) {
            page.invalidate_video_foreground();
            images_changed = true;
        }
        // CSS transitions / animations, then their events (before
        // animation frame callbacks, as in "update the rendering").
        if self.advance_css_animations(page) {
            images_changed = true;
        }
        let anim_out = self.dispatch_animation_events(page);
        let mut scroll_anim_out = self.settle_user_scrolls(page);
        scroll_anim_out.merge(self.advance_scroll_animations(page));
        let link_out = self.fire_link_events(page);
        let resize_out = self.fire_resize_event(page);
        let mut scroll_out = self.fire_scroll_events(page);
        // (Also in a page that is not painted: they ask for the next tick.)
        scroll_out.merge(self.fire_content_visibility_events(page));
        scroll_out.merge(self.fire_snap_events(page));
        let mut out = self.flush_focus_fixup(page);
        let (result, script_out) = if let Some(deadline) = console_deadline {
            let now = self.start.elapsed().as_secs_f64() * 1000.0;
            let result = if page.script.host.is_some() {
                self.with_console_host(page, |host, env| host.pump_console_tasks(env, now, deadline))
            } else { Ok(()) };
            (result, self.settle(page, false))
        } else { (Ok(()), self.tick_scripts(page)) };
        out.merge(script_out);
        // A layout or tree change under a still pointer changes what it is over.
        let modifiers = page.pointer.modifiers;
        self.refresh_pointer_hover(page, &mut out, modifiers, true);
        // Script animations updated by this frame.
        if page.anim.script.is_some() && self.sync_script_animations(page) {
            images_changed = true;
        }
        self.notify_script_animations(page);
        self.sync_moved_images(page);
        out.merge(link_out);
        out.merge(resize_out);
        out.merge(scroll_out);
        out.merge(anim_out);
        out.merge(scroll_anim_out);
        if console_deadline.is_none_or(|deadline| std::time::Instant::now() < deadline) {
            if page.script.graph_waits {
                self.poll_script_graph(page);
            }
            if page.script.async_scripts.is_some() {
                out.merge(self.tick_async_scripts(page));
            }
            let frames_out = self.tick_frames(page);
            out.merge(frames_out);
            if out.navigation.is_none() && page.autofocus_due() {
                out.merge(self.flush_document_autofocus(page));
            }
            if page.script.waiting_for_load {
                page.resources.background |= page.inserted_scripts_wait();
            }
            if page.script.waiting_for_load && !page.has_load_delaying_resource() {
                // The event is a task of its own (HTML "the end", step 9).
                // After a long tick the embedder paints and handles input
                // first; the timers, network events and their microtasks of
                // this tick are done, as they would be without the pause.
                if page.frame_depth == 0 && console_deadline.is_none() && tick_start.elapsed() >= LOAD_TURN {
                    page.script.load_held = true;
                } else {
                    page.script.waiting_for_load = false;
                    out.merge(self.finish_window_load(page));
                    page.script.frame_load_pending = page.frame_depth > 0;
                }
            }
        }
        out.relayout |= images_changed || img_out.relayout;
        if out.navigation.is_none() {
            out.navigation = img_out.navigation;
        }
        out.new_windows.extend(img_out.new_windows);
        out.dialogs.extend(img_out.dialogs);
        if out.scroll_to.is_none() {
            out.scroll_to = img_out.scroll_to;
        }
        out.visual_to = out.visual_to.or(img_out.visual_to);
        (result, out)
    }

    /// Idle time until `deadline` (nothing due before it): garbage
    /// collector work for the page's realm and its frames'. Returns
    /// whether collector work remains.
    pub fn idle_gc(&self, page: &mut Page, deadline: std::time::Instant) -> bool {
        let mut more = false;
        if let Some(h) = page.script.host.as_mut() {
            more |= h.gc_idle(deadline);
            // Workers have no idle moments of their own: their heaps are
            // collected and trimmed here, also when only they were active.
            more |= h.gc_idle_workers(deadline);
        }
        for c in page.frames.children.iter_mut() {
            if let Some(child) = c.page.as_mut() {
                more |= self.idle_gc(child, deadline);
            }
        }
        more
    }

    /// For embedders without idle time, when nothing is waited for: the
    /// collection cycle that is owed after one under script (see
    /// `Realm::gc_after_task`), to its end or until `deadline`. Returns
    /// whether more remains.
    pub fn finish_owed_gc(&self, page: &mut Page, deadline: std::time::Instant) -> bool {
        let mut more = page.script.host.as_mut().is_some_and(|h| h.finish_owed_gc(deadline));
        for c in page.frames.children.iter_mut() {
            if let Some(child) = c.page.as_mut() {
                more |= self.finish_owed_gc(child, deadline);
            }
        }
        more
    }

    /// Ask for one full idle-time collection in the page's realm and its
    /// frames' (carried out by later `idle_gc` calls).
    pub fn request_idle_gc(&self, page: &mut Page) {
        if let Some(h) = page.script.host.as_mut() {
            h.request_idle_gc();
        }
        for c in page.frames.children.iter_mut() {
            if let Some(child) = c.page.as_mut() {
                self.request_idle_gc(child);
            }
        }
    }

    fn tick_scripts(&self, page: &mut Page) -> ScriptOutcome {
        let started = std::time::Instant::now();
        let now = started.saturating_duration_since(self.start).as_secs_f64() * 1000.0;
        if page.script.hog.deferred_until().is_some_and(|until| now < until) {
            return ScriptOutcome::default();
        }
        let Some(mut host) = page.script.host.take() else {
            return ScriptOutcome::default();
        };
        let is_frame = page.frame_depth > 0;
        let expiries = if is_frame { host.watchdog_expiry_count() } else { 0 };
        let saved_budget = page.script.hog.task_budget().and_then(|budget| {
            let realm = host.realm();
            let previous = realm.task_budget?;
            realm.set_task_budget(Some(previous.min(budget)));
            Some(previous)
        });
        {
            let mut env = EngineEnv { engine: self, page };
            // run_timers gives every callback its own watchdog budget and
            // yields after a time slice (timers still due run next tick).
            if std::env::var_os("RH_DEBUG_SCRIPTS").is_some() {
                eprintln!("[tick] run_timers start");
            }
            let timers = std::time::Instant::now();
            let ran = host.run_timers_after_script_poll(&mut env, now);
            if std::env::var_os("RH_DEBUG_SCRIPTS").is_some() {
                eprintln!("[tick] run_timers done (ran={ran})");
            }
            if ran {
                host.run_jobs(&mut env);
                let us = timers.elapsed().as_micros() as u64;
                crate::SCRIPT_TIMER_US.fetch_add(us, std::sync::atomic::Ordering::Relaxed);
                crate::SCRIPT_TIMER_MAX_US.fetch_max(us, std::sync::atomic::Ordering::Relaxed);
            }
            host.realm().set_deadline(None);
        }
        if let Some(previous) = saved_budget {
            host.realm().set_task_budget(Some(previous));
        }
        if is_frame {
            let finished = std::time::Instant::now();
            let aborted = host.watchdog_expiry_count() > expiries;
            let now_ms = finished.saturating_duration_since(self.start).as_secs_f64() * 1000.0;
            page.script.hog.record(finished.saturating_duration_since(started), aborted, now_ms);
        }
        page.script.host = Some(host);
        self.settle(page, false)
    }

    /// Queue `load` / `error` events for `<link>` elements whose resource
    /// finished (stylesheets: once fetched into the cache by the last
    /// style flush; image preloads: separately by the image queue; other
    /// `modulepreload` / `preload` / `prefetch`: right away).
    /// Loaders such as Vite's preload helper await a stylesheet link's
    /// `load` before importing the module that needs it.
    ///
    /// The flush that sees the `<link>` change can be a forced one inside a
    /// script (`offsetHeight` after the insertion), while the script host
    /// is out of the page: the events are still queued then, and fired
    /// when the script returns. Later flushes do not look again.
    pub(crate) fn queue_link_events(&self, page: &mut Page) {
        const REFUSED_STYLE: &str = "\u{0}refused";
        if !self.scripting {
            return;
        }
        let mut roots = vec![Document::ROOT];
        roots.extend(page.doc.connected_shadow_roots());
        // Nothing to look at since every element had its event: what is read
        // below changes with the sheet generation, the trees and the base
        // URL.
        let seen = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            page.doc.sheet_gen().hash(&mut h);
            roots.hash(&mut h);
            page.doc.blocked_sheets.len().hash(&mut h);
            page.base_url.to_string().hash(&mut h);
            h.finish()
        };
        if let Some((_, image_preload)) = page.script.links_seen.filter(|s| s.0 == seen) {
            page.image_state.preloads_dirty |= image_preload;
            return;
        }
        if let Some((_, image_preload, keys)) = page.script.links_wait.as_ref().filter(|w| w.0 == seen) {
            let caches = self.loader.caches.lock().unwrap();
            if !keys.iter().any(|k| caches.css.contains_key(k)) {
                page.image_state.preloads_dirty |= *image_preload;
                return;
            }
        }
        page.script.links_seen = None;
        page.script.links_wait = None;
        page.script.link_scans += 1;
        let mut image_preload = false;
        let mut waiting = Vec::new();
        let mut found: Vec<(NodeId, String, bool, u64)> = Vec::new();
        let context = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            page.base_url.to_string().hash(&mut h);
            crate::frames::page_origin(page).hash(&mut h);
            h.finish()
        };
        let mut style_events: Vec<NodeId> = Vec::new();
        for root in roots {
            for n in page.doc.descendants(root) {
                let Some(el) = page.doc.element(n) else { continue };
                if el.tag == "style" {
                    // A `<style>` fires `load` once its sheet (and its
                    // `@import`s, resolved while collecting) is in place;
                    // new text fires again.
                    let ty = el.attr("type").map(str::trim).unwrap_or("");
                    if el.attr("disabled").is_some() || !(ty.is_empty() || ty.eq_ignore_ascii_case("text/css")) || page.doc.blocked_sheets.contains(&n) {
                        continue;
                    }
                    let key = {
                        use std::hash::{Hash, Hasher};
                        let mut h = std::collections::hash_map::DefaultHasher::new();
                        page.doc.text_content(n).hash(&mut h);
                        format!("\u{0}style{:x}", h.finish())
                    };
                    if page.script.link_loads.get(&n) != Some(&key) {
                        page.script.link_loads.insert(n, key);
                        style_events.push(n);
                    }
                    continue;
                }
                if el.tag != "link" {
                    continue;
                }
                let rel = el.attr("rel").unwrap_or("").to_ascii_lowercase();
                let sheet = rel.split_ascii_whitespace().any(|r| r == "stylesheet");
                let preload = rel.split_ascii_whitespace().any(|r| matches!(r, "modulepreload" | "preload" | "prefetch"));
                if !(sheet || preload) || el.attr("disabled").is_some() {
                    continue;
                }
                if crate::images::is_image_preload(&page.doc, n) {
                    page.image_state.preloads_dirty = true;
                    image_preload = true;
                    continue;
                }
                let Some(href) = el.attr("href").map(str::trim).filter(|h| !h.is_empty()) else { continue };
                let source = {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    (context, href, sheet, el.attr("crossorigin")).hash(&mut h);
                    h.finish()
                };
                if page.script.link_sources.get(&n) == Some(&source) {
                    continue;
                }
                let Some(url) = page.base_url.join(href) else { continue };
                let cors = sheet.then(|| crate::link_cors(&url, el.attr("crossorigin"))).flatten();
                let key = crate::page_css_key(page, &url, cors);
                if page.script.link_loads.get(&n) == Some(&key) {
                    page.script.link_sources.insert(n, source);
                    continue;
                }
                found.push((n, key, sheet, source));
            }
        }
        // A `<style>` element refused by Content Security Policy fires
        // `error` once.
        if !page.doc.blocked_sheets.is_empty() {
            let refused: Vec<NodeId> = page.doc.blocked_sheets.iter().copied().filter(|&n| page.doc.is_element(n, "style") && page.script.link_loads.get(&n).is_none_or(|k| k != REFUSED_STYLE)).collect();
            for n in refused {
                page.script.link_loads.insert(n, REFUSED_STYLE.to_string());
                page.script.link_events.push((n, "error"));
            }
        }
        for n in style_events {
            page.script.link_events.push((n, "load"));
        }
        if found.is_empty() {
            page.script.links_seen = Some((seen, image_preload));
            return;
        }
        let caches = self.loader.caches.lock().unwrap();
        for (n, key, sheet, source) in found {
            let ev = if sheet && self.loader.load_stylesheets {
                if !page.doc.blocked_sheets.is_empty() && page.doc.blocked_sheets.contains(&n) {
                    // Refused by Content Security Policy or integrity.
                    "error"
                } else if !page.local_files && key.starts_with("file:") {
                    // Never fetched: see `Loader::may_use`.
                    "error"
                } else if let Some(entry) = caches.css.get(&key) {
                    page.script.linked_sheets.insert(n, (key.clone(), entry.clone()));
                    // The element has its sheet (or none) from now on:
                    // forget what `link.sheet` answered before.
                    page.doc.bump_sheet_gen();
                    if entry.failed { "error" } else { "load" }
                } else {
                    // Not fetched (yet): the next flush that collects it fires.
                    waiting.push(key);
                    continue;
                }
            } else {
                "load"
            };
            page.script.link_loads.insert(n, key);
            page.script.link_sources.insert(n, source);
            page.script.link_events.push((n, ev));
        }
        if waiting.is_empty() {
            page.script.links_seen = Some((seen, image_preload));
        } else {
            page.script.links_wait = Some((seen, image_preload, waiting));
        }
    }

    /// Deliver the current batch before animation callbacks. Taking the
    /// queue up front also isolates any new scrolls initiated by a
    /// listener, even if they target a later entry of this same batch.
    /// HTML "run the resize steps": a document whose viewport changed fires
    /// `resize` at its window before the scroll steps.
    fn fire_resize_event(&self, page: &mut Page) -> ScriptOutcome {
        let media_changed = std::mem::take(&mut page.script.media_changed);
        if !page.frame_resize_due() {
            // (No `resize`, but media query lists look again.)
            return if media_changed { self.dispatch_window_event(page, "rh-mediachange") } else { ScriptOutcome::default() };
        }
        let first = page.script.resize_seen.is_none();
        page.script.resize_seen = Some((page.viewport.width, page.viewport.height));
        if first && !media_changed {
            return ScriptOutcome::default();
        }
        if first {
            return self.dispatch_window_event(page, "rh-mediachange");
        }
        let mut out = self.dispatch_window_event(page, "resize");
        // Media queries are evaluated after the resize steps (HTML §8.1.7.3).
        out.merge(self.dispatch_window_event(page, "rh-mediachange"));
        out
    }

    fn fire_scroll_events(&self, page: &mut Page) -> ScriptOutcome {
        let viewport = std::mem::take(&mut page.script.scroll_event_pending);
        let viewport_end = std::mem::take(&mut page.script.scrollend_event_pending);
        let mut elements = page.script.element_scrolls.take().filter(|s| s.document.is_for(&page.doc));
        let mut out = ScriptOutcome::default();
        if !viewport && !viewport_end && elements.is_none() {
            return out;
        }
        if let Some(s) = &mut elements {
            if viewport || viewport_end { s.push(Document::ROOT); }
        }
        let targets = elements.as_ref().map_or(&[Document::ROOT][..], |s| s.targets.as_slice());
        let document = page.doc.weak_identity();
        // Instant movements complete in this update. CSSOM View §13
        // appends their scrollend events after pending scroll events.
        for event in ["scroll", "scrollend"] {
            if event == "scrollend" {
                // (CSS Scroll Snap 2: the snap events come first.)
                out.merge(self.fire_snap_events(page));
            }
            for &target in targets {
                if !document.is_for(&page.doc) { return out; }
                if target == Document::ROOT {
                    if event == "scroll" && viewport {
                        out.merge(self.dispatch_window_event(page, event));
                    } else if event == "scrollend" && viewport_end {
                        out.merge(self.dispatch_dom_event(page, target, event, plain_init(false)));
                    }
                } else if event == "scrollend" && elements.as_ref().is_some_and(|s| s.going_on.contains(&target)) {
                    // (Fired when the user's scroll settles.)
                } else if target < page.doc.node_count() && page.doc.element(target).is_some() {
                    // A detached element can still have event listeners.
                    out.merge(self.dispatch_dom_event(page, target, event, EventInit::simple(false, false)));
                }
            }
        }
        out
    }

    /// Fire the queued `<link>` `load` / `error` events.
    fn fire_link_events(&self, page: &mut Page) -> ScriptOutcome {
        // The page was built before its scripts arrived (progressive
        // loading): the load-time scripts, which install the listeners a
        // parser-inserted `<link>` fires its `load` at, have not started
        // yet. Keep the events queued until they have, or a loader waiting
        // for stylesheet load events (a capture listener on the document,
        // or listeners added by a deferred script) never starts.
        if self.scripting && page.holds_link_events() {
            return ScriptOutcome::default();
        }
        // Content Security Policy violations of styles first: the report
        // task was queued before the error.
        if !page.csp_style_violations.is_empty() && page.script.host.is_some() {
            for v in std::mem::take(&mut page.csp_style_violations) {
                let Some(mut host) = page.script.host.take() else { break };
                {
                    let mut env = EngineEnv { engine: self, page };
                    match &v.url {
                        Some(url) if !v.found.is_empty() => host.csp_report_found(&mut env, v.node, url, &v.found),
                        url => {
                            host.csp_report_style(&mut env, v.node, v.effective, url.as_ref(), &v.source);
                        }
                    }
                    host.run_jobs(&mut env);
                }
                page.script.host = Some(host);
            }
        }
        let events = std::mem::take(&mut page.script.link_events);
        let mut out = ScriptOutcome::default();
        for (n, ev) in events {
            if !page.doc.is_connected(n) {
                continue;
            }
            if page.doc.is_element(n, "style") {
                // Most `<style>` elements have nobody listening.
                let Some(mut host) = page.script.host.take() else { continue };
                let wanted = page.doc.attr(n, "onload").is_some() || host.element_has_any_listener(n) || {
                    let mut env = EngineEnv { engine: self, page };
                    host.has_event_handler(&mut env, n, ev)
                };
                page.script.host = Some(host);
                if !wanted {
                    continue;
                }
            }
            let o = self.dispatch_event(page, n, ev, EventInit { bubbles: false, cancelable: false, detail: None });
            out.merge(o);
        }
        out
    }

    /// Dispatch a DOM event to scripts. Returns whether the default action
    /// was prevented (plus any relayout/navigation side effects).
    pub fn dispatch_event(&self, page: &mut Page, target: NodeId, event_type: &str, init: EventInit) -> ScriptOutcome {
        if event_type == "scroll" {
            page.script.consume_element_scroll(target);
        }
        // The engine dispatches `input` for the user's edits and `change`
        // for the user's selections only: they give a control its user
        // validity (`:user-valid`, `:user-invalid`), a text edit once the
        // control loses focus.
        if matches!(event_type, "input" | "change" | "blur") && page.doc.is_connected(target) {
            let validity = rabbithole_css::selector::USER_VALIDITY_ATTR;
            let control = matches!(page.doc.tag(target), Some("input" | "textarea" | "select"));
            match event_type {
                "input" if control => page.doc.set_state_attr(target, rabbithole_css::selector::USER_EDITED_ATTR, Some("")),
                "change" if control => page.doc.set_state_attr(target, validity, Some("")),
                "blur" if page.doc.attr(target, rabbithole_css::selector::USER_EDITED_ATTR).is_some() => {
                    page.doc.set_state_attr(target, rabbithole_css::selector::USER_EDITED_ATTR, None);
                    page.doc.set_state_attr(target, validity, Some(""));
                }
                _ => {}
            }
        }
        // (The engine's `input` events are the user's own edits.)
        if event_type == "input" && !page.pointer.by_browser && page.doc.is_connected(target) {
            page.doc.note_user_entry(target);
        }
        let enter = event_type == "keydown" && matches!(&init.detail, Some(EventDetail::Key { key, .. }) if key == "Enter");
        let out = self.dispatch_dom_event(page, target, event_type, init);
        // Enter hands a search to the page, which may send it by script.
        if enter && page.doc.is_search_field(target) {
            page.doc.forget_user_entry(target);
        }
        // A page that cancels `beforeinput` writes what the user typed itself.
        if event_type == "beforeinput" && out.default_prevented && page.doc.is_connected(target) {
            page.doc.note_user_entry(target);
        }
        out
    }

    /// The queued `scrollsnapchanging` and `scrollsnapchange` events. At the
    /// viewport they target the document and bubble to the window.
    pub(crate) fn fire_snap_events(&self, page: &mut Page) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        for change in std::mem::take(&mut page.snap_changes) {
            let target = change.node.unwrap_or(Document::ROOT);
            if !page.doc.is_connected(target) {
                continue;
            }
            for event in ["scrollsnapchanging", "scrollsnapchange"] {
                let init = EventInit { bubbles: change.node.is_none(), cancelable: false, detail: Some(EventDetail::Snap { block: change.block, inline: change.inline }) };
                out.merge(self.dispatch_dom_event(page, target, event, init));
            }
        }
        out
    }

    /// The queued `contentvisibilityautostatechange` events.
    fn fire_content_visibility_events(&self, page: &mut Page) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        for (node, skipped) in std::mem::take(&mut page.content.events) {
            if page.doc.is_connected(node) {
                let init = EventInit { bubbles: false, cancelable: false, detail: Some(EventDetail::ContentVisibility { skipped }) };
                out.merge(self.dispatch_dom_event(page, node, "contentvisibilityautostatechange", init));
            }
        }
        out
    }

    fn dispatch_dom_event(&self, page: &mut Page, target: NodeId, event_type: &str, init: EventInit) -> ScriptOutcome {
        let Some(mut host) = page.script.host.take() else {
            return ScriptOutcome::default();
        };
        if event_type == "scroll" {
            // A scroll container moved: observers rooted in it (or whose
            // targets it holds) must be checked again.
            host.invalidate_rendering();
        }
        // Script dispatch checks the complete path, including inline and IDL
        // handlers. Registered-listener counts alone cannot skip this event.
        let result: DispatchResult = {
            let mut env = EngineEnv { engine: self, page };
            host.realm().begin_task();
            let r = host.dispatch_event(&mut env, target, event_type, init);
            host.run_jobs(&mut env);
            host.realm().set_deadline(None);
            r
        };
        page.script.host = Some(host);
        let mut out = self.settle(page, result.default_prevented);
        out.default_prevented = result.default_prevented;
        out
    }

    /// Run form validation, events and navigation for an actual user activation.
    pub fn submit_form_from_user(&self, page: &mut Page, form: NodeId, submitter: Option<NodeId>) -> ScriptOutcome {
        let pressed = std::mem::replace(&mut page.script.user_press, true);
        let cancelled = if let Some(mut host) = page.script.host.take() {
            let cancelled = {
                let mut env = EngineEnv { engine: self, page };
                host.realm().begin_task();
                let cancelled = host.submit_form_from_user(&mut env, form, submitter);
                host.run_jobs(&mut env);
                host.realm().set_deadline(None);
                cancelled
            };
            page.script.host = Some(host);
            cancelled
        } else {
            let doc = &page.doc;
            let no_validate = doc.attr(form, "novalidate").is_some()
                || submitter.is_some_and(|node| doc.attr(node, "formnovalidate").is_some());
            if no_validate || !doc.form_controls(form).any(|node| rabbithole_css::selector::control_is_invalid(doc, node)) {
                if doc.submission_uses_dialog(form, submitter) {
                    if let Some(dialog) = doc.submission_dialog(form) {
                        page.doc.top_layer.retain(|&node| node != dialog);
                        page.doc.set_attr(dialog, "open", None);
                        page.script.dom_dirty = true;
                    }
                } else {
                    EngineEnv { engine: self, page }.submit_form(form, submitter);
                }
            }
            false
        };
        page.script.user_press = pressed;
        self.settle(page, cancelled)
    }

    pub(crate) fn close_request(&self, page: &mut Page, dialog: Option<NodeId>, after: u64) -> Option<ScriptOutcome> {
        let mut host = page.script.host.take()?;
        let handled = {
            let mut env = EngineEnv { engine: self, page };
            host.realm().begin_task();
            let handled = host.close_request(&mut env, dialog, after);
            host.run_jobs(&mut env);
            host.realm().set_deadline(None);
            handled
        };
        page.script.host = Some(host);
        handled.then(|| self.settle(page, false))
    }

    /// Navigate an existing document to a fragment without replacing DOM,
    /// realm, child contexts or service-worker client. The embedder chooses
    /// history push/traversal; this method refuses a different resource URL.
    ///
    /// The document's current URL is the one scripts moved it to
    /// (`pushState`, fragment navigations) when they did. A traversal
    /// (back/forward between entries of this document) may also return to
    /// an entry `pushState` created with another path.
    pub fn navigate_fragment(&self, page: &mut Page, url: Url, push: bool, traversal: bool) -> Option<ScriptOutcome> {
        let current = page.location_url();
        if !traversal && current.without_fragment() != url.without_fragment() { return None; }
        if traversal && !rabbithole_script::can_rewrite_url(&page.url, &url) { return None; }
        let old = current.to_string();
        if self.scripting {
            self.ensure_script_host(page);
            if page.script.host.is_none() { return None; }
        }
        // The loaded resource keeps its URL (base URL, reloads) unless only
        // the fragment changed.
        if page.url.without_fragment() == url.without_fragment() {
            page.url = url.clone();
        }
        if self.scripting {
            if let Some(mut host) = page.script.host.take() {
                {
                    let mut env = EngineEnv { engine: self, page };
                    host.realm().begin_task();
                    host.navigate_fragment(&mut env, &old, &url.to_string(), push, traversal);
                    host.realm().set_deadline(None);
                }
                page.script.host = Some(host);
            }
        }
        self.sync_frames(page);
        // (After the events: `popstate` still sees the old `:target`.)
        let retargeted = page.set_target(url.fragment.as_deref());
        let first_visit = self.visited.borrow_mut().insert(url.to_string());
        if retargeted && page.has_dynamic_rules || first_visit {
            self.restyle(page);
        }
        if let Some(y) = self.fragment_scroll(page, url.fragment.as_deref().unwrap_or("")) {
            let (x, y) = match page.visual.zoomed {
                Some((_, x, _)) => page.show_from(page.page_scroll.0 + x, y),
                None => (0.0, y),
            };
            self.set_instant_page_scroll(page, x, y);
        }
        if let Some(target) = url.fragment.as_deref().and_then(|f| page.indicated_node(f)) {
            self.target_scroll_markers(page, target);
        }
        Some(ScriptOutcome::default())
    }

    /// Queue the viewport events for a scroll that starts and finishes in
    /// this operation. The embedder's scroll-position updates also use
    /// `set_page_scroll` directly when a gesture is still in progress.
    fn set_instant_page_scroll(&self, page: &mut Page, x: f32, y: f32) {
        if page.page_scroll == (x, y) {
            return;
        }
        page.script.scroll_event_pending = true;
        page.script.scrollend_event_pending = true;
        self.set_page_scroll(page, x, y);
    }

    /// The tab is hidden or shown (`document.hidden`, `visibilityState`);
    /// `visibilitychange` fires on the document and on its frames' documents
    /// once they have loaded. A hidden document is also made `offscreen` by the
    /// embedder (no animation frames, batched timers).
    pub fn set_page_visibility(&self, page: &mut Page, hidden: bool) -> ScriptOutcome {
        let now = self.start.elapsed().as_secs_f64() * 1000.0;
        let mut out = ScriptOutcome::default();
        let changed = page.script.host.as_ref().is_some_and(|h| h.set_hidden(hidden, now));
        if changed && page.script.load_complete {
            if let Some(mut host) = page.script.host.take() {
                {
                    let mut env = EngineEnv { engine: self, page };
                    host.realm().begin_task();
                    host.dispatch_document_event(&mut env, "visibilitychange", true);
                    host.run_jobs(&mut env);
                    host.realm().set_deadline(None);
                }
                page.script.host = Some(host);
                out.merge(self.settle(page, false));
            }
        }
        for i in 0..page.frames.children.len() {
            if let Some(mut child) = page.frames.children[i].page.take() {
                out.merge(self.set_page_visibility(&mut *child, hidden));
                page.frames.children[i].page = Some(child);
            }
        }
        out
    }

    /// Dispatch a window-level event (`resize`, `scroll`, `hashchange`, ...).
    pub fn dispatch_window_event(&self, page: &mut Page, event_type: &str) -> ScriptOutcome {
        let Some(mut host) = page.script.host.take() else {
            return ScriptOutcome::default();
        };
        {
            let mut env = EngineEnv { engine: self, page };
            host.realm().begin_task();
            host.dispatch_window_event(&mut env, event_type);
            host.run_jobs(&mut env);
            host.realm().set_deadline(None);
        }
        page.script.host = Some(host);
        self.settle(page, false)
    }

    fn with_console_host<T>(&self, page: &mut Page, f: impl FnOnce(&mut ScriptHost, &mut dyn rabbithole_script::HostEnv) -> Result<T, String>) -> Result<T, String> {
        if page.script.console_busy { return Err("Console evaluation cannot reenter this page".into()); }
        self.ensure_script_host(page);
        let Some(mut host) = page.script.host.take() else { return Err("Console script realm is unavailable or running".into()) };
        page.script.console_busy = true;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut env = EngineEnv { engine: self, page };
            f(&mut host, &mut env)
        }));
        page.script.host = Some(host);
        page.script.console_busy = false;
        match result {
            Ok(result) => result,
            Err(_) => Err("Internal error while evaluating console JavaScript".into()),
        }
    }

    /// Start a rooted observation belonging to this page's live document.
    pub fn start_console_evaluation(&self, page: &mut Page, source: &str, deadline: std::time::Instant) -> (Result<rabbithole_script::ConsoleEvaluation, String>, ScriptOutcome) {
        let wall = rabbithole_script::ConsoleDeadline::new(deadline);
        let mut result = self.with_console_host(page, |host, env| host.start_console_evaluation(env, source, deadline));
        let outcome = self.settle(page, false);
        if let Ok(evaluation) = &result {
            if !page.script.host.as_ref().is_some_and(|host| host.console_evaluation_is_current(evaluation, &page.doc)) {
                result = Err("Console evaluation document was replaced".into());
            }
        }
        if wall.expired() { result = Err("Console evaluation deadline expired".into()); }
        (result, outcome)
    }

    pub fn poll_console_evaluation(&self, page: &mut Page, evaluation: &rabbithole_script::ConsoleEvaluation, deadline: std::time::Instant) -> (Result<rabbithole_script::ConsolePoll, String>, ScriptOutcome) {
        let wall = rabbithole_script::ConsoleDeadline::new(deadline);
        let mut result = self.with_console_host(page, |host, env| host.poll_console_evaluation(env, evaluation, deadline));
        let outcome = self.settle(page, false);
        if !page.script.host.as_ref().is_some_and(|host| host.console_evaluation_is_current(evaluation, &page.doc)) {
            result = Err("Console evaluation document was replaced".into());
        }
        if wall.expired() { result = Err("Console evaluation deadline expired".into()); }
        (result, outcome)
    }

    /// Advance the page as the UI loop does ([`Engine::tick`]) for an
    /// observer that waits for the page (an agent's `wait`). The deadline
    /// only decides whether page work starts: callbacks that start keep
    /// their own watchdog budget, since stopping page code at an observer's
    /// deadline would break the page with an uncatchable error in the
    /// middle of its work. Console evaluations use
    /// [`Engine::pump_console_tasks`], which bounds the work they start.
    pub fn observe_page_tasks(&self, page: &mut Page, deadline: std::time::Instant) -> (Result<(), String>, ScriptOutcome) {
        if std::time::Instant::now() >= deadline { return (Err("Observation deadline expired".into()), ScriptOutcome::default()); }
        (Ok(()), self.tick(page))
    }

    /// Advance ready jobs, timers and network responses, with no quiet-period wait.
    pub fn pump_console_tasks(&self, page: &mut Page, deadline: std::time::Instant) -> (Result<(), String>, ScriptOutcome) {
        let wall = rabbithole_script::ConsoleDeadline::new(deadline);
        if wall.expired() { return (Err("Console evaluation deadline expired".into()), ScriptOutcome::default()); }
        let (mut result, outcome) = self.tick_tasks(page, Some(deadline));
        if wall.expired() { result = Err("Console evaluation deadline expired".into()); }
        (result, outcome)
    }

    /// Evaluate JavaScript in the page (devtools console / CLI).
    pub fn eval_in_page(&self, page: &mut Page, src: &str) -> String {
        self.eval_with_outcome(page, src).0
    }

    /// Deliver a real cross-tab message after checking the receiver's live
    /// origin again. The sender origin was captured by the context owner.
    pub fn deliver_window_message(&self, page: &mut Page, message: &rabbithole_script::WindowMessage) -> ScriptOutcome {
        if !self.scripting || page.frame_depth != 0 { return ScriptOutcome::default(); }
        let Some(context) = &self.window_context else { return ScriptOutcome::default() };
        let Some(target) = context.host.info(context.id).filter(|info| !info.closed) else { return ScriptOutcome::default() };
        if message.target_origin_key.as_ref().map(|key| key.is_empty() || key != &target.origin_key).unwrap_or(false) { return ScriptOutcome::default(); }
        self.ensure_script_host(page);
        let Some(mut host) = page.script.host.take() else { return ScriptOutcome::default() };
        {
            let mut env = EngineEnv { engine: self, page };
            host.deliver_window_message(&mut env, message);
            host.run_jobs(&mut env);
        }
        page.script.host = Some(host);
        self.settle(page, false)
    }

    /// Evaluate JavaScript in the page and report its side effects
    /// (navigation, relayout, ...), e.g. for `javascript:` links.
    pub fn eval_with_outcome(&self, page: &mut Page, src: &str) -> (String, ScriptOutcome) {
        if self.frame_isolation.is_some() && page.frame_scripts_disabled {
            return (String::new(), ScriptOutcome::default());
        }
        let Some(mut host) = page.script.host.take() else {
            // No scripts ran: create a host on demand.
            let h = self.new_script_host(page);
            page.script.host = Some(h);
            return self.eval_with_outcome(page, src);
        };
        let out = {
            let mut env = EngineEnv { engine: self, page };
            host.realm().set_deadline(Some(std::time::Instant::now() + std::time::Duration::from_secs(10)));
            let s = host.eval_for_console(&mut env, src);
            host.run_jobs(&mut env);
            host.realm().set_deadline(None);
            s
        };
        page.script.host = Some(host);
        let outcome = self.settle(page, false);
        (out, outcome)
    }

    /// A form's navigation ended at a redirect its document's policy refuses:
    /// report it there, if that is `page` or a frame in it.
    pub fn report_refused_form(&self, page: &mut Page, refused: &rabbithole_net::csp::RefusedForm) -> ScriptOutcome {
        self.note_refused_form(page, refused);
        self.settle(page, false)
    }

    /// [`Self::report_refused_form`], for a caller that settles the page.
    pub(crate) fn note_refused_form(&self, page: &mut Page, refused: &rabbithole_net::csp::RefusedForm) {
        let source = if page.frame_id == refused.source { Some(&mut *page) } else { crate::frames::find_frame_page_mut(page, refused.source) };
        if let Some(source) = source {
            if let Some(mut host) = source.script.host.take() {
                {
                    let mut env = EngineEnv { engine: self, page: source };
                    host.csp_report_refused_form(&mut env, refused);
                    host.run_jobs(&mut env);
                }
                source.script.host = Some(host);
            }
        }
    }

    /// Content Security Policy for a `javascript:` link `node` of `page`:
    /// reports violations; whether the navigation must not run.
    pub fn csp_blocks_javascript_url(&self, page: &mut Page, node: NodeId, url: &str) -> bool {
        if crate::page_csp(page).is_empty() {
            return false;
        }
        let Some(mut host) = page.script.host.take() else {
            let h = self.new_script_host(page);
            page.script.host = Some(h);
            return self.csp_blocks_javascript_url(page, node, url);
        };
        let blocked = {
            let mut env = EngineEnv { engine: self, page };
            host.csp_blocks_javascript_url(&mut env, node, url)
        };
        page.script.host = Some(host);
        if blocked {
            let _ = self.settle(page, false);
        }
        blocked
    }

    /// After script activity: restyle if the DOM changed and collect
    /// side effects.
    pub(crate) fn settle(&self, page: &mut Page, default_prevented: bool) -> ScriptOutcome {
        let mut out = ScriptOutcome { default_prevented, ..Default::default() };
        if !page.script.leaving.is_empty() && page.script.host.is_some() {
            self.unload_leaving_documents(page);
        }
        if page.frame_depth != 0 || !page.frames.children.is_empty() {
            self.sync_page_focus(page);
        }
        let host_dirty = page.script.host.as_mut().map(|h| h.take_dirty()).unwrap_or(false);
        let frame_reload = self.frame_isolation.is_some()
            && (!page.doc.pending_iframe_src.is_empty() || !page.doc.pending_srcdoc.is_empty());
        if page.script.dom_dirty || host_dirty || frame_reload {
            page.script.dom_dirty = false;
            let t = std::time::Instant::now();
            if std::env::var_os("RH_DEBUG_SCRIPTS").is_some() {
                eprintln!("[settle-engine] restyle start");
            }
            self.restyle(page);
            if std::env::var_os("RH_DEBUG_SCRIPTS").is_some() {
                eprintln!("[settle-engine] restyle done in {:?}", t.elapsed());
            }
            out.relayout = true;
        } else if page.incr.dirty() {
            // Layout was flushed for a script query; finish the display list.
            self.relayout_only(page);
            out.relayout = true;
        }
        // A forced style/layout read may already have consumed the DOM
        // changes. The normal restyle clears this flag when it syncs images.
        if page.image_state.preloads_dirty && self.sync_images(page) {
            self.relayout_only(page);
            out.relayout = true;
        }
        if !page.frames.children.is_empty() && self.sync_dirty_frames(page) {
            out.relayout = true;
        }
        // A canvas drew something to show, or one drawn out of sight can now
        // be seen.
        // (Or a script scrolled an element and changed nothing else.)
        if page.parked_canvas_shown() | std::mem::take(&mut page.incr.canvas_drawn) | std::mem::take(&mut page.incr.element_moved) {
            out.relayout = true;
        }
        if self.sync_selection(page) {
            out.relayout = true;
        }
        out.navigation = page.script.pending_navigation.take();
        if out.navigation.is_none() {
            out.navigation = page.take_mutated_meta_refresh(self.scripting, false);
        } else {
            page.script.meta_refresh_dirty = false;
        }
        out.new_windows = std::mem::take(&mut page.script.new_windows);
        out.dialogs = std::mem::take(&mut page.script.dialogs);
        out.scroll_to = page.requested_scroll.take();
        out.visual_to = page.visual.moved.take();
        if let Ok(mut ls) = self.local_storage.lock() {
            let _ = ls.save();
        }
        out
    }
}

impl Page {
    fn advance_parser_position(&mut self, next: Option<NodeId>) {
        let Some((_, nodes)) = self.script.parser_waits_at else { return };
        self.script.parser_waits_at = next.map(|node| (node, nodes));
    }

    /// A viewport tag after the script changes the layout for it alone, and
    /// no DOM epoch. Its first geometry read must flush style and layout; if
    /// it reads none, nothing is laid out for it.
    fn set_load_script_runs(&mut self, runs: bool) {
        self.script.load_script_runs = runs;
        if self.script.parser_waits_at.is_some() && self.visual.phone.is_some() && self.layout_viewport() != self.viewport {
            self.script.dom_dirty = true;
        }
    }

    /// Whether the load-time scripts go on only when the next one arrives.
    pub fn waits_for_script(&self) -> bool {
        self.script.graph_waits || self.script.pending_scripts.as_ref().and_then(|queue| queue.front()).is_some_and(ScriptSource::is_coming)
    }

    /// Whether a script that runs before `DOMContentLoaded` is not here yet.
    pub(crate) fn has_scripts_to_come(&self) -> bool {
        self.script.before_scripts || self.script.graph_waits || self.script.pending_scripts.iter().flatten().any(ScriptSource::is_coming)
    }

    fn inserted_scripts_wait(&self) -> bool {
        self.script.host.as_ref().is_some_and(|h| h.inserted_scripts_wait())
    }

    fn has_load_delaying_resource(&self) -> bool {
        self.script.async_scripts.is_some() || self.inserted_scripts_wait() || self.has_load_delaying_frame() || self.has_load_delaying_image() || !self.resources.first_paint.is_empty()
            || (self.resources.in_background() && !self.script.load_complete && self.resources.in_flight())
    }

    /// The document's current URL: where scripts moved it (`pushState`,
    /// fragment navigations), else the URL it was loaded from.
    /// The URL navigations started by this document send as their referrer:
    /// its own, except that an `about:` document (a popup or frame that has
    /// not navigated) stands for the document that created it.
    /// Whether this document has transient user activation now.
    pub(crate) fn user_activation_active(&self) -> bool {
        // (No answer from there being no host: a document that has not run a
        // script yet has none, and it is out of the page while scripts run.)
        self.script.user_press || self.script.user_activation_until.is_some_and(|until| until > std::time::Instant::now())
    }

    /// Who the requests this document makes are for. Its origin is
    /// `page_origin`'s; the browser's own pages act for the user.
    pub fn client(&self) -> Initiator {
        if self.frame_origin_sandboxed {
            return self.opaque_client();
        }
        let top = self.frame_depth == 0 && self.frame_origin.is_none();
        // The reader view shows an article: it acts for the article's origin.
        if self.url.scheme == "about" && self.url.path == "reader" {
            return reader_source(&self.url).map_or_else(Initiator::default, |source| Initiator::of(&source));
        }
        if top && Initiator::is_browser_page(&self.url) {
            return Initiator::Browser;
        }
        if self.url.scheme == "data" {
            return self.opaque_client();
        }
        let origin = crate::frames::page_origin(self);
        // A blank document with no origin to inherit, or a sandbox's.
        if self.url.scheme == "about" && (top || origin.starts_with("null#")) {
            return if top { Initiator::default() } else { self.opaque_client() };
        }
        Initiator::of_document(&origin, &self.navigation_source_url())
    }

    /// An opaque document's client. It keeps the web address it descends
    /// from, for mixed content and the tracker blocker: never an origin.
    fn opaque_client(&self) -> Initiator {
        if let Some(maker) = self.made_by.as_ref().filter(|_| self.url.is_inherited_document() || self.url.scheme == "data") {
            return Initiator::Opaque(maker.creator().filter(|url| url.is_http()).cloned());
        }
        let source = self.navigation_source_url();
        let inherited = || self.url.is_blank_document().then(|| self.doc.fallback_base.as_deref().and_then(Url::parse_absolute)).flatten();
        let creator = if source.is_http() { Some(source) } else { inherited() };
        Initiator::Opaque(creator.filter(Url::is_http))
    }

    /// The address a request of this document gives as its referrer. A web
    /// document's is its current one, so what `history` took out of the
    /// address is not sent.
    pub fn navigation_source_url(&self) -> Url {
        if self.url.is_http() {
            // The host cannot be asked while the document's scripts run.
            let current = self.script.host.as_ref().and_then(|h| h.location_override())
                .or_else(|| self.script.history_url.clone())
                .and_then(|u| Url::parse(&u))
                .filter(|u| rabbithole_script::can_rewrite_url(&self.url, u))
                .unwrap_or_else(|| self.url.clone());
            // `client()` takes the origin from this address.
            debug_assert_eq!(current.origin(), self.url.origin(), "history cannot change the origin");
            return current;
        }
        match &self.srcdoc {
            Some(srcdoc) if !self.url.is_http() && srcdoc.fallback_base.is_http() => srcdoc.fallback_base.clone(),
            _ => self.url.clone(),
        }
    }

    pub fn location_url(&self) -> Url {
        self.script.host.as_ref().and_then(|h| h.location_override()).and_then(|u| Url::parse(&u))
            .filter(|u| rabbithole_script::can_rewrite_url(&self.url, u))
            .unwrap_or_else(|| self.url.clone())
    }

    /// Same-document URL changes and `history` traversals the page's
    /// scripts made since the last call (for the embedder's address bar
    /// and session history).
    pub fn take_session_changes(&mut self) -> Vec<rabbithole_script::SessionChange> {
        self.script.host.as_mut().map(|h| h.take_session_changes()).unwrap_or_default()
    }

    /// The viewport of a frame document with a script host is about to change: remember its size,
    /// so the `resize` steps see the change (frames that get their first size before they run
    /// scripts report none).
    pub(crate) fn note_viewport_change(&mut self) {
        if self.script.resize_seen.is_none() && self.script.host.is_some() {
            self.script.resize_seen = Some((self.viewport.width, self.viewport.height));
        }
    }

    /// A frame document whose viewport size differs from the one its
    /// `resize` steps last saw.
    fn frame_resize_due(&self) -> bool {
        self.frame_depth > 0 && self.script.host.is_some() && self.script.resize_seen != Some((self.viewport.width, self.viewport.height))
    }

    /// Whether this document has reached window load, including the wait
    /// for eager frames and other load-delaying resources.
    pub fn document_load_complete(&self) -> bool { self.script.load_complete }

    fn autofocus_due(&self) -> bool {
        self.frame_depth == 0 && (self.script.load_complete || self.script.waiting_for_load)
            && self.script.pending_navigation.is_none() && self.doc.has_autofocus_candidates()
    }

    /// Earliest time (engine ms) a timer or animation frame is due.
    /// The browser says this embedded document is far from the viewport:
    /// stop its animation frames and CSS animation ticks and batch its
    /// timers (media playing exempts it). `document.hidden` is unchanged.
    /// A media player is live in this document or a frame in it.
    pub fn media_active(&self) -> bool {
        self.script.host.as_ref().is_some_and(|h| h.media_active())
            || self.frames.children.iter().any(|c| c.page.as_ref().is_some_and(|p| p.media_active()))
    }

    /// Sound may be coming out of this document or a frame in it.
    pub fn media_audible(&self) -> bool {
        self.script.host.as_ref().is_some_and(|h| h.media_audible())
            || self.frames.children.iter().any(|c| c.page.as_ref().is_some_and(|p| p.media_audible()))
    }

    /// This document or a frame in it holds what the user entered and has
    /// not submitted.
    pub fn holds_user_entry(&self) -> bool {
        self.doc.holds_user_entry()
            || self.frames.children.iter().any(|c| c.page.as_ref().is_some_and(|p| p.holds_user_entry()))
    }

    pub fn set_offscreen(&mut self, on: bool) {
        self.offscreen = on;
        if let Some(host) = self.script.host.as_ref() { host.set_throttled(on); }
        for child in &mut self.frames.children {
            if let Some(page) = child.page.as_mut() { page.set_offscreen(on); }
        }
    }

    /// What scroll and view timelines of script animations depend on: the
    /// viewport and element scroll offsets and the layout (flush count, and
    /// whether one is pending). Equal stamps mean the timelines cannot have
    /// moved.
    pub fn timeline_geometry_stamp(&self) -> u64 {
        fn mix(h: u64, v: u64) -> u64 {
            (h ^ v).wrapping_mul(0x100_0000_01b3).rotate_left(23)
        }
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        h = mix(h, u64::from(self.page_scroll.0.to_bits()));
        h = mix(h, u64::from(self.page_scroll.1.to_bits()));
        h = mix(h, u64::from(self.viewport.width.to_bits()));
        h = mix(h, u64::from(self.viewport.height.to_bits()));
        // (Order independent: the map iterates in any order.)
        let mut offsets = 0u64;
        for (node, (x, y)) in &self.scroll_offsets {
            let e = mix(mix(mix(0x9e37_79b9, *node as u64), u64::from(x.to_bits())), u64::from(y.to_bits()));
            offsets = offsets.wrapping_add(e);
        }
        h = mix(h, offsets);
        h = mix(h, self.incr.stats.layout_full + self.incr.stats.layout_incremental);
        mix(h, u64::from(!self.incr.layout_current() || self.doc.has_mutations()))
    }

    /// Tell the script host the current geometry stamp when only
    /// scroll/view-timeline animations run (they need no frames otherwise).
    fn push_geometry_stamp(&self) {
        if let Some(host) = self.script.host.as_ref() {
            if host.watches_geometry() {
                host.set_geometry_stamp(self.timeline_geometry_stamp());
            }
        }
    }

    /// Whether queued `<link>` `load` / `error` events (and the reports of
    /// refused styles before them) wait for the load-time scripts to start
    /// (see `Engine::fire_link_events`).
    fn holds_link_events(&self) -> bool {
        !self.scripts.is_empty() && !self.script.scripts_ran
    }

    pub fn next_script_due(&self) -> Option<f64> {
        self.push_geometry_stamp();
        let scripts = self.script.host.as_ref().and_then(|h| h.next_due()).map(|due| {
            self.script.hog.deferred_until().map_or(due, |until| due.max(until))
        });
        let mut due = match (scripts, self.image_due()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if let Some(a) = self.anim.next_due().filter(|_| !(self.offscreen && self.script.host.as_ref().is_none_or(|h| h.throttling()))) {
            due = Some(due.map(|d| d.min(a)).unwrap_or(a));
        }
        if let Some(r) = self.resources.due() {
            due = Some(due.map(|d| d.min(r)).unwrap_or(r));
        }
        // A tick gives scripts the timing of what has been loaded.
        if let Some(host) = self.script.host.as_ref().filter(|_| !self.resource_timings.lock().unwrap().is_empty()) {
            let at = host.last_tick() + 10.0;
            due = Some(due.map_or(at, |d| d.min(at)));
        }
        if !self.scroll_animations.is_empty() {
            due = Some(due.map_or(self.scroll_animation_due, |d| d.min(self.scroll_animation_due)));
        }
        if let Some(at) = self.user_scrolls.due() {
            due = Some(due.map_or(at, |d| d.min(at)));
        }
        // (While they are held there is nothing to do for them until the
        // scripts start, which wakes the page.)
        if (!self.script.link_events.is_empty() || (!self.csp_style_violations.is_empty() && self.script.host.is_some())) && !self.holds_link_events() {
            due = Some(0.0);
        }
        if self.script.scroll_event_pending || self.script.media_changed || self.frame_resize_due() || self.script.scrollend_event_pending || self.script.element_scrolls.is_some()
            || self.script.load_held || self.script.focus_fixup_pending.is_some()
            // (Whatever else took in the last module: the script can run.)
            || (self.script.graph_waits && self.script.host.as_ref().is_some_and(|h| !h.modules_coming()))
            // (A script asking `document.fonts` may have taken in the last
            // font `load` waited for.)
            || ((self.resources.holds_load || self.resources.in_background()) && self.script.waiting_for_load && !self.has_load_delaying_resource()) || self.autofocus_due() || !self.content.events.is_empty() || !self.snap_changes.is_empty() {
            due = Some(0.0);
        }
        if let Some(async_due) = self.script.async_scripts.as_deref().filter(|_| self.script.pending_scripts.is_none() || self.waits_for_script()).and_then(AsyncScriptLoads::next_due) {
            due = Some(due.map_or(async_due, |d| d.min(async_due)));
        }
        // Cross-frame mail is routed by the top document's tick: only that
        // page is due for it (a nested page must not be ticked for mail it
        // cannot deliver, nor make its parent due through it).
        let frames = if self.frame_depth == 0 && crate::frames::mail_pending() { Some(0.0) } else { self.frames_next_due() };
        if let Some(f) = frames {
            due = Some(due.map(|d| d.min(f)).unwrap_or(f));
        }
        due
    }

    /// Whether this page, or a document in it, waits for something of the
    /// network. (With a [`rabbithole_net::wake::NetworkSignal`] in the
    /// fetcher, `next_script_due` says nothing of it until it arrives.)
    pub fn waits_for_network(&self) -> bool {
        self.images_in_flight() > 0 || self.resources_in_flight() || self.script.async_scripts.is_some()
            || self.script.host.as_ref().is_some_and(|h| h.waits_for_network())
            || self.frames_loading()
            || self.frames.children.iter().any(|c| c.page.as_ref().is_some_and(|p| p.waits_for_network()))
    }

    /// Does the page have any script listeners at all (hover/click
    /// dispatch can be skipped otherwise)?
    pub fn has_script_listeners(&self, node: NodeId) -> bool {
        self.script.host.as_ref().map(|h| h.element_has_any_listener(node)).unwrap_or(false)
    }

    /// Console messages (level, text) produced so far; cleared on read.
    pub fn take_console(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.script.console)
    }

    pub fn has_scripts(&self) -> bool {
        self.script.host.is_some()
    }

    /// Animation frames run so far by this document and its frames.
    pub fn animation_frame_serial(&self) -> u64 {
        let own = self.script.host.as_ref().map_or(0, |h| h.frame_serial());
        own + self.frames.children.iter().filter_map(|c| c.page.as_ref()).map(|p| p.animation_frame_serial()).sum::<u64>()
    }
}

/// Build a mouse event init for a click at document coordinates.
pub fn mouse_init(x: f32, y: f32, button: u8, ctrl: bool, shift: bool, alt: bool, meta: bool) -> EventInit {
    EventInit {
        bubbles: true,
        cancelable: true,
        detail: Some(EventDetail::Mouse { x, y, button, buttons: rabbithole_script::buttons_mask(button), ctrl, shift, alt, meta }),
    }
}

/// Build a keyboard event init.
/// Whether an uncanceled `keydown` of `key` is followed by `keypress`
/// (keys that produce a character, and Enter), as browsers do.
pub fn key_fires_keypress(key: &str, ctrl: bool, meta: bool) -> bool {
    !ctrl && !meta && (key.chars().count() == 1 || key == "Enter")
}

pub fn key_init(key: &str, code: &str, ctrl: bool, shift: bool, alt: bool, meta: bool, repeat: bool) -> EventInit {
    EventInit {
        bubbles: true,
        cancelable: true,
        detail: Some(EventDetail::Key { key: key.to_string(), code: code.to_string(), ctrl, shift, alt, meta, repeat }),
    }
}

/// Build an input event init.
pub fn input_init(data: Option<&str>) -> EventInit {
    input_event_init("insertText", data, false)
}

/// Build a text-editing event. `beforeinput` is cancelable; the matching
/// `input` describes the same operation after its default mutation.
pub fn input_event_init(input_type: &str, data: Option<&str>, cancelable: bool) -> EventInit {
    EventInit { bubbles: true, cancelable, detail: Some(EventDetail::Input { data: data.map(str::to_string), input_type: input_type.to_string(), is_composing: false, target_range: None }) }
}

/// Plain bubbling event init (change, submit, ...).
pub fn plain_init(cancelable: bool) -> EventInit {
    EventInit { bubbles: true, cancelable, detail: None }
}

#[allow(dead_code)]
fn _unused(_: &RefCell<()>) {}

/// The web page an `about:reader?url=...` address shows.
fn reader_source(url: &Url) -> Option<Url> {
    let value = url.query.as_deref()?.split('&').find_map(|pair| pair.strip_prefix("url="))?;
    Url::parse_absolute(&rabbithole_net::url::percent_decode(value)).filter(Url::is_http)
}

impl EngineEnv<'_> {
    /// A script's request is made for this document: a referrer (a module's
    /// URL, about:blank) does not say who that is.
    fn stamp_client(&self, req: &mut Request) {
        // A navigation a service worker passes on keeps who started it.
        if req.mode == Some(rabbithole_net::RequestMode::Navigate) {
            return;
        }
        let own = self.page.client();
        // A named opaque client (a `data:` worker's) stays opaque.
        let kept = match req.client() {
            Initiator::Page(_) => true,
            Initiator::Opaque(_) => req.has_named_client(),
            Initiator::Browser => false,
        };
        if matches!(own, Initiator::Opaque(_)) || !kept {
            req.set_client(own);
        }
    }
}

#[cfg(test)]
mod request_client_tests {
    use super::*;

    #[test]
    fn same_origin_srcdoc_restricts_its_loader_and_worker_without_changing_the_parent() {
        use rabbithole_net::local_network::{AddressSpace, LocalNetwork, Permission, PermissionScope};
        use rabbithole_script::HostEnv;
        struct Granted;
        impl Permission for Granted {
            fn decision(&self, _: &str, _: AddressSpace) -> Option<bool> { Some(true) }
            fn allows(&self, _: &str, _: AddressSpace, _: bool, _: &PermissionScope) -> bool {
                panic!("no connection during a state query")
            }
        }
        let mut engine = Engine::new_bundled_fonts_only();
        let authority = LocalNetwork::new(std::sync::Arc::new(Granted));
        let url = Url::parse_absolute("https://page.test/").unwrap();
        authority.delivered(&url, Some("192.0.2.1".parse().unwrap()), true, true);
        engine.loader.fetcher.local_network = Some(authority);
        let view = Viewport { width: 120.0, height: 80.0 };
        let source = r#"<iframe allow="local-network 'none'" srcdoc=""></iframe>"#;
        let parent = engine.build_page_unscripted(engine.loader.load_html(source, url.clone(), view), view);
        let node = parent.doc.find_element("iframe").unwrap();
        let mut loader = engine.loader.for_files_of(&parent);
        loader.frame_network_policy(&parent, node, false);
        let loaded = loader.load_srcdoc("", Url::parse_absolute("about:srcdoc").unwrap(), url.clone(), view);
        let mut frame = engine.build_page_unscripted(loaded, view);
        let mut env = EngineEnv { engine: &engine, page: &mut frame };
        let client = Initiator::of(&url);
        for f in [env.page_fetcher(), env.detached_fetcher().unwrap()] {
            assert_eq!(f.network_permission(&client, AddressSpace::Local), Some(false));
            assert_eq!(f.network_permission(&client, AddressSpace::Loopback), Some(true));
        }
        assert_eq!(engine.loader.for_files_of(&parent).fetcher.network_permission(&client, AddressSpace::Local), Some(true));
    }

    /// A `<base>` moves the address of an inline document, not its maker.
    #[test]
    fn a_sandboxed_inline_document_descends_from_the_page_that_made_it() {
        let engine = Engine::new_bundled_fonts_only();
        let view = Viewport { width: 10.0, height: 10.0 };
        let url = Url::parse("https://example.test/a").unwrap();
        let parent = engine.build_page_unscripted(engine.loader.load_html("<base href='https://base.test/'>", url.clone(), view), view);
        assert_eq!(parent.base_url.origin(), "https://base.test");
        for about in ["about:srcdoc", "about:blank"] {
            let loader = engine.loader.for_files_of(&parent);
            let loaded = loader.load_srcdoc("", Url::parse(about).unwrap(), parent.base_url.clone(), view);
            let mut child = engine.build_page_unscripted(loaded, view);
            child.frame_origin_sandboxed = true;
            child.frame_origin = Some("null".into());
            let Initiator::Opaque(Some(maker)) = child.client() else { panic!("{about}: {:?}", child.client()) };
            assert_eq!(maker.origin(), url.origin(), "{about}");
        }
        // A data: document's is who asked for it, never as an origin.
        let request = Request::get(Url::parse("data:text/html,x").unwrap()).from_client(parent.client()).with_dest(rabbithole_net::Destination::IFrame);
        let crate::Loaded::Page(loaded) = engine.loader.load_request(&request, view).unwrap() else { panic!("no document") };
        let Initiator::Opaque(Some(maker)) = engine.build_page_unscripted(loaded, view).client() else { panic!("no maker") };
        assert_eq!(maker.origin(), url.origin());
    }

    /// A request that names no client goes out as the document's own.
    #[test]
    fn a_request_without_a_client_is_the_documents() {
        let engine = Engine::new_bundled_fonts_only();
        let url = Url::parse("https://example.test/").unwrap();
        let mut page = engine.build_page_unscripted(engine.loader.load_html("", url.clone(), Viewport { width: 10.0, height: 10.0 }), Viewport { width: 10.0, height: 10.0 });
        for sandboxed in [false, true] {
            page.frame_origin_sandboxed = sandboxed;
            page.frame_origin = sandboxed.then(|| "null".to_string());
            let own = page.client();
            assert_eq!(matches!(own, Initiator::Opaque(_)), sandboxed, "{own:?}");
            let mut request = Request::get(url.clone());
            EngineEnv { engine: &engine, page: &mut page }.stamp_client(&mut request);
            assert_eq!(request.client(), &own);
        }
    }
}

#[cfg(test)]
mod storage_file_tests {
    use super::LocalStorage;

    #[test]
    fn what_is_saved_comes_back_under_its_own_origin() {
        let dir = std::env::temp_dir().join(format!("rh-storage-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("storage");
        let mut area = LocalStorage::default();
        let origins = ["https://a.test", "https://a.test:8443", "https://xn--bcher-kva.test", "http://[::1]:3000", "file://"];
        for origin in origins { area.set(origin, "k\ta\nb", Some("v\r\n\t\\")); }
        // No origin has these texts.
        for odd in ["https://a.test\nhttps://b.test\tk\tv\nx", "https://b.test\tk", "https://b.test\r"] { area.set(odd, "k", Some("v")); }
        area.write_snapshot(&path).unwrap();
        let mut read = LocalStorage::load_read_only(&path);
        for origin in origins { assert_eq!(read.entries(origin), [("k\ta\nb".to_string(), "v\r\n\t\\".to_string())], "{origin}"); }
        assert_eq!(read.data.len(), origins.len(), "{:?}", read.data.keys());
        // A profile written before, whatever it holds, still loads.
        std::fs::write(&path, "https://a.test\tk\tv\nhttps://a.test/x\tk\told\n").unwrap();
        let mut read = LocalStorage::load_read_only(&path);
        assert_eq!((read.get("https://a.test", "k").as_deref(), read.get("https://a.test/x", "k").as_deref()), (Some("v"), Some("old")));
        let _ = std::fs::remove_dir_all(dir);
    }
}
