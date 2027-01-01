//! An embedded document that is far from the viewport, or in a hidden tab,
//! is throttled by the browser (`ToContent::Throttle`): its CSS animation,
//! animation frames, paints and frames sent to the UI all stop, and they
//! resume at once when the throttle is lifted. A near frame is unaffected.
#![cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
use super::*;
use crate::gui::ipc::embedding::Embedding;

fn embedded_config() -> ContentConfig {
    let mut cfg = config(ViewSize::new(800, 600, 1.0));
    cfg.embedding = Some(Embedding {
        name: String::new(),
        partition: 0,
        ancestors: vec!["https://parent.test".to_string()],
        origin_sandboxed: false, sandbox_flags: 0,
        scripts_disabled: false,
        margins: Default::default(), forms_disabled: false, popups_disabled: false,
        frame_policy: Vec::new(),
        delegation: Default::default(),
    });
    cfg
}

fn spawn_embedded(tab: u64, sink: &Sink) -> ContentHandle {
    let h = ContentHandle::spawn(tab, 1, embedded_config(), sink.clone());
    h.send(ToContent::SetActive(true));
    h
}

/// A frame whose only activity is a CSS animation and an animation-frame loop.
const ANIMATED: &str = "<!doctype html><html><head><style>\
    @keyframes spin{from{transform:translateX(0)}to{transform:translateX(200px)}}\
    #m{position:absolute;top:50px;left:0;width:60px;height:40px;background:#c33;animation:spin 1s linear infinite}\
    </style></head><body style='margin:0'><div id=m></div>\
    <script>var raf=0,nextRaf=0;function f(){if(++raf===nextRaf)console.log('raf-ready');requestAnimationFrame(f)}requestAnimationFrame(f)</script></body></html>";

fn paints_of(tab: u64) -> u64 {
    let all = super::super::worker::TEST_PAINT_STATS.lock().unwrap();
    all.iter().find(|e| e.0 == tab).map(|e| e.1.full + e.1.partial).unwrap_or(0)
}

fn count(rx: &Received, tab: u64, span: Duration) -> usize {
    let end = Instant::now() + span;
    let mut n = 0;
    while wait_for(rx, tab, end.saturating_duration_since(Instant::now()), is_frame).is_some() { n += 1; }
    n
}

/// Sample a throttled frame for the whole interval so an intermittent
/// wake-up or paint cannot escape the upper bounds.
fn rates(h: &ContentHandle, rx: &Received, tab: u64, span: Duration) -> (u64, usize, i64) {
    let (p0, r0) = (paints_of(tab), eval_num(h, rx, tab, "raf"));
    let frames = count(rx, tab, span);
    (paints_of(tab) - p0, frames, eval_num(h, rx, tab, "raf") - r0)
}

#[derive(Clone, Copy, Debug)]
struct Activity {
    frames: u32,
    raf: u32,
    ticks: u32,
}

const ANIMATING: Activity = Activity { frames: 10, raf: 10, ticks: 0 };

/// Arm one-shot signals in the existing callbacks before showing the page.
/// Repeated Eval messages would drive the event loop themselves. Wait for
/// real paints, deliveries and callbacks together, allowing a slow runner
/// 200 ms per step, well below a hidden tab's one-second timer interval.
fn expect_activity(h: &ContentHandle, rx: &Received, tab: u64, goal: Activity, show: impl FnOnce()) {
    let mut arm = format!("nextRaf=raf+{}", goal.raf);
    if goal.ticks != 0 {
        arm.push_str(&format!(";nextTick=ticks+{}", goal.ticks));
    }
    eval_str(h, rx, tab, &arm);
    let p0 = paints_of(tab);
    let start = Instant::now();
    let deadline = start + Duration::from_millis(200) * goal.frames.max(goal.raf).max(goal.ticks);
    show();
    let mut frames = 0;
    let mut raf = false;
    let mut ticks = goal.ticks == 0;
    while let Ok((when, id, msg)) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        if when > deadline { break; }
        if id != tab { continue; }
        match msg {
            FromContent::Frame(_) => {
                frames += 1;
                // SetActive itself dirties the page. A second frame checks
                // that the animation resumed promptly as well.
                if frames == 2 {
                    assert!(when <= start + Duration::from_millis(1500), "second frame after {:?}", when.saturating_duration_since(start));
                }
            }
            FromContent::Console(lines) => for (_, line) in lines {
                raf |= line == "raf-ready";
                ticks |= line == "timer-ready";
            },
            _ => {}
        }
        if frames >= goal.frames && paints_of(tab) - p0 >= u64::from(goal.frames) && raf && ticks {
            eprintln!("reached {goal:?} in {:?}, {} paints and {frames} frames", start.elapsed(), paints_of(tab) - p0);
            return;
        }
    }
    panic!("missed {goal:?} in {:?}, {} paints, {frames} frames, raf ready {raf}, timer ready {ticks}", start.elapsed(), paints_of(tab) - p0);
}

fn start(tab: u64, throttle_first: bool) -> (ContentHandle, Received) {
    let (sink, rx) = sink();
    let h = spawn_embedded(tab, &sink);
    if throttle_first { h.send(ToContent::Throttle(true)); }
    load(&h, ANIMATED);
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    count(&rx, tab, Duration::from_millis(1500));
    (h, rx)
}

#[test]
fn a_far_frame_animates_paints_and_sends_far_less_than_a_near_one() {
    let (near, far) = (unique_tab(), unique_tab());
    let (hn, rn) = start(near, false);
    let (hf, rf) = start(far, true);
    let span = Duration::from_millis(2500);
    expect_activity(&hn, &rn, near, Activity { frames: 20, raf: 20, ticks: 0 }, || {});
    let f = rates(&hf, &rf, far, span);
    eprintln!("far (paints, frames, raf) {f:?} over 2.5 s");
    assert!(f.0 <= 2, "{} paints of a throttled frame in 2.5 s", f.0);
    assert!(f.1 <= 2, "{} frames sent for a throttled frame in 2.5 s", f.1);
    assert!(f.2 <= 12, "{} animation frames in a throttled frame in 2.5 s", f.2);
}

#[test]
fn throttling_a_running_frame_stops_it_and_lifting_it_resumes_at_once() {
    let tab = unique_tab();
    let (h, rx) = start(tab, false);
    let span = Duration::from_millis(1500);
    expect_activity(&h, &rx, tab, ANIMATING, || {});
    // What the browser sends when the frame scrolls far, or its tab goes to the background.
    h.send(ToContent::SetActive(false));
    h.send(ToContent::Throttle(true));
    count(&rx, tab, Duration::from_millis(500));
    let held = rates(&h, &rx, tab, span);
    eprintln!("throttled and hidden {held:?} over 1.5 s");
    assert!(held.0 <= 1 && held.1 <= 1 && held.2 <= 8, "a throttled, hidden frame still works: {held:?}");
    expect_activity(&h, &rx, tab, ANIMATING, || {
        h.send(ToContent::Throttle(false));
        h.send(ToContent::SetActive(true));
    });
}

/// A tab that goes to the background sends SetActive(false) through its frame
/// tree: the frames of the tab are throttled with it, and wake with the tab.
#[test]
fn the_frames_of_a_hidden_tab_are_throttled_and_resume_with_the_tab() {
    use crate::gui::embedded::Tree;
    let tab = unique_tab();
    let (h, rx) = start(tab, false);
    let tree = Tree::with_frame_for_test(h);
    let handle = || tree.live_frames().next().expect("the frame").0;
    let span = Duration::from_millis(1500);
    expect_activity(handle(), &rx, tab, ANIMATING, || {});
    tree.route(&ToContent::SetActive(false), (0.0, 0.0), None);
    count(&rx, tab, Duration::from_millis(500));
    let hidden = rates(handle(), &rx, tab, span);
    eprintln!("tab hidden {hidden:?} over 1.5 s");
    assert!(hidden.0 <= 1 && hidden.1 <= 1 && hidden.2 <= 8, "the frame of a hidden tab still works: {hidden:?}");
    expect_activity(handle(), &rx, tab, ANIMATING, || {
        tree.route(&ToContent::SetActive(true), (0.0, 0.0), None);
    });
}

/// A top-level page with animation frames, a fast interval and a visibility log.
const TOP_LEVEL: &str = "<!doctype html><html><head><style>\
    @keyframes spin{from{transform:translateX(0)}to{transform:translateX(200px)}}\
    #m{position:absolute;top:50px;left:0;width:60px;height:40px;background:#c33;animation:spin 1s linear infinite}\
    </style></head><body style='margin:0'><div id=m></div>\
    <script>var raf=0,ticks=0,vis=[],nextRaf=0,nextTick=0;\
    function f(){if(++raf===nextRaf)console.log('raf-ready');requestAnimationFrame(f)}requestAnimationFrame(f);\
    setInterval(function(){if(++ticks===nextTick)console.log('timer-ready')},16);\
    document.addEventListener('visibilitychange',function(){vis.push(document.visibilityState+':'+document.hidden)})</script></body></html>";

fn eval_num(h: &ContentHandle, rx: &Received, tab: u64, expr: &str) -> i64 {
    eval_str(h, rx, tab, expr).parse().expect("numeric callback counter")
}

fn eval_str(h: &ContentHandle, rx: &Received, tab: u64, expr: &str) -> String {
    h.send(ToContent::Eval(expr.into()));
    match wait_for(rx, tab, Duration::from_secs(10), |m| matches!(m, FromContent::EvalResult(_))) {
        Some((_, FromContent::EvalResult(r))) => r.trim().trim_matches('\'').to_string(),
        _ => panic!("no evaluation result"),
    }
}

/// A top-level tab that goes to the background stops its animation frames,
/// paints and frames sent, runs its timers about once a second, reports
/// `hidden`, and runs normally again as soon as it is shown.
#[test]
fn a_hidden_top_level_tab_is_throttled_and_resumes_when_shown() {
    if std::env::var("RH_BG_THROTTLE").as_deref() == Ok("0") { return; }
    let tab = unique_tab();
    let (sink, rx) = sink();
    // Keep the entire moving box visible (x <= 260, y <= 90) while
    // limiting the raster work competing with timers on a busy runner.
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(320, 180, 1.0)), sink);
    h.send(ToContent::SetActive(true));
    load(&h, TOP_LEVEL);
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    count(&rx, tab, Duration::from_millis(1500));
    assert_eq!(eval_str(&h, &rx, tab, "document.visibilityState + ':' + document.hidden"), "visible:false");
    expect_activity(&h, &rx, tab, Activity { frames: 10, raf: 20, ticks: 30 }, || {});

    h.send(ToContent::SetActive(false));
    count(&rx, tab, Duration::from_millis(1500));
    assert_eq!(eval_str(&h, &rx, tab, "document.visibilityState + ':' + document.hidden"), "hidden:true");
    assert_eq!(eval_str(&h, &rx, tab, "vis.join()"), "hidden:true");
    let (p0, r0, k0) = (paints_of(tab), eval_num(&h, &rx, tab, "raf"), eval_num(&h, &rx, tab, "ticks"));
    let frames = count(&rx, tab, Duration::from_millis(3500));
    let (paints, raf, ticks) = (paints_of(tab) - p0, eval_num(&h, &rx, tab, "raf") - r0, eval_num(&h, &rx, tab, "ticks") - k0);
    eprintln!("hidden paints {paints} frames {frames} raf {raf} ticks {ticks} over 3.5 s");
    assert!(paints <= 1 && frames <= 1, "a hidden tab painted {paints} times and sent {frames} frames");
    assert!(raf <= 1, "{raf} animation frames in a hidden tab");
    assert!((1..=8).contains(&ticks), "timers of a hidden tab should run about once a second, got {ticks} ticks in 3.5 s");

    expect_activity(&h, &rx, tab, Activity { frames: 8, raf: 15, ticks: 15 }, || {
        h.send(ToContent::SetActive(true));
    });
    assert_eq!(eval_str(&h, &rx, tab, "vis.join()"), "hidden:true,visible:false");
}

/// Each hidden/shown change of a top-level tab fires `visibilitychange` exactly once, whether or not
/// the tab is also throttled (`RH_BG_THROTTLE=0` leaves only the embedder's own path).
#[test]
fn a_visibility_cycle_of_a_top_level_tab_fires_one_event_per_change() {
    let tab = unique_tab();
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(800, 600, 1.0)), sink);
    h.send(ToContent::SetActive(true));
    load(&h, TOP_LEVEL);
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    count(&rx, tab, Duration::from_millis(500));
    for _ in 0..2 {
        h.send(ToContent::SetActive(false));
        count(&rx, tab, Duration::from_millis(1200));
        assert_eq!(eval_str(&h, &rx, tab, "document.visibilityState + ':' + document.hidden"), "hidden:true");
        h.send(ToContent::SetActive(true));
        count(&rx, tab, Duration::from_millis(1200));
        assert_eq!(eval_str(&h, &rx, tab, "document.visibilityState + ':' + document.hidden"), "visible:false");
    }
    assert_eq!(eval_str(&h, &rx, tab, "vis.join()"), "hidden:true,visible:false,hidden:true,visible:false");
}
