//! The agent's browser: isolated contexts (cookie jar + localStorage),
//! tabs with frames, stable refs, events (dialogs, popups, downloads),
//! console and network logs, and the operations behind the tools.

use rabbithole_engine::net::Initiator;
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rabbithole_engine::dom::{Document, DocumentWeak, NodeId};
use rabbithole_engine::net::{AccessPolicy, CookieJar, HeaderProfile, NetContext, NetLog, Request, Url};
use rabbithole_engine::script::{CacheStorage, IndexedDbRegistry, ServiceWorkerRegistry};
use rabbithole_engine::scripting::ScriptOutcome;
use rabbithole_engine::style::{Display, Overflow, Visibility};
use rabbithole_engine::{DialogPolicy, Engine, Loaded, LocalStorage, Modifiers, Page, Viewport};
use serde_json::Value;

use crate::ax::{self, clip_text, esc, Ax, BuildOptions, BuildStats, FrameView, GeoMap, Kind};
use crate::overlay::{self, Overlay, Reach};
use crate::refs::{Ref, RefMap};
use crate::snapshot::{self, RenderCtx};
use crate::tool_set::ToolSet;
use crate::wait::{self, Settled};

/// Startup configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// Persistent profile of the default context (cookies and web storage);
    /// `None` = in-memory only.
    pub profile_dir: Option<PathBuf>,
    /// Identify as RabbitHoleBot and respect robots.txt (opt-in; default
    /// false = the same standard browser identity as the GUI).
    pub bot: bool,
    pub viewport: Viewport,
    pub javascript: bool,
    /// Download images while loading (screenshots load them on demand).
    pub images: bool,
    /// Cap of the auto-wait after loads and actions.
    pub settle_cap: Duration,
    /// Only these domains (and subdomains) may be loaded. Fixed when the
    /// agent is created; `open allowlist=` can only narrow it.
    pub allowlist: Vec<String>,
    /// Reach loopback and private network addresses (default false: public
    /// addresses only).
    pub allow_local: bool,
    /// Open `file:` URLs (default false). Web pages can never read them.
    pub allow_file: bool,
    /// Loopback endpoints that stand for public servers in tests.
    #[doc(hidden)]
    pub test_public_addrs: Vec<SocketAddr>,
    /// Scan system fonts (faithful screenshots; slower startup).
    pub system_fonts: bool,
    /// `open` and navigating actions return the full snapshot instead of
    /// the short page summary (default false).
    pub full_snapshot_on_open: bool,
    /// The tools on offer (default: all). The others are refused.
    pub tools: ToolSet,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            profile_dir: None,
            bot: false,
            viewport: Viewport { width: 1280.0, height: 800.0 },
            javascript: true,
            images: false,
            settle_cap: Duration::from_secs(5),
            allowlist: Vec::new(),
            allow_local: false,
            allow_file: false,
            test_public_addrs: Vec::new(),
            system_fonts: false,
            full_snapshot_on_open: false,
            tools: ToolSet::default(),
        }
    }
}

/// Output of an operation: text (and optionally a PNG).
#[derive(Debug, Default, Clone)]
pub struct Out {
    pub text: String,
    pub png: Option<Vec<u8>>,
    /// Known operation failure, independent of page-controlled output text.
    /// Standalone callers retain their existing Result/MCP error policy.
    pub failed: bool,
}

impl Out {
    pub fn text(t: impl Into<String>) -> Out {
        Out { text: t.into(), png: None, failed: false }
    }
}

/// An isolated browsing context.
pub struct Context {
    pub name: String,
    pub cookies: Arc<Mutex<CookieJar>>,
    storage: Arc<Mutex<LocalStorage>>,
    indexed_db: IndexedDbRegistry,
    service_workers: ServiceWorkerRegistry,
    // An ephemeral context uses memory only and owns no directory.
    dir: Option<PathBuf>,
}

impl Context {
    fn new(name: &str, dir: Option<PathBuf>) -> Context {
        let service_workers = ServiceWorkerRegistry::default();
        let (jar, storage, indexed_db) = if let Some(dir) = &dir {
            let _ = std::fs::create_dir_all(dir);
            let jar = CookieJar::load(&dir.join("cookies.txt")).unwrap_or_default();
            let indexed_db = IndexedDbRegistry::open(dir.join("indexed-db")).unwrap_or_else(|error| {
                eprintln!("RabbitHole IndexedDB context storage: {error}");
                IndexedDbRegistry::default()
            });
            let cache = CacheStorage::open(dir.join("cache-storage.bin"));
            if let Err(error) = cache.and_then(|cache| {
                service_workers.configure_cache_storage(cache).map_err(std::io::Error::other)
            }) {
                eprintln!("RabbitHole Cache Storage context: {error}");
            }
            (jar, LocalStorage::load(dir.join("localstorage.txt")), indexed_db)
        } else {
            (CookieJar::new(), LocalStorage::default(), IndexedDbRegistry::default())
        };
        Context {
            name: name.to_string(), cookies: Arc::new(Mutex::new(jar)), storage: Arc::new(Mutex::new(storage)),
            indexed_db, service_workers, dir,
        }
    }

    fn save_cookies(&self) {
        if let Some(dir) = &self.dir {
            if let Ok(mut j) = self.cookies.lock() {
                let _ = j.save(&dir.join("cookies.txt"));
            }
        }
    }
}

/// A document in a tab (frame 0 = the top-level page).
pub struct Frame {
    pub page: Page,
    /// (parent frame, iframe element).
    pub parent: Option<(usize, NodeId)>,
}

/// A download that was not saved.
#[derive(Debug, Clone)]
pub struct Download {
    pub id: u32,
    pub name: String,
    pub url: String,
    pub size: Option<u64>,
    pub content_type: String,
    request: Request,
}

#[derive(Clone)]
struct HistoryEntry {
    request: Request,
    document: DocumentWeak,
}

pub struct Tab {
    pub id: u32,
    pub ctx: usize,
    pub frames: crate::frame_set::FrameSet,
    pub refs: RefMap,
    history: Vec<HistoryEntry>,
    hist_pos: usize,
    pub netlog: Arc<NetLog>,
    pub console: VecDeque<(String, String)>,
    console_reported_errors: usize,
    /// The last local file the engine would not let a page open.
    refused_file: Option<String>,
    /// Events not yet reported to the agent.
    pub events: Vec<String>,
    pub invalid: Vec<(usize, NodeId)>,
    pub dialog_policy: DialogPolicy,
    pub opener: Option<u32>,
    /// Popup not loaded yet.
    pub pending: Option<Url>,
    /// The document that asked for `pending`; `None` for a restored session.
    pending_from: Option<Url>,
    /// The request the document that opened this popup made for it.
    pending_request: Option<Request>,
    /// Network id of the last request when the current document loaded.
    pub load_net_id: u64,
    pub status: u16,
    /// Rendered viewport just before the current action (visual-change
    /// detection when the content did not change).
    pub before_frame: Option<rabbithole_engine::diff::Frame>,
    /// URL and title of the last page header given to the agent.
    header_given: Option<(String, String)>,
    /// Every change of the last action, when its reply left some out.
    pub(crate) changes: Vec<String>,
}

impl Tab {
    fn new(id: u32, ctx: usize) -> Tab {
        Tab {
            id,
            ctx,
            frames: crate::frame_set::FrameSet::default(),
            refs: RefMap::default(),
            history: Vec::new(),
            hist_pos: 0,
            netlog: NetLog::new(),
            console: VecDeque::new(),
            console_reported_errors: 0,
            refused_file: None,
            events: Vec::new(),
            invalid: Vec::new(),
            dialog_policy: DialogPolicy { confirm: false, prompt: None },
            opener: None,
            pending: None,
            pending_from: None,
            pending_request: None,
            load_net_id: 0,
            status: 0,
            before_frame: None,
            header_given: None,
            changes: Vec::new(),
        }
    }

    pub fn page(&self) -> Option<&Page> {
        self.frames.root()
    }
}

/// The URL that stands for `page` when it asks for a navigation or a popup.
/// The request does not say which frame made it, so any web document in the
/// tree makes the whole tree count as a web page.
fn requester(page: &Page) -> Url {
    fn web(page: &Page) -> Option<&Url> {
        if matches!(page.url.scheme.as_str(), "http" | "https" | "data" | "blob") {
            return Some(&page.url);
        }
        page.frames.children.iter().filter_map(|child| child.page.as_deref()).find_map(web)
    }
    web(page).unwrap_or(&page.url).clone()
}

/// Fence marking page-derived content (prompt-injection safety).
pub fn fence(body: &str) -> String {
    fenced(body, false)
}

/// The same, with the marks `read` puts around text that is not visible yet.
/// Only there: page text of the other tools could hold their characters.
pub(crate) fn fence_read(body: &str) -> String {
    fenced(body, true)
}

fn fenced(body: &str, marks: bool) -> String {
    let mut buf = [0u8; 4];
    if rabbithole_engine::scripting::fill_random(&mut buf).is_err() {
        return "Page content withheld because secure randomness is unavailable.".into();
    }
    let nonce: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    let mut clean = body.replace(['⟦', '⟧'], "|");
    for (mark, slash) in [(crate::read::UNSEEN_FROM, ""), (crate::read::UNSEEN_TO, "/")] {
        if clean.contains(mark) { clean = clean.replace(mark, &if marks { format!("⟦{slash}{}⟧", ax::UNSEEN) } else { String::new() }); }
    }
    format!("⟦page {nonce}⟧\n{clean}\n⟦/page {nonce}⟧")
}

/// The browser driven by an agent.
pub struct Agent {
    pub engine: Engine,
    pub cfg: Config,
    /// What the pages and tools may reach (shared with the network stack).
    pub(crate) policy: Arc<AccessPolicy>,
    pub contexts: Vec<Context>,
    pub tabs: Vec<Tab>,
    pub active: Option<usize>,
    current_ctx: usize,
    next_tab: u32,
    next_download: u32,
    pub downloads: Vec<Download>,
    /// Mutating calls, for replay/export.
    pub action_log: Vec<(String, Value, String)>,
    pub live: Option<crate::live::Live>,
    fonts_loaded: bool,
    /// An explicit action condition owns the subsequent event-loop wait.
    pub(crate) defer_settle: bool,
    /// The first summary of the session said how to go on from one.
    advised: bool,
    /// Said once what to do about a wait for something already there.
    pub(crate) waited: bool,
    /// The client knows `load_more`: it was told, or it used it.
    pub(crate) feed_known: bool,
    /// The client asked for the added texts of this action to be shortened.
    pub(crate) brief: bool,
    /// The controls the current action is for (frame, node).
    pub(crate) touched: Vec<(usize, NodeId)>,
    /// Suggest `network` for content that came from an API: once, and then
    /// only to a client that uses it. Never in a session without the tool.
    pub(crate) hint_network: bool,
    pub(crate) uses_network: bool,
    /// The reply will be cut to its first line (an earlier step of a batch).
    pub(crate) one_line: bool,
}

/// Short form of a URL for messages.
pub fn short_url(u: &str) -> String {
    clip_text(u, 100)
}

impl Agent {
    /// Collector work that is owed, for about `slice`; returns whether more
    /// remains. For the time between two commands: the pages have no other
    /// idle time.
    pub fn rest(&mut self, slice: Duration) -> bool {
        let deadline = std::time::Instant::now() + slice;
        let mut more = false;
        for tab in &mut self.tabs {
            more |= tab.frames.finish_owed_gc(&self.engine, deadline);
        }
        more
    }

    pub fn new(cfg: Config) -> Agent {
        let mut engine = if cfg.system_fonts { Engine::new() } else { Engine::new_bundled_fonts_only() };
        engine.system_generics = cfg.system_fonts;
        engine.scripting = cfg.javascript;
        // An agent reads the whole page.
        engine.render_skipped_contents = true;
        engine.loader.load_scripts = cfg.javascript;
        engine.loader.load_images = cfg.images;
        // Like the GUI: images load after the first layout, by position.
        engine.loader.prefetch_images = !engine.loader.defer_offscreen_images;
        engine.loader.load_fonts = cfg.images;
        engine.loader.fetcher.set_header_profile(if cfg.bot { HeaderProfile::Bot } else { HeaderProfile::Browser });
        let policy = Arc::new(AccessPolicy::new(cfg.allow_local, cfg.allow_file, cfg.allowlist.clone()).with_test_public(cfg.test_public_addrs.clone()));
        engine.loader.fetcher.net = NetContext::restricted(policy.clone());
        let default = Context::new("default", cfg.profile_dir.clone());
        let fonts_loaded = cfg.system_fonts;
        let hint_network = cfg.tools.has("network");
        let mut a = Agent {
            engine,
            cfg,
            policy,
            contexts: vec![default],
            tabs: Vec::new(),
            active: None,
            current_ctx: usize::MAX,
            next_tab: 0,
            next_download: 0,
            downloads: Vec::new(),
            action_log: Vec::new(),
            live: None,
            fonts_loaded,
            defer_settle: false,
            advised: false,
            waited: false,
            feed_known: false,
            brief: false,
            touched: Vec::new(),
            hint_network,
            uses_network: false,
            one_line: false,
        };
        a.activate_ctx(0);
        a
    }

    /// Switch identity: normal browser headers (default) or the opt-in
    /// RabbitHoleBot identity (which also enforces robots.txt).
    pub fn set_bot(&mut self, bot: bool) {
        self.cfg.bot = bot;
        self.engine.loader.fetcher.set_header_profile(if bot { HeaderProfile::Bot } else { HeaderProfile::Browser });
    }

    pub fn set_robots(&mut self, on: bool) {
        self.engine.loader.fetcher.respect_robots = on;
    }

    fn activate_ctx(&mut self, ci: usize) {
        if self.current_ctx == ci {
            return;
        }
        self.engine.share_local_storage(self.contexts[ci].storage.clone());
        self.engine.indexed_db = self.contexts[ci].indexed_db.clone();
        self.engine.service_workers = self.contexts[ci].service_workers.clone();
        self.engine.loader.fetcher.cookies = Some(self.contexts[ci].cookies.clone());
        self.current_ctx = ci;
    }

    /// Point the engine at a tab's context, network log and dialog policy.
    pub(crate) fn prepare(&mut self, ti: usize) {
        let ci = self.tabs[ti].ctx;
        self.activate_ctx(ci);
        self.engine.loader.fetcher.log = Some(self.tabs[ti].netlog.clone());
        self.engine.dialog_policy = self.tabs[ti].dialog_policy.clone();
        let policy = self.tabs[ti].dialog_policy.clone();
        self.tabs[ti].frames.visit_mut(|page| page.script.dialog_policy=policy.clone());
    }

    /// Defer automatic quiet-period waits while an explicit condition owns the
    /// deadline. Nested batch steps restore their parent's mode, including when
    /// an action unwinds; the panic itself is never converted to tool success.
    pub(crate) fn without_auto_settle<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> T {
        let saved = self.defer_settle;
        self.defer_settle = true;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(self)));
        self.defer_settle = saved;
        match result {
            Ok(value) => value,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }

    /// Index of the active tab.
    pub fn tab_index(&self) -> Result<usize, String> {
        let how = self.cfg.tools.hint("open", ": call open with a url first");
        let ti = self.active.ok_or_else(|| format!("No page open{how}."))?;
        if self.tabs[ti].frames.is_empty() && self.tabs[ti].pending.is_none() {
            return Err(format!("No page open in this tab{how}."));
        }
        Ok(ti)
    }

    pub fn context_index(&mut self, name: &str) -> usize {
        if let Some(i) = self.contexts.iter().position(|c| c.name == name) {
            return i;
        }
        self.contexts.push(Context::new(name, None));
        self.contexts.len() - 1
    }

    pub fn new_tab(&mut self, ctx: usize) -> usize {
        self.next_tab += 1;
        self.tabs.push(Tab::new(self.next_tab, ctx));
        self.tabs.len() - 1
    }

    /// `from` is the document that asked for the navigation; `None` for the
    /// operator's own (`open`, back/forward, reload).
    fn check_navigation(&self, url: &Url, from: Option<&Url>) -> Result<(), String> {
        self.policy.check_url(url)?;
        match from {
            Some(from) if url.scheme == "file" => self.policy.check_file_from(&Initiator::of(from)),
            _ => Ok(()),
        }
    }

    // ------------------------------------------------------------ loading

    /// Load a request into a tab's top frame (or a child frame). Returns a
    /// short report of what happened (navigation, download, error).
    pub fn navigate(&mut self, ti: usize, req: Request, push_history: bool) -> Result<String, String> {
        self.navigate_request(ti, req, push_history, true, false, 6, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn navigate_request(&mut self, ti: usize, req: Request, push_history: bool, allow_fragment: bool, traversal: bool, remaining: u8, mut from: Option<Url>) -> Result<String, String> {
        self.prepare(ti);
        self.check_navigation(&req.url, from.as_ref()).map_err(|e| format!("Navigation blocked: {e}"))?;
        if allow_fragment && self.fragment_request(ti, 0, &req, traversal) {
            let old_url = self.tabs[ti].frames[0].url.clone();
            let push = push_history && old_url != req.url;
            let applied = self.tabs[ti].frames.with_page(&self.engine, 0, |page| {
                self.engine.navigate_fragment(page, req.url.clone(), push, traversal)
            })?;
            if applied.is_none() { return Err("The document changed before fragment navigation".into()); }
            if push {
                let tab = &mut self.tabs[ti];
                tab.history.truncate(tab.hist_pos + if tab.history.is_empty() { 0 } else { 1 });
                tab.history.push(HistoryEntry { request: req.clone(), document: tab.frames[0].doc.weak_identity() });
                tab.hist_pos = tab.history.len() - 1;
            }
            let mut report = format!("same-document navigation to {}", esc(&req.url.to_string()));
            if !self.defer_settle {
                let settled = {
                    let tab = &mut self.tabs[ti];
                    let log = tab.netlog.clone();
                    wait::settle(&self.engine, &mut tab.frames[0], Some(&log), self.cfg.settle_cap)
                };
                self.collect_events(ti, &settled);
                if let Some(pending) = &settled.pending {
                    report.push_str(&format!("\nNote: page not fully settled after {:.1} s: waiting for {pending}", settled.elapsed.as_secs_f32()));
                }
                if let Some(nav) = settled.navigation {
                    if remaining > 0 {
                        let from = self.tabs[ti].page().map(requester);
                        let next = self.navigate_request(ti, nav.request, !nav.replace, true, false, remaining - 1, from)?;
                        if !next.is_empty() { report.push_str(&format!("\n{next}")); }
                    } else {
                        self.tabs[ti].frames[0].script.pending_navigation = Some(nav);
                        report.push_str("\nNavigation chain limit reached; navigation remains pending.");
                    }
                }
            }
            self.load_frames(ti);
            self.drain_all_consoles(ti);
            return Ok(report);
        }
        let vp = self.cfg.viewport;
        let mut req = req;
        let mut report = String::new();
        let mut hops = 0;
        let page = loop {
            hops += 1;
            // Script and meta-refresh redirects are checked before loading too.
            self.check_navigation(&req.url, from.as_ref()).map_err(|e| format!("Navigation blocked: {e}"))?;
            let loaded = match req.url.scheme.as_str() {
                "about" if req.url.is_blank_document() => Ok(Loaded::Page(self.engine.loader.load_html("", req.url.clone(), vp))),
                _ => self.engine.loader.load_request(&req, vp),
            };
            let loaded = match loaded {
                Ok(l) => l,
                Err(e) => {
                    let msg = e.to_string();
                    let mut m = format!("Navigation to {} failed: {msg}", short_url(&req.url.to_string()));
                    if msg.contains("HTTP 401") || msg.contains("HTTP 403") {
                        m.push_str(". The site refused the request (login required or bot blocked).");
                    } else if msg.contains("HTTP 429") {
                        m.push_str(". Rate limited: wait before retrying.");
                    }
                    return Err(m);
                }
            };
            match loaded {
                Loaded::NoContent => {
                    let msg = format!("{} answered without content: the page stays.", short_url(&req.url.to_string()));
                    self.tabs[ti].events.push(msg.clone());
                    return Ok(msg);
                }
                Loaded::Download(stream) => {
                    self.next_download += 1;
                    let d = Download {
                        id: self.next_download,
                        name: stream.suggested_filename(),
                        url: stream.url.to_string(),
                        size: stream.content_length,
                        content_type: stream.content_type.clone(),
                        request: req.clone(),
                    };
                    drop(stream);
                    let msg = format!(
                        "Download #{} offered: \"{}\" ({}, {}) from {} — not saved.{}",
                        d.id,
                        esc(&d.name),
                        d.size.map(human_size).unwrap_or_else(|| "size unknown".into()),
                        d.content_type,
                        short_url(&d.url),
                        if self.cfg.tools.has("tabs") { format!(" Save it with tabs action=download id={} path=FILE.", d.id) } else { String::new() }
                    );
                    self.downloads.push(d);
                    self.tabs[ti].events.push(msg.clone());
                    return Ok(msg);
                }
                Loaded::Page(p) => {
                    let mut page = self.engine.build_page(p, vp);
                    // Page-requested redirects (script, meta refresh).
                    let s = if self.defer_settle {
                        Settled {
                            navigation: page.script.pending_navigation.take(),
                            new_windows: std::mem::take(&mut page.script.new_windows),
                            dialogs: std::mem::take(&mut page.script.dialogs),
                            ..Settled::default()
                        }
                    } else {
                        wait::settle(&self.engine, &mut page, Some(&self.tabs[ti].netlog), self.cfg.settle_cap)
                    };
                    let asked_by = requester(&page);
                    self.collect_side_effects(ti, &asked_by, &s.dialogs, &s.new_windows);
                    if let Some(nav) = s.navigation {
                        if hops < 6 {
                            report.push_str(&format!("(redirected by the page to {})\n", short_url(&nav.request.url.to_string())));
                            self.drain_console(ti, &mut page);
                            req = nav.request;
                            from = Some(asked_by);
                            continue;
                        }
                    }
                    if let Some(p) = s.pending {
                        report.push_str(&format!("Note: page not fully settled after {:.1} s: waiting for {p}\n", s.elapsed.as_secs_f32()));
                    }
                    break page;
                }
            }
        };
        let mut page = page;
        self.drain_console(ti, &mut page);
        let tab = &mut self.tabs[ti];
        tab.status = page.status;
        tab.frames = crate::frame_set::FrameSet::from_page(page);
        tab.refs.new_document();
        tab.invalid.clear();
        tab.pending = None;
        tab.load_net_id = tab.netlog.last_id();
        if push_history {
            tab.history.truncate(tab.hist_pos + if tab.history.is_empty() { 0 } else { 1 });
            tab.history.push(HistoryEntry { request: req.clone(), document: tab.frames[0].doc.weak_identity() });
            tab.hist_pos = tab.history.len() - 1;
        } else if let Some(entry) = tab.history.get_mut(tab.hist_pos) {
            entry.document = tab.frames[0].doc.weak_identity();
            entry.request = req.clone();
        }
        self.tabs[ti].header_given = None;
        self.tabs[ti].changes.clear();
        self.load_frames(ti);
        self.contexts[self.tabs[ti].ctx].save_cookies();
        Ok(report)
    }

    fn fragment_request(&self, ti: usize, frame: usize, req: &Request, traversal: bool) -> bool {
        let Some(current) = self.tabs[ti].frames.get(frame) else { return false };
        req.method == "GET" && req.body.is_none()
            && current.page.url.without_fragment() == req.url.without_fragment()
            && (traversal || req.url.fragment.is_some() || current.page.url.fragment != req.url.fragment)
    }

    /// The engine alone loads/owns nested contexts; the agent exposes a
    /// bounded index over those same documents, never a second download.
    pub(crate) fn load_frames(&mut self, ti:usize) {
        let remap=self.tabs[ti].frames.refresh(&self.policy);
        let tab=&mut self.tabs[ti];
        tab.refs.remap_frames(&remap);
        tab.invalid=tab.invalid.iter().filter_map(|(frame,node)| {
            remap.get(*frame).copied().flatten().map(|frame|(frame,*node))
        }).collect();
    }

    pub(crate) fn collect_events(&mut self, ti: usize, s: &Settled) {
        let from = self.tabs[ti].page().map(requester);
        if let Some(from) = from {
            self.collect_side_effects(ti, &from, &s.dialogs, &s.new_windows);
        }
    }

    fn collect_side_effects(&mut self, ti: usize, from: &Url, dialogs: &[rabbithole_engine::Dialog], windows: &[Request]) {
        let policy = self.tabs[ti].dialog_policy.clone();
        for d in dialogs {
            let answer = match d.kind {
                "alert" => "dismissed".to_string(),
                "confirm" => {
                    if policy.confirm {
                        "accepted (returned true)".into()
                    } else {
                        "dismissed (returned false; repeat the action with dialog=accept to accept)".into()
                    }
                }
                _ => match &policy.prompt {
                    Some(t) if t.is_empty() => "accepted with the default value".into(),
                    Some(t) => format!("answered \"{}\"", esc(t)),
                    None => "cancelled (returned null; repeat with dialog=accept or dialog=\"text\")".into(),
                },
            };
            self.tabs[ti].events.push(format!("Dialog {}(\"{}\") → {answer}", d.kind, esc(&clip_text(&d.message, 200))));
        }
        for request in windows {
            let u = &request.url;
            let opener = self.tabs[ti].id;
            let ctx = self.tabs[ti].ctx;
            let ni = self.new_tab(ctx);
            self.tabs[ni].pending = Some(u.clone());
            self.tabs[ni].pending_from = Some(from.clone());
            self.tabs[ni].pending_request = Some(request.clone());
            self.tabs[ni].opener = Some(opener);
            let id = self.tabs[ni].id;
            let url = u.to_string();
            self.tabs[ti].events.push(if self.cfg.tools.has("tabs") {
                format!("New tab t{id} opened: {} (switch with tabs action=switch id={id})", short_url(&url))
            } else {
                // The only way to it is its address, so it is given whole.
                format!("New tab t{id} opened: {}{}", clip_text(&url, 2000), self.cfg.tools.hint("open", " (open this url to see it)"))
            });
        }
    }

    fn drain_console(&mut self, ti: usize, page: &mut Page) {
        let (lines, refused) = (page.take_console(), page.take_refused_local());
        self.keep_console(ti, lines, refused);
    }

    /// `refused` is a local file the engine itself would not open: no request
    /// reaches the policy, so the tool result has to say why nothing happened.
    fn keep_console(&mut self, ti: usize, lines: Vec<(String, String)>, refused: Option<Url>) {
        let hint = if self.cfg.allow_file { "" } else { " (local files need --allow-file, and web pages never open them)" };
        let tab = &mut self.tabs[ti];
        if let Some(url) = refused {
            let refusal = format!("Not allowed to load local resource: {}{hint}", esc(&short_url(&url.to_string())));
            tab.events.push(format!("Navigation blocked: {refusal}"));
            tab.refused_file = Some(refusal);
        }
        for line in lines {
            if tab.console.len() >= 500 {
                tab.console.pop_front();
            }
            tab.console.push_back(line);
        }
    }

    pub(crate) fn drain_all_consoles(&mut self, ti: usize) {
        let (mut lines, mut refused) = (Vec::new(), None);
        self.tabs[ti].frames.visit_mut(|page| {
            lines.extend(page.take_console());
            refused = page.take_refused_local().or(refused.take());
        });
        self.keep_console(ti, lines, refused);
        let how = self.cfg.tools.hint("debug", " (debug console=true)");
        let tab = &mut self.tabs[ti];
        let errors = tab.console.iter().filter(|(l, _)| l == "error").count();
        if errors > tab.console_reported_errors {
            let n = errors - tab.console_reported_errors;
            let last = tab.console.iter().rev().find(|(l, _)| l == "error").map(|(_, m)| clip_text(m, 120)).unwrap_or_default();
            tab.events.push(format!("{n} new JS error(s), last: \"{}\"{how}", esc(&last)));
            tab.console_reported_errors = errors;
        }
    }

    /// Ensure the active tab's pending popup is loaded.
    pub fn ensure_loaded(&mut self, ti: usize) -> Result<(), String> {
        if let Some(u) = self.tabs[ti].pending.take() {
            let from = self.tabs[ti].pending_from.take();
            let request = self.tabs[ti].pending_request.take().filter(|r| r.url == u)
                .unwrap_or_else(|| { let client = from.as_ref().map_or(Initiator::Browser, Initiator::of); Request::get(u).from_client(client) });
            self.navigate_request(ti, request, true, true, false, 6, from)?;
        }
        self.load_frames(ti);
        Ok(())
    }

    // ------------------------------------------------------------ the tree

    pub(crate) fn frame_views(frames: &crate::frame_set::FrameSet) -> Vec<FrameView<'_>> {
        frames
            .iter()
            .enumerate()
            .map(|(i, f)| FrameView {
                page: f.page,
                children: frames.iter().enumerate().filter_map(|(j, g)| g.parent.filter(|(p, _)| *p == i).map(|(_, n)| (n, j))).collect(),
            })
            .collect()
    }

    /// Build the semantic tree of a tab.
    pub fn tree(&mut self, ti: usize, include_hidden: bool) -> (Ax, BuildStats, Vec<Overlay>) {
        self.tree_mode(ti, include_hidden, false, false)
    }

    /// With what is [`ax::UNSEEN`], marked. Replies to actions do without
    /// it: they tell what a person would see change.
    pub(crate) fn whole_tree(&mut self, ti: usize, include_hidden: bool) -> (Ax, BuildStats, Vec<Overlay>) {
        self.tree_mode(ti, include_hidden, true, false)
    }

    pub(crate) fn search_tree(&mut self, ti: usize, unseen: bool) -> (Ax, BuildStats, Vec<Overlay>) {
        self.tree_mode(ti, false, unseen, true)
    }

    fn tree_mode(&mut self, ti: usize, include_hidden: bool, unseen: bool, search: bool) -> (Ax, BuildStats, Vec<Overlay>) {
        self.load_frames(ti);
        let tab = &mut self.tabs[ti];
        let page = &tab.frames[0];
        let geo = ax::geometry(page);
        let overlays = overlay::detect(page, &geo);
        let main = if page.doc.descendants(Document::ROOT).any(|n| page.doc.is_element(n, "main") || page.doc.attr(n, "role") == Some("main")) {
            None
        } else {
            crate::read::main_content(page).filter(|&m| Some(m) != page.doc.body())
        };
        let opts = BuildOptions { include_hidden, unseen, invalid: tab.invalid.clone(), overlays: overlays.iter().map(|o| o.node).collect(), main };
        let views = Self::frame_views(&tab.frames);
        let (root, stats) = if search { ax::build_for_search(&views, &mut tab.refs, &opts) } else { ax::build(&views, &mut tab.refs, &opts) };
        (root, stats, overlays)
    }

    /// State before an action: the flat items, plus the painted viewport.
    pub fn before_state(&mut self, ti: usize) -> Vec<((usize, NodeId, u16, bool), String)> {
        self.capture_frame(ti);
        self.items(ti)
    }

    /// Paint the main frame's viewport for a later visual comparison.
    pub fn capture_frame(&mut self, ti: usize) {
        let frame = self.tabs[ti].frames.first().map(|f| self.engine.snapshot(&f.page));
        self.tabs[ti].before_frame = frame;
    }

    /// Flat items of the current tree (for diffs).
    pub fn items(&mut self, ti: usize) -> Vec<((usize, NodeId, u16, bool), String)> {
        let (root, _, _) = self.tree(ti, false);
        snapshot::flat_items(&root)
    }

    /// Header line of a snapshot: the title and the status are left out when
    /// the last header of this tab said the same.
    fn snapshot_line(&mut self, ti: usize) -> String {
        let line = self.page_line(ti);
        let Some(page) = self.tabs[ti].page() else { return line };
        let known = (page.status == 200 && !self.one_line).then(|| (page.url.to_string(), page.title.trim().to_string()));
        let same = known.is_some() && known == self.tabs[ti].header_given;
        let rest = same.then(|| format!("  {}  status=200", esc(&page.url.to_string()))).and_then(|given| line.split_once(&given).map(|(_, rest)| rest.to_string()));
        match rest {
            Some(rest) => format!("[same page] {}{rest}", esc(&known.unwrap().0)),
            None => { self.tabs[ti].header_given = known; line }
        }
    }

    /// Header line of a page.
    pub fn page_line(&self, ti: usize) -> String {
        let tab = &self.tabs[ti];
        let Some(page) = tab.page() else { return "[page] (none)".into() };
        let max_scroll = (page.content_height() - page.viewport.height).max(0.0);
        let mut s = format!("[page] \"{}\"  {}  status={}", esc(&clip_text(page.title.trim(), 120)), esc(&page.url.to_string()), page.status);
        if max_scroll > 0.0 {
            s.push_str(&format!("  scroll={}/{}", page.page_scroll.1.round(), max_scroll.round()));
        }
        if tab.frames.len() > 1 {
            s.push_str(&format!("  frames={}", tab.frames.len() - 1));
        }
        s
    }

    /// Render a snapshot of the active tab.
    pub fn snapshot_text(&mut self, ti: usize, max_tokens: usize, focus: Option<&str>, include_hidden: bool, urls: bool) -> Result<String, String> {
        let (root, stats, overlays) = self.whole_tree(ti, include_hidden);
        let page = &self.tabs[ti].frames[0];
        let viewport = rabbithole_engine::gfx::Rect::new(page.page_scroll.0, page.page_scroll.1, page.viewport.width, page.viewport.height);
        let notes: HashMap<NodeId, String> = overlays.iter().map(|o| (o.node, o.note(self.cfg.tools))).collect();
        let focus_node = match focus {
            Some(r) => Some(resolve_in(&self.tabs[ti].refs, r, &self.tabs[ti].frames)?),
            None => None,
        };
        let header = self.snapshot_line(ti);
        // The "expand" ref of a cut list: only the items not shown yet.
        let shown = focus.and_then(|r| crate::tools::truncated_list(self, ti, r));
        let tab = &mut self.tabs[ti];
        let mut ctx = RenderCtx { refs: &mut tab.refs, viewport, overlay_notes: &notes, clipped: 0 };
        let (lines, cut) = match (focus, focus_node) {
            (Some(r), Some((frame, node))) => {
                let sub = find_ax(&root, frame, node).ok_or_else(|| format!("{r} is not part of the visible page (hidden or removed)"))?;
                match shown {
                    Some(k) if sub.kind == crate::ax::Kind::List => {
                        let mut rest = sub.clone();
                        let items: Vec<_> = sub.children.iter().filter(|c| c.kind != crate::ax::Kind::Break).cloned().collect();
                        let total = items.len();
                        rest.children = items.into_iter().skip(k).collect();
                        let (mut lines, cut) = snapshot::render_budget(&rest, &mut ctx, max_tokens, urls, true);
                        lines.insert(0, format!("items {}–{total} of {total}", (k + 1).min(total)));
                        (lines, cut)
                    }
                    _ => snapshot::render_budget(sub, &mut ctx, max_tokens, urls, true),
                }
            }
            _ => snapshot::render_budget(&root, &mut ctx, max_tokens, urls, false),
        };
        let clipped = ctx.clipped;
        let mut body = header;
        body.push('\n');
        body.push_str(&lines.join("\n"));
        let mut out = fence(&body);
        let tools = self.cfg.tools;
        let mut notes = Vec::new();
        if clipped > 0 {
            notes.push(format!("{clipped} text(s) shortened (…){}.", tools.hint("read", ": read gives the main text whole")));
        }
        if lines.is_empty() && focus.is_none() {
            notes.push(no_content(tools));
        }
        if cut {
            let how = tools.hints(&[("snapshot", "expand a section with snapshot ref=@eN"), ("read", "use read for the main text")]).join(", or ");
            notes.push(format!("Snapshot cut at max_tokens={max_tokens}{}{how}.", if how.is_empty() { "" } else { ": " }));
        }
        if !include_hidden && (stats.hidden_text_chars > 40 || stats.hidden_items > 0) {
            notes.push(format!(
                "Hidden content not shown: {} chars of text, {} controls (display:none, invisible, off-screen, same color as background…). Use hidden=true to list it marked.",
                stats.hidden_text_chars, stats.hidden_items
            ));
        }
        if let Some(o) = overlays.iter().find(|o| o.covers >= 0.3) {
            let r = self.tabs[ti].refs.lookup(0, o.node).map(|r| format!("@e{r}")).unwrap_or_default();
            notes.push(format!("An overlay {r} covers the page: deal with it first{}.", if o.cookie { tools.hint("click", " (click ref=\"cookies\" rejects cookies)") } else { "" }));
        }
        notes.extend(self.page_notes(ti));
        if !notes.is_empty() {
            out.push('\n');
            out.push_str(&notes.join("\n"));
        }
        Ok(out)
    }

    /// The short page summary (default output of `open` and of actions
    /// that navigate): landmarks, heading outline, forms, overlays, counts.
    pub fn summary_text(&mut self, ti: usize) -> Result<String, String> {
        let (root, stats, overlays) = self.tree(ti, false);
        let mut text = self.page_overview_text(ti, &root, &overlays, true, None);
        if stats.unseen > 0 {
            let how = match self.cfg.tools.hints(&[("read", "read"), ("find", "find"), ("snapshot", "snapshot")])[..] {
                [] => String::new(),
                [one] => format!(": {one} gives them, marked"),
                [ref first @ .., last] => format!(": {} and {last} give them, marked", first.join(", ")),
            };
            text.push_str(&format!("\n{} items are not visible yet (opacity:0){how}.", stats.unseen));
        }
        Ok(text)
    }

    /// Search during navigation keeps the page header and covering-layer
    /// warnings; the regular overview is opt-in via `summary=true`.
    pub(crate) fn search_results_text(&mut self, ti: usize, root: &Ax, overlays: &[Overlay], summary: bool, results: &str) -> String {
        self.page_overview_text(ti, root, overlays, summary, Some(results))
    }

    fn page_overview_text(&mut self, ti: usize, root: &Ax, overlays: &[Overlay], summary: bool, results: Option<&str>) -> String {
        self.tabs[ti].header_given = None;
        let header = self.snapshot_line(ti);
        let tab = &mut self.tabs[ti];
        let mut lines = crate::summary::render_for(self.cfg.tools, &tab.frames[0], root, &mut tab.refs, overlays);
        if !summary {
            lines.retain(|line| line.starts_with("⚠ "));
        }
        let empty = root.children.is_empty();
        let mut body = header;
        body.push('\n');
        body.push_str(&lines.join("\n"));
        if let Some(results) = results {
            body.push('\n');
            body.push_str(results);
        }
        let mut out = fence(&body);
        let tools = self.cfg.tools;
        let mut notes = Vec::new();
        if empty {
            notes.push(no_content(tools));
        }
        if let Some(o) = overlays.iter().find(|o| o.covers >= 0.3) {
            let r = self.tabs[ti].refs.lookup(0, o.node).map(|r| format!("@e{r}")).unwrap_or_default();
            notes.push(format!("An overlay {r} covers the page: deal with it first{}.", if o.cookie { tools.hint("click", " (click ref=\"cookies\" rejects cookies)") } else { "" }));
        }
        notes.extend(self.page_notes(ti));
        if summary {
            // The tool descriptions say it too: once per session is enough.
            let advice = if self.one_line || std::mem::replace(&mut self.advised, true) { String::new() } else {
                tools.hints(&[("find", "find locates facts on it with context"), ("read", "read gives its text from the beginning, or the section of a heading ref"), ("snapshot", "snapshot shows the full tree")]).join("; ")
            };
            notes.push(format!("Summary only{}{advice}.", if advice.is_empty() { "" } else { ": " }));
        }
        if !notes.is_empty() {
            out.push('\n');
            out.push_str(&notes.join("\n"));
        }
        out
    }

    /// Captcha / login / error notes about the current page.
    fn page_notes(&mut self, ti: usize) -> Vec<String> {
        let mut notes = Vec::new();
        let tab = &mut self.tabs[ti];
        let Some(f) = tab.frames.first() else { return notes };
        let page = &f.page;
        let text = page.doc.body().map(|b| page.doc.text_content(b)).unwrap_or_default();
        let lower = text.to_lowercase();
        let wall = ["captcha", "are you a robot", "are you human", "verify you are human", "unusual traffic", "checking your browser", "just a moment", "access denied", "bot detection", "please enable javascript and cookies", "cf-challenge", "attention required", "made by a human", "confirm you are human", "complete the following challenge", "bots use"];
        let looks_wall = wall.iter().any(|w| lower.contains(w)) || page.doc.descendants(Document::ROOT).any(|n| {
            page.doc.attr(n, "class").map(|c| c.contains("g-recaptcha") || c.contains("h-captcha") || c.contains("cf-turnstile")).unwrap_or(false)
                || page.doc.attr(n, "src").map(|s| s.contains("recaptcha") || s.contains("hcaptcha") || s.contains("challenges.cloudflare")).unwrap_or(false)
        });
        if page.status >= 400 {
            let mut m = format!("HTTP status {}", page.status);
            if looks_wall {
                m.push_str(": the page looks like a captcha/bot-check wall; an automated agent cannot pass it");
            }
            notes.push(m + ".");
        } else if looks_wall && text.len() < 3000 {
            notes.push("The page looks like a captcha/bot-check wall.".into());
        }
        // Login walls.
        let pw = page.doc.descendants(Document::ROOT).find(|&n| page.doc.is_element(n, "input") && page.doc.attr(n, "type").map(|t| t.eq_ignore_ascii_case("password")).unwrap_or(false) && crate::ax::displayed(page, n));
        if let Some(pw) = pw {
            if text.len() < 2500 || page.status == 401 {
                let form = page.form_of(pw);
                let r = match form {
                    Some(f) => format!("@f{}", tab.refs.assign_form(0, f)),
                    None => format!("@e{}", tab.refs.assign(0, pw, "textbox", "password")),
                };
                notes.push(format!("Page requires login (form detected at {r}{}).", if self.cfg.tools.has("fill") { format!("; fill ref={r} to see its fields") } else { String::new() }));
            }
        }
        notes
    }

    // --------------------------------------------------------------- refs

    /// Resolve a ref of the active tab, with helpful errors.
    pub fn resolve(&mut self, ti: usize, r: &str) -> Result<(usize, NodeId), String> {
        self.load_frames(ti);
        let tab = &self.tabs[ti];
        match resolve_in(&tab.refs, r, &tab.frames) {
            Ok(x) => Ok(x),
            Err(e) => {
                // Suggest a similar element when it was re-rendered.
                if let Some(Ref::Element(n)) = Ref::parse(r) {
                    if let Some(entry) = tab.refs.get(n).cloned() {
                        if entry.generation == tab.refs.generation {
                            let (root, _, _) = self.tree(ti, false);
                            let mut best: Option<(u32, String, String, u8)> = None;
                            root.visit(&mut |a, _| {
                                if let Some(rr) = a.reference {
                                    if rr == n {
                                        return;
                                    }
                                    let score = if a.role == entry.role && a.name == entry.name {
                                        3
                                    } else if a.name == entry.name && !a.name.is_empty() {
                                        2
                                    } else if a.role == entry.role && !entry.name.is_empty() && a.name.to_lowercase().contains(&entry.name.to_lowercase()) {
                                        1
                                    } else {
                                        0
                                    };
                                    if score > 0 && best.as_ref().map(|b| score > b.3).unwrap_or(true) {
                                        best = Some((rr, a.role.clone(), a.name.clone(), score));
                                    }
                                }
                            });
                            if let Some((rr, role, name, _)) = best {
                                return Err(format!("{e} Similar candidate: @e{rr} {role} \"{}\"", esc(&name)));
                            }
                        }
                    }
                }
                Err(e)
            }
        }
    }

    // ------------------------------------------------------------ actions

    /// Run the follow-up of an action: navigation, popups, dialogs,
    /// settle, then report the diff (or the new page).
    pub fn finish_action(&mut self, ti: usize, frame: usize, before: Vec<((usize, NodeId, u16, bool), String)>, mut outcome: ScriptOutcome, request: Option<Request>, what: &str, target: Option<(usize, NodeId)>) -> Result<String, String> {
        let mut what = what.to_string();
        self.tabs[ti].refused_file = None;
        self.tabs[ti].changes.clear();
        let mut same_document_navigation = false;
        let target_document=target.and_then(|(frame,_)|self.tabs[ti].frames.document(frame));
        let mut lines = Vec::new();
        let dialogs = std::mem::take(&mut outcome.dialogs);
        let windows = std::mem::take(&mut outcome.new_windows);
        if let Some(from) = self.tabs[ti].page().map(requester) {
            self.collect_side_effects(ti, &from, &dialogs, &windows);
        }
        let mut request = request.or(outcome.navigation.take().map(|n| n.request));
        let mut settled = None;
        if request.is_none() && !self.defer_settle {
            let s = {
                let tab = &mut self.tabs[ti];
                let log = tab.netlog.clone();
                wait::settle(&self.engine, &mut tab.frames[0], Some(&log), self.cfg.settle_cap)
            };
            self.collect_events(ti, &s);
            request = s.navigation.as_ref().map(|n| n.request.clone());
            settled = Some(s);
        }
        self.drain_all_consoles(ti);
        if let Some(refusal) = self.tabs[ti].refused_file.take().filter(|_| request.is_none()) {
            return Err(format!("{what}: navigation blocked: {refusal}"));
        }
        if let Some(req) = request {
            if frame == 0 {
                let from = self.tabs[ti].frames[0].url.clone();
                let document = self.tabs[ti].frames[0].doc.weak_identity();
                let asked_by = self.tabs[ti].page().map(requester);
                let report = self.navigate_request(ti, req, true, true, false, 6, asked_by)?;
                if report.starts_with("Download #") {
                    lines.push(format!("{what}: {report}"));
                    return Ok(lines.join("\n"));
                }
                let page = &self.tabs[ti].frames[0];
                if document.is_for(&page.doc) {
                    same_document_navigation = true;
                    what.push_str(&format!(" → {report}"));
                } else {
                    let same_doc = page.url.without_fragment() == from.without_fragment();
                    // The page header below has the URL and the status. A
                    // batch cuts the results of its earlier steps to a line.
                    let to = if self.one_line { format!(" to {} (status {})", esc(&page.url.to_string()), page.status) } else { String::new() };
                    lines.push(format!("{what} → navigated{to}{}", if same_doc { " (same URL reloaded)" } else { "" }));
                    if !report.trim().is_empty() {
                        lines.push(report.trim().to_string());
                    }
                    let snap = if self.cfg.full_snapshot_on_open { self.snapshot_text(ti, 1500, None, false, false)? } else { self.summary_text(ti)? };
                    lines.push(snap);
                    if !self.defer_settle {
                        if let Some(pending) = wait::pending(self, ti) { lines.push(format!("Pending: {pending}.")); }
                    }
                    return Ok(lines.join("\n"));
                }
            } else {
                // Keep the engine's canonical child ID and parent/origin metadata.
                self.prepare(ti);
                let target=self.tabs[ti].frames.get(frame).ok_or("the target frame is gone")?;
                let viewport=target.page.viewport;
                let asked_by=requester(target.page);
                self.check_navigation(&req.url, Some(&asked_by)).map_err(|e| format!("Frame navigation blocked: {e}"))?;
                if self.fragment_request(ti, frame, &req, false) {
                    let push = self.tabs[ti].frames.get(frame).unwrap().page.url != req.url;
                    self.tabs[ti].frames.with_page(&self.engine, frame, |page| {
                        self.engine.navigate_fragment(page, req.url.clone(), push, false)
                    })?.ok_or("the frame document changed before fragment navigation")?;
                    same_document_navigation = true;
                    what.push_str(&format!(" → same-document navigation to {}", esc(&req.url.to_string())));
                    if !self.defer_settle {
                        let tab = &mut self.tabs[ti];
                        let log = tab.netlog.clone();
                        let s = wait::settle(&self.engine, &mut tab.frames[0], Some(&log), self.cfg.settle_cap);
                        self.collect_events(ti, &s);
                        settled = Some(s);
                    }
                } else {
                    match self.engine.loader.load_request(&req,viewport) {
                        Ok(loaded@Loaded::Page(_)) => {
                            let outcome=self.tabs[ti].frames.install(&self.engine,frame,loaded)?;
                            self.collect_side_effects(ti,&asked_by,&outcome.dialogs,&outcome.new_windows);
                            self.tabs[ti].refs.drop_frame(frame);
                            if !self.defer_settle {
                                let tab=&mut self.tabs[ti];let log=tab.netlog.clone();
                                let settled=wait::settle(&self.engine,&mut tab.frames[0],Some(&log),self.cfg.settle_cap);
                                self.collect_events(ti,&settled);
                            }
                            if let Some(frame)=self.tabs[ti].frames.get(frame) {
                                lines.push(format!("{what} → frame navigated to {}",esc(&frame.page.url.to_string())));
                            } else { lines.push(format!("{what} → frame was removed during navigation")); }
                        }
                        Ok(Loaded::Download(download)) => lines.push(format!("{what} → frame download {} (not saved)",esc(&download.suggested_filename()))),
                        Ok(Loaded::NoContent) => lines.push(format!("{what} → no content, the frame stays")),
                        Err(error) => lines.push(format!("{what} → frame navigation failed: {error}")),
                    }
                }
            }
        }
        self.load_frames(ti);
        if self.defer_settle {
            // The caller reports the full before-action → condition delta.
            lines.push(what.to_string());
            return Ok(lines.join("\n"));
        }
        self.drain_all_consoles(ti);
        let after = self.items(ti);
        let mut d = snapshot::diff_touched(&before, &after, &self.touched);
        let mut head = what.to_string();
        if let Some(s) = &settled {
            if let Some(p) = &s.pending {
                head.push_str(&format!(" (not settled after {:.1} s: waiting for {p})", s.elapsed.as_secs_f32()));
            }
        }
        lines.push(head);
        if let Some(pending) = wait::pending(self, ti) { lines.push(format!("Pending: {pending}.")); }
        // Only focus moved (the clicked control gained focus): judge the
        // effect like an unchanged page, then say where focus went.
        if d.is_empty() || d.focus_only {
            // Silent failure detection.
            let focus_changed = !d.is_empty();
            let mut why = vec!["no DOM change".to_string(), "no navigation".to_string()];
            if let Some((f, n)) = target.filter(|(frame,node)|self.tabs[ti].frames.get(*frame).is_some_and(|current| {
                *node<current.page.doc.nodes.len() && target_document.as_ref().is_some_and(|document|document.is_for(&current.page.doc))
            })) {
                let page = &self.tabs[ti].frames[f];
                let listens = page.doc.ancestor_or_self(n, |a| {
                    page.script.host.as_ref().map(|h| h.element_has_any_listener(a)).unwrap_or(false) || page.doc.attr(a, "onclick").is_some()
                });
                if listens.is_none() {
                    why.push("no event listeners on the target".into());
                }
            }
            let has_events = !self.tabs[ti].events.is_empty();
            // Content unchanged: did anything change on screen (CSS-only
            // effects such as a highlight or an opened menu drawn with
            // existing nodes)?
            let visual = match (self.tabs[ti].before_frame.take(), self.tabs[ti].frames.first()) {
                (Some(before), Some(f)) => {
                    let regions = rabbithole_engine::diff::changed_regions(&before, &self.engine.snapshot(&f.page));
                    // A focus ring around the target is not an effect.
                    let ring = target.filter(|t| t.0 == 0).and_then(|(_, n)| overlay::viewport_rect(&f.page, &GeoMap::build(&f.page), n));
                    regions
                        .into_iter()
                        .filter(|r| match ring {
                            Some(t) => {
                                let (x, y, w, h) = (r.x as f32, r.y as f32, r.w as f32, r.h as f32);
                                !(x >= t.x - 6.0 && y >= t.y - 6.0 && x + w <= t.right() + 6.0 && y + h <= t.bottom() + 6.0)
                            }
                            None => true,
                        })
                        .collect()
                }
                _ => Vec::new(),
            };
            if !visual.is_empty() && what.starts_with("Scrolled ") {
                // Another part of the page is in view: that is the action.
                lines.push("No content change.".into());
            } else if !visual.is_empty() {
                let r = visual.iter().max_by_key(|r| r.pixels).copied();
                let area: u64 = visual.iter().map(|r| r.w as u64 * r.h as u64).sum();
                let mut m = format!("No content change, but the page changed visually: {} region(s), {} px²", visual.len(), area);
                if let Some(r) = r {
                    m.push_str(&format!(", largest {}x{} at ({}, {}) in the viewport", r.w, r.h, r.x, r.y));
                }
                m.push_str(" (a style-only change");
                m.push_str(self.cfg.tools.hint("screenshot", "; screenshot to see it"));
                m.push_str(").");
                lines.push(m);
            } else if same_document_navigation {
                lines.push("No change in the page content.".into());
            } else if !has_events {
                lines.push(format!("⚠ The action had no visible effect{}: {}.", if focus_changed { " (the element only received focus)" } else { "" }, why.join(", ")));
            } else {
                lines.push("No change in the page content.".into());
            }
        } else if !self.brief && (d.changed + d.added + d.removed > 60 || (d.total_after > 0 && (d.added + d.removed) * 2 > d.total_after + 20)) {
            lines.push(format!("Page changed substantially ({} added, {} removed, {} changed). New snapshot:", d.added, d.removed, d.changed));
            lines.push(self.snapshot_text(ti, 1500, None, false, false)?);
        } else {
            let all = d.lines.clone();
            if self.brief { d.brief(); }
            d.cap(40);
            lines.push(fence(&d.lines.join("\n")));
            if d.lines != all && self.cfg.tools.has("snapshot") {
                lines.push("snapshot ref=\"changes\" lists every change of this action.".into());
                self.tabs[ti].changes = all.clone();
            }
            d.lines = all;
        }
        // API hints for content that just appeared.
        if self.hint_network {
            let hints = crate::netinfo::hints(&self.tabs[ti], &d.lines);
            self.hint_network = hints.is_empty() || self.uses_network || self.one_line;
            lines.extend(hints);
        }
        Ok(lines.join("\n"))
    }

    /// Click (or hover) an element like a user.
    pub fn click(&mut self, ti: usize, r: &str, hover_only: bool, force: bool) -> Result<String, String> {
        self.click_with_options(ti, r, hover_only, force, false)
    }

    /// Double clicks use two pointer cycles at the same hit-tested point.
    pub fn click_with_options(&mut self, ti: usize, r: &str, hover_only: bool, force: bool, double: bool) -> Result<String, String> {
        if double && hover_only { return Err("double and hover cannot be combined".into()); }
        if r.trim().eq_ignore_ascii_case("cookies") || r.trim().eq_ignore_ascii_case("@cookies") {
            if double { return Err("double-click needs an element ref or selector".into()); }
            return self.reject_cookies(ti);
        }
        let (frame, node) = self.resolve(ti, r)?;
        let rr = r.trim().trim_start_matches('@').to_string();
        let label = self.describe_ref(ti, frame, node);
        let before = self.items(ti);
        self.prepare(ti);
        let requested = node;
        self.touched = vec![(frame, node)];
        if !hover_only && crate::ax::states_of(&self.tabs[ti].frames[frame], requested, "", false).iter().any(|s| s == "disabled") {
            return Err(format!("@{rr} {label} is disabled."));
        }
        let geo = GeoMap::build(&self.tabs[ti].frames[frame]);
        let fallback = if force { None } else {
            let page = &self.tabs[ti].frames[frame];
            boxless_pointer_ancestor(page, &geo, requested)
        };
        let node = fallback.unwrap_or(requested);
        let fallback_note = fallback.map(|ancestor| {
            let description = self.describe_ref(ti, frame, ancestor);
            let reference = self.tabs[ti].refs.assign(frame, ancestor, "ancestor", "");
            format!("@{rr} {label} has no usable layout box; using nearest visible ancestor @e{reference} {description} for the pointer action.")
        });
        self.capture_frame(ti);
        let engine=&self.engine;
        let tab=&mut self.tabs[ti];
        let refs=&mut tab.refs;
        let before_frame=&mut tab.before_frame;
        let result=tab.frames.with_page(engine,frame,|page| -> Result<_,String> {
            // Disabled controls.
            if node != requested && !hover_only && crate::ax::states_of(page, node, "", false).iter().any(|s| s == "disabled") {
                return Err(format!("@{rr} {label} is disabled."));
            }
            // Scroll into view (main frame) and find a point that hits it:
            // first the boxes around it that scroll, then the page.
            let geo = if frame == 0 && scroll_boxes_to(engine, page, &geo, node) { GeoMap::build(page) } else { geo };
            if frame == 0 {
                if let Some(g) = geo.get(node) {
                    if !g.fixed {
                        let vh = page.viewport.height;
                        let visible = g.rect.y >= page.page_scroll.1 && g.rect.bottom() <= page.page_scroll.1 + vh;
                        if !visible {
                            let max = (page.content_height() - vh).max(0.0);
                            let y = (g.rect.y + g.rect.h / 2.0 - vh / 2.0).clamp(0.0, max);
                            engine.set_page_scroll(page, page.page_scroll.0, y);
                            let o = engine.dispatch_window_event(page, "scroll");
                            drop(o);
                        }
                    }
                }
            }
            let geo = GeoMap::build(page);
            let reach = if frame == 0 || fallback.is_some() || double { overlay::reach(page, &geo, node) } else { Reach::Ancestor(0.0, 0.0) };
            if fallback.is_some() && !matches!(&reach, Reach::Covered(_)) && !safe_ancestor_pointer_hit(page, node, &reach) {
                return Err(format!("@{rr} {label} has no usable layout box, and its nearest visible ancestor has no safe pointer point (another control or pointer-inert content would be targeted)."));
            }
            // Painted state right before the pointer action (after scrolling).
            if frame==0 { *before_frame=Some(engine.snapshot(page)); }
            let outcome;
            let mut request = None;
            let mut double_completed = false;
            let mut clicks = 0;
            let mut stopped = None;
            match reach {
                Reach::Covered(c) if !force => {
                    let cr=refs.assign(frame,c,"overlay","");
                    let name = cover_name(page, c);
                    return Err(format!("@{rr} {label} is not clickable: covered by @e{cr} ({name}). Close or dismiss it first{}, or pass force=true.", if overlay::is_cookie_text(&page.doc.text_content(c)) { " (click ref=\"cookies\" rejects cookies)" } else { "" }));
                }
                Reach::Invisible if !force => {
                    return Err(format!("@{rr} {label} is not visible (no box, zero size or hidden). Try hovering its container first (click … hover=true), or pass force=true to dispatch the event anyway."));
                }
                Reach::Point(x, y) if !hover_only => {
                    if double {
                        let result = crate::actions::double_click_at(engine, page, node, x, y);
                        request = result.request;
                        double_completed = result.completed;
                        clicks = result.clicks;
                        stopped = result.stopped;
                        outcome = result.outcome;
                    } else {
                        let up = engine.click_at(page, x, y, Modifiers::default());
                        let mut o = up.outcome;
                        request = crate::actions::click_request(engine, page, up.action, &mut o);
                        outcome = o;
                    }
                }
                Reach::Point(x, y) | Reach::Ancestor(x, y) if hover_only => {
                    outcome = engine.pointer_move(page, x, y, Modifiers::default());
                }
                _ if hover_only => {
                    let o = engine.dispatch_event(page, node, "mouseover", rabbithole_engine::scripting::mouse_init(0.0, 0.0, 0, false, false, false, false));
                    outcome = o;
                }
                _ => {
                    if double { return Err("double-click needs a visible pointer point; reveal the element first".into()); }
                    let (action, o) = engine.click_element(page, node, None, Modifiers::default());
                    let mut o = o;
                    request = crate::actions::click_request(engine, page, action, &mut o);
                    outcome = o;
                }
            }
            Ok((outcome,request,double_completed,stopped,clicks))
        })?;
        let (outcome,request,double_completed,stopped,clicks)=result?;
        let verb=if hover_only { "Hovered" } else if double_completed { "Double-clicked" } else if double { "Double-click stopped" } else { "Clicked" };
        let note = stopped.map(|why| format!(" (double-click stopped: {why})")).unwrap_or_default();
        let result = self.finish_action(ti, frame, before, outcome, request, &format!("{verb} @{rr} {label}{note}"), Some((frame, node)))?;
        let result = match fallback_note {
            Some(note) => format!("{note}\n{result}"),
            None => result,
        };
        if double && !double_completed {
            let progress = match clicks {
                0 => "no clicks completed",
                1 => "only one click completed",
                _ => "two clicks completed, but dblclick was not dispatched",
            };
            return Err(format!("Double-click incomplete: {progress}.\n{result}"));
        }
        Ok(result)
    }

    /// The cookie-banner shortcut: always chooses REJECT.
    fn reject_cookies(&mut self, ti: usize) -> Result<String, String> {
        let (root, _, overlays) = self.tree(ti, false);
        // The shared consent detector (vendor CMPs, raised boxes, frames)
        // first, then the overlay found by hit testing.
        let detected = rabbithole_engine::consent::detect(&self.tabs[ti].frames[0]).filter(|d| d.frames.is_empty()).map(|d| d.root);
        let banner = detected.or_else(|| overlays.iter().find(|o| o.cookie).map(|o| o.node));
        // Candidate buttons: inside the banner if found, else any control
        // in a cookie-ish container. Names are matched by the shared
        // multilingual matcher; only "reject" buttons qualify.
        let is_reject = |name: &str| rabbithole_engine::consent::classify_button(name) == Some(rabbithole_engine::consent::ButtonKind::Reject);
        let page = &self.tabs[ti].frames[0];
        let doc = &page.doc;
        let mut found: Option<(u32, String)> = None;
        root.visit(&mut |a, _| {
            if found.is_some() || a.kind != Kind::Control || a.frame != 0 || !matches!(a.role.as_str(), "button" | "link" | "clickable") {
                return;
            }
            let inside = match banner {
                Some(b) => b == a.node || doc.is_ancestor(b, a.node),
                None => doc.ancestor_or_self(a.node, |x| overlay::is_cookie_text(&format!("{} {}", doc.attr(x, "id").unwrap_or(""), doc.attr(x, "class").unwrap_or("")))).is_some(),
            };
            if inside && is_reject(&a.name) {
                if let Some(r) = a.reference {
                    found = Some((r, a.name.clone()));
                }
            }
        });
        // Cookie banners inside iframes (consent frameworks).
        if found.is_none() {
            root.visit(&mut |a, _| {
                if found.is_some() || a.kind != Kind::Control || a.frame == 0 {
                    return;
                }
                if is_reject(&a.name) {
                    if let Some(r) = a.reference {
                        found = Some((r, a.name.clone()));
                    }
                }
            });
        }
        match found {
            Some((r, _)) => self.click(ti, &format!("@e{r}"), false, false),
            None => match banner {
                Some(b) => {
                    let r = self.tabs[ti].refs.assign(0, b, "dialog", "");
                    Err(format!("Cookie banner @e{r} has no reject/decline option; choose manually (this shortcut never accepts)."))
                }
                None => Err("No cookie banner found on this page.".into()),
            },
        }
    }

    pub fn describe_ref(&mut self, ti: usize, frame: usize, node: NodeId) -> String {
        let page = &self.tabs[ti].frames[frame];
        let role = self.tabs[ti].refs.lookup(frame, node).and_then(|r| self.tabs[ti].refs.get(r)).map(|e| (e.role.clone(), e.name.clone()));
        match role {
            Some((role, name)) if !name.is_empty() => format!("{role} \"{}\"", esc(&clip_text(&name, 60))),
            Some((role, _)) => role,
            None => format!("<{}>", page.doc.tag(node).unwrap_or("?")),
        }
    }

    /// Record a mutating call.
    pub fn log_action(&mut self, tool: &str, args: &Value) {
        let url = self.active.and_then(|ti| self.tabs[ti].page().map(|p| p.url.to_string())).unwrap_or_default();
        self.action_log.push((tool.to_string(), args.clone(), url));
    }

    /// Flush pending events of a tab as lines.
    pub fn take_events(&mut self, ti: usize) -> Vec<String> {
        std::mem::take(&mut self.tabs[ti].events)
    }

    /// Load system fonts once (screenshots).
    pub fn ensure_fonts(&mut self) {
        if !self.fonts_loaded {
            self.engine.fonts.load_system_fonts();
            self.fonts_loaded = true;
        }
    }

    /// Save a session (cookies, localStorage, open tabs) to a directory.
    pub fn save_session(&mut self, dir: &Path) -> Result<String, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let ci = self.active.map(|t| self.tabs[t].ctx).unwrap_or(0);
        self.activate_ctx(ci);
        self.contexts[ci].storage.lock().map_err(|_| "localStorage poisoned")?
            .write_snapshot(&dir.join("localstorage.txt")).map_err(|e| e.to_string())?;
        let jar = self.contexts[ci].cookies.lock().map_err(|_| "cookie jar poisoned")?.to_netscape_with_session();
        std::fs::write(dir.join("cookies.txt"), jar).map_err(|e| e.to_string())?;
        let urls: Vec<String> = self.tabs.iter().filter(|t| t.ctx == ci).filter_map(|t| t.page().map(|p| p.url.to_string())).collect();
        std::fs::write(dir.join("tabs.txt"), urls.join("\n")).map_err(|e| e.to_string())?;
        Ok(format!("Session of context \"{}\" saved to {} ({} cookies, {} tabs).", self.contexts[ci].name, dir.display(), self.contexts[ci].cookies.lock().map(|j| j.len()).unwrap_or(0), urls.len()))
    }

    /// Restore a saved session into a (new or named) context.
    pub fn load_session(&mut self, dir: &Path, ctx_name: &str) -> Result<(usize, Vec<String>), String> {
        let jar = CookieJar::load(&dir.join("cookies.txt")).map_err(|e| format!("cannot read {}: {e}", dir.join("cookies.txt").display()))?;
        let ci = self.context_index(ctx_name);
        self.contexts[ci].storage.lock().map_err(|_| "localStorage poisoned")?
            .restore_snapshot(&dir.join("localstorage.txt")).map_err(|e| e.to_string())?;
        *self.contexts[ci].cookies.lock().map_err(|_| "cookie jar poisoned")? = jar;
        let urls = std::fs::read_to_string(dir.join("tabs.txt")).unwrap_or_default().lines().map(|s| s.to_string()).filter(|s| !s.is_empty()).collect();
        Ok((ci, urls))
    }

    pub fn back_forward(&mut self, ti: usize, delta: i32) -> Result<String, String> {
        let tab = &self.tabs[ti];
        let pos = tab.hist_pos as i32 + delta;
        if pos < 0 || pos as usize >= tab.history.len() {
            return Err(if delta < 0 { "No previous page in history.".into() } else { "No next page in history.".into() });
        }
        let entry = tab.history[pos as usize].clone();
        let same_document = tab.page().is_some_and(|page| entry.document.is_for(&page.doc));
        self.tabs[ti].hist_pos = pos as usize;
        self.navigate_request(ti, entry.request, false, same_document, same_document, 6, None)
    }

    pub fn reload(&mut self, ti: usize) -> Result<String, String> {
        let tab = &self.tabs[ti];
        let req = tab.history.get(tab.hist_pos).map(|entry| entry.request.clone()).or_else(|| tab.page().map(|p| Request::get(p.url.clone()).from_client(Initiator::Browser))).ok_or("nothing to reload")?;
        self.navigate_request(ti, req, false, false, false, 6, None)
    }

    /// Download offered earlier, saved explicitly.
    pub fn save_download(&mut self, id: u32, path: &Path) -> Result<String, String> {
        let d = self.downloads.iter().find(|d| d.id == id).cloned().ok_or_else(|| format!("no download #{id}"))?;
        let resp = self.engine.loader.fetcher.download(&d.request, path, |_, _| true).map_err(|e| e.to_string())?;
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        Ok(format!("Saved download #{id} \"{}\" ({}, {}) to {}", esc(&d.name), human_size(size), resp.content_type, path.display()))
    }

    /// Approximate resident memory (Linux), for reports.
    pub fn rss_kb() -> Option<u64> {
        let s = std::fs::read_to_string("/proc/self/statm").ok()?;
        let pages: u64 = s.split_whitespace().nth(1)?.parse().ok()?;
        Some(pages * 4)
    }
}

/// Only missing/zero geometry may borrow an ancestor's pointer area. Hidden
/// controls and clipped boxes keep the ordinary invisible/covered failure.
/// Scroll the boxes around an element that is out of them (an option of a
/// long list) so that it shows. Is anything moved?
fn scroll_boxes_to(engine: &Engine, page: &mut Page, geo: &GeoMap, node: NodeId) -> bool {
    if !geo.get(node).is_some_and(|g| g.raw.h > 0.0 && g.rect.h < g.raw.h.min(1.0)) { return false; }
    let scrolls = |a: &NodeId| page.styles.get(*a).is_some_and(|s| matches!(s.overflow_y, Overflow::Auto | Overflow::Scroll));
    let around: Vec<NodeId> = std::iter::successors(page.doc.box_parent(node), |&a| page.doc.box_parent(a)).filter(scrolls).collect();
    let mut moved = false;
    for scroller in around {
        let now = GeoMap::build(page);
        let (Some(target), Some(view)) = (now.get(node).map(|g| g.raw), now.get(scroller).map(|g| g.raw)) else { continue };
        if target.y >= view.y && target.bottom() <= view.bottom() { continue; }
        let Some(((x, y), _)) = engine.element_scroll(page, scroller) else { continue };
        let to = y + (target.y + target.h / 2.0) - (view.y + view.h / 2.0);
        moved |= engine.set_element_scroll(page, scroller, x, to.max(0.0));
    }
    moved
}

fn boxless_pointer_ancestor(page: &Page, geo: &GeoMap, node: NodeId) -> Option<NodeId> {
    let doc = &page.doc;
    if matches!(doc.tag(node), Some("input" | "button" | "select" | "textarea" | "option" | "optgroup")) {
        return None;
    }
    if let Some(g) = geo.get(node) {
        if !g.raw.w.is_finite() || !g.raw.h.is_finite() || (g.raw.w > 0.0 && g.raw.h > 0.0) {
            return None;
        }
    }
    let mut current = Some(node);
    while let Some(n) = current {
        if n == Document::ROOT { break; }
        let style = page.styles.get(n)?;
        if style.display == Display::None || style.visibility != Visibility::Visible || style.opacity <= 0.0 || doc.attr(n, "inert").is_some() {
            return None;
        }
        current = doc.parent(n);
    }
    let mut current = doc.parent(node);
    while let Some(n) = current {
        if n == Document::ROOT { break; }
        if let Some(g) = geo.get(n) {
            if g.raw.w > 0.0 && g.raw.h > 0.0 {
                // Do not escape an overflow clip by climbing beyond it.
                return (g.rect.w >= 1.0 && g.rect.h >= 1.0).then_some(n);
            }
        }
        current = doc.parent(n);
    }
    None
}

/// A parent-sized point must not silently click/hover a different control in
/// that parent. Require a real hit; never synthesize an event through a
/// pointer-events:none ancestor just because it has a layout rectangle.
fn safe_ancestor_pointer_hit(page: &Page, ancestor: NodeId, reach: &Reach) -> bool {
    let Reach::Point(x, y) = reach else { return false };
    let doc = &page.doc;
    let mut current = page.node_at_viewport(*x, *y);
    while let Some(n) = current {
        if n == ancestor { return true; }
        let control = matches!(doc.tag(n), Some("a" | "button" | "input" | "select" | "textarea" | "option" | "summary"));
        let custom = doc.attr(n, "tabindex").is_some()
            || doc.attr(n, "contenteditable").is_some_and(|value| !value.eq_ignore_ascii_case("false"))
            || doc.attr(n, "role").is_some_and(|role| role.split_whitespace().any(|r| matches!(r, "button" | "link" | "checkbox" | "radio" | "textbox" | "menuitem" | "option" | "switch" | "tab")));
        let listens = doc.attr(n, "onclick").is_some()
            || page.script.host.as_ref().is_some_and(|host| host.element_has_any_listener(n));
        if control || custom || listens { return false; }
        current = doc.parent(n);
    }
    false
}

/// Name of a covering element for messages.
fn cover_name(page: &Page, c: NodeId) -> String {
    let doc = &page.doc;
    let role = match doc.attr(c, "role") {
        Some(r) => r.to_string(),
        None if doc.is_element(c, "dialog") => "dialog".into(),
        None => doc.tag(c).unwrap_or("element").to_string(),
    };
    let name = ax::accessible_name(page, c, "dialog");
    let name = if name.is_empty() {
        doc.descendants(c)
            .find(|&d| matches!(doc.tag(d), Some("h1" | "h2" | "h3" | "h4" | "p" | "strong")))
            .map(|d| ax::content_text(page, d))
            .unwrap_or_else(|| ax::content_text(page, c))
    } else {
        name
    };
    format!("{role} '{}'", esc(&clip_text(&name, 60)))
}

/// Resolve a ref string against a tab's refs and frames.
fn resolve_in(refs: &RefMap, r: &str, frames: &crate::frame_set::FrameSet) -> Result<(usize, NodeId), String> {
    let parsed = Ref::parse(r).ok_or_else(|| format!("\"{r}\" is not a ref (expected @e12 or @f1)."))?;
    let (frame, node, generation, desc) = match parsed {
        Ref::Element(n) => {
            let e = refs.get(n).ok_or_else(|| format!("@e{n} is unknown: take a snapshot to get current refs."))?;
            (e.frame, e.node, e.generation, format!("{} \"{}\"", e.role, esc(&clip_text(&e.name, 50))))
        }
        Ref::Form(n) => {
            let (f, node, g) = refs.get_form(n).ok_or_else(|| format!("@f{n} is unknown: list forms with fill (no values)."))?;
            (f, node, g, "form".to_string())
        }
    };
    if generation != refs.generation {
        return Err(format!("{parsed} ({desc}) belongs to a previous page; the tab has navigated since. Take a new snapshot."));
    }
    let Some(f) = frames.get(frame) else { return Err(format!("{parsed} belongs to a frame that is gone.")) };
    if !f.page.doc.is_connected(node) {
        return Err(format!("{parsed} ({desc}) no longer exists (page re-rendered)."));
    }
    Ok((frame, node))
}

/// Note on a page without content.
fn no_content(tools: ToolSet) -> String {
    let others = tools.hints(&[("read", "read"), ("network", "network")]).join(" or ");
    let mut how = tools.hints(&[("debug", "debug console=true shows errors")]).join("");
    if !others.is_empty() {
        how.push_str(&format!("{}{others} may still help", if how.is_empty() { "" } else { "; " }));
    }
    let how = if how.is_empty() { how } else { format!(" ({how})") };
    format!("The page shows no content: it may be rendered by scripts that failed or still load{how}.")
}

/// Find the Ax node for (frame, node).
pub fn find_ax(a: &Ax, frame: usize, node: NodeId) -> Option<&Ax> {
    if a.frame == frame && a.node == node && a.kind != Kind::Break {
        return Some(a);
    }
    a.children.iter().find_map(|c| find_ax(c, frame, node))
}

pub fn human_size(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / 1048576.0)
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;

    #[test]
    fn ephemeral_contexts_have_no_profile_directory() {
        let mut agent = Agent::new(Config::default());
        let index = agent.context_index("temporary");
        assert_ne!(index, 0);
        assert!(agent.contexts[0].dir.is_none());
        assert!(agent.contexts[index].dir.is_none());
        assert_eq!(agent.context_index("temporary"), index);
    }
}

#[cfg(test)]
mod explicit_wait_scope_tests {
    use super::*;

    #[test]
    fn deferred_wait_mode_restores_after_nested_scope_and_unwind() {
        let mut agent = Agent::new(Config::default());
        assert!(!agent.defer_settle);
        agent.without_auto_settle(|agent| {
            assert!(agent.defer_settle);
            agent.without_auto_settle(|agent| assert!(agent.defer_settle));
            assert!(agent.defer_settle);
        });
        assert!(!agent.defer_settle);
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            agent.without_auto_settle(|_| panic!("test action unwound"));
        }));
        assert!(panic.is_err());
        assert!(!agent.defer_settle);
    }
}
