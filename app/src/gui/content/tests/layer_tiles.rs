//! The tiled fixed, sticky and scrolling layers (`RH_TILES=1`, off with
//! `RH_TILES_NO_LAYERS=1`): a page shows the same pixels with its layers as
//! `PageLayer` bands, as tiles composited into a canvas and as tiles on the
//! wire; a change inside a whole-page fixed wrapper rasters only the tiles it
//! touches; a stuck sticky box is not rastered again as the page scrolls.
use super::tiled_base::{diff, present, stats, Dev, Step, DEV1, DEV2, SWITCH};
use super::*;
use crate::gui::content::tiles::TileLayerKind;
use rabbithole_engine::gfx::{Canvas, Rect};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Mode {
    /// Layers as `PageLayer` bands over a tiled base.
    Bands,
    /// Layers as tiles, composited into bands for the frame.
    Compose,
    /// Layers as tiles on the wire.
    Wire,
}

pub(super) struct Shot {
    pub px: Vec<u32>,
    pub frame: Frame,
    /// Tiles of layers rastered, and paints that showed tiled layers, since the step before.
    pub layer_tiles: u64,
    pub layer_paints: u64,
    pub layer_rasters: u64,
    /// Fixed layers patched, and device pixels fixed layers rastered, since the step before.
    pub layer_patches: u64,
    pub layer_raster_area: u64,
}

fn run(tab: u64, html: &str, dev: Dev, mode: Mode, steps: &[Step]) -> Vec<Shot> {
    run_with(tab, html, dev, mode, steps, None)
}

/// [`run`] with the tiled scrollers forced on or off (`None`: as the environment says).
pub(super) fn run_with(tab: u64, html: &str, dev: Dev, mode: Mode, steps: &[Step], scrollers: Option<bool>) -> Vec<Shot> {
    rabbithole_engine::tiles::set_test_override(Some(true));
    super::super::tiled_layers::set_layers_test_override(Some(mode != Mode::Bands));
    super::super::tiled_layers::set_scrollers_test_override(scrollers);
    super::super::tiled::set_transport_test_override(Some(mode == Mode::Wire));
    let (sink, rx) = sink_raw();
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(dev.0, dev.1, dev.2)), sink.clone());
    h.send(ToContent::SetActive(true));
    load(&h, html);
    let first = wait_for(&rx, tab, Duration::from_secs(60), is_frame).and_then(|(_, f)| if let FromContent::Frame(f) = f { Some(f) } else { None }).expect("first frame");
    let mut frame = settle(&h, &rx, tab).unwrap_or(first);
    let mut at = (0.0f32, 0.0f32);
    let mut before = super::super::worker::PaintStats::default();
    let mut shot = |frame: &Frame, at: (f32, f32)| {
        let now = stats(tab);
        // (The viewport of the frame, not the scroll the steps last set: a step that scrolls the page by script
        // leaves `at` behind, and the part of the canvas it then shows depends on the margins.)
        let _ = at;
        let s = Shot { px: present(frame, frame.scroll, dev), frame: frame.clone(), layer_tiles: now.layer_tiles_rastered - before.layer_tiles_rastered, layer_paints: now.tiled_layer_paints - before.tiled_layer_paints, layer_rasters: now.layer_rasters - before.layer_rasters, layer_patches: now.layer_patches - before.layer_patches, layer_raster_area: now.layer_raster_area - before.layer_raster_area };
        before = now;
        s
    };
    let mut shots = vec![shot(&frame, at)];
    for step in steps {
        match *step {
            Step::Scroll(y) => {
                h.send(ToContent::Scroll { x: 0.0, y });
                at = (0.0, y);
            }
            // `@touch:dy`: the scroll container under (100, 200) CSS px scrolls by dy CSS px.
            Step::Eval(src) if src.starts_with("@touch:") => {
                let dy: f32 = src["@touch:".len()..].parse().expect("a number");
                h.send(ToContent::TouchScroll { x: 100.0, y: 200.0, dx: 0.0, dy });
            }
            Step::Eval(src) => h.send(ToContent::Eval(src.into())),
            Step::Burst(_) => unreachable!("not used here"),
        }
        if let Some(f) = settle(&h, &rx, tab) {
            frame = f;
        }
        shots.push(shot(&frame, at));
    }
    rabbithole_engine::tiles::set_test_override(None);
    super::super::tiled_layers::set_layers_test_override(None);
    super::super::tiled_layers::set_scrollers_test_override(None);
    super::super::tiled::set_transport_test_override(None);
    shots
}

/// The same pixels at every step in the three modes. Returns the shots of the wire run.
fn all_modes(tab: u64, name: &str, html: &str, dev: Dev, steps: &[Step]) -> Vec<Shot> {
    all_modes_with(tab, name, html, dev, steps, None, 0)
}

/// The largest difference of one channel between two pixel rows, and how many pixels differ.
pub(super) fn max_delta(a: &[u32], b: &[u32]) -> (u32, usize) {
    let (mut m, mut n) = (0u32, 0usize);
    for (p, q) in a.iter().zip(b) {
        if p != q {
            n += 1;
            for sh in [0, 8, 16] {
                m = m.max(((p >> sh) & 255).abs_diff((q >> sh) & 255));
            }
        }
    }
    (m, n)
}

/// [`all_modes`] with the scrollers forced and a channel difference of up to `tol` accepted
/// (a layer composited over what is below rounds once more than a raster over it).
pub(super) fn all_modes_with(tab: u64, name: &str, html: &str, dev: Dev, steps: &[Step], scrollers: Option<bool>, tol: u32) -> Vec<Shot> {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let bands = run_with(tab, html, dev, Mode::Bands, steps, scrollers);
    let compose = run_with(tab + 1, html, dev, Mode::Compose, steps, scrollers);
    let wire = run_with(tab + 2, html, dev, Mode::Wire, steps, scrollers);
    for (i, ((a, b), c)) in bands.iter().zip(&compose).zip(&wire).enumerate() {
        eprintln!("layer_tiles {name} step {i}: layer tiles rastered compose {} wire {} (paints {} {}), bands raster events {}", b.layer_tiles, c.layer_tiles, b.layer_paints, c.layer_paints, a.layer_rasters);
        assert_eq!(a.layer_paints, 0, "{name} step {i}: the band run tiled layers");
        assert_eq!(b.px, c.px, "{name} step {i}: composed vs wire tiles: {}", diff(&b.px, &c.px, dev.0));
        let (m, n) = max_delta(&a.px, &b.px);
        eprintln!("layer_tiles {name} step {i}: bands vs tiles {n} px differ, max delta {m}");
        assert!(m <= tol, "{name} step {i}: bands vs composed tiles: {}", diff(&a.px, &b.px, dev.0));
        let (m, _) = max_delta(&a.px, &c.px);
        assert!(m <= tol, "{name} step {i}: bands vs wire tiles: {}", diff(&a.px, &c.px, dev.0));
    }
    wire
}

const HEADER_PAGE: &str = "<!doctype html><html><body style='margin:0;font:16px sans-serif'>\
    <div style='position:fixed;top:0;left:0;width:100%;height:50px;background:rgba(20,60,160,.7);color:#fff;box-shadow:0 4px 12px rgba(0,0,0,.5);z-index:5'>Fixed header</div>\
    <div style='position:fixed;right:12px;bottom:14px;width:56px;height:56px;border-radius:28px;background:#d22;z-index:5'></div>\
    <div style='height:5000px;background:repeating-linear-gradient(#fff 0 40px,#dde 40px 80px);padding-top:60px'>content</div></body></html>";

const WRAPPER_PAGE: &str = "<!doctype html><html><body style='margin:0;font:16px sans-serif;overflow:hidden'>\
    <div id=w style='position:fixed;inset:0;background:#fff;overflow:hidden'>\
    <div style='height:60px;background:#246;color:#fff;padding:20px;box-sizing:border-box'>wrapper header</div>\
    <div id=t style='padding:16px;line-height:1.5'>Lorem ipsum dolor sit amet, consectetur adipiscing elit.</div>\
    <div style='margin:16px;height:300px;background:linear-gradient(90deg,#f80,#08f);border-radius:12px'></div>\
    <div id=b style='position:absolute;left:600px;top:500px;width:120px;height:60px;background:#0a0'></div>\
    </div></body></html>";

const STICKY_PAGE: &str = "<!doctype html><html><body style='margin:0;font:16px sans-serif'>\
    <div style='height:120px;background:#eee;padding:16px'>intro</div>\
    <div style='position:sticky;top:0;height:48px;background:rgba(30,30,30,.85);color:#fff;padding:12px 16px;box-sizing:border-box;box-shadow:0 3px 8px rgba(0,0,0,.4);z-index:3'>sticky bar</div>\
    <div style='height:4000px;background:repeating-linear-gradient(#cfc 0 50px,#ccf 50px 100px)'>content</div></body></html>";

#[test]
fn a_fixed_header_shows_the_same_pixels_in_every_mode_at_scale_one() {
    let shots = all_modes(1500, "header", HEADER_PAGE, DEV1, &[Step::Scroll(300.0), Step::Scroll(1500.4), Step::Scroll(10.0)]);
    let t = shots[0].frame.tiles.as_ref().expect("a tile frame");
    assert!(t.valid());
    assert!(t.tree.layers.iter().skip(1).any(|l| l.kind == TileLayerKind::Fixed), "the fixed run is a layer of the tree: {:?}", t.tree.layers);
    assert!(shots[0].frame.layers.is_empty(), "no bands next to the tiles");
}

#[test]
fn a_fixed_header_shows_the_same_pixels_in_every_mode_at_scale_2_625() {
    all_modes(1510, "header 2.625", HEADER_PAGE, DEV2, &[Step::Scroll(333.3), Step::Scroll(2000.9), Step::Scroll(0.0)]);
}

#[test]
fn a_whole_page_fixed_wrapper_shows_the_same_pixels_in_every_mode() {
    let steps = &[Step::Eval("document.getElementById('t').textContent='changed text in the wrapper'"), Step::Eval("document.getElementById('b').style.background='#a0a'")];
    all_modes(1520, "wrapper", WRAPPER_PAGE, DEV1, steps);
    all_modes(1530, "wrapper 2.625", WRAPPER_PAGE, DEV2, steps);
}

#[test]
fn a_sticky_header_shows_the_same_pixels_in_every_mode() {
    let steps = &[Step::Scroll(60.0), Step::Scroll(300.5), Step::Scroll(1234.0), Step::Scroll(100.0), Step::Scroll(0.0)];
    all_modes(1540, "sticky", STICKY_PAGE, DEV1, steps);
    all_modes(1550, "sticky 2.625", STICKY_PAGE, DEV2, steps);
}

#[test]
fn a_change_inside_a_whole_page_fixed_wrapper_rasters_only_the_tiles_it_touches() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let steps = &[Step::Eval("document.getElementById('b').style.background='#a0a'"), Step::Eval("document.getElementById('t').textContent='x'")];
    let shots = run(1560, WRAPPER_PAGE, DEV1, Mode::Wire, steps);
    let t = shots[0].frame.tiles.as_ref().expect("tiles");
    let layer_tiles = t.updates.iter().filter(|u| u.key.layer > 0).count();
    eprintln!("layer_tiles wrapper: first paint {} layer tiles rastered, frame lists {layer_tiles}", shots[0].layer_tiles);
    assert!(layer_tiles >= 8, "the wrapper covers the viewport: {layer_tiles} tiles");
    for (i, s) in shots.iter().enumerate().skip(1) {
        eprintln!("layer_tiles wrapper step {i}: {} layer tiles rastered", s.layer_tiles);
        assert!(s.layer_tiles >= 1 && s.layer_tiles <= 4, "step {i}: a small change rastered {} of {layer_tiles} tiles", s.layer_tiles);
    }
    // The final pixels are those of a page loaded in that state.
    let fresh_html = WRAPPER_PAGE.replace("background:#0a0", "background:#a0a").replace("Lorem ipsum dolor sit amet, consectetur adipiscing elit.", "x");
    let fresh = run(1561, &fresh_html, DEV1, Mode::Bands, &[]);
    let last = shots.last().unwrap();
    assert_eq!(last.px, fresh[0].px, "{}", diff(&last.px, &fresh[0].px, DEV1.0));
}

#[test]
fn a_stuck_sticky_header_is_not_rastered_again_as_the_page_scrolls() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let steps = &[Step::Scroll(200.0), Step::Scroll(500.0), Step::Scroll(900.0), Step::Scroll(1400.0)];
    let shots = run(1570, STICKY_PAGE, DEV1, Mode::Wire, steps);
    let first = shots[0].layer_tiles;
    let later: u64 = shots.iter().skip(1).map(|s| s.layer_tiles).sum();
    eprintln!("layer_tiles sticky: {first} tiles at the first paint, {later} over four scrolls");
    assert!(first >= 1);
    assert!(later <= first, "scrolling past a stuck header rastered {later} tiles again (first paint {first})");
    let t = shots.last().unwrap().frame.tiles.as_ref().expect("tiles");
    assert!(t.valid());
    assert!(t.tree.layers.iter().any(|l| l.kind == TileLayerKind::Sticky && l.sticky.is_some()), "{:?}", t.tree.layers);
}

#[test]
fn a_flattened_tile_frame_with_layers_presents_like_the_tile_frame() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let shots = run(1580, STICKY_PAGE, DEV2, Mode::Wire, &[Step::Scroll(400.0)]);
    for s in &shots {
        let f = &s.frame;
        assert!(f.tiles.is_some());
        let flat = f.flattened();
        assert!(flat.tiles.is_none() && !flat.layers.is_empty());
        let area = Rect::new(0.0, 0.0, DEV2.0 as f32, DEV2.1 as f32);
        for scroll in [f.scroll, (f.scroll.0, f.scroll.1 + 37.0), (f.scroll.0, (f.scroll.1 - 120.0).max(0.0))] {
            let (mut a, mut b) = (Canvas::new(DEV2.0, DEV2.1), Canvas::new(DEV2.0, DEV2.1));
            a.data.fill(0x0012_3456);
            b.data.fill(0x0012_3456);
            f.present(&mut a, area, scroll, DEV2.2);
            flat.present(&mut b, area, scroll, DEV2.2);
            assert_eq!(a.data, b.data, "scroll {scroll:?}: {}", diff(&a.data, &b.data, DEV2.0));
        }
    }
}

#[test]
fn layers_over_the_pixel_budget_are_painted_as_bands_with_the_same_pixels() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let steps = &[Step::Eval("document.getElementById('t').textContent='changed'")];
    let bands = run(1580, WRAPPER_PAGE, DEV1, Mode::Bands, steps);
    // Room for two tiles of pixels: the wrapper holds more.
    super::super::tiled_layers::set_pixel_limit_test_override(Some(2 * crate::gui::content::tiles::TILE_BYTES));
    let over = run(1581, WRAPPER_PAGE, DEV1, Mode::Wire, steps);
    super::super::tiled_layers::set_pixel_limit_test_override(None);
    for (i, (a, b)) in bands.iter().zip(&over).enumerate() {
        assert_eq!(a.px, b.px, "step {i}: {}", diff(&a.px, &b.px, DEV1.0));
        assert_eq!(b.frame.tiles.as_ref().map_or(1, |t| t.tree.layers.len()), 1, "step {i}: no tile layers over the budget");
        assert!(!b.frame.layers.is_empty(), "step {i}: the layers came as bands");
    }
    // Within the budget the same page is tiled layers.
    let within = run(1582, WRAPPER_PAGE, DEV1, Mode::Wire, steps);
    assert!(within[0].frame.tiles.as_ref().is_some_and(|t| t.tree.layers.len() > 1));
}

/// A big fixed box, a fixed box that blurs what is below it over all of them, and rows between.
const BACKDROP_PAGE: &str = "<!doctype html><style>body{margin:0;background:#def} p{height:40px;margin:0;font:20px sans-serif} p:nth-child(3n){background:#fc8} #big{position:fixed;left:10%;right:10%;top:30%;bottom:0;background:#fff;border:3px solid #246} #chat{position:fixed;left:20px;bottom:20px;width:120px;height:60px;border-radius:30px;background:rgba(255,255,255,.4);backdrop-filter:blur(8px);border:1px solid #088} #top{position:relative;z-index:1;background:#8f8}</style><div id=c></div><div id=big>a dialog</div><p id=top>above the dialog</p><div id=chat>chat</div><script>let h='';for(let i=0;i<200;i++)h+='<p>line '+i+' of the page</p>';c.innerHTML=h</script>";

#[test]
fn a_box_that_blurs_what_is_below_it_travels_as_tiles_with_the_same_pixels() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let steps = &[
        Step::Scroll(130.0),
        Step::Scroll(2000.0),
        Step::Eval("document.getElementById('big').style.background='#ace'"),
        Step::Eval("document.getElementById('chat').textContent='!'"),
        Step::Eval("document.getElementById('c').style.color='#c00'"),
        Step::Scroll(300.0),
    ];
    for dev in [DEV1, DEV2] {
        let bands = run(1590, BACKDROP_PAGE, dev, Mode::Bands, steps);
        let tiles = run(1591, BACKDROP_PAGE, dev, Mode::Wire, steps);
        for (i, (a, b)) in bands.iter().zip(&tiles).enumerate() {
            assert_eq!(a.px, b.px, "step {i}: {}", diff(&a.px, &b.px, dev.0));
            let t = b.frame.tiles.as_ref().expect("a tile frame");
            assert!(t.valid() && t.tree.layers.len() > 1 && b.frame.layers.is_empty(), "step {i}: all of it is tiles");
        }
    }
}

#[test]
fn layers_far_from_the_viewport_make_room_and_come_back() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    // Text in every tile of a layer above a fixed box.
    let html = "<!doctype html><style>body{margin:0} #f{position:fixed;top:0;left:0;width:90px;height:40px;background:#fa0} #c{position:relative;z-index:1;font:16px/20px sans-serif;margin-left:100px}</style><div id=f>x</div><div id=c></div><script>let h='';for(let i=0;i<400;i++)h+='<div>'+('line '+i+' ').repeat(9)+'</div>';c.innerHTML=h</script>";
    let steps = &[Step::Scroll(300.0), Step::Scroll(900.0), Step::Scroll(3000.0), Step::Scroll(2600.0), Step::Scroll(0.0)];
    let all = run(1592, html, DEV2, Mode::Wire, steps);
    let held = |s: &Shot| s.frame.tiles.as_ref().map_or(0, |t| t.updates.iter().filter(|u| u.key.layer > 0 && matches!(u.data, crate::gui::content::tiles::TileData::Pixels(_))).count());
    // Two rows of tiles too few for the widest margin.
    let room = all.iter().map(held).max().unwrap() - 2 * (DEV2.0 as usize).div_ceil(256);
    super::super::tiled_layers::set_pixel_limit_test_override(Some(room * crate::gui::content::tiles::TILE_BYTES));
    let some = run(1593, html, DEV2, Mode::Wire, steps);
    super::super::tiled_layers::set_pixel_limit_test_override(None);
    for (i, (a, b)) in all.iter().zip(&some).enumerate() {
        assert_eq!(a.px, b.px, "step {i}: {}", diff(&a.px, &b.px, DEV2.0));
        assert!(b.frame.tiles.as_ref().is_some_and(|t| t.tree.layers.len() > 1), "step {i}: still tiles");
        assert!(held(b) <= room, "step {i}: {} tiles held, room for {room}", held(b));
    }
}
