//! The tiled base layer (`RH_TILES`): the frames a tab paints with the
//! switch on show the same pixels as the frames it paints with the switch
//! off, at whole and fractional device scales, while scrolling by fractional
//! amounts and after DOM changes; a small change rasters only the tiles it
//! touches; pages a tile cannot draw alone are painted whole.
use super::*;
use rabbithole_engine::gfx::Canvas;
use std::sync::Mutex as StdMutex;

/// The switch is process-wide: scenarios that flip it take turns.
pub(super) static SWITCH: StdMutex<()> = StdMutex::new(());

/// Device size and scale of a view.
pub(super) type Dev = (u32, u32, f32);
pub(super) const DEV1: Dev = (800, 600, 1.0);
pub(super) const DEV2: Dev = (1080, 1800, 2.625);

#[derive(Clone, Copy)]
pub(super) enum Step {
    Scroll(f32),
    Eval(&'static str),
    /// All of these, one after the other without waiting for a frame in between.
    Burst(&'static [Step]),
}

struct Shot {
    px: Vec<u32>,
    /// Paint statistics since the step before.
    rastered: u64,
    reused: u64,
    full: u64,
    partial: u64,
    tiled: u64,
    /// Tiles rastered before a frame went out, and tiles taken in from the background.
    sync: u64,
    arrived: u64,
    index_builds: u64,
}

pub(super) fn stats(tab: u64) -> super::super::worker::PaintStats {
    super::super::worker::TEST_PAINT_STATS.lock().unwrap().iter().find(|e| e.0 == tab).map(|e| e.1).unwrap_or_default()
}

pub(super) fn present(f: &Frame, scroll: (f32, f32), dev: Dev) -> Vec<u32> {
    let mut dst = Canvas::new(dev.0, dev.1);
    f.present(&mut dst, rabbithole_engine::gfx::Rect::new(0.0, 0.0, dev.0 as f32, dev.1 as f32), scroll, dev.2);
    dst.data
}

pub(super) fn diff(a: &[u32], b: &[u32], w: u32) -> String {
    let bad: Vec<usize> = a.iter().zip(b).enumerate().filter(|(_, (p, q))| p != q).map(|(i, _)| i).collect();
    let first = bad.first().map(|&i| (i as u32 % w, i as u32 / w, a[i], b[i]));
    format!("{} pixels differ, first at {first:x?}", bad.len())
}

/// Run `html` with the tiles switch `on` and take the viewport pixels after the page loads and after each step.
fn run(tab: u64, html: &str, dev: Dev, on: bool, steps: &[Step]) -> Vec<Shot> {
    rabbithole_engine::tiles::set_test_override(Some(on));
    let (sink, rx) = sink();
    let view = ViewSize::new(dev.0, dev.1, dev.2);
    let h = ContentHandle::spawn(tab, 1, config(view), sink.clone());
    h.send(ToContent::SetActive(true));
    load(&h, html);
    let first = wait_for(&rx, tab, Duration::from_secs(60), is_frame).and_then(|(_, f)| if let FromContent::Frame(f) = f { Some(f) } else { None }).expect("first frame");
    let mut frame = settle(&h, &rx, tab).or(Some(first));
    let mut before = super::super::worker::PaintStats::default();
    let mut at = (0.0f32, 0.0f32);
    let mut shots = Vec::new();
    let mut take = |frame: &Option<Frame>, at: (f32, f32), before: &mut super::super::worker::PaintStats| {
        let now = stats(tab);
        let f = frame.as_ref().expect("a frame");
        let shot = Shot {
            px: present(f, at, dev),
            rastered: now.tiles_rastered - before.tiles_rastered,
            reused: now.tiles_reused - before.tiles_reused,
            full: now.full - before.full,
            partial: now.partial - before.partial,
            tiled: now.tiled_paints - before.tiled_paints,
            sync: now.tiles_sync - before.tiles_sync,
            arrived: now.tiles_arrived - before.tiles_arrived,
            index_builds: now.index_builds - before.index_builds,
        };
        *before = now;
        shot
    };
    shots.push(take(&frame, at, &mut before));
    fn send(h: &ContentHandle, step: &Step, at: &mut (f32, f32)) {
        match *step {
            Step::Scroll(y) => {
                h.send(ToContent::Scroll { x: 0.0, y });
                *at = (0.0, y);
            }
            Step::Eval(src) => h.send(ToContent::Eval(src.into())),
            Step::Burst(all) => all.iter().for_each(|s| send(h, s, at)),
        }
    }
    for step in steps {
        send(&h, step, &mut at);
        if let Some(f) = settle(&h, &rx, tab) {
            frame = Some(f);
        }
        // An existing frame can service a scroll within its overscan; a jump
        // beyond it must have brought a frame that reaches the new view.
        let area = rabbithole_engine::gfx::Rect::new(0.0, 0.0, dev.0 as f32, dev.1 as f32);
        if matches!(step, Step::Scroll(_)) {
            assert!(frame.as_ref().is_some_and(|f| f.covers_area(dev.0, dev.1, area, at, dev.2)), "no frame for scroll {at:?}");
        }
        shots.push(take(&frame, at, &mut before));
    }
    rabbithole_engine::tiles::set_test_override(None);
    shots
}

/// Both modes, the same pixels at every step. Returns the shots of the tiled run.
fn both(tab: u64, name: &str, html: &str, dev: Dev, steps: &[Step]) -> Vec<Shot> {
    // Whole device scales: the same pixels. A fractional scale allows the
    // one-level differences the untiled paint's own float origin makes (its
    // canvas starts at a non-integral device row; the tiles' grid is exact).
    let tolerance = if dev.2.fract() == 0.0 { (0, 0) } else { (1u32, dev.0 as usize * dev.1 as usize / 500) };
    both_within(tab, name, html, dev, steps, tolerance)
}

fn both_within(tab: u64, name: &str, html: &str, dev: Dev, steps: &[Step], tolerance: (u32, usize)) -> Vec<Shot> {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let off = run(tab, html, dev, false, steps);
    let on = run(tab + 1, html, dev, true, steps);
    assert_eq!(off.len(), on.len());
    for (i, (a, b)) in off.iter().zip(&on).enumerate() {
        eprintln!("tiled_base {name} step {i}: tiles rastered {} reused {} (full {} partial {} tiled {}); untiled full {} partial {}", b.rastered, b.reused, b.full, b.partial, b.tiled, a.full, a.partial);
        assert_eq!(a.tiled, 0, "{name}: step {i}: the untiled run painted tiles");
        let bad = a.px.iter().zip(&b.px).filter(|(p, q)| p != q).count();
        let delta = a.px.iter().zip(&b.px).map(|(p, q)| (0..3).map(|k| ((p >> (8 * k)) & 255).abs_diff((q >> (8 * k)) & 255)).max().unwrap_or(0)).max().unwrap_or(0);
        if bad > 0 { eprintln!("tiled_base {name} step {i}: {}; largest channel delta {delta}", diff(&a.px, &b.px, dev.0)); }
        assert!(delta <= tolerance.0 && bad <= tolerance.1, "{name} step {i}: {}; largest channel delta {delta}", diff(&a.px, &b.px, dev.0));
    }
    on
}

pub(super) fn text_page() -> String {
    let mut body = String::new();
    for i in 0..120 {
        let (r, g, b) = ((i * 37) % 200 + 30, (i * 71) % 200 + 30, (i * 11) % 200 + 30);
        body.push_str(&format!(
            "<div id=d{i} style='position:relative;width:200px;height:70px;margin:0 0 6px;padding:4px 10px;background:linear-gradient(rgb({r},{g},{b}),rgb({b},{r},{g}));border-radius:{}px;box-shadow:0 2px 6px rgba(0,0,0,.3)'>\
             <p style='margin:0;letter-spacing:.2px'>row {i} lorem ipsum dolor</p><span style='position:absolute;left:{}px;top:{}px;color:#036'>abs {i}</span></div>",
            (i % 4) * 3, 33.3 + (i % 5) as f32 * 20.7, 17.4 + (i % 3) as f32 * 9.1));
    }
    format!("<!doctype html><html><body style='margin:0;font:15px sans-serif'>{body}</body></html>")
}

pub(super) const SCROLLS: &[Step] = &[
    Step::Scroll(137.3), Step::Scroll(421.7), Step::Scroll(1000.9), Step::Scroll(2500.1), Step::Scroll(2400.4),
    Step::Scroll(50.5), Step::Scroll(4000.0), Step::Scroll(3999.0), Step::Scroll(0.0),
];

#[test]
fn the_first_paint_and_fractional_scrolls_match_untiled_at_scale_one() {
    let on = both(1100, "scale 1", &text_page(), DEV1, SCROLLS);
    assert!(on.iter().map(|s| s.tiled).sum::<u64>() > 0, "the tiled path never ran");
    assert!(on[0].rastered >= 6, "the first paint rastered {} tiles", on[0].rastered);
}

#[test]
fn the_first_paint_and_fractional_scrolls_match_untiled_at_scale_2_625() {
    let on = both(1110, "scale 2.625", &text_page(), DEV2, SCROLLS);
    assert!(on.iter().map(|s| s.tiled).sum::<u64>() > 0, "the tiled path never ran");
    // Whole screens at a time never repaint the whole canvas: moves within
    // reach of the canvas (the 2400 -> 2500 and 4000 -> 3999 steps) are partial.
    assert!(on.iter().skip(1).map(|s| s.partial).sum::<u64>() > 0, "no partial paint");
}

#[test]
fn a_small_dom_change_rasters_only_the_tiles_it_touches() {
    for (tab, dev) in [(1120, DEV1), (1130, DEV2)] {
        let on = both(tab, "dom change", &text_page(), dev, &[
            Step::Eval("document.getElementById('d3').style.background='#c33'"),
            Step::Eval("document.getElementById('d4').firstChild.textContent='changed'"),
        ]);
        let total = on[0].rastered;
        for (i, s) in on.iter().enumerate().skip(1) {
            assert!(s.rastered >= 1 && s.rastered <= 8, "scale {}: step {i}: {} tiles rastered of {total}", dev.2, s.rastered);
            assert!(s.reused >= 2 * s.rastered, "scale {}: step {i}: only {} tiles reused of {total} rastered at load", dev.2, s.reused);
            assert_eq!(s.full, 0, "step {i} painted fully");
        }
    }
}

#[test]
fn an_animated_picture_rasters_only_its_own_tiles() {
    let html = format!("<!doctype html><html><body style='margin:0'><img width=60 height=40 style='position:absolute;left:0;top:100px' src='{}'><div style='height:3000px'></div></body></html>", super::anim_rects::GIF);
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    rabbithole_engine::tiles::set_test_override(Some(true));
    let tab = 1140;
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(DEV1.0, DEV1.1, DEV1.2)), sink.clone());
    h.send(ToContent::SetActive(true));
    load(&h, &html);
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    // (The picture keeps frames coming: wait for the background's tiles, then for a few steps.)
    frames_until(&h, &rx, tab, false);
    let before = stats(tab);
    for step in 0..3 {
        wait_for(&rx, tab, IDLE_LIMIT, is_frame).unwrap_or_else(|| panic!("the picture stopped after {step} steps"));
    }
    let after = stats(tab);
    rabbithole_engine::tiles::set_test_override(None);
    let paints = after.partial - before.partial;
    let rastered = after.tiles_rastered - before.tiles_rastered;
    eprintln!("tiled_base gif: {paints} partial paints, {rastered} tiles rastered, {} full", after.full - before.full);
    assert!(paints >= 2, "the picture did not animate ({paints} paints)");
    assert!(rastered <= paints, "{rastered} tiles for {paints} steps of a 60x40 picture (one tile each)");
    assert_eq!(after.index_builds, before.index_builds, "a step of the picture built the item index again");
    assert_eq!(after.tiles_sync, before.tiles_sync + rastered, "a step rastered tiles in the background");
    assert_eq!(after.full, before.full, "a step painted the whole canvas");
}

#[test]
fn a_page_with_a_backdrop_filter_is_tiled_and_matches_untiled() {
    let html = "<!doctype html><html><body style='margin:0;font:16px sans-serif'><div style='height:400px;background:linear-gradient(#f80,#08f)'>behind</div>\
        <div style='position:relative;top:-200px;height:120px;backdrop-filter:blur(5px);background:rgba(255,255,255,.3)'>glass</div><div style='height:3000px'></div></body></html>";
    let on = both(1150, "backdrop", html, DEV1, &[Step::Scroll(100.0), Step::Scroll(900.0)]);
    assert!(on.iter().map(|s| s.tiled).sum::<u64>() > 0, "a page with an in-flow backdrop filter was not tiled");
}

#[test]
fn a_page_with_fixed_content_inside_a_clip_matches_untiled() {
    // A fixed box inside a clip: whichever way the layer plan takes the page,
    // the frames must not change with the switch.
    let html = "<!doctype html><html><body style='margin:0;font:16px sans-serif'><div style='overflow:hidden'><div style='position:fixed;top:0;left:0;width:100%;height:40px;background:#336;color:#fff'>bar</div>\
        <div style='height:5000px;background:linear-gradient(#eee,#9ad)'>content</div></div></body></html>";
    both(1160, "nested fixed", html, DEV1, &[Step::Scroll(300.0), Step::Scroll(1500.0), Step::Scroll(10.0)]);
}

/// Is the margin left to the background? (Needs pool threads, and neither switch that turns that off.)
pub(super) fn has_pool() -> bool {
    rabbithole_engine::layout::paint::pool::RasterPool::global().threads() > 0 && !std::env::var("RH_TILES_NO_PREPAINT").is_ok_and(|v| v == "1") && !std::env::var("RH_TILES_NO_POOL").is_ok_and(|v| v == "1")
}

#[test]
fn the_margin_is_prepainted_in_the_background_and_a_scroll_into_it_rasters_nothing_first() {
    for (tab, dev) in [(1170, DEV1), (1180, DEV2)] {
        // (A page at its top is painted 1.5 viewports down at load: the first scrolls need no paint. 600 css px
        // takes the viewport to 1200 and asks for the next margin, which then comes from the background.
        // 704 is a whole number of device rows at scale 2.625: the same pixels whichever canvas shows them.)
        let on = both(tab, "prepaint", &text_page(), dev, &[Step::Scroll(600.0), Step::Scroll(704.0)]);
        // The paints of a step (the frame and the follow-ups that take the margin in).
        if has_pool() {
            assert!(on[0].arrived > 0, "scale {}: no tile came from the background at load", dev.2);
            assert!(on[0].sync < on[0].rastered, "scale {}: all {} tiles were rastered before the first frame", dev.2, on[0].rastered);
            // The viewport moved within the canvas (the first move may need no paint at all): its tiles were all there.
            // (At a fractional scale the canvas changes height with the scroll direction and is made anew: not tested here.)
            if dev.2.fract() != 0.0 {
                continue;
            }
            let (sync, arrived) = (on[1].sync + on[2].sync, on[1].arrived + on[2].arrived);
            assert_eq!(sync, 0, "scale {}: a scroll within the prepainted rows rastered {sync} tiles first", dev.2);
            assert!(arrived > 0, "scale {}: nothing was prepainted ahead of the scroll", dev.2);
        }
    }
}

#[test]
fn a_change_of_the_page_while_the_background_rasters_never_shows_old_pixels() {
    const BURST: &[Step] = &[
        Step::Scroll(3000.0),
        Step::Eval("for (const d of document.querySelectorAll('div')) d.style.background='#2a9d8f'"),
        Step::Scroll(200.0),
        Step::Eval("for (const d of document.querySelectorAll('p')) d.textContent='again'"),
    ];
    for (tab, dev) in [(1190, DEV1), (1200, DEV2)] {
        both(tab, "change during prepaint", &text_page(), dev, &[Step::Burst(BURST), Step::Scroll(1500.0), Step::Burst(BURST), Step::Scroll(0.0)]);
    }
}

/// 1500 and 900 CSS px are half a device pixel at 2.625: whichever row a
/// canvas starts on, the same page row is shown.
#[test]
fn the_row_shown_does_not_depend_on_where_the_canvas_starts() {
    let s = 2.625;
    for scroll in [900.0, 1500.0, 700.0] {
        let shown = (scroll * s as f32).round();
        for row in 0..4000 {
            let offset = super::super::frame::canvas_offset(row as f32 / s, scroll, s);
            assert_eq!(row as f32 - offset, shown, "canvas from row {row} at scroll {scroll}");
        }
    }
}
