//! Self-check of the GL compositor against the software path on a
//! synthetic frame (canvas, fixed, sticky and scrolling layers, layer
//! properties, overlay alpha). Run by the unit test and by
//! `rabbithole composite-bench --selftest`. macOS creates GL contexts
//! on the main thread only, so the test skips there.

use std::sync::Arc;

use rabbithole_engine::gfx::{Canvas, Color, Rect};
use rabbithole_engine::layout::display_list::StickyPatch;
use rabbithole_engine::layout::paint::{LayerMotion, LayerProps, PageLayer};
use rabbithole_engine::style::computed::{Edges, Length};

use super::compositor::{Compositor, Scene};
use super::plan::{GpuConfig, TextureStrategy, UploadMode};
use super::GlBackend;
use super::plan::IRect;
use super::Backend;
use crate::gui::content::{Frame, Pixels};

pub(super) const WIN: (u32, u32) = (400, 300);

pub(super) fn area() -> Rect {
    Rect::new(0.0, 50.0, 400.0, 250.0)
}

pub(super) fn canvas(w: u32, h: u32) -> Arc<Pixels> {
    let data = (0..w * h).map(|i| (i % w) << 16 | (i / w % 256) << 8 | 0x40).collect::<Vec<u32>>().into();
    Arc::new(Pixels { width: w, height: h, data })
}

pub(super) fn frame(canvas: Arc<Pixels>, layers: Vec<Arc<PageLayer>>, props: Vec<LayerProps>) -> Frame {
    Frame {
        seq: 1,
        video: Vec::new(),
        layers,
        layer_props: props,
        raster_timing: None,
        canvas,
        origin: (0.0, 0.0),
        scale: 1.0,
        scroll: (0.0, 0.0),
        content: (400.0, 2000.0),
        background: Color::WHITE,
        scroll_containers: Arc::new(Vec::new()),
    }
}

pub(super) fn solid_layer(w: u32, h: u32, motion: LayerMotion, color: Color) -> Arc<PageLayer> {
    Arc::new(PageLayer::from_paint(w, h, motion, |c| c.fill_rect(Rect::new(0.0, 0.0, w as f32, h as f32), color)))
}

pub(super) fn sticky(top: f32) -> LayerMotion {
    let inset = Edges { top: Length::Px(top), right: Length::Auto, bottom: Length::Auto, left: Length::Auto };
    let r = Rect::new(0.0, 100.0, 100.0, 20.0);
    LayerMotion::Sticky {
        patch: StickyPatch { item: 0, scope: 0, margin_rect: r, border_rect: r, cb: Rect::new(0.0, 0.0, 400.0, 2000.0), inset, bounds: r, port: None },
        viewport: (400.0, 250.0),
        at: (0.0, 0.0),
    }
}

pub(super) fn scene<'a>(chrome: &'a [u32], frame: Option<&'a Frame>, scroll: f32) -> Scene<'a> {
    Scene {
        target: WIN,
        offset: (0, 0),
        window: WIN,
        chrome,
        overlay: false,
        area: area(),
        scroll: (0.0, scroll),
        scale: 1.0,
        frame,
        page_bg: Color::WHITE,
        clear: Color::BLACK,
    }
}

fn max_diff(gl: &[u32], soft: &Canvas, rect: IRect) -> (u32, usize) {
    let w = rect.w as usize;
    let (mut max, mut over) = (0, 0);
    for row in 0..rect.h as usize {
        let s = &soft.data[(rect.y as usize + row) * soft.width as usize + rect.x as usize..][..w];
        for (g, s) in gl[row * w..(row + 1) * w].iter().zip(s) {
            let d = (0..3).map(|c| (((g >> (c * 8)) & 255) as i32 - ((s >> (c * 8)) & 255) as i32).unsigned_abs()).max().unwrap();
            max = max.max(d);
            over += (d > 2) as usize;
        }
    }
    (max, over)
}

/// Every strategy combination (and an upload through pixel buffers), at
/// the real texture limit and with the limit forced down to 512 so the
/// canvas has to be split.
fn configs() -> Vec<GpuConfig> {
    let mut v = Vec::new();
    for textures in [TextureStrategy::Tiles, TextureStrategy::Big, TextureStrategy::Array] {
        for atlas in [false, true] {
            v.push(GpuConfig { textures, atlas, upload: UploadMode::Direct });
        }
        v.push(GpuConfig { textures, atlas: true, upload: UploadMode::Pbo });
    }
    v
}

/// Ok(renderer description) when every comparison is within 2 per channel,
/// for every texture strategy.
pub fn gl_readback() -> Result<String, String> {
    let mut comp = super::offscreen(WIN).map_err(|e| format!("no GL context: {e}"))?;
    let description = comp.backend.description.clone();
    for limit in [None, Some(512)] {
        if let Some(n) = limit {
            comp.backend.limit_texture_size(n);
        }
        for cfg in configs() {
            comp.set_config(cfg);
            check(&mut comp).map_err(|e| format!("{} (texture limit {limit:?}): {e}", cfg.label()))?;
        }
    }
    Ok(description)
}

/// Compare the compositor with `Frame::present` on synthetic frames.
fn check(comp: &mut Compositor<GlBackend>) -> Result<(), String> {
    let chrome_color = Color::rgb(0xf1, 0xf3, 0xf4);
    let mut window = Canvas::new(WIN.0, WIN.1);
    window.clear(chrome_color);
    window.fill_rect(area(), Color::BLACK);
    let rect = IRect::covering(area());
    let fixed = solid_layer(120, 30, LayerMotion::Fixed, Color::rgba(200, 30, 30, 255));
    let faint = Arc::new(PageLayer::from_paint(400, 40, LayerMotion::Fixed, |c| c.fill_rect(Rect::new(20.0, 10.0, 200.0, 20.0), Color::rgba(0, 0, 255, 100))));
    let stuck = solid_layer(100, 130, sticky(10.0), Color::rgba(10, 120, 10, 255));
    let scrolling = solid_layer(80, 25, LayerMotion::Scroll, Color::rgba(250, 200, 0, 255));
    let f = frame(canvas(400, 1100), vec![scrolling, fixed, faint.clone(), stuck.clone()], Vec::new());
    for scroll in [0.0f32, 37.0, 120.0, 260.0, 400.0, 700.0] {
        comp.render(&scene(&window.data, Some(&f), scroll))?;
        let gl = comp.backend.read_pixels(rect);
        let mut soft = Canvas::new(WIN.0, WIN.1);
        soft.clear(chrome_color);
        f.present(&mut soft, area(), (0.0, scroll), 1.0);
        let (max, over) = max_diff(&gl, &soft, rect);
        if max > 2 || over != 0 {
            return Err(format!("scroll {scroll}: max channel diff {max}, {over} pixels over 2"));
        }
    }
    // Layer properties: a 50% translated layer over the plain canvas.
    let solid = solid_layer(100, 40, LayerMotion::Fixed, Color::rgba(200, 40, 40, 255));
    let props = LayerProps { transform: [1.0, 0.0, 0.0, 1.0, 10.0, 5.0], opacity: 0.5 };
    let g = frame(canvas(400, 1100), vec![solid], vec![props]);
    comp.render(&scene(&window.data, Some(&g), 0.0))?;
    let gl = comp.backend.read_pixels(rect);
    let mut base = Canvas::new(WIN.0, WIN.1);
    base.clear(chrome_color);
    frame(canvas(400, 1100), Vec::new(), Vec::new()).present(&mut base, area(), (0.0, 0.0), 1.0);
    // Expected: source-over of (200, 40, 40) at 50% on the canvas.
    let mut over = 0;
    for y in 0..rect.h as usize {
        for x in 0..rect.w as usize {
            let inside = (10..110).contains(&x) && (5..45).contains(&y);
            let below = base.data[(rect.y as usize + y) * WIN.0 as usize + x];
            let got = gl[y * rect.w as usize + x];
            for (shift, src) in [(16u32, 200.0f32), (8, 40.0), (0, 40.0)] {
                let b = ((below >> shift) & 255) as f32;
                let want = if inside { src * 0.5 + b * 0.5 } else { b };
                let have = ((got >> shift) & 255) as f32;
                if (want - have).abs() > 2.0 {
                    over += 1;
                }
            }
        }
    }
    if over != 0 {
        return Err(format!("{over} channels off by more than 2 with a translated 50% layer"));
    }
    // A new canvas with a few rows changed (dirty row uploads), and a
    // different set of layers (atlas space freed and reused).
    let mut changed = (*canvas(400, 1100)).clone();
    let crate::gui::content::PixelData::Owned(v) = &mut changed.data else { unreachable!() };
    for row in [30usize, 31, 600, 1000] {
        for px in &mut v[row * 400 + 10..row * 400 + 300] {
            *px ^= 0x00ff_00ff;
        }
    }
    let extra = solid_layer(90, 35, LayerMotion::Fixed, Color::rgba(30, 30, 200, 255));
    let h = frame(Arc::new(changed), vec![stuck, extra, faint], Vec::new());
    for scroll in [0.0f32, 10.0, 500.0, 800.0] {
        comp.render(&scene(&window.data, Some(&h), scroll))?;
        let gl = comp.backend.read_pixels(rect);
        let mut soft = Canvas::new(WIN.0, WIN.1);
        soft.clear(chrome_color);
        h.present(&mut soft, area(), (0.0, scroll), 1.0);
        let (max, over) = max_diff(&gl, &soft, rect);
        if max > 2 || over != 0 {
            return Err(format!("changed canvas, scroll {scroll}: max channel diff {max}, {over} pixels over 2"));
        }
    }
    // Overlay alpha from the chrome canvas: 50% black over the page.
    let mut overlay = window.data.clone();
    for p in overlay.iter_mut().skip(100 * WIN.0 as usize).take(WIN.0 as usize) {
        *p = 0x80_000000; // premultiplied black at alpha 128
    }
    let mut sc = scene(&overlay, Some(&g), 0.0);
    sc.overlay = true;
    comp.render(&sc)?;
    let gl = comp.backend.read_pixels(rect);
    let row = 100 - rect.y as usize;
    let below = base.data[100 * WIN.0 as usize + 300];
    let got = gl[row * rect.w as usize + 300];
    let want = ((below >> 8) & 255) as f32 * 127.0 / 255.0;
    if ((((got >> 8) & 255) as f32) - want).abs() > 2.0 {
        return Err(format!("overlay row: got {got:x} below {below:x}"));
    }
    Ok(())
}
