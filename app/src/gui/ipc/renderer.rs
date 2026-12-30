//! The renderer process (`rabbithole --renderer`): hosts content workers for
//! tabs the browser starts in it and talks to the browser over a private
//! channel, supplied by Binder on Android. See docs/multiprocess.md.
//!
//! Threads: the main thread reads the channel and starts workers; one writer
//! thread drains an mpsc queue into the channel (workers never block on the
//! socket); a sampler thread reports busy transitions; each tab has its
//! worker thread, exactly as in the single-process browser. Calls that need
//! an answer from the browser (window operations, cookies, storage, `file:`
//! reads) block only the calling thread.
//!
//! The renderer touches no network, cookie jar, profile file or storage file
//! of its own: its fetchers carry a [`RemoteNetworkBroker`] (requests,
//! redirects, WebSockets and `file:` reads run in the browser, bodies stream
//! back in flow-controlled chunks), cookies and storage are calls to the
//! browser, and `forbid_direct_network` makes any path that bypasses the
//! broker fail. The main (reader) thread dispatches the stream messages and
//! never blocks on them.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};
use super::OwnedFd;
#[cfg(not(target_os = "android"))]
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use rabbithole_engine::net::local_network::Restrictions as NetworkRestrictions;
use rabbithole_engine::net::{BrokeredResponse, BrokeredSocket, CancelToken, CookieBroker, CookieContext, FetchError, NetworkBroker, RedirectCheck, Request, Response, SocketWriter, Url};
use rabbithole_engine::script::{AudioOutput, IndexedDbRegistry, WindowHost, WindowInfo, WindowOpenRequest, WindowPolicy};
use rabbithole_engine::{Loader, LocalStorage, StorageBroker};

#[cfg(not(target_os = "android"))]
use super::child::channel_from_inherited_fd;
use super::codec::{encode_frame, video_size_ok, VideoInfo};
use super::policy;
use super::protocol::{AudioFormat, FontFace, NetHeadData, RpcCall, RpcReply, ToBrowser, ToRenderer, WsInfo, AUDIO_CHUNK_SAMPLES, BUFFER_FRAME, BUFFER_VIDEO, KIND_TO_BROWSER, KIND_TO_RENDERER, NET_CHUNK};
#[cfg(target_os = "macos")]
use super::protocol::PixelRoute;
#[cfg(target_os = "macos")]
use crate::gui::content::Pixels;
use super::shm::SharedBuffer;
use super::transport::Channel;
use super::wire::{from_bytes, to_bytes, Encode, Writer};
use crate::gui::browsing_context::{ContextBackend, WindowBinding};
use crate::gui::content::{now_ms, spawn_worker_thread, ContentConfig, DownloadHook, Frame, FromContent, Inbox, Sink, ToContent, VideoLayer};

#[cfg(target_os = "android")]
#[path = "android/pressure.rs"]
mod pressure;

/// Most shared buffers per tab.
const MAX_BUFFERS: usize = 3;
/// How long a worker waits for the browser to answer a call.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// One channel message waiting for the writer thread.
enum Outbound {
    Control(Vec<u8>),
    /// Only a granted, busy slot can hold a queued canvas. Its credit
    /// stays occupied through delivery and until the compositor releases it.
    #[cfg(target_os = "macos")]
    Frame { route: PixelRoute, canvas: Arc<Pixels>, payload: Vec<u8> },
    /// The changed tiles of a tile frame by credit, streamed before
    /// the message that names them.
    #[cfg(target_os = "macos")]
    Tiles { parts: Vec<(PixelRoute, Vec<crate::gui::content::TileBuf>)>, payload: Vec<u8> },
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Queue of messages to the browser.
#[derive(Clone)]
pub(super) struct Out(Sender<Outbound>, #[cfg(target_os = "macos")] Arc<Channel>);

impl Out {
    fn send(&self, msg: &ToBrowser) {
        let _ = self.0.send(Outbound::Control(to_bytes(msg)));
    }
}

/// Stream one image with a single reusable staging buffer. The socket
/// applies backpressure to the writer (or to the video pump).
#[cfg(target_os = "macos")]
fn send_pixels(channel: &Channel, route: PixelRoute, bytes: &[u8]) -> bool {
    send_pixel_parts(channel, route, bytes.len(), &[bytes])
}

/// One image made of consecutive `parts` (`total` bytes), as chunks.
#[cfg(target_os = "macos")]
fn send_pixel_parts(channel: &Channel, route: PixelRoute, total: usize, parts: &[&[u8]]) -> bool {
    let Ok(total) = u32::try_from(total) else { return false };
    let mut writer = Writer { buf: Vec::with_capacity(super::protocol::MAX_PIXEL_MESSAGE) };
    let mut offset = 0;
    for bytes in parts {
        for data in bytes.chunks(super::pixel_chunks::MAX_CHUNK) {
            writer.buf.clear();
            super::protocol::PixelChunk { route, total, offset, data }.encode(&mut writer);
            if channel.send(super::protocol::KIND_PIXEL_CHUNK, &writer.buf, &[]).is_err() {
                channel.shutdown();
                return false;
            }
            offset += data.len() as u32;
        }
    }
    true
}

// ------------------------------------------------------------------- calls

/// Calls to the browser: blocking (with an answer) or not.
pub(super) struct Rpc {
    out: Out,
    next: AtomicU64,
    // None once the reader exits. Registration and disconnect share this
    // lock so a concurrent caller can never wait on a closed channel.
    waiting: Mutex<Option<HashMap<u64, SyncSender<RpcReply>>>>,
    /// Counts what makes answers to `document.cookie` out of date: the
    /// browser's word that its cookies changed, and writes of this process.
    cookie_changes: AtomicU64,
    cookie_read: Mutex<Option<CookieRead>>,
}

/// The last answer to `document.cookie`.
struct CookieRead {
    url: Url,
    text: String,
    /// [`Rpc::cookie_changes`] when it was asked for.
    changes: u64,
    /// When the first cookie in it expires.
    until: Option<Instant>,
}

struct RpcReader<'a>(&'a Rpc);

impl Drop for RpcReader<'_> {
    fn drop(&mut self) {
        lock(&self.0.waiting).take();
    }
}

impl Rpc {
    /// A timeout cannot distinguish a slow durable commit from a failed
    /// write. It could also strand a queue ticket before its ID arrives.
    /// Wait for the browser's reply or disconnection on these operations.
    fn call(&self, tab: u64, epoch: u64, call: RpcCall) -> RpcReply {
        let idb = matches!(call, RpcCall::IdbChange { .. });
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let payload = to_bytes(&ToBrowser::Call { id, tab, epoch, call });
        if payload.len() > super::transport::MAX_PAYLOAD {
            return if idb {
                RpcReply::IdbChange(Err((1, "IndexedDB call exceeds the message limit".into())))
            } else {
                RpcReply::None
            };
        }
        let (tx, rx) = sync_channel(1);
        {
            let mut waiting = lock(&self.waiting);
            let Some(calls) = waiting.as_mut() else { return RpcReply::None };
            calls.insert(id, tx);
        }
        let reply = if self.out.0.send(Outbound::Control(payload)).is_err() {
            RpcReply::None
        } else if idb {
            rx.recv().unwrap_or(RpcReply::None)
        } else {
            rx.recv_timeout(CALL_TIMEOUT).unwrap_or(RpcReply::None)
        };
        if let Some(calls) = lock(&self.waiting).as_mut() {
            calls.remove(&id);
        }
        reply
    }

    /// `document.cookie` for `url`. Scripts read it in loops, and every
    /// question stops the page until the browser answered: an answer holds
    /// until the browser takes it back ([`ToRenderer::CookiesChanged`]),
    /// this process writes a cookie, or one of the cookies expires.
    fn script_cookies(&self, url: &Url) -> String {
        let changes = self.cookie_changes.load(Ordering::SeqCst);
        let at = Instant::now();
        if let Some(r) = lock(&self.cookie_read).as_ref() {
            if r.changes == changes && r.url == *url && r.until.is_none_or(|t| at < t) {
                return r.text.clone();
            }
        }
        let RpcReply::Cookies { text, lasts } = self.call(0, 0, RpcCall::CookieScript { url: url.clone() }) else { return String::new() };
        // (A change since the question has moved the count on.)
        let until = lasts.map(|s| at + Duration::from_secs(s.min(1 << 30)));
        *lock(&self.cookie_read) = Some(CookieRead { url: url.clone(), text: text.clone(), changes, until });
        text
    }

    fn cookies_changed(&self) {
        self.cookie_changes.fetch_add(1, Ordering::SeqCst);
    }

    /// Run `call` in the browser without waiting. Calls are processed in
    /// order, so a later blocking call sees its effect.
    fn notify(&self, tab: u64, epoch: u64, call: RpcCall) {
        self.out.send(&ToBrowser::Call { id: 0, tab, epoch, call });
    }

    fn reply(&self, id: u64, payload: RpcReply) {
        if let Some(tx) = lock(&self.waiting).as_mut().and_then(|calls| calls.remove(&id)) {
            let _ = tx.try_send(payload);
        }
    }
}

// ----------------------------------------------- descriptors from the browser

/// Requests whose answer carries a descriptor: shared buffers the browser
/// creates for this renderer (`AllocBuffer`) and font files (`FontOpen`). The
/// caller blocks; the reader thread hands the answer over without blocking.
struct FdLink {
    out: Out,
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, FdWaiter>>,
}

struct FdWaiter {
    tx: SyncSender<Option<(u32, Option<OwnedFd>)>>,
    /// The caller gave up. A late grant of a buffer is given back; `(tab,
    /// epoch, kind, stream)` says which.
    abandoned: bool,
    free: Option<(u64, u64, u8, u32)>,
}

/// How long a buffer or font request waits for the browser.
const FD_TIMEOUT: Duration = Duration::from_secs(5);

static FD_LINK: OnceLock<Arc<FdLink>> = OnceLock::new();

impl FdLink {
    /// Send the request `make(id)` and wait for the answer: the id and the
    /// descriptor, or None when refused or not answered in time.
    /// `free` names the buffer scope of an `AllocBuffer`, for a late grant.
    fn request(&self, free: Option<(u64, u64, u8, u32)>, make: impl FnOnce(u64) -> ToBrowser) -> Option<(u32, Option<OwnedFd>)> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = sync_channel(1);
        {
            let mut waiting = lock(&self.waiting);
            // A timed-out request can still consume the last frame slot.
            // Wait for its reply to be accounted for before asking again.
            #[cfg(target_os = "macos")]
            if matches!(free, Some((_, _, BUFFER_FRAME | super::protocol::BUFFER_TILES, 0))) && waiting.values().any(|w| w.abandoned && w.free == free) {
                return None;
            }
            waiting.insert(id, FdWaiter { tx, abandoned: false, free });
        }
        self.out.send(&make(id));
        match rx.recv_timeout(FD_TIMEOUT) {
            Ok(answer) => answer,
            Err(_) => {
                if let Some(w) = lock(&self.waiting).get_mut(&id) {
                    w.abandoned = true;
                } else if let Ok(Some((buffer, _fd))) = rx.recv() {
                    // The reader already took the waiter and is completing
                    // its non-blocking delivery. Return any late credit once.
                    self.give_back(free, Some(buffer));
                }
                None
            }
        }
    }

    /// The browser's answer (`fd` is None when refused).
    fn granted(&self, id: u64, buffer: u32, fd: Option<OwnedFd>) {
        // Keep removal and queueing a late return ordered with respect to
        // new requests. Both sends below are non-blocking.
        let mut waiting = lock(&self.waiting);
        let Some(waiter) = waiting.remove(&id) else { return };
        let accepted = if cfg!(target_os = "macos") && waiter.free.is_some() {
            buffer != 0 && fd.is_none()
        } else {
            fd.is_some()
        };
        let answer = accepted.then_some((buffer, fd));
        if waiter.abandoned {
            self.give_back(waiter.free, answer.as_ref().map(|a| a.0));
            return;
        }
        if let Err(e) = waiter.tx.try_send(answer) {
            // The caller timed out in the meantime.
            let answer = match e {
                std::sync::mpsc::TrySendError::Full(a) | std::sync::mpsc::TrySendError::Disconnected(a) => a,
            };
            self.give_back(waiter.free, answer.as_ref().map(|a| a.0));
        }
    }

    fn give_back(&self, free: Option<(u64, u64, u8, u32)>, buffer: Option<u32>) {
        if let (Some((tab, epoch, kind, stream)), Some(buffer)) = (free, buffer) {
            self.out.send(&ToBrowser::FreeBuffer { tab, epoch, kind, stream, buffer });
        }
    }

    /// Ask for a descriptor-free image credit of `len` bytes.
    #[cfg(target_os = "macos")]
    fn credit(&self, tab: u64, epoch: u64, kind: u8, stream: u32, len: usize) -> Option<u32> {
        let (buffer, _fd) = self.request(Some((tab, epoch, kind, stream)), |id| ToBrowser::AllocBuffer { id, tab, epoch, kind, stream, len: len as u64 })?;
        #[cfg(test)]
        if kind == BUFFER_FRAME {
            attack::on_credit(&self.out, tab, buffer, len, _fd.is_some());
        }
        Some(buffer)
    }

    #[cfg(any(target_os = "linux", target_os = "android", windows))]
    fn alloc(&self, tab: u64, epoch: u64, kind: u8, stream: u32, len: usize) -> Option<(u32, SharedBuffer)> {
        let (buffer, fd) = self.request(Some((tab, epoch, kind, stream)), |id| ToBrowser::AllocBuffer { id, tab, epoch, kind, stream, len: len as u64 })?;
        match SharedBuffer::map_readwrite(fd?, len) {
            Ok(buf) => Some((buffer, buf)),
            Err(_) => {
                self.out.send(&ToBrowser::FreeBuffer { tab, epoch, kind, stream, buffer });
                None
            }
        }
    }
}

/// A connection to the GPU process, or None when the browser gives none.
#[cfg(target_os = "android")]
pub(super) fn open_gpu(lost: bool) -> Option<OwnedFd> {
    FD_LINK.get()?.request(None, |id| ToBrowser::GpuOpen { id, lost })?.1
}

// ------------------------------------------------------------------- fonts

/// Font files this renderer keeps open at most; the least recently used is
/// closed above it and reopened (asked from the browser again) on demand.
const MAX_OPEN_FONT_FILES: usize = 64;
/// Most faces accepted in a font catalog.
const MAX_CATALOG_FACES: usize = 1 << 17;
/// Prefix of the opaque path the catalog gives a face: the index of its file.
const FONT_FILE_PREFIX: &str = "rh-font-file:";

/// Font files by catalog index, opened through the browser.
struct FontFiles {
    link: Arc<FdLink>,
    open: Mutex<VecDeque<(u32, Arc<std::fs::File>)>>,
}

/// Font files requested from the browser, and the most ever open at once
/// (diagnostics of the tests).
#[cfg(test)]
static FONT_REQUESTS: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
static FONT_MAX_OPEN: AtomicUsize = AtomicUsize::new(0);

impl FontFiles {
    fn open(&self, path: &std::path::Path) -> Option<Arc<std::fs::File>> {
        let file: u32 = path.to_str()?.strip_prefix(FONT_FILE_PREFIX)?.parse().ok()?;
        {
            let mut open = lock(&self.open);
            if let Some(at) = open.iter().position(|(f, _)| *f == file) {
                let item = open.remove(at)?;
                open.push_back(item.clone());
                return Some(item.1);
            }
        }
        #[cfg(test)]
        FONT_REQUESTS.fetch_add(1, Ordering::Relaxed);
        let (_, fd) = self.link.request(None, |id| ToBrowser::FontOpen { id, file })?;
        let file_handle = Arc::new(std::fs::File::from(fd?));
        let mut open = lock(&self.open);
        open.push_back((file, file_handle.clone()));
        while open.len() > MAX_OPEN_FONT_FILES {
            open.pop_front();
        }
        #[cfg(test)]
        FONT_MAX_OPEN.fetch_max(open.len(), Ordering::Relaxed);
        Some(file_handle)
    }
}

/// Install the browser's catalog: faces name their file by index only, and
/// the data comes through descriptors the browser opens on request.
fn install_font_catalog(faces: Vec<FontFace>) {
    let Some(link) = FD_LINK.get().cloned() else { return };
    let faces = faces
        .into_iter()
        .take(MAX_CATALOG_FACES)
        .map(|f| rabbithole_engine::gfx::font_ext::sysfonts::SystemFace {
            path: std::path::PathBuf::from(format!("{FONT_FILE_PREFIX}{}", f.file)),
            index: f.index,
            family: f.family,
            full_name: f.full_name,
            weight: f.weight,
            italic: f.italic,
        })
        .collect();
    let files = FontFiles { link, open: Mutex::new(VecDeque::new()) };
    rabbithole_engine::gfx::install_system_font_catalog(faces, Box::new(move |path| files.open(path)));
    #[cfg(test)]
    font_check(&link_out());
}

#[cfg(test)]
fn link_out() -> Out {
    FD_LINK.get().expect("link").out.clone()
}

/// Load a face of up to 150 distinct families of the (installed or scanned)
/// catalog with a font context of its own, as a tab's thread does: how many
/// were tried and the names of those that did not load.
#[cfg(test)]
pub(super) fn load_families() -> (usize, Vec<String>) {
    use rabbithole_engine::gfx::{Family, FontContext};
    let ctx = FontContext::new();
    ctx.load_system_fonts();
    let faces = rabbithole_engine::gfx::font_ext::sysfonts::scan_system_fonts();
    let mut names: HashMap<String, Vec<String>> = HashMap::new();
    for f in &faces {
        names.entry(f.family.clone()).or_default().push(f.full_name.clone());
    }
    let mut families: Vec<&String> = names.keys().collect();
    families.sort();
    let mut failed = Vec::new();
    let mut tried = 0;
    for family in families.into_iter().take(150) {
        tried += 1;
        let id = ctx.select_family(&[family.clone()], Family::Sans, 400, false);
        let name = ctx.face_name(id);
        if !(ctx.is_face_available(id) && names[family].contains(&name) && ctx.measure(id, 16.0, "Hamburgefonts") > 0.0) {
            failed.push(family.clone());
        }
    }
    (tried, failed)
}

/// `RH_RENDERER_FONTTEST=1`: [`load_families`] on a thread of its own, reported
/// as `fonts_tried`, `fonts_failed` (a count), `fonts_failed_names`,
/// `font_requests` (files asked from the browser) and `font_max_open`.
#[cfg(test)]
fn font_check(out: &Out) {
    if std::env::var("RH_RENDERER_FONTTEST").as_deref() != Ok("1") {
        return;
    }
    let out = out.clone();
    std::thread::spawn(move || {
        let (tried, failed) = load_families();
        out.send(&ToBrowser::TestReport {
            lines: vec![
                format!("fonts_tried={tried}"),
                format!("fonts_failed={}", failed.len()),
                format!("fonts_failed_names={}", failed.join("|")),
                format!("font_requests={}", FONT_REQUESTS.load(Ordering::Relaxed)),
                format!("font_max_open={}", FONT_MAX_OPEN.load(Ordering::Relaxed)),
            ],
        });
    });
}

/// `document.cookie` lives in the browser. Request cookies never reach the
/// renderer: the network broker attaches and stores them in the browser, so
/// the request-header and response calls do nothing here (the browser would
/// refuse them anyway: they would hand out HttpOnly cookies).
struct RemoteCookieBroker(Arc<Rpc>);

impl CookieBroker for RemoteCookieBroker {
    fn request_header(&self, _url: &Url, _ctx: &CookieContext) -> Option<String> {
        None
    }
    fn store_response_cookies(&self, _url: &Url, _ctx: &CookieContext, _set_cookie_values: &[String]) {}
    fn script_cookies(&self, url: &Url) -> String {
        self.0.script_cookies(url)
    }
    fn store_script_cookie(&self, url: &Url, value: &str) {
        self.0.notify(0, 0, RpcCall::CookieStoreScript { url: url.clone(), value: value.to_string() });
        self.0.cookies_changed();
    }
}

/// Make `fetcher` reach the network, `file:` URLs and cookies only through the browser.
fn use_browser(fetcher: &mut rabbithole_engine::net::Fetcher, net: &Arc<Net>, rpc: &Arc<Rpc>) {
    fetcher.cookies = None;
    fetcher.cookie_broker = Some(Arc::new(RemoteCookieBroker(rpc.clone())));
    fetcher.network_broker = Some(Arc::new(RemoteNetworkBroker { restrictions: Default::default(), net: net.clone(), rpc: rpc.clone(), tab: None }));
}

/// `localStorage` and IndexedDB live in the browser, per origin. Writes of
/// `localStorage` do not wait for an answer; the channel keeps them in order
/// with the calls that follow.
struct RemoteStorageBroker(Arc<Rpc>);

impl rabbithole_engine::script::CacheBroker for RemoteStorageBroker {
    fn call(&self, origin: &str, call: rabbithole_engine::script::CacheCall) -> rabbithole_engine::script::CacheReply {
        use rabbithole_engine::script::CacheReply;
        if !super::protocol::cache_call_fits(origin, &call) {
            return CacheReply::Quota;
        }
        match self.0.call(0, 0, RpcCall::Cache { origin: origin.to_string(), call }) {
            RpcReply::Cache(reply) => reply,
            _ => CacheReply::Denied,
        }
    }
}

/// The calling tab's `sessionStorage`, which the browser holds: it outlives
/// this document and this process.
struct RemoteSessionStorage {
    rpc: Arc<Rpc>,
    tab: u64,
    epoch: u64,
    /// What the browser's last answer still allows to add, for which origin,
    /// and when it was asked for.
    room: Mutex<(usize, Option<(String, Instant)>)>,
}

/// How long the browser's answer on the room for session storage counts:
/// other tabs use the same total.
const ROOM_AGE: Duration = Duration::from_secs(1);

impl StorageBroker for RemoteSessionStorage {
    fn local_load(&self, origin: &str) -> Vec<(String, String)> {
        match self.rpc.call(self.tab, self.epoch, RpcCall::SessionLoad { origin: origin.to_string() }) {
            RpcReply::Entries(entries) => entries,
            _ => Vec::new(),
        }
    }
    fn local_set(&self, origin: &str, key: &str, value: Option<&str>) {
        self.rpc.notify(self.tab, self.epoch, RpcCall::SessionSet { origin: origin.to_string(), key: key.to_string(), value: value.map(str::to_string) });
    }
    fn local_clear(&self, origin: &str) {
        self.rpc.notify(self.tab, self.epoch, RpcCall::SessionClear { origin: origin.to_string() });
    }
    fn local_over_limit(&self, origin: &str, growth: usize) -> bool {
        let mut room = self.room.lock().unwrap_or_else(|e| e.into_inner());
        if growth > room.0 || room.1.as_ref().is_none_or(|(of, at)| of != origin || at.elapsed() > ROOM_AGE) {
            // The writes before this call are counted in the answer, and the
            // browser keeps the room for longer than it is used here.
            let asked = Instant::now();
            *room = match self.rpc.call(self.tab, self.epoch, RpcCall::SessionRoom { origin: origin.to_string(), growth: growth as u64 }) {
                RpcReply::Id(granted) => (granted.unwrap_or(0) as usize, Some((origin.to_string(), asked))),
                // The process is going away: the write reaches nobody.
                _ => return false,
            };
        }
        let over = growth > room.0;
        if !over { room.0 -= growth; }
        over
    }
    // Session storage has no databases.
    fn idb_load(&self, _origin: &str) -> Vec<(String, Vec<u8>)> {
        Vec::new()
    }
    fn idb_save(&self, _origin: &str, _name: &str, _snapshot: Vec<u8>) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn idb_delete(&self, _origin: &str, _name: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

impl StorageBroker for RemoteStorageBroker {
    fn local_load(&self, origin: &str) -> Vec<(String, String)> {
        match self.0.call(0, 0, RpcCall::LocalLoad { origin: origin.to_string() }) {
            RpcReply::Entries(entries) => entries,
            _ => Vec::new(),
        }
    }
    fn local_set(&self, origin: &str, key: &str, value: Option<&str>) {
        self.0.notify(0, 0, RpcCall::LocalSet { origin: origin.to_string(), key: key.to_string(), value: value.map(str::to_string) });
    }
    fn local_clear(&self, origin: &str) {
        self.0.notify(0, 0, RpcCall::LocalClear { origin: origin.to_string() });
    }
    fn idb_load(&self, origin: &str) -> Vec<(String, Vec<u8>)> {
        match self.0.call(0, 0, RpcCall::IdbLoad { origin: origin.to_string() }) {
            RpcReply::Snapshots(snapshots) => snapshots,
            _ => Vec::new(),
        }
    }
    fn idb_save(&self, origin: &str, name: &str, snapshot: Vec<u8>) -> io::Result<()> {
        done(self.0.call(0, 0, RpcCall::IdbSave { origin: origin.to_string(), name: name.to_string(), snapshot }))
    }
    fn supports_idb_changes(&self) -> bool { true }
    fn supports_idb_transactions(&self) -> bool { true }
    fn idb_change(&self, origin: &str, name: &str, revision: u64, change: rabbithole_engine::IdbChange) -> io::Result<rabbithole_engine::IdbChangeReply> {
        use rabbithole_engine::script::{IdbChange, IDB_SCOPE_BYTES_LIMIT, IDB_SCOPE_COUNT_LIMIT};
        // A legitimate oversized web request must not trigger a protocol
        // violation and disconnect every tab in this renderer.
        let fits = match &change {
            IdbChange::Queue { scope, .. } => scope.len() <= IDB_SCOPE_COUNT_LIMIT
                && scope.iter().map(String::len).sum::<usize>() <= IDB_SCOPE_BYTES_LIMIT,
            IdbChange::Commit { stores, .. } | IdbChange::Stores(stores) => stores.len() <= IDB_SCOPE_COUNT_LIMIT
                && stores.iter().map(|(name, _)| name.len()).sum::<usize>() <= IDB_SCOPE_BYTES_LIMIT,
            _ => true,
        };
        if !fits {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "IndexedDB transaction scope too large"));
        }
        match self.0.call(0, 0, RpcCall::IdbChange { origin: origin.into(), name: name.into(), revision, change }) {
            RpcReply::IdbChange(Ok(result)) => Ok(result),
            RpcReply::IdbChange(Err((kind, message))) => {
                let kind = match kind { 1 => io::ErrorKind::StorageFull, 2 => io::ErrorKind::WouldBlock, _ => io::ErrorKind::Other };
                Err(io::Error::new(kind, message))
            }
            _ => Err(io::Error::other("unexpected IndexedDB broker reply")),
        }
    }
    fn idb_delete(&self, origin: &str, name: &str) -> io::Result<()> {
        done(self.0.call(0, 0, RpcCall::IdbDelete { origin: origin.to_string(), name: name.to_string() }))
    }
}

fn done(reply: RpcReply) -> io::Result<()> {
    match reply {
        RpcReply::Done(Ok(())) => Ok(()),
        RpcReply::Done(Err(e)) => Err(io::Error::other(e)),
        _ => Err(io::Error::other("the browser did not answer")),
    }
}

// ----------------------------------------------------------------- network

/// How long a request waits for the head of its response.
const HEAD_TIMEOUT: Duration = Duration::from_secs(600);
/// How long a WebSocket waits for its handshake.
const WS_OPEN_TIMEOUT: Duration = Duration::from_secs(120);
/// Bytes read from a stream before the browser is told (`NetAck`).
const ACK_BATCH: usize = 32 * 1024;

#[derive(Default)]
struct StreamState {
    head: Option<Result<NetHeadData, FetchError>>,
    queue: VecDeque<Vec<u8>>,
    /// `Some(None)`: the body is complete; `Some(Some(error))`: it failed.
    ended: Option<Option<String>>,
    aborted: bool,
}

/// One request in flight. The reader thread fills it; the thread that made
/// the request reads it.
struct Stream {
    state: Mutex<StreamState>,
    cv: Condvar,
    /// The request's redirect check, run by the reader thread when the
    /// browser asks.
    check: Option<RedirectCheck>,
}

#[derive(Default)]
struct SocketState {
    open: Option<Result<WsInfo, String>>,
    queue: VecDeque<Vec<u8>>,
    closed: bool,
}

struct Socket {
    state: Mutex<SocketState>,
    cv: Condvar,
}

/// The renderer's streams to the browser (requests and WebSockets).
pub(super) struct Net {
    out: Out,
    next: AtomicU64,
    streams: Mutex<HashMap<u64, Arc<Stream>>>,
    sockets: Mutex<HashMap<u64, Arc<Socket>>>,
}

impl Net {
    fn new(out: Out) -> Net {
        Net { out, next: AtomicU64::new(0), streams: Mutex::new(HashMap::new()), sockets: Mutex::new(HashMap::new()) }
    }

    fn next_id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn ack(&self, id: u64, bytes: usize) {
        if bytes > 0 {
            self.out.send(&ToBrowser::NetAck { id, bytes: bytes.min(u32::MAX as usize) as u32 });
        }
    }

    // What the reader thread does with the browser's messages: lock, store,
    // notify, never wait.

    fn on_head(&self, id: u64, result: Result<NetHeadData, FetchError>) {
        let stream = lock(&self.streams).get(&id).cloned();
        let Some(stream) = stream else { return };
        if result.is_err() {
            lock(&self.streams).remove(&id);
        }
        lock(&stream.state).head = Some(result);
        stream.cv.notify_all();
    }

    fn on_data(&self, id: u64, chunk: Vec<u8>) {
        let stream = lock(&self.streams).get(&id).cloned();
        if let Some(stream) = stream {
            let mut state = lock(&stream.state);
            if !state.aborted && !chunk.is_empty() {
                state.queue.push_back(chunk);
            }
            drop(state);
            stream.cv.notify_all();
        }
    }

    fn on_end(&self, id: u64, error: Option<String>) {
        let stream = lock(&self.streams).remove(&id);
        if let Some(stream) = stream {
            lock(&stream.state).ended = Some(error);
            stream.cv.notify_all();
        }
    }

    /// Evaluate the request's redirect check for `url` and answer the browser.
    fn on_redirect_check(&self, id: u64, url: Url) {
        let check = lock(&self.streams).get(&id).and_then(|s| s.check.clone());
        // A check that panics blocks the redirect.
        let allow = check.is_some_and(|c| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| !(c.0)(&url))).unwrap_or(false));
        self.out.send(&ToBrowser::RedirectCheckReply { id, allow });
    }

    fn on_ws_open(&self, id: u64, result: Result<WsInfo, String>) {
        let socket = lock(&self.sockets).get(&id).cloned();
        let Some(socket) = socket else { return };
        if result.is_err() {
            lock(&self.sockets).remove(&id);
        }
        lock(&socket.state).open = Some(result);
        socket.cv.notify_all();
    }

    fn on_ws_data(&self, id: u64, bytes: Vec<u8>) {
        let socket = lock(&self.sockets).get(&id).cloned();
        if let Some(socket) = socket {
            let mut state = lock(&socket.state);
            if !state.closed && !bytes.is_empty() {
                state.queue.push_back(bytes);
            }
            drop(state);
            socket.cv.notify_all();
        }
    }

    fn on_ws_close(&self, id: u64) {
        let socket = lock(&self.sockets).remove(&id);
        if let Some(socket) = socket {
            lock(&socket.state).closed = true;
            socket.cv.notify_all();
        }
    }
}

/// Network and `file:` access through the browser.
struct RemoteNetworkBroker {
    net: Arc<Net>,
    rpc: Arc<Rpc>,
    /// The tab this broker serves (a tab's loader has its own): its
    /// top-level navigation is sent as `NetStartNav`.
    tab: Option<(u64, u64)>,
    restrictions: NetworkRestrictions,
}

impl NetworkBroker for RemoteNetworkBroker {
    fn checks_local_network(&self) -> bool { true }

    fn restricted_network(&self, extra: NetworkRestrictions) -> Option<Arc<dyn NetworkBroker>> {
        let mut restrictions = self.restrictions;
        restrictions.include(extra);
        Some(Arc::new(Self { net: self.net.clone(), rpc: self.rpc.clone(), tab: self.tab, restrictions }))
    }

    fn network_permission(&self, origin: &str, space: rabbithole_engine::net::local_network::AddressSpace) -> Option<bool> {
        let Some((tab, epoch)) = self.tab else { return Some(false) };
        if self.restrictions.denies(space) || origin.len() > 1024 { return Some(false); }
        match self.rpc.call(tab, epoch, RpcCall::NetworkPermission { origin: origin.to_owned(), space }) {
            RpcReply::NetworkPermission(answer) => answer,
            _ => Some(false),
        }
    }

    fn run(&self, req: &Request, cancellable: bool, redirect_check: Option<&RedirectCheck>) -> Result<BrokeredResponse, FetchError> {
        if req.body.as_ref().is_some_and(|b| b.data.len() > policy::MAX_BODY) {
            return Err(FetchError::TooLarge);
        }
        // A worker's main navigation can be an IFrame for an embedded
        // worker. A local subframe has no main-navigation marker.
        use rabbithole_engine::net::Destination;
        let top_level = crate::gui::loader::take_top_level_navigation()
            && matches!(req.dest, Destination::Document | Destination::IFrame);
        if req.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            return Err(FetchError::Other("request cancelled".into()));
        }
        let id = self.net.next_id();
        let stream = Arc::new(Stream { state: Mutex::new(StreamState::default()), cv: Condvar::new(), check: redirect_check.cloned() });
        lock(&self.net.streams).insert(id, stream.clone());
        match self.tab.filter(|_| top_level) {
            Some((tab, epoch)) => self.net.out.send(&ToBrowser::NetStartNav { id, tab, epoch, req: req.clone(), cancellable, has_redirect_check: redirect_check.is_some() }),
            None => {
                // Which tab the request belongs to (tracker exception, blocked count).
                if let Some((tab, epoch)) = self.tab {
                    self.net.out.send(&ToBrowser::NetTab { id, tab, epoch, restrictions: self.restrictions });
                }
                self.net.out.send(&ToBrowser::NetStart { id, req: req.clone(), cancellable, has_redirect_check: redirect_check.is_some() })
            }
        }
        // Register after queuing NetStart, so even an abort racing that send
        // follows the start on the wire. The token remembers earlier aborts.
        let head = {
            let _wake = req.cancel.as_ref().map(|token| {
                let stream = stream.clone();
                token.on_cancel(move || {
                    // Pair with the predicate below to avoid a lost wake.
                    drop(lock(&stream.state));
                    stream.cv.notify_all();
                })
            });
            let deadline = std::time::Instant::now() + HEAD_TIMEOUT;
            let mut state = lock(&stream.state);
            loop {
                if req.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                    break Err(FetchError::Other("request cancelled".into()));
                }
                if let Some(head) = state.head.take() {
                    break Ok(head);
                }
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break Err(FetchError::Timeout);
                }
                state = stream.cv.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
            }
        };
        let head = match head {
            Ok(reply) => reply?,
            Err(error) => {
                lock(&self.net.streams).remove(&id);
                self.net.out.send(&ToBrowser::NetCancel { id });
                return Err(error);
            }
        };
        let abort: Option<rabbithole_engine::net::AbortHandle> = cancellable.then(|| {
            let (net, stream) = (self.net.clone(), stream.clone());
            Box::new(move || {
                net.out.send(&ToBrowser::NetCancel { id });
                let mut state = lock(&stream.state);
                state.aborted = true;
                state.queue.clear();
                drop(state);
                stream.cv.notify_all();
            }) as rabbithole_engine::net::AbortHandle
        });
        Ok(BrokeredResponse {
            peer: None,
            url: head.url,
            status: head.status,
            reason: head.reason,
            headers: head.headers,
            content_length: head.content_length,
            kind: head.kind,
            url_list: head.url_list,
            opaque: head.opaque,
            raw_head: None,
            body: Box::new(RemoteBody { net: self.net.clone(), id, stream, current: Vec::new(), pos: 0, unacked: 0 }),
            abort,
        })
    }

    fn read_file(&self, url: &Url) -> Result<Response, FetchError> {
        match self.rpc.call(0, 0, RpcCall::ReadFile { url: url.clone() }) {
            RpcReply::File(result) => result,
            _ => Err(FetchError::Other("the browser did not answer a file read".into())),
        }
    }

    fn preconnect(&self, url: &Url, client: &rabbithole_engine::net::Initiator) {
        // The browser attributes it to a tab; without one there is no page to
        // be exempt from anything, and nothing is asked.
        if let Some((tab, epoch)) = self.tab {
            self.net.out.send(&ToBrowser::Preconnect { tab, epoch, url: url.clone(), initiator: client.clone(), restrictions: self.restrictions });
        }
    }

    fn websocket_connect(&self, url: &Url, protocols: &[String], client: &rabbithole_engine::net::Initiator) -> Result<BrokeredSocket, String> {
        self.websocket_connect_cancellable(url, protocols, client, &CancelToken::new())
    }

    fn websocket_connect_cancellable(
        &self, url: &Url, protocols: &[String], client: &rabbithole_engine::net::Initiator, cancel: &CancelToken,
    ) -> Result<BrokeredSocket, String> {
        if cancel.is_cancelled() { return Err("WebSocket closed".into()); }
        let id = self.net.next_id();
        let socket = Arc::new(Socket { state: Mutex::new(SocketState::default()), cv: Condvar::new() });
        lock(&self.net.sockets).insert(id, socket.clone());
        if let Some((tab, epoch)) = self.tab {
            self.net.out.send(&ToBrowser::NetTab { id, tab, epoch, restrictions: self.restrictions });
        }
        self.net.out.send(&ToBrowser::WsConnect { id, url: url.clone(), protocols: protocols.to_vec(), initiator: client.clone() });
        let opened = {
            // Queue WsClose after WsConnect even if the script already
            // closed its socket while this thread was starting.
            let wake = socket.clone();
            let _waiting = cancel.on_cancel(move || {
                drop(lock(&wake.state));
                wake.cv.notify_all();
            });
            let deadline = std::time::Instant::now() + WS_OPEN_TIMEOUT;
            let mut state = lock(&socket.state);
            loop {
                if cancel.is_cancelled() { break None; }
                if let Some(open) = state.open.take() {
                    break Some(open);
                }
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break None;
                }
                state = socket.cv.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
            }
        };
        let info = match opened {
            Some(Ok(info)) => info,
            Some(Err(e)) => return Err(e),
            None => {
                lock(&self.net.sockets).remove(&id);
                self.net.out.send(&ToBrowser::WsClose { id });
                if cancel.is_cancelled() { return Err("WebSocket closed".into()); }
                return Err("WebSocket opening handshake timed out".into());
            }
        };
        let handle = Arc::new(SocketHandle { net: self.net.clone(), id, socket });
        Ok(BrokeredSocket {
            reader: Box::new(SocketReader { handle: handle.clone(), current: Vec::new(), pos: 0, unacked: 0 }),
            writer: handle,
            protocol: info.protocol,
            extensions: info.extensions,
            deflate: info.deflate,
        })
    }
}

/// The body of a brokered response: reads what the browser streamed, and
/// tells it how much was consumed so it keeps sending.
struct RemoteBody {
    net: Arc<Net>,
    id: u64,
    stream: Arc<Stream>,
    current: Vec<u8>,
    pos: usize,
    unacked: usize,
}

impl Read for RemoteBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.pos < self.current.len() {
                let n = buf.len().min(self.current.len() - self.pos);
                buf[..n].copy_from_slice(&self.current[self.pos..self.pos + n]);
                self.pos += n;
                self.unacked += n;
                if self.unacked >= ACK_BATCH || self.pos == self.current.len() {
                    self.net.ack(self.id, std::mem::take(&mut self.unacked));
                }
                return Ok(n);
            }
            let mut state = lock(&self.stream.state);
            loop {
                if state.aborted {
                    return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "the transfer was aborted"));
                }
                if let Some(chunk) = state.queue.pop_front() {
                    self.current = chunk;
                    self.pos = 0;
                    break;
                }
                match &state.ended {
                    Some(None) => return Ok(0),
                    Some(Some(error)) => return Err(io::Error::other(error.clone())),
                    None => state = self.stream.cv.wait(state).unwrap_or_else(|e| e.into_inner()),
                }
            }
        }
    }
}

impl Drop for RemoteBody {
    fn drop(&mut self) {
        let finished = lock(&self.stream.state).ended.is_some();
        if !finished {
            self.net.out.send(&ToBrowser::NetCancel { id: self.id });
        }
        lock(&self.net.streams).remove(&self.id);
    }
}

/// A brokered WebSocket: closes when the reader and the writer are gone.
struct SocketHandle {
    net: Arc<Net>,
    id: u64,
    socket: Arc<Socket>,
}

impl SocketWriter for SocketHandle {
    fn send(&self, data: &[u8]) -> io::Result<()> {
        if lock(&self.socket.state).closed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the WebSocket is closed"));
        }
        for chunk in data.chunks(NET_CHUNK) {
            self.net.out.send(&ToBrowser::WsData { id: self.id, bytes: chunk.to_vec() });
        }
        Ok(())
    }

    fn shutdown(&self) {
        let mut state = lock(&self.socket.state);
        if !state.closed {
            state.closed = true;
            state.queue.clear();
            drop(state);
            self.net.out.send(&ToBrowser::WsClose { id: self.id });
            self.socket.cv.notify_all();
        }
        lock(&self.net.sockets).remove(&self.id);
    }
}

impl Drop for SocketHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct SocketReader {
    handle: Arc<SocketHandle>,
    current: Vec<u8>,
    pos: usize,
    unacked: usize,
}

impl Read for SocketReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.pos < self.current.len() {
                let n = buf.len().min(self.current.len() - self.pos);
                buf[..n].copy_from_slice(&self.current[self.pos..self.pos + n]);
                self.pos += n;
                self.unacked += n;
                if self.unacked >= ACK_BATCH || self.pos == self.current.len() {
                    self.handle.net.ack(self.handle.id, std::mem::take(&mut self.unacked));
                }
                return Ok(n);
            }
            let socket = &self.handle.socket;
            let mut state = lock(&socket.state);
            loop {
                if let Some(chunk) = state.queue.pop_front() {
                    self.current = chunk;
                    self.pos = 0;
                    break;
                }
                if state.closed {
                    return Ok(0);
                }
                state = socket.cv.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

/// The window host of one tab: every operation is a call to the browser,
/// which checks it against the registry for this (tab, epoch).
struct RemoteWindowHost {
    rpc: Arc<Rpc>,
    tab: u64,
    epoch: u64,
}

impl RemoteWindowHost {
    fn flag(&self, call: RpcCall) -> bool {
        matches!(self.rpc.call(self.tab, self.epoch, call), RpcReply::Bool(true))
    }
}

impl WindowHost for RemoteWindowHost {
    fn open(&self, request: WindowOpenRequest) -> Option<u64> {
        match self.rpc.call(self.tab, self.epoch, RpcCall::WindowOpen(request)) {
            RpcReply::Id(id) => id,
            _ => None,
        }
    }
    fn info(&self, id: u64) -> Option<WindowInfo> {
        match self.rpc.call(self.tab, self.epoch, RpcCall::WindowInfo { id }) {
            RpcReply::Info(info) => info,
            _ => None,
        }
    }
    fn navigate(&self, source: u64, target: u64, url: Url, replace: bool) -> bool {
        self.flag(RpcCall::WindowNavigate { source, target, url, replace })
    }
    fn focus(&self, source: u64, target: u64) -> bool {
        self.flag(RpcCall::WindowFocus { source, target })
    }
    fn close(&self, source: u64, target: u64) -> bool {
        self.flag(RpcCall::WindowClose { source, target })
    }
    fn set_name(&self, source: u64, target: u64, name: String) -> bool {
        self.flag(RpcCall::WindowSetName { source, target, name })
    }
    fn post_message(&self, source: u64, target: u64, data: String, target_origin_key: Option<String>) -> bool {
        self.flag(RpcCall::WindowPostMessage { source, target, data, target_origin_key })
    }
    fn disown(&self, source: u64) {
        self.rpc.notify(self.tab, self.epoch, RpcCall::WindowDisown { source });
    }
    fn document_changed(&self, id: u64, url: Url, origin: String, policy: WindowPolicy) {
        self.rpc.notify(self.tab, self.epoch, RpcCall::WindowDocumentChanged { id, url, origin, policy });
    }
}

/// The registry calls of a worker, forwarded to the browser.
struct RemoteContexts(Arc<Rpc>);

impl ContextBackend for RemoteContexts {
    fn ready(&self, id: u64, tab: u64, epoch: u64) {
        self.0.notify(tab, epoch, RpcCall::Ready { id });
    }
    fn acknowledge(&self, id: u64, tab: u64, epoch: u64, ticket: u64) -> bool {
        matches!(self.0.call(tab, epoch, RpcCall::Acknowledge { id, ticket }), RpcReply::Bool(true))
    }
    fn prepare_blank(&self, id: u64, tab: u64, epoch: u64, ticket: u64) -> bool {
        matches!(self.0.call(tab, epoch, RpcCall::PrepareBlank { id, ticket }), RpcReply::Bool(true))
    }
    fn allow_javascript(&self, id: u64, tab: u64, epoch: u64, ticket: u64) -> bool {
        matches!(self.0.call(tab, epoch, RpcCall::AllowJavascript { id, ticket }), RpcReply::Bool(true))
    }
    fn host(&self, _id: u64, tab: u64, epoch: u64) -> Arc<dyn WindowHost> {
        Arc::new(RemoteWindowHost { rpc: self.0.clone(), tab, epoch })
    }
}

// ------------------------------------------------------------------ frames

struct Slot {
    id: u32,
    buf: SharedBuffer,
    /// The browser still shows a frame backed by it.
    busy: bool,
    #[cfg(any(target_os = "android", test))]
    retire_on_release: bool,
}

/// The shared buffers of one tab (created by the browser, mapped here).
#[derive(Default)]
struct Pool {
    slots: Vec<Slot>,
    /// Only the tab worker allocates. A trim can arrive on the IPC reader
    /// while that worker waits for the browser to grant a buffer.
    #[cfg(any(target_os = "android", test))]
    trim_during_allocation: bool,
}

/// A buffer is reused for frames of about its size.
fn fits(len: usize, need: usize) -> bool {
    len >= need && len <= need.saturating_mul(2)
}

impl Pool {
    /// Free buffers of another size are dropped (their ids are returned: the
    /// browser frees them too); busy ones go when released.
    fn trim(&mut self, bytes: usize) -> Vec<u32> {
        let gone = self.slots.iter().filter(|s| !s.busy && !fits(s.buf.len(), bytes)).map(|s| s.id).collect();
        self.slots.retain(|s| s.busy || fits(s.buf.len(), bytes));
        gone
    }

    fn has_room(&self) -> bool {
        self.slots.len() < MAX_BUFFERS
    }

    fn begin_allocation(&mut self) -> bool {
        #[cfg(any(target_os = "android", test))]
        { self.trim_during_allocation = false; }
        self.has_room()
    }

    fn add(&mut self, id: u32, buf: SharedBuffer) {
        self.slots.push(Slot {
            id, buf, busy: false,
            #[cfg(any(target_os = "android", test))]
            retire_on_release: self.trim_during_allocation,
        });
    }

    /// Return idle grants immediately. A frame already being prepared or
    /// displayed keeps its grant until the browser releases that frame.
    #[cfg(any(target_os = "android", test))]
    fn trim_memory(&mut self) -> Vec<u32> {
        self.trim_during_allocation = true;
        let mut free = Vec::new();
        self.slots.retain_mut(|slot| {
            if slot.busy {
                slot.retire_on_release = true;
            } else {
                free.push(slot.id);
            }
            slot.busy
        });
        free
    }

    /// Copy `pixels` into a free buffer of fitting size and mark it busy.
    /// Android snapshots just the written pixels. Other mapped-buffer
    /// transports announce the grant length.
    fn put(&mut self, pixels: &[u32]) -> Option<(u32, usize)> {
        let bytes = pixels.len().checked_mul(4)?;
        if bytes == 0 {
            return None;
        }
        let slot = self.slots.iter_mut().find(|s| !s.busy && fits(s.buf.len(), bytes))?;
        slot.buf.as_mut_slice_u32()[..pixels.len()].copy_from_slice(pixels);
        slot.busy = true;
        let len = if cfg!(target_os = "android") { bytes } else { slot.buf.len() };
        Some((slot.id, len))
    }

    /// True when the grant was retired and the browser can free it.
    fn release(&mut self, id: u32) -> bool {
        let Some(index) = self.slots.iter().position(|s| s.id == id) else { return false };
        #[cfg(any(target_os = "android", test))]
        if self.slots[index].retire_on_release {
            self.slots.swap_remove(index);
            return true;
        }
        self.slots[index].busy = false;
        false
    }
}

/// Give back the canvases of a tab: the idle ones now, the others when the browser releases them.
#[cfg(target_os = "android")]
fn free_canvases(out: &Out, ctx: &TabCtx, tab: u64, epoch: u64) {
    // Queue frees under the pool lock so a new allocation from
    // the worker cannot overtake the retirement of these grants.
    let mut pool = lock(&ctx.pool);
    for buffer in pool.trim_memory() {
        out.send(&ToBrowser::FreeBuffer { tab, epoch, kind: BUFFER_FRAME, stream: 0, buffer });
    }
}

/// Put `pixels` into a shared buffer of the tab: a free one, else a new one
/// the browser creates (one round trip; the pool keeps it for the next
/// frames). None: paint inline (no buffer free, the browser refused, or it
/// did not answer).
#[cfg(any(target_os = "linux", target_os = "android", windows))]
fn put_frame(ctx: &TabCtx, out: &Out, tab: u64, epoch: u64, pixels: &[u32]) -> Option<(u32, usize)> {
    let bytes = pixels.len().checked_mul(4).filter(|b| *b > 0)?;
    {
        let mut pool = lock(&ctx.pool);
        for id in pool.trim(bytes) {
            out.send(&ToBrowser::FreeBuffer { tab, epoch, kind: BUFFER_FRAME, stream: 0, buffer: id });
        }
        if let Some(placed) = pool.put(pixels) {
            return Some(placed);
        }
        if !pool.begin_allocation() {
            return None;
        }
    }
    // The pool is not locked while we wait: the reader thread releases into it.
    let link = FD_LINK.get()?;
    let (id, buf) = link.alloc(tab, epoch, BUFFER_FRAME, 0, bytes)?;
    #[cfg(all(test, unix))]
    attack::on_granted(out, tab, epoch, id, &buf);
    let mut pool = lock(&ctx.pool);
    if !pool.has_room() {
        out.send(&ToBrowser::FreeBuffer { tab, epoch, kind: BUFFER_FRAME, stream: 0, buffer: id });
        return None;
    }
    pool.add(id, buf);
    pool.put(pixels)
}

#[cfg(target_os = "macos")]
struct FrameCredit {
    id: u32,
    capacity: usize,
    busy: bool,
}

#[cfg(target_os = "macos")]
struct FrameCredits {
    /// `BUFFER_FRAME` (canvases) or `BUFFER_TILES` (the tiles of a frame).
    kind: u8,
    slots: Mutex<Vec<FrameCredit>>,
    released: Condvar,
}

#[cfg(target_os = "macos")]
impl FrameCredits {
    fn new(kind: u8) -> Self {
        Self { kind, slots: Mutex::new(Vec::new()), released: Condvar::new() }
    }

    fn release(&self, id: u32) {
        if let Some(slot) = lock(&self.slots).iter_mut().find(|s| s.id == id) {
            slot.busy = false;
        }
        self.released.notify_one();
    }

    /// The credit is on its way back to the browser.
    fn forget(&self, id: u32) {
        lock(&self.slots).retain(|s| s.id != id);
    }

    fn acquire(&self, out: &Out, tab: u64, epoch: u64, bytes: usize) -> Option<u32> {
        // The compositor can still hold the previous image while two new
        // frames are in flight. Use the last permitted credit on demand
        // for modest canvases only. Larger frames keep the usual rotation.
        const BURST_MAX_BYTES: usize = 16 * 1024 * 1024;
        let mut limit = if bytes <= BURST_MAX_BYTES { super::protocol::MAX_FRAME_GRANTS } else { MAX_BUFFERS };
        let mut slots = lock(&self.slots);
        let deadline = std::time::Instant::now() + FD_TIMEOUT;
        loop {
            slots.retain(|s| {
                if s.busy || fits(s.capacity, bytes) { return true; }
                out.send(&ToBrowser::FreeBuffer { tab, epoch, kind: self.kind, stream: 0, buffer: s.id });
                false
            });
            if let Some(slot) = slots.iter_mut().find(|s| !s.busy) {
                slot.busy = true;
                return Some(slot.id);
            }
            if slots.len() < limit {
                // Only this tab's worker acquires credits. Its IPC reader
                // can still deliver releases while we wait for the grant.
                let extra = slots.len() >= MAX_BUFFERS;
                drop(slots);
                if let Some(id) = FD_LINK.get()?.credit(tab, epoch, self.kind, 0, bytes) {
                    lock(&self.slots).push(FrameCredit { id, capacity: bytes, busy: true });
                    return Some(id);
                }
                if !extra { return None; }
                // The process budget may be full. Recheck the existing
                // slots before sleeping in case a release raced the reply.
                limit = MAX_BUFFERS;
                slots = lock(&self.slots);
                continue;
            }
            let remaining = deadline.checked_duration_since(std::time::Instant::now())?;
            let (next, _) = self.released.wait_timeout(slots, remaining).unwrap_or_else(|e| e.into_inner());
            slots = next;
        }
    }
}

#[cfg(target_os = "macos")]
fn put_frame(ctx: &TabCtx, out: &Out, tab: u64, epoch: u64, pixels: &[u32]) -> Option<(u32, usize)> {
    let len = pixels.len().checked_mul(4).filter(|n| *n > 0)?;
    let buffer = ctx.frame_credits.acquire(out, tab, epoch, len)?;
    Some((buffer, len))
}

// ------------------------------------------------------------------- video

/// Most shared buffers per video stream.
const MAX_VIDEO_BUFFERS: usize = 3;
/// Bytes of video pictures in shared buffers this renderer holds at most (all tabs).
const VIDEO_BUDGET: usize = 192 * 1024 * 1024;
static VIDEO_BYTES: AtomicUsize = AtomicUsize::new(0);

struct VideoSlot {
    id: u32,
    #[cfg(any(target_os = "linux", target_os = "android", windows))]
    buf: SharedBuffer,
    #[cfg(target_os = "macos")]
    capacity: usize,
    /// The browser still shows (or maps) the picture in it.
    busy: bool,
}

impl VideoSlot {
    fn len(&self) -> usize {
        #[cfg(any(target_os = "linux", target_os = "android", windows))]
        { self.buf.len() }
        #[cfg(target_os = "macos")]
        { self.capacity }
    }
}

impl Drop for VideoSlot {
    fn drop(&mut self) {
        VIDEO_BYTES.fetch_sub(self.len(), Ordering::Relaxed);
    }
}

#[derive(Default)]
struct VideoStream {
    /// The layer of the last frame: it keeps the decoder's wake-up alive.
    layer: Option<VideoLayer>,
    /// The stream number the browser knows the layer's player by.
    stream: u32,
    slots: Vec<VideoSlot>,
    /// The decoder's serial of the last picture sent.
    sent_serial: Option<u64>,
    seq: u64,
    /// Copy statistics (`RH_MEDIA_STATS=1`).
    copies: u64,
    copy_ns: u64,
}

impl VideoStream {
    fn record_copy(&mut self, elapsed: Duration, width: u32, height: u32, metric: &str) {
        self.copies += 1;
        self.copy_ns += elapsed.as_nanos() as u64;
        if self.copies % 60 == 0 && std::env::var("RH_MEDIA_STATS").as_deref() == Ok("1") {
            let micros = self.copy_ns as f64 / self.copies as f64 / 1000.0;
            eprintln!("rh_video ipc pictures={} {metric}={micros:.0} size={width}x{height}", self.copies);
        }
    }
}

/// The video of one tab: forwards the decoder's pictures to the browser
/// through shared memory. A thread started with the first video frame does
/// the copies, so the decoder and the worker never wait for them.
struct VideoState {
    // A stream change queues its frees after the last in-flight picture.
    // The IPC reader only needs inner to acknowledge returned slots.
    #[cfg(target_os = "macos")]
    sending: Mutex<()>,
    inner: Mutex<VideoStream>,
    wake: SyncSender<()>,
    pump: Mutex<Option<Receiver<()>>>,
}

impl VideoState {
    fn new() -> Arc<VideoState> {
        let (wake, rx) = sync_channel(1);
        Arc::new(VideoState { #[cfg(target_os = "macos")] sending: Mutex::new(()), inner: Mutex::new(VideoStream::default()), wake, pump: Mutex::new(Some(rx)) })
    }

    fn nudge(&self) {
        let _ = self.wake.try_send(());
    }

    /// The frame being sent has `layer`: remember it and describe it for the browser.
    fn attach(self: &Arc<Self>, layer: VideoLayer, out: &Out, tab: u64, epoch: u64) -> Option<VideoInfo> {
        #[cfg(target_os = "macos")]
        let _sending = lock(&self.sending);
        let (plane, size, reader) = layer.local_parts()?;
        if !video_size_ok(size.0, size.1) {
            return None;
        }
        let (plane, reader) = (plane.clone(), reader.clone());
        let mut st = lock(&self.inner);
        let same = st.layer.as_ref().and_then(|l| l.local_parts()).is_some_and(|(_, _, r)| r.same_player(&reader));
        let mut dropped = Vec::new();
        if !same {
            // The old stream's buffers go; the browser frees them too.
            let old = st.stream;
            dropped = st.slots.drain(..).map(|s| (old, s.id)).collect::<Vec<_>>();
            st.stream = st.stream.wrapping_add(1).max(1);
            st.sent_serial = None;
        }
        let stream = st.stream;
        st.layer = Some(layer);
        drop(st);
        for (old, buffer) in dropped {
            out.send(&ToBrowser::FreeBuffer { tab, epoch, kind: BUFFER_VIDEO, stream: old, buffer });
        }
        if let Some(rx) = lock(&self.pump).take() {
            let weak = Arc::downgrade(self);
            let out = out.clone();
            let spawned = std::thread::Builder::new().name("rabbithole-video".into()).spawn(move || video_pump(weak, rx, out, tab, epoch));
            if spawned.is_err() {
                return None;
            }
        }
        if !same {
            self.nudge();
        }
        Some(VideoInfo { stream, size, plane })
    }

    fn release(&self, stream: u32, buffer: u32) {
        let mut st = lock(&self.inner);
        if st.stream != stream {
            return;
        }
        if let Some(slot) = st.slots.iter_mut().find(|s| s.id == buffer) {
            slot.busy = false;
        }
        drop(st);
        // A picture may have been skipped while every buffer was busy.
        self.nudge();
    }

    /// Send the decoder's current picture if the browser does not have it.
    fn send_current(&self, out: &Out, tab: u64, epoch: u64) {
        #[cfg(target_os = "macos")]
        let _sending = lock(&self.sending);
        let reader = {
            let st = lock(&self.inner);
            let Some(layer) = &st.layer else { return };
            // The next picture may ask for a redraw again.
            layer.rearm();
            let Some((_, _, reader)) = layer.local_parts() else { return };
            reader.clone()
        };
        let Some((serial, pic)) = reader.current() else { return };
        let bytes = pic.rgba.len();
        if !video_size_ok(pic.width, pic.height) || pic.width as usize * pic.height as usize * 4 != bytes {
            return;
        }
        let mut st = lock(&self.inner);
        if st.sent_serial == Some(serial) {
            return;
        }
        let stream = st.stream;
        // Free buffers of another size go (the browser frees them too); a busy buffer is not touched.
        let gone: Vec<u32> = st.slots.iter().filter(|s| !s.busy && s.len() != bytes).map(|s| s.id).collect();
        st.slots.retain(|s| s.busy || s.len() == bytes);
        for buffer in gone {
            out.send(&ToBrowser::FreeBuffer { tab, epoch, kind: BUFFER_VIDEO, stream, buffer });
        }
        let mut index = st.slots.iter().position(|s| !s.busy && s.len() == bytes);
        if index.is_none() {
            if st.slots.len() >= MAX_VIDEO_BUFFERS || VIDEO_BYTES.load(Ordering::Relaxed) + bytes > VIDEO_BUDGET {
                // Every buffer is on screen: skip this picture; the release of one nudges the pump.
                return;
            }
            drop(st);
            // A new buffer is one round trip to the browser, outside the lock.
            let Some(link) = FD_LINK.get() else { return };
            #[cfg(target_os = "macos")]
            let Some(id) = link.credit(tab, epoch, BUFFER_VIDEO, stream, bytes) else { return };
            #[cfg(any(target_os = "linux", target_os = "android", windows))]
            let Some((id, buf)) = link.alloc(tab, epoch, BUFFER_VIDEO, stream, bytes) else { return };
            st = lock(&self.inner);
            if st.stream != stream || st.slots.len() >= MAX_VIDEO_BUFFERS || st.sent_serial == Some(serial) {
                // The stream changed meanwhile (its buffers went with it), or there is no room.
                drop(st);
                out.send(&ToBrowser::FreeBuffer { tab, epoch, kind: BUFFER_VIDEO, stream, buffer: id });
                return;
            }
            VIDEO_BYTES.fetch_add(bytes, Ordering::Relaxed);
            st.slots.push(VideoSlot { id, #[cfg(any(target_os = "linux", target_os = "android", windows))] buf, #[cfg(target_os = "macos")] capacity: bytes, busy: false });
            index = Some(st.slots.len() - 1);
        }
        let Some(index) = index else { return };
        let started = std::time::Instant::now();
        let slot = &mut st.slots[index];
        #[cfg(any(target_os = "linux", target_os = "android", windows))]
        slot.buf.as_mut_bytes()[..bytes].copy_from_slice(&pic.rgba);
        #[cfg(any(target_os = "linux", target_os = "android", windows))]
        let copy = started.elapsed();
        slot.busy = true;
        let (id, len) = (slot.id, slot.len());
        st.sent_serial = Some(serial);
        st.seq += 1;
        let seq = st.seq;
        #[cfg(any(target_os = "linux", target_os = "android", windows))]
        st.record_copy(copy, pic.width, pic.height, "copy_avg_us");
        drop(st);
        #[cfg(target_os = "macos")]
        {
            let route = super::protocol::PixelRoute { tab, epoch, kind: BUFFER_VIDEO, stream, buffer: id };
            if !send_pixels(&out.1, route, &pic.rgba) { return; }
            lock(&self.inner).record_copy(started.elapsed(), pic.width, pic.height, "send_avg_us");
        }
        out.send(&ToBrowser::VideoPicture { tab, epoch, stream, buffer: id, buffer_len: len as u64, width: pic.width, height: pic.height, seq });
    }
}

/// The thread that copies pictures; it ends when the tab's state is dropped.
fn video_pump(state: std::sync::Weak<VideoState>, rx: Receiver<()>, out: Out, tab: u64, epoch: u64) {
    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
        let Some(state) = state.upgrade() else { return };
        state.send_current(&out, tab, epoch);
    }
}

// ------------------------------------------------------------------- audio

/// The renderer's end of its audio output (the device is the browser's).
struct AudioLink {
    rpc: Arc<Rpc>,
    out: Out,
    st: Mutex<AudioState>,
    cv: Condvar,
}

#[derive(Default)]
struct AudioState {
    /// The open stream (0: none).
    stream: u32,
    /// Frames sent and not yet consumed by the device.
    in_flight: u64,
    /// The device's own latency at the last credit.
    device_latency: f64,
}

static AUDIO_LINK: OnceLock<Arc<AudioLink>> = OnceLock::new();

impl AudioLink {
    fn credit(&self, stream: u32, frames: u32, latency_s: f32) {
        let mut st = lock(&self.st);
        if st.stream == stream {
            st.in_flight = st.in_flight.saturating_sub(frames as u64);
            st.device_latency = if latency_s.is_finite() { latency_s.clamp(0.0, 5.0) as f64 } else { 0.0 };
            drop(st);
            self.cv.notify_all();
        }
    }
}

/// The audio output of a renderer: PCM goes to the browser, whose device
/// consumes it and returns credits. `wait` blocks until fewer than
/// [`RemoteAudioOutput::target`] frames are in flight, so the mixer paces
/// itself on the real device and its latency figure (frames in flight plus
/// the device's own) keeps media clocks and A/V sync right.
struct RemoteAudioOutput {
    link: Arc<AudioLink>,
    stream: u32,
    rate: u32,
    channels: usize,
}

impl RemoteAudioOutput {
    fn open(link: &Arc<AudioLink>) -> Result<Box<dyn AudioOutput>, String> {
        match link.rpc.call(0, 0, RpcCall::AudioOpen) {
            RpcReply::Audio(Ok(AudioFormat { stream, rate, channels, latency_s, .. })) => {
                if rate == 0 || rate > 384_000 || channels == 0 || channels > 8 {
                    return Err("the browser's audio device has an unusable format".into());
                }
                *lock(&link.st) = AudioState { stream, in_flight: 0, device_latency: latency_s.clamp(0.0, 5.0) as f64 };
                Ok(Box::new(RemoteAudioOutput { link: link.clone(), stream, rate, channels: channels as usize }))
            }
            RpcReply::Audio(Err(e)) => Err(e),
            _ => Err("the browser did not open an audio output".into()),
        }
    }

    /// Frames in flight above which `wait` blocks (125 ms).
    fn target(&self) -> u64 {
        (self.rate as u64 / 8).max(1024)
    }
}

impl AudioOutput for RemoteAudioOutput {
    fn rate(&self) -> u32 {
        self.rate
    }
    fn channels(&self) -> usize {
        self.channels
    }
    fn wait(&mut self) -> Result<usize, String> {
        let target = self.target();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut st = lock(&self.link.st);
        loop {
            if st.stream != self.stream {
                return Err("audio stream replaced".into());
            }
            if st.in_flight < target {
                return Ok(((target - st.in_flight) as usize).clamp(1, 16384));
            }
            if std::time::Instant::now() >= deadline {
                return Err("the browser stopped consuming audio".into());
            }
            st = self.link.cv.wait_timeout(st, Duration::from_millis(200)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    fn write(&mut self, data: &[f32]) -> Result<(), String> {
        let frames = data.len() / self.channels;
        {
            let mut st = lock(&self.link.st);
            if st.stream != self.stream {
                return Err("audio stream replaced".into());
            }
            st.in_flight += frames as u64;
        }
        let chunk = (AUDIO_CHUNK_SAMPLES / self.channels) * self.channels;
        for part in data[..frames * self.channels].chunks(chunk) {
            self.link.out.send(&ToBrowser::AudioData { stream: self.stream, samples: part.to_vec() });
        }
        Ok(())
    }
    fn latency(&self) -> f64 {
        let st = lock(&self.link.st);
        st.in_flight as f64 / self.rate as f64 + st.device_latency
    }
    fn name(&self) -> &'static str {
        "remote"
    }
}

impl Drop for RemoteAudioOutput {
    fn drop(&mut self) {
        let mut st = lock(&self.link.st);
        if st.stream == self.stream {
            *st = AudioState::default();
        }
        drop(st);
        self.link.rpc.notify(0, 0, RpcCall::AudioClose { stream: self.stream });
    }
}

// -------------------------------------------------------------------- tabs

struct TabCtx {
    inbox: Sender<Inbox>,
    #[cfg(any(target_os = "linux", target_os = "android", windows))]
    pool: Mutex<Pool>,
    tiles: Mutex<super::tile_pool::TileSender>,
    #[cfg(target_os = "macos")]
    frame_credits: FrameCredits,
    #[cfg(target_os = "macos")]
    tile_credits: FrameCredits,
    busy: Arc<AtomicU64>,
    /// Stops the tab's scripts when the tab is closed.
    stop: rabbithole_js::StopSignal,
    last_busy: AtomicU64,
    /// The last task reported again because the tab hangs in it.
    last_hang: AtomicU64,
    video: Arc<VideoState>,
    /// The pieces of what lies under remote frames that the browser has.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    unders: Mutex<std::collections::HashSet<u64>>,
}

/// What every tab of this process shares, built when the Hello arrives.
struct Base {
    loader: Loader,
    local_storage: Arc<Mutex<LocalStorage>>,
    indexed_db: rabbithole_engine::script::IndexedDbRegistry,
    cache_storage: rabbithole_engine::script::CacheStorage,
    next_download_id: Arc<AtomicU64>,
}

struct Proc {
    out: Out,
    rpc: Arc<Rpc>,
    net: Arc<Net>,
    tabs: Mutex<HashMap<(u64, u64), Arc<TabCtx>>>,
    base: OnceLock<Base>,
}

impl Proc {
    fn hello(&self, filter_lists: Vec<(String, String)>, _private: bool) {
        // Cosmetic filtering uses the bundled lists and the browser's newer
        // copies when a tab enables blocking (no profile file is read).
        rabbithole_engine::net::blocker::set_list_overrides(filter_lists);
        let mut loader = Loader::new();
        #[cfg(target_os = "android")]
        crate::gui::memlog::apply_device_limits(&loader);
        // Network, cookies, the HTTP cache and the blocker are the browser's.
        use_browser(&mut loader.fetcher, &self.net, &self.rpc);
        // localStorage and IndexedDB data are the browser's, per origin.
        let storage = Arc::new(RemoteStorageBroker(self.rpc.clone()));
        let base = Base {
            loader,
            local_storage: Arc::new(Mutex::new(LocalStorage::with_broker(storage.clone()))),
            indexed_db: IndexedDbRegistry::with_broker(storage.clone()),
            cache_storage: rabbithole_engine::script::CacheStorage::with_broker(storage),
            next_download_id: Arc::new(AtomicU64::new(1)),
        };
        let _ = self.base.set(base);
        // Shared buffers and font files come from the browser as descriptors.
        let _ = FD_LINK.set(Arc::new(FdLink { out: self.out.clone(), next: AtomicU64::new(0), waiting: Mutex::new(HashMap::new()) }));
        // The audio device is the browser's: the mixer of this process sends
        // its PCM there (a sandboxed renderer cannot open a device).
        let link = Arc::new(AudioLink { rpc: self.rpc.clone(), out: self.out.clone(), st: Mutex::new(AudioState::default()), cv: Condvar::new() });
        if AUDIO_LINK.set(link.clone()).is_ok() {
            rabbithole_engine::script::media_audio::set_output_factory(Box::new(move || RemoteAudioOutput::open(&link)));
        }
        // From here on any code path that bypasses the broker fails loudly.
        rabbithole_engine::net::transport::forbid_direct_network();
    }

    fn start_tab(self: &Arc<Self>, tab: u64, epoch: u64, mut config: ContentConfigParts) {
        let Some(base) = self.base.get() else {
            eprintln!("rabbithole renderer: StartTab before Hello");
            std::process::exit(3);
        };
        let out = self.out.clone();
        let embedded = config.embedding.is_some();
        let hook: DownloadHook = Arc::new(move |request: Request| {
            // Embedded documents have no download-manager route.
            if !embedded { out.send(&ToBrowser::Download { tab, epoch, request }); }
        });
        let backend: Arc<dyn ContextBackend> = Arc::new(RemoteContexts(self.rpc.clone()));
        let window_context = config.window.take().filter(|_| !embedded)
            .map(|(id, blank)| WindowBinding::remote(backend, id, blank, tab, epoch));
        // The tab's own loader: the same network broker, but one that knows
        // the tab (its top-level navigation is reported as such).
        let mut loader = base.loader.clone();
        if config.embedding.as_ref().is_some_and(|e| e.origin_sandboxed) {
            loader.fetcher.cookie_broker = None;
            loader.fetcher.cookies = None;
        }
        loader.fetcher.network_broker = Some(Arc::new(RemoteNetworkBroker { restrictions: Default::default(), net: self.net.clone(), rpc: self.rpc.clone(), tab: Some((tab, epoch)) }));
        let content = ContentConfig {
            window_context,
            loader,
            settings: config.settings,
            local_storage: base.local_storage.clone(),
            session_storage: Arc::new(Mutex::new(LocalStorage::with_broker(Arc::new(RemoteSessionStorage { rpc: self.rpc.clone(), tab, epoch, room: Mutex::default() })))),
            indexed_db: base.indexed_db.clone(),
            cache_storage: base.cache_storage.clone(),
            next_download_id: base.next_download_id.clone(),
            view: config.view,
            system_fonts: config.system_fonts,
            console_to_stderr: config.console_to_stderr,
            download: Some(hook),
            site: config.site,
            embedding: config.embedding,
        };
        let (tx, rx) = channel();
        let busy = Arc::new(AtomicU64::new(0));
        let stop = rabbithole_js::StopSignal::default();
        let ctx = Arc::new(TabCtx { inbox: tx.clone(), #[cfg(any(target_os = "linux", target_os = "android", windows))] pool: Mutex::new(Pool::default()), tiles: Default::default(), #[cfg(target_os = "macos")] frame_credits: FrameCredits::new(BUFFER_FRAME), #[cfg(target_os = "macos")] tile_credits: FrameCredits::new(super::protocol::BUFFER_TILES), busy: busy.clone(), stop: stop.clone(), last_busy: AtomicU64::new(0), last_hang: AtomicU64::new(0), video: VideoState::new(), #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))] unders: Mutex::default() });
        lock(&self.tabs).insert((tab, epoch), ctx.clone());
        let sink = self.sink_for(ctx);
        let this = self.clone();
        let spawned = spawn_worker_thread(tab, epoch, content, sink.clone(), rx, tx, busy, stop, move || this.tab_ended(tab, epoch));
        if let Err(e) = spawned {
            lock(&self.tabs).remove(&(tab, epoch));
            sink(tab, epoch, FromContent::Crashed(format!("Could not start content thread: {e}")));
        }
    }

    /// The sink of a tab: encodes messages for the browser, frames through
    /// shared memory.
    fn sink_for(&self, ctx: Arc<TabCtx>) -> Sink {
        let out = self.out.clone();
        Arc::new(move |tab, epoch, msg| match msg {
            FromContent::Frame(frame) => send_frame(&out, &ctx, tab, epoch, frame),
            // Downloads go through the hook; nothing else crosses wrongly.
            FromContent::Download(_) => {}
            // The decoder has a new picture: the video pump copies it into
            // shared memory for the browser to composite.
            FromContent::VideoReady => ctx.video.nudge(),
            FromContent::RasterReleased => {
                #[cfg(not(target_os = "macos"))]
                {
                    let mut tiles = lock(&ctx.tiles);
                    tiles.retire();
                    free_tile_grants(&out, &mut tiles, tab, epoch);
                }
            }
            FromContent::RasterQuiet => {
                #[cfg(not(target_os = "macos"))]
                {
                    let mut tiles = lock(&ctx.tiles);
                    free_tile_grants(&out, &mut tiles, tab, epoch);
                    // A page shown as tiles does not need the canvases it began with.
                    #[cfg(target_os = "android")]
                    if tiles.grants() > 0 { free_canvases(&out, &ctx, tab, epoch); }
                }
            }
            other => out.send(&ToBrowser::FromTab { tab, epoch, msg: other }),
        })
    }

    /// A tab's thread ended. The process does not exit with its last tab: the
    /// browser may start another tab in it at any moment, and closes the
    /// channel itself when no tab is left (EOF ends `run`).
    fn tab_ended(&self, tab: u64, epoch: u64) {
        lock(&self.tabs).remove(&(tab, epoch));
        self.out.send(&ToBrowser::Unloaded { tab, epoch });
    }

    fn to_tab(&self, tab: u64, epoch: u64, msg: ToContent) {
        let ctx = lock(&self.tabs).get(&(tab, epoch)).cloned();
        if let Some(ctx) = ctx {
            #[cfg(target_os = "android")]
            if matches!(msg, ToContent::TrimMemory)
                || (crate::lab::isolated_browser() && matches!(msg, ToContent::SetActive(false)))
            {
                free_canvases(&self.out, &ctx, tab, epoch);
            }
            if matches!(msg, ToContent::Shutdown) {
                ctx.stop.stop_after(crate::gui::content::CLOSE_GRACE);
            }
            crate::gui::content::far::note(tab, epoch, &msg);
            let _ = ctx.inbox.send(Inbox::Ui(msg));
        } else if matches!(msg, ToContent::Shutdown) {
            // Its thread ended before: nothing is left to wait for.
            self.out.send(&ToBrowser::Unloaded { tab, epoch });
        }
    }
}

/// `StartTab` without the identifiers.
struct ContentConfigParts {
    settings: crate::gui::content::ContentSettings,
    view: crate::gui::content::ViewSize,
    system_fonts: bool,
    console_to_stderr: bool,
    window: Option<(u64, bool)>,
    site: Option<String>,
    embedding: Option<super::embedding::Embedding>,
}

fn write_frame_metadata(w: &mut Writer, frame: &Frame, video: Option<&VideoInfo>) {
    encode_frame(frame, w, false);
    match video {
        Some(info) => { w.u8(1); info.encode(w); }
        None => w.u8(0),
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn frame_metadata(frame: &Frame, video: Option<&VideoInfo>) -> Vec<u8> {
    let mut w = Writer::new();
    write_frame_metadata(&mut w, frame, video);
    w.buf
}

/// A dropped message cannot receive a Release from the browser. Roll back
/// the local reservation before the next paint, keeping the grant reusable.
#[cfg(any(target_os = "linux", windows))]
fn queue_shared_frame(out: &Out, pool: &Mutex<Pool>, reserved: u32, payload: Vec<u8>, limit: usize) {
    if payload.len() > limit {
        eprintln!("rabbithole renderer: dropped an oversized frame");
    } else if out.0.send(Outbound::Control(payload)).is_ok() {
        return;
    }
    lock(pool).release(reserved);
}

/// Send a frame whose base layer is tiles: the tiles the browser lacks go
/// into free slots of the tab's tile buffers (asking for another buffer when
/// they do not fit). False: nothing was sent (no room, or the message cannot
/// be queued): the caller sends the whole canvas.
#[cfg(any(target_os = "linux", target_os = "android", windows))]
fn send_tile_frame(out: &Out, ctx: &TabCtx, tab: u64, epoch: u64, frame: &Frame, video: Option<&VideoInfo>) -> bool {
    use super::tile_pool::{max_grants, Need, GRANT_BYTES};
    // (What the browser would end this process for goes out as a canvas: a window too far down a page.)
    let Some(tiles) = frame.tiles.as_ref().filter(|t| crate::gui::content::tiles::tree_valid(&t.tree)) else { return false };
    let prepared = loop {
        let need = match lock(&ctx.tiles).prepare(tiles) {
            Ok(p) => break p,
            Err(need) => need,
        };
        if need == Need::Full {
            return false;
        }
        // The tiles are not locked while we wait: the reader thread releases into them.
        let Some(link) = FD_LINK.get() else { return false };
        let Some((id, buf)) = link.alloc(tab, epoch, super::protocol::BUFFER_TILES, 0, GRANT_BYTES) else { return false };
        let mut sender = lock(&ctx.tiles);
        if sender.grants() >= max_grants() {
            out.send(&ToBrowser::FreeBuffer { tab, epoch, kind: super::protocol::BUFFER_TILES, stream: 0, buffer: id });
            return false;
        }
        sender.add_grant(id, buf);
    };
    let mut w = Writer::new();
    let len = super::protocol::write_tile_frame_message(&mut w, tab, epoch, |w| {
        write_frame_metadata(w, frame, video);
        super::codec::encode_tiles(&tiles.tree, &prepared.wire, w);
    });
    if len > super::transport::MAX_PAYLOAD - 64 {
        let mut tiles = lock(&ctx.tiles);
        tiles.rollback(prepared);
        free_tile_grants(out, &mut tiles, tab, epoch);
        return false;
    }
    let written = prepared.wire.iter().filter(|t| matches!(t.data, super::codec::WireTileData::Slot { .. })).count() * crate::gui::content::tiles::TILE_BYTES;
    let payload = w.buf;
    let sent = out.0.send(Outbound::Control(payload)).is_ok();
    let mut sender = lock(&ctx.tiles);
    if sent { sender.commit(prepared) } else { sender.rollback(prepared) }
    free_tile_grants(out, &mut sender, tab, epoch);
    if sent {
        // The copy into the slots is the frame's only copy.
        crate::gui::scrollstats::add(crate::gui::scrollstats::C::CopyBytes, written as u64);
    }
    sent
}

/// Give back the tile buffers of a hidden tab, once no frame is on its way
/// into them (the browser reads the frames sent before first), and of a tab
/// that is shown those it has to spare.
#[cfg(any(target_os = "linux", target_os = "android", windows))]
fn free_tile_grants(out: &Out, tiles: &mut super::tile_pool::TileSender, tab: u64, epoch: u64) {
    let retired = tiles.take_retired();
    let spare = if retired.is_empty() { tiles.take_spare(Instant::now()) } else { Vec::new() };
    for buffer in retired.into_iter().chain(spare) {
        out.send(&ToBrowser::FreeBuffer { tab, epoch, kind: super::protocol::BUFFER_TILES, stream: 0, buffer });
    }
}

/// The macOS form: the changed tiles are streamed as chunks into credits
/// of the browser's (one, more for a burst), and the message that names them follows in order. False:
/// nothing was sent (no credit, too many changes): the caller sends the canvas.
#[cfg(target_os = "macos")]
fn send_tile_frame(out: &Out, ctx: &TabCtx, tab: u64, epoch: u64, frame: &Frame, video: Option<&VideoInfo>) -> bool {
    // (What the browser would end this process for goes out as a canvas: a window too far down a page.)
    let Some(tiles) = frame.tiles.as_ref().filter(|t| crate::gui::content::tiles::tree_valid(&t.tree)) else { return false };
    let prepared = match lock(&ctx.tiles).prepare_chunked(tiles, &mut |bytes| ctx.tile_credits.acquire(out, tab, epoch, bytes), &mut |id| ctx.tile_credits.release(id)) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let mut w = Writer::new();
    let super::tile_pool::ChunkedPrepared { prepared, parts } = prepared;
    let credits: Vec<u32> = parts.iter().map(|(id, _)| *id).collect();
    let len = super::protocol::write_tile_frame_message(&mut w, tab, epoch, |w| {
        write_frame_metadata(w, frame, video);
        super::codec::encode_tiles(&tiles.tree, &prepared.wire, w);
    });
    if len > super::transport::MAX_PAYLOAD - 64 {
        credits.iter().for_each(|id| ctx.tile_credits.release(*id));
        lock(&ctx.tiles).rollback(prepared);
        return false;
    }
    let written = parts.iter().map(|(_, tiles)| tiles.len()).sum::<usize>() * crate::gui::content::tiles::TILE_BYTES;
    let payload = w.buf;
    // The writer emits the chunks and the message in FIFO order with the tab's other messages.
    let sent = if parts.is_empty() { out.0.send(Outbound::Control(payload)).is_ok() } else {
        let parts = parts.into_iter().map(|(buffer, tiles)| (PixelRoute { tab, epoch, kind: super::protocol::BUFFER_TILES, stream: 0, buffer }, tiles)).collect();
        out.0.send(Outbound::Tiles { parts, payload }).is_ok()
    };
    if sent {
        lock(&ctx.tiles).commit(prepared);
        crate::gui::scrollstats::add(crate::gui::scrollstats::C::CopyBytes, written as u64);
        // The credits beyond the first were for a burst: their memory goes back behind the frame.
        for id in credits.into_iter().skip(1) {
            ctx.tile_credits.forget(id);
            out.send(&ToBrowser::FreeBuffer { tab, epoch, kind: super::protocol::BUFFER_TILES, stream: 0, buffer: id });
        }
    } else {
        credits.iter().for_each(|id| ctx.tile_credits.release(*id));
        lock(&ctx.tiles).rollback(prepared);
    }
    sent
}

/// The pixels of the pieces `unders` names that the browser lacks. `sent`: those
/// it keeps, which are the ones the last frame named and these.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn send_unders(out: &Out, sent: &mut std::collections::HashSet<u64>, tab: u64, epoch: u64, unders: &[rabbithole_engine::RemoteUnder]) {
    if unders.is_empty() && sent.is_empty() { return; }
    let pieces = || unders.iter().flat_map(|u| &u.pieces);
    for piece in pieces().filter(|p| !sent.contains(&p.stamp)) {
        out.send(&ToBrowser::UnderPiece { tab, epoch, stamp: piece.stamp, pixels: piece.pixels.clone() });
    }
    *sent = pieces().map(|p| p.stamp).collect();
}

/// Reserve the frame storage before handing the result to the writer.
fn send_frame(out: &Out, ctx: &TabCtx, tab: u64, epoch: u64, mut frame: Frame) {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    send_unders(out, &mut lock(&ctx.unders), tab, epoch, &frame.unders);
    // The browser composites the video: it gets the plane with the frame and
    // the pictures through the video pump.
    // One layer at most (see `run`); the engine paints any other video.
    let video = std::mem::take(&mut frame.video).into_iter().next().and_then(|layer| ctx.video.attach(layer, out, tab, epoch));
    frame.raster_timing = None;
    if frame.tiles.is_some() {
        if send_tile_frame(out, ctx, tab, epoch, &frame, video.as_ref()) {
            return;
        }
        // No tile slots to be had (or another platform): the whole canvas, composed here.
        if frame.tiles.as_ref().is_some_and(|t| t.tree.layers.iter().any(|l| l.backdrop.is_some())) {
            crate::gui::content::note_still(tab, true);
        }
        frame = frame.flattened();
    }
    #[cfg(any(target_os = "macos", target_os = "android"))]
    let meta = {
        let meta = frame_metadata(&frame, video.as_ref());
        // Check before taking a grant. A discarded message cannot return
        // its credit to the pool. The header includes the vector length.
        const FRAME_HEADER: usize = 4 + 8 + 8 + 4 + 8 + 8;
        if meta.len() > super::transport::MAX_PAYLOAD - FRAME_HEADER { return; }
        meta
    };
    let (w, h) = (frame.canvas.width as usize, frame.canvas.height as usize);
    let placed = if w.checked_mul(h) == Some(frame.canvas.data.len()) { put_frame(ctx, out, tab, epoch, &frame.canvas.data) } else { None };
    match placed {
        Some((buffer, buffer_len)) => {
            // The copy into the shared buffer is one of the frame's copies.
            crate::gui::scrollstats::add(crate::gui::scrollstats::C::CopyBytes, buffer_len as u64);
            #[cfg(any(target_os = "linux", windows))]
            let reserved = buffer;
            #[cfg(all(test, unix))]
            let (buffer, buffer_len) = attack::on_frame(tab, buffer, buffer_len);
            #[cfg(any(target_os = "linux", windows))]
            {
                let mut w = Writer::new();
                super::protocol::write_frame_message(&mut w, tab, epoch, buffer, buffer_len as u64, |w| {
                    write_frame_metadata(w, &frame, video.as_ref());
                });
                queue_shared_frame(out, &ctx.pool, reserved, w.buf, super::transport::MAX_PAYLOAD);
            }
            #[cfg(target_os = "android")]
            out.send(&ToBrowser::Frame { tab, epoch, buffer, buffer_len: buffer_len as u64, meta });
            #[cfg(target_os = "macos")]
            {
                let msg = ToBrowser::Frame { tab, epoch, buffer, buffer_len: buffer_len as u64, meta };
                let route = PixelRoute { tab, epoch, kind: BUFFER_FRAME, stream: 0, buffer };
                // Move the existing immutable raster. The writer emits the
                // chunks and commit in FIFO order with other tab messages.
                let _ = out.0.send(Outbound::Frame { route, canvas: frame.canvas, payload: to_bytes(&msg) });
            }
        }
        #[cfg(any(target_os = "linux", target_os = "android", windows))]
        None => out.send(&ToBrowser::FromTab { tab, epoch, msg: FromContent::Frame(frame) }),
        #[cfg(target_os = "macos")]
        None => {}
    }
}

fn writer_loop(channel: Arc<Channel>, rx: Receiver<Outbound>) {
    for msg in rx {
        let payload = match msg {
            Outbound::Control(payload) => payload,
            #[cfg(target_os = "macos")]
            Outbound::Frame { route, canvas, payload } => {
                let pixels: &[u32] = &canvas.data;
                // SAFETY: the initialized u32 slice is immutable and its
                // owning canvas stays live until send_pixels returns.
                let bytes = unsafe {
                    std::slice::from_raw_parts(pixels.as_ptr().cast::<u8>(), std::mem::size_of_val(pixels))
                };
                if !send_pixels(&channel, route, bytes) { return; }
                payload
            }
            #[cfg(target_os = "macos")]
            Outbound::Tiles { parts, payload } => {
                for (route, tiles) in &parts {
                    let bytes: Vec<&[u8]> = tiles.iter().map(|t| {
                        let px = t.as_slice();
                        // SAFETY: an initialized u32 slice viewed as its bytes; the tiles are immutable and live until the send returns.
                        unsafe { std::slice::from_raw_parts(px.as_ptr().cast::<u8>(), std::mem::size_of_val(px)) }
                    }).collect();
                    if !send_pixel_parts(&channel, *route, tiles.len() * crate::gui::content::tiles::TILE_BYTES, &bytes) { return; }
                }
                payload
            }
        };
        if payload.len() > super::transport::MAX_PAYLOAD {
            // Inline frames can exceed the channel limit. RPCs are checked
            // before enqueueing, so dropping a frame cannot orphan a waiter.
            eprintln!("rabbithole renderer: dropped an oversized message");
            continue;
        }
        if channel.send(KIND_TO_BROWSER, &payload, &[]).is_err() {
            channel.shutdown();
            return;
        }
    }
}

/// Reports busy transitions of every tab, sampled, and once more a task that
/// has gone on for `HANG_AFTER`: the browser then wakes its UI. While no tab
/// runs a task the thread sleeps.
fn busy_loop(proc: Arc<Proc>) {
    const SAMPLE: Duration = Duration::from_millis(100);
    let sleeper = &crate::gui::content::hang::RENDERER;
    sleeper.register();
    #[cfg(target_os = "android")]
    let mut last_trim = None;
    loop {
        sleeper.before_look();
        let mut running = false;
        let tabs: Vec<_> = lock(&proc.tabs).iter().map(|(k, v)| (*k, v.clone())).collect();
        #[cfg(target_os = "android")]
        if !tabs.is_empty() && pressure::take(&mut last_trim) {
            log::info!("isolated service memory warning");
            for ((tab, epoch), _) in &tabs {
                proc.to_tab(*tab, *epoch, ToContent::TrimMemory);
            }
        }
        for ((tab, epoch), ctx) in tabs {
            let now = ctx.busy.load(Ordering::SeqCst);
            running |= now != 0;
            let changed = ctx.last_busy.swap(now, Ordering::Relaxed) != now;
            let hangs = crate::gui::content::hang::hangs(now) && ctx.last_hang.swap(now, Ordering::Relaxed) != now;
            if changed || hangs {
                let since_ms_ago = (now != 0).then(|| now_ms().saturating_sub(now));
                proc.out.send(&ToBrowser::Busy { tab, epoch, since_ms_ago });
            }
        }
        if !running {
            #[cfg(target_os = "android")]
            let limit = pressure::due(last_trim);
            #[cfg(not(target_os = "android"))]
            let limit = None;
            sleeper.sleep(limit);
        }
        // The task that ended the sleep has just begun, and most are over
        // before a sample is due.
        sleeper.pause(SAMPLE);
    }
}

/// Exit code of a renderer that could not enter its sandbox.
pub const EXIT_SANDBOX: i32 = 4;

/// Warm up on the main thread right after `Hello`. Windows renderers verify
/// the restrictions applied at process creation. Linux and macOS renderers
/// enter the sandbox here unless explicitly disabled with `RH_SANDBOX=0`.
/// On failure the renderer exits before starting a tab.
fn warm_up_and_sandbox(out: &Out) -> Result<(), i32> {
    // System fonts need nothing here: the browser sends its catalog after
    // `Hello` and font files arrive as descriptors when a face is first used.
    // The local time zone and the zone name table.
    rabbithole_js::builtins::intl::preload_time_zones();
    // The operating system RNG needs no file handles inside the sandbox.
    #[cfg(windows)]
    let layers = super::child::check_sandbox().map_err(|e| {
        eprintln!("rabbithole renderer: invalid Windows sandbox: {e}");
        EXIT_SANDBOX
    })?;
    // Android has already entered the isolated service. Only the internal
    // service can take this path, after the Binder and OS permission checks.
    #[cfg(target_os = "android")]
    let layers = vec![super::child::SANDBOX.to_owned()];
    #[cfg(all(unix, not(target_os = "android")))]
    let layers = match rabbithole_sandbox::enter_renderer_sandbox() {
        Ok(rabbithole_sandbox::Status::Applied { layers }) => {
            layers.into_iter().map(str::to_string).collect()
        }
        Ok(rabbithole_sandbox::Status::Disabled(why)) => {
            eprintln!("rabbithole renderer: running WITHOUT the sandbox ({why})");
            Vec::new()
        }
        Ok(rabbithole_sandbox::Status::Unsupported) => {
            eprintln!("rabbithole renderer: no sandbox on this platform");
            Vec::new()
        }
        Err(e) => {
            eprintln!("rabbithole renderer: could not enter the sandbox: {e}");
            return Err(EXIT_SANDBOX);
        }
    };
    // Only the renderer that passed the Windows sandbox check can opt in.
    #[cfg(all(windows, feature = "lab-h264"))]
    if std::env::var("RH_H264_LAB").as_deref() == Ok("1") {
        rabbithole_media::video::enable_renderer_lab();
    }
    out.send(&ToBrowser::Sandbox { layers });
    Ok(())
}

/// The writer and busy threads (after the sandbox, see `run`).
fn start_threads(proc: &Arc<Proc>, channel: &Arc<Channel>, rx: Receiver<Outbound>) -> Result<(), i32> {
    let channel = channel.clone();
    if std::thread::Builder::new().name("rabbithole-ipc-write".into()).spawn(move || writer_loop(channel, rx)).is_err() {
        return Err(2);
    }
    let proc = proc.clone();
    let _ = std::thread::Builder::new().name("rabbithole-busy".into()).spawn(move || busy_loop(proc));
    Ok(())
}

/// Entry point of `rabbithole --renderer`.
#[cfg(not(target_os = "android"))]
pub fn main() -> ExitCode {
    ExitCode::from(run() as u8)
}

/// Runs the renderer until the browser closes the channel; the exit code.
pub fn run(#[cfg(target_os = "android")] socket: Channel) -> i32 {
    #[cfg(target_os = "android")]
    if crate::lab::isolated_browser() {
        rabbithole_engine::script::disable_avc_in_isolated_renderer();
    }
    crate::gui::scrollstats::content_process();
    #[cfg(target_os = "android")]
    let channel = socket;
    #[cfg(not(target_os = "android"))]
    let channel = match channel_from_inherited_fd() {
        Ok(channel) => channel,
        Err(e) => {
            eprintln!("rabbithole renderer: no channel to the browser: {e}");
            return 2;
        }
    };
    let first = match read_message(&channel) {
        Ok(Some(message)) => message,
        Ok(None) => return 0,
        Err(code) => return code,
    };
    // The protected script parser is a desktop process type. An Android
    // isolated service is always a renderer.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if first.kind == super::orb_parser::START {
        return super::orb_parser::run(channel, first);
    }
    // Renderers keep no disk cache (the browser owns it, and runs every request):
    // set before any Fetcher or renderer worker exists.
    std::env::set_var("RH_DISK_CACHE", "0");
    // The renderer protocol carries one video layer per frame: without the
    // video fast path only a lone video becomes a layer and the others are
    // painted into the page, as before every video had its own layer.
    std::env::set_var("RH_MEDIA_FAST", "0");
    let channel = Arc::new(channel);
    let (tx, rx) = queue();
    let out = Out(tx, #[cfg(target_os = "macos")] channel.clone());
    let proc = Arc::new(Proc {
        out: out.clone(),
        rpc: Arc::new(Rpc { out: out.clone(), next: AtomicU64::new(0), waiting: Mutex::new(Some(HashMap::new())), cookie_changes: AtomicU64::new(0), cookie_read: Mutex::new(None) }),
        net: Arc::new(Net::new(out.clone())),
        tabs: Mutex::new(HashMap::new()),
        base: OnceLock::new(),
    });
    // The writer and busy threads start only after the sandbox is entered
    // (below, on `Hello`), so that the whole process is covered even where a
    // Landlock domain only reaches threads created after it. Until then
    // messages for the browser wait in the queue.
    let _reader = RpcReader(&proc.rpc);
    let mut pending_threads = Some(rx);
    let mut first = Some(first);
    loop {
        let message = match first.take() {
            Some(message) => message,
            None => match read_message(&channel) {
                Ok(Some(message)) => message,
                Ok(None) => return 0,
                Err(code) => return code,
            }
        };
        if message.kind != KIND_TO_RENDERER {
            eprintln!("rabbithole renderer: unexpected message kind {}", message.kind);
            return 3;
        }
        let decoded: ToRenderer = match from_bytes(&message.payload) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("rabbithole renderer: bad message: {e}");
                return 3;
            }
        };
        #[cfg(target_os = "android")]
        if pending_threads.is_some() != matches!(&decoded, ToRenderer::Hello { .. })
            || message.fds.len() > usize::from(matches!(&decoded, ToRenderer::Granted { .. }))
        {
            log::error!("Invalid Android renderer handshake or descriptor count");
            return 3;
        }
        match decoded {
            ToRenderer::Hello { filter_lists, private, #[cfg(target_os = "android")] avc, #[cfg(target_os = "android")] media_stats, #[cfg(target_os = "android")] webgl_gpu } => {
                // Only the first `Hello` counts: the sandbox is entered once.
                if let Some(rx) = pending_threads.take() {
                    #[cfg(target_os = "android")]
                    rabbithole_engine::script::perf::set_stats_enabled(media_stats);
                    proc.hello(filter_lists, private);
                    #[cfg(target_os = "android")]
                    if webgl_gpu {
                        super::gpu_process::allow();
                    }
                    // H.264 is decoded by the browser; `avc` is its capability.
                    #[cfg(target_os = "android")]
                    if crate::lab::isolated_browser() {
                        let out = proc.out.clone();
                        super::avc::install(Arc::new(move |m: &ToBrowser| out.send(m)), avc);
                    }
                    if let Err(code) = warm_up_and_sandbox(&proc.out) {
                        return code;
                    }
                    if let Err(code) = start_threads(&proc, &channel, rx) {
                        return code;
                    }
                    #[cfg(all(test, unix))]
                    self_check::run(&proc.out);
                }
            }
            ToRenderer::StartTab { tab, epoch, settings, view, system_fonts, console_to_stderr, window, site, embedding } => {
                proc.start_tab(tab, epoch, ContentConfigParts { settings, view, system_fonts, console_to_stderr, window, site, embedding });
            }
            ToRenderer::ToTab { tab, epoch, msg } => proc.to_tab(tab, epoch, msg),
            ToRenderer::Release { tab, epoch, buffer } => {
                if let Some(ctx) = lock(&proc.tabs).get(&(tab, epoch)) {
                    #[cfg(target_os = "macos")]
                    ctx.tile_credits.release(buffer);
                    #[cfg(any(target_os = "linux", windows))]
                    lock(&ctx.pool).release(buffer);
                    #[cfg(target_os = "android")]
                    {
                        let mut pool = lock(&ctx.pool);
                        if pool.release(buffer) {
                            proc.out.send(&ToBrowser::FreeBuffer { tab, epoch, kind: BUFFER_FRAME, stream: 0, buffer });
                        }
                    }
                    #[cfg(target_os = "macos")]
                    ctx.frame_credits.release(buffer);
                }
            }
            ToRenderer::ReleaseTiles { tab, epoch, buffer, slots } => {
                #[cfg(not(target_os = "macos"))]
                if let Some(ctx) = lock(&proc.tabs).get(&(tab, epoch)) {
                    lock(&ctx.tiles).release(buffer, &slots);
                }
                #[cfg(target_os = "macos")]
                let _ = (tab, epoch, buffer, slots);
            }
            ToRenderer::ResyncTiles { tab, epoch } => {
                if let Some(ctx) = lock(&proc.tabs).get(&(tab, epoch)) {
                    lock(&ctx.tiles).resync();
                }
            }
            ToRenderer::Granted { id, buffer } => {
                // A descriptor is attached when granted; any other is closed with the message.
                if let Some(link) = FD_LINK.get() {
                    link.granted(id, buffer, message.fds.into_iter().next());
                }
            }
            ToRenderer::FontCatalog { faces } => install_font_catalog(faces),
            ToRenderer::StatsRequest { seq, want_memory } => stats_request(&proc.out, seq, want_memory),
            ToRenderer::VideoRelease { tab, epoch, stream, buffer } => {
                let ctx = lock(&proc.tabs).get(&(tab, epoch)).cloned();
                if let Some(ctx) = ctx {
                    ctx.video.release(stream, buffer);
                }
            }
            other => deliver(&proc.rpc, &proc.net, other),
        }
    }
}

/// The performance overlay's request: handed to a helper thread (started by
/// the first request; reading `smaps` of a big process is slow, so the reader
/// never does it) with at most one request waiting. A request that finds the
/// helper busy is dropped: the browser's next one replaces it.
fn stats_request(out: &Out, seq: u32, want_memory: bool) {
    static HELPER: OnceLock<Option<std::sync::mpsc::SyncSender<(u32, bool)>>> = OnceLock::new();
    let helper = HELPER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(u32, bool)>(1);
        let out = out.clone();
        std::thread::Builder::new().name("rabbithole-stats".into()).spawn(move || {
            while let Ok((seq, want_memory)) = rx.recv() {
                let r = crate::gui::perfstat::read_self(want_memory);
                let (memory_kb, memory_is_rss) = match r.mem_kb {
                    Some((kb, kind)) => (Some(kb), kind == crate::gui::perfstat::MemKind::Rss),
                    None => (None, false),
                };
                out.send(&ToBrowser::Stats { seq, at_ms: r.at_ms, cpu_ms: r.cpu_ms, memory_kb, memory_is_rss, read_us: r.read_us });
            }
        }).ok().map(|_| tx)
    });
    if let Some(tx) = helper {
        let _ = tx.try_send((seq, want_memory));
    }
}

fn read_message(channel: &Channel) -> Result<Option<super::transport::Message>, i32> {
    channel.recv().map_err(|error| {
        eprintln!("rabbithole renderer: channel error: {error}");
        3
    })
}

/// Hand the browser's answers (to calls and to network streams) to whoever
/// waits for them. Never blocks: this runs on the reader thread.
fn deliver(rpc: &Rpc, net: &Net, msg: ToRenderer) {
    match msg {
        ToRenderer::Reply { id, payload } => rpc.reply(id, payload),
        ToRenderer::CookiesChanged => rpc.cookies_changed(),
        ToRenderer::NetHead { id, result } => net.on_head(id, result),
        ToRenderer::NetData { id, chunk } => net.on_data(id, chunk),
        ToRenderer::NetEnd { id, error } => net.on_end(id, error),
        ToRenderer::RedirectCheck { id, url } => net.on_redirect_check(id, url),
        ToRenderer::WsOpen { id, result } => net.on_ws_open(id, result),
        ToRenderer::WsData { id, bytes } => net.on_ws_data(id, bytes),
        ToRenderer::WsClose { id } => net.on_ws_close(id),
        // Tab messages are not for this function.
        ToRenderer::AudioCredit { stream, frames, latency_s } => {
            if let Some(link) = AUDIO_LINK.get() {
                link.credit(stream, frames, latency_s);
            }
        }
        // Answers of the browser's H.264 decoders (isolated Android renderer).
        ToRenderer::Avc(reply) => {
            #[cfg(target_os = "android")]
            super::avc::deliver(reply);
            #[cfg(not(target_os = "android"))]
            let _ = reply;
        }
        ToRenderer::Hello { .. }
        | ToRenderer::StartTab { .. }
        | ToRenderer::ToTab { .. }
        | ToRenderer::Release { .. }
        | ToRenderer::ReleaseTiles { .. }
        | ToRenderer::ResyncTiles { .. }
        | ToRenderer::VideoRelease { .. }
        | ToRenderer::Granted { .. }
        | ToRenderer::FontCatalog { .. }
        | ToRenderer::StatsRequest { .. } => {}
    }
}

/// The renderer half of a connection, for tests that run the real renderer
/// network code against a browser-side process in this process: its
/// writer and reader threads, and the shared call and stream state.
#[cfg(test)]
pub(super) fn connect_for_tests(channel: Arc<Channel>) -> (Arc<Net>, Arc<Rpc>) {
    let (tx, rx) = queue();
    let out = Out(tx, #[cfg(target_os = "macos")] channel.clone());
    let rpc = Arc::new(Rpc { out: out.clone(), next: AtomicU64::new(0), waiting: Mutex::new(Some(HashMap::new())), cookie_changes: AtomicU64::new(0), cookie_read: Mutex::new(None) });
    let net = Arc::new(Net::new(out));
    {
        let channel = channel.clone();
        std::thread::spawn(move || writer_loop(channel, rx));
    }
    {
        let (rpc, net) = (rpc.clone(), net.clone());
        std::thread::spawn(move || {
            let _reader = RpcReader(&rpc);
            while let Ok(Some(message)) = channel.recv() {
                if let Ok(msg) = from_bytes::<ToRenderer>(&message.payload) {
                    deliver(&rpc, &net, msg);
                }
            }
        });
    }
    (net, rpc)
}

/// A fetcher that, like a renderer's, reaches the outside only through the browser.
#[cfg(test)]
pub(super) fn browser_fetcher_for_tests(net: &Arc<Net>, rpc: &Arc<Rpc>) -> rabbithole_engine::net::Fetcher {
    let mut fetcher = rabbithole_engine::net::Fetcher::isolated();
    fetcher.timeout = Duration::from_secs(10);
    use_browser(&mut fetcher, net, rpc);
    fetcher
}

/// Like [`browser_fetcher_for_tests`], for requests of tab (`tab`, `epoch`).
#[cfg(test)]
pub(super) fn tab_fetcher_for_tests(net: &Arc<Net>, rpc: &Arc<Rpc>, tab: u64, epoch: u64) -> rabbithole_engine::net::Fetcher {
    let mut fetcher = browser_fetcher_for_tests(net, rpc);
    fetcher.network_broker = Some(Arc::new(RemoteNetworkBroker { restrictions: Default::default(), net: net.clone(), rpc: rpc.clone(), tab: Some((tab, epoch)) }));
    fetcher
}

/// The renderer's storage broker over `rpc`, for tests.
#[cfg(test)]
pub(super) fn storage_for_tests(rpc: &Arc<Rpc>) -> Arc<dyn StorageBroker> {
    Arc::new(RemoteStorageBroker(rpc.clone()))
}

fn queue() -> (Sender<Outbound>, Receiver<Outbound>) {
    channel()
}

/// Hostile renderer behaviours for the shared memory tests (`RH_TEST_SHM_ATTACK`):
/// - `truncate`: on Linux try to resize the first granted buffer, on macOS
///   report whether a descriptor arrived with the first frame credit;
/// - `unknown_id`: announce frames in a buffer id that was never granted;
/// - `huge_len`: announce a length beyond the granted buffer;
/// - `other_tab`: announce a frame in a buffer granted to another tab.
#[cfg(all(test, unix))]
mod attack {
    use super::*;
    #[cfg(target_os = "linux")]
    use std::os::fd::AsRawFd;
    use std::sync::atomic::AtomicBool;

    static GRANTS: Mutex<Vec<(u64, u32)>> = Mutex::new(Vec::new());
    static REPORTED: AtomicBool = AtomicBool::new(false);

    fn mode() -> String {
        std::env::var("RH_TEST_SHM_ATTACK").unwrap_or_default()
    }

    /// `ftruncate` is not in the Linux allowlist (nothing in a renderer needs it),
    /// so under `RH_SANDBOX_STRICT=1` the attempt would kill the process: skip
    /// it (the seal and the plain `EPERM` are covered by the other tests).
    #[cfg(target_os = "linux")]
    fn strict_seccomp() -> bool {
        cfg!(target_os = "linux") && std::env::var("RH_SANDBOX_STRICT").as_deref() == Ok("1")
    }

    #[cfg(target_os = "macos")]
    pub(super) fn on_credit(out: &Out, tab: u64, id: u32, len: usize, has_fd: bool) {
        lock(&GRANTS).push((tab, id));
        if mode() == "truncate" && !REPORTED.swap(true, Ordering::SeqCst) {
            out.send(&ToBrowser::TestReport { lines: vec![format!("granted_len={len}"), format!("granted_fd={has_fd}")] });
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn on_granted(out: &Out, tab: u64, _epoch: u64, id: u32, buf: &SharedBuffer) {
        lock(&GRANTS).push((tab, id));
        if mode() != "truncate" || REPORTED.swap(true, Ordering::SeqCst) {
            return;
        }
        let len = buf.len();
        let mut lines = vec![format!("granted_len={len}")];
        for (name, size) in [("0", 0), ("4096", 4096), ("minus4", len - 4), ("same", len), ("plus", len + 4096)] {
            // SAFETY: valid descriptor of the buffer we were granted.
            let r = if strict_seccomp() { -1 } else { unsafe { libc::ftruncate(buf.fd().as_raw_fd(), size as libc::off_t) } };
            lines.push(if r == 0 { format!("trunc{name}=ok") } else { format!("trunc{name}=err:{}", io::Error::last_os_error().raw_os_error().unwrap_or(-1)) });
        }
        out.send(&ToBrowser::TestReport { lines });
    }

    pub(super) fn on_frame(tab: u64, buffer: u32, len: usize) -> (u32, usize) {
        match mode().as_str() {
            "unknown_id" => (0x7fff_fff0, len),
            "huge_len" => (buffer, len + 4096),
            "other_tab" => match lock(&GRANTS).iter().find(|(t, _)| *t != tab) {
                Some((_, id)) => (*id, len),
                None => (buffer, len),
            },
            _ => (buffer, len),
        }
    }
}

/// Checks that only test builds run in a renderer (the tests start renderers
/// from the test binary), reported to the browser as `TestReport` lines
/// `name=ok` or `name=err:<kind>`.
#[cfg(all(test, unix))]
mod self_check {
    use super::*;

    fn outcome<T>(name: &str, r: io::Result<T>) -> String {
        match r {
            Ok(_) => format!("{name}=ok"),
            Err(e) => format!("{name}=err:{:?}", e.kind()),
        }
    }

    /// What the renderer used to do for its own buffers: the browser creates
    /// them now, so the sandbox must refuse (`memfd_create` on Linux,
    /// `shm_open` with the old `/rh.` prefix on macOS).
    fn create_shared_memory() -> io::Result<()> {
        // SAFETY: NUL-terminated names; a descriptor that is created is closed at once.
        unsafe {
            #[cfg(target_os = "linux")]
            let fd = libc::memfd_create(b"rh-selftest\0".as_ptr() as *const libc::c_char, libc::MFD_CLOEXEC);
            #[cfg(not(target_os = "linux"))]
            let fd = {
                let name = format!("/rh.s.{}\0", std::process::id());
                let fd = libc::shm_open(name.as_ptr() as *const libc::c_char, libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600);
                if fd >= 0 {
                    libc::shm_unlink(name.as_ptr() as *const libc::c_char);
                }
                fd
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            libc::close(fd);
        }
        Ok(())
    }

    pub(super) fn run(out: &Out) {
        // `RH_IPC_PROBE_ADDR`: a connect through the engine's own transport,
        // which `forbid_direct_network` must refuse (a path that bypasses the
        // broker), reported as `probe=...`.
        if let Ok(addr) = std::env::var("RH_IPC_PROBE_ADDR") {
            let out = out.clone();
            std::thread::spawn(move || {
                let (host, port) = addr.rsplit_once(':').unwrap();
                let result = match rabbithole_engine::net::transport::tcp_connect(host, port.parse().unwrap(), Duration::from_secs(2)) {
                    Ok(_) => "probe=connected".to_string(),
                    Err(e) => format!("probe=refused:{:?}", e.kind()),
                };
                out.send(&ToBrowser::TestReport { lines: vec![result] });
            });
        }
        // `RH_RENDERER_SELFTEST=1`: after the sandbox is entered, try what a
        // compromised renderer would: raw file, directory, TCP, UDP and
        // process operations that bypass every broker. All must fail.
        if std::env::var("RH_RENDERER_SELFTEST").as_deref() == Ok("1") {
            let file = std::env::var("RH_RENDERER_SELFTEST_FILE").unwrap_or_default();
            let addr = std::env::var("RH_RENDERER_SELFTEST_ADDR").unwrap_or_default();
            let mut lines = vec![
                outcome("file_open", std::fs::File::open(&file)),
                outcome("file_read", std::fs::read(&file)),
                outcome("file_create", std::fs::File::create(format!("{file}.new"))),
                outcome("read_dir", std::fs::read_dir("/").map(|_| ())),
                outcome("urandom", std::fs::File::open("/dev/urandom")),
                outcome("tcp_connect", addr.parse().map_err(io::Error::other).and_then(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_secs(2)))),
                outcome("udp_bind", std::net::UdpSocket::bind("127.0.0.1:0")),
                outcome("spawn", std::process::Command::new("/bin/sh").args(["-c", "true"]).spawn()),
                outcome("shm_create", create_shared_memory()),
            ];
            // A system font path must not open directly either (fonts come as descriptors).
            if let Ok(font) = std::env::var("RH_RENDERER_SELFTEST_FONT") {
                lines.push(outcome("font_open", std::fs::File::open(font)));
            }
            // What must keep working without the file system.
            let mut random = [0u8; 16];
            lines.push(outcome("random_bytes", rabbithole_engine::scripting::fill_random(&mut random)));
            out.send(&ToBrowser::TestReport { lines });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_websocket_waiting_for_permission_cancels_the_browser_handshake() {
        use rabbithole_engine::net::{Initiator, WebSocket, WsEvent};
        let (browser, end) = Channel::pair().unwrap();
        let (net, rpc) = connect_for_tests(Arc::new(end));
        let mut fetcher = tab_fetcher_for_tests(&net, &rpc, 10, 7);
        let blocked = NetworkRestrictions { deny_local: false, deny_loopback: true };
        fetcher.restrict_local_network(blocked);
        let target = Url::parse_absolute("ws://device.local/").unwrap();
        let page = Url::parse_absolute("https://page.test/").unwrap();
        let ws = WebSocket::connect(&fetcher, &target, &[], &Initiator::of(&page), None).unwrap();
        let read = || from_bytes::<ToBrowser>(&browser.recv().unwrap().unwrap().payload).unwrap();
        let ToBrowser::NetTab { id, tab: 10, epoch: 7, restrictions } = read() else { panic!("missing owner") };
        assert_eq!(restrictions, blocked);
        assert!(matches!(read(), ToBrowser::WsConnect { id: opening, .. } if opening == id));
        ws.close(None, "").unwrap();
        let limit = Duration::from_secs(5);
        assert!(matches!(ws.next_event(limit), Some(WsEvent::Error(_))));
        assert!(matches!(ws.next_event(limit), Some(WsEvent::Close { code: 1006, .. })));
        assert!(matches!(read(), ToBrowser::WsClose { id: closed } if closed == id));
        assert!(lock(&net.sockets).is_empty());
        browser.shutdown();
    }

    #[test]
    fn indexed_db_calls_wake_on_disconnect() {
        let (browser, end) = Channel::pair().unwrap();
        let (_net, rpc) = connect_for_tests(Arc::new(end));
        let storage = storage_for_tests(&rpc);
        let (tx, rx) = channel();
        let caller = std::thread::spawn(move || {
            for _ in 0..2 {
                let result = storage.idb_change("o", "d", 0, rabbithole_engine::IdbChange::Check);
                tx.send(result.is_err()).unwrap();
            }
        });
        // The first call is in flight. The second begins after disconnection.
        assert!(browser.recv().unwrap().is_some());
        browser.shutdown();
        for _ in 0..2 {
            assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap());
        }
        caller.join().unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_late_frame_credit_is_returned_before_a_retry() {
        let (channel_end, _other) = Channel::pair().unwrap();
        let (out, rx) = channel();
        let link = FdLink {
            out: Out(out, Arc::new(channel_end)),
            next: AtomicU64::new(1),
            waiting: Mutex::new(HashMap::new()),
        };
        let (tx, _) = sync_channel(1);
        let free = Some((1, 2, BUFFER_FRAME, 0));
        lock(&link.waiting).insert(1, FdWaiter { tx, abandoned: true, free });
        assert_eq!(link.credit(1, 2, BUFFER_FRAME, 0, 4096), None);
        assert!(rx.try_recv().is_err());
        link.granted(1, 4, None);
        std::thread::scope(|scope| {
            let retry = scope.spawn(|| link.credit(1, 2, BUFFER_FRAME, 0, 4096));
            let next = || {
                let Outbound::Control(data) = rx.recv_timeout(FD_TIMEOUT).unwrap() else { panic!("expected control") };
                from_bytes::<ToBrowser>(&data).unwrap()
            };
            assert!(matches!(next(), ToBrowser::FreeBuffer { tab: 1, epoch: 2, kind: BUFFER_FRAME, stream: 0, buffer: 4 }));
            let ToBrowser::AllocBuffer { id, .. } = next() else { panic!("expected a new frame request") };
            link.granted(id, 5, None);
            assert_eq!(retry.join().unwrap(), Some(5));
        });
    }

    /// A buffer as the browser grants it: sized and mapped read-write.
    fn granted(len: usize) -> SharedBuffer {
        let browser = SharedBuffer::create_for_peer(len).unwrap();
        SharedBuffer::map_readwrite(browser.fd().try_clone_to_owned().unwrap(), len).unwrap()
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn discarded_shared_frames_return_their_slot_and_exact_fits_wait_for_release() {
        let (tx, rx) = channel();
        let out = Out(tx);
        let pool = Mutex::new(Pool::default());
        lock(&pool).add(7, granted(16));
        let reserve = || {
            let (id, len) = lock(&pool).put(&[1, 2, 3, 4]).expect("slot must be available");
            assert_eq!((id, len), (7, 16));
            let mut w = Writer::new();
            super::super::protocol::write_frame_message(&mut w, 2, 3, id, len as u64, |w| w.bytes(&[9, 8, 7]));
            (id, w.buf)
        };
        // Use the entire encoded message as the boundary, including the
        // envelope and its length field. No large raster is needed.
        let (id, payload) = reserve();
        let limit = payload.len();
        assert_eq!(limit, 4 + 8 + 8 + 4 + 8 + 8 + 3);
        queue_shared_frame(&out, &pool, id, payload, limit - 1);
        assert!(rx.try_recv().is_err());
        let (id, payload) = reserve();
        queue_shared_frame(&out, &pool, id, payload, limit);
        let Outbound::Control(sent) = rx.try_recv().unwrap();
        let decoded = from_bytes::<ToBrowser>(&sent).unwrap();
        assert!(matches!(decoded, ToBrowser::Frame { tab: 2, epoch: 3, buffer: 7, buffer_len: 16, meta } if meta == [9, 8, 7]));
        assert!(lock(&pool).put(&[0; 4]).is_none());
        lock(&pool).release(id);

        drop(rx);
        let (id, payload) = reserve();
        queue_shared_frame(&out, &pool, id, payload, limit);
        assert_eq!(lock(&pool).trim(128), vec![7]);
    }

    #[test]
    fn pool_reuses_replaces_and_limits_buffers() {
        let mut pool = Pool::default();
        let a = vec![1u32; 100];
        assert!(pool.put(&a).is_none(), "no buffer yet: the caller asks the browser for one");
        assert!(pool.trim(400).is_empty());
        let mut ids = Vec::new();
        for id in 1..=3u32 {
            assert!(pool.has_room());
            pool.add(id, granted(400));
            let (got, len) = pool.put(&a).unwrap();
            assert_eq!((got, len), (id, 400));
            ids.push(got);
        }
        assert!(!pool.has_room());
        assert!(pool.put(&a).is_none(), "all three busy: inline fallback");
        pool.release(ids[1]);
        let (again, _) = pool.put(&a).unwrap();
        assert_eq!(again, ids[1], "a released buffer is reused");
        // A much larger frame drops the free buffers that no longer fit (and says which).
        pool.release(ids[0]);
        pool.release(ids[2]);
        let big = vec![2u32; 1000];
        let mut gone = pool.trim(4000);
        gone.sort();
        assert_eq!(gone, vec![ids[0], ids[2]]);
        assert!(pool.put(&big).is_none());
        pool.add(9, granted(4000));
        let (big_id, big_len) = pool.put(&big).unwrap();
        assert_eq!((big_id, big_len), (9, 4000));
        assert!(pool.slots.len() <= MAX_BUFFERS);
    }

    #[test]
    fn trim_retires_idle_displayed_and_pending_grants() {
        let mut pool = Pool::default();
        let pixels = [0u32; 100];
        pool.add(1, granted(400));
        assert_eq!(pool.put(&pixels), Some((1, 400)));
        pool.add(2, granted(400));
        assert_eq!(pool.put(&pixels), Some((2, 400)));

        assert!(pool.begin_allocation());
        assert!(!pool.release(2));
        assert_eq!(pool.trim_memory(), vec![2]);
        assert!(pool.trim_memory().is_empty());
        // The outstanding allocation can still deliver its frame.
        pool.add(3, granted(400));
        assert_eq!(pool.put(&pixels), Some((3, 400)));

        // A fresh allocation after the trim stays reusable, even while
        // both pre-trim frames are still waiting for their releases.
        assert!(pool.begin_allocation());
        pool.add(4, granted(400));
        assert_eq!(pool.put(&pixels), Some((4, 400)));
        assert!(!pool.release(4));
        assert!(pool.release(1));
        assert!(pool.release(3));
        assert!(!pool.release(3));
        assert_eq!(pool.put(&pixels), Some((4, 400)));
    }

    #[test]
    fn smaller_frame_in_a_reused_grant_reports_its_transport_length() {
        let mut pool = Pool::default();
        pool.add(1, granted(800));
        assert_eq!(pool.put(&[1u32; 200]), Some((1, 800)));
        assert!(!pool.release(1));
        let len = if cfg!(target_os = "android") { 400 } else { 800 };
        assert_eq!(pool.put(&[2u32; 100]), Some((1, len)));
        assert_eq!(pool.slots[0].buf.len(), 800);
    }

    /// Prints numbers only: the CPU-side cost of handing one 1080p picture
    /// to the browser (a copy into a reused shared buffer). Run with `--nocapture`.
    #[test]
    fn timing_video_picture_copy() {
        let (w, h) = (1920usize, 1080usize);
        let rgba: Vec<u8> = (0..w * h * 4).map(|i| i as u8).collect();
        let mut buf = SharedBuffer::create(rgba.len()).unwrap();
        buf.as_mut_bytes().copy_from_slice(&rgba);
        const N: usize = 200;
        let t0 = std::time::Instant::now();
        for _ in 0..N {
            buf.as_mut_bytes().copy_from_slice(&rgba);
        }
        let each = t0.elapsed() / N as u32;
        println!("TIMING video picture copy 1920x1080 RGBA ({} bytes) into a shared buffer: {each:?} each over {N}", rgba.len());
        assert!(each < Duration::from_millis(100));
    }
}
