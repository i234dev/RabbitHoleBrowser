//! Pixel canvas and rasterization primitives.
//!
//! Everything here is plain CPU code over a `Vec<u32>` framebuffer: alpha
//! blended rectangles with anti-aliased fractional edges, rounded corners,
//! borders, lines, glyph masks and scaled images.

use crate::font::{FontContext, FontId, GlyphBitmap};
use crate::image::Image;
use crate::paint::Shader;
use crate::path::{is_axis_aligned, is_identity, rect_path, transform_rect_aligned};
use crate::raster::Mask;
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Color = Color { r: 0, g: 0, b: 0, a: 0 };
    pub const BLACK: Color = Color { r: 0, g: 0, b: 0, a: 255 };
    pub const WHITE: Color = Color { r: 255, g: 255, b: 255, a: 255 };

    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color { r, g, b, a }
    }
    pub fn is_transparent(&self) -> bool {
        self.a == 0
    }
    pub fn with_alpha(self, a: u8) -> Color {
        Color { a, ..self }
    }
    /// Multiply alpha by `f` (0..=1).
    pub fn scale_alpha(self, f: f32) -> Color {
        Color {
            a: (self.a as f32 * f.clamp(0.0, 1.0)).round() as u8,
            ..self
        }
    }
    /// 0x00RRGGBB as used by the window surface.
    pub fn to_u32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }
    /// From 0x00RRGGBB (opaque).
    pub fn from_u32(v: u32) -> Color {
        Color::rgb(((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && py >= self.y && px < self.right() && py < self.bottom()
    }
    pub fn intersect(&self, o: &Rect) -> Rect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        Rect { x, y, w: (r - x).max(0.0), h: (b - y).max(0.0) }
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0.0 || self.h <= 0.0
    }
    pub fn translate(&self, dx: f32, dy: f32) -> Rect {
        Rect { x: self.x + dx, y: self.y + dy, ..*self }
    }
    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect { x, y, w: self.right().max(o.right()) - x, h: self.bottom().max(o.bottom()) - y }
    }
    /// Shrink by per-side amounts (top, right, bottom, left).
    pub fn inset(&self, t: f32, r: f32, b: f32, l: f32) -> Rect {
        Rect { x: self.x + l, y: self.y + t, w: (self.w - l - r).max(0.0), h: (self.h - t - b).max(0.0) }
    }
}


/// Blend `src` (with 8-bit `alpha`) over an opaque 0x00RRGGBB pixel.
#[inline(always)]
pub(crate) fn blend(dst: u32, src: Color, alpha: u32) -> u32 {
    if alpha >= 255 {
        return src.to_u32();
    }
    if alpha == 0 {
        return dst;
    }
    let inv = 255 - alpha;
    let dr = (dst >> 16) & 0xff;
    let dg = (dst >> 8) & 0xff;
    let db = dst & 0xff;
    let r = (src.r as u32 * alpha + dr * inv + 127) / 255;
    let g = (src.g as u32 * alpha + dg * inv + 127) / 255;
    let b = (src.b as u32 * alpha + db * inv + 127) / 255;
    (r << 16) | (g << 8) | b
}

/// Source-over for image pixels (`src` channels in 0..=255): truncating
/// like other engines' image compositing, so semi-transparent image pixels
/// match reference renderings exactly.
#[inline]
pub(crate) fn blend_image(dst: u32, src: [f32; 3], alpha: u32) -> u32 {
    let s = src.map(|c| c.round().clamp(0.0, 255.0) as u32);
    if alpha >= 255 {
        return (s[0] << 16) | (s[1] << 8) | s[2];
    }
    if alpha == 0 {
        return dst;
    }
    let inv = 255 - alpha;
    let d = [(dst >> 16) & 0xff, (dst >> 8) & 0xff, dst & 0xff];
    let c = |i: usize| (s[i] * alpha + d[i] * inv) / 255;
    (c(0) << 16) | (c(1) << 8) | c(2)
}

/// Coverage of the pixel span [p, p+1) by the interval [a, b), in 0..=1.
#[inline(always)]
/// Coverage of the pixel [p, p + 1) by the interval starting at `a` of length
/// `len`, the far end summed in double precision (a whole-pixel shift of the
/// canvas then changes nothing).
pub(crate) fn span_coverage_len(p: f32, a: f32, len: f32) -> f32 {
    let (a, p) = (a as f64, p as f64);
    ((a + len as f64).min(p + 1.0) - a.max(p)).clamp(0.0, 1.0) as f32
}

pub(crate) fn span_coverage(p: f32, a: f32, b: f32) -> f32 {
    (b.min(p + 1.0) - a.max(p)).clamp(0.0, 1.0)
}

/// One clip stack entry: a device-space rectangle and, for non-rectangular
/// clips, a coverage mask covering (at least) that rectangle.
#[derive(Clone)]
pub(crate) struct ClipEntry {
    pub rect: Rect,
    pub mask: Option<Rc<Mask>>,
    /// The clip has another shape than a rectangle, also when all its pixels
    /// here are inside and it needs no mask.
    pub shaped: bool,
}

/// An offscreen layer: the saved pixels of a region, restored and blended
/// with the layer's drawing on `end_layer`.
pub(crate) struct Layer {
    pub x0: i32,
    pub y0: i32,
    pub w: usize,
    pub h: usize,
    pub saved: Vec<u32>,
}

/// An RGB framebuffer. Pixels are `0x00RRGGBB` so the buffer can be handed
/// straight to the window surface.
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u32>,
    pub(crate) clips: Vec<ClipEntry>,
    pub(crate) transforms: Vec<Matrix>,
    /// The same stack as `transforms`, but on the surface this canvas is a
    /// part of (without the shift by `origin`): paths are flattened with it
    /// and shifted afterwards, so a tile's points are the whole surface's
    /// points moved by whole pixels, bit for bit.
    pub(crate) surface: Vec<Matrix>,
    pub(crate) layers: Vec<Layer>,
    /// Smooth (bilinear/box) image scaling; false = nearest neighbour
    /// (`image-rendering: pixelated`, canvas `imageSmoothingEnabled`).
    pub image_smoothing: bool,
    /// Draw smooth image scaling with fixed-point bilinear sampling (an animated scale):
    /// quicker, not the same pixels as the box filter. Off by default.
    pub fast_image_scaling: bool,
    /// Where this canvas' pixel (0, 0) lies on the surface it is a part of,
    /// in whole device pixels: (0, 0) for a whole surface, the tile's
    /// position for a tile. Grids that must not depend on how the surface is
    /// cut (the reduced copy of a wide blur) align to it.
    pub origin: (i32, i32),
}

/// Integer pixel bounds [x0, x1) × [y0, y1).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Bounds {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Bounds {
    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }
    pub fn tuple(&self) -> (i32, i32, i32, i32) {
        (self.x0, self.y0, self.x1, self.y1)
    }
}

/// The straight RGBA pixel seen as `white` over white and `black` over black.
fn unmatte(white: u32, black: u32) -> [u8; 4] {
    let of = |p: u32, shift: u32| (p >> shift & 255) as i32;
    if white == black {
        return [of(black, 16) as u8, of(black, 8) as u8, of(black, 0) as u8, 255];
    }
    // What of the white comes through, the same in every channel but for
    // rounding (and blend modes, which have no single answer).
    let through = [16, 8, 0].map(|s| of(white, s) - of(black, s)).iter().sum::<i32>();
    let a = 255 - ((through + 1) / 3).clamp(0, 255);
    if a == 0 {
        return [0; 4];
    }
    let c = |s: u32| ((of(black, s) * 255 + a / 2) / a).min(255) as u8;
    [c(16), c(8), c(0), a as u8]
}

/// Gamma lookup applied to glyph coverage for dark text (mild boost that
/// brings thin stems closer to what GPU/Skia text looks like).
fn text_gamma_lut() -> &'static [u8; 256] {
    static LUT: std::sync::OnceLock<[u8; 256]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0u8; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let c = i as f32 / 255.0;
            *v = (c.powf(1.0 / 1.43) * 255.0 + 0.5) as u8;
        }
        t
    })
}

impl Canvas {
    /// A size with more pixels than a `u32` counts gives an empty canvas: the
    /// drawing code trusts that `data` has `width * height` pixels.
    pub fn new(width: u32, height: u32) -> Canvas {
        let (width, height, pixels) = Canvas::countable(width, height);
        Canvas {
            width,
            height,
            data: vec![0xffffff; pixels],
            clips: Vec::new(),
            transforms: Vec::new(),
            surface: Vec::new(),
            layers: Vec::new(),
            image_smoothing: true,
            fast_image_scaling: false,
            origin: (0, 0),
        }
    }

    fn countable(width: u32, height: u32) -> (u32, u32, usize) {
        width.checked_mul(height).map_or((0, 0, 0), |pixels| (width, height, pixels as usize))
    }

    /// A canvas holding `data` (`width * height` pixels): no fill pass.
    pub fn from_pixels(width: u32, height: u32, data: Vec<u32>) -> Canvas {
        assert_eq!(Some(data.len()), width.checked_mul(height).map(|n| n as usize), "pixel count");
        Canvas { width, height, data, clips: Vec::new(), transforms: Vec::new(), surface: Vec::new(), layers: Vec::new(), image_smoothing: true, fast_image_scaling: false, origin: (0, 0) }
    }

    /// Empty for a size as in [`Canvas::new`].
    pub fn resize(&mut self, width: u32, height: u32) {
        let pixels;
        (self.width, self.height, pixels) = Canvas::countable(width, height);
        self.data.clear();
        self.data.resize(pixels, 0xffffff);
        self.clips.clear();
        self.transforms.clear();
        self.surface.clear();
        self.layers.clear();
    }

    pub fn clear(&mut self, color: Color) {
        let v = color.to_u32();
        self.data.fill(v);
    }

    pub(crate) fn full_rect(&self) -> Rect {
        Rect::new(0.0, 0.0, self.width as f32, self.height as f32)
    }

    /// Current clip rectangle in device space (whole canvas if none pushed).
    pub fn clip(&self) -> Rect {
        match self.clips.last() {
            Some(c) => c.rect,
            None => self.full_rect(),
        }
    }

    pub(crate) fn current_mask(&self) -> Option<Rc<Mask>> {
        self.clips.last().and_then(|c| c.mask.clone())
    }

    /// Is some clip shaped (see [`ClipEntry::shaped`])? What picks another
    /// filter for a plain rectangle asks this, to pick the same one in every
    /// tile of a shaped clip.
    pub(crate) fn clip_is_shaped(&self) -> bool {
        self.clips.last().is_some_and(|c| c.shaped)
    }

    /// Push a clip rectangle (in current user space) intersected with the
    /// current clip. Under a rotating/skewing transform the rectangle
    /// becomes a path clip.
    pub fn push_clip(&mut self, rect: Rect) {
        let m = self.transform();
        if is_identity(&m) || is_axis_aligned(&m) {
            let dr = if is_identity(&m) { rect } else { transform_rect_aligned(&m, rect) };
            let c = self.clip().intersect(&dr);
            let mask = self.current_mask();
            let shaped = self.clip_is_shaped();
            self.clips.push(ClipEntry { rect: c, mask, shaped });
        } else {
            self.push_clip_path(&rect_path(rect), FillRule::NonZero);
        }
    }

    pub fn pop_clip(&mut self) {
        self.clips.pop();
    }

    /// Push a clip described by a device-space coverage mask (intersected
    /// with the current clip rect and mask).
    pub(crate) fn push_mask_clip(&mut self, mask: Mask) {
        let rect = self.clip().intersect(&mask.rect());
        let combined = match self.current_mask() {
            None => mask,
            Some(prev) => {
                let mut m = mask;
                for y in 0..m.height as i32 {
                    for x in 0..m.width as i32 {
                        let i = y as usize * m.width as usize + x as usize;
                        let p = prev.get(m.x0 + x, m.y0 + y) as u32;
                        m.data[i] = ((m.data[i] as u32 * p + 127) / 255) as u8;
                    }
                }
                m
            }
        };
        self.clips.push(ClipEntry { rect, mask: Some(Rc::new(combined)), shaped: true });
    }

    /// Integer pixel bounds of the device-space `rect` intersected with the
    /// clip and canvas.
    pub(crate) fn bounds(&self, rect: &Rect) -> Bounds {
        let c = self.clip().intersect(&self.full_rect());
        let r = rect.intersect(&c);
        if r.is_empty() {
            return Bounds { x0: 0, y0: 0, x1: 0, y1: 0 };
        }
        Bounds {
            x0: r.x.floor() as i32,
            y0: r.y.floor() as i32,
            x1: r.right().ceil() as i32,
            y1: r.bottom().ceil() as i32,
        }
    }

    /// Clip ∩ canvas as integer bounds.
    pub(crate) fn clip_bounds(&self) -> Bounds {
        let full = self.full_rect();
        self.bounds(&full)
    }

    /// Fill an axis-aligned rect with alpha blending and anti-aliased
    /// fractional edges.
    pub fn fill_rect(&mut self, rect: Rect, color: Color) {
        if color.a == 0 || rect.is_empty() {
            return;
        }
        let m = self.transform();
        let rect = if is_identity(&m) {
            rect
        } else if is_axis_aligned(&m) {
            transform_rect_aligned(&m, rect)
        } else if m[1].abs() < 1e-6 && m[2].abs() < 1e-6 && m[0] != 0.0 && m[3] != 0.0 {
            // Mirrored (`scaleX(-1)`, `rotateY(180deg)`): still a rect.
            let r = transform_rect_aligned(&m, rect);
            let (x0, x1) = (r.x.min(r.x + r.w), r.x.max(r.x + r.w));
            let (y0, y1) = (r.y.min(r.y + r.h), r.y.max(r.y + r.h));
            Rect::new(x0, y0, x1 - x0, y1 - y0)
        } else {
            let path = rect_path(rect);
            return self.fill_path(&path, FillRule::NonZero, &Paint::Solid(color));
        };
        self.fill_device_rect(rect, color);
    }

    /// Fill a device-space rect (no transform), honoring clip and mask.
    pub(crate) fn fill_device_rect(&mut self, rect: Rect, color: Color) {
        let clip = self.clip().intersect(&self.full_rect());
        let r = rect.intersect(&clip);
        if r.is_empty() {
            return;
        }
        let b = self.bounds(&rect);
        if b.is_empty() {
            return;
        }
        let mask = self.current_mask();
        let integer_aligned = r.x.fract() == 0.0 && r.y.fract() == 0.0 && r.right().fract() == 0.0 && r.bottom().fract() == 0.0;
        if integer_aligned && color.a == 255 && mask.is_none() {
            let v = color.to_u32();
            let w = self.width as usize;
            for y in b.y0..b.y1 {
                let row = y as usize * w;
                self.data[row + b.x0 as usize..row + b.x1 as usize].fill(v);
            }
            return;
        }
        let a = color.a as f32;
        let w = self.width as usize;
        // The columns covered whole: between the partly covered ones at the
        // edges, one alpha serves the row.
        let whole = |x: &i32| span_coverage_len(*x as f32, r.x, r.w) >= 1.0;
        let x0 = (b.x0..b.x1).find(whole).unwrap_or(b.x1);
        let x1 = (x0..b.x1).rev().find(whole).map_or(x0, |x| x + 1);
        for y in b.y0..b.y1 {
            let cy = span_coverage_len(y as f32, r.y, r.h);
            if cy <= 0.0 {
                continue;
            }
            let row = y as usize * w;
            let inner = if mask.is_none() { x0..x1 } else { b.x0..b.x0 };
            let alpha = (a * cy + 0.5) as u32;
            if alpha > 0 {
                for px in &mut self.data[row + inner.start as usize..row + inner.end as usize] {
                    *px = blend(*px, color, alpha);
                }
            }
            for x in (b.x0..inner.start).chain(inner.end..b.x1) {
                let cx = span_coverage_len(x as f32, r.x, r.w);
                let mut alpha = (a * cx * cy + 0.5) as u32;
                if let Some(mk) = &mask {
                    alpha = (alpha * mk.get(x, y) as u32 + 127) / 255;
                }
                if alpha > 0 {
                    let idx = row + x as usize;
                    self.data[idx] = blend(self.data[idx], color, alpha);
                }
            }
        }
    }

    /// Composite a coverage mask with a shader, honoring clip and clip mask.
    pub(crate) fn fill_mask(&mut self, cov: &Mask, shader: &Shader) {
        self.fill_coverage(cov, None, shader);
    }

    /// [`Canvas::fill_mask`]; with `rows`, the one row of `cov` is the
    /// coverage of each of those rows.
    pub(crate) fn fill_coverage(&mut self, cov: &Mask, rows: Option<(i32, i32)>, shader: &Shader) {
        if cov.is_empty() {
            return;
        }
        debug_assert!(rows.is_none() || cov.height == 1);
        let area = match rows {
            Some((y0, y1)) => Rect::new(cov.x0 as f32, y0 as f32, cov.width as f32, (y1 - y0) as f32),
            None => cov.rect(),
        };
        let b = self.bounds(&area);
        if b.is_empty() {
            return;
        }
        let clipmask = self.current_mask();
        let w = self.width as usize;
        let solid = shader.is_solid();
        let cw = cov.width as usize;
        // The pixels covered whole of a row that repeats, found once.
        let whole = if rows.is_some() && solid.is_some() && clipmask.is_none() {
            let row = &cov.data[(b.x0 - cov.x0) as usize..(b.x1 - cov.x0) as usize];
            let from = row.iter().position(|&c| c == 255).unwrap_or(row.len());
            from..from + row[from..].iter().take_while(|&&c| c == 255).count()
        } else {
            0..0
        };
        for y in b.y0..b.y1 {
            let row = y as usize * w;
            let mrow = if rows.is_some() { 0 } else { (y - cov.y0) as usize * cw };
            let covrow = &cov.data[mrow + (b.x0 - cov.x0) as usize..mrow + (b.x1 - cov.x0) as usize];
            let dst = &mut self.data[row + b.x0 as usize..row + b.x1 as usize];
            match (solid, &clipmask) {
                (Some(color), None) => {
                    let ca = color.a as u32;
                    let v = color.to_u32();
                    if ca == 255 {
                        dst[whole.clone()].fill(v);
                    } else {
                        for d in &mut dst[whole.clone()] {
                            *d = blend(*d, color, ca);
                        }
                    }
                    for part in [0..whole.start, whole.end..dst.len()] {
                        for (d, &c) in dst[part.clone()].iter_mut().zip(&covrow[part]) {
                            if c == 0 {
                                continue;
                            }
                            if c == 255 && ca == 255 {
                                *d = v;
                            } else {
                                *d = blend(*d, color, (c as u32 * ca + 127) / 255);
                            }
                        }
                    }
                }
                (None, None) => shader.composite_row(b.x0, y, dst, covrow, None),
                (None, Some(mk)) if b.x0 >= mk.x0 && y >= mk.y0 && b.x1 <= mk.x0 + mk.width as i32 && y < mk.y0 + mk.height as i32 => {
                    let offset = (y - mk.y0) as usize * mk.width as usize + (b.x0 - mk.x0) as usize;
                    shader.composite_row(b.x0, y, dst, covrow, Some(&mk.data[offset..offset + covrow.len()]));
                }
                (_, Some(mk)) => {
                    for (i, (d, &c)) in dst.iter_mut().zip(covrow).enumerate() {
                        if c == 0 {
                            continue;
                        }
                        let x = b.x0 + i as i32;
                        let color = match solid {
                            Some(col) => col,
                            None => shader.color_at(x, y),
                        };
                        if color.a == 0 {
                            continue;
                        }
                        let alpha = (c as u32 * color.a as u32 + 127) / 255;
                        let alpha = (alpha * mk.get(x, y) as u32 + 127) / 255;
                        if alpha > 0 {
                            *d = blend(*d, color, alpha);
                        }
                    }
                }
            }
        }
    }

    /// Fill a rect with rounded corners (radius clamped to half the size).
    pub fn fill_rounded_rect(&mut self, rect: Rect, radius: f32, color: Color) {
        if radius <= 0.5 {
            return self.fill_rect(rect, color);
        }
        let r = (radius, radius);
        self.fill_rounded_rect_radii(rect, [r; 4], &Paint::Solid(color));
    }

    /// Stroke a rect border given per-side widths (top, right, bottom, left)
    /// and colors, optionally with rounded corners. `styles` per side:
    /// 0 = solid, 1 = dashed, 2 = dotted, 3 = double (4-7: 3D styles).
    pub fn stroke_rect(&mut self, rect: Rect, widths: [f32; 4], colors: [Color; 4], styles: [u8; 4], radius: f32) {
        let r = (radius.max(0.0), radius.max(0.0));
        self.stroke_rect_radii(rect, widths, colors, styles, [r; 4]);
    }

    /// Anti-aliased line of given width.
    pub fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: Color) {
        if color.a == 0 || width <= 0.0 {
            return;
        }
        let half = width / 2.0;
        let aligned = is_identity(&self.transform()) || is_axis_aligned(&self.transform());
        // Axis-aligned lines are snapped to the pixel grid so 1px rules
        // (underlines, <hr>) stay crisp instead of smearing over two rows.
        if aligned && (y0 - y1).abs() < 0.01 {
            let (a, b) = if x0 <= x1 { (x0, x1) } else { (x1, x0) };
            let top = (y0 - half).round();
            return self.fill_rect(Rect::new(a, top, b - a, width.round().max(1.0)), color);
        }
        if aligned && (x0 - x1).abs() < 0.01 {
            let (a, b) = if y0 <= y1 { (y0, y1) } else { (y1, y0) };
            let left = (x0 - half).round();
            return self.fill_rect(Rect::new(left, a, width.round().max(1.0), b - a), color);
        }
        let path = [PathSeg::MoveTo(Point::new(x0, y0)), PathSeg::LineTo(Point::new(x1, y1))];
        let style = StrokeStyle { width: width.max(0.75), ..Default::default() };
        self.stroke_path(&path, &style, &Paint::Solid(color));
    }

    /// Blit a glyph coverage mask with its top-left at device (x, y).
    pub fn draw_glyph(&mut self, bitmap: &GlyphBitmap, x: i32, y: i32, color: Color) {
        if color.a == 0 || bitmap.width == 0 || bitmap.height == 0 {
            return;
        }
        let b = self.bounds(&Rect::new(x as f32, y as f32, bitmap.width as f32, bitmap.height as f32));
        if b.is_empty() {
            return;
        }
        let mask = self.current_mask();
        let w = self.width as usize;
        let bw = bitmap.width as usize;
        let a = color.a as u32;
        let luma = (color.r as u32 * 299 + color.g as u32 * 587 + color.b as u32 * 114) / 1000;
        let lut = if luma < 140 { Some(text_gamma_lut()) } else { None };
        for py in b.y0..b.y1 {
            let srow = (py - y) as usize * bw;
            let drow = py as usize * w;
            for px in b.x0..b.x1 {
                let mut cov = bitmap.coverage[srow + (px - x) as usize] as u32;
                if cov == 0 {
                    continue;
                }
                if let Some(l) = lut {
                    cov = l[cov as usize] as u32;
                }
                let mut alpha = (cov * a + 127) / 255;
                if let Some(mk) = &mask {
                    alpha = (alpha * mk.get(px, py) as u32 + 127) / 255;
                }
                let idx = drow + px as usize;
                self.data[idx] = blend(self.data[idx], color, alpha);
            }
        }
    }

    /// Draw `text` with its baseline at `baseline_y`, returns the advance.
    pub fn draw_text(&mut self, fonts: &dyn crate::raster_fonts::TextRaster, font: FontId, size: f32, text: &str, x: f32, baseline_y: f32, color: Color) -> f32 {
        self.draw_text_ext(fonts, font, size, text, x, baseline_y, color, 0.0, false, false)
    }

    /// Draw an RGBA image scaled into `dest` (box filtered when downscaling,
    /// bilinear when upscaling), with alpha blending and `opacity`.
    pub fn draw_image(&mut self, image: &Image, dest: Rect, opacity: f32) {
        let src = Rect::new(0.0, 0.0, image.width as f32, image.height as f32);
        self.draw_image_region(image, src, dest, opacity);
    }

    /// Copy of the pixels as tightly packed RGBA8 (for PNG export).
    pub fn to_rgba8(&self) -> Vec<u8> {
        let mut out = vec![255u8; self.data.len() * 4];
        for (o, &p) in out.chunks_exact_mut(4).zip(&self.data) {
            o[0] = (p >> 16) as u8;
            o[1] = (p >> 8) as u8;
            o[2] = p as u8;
        }
        out
    }

    /// Write the pixels of [x0, x1) × [y0, y1) into `out`, an RGBA buffer
    /// of the canvas' size laid out like [`Canvas::to_rgba8`]'s.
    pub fn write_rgba8_region(&self, out: &mut [u8], x0: u32, y0: u32, x1: u32, y1: u32) {
        let (w, x1, y1) = (self.width as usize, x1.min(self.width) as usize, y1.min(self.height) as usize);
        let x0 = (x0 as usize).min(x1);
        for y in (y0 as usize).min(y1)..y1 {
            let row = y * w;
            for (o, &p) in out[(row + x0) * 4..(row + x1) * 4].chunks_exact_mut(4).zip(&self.data[row + x0..row + x1]) {
                o[0] = (p >> 16) as u8;
                o[1] = (p >> 8) as u8;
                o[2] = p as u8;
                o[3] = 255;
            }
        }
    }

    /// The picture that gives this canvas over white and `black` over black,
    /// written for the pixels of [x0, x1) × [y0, y1) into `out`, a straight
    /// RGBA buffer of the canvas' size.
    pub fn write_unmatted_region(&self, black: &Canvas, out: &mut [u8], (x0, y0, x1, y1): (u32, u32, u32, u32)) {
        assert_eq!((self.width, self.height), (black.width, black.height), "two canvases of one size");
        let (w, x1, y1) = (self.width as usize, x1.min(self.width) as usize, y1.min(self.height) as usize);
        let x0 = (x0 as usize).min(x1);
        for y in (y0 as usize).min(y1)..y1 {
            let row = y * w;
            let pixels = self.data[row + x0..row + x1].iter().zip(&black.data[row + x0..row + x1]);
            for (o, (&white, &black)) in out[(row + x0) * 4..(row + x1) * 4].chunks_exact_mut(4).zip(pixels) {
                o.copy_from_slice(&unmatte(white & 0xff_ffff, black & 0xff_ffff));
            }
        }
    }

    /// Blit another canvas at (x, y) (used to composite the browser chrome).
    pub fn blit(&mut self, src: &Canvas, x: i32, y: i32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + src.width as i32).min(self.width as i32);
        let y1 = (y + src.height as i32).min(self.height as i32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let sw = src.width as usize;
        let dw = self.width as usize;
        for py in y0..y1 {
            let srow = (py - y) as usize * sw + (x0 - x) as usize;
            let drow = py as usize * dw + x0 as usize;
            let n = (x1 - x0) as usize;
            self.data[drow..drow + n].copy_from_slice(&src.data[srow..srow + n]);
        }
    }
}

/// A borrowed RGBA frame. An animated image and a decoder buffer use the
/// same sampling arithmetic without copying their pixels.
#[derive(Clone, Copy)]
pub(crate) struct Samples<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: &'a [u8],
}

impl<'a> From<&'a Image> for Samples<'a> {
    fn from(image: &'a Image) -> Self {
        Self { width: image.width, height: image.height, pixels: image.pixels() }
    }
}

/// Source weights shared by every pixel in a column or row during a modest
/// box reduction. Wider footprints continue through the general sampler.
pub(crate) struct BoxTaps {
    pub(crate) first: usize,
    pub(crate) count: usize,
    pub(crate) weights: [f32; 4],
}

impl BoxTaps {
    pub fn new(lo: f32, hi: f32, limit: u32) -> Option<Self> {
        let first = lo.floor().max(0.0) as u32;
        let end = (hi.ceil() as u32).min(limit);
        let count = end.checked_sub(first)? as usize;
        if count == 0 || count > 4 {
            return None;
        }
        let mut weights = [0.0; 4];
        for (i, weight) in weights[..count].iter_mut().enumerate() {
            *weight = span_coverage((first + i as u32) as f32, lo, hi);
        }
        Some(Self { first: first as usize, count, weights })
    }
}

/// Keep the same row-major premultiplied sums as the general box sampler.
pub(crate) fn sample_prepared_box(image: Samples<'_>, column: &BoxTaps, row: &BoxTaps) -> [f32; 4] {
    let mut rgba = [0.0; 4];
    let mut total = 0.0;
    for (dy, &wy) in row.weights[..row.count].iter().enumerate() {
        let start = ((row.first + dy) * image.width as usize + column.first) * 4;
        let pixels = &image.pixels[start..start + column.count * 4];
        for (pixel, &wx) in pixels.chunks_exact(4).zip(&column.weights[..column.count]) {
            let weight = wx * wy;
            let alpha = pixel[3] as f32 * weight;
            for k in 0..3 {
                rgba[k] += pixel[k] as f32 * alpha;
            }
            rgba[3] += alpha;
            total += weight;
        }
    }
    let a = rgba[3];
    if total <= 0.0 || a <= 0.0 {
        return [0.0; 4];
    }
    [rgba[0] / a, rgba[1] / a, rgba[2] / a, a / total]
}

/// Average of the source pixels covering [u0,u1)×[v0,v1) (premultiplied
/// average so transparent pixels don't bleed colour). Returns straight RGBA
/// as f32 0..255.
pub(crate) fn sample_box(img: Samples<'_>, u0: f32, v0: f32, u1: f32, v1: f32) -> [f32; 4] {
    let x0 = u0.floor().max(0.0) as u32;
    let y0 = v0.floor().max(0.0) as u32;
    let x1 = (u1.ceil() as u32).min(img.width).max(x0 + 1);
    let y1 = (v1.ceil() as u32).min(img.height).max(y0 + 1);
    let mut r = 0.0f32;
    let mut g = 0.0f32;
    let mut b = 0.0f32;
    let mut a = 0.0f32;
    let mut wsum = 0.0f32;
    let px = img.pixels;
    for y in y0..y1 {
        let wy = span_coverage(y as f32, v0, v1);
        if wy <= 0.0 {
            continue;
        }
        let row = (y * img.width * 4) as usize;
        for x in x0..x1 {
            let wx = span_coverage(x as f32, u0, u1);
            if wx <= 0.0 {
                continue;
            }
            let wgt = wx * wy;
            let i = row + (x * 4) as usize;
            let pa = px[i + 3] as f32 * wgt;
            r += px[i] as f32 * pa;
            g += px[i + 1] as f32 * pa;
            b += px[i + 2] as f32 * pa;
            a += pa;
            wsum += wgt;
        }
    }
    if wsum <= 0.0 || a <= 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    [r / a, g / a, b / a, a / wsum]
}

/// Nearest-neighbour sample at source pixel coordinates (straight RGBA).
pub(crate) fn sample_nearest(img: Samples<'_>, u: f32, v: f32) -> [f32; 4] {
    let x = (u.floor().max(0.0) as u32).min(img.width - 1);
    let y = (v.floor().max(0.0) as u32).min(img.height - 1);
    let i = ((y * img.width + x) * 4) as usize;
    let px = img.pixels;
    [px[i] as f32, px[i + 1] as f32, px[i + 2] as f32, px[i + 3] as f32]
}

/// Bilinear sample at source coordinates (u, v) in pixel units (centre at .5
/// already subtracted by the caller). Returns straight RGBA 0..255.
pub(crate) fn sample_bilinear(img: Samples<'_>, u: f32, v: f32) -> [f32; 4] {
    sample_taps(img, &LineTaps::new(u, img.width), &LineTaps::new(v, img.height))
}

/// The two columns (or rows) a bilinear sample reads, and how far it is
/// between them.
#[derive(Clone, Copy)]
pub(crate) struct LineTaps {
    first: u32,
    second: u32,
    f: f32,
}

impl LineTaps {
    /// At coordinate `u` of an image `size` pixels long.
    #[inline]
    pub(crate) fn new(u: f32, size: u32) -> LineTaps {
        let u = u.clamp(0.0, (size - 1) as f32);
        let first = u.floor() as u32;
        LineTaps { first, second: (first + 1).min(size - 1), f: u - first as f32 }
    }
}

/// [`sample_bilinear`] with the column and the row worked out.
#[inline]
pub(crate) fn sample_taps(img: Samples<'_>, column: &LineTaps, row: &LineTaps) -> [f32; 4] {
    let LineTaps { first: x0, second: x1, f: fx } = *column;
    let LineTaps { first: y0, second: y1, f: fy } = *row;
    let px = img.pixels;
    let p = |x: u32, y: u32| {
        let i = ((y * img.width + x) * 4) as usize;
        let a = px[i + 3] as f32;
        [px[i] as f32 * a, px[i + 1] as f32 * a, px[i + 2] as f32 * a, a]
    };
    let p00 = p(x0, y0);
    let p10 = p(x1, y0);
    let p01 = p(x0, y1);
    let p11 = p(x1, y1);
    let mut out = [0.0f32; 4];
    for i in 0..4 {
        let top = p00[i] * (1.0 - fx) + p10[i] * fx;
        let bot = p01[i] * (1.0 - fx) + p11[i] * fx;
        out[i] = top * (1.0 - fy) + bot * fy;
    }
    if out[3] <= 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    [out[0] / out[3], out[1] / out[3], out[2] / out[3], out[3]]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font::Family;

    fn px(c: &Canvas, x: u32, y: u32) -> Color {
        Color::from_u32(c.data[(y * c.width + x) as usize])
    }

    #[test]
    fn a_size_that_cannot_be_counted_gives_an_empty_canvas() {
        // The second wraps around to 512 pixels.
        for (w, h) in [(1 << 16, 1 << 16), (u32::MAX, u32::MAX - 511), (u32::MAX, u32::MAX)] {
            let mut resized = Canvas::new(4, 4);
            resized.resize(w, h);
            for mut c in [Canvas::new(w, h), resized] {
                assert_eq!((c.width, c.height, c.data.len()), (0, 0, 0), "{w} x {h}");
                c.fill_rect(Rect::new(0.0, 0.0, w as f32, h as f32), Color::BLACK);
            }
        }
        let c = Canvas::new(3, 5);
        assert_eq!((c.width, c.height, c.data.len()), (3, 5, 15));
    }

    #[test]
    fn reused_image_samples_blend_exactly_like_a_fresh_draw() {
        // A photo-like image scaled close to 1:1 at a fractional offset,
        // down and up, translucent, over black then white (a layer raster).
        let (iw, ih) = (37u32, 23u32);
        let rgba: Vec<u8> = (0..iw * ih * 4).map(|i| (i.wrapping_mul(2654435761) >> 7) as u8 | if i % 4 == 3 { 0x40 } else { 0 }).collect();
        let img = Image::new(iw, ih, rgba);
        for (dest, op, smooth) in [(Rect::new(3.25, 1.6, 36.9, 23.1), 1.0, true), (Rect::new(0.5, 0.5, 52.3, 30.7), 0.7, true), (Rect::new(1.3, 2.2, 20.0, 11.0), 1.0, false)] {
            let paint = |bg: Color| {
                let mut c = Canvas::new(60, 40);
                c.clear(bg);
                c.image_smoothing = smooth;
                c.push_clip(Rect::new(2.0, 0.0, 50.0, 38.0));
                c.draw_image(&img, dest, op);
                c.pop_clip();
                c.data
            };
            let fresh = (paint(Color::BLACK), paint(Color::WHITE));
            let reused = {
                let _reuse = crate::canvas_ext::SampleReuse::begin();
                (paint(Color::BLACK), paint(Color::WHITE))
            };
            assert_eq!(fresh, reused);
        }
    }

    #[test]
    fn stretched_single_colour_image_matches_the_filtered_result() {
        // A 2x2 placeholder and a large image of the same colour, stretched
        // to fractional boxes, up and down, with opacity: the same pixels
        // (within rounding of the filter arithmetic).
        for (rgba, dest, op) in [([200u8, 40, 90, 255], Rect::new(1.3, 2.6, 37.7, 21.2), 1.0), ([10, 220, 30, 128], Rect::new(0.5, 0.25, 9.5, 30.6), 0.6)] {
            let small = Image::new(2, 2, rgba.repeat(4));
            let large = Image::new(48, 48, rgba.repeat(48 * 48));
            for smooth in [true, false] {
                let mut a = Canvas::new(40, 32);
                let mut b = Canvas::new(40, 32);
                a.image_smoothing = smooth;
                b.image_smoothing = smooth;
                a.draw_image(&small, dest, op);
                b.draw_image(&large, dest, op);
                for (x, y) in a.data.iter().zip(&b.data) {
                    for shift in [0, 8, 16] {
                        assert!((((x >> shift) & 255) as i32 - ((y >> shift) & 255) as i32).abs() <= 1, "{x:06x} {y:06x}");
                    }
                }
                assert_ne!(a.data, Canvas::new(40, 32).data);
            }
        }
    }

    #[test]
    fn gradient_blocks_respect_turns_tile_edges_and_non_monotone_stops() {
        let start = Point { x: 0.5, y: 0. };
        let center = Point { x: 16., y: 0.5 };
        let end = Point { x: 31.5, y: 0. };
        let low = Color::rgba(255, 255, 255, 3);
        let high = Color::rgba(255, 255, 255, 13);
        let stops = vec![ColorStop { offset: 0., color: low }, ColorStop { offset: 1., color: high }];
        let returning = vec![stops[0], ColorStop { offset: 0.5, color: high }, ColorStop { offset: 1., color: low }];
        for repeat in [false, true] {
            let line = Paint::Linear { start, end, stops: stops.clone(), repeat };
            let radial = Paint::Radial { center, rx: 15.5, ry: 5., stops: stops.clone(), repeat };
            let reversal = Paint::Linear { start, end, stops: returning.clone(), repeat };
            let tile = |inner, w| Paint::Tiled { paint: Box::new(inner), origin: start,
                size: (w, 8.), step: (w + 1., 8.), repeat_x: true, repeat_y: true };
            for paint in [reversal, tile(line.clone(), 263.), tile(radial.clone(), 263.), tile(line.clone(), 30.), line, radial] {
                for matrix in [IDENTITY, [-1., 0., 0., 1., 256., 0.], [1.1, 0., 0.25, 1.5, -2., 0.]] {
                    let shader = Shader::on_surface(&paint, &matrix, (0, 0));
                    let mask: Vec<_> = (0..259).map(|i| (231 + i * 7) as u8).collect();
                    let clip: Vec<_> = (0..259).map(|i| (241 + i * 3) as u8).collect();
                    for c in [None, Some(clip.as_slice())] {
                        for y in 0..10 {
                            let mut pixels = vec![0x173560; 259];
                            shader.composite_row(0, y, &mut pixels, &mask, c);
                            for (i, &pixel) in pixels.iter().enumerate() {
                                let color = shader.color_at(i as i32, y);
                                let mut a = (u32::from(mask[i]) * u32::from(color.a) + 127) / 255;
                                if let Some(c) = c { a = (a * u32::from(c[i]) + 127) / 255; }
                                assert_eq!(pixel, blend(0x173560, color, a), "at {i},{y}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn gradient_rows_match_point_sampling_through_clips_and_tile_offsets() {
        let stops = vec![
            ColorStop { offset: -0.07, color: Color::rgba(30, 240, 20, 181) },
            ColorStop { offset: 0.38, color: Color::BLACK },
            ColorStop { offset: 0.38, color: Color::TRANSPARENT },
            ColorStop { offset: 1.21, color: Color::rgba(71, 19, 208, 222) },
        ];
        let center = Point { x: 37.25, y: 29.5 };
        let mask = Mask { x0: -4, y0: 2, width: 144, height: 75, data: (0..144*75).map(|i| (i * 13) as u8).collect() };
        for repeat in [false, true] {
            let line = Paint::Linear { start: center, end: Point { x: 74., y: 24.375 }, stops: stops.clone(), repeat };
            let radial = Paint::Radial { center, rx: 39., ry: 14.5, stops: stops.clone(), repeat };
            let tiled = Paint::Tiled { paint: Box::new(line.clone()), origin: center, size: (12., 28.), step: (19., 28.), repeat_x: true, repeat_y: true };
            let tiled_radial = Paint::Tiled { paint: Box::new(radial.clone()), origin: center, size: (12., 28.), step: (19., 28.), repeat_x: false, repeat_y: true };
            for paint in [line, radial, tiled, tiled_radial] {
                for transform in [[1.25, 0., 0.125, 1., 1., -8.], [-1., 0.25, 0., 1.25, 30., -3.], IDENTITY] {
                    for (shift, clip) in [((0, 0), false), ((0, 0), true), ((-17, 7), true)] {
                        let shader = Shader::on_surface(&paint, &transform, shift);
                        let mut cv = Canvas::new(122, 70);
                        if clip { cv.push_clip_rounded(Rect::new(4.125, 3.75, 96.5, 65.125), [(12.5, 20.); 4]); }
                        let clipped = cv.current_mask();
                        cv.fill_mask(&mask, &shader);
                        for y in 0..70 {
                            for x in 0..122 {
                                let color = shader.color_at(x, y);
                                let mut a = (u32::from(mask.get(x, y)) * u32::from(color.a) + 127) / 255;
                                if let Some(c) = &clipped { a = (a * u32::from(c.get(x, y)) + 127) / 255; }
                                assert_eq!(cv.data[(y * 122 + x) as usize], blend(Color::WHITE.to_u32(), color, a), "at {x},{y}");
                            }
                        }
                    }
                }
            }
        }
    }

    /// The rows' inner run gives what each pixel's own coverage gives.
    #[test]
    fn a_translucent_fill_is_the_same_as_one_pixel_at_a_time() {
        let color = Color { r: 200, g: 30, b: 90, a: 60 };
        for rect in [
            Rect::new(0.0, 0.0, 40.0, 9.0), Rect::new(3.0, 2.0, 20.0, 4.0), Rect::new(3.3, 2.6, 20.5, 4.7),
            Rect::new(5.2, 1.0, 0.5, 3.0), Rect::new(5.6, 1.5, 0.9, 3.0), Rect::new(5.5, 1.5, 1.5, 0.2), Rect::new(-4.5, -2.5, 60.0, 30.0),
        ] {
            for clip in [Rect::new(0.0, 0.0, 40.0, 20.0), Rect::new(7.0, 3.0, 9.0, 5.0)] {
                let mut c = Canvas::new(40, 20);
                for (i, p) in c.data.iter_mut().enumerate() { *p = (i as u32).wrapping_mul(0x9e37_79b1) & 0x00ff_ffff; }
                let before = c.data.clone();
                c.push_clip(clip);
                c.fill_rect(rect, color);
                let r = rect.intersect(&clip);
                for (i, p) in c.data.iter().enumerate() {
                    let (x, y) = ((i % 40) as f32, (i / 40) as f32);
                    let alpha = (60.0 * span_coverage_len(x, r.x, r.w) * span_coverage_len(y, r.y, r.h) + 0.5) as u32;
                    assert_eq!(*p, blend(before[i], color, alpha), "{rect:?} in {clip:?} at {x},{y}");
                }
            }
        }
    }

    #[test]
    fn fill_rect_opaque_and_blended() {
        let mut c = Canvas::new(10, 10);
        c.fill_rect(Rect::new(2.0, 2.0, 3.0, 3.0), Color::rgb(255, 0, 0));
        assert_eq!(px(&c, 2, 2), Color::rgb(255, 0, 0));
        assert_eq!(px(&c, 4, 4), Color::rgb(255, 0, 0));
        assert_eq!(px(&c, 5, 5), Color::WHITE);
        assert_eq!(px(&c, 1, 2), Color::WHITE);
        // 50% black over white -> mid grey
        c.fill_rect(Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgba(0, 0, 0, 128));
        let p = px(&c, 0, 0);
        assert!((p.r as i32 - 127).abs() <= 1, "{p:?}");
        // Fractional edge: half-covered column
        let mut c = Canvas::new(4, 1);
        c.fill_rect(Rect::new(0.5, 0.0, 1.0, 1.0), Color::BLACK);
        let p0 = px(&c, 0, 0);
        let p1 = px(&c, 1, 0);
        assert!((p0.r as i32 - 127).abs() <= 1 && (p1.r as i32 - 127).abs() <= 1, "{p0:?} {p1:?}");
        assert_eq!(px(&c, 2, 0), Color::WHITE);
        // Transparent is a no-op
        c.fill_rect(Rect::new(0.0, 0.0, 4.0, 1.0), Color::TRANSPARENT);
        assert_eq!(px(&c, 2, 0), Color::WHITE);
    }

    #[test]
    fn clipping() {
        let mut c = Canvas::new(10, 10);
        c.push_clip(Rect::new(2.0, 2.0, 4.0, 4.0));
        c.push_clip(Rect::new(0.0, 0.0, 4.0, 10.0));
        assert_eq!(c.clip(), Rect::new(2.0, 2.0, 2.0, 4.0));
        c.fill_rect(Rect::new(0.0, 0.0, 10.0, 10.0), Color::BLACK);
        assert_eq!(px(&c, 2, 2), Color::BLACK);
        assert_eq!(px(&c, 3, 5), Color::BLACK);
        assert_eq!(px(&c, 4, 2), Color::WHITE);
        assert_eq!(px(&c, 1, 1), Color::WHITE);
        c.pop_clip();
        c.pop_clip();
        assert_eq!(c.clip(), Rect::new(0.0, 0.0, 10.0, 10.0));
        // Rect entirely outside the canvas is fine
        c.fill_rect(Rect::new(-50.0, -50.0, 10.0, 10.0), Color::BLACK);
        c.fill_rect(Rect::new(50.0, 50.0, 10.0, 10.0), Color::BLACK);
        c.draw_glyph(
            &GlyphBitmap { width: 2, height: 2, left: 0, top: 0, coverage: vec![255; 4] },
            -1,
            -1,
            Color::BLACK,
        );
        assert_eq!(px(&c, 0, 0), Color::BLACK);
        assert_eq!(px(&c, 1, 1), Color::WHITE);
    }

    #[test]
    fn rounded_rect() {
        let mut c = Canvas::new(20, 20);
        c.fill_rounded_rect(Rect::new(0.0, 0.0, 20.0, 20.0), 8.0, Color::BLACK);
        assert_eq!(px(&c, 10, 10), Color::BLACK);
        assert_eq!(px(&c, 10, 0), Color::BLACK);
        assert_eq!(px(&c, 0, 10), Color::BLACK);
        // Corner pixel is outside the circle -> stays (almost) white
        assert!(px(&c, 0, 0).r > 200);
        assert!(px(&c, 19, 19).r > 200);
        // Somewhere along the arc we should see a partial pixel
        let partial = (0..8).any(|x| {
            (0..8).any(|y| {
                let p = px(&c, x, y);
                p.r > 20 && p.r < 235
            })
        });
        assert!(partial);
        // radius 0 falls back to a plain rect
        let mut c = Canvas::new(4, 4);
        c.fill_rounded_rect(Rect::new(0.0, 0.0, 4.0, 4.0), 0.0, Color::BLACK);
        assert_eq!(px(&c, 0, 0), Color::BLACK);
    }

    #[test]
    fn borders() {
        let mut c = Canvas::new(10, 10);
        let red = Color::rgb(255, 0, 0);
        let blue = Color::rgb(0, 0, 255);
        c.stroke_rect(Rect::new(0.0, 0.0, 10.0, 10.0), [2.0, 1.0, 2.0, 1.0], [red, blue, red, blue], [0; 4], 0.0);
        assert_eq!(px(&c, 5, 0), red);
        assert_eq!(px(&c, 5, 1), red);
        assert_eq!(px(&c, 5, 2), Color::WHITE);
        assert_eq!(px(&c, 0, 5), blue);
        assert_eq!(px(&c, 9, 5), blue);
        assert_eq!(px(&c, 5, 5), Color::WHITE);
        // Rounded: middle of the top edge is painted, centre is not, corner outside is not
        let mut c = Canvas::new(20, 20);
        c.stroke_rect(Rect::new(0.0, 0.0, 20.0, 20.0), [2.0; 4], [red; 4], [0; 4], 6.0);
        assert_eq!(px(&c, 10, 0), red);
        assert_eq!(px(&c, 10, 10), Color::WHITE);
        assert!(px(&c, 0, 0).g > 200);
        // Dashed draws some but not all pixels along the side
        let mut c = Canvas::new(40, 10);
        c.stroke_rect(Rect::new(0.0, 0.0, 40.0, 10.0), [2.0, 0.0, 0.0, 0.0], [red; 4], [1; 4], 0.0);
        let painted = (0..40).filter(|&x| px(&c, x, 0) == red).count();
        assert!(painted > 10 && painted < 40, "{painted}");
    }

    #[test]
    fn lines_and_text() {
        let mut c = Canvas::new(20, 20);
        c.draw_line(2.0, 5.0, 18.0, 5.0, 1.0, Color::BLACK);
        assert_eq!(px(&c, 10, 5), Color::BLACK);
        assert_eq!(px(&c, 10, 6), Color::WHITE);
        c.draw_line(0.0, 0.0, 19.0, 19.0, 1.0, Color::BLACK);
        assert!(px(&c, 10, 10).r < 128);
        let fonts = FontContext::new();
        let f = fonts.select(Family::Sans, 700, false);
        let mut c = Canvas::new(100, 30);
        let adv = c.draw_text(&fonts, f, 16.0, "Hello", 2.0, 20.0, Color::BLACK);
        assert!(adv > 20.0);
        let dark = c.data.iter().filter(|&&p| (p & 0xff) < 100).count();
        assert!(dark > 20, "dark pixels: {dark}");
        // Nothing painted below the baseline+descent area far right
        assert_eq!(px(&c, 99, 29), Color::WHITE);
    }

    /// A box shadow repainted in place reuses its blurred mask: the result
    /// equals the first paint, and another position is drawn on its own.
    #[test]
    fn repeated_box_shadows_match_first_paint() {
        let draw = |x: f32| {
            let mut c = Canvas::new(80, 60);
            c.clear(Color::WHITE);
            let radii = [(6.0, 6.0); 4];
            c.draw_box_shadow(Rect::new(x, 15.0, 30.0, 20.0), radii, (3.0, 4.0), 8.0, 2.0, Color::rgba(0, 0, 0, 120), false);
            c.data.clone()
        };
        let first = draw(20.25);
        let again = draw(20.25);
        assert_eq!(first, again);
        let moved = draw(21.25);
        assert_ne!(first, moved);
        // The moved shadow is the first one shifted by one pixel.
        for y in 0..60usize {
            for x in 1..80usize {
                assert_eq!(moved[y * 80 + x], first[y * 80 + x - 1], "pixel {x},{y}");
            }
        }
    }

    /// An image drawn at its own size at a whole-pixel offset takes a direct
    /// copy path; it must give exactly what sampling each pixel centre gives.
    #[test]
    fn unscaled_image_copy_matches_sampling() {
        let (iw, ih) = (7u32, 5u32);
        let rgba: Vec<u8> = (0..iw * ih)
            .flat_map(|i| {
                let a = [0u8, 1, 37, 128, 200, 254, 255][(i % 7) as usize];
                [(i * 37 % 256) as u8, (i * 91 % 256) as u8, (i * 13 % 256) as u8, a]
            })
            .collect();
        let img = Image::new(iw, ih, rgba);
        let bg = Color::rgb(30, 160, 90);
        let mut c = Canvas::new(12, 10);
        c.clear(bg);
        c.draw_image(&img, Rect::new(2.0, 3.0, iw as f32, ih as f32), 0.7);
        for y in 0..10u32 {
            for x in 0..12u32 {
                let inside = (2..2 + iw).contains(&x) && (3..3 + ih).contains(&y);
                let want = if inside {
                    let [r, g, b, a] = sample_bilinear((&img).into(), (x - 2) as f32, (y - 3) as f32);
                    let alpha = (a * 0.7 + 0.5) as u32;
                    if alpha == 0 { bg.to_u32() } else { blend_image(bg.to_u32(), [r, g, b], alpha) }
                } else {
                    bg.to_u32()
                };
                assert_eq!(c.data[(y * 12 + x) as usize], want, "pixel {x},{y}");
            }
        }
    }

    #[test]
    fn images_and_export() {
        // 2x2 image: red, green / blue, transparent
        let img = Image::new(2, 2, vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 0, 0, 0, 0]);
        let mut c = Canvas::new(8, 8);
        c.draw_image(&img, Rect::new(0.0, 0.0, 8.0, 8.0), 1.0);
        assert_eq!(px(&c, 0, 0), Color::rgb(255, 0, 0));
        assert_eq!(px(&c, 7, 0), Color::rgb(0, 255, 0));
        assert_eq!(px(&c, 0, 7), Color::rgb(0, 0, 255));
        assert_eq!(px(&c, 7, 7), Color::WHITE); // transparent
        // Downscale 8x8 solid grey to 2x2
        let big = Image::new(8, 8, vec![100; 8 * 8 * 4]);
        let mut c = Canvas::new(2, 2);
        c.draw_image(&big, Rect::new(0.0, 0.0, 2.0, 2.0), 1.0);
        let p = px(&c, 1, 1);
        // alpha 100/255 of grey 100 over white
        assert!((p.r as i32 - 194).abs() <= 2, "{p:?}");
        // Partially off-canvas
        let mut c = Canvas::new(4, 4);
        c.draw_image(&img, Rect::new(-2.0, -2.0, 4.0, 4.0), 0.5);
        // canvas (0,0) samples around the image's green pixel (1,0), 50% over white
        let p = px(&c, 0, 0);
        assert!(p != Color::WHITE && p.g > p.r, "{p:?}");
        assert_eq!(px(&c, 2, 2), Color::WHITE);
        let rgba = c.to_rgba8();
        assert_eq!(rgba.len(), 4 * 4 * 4);
        assert_eq!(rgba[3], 255);
        // blit
        let mut dst = Canvas::new(6, 6);
        let mut src = Canvas::new(3, 3);
        src.clear(Color::BLACK);
        dst.blit(&src, 4, 4);
        assert_eq!(px(&dst, 4, 4), Color::BLACK);
        assert_eq!(px(&dst, 3, 3), Color::WHITE);
        dst.resize(2, 2);
        assert_eq!(dst.data.len(), 4);
        assert_eq!(px(&dst, 1, 1), Color::WHITE);
    }
}

// ------------------------------------------------------------------ v0.2 API
// Gradients, shadows, per-corner radii, transforms and paths. Implemented
// in `canvas_ext.rs`.

/// Corner radii as [top-left, top-right, bottom-right, bottom-left], each
/// (horizontal, vertical) in px.
pub type Radii = [(f32, f32); 4];

/// One gradient color stop at `offset` ∈ 0..=1 along the gradient line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorStop {
    pub offset: f32,
    pub color: Color,
}

/// Affine transform [a, b, c, d, e, f]: x' = a·x + c·y + e, y' = b·x + d·y + f.
pub type Matrix = [f32; 6];

pub const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// A 2-D point.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

/// Path segments for `fill_path` / `stroke_path` (used by borders with
/// radii, SVG and shapes). Curves are flattened by the rasterizer.
#[derive(Debug, Clone, PartialEq)]
pub enum PathSeg {
    MoveTo(Point),
    LineTo(Point),
    QuadTo(Point, Point),
    CubicTo(Point, Point, Point),
    /// Elliptical arc (SVG semantics): radii, x-axis rotation (rad),
    /// large-arc, sweep, end point.
    ArcTo {
        rx: f32,
        ry: f32,
        rotation: f32,
        large_arc: bool,
        sweep: bool,
        to: Point,
    },
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineCap {
    Butt,
    Round,
    Square,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineJoin {
    Miter,
    Round,
    Bevel,
}

/// Stroke parameters for `stroke_path`.
#[derive(Debug, Clone, PartialEq)]
pub struct StrokeStyle {
    pub width: f32,
    pub cap: LineCap,
    pub join: LineJoin,
    pub miter_limit: f32,
    /// Dash lengths (on, off, ...); empty = solid.
    pub dashes: Vec<f32>,
    pub dash_offset: f32,
    /// Authored length used to calibrate distances along this path.
    pub path_length: Option<f32>,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        StrokeStyle { width: 1.0, cap: LineCap::Butt, join: LineJoin::Miter, miter_limit: 4.0, dashes: Vec::new(), dash_offset: 0.0, path_length: None }
    }
}

/// What to paint a shape with.
#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    Solid(Color),
    /// Linear gradient from `start` to `end` (canvas coordinates after the
    /// current transform), with `repeat` for repeating gradients.
    Linear {
        start: Point,
        end: Point,
        stops: Vec<ColorStop>,
        repeat: bool,
    },
    /// Elliptical radial gradient centred at `center` with radii (rx, ry).
    Radial {
        center: Point,
        rx: f32,
        ry: f32,
        stops: Vec<ColorStop>,
        repeat: bool,
    },
    /// Conic gradient around `center`, starting at `angle` (radians,
    /// 0 = up, clockwise); offset 1 is a full turn.
    Conic {
        center: Point,
        angle: f32,
        stops: Vec<ColorStop>,
        repeat: bool,
    },
    /// `paint` laid out for one tile at `origin` of `size`, repeated every
    /// `step` along the repeating axes (CSS background tiling of
    /// gradients; a step larger than the tile leaves gaps, as with
    /// `background-repeat: space`).
    Tiled {
        paint: Box<Paint>,
        origin: Point,
        size: (f32, f32),
        step: (f32, f32),
        repeat_x: bool,
        repeat_y: bool,
    },
}

/// Gradient stop offsets span `[lo, hi]`: stops may lie outside 0..=1
/// (CSS positions before/after the gradient line). A padded gradient
/// covers at least 0..=1; a repeating one repeats its first..last stop.
pub fn gradient_domain(stops: &[ColorStop], repeat: bool) -> (f32, f32) {
    let first = stops.first().map(|s| s.offset).unwrap_or(0.0);
    let last = stops.iter().fold(first, |m, s| m.max(s.offset));
    if repeat {
        (first, last)
    } else {
        (first.min(0.0), last.max(1.0))
    }
}
