//! The compositor: turns a [`Frame`] (page canvas, layers, layer
//! properties), the CPU-painted window chrome and the current scroll into
//! draw calls on a [`Backend`].
//!
//! Textures are cached by identity: the canvas tiles by the canvas `Arc`,
//! the layer bands by the layer `Arc` (the content thread shares unchanged
//! layers between frames), the chrome by its rows.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use rabbithole_engine::gfx::{Canvas, Color, Rect};
use rabbithole_engine::layout::paint::PageLayer;
use rabbithole_engine::script::FrameTiming;

use super::backend::{Backend, Quad, TextureId};
use super::video::{self, VideoTextures};
use super::plan::{bounds_of, dirty_runs, is_pixel_exact, layer_corners, plan_tiles, IRect, TileSpec, TILE};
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
    /// Outside the canvas (Android insets).
    pub clear: Color,
}

/// Upload counters (reset by the caller), for the harness and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stats {
    pub frames: u64,
    pub tile_uploads: u64,
    pub layer_uploads: u64,
    pub chrome_rows: u64,
    pub soft_frames: u64,
    /// Tiles of a new canvas identical to the previous one (not re-uploaded).
    pub tiles_skipped: u64,
    pub bytes: u64,
    /// Video pictures composited and uploaded (also counted in `bytes`).
    pub video_uploads: u64,
    pub video_bytes: u64,
    /// Frames whose planes read what is under them (backdrop or group
    /// filter): the page area was composited on the CPU.
    pub video_soft_fallbacks: u64,
}

struct TileSet {
    /// Kept (not weak) to compare the next canvas against it tile by tile.
    canvas: Arc<Pixels>,
    size: (u32, u32),
    tiles: Vec<(TileSpec, TextureId)>,
}

struct BandTex {
    rect: Rect,
    tiles: Vec<(TileSpec, TextureId)>,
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

pub struct Compositor<B: Backend> {
    pub backend: B,
    pub stats: Stats,
    tileset: Option<TileSet>,
    layers: HashMap<usize, LayerTex>,
    chrome: Option<ChromeTex>,
    soft: Option<SoftTex>,
    soft_canvas: Canvas,
    video: VideoTextures,
}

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
    pub fn new(backend: B) -> Self {
        Compositor { backend, stats: Stats::default(), tileset: None, layers: HashMap::new(), chrome: None, soft: None, soft_canvas: Canvas::new(1, 1), video: VideoTextures::default() }
    }

    /// Number of cached layer entries (tests).
    #[cfg(test)]
    pub fn cached_layers(&self) -> usize {
        self.layers.len()
    }

    /// Draw and present one frame. Returns the frame's timing like
    /// `Frame::present`, for the stats overlay.
    pub fn render(&mut self, scene: &Scene) -> Result<Option<(FrameTiming, &'static str)>, String> {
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
        let full = Quad { texture: chrome_tex, corners: rect_corners(0.0, 0.0, ww as f32, wh as f32), opacity: 1.0, opaque: true, smooth: false };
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
        self.backend.present()?;
        Ok(timing)
    }

    fn upload_chrome(&mut self, pixels: &[u32], size: (u32, u32)) -> Result<(), String> {
        let w = size.0 as usize;
        if self.chrome.as_ref().is_none_or(|c| c.size != size) {
            if let Some(old) = self.chrome.take() {
                self.backend.delete_texture(old.tex);
            }
            let tex = self.backend.create_texture(size.0, size.1)?;
            self.backend.upload(tex, 0, 0, size.0, size.1, pixels, w);
            self.stats.chrome_rows += size.1 as u64;
            self.stats.bytes += pixels.len() as u64 * 4;
            self.chrome = Some(ChromeTex { tex, size, shadow: pixels.to_vec() });
            return Ok(());
        }
        let c = self.chrome.as_mut().expect("checked");
        for (first, n) in dirty_runs(&c.shadow, pixels, w, 2) {
            let rows = first * w..(first + n) * w;
            self.backend.upload(c.tex, 0, first as u32, size.0, n as u32, &pixels[rows.clone()], w);
            c.shadow[rows.clone()].copy_from_slice(&pixels[rows]);
            self.stats.chrome_rows += n as u64;
            self.stats.bytes += (n * w) as u64 * 4;
        }
        Ok(())
    }

    /// The page area: background, canvas tiles, layers (all clipped to
    /// `area`, which is the scissor).
    fn page(&mut self, scene: &Scene, area: IRect) -> Result<Option<(FrameTiming, &'static str)>, String> {
        let Some(frame) = scene.frame else {
            self.video.release(&mut self.backend);
            self.backend.fill(area, rgba(scene.page_bg));
            return Ok(None);
        };
        let bg = if frame.background.a > 0 { Color { a: 255, ..frame.background } } else { Color::WHITE };
        self.backend.fill(area, rgba(bg));
        if video::needs_soft(frame) {
            self.stats.video_soft_fallbacks += 1;
            self.video.release(&mut self.backend);
            return self.soft_page(scene, frame, area);
        }
        let place = frame.placement(scene.area, scene.scroll, scene.scale);
        self.update_tiles(&frame.canvas)?;
        let area_rect = Rect::new(area.x as f32, area.y as f32, area.w as f32, area.h as f32);
        if let Some(set) = &self.tileset {
            for (spec, tex) in &set.tiles {
                let (x, y) = ((place.x as i32 + spec.x as i32) as f32, (place.y as i32 + spec.y as i32) as f32);
                if Rect::new(x, y, spec.w as f32, spec.h as f32).intersect(&area_rect).is_empty() {
                    continue;
                }
                self.backend.draw(&Quad { texture: *tex, corners: rect_corners(x, y, spec.w as f32, spec.h as f32), opacity: 1.0, opaque: true, smooth: false });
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
                for (spec, id) in &band.tiles {
                    let local = Rect::new(band.rect.x + spec.x as f32, band.rect.y + spec.y as f32, spec.w as f32, spec.h as f32);
                    let corners = layer_corners(at, local, props.transform);
                    if bounds_of(&corners).intersect(&area_rect).is_empty() {
                        continue;
                    }
                    self.backend.draw(&Quad { texture: *id, corners, opacity: props.opacity, opaque: false, smooth });
                }
            }
        }
        // Layers no longer part of the frame lose their textures.
        let dead: Vec<usize> = self.layers.iter().filter(|(_, l)| !l.used).map(|(k, _)| *k).collect();
        for key in dead {
            if let Some(l) = self.layers.remove(&key) {
                for band in l.bands {
                    for (_, t) in band.tiles {
                        self.backend.delete_texture(t);
                    }
                }
            }
        }
        // Videos go over the layers (as in `Frame::present`).
        let window = IRect::new(0, 0, scene.window.0 as i32, scene.window.1 as i32);
        let picture = self.video.draw(&mut self.backend, &mut self.stats, scene, frame, window)?;
        if !frame.video.is_empty() {
            let s = self.stats;
            super::trace("video", || format!("videos={} uploads={} bytes={} soft_fallbacks={}", frame.video.len(), s.video_uploads, s.video_bytes, s.video_soft_fallbacks));
        }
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
        let timing = frame.present(&mut self.soft_canvas, scene.area, scene.scroll, scene.scale);
        let size = (area.w as u32, area.h as u32);
        if self.soft.as_ref().is_none_or(|s| s.size != size) {
            if let Some(old) = self.soft.take() {
                self.backend.delete_texture(old.tex);
            }
            self.soft = Some(SoftTex { tex: self.backend.create_texture(size.0, size.1)?, size });
        }
        let soft = self.soft.as_ref().expect("created");
        let stride = scene.window.0 as usize;
        let from = area.y as usize * stride + area.x as usize;
        self.backend.upload(soft.tex, 0, 0, size.0, size.1, &self.soft_canvas.data[from..], stride);
        self.stats.bytes += size.0 as u64 * size.1 as u64 * 4;
        self.backend.draw(&Quad { texture: soft.tex, corners: rect_corners(area.x as f32, area.y as f32, area.w as f32, area.h as f32), opacity: 1.0, opaque: true, smooth: false });
        Ok(timing)
    }

    /// Upload the canvas tiles unless this canvas is the one already there.
    fn update_tiles(&mut self, canvas: &Arc<Pixels>) -> Result<(), String> {
        if self.tileset.as_ref().is_some_and(|t| Arc::ptr_eq(&t.canvas, canvas)) {
            return Ok(());
        }
        let size = (canvas.width, canvas.height);
        let tile = TILE.min(self.backend.max_texture_size());
        let specs = plan_tiles(size.0, size.1, tile);
        let mut old = self.tileset.take();
        let reuse = old.as_ref().is_some_and(|o| o.size == size);
        let mut tiles = Vec::with_capacity(specs.len());
        for (i, spec) in specs.into_iter().enumerate() {
            let tex = match old.as_ref().filter(|_| reuse) {
                Some(o) => o.tiles[i].1,
                None => self.backend.create_texture(spec.w, spec.h)?,
            };
            if let Some(o) = old.as_ref().filter(|_| reuse) {
                if tile_equal(&o.canvas, canvas, &spec) {
                    self.stats.tiles_skipped += 1;
                    tiles.push((spec, tex));
                    continue;
                }
            }
            let from = spec.y as usize * size.0 as usize + spec.x as usize;
            self.backend.upload(tex, 0, 0, spec.w, spec.h, &canvas.data[from..], size.0 as usize);
            self.stats.tile_uploads += 1;
            self.stats.bytes += spec.w as u64 * spec.h as u64 * 4;
            tiles.push((spec, tex));
        }
        if !reuse {
            if let Some(o) = old.take() {
                for (_, t) in o.tiles {
                    self.backend.delete_texture(t);
                }
            }
        }
        self.tileset = Some(TileSet { canvas: canvas.clone(), size, tiles });
        Ok(())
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
            if let Some(old) = self.layers.remove(&key) {
                for band in old.bands {
                    for (_, t) in band.tiles {
                        self.backend.delete_texture(t);
                    }
                }
            }
        }
        let max = self.backend.max_texture_size();
        let mut bands = Vec::new();
        for (rect, width, pixels) in layer.band_pixels() {
            let height = pixels.len().checked_div(width).unwrap_or(0);
            let mut tiles = Vec::new();
            for spec in plan_tiles(width as u32, height as u32, max) {
                let tex = self.backend.create_texture(spec.w, spec.h)?;
                let from = spec.y as usize * width + spec.x as usize;
                self.backend.upload(tex, 0, 0, spec.w, spec.h, &pixels[from..], width);
                self.stats.layer_uploads += 1;
                self.stats.bytes += spec.w as u64 * spec.h as u64 * 4;
                tiles.push((spec, tex));
            }
            bands.push(BandTex { rect, tiles });
        }
        self.layers.insert(key, LayerTex { layer: Arc::downgrade(layer), bands, used: true });
        Ok(())
    }
}
