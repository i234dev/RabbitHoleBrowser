//! The renderer process (`rabbithole --renderer`): hosts content workers for
//! tabs the browser starts in it and talks to the browser over the inherited
//! channel (fd 3). See docs/multiprocess.md.
//!
//! Threads: the main thread reads the channel and starts workers; one writer
//! thread drains an mpsc queue into the channel (workers never block on the
//! socket); a sampler thread reports busy transitions; each tab has its
//! worker thread, exactly as in the single-process browser. Calls that need
//! an answer from the browser (window operations, cookies) block only the
//! calling thread.

use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use rabbithole_engine::net::{CookieBroker, CookieContext, Fetcher, Request, Url};
use rabbithole_engine::script::{WindowHost, WindowInfo, WindowOpenRequest};
use rabbithole_engine::{Loader, LocalStorage};

use super::child::channel_from_inherited_fd;
use super::codec::encode_frame;
use super::protocol::{RpcCall, RpcReply, ToBrowser, ToRenderer, KIND_TO_BROWSER, KIND_TO_RENDERER};
use super::shm::SharedBuffer;
use super::transport::Channel;
use super::wire::{from_bytes, to_bytes, Writer};
use crate::gui::browsing_context::{BlankOrigin, ContextBackend, WindowBinding};
use crate::gui::content::{now_ms, spawn_worker_thread, ContentConfig, DownloadHook, Frame, FromContent, Inbox, Sink, ToContent};

/// Most shared buffers per tab.
const MAX_BUFFERS: usize = 3;
/// How long a worker waits for the browser to answer a call.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// One channel message waiting for the writer thread.
struct Outbound {
    payload: Vec<u8>,
    fd: Option<OwnedFd>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Queue of messages to the browser.
#[derive(Clone)]
struct Out(Sender<Outbound>);

impl Out {
    fn send(&self, msg: &ToBrowser) {
        let _ = self.0.send(Outbound { payload: to_bytes(msg), fd: None });
    }
}

// ------------------------------------------------------------------- calls

/// Calls to the browser: blocking (with an answer) or not.
struct Rpc {
    out: Out,
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, SyncSender<RpcReply>>>,
}

impl Rpc {
    /// Run `call` in the browser and wait for the answer (`None` when the
    /// browser does not answer in time).
    fn call(&self, tab: u64, epoch: u64, call: RpcCall) -> RpcReply {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = sync_channel(1);
        lock(&self.waiting).insert(id, tx);
        self.out.send(&ToBrowser::Call { id, tab, epoch, call });
        let reply = rx.recv_timeout(CALL_TIMEOUT).unwrap_or(RpcReply::None);
        lock(&self.waiting).remove(&id);
        reply
    }

    /// Run `call` in the browser without waiting. Calls are processed in
    /// order, so a later blocking call sees its effect.
    fn notify(&self, tab: u64, epoch: u64, call: RpcCall) {
        self.out.send(&ToBrowser::Call { id: 0, tab, epoch, call });
    }

    fn reply(&self, id: u64, payload: RpcReply) {
        if let Some(tx) = lock(&self.waiting).remove(&id) {
            let _ = tx.try_send(payload);
        }
    }
}

/// `document.cookie` and request cookies live in the browser.
struct RemoteCookieBroker(Arc<Rpc>);

impl CookieBroker for RemoteCookieBroker {
    fn request_header(&self, url: &Url, ctx: &CookieContext) -> Option<String> {
        match self.0.call(0, 0, RpcCall::CookieRequestHeader { url: url.clone(), ctx: ctx.clone() }) {
            RpcReply::Text(text) => text,
            _ => None,
        }
    }
    fn store_response_cookies(&self, url: &Url, ctx: &CookieContext, set_cookie_values: &[String]) {
        self.0.notify(0, 0, RpcCall::CookieStoreResponse { url: url.clone(), ctx: ctx.clone(), values: set_cookie_values.to_vec() });
    }
    fn script_cookies(&self, url: &Url) -> String {
        match self.0.call(0, 0, RpcCall::CookieScript { url: url.clone() }) {
            RpcReply::Text(Some(text)) => text,
            _ => String::new(),
        }
    }
    fn store_script_cookie(&self, url: &Url, value: &str) {
        self.0.notify(0, 0, RpcCall::CookieStoreScript { url: url.clone(), value: value.to_string() });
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
    fn document_changed(&self, id: u64, url: Url, origin: String) {
        self.rpc.notify(self.tab, self.epoch, RpcCall::WindowDocumentChanged { id, url, origin });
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
    fn prepare_blank(&self, id: u64, tab: u64, epoch: u64, seed: BlankOrigin) -> bool {
        matches!(self.0.call(tab, epoch, RpcCall::PrepareBlank { id, seed }), RpcReply::Bool(true))
    }
    fn allow_javascript(&self, id: u64, tab: u64, epoch: u64, expected: &str) -> bool {
        matches!(self.0.call(tab, epoch, RpcCall::AllowJavascript { id, key: expected.to_string() }), RpcReply::Bool(true))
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
    /// The descriptor went to the browser.
    sent: bool,
}

/// The shared buffers of one tab.
#[derive(Default)]
struct Pool {
    slots: Vec<Slot>,
    next_id: u32,
}

/// A buffer is reused for frames of about its size.
fn fits(len: usize, need: usize) -> bool {
    len >= need && len <= need.saturating_mul(2)
}

impl Pool {
    /// Copy `pixels` into a free buffer and mark it busy. Returns the buffer
    /// id, its length and the descriptor to send the first time.
    fn put(&mut self, pixels: &[u32]) -> Option<(u32, usize, Option<OwnedFd>)> {
        let bytes = pixels.len().checked_mul(4)?;
        if bytes == 0 {
            return None;
        }
        // Free buffers of another size are replaced; busy ones go when released.
        self.slots.retain(|s| s.busy || fits(s.buf.len(), bytes));
        let index = match self.slots.iter().position(|s| !s.busy) {
            Some(i) => i,
            None if self.slots.len() < MAX_BUFFERS => {
                let buf = SharedBuffer::create(bytes).ok()?;
                self.next_id = self.next_id.wrapping_add(1);
                self.slots.push(Slot { id: self.next_id, buf, busy: false, sent: false });
                self.slots.len() - 1
            }
            None => return None,
        };
        let slot = &mut self.slots[index];
        slot.buf.as_mut_slice_u32()[..pixels.len()].copy_from_slice(pixels);
        slot.busy = true;
        let fd = if slot.sent {
            None
        } else {
            let fd = slot.buf.fd().try_clone_to_owned().ok()?;
            slot.sent = true;
            Some(fd)
        };
        Some((slot.id, slot.buf.len(), fd))
    }

    fn release(&mut self, id: u32) {
        if let Some(slot) = self.slots.iter_mut().find(|s| s.id == id) {
            slot.busy = false;
        }
    }
}

// -------------------------------------------------------------------- tabs

struct TabCtx {
    inbox: Sender<Inbox>,
    pool: Mutex<Pool>,
    busy: Arc<AtomicU64>,
    last_busy: AtomicU64,
    video_noted: AtomicBool,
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
    channel: Arc<Channel>,
    out: Out,
    rpc: Arc<Rpc>,
    tabs: Mutex<HashMap<(u64, u64), Arc<TabCtx>>>,
    base: OnceLock<Base>,
}

impl Proc {
    fn hello(&self, profile_dir: Option<std::path::PathBuf>, lists_dir: Option<std::path::PathBuf>, private: bool) {
        if let Some(dir) = &lists_dir {
            rabbithole_engine::net::blocker::init(dir);
        }
        let mut loader = Loader::new();
        if private {
            loader.fetcher = Fetcher::isolated();
        }
        loader.fetcher.cookies = None;
        loader.fetcher.cookie_broker = Some(Arc::new(RemoteCookieBroker(self.rpc.clone())));
        // localStorage is seeded from the profile and never written back:
        // the renderer's changes are not persisted in milestone 1.
        let local_storage = match (&profile_dir, private) {
            (Some(dir), false) => LocalStorage::load_read_only(&crate::profile::Profile { dir: dir.clone() }.local_storage_path()),
            _ => LocalStorage::default(),
        };
        let base = Base {
            loader,
            local_storage: Arc::new(Mutex::new(local_storage)),
            indexed_db: Default::default(),
            cache_storage: Default::default(),
            next_download_id: Arc::new(AtomicU64::new(1)),
        };
        let _ = self.base.set(base);
    }

    fn start_tab(self: &Arc<Self>, tab: u64, epoch: u64, mut config: ContentConfigParts) {
        let Some(base) = self.base.get() else {
            eprintln!("rabbithole renderer: StartTab before Hello");
            std::process::exit(3);
        };
        let out = self.out.clone();
        let hook: DownloadHook = Arc::new(move |request: Request| out.send(&ToBrowser::Download { tab, epoch, request }));
        let backend: Arc<dyn ContextBackend> = Arc::new(RemoteContexts(self.rpc.clone()));
        let window_context = config.window.take().map(|(id, blank)| WindowBinding::remote(backend, id, blank, tab, epoch));
        let content = ContentConfig {
            window_context,
            loader: base.loader.clone(),
            settings: config.settings,
            local_storage: base.local_storage.clone(),
            indexed_db: base.indexed_db.clone(),
            cache_storage: base.cache_storage.clone(),
            next_download_id: base.next_download_id.clone(),
            view: config.view,
            system_fonts: config.system_fonts,
            console_to_stderr: config.console_to_stderr,
            download: Some(hook),
        };
        let (tx, rx) = channel();
        let busy = Arc::new(AtomicU64::new(0));
        let ctx = Arc::new(TabCtx { inbox: tx.clone(), pool: Mutex::new(Pool::default()), busy: busy.clone(), last_busy: AtomicU64::new(0), video_noted: AtomicBool::new(false) });
        lock(&self.tabs).insert((tab, epoch), ctx.clone());
        let sink = self.sink_for(ctx);
        let this = self.clone();
        let spawned = spawn_worker_thread(tab, epoch, content, sink.clone(), rx, tx, busy, move || this.tab_ended(tab, epoch));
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
            // The video layer is not composited across processes yet.
            FromContent::VideoReady => {}
            other => out.send(&ToBrowser::FromTab { tab, epoch, msg: other }),
        })
    }

    fn tab_ended(&self, tab: u64, epoch: u64) {
        let empty = {
            let mut tabs = lock(&self.tabs);
            tabs.remove(&(tab, epoch));
            tabs.is_empty()
        };
        if empty && SAW_SHUTDOWN.load(Ordering::SeqCst) {
            // The last tab is gone: ask the main thread to exit.
            self.channel.shutdown();
        }
    }

    fn to_tab(&self, tab: u64, epoch: u64, msg: ToContent) {
        let shutdown = matches!(msg, ToContent::Shutdown);
        if shutdown {
            SAW_SHUTDOWN.store(true, Ordering::SeqCst);
        }
        let ctx = lock(&self.tabs).get(&(tab, epoch)).cloned();
        match ctx {
            Some(ctx) => {
                let _ = ctx.inbox.send(Inbox::Ui(msg));
            }
            None if shutdown => {
                if lock(&self.tabs).is_empty() {
                    self.channel.shutdown();
                }
            }
            None => {}
        }
    }
}

static SAW_SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// `StartTab` without the identifiers.
struct ContentConfigParts {
    settings: crate::gui::content::ContentSettings,
    view: crate::gui::content::ViewSize,
    system_fonts: bool,
    console_to_stderr: bool,
    window: Option<(u64, bool)>,
}

/// Send a frame: pixels into a free shared buffer when there is one, else
/// inline (correct, slower).
fn send_frame(out: &Out, ctx: &TabCtx, tab: u64, epoch: u64, mut frame: Frame) {
    if frame.video.take().is_some() && !ctx.video_noted.swap(true, Ordering::Relaxed) {
        eprintln!("rabbithole renderer: tab {tab}: video is not composited across processes yet");
    }
    frame.raster_timing = None;
    let (w, h) = (frame.canvas.width as usize, frame.canvas.height as usize);
    let placed = if w.checked_mul(h) == Some(frame.canvas.data.len()) { lock(&ctx.pool).put(&frame.canvas.data) } else { None };
    match placed {
        Some((buffer, buffer_len, fd)) => {
            let mut w = Writer::new();
            encode_frame(&frame, &mut w, false);
            let msg = ToBrowser::Frame { tab, epoch, buffer, buffer_len: buffer_len as u64, meta: w.buf };
            let _ = out.0.send(Outbound { payload: to_bytes(&msg), fd });
        }
        None => out.send(&ToBrowser::FromTab { tab, epoch, msg: FromContent::Frame(frame) }),
    }
}

fn writer_loop(channel: Arc<Channel>, rx: Receiver<Outbound>) {
    for msg in rx {
        let fds: Vec<_> = msg.fd.iter().map(|fd| fd.as_fd()).collect();
        if let Err(e) = channel.send(KIND_TO_BROWSER, &msg.payload, &fds) {
            // Too large for the channel (an inline frame): drop it; any
            // other error means the browser is gone and the reader exits.
            if e.kind() != std::io::ErrorKind::InvalidInput {
                return;
            }
            eprintln!("rabbithole renderer: dropped a message: {e}");
        }
    }
}

/// Reports busy transitions of every tab, sampled.
fn busy_loop(proc: Arc<Proc>) {
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let tabs: Vec<_> = lock(&proc.tabs).iter().map(|(k, v)| (*k, v.clone())).collect();
        for ((tab, epoch), ctx) in tabs {
            let now = ctx.busy.load(Ordering::Relaxed);
            if ctx.last_busy.swap(now, Ordering::Relaxed) != now {
                let since_ms_ago = (now != 0).then(|| now_ms().saturating_sub(now));
                proc.out.send(&ToBrowser::Busy { tab, epoch, since_ms_ago });
            }
        }
    }
}

/// Entry point of `rabbithole --renderer`.
pub fn main() -> ExitCode {
    ExitCode::from(run() as u8)
}

/// Runs the renderer until the browser closes the channel; the exit code.
pub fn run() -> i32 {
    // Renderers keep their HTTP cache in memory (the browser owns the disk
    // cache): set before any Fetcher exists, while this is the only thread.
    std::env::set_var("RH_DISK_CACHE", "0");
    let channel = match channel_from_inherited_fd() {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("rabbithole renderer: no channel to the browser: {e}");
            return 2;
        }
    };
    let (tx, rx) = queue();
    let out = Out(tx);
    let proc = Arc::new(Proc {
        channel: channel.clone(),
        out: out.clone(),
        rpc: Arc::new(Rpc { out: out.clone(), next: AtomicU64::new(0), waiting: Mutex::new(HashMap::new()) }),
        tabs: Mutex::new(HashMap::new()),
        base: OnceLock::new(),
    });
    {
        let channel = channel.clone();
        if std::thread::Builder::new().name("rabbithole-ipc-write".into()).spawn(move || writer_loop(channel, rx)).is_err() {
            return 2;
        }
    }
    {
        let proc = proc.clone();
        let _ = std::thread::Builder::new().name("rabbithole-busy".into()).spawn(move || busy_loop(proc));
    }
    loop {
        let message = match channel.recv() {
            Ok(Some(m)) => m,
            Ok(None) => return 0,
            Err(e) => {
                eprintln!("rabbithole renderer: channel error: {e}");
                return 3;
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
        match decoded {
            ToRenderer::Hello { profile_dir, lists_dir, private } => proc.hello(profile_dir, lists_dir, private),
            ToRenderer::StartTab { tab, epoch, settings, view, system_fonts, console_to_stderr, window } => {
                proc.start_tab(tab, epoch, ContentConfigParts { settings, view, system_fonts, console_to_stderr, window });
            }
            ToRenderer::ToTab { tab, epoch, msg } => proc.to_tab(tab, epoch, msg),
            ToRenderer::Release { tab, epoch, buffer } => {
                if let Some(ctx) = lock(&proc.tabs).get(&(tab, epoch)) {
                    lock(&ctx.pool).release(buffer);
                }
            }
            ToRenderer::Reply { id, payload } => proc.rpc.reply(id, payload),
        }
    }
}

fn queue() -> (Sender<Outbound>, Receiver<Outbound>) {
    channel()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_reuses_replaces_and_limits_buffers() {
        let mut pool = Pool::default();
        let a = vec![1u32; 100];
        let (id1, len1, fd1) = pool.put(&a).unwrap();
        assert_eq!(len1, 400);
        assert!(fd1.is_some());
        let (id2, _, fd2) = pool.put(&a).unwrap();
        let (id3, _, _) = pool.put(&a).unwrap();
        assert!(fd2.is_some());
        assert_ne!(id1, id2);
        assert!(pool.put(&a).is_none(), "all three busy: inline fallback");
        pool.release(id2);
        let (again, _, fd) = pool.put(&a).unwrap();
        assert_eq!(again, id2);
        assert!(fd.is_none(), "descriptor goes once per buffer");
        // A much larger frame replaces the free buffers that no longer fit.
        pool.release(id1);
        pool.release(id3);
        let big = vec![2u32; 1000];
        let (big_id, big_len, fd) = pool.put(&big).unwrap();
        assert_eq!(big_len, 4000);
        assert!(fd.is_some());
        assert!(big_id != id1 && big_id != id3);
        assert!(pool.slots.len() <= MAX_BUFFERS);
    }
}
