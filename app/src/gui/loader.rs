//! Background navigation: one worker thread per request. The document (and
//! later its deferred script sources) go back to the tab's content thread;
//! downloads report their progress to the UI and can be paused and resumed
//! (HTTP byte ranges) or saved to a location the user picks.

use crate::profile::EntrySource;
use crate::gui::downloads::unique_path;
use rabbithole_engine::net::{Request, Response, StreamedResponse, Url};
use rabbithole_engine::{Loaded, LoadedPage, Loader, ScriptSource, Viewport};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The text of the error a renderer's navigation fetch ends with when the
/// browser process moved the navigation to another process (a cross-site
/// redirect): the load is cancelled, no error page. The browser has already
/// told the UI to start the target in the right process.
pub const MOVED_MARKER: &str = "navigation moved to another process";

/// The same when the redirect named another program (see `app_links`): the
/// page stays.
pub const LEFT_MARKER: &str = "navigation left for another program";

/// The text of the error a renderer's navigation fetch ends with when the
/// browser process took the response over as a download (it decided with
/// [`rabbithole_engine::is_download`] before sending any body): the load
/// ends as a download, and nothing is requested again.
pub const DOWNLOAD_TAKEN_MARKER: &str = "navigation taken over as a download";

rabbithole_tls::thread_local! {
    /// Set on a load thread while it runs a top-level navigation: the first
    /// request it makes through a renderer's network broker is that
    /// navigation, which the browser may move to another process or take as
    /// a download (iframes and subresources never set it).
    static TOP_LEVEL_NAVIGATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Mark this thread's next network request as the top-level navigation.
struct TopLevelGuard;

impl TopLevelGuard {
    fn set() -> TopLevelGuard {
        TOP_LEVEL_NAVIGATION.with(|f| f.set(true));
        TopLevelGuard
    }
}

impl Drop for TopLevelGuard {
    fn drop(&mut self) {
        TOP_LEVEL_NAVIGATION.with(|f| f.set(false));
    }
}

/// Is the request this thread makes now the top-level navigation of its
/// load? True once per load.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
pub fn take_top_level_navigation() -> bool {
    TOP_LEVEL_NAVIGATION.with(|f| f.replace(false))
}

/// What a navigation produced.
pub enum LoadOutcome {
    Page(Box<LoadedPage>),
    /// The response became a download (events follow with its progress).
    Download,
    /// The response has no content: the page stays, nothing is shown.
    NoContent,
}

/// What a load worker delivers to the content thread, in this order.
pub enum LoadResult {
    /// The document (with stylesheets and fonts), a download or an error.
    Loaded(Result<LoadOutcome, String>),
    /// The page's scripts, the external ones still to come (only when the
    /// loader defers scripts).
    Scripts(Vec<ScriptSource>),
    /// One of them with its source. The async ones the page fetches itself.
    Script(Box<ScriptSource>),
}

/// Pause / cancel switches of a running download.
#[derive(Debug, Clone, Default)]
pub struct DownloadControl {
    pub cancel: Arc<AtomicBool>,
    pub pause: Arc<AtomicBool>,
}

/// Download progress, for the UI's download list.
#[derive(Debug, Clone)]
pub enum DownloadEvent {
    /// Where should this file go? The loader waits for the answer
    /// (`None` = cancel).
    Ask { url: String, suggested: PathBuf, reply: Sender<Option<PathBuf>> },
    Started { id: u64, url: String, filename: String, path: PathBuf, total: Option<u64>, resumable: bool, control: DownloadControl, source: EntrySource },
    Progress { id: u64, done: u64, total: Option<u64> },
    /// Stopped by a pause request; `done` bytes are on disk.
    Paused { id: u64, done: u64 },
    Done { id: u64, error: Option<String> },
    /// Android: the finished file was copied to the public Downloads
    /// folder (`uri`, `location`) or could not be (`Err`, the file stays
    /// in the app's private folder).
    Published { id: u64, result: Result<(String, String), String> },
}

/// Where downloads go.
#[derive(Debug, Clone)]
pub struct DownloadPrefs {
    pub dir: PathBuf,
    /// Ask where to save each file.
    pub ask: bool,
    pub next_id: Arc<AtomicU64>,
}

/// Parameters of one navigation.
pub struct LoadJob {
    pub loader: Loader,
    pub request: Request,
    /// Already intercepted response; only owned bytes and metadata cross threads.
    pub response: Option<Response>,
    pub viewport: Viewport,
    pub downloads: DownloadPrefs,
    /// When set, a response that becomes a download is not saved here: the
    /// hook receives the request (the owner of the downloads fetches it
    /// again). A top-level navigation through a renderer's network broker
    /// never gets here: the browser decides first and takes the response
    /// over ([`DOWNLOAD_TAKEN_MARKER`]); the hook is the fallback for a
    /// response that arrived another way (a service worker's).
    pub download_hook: Option<Arc<dyn Fn(Request) + Send + Sync>>,
}

/// Run the job on a new thread.
pub fn spawn(job: LoadJob, deliver: impl Fn(LoadResult) + Send + 'static, downloads: impl Fn(DownloadEvent) + Send + Sync + 'static) {
    std::thread::Builder::new()
        .name("rabbithole-load".into())
        .spawn(move || run(job, deliver, downloads))
        .map(|_| ())
        .unwrap_or_else(|e| eprintln!("rabbithole: could not spawn loader thread: {e}"));
}

fn run(mut job: LoadJob, deliver: impl Fn(LoadResult), downloads: impl Fn(DownloadEvent)) {
    // (A navigation or a reload asks again for what could not be fetched.)
    job.loader.retry_failed_images();
    let result = match job.response {
        Some(response) => {
            if !matches!(response.status, 204 | 205) {
                if let Some(network) = &job.loader.fetcher.local_network {
                    super::local_network::delivered_by_worker(network, &response.url, response.from, response.header("permissions-policy").map(str::to_string));
                    if rabbithole_engine::response_is_opaque(&response.headers, &response.url) { network.make_opaque(); }
                }
            }
            if matches!(response.status, 204 | 205) {
                Ok(Loaded::NoContent)
            } else if rabbithole_engine::is_download(response.header("content-disposition"), &response.content_type) {
                let length = response.body.len() as u64;
                Ok(Loaded::Download(StreamedResponse { url: response.url, status: response.status, content_type: response.content_type, charset: response.charset, headers: response.headers, status_text: response.status_text, from: response.from, content_length: Some(length), reader: Box::new(std::io::Cursor::new(response.body)) }))
            } else if response.status >= 400 && response.body.is_empty() {
                Err(rabbithole_engine::EngineError::Fetch(format!("HTTP {}", response.status)))
            } else {
                let noted = response.header(rabbithole_engine::net::SENT_REFERRER).is_some();
                let mut page = job.loader.load_response(response, job.viewport);
                if !noted {
                    page.set_referrer_of(&job.request);
                }
                Ok(Loaded::Page(page))
            }
        },
        None => {
            let _top_level = TopLevelGuard::set();
            job.request.document_response = Some(super::local_network::direct);
            job.request.main_navigation = true;
            if let Some(network) = job.loader.fetcher.local_network.as_ref().filter(|_| job.request.url.scheme == "file") {
                network.delivered_file();
            }
            job.loader.load_request(&job.request, job.viewport)
        }
    };
    let mut deferred: Option<(Url, Vec<ScriptSource>, Loader)> = None;
    let (outcome, download) = match result {
        Ok(Loaded::Page(p)) => {
            if job.loader.defer_scripts {
                deferred = Some((p.url.clone(), p.scripts.clone(), p.bind_loader(&job.loader)));
            }
            (Ok(LoadOutcome::Page(Box::new(p))), None)
        }
        Ok(Loaded::Download(stream)) => (Ok(LoadOutcome::Download), Some(stream)),
        Ok(Loaded::NoContent) => (Ok(LoadOutcome::NoContent), None),
        // The browser took the response over: nothing is left to save here.
        Err(e) if e.to_string().contains(DOWNLOAD_TAKEN_MARKER) => (Ok(LoadOutcome::Download), None),
        Err(e) => (Err(e.to_string()), None),
    };
    deliver(LoadResult::Loaded(outcome));
    if let Some((page_url, scripts, loader)) = deferred {
        deliver(LoadResult::Scripts(scripts.clone()));
        loader.fetch_scripts_as_they_come(&page_url, &scripts, |script| deliver(LoadResult::Script(Box::new(script))));
    }
    if let Some(stream) = download {
        if let Some(hook) = &job.download_hook {
            // Close this connection; the owner of the downloads requests it again.
            drop(stream);
            hook(job.request.clone());
            return;
        }
        let id = job.downloads.next_id.fetch_add(1, Ordering::SeqCst);
        save_stream(stream, EntrySource::of(&job.request), id, None, &job.downloads, &downloads);
    }
}

/// Save a response the browser process already has (a navigation it decided
/// is a download), on a new thread: the body is read from `stream`, nothing
/// is requested again.
pub fn spawn_save_stream(stream: StreamedResponse, source: EntrySource, prefs: DownloadPrefs, events: impl Fn(DownloadEvent) + Send + Sync + 'static) {
    let id = prefs.next_id.fetch_add(1, Ordering::SeqCst);
    let _ = std::thread::Builder::new().name("rabbithole-download".into()).spawn(move || save_stream(stream, source, id, None, &prefs, &events));
}

/// Download `request` directly (save link / image as, retry), on a new
/// thread.
pub fn spawn_download(loader: Loader, request: Request, prefs: DownloadPrefs, events: impl Fn(DownloadEvent) + Send + Sync + 'static) -> u64 {
    let id = prefs.next_id.fetch_add(1, Ordering::SeqCst);
    let _ = std::thread::Builder::new().name("rabbithole-download".into()).spawn(move || match loader.fetcher.request_stream(&request) {
        Ok(stream) if stream.status < 400 => save_stream(stream, EntrySource::of(&request), id, None, &prefs, &events),
        Ok(stream) => {
            events(DownloadEvent::Started {
                id,
                url: request.url.to_string(),
                filename: stream.suggested_filename(),
                path: prefs.dir.join(stream.suggested_filename()),
                total: None,
                resumable: false,
                control: DownloadControl::default(),
                source: EntrySource::of(&request),
            });
            events(DownloadEvent::Done { id, error: Some(format!("HTTP error {}", stream.status)) });
        }
        Err(e) => {
            let name = request.url.path.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("download").to_string();
            events(DownloadEvent::Started { id, url: request.url.to_string(), filename: name.clone(), path: prefs.dir.join(name), total: None, resumable: false, control: DownloadControl::default(), source: EntrySource::of(&request) });
            events(DownloadEvent::Done { id, error: Some(e.to_string()) });
        }
    });
    id
}

/// Continue a paused download at `path` from its current size with a
/// `Range` request (starts over when the server ignores the range).
pub fn spawn_resume(loader: Loader, url: Url, source: EntrySource, path: PathBuf, id: u64, control: DownloadControl, events: impl Fn(DownloadEvent) + Send + Sync + 'static) {
    let _ = std::thread::Builder::new().name("rabbithole-download".into()).spawn(move || {
        let offset = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let req = source.request(url).with_header("Range", &format!("bytes={offset}-")).with_cache_mode(rabbithole_engine::net::CacheMode::NoStore);
        match loader.fetcher.request_stream(&req) {
            Ok(stream) if stream.status == 206 || stream.status == 200 => {
                let append = stream.status == 206 && content_range_start(stream.header("content-range")) == Some(offset);
                let start = if append { offset } else { 0 };
                let total = stream.content_length.map(|l| l + start);
                write_body(stream, &path, start, total, id, &control, &events);
            }
            Ok(stream) => events(DownloadEvent::Done { id, error: Some(format!("HTTP error {}", stream.status)) }),
            Err(e) => events(DownloadEvent::Done { id, error: Some(e.to_string()) }),
        }
    });
}

/// First byte of a `Content-Range: bytes a-b/c` header.
pub fn content_range_start(h: Option<&str>) -> Option<u64> {
    let v = h?.trim().strip_prefix("bytes")?.trim();
    v.split('-').next()?.trim().parse().ok()
}

/// Can this response be resumed with a range request?
pub fn is_resumable(stream: &StreamedResponse) -> bool {
    stream.header("accept-ranges").map(|v| v.to_ascii_lowercase().contains("bytes")).unwrap_or(false) && stream.content_length.is_some() && stream.header("content-encoding").is_none_or(|e| e.trim().eq_ignore_ascii_case("identity"))
}

fn save_stream(stream: StreamedResponse, source: EntrySource, id: u64, path: Option<PathBuf>, prefs: &DownloadPrefs, events: &dyn Fn(DownloadEvent)) {
    let filename = stream.suggested_filename();
    // With a prompt, the UI prepares the chosen folder. In particular
    // this worker may have outlived its private window.
    if !prefs.ask { let _ = std::fs::create_dir_all(&prefs.dir); }
    let mut path = path.unwrap_or_else(|| unique_path(&prefs.dir, &filename));
    if prefs.ask {
        let (tx, rx) = std::sync::mpsc::channel();
        events(DownloadEvent::Ask { url: stream.url.to_string(), suggested: path.clone(), reply: tx });
        match rx.recv_timeout(Duration::from_secs(1800)) {
            Ok(Some(p)) => path = p,
            _ => return, // cancelled (nothing was listed yet)
        }
    }
    let control = DownloadControl::default();
    let total = stream.content_length;
    events(DownloadEvent::Started {
        id,
        url: stream.url.to_string(),
        filename: path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or(filename),
        path: path.clone(),
        total,
        resumable: is_resumable(&stream),
        control: control.clone(),
        source,
    });
    write_body(stream, &path, 0, total, id, &control, events);
}

/// Stream the body into `path` (appending after `start` bytes), with
/// progress, pause and cancel.
fn write_body(mut stream: StreamedResponse, path: &PathBuf, start: u64, total: Option<u64>, id: u64, control: &DownloadControl, events: &dyn Fn(DownloadEvent)) {
    let file = if start > 0 { std::fs::OpenOptions::new().append(true).open(path) } else { std::fs::File::create(path) };
    let mut file = match file {
        Ok(f) => f,
        Err(e) => return events(DownloadEvent::Done { id, error: Some(format!("cannot write {}: {e}", path.display())) }),
    };
    // Before the contents: a download that stops half way has the mark too.
    rabbithole_engine::net::origin_mark::mark(path, &stream.url);
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = start;
    let mut last = Instant::now();
    let mut last_done = done;
    loop {
        if control.cancel.load(Ordering::SeqCst) {
            drop(file);
            let _ = std::fs::remove_file(path);
            return events(DownloadEvent::Done { id, error: Some("cancelled".into()) });
        }
        if control.pause.load(Ordering::SeqCst) {
            let _ = file.flush();
            return events(DownloadEvent::Paused { id, done });
        }
        let n = match stream.reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                let _ = file.flush();
                return events(DownloadEvent::Done { id, error: Some(e.to_string()) });
            }
        };
        if let Err(e) = file.write_all(&buf[..n]) {
            return events(DownloadEvent::Done { id, error: Some(e.to_string()) });
        }
        done += n as u64;
        if last.elapsed() >= Duration::from_millis(100) || done - last_done >= 512 * 1024 {
            last = Instant::now();
            last_done = done;
            events(DownloadEvent::Progress { id, done, total });
        }
    }
    let _ = file.flush();
    events(DownloadEvent::Progress { id, done, total: total.or(Some(done)) });
    events(DownloadEvent::Done { id, error: None });
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn content_range() {
        assert_eq!(content_range_start(Some("bytes 100-999/1000")), Some(100));
        assert_eq!(content_range_start(Some("bytes */1000")), None);
        assert_eq!(content_range_start(None), None);
    }

    /// A local HTTP server that honours `Range`: pause after the first
    /// chunk, resume, and get the exact bytes.
    #[test]
    fn pause_and_resume_with_ranges() {
        use std::net::TcpListener;
        let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = body.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming().take(2) {
                let mut s = conn.unwrap();
                let mut req = Vec::new();
                let mut b = [0u8; 1];
                while !req.ends_with(b"\r\n\r\n") {
                    if s.read(&mut b).unwrap_or(0) == 0 {
                        break;
                    }
                    req.push(b[0]);
                }
                let text = String::from_utf8_lossy(&req).to_ascii_lowercase();
                let start = text.lines().find_map(|l| l.strip_prefix("range: bytes=")).and_then(|r| r.trim_end_matches('-').trim().trim_end_matches('-').parse::<usize>().ok());
                let (status, part) = match start {
                    Some(st) => (format!("206 Partial Content\r\nContent-Range: bytes {st}-{}/{}", served.len() - 1, served.len()), &served[st..]),
                    None => ("200 OK".to_string(), &served[..]),
                };
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n", part.len());
                let _ = s.write_all(head.as_bytes());
                // Slow first response so the pause lands mid-way.
                for chunk in part.chunks(16 * 1024) {
                    if s.write_all(chunk).is_err() {
                        break;
                    }
                    if start.is_none() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        });
        let dir = std::env::temp_dir().join(format!("rh-dl-resume-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut loader = Loader::default();
        loader.fetcher = rabbithole_engine::net::Fetcher::isolated();
        let prefs = DownloadPrefs { dir: dir.clone(), ask: false, next_id: Arc::new(AtomicU64::new(1)) };
        let (tx, rx) = std::sync::mpsc::channel::<DownloadEvent>();
        let url = Url::parse(&format!("http://127.0.0.1:{port}/data.bin")).unwrap();
        let tx1 = tx.clone();
        spawn_download(loader.clone(), Request::get(url.clone()), prefs, move |e| {
            let _ = tx1.send(e);
        });
        let mut control = None;
        let mut path = None;
        let mut paused_at = None;
        while let Ok(e) = rx.recv_timeout(Duration::from_secs(10)) {
            match e {
                DownloadEvent::Started { control: c, path: p, resumable, .. } => {
                    assert!(resumable);
                    c.pause.store(true, Ordering::SeqCst);
                    control = Some(c);
                    path = Some(p);
                }
                DownloadEvent::Paused { done, .. } => {
                    paused_at = Some(done);
                    break;
                }
                DownloadEvent::Done { error, .. } => panic!("finished before pausing: {error:?}"),
                _ => {}
            }
        }
        let paused_at = paused_at.expect("paused");
        assert!(paused_at < body.len() as u64);
        let control = control.unwrap();
        control.pause.store(false, Ordering::SeqCst);
        let path = path.unwrap();
        spawn_resume(loader, url, EntrySource::default(), path.clone(), 1, control, move |e| {
            let _ = tx.send(e);
        });
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).expect("resume events") {
                DownloadEvent::Done { error, .. } => {
                    assert_eq!(error, None);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(std::fs::read(&path).unwrap(), body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The mark the system keeps with the file, as it stored it.
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn origin_mark(path: &std::path::Path) -> Option<String> {
        #[cfg(windows)]
        return std::fs::read_to_string(format!("{}:Zone.Identifier", path.display())).ok();
        #[cfg(target_os = "macos")]
        {
            let out = std::process::Command::new("/usr/bin/xattr").args(["-p", "com.apple.quarantine"]).arg(path).output().unwrap();
            out.status.success().then(|| String::from_utf8(out.stdout).unwrap())
        }
    }

    /// Nothing but the fixed parts: no address of a page or of the file.
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn is_plain_mark(mark: &str) {
        #[cfg(windows)]
        assert_eq!(mark, "[ZoneTransfer]\r\nZoneId=3\r\n");
        #[cfg(target_os = "macos")]
        {
            let parts: Vec<_> = mark.trim_end().split(';').collect();
            assert_eq!((parts.len(), parts[0], parts[2], parts[3]), (4, "0081", "RabbitHole", ""), "{mark}");
            assert!(parts[1].len() == 8 && u32::from_str_radix(parts[1], 16).is_ok(), "{mark}");
        }
    }

    /// The download function of a normal window and of a private one, each
    /// with an address that has a user name, a password and a query.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn the_mark_of_a_download_holds_no_address_in_a_normal_or_private_window() {
        use crate::gui::{content::FromContent, App, GuiOptions};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let mut stream = stream.unwrap();
                let (mut request, mut byte) = (Vec::new(), [0u8; 1]);
                while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) > 0 {
                    request.push(byte[0]);
                }
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\nbytes");
            }
        });
        for private in [false, true] {
            let owner = crate::profile::PrivateProfile::new().unwrap();
            let dir = owner.profile().dir.join("saved");
            std::fs::create_dir_all(&dir).unwrap();
            let settings = crate::settings::Settings { download_dir: dir.display().to_string(), ..Default::default() };
            let (tx, rx) = std::sync::mpsc::channel();
            let options = GuiOptions { private, new_window: true, from_page: None };
            let mut app = App::with_settings(Vec::new(), options, owner.profile(), Arc::new(move |_, _, message| { let _ = tx.send(message); }), settings);
            assert_eq!(app.options.private, private);
            app.start_download(Url::parse(&format!("http://name:password@127.0.0.1:{port}/f.bin?token=secret#part")).unwrap());
            let mut saved = None;
            loop {
                match rx.recv_timeout(Duration::from_secs(20)).expect("the download ends") {
                    FromContent::Download(DownloadEvent::Started { path, .. }) => saved = Some(path),
                    FromContent::Download(DownloadEvent::Done { error, .. }) => break assert_eq!(error, None, "private={private}"),
                    _ => {}
                }
            }
            let path = saved.unwrap();
            assert!(path.starts_with(&dir) && std::fs::read(&path).unwrap() == b"bytes");
            is_plain_mark(&origin_mark(&path).expect("a mark"));
        }
    }

    /// A page's `blob:` URL, which the page's own process answers.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_download_from_a_blob_has_the_mark_without_an_address() {
        let dir = std::env::temp_dir().join(format!("rh-dl-blob-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let url = Url::parse_absolute("blob:https://user.example.test/0b1c-secret").unwrap();
        let response = Response {
            url: url.clone(),
            opaque: false,
            status: 200,
            content_type: "application/octet-stream".into(),
            charset: None,
            body: b"bytes".to_vec(),
            headers: Vec::new(),
            status_text: None,
            from: None,
        };
        let job = LoadJob {
            loader: Loader::default(),
            request: Request::get(url),
            response: Some(response),
            viewport: Viewport { width: 800.0, height: 600.0 },
            downloads: DownloadPrefs { dir: dir.clone(), ask: false, next_id: Arc::new(AtomicU64::new(1)) },
            download_hook: None,
        };
        let events = std::sync::Mutex::new(Vec::new());
        run(job, |_| {}, |event| events.lock().unwrap().push(event));
        let events = events.into_inner().unwrap();
        assert!(events.iter().any(|e| matches!(e, DownloadEvent::Done { error: None, .. })), "{events:?}");
        let path = events.iter().find_map(|e| match e { DownloadEvent::Started { path, .. } => Some(path.clone()), _ => None }).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"bytes");
        is_plain_mark(&origin_mark(&path).expect("a mark"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A server, by an address with a user name, a password and a query; a
    /// page's `data:` URL; and a copy of a local file.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_download_has_the_mark_of_the_system_and_a_local_copy_has_none() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut s = listener.accept().unwrap().0;
            let mut request = Vec::new();
            let mut b = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") && s.read(&mut b).unwrap_or(0) > 0 {
                request.push(b[0]);
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\nbytes");
        });
        let dir = std::env::temp_dir().join(format!("rh-dl-mark-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let save = |url: &str, name: &str| {
            let stream = match rabbithole_engine::net::Fetcher::isolated().request_stream(&Request::get(Url::parse_absolute(url).unwrap()).from_client(rabbithole_engine::net::Initiator::Browser)) {
                Ok(stream) => stream,
                Err(e) => panic!("{url}: {e}"),
            };
            let (tx, rx) = std::sync::mpsc::channel();
            let path = dir.join(name);
            write_body(stream, &path, 0, None, 1, &DownloadControl::default(), &|e| { let _ = tx.send(e); });
            assert!(rx.try_iter().any(|e| matches!(e, DownloadEvent::Done { error: None, .. })));
            assert_eq!(std::fs::read(&path).unwrap(), b"bytes");
            origin_mark(&path)
        };
        for mark in [save(&format!("http://name:password@127.0.0.1:{port}/a?token=secret#part"), "web.bin"), save("data:application/octet-stream,bytes", "data.bin")] {
            is_plain_mark(&mark.expect("a mark"));
        }
        let local = dir.join("local.txt");
        std::fs::write(&local, b"bytes").unwrap();
        let local = format!("file:///{}", local.display().to_string().replace('\\', "/").trim_start_matches('/'));
        assert_eq!(save(&local, "copy.txt"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
