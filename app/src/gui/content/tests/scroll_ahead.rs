//! Velocity-aware margins: the painted margin ahead of a scroll grows with the speed (to a cap),
//! a page at rest gets the margin on both sides, and `RH_TILES_NO_AHEAD=1` restores the fixed
//! margins (0.75 ahead and 0.25 behind a scroll, 0.5 each way at rest).
use super::super::worker::{ahead_target_vh, max_ahead_vh};
use super::tiled_base::{stats, SWITCH};
use super::*;

#[test]
fn the_margin_ahead_grows_with_the_speed_up_to_the_cap() {
    let vh = 800.0;
    let max = 2.0;
    // At rest or slowly: the base margin.
    assert_eq!(ahead_target_vh(0.0, vh, max), 0.75);
    assert_eq!(ahead_target_vh(100.0, vh, max), 0.75);
    // A drag at 1500 px/s: 0.75 + 1500 * 0.4 / 800 = 1.5.
    assert_eq!(ahead_target_vh(1500.0, vh, max), 1.5);
    // Direction does not matter, a fling never asks for more than the cap.
    assert_eq!(ahead_target_vh(-1500.0, vh, max), 1.5);
    assert_eq!(ahead_target_vh(8000.0, vh, max), 2.0);
    assert_eq!(ahead_target_vh(8000.0, vh, 1.5), 1.5);
    // Quantized to quarters of a viewport and never below the base.
    for v in (0..8000).step_by(137) {
        let a = ahead_target_vh(v as f32, vh, max);
        assert!((0.75..=2.0).contains(&a) && (a * 4.0).fract() == 0.0, "{v}: {a}");
    }
    // Monotonic in the speed.
    let mut last = 0.0;
    for v in (0..8000).step_by(50) {
        let a = ahead_target_vh(v as f32, vh, max);
        assert!(a >= last);
        last = a;
    }
}

#[test]
fn a_fling_that_ends_soon_does_not_paint_past_its_end() {
    // 1000 px/s glides about 1000 * 0.58 = 580 px (0.73 vh of 800): the end is covered by the base
    // margin plus half a viewport, so the speed term (0.75 + 0.5 = 1.25 vh) is cut to 1.25 at most.
    let vh = 800.0;
    let a = ahead_target_vh(1000.0, vh, 2.0);
    assert!(a <= 0.73 + 0.5 + 0.25, "{a}");
    // Slow scrolls end sooner than the lookahead says: never more than the base margin.
    assert_eq!(ahead_target_vh(250.0, vh, 2.0), 0.75);
}

#[test]
fn the_cap_follows_the_memory_of_the_device() {
    let m = max_ahead_vh();
    assert!(m == 2.0 || m == 1.5, "{m}");
    if !cfg!(target_os = "android") {
        assert_eq!(m, 2.0);
    }
}

/// Scroll a tall page at `speed` px/s with up to `n` messages and return
/// (largest painted margin ahead of any frame, margin behind the viewport in the last frame painted, once the scroll has ended and settled).
fn run(tab: u64, no_ahead: bool, speed: f32, n: usize) -> (f32, f32) {
    let (margins, behind) = run_page(tab, no_ahead, speed, n, "");
    (margins.into_iter().fold(0.0, f32::max), behind)
}

/// [`run`] on a page with `extra` markup, with the margin ahead of every frame of the scroll.
/// Each message says where a finger of that speed is by then: a machine that sleeps longer than the
/// 8 ms between them gets fewer messages a second, not a slower scroll.
fn run_page(tab: u64, no_ahead: bool, speed: f32, n: usize, extra: &str) -> (Vec<f32>, f32) {
    let _g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    rabbithole_engine::tiles::set_test_override(Some(true));
    if no_ahead {
        super::super::worker::NO_AHEAD_TABS.lock().unwrap().push(tab);
    }
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    let html = format!("<html><body style='margin:0'><div style='height:30000px;background:repeating-linear-gradient(#eef,#eef 40px,#fed 40px,#fed 80px)'>tall</div>{extra}</body></html>");
    load(&h, &html);
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    // (A page with `extra` animates for ever.)
    frames_until(&h, &rx, tab, extra.is_empty());
    let vh = 600.0;
    let top = 2000.0;
    let mut y = top;
    h.send(ToContent::Scroll { x: 0.0, y });
    let start = Instant::now();
    let mut margins = Vec::new();
    let mut last_y = f32::NAN;
    let before = stats(tab);
    for _ in 0..n {
        std::thread::sleep(Duration::from_millis(8));
        let at = top + speed * start.elapsed().as_secs_f32();
        if at > 27_000.0 {
            break; // the page ends: a slow machine has sent fewer messages by then
        }
        y = at;
        h.send(ToContent::Scroll { x: 0.0, y });
        while let Some((_, FromContent::Frame(f))) = wait_for(&rx, tab, Duration::from_millis(1), is_frame) {
            margins.push(f.covered().bottom() - (f.scroll.1 + vh));
            last_y = f.covered().y;
        }
    }
    let after = stats(tab);
    let (frames, best) = (margins.len(), margins.iter().copied().fold(0.0f32, f32::max));
    eprintln!("scroll_ahead tab {tab} no_ahead={no_ahead} {speed} px/s, up to {n} messages in {:?}: frames {frames}, paints full {} part {}, tiles arrived {} sync {}, best margin ahead {best}", start.elapsed(), after.full - before.full, after.partial - before.partial, after.tiles_arrived - before.tiles_arrived, after.tiles_sync - before.tiles_sync);
    // The scroll has ended: after a pause the margins of a page at rest are painted.
    // (A page whose painted margin is enough paints nothing more: the last frame stays.)
    if let Some(f) = frames_until(&h, &rx, tab, extra.is_empty()).pop() {
        last_y = f.covered().y;
    }
    (margins, y - last_y)
}

#[test]
fn a_fast_scroll_paints_more_ahead_than_a_slow_one_and_a_page_at_rest_gets_margin_behind() {
    if !rabbithole_engine::tiles::feature("AHEAD") {
        return; // run with the kill switch: the fixed margins are tested below
    }
    // (Slow enough for the base margin: from about 260 px/s on, a viewport of 600 px gets more.)
    let (slow_ahead, _) = run(31_001, false, 150.0, 120);
    let (fast_ahead, behind) = run(31_002, false, 3000.0, 40);
    // 3000 px/s: the cap (2 viewports of 600 px, 1.5 on a small device), against 0.75 for a crawl.
    assert!(slow_ahead > 0.0, "no frame of the slow scroll");
    assert!(slow_ahead <= 600.0 * 0.75 + 260.0, "slow scroll painted {slow_ahead} ahead");
    assert!(fast_ahead >= 600.0 * 1.25, "fast scroll painted only {fast_ahead} ahead");
    // At rest the margin behind is the base margin again (0.75 viewports), not the 0.25 of a scroll.
    assert!(behind >= 600.0 * 0.675 - 2.0, "{behind} painted behind after the scroll ended");
}

#[test]
fn the_kill_switch_restores_the_fixed_margins() {
    let (ahead, _) = run(31_003, true, 3000.0, 40);
    // 0.75 viewports ahead of the scroll (and a tile of alignment), as before.
    assert!(ahead <= 600.0 * 0.75 + 260.0, "{ahead}");
}

#[test]
fn a_fling_past_an_animation_has_its_margin_rastered_on_the_way() {
    if !rabbithole_engine::tiles::feature("AHEAD") || rabbithole_engine::layout::paint::pool::RasterPool::global().threads() == 0 || !rabbithole_engine::tiles::feature("PREPAINT") || !rabbithole_engine::tiles::feature("POOL") {
        return;
    }
    let _g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    rabbithole_engine::tiles::set_test_override(Some(true));
    let tab = 31_004;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    // A canvas that draws at every frame, at the top of a tall page: once scrolled past, its
    // changes lie outside the painted window and must not count against the margin.
    let html = "<html><body style='margin:0'><canvas id=c width=800 height=500></canvas>
<div style='height:30000px;background:repeating-linear-gradient(#eef,#eef 40px,#fed 40px,#fed 80px)'>tall</div>
<script>const c=document.getElementById('c').getContext('2d');let t=0;(function f(){t++;c.fillStyle='hsl('+t%360+',80%,50%)';c.fillRect(0,0,800,500);requestAnimationFrame(f)})();</script></body></html>";
    load(&h, html);
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    std::thread::sleep(Duration::from_millis(600));
    let mut y = 4000.0;
    h.send(ToContent::Scroll { x: 0.0, y });
    std::thread::sleep(Duration::from_millis(400));
    while rx.try_recv().is_ok() {}
    let before = stats(tab);
    for _ in 0..60 {
        y += 16.0;
        h.send(ToContent::Scroll { x: 0.0, y });
        std::thread::sleep(Duration::from_millis(16));
        while rx.try_recv().is_ok() {}
    }
    let after = stats(tab);
    let (arrived, paints) = (after.tiles_arrived - before.tiles_arrived, after.tiled_paints - before.tiled_paints);
    assert!(paints > 0 && arrived > 0, "{arrived} margin tiles came from the background in {paints} paints");
}

#[test]
fn a_fast_scroll_is_known_as_fast_while_each_turn_of_the_page_is_long() {
    if !rabbithole_engine::tiles::feature("AHEAD") {
        return;
    }
    // Every frame of the page takes 170 ms of script, so the scroll messages of a fling (about 8 ms apart)
    // are read in bursts. The margin ahead must still follow the speed.
    let busy = "<script>(function f(){const t=performance.now();while(performance.now()-t<170);requestAnimationFrame(f)})();</script>";
    let (margins, _) = run_page(31_005, false, 2000.0, 150, busy);
    // (The first frames come before there is a speed to go by.)
    let wide = margins.iter().skip(2).filter(|&&m| m >= 600.0 * 1.25).count();
    assert!(margins.len() > 3 && 2 * wide > margins.len() - 2, "2000 px/s: {wide} frames with a wide margin ahead of {margins:?}");
}
