//! The tests of the browser side that need no renderer process, on Windows. The
//! harness in `host.rs` starts processes with an inherited descriptor and is for
//! Unix; its helpers that are needed here have the same names.
mod process_checks;

use super::*;
use super::super::wire::from_bytes as decode;
use crate::gui::content::ViewSize;
use rabbithole_engine::net::websocket::accept_key;
use rabbithole_engine::net::{CookieJar, Url};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

type Received = Receiver<FromContent>;

fn u(s: &str) -> Url {
    Url::parse_absolute(s).unwrap()
}

fn config(view: ViewSize) -> ContentConfig {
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

fn sink() -> (Sink, Received) {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let sink: Sink = Arc::new(move |_tab, _epoch, msg| {
        let _ = tx.lock().unwrap().send(msg);
    });
    (sink, rx)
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

fn cfg_with_jar() -> (ContentConfig, Arc<Mutex<CookieJar>>) {
    let jar = Arc::new(Mutex::new(CookieJar::default()));
    let mut cfg = config(ViewSize::new(320, 240, 1.0));
    cfg.loader.fetcher.cookies = Some(jar.clone());
    (cfg, jar)
}

/// A browser-side process with no renderer behind it: the renderer end of its
/// channel is for the test to drive.
fn rig(keys: &[&str], restrict: bool, cfg: &ContentConfig) -> (Arc<Process>, Arc<Channel>) {
    let (browser_end, renderer_end) = Channel::pair().unwrap();
    // No process: nobody watches it, and it has no exit status.
    let (monitor, _) = channel();
    let (_, status) = channel();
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
        monitor,
        status: Mutex::new(status),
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
        // As if its startup report had come: nothing is served before it.
        sandbox: Mutex::new(Some(super::super::child::WINDOWS_LAYERS.map(String::from).into())),
        video_bytes: Arc::new(AtomicUsize::new(0)),
        snapshots: super::super::shm::SnapshotBudget::new(MAX_FRAME_PROCESS_BYTES + super::super::media::MAX_VIDEO_PROCESS_BYTES),
        overlay: Mutex::new(OverlayStats::default()),
        audio: Mutex::new(None),
        reports: Mutex::new(Vec::new()),
    });
    let writer = channel.clone();
    std::thread::spawn(move || writer_loop(writer, out_rx));
    let reader = process.clone();
    std::thread::spawn(move || reader_loop(reader));
    (process, Arc::new(renderer_end))
}

/// The test's end of a [`rig`]: sends what a renderer would, collects what the
/// browser answers.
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
                let Ok(msg) = decode::<ToRenderer>(&m.payload) else { continue };
                if tx.send(msg).is_err() { return; }
            }
        });
        Raw { chan, rx }
    }

    fn send(&self, msg: &ToBrowser) {
        self.chan.send(KIND_TO_BROWSER, &to_bytes(msg), &[]).unwrap();
    }

    fn next(&self, wait: Duration) -> Option<ToRenderer> {
        self.rx.recv_timeout(wait).ok()
    }
}
