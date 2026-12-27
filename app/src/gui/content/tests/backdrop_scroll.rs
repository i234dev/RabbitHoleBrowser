//! A header that blurs what is under it (`backdrop-filter` on a fixed box) is a layer painted again
//! when its items or the pixels under it change (at every scroll position), but the page's own
//! pixels are not: the base canvas keeps its rows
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
    // (Flattened, a box that filters what is below it is good at one scroll only: the frames as sent.)
    let (sink, rx) = sink_raw();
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
    // (Painted the same way: a compositor's own blur is not the paint's to the last level.)
    let (h2, rx2) = spawn_with(tab + 1000, &html);
    h2.send(ToContent::Scroll { x: 0.0, y: 300.0 });
    settle(&h2, &rx2, tab + 1000);
    h2.send(ToContent::Eval("go(11)".into()));
    let want = settle(&h2, &rx2, tab + 1000).expect("fresh frame");
    let bad = mismatches(&present(&frame, (0.0, 300.0), DEV1), &present(&want, (0.0, 300.0), DEV1));
    rabbithole_engine::tiles::set_test_override(None);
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

/// A blurred bar over a page whose script puts it in one of many states: `set(n)`.
fn page_with_states(script: &str) -> String {
    page("<b>menu</b> <span id=in>0</span> <canvas id=own width=40 height=20></canvas><span style='filter:opacity(.7)'><canvas id=nested width=40 height=20></canvas></span>", &format!(
        "{script}\nvar B=document.body,far=B.appendChild(document.createElement('div')),box=B.appendChild(document.createElement('div'));\
         far.style.cssText='position:absolute;top:300px;left:20px';\
         box.style.cssText='position:absolute;width:30px;height:30px;background:#c33';\
         var cv=B.appendChild(document.createElement('canvas'));cv.width=80;cv.height=40;cv.style.cssText='position:absolute;top:5px;left:300px';\
         function fixed(z,c){{var e=B.appendChild(document.createElement('div'));e.style.cssText='display:none;position:fixed;top:30px;left:20px;width:90px;height:50px;z-index:'+z+';'+c;return e}}\
         var low=fixed(2,'background:#36c'),high=fixed(4,'background:rgba(200,0,90,.5)'),two=fixed(5,'backdrop-filter:blur(6px) invert(1);border-radius:9px');"))
}

/// A page that repaints beside a blurred bar does not blur the bar again: neither its items nor the
/// pixels under it changed.
#[test]
fn a_blurred_bar_is_not_blurred_again_when_nothing_under_it_changed() {
    let _g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    for tiles in [true, false] {
        rabbithole_engine::tiles::set_test_override(Some(tiles));
        let tab = if tiles { 32_011 } else { 32_013 };
        let html = page_with_states("function go(k){var t=setInterval(function(){far.textContent='tick '+(++k);if(k>=12)clearInterval(t)},80)}");
        let (h, rx) = spawn_with(tab, &html);
        let before = stats(tab);
        h.send(ToContent::Eval("go(0)".into()));
        let frame = settle(&h, &rx, tab).expect("frames while the page changes");
        let after = stats(tab);
        assert!(after.partial + after.full >= before.partial + before.full + 6, "the page changed several times");
        assert_eq!(after.backdrop_rasters, before.backdrop_rasters, "tiles {tiles}: the bar was blurred again");
        let (h2, rx2) = spawn_with(tab + 1000, &html);
        h2.send(ToContent::Eval("go(11)".into()));
        let want = settle(&h2, &rx2, tab + 1000).expect("fresh frame");
        let bad = mismatches(&present(&frame, (0.0, 0.0), DEV1), &present(&want, (0.0, 0.0), DEV1));
        assert_eq!(bad, 0, "tiles {tiles}: {bad} pixels differ from a fresh paint");
    }
    rabbithole_engine::tiles::set_test_override(None);
}

/// Every change that a blurred bar shows reaches it: boxes under it and across its edge, its own
/// items, the page's background, and back to a state it had before.
#[test]
fn a_blurred_bar_shows_every_change_under_it() {
    let _g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let states = [
        "box.style.top='10px'", "box.style.left='200px'", "box.style.top='59px'", "box.style.top='60px'", "box.style.top='62px'", "box.style.top='61px'",
        "box.style.top='10px';box.style.left='0px'", "document.getElementById('in').textContent='7'", "document.body.style.background='#123'",
        "bar.style.backdropFilter='blur(9px)'", "bar.style.height='90px'", "bar.style.backdropFilter='none'", "bar.style.backdropFilter='blur(9px)'", "far.textContent='x'",
        // A canvas under the bar drawn again, a fixed box between the page and the bar and one above it,
        // and a second blurred bar over the first.
        "cv.getContext('2d').fillStyle='#0a0';cv.getContext('2d').fillRect(0,0,80,40)", "cv.getContext('2d').clearRect(20,10,30,20)",
        // Canvases of the bar itself, one of them in a filtered group.
        "own.getContext('2d').fillRect(5,5,20,10)", "nested.getContext('2d').fillRect(5,5,20,10)", "nested.getContext('2d').clearRect(9,7,6,4)", "own.getContext('2d').clearRect(9,7,6,4)",
        "low.style.display='block'", "low.style.left='140px'", "high.style.display='block'", "high.style.top='20px'",
        "two.style.display='block'", "two.style.left='90px'", "box.style.left='120px'", "bar.style.background='rgba(0,80,0,.3)'",
        "bar.style.opacity='.6'", "box.style.left='60px'", "bar.style.transform='translate(13px,7px)'", "box.style.left='90px'",
        "bar.style.transform='scale(.8)'", "box.style.left='70px'", "bar.style.transform='rotate(3deg)'", "box.style.left='75px'", "bar.style.opacity='1';bar.style.transform='none'",
        "scrollTo(0,37)", "scrollTo(0,1490)", "scrollTo(0,1491)", "scrollTo(0,0)",
    ];
    let mut wrong = Vec::new();
    for tiles in [true, false] {
        rabbithole_engine::tiles::set_test_override(Some(tiles));
        let tab = if tiles { 32_021 } else { 32_023 };
        let html = page_with_states("");
        let (h, rx) = spawn_with(tab, &html);
        let mut shown = Vec::new();
        for n in 0..states.len() {
            h.send(ToContent::Eval(states[n].into()));
            if let Some(f) = settle(&h, &rx, tab) { shown = present(&f, f.scroll, DEV1); }
            let (h2, rx2) = spawn_with(tab + 1000 + n as u64 * 2, &html);
            h2.send(ToContent::Eval(states[..=n].join(";")));
            let want = settle(&h2, &rx2, tab + 1000 + n as u64 * 2).expect("fresh frame");
            let bad = mismatches(&shown, &present(&want, want.scroll, DEV1));
            if bad != 0 { wrong.push(format!("tiles {tiles}, after {}: {bad} pixels", states[n])); }
        }
    }
    rabbithole_engine::tiles::set_test_override(None);
    assert!(wrong.is_empty(), "differ from a fresh paint:\n{}", wrong.join("\n"));
}

/// A moving picture under a blurred bar keeps moving in it, and so does one of the bar's own items, also
/// inside a filtered or a 3D group: the frames show each of its two pictures, the same way every time.
#[test]
fn a_blurred_bar_follows_a_moving_picture_under_it() {
    let _g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let img = |style: &str| format!("<img src='{}' style='{style}'>", super::anim_rects::GIF);
    let places = [
        ("under the bar", String::new(), img("position:absolute;top:10px;left:50px")),
        ("in the bar", img(""), String::new()),
        ("in a filtered group of the bar", format!("<div style='filter:opacity(.7)'>{}</div>", img("")), String::new()),
        ("in a 3D group of the bar", format!("<div style='width:60px;perspective:300px'><div style='transform:rotateY(30deg)'>{}</div></div>", img("")), String::new()),
    ];
    for (n, (place, bar, under), tiles) in places.iter().enumerate().flat_map(|(n, p)| [(n, p, true), (n, p, false)]) {
        rabbithole_engine::tiles::set_test_override(Some(tiles));
        let tab = 32_031 + n as u64 * 4 + if tiles { 0 } else { 2 };
        let html = page(bar, "").replace("<script>", &format!("{under}<script>"));
        let (sink, rx) = sink();
        let h = spawn(tab, &sink);
        load(&h, &html);
        wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
        // Between two steps of the picture, once it is loaded and every tile in view is in: what comes after is
        // finished. (The tiles of the margins wait for a pause that this page need not have.)
        frames_until_only(&h, &rx, tab, false, "margin tiles not started");
        let mut seen: Vec<(Vec<u32>, usize)> = Vec::new();
        // For a while, and on a slow machine until each picture has come round again.
        let (least, end) = (Instant::now() + Duration::from_millis(1500), Instant::now() + Duration::from_secs(30));
        while let Some((_, FromContent::Frame(f))) = wait_for(&rx, tab, end.saturating_duration_since(Instant::now()), is_frame) {
            let px = present(&f, (0.0, 0.0), DEV1);
            match seen.iter_mut().find(|s| s.0 == px) {
                Some(s) => s.1 += 1,
                None => seen.push((px, 1)),
            }
            if Instant::now() >= least && seen.len() > 1 && seen.iter().all(|s| s.1 >= 2) { break; }
        }
        drop(h);
        let times: Vec<usize> = seen.iter().map(|s| s.1).collect();
        assert!(times.len() == 2 && times.iter().all(|n| *n >= 2), "{place}, tiles {tiles}: pictures shown and how often: {times:?}");
    }
    rabbithole_engine::tiles::set_test_override(None);
}
