//! Compositor tests: placement, texture caching and dirty uploads against
//! a recording backend, and a GL readback comparison with the software
//! path (skipped when no GL context can be created).

use std::collections::HashSet;
use std::sync::Arc;

use rabbithole_engine::gfx::{Canvas, Color, Rect};
use rabbithole_engine::layout::paint::{LayerMotion, LayerProps, PageLayer};

use super::backend::{Backend, Quad, TextureId};
use super::compositor::{Compositor, Scene};
use super::plan::IRect;
use super::selftest::{canvas, frame, scene, solid_layer, sticky, area, WIN};
use crate::gui::content::{Frame, Pixels};

#[derive(Default)]
struct Mock {
    max: u32,
    next: u32,
    live: HashSet<u32>,
    quads: Vec<Quad>,
    fills: Vec<IRect>,
    presents: u32,
    fail_present: bool,
}

impl Backend for Mock {
    fn max_texture_size(&self) -> u32 {
        self.max
    }
    fn create_texture(&mut self, w: u32, h: u32) -> Result<TextureId, String> {
        assert!(w <= self.max && h <= self.max, "texture {w}x{h} over the maximum");
        self.next += 1;
        self.live.insert(self.next);
        Ok(self.next)
    }
    fn upload(&mut self, tex: TextureId, _x: u32, _y: u32, w: u32, h: u32, pixels: &[u32], stride: usize) {
        assert!(self.live.contains(&tex));
        assert!(pixels.len() >= (h as usize - 1) * stride + w as usize);
        let _ = (w, h);
    }
    fn delete_texture(&mut self, tex: TextureId) {
        assert!(self.live.remove(&tex));
    }
    fn begin_frame(&mut self, _: u32, _: u32, _: (i32, i32), _: [f32; 4]) {
        self.quads.clear();
        self.fills.clear();
    }
    fn set_scissor(&mut self, _: Option<IRect>) {}
    fn fill(&mut self, rect: IRect, _: [f32; 4]) {
        self.fills.push(rect);
    }
    fn draw(&mut self, quad: &Quad) {
        assert!(self.live.contains(&quad.texture));
        self.quads.push(*quad);
    }
    fn read_pixels(&mut self, _: IRect) -> Vec<u32> {
        Vec::new()
    }
    fn finish(&mut self) {}
    fn present(&mut self) -> Result<(), String> {
        if self.fail_present {
            return Err("context lost".to_string());
        }
        self.presents += 1;
        Ok(())
    }
}

fn mock(max: u32) -> Compositor<Mock> {
    Compositor::new(Mock { max, ..Default::default() })
}

#[test]
fn quads_land_where_frame_present_puts_them() {
    let chrome = vec![0u32; (WIN.0 * WIN.1) as usize];
    let fixed = solid_layer(100, 20, LayerMotion::Fixed, Color::rgb(255, 0, 0));
    let scrolling = solid_layer(60, 200, LayerMotion::Scroll, Color::rgb(0, 255, 0));
    let stuck = solid_layer(100, 130, sticky(0.0), Color::rgb(0, 0, 255));
    let f = frame(canvas(400, 600), vec![fixed.clone(), scrolling.clone(), stuck.clone()], Vec::new());
    for scroll in [0.0f32, 100.0, 150.0] {
        let mut c = mock(4096);
        c.render(&scene(&chrome, Some(&f), scroll)).unwrap();
        let place = f.placement(area(), (0.0, scroll), 1.0);
        // First quad is the chrome, then the canvas tile(s), then layers.
        let canvas_quad = c.backend.quads[1];
        assert_eq!(canvas_quad.corners[0], [place.x, place.y]);
        let layer_quads = &c.backend.quads[c.backend.quads.len() - 3..];
        for (quad, layer) in layer_quads.iter().zip([&fixed, &scrolling, &stuck]) {
            let at = layer.position(area(), place.canvas, place.painted, (0.0, scroll), place.scale);
            let (band, _, _) = layer.band_pixels().next().unwrap();
            assert_eq!(quad.corners[0], [at.0 as i32 as f32 + band.x, at.1 as i32 as f32 + band.y], "scroll {scroll}");
        }
        // The fixed layer never moves, the scrolling one follows the canvas.
        assert_eq!(layer_quads[0].corners[0], [0.0, 50.0]);
        assert_eq!(layer_quads[1].corners[0][1], place.y + 0.0);
    }
}

#[test]
fn canvas_is_cut_into_tiles_below_the_texture_limit() {
    let chrome = vec![0u32; (WIN.0 * WIN.1) as usize];
    let f = frame(canvas(1100, 600), Vec::new(), Vec::new());
    let mut c = mock(512);
    // The window itself (400x300) is under the limit; the canvas is cut.
    c.render(&scene(&chrome, Some(&f), 0.0)).unwrap();
    assert_eq!(c.stats.tile_uploads, 3 * 2, "1100x600 in 512 px tiles");
    // A window over the limit cannot be shown by this backend.
    let err = mock(256).render(&scene(&chrome, Some(&f), 0.0)).unwrap_err();
    assert!(err.contains("maximum texture"), "{err}");
}

#[test]
fn canvas_and_layers_are_uploaded_once_per_identity() {
    let chrome = vec![0u32; (WIN.0 * WIN.1) as usize];
    let layer = solid_layer(100, 20, LayerMotion::Fixed, Color::rgb(255, 0, 0));
    let px = canvas(400, 600);
    let mut c = mock(4096);
    let f = frame(px.clone(), vec![layer.clone()], Vec::new());
    c.render(&scene(&chrome, Some(&f), 0.0)).unwrap();
    let first = c.stats;
    assert_eq!(first.tile_uploads, 2);
    assert_eq!(first.layer_uploads, 1);
    // Scrolling and a "new" Frame sharing the same canvas and layer Arcs.
    let mut g = f.clone();
    g.seq = 2;
    g.layer_props = vec![LayerProps { transform: [1.0, 0.0, 0.0, 1.0, 3.0, 0.0], opacity: 0.5 }];
    for scroll in [10.0, 30.0] {
        c.render(&scene(&chrome, Some(&g), scroll)).unwrap();
    }
    assert_eq!(c.stats.tile_uploads, first.tile_uploads);
    assert_eq!(c.stats.layer_uploads, first.layer_uploads);
    // A new layer Arc (same pixels) is uploaded, and the old one dropped.
    let layer2 = solid_layer(100, 20, LayerMotion::Fixed, Color::rgb(255, 0, 0));
    let h = frame(px.clone(), vec![layer2.clone()], Vec::new());
    let live = c.backend.live.len();
    c.render(&scene(&chrome, Some(&h), 0.0)).unwrap();
    assert_eq!(c.stats.layer_uploads, first.layer_uploads + 1);
    assert_eq!(c.cached_layers(), 1);
    assert_eq!(c.backend.live.len(), live, "the old layer's texture was deleted");
    // A new canvas with the same pixels uploads nothing (tiles compared)...
    let h2 = frame(canvas(400, 600), vec![layer2.clone()], Vec::new());
    c.render(&scene(&chrome, Some(&h2), 0.0)).unwrap();
    assert_eq!(c.stats.tile_uploads, first.tile_uploads);
    assert_eq!(c.stats.tiles_skipped, 2);
    // ...and only the tile that changed is uploaded (textures reused).
    let mut changed = (*canvas(400, 600)).clone();
    let crate::gui::content::PixelData::Owned(v) = &mut changed.data else { unreachable!() };
    v[520 * 400 + 5] ^= 0xff;
    let h3 = frame(Arc::new(changed), vec![layer2], Vec::new());
    c.render(&scene(&chrome, Some(&h3), 0.0)).unwrap();
    assert_eq!(c.stats.tile_uploads, first.tile_uploads + 1);
    assert_eq!(c.stats.tiles_skipped, 3);
    assert_eq!(c.backend.live.len(), live);
    // No frame: no layers kept... (the page background only).
    c.render(&scene(&chrome, None, 0.0)).unwrap();
    assert_eq!(c.backend.fills.len(), 1);
}

#[test]
fn only_changed_chrome_rows_are_uploaded() {
    let mut chrome = vec![0u32; (WIN.0 * WIN.1) as usize];
    let mut c = mock(4096);
    c.render(&scene(&chrome, None, 0.0)).unwrap();
    assert_eq!(c.stats.chrome_rows, WIN.1 as u64, "first upload is the whole window");
    c.render(&scene(&chrome, None, 0.0)).unwrap();
    assert_eq!(c.stats.chrome_rows, WIN.1 as u64, "nothing changed, nothing uploaded");
    chrome[10 * WIN.0 as usize + 3] = 0xff00ff;
    chrome[200 * WIN.0 as usize] = 1;
    c.render(&scene(&chrome, None, 0.0)).unwrap();
    assert_eq!(c.stats.chrome_rows, WIN.1 as u64 + 2);
    assert_eq!(c.backend.presents, 3);
}

#[test]
fn layer_props_become_the_quad_transform_and_opacity() {
    let chrome = vec![0u32; (WIN.0 * WIN.1) as usize];
    let layer = solid_layer(100, 20, LayerMotion::Fixed, Color::rgb(255, 0, 0));
    let props = LayerProps { transform: [1.0, 0.0, 0.0, 1.0, 7.0, 3.0], opacity: 0.25 };
    let f = frame(canvas(400, 600), vec![layer], vec![props]);
    let mut c = mock(4096);
    c.render(&scene(&chrome, Some(&f), 0.0)).unwrap();
    let q = *c.backend.quads.last().unwrap();
    assert_eq!(q.corners[0], [7.0, 53.0]);
    assert_eq!(q.corners[3], [107.0, 73.0]);
    assert_eq!(q.opacity, 0.25);
    assert!(!q.smooth, "a whole-pixel translation stays exact");
    let rotated = LayerProps { transform: [0.0, 1.0, -1.0, 0.0, 150.0, 0.0], opacity: 1.0 };
    let mut g = f.clone();
    g.layer_props = vec![rotated];
    c.render(&scene(&chrome, Some(&g), 0.0)).unwrap();
    assert!(c.backend.quads.last().unwrap().smooth);
}

#[test]
fn gl_composite_matches_the_software_path() {
    // macOS only creates GL contexts on the main thread, which the test
    // harness does not give us: `composite-bench --selftest` runs it there.
    if cfg!(target_os = "macos") {
        eprintln!("skipping the GL readback test off the main thread (use `composite-bench --selftest`)");
        return;
    }
    match super::selftest::gl_readback() {
        Ok(gpu) => eprintln!("GL readback test passed on {gpu}"),
        Err(e) if e.starts_with("no GL context") => eprintln!("skipping the GL readback test: {e}"),
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn a_failed_present_is_an_error_and_the_caches_are_forgotten() {
    let chrome = vec![0u32; (WIN.0 * WIN.1) as usize];
    let layer = solid_layer(100, 20, LayerMotion::Fixed, Color::rgb(255, 0, 0));
    let f = frame(canvas(400, 600), vec![layer], Vec::new());
    let mut c = mock(4096);
    c.render(&scene(&chrome, Some(&f), 0.0)).unwrap();
    let first = c.stats;
    c.backend.fail_present = true;
    let err = c.render(&scene(&chrome, Some(&f), 0.0)).unwrap_err();
    assert!(err.contains("lost"), "{err}");
    assert_eq!(c.cached_layers(), 0, "layer textures forgotten with the context");
    // A context that works again gets everything uploaded once more.
    c.backend.fail_present = false;
    c.render(&scene(&chrome, Some(&f), 0.0)).unwrap();
    assert_eq!(c.stats.tile_uploads, first.tile_uploads * 2);
    assert_eq!(c.stats.layer_uploads, first.layer_uploads * 2);
    assert_eq!(c.stats.chrome_rows, first.chrome_rows * 2);
}

#[test]
fn the_gpu_is_retried_a_limited_number_of_times() {
    use super::{Retry, MAX_RETRIES};
    let mut r = Retry::default();
    assert!(r.allowed(), "first start");
    for _ in 0..MAX_RETRIES {
        r.failed();
        assert!(r.allowed(), "retry at the next resume");
    }
    r.failed();
    assert!(!r.allowed(), "software for the rest of the session");
}

#[derive(Default)]
struct Sink(std::cell::RefCell<Vec<bool>>);

impl super::CompositorSink for &Sink {
    fn set_compositor(&self, on: bool) {
        self.0.borrow_mut().push(on);
    }
}

#[test]
fn a_failed_presenter_tells_every_content_thread_to_paint_in_software() {
    let (a, b) = (Sink::default(), Sink::default());
    let mut r = super::Retry::default();
    super::presenter_failed(&mut r, [&a, &b]);
    assert_eq!(*a.0.borrow(), vec![false]);
    assert_eq!(*b.0.borrow(), vec![false]);
    assert!(r.allowed(), "one failure leaves retries");
}

#[test]
fn the_failure_hook_parses_its_values() {
    use super::{parse_fail, FailKind};
    assert_eq!(parse_fail("swap"), Some(FailKind::Swap));
    assert_eq!(parse_fail("ctx\n"), Some(FailKind::Ctx));
    assert_eq!(parse_fail("init"), Some(FailKind::Init));
    assert_eq!(parse_fail(""), None);
    assert_eq!(parse_fail("nope"), None);
}
