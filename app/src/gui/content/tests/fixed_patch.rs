//! A canvas drawing inside a `position: fixed` box that holds its own scroller (a landing page
//! that animates a picture): only the rectangle of the canvas is rastered again, and the layer
//! shows the pixels a paint of the page in its final state shows.
use super::layer_tiles::{run_with, Mode};
use super::tiled_base::{Dev, Step, DEV1, DEV2, SWITCH};

const DEV_2: Dev = (800, 600, 2.0);

/// A fixed box with a scroller; `open`/`close` wrap the canvas, `gap` is the space above it.
fn page(open: &str, close: &str, gap: u32, script: &str) -> String {
    format!(
        "<!doctype html><html><body style='margin:0;font:16px sans-serif;overflow:hidden;background:#fff'>\
         <main id=m style='position:fixed;inset:60px 0 0;overflow:clip auto;background:linear-gradient(#123,#456)'>\
         <div style='margin:20px;height:120px;border-radius:24px;background:rgba(255,255,255,.18)'></div>\
         <p id=t style='margin:20px;color:#fff'>headline</p><div style='height:{gap}px'></div>\
         {open}<canvas id=c width=300 height=200 style='display:block;margin:0 auto'></canvas>{close}\
         <div style='margin:20px;height:900px;border-radius:30px;background:rgba(0,0,0,.2)'></div></main>\
         <script>function draw(k){{var g=document.getElementById('c').getContext('2d');g.fillStyle='hsl('+(k*47%360)+',70%,50%)';\
         g.fillRect(0,0,300,200);g.fillStyle='#fff';g.beginPath();g.arc(40+k*13%220,100,30,0,7);g.fill();}}draw(0);{script}</script>\
         </body></html>"
    )
}

/// Run `steps` on the page (layers as bands: the path a fixed layer is rastered on), then a page that
/// starts in the final state (`script`), and compare the pixels. Returns the stats of each step:
/// (layer patches, device pixels rastered).
fn check(tab: u64, name: &str, html: &str, script: &str, open: &str, close: &str, gap: u32, dev: Dev, steps: &[Step]) -> Vec<(u64, u64)> {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let got = run_with(tab, html, dev, Mode::Bands, steps, Some(false));
    let want = run_with(tab + 1, &page(open, close, gap, script), dev, Mode::Bands, &[], Some(false));
    let (a, b) = (&got.last().unwrap().px, &want[0].px);
    let bad = a.iter().zip(b).filter(|(p, q)| p != q).count();
    assert_eq!(bad, 0, "{name}: {bad} pixels differ from a paint of the final state");
    got.iter().skip(1).map(|s| (s.layer_patches, s.layer_raster_area)).collect()
}

const DRAWS: &[Step] = &[Step::Eval("draw(1)"), Step::Eval("draw(2)"), Step::Eval("draw(3)")];

fn only_the_canvas(tab: u64, dev: Dev) {
    let html = page("", "", 0, "");
    let stats = check(tab, "canvas", &html, "draw(3)", "", "", 0, dev, DRAWS);
    let canvas = (300.0 * dev.2) as u64 * (200.0 * dev.2) as u64;
    let layer = u64::from(dev.0) * u64::from(dev.1);
    for (i, (patches, area)) in stats.iter().enumerate() {
        eprintln!("fixed_patch dev {dev:?} step {}: patches {patches}, {area} px rastered (canvas {canvas}, layer {layer})", i + 1);
        assert!(*patches >= 1, "step {}: the fixed layer was rastered whole ({area} of {layer} px)", i + 1);
        assert!(*area <= canvas * 2, "step {}: {area} px rastered for a canvas of {canvas} px", i + 1);
    }
}

#[test]
fn a_canvas_change_in_a_fixed_scroller_rasters_only_the_canvas_at_scale_one() { only_the_canvas(1600, DEV1); }

#[test]
fn a_canvas_change_in_a_fixed_scroller_rasters_only_the_canvas_at_scale_two() { only_the_canvas(1604, DEV_2); }

#[test]
fn a_canvas_change_in_a_fixed_scroller_rasters_only_the_canvas_at_scale_2_625() { only_the_canvas(1608, DEV2); }

#[test]
fn a_canvas_partly_clipped_by_the_scroller_matches_a_whole_paint() {
    let html = page("", "", 330, "");
    check(1612, "clipped", &html, "draw(3)", "", "", 330, DEV1, DRAWS);
    check(1616, "clipped 2.625", &html, "draw(3)", "", "", 330, DEV2, DRAWS);
}

#[test]
fn a_canvas_in_a_scrolled_scroller_matches_a_whole_paint() {
    let html = page("", "", 0, "");
    let steps = &[Step::Eval("document.getElementById('m').scrollTop=37;draw(1)"), Step::Eval("draw(2)"), Step::Eval("draw(3)")];
    check(1620, "scrolled", &html, "document.getElementById('m').scrollTop=37;draw(3)", "", "", 0, DEV1, steps);
    check(1624, "scrolled 2.625", &html, "document.getElementById('m').scrollTop=37;draw(3)", "", "", 0, DEV2, steps);
}

#[test]
fn a_change_elsewhere_in_the_same_frame_matches_a_whole_paint() {
    let html = page("", "", 0, "");
    let steps = &[Step::Eval("draw(1);document.getElementById('t').style.color='#f90'"), Step::Eval("draw(2)"), Step::Eval("draw(3);document.getElementById('t').textContent='changed'")];
    let script = "draw(3);document.getElementById('t').style.color='#f90';document.getElementById('t').textContent='changed'";
    check(1628, "elsewhere", &html, script, "", "", 0, DEV1, steps);
    check(1632, "elsewhere 2.625", &html, script, "", "", 0, DEV2, steps);
}

#[test]
fn a_canvas_under_an_opacity_group_or_a_filter_is_rastered_whole() {
    for (tab, name, open) in [(1636u64, "opacity", "<div style='opacity:.7'>"), (1640, "filter", "<div style='filter:blur(2px)'>")] {
        let html = page(open, "</div>", 0, "");
        let stats = check(tab, name, &html, "draw(3)", open, "</div>", 0, DEV1, DRAWS);
        for (i, (patches, _)) in stats.iter().enumerate() {
            assert_eq!(*patches, 0, "{name} step {}: a group that can spread over its neighbours was patched", i + 1);
        }
    }
}
