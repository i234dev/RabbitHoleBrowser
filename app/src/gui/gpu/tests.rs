//! Compositor tests: placement, texture caching and dirty uploads against
//! a recording backend, and a GL readback comparison with the software
//! path (skipped when no GL context can be created).

use std::collections::HashSet;
use std::sync::Arc;

use rabbithole_engine::gfx::{Canvas, Color, Rect};
use rabbithole_engine::layout::paint::{LayerMotion, LayerProps, PageLayer};

use super::backend::{Backend, DrawCounts, Quad, TextureId};
use super::compositor::{Compositor, Scene};
use super::plan::{GpuConfig, IRect, TextureStrategy, UploadMode};
use super::selftest::{canvas, frame, scene, solid_layer, sticky, area, WIN};
use crate::gui::content::{Frame, Pixels};

#[derive(Default)]
struct Mock {
    max: u32,
    layers: u32,
    arrays: HashSet<u32>,
    /// (texture, layer, x, y, w, h) of every upload.
    uploads: Vec<(u32, u32, u32, u32, u32, u32)>,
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
    fn max_array_layers(&self) -> u32 {
        self.layers
    }
    fn create_texture(&mut self, w: u32, h: u32) -> Result<TextureId, String> {
        assert!(w <= self.max && h <= self.max, "texture {w}x{h} over the maximum");
        self.next += 1;
        self.live.insert(self.next);
        Ok(self.next)
    }
    fn create_array(&mut self, w: u32, h: u32, layers: u32) -> Result<TextureId, String> {
        assert!(w <= self.max && h <= self.max && layers <= self.layers, "array {w}x{h}x{layers} over the limits");
        let id = self.create_texture(w, h)?;
        self.arrays.insert(id);
        Ok(id)
    }
    fn upload(&mut self, tex: TextureId, layer: u32, x: u32, y: u32, w: u32, h: u32, pixels: &[u32], stride: usize) {
        assert!(self.live.contains(&tex));
        assert!(layer == 0 || self.arrays.contains(&tex));
        assert!(pixels.len() >= (h as usize - 1) * stride + w as usize);
        self.uploads.push((tex, layer, x, y, w, h));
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
    fn take_counts(&mut self) -> DrawCounts {
        let mut binds = 0;
        let mut last = None;
        for q in &self.quads {
            if last != Some(q.texture) {
                binds += 1;
                last = Some(q.texture);
            }
        }
        DrawCounts { binds, draws: (self.quads.len() + self.fills.len()) as u32 }
    }
}

const TILES: GpuConfig = GpuConfig::DEFAULT;

fn mock(max: u32) -> Compositor<Mock> {
    mock_with(max, TILES)
}

fn mock_with(max: u32, cfg: GpuConfig) -> Compositor<Mock> {
    Compositor::with_config(Mock { max, layers: 64, ..Default::default() }, cfg)
}

fn cfg(textures: TextureStrategy, atlas: bool) -> GpuConfig {
    GpuConfig { textures, atlas, upload: UploadMode::Direct }
}

/// `canvas(w, h)` with `rows` changed.
fn canvas_with_rows_changed(w: u32, h: u32, rows: &[u32]) -> Arc<Pixels> {
    let mut c = (*canvas(w, h)).clone();
    let crate::gui::content::PixelData::Owned(v) = &mut c.data else { unreachable!() };
    for &r in rows {
        v[(r * w + 3) as usize] ^= 0xff;
    }
    Arc::new(c)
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
    let mut c = mock_with(4096, cfg(TextureStrategy::Array, true));
    c.render(&scene(&chrome, Some(&f), 0.0)).unwrap();
    let first = c.stats;
    c.backend.fail_present = true;
    let err = c.render(&scene(&chrome, Some(&f), 0.0)).unwrap_err();
    assert!(err.contains("lost"), "{err}");
    assert_eq!(c.cached_layers(), 0, "layer textures forgotten with the context");
    // A context that works again gets everything uploaded once more.
    c.backend.live.clear();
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

fn chrome() -> Vec<u32> {
    vec![0u32; (WIN.0 * WIN.1) as usize]
}

/// The quads of the canvas (after the chrome quad, before the layers).
fn canvas_quads(c: &Compositor<Mock>, layers: usize) -> Vec<Quad> {
    let q = &c.backend.quads;
    q[1..q.len() - layers].to_vec()
}

#[test]
fn big_strategy_is_one_texture_and_one_draw() {
    let chrome = chrome();
    let f = frame(canvas(400, 600), Vec::new(), Vec::new());
    let mut c = mock_with(4096, cfg(TextureStrategy::Big, false));
    c.render(&scene(&chrome, Some(&f), 0.0)).unwrap();
    assert_eq!(canvas_quads(&c, 0).len(), 1);
    assert!(canvas_quads(&c, 0)[0].src.is_none());
    assert_eq!(c.stats.tile_uploads, 1);
    assert_eq!(c.take_trace_counts().draws, 3, "chrome, page fill, canvas");
    // A new canvas with two small changes: the same texture, two row runs.
    let live = c.backend.live.len();
    let before = c.backend.uploads.len();
    let g = frame(canvas_with_rows_changed(400, 600, &[100, 101, 500]), Vec::new(), Vec::new());
    c.render(&scene(&chrome, Some(&g), 0.0)).unwrap();
    let ups = &c.backend.uploads[before..];
    assert_eq!(ups.len(), 2, "{ups:?}");
    assert_eq!((ups[0].3, ups[0].5), (100, 2));
    assert_eq!((ups[1].3, ups[1].5), (500, 1));
    assert!(ups.iter().all(|u| u.2 == 0 && u.4 == 400));
    assert_eq!(c.backend.live.len(), live, "textures reused");
    assert_eq!(c.stats.tile_uploads, 2);
    // The same pixels again: nothing is uploaded.
    let n = c.backend.uploads.len();
    c.render(&scene(&chrome, Some(&frame(canvas_with_rows_changed(400, 600, &[100, 101, 500]), Vec::new(), Vec::new())), 0.0)).unwrap();
    assert_eq!(c.backend.uploads.len(), n);
    assert_eq!(c.stats.tiles_skipped, 1);
}

#[test]
fn big_strategy_splits_only_above_the_texture_limit() {
    let chrome = chrome();
    let f = frame(canvas(400, 1100), Vec::new(), Vec::new());
    let mut c = mock_with(512, cfg(TextureStrategy::Big, false));
    c.render(&scene(&chrome, Some(&f), 400.0)).unwrap();
    // Slices of 512, 512 and 76 rows; the page area shows rows 400..650.
    assert_eq!(c.stats.tile_uploads, 3);
    assert_eq!(canvas_quads(&c, 0).len(), 2, "only the two slices on screen are drawn");
    let mut c = mock_with(2048, cfg(TextureStrategy::Big, false));
    c.render(&scene(&chrome, Some(&f), 400.0)).unwrap();
    assert_eq!(c.stats.tile_uploads, 1);
}

#[test]
fn array_strategy_binds_one_texture_for_all_slices() {
    let chrome = chrome();
    let f = frame(canvas(400, 1100), Vec::new(), Vec::new());
    let mut c = mock_with(4096, cfg(TextureStrategy::Array, false));
    c.render(&scene(&chrome, Some(&f), 400.0)).unwrap();
    assert_eq!(c.backend.arrays.len(), 1);
    let quads = canvas_quads(&c, 0);
    assert_eq!(quads.len(), 2);
    assert_eq!(quads[0].texture, quads[1].texture);
    assert_eq!((quads[0].layer, quads[1].layer), (0, 1));
    assert_eq!(quads[1].src, Some(IRect::new(0, 0, 400, 512)));
    assert_eq!(c.take_trace_counts().binds, 2, "chrome and the array");
    // Only the layer holding the changed row is updated.
    let before = c.backend.uploads.len();
    let g = frame(canvas_with_rows_changed(400, 1100, &[600]), Vec::new(), Vec::new());
    c.render(&scene(&chrome, Some(&g), 400.0)).unwrap();
    let ups = &c.backend.uploads[before..];
    assert_eq!(ups.len(), 1);
    assert_eq!((ups[0].1, ups[0].3, ups[0].5), (1, 600 - 512, 1));
    // Few layers allowed: slices grow instead.
    let mut few = Compositor::with_config(Mock { max: 4096, layers: 2, ..Default::default() }, cfg(TextureStrategy::Array, false));
    few.render(&scene(&chrome, Some(&f), 0.0)).unwrap();
    assert_eq!(few.stats.tile_uploads, 2);
    // No array support: tiles.
    let mut none = Compositor::with_config(Mock { max: 4096, layers: 0, ..Default::default() }, cfg(TextureStrategy::Array, false));
    none.render(&scene(&chrome, Some(&f), 0.0)).unwrap();
    assert!(none.backend.arrays.is_empty());
    assert_eq!(none.stats.tile_uploads, 3);
}

#[test]
fn atlas_shares_one_texture_between_small_layers() {
    let chrome = chrome();
    let a = solid_layer(100, 20, LayerMotion::Fixed, Color::rgb(255, 0, 0));
    let b = solid_layer(60, 200, LayerMotion::Scroll, Color::rgb(0, 255, 0));
    let d = solid_layer(100, 130, sticky(0.0), Color::rgb(0, 0, 255));
    let px = canvas(400, 600);
    let f = frame(px.clone(), vec![a.clone(), b.clone(), d.clone()], Vec::new());
    let mut c = mock_with(4096, cfg(TextureStrategy::Big, true));
    c.render(&scene(&chrome, Some(&f), 0.0)).unwrap();
    let layer_quads: Vec<Quad> = c.backend.quads[c.backend.quads.len() - 3..].to_vec();
    assert!(layer_quads.iter().all(|q| q.texture == layer_quads[0].texture));
    let srcs: Vec<IRect> = layer_quads.iter().map(|q| q.src.expect("atlas rectangle")).collect();
    for (i, x) in srcs.iter().enumerate() {
        for y in &srcs[i + 1..] {
            assert!(x.intersect(y).is_empty(), "{x:?} overlaps {y:?}");
        }
    }
    assert_eq!(c.stats.atlas_bands, 3);
    assert_eq!(c.take_trace_counts().binds, 3, "chrome, canvas, atlas");
    // Without the atlas every layer binds its own texture.
    let mut plain = mock_with(4096, cfg(TextureStrategy::Big, false));
    plain.render(&scene(&chrome, Some(&f), 0.0)).unwrap();
    assert_eq!(plain.take_trace_counts().binds, 5);
    // A layer that goes away gives its space back; a new one reuses it.
    let live = c.backend.live.len();
    let e = solid_layer(100, 20, LayerMotion::Fixed, Color::rgb(9, 9, 9));
    let g = frame(px.clone(), vec![e, b.clone(), d.clone()], Vec::new());
    c.render(&scene(&chrome, Some(&g), 0.0)).unwrap();
    assert_eq!(c.backend.live.len(), live, "no extra texture");
    let e2 = solid_layer(100, 20, LayerMotion::Fixed, Color::rgb(8, 8, 8));
    let g2 = frame(px.clone(), vec![e2, b.clone(), d.clone()], Vec::new());
    c.render(&scene(&chrome, Some(&g2), 0.0)).unwrap();
    assert_eq!(c.backend.live.len(), live);
    assert_eq!(c.backend.quads[c.backend.quads.len() - 3].src, Some(srcs[0]), "the freed rectangle is reused");
    // A big layer keeps its own texture.
    let big = solid_layer(400, 600, LayerMotion::Fixed, Color::rgb(1, 2, 3));
    let h = frame(px, vec![big], Vec::new());
    c.render(&scene(&chrome, Some(&h), 0.0)).unwrap();
    assert!(c.backend.quads.last().unwrap().src.is_none());
}

#[test]
fn changing_the_strategy_drops_the_textures() {
    let chrome = chrome();
    let layer = solid_layer(100, 20, LayerMotion::Fixed, Color::rgb(255, 0, 0));
    let f = frame(canvas(400, 600), vec![layer], Vec::new());
    let mut c = mock_with(4096, cfg(TextureStrategy::Array, true));
    c.render(&scene(&chrome, Some(&f), 0.0)).unwrap();
    c.set_config(TILES);
    assert_eq!(c.backend.live.len(), 1, "only the chrome texture is left");
    c.render(&scene(&chrome, Some(&f), 0.0)).unwrap();
    assert_eq!(c.stats.tile_uploads, 2 + 2);
}
