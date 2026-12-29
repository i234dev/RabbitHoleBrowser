//! The software oracle: a plan executed on the CPU must give, pixel for
//! pixel, what `Frame::present` gives. Plus the behaviour tests of the
//! planner and the cache against a recording backend.

use super::exec::{execute, Batch, FrameStats, PathTaken, SceneBackend, Target};
use super::soft::{compose, SoftBackend};
use super::scene::*;
use super::tile_cache::{CacheConfig, CacheError, TileCache};
use crate::gui::content::tiles::TILE_PIXELS;
use crate::gui::content::tiles::{LayerProps, PatchRect, PatchStep};
use crate::gui::content::{clip_ints, TileStore};
use crate::gui::magnify::{sharp, Magnify, Sharp};
use crate::gui::visual::Visual;
use crate::gui::content::{Frame, LayerInfo, LayerTree, Pixels, TileBuf, TileData, TileKey, TileLayerKind, TileUpdate, TiledFrame};
use rabbithole_engine::gfx::{Canvas, Color, Rect};
use rabbithole_engine::layout::display_list::StickyAnchor;
use rabbithole_engine::layout::paint::{LayerMotion, PageLayer, RasterForeground, SolidBand};
use rabbithole_engine::layout::StickyPatch;
use rabbithole_engine::style::{Edges, Length};
use std::sync::Arc;

// ---------------------------------------------------------------- backends

/// Remembers the draws.
#[derive(Default)]
struct Recorder {
    uploads: Vec<(u32, u32, u32)>,
    /// (slot, x, y, w, h) of every upload.
    rects: Vec<(u32, u32, u32, u32, u32)>,
    batches: Vec<(Target, Blend, usize)>,
    slots: u32,
}

impl SceneBackend for Recorder {
    fn reserve_slots(&mut self, n: u32) {
        self.slots = self.slots.max(n);
    }
    fn upload(&mut self, slot: u32, x: u32, y: u32, w: u32, h: u32, _: &[u32], _: usize) {
        self.uploads.push((slot, w, h));
        self.rects.push((slot, x, y, w, h));
    }
    fn begin(&mut self, _: (u32, u32), _: bool, _: bool) {
        self.batches.clear();
    }
    fn backdrop(&mut self, _: u16, _: &PlanBackdrop) {}
    fn draw(&mut self, b: &Batch) {
        self.batches.push((b.target, b.blend, b.instances.len()));
    }
    fn magnify(&mut self, _: &crate::gui::magnify::Magnify) {}
    fn end(&mut self) {}
}

fn soft(window: Canvas) -> SoftBackend {
    let (w, h) = (window.width as usize, window.height as usize);
    SoftBackend::new(window.data, w, h, Some(0x00ff_00ff))
}

fn out_canvas(be: &SoftBackend) -> Canvas {
    let n = be.out.len();
    let w = TARGET.0 as usize;
    Canvas::from_pixels(w as u32, (n / w) as u32, be.out.clone())
}

// ---------------------------------------------------------------- fixtures

#[derive(Clone, Copy)]
enum Tile {
    /// Pixels derived from the seed.
    Pix(u32),
    Solid(u32),
    Absent,
    Unchanged,
}

fn noise(seed: u32, i: u32) -> u32 {
    let mut v = seed.wrapping_mul(0x9e37_79b1) ^ i.wrapping_mul(0x85eb_ca6b);
    v ^= v >> 15;
    v = v.wrapping_mul(0x2c1b_3c6d);
    v ^ (v >> 12)
}

/// A base tile: `0x00RRGGBB`.
fn base_pixels(seed: u32) -> TileBuf {
    TileBuf::owned(Arc::new((0..TILE_PIXELS as u32).map(|i| noise(seed, i) & 0xff_ffff).collect())).unwrap()
}

/// A layer tile: premultiplied ARGB with transparent, translucent and
/// opaque regions.
fn layer_pixels(seed: u32) -> TileBuf {
    let px = (0..TILE_PIXELS as u32)
        .map(|i| {
            let (x, y) = (i % 256, i / 256);
            let a = match ((x / 32) + (y / 32) * 3 + seed) % 4 {
                0 => 0,
                1 => 255,
                _ => noise(seed, i) & 255,
            };
            let n = noise(seed ^ 0x55, i);
            let ch = |s: u32| ((n >> s) & 255) * a / 255;
            a << 24 | ch(16) << 16 | ch(8) << 8 | ch(0)
        })
        .collect();
    TileBuf::owned(Arc::new(px)).unwrap()
}

struct LayerSpec {
    kind: TileLayerKind,
    origin: (i32, i32),
    size: (u32, u32),
    offset: (i32, i32),
    sticky: Option<StickyAnchor>,
    props: Option<LayerProps>,
}

fn base_spec(origin: (i32, i32), size: (u32, u32)) -> LayerSpec {
    LayerSpec { kind: TileLayerKind::Base, origin, size, offset: (0, 0), sticky: None, props: None }
}

fn tiled(specs: &[LayerSpec], scale: f32, what: &dyn Fn(usize, i32, i32) -> (u64, Tile)) -> TiledFrame {
    let layers: Vec<LayerInfo> = specs
        .iter()
        .enumerate()
        .map(|(i, s)| LayerInfo { id: i as u16, kind: s.kind, origin_dev: s.origin, size_dev: s.size, offset_dev: s.offset, opaque: i == 0, sticky: s.sticky, props: s.props, backdrop: None })
        .collect();
    let tree = Arc::new(LayerTree { layers, scale, background: Color::WHITE });
    let mut updates = Vec::new();
    for (i, info) in tree.layers.iter().enumerate() {
        let (c0, c1, r0, r1) = info.grid();
        for r in r0..=r1 {
            for c in c0..=c1 {
                let (gen, t) = what(i, c, r);
                let data = match t {
                    Tile::Pix(seed) if i == 0 || info.kind.is_detail() => TileData::Pixels(base_pixels(seed)),
                    Tile::Pix(seed) => TileData::Pixels(layer_pixels(seed)),
                    Tile::Solid(p) => TileData::Solid(p),
                    Tile::Unchanged => TileData::Unchanged,
                    Tile::Absent => continue,
                };
                updates.push(TileUpdate { key: TileKey { layer: i as u16, col: c, row: r }, gen, data, patch: None });
            }
        }
    }
    TiledFrame::new(tree, updates)
}

fn seed_of(layer: usize, c: i32, r: i32) -> u32 {
    (layer as u32) * 1000 + (c as u32).wrapping_mul(31) + (r as u32).wrapping_mul(7919)
}

fn plain(layer: usize, c: i32, r: i32) -> (u64, Tile) {
    (1, Tile::Pix(seed_of(layer, c, r)))
}

fn frame(tiles: Option<TiledFrame>, layers: Vec<Arc<PageLayer>>, origin: (f32, f32), scale: f32, scroll: (f32, f32)) -> Frame {
    Frame {
        seq: 1,
        video: Vec::new(),
        layers,
        raster_timing: None,
        canvas: Arc::new(Pixels::default()),
        tiles,
        origin,
        scale,
        scroll,
        #[cfg(target_os = "android")]
        hold_scroll: false,
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        remote_revision: 0,
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        mattes: Default::default(),
        backdrop: Default::default(),
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        unders: Default::default(),
        content: (700.0, 5000.0), min_scroll_x: 0.0,
        background: Color::rgb(0xf4, 0xe9, 0xd8),
        scroll_containers: Arc::new(Vec::new()), touch_areas: Default::default(),
        blocked_buttons: Arc::new(Vec::new()),
    }
}

/// What the CPU painted in the window before the page: a pattern.
fn chrome(w: u32, h: u32) -> Canvas {
    let mut c = Canvas::new(w, h);
    for (i, p) in c.data.iter_mut().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        *p = (x * 3 + y * 5) & 0xff | ((x ^ y) & 0xff) << 8 | 0x40 << 16;
    }
    c
}

fn input<'a>(frame: &'a Frame, area: Rect, scroll: (f32, f32), scale: f32, target: (u32, u32)) -> SceneInput<'a> {
    SceneInput { frame: Some(frame), scroll, scale, area, target, tab: 7, clear: Clearances::all(), thumb: None, patch: PatchInfo::default(), zoom: None }
}

fn first_diff(a: &Canvas, b: &Canvas) -> Option<(u32, u32, u32, u32)> {
    a.data.iter().zip(&b.data).position(|(x, y)| x != y).map(|i| (i as u32 % a.width, i as u32 / a.width, a.data[i], b.data[i]))
}

/// The plan, executed in software, equals `Frame::present`.
fn check(f: &Frame, area: Rect, scroll: (f32, f32), scale: f32, target: (u32, u32)) -> (ScenePlan, FrameStats) {
    let mut cpu = chrome(target.0, target.1);
    f.present(&mut cpu, area, scroll, scale);
    let plan = plan(&input(f, area, scroll, scale, target), &SceneConfig::default());
    assert_eq!(plan.cpu, None, "the GPU may draw this");
    let mut be = soft(chrome(target.0, target.1));
    let mut cache = TileCache::new(CacheConfig::default());
    let stats = execute(&mut cache, &plan, 1, &mut be).expect("fits");
    if let Some((x, y, got, want)) = first_diff(&out_canvas(&be), &cpu) {
        panic!("pixel ({x}, {y}): gpu {got:08x}, cpu {want:08x} (scroll {scroll:?}, scale {scale})");
    }
    assert_eq!(stats.path, PathTaken::Gpu);
    (plan, stats)
}

const DPR: f32 = 2.625;
const TARGET: (u32, u32) = (700, 900);

fn page_area() -> Rect {
    // A fractional top, like a mobile chrome at 2.625.
    Rect::new(0.0, 40.5, 700.0, 800.2)
}

fn origin_for(dev: (i32, i32)) -> (f32, f32) {
    (dev.0 as f32 / DPR, dev.1 as f32 / DPR)
}

/// A page with a fixed layer and the sharp tiles of a zoom of `sharp` at
/// (50, 100) CSS px in the viewport, painted at page scroll `scroll_y`.
fn zoomed_frame(sharp: f32, scroll_y: f32) -> Frame {
    let page = ((50.0 * DPR * sharp) as i32, ((scroll_y + 100.0) * DPR * sharp) as i32);
    let start = (page.0.div_euclid(256) * 256, page.1.div_euclid(256) * 256);
    let specs = [
        base_spec((0, 600), (700, 1300)),
        LayerSpec { kind: TileLayerKind::Fixed, origin: (0, 0), size: (700, 330), offset: (0, 0), sticky: None, props: None },
        LayerSpec { kind: TileLayerKind::Detail { scale: (DPR * sharp).to_bits(), loose: false }, origin: (start.0, start.1 - 512), size: (1024, 1280), offset: (0, 512), sticky: None, props: None },
    ];
    let t = tiled(&specs, DPR, &|l, c, r| if l == 2 && (c + r) % 5 == 0 { (1, Tile::Solid(0x00_20_40_60)) } else { plain(l, c, r) });
    frame(Some(t), vec![], origin_for((0, 600)), DPR, (0.0, scroll_y))
}

/// The CPU's picture of a zoomed page over `window`, and the plan for the GPU.
fn zoomed(f: &Frame, visual: Visual, scroll: (f32, f32), window: Canvas) -> (Canvas, ScenePlan) {
    zoomed_in(f, page_area(), visual, scroll, window)
}

fn zoomed_in(f: &Frame, area: Rect, visual: Visual, scroll: (f32, f32), window: Canvas) -> (Canvas, ScenePlan) {
    let (x0, y0, x1, y1) = clip_ints(TARGET.0, TARGET.1, area).unwrap();
    let m = Magnify::new(visual, IRect::new(x0, y0, x1 - x0, y1 - y0), DPR).unwrap();
    let mut picture = Canvas::new(TARGET.0, TARGET.1);
    f.present(&mut picture, area, scroll, DPR);
    let mut cpu = window;
    m.draw(&mut cpu, &picture);
    let tiles = sharp(f, &m, scroll, DPR, &[]);
    if let Some(s) = &tiles {
        s.draw(&mut cpu);
    }
    let mut inp = input(f, area, scroll, DPR, TARGET);
    inp.zoom = Some((m, tiles));
    let p = plan(&inp, &SceneConfig::default());
    assert_eq!(p.cpu, None);
    (cpu, p)
}

/// Page scrolls and zooms: at rest, and with the page or the screen moved
/// since the sharp tiles were painted.
fn zoom_cases() -> Vec<(&'static str, Visual, f32)> {
    let v = Visual { scale: 2.0, x: 50.0, y: 100.0 };
    vec![
        ("at rest", v, 240.0),
        ("the screen moved", Visual { x: 70.3, y: 60.9, ..v }, 240.0),
        ("the page moved under a fixed bar", Visual { y: 0.0, ..v }, 251.7),
        ("another zoom, only magnified", Visual { scale: 3.3, ..v }, 240.0),
    ]
}

// ---------------------------------------------------------------- oracle tests

#[test]
fn a_zoomed_page_is_the_same_from_tiles_as_from_the_canvas() {
    for (name, visual, scroll_y) in zoom_cases() {
        let mut f = zoomed_frame(2.0, 240.0);
        if name.ends_with("only magnified") {
            // (The CPU leaves tiles of another zoom out; the GPU scales them.)
            let t = f.tiles.take().unwrap();
            let mut tree = (*t.tree).clone();
            tree.layers.pop();
            let updates = t.updates.iter().filter(|u| u.key.layer < 2).cloned().collect();
            f.tiles = Some(TiledFrame::new(Arc::new(tree), updates));
        }
        assert!(f.tiles.as_ref().unwrap().valid());
        let (cpu, p) = zoomed(&f, visual, (0.0, scroll_y), chrome(TARGET.0, TARGET.1));
        // Only what is on screen is needed of the page itself.
        let base = p.needed.tiles.iter().filter(|t| t.key.layer == 0 && t.visible).count();
        assert!(base <= 3 * 3, "{name}: {base} base tiles");
        let mut be = soft(chrome(TARGET.0, TARGET.1));
        // (The page's texture is not cleared: whatever was in it must not show.)
        let mut cache = TileCache::new(CacheConfig::default());
        execute(&mut cache, &p, 1, &mut be).expect("fits");
        assert_eq!(first_diff(&out_canvas(&be), &cpu), None, "{name}");
    }
}

#[test]
fn sharp_tiles_give_way_to_a_fixed_bar_that_moved() {
    let f = zoomed_frame(2.0, 240.0);
    let area = IRect::new(0, 41, 700, 800);
    let m = Magnify::new(Visual { scale: 2.0, x: 50.0, y: 0.0 }, area, DPR).unwrap();
    let covered = |s: &Sharp| -> i64 { s.pieces.iter().map(|p| p.part.w as i64 * p.part.h as i64).sum() };
    let still = sharp(&f, &m, (0.0, 240.0), DPR, &[]).unwrap();
    let moved = sharp(&f, &m, (0.0, 245.0), DPR, &[]).unwrap();
    // The bar is 330 px tall: twice that on screen is left to the magnified picture.
    assert!(moved.pieces.iter().all(|p| p.part.y >= 41 + 2 * 330 - 1), "{:?}", moved.pieces.iter().map(|p| p.part).collect::<Vec<_>>());
    assert!(covered(&still) > covered(&moved));
    // A hole (a frame of another process) is left out too.
    let hole = Rect::new(200.0, 300.0, 50.0, 50.0);
    let with = sharp(&f, &m, (0.0, 240.0), DPR, &[hole]).unwrap();
    let w = m.to_window(hole);
    assert!(covered(&with) <= covered(&still) - (w.w * w.h) as i64 + 400);
}

#[test]
fn tiles_of_another_zoom_are_scaled_without_gaps() {
    let mut f = zoomed_frame(2.0, 240.0);
    for u in &mut f.tiles.as_mut().unwrap().updates {
        if u.key.layer == 2 {
            u.data = TileData::Pixels(TileBuf::owned(Arc::new(vec![0x00_12_34_56; 65536])).unwrap());
        }
    }
    for scale in [1.7, 2.35] {
        let visual = Visual { scale, x: 60.0, y: 110.0 };
        let (_, p) = zoomed(&f, visual, (0.0, 240.0), chrome(TARGET.0, TARGET.1));
        let mut be = soft(chrome(TARGET.0, TARGET.1));
        execute(&mut TileCache::new(CacheConfig::default()), &p, 1, &mut be).expect("fits");
        let out = out_canvas(&be);
        let (x0, y0, x1, y1) = p.zoom.as_ref().unwrap().quads.iter().filter(|q| q.xf.is_some())
            .fold((i32::MAX, i32::MAX, 0, 0), |b, q| (b.0.min(q.dest.x), b.1.min(q.dest.y), b.2.max(q.dest.right()), b.3.max(q.dest.bottom())));
        assert!(x1 - x0 > 400 && y1 - y0 > 400, "{x0},{y0},{x1},{y1}");
        for y in y0..y1 {
            for x in x0..x1 {
                assert_eq!(out.data[(y * 700 + x) as usize] & 0xff_ffff, 0x12_34_56, "({x}, {y}) at {scale}");
            }
        }
    }
}

#[test]
fn base_tiles_at_scrolls_mid_tile_and_fractional_dpr() {
    let origin_dev = (0, 600);
    let t = tiled(&[base_spec(origin_dev, (700, 1300))], DPR, &plain);
    let o = origin_for(origin_dev);
    let f = frame(Some(t), vec![], o, DPR, (0.0, o.1));
    for dy in [0.0, 0.4, 37.3, 97.77, 100.77, 151.0] {
        check(&f, page_area(), (0.0, o.1 + dy), DPR, TARGET);
    }
    // Scrolling ahead of the content's own scroll, horizontal too.
    let t = tiled(&[base_spec((30, 600), (1000, 1300))], DPR, &plain);
    let f = frame(Some(t), vec![], (30.0 / DPR, o.1), DPR, (0.0, o.1));
    check(&f, page_area(), (11.3, o.1 + 20.5), DPR, TARGET);
}

#[test]
fn solid_absent_and_unchanged_tiles_and_the_background() {
    let t = tiled(&[base_spec((0, 0), (700, 1300))], 1.0, &|_, c, r| match (c, r) {
        (0, 0) => (1, Tile::Solid(0x00_11_22_33)),
        (1, 0) => (1, Tile::Absent),
        (2, 1) => (1, Tile::Unchanged),
        (0, 2) => (1, Tile::Solid(0x00_44_55_66)),
        _ => plain(0, c, r),
    });
    let f = frame(Some(t), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    // A whole-pixel area: the background fill is exact.
    let area = Rect::new(0.0, 40.0, 700.0, 800.0);
    for y in [0.0, 100.0, 300.0, 700.0] {
        let (p, _) = check(&f, area, (0.0, y), 1.0, TARGET);
        assert!(p.stats.absent > 0 || y > 300.0);
    }
    // Scrolled so the frame ends inside the area.
    check(&f, area, (0.0, 900.0), 1.0, TARGET);
}

fn sticky_anchor() -> StickyAnchor {
    StickyAnchor { border: Rect::new(0.0, 300.0, 260.0, 40.0), margin: Rect::new(0.0, 300.0, 260.0, 40.0), container: Rect::new(0.0, 0.0, 266.0, 4000.0), viewport: (266.0, 342.0), inset: [Some(10.0), None, None, None] }
}

fn patch_of(a: &StickyAnchor) -> StickyPatch {
    let [top, right, bottom, left] = a.inset.map(|v| v.map_or(Length::Auto, Length::Px));
    StickyPatch { item: 0, scope: 0, margin_rect: a.margin, border_rect: a.border, cb: a.container, inset: Edges { top, right, bottom, left }, bounds: a.border, port: None }
}

#[test]
fn tile_layers_fixed_sticky_and_scrolling() {
    let origin_dev = (0, 600);
    let o = origin_for(origin_dev);
    let specs = [
        base_spec(origin_dev, (700, 1300)),
        LayerSpec { kind: TileLayerKind::Fixed, origin: (0, 0), size: (700, 330), offset: (0, 0), sticky: None, props: None },
        LayerSpec { kind: TileLayerKind::Sticky, origin: (0, 700), size: (700, 150), offset: (0, 3), sticky: Some(sticky_anchor()), props: None },
        LayerSpec { kind: TileLayerKind::Scroller, origin: (0, 900), size: (700, 400), offset: (5, -2), sticky: None, props: None },
    ];
    let t = tiled(&specs, DPR, &plain);
    let f = frame(Some(t), vec![], o, DPR, (0.0, o.1 + 10.0));
    for dy in [0.0, 0.4, 37.3, 120.0, 151.0] {
        let (p, _) = check(&f, page_area(), (0.0, o.1 + 10.0 + dy), DPR, TARGET);
        assert!(p.stats.tile_quads > 0);
    }
    // A zoom the page has not repainted for: the old scale places everything.
    check(&f, page_area(), (0.0, o.1 + 20.0), 3.0, TARGET);
}

/// Pages with a box that filters what is below it: (name, frame, scrolls, page area).
fn live_boxes() -> Vec<(&'static str, Frame, Vec<(f32, f32)>, Rect)> {
    use rabbithole_engine::layout::paint::LiveBackdrop;
    use rabbithole_engine::style::FilterOp as F;
    let o = origin_for((0, 600));
    let specs = [
        base_spec((0, 600), (700, 1300)),
        // Something of its own below the box, that does not move with the page.
        LayerSpec { kind: TileLayerKind::Fixed, origin: (0, 0), size: (700, 200), offset: (0, 0), sticky: None, props: None },
        LayerSpec { kind: TileLayerKind::Fixed, origin: (0, 0), size: (700, 900), offset: (0, 0), sticky: None, props: None },
    ];
    // Bars of plain colors with hard edges; the layer over the box is mostly clear.
    let look = |l: usize, c: i32, r: i32| match l {
        0 => (1, Tile::Solid([0x00_20_30_40, 0x00_f0_e0_d0, 0x00_c0_20_30, 0x00_10_90_50, 0x00_ff_ff_ff][(c * 2 + r * 3).rem_euclid(5) as usize])),
        1 => (1, if c == 1 { Tile::Solid(0x80_40_20_10) } else { Tile::Absent }),
        _ => (1, if (c, r) == (0, 2) { Tile::Solid(0xff_ff_ff_ff) } else { Tile::Solid(0x40_00_00_00) }),
    };
    let round = {
        let mut cover = Vec::new();
        for y in 0..200u32 {
            let cut = 20u32.saturating_sub(y.min(199 - y));
            if cut == 0 { cover.push((400, 255)); } else { cover.extend([(cut, 0), (2, 90), (396 - 2 * cut, 255), (2, 90), (cut, 0)]); }
        }
        cover
    };
    let boxed = |x, y, w, h, filters: Vec<F>, cover: Option<Vec<(u32, u8)>>| LiveBackdrop { x, y, w, h, filters, cover: cover.unwrap_or(vec![(w * h, 255)]) };
    let scrolls: Vec<_> = [0.0, 0.4, 37.3, 97.77].iter().map(|dy| (0.0, o.1 + dy)).collect();
    [
        ("the whole page", boxed(0, 0, 700, 900, vec![F::Blur(2.0)], None)),
        ("the whole page, wide", boxed(0, 0, 700, 900, vec![F::Saturate(1.8), F::Blur(20.0)], None)),
        ("narrow", boxed(0, 0, 700, 61, vec![F::Blur(0.6), F::Brightness(0.7)], None)),
        ("round corners", boxed(101, 333, 400, 200, vec![F::Blur(4.0)], Some(round))),
    ].into_iter().map(|(name, live)| {
        assert!(live.valid((700, 900)), "{name}");
        let mut t = tiled(&specs, DPR, &look);
        let mut tree = (*t.tree).clone();
        tree.layers[2].backdrop = Some(Arc::new(live));
        t.tree = Arc::new(tree);
        (name, frame(Some(t), vec![], o, DPR, (0.0, o.1)), scrolls.clone(), Rect::new(0.0, 0.0, 700.0, 900.0))
    }).chain(std::iter::once_with(|| {
        // Part of the box lies outside the page area.
        let mut t = tiled(&specs, DPR, &look);
        let mut tree = (*t.tree).clone();
        tree.layers[2].backdrop = Some(Arc::new(boxed(0, 0, 700, 900, vec![F::Blur(3.0)], None)));
        t.tree = Arc::new(tree);
        ("cut by the page area", frame(Some(t), vec![], o, DPR, (0.0, o.1)), scrolls.clone(), Rect::new(0.0, 40.0, 700.0, 800.0))
    })).collect()
}

#[test]
fn boxes_that_filter_what_is_below_them_are_drawn_from_the_plan() {
    for (name, f, scrolls, area) in live_boxes() {
        for scroll in scrolls {
            let mut cpu = chrome(TARGET.0, TARGET.1);
            f.present(&mut cpu, area, scroll, DPR);
            let p = plan(&input(&f, area, scroll, DPR, TARGET), &SceneConfig::default());
            assert_eq!((p.cpu, p.backdrops.len()), (None, 1), "{name}");
            let mut be = soft(chrome(TARGET.0, TARGET.1));
            execute(&mut TileCache::new(CacheConfig::default()), &p, 1, &mut be).expect("fits");
            // (Round corners are mixed in shares of 255 here and of 256 there.)
            let far = be.out.iter().zip(&cpu.data).map(|(a, b)| (0..3).map(|k| (a >> (8 * k) & 255).abs_diff(b >> (8 * k) & 255)).max().unwrap()).max().unwrap();
            assert!(far <= 1, "{name} at {scroll:?}: {far}");
        }
    }
}

/// The boxes of [`live_boxes`] on a zoomed page, on screen in part: they are where the page has
/// them, and blur as far as the page's other pixels are magnified.
fn zoomed_boxes() -> Vec<(String, Frame, Rect, Visual, (f32, f32))> {
    live_boxes().into_iter().flat_map(|(name, f, scrolls, area)| {
        [(1.7, 20.0, 10.0), (3.0, 150.0, 230.0)].map(|(scale, x, y)| (format!("{name} x{scale}"), f.clone(), area, Visual { scale, x, y }, scrolls[scrolls.len() - 1]))
    }).collect()
}

#[test]
fn boxes_that_filter_what_is_below_them_are_magnified_with_the_page() {
    let mut boxes = 0;
    for (name, f, area, visual, scroll) in zoomed_boxes() {
        let (cpu, p) = zoomed_in(&f, area, visual, scroll, chrome(TARGET.0, TARGET.1));
        assert_eq!(p.cpu, None, "{name}");
        boxes += p.backdrops.len();
        let mut be = soft(chrome(TARGET.0, TARGET.1));
        execute(&mut TileCache::new(CacheConfig::default()), &p, 1, &mut be).expect("fits");
        let far = be.out.iter().zip(&cpu.data).map(|(a, b)| (0..3).map(|k| (a >> (8 * k) & 255).abs_diff(b >> (8 * k) & 255)).max().unwrap()).max().unwrap();
        assert!(far <= 1, "{name}: {far}");
    }
    assert!(boxes >= 4, "{boxes} boxes on screen");
}

#[test]
fn a_box_the_cpu_composes_is_left_to_the_patch() {
    let (_, f, scrolls, area) = live_boxes().remove(3);
    let r = f.backdrop_rects(area, scrolls[0], DPR);
    let mut inp = input(&f, area, scrolls[0], DPR, TARGET);
    let patches = irects(&r);
    inp.patch = PatchInfo { rects: &patches, video_patched: true };
    let p = plan(&inp, &SceneConfig::default());
    assert_eq!((p.cpu, p.backdrops.len(), p.stats.patch_quads), (None, 0, 1));
}

#[test]
fn layers_with_a_missing_layer_tile_and_a_solid_layer_tile() {
    let origin_dev = (0, 0);
    let specs = [base_spec(origin_dev, (700, 1300)), LayerSpec { kind: TileLayerKind::Fixed, origin: (0, 0), size: (700, 520), offset: (0, 0), sticky: None, props: None }];
    let t = tiled(&specs, 1.0, &|l, c, r| match (l, c, r) {
        (1, 1, 0) => (1, Tile::Absent),
        (1, 2, 1) => (1, Tile::Solid(0x80_40_20_10)),
        (1, 0, 1) => (1, Tile::Solid(0)),
        _ => plain(l, c, r),
    });
    let f = frame(Some(t), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    check(&f, Rect::new(0.0, 40.0, 700.0, 800.0), (0.0, 25.0), 1.0, TARGET);
}

fn band(y: usize, rows: usize, width: usize, seed: u32) -> (Rect, RasterForeground) {
    let px = (0..width * rows)
        .map(|i| {
            let a = [0u32, 255, 90, 200][(noise(seed, i as u32 / 7) % 4) as usize];
            let ch = |s: u32| ((noise(seed ^ 9, i as u32) >> s) & 255) * a / 255;
            a << 24 | ch(16) << 16 | ch(8) << 8 | ch(0)
        })
        .collect();
    (Rect::new(0.0, y as f32, width as f32, rows as f32), RasterForeground::from_parts(width, px).unwrap())
}

fn page_layers() -> Vec<Arc<PageLayer>> {
    let fixed = PageLayer::from_bands(LayerMotion::Fixed, vec![band(30, 60, 700, 1), band(400, 300, 700, 2)])
        .unwrap()
        .with_solids(vec![SolidBand::new(0, 20, 700, 0x66_30_20_10).unwrap(), SolidBand::new(100, 40, 700, 0xff_10_20_30).unwrap()])
        .unwrap();
    let a = sticky_anchor();
    let sticky = PageLayer::from_bands(LayerMotion::Sticky { patch: patch_of(&a), viewport: a.viewport, at: (0.0, 228.0) }, vec![band(700, 120, 520, 3)]).unwrap();
    let scrolling = PageLayer::from_bands(LayerMotion::Scroll, vec![band(950, 30, 700, 4), band(1000, 280, 700, 5)]).unwrap();
    vec![Arc::new(fixed), Arc::new(sticky), Arc::new(scrolling)]
}

#[test]
fn page_layer_bands_and_solids_fixed_sticky_scroll() {
    let origin_dev = (0, 600);
    let o = origin_for(origin_dev);
    let t = tiled(&[base_spec(origin_dev, (700, 1300))], DPR, &plain);
    let f = frame(Some(t), page_layers(), o, DPR, (0.0, 228.0));
    for dy in [0.0, 0.4, 37.3, 120.0, 151.0] {
        let (p, _) = check(&f, page_area(), (0.0, o.1 + dy), DPR, TARGET);
        assert!(p.stats.piece_quads > 0 && p.stats.solid_quads > 0);
    }
    // Whole-pixel area and zoom mismatch.
    check(&f, Rect::new(0.0, 40.0, 700.0, 800.0), (0.0, o.1 + 33.0), 2.0, TARGET);
}

#[test]
fn tile_layers_and_page_layers_together() {
    let origin_dev = (0, 600);
    let o = origin_for(origin_dev);
    let specs = [base_spec(origin_dev, (700, 1300)), LayerSpec { kind: TileLayerKind::Fixed, origin: (0, 0), size: (700, 200), offset: (0, 0), sticky: None, props: None }];
    let t = tiled(&specs, DPR, &plain);
    let f = frame(Some(t), page_layers(), o, DPR, (0.0, o.1));
    check(&f, page_area(), (0.0, o.1 + 63.3), DPR, TARGET);
}

#[test]
fn the_scrollbar_thumb_is_the_cpu_one_within_a_snapped_pixel() {
    let t = tiled(&[base_spec((0, 0), (700, 1300))], 1.0, &plain);
    let f = frame(Some(t), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    let area = Rect::new(0.0, 40.0, 700.0, 800.0);
    for (rect, color) in [
        (Rect::new(688.0, 100.0, 8.0, 120.0), Color::rgba(0, 0, 0, 80)),
        (Rect::new(688.0, 300.0, 8.0, 14.0), Color::rgba(0x80, 0x80, 0x80, 140)),
        (Rect::new(688.0, 200.0, 9.0, 600.0), Color::rgba(0, 0, 0, 80)),
    ] {
        // CPU: the page, then the thumb at the snapped position.
        let snapped = Rect::new(rect.x.round(), rect.y.round(), rect.w.round(), rect.h.round());
        let mut cpu = chrome(TARGET.0, TARGET.1);
        f.present(&mut cpu, area, (0.0, 0.0), 1.0);
        cpu.fill_rounded_rect(snapped, snapped.w / 2.0, color);
        let mut inp = input(&f, area, (0.0, 0.0), 1.0, TARGET);
        inp.thumb = Some(ThumbSpec { rect, color });
        let plan = plan(&inp, &SceneConfig::default());
        assert!(plan.needed.sprites.len() == if snapped.h > snapped.w + 1.0 && snapped.h > 2.0 * ((snapped.w + 1.0) / 2.0).floor() { 2 } else { 1 } || plan.needed.sprites.len() >= 1);
        let mut be = soft(chrome(TARGET.0, TARGET.1));
        let mut cache = TileCache::new(CacheConfig::default());
        execute(&mut cache, &plan, 1, &mut be).unwrap();
        let worst = be.out.iter().zip(&cpu.data).map(|(a, b)| (0..3).map(|s| ((a >> (s * 8)) & 255).abs_diff((b >> (s * 8)) & 255)).max().unwrap()).max().unwrap();
        assert!(worst <= 2, "thumb {rect:?}: channel difference {worst}");
    }
}

// ---------------------------------------------------------------- decisions

#[test]
fn the_cpu_composes_unless_everything_is_proven() {
    let facts = Facts { has_frame: true, tiled: true, tree_ok: true, animated: false, video_now: false };
    assert_eq!(cpu_reason(&facts, &Clearances::all()), None);
    assert_eq!(cpu_reason(&facts, &Clearances::default()), Some(CpuReason::Embeds));
    assert_eq!(cpu_reason(&Facts { has_frame: false, ..facts }, &Clearances::all()), Some(CpuReason::NoFrame));
    assert_eq!(cpu_reason(&Facts { tiled: false, ..facts }, &Clearances::all()), Some(CpuReason::CanvasFrame));
    assert_eq!(cpu_reason(&Facts { tree_ok: false, ..facts }, &Clearances::all()), Some(CpuReason::InvalidTree));
    assert_eq!(cpu_reason(&Facts { animated: true, ..facts }, &Clearances::all()), Some(CpuReason::Unproven("animated-layers")));
    assert_eq!(cpu_reason(&Facts { video_now: true, ..facts }, &Clearances::all()), Some(CpuReason::Video));
    assert_eq!(cpu_reason(&facts, &Clearances { no_embeds: false, ..Clearances::all() }), Some(CpuReason::Embeds));
    // Every overlay on its own sends the frame to the CPU.
    let c = Clearances::all();
    for (clear, name) in [
        (Clearances { no_placeholders: false, ..c }, "placeholders"),
        (Clearances { no_isolation_notice: false, ..c }, "isolation-notice"),
        (Clearances { no_button_press: false, ..c }, "button-press"),
        (Clearances { no_notice_bars: false, ..c }, "notice-bars"),
        (Clearances { no_toasts: false, ..c }, "toasts"),
        (Clearances { no_popups: false, ..c }, "popups"),
        (Clearances { no_debug_overlays: false, ..c }, "debug-overlays"),
    ] {
        assert_eq!(cpu_reason(&facts, &clear), Some(CpuReason::Unproven(name)));
    }
}

#[test]
fn a_cpu_plan_shows_only_the_window() {
    let t = tiled(&[base_spec((0, 0), (700, 900))], 1.0, &plain);
    let f = frame(Some(t), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    let area = Rect::new(0.0, 40.0, 700.0, 800.0);
    let mut inp = input(&f, area, (0.0, 0.0), 1.0, TARGET);
    inp.clear.no_popups = false;
    let p = plan(&inp, &SceneConfig::default());
    assert_eq!(p.cpu, Some(CpuReason::Unproven("popups")));
    assert_eq!(p.quads.len(), 1);
    assert_eq!(p.quads[0].source, Source::Window);
    assert!(p.needed.tiles.is_empty());
    // Executed: no uploads, one window draw, the CPU's pixels.
    let mut be = soft(chrome(TARGET.0, TARGET.1));
    let mut cache = TileCache::new(CacheConfig::default());
    let s = execute(&mut cache, &p, 1, &mut be).unwrap();
    assert_eq!((s.uploads, s.draws), (0, 1));
    assert_eq!(s.path, PathTaken::Cpu(CpuReason::Unproven("popups")));
    assert!(first_diff(&out_canvas(&be), &chrome(TARGET.0, TARGET.1)).is_none());
    // A frame without tiles, no frame at all, and a bad target.
    let canvas = frame(None, vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    assert_eq!(plan(&input(&canvas, area, (0.0, 0.0), 1.0, TARGET), &SceneConfig::default()).cpu, Some(CpuReason::CanvasFrame));
    let mut none = input(&canvas, area, (0.0, 0.0), 1.0, TARGET);
    none.frame = None;
    assert_eq!(plan(&none, &SceneConfig::default()).cpu, Some(CpuReason::NoFrame));
    assert_eq!(plan(&input(&f, area, (0.0, 0.0), 1.0, (0, 900)), &SceneConfig::default()).cpu, Some(CpuReason::Target));
    assert_eq!(plan(&input(&f, area, (0.0, 0.0), 1.0, (u32::MAX - 18, 900)), &SceneConfig::default()).cpu, Some(CpuReason::Target));
}

// ---------------------------------------------------------------- cache behaviour

const PAGE_H: u32 = 3000;

fn page(gen: &dyn Fn(i32, i32) -> u64) -> Frame {
    let t = tiled(&[base_spec((0, 0), (700, PAGE_H))], 1.0, &|l, c, r| (gen(c, r), Tile::Pix(seed_of(l, c, r) ^ gen(c, r) as u32 * 977)));
    frame(Some(t), vec![], (0.0, 0.0), 1.0, (0.0, 0.0))
}

/// The frame after `prev` in which only the tiles whose generation differs
/// have new memory (the others are the same shared pixels, as when the
/// browser resolves `Unchanged` from the frame before).
fn next_page(prev: &Frame, gen: &dyn Fn(i32, i32) -> u64) -> Frame {
    let new = page(gen);
    let (old, mut t) = (prev.tiles.as_ref().unwrap(), new.tiles.clone().unwrap());
    for u in &mut t.updates {
        if let Some(o) = old.tile(u.key) {
            if o.gen == u.gen {
                u.data = o.data.clone();
            }
        }
    }
    Frame { tiles: Some(t), ..new }
}

fn run(cache: &mut TileCache, be: &mut Recorder, f: &Frame, area: Rect, scroll: (f32, f32)) -> FrameStats {
    let p = plan(&input(f, area, scroll, 1.0, TARGET), &SceneConfig::default());
    execute(cache, &p, 1, be).expect("fits")
}

const AREA: Rect = Rect { x: 0.0, y: 40.0, w: 700.0, h: 800.0 };

#[test]
fn a_scroll_only_frame_uploads_nothing() {
    let f = page(&|_, _| 1);
    let mut cache = TileCache::new(CacheConfig::default());
    let mut be = Recorder::default();
    let first = run(&mut cache, &mut be, &f, AREA, (0.0, 0.0));
    assert!(first.uploads >= 12, "the visible tiles go up: {}", first.uploads);
    // Nine tile rows are 2304 px: scrolling inside the frame shows tiles
    // that were prefetched or were visible before. Scroll by less than the
    // prefetch margin, then draw again unchanged.
    let again = run(&mut cache, &mut be, &f, AREA, (0.0, 0.0));
    assert_eq!(again.uploads, 0);
    let moved = run(&mut cache, &mut be, &f, AREA, (0.0, 100.0));
    assert_eq!(moved.uploads, 0, "within the prefetched margin");
    assert!(moved.draws >= 1 && moved.draws <= 3);
    assert_eq!(be.batches[0].0, Target::Window);
}

#[test]
fn one_damaged_tile_is_one_upload() {
    let mut cache = TileCache::new(CacheConfig::default());
    let mut be = Recorder::default();
    let f1 = page(&|_, _| 1);
    run(&mut cache, &mut be, &f1, AREA, (0.0, 0.0));
    let f2 = next_page(&f1, &|c, r| if (c, r) == (1, 1) { 2 } else { 1 });
    be.uploads.clear();
    let s = run(&mut cache, &mut be, &f2, AREA, (0.0, 0.0));
    assert_eq!(s.uploads, 1);
    assert_eq!(be.uploads.len(), 1);
    assert_eq!(s.upload_bytes, 256 * 256 * 4);
}

#[test]
fn frames_replaced_before_they_were_shown_are_caught_up_by_generation() {
    let mut cache = TileCache::new(CacheConfig::default());
    let mut be = Recorder::default();
    let f1 = page(&|_, _| 1);
    run(&mut cache, &mut be, &f1, AREA, (0.0, 0.0));
    // Two frames the window never drew changed (0,0) and (2,1), then (0,0) again.
    let shown = next_page(&f1, &|c, r| match (c, r) {
        (0, 0) => 3,
        (2, 1) => 2,
        _ => 1,
    });
    let s = run(&mut cache, &mut be, &shown, AREA, (0.0, 0.0));
    assert_eq!(s.uploads, 2);
}

#[test]
fn a_new_epoch_drops_a_tabs_textures() {
    let f = page(&|_, _| 1);
    let mut cache = TileCache::new(CacheConfig::default());
    let mut be = Recorder::default();
    let p = plan(&input(&f, AREA, (0.0, 0.0), 1.0, TARGET), &SceneConfig::default());
    let a = execute(&mut cache, &p, 1, &mut be).unwrap();
    let same = execute(&mut cache, &p, 1, &mut be).unwrap();
    let after = execute(&mut cache, &p, 2, &mut be).unwrap();
    assert_eq!(same.uploads, 0);
    assert_eq!(after.uploads, a.uploads, "a restarted tab uploads again");
    cache.invalidate_all();
    let lost = execute(&mut cache, &p, 2, &mut be).unwrap();
    assert_eq!(lost.uploads, a.uploads, "a lost context uploads again");
}

#[test]
fn solid_tiles_need_no_texture() {
    let t = tiled(&[base_spec((0, 0), (700, 1300))], 1.0, &|_, _, _| (1, Tile::Solid(0x00_ab_cd_ef)));
    let f = frame(Some(t), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
    let mut cache = TileCache::new(CacheConfig::default());
    let mut be = Recorder::default();
    let s = run(&mut cache, &mut be, &f, AREA, (0.0, 0.0));
    assert_eq!((s.uploads, cache.resident()), (0, 0));
    // The whole base is one batch of coloured rectangles (plus the chrome strips).
    assert_eq!(s.draws, 2);
}

#[test]
fn the_base_is_one_draw_and_layers_add_one_each() {
    let origin_dev = (0, 0);
    let specs = [base_spec(origin_dev, (700, 1300)), LayerSpec { kind: TileLayerKind::Fixed, origin: (0, 0), size: (700, 200), offset: (0, 0), sticky: None, props: None }];
    let t = tiled(&specs, 1.0, &plain);
    let f = frame(Some(t), page_layers(), (0.0, 0.0), 1.0, (0.0, 0.0));
    let mut cache = TileCache::new(CacheConfig::default());
    let mut be = Recorder::default();
    let s = run(&mut cache, &mut be, &f, AREA, (0.0, 0.0));
    // Window strips, base (opaque), then every layer source-over in order.
    let kinds: Vec<_> = be.batches.iter().map(|b| (b.0, b.1)).collect();
    assert_eq!(kinds, vec![(Target::Window, Blend::Opaque), (Target::Array, Blend::Opaque), (Target::Array, Blend::Over)]);
    assert_eq!(s.binds, 2);
}

#[test]
fn eviction_follows_use_and_never_takes_what_the_frame_draws() {
    // 20 slots: the area shows 3 x 4 = 12 tiles.
    let cfg = CacheConfig { capacity_slots: 20, prefetch_per_frame: 0 };
    let mut cache = TileCache::new(cfg);
    let mut be = Recorder::default();
    let f = page(&|_, _| 1);
    let small = Rect::new(0.0, 0.0, 700.0, 500.0);
    let p = |scroll: f32| plan(&input(&f, small, (0.0, scroll), 1.0, TARGET), &SceneConfig { prefetch_px: 0 });
    let first = execute(&mut cache, &p(0.0), 1, &mut be).unwrap();
    assert_eq!(first.uploads, 6, "3 columns x 2 rows");
    assert_eq!(first.evicted, 0);
    // Walk down: new rows fill the free slots, then evict the oldest rows.
    let mut evicted = 0;
    for step in 1..=7 {
        let s = execute(&mut cache, &p(step as f32 * 256.0), 1, &mut be).unwrap();
        evicted += s.evicted;
        assert!(cache.resident() <= 20);
        assert!(be.slots <= 20);
    }
    assert!(evicted > 0);
    // The rows now on show are all resident: drawing again uploads nothing.
    let last = p(7.0 * 256.0);
    assert_eq!(execute(&mut cache, &last, 1, &mut be).unwrap().uploads, 0);
    // The first rows were evicted: coming back uploads them again.
    let back = execute(&mut cache, &p(0.0), 1, &mut be).unwrap();
    assert_eq!(back.uploads, 6);
}

#[test]
fn a_page_area_that_does_not_fit_is_refused_untouched() {
    let cfg = CacheConfig { capacity_slots: 5, prefetch_per_frame: 0 };
    let mut cache = TileCache::new(cfg);
    let mut be = Recorder::default();
    let f = page(&|_, _| 1);
    let p = plan(&input(&f, AREA, (0.0, 0.0), 1.0, TARGET), &SceneConfig::default());
    let e = execute(&mut cache, &p, 1, &mut be).unwrap_err();
    assert!(matches!(e, CacheError::Full { needed, available: 5 } if needed > 5));
    assert!(be.uploads.is_empty());
    assert_eq!(cache.resident(), 0);
    assert_eq!(cache.stats.full, 1);
}

/// Tiles around the page area that are resident make room when the ones on screen need it.
#[test]
fn tiles_ahead_never_keep_the_page_out() {
    let f = page(&|_, _| 1);
    let small = Rect::new(0.0, 0.0, 700.0, 500.0);
    let p = |scroll: f32| plan(&input(&f, small, (0.0, scroll), 1.0, TARGET), &SceneConfig { prefetch_px: 256 });
    let steps: Vec<f32> = [0.0, 100.0, 200.0, 300.0, 700.0, 860.0, 500.0, 300.0, 1000.0, 90.0].to_vec();
    let slots = steps.iter().map(|&y| p(y).needed.pinned()).max().unwrap();
    let mut cache = TileCache::new(CacheConfig { capacity_slots: slots, prefetch_per_frame: 100 });
    let mut be = Recorder::default();
    for y in steps {
        let p = p(y);
        execute(&mut cache, &p, 1, &mut be).unwrap_or_else(|e| panic!("at {y}: {e:?}"));
        assert!(p.needed.tiles.iter().filter(|t| t.visible).all(|t| cache.slot(&TexKey::Tile { tab: p.needed.tab, key: t.key }).is_some()), "at {y}");
        assert!(cache.resident() <= slots);
    }
}

#[test]
fn prefetch_is_capped_per_frame_and_lowest_priority() {
    let cfg = CacheConfig { capacity_slots: 100, prefetch_per_frame: 2 };
    let mut cache = TileCache::new(cfg);
    let mut be = Recorder::default();
    let f = page(&|_, _| 1);
    let small = Rect::new(0.0, 0.0, 700.0, 500.0);
    let p = plan(&input(&f, small, (0.0, 300.0), 1.0, TARGET), &SceneConfig { prefetch_px: 256 });
    let visible = p.needed.tiles.iter().filter(|t| t.visible).count();
    let ahead = p.needed.tiles.len() - visible;
    assert!(ahead > 2);
    let s = execute(&mut cache, &p, 1, &mut be).unwrap();
    assert_eq!(s.uploads as usize, visible + 2);
    assert_eq!(s.prefetch_skipped as usize, ahead - 2);
    // The next frame brings in two more.
    let s = execute(&mut cache, &p, 1, &mut be).unwrap();
    assert_eq!(s.uploads, 2);
}

#[test]
fn page_layer_cells_are_cached_by_layer_identity_and_swept_with_it() {
    let layers = page_layers();
    let t = tiled(&[base_spec((0, 0), (700, 1300))], 1.0, &plain);
    let f = frame(Some(t), layers.clone(), (0.0, 0.0), 1.0, (0.0, 0.0));
    let mut cache = TileCache::new(CacheConfig::default());
    let mut be = Recorder::default();
    let first = run(&mut cache, &mut be, &f, AREA, (0.0, 0.0));
    let tiles_only = {
        let t = tiled(&[base_spec((0, 0), (700, 1300))], 1.0, &plain);
        let f = frame(Some(t), vec![], (0.0, 0.0), 1.0, (0.0, 0.0));
        let mut c = TileCache::new(CacheConfig::default());
        run(&mut c, &mut Recorder::default(), &f, AREA, (0.0, 0.0)).uploads
    };
    let cells = first.uploads - tiles_only;
    assert!(cells > 0);
    // The same layers in a newer frame: nothing goes up again.
    let g = Frame { layers: layers.clone(), ..f.clone() };
    let s = run(&mut cache, &mut be, &g, AREA, (0.0, 0.0));
    assert_eq!(s.uploads, 0, "tiles by generation, cells by identity");
    // Rebuilt layers are new objects: their cells go up, the old ones are swept.
    let before = cache.resident();
    let bare = Frame { layers: Vec::new(), ..f.clone() };
    drop((f, g, layers));
    let h = Frame { layers: page_layers(), ..bare };
    let s = run(&mut cache, &mut be, &h, AREA, (0.0, 0.0));
    assert_eq!(s.uploads, cells);
    assert_eq!(cache.resident(), before, "the old cells' slots were reused");
}

#[test]
fn the_cpu_fallback_composes_the_page_from_the_plan() {
    let origin_dev = (0, 600);
    let o = origin_for(origin_dev);
    let t = tiled(&[base_spec(origin_dev, (700, 1300))], DPR, &plain);
    let f = frame(Some(t), page_layers(), o, DPR, (0.0, o.1));
    let scroll = (0.0, o.1 + 41.3);
    let mut cpu = chrome(TARGET.0, TARGET.1);
    f.present(&mut cpu, page_area(), scroll, DPR);
    let p = plan(&input(&f, page_area(), scroll, DPR, TARGET), &SceneConfig::default());
    // The window canvas as the UI leaves it: the chrome, no page.
    let got = compose(&p, &chrome(TARGET.0, TARGET.1).data, TARGET.0 as usize, TARGET.1 as usize).unwrap();
    assert!(got == cpu.data);
}

#[test]
fn the_cpu_fallback_does_not_read_the_page_area_of_the_canvas() {
    // With the GPU the UI leaves the page area of its canvas untouched (zero,
    // not white): the fallback must not show it, covered page or not.
    for size in [(700, 1300), (300, 200)] {
        let origin_dev = (0, 600);
        let o = origin_for(origin_dev);
        let t = tiled(&[base_spec(origin_dev, size)], DPR, &plain);
        let f = frame(Some(t), page_layers(), o, DPR, (0.0, o.1));
        let scroll = (0.0, o.1 + 41.3);
        let area = page_area();
        let (w, h) = (TARGET.0 as usize, TARGET.1 as usize);
        let mut win = chrome(TARGET.0, TARGET.1);
        let (y0, y1) = (area.y.floor() as usize, area.bottom().ceil() as usize);
        win.data[y0 * w..y1.min(h) * w].fill(0);
        let mut cpu = Canvas::new(TARGET.0, TARGET.1);
        cpu.data.copy_from_slice(&win.data);
        f.present(&mut cpu, area, scroll, DPR);
        let p = plan(&input(&f, area, scroll, DPR, TARGET), &SceneConfig::default());
        let got = compose(&p, &win.data, w, h).unwrap();
        // Only a covering frame is the CPU `present` bit for bit: where tiles are missing it blends the
        // page background along the fractional edges of the area over the canvas, the plan paints whole pixels.
        if size == (700, 1300) {
            assert!(got == cpu.data, "size {size:?}");
        }
        // And the same as the CPU painting over a white canvas: no zero pixel survives in the page area.
        let mut white = win.data.clone();
        white[y0 * w..y1.min(h) * w].fill(0x00ff_ffff);
        assert!(compose(&p, &white, w, h).unwrap() == got, "size {size:?}: the canvas page area leaks");
    }
}

fn animated_frame(props: LayerProps, offset: (i32, i32)) -> Frame {
    let origin_dev = (0, 600);
    let o = origin_for(origin_dev);
    let specs = [
        base_spec(origin_dev, (700, 1300)),
        LayerSpec { kind: TileLayerKind::Animated, origin: origin_dev, size: (700, 1300), offset, sticky: None, props: Some(props) },
    ];
    let ink = [(0, 3), (1, 3), (1, 4), (2, 4), (0, 5)];
    let t = tiled(&specs, DPR, &|l, c, r| if l == 1 && !ink.contains(&(c, r)) { (1, Tile::Absent) } else { plain(l, c, r) });
    frame(Some(t), vec![], o, DPR, (0.0, o.1))
}

fn rotation(deg: f32, k: f32, about: (f32, f32), by: (f32, f32)) -> [f32; 6] {
    let (s, c) = deg.to_radians().sin_cos();
    let (a, b, cc, d) = (c * k, s * k, -s * k, c * k);
    // About `about`: x' = M (x - about) + about + by.
    [a, b, cc, d, about.0 - (a * about.0 + cc * about.1) + by.0, about.1 - (b * about.0 + d * about.1) + by.1]
}

fn animated_cases() -> Vec<(&'static str, LayerProps, (i32, i32))> {
    vec![
        ("identity", LayerProps::IDENTITY, (0, 0)),
        ("whole translate, faded", LayerProps { transform: [1.0, 0.0, 0.0, 1.0, 7.0, -3.0], opacity: 0.5 }, (0, 0)),
        ("whole translate, opaque, layer offset", LayerProps { transform: [1.0, 0.0, 0.0, 1.0, -40.0, 90.0], opacity: 1.0 }, (5, -2)),
        ("fractional translate", LayerProps { transform: [1.0, 0.0, 0.0, 1.0, 3.4, 0.7], opacity: 1.0 }, (0, 0)),
        ("rotate and scale, faded", LayerProps { transform: rotation(20.0, 1.3, (300.0, 1500.0), (10.0, 5.0)), opacity: 0.8 }, (0, 0)),
        ("scale down", LayerProps { transform: rotation(0.0, 0.6, (300.0, 1500.0), (0.0, 0.0)), opacity: 1.0 }, (0, 0)),
        ("quarter turn", LayerProps { transform: rotation(90.0, 1.0, (400.0, 1500.0), (0.0, 0.0)), opacity: 0.35 }, (0, 0)),
    ]
}

#[test]
fn animated_layers_match_the_cpu_compose() {
    for (name, props, offset) in animated_cases() {
        let f = animated_frame(props, offset);
        let o = origin_for((0, 600));
        for dy in [0.0, 37.3, 120.0] {
            let scroll = (0.0, o.1 + dy);
            let mut cpu = chrome(TARGET.0, TARGET.1);
            f.present(&mut cpu, page_area(), scroll, DPR);
            let p = plan(&input(&f, page_area(), scroll, DPR, TARGET), &SceneConfig::default());
            assert_eq!(p.cpu, None, "{name}");
            let mut be = soft(chrome(TARGET.0, TARGET.1));
            let mut cache = TileCache::new(CacheConfig::default());
            execute(&mut cache, &p, 1, &mut be).expect("fits");
            let got = out_canvas(&be);
            let worst = got.data.iter().zip(&cpu.data).map(|(a, b)| (0..3).map(|s| ((a >> (s * 8)) & 255).abs_diff((b >> (s * 8)) & 255)).max().unwrap()).max().unwrap();
            let bad = got.data.iter().zip(&cpu.data).filter(|(a, b)| a != b).count();
            assert!(worst <= 1, "{name} at scroll +{dy}: channel difference {worst} in {bad} px");
            if name.contains("whole") || name == "identity" {
                assert_eq!(bad, 0, "{name} (a copy) is exact");
            }
        }
    }
}

// ------------------------------------------------- patches: children and video

const MARKER: u32 = 0x00_c0_de_42;

/// A page whose tiles (1..=2, 1..=2) are one solid marker colour, over a
/// fixed layer that crosses the area a child will occupy.
fn marked_frame() -> Frame {
    let t = tiled(&[base_spec((0, 0), (700, 1300))], 1.0, &|l, c, r| if l == 0 && (1..=2).contains(&c) && (1..=2).contains(&r) { (1, Tile::Solid(MARKER)) } else { plain(l, c, r) });
    frame(Some(t), page_layers(), (0.0, 0.0), 1.0, (0.0, 100.0))
}

fn whole_area() -> Rect {
    Rect::new(0.0, 40.0, 700.0, 800.0)
}

fn irects(rects: &[Rect]) -> Vec<IRect> {
    let area = IRect::new(0, 40, 700, 800);
    super::patch::merge(rects.iter().map(|r| super::patch::pixels_of(*r, area)).collect())
}

/// What `Surface::put` does to the pixels of `dst` in `clip`: the child's
/// pixel replaces each one that is the marker.
fn put_child(dst: &mut Canvas, child: &Canvas, origin: (i32, i32), clip: Rect) {
    for y in clip.y as i32..clip.bottom() as i32 {
        for x in clip.x as i32..clip.right() as i32 {
            let i = y as usize * dst.width as usize + x as usize;
            if dst.data[i] & 0xff_ffff == MARKER {
                dst.data[i] = child.data[(y - origin.1) as usize * child.width as usize + (x - origin.0) as usize];
            }
        }
    }
}

#[test]
fn an_animated_layer_with_unusable_props_is_an_invalid_tree() {
    let bad = LayerProps { transform: [f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0], opacity: 1.0 };
    let f = animated_frame(bad, (0, 0));
    let o = origin_for((0, 600));
    let p = plan(&input(&f, page_area(), (0.0, o.1), DPR, TARGET), &SceneConfig::default());
    // The tree check refuses unusable properties before anything is planned.
    assert_eq!(p.cpu, Some(CpuReason::InvalidTree));
}

/// The frame with other properties for its animated layer (the tiles are the same memory).
fn with_props(f: &Frame, props: LayerProps) -> Frame {
    let mut t = f.tiles.clone().unwrap();
    let mut tree = (*t.tree).clone();
    tree.layers[1].props = Some(props);
    t.tree = Arc::new(tree);
    Frame { tiles: Some(t), ..f.clone() }
}

#[test]
fn moving_an_animated_layer_uploads_nothing_after_the_first_frame() {
    let mut cache = TileCache::new(CacheConfig::default());
    let mut be = Recorder::default();
    let o = origin_for((0, 600));
    let f0 = animated_frame(LayerProps::IDENTITY, (0, 0));
    let mut run = |tx: f32, opacity: f32, whole: bool| {
        let tx = if whole { tx.round() } else { tx };
        let f = with_props(&f0, LayerProps { transform: [1.0, 0.0, 0.0, 1.0, tx, 0.0], opacity });
        let p = plan(&input(&f, page_area(), (0.0, o.1), DPR, TARGET), &SceneConfig::default());
        execute(&mut cache, &p, 1, &mut be).unwrap()
    };
    let first = run(0.0, 1.0, true);
    assert!(first.uploads > 0);
    // Fade, whole moves and resampled moves: the same cells.
    for (tx, op, whole) in [(12.0, 1.0, true), (12.5, 1.0, false), (25.25, 0.4, false), (3.0, 0.7, true)] {
        let s = run(tx, op, whole);
        assert_eq!(s.uploads, 0, "move {tx} fade {op}");
    }
}

fn child_canvas(w: u32, h: u32) -> Canvas {
    let mut c = Canvas::new(w, h);
    for (i, p) in c.data.iter_mut().enumerate() {
        *p = noise(77, i as u32) & 0xff_ffff;
    }
    c
}

/// Execute `plan` over `window` (what the UI left in the canvas) in software.
fn run_soft(p: &ScenePlan, window: Canvas) -> Canvas {
    let mut be = soft(window);
    let mut cache = TileCache::new(CacheConfig::default());
    execute(&mut cache, p, 1, &mut be).expect("fits");
    out_canvas(&be)
}

#[test]
fn a_child_frame_composed_in_a_patch_equals_the_whole_page_on_the_cpu() {
    let f = marked_frame();
    let (area, scroll, target) = (whole_area(), (0.0, 100.0), TARGET);
    let child = child_canvas(200, 150);
    let at = (300, 380);
    let clip = Rect::new(300.0, 380.0, 200.0, 150.0);
    // The CPU path: the whole page, then the child over its marker.
    let mut cpu = chrome(target.0, target.1);
    f.present(&mut cpu, area, scroll, 1.0);
    put_child(&mut cpu, &child, at, clip);
    // The GPU path: tiles, and the child composed in the patch only.
    let patches = irects(&[clip]);
    let mut win = chrome(target.0, target.1);
    let rects: Vec<Rect> = patches.iter().map(|r| Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32)).collect();
    f.present_patches(&mut win, area, &rects, scroll, 1.0);
    put_child(&mut win, &child, at, clip);
    let mut inp = input(&f, area, scroll, 1.0, target);
    inp.patch = PatchInfo { rects: &patches, video_patched: false };
    let p = plan(&inp, &SceneConfig::default());
    assert_eq!(p.cpu, None);
    assert_eq!(p.stats.patch_quads, 1);
    let got = run_soft(&p, win);
    if let Some((x, y, g, w)) = first_diff(&got, &cpu) {
        panic!("pixel ({x}, {y}): gpu {g:08x}, cpu {w:08x}");
    }
    // The child really is there, partly under the fixed layer.
    assert!(cpu.data.iter().filter(|&&p| p & 0xff_ffff == MARKER).count() > 1000, "marker still shows around the child");
    assert_ne!(cpu.data[(400 * target.0 + 320) as usize], MARKER);
}

/// A child under a 20% black dimmer: the owner's tiles hold `K + T * marker`
/// (`K = 0`, `T = 204`) where the marker was, and the browser composes the
/// child through the matte. In a patch (GPU tiles elsewhere) the pixels are the
/// ones the whole-page CPU composition gives.
#[test]
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn a_matte_composed_child_in_a_patch_equals_the_whole_page_on_the_cpu() {
    use crate::gui::frame_surface::Surface;
    let mul = |t: u32, c: u32| (t * c + 127) / 255;
    let dimmed = (mul(204, 0xc0) << 16) | (mul(204, 0xde) << 8) | mul(204, 0x42);
    let t = tiled(&[base_spec((0, 0), (700, 1300))], 1.0, &|l, c, r| if l == 0 && (1..=2).contains(&c) && (1..=2).contains(&r) { (1, Tile::Solid(dimmed)) } else { plain(l, c, r) });
    let f = frame(Some(t), page_layers(), (0.0, 0.0), 1.0, (0.0, 100.0));
    let (area, scroll, target) = (whole_area(), (0.0, 100.0), TARGET);
    let child = child_canvas(200, 150);
    let at = (300, 380);
    let clip = Rect::new(300.0, 380.0, 200.0, 150.0);
    let matte = rabbithole_engine::RemoteMatte {
        id: 1, offset: (0, 0), width: 200, height: 150, pixels: vec![204u32 << 24; 200 * 150].into(), tint: None, occluders: Vec::new(), xform: None, through: Default::default(),
    };
    let compose = |win: &mut Canvas| {
        let mut map = Surface::default();
        assert!(map.reset(win));
        assert!(map.put_composed(win, &child, (200, 150), (at.0 as f32, at.1 as f32), clip, MARKER, 0, 1, Some(&matte), false).0);
    };
    let mut cpu = chrome(target.0, target.1);
    f.present(&mut cpu, area, scroll, 1.0);
    compose(&mut cpu);
    let patches = irects(&[clip]);
    let mut win = chrome(target.0, target.1);
    let rects: Vec<Rect> = patches.iter().map(|r| Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32)).collect();
    f.present_patches(&mut win, area, &rects, scroll, 1.0);
    compose(&mut win);
    let mut inp = input(&f, area, scroll, 1.0, target);
    inp.patch = PatchInfo { rects: &patches, video_patched: false };
    let p = plan(&inp, &SceneConfig::default());
    assert_eq!(p.cpu, None);
    let got = run_soft(&p, win);
    if let Some((x, y, g, w)) = first_diff(&got, &cpu) {
        panic!("pixel ({x}, {y}): gpu {g:08x}, cpu {w:08x}");
    }
    // The child shows through the dimmer, 204 * child / 255, except where the fixed layer covers it.
    let shown = (0..150u32).flat_map(|y| (0..200u32).map(move |x| (x, y))).filter(|&(x, y)| {
        let c = child.data[(y * 200 + x) as usize];
        let want = (mul(204, (c >> 16) & 255) << 16) | (mul(204, (c >> 8) & 255) << 8) | mul(204, c & 255);
        cpu.data[((at.1 as u32 + y) * target.0 + at.0 as u32 + x) as usize] & 0xff_ffff == want
    }).count();
    assert!(shown > 15_000, "only {shown} of 30000 pixels show the child");
}

#[test]
fn a_child_at_fractional_scrolls_and_the_edge_of_the_area() {
    let f = marked_frame();
    let area = whole_area();
    let child = child_canvas(240, 200);
    for (scroll_y, at) in [(100.0, (300, 700)), (100.0, (400, 30)), (131.7, (260, 330))] {
        let clip = Rect::new(at.0 as f32, at.1 as f32, 240.0, 200.0).intersect(&area);
        let mut cpu = chrome(TARGET.0, TARGET.1);
        f.present(&mut cpu, area, (0.0, scroll_y), 1.0);
        put_child(&mut cpu, &child, at, clip);
        let patches = irects(&[clip]);
        let mut win = chrome(TARGET.0, TARGET.1);
        let rects: Vec<Rect> = patches.iter().map(|r| Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32)).collect();
        f.present_patches(&mut win, area, &rects, (0.0, scroll_y), 1.0);
        put_child(&mut win, &child, at, clip);
        let mut inp = input(&f, area, (0.0, scroll_y), 1.0, TARGET);
        inp.patch = PatchInfo { rects: &patches, video_patched: false };
        let p = plan(&inp, &SceneConfig::default());
        assert_eq!(p.cpu, None, "scroll {scroll_y}");
        let got = run_soft(&p, win);
        if let Some((x, y, g, w)) = first_diff(&got, &cpu) {
            panic!("scroll {scroll_y} child at {at:?}: pixel ({x}, {y}): gpu {g:08x}, cpu {w:08x}");
        }
    }
}

struct Picture(Vec<u8>);

impl crate::gui::content::PictureSource for Picture {
    fn bytes(&self) -> &[u8] {
        &self.0
    }
}

/// A video layer whose plane shows `dest` (document px at `scroll`) on the page, and
/// whose pictures are noise.
fn video_layer(dest: Rect, scroll_y: f32, size: (u32, u32), pixelated: bool) -> crate::gui::content::VideoLayer {
    let clip = Rect::new(dest.x, dest.y - scroll_y, dest.w, dest.h);
    let plane = rabbithole_engine::layout::paint::VideoPlane::from_parts(dest, Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32), clip, pixelated, None, Vec::new(), Vec::new(), clip, 0.0, Vec::new(), None);
    let video = Arc::new(crate::gui::content::RemoteVideo::new());
    let bytes: Vec<u8> = (0..size.0 * size.1 * 4).map(|i| (noise(5, i) >> 8) as u8).collect();
    video.set(Arc::new(Picture(bytes)), size);
    crate::gui::content::VideoLayer::remote(plane, size, video)
}

fn video_frame(dest: Rect, size: (u32, u32), pixelated: bool) -> Frame {
    let t = tiled(&[base_spec((0, 0), (700, 1300))], 1.0, &plain);
    Frame { video: vec![video_layer(dest, 100.0, size, pixelated)], ..frame(Some(t), page_layers(), (0.0, 0.0), 1.0, (0.0, 100.0)) }
}

#[test]
fn a_video_composed_in_a_patch_equals_the_whole_page_on_the_cpu() {
    let area = whole_area();
    let scroll = (0.0, 100.0);
    // Scaled up and down, pixelated, fractional edges, and crossing a fixed band.
    for (dest, size, pixelated) in [
        (Rect::new(100.0, 400.0, 320.0, 180.0), (160, 90), false),
        (Rect::new(60.0, 430.0, 400.0, 200.0), (640, 360), false),
        (Rect::new(90.0, 420.0, 330.0, 190.0), (160, 90), true),
        (Rect::new(100.5, 400.25, 300.0, 169.5), (320, 180), false),
    ] {
        let f = video_frame(dest, size, pixelated);
        let mut cpu = chrome(TARGET.0, TARGET.1);
        f.present(&mut cpu, area, scroll, 1.0);
        let rects = f.video_rects(area, scroll, 1.0);
        assert_eq!(rects.len(), 1);
        let patches = irects(&rects);
        let mut win = chrome(TARGET.0, TARGET.1);
        let prects: Vec<Rect> = patches.iter().map(|r| Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32)).collect();
        f.present_patches(&mut win, area, &prects, scroll, 1.0);
        let mut inp = input(&f, area, scroll, 1.0, TARGET);
        // Not vouched for: the CPU composes the page.
        assert_eq!(plan(&inp, &SceneConfig::default()).cpu, Some(CpuReason::Video));
        inp.patch = PatchInfo { rects: &patches, video_patched: true };
        let p = plan(&inp, &SceneConfig::default());
        assert_eq!(p.cpu, None);
        let got = run_soft(&p, win);
        if let Some((x, y, g, w)) = first_diff(&got, &cpu) {
            panic!("video {dest:?} {size:?}: pixel ({x}, {y}): gpu {g:08x}, cpu {w:08x}");
        }
    }
}

#[test]
fn video_is_not_composited_at_another_scroll_so_nothing_is_patched() {
    let f = video_frame(Rect::new(100.0, 400.0, 320.0, 180.0), (160, 90), false);
    let area = whole_area();
    assert!(f.video_rects(area, (0.0, 130.0), 1.0).is_empty());
    assert!(f.video_rects(area, (0.0, 100.0), 2.0).is_empty());
    assert_eq!(f.video_rects(area, (0.0, 100.0), 1.0).len(), 1);
    // The plan draws the page from tiles at that scroll, as `present` does.
    check(&f, area, (0.0, 130.0), 1.0, TARGET);
}

/// The base layer's window of `whole` narrowed to `origin`/`size`: the tiles it
/// touches keep the buffers (and generations) of `whole`, as a content-side
/// export of a differently sized window does.
fn narrowed(whole: &TiledFrame, origin: (i32, i32), size: (u32, u32)) -> TiledFrame {
    let mut layers = whole.tree.layers.clone();
    layers[0].origin_dev = origin;
    layers[0].size_dev = size;
    let (c0, c1, r0, r1) = layers[0].grid();
    let tree = Arc::new(LayerTree { layers, scale: whole.tree.scale, background: whole.tree.background });
    let updates = whole.updates.iter().filter(|u| u.key.layer == 0 && (c0..=c1).contains(&u.key.col) && (r0..=r1).contains(&u.key.row)).cloned().collect();
    TiledFrame::new(tree, updates)
}

/// The window the content sends grows and shrinks while a fling changes the
/// margin it keeps ahead. The textures are keyed by tile and generation, so
/// the window height alone must not upload, evict or drop anything; only a
/// tile that enters the page area or the prefetch ring is uploaded.
#[test]
fn window_height_changes_between_frames_do_not_reupload_or_evict() {
    let whole = tiled(&[base_spec((0, 0), (700, 4000))], 1.0, &plain);
    let area = Rect::new(0.0, 40.0, 700.0, 800.0);
    let scroll = (0.0, 512.0);
    let mut cache = TileCache::new(CacheConfig::default());
    let mut be = soft(chrome(TARGET.0, TARGET.1));
    let mut run = |win: &TiledFrame| -> FrameStats {
        let f = frame(Some(win.clone()), vec![], (0.0, win.tree.layers[0].origin_dev.1 as f32), 1.0, scroll);
        let p = plan(&input(&f, area, scroll, 1.0, TARGET), &SceneConfig::default());
        assert_eq!(p.cpu, None);
        execute(&mut cache, &p, 1, &mut be).expect("fits")
    };
    // Page rows 2..5 show, row 6 is inside the prefetch ring (700 px wide: 3 columns).
    let a = narrowed(&whole, (0, 512), (700, 1200));
    let s1 = run(&a);
    assert_eq!(s1.uploads, 3 * 5, "first frame uploads the page area and the ring below it");
    let resident = s1.resident;
    // A window 700 px taller below: its extra rows are beyond the ring.
    let s2 = run(&narrowed(&whole, (0, 512), (700, 1900)));
    assert_eq!((s2.uploads, s2.evicted), (0, 0), "a taller window below uploads nothing");
    assert_eq!(s2.resident, resident);
    // Back to the first height.
    let s3 = run(&a);
    assert_eq!((s3.uploads, s3.evicted), (0, 0));
    assert_eq!(s3.resident, resident);
    // A window that also reaches 256 px above: its new row is in the ring above
    // and is uploaded once; nothing else changes.
    let s4 = run(&narrowed(&whole, (0, 256), (700, 2200)));
    assert_eq!((s4.uploads, s4.evicted), (3, 0), "only the row entering the ring uploads");
    assert_eq!(s4.resident, resident + 3);
    // The window shrinks back below the area plus ring: textures stay resident, no upload.
    let s5 = run(&narrowed(&whole, (0, 512), (700, 1200)));
    assert_eq!((s5.uploads, s5.evicted), (0, 0));
    assert_eq!(s5.resident, resident + 3);
    // Same tiles again after a taller window: still nothing to do.
    let s6 = run(&narrowed(&whole, (0, 512), (700, 2600)));
    assert_eq!((s6.uploads, s6.evicted), (0, 0));
}

// Real GL against the same fixtures (skipped where no GL context can be made).
#[cfg(all(test, unix, not(target_os = "android")))]
#[path = "gl_harness.rs"]
mod gl_harness;

// ---------------------------------------------------------------- overlays composed in patches

mod overlays {
    use super::*;
    use crate::gui::chrome::{Action, Menu, MenuItem};
    use crate::gui::perfstat::{MemKind, Row, Snapshot};
    use crate::gui::snapshots::headless_app;
    use crate::gui::tab::Tab;
    use crate::gui::App;

    const WIN: (u32, u32) = (1200, 800);

    fn app_with_page(tag: &str) -> App {
        app_with_page_of(tag, 100.0)
    }

    fn app_with_page_of(tag: &str, content_h: f32) -> App {
        let mut app = headless_app(tag);
        let id = app.next_tab_id;
        app.next_tab_id += 1;
        let mut t = Tab::new(id);
        let scale = app.page_scale();
        let tiles = tiled(&[base_spec((0, 0), (1200, 1600))], scale, &plain);
        let mut f = frame(Some(tiles), vec![], (0.0, 0.0), scale, (0.0, 0.0));
        // Shorter than the viewport: no scrollbar (the GPU thumb is not the CPU one, pixel for pixel).
        f.content = (1200.0, content_h);
        t.frame = Some(f);
        app.tabs.push(t);
        app.active = app.tabs.len() - 1;
        app
    }

    fn scroll_to(app: &mut App, y: f32) {
        let t = &mut app.tabs[app.active];
        t.scroll = (0.0, y);
        let f = t.frame.as_mut().unwrap();
        f.scroll = (0.0, y);
    }

    fn snapshot() -> Snapshot {
        Snapshot { rows: vec![Row { name: "Main".into(), mem_kb: Some((200_000, MemKind::Pss)), cpu_pct: Some(12.0) }], total_kb: 200_000, ..Default::default() }
    }

    fn menu(app: &App, at: (f32, f32), n: usize) -> Menu {
        let items = (0..n).map(|i| MenuItem::new(&format!("Item number {i}"), Action::Find).key("Ctrl+F")).collect();
        let c = app.chrome();
        Menu::new(at.0, at.1, items, c.s, &app.engine.fonts, app.ui_font, c.width, c.height, false)
    }

    /// The GPU path of the app (tiles, with the overlays in patches) against its CPU path.
    fn same_as_cpu(app: &mut App, what: &str) -> Vec<IRect> {
        let want = {
            app.paint(WIN.0, WIN.1);
            app.canvas.data.clone()
        };
        // Poison the page area: nothing outside the patches may be relied on.
        let area = app.chrome().page_area();
        for y in area.y as usize..area.bottom() as usize {
            app.canvas.data[y * WIN.0 as usize..(y + 1) * WIN.0 as usize].fill(0x00ff_00ff);
        }
        let job = app.scene_job(WIN.0, WIN.1).unwrap_or_else(|| panic!("{what}: the GPU draws this frame"));
        assert_eq!(job.plan.cpu, None);
        app.paint_scene(WIN.0, WIN.1, Some(&job.patches));
        let mut be = soft(Canvas::from_pixels(WIN.0, WIN.1, app.canvas.data.clone()));
        execute(&mut fresh(), &job.plan, 1, &mut be).expect("fits");
        let got = Canvas::from_pixels(WIN.0, (be.out.len() / WIN.0 as usize) as u32, be.out.clone());
        let want = Canvas::from_pixels(WIN.0, WIN.1, want);
        // Inside a patch the canvas holds the CPU thumb and overlays: exact. Outside
        // the patches the GPU thumb may differ from the CPU one by a channel level or two.
        let vp = app.css_viewport();
        let thumb = app.tabs[app.active].content_size();
        let thumb = crate::gui::chrome::PageScrollbar::new(area, 1.0, thumb.1, vp.height, app.tabs[app.active].scroll.1).map(|b| b.thumb);
        for (i, (g, w)) in got.data.iter().zip(&want.data).enumerate() {
            let (x, y) = ((i as u32 % WIN.0) as i32, (i as u32 / WIN.0) as i32);
            let in_patch = job.patches.iter().any(|r| x >= r.x && x < r.right() && y >= r.y && y < r.bottom());
            let on_thumb = thumb.is_some_and(|t| (x as f32) >= t.x.floor() - 1.0 && (x as f32) < t.right().ceil() + 1.0 && (y as f32) >= t.y.floor() - 1.0 && (y as f32) < t.bottom().ceil() + 1.0);
            let worst = (0..3).map(|s| ((g >> (s * 8)) & 255).abs_diff((w >> (s * 8)) & 255)).max().unwrap();
            let allowed = if on_thumb && !in_patch { 2 } else { 0 };
            assert!(worst <= allowed, "{what}: pixel ({x}, {y}): gpu {g:08x}, cpu {w:08x} (patch {in_patch}, thumb {on_thumb})");
        }
        job.patches
    }

    fn fresh() -> TileCache {
        TileCache::new(CacheConfig::default())
    }

    #[test]
    fn the_performance_overlay_and_the_stats_are_patched_while_the_page_scrolls() {
        let _serial = super::super::ui::serial_counts();
        let mut app = app_with_page("gpu-ov-perf");
        assert!(same_as_cpu(&mut app, "no overlay").is_empty());
        app.settings.performance_overlay = true;
        app.perf_snapshot = Some(snapshot());
        for y in [0.0, 100.0, 131.7, 400.0] {
            scroll_to(&mut app, y);
            let p = same_as_cpu(&mut app, &format!("perf overlay at scroll {y}"));
            assert_eq!(p.len(), 1, "one small box");
        }
        app.show_stats = true;
        let p = same_as_cpu(&mut app, "perf overlay and stats");
        assert!(!p.is_empty() && p.len() <= 2);
    }

    #[test]
    fn toasts_are_patched_and_leave_when_gone() {
        let _serial = super::super::ui::serial_counts();
        let mut app = app_with_page("gpu-ov-toast");
        app.push_toast("RabbitHole did not close properly last time".into());
        app.push_toast("A second one".into());
        scroll_to(&mut app, 100.0);
        assert_eq!(same_as_cpu(&mut app, "two toasts").len(), 1);
        app.toasts.clear();
        assert!(same_as_cpu(&mut app, "toasts gone").is_empty());
        let mut blocked = crate::gui::popup::Blocked::default();
        blocked.add(3, None);
        app.popup_blocked(app.active, blocked);
        assert_eq!(same_as_cpu(&mut app, "blocked windows").len(), 1);
        app.age_popup_notice(crate::gui::popup::NOTICE_LIFE);
        assert!(same_as_cpu(&mut app, "their notice gone").is_empty());
        app.overlay_notice_for_test();
        assert_eq!(same_as_cpu(&mut app, "an overlay removed").len(), 1);
        app.age_overlay_notice(crate::gui::popup::NOTICE_LIFE);
        assert!(same_as_cpu(&mut app, "that notice gone").is_empty());
    }

    #[test]
    fn the_crash_bar_with_the_perf_overlay_below_it_is_patched() {
        let _serial = super::super::ui::serial_counts();
        let mut app = app_with_page("gpu-ov-crash");
        app.crash_banner = Some("crash-1700000000-native.txt".into());
        let p = same_as_cpu(&mut app, "crash bar");
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].x, p[0].w), (0, 1200), "the bar spans the window");
        app.settings.performance_overlay = true;
        app.perf_snapshot = Some(snapshot());
        same_as_cpu(&mut app, "crash bar and perf overlay");
        app.crash_banner = None;
        assert_eq!(same_as_cpu(&mut app, "perf overlay only").len(), 1);
    }

    #[test]
    fn menus_within_the_budget_are_patched_and_a_huge_one_sends_the_frame_to_the_cpu() {
        let _serial = super::super::ui::serial_counts();
        let mut app = app_with_page("gpu-ov-menu");
        let area = app.chrome().page_area();
        app.context_menu = Some(menu(&app, (300.0, area.y + 120.0), 6));
        assert_eq!(same_as_cpu(&mut app, "context menu").len(), 1);
        app.menu = Some(menu(&app, (900.0, area.y + 10.0), 9));
        assert_eq!(same_as_cpu(&mut app, "two menus").len(), 2);
        // A box over most of the page: the CPU composes the whole area.
        let mut big = menu(&app, (0.0, area.y), 3);
        big.rect = Rect::new(0.0, area.y, 1100.0, area.h - 40.0);
        app.context_menu = Some(big);
        let _ = super::super::ui::take_paths();
        assert!(app.scene_job(WIN.0, WIN.1).is_none());
        assert!(super::super::ui::take_paths().contains("popups=1"), "the reason is counted");
        app.context_menu = None;
        app.menu = None;
        assert!(same_as_cpu(&mut app, "menus closed").is_empty());
    }

    #[test]
    fn the_pressed_state_is_patched() {
        let _serial = super::super::ui::serial_counts();
        let mut app = app_with_page("gpu-ov-press");
        let button = Rect::new(300.0, 200.0, 54.0, 54.0);
        app.tabs[0].frame.as_mut().unwrap().blocked_buttons = Arc::new(vec![(button, false)]);
        app.begin_button_press(button);
        assert_eq!(same_as_cpu(&mut app, "button press").len(), 1);
    }

    #[test]
    fn patches_are_counted_by_kind() {
        let _serial = super::super::ui::serial_counts();
        let mut app = app_with_page("gpu-ov-count");
        app.push_toast("x".into());
        let _ = super::super::ui::take_paths();
        assert!(app.scene_job(WIN.0, WIN.1).is_some());
        assert_eq!(super::super::ui::take_paths(), "gpu-tiles=1,patch-overlay=1");
    }

    #[test]
    fn the_boxes_measured_for_the_planner_are_the_ones_drawn() {
        let _serial = super::super::ui::serial_counts();
        let mut app = app_with_page("gpu-ov-layout");
        app.settings.performance_overlay = true;
        app.perf_snapshot = Some(snapshot());
        app.show_stats = true;
        let area = app.chrome().page_area();
        let rects = app.overlay_rects(area);
        assert!(app.overlay_layouts.perf.is_some() && app.overlay_layouts.stats.is_some());
        assert!(rects.iter().any(|(_, k)| *k == "perf") && rects.iter().any(|(_, k)| *k == "stats"));
        app.paint_scene(WIN.0, WIN.1, None);
        assert!(app.overlay_layouts.perf.is_none() && app.overlay_layouts.stats.is_none(), "drawing takes them");
    }

    #[test]
    fn the_scrollbar_thumb_goes_under_the_overlays_as_on_the_cpu() {
        let _serial = super::super::ui::serial_counts();
        let mut app = app_with_page_of("gpu-ov-thumb", 5000.0);
        app.settings.performance_overlay = true;
        app.perf_snapshot = Some(snapshot());
        let area = app.chrome().page_area();
        for y in [0.0, 100.0, 700.0] {
            scroll_to(&mut app, y);
            let p = same_as_cpu(&mut app, &format!("thumb and perf overlay at scroll {y}"));
            assert_eq!(p.len(), 1);
        }
        // At the top the thumb lies under the box: the box must hide it as on the CPU.
        scroll_to(&mut app, 0.0);
        let (r, _, _) = app.perf_overlay_layout(area).unwrap();
        let t = crate::gui::chrome::PageScrollbar::new(area, 1.0, 5000.0, app.css_viewport().height, 0.0).unwrap().thumb;
        assert!(r.intersect(&t).w > 1.0, "the fixture overlaps the thumb");
        // The same page with no overlay (patches off) keeps the GPU thumb only.
        app.settings.performance_overlay = false;
        assert!(same_as_cpu(&mut app, "thumb alone").is_empty());
    }
}

// ---------------------------------------------------------------- patched tiles

/// `old` with `rect` (tile px) drawn again from `seed`.
fn evolve(old: &TileBuf, rect: PatchRect, seed: u32) -> TileBuf {
    let mut px = old.as_slice().to_vec();
    for y in rect.1 as usize..rect.3 as usize {
        for x in rect.0 as usize..rect.2 as usize {
            px[y * 256 + x] = noise(seed, (y * 256 + x) as u32) & 0xff_ffff;
        }
    }
    TileBuf::owned(Arc::new(px)).unwrap()
}

/// `prev` with tile (1, 1) at generation `gen`: patched over `base` in
/// `rect`, or (no `base`) rastered anew.
fn with_tile(prev: &Frame, gen: u64, patch: Option<(u64, PatchRect)>, seed: u32) -> Frame {
    with_tile_at(prev, (1, 1), gen, patch, seed)
}

fn with_tile_at(prev: &Frame, at: (i32, i32), gen: u64, patch: Option<(u64, PatchRect)>, seed: u32) -> Frame {
    let mut t = prev.tiles.clone().unwrap();
    let u = t.updates.iter_mut().find(|u| (u.key.col, u.key.row) == at).unwrap();
    let TileData::Pixels(old) = &u.data else { panic!("pixels") };
    u.data = TileData::Pixels(match patch {
        Some((_, rect)) => evolve(old, rect, seed),
        None => base_pixels(seed),
    });
    u.gen = gen;
    u.patch = patch.map(|(base, rect)| Arc::from([PatchStep { base, gen, rect }]));
    Frame { tiles: Some(t), ..prev.clone() }
}

const A: PatchRect = (10, 20, 60, 70);
const B: PatchRect = (100, 100, 130, 140);
const C: PatchRect = (5, 200, 40, 250);

fn rect_bytes(r: PatchRect) -> usize {
    (r.2 - r.0) as usize * (r.3 - r.1) as usize * 4
}

#[test]
fn patched_tiles_upload_only_the_changed_part_and_match_the_cpu() {
    let f1 = page(&|_, _| 1);
    let mut store = TileStore::new();
    let mut cache = TileCache::new(CacheConfig::default());
    let mut be = soft(chrome(TARGET.0, TARGET.1));
    // (frame, shown, expected (part uploads, part bytes, whole uploads))
    let f2 = with_tile(&f1, 2, Some((1, A)), 11);
    let f3 = with_tile(&f2, 3, Some((2, B)), 12);
    let f4 = with_tile(&f3, 4, Some((3, C)), 13);
    let f5 = with_tile(&f4, 5, None, 14);
    let f6 = with_tile(&f5, 6, Some((5, A)), 15);
    let union_bc: PatchRect = (5, 100, 130, 250);
    let steps = [
        (f1, true, (0u32, 0usize, 12u32)),
        (f2, true, (1, rect_bytes(A), 0)),
        // Not shown: the window never drew it.
        (f3, false, (0, 0, 0)),
        (f4, true, (1, rect_bytes(union_bc), 0)),
        (f5, true, (0, 0, 1)),
        (f6, true, (1, rect_bytes(A), 0)),
    ];
    let mut first = true;
    for (n, (mut f, shown, (parts, bytes, wholes))) in steps.into_iter().enumerate() {
        store.apply(f.tiles.as_mut().unwrap());
        if !shown {
            continue;
        }
        let mut cpu = chrome(TARGET.0, TARGET.1);
        f.present(&mut cpu, AREA, (0.0, 0.0), 1.0);
        let p = plan(&input(&f, AREA, (0.0, 0.0), 1.0, TARGET), &SceneConfig::default());
        assert_eq!(p.cpu, None);
        let s = execute(&mut cache, &p, 1, &mut be).expect("fits");
        if let Some((x, y, got, want)) = first_diff(&out_canvas(&be), &cpu) {
            panic!("step {n}: pixel ({x}, {y}): gpu {got:08x}, cpu {want:08x}");
        }
        if first {
            first = false;
            assert!(s.uploads >= wholes && s.part_uploads == 0, "step {n}: {s:?}");
            continue;
        }
        assert_eq!((s.part_uploads, s.part_bytes), (parts, bytes), "step {n}: {s:?}");
        assert_eq!(s.uploads, parts + wholes, "step {n}: {s:?}");
        assert_eq!(s.upload_bytes, bytes + wholes as usize * 256 * 256 * 4, "step {n}: {s:?}");
    }
}

fn shown(cache: &mut TileCache, be: &mut Recorder, f: &Frame, epoch: u64) -> FrameStats {
    let p = plan(&input(f, AREA, (0.0, 0.0), 1.0, TARGET), &SceneConfig::default());
    execute(cache, &p, epoch, be).expect("fits")
}

#[test]
fn the_cache_takes_a_part_only_from_the_generation_the_patch_starts_at() {
    let f1 = page(&|_, _| 1);
    let mut cache = TileCache::new(CacheConfig::default());
    let mut be = Recorder::default();
    shown(&mut cache, &mut be, &f1, 1);
    be.rects.clear();
    // The base matches: a part, at its place in the slot.
    let f2 = with_tile(&f1, 2, Some((1, A)), 11);
    let s = shown(&mut cache, &mut be, &f2, 1);
    assert_eq!((s.uploads, s.part_uploads), (1, 1));
    assert_eq!((be.rects[0].1, be.rects[0].2, be.rects[0].3, be.rects[0].4), (10, 20, 50, 50));
    // The patch starts at a generation the slot does not hold: the whole tile.
    let f3 = with_tile(&f2, 4, Some((3, B)), 12);
    let s = shown(&mut cache, &mut be, &f3, 1);
    assert_eq!((s.uploads, s.part_uploads, s.upload_bytes), (1, 0, 256 * 256 * 4));
    // No patch info: the whole tile.
    let f4 = with_tile(&f3, 5, None, 13);
    let s = shown(&mut cache, &mut be, &f4, 1);
    assert_eq!((s.uploads, s.part_uploads), (1, 0));
    // A chain that does not end at the generation: the whole tile.
    let mut f5 = with_tile(&f4, 6, Some((5, C)), 14);
    f5.tiles.as_mut().unwrap().updates.iter_mut().find(|u| (u.key.col, u.key.row) == (1, 1)).unwrap().patch = Some(Arc::from([PatchStep { base: 5, gen: 9, rect: C }]));
    let s = shown(&mut cache, &mut be, &f5, 1);
    assert_eq!((s.uploads, s.part_uploads), (1, 0));
    // A hostile rectangle: the whole tile.
    let mut f6 = with_tile(&f5, 7, Some((6, C)), 15);
    f6.tiles.as_mut().unwrap().updates.iter_mut().find(|u| (u.key.col, u.key.row) == (1, 1)).unwrap().patch = Some(Arc::from([PatchStep { base: 6, gen: 7, rect: (0, 0, 300, 10) }]));
    let s = shown(&mut cache, &mut be, &f6, 1);
    assert_eq!((s.uploads, s.part_uploads), (1, 0));
    // A tab restart (epoch), a dropped tab and a lost context all forget the slot.
    let f7 = with_tile(&f6, 8, Some((7, A)), 16);
    let s = shown(&mut cache, &mut be, &f7, 2);
    assert_eq!(s.part_uploads, 0, "a new epoch");
    assert!(s.uploads >= 12);
    let f8 = with_tile(&f7, 9, Some((8, A)), 17);
    cache.invalidate_tab(7);
    let s = shown(&mut cache, &mut be, &f8, 2);
    assert_eq!(s.part_uploads, 0, "a dropped tab");
    let f9 = with_tile(&f8, 10, Some((9, A)), 18);
    cache.invalidate_all();
    let s = shown(&mut cache, &mut be, &f9, 2);
    assert_eq!(s.part_uploads, 0, "a lost context");
    // And right after, the patch is used again.
    let f10 = with_tile(&f9, 11, Some((10, B)), 19);
    let s = shown(&mut cache, &mut be, &f10, 2);
    assert_eq!((s.uploads, s.part_uploads, s.part_bytes), (1, 1, rect_bytes(B)));
    assert_eq!(cache.stats.part_uploads, 2);
}

#[test]
fn an_evicted_tile_is_uploaded_whole_whatever_its_patch_says() {
    let f1 = page(&|_, _| 1);
    let cfg = CacheConfig { capacity_slots: 12, prefetch_per_frame: 0 };
    let mut cache = TileCache::new(cfg);
    let mut be = Recorder::default();
    shown(&mut cache, &mut be, &f1, 1);
    // Scroll far away so (1, 1) is evicted, then come back with a patched tile.
    let p = plan(&input(&f1, AREA, (0.0, 2100.0), 1.0, TARGET), &SceneConfig::default());
    execute(&mut cache, &p, 1, &mut be).unwrap();
    let f2 = with_tile(&f1, 2, Some((1, A)), 11);
    let s = shown(&mut cache, &mut be, &f2, 1);
    assert_eq!(s.part_uploads, 0);
    assert!(s.uploads >= 12);
}

/// A small square that moves over a page the compositor cannot animate (the
/// page repaints it): its damage is a small part of up to four tiles. The
/// bytes that go up per frame with the changed parts, and without (a whole
/// tile each time).
#[test]
fn a_small_animated_square_uploads_a_fraction_of_the_tiles() {
    const SIDE: i32 = 48;
    let run = |parts: bool| -> (u64, u64) {
        let mut cache = TileCache::new(CacheConfig::default());
        let mut be = Recorder::default();
        let mut store = TileStore::new();
        let mut f = page(&|_, _| 1);
        let mut gens = std::collections::HashMap::new();
        store.apply(f.tiles.as_mut().unwrap());
        shown(&mut cache, &mut be, &f, 1);
        let (mut bytes, mut frames) = (0u64, 0u64);
        let at = |n: i32| (200 + n * 5 % 120, 200 + n * 3 % 120);
        for n in 1..=60 {
            let ((ox, oy), (nx, ny)) = (at(n - 1), at(n));
            // Page px damaged: both positions of the square.
            let dmg = (ox.min(nx), oy.min(ny), ox.max(nx) + SIDE, oy.max(ny) + SIDE);
            let mut g = f.clone();
            for (c, r) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let (x0, y0) = ((dmg.0 - c * 256).max(0), (dmg.1 - r * 256).max(0));
                let (x1, y1) = ((dmg.2 - c * 256).min(256), (dmg.3 - r * 256).min(256));
                if x0 >= x1 || y0 >= y1 {
                    continue;
                }
                let gen = gens.entry((c, r)).or_insert(1u64);
                let base = *gen;
                *gen += 1;
                g = with_tile_at(&g, (c, r), *gen, Some((base, (x0 as u16, y0 as u16, x1 as u16, y1 as u16))), n as u32 * 10 + (c + 2 * r) as u32);
            }
            f = g;
            let mut sent = f.clone();
            store.apply(sent.tiles.as_mut().unwrap());
            if !parts {
                for u in &mut sent.tiles.as_mut().unwrap().updates {
                    u.patch = None;
                }
            }
            let s = shown(&mut cache, &mut be, &sent, 1);
            bytes += s.upload_bytes as u64;
            frames += 1;
        }
        (bytes, frames)
    };
    let (whole, frames) = run(false);
    let (part, _) = run(true);
    eprintln!("small square: {frames} frames, {} KiB per frame uploaded as whole tiles, {} KiB per frame with the changed parts", whole / 1024 / frames, part / 1024 / frames);
    assert!(part * 5 < whole, "{part} against {whole}");

}
