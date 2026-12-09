//! The browser side of out-of-process renderers (`RH_MULTIPROCESS=1`): starts
//! a renderer process for a tab, forwards the UI's messages to it, hands its
//! messages to the tab's sink, answers its calls and turns its death into a
//! crash report. See docs/multiprocess.md.
//!
//! Per process: a writer thread (an mpsc queue into the channel), a reader
//! thread (decodes everything the renderer sends, which is hostile input:
//! unknown tags, bad sizes and unknown (tab, epoch) pairs are dropped), and
//! per tab a forwarding thread that drains the tab's `Inbox` (the registry's
//! `attach(tx)` keeps working unchanged). The browser never waits for the
//! renderer: nothing here blocks on it except these helper threads.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use rabbithole_engine::net::{CookieBroker, LocalCookieBroker, Request};
use rabbithole_engine::script::WindowHost;
use rabbithole_engine::Loader;

use super::child::{describe_exit, renderer_command, spawn_with_channel};
use super::codec::decode_frame_with;
use super::protocol::{RpcCall, RpcReply, ToBrowser, ToRenderer, KIND_TO_BROWSER, KIND_TO_RENDERER};
use super::shm::SharedBuffer;
use super::transport::{Channel, Message};
use super::wire::{from_bytes, to_bytes, Reader};
use crate::gui::browsing_context::WindowBinding;
use crate::gui::content::{now_ms, ContentConfig, ContentSettings, Frame, FromContent, Inbox, PixelData, PixelSource, Pixels, Sink, ToContent};
use crate::gui::loader::{self, DownloadPrefs};

/// After this long a renderer that has not exited is killed.
const EXIT_GRACE: Duration = Duration::from_secs(2);
/// Mapped frame buffers kept per tab (the renderer rotates at most three).
const MAX_MAPPED: usize = 8;

// ------------------------------------------------------------ configuration

struct HostConfig {
    profile_dir: Option<PathBuf>,
    lists_dir: Option<PathBuf>,
    private: bool,
}

static CONFIG: OnceLock<HostConfig> = OnceLock::new();

/// What renderers need from this browser's profile (the first call wins).
pub fn configure(profile_dir: Option<PathBuf>, lists_dir: Option<PathBuf>, private: bool) {
    let _ = CONFIG.set(HostConfig { profile_dir, lists_dir, private });
}

#[cfg(test)]
thread_local! {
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

/// Is `RH_MULTIPROCESS=1` set? Read once.
pub fn enabled() -> bool {
    #[cfg(test)]
    if let Some(forced) = FORCED.with(|f| f.get()) {
        return forced;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("RH_MULTIPROCESS").is_ok_and(|v| v == "1"))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------------------ process

/// A mapped frame buffer: the pixels of frames built on it, returned to the
/// renderer when the last of them is dropped.
struct Lease {
    buf: Arc<SharedBuffer>,
    release: Box<dyn Fn() + Send + Sync>,
}

impl PixelSource for Lease {
    fn pixels(&self) -> &[u32] {
        self.buf.as_slice_u32()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        (self.release)();
    }
}

struct TabEntry {
    sink: Sink,
    binding: Option<WindowBinding>,
    host: Option<Arc<dyn WindowHost>>,
    loader: Mutex<Loader>,
    next_download_id: Arc<AtomicU64>,
    settings: Mutex<ContentSettings>,
    busy: Arc<AtomicU64>,
    /// Mapped buffers by id, most recently used last.
    buffers: Mutex<Vec<(u32, Arc<SharedBuffer>)>>,
    /// A `Crashed` message was already delivered for this tab.
    crashed: AtomicBool,
}

struct Process {
    channel: Arc<Channel>,
    /// Messages to the renderer; None stops the writer thread.
    out: Sender<Option<Vec<u8>>>,
    child: Mutex<Option<Child>>,
    /// The browser closed the renderer on purpose.
    shutting_down: AtomicBool,
    /// The child was reaped.
    exited: AtomicBool,
    tabs: Mutex<HashMap<(u64, u64), Arc<TabEntry>>>,
    cookies: Option<LocalCookieBroker>,
}

impl Process {
    fn send(&self, msg: &ToRenderer) {
        let _ = self.out.send(Some(to_bytes(msg)));
    }

    fn entry(&self, tab: u64, epoch: u64) -> Option<Arc<TabEntry>> {
        lock(&self.tabs).get(&(tab, epoch)).cloned()
    }
}

/// Start a renderer process for a tab and the threads that serve it. `rx` is
/// the tab's inbox, the registry's route to it. Returns the renderer's pid.
pub fn start_tab(tab: u64, epoch: u64, config: ContentConfig, sink: Sink, rx: Receiver<Inbox>, busy: Arc<AtomicU64>) -> io::Result<u32> {
    let (channel, child_end) = Channel::pair_for_child()?;
    let channel = Arc::new(channel);
    let child = spawn_with_channel(renderer_command()?, child_end)?;
    let pid = child.id();
    let (out, out_rx) = channel_of();
    let binding = config.window_context.clone();
    let entry = Arc::new(TabEntry {
        sink,
        host: binding.as_ref().map(|b| b.context().host),
        binding,
        loader: Mutex::new(config.loader.clone()),
        next_download_id: config.next_download_id.clone(),
        settings: Mutex::new(config.settings.clone()),
        busy,
        buffers: Mutex::new(Vec::new()),
        crashed: AtomicBool::new(false),
    });
    let process = Arc::new(Process {
        channel: channel.clone(),
        out,
        child: Mutex::new(Some(child)),
        shutting_down: AtomicBool::new(false),
        exited: AtomicBool::new(false),
        tabs: Mutex::new(HashMap::from([((tab, epoch), entry.clone())])),
        cookies: config.loader.fetcher.cookies.clone().map(LocalCookieBroker),
    });
    let host = CONFIG.get();
    process.send(&ToRenderer::Hello {
        profile_dir: host.and_then(|h| h.profile_dir.clone()),
        lists_dir: host.and_then(|h| h.lists_dir.clone()),
        private: host.is_some_and(|h| h.private),
    });
    process.send(&ToRenderer::StartTab {
        tab,
        epoch,
        settings: config.settings,
        view: config.view,
        system_fonts: config.system_fonts,
        console_to_stderr: config.console_to_stderr,
        window: config.window_context.as_ref().map(|b| (b.id, b.initial_blank)),
    });
    let spawn = |name: String, f: Box<dyn FnOnce() + Send>| std::thread::Builder::new().name(name).spawn(f).map(|_| ());
    let started = (|| {
        spawn(format!("rabbithole-ipc-write-{pid}"), Box::new(move || writer_loop(channel, out_rx)))?;
        let reader = process.clone();
        spawn(format!("rabbithole-ipc-read-{pid}"), Box::new(move || reader_loop(reader)))?;
        let forwarder = process.clone();
        spawn(format!("rabbithole-ipc-fwd-{tab}"), Box::new(move || forward_loop(forwarder, entry, tab, epoch, rx)))
    })();
    if let Err(e) = started {
        // Do not leave a renderer nobody serves.
        process.shutting_down.store(true, Ordering::SeqCst);
        process.channel.shutdown();
        if let Some(mut child) = lock(&process.child).take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        return Err(e);
    }
    Ok(pid)
}

fn channel_of() -> (Sender<Option<Vec<u8>>>, Receiver<Option<Vec<u8>>>) {
    channel()
}

fn writer_loop(channel: Arc<Channel>, rx: Receiver<Option<Vec<u8>>>) {
    let mut dead = false;
    for msg in rx {
        let Some(payload) = msg else { break };
        if !dead && channel.send(KIND_TO_RENDERER, &payload, &[]).is_err() {
            // The reader sees the same failure and reports the crash; keep
            // draining so the queue does not grow.
            dead = true;
        }
    }
    // Everything queued went out: the renderer sees EOF.
    channel.shutdown();
}

/// Drains the tab's inbox into the channel; on `Shutdown` (the handle was
/// dropped) closes the renderer, killing it if it does not exit.
fn forward_loop(process: Arc<Process>, entry: Arc<TabEntry>, tab: u64, epoch: u64, rx: Receiver<Inbox>) {
    while let Ok(inbox) = rx.recv() {
        let Inbox::Ui(msg) = inbox else { continue };
        let shutdown = matches!(msg, ToContent::Shutdown);
        if let ToContent::Settings(settings) = &msg {
            *lock(&entry.settings) = settings.clone();
        }
        process.send(&ToRenderer::ToTab { tab, epoch, msg });
        if shutdown {
            break;
        }
    }
    process.shutting_down.store(true, Ordering::SeqCst);
    let _ = process.out.send(None);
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
    loop {
        match process.channel.recv() {
            Ok(Some(message)) => {
                if !handle_message(&process, message) {
                    // A protocol violation: the renderer is not trusted any more.
                    break;
                }
            }
            Ok(None) | Err(_) => break,
        }
    }
    let _ = process.out.send(None);
    process.channel.shutdown();
    let status = reap(&process);
    process.exited.store(true, Ordering::SeqCst);
    if process.shutting_down.load(Ordering::SeqCst) {
        return;
    }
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

/// Handles one message; false on a protocol violation.
fn handle_message(process: &Arc<Process>, message: Message) -> bool {
    if message.kind != KIND_TO_BROWSER {
        return false;
    }
    let Ok(decoded) = from_bytes::<ToBrowser>(&message.payload) else { return false };
    let mut fds = message.fds;
    match decoded {
        ToBrowser::FromTab { tab, epoch, msg } => {
            if !fds.is_empty() {
                return false;
            }
            let Some(entry) = process.entry(tab, epoch) else { return true };
            match msg {
                FromContent::Frame(frame) => {
                    if sane(&frame) {
                        (entry.sink)(tab, epoch, FromContent::Frame(frame));
                    }
                }
                FromContent::Crashed(text) => {
                    if !entry.crashed.swap(true, Ordering::SeqCst) {
                        (entry.sink)(tab, epoch, FromContent::Crashed(text));
                    }
                }
                other => (entry.sink)(tab, epoch, other),
            }
        }
        ToBrowser::Frame { tab, epoch, buffer, buffer_len, meta } => {
            if fds.len() > 1 {
                return false;
            }
            let Some(entry) = process.entry(tab, epoch) else { return true };
            let Ok(len) = usize::try_from(buffer_len) else { return false };
            let mapped = match fds.pop() {
                Some(fd) => match SharedBuffer::map_readonly(fd, len) {
                    Ok(buf) => {
                        let buf = Arc::new(buf);
                        let mut buffers = lock(&entry.buffers);
                        buffers.retain(|(id, _)| *id != buffer);
                        buffers.push((buffer, buf.clone()));
                        if buffers.len() > MAX_MAPPED {
                            buffers.remove(0);
                        }
                        buf
                    }
                    Err(_) => return false,
                },
                None => {
                    let mut buffers = lock(&entry.buffers);
                    let Some(at) = buffers.iter().position(|(id, _)| *id == buffer) else { return true };
                    let item = buffers.remove(at);
                    buffers.push(item.clone());
                    item.1
                }
            };
            let out = process.out.clone();
            let lease = Arc::new(Lease {
                buf: mapped,
                release: Box::new(move || {
                    let _ = out.send(Some(to_bytes(&ToRenderer::Release { tab, epoch, buffer })));
                }),
            });
            let mut reader = Reader::new(&meta);
            let frame = decode_frame_with(&mut reader, |width, height| {
                let pixels = (width as usize).checked_mul(height as usize)?;
                Some(Arc::new(Pixels { width, height, data: PixelData::shared(lease.clone(), pixels) }))
            });
            // On any failure the lease is dropped, which releases the buffer.
            match frame {
                Ok(frame) if reader.is_empty() && sane(&frame) => (entry.sink)(tab, epoch, FromContent::Frame(frame)),
                _ => {}
            }
        }
        ToBrowser::Busy { tab, epoch, since_ms_ago } => {
            if let Some(entry) = process.entry(tab, epoch) {
                let since = since_ms_ago.map_or(0, |ago| now_ms().saturating_sub(ago).max(1));
                entry.busy.store(since, Ordering::Relaxed);
            }
        }
        ToBrowser::Call { id, tab, epoch, call } => {
            let reply = run_call(process, tab, epoch, call);
            if id != 0 {
                process.send(&ToRenderer::Reply { id, payload: reply });
            }
        }
        ToBrowser::Download { tab, epoch, request } => {
            if let Some(entry) = process.entry(tab, epoch) {
                start_download(&entry, tab, epoch, request);
            }
        }
    }
    true
}

/// Is every number of the frame usable? (The renderer is not trusted.)
fn sane(frame: &Frame) -> bool {
    let finite = |(a, b): (f32, f32)| a.is_finite() && b.is_finite();
    frame.scale.is_finite()
        && frame.scale > 0.0
        && finite(frame.origin)
        && finite(frame.scroll)
        && finite(frame.content)
        && frame.scroll_containers.iter().all(|(r, ..)| r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite())
}

/// Save a download the renderer asked for, with the browser's own loader and
/// download settings.
fn start_download(entry: &TabEntry, tab: u64, epoch: u64, request: Request) {
    if !matches!(request.url.scheme.as_str(), "http" | "https" | "data") {
        return;
    }
    let settings = lock(&entry.settings).clone();
    let prefs = DownloadPrefs { dir: settings.download_dir, ask: settings.ask_download, next_id: entry.next_download_id.clone() };
    let sink = entry.sink.clone();
    let loader = lock(&entry.loader).clone();
    loader::spawn_download(loader, request, prefs, move |d| sink(tab, epoch, FromContent::Download(d)));
}

/// Run a renderer's call against the browser-side objects of its tab.
fn run_call(process: &Process, tab: u64, epoch: u64, call: RpcCall) -> RpcReply {
    match call {
        RpcCall::CookieRequestHeader { url, ctx } => RpcReply::Text(process.cookies.as_ref().and_then(|c| c.request_header(&url, &ctx))),
        RpcCall::CookieStoreResponse { url, ctx, values } => {
            if let Some(c) = &process.cookies {
                c.store_response_cookies(&url, &ctx, &values);
            }
            RpcReply::None
        }
        RpcCall::CookieScript { url } => RpcReply::Text(process.cookies.as_ref().map(|c| c.script_cookies(&url))),
        RpcCall::CookieStoreScript { url, value } => {
            if let Some(c) = &process.cookies {
                c.store_script_cookie(&url, &value);
            }
            RpcReply::None
        }
        window_call => {
            let Some(entry) = process.entry(tab, epoch) else { return RpcReply::None };
            let (Some(binding), Some(host)) = (&entry.binding, &entry.host) else { return RpcReply::None };
            run_window_call(binding, host.as_ref(), window_call)
        }
    }
}

fn run_window_call(binding: &WindowBinding, host: &dyn WindowHost, call: RpcCall) -> RpcReply {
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
        RpcCall::WindowDocumentChanged { id, url, origin } => {
            host.document_changed(id, url, origin);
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
        RpcCall::PrepareBlank { id, seed } => RpcReply::Bool(id == binding.id && binding.prepare_blank(seed)),
        RpcCall::AllowJavascript { id, key } => RpcReply::Bool(id == binding.id && binding.allow_javascript(&key)),
        RpcCall::CookieRequestHeader { .. } | RpcCall::CookieStoreResponse { .. } | RpcCall::CookieScript { .. } | RpcCall::CookieStoreScript { .. } => RpcReply::None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::gui::content::{ContentHandle, ViewSize};
    use rabbithole_engine::gfx::Color;
    use rabbithole_engine::net::{CookieJar, Url};
    use std::io::{Read, Write};
    use std::net::TcpListener;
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

    fn test_renderer_command() -> Command {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([CHILD_TEST, "--exact", "--nocapture", "--test-threads=1"]).env("RH_IPC_RENDERER_CHILD", "1").stdout(Stdio::null());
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
            indexed_db: Default::default(),
            cache_storage: Default::default(),
            next_download_id: Arc::new(AtomicU64::new(1)),
            view,
            system_fonts: false,
            console_to_stderr: false,
            download: None,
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

    #[test]
    fn frames_arrive_through_shared_memory() {
        let (handle, rx) = start(config(view()));
        load(&handle, "<!doctype html><body style='margin:0;background:#f00'>red</body>");
        let red = Color::rgb(255, 0, 0).to_u32();
        let frame = until(&rx, 30, |m| matches!(m, FromContent::Frame(f) if f.canvas.data.get(5 * f.canvas.width as usize + 200) == Some(&red)));
        let Some(FromContent::Frame(frame)) = frame else { panic!("no red frame") };
        assert!(matches!(frame.canvas.data, PixelData::Shared(..)), "pixels are backed by the shared mapping");
        assert_eq!((frame.canvas.width as usize * frame.canvas.height as usize), frame.canvas.data.len());
        drop(frame);
        // The released buffer is reused: more frames keep arriving.
        for n in 0..6 {
            handle.send(ToContent::Eval(format!("document.body.style.background='rgb({},0,0)'", 200 + n)));
            assert!(until(&rx, 20, |m| matches!(m, FromContent::Frame(_))).is_some());
        }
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

    #[test]
    fn frames_with_unusable_numbers_are_dropped() {
        let mut frame = Frame {
            seq: 1,
            video: None,
            layers: Vec::new(),
            raster_timing: None,
            canvas: Arc::new(Pixels::default()),
            origin: (0.0, 0.0),
            scale: 1.0,
            scroll: (0.0, 0.0),
            content: (1.0, 1.0),
            background: Color::WHITE,
            scroll_containers: Arc::new(Vec::new()),
        };
        assert!(sane(&frame));
        for bad in [f32::NAN, f32::INFINITY, 0.0, -1.0] {
            frame.scale = bad;
            assert!(!sane(&frame));
        }
        frame.scale = 1.0;
        frame.origin.1 = f32::NAN;
        assert!(!sane(&frame));
    }
}
