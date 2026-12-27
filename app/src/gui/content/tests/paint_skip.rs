//! A page that changes nothing visible (a script updating an element far
//! outside the page, or a timer that touches nothing on screen) neither
//! rasters its fixed layers again nor sends the UI the same frame again; a
//! visible change still does, and every frame equals a fresh paint.
use super::*;
use rabbithole_engine::gfx::Canvas;

const VIEW: (u32, u32) = (800, 600);

fn page(script: &str) -> String {
    format!(
        "<!doctype html><html><body style='margin:0;font:16px sans-serif'>\
         <div style='position:fixed;top:0;left:0;right:0;height:40px;background:#336;color:#fff' id=bar>fixed bar</div>\
         <div style='height:3000px;background:linear-gradient(#eee,#9ad)'><p style='margin:60px 8px'>content</p></div>\
         <div id=far style='position:fixed;left:0;top:5000px'>0</div>\
         <script>var n=0;{script}</script></body></html>"
    )
}

fn stats(tab: u64) -> super::super::worker::PaintStats {
    super::super::worker::TEST_PAINT_STATS.lock().unwrap().iter().find(|e| e.0 == tab).map(|e| e.1).unwrap_or_default()
}

fn frames_for(rx: &Received, tab: u64, span: Duration) -> Vec<Frame> {
    let mut out = Vec::new();
    let end = Instant::now() + span;
    while let Some((_, FromContent::Frame(f))) = wait_for(rx, tab, end.saturating_duration_since(Instant::now()), is_frame) {
        out.push(f);
    }
    out
}

fn shown(f: &Frame) -> Vec<u32> {
    let mut dst = Canvas::new(VIEW.0, VIEW.1);
    let area = rabbithole_engine::gfx::Rect::new(0.0, 0.0, VIEW.0 as f32, VIEW.1 as f32);
    f.present(&mut dst, area, (0.0, 0.0), 1.0);
    dst.data
}

/// The frame a new tab paints for `html`, once it has nothing left to do.
fn fresh(tab: u64, html: &str) -> Frame {
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, html);
    let Some((_, FromContent::Frame(first))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) else { panic!("reference frame") };
    settle(&h, &rx, tab).unwrap_or(first)
}

#[test]
fn changes_outside_the_page_repaint_nothing_and_send_nothing() {
    let tab = 810;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &page("setInterval(function(){document.getElementById('far').textContent=String(++n)},40)"));
    let Some((_, FromContent::Frame(first))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) else { panic!("first frame") };
    let settled = frames_for(&rx, tab, Duration::from_millis(1200));
    let before = stats(tab);
    let during = frames_for(&rx, tab, Duration::from_millis(1500));
    let after = stats(tab);
    assert_eq!(after.layer_rasters, before.layer_rasters, "fixed layers were rastered again: {before:?} -> {after:?}");
    assert!(during.len() <= 2, "{} identical frames sent in 1.5 s ({before:?} -> {after:?})", during.len());
    // (The page did change with every timer tick, and was asked to paint.)
    assert!(after.full + after.partial + after.unchanged >= before.full + before.partial + before.unchanged + 5, "the page was not repainted: {before:?} -> {after:?}");
    let last = during.last().or(settled.last()).unwrap_or(&first);
    let want = fresh(tab + 1000, &page(""));
    let bad = mismatches(&shown(last), &shown(&want));
    assert_eq!(bad, 0, "{bad} pixels differ from a fresh paint");
}

#[test]
fn visible_changes_still_repaint_and_send() {
    let tab = 811;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &page("setInterval(function(){document.getElementById('bar').style.background=(++n%2)?'#a33':'#336'},60)"));
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    let before = stats(tab);
    let during = frames_for(&rx, tab, Duration::from_millis(1500));
    let after = stats(tab);
    assert!(during.len() >= 8, "only {} frames in 1.5 s for a bar that changes colour every 60 ms", during.len());
    assert!(after.layer_rasters > before.layer_rasters, "the changed bar was not rastered: {before:?} -> {after:?}");
    // Stop the timer, let the page settle, and compare with a fresh paint of the same state.
    h.send(ToContent::Eval("1".into()));
    let last = frames_for(&rx, tab, Duration::from_millis(600)).pop().expect("a frame");
    let (a, b) = (shown(&last), shown(&fresh(tab + 1000, &page("document.getElementById('bar').style.background='#a33'"))));
    let c = shown(&fresh(tab + 2000, &page("document.getElementById('bar').style.background='#336'")));
    assert!(mismatches(&a, &b) == 0 || mismatches(&a, &c) == 0, "the last frame matches neither colour of a fresh paint");
}

#[test]
fn a_scroll_still_sends_its_frame() {
    let tab = 812;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &page(""));
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    frames_for(&rx, tab, Duration::from_millis(600));
    h.send(ToContent::Scroll { x: 0.0, y: 2000.0 });
    let f = wait_for(&rx, tab, Duration::from_secs(5), |m| matches!(m, FromContent::Frame(f) if f.scroll == (0.0, 2000.0)));
    assert!(f.is_some(), "no frame for the new scroll position");
}

/// A page wrapped in one fixed group (so the whole display list is a single
/// fixed layer) whose list changes far below the painted canvas: the layer is
/// not rastered again and the pixels equal a fresh paint.
fn wrapped(script: &str) -> String {
    format!(
        "<!doctype html><html><body style='margin:0;font:16px sans-serif'>\
         <div style='position:fixed;left:0;top:0;width:100%;height:100%;background:#fff;overflow:hidden'>\
         <p style='margin:20px'>header</p><div style='height:2400px;background:#def'></div><div id=far style='margin:10px'>0</div></div>\
         <script>var n=0;{script}</script></body></html>"
    )
}

#[test]
fn a_fixed_wrapped_page_keeps_its_layer_when_the_list_changes_off_canvas() {
    let tab = 813;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &wrapped("setInterval(function(){document.getElementById('far').textContent=String(++n)},40)"));
    let Some((_, FromContent::Frame(first))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) else { panic!("first frame") };
    frames_for(&rx, tab, Duration::from_millis(1200));
    let before = stats(tab);
    let during = frames_for(&rx, tab, Duration::from_millis(1500));
    let after = stats(tab);
    assert!(after.full + after.partial + after.unchanged >= before.full + before.partial + before.unchanged + 5, "the page was not repainted: {before:?} -> {after:?}");
    assert_eq!(after.layer_rasters, before.layer_rasters, "the fixed layer was rastered again: {before:?} -> {after:?}");
    let last = during.last().unwrap_or(&first);
    let want = fresh(tab + 1000, &wrapped(""));
    let bad = mismatches(&shown(last), &shown(&want));
    assert_eq!(bad, 0, "{bad} pixels differ from a fresh paint");
}

const GIF: &str = "data:image/gif;base64,R0lGODlhPAAoAIAAANweHh4e3CH/C05FVFNDQVBFMi4wAwEAAAAh+QQABAAAACwAAAAAPAAoAAACMoSPqcvtD6OctNqLs968+w+G4kiW5omm6sq27gvH8kzX9o3n+s73/g8MCofEovGI1BUAACH5BAAEAAAALAAAAAA8ACgAAAIyjI+py+0Po5y02ouz3rz7D4biSJbmiabqyrbuC8fyTNf2jef6zvf+DwwKh8Si8YjUFQAAOw==";

fn px(f: &Frame, x: u32, y: u32) -> u32 { shown(f)[(y * VIEW.0 + x) as usize] }

/// Distinct colours of the pixel (x, y) over the frames of a page.
fn colours(frames: &[Frame], x: u32, y: u32) -> std::collections::BTreeSet<u32> {
    frames.iter().map(|f| px(f, x, y)).collect()
}

#[test]
fn a_focus_ring_from_a_timer_is_sent_and_removed() {
    let tab = 814;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    let page = |script: &str| page(script).replace("<p style='margin:60px 8px'>content</p>", "<p style='margin:60px 8px'>content</p><input id=i style='margin:20px 8px;width:200px'>");
    load(&h, &page("setTimeout(function(){document.getElementById('i').focus()},800);setTimeout(function(){document.getElementById('i').blur()},1800)"));
    let Some((_, FromContent::Frame(first))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) else { panic!("first frame") };
    let base = first.layers.len();
    let mut frames = vec![first];
    frames.extend(frames_for(&rx, tab, Duration::from_millis(3000)));
    assert!(frames.iter().any(|f| f.layers.len() > base), "no frame carried the focus ring ({} frames, base {base} layers)", frames.len());
    let last = frames.last().unwrap();
    assert_eq!(last.layers.len(), base, "the ring is still there after blur()");
    let want = fresh(tab + 1000, &page(""));
    let bad = mismatches(&shown(last), &shown(&want));
    assert_eq!(bad, 0, "{bad} pixels differ from a fresh paint after blur()");
}

#[test]
fn an_animated_picture_in_the_body_keeps_changing() {
    let tab = 815;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &page("").replace("<p style='margin:60px 8px'>content</p>", &format!("<img id=g width=60 height=40 style='position:absolute;left:0;top:100px' src='{GIF}'>")));
    let mut frames = Vec::new();
    if let Some((_, FromContent::Frame(f))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) { frames.push(f); }
    frames.extend(frames_for(&rx, tab, Duration::from_millis(2500)));
    let seen = colours(&frames, 20, 120);
    assert!(seen.len() >= 2, "the picture never changed over {} frames: {seen:x?}", frames.len());
}

#[test]
fn an_animated_picture_in_a_fixed_bar_keeps_changing() {
    let tab = 816;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &page("").replace("fixed bar</div>", &format!("<img width=60 height=40 style='position:absolute;left:0;top:0' src='{GIF}'></div>")).replace("height:40px;background:#336", "height:60px;background:#336"));
    let mut frames = Vec::new();
    if let Some((_, FromContent::Frame(f))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) { frames.push(f); }
    frames.extend(frames_for(&rx, tab, Duration::from_millis(2500)));
    let seen = colours(&frames, 20, 20);
    assert!(seen.len() >= 2, "the picture never changed over {} frames: {seen:x?}", frames.len());
}

#[test]
fn a_fixed_bar_that_changes_while_scrolled_is_sent() {
    let tab = 817;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    let change = "document.getElementById('bar').textContent='changed bar text';document.getElementById('bar').style.background='#a33'";
    // (The change starts when the test says so, once the page has scrolled.)
    load(&h, &page(&format!("function go(){{setTimeout(function(){{{change};window.at=scrollY}},0)}}")));
    let Some((_, FromContent::Frame(first))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) else { panic!("first frame") };
    h.send(ToContent::Scroll { x: 0.0, y: 900.0 });
    let mut last = settle(&h, &rx, tab).unwrap_or(first);
    eval(&h, &rx, tab, "go()");
    if let Some(f) = settle(&h, &rx, tab) { last = f; }
    assert_eq!(eval(&h, &rx, tab, "window.at").trim_matches(|c| c == '\'' || c == '"'), "900", "the change did not come once the page had scrolled");
    let (sink2, rx2) = self::sink();
    let r = spawn(tab + 1000, &sink2);
    load(&r, &page(change));
    let Some((_, FromContent::Frame(mut want))) = wait_for(&rx2, tab + 1000, Duration::from_secs(30), is_frame) else { panic!("reference frame") };
    r.send(ToContent::Scroll { x: 0.0, y: 900.0 });
    if let Some(f) = settle(&r, &rx2, tab + 1000) { want = f; }
    let shown_at = |f: &Frame| {
        let mut dst = Canvas::new(VIEW.0, VIEW.1);
        f.present(&mut dst, rabbithole_engine::gfx::Rect::new(0.0, 0.0, VIEW.0 as f32, VIEW.1 as f32), (0.0, 900.0), 1.0);
        dst.data
    };
    let bad = mismatches(&shown_at(&last), &shown_at(&want));
    assert_eq!(bad, 0, "{bad} pixels differ from a fresh paint of the changed page at the same scroll");
}


/// What the viewport shows of `f` once the page is scrolled to `y` (a frame reaches beyond the viewport:
/// a short scroll needs no other).
fn shown_scrolled(f: &Frame, y: f32) -> Vec<u32> {
    let mut dst = Canvas::new(VIEW.0, VIEW.1);
    f.present(&mut dst, rabbithole_engine::gfx::Rect::new(0.0, 0.0, VIEW.0 as f32, VIEW.1 as f32), (0.0, y), 1.0);
    dst.data
}

/// Runs the `go()` of the page (its change, from a timer) and waits for it: the change has been made, with the
/// page scrolled to `at`.
fn change_at(h: &ContentHandle, rx: &Received, tab: u64, at: &str, last: &mut Frame) {
    eval(h, rx, tab, "go()");
    if let Some(f) = settle(h, rx, tab) { *last = f; }
    let got = eval(h, rx, tab, "window.at");
    assert_eq!(got.trim_matches(|c| c == '\'' || c == '"'), at, "the change did not come with the page scrolled to {at}");
}

/// Scroll `html` to 1800 (the canvas no longer reaches the rows a fixed box has in the display list), change
/// the page, then scroll on to 1900: what is shown at both places.
fn changed_while_scrolled(tab: u64, html: &str) -> [Vec<u32>; 2] {
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, html);
    let Some((_, FromContent::Frame(mut last))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) else { panic!("first frame") };
    [1800.0, 1900.0].map(|y| {
        h.send(ToContent::Scroll { x: 0.0, y });
        if let Some(f) = settle(&h, &rx, tab) { last = f; }
        if y == 1800.0 { change_at(&h, &rx, tab, "1800", &mut last); }
        shown_scrolled(&last, y)
    })
}

/// Pages with a bar that stays while the page scrolls: name, body and what the timer changes.
const BARS: [(&str, &str, &str); 9] = [
    ("top bar", "<div id=bar style='position:fixed;top:0;left:0;right:0;height:40px;background:#336'>bar</div>", "bar.textContent='changed';bar.style.background='#a33'"),
    ("bottom bar", "<div id=bar style='position:fixed;bottom:0;left:0;right:0;height:40px;background:#336'>bar</div>", "bar.textContent='changed';bar.style.background='#a33'"),
    ("a bar removed beside another", "<div style='position:fixed;top:0;left:0;right:0;height:40px;background:#336'>stays</div><div id=bar style='position:fixed;bottom:0;left:0;width:300px;height:40px;background:#a33'>goes</div>", "bar.remove()"),
    ("the only bar removed", "<div id=bar style='position:fixed;top:0;left:0;right:0;height:40px;background:#336'>goes</div>", "bar.remove()"),
    ("a bar beside a blurred header", "<div style='position:fixed;top:0;left:0;right:0;height:50px;background:rgba(255,255,255,.5);backdrop-filter:blur(4px)'>header</div><div id=bar style='position:fixed;top:70px;left:0;width:300px;height:40px;background:#336'>bar</div>", "bar.textContent='changed';bar.style.background='#a33'"),
    ("a bar beside a turned box", "<div id=bar style='position:fixed;top:0;left:0;right:0;height:40px;background:#336'>bar</div><div style='position:fixed;bottom:0;left:20px;width:200px;height:40px;background:#264;transform:perspective(400px) rotateY(20deg)'>box</div>", "bar.textContent='changed';bar.style.background='#a33'"),
    ("a bar over many stuck boxes", "<div id=bar style='position:fixed;top:0;left:0;right:0;height:40px;background:#336'>bar</div><script>for(var i=0;i<24;i++)document.write(\"<div style='position:sticky;top:\"+(50+i*12)+\"px;height:10px;background:#264'></div><div>.</div>\")</script>", "bar.textContent='changed';bar.style.background='#a33'"),
    ("a stuck bar", "<div id=bar style='position:sticky;top:0;height:40px;background:#336'>bar</div>", "bar.textContent='changed';bar.style.background='#a33'"),
    ("a bar in a fixed frame", "<iframe id=f style='position:fixed;top:0;left:0;width:300px;height:60px;border:0' srcdoc=\"<body style='margin:0;background:#336'>frame\"></iframe>", "f.contentDocument.body.style.background='#a33';f.contentDocument.body.textContent='changed'"),
];

#[test]
fn a_bar_that_changes_while_scrolled_is_shown_in_every_mode() {
    use super::super::{tiled, tiled_layers};
    let _turn = super::tiled_base::SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    fn set(tiles: Option<bool>, layers: Option<bool>, wire: Option<bool>, limit: Option<usize>) {
        rabbithole_engine::tiles::set_test_override(tiles);
        tiled_layers::set_layers_test_override(layers);
        tiled::set_transport_test_override(wire);
        tiled_layers::set_pixel_limit_test_override(limit);
    }
    /// Puts the switches back before the next test's turn, after a panic too.
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { set(None, None, None, None); } }
    let _reset = Reset;
    let (on, off) = (Some(true), Some(false));
    // Not tiled; layers as bands, over a canvas and over tiles; layers as tiles, composed and on
    // the wire; and over the pixel budget of the layers, which falls back to bands.
    let modes = [("no tiles", off, off, off, None), ("bands", on, off, off, None), ("bands, base on the wire", on, off, on, None),
        ("tiles", on, on, off, None), ("tiles on the wire", on, on, on, None), ("over the budget", on, on, on, Some(1))];
    let html = |bar: &str, script: &str| format!(
        "<!doctype html><html><body style='margin:0;font:16px sans-serif;color:#fff'>{bar}<div style='height:3000px;background:linear-gradient(#eee,#9ad)'></div><script>{script}</script></body></html>");
    let mut bad = Vec::new();
    for (name, bar, change) in BARS {
        // (A frame's document is there once the page has loaded.)
        // (A timer, started once the page is where the test wants it.)
        let page = html(bar, &format!("function go(){{setTimeout(function(){{{change};window.at=scrollY}},0)}}"));
        for (mode, tiles, layers, wire, limit) in modes {
            set(tiles, layers, wire, limit);
            let got = changed_while_scrolled(unique_tab(), &page);
            // The reference: the same change before the page is scrolled.
            let want = {
                let (tab, (sink, rx)) = (unique_tab(), sink());
                let h = spawn(tab, &sink);
                load(&h, &page);
                let Some((_, FromContent::Frame(mut last))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) else { panic!("reference frame") };
                if let Some(f) = settle(&h, &rx, tab) { last = f; }
                change_at(&h, &rx, tab, "0", &mut last);
                [1800.0, 1900.0].map(|y| {
                    h.send(ToContent::Scroll { x: 0.0, y });
                    if let Some(f) = settle(&h, &rx, tab) { last = f; }
                    shown_scrolled(&last, y)
                })
            };
            for (step, (g, w)) in got.iter().zip(&want).enumerate() {
                let n = mismatches(g, w);
                if n != 0 { bad.push(format!("{name}, {mode}, step {step}: {n} pixels")); }
            }
        }
    }
    assert!(bad.is_empty(), "differ from a page changed before it scrolled:\n{}", bad.join("\n"));
}

fn anim_page(visible: bool, script: &str) -> String {
    let vis = if visible { "" } else { "visibility:hidden;" };
    format!(
        "<!doctype html><html><head><style>@keyframes slide{{from{{transform:translateX(0)}}to{{transform:translateX(200px)}}}}</style></head>\
         <body style='margin:0;font:16px sans-serif'><div id=bar style='position:fixed;top:0;left:0;right:0;height:40px;background:#336;color:#fff'>bar</div>\
         <div id=m style='{vis}position:absolute;top:100px;left:0;width:60px;height:40px;background:#c33;animation:slide 1s linear infinite'></div>\
         <div style='height:3000px'></div><script>var n=0;{script}</script></body></html>"
    )
}

fn paints(tab: u64) -> u64 { let s = stats(tab); s.full + s.partial }

#[test]
fn unseen_animations_repaint_a_few_times_a_second() {
    let tab = 840;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &anim_page(false, ""));
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    frames_for(&rx, tab, Duration::from_millis(1200));
    let before = paints(tab);
    frames_for(&rx, tab, Duration::from_millis(1500));
    let n = paints(tab) - before;
    assert!(n <= 30, "{n} paints in 1.5 s for an animation nobody sees");
}

#[test]
fn seen_animations_are_not_throttled() {
    let tab = 841;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &anim_page(true, ""));
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    frames_for(&rx, tab, Duration::from_millis(1200));
    let before = stats(tab);
    let frames = frames_for(&rx, tab, Duration::from_millis(1500));
    let after = stats(tab);
    // How many paints fit in a second depends on the machine; whether the steps were
    // throttled does not. A moving animation changes pixels at every paint, so none is quiet.
    let (n, throttled) = (after.full + after.partial - before.full - before.partial, after.throttled - before.throttled);
    assert!(n >= 3, "only {n} paints in 1.5 s for a visible animation");
    assert!(throttled <= 1, "{throttled} of {n} paints were throttled for a visible animation");
    let seen: std::collections::BTreeSet<u32> = frames.iter().map(|f| px(f, 100, 120)).collect();
    assert!(seen.len() >= 2, "the visible animation never changed: {seen:x?}");
}

#[test]
fn script_changes_and_input_paint_at_once_while_animations_are_throttled() {
    let tab = 842;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &anim_page(false, "setTimeout(function(){setInterval(function(){document.getElementById('bar').textContent='bar '+(++n)},100)},2000)"));
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    frames_for(&rx, tab, Duration::from_millis(1800));
    // Input is answered at once.
    h.send(ToContent::Scroll { x: 0.0, y: 2000.0 });
    let at = Instant::now();
    let f = wait_for(&rx, tab, Duration::from_millis(600), |m| matches!(m, FromContent::Frame(f) if f.scroll == (0.0, 2000.0)));
    assert!(f.is_some(), "no frame for a scroll within 600 ms");
    assert!(at.elapsed() < Duration::from_millis(600));
    h.send(ToContent::Scroll { x: 0.0, y: 0.0 });
    wait_for(&rx, tab, Duration::from_millis(600), |m| matches!(m, FromContent::Frame(f) if f.scroll == (0.0, 0.0)));
    // A script changing the page paints every change, not one in a hundred ms of animation steps.
    let frames = frames_for(&rx, tab, Duration::from_millis(2000));
    assert!(frames.len() >= 8, "only {} frames for a script that changes the page every 100 ms", frames.len());
}

fn eval(h: &ContentHandle, rx: &Received, tab: u64, js: &str) -> String {
    h.send(ToContent::Eval(js.to_string()));
    match wait_for(rx, tab, Duration::from_secs(10), |m| matches!(m, FromContent::EvalResult(_))) {
        Some((_, FromContent::EvalResult(r))) => r,
        _ => panic!("no evaluation result"),
    }
}

/// The moment the page's `performance.now()` counts from, to a few milliseconds: the page is asked until an
/// answer comes that fast.
fn page_clock(h: &ContentHandle, rx: &Received, tab: u64) -> Instant {
    let start = Instant::now();
    let mut best: Option<(Duration, Instant)> = None;
    while best.is_none_or(|b| b.0 > Duration::from_millis(5)) && start.elapsed() < Duration::from_secs(10) {
        let asked = Instant::now();
        let now: f64 = eval(h, rx, tab, "performance.now()").parse().expect("performance.now()");
        let took = asked.elapsed();
        if best.is_none_or(|b| took < b.0) { best = Some((took, asked + took / 2 - Duration::from_secs_f64(now / 1000.0))); }
    }
    let (took, origin) = best.unwrap();
    assert!(took <= Duration::from_millis(50), "the page took {took:?} at best to tell its time");
    origin
}

/// While nothing visible changes the animation steps are throttled, but events, `finished`,
/// `getAnimations()` and `currentTime` stay correct and on time. Late is what the browser slept, by its own
/// choice, past the time: what a busy machine or a busy script adds is not its doing.
#[test]
fn throttled_animations_keep_events_promises_and_times() {
    throttled_animation(843, 0);
    // A script that is busy when the animation is due to start delays it, and nothing else.
    throttled_animation(848, 300);
}

fn throttled_animation(tab: u64, busy: u32) {
    super::super::worker::TEST_SLEEPS.lock().unwrap().push((tab, Vec::new()));
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    let html = &"<!doctype html><html><head><style>@keyframes slide{from{transform:translateX(0)}to{transform:translateX(200px)}}\
        .go{animation:slide 600ms linear 2}</style></head><body style='margin:0'>\
        <div id=m style='visibility:hidden;position:absolute;top:100px;left:0;width:60px;height:40px;background:#c33'></div>\
        <div style='height:3000px'></div><script>var log=[],m=document.getElementById('m'),t0=0;\
        function stamp(t,x){log.push(t+':'+Math.round(performance.now()-t0)+(x===undefined?'':':'+x))}\
        ['animationstart','animationiteration','animationend'].forEach(function(n){m.addEventListener(n,function(e){stamp(n,e.elapsedTime)})});\
        setTimeout(function(){t0=performance.now();log.push('epoch:'+Math.round(t0));m.classList.add('go');var a=m.getAnimations();stamp('count',a.length);\
          a[0].finished.then(function(){stamp('finished')});\
          setTimeout(function(){var b=m.getAnimations();stamp('mid',b.length+'/'+Math.round(b[0].currentTime));\
            stamp('startTime',Math.round(b[0].startTime-t0))},BUSY+400);\
          setTimeout(function(){stamp('after',m.getAnimations().length)},BUSY+1700);\
          while(performance.now()<t0+BUSY);},1500);</script></body></html>".replace("BUSY", &busy.to_string());
    load(&h, html);
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    frames_for(&rx, tab, Duration::from_millis(1500));
    let before = paints(tab);
    frames_for(&rx, tab, Duration::from_millis(2400));
    let during = paints(tab) - before;
    let read = Instant::now();
    let log = loop {
        let log = eval(&h, &rx, tab, "log.join(',')");
        if log.contains("after:") || read.elapsed() > Duration::from_secs(30) { break log; }
        std::thread::sleep(Duration::from_millis(50));
    };
    let origin = page_clock(&h, &rx, tab);
    let sleeps = {
        let mut all = super::super::worker::TEST_SLEEPS.lock().unwrap();
        let at = all.iter().position(|e| e.0 == tab).unwrap();
        all.swap_remove(at).1
    };
    eprintln!("throttled animation log: {log} ({during} paints in 2.4 s)");
    let field = |name: &str| -> Vec<(i64, String)> {
        log.trim_matches(|c| c == '\'' || c == '"').split(',').filter_map(|e| {
            let mut p = e.split(':');
            (p.next()? == name).then(|| (p.next().and_then(|v| v.parse().ok()).unwrap_or(-1), p.next().unwrap_or("").to_string()))
        }).collect()
    };
    // Of the time between two moments of the log, what the content thread slept because it asked to.
    let epoch = field("epoch").first().map_or(0, |e| e.0) as f64;
    let since = |at: Instant| at.checked_duration_since(origin).map_or_else(|| -(origin - at).as_secs_f64(), |d| d.as_secs_f64()) * 1000.0;
    let slept = |from: i64, to: i64| -> i64 {
        let (from, to) = (epoch + from as f64, epoch + to as f64);
        sleeps.iter().map(|s| (since(s.1).min(to) - since(s.0).max(from)).max(0.0)).sum::<f64>() as i64
    };
    assert!(epoch > 0.0 && slept(0, 2000) > 0, "the sleeps were noted: {log}");
    assert_eq!(field("count").first().map(|c| c.1.clone()), Some("1".into()), "getAnimations() right after starting: {log}");
    let (start, iter, end) = (field("animationstart"), field("animationiteration"), field("animationend"));
    assert_eq!((start.len(), iter.len(), end.len()), (1, 1, 1), "events: {log}");
    let secs = |v: &str| v.parse::<f64>().unwrap_or(-1.0);
    assert!(secs(&start[0].1).abs() < 1e-3 && (secs(&iter[0].1) - 0.6).abs() < 1e-3 && (secs(&end[0].1) - 1.2).abs() < 1e-3, "elapsedTime of the events: {log}");
    let waited = slept(0, start[0].0);
    assert!(start[0].0 >= 0 && waited <= 250, "animationstart at {} ms, {waited} of them asleep: {log}", start[0].0);
    // Adding the class requests a pending animation. Its clock starts on
    // the first animation frame, which can run late on a busy machine.
    // Keep the startup deadline separate from the animation deadlines.
    let start_offset = field("startTime").first().and_then(|v| v.1.parse::<i64>().ok()).unwrap_or(-1);
    assert!((0..=start[0].0).contains(&start_offset), "animation startTime: {log}");
    // Each comes at its time and, once it is due, after no more than this much sleep.
    let on_time = |at: i64, due: i64, early: i64, late: i64| at - start_offset >= due - early && slept(start_offset + due, at) <= late;
    assert!(on_time(iter[0].0, 600, 100, 200), "animationiteration at {} ms: {log}", iter[0].0 - start_offset);
    assert!(on_time(end[0].0, 1200, 50, 300), "animationend at {} ms: {log}", end[0].0 - start_offset);
    let fin = field("finished");
    assert!(fin.len() == 1 && on_time(fin[0].0, 1200, 50, 300), "finished: {log}");
    let mid = field("mid");
    let mid_time: i64 = mid.first().and_then(|m| m.1.split('/').nth(1)).and_then(|v| v.parse().ok()).unwrap_or(-1);
    // The timeline moves at animation steps, so `currentTime` trails the clock by up to one
    // throttle interval, plus whatever the machine delayed the step by. Stuck or much slower
    // stepping would sleep through the whole 400 ms.
    let mid_at = mid.first().map_or(-1, |m| m.0 - start_offset);
    let lag = mid_at - mid_time;
    let waited = slept(start_offset + mid_time, start_offset + mid_at);
    assert!(mid.first().is_some_and(|m| m.1.starts_with("1/")) && mid_time >= 0 && lag >= -5 && waited <= 250, "getAnimations()/currentTime {mid_time} at {mid_at} ms trails by {lag} ms, {waited} of them asleep: {log}");
    assert_eq!(field("after").first().map(|c| c.1.clone()), Some("0".into()), "getAnimations() after the end: {log}");
    assert!(during <= 40, "{during} paints in 2.4 s: the throttle was not engaged");
}

#[test]
fn a_hidden_animation_that_becomes_visible_is_no_longer_throttled() {
    let tab = 844;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &anim_page(false, "setTimeout(function(){document.getElementById('m').style.visibility='visible'},2500)"));
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    frames_for(&rx, tab, Duration::from_millis(1000));
    let a = paints(tab);
    frames_for(&rx, tab, Duration::from_millis(1000));
    let hidden = paints(tab) - a;
    frames_for(&rx, tab, Duration::from_millis(1000));
    let b = stats(tab);
    let frames = frames_for(&rx, tab, Duration::from_millis(1000));
    let e = stats(tab);
    let (shown, throttled) = (e.full + e.partial - b.full - b.partial, e.throttled - b.throttled);
    assert!(hidden <= 25, "{hidden} paints in 1 s while hidden");
    // The count per second depends on the machine; the throttle must be gone, whatever it is.
    assert!(shown >= 3, "only {shown} paints in 1 s once visible");
    assert!(throttled <= 2, "{throttled} of {shown} paints were throttled once visible");
    let seen: std::collections::BTreeSet<u32> = frames.iter().map(|f| px(f, 100, 120)).collect();
    assert!(seen.len() >= 2, "the animation does not move once visible: {seen:x?}");
}

/// Which kinds of animation nobody can see are throttled (numbers only; each is a paint count).
#[test]
fn unseen_kinds_of_animation() {
    for (tab, name, style) in [
        (850u64, "hidden", "visibility:hidden"),
        (851, "opacity0", "opacity:0"),
        (852, "offscreen", "top:5000px"),
        (853, "clipped", "clip-path:inset(100%)"),
    ] {
        let (sink, rx) = sink();
        let h = spawn(tab, &sink);
        load(&h, &anim_page(true, "").replace("id=m style='", &format!("id=m style='{style};")));
        wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
        frames_for(&rx, tab, Duration::from_millis(1200));
        let before = paints(tab);
        frames_for(&rx, tab, Duration::from_millis(1500));
        let n = paints(tab) - before;
        eprintln!("UNSEEN {name}: {n} paints in 1.5 s");
        // Nothing is emitted for these, so the list does not change and the paints are no-ops.
        if name == "hidden" || name == "opacity0" { assert!(n <= 30, "{name}: {n} paints in 1.5 s"); }
    }
}

/// A script that restyles, many times a second, something that paints nothing: the paints end
/// before any raster work, whatever layers the page has, and what is shown stays right.
#[test]
fn a_restyle_that_paints_the_same_ends_before_the_raster() {
    let html = |script: &str| page(script).replace("<div id=far", "<div id=ghost style='visibility:hidden;position:absolute;top:80px'>ghost</div><div style='position:sticky;top:50px;height:20px;background:#fc3'>sticky</div><div id=far");
    let tab = unique_tab();
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &html("setInterval(function(){document.getElementById('ghost').style.color=(++n%2)?'red':'blue';document.getElementById('ghost').style.width=(100+n%7)+'px'},40)"));
    let Some((_, FromContent::Frame(first))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) else { panic!("first frame") };
    let settled = frames_for(&rx, tab, Duration::from_millis(1500));
    let before = stats(tab);
    let during = frames_for(&rx, tab, Duration::from_millis(1500));
    let after = stats(tab);
    assert!(after.unchanged >= before.unchanged + 5, "the page did not restyle, or painted all the same: {before:?} -> {after:?}");
    assert_eq!((after.full + after.partial, during.len()), (before.full + before.partial, 0), "{before:?} -> {after:?}");
    let last = settled.last().unwrap_or(&first);
    assert_eq!(mismatches(&shown(last), &shown(&fresh(unique_tab(), &html("")))), 0);
    // What does show is painted at once.
    h.send(ToContent::Eval("document.getElementById('ghost').style.visibility='visible';1".into()));
    let seen = frames_for(&rx, tab, Duration::from_millis(800));
    assert!(seen.last().is_some_and(|f| mismatches(&shown(f), &shown(last)) > 0), "the element made visible was not shown");
}

/// A timer that scrolls an element and does nothing else has its paint.
#[test]
fn an_element_scrolled_by_a_timer_is_painted() {
    let html = |script: &str| page(script).replace("<div id=far", "<div id=box style='position:absolute;top:150px;left:300px;width:120px;height:100px;overflow:auto;scrollbar-width:none'><div style='height:400px;background:linear-gradient(#fff,#000)'></div></div><div id=far");
    for (steps, name) in [("box.scrollTop=65", "once"), ("box.scrollTop=20;setTimeout(function(){box.scrollTop=65},100)", "twice")] {
        let tab = unique_tab();
        let (sink, rx) = sink();
        let h = spawn(tab, &sink);
        load(&h, &html(&format!("var box;setTimeout(function(){{box=document.getElementById('box')}},300);setTimeout(function(){{{steps}}},900)")));
        wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
        let last = settle(&h, &rx, tab).expect("a frame for the scroll");
        assert_eq!(mismatches(&shown(&last), &shown(&fresh(unique_tab(), &html("document.getElementById('box').scrollTop=65")))), 0, "{name}");
    }
}

/// Changes of every kind, seen and unseen, one after the other: the last frame is what a page
/// that made them all before its first paint shows. (Laid out after each: a scroller is clamped
/// to the content it has then.) A change taken for unseen is painted with the next one that is
/// seen, so each run ends with a few that nobody sees and then one, of another kind in each run,
/// that has nothing after it. (After a rest: while the tiles of the margin wait for a page that
/// keeps changing, every change is painted. Three of the last changes are in the page's own
/// content, two in what is painted as layers over it, and one scrolls a box.)
#[test]
fn unseen_and_seen_changes_in_any_order_end_in_the_right_picture() {
    const OPS: &str = "var seed=SEED;function r(k){seed=(seed*1103515245+12345)%2147483648;return Math.floor(seed/65536)%k}\
        function $(i){return document.getElementById(i)}\
        function op(){switch(r(12)){\
          case 0:$('ghost').style.color='rgb('+r(255)+',0,0)';break;\
          case 1:$('ghost').style.width=(50+r(90))+'px';break;\
          case 2:$('ghost').style.visibility=r(2)?'visible':'hidden';break;\
          case 3:$('bar').style.background='rgb(0,'+r(255)+',90)';break;\
          case 4:$('far').textContent='far '+r(99);break;\
          case 5:$('box').scrollTop=r(300);break;\
          case 6:$('box').firstElementChild.style.height=(400+r(4)*100)+'px';break;\
          case 7:$('st').style.zIndex=r(3);break;\
          case 8:$('late').innerHTML=r(2)?'<b style=\"color:#a0'+r(9)+'\">late</b>':'';break;\
          case 9:$('float').style.display=r(2)?'none':'block';break;\
          case 10:$('float').style.transform='translateX('+r(200)+'px)';break;\
          case 11:$('under').style.opacity=(r(5)/4);break}}\
        function end(j){if(j==0)$('ghost').style.visibility='hidden';\
          else if(j<5)$('ghost').style.color='rgb(1,'+j+',2)';\
          else [function(){$('ghost').style.visibility='visible'},function(){document.querySelector('p').style.background='#fa0'},\
            function(){$('box').firstElementChild.style.background='#0c7'},function(){$('bar').style.background='#c0c'},\
            function(){$('box').scrollTop=$('box').scrollTop>150?20:290},function(){$('under').style.background='#0ff'}][SEED%6]()}";
    let html = |seed: u32, run: &str| {
        let ops = OPS.replace("SEED", &seed.to_string());
        page(&format!("{ops}{run}")).replace("<div id=far", "<div id=ghost style='visibility:hidden;position:absolute;top:90px;background:#8f8'>ghost</div>\
            <div id=box style='position:absolute;top:150px;left:300px;width:120px;height:100px;overflow:auto;overflow-anchor:none;scrollbar-width:none'><div style='height:400px;background:linear-gradient(#fff,#000)'></div></div>\
            <div id=st style='position:sticky;top:50px;height:20px;background:#fc3'>sticky</div><div id=late style='position:absolute;top:300px'></div>\
            <div id=under style='position:absolute;top:340px;width:90px;height:40px;background:#64c'></div>\
            <div id=float style='position:fixed;bottom:10px;left:20px;width:80px;height:30px;background:#c46'>float</div><div id=far")
    };
    for seed in 1..=6u32 {
        let tab = unique_tab();
        let (sink, rx) = sink();
        let h = spawn(tab, &sink);
        load(&h, &html(seed, "setTimeout(function(){var k=0;(function step(){if(k<40)op();else end(k-40);if(++k<46)setTimeout(step,k<40?25:k==40?900:120)})()},300)"));
        let Some((_, FromContent::Frame(first))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) else { panic!("first frame") };
        // (Until its timer has made them all: on a busy machine half a second can pass without a
        // frame between two of them. Nothing here makes the tab paint again.)
        let last = settle(&h, &rx, tab).unwrap_or(first);
        let want = shown(&fresh(unique_tab(), &html(seed, "for(var k=0;k<46;k++){if(k<40)op();else end(k-40);document.body.offsetHeight}")));
        let bad = mismatches(&shown(&last), &want);
        assert_eq!(bad, 0, "seed {seed}: {bad} pixels differ ({:?})", stats(tab));
    }
}
