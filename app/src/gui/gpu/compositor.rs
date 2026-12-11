//! The compositor: turns a [`Frame`] (page canvas, layers, layer
//! properties), the CPU-painted window chrome and the current scroll into
//! draw calls on a [`Backend`].
//!
//! Textures are cached by identity: the canvas tiles by the canvas `Arc`,
//! the layer bands by the layer `Arc` (the content thread shares unchanged
//! layers between frames), the chrome by its rows.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use rabbithole_engine::gfx::{Canvas, Color, Rect};
use rabbithole_engine::layout::paint::PageLayer;
use rabbithole_engine::script::FrameTiming;

use super::backend::{Backend, Quad, TextureId};
use super::plan::{array_edge, atlas_candidate, bounds_of, dirty_runs, dirty_runs_in, is_pixel_exact, layer_corners, mean_p95, plan_tiles, AtlasPacker, GpuConfig, IRect, TextureStrategy, TileSpec, UploadMode, ATLAS_EDGE, TILE};
use super::video::{self, VideoTextures};
use crate::gui::content::{Frame, Pixels};

/// Everything one presented frame is made of.
pub struct Scene<'a> {
    /// Size of the surface drawn into (the whole window).
    pub target: (u32, u32),
    /// Where the UI canvas goes in the surface (Android insets).
    pub offset: (i32, i32),
    /// Size of the chrome canvas.
    pub window: (u32, u32),
    /// The chrome canvas: premultiplied ARGB inside `area` (overlays over
    /// the page, see `overlay.rs`), opaque RGB elsewhere (alpha byte 0).
    pub chrome: &'a [u32],
    /// Does the chrome have any ink inside `area`?
    pub overlay: bool,
    /// The page area (device px, canvas coordinates).
    pub area: Rect,
    pub scroll: (f32, f32),
    pub scale: f32,
    pub frame: Option<&'a Frame>,
    /// Shown where there is no frame.
    pub page_bg: Color,
    /// Window background below the page when its canvas does not cover it.
    pub chrome_bg: Color,
    /// Outside the canvas (Android insets).
    pub clear: Color,
}

/// Upload counters (reset by the caller), for the harness and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stats {
    pub frames: u64,
    /// Canvas slices (tiles, big textures, array layers) uploaded, whole
    /// or in part.
    pub tile_uploads: u64,
    pub layer_uploads: u64,
    pub chrome_rows: u64,
    pub soft_frames: u64,
    /// Slices of a new canvas identical to the previous one (not re-uploaded).
    pub tiles_skipped: u64,
    pub bytes: u64,
    /// Video pictures composited and uploaded (also counted in `bytes`).
    pub video_uploads: u64,
    pub video_bytes: u64,
    /// Frames whose video planes require CPU composition of the page.
    pub video_soft_fallbacks: u64,
    /// Calls of `Backend::upload`.
    pub upload_calls: u64,
    /// Layer bands placed in an atlas.
    pub atlas_bands: u64,
}

/// Where a rectangle of pixels lives in the backend.
#[derive(Debug, Clone, Copy)]
struct Place {
    tex: TextureId,
    /// Layer of a texture array.
    layer: u32,
    /// The part of the texture, `None` when it is all of it.
    src: Option<IRect>,
    /// Atlas page the rectangle was allocated from.
    atlas: Option<usize>,
}

impl Place {
    fn own(tex: TextureId) -> Place {
        Place { tex, layer: 0, src: None, atlas: None }
    }

    fn quad(&self, corners: [[f32; 2]; 4], opacity: f32, opaque: bool, smooth: bool) -> Quad {
        Quad { texture: self.tex, layer: self.layer, src: self.src, corners, opacity, opaque, smooth }
    }
}

struct TileSet {
    /// Kept (not weak) to compare the next canvas against it slice by slice.
    canvas: Arc<Pixels>,
    size: (u32, u32),
    strategy: TextureStrategy,
    edge: u32,
    slices: Vec<(TileSpec, Place)>,
}

struct BandTex {
    rect: Rect,
    tiles: Vec<(TileSpec, Place)>,
}

struct LayerTex {
    layer: Weak<PageLayer>,
    bands: Vec<BandTex>,
    used: bool,
}

struct ChromeTex {
    tex: TextureId,
    size: (u32, u32),
    shadow: Vec<u32>,
}

struct SoftTex {
    tex: TextureId,
    size: (u32, u32),
}

struct AtlasPage {
    tex: TextureId,
    packer: AtlasPacker,
}

/// One frame's numbers for the trace (ms, bytes, counts).
#[derive(Debug, Clone, Copy, Default)]
struct Sample {
    compose: f32,
    upload: f32,
    bytes: f32,
    binds: f32,
    draws: f32,
    swap: f32,
}

/// Timing of a frame submitted to the backend.
#[derive(Debug)]
pub struct PresentedFrame {
    pub picture: Option<(FrameTiming, &'static str)>,
    pub compose: Duration,
    pub present: Duration,
}

pub struct Compositor<B: Backend> {
    pub backend: B,
    pub stats: Stats,
    tileset: Option<TileSet>,
    layers: HashMap<usize, LayerTex>,
    chrome: Option<ChromeTex>,
    soft: Option<SoftTex>,
    soft_canvas: Canvas,
    cfg: GpuConfig,
    atlases: Vec<Option<AtlasPage>>,
    /// Time spent inside `Backend::upload` in the current frame.
    upload_time: Duration,
    samples: Vec<Sample>,
    #[cfg(test)]
    last_counts: super::backend::DrawCounts,
    video: VideoTextures,
}

/// Largest edge of a canvas texture of the `big` strategy.
const MAX_BIG_EDGE: u32 = 16384;
/// Dirty row runs separated by fewer equal rows than this are one upload.
const DIRTY_MERGE: usize = 8;

/// Do two canvases of the same size hold the same pixels in `spec`?
fn tile_equal(a: &Pixels, b: &Pixels, spec: &TileSpec) -> bool {
    let w = a.width as usize;
    (spec.y..spec.y + spec.h).all(|y| {
        let from = y as usize * w + spec.x as usize;
        a.data[from..from + spec.w as usize] == b.data[from..from + spec.w as usize]
    })
}

fn rgba(c: Color) -> [f32; 4] {
    [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0, 1.0]
}

fn rect_corners(x: f32, y: f32, w: f32, h: f32) -> [[f32; 2]; 4] {
    [[x, y], [x + w, y], [x, y + h], [x + w, y + h]]
}

impl<B: Backend> Compositor<B> {
    /// A compositor with the process configuration (`gpu::config()`).
    pub fn new(backend: B) -> Self {
        Self::with_config(backend, super::config())
    }

    pub fn with_config(mut backend: B, cfg: GpuConfig) -> Self {
        backend.set_pbo_uploads(cfg.upload == UploadMode::Pbo);
        Compositor {
            backend,
            stats: Stats::default(),
            tileset: None,
            layers: HashMap::new(),
            chrome: None,
            soft: None,
            soft_canvas: Canvas::new(1, 1),
            video: VideoTextures::default(),
            cfg,
            atlases: Vec::new(),
            upload_time: Duration::ZERO,
            samples: Vec::new(),
            #[cfg(test)]
            last_counts: Default::default(),
        }
    }

    /// Effective choices after backend capability checks and fallbacks.
    pub fn config(&self) -> GpuConfig {
        let upload = if self.backend.pbo_uploads_enabled() {
            UploadMode::Pbo
        } else {
            UploadMode::Direct
        };
        GpuConfig {
            textures: self.strategy(),
            atlas: self.cfg.atlas,
            upload,
        }
    }

    /// Change the strategy: every canvas and layer texture is dropped and
    /// uploaded again by the next frame.
    pub fn set_config(&mut self, cfg: GpuConfig) {
        if let Some(set) = self.tileset.take() {
            self.delete_slices(set.slices.iter().map(|s| s.1));
        }
        let keys: Vec<usize> = self.layers.keys().copied().collect();
        for key in keys {
            self.drop_layer(key);
        }
        for page in std::mem::take(&mut self.atlases).into_iter().flatten() {
            self.backend.delete_texture(page.tex);
        }
        self.backend.set_pbo_uploads(cfg.upload == UploadMode::Pbo);
        self.cfg = cfg;
        self.samples.clear();
    }

    /// `Backend::upload` with the bookkeeping (bytes, calls, time).
    #[allow(clippy::too_many_arguments)]
    fn up(&mut self, tex: TextureId, layer: u32, x: u32, y: u32, w: u32, h: u32, pixels: &[u32], stride: usize) {
        let t = Instant::now();
        self.backend.upload(tex, layer, x, y, w, h, pixels, stride);
        self.upload_time += t.elapsed();
        self.stats.upload_calls += 1;
        self.stats.bytes += w as u64 * h as u64 * 4;
    }

    /// Delete the textures behind `places` (shared textures once, atlas
    /// rectangles given back to their page).
    fn delete_slices(&mut self, places: impl Iterator<Item = Place>) {
        let mut own: Vec<TextureId> = Vec::new();
        for p in places {
            match (p.atlas, p.src) {
                (Some(page), Some(src)) => {
                    let mut empty = false;
                    if let Some(Some(pg)) = self.atlases.get_mut(page) {
                        pg.packer.free(src.x as u32, src.y as u32, src.w as u32);
                        empty = pg.packer.is_empty();
                    }
                    // Keep one page alive; give back the others once empty.
                    if empty && self.atlases.iter().flatten().count() > 1 {
                        if let Some(pg) = self.atlases[page].take() {
                            self.backend.delete_texture(pg.tex);
                        }
                    }
                }
                _ => own.push(p.tex),
            }
        }
        own.sort_unstable();
        own.dedup();
        for t in own {
            self.backend.delete_texture(t);
        }
    }

    fn drop_layer(&mut self, key: usize) {
        if let Some(l) = self.layers.remove(&key) {
            let places: Vec<Place> = l.bands.iter().flat_map(|b| b.tiles.iter().map(|t| t.1)).collect();
            self.delete_slices(places.into_iter());
        }
    }

    /// Counters of the last frame as the backend saw them (tests).
    #[cfg(test)]
    pub fn take_trace_counts(&mut self) -> super::backend::DrawCounts {
        self.last_counts
    }

    /// Number of cached layer entries (tests).
    #[cfg(test)]
    pub fn cached_layers(&self) -> usize {
        self.layers.len()
    }

    /// Draw and present one frame, measuring composition and present separately.
    pub fn render(&mut self, scene: &Scene) -> Result<PresentedFrame, String> {
        let started = Instant::now();
        let trace_config = super::trace_enabled().then(|| self.config());
        self.upload_time = Duration::ZERO;
        let bytes0 = self.stats.bytes;
        self.stats.frames += 1;
        let (ww, wh) = scene.window;
        if scene.chrome.len() != ww as usize * wh as usize || ww == 0 || wh == 0 {
            return Err("chrome canvas does not match its size".into());
        }
        if ww > self.backend.max_texture_size() || wh > self.backend.max_texture_size() {
            return Err(format!("window {ww}x{wh} is larger than the maximum texture"));
        }
        self.upload_chrome(scene.chrome, scene.window)?;
        let chrome_tex = self.chrome.as_ref().map(|c| c.tex).ok_or("no chrome texture")?;
        let b = &mut self.backend;
        b.begin_frame(scene.target.0, scene.target.1, scene.offset, rgba(scene.clear));
        let full = Quad::new(chrome_tex, rect_corners(0.0, 0.0, ww as f32, wh as f32), 1.0, true, false);
        b.draw(&full);
        let area = IRect::covering(scene.area).intersect(&IRect::new(0, 0, ww as i32, wh as i32));
        let mut timing = None;
        if !area.is_empty() {
            b.set_scissor(Some(area));
            timing = self.page(scene, area)?;
            let b = &mut self.backend;
            if scene.overlay {
                b.draw(&Quad { opaque: false, ..full });
            }
            b.set_scissor(None);
        }
        let compose = started.elapsed();
        let swap_start = Instant::now();
        if let Err(e) = self.backend.present() {
            // The textures may be gone with the context.
            self.invalidate();
            return Err(e);
        }
        let swap = swap_start.elapsed();
        let frame = PresentedFrame { picture: timing, compose, present: swap };
        let counts = self.backend.take_counts();
        #[cfg(test)]
        {
            self.last_counts = counts;
        }
        if let Some(config) = trace_config {
            if let Some(frame) = scene.frame.filter(|f| !area.is_empty() && !f.video.is_empty()) {
                let s = self.stats;
                super::trace("video", || format!("videos={} uploads={} bytes={} soft_fallbacks={}", frame.video.len(), s.video_uploads, s.video_bytes, s.video_soft_fallbacks));
            }
            if config != self.config() {
                // A fallback changed the mode during this frame.
                self.samples.clear();
                return Ok(frame);
            }
            let ms = |d: Duration| d.as_secs_f32() * 1000.0;
            self.samples.push(Sample {
                compose: ms(compose),
                upload: ms(self.upload_time),
                bytes: (self.stats.bytes - bytes0) as f32,
                binds: counts.binds as f32,
                draws: counts.draws as f32,
                swap: ms(swap),
            });
            let label = config.label();
            let samples = &mut self.samples;
            super::trace("compose", || {
                let col = |f: fn(&Sample) -> f32| mean_p95(&samples.iter().map(f).collect::<Vec<f32>>());
                let (c, u, by, bi, d, sw) = (col(|s| s.compose), col(|s| s.upload), col(|s| s.bytes), col(|s| s.binds), col(|s| s.draws), col(|s| s.swap));
                let max_upload = samples.iter().map(|s| s.upload).fold(0.0, f32::max);
                let line = format!(
                    "{label} frames={} compose_ms={:.2}/{:.2} upload_ms={:.2}/{:.2}(max {:.2}) bytes={:.0}/{:.0} binds={:.1}/{:.0} draws={:.1}/{:.0} swap_ms={:.2}/{:.2} (mean/p95)",
                    samples.len(),
                    c.0,
                    c.1,
                    u.0,
                    u.1,
                    max_upload,
                    by.0,
                    by.1,
                    bi.0,
                    bi.1,
                    d.0,
                    d.1,
                    sw.0,
                    sw.1
                );
                samples.clear();
                line
            });
            if self.samples.len() > 4096 {
                self.samples.clear();
            }
        }
        Ok(frame)
    }

    /// Forget every cached texture without deleting it (the context that
    /// owned them is lost): the next frame uploads everything again.
    pub fn invalidate(&mut self) {
        self.tileset = None;
        self.atlases.clear();
        self.layers.clear();
        self.chrome = None;
        self.soft = None;
        self.video = VideoTextures::default();
    }

    fn upload_chrome(&mut self, pixels: &[u32], size: (u32, u32)) -> Result<(), String> {
        let w = size.0 as usize;
        if self.chrome.as_ref().is_none_or(|c| c.size != size) {
            if let Some(old) = self.chrome.take() {
                self.backend.delete_texture(old.tex);
            }
            let tex = self.backend.create_texture(size.0, size.1)?;
            self.up(tex, 0, 0, 0, size.0, size.1, pixels, w);
            self.stats.chrome_rows += size.1 as u64;
            self.chrome = Some(ChromeTex { tex, size, shadow: pixels.to_vec() });
            return Ok(());
        }
        let mut c = self.chrome.take().expect("checked");
        for (first, n) in dirty_runs(&c.shadow, pixels, w, 2) {
            let rows = first * w..(first + n) * w;
            self.up(c.tex, 0, 0, first as u32, size.0, n as u32, &pixels[rows.clone()], w);
            c.shadow[rows.clone()].copy_from_slice(&pixels[rows]);
            self.stats.chrome_rows += n as u64;
        }
        self.chrome = Some(c);
        Ok(())
    }

    /// The page area: background, canvas slices, layers (all clipped to
    /// `area`, which is the scissor).
    fn page(&mut self, scene: &Scene, area: IRect) -> Result<Option<(FrameTiming, &'static str)>, String> {
        let Some(frame) = scene.frame else {
            self.video.release(&mut self.backend);
            self.backend.fill(area, rgba(scene.page_bg));
            return Ok(None);
        };
        let bg = if frame.background.a > 0 { Color { a: 255, ..frame.background } } else { Color::WHITE };
        self.backend.fill(area, rgba(bg));
        let window = Rect::new(0.0, 0.0, scene.window.0 as f32, scene.window.1 as f32);
        if let Some((index, reason)) = video::soft_reason(scene, frame, window) {
            super::trace("video-fallback", || {
                let plane = frame.video[index].plane();
                let dest = plane.device_dest(scene.area, scene.scroll, scene.scale);
                let clip = plane.device_clip().translate(scene.area.x, scene.area.y);
                format!("reason={} plane={index} dest=({},{},{},{}) clip=({},{},{},{})",
                    reason.label(), dest.x, dest.y, dest.w, dest.h, clip.x, clip.y, clip.w, clip.h)
            });
            self.stats.video_soft_fallbacks += 1;
            self.video.release(&mut self.backend);
            return self.soft_page(scene, frame, area);
        }
        let place = frame.placement(scene.area, scene.scroll, scene.scale);
        self.update_tiles(&frame.canvas)?;
        let area_rect = Rect::new(area.x as f32, area.y as f32, area.w as f32, area.h as f32);
        if let Some(set) = &self.tileset {
            for (spec, p) in &set.slices {
                let (x, y) = ((place.x as i32 + spec.x as i32) as f32, (place.y as i32 + spec.y as i32) as f32);
                if Rect::new(x, y, spec.w as f32, spec.h as f32).intersect(&area_rect).is_empty() {
                    continue;
                }
                self.backend.draw(&p.quad(rect_corners(x, y, spec.w as f32, spec.h as f32), 1.0, true, false));
            }
        }
        for layer in self.layers.values_mut() {
            layer.used = false;
        }
        for (i, layer) in frame.layers.iter().enumerate() {
            let at = layer.position(scene.area, place.canvas, place.painted, scene.scroll, place.scale);
            let at = ((at.0 as i32) as f32, (at.1 as i32) as f32);
            let props = frame.layer_props.get(i).copied().unwrap_or_default();
            self.update_layer(layer)?;
            let Some(tex) = self.layers.get(&(Arc::as_ptr(layer) as usize)) else { continue };
            let smooth = !is_pixel_exact(&props.transform);
            for band in &tex.bands {
                for (spec, p) in &band.tiles {
                    let local = Rect::new(band.rect.x + spec.x as f32, band.rect.y + spec.y as f32, spec.w as f32, spec.h as f32);
                    let corners = layer_corners(at, local, props.transform);
                    if bounds_of(&corners).intersect(&area_rect).is_empty() {
                        continue;
                    }
                    self.backend.draw(&p.quad(corners, props.opacity, false, smooth));
                }
            }
        }
        // Layers no longer part of the frame lose their textures.
        let dead: Vec<usize> = self.layers.iter().filter(|(_, l)| !l.used).map(|(k, _)| *k).collect();
        for key in dead {
            self.drop_layer(key);
        }
        // Videos go over the layers (as in `Frame::present`).
        let picture = self.video.draw(&mut self.backend, &mut self.stats, &mut self.upload_time, scene, frame, window)?;
        if let Some(timing) = picture {
            return Ok(Some((timing, "layer")));
        }
        if scene.scroll == frame.scroll && scene.scale == frame.scale {
            return Ok(frame.raster_timing.clone().map(|t| (t, "content")));
        }
        Ok(None)
    }

    /// Frames with a video plane: composite the page area on the CPU and
    /// show it as one texture.
    fn soft_page(&mut self, scene: &Scene, frame: &Frame, area: IRect) -> Result<Option<(FrameTiming, &'static str)>, String> {
        self.stats.soft_frames += 1;
        if (self.soft_canvas.width, self.soft_canvas.height) != scene.window {
            self.soft_canvas = Canvas::new(scene.window.0, scene.window.1);
        }
        if !frame.covers_area(scene.window.0, scene.window.1, scene.area, scene.scroll, scene.scale) {
            self.soft_canvas.clear(scene.chrome_bg);
        }
        let timing = frame.present(&mut self.soft_canvas, scene.area, scene.scroll, scene.scale);
        let size = (area.w as u32, area.h as u32);
        if self.soft.as_ref().is_none_or(|s| s.size != size) {
            if let Some(old) = self.soft.take() {
                self.backend.delete_texture(old.tex);
            }
            self.soft = Some(SoftTex { tex: self.backend.create_texture(size.0, size.1)?, size });
        }
        let tex = self.soft.as_ref().expect("created").tex;
        let stride = scene.window.0 as usize;
        let from = area.y as usize * stride + area.x as usize;
        let canvas = std::mem::replace(&mut self.soft_canvas, Canvas::new(1, 1));
        self.up(tex, 0, 0, 0, size.0, size.1, &canvas.data[from..], stride);
        self.soft_canvas = canvas;
        self.backend.draw(&Quad::new(tex, rect_corners(area.x as f32, area.y as f32, area.w as f32, area.h as f32), 1.0, true, false));
        Ok(timing)
    }

    /// The strategy that can run on this backend.
    fn strategy(&self) -> TextureStrategy {
        match self.cfg.textures {
            TextureStrategy::Array if self.backend.max_array_layers() == 0 => TextureStrategy::Tiles,
            s => s,
        }
    }

    /// Upload the canvas unless this canvas is the one already there.
    fn update_tiles(&mut self, canvas: &Arc<Pixels>) -> Result<(), String> {
        if self.tileset.as_ref().is_some_and(|t| Arc::ptr_eq(&t.canvas, canvas)) {
            return Ok(());
        }
        let size = (canvas.width, canvas.height);
        let max = self.backend.max_texture_size();
        let strategy = self.strategy();
        let edge = match strategy {
            TextureStrategy::Tiles => TILE.min(max),
            TextureStrategy::Big => max.min(MAX_BIG_EDGE),
            TextureStrategy::Array => array_edge(size.0, size.1, TILE.min(max), self.backend.max_array_layers(), max),
        };
        let specs = plan_tiles(size.0, size.1, edge);
        let mut old = self.tileset.take();
        let reuse = old.as_ref().is_some_and(|o| o.size == size && o.edge == edge && o.strategy == strategy);
        // Fresh textures (or the array) when there is nothing to reuse.
        let mut places: Vec<Place> = Vec::with_capacity(specs.len());
        if reuse {
            places.extend(old.as_ref().expect("reuse").slices.iter().map(|s| s.1));
        } else if strategy == TextureStrategy::Array {
            let (tw, th) = specs.iter().fold((1, 1), |m, s| (m.0.max(s.w), m.1.max(s.h)));
            match self.backend.create_array(tw, th, specs.len() as u32) {
                Ok(tex) => places.extend(specs.iter().enumerate().map(|(i, s)| Place { tex, layer: i as u32, src: Some(IRect::new(0, 0, s.w as i32, s.h as i32)), atlas: None })),
                Err(e) => {
                    // Arrays do not work here: go on with tiles.
                    super::log(&format!("texture array unavailable ({e}), using tiles"));
                    self.cfg.textures = TextureStrategy::Tiles;
                    self.tileset = old;
                    return self.update_tiles(canvas);
                }
            }
        } else {
            for s in &specs {
                places.push(Place::own(self.backend.create_texture(s.w, s.h)?));
            }
        }
        let prev = old.as_ref().filter(|_| reuse).map(|o| o.canvas.clone());
        for (spec, place) in specs.iter().zip(&places) {
            let from = spec.y as usize * size.0 as usize + spec.x as usize;
            let stride = size.0 as usize;
            let mut uploaded = false;
            match &prev {
                None => {
                    self.up(place.tex, place.layer, 0, 0, spec.w, spec.h, &canvas.data[from..], stride);
                    uploaded = true;
                }
                Some(prev) if strategy == TextureStrategy::Tiles => {
                    if tile_equal(prev, canvas, spec) {
                        self.stats.tiles_skipped += 1;
                    } else {
                        self.up(place.tex, place.layer, 0, 0, spec.w, spec.h, &canvas.data[from..], stride);
                        uploaded = true;
                    }
                }
                Some(prev) => {
                    let runs = dirty_runs_in(&prev.data, &canvas.data, stride, spec.x as usize, spec.w as usize, spec.y as usize, spec.h as usize, DIRTY_MERGE);
                    if runs.is_empty() {
                        self.stats.tiles_skipped += 1;
                    }
                    for (first, n) in runs {
                        let at = from + first * stride;
                        self.up(place.tex, place.layer, 0, first as u32, spec.w, n as u32, &canvas.data[at..], stride);
                        uploaded = true;
                    }
                }
            }
            if uploaded {
                self.stats.tile_uploads += 1;
            }
        }
        if !reuse {
            if let Some(o) = old.take() {
                self.delete_slices(o.slices.iter().map(|s| s.1));
            }
        }
        self.tileset = Some(TileSet { canvas: canvas.clone(), size, strategy, edge, slices: specs.into_iter().zip(places).collect() });
        Ok(())
    }

    /// Room for a `w` x `h` band in an atlas page (a new page when the
    /// existing ones are full).
    fn atlas_alloc(&mut self, w: u32, h: u32) -> Result<Option<(usize, IRect, TextureId)>, String> {
        for (i, page) in self.atlases.iter_mut().enumerate() {
            if let Some(pg) = page {
                if let Some((x, y)) = pg.packer.alloc(w, h) {
                    return Ok(Some((i, IRect::new(x as i32, y as i32, w as i32, h as i32), pg.tex)));
                }
            }
        }
        let edge = ATLAS_EDGE.min(self.backend.max_texture_size());
        if !atlas_candidate(w, h, edge) {
            return Ok(None);
        }
        let tex = self.backend.create_texture(edge, edge)?;
        let mut packer = AtlasPacker::new(edge, edge);
        let (x, y) = packer.alloc(w, h).expect("an empty page fits a candidate");
        let page = AtlasPage { tex, packer };
        let i = match self.atlases.iter().position(Option::is_none) {
            Some(i) => {
                self.atlases[i] = Some(page);
                i
            }
            None => {
                self.atlases.push(Some(page));
                self.atlases.len() - 1
            }
        };
        Ok(Some((i, IRect::new(x as i32, y as i32, w as i32, h as i32), tex)))
    }

    /// Make sure the layer's bands are textures; mark the entry used.
    fn update_layer(&mut self, layer: &Arc<PageLayer>) -> Result<(), String> {
        let key = Arc::as_ptr(layer) as usize;
        if let Some(entry) = self.layers.get_mut(&key) {
            if entry.layer.upgrade().is_some_and(|l| Arc::ptr_eq(&l, layer)) {
                entry.used = true;
                return Ok(());
            }
            // A dead layer's address was reused.
            self.drop_layer(key);
        }
        let max = self.backend.max_texture_size();
        let mut bands = Vec::new();
        for (rect, width, pixels) in layer.band_pixels() {
            let height = pixels.len().checked_div(width).unwrap_or(0);
            let mut tiles = Vec::new();
            let atlas_edge = ATLAS_EDGE.min(max);
            if self.cfg.atlas && atlas_candidate(width as u32, height as u32, atlas_edge) {
                if let Some((page, src, tex)) = self.atlas_alloc(width as u32, height as u32)? {
                    self.up(tex, 0, src.x as u32, src.y as u32, width as u32, height as u32, pixels, width);
                    self.stats.layer_uploads += 1;
                    self.stats.atlas_bands += 1;
                    let spec = TileSpec { x: 0, y: 0, w: width as u32, h: height as u32 };
                    tiles.push((spec, Place { tex, layer: 0, src: Some(src), atlas: Some(page) }));
                    bands.push(BandTex { rect, tiles });
                    continue;
                }
            }
            for spec in plan_tiles(width as u32, height as u32, max) {
                let tex = self.backend.create_texture(spec.w, spec.h)?;
                let from = spec.y as usize * width + spec.x as usize;
                self.up(tex, 0, 0, 0, spec.w, spec.h, &pixels[from..], width);
                self.stats.layer_uploads += 1;
                tiles.push((spec, Place::own(tex)));
            }
            bands.push(BandTex { rect, tiles });
        }
        self.layers.insert(key, LayerTex { layer: Arc::downgrade(layer), bands, used: true });
        Ok(())
    }
}
