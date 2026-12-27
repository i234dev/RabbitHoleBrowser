//! Scrolling pages with fixed or sticky content reuses the painted pixels:
//! the composited frames equal a fresh full paint, nothing is painted while
//! the overscan still covers the viewport, and repaints are partial.
use super::*;
use rabbithole_engine::gfx::Canvas;

const VIEW: (u32, u32) = (800, 600);

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() { out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char); } else { out.push('='); }
        }
    }
    out
}

/// A distinct PNG data URI per `seed`.
fn picture(seed: u32) -> String {
    let (w, h) = (240u32, 90u32);
    let mut rgba = Vec::new();
    for y in 0..h {
        for x in 0..w {
            rgba.extend_from_slice(&[((x * 255 / w) as u32 ^ seed * 37) as u8, ((y * 255 / h) as u32 + seed * 91) as u8, (((x + y) * 3) as u32 % 256) as u8, 255]);
        }
    }
    let png = rabbithole_engine::gfx::diff::encode_png(&rgba, w, h).unwrap();
    format!("data:image/png;base64,{}", base64(&png))
}

fn posts(images: bool, blur: bool, lazy: bool) -> String {
    let mut body = String::new();
    for i in 0..70 {
        // `blur`: some pictures are blurred (a CSS filter, painted as a `Filtered` item).
        let filter = if blur && i % 5 == 2 { "filter:blur(6px);" } else { "" };
        let loading = if lazy { "loading=lazy " } else { "" };
        let img = if images { format!("<img {loading}width=240 height=90 style='{filter}float:right' src='{}'>", picture(i % 6)) } else { String::new() };
        body.push_str(&format!("<div style='height:110px;margin:0 0 10px;background:rgb({},{},{});overflow:hidden'>{img}<p style='margin:4px'>post {i} some text to rasterize</p></div>", (i * 37) % 200 + 40, (i * 71) % 200 + 40, (i * 11) % 200 + 40));
    }
    body
}

fn page(kind: &str) -> String {
    let head = "<!doctype html><html><body style='margin:0;font:16px sans-serif'>";
    let content = posts(true, kind == "filtered", kind == "lazy-images");
    let (before, after) = match kind {
        "sticky-and-fixed" => (
            "<div style='position:sticky;top:0;height:50px;background:#336;color:#fff;z-index:5'>sticky header</div>",
            "<div style='position:fixed;bottom:0;left:0;right:0;height:40px;background:#a33;color:#fff'>fixed bar</div>",
        ),
        "inner-sticky" => (
            "<div style='overflow:auto;height:300px'><div style='position:sticky;top:0;height:30px;background:#c33'>inner sticky</div><div style='height:900px;background:linear-gradient(#fee,#eef)'>inner content</div></div>",
            "",
        ),
        "sticky-backdrop" => (
            "<div style='position:fixed;inset:0;background:#164;z-index:-1'></div>\
             <div style='position:sticky;top:0;z-index:3;height:56px;backdrop-filter:blur(8px);background:rgba(4,17,28,.8);color:white'>menu</div>",
            "",
        ),
        "backdrop" => (
            "",
            "<div style='position:fixed;top:0;left:0;right:0;height:60px;backdrop-filter:blur(4px);background:rgba(255,255,255,.3)'>frosted bar</div>",
        ),
        "filtered" => (
            "<div style='position:sticky;top:0;height:50px;background:#336;color:#fff;z-index:5'>sticky header</div>",
            "",
        ),
        "images" | "lazy-images" => ("", "<div style='position:fixed;right:0;bottom:0;width:80px;height:40px;background:#393'>fab</div>"),
        _ => panic!("unknown page {kind}"),
    };
    format!("{head}{before}{content}{after}</body></html>")
}

fn present(f: &Frame, scroll: (f32, f32)) -> Vec<u32> {
    let mut dst = Canvas::new(VIEW.0, VIEW.1);
    let area = rabbithole_engine::gfx::Rect::new(0.0, 0.0, VIEW.0 as f32, VIEW.1 as f32);
    f.present(&mut dst, area, scroll, 1.0);
    dst.data
}

/// How two pictures differ: the largest difference of a channel, the
/// pixels differing by more than 1 and more than 8, and their bounding box.
fn diff_report(a: &[u32], b: &[u32]) -> String {
    let (mut max, mut gt1, mut gt8) = (0u32, 0usize, 0usize);
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0u32, 0u32);
    for (i, (p, q)) in a.iter().zip(b).enumerate() {
        if p == q { continue; }
        let d = (0..3).map(|k| ((p >> (8 * k)) & 255).abs_diff((q >> (8 * k)) & 255)).max().unwrap_or(0);
        max = max.max(d);
        gt1 += (d > 1) as usize;
        gt8 += (d > 8) as usize;
        let (x, y) = (i as u32 % VIEW.0, i as u32 / VIEW.0);
        x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x); y1 = y1.max(y);
    }
    format!("largest channel difference {max}, {gt1} pixels differ by more than 1, {gt8} by more than 8, box ({x0}, {y0})-({x1}, {y1})")
}

fn stats(tab: u64) -> super::super::worker::PaintStats {
    super::super::worker::TEST_PAINT_STATS.lock().unwrap().iter().find(|e| e.0 == tab).map(|e| e.1).unwrap_or_default()
}

/// Scroll `kind` through `steps` and compare every composited viewport with
/// a fresh paint. `quiet_inside`: steps that stay inside the overscan paint nothing.
fn run(tab: u64, kind: &str, steps: &[f32], quiet_inside: bool) {
    // This oracle uses the fixed 0.75/0.25 margins below. A velocity-aware
    // worker also tops up the resting margins after a scroll, sometimes
    // while the reference is painting. scroll_ahead tests that policy.
    super::super::worker::NO_AHEAD_TABS.lock().unwrap().extend([tab, tab + 1000]);
    let html = page(kind);
    // (Flattened, a box that filters what is below it is good at one scroll only: the frames as sent.)
    let sink_of = || if kind.ends_with("backdrop") { sink_raw() } else { sink() };
    let (sink, rx) = sink_of();
    let h = spawn(tab, &sink);
    load(&h, &html);
    let mut frame = wait_for(&rx, tab, Duration::from_secs(30), is_frame).and_then(|(_, f)| if let FromContent::Frame(f) = f { Some(f) } else { None }).expect("first frame");
    if let Some(f) = settle(&h, &rx, tab) { frame = f; }
    let (rsink, rrx) = sink_of();
    let reference = spawn(tab + 1000, &rsink);
    load(&reference, &html);
    wait_for(&rrx, tab + 1000, Duration::from_secs(30), is_frame).expect("reference frame");
    settle(&reference, &rrx, tab + 1000);
    let doc_h = frame.content.1;
    assert!(doc_h > 6000.0, "{kind}: tall page ({doc_h})");

    let mut y = 0.0f32;
    let mut after_warmup = None;
    for (n, &target) in steps.iter().enumerate() {
        let before = stats(tab);
        let (old_origin, old_h) = (frame.origin.1, frame.canvas.height);
        // Margin left in the scroll direction (the worker repaints early, below
        // half of the 0.75 viewport it paints ahead).
        let (top, bottom) = (target - frame.origin.1, frame.origin.1 + frame.canvas.height as f32 - (target + VIEW.1 as f32));
        let ahead = if target >= y { bottom } else { top };
        let inside = top >= 0.0 && bottom >= 0.0 && ahead >= VIEW.1 as f32 * 0.4;
        h.send(ToContent::Scroll { x: 0.0, y: target });
        if let Some(f) = settle(&h, &rx, tab) { frame = f; }
        let after = stats(tab);
        eprintln!("{kind}: {y} -> {target}: frame origin {} h {} stats {:?}", frame.origin.1, frame.canvas.height, after);
        if n == 1 { after_warmup = Some(after); }
        let painted = after.full + after.partial - before.full - before.partial;
        // Moving the canvas by less than 60% of its rows (the worker repaints
        // fully beyond that) at an unchanged size is painted incrementally.
        let moved = (frame.origin.1 - old_origin).abs();
        if n > 1 && painted > 0 && frame.canvas.height == old_h && moved < 0.55 * old_h as f32 {
            assert_eq!(after.full, before.full, "{kind}: scroll {y} -> {target} (canvas moved {moved}) painted fully");
            assert!(after.partial > before.partial, "{kind}: scroll {y} -> {target} painted partially");
        }
        if quiet_inside && inside && n > 0 && (target - y).abs() < 200.0 {
            assert_eq!(painted, 0, "{kind}: scroll {y} -> {target} inside the overscan painted {painted} times");
        }
        // A fresh paint: jump far away first, so nothing is reused. Both
        // jumps require a paint. Await each position before sending another
        // scroll, otherwise a busy worker can coalesce the two requests.
        let away = if target > doc_h / 2.0 { 0.0 } else { doc_h - VIEW.1 as f32 };
        let reference_at = |leg: &str, position: f32| {
            let mut last = None;
            reference.send(ToContent::Scroll { x: 0.0, y: position });
            let reply = wait_for(&rrx, reference.tab_id, Duration::from_secs(30), |msg| match msg {
                FromContent::Frame(f) => {
                    last = Some((f.seq, f.scroll));
                    f.scroll == (0.0, position)
                }
                FromContent::Crashed(reason) => {
                    panic!("{kind}: scroll {y} -> {target}: reference crashed on {leg} at {position}: {reason}")
                }
                _ => false,
            });
            let Some((_, FromContent::Frame(frame))) = reply else {
                panic!("{kind}: scroll {y} -> {target}: no reference frame for {leg} at {position} within 30s, last (seq, scroll) {last:?}");
            };
            frame
        };
        reference_at("away", away);
        let mut fresh = reference_at("target", target);
        // Both tabs are idle: the last frame of each shows the same state.
        if let Some(f) = settle(&h, &rx, tab) { frame = f; }
        if let Some(f) = settle(&reference, &rrx, tab + 1000) { fresh = f; }
        assert_eq!(fresh.scroll.1, target);
        let (got, want) = (present(&frame, (0.0, target)), present(&fresh, (0.0, target)));
        let bad = mismatches(&got, &want);
        assert_eq!(bad, 0, "{kind}: scroll {y} -> {target}: {bad} pixels differ from a fresh paint ({})", diff_report(&got, &want));
        y = target;
    }
    let end = stats(tab);
    let warm = after_warmup.expect("two steps");
    assert!(end.partial > warm.partial, "{kind}: scrolling used partial paints ({warm:?} -> {end:?})");
}

const STEPS: &[f32] = &[200.0, 520.0, 560.0, 700.0, 1100.0, 1500.0, 2200.0, 2100.0, 1900.0, 1200.0, 1190.0, 700.0, 300.0, 1000.0, 1050.0, 1800.0];

#[test]
fn sticky_header_and_fixed_bar() {
    run(701, "sticky-and-fixed", STEPS, true);
}

#[test]
fn sticky_inside_an_inner_scroller() {
    run(702, "inner-sticky", STEPS, true);
}

#[test]
fn sticky_backdrop_over_content_and_a_fixed_background() {
    // (Not beside the tests that switch the tiles off, as below.)
    let _turn = super::tiled_base::SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    run(719, "sticky-backdrop", &[34., 160., 550., 1100., 790., 0.], false);
}

#[test]
fn fixed_backdrop_filter() {
    // The bar shows what is below it at the scroll shown. Its text is in a transparent layer of
    // its own; without tiles it is painted on the filtered pixels at once, which rounds one level
    // away. Tests that switch the tiles off for the whole process must not run beside this one:
    // one of its two tabs would have them and the other not.
    let _turn = super::tiled_base::SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    run(703, "backdrop", STEPS, false);
}

/// Filtered items (`filter: blur()`) compare equal when unchanged, so a
/// page with them is still scrolled with partial paints and reused layers.
#[test]
fn blurred_images_under_a_sticky_header() {
    run(705, "filtered", STEPS, true);
}

#[test]
fn many_images_with_a_fixed_button() {
    run(704, "images", STEPS, true);
}

/// Held by the tests that deferral counters (process-wide) matter to.
static DEFERRAL_COUNTERS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Lazy images load while scrolling and add display items before the fixed
/// part: the painted rows are still reused.
#[test]
fn lazy_images_with_a_fixed_button() {
    // Lazy images are deferred on purpose and counted in the process-wide
    // deferral counters, which the test below reads: not at the same time.
    let _counters = DEFERRAL_COUNTERS.lock().unwrap_or_else(|e| e.into_inner());
    run(706, "lazy-images", STEPS, true);
}

#[test]
fn trimming_a_hidden_page_releases_the_previous_paint() {
    let tab = unique_tab();
    let (sink, rx) = sink();
    let cfg = config(ViewSize::new(VIEW.0, VIEW.1, 1.0));
    let loader = cfg.loader.clone();
    let h = ContentHandle::spawn(tab, 1, cfg, sink);
    h.send(ToContent::SetActive(true));
    load(&h, &format!(
        "<!doctype html><body style='margin:0'>\
         <div style='height:100px;background:url({})'></div>\
         <div id=old style='position:fixed;left:0;top:100px;width:240px;height:90px;background:url({})'></div>",
        picture(1), picture(2)
    ));
    let timeout = Duration::from_secs(30);
    let fixed = 100 * VIEW.0 as usize;
    // The top-left pixel of each picture identifies its seed. A progressive
    // load can send several frames before both images are present.
    let before = wait_for(&rx, tab, timeout, |msg| {
        let FromContent::Frame(f) = msg else { return false };
        let px = present(f, f.scroll);
        px[0] & 0xffffff == 0x255b00 && px[fixed] & 0xffffff == 0x4ab600
    });
    assert!(before.is_some(), "both backgrounds painted");
    assert_eq!(loader.image_cache_stats().0, 2);

    // Replace the display list while the worker cannot paint. The browser
    // can keep showing the old frame until the tab is visible again.
    h.send(ToContent::SetActive(false));
    h.send(ToContent::Eval("document.getElementById('old').style.background = '#123456'".into()));
    wait_for(&rx, tab, timeout, |m| matches!(m, FromContent::EvalResult(_))).expect("background replaced");
    h.send(ToContent::TrimMemory);
    h.send(ToContent::Eval("1".into()));
    wait_for(&rx, tab, timeout, |m| matches!(m, FromContent::EvalResult(_))).expect("trim finished");
    assert_eq!(loader.image_cache_stats().0, 1, "only the live background survives the trim");

    h.send(ToContent::SetActive(true));
    let (_, FromContent::Frame(f)) = wait_for(&rx, tab, timeout, is_frame).expect("first frame back") else { unreachable!() };
    let px = present(&f, f.scroll);
    assert_eq!(px[0] & 0xffffff, 0x255b00);
    assert_eq!(px[fixed] & 0xffffff, 0x123456);
}

/// Timing of a drag over an image-heavy feed with a sticky header and a fixed
/// bar: `RH_BENCH_DIR=<dir with index.html and img*.png> cargo test --release
/// scroll_bench -- --ignored --nocapture` (add `RH_LEGACY_SCROLL_PAINT=1` for the
/// behaviour before pixel reuse).
#[test]
#[ignore]
fn scroll_bench() {
    let Some(dir) = std::env::var_os("RH_BENCH_DIR") else { return };
    let dir = std::path::PathBuf::from(dir);
    let mut html = std::fs::read_to_string(dir.join("index.html")).unwrap();
    for i in 0..6 {
        let png = std::fs::read(dir.join(format!("img{i}.png"))).unwrap();
        html = html.replace(&format!("src='img{i}.png'"), &format!("src='data:image/png;base64,{}'", base64(&png)));
    }
    let tab = 790;
    let (sink, rx) = sink();
    // A phone: 1080x2200 device px at 2.75 (393x800 CSS px).
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(1080, 2200, 2.75)), sink.clone());
    h.send(ToContent::SetActive(true));
    load(&h, &html);
    wait_for(&rx, tab, Duration::from_secs(120), is_frame).expect("first frame");
    settle(&h, &rx, tab);
    // A drag of 40 px steps (2500 px/s) down, then back up, one step per 16 ms.
    let mut y = 0.0f32;
    let t0 = Instant::now();
    let before = stats(tab);
    let steps: Vec<f32> = (0..150).map(|_| 40.0).chain((0..40).map(|_| -40.0)).collect();
    for d in steps {
        y = (y + d).max(0.0);
        let sent = Instant::now();
        h.send(ToContent::Scroll { x: 0.0, y });
        std::thread::sleep(Duration::from_millis(16).saturating_sub(sent.elapsed()));
    }
    settle(&h, &rx, tab);
    let after = stats(tab);
    let (full, partial) = (after.full - before.full, after.partial - before.partial);
    let ms = (after.nanos - before.nanos) as f64 / 1e6;
    eprintln!("BENCH legacy={} steps=190 wall_s={:.2} paints={} full={full} partial={partial} paint_ms_total={ms:.0} paint_ms_mean={:.1}",
        std::env::var_os("RH_LEGACY_SCROLL_PAINT").is_some(), t0.elapsed().as_secs_f64(), full + partial, ms / (full + partial).max(1) as f64);
}

/// The app loads far-away images with the page: none is deferred or replaced
/// by a placeholder, wherever the page is scrolled. (Deferral and dropping
/// follow one loader flag, which the app clears for every tab engine: the
/// content worker, in the browser process and in isolated renderers, is the
/// only place the GUI builds an engine for page content.)
#[test]
fn far_away_images_are_neither_deferred_nor_dropped() {
    let tab = 707;
    let _counters = DEFERRAL_COUNTERS.lock().unwrap_or_else(|e| e.into_inner());
    let start = rabbithole_engine::images::deferral_counts();
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    let html = page("images");
    load(&h, &html);
    let frame = wait_for(&rx, tab, Duration::from_secs(30), is_frame).and_then(|(_, f)| if let FromContent::Frame(f) = f { Some(f) } else { None }).expect("first frame");
    settle(&h, &rx, tab);
    let doc_h = frame.content.1;
    assert!(doc_h > 6000.0, "tall page ({doc_h})");
    // Without scrolling: every image of the page is loading or loaded.
    assert_eq!(rabbithole_engine::images::deferral_counts(), start, "nothing deferred or dropped at load");
    // Far away and back, a screenful at a time.
    for target in [doc_h - VIEW.1 as f32, 0.0, doc_h / 2.0, doc_h - VIEW.1 as f32, 0.0] {
        h.send(ToContent::Scroll { x: 0.0, y: target });
        settle(&h, &rx, tab);
    }
    assert_eq!(rabbithole_engine::images::deferral_counts(), start, "nothing deferred or dropped after scrolling");
}
