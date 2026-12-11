//! Focus rings and video layers: a ring only rejects a video layer when it
//! is painted, and a ring is painted for `:focus-visible` focus only.
use super::*;

/// The newest frame within `quiet` of the last one received.
fn settle(rx: &Received, quiet: Duration, limit: Duration) -> Option<Frame> {
    let end = Instant::now() + limit;
    let mut last = None;
    while Instant::now() < end {
        match wait_for(rx, 1, quiet, is_frame) {
            Some((_, FromContent::Frame(f))) => last = Some(f),
            _ => break,
        }
    }
    last
}

/// Gives the video `#v` pictures (the first sizes it, later ones replace it)
/// and returns the frame that shows it as a layer.
fn play(h: &ContentHandle, rx: &Received, in_frame: bool) -> Frame {
    for phase in [1u8, 2, 3] {
        h.send(ToContent::TestVideoFrame { id: "v".into(), in_frame, phase });
        wait_for_flush(h);
    }
    let frame = rx.try_iter().filter_map(|(_, _, msg)| match msg {
        FromContent::Frame(frame) => Some(frame),
        _ => None,
    }).last().expect("frame after video pictures");
    assert!(!frame.video.is_empty(), "the video never became a layer");
    frame
}

fn started(html: &str, in_frame: bool) -> (ContentHandle, Received, Frame) {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, html);
    wait_for(&rx, 1, Duration::from_secs(20), is_frame).expect("first frame");
    // A paint of the outer document can precede the iframe's DOM.
    if in_frame {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            h.send(ToContent::Eval("!!document.querySelector('iframe')?.contentDocument?.getElementById('v')".into()));
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Some((_, FromContent::EvalResult(result))) = wait_for(&rx, 1, remaining, |msg| matches!(msg, FromContent::EvalResult(_))) else {
                panic!("iframe video readiness check timed out");
            };
            if result == "true" {
                break;
            }
            assert!(Instant::now() < deadline, "iframe video was not ready: {result}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let first = play(&h, &rx, in_frame);
    (h, rx, first)
}

fn escape(html: &str) -> String {
    html.replace('&', "&amp;").replace('"', "&quot;")
}

fn tab(h: &ContentHandle) {
    h.send(ToContent::Key(KeyInput { key: "Tab".into(), code: "Tab".into(), pressed: true, ..Default::default() }));
}

fn tap(h: &ContentHandle, x: f32, y: f32) {
    h.send(ToContent::PointerMove { x, y, mods: Default::default() });
    h.send(ToContent::PointerDown { x, y, button: 0, mods: Default::default(), click_count: 1 });
    h.send(ToContent::PointerUp { x, y, button: 0, mods: Default::default(), inside: true });
}

fn active_id(h: &ContentHandle, rx: &Received) -> String {
    h.send(ToContent::Eval("document.activeElement.id".into()));
    match wait_for(rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::EvalResult(_))) {
        Some((_, FromContent::EvalResult(r))) => r,
        _ => panic!("no answer"),
    }
}

/// A video (the picture is 16:9: it fills the box) with a button right under
/// it: the focus ring around the button reaches into the video.
const BUTTON_PAGE: &str = "<style>*{margin:0}video{display:block;width:320px;height:180px}button{display:block;width:120px;height:40px}</style>\
    <video id=v></video><button id=b>Play</button>";

#[test]
fn tapping_a_button_next_to_a_video_keeps_its_layer() {
    let (h, rx, first) = started(BUTTON_PAGE, false);
    assert_eq!(first.video.len(), 1);
    tap(&h, 40.0, 200.0);
    assert!(active_id(&h, &rx).contains('b'), "the button has focus");
    let last = settle(&rx, Duration::from_millis(700), Duration::from_secs(5)).unwrap_or(first);
    assert_eq!(last.video.len(), 1, "a tapped control paints no ring, so the video keeps its layer");
}

#[test]
fn keyboard_focus_ring_over_a_video_rejects_the_layer() {
    let (h, rx, first) = started(BUTTON_PAGE, false);
    assert_eq!(first.video.len(), 1);
    tab(&h);
    wait_for(&rx, 1, Duration::from_secs(20), |msg| {
        matches!(msg, FromContent::State(state) if state.focused)
    }).expect("Tab reported focus");
    // The worker reports focus before painting. Receive that paint before
    // sending Eval, whose reply wait consumes other queued messages.
    let Some((_, FromContent::Frame(focused_frame))) = wait_for(&rx, 1, Duration::from_secs(20), |msg| {
        matches!(msg, FromContent::Frame(frame) if frame.seq > first.seq)
    }) else {
        panic!("no new frame after Tab reported focus");
    };
    assert!(active_id(&h, &rx).contains('b'), "Tab focused the button");
    assert!(focused_frame.video.is_empty(), "the ring is painted over the video: no layer");
}

#[test]
fn a_focus_outline_the_page_turned_off_paints_no_ring_and_keeps_the_layer() {
    // Players focus an element holding the video by script and set
    // `outline: none` on it: nothing is painted over the video.
    let page = BUTTON_PAGE.replace("button{display:block", "button{outline:none;display:block");
    let (h, rx, first) = started(&page, false);
    assert_eq!(first.video.len(), 1);
    tab(&h);
    assert!(active_id(&h, &rx).contains('b'), "Tab focused the button");
    let last = settle(&rx, Duration::from_millis(700), Duration::from_secs(5)).unwrap_or(first);
    assert_eq!(last.video.len(), 1, "no ring is painted, so the video keeps its layer");
}

#[test]
fn a_focused_iframe_with_a_video_keeps_the_layer() {
    let child = "<style>*{margin:0}video{display:block;width:320px;height:180px}</style><video id=v></video>";
    let page = format!("<style>*{{margin:0}}iframe{{display:block;border:0;width:300px;height:200px}}</style><iframe id=f srcdoc=\"{}\"></iframe>", escape(child));
    let (h, rx, first) = started(&page, true);
    assert_eq!(first.video.len(), 1);
    // A tap inside the frame focuses it; its owner gets no ring.
    tap(&h, 150.0, 90.0);
    assert!(active_id(&h, &rx).contains('f'), "the iframe has focus");
    let last = settle(&rx, Duration::from_millis(700), Duration::from_secs(5)).unwrap_or(first);
    assert_eq!(last.video.len(), 1, "the frame's own document draws its rings: the layer stays");
    // Keyboard focus on the frame owner draws no UI ring either.
    tab(&h);
    let last = settle(&rx, Duration::from_millis(700), Duration::from_secs(5)).unwrap_or(last);
    assert_eq!(last.video.len(), 1);
}
