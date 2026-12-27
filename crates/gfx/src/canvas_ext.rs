//! Canvas v0.2 operations: per-corner radii, gradients, shadows, transforms,
//! paths, layers and image transforms.

use crate::canvas::{blend, blend_image, span_coverage, span_coverage_len, Bounds, Canvas, Color, FillRule, Layer, LineCap, Matrix, Paint, PathSeg, Point, Radii, Rect, StrokeStyle, IDENTITY};
use crate::font::{FontId, ZERO_WIDTH_GLYPH};
use crate::raster_fonts::TextRaster;
use crate::image::Image;
use crate::paint::Shader;
use crate::path::{
    clamp_radii, flatten, invert, is_axis_aligned, is_identity, multiply, rect_path, scale_factor, transform_point, transform_rect_aligned,
    transform_rect_bounds, Polylines,
};
use crate::raster::{blur_radius_for_sigma, box_blur, rasterize, Mask, RoundedBox};
use crate::stroke::stroke_polylines;

pub use crate::path::{ellipse_path, parse_svg_path, rounded_rect_path};

/// Flattening tolerance in device pixels.
const TOLERANCE: f32 = 0.2;

/// Blurred outset box-shadow masks of this thread, by exact geometry: each
/// with the part of the canvas it was made for.
struct ShadowMasks {
    map: std::collections::HashMap<Vec<u32>, Vec<(Bounds, std::rc::Rc<Mask>)>>,
    bytes: usize,
}

/// Masks kept per thread before the cache is emptied.
const SHADOW_CACHE_BYTES: usize = 32 << 20;

rabbithole_tls::thread_local! {
    /// How many ways this thread's per-thread raster caches are shared (see
    /// [`set_thread_cache_share`]).
    static CACHE_SHARE: std::cell::Cell<usize> = const { std::cell::Cell::new(1) };
}

/// Make this thread's raster caches (blurred shadow masks, image sample
/// reuse) a `1/share` part of their size: raster pool threads each keep a
/// share so that the pool as a whole stays within what one thread kept
/// before the pool existed. Only the sizes change, never what is drawn.
pub fn set_thread_cache_share(share: usize) {
    CACHE_SHARE.with(|c| c.set(share.max(1)));
}

fn shadow_cache_bytes() -> usize {
    SHADOW_CACHE_BYTES / CACHE_SHARE.with(|c| c.get())
}

rabbithole_tls::thread_local! {
    static SHADOW_MASKS: std::cell::RefCell<ShadowMasks> = std::cell::RefCell::new(ShadowMasks { map: Default::default(), bytes: 0 });
}

/// The mask of the shadow `key` for the pixels in `clip`. A mask made for a
/// larger part holds the same values there (every part is blurred with
/// enough around it), so painting a piece of a box again reuses it.
fn shadow_mask_cached(key: Vec<u32>, clip: Bounds, make: impl FnOnce() -> Mask) -> std::rc::Rc<Mask> {
    let holds = |b: &Bounds| b.x0 <= clip.x0 && b.y0 <= clip.y0 && b.x1 >= clip.x1 && b.y1 >= clip.y1;
    if let Some(m) = SHADOW_MASKS.with(|c| c.borrow().map.get(&key)?.iter().find(|(b, _)| holds(b)).map(|(_, m)| m.clone())) {
        return m;
    }
    let m = std::rc::Rc::new(make());
    SHADOW_MASKS.with(|c| {
        let mut c = c.borrow_mut();
        let size = m.data.len() + key.len() * 4 + 64;
        let cap = shadow_cache_bytes();
        if size > cap / 4 {
            return;
        }
        if c.bytes + size > cap {
            c.map.clear();
            c.bytes = 0;
        }
        c.bytes += size;
        c.map.entry(key).or_default().push((clip, m.clone()));
    });
    m
}

/// Scale of the capitals standing in for lowercase letters in small caps.
const SMALL_CAPS_SCALE: f32 = 0.8;

/// The runs [`Canvas::draw_text_ext`] shapes and draws for `text`, each with
/// its size factor: the text itself, or (small caps) lowercase letters as
/// scaled capitals. Painting and font preparation share this.
pub fn text_runs(text: &str, small_caps: bool) -> Vec<(String, f32)> {
    let mut runs: Vec<(String, f32)> = Vec::new();
    if small_caps {
        for ch in text.chars() {
            let (c, s) = if ch.is_lowercase() { (ch.to_uppercase().collect::<String>(), SMALL_CAPS_SCALE) } else { (ch.to_string(), 1.0) };
            match runs.last_mut() {
                Some((t, rs)) if *rs == s => t.push_str(&c),
                _ => runs.push((c, s)),
            }
        }
    } else {
        runs.push((text.to_string(), 1.0));
    }
    runs
}

// Tiled scrollers can carry an integer scroll in the layer origin or
// in the transformed text position. At fractional scale the two paths
// differ by a few float ulps. Use the same 1/64 px grid as transformed
// glyphs, rounding half-pixel ties upwards even above the layer origin.
#[inline]
fn snap_baseline(y: f32) -> i32 {
    let subpixel = (y as f64 * 64.0 + 0.5).floor();
    ((subpixel + 32.0) / 64.0).floor() as i32
}

impl Canvas {
    // ------------------------------------------------------------ transforms

    /// Push a transform that is composed with the current one (current ×
    /// m). All subsequent drawing (rects, paths, images, text, clips) is
    /// mapped through it.
    pub fn push_transform(&mut self, m: Matrix) {
        let cur = self.transform();
        let surface = multiply(&self.surface_transform(), &m);
        self.transforms.push(multiply(&cur, &m));
        self.surface.push(surface);
    }

    /// Draw `image` at `rect` in the canvas' own pixels, under no transform.
    pub fn draw_image_untransformed(&mut self, image: &Image, rect: Rect, opacity: f32) {
        self.transforms.push(IDENTITY);
        self.surface.push([1.0, 0.0, 0.0, 1.0, self.origin.0 as f32, self.origin.1 as f32]);
        self.draw_image(image, rect, opacity);
        self.transforms.pop();
        self.surface.pop();
    }

    /// Push `surface`, a transform on the whole surface this canvas is a
    /// part of: what is drawn is that shifted by the canvas' `origin`.
    pub fn push_surface_transform(&mut self, surface: Matrix) {
        let mut shifted = surface;
        shifted[4] -= self.origin.0 as f32;
        shifted[5] -= self.origin.1 as f32;
        self.transforms.push(shifted);
        self.surface.push(surface);
    }

    pub fn pop_transform(&mut self) {
        self.transforms.pop();
        self.surface.pop();
    }

    /// The current transform on the surface (see `push_surface_transform`):
    /// the shift by `origin` alone when nothing is pushed.
    pub fn surface_transform(&self) -> Matrix {
        match self.surface.last() {
            Some(m) if self.surface.len() == self.transforms.len() => *m,
            _ if self.transforms.is_empty() => [1.0, 0.0, 0.0, 1.0, self.origin.0 as f32, self.origin.1 as f32],
            _ => self.transform(),
        }
    }

    /// Rasterize `poly` (on the surface) within the canvas' clip bounds into
    /// a mask in canvas pixels.
    fn rasterize_on_surface(&self, poly: &Polylines, rule: FillRule) -> Mask {
        let (ox, oy) = self.origin;
        let (x0, y0, x1, y1) = self.clip_bounds().tuple();
        let mut mask = rasterize(poly, rule, (x0 + ox, y0 + oy, x1 + ox, y1 + oy));
        mask.x0 -= ox;
        mask.y0 -= oy;
        mask
    }

    /// Current transform (identity when none pushed).
    pub fn transform(&self) -> Matrix {
        self.transforms.last().copied().unwrap_or(IDENTITY)
    }

    /// Map a point through the current transform.
    pub fn map_point(&self, p: Point) -> Point {
        transform_point(&self.transform(), p)
    }

    /// Push a clip given as a rounded rect (in current user space).
    pub fn push_clip_rounded(&mut self, rect: Rect, radii: Radii) {
        let m = self.transform();
        let plain = radii.iter().all(|c| c.0 <= 0.0 || c.1 <= 0.0);
        if plain {
            return self.push_clip(rect);
        }
        if is_identity(&m) || is_axis_aligned(&m) {
            let dr = transform_rect_aligned(&m, rect);
            let dradii = scale_radii(radii, m[0], m[3]);
            let shape = RoundedBox::new(dr, dradii);
            let limit = self.clip_bounds().tuple();
            if shape.holds(limit) {
                // (A tile in the middle of a large rounded box.)
                let (rect, mask) = (self.clip(), self.current_mask());
                self.clips.push(crate::canvas::ClipEntry { rect, mask, shaped: true });
                return;
            }
            let mask = shape.mask(limit);
            self.push_mask_clip(mask);
        } else {
            self.push_clip_path(&rounded_rect_path(rect, radii), FillRule::NonZero);
        }
    }

    /// Push a clip given as an arbitrary path (used by `clip-path`, SVG).
    pub fn push_clip_path(&mut self, path: &[PathSeg], rule: FillRule) {
        let poly = flatten(path, &self.surface_transform(), TOLERANCE);
        let mask = self.rasterize_on_surface(&poly, rule);
        self.push_mask_clip(mask);
    }

    /// Clip to a union or intersection of independently wound shapes.
    pub fn push_clip_shape(&mut self, shape: &crate::raster::ClipShape) {
        let surface = self.surface_transform();
        let mask = if let crate::raster::ClipShape::Path(path, local, rule) = shape {
            let poly = flatten(path, &multiply(&surface, local), TOLERANCE);
            self.rasterize_on_surface(&poly, *rule)
        } else {
            let (ox, oy) = self.origin;
            let (x0, y0, x1, y1) = self.clip_bounds().tuple();
            let limit = (x0 + ox, y0 + oy, x1 + ox, y1 + oy);
            let mut mask = crate::raster::rasterize_clip(shape, &surface, TOLERANCE, limit);
            mask.x0 -= ox;
            mask.y0 -= oy;
            mask
        };
        self.push_mask_clip(mask);
    }

    // ------------------------------------------------------------------ fills

    /// Fill a rect with per-corner radii using any paint.
    pub fn fill_rounded_rect_radii(&mut self, rect: Rect, radii: Radii, paint: &Paint) {
        if rect.is_empty() {
            return;
        }
        let m = self.transform();
        if !(is_identity(&m) || is_axis_aligned(&m)) {
            return self.fill_path(&rounded_rect_path(rect, radii), FillRule::NonZero, paint);
        }
        let dr = transform_rect_aligned(&m, rect);
        let dradii = scale_radii(radii, m[0], m[3]);
        let shape = RoundedBox::new(dr, dradii);
        let shader = Shader::on_surface(paint, &self.surface_transform(), self.origin);
        if shape.is_plain() {
            if let Some(c) = shader.is_solid() {
                return self.fill_device_rect(dr, c);
            }
        }
        // Only the corners need a mask of their own: the rows between them
        // are all alike.
        let (x0, y0, x1, y1) = self.clip_bounds().tuple();
        let (from, to) = shape.straight_rows();
        let (from, to) = (from.clamp(y0, y1), to.clamp(y0, y1));
        if to - from < 4 {
            let mask = shape.mask((x0, y0, x1, y1));
            return self.fill_mask(&mask, &shader);
        }
        self.fill_mask(&shape.mask((x0, y0, x1, from)), &shader);
        self.fill_coverage(&shape.mask((x0, from, x1, from + 1)), Some((from, to)), &shader);
        self.fill_mask(&shape.mask((x0, to, x1, y1)), &shader);
    }

    /// Fill an arbitrary path (anti-aliased scanline rasterization with
    /// coverage accumulation; curves flattened adaptively).
    pub fn fill_path(&mut self, path: &[PathSeg], rule: FillRule, paint: &Paint) {
        self.fill_path_with_paint_transform(path, rule, paint, &self.surface_transform());
    }

    /// The geometry uses the current transform, while a contextual SVG
    /// paint server remains in the referencing element's coordinate space.
    pub fn fill_path_with_paint_transform(&mut self, path: &[PathSeg], rule: FillRule, paint: &Paint, paint_transform: &Matrix) {
        let poly = flatten(path, &self.surface_transform(), TOLERANCE);
        let mask = self.rasterize_on_surface(&poly, rule);
        let shader = Shader::on_surface(paint, paint_transform, self.origin);
        self.fill_mask(&mask, &shader);
    }

    /// Stroke a path (joins, caps, dashes) by converting the stroke to a
    /// fill path.
    pub fn stroke_path(&mut self, path: &[PathSeg], style: &StrokeStyle, paint: &Paint) {
        self.stroke_path_in_space(path, style, paint, &IDENTITY, &self.surface_transform());
    }

    /// Build the outline in a separate coordinate space. The paint server
    /// stays in the path's user space, even for an SVG non-scaling stroke.
    pub fn stroke_path_in_space(&mut self, path: &[PathSeg], style: &StrokeStyle, paint: &Paint, to_stroke: &Matrix, sm: &Matrix) {
        self.stroke_path_with_paint_transform(path, style, paint, to_stroke, sm, &self.surface_transform());
    }

    /// As in [`Self::stroke_path_in_space`], with an independent transform
    /// for the paint server, including when the outline is non-scaling.
    pub fn stroke_path_with_paint_transform(&mut self, path: &[PathSeg], style: &StrokeStyle, paint: &Paint, to_stroke: &Matrix, sm: &Matrix, paint_transform: &Matrix) {
        if style.width <= 0.0 {
            return;
        }
        let poly = flatten(path, to_stroke, TOLERANCE / scale_factor(sm));
        let mut outline = stroke_polylines(&poly, style);
        if !is_identity(sm) {
            for c in &mut outline.contours {
                for p in &mut c.points {
                    *p = transform_point(sm, *p);
                }
            }
        }
        let mask = self.rasterize_on_surface(&outline, FillRule::NonZero);
        let shader = Shader::on_surface(paint, paint_transform, self.origin);
        self.fill_mask(&mask, &shader);
    }

    /// Borders with per-side widths/colors/styles and per-corner radii.
    /// Styles: 0 solid, 1 dashed, 2 dotted, 3 double, 4 inset, 5 outset,
    /// 6 groove, 7 ridge.
    pub fn stroke_rect_radii(&mut self, rect: Rect, widths: [f32; 4], colors: [Color; 4], styles: [u8; 4], radii: Radii) {
        if rect.is_empty() || widths.iter().all(|w| *w <= 0.0) {
            return;
        }
        let widths = widths.map(|w| w.max(0.0));
        let radii = clamp_radii(rect, radii);
        let has_radius = radii.iter().any(|c| c.0 > 0.0 && c.1 > 0.0);
        let visible: Vec<usize> = (0..4).filter(|&i| widths[i] > 0.0 && colors[i].a > 0).collect();
        if visible.is_empty() {
            return;
        }
        let same_visible = visible.iter().all(|&i| {
            let f = visible[0];
            widths[i] == widths[f] && colors[i] == colors[f] && styles[i] == styles[f]
        });
        let uniform = same_visible && visible.len() == 4;
        let style0 = styles[visible[0]];

        if same_visible && matches!(style0, 1 | 2) {
            // Dashed / dotted: stroke the midline of the visible sides.
            let w = widths[visible[0]];
            let mid = rect.inset(w / 2.0, w / 2.0, w / 2.0, w / 2.0);
            let path = if uniform {
                let mid_radii = radii.map(|(h, v)| ((h - w / 2.0).max(0.0), (v - w / 2.0).max(0.0)));
                if has_radius {
                    rounded_rect_path(mid, mid_radii)
                } else {
                    rect_path(mid)
                }
            } else {
                let mut p = Vec::new();
                let corners = [
                    (Point::new(mid.x, mid.y), Point::new(mid.right(), mid.y)),
                    (Point::new(mid.right(), mid.y), Point::new(mid.right(), mid.bottom())),
                    (Point::new(mid.right(), mid.bottom()), Point::new(mid.x, mid.bottom())),
                    (Point::new(mid.x, mid.bottom()), Point::new(mid.x, mid.y)),
                ];
                for &i in &visible {
                    p.push(PathSeg::MoveTo(corners[i].0));
                    p.push(PathSeg::LineTo(corners[i].1));
                }
                p
            };
            if style0 == 2 && !uniform {
                // Dotted sides, each on its own: whole dots at both ends,
                // evenly spaced (so a side looks the same in either
                // direction).
                for seg in path.chunks(2) {
                    let (PathSeg::MoveTo(a), PathSeg::LineTo(b)) = (&seg[0], &seg[1]) else { continue };
                    let (a, b) = (*a, *b);
                    let len = ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt();
                    let n = ((len / (2.0 * w)).round() as usize).max(1);
                    let pitch = if len > 0.0 { len / n as f32 } else { 2.0 * w };
                    let style = StrokeStyle { width: w, cap: LineCap::Round, dashes: vec![0.01, (pitch - 0.01).max(0.01)], ..Default::default() };
                    let end = PathSeg::LineTo(Point::new(b.x + (b.x - a.x) / len.max(1e-3) * 0.02, b.y + (b.y - a.y) / len.max(1e-3) * 0.02));
                    self.stroke_path(&[PathSeg::MoveTo(a), end], &style, &Paint::Solid(colors[visible[0]]));
                }
                return;
            }
            let style = if style0 == 1 {
                StrokeStyle { width: w, dashes: vec![3.0 * w, 1.5 * w], ..Default::default() }
            } else {
                StrokeStyle { width: w, cap: LineCap::Round, dashes: vec![0.01, 2.0 * w], ..Default::default() }
            };
            return self.stroke_path(&path, &style, &Paint::Solid(colors[visible[0]]));
        }
        if uniform && style0 == 3 {
            // Double: outer and inner thirds.
            let w = widths[0];
            let t = (w / 3.0).max(1.0);
            self.fill_ring(rect, radii, [t; 4], colors);
            let inner_rect = rect.inset(w - t, w - t, w - t, w - t);
            let inner_radii = radii.map(|(h, v)| ((h - (w - t)).max(0.0), (v - (w - t)).max(0.0)));
            self.fill_ring(inner_rect, inner_radii, [t; 4], colors);
            return;
        }
        // 3-D styles: derive per-side colors.
        let mut side_colors = colors;
        let mut groove_inner: Option<[Color; 4]> = None;
        for i in 0..4 {
            match styles[i] {
                4 => side_colors[i] = shade_3d(colors[i], i, true),
                5 => side_colors[i] = shade_3d(colors[i], i, false),
                6 | 7 => {
                    let inset = styles[i] == 6;
                    side_colors[i] = shade_3d(colors[i], i, inset);
                    let inner = groove_inner.get_or_insert(colors);
                    inner[i] = shade_3d(colors[i], i, !inset);
                }
                _ => {}
            }
        }
        if let Some(inner_colors) = groove_inner {
            let half = widths.map(|w| w / 2.0);
            self.fill_ring(rect, radii, half, side_colors);
            let inner_rect = rect.inset(half[0], half[1], half[2], half[3]);
            let inner_radii = [
                ((radii[0].0 - half[3]).max(0.0), (radii[0].1 - half[0]).max(0.0)),
                ((radii[1].0 - half[1]).max(0.0), (radii[1].1 - half[0]).max(0.0)),
                ((radii[2].0 - half[1]).max(0.0), (radii[2].1 - half[2]).max(0.0)),
                ((radii[3].0 - half[3]).max(0.0), (radii[3].1 - half[2]).max(0.0)),
            ];
            self.fill_ring(inner_rect, inner_radii, half, inner_colors);
            return;
        }
        // Solid (and non-uniform dashed/dotted drawn solid).
        let same_color = visible.iter().all(|&i| side_colors[i] == side_colors[visible[0]]);
        // Transparent sides with a width still own their half of the
        // corners (mitred: CSS triangles).
        let no_hidden_sides = (0..4).all(|i| widths[i] == 0.0 || visible.contains(&i));
        if !has_radius && same_color && no_hidden_sides && (is_identity(&self.transform()) || is_axis_aligned(&self.transform())) {
            // Fast path: four bands.
            let [wt, wr, wb, wl] = widths;
            let c = side_colors[visible[0]];
            if wt > 0.0 {
                self.fill_rect(Rect::new(rect.x, rect.y, rect.w, wt), c);
            }
            if wb > 0.0 {
                self.fill_rect(Rect::new(rect.x, rect.bottom() - wb, rect.w, wb), c);
            }
            if wl > 0.0 {
                self.fill_rect(Rect::new(rect.x, rect.y + wt, wl, rect.h - wt - wb), c);
            }
            if wr > 0.0 {
                self.fill_rect(Rect::new(rect.right() - wr, rect.y + wt, wr, rect.h - wt - wb), c);
            }
            return;
        }
        self.fill_ring(rect, radii, widths, side_colors);
    }

    /// Paint the ring between a rounded rect and its inset by `widths`,
    /// coloring each pixel by the side it belongs to (mitred corners).
    fn fill_ring(&mut self, rect: Rect, radii: Radii, widths: [f32; 4], colors: [Color; 4]) {
        let m = self.transform();
        if !(is_identity(&m) || is_axis_aligned(&m)) {
            let visible: Vec<usize> = (0..4).filter(|&i| widths[i] > 0.0 && colors[i].a > 0).collect();
            let one_color = visible.iter().all(|&i| colors[i] == colors[visible[0]]);
            if !one_color {
                // Rotated, sides of different colors: one mitred
                // trapezoid per side.
                let inner = rect.inset(widths[0], widths[1], widths[2], widths[3]);
                let (ox0, oy0, ox1, oy1) = (rect.x, rect.y, rect.right(), rect.bottom());
                let (ix0, iy0) = (inner.x.min(ox1), inner.y.min(oy1));
                let (ix1, iy1) = ((ix0 + inner.w.max(0.0)).max(ix0), (iy0 + inner.h.max(0.0)).max(iy0));
                let quads = [
                    [(ox0, oy0), (ox1, oy0), (ix1, iy0), (ix0, iy0)],
                    [(ox1, oy0), (ox1, oy1), (ix1, iy1), (ix1, iy0)],
                    [(ox1, oy1), (ox0, oy1), (ix0, iy1), (ix1, iy1)],
                    [(ox0, oy1), (ox0, oy0), (ix0, iy0), (ix0, iy1)],
                ];
                for &i in &visible {
                    let q = quads[i];
                    let path = [
                        PathSeg::MoveTo(Point::new(q[0].0, q[0].1)),
                        PathSeg::LineTo(Point::new(q[1].0, q[1].1)),
                        PathSeg::LineTo(Point::new(q[2].0, q[2].1)),
                        PathSeg::LineTo(Point::new(q[3].0, q[3].1)),
                        PathSeg::Close,
                    ];
                    self.fill_path(&path, FillRule::NonZero, &Paint::Solid(colors[i]));
                }
                return;
            }
            // Rotated: even-odd fill of outer + inner path with the first visible color.
            let mut path = rounded_rect_path(rect, radii);
            let inner = rect.inset(widths[0], widths[1], widths[2], widths[3]);
            if !inner.is_empty() {
                path.extend(rounded_rect_path(inner, inner_radii(radii, widths)));
            }
            let color = (0..4).find(|&i| widths[i] > 0.0).map(|i| colors[i]).unwrap_or(colors[0]);
            return self.fill_path(&path, FillRule::EvenOdd, &Paint::Solid(color));
        }
        let dr = transform_rect_aligned(&m, rect);
        let sx = m[0];
        let sy = m[3];
        let dw = [widths[0] * sy, widths[1] * sx, widths[2] * sy, widths[3] * sx];
        let dradii = scale_radii(radii, sx, sy);
        let outer = RoundedBox::new(dr, dradii);
        let inner_rect = dr.inset(dw[0], dw[1], dw[2], dw[3]);
        let inner = if inner_rect.is_empty() { None } else { Some(RoundedBox::new(inner_rect, inner_radii(dradii, dw))) };
        let b = self.bounds(&dr);
        if b.is_empty() {
            return;
        }
        let mask = self.current_mask();
        let w = self.width as usize;
        let [wt, wr, wb, wl] = dw;
        // Rows below the inner box's top corners and above its bottom ones
        // are fully covered by it between its straight edges: nothing to
        // paint there (only the two side bands of the ring).
        let hole = inner.map(|i| {
            let r = i.r;
            let top = (r.y + i.radii[0].1.max(i.radii[1].1)).ceil() as i32;
            let bottom = (r.bottom() - i.radii[2].1.max(i.radii[3].1)).floor() as i32;
            (top, bottom, r.x.ceil() as i32, r.right().floor() as i32)
        });
        for y in b.y0..b.y1 {
            let row = y as usize * w;
            let py = y as f32 + 0.5;
            // On a large circle the straight section can be empty. Use
            // the ellipse to skip the interior and the empty corners too.
            let (lo, hi) = outer.arc_span(y, false).map_or((b.x0, b.x1), |(l, r)| (b.x0.max(l), b.x1.min(r)));
            let (skip0, skip1) = match hole {
                Some((top, bottom, x0, x1)) if y >= top && y < bottom && x1 > x0 => (x0, x1),
                _ => inner.and_then(|i| i.arc_span(y, true)).unwrap_or((hi, hi)),
            };
            for x in (lo..hi.min(skip0)).chain(lo.max(skip1)..hi) {
                let cov_outer = outer.coverage(x, y);
                if cov_outer <= 0.0 {
                    continue;
                }
                let cov_inner = inner.map(|i| i.coverage(x, y)).unwrap_or(0.0);
                let cov = (cov_outer - cov_inner).clamp(0.0, 1.0);
                if cov <= 0.001 {
                    continue;
                }
                let px = x as f32 + 0.5;
                let side = if py < dr.y + wt && wt > 0.0 {
                    if wl > 0.0 && px < dr.x + wl && (px - dr.x) / wl < (py - dr.y) / wt {
                        3
                    } else if wr > 0.0 && px >= dr.right() - wr && (dr.right() - px) / wr < (py - dr.y) / wt {
                        1
                    } else {
                        0
                    }
                } else if py >= dr.bottom() - wb && wb > 0.0 {
                    // Pixel centres exactly on a bottom corner's diagonal
                    // belong to the side border (as in reference renderings).
                    if wl > 0.0 && px < dr.x + wl && (px - dr.x) / wl <= (dr.bottom() - py) / wb {
                        3
                    } else if wr > 0.0 && px >= dr.right() - wr && (dr.right() - px) / wr <= (dr.bottom() - py) / wb {
                        1
                    } else {
                        2
                    }
                } else if px < dr.x + wl {
                    3
                } else if px >= dr.right() - wr {
                    1
                } else if wl > 0.0 && px - dr.x < dr.right() - px {
                    3
                } else if wr > 0.0 {
                    1
                } else if wt > 0.0 && py - dr.y < dr.bottom() - py {
                    0
                } else {
                    2
                };
                let color = colors[side];
                let mut alpha = (color.a as f32 * cov + 0.5) as u32;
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

    // ---------------------------------------------------------------- shadows

    /// CSS box-shadow: a rounded rect (border box) with offset, gaussian
    /// blur (sigma = blur / 2), spread and color; `inset` draws the shadow
    /// inside the box instead. The box itself is not painted.
    pub fn draw_box_shadow(&mut self, rect: Rect, radii: Radii, offset: (f32, f32), blur: f32, spread: f32, color: Color, inset: bool) {
        // An empty box still casts an outer shadow that its spread gives size.
        if color.a == 0 || (inset && rect.is_empty()) {
            return;
        }
        let m = self.transform();
        let sf = scale_factor(&m);
        let (dr, dradii, off, blur, spread) = if is_identity(&m) || is_axis_aligned(&m) {
            (transform_rect_aligned(&m, rect), scale_radii(radii, m[0], m[3]), (offset.0 * m[0], offset.1 * m[3]), blur * sf, spread * sf)
        } else {
            (transform_rect_bounds(&m, rect), scale_radii(radii, sf, sf), (offset.0 * sf, offset.1 * sf), blur * sf, spread * sf)
        };
        let radii = clamp_radii(dr, dradii);
        let sigma = (blur / 2.0).max(0.0);
        let blur_r = blur_radius_for_sigma(sigma);
        let pad = (blur_r * 3) as f32 + 1.0;
        let clipb = self.clip_bounds();
        if clipb.is_empty() {
            return;
        }
        let box_shape = RoundedBox::new(dr, radii);
        if !inset {
            // (Nothing of it shows through the box itself: a tile inside a
            // large card has no shadow to blur.)
            if box_shape.holds(clipb.tuple()) {
                return;
            }
            let srect = Rect::new(dr.x + off.0 - spread, dr.y + off.1 - spread, (dr.w + 2.0 * spread).max(0.0), (dr.h + 2.0 * spread).max(0.0));
            if srect.is_empty() {
                return;
            }
            let sradii = crate::path::outset_radii(dr, radii, spread);
            let shadow_shape = RoundedBox::new(srect, sradii);
            // Region: shadow rect padded by the blur, limited to clip ± pad.
            let region = Rect::new(srect.x - pad, srect.y - pad, srect.w + 2.0 * pad, srect.h + 2.0 * pad);
            let limit = Rect::new(clipb.x0 as f32 - pad, clipb.y0 as f32 - pad, (clipb.x1 - clipb.x0) as f32 + 2.0 * pad, (clipb.y1 - clipb.y0) as f32 + 2.0 * pad);
            let region = region.intersect(&limit);
            if region.is_empty() {
                return;
            }
            // The blurred mask depends only on this geometry (exact bits) and
            // the part it covers: a box repainted in place reuses it instead
            // of blurring again.
            let mut key: Vec<u32> = Vec::with_capacity(25);
            for v in [srect.x, srect.y, srect.w, srect.h, dr.x, dr.y, dr.w, dr.h] {
                key.push(v.to_bits());
            }
            for (h, v) in sradii.iter().chain(radii.iter()) {
                key.push(h.to_bits());
                key.push(v.to_bits());
            }
            key.push(blur_r as u32);
            let mask = shadow_mask_cached(key, clipb, || {
                let mut mask = shape_mask(&shadow_shape, region);
                box_blur(&mut mask.data, mask.width as usize, mask.height as usize, blur_r, 3);
                // Knock out the element's own border box.
                knock_out_edge(&mut mask, &box_shape);
                mask
            });
            self.fill_mask(&mask, &Shader::Solid(color));
        } else {
            let region = dr;
            let limit = Rect::new(clipb.x0 as f32 - pad, clipb.y0 as f32 - pad, (clipb.x1 - clipb.x0) as f32 + 2.0 * pad, (clipb.y1 - clipb.y0) as f32 + 2.0 * pad);
            let region = region.intersect(&limit);
            if region.is_empty() {
                return;
            }
            // Mask = 1 - coverage(inner box), computed over a padded area so
            // the blur has room, then clipped to the box.
            let padded = Rect::new(region.x - pad, region.y - pad, region.w + 2.0 * pad, region.h + 2.0 * pad);
            let irect = Rect::new(dr.x + off.0 + spread, dr.y + off.1 + spread, (dr.w - 2.0 * spread).max(0.0), (dr.h - 2.0 * spread).max(0.0));
            // A negative spread grows the hole: its corners follow the
            // outset rule, so sharp ones stay sharp.
            let iradii = if spread < 0.0 {
                crate::path::outset_radii(dr, radii, -spread)
            } else {
                radii.map(|(h, v)| ((h - spread).max(0.0), (v - spread).max(0.0)))
            };
            let inner_shape = if irect.is_empty() { None } else { Some(RoundedBox::new(irect, iradii)) };
            // (Kept as the outer ones are; one word more tells them apart.)
            let mut key: Vec<u32> = Vec::with_capacity(26);
            for v in [irect.x, irect.y, irect.w, irect.h, dr.x, dr.y, dr.w, dr.h] {
                key.push(v.to_bits());
            }
            for (h, v) in iradii.iter().chain(radii.iter()) {
                key.push(h.to_bits());
                key.push(v.to_bits());
            }
            key.extend([blur_r as u32, 1]);
            let mask = shadow_mask_cached(key, clipb, || {
                let mut mask = match &inner_shape {
                    Some(s) => shape_mask(s, padded),
                    None => Mask { x0: padded.x.floor() as i32, y0: padded.y.floor() as i32, width: padded.w.ceil() as u32, height: padded.h.ceil() as u32, data: vec![0; (padded.w.ceil() * padded.h.ceil()) as usize] },
                };
                for v in &mut mask.data {
                    *v = 255 - *v;
                }
                box_blur(&mut mask.data, mask.width as usize, mask.height as usize, blur_r, 3);
                // Keep only inside the box.
                for y in 0..mask.height as i32 {
                    let (a, b) = box_shape.solid_span(mask.y0 + y).unwrap_or((mask.x0, mask.x0));
                    for x in 0..mask.width as i32 {
                        let i = y as usize * mask.width as usize + x as usize;
                        if mask.data[i] == 0 || (a..b).contains(&(mask.x0 + x)) {
                            continue;
                        }
                        let c = box_shape.coverage(mask.x0 + x, mask.y0 + y);
                        mask.data[i] = (mask.data[i] as f32 * c + 0.5) as u8;
                    }
                }
                mask
            });
            self.fill_mask(&mask, &Shader::Solid(color));
        }
    }

    /// Text with an optional blur (text-shadow). `blur == 0` is a plain
    /// offset draw.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_shadow(&mut self, fonts: &dyn TextRaster, font: FontId, size: f32, text: &str, x: f32, baseline_y: f32, letter_spacing: f32, color: Color, blur: f32) {
        if blur <= 0.5 {
            self.draw_text_ext(fonts, font, size, text, x, baseline_y, color, letter_spacing, false, false);
            return;
        }
        let m = self.transform();
        let sf = scale_factor(&m);
        let origin = transform_point(&m, Point::new(x, baseline_y));
        let dsize = size * sf;
        let glyphs = fonts.shape(font, dsize, text, letter_spacing * sf);
        let sigma = blur * sf / 2.0;
        let blur_r = blur_radius_for_sigma(sigma);
        let pad = (blur_r * 3) as i32 + 1;
        // Bounds of the text run.
        let metrics = fonts.metrics(font, dsize);
        let width = glyphs.last().map(|g| g.x + g.advance).unwrap_or(0.0);
        let x0 = origin.x.floor() as i32 - pad;
        let y0 = (origin.y - metrics.ascent).floor() as i32 - pad - 2;
        let x1 = (origin.x + width).ceil() as i32 + pad + 2;
        let y1 = (origin.y + metrics.descent).ceil() as i32 + pad + 2;
        let clipb = self.clip_bounds();
        let x0 = x0.max(clipb.x0 - pad);
        let y0 = y0.max(clipb.y0 - pad);
        let x1 = x1.min(clipb.x1 + pad);
        let y1 = y1.min(clipb.y1 + pad);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let w = (x1 - x0) as usize;
        let h = (y1 - y0) as usize;
        let mut mask = Mask { x0, y0, width: w as u32, height: h as u32, data: vec![0; w * h] };
        let baseline = snap_baseline(origin.y);
        for g in &glyphs {
            if g.glyph == ZERO_WIDTH_GLYPH {
                continue;
            }
            let bm = fonts.rasterize(g.font, g.glyph, dsize);
            if bm.is_empty() {
                continue;
            }
            let gx = (origin.x as f64 + (g.x + g.dx) as f64 + 0.5).floor() as i32 + bm.left;
            let gy = baseline - (g.dy.round() as i32) - bm.top;
            for by in 0..bm.height as i32 {
                let my = gy + by - y0;
                if my < 0 || my >= h as i32 {
                    continue;
                }
                for bx in 0..bm.width as i32 {
                    let mx = gx + bx - x0;
                    if mx < 0 || mx >= w as i32 {
                        continue;
                    }
                    let c = bm.coverage[(by * bm.width as i32 + bx) as usize];
                    let i = my as usize * w + mx as usize;
                    mask.data[i] = mask.data[i].max(c);
                }
            }
        }
        box_blur(&mut mask.data, w, h, blur_r, 3);
        self.fill_mask(&mask, &Shader::Solid(color));
    }

    /// Stroke the outlines of the same shaped runs used by draw_text_ext.
    /// The glyphs stay in local coordinates so the outline scales with text.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_text_ext(
        &mut self, fonts: &dyn TextRaster, font: FontId, size: f32, text: &str,
        x: f32, baseline: f32, color: Color, width: f32, spacing: f32,
        small_caps: bool, oblique: bool,
    ) {
        if color.a == 0 || !width.is_finite() || width <= 0.0 || size <= 0.0 { return; }
        if oblique {
            let shear = (12.0f32).to_radians().tan();
            self.push_transform([1.0, 0.0, -shear, 1.0, baseline * shear, 0.0]);
        }
        let style = StrokeStyle { width, ..Default::default() };
        let paint = Paint::Solid(color);
        let clip = transform_rect_bounds(&invert(&self.transform()), self.clip().inset(-1.0, -1.0, -1.0, -1.0));
        let pad = width * style.miter_limit / 2.0;
        let clip = clip.inset(-pad, -pad, -pad, -pad);
        let mut pen = x;
        let mut run = |text: &str, size| {
            let glyphs = fonts.shape(font, size, text, spacing);
            crate::raster_fonts::glyph_paths(fonts, &glyphs, size, Point::new(pen, baseline), Some(clip), |path| {
                self.stroke_path(path, &style, &paint);
            });
            pen += glyphs.last().map_or(0.0, |g| g.x + g.advance);
        };
        if small_caps {
            for (s, scale) in text_runs(text, true) { run(&s, size * scale); }
        } else {
            run(text, size);
        }
        if oblique { self.pop_transform(); }
    }

    /// Like `draw_text` but with letter spacing, small-caps synthesis
    /// (lowercase letters drawn as scaled capitals) and synthetic oblique
    /// (sheared glyphs) for faces lacking italic. Returns the advance in
    /// user units.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_ext(&mut self, fonts: &dyn TextRaster, font: FontId, size: f32, text: &str, x: f32, baseline_y: f32, color: Color, letter_spacing: f32, small_caps: bool, oblique: bool) -> f32 {
        if text.is_empty() || size <= 0.0 {
            return 0.0;
        }
        let m = self.transform();
        // (A non-uniform scale, e.g. a squeezed combined-upright run, takes
        // the general path: glyph bitmaps are mapped by the full matrix.)
        let aligned = (is_identity(&m) || is_axis_aligned(&m)) && (m[0] - m[3]).abs() <= 1e-4 * m[3].abs().max(1.0);
        let sf = if aligned { m[3] } else { scale_factor(&m) };
        let dsize = size * sf;
        let origin = transform_point(&m, Point::new(x, baseline_y));
        let so = transform_point(&self.surface_transform(), Point::new(x, baseline_y));
        let mut pen = 0.0f32; // device-space advance along the baseline

        // Split the text into runs with their own size (small caps).
        let runs = text_runs(text, small_caps);
        let shear = if oblique { (12.0f32).to_radians().tan() } else { 0.0 };
        // Rotation part of the transform (device units per device unit),
        // normalised so that glyph bitmaps rendered at `dsize` map 1:1.
        let rot: Matrix = if aligned { IDENTITY } else { [m[0] / sf, m[1] / sf, m[2] / sf, m[3] / sf, 0.0, 0.0] };
        for (run, scale) in &runs {
            let rsize = dsize * scale;
            let glyphs = fonts.shape(font, rsize, run, letter_spacing * sf);
            for g in &glyphs {
                if g.glyph != ZERO_WIDTH_GLYPH {
                    if aligned && shear == 0.0 {
                        if let Some(cg) = fonts.color_glyph(g.font, g.glyph, rsize) {
                            // Emoji: draw the color image in device space.
                            let gx = origin.x + pen + g.x + g.dx;
                            let r = Rect::new(gx + cg.left, origin.y - g.dy - cg.top, cg.width, cg.height);
                            self.transforms.push(IDENTITY);
                            self.surface.push([1.0, 0.0, 0.0, 1.0, self.origin.0 as f32, self.origin.1 as f32]);
                            self.draw_image(&cg.image, r, color.a as f32 / 255.0);
                            self.transforms.pop();
                            self.surface.pop();
                            continue;
                        }
                    }
                    if aligned {
                        // Positions are worked out on the surface, exactly as
                        // for the whole surface, and then moved to this
                        // canvas by whole pixels: a tile picks the same cell
                        // and quarter-pixel bucket as the whole paint.
                        let (ox, oy) = self.origin;
                        let gx = so.x + pen + g.x + g.dx;
                        let frac = gx.fract();
                        let quarter = ((frac * 4.0).round() as u8) % 4;
                        let bm = fonts.rasterize_subpixel(g.font, g.glyph, rsize, quarter);
                        if !bm.is_empty() {
                            let base_x = gx.floor() as i32 + bm.left;
                            let base_y = snap_baseline(so.y - g.dy) - bm.top;
                            if shear == 0.0 {
                                self.draw_glyph(&bm, base_x - ox, base_y - oy, color);
                            } else {
                                // Shear around the baseline: x += (baseline - y) * shear
                                let mm = [1.0, 0.0, -shear, 1.0, base_x as f32 + shear * (snap_baseline(so.y) as f32 - base_y as f32), base_y as f32];
                                self.blit_mask_affine(&bm.coverage, bm.width, bm.height, &mm, color);
                            }
                        }
                    } else {
                        // Rotated or skewed: the device grid is not the
                        // glyph's, so no grid fitting.
                        let bm = fonts.rasterize_unhinted(g.font, g.glyph, rsize);
                        if !bm.is_empty() {
                            // Glyph origin on the baseline in device space.
                            let along = Point::new(pen + g.x + g.dx, 0.0);
                            // On a 1/64 px grid: equal positions computed
                            // through different matrices draw the same.
                            let q = |v: f32| (v * 64.0).round() / 64.0;
                            let o = Point::new(q(so.x + rot[0] * along.x), q(so.y + rot[1] * along.x));
                            let local = [1.0, 0.0, -shear, 1.0, bm.left as f32 + shear * bm.top as f32, -(bm.top as f32)];
                            let mm = multiply(&[rot[0], rot[1], rot[2], rot[3], o.x, o.y], &local);
                            self.blit_mask_affine(&bm.coverage, bm.width, bm.height, &mm, color);
                        }
                    }
                }
            }
            pen += glyphs.last().map(|g| g.x + g.advance).unwrap_or(0.0);
        }
        pen / sf.max(1e-6)
    }

    /// Blit an 8-bit coverage mask through an affine matrix that maps mask
    /// pixel coordinates to coordinates on the surface this canvas is a part
    /// of (bilinear resampling); the canvas' own pixels are the surface's
    /// shifted by `origin`, so a tile samples the very positions the whole
    /// surface does.
    pub(crate) fn blit_mask_affine(&mut self, cov: &[u8], w: u32, h: u32, m: &Matrix, color: Color) {
        if w == 0 || h == 0 || color.a == 0 {
            return;
        }
        let (ox, oy) = (self.origin.0 as f32, self.origin.1 as f32);
        let dev = transform_rect_bounds(m, Rect::new(0.0, 0.0, w as f32, h as f32));
        let b = self.bounds(&Rect::new(dev.x - ox - 1.0, dev.y - oy - 1.0, dev.w + 2.0, dev.h + 2.0));
        if b.is_empty() {
            return;
        }
        let inv = invert(m);
        let mask = self.current_mask();
        let cw = self.width as usize;
        let a = color.a as u32;
        for py in b.y0..b.y1 {
            let drow = py as usize * cw;
            for px in b.x0..b.x1 {
                let p = transform_point(&inv, Point::new((px as f32 + ox) + 0.5, (py as f32 + oy) + 0.5));
                let c = sample_mask_bilinear(cov, w, h, p.x - 0.5, p.y - 0.5);
                if c == 0 {
                    continue;
                }
                let mut alpha = (c * a + 127) / 255;
                if let Some(mk) = &mask {
                    alpha = (alpha * mk.get(px, py) as u32 + 127) / 255;
                }
                if alpha > 0 {
                    let idx = drow + px as usize;
                    self.data[idx] = blend(self.data[idx], color, alpha);
                }
            }
        }
    }

    // ----------------------------------------------------------------- images

    /// Draw the `src` sub-rectangle of an image into `dest` (user space),
    /// honoring the current transform, clip and opacity.
    pub fn draw_image_region(&mut self, image: &Image, src: Rect, dest: Rect, opacity: f32) {
        if dest.is_empty() || src.is_empty() || image.width == 0 || image.height == 0 || opacity <= 0.0 {
            return;
        }
        let op = opacity.clamp(0.0, 1.0);
        let m = self.transform();
        let mask = self.current_mask();
        let w = self.width as usize;
        if is_identity(&m) || is_axis_aligned(&m) {
            let d = transform_rect_aligned(&m, dest);
            let b = self.bounds(&d);
            if b.is_empty() {
                return;
            }
            let sx = src.w / d.w;
            let sy = src.h / d.h;
            // Unscaled at whole-pixel offsets (a canvas or image shown at its
            // own size): every device pixel is exactly one source pixel, so
            // sampling (bilinear or nearest, at the pixel centre) returns it
            // unchanged and the coverage is 1. Copy it directly: same result.
            let whole = |v: f32| v == v.trunc();
            let inside = src.x >= 0.0 && src.y >= 0.0 && src.right() <= image.width as f32 && src.bottom() <= image.height as f32;
            if inside && sx == 1.0 && sy == 1.0 && whole(d.x) && whole(d.y) && whole(src.x) && whole(src.y) {
                let px_data = image.pixels();
                let iw = image.width as i64;
                let (ox, oy) = (src.x as i64 - d.x as i64, src.y as i64 - d.y as i64);
                if mask.is_none() && op >= 1.0 {
                    // Fully opaque copy (a frame's raster): row slices,
                    // opaque pixels stored as they are.
                    let n = (b.x1 - b.x0) as usize;
                    for py in b.y0..b.y1 {
                        let d0 = py as usize * w + b.x0 as usize;
                        let s0 = (((py as i64 + oy) * iw + b.x0 as i64 + ox) * 4) as usize;
                        let src_row = &px_data[s0..s0 + n * 4];
                        for (dp, sp) in self.data[d0..d0 + n].iter_mut().zip(src_row.chunks_exact(4)) {
                            match sp[3] {
                                255 => *dp = ((sp[0] as u32) << 16) | ((sp[1] as u32) << 8) | sp[2] as u32,
                                0 => {}
                                a => *dp = blend_image(*dp, [sp[0] as f32, sp[1] as f32, sp[2] as f32], a as u32),
                            }
                        }
                    }
                    return;
                }
                for py in b.y0..b.y1 {
                    let drow = py as usize * w;
                    let srow = (py as i64 + oy) * iw;
                    for px in b.x0..b.x1 {
                        let i = ((srow + px as i64 + ox) * 4) as usize;
                        let a = px_data[i + 3];
                        if a == 0 {
                            continue;
                        }
                        let mut alpha = (a as f32 * op + 0.5) as u32;
                        if let Some(mk) = &mask {
                            alpha = (alpha * mk.get(px, py) as u32 + 127) / 255;
                        }
                        if alpha == 0 {
                            continue;
                        }
                        let idx = drow + px as usize;
                        self.data[idx] = blend_image(self.data[idx], [px_data[i] as f32, px_data[i + 1] as f32, px_data[i + 2] as f32], alpha);
                    }
                }
                return;
            }
            // Decoded YUV video is opaque. Filter its rows and columns separately
            // for whole device-pixel edges, including object-fit source crops.
            if image.video_frame && self.image_smoothing && op == 1.0 && !self.clip_is_shaped()
                && inside
                && whole(d.x) && whole(d.y) && whole(d.w) && whole(d.h) && sx <= 4.0 && sy <= 4.0
            {
                crate::video_scale::paint(self, image.pixels(), image.width as usize, image.height as usize, src, d, b);
                return;
            }
            if self.fast_image_scaling && self.image_smoothing && sx <= 3.0 && sy <= 3.0 && !image.video_frame {
                self.draw_bilinear_fixed(image.into(), src, d, b, op, mask.as_deref());
                return;
            }
            self.draw_sampled_image(image.into(), src, d, b, self.image_smoothing, op, mask.as_deref(), true);
            return;
        }
        // General transform: inverse-map each device pixel.
        let dev = transform_rect_bounds(&m, dest);
        let b = self.bounds(&dev);
        if b.is_empty() {
            return;
        }
        let inv = invert(&m);
        let sx = src.w / dest.w;
        let sy = src.h / dest.h;
        // A flip or quarter turn at unit scale maps device pixel centres
        // onto source pixel centres: one sample per pixel copies exactly.
        let unit = |v: f32| (v.abs() - 1.0).abs() < 1e-4;
        let quarter_turn = ((m[1].abs() < 1e-6 && m[2].abs() < 1e-6 && unit(m[0]) && unit(m[3])) || (m[0].abs() < 1e-6 && m[3].abs() < 1e-6 && unit(m[1]) && unit(m[2])))
            && (sx - 1.0).abs() < 1e-4 && (sy - 1.0).abs() < 1e-4;
        const CENTRE: [(f32, f32); 1] = [(0.5, 0.5)];
        const GRID: [(f32, f32); 4] = [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)];
        let samples: &[(f32, f32)] = if quarter_turn { &CENTRE } else { &GRID };
        for py in b.y0..b.y1 {
            let drow = py as usize * w;
            for px in b.x0..b.x1 {
                // 2×2 supersampling for edge anti-aliasing.
                let mut acc = [0.0f32; 4];
                let mut hits = 0;
                for &(ox, oy) in samples {
                    let p = transform_point(&inv, Point::new(px as f32 + ox, py as f32 + oy));
                    if !dest.contains(p.x, p.y) {
                        continue;
                    }
                    let u = src.x + (p.x - dest.x) * sx;
                    let v = src.y + (p.y - dest.y) * sy;
                    let s = if self.image_smoothing {
                        crate::canvas::sample_bilinear(image.into(), clamp_center(u, src.x, src.right()) - 0.5, clamp_center(v, src.y, src.bottom()) - 0.5)
                    } else {
                        crate::canvas::sample_nearest(image.into(), u, v)
                    };
                    for i in 0..3 {
                        acc[i] += s[i] * s[3];
                    }
                    acc[3] += s[3];
                    hits += 1;
                }
                if hits == 0 || acc[3] <= 0.0 {
                    continue;
                }
                let r = acc[0] / acc[3];
                let g = acc[1] / acc[3];
                let bl = acc[2] / acc[3];
                let a = acc[3] / samples.len() as f32;
                let mut alpha = (a * op + 0.5) as u32;
                if let Some(mk) = &mask {
                    alpha = (alpha * mk.get(px, py) as u32 + 127) / 255;
                }
                if alpha == 0 {
                    continue;
                }
                let idx = drow + px as usize;
                self.data[idx] = blend_image(self.data[idx], [r, g, bl], alpha);
            }
        }
    }

    /// A modest smooth downscale (box filter of at most 4x4 source pixels per
    /// device pixel) as two passes: each source row is filtered horizontally once
    /// (opaque rows skip the alpha weighting), then the rows are combined
    /// vertically. The same taps, weights and rounding as the per-pixel sampler
    /// (`sample_prepared_box`); only the order of the float sums differs.
    /// Returns false (nothing drawn) when a row or column footprint is wider
    /// than the prepared taps allow: the caller uses the general path.
    fn draw_box_separable(&mut self, image: crate::canvas::Samples<'_>, src: Rect, d: Rect, b: Bounds, op: f32, mask: Option<&Mask>) -> bool {
        use crate::canvas::{span_coverage, BoxTaps};
        let (sx, sy) = (src.w / d.w, src.h / d.h);
        let (width, height) = ((b.x1 - b.x0) as usize, (b.y1 - b.y0) as usize);
        if width == 0 || height == 0 || width > 16_384 {
            return false;
        }
        let mut cols: Vec<BoxTaps> = Vec::new();
        if cols.try_reserve_exact(width).is_err() {
            return false;
        }
        for px in b.x0..b.x1 {
            let u0 = src.x + (px as f32 - d.x) * sx;
            let u1 = src.x + (px as f32 + 1.0 - d.x) * sx;
            match BoxTaps::new(u0.max(src.x), u1.min(src.right()), image.width) {
                Some(t) => cols.push(t),
                None => return false,
            }
        }
        let mut rows: Vec<BoxTaps> = Vec::with_capacity(height);
        for py in b.y0..b.y1 {
            let v0 = src.y + (py as f32 - d.y) * sy;
            let v1 = src.y + (py as f32 + 1.0 - d.y) * sy;
            match BoxTaps::new(v0.max(src.y), v1.min(src.bottom()), image.height) {
                Some(t) => rows.push(t),
                None => return false,
            }
        }
        let col_weight: Vec<f32> = cols.iter().map(|c| c.weights[..c.count].iter().sum()).collect();
        let col_inv: Vec<f32> = col_weight.iter().map(|w| if *w > 0.0 { 1.0 / *w } else { 0.0 }).collect();
        let col_cover: Vec<f32> = (0..width).map(|i| span_coverage((b.x0 + i as i32) as f32, d.x, d.right())).collect();
        let iw = image.width as usize;
        let px = image.pixels;
        // Source rows filtered horizontally, most recent few kept (rows are asked for in order).
        // An opaque row keeps plain weighted sums (alpha 255 everywhere); others premultiplied ones.
        struct Hrow { y: usize, opaque: bool, v: Vec<[f32; 4]>, flat: Vec<f32> }
        let mut cache: Vec<Hrow> = Vec::with_capacity(8);
        let filter_row = |y: usize, recycled: Option<Hrow>| -> Hrow {
            let row = &px[y * iw * 4..(y + 1) * iw * 4];
            let first = cols[0].first;
            let last = cols.last().map_or(0, |c| c.first + c.count);
            let opaque = row[first * 4..last * 4].chunks_exact(4).all(|p| p[3] == 255);
            let (mut v, mut flat) = recycled.map_or((Vec::new(), Vec::new()), |h| (h.v, h.flat));
            v.clear();
            flat.clear();
            if opaque {
                flat.resize(3 * width, 0.0f32);
                let (fr, rest) = flat.split_at_mut(width);
                let (fg, fb) = rest.split_at_mut(width);
                for (i, c) in cols.iter().enumerate() {
                    let (mut r, mut g, mut bl) = (0.0f32, 0.0f32, 0.0f32);
                    for (p, &w) in row[c.first * 4..(c.first + c.count) * 4].chunks_exact(4).zip(&c.weights[..c.count]) {
                        r += p[0] as f32 * w;
                        g += p[1] as f32 * w;
                        bl += p[2] as f32 * w;
                    }
                    fr[i] = r;
                    fg[i] = g;
                    fb[i] = bl;
                }
            } else {
                v.reserve_exact(width);
                for c in &cols {
                    let mut acc = [0.0f32; 4];
                    for (p, &w) in row[c.first * 4..(c.first + c.count) * 4].chunks_exact(4).zip(&c.weights[..c.count]) {
                        let alpha = p[3] as f32 * w;
                        acc[0] += p[0] as f32 * alpha;
                        acc[1] += p[1] as f32 * alpha;
                        acc[2] += p[2] as f32 * alpha;
                        acc[3] += alpha;
                    }
                    v.push(acc);
                }
            }
            Hrow { y, opaque, v, flat }
        };
        let dw = self.width as usize;
        let mut used: Vec<usize> = Vec::with_capacity(4);
        let (mut acc_r, mut acc_g, mut acc_b): (Vec<f32>, Vec<f32>, Vec<f32>) = (Vec::new(), Vec::new(), Vec::new());
        // Columns where the destination pixel is fully covered (and the weights are positive).
        let full = |i: usize| col_cover[i] >= 1.0 && col_weight[i] > 0.0;
        let lo = (0..width).position(full).unwrap_or(width);
        let hi = (0..width).rposition(full).map_or(lo, |k| k + 1);
        // The vector loop is only taken when every column inside is fully covered and has weight.
        let interior = if (lo..hi.max(lo)).all(full) { (lo, hi.max(lo)) } else { (0, 0) };
        for (r, py) in (b.y0..b.y1).enumerate() {
            let t = &rows[r];
            let cy = span_coverage(py as f32, d.y, d.bottom());
            used.clear();
            for j in 0..t.count {
                let y = t.first + j;
                let at = match cache.iter().position(|e| e.y == y) {
                    Some(at) => at,
                    None => {
                        if cache.len() < 8 {
                            cache.push(filter_row(y, None));
                            cache.len() - 1
                        } else {
                            // The oldest row that this output row does not use (at most 4 are in use).
                            let at = (0..cache.len()).filter(|k| !used.contains(k)).min_by_key(|&k| cache[k].y).expect("a row to evict");
                            debug_assert!(!used.contains(&at));
                            let old = std::mem::replace(&mut cache[at], Hrow { y, opaque: false, v: Vec::new(), flat: Vec::new() });
                            cache[at] = filter_row(y, Some(old));
                            at
                        }
                    }
                };
                used.push(at);
            }
            let wy = &t.weights[..t.count];
            let wy_sum: f32 = wy.iter().sum();
            let wy_inv = if wy_sum > 0.0 { 1.0 / wy_sum } else { 0.0 };
            let drow = py as usize * dw;
            let all_opaque = used.iter().all(|&k| cache[k].opaque);
            if all_opaque {
                // Every source pixel is opaque: alpha is 255 up to the edge coverage. The rows are
                // combined as three flat arrays (vector-friendly), then packed.
                acc_r.clear(); acc_r.resize(width, 0.0);
                acc_g.clear(); acc_g.resize(width, 0.0);
                acc_b.clear(); acc_b.resize(width, 0.0);
                for (&k, &w) in used.iter().zip(wy) {
                    let (fr, rest) = cache[k].flat.split_at(width);
                    let (fg, fb) = rest.split_at(width);
                    for (o, v) in acc_r.iter_mut().zip(fr) { *o += *v * w; }
                    for (o, v) in acc_g.iter_mut().zip(fg) { *o += *v * w; }
                    for (o, v) in acc_b.iter_mut().zip(fb) { *o += *v * w; }
                }
                let out = &mut self.data[drow + b.x0 as usize..drow + b.x0 as usize + width];
                if op >= 1.0 && cy >= 1.0 && wy_sum > 0.0 && mask.is_none() {
                    let (lo, hi) = interior;
                    for i in lo..hi {
                        let inv = col_inv[i] * wy_inv;
                        let r = (acc_r[i] * inv).round().clamp(0.0, 255.0) as u32;
                        debug_assert!(col_weight[i] > 0.0);
                        let g = (acc_g[i] * inv).round().clamp(0.0, 255.0) as u32;
                        let bl = (acc_b[i] * inv).round().clamp(0.0, 255.0) as u32;
                        out[i] = (r << 16) | (g << 8) | bl;
                    }
                    for i in (0..lo).chain(hi..width) {
                        let alpha = (255.0 * op * col_cover[i] * cy + 0.5) as u32;
                        if alpha == 0 || col_weight[i] <= 0.0 { continue; }
                        let inv = col_inv[i] * wy_inv;
                        out[i] = blend_image(out[i], [acc_r[i] * inv, acc_g[i] * inv, acc_b[i] * inv], alpha);
                    }
                } else {
                    for i in 0..width {
                        let mut alpha = (255.0 * op * col_cover[i] * cy + 0.5) as u32;
                        if let Some(mk) = mask { alpha = (alpha * mk.get(b.x0 + i as i32, py) as u32 + 127) / 255; }
                        if alpha == 0 || col_weight[i] <= 0.0 || wy_sum <= 0.0 { continue; }
                        let inv = col_inv[i] * wy_inv;
                        out[i] = blend_image(out[i], [acc_r[i] * inv, acc_g[i] * inv, acc_b[i] * inv], alpha);
                    }
                }
                continue;
            }
            for i in 0..width {
                let mut acc = [0.0f32; 4];
                for (&k, &w) in used.iter().zip(wy) {
                    let h = &cache[k];
                    if h.opaque {
                        // (An opaque row keeps its sums as three flat arrays.)
                        let w = w * 255.0;
                        acc[0] += h.flat[i] * w;
                        acc[1] += h.flat[width + i] * w;
                        acc[2] += h.flat[2 * width + i] * w;
                        acc[3] += col_weight[i] * w;
                    } else {
                        let v = &h.v[i];
                        acc[0] += v[0] * w;
                        acc[1] += v[1] * w;
                        acc[2] += v[2] * w;
                        acc[3] += v[3] * w;
                    }
                }
                let total = col_weight[i] * wy_sum;
                let a = acc[3];
                if total <= 0.0 || a <= 0.0 {
                    continue;
                }
                let mut alpha = ((a / total) * op * col_cover[i] * cy + 0.5) as u32;
                if let Some(mk) = mask { alpha = (alpha * mk.get(b.x0 + i as i32, py) as u32 + 127) / 255; }
                if alpha == 0 {
                    continue;
                }
                let idx = drow + (b.x0 as usize + i);
                let inv = 1.0 / a;
                self.data[idx] = blend_image(self.data[idx], [acc[0] * inv, acc[1] * inv, acc[2] * inv], alpha);
            }
        }
        true
    }

    /// Smooth scaling by fixed-point bilinear sampling at the pixel centres (about 1/3 of the cost
    /// of the box filter at a mild downscale; slightly sharper or more aliased). Taps over
    /// partly transparent pixels use the general bilinear sampler.
    fn draw_bilinear_fixed(&mut self, image: crate::canvas::Samples<'_>, src: Rect, d: Rect, b: Bounds, op: f32, mask: Option<&Mask>) {
        use crate::canvas::span_coverage;
        FAST_BILINEAR_DRAWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (sx, sy) = (src.w / d.w, src.h / d.h);
        let (width, height) = ((b.x1 - b.x0) as usize, (b.y1 - b.y0) as usize);
        let (iw, ih) = (image.width as usize, image.height as usize);
        if width == 0 || height == 0 || iw == 0 || ih == 0 {
            return;
        }
        struct Tap { i0: usize, i1: usize, f: u32 }
        // Taps stay inside the source rect (an atlas cell or sprite must not pick up its neighbour).
        let tap = |centre: f32, lo: f32, hi: f32, limit: usize| -> Tap {
            let c = clamp_center(centre, lo, hi) - 0.5;
            let f0 = c.floor();
            let first = (lo.floor().max(0.0) as usize).min(limit - 1);
            let last = ((hi.ceil().max(1.0) as usize).min(limit)).saturating_sub(1).max(first);
            let i0 = (f0.max(0.0) as usize).clamp(first, last);
            let i1 = ((f0 + 1.0).max(0.0) as usize).clamp(first, last);
            Tap { i0, i1, f: (((c - f0).clamp(0.0, 1.0)) * 256.0 + 0.5) as u32 }
        };
        let cols: Vec<Tap> = (b.x0..b.x1).map(|px| tap(src.x + (px as f32 + 0.5 - d.x) * sx, src.x, src.right(), iw)).collect();
        let cover_x: Vec<f32> = (b.x0..b.x1).map(|px| span_coverage(px as f32, d.x, d.right())).collect();
        let pixels = image.pixels;
        let dw = self.width as usize;
        for py in b.y0..b.y1 {
            let ty = tap(src.y + (py as f32 + 0.5 - d.y) * sy, src.y, src.bottom(), ih);
            let cy = span_coverage(py as f32, d.y, d.bottom());
            let (r0, r1) = (&pixels[ty.i0 * iw * 4..(ty.i0 + 1) * iw * 4], &pixels[ty.i1 * iw * 4..(ty.i1 + 1) * iw * 4]);
            let (wy1, wy0) = (ty.f, 256 - ty.f);
            let drow = py as usize * dw + b.x0 as usize;
            for (i, tx) in cols.iter().enumerate() {
                let (a, bb, c, e) = (&r0[tx.i0 * 4..tx.i0 * 4 + 4], &r0[tx.i1 * 4..tx.i1 * 4 + 4], &r1[tx.i0 * 4..tx.i0 * 4 + 4], &r1[tx.i1 * 4..tx.i1 * 4 + 4]);
                let (wx1, wx0) = (tx.f, 256 - tx.f);
                let idx = drow + i;
                if a[3] & bb[3] & c[3] & e[3] == 255 {
                    let (w00, w01, w10, w11) = (wx0 * wy0, wx1 * wy0, wx0 * wy1, wx1 * wy1);
                    let ch = |k: usize| (a[k] as u32 * w00 + bb[k] as u32 * w01 + c[k] as u32 * w10 + e[k] as u32 * w11 + 32768) >> 16;
                    let (r, g, bl) = (ch(0), ch(1), ch(2));
                    let mut alpha = (255.0 * op * cover_x[i] * cy + 0.5) as u32;
                    if let Some(mk) = mask { alpha = (alpha * mk.get(b.x0 + i as i32, py) as u32 + 127) / 255; }
                    if alpha >= 255 {
                        self.data[idx] = (r << 16) | (g << 8) | bl;
                    } else if alpha > 0 {
                        self.data[idx] = blend_image(self.data[idx], [r as f32, g as f32, bl as f32], alpha);
                    }
                } else {
                    // Some tap is not opaque: premultiplied fixed-point 2x2 (alpha-weighted colours).
                    let (w00, w01, w10, w11) = (wx0 * wy0, wx1 * wy0, wx0 * wy1, wx1 * wy1);
                    let wa = [a[3] as u32 * w00, bb[3] as u32 * w01, c[3] as u32 * w10, e[3] as u32 * w11];
                    let sum_a: u32 = wa.iter().sum();
                    if sum_a == 0 { continue; }
                    let ch = |k: usize| -> f32 {
                        let n = a[k] as u64 * wa[0] as u64 + bb[k] as u64 * wa[1] as u64 + c[k] as u64 * wa[2] as u64 + e[k] as u64 * wa[3] as u64;
                        ((n + sum_a as u64 / 2) / sum_a as u64) as f32
                    };
                    let al = ((sum_a + 32768) >> 16) as f32;
                    let mut alpha = (al * op * cover_x[i] * cy + 0.5) as u32;
                    if let Some(mk) = mask { alpha = (alpha * mk.get(b.x0 + i as i32, py) as u32 + 127) / 255; }
                    if alpha > 0 {
                        self.data[idx] = blend_image(self.data[idx], [ch(0), ch(1), ch(2)], alpha);
                    }
                }
            }
        }
    }

    /// [`Canvas::draw_sampled_image`] for an image of one colour and no mask: all the pixels of a
    /// row inside `d` get the same blend. (The place of a frame of another process is one, as
    /// big as the viewport, painted twice for each step of a scroll.)
    fn draw_one_color(&mut self, [r, g, bl, a]: [f32; 4], d: Rect, b: Bounds, op: f32) {
        // The columns covered whole; one at each side may not be.
        let covered = |px: i32| span_coverage(px as f32, d.x, d.right());
        let (mut x0, mut x1) = (b.x0, b.x1);
        while x0 < x1 && covered(x0) < 1.0 { x0 += 1; }
        while x1 > x0 && covered(x1 - 1) < 1.0 { x1 -= 1; }
        for py in b.y0..b.y1 {
            let cy = span_coverage(py as f32, d.y, d.bottom());
            let alpha = |cx: f32| (a * op * cx * cy + 0.5) as u32;
            let start = py as usize * self.width as usize;
            for px in (b.x0..x0).chain(x1..b.x1) {
                let dst = &mut self.data[start + px as usize];
                *dst = blend_image(*dst, [r, g, bl], alpha(covered(px)));
            }
            let row = &mut self.data[start + x0 as usize..start + x1 as usize];
            match alpha(1.0) {
                0 => {}
                whole @ 255.. => row.fill(blend_image(0, [r, g, bl], whole)),
                part => row.iter_mut().for_each(|dst| *dst = blend_image(*dst, [r, g, bl], part)),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_sampled_image(&mut self, image: crate::canvas::Samples<'_>, src: Rect, d: Rect,
        b: Bounds, smooth: bool, op: f32, mask: Option<&Mask>, reusable: bool) {
        let (sx, sy) = (src.w / d.w, src.h / d.h);
        let downscale = sx > 1.0 || sy > 1.0;
        // A column has the same source footprint on every row. Cache only the
        // clipped span of this draw, and leave tiny or wide-filter jobs alone.
        let prepare_columns = || {
            // Bound temporary storage to 512 KiB on 64-bit platforms.
            let width = (b.x1 - b.x0) as usize;
            if width > 16_384 {
                return None;
            }
            let mut columns = Vec::new();
            columns.try_reserve_exact(width).ok()?;
            for px in b.x0..b.x1 {
                let u0 = src.x + (px as f32 - d.x) * sx;
                let u1 = src.x + (px as f32 + 1.0 - d.x) * sx;
                columns.push(crate::canvas::BoxTaps::new(u0.max(src.x), u1.min(src.right()), image.width)?);
            }
            Some(columns)
        };
        // Every filter returns the colour of a single-colour image (a
        // placeholder pixel stretched over a box): sample it once.
        let uniform = uniform_color(image);
        if let Some(color) = uniform.filter(|_| mask.is_none() && image_fast_enabled()) {
            self.draw_one_color(color, d, b, op);
            return;
        }
        let columns = if uniform.is_none() && smooth && downscale && sx <= 3.0 && sy <= 3.0 && b.y1 - b.y0 >= 4 {
            prepare_columns()
        } else {
            None
        };
        let w = self.width as usize;
        // A layer is painted twice (over black and over white) with the same
        // draws: the second time, blend the samples of the first.
        // (Decoder buffers can be rewritten between draws: only images.)
        let key = if reusable && !self.clip_is_shaped() { SampleKey::new(image, src, d, b, smooth, op) } else { None };
        if let Some(tile) = key.as_ref().and_then(SampleReuse::find) {
            let mut i = 0;
            for py in b.y0..b.y1 {
                let drow = py as usize * w;
                for px in b.x0..b.x1 {
                    let p = tile[i];
                    i += 1;
                    let alpha = p & 255;
                    if alpha == 0 { continue; }
                    let idx = drow + px as usize;
                    self.data[idx] = blend_image(self.data[idx], [(p >> 24) as f32, ((p >> 16) & 255) as f32, ((p >> 8) & 255) as f32], alpha);
                }
            }
            return;
        }
        if columns.is_some() && key.is_none() && image_fast_enabled() && self.draw_box_separable(image, src, d, b, op, mask) {
            return;
        }
        let area = (b.x1 - b.x0) as usize * (b.y1 - b.y0) as usize;
        // An enlarged image reads the same two columns on every row.
        let taps: Option<Vec<crate::canvas::LineTaps>> = (uniform.is_none() && smooth && !downscale && b.x1 - b.x0 <= 16_384).then(|| {
            (b.x0..b.x1).map(|px| {
                let u0 = src.x + (px as f32 - d.x) * sx;
                let u1 = src.x + (px as f32 + 1.0 - d.x) * sx;
                crate::canvas::LineTaps::new(clamp_center((u0 + u1) * 0.5, src.x, src.right()) - 0.5, image.width)
            }).collect()
        });
        let mut record = key.as_ref().filter(|_| SampleReuse::wants(area)).map(|_| Vec::with_capacity(area));
        #[cfg(test)]
        PIXELS_SAMPLED.with(|n| n.set(n.get() + area));
        for py in b.y0..b.y1 {
            let drow = py as usize * w;
            let v0 = src.y + (py as f32 - d.y) * sy;
            let v1 = src.y + (py as f32 + 1.0 - d.y) * sy;
            let cy = span_coverage(py as f32, d.y, d.bottom());
            let prepared = columns.as_ref().and_then(|columns| {
                let row = crate::canvas::BoxTaps::new(v0.max(src.y), v1.min(src.bottom()), image.height)?;
                Some((columns, row))
            });
            let taps = taps.as_ref().map(|columns| {
                (columns, crate::canvas::LineTaps::new(clamp_center((v0 + v1) * 0.5, src.y, src.bottom()) - 0.5, image.height))
            });
            for px in b.x0..b.x1 {
                let u0 = src.x + (px as f32 - d.x) * sx;
                let u1 = src.x + (px as f32 + 1.0 - d.x) * sx;
                let [r, g, bl, a] = if let Some(color) = uniform {
                    color
                } else if !smooth {
                    crate::canvas::sample_nearest(image, (u0 + u1) * 0.5, (v0 + v1) * 0.5)
                } else if let Some((columns, row)) = &prepared {
                    crate::canvas::sample_prepared_box(image, &columns[(px - b.x0) as usize], row)
                } else if downscale {
                    crate::canvas::sample_box(image, u0.max(src.x), v0.max(src.y), u1.min(src.right()), v1.min(src.bottom()))
                } else if let Some((columns, row)) = &taps {
                    crate::canvas::sample_taps(image, &columns[(px - b.x0) as usize], row)
                } else {
                    // Filtering never reads outside the source rect.
                    crate::canvas::sample_bilinear(image, clamp_center((u0 + u1) * 0.5, src.x, src.right()) - 0.5, clamp_center((v0 + v1) * 0.5, src.y, src.bottom()) - 0.5)
                };
                let cx = span_coverage(px as f32, d.x, d.right());
                let mut alpha = (a * op * cx * cy + 0.5) as u32;
                if let Some(mk) = mask {
                    alpha = (alpha * mk.get(px, py) as u32 + 127) / 255;
                }
                if let Some(record) = record.as_mut() {
                    // The channels blend_image rounds, and the alpha.
                    let q = |c: f32| c.round().clamp(0.0, 255.0) as u32;
                    record.push(q(r) << 24 | q(g) << 16 | q(bl) << 8 | alpha.min(255));
                }
                if alpha == 0 {
                    continue;
                }
                let idx = drow + px as usize;
                self.data[idx] = blend_image(self.data[idx], [r, g, bl], alpha);
            }
        }
        if let (Some(key), Some(record)) = (key, record) {
            SampleReuse::keep(key, record);
        }
    }

    /// Composite an opaque decoder buffer in device coordinates. Unsupported
    /// geometry retains the image already rasterized in the content frame.
    pub fn composite_video(&mut self, pixels: &[u8], size: (u32, u32), src: Rect, dest: Rect, clip: Rect, pixelated: bool) -> bool {
        self.composite_video_with_background(pixels, size, src, dest, clip, pixelated, |_| {})
    }

    /// A fractional destination exposes the background through its edge
    /// pixels. Restore those pixels after validation, before drawing.
    pub fn composite_video_with_background(&mut self, pixels: &[u8], size: (u32, u32), src: Rect,
        dest: Rect, clip: Rect, pixelated: bool, restore: impl FnOnce(&mut Self)) -> bool {
        let (w, h) = (size.0 as usize, size.1 as usize);
        if w.checked_mul(h).and_then(|n| n.checked_mul(4)) != Some(pixels.len())
            || src.is_empty() || dest.is_empty() || src.x < 0.0 || src.y < 0.0
            || src.right() > w as f32 || src.bottom() > h as f32
            || ![src.x, src.y, src.w, src.h, dest.x, dest.y, dest.w, dest.h, clip.x, clip.y, clip.w, clip.h].iter().all(|n| n.is_finite())
            || self.clip_is_shaped() || !is_identity(&self.transform()) {
            return false;
        }
        let b = self.bounds(&dest.intersect(&clip));
        if b.is_empty() { return false; }
        let (sx, sy) = (src.w / dest.w, src.h / dest.h);
        if !pixelated && (sx > 4.0 || sy > 4.0) { return false; }
        // Android only: desktop keeps the exact fractional sampling.
        #[cfg(target_os = "android")]
        if [dest.x, dest.y, dest.w, dest.h].iter().any(|v| v.fract() != 0.0) && !pixelated {
            // Fast path: fill the nearest whole-pixel rectangle (at most half a
            // pixel off per edge) with the separable scaler instead of
            // sampling every pixel with fractional edge coverage.
            let (x0, y0, x1, y1) = (dest.x.round(), dest.y.round(), dest.right().round(), dest.bottom().round());
            let snapped = Rect::new(x0, y0, x1 - x0, y1 - y0);
            let b = self.bounds(&snapped.intersect(&clip));
            if crate::video_fast() && !snapped.is_empty() && !b.is_empty() && (src.w / snapped.w <= 4.0) && (src.h / snapped.h <= 4.0) {
                crate::video_scale::paint(self, pixels, w, h, src, snapped, b);
                return true;
            }
        }
        if [dest.x, dest.y, dest.w, dest.h].iter().any(|v| v.fract() != 0.0) {
            restore(self);
            self.draw_sampled_image(crate::canvas::Samples { width: size.0, height: size.1, pixels },
                src, dest, b, !pixelated, 1.0, None, false);
            return true;
        }
        let exact = sx == 1.0 && sy == 1.0 && src.x.fract() == 0.0 && src.y.fract() == 0.0;
        if pixelated || exact {
            for y in b.y0..b.y1 {
                let v = (src.y + (y as f32 + 0.5 - dest.y) * sy).floor().clamp(0.0, (h - 1) as f32) as usize;
                for x in b.x0..b.x1 {
                    let u = (src.x + (x as f32 + 0.5 - dest.x) * sx).floor().clamp(0.0, (w - 1) as f32) as usize;
                    let i = (v * w + u) * 4;
                    self.data[y as usize * self.width as usize + x as usize] =
                        u32::from_be_bytes([0, pixels[i], pixels[i + 1], pixels[i + 2]]);
                }
            }
        } else {
            crate::video_scale::paint(self, pixels, w, h, src, dest, b);
        }
        true
    }

    /// Tile an image across `area` starting at `origin` with the tile size
    /// `tile` (CSS background-repeat). `repeat_x/y` false = single tile.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_image_tiled(&mut self, image: &Image, area: Rect, origin: Point, tile: (f32, f32), repeat_x: bool, repeat_y: bool, opacity: f32) {
        if area.is_empty() || image.width == 0 || image.height == 0
            || !(tile.0.is_finite() && tile.0 > 0.0 && tile.1.is_finite() && tile.1 > 0.0)
        {
            return;
        }
        // Filter repeated subpixel tiles along the axes that are too small
        // to resolve. Painting each copy separately would blend coverage
        // against the backdrop at every seam and can exceed the tile limit.
        let (collapse_x, collapse_y) = if tile.0 < 0.5 || tile.1 < 0.5 {
            let [a, b, c, d, _, _] = self.transform();
            (repeat_x && tile.0 * a.hypot(b) < 0.5, repeat_y && tile.1 * c.hypot(d) < 0.5)
        } else {
            (false, false)
        };
        let size = (if collapse_x { 1 } else { image.width }, if collapse_y { 1 } else { image.height });
        let filtered;
        let image = if size != (image.width, image.height) {
            filtered = filter_subpixel_tile(image, size, self.image_smoothing);
            &filtered
        } else {
            image
        };
        let origin = Point::new(if collapse_x { area.x } else { origin.x }, if collapse_y { area.y } else { origin.y });
        let tile = (if collapse_x { area.w } else { tile.0 }, if collapse_y { area.h } else { tile.1 });
        let (repeat_x, repeat_y) = (repeat_x && !collapse_x, repeat_y && !collapse_y);
        let src = Rect::new(0.0, 0.0, image.width as f32, image.height as f32);
        let mut start_x = origin.x;
        let mut start_y = origin.y;
        let (mut end_x, mut end_y) = (origin.x + tile.0, origin.y + tile.1);
        if repeat_x {
            start_x = first_image_tile(start_x, area.x, tile.0);
            end_x = area.right();
        }
        if repeat_y {
            start_y = first_image_tile(start_y, area.y, tile.1);
            end_y = area.bottom();
        }
        let max_tiles = 4096;
        // Many small tiles (a 1x1 image over a large box): draw blocks of
        // tiles copied once into a larger image instead.
        let (nx, ny) = (((end_x - start_x) / tile.0).ceil().max(1.0), ((end_y - start_y) / tile.1).ceil().max(1.0));
        let block;
        let (image, src, tile) = if nx * ny > max_tiles as f32 && !image.is_animated() {
            let kx = (nx / 48.0).ceil().max(1.0) as u32;
            let ky = (ny / 48.0).ceil().max(1.0) as u32;
            let (w, h) = (image.width, image.height);
            let (bw, bh) = (w as u64 * kx as u64, h as u64 * ky as u64);
            if bw.saturating_mul(bh) <= 4 << 20 {
                let px = image.pixels();
                let (bw, bh) = (bw as u32, bh as u32);
                let mut rgba = Vec::with_capacity(bw as usize * bh as usize * 4);
                for y in 0..bh {
                    let row = &px[((y % h) * w * 4) as usize..((y % h + 1) * w * 4) as usize];
                    for _ in 0..kx {
                        rgba.extend_from_slice(row);
                    }
                }
                block = Image::new(bw, bh, rgba);
                (&block, Rect::new(0.0, 0.0, bw as f32, bh as f32), (tile.0 * kx as f32, tile.1 * ky as f32))
            } else {
                (image, src, tile)
            }
        } else {
            (image, src, tile)
        };
        if repeat_x {
            end_x = area.right();
        }
        if repeat_y {
            end_y = area.bottom();
        }
        if !repeat_x {
            end_x = start_x + tile.0;
        }
        if !repeat_y {
            end_y = start_y + tile.1;
        }
        if !(start_x < end_x && start_y < end_y) {
            return;
        }
        self.push_clip(area);
        let mut count = 0;
        let mut y = start_y;
        while y < end_y && count < max_tiles {
            let mut x = start_x;
            while x < end_x && count < max_tiles {
                let d = Rect::new(x, y, tile.0, tile.1);
                if !d.intersect(&area).is_empty() {
                    self.draw_image_region(image, src, d, opacity);
                    count += 1;
                }
                let next_x = x + tile.0;
                if next_x <= x {
                    break;
                }
                x = next_x;
            }
            let next_y = y + tile.1;
            if next_y <= y {
                break;
            }
            y = next_y;
        }
        self.pop_clip();
    }

    // ------------------------------------------------------------------ layers

    /// Begin an offscreen layer; everything drawn until `end_layer` is
    /// composited back with `opacity` (CSS `opacity` on a subtree).
    pub fn begin_layer(&mut self, bounds: Rect) {
        let m = self.transform();
        let dev = transform_rect_bounds(&m, bounds);
        let b = self.bounds(&Rect::new(dev.x - 1.0, dev.y - 1.0, dev.w + 2.0, dev.h + 2.0));
        let (x0, y0, w, h) = if b.is_empty() { (0, 0, 0, 0) } else { (b.x0, b.y0, (b.x1 - b.x0) as usize, (b.y1 - b.y0) as usize) };
        let mut saved = Vec::with_capacity(w * h);
        let cw = self.width as usize;
        for y in 0..h {
            let row = (y0 as usize + y) * cw + x0 as usize;
            saved.extend_from_slice(&self.data[row..row + w]);
        }
        self.layers.push(Layer { x0, y0, w, h, saved });
    }

    /// Device bounds (x0, y0, w, h) of the innermost open layer.
    pub fn layer_bounds(&self) -> Option<(i32, i32, usize, usize)> {
        self.layers.last().map(|l| (l.x0, l.y0, l.w, l.h))
    }

    /// End a layer, compositing each pixel with `opacity` × `alpha` (one
    /// byte per pixel of the layer bounds, CSS `mask-image`).
    pub fn end_layer_masked(&mut self, opacity: f32, alpha: &[u8]) {
        let Some(layer) = self.layers.pop() else { return };
        if alpha.len() != layer.w * layer.h {
            return;
        }
        let op = opacity.clamp(0.0, 1.0);
        let cw = self.width as usize;
        for y in 0..layer.h {
            let row = (layer.y0 as usize + y) * cw + layer.x0 as usize;
            for x in 0..layer.w {
                let drawn = self.data[row + x];
                let bg = layer.saved[y * layer.w + x];
                if drawn != bg {
                    let a = (alpha[y * layer.w + x] as f32 * op + 0.5) as u32;
                    self.data[row + x] = blend(bg, Color::from_u32(drawn), a);
                }
            }
        }
    }

    /// End a layer, compositing what it drew with blend mode `mode` (CSS
    /// Compositing 1 §10; see [`blend_mode_index`]) and `opacity` × the
    /// optional mask `alpha`.
    pub fn end_layer_blend(&mut self, opacity: f32, mode: u8, alpha: Option<&[u8]>) {
        let Some(layer) = self.layers.pop() else { return };
        if alpha.is_some_and(|a| a.len() != layer.w * layer.h) {
            return;
        }
        let op = opacity.clamp(0.0, 1.0);
        let cw = self.width as usize;
        for y in 0..layer.h {
            let row = (layer.y0 as usize + y) * cw + layer.x0 as usize;
            for x in 0..layer.w {
                let drawn = self.data[row + x];
                let bg = layer.saved[y * layer.w + x];
                if drawn != bg {
                    let mixed = blend_pixel(mode, bg, drawn);
                    let a = (alpha.map(|a| a[y * layer.w + x] as f32).unwrap_or(255.0) * op + 0.5) as u32;
                    self.data[row + x] = blend(bg, Color::from_u32(mixed), a);
                }
            }
        }
    }

    /// End a blended layer of an isolated group painted twice, over black
    /// (`black`) and over white (`white`), in lockstep: where the group's
    /// backdrop is transparent (the two renderings differ) the source and
    /// backdrop alphas are recovered and composited with the blend mode
    /// as the spec's group compositing does (CSS Compositing 1 §5.8),
    /// keeping both renderings consistent.
    pub fn end_layer_blend_isolated(black: &mut Canvas, white: &mut Canvas, opacity: f32, mode: u8, alpha: Option<&[u8]>) {
        let (Some(lb), Some(lw)) = (black.layers.pop(), white.layers.pop()) else { return };
        if lb.w != lw.w || lb.h != lw.h || lb.x0 != lw.x0 || lb.y0 != lw.y0 || alpha.is_some_and(|a| a.len() != lb.w * lb.h) {
            return;
        }
        let op = opacity.clamp(0.0, 1.0);
        let cw = black.width as usize;
        let ch = |v: u32, s: u32| ((v >> s) & 0xff) as f32 / 255.0;
        for y in 0..lb.h {
            let row = (lb.y0 as usize + y) * cw + lb.x0 as usize;
            for x in 0..lb.w {
                let i = y * lb.w + x;
                let (bk, bw) = (lb.saved[i], lw.saved[i]);
                let (dk, dw) = (black.data[row + x], white.data[row + x]);
                if dk == bk && dw == bw {
                    continue;
                }
                if bk == bw {
                    // Opaque backdrop: as a plain blended layer.
                    let a = (alpha.map(|a| a[i] as f32).unwrap_or(255.0) * op + 0.5) as u32;
                    black.data[row + x] = blend(bk, Color::from_u32(blend_pixel(mode, bk, dk)), a);
                    white.data[row + x] = blend(bw, Color::from_u32(blend_pixel(mode, bw, dw)), a);
                    continue;
                }
                let k = alpha.map(|a| a[i] as f32 / 255.0).unwrap_or(1.0) * op;
                // Backdrop alpha and premultiplied colour.
                let ab = (1.0 - [16, 8, 0].iter().map(|&s| ch(bw, s) - ch(bk, s)).sum::<f32>() / 3.0).clamp(0.0, 1.0);
                // Source alpha: what of the backdrop shows through it.
                let as_ = if ab < 1.0 - 1e-3 {
                    let through = [16, 8, 0].iter().map(|&s| (ch(dw, s) - ch(dk, s)) / (ch(bw, s) - ch(bk, s)).max(1e-3)).sum::<f32>() / 3.0;
                    (1.0 - through).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let to = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                let mut cb_p = [0.0f32; 3];
                let mut cs_p = [0.0f32; 3];
                let (mut cb, mut cs) = (0u32, 0u32);
                for (j, &sh) in [16u32, 8, 0].iter().enumerate() {
                    cb_p[j] = ch(bk, sh);
                    cs_p[j] = (ch(dk, sh) - cb_p[j] * (1.0 - as_)).max(0.0);
                    cb |= to(if ab > 0.0 { cb_p[j] / ab } else { 0.0 }) << sh;
                    cs |= to(if as_ > 0.0 { cs_p[j] / as_ } else { 0.0 }) << sh;
                }
                let mixed = blend_pixel(mode, cb, cs);
                let sa = as_ * k;
                // `plus-lighter` is a compositing operator (CSS Compositing 2): the
                // premultiplied colours and the alphas add, up to opaque.
                let plus = mode == 16;
                let ao = if plus { (sa + ab).min(1.0) } else { sa + ab - sa * ab };
                let mut out_k = [0.0f32; 3];
                let mut out_w = [0.0f32; 3];
                for (j, &sh) in [16u32, 8, 0].iter().enumerate() {
                    let co = if plus {
                        (cs_p[j] * k + cb_p[j]).min(ao)
                    } else {
                        cs_p[j] * k * (1.0 - ab) + cb_p[j] * (1.0 - sa) + sa * ab * ch(mixed, sh)
                    };
                    out_k[j] = co;
                    out_w[j] = co + (1.0 - ao);
                }
                let pack = |c: [f32; 3]| c.iter().fold(0u32, |acc, v| (acc << 8) | ((v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32));
                black.data[row + x] = pack(out_k);
                white.data[row + x] = pack(out_w);
            }
        }
    }

    pub fn end_layer(&mut self, opacity: f32) {
        let Some(layer) = self.layers.pop() else { return };
        let op = opacity.clamp(0.0, 1.0);
        if op >= 1.0 {
            return;
        }
        let cw = self.width as usize;
        let a = (op * 255.0 + 0.5) as u32;
        for y in 0..layer.h {
            let row = (layer.y0 as usize + y) * cw + layer.x0 as usize;
            for x in 0..layer.w {
                let drawn = self.data[row + x];
                let bg = layer.saved[y * layer.w + x];
                if drawn != bg {
                    self.data[row + x] = blend(bg, Color::from_u32(drawn), a);
                }
            }
        }
    }

    /// Gaussian blur of a region in place (used for `filter: blur()` and
    /// `backdrop-filter`).
    pub fn blur_region(&mut self, rect: Rect, sigma: f32) {
        let m = self.transform();
        let dev = transform_rect_bounds(&m, rect);
        let b = self.bounds(&dev);
        if b.is_empty() || sigma <= 0.0 {
            return;
        }
        let r = blur_radius_for_sigma(sigma * scale_factor(&m));
        if r == 0 {
            return;
        }
        let w = (b.x1 - b.x0) as usize;
        let h = (b.y1 - b.y0) as usize;
        let cw = self.width as usize;
        let mut ch = [vec![0u8; w * h], vec![0u8; w * h], vec![0u8; w * h]];
        for y in 0..h {
            for x in 0..w {
                let p = self.data[(b.y0 as usize + y) * cw + b.x0 as usize + x];
                ch[0][y * w + x] = (p >> 16) as u8;
                ch[1][y * w + x] = (p >> 8) as u8;
                ch[2][y * w + x] = p as u8;
            }
        }
        for c in &mut ch {
            box_blur(c, w, h, r, 3);
        }
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                self.data[(b.y0 as usize + y) * cw + b.x0 as usize + x] = ((ch[0][i] as u32) << 16) | ((ch[1][i] as u32) << 8) | ch[2][i] as u32;
            }
        }
    }
}

fn first_image_tile(origin: f32, clip_start: f32, step: f32) -> f32 {
    if step < 0.5 {
        // A transform can magnify a very small CSS tile. Rebase it near
        // the clip, preserving the phase across large position offsets.
        let phase = (clip_start as f64 - origin as f64).rem_euclid(step as f64);
        return clip_start - phase as f32;
    }
    origin - ((origin - clip_start) / step).ceil().max(0.0) * step
}

/// Reduce each unresolved repeat axis to a single source sample, using the
/// currently displayed frame of an animated image.
fn filter_subpixel_tile(image: &Image, size: (u32, u32), smooth: bool) -> Image {
    use crate::canvas::{sample_box, sample_nearest, Samples};

    let source = Samples::from(image);
    let (w, h) = size;
    let (step_x, step_y) = (image.width as f32 / w as f32, image.height as f32 / h as f32);
    let mut pixels = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h {
        let v = y as f32 * step_y;
        for x in 0..w {
            let u = x as f32 * step_x;
            let rgba = if smooth {
                sample_box(source, u, v, u + step_x, v + step_y)
            } else {
                sample_nearest(source, u + step_x * 0.5, v + step_y * 0.5)
            };
            pixels.extend(rgba.map(|channel| channel.round() as u8));
        }
    }
    Image::new(w, h, pixels)
}

/// Render a rounded box's coverage over `region` (device space).
fn shape_mask(shape: &RoundedBox, region: Rect) -> Mask {
    let x0 = region.x.floor() as i32;
    let y0 = region.y.floor() as i32;
    let x1 = region.right().ceil() as i32;
    let y1 = region.bottom().ceil() as i32;
    let w = (x1 - x0).max(0) as usize;
    let h = (y1 - y0).max(0) as usize;
    let mut data = vec![0u8; w * h];
    let r = shape.r;
    for y in y0..y1 {
        let cy = span_coverage_len(y as f32, r.y, r.h);
        if cy <= 0.0 {
            continue;
        }
        let row = (y - y0) as usize * w;
        let (lo, hi) = shape.arc_span(y, false).unwrap_or((x0, x1));
        let (lo, hi) = (lo.max(x0).max(r.x.floor() as i32), hi.min(x1).min(r.right().ceil() as i32));
        if hi <= lo { continue; }
        let (a, b) = shape.solid_span(y).unwrap_or((hi, hi));
        let (a, b) = (a.clamp(lo, hi), b.clamp(lo, hi));
        data[row + (a - x0) as usize..row + (b - x0) as usize].fill(255);
        for x in (lo..a).chain(b..hi) {
            if (x as f32 + 1.0) <= r.x || (x as f32) >= r.right() {
                continue;
            }
            data[row + (x - x0) as usize] = (shape.coverage(x, y) * 255.0 + 0.5) as u8;
        }
    }
    Mask { x0, y0, width: w as u32, height: h as u32, data }
}

/// Remove the coverage of `shape` from `mask` (mask *= 1 - shape).
#[cfg(test)]
fn knock_out(mask: &mut Mask, shape: &RoundedBox) {
    knock_out_by(mask, shape, |c| c);
}

/// The border box of an outer shadow's element is painted over it, so a
/// partly covered edge pixel keeps most of the shadow: removing its exact
/// coverage as well would let the page show through between the two (a
/// light seam on the anti-aliased edge of a rounded box).
fn knock_out_edge(mask: &mut Mask, shape: &RoundedBox) {
    knock_out_by(mask, shape, |c| c * c * c);
}

/// Remove `removed(coverage)` of `shape` from `mask`.
fn knock_out_by(mask: &mut Mask, shape: &RoundedBox, removed: impl Fn(f32) -> f32) {
    let r = shape.r;
    let x0 = (r.x.floor() as i32).max(mask.x0);
    let y0 = (r.y.floor() as i32).max(mask.y0);
    let x1 = (r.right().ceil() as i32).min(mask.x0 + mask.width as i32);
    let y1 = (r.bottom().ceil() as i32).min(mask.y0 + mask.height as i32);
    if x1 <= x0 { return; }
    for y in y0..y1 {
        let row = (y - mask.y0) as usize * mask.width as usize;
        let (a, b) = shape.solid_span(y).unwrap_or((x1, x1));
        let (a, b) = (a.clamp(x0, x1), b.clamp(x0, x1));
        mask.data[row + (a - mask.x0) as usize..row + (b - mask.x0) as usize].fill(0);
        for x in (x0..a).chain(b..x1) {
            let i = (y - mask.y0) as usize * mask.width as usize + (x - mask.x0) as usize;
            if mask.data[i] == 0 {
                continue;
            }
            let c = shape.coverage(x, y);
            if c > 0.0 {
                mask.data[i] = (mask.data[i] as f32 * (1.0 - removed(c)) + 0.5) as u8;
            }
        }
    }
}

fn scale_radii(radii: Radii, sx: f32, sy: f32) -> Radii {
    radii.map(|(h, v)| (h * sx, v * sy))
}

/// Radii of the inner edge of a border ring.
fn inner_radii(radii: Radii, widths: [f32; 4]) -> Radii {
    let [wt, wr, wb, wl] = widths;
    [
        ((radii[0].0 - wl).max(0.0), (radii[0].1 - wt).max(0.0)),
        ((radii[1].0 - wr).max(0.0), (radii[1].1 - wt).max(0.0)),
        ((radii[2].0 - wr).max(0.0), (radii[2].1 - wb).max(0.0)),
        ((radii[3].0 - wl).max(0.0), (radii[3].1 - wb).max(0.0)),
    ]
}

/// Lighten/darken a border color for the 3-D styles. Sides: 0 top, 1
/// right, 2 bottom, 3 left. `inset` → top/left dark, bottom/right light.
fn shade_3d(c: Color, side: usize, inset: bool) -> Color {
    let dark = matches!(side, 0 | 3) == inset;
    let f = |v: u8| -> u8 {
        if dark {
            (v as f32 * 0.55) as u8
        } else {
            (v as f32 + (255.0 - v as f32) * 0.45) as u8
        }
    };
    Color { r: f(c.r), g: f(c.g), b: f(c.b), a: c.a }
}

/// Bilinear sample of an 8-bit mask at (u, v); outside → 0.
#[inline]
fn sample_mask_bilinear(cov: &[u8], w: u32, h: u32, u: f32, v: f32) -> u32 {
    if u <= -1.0 || v <= -1.0 || u >= w as f32 || v >= h as f32 {
        return 0;
    }
    let x0 = u.floor() as i32;
    let y0 = v.floor() as i32;
    let fx = u - x0 as f32;
    let fy = v - y0 as f32;
    let get = |x: i32, y: i32| -> f32 {
        if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
            0.0
        } else {
            cov[y as usize * w as usize + x as usize] as f32
        }
    };
    let top = get(x0, y0) * (1.0 - fx) + get(x0 + 1, y0) * fx;
    let bot = get(x0, y0 + 1) * (1.0 - fx) + get(x0 + 1, y0 + 1) * fx;
    (top * (1.0 - fy) + bot * fy + 0.5) as u32
}

/// Public helper so callers can flatten+stroke without painting (used by
/// SVG hit testing later).
pub fn stroke_outline(path: &[PathSeg], style: &StrokeStyle) -> Polylines {
    let poly = flatten(path, &IDENTITY, TOLERANCE);
    stroke_polylines(&poly, style)
}

#[allow(dead_code)]
fn _bounds_unused(_: Bounds) {}

/// Index of a `<blend-mode>` keyword (0 = normal), for
/// [`Canvas::end_layer_blend`].
pub fn blend_mode_index(name: &str) -> Option<u8> {
    Some(match name.to_ascii_lowercase().as_str() {
        "normal" => 0,
        "multiply" => 1,
        "screen" => 2,
        "overlay" => 3,
        "darken" => 4,
        "lighten" => 5,
        "color-dodge" => 6,
        "color-burn" => 7,
        "hard-light" => 8,
        "soft-light" => 9,
        "difference" => 10,
        "exclusion" => 11,
        "hue" => 12,
        "saturation" => 13,
        "color" => 14,
        "luminosity" => 15,
        "plus-lighter" => 16,
        "plus-darker" => 17,
        _ => return None,
    })
}

/// Blend an opaque source pixel over an opaque backdrop pixel with blend
/// mode `mode` (0x00RRGGBB pixels).
pub fn blend_pixel(mode: u8, backdrop: u32, source: u32) -> u32 {
    let ch = |p: u32, s: u32| ((p >> s) & 0xff) as f32 / 255.0;
    let cb = [ch(backdrop, 16), ch(backdrop, 8), ch(backdrop, 0)];
    let cs = [ch(source, 16), ch(source, 8), ch(source, 0)];
    fn sep(mode: u8, b: f32, s: f32) -> f32 {
        let multiply = |b: f32, s: f32| b * s;
        let screen = |b: f32, s: f32| b + s - b * s;
        let hard = |b: f32, s: f32| if s <= 0.5 { multiply(b, 2.0 * s) } else { screen(b, 2.0 * s - 1.0) };
        match mode {
            1 => multiply(b, s),
            2 => screen(b, s),
            3 => hard(s, b),
            4 => b.min(s),
            5 => b.max(s),
            6 => {
                if b <= 0.0 {
                    0.0
                } else if s >= 1.0 {
                    1.0
                } else {
                    (b / (1.0 - s)).min(1.0)
                }
            }
            7 => {
                if b >= 1.0 {
                    1.0
                } else if s <= 0.0 {
                    0.0
                } else {
                    1.0 - ((1.0 - b) / s).min(1.0)
                }
            }
            8 => hard(b, s),
            9 => {
                if s <= 0.5 {
                    b - (1.0 - 2.0 * s) * b * (1.0 - b)
                } else {
                    let d = if b <= 0.25 { ((16.0 * b - 12.0) * b + 4.0) * b } else { b.sqrt() };
                    b + (2.0 * s - 1.0) * (d - b)
                }
            }
            10 => (b - s).abs(),
            11 => b + s - 2.0 * b * s,
            16 => (b + s).min(1.0),
            17 => (b + s - 1.0).max(0.0),
            _ => s,
        }
    }
    fn lum(c: [f32; 3]) -> f32 {
        0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
    }
    fn clip(c: [f32; 3]) -> [f32; 3] {
        let l = lum(c);
        let n = c[0].min(c[1]).min(c[2]);
        let x = c[0].max(c[1]).max(c[2]);
        let mut o = c;
        for v in o.iter_mut() {
            if n < 0.0 {
                *v = l + (*v - l) * l / (l - n);
            }
            if x > 1.0 {
                *v = l + (*v - l) * (1.0 - l) / (x - l);
            }
        }
        o
    }
    fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
        let d = l - lum(c);
        clip([c[0] + d, c[1] + d, c[2] + d])
    }
    fn sat(c: [f32; 3]) -> f32 {
        c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
    }
    fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
        let mut idx = [0usize, 1, 2];
        idx.sort_by(|a, b| c[*a].partial_cmp(&c[*b]).unwrap_or(std::cmp::Ordering::Equal));
        let (mn, md, mx) = (idx[0], idx[1], idx[2]);
        let mut o = [0.0; 3];
        if c[mx] > c[mn] {
            o[md] = (c[md] - c[mn]) * s / (c[mx] - c[mn]);
            o[mx] = s;
        }
        o
    }
    let out = match mode {
        12 => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        13 => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        14 => set_lum(cs, lum(cb)),
        15 => set_lum(cb, lum(cs)),
        _ => [sep(mode, cb[0], cs[0]), sep(mode, cb[1], cs[1]), sep(mode, cb[2], cs[2])],
    };
    let q = |v: f32| ((v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32) & 0xff;
    (q(out[0]) << 16) | (q(out[1]) << 8) | q(out[2])
}

/// A bilinear sample centre kept half a pixel inside `lo..hi`, so the
/// filter only reads source pixels of that span.
#[inline]
fn clamp_center(c: f32, lo: f32, hi: f32) -> f32 {
    if hi - lo <= 1.0 {
        (lo + hi) * 0.5
    } else {
        c.clamp(lo + 0.5, hi - 0.5)
    }
}

/// The sample of a small image whose pixels are all the same: straight
/// colour and alpha as the samplers return them (zero when transparent).
/// The two-pass downscale is on unless `RH_NO_IMAGE_FAST` is set (or a test turns it off).
pub fn image_fast_enabled() -> bool {
    static ENV_OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*ENV_OFF.get_or_init(|| std::env::var_os("RH_NO_IMAGE_FAST").is_some()) && !IMAGE_FAST_OFF.load(std::sync::atomic::Ordering::Relaxed)
}

/// Draws made with the animated-scale bilinear sampler (tests).
#[doc(hidden)]
pub static FAST_BILINEAR_DRAWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Test hook: force the per-pixel path.
#[doc(hidden)]
pub static IMAGE_FAST_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
rabbithole_tls::thread_local! {
    /// Pixels of images filtered one by one on this thread.
    pub(crate) static PIXELS_SAMPLED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn uniform_color(image: crate::canvas::Samples<'_>) -> Option<[f32; 4]> {
    let px = image.pixels;
    if px.len() < 4 || px.len() > 4 * 1024 || px.len() % 4 != 0 { return None; }
    let first = &px[..4];
    if !px.chunks_exact(4).all(|p| p == first) { return None; }
    if first[3] == 0 { return Some([0.0; 4]); }
    Some([first[0] as f32, first[1] as f32, first[2] as f32, first[3] as f32])
}

/// What a sampled image draw depends on besides the canvas below.
#[derive(PartialEq)]
struct SampleKey {
    pixels: (usize, usize, u32, u32),
    geometry: [u32; 8],
    bounds: (i32, i32, i32, i32),
    smooth: bool,
    opacity: u32,
}

impl SampleKey {
    fn new(image: crate::canvas::Samples<'_>, src: Rect, d: Rect, b: Bounds, smooth: bool, op: f32) -> Option<Self> {
        SampleReuse::active().then(|| SampleKey {
            pixels: (image.pixels.as_ptr() as usize, image.pixels.len(), image.width, image.height),
            geometry: [src.x, src.y, src.w, src.h, d.x, d.y, d.w, d.h].map(f32::to_bits),
            bounds: (b.x0, b.y0, b.x1, b.y1),
            smooth,
            opacity: op.to_bits(),
        })
    }
}

rabbithole_tls::thread_local! {
    static SAMPLES: std::cell::RefCell<Option<(Vec<(SampleKey, std::rc::Rc<Vec<u32>>)>, usize)>> = const { std::cell::RefCell::new(None) };
}

/// While alive, sampled image draws on this thread keep their samples
/// (straight colour and alpha per device pixel), so the same draw again
/// only blends. A layer raster paints its items over black and over
/// white. The images must stay alive and unchanged meanwhile: keep it
/// around one paint of one display list. Nested guards share the first.
pub struct SampleReuse {
    owner: bool,
}

impl SampleReuse {
    /// Most bytes of samples kept at once.
    const BYTES: usize = 48 << 20;

    /// [`Self::BYTES`] for this thread (see [`set_thread_cache_share`]).
    fn cap() -> usize {
        Self::BYTES / CACHE_SHARE.with(|c| c.get())
    }

    pub fn begin() -> Self {
        SAMPLES.with(|s| {
            let mut s = s.borrow_mut();
            let owner = s.is_none();
            if owner { *s = Some((Vec::new(), 0)); }
            SampleReuse { owner }
        })
    }

    fn active() -> bool {
        SAMPLES.with(|s| s.borrow().is_some())
    }

    fn find(key: &SampleKey) -> Option<std::rc::Rc<Vec<u32>>> {
        SAMPLES.with(|s| s.borrow().as_ref()?.0.iter().find(|(k, _)| k == key).map(|(_, t)| t.clone()))
    }

    fn wants(pixels: usize) -> bool {
        SAMPLES.with(|s| s.borrow().as_ref().is_some_and(|(_, bytes)| bytes + pixels * 4 <= Self::cap()))
    }

    fn keep(key: SampleKey, samples: Vec<u32>) {
        SAMPLES.with(|s| {
            if let Some((tiles, bytes)) = s.borrow_mut().as_mut() {
                *bytes += samples.len() * 4;
                tiles.push((key, std::rc::Rc::new(samples)));
            }
        });
    }
}

impl Drop for SampleReuse {
    fn drop(&mut self) {
        if self.owner {
            SAMPLES.with(|s| *s.borrow_mut() = None);
        }
    }
}

#[test]
fn shadow_rows_match_individual_coverage_and_knockout() {
    let area = Rect::new(-22.0, -30.0, 202.0, 189.0);
    for radii in [[(0., 0.); 4], [(8., 10.); 4], [(99., 120.); 4],
                  [(5., 30.), (23., 14.), (25., 0.), (89., 35.)]] {
        for (x, y, w, h) in [(-9., 7., 104., 93.), (0.25, 3.125, 70.5, 65.625),
                (5.75, -16.33, 141.375, 109.23), (22.5, 35., 0.6, 14.5), (-61.2, 45., 100., 160.)] {
            let shape = RoundedBox::new(Rect::new(x, y, w, h), radii);
            let coverage = shape_mask(&shape, area);
            let mut punched = coverage.clone();
            punched.data.fill(179);
            knock_out(&mut punched, &shape);
            let actual = shape.mask((-22, -30, 180, 159));
            for (i, (&a, &b)) in coverage.data.iter().zip(&punched.data).enumerate() {
                let px = coverage.x0 + (i % coverage.width as usize) as i32;
                let py = coverage.y0 + (i / coverage.width as usize) as i32;
                let c = shape.coverage(px, py);
                assert_eq!(a, (c * 255.0 + 0.5) as u8, "coverage ({px},{py})");
                assert_eq!(b, (179.0 * (1.0 - c) + 0.5) as u8, "knockout ({px},{py})");
                assert_eq!(actual.get(px, py), a, "mask ({px},{py})");
            }
        }
    }
}

/// A piece of a box painted after the whole of it takes the blurred mask made
/// for the whole, and shows what a mask of its own would show.
#[test]
fn a_clipped_shadow_reuses_the_mask_of_a_larger_part() {
    type Shadow = (Rect, crate::Radii, (f32, f32), f32, f32);
    fn draw(clip: Option<Rect>, s: &Shadow) -> Vec<u32> {
        let mut c = Canvas::new(160, 120);
        c.clear(Color::WHITE);
        if let Some(clip) = clip { c.push_clip(clip); }
        c.draw_box_shadow(s.0, s.1, s.2, s.3, s.4, Color::rgba(20, 60, 200, 180), false);
        if clip.is_some() { c.pop_clip(); }
        c.data
    }
    let masks = || SHADOW_MASKS.with(|c| c.borrow().map.values().map(|v| v.len()).sum::<usize>());
    let forget = || SHADOW_MASKS.with(|c| { let mut c = c.borrow_mut(); c.map.clear(); c.bytes = 0; });
    let shadows: [Shadow; 5] = [
        (Rect::new(20.0, -50.0, 110.0, 6110.0), [(0.0, 0.0); 4], (0.0, 2.0), 4.0, 0.0),
        (Rect::new(20.0, 30.0, 110.0, 50.0), [(9.0, 14.0); 4], (3.0, 5.0), 21.0, 4.0),
        (Rect::new(20.25, 30.5, 90.5, 50.75), [(6.0, 6.0); 4], (-4.5, 2.25), 9.5, -3.0),
        (Rect::new(-300.0, 10.0, 900.0, 40.0), [(20.0, 20.0); 4], (0.0, 25.0), 50.0, 0.0),
        (Rect::new(60.0, 40.0, 3.0, 2.0), [(1.0, 1.0); 4], (0.0, 0.0), 60.0, 1.0),
    ];
    let clips = [Rect::new(15.0, 20.0, 80.0, 99.0), Rect::new(40.5, 0.0, 60.25, 57.5), Rect::new(0.0, 70.0, 160.0, 3.0), Rect::new(125.0, 25.0, 30.0, 60.0)];
    for s in &shadows {
        for clip in clips {
            forget();
            let own = draw(Some(clip), s);
            forget();
            draw(None, s);
            assert_eq!(masks(), 1);
            assert_eq!(draw(Some(clip), s), own, "{s:?} in {clip:?}");
            assert_eq!(masks(), 1, "{s:?} in {clip:?} was blurred again");
            // A piece does not stand for a larger one.
            forget();
            draw(Some(clip), s);
            let own = masks();
            draw(None, s);
            assert_eq!(masks(), own + 1);
            // (Under the box itself nothing of the shadow shows: none made.)
            let under = clip.x >= s.0.x && clip.right() <= s.0.right() && clip.y >= s.0.y && clip.bottom() <= s.0.bottom();
            assert!(own == 1 || own == 0 && under, "{s:?} in {clip:?}: {own} masks");
        }
    }
}
