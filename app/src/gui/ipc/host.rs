//! The browser side of out-of-process renderers: starts
//! a renderer process for a tab, forwards the UI's messages to it, hands its
//! messages to the tab's sink, answers its calls and turns its death into a
//! crash report. See docs/multiprocess.md.
//!
//! Process model (`RH_PROCESS_MODEL`): `site` (the default) puts the tabs of
//! one site key (`ContentConfig::site`, see `sites`) in one renderer process,
//! up to `RH_RENDERER_LIMIT` web processes plus a dedicated internal renderer.
//! A full pool refuses new sites. `per-tab` starts one process per tab.
//! Android has a fixed set of isolated services: four site processes per
//! pool, internal pages included, and never widens a grant at capacity.
//! A process stays while any of its tabs lives. Closing one tab of a process
//! that hosts others only ends that tab: the renderer keeps running, and the
//! script of a hung tab is stopped after `CLOSE_GRACE`, like in thread mode (a
//! thread hung in anything else runs on until the process ends).
//!
//! Per process: a writer thread (an mpsc queue into the channel), a reader
//! thread (decodes everything the renderer sends, which is hostile input:
//! unknown tags, bad sizes and unknown (tab, epoch) pairs are dropped), and
//! per tab a forwarding thread that drains the tab's `Inbox` (the registry's
//! `attach(tx)` keeps working unchanged). On Windows a monitor owns the
//! child and its temporary profile. Only final browser shutdown waits for
//! these monitors, with a single deadline for all of them.
//!
//! The renderer has no network, cookies, files or storage of its own: its
//! requests (`NetStart`), WebSockets, `file:` reads, `document.cookie` and
//! storage calls run here, against the App's loader fetcher (cookie jar, disk
//! cache, blocker) and storage objects, after `policy` checked them against the
//! site keys of the process. Each request runs on a thread of its own (never
//! on the reader thread) and streams its body back under a flow-control
//! window; at most [`MAX_STREAMS`] run at once per process.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::path::PathBuf;
#[cfg(all(unix, not(target_os = "android")))]
use std::process::Child;
#[cfg(any(windows, target_os = "android"))]
use super::child::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use rabbithole_engine::net::local_network::Restrictions as NetworkRestrictions;
use rabbithole_engine::net::{AbortHandle, CancelToken, Initiator, CookieBroker, FetchError, Fetcher, LocalCookieBroker, LocalNetworkBroker, NetworkBroker, RedirectCheck, Request, Url};
use rabbithole_engine::script::WindowHost;
use rabbithole_engine::{FileStorageBroker, IdbChange, Loader, LocalStorage, StorageBroker};

#[cfg(not(target_os = "android"))]
use super::child::{describe_exit, renderer_command, spawn_with_channel};
use super::codec::{video_size_ok, VideoInfo, MAX_VIDEO_BYTES};
#[cfg(any(target_os = "linux", target_os = "android", windows))]
use super::codec::decode_frame_with;
#[cfg(target_os = "macos")]
use super::codec::decode_chunked_frame as decode_frame_with;
#[cfg(target_os = "macos")]
use super::pixel_chunks::{ChunkBudget, ChunkGrant};
use super::media::{open_audio, AudioStream, VideoStreams};
use super::policy::{self, Scope};
use super::sites;
use super::fonts;
use crate::gui::perfstat::{MemKind, Reading};
use super::protocol::{NetHeadData, RpcCall, RpcReply, ToBrowser, ToRenderer, WsInfo, BUFFER_FRAME, BUFFER_VIDEO, KIND_TO_BROWSER, KIND_TO_RENDERER, NET_CHUNK, NET_WINDOW};
#[cfg(any(target_os = "linux", target_os = "android", windows, test))]
use super::shm::SharedBuffer;
use super::transport::{Channel, Message};
use super::wire::{from_bytes, to_bytes, Decode, Reader, WireError};
use crate::gui::browsing_context::WindowBinding;
use crate::gui::content::{now_ms, ContentConfig, ContentSettings, Frame, FromContent, Inbox, PageState, PixelData, Pixels, Sink, ToContent, VideoLayer};
use crate::gui::loader::{self, DownloadPrefs};

mod nav;
pub(crate) mod early;
pub(crate) mod ahead;
mod document;
mod admission;
mod frame_gate;
mod local_file;
mod response;
mod session_storage;
use admission::{Choice, Slot};

// On Windows the session driver cannot tee the renderers' stderr. Count
// decisions here, without keeping any request data or opening extra handles.
#[cfg(windows)]
static REFUSAL_LOG_LINES: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static REJECTED_MESSAGES: AtomicUsize = AtomicUsize::new(0);

/// One ui-session invocation runs in its own browser process.
#[cfg(windows)]
pub(crate) fn session_diagnostics() -> (usize, usize) {
    (REFUSAL_LOG_LINES.load(Ordering::Relaxed), REJECTED_MESSAGES.load(Ordering::Relaxed))
}

/// After this long a renderer that has not exited is killed.
const EXIT_GRACE: Duration = Duration::from_secs(2);
const MAX_MAPPED: usize = super::protocol::MAX_FRAME_GRANTS;
/// Largest valid frame buffer request (256 MiB: 8192 x 8192 pixels).
const MAX_FRAME_BUFFER: usize = 256 << 20;
/// Frame buffers granted to one renderer process, all tabs together; more is
/// refused (the renderer sends the frame inline).
const MAX_FRAME_PROCESS_BYTES: usize = if cfg!(target_os = "android") { 96 << 20 } else { 768 << 20 };
/// Buffer ids are unique across the whole browser, so an id the renderer was
/// not given never names a buffer of another tab by accident.
static NEXT_BUFFER_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

fn next_buffer_id() -> u32 {
    loop {
        let id = NEXT_BUFFER_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}
/// Requests, WebSockets and file reads running at once for one renderer.
const MAX_STREAMS: usize = 128;
/// How long the browser waits for the renderer to answer a redirect check
/// (no answer: the redirect is blocked).
const REDIRECT_TIMEOUT: Duration = Duration::from_secs(10);
/// WebSocket bytes from a renderer waiting to be written to the server.
const MAX_WS_QUEUE: usize = 8 * 1024 * 1024;
/// How long `localStorage` writes wait before they are saved to the profile.
const STORAGE_FLUSH_DELAY: Duration = Duration::from_millis(500);

// ------------------------------------------------------------ configuration

struct HostConfig {
    /// Unused since renderers read no profile file; kept for the call sites.
    #[allow(dead_code)]
    profile_dir: Option<PathBuf>,
    /// Where the filter lists live: the newer copies go to renderers in `Hello`.
    lists_dir: Option<PathBuf>,
    private: bool,
}

static CONFIG: OnceLock<HostConfig> = OnceLock::new();

/// What renderers need from this browser's profile (the first call wins).
pub fn configure(profile_dir: Option<PathBuf>, lists_dir: Option<PathBuf>, private: bool) {
    let _ = CONFIG.set(HostConfig { profile_dir, lists_dir, private });
    #[cfg(target_os = "android")]
    super::avc::start_probe();
}

#[cfg(test)]
rabbithole_tls::thread_local! {
    static FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// While alive, `ContentHandle::spawn` on this thread uses renderer processes
/// (tests; the environment variable is read once per process, so tests must
/// not rely on it).
#[cfg(test)]
pub struct Multiprocess;

#[cfg(test)]
impl Multiprocess {
    pub fn on() -> Multiprocess {
        FORCED.with(|f| f.set(Some(true)));
        Multiprocess
    }
}

#[cfg(test)]
impl Drop for Multiprocess {
    fn drop(&mut self) {
        FORCED.with(|f| f.set(None));
    }
}

// Only the x64 MSVC distribution has the tested Windows loader configuration.
const DEFAULT_MULTIPROCESS: bool = cfg!(any(
    target_os = "linux",
    target_os = "macos",
    all(windows, target_arch = "x86_64", target_env = "msvc")
));

/// A missing or invalid override preserves the platform's default.
fn parse_enabled(value: Option<&str>) -> Result<bool, ()> {
    match value.map(str::trim) {
        None | Some("") => Ok(DEFAULT_MULTIPROCESS),
        Some("1") => Ok(true),
        Some("0") => Ok(false),
        Some(_) => Err(()),
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_renderer_default_and_explicit_overrides() {
    let default = cfg!(all(target_arch = "x86_64", target_env = "msvc"));
    assert_eq!(parse_enabled(None), Ok(default));
    assert_eq!(parse_enabled(Some("")), Ok(default));
    assert_eq!(parse_enabled(Some("0")), Ok(false));
    assert_eq!(parse_enabled(Some("1")), Ok(true));
    assert_eq!(parse_enabled(Some("yes")), Err(()));
}

/// Supported desktop builds default to processes unless the user selects thread mode.
/// Unit tests opt into processes on the calling thread with a guard.
pub fn enabled() -> bool {
    #[cfg(test)]
    return FORCED.with(|f| f.get()).unwrap_or(false);
    #[cfg(all(not(test), target_os = "android"))]
    return crate::lab::isolated();
    #[cfg(all(not(test), not(target_os = "android")))]
    {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            parse_enabled(std::env::var("RH_MULTIPROCESS").ok().as_deref()).unwrap_or_else(|()| {
                eprintln!("rabbithole: invalid RH_MULTIPROCESS value (expected 0 or 1), using the platform default");
                DEFAULT_MULTIPROCESS
            })
        })
    }
}

/// Describe the renderer mode selected for this launch.
pub(super) fn mode_description() -> String {
    if !enabled() {
        return "Off (tabs run on threads in the browser process)".into();
    }
    let model = match process_model() {
        ProcessModel::Site => "grouped by site",
        ProcessModel::PerTab => "one per tab",
    };
    if cfg!(target_os = "android") {
        format!("On (isolated Android services, {model})")
    } else {
        format!("On ({model})")
    }
}

/// How tabs map to renderer processes (`RH_PROCESS_MODEL`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessModel {
    /// Tabs of one site key share a process (the default).
    Site,
    /// One process per tab.
    PerTab,
}

/// `per-tab` selects one process per tab; anything else, or unset, is `site`.
fn parse_model(value: Option<&str>) -> ProcessModel {
    match value.map(str::trim) {
        Some("per-tab") => ProcessModel::PerTab,
        _ => ProcessModel::Site,
    }
}

/// Renderer processes at most (`RH_RENDERER_LIMIT`, at least 1).
fn parse_limit(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse::<usize>().ok()).filter(|n| *n >= 1).unwrap_or(DEFAULT_LIMIT)
}

/// Android has twelve service slots: these for pages, as many for embedded
/// documents, `SPARE`, and two for navigation swaps and shutdown.
const DEFAULT_LIMIT: usize = if cfg!(target_os = "android") { 4 } else { 12 };

/// Processes for pages over the limit, lent one by one while no tab can give
/// its place up (see `sites::lend_place`).
const SPARE: usize = 2;

/// The process model, read once from `RH_PROCESS_MODEL`.
pub fn process_model() -> ProcessModel {
    // The per-tab desktop debug override also disables the broker's
    // site restrictions. Android always enforces the site model.
    if cfg!(target_os = "android") { return ProcessModel::Site; }
    static MODEL: OnceLock<ProcessModel> = OnceLock::new();
    *MODEL.get_or_init(|| parse_model(std::env::var("RH_PROCESS_MODEL").ok().as_deref()))
}

/// Both process models enforce site boundaries. Per-tab disables reuse.
pub fn site_mode() -> bool {
    enabled()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------------------ process

/// A mapped frame buffer: the pixels of frames built on it, returned to the
/// renderer when the last of them is dropped.
#[cfg(target_os = "linux")]
struct Lease {
    buf: Arc<SharedBuffer>,
    release: Box<dyn Fn() + Send + Sync>,
}

#[cfg(target_os = "linux")]
impl crate::gui::content::PixelSource for Lease {
    fn pixels(&self) -> &[u32] {
        self.buf.as_slice_u32()
    }
}

#[cfg(target_os = "linux")]
impl Drop for Lease {
    fn drop(&mut self) {
        (self.release)();
    }
}

/// The pixels of what lies under the tab's frames of other processes, by
/// stamp: those its last frame named, and those that came since.
#[derive(Default)]
struct UnderStore {
    pieces: HashMap<u64, rabbithole_engine::MattePixels>,
    bytes: usize,
}

impl UnderStore {
    /// A renderer that keeps to the limits has two frames' worth here at most:
    /// what goes past that is not kept.
    fn put(&mut self, stamp: u64, pixels: rabbithole_engine::MattePixels) {
        let more = pixels.wire_bytes();
        if self.bytes + more > 2 * rabbithole_engine::MAX_UNDER_BYTES || self.pieces.len() >= 2 * rabbithole_engine::MAX_UNDER_PIECES { return; }
        self.bytes += more;
        if let Some(old) = self.pieces.insert(stamp, pixels) { self.bytes -= old.wire_bytes(); }
    }

    /// Give the pieces a frame names their pixels and forget the others. One
    /// that is not here, or of another size, is left out.
    fn fill(&mut self, unders: &mut Arc<Vec<rabbithole_engine::RemoteUnder>>) {
        if unders.is_empty() && self.pieces.is_empty() { return; }
        let mut named = HashMap::new();
        for under in Arc::make_mut(unders) {
            under.pieces.retain_mut(|piece| {
                let Some(pixels) = self.pieces.get(&piece.stamp).filter(|p| p.len() == piece.width as usize * piece.height as usize) else { return false };
                piece.pixels = pixels.clone();
                named.insert(piece.stamp, pixels.clone());
                true
            });
        }
        self.bytes = named.values().map(|p| p.wire_bytes()).sum();
        self.pieces = named;
    }
}

/// Most preconnects of one tab in [`PRECONNECT_WINDOW`]: its renderer's own
/// limit per document is not to be trusted.
const MAX_PRECONNECTS: u32 = 24;
const PRECONNECT_WINDOW: Duration = Duration::from_secs(10);

#[derive(Default)]
struct PreconnectRate {
    since: Option<Instant>,
    count: u32,
}

impl PreconnectRate {
    fn allow(&mut self, now: Instant) -> bool {
        if self.since.is_none_or(|since| now.duration_since(since) >= PRECONNECT_WINDOW) {
            *self = PreconnectRate { since: Some(now), count: 0 };
        }
        self.count = self.count.saturating_add(1);
        self.count <= MAX_PRECONNECTS
    }
}

/// A preconnect takes a slot only while half of them are free: it is a hint,
/// and requests need theirs.
const PRECONNECT_SLOTS: usize = MAX_STREAMS / 2;

/// A slot of the process, given back when dropped.
struct HeldSlot(Arc<Process>);

impl Drop for HeldSlot {
    fn drop(&mut self) {
        self.0.release_slot();
    }
}

struct TabEntry {
    preconnects: Mutex<PreconnectRate>,
    embedded: Option<frame_gate::EmbeddedTab>,
    sink: Sink,
    binding: Option<WindowBinding>,
    host: Option<Arc<dyn WindowHost>>,
    loader: Mutex<Loader>,
    /// The tab's `sessionStorage`, which the UI holds beyond this process.
    session_storage: Arc<Mutex<LocalStorage>>,
    next_download_id: Arc<AtomicU64>,
    settings: Mutex<ContentSettings>,
    busy: Arc<AtomicU64>,
    unders: Mutex<UnderStore>,
    /// Frame buffers the browser created for this tab (read-only mappings),
    /// by id, until the renderer frees them.
    #[cfg(any(target_os = "linux", target_os = "android", windows))]
    buffers: Mutex<Vec<(u32, Arc<SharedBuffer>)>>,
    /// Tile buffers granted to the tab and the tiles its last tile frame listed.
        tiles: Mutex<super::tile_pool::TileMirror>,
    #[cfg(target_os = "macos")]
    buffers: Mutex<Vec<(u32, ChunkGrant<u32>)>>,
    /// macOS: the credits the tab's tile pixels arrive in (one per tile frame).
    #[cfg(target_os = "macos")]
    tile_credits: Mutex<Vec<(u32, ChunkGrant<u32>)>>,
    /// The video streams the renderer sends pictures for.
    videos: VideoStreams,
    /// A `Crashed` message was already delivered for this tab.
    crashed: AtomicBool,
    /// What the browser last asked the tab to load (see `nav`).
    nav: Mutex<nav::NavState>,
    /// What the tab was asked to show and shows (see `document`).
    document: Mutex<document::DocumentState>,
    /// The tab's top-level URL as the UI last asked to load it. The browser's
    /// own knowledge (never the renderer's claim): the tracker exception
    /// follows this page's site, as in thread mode.
    top: Mutex<Option<Url>>,
    /// Requests the blocker refused for this tab; the tab's brokered fetchers
    /// count into it.
    blocked: Arc<AtomicU64>,
    /// `blocked` at the tab's last top-level navigation.
    blocked_base: AtomicU64,
    /// The last `PageState` handed to the UI (with the browser's count).
    last_state: Mutex<PageState>,
    /// The `Permissions-Policy` of this top-level tab's documents, from the
    /// responses the browser delivered.
    policy: Mutex<frame_gate::DocumentPolicy>,
}

impl TabEntry {
    /// A top-level load starts: blocking follows its site, the count starts again.
    fn begin_navigation(&self, url: &Url) {
        let top = self.embedded.as_ref().and_then(|e| e.top()).unwrap_or_else(|| url.clone());
        *lock(&self.top) = Some(top);
        self.blocked_base.store(self.blocked.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    fn blocked_here(&self) -> u64 {
        self.blocked.load(Ordering::Relaxed).saturating_sub(self.blocked_base.load(Ordering::Relaxed))
    }

    /// Tell the UI the tab's blocked count changed (the renderer cannot: it
    /// does not see the blocker).
    fn report_blocked(&self, tab: u64, epoch: u64) {
        let state = {
            let mut last = lock(&self.last_state);
            let blocked = self.blocked_here();
            if last.blocked == blocked {
                return;
            }
            last.blocked = blocked;
            *last
        };
        (self.sink)(tab, epoch, FromContent::State(state));
    }
}

/// Only a browser-issued initial navigation can select a local object.
/// Keep the I/O on the file thread. Neither later messages nor a failed
/// open can change the selection for the lifetime of this process.
#[derive(Default)]
struct LocalSelection {
    target: OnceLock<Url>,
    grant: OnceLock<Option<local_file::Grant>>,
}

impl LocalSelection {
    fn select(&self, url: &Url) {
        if local_file::allowed_url(url) {
            let _ = self.target.set(url.clone());
        }
    }

    fn allows(&self, url: &Url) -> bool {
        self.grant.get().and_then(Option::as_ref).is_some_and(|grant| grant.allows(url))
    }

    fn read(&self, url: &Url) -> Result<rabbithole_engine::net::Response, FetchError> {
        let denied = || FetchError::Other("refused by the browser: no matching file selection".into());
        let target = self.target.get().ok_or_else(denied)?;
        self.grant.get_or_init(|| local_file::Grant::open(target).ok())
            .as_ref().ok_or_else(denied)?.read(url, policy::MAX_FILE)
    }
}

/// Questions for `document.cookie` answered in this process: who asked, each
/// time (tests run side by side and each counts its own documents).
#[cfg(test)]
static COOKIE_READS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The renderer's right to use an answer to `document.cookie` again. The
/// jar's change ends it: the message goes into the same queue as the
/// responses and messages the page could learn of the change from, and before
/// them.
struct CookieLease {
    held: Arc<AtomicBool>,
    _watch: Arc<dyn Fn() + Send + Sync>,
}

impl CookieLease {
    fn new(cookies: Option<&Arc<Mutex<rabbithole_engine::net::CookieJar>>>, out: &Sender<Option<Vec<u8>>>) -> Option<CookieLease> {
        let jar = cookies?;
        let held = Arc::new(AtomicBool::new(false));
        let watch: Arc<dyn Fn() + Send + Sync> = Arc::new({
            let (held, out) = (held.clone(), out.clone());
            move || {
                if held.swap(false, Ordering::SeqCst) {
                    let _ = out.send(Some(to_bytes(&ToRenderer::CookiesChanged)));
                }
            }
        });
        jar.lock().unwrap().watch(&watch);
        Some(CookieLease { held, _watch: watch })
    }
}

struct Process {
    selection: LocalSelection,
    /// Embedded workers can only join a process from the same top document.
    partition: Option<u64>,
    /// An opaque frame has no reusable key. Only its document navigation
    /// is bound to this site, including while the renderer is starting.
    frame_site: Option<String>,
    channel: Arc<Channel>,
    /// Messages to the renderer; None stops the writer thread.
    out: Sender<Option<Vec<u8>>>,
    #[cfg(unix)]
    child: Mutex<Option<Child>>,
    #[cfg(windows)]
    monitor: Sender<Lifecycle>,
    #[cfg(windows)]
    status: Mutex<Receiver<Option<std::process::ExitStatus>>>,
    /// The browser closed the renderer on purpose.
    shutting_down: AtomicBool,
    #[cfg(target_os = "android")]
    first_frame: AtomicBool,
    /// Fixed at Hello. A later change of foreground window cannot grant it.
    #[cfg(target_os = "android")]
    webgl_gpu: bool,
    /// The child was reaped.
    exited: AtomicBool,
    tabs: Mutex<HashMap<(u64, u64), Arc<TabEntry>>>,
    cookies: Option<LocalCookieBroker>,
    /// Takes back answers to `document.cookie` when the jar changes.
    cookie_lease: Option<CookieLease>,
    pid: u32,
    /// The site key the process was started for (None: it takes no other tab).
    key: Option<String>,
    /// Never reuse a process whose sole tab is moving into its replacement.
    retiring: AtomicBool,
    /// See `Slot::left`.
    left: AtomicBool,
    /// No tab may join: the last tab left, or the renderer died. Set under
    /// the `tabs` lock.
    closing: AtomicBool,
    /// Always enabled outside unbound unit test fixtures.
    restrict: bool,
    /// What the renderer's requests run with.
    net: Mutex<NetSettings>,
    /// The App's `localStorage` area and the broker over it and IndexedDB.
    local: Arc<Mutex<LocalStorage>>,
    storage: FileStorageBroker,
    cache_storage: rabbithole_engine::script::CacheStorage,
    flush_pending: AtomicBool,
    /// Tabs told to shut down whose documents may still be leaving: their
    /// `pagehide` and `unload` handlers may write `sessionStorage`.
    leaving: session_storage::Leaving,
    /// Requests and WebSockets in flight, by the renderer's id.
    streams: Mutex<HashMap<u64, Arc<NetStream>>>,
    /// Streams, WebSockets and file reads running (see [`MAX_STREAMS`]).
    active: AtomicUsize,
    /// Kinds of refusal already logged.
    refused: Mutex<HashSet<&'static str>>,
    /// The tab a request or WebSocket id belongs to (`NetTab`), until its start.
    net_tabs: Mutex<HashMap<u64, (u64, u64, NetworkRestrictions)>>,
    /// Verified media starts, partitioned by browser-resolved tab and credentials.
    orb_media: rabbithole_engine::net::orb::MediaRanges<OrbScope>,
    /// The sandbox layers the renderer reported (None: not reported yet; an
    /// empty list: it runs without a sandbox).
    sandbox: Mutex<Option<Vec<String>>>,
    /// Bytes of mapped video pictures (see `media::MAX_VIDEO_PROCESS_BYTES`).
    #[cfg(any(target_os = "linux", target_os = "android", windows))]
    video_bytes: Arc<AtomicUsize>,
    #[cfg(any(windows, target_os = "android"))]
    snapshots: super::shm::SnapshotBudget,
    #[cfg(target_os = "macos")]
    frame_bytes: ChunkBudget,
    #[cfg(target_os = "macos")]
    video_bytes: ChunkBudget,
    /// The performance overlay's latest answers from this renderer.
    overlay: Mutex<OverlayStats>,
    /// The audio output opened for this renderer, if any.
    audio: Mutex<Option<Arc<AudioStream>>>,
    /// The H.264 decoders the browser runs for this renderer.
    #[cfg(target_os = "android")]
    avc: super::avc::AvcBroker,
    /// What a test build's renderer self-check reported.
    #[cfg(test)]
    reports: Mutex<Vec<String>>,
}

/// The browser-side fetcher of a process and the settings that shape each request.
struct NetSettings {
    /// The App's loader fetcher: cookie jar, HTTP cache, `NetContext`. No
    /// observer (the renderer reports its own network events), no broker.
    fetcher: Fetcher,
    block_trackers: bool,
    adblock_allowed: std::collections::BTreeSet<String>,
}

/// One request or WebSocket of a renderer.
struct NetStream {
    state: Mutex<NetState>,
    cv: Condvar,
    /// Stops the transfer (a cancellable request, or closes the socket).
    abort: Mutex<Option<AbortHandle>>,
    /// Bytes for the server of a WebSocket.
    ws_tx: Mutex<Option<SyncSender<Vec<u8>>>>,
    ws_queued: AtomicUsize,
    /// The tab the request belongs to, when the renderer named one the
    /// process has.
    tab: Option<Arc<TabEntryRef>>,
    /// Keepalive and beacon requests can outlive a tab. An opening
    /// WebSocket is cancelled with it until it has its own close protocol.
    cancel_on_close: AtomicBool,
}

/// A tab of the process, by id.
struct TabEntryRef {
    entry: Arc<TabEntry>,
    tab: u64,
    epoch: u64,
    restrictions: NetworkRestrictions,
}

#[derive(Default)]
struct NetState {
    /// Body bytes sent and not acknowledged.
    outstanding: usize,
    cancelled: bool,
    /// The renderer's answer to the last redirect check.
    redirect: Option<bool>,
}

impl NetStream {
    fn new(tab: Option<Arc<TabEntryRef>>, cancel_on_close: bool) -> NetStream {
        NetStream { state: Mutex::new(NetState::default()), cv: Condvar::new(), abort: Mutex::new(None), ws_tx: Mutex::new(None), ws_queued: AtomicUsize::new(0), tab, cancel_on_close: AtomicBool::new(cancel_on_close) }
    }

    /// Stop the stream: wake its thread and abort the transfer.
    fn cancel(&self) {
        // Aborting may block on the transfer's own locks.
        self.cancel_with(|abort| spawn_stream_thread("rabbithole-net-abort".into(), abort));
    }

    /// `apart` runs the abort on another thread, or says that it cannot: then it runs on this one.
    fn cancel_with(&self, apart: impl FnOnce(AbortHandle) -> bool) {
        lock(&self.state).cancelled = true;
        self.cv.notify_all();
        lock(&self.ws_tx).take();
        let abort = lock(&self.abort).take();
        if let Some(abort) = abort {
            let abort = Arc::new(Mutex::new(Some(abort)));
            let run = |abort: &Mutex<Option<AbortHandle>>| {
                let abort = lock(abort).take();
                if let Some(abort) = abort { abort(); }
            };
            let there = abort.clone();
            if !apart(Box::new(move || run(&there))) { run(&abort); }
        }
    }
}

impl Process {
    /// The site policy's view of this process.
    fn scope(&self) -> Scope {
        if let Some(site) = &self.frame_site { return Scope::opaque_frame(site.clone()); }
        Scope::new(self.key.iter().filter(|k| !sites::is_opaque(k)).cloned().collect(), self.restrict)
    }

    /// Log a refusal the first time for its kind in this process.
    fn refuse(&self, kind: &'static str, why: &str) {
        if lock(&self.refused).insert(kind) {
            #[cfg(windows)]
            REFUSAL_LOG_LINES.fetch_add(1, Ordering::Relaxed);
            eprintln!("rabbithole: renderer {}: refused {kind}: {why} (further refusals of this kind are not logged)", self.pid);
        }
    }

    /// The fetcher for one request: the browser's, with the tracker setting
    /// of the request's tab and no cookies without credentials.
    ///
    /// The per-site tracker exception follows the *top-level* page of the tab
    /// the request belongs to, which the browser knows from the UI's
    /// navigations; the initiator the renderer claims never decides it. A
    /// request without a tab the process has gets the tab-independent setting
    /// and no exception. Blocked requests count for the tab.
    fn fetcher_for(&self, tab: Option<&TabEntryRef>, credentials: bool) -> Fetcher {
        let settings = lock(&self.net);
        let mut fetcher = settings.fetcher.clone();
        let block_trackers = settings.block_trackers;
        drop(settings);
        // ORB is applied per stream by the broker, which logs and tracks media.
        fetcher.orb = false;
        match tab {
            Some(t) => {
                if let Some(network) = &lock(&t.entry.loader).fetcher.local_network {
                    fetcher.local_network = Some(network.clone());
                }
                fetcher.restrict_local_network(t.restrictions);
                let s = lock(&t.entry.settings);
                let top = lock(&t.entry.top).clone();
                // No navigation yet: no page to be exempt.
                let page = top.unwrap_or_else(|| Url::parse_absolute("about:blank").expect("about:blank parses"));
                fetcher.block_trackers = crate::profile::blocking_for(s.block_trackers, &s.adblock_allowed, &page);
                fetcher.top_page = Some(page);
                fetcher.blocked_requests = t.entry.blocked.clone();
            }
            None => {
                fetcher.block_trackers = block_trackers;
                // The process of a frame of another site: no page's own site.
                if self.partition.is_some() { fetcher.top_page = Url::parse_absolute("about:blank"); }
            }
        }
        if !credentials || self.frame_site.is_some() {
            fetcher.auth_prompt = None;
            fetcher.cookies = None;
            fetcher.cookie_broker = None;
            fetcher.auth = Arc::default();
        }
        fetcher
    }

    /// The tab a request id said it belongs to, if the process has that tab.
    fn take_net_tab(&self, id: u64) -> Option<Arc<TabEntryRef>> {
        let (tab, epoch, restrictions) = lock(&self.net_tabs).remove(&id)?;
        let entry = self.entry(tab, epoch)?;
        Some(Arc::new(TabEntryRef { entry, tab, epoch, restrictions }))
    }

    fn update_settings(&self, settings: &ContentSettings) {
        let mut net = lock(&self.net);
        net.fetcher.accept_language = settings.accept_language.clone();
        net.block_trackers = settings.block_trackers;
        net.adblock_allowed = settings.adblock_allowed.clone();
    }

    /// Take a stream slot; None at the cap or for an id in use.
    fn open_stream(&self, id: u64, nav: Option<(u64, u64)>, cancel_on_close: bool) -> Option<Arc<NetStream>> {
        let mut streams = lock(&self.streams);
        if streams.contains_key(&id) || !self.take_slot() {
            return None;
        }
        // Publish the owner together with the stream. Closing a tab drops
        // the tabs lock before looking here, so it cannot miss this stream.
        let tab = match nav {
            Some((tab, epoch)) => self.entry(tab, epoch).map(|entry| Arc::new(TabEntryRef { entry, tab, epoch, restrictions: Default::default() })),
            None => self.take_net_tab(id),
        };
        let stream = Arc::new(NetStream::new(tab, cancel_on_close));
        streams.insert(id, stream.clone());
        Some(stream)
    }

    fn close_stream(&self, id: u64) {
        if lock(&self.streams).remove(&id).is_some() {
            self.release_slot();
        }
    }

    /// Other tabs may be using the same process, even the same connection.
    fn cancel_tab_requests(&self, tab: u64, epoch: u64) {
        let streams: Vec<_> = lock(&self.streams).values().filter(|s| {
            s.cancel_on_close.load(Ordering::SeqCst) && s.tab.as_ref().is_some_and(|t| (t.tab, t.epoch) == (tab, epoch))
        }).cloned().collect();
        for stream in streams { stream.cancel(); }
    }

    /// The last tab closed, or the renderer is gone. A request still
    /// awaiting a response cannot rely on the renderer to send NetCancel.
    fn wake_streams(&self) {
        let streams: Vec<_> = lock(&self.streams).values().cloned().collect();
        for stream in streams {
            if stream.cancel_on_close.load(Ordering::SeqCst) {
                stream.cancel();
                continue;
            }
            // (One that has just read `closing` is asleep once this is free.)
            drop(lock(&stream.state));
            stream.cv.notify_all();
        }
    }

    /// Take a slot for work that has no stream (a file read); false at the cap.
    fn take_slot(&self) -> bool {
        self.take_slot_below(MAX_STREAMS)
    }

    fn take_slot_below(&self, cap: usize) -> bool {
        #[allow(deprecated)]
        let taken = self.active.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < cap).then_some(n + 1)).is_ok();
        taken
    }

    fn release_slot(&self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }

    fn stream(&self, id: u64) -> Option<Arc<NetStream>> {
        lock(&self.streams).get(&id).cloned()
    }

    /// Add a tab unless the process is closing.
    fn add_tab(&self, tab: u64, epoch: u64, entry: Arc<TabEntry>) -> bool {
        let mut tabs = lock(&self.tabs);
        if self.closing.load(Ordering::SeqCst) {
            return false;
        }
        tabs.insert((tab, epoch), entry);
        self.left.store(false, Ordering::SeqCst);
        true
    }

    fn slot(&self) -> Slot<'_> {
        let tabs = lock(&self.tabs);
        Slot {
            site: self.key.as_deref(),
            partition: self.partition,
            sole: { let mut own = tabs.keys().filter(|(tab, _)| *tab != ahead::NO_TAB); own.next().copied().filter(|_| own.next().is_none()) },
            retiring: self.retiring.load(Ordering::SeqCst),
            left: self.left.load(Ordering::SeqCst),
        }
    }

    fn send(&self, msg: &ToRenderer) {
        let _ = self.out.send(Some(to_bytes(msg)));
    }

    fn entry(&self, tab: u64, epoch: u64) -> Option<Arc<TabEntry>> {
        lock(&self.tabs).get(&(tab, epoch)).cloned()
    }
}

/// The renderer processes of this browser.
pub(crate) struct Host {
    model: ProcessModel,
    private: bool,
    limit: usize,
    /// Processes started ahead of an answer that no tab has joined, those that
    /// are on their way out included.
    ahead: Arc<AtomicUsize>,
    /// Places lent over `limit`, for pages only.
    lent: AtomicUsize,
    procs: Mutex<Vec<Arc<Process>>>,
    /// Includes renderers removed from `procs` when their last tab closed.
    #[cfg(windows)]
    pending: Mutex<Vec<std::sync::Weak<Process>>>,
    /// Milliseconds that the process of a frame takes to leave the pool.
    #[cfg(test)]
    slow_leave: AtomicU64,
}

static HOST: OnceLock<Arc<Host>> = OnceLock::new();

// Renderer admission and lookup run on the window thread. Workers keep
// their original Arc<Host> when another window takes over the activity.
#[cfg(any(test, target_os = "android"))]
rabbithole_tls::thread_local! {
    static WINDOW_HOST: std::cell::RefCell<Option<Arc<Host>>> = const { std::cell::RefCell::new(None) };
}

/// Only the installing thread may switch or restore the current host.
#[cfg(any(test, target_os = "android"))]
pub(crate) struct WindowScope {
    previous: Option<Arc<Host>>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(any(test, target_os = "android"))]
impl WindowScope {
    pub(crate) fn enter(next: Option<Arc<Host>>) -> Self {
        Self { previous: WINDOW_HOST.with(|h| h.replace(next)), _thread: std::marker::PhantomData }
    }

    pub(crate) fn private() -> Self {
        let normal = host();
        let private = Host { private: true, ..Host::new(normal.model, normal.limit) };
        Self::enter(Some(Arc::new(private)))
    }

    /// Dispatch a message for the parked window under its own pool.
    pub(crate) fn parent(&self) -> Self {
        Self::enter(self.previous.clone())
    }
}

#[cfg(any(test, target_os = "android"))]
impl Drop for WindowScope {
    fn drop(&mut self) {
        WINDOW_HOST.with(|h| h.replace(self.previous.take()));
    }
}

pub(crate) fn host() -> Arc<Host> {
    #[cfg(any(test, target_os = "android"))]
    if let Some(host) = WINDOW_HOST.with(|h| h.borrow().clone()) {
        return host;
    }
    HOST.get_or_init(|| {
        let limit = if cfg!(target_os = "android") {
            DEFAULT_LIMIT
        } else {
            parse_limit(std::env::var("RH_RENDERER_LIMIT").ok().as_deref())
        };
        Arc::new(Host::new(process_model(), limit))
    }).clone()
}

/// What a renderer last told the performance overlay.
#[derive(Default)]
struct OverlayStats {
    seq: u32,
    /// The newest reading and when it arrived.
    reading: Option<(Reading, Instant)>,
    /// The newest memory value (a CPU-only answer keeps it) and when it arrived.
    memory: Option<((u64, MemKind), Instant)>,
}

/// A renderer as the performance overlay sees it.
pub struct OverlayProcess {
    pub pid: u32,
    /// The site key it was started for (None: it takes no other tab).
    pub key: Option<String>,
    pub tabs: usize,
    pub reading: Option<(Reading, Instant)>,
    pub memory: Option<((u64, MemKind), Instant)>,
}

/// Ask every live renderer for its CPU reading and the ones in `memory_pids`
/// for their memory too (the overlay's sampler). Messages
/// go only to processes that exist; nothing is sent when the overlay is off.
pub fn overlay_request(seq: u32, memory_pids: &[u32]) {
    let procs: Vec<_> = lock(&host().procs).iter().filter(|p| !p.closing.load(Ordering::SeqCst)).cloned().collect();
    for p in procs {
        let want_memory = memory_pids.contains(&p.pid);
        p.send(&ToRenderer::StatsRequest { seq, want_memory });
    }
}

/// The live renderers and what they last answered.
pub fn overlay_processes() -> Vec<OverlayProcess> {
    let procs: Vec<_> = lock(&host().procs).iter().filter(|p| !p.closing.load(Ordering::SeqCst) && !p.exited.load(Ordering::SeqCst)).cloned().collect();
    procs.iter().map(|p| {
        let s = lock(&p.overlay);
        OverlayProcess { pid: p.pid, key: p.key.clone(), tabs: lock(&p.tabs).keys().filter(|(tab, _)| *tab != ahead::NO_TAB).count(), reading: s.reading, memory: s.memory }
    }).collect()
}

/// The sandbox layers renderer process `pid` reported entering: None before
/// it reported (or for an unknown process), an empty list when it runs without
/// one (`RH_SANDBOX=0`, an unsupported platform).
pub fn process_sandbox(pid: u32) -> Option<Vec<String>> {
    lock(&host().procs).iter().find(|p| p.pid == pid).and_then(|p| lock(&p.sandbox).clone())
}

/// Lines a test build's renderer reported from its self-check.
#[cfg(test)]
pub fn process_reports(pid: u32) -> Vec<String> {
    lock(&host().procs).iter().find(|p| p.pid == pid).map(|p| lock(&p.reports).clone()).unwrap_or_default()
}

/// Video pictures the browser received from renderer `pid`, over all its tabs.
#[cfg(test)]
pub fn process_video_pictures(pid: u32) -> usize {
    let process = lock(&host().procs).iter().find(|p| p.pid == pid).cloned();
    process.map_or(0, |p| lock(&p.tabs).values().map(|e| e.videos.pictures()).sum())
}

/// A renderer's grant cannot change during its lifetime. Do not rely on a
/// recycled PID or on a previous worker epoch to authorize another tab.
pub fn process_hosts(pid: u32, tab: u64, epoch: u64, key: &str) -> bool {
    !sites::is_opaque(key) && lock(&host().procs).iter().any(|p| {
        p.pid == pid && p.key.as_deref() == Some(key) && !p.closing.load(Ordering::SeqCst)
            && !p.retiring.load(Ordering::SeqCst) && p.entry(tab, epoch).is_some()
    })
}

/// A renderer cannot select a new file via a link, a form or history.
pub fn permits_file(pid: u32, tab: u64, epoch: u64, url: &Url) -> bool {
    lock(&host().procs).iter().any(|p| {
        p.pid == pid && p.key.as_deref() == Some(sites::FILE) && !p.closing.load(Ordering::SeqCst)
            && !p.retiring.load(Ordering::SeqCst) && p.entry(tab, epoch).is_some() && p.selection.allows(url)
    })
}

/// Check before replacing the current browsing context. Host::start makes
/// the authoritative decision while holding the same process-list lock.
pub fn can_start_site(tab: u64, epoch: u64, key: Option<&str>) -> bool {
    let host = host();
    let mut procs = lock(&host.procs);
    procs.retain(|p| !p.closing.load(Ordering::SeqCst));
    host.admit(&procs, key, None, tab, epoch) != Choice::Full
}

/// See `sites::lend_place`.
pub fn lend_place() -> bool { host().lend_place() }

/// See `sites::take_places_back`.
pub fn take_places_back() -> bool { host().take_places_back() }

/// The same check for an embedded document of page `partition`.
pub fn can_start_frame(tab: u64, epoch: u64, key: &str, partition: u64) -> bool {
    let host = host();
    let mut procs = lock(&host.procs);
    procs.retain(|p| !p.closing.load(Ordering::SeqCst));
    host.admit(&procs, Some(key), Some(partition), tab, epoch) != Choice::Full
}

/// The browser is done with the document of a frame. A process without
/// another one leaves the pool as soon as the host's thread hears of it.
pub fn frame_left(tab: u64, epoch: u64) {
    let host = host();
    let procs = lock(&host.procs);
    for p in procs.iter().filter(|p| p.partition.is_some()) {
        let tabs = lock(&p.tabs);
        if tabs.len() == 1 && tabs.contains_key(&(tab, epoch)) { p.left.store(true, Ordering::SeqCst); }
    }
}

/// A frame has no place now, but will when the processes that frames have
/// already left are gone.
pub fn frame_place_is_coming(tab: u64, epoch: u64, key: &str, partition: u64) -> bool {
    let host = host();
    let mut procs = lock(&host.procs);
    procs.retain(|p| !p.closing.load(Ordering::SeqCst));
    let slots: Vec<_> = procs.iter().map(|p| p.slot()).filter(|s| !admission::leaving(s)).collect();
    slots.len() < procs.len() && admission::choose(&slots, Some(key), Some(partition), host.limit, tab, epoch) != Choice::Full
}

/// Start a tab in a renderer process: an existing one that hosts its site key
/// (site model), or a new one. `rx` is the tab's inbox, the registry's route
/// to it. Returns the renderer's pid.
pub fn start_tab(tab: u64, epoch: u64, config: ContentConfig, sink: Sink, rx: Receiver<Inbox>, busy: Arc<AtomicU64>) -> io::Result<u32> {
    host().start(tab, epoch, config, sink, rx, busy)
}

/// Called once the UI has dropped all tab handles. The forwarders normally
/// finish the shutdown, but a stalled worker must not leave the monitor asleep.
#[cfg(windows)]
pub fn shutdown_renderers() {
    let Some(host) = HOST.get() else { return };
    let mut pending: Vec<_> = lock(&host.pending).drain(..).filter_map(|p| p.upgrade()).collect();
    // Allow the normal exit grace, one second for TerminateProcess and
    // two for profile deletion. Slow OS cleanup cannot hang the browser.
    let deadline = Instant::now() + EXIT_GRACE + Duration::from_secs(3);
    for process in &pending {
        process.shutting_down.store(true, Ordering::SeqCst);
        let _ = process.monitor.send(Lifecycle::Closing);
    }
    loop {
        pending.retain(|p| !p.exited.load(Ordering::Acquire));
        if pending.is_empty() {
            return;
        }
        if Instant::now() >= deadline {
            eprintln!("rabbithole: timed out waiting for {} renderer cleanup(s)", pending.len());
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Host {
    fn new(model: ProcessModel, limit: usize) -> Host {
        Host {
            model,
            limit,
            private: CONFIG.get().is_some_and(|h| h.private),
            ahead: Arc::default(),
            lent: AtomicUsize::new(0),
            procs: Mutex::new(Vec::new()),
            #[cfg(windows)]
            pending: Mutex::new(Vec::new()),
            #[cfg(test)]
            slow_leave: AtomicU64::new(0),
        }
    }

    fn admit(&self, procs: &[Arc<Process>], key: Option<&str>, partition: Option<u64>, tab: u64, epoch: u64) -> Choice {
        // Per-tab never joins a renderer, even for a site it already hosts.
        // Leave the internal UI accessible when the web pool is full.
        let key = if self.model == ProcessModel::PerTab {
            if key == Some(sites::INTERNAL) && partition.is_none() { return Choice::New; }
            None
        } else { key };
        let slots: Vec<_> = procs.iter().map(|p| p.slot()).collect();
        let lent = if partition.is_none() { self.lent.load(Ordering::SeqCst) } else { 0 };
        admission::choose(&slots, key, partition, self.limit + lent, tab, epoch)
    }

    fn lend_place(&self) -> bool {
        self.lent.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < SPARE).then_some(n + 1)).is_ok()
    }

    /// Take back the lent places that are free. True while some are in use.
    fn take_places_back(&self) -> bool {
        if self.lent.load(Ordering::SeqCst) == 0 { return false; }
        let mut procs = lock(&self.procs);
        procs.retain(|p| !p.closing.load(Ordering::SeqCst));
        let slots: Vec<_> = procs.iter().map(|p| p.slot()).collect();
        let over = admission::used(&slots, None).saturating_sub(self.limit);
        self.lent.fetch_min(over, Ordering::SeqCst) > 0 && over > 0
    }

    fn start(self: &Arc<Self>, tab: u64, epoch: u64, config: ContentConfig, sink: Sink, rx: Receiver<Inbox>, busy: Arc<AtomicU64>) -> io::Result<u32> {
        let partition = config.embedding.as_ref().map(|e| e.partition);
        if partition.is_some() && (config.window_context.is_some() || partition == Some(0)
            || !config.site.as_ref().is_some_and(|s| s.starts_with("https://") || s.starts_with("http://"))) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid embedded context"));
        }
        // OPAQUE never joins a renderer, even another opaque frame of
        // this tree. Keep the tree partition for the replacement budget.
        let key = if config.embedding.as_ref().is_some_and(|e| e.origin_sandboxed) {
            Some(sites::OPAQUE.to_owned())
        } else {
            config.site.clone()
        };
        let entry = tab_entry(&config, sink, busy);
        let start_msg = ToRenderer::StartTab {
            tab,
            epoch,
            settings: frame_gate::settings_for_site(config.settings.clone(), key.as_deref()),
            site: config.site.clone(),
            embedding: config.embedding.clone(),
            view: config.view,
            system_fonts: config.system_fonts,
            console_to_stderr: config.console_to_stderr,
            window: config.window_context.as_ref().map(|b| (b.id, b.initial_blank)),
        };
        let process = {
            let mut procs = lock(&self.procs);
            procs.retain(|p| !p.closing.load(Ordering::SeqCst));
            let mut replace = None;
            let joined = loop {
                let i = match self.admit(&procs, key.as_deref(), partition, tab, epoch) {
                    Choice::New => break None,
                    Choice::Replace(i) => {
                        replace = Some(i);
                        break None;
                    }
                    Choice::Reuse(i) => i,
                    Choice::Full => return Err(io::Error::new(io::ErrorKind::WouldBlock, sites::FULL)),
                };
                let p = procs[i].clone();
                if !p.add_tab(tab, epoch, entry.clone()) {
                    procs.remove(i);
                    continue;
                }
                // (They may have changed while no tab was there to hear it.)
                p.update_settings(&config.settings);
                break Some(p);
            };
            let process = match joined {
                Some(p) => p,
                None => {
                    // Only low-level unit fixtures can request an unbound worker.
                    let restrict = !cfg!(test) || key.is_some() || self.model == ProcessModel::Site;
                    let p = spawn_process(&config, self.private, key.clone(), restrict, tab, epoch, entry.clone())?;
                    self.started(&p);
                    if let Some(i) = replace {
                        procs[i].retiring.store(true, Ordering::SeqCst);
                    }
                    procs.push(p.clone());
                    p
                }
            };
            // Queued under the lock: a tab that leaves right now cannot end
            // the process between the choice and this message.
            process.send(&start_msg);
            process
        };
        let pid = process.pid;
        let host = self.clone();
        let forwarder = process.clone();
        let started = std::thread::Builder::new().name(format!("rabbithole-ipc-fwd-{tab}")).spawn(move || forward_loop(host, forwarder, entry, tab, epoch, rx));
        if let Err(e) = started {
            // Do not leave a renderer nobody serves.
            let last = self.finish_tab(&process, tab, epoch);
            process.send(&ToRenderer::ToTab { tab, epoch, msg: ToContent::Shutdown });
            if last {
                close_now(&process);
            }
            return Err(e);
        }
        Ok(pid)
    }

    /// A process to wait for when the browser closes.
    #[cfg_attr(not(windows), allow(unused_variables))]
    fn started(&self, process: &Arc<Process>) {
        #[cfg(windows)]
        {
            let mut pending = lock(&self.pending);
            pending.retain(|proc| proc.upgrade().is_some_and(|p| !p.exited.load(Ordering::Acquire)));
            pending.push(Arc::downgrade(process));
        }
    }

    /// A tab left `process`. True when it was the last one: the process is
    /// closing and no tab can join it any more.
    fn finish_tab(&self, process: &Arc<Process>, tab: u64, epoch: u64) -> bool {
        let mut procs = lock(&self.procs);
        let mut tabs = lock(&process.tabs);
        tabs.remove(&(tab, epoch));
        early::withdraw((process.pid, tab, epoch));
        // The tab's H.264 decoders end with it (closed or navigated away).
        #[cfg(target_os = "android")]
        process.avc.close_tab(tab, epoch);
        let last = tabs.is_empty();
        if last {
            process.closing.store(true, Ordering::SeqCst);
            procs.retain(|p| !Arc::ptr_eq(p, process));
            // Nobody is left to hear it: a hung page would go on playing
            // until its script is stopped.
            if let Some(audio) = lock(&process.audio).take() {
                audio.close();
            }
        }
        drop(tabs);
        drop(procs);
        if last {
            process.wake_streams();
        } else {
            process.cancel_tab_requests(tab, epoch);
        }
        last
    }
}


/// What the browser keeps of a tab started with `config`.
fn tab_entry(config: &ContentConfig, sink: Sink, busy: Arc<AtomicU64>) -> Arc<TabEntry> {
    let binding = config.window_context.clone();
    Arc::new(TabEntry {
        embedded: config.embedding.clone().map(frame_gate::EmbeddedTab::new),
        sink,
        host: binding.as_ref().map(|b| b.context().host),
        binding,
        loader: Mutex::new(config.loader.clone()),
        session_storage: config.session_storage.clone(),
        next_download_id: config.next_download_id.clone(),
        settings: Mutex::new(config.settings.clone()),
        busy,
        buffers: Mutex::new(Vec::new()),
        unders: Mutex::default(),
        tiles: Default::default(),
        #[cfg(target_os = "macos")]
        tile_credits: Mutex::new(Vec::new()),
        videos: VideoStreams::default(),
        crashed: AtomicBool::new(false),
        nav: Mutex::default(),
        document: Mutex::default(),
        top: Mutex::new(None),
        blocked: Arc::new(AtomicU64::new(0)),
        blocked_base: AtomicU64::new(0),
        preconnects: Default::default(),
        last_state: Mutex::new(PageState::default()),
        policy: Mutex::default(),
    })
}

/// Close a renderer that has no tab left.
fn end(process: &Arc<Process>) {
    process.shutting_down.store(true, Ordering::SeqCst);
    let _ = process.out.send(None);
    #[cfg(windows)]
    let _ = process.monitor.send(Lifecycle::Closing);
    #[cfg(target_os = "android")]
    {
        process.channel.shutdown();
        lock(&process.child).take();
    }
    #[cfg(all(unix, not(target_os = "android")))]
    wait_for_exit(process);
}

/// Start the renderer process of a new key with its reader and writer threads
/// and send it `Hello`.
fn spawn_process(config: &ContentConfig, private: bool, key: Option<String>, restrict: bool, tab: u64, epoch: u64, entry: Arc<TabEntry>) -> io::Result<Arc<Process>> {
    let (channel, child_end) = Channel::pair_for_child()?;
    let channel = Arc::new(channel);
    #[cfg(not(target_os = "android"))]
    let child = spawn_with_channel(renderer_command()?, child_end)?;
    #[cfg(target_os = "android")]
    let child = Child::bind(child_end, &channel)?;
    #[cfg(windows)]
    channel.set_child(std::os::windows::io::AsHandle::as_handle(&child))?;
    let pid = child.id();
    let (out, out_rx) = channel_of();
    #[cfg(target_os = "android")]
    let avc = super::avc::AvcBroker::new(Arc::new(super::avc::Platform), out.clone());
    #[cfg(windows)]
    let (monitor, events) = std::sync::mpsc::channel();
    #[cfg(windows)]
    let (result, status) = std::sync::mpsc::channel();
    let frame_site = config.embedding.as_ref().filter(|e| e.origin_sandboxed).and_then(|_| config.site.clone());
    let jar = config.loader.fetcher.cookies.as_ref().filter(|_| frame_site.is_none());
    let process = Arc::new(Process {
        selection: LocalSelection::default(),
        frame_site,
        partition: config.embedding.as_ref().map(|e| e.partition),
        channel: channel.clone(),
        cookie_lease: CookieLease::new(jar, &out),
        out,
        #[cfg(unix)]
        child: Mutex::new(Some(child)),
        #[cfg(windows)]
        monitor,
        #[cfg(windows)]
        status: Mutex::new(status),
        shutting_down: AtomicBool::new(false),
        #[cfg(target_os = "android")]
        first_frame: AtomicBool::new(false),
        #[cfg(target_os = "android")]
        webgl_gpu: !private && super::gpu_process::offered(),
        exited: AtomicBool::new(false),
        tabs: Mutex::new(HashMap::from([((tab, epoch), entry)])),
        cookies: jar.cloned().map(LocalCookieBroker),
        pid,
        key,
        retiring: AtomicBool::new(false),
        left: AtomicBool::new(false),
        closing: AtomicBool::new(false),
        restrict,
        net: Mutex::new(net_settings(config)),
        local: config.local_storage.clone(),
        storage: FileStorageBroker::shared(config.local_storage.clone(), config.indexed_db.clone()),
        cache_storage: config.cache_storage.clone(),
        flush_pending: AtomicBool::new(false),
        leaving: Default::default(),
        streams: Mutex::new(HashMap::new()),
        active: AtomicUsize::new(0),
        refused: Mutex::new(HashSet::new()),
        net_tabs: Mutex::new(HashMap::new()),
        orb_media: Default::default(),
        sandbox: Mutex::new(None),
        #[cfg(any(target_os = "linux", target_os = "android", windows))]
        video_bytes: Arc::new(AtomicUsize::new(0)),
        #[cfg(any(windows, target_os = "android"))]
        snapshots: super::shm::SnapshotBudget::new(MAX_FRAME_PROCESS_BYTES + super::media::MAX_VIDEO_PROCESS_BYTES),
        #[cfg(target_os = "macos")]
        frame_bytes: ChunkBudget::new(MAX_FRAME_PROCESS_BYTES),
        #[cfg(target_os = "macos")]
        video_bytes: ChunkBudget::new(super::media::MAX_VIDEO_PROCESS_BYTES),
        overlay: Mutex::new(OverlayStats::default()),
        audio: Mutex::new(None),
        #[cfg(target_os = "android")]
        avc,
        #[cfg(test)]
        reports: Mutex::new(Vec::new()),
    });
    let host = CONFIG.get();
    process.send(&ToRenderer::Hello {
        filter_lists: host.and_then(|h| h.lists_dir.as_deref()).map(rabbithole_engine::net::blocker::user_list_overrides).unwrap_or_default(),
        private,
        #[cfg(target_os = "android")]
        avc: super::avc::capability(),
        #[cfg(target_os = "android")]
        media_stats: rabbithole_engine::script::perf::stats_enabled(),
        #[cfg(target_os = "android")]
        webgl_gpu: process.webgl_gpu,
    });
    // The font catalog (one scan in the browser, shared by every renderer).
    if config.system_fonts {
        let _ = process.out.send(Some(fonts::catalog_message()));
    }
    let spawn = |name: String, f: Box<dyn FnOnce() + Send>| std::thread::Builder::new().name(name).spawn(f).map(|_| ());
    let started = (|| {
        spawn(format!("rabbithole-ipc-write-{pid}"), Box::new(move || writer_loop(channel, out_rx)))?;
        let reader = process.clone();
        spawn(format!("rabbithole-ipc-read-{pid}"), Box::new(move || reader_loop(reader)))?;
        #[cfg(windows)]
        {
            let watched = process.clone();
            spawn(format!("rabbithole-ipc-monitor-{pid}"), Box::new(move || monitor_child(watched, child, events, result)))?;
        }
        Ok::<(), io::Error>(())
    })();
    if let Err(e) = started {
        close_now(&process);
        return Err(e);
    }
    Ok(process)
}

/// The browser-side fetcher of a process, from the tab's loader template.
fn net_settings(config: &ContentConfig) -> NetSettings {
    let mut fetcher = config.loader.fetcher.clone();
    // Never use the first tab's document or permission prompt for a
    // different tab, an unbound worker or an anonymous IPC request.
    if fetcher.local_network.is_some() {
        fetcher.local_network = Some(Default::default());
    }
    // The renderer reports its own network events and timings; downloads and
    // everything else keep their own paths.
    fetcher.observer = None;
    fetcher.timing = None;
    fetcher.log = None;
    fetcher.network_broker = None;
    fetcher.cookie_broker = None;
    fetcher.accept_language = config.settings.accept_language.clone();
    NetSettings { fetcher, block_trackers: config.settings.block_trackers, adblock_allowed: config.settings.adblock_allowed.clone() }
}

/// The monitor owns the only Child. A reader stuck on a broker call or an
/// outstanding network worker holding the Process cannot defer its cleanup.
#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
enum Lifecycle {
    Ready,
    Closing,
    Terminate,
}

#[cfg(windows)]
fn wait_for_close(events: &Receiver<Lifecycle>, startup: Duration) -> Result<Lifecycle, std::sync::mpsc::RecvTimeoutError> {
    match events.recv_timeout(startup)? {
        // The protocol accepts exactly one Sandbox report.
        Lifecycle::Ready => Ok(events.recv()?),
        other => Ok(other),
    }
}

#[cfg(windows)]
fn monitor_child(process: Arc<Process>, child: Child, events: Receiver<Lifecycle>, result: Sender<Option<std::process::ExitStatus>>) {
    let status = match wait_for_close(&events, Duration::from_secs(30)) {
        Ok(Lifecycle::Closing) => child.wait_timeout(EXIT_GRACE).ok().flatten(),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            eprintln!("rabbithole: renderer {} timed out before Sandbox", process.pid);
            None
        }
        _ => None,
    };
    // Cancel pending pipe I/O even when the child never read Hello. On a
    // startup timeout the reader reports a crash to each affected tab.
    process.channel.shutdown();
    let _ = result.send(status);
    drop(child);
    process.exited.store(true, Ordering::Release);
}

#[cfg(all(test, windows))]
#[test]
fn renderer_startup_timeout_is_cancelled_by_sandbox_or_early_close() {
    use std::sync::mpsc::RecvTimeoutError;
    let (tx, rx) = channel();
    assert_eq!(wait_for_close(&rx, Duration::ZERO), Err(RecvTimeoutError::Timeout));
    tx.send(Lifecycle::Closing).unwrap();
    assert_eq!(wait_for_close(&rx, Duration::ZERO), Ok(Lifecycle::Closing));
    tx.send(Lifecycle::Ready).unwrap();
    tx.send(Lifecycle::Terminate).unwrap();
    assert_eq!(wait_for_close(&rx, Duration::ZERO), Ok(Lifecycle::Terminate));
}

/// Kill a renderer without ceremony.
fn close_now(process: &Process) {
    process.shutting_down.store(true, Ordering::SeqCst);
    process.channel.shutdown();
    #[cfg(windows)]
    let _ = process.monitor.send(Lifecycle::Terminate);
    #[cfg(target_os = "android")]
    lock(&process.child).take();
    #[cfg(all(unix, not(target_os = "android")))]
    if let Some(mut child) = lock(&process.child).take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn channel_of() -> (Sender<Option<Vec<u8>>>, Receiver<Option<Vec<u8>>>) {
    channel()
}

fn writer_loop(channel: Arc<Channel>, rx: Receiver<Option<Vec<u8>>>) {
    let mut dead = false;
    for msg in rx {
        let Some(payload) = msg else { break };
        if !dead && channel.send(KIND_TO_RENDERER, &payload, &[]).is_err() {
            // Wake both readers even for a local send failure. Otherwise a
            // renderer waiting on a durable commit could wait indefinitely.
            channel.shutdown();
            dead = true;
        }
    }
    // Everything queued went out: the renderer sees EOF.
    channel.shutdown();
}

/// Does this command run a script URL for a document that this process does
/// not show? The browser's own pages never run one. A document with an opaque
/// origin is known by its key: only the window that shows it has the same.
fn foreign_script(scope: &Scope, msg: &ToContent, binding: Option<&WindowBinding>) -> bool {
    let ToContent::ContextNavigate { id, request, javascript_origin, .. } = msg else { return false };
    if !scope.restrict || request.url.scheme != "javascript" { return false; }
    let Some(key) = javascript_origin.as_deref().filter(|_| !scope.is_internal()) else { return true };
    match policy::origin_site(key) {
        Some(site) => !scope.keys.contains(&site),
        None => !shows_origin(binding, *id, key),
    }
}

/// Is the document that window `id` shows of this very origin?
fn shows_origin(binding: Option<&WindowBinding>, id: u64, key: &str) -> bool {
    binding.and_then(|b| b.registry()).and_then(|registry| registry.info(id)).is_some_and(|window| window.origin_key == key)
}

/// A context command can name a different site before a network request
/// exists. Route it here, before the old renderer can load the document.
fn context_handoff_site(scope: &Scope, msg: &ToContent, binding: Option<&WindowBinding>) -> Option<String> {
    let ToContent::ContextNavigate { id, request, blank, .. } = msg else { return None };
    if !scope.restrict { return None; }
    if let Some(seed) = blank {
        // File and opaque documents have a process each: the same kind of
        // process is not the same process. The window's own document tells.
        let shared = scope.primary_url().is_some() && policy::hosts_blank(&seed.origin, seed.creator.as_deref(), scope);
        return match policy::origin_site(&seed.origin) {
            Some(site) => (!scope.keys.contains(&site)).then_some(site),
            None => (!shared && !shows_origin(binding, *id, &seed.key)).then(|| sites::OPAQUE.into()),
        };
    }
    match request.url.scheme.as_str() {
        "http" | "https" if !scope.hosts(&request.url) => Some(sites::key_for_url(&request.url)),
        "data" => Some(sites::OPAQUE.into()),
        _ => None,
    }
}

#[test]
fn context_navigation_checks_the_target_and_inherited_origin_before_ipc() {
    use crate::gui::browsing_context::BlankOrigin;

    let url = |s: &str| Url::parse_absolute(s).unwrap();
    let a = Scope::new(vec!["https://a.test".into()], true);
    let navigation = |target, blank| ToContent::ContextNavigate {
        id: 1, ticket: 1, request: Request::get(url(target)), replace: false, blank, javascript_origin: None,
    };
    let inherited = |origin: &str| Some(BlankOrigin {
        origin: origin.into(), key: origin.into(), file_origin: false, base_url: url(&format!("{origin}/path")), policy: Default::default(), creator: None,
    });
    let route = |target, blank| context_handoff_site(&a, &navigation(target, blank), None);
    assert_eq!(route("https://b.test/path", None).as_deref(), Some("https://b.test"));
    assert_eq!(route("data:text/plain,page", None).as_deref(), Some(sites::OPAQUE));
    assert_eq!(route("about:blank", inherited("https://b.test")).as_deref(), Some("https://b.test"));
    assert_eq!(route("about:blank", inherited("https://a.test")), None);
    assert_eq!(route("https://a.test/path", None), None);
    assert_eq!(route("javascript:void(0)", None), None);
    assert_eq!(context_handoff_site(&Scope::new(Vec::new(), false), &navigation("https://b.test/", None), None), None);
    // An opaque origin has no site: the process of the document that made it
    // counts, or that of a window that shows the same origin already.
    let opaque = |key: &str, creator: &str| Some(BlankOrigin {
        origin: "null".into(), key: key.into(), file_origin: false, base_url: url("https://b.test/path"), policy: Default::default(), creator: Some(creator.into()),
    });
    assert_eq!(route("about:blank", opaque("opaque:1:9", "https://a.test")), None);
    for creator in ["https://b.test", sites::INTERNAL, sites::FILE, sites::OPAQUE] {
        assert_eq!(route("about:blank", opaque("opaque:1:9", creator)).as_deref(), Some(sites::OPAQUE), "{creator}");
    }
    let registry = crate::gui::browsing_context::BrowsingContexts::new(Arc::new(|_, _, _| {}));
    let binding = registry.reserve_tab(1, 1);
    let key = registry.info(binding.id).unwrap().origin_key;
    for kind in [vec![], vec![sites::INTERNAL.into()], vec![sites::FILE.into()], vec!["https://a.test".into()]] {
        let scope = Scope::new(kind.clone(), true);
        let creator = kind.first().cloned().unwrap_or(sites::OPAQUE.to_string());
        let go = |key: &str, creator: &str| {
            let mut msg = navigation("about:blank", opaque(key, creator));
            let ToContent::ContextNavigate { id, .. } = &mut msg else { unreachable!() };
            *id = binding.id;
            context_handoff_site(&scope, &msg, Some(&binding))
        };
        assert_eq!(go(&key, "https://b.test"), None, "{kind:?}");
        assert_eq!(go("opaque:9:9", "https://b.test").as_deref(), Some(sites::OPAQUE), "{kind:?}");
        assert_eq!(go("opaque:9:9", &creator).is_none(), scope.primary_url().is_some(), "{kind:?}");
    }
}

#[test]
fn a_script_address_runs_only_in_a_process_of_its_documents_site() {
    let script = |origin: Option<&str>| ToContent::ContextNavigate {
        id: 1, ticket: 1, request: Request::get(Url::parse_absolute("javascript:void(0)").unwrap()), replace: false, blank: None,
        javascript_origin: origin.map(str::to_string),
    };
    let scope = |keys: &[&str]| Scope::new(keys.iter().map(|k| k.to_string()).collect(), true);
    let refused = |scope: &Scope, origin| foreign_script(scope, &script(origin), None);
    let a = scope(&["https://a.test"]);
    assert!(!refused(&a, Some("https://a.test")));
    assert!(!refused(&a, Some("https://www.a.test:8443")));
    for origin in [None, Some("https://b.test"), Some("http://a.test"), Some("null"), Some("opaque:1:1")] {
        assert!(refused(&a, origin), "{origin:?}");
    }
    for origin in [None, Some("https://a.test"), Some("null"), Some("opaque:1:1")] {
        assert!(refused(&scope(&[sites::INTERNAL]), origin), "{origin:?}");
        assert!(refused(&scope(&[]), origin), "{origin:?}");
    }
    assert!(!foreign_script(&Scope::new(Vec::new(), false), &script(Some("https://a.test")), None));
    // An opaque origin is that of the document the window shows, or none here.
    let registry = crate::gui::browsing_context::BrowsingContexts::new(Arc::new(|_, _, _| {}));
    let binding = registry.reserve_tab(1, 1);
    let key = registry.info(binding.id).unwrap().origin_key;
    let to_window = |key: &str| {
        let ToContent::ContextNavigate { ticket, request, replace, blank, .. } = script(None) else { unreachable!() };
        ToContent::ContextNavigate { id: binding.id, ticket, request, replace, blank, javascript_origin: Some(key.to_string()) }
    };
    assert!(!foreign_script(&a, &to_window(&key), Some(&binding)));
    assert!(!foreign_script(&scope(&[]), &to_window(&key), Some(&binding)));
    assert!(foreign_script(&a, &to_window("opaque:9:9"), Some(&binding)));
    assert!(foreign_script(&scope(&[sites::INTERNAL]), &to_window(&key), Some(&binding)));
}

/// Drains the tab's inbox into the channel; on `Shutdown` (the handle was
/// dropped) closes the tab. When it was the last tab of the process, closes
/// the renderer, killing it if it does not exit; otherwise the process stays
/// for the others (which stops the scripts of a hung tab).
fn forward_loop(host: Arc<Host>, process: Arc<Process>, entry: Arc<TabEntry>, tab: u64, epoch: u64, rx: Receiver<Inbox>) {
    let mut shut = false;
    while let Ok(inbox) = rx.recv() {
        let (msg, handed_off) = match inbox {
            Inbox::Ui(msg) => (msg, false),
            Inbox::ContextHandoff(msg) => (msg, true),
            Inbox::Load { .. } | Inbox::Download(_) | Inbox::TilesReady | Inbox::Network => continue,
        };
        if matches!(&msg, ToContent::ContextNavigate { .. }) {
            if foreign_script(&process.scope(), &msg, entry.binding.as_ref()) {
                process.refuse("context navigation", "a script address for a document of another process");
                if let ToContent::ContextNavigate { id, ticket, .. } = msg {
                    if let Some(binding) = entry.binding.as_ref().filter(|binding| binding.id == id) { binding.acknowledge(ticket); }
                }
                continue;
            }
            if let Some(site) = context_handoff_site(&process.scope(), &msg, entry.binding.as_ref()) {
                if !handed_off {
                    (entry.sink)(tab, epoch, FromContent::ContextHandoff { site, command: msg });
                    continue;
                }
                // Opaque documents move even between opaque processes.
                if !sites::is_opaque(&site) || !process.key.as_deref().is_some_and(sites::is_opaque) {
                    process.refuse("context navigation", "replacement process lacks the target site");
                    if let ToContent::ContextNavigate { id, ticket, .. } = msg {
                        if let Some(binding) = entry.binding.as_ref().filter(|binding| binding.id == id) {
                            binding.acknowledge(ticket);
                        }
                    }
                    let load = lock(&entry.document).loads.seen();
                    (entry.sink)(tab, epoch, FromContent::Loading { load, phase: None });
                    continue;
                }
            }
        }
        let shutdown = matches!(msg, ToContent::Shutdown);
        if let ToContent::Settings(settings) = &msg {
            *lock(&entry.settings) = settings.clone();
            process.update_settings(settings);
        }
        if let Some(embedded) = &entry.embedded {
            embedded.note_sent(&msg);
        }
        if let ToContent::Navigate { request, .. } = &msg {
            if process.key.as_deref() == Some(sites::FILE) && request.url.scheme == "file" {
                process.selection.select(&request.url);
            }
        }
        {
            let mut document = lock(&entry.document);
            nav::note_sent(&entry, &msg);
            if msg.context_load() {
                if let Some(loads) = entry.binding.as_ref().and_then(|b| b.loads.as_ref()) {
                    loads.context_sent(document.loads.sent());
                }
            }
            document.sent(&msg);
        }
        match &msg {
            ToContent::Navigate { request, .. } | ToContent::ContextNavigate { request, .. } => entry.begin_navigation(&request.url),
            ToContent::LoadHtml { url, .. } => entry.begin_navigation(url),
            _ => {}
        }
        let msg = match msg {
            ToContent::Settings(settings) => ToContent::Settings(frame_gate::settings_for_site(settings, process.key.as_deref())),
            other => other,
        };
        if shutdown {
            process.leaving.begin(tab, epoch, &entry);
        }
        process.send(&ToRenderer::ToTab { tab, epoch, msg });
        if shutdown {
            shut = true;
            break;
        }
    }
    if !shut {
        process.leaving.begin(tab, epoch, &entry);
        process.send(&ToRenderer::ToTab { tab, epoch, msg: ToContent::Shutdown });
    }
    #[cfg(test)]
    if process.partition.is_some() { std::thread::sleep(Duration::from_millis(host.slow_leave.load(Ordering::SeqCst))); }
    let last = host.finish_tab(&process, tab, epoch);
    process.leaving.wait(tab, epoch);
    if !last {
        return;
    }
    end(&process);
}

#[cfg(all(unix, not(target_os = "android")))]
fn wait_for_exit(process: &Process) {
    let deadline = Instant::now() + EXIT_GRACE;
    while Instant::now() < deadline {
        if process.exited.load(Ordering::SeqCst) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // A hung renderer (not reading its socket, so the writer may be stuck
    // too): close our end and kill it.
    process.channel.shutdown();
    if let Some(child) = lock(&process.child).as_mut() {
        let _ = child.kill();
    }
}

fn reader_loop(process: Arc<Process>) {
    #[cfg(target_os = "android")]
    let mut rejected = false;
    loop {
        match process.channel.recv() {
            Ok(Some(message)) => {
                if !handle_message(&process, message) {
                    #[cfg(target_os = "android")]
                    { rejected = true; }
                    // A protocol violation: the renderer is not trusted any more.
                    #[cfg(windows)]
                    REJECTED_MESSAGES.fetch_add(1, Ordering::Relaxed);
                    break;
                }
            }
            Ok(None) | Err(_) => break,
        }
    }
    // No tab joins a dead process (the tabs it has now get the crash below).
    {
        let _tabs = lock(&process.tabs);
        process.closing.store(true, Ordering::SeqCst);
    }
    process.wake_streams();
    #[cfg(windows)]
    let _ = process.monitor.send(Lifecycle::Closing);
    // The process may still be referenced by network workers. Release its
    // transaction slots as soon as the last inbound RPC has been handled.
    process.storage.release_idb_transactions();
    process.leaving.channel_closed();
    let _ = process.out.send(None);
    if let Some(audio) = lock(&process.audio).take() {
        audio.close();
    }
    // The renderer ended or crashed: free every decoder it had.
    #[cfg(target_os = "android")]
    process.avc.close_all();
    process.channel.shutdown();
    #[cfg(target_os = "android")]
    lock(&process.child).take();
    #[cfg(all(unix, not(target_os = "android")))]
    let status = {
        let status = reap(&process);
        process.exited.store(true, Ordering::SeqCst);
        status
    };
    #[cfg(windows)]
    let status = lock(&process.status).recv_timeout(EXIT_GRACE).ok().flatten();
    if process.shutting_down.load(Ordering::SeqCst) {
        return;
    }
    #[cfg(target_os = "android")]
    let reason = if lock(&process.sandbox).is_none() {
        super::recovery::START
    } else if rejected {
        super::recovery::PROTOCOL
    } else if crate::lab::isolated_browser() {
        super::recovery::exit_label(super::child::exit_reason(process.pid))
    } else {
        super::recovery::DISCONNECTED
    }.to_owned();
    #[cfg(not(target_os = "android"))]
    let reason = match status {
        Some(status) => format!("renderer process {}", describe_exit(status)),
        None => "renderer process ended".to_string(),
    };
    let tabs: Vec<_> = lock(&process.tabs).iter().map(|(k, v)| (*k, v.clone())).collect();
    for ((tab, epoch), entry) in tabs {
        if let Some(binding) = &entry.binding {
            binding.renderer_gone();
        }
        entry.busy.store(0, Ordering::Relaxed);
        if !entry.crashed.swap(true, Ordering::SeqCst) {
            (entry.sink)(tab, epoch, FromContent::Crashed(reason.clone()));
        }
    }
}

/// Waits for the child to exit, killing it after [`EXIT_GRACE`].
#[cfg(all(unix, not(target_os = "android")))]
fn reap(process: &Process) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + EXIT_GRACE;
    let mut killed = false;
    loop {
        {
            let mut guard = lock(&process.child);
            let child = guard.as_mut()?;
            match child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => {
                    if !killed && Instant::now() >= deadline {
                        let _ = child.kill();
                        killed = true;
                    }
                }
                Err(_) => return None,
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The parent already verified the suspended process before resuming it.
/// On Windows also require the child's matching startup report before
/// the first broker operation. Never treat a progress message as readiness.
#[cfg(windows)]
fn valid_startup_message(ready: bool, message: &ToBrowser) -> bool {
    match message {
        ToBrowser::Sandbox { layers } => !ready && layers.iter().map(String::as_str).eq(super::child::WINDOWS_LAYERS),
        _ => ready,
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_requires_one_complete_startup_report_before_serving_requests() {
    let report = |layers: &[&str]| ToBrowser::Sandbox { layers: layers.iter().map(|s| s.to_string()).collect() };
    let expected = super::child::WINDOWS_LAYERS;
    let request = ToBrowser::NetCancel { id: 1 };
    assert!(!valid_startup_message(false, &request));
    assert!(!valid_startup_message(false, &report(&[])));
    assert!(!valid_startup_message(false, &report(&expected[..3])));
    assert!(!valid_startup_message(false, &report(&["job"; 4])));
    assert!(valid_startup_message(false, &report(&expected)));
    assert!(!valid_startup_message(true, &report(&expected)));
    assert!(valid_startup_message(true, &request));
}

/// Handles one message; false on a protocol violation.
fn handle_message(process: &Arc<Process>, message: Message) -> bool {
    #[cfg(target_os = "macos")]
    if message.kind == super::protocol::KIND_PIXEL_CHUNK {
        if !message.fds.is_empty() { return false; }
        let Ok(chunk) = super::protocol::PixelChunk::from_payload(&message.payload) else { return false };
        let route = chunk.route;
        let Some(entry) = process.entry(route.tab, route.epoch) else { return true };
        let total = chunk.total as usize;
        let offset = chunk.offset as usize;
        return match route.kind {
            BUFFER_FRAME if route.stream == 0 => lock(&entry.buffers).iter_mut()
                .find(|(id, _)| *id == route.buffer)
                .is_some_and(|(_, grant)| grant.push(total, offset, chunk.data)),
            super::protocol::BUFFER_TILES if route.stream == 0 => lock(&entry.tile_credits).iter_mut()
                .find(|(id, _)| *id == route.buffer)
                .is_some_and(|(_, grant)| grant.push(total, offset, chunk.data)),
            BUFFER_VIDEO => entry.videos.push_chunk(route.stream, route.buffer, total, offset, chunk.data),
            _ => false,
        };
    }
    if message.kind != KIND_TO_BROWSER {
        return false;
    }
    #[cfg(target_os = "macos")]
    let Ok(decoded) = ToBrowser::from_renderer_payload(&message.payload) else { return false };
    #[cfg(any(target_os = "linux", target_os = "android", windows))]
    let Ok(decoded) = from_bytes::<ToBrowser>(&message.payload) else { return false };
    let fds = message.fds;
    #[cfg(target_os = "android")]
    if !fds.is_empty() || (lock(&process.sandbox).is_none() && !matches!(&decoded, ToBrowser::Sandbox { .. })) {
        return false;
    }
    #[cfg(windows)]
    if !fds.is_empty() || !valid_startup_message(lock(&process.sandbox).is_some(), &decoded) {
        return false;
    }
    match decoded {
        ToBrowser::FromTab { tab, epoch, mut msg } => {
            if !fds.is_empty() {
                return false;
            }
            let Some(entry) = process.entry(tab, epoch) else { return true };
            if !frame_gate::renderer_event_allowed(&msg) {
                process.refuse("navigation", "renderer cannot report a browser handoff");
                return false;
            }
            // The browser's record, not the renderer's word, says who asks for
            // a load and where the document is.
            let scope = process.scope();
            // Check before consuming a request or changing the document, even
            // when the UI has yet to read its own copy of the message.
            if msg.reports_load() && !lock(&entry.document).accept_load(&msg) { return true; }
            if let FromContent::Redirected { url, referrer_policy, .. } = &msg {
                let Some(request) = nav::redirected(&entry, url, *referrer_policy, &scope) else {
                    process.refuse("redirect", "not of the navigation in flight");
                    return true;
                };
                (entry.sink)(tab, epoch, request);
                return true;
            }
            match &mut msg {
                FromContent::Navigate { request, .. } | FromContent::OpenTab(request) | FromContent::NavigateTop(request) => {
                    let mut rebuilt = match &entry.embedded {
                        Some(_) => lock(&entry.document).rebuild_frame(request, &scope),
                        None => lock(&entry.document).rebuild(request, &scope),
                    };
                    rebuilt.dest = rabbithole_engine::net::Destination::Document;
                    *request = rebuilt;
                }
                FromContent::Committed { url, source, opaque, .. } => {
                    let mut document = lock(&entry.document);
                    if let Some(frame) = &entry.embedded {
                        document.committed_embedded(url, frame.origin_sandboxed() || *opaque);
                        *opaque = document.opaque;
                    } else if let Some(known) = document.commit(url, *opaque, &scope) {
                        *source = known;
                        *opaque = document.opaque;
                    } else {
                        process.refuse("commit", "an address the tab was not given");
                        return true;
                    }
                }
                FromContent::UrlChanged { url, .. } | FromContent::HistoryTraversed { url, .. } => {
                    if !lock(&entry.document).moved(url, &scope) {
                        process.refuse("same-document address", "another origin");
                        return true;
                    }
                }
                _ => {}
            }
            if let (Some(embedded), FromContent::Committed { url, .. }) = (&entry.embedded, &msg) {
                if !embedded.take_commit(url) {
                    process.refuse("embedded navigation", "unapproved commit");
                    return false;
                }
            }
            // A frame that goes to another program stays where it is, and asks
            // as it would for a tab.
            if entry.embedded.is_some() {
                msg = match msg {
                    FromContent::Navigate { request, .. } if crate::gui::app_links::taken(&request.url) => FromContent::OpenTab(request),
                    other => other,
                };
            }
            // A frame opens a tab only for input it was just sent, one each.
            if entry.embedded.is_some() && matches!(msg, FromContent::OpenTab(_)) && !lock(&entry.document).take_tab_input() {
                if let FromContent::OpenTab(request) = msg {
                    if lock(&entry.document).may_note_blocked() { (entry.sink)(tab, epoch, FromContent::PopupBlocked(Some(request))); }
                }
                return true;
            }
            if let FromContent::Committed { url, opaque, .. } = &msg {
                let initial_blank = entry.binding.as_ref().is_some_and(|binding| binding.initial_blank);
                let keep_network = entry.embedded.is_some() || lock(&entry.policy).commit(url, initial_blank);
                let answer = lock(&entry.document).end_worker_answer();
                if !keep_network || *opaque {
                    let policy = lock(&entry.policy).sender().header;
                    if let Some(network) = &lock(&entry.loader).fetcher.local_network {
                        if !keep_network {
                            // No response of the browser's is this document: a
                            // service worker of its site made or passed it on.
                            if url.is_http() && (!scope.restrict || scope.hosts(url)) {
                                crate::gui::local_network::delivered_by_worker(network, url, answer, policy);
                            } else if url.scheme == "file" && scope.restrict && policy::allow_file(&scope) {
                                network.delivered_file();
                            } else {
                                network.forget_document();
                            }
                        }
                        if *opaque { network.make_opaque(); }
                    }
                }
            }
            match msg {
                FromContent::RemoteFrames(mut snapshot) => {
                    // Who sent it, from the browser's records only.
                    snapshot.sender = match &entry.embedded {
                        Some(embedded) => embedded.sender(),
                        None => lock(&entry.policy).sender(),
                    };
                    (entry.sink)(tab, epoch, FromContent::RemoteFrames(snapshot));
                }
                FromContent::Frame(mut frame) => {
                    if sane(&frame) {
                        lock(&entry.unders).fill(&mut frame.unders);
                        #[cfg(target_os = "android")]
                        if !process.first_frame.swap(true, Ordering::Relaxed) {
                            log::info!("isolation id={} tab={tab} epoch={epoch} first inline frame", process.pid);
                        }
                        (entry.sink)(tab, epoch, FromContent::Frame(frame));
                    }
                }
                FromContent::State(mut state) => {
                    // The blocker runs here: the count is the browser's.
                    state.blocked = entry.blocked_here();
                    // So is the permission of an embedded document to cover
                    // the screen: its renderer only asks.
                    if entry.embedded.as_ref().is_some_and(|embedded| !embedded.may_fullscreen()) {
                        state.fullscreen = false;
                        state.orientation = Default::default();
                        state.keyboard_lock = false;
                    }
                    *lock(&entry.last_state) = state;
                    (entry.sink)(tab, epoch, FromContent::State(state));
                }
                FromContent::Crashed(text) => {
                    if !entry.crashed.swap(true, Ordering::SeqCst) {
                        // Worker input must not select a system diagnosis.
                        #[cfg(target_os = "android")]
                        let text = { drop(text); super::recovery::WORKER.to_owned() };
                        (entry.sink)(tab, epoch, FromContent::Crashed(text));
                    }
                }
                FromContent::OpenContext(_) | FromContent::FocusContext(_) | FromContent::CloseContext(_) => {
                    // WindowHost RPCs authorize these actions in the browser.
                    return false;
                }
                other => (entry.sink)(tab, epoch, other),
            }
        }
        ToBrowser::Frame { tab, epoch, buffer, buffer_len, meta } => {
            if !fds.is_empty() {
                return false;
            }
            let Some(entry) = process.entry(tab, epoch) else { return true };
            let Ok(len) = usize::try_from(buffer_len) else { return false };
            // Only a buffer the browser granted to this very tab: another
            // tab's id, a freed one and an invented one are all violations.
            let out = process.out.clone();
            let release = move || {
                let _ = out.send(Some(to_bytes(&ToRenderer::Release { tab, epoch, buffer })));
            };
            #[cfg(any(target_os = "linux", target_os = "android", windows))]
            let lease = {
                let mapped = match lock(&entry.buffers).iter().find(|(id, _)| *id == buffer) {
                    Some((_, buf)) => buf.clone(),
                    None => return false,
                };
                if len > mapped.len() { return false; }
                #[cfg(target_os = "linux")]
                { Arc::new(Lease { buf: mapped, release: Box::new(release) }) }
                #[cfg(any(windows, target_os = "android"))]
                {
                    let Some(image) = mapped.snapshot(len, &process.snapshots) else { return false };
                    Arc::new(super::media::DisplayLease::new(image, Arc::new(release)))
                }
            };
            #[cfg(target_os = "macos")]
            let lease = {
                let mut slots = lock(&entry.buffers);
                let Some((_, grant)) = slots.iter_mut().find(|(id, _)| *id == buffer) else { return false };
                let Some(image) = grant.finish(len) else { return false };
                Arc::new(super::media::DisplayLease::new(image, Arc::new(release)))
            };
            let mut reader = Reader::new(&meta);
            let frame = decode_frame_with(&mut reader, |width, height| {
                let pixels = (width as usize).checked_mul(height as usize)?;
                #[cfg(target_os = "macos")]
                if pixels.checked_mul(4)? != len { return None; }
                #[cfg(any(windows, target_os = "android"))]
                if pixels.checked_mul(4)? > len { return None; }
                Some(Arc::new(Pixels { width, height, data: PixelData::shared(lease.clone(), pixels) }))
            });
            // After the frame: whether it shows a video, and where.
            let video = match reader.u8() {
                Ok(0) => Ok(None),
                Ok(1) => VideoInfo::decode(&mut reader).map(Some),
                _ => Err(WireError::Invalid("video flag")),
            };
            // On any failure the lease is dropped, which releases the buffer.
            if let (Ok(mut frame), Ok(video)) = (frame, video) {
                if reader.is_empty() && sane(&frame) {
                    #[cfg(target_os = "android")]
                    if !process.first_frame.swap(true, Ordering::Relaxed) {
                        log::info!("isolation id={} tab={tab} epoch={epoch} first shared frame grant={buffer} bytes={len}", process.pid);
                    }
                    lock(&entry.unders).fill(&mut frame.unders);
                    frame.video = video.into_iter().map(|info| VideoLayer::remote(info.plane, info.size, entry.videos.get_or_create(info.stream).remote.clone())).collect();
                    (entry.sink)(tab, epoch, FromContent::Frame(frame));
                }
            }
        }
        ToBrowser::UnderPiece { tab, epoch, stamp, pixels } => {
            if !fds.is_empty() { return false; }
            if let Some(entry) = process.entry(tab, epoch) { lock(&entry.unders).put(stamp, pixels); }
        }
        ToBrowser::TileFrame { tab, epoch, meta } => {
            if !fds.is_empty() {
                return false;
            }
            // (every platform with a renderer process has a tile wire)
            {
                let Some(entry) = process.entry(tab, epoch) else { return true };
                return on_tile_frame(process, &entry, tab, epoch, &meta);
            }
        }
        ToBrowser::VideoPicture { tab, epoch, stream, buffer, buffer_len, width, height, seq: _ } => {
            if !fds.is_empty() {
                return false;
            }
            let Some(entry) = process.entry(tab, epoch) else { return true };
            let Ok(len) = usize::try_from(buffer_len) else { return false };
            if !video_size_ok(width, height) || len > MAX_VIDEO_BYTES || len < width as usize * height as usize * 4 {
                return false;
            }
            let rx = entry.videos.get_or_create(stream);
            let out = process.out.clone();
            let release: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                let _ = out.send(Some(to_bytes(&ToRenderer::VideoRelease { tab, epoch, stream, buffer })));
            });
            match rx.receive(buffer, len, (width, height), release, #[cfg(any(windows, target_os = "android"))] &process.snapshots) {
                Ok(true) => (entry.sink)(tab, epoch, FromContent::VideoReady),
                Ok(false) => {}
                Err(()) => return false,
            }
        }
        ToBrowser::AllocBuffer { id, tab, epoch, kind, stream, len } => {
            if !fds.is_empty() {
                return false;
            }
            let Ok(len) = usize::try_from(len) else { return false };
            return grant_buffer(process, id, tab, epoch, kind, stream, len);
        }
        ToBrowser::FreeBuffer { tab, epoch, kind, stream, buffer } => {
            if !fds.is_empty() {
                return false;
            }
            let Some(entry) = process.entry(tab, epoch) else { return true };
            match kind {
                BUFFER_FRAME => lock(&entry.buffers).retain(|(id, _)| *id != buffer),
                BUFFER_VIDEO => entry.videos.free(stream, buffer),
                #[cfg(any(target_os = "linux", target_os = "android", windows))]
                super::protocol::BUFFER_TILES => lock(&entry.tiles).remove_grant(buffer),
                #[cfg(target_os = "macos")]
                super::protocol::BUFFER_TILES => lock(&entry.tile_credits).retain(|(id, _)| *id != buffer),
                _ => return false,
            }
        }
        ToBrowser::Avc(request) => {
            // Only the isolated Android renderer uses the browser's decoder.
            #[cfg(target_os = "android")]
            return process.avc.handle(request, |tab, epoch| process.entry(tab, epoch).is_some());
            #[cfg(not(target_os = "android"))]
            {
                let _ = request;
                return false;
            }
        }
        ToBrowser::GpuOpen { id, lost } => {
            #[cfg(target_os = "android")]
            {
                if !fds.is_empty() || !process.webgl_gpu {
                    return false;
                }
                let fd = super::gpu_process::open(process.pid, process.key.as_deref().unwrap_or_default(), lost);
                send_granted(process, id, 0, fd);
            }
            // Nobody else is told that it may ask.
            #[cfg(not(target_os = "android"))]
            {
                let _ = (id, lost);
                return false;
            }
        }
        ToBrowser::FontOpen { id, file } => {
            if !fds.is_empty() {
                return false;
            }
            // `file` indexes the catalog the browser sent; anything else gets
            // no descriptor. The renderer never names a path.
            send_granted(process, id, 0, fonts::open(file));
        }
        ToBrowser::AudioData { stream, samples } => {
            let current = lock(&process.audio).clone();
            if let Some(audio) = current.filter(|a| a.id == stream) {
                if !audio.push(samples) {
                    process.refuse("audio data", "more than the queue holds, or not whole frames");
                    return false;
                }
            }
        }
        ToBrowser::Stats { seq, at_ms, cpu_ms, memory_kb, memory_is_rss, read_us } => {
            // Only asked for by the overlay; an answer out of turn is dropped.
            let mut stats = lock(&process.overlay);
            if seq > stats.seq || stats.seq == 0 {
                let now = Instant::now();
                stats.seq = seq;
                let mem = memory_kb.map(|kb| (kb, if memory_is_rss { MemKind::Rss } else { MemKind::Pss }));
                stats.reading = Some((Reading { at_ms, cpu_ms, mem_kb: mem, read_us }, now));
                if mem.is_some() {
                    stats.memory = mem.map(|m| (m, now));
                }
            }
        }
        ToBrowser::Unloaded { tab, epoch } => process.leaving.end(tab, epoch),
        ToBrowser::Busy { tab, epoch, since_ms_ago } => {
            if let Some(entry) = process.entry(tab, epoch) {
                let since = since_ms_ago.map_or(0, |ago| now_ms().saturating_sub(ago).max(1));
                entry.busy.store(since, Ordering::Relaxed);
                // (The bar is the tab's, not of a frame in it.)
                if crate::gui::content::hang::hangs(since) && entry.embedded.is_none() {
                    (entry.sink)(tab, epoch, FromContent::Hanging);
                }
            }
        }
        ToBrowser::Call { id, tab, epoch, call } => {
            // Audio belongs to the process, not to a tab.
            match &call {
                RpcCall::AudioOpen => {
                    let mut audio = lock(&process.audio);
                    // (Read under the lock: see `Host::finish_tab`.)
                    if process.closing.load(Ordering::SeqCst) {
                        drop(audio);
                        process.send(&ToRenderer::Reply { id, payload: RpcReply::Audio(Err("the tab is closed".into())) });
                        return true;
                    }
                    let new = open_audio(process.out.clone(), id);
                    if let Some(old) = audio.replace(new) {
                        old.close();
                    }
                    return true;
                }
                RpcCall::AudioClose { stream } => {
                    let mut audio = lock(&process.audio);
                    if audio.as_ref().is_some_and(|a| a.id == *stream) {
                        if let Some(old) = audio.take() {
                            old.close();
                        }
                    }
                    return true;
                }
                _ => {}
            }
            if let RpcCall::ReadFile { url } = call {
                if id != 0 {
                    start_file_read(process, id, url);
                }
                return true;
            }
            let reply = run_call(process, tab, epoch, call);
            if id != 0 {
                process.send(&ToRenderer::Reply { id, payload: reply });
            }
        }
        ToBrowser::NetTab { id, tab, epoch, restrictions } => {
            // Bounded: ids that never start are only remembered up to a cap.
            let mut tabs = lock(&process.net_tabs);
            if tabs.len() < 4 * MAX_STREAMS {
                tabs.insert(id, (tab, epoch, restrictions));
            }
        }
        ToBrowser::Preconnect { tab, epoch, url, initiator, restrictions } => preconnect(process, tab, epoch, url, initiator, restrictions),
        ToBrowser::NetStart { id, req, cancellable, has_redirect_check } => start_net(process, id, req, cancellable, has_redirect_check, None),
        ToBrowser::NetStartNav { id, tab, epoch, req, cancellable, has_redirect_check } => start_net(process, id, req, cancellable, has_redirect_check, Some((tab, epoch))),
        ToBrowser::NetAck { id, bytes } => {
            if let Some(stream) = process.stream(id) {
                let mut state = lock(&stream.state);
                state.outstanding = state.outstanding.saturating_sub(bytes as usize);
                drop(state);
                stream.cv.notify_all();
            }
        }
        ToBrowser::NetCancel { id } | ToBrowser::WsClose { id } => {
            if let Some(stream) = process.stream(id) {
                stream.cancel();
            }
        }
        ToBrowser::RedirectCheckReply { id, allow } => {
            if let Some(stream) = process.stream(id) {
                lock(&stream.state).redirect = Some(allow);
                stream.cv.notify_all();
            }
        }
        ToBrowser::WsConnect { id, url, protocols, initiator } => start_websocket(process, id, url, protocols, initiator),
        ToBrowser::WsData { id, bytes } => {
            let Some(stream) = process.stream(id) else { return true };
            // Not open yet, or closed: nothing to write to.
            let Some(tx) = lock(&stream.ws_tx).clone() else { return true };
            let queued = stream.ws_queued.fetch_add(bytes.len(), Ordering::SeqCst) + bytes.len();
            if bytes.len() > policy::MAX_WS_MESSAGE || queued > MAX_WS_QUEUE {
                process.refuse("websocket data", "message or backlog too large");
                stream.cancel();
            } else if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = tx.try_send(bytes) {
                stream.cancel();
            }
        }
        ToBrowser::Download { tab, epoch, request } => {
            if let Some(entry) = process.entry(tab, epoch) {
                let mut checked = lock(&entry.document).rebuild(&request, &process.scope());
                checked.dest = request.dest;
                start_download(process, &entry, tab, epoch, checked);
            }
        }
        ToBrowser::Sandbox { layers } => {
            // Once per process; layer names are short and few.
            let mut slot = lock(&process.sandbox);
            if slot.is_some() || layers.len() > 8 || layers.iter().any(|l| l.len() > 32) {
                return false;
            }
            #[cfg(target_os = "android")]
            {
                if layers != [super::child::SANDBOX] { return false; }
                let child = lock(&process.child);
                let Some(child) = child.as_ref() else { return false };
                if !child.ready() { return false; }
            }
            *slot = Some(layers);
            #[cfg(windows)]
            let _ = process.monitor.send(Lifecycle::Ready);
        }
        ToBrowser::TestReport { lines } => {
            #[cfg(test)]
            {
                let mut reports = lock(&process.reports);
                if reports.len() < 64 {
                    reports.extend(lines.into_iter().take(64).map(|l| l.chars().take(512).collect::<String>()));
                }
            }
            #[cfg(not(test))]
            let _ = lines;
        }
    }
    true
}

/// Answers `AllocBuffer` / `FontOpen` `id`: the descriptor is attached when
/// granted. Sent from the reader thread (not through the writer queue, which
/// carries no descriptors); the channel serializes concurrent senders.
fn send_granted(process: &Process, id: u64, buffer: u32, fd: Option<super::OwnedFd>) {
    #[cfg(unix)]
    use std::os::fd::AsFd;
    #[cfg(windows)]
    use std::os::windows::io::AsHandle;
    let payload = to_bytes(&ToRenderer::Granted { id, buffer: if fd.is_some() { buffer } else { 0 } });
    #[cfg(windows)]
    let fds: Vec<_> = fd.iter().map(|fd| fd.as_handle()).collect();
    #[cfg(unix)]
    let fds: Vec<_> = fd.iter().map(|fd| fd.as_fd()).collect();
    // A dead renderer is noticed by the reader.
    let _ = process.channel.send(KIND_TO_RENDERER, &payload, &fds);
}

/// `AllocBuffer`: create the buffer here (the browser sizes and seals it),
/// keep a read-only mapping and hand the renderer the descriptor. False: a
/// protocol violation (bad kind or size, more buffers than the renderer's
/// pools hold); an exhausted byte quota or a vanished tab is a refusal (the
/// renderer paints inline).
#[cfg(any(target_os = "linux", target_os = "android", windows))]
fn grant_buffer(process: &Arc<Process>, id: u64, tab: u64, epoch: u64, kind: u8, stream: u32, len: usize) -> bool {
    let Some(entry) = process.entry(tab, epoch) else {
        send_granted(process, id, 0, None);
        return true;
    };
    match kind {
        BUFFER_FRAME => {
            if len == 0 || len % 4 != 0 || len > MAX_FRAME_BUFFER {
                return false;
            }
            #[cfg(target_os = "android")]
            if len > 32 << 20 {
                send_granted(process, id, 0, None);
                return true;
            }
            if lock(&entry.buffers).len() >= MAX_MAPPED {
                return false;
            }
            let entries: Vec<_> = lock(&process.tabs).values().cloned().collect();
            let held: usize = entries.iter().map(|e| held_bytes(e)).sum();
            if held.saturating_add(len) > MAX_FRAME_PROCESS_BYTES {
                send_granted(process, id, 0, None);
                return true;
            }
            let granted = SharedBuffer::create_for_peer(len).ok().and_then(|buf| {
                let fd = buf.fd().try_clone_to_owned().ok()?;
                Some((buf, fd))
            });
            match granted {
                Some((buf, fd)) => {
                    let buffer = next_buffer_id();
                    lock(&entry.buffers).push((buffer, Arc::new(buf)));
                    send_granted(process, id, buffer, Some(fd));
                }
                None => send_granted(process, id, 0, None),
            }
            true
        }
        #[cfg(any(target_os = "linux", target_os = "android", windows))]
        super::protocol::BUFFER_TILES => {
            use super::tile_pool::{GRANT_BYTES, MAX_GRANTS};
            // Whole pools of the size the renderer's pool asks for, no more of them than a tab may hold.
            if len != GRANT_BYTES || stream != 0 || lock(&entry.tiles).grants() >= MAX_GRANTS {
                return false;
            }
            let entries: Vec<_> = lock(&process.tabs).values().cloned().collect();
            let held: usize = entries.iter().map(|e| held_bytes(e)).sum();
            if held.saturating_add(len) > MAX_FRAME_PROCESS_BYTES {
                send_granted(process, id, 0, None);
                return true;
            }
            let granted = SharedBuffer::create_for_peer(len).ok().and_then(|buf| {
                let fd = buf.fd().try_clone_to_owned().ok()?;
                Some((buf, fd))
            });
            match granted {
                Some((buf, fd)) => {
                    let buffer = next_buffer_id();
                    {
                        let mut tiles = lock(&entry.tiles);
                        // The renderer's memory is never shown directly: changed tiles are
                        // copied out, counted with the process's other copies.
                        #[cfg(any(target_os = "android", windows))]
                        {
                            let (used, limit) = process.snapshots.shared();
                            tiles.copy_into(super::tile_pool::TileMem::new(used, limit));
                        }
                        tiles.add_grant(buffer, Arc::new(buf));
                    }
                    send_granted(process, id, buffer, Some(fd));
                }
                None => send_granted(process, id, 0, None),
            }
            true
        }
        BUFFER_VIDEO => match entry.videos.get_or_create(stream).grant(&process.video_bytes, len) {
            Ok(Some((buffer, fd))) => {
                send_granted(process, id, buffer, Some(fd));
                true
            }
            Ok(None) => {
                send_granted(process, id, 0, None);
                true
            }
            Err(()) => false,
        },
        _ => false,
    }
}

/// A macOS credit names browser-owned storage. Image grants carry no
/// descriptor; font descriptors still use the separate FontOpen response.
#[cfg(target_os = "macos")]
fn grant_buffer(process: &Arc<Process>, id: u64, tab: u64, epoch: u64, kind: u8, stream: u32, len: usize) -> bool {
    let buffer = if let Some(entry) = process.entry(tab, epoch) {
        match kind {
            BUFFER_FRAME if stream == 0 => {
                if len == 0 || len % 4 != 0 || len > MAX_FRAME_BUFFER { return false; }
                let mut slots = lock(&entry.buffers);
                if slots.len() >= MAX_MAPPED { return false; }
                ChunkGrant::new(&process.frame_bytes, len).map(|grant| {
                    let buffer = next_buffer_id();
                    slots.push((buffer, grant));
                    buffer
                })
            }
            super::protocol::BUFFER_TILES if stream == 0 => {
                use super::tile_pool::{GRANT_BYTES, MAX_GRANTS};
                // Whole credits of the size the renderer's tile credits ask for.
                let mut credits = lock(&entry.tile_credits);
                if len != GRANT_BYTES || credits.len() >= MAX_GRANTS { return false; }
                ChunkGrant::new(&process.frame_bytes, len).map(|grant| {
                    let buffer = next_buffer_id();
                    credits.push((buffer, grant));
                    buffer
                })
            }
            BUFFER_VIDEO => match entry.videos.get_or_create(stream).grant_credit(&process.video_bytes, len) {
                Ok(buffer) => buffer,
                Err(()) => return false,
            },
            _ => return false,
        }
    } else {
        None
    };
    let reply = to_bytes(&ToRenderer::Granted { id, buffer: buffer.unwrap_or(0) });
    let _ = process.channel.send(KIND_TO_RENDERER, &reply, &[]);
    true
}

/// Bytes of shared buffers (frames, tiles) the tab holds.
#[cfg(any(target_os = "linux", target_os = "android", windows))]
fn held_bytes(e: &TabEntry) -> usize {
    let frames: usize = lock(&e.buffers).iter().map(|(_, b)| b.len()).sum();
    #[cfg(any(target_os = "linux", target_os = "android", windows))]
    let frames = frames + lock(&e.tiles).bytes();
    frames
}

/// A tile frame: the frame without pixels, the video, the tiles. False: the
/// renderer broke the protocol. A frame the browser cannot show for a benign
/// reason (a tile it does not hold) is shown without that tile and the
/// renderer is asked to send everything again.
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", windows))]
fn on_tile_frame(process: &Arc<Process>, entry: &Arc<TabEntry>, tab: u64, epoch: u64, meta: &[u8]) -> bool {
    use super::codec::decode_tiles;
    let mut reader = Reader::new(meta);
    let frame = decode_frame_with(&mut reader, |width, height| (width == 0 && height == 0).then(|| Arc::new(Pixels::default())));
    let video = match reader.u8() {
        Ok(0) => Ok(None),
        Ok(1) => VideoInfo::decode(&mut reader).map(Some),
        _ => Err(WireError::Invalid("video flag")),
    };
    let (Ok(mut frame), Ok(video), Ok((tree, wire))) = (frame, video, decode_tiles(&mut reader)) else { return false };
    if !reader.is_empty() || !sane(&frame) {
        return false;
    }
    // A document that reads what is below it is sent opaque: over other pixels it would read theirs.
    if frame.backdrop != crate::gui::content::Backdrop::Opaque && tree.layers.iter().any(|l| l.backdrop.is_some()) {
        return false;
    }
    #[cfg(not(target_os = "macos"))]
    let applied = {
        let out = process.out.clone();
        let release: super::tile_pool::Release = Arc::new(move |buffer, slots| {
            let _ = out.send(Some(to_bytes(&ToRenderer::ReleaseTiles { tab, epoch, buffer, slots: slots.to_vec() })));
        });
        lock(&entry.tiles).apply(Arc::new(tree), &wire, &release)
    };
    // macOS: the changed tiles were streamed into credits (one, more for a burst). Copy them out and give them back.
    #[cfg(target_os = "macos")]
    let applied = {
        let Some(named) = super::tile_pool::named_slots(&wire) else { return false };
        let mut images = Vec::with_capacity(named.len());
        for (credit, count) in named {
            let mut credits = lock(&entry.tile_credits);
            let Some((_, grant)) = credits.iter_mut().find(|(id, _)| *id == credit) else { return false };
            let Some(image) = grant.finish(count * crate::gui::content::tiles::TILE_BYTES) else { return false };
            images.push((credit, image));
        }
        let parts: Vec<(u32, &[u32])> = images.iter().map(|(id, image)| (*id, image.as_slice())).collect();
        let applied = lock(&entry.tiles).apply_image(Arc::new(tree), &wire, &parts);
        // The credits are the renderer's again: the tiles are copies.
        for (credit, image) in images {
            drop(image);
            let _ = process.out.send(Some(to_bytes(&ToRenderer::Release { tab, epoch, buffer: credit })));
        }
        applied
    };
    let Ok((tiles, resync)) = applied else { return false };
    if resync {
        let _ = process.out.send(Some(to_bytes(&ToRenderer::ResyncTiles { tab, epoch })));
    }
    frame.tiles = Some(tiles);
    lock(&entry.unders).fill(&mut frame.unders);
    frame.video = video.into_iter().map(|info| VideoLayer::remote(info.plane, info.size, entry.videos.get_or_create(info.stream).remote.clone())).collect();
    (entry.sink)(tab, epoch, FromContent::Frame(frame));
    true
}

/// Is every number of the frame usable? (The renderer is not trusted.)
fn sane(frame: &Frame) -> bool {
    let finite = |(a, b): (f32, f32)| a.is_finite() && b.is_finite();
    crate::gui::content::tiles::SCALES.contains(&frame.scale)
        && finite(frame.origin)
        && finite(frame.scroll)
        && finite(frame.content)
        && frame.scroll_containers.iter().all(|(r, ..)| r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite())
        && frame.blocked_buttons.len() <= 64
        && frame.blocked_buttons.iter().all(|(r, _)| r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite())
}

/// Save a download the renderer asked for, with the browser's own loader and
/// download settings.
fn start_download(process: &Process, entry: &TabEntry, tab: u64, epoch: u64, request: Request) {
    if process.partition.is_some() {
        return;
    }
    if !matches!(request.url.scheme.as_str(), "http" | "https" | "data") {
        return;
    }
    let settings = lock(&entry.settings).clone();
    let prefs = DownloadPrefs { dir: settings.download_dir, ask: settings.ask_download, next_id: entry.next_download_id.clone() };
    let sink = entry.sink.clone();
    let loader = lock(&entry.loader).clone();
    // Keep a renderer's HTTP downloads subject to the
    // same request and credential restrictions as its other network traffic.
    let (loader, request) = if request.url.is_http() {
        let mut plan = match policy::plan_net(request, &process.scope()) {
            Ok(plan) => plan,
            Err(reason) => {
                process.refuse("download", reason.0);
                return;
            }
        };
        if frame_gate::clean_transport(&mut plan).is_err() {
            process.refuse("download", "bad transport request");
            return;
        }
        let mut loader = loader;
        // A renderer's download is never a user-typed navigation.
        loader.fetcher.framed = true;
        if !plan.credentials {
            loader.fetcher.cookies = None;
            loader.fetcher.cookie_broker = None;
            loader.fetcher.auth = Arc::default();
        }
        (loader, plan.request)
    } else {
        (loader, request)
    };
    loader::spawn_download(loader, request, prefs, move |d| sink(tab, epoch, FromContent::Download(d)));
}

// ----------------------------------------------------------------- streams

/// Run `f` on a named thread; false when the thread could not start.
fn spawn_stream_thread(name: String, f: impl FnOnce() + Send + 'static) -> bool {
    std::thread::Builder::new().name(name).spawn(f).is_ok()
}

/// `Preconnect`: the checks of a subresource request of that document, then
/// the connection alone (the fetcher starts its own thread).
fn preconnect(process: &Arc<Process>, tab: u64, epoch: u64, url: Url, initiator: Initiator, restrictions: NetworkRestrictions) {
    let Some(entry) = process.entry(tab, epoch) else { return };
    if !lock(&entry.preconnects).allow(Instant::now()) {
        return;
    }
    let req = Request::get(url.without_fragment()).with_dest(rabbithole_engine::net::Destination::Empty).from_client(initiator);
    let mut plan = match policy::plan_net(req, &process.scope()) {
        Ok(plan) => plan,
        Err(policy::Refusal(why)) => return process.refuse("network", why),
    };
    if frame_gate::Boundary::install(process.scope(), &mut plan, false).is_err() {
        return process.refuse("network", "preconnect refused");
    }
    if !process.take_slot_below(PRECONNECT_SLOTS) {
        return;
    }
    let slot = HeldSlot(process.clone());
    let tab = TabEntryRef { entry, tab, epoch, restrictions };
    let fetcher = process.fetcher_for(Some(&tab), plan.credentials);
    (LocalNetworkBroker { fetcher }).preconnect_holding(&plan.request.url, plan.request.client(), Box::new(slot));
}

/// `NetStart`: run the request on a thread of its own and stream the answer.
/// `nav`: the tab whose top-level navigation this is (`NetStartNav`).
fn start_net(process: &Arc<Process>, id: u64, req: Request, cancellable: bool, has_check: bool, nav: Option<(u64, u64)>) {
    #[cfg(target_os = "android")]
    if crate::lab::fixture(&req.url) && nav.is_some() {
        log::info!("isolation id={} broker request {id} for lab site={} navigation={nav:?}", process.pid, req.url.host);
    }
    // Only Fetch keepalive and beacons can outlive the tab. Apply the
    // request size limit here as well as in the document.
    let keepalive = nav.is_none() && req.keepalive && req.dest == rabbithole_engine::net::Destination::Empty
        && req.body.as_ref().is_none_or(|b| b.data.len() <= 64 * 1024);
    let Some(stream) = process.open_stream(id, nav, !keepalive) else {
        process.refuse("network", "too many requests in flight or a reused id");
        process.send(&ToRenderer::NetHead { id, result: Err(FetchError::Other("too many requests in flight".into())) });
        return;
    };
    let worker = process.clone();
    let runner = stream.clone();
    let started = spawn_stream_thread(format!("rabbithole-net-{id}"), move || {
        let head_sent = std::cell::Cell::new(false);
        let finished = std::cell::Cell::new(false);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| net_run(&worker, id, req, cancellable, has_check, nav, &runner, &head_sent, &finished)));
        if !finished.get() {
            // The browser may have cancelled while the renderer was still
            // waiting. A renderer that already dropped this id ignores it.
            let why = if outcome.is_err() { "internal error" } else { "request cancelled" };
            if head_sent.get() {
                worker.send(&ToRenderer::NetEnd { id, error: Some(why.into()) });
            } else {
                worker.send(&ToRenderer::NetHead { id, result: Err(FetchError::Other(why.into())) });
            }
        }
        worker.close_stream(id);
    });
    if !started {
        process.close_stream(id);
        process.send(&ToRenderer::NetHead { id, result: Err(FetchError::Other("could not start a request thread".into())) });
    }
}

#[derive(Default, PartialEq, Eq, Hash)]
struct OrbScope {
    tab: Option<(u64, u64)>,
    credentials: bool,
}

/// Opaque Response Blocking (`rabbithole_net::orb`) for one response of a
/// renderer's request, between the fetch and the first message to the renderer:
/// a blocked response becomes a network error and no head or body byte crosses.
/// Same-origin, CORS and navigation responses pass without read-ahead.
/// Ambiguous scripts must pass a bounded, isolated, whole-source check.
fn orb_gate(
    process: &Process, stream: &NetStream, scope: OrbScope, req: &Request,
    response: &mut rabbithole_engine::net::BrokeredResponse,
) -> Result<(), FetchError> {
    use rabbithole_engine::net::orb::{self, GateError, Meta};
    #[cfg(not(target_os = "android"))]
    use rabbithole_engine::net::Destination;
    let (status, headers) = match &response.raw_head {
        Some((status, headers)) => (*status, headers.as_slice()),
        None => (response.status, response.headers.as_slice()),
    };
    // A chain that is somehow empty must not switch the check off.
    let url_list = if response.url_list.is_empty() { std::slice::from_ref(&response.url) } else { response.url_list.as_slice() };
    // An untyped subresource is still subject to the opaque response check.
    let mode = req.mode.or(Some(rabbithole_engine::net::RequestMode::NoCors));
    let meta = Meta { mode, dest: req.dest, client: req.client(), url_list, status, headers };
    if !orb::applies(&meta) {
        return Ok(());
    }
    let taken = std::mem::replace(&mut response.body, Box::new(io::empty()));
    // An Android isolated service cannot start the protected parser
    // process. It keeps the sniffing gate for ambiguous responses.
    #[cfg(target_os = "android")]
    let (_, gated) = (stream, process.orb_media.gate(scope, req, &meta, taken));
    #[cfg(not(target_os = "android"))]
    let gated = {
        let validate = |bytes: &[u8], charset: Option<&str>| {
            if lock(&stream.state).cancelled || process.closing.load(Ordering::SeqCst) {
                return false;
            }
            let fallback = if req.dest == Destination::Script { req.script_encoding } else { None };
            let encoding = charset.and_then(rabbithole_net::script_encoding).or(fallback);
            super::orb_parser::validates_script(bytes, encoding)
        };
        process.orb_media.gate_protected(scope, req, &meta, response.kind, taken, validate)
    };
    match gated {
        Ok(passed) => {
            response.body = passed.body;
            Ok(())
        }
        Err(GateError::Blocked(why)) => {
            process.refuse("opaque response", why);
            Err(FetchError::Other(format!("blocked by ORB: {why}")))
        }
        Err(GateError::Read(e)) => Err(FetchError::Io(e.to_string())),
    }
}

/// Ask the renderer whether the redirect to `url` is allowed. No answer in
/// time, a cancelled stream or a dying renderer: not allowed.
fn ask_redirect(process: &Process, stream: &NetStream, id: u64, url: &Url) -> bool {
    lock(&stream.state).redirect = None;
    process.send(&ToRenderer::RedirectCheck { id, url: url.clone() });
    let deadline = Instant::now() + REDIRECT_TIMEOUT;
    let mut state = lock(&stream.state);
    loop {
        if let Some(allow) = state.redirect.take() {
            return allow;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if state.cancelled || process.closing.load(Ordering::SeqCst) || left.is_zero() {
            return false;
        }
        state = stream.cv.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// Wait until the renderer has room for more body; false when the stream was
/// cancelled or the process is going away.
fn wait_window(process: &Process, stream: &NetStream) -> bool {
    let mut state = lock(&stream.state);
    loop {
        if state.cancelled || process.closing.load(Ordering::SeqCst) {
            return false;
        }
        if state.outstanding < NET_WINDOW {
            return true;
        }
        state = stream.cv.wait(state).unwrap_or_else(|e| e.into_inner());
    }
}

#[allow(clippy::too_many_arguments)]
fn net_run(process: &Arc<Process>, id: u64, req: Request, cancellable: bool, has_check: bool, nav: Option<(u64, u64)>, stream: &Arc<NetStream>, head_sent: &std::cell::Cell<bool>, finished: &std::cell::Cell<bool>) {
    let fail = |e: FetchError| {
        head_sent.set(true);
        finished.set(true);
        process.send(&ToRenderer::NetHead { id, result: Err(e) });
    };
    if stream.cancel_on_close.load(Ordering::SeqCst) && process.closing.load(Ordering::SeqCst) {
        return fail(FetchError::Other("tab closed".into()));
    }
    let tab = stream.tab.clone();
    let req = match frame_gate::authorized_request(process, tab.as_deref(), nav.is_some(), req) {
        Ok(request) => request,
        Err(e) => return fail(e),
    };
    // A service worker passes on the load the browser sent this tab.
    let page = tab.as_deref().filter(|t| nav.is_none() && t.entry.embedded.is_none());
    let (req, by_worker) = match page.and_then(|t| lock(&t.entry.document).worker_request(&req, &process.scope())) {
        Some((request, serial)) => (request, Some(serial)),
        None => (req, None),
    };
    // A top-level document: the browser's own request for it, if it made one.
    let req = match tab.as_deref().filter(|t| nav.is_some() && t.entry.embedded.is_none()) {
        Some(t) => lock(&t.entry.document).fetch_for(&req, &process.scope()),
        // Only the browser's record speaks for the user.
        None => {
            let mut req = req;
            if nav.is_none() && by_worker.is_none() && process.restrict && req.dest.is_navigation() && *req.client() == Initiator::Browser {
                // It is worth what any request of the page itself is.
                req.set_client(page.map_or_else(Initiator::default, |t| lock(&t.entry.document).page_client()));
            }
            req
        }
    };
    let mut plan = match policy::plan_net(req, &process.scope()) {
        Ok(plan) => plan,
        Err(policy::Refusal(why)) => {
            process.refuse("network", why);
            return fail(FetchError::Other(format!("refused by the browser: {why}")));
        }
    };
    // A top-level navigation: a cross-site redirect moves the tab, a
    // download goes to the download manager (see `nav`).
    let watch = nav.and_then(|(tab, epoch)| nav::watch(process, tab, epoch, &plan.request));
    plan.request.redirect_handoff = watch.as_ref().and_then(|w| w.handoff());
    if nav.is_some() {
        if let Some(child) = tab.as_ref().and_then(|t| t.entry.embedded.as_ref()) {
            child.guard_redirects(&mut plan.request);
        }
    }
    let guard = match frame_gate::Boundary::install(process.scope(), &mut plan, nav.is_some()) {
        Ok(boundary) => boundary,
        Err(e) => return fail(e),
    };
    if nav.is_none() {
        if let Some(client) = sandboxed_client(process, tab.as_deref()) { plan.request.set_client(client); }
    }
    if let Err(why) = response::limit_request(&mut plan.request) {
        process.refuse("network", why);
        return fail(FetchError::Other(format!("refused by the browser: {why}")));
    }
    if let Some(t) = tab.as_deref().filter(|t| nav.is_some() && t.entry.embedded.is_none()) {
        lock(&t.entry.document).accepted(&plan.request);
    }
    let mut fetcher = process.fetcher_for(tab.as_deref(), plan.credentials);
    // Nobody knows where a client the browser put another name to comes from.
    if guard.renamed_opaque && fetcher.local_network.is_some() { fetcher.local_network = Some(Default::default()); }
    // A worker reads the answer: that load goes by the worker.
    plan.request.main_navigation = nav.is_some() && tab.as_deref().is_some_and(|t| t.entry.embedded.is_none());
    // (`<embed>` calls what it loads a document.)
    fetcher.framed = nav.is_none() && by_worker.is_none() || tab.as_deref().is_some_and(|t| t.entry.embedded.is_some());
    // Only a tab's own page may make the browser ask who the user is.
    if let Some(t) = tab.as_deref().filter(|t| plan.credentials && t.entry.embedded.is_none()) {
        let (worker, stream) = (Arc::downgrade(process), stream.clone());
        fetcher.auth_prompt = Some(Arc::new(crate::gui::auth::Asker {
            tab: t.tab,
            epoch: t.epoch,
            sink: t.entry.sink.clone(),
            gone: Box::new(move || lock(&stream.state).cancelled || worker.upgrade().is_none_or(|p| p.closing.load(Ordering::SeqCst))),
        }));
    }
    let check = has_check.then(|| {
        let (process, stream) = (process.clone(), stream.clone());
        // `true` blocks the redirect.
        RedirectCheck(Arc::new(move |url: &Url| !ask_redirect(&process, &stream, id, url)))
    });
    let opaque_limit = (fetcher.max_body as u64).saturating_add(1);
    // (The browser may have the answer already: see `early`.)
    let offered = nav.filter(|_| process.partition.is_none())
        .and_then(|(tab, epoch)| early::take((process.pid, tab, epoch), &plan.request));
    let mut response = match offered.unwrap_or_else(|| {
        // Only the stream id crosses IPC. The browser owns the transport's
        // token and arms it before a connection or response can be awaited.
        let token = CancelToken::new();
        plan.request.cancel = Some(token.clone());
        *lock(&stream.abort) = Some(Box::new(move || token.cancel()));
        // NetCancel may already have run while the request was being checked.
        if lock(&stream.state).cancelled {
            return Err(FetchError::Other("request cancelled".into()));
        }
        let response = (LocalNetworkBroker { fetcher }).run(&plan.request, cancellable, check.as_ref());
        lock(&stream.abort).take();
        response
    }) {
        Ok(response) => response,
        Err(e) => {
            if let (FetchError::Blocked(_), Some(t)) = (&e, &tab) {
                t.entry.report_blocked(t.tab, t.epoch);
            }
            let e = guard.redirect_error(e);
            let error = match &watch {
                Some(w) => w.settle(e),
                None => e,
            };
            return fail(error);
        }
    };
    if lock(&stream.state).cancelled {
        if let Some(abort) = response.abort {
            abort();
        }
        return;
    }
    if !guard.allows_chain(&response.url, &response.url_list) {
        if let Some(abort) = response.abort { abort(); }
        return fail(FetchError::Other("navigation refused by the browser".into()));
    }
    if let Some(w) = watch.as_ref().filter(|w| w.is_download(&response)) {
        if process.partition.is_some() {
            if let Some(abort) = response.abort { abort(); }
            return fail(FetchError::Other("embedded download refused".into()));
        }
        w.save(response);
        return fail(FetchError::Other(loader::DOWNLOAD_TAKEN_MARKER.into()));
    }
    *lock(&stream.abort) = response.abort.take();
    // A cancel that came between the check above and the line before.
    if lock(&stream.state).cancelled {
        if let Some(abort) = lock(&stream.abort).take() {
            abort();
        }
        return;
    }
    if !response::cors_allows(&plan.request, &response, process.frame_site.is_some()) {
        if let Some(abort) = lock(&stream.abort).take() {
            abort();
        }
        return fail(FetchError::Cors("a cross-origin font needs the server's permission".into()));
    }
    let scope = OrbScope { tab: tab.as_ref().map(|t| (t.tab, t.epoch)), credentials: plan.credentials };
    let check = orb_gate(process, stream, scope, &plan.request, &mut response);
    // Admission and parsing may have outlived their initiating document.
    if lock(&stream.state).cancelled || process.closing.load(Ordering::SeqCst) {
        if let Some(abort) = lock(&stream.abort).take() { abort(); }
        return;
    }
    if let Err(e) = check {
        if let Some(abort) = lock(&stream.abort).take() {
            abort();
        }
        return fail(e);
    }
    // Authorize a single embedded commit after all response checks, using
    // the original headers even when Fetch would hide them from a renderer.
    let headers = response.raw_head.as_ref().map_or(response.headers.as_slice(), |(_, headers)| headers.as_slice());
    if let (Some(serial), Some(t)) = (by_worker, page) {
        lock(&t.entry.document).worker_answered(serial, response.status, headers, response.peer.map(|peer| peer.space()), &process.scope());
    }
    match guard.approve_delivery(&response.url, response.peer, response.status, headers, tab.as_deref()) {
        // What the frames above gave this document, before its response:
        // the renderer's scripts must find it in place.
        Ok(Some(features)) => if let Some(t) = tab.as_ref() {
            process.send(&ToRenderer::ToTab { tab: t.tab, epoch: t.epoch, msg: ToContent::FrameGrant(features) });
        }
        Ok(None) => {}
        Err(e) => {
            if let Some(abort) = lock(&stream.abort).take() { abort(); }
            return fail(e);
        }
    }
    response::trim_headers(&plan.request, &mut response);
    use rabbithole_engine::net::ResponseType;
    if response.kind == ResponseType::Opaque {
        // Check the entire chain above, then keep the final location private.
        // NetHeadData requires a URL. The requester already knows this one.
        response.url = plan.request.url.without_fragment();
        response.url_list.clear();
    }
    head_sent.set(true);
    process.send(&ToRenderer::NetHead {
        id,
        result: Ok(NetHeadData {
            url: response.url,
            status: response.status,
            reason: response.reason,
            headers: response.headers,
            content_length: response.content_length,
            kind: response.kind,
            url_list: response.url_list,
            opaque: response.opaque,
        }),
    });
    // Element loads use Basic responses and need their bytes after ORB.
    // A Fetch API opaque response has no readable body, even if ORB passed.
    // Keep cancellation and bounded draining in the browser, with only the
    // end-of-stream notification crossing IPC. Redirect bodies are discarded.
    if matches!(response.kind, ResponseType::Opaque | ResponseType::OpaqueRedirect) {
        if response.kind == ResponseType::Opaque && cancellable && lock(&stream.abort).is_some() {
            let _ = io::copy(&mut response.body.take(opaque_limit), &mut io::sink());
        }
        if lock(&stream.state).cancelled { return; }
        finished.set(true);
        process.send(&ToRenderer::NetEnd { id, error: None });
        return;
    }
    let mut body = response.body;
    let mut buf = vec![0u8; NET_CHUNK];
    let error = loop {
        if !wait_window(process, stream) {
            return;
        }
        match body.read(&mut buf) {
            Ok(0) => break None,
            Ok(n) => {
                lock(&stream.state).outstanding += n;
                process.send(&ToRenderer::NetData { id, chunk: buf[..n].to_vec() });
            }
            Err(e) => {
                if lock(&stream.state).cancelled {
                    return;
                }
                break Some(e.to_string());
            }
        }
    };
    finished.set(true);
    process.send(&ToRenderer::NetEnd { id, error });
}

/// `WsConnect`: the handshake and the socket pump on threads of their own.
/// Who asks in the process of a sandboxed frame: no origin, and for the local
/// network the address its own document came from, by the browser's record.
fn sandboxed_client(process: &Process, tab: Option<&TabEntryRef>) -> Option<Initiator> {
    process.frame_site.as_ref()?;
    let url = lock(&tab?.entry.document).address()?.clone();
    Some(Initiator::Opaque(Url::parse_absolute(&format!("{}/", url.origin()))))
}

fn start_websocket(process: &Arc<Process>, id: u64, url: Url, protocols: Vec<String>, initiator: Initiator) {
    let Some(stream) = process.open_stream(id, None, true) else {
        process.refuse("websocket", "too many streams in flight or a reused id");
        process.send(&ToRenderer::WsOpen { id, result: Err("too many connections in flight".into()) });
        return;
    };
    let worker = process.clone();
    let runner = stream.clone();
    let started = spawn_stream_thread(format!("rabbithole-ws-{id}"), move || {
        let opened = std::cell::Cell::new(false);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ws_run(&worker, id, url, protocols, initiator, &runner, &opened)));
        if outcome.is_err() {
            if opened.get() {
                worker.send(&ToRenderer::WsClose { id });
            } else {
                worker.send(&ToRenderer::WsOpen { id, result: Err("internal error".into()) });
            }
        }
        worker.close_stream(id);
    });
    if !started {
        process.close_stream(id);
        process.send(&ToRenderer::WsOpen { id, result: Err("could not start a connection thread".into()) });
    }
}

fn ws_run(process: &Arc<Process>, id: u64, url: Url, protocols: Vec<String>, initiator: Initiator, stream: &Arc<NetStream>, opened: &std::cell::Cell<bool>) {
    let fail = |why: String| process.send(&ToRenderer::WsOpen { id, result: Err(why) });
    let (initiator, credentials) = match policy::plan_websocket(&url, &protocols, &initiator, &process.scope()) {
        Ok(plan) => plan,
        Err(policy::Refusal(why)) => {
            process.refuse("websocket", why);
            return fail(format!("refused by the browser: {why}"));
        }
    };
    if process.restrict && !frame_gate::socket_allowed(&process.scope(), &url, &protocols, &initiator) {
        process.refuse("websocket", "invalid handshake or origin");
        return fail("handshake refused by the browser".into());
    }
    let tab = stream.tab.clone();
    let initiator = sandboxed_client(process, tab.as_deref()).unwrap_or(initiator);
    let fetcher = process.fetcher_for(tab.as_deref(), credentials);
    let token = CancelToken::new();
    let opening = token.clone();
    *lock(&stream.abort) = Some(Box::new(move || opening.cancel()));
    if process.closing.load(Ordering::SeqCst) || lock(&stream.state).cancelled {
        return fail("WebSocket closed".into());
    }
    let socket = match (LocalNetworkBroker { fetcher }).websocket_connect_cancellable(&url, &protocols, &initiator, &token) {
        Ok(socket) => socket,
        Err(e) => {
            if let Some(t) = &tab {
                t.entry.report_blocked(t.tab, t.epoch);
            }
            return fail(e);
        }
    };
    let (tx, rx) = sync_channel::<Vec<u8>>(256);
    let writer = socket.writer.clone();
    {
        let closer = socket.writer.clone();
        *lock(&stream.abort) = Some(Box::new(move || closer.shutdown()));
        *lock(&stream.ws_tx) = Some(tx);
    }
    stream.cancel_on_close.store(false, Ordering::SeqCst);
    if lock(&stream.state).cancelled {
        writer.shutdown();
        return;
    }
    opened.set(true);
    process.send(&ToRenderer::WsOpen { id, result: Ok(WsInfo { protocol: socket.protocol, extensions: socket.extensions, deflate: socket.deflate }) });
    // The writer thread: the renderer's frames in order, off the reader thread.
    {
        let (writer, stream) = (writer.clone(), stream.clone());
        let _ = std::thread::Builder::new().name(format!("rabbithole-ws-write-{id}")).spawn(move || {
            for data in rx {
                stream.ws_queued.fetch_sub(data.len(), Ordering::SeqCst);
                if writer.send(&data).is_err() {
                    break;
                }
            }
            writer.shutdown();
        });
    }
    let mut reader = socket.reader;
    let mut buf = vec![0u8; NET_CHUNK];
    loop {
        if !wait_window(process, stream) {
            writer.shutdown();
            return;
        }
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                lock(&stream.state).outstanding += n;
                process.send(&ToRenderer::WsData { id, bytes: buf[..n].to_vec() });
            }
        }
    }
    writer.shutdown();
    if !lock(&stream.state).cancelled {
        process.send(&ToRenderer::WsClose { id });
    }
}

/// The file at `url` goes to the tab that was told to load it: from here on its
/// document is one of the user's own files. Its scripts are asked for before
/// it commits, as those of a page are after its response.
fn own_file_delivered(process: &Process, url: &Url) {
    let entries: Vec<_> = lock(&process.tabs).values().filter(|entry| entry.embedded.is_none()).cloned().collect();
    for entry in entries {
        if !lock(&entry.document).loads_file(url) { continue; }
        let network = lock(&entry.loader).fetcher.local_network.clone();
        if let Some(network) = network { network.delivered_file(); }
    }
}

/// Serve bounded reads only within the selection held by this file process.
fn start_file_read(process: &Arc<Process>, id: u64, url: Url) {
    let reply = move |process: &Process, result: Result<rabbithole_engine::net::Response, FetchError>| process.send(&ToRenderer::Reply { id, payload: RpcReply::File(result) });
    // Android has no user-selected file grants yet. Never treat a file:
    // navigation as permission to open the app's private data for content.
    if cfg!(target_os = "android") {
        process.refuse("file read", "no Android file grant");
        return reply(process, Err(FetchError::Other("Local files are unavailable to isolated Android pages".into())));
    }
    if !policy::allow_file(&process.scope()) {
        process.refuse("file read", "not a file process");
        return reply(process, Err(FetchError::Other("refused by the browser: file reads need a file: page".into())));
    }
    if url.scheme != "file" {
        process.refuse("file read", "not a file: URL");
        return reply(process, Err(FetchError::UnsupportedScheme(url.scheme.clone())));
    }
    if !process.take_slot() {
        return reply(process, Err(FetchError::Other("too many requests in flight".into())));
    }
    let worker = process.clone();
    let started = spawn_stream_thread(format!("rabbithole-file-{id}"), move || {
        let result = worker.selection.read(&url);
        worker.release_slot();
        if result.is_ok() { own_file_delivered(&worker, &url); }
        reply(&worker, result);
    });
    if !started {
        process.release_slot();
        reply(process, Err(FetchError::Other("could not start a file thread".into())));
    }
}

/// Write `localStorage` changes to the profile soon, once per burst: no tab of
/// the browser's own saves them while renderers do the writing.
fn schedule_flush(process: &Arc<Process>) {
    // Embedded storage is in-memory and expires with the top document.
    if process.partition.is_some() {
        return;
    }
    if process.flush_pending.swap(true, Ordering::SeqCst) {
        return;
    }
    let process = process.clone();
    let _ = std::thread::Builder::new().name("rabbithole-storage-flush".into()).spawn(move || {
        std::thread::sleep(STORAGE_FLUSH_DELAY);
        process.flush_pending.store(false, Ordering::SeqCst);
        if let Err(e) = process.storage.flush() {
            eprintln!("rabbithole: could not save localStorage: {e}");
        }
    });
}

/// Run a renderer's call against the browser-side objects of its tab.
fn run_call(process: &Arc<Process>, tab: u64, epoch: u64, call: RpcCall) -> RpcReply {
    let scope = process.scope();
    match call {
        RpcCall::NetworkPermission { origin, space } => {
            let authority = process.entry(tab, epoch)
                .and_then(|entry| lock(&entry.loader).fetcher.local_network.clone());
            let decision = authority.map_or(Some(false), |n| n.decision(&origin, space));
            RpcReply::NetworkPermission(decision)
        }
        // Request cookies never leave the browser: the network broker attaches
        // them. Handing them out here would include HttpOnly ones.
        RpcCall::CookieRequestHeader { .. } => {
            process.refuse("cookie header", "request cookies are attached by the browser");
            RpcReply::Text(None)
        }
        RpcCall::CookieStoreResponse { .. } => {
            process.refuse("cookie store", "response cookies are stored by the browser");
            RpcReply::None
        }
        RpcCall::CookieScript { url } => {
            if !policy::allow_cookie_url(&url, &scope) {
                process.refuse("cookies", "a document of another site");
                return RpcReply::Cookies { text: String::new(), lasts: Some(0) };
            }
            #[cfg(test)]
            lock(&COOKIE_READS).push(url.to_string());
            // Held from before the read: a change after it is told.
            if let Some(lease) = &process.cookie_lease {
                lease.held.store(true, Ordering::SeqCst);
            }
            let (text, lasts) = process.cookies.as_ref().map(|c| c.0.lock().unwrap().script_cookies_for(&url)).unwrap_or_default();
            RpcReply::Cookies { text, lasts }
        }
        RpcCall::CookieStoreScript { url, value } => {
            if !policy::allow_cookie_url(&url, &scope) || !policy::cookie_value_ok(&value) {
                process.refuse("cookies", "a document of another site, or a huge cookie");
            } else if let Some(c) = &process.cookies {
                c.store_script_cookie(&url, &value);
            }
            RpcReply::None
        }
        RpcCall::Cache { origin, call } => {
            use rabbithole_engine::script::CacheReply;
            if !policy::allow_storage_origin(&origin, &scope) {
                process.refuse("cache storage", "an origin of another site");
                return RpcReply::Cache(CacheReply::Denied);
            }
            if !super::protocol::cache_call_fits(&origin, &call) {
                return RpcReply::Cache(CacheReply::Quota);
            }
            let reply = process.cache_storage.serve(&origin, call);
            if super::protocol::cache_reply_fits(&reply) {
                RpcReply::Cache(reply)
            } else {
                RpcReply::Cache(CacheReply::Quota)
            }
        }
        RpcCall::LocalLoad { origin } => {
            if !policy::allow_storage_origin(&origin, &scope) {
                process.refuse("storage", "an origin of another site");
                return RpcReply::Entries(Vec::new());
            }
            RpcReply::Entries(process.storage.local_load(&origin))
        }
        RpcCall::LocalSet { origin, key, value } => {
            let sized = key.len() <= policy::MAX_STORAGE_KEY && value.as_ref().is_none_or(|v| v.len() <= policy::MAX_STORAGE_VALUE);
            if !policy::allow_storage_origin(&origin, &scope) || !sized {
                process.refuse("storage", "an origin of another site, or a huge entry");
                return RpcReply::None;
            }
            if let Some(v) = &value {
                if lock(&process.local).exceeds_quota(&origin, &key, v) {
                    process.refuse("storage", "over the origin's quota");
                    return RpcReply::None;
                }
            }
            process.storage.local_set(&origin, &key, value.as_deref());
            schedule_flush(process);
            RpcReply::None
        }
        RpcCall::LocalClear { origin } => {
            if policy::allow_storage_origin(&origin, &scope) {
                process.storage.local_clear(&origin);
                schedule_flush(process);
            } else {
                process.refuse("storage", "an origin of another site");
            }
            RpcReply::None
        }
        call @ (RpcCall::SessionLoad { .. } | RpcCall::SessionSet { .. } | RpcCall::SessionClear { .. } | RpcCall::SessionRoom { .. }) => {
            session_storage::serve(process, &scope, tab, epoch, call)
        }
        RpcCall::IdbLoad { origin } => {
            if !policy::allow_storage_origin(&origin, &scope) {
                process.refuse("storage", "an origin of another site");
                return RpcReply::Snapshots(Vec::new());
            }
            RpcReply::Snapshots(process.storage.idb_load(&origin))
        }
        // A renderer cannot replace or erase the profile through the old
        // unconditional snapshot calls, even for an authorized origin.
        RpcCall::IdbSave { .. } | RpcCall::IdbDelete { .. } => {
            process.refuse("storage", "unconditional IndexedDB write");
            RpcReply::Done(Err("refused by the browser".into()))
        }
        RpcCall::IdbChange { origin, name, revision, change } => {
            if !policy::allow_storage_origin(&origin, &scope) || name.len() > policy::MAX_IDB_NAME {
                process.refuse("storage", "an origin of another site");
                return RpcReply::IdbChange(Err((0, "refused by the browser".into())));
            }
            if matches!(change, IdbChange::Stores(_)) {
                process.refuse("storage", "IndexedDB write without a transaction");
                return RpcReply::IdbChange(Err((0, "refused by the browser".into())));
            }
            RpcReply::IdbChange(process.storage.idb_change_with_snapshot_limit(&origin, &name, revision, change,
                super::protocol::IDB_SNAPSHOT_REPLY_LIMIT).map_err(|error| {
                let kind = match error.kind() {
                    std::io::ErrorKind::StorageFull => 1,
                    std::io::ErrorKind::WouldBlock => 2,
                    _ => 0,
                };
                (kind, error.to_string())
            }))
        }
        // Answered on a thread of its own by `handle_message`.
        RpcCall::ReadFile { .. } => RpcReply::None,
        window_call => {
            let Some(entry) = process.entry(tab, epoch) else { return RpcReply::None };
            let (Some(binding), Some(host)) = (&entry.binding, &entry.host) else { return RpcReply::None };
            run_window_call(process, &scope, &entry, binding, host.as_ref(), window_call)
        }
    }
}

fn run_window_call(process: &Process, scope: &Scope, entry: &TabEntry, binding: &WindowBinding, host: &dyn WindowHost, call: RpcCall) -> RpcReply {
    if matches!(call, RpcCall::WindowOpen(_) | RpcCall::WindowNavigate { .. }) {
        let policy = lock(&entry.policy).asking();
        binding.add_policy(policy);
    }
    match call {
        RpcCall::WindowOpen(request) => RpcReply::Id(host.open(request)),
        RpcCall::WindowInfo { id } => RpcReply::Info(host.info(id)),
        RpcCall::WindowNavigate { source, target, url, replace } => RpcReply::Bool(host.navigate(source, target, url, replace)),
        RpcCall::WindowFocus { source, target } => RpcReply::Bool(host.focus(source, target)),
        RpcCall::WindowClose { source, target } => RpcReply::Bool(host.close(source, target)),
        RpcCall::WindowSetName { source, target, name } => RpcReply::Bool(host.set_name(source, target, name)),
        RpcCall::WindowPostMessage { source, target, data, target_origin_key } => RpcReply::Bool(host.post_message(source, target, data, target_origin_key)),
        RpcCall::WindowDisown { source } => {
            host.disown(source);
            RpcReply::None
        }
        RpcCall::WindowDocumentChanged { id, url, origin, policy } => {
            // A top-level document of another site (a navigation the browser
            // has not moved to its own process yet) does not become the
            // window's origin.
            if !policy::allow_document_origin(&origin, scope) {
                process.refuse("document origin", "an origin of another site");
            } else if !lock(&entry.document).claims_hold(&url, &origin, scope) {
                process.refuse("document origin", "an address the tab was not given");
            } else {
                // What the browser delivered it with stands, whatever it says.
                let mut known = lock(&entry.policy).window(&url);
                known.add(policy);
                host.document_changed(id, url, origin, known);
            }
            RpcReply::None
        }
        // The registry calls act for the binding the browser made for this tab.
        RpcCall::Ready { id } => {
            if id == binding.id {
                binding.ready();
            }
            RpcReply::None
        }
        RpcCall::Acknowledge { id, ticket } => RpcReply::Bool(id == binding.id && binding.acknowledge(ticket)),
        RpcCall::PrepareBlank { id, ticket } => {
            // The blank a process installs must be of a site it hosts, or made
            // there. One with an opaque origin from elsewhere goes to a process
            // without a site, which the command was sent to for that alone.
            let seed = binding.registry().and_then(|registry| registry.prepared_seed(id, ticket));
            let hosted = seed.is_some_and(|seed| policy::hosts_blank(&seed.origin, seed.creator.as_deref(), scope)
                || seed.origin == "null" && (scope.keys.is_empty() || shows_origin(Some(binding), id, &seed.key)));
            RpcReply::Bool(id == binding.id && hosted && binding.prepare_blank(ticket))
        }
        RpcCall::AllowJavascript { id, ticket } => RpcReply::Bool(id == binding.id && binding.allow_javascript(ticket)),
        // Answered in `run_call`.
        _ => RpcReply::None,
    }
}

// This harness launches a child executable with an inherited fd. Android
// exercises its Binder bootstrap through the device lab instead.
#[cfg(all(test, unix, not(target_os = "android")))]
pub(crate) mod tests {
    mod cancel;
    mod response;

    use super::*;
    use crate::gui::content::{ContentHandle, ViewSize};
    use rabbithole_engine::gfx::Color;
    use rabbithole_engine::net::{CookieJar, Credentials, Url};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::process::{Command, Stdio};
    use std::sync::mpsc::RecvTimeoutError;

    const CHILD_TEST: &str = "gui::ipc::host::tests::renderer_child_entry";

    /// Not a test by itself: the renderer processes of these tests are this
    /// test binary re-run on this function with `RH_IPC_RENDERER_CHILD=1`.
    #[test]
    fn renderer_child_entry() {
        if std::env::var("RH_IPC_RENDERER_CHILD").as_deref() != Ok("1") {
            return;
        }
        let code = super::super::renderer::run();
        std::process::exit(code);
    }

    /// Not a test by itself: the browser that
    /// `renderers_end_when_the_browser_is_killed` kills. It says which
    /// renderer it has once the page is as that test wants it.
    #[test]
    #[cfg(not(any(windows, target_os = "android")))]
    fn killed_browser_entry() {
        let Ok(page) = std::env::var("RH_IPC_TEST_KILLED_BROWSER") else { return };
        let (handle, rx) = start(config(view()));
        load(&handle, "<p>page");
        assert_eq!(eval(&handle, &rx, "document.title = 'here'; document.title"), "'here'");
        if page == "busy" {
            handle.send(ToContent::Eval("document.title = 'busy'; for (;;) {}".into()));
            // (Its own answer can never come: give the script time to begin.)
            std::thread::sleep(Duration::from_secs(1));
        }
        // On the error stream: the harness writes on the other one.
        eprintln!("\nrenderer {}", handle.renderer_pid().unwrap());
        loop {
            std::thread::park();
        }
    }

    #[test]
    #[cfg(not(any(windows, target_os = "android")))]
    fn renderers_end_when_the_browser_is_killed() {
        use std::io::BufRead;
        for page in ["quiet", "busy"] {
            let mut browser = Command::new(std::env::current_exe().unwrap())
                .args(["gui::ipc::host::tests::killed_browser_entry", "--exact", "--nocapture", "--test-threads=1"])
                .env("RH_IPC_TEST_KILLED_BROWSER", page)
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut said = String::new();
            // (Kept open: the renderer has the other end too.)
            let mut errors = std::io::BufReader::new(browser.stderr.take().unwrap()).lines().map_while(Result::ok);
            let renderer = errors.find_map(|line| {
                said += &line;
                said.push('\n');
                line.strip_prefix("renderer ").and_then(|pid| pid.parse::<u32>().ok())
            });
            let alive = renderer.is_some_and(|pid| !gone(pid, 1));
            // SIGKILL: the browser can do nothing about its renderers.
            let _ = browser.kill();
            let _ = browser.wait();
            let renderer = renderer.unwrap_or_else(|| panic!("{page}: no renderer: {said}"));
            assert!(alive, "{page}: the renderer was there before");
            let ended = gone(renderer, 10);
            if !ended {
                // SAFETY: a process of this test, seen alive just now.
                unsafe { libc::kill(renderer as i32, libc::SIGKILL) };
            }
            assert!(ended, "{page}: the renderer outlived its browser");
        }
    }

    /// Connections the probe listener of these tests accepted: renderers
    /// must never make one (see `renderer_child_entry`).
    static PROBE_CONNECTIONS: AtomicUsize = AtomicUsize::new(0);

    /// The address every test renderer tries to connect to directly.
    fn probe_addr() -> &'static str {
        static ADDR: OnceLock<String> = OnceLock::new();
        ADDR.get_or_init(|| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap().to_string();
            std::thread::spawn(move || {
                for _ in listener.incoming() {
                    PROBE_CONNECTIONS.fetch_add(1, Ordering::SeqCst);
                }
            });
            addr
        })
    }

    rabbithole_tls::thread_local! {
        /// Extra environment for the renderers this thread starts.
        static CHILD_ENV: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// While alive, renderers started from this thread get `vars` as well.
    struct ChildEnv;

    impl ChildEnv {
        fn set(vars: &[(&str, &str)]) -> ChildEnv {
            CHILD_ENV.with(|e| *e.borrow_mut() = vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect());
            ChildEnv
        }
    }

    impl Drop for ChildEnv {
        fn drop(&mut self) {
            CHILD_ENV.with(|e| e.borrow_mut().clear());
        }
    }

    fn test_renderer_command() -> Command {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        // Renderers sandbox themselves unless a test asks otherwise: do not
        // inherit the switches from the developer's shell.
        cmd.env_remove("RH_SANDBOX").env_remove("RH_SANDBOX_STRICT");
        // `RH_TEST_SANDBOX_STRICT=1` runs every test renderer with the kill-on-unknown-syscall filter.
        if std::env::var("RH_TEST_SANDBOX_STRICT").as_deref() == Ok("1") {
            cmd.env("RH_SANDBOX_STRICT", "1");
        }
        cmd.args([CHILD_TEST, "--exact", "--nocapture", "--test-threads=1"]).env("RH_IPC_RENDERER_CHILD", "1").env("RH_IPC_PROBE_ADDR", probe_addr()).stdout(Stdio::null());
        CHILD_ENV.with(|e| {
            for (k, v) in e.borrow().iter() {
                cmd.env(k, v);
            }
        });
        cmd
    }

    /// Make `renderer_command()` start this binary's `renderer_child_entry`.
    pub(crate) fn use_test_renderer() {
        let _ = super::super::child::RENDERER_COMMAND_FOR_TESTS.set(test_renderer_command);
    }

    pub(crate) fn config(view: ViewSize) -> ContentConfig {
        ContentConfig {
            window_context: None,
            loader: Loader::new(),
            settings: ContentSettings::new(true, true, false),
            local_storage: Arc::new(Mutex::new(rabbithole_engine::LocalStorage::default())),
            session_storage: Default::default(),
            indexed_db: Default::default(),
            cache_storage: Default::default(),
            next_download_id: Arc::new(AtomicU64::new(1)),
            view,
            system_fonts: false,
            console_to_stderr: false,
            download: None,
            embedding: None,
            site: None,
        }
    }

    type Received = Receiver<FromContent>;

    fn sink() -> (Sink, Received) {
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |_tab, _epoch, msg| {
            let _ = tx.lock().unwrap().send(msg);
        });
        (sink, rx)
    }

    fn until(rx: &Received, secs: u64, mut pred: impl FnMut(&FromContent) -> bool) -> Option<FromContent> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(msg) if pred(&msg) => return Some(msg),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    fn start(config: ContentConfig) -> (ContentHandle, Received) {
        use_test_renderer();
        // A process per tab and no site policy: these tests name no site. The
        // host stays installed for this test's thread.
        std::mem::forget(TestHost::new(ProcessModel::PerTab, 12));
        let _on = Multiprocess::on();
        let (sink, rx) = sink();
        let handle = ContentHandle::spawn(1, 1, config, sink);
        assert!(handle.renderer_pid().is_some(), "a renderer process was started");
        handle.send(ToContent::SetActive(true));
        (handle, rx)
    }

    fn load(handle: &ContentHandle, html: &str) {
        handle.send(ToContent::LoadHtml { html: html.into(), url: Url::parse("https://example.test/").unwrap(), push_history: true });
    }

    fn view() -> ViewSize {
        ViewSize::new(320, 240, 1.0)
    }

    fn gone(pid: u32, secs: u64) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            // SAFETY: signal 0 only checks that the process exists.
            if unsafe { libc::kill(pid as i32, 0) } != 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    fn eval(handle: &ContentHandle, rx: &Received, source: &str) -> String {
        handle.send(ToContent::Eval(source.into()));
        match until(rx, 20, |m| matches!(m, FromContent::EvalResult(_))) {
            Some(FromContent::EvalResult(text)) => text,
            _ => panic!("no result for {source}"),
        }
    }

    /// A private set of renderer processes for a test, installed for this
    /// thread: tests run in parallel and must not share the global one.
    pub(crate) struct TestHost {
        host: Arc<Host>,
        _on: Multiprocess,
    }

    impl TestHost {
        pub(crate) fn new(model: ProcessModel, limit: usize) -> TestHost {
            use_test_renderer();
            let host = Arc::new(Host::new(model, limit));
            WINDOW_HOST.with(|h| *h.borrow_mut() = Some(host.clone()));
            TestHost { host, _on: Multiprocess::on() }
        }

        /// The processes of frames keep their places this long after the
        /// frames have gone, as on a slow machine.
        pub(crate) fn frames_leave_in(&self, time: Duration) {
            self.host.slow_leave.store(time.as_millis() as u64, Ordering::SeqCst);
        }

        /// Live processes (not closing).
        pub(crate) fn count(&self) -> usize {
            lock(&self.host.procs).iter().filter(|p| !p.closing.load(Ordering::SeqCst)).count()
        }

        fn spawn(&self, tab: u64, epoch: u64, site: Option<&str>) -> (ContentHandle, Received) {
            self.spawn_with(tab, epoch, site, config(view()))
        }

        fn spawn_with(&self, tab: u64, epoch: u64, site: Option<&str>, mut cfg: ContentConfig) -> (ContentHandle, Received) {
            cfg.site = site.map(str::to_string);
            let (sink, rx) = sink();
            let handle = ContentHandle::spawn(tab, epoch, cfg, sink);
            assert!(handle.renderer_pid().is_some(), "a renderer process was started");
            handle.send(ToContent::SetActive(true));
            (handle, rx)
        }
    }

    impl Drop for TestHost {
        fn drop(&mut self) {
            WINDOW_HOST.with(|h| *h.borrow_mut() = None);
        }
    }

    const A: &str = "https://a.test";
    const B: &str = "https://b.test";
    const C: &str = "https://c.test";

    fn pid_of(handle: &ContentHandle) -> u32 {
        handle.renderer_pid().unwrap()
    }

    fn has_frame(rx: &Received) -> bool {
        until(rx, 30, |m| matches!(m, FromContent::Frame(_))).is_some()
    }

    /// Serve every connection with `respond(request line)` (a full HTTP response).
    fn serve(respond: impl Fn(&str) -> String + Send + 'static) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                let line = request.lines().next().unwrap_or("").to_string();
                let _ = stream.write_all(respond(&line).as_bytes());
            }
        });
        port
    }

    fn html_response(body: &str) -> String {
        format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }

    #[test]
    fn renderer_process_override() {
        for value in [None, Some(""), Some(" \t"), Some("1"), Some(" 1 ")] {
            assert_eq!(parse_enabled(value), Ok(true));
        }
        assert_eq!(parse_enabled(Some("0")), Ok(false));
        assert_eq!(parse_enabled(Some(" 0 ")), Ok(false));
        assert_eq!(parse_enabled(Some("invalid")), Err(()));
    }

    #[test]
    fn renderer_processes_in_tests_require_opt_in() {
        assert!(!enabled());
        {
            let _on = Multiprocess::on();
            assert!(enabled());
        }
        assert!(!enabled());
    }

    #[test]
    fn model_and_limit_settings() {
        assert_eq!(parse_model(None), ProcessModel::Site);
        assert_eq!(parse_model(Some("site")), ProcessModel::Site);
        assert_eq!(parse_model(Some("per-tab")), ProcessModel::PerTab);
        assert_eq!(parse_model(Some(" per-tab ")), ProcessModel::PerTab);
        assert_eq!(parse_model(Some("nonsense")), ProcessModel::Site);
        assert_eq!(parse_limit(None), DEFAULT_LIMIT);
        assert_eq!(parse_limit(Some("5")), 5);
        assert_eq!(parse_limit(Some("0")), DEFAULT_LIMIT);
        assert_eq!(parse_limit(Some("many")), DEFAULT_LIMIT);
    }

    #[test]
    fn choosing_a_process() {
        let t = TestHost::new(ProcessModel::Site, 1);
        let (_a, _) = t.spawn(1, 1, Some(A));
        assert!(can_start_site(2, 1, Some(A)));
        assert!(!can_start_site(2, 1, Some(B)));
        assert!(can_start_site(1, 2, Some(B)));
        assert!(!can_start_site(1, 1, Some(B)));
        assert!(can_start_site(2, 1, Some(sites::INTERNAL)));
    }

    #[test]
    fn private_and_parked_windows_never_join_each_others_renderers() {
        let normal = TestHost::new(ProcessModel::Site, 4);
        let (page, _rx) = normal.spawn(1, 1, Some(A));
        let first = WindowScope::private();
        let (secret, _rx) = normal.spawn(1, 1, Some(A));
        assert!(host().private && secret.process_hosts(A) && !page.process_hosts(A));
        assert_ne!(pid_of(&page), pid_of(&secret));
        {
            let _back = first.parent();
            assert!(page.process_hosts(A) && !secret.process_hosts(A));
            let (other, _rx) = normal.spawn(2, 1, Some(A));
            assert_eq!(pid_of(&page), pid_of(&other));
        }
        assert!(secret.process_hosts(A));
        drop(first);
        assert!(page.process_hosts(A));
        // Even a slow renderer still shutting down cannot join a later window.
        let _next = WindowScope::private();
        assert!(!secret.process_hosts(A) && !page.process_hosts(A));
        assert!(lock(&host().procs).is_empty());
    }

    #[test]
    fn tabs_of_one_site_share_a_process_and_other_sites_do_not() {
        let t = TestHost::new(ProcessModel::Site, 12);
        let (h1, rx1) = t.spawn(1, 1, Some(A));
        let (h2, rx2) = t.spawn(2, 1, Some(A));
        let (h3, rx3) = t.spawn(3, 1, Some(B));
        assert_eq!(pid_of(&h1), pid_of(&h2));
        assert_ne!(pid_of(&h1), pid_of(&h3));
        assert_eq!(t.count(), 2);
        assert!(h1.process_hosts(A) && !h1.process_hosts(B));
        assert!(!process_hosts(pid_of(&h1), 1, 2, A));
        assert!(!process_hosts(pid_of(&h1), 3, 1, A));
        for (h, rx) in [(&h1, &rx1), (&h2, &rx2), (&h3, &rx3)] {
            load(h, "<!doctype html><body>page</body>");
            assert!(has_frame(rx), "every tab renders");
        }
        // Internal pages share one process; opaque documents and keyless tabs never do.
        let (i1, _r) = t.spawn(4, 1, Some(sites::INTERNAL));
        let (i2, _r2) = t.spawn(5, 1, Some(sites::INTERNAL));
        let (o1, _r3) = t.spawn(6, 1, Some(sites::OPAQUE));
        let (o2, _r4) = t.spawn(7, 1, Some(sites::OPAQUE));
        let (n1, _r5) = t.spawn(8, 1, None);
        assert_eq!(pid_of(&i1), pid_of(&i2));
        let others = [pid_of(&o1), pid_of(&o2), pid_of(&n1), pid_of(&i1), pid_of(&h1), pid_of(&h3)];
        let mut sorted = others.to_vec();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), others.len(), "opaque and keyless tabs get processes of their own");
    }

    #[test]
    fn per_tab_model_gives_each_tab_its_own_process() {
        let t = TestHost::new(ProcessModel::PerTab, 12);
        let (h1, _r1) = t.spawn(1, 1, Some(A));
        let (h2, _r2) = t.spawn(2, 1, Some(A));
        assert_ne!(pid_of(&h1), pid_of(&h2));
        assert_eq!(t.count(), 2);
        assert!(site_mode());
        assert!(process_hosts(pid_of(&h1), 1, 1, A));
        assert!(!process_hosts(pid_of(&h1), 1, 1, B));
        assert!(lock(&host().procs).iter().all(|p| p.scope().restrict));
    }

    #[test]
    fn a_full_pool_refuses_another_site_without_widening_either_grant() {
        let t = TestHost::new(ProcessModel::Site, 2);
        let (a1, _ra1) = t.spawn(1, 1, Some(A));
        let (_a2, _ra2) = t.spawn(2, 1, Some(A));
        let (b1, _rb1) = t.spawn(3, 1, Some(B));
        assert_eq!(t.count(), 2);
        assert!(!can_start_site(1, 2, Some(C)), "a second tab still needs A");
        let (sink, _rx) = sink();
        let (_tx, inbox) = channel();
        let mut cfg = config(view());
        cfg.site = Some(C.into());
        let err = start_tab(4, 1, cfg, sink, inbox, Arc::new(AtomicU64::new(0))).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(err.to_string(), sites::FULL);
        assert!(!a1.process_hosts(C) && !b1.process_hosts(C));
        let (a3, _ra3) = t.spawn(5, 1, Some(A));
        assert_eq!(pid_of(&a3), pid_of(&a1));
        assert_eq!(t.count(), 2);
        // B's only tab may leave. Neither its old process nor the spare
        // belongs to a new tab until the retired epoch drains.
        let (c, rc) = t.spawn(3, 2, Some(C));
        assert_ne!(pid_of(&c), pid_of(&b1));
        assert!(!can_start_site(6, 1, Some(B)));
        assert!(!c.process_hosts(B));
        drop(b1);
        load(&c, "<!doctype html><body>new site</body>");
        assert!(has_frame(&rc));
        assert!(c.process_hosts(C));
    }

    #[test]
    fn a_full_pool_admits_another_site_once_a_background_renderer_has_left() {
        let t = TestHost::new(ProcessModel::Site, 2);
        let (_a, _ra) = t.spawn(1, 1, Some(A));
        let (b, _rb) = t.spawn(2, 1, Some(B));
        assert_eq!(t.count(), 2);
        assert!(!can_start_site(3, 1, Some(C)));
        assert!(!sites::wait_admission(3, 1, Some(C), std::time::Duration::from_millis(30)));
        // Discarding the background tab drops its handle.
        drop(b);
        assert!(sites::wait_admission(3, 1, Some(C), std::time::Duration::from_secs(5)));
        let (c, rc) = t.spawn(3, 1, Some(C));
        load(&c, "<!doctype html><body>c</body>");
        assert!(has_frame(&rc));
        assert_eq!(t.count(), 2);
    }

    #[test]
    fn a_crash_of_a_shared_process_reaches_every_tab_in_it() {
        let t = TestHost::new(ProcessModel::Site, 12);
        let (h1, rx1) = t.spawn(1, 1, Some(A));
        let (h2, rx2) = t.spawn(2, 1, Some(A));
        let (h3, rx3) = t.spawn(3, 1, Some(B));
        let pid = pid_of(&h1);
        assert_eq!(pid, pid_of(&h2));
        for (h, rx) in [(&h1, &rx1), (&h2, &rx2), (&h3, &rx3)] {
            load(h, "<!doctype html><title>t</title>");
            assert!(until(rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        }
        // SAFETY: signalling the renderer child this test started.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        for rx in [&rx1, &rx2] {
            let Some(FromContent::Crashed(text)) = until(rx, 20, |m| matches!(m, FromContent::Crashed(_))) else { panic!("no Crashed") };
            assert!(text.contains("signal 9"), "{text}");
        }
        // The other process is unaffected, and the dead one takes no new tab.
        handle_alive(&h3, &rx3);
        let (h4, _rx4) = t.spawn(4, 1, Some(A));
        assert_ne!(pid_of(&h4), pid);
        assert_eq!(t.count(), 2);
    }

    fn handle_alive(handle: &ContentHandle, rx: &Received) {
        assert!(eval(handle, rx, "1 + 1").contains('2'));
    }

    #[test]
    fn closing_one_tab_of_a_shared_process_keeps_the_others() {
        let t = TestHost::new(ProcessModel::Site, 12);
        let (h1, rx1) = t.spawn(1, 1, Some(A));
        let (h2, rx2) = t.spawn(2, 1, Some(A));
        let pid = pid_of(&h1);
        assert_eq!(pid, pid_of(&h2));
        for (h, rx) in [(&h1, &rx1), (&h2, &rx2)] {
            load(h, "<!doctype html><title>t</title>");
            assert!(until(rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        }
        drop(h1);
        assert!(!gone(pid, 1), "the process stays for the other tab");
        handle_alive(&h2, &rx2);
        // A tab started now joins the surviving process.
        let (h3, rx3) = t.spawn(3, 1, Some(A));
        assert_eq!(pid_of(&h3), pid);
        load(&h3, "<!doctype html><title>t</title>");
        assert!(until(&rx3, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        drop(h2);
        drop(h3);
        assert!(gone(pid, 10), "the last tab closes the process");
        assert_eq!(t.count(), 0);
    }

    #[test]
    fn a_hung_tab_is_abandoned_without_killing_its_process() {
        let t = TestHost::new(ProcessModel::Site, 12);
        let (h1, rx1) = t.spawn(1, 1, Some(A));
        let (h2, rx2) = t.spawn(2, 1, Some(A));
        let pid = pid_of(&h1);
        for (h, rx) in [(&h1, &rx1), (&h2, &rx2)] {
            load(h, "<!doctype html><title>t</title>");
            assert!(until(rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        }
        h1.send(ToContent::Eval("for (;;) {}".into()));
        let deadline = Instant::now() + Duration::from_secs(10);
        while h1.busy_since().is_none() {
            assert!(Instant::now() < deadline, "the busy state reaches the browser");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(h1);
        handle_alive(&h2, &rx2);
        assert!(!gone(pid, 1), "the process survives the abandoned tab");
        drop(h2);
        assert!(gone(pid, 15), "the process ends with its last tab even with a hung thread in it");
    }

    /// The UI of a page nobody touches sleeps: the message is what wakes it.
    #[test]
    fn a_tab_that_starts_to_hang_is_reported_once_and_an_idle_one_never() {
        let t = TestHost::new(ProcessModel::Site, 12);
        let (h, rx) = t.spawn(1, 1, Some(A));
        load(&h, "<!doctype html><title>t</title>");
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        assert!(until(&rx, 4, |m| matches!(m, FromContent::Hanging)).is_none(), "an idle page");
        h.send(ToContent::Eval("{ const t = Date.now(); while (Date.now() - t < 6000); }".into()));
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Hanging)).is_some());
        // The bar shows by the UI's own measure too.
        assert!(h.busy_for().is_some_and(|d| d >= crate::gui::HANG_AFTER), "{:?}", h.busy_for());
        let next = until(&rx, 30, |m| matches!(m, FromContent::Hanging | FromContent::EvalResult(_)));
        assert!(matches!(next, Some(FromContent::EvalResult(_))), "reported twice");
    }

    /// The thread that watches for tasks that hang sleeps while there is no
    /// task, and wakes for the next one.
    #[test]
    #[cfg(target_os = "linux")]
    fn an_idle_renderer_does_not_wake_its_watcher_and_a_late_task_still_hangs() {
        // How often the watcher has gone to sleep.
        fn sleeps(pid: u32) -> u64 {
            let task = std::fs::read_dir(format!("/proc/{pid}/task")).unwrap().map(|t| t.unwrap().path())
                .find(|t| std::fs::read_to_string(t.join("comm")).is_ok_and(|name| name.trim_end() == "rabbithole-busy")).expect("the watcher");
            let status = std::fs::read_to_string(task.join("status")).unwrap();
            status.lines().find_map(|l| l.strip_prefix("voluntary_ctxt_switches:")).unwrap().trim().parse().unwrap()
        }
        let t = TestHost::new(ProcessModel::Site, 12);
        let (h, rx) = t.spawn(1, 1, Some(A));
        load(&h, "<!doctype html><title>t</title>");
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        let pid = pid_of(&h);
        for _ in 0..2 {
            // (A page has some work left after its load.)
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                let before = sleeps(pid);
                std::thread::sleep(Duration::from_secs(4));
                if sleeps(pid) == before { break; }
                assert!(Instant::now() < deadline, "the watcher of an idle page goes on waking");
            }
            assert!(h.busy_since().is_none(), "the end of the last task was reported");
            let start = Instant::now();
            h.send(ToContent::Eval("{ const t = Date.now(); while (Date.now() - t < 6000); }".into()));
            let next = until(&rx, 30, |m| matches!(m, FromContent::Hanging | FromContent::EvalResult(_)));
            assert!(matches!(next, Some(FromContent::Hanging)), "not reported");
            assert!(start.elapsed() >= crate::gui::HANG_AFTER - Duration::from_millis(5), "too early: {:?}", start.elapsed());
            assert!(until(&rx, 30, |m| matches!(m, FromContent::EvalResult(_))).is_some());
        }
    }

    /// The page threads of a renderer (their names are cut to 15 bytes).
    #[cfg(target_os = "linux")]
    fn page_threads(pid: u32) -> usize { threads_named(pid, "rabbithole-tab-") }

    #[cfg(target_os = "linux")]
    fn threads_named(pid: u32, start: &str) -> usize {
        std::fs::read_dir(format!("/proc/{pid}/task")).unwrap()
            .filter(|t| std::fs::read_to_string(t.as_ref().unwrap().path().join("comm")).is_ok_and(|name| name.starts_with(start)))
            .count()
    }

    /// A closed tab whose script never ends costs its process nothing for
    /// long, its `pagehide` handler still runs, and the other tab goes on
    /// with a script of its own that takes longer than the closed one had.
    #[test]
    #[cfg(target_os = "linux")]
    fn the_endless_script_of_a_closed_tab_is_stopped_in_a_shared_process() {
        // Draws large enough for the raster threads, which both tabs use: its pixels and the length of the
        // shader's code decide that, while the time of a draw goes with `turns`.
        let draws = |n: &str, turns: u32| format!("{{ const gl = document.createElement('canvas').getContext('webgl'); gl.canvas.width = gl.canvas.height = 1024; gl.viewport(0, 0, 1024, 1024);
            const p = gl.createProgram();
            for (const [kind, source] of [[gl.VERTEX_SHADER, 'attribute vec2 a; varying vec2 v; void main() {{ v = a; gl_Position = vec4(a, 0.0, 1.0); }}'],
                [gl.FRAGMENT_SHADER, 'precision mediump float; varying vec2 v; void main() {{ float x = v.y; for (int i = 0; i < {turns}; i++) x = sin(x * 3.0 + v.x); gl_FragColor = vec4(1.0, x * 0.001, 0.0, 1.0); }}']]) {{
                const s = gl.createShader(kind); gl.shaderSource(s, source); gl.compileShader(s); gl.attachShader(p, s); }}
            gl.linkProgram(p); gl.useProgram(p); gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
            gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
            const a = gl.getAttribLocation(p, 'a'); gl.vertexAttribPointer(a, 2, gl.FLOAT, false, 0, 0); gl.enableVertexAttribArray(a);
            const px = new Uint8Array(4);
            for (let i = 0; i < {n}; i++) {{ gl.drawArrays(gl.TRIANGLES, 0, 3); gl.readPixels(9, 9, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); }}
            'red ' + px[0] }}");
        let endless_draws = draws("Infinity", 10);
        for endless in ["for (;;) {}", "for (;;) { try { for (;;) {} } catch (e) {} }", "const f = () => Promise.resolve().then(f); f()", "for (;;) localStorage.setItem('k', String(Math.random()))", &endless_draws] {
            let t = TestHost::new(ProcessModel::Site, 12);
            let (h1, rx1) = t.spawn(1, 1, Some(A));
            let (h2, rx2) = t.spawn(2, 1, Some(A));
            let pid = pid_of(&h1);
            assert_eq!(pid, pid_of(&h2));
            for (h, rx) in [(&h1, &rx1), (&h2, &rx2)] {
                load(h, "<!doctype html><title>t</title>");
                assert!(until(rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
            }
            assert!(eval(&h1, &rx1, "addEventListener('pagehide', () => localStorage.setItem('left', 'yes')); 1 + 1").contains('2'));
            // (A thread a page has just started still has the page's name.)
            let counted = Instant::now();
            while page_threads(pid) != 2 {
                assert!(counted.elapsed() < Duration::from_secs(10), "{} page threads", page_threads(pid));
                std::thread::sleep(Duration::from_millis(20));
            }
            h1.send(ToContent::Eval(endless.into()));
            let deadline = Instant::now() + Duration::from_secs(10);
            while h1.busy_since().is_none() {
                assert!(Instant::now() < deadline, "the busy state reaches the browser");
                std::thread::sleep(Duration::from_millis(20));
            }
            let closed = Instant::now();
            drop(h1);
            let went_on = eval(&h2, &rx2, "{ const t = Date.now(); let n = 0; while (Date.now() - t < 7000) n++; 'went on ' + (n > 0) }");
            assert!(went_on.contains("went on true"), "{endless}: {went_on}");
            while page_threads(pid) != 1 {
                assert!(closed.elapsed() < Duration::from_secs(20), "the thread of the closed tab goes on: {endless}");
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(eval(&h2, &rx2, "'left ' + localStorage.getItem('left')").contains("left yes"), "{endless}");
            // Nothing the tabs share is left locked or missing.
            assert!(eval(&h2, &rx2, "localStorage.setItem('k', 'mine'); 'k ' + localStorage.getItem('k')").contains("k mine"), "{endless}");
            // (A script of the console has ten seconds of processor time.)
            let drawn = eval(&h2, &rx2, &draws("3", 2));
            assert!(drawn.contains("red 255"), "{endless}: {drawn}");
            assert!(threads_named(pid, "webgl-raster") > 0, "{endless}: the draws used the raster threads");
            assert!(!gone(pid, 1), "the process survives");
        }
    }

    #[test]
    fn a_tab_moving_to_another_site_ends_in_a_new_process_and_renders() {
        let t = TestHost::new(ProcessModel::Site, 12);
        let (old, rx) = t.spawn(1, 1, Some(A));
        load(&old, "<!doctype html><title>a</title>");
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        let old_pid = pid_of(&old);
        // What the UI does: a new handle (new epoch) for the target's key, then the old one is dropped.
        let (new, rx2) = t.spawn(1, 2, Some(B));
        drop(old);
        assert_ne!(pid_of(&new), old_pid);
        load(&new, "<!doctype html><body style='margin:0;background:#00f'>b</body>");
        let blue = Color::rgb(0, 0, 255).to_u32();
        let frame = until(&rx2, 30, |m| matches!(m, FromContent::Frame(f) if f.pixel(100, 5) == Some(blue)));
        assert!(frame.is_some(), "the page renders in the new process");
        assert!(gone(old_pid, 10), "the old process ended with its only tab");
    }

    #[test]
    fn a_tab_moving_between_sites_of_one_process_keeps_the_others_running() {
        let t = TestHost::new(ProcessModel::Site, 12);
        let (stay, rx_stay) = t.spawn(1, 1, Some(A));
        let (moving, _rx) = t.spawn(2, 1, Some(A));
        let shared_pid = pid_of(&stay);
        let (moved, _rx2) = t.spawn(2, 2, Some(B));
        drop(moving);
        assert_ne!(pid_of(&moved), shared_pid);
        load(&stay, "<!doctype html><title>t</title>");
        assert!(until(&rx_stay, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        assert!(!gone(shared_pid, 1));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn four_live_frames_reuse_only_the_released_canvas() {
        // (The canvas is what is counted: with the tiles on, canvases are still sent.)
        let _env = ChildEnv::set(&[("RH_TILES_NO_TRANSPORT", "1")]);
        let (handle, rx) = start(config(view()));
        let pixel = |frame: &Frame| frame.canvas.data[5 * frame.canvas.width as usize + 200];
        let color = |red| Color::rgb(red, 0, 0).to_u32();
        let receive = |red| {
            let frame = until(&rx, 15, |m| matches!(m, FromContent::Frame(f) if pixel(f) == color(red)));
            let Some(FromContent::Frame(frame)) = frame else { panic!("missing frame {red}") };
            frame
        };
        load(&handle, "<!doctype html><body style='margin:0;background:#f00'></body>");
        let first = receive(255);
        let paint = |red| {
            handle.send(ToContent::Eval(format!("document.body.style.background='rgb({red},0,0)'")));
            receive(red)
        };
        let second = paint(200);
        let third = paint(150);
        let fourth = paint(100);
        let released = second.canvas.data.as_ptr();
        drop(second);
        let fifth = paint(50);
        assert_eq!(fifth.canvas.data.as_ptr(), released);
        assert_eq!([pixel(&first), pixel(&third), pixel(&fourth)], [color(255), color(150), color(100)]);
    }

    #[test]
    fn frames_arrive_through_shared_memory() {
        let (handle, rx) = start(config(view()));
        load(&handle, "<!doctype html><body style='margin:0;background:#f00'>red</body>");
        let red = Color::rgb(255, 0, 0).to_u32();
        let frame = until(&rx, 30, |m| matches!(m, FromContent::Frame(f) if f.pixel(200, 5) == Some(red)));
        let Some(FromContent::Frame(frame)) = frame else { panic!("no red frame") };
        match &frame.tiles {
            // A tile frame: the changed tiles are views on the granted slots.
            Some(t) => assert!(t.updates.iter().any(|u| matches!(&u.data, crate::gui::content::TileData::Pixels(_))), "tiles come from the transport"),
            None => {
                assert!(matches!(frame.canvas.data, PixelData::Shared(..)), "pixels are backed by the shared mapping");
                assert_eq!((frame.canvas.width as usize * frame.canvas.height as usize), frame.canvas.data.len());
            }
        }
        drop(frame);
        // The released buffer is reused: more frames keep arriving.
        for n in 0..6 {
            handle.send(ToContent::Eval(format!("document.body.style.background='rgb({},0,0)'", 200 + n)));
            assert!(until(&rx, 20, |m| matches!(m, FromContent::Frame(_))).is_some());
        }
    }

    /// A tall page of colour bands, so that several tiles lie under the canvas.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn bands(first: &str) -> String {
        let mut body = format!("<div id=top style='height:300px;background:{first}'></div>");
        for i in 0..40 {
            body.push_str(&format!("<div style='height:120px;background:rgb({},{},{})'></div>", (i * 37) % 256, (i * 91) % 256, (i * 13) % 256));
        }
        format!("<!doctype html><body style='margin:0'>{body}</body>")
    }

    /// The last frame of a run that ends after a second without another.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn settled(rx: &Received, mut frame: Frame) -> Frame {
        while let Some(FromContent::Frame(f)) = until(rx, 1, |m| matches!(m, FromContent::Frame(_))) {
            frame = f;
        }
        frame
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn next_frame(rx: &Received, secs: u64, mut pred: impl FnMut(&Frame) -> bool) -> Frame {
        match until(rx, secs, |m| matches!(m, FromContent::Frame(f) if pred(f))) {
            Some(FromContent::Frame(f)) => f,
            _ => panic!("no matching frame"),
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn tile_frames_arrive_in_slots_and_only_changed_tiles_are_sent_again() {
        use crate::gui::content::TileData;
        let _env = ChildEnv::set(&[("RH_TILES", "1")]);
        let (handle, rx) = start(config(ViewSize::new(600, 500, 1.0)));
        load(&handle, &bands("#f00"));
        let red = Color::rgb(255, 0, 0).to_u32();
        let first = next_frame(&rx, 60, |f| f.tiles.is_some() && f.pixel(10, 5) == Some(red));
        // The margin's tiles come from the background in follow-up frames: take the settled one.
        let first = settled(&rx, first);
        let t1 = first.tiles.as_ref().unwrap();
        assert!(t1.valid() && t1.updates.len() >= 4, "{} tiles", t1.updates.len());
        assert_eq!(first.canvas.width, 0, "a tile frame carries no canvas");
        // Linux shows the granted slots themselves; macOS (chunks) and Windows (copies) hold private tiles.
        let own = |f: &Frame| f.tiles.as_ref().unwrap().updates.iter().filter(|u| matches!(&u.data, TileData::Pixels(_))).count();
        assert!(own(&first) >= 1, "tiles come from the transport, not from a canvas");
        // One band changes colour: the frame lists every tile, but only the changed ones are new views.
        handle.send(ToContent::Eval("document.getElementById('top').style.background='#00f'".into()));
        let blue = Color::rgb(0, 0, 255).to_u32();
        let second = next_frame(&rx, 30, |f| f.tiles.is_some() && f.pixel(10, 5) == Some(blue));
        let second = settled(&rx, second);
        let t2 = second.tiles.as_ref().unwrap();
        assert_eq!(t1.updates.len(), t2.updates.len());
        let mut same = 0;
        for (a, b) in t1.updates.iter().zip(&t2.updates) {
            assert_eq!(a.key, b.key);
            if let (TileData::Pixels(x), TileData::Pixels(y)) = (&a.data, &b.data) {
                if x.same(y) { same += 1; }
            }
        }
        assert!(same >= 1 && same < t2.updates.len(), "{same} of {} tiles unchanged", t2.updates.len());
        // Many more changes than the pool has slots: slots come back as frames are dropped.
        drop((first, second));
        let mut last = None;
        for n in 0..300u32 {
            let c = (n * 7) % 256;
            handle.send(ToContent::Eval(format!("document.getElementById('top').style.background='rgb({c},{c},9)'")));
            let want = Color::rgb(c as u8, c as u8, 9).to_u32();
            let f = next_frame(&rx, 30, |f| f.pixel(10, 5) == Some(want));
            last = Some(f.tiles.is_some());
        }
        assert_eq!(last, Some(true), "frames are still tile frames after 300 changes");
    }

    /// While text is edited or searched for, the frames of a zoomed page come
    /// as one canvas cut into tiles, then as the page's own tiles again: made
    /// earlier, and still no number may go back for the browser.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_zoomed_page_survives_an_edited_field_and_a_search() {
        let _env = ChildEnv::set(&[("RH_TILES", "1")]);
        let (handle, rx) = start(config(ViewSize::new(600, 500, 1.0)));
        load(&handle, &bands("#f00").replace("</body>", "<input id=i style='position:absolute;left:300px;top:40px'><p style='position:absolute;top:400px'>needle</p></body>"));
        let red = Color::rgb(255, 0, 0).to_u32();
        next_frame(&rx, 60, |f| f.tiles.is_some() && f.pixel(10, 5) == Some(red));
        let detail = |f: &Frame| f.tiles.as_ref().is_some_and(|t| t.tree.layers.last().is_some_and(|l| matches!(l.kind, crate::gui::content::TileLayerKind::Detail { .. })));
        let mut n = 0;
        let mut paint = |script: &str, zoomed: bool| {
            n += 20;
            handle.send(ToContent::Eval(format!("document.getElementById('top').style.background='rgb({n},9,9)';{script}")));
            let want = Color::rgb(n, 9, 9).to_u32();
            next_frame(&rx, 30, |f| f.tiles.is_some() && f.pixel(10, 5) == Some(want) && detail(f) == zoomed);
        };
        for _ in 0..2 {
            handle.send(ToContent::VisualViewport { scale: 3.0, x: 50.0, y: 20.0, pinching: false });
            paint("", true);
            paint("i.focus()", true);
            paint("i.value+='x'", true);
            paint("i.blur()", true);
            handle.send(ToContent::Find("needle".into()));
            paint("", true);
            handle.send(ToContent::Find(String::new()));
            paint("", true);
            handle.send(ToContent::VisualViewport { scale: 1.0, x: 0.0, y: 0.0, pinching: false });
            paint("", false);
        }
    }

    /// The sharp picture is the last layer of the tree. When a layer before it
    /// goes away it takes that one's place, with tiles made before the last
    /// ones of the layer that was there.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_zoomed_page_survives_a_layer_that_goes_away() {
        use crate::gui::content::TileLayerKind;
        let _env = ChildEnv::set(&[("RH_TILES", "1")]);
        let (handle, rx) = start(config(ViewSize::new(600, 500, 1.0)));
        load(&handle, &bands("#f00").replace("</body>", "<div id=bar style='position:fixed;left:0;right:0;bottom:0;height:200px;background:linear-gradient(90deg,#0f0,#00f)'></div></body>"));
        let layers = |f: &Frame| f.tiles.as_ref().map(|t| (t.tree.layers.len(), t.tree.layers.last().is_some_and(|l| matches!(l.kind, TileLayerKind::Detail { .. })))).unwrap_or_default();
        let first = next_frame(&rx, 60, |f| layers(f) == (2, false));
        settled(&rx, first);
        handle.send(ToContent::VisualViewport { scale: 3.0, x: 0.0, y: 0.0, pinching: false });
        let zoomed = next_frame(&rx, 30, |f| layers(f) == (3, true));
        settled(&rx, zoomed);
        // The bar is below what the zoomed screen shows: only its own tiles are made again.
        handle.send(ToContent::Eval("bar.style.background='linear-gradient(90deg,#ff0,#00f)'".into()));
        let changed = next_frame(&rx, 30, |f| layers(f) == (3, true));
        let changed = settled(&rx, changed);
        let numbers = |f: &Frame, layer: u16| f.tiles.as_ref().unwrap().updates.iter().filter(|u| u.key.layer == layer).map(|u| ((u.key.col, u.key.row), u.gen)).collect::<std::collections::HashMap<_, _>>();
        let (bar, detail) = (numbers(&changed, 1), numbers(&changed, 2));
        assert!(detail.iter().any(|(k, gen)| bar.get(k).is_some_and(|b| b > gen)), "a tile of the bar is newer than the sharp one in its place: {bar:?} {detail:?}");
        handle.send(ToContent::Eval("bar.style.display='none'".into()));
        next_frame(&rx, 30, |f| layers(f) == (2, true));
        assert_eq!(eval(&handle, &rx, "1+1"), "2", "the page's process is still there");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn without_tile_slots_frames_are_whole_canvases() {
        let _env = ChildEnv::set(&[("RH_TILES", "1"), ("RH_TILES_MAX_GRANTS", "0")]);
        let (handle, rx) = start(config(ViewSize::new(600, 500, 1.0)));
        load(&handle, &bands("#f00"));
        let red = Color::rgb(255, 0, 0).to_u32();
        let f = next_frame(&rx, 60, |f| f.pixel(10, 5) == Some(red));
        assert!(f.tiles.is_none() && f.canvas.width > 0, "a canvas frame");
        handle.send(ToContent::Eval("document.getElementById('top').style.background='#00f'".into()));
        let blue = Color::rgb(0, 0, 255).to_u32();
        next_frame(&rx, 30, |f| f.tiles.is_none() && f.pixel(10, 5) == Some(blue));
    }

    /// Tiles are numbered up to a limit: a longer page is shown further down too.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_window_past_the_last_tile_is_shown_as_a_canvas() {
        const TALL: u32 = 1_100_000;
        let _env = ChildEnv::set(&[("RH_TILES", "1")]);
        let (handle, rx) = start(config(ViewSize::new(600, 500, 1.0)));
        load(&handle, &format!("<!doctype html><body style='margin:0'><div style='height:{TALL}px'></div><div id=end style='height:4000px;background:#f00'></div></body>"));
        next_frame(&rx, 60, |f| f.tiles.is_some());
        handle.send(ToContent::Scroll { x: 0.0, y: TALL as f32 + 3500.0 });
        let red = Color::rgb(255, 0, 0).to_u32();
        next_frame(&rx, 60, |f| f.scroll.1 > TALL as f32 && f.tiles.is_none() && f.pixel(10, 5) == Some(red));
        handle.send(ToContent::Eval("document.getElementById('end').style.background='#00f'".into()));
        let blue = Color::rgb(0, 0, 255).to_u32();
        next_frame(&rx, 30, |f| f.pixel(10, 5) == Some(blue));
        // And tiles again at the top.
        handle.send(ToContent::Scroll { x: 0.0, y: 0.0 });
        next_frame(&rx, 30, |f| f.scroll.1 == 0.0 && f.tiles.is_some());
    }

    /// A renderer with the tiled rendering setting as given and `RH_TILES` as given
    /// (empty: not set): are its frames tile frames (`true`) or canvases (`false`)?
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn frames_are_tiles(setting: bool, env: &str, tiles: bool) {
        let _env = ChildEnv::set(&[("RH_TILES", env)]);
        let mut cfg = config(ViewSize::new(600, 500, 1.0));
        cfg.settings.tiles = setting;
        let (handle, rx) = start(cfg);
        load(&handle, &bands("#f00"));
        let red = Color::rgb(255, 0, 0).to_u32();
        if tiles {
            next_frame(&rx, 60, |f| f.tiles.is_some() && f.pixel(10, 5) == Some(red));
        } else {
            let f = next_frame(&rx, 60, |f| f.pixel(10, 5) == Some(red));
            assert!(f.tiles.is_none() && f.canvas.width > 0, "setting {setting}, RH_TILES '{env}': a canvas frame");
            // Later frames stay canvases too.
            handle.send(ToContent::Eval("document.getElementById('top').style.background='#00f'".into()));
            let blue = Color::rgb(0, 0, 255).to_u32();
            let f = next_frame(&rx, 30, |f| f.pixel(10, 5) == Some(blue));
            assert!(f.tiles.is_none(), "still canvases");
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_tiled_rendering_setting_reaches_the_renderer() {
        frames_are_tiles(true, "", true);
        frames_are_tiles(false, "", false);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_explicit_rh_tiles_wins_over_the_setting() {
        frames_are_tiles(true, "0", false);
        frames_are_tiles(false, "1", true);
    }

    #[test]
    fn tab_panic_reports_crashed() {
        let (handle, rx) = start(config(view()));
        load(&handle, "<!doctype html><title>t</title>");
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        handle.send(ToContent::Crash);
        let Some(FromContent::Crashed(text)) = until(&rx, 20, |m| matches!(m, FromContent::Crashed(_))) else { panic!("no Crashed") };
        assert!(text.contains("deliberate content thread crash"), "{text}");
    }

    fn crash_by_signal(signal: i32, expected: &str) {
        let (handle, rx) = start(config(view()));
        load(&handle, "<!doctype html><title>t</title>");
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        let pid = handle.renderer_pid().unwrap() as i32;
        let deadline = Instant::now() + Duration::from_secs(20);
        let text = loop {
            // The Rust runtime's SIGSEGV handler consumes a signal that was
            // not a fault and restores the default action: send again.
            // SAFETY: signalling the renderer child this test started.
            unsafe { libc::kill(pid, signal) };
            if let Some(FromContent::Crashed(text)) = until(&rx, 1, |m| matches!(m, FromContent::Crashed(_))) {
                break text;
            }
            assert!(Instant::now() < deadline, "no crash report");
        };
        assert!(text.starts_with("renderer process "), "{text}");
        assert!(text.contains(expected), "{text}");
        assert!(gone(pid as u32, 10));
    }

    #[test]
    fn sigkill_reports_signal_9() {
        crash_by_signal(libc::SIGKILL, "signal 9");
    }

    #[test]
    fn sigsegv_reports_signal_11() {
        crash_by_signal(libc::SIGSEGV, "signal 11 (SIGSEGV)");
    }

    #[test]
    fn cookies_are_shared_with_the_browser_jar() {
        let jar = Arc::new(Mutex::new(CookieJar::default()));
        let mut cfg = config(view());
        cfg.loader.fetcher.cookies = Some(jar.clone());
        let (handle, rx) = start(cfg);
        load(&handle, "<!doctype html><title>c</title>");
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        let url = Url::parse("https://example.test/").unwrap();
        jar.lock().unwrap().store_from_script(&url, "fromjar=2; path=/");
        assert!(eval(&handle, &rx, "document.cookie").contains("fromjar=2"));
        eval(&handle, &rx, "document.cookie = 'fromrenderer=1; path=/'; 1");
        assert!(jar.lock().unwrap().script_cookies(&url).contains("fromrenderer=1"));
    }

    #[test]
    fn dropping_the_handle_ends_the_renderer_and_a_hung_one_is_killed() {
        let (handle, rx) = start(config(view()));
        load(&handle, "<!doctype html><title>t</title>");
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        let pid = handle.renderer_pid().unwrap();
        drop(handle);
        assert!(gone(pid, 10), "renderer exits when the handle is dropped");

        let (handle, rx) = start(config(view()));
        load(&handle, "<!doctype html><title>t</title>");
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        let pid = handle.renderer_pid().unwrap();
        handle.send(ToContent::Eval("for (;;) {}".into()));
        let deadline = Instant::now() + Duration::from_secs(10);
        while handle.busy_since().is_none() {
            assert!(Instant::now() < deadline, "the busy state reaches the browser");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(handle);
        assert!(gone(pid, 15), "a hung renderer is killed when the UI abandons it");
    }

    /// From a normal window and from a private one. (An address with a user
    /// name is not one a renderer may save; the loader's tests have it.)
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn the_mark_of_a_download_holds_no_address_in_any_window() {
        use crate::gui::loader::{tests::{is_plain_mark, origin_mark}, DownloadEvent};
        let (port, seen) = recording_server(|_, _| {
            b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 5\r\nConnection: close\r\n\r\nbytes".to_vec()
        });
        let dir = std::env::temp_dir().join(format!("rh-ipc-mark-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t = TestHost::new(ProcessModel::Site, 12);
        for private in [false, true] {
            let _window = private.then(WindowScope::private);
            assert_eq!(host().private, private);
            let mut cfg = config(view());
            cfg.settings.download_dir = dir.clone();
            let (handle, rx) = t.spawn_with(1, 1, Some("http://127.0.0.1"), cfg);
            handle.send(ToContent::SaveUrl(u(&format!("http://127.0.0.1:{port}/f{private}.bin?token=secret#part"))));
            let mut saved = None;
            let done = until(&rx, 30, |m| {
                if let FromContent::Download(DownloadEvent::Started { path, .. }) = m { saved = Some(path.clone()); }
                matches!(m, FromContent::Download(DownloadEvent::Done { .. }))
            });
            assert!(matches!(done, Some(FromContent::Download(DownloadEvent::Done { error: None, .. }))), "private={private}");
            let path = saved.unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"bytes");
            is_plain_mark(&origin_mark(&path).expect("a mark"));
        }
        assert_eq!(seen.lock().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_url_downloads_in_the_browser() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(1) {
                let mut stream = stream.unwrap();
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let body = "downloaded bytes";
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"f.bin\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
        });
        let dir = std::env::temp_dir().join(format!("rh-ipc-download-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut cfg = config(view());
        cfg.settings.download_dir = dir.clone();
        let (handle, rx) = start(cfg);
        handle.send(ToContent::SaveUrl(Url::parse(&format!("http://127.0.0.1:{port}/f.bin")).unwrap()));
        let done = until(&rx, 30, |m| matches!(m, FromContent::Download(crate::gui::loader::DownloadEvent::Done { .. })));
        let Some(FromContent::Download(crate::gui::loader::DownloadEvent::Done { error, .. })) = done else { panic!("no download") };
        assert_eq!(error, None);
        assert_eq!(std::fs::read_to_string(dir.join("f.bin")).unwrap(), "downloaded bytes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The process of the page may not write files: what it prints comes here.
    #[test]
    fn the_pdf_of_a_page_comes_to_the_browser() {
        let (handle, rx) = start(config(view()));
        handle.send(ToContent::LoadHtml { html: "<body style='height:5000px'>text".into(), url: Url::parse("about:blank").unwrap(), push_history: false });
        until(&rx, 30, |m| matches!(m, FromContent::Frame(_))).expect("a frame");
        handle.send(ToContent::PrintPdf);
        let mut pdf = Vec::new();
        loop {
            let Some(FromContent::Pdf { bytes, pages }) = until(&rx, 60, |m| matches!(m, FromContent::Pdf { .. })) else { panic!("no PDF") };
            pdf.extend(bytes);
            if let Some(pages) = pages { break assert!(pages >= 2); }
        }
        assert!(pdf.starts_with(b"%PDF-1.4") && pdf.trim_ascii_end().ends_with(b"%%EOF"));
    }

    #[test]
    fn frames_with_unusable_numbers_are_dropped() {
        let mut frame = Frame {
            remote_revision: 0,
            mattes: Default::default(),
            backdrop: Default::default(),
            unders: Default::default(),
            seq: 1,
            video: Vec::new(),
            layers: Vec::new(),
            raster_timing: None,
            canvas: Arc::new(Pixels::default()),
            tiles: None,
            origin: (0.0, 0.0),
            scale: 1.0,
            scroll: (0.0, 0.0),
            content: (1.0, 1.0), min_scroll_x: 0.0,
            background: Color::WHITE,
            #[cfg(target_os = "android")]
            hold_scroll: false,
            #[cfg(target_os = "android")]
            remote_revision: 0,
            scroll_containers: Arc::new(Vec::new()), touch_areas: Default::default(),
            blocked_buttons: Arc::new(Vec::new()),
        };
        assert!(sane(&frame));
        for bad in [f32::NAN, f32::INFINITY, 0.0, -1.0, 1e35] {
            frame.scale = bad;
            assert!(!sane(&frame));
        }
        frame.scale = 1.0;
        frame.origin.1 = f32::NAN;
        assert!(!sane(&frame));
    }

    // ------------------------------------------------ broker and site policy

    use super::super::renderer;
    use super::super::wire::from_bytes as decode;
    use rabbithole_engine::net::fetch::ApiBodyStream;
    use rabbithole_engine::net::websocket::{accept_key, read_frame};
    use rabbithole_engine::net::{CredentialsMode, Destination, RequestMode, WebSocket, WsEvent, WsMessage};

    fn u(s: &str) -> Url {
        Url::parse_absolute(s).unwrap()
    }

    fn file_url(path: &std::path::Path) -> Url {
        u(&format!("file://{}", path.display()))
    }

    /// Serve every connection on a thread of its own: `handler(request head, stream)`.
    fn serve_conn(handler: impl Fn(String, TcpStream) + Send + Sync + 'static) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handler = Arc::new(handler);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let handler = handler.clone();
                std::thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        match stream.read(&mut byte) {
                            Ok(1) => head.push(byte[0]),
                            _ => return,
                        }
                    }
                    handler(String::from_utf8_lossy(&head).to_string(), stream);
                });
            }
        });
        port
    }

    fn header_of(head: &str, name: &str) -> Option<String> {
        head.lines().skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    }

    fn path_of(head: &str) -> String {
        head.split_whitespace().nth(1).unwrap_or("/").to_string()
    }

    fn respond(stream: &mut TcpStream, content_type: &str, extra: &str, body: &[u8]) {
        let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
    }

    /// A browser-side process with no renderer behind it: the renderer end of
    /// its channel is for the test to drive.
    fn rig(keys: &[&str], restrict: bool, cfg: &ContentConfig) -> (Arc<Process>, Arc<Channel>) {
        let (browser_end, renderer_end) = Channel::pair().unwrap();
        let channel = Arc::new(browser_end);
        let (out, out_rx) = channel_of();
        assert!(keys.len() <= 1, "test renderers follow the single site rule");
        let process = Arc::new(Process {
            selection: LocalSelection::default(),
            partition: None,
            frame_site: None,
            channel: channel.clone(),
            cookie_lease: CookieLease::new(cfg.loader.fetcher.cookies.as_ref(), &out),
            out,
            child: Mutex::new(None),
            shutting_down: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            tabs: Mutex::new(HashMap::new()),
            cookies: cfg.loader.fetcher.cookies.clone().map(LocalCookieBroker),
            pid: 4242,
            key: keys.first().map(|k| k.to_string()),
            retiring: AtomicBool::new(false),
            left: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            restrict,
            net: Mutex::new(net_settings(cfg)),
            local: cfg.local_storage.clone(),
            storage: FileStorageBroker::shared(cfg.local_storage.clone(), cfg.indexed_db.clone()),
            cache_storage: cfg.cache_storage.clone(),
            flush_pending: AtomicBool::new(false),
            leaving: Default::default(),
            streams: Mutex::new(HashMap::new()),
            active: AtomicUsize::new(0),
            refused: Mutex::new(HashSet::new()),
            net_tabs: Mutex::new(HashMap::new()),
            orb_media: Default::default(),
            sandbox: Mutex::new(None),
            #[cfg(target_os = "linux")]
            video_bytes: Arc::new(AtomicUsize::new(0)),
            #[cfg(target_os = "macos")]
            frame_bytes: ChunkBudget::new(MAX_FRAME_PROCESS_BYTES),
            #[cfg(target_os = "macos")]
            video_bytes: ChunkBudget::new(crate::gui::ipc::media::MAX_VIDEO_PROCESS_BYTES),
            overlay: Mutex::new(OverlayStats::default()),
            audio: Mutex::new(None),
            #[cfg(test)]
            reports: Mutex::new(Vec::new()),
        });
        let writer = channel.clone();
        std::thread::spawn(move || writer_loop(writer, out_rx));
        let reader = process.clone();
        std::thread::spawn(move || reader_loop(reader));
        (process, Arc::new(renderer_end))
    }

    /// The test's end of a [`rig`]: sends what a renderer would, collects what the browser answers.
    struct Raw {
        chan: Arc<Channel>,
        rx: Receiver<ToRenderer>,
    }

    impl Raw {
        fn new(chan: Arc<Channel>) -> Raw {
            let (tx, rx) = channel();
            let reader = chan.clone();
            std::thread::spawn(move || {
                while let Ok(Some(m)) = reader.recv() {
                    if let Ok(msg) = decode::<ToRenderer>(&m.payload) {
                        if tx.send(msg).is_err() {
                            return;
                        }
                    }
                }
            });
            Raw { chan, rx }
        }

        fn send(&self, msg: &ToBrowser) {
            self.chan.send(KIND_TO_BROWSER, &to_bytes(msg), &[]).unwrap();
        }

        fn notify(&self, call: RpcCall) {
            self.send(&ToBrowser::Call { id: 0, tab: 0, epoch: 0, call });
        }

        fn next(&self, wait: Duration) -> Option<ToRenderer> {
            self.rx.recv_timeout(wait).ok()
        }

        fn call(&self, id: u64, call: RpcCall) -> RpcReply {
            self.send(&ToBrowser::Call { id, tab: 0, epoch: 0, call });
            loop {
                match self.next(Duration::from_secs(10)) {
                    Some(ToRenderer::Reply { id: got, payload }) if got == id => return payload,
                    Some(_) => {}
                    None => panic!("no reply to call {id}"),
                }
            }
        }

        /// Run a request and read its whole body, acknowledging as a renderer would.
        fn fetch(&self, id: u64, req: Request) -> Result<(NetHeadData, Vec<u8>), FetchError> {
            self.send(&ToBrowser::NetStart { id, req, cancellable: false, has_redirect_check: false });
            let mut head = None;
            let mut body = Vec::new();
            loop {
                match self.next(Duration::from_secs(20)).expect("the browser answers") {
                    ToRenderer::NetHead { id: got, result } if got == id => match result {
                        Ok(h) => head = Some(h),
                        Err(e) => return Err(e),
                    },
                    ToRenderer::NetData { id: got, chunk } if got == id => {
                        self.send(&ToBrowser::NetAck { id, bytes: chunk.len() as u32 });
                        body.extend_from_slice(&chunk);
                    }
                    ToRenderer::NetEnd { id: got, error } if got == id => {
                        assert_eq!(error, None);
                        return Ok((head.expect("head before end"), body));
                    }
                    _ => {}
                }
            }
        }
    }

    fn image_request(url: &str, initiator: Option<&str>) -> Request {
        let mut r = Request::get(u(url)).with_dest(Destination::Image);
        r.set_client(initiator.map_or_else(Initiator::default, |i| Initiator::of(&u(i))));
        r
    }

    /// A server that records `(path, cookie header)` and answers `/set*` with a cookie.
    fn cookie_server(seen: Arc<Mutex<Vec<(String, String)>>>) -> u16 {
        serve_conn(move |head, mut stream| {
            let path = path_of(&head);
            seen.lock().unwrap().push((path.clone(), header_of(&head, "cookie").unwrap_or_default()));
            let extra = if path.starts_with("/set") { "Set-Cookie: planted=1; Path=/\r\n" } else { "" };
            respond(&mut stream, "text/plain", extra, b"ok");
        })
    }

    fn cfg_with_jar() -> (ContentConfig, Arc<Mutex<CookieJar>>) {
        let jar = Arc::new(Mutex::new(CookieJar::default()));
        let mut cfg = config(view());
        cfg.loader.fetcher.cookies = Some(jar.clone());
        (cfg, jar)
    }

    #[test]
    fn requests_carry_the_browsers_cookies_only_for_the_processs_own_sites() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let port = cookie_server(seen.clone());
        let own = format!("http://127.0.0.1:{port}/");
        let foreign = "http://localhost:1/";
        let (cfg, jar) = cfg_with_jar();
        jar.lock().unwrap().store_from_script(&u(&own), "sid=secret; path=/");
        let (_process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let cookie_of = |path: &str| seen.lock().unwrap().iter().rev().find(|(p, _)| p == path).map(|(_, c)| c.clone()).expect(path);

        raw.fetch(1, image_request(&format!("{own}own"), Some(&own))).unwrap();
        assert_eq!(cookie_of("/own"), "sid=secret", "an own initiator gets the cookie");
        raw.fetch(2, image_request(&format!("{own}none"), None)).unwrap();
        // Cross-site, so no Lax cookie; `plan_net`'s tests cover that credentials stay allowed.
        assert_eq!(cookie_of("/none"), "", "no initiator is cross-site");
        raw.fetch(3, image_request(&format!("{own}foreign"), Some(foreign))).unwrap();
        assert_eq!(cookie_of("/foreign"), "", "a spoofed foreign initiator sends no cookie");
        raw.fetch(4, image_request(&format!("{own}set-foreign"), Some(foreign))).unwrap();
        assert!(!jar.lock().unwrap().script_cookies(&u(&own)).contains("planted"), "and stores none");
        raw.fetch(5, image_request(&format!("{own}set-own"), Some(&own))).unwrap();
        assert!(jar.lock().unwrap().script_cookies(&u(&own)).contains("planted=1"), "an own request stores the response's cookie");
        // A navigation to an own site keeps its cookies whatever linked to it.
        let mut nav = Request::get(u(&format!("{own}nav"))).with_dest(Destination::Document);
        nav.set_client(Initiator::of(&u(foreign)));
        raw.fetch(6, nav).unwrap();
        assert!(cookie_of("/nav").contains("sid=secret"));
        // A script request from a foreign initiator is evaluated without credentials.
        let mut script = Request::get(u(&format!("{own}script"))).with_dest(Destination::Empty).with_mode(RequestMode::Cors, CredentialsMode::Include);
        script.set_client(Initiator::of(&u(foreign)));
        let _ = raw.fetch(7, script);
        assert_eq!(cookie_of("/script"), "");
    }

    #[test]
    fn requests_for_other_schemes_and_oversized_ones_are_refused() {
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let secret = std::env::temp_dir().join(format!("rh-ipc-secret-{}", std::process::id()));
        std::fs::write(&secret, "private").unwrap();
        let file = file_url(&secret).to_string();
        // One id per request: the browser frees a stream's id only after its
        // thread ends, a moment after the answer, and refuses a reused id.
        for (n, url) in [file.as_str(), "about:home", "rabbithole://settings", "ws://127.0.0.1/", "data:text/plain,x"].into_iter().enumerate() {
            let result = raw.fetch(10 + n as u64, Request::get(u(url)));
            assert!(matches!(&result, Err(FetchError::Other(m)) if m.contains("refused")), "{url}: {result:?}");
        }
        let mut huge = Request::post(u("http://127.0.0.1:9/"), rabbithole_engine::net::Body { content_type: "x".into(), data: vec![0; policy::MAX_BODY + 1] });
        huge.set_client(Initiator::of(&u("http://127.0.0.1/")));
        let big = raw.fetch(20, huge);
        assert!(big.is_err(), "{big:?}");
        // The refusals were logged once per kind and the process lives on.
        assert!(lock(&process.refused).contains("network"), "{:?}", lock(&process.refused));
        assert!(matches!(raw.call(12, RpcCall::CookieScript { url: u("http://127.0.0.1/") }), RpcReply::Cookies { .. }));
        let _ = std::fs::remove_file(secret);
    }

    #[test]
    fn script_cookies_and_request_cookies_are_checked() {
        let (cfg, jar) = cfg_with_jar();
        let own = u("http://127.0.0.1/");
        jar.lock().unwrap().store_from_script(&own, "a=1; path=/");
        jar.lock().unwrap().store_from_script(&u("http://localhost/"), "b=2; path=/");
        let (_process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let text = |reply: RpcReply| match reply {
            RpcReply::Text(t) => t,
            RpcReply::Cookies { text, .. } => Some(text),
            other => panic!("{other:?}"),
        };
        assert_eq!(text(raw.call(1, RpcCall::CookieScript { url: own.clone() })).as_deref(), Some("a=1"));
        assert_eq!(text(raw.call(2, RpcCall::CookieScript { url: u("http://localhost/") })).as_deref(), Some(""), "another site: empty");
        raw.notify(RpcCall::CookieStoreScript { url: u("http://localhost/"), value: "evil=1; path=/".into() });
        raw.notify(RpcCall::CookieStoreScript { url: own.clone(), value: "mine=1; path=/".into() });
        // Calls run in order: this one sees both writes.
        assert!(text(raw.call(3, RpcCall::CookieScript { url: own.clone() })).unwrap().contains("mine=1"));
        assert!(!jar.lock().unwrap().script_cookies(&u("http://localhost/")).contains("evil"));
        // The request-cookie calls are not served at all (they would hand out HttpOnly cookies).
        let ctx = rabbithole_engine::net::CookieContext::new(&Initiator::Browser, &own, true, "GET");
        assert_eq!(text(raw.call(4, RpcCall::CookieRequestHeader { url: own.clone(), ctx: ctx.clone() })), None);
        raw.notify(RpcCall::CookieStoreResponse { url: own.clone(), ctx, values: vec!["sneaky=1".into()] });
        assert!(!text(raw.call(5, RpcCall::CookieScript { url: own })).unwrap().contains("sneaky"));
    }

    #[test]
    fn cache_storage_checks_process_scope_and_survives_a_renderer_swap() {
        use rabbithole_engine::script::{CacheCall, CacheReply};
        let (cfg, _jar) = cfg_with_jar();
        let own = "http://127.0.0.1:8080";
        let foreign = "http://localhost:8080";
        let open = |origin: &str| RpcCall::Cache { origin: origin.into(), call: CacheCall::Open("test".into()) };
        let find = |origin: &str| RpcCall::Cache { origin: origin.into(), call: CacheCall::Find("test".into()) };
        {
            let (_process, end) = rig(&["http://127.0.0.1"], true, &cfg);
            let raw = Raw::new(end);
            assert!(matches!(raw.call(1, open(own)), RpcReply::Cache(CacheReply::Id(Some(_)))));
            assert!(matches!(raw.call(2, open(foreign)), RpcReply::Cache(CacheReply::Denied)));
            assert!(matches!(raw.call(3, find("null")), RpcReply::Cache(CacheReply::Denied)));
        }
        let (_process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        assert!(matches!(raw.call(1, find(own)), RpcReply::Cache(CacheReply::Id(Some(_)))));
        assert!(matches!(raw.call(2, find("http://127.0.0.1:8081")), RpcReply::Cache(CacheReply::Id(None))));
        let (_other, end) = rig(&["http://localhost"], true, &cfg);
        let other = Raw::new(end);
        assert!(matches!(other.call(1, find(own)), RpcReply::Cache(CacheReply::Denied)));
        assert!(matches!(other.call(2, find(foreign)), RpcReply::Cache(CacheReply::Id(None))));
    }

    #[test]
    fn session_storage_is_the_calling_tabs_for_the_processs_own_origins() {
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let tabs = [add_tab(&process, 1, 1), add_tab(&process, 2, 1)];
        let raw = Raw::new(end);
        let (own, foreign) = ("http://127.0.0.1:1", "http://localhost:1");
        let area = |tab: usize| tabs[tab].session_storage.clone();
        area(0).lock().unwrap().set(foreign, "theirs", Some("secret"));
        area(0).lock().unwrap().set(own, "mine", Some("first"));
        area(1).lock().unwrap().set(own, "mine", Some("second"));
        let call = |id: u64, tab: u64, epoch: u64, call: RpcCall| {
            raw.send(&ToBrowser::Call { id, tab, epoch, call });
            loop {
                match raw.next(Duration::from_secs(10)) {
                    Some(ToRenderer::Reply { id: got, payload }) if got == id => return payload,
                    Some(_) => {}
                    None => panic!("no reply to call {id}"),
                }
            }
        };
        let load = |id: u64, tab: u64, epoch: u64, origin: &str| match call(id, tab, epoch, RpcCall::SessionLoad { origin: origin.into() }) {
            RpcReply::Entries(entries) => entries.into_iter().map(|(_, value)| value).collect::<Vec<_>>(),
            RpcReply::None => Vec::new(),
            other => panic!("{other:?}"),
        };
        assert_eq!(load(1, 1, 1, own), ["first"]);
        assert_eq!(load(2, 2, 1, own), ["second"]);
        assert!(load(3, 1, 1, foreign).is_empty(), "an origin of another site");
        assert!(load(4, 1, 1, "null").is_empty());
        assert!(load(5, 3, 1, own).is_empty(), "a tab this process does not show");
        assert!(load(6, 1, 2, own).is_empty(), "an epoch this process does not show");
        for (id, spelled) in [(20, "http://127.0.0.1:1/"), (21, "HTTP://127.0.0.1:1"), (22, "http://user@127.0.0.1:1")] {
            area(0).lock().unwrap().set(spelled, "k", Some("other spelling"));
            assert!(load(id, 1, 1, spelled).is_empty(), "{spelled}");
        }
        let room = |id: u64, origin: &str, growth: u64| match call(id, 1, 1, RpcCall::SessionRoom { origin: origin.into(), growth }) {
            RpcReply::Id(room) => room,
            other => panic!("{other:?}"),
        };
        assert!(room(23, own, 100).is_some_and(|room| room >= 100));
        assert_eq!(room(24, own, rabbithole_engine::SESSION_TAB_QUOTA as u64 + 1), None);
        assert_eq!(room(25, foreign, 1), None);
        let send = |tab: u64, call: RpcCall| raw.send(&ToBrowser::Call { id: 0, tab, epoch: 1, call });
        let set = |origin: &str, key: &str, value: &str| RpcCall::SessionSet { origin: origin.into(), key: key.into(), value: Some(value.into()) };
        send(1, set(foreign, "planted", "x"));
        send(1, set(own, "written", "y"));
        send(1, set(own, "huge", &"v".repeat(policy::MAX_STORAGE_VALUE + 1)));
        // Two values of 3 MiB characters do not both fit in the 5 MiB area.
        send(2, set(own, "big", &"b".repeat(3 * 1024 * 1024)));
        send(2, set(own, "more", &"m".repeat(3 * 1024 * 1024)));
        send(1, RpcCall::SessionClear { origin: foreign.into() });
        // In order: once this answers, the writes above were handled.
        assert_eq!(load(7, 1, 1, own).len(), 2);
        let (first, second) = (area(0), area(1));
        let (mut first, mut second) = (first.lock().unwrap(), second.lock().unwrap());
        assert_eq!(first.get(own, "written").as_deref(), Some("y"));
        assert_eq!(first.get(own, "huge"), None, "over the size bound");
        assert_eq!(first.get(foreign, "planted"), None);
        assert_eq!(first.get(foreign, "theirs").as_deref(), Some("secret"), "a foreign clear changes nothing");
        assert_eq!(second.get(own, "written"), None, "the other tab's area");
        assert!(second.get(own, "big").is_some());
        assert_eq!(second.get(own, "more"), None, "over the quota");
        assert_eq!(cfg.local_storage.lock().unwrap().get(own, "written"), None, "not localStorage");
    }

    #[test]
    fn storage_is_served_only_for_the_processs_own_origins() {
        let (cfg, _jar) = cfg_with_jar();
        let local = cfg.local_storage.clone();
        local.lock().unwrap().set("http://localhost:1", "theirs", Some("secret"));
        local.lock().unwrap().set("http://127.0.0.1:1", "mine", Some("v"));
        let (_process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let entries = |reply: RpcReply| match reply {
            RpcReply::Entries(e) => e,
            other => panic!("{other:?}"),
        };
        assert_eq!(entries(raw.call(1, RpcCall::LocalLoad { origin: "http://127.0.0.1:1".into() })), vec![("mine".to_string(), "v".to_string())]);
        assert!(entries(raw.call(2, RpcCall::LocalLoad { origin: "http://localhost:1".into() })).is_empty());
        assert!(entries(raw.call(3, RpcCall::LocalLoad { origin: "null".into() })).is_empty());
        let set = |origin: &str, key: &str, value: Option<&str>| raw.notify(RpcCall::LocalSet { origin: origin.into(), key: key.into(), value: value.map(str::to_string) });
        set("http://localhost:1", "planted", Some("x"));
        set("http://127.0.0.1:1", "written", Some("y"));
        set("http://127.0.0.1:1", "huge", Some(&"v".repeat(policy::MAX_STORAGE_VALUE + 1)));
        raw.notify(RpcCall::LocalClear { origin: "http://localhost:1".into() });
        // In order: once this answers, the writes above were handled.
        assert!(!entries(raw.call(4, RpcCall::LocalLoad { origin: "http://127.0.0.1:1".into() })).is_empty());
        let mut local = local.lock().unwrap();
        assert_eq!(local.get("http://127.0.0.1:1", "written").as_deref(), Some("y"));
        assert_eq!(local.get("http://127.0.0.1:1", "huge"), None, "over the size bound");
        assert_eq!(local.get("http://localhost:1", "planted"), None);
        assert_eq!(local.get("http://localhost:1", "theirs").as_deref(), Some("secret"), "a foreign clear changes nothing");
        drop(local);
        // IndexedDB: legacy writes are refused for both foreign and own origins.
        let done = |reply: RpcReply| match reply {
            RpcReply::Done(r) => r,
            other => panic!("{other:?}"),
        };
        let refused = Err("refused by the browser".to_string());
        assert_eq!(done(raw.call(5, RpcCall::IdbSave { origin: "http://localhost:1".into(), name: "\"d\"".into(), snapshot: vec![1, 2, 3] })), refused);
        let own = done(raw.call(6, RpcCall::IdbSave { origin: "http://127.0.0.1:1".into(), name: "\"d\"".into(), snapshot: vec![1, 2, 3] }));
        assert_eq!(own, refused);
        assert!(matches!(raw.call(7, RpcCall::IdbLoad { origin: "http://localhost:1".into() }), RpcReply::Snapshots(s) if s.is_empty()));
        assert_eq!(done(raw.call(8, RpcCall::IdbDelete { origin: "http://localhost:1".into(), name: "\"d\"".into() })), refused);
        let own = "http://127.0.0.1:1";
        let other = "http://localhost:1";
        assert_eq!(done(raw.call(9, RpcCall::IdbDelete { origin: own.into(), name: "\"d\"".into() })), refused);
        let idb = |id, origin: &str, change| {
            match raw.call(id, RpcCall::IdbChange { origin: origin.into(), name: "\"d\"".into(), revision: 0, change }) {
                RpcReply::IdbChange(result) => result,
                other => panic!("{other:?}"),
            }
        };
        let denied = (0, "refused by the browser".to_owned());
        assert_eq!(idb(10, other, IdbChange::Check).unwrap_err(), denied);
        assert!(idb(11, own, IdbChange::Check).is_ok());
        let invalid = idb(12, own, IdbChange::Replace(vec![1, 2, 3])).unwrap_err();
        assert_ne!(invalid, denied, "authorized snapshot reaches validation");
        assert_eq!(idb(13, own, IdbChange::Stores(Vec::new())).unwrap_err(), denied);
        let queue = IdbChange::Queue {
            connection: 1, generation: 1, version: 1, write: true, scope: vec!["a".into()],
        };
        assert_eq!(idb(14, other, queue).unwrap_err(), denied);
    }

    #[test]
    fn indexed_db_releases_transaction_on_channel_loss() {
        use rabbithole_engine::IdbChangeReply::{Applied, Ticket};
        let (cfg, _jar) = cfg_with_jar();
        let (first, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let a = Raw::new(end);
        let (_second, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let b = Raw::new(end);
        let origin = "http://127.0.0.1:1";
        let name = "\"d\"";
        let call = |renderer: &Raw, id, revision, change| {
            match renderer.call(id, RpcCall::IdbChange { origin: origin.into(), name: name.into(), revision, change }) {
                RpcReply::IdbChange(result) => result,
                other => panic!("{other:?}"),
            }
        };
        // One RHIDB v1 store, opaque to the browser.
        let mut data = b"RHIDB\0\x01".to_vec();
        data.extend(to_bytes(&((origin.to_owned(), name.to_owned()), (1u64, 1u64), ("a".to_owned(), "x".to_owned()))));
        let Applied { generation, revision } = call(&a, 1, 0, IdbChange::Replace(data)).unwrap() else { panic!() };
        let queue = IdbChange::Queue {
            connection: 1, generation, version: 1, write: true, scope: vec!["a".into()],
        };
        let Ticket { ticket: owner, .. } = call(&a, 2, revision, queue.clone()).unwrap() else { panic!() };
        let start = |ticket| IdbChange::Start { connection: 1, ticket };
        assert!(matches!(call(&a, 3, revision, start(owner)), Ok(Ticket { started: true, .. })));
        // A renderer's connection ID is local to that renderer.
        assert!(call(&b, 1, revision, start(owner)).is_err());
        let Ticket { ticket: waiting, .. } = call(&b, 2, revision, queue).unwrap() else { panic!() };
        assert!(matches!(call(&b, 3, revision, start(waiting)), Ok(Ticket { started: false, .. })));
        a.chan.shutdown();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !first.exited.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(first.exited.load(Ordering::SeqCst));
        assert!(matches!(call(&b, 4, revision, start(waiting)), Ok(Ticket { started: true, .. })));
        b.chan.shutdown();
    }

    #[test]
    fn file_reads_need_a_file_process() {
        let dir = std::env::temp_dir().join(format!("rh-ipc-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "file body").unwrap();
        let url = file_url(&dir.join("a.txt"));
        let (cfg, _jar) = cfg_with_jar();
        let (_p, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let web = Raw::new(end);
        assert!(matches!(web.call(1, RpcCall::ReadFile { url: url.clone() }), RpcReply::File(Err(FetchError::Other(m))) if m.contains("refused")));
        let (p2, end2) = rig(&[sites::FILE], true, &cfg);
        let file = Raw::new(end2);
        // Even a local process has no ambient permission before selection.
        assert!(matches!(file.call(4, RpcCall::ReadFile { url: url.clone() }), RpcReply::File(Err(_))));
        p2.selection.select(&url);
        std::fs::write(dir.join("b.txt"), "not selected").unwrap();
        let other = file_url(&dir.join("b.txt"));
        p2.selection.select(&other);
        assert!(matches!(file.call(5, RpcCall::ReadFile { url: other }), RpcReply::File(Err(_))));
        match file.call(1, RpcCall::ReadFile { url: url.clone() }) {
            RpcReply::File(Ok(r)) => assert_eq!(r.body, b"file body"),
            other => panic!("{other:?}"),
        }
        // Only file: URLs, and only through this call.
        assert!(matches!(file.call(2, RpcCall::ReadFile { url: u("http://127.0.0.1/") }), RpcReply::File(Err(FetchError::UnsupportedScheme(_)))));
        let result = file.fetch(3, Request::get(url));
        assert!(result.is_err(), "NetStart never reads files, even for a file process");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_the_user_opens_reaches_this_device_before_it_commits() {
        use rabbithole_engine::net::local_network::LocalNetwork;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let script = u(&format!("http://127.0.0.1:{}/s.js", listener.local_addr().unwrap().port()));
        std::thread::spawn(move || for mut conn in listener.incoming().flatten() {
            let _ = conn.read(&mut [0; 2048]);
            let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nContent-Length: 2\r\nConnection: close\r\n\r\n1;");
        });
        let dir = std::env::temp_dir().join(format!("rh-ipc-own-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.html"), "own").unwrap();
        let file = file_url(&dir.join("a.html"));
        let (mut cfg, _jar) = cfg_with_jar();
        cfg.loader.fetcher.local_network = Some(LocalNetwork::default());
        let (process, end) = rig(&[sites::FILE], true, &cfg);
        process.selection.select(&file);
        let (entry, _rx) = rig_tab(&process, 1, 1, &cfg, &file.to_string());
        let raw = Raw::new(end);
        let ask = |id| {
            raw.send(&ToBrowser::NetTab { id, tab: 1, epoch: 1, restrictions: Default::default() });
            raw.fetch(id, Request::get(script.clone()).from_client(Initiator::Opaque(Some(file.clone()))).with_dest(Destination::Script)).is_ok()
        };
        // Reading a file the tab was not sent to says nothing of its document.
        assert!(matches!(raw.call(1, RpcCall::ReadFile { url: file.clone() }), RpcReply::File(Ok(_))));
        assert!(!ask(2));
        {
            let mut document = lock(&entry.document);
            document.sent(&ToContent::Navigate { request: Request::get(file.clone()).from_client(Initiator::Browser), push_history: true });
            let load = document.loads.sent();
            assert!(document.accept_load(&FromContent::LoadSeen(load)));
        }
        assert!(!ask(3), "nothing was delivered yet");
        assert!(matches!(raw.call(4, RpcCall::ReadFile { url: file.clone() }), RpcReply::File(Ok(_))));
        assert!(ask(5));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_preconnect_needs_a_tab_of_the_process_and_an_address_a_request_could_have() {
        let listener = || {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.set_nonblocking(true).unwrap();
            let url = u(&format!("http://127.0.0.1:{}/", l.local_addr().unwrap().port()));
            (l, url)
        };
        let ((unknown, to_unknown), (named, to_named), (good, to_good)) = (listener(), listener(), listener());
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let _tab = rig_tab(&process, 1, 1, &cfg, "http://127.0.0.1/");
        let raw = Raw::new(end);
        let page = Initiator::of(&u("http://127.0.0.1/"));
        let mut with_login = to_named.clone();
        with_login.username = "a".into();
        raw.send(&ToBrowser::Preconnect { tab: 9, epoch: 1, url: to_unknown, initiator: page.clone(), restrictions: Default::default() });
        raw.send(&ToBrowser::Preconnect { tab: 1, epoch: 1, url: with_login, initiator: page.clone(), restrictions: Default::default() });
        raw.send(&ToBrowser::Preconnect { tab: 1, epoch: 1, url: to_good, initiator: page, restrictions: Default::default() });
        // Messages are served in order: the good one arriving means the others
        // were judged.
        let deadline = Instant::now() + Duration::from_secs(10);
        while good.accept().is_err() {
            assert!(Instant::now() < deadline, "no connection");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(unknown.accept().is_err() && named.accept().is_err());
        assert!(lock(&process.refused).contains("network"));
    }

    /// A preconnect is one of the process's requests while it lasts, and there
    /// is none when many are under way.
    #[test]
    fn a_preconnect_takes_a_slot_that_is_free() {
        let listener = || {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.set_nonblocking(true).unwrap();
            let url = u(&format!("http://127.0.0.1:{}/", l.local_addr().unwrap().port()));
            (l, url)
        };
        let ((first, to_first), (second, to_second)) = (listener(), listener());
        let (cfg, _jar) = cfg_with_jar();
        let (process, _end) = rig(&["http://127.0.0.1"], true, &cfg);
        let _tab = rig_tab(&process, 1, 1, &cfg, "http://127.0.0.1/");
        let page = Initiator::of(&u("http://127.0.0.1/"));
        let held: Vec<HeldSlot> = (0..PRECONNECT_SLOTS).map(|_| {
            assert!(process.take_slot());
            HeldSlot(process.clone())
        }).collect();
        preconnect(&process, 1, 1, to_first, page.clone(), Default::default());
        assert_eq!(process.active.load(Ordering::SeqCst), PRECONNECT_SLOTS);
        drop(held);
        preconnect(&process, 1, 1, to_second, page, Default::default());
        let deadline = Instant::now() + Duration::from_secs(10);
        let until = |what: &str, done: &dyn Fn() -> bool| {
            while !done() {
                assert!(Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        until("no connection", &|| second.accept().is_ok());
        until("its slot was kept", &|| process.active.load(Ordering::SeqCst) == 0);
        assert!(first.accept().is_err());
    }

    #[test]
    fn preconnects_of_a_tab_are_limited_in_time() {
        let mut rate = PreconnectRate::default();
        let now = Instant::now();
        assert!((0..MAX_PRECONNECTS).all(|_| rate.allow(now)));
        assert!(!rate.allow(now));
        assert!(rate.allow(now + PRECONNECT_WINDOW));
    }

    #[test]
    fn a_big_body_streams_under_a_window_and_arrives_whole() {
        const SIZE: usize = 8 * 1024 * 1024;
        let port = serve_conn(|_head, mut stream| {
            let body: Vec<u8> = (0..SIZE).map(|i| (i % 251) as u8).collect();
            respond(&mut stream, "application/octet-stream", "Cache-Control: no-store\r\n", &body);
        });
        let (cfg, _jar) = cfg_with_jar();
        let (_p, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let page = format!("http://127.0.0.1:{port}/");
        raw.send(&ToBrowser::NetStart { id: 1, req: image_request(&format!("{page}big"), Some(&page)), cancellable: false, has_redirect_check: false });
        // Without acknowledgements the browser stops at the window.
        let mut data = Vec::new();
        let mut head = false;
        while let Some(msg) = raw.next(Duration::from_millis(700)) {
            match msg {
                ToRenderer::NetHead { result, .. } => head = result.is_ok(),
                ToRenderer::NetData { chunk, .. } => {
                    assert!(chunk.len() <= NET_CHUNK);
                    data.extend_from_slice(&chunk);
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(head);
        let received = data.len();
        assert!(received >= NET_WINDOW && received < NET_WINDOW + 2 * NET_CHUNK, "stalled at {received} bytes, window {NET_WINDOW}");
        // Acknowledge it all and read the rest.
        raw.send(&ToBrowser::NetAck { id: 1, bytes: received as u32 });
        loop {
            match raw.next(Duration::from_secs(20)).expect("the stream goes on") {
                ToRenderer::NetData { chunk, .. } => {
                    assert!(!chunk.is_empty() && chunk.len() <= NET_CHUNK);
                    raw.send(&ToBrowser::NetAck { id: 1, bytes: chunk.len() as u32 });
                    data.extend_from_slice(&chunk);
                }
                ToRenderer::NetEnd { error, .. } => {
                    assert_eq!(error, None);
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(data.len(), SIZE);
        assert!(data.iter().enumerate().all(|(i, b)| *b == (i % 251) as u8), "the body arrived intact and in order");
    }

    /// A renderer that sends pieces without end, or a frame that names others
    /// than it sent, costs the browser no more than two frames' worth.
    #[test]
    fn hostile_under_pieces_are_bounded_and_wrong_ones_left_out() {
        use rabbithole_engine::{MatteBuilder, MattePixels, RemoteUnder, UnderPiece, MAX_UNDER_BYTES, MAX_UNDER_PIECES, UNDER_PIECE};
        let area = UNDER_PIECE * UNDER_PIECE;
        let pixels = |area: u32, runs: u32| -> MattePixels {
            let mut b = MatteBuilder::default();
            for i in 0..runs { b.push(0xff00_0000 | i, if i + 1 == runs { area - i } else { 1 }); }
            b.finish()
        };
        // No two pixels alike: the byte limit is reached first.
        let noise = pixels(area, area);
        let mut store = UnderStore::default();
        for stamp in 0..2000 { store.put(stamp, noise.clone()); }
        assert_eq!(store.pieces.len(), 2 * MAX_UNDER_BYTES / noise.wire_bytes());
        assert_eq!(store.bytes, store.pieces.len() * noise.wire_bytes());
        // Flat ones: the count.
        let mut store = UnderStore::default();
        for stamp in 0..20_000 { store.put(stamp, pixels(area, 1)); }
        assert_eq!(store.pieces.len(), 2 * MAX_UNDER_PIECES);
        // The same stamp again does not count twice.
        let mut store = UnderStore::default();
        for _ in 0..3 { store.put(7, noise.clone()); }
        store.put(8, pixels(12, 3));
        assert_eq!(store.bytes, noise.wire_bytes() + 3 * 8);
        // One never sent, one of another size, and two good ones.
        let piece = |stamp, width, height| UnderPiece { stamp, offset: (0, 0), width, height, pixels: MattePixels::default() };
        let mut unders = Arc::new(vec![RemoteUnder { id: 1, layer: 0, pieces: vec![piece(99, 4, 3), piece(7, 4, 3), piece(8, 4, 3), piece(8, 6, 2)] }]);
        store.fill(&mut unders);
        assert_eq!(unders[0].pieces.iter().map(|p| (p.stamp, p.width, p.pixels.len())).collect::<Vec<_>>(), [(8, 4, 12), (8, 6, 12)]);
        // What the frame did not name is gone, and its bytes with it.
        assert_eq!((store.pieces.len(), store.bytes), (1, 3 * 8));
        store.fill(&mut Arc::default());
        assert_eq!((store.pieces.len(), store.bytes), (0, 0));
    }

    #[test]
    fn hostile_stream_messages_are_ignored_and_a_reused_id_is_refused() {
        let port = serve_conn(|_h, mut stream| {
            std::thread::sleep(Duration::from_millis(500));
            respond(&mut stream, "text/plain", "", b"slow");
        });
        let (cfg, _jar) = cfg_with_jar();
        let (_p, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let page = format!("http://127.0.0.1:{port}/");
        raw.send(&ToBrowser::NetAck { id: 77, bytes: u32::MAX });
        raw.send(&ToBrowser::NetCancel { id: 78 });
        raw.send(&ToBrowser::RedirectCheckReply { id: 79, allow: true });
        raw.send(&ToBrowser::WsData { id: 80, bytes: vec![1; 10] });
        raw.send(&ToBrowser::WsClose { id: 81 });
        raw.send(&ToBrowser::NetStart { id: 5, req: image_request(&page, Some(&page)), cancellable: false, has_redirect_check: false });
        raw.send(&ToBrowser::NetStart { id: 5, req: image_request(&page, Some(&page)), cancellable: false, has_redirect_check: false });
        let mut errors = 0;
        let mut ends = 0;
        while let Some(msg) = raw.next(Duration::from_secs(5)) {
            match msg {
                ToRenderer::NetHead { result: Err(_), .. } => errors += 1,
                ToRenderer::NetEnd { .. } => {
                    ends += 1;
                    break;
                }
                _ => {}
            }
        }
        assert_eq!((errors, ends), (1, 1), "the second start with the same id fails, the first completes");
        // The process still answers.
        assert!(matches!(raw.call(1, RpcCall::CookieScript { url: u("http://127.0.0.1/") }), RpcReply::Cookies { .. }));
    }

    /// The renderer's network code running in this process against a
    /// browser-side process: the real `RemoteNetworkBroker`, over a channel pair.
    fn bridge(keys: &[&str], cfg: &ContentConfig) -> (Fetcher, Arc<Process>) {
        let (process, end) = rig(keys, true, cfg);
        let (net, rpc) = renderer::connect_for_tests(end);
        (renderer::browser_fetcher_for_tests(&net, &rpc), process)
    }

    fn wait_idle(process: &Process) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while process.active.load(Ordering::SeqCst) != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(process.active.load(Ordering::SeqCst), 0, "every stream slot was released");
    }

    #[test]
    fn the_renderer_broker_follows_redirects_and_asks_the_redirect_check() {
        let port = serve_conn(|head, mut stream| match path_of(&head).as_str() {
            "/r" => {
                let to = header_of(&head, "host").unwrap().replace("127.0.0.1", "localhost");
                let _ = stream.write_all(format!("HTTP/1.1 302 Found\r\nLocation: http://{to}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes());
            }
            _ => respond(&mut stream, "text/plain", "", b"final"),
        });
        let (cfg, _jar) = cfg_with_jar();
        let (renderer_fetcher, _p) = bridge(&["http://127.0.0.1"], &cfg);
        let page = format!("http://127.0.0.1:{port}/");
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let check = |allow: bool, seen: Arc<Mutex<Vec<String>>>| {
            RedirectCheck(Arc::new(move |url: &Url| {
                seen.lock().unwrap().push(url.host.clone());
                !allow
            }))
        };
        let mut req = image_request(&format!("{page}r"), Some(&page));
        req.redirect_check = Some(check(true, seen.clone()));
        let ok = renderer_fetcher.request(&req).unwrap();
        assert_eq!(ok.body, b"final");
        assert_eq!(*seen.lock().unwrap(), vec!["localhost".to_string()], "the browser asked about the redirect target");
        // A check that blocks the target makes the request fail.
        seen.lock().unwrap().clear();
        req.redirect_check = Some(check(false, seen.clone()));
        assert!(renderer_fetcher.request(&req).is_err());
        assert_eq!(seen.lock().unwrap().len(), 1);
        // No check: the redirect is followed in the browser.
        req.redirect_check = None;
        assert_eq!(renderer_fetcher.request(&req).unwrap().body, b"final");
    }

    #[test]
    fn a_stream_is_aborted_here_when_no_thread_can_be_made() {
        for made in [false, true] {
            let stream = NetStream::new(None, true);
            let (tx, rx) = channel();
            *lock(&stream.abort) = Some(Box::new(move || tx.send(std::thread::current().id()).unwrap()));
            stream.cancel_with(|abort| made && spawn_stream_thread("test-abort".into(), abort));
            // (Once: the sender goes with the abort.)
            let ran: Vec<_> = rx.iter().collect();
            assert_eq!(ran.len(), 1, "a thread: {made}");
            assert_eq!(ran[0] == std::thread::current().id(), !made);
            assert!(lock(&stream.state).cancelled && lock(&stream.abort).is_none());
        }
    }

    #[test]
    fn a_cancelled_fetch_stops_the_servers_writes() {
        let broken = Arc::new(AtomicBool::new(false));
        let flag = broken.clone();
        let port = serve_conn(move |_head, mut stream| {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nCache-Control: no-store\r\nContent-Length: 4000000000\r\n\r\n");
            loop {
                if stream.write_all(&[7u8; 16384]).is_err() {
                    flag.store(true, Ordering::SeqCst);
                    return;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let (cfg, _jar) = cfg_with_jar();
        let (renderer_fetcher, process) = bridge(&["http://127.0.0.1"], &cfg);
        let page = format!("http://127.0.0.1:{port}/");
        let r = renderer_fetcher.fetch_api_stream_async(image_request(&format!("{page}s"), Some(&page))).recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        let body: ApiBodyStream = r.body.unwrap();
        for _ in 0..3 {
            let c = body.read().recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
            assert!(!c.is_empty());
        }
        body.cancel();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !broken.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(broken.load(Ordering::SeqCst), "the server's write failed after the cancel");
        wait_idle(&process);
    }

    #[test]
    fn a_big_body_reads_to_the_end_and_a_dropped_one_frees_the_browsers_thread() {
        let port = serve_conn(|_h, mut stream| respond(&mut stream, "application/octet-stream", "Cache-Control: no-store\r\n", &vec![3u8; 8 * 1024 * 1024]));
        let (cfg, _jar) = cfg_with_jar();
        let (renderer_fetcher, process) = bridge(&["http://127.0.0.1"], &cfg);
        let page = format!("http://127.0.0.1:{port}/");
        let mut s = renderer_fetcher.request_stream(&image_request(&format!("{page}big"), Some(&page))).unwrap();
        let mut got = Vec::new();
        s.reader.read_to_end(&mut got).unwrap();
        assert_eq!(got.len(), 8 * 1024 * 1024);
        let mut s = renderer_fetcher.request_stream(&image_request(&format!("{page}big"), Some(&page))).unwrap();
        let mut some = [0u8; 100];
        s.reader.read_exact(&mut some).unwrap();
        drop(s);
        wait_idle(&process);
    }

    fn ws_frame(op: u8, data: &[u8]) -> Vec<u8> {
        let mut f = vec![0x80 | op];
        match data.len() {
            n if n < 126 => f.push(n as u8),
            n if n < 65536 => {
                f.push(126);
                f.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                f.push(127);
                f.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        f.extend_from_slice(data);
        f
    }

    /// Greets with the cookie and Origin it saw, then echoes text frames.
    fn ws_server() -> u16 {
        serve_conn(|head, mut stream| {
            let key = header_of(&head, "sec-websocket-key").unwrap();
            let cookie = header_of(&head, "cookie").unwrap_or_default();
            let origin = header_of(&head, "origin").unwrap_or_default();
            let resp = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", accept_key(&key));
            stream.write_all(resp.as_bytes()).unwrap();
            stream.write_all(&ws_frame(0x1, format!("cookie:{cookie};origin:{origin}").as_bytes())).unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            loop {
                let Ok(frame) = read_frame(&mut reader, 1 << 20) else { break };
                match frame.opcode {
                    0x1 => stream.write_all(&ws_frame(0x1, &frame.payload)).unwrap(),
                    0x8 => {
                        let _ = stream.write_all(&ws_frame(0x8, &frame.payload));
                        break;
                    }
                    _ => {}
                }
            }
        })
    }

    #[test]
    fn websockets_run_through_the_broker_with_the_initiator_rule() {
        let port = ws_server();
        let (cfg, jar) = cfg_with_jar();
        let page = u(&format!("http://127.0.0.1:{port}/"));
        jar.lock().unwrap().store_from_script(&page, "ws=1; path=/");
        let (renderer_fetcher, process) = bridge(&["http://127.0.0.1"], &cfg);
        let url = u(&format!("ws://127.0.0.1:{port}/chat"));
        let t = Duration::from_secs(10);
        let ws = WebSocket::connect(&renderer_fetcher, &url, &[], &Initiator::of(&page), None).unwrap();
        assert!(matches!(ws.next_event(t), Some(WsEvent::Open { .. })));
        let origin = format!("http://127.0.0.1:{port}");
        assert_eq!(ws.next_event(t), Some(WsEvent::Message(WsMessage::Text(format!("cookie:ws=1;origin:{origin}")))));
        ws.send_text("héllo").unwrap();
        assert_eq!(ws.next_event(t), Some(WsEvent::Message(WsMessage::Text("héllo".into()))));
        // A frame bigger than one channel chunk goes both ways in pieces.
        let big = "x".repeat(300_000);
        ws.send_text(&big).unwrap();
        assert_eq!(ws.next_event(t), Some(WsEvent::Message(WsMessage::Text(big))));
        ws.close(Some(1000), "bye").unwrap();
        assert!(matches!(ws.next_event(t), Some(WsEvent::Close { code: 1000, .. })));
        // A renderer cannot present an unrelated site as the origin of a
        // handshake. The valid connection above also checked the actual
        // Origin, cookie and bidirectional streaming on this same bridge.
        let foreign = u("http://localhost:1/");
        let ws = WebSocket::connect(&renderer_fetcher, &url, &[], &Initiator::of(&foreign), None).unwrap();
        assert!(matches!(ws.next_event(t), Some(WsEvent::Error(message)) if message.contains("refused")));
        assert!(matches!(ws.next_event(t), Some(WsEvent::Close { code: 1006, was_clean: false, .. })));
        drop(ws);
        wait_idle(&process);
    }

    #[test]
    fn a_socket_opens_only_to_a_canonical_address_on_an_open_port() {
        let heads = Arc::new(Mutex::new(Vec::new()));
        let seen = heads.clone();
        let port = serve_conn(move |head, mut stream| {
            lock(&seen).push(path_of(&head));
            let accept = accept_key(&header_of(&head, "sec-websocket-key").unwrap_or_default());
            let _ = stream.write_all(format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").as_bytes());
        });
        let (cfg, _jar) = cfg_with_jar();
        let own = u(&format!("ws://127.0.0.1:{port}/good"));
        let connect = |change: &dyn Fn(&mut Url)| {
            let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
            let raw = Raw::new(end);
            let mut url = own.clone();
            change(&mut url);
            raw.send(&ToBrowser::WsConnect { id: 1, url, protocols: Vec::new(), initiator: Initiator::of(&u("http://127.0.0.1/")) });
            let answer = loop {
                match raw.next(Duration::from_secs(20)) {
                    Some(ToRenderer::WsOpen { id: 1, result }) => break Some(result.is_ok()),
                    Some(_) => {}
                    // The browser ended the channel: the message was no message.
                    None => break None,
                }
            };
            (answer, process.closing.load(Ordering::SeqCst))
        };
        assert_eq!(connect(&|_| ()).0, Some(true));
        assert_eq!(connect(&|url| url.port = Some(25)).0, Some(false), "a restricted port");
        for bad in ["/a b", "/a\r\nb", "a"] {
            assert_eq!(connect(&|url| url.path = bad.into()), (None, true), "{bad:?}");
        }
        assert_eq!(connect(&|url| url.query = Some("a\r\nb".into())), (None, true));
        assert_eq!(connect(&|url| url.host = "127.0.0.1/a".into()), (None, true));
        assert_eq!(*lock(&heads), ["/good"]);
    }

    #[test]
    fn the_renderer_broker_reads_files_only_in_a_file_process() {
        let dir = std::env::temp_dir().join(format!("rh-ipc-bridge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x.txt"), "xyz").unwrap();
        let url = file_url(&dir.join("x.txt"));
        let (cfg, _jar) = cfg_with_jar();
        let (web, _p) = bridge(&["https://example.test"], &cfg);
        assert!(web.fetch(&url).is_err());
        let (file, local) = bridge(&[sites::FILE], &cfg);
        assert!(file.fetch(&url).is_err());
        local.selection.select(&url);
        assert_eq!(file.fetch(&url).unwrap().body, b"xyz");
        let _ = std::fs::remove_dir_all(dir);
    }

    // ------------------------------------------------- real renderer processes

    fn eval_until(handle: &ContentHandle, rx: &Received, expr: &str, needle: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let text = eval(handle, rx, expr);
            if text.contains(needle) {
                return text;
            }
            assert!(Instant::now() < deadline, "{expr} never contained {needle}: {text}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn navigate(handle: &ContentHandle, url: &str) {
        handle.send(ToContent::Navigate { request: Request::get(u(url)), push_history: true });
    }

    const KEY_127: &str = "http://127.0.0.1";

    #[test]
    fn a_page_with_an_image_a_stylesheet_and_a_fetch_loads_through_the_broker() {
        let png = rabbithole_engine::net::base64_decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==").unwrap();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        let port = serve_conn(move |head, mut stream| {
            let path = path_of(&head);
            log.lock().unwrap().push(path.clone());
            match path.as_str() {
                "/s.css" => respond(&mut stream, "text/css", "", b"body{background:#0000ff}"),
                "/i.png" => respond(&mut stream, "image/png", "", &png),
                "/data" => respond(&mut stream, "text/plain", "", b"fetched"),
                _ => respond(
                    &mut stream,
                    "text/html",
                    "",
                    b"<!doctype html><html><head><link rel=stylesheet href=/s.css></head><body style='margin:0'><img src=/i.png width=10 height=10><script>fetch('/data').then(r=>r.text()).then(t=>{window.__t=t})</script></body></html>",
                ),
            }
        });
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = t.spawn(1, 1, Some(KEY_127));
        navigate(&handle, &format!("http://127.0.0.1:{port}/"));
        let blue = Color::rgb(0, 0, 255).to_u32();
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Frame(f) if f.pixel(100, 5) == Some(blue))).is_some(), "the stylesheet applied");
        eval_until(&handle, &rx, "window.__t", "fetched");
        eval_until(&handle, &rx, "document.images[0].naturalWidth", "1");
        let seen = seen.lock().unwrap().clone();
        for path in ["/", "/s.css", "/i.png", "/data"] {
            assert!(seen.iter().any(|p| p == path), "{path} was requested: {seen:?}");
        }
    }

    #[test]
    fn response_cookies_land_in_the_browser_jar_and_come_back_and_http_only_ones_stay_hidden() {
        let port = serve_conn(move |head, mut stream| {
            if path_of(&head) == "/echo" {
                let cookie = header_of(&head, "cookie").unwrap_or_default();
                return respond(&mut stream, "text/plain", "Cache-Control: no-store\r\n", cookie.as_bytes());
            }
            respond(
                &mut stream,
                "text/html",
                "Set-Cookie: sid=abc; Path=/\r\nSet-Cookie: hid=1; Path=/; HttpOnly\r\n",
                b"<!doctype html><body><script>fetch('/echo').then(r=>r.text()).then(t=>{window.__c=t})</script></body>",
            );
        });
        let (cfg, jar) = cfg_with_jar();
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = t.spawn_with(1, 1, Some(KEY_127), cfg);
        navigate(&handle, &format!("http://127.0.0.1:{port}/"));
        let echoed = eval_until(&handle, &rx, "window.__c", "sid=abc");
        assert!(echoed.contains("hid=1"), "the browser sent the HttpOnly cookie: {echoed}");
        let page = u(&format!("http://127.0.0.1:{port}/"));
        assert!(jar.lock().unwrap().script_cookies(&page).contains("sid=abc"), "the cookie is in the browser's jar");
        let script_view = eval(&handle, &rx, "document.cookie");
        assert!(script_view.contains("sid=abc") && !script_view.contains("hid"), "{script_view}");
        // And the renderer can set cookies for its own site.
        eval(&handle, &rx, "document.cookie='fromscript=1; path=/'; 1");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !jar.lock().unwrap().script_cookies(&page).contains("fromscript=1") {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Scripts that read `document.cookie` in a loop ask the browser once,
    /// and still see every change: their own at once, and any other no later
    /// than whatever tells them of it.
    #[test]
    fn repeated_cookie_reads_ask_once_and_are_never_behind_what_the_page_knows() {
        let (tell, told) = std::sync::mpsc::channel::<()>();
        let told = Arc::new(Mutex::new(told));
        let port = serve_conn(move |head, mut stream| {
            let path = path_of(&head);
            let set = |n: &str| format!("Cache-Control: no-store\r\nSet-Cookie: n={n}; Path=/\r\n");
            if let Some(n) = path.strip_prefix("/set") {
                return respond(&mut stream, "text/plain", &set(n), b"ok");
            }
            if let Some(n) = path.strip_prefix("/img") {
                return respond(&mut stream, "image/svg+xml", &set(n), b"<svg xmlns='http://www.w3.org/2000/svg' width='1' height='1'/>");
            }
            if path == "/wait" {
                let _ = told.lock().unwrap().recv_timeout(Duration::from_secs(20));
                return respond(&mut stream, "text/plain", "Cache-Control: no-store\r\n", b"go");
            }
            respond(&mut stream, "text/html", "", b"<!doctype html><body>x</body>");
        });
        let (cfg, jar) = cfg_with_jar();
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = t.spawn_with(1, 1, Some(KEY_127), cfg.clone());
        let home = format!("http://127.0.0.1:{port}/");
        navigate(&handle, &home);
        eval_until(&handle, &rx, "document.readyState", "complete");
        eval(&handle, &rx, "document.cookie='a=0; path=/'; window.has = (c) => document.cookie.split('; ').includes(c); 1");
        // (The other tests of this process read cookies too: only this server's documents count.)
        let reads = || lock(&COOKIE_READS).iter().filter(|url| url.starts_with(&home)).count();
        let before = reads();
        let same = eval(&handle, &rx, "(() => { const s = new Set(); let i = 0; for (; i < 2000; i++) s.add(document.cookie); return [...s].join('|') + ' of ' + i })()");
        assert!(same.contains("a=0 of 2000"), "{same}");
        let asked = reads() - before;
        assert!((1..50).contains(&asked), "2000 reads asked the browser {asked} times");

        let own = eval(&handle, &rx, "(() => { let bad = 0; for (let i = 0; i < 300; i++) { document.cookie = 'a=' + i + '; path=/'; if (!has('a=' + i)) bad++; if (!has('a=' + i)) bad++; } return 'behind ' + bad })()");
        assert!(own.contains("behind 0"), "own writes: {own}");
        // Responses that set a cookie, to a request of the script and to a picture's.
        eval(&handle, &rx, "window.__bad = []; (async () => { for (let i = 0; i < 60; i++) { document.cookie; const p = fetch('/set' + i); for (let k = 0; k < 20; k++) document.cookie; await p; if (!has('n=' + i)) __bad.push(i + ':' + document.cookie); document.cookie; }
            for (let i = 100; i < 130; i++) { document.cookie; await new Promise((r) => { const m = new Image(); m.onload = m.onerror = r; m.src = '/img' + i; }); if (!has('n=' + i)) __bad.push('img' + i + ':' + document.cookie); } window.__done = 'end' })(); 1");
        eval_until(&handle, &rx, "window.__done", "end");
        let bad = eval(&handle, &rx, "'behind ' + __bad.length + ' ' + __bad.slice(0, 3)");
        assert!(bad.contains("behind 0"), "responses: {bad}");

        // A login in a tab of another process, and then a message about it.
        let other = TestHost::new(ProcessModel::Site, 12);
        let (tab, tab_rx) = other.spawn_with(1, 1, Some(KEY_127), cfg.clone());
        navigate(&tab, &home);
        eval_until(&tab, &tab_rx, "document.readyState", "complete");
        eval(&handle, &rx, "document.cookie; window.__login = 'waits'; fetch('/wait').then(() => { window.__login = has('login=1') ? 'seen' : 'behind: ' + document.cookie }); 1");
        eval(&tab, &tab_rx, "document.cookie = 'login=1; path=/'; 1");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !jar.lock().unwrap().script_cookies(&u(&home)).contains("login=1") {
            assert!(Instant::now() < deadline, "the other tab's cookie reached the browser");
            std::thread::sleep(Duration::from_millis(5));
        }
        tell.send(()).unwrap();
        eval_until(&handle, &rx, "window.__login == 'waits' ? '' : 'over'", "over");
        let login = eval(&handle, &rx, "window.__login");
        assert!(login.contains("seen"), "{login}");
        // A page that only watches the cookie and hears nothing sees it too.
        eval(&handle, &rx, "window.__w = 'waits'; (function look() { if (has('quiet=1')) window.__w = 'seen'; else setTimeout(look, 5) })(); 1");
        eval(&tab, &tab_rx, "document.cookie = 'quiet=1; path=/'; 1");
        eval_until(&handle, &rx, "window.__w", "seen");

        // Another path is another answer.
        let other_path = eval(&handle, &rx, "document.cookie = 'deep=1; path=/deep'; 'deep ' + has('deep=1')");
        assert!(other_path.contains("deep false"), "{other_path}");
        navigate(&handle, &format!("{home}deep/y"));
        eval_until(&handle, &rx, "location.pathname + document.readyState", "/deep/ycomplete");
        let after = eval(&handle, &rx, "document.cookie");
        assert!(after.contains("deep=1") && after.contains("login=1"), "{after}");
        // The browser's "clear data".
        eval(&handle, &rx, "document.cookie");
        jar.lock().unwrap().clear();
        let cleared = eval(&handle, &rx, "'left:' + document.cookie + ';'");
        assert!(cleared.contains("left:;"), "{cleared}");

        // A cookie that runs out goes without a word, and not before its time.
        eval(&handle, &rx, "window.has = (c) => document.cookie.split('; ').includes(c); window.__s = 'waits'; window.t0 = performance.now(); document.cookie='short=1; max-age=2; path=/'; window.t1 = performance.now(); (function look() { const at = performance.now(); if (!has('short=1')) window.__s = 'gone after ' + Math.floor((performance.now() - t0) / 100) / 10; else if (at - t1 > 3500) window.__s = 'there ' + Math.floor((at - t1) / 100) / 10 + ' s after it was set'; else setTimeout(look, 5) })(); 1");
        eval_until(&handle, &rx, "window.__s == 'waits' ? '' : 'over'", "over");
        let gone = eval(&handle, &rx, "window.__s");
        let secs: f64 = gone.trim_matches(|c: char| c == '\'' || c == '"').trim_start_matches("gone after ").parse().unwrap_or(-1.0);
        // (No read that began 3.5 s after the cookie was set found it, however rarely this machine read.)
        assert!(secs >= 0.9, "{gone}");
    }

    /// A cookie that changed before a WebSocket or a service worker sent word
    /// of it is there when the word arrives.
    #[test]
    fn cookie_reads_are_never_behind_a_websocket_or_a_service_worker() {
        let (cfg, jar) = cfg_with_jar();
        // Stores a cookie, as another tab's login would, and then says so.
        let ws_port = serve_conn(move |head, mut stream| {
            let key = header_of(&head, "sec-websocket-key").unwrap();
            stream.write_all(format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", accept_key(&key)).as_bytes()).unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            while let Ok(frame) = read_frame(&mut reader, 1 << 20) {
                if frame.opcode != 0x1 {
                    break;
                }
                let n = String::from_utf8(frame.payload.to_vec()).unwrap();
                jar.lock().unwrap().store_from_headers(&u("http://127.0.0.1/"), &[format!("ws={n}; Path=/")]);
                stream.write_all(&ws_frame(0x1, n.as_bytes())).unwrap();
            }
        });
        let port = serve_conn(move |head, mut stream| {
            let path = path_of(&head);
            if let Some(n) = path.strip_prefix("/set") {
                return respond(&mut stream, "text/plain", &format!("Cache-Control: no-store\r\nSet-Cookie: sw={n}; Path=/\r\n"), b"ok");
            }
            if path == "/sw.js" {
                return respond(&mut stream, "text/javascript", "", b"onactivate = (e) => e.waitUntil(clients.claim()); onmessage = (e) => e.waitUntil(fetch('/set' + e.data).then(() => e.source.postMessage(e.data)));");
            }
            respond(&mut stream, "text/html", "", b"<!doctype html><body>x</body>");
        });
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = t.spawn_with(1, 1, Some(KEY_127), cfg);
        navigate(&handle, &format!("http://127.0.0.1:{port}/"));
        eval_until(&handle, &rx, "document.readyState", "complete");
        // `ask(n)` sends `n`; each answer is checked against the cookie `name`.
        eval(&handle, &rx, "window.bad = []; window.rounds = (name, ask, over) => { let n = 0; document.cookie; ask(n); return (e) => { if (!document.cookie.split('; ').includes(name + '=' + e.data)) bad.push(name + e.data + ':' + document.cookie); document.cookie; if (++n < 40) ask(n); else window[over] = 'end'; }; }; 1");
        eval(&handle, &rx, &format!("const ws = new WebSocket('ws://127.0.0.1:{ws_port}/'); ws.onopen = () => {{ ws.onmessage = rounds('ws', (n) => ws.send(String(n)), 'wsOver'); }}; 1"));
        eval_until(&handle, &rx, "window.wsOver", "end");
        eval(&handle, &rx, "navigator.serviceWorker.oncontrollerchange = () => { const c = navigator.serviceWorker.controller; navigator.serviceWorker.onmessage = rounds('sw', (n) => c.postMessage(n), 'swOver'); }; navigator.serviceWorker.register('/sw.js').catch((e) => { window.swOver = 'end'; bad.push(String(e)); }); 1");
        eval_until(&handle, &rx, "window.swOver", "end");
        let bad = eval(&handle, &rx, "'behind ' + bad.length + ' ' + bad.slice(0, 3)");
        assert!(bad.contains("behind 0"), "{bad}");
    }

    /// `document.cookie` goes by the document's present address, which
    /// `pushState` and `replaceState` change: reading and writing, in a
    /// frame too, and at once.
    #[test]
    fn cookie_reads_and_writes_follow_push_state() {
        let port = serve_conn(move |_head, mut stream| respond(&mut stream, "text/html", "", b"<!doctype html><body>x</body>"));
        let (cfg, jar) = cfg_with_jar();
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = t.spawn_with(1, 1, Some(KEY_127), cfg);
        let home = format!("http://127.0.0.1:{port}/");
        navigate(&handle, &home);
        eval_until(&handle, &rx, "document.readyState", "complete");
        eval(&handle, &rx, "window.moves = (w, id) => { const d = w.document, h = w.history, out = []; const has = (c) => d.cookie.split('; ').includes(c);
            const see = () => out.push([has('deep' + id + '=1'), has('own' + id + '=1'), has('deep' + id + '=1')].map(Number).join(''));
            d.cookie = 'deep' + id + '=1; path=/deep' + id; see();
            h.pushState(0, '', '/deep' + id + '/x'); see();
            d.cookie = 'own' + id + '=1'; see();
            h.replaceState(0, '', '/deep' + id + '/other/y'); see();
            h.replaceState(0, '', '/'); see();
            d.cookie = 'own' + id + '=2'; out.push(has('own' + id + '=2'));
            h.pushState(0, '', '/deep' + id + '/z'); see();
            try { h.pushState(0, '', 'http://localhost/deep' + id); out.push('moved'); } catch (e) { out.push(e.name); } see();
            return out.join(' '); }; 1");
        let want = "000 101 111 111 000 true 111 SecurityError 111";
        let top = eval(&handle, &rx, "moves(window, 'T')");
        assert!(top.contains(want), "{top}");
        // Where each was stored, in the browser's own words.
        let at = |path: &str| jar.lock().unwrap().script_cookies(&u(&format!("{home}{path}")));
        assert!(at("deepT/q").contains("ownT=1") && at("deepT/q").contains("ownT=2") && at("").contains("ownT=2") && !at("").contains("ownT=1"), "{} / {}", at("deepT/q"), at(""));
        // Back to the first entry of this document.
        eval(&handle, &rx, "history.go(-2); 1");
        eval_until(&handle, &rx, "location.pathname + (document.cookie.includes('deepT') ? ' deep' : ' top')", "/ top");
        // A frame's moves are its own, whoever asks.
        eval(&handle, &rx, "const f = document.createElement('iframe'); f.src = '/frame'; f.onload = () => { window.loaded = 'yes'; }; document.body.append(f); 1");
        eval_until(&handle, &rx, "window.loaded", "yes");
        let frame = eval(&handle, &rx, "moves(frames[0], 'F')");
        assert!(frame.contains(want), "{frame}");
        let both = eval(&handle, &rx, "[document.cookie.includes('deepF'), frames[0].document.cookie.includes('deepF'), frames[0].eval('document.cookie').includes('deepF'), document.cookie.includes('deepF')].join()");
        assert!(both.contains("false,true,true,false"), "{both}");
    }

    #[test]
    fn local_storage_persists_in_the_browsers_object_and_survives_a_new_tab() {
        let (cfg, _jar) = cfg_with_jar();
        let local = cfg.local_storage.clone();
        let t = TestHost::new(ProcessModel::Site, 12);
        let site = "https://example.test";
        let (handle, rx) = t.spawn_with(1, 1, Some(site), cfg.clone());
        load(&handle, "<!doctype html><title>s</title>");
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        eval(&handle, &rx, "localStorage.setItem('k','v1'); localStorage.setItem('gone','x'); localStorage.removeItem('gone'); 1");
        let deadline = Instant::now() + Duration::from_secs(10);
        while local.lock().unwrap().get("https://example.test", "k").as_deref() != Some("v1") {
            assert!(Instant::now() < deadline, "the write reached the browser's LocalStorage");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(local.lock().unwrap().get("https://example.test", "gone"), None);
        let pid = pid_of(&handle);
        drop(handle);
        assert!(gone(pid, 10));
        let (again, rx2) = t.spawn_with(1, 2, Some(site), cfg);
        load(&again, "<!doctype html><title>s</title>");
        assert!(until(&rx2, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        assert!(eval(&again, &rx2, "localStorage.getItem('k')").contains("v1"), "the new renderer reads the browser's data");
    }

    #[test]
    fn indexed_db_survives_a_renderer_restart() {
        let (cfg, _jar) = cfg_with_jar();
        let t = TestHost::new(ProcessModel::Site, 12);
        let site = "https://example.test";
        let (handle, rx) = t.spawn_with(1, 1, Some(site), cfg.clone());
        load(&handle, "<!doctype html><title>s</title>");
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        eval(&handle, &rx, "window.__done=0; var rq=indexedDB.open('d1',1); rq.onupgradeneeded=()=>{rq.result.createObjectStore('s')}; rq.onsuccess=()=>{var db=rq.result; var tx=db.transaction('s','readwrite'); tx.objectStore('s').put('hello','k'); tx.oncomplete=()=>{window.__done=1}}; 1");
        eval_until(&handle, &rx, "window.__done", "1");
        let pid = pid_of(&handle);
        drop(handle);
        assert!(gone(pid, 10));
        let (again, rx2) = t.spawn_with(1, 2, Some(site), cfg);
        load(&again, "<!doctype html><title>s</title>");
        assert!(until(&rx2, 30, |m| matches!(m, FromContent::Committed { .. })).is_some());
        eval(&again, &rx2, "window.__v=null; var rq=indexedDB.open('d1',1); rq.onsuccess=()=>{var g=rq.result.transaction('s').objectStore('s').get('k'); g.onsuccess=()=>{window.__v=g.result}}; 1");
        eval_until(&again, &rx2, "window.__v", "hello");
    }

    #[test]
    fn a_renderer_cannot_connect_directly_but_pages_still_load() {
        let port = serve_conn(|_h, mut stream| respond(&mut stream, "text/html", "", b"<!doctype html><title>brokered</title><body>brokered</body>"));
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = t.spawn(1, 1, Some(KEY_127));
        navigate(&handle, &format!("http://127.0.0.1:{port}/"));
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some(), "the page loaded through the broker");
        let result = report_of(pid_of(&handle), "probe");
        assert!(result.starts_with("refused"), "a direct connect from the renderer must fail: {result}");
        assert_eq!(PROBE_CONNECTIONS.load(Ordering::SeqCst), 0, "no renderer reached the probe listener");
    }

    #[test]
    fn a_page_opens_a_websocket_through_the_broker() {
        let port = ws_server();
        let page_port = serve_conn(move |_h, mut stream| {
            let html = format!("<!doctype html><body><script>var ws=new WebSocket('ws://127.0.0.1:{port}/'); ws.onopen=()=>ws.send('hello'); ws.onmessage=e=>{{window.__m=(window.__m||'')+e.data+'|'}}</script></body>");
            respond(&mut stream, "text/html", "", html.as_bytes());
        });
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = t.spawn(1, 1, Some(KEY_127));
        navigate(&handle, &format!("http://127.0.0.1:{page_port}/"));
        let text = eval_until(&handle, &rx, "window.__m", "hello|");
        assert!(text.contains("origin:http://127.0.0.1:"), "{text}");
    }

    /// The value a test build's renderer reported for `name` (`name=value`
    /// lines), waiting up to 30 s for it.
    fn report_of(pid: u32, name: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(value) = process_reports(pid).iter().find_map(|l| l.strip_prefix(&format!("{name}="))) {
                return value.to_string();
            }
            assert!(Instant::now() < deadline, "the renderer did not report {name}: {:?}", process_reports(pid));
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The sandbox layers of a renderer, waiting up to 30 s for its report.
    fn layers_of(handle: &ContentHandle) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(layers) = handle.sandbox_layers() {
                return layers;
            }
            assert!(Instant::now() < deadline, "the renderer never reported its sandbox");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Checksum the JIT-hot loop of the sandbox tests computes.
    fn loop_checksum() -> u32 {
        (0..1_000_000u32).fold(0u32, |s, i| (s + i % 7 * 3) % 65521)
    }

    /// A page served from 127.0.0.1 (through the network broker) with its
    /// own stylesheet, and a self-check temp file and listener for the
    /// renderer to try to reach directly.
    struct SelfCheckRig {
        file: std::path::PathBuf,
        addr: String,
        connections: Arc<AtomicUsize>,
        port: u16,
    }

    impl SelfCheckRig {
        fn new(name: &str) -> SelfCheckRig {
            let file = std::env::temp_dir().join(format!("rh-selfcheck-{name}-{}", std::process::id()));
            std::fs::write(&file, b"secret").unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap().to_string();
            let connections = Arc::new(AtomicUsize::new(0));
            let counter = connections.clone();
            std::thread::spawn(move || {
                for _ in listener.incoming() {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
            });
            let port = serve_conn(|_h, mut stream| respond(&mut stream, "text/html", "", b"<!doctype html><title>sandboxed</title><body style=\"background:#0000ff\">sandboxed page</body>"));
            SelfCheckRig { file, addr, connections, port }
        }

        fn env(&self) -> Vec<(&str, String)> {
            vec![("RH_RENDERER_SELFTEST", "1".into()), ("RH_RENDERER_SELFTEST_FILE", self.file.display().to_string()), ("RH_RENDERER_SELFTEST_ADDR", self.addr.clone())]
        }
    }

    impl Drop for SelfCheckRig {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.file);
        }
    }

    /// What a page needs from a renderer, through the brokers: a frame, a
    /// JIT-hot loop, `localStorage` (saved in the browser) and a cookie.
    fn exercise_page(handle: &ContentHandle, rx: &Received, port: u16, local: &Arc<Mutex<rabbithole_engine::LocalStorage>>, jar: &Arc<Mutex<CookieJar>>) {
        navigate(handle, &format!("http://127.0.0.1:{port}/"));
        assert!(until(rx, 30, |m| matches!(m, FromContent::Committed { .. })).is_some(), "the page loaded through the broker");
        let blue = Color::rgb(0, 0, 255).to_u32();
        assert!(until(rx, 30, |m| matches!(m, FromContent::Frame(f) if f.pixel(100, 5) == Some(blue))).is_some(), "a frame was rendered");
        let sum = eval(handle, rx, "(function(){var s=0;for(var i=0;i<1000000;i++){s=(s+(i%7)*3)%65521}return s})()");
        assert_eq!(sum, loop_checksum().to_string(), "the hot loop computed its checksum");
        eval(handle, rx, "localStorage.setItem('sb','1'); document.cookie='sbc=1; path=/'; 1");
        assert!(eval(handle, rx, "document.cookie + '|' + localStorage.getItem('sb') + '|' + new Date(0).getTime() + '|' + new Date(86400000).toString().length + '|' + typeof crypto.getRandomValues(new Uint8Array(4))").contains("sbc=1|1|0|"));
        let origin = format!("http://127.0.0.1:{port}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while local.lock().unwrap().get(&origin, "sb").as_deref() != Some("1") {
            assert!(Instant::now() < deadline, "localStorage reached the browser");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(jar.lock().unwrap().script_cookies(&u(&format!("{origin}/"))).contains("sbc=1"), "the cookie reached the browser's jar");
    }

    #[test]
    fn a_sandboxed_renderer_cannot_open_files_or_sockets_but_pages_still_work() {
        let rig = SelfCheckRig::new("on");
        assert!(std::fs::File::open(&rig.file).is_ok(), "the browser itself can read the file");
        let env = rig.env();
        let _env = ChildEnv::set(&env.iter().map(|(k, v)| (*k, v.as_str())).collect::<Vec<_>>());
        let (cfg, jar) = cfg_with_jar();
        let local = cfg.local_storage.clone();
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = t.spawn_with(1, 1, Some(KEY_127), cfg);
        let pid = pid_of(&handle);
        let layers = layers_of(&handle);
        if cfg!(target_os = "macos") {
            assert!(layers.iter().any(|l| l == "seatbelt"), "{layers:?}");
        } else {
            assert!(layers.iter().any(|l| l == "seccomp"), "{layers:?}");
        }
        for attempt in ["file_open", "file_read", "file_create", "read_dir", "urandom", "tcp_connect", "udp_bind", "spawn", "shm_create"] {
            let result = report_of(pid, attempt);
            assert!(result.starts_with("err:"), "{attempt} must fail in a sandboxed renderer, got {result}");
        }
        assert_eq!(report_of(pid, "random_bytes"), "ok", "random numbers need no file");
        assert!(!std::path::Path::new(&format!("{}.new", rig.file.display())).exists(), "no file was created");
        exercise_page(&handle, &rx, rig.port, &local, &jar);
        assert_eq!(rig.connections.load(Ordering::SeqCst), 0, "the renderer never reached the listener");
    }

    #[test]
    fn rh_sandbox_0_runs_an_unsandboxed_renderer_and_pages_still_load() {
        let rig = SelfCheckRig::new("off");
        let mut env = rig.env();
        env.push(("RH_SANDBOX", "0".into()));
        let _env = ChildEnv::set(&env.iter().map(|(k, v)| (*k, v.as_str())).collect::<Vec<_>>());
        let (cfg, jar) = cfg_with_jar();
        let local = cfg.local_storage.clone();
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = t.spawn_with(1, 1, Some(KEY_127), cfg);
        assert_eq!(layers_of(&handle), Vec::<String>::new(), "no layers with RH_SANDBOX=0");
        assert_eq!(report_of(pid_of(&handle), "file_open"), "ok", "the control: without the sandbox the file opens");
        assert_eq!(report_of(pid_of(&handle), "read_dir"), "ok");
        exercise_page(&handle, &rx, rig.port, &local, &jar);
    }

    // ----------------------------------------- shared memory and system fonts

    /// A tab entry in a rig's process, as `start` would make it.
    fn add_tab(process: &Arc<Process>, tab: u64, epoch: u64) -> Arc<TabEntry> {
        let (sink, _rx) = sink();
        add_tab_with(process, tab, epoch, sink)
    }

    fn add_tab_with(process: &Arc<Process>, tab: u64, epoch: u64, sink: Sink) -> Arc<TabEntry> {
        add_entry(process, tab, epoch, sink, None)
    }

    fn add_entry(process: &Arc<Process>, tab: u64, epoch: u64, sink: Sink, embedded: Option<frame_gate::EmbeddedTab>) -> Arc<TabEntry> {
        let entry = Arc::new(TabEntry {
            embedded,
            sink,
            binding: None,
            host: None,
            loader: Mutex::new(Loader::new()),
            session_storage: Arc::new(Mutex::new(LocalStorage::session(Default::default()))),
            next_download_id: Arc::new(AtomicU64::new(1)),
            settings: Mutex::new(ContentSettings::new(true, true, false)),
            busy: Arc::new(AtomicU64::new(0)),
            buffers: Mutex::new(Vec::new()),
            unders: Mutex::default(),
                        tiles: Default::default(),
            #[cfg(target_os = "macos")]
            tile_credits: Mutex::new(Vec::new()),
            videos: VideoStreams::default(),
            crashed: AtomicBool::new(false),
            nav: Mutex::default(),
            document: Mutex::default(),
            top: Mutex::new(None),
            blocked: Arc::new(AtomicU64::new(0)),
            blocked_base: AtomicU64::new(0),
            preconnects: Default::default(),
            last_state: Mutex::new(PageState::default()),
            policy: Mutex::default(),
        });
        lock(&process.tabs).insert((tab, epoch), entry.clone());
        entry
    }

    /// The renderer end of a rig, which also reads descriptors.
    struct Peer {
        end: Arc<Channel>,
    }

    impl Peer {
        fn send(&self, msg: &ToBrowser) {
            self.end.send(KIND_TO_BROWSER, &to_bytes(msg), &[]).unwrap();
        }

        fn recv(&self) -> Option<(ToRenderer, Vec<std::os::fd::OwnedFd>)> {
            let m = self.end.recv().ok()??;
            Some((decode(&m.payload).ok()?, m.fds))
        }

        #[cfg(target_os = "macos")]
        fn send_pixels(&self, kind: u8, stream: u32, buffer: u32, data: &[u8]) {
            use crate::gui::ipc::protocol::{PixelChunk, PixelRoute, KIND_PIXEL_CHUNK};
            let route = PixelRoute { tab: 1, epoch: 1, kind, stream, buffer };
            let chunk = PixelChunk { route, total: data.len() as u32, offset: 0, data };
            self.end.send(KIND_PIXEL_CHUNK, &to_bytes(&chunk), &[]).unwrap();
        }

        /// `AllocBuffer`; None when refused or the browser dropped the process.
        fn alloc(&self, id: u64, tab: u64, kind: u8, stream: u32, len: u64) -> Option<(u32, Option<std::os::fd::OwnedFd>)> {
            self.send(&ToBrowser::AllocBuffer { id, tab, epoch: 1, kind, stream, len });
            let (msg, mut fds) = self.recv()?;
            match msg {
                ToRenderer::Granted { id: got, buffer } if got == id && buffer != 0 => {
                    assert_eq!(fds.len(), usize::from(cfg!(target_os = "linux")));
                    Some((buffer, fds.pop()))
                }
                _ => None,
            }
        }
    }

    /// Did the browser drop the process (a protocol violation)?
    fn dropped(process: &Process) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if process.closing.load(Ordering::SeqCst) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn frame_message(tab: u64, buffer: u32, len: u64) -> ToBrowser {
        ToBrowser::Frame { tab, epoch: 1, buffer, buffer_len: len, meta: Vec::new() }
    }

    fn rig_with_tabs(tabs: &[u64]) -> (Arc<Process>, Peer, Vec<Arc<TabEntry>>) {
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["https://a.test"], false, &cfg);
        let entries = tabs.iter().map(|t| add_tab(&process, *t, 1)).collect();
        (process, Peer { end }, entries)
    }

    #[test]
    fn the_browser_creates_the_buffers_and_the_renderer_cannot_resize_them() {
        let (process, peer, entries) = rig_with_tabs(&[1]);
        let len = 4 * 4096;
        let (id, fd) = peer.alloc(1, 1, BUFFER_FRAME, 0, len as u64).expect("granted");
        assert_ne!(id, 0);
        #[cfg(target_os = "linux")]
        {
            let mut buf = SharedBuffer::map_readwrite(fd.expect("Linux mapping"), len).unwrap();
            // (A resize to the same size is a no-op that Linux accepts.)
            for size in [0, 4096, len - 4, len + 4096] {
                // SAFETY: valid descriptor of the granted buffer.
                let r = unsafe { libc::ftruncate(std::os::fd::AsRawFd::as_raw_fd(&buf.fd()), size as libc::off_t) };
                assert_ne!(r, 0, "resizing to {size} must fail");
            }
            // The browser's read-only mapping is intact and sees the renderer's writes.
            buf.as_mut_slice_u32()[len / 4 - 1] = 7;
            let mapped = lock(&entries[0].buffers)[0].1.clone();
            assert_eq!((mapped.len(), mapped.is_writable(), mapped.as_slice_u32()[len / 4 - 1]), (len, false, 7));
        }
        #[cfg(target_os = "macos")]
        {
            assert!(fd.is_none(), "the renderer gets only a credit");
            let slots = lock(&entries[0].buffers);
            assert_eq!(slots.len(), 1);
            assert_eq!((slots[0].0, slots[0].1.len()), (id, len));
            assert_eq!(process.frame_bytes.used(), len);
        }
        // Freeing drops the browser's reference.
        peer.send(&ToBrowser::FreeBuffer { tab: 1, epoch: 1, kind: BUFFER_FRAME, stream: 0, buffer: id });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !lock(&entries[0].buffers).is_empty() {
            assert!(Instant::now() < deadline, "the buffer was freed");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!process.closing.load(Ordering::SeqCst));
    }

    /// The metadata of a tile frame of a 512 x 256 window: a frame without pixels, no video, the tiles.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn tile_meta(tiles: &[super::super::codec::WireTile]) -> Vec<u8> {
        layered_meta(tiles, Default::default(), None)
    }

    /// The same with a fixed layer over the page that filters `below`, when there is one.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn layered_meta(tiles: &[super::super::codec::WireTile], backdrop: crate::gui::content::Backdrop, below: Option<rabbithole_engine::layout::paint::LiveBackdrop>) -> Vec<u8> {
        use crate::gui::content::{LayerInfo, LayerTree, TileLayerKind};
        let frame = Frame {
            remote_revision: 0,
            mattes: Default::default(),
            backdrop,
            unders: Default::default(),
            seq: 1,
            video: Vec::new(),
            layers: Vec::new(),
            raster_timing: None,
            canvas: Arc::new(Pixels::default()),
            tiles: None,
            origin: (0.0, 0.0),
            scale: 1.0,
            scroll: (0.0, 0.0),
            content: (512.0, 256.0), min_scroll_x: 0.0,
            background: Color::WHITE,
            scroll_containers: Arc::new(Vec::new()), touch_areas: Default::default(),
            blocked_buttons: Arc::new(Vec::new()),
        };
        let mut tree = LayerTree { layers: vec![LayerInfo { id: 0, kind: TileLayerKind::Base, origin_dev: (0, 0), size_dev: (512, 256), offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None }], scale: 1.0, background: Color::WHITE };
        if below.is_some() {
            tree.layers.push(LayerInfo { id: 1, kind: TileLayerKind::Fixed, opaque: false, backdrop: below.map(Arc::new), ..tree.layers[0].clone() });
        }
        let mut w = super::super::wire::Writer::new();
        super::super::codec::encode_frame(&frame, &mut w, false);
        w.u8(0);
        super::super::codec::encode_tiles(&tree, tiles, &mut w);
        w.buf
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_document_shown_over_another_reads_nothing_below_it() {
        use super::super::codec::{WireTile, WireTileData};
        use crate::gui::content::{Backdrop, TileKey};
        use rabbithole_engine::{layout::paint::LiveBackdrop, style::FilterOp};
        let (cfg, _jar) = cfg_with_jar();
        let page: Vec<WireTile> = (0..2).map(|col| WireTile { key: TileKey { layer: 0, col, row: 0 }, gen: 1, data: WireTileData::Solid(9), patch: None }).collect();
        let glass = || LiveBackdrop { x: 0, y: 0, w: 100, h: 50, filters: vec![FilterOp::Blur(4.0)], cover: vec![(5000, 255)] };
        let clear = Backdrop::Clear { dark: false };
        for (backdrop, below, taken) in [(Backdrop::Opaque, Some(glass()), true), (clear, None, true), (clear, Some(glass()), false)] {
            let (process, end) = rig(&["https://a.test"], false, &cfg);
            let (sink, rx) = sink();
            let _entry = add_tab_with(&process, 1, 1, sink);
            let peer = Peer { end };
            peer.send(&ToBrowser::TileFrame { tab: 1, epoch: 1, meta: layered_meta(&page, backdrop, below) });
            if taken {
                assert!(until(&rx, 10, |m| matches!(m, FromContent::Frame(_))).is_some(), "{backdrop:?}");
            } else {
                assert!(dropped(&process), "{backdrop:?} with a box that reads what is below");
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn tile_pools_are_whole_grants_and_bounded() {
        use super::super::protocol::BUFFER_TILES;
        use super::super::tile_pool::{GRANT_BYTES, MAX_GRANTS};
        // A pool of another size is a violation.
        let (process, peer, _e) = rig_with_tabs(&[1]);
        assert!(peer.alloc(1, 1, BUFFER_TILES, 0, GRANT_BYTES as u64 + 4096).is_none());
        assert!(dropped(&process), "a pool of the wrong size drops the renderer");
        // MAX_GRANTS pools are granted, the next is a violation.
        let (process, peer, entries) = rig_with_tabs(&[1]);
        let mut ids = Vec::new();
        for i in 0..MAX_GRANTS {
            ids.push(peer.alloc(10 + i as u64, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).expect("granted").0);
        }
        assert_eq!(lock(&entries[0].tiles).grants(), MAX_GRANTS);
        assert!(!process.closing.load(Ordering::SeqCst));
        // Freed pools can be asked for again.
        peer.send(&ToBrowser::FreeBuffer { tab: 1, epoch: 1, kind: BUFFER_TILES, stream: 0, buffer: ids[0] });
        let deadline = Instant::now() + Duration::from_secs(5);
        while lock(&entries[0].tiles).grants() == MAX_GRANTS {
            assert!(Instant::now() < deadline, "the pool was freed");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(peer.alloc(20, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).is_some());
        assert!(peer.alloc(21, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).is_none());
        assert!(dropped(&process), "a fourth pool drops the renderer");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn tile_frames_show_granted_slots_and_name_nothing_else() {
        use super::super::codec::{WireTile, WireTileData};
        use super::super::protocol::BUFFER_TILES;
        use super::super::tile_pool::GRANT_BYTES;
        use crate::gui::content::TileKey;
        let key = |c| TileKey { layer: 0, col: c, row: 0 };
        let tile = |c, gen, data| WireTile { key: key(c), gen, data, patch: None };
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["https://a.test"], false, &cfg);
        let (tab_sink, rx) = sink();
        let entry = add_tab_with(&process, 1, 1, tab_sink);
        let peer = Peer { end };
        let (buffer, fd) = peer.alloc(1, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).expect("granted");
        let mut map = SharedBuffer::map_readwrite(fd.expect("Linux mapping"), GRANT_BYTES).unwrap();
        map.as_mut_slice_u32()[3 * 65536 + 5 * 256 + 7] = 0x00ab_cdef;
        // Slot 3 holds tile (0, 0); (1, 0) is a colour.
        peer.send(&ToBrowser::TileFrame { tab: 1, epoch: 1, meta: tile_meta(&[tile(0, 4, WireTileData::Slot { buffer, slot: 3 }), tile(1, 4, WireTileData::Solid(0x0011_2233))]) });
        let Some(FromContent::Frame(f)) = until(&rx, 10, |m| matches!(m, FromContent::Frame(_))) else { panic!("no frame") };
        assert_eq!((f.pixel(7, 5), f.pixel(300, 10)), (Some(0x00ab_cdef), Some(0x0011_2233)));
        // The slot is lent to the frame: freed once the frame is gone.
        drop(f);
        // A tile the browser holds is `Unchanged`; one it does not is dropped and the renderer is told to send all again.
        peer.send(&ToBrowser::TileFrame { tab: 1, epoch: 1, meta: tile_meta(&[tile(0, 9, WireTileData::Unchanged), tile(1, 4, WireTileData::Unchanged)]) });
        let Some(FromContent::Frame(f)) = until(&rx, 10, |m| matches!(m, FromContent::Frame(_))) else { panic!("no second frame") };
        assert_eq!((f.tiles.as_ref().unwrap().updates.len(), f.pixel(300, 10)), (1, Some(0x0011_2233)));
        let got_resync = loop {
            match peer.recv() {
                Some((ToRenderer::ResyncTiles { tab: 1, .. }, _)) => break true,
                Some(_) => continue,
                None => break false,
            }
        };
        assert!(got_resync, "the renderer was asked to send every tile again");
        assert!(!process.closing.load(Ordering::SeqCst));
        drop(entry);
        // Violations: an unknown buffer, a slot beyond the pool.
        for what in ["unknown buffer", "slot beyond the pool"] {
            let (process, end) = rig(&["https://a.test"], false, &cfg);
            let (sink, _rx) = sink();
            let _entry = add_tab_with(&process, 1, 1, sink);
            let peer = Peer { end };
            let (b, _fd) = peer.alloc(1, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).expect("granted");
            let data = if what == "unknown buffer" { WireTileData::Slot { buffer: b + 77, slot: 0 } } else { WireTileData::Slot { buffer: b, slot: 128 } };
            peer.send(&ToBrowser::TileFrame { tab: 1, epoch: 1, meta: tile_meta(&[tile(0, 5, data)]) });
            assert!(dropped(&process), "{what} drops the renderer");
        }
        // A frame that is not a tile frame at all.
        let (process, end) = rig(&["https://a.test"], false, &cfg);
        let _entry = add_tab(&process, 1, 1);
        let peer = Peer { end };
        peer.send(&ToBrowser::TileFrame { tab: 1, epoch: 1, meta: vec![1, 2, 3] });
        assert!(dropped(&process), "garbage drops the renderer");
    }

    /// Send `pixels` to a tile credit as 64 KiB chunks, as a renderer does.
    #[cfg(target_os = "macos")]
    fn send_tile_chunks(peer: &Peer, buffer: u32, pixels: &[u32]) {
        use crate::gui::ipc::protocol::{PixelChunk, PixelRoute, KIND_PIXEL_CHUNK};
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_ne_bytes()).collect();
        let route = PixelRoute { tab: 1, epoch: 1, kind: super::super::protocol::BUFFER_TILES, stream: 0, buffer };
        let mut offset = 0;
        for data in bytes.chunks(super::super::pixel_chunks::MAX_CHUNK) {
            let chunk = PixelChunk { route, total: bytes.len() as u32, offset: offset as u32, data };
            peer.end.send(KIND_PIXEL_CHUNK, &to_bytes(&chunk), &[]).unwrap();
            offset += data.len();
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn tile_credits_are_whole_and_bounded() {
        use super::super::protocol::BUFFER_TILES;
        use super::super::tile_pool::{GRANT_BYTES, MAX_GRANTS};
        // A credit of another size is a violation, so is one with a stream.
        let (process, peer, _e) = rig_with_tabs(&[1]);
        assert!(peer.alloc(1, 1, BUFFER_TILES, 0, GRANT_BYTES as u64 + 4096).is_none());
        assert!(dropped(&process), "a credit of the wrong size drops the renderer");
        let (process, peer, entries) = rig_with_tabs(&[1]);
        let mut ids = Vec::new();
        for i in 0..MAX_GRANTS {
            let (id, fd) = peer.alloc(10 + i as u64, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).expect("granted");
            assert!(fd.is_none(), "a credit carries no descriptor");
            ids.push(id);
        }
        assert_eq!(lock(&entries[0].tile_credits).len(), MAX_GRANTS);
        assert!(!process.closing.load(Ordering::SeqCst));
        // A freed credit can be asked for again; one more than allowed is a violation.
        peer.send(&ToBrowser::FreeBuffer { tab: 1, epoch: 1, kind: BUFFER_TILES, stream: 0, buffer: ids[0] });
        let deadline = Instant::now() + Duration::from_secs(5);
        while lock(&entries[0].tile_credits).len() == MAX_GRANTS {
            assert!(Instant::now() < deadline, "the credit was freed");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(peer.alloc(20, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).is_some());
        assert!(peer.alloc(21, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).is_none());
        assert!(dropped(&process), "a fourth credit drops the renderer");
    }

    /// Whatever its tabs ask for, a process holds no more credits than its budget pays for, and one
    /// that dies with a burst half sent leaves nothing charged.
    #[cfg(target_os = "macos")]
    #[test]
    fn tile_credits_are_bounded_for_the_process_and_all_go_back_when_it_dies() {
        use super::super::protocol::BUFFER_TILES;
        use super::super::tile_pool::{GRANT_BYTES, MAX_GRANTS};
        const TABS: u64 = (MAX_FRAME_PROCESS_BYTES / GRANT_BYTES / MAX_GRANTS) as u64;
        let (process, peer, entries) = rig_with_tabs(&(1..=TABS + 1).collect::<Vec<_>>());
        let ask = |id: u64, tab: u64| peer.alloc(id, tab, BUFFER_TILES, 0, GRANT_BYTES as u64);
        for tab in 1..=TABS {
            for n in 0..MAX_GRANTS as u64 { assert!(ask(tab * 10 + n, tab).is_some(), "tab {tab}, credit {n}"); }
        }
        assert_eq!(process.frame_bytes.used(), TABS as usize * MAX_GRANTS * GRANT_BYTES);
        assert!(ask(1000, TABS + 1).is_none(), "over the budget of the process");
        assert!(!process.closing.load(Ordering::SeqCst), "a refusal, no violation");
        // One credit goes back: room for one more.
        let first = lock(&entries[0].tile_credits)[0].0;
        peer.send(&ToBrowser::FreeBuffer { tab: 1, epoch: 1, kind: BUFFER_TILES, stream: 0, buffer: first });
        assert!(ask(1001, TABS + 1).is_some());
        assert!(ask(1002, TABS + 1).is_none());

        let (process, peer, entries) = rig_with_tabs(&[1]);
        let credits: Vec<u32> = (0..MAX_GRANTS as u64).map(|n| peer.alloc(10 + n, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).expect("granted").0).collect();
        // Two parts are whole, of the third only the first chunk came.
        let pixels = vec![5u32; 65536];
        for c in &credits[..MAX_GRANTS - 1] { send_tile_chunks(&peer, *c, &pixels); }
        {
            use crate::gui::ipc::protocol::{PixelChunk, PixelRoute, KIND_PIXEL_CHUNK};
            let route = PixelRoute { tab: 1, epoch: 1, kind: BUFFER_TILES, stream: 0, buffer: credits[MAX_GRANTS - 1] };
            peer.end.send(KIND_PIXEL_CHUNK, &to_bytes(&PixelChunk { route, total: 65536 * 4, offset: 0, data: &[7; 4096] }), &[]).unwrap();
        }
        let budget = process.frame_bytes.clone();
        assert_eq!(budget.used(), MAX_GRANTS * GRANT_BYTES);
        drop(peer);
        assert!(dropped(&process), "the process is gone");
        drop((process, entries));
        let deadline = Instant::now() + Duration::from_secs(5);
        while budget.used() > 0 {
            assert!(Instant::now() < deadline, "{} bytes still charged", budget.used());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn tile_frames_arrive_in_a_credit_and_name_nothing_else() {
        use super::super::codec::{WireTile, WireTileData};
        use super::super::protocol::BUFFER_TILES;
        use super::super::tile_pool::GRANT_BYTES;
        use crate::gui::content::{TileData, TileKey};
        let key = |c| TileKey { layer: 0, col: c, row: 0 };
        let tile = |c, gen, data| WireTile { key: key(c), gen, data, patch: None };
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["https://a.test"], false, &cfg);
        let (tab_sink, rx) = sink();
        let entry = add_tab_with(&process, 1, 1, tab_sink);
        let peer = Peer { end };
        let (credit, _) = peer.alloc(1, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).expect("granted");
        // Two changed tiles stream into the credit: tile (0, 0) is slot 1, (1, 0) slot 0.
        let mut pixels = vec![0x0011_1111u32; 65536];
        pixels.extend(vec![0x0022_2222u32; 65536]);
        pixels[65536 + 5 * 256 + 7] = 0x00ab_cdef;
        send_tile_chunks(&peer, credit, &pixels);
        let wire = [tile(0, 4, WireTileData::Slot { buffer: credit, slot: 1 }), tile(1, 4, WireTileData::Slot { buffer: credit, slot: 0 })];
        peer.send(&ToBrowser::TileFrame { tab: 1, epoch: 1, meta: tile_meta(&wire) });
        let Some(FromContent::Frame(f)) = until(&rx, 10, |m| matches!(m, FromContent::Frame(_))) else { panic!("no frame") };
        assert_eq!((f.pixel(7, 5), f.pixel(300, 10), f.pixel(3, 3)), (Some(0x00ab_cdef), Some(0x0011_1111), Some(0x0022_2222)));
        assert!(f.tiles.as_ref().unwrap().updates.iter().any(|u| matches!(&u.data, TileData::Pixels(_))), "pixel tiles");
        // The credit went back at once: the renderer is told, and the credit takes another frame.
        let released = loop {
            match peer.recv() {
                Some((ToRenderer::Release { buffer, .. }, _)) => break Some(buffer),
                Some(_) => continue,
                None => break None,
            }
        };
        assert_eq!(released, Some(credit));
        // Unchanged tiles come from the browser's copy; (0, 0) again as a new generation with one more tile.
        let mut more = vec![0x0033_3333u32; 65536];
        more[0] = 0x00fe_dcba;
        send_tile_chunks(&peer, credit, &more);
        peer.send(&ToBrowser::TileFrame { tab: 1, epoch: 1, meta: tile_meta(&[tile(0, 4, WireTileData::Unchanged), tile(1, 5, WireTileData::Slot { buffer: credit, slot: 0 })]) });
        let Some(FromContent::Frame(g)) = until(&rx, 10, |m| matches!(m, FromContent::Frame(_))) else { panic!("no second frame") };
        assert_eq!((g.pixel(7, 5), g.pixel(256, 0)), (Some(0x00ab_cdef), Some(0x00fe_dcba)));
        let (a, b) = (&f.tiles.as_ref().unwrap().updates[0], &g.tiles.as_ref().unwrap().updates[0]);
        match (&a.data, &b.data) {
            (TileData::Pixels(x), TileData::Pixels(y)) => assert!(x.same(y), "an unchanged tile is not copied again"),
            _ => panic!("pixels expected"),
        }
        // An unchanged tile the browser lacks is dropped and the renderer is asked to send everything again.
        peer.send(&ToBrowser::TileFrame { tab: 1, epoch: 1, meta: tile_meta(&[tile(0, 9, WireTileData::Unchanged), tile(1, 5, WireTileData::Unchanged)]) });
        let Some(FromContent::Frame(h)) = until(&rx, 10, |m| matches!(m, FromContent::Frame(_))) else { panic!("no third frame") };
        assert_eq!(h.tiles.as_ref().unwrap().updates.len(), 1);
        let got_resync = loop {
            match peer.recv() {
                Some((ToRenderer::ResyncTiles { tab: 1, .. }, _)) => break true,
                Some(_) => continue,
                None => break false,
            }
        };
        assert!(got_resync);
        assert!(!process.closing.load(Ordering::SeqCst));
        drop(entry);
        // More tiles than one credit holds come in two: each slot is of the credit named.
        {
            let (process, end) = rig(&["https://a.test"], false, &cfg);
            let (sink, rx) = sink();
            let _entry = add_tab_with(&process, 1, 1, sink);
            let peer = Peer { end };
            let (c, _) = peer.alloc(1, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).expect("granted");
            let (c2, _) = peer.alloc(2, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).expect("granted");
            send_tile_chunks(&peer, c, &pixels[..65536]);
            send_tile_chunks(&peer, c2, &more);
            peer.send(&ToBrowser::TileFrame { tab: 1, epoch: 1, meta: tile_meta(&[tile(0, 1, WireTileData::Slot { buffer: c, slot: 0 }), tile(1, 1, WireTileData::Slot { buffer: c2, slot: 0 })]) });
            // (The renderer gives the second back behind the frame that used it.)
            peer.send(&ToBrowser::FreeBuffer { tab: 1, epoch: 1, kind: BUFFER_TILES, stream: 0, buffer: c2 });
            let Some(FromContent::Frame(f)) = until(&rx, 10, |m| matches!(m, FromContent::Frame(_))) else { panic!("no frame of two credits") };
            assert_eq!((f.pixel(7, 5), f.pixel(256, 0), f.pixel(300, 0)), (Some(0x0011_1111), Some(0x00fe_dcba), Some(0x0033_3333)));
            assert!(!process.closing.load(Ordering::SeqCst));
        }
        // Violations drop the renderer: each on its own process.
        let cases = ["unknown credit", "slot beyond the chunks", "slot named twice", "chunks missing", "a second credit without chunks"];
        for what in cases {
            let (process, end) = rig(&["https://a.test"], false, &cfg);
            let (sink, _rx) = sink();
            let _entry = add_tab_with(&process, 1, 1, sink);
            let peer = Peer { end };
            let (c, _) = peer.alloc(1, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).expect("granted");
            let (c2, _) = peer.alloc(2, 1, BUFFER_TILES, 0, GRANT_BYTES as u64).expect("granted");
            let slot = |buffer, slot| WireTileData::Slot { buffer, slot };
            let wire = match what {
                "unknown credit" => vec![tile(0, 5, slot(c + 99, 0))],
                "slot beyond the chunks" => { send_tile_chunks(&peer, c, &pixels[..65536]); vec![tile(0, 5, slot(c, 1))] }
                "slot named twice" => { send_tile_chunks(&peer, c, &pixels); vec![tile(0, 5, slot(c, 0)), tile(1, 5, slot(c, 0))] }
                "chunks missing" => vec![tile(0, 5, slot(c, 0))],
                _ => { send_tile_chunks(&peer, c, &pixels[..65536]); vec![tile(0, 5, slot(c, 0)), tile(1, 5, slot(c2, 0))] }
            };
            peer.send(&ToBrowser::TileFrame { tab: 1, epoch: 1, meta: tile_meta(&wire) });
            assert!(dropped(&process), "{what} drops the renderer");
        }
        // Chunks to a credit that was never granted, and a frame that is not a tile frame at all.
        let (process, end) = rig(&["https://a.test"], false, &cfg);
        let _entry = add_tab(&process, 1, 1);
        let peer = Peer { end };
        // (One small chunk: the browser stops reading at the first.)
        send_tile_chunks(&peer, 4242, &pixels[..1024]);
        assert!(dropped(&process), "chunks for an unknown credit drop the renderer");
        let (process, end) = rig(&["https://a.test"], false, &cfg);
        let _entry = add_tab(&process, 1, 1);
        let peer = Peer { end };
        peer.send(&ToBrowser::TileFrame { tab: 1, epoch: 1, meta: vec![1, 2, 3] });
        assert!(dropped(&process), "garbage drops the renderer");
    }

    #[test]
    fn buffer_requests_are_bounded_and_a_vanished_tab_is_a_refusal() {
        // A gone tab: refused, not a violation.
        let (process, peer, _e) = rig_with_tabs(&[1]);
        assert!(peer.alloc(1, 99, BUFFER_FRAME, 0, 4096).is_none());
        assert!(peer.alloc(2, 1, BUFFER_FRAME, 0, 4096).is_some(), "the process lives on");
        assert!(!process.closing.load(Ordering::SeqCst));
        // MAX_MAPPED buffers are granted to a tab (one already was), the next is a violation.
        for i in 1..MAX_MAPPED {
            assert!(peer.alloc(10 + i as u64, 1, BUFFER_FRAME, 0, 4096).is_some());
        }
        let _ = peer.alloc(4, 1, BUFFER_FRAME, 0, 4096);
        assert!(dropped(&process), "more buffers than a renderer's pool holds");
        let cases: [(&str, u8, u64); 6] = [
            ("empty", BUFFER_FRAME, 0),
            ("not whole pixels", BUFFER_FRAME, 6),
            ("above the frame limit", BUFFER_FRAME, (MAX_FRAME_BUFFER + 4) as u64),
            ("unknown kind", 7, 4096),
            ("video above the picture limit", BUFFER_VIDEO, (MAX_VIDEO_BYTES + 4) as u64),
            ("video not whole pixels", BUFFER_VIDEO, 6),
        ];
        for (name, kind, len) in cases {
            let (process, peer, _e) = rig_with_tabs(&[1]);
            let _ = peer.alloc(1, 1, kind, 1, len);
            assert!(dropped(&process), "{name}");
        }
        // A stream holds at most six picture buffers.
        let (process, peer, _e) = rig_with_tabs(&[1]);
        for i in 0..6 {
            assert!(peer.alloc(i + 1, 1, BUFFER_VIDEO, 1, 4096).is_some());
        }
        let _ = peer.alloc(9, 1, BUFFER_VIDEO, 1, 4096);
        assert!(dropped(&process));
    }

    #[test]
    fn frames_may_only_use_buffers_granted_to_their_tab() {
        // Control: a granted buffer within its length is accepted (a frame
        // that does not decode is dropped and its buffer given back).
        let (process, peer, _e) = rig_with_tabs(&[1]);
        let (id, _fd) = peer.alloc(1, 1, BUFFER_FRAME, 0, 8192).unwrap();
        #[cfg(target_os = "macos")]
        peer.send_pixels(BUFFER_FRAME, 0, id, &[0; 8192]);
        peer.send(&frame_message(1, id, 8192));
        match peer.recv() {
            Some((ToRenderer::Release { tab: 1, buffer, .. }, _)) => assert_eq!(buffer, id),
            other => panic!("expected the buffer back, got {other:?}"),
        }
        assert!(!process.closing.load(Ordering::SeqCst));

        // A buffer id the renderer was never given.
        let (process, peer, _e) = rig_with_tabs(&[1]);
        peer.send(&frame_message(1, 777, 16));
        assert!(dropped(&process), "unknown id");
        // A length beyond the buffer.
        let (process, peer, _e) = rig_with_tabs(&[1]);
        let (id, _fd) = peer.alloc(1, 1, BUFFER_FRAME, 0, 4096).unwrap();
        peer.send(&frame_message(1, id, 8192));
        assert!(dropped(&process), "length above the buffer");
        // A buffer granted to another tab.
        let (process, peer, _e) = rig_with_tabs(&[1, 2]);
        let (id, _fd) = peer.alloc(1, 1, BUFFER_FRAME, 0, 4096).unwrap();
        peer.send(&frame_message(2, id, 4096));
        assert!(dropped(&process), "another tab's buffer");
        // A buffer the renderer freed.
        let (process, peer, _e) = rig_with_tabs(&[1]);
        let (id, _fd) = peer.alloc(1, 1, BUFFER_FRAME, 0, 4096).unwrap();
        peer.send(&ToBrowser::FreeBuffer { tab: 1, epoch: 1, kind: BUFFER_FRAME, stream: 0, buffer: id });
        peer.send(&frame_message(1, id, 4096));
        assert!(dropped(&process), "freed id");
        // A descriptor on a frame (they are never sent that way any more).
        let (process, peer, _e) = rig_with_tabs(&[1]);
        let (id, fd) = peer.alloc(1, 1, BUFFER_FRAME, 0, 4096).unwrap();
        let fd = fd.unwrap_or_else(|| std::fs::File::open("/dev/null").unwrap().into());
        peer.end.send(KIND_TO_BROWSER, &to_bytes(&frame_message(1, id, 4096)), &[std::os::fd::AsFd::as_fd(&fd)]).unwrap();
        assert!(dropped(&process), "descriptor attached");
    }

    #[test]
    fn video_pictures_may_only_use_buffers_granted_to_their_stream() {
        let picture = |stream: u32, buffer: u32, len: u64| ToBrowser::VideoPicture { tab: 1, epoch: 1, stream, buffer, buffer_len: len, width: 32, height: 32, seq: 1 };
        let (process, peer, entries) = rig_with_tabs(&[1]);
        let (id, _fd) = peer.alloc(1, 1, BUFFER_VIDEO, 5, 4096).unwrap();
        #[cfg(target_os = "macos")]
        peer.send_pixels(BUFFER_VIDEO, 5, id, &[0; 4096]);
        peer.send(&picture(5, id, 4096));
        let deadline = Instant::now() + Duration::from_secs(5);
        while entries[0].videos.pictures() == 0 {
            assert!(Instant::now() < deadline, "the picture was accepted");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!process.closing.load(Ordering::SeqCst));
        // Another stream's buffer.
        peer.send(&picture(6, id, 4096));
        assert!(dropped(&process), "buffer of another stream");
        // An invented id, and a length beyond the buffer.
        let (process, peer, _e) = rig_with_tabs(&[1]);
        peer.send(&picture(5, 1234, 4096));
        assert!(dropped(&process), "unknown id");
        let (process, peer, _e) = rig_with_tabs(&[1]);
        let (id, _fd) = peer.alloc(1, 1, BUFFER_VIDEO, 5, 4096).unwrap();
        peer.send(&picture(5, id, 8192));
        assert!(dropped(&process), "length above the buffer");
        // A buffer too small for the announced picture.
        let (process, peer, _e) = rig_with_tabs(&[1]);
        let (id, _fd) = peer.alloc(1, 1, BUFFER_VIDEO, 5, 1024).unwrap();
        peer.send(&picture(5, id, 1024));
        assert!(dropped(&process), "picture larger than its buffer");
    }

    #[test]
    fn font_open_answers_only_for_catalog_files_with_a_read_only_descriptor() {
        let (process, peer, _e) = rig_with_tabs(&[]);
        peer.send(&ToBrowser::FontOpen { id: 1, file: u32::MAX });
        match peer.recv() {
            Some((ToRenderer::Granted { id: 1, buffer: 0 }, fds)) => assert!(fds.is_empty(), "no descriptor for an index outside the catalog"),
            other => panic!("{other:?}"),
        }
        let count = fonts::file_count();
        peer.send(&ToBrowser::FontOpen { id: 2, file: count as u32 });
        assert!(matches!(peer.recv(), Some((ToRenderer::Granted { id: 2, buffer: 0 }, fds)) if fds.is_empty()));
        if count > 0 {
            peer.send(&ToBrowser::FontOpen { id: 3, file: 0 });
            let Some((ToRenderer::Granted { id: 3, .. }, mut fds)) = peer.recv() else { panic!("no answer") };
            let mut file = std::fs::File::from(fds.pop().expect("a descriptor"));
            let mut head = [0u8; 4];
            file.read_exact(&mut head).expect("readable");
            assert!(file.write_all(b"x").is_err(), "the descriptor is read-only");
        }
        assert!(!process.closing.load(Ordering::SeqCst));
        // A descriptor sent with the request is a violation.
        let (process, peer, _e) = rig_with_tabs(&[]);
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        peer.end.send(KIND_TO_BROWSER, &to_bytes(&ToBrowser::FontOpen { id: 1, file: 0 }), &[std::os::fd::AsFd::as_fd(&a)]).unwrap();
        assert!(dropped(&process));
    }

    /// A tab whose renderer misbehaves as `mode` says (see `renderer::attack`).
    fn hostile_tab(t: &TestHost, mode: &str, tab: u64, site: &str) -> (ContentHandle, Received) {
        // (The attacks are on canvas frames: with the tiles on, the renderer sends canvases.)
        let _env = ChildEnv::set(&[("RH_TEST_SHM_ATTACK", mode), ("RH_TILES_NO_TRANSPORT", "1")]);
        t.spawn(tab, 1, Some(site))
    }

    const BLUE_PAGE: &str = "<!doctype html><body style=\"margin:0;background:#0000ff\">x</body>";

    fn is_blue(m: &FromContent) -> bool {
        let blue = Color::rgb(0, 0, 255).to_u32();
        matches!(m, FromContent::Frame(f) if f.pixel(100, 5) == Some(blue))
    }

    #[test]
    fn a_renderer_that_tries_to_resize_its_buffers_fails_and_the_browser_keeps_compositing() {
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = hostile_tab(&t, "truncate", 1, A);
        load(&handle, BLUE_PAGE);
        assert!(until(&rx, 30, is_blue).is_some(), "the first frame was composited");
        let pid = pid_of(&handle);
        let granted: usize = report_of(pid, "granted_len").parse().unwrap();
        assert!(granted >= 320 * 240 * 4);
        // On macOS only the browser owns the image storage. The renderer
        // must never receive a descriptor it could use to resize it.
        #[cfg(target_os = "macos")]
        assert_eq!(report_of(pid, "granted_fd"), "false");
        // ("same" is a no-op that Linux accepts.)
        #[cfg(target_os = "linux")]
        for size in ["0", "4096", "minus4", "plus"] {
            let result = report_of(pid, &format!("trunc{size}"));
            assert!(result.starts_with("err:"), "ftruncate({size}) must fail in the renderer, got {result}");
        }
        // The tab keeps working: more frames, from the same (or new) buffers.
        let green = Color::rgb(0, 255, 0).to_u32();
        load(&handle, "<!doctype html><body style=\"margin:0;background:#00ff00\">y</body>");
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Frame(f) if f.pixel(100, 5) == Some(green))).is_some());
        assert_eq!(eval(&handle, &rx, "1+1"), "2");
    }

    /// The renderer announces a bad buffer: its process is dropped (its tab
    /// shows the crash page), another site's process is untouched.
    fn hostile_frame_drops_the_process(mode: &str) {
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = hostile_tab(&t, mode, 1, A);
        let (other, other_rx) = t.spawn(2, 1, Some(B));
        load(&handle, BLUE_PAGE);
        assert!(until(&rx, 30, |m| matches!(m, FromContent::Crashed(_))).is_some(), "{mode}: the tab crashed");
        assert!(gone(pid_of(&handle), 10), "{mode}: the process is gone");
        load(&other, BLUE_PAGE);
        assert!(until(&other_rx, 30, is_blue).is_some(), "{mode}: the other process still renders");
    }

    #[test]
    fn a_frame_in_an_unknown_buffer_drops_the_renderer() {
        hostile_frame_drops_the_process("unknown_id");
    }

    #[test]
    fn a_frame_longer_than_its_buffer_drops_the_renderer() {
        hostile_frame_drops_the_process("huge_len");
    }

    #[test]
    fn a_frame_in_another_tabs_buffer_drops_the_renderer() {
        let t = TestHost::new(ProcessModel::Site, 12);
        let (first, rx1) = hostile_tab(&t, "other_tab", 1, A);
        load(&first, BLUE_PAGE);
        assert!(until(&rx1, 30, is_blue).is_some(), "the first tab paints from its own buffer");
        let (second, rx2) = t.spawn(2, 1, Some(A));
        assert_eq!(pid_of(&first), pid_of(&second), "same site, same process");
        load(&second, BLUE_PAGE);
        assert!(until(&rx2, 30, |m| matches!(m, FromContent::Crashed(_))).is_some(), "the tab that used another's buffer crashed");
        assert!(until(&rx1, 30, |m| matches!(m, FromContent::Crashed(_))).is_some(), "so did the process's other tab");
        assert!(gone(pid_of(&first), 10));
        let (third, rx3) = t.spawn(3, 1, Some(B));
        load(&third, BLUE_PAGE);
        assert!(until(&rx3, 30, is_blue).is_some(), "the browser is fine");
    }

    #[test]
    fn a_sandboxed_renderer_loads_system_fonts_through_descriptors() {
        let count = fonts::file_count();
        if count == 0 {
            eprintln!("no system fonts on this machine: nothing to load");
            return;
        }
        let rig = SelfCheckRig::new("fonts");
        let font = fonts::path_of(0).unwrap().display().to_string();
        let mut env = rig.env();
        env.push(("RH_RENDERER_FONTTEST", "1".into()));
        env.push(("RH_RENDERER_SELFTEST_FONT", font));
        // The base profile: without the VideoToolbox rules, which let a macOS
        // renderer read /System/Library (where the system fonts live).
        env.push(("RH_SANDBOX_VIDEOTOOLBOX", "0".into()));
        let _env = ChildEnv::set(&env.iter().map(|(k, v)| (*k, v.as_str())).collect::<Vec<_>>());
        let t = TestHost::new(ProcessModel::Site, 12);
        let mut cfg = config(view());
        cfg.system_fonts = true;
        let started = Instant::now();
        let (handle, rx) = t.spawn_with(1, 1, Some(A), cfg);
        let pid = pid_of(&handle);
        assert!(!layers_of(&handle).is_empty(), "sandboxed");
        let direct = report_of(pid, "font_open");
        assert!(direct.starts_with("err:"), "a font path must not open directly in the sandbox, got {direct}");
        let tried: usize = report_of(pid, "fonts_tried").parse().unwrap();
        let failed: usize = report_of(pid, "fonts_failed").parse().unwrap();
        let failed_names = report_of(pid, "fonts_failed_names");
        let requests: usize = report_of(pid, "font_requests").parse().unwrap();
        let max_open: usize = report_of(pid, "font_max_open").parse().unwrap();
        eprintln!("FONTS catalog files={count}; renderer loaded a face of {}/{tried} families asking the browser for {requests} files (at most {max_open} open at once) in {:?}; not loaded: [{failed_names}]", tried - failed, started.elapsed());
        // Control: what loads without the sandbox, straight from disk. A face
        // the font code itself cannot parse fails there too.
        let (control_tried, control_failed) = renderer::load_families();
        assert_eq!(tried, control_tried);
        for name in failed_names.split('|').filter(|n| !n.is_empty()) {
            assert!(control_failed.iter().any(|c| c == name), "{name} loads without the sandbox but not through the descriptors");
        }
        assert!(tried > 0 && failed <= control_failed.len());
        assert!(requests > 0 && max_open <= 64, "{requests} requests, {max_open} open");
        // And pages still paint with the catalog installed.
        load(&handle, BLUE_PAGE);
        assert!(until(&rx, 30, is_blue).is_some());
    }

    // ------------------------------------------------------- video and audio

    /// Serves the media fixtures (with byte ranges) and a page per fixture:
    /// `/video/<file>` and `/audio/<file>`.
    fn media_server() -> u16 {
        serve_conn(|head, mut stream| {
            let path = path_of(&head);
            if let Some(name) = path.strip_prefix("/f/") {
                let data = std::fs::read(format!("{}/../crates/media/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap_or_default();
                let mime = match name.rsplit('.').next().unwrap_or("") {
                    "webm" => "video/webm",
                    "mp4" => "video/mp4",
                    "ogg" => "audio/ogg",
                    "opus" => "audio/ogg; codecs=opus",
                    _ => "application/octet-stream",
                };
                let range = header_of(&head, "range").and_then(|r| {
                    let spec = r.strip_prefix("bytes=")?;
                    let (a, b) = spec.split_once('-')?;
                    let a: usize = a.parse().ok()?;
                    let b: usize = b.parse().ok().unwrap_or(data.len().saturating_sub(1));
                    (a < data.len()).then(|| (a, b.min(data.len() - 1)))
                });
                let (status, extra, body) = match range {
                    Some((a, b)) => ("206 Partial Content", format!("Content-Range: bytes {a}-{b}/{}\r\n", data.len()), &data[a..=b]),
                    None => ("200 OK", String::new(), &data[..]),
                };
                let head = format!("HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
                return;
            }
            const HANG: &str = "setTimeout(function(){for(;;){}},1500);";
            let page = if path == "/busy/element" {
                format!("<!doctype html><body><audio id=a loop src=\"/f/tone.ogg\"></audio><script>document.getElementById('a').play();{HANG}</script></body>")
            } else if path == "/busy/graph" {
                format!("<!doctype html><body><script>var c=new AudioContext(),o=c.createOscillator();o.connect(c.destination);o.start();{HANG}</script></body>")
            } else if path == "/busy/slow-graph" {
                // Seconds of work before the sound, as making it takes on a busy machine: reported as a hang too.
                format!("<!doctype html><body><script>for(var e=performance.now()+4000;performance.now()<e;);var c=new AudioContext(),o=c.createOscillator();o.connect(c.destination);o.start();{HANG}</script></body>")
            } else if let Some(file) = path.strip_prefix("/video/") {
                format!("<!doctype html><body style=\"margin:0;background:#fff\"><video id=v width=128 height=96 muted loop src=\"/f/{file}\"></video><script>var v=document.getElementById('v');v.muted=true;v.play();</script></body>")
            } else if let Some(file) = path.strip_prefix("/audio/") {
                format!("<!doctype html><body><audio id=a loop src=\"/f/{file}\"></audio><script>var a=document.getElementById('a');a.play();</script></body>")
            } else {
                String::new()
            };
            respond(&mut stream, "text/html", "", page.as_bytes());
        })
    }

    /// Composite the frame's video layer over a canvas the size of the view
    /// and read the pixel at the middle of the 128x96 video box.
    fn video_pixel(frame: &Frame) -> Option<(u8, u8, u8)> {
        use rabbithole_engine::gfx::{Canvas, Rect};
        let mut dst = Canvas::new(320, 240);
        frame.present(&mut dst, Rect::new(0.0, 0.0, 320.0, 240.0), frame.scroll, frame.scale);
        let px = dst.data[48 * 320 + 64];
        Some(((px >> 16) as u8, (px >> 8) as u8, px as u8))
    }

    /// Play `file` in a sandboxed renderer and wait until the browser shows
    /// a picture whose middle pixel satisfies `want`. Returns the pixel and
    /// the pictures received.
    fn play_video(file: &str, want: impl Fn((u8, u8, u8)) -> bool) -> Result<((u8, u8, u8), usize), String> {
        // The page autoplays: video starts by itself only where it is allowed.
        let _env = ChildEnv::set(&[("RH_AUTOPLAY", "1")]);
        let port = media_server();
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = t.spawn(1, 1, Some(KEY_127));
        let pid = pid_of(&handle);
        let layers = layers_of(&handle);
        assert!(!layers.is_empty(), "the renderer is sandboxed");
        navigate(&handle, &format!("http://127.0.0.1:{port}/video/{file}"));
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut with_video: Option<Frame> = None;
        let mut last = None;
        while Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(FromContent::Frame(f)) => {
                    if !f.video.is_empty() {
                        with_video = Some(f);
                    }
                }
                Ok(FromContent::Crashed(why)) => return Err(format!("the renderer crashed: {why}")),
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if let Some(px) = with_video.as_ref().and_then(video_pixel) {
                last = Some(px);
                if want(px) {
                    // The canvas can show the first picture before the first
                    // VideoPicture message is handled: wait for the stream.
                    let until = Instant::now() + Duration::from_secs(10);
                    while process_video_pictures(pid) == 0 && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    return Ok((px, process_video_pictures(pid)));
                }
            }
        }
        Err(format!("no matching picture in 60 s (frame with a video layer: {}, last pixel {last:?}, pictures {})", with_video.is_some(), process_video_pictures(pid)))
    }

    #[test]
    fn a_vp9_video_plays_in_a_sandboxed_renderer_and_the_browser_composites_it() {
        let (px, pictures) = play_video("blue-vp9.webm", |(r, g, b)| b > 180 && r < 70 && g < 70).unwrap();
        assert!(pictures >= 1, "VideoPicture messages arrived: {pictures} ({px:?})");
    }

    #[test]
    fn an_av1_video_plays_in_a_sandboxed_renderer_and_the_browser_composites_it() {
        let (px, pictures) = play_video("red-av1.webm", |(r, g, b)| r > 180 && g < 70 && b < 70).unwrap();
        assert!(pictures >= 1, "VideoPicture messages arrived: {pictures} ({px:?})");
    }

    /// Only one test at a time may replace the browser's audio device.
    static AUDIO_TEST: Mutex<()> = Mutex::new(());

    /// Closing a tab, and Stop in the "not responding" bar, drop the tab's
    /// renderer: a page in an endless script falls silent then, not when the
    /// script is stopped.
    #[test]
    fn a_hung_page_falls_silent_when_its_tab_is_closed() {
        let _one = AUDIO_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let _env = ChildEnv::set(&[("RH_AUTOPLAY", "1")]);
        let port = media_server();
        for kind in ["element", "graph", "slow-graph"] {
            let capture = rabbithole_engine::script::media_audio::install_capture();
            let t = TestHost::new(ProcessModel::Site, 12);
            let (handle, rx) = t.spawn(1, 1, Some(KEY_127));
            navigate(&handle, &format!("http://127.0.0.1:{port}/busy/{kind}"));
            assert!(until(&rx, 60, |m| matches!(m, FromContent::Hanging)).is_some(), "{kind}: the page hangs");
            // (The report may have been for the script that starts the sound.)
            let hung = Instant::now();
            while capture.non_silent().0 <= 2000 {
                assert!(hung.elapsed() < Duration::from_secs(30), "{kind}: it was heard: {:?}", capture.non_silent());
                std::thread::sleep(Duration::from_millis(5));
            }
            // In the endless script now: one busy spell since the sound that is long enough to be reported.
            let mut spell = (handle.busy_since(), Instant::now());
            while spell.0.is_none() || spell.1.elapsed() < crate::gui::HANG_AFTER {
                assert!(hung.elapsed() < Duration::from_secs(60), "{kind}: the page hangs once it is heard");
                std::thread::sleep(Duration::from_millis(5));
                let now = handle.busy_since();
                if now != spell.0 { spell = (now, Instant::now()); }
            }
            let (opened, closed) = capture.opened_closed();
            assert!(closed < opened, "{kind}: the device is open: {opened}/{closed}");
            let pid = pid_of(&handle);
            let process = lock(&t.host.procs).iter().find(|p| p.pid == pid).cloned().expect("the renderer");
            // Stopped, the renderer can neither end its script nor say a word: what silences it is the browser
            // as the tab leaves, and that comes before the browser gives the process up.
            // SAFETY: SIGSTOP to the renderer child this test started.
            assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGSTOP) }, 0);
            let left = Instant::now();
            drop(handle);
            while { let (opened, closed) = capture.opened_closed(); closed < opened } {
                assert!(left.elapsed() < Duration::from_secs(30), "{kind}: the device stays open");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!process.shutting_down.load(Ordering::SeqCst), "{kind}: heard until the renderer was given up, {:?}", left.elapsed());
            eprintln!("{kind}: silent after {:?}", left.elapsed());
        }
    }

    #[test]
    fn audio_from_a_sandboxed_renderer_reaches_the_browsers_device_and_dies_with_the_renderer() {
        let _one = AUDIO_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let capture = rabbithole_engine::script::media_audio::install_capture();
        let _env = ChildEnv::set(&[("RH_AUTOPLAY", "1")]);
        let port = media_server();
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, _rx) = t.spawn(1, 1, Some(KEY_127));
        let pid = pid_of(&handle);
        assert!(!layers_of(&handle).is_empty(), "the renderer is sandboxed");
        navigate(&handle, &format!("http://127.0.0.1:{port}/audio/tone.ogg"));
        let deadline = Instant::now() + Duration::from_secs(60);
        while capture.non_silent().0 < 2000 {
            assert!(Instant::now() < deadline, "no audio reached the browser's device: frames {} non-silent {:?} opened/closed {:?}", capture.frames(), capture.non_silent(), capture.opened_closed());
            std::thread::sleep(Duration::from_millis(50));
        }
        let (loud, peak) = capture.non_silent();
        assert!(peak > 0.05, "a tone, not noise floor: peak {peak} over {loud} samples");
        assert_eq!(capture.format(), (48_000, 2));
        let (opened, closed) = capture.opened_closed();
        assert!(opened >= 1 && closed < opened, "the device is open while the page plays: {opened}/{closed}");
        // Kill the renderer while it plays: the browser closes the stream.
        // SAFETY: SIGKILL to the renderer child this test started.
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            let (o, c) = capture.opened_closed();
            if c >= o {
                break;
            }
            assert!(Instant::now() < deadline, "the browser closed the device of the dead renderer: {o}/{c}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn the_browser_credits_audio_it_plays_and_refuses_a_renderer_that_floods_it() {
        let _one = AUDIO_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let capture = rabbithole_engine::script::media_audio::install_capture();
        let cfg = config(view());
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let RpcReply::Audio(Ok(format)) = raw.call(1, RpcCall::AudioOpen) else { panic!("the browser opens its device") };
        assert_eq!((format.rate, format.channels, format.name.as_str()), (48_000, 2, "capture"));
        // 0.3 s of a tone, credited back as the device consumes it.
        let tone: Vec<f32> = (0..14_400).flat_map(|i| { let s = (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5; [s, s] }).collect();
        raw.send(&ToBrowser::AudioData { stream: format.stream, samples: tone });
        let mut credited = 0u64;
        let deadline = Instant::now() + Duration::from_secs(10);
        while credited < 14_400 {
            assert!(Instant::now() < deadline, "credits so far: {credited}");
            if let Some(ToRenderer::AudioCredit { stream, frames, .. }) = raw.next(Duration::from_millis(200)) {
                assert_eq!(stream, format.stream);
                credited += frames as u64;
            }
        }
        assert!(capture.non_silent().0 > 1000, "the tone reached the device");
        // Not whole frames, then more than a second at once: protocol violations.
        raw.send(&ToBrowser::AudioData { stream: format.stream, samples: vec![0.1; 3] });
        let deadline = Instant::now() + Duration::from_secs(10);
        while !process.closing.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "a partial frame is refused");
            std::thread::sleep(Duration::from_millis(20));
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while capture.opened_closed().1 < capture.opened_closed().0 {
            assert!(Instant::now() < deadline, "the device of the refused renderer was closed");
            std::thread::sleep(Duration::from_millis(20));
        }
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let RpcReply::Audio(Ok(format)) = raw.call(2, RpcCall::AudioOpen) else { panic!("the browser opens its device") };
        raw.send(&ToBrowser::AudioData { stream: format.stream, samples: vec![0.0; 100_000] });
        let deadline = Instant::now() + Duration::from_secs(10);
        while !process.closing.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "more than a second of audio at once is refused");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Play the H.264 fixture in a sandboxed renderer: "played" (the browser
    /// shows green) or "unsupported" (the page gets `MEDIA_ERR_SRC_NOT_SUPPORTED`).
    /// Either way the renderer must carry on.
    fn h264_outcome() -> &'static str {
        let port = media_server();
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = t.spawn(1, 1, Some(KEY_127));
        assert!(!layers_of(&handle).is_empty(), "the renderer is sandboxed");
        navigate(&handle, &format!("http://127.0.0.1:{port}/video/green-h264-frag.mp4"));
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut with_video: Option<Frame> = None;
        let mut next_probe = Instant::now();
        let mut last_pixel = None;
        let outcome = loop {
            assert!(Instant::now() < deadline, "neither played nor failed in 60 s (video layer: {}, last pixel {last_pixel:?})", with_video.is_some());
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(FromContent::Frame(f)) if !f.video.is_empty() => with_video = Some(f),
                Ok(FromContent::Crashed(why)) => panic!("the renderer crashed: {why}"),
                _ => {}
            }
            if let Some((r, g, b)) = with_video.as_ref().and_then(video_pixel) {
                last_pixel = Some((r, g, b));
                if g as i32 > r as i32 + 60 && g as i32 > b as i32 + 60 {
                    break "played";
                }
            }
            if Instant::now() >= next_probe {
                next_probe = Instant::now() + Duration::from_millis(500);
                handle.send(ToContent::Eval("(function(){var v=document.getElementById('v');return v&&v.error?String(v.error.code):'-'})()".into()));
                if let Some(FromContent::EvalResult(text)) = until(&rx, 5, |m| matches!(m, FromContent::EvalResult(_))) {
                    if text.contains('4') {
                        break "unsupported";
                    }
                }
            }
        };
        assert_eq!(eval(&handle, &rx, "1+1"), "2", "the renderer still answers");
        outcome
    }

    /// The Seatbelt profile lets VideoToolbox decode (see `crates/sandbox/src/macos.rs`).
    #[cfg(target_os = "macos")]
    #[test]
    fn h264_plays_in_a_sandboxed_renderer_on_macos() {
        // The page autoplays: video starts by itself only where it is allowed.
        let _env = ChildEnv::set(&[("RH_AUTOPLAY", "1")]);
        assert_eq!(h264_outcome(), "played");
    }

    /// Without the VideoToolbox rules (macOS, `RH_SANDBOX_VIDEOTOOLBOX=0`) or
    /// without a system decoder (Linux) the page fails gracefully.
    #[test]
    fn h264_fails_gracefully_where_the_sandbox_has_no_decoder() {
        let _env = ChildEnv::set(&[("RH_SANDBOX_VIDEOTOOLBOX", "0"), ("RH_AUTOPLAY", "1")]);
        assert_eq!(h264_outcome(), "unsupported");
    }

    // ----------------------------------------------------- navigations (nav.rs)

    /// One request a test server saw.
    #[derive(Clone, Debug, PartialEq)]
    struct Seen {
        host: String,
        method: String,
        path: String,
        body: String,
        fetch_dest: Option<String>,
    }

    /// Serve `respond(request, port)` (a whole HTTP response) on 127.0.0.1 and
    /// record every request with its method and body. The two "sites" of these
    /// tests are the host names `127.0.0.1` and `localhost`, which reach the
    /// same server and have different site keys (the port is not part of it).
    fn recording_server(respond: impl Fn(&Seen, u16) -> Vec<u8> + Send + Sync + 'static) -> (u16, Arc<Mutex<Vec<Seen>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let (log, respond) = (seen.clone(), Arc::new(respond));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let (log, respond) = (log.clone(), respond.clone());
                std::thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        match stream.read(&mut byte) {
                            Ok(1) => head.push(byte[0]),
                            _ => return,
                        }
                    }
                    let head = String::from_utf8_lossy(&head).to_string();
                    let length: usize = header_of(&head, "content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                    let mut body = vec![0u8; length];
                    if stream.read_exact(&mut body).is_err() {
                        return;
                    }
                    let host = header_of(&head, "host").unwrap_or_default();
                    let request = Seen {
                        host: host.split(':').next().unwrap_or("").to_string(),
                        method: head.split_whitespace().next().unwrap_or("").to_string(),
                        path: path_of(&head),
                        body: String::from_utf8_lossy(&body).to_string(),
                        fetch_dest: header_of(&head, "sec-fetch-dest"),
                    };
                    log.lock().unwrap().push(request.clone());
                    let _ = stream.write_all(&respond(&request, port));
                });
            }
        });
        (port, seen)
    }

    fn redirect(status: u16, location: &str) -> Vec<u8> {
        format!("HTTP/1.1 {status} Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
    }

    const FORM: &str = "a=1&b=two";

    fn form() -> rabbithole_engine::net::Body {
        rabbithole_engine::net::Body { content_type: "application/x-www-form-urlencoded".into(), data: FORM.as_bytes().to_vec() }
    }

    fn count(seen: &Arc<Mutex<Vec<Seen>>>, host: &str, method: &str, path: &str) -> usize {
        seen.lock().unwrap().iter().filter(|s| s.host == host && s.method == method && s.path == path).count()
    }

    fn assert_redirect_requests(seen: &Mutex<Vec<Seen>>, final_host: &str, expected: &[(&str, &str, &str, &str)]) {
        let seen = seen.lock().unwrap();
        // The final page may queue a favicon on a background thread. Only
        // its bodyless image GET is optional, even at the same path.
        let (favicons, requests): (Vec<_>, Vec<_>) = seen.iter().partition(|request| {
            request.host == final_host
                && request.method == "GET"
                && request.path == "/favicon.ico"
                && request.body.is_empty()
                && request.fetch_dest.as_deref() == Some("image")
        });
        let requests: Vec<_> = requests.iter().map(|request| {
            (request.host.as_str(), request.method.as_str(), request.path.as_str(), request.body.as_str())
        }).collect();
        assert_eq!(requests.as_slice(), expected, "all requests: {seen:?}");
        assert!(favicons.len() <= 1, "all requests: {seen:?}");
    }

    /// A server whose `/start` on 127.0.0.1 answers `status` towards
    /// `localhost:{port}/landing` (a page, whatever the method).
    fn cross_site_server(status: u16) -> (u16, Arc<Mutex<Vec<Seen>>>) {
        recording_server(move |r, port| match (r.host.as_str(), r.path.as_str()) {
            ("127.0.0.1", "/start") => redirect(status, &format!("http://localhost:{port}/landing")),
            ("localhost", "/landing") => html_response("<!doctype html><title>landed</title><body>landed</body>").into_bytes(),
            _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        })
    }

    /// Run a top-level navigation of `request` in a renderer for 127.0.0.1 and
    /// do what the UI does with what the browser sends it: the navigation the
    /// browser asks for is started in a process for its site. Returns what the
    /// browser asked for, the PIDs of the two renderers and the final commit.
    fn follow_cross_site(request: Request, push_history: bool) -> (Request, bool, u32, u32, Url) {
        let first_key = "http://127.0.0.1";
        let t = TestHost::new(ProcessModel::Site, 12);
        let (h1, rx1) = t.spawn(1, 1, Some(first_key));
        h1.send(ToContent::Navigate { request, push_history });
        let mut committed_in_old = false;
        let moved = until(&rx1, 30, |m| {
            committed_in_old |= matches!(m, FromContent::Committed { .. });
            matches!(m, FromContent::Navigate { .. })
        });
        let Some(FromContent::Navigate { request: next, push_history: next_push }) = moved else { panic!("the browser did not move the tab") };
        assert!(!committed_in_old, "nothing committed in the old process");
        // What the UI does: the swap decision, a handle for the new key, the old one dropped.
        let key = sites::navigation_swap(Some(first_key), &next.url, true).expect("the target is another site");
        assert_eq!(key, "http://localhost");
        let old_pid = pid_of(&h1);
        let (h2, rx2) = t.spawn(1, 2, Some(&key));
        drop(h1);
        h2.send(ToContent::Navigate { request: next.clone(), push_history: next_push });
        let Some(FromContent::Committed { url, .. }) = until(&rx2, 30, |m| matches!(m, FromContent::Committed { .. })) else { panic!("the target did not commit") };
        // The old renderer's load ended quietly: no error page, no commit.
        assert!(until(&rx1, 1, |m| matches!(m, FromContent::Committed { .. })).is_none(), "no page from the old process");
        (next, next_push, old_pid, pid_of(&h2), url)
    }

    #[test]
    fn a_cross_site_redirect_ends_in_the_target_sites_process_without_a_second_request() {
        let (port, seen) = cross_site_server(302);
        let (next, push, old_pid, new_pid, url) = follow_cross_site(Request::get(u(&format!("http://127.0.0.1:{port}/start"))), true);
        assert_eq!((url.host.as_str(), url.path.as_str()), ("localhost", "/landing"));
        assert_ne!(old_pid, new_pid);
        assert!(push, "the redirect keeps the history behaviour of the navigation");
        assert_eq!(next.method, "GET");
        assert_redirect_requests(&seen, "localhost", &[("127.0.0.1", "GET", "/start", ""), ("localhost", "GET", "/landing", "")]);
        assert!(gone(old_pid, 10));
    }

    #[test]
    fn a_post_redirected_across_sites_with_307_reaches_the_target_once_as_a_post() {
        let (port, seen) = cross_site_server(307);
        let (next, _push, _old, _new, url) = follow_cross_site(Request::post(u(&format!("http://127.0.0.1:{port}/start")), form()), false);
        assert_eq!(url.path, "/landing");
        assert_eq!(next.method, "POST");
        assert_eq!(next.body.as_ref().map(|b| b.data.clone()), Some(FORM.as_bytes().to_vec()));
        assert_redirect_requests(&seen, "localhost", &[("127.0.0.1", "POST", "/start", FORM), ("localhost", "POST", "/landing", FORM)]);
    }

    #[test]
    fn a_post_redirected_across_sites_with_308_keeps_method_and_body() {
        let (port, seen) = cross_site_server(308);
        let (next, ..) = follow_cross_site(Request::post(u(&format!("http://127.0.0.1:{port}/start")), form()), true);
        assert_eq!(next.method, "POST");
        assert_redirect_requests(&seen, "localhost", &[("127.0.0.1", "POST", "/start", FORM), ("localhost", "POST", "/landing", FORM)]);
    }

    #[test]
    fn a_post_redirected_across_sites_with_303_becomes_one_get() {
        let (port, seen) = cross_site_server(303);
        let (next, _push, _old, _new, url) = follow_cross_site(Request::post(u(&format!("http://127.0.0.1:{port}/start")), form()), true);
        assert_eq!(url.path, "/landing");
        assert_eq!((next.method.as_str(), next.body.is_none()), ("GET", true));
        assert_redirect_requests(&seen, "localhost", &[("127.0.0.1", "POST", "/start", FORM), ("localhost", "GET", "/landing", "")]);
    }

    #[test]
    fn a_same_site_redirect_stays_in_the_process() {
        let (port, seen) = recording_server(|r, port| match r.path.as_str() {
            "/start" => redirect(302, &format!("http://127.0.0.1:{port}/next")),
            "/next" => html_response("<!doctype html><title>next</title><body>next</body>").into_bytes(),
            _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        });
        let t = TestHost::new(ProcessModel::Site, 12);
        let (h, rx) = t.spawn(1, 1, Some("http://127.0.0.1"));
        h.send(ToContent::Navigate { request: Request::get(u(&format!("http://127.0.0.1:{port}/start"))), push_history: true });
        let mut moved = false;
        let committed = until(&rx, 30, |m| {
            moved |= matches!(m, FromContent::Navigate { .. });
            matches!(m, FromContent::Committed { .. })
        });
        let Some(FromContent::Committed { url, .. }) = committed else { panic!("no commit") };
        assert_eq!(url.path, "/next");
        assert!(!moved, "no process move");
        assert_redirect_requests(&seen, "127.0.0.1", &[("127.0.0.1", "GET", "/start", ""), ("127.0.0.1", "GET", "/next", "")]);
    }

    #[test]
    fn a_post_navigation_that_is_a_download_is_requested_once_and_saved_by_the_browser() {
        let payload: Vec<u8> = (0..300_000u32).map(|n| (n % 251) as u8).collect();
        let served = payload.clone();
        let (port, seen) = recording_server(move |_, _| {
            let mut out = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Disposition: attachment; filename=\"export.bin\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", served.len()).into_bytes();
            out.extend_from_slice(&served);
            out
        });
        let dir = std::env::temp_dir().join(format!("rh-ipc-navdownload-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let t = TestHost::new(ProcessModel::Site, 12);
        let mut cfg = config(view());
        cfg.settings.download_dir = dir.clone();
        let (h, rx) = t.spawn_with(1, 1, Some("http://127.0.0.1"), cfg);
        h.send(ToContent::Navigate { request: Request::post(u(&format!("http://127.0.0.1:{port}/export")), form()), push_history: true });
        let mut committed = false;
        let mut downloading = false;
        let done = until(&rx, 30, |m| {
            committed |= matches!(m, FromContent::Committed { .. });
            downloading |= matches!(m, FromContent::Status(text) if text.starts_with("Downloading"));
            matches!(m, FromContent::Download(crate::gui::loader::DownloadEvent::Done { .. }))
        });
        let Some(FromContent::Download(crate::gui::loader::DownloadEvent::Done { error, .. })) = done else { panic!("no download") };
        assert_eq!(error, None);
        assert_eq!(std::fs::read(dir.join("export.bin")).unwrap(), payload, "the file has every byte");
        // The download thread and the renderer's load are independent: the
        // renderer reports "Downloading ..." when its fetch ends with the
        // marker, which can be after the save finished. Wait for it.
        if !downloading {
            until(&rx, 10, |m| {
                committed |= matches!(m, FromContent::Committed { .. });
                downloading |= matches!(m, FromContent::Status(text) if text.starts_with("Downloading"));
                downloading
            });
        }
        assert!(!committed, "the renderer showed no page: it received no body");
        assert!(downloading, "the load ended as a download");
        // Give a second request time to show up.
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(count(&seen, "127.0.0.1", "POST", "/export"), 1, "the server saw one POST");
        assert_eq!(seen.lock().unwrap().len(), 1, "and nothing else");
        assert_eq!(seen.lock().unwrap()[0].body, FORM);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_redirected_iframe_waits_for_the_browser_to_start_a_separate_renderer() {
        let (port, seen) = recording_server(|r, port| match (r.host.as_str(), r.path.as_str()) {
            ("127.0.0.1", "/page") => html_response("<!doctype html><title>parent</title><body>p<iframe src=\"/frame\" width=\"100\" height=\"50\"></iframe></body>").into_bytes(),
            ("127.0.0.1", "/frame") => redirect(302, &format!("http://localhost:{port}/inner")),
            ("localhost", "/inner") => html_response("<!doctype html><title>inner</title><body>inner</body>").into_bytes(),
            _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        });
        let t = TestHost::new(ProcessModel::Site, 12);
        let (h, rx) = t.spawn(1, 1, Some("http://127.0.0.1"));
        let pid = pid_of(&h);
        h.send(ToContent::Navigate { request: Request::get(u(&format!("http://127.0.0.1:{port}/page"))), push_history: true });
        let mut moved = false;
        let mut commits = 0;
        // Only a browser UI can adopt this descriptor and start the child.
        // This fixture deliberately provides no UI.
        let inner = format!("http://localhost:{port}/inner");
        let snapshot = until(&rx, 20, |m| {
            moved |= matches!(m, FromContent::Navigate { .. });
            commits += matches!(m, FromContent::Committed { .. }) as usize;
            matches!(m, FromContent::RemoteFrames(snapshot) if snapshot.frames.iter().any(|f| f.request.url.to_string() == inner))
        });
        assert!(snapshot.is_some(), "the browser gets an isolated frame descriptor");
        assert_eq!(count(&seen, "localhost", "GET", "/inner"), 0, "no foreign hop in the parent");
        assert_eq!(count(&seen, "127.0.0.1", "GET", "/frame"), 1);
        assert!(!moved, "an iframe never moves the tab");
        assert_eq!(commits, 1, "one document committed, the parent");
        assert_eq!(pid_of(&h), pid);
    }

    // ------------------------------------------------ ORB and per-tab blocking

    fn respond_with(stream: &mut TcpStream, status: &str, headers: &str, body: &[u8]) {
        let head = format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
    }

    /// One origin of the ORB tests; run it on two ports for two origins.
    fn orb_server() -> u16 {
        let png = rabbithole_engine::net::base64_decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==").unwrap();
        serve_conn(move |head, mut stream| match path_of(&head).split('?').next().unwrap_or("") {
            "/json" => respond(&mut stream, "application/json", "", b"{\"secret\": 1}"),
            "/json-cors" => respond(&mut stream, "application/json", "Access-Control-Allow-Origin: *\r\n", b"{\"shared\": 1}"),
            "/html" => respond(&mut stream, "text/html", "", b"<!doctype html><p>private</p>"),
            "/plain-html" => respond(&mut stream, "text/plain", "", b"  <html><body>private"),
            "/plain-json" => respond(&mut stream, "text/plain", "", b")]}'\n{\"secret\": 1}"),
            "/plain-js" => respond(&mut stream, "text/plain", "", b"window.__plain = 1;"),
            "/padded-json" | "/invalid-script" | "/padded-script" => {
                let mut bytes = vec![b' '; 4096];
                let end: &[u8] = match path_of(&head).as_str() {
                    "/padded-json" => br#"{"value":100}"#,
                    "/invalid-script" => b"function broken() {",
                    _ => b"throw new Error('syntax only');",
                };
                bytes.extend_from_slice(end);
                respond(&mut stream, "text/plain", "", &bytes);
            }
            "/json-label" => respond(&mut stream, "application/json", "", b"\"use strict\"; window.ok = true;"),
            "/not-an-image" => respond(&mut stream, "image/png", "", b"plain data"),
            "/multiple-types" => respond(&mut stream, "text/css", "Content-Type: application/json\r\nX-Content-Type-Options: nosniff\r\n", b"var x;"),
            "/json-as-image" => respond(&mut stream, "image/png", "", br#"{"value":1}"#),
            "/redirect-js" => respond_with(&mut stream, "302 Found", "Location: /js\r\nAccess-Control-Allow-Origin: *\r\n", b"redirect body"),
            "/redirect-movie" => respond_with(&mut stream, "302 Found", "Location: /movie\r\n", b""),
            "/movie" | "/still" => {
                let first = header_of(&head, "Range").as_deref() == Some("bytes=0-");
                let (span, bytes): (&str, &[u8]) = if !first {
                    ("16-19", b"tail")
                } else if path_of(&head) == "/still" {
                    ("0-15", b"GIF89a0123456789")
                } else {
                    ("0-15", b"\0\0\0\x10ftypisom\0\0\0\0")
                };
                let headers = format!("Content-Type: application/octet-stream\r\nContent-Range: bytes {span}/20\r\n");
                respond_with(&mut stream, "206 Partial Content", &headers, bytes);
            }
            "/nosniff" => respond(&mut stream, "text/plain", "X-Content-Type-Options: nosniff\r\n", b"window.__plain = 1;"),
            "/js" => respond(&mut stream, "text/javascript", "", b"window.__ok = 1;"),
            "/own-js" => respond(&mut stream, "text/javascript", "Cross-Origin-Resource-Policy: same-origin\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: max-age=600\r\n", b"window.__ok = 1;"),
            "/site-js" => respond(&mut stream, "text/javascript", "Cross-Origin-Resource-Policy: same-site\r\n", b"window.__ok = 1;"),
            "/any-js" => respond(&mut stream, "text/javascript", "Cross-Origin-Resource-Policy: cross-origin\r\n", b"window.__ok = 1;"),
            "/own-hop" => respond_with(&mut stream, "302 Found", "Location: /js\r\nCross-Origin-Resource-Policy: same-origin\r\n", b""),
            "/to-own" => respond_with(&mut stream, "302 Found", "Location: /own-js\r\n", b""),
            "/own-font" => respond(&mut stream, "font/woff2", "Cross-Origin-Resource-Policy: same-origin\r\nAccess-Control-Allow-Origin: *\r\n", b"wOF2"),
            "/css" => respond(&mut stream, "text/css", "", b"body{background:#0000ff}"),
            "/png" => respond(&mut stream, "image/png", "", &png),
            "/404" => respond_with(&mut stream, "404 Not Found", "Content-Type: text/html\r\n", b"<html>gone"),
            "/slow-plain" | "/slow-png" | "/slow-css" => {
                let path = path_of(&head);
                let ct = if path.starts_with("/slow-png") {
                    "image/png"
                } else if path.starts_with("/slow-css") {
                    "text/css"
                } else {
                    "text/plain"
                };
                let bytes: &[u8] = if ct == "image/png" { &png[..20] } else { b"abcdefghijklmnopqrst" };
                let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: 20\r\nConnection: close\r\n\r\n").as_bytes());
                let _ = stream.write_all(&bytes[..3]);
                let _ = stream.flush();
                std::thread::sleep(Duration::from_millis(1000));
                let _ = stream.write_all(&bytes[3..]);
            }
            _ => respond(&mut stream, "text/plain", "", b"ok"),
        })
    }

    fn element_request(url: &str, dest: Destination, initiator: &str, mode: Option<RequestMode>) -> Request {
        let mut r = Request::get(u(url)).with_dest(dest);
        r.set_client(Initiator::of(&u(initiator)));
        r.mode = mode;
        if mode == Some(RequestMode::Cors) {
            // A wildcard `Access-Control-Allow-Origin` needs a request without credentials.
            r.credentials = CredentialsMode::Omit;
        }
        r
    }

    #[test]
    fn orb_blocks_cross_origin_no_cors_responses_before_anything_reaches_the_renderer() {
        let (pa, pb) = (orb_server(), orb_server());
        let (a, b) = (format!("http://127.0.0.1:{pa}/"), format!("http://127.0.0.1:{pb}"));
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let mut id = 0;
        // (path, destination, mode, expected: blocked?)
        let table: &[(&str, Destination, Option<RequestMode>, bool)] = &[
            ("/json", Destination::Image, None, true),
            ("/json", Destination::Script, None, true),
            ("/json", Destination::Empty, Some(RequestMode::NoCors), true),
            ("/html", Destination::Image, None, true),
            ("/html", Destination::Style, None, true),
            ("/plain-html", Destination::Script, None, true),
            ("/plain-json", Destination::Script, None, true),
            ("/plain-json", Destination::Empty, Some(RequestMode::NoCors), true),
            ("/padded-json", Destination::Script, None, true),
            ("/padded-json", Destination::Empty, Some(RequestMode::NoCors), true),
            ("/invalid-script", Destination::Script, None, true),
            ("/not-an-image", Destination::Image, None, true),
            ("/padded-script", Destination::Script, None, false),
            ("/json-label", Destination::Script, None, false),
            ("/multiple-types", Destination::Style, None, true),
            ("/json-as-image", Destination::Image, None, true),
            ("/nosniff", Destination::Script, None, true),
            ("/404", Destination::Image, None, true),
            ("/plain-js", Destination::Script, None, false),
            ("/js", Destination::Script, None, false),
            ("/css", Destination::Style, None, false),
            ("/png", Destination::Image, None, false),
            ("/png", Destination::Empty, Some(RequestMode::NoCors), false),
            // CORS requests are the CORS check's business, not ORB's.
            ("/json-cors", Destination::Empty, Some(RequestMode::Cors), false),
            ("/json", Destination::Empty, Some(RequestMode::Cors), true), // refused by CORS (no header), also an error
        ];
        for (path, dest, mode, blocked) in table {
            id += 1;
            raw.send(&ToBrowser::NetTab { id, tab: 1, epoch: 1, restrictions: Default::default() });
            let result = raw.fetch(id, element_request(&format!("{b}{path}"), *dest, &a, *mode));
            assert_eq!(result.is_err(), *blocked, "{path} for {dest:?} {mode:?}: {:?}", result.as_ref().map(|r| r.0.status));
            if *blocked && *mode != Some(RequestMode::Cors) {
                let e = result.unwrap_err().to_string();
                assert!(e.contains("ORB"), "{path}: {e}");
            }
            assert!(raw.next(Duration::from_millis(50)).is_none(), "{path}: nothing follows a blocked head (no body bytes)");
        }
        // Same origin, and navigations, are never blocked.
        id += 1;
        assert!(raw.fetch(id, element_request(&format!("{}json", a), Destination::Image, &a, None)).is_ok(), "same origin");
        id += 1;
        let mut nav = element_request(&format!("{b}/html"), Destination::Document, &a, None);
        nav.mode = Some(RequestMode::Navigate);
        let (_, body) = raw.fetch(id, nav).expect("a navigation to HTML");
        assert!(body.starts_with(b"<!doctype html>"));
        // The first block of the process was logged once.
        assert!(lock(&process.refused).contains("opaque response"));
    }

    #[test]
    fn a_resource_policy_is_checked_before_anything_reaches_the_renderer() {
        let (pa, pb) = (orb_server(), orb_server());
        let (a, b, elsewhere) = (format!("http://127.0.0.1:{pa}/"), format!("http://127.0.0.1:{pb}"), format!("http://localhost:{pb}"));
        let (cfg, _jar) = cfg_with_jar();
        let (_process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let (script, no_cors) = (Destination::Script, Some(RequestMode::NoCors));
        let table: Vec<(String, Destination, Option<RequestMode>, bool)> = vec![
            (format!("{a}own-js"), script, None, false),
            (format!("{b}/own-js"), script, None, true),
            // (The answer to a CORS request may lie in the cache.)
            (format!("{b}/own-js"), Destination::Empty, Some(RequestMode::Cors), false),
            (format!("{b}/own-js"), script, None, true),
            (format!("{b}/own-js"), Destination::Empty, no_cors, true),
            // A request may not talk its way out of the check.
            (format!("{b}/own-js"), Destination::Empty, None, true),
            (format!("{b}/own-js"), Destination::Style, None, true),
            (format!("{b}/own-hop"), script, None, true),
            (format!("{b}/to-own"), script, None, true),
            (format!("{b}/to-own"), Destination::Empty, no_cors, true),
            (format!("{b}/site-js"), script, None, false),
            (format!("{elsewhere}/site-js"), script, None, true),
            (format!("{elsewhere}/any-js"), script, None, false),
            (format!("{b}/own-font"), Destination::Font, None, false),
        ];
        for (id, (url, dest, mode, blocked)) in table.into_iter().enumerate() {
            let id = id as u64 + 1;
            raw.send(&ToBrowser::NetTab { id, tab: 1, epoch: 1, restrictions: Default::default() });
            let result = raw.fetch(id, element_request(&url, dest, &a, mode));
            assert_eq!(result.is_err(), blocked, "{url} for {dest:?} {mode:?}: {:?}", result.as_ref().map(|r| r.0.status));
            if let Err(e) = result {
                assert!(e.to_string().contains("Cross-Origin-Resource-Policy"), "{url}: {e}");
            }
        }
        let mut nav = element_request(&format!("{b}/own-js"), Destination::Document, &a, None);
        nav.mode = Some(RequestMode::Navigate);
        assert!(raw.fetch(99, nav).is_ok(), "a page may be visited");
    }

    #[test]
    fn orb_keeps_opaque_fetch_bytes_in_the_browser_even_for_cancellable_streams() {
        use rabbithole_engine::net::{RedirectMode, ResponseType};
        let a = format!("http://127.0.0.1:{}/", orb_server());
        let b = format!("http://127.0.0.1:{}", orb_server());
        let (cfg, _jar) = cfg_with_jar();
        let (_process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let url = format!("{b}/redirect-js");
        let opaque = element_request(&url, Destination::Empty, &a, Some(RequestMode::NoCors));
        let manual = element_request(&url, Destination::Empty, &a, Some(RequestMode::Cors)).with_redirect(RedirectMode::Manual);
        for (id, req, kind) in [(1, opaque, ResponseType::Opaque), (2, manual, ResponseType::OpaqueRedirect)] {
            raw.send(&ToBrowser::NetStart { id, req, cancellable: true, has_redirect_check: false });
            let Some(ToRenderer::NetHead { id: got, result: Ok(head) }) = raw.next(Duration::from_secs(10)) else {
                panic!("expected a filtered {kind:?} head");
            };
            assert_eq!(got, id);
            assert_eq!(head.kind, kind);
            assert_eq!(head.status, 0);
            assert!(head.headers.is_empty());
            assert_eq!(head.content_length, None);
            assert_eq!(head.url, u(&url));
            if kind == ResponseType::Opaque {
                assert!(head.url_list.is_empty());
            }
            // Assert message order, without a timing-based check for silence.
            assert!(matches!(raw.next(Duration::from_secs(10)), Some(ToRenderer::NetEnd { id: got, error: None }) if got == id));
        }
        let (head, bytes) = raw.fetch(3, element_request(&url, Destination::Script, &a, None)).unwrap();
        assert_eq!(head.url, u(&format!("{b}/js")));
        assert_eq!(bytes, b"window.__ok = 1;");
        let (head, bytes) = raw.fetch(4, element_request(&format!("{b}/json-cors"), Destination::Empty, &a, Some(RequestMode::Cors))).unwrap();
        assert_eq!(head.kind, ResponseType::Cors);
        assert_eq!(bytes, br#"{"shared": 1}"#);
    }

    #[test]
    fn orb_media_seeks_preserve_the_origin_destination_and_redirect_target() {
        let a = format!("http://127.0.0.1:{}/", orb_server());
        let other = format!("http://127.0.0.1:{}/", orb_server());
        let b = format!("http://127.0.0.1:{}", orb_server());
        let (cfg, _jar) = cfg_with_jar();
        let (_process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let fetch = |id, from: &str, path: &str, dest, start| {
            let req = element_request(&format!("{b}/{path}"), dest, from, None).with_header("Range", &format!("bytes={start}-"));
            raw.fetch(id, req)
        };
        let blocked = |r: Result<(NetHeadData, Vec<u8>), FetchError>| assert!(r.unwrap_err().to_string().contains("ORB"));
        let video = Destination::Video;
        blocked(fetch(1, &a, "redirect-movie", video, 16));
        let (head, first) = fetch(2, &a, "redirect-movie", video, 0).unwrap();
        assert_eq!(head.status, 206);
        assert_eq!(head.url, u(&format!("{b}/movie")));
        assert_eq!(first, b"\0\0\0\x10ftypisom\0\0\0\0");
        blocked(fetch(3, &other, "redirect-movie", video, 16));
        blocked(fetch(4, &a, "redirect-movie", Destination::Audio, 16));
        blocked(fetch(5, &a, "movie", video, 16));
        blocked(fetch(6, &a, "redirect-movie", video, 15));
        assert_eq!(fetch(7, &a, "redirect-movie", video, 16).unwrap().1, b"tail");
        // An initial media load must match audio/video even at byte zero.
        blocked(fetch(8, &a, "still", video, 0));
        blocked(fetch(9, &a, "still", video, 16));
    }

    #[test]
    fn orb_delays_only_the_responses_it_has_to_read() {
        let (pa, pb) = (orb_server(), orb_server());
        let (a, b) = (format!("http://127.0.0.1:{pa}/"), format!("http://127.0.0.1:{pb}"));
        let (cfg, _jar) = cfg_with_jar();
        let (_process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let head_after = |id: u64, req: Request| -> Duration {
            let start = Instant::now();
            raw.send(&ToBrowser::NetStart { id, req, cancellable: false, has_redirect_check: false });
            loop {
                match raw.next(Duration::from_secs(20)).expect("a head") {
                    ToRenderer::NetHead { id: got, .. } if got == id => break,
                    _ => {}
                }
            }
            let took = start.elapsed();
            // Drain: acknowledge until the end.
            while let Some(m) = raw.next(Duration::from_secs(5)) {
                match m {
                    ToRenderer::NetData { id: got, chunk } if got == id => raw.send(&ToBrowser::NetAck { id, bytes: chunk.len() as u32 }),
                    ToRenderer::NetEnd { id: got, .. } if got == id => break,
                    _ => {}
                }
            }
            took
        };
        // The body stalls after 3 of 20 bytes for a second: a head that waits for
        // the body shows it.
        let same = head_after(1, element_request(&format!("{a}slow-plain"), Destination::Script, &a, None));
        let css = head_after(2, element_request(&format!("{b}/slow-css"), Destination::Style, &a, None));
        let cors = head_after(3, element_request(&format!("{b}/slow-plain"), Destination::Empty, &a, Some(RequestMode::Cors)));
        let png = head_after(4, element_request(&format!("{b}/slow-png"), Destination::Image, &a, None));
        let sniffed = head_after(5, element_request(&format!("{b}/slow-plain"), Destination::Script, &a, None));
        eprintln!("ORB head latency with a stalled body: same-origin {same:?}, cross-origin css {css:?}, cors {cors:?}, cross-origin image (read ahead) {png:?}, cross-origin text/plain (read ahead) {sniffed:?}");
        for (name, took) in [("same-origin", same), ("cross-origin css (decided by its head)", css)] {
            assert!(took < Duration::from_millis(700), "{name} was not delayed: {took:?}");
        }
        // The CORS one fails (no header) but must not wait for the body.
        assert!(cors < Duration::from_millis(700), "cors: {cors:?}");
        for (name, took) in [("image", png), ("text/plain", sniffed)] {
            assert!(took >= Duration::from_millis(900), "the cross-origin {name} waited for the sniff window or the end: {took:?}");
        }
        // With a prompt server the read-ahead costs nothing visible.
        let mean = |n: u64, id0: u64, url: &str, init: &str| -> Duration {
            let start = Instant::now();
            for i in 0..n {
                head_after(id0 + i, element_request(url, Destination::Image, init, None));
            }
            start.elapsed() / n as u32
        };
        let same_fast = mean(20, 100, &format!("{a}png"), &a);
        let cross_fast = mean(20, 200, &format!("{b}/png"), &a);
        eprintln!("ORB, prompt server, head to end of body: same-origin {same_fast:?}, cross-origin image {cross_fast:?} per request");
    }

    /// What the process of `https://b.test` installs in its window when a
    /// document with an opaque origin in the process of `creator` sends it to
    /// a blank one.
    fn prepares_blank_of(creator: &str) -> bool {
        use crate::gui::browsing_context::BrowsingContexts;
        use rabbithole_engine::script::WindowOpenRequest;
        let (sink, _sent) = sink();
        let registry = BrowsingContexts::new(sink.clone());
        let source = registry.reserve_tab_in(1, 1, Some(creator));
        let host = source.context().host;
        let at = u("https://a.test/page");
        host.document_changed(source.id, at.clone(), "null".into(), Default::default());
        registry.presses(1).grant();
        let window = host.open(WindowOpenRequest {
            source: source.id, source_origin: "null".into(), source_url: at.clone(), source_base_url: at, url: None, name: "w".into(),
            noopener: false, noreferrer: false, activated: false, policy: Default::default(),
        }).unwrap();
        let binding = registry.popup_binding_in(window, 2, 1, Some("https://b.test")).unwrap();
        binding.context().host.document_changed(window, u("https://b.test/"), "https://b.test".into(), Default::default());
        let (tx, rx) = channel();
        registry.attach(window, 2, 1, tx, true);
        binding.ready();
        assert!(host.navigate(source.id, window, u("about:blank"), false));
        let Ok(Inbox::Ui(ToContent::ContextNavigate { ticket, .. })) = rx.try_recv() else { panic!("the navigation") };

        let mut cfg = config(ViewSize::new(320, 240, 1.0));
        let (process, _peer) = rig(&["https://b.test"], true, &cfg);
        cfg.window_context = Some(binding);
        let entry = tab_entry(&cfg, sink, Default::default());
        let call = |call| run_window_call(&process, &process.scope(), &entry, entry.binding.as_ref().unwrap(), entry.host.as_deref().unwrap(), call);
        assert!(matches!(call(RpcCall::Acknowledge { id: window, ticket }), RpcReply::Bool(true)));
        let RpcReply::Bool(prepared) = call(RpcCall::PrepareBlank { id: window, ticket }) else { panic!("no answer") };
        assert_eq!(registry.info(window).unwrap().origin, if prepared { "null" } else { "https://b.test" });
        prepared
    }

    #[test]
    fn a_process_prepares_only_blank_documents_made_by_its_site() {
        assert!(prepares_blank_of("https://b.test"));
        for creator in ["https://a.test", sites::INTERNAL, sites::OPAQUE, sites::FILE] {
            assert!(!prepares_blank_of(creator), "{creator}");
        }
    }

    #[test]
    fn a_real_renderer_gets_network_errors_for_blocked_responses_and_everything_else() {
        let pb = orb_server();
        let b = format!("http://127.0.0.1:{pb}");
        let page = format!(
            "<!doctype html><html><body>\
             <img src='{b}/json'><img src='{b}/html'><img src='{b}/png'>\
             <script src='{b}/json'></script><script src='{b}/js'></script>\
             <script>\
             fetch('{b}/json',{{mode:'no-cors'}}).then(r=>{{window.__f1='resolved:'+r.type}},e=>{{window.__f1='rejected:'+e.name}});\
             fetch('{b}/png',{{mode:'no-cors'}}).then(r=>{{window.__f2='resolved:'+r.type}},e=>{{window.__f2='rejected:'+e.name}});\
             fetch('/json').then(r=>r.text()).then(t=>{{window.__same=t}});\
             fetch('{b}/json-cors').then(r=>r.text()).then(t=>{{window.__cors=t}});\
             </script></body></html>"
        );
        let served = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = served.clone();
        let page_port = serve_conn(move |head, mut stream| {
            let path = path_of(&head);
            log.lock().unwrap().push(path.clone());
            if path == "/json" {
                respond(&mut stream, "application/json", "", b"{\"mine\": 1}");
            } else {
                respond(&mut stream, "text/html", "", page.as_bytes());
            }
        });
        let t = TestHost::new(ProcessModel::Site, 12);
        let (handle, rx) = t.spawn(1, 1, Some(KEY_127));
        navigate(&handle, &format!("http://127.0.0.1:{page_port}/"));
        eval_until(&handle, &rx, "window.__f1", "rejected:TypeError");
        eval_until(&handle, &rx, "window.__f2", "resolved:opaque");
        eval_until(&handle, &rx, "window.__same", "mine");
        eval_until(&handle, &rx, "window.__cors", "shared");
        eval_until(&handle, &rx, "window.__ok", "1");
        eval_until(&handle, &rx, "document.images[2].naturalWidth", "1");
        assert_eq!(eval(&handle, &rx, "document.images[0].naturalWidth"), "0", "the JSON image did not load");
        assert_eq!(eval(&handle, &rx, "document.images[1].naturalWidth"), "0", "the HTML image did not load");
        let process = lock(&t.host.procs).first().cloned().expect("a process");
        assert!(lock(&process.refused).contains("opaque response"), "the browser logged the first block");
    }

    /// A tab the process hosts, for tests that drive the browser side directly.
    fn rig_tab(process: &Process, tab: u64, epoch: u64, cfg: &ContentConfig, top: &str) -> (Arc<TabEntry>, Received) {
        let (sink, rx) = sink();
        let entry = Arc::new(TabEntry {
            embedded: None,
            sink,
            binding: None,
            host: None,
            loader: Mutex::new(cfg.loader.clone()),
            session_storage: Arc::new(Mutex::new(LocalStorage::session(Default::default()))),
            next_download_id: cfg.next_download_id.clone(),
            settings: Mutex::new(cfg.settings.clone()),
            busy: Arc::new(AtomicU64::new(0)),
            buffers: Mutex::new(Vec::new()),
            unders: Mutex::default(),
                        tiles: Default::default(),
            #[cfg(target_os = "macos")]
            tile_credits: Mutex::new(Vec::new()),
            videos: VideoStreams::default(),
            crashed: AtomicBool::new(false),
            nav: Mutex::default(),
            document: Mutex::default(),
            top: Mutex::new(None),
            blocked: Arc::new(AtomicU64::new(0)),
            blocked_base: AtomicU64::new(0),
            preconnects: Default::default(),
            last_state: Mutex::new(PageState::default()),
            policy: Mutex::default(),
        });
        entry.begin_navigation(&u(top));
        assert!(process.add_tab(tab, epoch, entry.clone()));
        (entry, rx)
    }

    #[test]
    fn permission_queries_are_bound_to_the_approved_origin_and_tab_epoch() {
        use rabbithole_engine::net::local_network::{AddressSpace, LocalNetwork, Permission, PermissionScope};
        struct Decisions;
        impl Permission for Decisions {
            fn decision(&self, _: &str, _: AddressSpace) -> Option<bool> { Some(true) }
            fn allows(&self, _: &str, _: AddressSpace, _: bool, _: &PermissionScope) -> bool {
                panic!("a state query must not ask the user")
            }
        }
        let (mut cfg, _) = cfg_with_jar();
        let authority = LocalNetwork::new(Arc::new(Decisions));
        let page = u("https://page.test/");
        authority.delivered(&page, Some("192.0.2.1".parse().unwrap()), true, false);
        cfg.loader.fetcher.local_network = Some(authority);
        let (process, end) = rig(&["https://page.test"], true, &cfg);
        let _owner = rig_tab(&process, 10, 7, &cfg, &page.to_string());
        let (net, rpc) = renderer::connect_for_tests(end);
        let tab = renderer::tab_fetcher_for_tests(&net, &rpc, 10, 7);
        let expired = renderer::tab_fetcher_for_tests(&net, &rpc, 10, 6);
        let owner = Initiator::of(&page);
        let foreign = Initiator::of(&u("https://page.test:9443/"));
        let mut frame = tab.clone();
        frame.restrict_local_network(NetworkRestrictions { deny_local: true, deny_loopback: false });
        assert_eq!(frame.network_permission(&owner, AddressSpace::Local), Some(false));
        assert_eq!(tab.network_permission(&owner, AddressSpace::Local), Some(true));
        assert_eq!(tab.network_permission(&owner, AddressSpace::Loopback), Some(false));
        assert_eq!(tab.network_permission(&foreign, AddressSpace::Local), Some(false));
        assert_eq!(expired.network_permission(&owner, AddressSpace::Local), Some(false));
    }

    #[test]
    fn a_shared_renderer_does_not_inherit_the_first_tabs_local_network_authority() {
        use rabbithole_engine::net::local_network::LocalNetwork;
        let (mut cfg, _) = cfg_with_jar();
        let page = u("https://page.test/");
        let other = u("https://page.test:9443/");
        let first = LocalNetwork::default();
        first.delivered(&page, Some("10.0.0.1".parse().unwrap()), false, false);
        cfg.loader.fetcher.local_network = Some(first);
        let (process, end) = rig(&["https://page.test"], true, &cfg);
        let _one = rig_tab(&process, 1, 7, &cfg, &page.to_string());
        let second = LocalNetwork::default();
        second.delivered(&other, Some("192.0.2.2".parse().unwrap()), true, true);
        cfg.loader.fetcher.local_network = Some(second);
        let _two = rig_tab(&process, 2, 8, &cfg, &other.to_string());

        let network = |tab, epoch| {
            lock(&process.net_tabs).insert(1, (tab, epoch, Default::default()));
            let owner = process.take_net_tab(1);
            process.fetcher_for(owner.as_deref(), false).local_network.unwrap()
        };
        assert!(network(1, 7).represents(&Initiator::of(&page)));
        assert!(!network(2, 8).represents(&Initiator::of(&page)));
        assert!(network(2, 8).represents(&Initiator::of(&other)));
        assert!(!network(1, 8).represents(&Initiator::of(&page)));
        assert!(!process.fetcher_for(None, true).local_network.unwrap().represents(&Initiator::of(&page)));
        end.shutdown();
    }

    /// The names that lead to this machine in the tests of this program: they
    /// can be set once only.
    pub(crate) fn test_hosts() {
        let _ = rabbithole_engine::net::transport::install_test_hosts(&["googlesyndication.com", "strict.test"]);
    }

    /// The password goes from the window to the server. What the renderer gets
    /// is the page; for another site's part of it nobody is asked.
    #[test]
    fn a_servers_question_goes_to_the_window_and_the_password_past_the_renderer() {
        use crate::gui::auth::SignIn;
        let asked: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
        let log = asked.clone();
        let port = serve_conn(move |head, mut stream| {
            let login = header_of(&head, "authorization");
            log.lock().unwrap().push((header_of(&head, "host").unwrap_or_default(), login.is_some()));
            if login.as_deref() == Some("Basic YW5uOmh1c2gtaHVzaA==") {
                respond(&mut stream, "text/plain", "Cache-Control: no-store\r\n", b"in");
            } else {
                let _ = stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"r\"\r\nContent-Length: 3\r\nConnection: close\r\n\r\nout");
            }
        });
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let page = format!("http://127.0.0.1:{port}/");
        let (_entry, rx) = rig_tab(&process, 1, 1, &cfg, &page);
        let raw = Raw::new(end);
        let get = |id: u64, url: String| {
            raw.send(&ToBrowser::NetTab { id, tab: 1, epoch: 1, restrictions: Default::default() });
            raw.send(&ToBrowser::NetStart { id, req: Request::get(u(&url)).from_client(Initiator::of(&u(&page))).with_dest(Destination::Empty).with_mode(RequestMode::NoCors, CredentialsMode::Include), cancellable: true, has_redirect_check: false });
        };
        let question = |rx: &Received| until(rx, 10, |m| matches!(m, FromContent::SignIn(_)));
        let answer = |id: u64| {
            let mut all = String::new();
            loop {
                let message = raw.next(Duration::from_secs(20)).expect("the browser answers");
                all.push_str(&format!("{message:?}"));
                match message {
                    ToRenderer::NetHead { id: got, result } if got == id => return (result.map(|h| h.status), all),
                    _ => {}
                }
            }
        };
        get(1, format!("{page}a"));
        let Some(FromContent::SignIn(SignIn::Ask { question: q, reply, .. })) = question(&rx) else { panic!("not asked") };
        assert_eq!((q.host.as_str(), q.navigation, q.by_user), (page.trim_end_matches('/'), false, false));
        reply.send(Credentials::new("ann", "hush-hush")).unwrap();
        let (status, all) = answer(1);
        assert_eq!(status.unwrap(), 200);
        assert!(!all.contains("hush") && !all.contains("YW5u"), "{all}");
        // Another host is another site: the answer is its refusal, unasked.
        get(2, format!("http://localhost:{port}/b"));
        // (Of a kind that no page may read, so not even that comes through.)
        let _ = answer(2);
        assert!(asked.lock().unwrap().iter().filter(|(host, _)| host.starts_with("localhost")).all(|(_, login)| !login));
        // The renderer gives the request up: the question goes too.
        process.net.lock().unwrap().fetcher.auth.clear();
        get(3, format!("{page}c"));
        let Some(FromContent::SignIn(SignIn::Ask { token, reply: _reply, .. })) = question(&rx) else { panic!("asked for the other site") };
        raw.send(&ToBrowser::NetCancel { id: 3 });
        assert!(matches!(question(&rx), Some(FromContent::SignIn(SignIn::Gone(t))) if t == token));
    }

    /// A renderer has no way to say it.
    #[test]
    fn a_question_is_no_message_between_processes() {
        use crate::gui::auth::SignIn;
        assert!(!super::super::codec::crosses_process(&FromContent::SignIn(SignIn::Gone(1))));
    }

    /// A renderer's own report of `msg` for tab 1.
    fn from_tab(raw: &Raw, msg: FromContent) {
        raw.send(&ToBrowser::FromTab { tab: 1, epoch: 1, msg });
    }

    fn committed(url: &str, client: Initiator) -> FromContent {
        let source = crate::profile::EntrySource { client, referrer: None };
        FromContent::Committed { load: 0, url: u(url), title: String::new(), push_history: true, source, opaque: false }
    }

    /// A tab without a document that may reach this device, on a server of it.
    fn worker_rig() -> (u16, Arc<Process>, Arc<TabEntry>, Raw, impl Fn(ToContent), Received) {
        use rabbithole_engine::net::local_network::LocalNetwork;
        let port = serve_conn(|head, mut stream| match path_of(&head).as_str() {
            "/go" => respond_with(&mut stream, "302 Found", "Location: /end\r\n", b""),
            "/sw.js" => respond(&mut stream, "text/javascript", "Cache-Control: no-store\r\n", b"1"),
            _ => respond(&mut stream, "text/html", "Cache-Control: no-store\r\n", b"<p>page"),
        });
        let (mut cfg, _jar) = cfg_with_jar();
        cfg.loader.fetcher.local_network = Some(LocalNetwork::default());
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let (entry, rx) = rig_tab(&process, 1, 1, &cfg, &format!("http://127.0.0.1:{port}/"));
        let raw = Raw::new(end);
        let (order, chan, sent) = (entry.clone(), raw.chan.clone(), std::cell::Cell::new(0));
        let send = move |msg: ToContent| {
            lock(&order.document).sent(&msg);
            sent.set(sent.get() + 1);
            let seen = FromContent::LoadSeen(sent.get());
            chan.send(KIND_TO_BROWSER, &to_bytes(&ToBrowser::FromTab { tab: 1, epoch: 1, msg: seen }), &[]).unwrap();
        };
        (port, process, entry, raw, send, rx)
    }

    /// What a service worker does with `fetch(event.request)`.
    fn passed_on(raw: &Raw, id: u64, url: &str) -> Result<u16, String> {
        let mut req = Request::get(u(url)).from_client(Initiator::Browser).with_dest(Destination::Document)
            .with_mode(RequestMode::Navigate, CredentialsMode::Include);
        req.redirect = rabbithole_engine::net::RedirectMode::Manual;
        raw.send(&ToBrowser::NetTab { id, tab: 1, epoch: 1, restrictions: Default::default() });
        raw.fetch(id, req).map(|(head, _)| head.status).map_err(|e| e.to_string())
    }

    const REFUSED_LOCAL: &str = "Local network access denied";

    #[test]
    fn a_worker_passes_on_the_load_of_the_tab_once_and_no_other() {
        let (port, _process, entry, raw, send, _rx) = worker_rig();
        let at = |path: &str| format!("http://127.0.0.1:{port}{path}");
        let typed = |path: &str| ToContent::Navigate { request: Request::get(u(&at(path))).from_client(Initiator::Browser), push_history: true };
        let id = std::cell::Cell::new(0);
        let ask = |url: &str| { id.set(id.get() + 1); passed_on(&raw, id.get(), url) };
        let refused = |url: &str, why: &str| {
            let error = ask(url).expect_err(why);
            assert!(error.contains(REFUSED_LOCAL), "{why}: {error}");
        };
        refused(&at("/page"), "nothing is pending");
        send(typed("/page"));
        refused(&at("/other"), "another address");
        let other = serve_conn(|_, mut stream| respond(&mut stream, "text/html", "", b"other"));
        refused(&format!("http://127.0.0.1:{other}/page"), "another origin of the site");
        assert_eq!(ask(&at("/page")), Ok(200));
        refused(&at("/page"), "a second time");
        // A redirect is one more request, to that address alone.
        send(typed("/go"));
        refused(&at("/end"), "before the redirect");
        assert_eq!(ask(&at("/go")), Ok(302));
        refused(&at("/go"), "back to the first");
        assert_eq!(ask(&at("/end#x")), Ok(200));
        refused(&at("/end"), "the end twice");
        // Replaced, stopped, read by the tab as its own load, or over.
        send(typed("/page"));
        send(ToContent::Stop);
        refused(&at("/page"), "stopped");
        send(typed("/page"));
        lock(&entry.document).sent(&typed("/next"));
        refused(&at("/page"), "another order is on its way");
    }

    #[test]
    fn a_committed_load_leaves_nothing_for_a_worker_to_pass_on() {
        let (port, _process, _entry, raw, send, rx) = worker_rig();
        let page = format!("http://127.0.0.1:{port}/page");
        send(ToContent::Navigate { request: Request::get(u(&page)).from_client(Initiator::Browser), push_history: true });
        let FromContent::Committed { url, title, push_history, source, opaque, .. } = committed(&page, Initiator::Browser) else { unreachable!() };
        from_tab(&raw, FromContent::Committed { load: 1, url, title, push_history, source, opaque });
        assert!(until(&rx, 10, |m| matches!(m, FromContent::Committed { .. })).is_some());
        // No script of a worker is known: the document is public, and an
        // address without encryption has nothing to ask with.
        assert!(passed_on(&raw, 1, &page).unwrap_err().contains(REFUSED_LOCAL));
    }

    #[test]
    fn a_redirect_from_a_public_address_takes_the_users_word_from_the_worker() {
        use rabbithole_engine::net::local_network::{AddressSpace, LocalNetwork};
        let (port, process, entry, _raw, _send, _rx) = worker_rig();
        let at = |path: &str| format!("http://127.0.0.1:{port}{path}");
        let scope = process.scope();
        let mut fetcher = Fetcher::isolated();
        fetcher.local_network = Some(LocalNetwork::default());
        let passed = |url: &str| {
            let mut req = Request::get(u(url)).with_dest(Destination::Document).with_mode(RequestMode::Navigate, CredentialsMode::Include);
            req.redirect = rabbithole_engine::net::RedirectMode::Manual;
            req
        };
        let to = |path: &str| [("location".to_string(), path.to_string())];
        for (spaces, reaches) in [
            (&[Some(AddressSpace::Loopback)][..], true), (&[Some(AddressSpace::Public)], false), (&[None], false),
            (&[Some(AddressSpace::Public), Some(AddressSpace::Local)], false),
        ] {
            let mut document = lock(&entry.document);
            let order = ToContent::Navigate { request: Request::get(u(&at("/a0"))).from_client(Initiator::Browser), push_history: true };
            document.sent(&order);
            let load = document.loads.sent();
            assert!(document.accept_load(&FromContent::LoadSeen(load)));
            for (n, space) in spaces.iter().enumerate() {
                let (_, serial) = document.worker_request(&passed(&at(&format!("/a{n}"))), &scope).expect("the load");
                document.worker_answered(serial + 1, 302, &to("/late"), Some(AddressSpace::Loopback), &scope);
                document.worker_answered(serial, 302, &to(&format!("/a{}", n + 1)), *space, &scope);
            }
            assert!(document.worker_request(&passed(&at("/late")), &scope).is_none());
            let (request, _) = document.worker_request(&passed(&at(&format!("/a{}", spaces.len()))), &scope).expect("redirected");
            assert_eq!(fetcher.request(&request).is_ok(), reaches, "{spaces:?}");
            // The same when it leaves the site: the browser goes on by itself.
            let next = u(&format!("http://localhost:{port}/away"));
            let (_, away) = document.redirected(&next, rabbithole_engine::net::ReferrerPolicy::default(), AddressSpace::Loopback, &scope).expect("away");
            assert_eq!(fetcher.request(&away).is_ok(), reaches, "{spaces:?}");
            let (_, away) = document.redirected(&next, rabbithole_engine::net::ReferrerPolicy::default(), AddressSpace::Public, &scope).expect("away");
            assert!(fetcher.request(&away).is_err(), "made by a public worker");
        }
    }

    #[test]
    fn a_document_a_worker_made_is_as_local_as_the_workers_script() {
        let (port, _process, entry, raw, send, rx) = worker_rig();
        let at = |path: &str| format!("http://127.0.0.1:{port}{path}");
        let network = lock(&entry.loader).fetcher.local_network.clone().unwrap();
        let page = Initiator::of(&u(&at("/page")));
        let id = std::cell::Cell::new(0);
        let fetch = |path: &str, script: bool| {
            id.set(id.get() + 1);
            let mut req = Request::get(u(&at(path))).from_client(page.clone()).with_dest(if script { Destination::Script } else { Destination::Empty });
            if script { req = req.with_header("Service-Worker", "script"); }
            raw.send(&ToBrowser::NetTab { id: id.get(), tab: 1, epoch: 1, restrictions: Default::default() });
            raw.fetch(id.get(), req).is_ok()
        };
        let load = std::cell::Cell::new(0);
        let shows = |path: &str| {
            load.set(load.get() + 1);
            send(ToContent::Navigate { request: Request::get(u(&at(path))).from_client(Initiator::Browser), push_history: true });
            let FromContent::Committed { url, title, push_history, source, opaque, .. } = committed(&at(path), Initiator::Browser) else { unreachable!() };
            from_tab(&raw, FromContent::Committed { load: load.get(), url, title, push_history, source, opaque });
            assert!(until(&rx, 10, |m| matches!(m, FromContent::Committed { .. })).is_some());
        };
        shows("/page");
        assert!(!fetch("/data", false), "no worker is known");
        network.delivered(&u(&at("/page")), Some("127.0.0.1".parse().unwrap()), false, false);
        assert!(fetch("/sw.js", true));
        shows("/page");
        assert!(fetch("/data", false), "its worker is of this device");
        shows("/again");
        assert!(fetch("/data", false));
        // The answer the worker was given for the load is of this device too.
        load.set(load.get() + 1);
        send(ToContent::Navigate { request: Request::get(u(&at("/passed"))).from_client(Initiator::Browser), push_history: true });
        assert_eq!(passed_on(&raw, 1000, &at("/passed")), Ok(200));
        let FromContent::Committed { url, title, push_history, source, opaque, .. } = committed(&at("/passed"), Initiator::Browser) else { unreachable!() };
        from_tab(&raw, FromContent::Committed { load: load.get(), url, title, push_history, source, opaque });
        assert!(until(&rx, 10, |m| matches!(m, FromContent::Committed { .. })).is_some());
        assert!(fetch("/data", false));
    }

    #[test]
    fn a_late_reply_cannot_spend_the_next_request() {
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let (entry, rx) = rig_tab(&process, 1, 1, &cfg, "http://127.0.0.1:1/");
        let raw = Raw::new(end);
        let url = u("http://127.0.0.1:1/page");
        for client in [Initiator::default(), Initiator::Browser] {
            let request = Request::get(url.clone()).from_client(client);
            lock(&entry.document).sent(&ToContent::Navigate { request, push_history: true });
        }
        let commit = |load| FromContent::Committed {
            load, url: url.clone(), title: String::new(), push_history: true, source: Default::default(), opaque: false,
        };
        // Same address each time. The old commit and the report of a
        // download must both leave the new request and its source alone.
        for n in [2, 1] { from_tab(&raw, FromContent::LoadSeen(n)); }
        from_tab(&raw, commit(1));
        for n in [2, 3] { from_tab(&raw, FromContent::LoadSeen(n)); }
        for load in [1, 3] {
            from_tab(&raw, FromContent::NoDocument { load });
            from_tab(&raw, commit(load));
            from_tab(&raw, FromContent::Loading { load, phase: None });
        }
        from_tab(&raw, commit(2));
        let next = || until(&rx, 10, FromContent::reports_load).expect("a load report");
        assert!(matches!(next(), FromContent::LoadSeen(1)));
        let FromContent::Committed { load: 1, source, .. } = next() else { panic!("no earlier document") };
        assert_eq!(source.client, Initiator::default());
        assert!(matches!(next(), FromContent::LoadSeen(2)));
        let FromContent::Committed { load: 2, source, .. } = next() else { panic!("wrong load") };
        assert_eq!(source.client, Initiator::Browser);
    }

    #[test]
    fn what_a_renderer_asks_of_its_document_is_rebuilt() {
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let (_entry, rx) = rig_tab(&process, 1, 1, &cfg, "http://127.0.0.1:1/");
        let raw = Raw::new(end);
        let next = || until(&rx, 10, |m| matches!(m, FromContent::Navigate { .. } | FromContent::OpenTab(_))).expect("a request");
        from_tab(&raw, committed("http://127.0.0.1:1/page", Initiator::default()));
        let mut forged = Request::new("PUT", u("http://localhost:1/target")).with_header("x-forged", "1");
        forged.set_client(Initiator::Browser);
        forged.referer = Some(u("http://localhost:1/private"));
        forged.user_activation = true;
        from_tab(&raw, FromContent::Navigate { request: forged, push_history: true });
        let FromContent::Navigate { request, .. } = next() else { panic!("not a navigation") };
        assert_eq!((request.method.as_str(), request.headers.len(), request.user_activation), ("GET", 0, false));
        assert_eq!(*request.client(), Initiator::of(&u("http://127.0.0.1:1/")));
        assert_eq!(request.referer, Some(u("http://127.0.0.1:1/page")));
        // A new tab: no body unless a form sent it.
        let json = rabbithole_engine::net::Body { content_type: "application/json".into(), data: b"{}".to_vec() };
        let mut forged = Request::post(u("http://127.0.0.1:1/api"), json);
        forged.set_client(Initiator::of(&u("http://localhost:1/")));
        from_tab(&raw, FromContent::OpenTab(forged));
        let FromContent::OpenTab(request) = next() else { panic!("not a tab") };
        assert_eq!((request.method.as_str(), request.body.is_none()), ("GET", true));
        assert_eq!(*request.client(), Initiator::of(&u("http://127.0.0.1:1/")));
    }

    /// What a service worker's redirect becomes, once for each load the
    /// browser sent; a second report, or one after Stop, is nothing.
    #[test]
    fn a_renderer_reports_one_redirect_of_the_load_it_was_sent() {
        use rabbithole_engine::net::ReferrerPolicy;
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let (entry, rx) = rig_tab(&process, 1, 1, &cfg, "http://127.0.0.1:1/");
        let raw = Raw::new(end);
        let sent = std::cell::Cell::new(0);
        let send = |msg: ToContent| {
            lock(&entry.document).sent(&msg);
            nav::note_sent(&entry, &msg);
            sent.set(sent.get() + 1);
            from_tab(&raw, FromContent::LoadSeen(sent.get()));
        };
        let load = |push_history| ToContent::Navigate { request: Request::get(u("http://127.0.0.1:1/auth")).from_client(Initiator::Browser), push_history };
        // The addresses `times` reports open.
        let reports = |to: &str, times: usize| {
            for _ in 0..times {
                from_tab(&raw, FromContent::Redirected { load: sent.get(), url: u(to), referrer_policy: ReferrerPolicy::default() });
            }
            from_tab(&raw, FromContent::Dialog("still there".into()));
            std::iter::from_fn(|| until(&rx, 10, |m| matches!(m, FromContent::Navigate { .. } | FromContent::Dialog(_))))
                .take_while(|m| !matches!(m, FromContent::Dialog(_)))
                .map(|m| match m {
                    FromContent::Navigate { request, push_history } => (request.url.to_string(), push_history, request.navigation_redirect.is_some()),
                    _ => unreachable!(),
                }).collect::<Vec<_>>()
        };
        let there = "http://localhost:1/back";
        assert!(reports(there, 1).is_empty(), "nothing was sent");
        for push in [true, false] {
            send(load(push));
            from_tab(&raw, FromContent::Redirected {
                load: sent.get() - 1, url: u("http://localhost:1/old"), referrer_policy: ReferrerPolicy::default(),
            });
            assert_eq!(reports(there, 3), [(there.to_string(), push, true)]);
        }
        send(load(true));
        assert!(reports("http://127.0.0.1:1/other", 1).is_empty(), "its own site");
        assert_eq!(reports("someapp://back", 2), [("someapp://back".to_string(), true, true)], "another program");
        send(load(true));
        send(ToContent::Stop);
        assert!(reports(there, 1).is_empty(), "stopped");
    }

    /// A frame that goes to another program needs a press of its own, however
    /// it goes; without one the browser says so.
    #[test]
    fn a_frame_goes_to_another_program_only_for_its_own_press() {
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let (sink, rx) = sink();
        let params = crate::gui::ipc::embedding::Embedding {
            name: String::new(), partition: 1, ancestors: vec!["https://parent.test".into()],
            origin_sandboxed: false, sandbox_flags: 0,
            scripts_disabled: false, margins: Default::default(), forms_disabled: false, popups_disabled: false, frame_policy: Vec::new(), delegation: Default::default(),
        };
        let entry = add_entry(&process, 1, 1, sink, Some(frame_gate::EmbeddedTab::new(params)));
        let raw = Raw::new(end);
        lock(&entry.document).committed_embedded(&u("http://127.0.0.1:1/frame"), false);
        let mut forged = Request::get(u("someapp://x"));
        forged.set_client(Initiator::of(&u("https://parent.test/")));
        let mut ask = || {
            from_tab(&raw, FromContent::Navigate { request: forged.clone(), push_history: true });
            until(&rx, 10, |m| matches!(m, FromContent::Navigate { .. } | FromContent::OpenTab(_) | FromContent::PopupBlocked(_))).expect("an answer")
        };
        assert!(matches!(ask(), FromContent::PopupBlocked(Some(_))));
        lock(&entry.document).sent(&ToContent::PointerDown { x: 1.0, y: 1.0, button: 0, mods: Default::default(), click_count: 1 });
        let FromContent::OpenTab(request) = ask() else { panic!("the press is the frame's") };
        assert_eq!(*request.client(), Initiator::of(&u("http://127.0.0.1:1/frame")));
    }

    #[test]
    fn only_a_press_opens_a_tab_from_a_frames_process() {
        use crate::gui::content::{KeyInput, TouchPhase};
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let (sink, rx) = sink();
        let params = crate::gui::ipc::embedding::Embedding {
            name: String::new(), partition: 1, ancestors: vec!["https://parent.test".into()],
            origin_sandboxed: false, sandbox_flags: 0,
            scripts_disabled: false, margins: Default::default(), forms_disabled: false, popups_disabled: false, frame_policy: Vec::new(), delegation: Default::default(),
        };
        let entry = add_entry(&process, 1, 1, sink, Some(frame_gate::EmbeddedTab::new(params)));
        let raw = Raw::new(end);
        lock(&entry.document).committed_embedded(&u("http://127.0.0.1:1/frame"), false);
        let touch = |phase| ToContent::Touch { seq: 1, phase, id: 1, x: 1.0, y: 1.0, mods: Default::default(), cancelable: true };
        let down = |button| ToContent::PointerDown { x: 1.0, y: 1.0, button, mods: Default::default(), click_count: 1 };
        let up = |button| ToContent::PointerUp { x: 1.0, y: 1.0, button, mods: Default::default(), inside: true };
        let key = |key: &str| ToContent::Key(KeyInput { key: key.into(), code: key.into(), text: None, mods: Default::default(), repeat: false, pressed: true, clipboard: None });
        // The tabs that `messages` to the frame let it open, asked twice.
        let opens = |messages: Vec<ToContent>| {
            for message in &messages {
                lock(&entry.document).sent(message);
            }
            for _ in 0..2 {
                from_tab(&raw, FromContent::OpenTab(Request::get(u("http://127.0.0.1:1/next"))));
            }
            from_tab(&raw, FromContent::Dialog("seen".into()));
            std::iter::from_fn(|| until(&rx, 10, |m| matches!(m, FromContent::OpenTab(_) | FromContent::Dialog(_))))
                .take_while(|m| !matches!(m, FromContent::Dialog(_))).count()
        };
        let scroll = vec![touch(TouchPhase::Start), touch(TouchPhase::Move), touch(TouchPhase::End)];
        assert_eq!(opens(scroll), 0, "a scroll");
        assert_eq!(opens(vec![touch(TouchPhase::Start), touch(TouchPhase::Cancel)]), 0, "a cancelled touch");
        assert_eq!(opens(vec![down(2), up(2)]), 0, "the right button");
        for bare in ["Escape", "Control", "Shift", "Alt", "AltGraph", "Meta", "Super", "Hyper", "CapsLock", "NumLock", "ScrollLock", "Fn", "FnLock", "Symbol", "SymbolLock"] {
            assert_eq!(opens(vec![key(bare)]), 0, "{bare}");
        }
        assert_eq!(opens(vec![key("Control"), down(0), up(0)]), 1, "Ctrl and a press");
        assert_eq!(opens(vec![touch(TouchPhase::Start), touch(TouchPhase::End), down(0), up(0)]), 1, "a tap");
        assert_eq!(opens(vec![down(1), up(1)]), 1, "the middle button");
        assert_eq!(opens(vec![key("Enter")]), 1, "Enter");
    }

    /// A frame's process opens a tab only for input just sent to it, one
    /// each, as the frame's own document.
    #[test]
    fn what_a_frames_process_claims_of_a_new_tab_is_not_taken() {
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let (sink, rx) = sink();
        let params = crate::gui::ipc::embedding::Embedding {
            name: String::new(), partition: 1, ancestors: vec!["https://parent.test".into()],
            origin_sandboxed: false, sandbox_flags: 0,
            scripts_disabled: false, margins: Default::default(), forms_disabled: false, popups_disabled: false, frame_policy: Vec::new(), delegation: Default::default(),
        };
        let entry = add_entry(&process, 1, 1, sink, Some(frame_gate::EmbeddedTab::new(params)));
        let raw = Raw::new(end);
        lock(&entry.document).committed_embedded(&u("http://127.0.0.1:1/frame"), false);
        let forged = || {
            let mut request = Request::get(u("http://127.0.0.1:1/next"));
            request.set_client(Initiator::Browser);
            request.referer = Some(u("https://parent.test/private"));
            request.user_activation = true;
            FromContent::OpenTab(request)
        };
        let press = || lock(&entry.document).sent(&ToContent::PointerDown { x: 1.0, y: 1.0, button: 0, mods: Default::default(), click_count: 1 });
        let marker = || from_tab(&raw, FromContent::Dialog("seen".into()));
        let tabs = || std::iter::from_fn(|| until(&rx, 10, |m| matches!(m, FromContent::OpenTab(_) | FromContent::Dialog(_))))
            .take_while(|m| !matches!(m, FromContent::Dialog(_))).collect::<Vec<_>>();
        // Without input, nothing.
        from_tab(&raw, forged());
        marker();
        assert_eq!(tabs().len(), 0);
        press();
        from_tab(&raw, forged());
        from_tab(&raw, forged());
        marker();
        let got = tabs();
        assert_eq!(got.len(), 1);
        let FromContent::OpenTab(request) = &got[0] else { panic!("not a tab") };
        assert_eq!(*request.client(), Initiator::of(&u("http://127.0.0.1:1/")));
        assert_eq!(request.referer, Some(u("http://127.0.0.1:1/frame")));
        // So the browser refuses these whatever the frame says of itself.
        for url in ["file:///etc/passwd", "rabbithole://settings"] {
            assert!(!crate::gui::client_may_open(request.client(), &u(url)), "{url}");
        }
    }

    #[test]
    fn a_renderer_cannot_name_an_address_or_a_source_it_was_not_given() {
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let (_entry, rx) = rig_tab(&process, 1, 1, &cfg, "http://127.0.0.1:1/");
        let raw = Raw::new(end);
        for url in ["https://bank.test/", "about:home", "file:///etc/passwd", "rabbithole://settings"] {
            from_tab(&raw, committed(url, Initiator::Browser));
        }
        from_tab(&raw, committed("http://127.0.0.1:1/page", Initiator::Browser));
        let seen = until(&rx, 10, |m| matches!(m, FromContent::Committed { .. }));
        let Some(FromContent::Committed { url, source, .. }) = seen else { panic!("no commit") };
        assert_eq!(url, u("http://127.0.0.1:1/page"), "the first address that was its own");
        assert_eq!(source.client, Initiator::default(), "nobody asked the browser for it");
        from_tab(&raw, FromContent::UrlChanged { url: u("http://localhost:1/x"), push_history: true });
        from_tab(&raw, FromContent::HistoryTraversed { delta: -1, url: u("https://bank.test/") });
        from_tab(&raw, FromContent::UrlChanged { url: u("http://127.0.0.1:1/y"), push_history: true });
        let seen = until(&rx, 10, |m| matches!(m, FromContent::UrlChanged { .. } | FromContent::HistoryTraversed { .. }));
        let Some(FromContent::UrlChanged { url, .. }) = seen else { panic!("no same-document move") };
        assert_eq!(url, u("http://127.0.0.1:1/y"));
    }

    #[test]
    fn a_download_asked_by_a_renderer_is_not_the_users() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let port = serve_conn(move |head, mut stream| {
            lock(&log).push(head);
            respond(&mut stream, "application/octet-stream", "", b"file");
        });
        let own = format!("http://127.0.0.1:{port}/");
        let (mut cfg, jar) = cfg_with_jar();
        let dir = std::env::temp_dir().join(format!("rh-ipc-download-{}", std::process::id()));
        cfg.settings.download_dir = dir.clone();
        jar.lock().unwrap().store_from_headers(&u(&own), &["s=1; SameSite=Strict; Path=/".into(), "l=1; SameSite=Lax; Path=/".into()]);
        // A process with no web site of its own.
        let (process, end) = rig(&[], true, &cfg);
        let (_entry, _rx) = rig_tab(&process, 1, 1, &cfg, &own);
        let raw = Raw::new(end);
        let request = Request::get(u(&own)).from_client(Initiator::Browser);
        raw.send(&ToBrowser::Download { tab: 1, epoch: 1, request });
        let deadline = Instant::now() + Duration::from_secs(10);
        while lock(&seen).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let head = lock(&seen).first().cloned().expect("requested").to_ascii_lowercase();
        assert!(!head.contains("s=1") && !head.contains("sec-fetch-site: none"), "{head}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_refused_request_does_not_vouch_for_its_address() {
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let (_entry, rx) = rig_tab(&process, 1, 1, &cfg, "http://127.0.0.1:1/");
        let raw = Raw::new(end);
        let request = Request::get(u("about:history")).with_dest(Destination::Document);
        raw.send(&ToBrowser::NetStartNav { id: 1, tab: 1, epoch: 1, req: request, cancellable: false, has_redirect_check: false });
        assert!(raw.next(Duration::from_secs(10)).is_some(), "refused");
        from_tab(&raw, committed("about:history", Initiator::Browser));
        from_tab(&raw, committed("http://127.0.0.1:1/page", Initiator::Browser));
        let seen = until(&rx, 10, |m| matches!(m, FromContent::Committed { .. }));
        let Some(FromContent::Committed { url, .. }) = seen else { panic!("no commit") };
        assert_eq!(url, u("http://127.0.0.1:1/page"), "the refused address was not shown");
    }

    #[test]
    fn a_plain_request_claiming_the_browser_gets_no_strict_cookies() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let port = serve_conn(move |head, mut stream| {
            lock(&log).push(head);
            respond(&mut stream, "text/html", "", b"<p>page</p>");
        });
        let own = format!("http://127.0.0.1:{port}/");
        let (cfg, jar) = cfg_with_jar();
        jar.lock().unwrap().store_from_headers(&u(&own), &["s=1; SameSite=Strict; Path=/".into(), "l=1; SameSite=Lax; Path=/".into()]);
        let (_process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let request = Request::get(u(&own)).with_dest(Destination::Document).from_client(Initiator::Browser);
        let _ = raw.fetch(1, request);
        let head = lock(&seen).first().cloned().expect("requested").to_ascii_lowercase();
        assert!(!head.contains("s=1") && !head.contains("sec-fetch-site: none"), "{head}");
    }

    #[test]
    fn a_navigation_the_browser_did_not_issue_never_looks_typed() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let port = serve_conn(move |head, mut stream| {
            lock(&log).push(head);
            respond(&mut stream, "text/html", "", b"<p>page</p>");
        });
        let own = format!("http://127.0.0.1:{port}/");
        let (cfg, jar) = cfg_with_jar();
        jar.lock().unwrap().store_from_headers(&u(&own), &["s=1; SameSite=Strict; Path=/".into(), "l=1; SameSite=Lax; Path=/".into()]);
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let (_entry, _rx) = rig_tab(&process, 1, 1, &cfg, &own);
        let raw = Raw::new(end);
        let mut forged = Request::get(u(&own)).with_dest(Destination::Document);
        forged.set_client(Initiator::Browser);
        raw.send(&ToBrowser::NetStartNav { id: 1, tab: 1, epoch: 1, req: forged, cancellable: false, has_redirect_check: false });
        let deadline = Instant::now() + Duration::from_secs(10);
        while lock(&seen).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let head = lock(&seen).first().cloned().expect("requested").to_ascii_lowercase();
        assert!(head.contains("l=1") && !head.contains("s=1"), "{head}");
        assert!(head.contains("sec-fetch-site: cross-site"), "{head}");
    }

    #[test]
    fn the_tracker_exception_and_the_blocked_counter_follow_the_browsers_tab() {
        // The "tracker" host resolves to the local server (a test domain), so
        // an exempt request really reaches it.
        test_hosts();
        rabbithole_engine::net::blocker::wait_until_ready();
        let port = serve_conn(|_head, mut stream| respond(&mut stream, "text/javascript", "", b"window.__ad = 1;"));
        let page = format!("http://127.0.0.1:{port}/");
        let tracker = format!("http://pagead2.googlesyndication.com:{port}/pagead/js/adsbygoogle.js");
        let (mut cfg, _jar) = cfg_with_jar();
        cfg.settings.block_trackers = true;
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let (entry, states) = rig_tab(&process, 1, 1, &cfg, &page);
        let (net, rpc) = renderer::connect_for_tests(end);
        let tab_fetcher = renderer::tab_fetcher_for_tests(&net, &rpc, 1, 1);
        let anonymous = renderer::browser_fetcher_for_tests(&net, &rpc);
        let script = |initiator: &str| element_request(&tracker, Destination::Script, initiator, None);
        let blocked = |r: Result<_, FetchError>| matches!(r, Err(FetchError::Blocked(_)));

        // Blocked, counted for the tab and reported to the UI.
        assert!(blocked(tab_fetcher.request(&script(&page)).map(|_| ())), "the tracker is blocked");
        assert_eq!(entry.blocked_here(), 1);
        let state = until(&states, 10, |m| matches!(m, FromContent::State(s) if s.blocked == 1));
        assert!(state.is_some(), "the UI was told the count");
        assert!(blocked(tab_fetcher.request(&script(&page)).map(|_| ())));
        assert_eq!(entry.blocked_here(), 2);

        // The exception for the tab's top-level site lets it through, uncounted.
        lock(&entry.settings).adblock_allowed.insert(rabbithole_engine::net::site_of("127.0.0.1"));
        let ok = tab_fetcher.request(&script(&page)).expect("an exempt site's tracker request runs");
        assert_eq!(ok.body, b"window.__ad = 1;");
        assert_eq!(entry.blocked_here(), 2);

        // A request that names no tab the process has gets no exception.
        assert!(blocked(anonymous.request(&script(&page)).map(|_| ())), "no tab, no exception");
        // And the initiator the renderer claims never grants one: with the
        // exception set for another site only, a claim of that site is ignored.
        {
            let mut s = lock(&entry.settings);
            s.adblock_allowed.clear();
            s.adblock_allowed.insert("example.test".into());
        }
        assert!(blocked(tab_fetcher.request(&script("http://example.test/")).map(|_| ())), "a claimed initiator does not decide");

        // A new top-level navigation starts the count again; the UI sees it.
        entry.begin_navigation(&u("http://127.0.0.1:1/other"));
        assert_eq!(entry.blocked_here(), 0);
        assert!(blocked(tab_fetcher.request(&script(&page)).map(|_| ())));
        assert_eq!(entry.blocked_here(), 1);
        // Global off: nothing is blocked.
        lock(&entry.settings).block_trackers = false;
        assert!(tab_fetcher.request(&script(&page)).is_ok());
        assert_eq!(entry.blocked_here(), 1);
    }

    #[test]
    fn an_embedded_renderer_cannot_claim_fullscreen_it_was_not_given() {
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let (sink, states) = sink();
        let params = crate::gui::ipc::embedding::Embedding {
            name: String::new(), partition: 1, ancestors: vec!["https://parent.test".into()],
            origin_sandboxed: false, sandbox_flags: 0,
            scripts_disabled: false, margins: Default::default(), forms_disabled: false, popups_disabled: false, frame_policy: Vec::new(), delegation: Default::default(),
        };
        add_entry(&process, 1, 1, sink, Some(frame_gate::EmbeddedTab::new(params)));
        let raw = Raw::new(end);
        let claimed = PageState { editing: true, fullscreen: true, orientation: crate::gui::content::OrientationLock::Landscape, ..PageState::default() };
        raw.send(&ToBrowser::FromTab { tab: 1, epoch: 1, msg: FromContent::State(claimed) });
        let Some(FromContent::State(s)) = until(&states, 10, |m| matches!(m, FromContent::State(_))) else { panic!("a state") };
        assert!(s.editing);
        assert!(!s.fullscreen);
        assert_eq!(s.orientation, Default::default());
    }

    #[test]
    fn a_renderers_state_carries_the_browsers_blocked_count_and_navigations_reset_it() {
        // `FromTab` State from the renderer (always blocked: 0 there) reaches
        // the UI with the browser's count.
        let (cfg, _jar) = cfg_with_jar();
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let (entry, states) = rig_tab(&process, 1, 1, &cfg, "http://127.0.0.1:1/");
        entry.blocked.store(5, Ordering::Relaxed);
        let raw = Raw::new(end);
        raw.send(&ToBrowser::FromTab { tab: 1, epoch: 1, msg: FromContent::State(PageState { editing: true, ..PageState::default() }) });
        let got = until(&states, 10, |m| matches!(m, FromContent::State(_)));
        let Some(FromContent::State(s)) = got else { panic!("a state") };
        assert!(s.editing);
        assert_eq!(s.blocked, 5);
        entry.begin_navigation(&u("http://127.0.0.1:1/next"));
        raw.send(&ToBrowser::FromTab { tab: 1, epoch: 1, msg: FromContent::State(PageState::default()) });
        let Some(FromContent::State(s)) = until(&states, 10, |m| matches!(m, FromContent::State(_))) else { panic!("a state") };
        assert_eq!(s.blocked, 0);
    }
}
