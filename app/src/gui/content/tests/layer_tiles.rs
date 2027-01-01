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
    /// Tiles of the page itself rastered.
    pub base_tiles: u64,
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
        let s = Shot { px: present(frame, at, dev), frame: frame.clone(), layer_tiles: now.layer_tiles_rastered - before.layer_tiles_rastered, layer_paints: now.tiled_layer_paints - before.tiled_layer_paints, layer_rasters: now.layer_rasters - before.layer_rasters, layer_patches: now.layer_patches - before.layer_patches, layer_raster_area: now.layer_raster_area - before.layer_raster_area, base_tiles: now.tiles_rastered - before.tiles_rastered };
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
            // (A step that scrolls the page by script says where only in its frame. No frame: the one
            // before is good at the new scroll.)
            at = f.scroll;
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

/// A header that turns sticky and back leaves the page's own tiles and comes back to them: the
/// others keep their pixels.
#[test]
fn a_header_that_turns_sticky_does_not_raster_the_page_again() {
    let html = "<!doctype html><html><body style='margin:0;font:16px sans-serif'>\
        <div id=h style='height:60px;background:#246;color:#fff;z-index:3'>header</div>\
        ROWS</body></html>";
    let rows: String = (0..100).map(|i| format!("<div style='height:50px;background:#{:06x}'>row {i}</div>", 0xc0c0c0 + i * 0x010203 % 0x3f3f3f)).collect();
    let shots = all_modes(9640, "turns-sticky", &html.replace("ROWS", &rows), DEV1, &[
        Step::Scroll(200.0),
        Step::Eval("document.getElementById('h').style.cssText += ';position:sticky;top:0'"),
        Step::Eval("document.getElementById('h').style.position = 'static'"),
        Step::Eval("document.getElementById('h').style.cssText += ';position:fixed;top:0;width:100%'"),
    ]);
    let tiles = |i: usize| shots[i].frame.tiles.as_ref().expect("tiles").tree.layers.len();
    assert_eq!((tiles(1), tiles(2), tiles(3), tiles(4)), (1, 2, 1, 2));
    let row = (DEV1.0 as u64).div_ceil(256);
    for i in [2, 3] { assert!(shots[i].base_tiles <= 2 * row, "step {i}: {} tiles of the page", shots[i].base_tiles); }
    // (Out of the flow the page below it moves up: nothing can be kept.)
    assert!(shots[4].base_tiles > 2 * row, "{}", shots[4].base_tiles);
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
            let t = b.frame.tiles.as_ref().expect("a tile frame");
            assert!(t.valid() && t.tree.layers.len() > 1 && b.frame.layers.is_empty(), "step {i}: all of it is tiles");
            // The compositor's own blur is a quick one: near inside the box, the same outside.
            let chat = device_box((20.0, dev.1 as f32 / dev.2 - 82.0, 122.0, 62.0), dev);
            let (inside, outside) = apart(&a.px, &b.px, dev, &[chat]);
            assert_eq!(outside, (0, 0), "step {i}: {}", diff(&a.px, &b.px, dev.0));
            assert!(inside.0 <= 6, "step {i}: {} levels of difference in the blurred box", inside.0);
        }
    }
}

type DeviceBox = (u32, u32, u32, u32);

/// A box of CSS px (x, y, w, h) in whole device px (left, top, right, bottom).
fn device_box(b: (f32, f32, f32, f32), dev: Dev) -> DeviceBox {
    ((b.0 * dev.2).floor() as u32, (b.1 * dev.2).floor() as u32, ((b.0 + b.2) * dev.2).ceil() as u32, ((b.1 + b.3) * dev.2).ceil() as u32)
}

/// [`max_delta`] of the pixels inside any of `boxes` and of those outside all of them.
fn apart(a: &[u32], b: &[u32], dev: Dev, boxes: &[DeviceBox]) -> ((u32, usize), (u32, usize)) {
    let (mut ain, mut bin, mut aout, mut bout) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (i, (&p, &q)) in a.iter().zip(b).enumerate() {
        let (x, y) = (i as u32 % dev.0, i as u32 / dev.0);
        let (pp, qq) = if boxes.iter().any(|r| x >= r.0 && x < r.2 && y >= r.1 && y < r.3) { (&mut ain, &mut bin) } else { (&mut aout, &mut bout) };
        pp.push(p & 0xff_ffff);
        qq.push(q & 0xff_ffff);
    }
    (max_delta(&ain, &bin), max_delta(&aout, &bout))
}

/// A band as wide as the page that blurs what is below it, more and more towards the bottom, and
/// a round box over it, each `FX`; the page moves under them before its thread paints again.
const BAND_PAGE: &str = "<!doctype html><style>body{margin:0;background:#fff} p{height:40px;margin:0;font:20px sans-serif} p:nth-child(3n){background:#035;color:#fff} #band{position:fixed;left:0;right:0;bottom:0;height:100px;-webkit-mask-image:linear-gradient(to top,#000,transparent);mask-image:linear-gradient(to top,#000,transparent);FX1} #pill{position:fixed;left:60px;bottom:26px;width:140px;height:40px;border-radius:20px;background:rgba(255,255,255,.5);FX2}</style><div id=c></div><div id=band></div><div id=pill></div><script>let h='';for(let i=0;i<200;i++)h+='<p>line '+i+' of the page, some words more</p>';c.innerHTML=h</script>";

#[test]
fn a_blurred_box_shows_what_is_below_it_at_the_scroll_shown() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let blurred = BAND_PAGE.replace("FX1", "backdrop-filter:blur(2px)").replace("FX2", "backdrop-filter:blur(5px)");
    let plain = BAND_PAGE.replace("FX1", "").replace("FX2", "");
    for dev in [DEV1, DEV2] {
        let vh = dev.1 as f32 / dev.2;
        let (from, moves) = (800.0, [0.0, 3.0, -17.0, 61.0, -140.0]);
        let steps: Vec<Step> = std::iter::once(Step::Scroll(from)).chain(moves.iter().flat_map(|d| [Step::Scroll(from + 5000.0), Step::Scroll(from + d)])).collect();
        let tiles = run(1594, &blurred, dev, Mode::Wire, &steps);
        let bare = run(1595, &plain, dev, Mode::Wire, &steps);
        let (held, bare_held) = (&tiles[1].frame, &bare[1].frame);
        assert_eq!(held.tiles.as_ref().map(|t| t.tree.layers.iter().filter(|l| l.backdrop.is_some()).count()), Some(2), "both boxes are the compositor's");
        let band = device_box((0.0, vh - 100.0, dev.0 as f32 / dev.2, 100.0), dev);
        for (k, d) in moves.iter().enumerate() {
            let scroll = (0.0, from + d);
            // The frame of the first scroll, shown at another: outside, the page as it is without the filters.
            let (got, page) = (present(held, scroll, dev), present(bare_held, scroll, dev));
            let (inside, outside) = apart(&got, &page, dev, &[band]);
            assert_eq!(outside, (0, 0), "moved {d}: {}", diff(&got, &page, dev.0));
            assert!(inside.1 > 1000, "moved {d}: nothing is blurred");
            // Inside, what a frame painted at that scroll shows.
            let fresh = &tiles[2 * k + 3];
            assert_eq!(fresh.frame.scroll, scroll);
            assert_eq!(got, fresh.px, "moved {d}: {}", diff(&got, &fresh.px, dev.0));
            // A page area cut or moved by the toolbar: the same page, and the same outside the box.
            for (top, height) in [(0.0, dev.1 as f32 - 57.0), (31.0, dev.1 as f32 - 31.0)] {
                let area = Rect::new(0.0, top, dev.0 as f32, height);
                let shown = |f: &Frame| { let mut c = Canvas::new(dev.0, dev.1); c.data.fill(0x123456); f.present(&mut c, area, scroll, dev.2); c.data };
                let moved = (band.0, band.1 + top as u32, band.2, (band.3 + top as u32).min((top + height) as u32));
                let (a, b) = (shown(held), shown(bare_held));
                let (_, outside) = apart(&a, &b, dev, &[moved]);
                assert_eq!(outside, (0, 0), "moved {d}, area {area:?}: {}", diff(&a, &b, dev.0));
            }
            // Drawn in parts, it is the same picture.
            let area = Rect::new(0.0, 0.0, dev.0 as f32, dev.1 as f32);
            let mut parts = Canvas::from_pixels(dev.0, dev.1, page.clone());
            held.present_patches(&mut parts, area, &held.backdrop_rects(area, scroll, dev.2), scroll, dev.2);
            assert_eq!(parts.data, got, "moved {d}: patches: {}", diff(&parts.data, &got, dev.0));
        }
    }
}

/// A header that stays at the top once the page has scrolled past it. (Laid out on a whole device
/// pixel at both scales: its text keeps its phase on the way there.)
const BAR_PAGE: &str = "<!doctype html><style>body{margin:0;background:#fff} p{height:40px;margin:0;font:20px sans-serif} p:nth-child(3n){background:#035;color:#fff} #bar{position:sticky;top:0;height:50px;background:rgba(255,255,255,.4);font:20px sans-serif;border-radius:0 0 12px 12px;FX} #c{padding-top:120px} .strip{position:absolute;left:0;right:0;height:20px;background:#08a}</style><div style='height:160px;background:#fda'>top</div><div class=strip style='top:175px'></div><div class=strip style='top:255px'></div><div id=bar>a header</div><div id=c></div><script>let h='';for(let i=0;i<200;i++)h+='<p>line '+i+' of the page, some words more</p>';c.innerHTML=h</script>";

#[test]
fn a_blurred_sticky_header_shows_what_is_below_it_at_the_scroll_shown() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let blurred = BAR_PAGE.replace("FX", "backdrop-filter:blur(3px)");
    for dev in [DEV1, DEV2] {
        // Not yet at the top, on its way there, and held there.
        for (from, moves) in [(40.0, [0.0, 6.0, -8.0, 200.0]), (800.0, [0.0, 4.0, -17.0, 61.0])] {
            let steps: Vec<Step> = std::iter::once(Step::Scroll(from)).chain(moves.iter().flat_map(|d| [Step::Scroll(from + 5000.0), Step::Scroll(from + d)])).collect();
            let tiles = run(1596, &blurred, dev, Mode::Wire, &steps);
            let held = &tiles[1].frame;
            let sticky = |f: &Frame| f.tiles.as_ref().map(|t| t.tree.layers.iter().filter(|l| l.kind == TileLayerKind::Sticky && l.backdrop.is_some()).count());
            assert_eq!(sticky(held), Some(1), "the header's filter is the compositor's");
            let bare = run(1597, &BAR_PAGE.replace("FX", ""), dev, Mode::Wire, &steps);
            for (k, d) in moves.iter().enumerate() {
                let fresh = &tiles[2 * k + 3];
                let got = present(held, (0.0, from + d), dev);
                assert_eq!(fresh.frame.scroll, (0.0, from + d));
                assert_eq!(got, fresh.px, "{from} moved {d}: {}", diff(&got, &fresh.px, dev.0));
                assert_ne!(got, bare[2 * k + 3].px, "{from} moved {d}: nothing is blurred");
            }
        }
    }
}

/// The browser filters what is below the boxes: the page's thread has nothing to paint for a
/// scroll inside the rows it has painted.
#[test]
fn a_scroll_below_live_boxes_paints_nothing() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let bar = BAR_PAGE.replace("FX", "backdrop-filter:blur(3px)");
    let band = BAND_PAGE.replace("FX1", "backdrop-filter:blur(2px)").replace("FX2", "backdrop-filter:blur(5px)");
    for (tab, html) in [(1600, bar), (1601, band)] {
        let steps = [Step::Scroll(800.0), Step::Scroll(803.0), Step::Scroll(809.0), Step::Scroll(806.0)];
        let shots = run(tab, &html, DEV2, Mode::Wire, &steps);
        assert!(shots[1].layer_paints > 0);
        assert_eq!(shots[2..].iter().map(|s| s.layer_paints).sum::<u64>(), 0, "tab {tab}");
    }
}

#[test]
fn a_sticky_header_filtered_by_the_compositor_looks_as_the_page_paints_it() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let blurred = BAR_PAGE.replace("FX", "backdrop-filter:blur(3px)");
    let steps = [Step::Scroll(40.0), Step::Scroll(800.0)];
    let (live, painted) = (run(1598, &blurred, DEV2, Mode::Wire, &steps), run(1599, &blurred, DEV2, Mode::Bands, &steps));
    for (a, b) in live.iter().zip(&painted) {
        assert!(b.frame.tiles.as_ref().is_none_or(|t| t.tree.layers.iter().all(|l| l.backdrop.is_none())));
        // (Two blurs of their own: near, not equal.)
        let far = a.px.iter().zip(&b.px).map(|(p, q)| (0..3).map(|k| (p >> (8 * k) & 255).abs_diff(q >> (8 * k) & 255)).max().unwrap()).max().unwrap();
        assert!(far <= 16, "{far} levels: {}", diff(&a.px, &b.px, DEV2.0));
        // Sent to a peer that takes no tiles, it is the same picture.
        let (whole, flat) = (present(&a.frame, a.frame.scroll, DEV2), present(&a.frame.flattened(), a.frame.scroll, DEV2));
        let far = whole.iter().zip(&flat).map(|(p, q)| (0..3).map(|k| (p >> (8 * k) & 255).abs_diff(q >> (8 * k) & 255)).max().unwrap()).max().unwrap();
        assert!(far <= 16, "flattened: {far} levels: {}", diff(&whole, &flat, DEV2.0));
    }
}

/// What a translucent (or masked) group paints over its own filtered box hides it before the group fades.
#[test]
fn a_fill_over_a_filtered_box_hides_it_in_a_translucent_group() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let page = |fx: &str, inner: &str| format!("<!doctype html><style>body{{margin:0;background:#000}} #b{{position:fixed;left:20px;top:20px;width:100px;height:60px;backdrop-filter:invert(1);{fx}}}</style><div style='height:3000px'></div><div id=b>{inner}</div>");
    let mask = "-webkit-mask-image:linear-gradient(rgba(0,0,0,.5),rgba(0,0,0,.5));mask-image:linear-gradient(rgba(0,0,0,.5),rgba(0,0,0,.5))";
    let filled = "<div style='height:60px;background:blue'></div>";
    // (Whether the browser filters the box, and the colour at its centre.)
    let cases = [
        ("background:blue;opacity:.5".to_string(), "", false, (0u32, 0u32, 128u32)),
        (format!("background:blue;{mask}"), "", false, (0, 0, 128)),
        ("opacity:.5".into(), filled, false, (0, 0, 128)),
        ("background:blue".into(), "", true, (0, 0, 255)),
        ("opacity:.5".into(), "", true, (128, 128, 128)),
        // (Half of the box shows through the fill, and half of both through the group.)
        ("background:rgba(0,0,255,.5);opacity:.5".into(), "", true, (64, 64, 128)),
        (format!("background:rgba(0,0,255,.5);{mask}"), "", true, (64, 64, 128)),
    ];
    for (i, (fx, inner, live, want)) in cases.iter().enumerate() {
        let steps = &[Step::Scroll(100.0)];
        let html = page(fx, inner);
        for mode in [Mode::Bands, Mode::Wire] {
            for (n, s) in run(1602, &html, DEV1, mode, steps).iter().enumerate() {
                let p = s.px[(50 * DEV1.0 + 70) as usize];
                let got = (p >> 16 & 255, p >> 8 & 255, p & 255);
                let near = got.0.abs_diff(want.0).max(got.1.abs_diff(want.1)).max(got.2.abs_diff(want.2));
                assert!(near <= 2, "case {i} step {n} {}: {got:?}, not {want:?}", if mode == Mode::Wire { "tiles" } else { "bands" });
                if mode == Mode::Wire {
                    let lives = s.frame.tiles.as_ref().is_some_and(|t| t.tree.layers.iter().any(|l| l.backdrop.is_some()));
                    assert_eq!(lives, *live, "case {i} step {n}");
                }
            }
        }
    }
}

#[test]
fn a_round_blurred_box_leaves_its_corners_alone() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let blurred = BAND_PAGE.replace("FX1", "display:none").replace("FX2", "backdrop-filter:blur(5px)");
    let plain = BAND_PAGE.replace("FX1", "display:none").replace("FX2", "");
    let steps = &[Step::Scroll(800.0)];
    let (a, b) = (run(1596, &blurred, DEV2, Mode::Wire, steps), run(1597, &plain, DEV2, Mode::Wire, steps));
    let pill = device_box((60.0, DEV2.1 as f32 / DEV2.2 - 66.0, 140.0, 40.0), DEV2);
    // (Half the radius times 1 - 1/sqrt 2: the square of a corner no pixel of the round box reaches.)
    let cut = (20.0f32 * DEV2.2 * 0.25) as u32;
    let (x, y) = ((pill.0 + 1, pill.2 - 1), (pill.1 + 1, pill.3 - 1));
    let corners = [(x.0, y.0, x.0 + cut, y.0 + cut), (x.1 - cut, y.0, x.1, y.0 + cut), (x.0, y.1 - cut, x.0 + cut, y.1), (x.1 - cut, y.1 - cut, x.1, y.1)];
    for scroll in [800.0, 797.0, 860.0] {
        let (p, q) = (present(&a[1].frame, (0.0, scroll), DEV2), present(&b[1].frame, (0.0, scroll), DEV2));
        assert_eq!(apart(&p, &q, DEV2, &corners).0, (0, 0), "corners at {scroll}");
        assert!(apart(&p, &q, DEV2, &[pill]).0.1 > 1000, "blurred at {scroll}");
    }
}

/// The boxes the browser filters in what `html` sends at `dev`, and that it takes the frame and
/// shows the page as its own paint does (the boxes left out).
fn boxes_sent(html: &str, dev: Dev, boxes: &[(f32, f32, f32, f32)]) -> usize {
    let steps = &[Step::Scroll(300.0)];
    let (tiles, bands) = (run(1604, html, dev, Mode::Wire, steps), run(1605, html, dev, Mode::Bands, steps));
    let boxes: Vec<DeviceBox> = boxes.iter().map(|b| device_box(*b, dev)).collect();
    let mut live = 0;
    for (i, (a, b)) in tiles.iter().zip(&bands).enumerate() {
        if let Some(t) = &a.frame.tiles {
            assert!(super::super::tiles::tree_valid(&t.tree), "step {i}: the browser would give the process up");
            live = live.max(t.tree.layers.iter().filter(|l| l.backdrop.is_some()).count());
        }
        assert_eq!(apart(&a.px, &b.px, dev, &boxes).1, (0, 0), "step {i}");
    }
    live
}

#[test]
fn boxes_the_browser_does_not_take_are_painted_by_the_page() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let page = |boxes: &str| format!("<!doctype html><style>body{{margin:0}} .f{{position:fixed;left:0;width:100%}} .m{{position:relative;z-index:1;height:20px;background:#8f8}} p{{margin:0;height:40px}} p:nth-child(3n){{background:#035}}</style><div id=c></div>{boxes}<script>let h='';for(let i=0;i<100;i++)h+='<p>line '+i+'</p>';c.innerHTML=h</script>");
    let one = |css: &str| page(&format!("<div class=f style='top:20px;height:60px;{css}'></div>"));
    let bar = [(0.0, 20.0, 4000.0, 60.0)];
    assert_eq!(boxes_sent(&one("backdrop-filter:blur(4px)"), DEV1, &bar), 1);
    for css in [
        "backdrop-filter:blur(10001px)",
        "backdrop-filter:brightness(20000)",
        "backdrop-filter:blur(4px) blur(3px)",
        "width:1px;height:100vh;top:0;backdrop-filter:blur(4000px) opacity(.99)",
    ] {
        assert_eq!(boxes_sent(&one(css), DEV1, &[(0.0, 0.0, 4000.0, 600.0)]), 0, "{css}");
    }
    // Large ones with rows of the page between them, on a large screen: as many as fit together.
    let big: String = (0..3).map(|i| format!("<div class=f style='top:{}px;height:720px;z-index:{};backdrop-filter:blur(4px)'></div><div class=m style='z-index:{}'></div>", i * 720, 2 * i + 1, 2 * i + 2)).collect();
    let live = boxes_sent(&page(&big), (3840, 2160, 1.0), &[(0.0, 0.0, 3840.0, 2160.0)]);
    assert!(live <= 1, "{live} boxes");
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

/// Advertisements in columns: sticky boxes inside a clip, most as tall as their column, one with
/// room to move at 3000 px (and another sticky box in it).
pub(super) fn columns_page(columns: usize) -> String {
    let rows = |n: usize, from: usize| (0..n).map(|i| format!("<p>row {}</p>", from + i)).collect::<String>();
    let ad = |class: &str, i: usize| format!("<div class='column {class}'><div class=ad>ad {i}{}</div></div>", if class.is_empty() { "" } else { "<i>x</i>" });
    let ads: String = (0..columns).map(|i| rows(12, i * 20) + &ad("", i)).collect();
    format!("<!doctype html><html><style>body{{margin:0;font:16px sans-serif}}p{{height:50px;margin:0}}p:nth-child(odd){{background:#dde}}.clip{{overflow:clip}}\
        .column{{height:100px}}.ad{{position:sticky;top:60px;height:100px;background:#fc8;border-bottom:2px solid #a40;box-sizing:border-box}}.ad i{{position:sticky;top:70px;display:block;height:20px;background:#8cf}}\
        .tall{{height:700px;background:#efe}}#top{{position:fixed;top:0;left:0;right:0;height:40px;background:rgba(20,60,160,.7);z-index:5}}</style>\
        <div id=top>header</div><div class=clip>{ads}{}{}{}</div>{}</html>", rows(8, 500), ad("tall", 99), rows(100, 600), "<p>end</p>")
}

#[test]
fn sticky_boxes_that_do_not_move_do_not_make_a_scroll_paint_the_page_again() {
    // 4 columns: 48 rows and 4 boxes, 8 rows, the tall column from 3200 to 3900 px.
    let html = columns_page(4);
    let steps = [200.0, 420.0, 700.0, 3000.0, 3250.0, 3500.0, 3800.0, 5000.0, 5200.0, 300.0];
    let shots = all_modes(9700, "still-sticky", &html, DEV1, &steps.map(Step::Scroll));
    for i in [0, 1, 2, 3, 8, 9, 10] {
        assert!(shots[i].frame.tiles.is_some(), "step {i}: painted whole");
    }
    // (A step shows some rows more.)
    for i in [1, 2] {
        assert!(shots[i].base_tiles <= shots[0].base_tiles, "step {i}: {} tiles after {}", shots[i].base_tiles, shots[0].base_tiles);
    }
    // At each place the page shows what it shows when it is loaded and scrolled there.
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    for (i, y) in steps.iter().enumerate() {
        let fresh = run(9710 + i as u64, &html, DEV1, Mode::Bands, &[Step::Scroll(*y)]);
        let (a, b) = (&shots[i + 1].px, &fresh[1].px);
        assert_eq!(a, b, "at {y}: {}", diff(a, b, DEV1.0));
    }
}

/// `html` scrolled to each of `steps` in turn shows what it shows there when it comes from `far`
/// (or from the top) away: from a place whose pixels are of no use for it. The user scrolls, and in
/// another run a script does (the page is then painted as far behind as ahead).
fn same_as_when_painted_whole(tab: u64, html: &str, far: f32, steps: &[f32]) {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let user = run(tab, html, DEV1, Mode::Wire, &steps.iter().map(|y| Step::Scroll(*y)).collect::<Vec<_>>());
    let script = run(tab, html, DEV1, Mode::Wire, &steps.iter().map(|y| Step::Eval(format!("scrollTo(0,{y})").leak())).collect::<Vec<_>>());
    for (i, y) in steps.iter().enumerate() {
        let from = if *y > far / 2.0 { 0.0 } else { far };
        assert!((from - y).abs() > 1900.0, "the windows around {from} and {y} share rows");
        let whole = run(tab + 1 + i as u64, html, DEV1, Mode::Bands, &[Step::Scroll(from), Step::Scroll(*y)]);
        for (who, shots) in [("the user", &user), ("a script", &script)] {
            let (a, b) = (&shots[i + 1].px, &whole[2].px);
            assert!(a == b, "step {i}, at {y}, by {who}: {}", diff(a, b, DEV1.0));
        }
    }
}

#[test]
fn a_sticky_box_at_rest_in_another_place_is_painted_there() {
    // It has 30 px of room. At the top it is at the start of its container and at 1420 px at the end:
    // it does not move around either place.
    let html = "<!doctype html><style>body{margin:0}.c{overflow:clip}.b{height:130px;background:#eee}.s{position:sticky;top:500px;height:100px;background:#e30}</style>\
        <div style='height:1400px'></div><div class=c><div class=b><div class=s></div></div></div><div style='height:3000px'></div>";
    same_as_when_painted_whole(9800, html, 3900.0, &[1420.0, 0.0, 1420.0, 1300.0, 3500.0, 1420.0]);
    // The same with a box in it that sticks too, and with more boxes than there are layers.
    let nested = html.replace("<div class=s></div>", "<div class=s><div style='position:sticky;top:510px;height:20px;background:#00f'></div></div>");
    same_as_when_painted_whole(9810, &nested, 3900.0, &[1420.0, 0.0, 1420.0]);
    let many = format!("<!doctype html><style>body{{margin:0}}.b{{height:130px;background:#eee}}.s{{position:sticky;top:500px;height:100px;background:#e30}}#f{{position:fixed;top:0;height:20px;width:100%;background:#0a0}}</style>\
        <div style='height:900px'></div>{}<div style='height:3000px'></div><div id=f></div>", "<div class=b><div class=s></div></div>".repeat(30));
    same_as_when_painted_whole(9820, &many, 7000.0, &[1420.0, 0.0, 1420.0, 900.0]);
}

#[test]
fn a_fixed_background_in_the_text_stays_in_the_viewport() {
    let html = "<!doctype html><style>body{margin:0;background-attachment:fixed}p{margin:0;height:200px;font:40px/60px sans-serif}b{background:linear-gradient(red,blue) fixed}</style>".to_string()
        + &"<p>text <b>in bold letters</b></p>".repeat(20);
    same_as_when_painted_whole(9830, &html, 3400.0, &[100.0, 160.0, 900.0]);
}

#[test]
fn a_fixed_box_placed_by_an_anchor_on_the_page_moves_with_it() {
    let html = "<!doctype html><style>body{margin:0;height:3000px}#a{position:absolute;top:300px;left:200px;width:100px;height:100px;background:#ddd;anchor-name:--a}\
        #t{position:fixed;position-anchor:--a;top:anchor(top);left:anchor(right);width:60px;height:40px;background:#e30;position-visibility:always}</style><div id=a></div><div id=t></div>";
    same_as_when_painted_whole(9840, html, 2400.0, &[100.0, 180.0, 40.0]);
}

#[test]
fn a_page_with_many_sticky_boxes_has_layers_when_they_do_not_move() {
    // Each is a layer at the top level of the page: more than a plan holds.
    let html = columns_page(30).replace(".clip{overflow:clip}", "");
    let steps = [200.0, 420.0, 700.0, 900.0];
    let shots = all_modes(9730, "many-sticky", &html, DEV2, &steps.map(Step::Scroll));
    for (i, s) in shots.iter().enumerate() {
        assert!(s.frame.tiles.is_some(), "step {i}: painted whole");
    }
}

/// The boxes the browser is left to filter in what `html` sends, where a GPU `draws` the window.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn boxes_left(html: &str, draws: bool, set: impl FnOnce(&mut ContentConfig)) -> usize {
    rabbithole_engine::tiles::set_test_override(Some(true));
    super::super::tiled_layers::set_layers_test_override(Some(true));
    super::super::tiled::set_transport_test_override(Some(true));
    // (Also when an assertion fails: the tests after this one share the switch.)
    struct Gpu;
    impl Drop for Gpu {
        fn drop(&mut self) { super::super::tiled_layers::set_gpu_test_override(None); }
    }
    super::super::tiled_layers::set_gpu_test_override(Some(draws));
    let gpu = Gpu;
    let tab = unique_tab();
    let mut cfg = config(ViewSize::new(DEV1.0, DEV1.1, DEV1.2));
    set(&mut cfg);
    let (sink, rx) = sink_raw();
    let h = ContentHandle::spawn(tab, 1, cfg, sink.clone());
    h.send(ToContent::SetActive(true));
    load(&h, html);
    let first = wait_for(&rx, tab, Duration::from_secs(60), is_frame);
    // (Not until the network is done: nobody here loads the frames of other sites.)
    let last = frames_until(&h, &rx, tab, false).pop().or(first.and_then(|(_, f)| if let FromContent::Frame(f) = f { Some(f) } else { None }));
    drop(gpu);
    super::super::tiled::set_transport_test_override(None);
    super::super::tiled_layers::set_layers_test_override(None);
    rabbithole_engine::tiles::set_test_override(None);
    last.and_then(|f| f.tiles).expect("a frame of tiles").tree.layers.iter().filter(|l| l.backdrop.is_some()).count()
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn a_page_leaves_few_boxes_to_a_browser_whose_cpu_draws_part_of_them() {
    use rabbithole_engine::net::{BrokeredResponse, BrokeredSocket, FetchError, NetworkBroker, RedirectCheck, Response};
    struct NoNetwork;
    impl NetworkBroker for NoNetwork {
        fn run(&self, _: &Request, _: bool, _: Option<&RedirectCheck>) -> Result<BrokeredResponse, FetchError> { Err(FetchError::Other("no network".into())) }
        fn read_file(&self, _: &Url) -> Result<Response, FetchError> { Err(FetchError::Other("no files".into())) }
        fn websocket_connect(&self, _: &Url, _: &[String], _: &rabbithole_engine::net::Initiator) -> Result<BrokeredSocket, String> { Err("no sockets".into()) }
    }
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    // `n` boxes in the place `at`, over a page that starts with a frame of 120 by 80 px where `child` says.
    let page = |n: usize, at: &str, child: &str| {
        let boxes: String = (0..n).map(|i| format!("<div class=f style='{at};z-index:{}'></div>", i + 1)).collect();
        let child = if child.is_empty() { String::new() } else { format!("<iframe style='{child}' src='https://child.test/doc'></iframe>") };
        format!("<!doctype html><link rel=icon href='data:,'><style>body{{margin:0;background:#fff}} .f{{position:fixed;backdrop-filter:blur(3px)}} iframe{{position:absolute;top:0;border:0;width:120px;height:80px}} p{{margin:0;height:40px}} p:nth-child(3n){{background:#035}}</style>{child}<div id=c></div>{boxes}<script>let h='';for(let i=0;i<100;i++)h+='<p>line '+i+'</p>';c.innerHTML=h</script>")
    };
    let isolated = |cfg: &mut ContentConfig| {
        cfg.site = Some("https://example.test".into());
        cfg.loader.fetcher.network_broker = Some(Arc::new(NoNetwork));
    };
    let embedded = |cfg: &mut ContentConfig| cfg.embedding = Some(crate::gui::ipc::embedding::Embedding {
        name: String::new(), partition: 0, ancestors: vec!["https://parent.test".to_string()], origin_sandboxed: false, sandbox_flags: 0, scripts_disabled: false, margins: Default::default(), forms_disabled: false, popups_disabled: false,
        frame_policy: Vec::new(), delegation: Default::default(),
    });
    let left = |n, at: &str, child: &str| boxes_left(&page(n, at, child), true, isolated);
    let (half, third) = ("top:0;left:0;width:50%;height:100%", "left:0;width:100%;height:200px;top:");
    let mut wrong = Vec::new();
    let mut say = |what: &str, got: usize, least: usize, most: usize| if !(least..=most).contains(&got) { wrong.push(format!("{what}: {got} boxes")) };
    say("the GPU does it all", left(3, "inset:0", ""), 3, 3);
    // A frame of another site is drawn by the CPU, and so is a box over it: a dialog's, not three.
    say("a dialog over a frame", left(1, "inset:0", "left:0"), 1, 1);
    say("three over a frame", left(3, "inset:0", "left:0"), 0, 1);
    // Beside it, or lower than it ever gets, they are the GPU's: four halves of the viewport, eight thirds.
    say("halves beside a frame", left(4, half, "left:500px"), 4, 4);
    say("halves over a frame", left(4, half, "left:300px"), 0, 2);
    say("lower than a frame gets", left(8, &format!("{third}200px"), "left:0"), 8, 8);
    // Not above one that comes up as the page scrolls, or over one that stays in the viewport.
    // (One much further down is no document yet, and has the page painted when it is.)
    say("above a frame that comes up", left(8, &format!("{third}0"), "left:0;top:500px"), 0, 4);
    say("over a fixed frame", left(8, &format!("{third}200px"), "left:0;position:fixed;top:300px"), 0, 4);
    // A document in a frame, or a window without a GPU: none of that size.
    say("in a frame", boxes_left(&page(1, "inset:0", ""), true, embedded), 0, 0);
    say("no GPU", boxes_left(&page(1, "inset:0", ""), false, isolated), 0, 0);
    assert!(wrong.is_empty(), "{wrong:#?}");
}
