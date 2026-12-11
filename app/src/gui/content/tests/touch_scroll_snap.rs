//! The explicit gesture terminal and handoff exercise the content worker queue.
use super::*;

const PAGE: &str = r#"
<!doctype html>
<style>
html, body { margin: 0 }
#snap { width: 150px; height: 452px; overflow-y: auto; scroll-snap-type: y mandatory }
section { height: 452px; scroll-snap-align: start }
</style>
<div id="snap"><section>A</section><section>B</section><section>C</section></div>
<script>
var scroller = document.getElementById('snap'), events = [];
scroller.addEventListener('scroll', () => events.push('scroll:' + scroller.scrollTop));
scroller.addEventListener('scrollend', () => events.push('end:' + scroller.scrollTop));
</script>
"#;

fn next_gesture_reply(rx: &Received) -> FromContent {
    wait_for(rx, 1, Duration::from_secs(10), |msg| {
        matches!(msg, FromContent::ScrollGestureRemainder { .. } | FromContent::ScrollGestureClosed { .. })
    }).expect("gesture response").1
}

fn delta(h: &ContentHandle, id: u64, x: f32, dy: f32) {
    h.send(ToContent::ScrollGestureDelta { id, x, y: 30.0, dx: 0.0, dy });
}

#[test]
fn touch_scroll_snap_end_settles_and_cancel_keeps_raw_offset() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, PAGE);
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    h.send(ToContent::TouchScroll { x: 30.0, y: 30.0, dx: 0.0, dy: 20.0 });
    assert_eq!(eval_number(&h, &rx, "scroller.scrollTop"), 20.0);
    assert_eq!(eval_number(&h, &rx, "scroller.scrollTop=0;events=[];events.length"), 0.0);

    h.send(ToContent::BeginScrollGesture { id: 1 });
    for _ in 0..6 {
        delta(&h, 1, 30.0, 37.0);
    }
    assert_eq!(eval_number(&h, &rx, "scroller.scrollTop"), 222.0);
    h.send(ToContent::EndScrollGesture { id: 1 });
    assert!(matches!(next_gesture_reply(&rx), FromContent::ScrollGestureClosed { id: 1 }));
    assert_eq!(eval_number(&h, &rx, "scroller.scrollTop"), 0.0);
    assert_eq!(eval_number(&h, &rx, "events.length"), 8.0);
    assert_eq!(eval_number(&h, &rx, "+(events.slice(-2).join(',') === 'scroll:0,end:0')"), 1.0);

    h.send(ToContent::EndScrollGesture { id: 1 });
    h.send(ToContent::BeginScrollGesture { id: 1 });
    delta(&h, 1, 30.0, 100.0);
    h.send(ToContent::BeginScrollGesture { id: 2 });
    delta(&h, 2, 30.0, 230.0);
    h.send(ToContent::CancelScrollGesture { id: 2 });
    h.send(ToContent::EndScrollGesture { id: 2 });
    assert!(matches!(next_gesture_reply(&rx), FromContent::ScrollGestureClosed { id: 2 }));
    assert_eq!(eval_number(&h, &rx, "scroller.scrollTop"), 230.0);
    assert_eq!(eval_number(&h, &rx, "events.length"), 9.0);
}

#[test]
fn touch_scroll_snap_handoff_keeps_inverse_deltas_and_terminal_in_fifo() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, PAGE);
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    h.send(ToContent::BeginScrollGesture { id: 1 });
    delta(&h, 1, 30.0, 222.0);
    delta(&h, 1, 500.0, 62.0);
    delta(&h, 1, 30.0, -31.0);
    h.send(ToContent::EndScrollGesture { id: 1 });
    for expected in [62.0, -31.0] {
        let msg = next_gesture_reply(&rx);
        assert!(matches!(msg, FromContent::ScrollGestureRemainder { id: 1, dx, dy }
            if dx == 0.0 && dy == expected), "{msg:?}");
    }
    assert!(matches!(next_gesture_reply(&rx), FromContent::ScrollGestureClosed { id: 1 }));
    assert_eq!(eval_number(&h, &rx, "scroller.scrollTop"), 222.0);
    assert_eq!(eval_number(&h, &rx, "events.length"), 1.0);

    h.send(ToContent::BeginScrollGesture { id: 2 });
    delta(&h, 2, 30.0, 8.0);
    h.send(ToContent::SetActive(false));
    h.send(ToContent::EndScrollGesture { id: 2 });
    assert!(matches!(next_gesture_reply(&rx), FromContent::ScrollGestureClosed { id: 2 }));
    h.send(ToContent::SetActive(true));
    assert_eq!(eval_number(&h, &rx, "scroller.scrollTop"), 230.0);
}
