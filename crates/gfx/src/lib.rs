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
pub use font_ext::{listed_families, AFTER_GENERIC};
mod glyph_raster;
mod glyph_store;
pub mod raster_fonts;
mod facebytes;
pub mod image;
pub mod paint;
pub mod mat4;
pub mod path;
pub mod raster;
pub mod stroke;
mod shaping;
pub mod color_glyph;
#[cfg(any(unix, windows))]
pub use shaping::install_system_font_catalog;
pub use shaping::{DecorationMetrics, FontFeature, MetricOverrides, ShapeFeatures, LANGUAGE_TAG};

#[cfg(test)]
mod tests_v02;
#[cfg(test)]
mod tests_font_scopes;
#[cfg(test)]
mod tests_font_ranges;
#[cfg(test)]
mod tests_line_metrics;
#[cfg(test)]
mod tests_raster_fonts;
#[cfg(test)]
mod tests_rounded;

pub use canvas::{Canvas, Color, ColorStop, FillRule, LineCap, LineJoin, Matrix, Paint, PathSeg, Point, Radii, Rect, StrokeStyle, IDENTITY};
pub use canvas_ext::{text_runs, blend_mode_index, blend_pixel, ellipse_path, parse_svg_path, rounded_rect_path};
pub use font::{AwaitedFace, FaceKindMemory, FontMemory, FaceInfo, Family, FontContext, FontId, FontLimits, GlyphBitmap, LineMetrics, ShapedGlyph};
pub use image::{FrameSnapshot, Image, ImageAccess};
pub use raster_fonts::{RasterFonts, RasterFontsBuilder, TextRaster};

mod video_scale;

static VIDEO_FAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Whether fractional video destinations use the whole-pixel separable scaler
/// (the embedder sets it; off compares against the per-pixel sampler).
pub fn video_fast() -> bool {
    VIDEO_FAST.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_video_fast(on: bool) {
    VIDEO_FAST.store(on, std::sync::atomic::Ordering::Relaxed);
}
