//! Software graphics: an RGB canvas with a scanline/coverage rasterizer,
//! font loading + glyph rasterization (via `fontdue`), and image decoding.
//! No GPU, no system toolkit; the same code paints on every platform.

pub mod avif;
pub mod canvas;
pub mod canvas_ext;
pub mod diff;
pub mod font;
pub mod fxhash;
pub mod font_ext;
mod glyph_raster;
pub mod image;
pub mod paint;
pub mod mat4;
pub mod path;
pub mod raster;
pub mod stroke;
mod shaping;
pub mod color_glyph;
pub use shaping::{preload_system_fonts, DecorationMetrics, FontFeature, MetricOverrides, ShapeFeatures, LANGUAGE_TAG};

#[cfg(test)]
mod tests_v02;
#[cfg(test)]
mod tests_font_scopes;
#[cfg(test)]
mod tests_font_ranges;
#[cfg(test)]
mod tests_line_metrics;

pub use canvas::{Canvas, Color, ColorStop, FillRule, LineCap, LineJoin, Matrix, Paint, PathSeg, Point, Radii, Rect, StrokeStyle, IDENTITY};
pub use canvas_ext::{blend_mode_index, blend_pixel, ellipse_path, parse_svg_path, rounded_rect_path};
pub use font::{FaceInfo, Family, FontContext, FontId, FontLimits, GlyphBitmap, LineMetrics, ShapedGlyph};
pub use image::Image;

mod video_scale;

static VIDEO_FAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Whether fractional video destinations use the whole-pixel separable scaler
/// (the embedder sets it; off compares against the per-pixel sampler).
pub fn video_fast() -> bool {
    VIDEO_FAST.load(std::sync::atomic::Ordering::Relaxed)
}

/// Destination used by the Android separable video scaler. It overwrites
/// every pixel in the clipped rectangle, including for fractional sizes.
pub fn snapped_video_destination(src: Rect, dest: Rect) -> Option<Rect> {
    let (x, y) = (dest.x.round(), dest.y.round());
    let snapped = Rect::new(x, y, dest.right().round() - x, dest.bottom().round() - y);
    (!snapped.is_empty() && src.w / snapped.w <= 4.0 && src.h / snapped.h <= 4.0).then_some(snapped)
}

pub fn set_video_fast(on: bool) {
    VIDEO_FAST.store(on, std::sync::atomic::Ordering::Relaxed);
}
