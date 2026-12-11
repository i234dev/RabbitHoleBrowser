//! Self-check of the GL compositor against the software path on a
//! synthetic frame (canvas, fixed, sticky and scrolling layers, layer
//! properties, overlay alpha). Run by the unit test and by
//! `rabbithole composite-bench --selftest`. macOS creates GL contexts
//! on the main thread only, so the test skips there.

use std::sync::Arc;

use rabbithole_engine::gfx::{Canvas, Color, Rect};
use rabbithole_engine::layout::display_list::StickyPatch;
use rabbithole_engine::layout::paint::{LayerMotion, LayerProps, PageLayer, RasterForeground, VideoBackdrop, VideoGroupFilter, VideoPlane};
use rabbithole_engine::style::computed::FilterOp;
use rabbithole_engine::style::computed::{Edges, Length};

use super::compositor::{Compositor, Scene};
use super::plan::{GpuConfig, TextureStrategy, UploadMode};
use super::GlBackend;
use super::plan::IRect;
use super::Backend;
use crate::gui::content::{Frame, PictureSource, Pixels, RemoteVideo, VideoLayer};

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
        chrome_bg: Color::BLACK,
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

/// Straight RGBA of a `w` x `h` picture (a gradient, so scaling shows).
pub(super) struct TestPicture(pub Vec<u8>);

impl PictureSource for TestPicture {
    fn bytes(&self) -> &[u8] {
        &self.0
    }
}

pub(super) fn picture(w: u32, h: u32, seed: u32) -> Arc<dyn PictureSource> {
    let mut v = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            v.extend_from_slice(&[(x * 255 / w.max(1)) as u8 ^ seed as u8, (y * 255 / h.max(1)) as u8, ((x + y) * 7 + seed * 31) as u8, 255]);
        }
    }
    Arc::new(TestPicture(v))
}

/// A video stream showing a `w` x `h` picture.
pub(super) fn stream(w: u32, h: u32, seed: u32) -> Arc<RemoteVideo> {
    let v = Arc::new(RemoteVideo::new());
    v.set(picture(w, h, seed), (w, h));
    v
}

/// A plane drawing `dest` (CSS px = device px at scale 1, relative to the
/// page area) from a `size` picture with `device_clip` = the rounded-out dest.
pub(super) fn plane(dest: Rect, size: (u32, u32)) -> VideoPlane {
    let clip = Rect::new(dest.x.floor(), dest.y.floor(), dest.right().ceil() - dest.x.floor(), dest.bottom().ceil() - dest.y.floor());
    // The pixels the picture covers only partly show the page colour.
    let (w, h) = (clip.w as u32, clip.h as u32);
    let mut edges = Vec::new();
    for y in 0..h {
        let py = clip.y + y as f32;
        if py < dest.y || py + 1.0 > dest.bottom() {
            edges.extend((0..w).map(|x| (x, y, 0x00_3366_99)));
        } else {
            if clip.x < dest.x {
                edges.push((0, y, 0x00_3366_99));
            }
            if clip.right() > dest.right() && (w > 1 || clip.x >= dest.x) {
                edges.push((w - 1, y, 0x00_3366_99));
            }
        }
    }
    VideoPlane::from_parts(dest, Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32), clip, false, None, edges, Vec::new(), clip, 0.0, Vec::new(), None)
}

fn rebuild(p: &VideoPlane, f: impl FnOnce(&VideoPlane) -> VideoPlane) -> VideoPlane {
    f(p)
}

/// `plane` with an irregular clip: the four corners cut by `r` px.
fn rounded(p: &VideoPlane, r: u32) -> VideoPlane {
    let clip = p.device_clip();
    let (w, h) = (clip.w as u32, clip.h as u32);
    let mut out = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let dx = (r as i32 - 1 - x.min(w - 1 - x) as i32).max(0) as f32;
            let dy = (r as i32 - 1 - y.min(h - 1 - y) as i32).max(0) as f32;
            let d = (dx * dx + dy * dy).sqrt();
            if d > 0.0 {
                let coverage = (255.0 - (d / r as f32 * 255.0 * 1.4).min(255.0)).clamp(0.0, 254.0) as u8;
                out.push((x, y, 0x00_eeee_ee, coverage));
            }
        }
    }
    rebuild(p, |p| VideoPlane::from_parts(p.dest, p.src, p.clip, p.pixelated, None, p.edges().to_vec(), out, clip, p.raster_offset_y(), Vec::new(), None))
}

/// `plane` with ink over it: a translucent bar and an opaque block.
fn with_foreground(p: &VideoPlane) -> VideoPlane {
    let clip = p.device_clip();
    let (w, h) = (clip.w as usize, clip.h as usize);
    let mut px = vec![0u32; w * h];
    for y in h * 3 / 4..h {
        px[y * w..(y + 1) * w].fill(0x80_4040_40);
    }
    for y in 5..20.min(h) {
        px[y * w + 6..y * w + 30.min(w)].fill(0xff_f0f0_20);
    }
    let fg = RasterForeground::from_parts(w, px).expect("whole rows");
    rebuild(p, |p| VideoPlane::from_parts(p.dest, p.src, p.clip, p.pixelated, Some(Arc::new(fg)), p.edges().to_vec(), p.clipped().to_vec(), clip, p.raster_offset_y(), Vec::new(), None))
}

/// `plane` with a `backdrop-filter` box over it.
fn with_backdrop(p: &VideoPlane) -> VideoPlane {
    let backdrop = VideoBackdrop { rect: Rect::new(10.0, 10.0, 50.0, 30.0), radii: [(0.0, 0.0); 4], filters: vec![FilterOp::Brightness(0.5)] };
    rebuild(p, |p| VideoPlane::from_parts(p.dest, p.src, p.clip, p.pixelated, None, p.edges().to_vec(), p.clipped().to_vec(), p.device_clip(), p.raster_offset_y(), vec![backdrop], None))
}

/// A frame (canvas, a fixed layer partly under the videos) showing `videos`.
pub(super) fn video_frame(videos: Vec<(VideoPlane, (u32, u32), Arc<RemoteVideo>)>) -> Frame {
    let fixed = solid_layer(100, 40, LayerMotion::Fixed, Color::rgb(255, 0, 0));
    let mut f = frame(canvas(400, 700), vec![fixed], Vec::new());
    f.video = videos.into_iter().map(|(p, size, v)| VideoLayer::remote(p, size, v)).collect();
    f
}

/// Named cases for the video comparison: (name, frame, page scroll, must
/// use the CPU fallback).
pub(super) fn video_cases() -> Vec<(&'static str, Frame, f32, bool)> {
    let size = (64, 36);
    let plain = plane(Rect::new(40.0, 10.0, 64.0, 36.0), size);
    let scaled = plane(Rect::new(20.0, 60.0, 192.0, 108.0), size);
    let fractional = plane(Rect::new(30.5, 20.25, 101.5, 57.5), size);
    let shared = stream(64, 36, 1);
    let mut cases = vec![
        ("plain", video_frame(vec![(plain.clone(), size, shared.clone())]), 0.0, false),
        ("scaled", video_frame(vec![(scaled.clone(), size, stream(64, 36, 2))]), 0.0, false),
        ("fractional edges", video_frame(vec![(fractional, size, stream(64, 36, 3))]), 0.0, true),
        ("rounded clip", video_frame(vec![(rounded(&scaled, 14), size, stream(64, 36, 4))]), 0.0, false),
        ("foreground", video_frame(vec![(with_foreground(&scaled), size, stream(64, 36, 5))]), 0.0, false),
        ("partly outside right", video_frame(vec![(plane(Rect::new(300.0, 100.0, 192.0, 108.0), size), size, stream(64, 36, 6))]), 0.0, false),
        ("partly above and left", video_frame(vec![(plane(Rect::new(-60.0, -30.0, 192.0, 108.0), size), size, stream(64, 36, 7))]), 0.0, false),
        ("overlapping videos", video_frame(vec![(plain.clone(), size, shared.clone()), (plane(Rect::new(65.0, 25.0, 128.0, 72.0), size), size, stream(64, 36, 8))]), 0.0, false),
    ];
    // A video of an iframe: the child's plane mapped into the owner's raster.
    let child = with_foreground(&plane(Rect::new(10.0, 10.0, 64.0, 36.0), size));
    let in_frame = child.in_frame((0.0, 0.0), (50.0, 90.0), (0.0, 0.0), 0.0, 1.0);
    cases.push(("iframe", video_frame(vec![(in_frame, size, stream(64, 36, 9))]), 0.0, false));
    // Scrolled away from the frame's scroll: software draws no video.
    cases.push(("scrolled", video_frame(vec![(scaled, size, stream(64, 36, 10))]), 40.0, false));
    let backdrop = video_frame(vec![(with_backdrop(&plain), size, stream(64, 36, 11))]);
    cases.push(("backdrop off scroll", backdrop.clone(), 40.0, false));
    cases.push(("backdrop", backdrop, 0.0, true));
    let group = VideoGroupFilter { filters: vec![FilterOp::Brightness(0.5)], inner: None };
    let filtered = VideoPlane::from_parts(plain.dest, plain.src, plain.clip, false, None, Vec::new(), Vec::new(), plain.device_clip(), 0.0, Vec::new(), Some(group));
    cases.push(("group filter", video_frame(vec![(filtered, size, stream(64, 36, 12))]), 0.0, true));
    cases
}

/// Resize one window around a picture while holding the frame and page area fixed.
pub(super) fn resize_video_case(wide_clip: bool) -> Frame {
    let size = (64, 36);
    let p = with_foreground(&plane(Rect::new(200.0, 140.0, 160.0, 100.0), size));
    let p = if wide_clip {
        let clip = Rect::new(200.0, 140.0, 170.0, 100.0);
        VideoPlane::from_parts(p.dest, p.src, clip, false, p.foreground, Vec::new(), Vec::new(), clip, 0.0, Vec::new(), None)
    } else {
        p
    };
    video_frame(vec![(p, size, stream(64, 36, 13))])
}

pub(super) fn resize_video_scene<'a>(chrome: &'a Canvas, frame: &'a Frame, wide_clip: bool) -> Scene<'a> {
    let mut scene = scene(&chrome.data, Some(frame), 0.0);
    scene.window = (chrome.width, chrome.height);
    scene.target = scene.window;
    if wide_clip {
        scene.area = Rect::new(0.0, 50.0, 399.5, 249.5);
    }
    scene
}

fn video_checks(comp: &mut super::Compositor<super::GlBackend>, window: &Canvas, chrome_color: Color) -> Result<(), String> {
    let rect = IRect::covering(area());
    for (name, f, scroll, soft) in video_cases() {
        let before = comp.stats;
        comp.render(&scene(&window.data, Some(&f), scroll))?;
        let gl = comp.backend.read_pixels(rect);
        let mut want = Canvas::new(WIN.0, WIN.1);
        want.clear(chrome_color);
        f.present(&mut want, area(), (0.0, scroll), 1.0);
        let (max, over) = max_diff(&gl, &want, rect);
        if max != 0 || over != 0 {
            return Err(format!("video case {name}: max channel diff {max}, {over} pixels differ"));
        }
        let fell_back = comp.stats.video_soft_fallbacks - before.video_soft_fallbacks;
        if fell_back != soft as u64 {
            return Err(format!("video case {name}: {fell_back} CPU fallbacks, expected {}", soft as u64));
        }
        let shown = f.video.len() as u64 * (!soft && scroll == 0.0) as u64;
        if comp.stats.video_uploads - before.video_uploads != shown {
            return Err(format!("video case {name}: {} uploads, expected {shown}", comp.stats.video_uploads - before.video_uploads));
        }
        // The same picture again: nothing uploaded, same pixels.
        let uploads = comp.stats.video_uploads;
        comp.render(&scene(&window.data, Some(&f), scroll))?;
        if comp.stats.video_uploads != uploads {
            return Err(format!("video case {name}: an unchanged picture was uploaded again"));
        }
        if comp.backend.read_pixels(rect) != gl {
            return Err(format!("video case {name}: the cached texture drew different pixels"));
        }
    }
    video_resize_checks(comp, chrome_color)?;
    Ok(())
}

fn video_resize_checks(comp: &mut super::Compositor<super::GlBackend>, chrome_color: Color) -> Result<(), String> {
    for wide_clip in [false, true] {
        let mut frame = resize_video_case(wide_clip);
        if wide_clip {
            // Make the fractional boundary expose the window background.
            frame.canvas = canvas(220, 550);
        }
        for (window, offset, expected_uploads) in [
            ((300, 240), (0, 0), 1),
            (WIN, (0, 0), 1),
            (WIN, (7, 11), 0),
            ((250, 210), (0, 0), 1),
            ((200, 190), (0, 0), 0),
            (WIN, (0, 0), 1),
        ] {
            let mut background = Canvas::new(window.0, window.1);
            background.clear(chrome_color);
            // Opaque chrome above the visible part of the video.
            let overlay = Rect::new(215.0, 195.0, 15.0, 8.0);
            background.fill_rect(area(), Color::BLACK);
            background.fill_rect(overlay, Color::rgb(3, 5, 7));
            for y in 195..203.min(window.1) {
                for x in 215..230.min(window.0) {
                    background.data[(y * window.0 + x) as usize] |= 0xff00_0000;
                }
            }
            let mut scene = resize_video_scene(&background, &frame, wide_clip);
            scene.target = (window.0 + offset.0 as u32, window.1 + offset.1 as u32);
            scene.offset = offset;
            scene.overlay = true;
            scene.chrome_bg = chrome_color;
            let before = comp.stats;
            comp.render(&scene)?;
            let rect = IRect::new(0, 0, window.0 as i32, window.1 as i32);
            let gl = comp.backend.read_pixels(IRect::new(offset.0, offset.1, rect.w, rect.h));
            let mut want = Canvas::new(window.0, window.1);
            want.clear(chrome_color);
            frame.present(&mut want, scene.area, scene.scroll, scene.scale);
            want.fill_rect(overlay, Color::rgb(3, 5, 7));
            let (max, over) = max_diff(&gl, &want, rect);
            let soft = wide_clip && window.0 >= 370;
            let uploads = if soft { 0 } else { expected_uploads };
            if max != 0 || comp.stats.video_uploads - before.video_uploads != uploads
                || comp.stats.video_soft_fallbacks - before.video_soft_fallbacks != soft as u64 {
                return Err(format!("video resize {window:?}+{offset:?} wide_clip={wide_clip}: max channel diff {max} ({over} pixels over 2), uploads={}, fallbacks={}",
                    comp.stats.video_uploads - before.video_uploads, comp.stats.video_soft_fallbacks - before.video_soft_fallbacks));
            }
        }
    }
    Ok(())
}

/// Ok(renderer description) when every comparison is within 2 per channel.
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
    video_checks(comp, &window, chrome_color)
}
