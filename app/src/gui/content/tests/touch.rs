//! Finger input on the content thread: pointer and touch events with the
//! answers the UI waits for, the gesture owner's inputs and the tap that
//! follows a finger lifting. The page takes touch input as on Android
//! (`TestTouchCompat`).
use super::*;
use rabbithole_engine::Modifiers;

fn eval(h: &ContentHandle, rx: &Received, source: &str) -> String {
    h.send(ToContent::Eval(source.into()));
    let (_, result) = wait_for(rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::EvalResult(_))).expect("eval answered");
    let FromContent::EvalResult(result) = result else { unreachable!() };
    result.trim().to_string()
}

fn touch(h: &ContentHandle, seq: u32, phase: TouchPhase, x: f32, y: f32, cancelable: bool) {
    h.send(ToContent::Touch { seq, phase, id: 7, x, y, mods: Modifiers::default(), cancelable });
}

fn ready(html: &str) -> (ContentHandle, Received) {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, html);
    wait_for(&rx, 1, Duration::from_secs(20), is_frame).expect("first frame");
    h.send(ToContent::TestTouchCompat);
    (h, rx)
}

fn ack(rx: &Received, seq: u32) -> (bool, u8) {
    let (_, m) = wait_for(rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::TouchAck { seq: s, .. } if *s == seq)).expect("touch ack");
    let FromContent::TouchAck { prevented, touch_action, .. } = m else { unreachable!() };
    (prevented, touch_action & crate::gui::touch::TOUCH_ACTION_AUTO)
}

const SLIDER: &str = r#"<!doctype html><body style='margin:0'>
<div id=track style='width:400px;height:80px;background:#ccc;touch-action:none'></div>
<script>
var log = [];
var t = document.getElementById('track');
t.addEventListener('pointerdown', e => { t.setPointerCapture(e.pointerId); log.push('down:' + e.pointerType); });
t.addEventListener('pointermove', e => { log.push('move:' + Math.round(e.clientX)); });
t.addEventListener('pointerup', e => { log.push('up'); });
t.addEventListener('pointercancel', e => { log.push('cancel'); });
</script>"#;

#[test]
fn a_pointer_slider_follows_the_finger() {
    let (h, rx) = ready(SLIDER);
    touch(&h, 1, TouchPhase::Start, 10.0, 20.0, true);
    touch(&h, 2, TouchPhase::Move, 60.0, 22.0, true);
    touch(&h, 3, TouchPhase::Move, 120.0, 22.0, true);
    touch(&h, 4, TouchPhase::End, 120.0, 22.0, false);
    let log = eval(&h, &rx, "log.join(',')");
    assert_eq!(log, "'down:touch,move:60,move:120,up'");
}

#[test]
fn the_start_answer_reports_touch_action() {
    let (h, rx) = ready(SLIDER);
    touch(&h, 1, TouchPhase::Start, 10.0, 20.0, true);
    let (prevented, action) = ack(&rx, 1);
    assert!(!prevented);
    assert_eq!(action, 0, "touch-action: none allows no pan");
    touch(&h, 2, TouchPhase::End, 10.0, 20.0, false);
    // Outside the element: auto.
    touch(&h, 3, TouchPhase::Start, 10.0, 300.0, true);
    assert_eq!(ack(&rx, 3), (false, crate::gui::touch::TOUCH_ACTION_AUTO));
}

#[test]
fn a_page_that_uses_touch_action_blocks_the_scroll_decision() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, SLIDER);
    let (_, st) = wait_for(&rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::State(s) if s.touch_blocking)).expect("state");
    let FromContent::State(st) = st else { unreachable!() };
    assert!(st.touch_blocking && st.touch_listeners);
    drop(h);
}

#[test]
fn a_page_without_touch_listeners_asks_nothing() {
    let (sink, rx) = sink();
    let _h = spawn(1, &sink);
    load(&_h, "<p>plain</p>");
    assert!(wait_for(&rx, 1, Duration::from_millis(500), |m| matches!(m, FromContent::State(s) if s.touch_blocking || s.touch_listeners)).is_none());
}

const CANCELLING: &str = r#"<!doctype html><body style='margin:0'>
<a id=link href='/next' style='display:block;height:50px'>next</a>
<script>
var log = [];
var cancelStart = false, cancelEnd = false, cancelMove = false;
var a = document.getElementById('link');
a.addEventListener('touchstart', e => { log.push('ts'); if (cancelStart) e.preventDefault(); }, {passive: false});
a.addEventListener('touchmove', e => { log.push('tm'); if (cancelMove) e.preventDefault(); }, {passive: false});
a.addEventListener('touchend', e => { log.push('te'); if (cancelEnd) e.preventDefault(); }, {passive: false});
a.addEventListener('click', e => { log.push('click'); e.preventDefault(); });
</script>"#;

fn tap(h: &ContentHandle, first_seq: u32) {
    let mods = Modifiers::default();
    touch(h, first_seq, TouchPhase::Start, 10.0, 10.0, true);
    h.send(ToContent::PointerMove { x: 10.0, y: 10.0, mods });
    touch(h, first_seq + 1, TouchPhase::End, 10.0, 10.0, true);
    h.send(ToContent::PointerMove { x: 10.0, y: 10.0, mods });
    h.send(ToContent::PointerDown { x: 10.0, y: 10.0, button: 0, mods, click_count: 1 });
    h.send(ToContent::PointerUp { x: 10.0, y: 10.0, button: 0, mods, inside: true });
}

#[test]
fn a_tap_still_clicks() {
    let (h, rx) = ready(CANCELLING);
    tap(&h, 1);
    assert_eq!(eval(&h, &rx, "log.join(',')"), "'ts,te,click'");
}

#[test]
fn a_tap_on_a_link_navigates() {
    let (h, rx) = ready("<html><body style='margin:0'><a href='/next' style='display:block;height:50px'>next</a></body></html>");
    tap(&h, 1);
    let (_, nav) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Navigate { .. })).expect("navigation request");
    let FromContent::Navigate { request, .. } = nav else { unreachable!() };
    assert_eq!(request.url.to_string(), "https://example.test/next");
}

#[test]
fn a_cancelled_touchstart_is_reported_and_stops_the_click() {
    let (h, rx) = ready(CANCELLING);
    eval(&h, &rx, "cancelStart = true");
    tap(&h, 1);
    assert_eq!(ack(&rx, 1).0, true);
    assert_eq!(eval(&h, &rx, "log.join(',')"), "'ts,te'");
}

#[test]
fn a_cancelled_touchend_stops_the_click() {
    let (h, rx) = ready(CANCELLING);
    eval(&h, &rx, "cancelEnd = true");
    tap(&h, 1);
    assert_eq!(eval(&h, &rx, "log.join(',')"), "'ts,te'");
}

#[test]
fn a_cancelled_touchmove_is_reported() {
    let (h, rx) = ready(CANCELLING);
    eval(&h, &rx, "cancelMove = true");
    touch(&h, 1, TouchPhase::Start, 10.0, 10.0, true);
    touch(&h, 2, TouchPhase::Move, 10.0, 40.0, true);
    assert_eq!(ack(&rx, 1).0, false);
    assert_eq!(ack(&rx, 2).0, true);
    touch(&h, 3, TouchPhase::End, 10.0, 40.0, true);
}

#[test]
fn only_cancelable_starts_and_moves_are_answered() {
    let (h, rx) = ready(CANCELLING);
    touch(&h, 1, TouchPhase::Start, 10.0, 10.0, true);
    touch(&h, 2, TouchPhase::Move, 10.0, 40.0, false);
    touch(&h, 3, TouchPhase::Move, 10.0, 50.0, true);
    touch(&h, 4, TouchPhase::End, 10.0, 50.0, false);
    // Handled in order: its answer comes after every answer to a touch.
    h.send(ToContent::Eval("'after'".into()));
    let mut acks = Vec::new();
    loop {
        match wait_for(&rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::TouchAck { .. } | FromContent::EvalResult(_))) {
            Some((_, FromContent::TouchAck { seq, .. })) => acks.push(seq),
            Some(_) => break,
            None => panic!("no answer after the touches, only to {acks:?}"),
        }
    }
    assert_eq!(acks, vec![1, 3]);
}

/// A listener the page adds as it hears the finger is told of in the answer,
/// so that the UI waits for what it says.
#[test]
fn the_answer_tells_of_a_listener_added_as_the_finger_went_down() {
    let (h, rx) = ready(r#"<!doctype html><body style='margin:0'>
<div id=a style='width:100px;height:100px'></div><div id=b style='width:100px;height:100px'></div><script>
var a = document.getElementById('a'), b = document.getElementById('b');
a.addEventListener('pointerdown', () => document.addEventListener('touchmove', e => e.preventDefault(), {passive: false}));
b.addEventListener('pointerdown', () => {});
</script>"#);
    let listening = |seq: u32, phase: TouchPhase, y: f32| {
        touch(&h, seq, phase, 10.0, y, true);
        let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::TouchAck { seq: s, .. } if *s == seq)).expect("touch ack");
        let FromContent::TouchAck { listening, prevented, .. } = m else { unreachable!() };
        (listening, prevented)
    };
    assert_eq!(listening(1, TouchPhase::Start, 150.0), (false, false));
    touch(&h, 2, TouchPhase::End, 10.0, 150.0, false);
    assert_eq!(listening(3, TouchPhase::Start, 50.0), (true, false));
    assert_eq!(listening(4, TouchPhase::Move, 80.0), (true, true));
}

#[test]
fn a_page_that_is_gone_still_answers() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    touch(&h, 5, TouchPhase::Start, 10.0, 10.0, true);
    assert_eq!(ack(&rx, 5), (false, crate::gui::touch::TOUCH_ACTION_AUTO));
}

#[test]
fn a_browser_pan_cancels_the_pointer_and_keeps_touch_events() {
    let (h, rx) = ready(&SLIDER.replace("touch-action:none", "touch-action:auto"));
    eval(&h, &rx, "t.addEventListener('touchmove', e => { log.push('tm:' + e.cancelable); }); t.addEventListener('touchend', e => log.push('te'))");
    touch(&h, 1, TouchPhase::Start, 10.0, 20.0, true);
    touch(&h, 2, TouchPhase::Move, 10.0, 40.0, true);
    h.send(ToContent::TouchPointerCancel { id: 7, mods: Modifiers::default() });
    touch(&h, 3, TouchPhase::Move, 10.0, 60.0, false);
    touch(&h, 4, TouchPhase::End, 10.0, 60.0, false);
    assert_eq!(eval(&h, &rx, "log.join(',')"), "'down:touch,move:10,tm:true,cancel,tm:false,te'");
}

fn moves(finger: u32, cancelable: bool, tag: f32) -> Inbox {
    Inbox::Ui(ToContent::Touch { seq: 0, phase: TouchPhase::Move, id: finger, x: tag, y: 0.0, mods: Modifiers::default(), cancelable })
}

fn xs(batch: Vec<Inbox>) -> Vec<f32> {
    super::worker::coalesce_for_tests(batch).into_iter().map(|m| match m {
        Inbox::Ui(ToContent::Touch { x, .. }) => x,
        _ => -1.0,
    }).collect()
}

#[test]
fn non_cancelable_moves_of_one_finger_coalesce() {
    assert_eq!(xs(vec![moves(7, false, 1.0), moves(7, false, 2.0), moves(7, false, 3.0)]), vec![3.0]);
}

#[test]
fn cancelable_moves_never_coalesce() {
    assert_eq!(xs(vec![moves(7, true, 1.0), moves(7, true, 2.0), moves(7, true, 3.0)]), vec![1.0, 2.0, 3.0]);
    assert_eq!(xs(vec![moves(7, true, 1.0), moves(7, false, 2.0), moves(7, false, 3.0)]), vec![1.0, 3.0]);
}

#[test]
fn other_fingers_and_other_messages_break_a_coalescing_run() {
    assert_eq!(xs(vec![moves(7, false, 1.0), moves(8, false, 2.0), moves(8, false, 3.0)]), vec![1.0, 3.0]);
    let end = Inbox::Ui(ToContent::Touch { seq: 0, phase: TouchPhase::End, id: 7, x: 9.0, y: 0.0, mods: Modifiers::default(), cancelable: false });
    assert_eq!(xs(vec![moves(7, false, 1.0), end, moves(7, false, 2.0), moves(7, false, 3.0)]), vec![1.0, 9.0, 3.0]);
}

#[test]
fn touch_counts_as_user_input() {
    assert!(super::worker::is_user_input_for_tests(&ToContent::Touch { seq: 0, phase: TouchPhase::Move, id: 1, x: 0.0, y: 0.0, mods: Modifiers::default(), cancelable: false }));
    assert!(super::worker::is_user_input_for_tests(&ToContent::TouchPointerCancel { id: 1, mods: Modifiers::default() }));
}

#[test]
fn the_start_answer_says_whether_a_pull_moves_the_page() {
    let (h, rx) = ready("<!doctype html><body style='margin:0;height:3000px'><div id=box style='height:100px;overflow:auto'><p style='height:500px'>x</div>");
    let mut seq = 0;
    let mut pulls = |y: f32| {
        seq += 2;
        touch(&h, seq, TouchPhase::Start, 10.0, y, true);
        let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::TouchAck { seq: s, .. } if *s == seq)).expect("touch ack");
        touch(&h, seq + 1, TouchPhase::End, 10.0, y, false);
        let FromContent::TouchAck { touch_action, .. } = m else { unreachable!() };
        touch_action & crate::gui::touch::TOUCH_PULLS_PAGE != 0
    };
    assert!(pulls(50.0) && pulls(300.0));
    eval(&h, &rx, "box.scrollTop = 30");
    assert!(!pulls(50.0) && pulls(300.0));
    eval(&h, &rx, "document.documentElement.style.overscrollBehaviorY = 'none'");
    assert!(!pulls(300.0));
}

#[test]
fn a_native_slider_follows_the_finger() {
    let (h, rx) = ready("<!doctype html><body style='margin:0'><input id=r type=range style='display:block;margin:0;width:216px;height:20px'>\
        <script>var log=[];for(const t of ['input','change','click'])r.addEventListener(t,()=>log.push(t+':'+r.value))</script>");
    touch(&h, 1, TouchPhase::Start, 108.0, 10.0, true);
    assert_eq!(ack(&rx, 1), (false, crate::gui::touch::TOUCH_ACTION_PAN_Y | crate::gui::touch::TOUCH_ACTION_PINCH));
    touch(&h, 2, TouchPhase::Move, 158.0, 12.0, true);
    assert!(!ack(&rx, 2).0);
    touch(&h, 3, TouchPhase::Move, 58.0, 40.0, true);
    touch(&h, 4, TouchPhase::End, 58.0, 40.0, false);
    assert_eq!(eval(&h, &rx, "log.join(',')"), "'input:75,input:25,change:25'");
}
