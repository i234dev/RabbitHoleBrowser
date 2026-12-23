//! Scroll steps that queue up while the content thread is busy are all
//! applied, but owe one rendering update: one `scroll` event per container
//! and one animation frame, not one per step.
use super::*;

/// Two scrollers, a target far down the first one and an animation loop that
/// costs more than a frame interval.
const PAGE: &str = "<!doctype html><body style='margin:0'>\
<div id=a style='height:200px;overflow:auto'><div style='height:900px'></div>\
<div id=target style='height:50px'></div><div style='height:2000px'></div></div>\
<div id=b style='height:200px;overflow:auto'><div style='height:3000px'></div></div>\
<script>\
var a=document.getElementById('a'),b=document.getElementById('b'),frames=0,na=0,nb=0,want=0;\
(function loop(){frames++;var end=performance.now()+25;while(performance.now()<end){}requestAnimationFrame(loop)})();\
a.addEventListener('scroll',function(){na++;if(a.scrollTop===want)console.log('a-done:'+frames)});\
b.addEventListener('scroll',function(){nb++;if(b.scrollTop===want)console.log('b-done')});\
new IntersectionObserver(function(es){es.forEach(function(e){if(e.isIntersecting)console.log('seen:'+a.scrollTop)})},{root:a}).observe(document.getElementById('target'));\
</script>";

fn start() -> (ContentHandle, Received) {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, PAGE);
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("frame");
    (h, rx)
}

/// Keep the thread busy so that what is sent next arrives as one batch.
fn block(h: &ContentHandle, want: u32) {
    h.send(ToContent::Eval(format!("var until=performance.now()+600;while(performance.now()<until){{}}want={want};frames=0;0")));
}

fn step(h: &ContentHandle, y: f32, wheel: bool) {
    h.send(if wheel {
        ToContent::Wheel { x: 20.0, y, dx: 0.0, dy: 50.0, mods: Modifiers::default(), scrolled: false, precise: false }
    } else {
        ToContent::TouchScroll { x: 20.0, y, dx: 0.0, dy: 50.0 }
    });
}

/// Console lines up to and including the first that starts with each prefix.
fn console_until(rx: &Received, prefixes: &[&str]) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    wait_for(rx, 1, Duration::from_secs(30), |m| {
        if let FromContent::Console(l) = m {
            lines.extend(l.iter().map(|(_, s)| s.clone()));
        }
        prefixes.iter().all(|p| lines.iter().any(|l| l.starts_with(p)))
    })
    .unwrap_or_else(|| panic!("missing {prefixes:?} in {lines:?}"));
    lines
}

fn queued_steps_run_one_frame(wheel: bool) {
    let (h, rx) = start();
    block(&h, 1000);
    for _ in 0..20 {
        step(&h, 50.0, wheel);
    }
    let lines = console_until(&rx, &["a-done:"]);
    let frames: u32 = lines.iter().find_map(|l| l.strip_prefix("a-done:")).unwrap().parse().unwrap();
    // The blocked evaluation's own frame and the one held back after it.
    assert!(frames <= 2, "{frames} animation frames ran between 20 queued scroll steps");
    assert_eq!(eval_number(&h, &rx, "a.scrollTop"), 1000.0);
}

#[test]
fn queued_touch_scrolls_run_one_animation_frame() {
    queued_steps_run_one_frame(false);
}

#[test]
fn queued_wheel_scrolls_run_one_animation_frame() {
    queued_steps_run_one_frame(true);
}

fn each_container_gets_one_event(wheel: bool) {
    let (h, rx) = start();
    block(&h, 250);
    for _ in 0..5 {
        step(&h, 50.0, wheel);
        step(&h, 250.0, wheel);
    }
    console_until(&rx, &["a-done:", "b-done"]);
    assert_eq!(eval_number(&h, &rx, "na"), 1.0, "scroll events of the first container");
    assert_eq!(eval_number(&h, &rx, "nb"), 1.0, "scroll events of the second container");
}

#[test]
fn queued_touch_scrolls_fire_one_event_per_container() {
    each_container_gets_one_event(false);
}

#[test]
fn queued_wheel_scrolls_fire_one_event_per_container() {
    each_container_gets_one_event(true);
}

/// The observer is told about the position the batch ends at, not about the
/// ones it passes through.
#[test]
fn queued_touch_scrolls_report_an_intersection_at_the_final_position() {
    let (h, rx) = start();
    block(&h, 850);
    for _ in 0..17 {
        step(&h, 50.0, false);
    }
    let lines = console_until(&rx, &["seen:"]);
    let seen = lines.iter().find(|l| l.starts_with("seen:")).unwrap();
    assert_eq!(seen, "seen:850");
}
