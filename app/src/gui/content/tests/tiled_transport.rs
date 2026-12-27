//! Tile transport (`RH_TILES=1`): a frame that carries the base layer as
//! tiles shows exactly the pixels the same page's frame with a canvas shows
//! (`RH_TILES_NO_TRANSPORT=1`), while scrolling at whole and fractional
//! device scales, after DOM changes, with fixed boxes and through
//! `present_within`; the window damage and the tile store follow what the
//! frames changed.
use super::tiled_base::{diff, has_pool, present, stats, text_page, Dev, Step, DEV1, DEV2, SCROLLS, SWITCH};
use super::*;
use crate::gui::content::{TileDamage, TileStore};
use rabbithole_engine::gfx::{Canvas, Rect};

fn transport(on: bool) {
    super::super::tiled::set_transport_test_override(Some(on));
}

struct Shot {
    px: Vec<u32>,
    tiled: bool,
    canvas_empty: bool,
    /// Tiles the frame lists, and the frame itself.
    tiles: usize,
    frame: Frame,
}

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

/// Run `html` with the base tiled and the transport `on` or off; the viewport pixels after the load and each step.
fn run(tab: u64, html: &str, dev: Dev, on: bool, steps: &[Step]) -> Vec<Shot> {
    run_tiles(tab, html, dev, true, on, steps)
}

/// [`run`] with the tiled base itself on or off.
fn run_tiles(tab: u64, html: &str, dev: Dev, tiles: bool, on: bool, steps: &[Step]) -> Vec<Shot> {
    rabbithole_engine::tiles::set_test_override(Some(tiles));
    transport(on);
    let (sink, rx) = sink_raw();
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(dev.0, dev.1, dev.2)), sink.clone());
    h.send(ToContent::SetActive(true));
    load(&h, html);
    let first = wait_for(&rx, tab, Duration::from_secs(60), is_frame).and_then(|(_, f)| if let FromContent::Frame(f) = f { Some(f) } else { None }).expect("first frame");
    let mut frame = settle(&h, &rx, tab).unwrap_or(first);
    let mut at = (0.0f32, 0.0f32);
    let shot = |frame: &Frame, at: (f32, f32)| Shot { px: present(frame, at, dev), tiled: frame.tiles.is_some(), canvas_empty: frame.canvas.width == 0, tiles: frame.tiles.as_ref().map_or(0, |t| t.updates.len()), frame: frame.clone() };
    let mut shots = vec![shot(&frame, at)];
    for step in steps {
        send(&h, step, &mut at);
        if let Some(f) = settle(&h, &rx, tab) {
            frame = f;
        }
        shots.push(shot(&frame, at));
    }
    rabbithole_engine::tiles::set_test_override(None);
    super::super::tiled::set_transport_test_override(None);
    shots
}

/// Both transports, the same pixels at every step; the transport run's shots.
fn both(tab: u64, name: &str, html: &str, dev: Dev, steps: &[Step]) -> Vec<Shot> {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let canvas = run(tab, html, dev, false, steps);
    let tiled = run(tab + 1, html, dev, true, steps);
    assert_eq!(canvas.len(), tiled.len());
    for (i, (a, b)) in canvas.iter().zip(&tiled).enumerate() {
        assert!(!a.tiled && a.tiles == 0 && !a.canvas_empty, "{name}: step {i}: the canvas run sent tiles");
        eprintln!("tiled_transport {name} step {i}: {} tiles, tiled {} canvas empty {}", b.tiles, b.tiled, b.canvas_empty);
        assert_eq!(a.px, b.px, "{name} step {i}: {}", diff(&a.px, &b.px, dev.0));
    }
    tiled
}

#[test]
fn tiles_present_the_same_pixels_as_the_canvas_at_scale_one() {
    let shots = both(1300, "scale 1", &text_page(), DEV1, SCROLLS);
    assert!(shots.iter().all(|s| s.tiled && s.canvas_empty && s.tiles >= 6), "some frame was not a tile frame");
    assert!(shots.iter().all(|s| s.frame.tiles.as_ref().unwrap().valid()));
}

#[test]
fn tiles_present_the_same_pixels_as_the_canvas_at_scale_2_625() {
    let shots = both(1310, "scale 2.625", &text_page(), DEV2, SCROLLS);
    assert!(shots.iter().all(|s| s.tiled && s.canvas_empty));
}

#[test]
fn a_dom_change_changes_only_a_few_tiles_and_the_damage_covers_the_pixels() {
    for (tab, dev) in [(1320, DEV1), (1330, DEV2)] {
        let steps = [Step::Eval("document.getElementById('d3').style.background='#c33'"), Step::Eval("document.getElementById('d4').firstChild.textContent='changed'")];
        let shots = both(tab, "dom change", &text_page(), dev, &steps);
        let mut store = TileStore::new();
        let mut damage = TileDamage::default();
        let mut prev: Option<&Shot> = None;
        for (i, s) in shots.iter().enumerate() {
            let d = store.apply(&mut s.frame.tiles.clone().expect("tiles"));
            damage.add(&d);
            let win = damage.take_window((0.0, 0.0), dev.2, (0, 0));
            if let Some(p) = prev {
                assert!(!d.changed.is_empty() && d.changed.len() <= 8, "scale {}: step {i}: {} tiles changed", dev.2, d.changed.len());
                let rects = win.expect("same scroll: damage is known");
                // Every pixel that differs is inside the damage.
                for (n, (a, b)) in p.px.iter().zip(&s.px).enumerate() {
                    if a != b {
                        let (x, y) = ((n as u32 % dev.0) as i32, (n as u32 / dev.0) as i32);
                        assert!(rects.iter().any(|r| x >= r.0 && x < r.2 && y >= r.1 && y < r.3), "scale {}: step {i}: pixel ({x},{y}) changed outside the damage {rects:?}", dev.2);
                    }
                }
            }
            prev = Some(s);
        }
    }
}

#[test]
fn damage_of_frames_the_window_never_drew_is_merged() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    rabbithole_engine::tiles::set_test_override(Some(true));
    transport(true);
    let dev = DEV1;
    let tab = 1340;
    let (sink, rx) = sink_raw();
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(dev.0, dev.1, dev.2)), sink.clone());
    h.send(ToContent::SetActive(true));
    load(&h, &text_page());
    let first = wait_for(&rx, tab, Duration::from_secs(60), is_frame).and_then(|(_, f)| if let FromContent::Frame(f) = f { Some(f) } else { None }).expect("first frame");
    let first = settle(&h, &rx, tab).unwrap_or(first);
    let mut store = TileStore::new();
    let mut damage = TileDamage::default();
    damage.add(&store.apply(&mut first.tiles.clone().unwrap()));
    assert_eq!(damage.take_window((0.0, 0.0), dev.2, (0, 0)), None, "the first show is whole");
    let before = present(&first, (0.0, 0.0), dev);
    // Three changes in different places, each its own frame; the window draws none of them.
    let mut frames = 0;
    let mut last = first.clone();
    for src in ["document.getElementById('d1').style.background='#c33'", "document.getElementById('d5').style.background='#3c3'", "document.getElementById('d2').firstChild.textContent='x'"] {
        h.send(ToContent::Eval(src.into()));
        for f in frames_until(&h, &rx, tab, true) {
            damage.add(&store.apply(&mut f.tiles.clone().unwrap()));
            frames += 1;
            last = f;
        }
    }
    rabbithole_engine::tiles::set_test_override(None);
    super::super::tiled::set_transport_test_override(None);
    assert!(frames >= 3, "{frames} frames");
    let after = present(&last, (0.0, 0.0), dev);
    assert_ne!(before, after);
    let rects = damage.take_window((0.0, 0.0), dev.2, (0, 0)).expect("known damage");
    for (n, (a, b)) in before.iter().zip(&after).enumerate() {
        if a != b {
            let (x, y) = ((n as u32 % dev.0) as i32, (n as u32 / dev.0) as i32);
            assert!(rects.iter().any(|r| x >= r.0 && x < r.2 && y >= r.1 && y < r.3), "pixel ({x},{y}) changed outside the merged damage {rects:?}");
        }
    }
    // Presenting only the damage over the first picture gives the last one.
    let mut win = Canvas::new(dev.0, dev.1);
    win.data.copy_from_slice(&before);
    let mut full = Canvas::new(dev.0, dev.1);
    last.present(&mut full, Rect::new(0.0, 0.0, dev.0 as f32, dev.1 as f32), (0.0, 0.0), dev.2);
    for r in &rects {
        let clip = Rect::new(r.0 as f32, r.1 as f32, (r.2 - r.0) as f32, (r.3 - r.1) as f32);
        last.present_within(&mut win, Rect::new(0.0, 0.0, dev.0 as f32, dev.1 as f32), clip, (0.0, 0.0), dev.2);
    }
    assert_eq!(win.data, full.data, "damage-only presents match a full present");
}

#[test]
fn a_page_with_fixed_content_matches_the_canvas_frames() {
    let html = "<!doctype html><html><body style='margin:0;font:16px sans-serif'><div style='position:fixed;top:0;left:0;width:100%;height:40px;background:#336;color:#fff;z-index:5'>bar</div>\
        <div style='height:5000px;background:linear-gradient(#eee,#9ad);padding-top:60px'>content</div></body></html>";
    let shots = both(1350, "fixed header", html, DEV1, &[Step::Scroll(300.0), Step::Scroll(1500.0), Step::Scroll(10.0)]);
    assert!(shots.iter().all(|s| s.tiled), "a page with a fixed header was not sent as tiles");
    assert!(shots.iter().any(|s| !s.frame.layers.is_empty() || s.frame.tiles.as_ref().is_some_and(|t| t.tree.layers.len() > 1)), "no fixed layer");
}

#[test]
fn present_within_matches_a_canvas_present() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let shots = run(1360, &text_page(), DEV2, true, &[Step::Scroll(777.7)]);
    let f = &shots[1].frame;
    assert!(f.tiles.is_some());
    let flat = f.flattened();
    assert!(flat.tiles.is_none() && flat.canvas.width > 0);
    let area = Rect::new(0.0, 40.0, DEV2.0 as f32, DEV2.1 as f32 - 40.0);
    for (clip, scroll) in [
        (area, (0.0, 777.7)),
        (Rect::new(100.0, 300.0, 400.0, 500.0), (0.0, 777.7)),
        (Rect::new(255.0, 255.0, 2.0, 2.0), (0.0, 800.0)),
        (Rect::new(0.0, 1500.0, 1080.0, 200.0), (0.0, 700.0)),
        (Rect::new(10.5, 20.5, 300.25, 90.5), (0.0, 777.7)),
    ] {
        let (mut a, mut b) = (Canvas::new(DEV2.0, DEV2.1), Canvas::new(DEV2.0, DEV2.1));
        a.data.fill(0x00ab_cdef);
        b.data.fill(0x00ab_cdef);
        f.present_within(&mut a, area, clip, scroll, DEV2.2);
        flat.present_within(&mut b, area, clip, scroll, DEV2.2);
        assert_eq!(a.data, b.data, "clip {clip:?} scroll {scroll:?}: {}", diff(&a.data, &b.data, DEV2.0));
        assert_eq!(f.covers_area(DEV2.0, DEV2.1, area, scroll, DEV2.2), flat.covers_area(DEV2.0, DEV2.1, area, scroll, DEV2.2), "covers {clip:?}");
    }
    assert_eq!(f.missing_px(900.0, 777.7, DEV2.2), flat.missing_px(900.0, 777.7, DEV2.2));
    assert_eq!(f.missing_px(900.0, 5000.0, DEV2.2), flat.missing_px(900.0, 5000.0, DEV2.2));
}

#[test]
fn an_animated_picture_changes_its_own_tiles_only() {
    let html = format!("<!doctype html><html><body style='margin:0'><img width=60 height=40 style='position:absolute;left:0;top:100px' src='{}'><div style='height:3000px'></div></body></html>", super::anim_rects::GIF);
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    rabbithole_engine::tiles::set_test_override(Some(true));
    transport(true);
    let tab = 1370;
    let (sink, rx) = sink_raw();
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(DEV1.0, DEV1.1, DEV1.2)), sink.clone());
    h.send(ToContent::SetActive(true));
    load(&h, &html);
    wait_for(&rx, tab, Duration::from_secs(60), is_frame).expect("first frame");
    let mut store = TileStore::new();
    // The margin's tiles arrive from the background after the first frame (a follow-up frame lists them):
    // not counted. The steps of the picture after that are.
    for f in frames_until(&h, &rx, tab, false) {
        store.apply(&mut f.tiles.expect("a tile frame"));
    }
    let (mut frames, mut changed, mut worst) = (0, 0usize, 0usize);
    while frames < 6 {
        let Some((_, FromContent::Frame(f))) = wait_for(&rx, tab, IDLE_LIMIT, is_frame) else { panic!("the picture stopped after {frames} frames") };
        let t = f.tiles.as_ref().expect("a tile frame");
        assert!(t.valid());
        let d = store.apply(&mut t.clone());
        changed += d.changed.len();
        worst = worst.max(d.changed.len());
        frames += 1;
    }
    rabbithole_engine::tiles::set_test_override(None);
    super::super::tiled::set_transport_test_override(None);
    eprintln!("tiled_transport gif: {frames} frames, {changed} tiles changed, worst {worst}");
    assert!(frames >= 3, "the picture did not animate ({frames} frames)");
    assert!(worst <= 2, "a step of a 60x40 picture changed {worst} tiles");
}

#[test]
fn margin_tiles_rastered_in_the_background_reach_the_tile_store_in_a_follow_up_frame() {
    if !has_pool() {
        return;
    }
    for (tab, dev) in [(1390, DEV1), (1400, DEV2)] {
        let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
        // The pixels of the same page with a canvas, once everything settled.
        let canvas = run(tab, &text_page(), dev, false, &[]);
        rabbithole_engine::tiles::set_test_override(Some(true));
        transport(true);
        let (sink, rx) = sink_raw();
        let h = ContentHandle::spawn(tab + 1, 1, config(ViewSize::new(dev.0, dev.1, dev.2)), sink.clone());
        h.send(ToContent::SetActive(true));
        load(&h, &text_page());
        let first = wait_for(&rx, tab + 1, Duration::from_secs(60), is_frame).and_then(|(_, f)| if let FromContent::Frame(f) = f { Some(f) } else { None }).expect("first frame");
        let last = settle(&h, &rx, tab + 1).unwrap_or_else(|| first.clone());
        rabbithole_engine::tiles::set_test_override(None);
        super::super::tiled::set_transport_test_override(None);
        let (a, b) = (first.tiles.as_ref().expect("first tiles"), last.tiles.as_ref().expect("last tiles"));
        assert!(canvas_empty(&first) && canvas_empty(&last), "scale {}: a frame carried pixels", dev.2);
        assert!(b.updates.len() > a.updates.len(), "scale {}: the margin never reached a frame ({} tiles, then {})", dev.2, a.updates.len(), b.updates.len());
        let mut store = TileStore::new();
        store.apply(&mut a.clone());
        let n = store.apply(&mut b.clone());
        assert!(!n.changed.is_empty(), "scale {}: the follow-up frame changed nothing in the UI store", dev.2);
        assert_eq!(present(&last, (0.0, 0.0), dev), canvas[0].px, "scale {}: {}", dev.2, diff(&present(&last, (0.0, 0.0), dev), &canvas[0].px, dev.0));
    }
}

/// A page whose header is sticky and blurs what scrolls under it (and a fixed button): the base
/// travels as tiles, the header as a small layer. Same pixels as the canvas frames.
fn blurred_header_page() -> String {
    let mut body = String::new();
    for i in 0..120 {
        let (r, g, b) = ((i * 37) % 200 + 30, (i * 71) % 200 + 30, (i * 11) % 200 + 30);
        body.push_str(&format!(
            "<div style='width:300px;height:70px;margin:0 0 6px;padding:4px 10px;background:linear-gradient(rgb({r},{g},{b}),rgb({b},{r},{g}))'>row {i} lorem ipsum dolor</div>"));
    }
    format!("<!doctype html><html><body style='margin:0;font:16px sans-serif'>\
        <header style='position:sticky;top:0;height:56px;z-index:5;background:rgba(255,255,255,.45);backdrop-filter:blur(8px)'>site menu</header>\
        {body}<div style='position:fixed;right:10px;bottom:10px;width:90px;height:40px;background:#0a5;color:#fff'>chat</div></body></html>")
}

#[test]
fn a_sticky_blurred_header_travels_as_tiles_and_a_box_to_filter() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let steps = [Step::Scroll(137.3), Step::Scroll(421.7), Step::Scroll(1000.9), Step::Scroll(1001.5), Step::Scroll(50.5), Step::Scroll(0.0)];
    for (tab, dev) in [(1410, DEV1), (1420, DEV2)] {
        let (canvas, shots) = (run(tab, &blurred_header_page(), dev, false, &steps), run(tab + 1, &blurred_header_page(), dev, true, &steps));
        let header = (56.0 * dev.2).ceil() as usize * dev.0 as usize;
        for (i, (a, s)) in canvas.iter().zip(&shots).enumerate() {
            assert!(!a.tiled && s.tiled && s.canvas_empty, "scale {}: step {i}: the frame carried a canvas, not tiles", dev.2);
            assert!(s.frame.layers.is_empty(), "scale {}: step {i}: the header came as bands", dev.2);
            let live = s.frame.tiles.as_ref().unwrap().tree.layers.iter().filter(|l| l.backdrop.is_some()).count();
            assert_eq!(live, 1, "scale {}: step {i}: the header is filtered where the frame is shown", dev.2);
            assert_eq!(a.px[header..], s.px[header..], "scale {}: step {i}: {}", dev.2, diff(&a.px, &s.px, dev.0));
            // (Two blurs of their own: near, not equal.)
            let far = a.px.iter().zip(&s.px).flat_map(|(p, q)| [0, 8, 16].map(|k| (p >> k & 255).abs_diff(q >> k & 255))).max().unwrap();
            assert!(far <= 16, "scale {}: step {i}: {far} levels: {}", dev.2, diff(&a.px, &s.px, dev.0));
        }
    }
}

fn canvas_empty(f: &Frame) -> bool {
    f.canvas.width == 0
}

/// Rows of colour with an in-flow glass card (`backdrop-filter`, not sticky or
/// fixed) and a box with 3D transforms: neither keeps the page from tiling.
fn glass_and_3d_page() -> String {
    let mut body = String::new();
    for i in 0..60 {
        let (r, g, b) = ((i * 37) % 200 + 30, (i * 71) % 200 + 30, (i * 11) % 200 + 30);
        body.push_str(&format!(
            "<div style='width:300px;height:64px;margin:0 0 6px;padding:4px 10px;background:linear-gradient(90deg,rgb({r},{g},{b}),rgb({b},{r},{g}))'>row {i} lorem ipsum dolor</div>"));
    }
    format!("<!doctype html><html><body style='margin:0;font:16px sans-serif'>\
        <div style='position:relative;width:300px'>{body}\
        <div style='position:absolute;left:20px;top:150px;width:200px;height:90px;border-radius:12px;background:rgba(255,255,255,.35);backdrop-filter:blur(10px) saturate(1.4)'>glass card</div>\
        <div style='position:absolute;left:60px;top:420px;width:160px;height:80px;background:#e83;transform:translate3d(14px,9px,30px)'>translate3d</div>\
        <div style='position:absolute;left:30px;top:620px;width:200px;height:90px;background:#38e;color:#fff;transform:perspective(500px) rotateX(35deg) rotateY(-12deg)'>perspective</div>\
        </div></body></html>")
}

#[test]
fn a_page_with_a_glass_card_and_3d_transforms_is_tiled_and_shows_the_untiled_pixels() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let steps = [Step::Scroll(120.5), Step::Scroll(380.0), Step::Scroll(600.7), Step::Scroll(0.0)];
    for (tab, dev) in [(1510, DEV1), (1520, DEV2)] {
        let html = glass_and_3d_page();
        let whole = run_tiles(tab, &html, dev, false, false, &steps);
        let canvas = run_tiles(tab + 1, &html, dev, true, false, &steps);
        let tiled = run_tiles(tab + 2, &html, dev, true, true, &steps);
        for (i, ((a, b), c)) in whole.iter().zip(&canvas).zip(&tiled).enumerate() {
            assert!(!a.tiled, "scale {}: step {i}: the untiled run sent tiles", dev.2);
            assert!(c.tiled && c.canvas_empty, "scale {}: step {i}: the page was not carried as tiles", dev.2);
            assert_eq!(b.px, c.px, "scale {}: step {i}: tile transport vs tiled canvas: {}", dev.2, diff(&b.px, &c.px, dev.0));
            if i == steps.len() {
                // Back at the top the untiled path has drifted by one level in the blurred card (it
                // reuses rows it shifted); the tiles show exactly what a fresh load shows.
                assert_eq!(c.px, tiled[0].px, "scale {}: back at the top the tiles differ from the first frame", dev.2);
            } else {
                assert_eq!(a.px, b.px, "scale {}: step {i}: tiled base vs whole: {}", dev.2, diff(&a.px, &b.px, dev.0));
                assert_eq!(a.px, c.px, "scale {}: step {i}: tile transport vs whole: {}", dev.2, diff(&a.px, &c.px, dev.0));
            }
        }
    }
}
