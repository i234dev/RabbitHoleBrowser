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

fn posts(images: bool) -> String {
    let mut body = String::new();
    for i in 0..70 {
        let img = if images { format!("<img width=240 height=90 style='float:right' src='{}'>", picture(i % 6)) } else { String::new() };
        body.push_str(&format!("<div style='height:110px;margin:0 0 10px;background:rgb({},{},{});overflow:hidden'>{img}<p style='margin:4px'>post {i} some text to rasterize</p></div>", (i * 37) % 200 + 40, (i * 71) % 200 + 40, (i * 11) % 200 + 40));
    }
    body
}

fn page(kind: &str) -> String {
    let head = "<!doctype html><html><body style='margin:0;font:16px sans-serif'>";
    let content = posts(true);
    let (before, after) = match kind {
        "sticky-and-fixed" => (
            "<div style='position:sticky;top:0;height:50px;background:#336;color:#fff;z-index:5'>sticky header</div>",
            "<div style='position:fixed;bottom:0;left:0;right:0;height:40px;background:#a33;color:#fff'>fixed bar</div>",
        ),
        "inner-sticky" => (
            "<div style='overflow:auto;height:300px'><div style='position:sticky;top:0;height:30px;background:#c33'>inner sticky</div><div style='height:900px;background:linear-gradient(#fee,#eef)'>inner content</div></div>",
            "",
        ),
        "backdrop" => (
            "",
            "<div style='position:fixed;top:0;left:0;right:0;height:60px;backdrop-filter:blur(4px);background:rgba(255,255,255,.3)'>frosted bar</div>",
        ),
        "images" => ("", "<div style='position:fixed;right:0;bottom:0;width:80px;height:40px;background:#393'>fab</div>"),
        _ => panic!("unknown page {kind}"),
    };
    format!("{head}{before}{content}{after}</body></html>")
}

/// The last frame received, once nothing else arrives for `quiet`.
fn settle(rx: &Received, tab: u64, first: Duration, quiet: Duration) -> Option<Frame> {
    let mut last = None;
    let mut wait = first;
    while let Some((_, FromContent::Frame(f))) = wait_for(rx, tab, wait, is_frame) {
        last = Some(f);
        wait = quiet;
    }
    last
}

fn present(f: &Frame, scroll: (f32, f32)) -> Vec<u32> {
    let mut dst = Canvas::new(VIEW.0, VIEW.1);
    let area = rabbithole_engine::gfx::Rect::new(0.0, 0.0, VIEW.0 as f32, VIEW.1 as f32);
    f.present(&mut dst, area, scroll, 1.0);
    dst.data
}

fn stats(tab: u64) -> super::super::worker::PaintStats {
    super::super::worker::TEST_PAINT_STATS.lock().unwrap().iter().find(|e| e.0 == tab).map(|e| e.1).unwrap_or_default()
}

/// Scroll `kind` through `steps` and compare every composited viewport with
/// a fresh paint. `quiet_inside`: steps that stay inside the overscan paint nothing.
fn run(tab: u64, kind: &str, steps: &[f32], quiet_inside: bool) {
    let html = page(kind);
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &html);
    let mut frame = wait_for(&rx, tab, Duration::from_secs(30), is_frame).and_then(|(_, f)| if let FromContent::Frame(f) = f { Some(f) } else { None }).expect("first frame");
    if let Some(f) = settle(&rx, tab, Duration::from_millis(500), Duration::from_millis(300)) { frame = f; }
    let (rsink, rrx) = self::sink();
    let reference = spawn(tab + 1000, &rsink);
    load(&reference, &html);
    wait_for(&rrx, tab + 1000, Duration::from_secs(30), is_frame).expect("reference frame");
    settle(&rrx, tab + 1000, Duration::from_millis(500), Duration::from_millis(300));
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
        if let Some(f) = settle(&rx, tab, Duration::from_millis(400), Duration::from_millis(200)) { frame = f; }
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
        // A fresh paint: jump far away first, so nothing is reused.
        let away = if target > doc_h / 2.0 { 0.0 } else { doc_h - VIEW.1 as f32 };
        reference.send(ToContent::Scroll { x: 0.0, y: away });
        settle(&rrx, tab + 1000, Duration::from_millis(400), Duration::from_millis(200));
        reference.send(ToContent::Scroll { x: 0.0, y: target });
        let fresh = settle(&rrx, tab + 1000, Duration::from_millis(400), Duration::from_millis(200)).expect("reference frame at the target");
        assert_eq!(fresh.scroll.1, target);
        let (got, want) = (present(&frame, (0.0, target)), present(&fresh, (0.0, target)));
        let bad = mismatches(&got, &want);
        assert_eq!(bad, 0, "{kind}: scroll {y} -> {target}: {bad} of {} pixels differ from a fresh paint", want.len());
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
fn fixed_backdrop_filter() {
    // The bar shows the page below it, so it is painted again as the page scrolls.
    run(703, "backdrop", STEPS, false);
}

#[test]
fn many_images_with_a_fixed_button() {
    run(704, "images", STEPS, true);
}

/// A fast scroll grows the painted canvas ahead of it, every frame still
/// equals a fresh paint, and the canvas is back at the resting size (two
/// viewports) once the scroll stops. `back`: the fling runs upwards.
fn fling(tab: u64, kind: &str, back: bool) {
    let html = page(kind);
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &html);
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    settle(&rx, tab, Duration::from_millis(500), Duration::from_millis(300));
    let (rsink, rrx) = self::sink();
    let reference = spawn(tab + 1000, &rsink);
    load(&reference, &html);
    wait_for(&rrx, tab + 1000, Duration::from_secs(30), is_frame).expect("reference frame");
    settle(&rrx, tab + 1000, Duration::from_millis(500), Duration::from_millis(300));
    let rest_h = (VIEW.1 * 2 + 2) as u32;
    let start = if back { 7000.0f32 } else { 0.0 };
    if back {
        h.send(ToContent::Scroll { x: 0.0, y: start });
        settle(&rx, tab, Duration::from_millis(500), Duration::from_millis(300));
    }
    // 200 px every 16 ms: twenty viewports per second.
    let step = if back { -200.0f32 } else { 200.0 };
    let mut y = start;
    for _ in 0..30 {
        y += step;
        h.send(ToContent::Scroll { x: 0.0, y });
        std::thread::sleep(Duration::from_millis(16));
    }
    let mut max_h = 0;
    let mut last = None;
    let mut wait = Duration::from_millis(1500);
    while let Some((_, FromContent::Frame(f))) = wait_for(&rx, tab, wait, is_frame) {
        max_h = max_h.max(f.canvas.height);
        last = Some(f);
        wait = Duration::from_millis(1200);
    }
    let frame = last.expect("frames during and after the fling");
    eprintln!("{kind}: fling to {y}: max canvas {max_h}, final canvas {} stats {:?}", frame.canvas.height, stats(tab));
    assert!(max_h > rest_h as u32 + 20, "{kind}: the canvas grew during the fling ({max_h})");
    assert!(max_h <= (VIEW.1 as f32 * 3.5) as u32 + 2, "{kind}: canvas within 3.5 viewports ({max_h})");
    assert!(frame.canvas.height <= rest_h, "{kind}: canvas back at the resting size ({})", frame.canvas.height);
    assert_eq!(frame.scroll.1, y);
    let away = if back { 0.0 } else { frame.content.1 - VIEW.1 as f32 };
    reference.send(ToContent::Scroll { x: 0.0, y: away });
    settle(&rrx, tab + 1000, Duration::from_millis(400), Duration::from_millis(200));
    reference.send(ToContent::Scroll { x: 0.0, y });
    let fresh = settle(&rrx, tab + 1000, Duration::from_millis(400), Duration::from_millis(200)).expect("reference frame");
    let bad = mismatches(&present(&frame, (0.0, y)), &present(&fresh, (0.0, y)));
    assert_eq!(bad, 0, "{kind}: {bad} pixels differ from a fresh paint after the fling");
}

#[test]
fn fling_down_with_fixed_button() {
    fling(711, "images", false);
}

#[test]
fn fling_up_with_sticky_and_fixed() {
    fling(712, "sticky-and-fixed", true);
}

#[test]
fn scroll_velocity_estimate() {
    use super::super::worker::{ahead_margin, ScrollVelocity};
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    let mut v = ScrollVelocity::default();
    assert_eq!(v.speed(ms(0)), 0.0);
    // 16 px per 16 ms = 1000 px/s, up or down.
    for i in 0..30u64 {
        v.update(ms(16 * i), 16.0 * i as f32);
    }
    let s = v.speed(ms(16 * 29));
    assert!((s - 1000.0).abs() < 60.0, "steady 1000 px/s, got {s}");
    // Updates closer than 4 ms accumulate instead of inflating the estimate.
    v.update(ms(16 * 29 + 1), 16.0 * 29.0 + 1.0);
    assert!((v.speed(ms(16 * 29 + 1)) - s).abs() < 1.0);
    // Scrolling the other way keeps a positive speed.
    let mut up = ScrollVelocity::default();
    for i in 0..30u64 {
        up.update(ms(16 * i), 5000.0 - 32.0 * i as f32);
    }
    assert!((up.speed(ms(16 * 29)) - 2000.0).abs() < 120.0);
    // A stopped scroll has no speed.
    assert_eq!(v.speed(ms(16 * 29 + 400)), 0.0);
    // A long pause then a small move is slow.
    v.update(ms(5000), 500.0);
    assert!(v.speed(ms(5000)) < 100.0);
    // The margin: the resting 0.75 viewport for slow scrolls, growing with
    // speed and paint time, never beyond 2.25.
    assert_eq!(ahead_margin(0.0, 0.15, 800.0), 0.75);
    assert_eq!(ahead_margin(1000.0, 0.15, 800.0), 0.75);
    let m = ahead_margin(3000.0, 0.3, 800.0);
    assert!((m - 2.25).abs() < 1e-3 || (m > 0.75 && m < 2.25));
    assert!((ahead_margin(2000.0, 0.3, 800.0) - 1.5).abs() < 1e-3);
    assert!(ahead_margin(2000.0, 0.6, 800.0) > ahead_margin(2000.0, 0.3, 800.0));
    assert_eq!(ahead_margin(50000.0, 1.0, 800.0), 2.25);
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
    settle(&rx, tab, Duration::from_millis(1500), Duration::from_millis(500));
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
    settle(&rx, tab, Duration::from_millis(500), Duration::from_millis(500));
    let after = stats(tab);
    let (full, partial) = (after.full - before.full, after.partial - before.partial);
    let ms = (after.nanos - before.nanos) as f64 / 1e6;
    eprintln!("BENCH legacy={} steps=190 wall_s={:.2} paints={} full={full} partial={partial} paint_ms_total={ms:.0} paint_ms_mean={:.1}",
        std::env::var_os("RH_LEGACY_SCROLL_PAINT").is_some(), t0.elapsed().as_secs_f64(), full + partial, ms / (full + partial).max(1) as f64);
}
