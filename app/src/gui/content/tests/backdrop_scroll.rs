//! A header that blurs what is under it (`backdrop-filter` on a fixed box) is a layer painted again
//! at every scroll position, but the page's own pixels are not: the base canvas keeps its rows
//! (also when its height follows the speed of the scroll or the header's items change) and only
//! what the scroll or the change exposes is painted. The settled frame is the same as a fresh paint.
use super::tiled_base::{present, stats, DEV1, SWITCH};
use super::*;

/// A tall page with a blurred box in its flow (so its base cannot be cut into tiles: it is one
/// canvas) and a blurred bar fixed at the top. `bar`: the bar's items, `script`: run at load.
fn page(bar: &str, script: &str) -> String {
    format!(
        "<!doctype html><html><body style='margin:0;font:16px sans-serif'>\
         <div style='height:30000px;background:repeating-linear-gradient(#eef,#eef 40px,#fed 40px,#fed 80px)'>tall</div>\
         <div style='position:absolute;top:1500px;left:0;width:100%;height:120px;backdrop-filter:blur(3px);background:rgba(255,255,255,.2)'>card</div>\
         <div id=bar style='position:fixed;top:0;left:0;right:0;height:60px;backdrop-filter:blur(4px);background:rgba(255,255,255,.35);z-index:3'>{bar}</div>\
         <script>{script}</script></body></html>"
    )
}

fn spawn_with(tab: u64, html: &str) -> (ContentHandle, Received) {
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, html);
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    settle(&h, &rx, tab);
    (h, rx)
}

/// The frame a fresh page shows at `y`.
fn fresh(tab: u64, html: &str, y: f32) -> Vec<u32> {
    let (h, rx) = spawn_with(tab, html);
    h.send(ToContent::Scroll { x: 0.0, y });
    let f = settle(&h, &rx, tab).expect("frame at the scroll");
    assert_eq!(f.scroll.1, y);
    present(&f, (0.0, y), DEV1)
}

#[test]
fn a_scroll_that_speeds_up_keeps_the_base_of_a_page_with_a_blurred_header() {
    let _g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    rabbithole_engine::tiles::set_test_override(Some(true));
    let tab = 32_001;
    let html = page("<b>menu</b> bar", "");
    let (h, rx) = spawn_with(tab, &html);
    let mut y = 2000.0f32;
    h.send(ToContent::Scroll { x: 0.0, y });
    settle(&h, &rx, tab);
    let before = stats(tab);
    // Slow, then faster and faster: the painted margin ahead (the canvas' height) grows with the speed.
    let mut last = None;
    for step in [3.0f32, 3.0, 6.0, 6.0, 12.0, 12.0, 24.0, 24.0, 48.0, 48.0, 48.0, 24.0, 12.0, 6.0, 3.0, 3.0] {
        for _ in 0..6 {
            y += step;
            h.send(ToContent::Scroll { x: 0.0, y });
            std::thread::sleep(Duration::from_millis(8));
            while let Some((_, FromContent::Frame(f))) = wait_for(&rx, tab, Duration::from_millis(1), is_frame) { last = Some(f); }
        }
    }
    let frame = settle(&h, &rx, tab).or(last).expect("frames");
    let after = stats(tab);
    eprintln!("blurred header, speeding scroll: full {} partial {} tiled {}", after.full - before.full, after.partial - before.partial, after.tiled_paints - before.tiled_paints);
    assert!(after.tiled_paints > before.tiled_paints, "the base of a page with a blurred header comes as tiles");
    assert!(after.partial > before.partial, "scrolling painted partially");
    assert!(after.full - before.full <= 2, "{} full paints of the base while only the speed of the scroll changed", after.full - before.full);
    rabbithole_engine::tiles::set_test_override(None);
    assert_eq!(frame.scroll.1, y);
    let want = fresh(tab + 1000, &html, y);
    let bad = mismatches(&present(&frame, (0.0, y), DEV1), &want);
    assert_eq!(bad, 0, "{bad} pixels differ from a fresh paint at {y}");
}

#[test]
fn a_bar_that_gains_and_loses_items_does_not_repaint_the_page_under_it() {
    let _g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    rabbithole_engine::tiles::set_test_override(Some(true));
    let tab = 32_003;
    // `go(k)`: the bar's contents change 12 - k times (1 to 6 children, one tick every 80 ms), ending with one child.
    let script = "function go(k){var b=document.getElementById('bar'),t=setInterval(function(){k++;\
        var s='';for(var i=0;i<1+k%6;i++)s+='<i style=\"margin:0 8px\">item '+i+'</i>';b.innerHTML=s;if(k>=12)clearInterval(t)},80)}";
    let html = page("<i>item 0</i>", script);
    let (h, rx) = spawn_with(tab, &html);
    h.send(ToContent::Scroll { x: 0.0, y: 300.0 });
    settle(&h, &rx, tab);
    let before = stats(tab);
    h.send(ToContent::Eval("go(0)".into()));
    let frame = settle(&h, &rx, tab).expect("frames while the bar changes");
    let after = stats(tab);
    eprintln!("changing bar: full {} partial {}", after.full - before.full, after.partial - before.partial);
    assert!(after.partial + after.full >= before.partial + before.full + 6, "the bar changed several times");
    assert!(after.full - before.full <= 1, "{} full paints while only the bar changed", after.full - before.full);
    rabbithole_engine::tiles::set_test_override(None);
    // A fresh page ends in the same state: the last change only.
    let (h2, rx2) = spawn_with(tab + 1000, &html);
    h2.send(ToContent::Scroll { x: 0.0, y: 300.0 });
    settle(&h2, &rx2, tab + 1000);
    h2.send(ToContent::Eval("go(11)".into()));
    let want = settle(&h2, &rx2, tab + 1000).expect("fresh frame");
    let bad = mismatches(&present(&frame, (0.0, 300.0), DEV1), &present(&want, (0.0, 300.0), DEV1));
    assert_eq!(bad, 0, "{bad} pixels differ from a fresh paint");
}

fn page_and_bar_change_together(tiles: bool, tab: u64) {
    let _g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    rabbithole_engine::tiles::set_test_override(Some(tiles));
        // Every tick both the bar and a box in the page change their number of items, so the split between
    // the page and the bar moves and the bar's size changes at once.
    let script = "function go(k){var b=document.getElementById('bar'),d=document.getElementById('dots'),t=setInterval(function(){k++;\
        var s='',e='';for(var i=0;i<1+k%6;i++)s+='<i style=\"margin:0 8px\">item '+i+'</i>';\
        for(var i=0;i<2+(k*5)%7;i++)e+='<u style=\"display:inline-block;width:20px;height:20px;margin:4px;background:#c33\"></u>';\
        b.innerHTML=s;d.innerHTML=e;if(k>=12)clearInterval(t)},80)}";
    let html = page("<i>item 0</i>", script).replace("<script>", "<div id=dots style='position:absolute;top:400px;left:20px;width:400px'></div><script>");
    let (h, rx) = spawn_with(tab, &html);
    h.send(ToContent::Scroll { x: 0.0, y: 300.0 });
    settle(&h, &rx, tab);
    let before = stats(tab);
    h.send(ToContent::Eval("go(0)".into()));
    let frame = settle(&h, &rx, tab).expect("frames while both change");
    let after = stats(tab);
    eprintln!("page and bar changing: full {} partial {}", after.full - before.full, after.partial - before.partial);
    assert!(after.partial + after.full >= before.partial + before.full + 6, "the page changed several times");
    assert!(after.full - before.full <= 1, "{} full paints while only a box and the bar changed", after.full - before.full);
    rabbithole_engine::tiles::set_test_override(None);
    let (h2, rx2) = spawn_with(tab + 1000, &html);
    h2.send(ToContent::Scroll { x: 0.0, y: 300.0 });
    settle(&h2, &rx2, tab + 1000);
    h2.send(ToContent::Eval("go(11)".into()));
    let want = settle(&h2, &rx2, tab + 1000).expect("fresh frame");
    let bad = mismatches(&present(&frame, (0.0, 300.0), DEV1), &present(&want, (0.0, 300.0), DEV1));
    assert_eq!(bad, 0, "{bad} pixels differ from a fresh paint");
}

#[test]
fn a_page_and_a_bar_that_change_items_together_do_not_repaint_the_page() {
    page_and_bar_change_together(false, 32_005);
}

#[test]
fn a_page_and_a_bar_that_change_items_together_do_not_reraster_the_tiles() {
    page_and_bar_change_together(true, 32_007);
}
