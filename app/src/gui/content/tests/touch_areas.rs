//! The areas of a frame where a finger's pan may need the page's answer or
//! `touch-action` forbids it (`Frame::touch_areas`).
use super::*;
use rabbithole_engine::gfx::Color;
use crate::gui::touch::{TOUCH_ACTION_PAN_X, TOUCH_ACTION_PAN_Y, TOUCH_ACTION_PINCH};
use rabbithole_engine::TouchAreas;

/// Nothing is ruled out that a frame tells of.
const ALL: u8 = TOUCH_ACTION_PAN_X | TOUCH_ACTION_PAN_Y | TOUCH_ACTION_PINCH;

/// A page with a box `#a` of 100x100 at the top left, and `script`.
fn page(body: &str, script: &str) -> String {
    format!(
        "<!doctype html><body style='margin:0'><style>div {{ width: 100px; height: 100px }}</style>{body}\
         <script>var a = document.getElementById('a'); function f() {{}} var no = {{passive: false}};\n{script}</script>"
    )
}

const BOX: &str = "<div id=a></div>";

/// Load `html` and wait for its thread.
fn open(html: &str) -> (ContentHandle, Received) {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, html);
    wait_for(&rx, 1, Duration::from_secs(20), is_frame).expect("first frame");
    (h, rx)
}

/// The areas of a frame painted after `script` ran: the frame is told apart
/// by a new background colour `tag`.
fn after(h: &ContentHandle, rx: &Received, tag: u8, script: &str) -> Arc<TouchAreas> {
    h.send(ToContent::Eval(format!("{script};\ndocument.documentElement.style.background = 'rgb({tag}, 0, 0)'")));
    let (_, m) = wait_for(rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::Frame(f) if f.background == Color::rgba(tag, 0, 0, 255)))
        .expect("a frame after the script");
    let FromContent::Frame(f) = m else { unreachable!() };
    f.touch_areas
}

fn areas(body: &str, script: &str) -> Arc<TouchAreas> {
    let (h, rx) = open(&page(body, script));
    after(&h, &rx, 1, "")
}

fn at(a: &TouchAreas, x: f32, y: f32) -> bool {
    a.listens_at((x, y), (0.0, 0.0))
}

/// The pans and the pinch zoom the frame says `touch-action` allows at a point.
fn pans(a: &TouchAreas, x: f32, y: f32) -> u8 {
    a.action_at((x, y), (0.0, 0.0))
}

/// The box `#a` asks, the rest of the page does not.
fn only_the_box(a: &TouchAreas) {
    assert!(!a.everywhere, "{a:?}");
    assert!(at(a, 50.0, 50.0), "{a:?}");
    assert!(!at(a, 50.0, 300.0) && !at(a, 300.0, 50.0), "{a:?}");
}

fn nowhere(a: &TouchAreas) {
    assert_eq!(*a, TouchAreas::nowhere());
}

#[test]
fn a_page_without_touch_listeners_has_no_area() {
    nowhere(&areas(BOX, ""));
}

#[test]
fn a_listener_on_an_element_makes_its_box_an_area() {
    only_the_box(&areas(BOX, "a.addEventListener('touchstart', f, no)"));
    only_the_box(&areas(BOX, "a.addEventListener('touchmove', f)"));
    only_the_box(&areas(BOX, "a.ontouchstart = f"));
}

fn adds(a: &TouchAreas, x: f32, y: f32) -> bool {
    a.may_add_at((x, y), (0.0, 0.0))
}

#[test]
fn passive_listeners_of_the_document_make_no_area() {
    nowhere(&areas(BOX, "a.addEventListener('touchend', f);\
        document.addEventListener('touchstart', f, {passive: true}); document.addEventListener('pointerdown', f);\
        document.body.addEventListener('touchstart', f); window.addEventListener('touchstart', f)"));
}

#[test]
fn an_element_that_hears_the_finger_go_down_may_add_a_listener() {
    for script in ["a.addEventListener('touchstart', f, {passive: true})", "a.addEventListener('pointerdown', f)", "a.onpointerdown = f"] {
        let a = areas(BOX, script);
        assert!(!a.everywhere && !at(&a, 50.0, 50.0), "{a:?}");
        assert!(adds(&a, 50.0, 50.0) && !adds(&a, 50.0, 300.0), "{script}: {a:?}");
    }
}

/// A passive listener on the document and blocking ones on some elements:
/// a finger elsewhere has nothing to wait for.
#[test]
fn outside_the_blocking_elements_of_a_page_nothing_is_asked() {
    let a = areas(BOX, "document.addEventListener('touchstart', f, {passive: true}); a.addEventListener('touchmove', f, no)");
    only_the_box(&a);
    assert!(!adds(&a, 50.0, 300.0) && !a.action_unknown, "{a:?}");
    assert_eq!(pans(&a, 50.0, 300.0), ALL);
}

#[test]
fn a_descendant_outside_its_ancestor_is_an_area() {
    let a = areas("<div id=a><div style='position:absolute; top:300px; left:0; width:50px; height:50px'></div></div>",
        "a.addEventListener('touchstart', f, no)");
    assert!(!a.everywhere && at(&a, 10.0, 310.0), "{a:?}");
    assert!(!at(&a, 200.0, 310.0) && !at(&a, 10.0, 200.0), "{a:?}");
}

#[test]
fn the_text_of_an_inline_element_is_an_area() {
    let a = areas("<div style='height:200px'></div><span id=a style='font-size:20px'>press here</span>", "a.addEventListener('touchstart', f, no)");
    assert!(!a.everywhere && at(&a, 10.0, 210.0), "{a:?}");
    assert!(!at(&a, 10.0, 100.0), "{a:?}");
}

#[test]
fn a_listener_on_a_shadow_root_covers_its_host() {
    let a = areas(BOX, "var r = a.attachShadow({mode: 'open'}); r.innerHTML = '<slot></slot><p>text</p>'; r.addEventListener('touchstart', f, no)");
    assert!(!a.everywhere && at(&a, 50.0, 50.0), "{a:?}");
}

#[test]
fn touch_action_makes_an_area_with_its_axes() {
    for (value, bits) in [("none", 0), ("pan-x", TOUCH_ACTION_PAN_X), ("pan-y", TOUCH_ACTION_PAN_Y),
        ("pan-x pan-y", TOUCH_ACTION_PAN_X | TOUCH_ACTION_PAN_Y), ("pinch-zoom", TOUCH_ACTION_PINCH)] {
        let a = areas(&format!("<div id=a style='touch-action:{value}'></div>"), "");
        assert!(!a.everywhere && !a.action_unknown, "{a:?}");
        assert_eq!((pans(&a, 50.0, 50.0), pans(&a, 50.0, 300.0)), (bits, ALL), "{value}");
        assert!(!at(&a, 50.0, 50.0), "no listener there: {a:?}");
    }
    // (`manipulation` only rules the double tap out, which waits for nobody.)
    for value in ["auto", "manipulation"] {
        nowhere(&areas(&format!("<div id=a style='touch-action:{value}'></div>"), "document.body.style.touchAction = a.style.touchAction"));
    }
}

#[test]
fn touch_action_is_kept_where_listeners_are_everywhere() {
    let a = areas("<div id=a style='touch-action:none'></div>", "window.addEventListener('touchmove', f, no)");
    assert!(a.everywhere && !a.action_unknown, "{a:?}");
    assert_eq!(pans(&a, 50.0, 50.0), 0);
    let a = areas(BOX, "document.body.style.touchAction = 'pan-y'");
    assert_eq!(pans(&a, 500.0, 500.0), TOUCH_ACTION_PAN_Y, "{a:?}");
    assert!(!a.everywhere && !a.action_unknown, "{a:?}");
}

#[test]
fn a_touch_action_that_cannot_be_placed_is_said_to_be_unknown() {
    let a = areas("<div style='transform:translateX(5px)'><div id=a style='touch-action:none'></div></div>", "");
    assert!(a.action_unknown && !a.everywhere, "{a:?}");
}

#[test]
fn a_fixed_element_is_an_area_of_the_viewport() {
    let a = areas("<div id=a style='position:fixed; top:0; left:0'></div><div style='height:3000px'></div>", "a.addEventListener('touchstart', f, no)");
    assert!(!a.everywhere, "{a:?}");
    assert!(a.listens_at((50.0, 50.0), (0.0, 1000.0)), "{a:?}");
    assert!(!a.listens_at((50.0, 300.0), (0.0, 0.0)), "{a:?}");
}

#[test]
fn a_listener_above_the_boxes_is_everywhere() {
    for script in [
        "document.addEventListener('touchmove', f, no)",
        "window.addEventListener('touchstart', f, no)",
        "document.documentElement.addEventListener('touchstart', f, no)",
        "document.body.addEventListener('touchstart', f, no)",
        "document.body.ontouchstart = f",
    ] {
        assert!(areas(BOX, script).everywhere, "{script}");
    }
}

#[test]
fn what_cannot_be_placed_is_everywhere() {
    let listen = "a.addEventListener('touchstart', f, no)";
    for body in [
        "<div style='transform:translateX(5px)'><div id=a></div></div>",
        "<div style='position:sticky; top:0'><div id=a></div></div>",
        "<div id=a><div style='transform:rotate(3deg)'></div></div>",
        "<div id=a><div style='position:sticky; top:0'></div></div>",
        "<svg width=100 height=100><rect id=a width=50 height=50></rect></svg>",
    ] {
        assert!(areas(body, listen).everywhere, "{body}");
    }
    // A transform that has nothing to do with the listener changes nothing.
    only_the_box(&areas("<div id=a></div><div style='transform:translateX(5px)'></div>", listen));
}

#[test]
fn too_many_areas_are_everywhere() {
    let boxes: String = (0..80).map(|i| format!("<b style='position:absolute; left:{}px; top:{}px; width:5px; height:5px'></b>", i % 10 * 20, i / 10 * 20)).collect();
    let script = "for (const b of document.querySelectorAll('b')) b.addEventListener('touchstart', f, no)";
    assert!(areas(&boxes, script).everywhere);
}

#[test]
fn what_a_scroll_container_holds_is_placed_at_its_box() {
    let a = areas("<div style='overflow:auto'><div style='height:500px'></div><div id=a></div></div>",
        "a.addEventListener('touchstart', f, no); a.parentNode.scrollTop = 500");
    only_the_box(&a);
}

/// A list whose first row has a handle to drag it by: a finger on any other row scrolls the
/// list, also when the page does not answer in time.
#[test]
fn a_handle_in_a_list_does_not_forbid_the_pan_of_its_other_rows() {
    let rows = "<div style='width:300px; height:60px'><i id=a style='display:block; width:30px; height:30px; touch-action:none'></i></div>".to_string()
        + &"<div style='width:300px; height:60px'>row</div>".repeat(8);
    let list = |style: &str| areas(&format!("<div style='width:300px; height:180px; overflow:auto; {style}'>{rows}</div>"), "");
    let a = list("");
    assert!(!a.action_unknown && !a.everywhere, "{a:?}");
    assert_eq!(pans(&a, 150.0, 90.0), ALL, "{a:?}");
    assert!(a.unknown_at((150.0, 90.0), (0.0, 0.0)) && a.unknown_at((10.0, 10.0), (0.0, 0.0)), "the page is asked: {a:?}");
    assert!(!a.unknown_at((150.0, 300.0), (0.0, 0.0)), "{a:?}");
    // What the list itself forbids is forbidden on every row.
    let a = list("touch-action:pan-y");
    assert_eq!((pans(&a, 150.0, 90.0), pans(&a, 150.0, 300.0)), (TOUCH_ACTION_PAN_Y, ALL), "{a:?}");
    assert!(a.unknown_at((150.0, 90.0), (0.0, 0.0)), "{a:?}");
}

/// A page as a shop builds its carousels: the box that hears the finger
/// clips a strip moved by a transform.
#[test]
fn what_moves_inside_a_box_that_clips_it_is_placed_at_that_box() {
    let strip = "<div style='position:absolute; width:900px; transform:translateX(-120px)'><div style='position:absolute; left:300px'></div></div>";
    let listen = "a.addEventListener('touchstart', f, no)";
    let a = areas(&format!("<div id=a style='position:relative; overflow:hidden; touch-action:pan-y'>{strip}</div>"), listen);
    only_the_box(&a);
    assert!(!a.action_unknown && !a.unknown_at((50.0, 50.0), (0.0, 0.0)), "{a:?}");
    assert_eq!((pans(&a, 50.0, 50.0), pans(&a, 50.0, 300.0)), (TOUCH_ACTION_PAN_Y, ALL), "{a:?}");
    // The listener and the `touch-action` are of something that moves.
    let a = areas("<div style='overflow:hidden'><div id=a style='transform:translateX(5px); touch-action:none'></div></div>", listen);
    only_the_box(&a);
    assert!(!a.action_unknown && a.unknown_at((50.0, 50.0), (0.0, 0.0)) && !a.unknown_at((50.0, 300.0), (0.0, 0.0)), "{a:?}");
    let a = areas("<div style='overflow:hidden'><div id=a style='transform:translateX(5px)'></div></div>", "a.addEventListener('pointerdown', f)");
    assert!(adds(&a, 50.0, 50.0) && !adds(&a, 50.0, 300.0), "{a:?}");
}

#[test]
fn what_leaves_the_box_that_clips_it_or_moves_with_it_is_everywhere() {
    let listen = "a.addEventListener('touchstart', f, no)";
    for body in [
        // Not the containing block of the strip.
        "<div style='overflow:hidden'><div id=a style='position:absolute; transform:translateX(5px)'></div></div>",
        // The box that clips moves itself, or with something above it.
        "<div style='overflow:hidden; transform:translateX(5px)'><div id=a></div></div>",
        "<div style='position:sticky; top:0'><div style='overflow:hidden'><div id=a></div></div></div>",
    ] {
        assert!(areas(body, listen).everywhere, "{body}");
    }
}

/// The areas of a page with a child document, once `pred` holds.
fn with_child(style: &str, child: &str, pred: fn(&TouchAreas) -> bool) -> Arc<TouchAreas> {
    let (h, rx) = open(&page(&format!("<iframe style='border:0; display:block; width:100px; height:100px; {style}' srcdoc=\"{child}\"></iframe>"), ""));
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut tag = 1;
    loop {
        let a = after(&h, &rx, tag, "");
        if pred(&a) { return a; }
        assert!(Instant::now() < deadline, "the frame's document is not seen: {a:?}");
        tag = tag % 200 + 1;
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn what_a_child_document_hears_is_placed_at_its_frame() {
    let child = "<p id=b>x</p><script>document.getElementById('b').addEventListener('touchstart', function(){}, {passive: false})</script>";
    only_the_box(&with_child("", child, |a| !a.areas.is_empty()));
    assert!(with_child("transform:translateX(5px)", child, |a| a.everywhere).everywhere);
    let child = "<p id=b>x</p><script>document.getElementById('b').addEventListener('pointerdown', function(){})</script>";
    let a = with_child("", child, |a| !a.starts.is_empty());
    assert!(!a.everywhere && !a.start_everywhere && adds(&a, 50.0, 50.0) && !adds(&a, 50.0, 300.0), "{a:?}");
    let a = with_child("", "<p style='touch-action:none'>x</p>", |a| !a.areas.is_empty());
    assert!(!a.everywhere && !a.action_unknown, "{a:?}");
    assert!(a.unknown_at((50.0, 50.0), (0.0, 0.0)) && !a.unknown_at((50.0, 300.0), (0.0, 0.0)), "{a:?}");
}

#[test]
fn a_listener_added_and_removed_later_changes_the_areas() {
    // No pixel changes: the frame has to go out for the areas alone.
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, &page(BOX, "setTimeout(function () { a.addEventListener('touchstart', f, no);\
        setTimeout(function () { a.removeEventListener('touchstart', f) }, 1500) }, 500)"));
    let want = |pred: fn(&TouchAreas) -> bool| {
        let (_, m) = wait_for(&rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::Frame(f) if pred(&f.touch_areas))).expect("a frame with the new areas");
        let FromContent::Frame(f) = m else { unreachable!() };
        f.touch_areas
    };
    only_the_box(&want(|a| !a.areas.is_empty()));
    nowhere(&want(|a| a.areas.is_empty()));
}

#[test]
fn an_area_follows_an_element_moved_by_a_style_change() {
    let (h, rx) = open(&page(BOX, "a.addEventListener('touchstart', f, no)"));
    only_the_box(&after(&h, &rx, 1, ""));
    let a = after(&h, &rx, 2, "a.style.marginTop = '300px'");
    assert!(!a.everywhere && at(&a, 50.0, 350.0) && !at(&a, 50.0, 50.0), "{a:?}");
}

#[test]
fn a_slider_is_an_area_that_keeps_the_pan_along_its_track() {
    let style = "display:block;margin:0;width:100px;height:20px";
    for (more, bits) in [("", TOUCH_ACTION_PAN_Y | TOUCH_ACTION_PINCH), (";width:20px;height:100px;writing-mode:vertical-lr", TOUCH_ACTION_PAN_X | TOUCH_ACTION_PINCH)] {
        let a = areas(&format!("<input id=a type=range style='{style}{more}'>"), "");
        assert!(!a.everywhere && !a.action_unknown, "{a:?}");
        assert_eq!((pans(&a, 10.0, 10.0), pans(&a, 10.0, 300.0)), (bits, ALL), "{more}");
    }
    let (h, rx) = open(&page(&format!("<input id=a type=range style='{style}'>"), ""));
    assert_eq!(pans(&after(&h, &rx, 1, ""), 10.0, 10.0), TOUCH_ACTION_PAN_Y | TOUCH_ACTION_PINCH);
    assert_eq!(pans(&after(&h, &rx, 2, "a.disabled = true"), 10.0, 10.0), ALL);
    assert_eq!(pans(&after(&h, &rx, 3, "a.disabled = false; a.type = 'text'"), 10.0, 10.0), ALL);
}
