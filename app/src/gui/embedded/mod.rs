//! Cross-site subframes (desktop and Android). A tab owns a bounded tree of content
//! handles. All routing keys, process selection, storage, composition and
//! user input remain in the browser. The parent renderer gets a WindowProxy,
//! a load notification and checked messages, never the child's raster or DOM.

mod controls;
mod input;
mod placeholder;
mod view;

pub(super) use controls::Select;
pub(super) use placeholder::Kind;
use placeholder::{load_failure, Stopped};

use super::App;
use super::content::{ContentConfig, ContentHandle, Frame, FromContent, PageState, ToContent, ViewSize};
use super::ipc::{embedding::{self, Embedding, Snapshot}, sites};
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
const FRAME_LOAD_TIMEOUT: Duration = Duration::from_secs(60);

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
    indexed_db: IndexedDbRegistry,
    cache_storage: CacheStorage,
}

impl Resources {
    fn new(block_cookies: bool) -> Self {
        Self {
            net: Arc::new(NetContext::new(None)),
            cookies: (!block_cookies).then(|| Arc::new(Mutex::new(CookieJar::new()))),
            local: Arc::default(),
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
        ContentConfig {
            window_context: None,
            loader,
            settings: app.content_settings(),
            local_storage: self.local.clone(),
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
    scroll: (f32, f32),
    frame: Option<Frame>,
    state: PageState,
    revision: u64,
    handoffs: u8,
    /// The GET that started this document, for a placeholder retry.
    retry: Option<Request>,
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

struct Node {
    owner: Route,
    spec: RemoteFrame,
    /// Keep a tombstone after a denial, crash or failed bind. A repaint may
    /// update geometry but must never trigger another POST or restart loop.
    document: Option<Document>,
    load: FrameLoad,
    /// Why there is no document, when a placeholder should say so.
    stopped: Option<Stopped>,
}

impl Node {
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

#[derive(Default)]
pub(super) struct Tree {
    partition: u64,
    root_revision: u64,
    resources: HashMap<String, Resources>,
    nodes: Vec<Node>,
    departures: Departures,
    input: input::Input,
    display: view::Display,
}

fn next_epoch(app: &mut App) -> u64 {
    let epoch = app.next_epoch;
    app.next_epoch += 1;
    epoch
}

/// The Android lab reads these lines. Desktop has no log backend here.
fn skipped(node: &Node, reason: &str) {
    #[cfg(target_os = "android")]
    log::info!("isolation embedded skipped reason={reason} owner={} id={}", node.owner.tab, node.spec.id);
    #[cfg(not(target_os = "android"))]
    let _ = (node, reason);
}

fn pixels(view: ViewSize) -> u64 {
    u64::from(view.width) * u64::from(view.height)
}

fn frame_view(frame: &RemoteFrame, scale: f32) -> Option<ViewSize> {
    let (w, h) = ((frame.rect.w * scale).round(), (frame.rect.h * scale).round());
    if !scale.is_finite() || !(0.1..=16.0).contains(&scale)
        || !(0.0..=4096.0).contains(&w) || !(0.0..=4096.0).contains(&h) {
        return None;
    }
    let view = ViewSize::new(w as u32, h as u32, scale);
    (pixels(view) <= MAX_VIEW_PIXELS).then_some(view)
}

impl Tree {
    /// The session driver can verify process separation without exposing
    /// any child DOM, storage, request URL or pixels to the parent document.
    pub(super) fn live_frames(&self) -> impl Iterator<Item = (&ContentHandle, bool)> {
        self.nodes.iter().filter_map(|n| {
            let doc = n.document.as_ref()?;
            Some((&doc.handle, doc.url.is_some() && doc.frame.is_some()))
        })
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
            self.nodes.retain(|node| {
                if node.owner != owner { return true; }
                if let Some(child) = node.route() {
                    self.input.revoke(child);
                    pending.push(child);
                }
                false
            });
        }
    }

    /// Stop and remember why. The tombstone semantics are unchanged.
    fn fail(&mut self, app: &App, idx: usize, pos: usize, kind: Kind, request: Option<&Request>) {
        let retry = request.or(self.nodes[pos].document.as_ref().and_then(|d| d.retry.as_ref())).cloned();
        self.stop(app, idx, pos);
        self.nodes[pos].stopped = Some(Stopped::new(kind, retry.as_ref()));
    }

    fn stop(&mut self, app: &App, idx: usize, pos: usize) {
        self.nodes[pos].stopped = None;
        self.complete(app, idx, pos);
        if let Some(previous) = self.nodes[pos].document.take() {
            self.detach(Route::of(&previous.handle));
        }
    }

    fn fits(&self, pos: usize, view: ViewSize) -> bool {
        let mut total = pixels(view);
        let mut count = 1;
        for (index, node) in self.nodes.iter().enumerate() {
            if index == pos { continue; }
            if let Some(doc) = &node.document {
                total += pixels(doc.view);
                count += 1;
            }
        }
        total <= MAX_TREE_PIXELS && count <= MAX_DOCUMENTS
    }

    fn launch(&mut self, app: &mut App, idx: usize, pos: usize, request: Request, handoffs: u8) {
        let spec = &self.nodes[pos].spec;
        let site = sites::key_for_url(&request.url);
        if (spec.forms_disabled && request.method != "GET")
            || !rabbithole_engine::allows_frame_target(&spec.frame_policy, &spec.ancestors[0], &request.url, handoffs != 0) {
            skipped(&self.nodes[pos], "policy");
            self.stop(app, idx, pos);
            return;
        }
        let Some(view) = frame_view(spec, app.view_for(idx).scale).filter(|v| self.fits(pos, *v)) else {
            skipped(&self.nodes[pos], "size");
            self.stop(app, idx, pos);
            return;
        };
        if !self.resources.contains_key(&site) && self.resources.len() >= MAX_PARTITIONS {
            skipped(&self.nodes[pos], "partitions");
            self.stop(app, idx, pos);
            return;
        }
        let epoch = next_epoch(app);
        // A child-initiated navigation already has a live route. For a
        // parent-initiated change, recover the same frame's admission slot.
        // Both paths start a new epoch with a fresh browser-issued grant.
        let tab = if let Some(old) = self.nodes[pos].route() {
            old.tab
        } else if let Some(tab) = self.departures.tab_for(self.nodes[pos].owner, spec.id, spec.navigation, epoch) {
            tab
        } else {
            self.stop(app, idx, pos);
            return;
        };
        let embedding = Embedding {
            partition: self.partition,
            ancestors: spec.ancestors.clone(),
            scripts_disabled: spec.scripts_disabled,
            forms_disabled: spec.forms_disabled,
            frame_policy: spec.frame_policy.clone(),
        };
        let bucket = self.resources.entry(site.clone())
            .or_insert_with(|| Resources::new(app.settings.block_third_party_cookies));
        // The visible page may take the pool share of background pages.
        if idx == app.active && !sites::can_start_frame(tab, epoch, &site, self.partition) {
            app.make_room_for_frame(tab, epoch, &site, self.partition);
        }
        let config = bucket.config(app, site, embedding, view);
        let handle = ContentHandle::spawn(tab, epoch, config, app.sink.clone());
        let Some(binding) = handle.binding_id() else {
            let full = handle.admission_rejected();
            #[cfg(target_os = "android")]
            if full {
                log::info!("isolation embedded admission rejected tab={tab} epoch={epoch} site-limit");
            } else {
                log::info!("isolation embedded start failed tab={tab} epoch={epoch}");
            }
            let kind = if full { Kind::ProcessLimit } else { Kind::Unavailable };
            self.fail(app, idx, pos, kind, Some(&request));
            return;
        };
        let visible = idx == app.active && !app.in_background && !spec.clip.is_empty();
        // The Android lab reads these lines. Desktop has no log backend here.
        #[cfg(target_os = "android")]
        log::info!("isolation embedded start id={binding} tab={tab} epoch={epoch} owner={} depth={} visible={visible}",
            self.nodes[pos].owner.tab, spec.ancestors.len());
        #[cfg(not(target_os = "android"))]
        let _ = binding;
        let old = self.nodes[pos].document.replace(Document {
            handle, view, url: None, state: PageState::default(), scroll: (0.0, 0.0),
            frame: None, revision: 0, handoffs, retry: (request.method == "GET").then(|| request.clone()),
        });
        let handle = &self.nodes[pos].document.as_ref().unwrap().handle;
        handle.send(ToContent::SetActive(visible));
        handle.send(ToContent::Navigate { request, push_history: false });
        if let Some(old) = old {
            self.detach(Route::of(&old.handle));
        }
    }

    fn resize(&mut self, app: &App, idx: usize, pos: usize, prev_hidden: bool) {
        if self.nodes[pos].document.is_none() { return; }
        let Some(view) = frame_view(&self.nodes[pos].spec, app.view_for(idx).scale).filter(|v| self.fits(pos, *v)) else {
            self.stop(app, idx, pos);
            return;
        };
        let node = &mut self.nodes[pos];
        let doc = node.document.as_mut().unwrap();
        if view != doc.view {
            doc.view = view;
            doc.frame = None;
            doc.handle.send(ToContent::Resize(view));
        }
        let hidden = node.spec.clip.is_empty();
        if hidden || !node.spec.interactive { self.input.revoke(Route::of(&doc.handle)); }
        if prev_hidden != hidden {
            doc.handle.send(ToContent::SetActive(!hidden && idx == app.active && !app.in_background));
            if hidden { doc.frame = None; }
        }
    }

    pub(super) fn sync_scale(&mut self, app: &App, idx: usize) {
        self.display.invalidate();
        for pos in (0..self.nodes.len()).rev() {
            let Some(node) = self.nodes.get(pos) else { continue };
            self.resize(app, idx, pos, node.spec.clip.is_empty());
        }
    }
}

impl Tree {
    /// Accept changes only from a live, committed owner. The inherited
    /// suffix of the ancestor chain is the browser's own record.
    fn snapshot(&mut self, app: &mut App, idx: usize, owner: Route, snapshot: Snapshot) {
        let (url, inherited, scripts_disabled, forms_disabled) = if owner.tab & CHILD != 0 {
            let Some(pos) = self.position(owner) else { return };
            let node = &mut self.nodes[pos];
            let Some(document) = &mut node.document else { return };
            let Some(url) = &document.url else { return };
            if snapshot.revision <= document.revision { return; }
            document.revision = snapshot.revision;
            (url.clone(), node.spec.ancestors.clone(), node.spec.scripts_disabled, node.spec.forms_disabled)
        } else {
            let Some(url) = app.tabs[idx].current_url.clone() else { return };
            if !embedding::clean_url(&url) || snapshot.revision <= self.root_revision
                || self.handle(app, idx, owner).and_then(|h| h.site()) != Some(sites::key_for_url(&url).as_str()) {
                return;
            }
            self.root_revision = snapshot.revision;
            if self.partition == 0 { self.partition = next_epoch(app); }
            (url, Vec::new(), false, false)
        };
        self.display.invalidate();
        let mut removed = Vec::new();
        self.nodes.retain(|node| {
            if node.owner != owner || snapshot.frames.iter().any(|f| node.matches(owner, f.id, f.navigation)) {
                return true;
            }
            if let Some(route) = node.route() {
                self.departures.record(Departure { owner, id: node.spec.id, navigation: node.spec.navigation, tab: route.tab });
                removed.push(route);
            }
            false
        });
        for route in removed { self.detach(route); }

        for mut frame in snapshot.frames {
            frame.scripts_disabled |= scripts_disabled;
            frame.forms_disabled |= forms_disabled;
            frame.clip = frame.clip.intersect(&frame.rect);
            if let Some(pos) = self.nodes.iter().position(|n| n.matches(owner, frame.id, frame.navigation)) {
                let spec = &mut self.nodes[pos].spec;
                // A request, policy or owner change needs a fresh navigation.
                if !frame.placement_only || spec.ancestors != frame.ancestors || spec.scripts_disabled != frame.scripts_disabled
                    || spec.forms_disabled != frame.forms_disabled || spec.request.url != frame.request.url
                    || spec.request.method != frame.request.method || spec.frame_policy != frame.frame_policy {
                    self.stop(app, idx, pos);
                    continue;
                }
                let hidden = spec.clip.is_empty();
                spec.rect = frame.rect;
                spec.clip = frame.clip;
                spec.anchor = frame.anchor;
                spec.interactive = frame.interactive;
                self.resize(app, idx, pos, hidden);
                continue;
            }

            // A previously detached frame has no outstanding navigation.
            // A layout update cannot recreate it or resubmit its form.
            if frame.placement_only { continue; }
            let chain_ok = embedding::valid_chain(&frame.ancestors, &url, &inherited);
            let request = frame.ancestors.first()
                .filter(|_| chain_ok && !frame.origin_sandboxed && sites::key_for_url(&frame.request.url) != sites::key_for_url(&url))
                .and_then(|origin| embedding::navigation(&frame.request, origin));
            if self.nodes.len() >= embedding::MAX_FRAMES || request.is_none() {
                if let Some(handle) = self.handle(app, idx, owner) {
                    handle.send(ToContent::RemoteLoaded { id: frame.id, navigation: frame.navigation, document: 0 });
                }
                continue;
            }
            // One copy of any POST lives only in the pending navigation.
            Arc::make_mut(&mut frame.request).body = None;
            frame.placement_only = true;
            let pos = self.nodes.len();
            self.nodes.push(Node { owner, spec: frame, document: None, load: FrameLoad::new(Instant::now()), stopped: None });
            self.launch(app, idx, pos, request.unwrap(), 0);
        }
    }

    /// The browser supplies both endpoints. No renderer-supplied origin is
    /// accepted as the sender's identity on either side of postMessage.
    fn message(&self, app: &App, idx: usize, sender: Route, mut message: RemoteMessage) {
        let upwards = message.id == 0 && message.navigation == 0;
        let node = if upwards {
            self.nodes.iter().find(|node| node.route() == Some(sender))
        } else {
            self.nodes.iter().find(|n| n.matches(sender, message.id, message.navigation))
        };
        let Some(node) = node else { return };
        let Some(child) = node.document.as_ref() else { return };
        let Some(url) = child.url.as_ref() else { return };
        let Some(owner) = self.handle(app, idx, node.owner) else { return };
        let parent_origin = &node.spec.ancestors[0];
        let child_origin = url.origin();
        let (target, from, to) = if upwards {
            message.id = node.spec.id;
            message.navigation = node.spec.navigation;
            (owner, &child_origin, parent_origin)
        } else {
            message.id = 0;
            message.navigation = 0;
            (&child.handle, parent_origin, &child_origin)
        };
        if embedding::message_allowed(&message.target_origin, from, to) {
            target.send(ToContent::RemoteMessage { message, origin: from.clone() });
        }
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
        let Some(mut next) = embedding::navigation(&request, &initiator) else {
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
        // Every real navigation gets a fresh epoch, even within the same
        // site. Delayed input and queued replies cannot cross it.
        self.launch(app, idx, pos, next, handoffs);
    }

    fn event(&mut self, app: &mut App, idx: usize, sender: Route, msg: FromContent) {
        let Some(pos) = self.position(sender) else { return };
        let Some(doc) = self.nodes[pos].document.as_mut() else { return };
        let active = idx == app.active && !app.in_background;
        match msg {
            FromContent::RemoteFrames(snapshot) => self.snapshot(app, idx, sender, snapshot),
            FromContent::RemoteMessage(message) => self.message(app, idx, sender, message),
            FromContent::Committed { url, .. } => {
                if doc.url.is_some() || !embedding::clean_url(&url)
                    || doc.handle.site() != Some(sites::key_for_url(&url).as_str()) {
                    self.stop(app, idx, pos);
                    return;
                }
                doc.url = Some(url);
                doc.handoffs = 0;
                #[cfg(target_os = "android")]
                log::info!("isolation embedded committed tab={} epoch={}", sender.tab, sender.epoch);
            }
            FromContent::Loading(None) => {
                if doc.url.is_some() {
                    self.complete(app, idx, pos);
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
                doc.frame = Some(frame);
                if active { app.request_redraw(); }
                return;
            }
            FromContent::VideoReady => {}
            FromContent::State(state) => doc.state = state,
            FromContent::SelectDropdown { node, options, rect } if active => {
                self.open_select(app, sender, node, options, rect);
            }
            FromContent::UrlChanged { url, .. } | FromContent::HistoryTraversed { url, .. } => {
                if sites::same_document_url(doc.url.as_ref(), &url) { doc.url = Some(url); }
                return;
            }
            FromContent::ScrollTo { x, y } => { doc.scroll_to(x, y); }
            FromContent::ScrollBy { dx, dy } if active => self.scroll_by(app, pos, dx, dy),
            FromContent::Navigate { request, .. } => self.navigate(app, idx, pos, request),
            FromContent::Crashed(_) => {
                #[cfg(target_os = "android")]
                log::info!("isolation embedded stopped tab={} epoch={}", sender.tab, sender.epoch);
                match load_failure(doc.url.is_some()) {
                    Some(kind) => self.fail(app, idx, pos, kind, None),
                    None => self.stop(app, idx, pos),
                }
                self.retry_one_blocked(app, idx);
            }
            // No access to top-level actions, clipboard, dialogs, downloads,
            // history, chrome, external intents or orientation control.
            _ => return,
        }
        if active { app.request_redraw(); }
    }

    pub(super) fn drop_rasters(&mut self) {
        self.display = view::Display::default();
        for doc in self.nodes.iter_mut().filter_map(|n| n.document.as_mut()) {
            doc.frame = None;
        }
    }

    /// A profile change can retire embedded workers while their owner is
    /// still loading. Complete its outstanding loads once and revoke input
    /// without redirecting queued keys or pointer releases to the root.
    fn retire(&mut self, app: &App, idx: usize) {
        for pos in 0..self.nodes.len() {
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
        self.tabs.iter().flat_map(|tab| &tab.embeds.nodes).filter_map(|n| n.load.deadline).min()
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

    pub(super) fn on_remote_message(&self, idx: usize, tab: u64, epoch: u64, message: RemoteMessage) {
        self.tabs[idx].embeds.message(self, idx, Route { tab, epoch }, message);
    }
}

pub(super) fn child_id(tab: u64) -> bool { tab & CHILD != 0 }

#[cfg(test)]
mod tests {
    use super::*;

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
}
