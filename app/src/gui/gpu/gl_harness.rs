//! Real GL against the oracle: the plans of the oracle tests are executed by
//! [`ArrayBackend`] on an offscreen framebuffer, read back with
//! `glReadPixels`, and compared with `Frame::present`. Opaque tiles must be
//! identical; blended layers may differ by one level per channel (the GL
//! blender and the CPU rounding differ). Skipped (with a note on stderr)
//! when no GL context can be made, so CI without GL passes.
//!
//! `cargo test ... gl_harness -- --nocapture` prints the table of diffs;
//! `gl_bench` (ignored) prints the present cost of scroll, fixed and
//! damage scenes.

use super::super::array_backend::ArrayBackend;
use super::super::compositor::{Compositor, WINDOW_TEXTURE};
use super::super::gl::GlBackend;
use super::super::host;
use super::super::plan::UploadPlan;
use super::super::window::{window_frame, WindowCanvas};
use super::*;
use glow::HasContext;
use std::time::Instant;

/// The magenta the clear and the CPU sentinel share: a pixel the GPU forgets to draw shows.
const BG: u32 = 0x00ff_00ff;

struct Gl {
    // Dropped in this order: GL users first, the context last.
    array: ArrayBackend,
    comp: Compositor<GlBackend>,
    fbo: glow::Framebuffer,
    size: (u32, u32),
    description: String,
    /// The blur of the next frames is expected to fail.
    fails: bool,
    _ctx: host::Offscreen,
}

/// What one GL frame cost.
#[derive(Clone, Copy, Default)]
struct Timing {
    /// Upload and draw calls issued (CPU time until `end`).
    submit_us: f64,
    /// Until the GPU finished (`glFinish`).
    total_us: f64,
}

impl Gl {
    fn new(size: (u32, u32), slots: usize) -> Result<Gl, String> {
        let mut ctx = host::offscreen()?;
        let mut backend = GlBackend::new(ctx.take_gl())?;
        let description = backend.description.clone();
        let fbo = unsafe {
            let gl = backend.context();
            let tex = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, size.0 as i32, size.1 as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
            let fbo = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
            if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                return Err("offscreen framebuffer incomplete".into());
            }
            fbo
        };
        backend.set_target_framebuffer(Some(fbo));
        let array = ArrayBackend::new(&backend, slots as u32)?;
        Ok(Gl { array, comp: Compositor::new(backend), fbo, size, description, fails: false, _ctx: ctx })
    }

    /// Draw `plan` like the presenter does (the window texture, then the
    /// scene), returning the framebuffer as `0x00RRGGBB` rows from the top.
    fn render(&mut self, plan: &ScenePlan, cache: &mut TileCache, epoch: u64, chrome: &Canvas, window: UploadPlan) -> (Vec<u32>, FrameStats, Timing) {
        let t0 = Instant::now();
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        let canvas = WindowCanvas { pixels: &chrome.data, size: (w, h), full: (w, h), origin: (0, 0), bg: BG };
        let mut frame = window_frame(&canvas, window);
        frame.draws.clear();
        self.comp.render(&frame).expect("window frame");
        let win = self.comp.texture_id(WINDOW_TEXTURE).map(|id| self.comp.backend.raw_texture(id));
        let mut pass = self.array.frame(&self.comp.backend, self.size, (0, 0), win);
        let stats = execute(cache, plan, epoch, &mut pass).expect("fits");
        let error = pass.take_error();
        assert_eq!(error.is_some(), self.fails, "{error:?}");
        let submit_us = t0.elapsed().as_secs_f64() * 1e6;
        self.comp.backend_check().expect("no GL error");
        assert!(self.comp.backend.clean(), "a GL call failed");
        let ctx = self.comp.backend.context();
        let mut bytes = vec![0u8; w * h * 4];
        unsafe {
            ctx.finish();
        }
        let total_us = t0.elapsed().as_secs_f64() * 1e6;
        unsafe {
            ctx.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            ctx.read_pixels(0, 0, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut bytes)));
        }
        let mut out = vec![0u32; w * h];
        for row in 0..h {
            let src = (h - 1 - row) * w * 4;
            for x in 0..w {
                let p = &bytes[src + x * 4..src + x * 4 + 4];
                out[row * w + x] = (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32;
            }
        }
        (out, stats, Timing { submit_us, total_us })
    }
}

fn gl_or_skip(size: (u32, u32), slots: usize) -> Option<Gl> {
    match Gl::new(size, slots) {
        Ok(g) => {
            eprintln!("gl_harness: {}", g.description);
            Some(g)
        }
        Err(e) => {
            eprintln!("gl_harness: SKIPPED, no GL context here: {e}");
            None
        }
    }
}

/// (largest channel difference, number of differing pixels, first differing pixel).
fn diff(a: &[u32], b: &[u32], w: usize) -> (u32, usize, Option<(usize, usize, u32, u32)>) {
    let (mut worst, mut n, mut first) = (0, 0, None);
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        if x != y {
            n += 1;
            let d = (0..3).map(|s| ((x >> (s * 8)) & 255).abs_diff((y >> (s * 8)) & 255)).max().unwrap();
            worst = worst.max(d);
            first.get_or_insert((i % w, i / w, *x, *y));
        }
    }
    (worst, n, first)
}

struct Row {
    name: String,
    worst: u32,
    pixels: usize,
    tolerance: u32,
}

struct Report(Vec<Row>);

impl Report {
    fn add(&mut self, name: String, gl: &[u32], cpu: &[u32], tolerance: u32) {
        let (worst, pixels, first) = diff(gl, cpu, TARGET.0 as usize);
        eprintln!("gl_harness {name:<58} max channel diff {worst}  differing pixels {pixels}  (allowed {tolerance})");
        if worst > tolerance {
            let (x, y, g, c) = first.unwrap();
            panic!("{name}: pixel ({x}, {y}) gpu {g:08x} cpu {c:08x}");
        }
        self.0.push(Row { name, worst, pixels, tolerance });
    }
}

/// Render `f` at each scroll through one cache (slots are reused from frame to frame) and compare with the CPU.
fn series(gl: &mut Gl, rep: &mut Report, label: &str, f: &Frame, area: Rect, scale: f32, scrolls: &[(f32, f32)], tolerance: u32) {
    let mut cache = TileCache::new(CacheConfig::default());
    for (i, &scroll) in scrolls.iter().enumerate() {
        let mut cpu = chrome(TARGET.0, TARGET.1);
        f.present(&mut cpu, area, scroll, scale);
        let p = plan(&input(f, area, scroll, scale, TARGET), &SceneConfig::default());
        assert_eq!(p.cpu, None);
        let upload = if i == 0 { UploadPlan::Full } else { UploadPlan::Skip };
        let (img, _, _) = gl.render(&p, &mut cache, 1, &chrome(TARGET.0, TARGET.1), upload);
        rep.add(format!("{label} scroll ({:.1}, {:.1}) scale {scale}", scroll.0, scroll.1), &img, &cpu.data, tolerance);
    }
}

#[test]
fn tile_array_resize_reuploads_the_same_generation() {
    let Some(mut gl) = gl_or_skip(TARGET, 96) else { return };
    let tiles = tiled(&[base_spec((0, 0), (700, 1300))], 1.0, &plain);
    let frame = frame(Some(tiles), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    let scene = plan(&input(&frame, page_area(), (0.0, 0.0), 1.0, TARGET), &SceneConfig::default());
    let mut cache = TileCache::new(CacheConfig::with_mib(24));
    let canvas = chrome(TARGET.0, TARGET.1);
    let (before, first, _) = gl.render(&scene, &mut cache, 1, &canvas, UploadPlan::Full);
    assert!(first.uploads > 0);
    for slots in [0, usize::MAX] {
        assert!(gl.array.resize(&gl.comp.backend, &mut cache, slots).is_err());
        assert_eq!(cache.config().capacity_slots, 96);
        assert!(cache.resident() > 0);
    }
    for slots in [192, 1, 96] {
        gl.array.resize(&gl.comp.backend, &mut cache, slots).unwrap();
        assert_eq!(cache.resident(), 0);
        if slots == 1 { continue; }
        let (after, stats, _) = gl.render(&scene, &mut cache, 1, &canvas, UploadPlan::Skip);
        assert_eq!(stats.uploads, first.uploads);
        assert_eq!(diff(&before, &after, TARGET.0 as usize).1, 0);
        gl.array.resize(&gl.comp.backend, &mut cache, slots).unwrap();
        assert!(cache.resident() > 0);
    }
}

#[test]
fn gl_harness() {
    let Some(mut gl) = gl_or_skip(TARGET, CacheConfig::default().capacity_slots) else { return };
    let mut rep = Report(Vec::new());
    let (area, whole) = (page_area(), Rect::new(0.0, 40.0, 700.0, 800.0));

    // Base tiles: fractional DPR, scrolling mid-tile, horizontal offset.
    let origin_dev = (0, 600);
    let o = origin_for(origin_dev);
    let t = tiled(&[base_spec(origin_dev, (700, 1300))], DPR, &plain);
    let f = frame(Some(t), vec![], o, DPR, (0.0, o.1));
    let scrolls: Vec<_> = [0.0, 0.4, 37.3, 97.77, 100.77, 151.0].iter().map(|dy| (0.0, o.1 + dy)).collect();
    series(&mut gl, &mut rep, "base tiles", &f, area, DPR, &scrolls, 0);
    let t = tiled(&[base_spec((30, 600), (1000, 1300))], DPR, &plain);
    let f = frame(Some(t), vec![], (30.0 / DPR, o.1), DPR, (0.0, o.1));
    series(&mut gl, &mut rep, "base tiles, x offset", &f, area, DPR, &[(11.3, o.1 + 20.5)], 0);

    // Solid, absent and unchanged tiles and the background.
    let t = tiled(&[base_spec((0, 0), (700, 1300))], 1.0, &|_, c, r| match (c, r) {
        (0, 0) => (1, Tile::Solid(0x00_11_22_33)),
        (1, 0) => (1, Tile::Absent),
        (2, 1) => (1, Tile::Unchanged),
        (0, 2) => (1, Tile::Solid(0x00_44_55_66)),
        _ => plain(0, c, r),
    });
    let f = frame(Some(t), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    let scrolls: Vec<_> = [0.0, 100.0, 300.0, 700.0, 900.0].iter().map(|y| (0.0, *y)).collect();
    series(&mut gl, &mut rep, "solid/absent/unchanged tiles", &f, whole, 1.0, &scrolls, 0);

    // Tile layers: fixed, sticky, scroller; then a zoom the page has not repainted for.
    let specs = [
        base_spec(origin_dev, (700, 1300)),
        LayerSpec { kind: TileLayerKind::Fixed, origin: (0, 0), size: (700, 330), offset: (0, 0), sticky: None, props: None },
        LayerSpec { kind: TileLayerKind::Sticky, origin: (0, 700), size: (700, 150), offset: (0, 3), sticky: Some(sticky_anchor()), props: None },
        LayerSpec { kind: TileLayerKind::Scroller, origin: (0, 900), size: (700, 400), offset: (5, -2), sticky: None, props: None },
    ];
    let f = frame(Some(tiled(&specs, DPR, &plain)), vec![], o, DPR, (0.0, o.1 + 10.0));
    let scrolls: Vec<_> = [0.0, 0.4, 37.3, 120.0, 151.0].iter().map(|dy| (0.0, o.1 + 10.0 + dy)).collect();
    series(&mut gl, &mut rep, "fixed+sticky+scroller tile layers", &f, area, DPR, &scrolls, 1);
    series(&mut gl, &mut rep, "tile layers, zoom mismatch", &f, area, 3.0, &[(0.0, o.1 + 20.0)], 1);

    // A missing layer tile and solid layer tiles.
    let specs = [base_spec((0, 0), (700, 1300)), LayerSpec { kind: TileLayerKind::Fixed, origin: (0, 0), size: (700, 520), offset: (0, 0), sticky: None, props: None }];
    let t = tiled(&specs, 1.0, &|l, c, r| match (l, c, r) {
        (1, 1, 0) => (1, Tile::Absent),
        (1, 2, 1) => (1, Tile::Solid(0x80_40_20_10)),
        (1, 0, 1) => (1, Tile::Solid(0)),
        _ => plain(l, c, r),
    });
    let f = frame(Some(t), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    series(&mut gl, &mut rep, "layer tiles absent/solid", &f, whole, 1.0, &[(0.0, 25.0)], 1);

    // PageLayer bands and solids (fixed, sticky, scrolling); whole-pixel area and zoom mismatch.
    let t = tiled(&[base_spec(origin_dev, (700, 1300))], DPR, &plain);
    let f = frame(Some(t), page_layers(), o, DPR, (0.0, 228.0));
    let scrolls: Vec<_> = [0.0, 0.4, 37.3, 120.0, 151.0].iter().map(|dy| (0.0, o.1 + dy)).collect();
    series(&mut gl, &mut rep, "page layer bands and solids", &f, area, DPR, &scrolls, 1);
    series(&mut gl, &mut rep, "page layers, whole-pixel area, zoom mismatch", &f, whole, 2.0, &[(0.0, o.1 + 33.0)], 1);

    // Tile layers and page layers together.
    let specs = [base_spec(origin_dev, (700, 1300)), LayerSpec { kind: TileLayerKind::Fixed, origin: (0, 0), size: (700, 200), offset: (0, 0), sticky: None, props: None }];
    let f = frame(Some(tiled(&specs, DPR, &plain)), page_layers(), o, DPR, (0.0, o.1));
    series(&mut gl, &mut rep, "tile layers + page layers", &f, area, DPR, &[(0.0, o.1 + 63.3)], 1);

    // A zoomed page: magnified through a texture (a filter of the GPU's own
    // precision), with sharp tiles over it (exact).
    for (name, visual, scroll_y) in zoom_cases() {
        let f = zoomed_frame(visual.scale, 240.0);
        let (cpu, p) = zoomed(&f, visual, (0.0, scroll_y), chrome(TARGET.0, TARGET.1));
        let (img, _, _) = gl.render(&p, &mut TileCache::new(CacheConfig::default()), 1, &chrome(TARGET.0, TARGET.1), UploadPlan::Full);
        rep.add(format!("zoomed: {name}"), &img, &cpu.data, 4);
    }

    // Blurred boxes on a zoomed page.
    for (name, f, area, visual, scroll) in zoomed_boxes() {
        let (cpu, p) = zoomed_in(&f, area, visual, scroll, chrome(TARGET.0, TARGET.1));
        let (img, _, _) = gl.render(&p, &mut TileCache::new(CacheConfig::default()), 1, &chrome(TARGET.0, TARGET.1), UploadPlan::Full);
        rep.add(format!("zoomed box: {name}"), &img, &cpu.data, 5);
    }

    // Animated layers: whole moves copy, the others resample; opacity fades.
    for (name, props, offset) in animated_cases() {
        let f = animated_frame(props, offset);
        let scrolls: Vec<_> = [0.0, 37.3, 120.0].iter().map(|dy| (0.0, o.1 + dy)).collect();
        let tol = if name.contains("whole") || name == "identity" { 1 } else { 3 };
        series(&mut gl, &mut rep, &format!("animated: {name}"), &f, area, DPR, &scrolls, tol);
    }

    // The scrollbar sprite: the CPU draws it at the snapped position; the GPU within the oracle's two levels,
    // and exactly what the software executor draws.
    let t = tiled(&[base_spec((0, 0), (700, 1300))], 1.0, &plain);
    let f = frame(Some(t), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    for (rect, color) in [
        (Rect::new(688.0, 100.0, 8.0, 120.0), Color::rgba(0, 0, 0, 80)),
        (Rect::new(688.0, 300.0, 8.0, 14.0), Color::rgba(0x80, 0x80, 0x80, 140)),
        (Rect::new(688.0, 200.0, 9.0, 600.0), Color::rgba(0, 0, 0, 80)),
    ] {
        let snapped = Rect::new(rect.x.round(), rect.y.round(), rect.w.round(), rect.h.round());
        let mut cpu = chrome(TARGET.0, TARGET.1);
        f.present(&mut cpu, whole, (0.0, 0.0), 1.0);
        cpu.fill_rounded_rect(snapped, snapped.w / 2.0, color);
        let mut inp = input(&f, whole, (0.0, 0.0), 1.0, TARGET);
        inp.thumb = Some(ThumbSpec { rect, color });
        let p = plan(&inp, &SceneConfig::default());
        let mut cache = TileCache::new(CacheConfig::default());
        let (img, _, _) = gl.render(&p, &mut cache, 1, &chrome(TARGET.0, TARGET.1), UploadPlan::Full);
        let mut be = soft(chrome(TARGET.0, TARGET.1));
        execute(&mut TileCache::new(CacheConfig::default()), &p, 1, &mut be).unwrap();
        rep.add(format!("scrollbar sprite {rect:?} vs software executor"), &img, &be.out, 1);
        rep.add(format!("scrollbar sprite {rect:?} vs CPU"), &img, &cpu.data, 2);
    }

    // The CPU fallback plan: only the window texture is drawn.
    let t = tiled(&[base_spec((0, 0), (700, 900))], 1.0, &plain);
    let f = frame(Some(t), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    let mut inp = input(&f, whole, (0.0, 0.0), 1.0, TARGET);
    inp.clear.no_popups = false;
    let p = plan(&inp, &SceneConfig::default());
    let ch = chrome(TARGET.0, TARGET.1);
    let (img, s, _) = gl.render(&p, &mut TileCache::new(CacheConfig::default()), 1, &ch, UploadPlan::Full);
    assert_eq!((s.uploads, s.draws), (0, 1));
    rep.add("cpu plan: window texture only".into(), &img, &ch.data, 0);

    // Damage: one tile changes generation between frames; only it goes up and it shows.
    let gen_of = |gen: u64| move |c: i32, r: i32| if (c, r) == (1, 1) { gen } else { 1 };
    let mut cache = TileCache::new(CacheConfig::default());
    let mut prev: Option<Frame> = None;
    for (i, gen) in [1u64, 2, 3, 2].into_iter().enumerate() {
        let f = match &prev {
            None => super::page(&gen_of(gen)),
            Some(p) => super::next_page(p, &gen_of(gen)),
        };
        let mut cpu = chrome(TARGET.0, TARGET.1);
        f.present(&mut cpu, AREA, (0.0, 0.0), 1.0);
        let p = plan(&input(&f, AREA, (0.0, 0.0), 1.0, TARGET), &SceneConfig::default());
        let (img, s, _) = gl.render(&p, &mut cache, 1, &chrome(TARGET.0, TARGET.1), if i == 0 { UploadPlan::Full } else { UploadPlan::Skip });
        if i > 0 {
            assert_eq!(s.uploads, 1, "one damaged tile is one upload");
        }
        rep.add(format!("damage: tile (1,1) generation {gen}"), &img, &cpu.data, 0);
        prev = Some(f);
    }

    // Patches: the changed part of a tile goes up at its offset, read with the
    // tile's row stride, over the slot that holds the generation before.
    {
        use crate::gui::content::tiles::PatchRect;
        let mut cache = TileCache::new(CacheConfig::default());
        let mut prev = super::page(&|_, _| 1);
        let steps: [(u64, Option<(u64, PatchRect)>, u32); 4] = [(1, None, 0), (2, Some((1, super::A)), 1), (3, Some((2, super::B)), 1), (4, None, 0)];
        for (gen, patch, parts) in steps {
            let f = if gen == 1 { super::page(&|_, _| 1) } else { super::with_tile(&prev, gen, patch, 20 + gen as u32) };
            let mut cpu = chrome(TARGET.0, TARGET.1);
            f.present(&mut cpu, AREA, (0.0, 0.0), 1.0);
            let p = plan(&input(&f, AREA, (0.0, 0.0), 1.0, TARGET), &SceneConfig::default());
            let (img, s, _) = gl.render(&p, &mut cache, 1, &chrome(TARGET.0, TARGET.1), if gen == 1 { UploadPlan::Full } else { UploadPlan::Skip });
            if gen > 1 {
                assert_eq!(s.part_uploads, parts, "patch step {gen}");
                if let Some((_, r)) = patch {
                    assert_eq!(s.upload_bytes, super::rect_bytes(r));
                }
            }
            rep.add(format!("patched tile (1,1) generation {gen}"), &img, &cpu.data, 0);
            prev = f;
        }
    }

    // A small cache: the page walks down and slots are evicted and reused.
    let cfg = CacheConfig { capacity_slots: 20, prefetch_per_frame: 0 };
    let mut small = Gl::new(TARGET, 20).expect("second context");
    let f = frame(Some(tiled(&[base_spec((0, 0), (700, 3000))], 1.0, &plain)), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    let sm = Rect::new(0.0, 0.0, 700.0, 500.0);
    let mut cache = TileCache::new(cfg);
    let mut evicted = 0;
    for step in (0..=8).chain((0..=8).rev()) {
        let scroll = (0.0, step as f32 * 256.0 + 3.0);
        let mut cpu = chrome(TARGET.0, TARGET.1);
        f.present(&mut cpu, sm, scroll, 1.0);
        let p = plan(&input(&f, sm, scroll, 1.0, TARGET), &SceneConfig { prefetch_px: 0 });
        let (img, s, _) = small.render(&p, &mut cache, 1, &chrome(TARGET.0, TARGET.1), UploadPlan::Full);
        evicted += s.evicted;
        rep.add(format!("eviction walk, 20 slots, scroll {:.0}", scroll.1), &img, &cpu.data, 0);
    }
    assert!(evicted > 0, "the walk evicted tiles");

    eprintln!("gl_harness: {} cases, worst channel diff {}, differing pixels in total {}", rep.0.len(), rep.0.iter().map(|r| r.worst).max().unwrap(), rep.0.iter().map(|r| r.pixels).sum::<usize>());
    assert!(rep.0.iter().all(|r| r.worst <= r.tolerance));
}

/// Present cost per frame: scroll, fixed layers and damage scenes, three runs
/// each, with the CPU `Frame::present` of the same frames beside them.
/// `cargo test --profile ci -p rabbithole --bin rabbithole gl_bench -- --ignored --nocapture`
#[test]
#[ignore]
fn gl_bench() {
    let Some(mut gl) = gl_or_skip(TARGET, CacheConfig::default().capacity_slots) else { return };
    const FRAMES: usize = 120;
    let pageh = 6000u32;
    let base = tiled(&[base_spec((0, 0), (700, pageh))], 1.0, &plain);
    let scroll_frame = frame(Some(base), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    let specs = [base_spec((0, 0), (700, pageh)), LayerSpec { kind: TileLayerKind::Fixed, origin: (0, 0), size: (700, 200), offset: (0, 0), sticky: None, props: None }];
    let fixed_frame = frame(Some(tiled(&specs, 1.0, &plain)), page_layers(), (0.0, 0.0), 1.0, (0.0, 0.0));
    let ch = chrome(TARGET.0, TARGET.1);
    println!("gl_bench {} window {}x{} area {:?} frames per run {FRAMES}", gl.description, TARGET.0, TARGET.1, AREA);
    println!("{:<8} {:>3} {:>10} {:>10} {:>10} {:>8} {:>7} {:>6} {:>10}", "scene", "run", "submit ms", "total ms", "cpu ms", "uploads", "draws", "binds", "upl KiB");
    for (name, f) in [("scroll", &scroll_frame), ("fixed", &fixed_frame)] {
        for run in 1..=3 {
            let mut cache = TileCache::new(CacheConfig::default());
            let (mut sub, mut tot, mut cpu_ms, mut up, mut dr, mut bi, mut kb) = (0.0, 0.0, 0.0, 0u64, 0u64, 0u64, 0usize);
            for i in 0..FRAMES {
                let scroll = (0.0, i as f32 * 7.0);
                let t = Instant::now();
                let mut c = chrome(TARGET.0, TARGET.1);
                f.present(&mut c, AREA, scroll, 1.0);
                cpu_ms += t.elapsed().as_secs_f64() * 1e3;
                let p = plan(&input(f, AREA, scroll, 1.0, TARGET), &SceneConfig::default());
                let (_, s, tm) = gl.render(&p, &mut cache, 1, &ch, if i == 0 { UploadPlan::Full } else { UploadPlan::Skip });
                sub += tm.submit_us / 1e3;
                tot += tm.total_us / 1e3;
                up += s.uploads as u64;
                dr += s.draws as u64;
                bi += s.binds as u64;
                kb += s.upload_bytes / 1024;
            }
            let n = FRAMES as f64;
            println!("{name:<8} {run:>3} {:>10.3} {:>10.3} {:>10.3} {:>8.2} {:>7.2} {:>6.2} {:>10.1}", sub / n, tot / n, cpu_ms / n, up as f64 / n, dr as f64 / n, bi as f64 / n, kb as f64 / n);
        }
    }
    for run in 1..=3 {
        let mut cache = TileCache::new(CacheConfig::default());
        let mut prev: Option<Frame> = None;
        let (mut sub, mut tot, mut cpu_ms, mut up, mut dr, mut bi, mut kb) = (0.0, 0.0, 0.0, 0u64, 0u64, 0u64, 0usize);
        for i in 0..FRAMES {
            let gen = i as u64 + 1;
            let g = move |c: i32, r: i32| if (c, r) == (1, 1) { gen } else { 1 };
            let f = match &prev {
                None => super::page(&g),
                Some(p) => super::next_page(p, &g),
            };
            let t = Instant::now();
            let mut c = chrome(TARGET.0, TARGET.1);
            f.present(&mut c, AREA, (0.0, 0.0), 1.0);
            cpu_ms += t.elapsed().as_secs_f64() * 1e3;
            let p = plan(&input(&f, AREA, (0.0, 0.0), 1.0, TARGET), &SceneConfig::default());
            let (_, s, tm) = gl.render(&p, &mut cache, 1, &ch, if i == 0 { UploadPlan::Full } else { UploadPlan::Skip });
            sub += tm.submit_us / 1e3;
            tot += tm.total_us / 1e3;
            up += s.uploads as u64;
            dr += s.draws as u64;
            bi += s.binds as u64;
            kb += s.upload_bytes / 1024;
            prev = Some(f);
        }
        let n = FRAMES as f64;
        println!("{:<8} {run:>3} {:>10.3} {:>10.3} {:>10.3} {:>8.2} {:>7.2} {:>6.2} {:>10.1}", "damage", sub / n, tot / n, cpu_ms / n, up as f64 / n, dr as f64 / n, bi as f64 / n, kb as f64 / n);
    }
    println!("gl_bench note: 'total' includes glFinish and, per frame, the readback is excluded; on a software renderer it measures the CPU rasterizer, not a GPU.");
}

/// Boxes that filter what is below them: the blur of the GPU against that of the CPU, which
/// round differently and reduce the picture differently at its edges.
#[test]
fn gl_live_boxes() {
    let Some(mut gl) = gl_or_skip(TARGET, CacheConfig::default().capacity_slots) else { return };
    let mut rep = Report(Vec::new());
    for (name, f, scrolls, area) in super::live_boxes() {
        series(&mut gl, &mut rep, name, &f, area, DPR, &scrolls, 2);
        // The page area again without a box: the textures of the box leave nothing behind.
        let plain = frame(Some(tiled(&[base_spec((0, 0), (700, 1300))], 1.0, &plain)), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
        series(&mut gl, &mut rep, "a page without boxes after it", &plain, area, 1.0, &[(0.0, 33.0)], 0);
    }
}

/// The trial blur: a driver that blurs well passes and leaves nothing behind; one that blurs wrong
/// or cannot is found out, and a frame it fails in still shows all but the box.
#[test]
fn gl_trial_blur() {
    use super::super::{blur::BROKEN, blur_check::check};
    let Some(mut gl) = gl_or_skip(TARGET, CacheConfig::default().capacity_slots) else { return };
    let page = frame(Some(tiled(&[base_spec((0, 0), (700, 1300))], 1.0, &plain)), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    let mut rep = Report(Vec::new());
    // (A part of the window's picture that changes right after it reaches the screen.)
    let ch = chrome(TARGET.0, TARGET.1);
    let p = plan(&input(&page, page_area(), (0.0, 0.0), 1.0, TARGET), &SceneConfig::default());
    let mut cache = TileCache::new(CacheConfig::default());
    gl.render(&p, &mut cache, 1, &ch, UploadPlan::Full);
    assert_eq!(check(&mut gl.array, &mut gl.comp.backend), Ok(()));
    let mut changed = chrome(TARGET.0, TARGET.1);
    changed.data[..TARGET.0 as usize].fill(0x12_3456);
    let row = gl.render(&p, &mut cache, 1, &changed, UploadPlan::Rect(crate::gui::present_damage::DRect { x: 0, y: 0, w: TARGET.0 as usize, h: 1 })).0;
    assert!(row[..TARGET.0 as usize].iter().all(|&q| q == 0x12_3456), "{:06x}", row[0]);
    series(&mut gl, &mut rep, "a page after the trial", &page, page_area(), 1.0, &[(0.0, 33.0)], 0);
    for (broken, says) in [(1, "levels off"), (2, "a surface the test refuses")] {
        // (Another context: this one has its surfaces already.)
        if broken == 2 { drop(gl); gl = Gl::new(TARGET, CacheConfig::default().capacity_slots).expect("second context"); }
        BROKEN.set(broken);
        let got = check(&mut gl.array, &mut gl.comp.backend);
        BROKEN.set(0);
        assert!(got.as_ref().is_err_and(|e| e.contains(says)), "{broken}: {got:?}");
        assert_eq!(gl.comp.backend.target_framebuffer(), Some(gl.fbo));
        series(&mut gl, &mut rep, "a page after a failed trial", &page, page_area(), 1.0, &[(0.0, 33.0)], 0);
    }
    // In a frame: what is below the box and beside it is drawn, the box is left out.
    let (_, f, scrolls, area) = super::live_boxes().into_iter().next().unwrap();
    let p = plan(&input(&f, area, scrolls[0], DPR, TARGET), &SceneConfig::default());
    assert!(!p.backdrops.is_empty());
    let mut without = p.clone();
    without.quads.retain(|q| !matches!(q.source, super::super::scene::Source::Backdrop(_)));
    let mut be = soft(chrome(TARGET.0, TARGET.1));
    execute(&mut TileCache::new(CacheConfig::default()), &without, 1, &mut be).unwrap();
    BROKEN.set(2);
    let ch = chrome(TARGET.0, TARGET.1);
    gl.fails = true;
    let (img, ..) = gl.render(&p, &mut TileCache::new(CacheConfig::default()), 1, &ch, UploadPlan::Full);
    BROKEN.set(0);
    rep.add("a frame whose blur failed".into(), &img, &be.out, 1);
}

/// Children and video composed in patches, uploaded as the window texture,
/// drawn by the GL backend over the tiles: equal to the whole page on the CPU.
#[test]
fn gl_patches() {
    let Some(mut gl) = gl_or_skip(TARGET, CacheConfig::default().capacity_slots) else { return };
    let mut rep = Report(Vec::new());
    let area = super::whole_area();
    let to_rects = |p: &[IRect]| -> Vec<Rect> { p.iter().map(|r| Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32)).collect() };

    // A child over its marker, partly under a fixed layer, at several scrolls.
    let f = super::marked_frame();
    let mut child = super::child_canvas(200, 150);
    let mut cache = TileCache::new(CacheConfig::default());
    let mut tracker = crate::gui::present_damage::DamageTracker::default();
    for (i, scroll_y) in [100.0f32, 100.0, 100.0, 131.7].into_iter().enumerate() {
        let at = (300, 380);
        let clip = Rect::new(300.0, 380.0, 200.0, 150.0);
        let mut cpu = chrome(TARGET.0, TARGET.1);
        f.present(&mut cpu, area, (0.0, scroll_y), 1.0);
        if i == 2 {
            // Change just one visible child pixel while the page and chrome stay still.
            let (x, y) = (0..150).flat_map(|y| (0..200).map(move |x| (x, y))).find(|&(x, y)| {
                let idx = (at.1 as usize + y) * TARGET.0 as usize + at.0 as usize + x;
                cpu.data[idx] & 0xff_ffff == super::MARKER
            }).expect("visible child pixel");
            child.data[y * 200 + x] ^= 0xff_ffff;
        }
        super::put_child(&mut cpu, &child, at, clip);
        let patches = super::irects(&[clip]);
        let mut win = chrome(TARGET.0, TARGET.1);
        f.present_patches(&mut win, area, &to_rects(&patches), (0.0, scroll_y), 1.0);
        super::put_child(&mut win, &child, at, clip);
        let mut inp = input(&f, area, (0.0, scroll_y), 1.0, TARGET);
        inp.patch = PatchInfo { rects: &patches, video_patched: false };
        let p = plan(&inp, &SceneConfig::default());
        assert_eq!(p.cpu, None);
        let job = super::super::ui::SceneJob { plan: p, epoch: 1, patches };
        let size = (TARGET.0 as usize, TARGET.1 as usize);
        let dirty = super::super::ui::window_damage(&mut tracker, &win.data, size, 1, Some(&job), None);
        let upload = super::super::plan::window_upload(dirty, size, i > 0);
        if i == 1 { assert_eq!(upload, UploadPlan::Skip); }
        if i == 2 { assert_eq!(super::super::plan::plan_bytes(upload, size), 4); }
        let (img, _, _) = gl.render(&job.plan, &mut cache, 1, &win, upload);
        rep.add(format!("child patch {i} scroll {scroll_y}"), &img, &cpu.data, 0);
    }

    // A video scaled by the CPU inside its patch.
    for (dest, size, pixelated) in [
        (Rect::new(100.0, 400.0, 320.0, 180.0), (160, 90), false),
        (Rect::new(100.5, 400.25, 300.0, 169.5), (320, 180), false),
        (Rect::new(90.0, 420.0, 330.0, 190.0), (160, 90), true),
    ] {
        let f = super::video_frame(dest, size, pixelated);
        let scroll = (0.0, 100.0);
        let mut cpu = chrome(TARGET.0, TARGET.1);
        f.present(&mut cpu, area, scroll, 1.0);
        let patches = super::irects(&f.video_rects(area, scroll, 1.0));
        let mut win = chrome(TARGET.0, TARGET.1);
        f.present_patches(&mut win, area, &to_rects(&patches), scroll, 1.0);
        let mut inp = input(&f, area, scroll, 1.0, TARGET);
        inp.patch = PatchInfo { rects: &patches, video_patched: true };
        let p = plan(&inp, &SceneConfig::default());
        assert_eq!(p.cpu, None);
        let mut cache = TileCache::new(CacheConfig::default());
        let (img, _, _) = gl.render(&p, &mut cache, 1, &win, UploadPlan::Full);
        rep.add(format!("video patch {dest:?} {size:?}"), &img, &cpu.data, 0);
    }
}
