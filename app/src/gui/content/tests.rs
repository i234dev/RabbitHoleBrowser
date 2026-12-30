//! Headless tests of the content-thread protocol: the test plays the UI
//! thread, sending messages and checking what comes back (and that it
//! never has to wait for a busy page).

use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rabbithole_engine::gfx::Color;
use rabbithole_engine::net::{Request, Url};

mod animated_idle;
mod backdrop_scroll;
mod clear;
mod consent;
mod controls;
mod vertical_scroll;
mod editing;
mod field_menu;
pub(in crate::gui) mod far;
mod feeds;
mod fixed_reuse;
mod focus;
mod font_scopes;
mod keyboard_scroll;
mod anim_rects;
mod overlays;
mod paint_skip;
mod popups;
mod scale_anim;
mod selection;
mod service_workers;
mod sso;
mod scroll_events;
mod scroll_ahead;
mod scroll_batch;
mod scroll_reuse;
mod spa;
mod staying;
mod throttle;
mod touch;
mod caret_cost;
mod touch_areas;
mod tiled_base;
mod tiled_transport;
mod translucent_canvas;
mod layer_tiles;
mod fixed_patch;
mod hidden_release;
mod gpu_anim;
mod network_wake;
mod scroller_tiles;
mod video_press;
mod video_ring;
mod overlay_bench;
mod frame_memory;

/// Messages received by the fake UI: (when, tab id, message).
type Received = Receiver<(Instant, u64, FromContent)>;

/// A tab id that no other test uses (from 20000 up). Tests that read the
/// process-wide paint statistics (`TEST_PAINT_STATS`, keyed by tab id) must
/// take their id from here or from a range of their own: two tests with the
/// same id add to each other's counts when they run in parallel.
fn unique_tab() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(20_000);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The fake UI's sink. A tile frame (`RH_TILES=1`, or a test that switched
/// the tiles on) arrives as the canvas frame it stands for: most tests read
/// the canvas.
fn sink() -> (Sink, Received) {
    make_sink(true)
}

/// The sink of the tests of the tile frames themselves: frames arrive as sent.
fn sink_raw() -> (Sink, Received) {
    make_sink(false)
}

fn make_sink(flatten: bool) -> (Sink, Received) {
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let sink: Sink = Arc::new(move |tab, _epoch, msg| {
        let msg = match msg {
            FromContent::Frame(f) if flatten && f.tiles.is_some() => {
                // As the process of a page does when it sends one canvas: that
                // picture of a blurred box is good at one scroll only.
                if !f.filters_nothing() { note_still(tab, true); }
                FromContent::Frame(f.flattened())
            }
            other => other,
        };
        let _ = tx.lock().unwrap().send((Instant::now(), tab, msg));
    });
    (sink, rx)
}

fn config(view: ViewSize) -> ContentConfig {
    let dir = std::env::temp_dir().join(format!("rh-content-test-{}", std::process::id()));
    ContentConfig {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        embedding: None,
        window_context: None,
        loader: rabbithole_engine::Loader::new(),
        settings: ContentSettings { download_dir: dir, ..ContentSettings::new(true, true, false) },
        local_storage: Arc::new(Mutex::new(rabbithole_engine::LocalStorage::default())),
        session_storage: Default::default(),
        indexed_db: Default::default(),
        cache_storage: Default::default(),
        next_download_id: Arc::new(AtomicU64::new(1)),
        view,
        system_fonts: false,
        console_to_stderr: false,
        download: None,
        #[cfg(target_os = "android")]
        embedding: None,
        site: None,
    }
}

fn spawn(tab: u64, sink: &Sink) -> ContentHandle {
    let view = ViewSize::new(800, 600, 1.0);
    let h = ContentHandle::spawn(tab, 1, config(view), sink.clone());
    h.send(ToContent::SetActive(true));
    h
}

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

fn load(h: &ContentHandle, html: &str) {
    h.send(ToContent::LoadHtml { html: html.to_string(), url: url("https://example.test/"), push_history: true });
}

/// Wait for a message of `tab` matching `pred`, returning it.
fn wait_for(rx: &Received, tab: u64, timeout: Duration, mut pred: impl FnMut(&FromContent) -> bool) -> Option<(Instant, FromContent)> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok((t, id, msg)) if id == tab && pred(&msg) => return Some((t, msg)),
            Ok((_, id, msg)) if std::env::var_os("RH_TEST_TRACE").is_some() => eprintln!("[skip] tab {id}: {msg:?}"),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
}

fn is_frame(m: &FromContent) -> bool {
    matches!(m, FromContent::Frame(_))
}

/// How long a test waits for a content thread to become idle.
const IDLE_LIMIT: Duration = Duration::from_secs(60);

/// The frames `tab` sends until its content thread is idle: everything sent to
/// it before has been handled, no paint is pending and no tiles are left to
/// raster or to send (see `ToContent::TestIdle`). A page whose timers or
/// animations never end is never idle: pass `timers` false to wait for the
/// rest only, between two of their steps.
fn frames_until(h: &ContentHandle, rx: &Received, tab: u64, timers: bool) -> Vec<Frame> {
    frames_until_only(h, rx, tab, timers, "")
}

/// [`frames_until`], or until `fine` is all that is left to be done.
fn frames_until_only(h: &ContentHandle, rx: &Received, tab: u64, timers: bool, fine: &str) -> Vec<Frame> {
    let (reply, idle) = std::sync::mpsc::channel();
    h.send(ToContent::TestIdle { reply, timers });
    let deadline = Instant::now() + IDLE_LIMIT;
    let mut left = "no answer yet";
    let mut frames = Vec::new();
    loop {
        let done = match idle.recv_timeout(Duration::from_millis(10)) {
            Ok(Ok(())) => true,
            Ok(Err(what)) => {
                left = what;
                what == fine
            }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => panic!("tab {tab}: the content thread ended while a test waited for it ({left})"),
        };
        // (A frame is sent before the answer that follows it.)
        while let Ok((_, id, msg)) = rx.try_recv() {
            if let FromContent::Frame(f) = msg {
                if id == tab {
                    frames.push(f);
                }
            }
        }
        if done {
            return frames;
        }
        assert!(Instant::now() < deadline, "tab {tab}: not idle after {IDLE_LIMIT:?}, still waiting for {left}");
    }
}

/// The last frame `tab` sends until it is idle, if it sends any (see [`frames_until`]).
fn settle(h: &ContentHandle, rx: &Received, tab: u64) -> Option<Frame> {
    frames_until(h, rx, tab, true).pop()
}

const TALL: &str = "<html><body style='margin:0'><div style='height:5000px;background:linear-gradient(red,blue)'>tall</div></body></html>";

/// A Rust panic on a content thread is reported as `Crashed` (instead of
/// the tab silently freezing or the process going down), and other tabs
/// keep working.
#[test]
fn content_thread_panic_reports_crash() {
    let (sink, rx) = sink();
    let h = spawn(41, &sink);
    let other = spawn(42, &sink);
    load(&h, "<p>hello</p>");
    assert!(wait_for(&rx, 41, Duration::from_secs(20), is_frame).is_some(), "first frame");
    h.send(ToContent::Crash);
    let crashed = wait_for(&rx, 41, Duration::from_secs(20), |m| matches!(m, FromContent::Crashed(_)));
    match crashed {
        Some((_, FromContent::Crashed(reason))) => assert!(reason.contains("deliberate content thread crash") && reason.contains("worker.rs"), "{reason}"),
        _ => panic!("no Crashed message"),
    }
    load(&other, "<p>still alive</p>");
    assert!(wait_for(&rx, 42, Duration::from_secs(20), is_frame).is_some(), "other tab keeps painting");
}

#[test]
fn a_tab_sent_to_the_background_asks_for_a_purge() {
    // Dropping the hidden tab's paint cache frees memory the allocator keeps
    // resident until it is purged (S8 idle renderers held ~20 MB free).
    let (sink, rx) = sink();
    let h = spawn(61, &sink);
    load(&h, "<p>hello</p>");
    assert!(wait_for(&rx, 61, Duration::from_secs(20), is_frame).is_some(), "first frame");
    let before = crate::gui::memlog::purge_requests();
    h.send(ToContent::SetActive(false));
    let deadline = Instant::now() + Duration::from_secs(10);
    while crate::gui::memlog::purge_requests() == before && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(crate::gui::memlog::purge_requests() > before, "no purge was requested when the tab went to the background");
}

#[test]
fn first_frame_and_commit_for_html() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<html><head><title>Hi</title></head><body><p>hello</p></body></html>");
    let (_, c) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Committed { .. })).expect("commit");
    match c {
        FromContent::Committed { url, title, push_history, .. } => {
            assert_eq!(url.host, "example.test");
            assert_eq!(title, "Hi");
            assert!(push_history);
        }
        _ => unreachable!(),
    }
    let (_, f) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    let FromContent::Frame(f) = f else { unreachable!() };
    assert_eq!(f.canvas.width, 800);
    assert!(f.canvas.height >= 600);
    assert_eq!(f.canvas.data.len(), (f.canvas.width * f.canvas.height) as usize);
}

#[test]
fn returning_to_the_text_view_commits_in_its_own_entry() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<p>text</p>");
    let commit = || wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Committed { .. })).expect("commit").1;
    commit();
    for push in [false, true] {
        h.send(ToContent::ShowText { push_history: push });
        let FromContent::Committed { url, push_history, source, .. } = commit() else { unreachable!() };
        assert_eq!(url, crate::gui::about_page("text"));
        assert_eq!(push_history, push);
        assert_eq!(source, EntrySource::default());
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn remote_frame_placement_precedes_each_matching_raster() {
    use rabbithole_engine::net::{BrokeredResponse, BrokeredSocket, FetchError, NetworkBroker, RedirectCheck, Response};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct DenyNetwork(AtomicUsize);
    impl NetworkBroker for DenyNetwork {
        fn run(&self, _: &Request, _: bool, _: Option<&RedirectCheck>) -> Result<BrokeredResponse, FetchError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Err(FetchError::Other("unexpected network request".into()))
        }
        fn read_file(&self, _: &Url) -> Result<Response, FetchError> {
            Err(FetchError::Other("unexpected file request".into()))
        }
        fn websocket_connect(&self, _: &Url, _: &[String], _: &rabbithole_engine::net::Initiator) -> Result<BrokeredSocket, String> {
            Err("unexpected WebSocket request".into())
        }
    }

    let broker = Arc::new(DenyNetwork::default());
    let mut config = config(ViewSize::new(480, 320, 1.0));
    config.site = Some("https://example.test".into());
    config.loader.fetcher.network_broker = Some(broker.clone());
    let (sink, rx) = sink();
    let tab = 419;
    let handle = ContentHandle::spawn(tab, 1, config, sink);
    handle.send(ToContent::SetActive(true));
    // Give the parent a local icon so even its ordinary /favicon.ico
    // request cannot mask an unexpected iframe load in this process.
    load(&handle, concat!(
        "<link rel='icon' href='data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw=='>",
        "<iframe id='child' style='display:block;width:120px;height:80px;border:0' src='https://child.test/doc'></iframe>",
    ));

    let placement = |expected_width| {
        let (_, FromContent::RemoteFrames(snapshot)) = wait_for(&rx, tab, Duration::from_secs(10), |msg| {
            matches!(msg, FromContent::RemoteFrames(snapshot) if snapshot.frames.first().is_some_and(|frame| frame.rect.w == expected_width))
        }).expect("remote placement") else { unreachable!() };
        let (_, FromContent::Frame(frame)) = wait_for(&rx, tab, Duration::from_secs(10), is_frame).expect("raster after placement") else { unreachable!() };
        assert_eq!(frame.remote_revision, snapshot.revision);
        snapshot
    };
    let initial = placement(120.0);
    let first = &initial.frames[0];
    assert_eq!(first.request.url, url("https://child.test/doc"));
    assert!(!first.placement_only);

    handle.send(ToContent::Eval("document.getElementById('child').setAttribute('style','display:block;width:180px;height:80px;border:0')".into()));
    let resized = placement(180.0);
    assert!(resized.revision > initial.revision);
    assert_eq!((resized.frames[0].id, resized.frames[0].navigation), (first.id, first.navigation));
    assert!(resized.frames[0].placement_only);
    assert_eq!(broker.0.load(Ordering::Relaxed), 0);
}

#[test]
fn frames_are_overscanned_for_ui_scrolling() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, TALL);
    let (_, f) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    let FromContent::Frame(f) = f else { unreachable!() };
    // Painted below the viewport so the UI can scroll before a repaint.
    assert!(f.covered().bottom() >= 600.0 + 250.0, "{:?}", f.covered());
    assert!((f.content.1 - 5000.0).abs() < 1.0);
    // The UI scrolls a little: the frame still covers it (no repaint
    // needed); scrolling far away gets a new frame around the new spot.
    h.send(ToContent::Scroll { x: 0.0, y: 3000.0 });
    let (_, f2) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("repaint after a long scroll");
    let FromContent::Frame(f2) = f2 else { unreachable!() };
    let c = f2.covered();
    assert!(c.y <= 3000.0 && c.bottom() >= 3600.0, "{c:?}");
    assert_eq!(f2.scroll, (0.0, 3000.0));
}

/// The acceptance test for the threading: while one tab runs a script
/// that blocks its thread (`while (Date.now() < t) {}`), the UI never
/// waits, another tab keeps answering with frames, and the busy tab is
/// reported as busy (for the "not responding" bar).
#[test]
fn frames_keep_arriving_while_a_slow_script_runs() {
    let (sink, rx) = sink();
    let slow = spawn(1, &sink);
    let other = spawn(2, &sink);
    load(&other, TALL);
    wait_for(&rx, 2, Duration::from_secs(10), is_frame).expect("other tab first frame");
    load(&slow, "<html><body><p>slow</p><script>var t = Date.now() + 1500; while (Date.now() < t) {}</script></body></html>");

    // Wait until the slow tab is inside its script.
    let start = Instant::now();
    while slow.busy_for().map(|d| d < Duration::from_millis(200)).unwrap_or(true) {
        assert!(start.elapsed() < Duration::from_secs(10), "slow tab never got busy");
        std::thread::sleep(Duration::from_millis(5));
    }
    let busy_since = slow.busy_since();
    // Meanwhile: scroll the other tab several times; every scroll far
    // enough away is answered with a frame quickly.
    let mut answered = 0;
    let mut worst = Duration::ZERO;
    for i in 1..=4 {
        let y = (i * 1100) as f32;
        let sent = Instant::now();
        other.send(ToContent::Scroll { x: 0.0, y });
        let (t, _) = wait_for(&rx, 2, Duration::from_secs(2), |m| matches!(m, FromContent::Frame(f) if f.scroll.1 == y)).expect("frame from the other tab while the slow script runs");
        worst = worst.max(t.duration_since(sent));
        answered += 1;
        // Sending never blocked the "UI" thread.
        assert!(sent.elapsed() < Duration::from_secs(2));
    }
    assert_eq!(answered, 4);
    assert!(worst < Duration::from_millis(1000), "other tab answered in {worst:?}");
    // The slow tab is still in the same task: hang detection sees it.
    assert_eq!(slow.busy_since(), busy_since, "slow tab finished too early for the test to mean anything");
    assert!(slow.busy_for().unwrap() >= Duration::from_millis(200));

    // Once the script ends, the slow tab paints and answers again.
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("slow tab frame after its script");
    slow.send(ToContent::Eval("1 + 1".into()));
    let (_, r) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::EvalResult(_))).expect("eval result");
    let FromContent::EvalResult(r) = r else { unreachable!() };
    assert_eq!(r.trim(), "2");
    assert!(slow.busy_for().map(|d| d < Duration::from_secs(1)).unwrap_or(true));
}

/// A page that was idle and starts a long task tells the UI, which sleeps
/// while nobody touches the screen.
#[test]
fn a_tab_that_starts_to_hang_is_reported_once_and_an_idle_one_never() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<html><body><p>idle</p></body></html>");
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    assert!(wait_for(&rx, 1, Duration::from_secs(4), |m| matches!(m, FromContent::Hanging)).is_none(), "an idle page");
    h.send(ToContent::Eval("{ const t = Date.now(); while (Date.now() - t < 6000); }".into()));
    wait_for(&rx, 1, Duration::from_secs(30), |m| matches!(m, FromContent::Hanging)).expect("a report");
    assert!(h.busy_for().is_some_and(|d| d >= crate::gui::HANG_AFTER), "{:?}", h.busy_for());
    let (_, next) = wait_for(&rx, 1, Duration::from_secs(30), |m| matches!(m, FromContent::Hanging | FromContent::EvalResult(_))).expect("the task ends");
    assert!(matches!(next, FromContent::EvalResult(_)), "reported twice");
}

#[test]
fn pointer_leave_clears_the_hover_info() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<html><body style='margin:0'><a href='/next' style='display:block;height:50px'>next</a></body></html>");
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    let mods = rabbithole_engine::Modifiers::default();
    h.send(ToContent::PointerMove { x: 10.0, y: 10.0, mods });
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Hover { link: Some(_), .. })).expect("hover");
    h.send(ToContent::PointerLeave { mods });
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Hover { link: None, cursor: "default" })).expect("hover cleared");
}

#[test]
fn clicking_a_link_asks_the_ui_to_navigate() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<html><body style='margin:0'><a href='/next' style='display:block;height:50px'>next</a></body></html>");
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    let mods = rabbithole_engine::Modifiers::default();
    h.send(ToContent::PointerMove { x: 10.0, y: 10.0, mods });
    let (_, hover) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Hover { .. })).expect("hover");
    match hover {
        FromContent::Hover { cursor, link } => {
            assert_eq!(cursor, "pointer");
            assert_eq!(link.map(|u| u.path), Some("/next".to_string()));
        }
        _ => unreachable!(),
    }
    h.send(ToContent::PointerDown { x: 10.0, y: 10.0, button: 0, mods, click_count: 1 });
    h.send(ToContent::PointerUp { x: 10.0, y: 10.0, button: 0, mods, inside: true });
    let (_, nav) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Navigate { .. })).expect("navigation request");
    match nav {
        FromContent::Navigate { request, push_history } => {
            assert_eq!(request.url.to_string(), "https://example.test/next");
            assert!(push_history);
        }
        _ => unreachable!(),
    }
}

#[test]
fn typing_into_a_text_field() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<html><body style='margin:0'><input id=q style='width:200px;height:30px'><script>var n = 0; document.getElementById('q').addEventListener('input', function () { n++; });</script></body></html>");
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    let mods = rabbithole_engine::Modifiers::default();
    h.send(ToContent::PointerDown { x: 20.0, y: 10.0, button: 0, mods, click_count: 1 });
    h.send(ToContent::PointerUp { x: 20.0, y: 10.0, button: 0, mods, inside: true });
    for c in ["r", "h"] {
        h.send(ToContent::Key(KeyInput { key: c.into(), code: format!("Key{}", c.to_uppercase()), text: Some(c.into()), pressed: true, ..Default::default() }));
    }
    let (_, st) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::State(s) if s.editing)).expect("editing state");
    let _ = st;
    h.send(ToContent::Eval("document.getElementById('q').value + ':' + n".into()));
    let (_, r) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::EvalResult(_))).expect("eval");
    let FromContent::EvalResult(r) = r else { unreachable!() };
    assert_eq!(r.trim(), "'rh:2'");
}

/// Dragging over text starts a selection, and the page still gets the
/// pointer moves (drag-to-pan widgets): they used to stop at the drag
/// threshold. A `wheel` the page cancels doesn't scroll it, and the page
/// state tells the UI to route the wheel through the page.
#[test]
fn drags_report_moves_and_wheels_reach_the_page() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(
        &h,
        "<html><body style='margin:0;height:3000px'><p id=t style='margin:0;font-size:40px'>drag over this text</p><script>\
         var moves = 0, wheels = []; var t = document.getElementById('t');\
         t.addEventListener('pointermove', function (e) { if (e.buttons) moves++; });\
         t.addEventListener('wheel', function (e) { wheels.push(e.deltaY); e.preventDefault(); }, { passive: false });\
         </script></body></html>",
    );
    // (The state goes out with the first frame, before it.)
    let (_, st) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::State(s) if s.wheel_blocking)).expect("wheel state");
    let FromContent::State(st) = st else { unreachable!() };
    assert!(st.wheel_listeners && st.wheel_blocking);
    let mods = rabbithole_engine::Modifiers::default();
    h.send(ToContent::PointerDown { x: 10.0, y: 20.0, button: 0, mods, click_count: 1 });
    for i in 1..=5 {
        h.send(ToContent::PointerMove { x: 10.0 + 30.0 * i as f32, y: 20.0, mods });
        // One move at a time (queued moves are coalesced).
        h.send(ToContent::Eval("0".into()));
        wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::EvalResult(_))).expect("eval");
    }
    h.send(ToContent::PointerUp { x: 160.0, y: 20.0, button: 0, mods, inside: true });
    h.send(ToContent::Wheel { x: 20.0, y: 20.0, dx: 0.0, dy: 120.0, mods, scrolled: false, precise: false });
    h.send(ToContent::Eval("moves + ':' + wheels.join(',')".into()));
    let (_, r) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::EvalResult(_))).expect("eval");
    let FromContent::EvalResult(r) = r else { unreachable!() };
    assert_eq!(r.trim(), "'5:120'");
}

const CANCELLING_WHEEL: &str = "<html><body style='margin:0'><div id=b style='width:300px;height:100px;overflow:auto'><div style='height:1000px'>inner</div></div><div style='height:3000px'>tall</div><script>\
     var wheels = 0; document.addEventListener('wheel', function (e) { wheels++; e.preventDefault(); }, { passive: false });\
     </script></body></html>";

fn eval_number(h: &ContentHandle, rx: &Received, src: &str) -> f32 {
    h.send(ToContent::Eval(src.into()));
    let (_, r) = wait_for(rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::EvalResult(_))).expect("eval");
    let FromContent::EvalResult(r) = r else { unreachable!() };
    r.trim().trim_matches('\'').parse().unwrap_or_else(|_| panic!("not a number: {r:?}"))
}

/// A touch scroll over an inner container never reaches a script's
/// `wheel` listener (even one that cancels), scrolls the container, and
/// hands the step back to the page once the container is at its end.
#[test]
fn touch_scroll_skips_wheel_events_and_chains_to_the_page() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, CANCELLING_WHEEL);
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    h.send(ToContent::TouchScroll { x: 20.0, y: 20.0, dx: 0.0, dy: 50.0 });
    assert_eq!(eval_number(&h, &rx, "document.getElementById('b').scrollTop"), 50.0);
    h.send(ToContent::TouchScroll { x: 20.0, y: 20.0, dx: 0.0, dy: 5000.0 });
    assert_eq!(eval_number(&h, &rx, "document.getElementById('b').scrollTop"), 900.0);
    while rx.try_recv().is_ok() {}
    h.send(ToContent::TouchScroll { x: 20.0, y: 20.0, dx: 0.0, dy: 40.0 });
    let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::ScrollBy { .. })).expect("chained to the page");
    match m {
        FromContent::ScrollBy { dx, dy, precise: false } => assert_eq!((dx, dy), (0.0, 40.0)),
        _ => unreachable!(),
    }
    assert_eq!(eval_number(&h, &rx, "wheels"), 0.0);
}

const FRAME_PAGE: &str = "<html><body style='margin:0'>\
     <iframe id=f srcdoc=\"<body style='margin:0'><div style='height:1000px'>tall</div></body>\" style='display:block;width:300px;height:100px;border:0'></iframe>\
     <div style='height:3000px'>tall</div></body></html>";

/// (Blocks: under an inline video there is room for the descenders of the
/// text, by which the frame would scroll.)
const VIDEO_FRAME_PAGE: &str = "<html><body style='margin:0'>\
     <iframe id=f srcdoc=\"<body style='margin:0'><video controls width=300 height=100 style='display:block'></video></body>\" style='display:block;width:300px;height:100px;border:0'></iframe>\
     <div style='height:3000px'>tall</div></body></html>";

const FULL_FRAME_PAGE: &str = "<html><body style='margin:0'>\
     <iframe id=f srcdoc=\"<body style='margin:0'><video controls style='display:block;width:100%;height:100%'></video></body>\" style='display:block;width:800px;height:600px;border:0'></iframe>\
     <div style='height:3000px'>tall</div></body></html>";

fn frame_with(rx: &Received, pred: impl Fn(&Frame) -> bool) -> bool {
    wait_for(rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Frame(f) if pred(f))).is_some()
}

/// A scrollable iframe document is reported as a scroll container, so a
/// touch drag over it takes the content route.
#[test]
fn wheel_routing_preserves_device_steps_when_inner_scrolling_is_exhausted() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<body style='margin:0'><div style='overflow:auto;width:200px;height:80px'><div style='height:400px'></div></div></body>");
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    for precise in [true, false] {
        h.send(ToContent::Wheel { x: 20., y: 20., dx: 0., dy: -12.5, mods: Modifiers::default(), scrolled: false, precise });
        let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::ScrollBy { .. })).expect("chain");
        let FromContent::ScrollBy { dx, dy, precise: returned } = m else { unreachable!() };
        assert_eq!((dx, dy, returned), (0., -12.5, precise));
    }
}

#[test]
fn wheel_routing_only_advertises_user_scrollable_axes() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<!doctype html><body style='margin:0'><style>section{width:200px;height:80px}section div{width:400px;height:200px}</style>\
        <section style='overflow:hidden'><div></div></section>\
        <section style='overflow-x:auto;overflow-y:hidden'><div></div></section>\
        <section style='overflow-x:hidden;overflow-y:scroll'><div></div></section>\
        <section style='overflow:auto'><div></div></section><div style='height:3000px'></div>");
    let (_, FromContent::Frame(f)) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame") else { unreachable!() };
    for (y, x_scroll, y_scroll) in [(20., false, false), (100., true, false), (180., false, true), (260., true, true)] {
        let over = |vertical| f.scroll_container_at_axis((20., y), (0., 0.), vertical);
        assert_eq!((over(false), over(true)), (x_scroll, y_scroll), "y={y}");
    }
}

#[test]
fn wheel_routing_uses_physical_axes_and_bounds_inside_a_vertical_rail() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<!doctype html><body style='margin:0'><div style='height:60px'></div>\
        <div id=rail style='writing-mode:vertical-rl;overflow-x:auto;overflow-y:hidden;width:210px;height:80px'>\
          <div style='width:450px;height:300px'></div>\
        </div><div style='height:3000px'></div>");
    let (_, FromContent::Frame(f)) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame") else { unreachable!() };
    let inside = (180., 100.);
    assert!(f.scroll_container_at_axis(inside, (0., 0.), false));
    assert!(!f.scroll_container_at_axis(inside, (0., 0.), true));
    assert!(!f.scroll_container_at((40., 160.), (0., 0.)));
    assert!(f.scroll_container_at_axis((180., 20.), (0., 80.), false));
    h.send(ToContent::TouchScroll { x: inside.0, y: inside.1, dx: -37., dy: 0. });
    assert_eq!(eval_number(&h, &rx, "document.getElementById('rail').scrollLeft"), -37.);
    assert_eq!(eval_number(&h, &rx, "document.getElementById('rail').scrollTop"), 0.);
}

#[test]
fn wheel_routing_finds_the_outer_scroller_on_the_requested_axis() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<!doctype html><body style='margin:0'><div id=outer style='width:250px;height:120px;overflow:auto'>\
        <div id=rail style='overflow-x:auto;overflow-y:hidden;width:200px;height:100px'><div style='width:500px;height:500px'></div></div>\
        <div style='height:800px'></div></div><div style='height:3000px'></div>");
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    assert_eq!(eval_number(&h, &rx, "document.getElementById('rail').scrollTop=7; document.getElementById('rail').scrollTop"), 7.);
    let movement = |dx, dy| h.send(ToContent::TouchScroll { x: 20., y: 20., dx, dy });
    movement(31., 0.);
    assert_eq!(eval_number(&h, &rx, "document.getElementById('rail').scrollLeft"), 31.);
    movement(0., 19.);
    assert_eq!(eval_number(&h, &rx, "document.getElementById('outer').scrollTop"), 19.);
    assert_eq!(eval_number(&h, &rx, "document.getElementById('rail').scrollTop"), 7.);
}

#[test]
fn scrollable_frame_is_a_touch_scroll_container() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, FRAME_PAGE);
    assert!(frame_with(&rx, |f| f.scroll_container_at_axis((20.0, 20.0), (0.0, 0.0), true) && !f.scroll_container_at_axis((20.0, 20.0), (0.0, 0.0), false) && !f.scroll_container_at((20.0, 300.0), (0.0, 0.0))), "iframe document reported, the page below it not");
}

/// A video in a short iframe that cannot scroll does not take the drag.
#[test]
fn video_frame_is_not_a_touch_scroll_container() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, VIDEO_FRAME_PAGE);
    assert!(frame_with(&rx, |f| f.scroll.1 == 0.0 && !f.scroll_container_at((20.0, 20.0), (0.0, 0.0))), "a video in a short frame does not take the drag");
}

/// A touch drag in a scrollable iframe scrolls the frame first and hands
/// the step to the page once the frame is at its end.
#[test]
fn touch_scroll_in_a_frame_scrolls_it_then_chains_to_the_page() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, FRAME_PAGE);
    assert!(frame_with(&rx, |f| f.scroll_container_at((20.0, 20.0), (0.0, 0.0))), "iframe document reported");
    let top = "document.getElementById('f').contentWindow.scrollY";
    h.send(ToContent::TouchScroll { x: 20.0, y: 20.0, dx: 0.0, dy: 50.0 });
    assert_eq!(eval_number(&h, &rx, top), 50.0);
    h.send(ToContent::TouchScroll { x: 20.0, y: 20.0, dx: 0.0, dy: 5000.0 });
    assert_eq!(eval_number(&h, &rx, top), 900.0);
    while rx.try_recv().is_ok() {}
    h.send(ToContent::TouchScroll { x: 20.0, y: 20.0, dx: 0.0, dy: 40.0 });
    let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::ScrollBy { .. })).expect("chained to the page");
    match m {
        FromContent::ScrollBy { dx, dy, precise: false } => assert_eq!((dx, dy), (0.0, 40.0)),
        _ => unreachable!(),
    }
}

/// A drag that starts on a video inside an iframe that cannot scroll (a
/// short one, or one filling the viewport) scrolls the page.
#[test]
fn touch_scroll_over_a_video_frame_scrolls_the_page() {
    for page in [VIDEO_FRAME_PAGE, FULL_FRAME_PAGE] {
        let (sink, rx) = sink();
        let h = spawn(1, &sink);
        load(&h, page);
        wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
        let deadline = Instant::now() + Duration::from_secs(10);
        while eval_number(&h, &rx, "document.getElementById('f').contentDocument.getElementsByTagName('video').length") != 1.0 {
            assert!(Instant::now() < deadline, "the frame's document");
        }
        while rx.try_recv().is_ok() {}
        h.send(ToContent::TouchScroll { x: 20.0, y: 50.0, dx: 0.0, dy: 40.0 });
        let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::ScrollBy { .. })).expect("page scrolls");
        match m {
            FromContent::ScrollBy { dx, dy, precise: false } => assert_eq!((dx, dy), (0.0, 40.0)),
            _ => unreachable!(),
        }
    }
}

/// An iframe whose document is only a few pixels taller than its box does
/// not take touch drags (embeds often are); a clearly scrollable one does.
#[test]
fn barely_overflowing_frame_is_not_a_touch_scroll_container() {
    let doc = |inner: u32| format!("<html><body style='margin:0'><iframe srcdoc=\"<body style='margin:0'><div style='height:{inner}px'>x</div></body>\" style='display:block;width:300px;height:100px;border:0'></iframe><div style='height:3000px'>tall</div></body></html>");
    let (sk, rx) = sink();
    let h = spawn(1, &sk);
    load(&h, &doc(103));
    assert!(frame_with(&rx, |f| f.scroll.1 == 0.0 && !f.scroll_container_at_axis((20.0, 20.0), (0.0, 0.0), true)), "3px overflow ignored");
    let (sk, rx) = sink();
    let h = spawn(1, &sk);
    load(&h, &doc(300));
    assert!(frame_with(&rx, |f| f.scroll_container_at_axis((20.0, 20.0), (0.0, 0.0), true)), "300px overflow offered");
}

/// The UI forgets the page state when a document commits; the worker must
/// send the new document's state again even if it equals the old one's.
#[test]
fn page_state_is_resent_for_each_new_document() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    for round in 0..2 {
        load(&h, CANCELLING_WHEEL);
        wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Committed { .. })).unwrap_or_else(|| panic!("commit {round}"));
        let (_, st) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::State(s) if s.wheel_blocking)).unwrap_or_else(|| panic!("state after commit {round}"));
        let FromContent::State(st) = st else { unreachable!() };
        assert!(st.wheel_listeners && st.wheel_blocking);
    }
}

#[test]
fn page_scrolls_are_reported_to_the_ui() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, TALL);
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    h.send(ToContent::Eval("window.scrollTo(0, 1234)".into()));
    let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::ScrollTo { .. })).expect("scroll request");
    match m {
        FromContent::ScrollTo { y, .. } => assert_eq!(y, 1234.0),
        _ => unreachable!(),
    }
    // Find in page scrolls to and highlights the match.
    load(&h, "<html><body style='margin:0'><div style='height:3000px'></div><p>needle</p></body></html>");
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Committed { .. })).expect("commit");
    h.send(ToContent::Find("needle".into()));
    let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::FindResult { .. })).expect("find result");
    assert!(matches!(m, FromContent::FindResult { count: 1, current: 0 }), "{m:?}");
    let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::ScrollTo { .. })).expect("scroll to match");
    assert!(matches!(m, FromContent::ScrollTo { y, .. } if y > 2000.0), "{m:?}");
}

#[test]
fn a_title_set_by_a_script_that_changes_nothing_else_is_told() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<title>first</title><body>text<script>setTimeout(() => { document.title = 'second'; }, 700);</script>");
    let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Title(_))).expect("title");
    assert!(matches!(m, FromContent::Title(ref t) if t == "second"), "{m:?}");
}

/// A tiny HTTP server: `/` answers at once and references `/slow.js`,
/// which takes `delay` to arrive; `/hang` never answers in time.
fn serve(delay: Duration) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (ct, body) = if path.starts_with("/slow.js") {
                    std::thread::sleep(delay);
                    ("application/javascript", "document.title = 'scripted';".to_string())
                } else if path.starts_with("/hang") {
                    std::thread::sleep(Duration::from_secs(5));
                    ("text/html", "<p>late</p>".to_string())
                } else {
                    ("text/html", "<html><head><title>plain</title><script src='/slow.js'></script></head><body><p>content before scripts</p></body></html>".to_string())
                };
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = s.write_all(resp.as_bytes());
            });
        }
    });
    format!("http://{addr}")
}

#[test]
fn page_is_painted_before_slow_scripts_arrive() {
    let base = serve(Duration::from_millis(3000));
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    let start = Instant::now();
    h.send(ToContent::Navigate { request: Request::get(url(&format!("{base}/"))), push_history: true });
    let (committed, _) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Committed { .. })).expect("commit");
    let (painted, _) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("first paint");
    let (titled, t) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Title(_))).expect("title set by the script");
    assert!(matches!(t, FromContent::Title(ref s) if s == "scripted"), "{t:?}");
    assert!(committed.duration_since(start) < Duration::from_millis(2500), "commit took {:?}", committed.duration_since(start));
    assert!(painted.duration_since(start) < Duration::from_millis(2800), "first paint took {:?}", painted.duration_since(start));
    assert!(titled.duration_since(start) >= Duration::from_millis(2900), "script ran before it arrived?");
    assert!(painted < titled);
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Loading { load: 1, phase: None })).expect("load finished");
}

#[test]
fn stop_cancels_a_pending_load() {
    let base = serve(Duration::from_millis(10));
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<p>old</p>");
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Committed { .. })).expect("commit");
    h.send(ToContent::Navigate { request: Request::get(url(&format!("{base}/hang"))), push_history: true });
    std::thread::sleep(Duration::from_millis(100));
    h.send(ToContent::Stop);
    wait_for(&rx, 1, Duration::from_secs(5), |m| matches!(m, FromContent::Loading { load: 3, phase: None })).expect("stopped");
    // The late response is ignored.
    assert!(wait_for(&rx, 1, Duration::from_secs(6), |m| matches!(m, FromContent::Committed { .. })).is_none());
}

#[test]
fn coalescing_keeps_order_of_different_messages() {
    let m = |y: f32| Inbox::Ui(ToContent::Scroll { x: 0.0, y });
    let mods = rabbithole_engine::Modifiers::default();
    let batch = vec![m(1.0), m(2.0), Inbox::Ui(ToContent::PointerDown { x: 0.0, y: 0.0, button: 0, mods, click_count: 1 }), m(3.0), m(4.0)];
    let out = worker_coalesce(batch);
    let ys: Vec<String> = out
        .iter()
        .map(|i| match i {
            Inbox::Ui(ToContent::Scroll { y, .. }) => format!("s{y}"),
            Inbox::Ui(ToContent::PointerDown { .. }) => "down".into(),
            _ => "?".into(),
        })
        .collect();
    assert_eq!(ys, vec!["s2", "down", "s4"]);
}

fn worker_coalesce(batch: Vec<Inbox>) -> Vec<Inbox> {
    super::worker::coalesce_for_tests(batch)
}

#[test]
fn handle_drop_stops_the_thread() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<p>x</p>");
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    drop(h);
    drop(sink);
    // The thread drops its sink clone when it exits: the channel closes.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Err(RecvTimeoutError::Disconnected) => break,
            _ => assert!(Instant::now() < deadline, "content thread did not exit"),
        }
    }
}

// ------------------------------------------------------- incremental paint

/// A tall page of distinct lines (no fixed content), so scrolls and
/// style changes take the incremental paths.
fn lines_page(color: &str) -> String {
    let mut body = String::from("<html><body style='margin:0;font:16px sans-serif'>");
    body.push_str(&format!("<div id='a' style='color:{color};background:#eef;height:40px'>changing block</div>"));
    for i in 0..200 {
        body.push_str(&format!("<p style='margin:0;height:30px;background:rgb({},{},200)'>line {i} of the incremental paint test</p>", (i * 7) % 255, (i * 13) % 255));
    }
    body.push_str("</body></html>");
    body
}

/// A full, from-scratch paint of `html` with the frame's geometry.
fn reference_paint(html: &str, f: &Frame) -> Vec<u32> {
    let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(html, url("https://example.test/"), rabbithole_engine::Viewport { width: 800.0, height: 600.0 });
    engine.flush_display_list(&mut page);
    let mut c = rabbithole_engine::gfx::Canvas::new(f.canvas.width, f.canvas.height);
    c.clear(rabbithole_engine::gfx::Color::WHITE);
    rabbithole_engine::layout::paint_with_fixed_origin(&page.display_list, &mut c, &page.fonts, f.origin.0, f.origin.1, (f.scroll.0 - f.origin.0, f.scroll.1 - f.origin.1));
    c.data
}

fn mismatches(a: &[u32], b: &[u32]) -> usize {
    a.iter().zip(b).filter(|(x, y)| x != y).count()
}

/// Receive the frame a request produced, then wait for the ones that follow
/// (the tiled base rasters the prepaint margin in the background and folds it
/// in with a later frame) until the canvas matches `reference`. The first
/// frame may show the page's background in margin rows, but never in the
/// rows the viewport shows: those match the reference at once.
fn settled_frame(rx: &Received, what: &str, scroll_y: Option<f32>, reference: impl Fn(&Frame) -> Vec<u32>) -> Frame {
    let want = |m: &FromContent| matches!(m, FromContent::Frame(f) if scroll_y.map_or(true, |y| f.scroll.1 == y));
    let (_, f) = wait_for(rx, 1, Duration::from_secs(10), want).unwrap_or_else(|| panic!("{what}: no frame"));
    let FromContent::Frame(mut f) = f else { unreachable!() };
    let r = reference(&f);
    let w = f.canvas.width as usize;
    let top = (((f.scroll.1 - f.origin.1) * f.scale).round().max(0.0) as usize).min(r.len() / w);
    let bottom = (top + (600.0 * f.scale) as usize).min(r.len() / w);
    let shown = mismatches(&f.canvas.data[top * w..bottom * w], &r[top * w..bottom * w]);
    assert!(shown * 1000 < (bottom - top) * w, "{what}: {shown} pixels of the viewport rows differ in the first frame");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let bad = mismatches(&f.canvas.data, &r);
        if bad * 1000 < r.len() {
            return f;
        }
        assert!(Instant::now() < deadline, "{what}: {bad} of {} pixels still differ after the margin settled", r.len());
        let (_, next) = wait_for(rx, 1, Duration::from_secs(10), want).unwrap_or_else(|| panic!("{what}: {bad} of {} pixels differ and no later frame came", r.len()));
        let FromContent::Frame(n) = next else { unreachable!() };
        f = n;
    }
}

#[test]
fn incremental_scroll_and_damage_match_full_paints() {
    use std::sync::atomic::Ordering;
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    let html = lines_page("red");
    load(&h, &html);
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("first frame");
    let before = super::worker::PARTIAL_PAINTS.load(Ordering::Relaxed);
    // Scroll past the overscan: the old pixels shift, only the strip is painted.
    for y in [700.0, 1400.0, 1000.0] {
        h.send(ToContent::Scroll { x: 0.0, y });
        settled_frame(&rx, &format!("scroll to {y}"), Some(y), |f| reference_paint(&html, f));
    }
    assert!(super::worker::PARTIAL_PAINTS.load(Ordering::Relaxed) > before, "scrolling used partial paints");
    // A style change repaints only its damage.
    h.send(ToContent::Scroll { x: 0.0, y: 0.0 });
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Frame(f) if f.scroll.1 == 0.0)).expect("back at the top");
    let before = super::worker::PARTIAL_PAINTS.load(Ordering::Relaxed);
    h.send(ToContent::Eval("document.getElementById('a').style.color = 'blue'".into()));
    let blue = lines_page("blue");
    settled_frame(&rx, "after style change", None, |f| reference_paint(&blue, f));
    assert!(super::worker::PARTIAL_PAINTS.load(Ordering::Relaxed) > before, "the style change used a partial paint");
}

#[test]
fn shift_rows_moves_content() {
    let mut c = rabbithole_engine::gfx::Canvas::new(2, 4);
    for (i, p) in c.data.iter_mut().enumerate() {
        *p = (i / 2) as u32;
    }
    super::worker::shift_rows_for_tests(&mut c, 1);
    assert_eq!(c.data, vec![1, 1, 2, 2, 3, 3, 3, 3]);
    super::worker::shift_rows_for_tests(&mut c, -2);
    assert_eq!(&c.data[4..], &[1, 1, 2, 2]);
}

#[test]
fn context_menu_reports_images() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<html><body style='margin:0'><a href='/x'><img src='/pic.png' width=100 height=100 style='display:block'></a></body></html>");
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    h.send(ToContent::PointerDown { x: 50.0, y: 50.0, button: 2, mods: Default::default(), click_count: 1 });
    let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::ContextMenu { .. })).expect("context menu");
    let FromContent::ContextMenu { link, image, .. } = m else { unreachable!() };
    assert_eq!(link.map(|u| u.path), Some("/x".to_string()));
    assert_eq!(image.map(|u| u.to_string()), Some("https://example.test/pic.png".to_string()));
}

#[test]
fn cancelled_context_menu_keeps_pointer_release_in_content() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, r#"<!doctype html><div id=target style="width:100px;height:100px">Click</div>
        <script>
        let events = [];
        const target = document.getElementById('target');
        target.addEventListener('contextmenu', event => { events.push(event.type); event.preventDefault(); });
        target.addEventListener('mouseup', event => events.push(event.type));
        </script>"#);
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    h.send(ToContent::PointerDown { x: 50.0, y: 50.0, button: 2, mods: Default::default(), click_count: 1 });
    h.send(ToContent::PointerUp { x: 50.0, y: 50.0, button: 2, mods: Default::default(), inside: true });
    h.send(ToContent::Eval("events.join(',')".into()));
    let (_, result) = wait_for(&rx, 1, Duration::from_secs(10), |m| {
        matches!(m, FromContent::EvalResult(_) | FromContent::ContextMenu { .. })
    }).expect("script evaluation");
    let FromContent::EvalResult(result) = result else { panic!("native menu opened despite cancellation") };
    assert_eq!(result.trim_matches('\''), "contextmenu,mouseup");
}

#[test]
fn inspector_tree_and_styles() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<html><body style='margin:0'><div id='box' class='big' style='color:rgb(1, 2, 3);width:120px;height:50px'>hello</div></body></html>");
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    h.send(ToContent::InspectAt { x: 20.0, y: 12.0 });
    let (_, t) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::DomTree(_))).expect("tree");
    let FromContent::DomTree(rows) = t else { unreachable!() };
    assert!(rows.iter().any(|r| r.label.starts_with("<div id=\"box\"")), "{rows:?}");
    assert!(rows.iter().any(|r| r.is_text && r.label.contains("hello")));
    let (_, d) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::NodeDetails(_))).expect("details");
    let FromContent::NodeDetails(d) = d else { unreachable!() };
    let get = |k: &str| d.styles.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(get("color").as_deref(), Some("rgb(1, 2, 3)"), "{:?}", d.styles);
    assert_eq!(get("display").as_deref(), Some("block"));
    assert!(d.attrs.iter().any(|(k, v)| k == "class" && v == "big"));
}

#[test]
fn print_to_pdf_writes_pages() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, TALL);
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    let data = print(&h, &rx, 1);
    assert!(data.starts_with(b"%PDF-1.4"));
    // 5000 px tall at 800 px wide → 5 A4 pages (800 × 1131).
    assert!(String::from_utf8_lossy(&data).contains("/Count 5"));
}

/// The PDF of the page, in the parts it comes in.
fn print(h: &ContentHandle, rx: &Received, tab: u64) -> Vec<u8> {
    h.send(ToContent::PrintPdf);
    let mut pdf = Vec::new();
    loop {
        let (_, m) = wait_for(rx, tab, Duration::from_secs(60), |m| matches!(m, FromContent::Pdf { .. })).expect("a PDF");
        let FromContent::Pdf { bytes, pages } = m else { unreachable!() };
        pdf.extend(bytes);
        if pages.is_some() { return pdf; }
    }
}

#[test]
fn find_reaches_text_skipped_far_from_the_viewport() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<html><body><div style='height:5000px'></div><div style='content-visibility:auto'>needle</div></body></html>");
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    h.send(ToContent::Find("needle".into()));
    let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::FindResult { .. })).expect("find result");
    assert!(matches!(m, FromContent::FindResult { count: 1, current: 0 }), "{m:?}");
}

#[test]
fn fixed_header_stays_in_place_before_the_scroll_repaint() {
    use rabbithole_engine::gfx::Canvas;
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    let html = "<style>*{margin:0}header{position:fixed;top:0;left:0;width:100%;height:32px;background:rgba(255,0,0,.5)}footer{position:fixed;bottom:0;width:100%;height:15px;background:green}</style><div style='height:75px;background:white'></div><div style='height:2000px;background:black'></div><header></header><footer></footer>";
    load(&h, html);
    let (_, FromContent::Frame(first)) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).unwrap() else { unreachable!() };
    assert_eq!(motions(&first), ["fixed"], "fixed header and footer paint last");

    let area = Rect::new(2.0, 3.0, 800.0, 600.0);
    let present = |f: &Frame, y| {
        let mut dst = Canvas::new(804, 606);
        f.present(&mut dst, area, (0.0, y), 1.0);
        dst.data
    };
    let reference = reference_paint(html, &first);
    let normal = present(&first, 0.0);
    for y in 0..600 {
        assert_eq!(&normal[(3 + y) * 804 + 2..(3 + y) * 804 + 802], &reference[y * 800..(y + 1) * 800]);
    }
    let speculative = present(&first, 90.0);
    h.send(ToContent::Scroll { x: 0.0, y: 90.0 });
    // The first canvas still covers this scroll with its margin. An
    // invisible style change asks for the repaint to compare with.
    h.send(ToContent::Eval("document.querySelector('div').style.outline='0px solid white'".into()));
    let (_, FromContent::Frame(next)) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Frame(f) if f.scroll.1 == 90.0)).unwrap() else { unreachable!() };

    assert_eq!(mismatches(&speculative, &present(&next, 90.0)), 0);
    // Scroll up on the same frame to expose pixels previously covered by
    // the header and move a white background under its translucent fill.
    assert_eq!(mismatches(&present(&next, 0.0), &present(&first, 0.0)), 0);
}

/// The layers of a frame, bottom to top.
fn motions(f: &Frame) -> Vec<&'static str> {
    use rabbithole_engine::layout::paint::LayerMotion;
    f.layers.iter().map(|l| match l.motion {
        LayerMotion::Fixed => "fixed",
        LayerMotion::Scroll => "scroll",
        LayerMotion::Sticky { .. } => "sticky",
    }).collect()
}

/// What the UI shows for `f` at page scroll `y` in a `w`×`h` page area.
fn shown(f: &Frame, y: f32, w: u32, h: u32, scale: f32) -> Vec<u32> {
    let mut dst = rabbithole_engine::gfx::Canvas::new(w, h);
    f.present(&mut dst, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, y), scale);
    dst.data
}

fn frame_at(rx: &Received, y: f32) -> Frame {
    match wait_for(rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Frame(f) if f.scroll.1 == y)) {
        Some((_, FromContent::Frame(f))) => f,
        _ => panic!("no frame at scroll {y}"),
    }
}

#[test]
fn fixed_header_below_a_scrolling_box_stays_in_paint_order() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    // These compare the UI ahead of a repaint with the repaint itself.
    h.send(ToContent::RepaintEveryScroll);
    let html = "<body style='margin:0;height:2000px'><header style='position:fixed;top:0;width:100%;height:60px;background:red'></header><div style='position:relative;z-index:2;width:40px;height:60px;background:blue'></div>";
    load(&h, html);
    let (_, FromContent::Frame(f)) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).unwrap() else { unreachable!() };
    // The box painted above the header is a scrolling layer above it.
    assert_eq!(motions(&f), ["fixed", "scroll"]);
    assert_eq!(shown(&f, 0.0, 800, 600, 1.0), reference_paint(html, &f)[..800 * 600]);
    let speculative = shown(&f, 30.0, 800, 600, 1.0);
    h.send(ToContent::Scroll { x: 0.0, y: 30.0 });
    let next = frame_at(&rx, 30.0);
    assert_eq!(mismatches(&speculative, &shown(&next, 30.0, 800, 600, 1.0)), 0);
    let (blue, red) = (Color::rgb(0, 0, 255).to_u32(), Color::rgb(255, 0, 0).to_u32());
    assert_eq!((speculative[10 * 800 + 10], speculative[10 * 800 + 100], speculative[40 * 800 + 10]), (blue, red, red));
}

#[test]
fn fixed_groups_around_scrolling_content_stay_in_place() {
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(1, 1, config(ViewSize::new(400, 300, 1.25)), sink.clone());
    // These compare the UI ahead of a repaint with the repaint itself.
    h.send(ToContent::RepaintEveryScroll);
    h.send(ToContent::SetActive(true));
    // Header, a box above it, footer, and a tall box above the footer.
    let html = "<style>*{margin:0}main{height:2500px;background:linear-gradient(black,white)}\
        header{position:fixed;top:0;left:0;width:100%;height:20px;background:#781753;color:white;z-index:1}\
        #mid{position:relative;z-index:2;top:40px;width:50px;height:30px;background:#36c}\
        footer{position:fixed;bottom:0;left:0;width:100%;height:20px;background:#285539;z-index:3}\
        #top{position:relative;z-index:4;top:40px;width:30px;height:900px;background:#c63}</style>\
        <header>Top</header><main><div id=mid></div><div id=top></div></main><footer>Bottom</footer>";
    load(&h, html);
    let (_, FromContent::Frame(first)) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).unwrap() else { unreachable!() };
    assert_eq!(motions(&first), ["fixed", "scroll", "fixed", "scroll"]);
    // Header and footer rows to the right of the scrolling boxes.
    let bars = |px: &[u32]| -> Vec<u32> {
        (0..25).chain(275..300).flat_map(|y| px[y * 400 + 70..y * 400 + 400].to_vec()).collect()
    };
    let expected = bars(&shown(&first, 0.0, 400, 300, 1.25));
    let mut prev = first;
    for y in [0.25, 3.75, 37.25, 50.5, 81.75, 160.5, 120.25, 30.75, 0.0] {
        let speculative = shown(&prev, y, 400, 300, 1.25);
        assert!(bars(&speculative) == expected, "anticipating scroll {y}");
        h.send(ToContent::Scroll { x: 0.0, y });
        let next = frame_at(&rx, y);
        let repainted = shown(&next, y, 400, 300, 1.25);
        assert_eq!(mismatches(&speculative, &repainted), 0, "scroll {y}");
        // The tall box stays above the footer.
        assert_eq!(repainted[290 * 400 + 10], Color::rgb(0xcc, 0x66, 0x33).to_u32(), "scroll {y}");
        prev = next;
    }
}

#[test]
fn nested_sticky_layer_repaints_when_the_inner_offset_changes() {
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(1, 1, config(ViewSize::new(400, 300, 1.0)), sink);
    h.send(ToContent::SetActive(true));
    load(&h, "<style>*{margin:0;padding:0}body{height:2000px}#before,#group{height:200px}\
        #outer{position:sticky;top:50px;height:100px;background:#336}\
        #inner{position:sticky;top:60px;height:50px;background:#c00}</style>\
        <div id=before></div><div id=group><div id=outer><div id=inner></div></div></div>");
    let red = Color::rgb(204, 0, 0).to_u32();
    let top = |f: &Frame, y: f32| {
        let pixels = shown(f, y, 400, 300, 1.0);
        (0..300).find(|&r| pixels[r * 400 + 200] == red)
    };
    let mut previous = frame_at(&rx, 0.0);
    for (y, expected) in [(145., 60), (200., 60), (220., 60), (300., 50), (100., 100)] {
        // While both boxes remain stuck the previous layer can be reused.
        if y == 220. { assert_eq!(top(&previous, y), Some(expected)); }
        h.send(ToContent::Scroll { x: 0.0, y });
        let next = frame_at(&rx, y);
        assert_eq!(motions(&next), ["sticky"]);
        assert_eq!(top(&next, y), Some(expected), "scroll {y}");
        previous = next;
    }
}

#[test]
fn sticky_header_stays_in_place_until_its_container_ends() {
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(1, 1, config(ViewSize::new(400, 300, 1.25)), sink.clone());
    // These compare the UI ahead of a repaint with the repaint itself.
    h.send(ToContent::RepaintEveryScroll);
    h.send(ToContent::SetActive(true));
    // The heading sticks from scroll 50 to 630, then leaves with its section.
    let html = "<style>*{margin:0}#before{height:50px;background:#ddd}section{height:600px;background:linear-gradient(#123,#9ab)}\
        h2{position:sticky;top:0;height:20px;background:rgb(200,30,30);color:white;font-size:14px}#after{height:2000px;background:#eee}</style>\
        <div id=before></div><section><h2>Sticky</h2></section><div id=after></div>";
    load(&h, html);
    let (_, FromContent::Frame(first)) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).unwrap() else { unreachable!() };
    assert_eq!(motions(&first), ["sticky"]);
    let stuck = |y: f32| (50.0..=630.0).contains(&y);
    let heading = Color::rgb(200, 30, 30).to_u32();
    // First fully covered row of the heading (right of its text).
    let top = |px: &[u32]| (0..300).find(|&r| px[r * 400 + 390] == heading);
    let mut stuck_band: Option<Vec<u32>> = None;
    let mut prev = first;
    for y in [10.4, 49.6, 50.0, 70.25, 160.5, 250.75, 340.25, 430.5, 520.75, 610.25, 629.6, 640.25, 700.5, 640.25, 610.25, 520.75, 430.5, 340.25, 250.75, 160.5, 70.25, 30.25, 0.0] {
        let speculative = shown(&prev, y, 400, 300, 1.25);
        h.send(ToContent::Scroll { x: 0.0, y });
        let next = frame_at(&rx, y);
        assert_eq!(motions(&next), ["sticky"]);
        let repainted = shown(&next, y, 400, 300, 1.25);
        if stuck(y) {
            assert_eq!(top(&repainted), Some(0), "scroll {y}");
            let band = repainted[..25 * 400].to_vec();
            let expected = stuck_band.get_or_insert_with(|| band.clone());
            assert!(band == *expected, "stuck heading moved at scroll {y}");
            if stuck(prev.scroll.1) {
                assert!(speculative[..25 * 400] == expected[..], "stuck heading moved before the repaint at {y}");
            }
        }
        if stuck(y) == stuck(prev.scroll.1) {
            assert_eq!(mismatches(&speculative, &repainted), 0, "scroll {prev:?} to {y}");
        } else {
            // Sticking or unsticking between two frames: within a device pixel.
            let (a, b) = (top(&speculative).unwrap() as i32, top(&repainted).unwrap() as i32);
            assert!((a - b).abs() <= 1, "scroll {prev:?} to {y}: {a} {b}");
        }
        prev = next;
    }
    // Past the end of its section the heading scrolled away with it.
    let end = shown(&prev, 700.5, 400, 300, 1.25);
    assert_eq!(top(&end), None);
}

#[test]
fn focus_ring_is_painted_above_the_fixed_layer() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    let html = "<style>*{margin:0}header{position:fixed;top:0;width:100%;height:20px;background:#781753}main{height:3000px}</style><header></header><main><button id=b style='margin-top:100px'>Go</button></main>";
    load(&h, html);
    let (_, FromContent::Frame(first)) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).unwrap() else { unreachable!() };
    assert_eq!(motions(&first), ["fixed"]);
    let band = |px: &[u32]| px[..20 * 800].to_vec();
    let expected = band(&shown(&first, 0.0, 800, 600, 1.0));
    h.send(ToContent::Eval("document.getElementById('b').focus()".into()));
    let focused = match wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Frame(f) if f.layers.len() == 2)) {
        Some((_, FromContent::Frame(f))) => f,
        _ => panic!("no frame with the focus ring"),
    };
    // The ring is a scrolling overlay: the header keeps its own layer.
    assert_eq!(motions(&focused), ["fixed", "scroll"]);
    let ring = shown(&focused, 0.0, 800, 600, 1.0);
    assert_ne!(ring, shown(&first, 0.0, 800, 600, 1.0));
    assert!(band(&shown(&focused, 37.5, 800, 600, 1.0)) == expected);
    // A removed element loses focus, and its ring.
    h.send(ToContent::Eval("document.getElementById('b').remove()".into()));
    assert!(wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Frame(f) if motions(f) == ["fixed"])).is_some());
}

/// A page with a fixed header under a fixed consent overlay that blurs
/// the page behind it.
const BACKDROP_PAGE: &str = "<style>*{margin:0}main{height:3000px;background:repeating-linear-gradient(#fff 0 13px,#36c 13px 17px)}\
    header{position:fixed;top:0;left:0;width:100%;height:40px;background:#e35614;color:white;z-index:1001}\
    #cmp{position:fixed;inset:0;background:rgba(33,41,52,.75);backdrop-filter:blur(4px);z-index:2147483647;display:flex;align-items:center;justify-content:center}\
    #ui{width:200px;height:120px;background:white;color:black}</style>\
    <header>Header</header><main>Text</main><div id=cmp><div id=ui>We value your privacy</div></div>";

#[test]
fn fixed_backdrop_overlay_stays_in_place_before_the_scroll_repaint() {
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(1, 1, config(ViewSize::new(400, 300, 1.25)), sink.clone());
    h.send(ToContent::SetActive(true));
    load(&h, BACKDROP_PAGE);
    let (_, FromContent::Frame(first)) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).unwrap() else { unreachable!() };
    assert_eq!(motions(&first), ["fixed"]);
    // The dialog box, and the header rows the blur cannot reach from the
    // scrolling page below the header.
    let dialog = |px: &[u32]| -> Vec<u32> { (113..187).flat_map(|y| px[y * 400 + 75..y * 400 + 325].to_vec()).collect() };
    let header = |px: &[u32]| px[..32 * 400].to_vec();
    let reference = shown(&first, 0.0, 400, 300, 1.25);
    let mut prev = first;
    for y in [0.25, 3.75, 37.25, 50.5, 81.75, 160.5, 120.25, 30.75, 0.0] {
        let speculative = shown(&prev, y, 400, 300, 1.25);
        // The overlay covers the viewport: the snapshot does not move.
        assert!(speculative == shown(&prev, prev.scroll.1, 400, 300, 1.25), "anticipating scroll {y}");
        h.send(ToContent::Scroll { x: 0.0, y });
        let next = frame_at(&rx, y);
        let repainted = shown(&next, y, 400, 300, 1.25);
        assert!(dialog(&repainted) == dialog(&reference) && header(&repainted) == header(&reference), "scroll {y}");
        prev = next;
    }
}

#[test]
fn fixed_backdrop_overlay_matches_a_single_canvas_paint() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, BACKDROP_PAGE);
    let (_, FromContent::Frame(f)) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).unwrap() else { unreachable!() };
    assert_eq!(motions(&f), ["fixed"]);
    // (Away from the bottom edge, where the single canvas has more page
    // below the viewport for the blur to read.)
    let rows = 560 * 800;
    assert_eq!(mismatches(&shown(&f, 0.0, 800, 600, 1.0)[..rows], &reference_paint(BACKDROP_PAGE, &f)[..rows]), 0);
}

#[test]
fn focus_ring_of_a_fixed_element_stays_with_it() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    let html = "<style>*{margin:0}header{position:fixed;top:0;width:100%;height:40px;background:#781753}main{height:3000px}</style><header><button id=b style='margin:10px 300px'>Go</button></header><main></main>";
    load(&h, html);
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).unwrap();
    h.send(ToContent::Scroll { x: 0.0, y: 200.0 });
    // (The first canvas covers this scroll: repaint for an invisible change.)
    h.send(ToContent::Eval("document.querySelector('main').style.outline='0px solid white'".into()));
    let before = frame_at(&rx, 200.0);
    h.send(ToContent::Eval("document.getElementById('b').focus()".into()));
    let focused = match wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Frame(f) if f.layers.len() == 2)) {
        Some((_, FromContent::Frame(f))) => f,
        _ => panic!("no frame with the focus ring"),
    };
    assert_eq!(motions(&focused), ["fixed", "fixed"]);
    let header = |px: &[u32]| px[..45 * 800].to_vec();
    let ring = header(&shown(&focused, 200.0, 800, 600, 1.0));
    // Drawn around the button in the header, and kept there while scrolling.
    assert!(mismatches(&ring, &header(&shown(&before, 200.0, 800, 600, 1.0))) > 0);
    assert!(header(&shown(&focused, 262.5, 800, 600, 1.0)) == ring);
}

#[test]
fn partial_fixed_backdrop_stays_in_place_and_lets_the_page_scroll_around_it() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    let page = BACKDROP_PAGE.replace("#cmp{position:fixed;inset:0;", "#cmp{position:fixed;left:200px;top:150px;width:400px;height:300px;");
    load(&h, &page);
    let (_, FromContent::Frame(first)) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).unwrap() else { unreachable!() };
    // (A flattened frame: the header, a still of what the overlay blurs, and the overlay over it.)
    assert!(!motions(&first).is_empty() && motions(&first).iter().all(|m| *m == "fixed"));
    let rows = 560 * 800;
    let (got, want) = (shown(&first, 0.0, 800, 600, 1.0), reference_paint(&page, &first));
    let far = |a: u32, b: u32| [0, 8, 16].map(|s| (a >> s & 255).abs_diff(b >> s & 255)).into_iter().max().unwrap();
    for (i, (&a, &b)) in got[..rows].iter().zip(&want).enumerate() {
        let (x, y) = (i % 800, i / 800);
        // (The overlay's color is blended by itself: rounded once more.)
        let inside = (200..600).contains(&x) && (150..450).contains(&y);
        assert!(far(a, b) <= if inside { 1 } else { 0 }, "at {x},{y}: {a:x} for {b:x}");
    }
    let overlay = |px: &[u32]| -> Vec<u32> { (150..450).flat_map(|y| px[y * 800 + 200..y * 800 + 600].to_vec()).collect() };
    let speculative = shown(&first, 33.0, 800, 600, 1.0);
    // The overlay keeps its snapshot while the page beside it scrolls.
    assert!(overlay(&speculative) == overlay(&shown(&first, 0.0, 800, 600, 1.0)));
    assert!(speculative[..40 * 800] == shown(&first, 0.0, 800, 600, 1.0)[..40 * 800]);
    assert_eq!(speculative[100 * 800 + 10], shown(&first, 0.0, 800, 600, 1.0)[133 * 800 + 10]);
    h.send(ToContent::Scroll { x: 0.0, y: 33.0 });
    let next = frame_at(&rx, 33.0);
    let repainted = shown(&next, 33.0, 800, 600, 1.0);
    // Outside the overlay and the header, the page moved exactly.
    let outside = |px: &[u32]| -> Vec<u32> { (40..600).flat_map(|y| px[y * 800..y * 800 + 190].to_vec()).collect() };
    assert!(outside(&speculative) == outside(&repainted));
}

/// A page read for a while and then scrolled by one step: the margins are
/// painted by then, so the scroll alone asks for nothing. The blurred box shows
/// what is below it now, whether the browser filters it or gets one canvas.
#[test]
fn a_blurred_box_follows_the_first_scroll_after_a_rest() {
    // (Other tests turn the tiles off for the whole process meanwhile.)
    let _turn = tiled_base::SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    rabbithole_engine::tiles::set_test_override(Some(true));
    let page = BACKDROP_PAGE.replace("#cmp{position:fixed;inset:0;background:rgba(33,41,52,.75)", "#cmp{position:fixed;left:200px;top:150px;width:400px;height:300px;background:rgba(255,255,255,.2)")
        .replace("#fff 0 13px,#36c 13px 17px", "#fff 0 60px,#36c 60px 120px");
    // What a page at rest shows after each scroll. Without a new frame, the
    // browser moves the last one.
    let pictures = |tab: u64, (sink, rx): (Sink, Received), scrolls: &[f32]| -> Vec<Vec<u32>> {
        let h = spawn(tab, &sink);
        load(&h, &page);
        let (_, FromContent::Frame(mut frame)) = wait_for(&rx, tab, Duration::from_secs(30), is_frame).unwrap() else { unreachable!() };
        scrolls.iter().map(|&y| {
            h.send(ToContent::Scroll { x: 0.0, y });
            if let Some(f) = frames_until(&h, &rx, tab, true).pop() { frame = f; }
            shown(&frame, y, 800, 600, 1.0)
        }).collect()
    };
    let far = |a: &[u32], b: &[u32]| a.iter().zip(b).flat_map(|(a, b)| [0, 8, 16].map(|s| (a >> s & 255).abs_diff(b >> s & 255))).max().unwrap();
    let inside = |px: &[u32]| -> Vec<u32> { (160..190).flat_map(|y| px[y * 800 + 210..y * 800 + 390].to_vec()).collect() };
    for (tab, name, sink) in [(1702, "filtered by the browser", sink_raw as fn() -> (Sink, Received)), (1704, "one canvas", sink)] {
        let rested = pictures(tab, sink(), &[0.0, 33.0]);
        // Far away and back: painted at that scroll.
        let fresh = &pictures(tab + 1, sink(), &[2300.0, 33.0])[1];
        assert!(far(&inside(&rested[0]), &inside(fresh)) > 8, "{name}: the box looks the same at both scrolls");
        assert!(far(&rested[1], fresh) <= 1, "{name}: {} levels from a fresh paint", far(&rested[1], fresh));
    }
    rabbithole_engine::tiles::set_test_override(None);
}

#[test]
fn fixed_bars_keep_their_pixels_through_every_scroll_frame() {
    use rabbithole_engine::gfx::Canvas;
    let (sink, rx) = sink();
    let view = ViewSize::new(400, 300, 1.25);
    let h = ContentHandle::spawn(1, 1, config(view), sink.clone());
    // These compare the UI ahead of a repaint with the repaint itself.
    h.send(ToContent::RepaintEveryScroll);
    h.send(ToContent::SetActive(true));
    let html = "<style>*{margin:0}header,footer{position:fixed;left:0;width:100%;height:20px;color:white;background:#781753}header{top:0}footer{bottom:0;background:#285539}main{height:2500px;background:linear-gradient(black,white)}</style><main></main><header>Top</header><footer>Bottom</footer>";
    load(&h, html);
    let (_, FromContent::Frame(first)) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).unwrap() else { unreachable!() };
    let area = Rect::new(0.0, 0.0, 400.0, 300.0);
    let bars = |f: &Frame, y| {
        assert_eq!(motions(f), ["fixed"]);
        let mut dst = Canvas::new(400, 300);
        f.present(&mut dst, area, (0.0, y), 1.25);
        [dst.data[..25 * 400].to_vec(), dst.data[275 * 400..].to_vec()]
    };
    let expected = bars(&first, 0.0);
    assert_ne!(expected[0][399], expected[1][399]);
    for y in [0.25, 0.5, 3.75, 20.0, 37.25, 50.5, 81.75] {
        assert!(bars(&first, y) == expected, "anticipating scroll {y}");
        h.send(ToContent::Scroll { x: 0.0, y });
        let (_, FromContent::Frame(f)) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Frame(f) if f.scroll.1 == y)).unwrap() else { unreachable!() };
        assert!(bars(&f, y) == expected, "repainted scroll {y}");
    }
}

/// Development probe: `RH_PROBE_URL=<url> cargo test -p rabbithole
/// probe_fixed_layer_on_url -- --ignored --nocapture` (with
/// `RH_FIXED_LAYER_TRACE=1`) reports which frames carry a fixed layer while
/// the page loads and scrolls.
#[test]
#[ignore]
fn probe_fixed_layer_on_url() {
    let Ok(target) = std::env::var("RH_PROBE_URL") else { return };
    let scale = std::env::var("RH_PROBE_SCALE").ok().and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(1, 1, config(ViewSize::new(1280, 800, scale)), sink.clone());
    h.send(ToContent::SetActive(true));
    h.send(ToContent::Navigate { request: Request::get(url(&target)), push_history: true });
    let report = |label: &str, f: &Frame| eprintln!("[probe] {label} seq={} scroll={:?} origin={:?} layers={:?}", f.seq, f.scroll, f.origin, motions(f));
    let deadline = Instant::now() + Duration::from_secs(std::env::var("RH_PROBE_WAIT").ok().and_then(|s| s.parse().ok()).unwrap_or(20));
    let mut last = None;
    while let Some((_, m)) = wait_for(&rx, 1, deadline.saturating_duration_since(Instant::now()), is_frame) {
        if let FromContent::Frame(f) = m { report("load", &f); last = Some(f) }
    }
    let Some(mut last) = last else { return };
    // Rows of the window above `band` CSS px, as the UI shows a frame.
    let band: f32 = std::env::var("RH_PROBE_BAND").ok().and_then(|s| s.parse().ok()).unwrap_or(60.0);
    let rows = |f: &Frame, y: f32| {
        let mut dst = rabbithole_engine::gfx::Canvas::new(1280, 800);
        f.present(&mut dst, Rect::new(0.0, 0.0, 1280.0, 800.0), (0.0, y), scale);
        dst.data[..(band * scale) as usize * 1280].to_vec()
    };
    // RH_PROBE_EVAL, then RH_PROBE_EVAL2 three seconds later: the
    // reference is the frame shown once they settled.
    for (n, var) in ["RH_PROBE_EVAL", "RH_PROBE_EVAL2"].into_iter().enumerate() {
        let Ok(js) = std::env::var(var) else { continue };
        if n > 0 { std::thread::sleep(Duration::from_secs(3)); }
        h.send(ToContent::Eval(js));
        if let Some((_, FromContent::EvalResult(r))) = wait_for(&rx, 1, Duration::from_secs(60), |m| matches!(m, FromContent::EvalResult(_))) {
            eprintln!("[probe] eval {r}");
        }
    }
    let settle = Instant::now() + Duration::from_secs(std::env::var("RH_PROBE_SETTLE").ok().and_then(|s| s.parse().ok()).unwrap_or(3));
    while let Some((_, m)) = wait_for(&rx, 1, settle.saturating_duration_since(Instant::now()), is_frame) {
        if let FromContent::Frame(f) = m { report("settle", &f); last = f }
    }
    let reference = rows(&last, 0.0);
    // RH_PROBE_RECT=x,y,w,h (CSS px of the viewport): compared between
    // the anticipated and the repainted frame of every step.
    let rect: Option<Vec<f32>> = std::env::var("RH_PROBE_RECT").ok().map(|r| r.split(',').filter_map(|v| v.parse().ok()).collect());
    let region = |f: &Frame, y: f32| -> Vec<u32> {
        let Some(r) = rect.as_ref().filter(|r| r.len() == 4) else { return Vec::new() };
        let mut dst = rabbithole_engine::gfx::Canvas::new(1280, 800);
        f.present(&mut dst, Rect::new(0.0, 0.0, 1280.0, 800.0), (0.0, y), scale);
        let (x0, y0, x1, y1) = ((r[0] * scale) as usize, (r[1] * scale) as usize, ((r[0] + r[2]) * scale).min(1280.0) as usize, ((r[1] + r[3]) * scale).min(800.0) as usize);
        (y0..y1).flat_map(|row| dst.data[row * 1280 + x0..row * 1280 + x1].to_vec()).collect()
    };
    for i in 1..=20 {
        let y = i as f32 * 37.5;
        h.send(ToContent::Scroll { x: 0.0, y });
        if let Some((_, FromContent::Frame(f))) = wait_for(&rx, 1, Duration::from_secs(5), |m| matches!(m, FromContent::Frame(f) if f.scroll.1 == y)) {
            report("scroll", &f);
            let (a, b) = (region(&last, y), region(&f, y));
            let width = rect.as_ref().map(|r| ((r[0] + r[2]) * scale).min(1280.0) as usize - (r[0] * scale) as usize).unwrap_or(1);
            let diff: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
            let rows_hit = (diff.first().map(|i| i / width), diff.last().map(|i| i / width));
            let cols = (diff.iter().map(|i| i % width).min(), diff.iter().map(|i| i % width).max());
            eprintln!("[probe]   speculative={} repainted={} (pixels differing from the unscrolled band) band-moved={} region={} rows={rows_hit:?} cols={cols:?}",
                mismatches(&rows(&last, y), &reference), mismatches(&rows(&f, y), &reference), mismatches(&rows(&last, y), &rows(&f, y)), diff.len());
            last = f;
        }
    }
}

/// A consent-dialog pattern: a fixed full-viewport backdrop, a flex dialog
/// and a short text list (`max-height`, `overflow-y: auto`) whose parent is
/// `display: contents`, over a page that scripts locked with
/// `overflow: hidden` on the body.
const DIALOG_LIST_PAGE: &str = "<html><body style='margin:0;overflow:hidden'><div style='height:3000px'>tall</div>\
     <div style='position:fixed;top:0;left:0;width:100%;height:100%;overflow:auto;display:flex;align-items:flex-start'>\
     <div style='display:flex;flex-wrap:wrap;width:100%;margin-top:10px'>\
     <div style='display:contents'><div id=l style='flex:0 0 100%;box-sizing:border-box;max-height:90px;overflow-y:auto'>\
     <p style='height:260px;margin:0'>list</p></div></div><button style='flex:0 0 100%'>ok</button></div></div></body></html>";

/// A drag over the list scrolls it, with the page at the top or already
/// scrolled by a script (the dialog is fixed: the document offset must not
/// shift the hit test).
#[test]
fn touch_scroll_over_a_fixed_dialog_list_scrolls_the_list() {
    for page_scroll in [0.0f32, 500.0] {
        let (sink, rx) = sink();
        let h = spawn(1, &sink);
        load(&h, DIALOG_LIST_PAGE);
        wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
        if page_scroll > 0.0 {
            h.send(ToContent::Scroll { x: 0.0, y: page_scroll });
        }
        h.send(ToContent::TouchScroll { x: 20.0, y: 50.0, dx: 0.0, dy: 50.0 });
        assert_eq!(eval_number(&h, &rx, "document.getElementById('l').scrollTop"), 50.0, "page scroll {page_scroll}");
    }
}

/// The next frame after a touch scroll over the dialog list shows the list
/// content moved: the fixed layer is repainted, not reused.
#[test]
fn touch_scroll_over_a_fixed_dialog_list_repaints_the_fixed_layer() {
    let page = "<html><body style='margin:0;overflow:hidden'><div style='height:3000px'>tall</div>\
         <div style='position:fixed;top:0;left:0;width:100%;height:100%;overflow:auto;display:flex;align-items:flex-start;background:rgba(0,0,0,.5)'>\
         <div style='display:flex;flex-wrap:wrap;width:100%;margin-top:10px'>\
         <div style='display:contents'><div id=l style='flex:0 0 100%;box-sizing:border-box;max-height:90px;overflow-y:auto;background:#fff'>\
         <p style='height:40px;margin:0;background:#f00'></p><p style='height:40px;margin:0;background:#0f0'></p><p style='height:40px;margin:0;background:#00f'></p><p style='height:140px;margin:0;background:#ff0'></p></div></div>\
         <button style='flex:0 0 100%'>ok</button></div></div></body></html>";
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(1, 1, config(ViewSize::new(400, 300, 1.0)), sink.clone());
    h.send(ToContent::SetActive(true));
    load(&h, page);
    let (_, FromContent::Frame(first)) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).unwrap() else { unreachable!() };
    let before = shown(&first, 0.0, 400, 300, 1.0);
    h.send(ToContent::TouchScroll { x: 20.0, y: 50.0, dx: 0.0, dy: 50.0 });
    let (_, FromContent::Frame(next)) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Frame(f) if shown(f, 0.0, 400, 300, 1.0) != before)).expect("a repainted frame") else { unreachable!() };
    assert_eq!(next.scroll.1, 0.0, "the locked page did not move");
    assert_eq!(eval_number(&h, &rx, "document.getElementById('l').scrollTop"), 50.0);
}

/// A fixed dialog that itself scrolls (overflow:auto, content taller than
/// the box) repaints when a touch drag scrolls it.
#[test]
fn touch_scroll_over_a_scrolling_fixed_dialog_repaints() {
    let page = "<html><body style='margin:0;overflow:hidden'><div style='height:3000px'>tall</div>\
         <div style='position:fixed;top:0;left:0;width:100%;height:100%;background:rgba(0,0,0,.5)'>\
         <aside style='position:fixed;left:0;right:0;bottom:0;max-height:200px;overflow-y:auto;background:#fff;border-radius:8px 8px 0 0'>\
         <div style='padding:8px'><div style='height:60px;background:#f00'></div><div style='height:60px;background:#0f0'></div>\
         <div style='height:60px;background:#00f'></div><div style='height:200px;background:#ff0'></div></div></aside></div></body></html>";
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(1, 1, config(ViewSize::new(400, 300, 1.0)), sink.clone());
    h.send(ToContent::SetActive(true));
    load(&h, page);
    let (_, FromContent::Frame(first)) = wait_for(&rx, 1, Duration::from_secs(10), is_frame).unwrap() else { unreachable!() };
    let before = shown(&first, 0.0, 400, 300, 1.0);
    h.send(ToContent::TouchScroll { x: 100.0, y: 250.0, dx: 0.0, dy: 40.0 });
    let (_, FromContent::Frame(_next)) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Frame(f) if shown(f, 0.0, 400, 300, 1.0) != before)).expect("a repainted frame") else { unreachable!() };
}

/// The touch hits the topmost box, not the last scroller in document
/// order: a hidden or lower scrollable fixed box later in the document
/// does not take the drag from the dialog list above it.
#[test]
fn touch_scroll_ignores_hidden_or_covered_scrollers_under_the_dialog() {
    for cover in ["visibility:hidden;z-index:2", "z-index:0"] {
        let page = format!("<html><body style='margin:0;overflow:hidden'><div style='height:3000px'>tall</div>\
             <div style='position:fixed;top:0;left:0;width:100%;height:100%;z-index:1'><div id=l style='margin-top:10px;max-height:90px;overflow-y:auto'>\
             <p style='height:260px;margin:0'>list</p></div></div>\
             <aside id=a style='position:fixed;top:0;left:0;width:100%;height:200px;overflow-y:auto;{cover}'><div style='height:600px'>x</div></aside></body></html>");
        let (sink, rx) = sink();
        let h = spawn(1, &sink);
        load(&h, &page);
        wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
        h.send(ToContent::TouchScroll { x: 20.0, y: 50.0, dx: 0.0, dy: 50.0 });
        assert_eq!(eval_number(&h, &rx, "document.getElementById('l').scrollTop"), 50.0, "{cover}");
        assert_eq!(eval_number(&h, &rx, "document.getElementById('a').scrollTop"), 0.0, "{cover}");
    }
}

/// A body (or root) with `overflow: hidden` locks the viewport against
/// user scrolling; `auto` on the root, or no overflow at all, does not.
#[test]
fn hidden_overflow_on_the_root_or_body_locks_the_viewport() {
    let cases = [
        ("<html><body style='overflow:hidden'><div style='height:3000px'>t</div></body></html>", (true, true)),
        ("<html style='overflow:hidden'><body><div style='height:3000px'>t</div></body></html>", (true, true)),
        ("<html style='overflow-x:clip'><body><div style='height:3000px'>t</div></body></html>", (true, false)),
        ("<html style='overflow:auto'><body style='overflow:hidden'><div style='height:3000px'>t</div></body></html>", (false, false)),
        ("<html><body><div style='height:3000px'>t</div></body></html>", (false, false)),
    ];
    for (page, want) in cases {
        let (sink, rx) = sink();
        let h = spawn(1, &sink);
        load(&h, page);
        // (The state precedes the first frame; none is sent while it is all default.)
        let mut lock = (false, false);
        wait_for(&rx, 1, Duration::from_secs(10), |m| {
            if let FromContent::State(s) = m {
                lock = (s.scroll_lock_x, s.scroll_lock_y);
            }
            is_frame(m)
        })
        .expect("frame");
        assert_eq!(lock, want, "{page}");
    }
}

/// An MSE video that is never played shows its first picture in what the
/// UI presents for the latest frame, with the video layers on (the
/// default) as well as off.
#[test]
fn paused_mse_video_shows_its_first_picture() {
    std::env::set_var("RH_AUDIO", "null");
    for (fixture, mime) in [("red-av1-frag.mp4", "video/mp4; codecs=\"av01.0.00M.08\""), ("blue-h264-bframes-frag.mp4", "video/mp4; codecs=\"avc1.64000a\"")] {
        let data = std::fs::read(format!("{}/../crates/media/tests/fixtures/{fixture}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let hex: String = data.iter().map(|b| format!("{b:02x}")).collect();
        let html = format!("<html><body style='margin:0;background:#fff'>\
            <video id=v muted playsinline style='display:block;width:320px;height:180px;background:#808080'></video>\
            <script>\
            const hex = '{hex}'; const bytes = new Uint8Array(hex.length / 2);\
            for (let i = 0; i < bytes.length; i++) bytes[i] = parseInt(hex.substr(i * 2, 2), 16);\
                        if (!MediaSource.isTypeSupported('{mime}')) {{ document.getElementById('v').style.background = '#00ff00'; }} else {{\
              const v = document.getElementById('v'); const ms = new MediaSource();\
              ms.addEventListener('sourceopen', () => {{\
                const sb = ms.addSourceBuffer('{mime}');\
                sb.addEventListener('updateend', () => {{ if (ms.readyState === 'open') {{ ms.endOfStream(); }} }});\
                sb.appendBuffer(bytes);\
              }});\
              v.src = URL.createObjectURL(ms);\
            }}\
            </script></body></html>");
        let (sink, rx) = sink();
        let h = spawn(1, &sink);
        load(&h, &html);
        let mut last: Option<Frame> = None;
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut ok = false;
        while Instant::now() < deadline && !ok {
            while let Ok((_, _, msg)) = rx.recv_timeout(Duration::from_millis(100)) {
                if let FromContent::Frame(f) = msg { last = Some(f); }
            }
            let Some(f) = &last else { continue };
            let px = shown(f, 0.0, 800, 600, 1.0)[90 * 800 + 160] & 0xffffff;
            // A picture, or the page's marker for a codec this build cannot decode.
            ok = px != 0x808080 && px != 0xffffff;
        }
        assert!(ok, "{fixture}: the paused video never showed a picture");
    }
}

#[test]
fn screen_size_is_the_display_in_css_pixels_rounded_up() {
    let phone = ViewSize::new(1080, 1800, 2.625).with_screen(1080, 2340);
    assert_eq!(phone.screen_css(), Some((412.0, 892.0)));
    let s8 = ViewSize::new(1080, 1700, 3.0).with_screen(1080, 2220);
    assert_eq!(s8.screen_css(), Some((360.0, 740.0)));
    assert_eq!(ViewSize::new(1080, 1800, 2.625).screen_css(), None);
    assert_eq!(ViewSize::new(10, 10, 1.0).with_screen(0, 0).screen, None);
}

#[test]
fn a_download_link_reaches_the_browser_only_after_user_activation() {
    let (sink, rx) = sink();
    let (tx, downloads) = std::sync::mpsc::channel();
    let mut config = config(ViewSize::new(800, 600, 1.0));
    config.download = Some(Arc::new(move |request| { tx.send(request).unwrap(); }));
    let tab = unique_tab();
    let h = ContentHandle::spawn(tab, 1, config, sink);
    h.send(ToContent::SetActive(true));
    load(&h, r#"<!doctype html><body style="margin:0">
        <button style="width:200px;height:80px" onclick="download('/manual')">save</button>
        <script>
        function download(path) {
            let a = document.createElement('a');
            a.download = 'file';
            a.href = path;
            a.rel = 'noreferrer';
            document.body.appendChild(a);
            a.click();
        }
        download('/automatic');
        </script>"#);
    wait_for(&rx, tab, Duration::from_secs(10), is_frame).expect("first frame");
    h.send(ToContent::PointerDown { x: 50.0, y: 30.0, button: 0, mods: Default::default(), click_count: 1 });
    h.send(ToContent::PointerUp { x: 50.0, y: 30.0, button: 0, mods: Default::default(), inside: true });
    let download = downloads.recv_timeout(Duration::from_secs(10)).expect("activated download");
    assert_eq!(download.url.path, "/manual");
    assert!(download.user_activation);
    assert_eq!(download.referrer_policy, rabbithole_engine::net::ReferrerPolicy::NoReferrer);
}

/// A menu that hangs from the header, over content that comes later in the
/// document: the wheel and the finger scroll it, not the page.
#[test]
fn a_menu_over_the_page_takes_the_wheel_and_the_finger() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<!doctype html><body style='margin:0'><header style='position:relative;z-index:50;height:40px'>\
        <div style='position:absolute;top:40px;left:-200px;transform:translateX(200px)'><div id=menu style='width:200px;height:100px;overflow-y:auto'><div style='height:900px'></div></div></div>\
        </header><main style='position:relative'><div style='height:3000px'></div></main>");
    assert!(frame_with(&rx, |f| f.scroll_container_at_axis((50., 90.), (0., 0.), true)), "the browser asks the page there");
    h.send(ToContent::Wheel { x: 50., y: 90., dx: 0., dy: 30., mods: Modifiers::default(), scrolled: false, precise: true });
    assert_eq!(eval_number(&h, &rx, "document.getElementById('menu').scrollTop"), 30.);
    for _ in 0..3 {
        h.send(ToContent::TouchScroll { x: 50., y: 90., dx: 0., dy: 20. });
    }
    assert_eq!(eval_number(&h, &rx, "document.getElementById('menu').scrollTop"), 90.);
}
