//! Display list rasterization onto a `Canvas`.
//!
//! Pure translations (sticky offsets, `transform: translate()`) are applied
//! by the painter itself; other matrices, gradients, per-corner radii,
//! shadows and layers use the extended canvas API. When that API is not
//! available (`gfx_ext_available() == false`, during bring-up) the painter
//! degrades gracefully to the basic primitives.

use crate::display_list::{DisplayItem, DisplayList};
use rabbithole_gfx::{Canvas, Color, FontContext, FontId, Matrix, Paint, Point, Radii, Rect, TextRaster};
use rabbithole_style::{BorderStyle, Shadow, TextDecorationStyle};
use std::sync::OnceLock;

mod filtered;
pub use filtered::{filters_painted, painting_twice};
mod solid;
mod prepass;
pub use prepass::prepare_raster_fonts;
pub use solid::{SolidBand, SolidBudget};
mod tile;
mod reach;
mod live;
pub use live::{filter_in_range, filters_live, live_parts, live_sticky, live_sticky_box, ColorChange, LiveBackdrop, LiveBlur, MAX_BLUR_COLORS, MAX_BLUR_WEIGHTS, MAX_COVER_RUNS, MAX_LIVE_FILTERS, MAX_LIVE_PIXELS};
pub use reach::{census, grown_window, has_reach, needs_whole_paint_base, reaches, Reach, ReachKind, MAX_REACH_AREA};
pub mod pool;
pub mod parallel;
pub use tile::needs_whole_paint;
pub use tile::{compare, item_kinds_in, items_at, raster_grid, layer_tile_is_blank, raster_layer_grid, raster_tile, raster_tile_indexed, raster_whole, LayerTile, PixelDiff, TileRect, TileView, CULL_MARGIN, TILE_SIZE};

/// Scale x, scale y, translation x, translation y.
type Aff = (f32, f32, f32, f32);

fn map_rect((sx, sy, tx, ty): Aff, r: Rect) -> Rect {
    Rect::new(r.x * sx + tx, r.y * sy + ty, r.w * sx, r.h * sy)
}

/// A device pixel the video covers only partly because of an irregular clip.
pub type ClippedPixel = (u32, u32, u32, u8);

/// Geometry in scrolled document coordinates for an opaque video image
/// and the source-over content painted above it.
#[derive(Clone, Debug)]
pub struct VideoPlane {
    pub dest: Rect,
    pub src: Rect,
    pub clip: Rect,
    pub pixelated: bool,
    pub foreground: Option<std::sync::Arc<RasterForeground>>,
    // Underlying page colours of partially covered device pixels only.
    edges: std::sync::Arc<[(u32, u32, u32)]>,
    // Device pixels (relative to `device_clip`) that an irregular clip
    // (rounded corners, a clip path) leaves partly or fully uncovered:
    // x, y, page colour underneath, coverage 0..=254.
    clipped: std::sync::Arc<[ClippedPixel]>,
    device_clip: Rect,
    // Difference between the first visible raster row and the logical scroll.
    raster_offset_y: f32,
    // `backdrop-filter` boxes over the video, in painting order.
    backdrops: std::sync::Arc<[VideoBackdrop]>,
    // A pixel-wise `filter` on a group that contains the video.
    group: Option<std::sync::Arc<VideoGroupFilter>>,
}

/// A `filter` on an element that contains the video: the content of the
/// group painted over the video (`inner`) is composited, then `filters`
/// (pixel-wise functions only) are applied to the result inside the video's
/// rectangle, before the rest of the page's foreground.
#[derive(Debug)]
pub struct VideoGroupFilter {
    pub filters: Vec<rabbithole_style::FilterOp>,
    pub inner: Option<std::sync::Arc<RasterForeground>>,
}

/// Most filter functions a group filter carries.
pub const MAX_GROUP_FILTERS: usize = 16;

/// Most `backdrop-filter` boxes a plane carries.
pub const MAX_VIDEO_BACKDROPS: usize = 8;

/// A `backdrop-filter` box painted over a video. The filter is applied to
/// what is under it (the new picture and the page) each time the plane is
/// composited; the box's own background and content are in the foreground.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoBackdrop {
    /// CSS pixels relative to the top left of [`VideoPlane::clip`] (the
    /// device clip, so it moves with it). Always inside the visible video.
    pub rect: Rect,
    pub radii: Radii,
    /// Plain filter functions only (no `url()`, no `drop-shadow()`).
    pub filters: Vec<rabbithole_style::FilterOp>,
}

impl VideoBackdrop {
    /// Device pixels filtering the box takes at `scale`, the margin its blurs read included.
    fn pixels(&self, scale: f32) -> u64 {
        // (Whole device pixels: one more each way at most.)
        let side = |v: f32| (v * scale).ceil().max(0.0) as usize + 1;
        filtered_pixels(&self.filters, (side(self.rect.w), side(self.rect.h)), scale)
    }
}

pub fn video_plane(list: &DisplayList, target: &std::sync::Arc<rabbithole_gfx::Image>, viewport: Rect, scale: f32, fonts: &dyn TextRaster) -> Option<VideoPlane> {
    video_plane_on_background(list, target, viewport, scale, fonts, Color::WHITE)
}

pub fn video_plane_on_background(list: &DisplayList, target: &std::sync::Arc<rabbithole_gfx::Image>,
    viewport: Rect, scale: f32, fonts: &dyn TextRaster, background: Color) -> Option<VideoPlane> {
    video_plane_in_raster(list, target, viewport, scale, fonts, background, viewport.y)
}

/// Place the video on the device grid used to blit the backing canvas. Fixed
/// content still uses the logical viewport, including its fractional scroll.
pub fn video_plane_in_raster(list: &DisplayList, target: &std::sync::Arc<rabbithole_gfx::Image>,
    viewport: Rect, scale: f32, fonts: &dyn TextRaster, background: Color, canvas_y: f32) -> Option<VideoPlane> {
    video_plane_checked(list, target, viewport, scale, fonts, background, canvas_y).ok()
}

/// Like [`video_plane_in_raster`], naming the reason when the video cannot be a layer.
pub fn video_plane_checked(list: &DisplayList, target: &std::sync::Arc<rabbithole_gfx::Image>,
    viewport: Rect, scale: f32, fonts: &dyn TextRaster, background: Color, canvas_y: f32) -> Result<VideoPlane, &'static str> {
    video_plane_kept(list, target, viewport, scale, fonts, background, canvas_y, (0, 0), &mut None)
}

/// What was painted for a plane from the items around the video, kept for the next one.
pub struct PlaneRasters {
    key: PlaneKey,
    /// The items that can reach the video, in order, and whether each comes before it.
    items: Vec<(bool, DisplayItem)>,
    foreground: Option<std::sync::Arc<RasterForeground>>,
    inner: Option<std::sync::Arc<RasterForeground>>,
    edges: std::sync::Arc<[(u32, u32, u32)]>,
    clipped: std::sync::Arc<[ClippedPixel]>,
}

#[derive(Clone, PartialEq)]
struct PlaneKey {
    fonts: (u64, u64),
    scale: f32,
    background: Color,
    clip: Rect,
    /// The picture's box against the device pixels of the clip.
    dest: Rect,
    device_clip: Rect,
    /// Where the viewport is, when an item that can reach the video is fixed to it.
    fixed: Option<(f32, f32)>,
}

/// The items of `items` that can reach `clip` (and the clips and transforms around them), and
/// whether any of them that draws is fixed to the viewport.
fn items_near(items: &[&DisplayItem], target: usize, viewport: Rect, clip: Rect) -> (Vec<(bool, DisplayItem)>, bool) {
    use DisplayItem as D;
    let (mut out, mut fixed, mut depth) = (Vec::new(), false, 0usize);
    let mut origin: Option<Aff> = Some((1.0, 1.0, 0.0, 0.0));
    let mut origins = Vec::new();
    for (i, &item) in items.iter().enumerate() {
        if i == target { continue; }
        let mut marker = true;
        match item {
            D::PushTransform(m) => {
                origins.push(origin);
                let simple = m.iter().all(|v| v.is_finite()) && m[1] == 0.0 && m[2] == 0.0 && m[0] > 0.0 && m[3] > 0.0;
                origin = origin.filter(|_| simple).map(|(sx, sy, tx, ty)| (sx * m[0], sy * m[3], sx * m[4] + tx, sy * m[5] + ty));
            }
            D::PushFixed => {
                origins.push(origin);
                origin = origin.map(|_| (1.0, 1.0, viewport.x, viewport.y));
                depth += 1;
            }
            D::PopFixed => { origin = origins.pop().flatten(); depth = depth.saturating_sub(1); }
            D::PopTransform => origin = origins.pop().flatten(),
            D::PushClip(_) | D::PushClipRounded(..) | D::PushClipPath { .. } | D::PopClip | D::PushLayer(_) | D::PopLayer(_) | D::LayerBlend(_) => {}
            _ => marker = false,
        }
        if !marker {
            let near = match (origin, crate::damage::item_bounds(item)) {
                (Some(a), Some(b)) => !map_rect(a, b).intersect(&Rect::new(clip.x - tile::CULL_MARGIN, clip.y - tile::CULL_MARGIN, clip.w + 2.0 * tile::CULL_MARGIN, clip.h + 2.0 * tile::CULL_MARGIN)).is_empty(),
                _ => true,
            };
            if !near { continue; }
            fixed |= depth > 0;
        }
        out.push((i < target, item.clone()));
    }
    (out, fixed)
}

/// Like [`video_plane_checked`], using again what `kept` holds from the last call when the items
/// that can reach the video are the same (`font_key`: changes with what the fonts draw).
#[allow(clippy::too_many_arguments)]
pub fn video_plane_kept(list: &DisplayList, target: &std::sync::Arc<rabbithole_gfx::Image>,
    viewport: Rect, scale: f32, fonts: &dyn TextRaster, background: Color, canvas_y: f32, font_key: (u64, u64), kept: &mut Option<PlaneRasters>) -> Result<VideoPlane, &'static str> {
    use DisplayItem as D;
    macro_rules! fallback {
        ($reason:expr, $index:expr) => {{
            static TRACE: OnceLock<bool> = OnceLock::new();
            if *TRACE.get_or_init(|| std::env::var("RH_VIDEO_LAYER_TRACE").as_deref() == Ok("1")) {
                eprintln!("rh_video fallback {} {}", $index, $reason);
            }
            return Err($reason);
        }};
    }
    // Maps coordinates local to the current transform stack to document
    // coordinates, while it only translates and scales (positive factors).
    let mut origin: Option<Aff> = Some((1.0, 1.0, 0.0, 0.0));
    let mut origins = Vec::new();
    // An irregular clip still bounds later draws, but a picture inside it
    // cannot be composited with a single rectangular clip.
    if !scale.is_finite() || scale <= 0.0 { return Err("bad-scale"); }
    // The GUI blits the overscanned page at this whole-device-pixel offset.
    let blit_y = ((canvas_y - viewport.y) * scale).round();
    let raster_y = canvas_y - blit_y / scale;
    let raster_view = Rect::new(viewport.x, raster_y, viewport.w, viewport.h);
    let mut clips = vec![(raster_view, false)];
    // Whether each pushed clip is itself irregular (for backdrops).
    let mut own_irregular: Vec<bool> = Vec::new();
    let mut video_depth = 0;
    let mut backdrops: Vec<VideoBackdrop> = Vec::new();
    // Painted bounds (document coordinates) of the foreground items so far;
    // None when unknown.
    let mut foreground_bounds: Vec<Option<Rect>> = Vec::new();
    let mut layers: Vec<Rect> = Vec::new();
    let mut plane: Option<VideoPlane> = None;
    let mut target_index = 0;
    let mut masked = false;
    let mut foreground_items = Vec::new();
    // Items of the group (inside the filtered element) painted over the video.
    let mut inner_items = Vec::new();
    // The video's own `filter` group is walked inline: indices in `items`.
    let mut items: Vec<&DisplayItem> = Vec::with_capacity(list.items.len());
    let mut split: Option<(usize, usize, &[rabbithole_style::FilterOp])> = None;
    for item in &list.items {
        if let D::Filtered { filters, items: inner, svg, .. } = item {
            if inner.iter().any(|i| matches!(i, D::Image { image, .. } if std::sync::Arc::ptr_eq(image, target))) {
                use rabbithole_style::FilterOp;
                if split.is_some() { fallback!("video-filter-nested", items.len()) }
                if svg.is_some() || filters.iter().any(|f| matches!(f, FilterOp::Url(_))) { fallback!("video-filter-url", items.len()) }
                if filters.iter().any(|f| matches!(f, FilterOp::Blur(v) if *v != 0.0) || matches!(f, FilterOp::DropShadow { .. })) { fallback!("video-filter-spatial", items.len()) }
                if filters.iter().any(|f| matches!(f, FilterOp::Opacity(v) if *v != 1.0)) { fallback!("video-filter-opacity", items.len()) }
                if filters.len() > MAX_GROUP_FILTERS { fallback!("video-filter-many", items.len()) }
                if !filters.iter().all(filter_in_range) { fallback!("video-filter-range", items.len()) }
                let start = items.len();
                items.extend(inner.iter());
                split = Some((start, items.len(), filters.as_slice()));
                continue;
            }
        }
        items.push(item);
    }
    // The content image and rectangular clip both use snap() at unit
    // scale. At other scales they retain the original CSS coordinates.
    let image_rect = |rect: Rect| {
        if scale == 1.0 {
            snap_edges(rect.translate(-viewport.x, -canvas_y)).translate(viewport.x, canvas_y)
        } else {
            rect
        }
    };
    for (index, &item) in items.iter().enumerate() {
        let (clip, irregular) = *clips.last().ok_or("unbalanced-clips")?;
        match item {
            D::PushTransform(m) => {
                origins.push(origin);
                let axis_aligned = m.iter().all(|v| v.is_finite()) && m[1] == 0.0 && m[2] == 0.0 && m[0] > 0.0 && m[3] > 0.0;
                origin = origin.filter(|_| axis_aligned)
                    .map(|(sx, sy, tx, ty)| (sx * m[0], sy * m[3], sx * m[4] + tx, sy * m[5] + ty));
            }
            D::PushFixed => {
                origins.push(origin);
                origin = origin.map(|_| (1.0, 1.0, viewport.x, viewport.y));
            }
            D::PopFixed | D::PopTransform => origin = origins.pop().ok_or("unbalanced-transforms")?,
            D::PushClip(r) | D::PushClipRounded(r, _) | D::PushClipPath { bounds: r, .. } => {
                let bounds = origin.map_or(clip, |a| {
                    let r = map_rect(a, *r);
                    clip.intersect(&if matches!(item, D::PushClip(_)) && a.0 == 1.0 && a.1 == 1.0 { image_rect(r) } else { r })
                });
                let scaled = origin.is_some_and(|a| a.0 != 1.0 || a.1 != 1.0);
                let own = scaled || origin.is_none() || !matches!(item, D::PushClip(_));
                own_irregular.push(own);
                clips.push((bounds, irregular || own));
            }
            D::PopClip => { clips.pop().ok_or("unbalanced-clips")?; own_irregular.pop(); }
            D::PushLayer(r) => {
                // begin_layer saves one extra device pixel around its bounds.
                let pad = 1.0 / scale;
                let bounds = origin.map_or(clip, |a| { let r = map_rect(a, *r); Rect::new(r.x-pad, r.y-pad, r.w+2.0*pad, r.h+2.0*pad) });
                layers.push(clip.intersect(&bounds));
            }
            D::PopLayer(_) => { layers.pop().ok_or("unbalanced-layers")?; }
            D::Image { rect, src, image, opacity, pixelated, .. } if std::sync::Arc::ptr_eq(image, target) => {
                let Some(a) = origin else { fallback!("transformed-video", index) };
                // A scaled video is placed by the transform, unsnapped.
                let dest = if a.0 == 1.0 && a.1 == 1.0 { image_rect(map_rect(a, *rect)) } else { map_rect(a, *rect) };
                // A child frame's raster drawn 1:1 lands on whole device pixels (see paint),
                // cropped to the device extent of the box.
                let mut frame_src = None;
                let dest = match (image.frame_raster, a.0 == 1.0 && a.1 == 1.0) {
                    (true, true) => {
                        let r = map_rect(a, *rect);
                        let origin = ((r.x - viewport.x) * scale, (r.y - raster_y) * scale);
                        match frame_extent(origin, (r.w * scale, r.h * scale), image) {
                            Some((x, y, w, h)) => {
                                if w < image.width as f32 || h < image.height as f32 { frame_src = Some(Rect::new(0.0, 0.0, w, h)); }
                                Rect::new(viewport.x + x / scale, raster_y + y / scale, w / scale, h / scale)
                            }
                            None => dest,
                        }
                    }
                    _ => dest,
                };
                let visible = dest.intersect(&clip);
                if plane.is_some() { fallback!("multiple-images", index); }
                masked = irregular;
                if !layers.is_empty() || *opacity != 1.0 { fallback!("video-opacity-group", index); }
                if visible.is_empty() { fallback!("outside-viewport", index); }
                let device = |v: f32, origin: f32| (v - origin) * scale;
                let left = device(visible.x, viewport.x).floor();
                let top = device(visible.y, raster_y).floor();
                let right = device(visible.right(), viewport.x).ceil();
                let bottom = device(visible.bottom(), raster_y).ceil();
                let device_clip = Rect::new(left, top, right - left, bottom - top);
                let visible = Rect::new(viewport.x + left / scale, raster_y + top / scale,
                    device_clip.w / scale, device_clip.h / scale);
                // The normal image painter treats near-full crops as full.
                let src = if let Some(cropped) = frame_src { cropped } else if src.x <= 0.0 && src.y <= 0.0 && (src.w - image.width as f32).abs() < 0.5 &&
                    (src.h - image.height as f32).abs() < 0.5 {
                    Rect::new(0.0, 0.0, image.width as f32, image.height as f32)
                } else { *src };
                if !*pixelated && (src.w > 4.0 * dest.w * scale || src.h > 4.0 * dest.h * scale) { fallback!("heavy-downscale", index); }
                target_index = index;
                video_depth = own_irregular.len();
                plane = Some(VideoPlane { dest, src, clip: visible, pixelated: *pixelated, foreground: None, edges: Default::default(), clipped: Default::default(), device_clip, raster_offset_y: raster_y - viewport.y, backdrops: Default::default(), group: None });
            }
            _ => {
                let Some(v) = &plane else { continue };
                let in_group = split.is_some_and(|(a, b, _)| index >= a && index < b);
                if matches!(item, D::LayerBlend(_) | D::LayerMask(_)) {
                    if layers.last().is_some_and(|r| r.intersect(&v.clip).is_empty()) { continue; }
                    fallback!("mask-or-blend", index);
                }
                if clip.intersect(&v.clip).is_empty() { continue; }
                // The normal foreground painter replays affine transforms.
                // Include ink conservatively if a simple translated bounding
                // box is unavailable (glyph overhang, a rotated control).
                if let Some(a) = origin {
                    // (The bounds of a text are generous: they hold its overhanging ink.)
                    if let Some(bounds) = crate::damage::item_bounds(item) {
                        if map_rect(a, bounds).intersect(&clip).intersect(&v.clip).is_empty() { continue; }
                    }
                }
                if let D::BackdropFilter { rect, radii, filters, svg } = item {
                    use rabbithole_style::FilterOp;
                    let Some(a) = origin else { fallback!("backdrop-transform", index) };
                    if a.0 != 1.0 || a.1 != 1.0 { fallback!("backdrop-scaled", index); }
                    let r = map_rect(a, *rect);
                    // It reads nothing outside its own box.
                    if r.intersect(&v.clip).is_empty() { continue; }
                    if svg.is_some() || filters.iter().any(|f| matches!(f, FilterOp::Url(_) | FilterOp::DropShadow { .. })) { fallback!("backdrop-svg", index); }
                    if filters.len() > MAX_LIVE_FILTERS || !filters.iter().all(filter_in_range) { fallback!("backdrop-range", index); }
                    if !layers.is_empty() { fallback!("backdrop-in-layer", index); }
                    if in_group { fallback!("video-filter-backdrop", index); }
                    // Only the video's rectangle is recomputed (the compositor
                    // clips the filter to it); the page raster already holds
                    // the filtered box everywhere else. A pixel-wise filter
                    // gives the same pixels inside the video whatever the box
                    // does outside it, so such a box may reach past the
                    // picture (a control bar wider than a letterboxed video).
                    // A blur reads, and spreads into, the pixels around each
                    // one: outside the picture those depend on the new
                    // picture too, which the layer cannot refresh, and the
                    // box's own ink outside it is not kept.
                    let inside = |outer: Rect| r.x >= outer.x - 1e-3 && r.y >= outer.y - 1e-3 && r.right() <= outer.right() + 1e-3 && r.bottom() <= outer.bottom() + 1e-3;
                    let spatial = filters.iter().any(|f| matches!(f, FilterOp::Blur(v) if *v != 0.0));
                    if spatial && (!inside(v.clip) || !inside(clip)) { fallback!("backdrop-beyond-video", index); }
                    let base = video_depth.min(own_irregular.len());
                    if own_irregular[base..].iter().any(|&b| b) { fallback!("backdrop-clipped", index); }
                    if backdrops.len() >= MAX_VIDEO_BACKDROPS { fallback!("backdrop-many", index); }
                    // The foreground is one raster painted over the filtered
                    // backdrop: ink painted before this box would be
                    // filtered with the rest, and it is not in the raster
                    // underneath. Other boxes before it count too.
                    if foreground_bounds.iter().any(|b| b.map_or(true, |b| !b.intersect(&r).is_empty())) { fallback!("backdrop-over-foreground", index); }
                    backdrops.push(VideoBackdrop { rect: r.translate(-v.clip.x, -v.clip.y), radii: *radii, filters: filters.clone() });
                    foreground_bounds.push(Some(r));
                    continue;
                }
                match item {
                    // A `filter` group reads nothing of the page below it: it is
                    // rendered alone and composited source-over, like any
                    // other foreground. Only what the offscreen raster over
                    // the video's rectangle cannot reproduce is refused.
                    D::Filtered { bounds, filters, svg, .. } => {
                        use rabbithole_style::FilterOp;
                        if svg.is_some() || filters.iter().any(|f| matches!(f, FilterOp::Url(_))) { fallback!("filter-url", index) }
                        let spatial = filters.iter().any(|f| matches!(f, FilterOp::Blur(v) if *v != 0.0) || matches!(f, FilterOp::DropShadow { .. }));
                        if spatial {
                            // Blur and shadows read their neighbours: the raster
                            // covers the video only, so everything the group
                            // paints must lie inside it (the spread may leave it).
                            let Some(a) = origin else { fallback!("filter-transform", index) };
                            if a.0 != 1.0 || a.1 != 1.0 { fallback!("filter-scaled", index) }
                            let e = crate::filter::spread(filters);
                            let source = map_rect(a, Rect::new(bounds.x + e, bounds.y + e, (bounds.w - 2.0 * e).max(0.0), (bounds.h - 2.0 * e).max(0.0)));
                            let c = v.clip;
                            if source.x < c.x - 1e-3 || source.y < c.y - 1e-3 || source.right() > c.right() + 1e-3 || source.bottom() > c.bottom() + 1e-3 { fallback!("filter-spatial-beyond-video", index) }
                        }
                    }
                    D::Blended { .. } => fallback!("mix-blend-mode", index),
                    D::Isolated { .. } => fallback!("isolated-blend-group", index),
                    D::Transform3d(_) => fallback!("3d-group", index),
                    _ => {}
                }
                if in_group { inner_items.push(index); } else { foreground_items.push(index); }
                // Clips, transforms and fixed scopes paint nothing themselves.
                if matches!(item, D::PushClip(_) | D::PushClipRounded(..) | D::PushClipPath { .. } | D::PopClip | D::PushTransform(_) | D::PopTransform | D::PushFixed | D::PopFixed) { continue; }
                foreground_bounds.push(origin.and_then(|a| crate::damage::item_bounds(item).map(|b| map_rect(a, b))));
            }
        }
    }
    let Some(mut plane) = plane else {
        fn holds(items: &[DisplayItem], target: &std::sync::Arc<rabbithole_gfx::Image>) -> bool {
            items.iter().any(|i| match i {
                DisplayItem::Image { image, .. } => std::sync::Arc::ptr_eq(image, target),
                DisplayItem::Filtered { items, .. } | DisplayItem::Blended { items, .. } | DisplayItem::Isolated { items, .. } => holds(items, target),
                _ => false,
            })
        }
        if list.items.iter().any(|i| matches!(i, D::Filtered { items, .. } | D::Blended { items, .. } | D::Isolated { items, .. } if holds(items, target))) {
            fallback!("video-in-group", list.items.len())
        }
        fallback!("no-top-level-image", list.items.len())
    };
    let device_dest = Rect::new((plane.dest.x - viewport.x) * scale, (plane.dest.y - raster_y) * scale,
        plane.dest.w * scale, plane.dest.h * scale);
    let (near_items, any_fixed) = items_near(&items, target_index, viewport, plane.clip);
    let key = PlaneKey { fonts: font_key, scale, background, clip: plane.clip, dest: device_dest.translate(-plane.device_clip.x, -plane.device_clip.y),
        device_clip: Rect::new(0.0, 0.0, plane.device_clip.w, plane.device_clip.h), fixed: any_fixed.then_some((viewport.x, viewport.y)) };
    let same = kept.as_ref().is_some_and(|k| k.key == key && k.items.len() == near_items.len()
        && k.items.iter().zip(&near_items).all(|(a, b)| a.0 == b.0 && DisplayList::same_fixed_items(std::slice::from_ref(&a.1), std::slice::from_ref(&b.1))));
    if !same { *kept = None; }
    if let Some(k) = kept.as_ref() {
        plane.foreground = k.foreground.clone();
    } else if !foreground_items.is_empty() {
        plane.foreground = RasterForeground::raster(&items, target_index, &foreground_items, plane.clip, viewport, scale, fonts).ok_or("foreground-unrenderable")?;
    }
    if let Some((_, _, filters)) = split {
        // The filter is applied to the composited rectangle: a pixel the
        // video covers only partly mixes in the group's own content below
        // it and the page, which a filter on the group handles differently.
        if masked { fallback!("video-filter-clip", target_index) }
        let inner = if let Some(k) = kept.as_ref() { k.inner.clone() } else if inner_items.is_empty() { None } else {
            RasterForeground::raster(&items, target_index, &inner_items, plane.clip, viewport, scale, fonts).ok_or("foreground-unrenderable")?
        };
        plane.group = Some(std::sync::Arc::new(VideoGroupFilter { filters: filters.to_vec(), inner }));
    }
    if [device_dest.x, device_dest.y, device_dest.right(), device_dest.bottom()].iter().any(|v| v.fract() != 0.0) {
        if split.is_some() { fallback!("video-filter-edges", target_index) }
        match kept.as_ref() {
            Some(k) => plane.edges = k.edges.clone(),
            None => plane.capture_edges(&items, target_index, viewport, scale, fonts, background, device_dest),
        }
    }
    if masked {
        match kept.as_ref() {
            Some(k) => plane.clipped = k.clipped.clone(),
            None => plane.capture_clip_mask(&items, target_index, viewport, scale, fonts, background),
        }
    }
    if kept.is_none() {
        *kept = Some(PlaneRasters { key, items: near_items, foreground: plane.foreground.clone(), inner: plane.group.as_ref().and_then(|g| g.inner.clone()),
            edges: plane.edges.clone(), clipped: plane.clipped.clone() });
    }
    // A box over a pixel the clip leaves partly uncovered would filter the
    // restored mix instead of the page.
    for b in &backdrops {
        let device = Rect::new(b.rect.x * scale, b.rect.y * scale, b.rect.w * scale, b.rect.h * scale);
        if plane.clipped.iter().any(|&(x, y, _, _)| !Rect::new(x as f32, y as f32, 1.0, 1.0).intersect(&device).is_empty()) {
            fallback!("backdrop-rounded", target_index);
        }
    }
    if backdrops.iter().map(|b| b.pixels(scale)).sum::<u64>() > MAX_LIVE_PIXELS { fallback!("backdrop-big", target_index); }
    plane.backdrops = backdrops.into();
    Ok(plane)
}

/// The items that can reach the part `clip` of the page, drawn with that part at the origin (the
/// margin of a tile: glyph ink overhangs its layout bounds).
fn near(clip: Rect) -> Rect {
    Rect::new(-tile::CULL_MARGIN, -tile::CULL_MARGIN, clip.w + 2.0 * tile::CULL_MARGIN, clip.h + 2.0 * tile::CULL_MARGIN)
}

/// Blend `video` over `page` with `coverage` 0..=254 (premultiplied-free RGB).
fn blend_clipped(page: u32, video: u32, coverage: u8) -> u32 {
    let c = coverage as u32;
    let channel = |shift: u32| {
        let (p, v) = ((page >> shift) & 255, (video >> shift) & 255);
        (p * (255 - c) + v * c + 127) / 255
    };
    (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

impl VideoPlane {
    /// Record the pixels of the video rectangle that the enclosing rounded or
    /// path clips do not fully cover, with the page colour under them, so that
    /// `composite` can restore them after painting the rectangular picture.
    fn capture_clip_mask(&mut self, list: &[&DisplayItem], target: usize, viewport: Rect, scale: f32,
        fonts: &dyn TextRaster, background: Color) {
        use DisplayItem as D;
        let clip = self.device_clip;
        let (w, h) = (clip.w as u32, clip.h as u32);
        if w == 0 || h == 0 { return; }
        let fixed = (viewport.x - self.clip.x, viewport.y - self.clip.y);
        let view = near(self.clip);
        let setup = |canvas: &mut Canvas| {
            canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            State::nested(-self.clip.x, -self.clip.y, fixed, gfx_ext_available())
        };
        // Coverage: white fill through the clips replayed up to the video.
        let mut cover = Canvas::new(w, h);
        cover.clear(Color::BLACK);
        let mut state = setup(&mut cover);
        for item in list[..target].iter().copied() {
            if matches!(item, D::PushClip(_) | D::PushClipRounded(..) | D::PushClipPath { .. } | D::PopClip |
                D::PushFixed | D::PopFixed | D::PushTransform(_) | D::PopTransform) {
                paint_item(item, &mut cover, fonts, &mut state, view);
            }
        }
        let fill = D::Rect { rect: Rect::new(-1e5, -1e5, 2e5, 2e5), color: Color::WHITE, radius: 0.0 };
        paint_item(&fill, &mut cover, fonts, &mut state, view);
        // The page underneath: everything painted before the video.
        let mut page = Canvas::new(w, h);
        page.clear(Color::WHITE);
        if background.a != 0 { page.fill_rect(Rect::new(0.0, 0.0, clip.w, clip.h), background); }
        let mut state = setup(&mut page);
        for item in list[..target].iter().copied() { paint_item(item, &mut page, fonts, &mut state, view); }
        let mut out = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) as usize;
                let coverage = ((cover.data[i] >> 8) & 255) as u8;
                if coverage < 255 { out.push((x, y, page.data[i] & 0xffffff, coverage)); }
            }
        }
        self.clipped = out.into();
    }

    /// Page colours of the partially covered device pixels `(x, y, 0x00RRGGBB)`
    /// relative to [`VideoPlane::device_clip`]. For serialization between processes.
    pub fn edges(&self) -> &[(u32, u32, u32)] { &self.edges }

    /// Device pixels `(x, y, 0x00RRGGBB, coverage)` relative to
    /// [`VideoPlane::device_clip`] that an irregular clip leaves partly or
    /// fully uncovered. For serialization between processes.
    pub fn clipped(&self) -> &[ClippedPixel] { &self.clipped }

    /// The plane of a video inside a child frame, for the frame's owner.
    /// The frame's raster (scrolled to `frame_scroll`, this plane being
    /// built for it) is drawn 1:1 with its origin at device pixel `at` of
    /// the owner's raster, which starts at document point `owner_origin`
    /// (`owner_offset_y`: see [`VideoPlane::raster_offset_y`]). Edges, the
    /// irregular clip and the foreground are relative to the device clip,
    /// so they move with it.
    pub fn in_frame(&self, frame_scroll: (f32, f32), at: (f32, f32), owner_origin: (f32, f32), owner_offset_y: f32, scale: f32) -> VideoPlane {
        let from_y = frame_scroll.1 + self.raster_offset_y;
        let map = |r: Rect| Rect::new(owner_origin.0 + ((r.x - frame_scroll.0) * scale + at.0) / scale,
            owner_origin.1 + ((r.y - from_y) * scale + at.1) / scale, r.w, r.h);
        VideoPlane { dest: map(self.dest), clip: map(self.clip), device_clip: self.device_clip.translate(at.0, at.1),
            raster_offset_y: owner_offset_y, ..self.clone() }
    }

    /// Why this plane cannot stay under content that another plane
    /// (a frame's picture) is drawn over: the device `region` of the
    /// raster touches pixels an irregular clip leaves uncovered, or ink
    /// painted above the plane.
    pub fn obstructs(&self, region: Rect) -> Option<&'static str> {
        let (ox, oy) = (self.device_clip.x, self.device_clip.y);
        if self.clipped.iter().any(|&(x, y, _, _)| !Rect::new(ox + x as f32, oy + y as f32, 1.0, 1.0).intersect(&region).is_empty()) {
            return Some("frame-rounded");
        }
        // A group filter would read the frame's picture instead of the video.
        if self.group.is_some() && !self.device_clip.intersect(&region).is_empty() { return Some("frame-filter"); }
        // Filters would read the frame's picture instead of the video.
        let scale = if self.clip.w > 0.0 { self.device_clip.w / self.clip.w } else { 1.0 };
        if self.backdrops.iter().any(|b| !Rect::new(ox + b.rect.x * scale, oy + b.rect.y * scale, b.rect.w * scale, b.rect.h * scale).intersect(&region).is_empty()) {
            return Some("frame-backdrop");
        }
        if let Some(f) = &self.foreground {
            let rows = f.pixels.len() / f.width.max(1);
            let r = region.intersect(&Rect::new(ox, oy, f.width as f32, rows as f32));
            if !r.is_empty() {
                for y in r.y.floor() as usize..r.bottom().ceil() as usize {
                    for x in r.x.floor() as usize..r.right().ceil() as usize {
                        if f.pixels[(y - oy as usize) * f.width + (x - ox as usize)] >> 24 != 0 {
                            return Some("frame-obstructed");
                        }
                    }
                }
            }
        }
        None
    }

    /// The `filter` of a group that contains the video, if any.
    pub fn group_filter(&self) -> Option<&VideoGroupFilter> { self.group.as_deref() }

    /// The `backdrop-filter` boxes over the video, in painting order.
    pub fn backdrops(&self) -> &[VideoBackdrop] { &self.backdrops }

    /// The visible video in device pixels (relative to the raster).
    pub fn device_clip(&self) -> Rect { self.device_clip }

    /// Difference between the first visible raster row and the logical scroll.
    pub fn raster_offset_y(&self) -> f32 { self.raster_offset_y }

    /// Rebuild a plane from its parts (see the accessors); the caller has
    /// validated them. Compositing checks every number it uses.
    #[allow(clippy::too_many_arguments)]
    pub fn from_parts(dest: Rect, src: Rect, clip: Rect, pixelated: bool, foreground: Option<std::sync::Arc<RasterForeground>>,
        edges: Vec<(u32, u32, u32)>, clipped: Vec<ClippedPixel>, device_clip: Rect, raster_offset_y: f32, backdrops: Vec<VideoBackdrop>, group: Option<VideoGroupFilter>) -> VideoPlane {
        VideoPlane { dest, src, clip, pixelated, foreground, edges: edges.into(), clipped: clipped.into(), device_clip, raster_offset_y, backdrops: backdrops.into(), group: group.map(std::sync::Arc::new) }
    }

    fn capture_edges(&mut self, list: &[&DisplayItem], target: usize, viewport: Rect, scale: f32,
        fonts: &dyn TextRaster, background: Color, dest: Rect) {
        let clip = self.device_clip;
        let (w, h) = (clip.w as u32, clip.h as u32);
        if w == 0 || h == 0 { return; }
        let mut coords = Vec::new();
        for y in 0..h {
            let py = clip.y + y as f32;
            if py < dest.y || py + 1.0 > dest.bottom() {
                coords.extend((0..w).map(|x| (x, y)));
            } else {
                if clip.x < dest.x { coords.push((0, y)); }
                if clip.right() > dest.right() && (w > 1 || clip.x >= dest.x) { coords.push((w - 1, y)); }
            }
        }
        if coords.is_empty() { return; }
        // Replay the prefix before the video. The decoded image is translucent
        // only on its perimeter, so retain at most two rows and two columns.
        let mut canvas = Canvas::new(w, h);
        canvas.clear(Color::WHITE);
        if background.a != 0 { canvas.fill_rect(Rect::new(0.0, 0.0, clip.w, clip.h), background); }
        canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
        let fixed = (viewport.x - self.clip.x, viewport.y - self.clip.y);
        let mut state = State::nested(-self.clip.x, -self.clip.y, fixed, gfx_ext_available());
        let view = near(self.clip);
        for item in list[..target].iter().copied() { paint_item(item, &mut canvas, fonts, &mut state, view); }
        self.edges = coords.into_iter().map(|(x, y)| (x, y, canvas.data[(y * w + x) as usize])).collect();
    }

    /// Composite onto the same device grid as the cached page raster. Restore
    /// the background before blending fractional edges of the new picture.
    pub fn composite(&self, canvas: &mut Canvas, pixels: &[u8], size: (u32, u32),
        area: Rect, scroll: (f32, f32), scale: f32) -> bool {
        let dest = Rect::new(area.x + (self.dest.x - scroll.0) * scale,
            area.y + (self.dest.y - (scroll.1 + self.raster_offset_y)) * scale, self.dest.w * scale, self.dest.h * scale);
        let clip = self.device_clip.translate(area.x, area.y);
        let visible = clip.intersect(&area);
        let drawn = canvas.composite_video_with_background(pixels, size, self.src, dest, visible,
            self.pixelated, |canvas| {
                let v = visible.intersect(&Rect::new(0.0, 0.0, canvas.width as f32, canvas.height as f32));
                for &(x, y, color) in self.edges.iter() {
                    let (px, py) = (clip.x + x as f32, clip.y + y as f32);
                    if px >= v.x && px < v.right() && py >= v.y && py < v.bottom() {
                        canvas.data[py as usize * canvas.width as usize + px as usize] = color;
                    }
                }
            });
        if drawn {
            self.restore_clipped(canvas, clip, visible);
            if let Some(g) = &self.group {
                if let Some(inner) = &g.inner { inner.paint(canvas, clip, area); }
                filter_region(canvas, visible, &g.filters);
            }
            self.filter_backdrops(canvas, clip, visible, scale);
            if let Some(foreground) = &self.foreground { foreground.paint(canvas, clip, area); }
        }
        drawn
    }
}

impl VideoPlane {
    /// Apply the plane's `backdrop-filter` boxes, in order, to what is on
    /// the canvas now (the picture, with the page where it does not cover).
    /// Clipped to `visible` (the page area during a resize).
    fn filter_backdrops(&self, canvas: &mut Canvas, clip: Rect, visible: Rect, scale: f32) {
        if self.backdrops.is_empty() || !gfx_ext_available() { return; }
        canvas.push_clip(visible);
        // CSS pixels relative to the device clip, drawn at its place.
        canvas.push_transform([scale, 0.0, 0.0, scale, clip.x, clip.y]);
        let mut left = MAX_LIVE_PIXELS;
        for b in self.backdrops.iter() {
            // (More than a page's own process sends: at another scale, or from one that is not honest.)
            let Some(rest) = left.checked_sub(b.pixels(scale)) else { break };
            left = rest;
            backdrop_filter(b.rect, b.radii, &b.filters, None, canvas, 0.0, 0.0, true);
        }
        canvas.pop_transform();
        canvas.pop_clip();
    }

    /// Put the page back under the pixels an irregular clip does not cover.
    fn restore_clipped(&self, canvas: &mut Canvas, clip: Rect, visible: Rect) {
        let v = visible.intersect(&Rect::new(0.0, 0.0, canvas.width as f32, canvas.height as f32));
        for &(x, y, page, coverage) in self.clipped.iter() {
            let (px, py) = (clip.x + x as f32, clip.y + y as f32);
            if px >= v.x && px < v.right() && py >= v.y && py < v.bottom() {
                let i = py as usize * canvas.width as usize + px as usize;
                canvas.data[i] = blend_clipped(page, canvas.data[i], coverage);
            }
        }
    }
}

/// Apply pixel-wise filter functions to the opaque pixels of `region`.
fn filter_region(canvas: &mut Canvas, region: Rect, filters: &[rabbithole_style::FilterOp]) {
    if !gfx_ext_available() { return; }
    let r = region.intersect(&Rect::new(0.0, 0.0, canvas.width as f32, canvas.height as f32));
    if r.is_empty() { return; }
    let (x0, y0, x1, y1) = (r.x as usize, r.y as usize, r.right() as usize, r.bottom() as usize);
    let (w, h) = (x1 - x0, y1 - y0);
    let cw = canvas.width as usize;
    let mut data = Vec::with_capacity(w * h);
    for y in y0..y1 { data.extend_from_slice(&canvas.data[y * cw + x0..y * cw + x1]); }
    let mut px = crate::filter::from_opaque(&data, w, h);
    crate::filter::apply(&mut px, filters, 1.0);
    for (y, row) in px.px.chunks(w).enumerate() {
        for (x, c) in row.iter().enumerate() {
            let ch = |k: usize| (c[k].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            canvas.data[(y0 + y) * cw + x0 + x] = (ch(0) << 16) | (ch(1) << 8) | ch(2);
        }
    }
}

/// Premultiplied ARGB8 in device pixels, cropped to the visible video.
#[derive(Debug, Clone)]
pub struct RasterForeground {
    width: usize,
    pixels: Vec<u32>,
}

/// Foreground composited over a video plane.
pub type VideoForeground = RasterForeground;

impl RasterForeground {
    /// Row width in pixels and the premultiplied ARGB pixels (a whole
    /// number of rows). For serialization between processes.
    pub fn parts(&self) -> (usize, &[u32]) {
        (self.width, &self.pixels)
    }

    /// Rebuild from [`RasterForeground::parts`]. `None` unless `width` is
    /// non-zero and `pixels` is a non-empty whole number of rows.
    pub fn from_parts(width: usize, pixels: Vec<u32>) -> Option<Self> {
        if width == 0 || pixels.is_empty() || pixels.len() % width != 0 { return None; }
        Some(Self { width, pixels })
    }

    fn raster(list: &[&DisplayItem], target: usize, foreground: &[usize], clip: Rect, viewport: Rect, scale: f32, fonts: &dyn TextRaster) -> Option<Option<std::sync::Arc<Self>>> {
        use DisplayItem as D;
        let (w, h) = ((clip.w * scale).round() as u32, (clip.h * scale).round() as u32);
        if w == 0 || h == 0 { return None; }
        let render = |background| {
            let mut canvas = Canvas::new(w, h);
            canvas.clear(background);
            canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            let fixed = (viewport.x - clip.x, viewport.y - clip.y);
            let mut state = State::nested(-clip.x, -clip.y, fixed, gfx_ext_available());
            let view = near(clip);
            let mut draws = foreground.iter().copied().peekable();
            for (i, &item) in list.iter().enumerate() {
                let geometry = matches!(item, D::PushClip(_) | D::PushClipRounded(..) |
                    D::PushClipPath { .. } | D::PopClip | D::PushFixed | D::PopFixed |
                    D::PushTransform(_) | D::PopTransform);
                let layer = i > target && matches!(item, D::PushLayer(_) | D::PopLayer(_));
                if geometry || layer || draws.next_if_eq(&i).is_some() {
                    paint_item(item, &mut canvas, fonts, &mut state, view);
                }
            }
            canvas.data
        };
        // Source-over onto black gives the premultiplied colour. Onto white
        // it adds (1 - alpha). This also preserves antialiased glyphs.
        let _samples = rabbithole_gfx::canvas_ext::SampleReuse::begin();
        let (layer, any, transparent) = Self::from_backdrops(w, render(Color::BLACK), render(Color::WHITE));
        if std::env::var("RH_MEDIA_STATS").as_deref() == Ok("1") {
            eprintln!("rh_video foreground {w} {h} visible={transparent} ink={any}");
        }
        if !transparent { return None; }
        Some(any.then(|| std::sync::Arc::new(layer)))
    }

    fn from_backdrops(w: u32, mut pixels: Vec<u32>, white: Vec<u32>) -> (Self, bool, bool) {
        let mut any = false;
        let mut transparent = false;
        for (p, w) in pixels.iter_mut().zip(white) {
            let trans = ((w >> 8) & 255).saturating_sub((*p >> 8) & 255);
            let alpha = 255 - trans;
            any |= alpha != 0;
            transparent |= trans != 0;
            *p = (*p & 0xffffff) | alpha << 24;
        }
        (Self { width: w as usize, pixels }, any, transparent)
    }

    /// Restore the page foreground over a freshly drawn video, clipped to
    /// the current page area when the window is being resized.
    pub fn paint(&self, canvas: &mut Canvas, dest: Rect, area: Rect) {
        // Never read outside the band (it may come from another process).
        let rows = self.pixels.len() / self.width.max(1);
        let band = Rect::new(dest.x, dest.y, self.width as f32, rows as f32);
        let clip = dest.intersect(&area).intersect(&band).intersect(&Rect::new(0.0, 0.0, canvas.width as f32, canvas.height as f32));
        if clip.is_empty() { return; }
        let (x0, y0) = (clip.x as usize, clip.y as usize);
        let n = clip.right() as usize - x0;
        for y in y0..clip.bottom() as usize {
            let i = (y as i32 - dest.y as i32) as usize * self.width + (x0 as i32 - dest.x as i32) as usize;
            let j = y * canvas.width as usize + x0;
            for (out, &pixel) in canvas.data[j..j+n].iter_mut().zip(&self.pixels[i..i+n]) {
                let a = pixel >> 24;
                if a == 0 { continue; }
                if a == 255 { *out = pixel & 0xffffff; continue; }
                let channel = |shift: u32| {
                    (((pixel >> shift) & 255) + (((*out >> shift) & 255) * (255 - a) + 127) / 255).min(255)
                };
                *out = (channel(16) << 16) | (channel(8) << 8) | channel(0);
            }
        }
    }
}

/// A tile as [`PageLayer::from_tile_rows`] reads it.
#[derive(Clone, Copy)]
pub enum TileRef<'a> {
    Empty,
    /// Premultiplied ARGB.
    Solid(u32),
    Pixels(&'a [u32]),
}

/// How a [`PageLayer`] moves while the UI scrolls ahead of a repaint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LayerMotion {
    /// Painted in viewport coordinates: it never moves.
    Fixed,
    /// Painted in page-canvas coordinates: it moves with the canvas.
    Scroll,
    /// A sticky box painted in page-canvas coordinates for the page scroll
    /// `at`. It moves by the change of its viewport position, which its
    /// containing block clamps.
    Sticky { patch: crate::display_list::StickyPatch, viewport: (f32, f32), at: (f32, f32) },
}

/// A source-over overlay of the page canvas: fixed or sticky content, or
/// scrolling content painted above them.
pub struct PageLayer {
    bands: Vec<(Rect, RasterForeground)>,
    solids: Vec<SolidBand>,
    pub motion: LayerMotion,
}

impl std::fmt::Debug for PageLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageLayer").field("motion", &self.motion).field("bands", &self.bands.iter().map(|b| b.0).collect::<Vec<_>>()).field("solids", &self.solids.len()).finish()
    }
}

impl PageLayer {
    /// The raster bands (bounds in canvas device px, pixels). Bounded
    /// fixed layers can also contain disjoint [`Self::solid_bands`].
    pub fn band_list(&self) -> &[(Rect, RasterForeground)] {
        &self.bands
    }

    /// Rebuild a layer from [`PageLayer::band_list`] data. `None` unless
    /// every band's bounds are finite and match its pixels exactly
    /// (width = row width, height = number of rows), as `from_rows`
    /// builds them: `paint` relies on it.
    pub fn from_bands(motion: LayerMotion, bands: Vec<(Rect, RasterForeground)>) -> Option<Self> {
        for (r, f) in &bands {
            let (width, pixels) = f.parts();
            let rows = pixels.len() / width;
            if !(r.x.is_finite() && r.y.is_finite()) || r.w != width as f32 || r.h != rows as f32 { return None; }
        }
        Some(Self { bands, solids: Vec::new(), motion })
    }

    /// A layer from the tiles of its `w` x `h` window: window pixel (0, 0)
    /// is at `origin` on the grid of `tile` px tiles `tile_at(col, row)`
    /// gives (premultiplied ARGB). Rows with ink become full-width bands, as
    /// `from_rows` makes them.
    pub fn from_tile_rows<'a>(w: u32, h: u32, origin: (i32, i32), tile: u32, motion: LayerMotion, tile_at: impl Fn(i32, i32) -> TileRef<'a>) -> Self {
        /// Pixels from which a band is tall (1 MiB).
        const TALL_BAND: usize = 256 << 10;
        let mut bands: Vec<(Rect, RasterForeground)> = Vec::new();
        if w == 0 || h == 0 || tile == 0 {
            return Self { bands, solids: Vec::new(), motion };
        }
        let (width, ts) = (w as usize, tile as i64);
        let mut row = vec![0u32; width];
        let mut band: Option<(u32, Vec<u32>)> = None;
        for y in 0..h {
            let gy = origin.1 as i64 + y as i64;
            let (r, ty) = (gy.div_euclid(ts) as i32, gy.rem_euclid(ts) as usize);
            let mut ink = false;
            let mut x = 0usize;
            while x < width {
                let gx = origin.0 as i64 + x as i64;
                let (c, tx) = (gx.div_euclid(ts) as i32, gx.rem_euclid(ts) as usize);
                let n = (tile as usize - tx).min(width - x);
                let out = &mut row[x..x + n];
                match tile_at(c, r) {
                    TileRef::Empty => out.fill(0),
                    TileRef::Solid(p) => { ink |= p >> 24 != 0; out.fill(p); }
                    TileRef::Pixels(px) => {
                        let at = ty * tile as usize + tx;
                        match px.get(at..at + n) {
                            Some(src) => { ink |= src.iter().any(|p| p >> 24 != 0); out.copy_from_slice(src); }
                            None => out.fill(0),
                        }
                    }
                }
                x += n;
            }
            if ink {
                match &mut band {
                    Some((_, px)) => {
                        // A tall band: room for the rows left at once. Doubled row by row, each paint
                        // of a large layer left a chain of blocks behind, and up to half of the last unused.
                        if px.len() + width > px.capacity() && px.len() >= TALL_BAND {
                            px.reserve_exact((h - y) as usize * width);
                        }
                        px.extend_from_slice(&row)
                    }
                    None => band = Some((y, row.clone())),
                }
            } else if let Some((top, mut pixels)) = band.take() {
                if pixels.len() >= TALL_BAND { pixels.shrink_to_fit(); }
                bands.push((Rect::new(0.0, top as f32, width as f32, (pixels.len() / width) as f32), RasterForeground { width, pixels }));
            }
        }
        if let Some((top, mut pixels)) = band {
            if pixels.len() >= TALL_BAND { pixels.shrink_to_fit(); }
            bands.push((Rect::new(0.0, top as f32, width as f32, (pixels.len() / width) as f32), RasterForeground { width, pixels }));
        }
        Self { bands, solids: Vec::new(), motion }
    }

    /// The layer moved by (`dx`, `dy`) device px (whole numbers).
    pub fn offset_by(mut self, dx: f32, dy: f32) -> Self {
        for (r, _) in &mut self.bands {
            *r = r.translate(dx, dy);
        }
        self
    }

    /// Pixel storage including the compact fixed descriptors.
    pub fn approx_bytes(&self) -> usize {
        self.bands.iter().map(|(_, b)| b.pixels.len() * 4).sum::<usize>() + self.solids.len() * SolidBand::BYTES
    }

    /// Only the occupied rows of what `paint` draws on a `w`×`h` canvas
    /// need to cross to the UI.
    pub fn from_paint(w: u32, h: u32, motion: LayerMotion, paint: impl Fn(&mut Canvas)) -> Self {
        Self::from_rows(w, 0, h, motion, paint)
    }

    /// Like [`PageLayer::from_paint`] for the `h` rows from `top` of a
    /// taller canvas (`paint` draws them at the top of its canvas).
    pub fn from_rows(w: u32, top: u32, h: u32, motion: LayerMotion, paint: impl Fn(&mut Canvas)) -> Self {
        if w == 0 || h == 0 {
            return Self { bands: Vec::new(), solids: Vec::new(), motion };
        }
        let profile = item_profile_on();
        // The second pass blends the image samples of the first.
        let _samples = rabbithole_gfx::canvas_ext::SampleReuse::begin();
        let render = |bg| {
            let t = std::time::Instant::now();
            let mut canvas = Canvas::new(w, h);
            canvas.clear(bg);
            if profile { record_phase("~canvas", t); }
            paint(&mut canvas);
            canvas.data
        };
        let (black, white) = (render(Color::BLACK), render(Color::WHITE));
        let t = std::time::Instant::now();
        let (layer, _, _) = RasterForeground::from_backdrops(w, black, white);
        if profile { record_phase("~alpha", t); }
        let t = std::time::Instant::now();
        let bands = Self::bands(w as usize, top, &layer.pixels);
        if profile { record_phase("~bands", t); }
        Self { bands, solids: Vec::new(), motion }
    }

    /// The runs of rows of `pixels` with any ink, `top` rows down.
    fn bands(width: usize, top: u32, pixels: &[u32]) -> Vec<(Rect, RasterForeground)> {
        let mut bands = Vec::new();
        let mut rows = pixels.chunks_exact(width).enumerate().peekable();
        while let Some((first, row)) = rows.next() {
            let occupied = |row: &[u32]| row.iter().any(|p| p >> 24 != 0);
            if !occupied(row) { continue; }
            let mut end = first + 1;
            while rows.next_if(|(_, row)| occupied(row)).is_some() { end += 1; }
            let bounds = Rect::new(0.0, (top as usize + first) as f32, width as f32, (end - first) as f32);
            let pixels = pixels[first * width..end * width].to_vec();
            bands.push((bounds, RasterForeground { width, pixels }));
        }
        bands
    }

    /// Viewport-fixed items, with the viewport as origin.
    pub fn fixed(items: &[DisplayItem], w: u32, h: u32, scale: f32, fonts: &dyn TextRaster) -> Self {
        // A first item that paints every pixel opaquely leaves nothing of
        // what is below: one raster over any backdrop is the layer, and the
        // second raster (over the other backdrop) would equal the first.
        static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let off = *OFF.get_or_init(|| std::env::var_os("RH_NO_OPAQUE_LAYER").is_some());
        if !off && opaque_cover(items, w, h, scale) && w > 0 && h > 0 {
            let t = std::time::Instant::now();
            let mut canvas = Canvas::new(w, h);
            canvas.clear(Color::BLACK);
            if item_profile_on() { record_phase("~canvas", t); }
            canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            paint_items(items, &mut canvas, fonts, 0.0, 0.0, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, 0.0));
            canvas.pop_transform();
            let pixels: Vec<u32> = canvas.data.iter().map(|p| (p & 0xffffff) | 0xff00_0000).collect();
            return Self { bands: vec![(Rect::new(0.0, 0.0, w as f32, h as f32), RasterForeground { width: w as usize, pixels })], solids: Vec::new(), motion: LayerMotion::Fixed };
        }
        Self::from_paint(w, h, LayerMotion::Fixed, |canvas| {
            canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            paint_items(items, canvas, fonts, 0.0, 0.0, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, 0.0));
            canvas.pop_transform();
        })
    }

    /// This fixed layer, painted from `old`, brought up to date for `new`
    /// (same `w`x`h`, scale and fonts) by painting again only the rectangles
    /// where the two differ, such as a canvas that drew. Gives the pixels and
    /// bands [`PageLayer::fixed`] gives for `new`, and the device pixels
    /// painted. `None` when that cannot be promised cheaply: the change is
    /// large, meets a group that reads or spreads over its neighbours, or
    /// puts ink into (or takes all of it from) a row, which would change
    /// the bands. (`RH_NO_FIXED_PATCH=1` always returns `None`.)
    pub fn fixed_patched(&self, old: &[DisplayItem], new: &[DisplayItem], w: u32, h: u32, scale: f32, fonts: &dyn TextRaster) -> Option<(Self, u64)> {
        static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *OFF.get_or_init(|| std::env::var_os("RH_NO_FIXED_PATCH").is_some()) { return None; }
        // Images drawn with the quicker scaling may differ outside the damage.
        if self.motion != LayerMotion::Fixed || w == 0 || h == 0 || fast_images().is_some() { return None; }
        let width = w as usize;
        let whole_rows = |(r, f): &(Rect, RasterForeground)| r.x == 0.0 && f.width == width && r.y >= 0.0 && r.y.fract() == 0.0 && r.bottom() <= h as f32;
        if !self.bands.iter().all(whole_rows) { return None; }
        let damage = crate::damage::items_damage(old, new, (0.0, 0.0))?;
        if group_meets(old, &damage) || group_meets(new, &damage) { return None; }
        let mut rects = Vec::with_capacity(damage.len());
        let mut area = 0u64;
        for r in &damage {
            let edge = |v: f32, max: u32| v.clamp(0.0, max as f32) as u32;
            let (x0, y0) = (edge((r.x * scale).floor(), w), edge((r.y * scale).floor(), h));
            let (x1, y1) = (edge((r.right() * scale).ceil(), w), edge((r.bottom() * scale).ceil(), h));
            if x0 >= x1 || y0 >= y1 { continue; }
            area += u64::from(x1 - x0) * u64::from(y1 - y0);
            rects.push((x0, y0, x1 - x0, y1 - y0));
        }
        if area * 2 > u64::from(w) * u64::from(h) { return None; }
        let mut bands: Vec<(Rect, RasterForeground)> = self.bands.iter()
            .map(|(r, f)| (*r, RasterForeground { width: f.width, pixels: f.pixels.clone() })).collect();
        let view = tile::TileView::layer(scale, (0.0, 0.0));
        for (x, y, rw, rh) in rects {
            let pixels = tile::raster_layer_pixels(new, None, tile::TileRect::new(x as i32, y as i32, rw, rh), &view, fonts);
            for (row, src) in (y..y + rh).zip(pixels.chunks_exact(rw as usize)) {
                // Compact fills have no pixels to patch.
                if self.solids.iter().any(|s| { let (top, rows, ..) = s.parts(); row >= top && row < top + rows }) { return None; }
                let inked = |p: &[u32]| p.iter().any(|p| p >> 24 != 0);
                match bands.iter_mut().find(|(r, _)| row >= r.y as u32 && row < r.bottom() as u32) {
                    Some((r, f)) => {
                        let at = (row - r.y as u32) as usize * width;
                        f.pixels[at + x as usize..at + (x + rw) as usize].copy_from_slice(src);
                        if !inked(&f.pixels[at..at + width]) { return None; }
                    }
                    None if inked(src) => return None,
                    None => {}
                }
            }
        }
        Some((Self { bands, solids: self.solids.clone(), motion: self.motion }, area))
    }

    /// Viewport-fixed items start with an opaque rectangle that covers the
    /// whole `w`x`h` canvas (nothing before it, no clip around it).
    #[doc(hidden)]
    pub fn fixed_is_opaque(items: &[DisplayItem], w: u32, h: u32, scale: f32) -> bool {
        opaque_cover(items, w, h, scale)
    }

    /// Like `fixed`, but bound the scratch rasters and count only rows
    /// with ink against the output budget. A viewport-sized element with
    /// a small button in a corner can still be a very small layer.
    /// Return `None` if it needs the single-canvas path instead.
    pub fn fixed_bounded(items: &[DisplayItem], w: u32, h: u32, scale: f32, fonts: &dyn TextRaster, mut bytes: usize) -> Option<Self> {
        if w == 0 || h == 0 {
            return Some(Self { bands: Vec::new(), solids: Vec::new(), motion: LayerMotion::Fixed });
        }
        // An effect can sample on the other side of a strip boundary.
        // Keep its full input, including pixels in earlier layers.
        use DisplayItem::*;
        if items.iter().any(|item| matches!(item, Filtered { .. } | BackdropFilter { .. } | LayerBlend(_) |
            Blended { .. } | Isolated { .. } | Transform3d(_) | LayerMask(_) | MaskComposite(_))) {
            return None;
        }
        // At most 1 MiB per black/white scratch surface.
        let rows = (256 * 1024 / w).min(256);
        if rows == 0 { return None; }
        let mut bands = Vec::new();
        let mut solids = Vec::new();
        let mut work = SolidBudget::default();
        let mut top = 0;
        while top < h {
            let count = rows.min(h - top);
            let strip = Self::from_rows(w, top, count, LayerMotion::Fixed, |canvas| {
                canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, -(top as f32)]);
                // Local item bounds and transformed culling regions use
                // different coordinates. The strip canvas clips both.
                let view = rabbithole_gfx::Rect::new(-1e7, -1e7, 2e7, 2e7);
                paint_items(items, canvas, fonts, 0.0, 0.0, view, (0.0, 0.0));
                canvas.pop_transform();
            });
            for (bounds, band) in strip.bands {
                // Once the compact work allowance is full, a final
                // strip may still fit as ordinary pre-rendered pixels.
                if let Some(fill) = SolidBand::uniform(bounds, &band).filter(|b| work.charge(*b).is_some()) {
                    bytes = bytes.checked_sub(SolidBand::BYTES)?;
                    solids.push(fill);
                } else {
                    bytes = bytes.checked_sub(band.pixels.len() * 4)?;
                    bands.push((bounds, band));
                }
            }
            top += count;
        }
        Some(Self { bands, solids, motion: LayerMotion::Fixed })
    }

    /// Where the effects of a [`PageLayer::fixed_backdrop`] run draw, in
    /// device pixels: the whole viewport when that is not known.
    pub fn fixed_backdrop_regions(items: &[DisplayItem], w: u32, h: u32, scale: f32) -> Vec<Rect> {
        let full = Rect::new(0.0, 0.0, w as f32, h as f32);
        match backdrop_regions(items) {
            Some(regions) => regions.into_iter().map(|r| Rect::new(r.x * scale, r.y * scale, r.w * scale, r.h * scale).intersect(&full)).filter(|r| !r.is_empty()).collect(),
            None => vec![full],
        }
    }

    /// The pixels of `below` that [`PageLayer::fixed_backdrop`] depends on:
    /// the same items over the same ones give the same layer. (An effect
    /// reads only inside its box, whose edges snap to device pixels.)
    pub fn fixed_backdrop_reads(items: &[DisplayItem], scale: f32, below: &Canvas) -> Vec<u32> {
        let (w, h) = (below.width as usize, below.height as usize);
        let mut out = Vec::new();
        for r in Self::fixed_backdrop_regions(items, below.width, below.height, scale) {
            let (x0, x1) = ((r.x.floor() as usize).saturating_sub(2), (r.right().ceil() as usize + 2).min(w));
            for y in (r.y.floor() as usize).saturating_sub(2)..(r.bottom().ceil() as usize + 2).min(h) {
                out.extend_from_slice(&below.data[y * w + x0..y * w + x1]);
            }
        }
        out
    }

    /// The pixels (premultiplied ARGB, row-major) that `items` paint in the
    /// `w`x`h` device px from (`x`, `y`) of the canvas a layer with `motion`
    /// is painted on: that of the page at `origin`, or the viewport for a
    /// fixed layer. `below` is the opaque colour under them, if there is one.
    /// The same pixels as in the whole layer.
    #[allow(clippy::too_many_arguments)]
    pub fn region(items: &[DisplayItem], (x, y): (i32, i32), (w, h): (u32, u32), scale: f32, fonts: &dyn TextRaster, origin: (f32, f32), fixed_origin: (f32, f32), motion: LayerMotion, below: Option<[Color; 2]>) -> Vec<u32> {
        let (origin, fixed_origin) = if motion == LayerMotion::Fixed { ((0.0, 0.0), (0.0, 0.0)) } else { (origin, fixed_origin) };
        let shift = sticky_shift(motion, origin, scale);
        let view = Rect::new((x as f32 - shift.0) / scale - 2.0, (y as f32 - shift.1) / scale - 2.0, w as f32 / scale + 4.0, h as f32 / scale + 4.0);
        let render = |fills: &[Color]| {
            let mut canvas = Canvas::new(w, h);
            for &fill in fills { canvas.fill_rect(Rect::new(0.0, 0.0, w as f32, h as f32), fill); }
            canvas.origin = (x, y);
            canvas.push_surface_transform([scale, 0.0, 0.0, scale, shift.0, shift.1]);
            paint_items(items, &mut canvas, fonts, origin.0, origin.1, view, fixed_origin);
            canvas.pop_transform();
            canvas.data
        };
        match below {
            Some(fills) => render(&fills).into_iter().map(|p| p | 0xff00_0000).collect(),
            None => RasterForeground::from_backdrops(w, render(&[Color::BLACK]), render(&[Color::WHITE])).0.pixels,
        }
    }

    /// What the effects of a [`PageLayer::fixed_backdrop`] run give over `below`: the part of the
    /// viewport painted (whole device px) and its pixels. Only what lies in `regions` (the
    /// [`PageLayer::fixed_backdrop_regions`]) belongs to the layer, opaque; the rest of the
    /// layer does not depend on what is below. `None`: the effects cover the viewport.
    pub fn fixed_backdrop_effects(items: &[DisplayItem], regions: &[Rect], scale: f32, fonts: &dyn TextRaster, below: &Canvas) -> Option<(Rect, Vec<u32>)> {
        let full = Rect::new(0.0, 0.0, below.width as f32, below.height as f32);
        if regions.is_empty() || regions.iter().any(|r| r.x <= 0.0 && r.y <= 0.0 && r.right() >= full.w && r.bottom() >= full.h) {
            return None;
        }
        let drawn = regions.iter().skip(1).fold(regions[0], |a, r| a.union(r));
        // (Two pixels more: the effects snap their boxes to device pixels.)
        let area = Rect::new(drawn.x.floor() - 2.0, drawn.y.floor() - 2.0, drawn.w.ceil() + 5.0, drawn.h.ceil() + 5.0).intersect(&full);
        let (x0, y0, w, h) = (area.x as usize, area.y as usize, area.w as usize, area.h as usize);
        let mut page = Canvas::new(w as u32, h as u32);
        for y in 0..h {
            let from = (y0 + y) * below.width as usize + x0;
            page.data[y * w..(y + 1) * w].copy_from_slice(&below.data[from..from + w]);
        }
        page.origin = (x0 as i32, y0 as i32);
        page.push_surface_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
        paint_items(items, &mut page, fonts, 0.0, 0.0, full, (0.0, 0.0));
        page.pop_transform();
        Some((area, page.data))
    }

    /// Viewport-fixed items that read the pixels below them, painted over
    /// `below` (the page as shown at the frame's scroll, `w`×`h`). Where
    /// such an effect draws, the layer is opaque: a snapshot of its result
    /// that stays in place until the next repaint.
    /// `before`: the layer the same items gave at the same size and scale
    /// over other pixels. Only what the effects draw is painted again then.
    pub fn fixed_backdrop(items: &[DisplayItem], w: u32, h: u32, scale: f32, fonts: &dyn TextRaster, below: &Canvas, before: Option<&PageLayer>) -> Self {
        let full = Rect::new(0.0, 0.0, w as f32, h as f32);
        let regions = Self::fixed_backdrop_regions(items, w, h, scale);
        let mut page = Canvas::new(w, h);
        page.data.copy_from_slice(&below.data[..(w * h) as usize]);
        // Nothing of this paint is used outside the regions. (Two pixels
        // more: the effects snap their boxes to device pixels.)
        let drawn = regions.iter().skip(1).fold(regions.first().copied().unwrap_or_default(), |a, r| a.union(r));
        page.push_clip(Rect::new(drawn.x.floor() - 2.0, drawn.y.floor() - 2.0, drawn.w.ceil() + 5.0, drawn.h.ceil() + 5.0).intersect(&full));
        page.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
        paint_items(items, &mut page, fonts, 0.0, 0.0, full, (0.0, 0.0));
        page.pop_transform();
        page.pop_clip();
        let width = w as usize;
        let covers = |r: &Rect| r.x <= 0.0 && r.y <= 0.0 && r.right() >= full.w && r.bottom() >= full.h;
        if regions.iter().any(covers) {
            // (A full-viewport overlay: the snapshot is all there is.)
            for p in &mut page.data { *p |= 0xff00_0000; }
            return Self { bands: vec![(full, RasterForeground { width, pixels: page.data })], solids: Vec::new(), motion: LayerMotion::Fixed };
        }
        // Effects only change their regions, which the snapshot replaces:
        // the transparent layer is painted without them. (Over other pixels
        // it is the same there, so `before` serves as well.)
        let plain = |canvas: &mut Canvas| {
            let plain: Vec<DisplayItem> = items.iter()
                .filter(|i| !matches!(i, DisplayItem::BackdropFilter { .. } | DisplayItem::LayerBlend(_) | DisplayItem::Blended { .. }))
                .cloned().collect();
            canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            paint_items(&plain, canvas, fonts, 0.0, 0.0, full, (0.0, 0.0));
            canvas.pop_transform();
        };
        let mut layer = match before {
            Some(b) => Self { bands: b.bands.clone(), solids: b.solids.clone(), motion: LayerMotion::Fixed },
            None => Self::from_paint(w, h, LayerMotion::Fixed, plain),
        };
        // Rows as full-width bands, like the rest of the layer.
        let mut pixels = vec![0u32; width * h as usize];
        for (bounds, band) in &layer.bands {
            let y0 = bounds.y as usize;
            pixels[y0 * width..y0 * width + band.pixels.len()].copy_from_slice(&band.pixels);
        }
        for r in regions {
            let (x0, x1) = (r.x.floor() as usize, (r.right().ceil() as usize).min(width));
            for y in r.y.floor() as usize..(r.bottom().ceil() as usize).min(h as usize) {
                for x in x0..x1 {
                    pixels[y * width + x] = page.data[y * width + x] & 0xffffff | 0xff00_0000;
                }
            }
        }
        layer.bands = Self::bands(width, 0, &pixels);
        layer
    }

    /// Items painted like the page canvas at `origin` (see
    /// [`paint_items`]). A sticky box stuck to the viewport is painted at
    /// its exact viewport position instead, so that it keeps the same
    /// pixels however the canvas origin and the scroll change.
    #[allow(clippy::too_many_arguments)]
    pub fn scrolling(items: &[DisplayItem], w: u32, h: u32, scale: f32, fonts: &dyn TextRaster, origin: (f32, f32), fixed_origin: (f32, f32), motion: LayerMotion) -> Self {
        let shift = sticky_shift(motion, origin, scale);
        // Only raster the rows the run can paint, when they are known.
        let rows = crate::damage::run_bounds(items, origin).map(|b| {
            let y0 = ((b.y * scale + shift.1).floor() - 2.0).clamp(0.0, h as f32) as u32;
            let y1 = ((b.bottom() * scale + shift.1).ceil() + 2.0).clamp(0.0, h as f32) as u32;
            (y0, y1.max(y0))
        });
        let (top, bottom) = rows.unwrap_or((0, h));
        // Culling uses the canvas coordinates before scaling.
        let view = match rows {
            Some(_) => Rect::new(0.0, (top as f32 - shift.1) / scale - 2.0, w as f32, (bottom - top) as f32 / scale + 4.0),
            None => Rect::new(0.0, 0.0, w as f32, h as f32),
        };
        Self::from_rows(w, top, bottom - top, motion, |canvas| {
            if motion == LayerMotion::Scroll {
                Self::paint_scroll_rows(items, canvas, top, bottom, scale, fonts, origin, fixed_origin);
            } else {
                canvas.push_transform([scale, 0.0, 0.0, scale, shift.0, shift.1 - top as f32]);
                paint_items(items, canvas, fonts, origin.0, origin.1, view, fixed_origin);
                canvas.pop_transform();
            }
        })
    }

    /// Raster document rows on the same sampling grid for full and partial
    /// paints. Wide blurs sample blocks aligned to the surface origin. A
    /// translated strip alone would restart their grid at each damage edge.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_scroll_rows(items: &[DisplayItem], canvas: &mut Canvas, top: u32, bottom: u32, scale: f32, fonts: &dyn TextRaster, origin: (f32, f32), fixed_origin: (f32, f32)) {
        let y = origin.1 * scale;
        // With a device-aligned origin, keep the items in document space.
        // Subtracting fractional CSS scroll positions before scaling can
        // change the coverage of an edge by a rounding step on each move.
        let aligned = (y - y.round()).abs() < 1e-3 && y.abs() <= 8_388_608.;
        let offset = if aligned { y.round() as i32 } else { 0 };
        canvas.origin = (0, offset + top as i32);
        canvas.push_surface_transform([scale, 0., 0., scale, 0., 0.]);
        let view = Rect::new(0., canvas.origin.1 as f32 / scale - 2., canvas.width as f32 / scale, (bottom - top) as f32 / scale + 4.);
        let scroll = if aligned { 0. } else { origin.1 };
        paint_items(items, canvas, fonts, origin.0, scroll, view, (fixed_origin.0, fixed_origin.1 + origin.1 - scroll));
        canvas.pop_transform();
    }

    /// A page-scrolled sticky run that reads the pixels below it (see
    /// [`PageLayer::fixed_backdrop`]), painted over `below`: the page
    /// canvas at `origin` with the layers under the run. Where such an
    /// effect draws, the layer is a snapshot that moves with the box until
    /// the next repaint.
    #[allow(clippy::too_many_arguments)]
    pub fn scrolling_backdrop(items: &[DisplayItem], w: u32, h: u32, scale: f32, fonts: &dyn TextRaster, origin: (f32, f32), fixed_origin: (f32, f32), motion: LayerMotion, below: &Canvas) -> Self {
        Self::scrolling_backdrop_rows(items, w, h, scale, fonts, origin, fixed_origin, motion, |top, bottom| {
            let from = top as usize * w as usize;
            let to = bottom as usize * w as usize;
            Canvas::from_pixels(w, bottom - top, below.data[from..to].to_vec())
        })
    }

    /// Like [`Self::scrolling_backdrop`], requesting only the rows of the
    /// layers below that this run can read. A short sticky bar should not
    /// require copying, blending and clearing several screens on each tick.
    #[allow(clippy::too_many_arguments)]
    pub fn scrolling_backdrop_rows(items: &[DisplayItem], w: u32, h: u32, scale: f32, fonts: &dyn TextRaster, origin: (f32, f32), fixed_origin: (f32, f32), motion: LayerMotion, below: impl FnOnce(u32, u32) -> Canvas) -> Self {
        let shift = sticky_shift(motion, origin, scale);
        let full = Rect::new(0.0, 0.0, w as f32, h as f32);
        let regions: Vec<Rect> = match backdrop_regions(items) {
            Some(regions) => regions.into_iter()
                .map(|r| Rect::new((r.x - origin.0) * scale + shift.0, (r.y - origin.1) * scale + shift.1, r.w * scale, r.h * scale).intersect(&full))
                .filter(|r| !r.is_empty()).collect(),
            None => vec![crate::damage::run_bounds(items, origin)
                .map(|b| Rect::new(0.0, b.y * scale + shift.1, w as f32, b.h * scale).intersect(&full))
                .unwrap_or(full)],
        };
        let plain: Vec<DisplayItem> = items.iter()
            .filter(|i| !matches!(i, DisplayItem::BackdropFilter { .. } | DisplayItem::LayerBlend(_) | DisplayItem::Blended { .. }))
            .cloned().collect();
        let layer = Self::scrolling(&plain, w, h, scale, fonts, origin, fixed_origin, motion);
        if regions.is_empty() { return layer; }
        // Keep the entire run, including decoration outside the filter.
        // Fall back to the full canvas for uncertain effects and transforms.
        // The extra two device pixels cover snapping at a fractional scale.
        let (mut top, mut bottom) = crate::damage::run_bounds(items, origin).map_or((0, h), |r| (
            (r.y * scale + shift.1 - 2.).floor().clamp(0., h as f32) as u32,
            (r.bottom() * scale + shift.1 + 2.).ceil().clamp(0., h as f32) as u32,
        ));
        for r in regions.iter().chain(layer.bands.iter().map(|(r, _)| r)) {
            top = top.min(r.y.floor().max(0.) as u32);
            bottom = bottom.max((r.bottom().ceil() as u32).min(h));
        }
        if top >= bottom { return layer; }
        let mut page = below(top, bottom);
        assert_eq!((page.width, page.height), (w, bottom - top));
        page.origin = (0, top as i32);
        page.push_surface_transform([scale, 0.0, 0.0, scale, shift.0, shift.1]);
        paint_items(items, &mut page, fonts, origin.0, origin.1, full, fixed_origin);
        page.pop_transform();
        let width = w as usize;
        let mut pixels = vec![0u32; page.data.len()];
        for (bounds, band) in &layer.bands {
            let y0 = bounds.y as usize - top as usize;
            pixels[y0 * width..y0 * width + band.pixels.len()].copy_from_slice(&band.pixels);
        }
        for r in regions {
            let (x0, x1) = (r.x.max(0.0).floor() as usize, (r.right().ceil() as usize).min(width));
            for y in r.y.max(0.0).floor() as usize..(r.bottom().ceil() as usize).min(h as usize) {
                let row = (y - top as usize) * width;
                for x in x0..x1 {
                    pixels[row + x] = page.data[row + x] | 0xff00_0000;
                }
            }
        }
        Self { bands: Self::bands(width, top, &pixels), solids: Vec::new(), motion }
    }

    /// A document-anchored layer (see [`LayerMotion::Scroll`]) after its
    /// `w`x`h` canvas moved by `dy` device rows (rows `y + dy` of the old
    /// canvas are now at `y`): the old pixels, shifted, with the (sorted,
    /// disjoint) row ranges `rows` painted again by `paint(canvas, top,
    /// bottom)`, which draws those canvas rows at the top of `canvas`. Equal
    /// to painting the whole layer when `rows` covers everything that
    /// changed or came into view.
    pub fn shifted(&self, w: u32, h: u32, dy: i64, rows: &[(u32, u32)], paint: impl Fn(&mut Canvas, u32, u32)) -> Self {
        // Only scrolling layers are shifted. If a fixed layer is ever
        // repurposed, repaint it instead of dropping its uniform rows.
        if !self.solids.is_empty() {
            return Self::from_paint(w, h, self.motion, |canvas| paint(canvas, 0, h));
        }
        let width = w as usize;
        // The row ranges that keep their old pixels.
        let mut keep: Vec<(i64, i64)> = Vec::new();
        let mut at = 0i64;
        for &(a, b) in rows {
            if i64::from(a) > at { keep.push((at, i64::from(a))); }
            at = at.max(i64::from(b));
        }
        if at < i64::from(h) { keep.push((at, i64::from(h))); }
        let mut bands = Vec::new();
        if width > 0 {
            for (bounds, band) in &self.bands {
                let y0 = bounds.y as i64 - dy;
                let y1 = y0 + (band.pixels.len() / width) as i64;
                for &(from, to) in &keep {
                    let (a, b) = (y0.max(from), y1.min(to));
                    if a < b {
                        let pixels = band.pixels[(a - y0) as usize * width..(b - y0) as usize * width].to_vec();
                        bands.push((Rect::new(0.0, a as f32, w as f32, (b - a) as f32), RasterForeground { width, pixels }));
                    }
                }
            }
        }
        for &(a, b) in rows {
            if a < b {
                bands.extend(Self::from_rows(w, a, b - a, self.motion, |canvas| paint(canvas, a, b)).bands);
            }
        }
        Self { bands, solids: Vec::new(), motion: self.motion }
    }

    pub fn is_empty(&self) -> bool {
        self.bands.is_empty() && self.solids.is_empty()
    }

    /// The device rows with ink, as sorted `(top, bottom)` ranges of the
    /// layer's own coordinates (compact fills excluded).
    pub fn ink_rows(&self) -> Vec<(i64, i64)> {
        let mut rows: Vec<(i64, i64)> = self.bands.iter()
            .map(|(b, f)| (b.y as i64, b.y as i64 + (f.pixels.len() / f.width.max(1)) as i64))
            .collect();
        rows.sort_unstable();
        rows
    }

    /// This sticky layer, painted on a canvas at `from` (`from_h` rows),
    /// moved to a canvas at `to` (`to_h` rows) for the page scroll of
    /// `motion` without painting it again. `items` are the run it was
    /// painted from. Only when the box moves by whole device rows with
    /// the same sub-pixel phase, horizontally not at all, and its ink lay
    /// wholly inside the old canvas: then a fresh raster has the same
    /// pixels at the new place.
    #[allow(clippy::too_many_arguments)]
    pub fn sticky_moved(&self, items: &[DisplayItem], from: (f32, f32), from_h: u32, to: (f32, f32), to_h: u32, motion: LayerMotion, scale: f32) -> Option<Self> {
        let (LayerMotion::Sticky { patch: p0, viewport: v0, at: a0 }, LayerMotion::Sticky { patch: p1, viewport: v1, at: a1 }) = (self.motion, motion) else { return None };
        if p0 != p1 || v0 != v1 || !self.solids.is_empty() || p0.port.is_some() { return None; }
        let d0 = p0.offset(Rect::new(a0.0, a0.1, v0.0, v0.1));
        let d1 = p1.offset(Rect::new(a1.0, a1.1, v1.0, v1.1));
        let (s0, s1) = (sticky_shift(self.motion, from, scale), sticky_shift(motion, to, scale));
        let dx = ((d1.0 - d0.0) - (to.0 - from.0)) * scale + s1.0 - s0.0;
        let dy = ((d1.1 - d0.1) - (to.1 - from.1)) * scale + s1.1 - s0.1;
        let rows = dy.round();
        if !(dx.abs() < 1e-3 && (dy - rows).abs() < 1e-3 && rows.abs() < 16384.0) { return None; }
        let b = crate::damage::run_bounds(items, from)?;
        if !(b.y * scale + s0.1 - 2.0 >= 0.0 && b.bottom() * scale + s0.1 + 2.0 <= from_h as f32) { return None; }
        let rows = rows as i64;
        let mut bands = Vec::new();
        for (bounds, band) in &self.bands {
            let width = band.width.max(1);
            let y0 = bounds.y as i64 + rows;
            let y1 = y0 + (band.pixels.len() / width) as i64;
            let (a, b) = (y0.max(0), y1.min(i64::from(to_h)));
            if a < b {
                let pixels = band.pixels[(a - y0) as usize * width..(b - y0) as usize * width].to_vec();
                bands.push((Rect::new(bounds.x, a as f32, width as f32, (b - a) as f32), RasterForeground { width, pixels }));
            }
        }
        Some(Self { bands, solids: Vec::new(), motion })
    }

    /// The same layer with each raster band narrowed to its columns with
    /// ink: less to send and to composite where content is narrower than
    /// the canvas. A layer with compact fills keeps full-width bands, as
    /// its encoding requires.
    pub fn cropped(&self) -> Self {
        let keep = !self.solids.is_empty();
        let bands = self.bands.iter().filter_map(|(bounds, band)| {
            if keep { return Some((*bounds, RasterForeground { width: band.width, pixels: band.pixels.clone() })); }
            let width = band.width.max(1);
            let (mut x0, mut x1) = (width, 0);
            for row in band.pixels.chunks_exact(width) {
                if let Some(first) = row[..x0.min(width)].iter().position(|p| p >> 24 != 0) { x0 = first; }
                if let Some(last) = row[x1.min(width)..].iter().rposition(|p| p >> 24 != 0) { x1 = x1.min(width) + last + 1; }
            }
            if x0 >= x1 { return None; }
            if x0 == 0 && x1 == width { return Some((*bounds, RasterForeground { width, pixels: band.pixels.clone() })); }
            let pixels: Vec<u32> = band.pixels.chunks_exact(width).flat_map(|row| row[x0..x1].iter().copied()).collect();
            Some((Rect::new(bounds.x + x0 as f32, bounds.y, (x1 - x0) as f32, bounds.h), RasterForeground { width: x1 - x0, pixels }))
        }).collect();
        Self { bands, solids: self.solids.clone(), motion: self.motion }
    }

    /// Composite the rows of a raster-only layer outside `keep` onto
    /// `canvas`, with the layer's origin at the canvas origin, and return
    /// the rows inside `keep` as a layer of the same motion. `keep` holds
    /// sorted, disjoint device row ranges. `None` (nothing composited) if
    /// the layer has compact fills.
    pub fn merge_rows_outside(&self, canvas: &mut Canvas, keep: &[(i64, i64)]) -> Option<Self> {
        if !self.solids.is_empty() {
            return None;
        }
        let mut bands = Vec::new();
        for (bounds, band) in &self.bands {
            let width = band.width;
            let y0 = bounds.y as i64;
            let y1 = y0 + (band.pixels.len() / width.max(1)) as i64;
            let mut merge = |a: i64, b: i64, canvas: &mut Canvas| {
                if a < b {
                    band.paint(canvas, *bounds, Rect::new(bounds.x, a as f32, width as f32, (b - a) as f32));
                }
            };
            let mut at = y0;
            for &(k0, k1) in keep {
                let (a, b) = (k0.max(at), k1.min(y1));
                if a >= b {
                    if k0 >= y1 { break; }
                    continue;
                }
                merge(at, a, canvas);
                let pixels = band.pixels[(a - y0) as usize * width..(b - y0) as usize * width].to_vec();
                bands.push((Rect::new(bounds.x, a as f32, width as f32, (b - a) as f32), RasterForeground { width, pixels }));
                at = b;
            }
            merge(at, y1, canvas);
        }
        Some(Self { bands, solids: Vec::new(), motion: self.motion })
    }

    /// Where the layer's top-left corner goes (device px) when the page is
    /// presented at `scroll`. `canvas` is where the page canvas goes and
    /// `painted` where it went at the frame's own scroll.
    pub fn position(&self, area: Rect, canvas: (f32, f32), painted: (f32, f32), scroll: (f32, f32), scale: f32) -> (f32, f32) {
        match self.motion {
            LayerMotion::Fixed => (area.x, area.y),
            LayerMotion::Scroll => canvas,
            LayerMotion::Sticky { patch, viewport, at } => {
                // Its viewport position, rounded like the canvas.
                let place = |t: (f32, f32)| {
                    let (dx, dy) = patch.offset(Rect::new(t.0, t.1, viewport.0, viewport.1));
                    (((dx - t.0) * scale).round(), ((dy - t.1) * scale).round())
                };
                let (now, then) = (place(scroll), place(at));
                (painted.0 + now.0 - then.0, painted.1 + now.1 - then.1)
            }
        }
    }

    /// Composite the layer with its top-left corner at `at` (whole device
    /// px), clipped to `area`.
    pub fn paint(&self, dst: &mut Canvas, area: Rect, at: (f32, f32)) {
        for band in &self.solids {
            band.paint(dst, area, at);
        }
        for (bounds, band) in &self.bands {
            band.paint(dst, bounds.translate(at.0, at.1), area);
        }
    }
}

/// Whether a group of `items` (at the top level: a group bounds all it
/// holds) that composites its content as a whole, or reads what is around it,
/// reaches into `damage` (CSS px of a fixed run). 3D groups and `url()`
/// filters count wherever they are. Clips are ignored, which only widens a
/// group.
fn group_meets(items: &[DisplayItem], damage: &[Rect]) -> bool {
    use DisplayItem as D;
    let mut transforms: Vec<Matrix> = vec![[1.0, 0.0, 0.0, 1.0, 0.0, 0.0]];
    for item in items {
        let top = *transforms.last().expect("identity");
        let (bounds, grow) = match item {
            D::PushTransform(m) => { transforms.push(rabbithole_style::multiply_matrix(top, *m)); continue; }
            D::PopTransform => { if transforms.len() > 1 { transforms.pop(); } continue; }
            D::PushLayer(r) => (*r, 0.0),
            D::Blended { bounds, .. } | D::Isolated { bounds, .. } => (*bounds, 0.0),
            D::Filtered { bounds, filters, svg: None, .. } => (*bounds, crate::filter::spread(filters)),
            D::BackdropFilter { rect, filters, svg: None, .. } => (*rect, crate::filter::spread(filters)),
            D::Filtered { .. } | D::BackdropFilter { .. } | D::Transform3d(_) => return true,
            // Blend modes and masks act on the layer around them, which its
            // `PushLayer` has been checked for.
            _ => continue,
        };
        let grown = Rect::new(bounds.x - grow, bounds.y - grow, bounds.w + 2.0 * grow, bounds.h + 2.0 * grow);
        let device = rabbithole_gfx::path::transform_rect_bounds(&top, grown);
        if damage.iter().any(|d| !d.intersect(&device).is_empty()) { return true; }
    }
    false
}

/// Sub-pixel offset that keeps a stuck sticky box at its exact viewport
/// position (see [`PageLayer::scrolling`]).
pub fn sticky_shift(motion: LayerMotion, origin: (f32, f32), scale: f32) -> (f32, f32) {
    match motion {
        LayerMotion::Sticky { patch, viewport, at } => {
            let offset = |x: f32, y: f32| patch.offset(Rect::new(x, y, viewport.0, viewport.1));
            let (d, right, left, down, up) = (offset(at.0, at.1), offset(at.0 + 1.0, at.1), offset(at.0 - 1.0, at.1), offset(at.0, at.1 + 1.0), offset(at.0, at.1 - 1.0));
            let follows = |a: f32, b: f32| (a - b - 1.0).abs() < 1e-3;
            let snap = |o: f32, t: f32| (o - t) * scale - ((o - t) * scale).round();
            let x = if follows(right.0, d.0) || follows(d.0, left.0) { snap(origin.0, at.0) } else { 0.0 };
            let y = if follows(down.1, d.1) || follows(d.1, up.1) { snap(origin.1, at.1) } else { 0.0 };
            (x, y)
        }
        _ => (0.0, 0.0),
    }
}

/// Viewport areas (CSS px) where fixed `items` filter or blend with the
/// pixels below them, or `None` if a transform makes them unknown.
fn backdrop_regions(items: &[DisplayItem]) -> Option<Vec<Rect>> {
    use DisplayItem as D;
    let mut offsets: Vec<(f32, f32)> = Vec::new();
    let mut layers: Vec<Rect> = Vec::new();
    let mut out = Vec::new();
    let at = |offsets: &[(f32, f32)], r: Rect| {
        let (dx, dy) = offsets.iter().fold((0.0, 0.0), |a, o| (a.0 + o.0, a.1 + o.1));
        r.translate(dx, dy)
    };
    for item in items {
        match item {
            D::PushTransform(m) => {
                if (m[0] - 1.0).abs() > 1e-6 || m[1].abs() > 1e-6 || m[2].abs() > 1e-6 || (m[3] - 1.0).abs() > 1e-6 {
                    return None;
                }
                offsets.push((m[4], m[5]));
            }
            D::PopTransform => { offsets.pop(); }
            D::PushLayer(r) => layers.push(at(&offsets, *r)),
            D::PopLayer(_) => { layers.pop(); }
            D::LayerBlend(_) => out.push(*layers.last()?),
            // (The filter reads around its rectangle but only paints inside.)
            D::BackdropFilter { rect, .. } | D::Blended { bounds: rect, .. } => out.push(at(&offsets, *rect)),
            D::Transform3d(g) if g.blend != 0 => return None,
            _ => {}
        }
    }
    Some(out)
}

fn style_code(s: BorderStyle) -> u8 {
    match s {
        BorderStyle::None | BorderStyle::Hidden => 0,
        BorderStyle::Solid => 0,
        BorderStyle::Dashed => 1,
        BorderStyle::Dotted => 2,
        BorderStyle::Double => 3,
        BorderStyle::Groove => 6,
        BorderStyle::Ridge => 7,
    }
}

/// Whether the extended canvas / font API (gradients, radii, layers, web
/// fonts) is implemented in the linked gfx crate. Probed once.
pub(crate) fn gfx_ext_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let probe = std::panic::catch_unwind(|| {
            let mut c = Canvas::new(1, 1);
            c.push_transform(rabbithole_gfx::IDENTITY);
            c.pop_transform();
            let _ = c.map_point(Point { x: 0.0, y: 0.0 });
        });
        probe.is_ok()
    })
}

/// Whether `FontContext::select_family` & co. are implemented.
pub(crate) fn font_ext_available(fonts: &FontContext) -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let probe = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let f = fonts.select(rabbithole_gfx::Family::Sans, 400, false);
            let _ = fonts.needs_synthetic_italic(f, false);
            let _ = fonts.select_family(&[], rabbithole_gfx::Family::Sans, 400, false);
        }));
        probe.is_ok()
    })
}

fn uniform_radius(r: &Radii) -> Option<f32> {
    let (h, v) = r[0];
    if (h - v).abs() > 0.01 {
        return None;
    }
    if r.iter().all(|(a, b)| (*a - h).abs() < 0.01 && (*b - v).abs() < 0.01) {
        Some(h)
    } else {
        None
    }
}

/// Snap a box to device pixels like Blink does when painting boxes (edges
/// rounded to the nearest pixel), so adjacent boxes at fractional offsets
/// do not leave antialiased seams. Under a transform only when it maps
/// the pixel grid onto itself (mirrors, offsets).
fn snap(r: Rect, canvas: &Canvas) -> Rect {
    let m = canvas.transform();
    if !is_unit_shift(&m) {
        // Under mirrors / offsets the pixel grid maps onto itself: snap
        // the device rect and map it back.
        if m[1] == 0.0 && m[2] == 0.0 && m[0].abs() == 1.0 && m[3].abs() == 1.0 {
            let (ax, bx) = (m[0] * r.x + m[4], m[0] * (r.x + r.w) + m[4]);
            let (ay, by) = (m[3] * r.y + m[5], m[3] * (r.y + r.h) + m[5]);
            let (x0, x1) = (round_half_up(ax.min(bx)), round_half_up(ax.max(bx)));
            let (y0, y1) = (round_half_up(ay.min(by)), round_half_up(ay.max(by)));
            if (x1 <= x0 && r.w > 0.0) || (y1 <= y0 && r.h > 0.0) {
                return r;
            }
            let (lx0, lx1) = ((x0 - m[4]) * m[0], (x1 - m[4]) * m[0]);
            let (ly0, ly1) = ((y0 - m[5]) * m[3], (y1 - m[5]) * m[3]);
            return Rect::new(lx0.min(lx1), ly0.min(ly1), (lx1 - lx0).abs(), (ly1 - ly0).abs());
        }
        return r;
    }
    snap_edges(r)
}

/// Round to the nearest whole number, halves up. Unlike `f32::round` (halves
/// away from zero) it commutes with whole-pixel shifts, so a canvas whose
/// origin lies a whole number of pixels away snaps the same way.
pub(crate) fn round_half_up(v: f32) -> f32 {
    (v as f64 + 0.5).floor() as f32
}

/// The canvas maps CSS px to device px one to one, shifted by whole pixels
/// (the identity, or a tile of a larger surface at unit scale): the page's
/// own pixel snapping applies.
fn is_unit_shift(m: &Matrix) -> bool {
    m[0] == 1.0 && m[3] == 1.0 && m[1] == 0.0 && m[2] == 0.0 && m[4].fract() == 0.0 && m[5].fract() == 0.0
}

/// Whole device pixels `(x, y, w, h)` that the raster of a child frame covers
/// when it is drawn 1:1: its box's device extent, `round(origin)` to
/// `round(origin + size)`. The raster has `ceil(size)` pixels, so the last
/// row or column of a fractional size is left out. `origin` and `size` are in
/// device pixels. None when the raster is not drawn 1:1.
pub(crate) fn frame_extent(origin: (f32, f32), size: (f32, f32), image: &rabbithole_gfx::Image) -> Option<(f32, f32, f32, f32)> {
    let fits = |d: f32, s: u32| (d - s as f32).abs() <= 0.01 || (s as f32 - d.ceil()).abs() <= 0.01;
    if !fits(size.0, image.width) || !fits(size.1, image.height) { return None; }
    let (x, y) = (origin.0.round(), origin.1.round());
    let w = ((origin.0 + size.0).round() - x).clamp(1.0, image.width as f32);
    let h = ((origin.1 + size.1).round() - y).clamp(1.0, image.height as f32);
    Some((x, y, w, h))
}

/// Where the raster of a child frame goes when it is drawn 1:1 under an
/// axis-aligned scale and translation (see [`frame_extent`]), in local
/// coordinates, with the part of the raster to draw when the box is a pixel
/// smaller than the raster. None when it is not drawn 1:1 (or the crop needs
/// the extended painter and `ext` is off).
fn frame_raster_rect(r: Rect, image: &rabbithole_gfx::Image, canvas: &Canvas, ext: bool) -> Option<(Rect, Option<Rect>)> {
    let m = canvas.transform();
    if m[1] != 0.0 || m[2] != 0.0 || !(m[0] > 0.0 && m[3] > 0.0) { return None; }
    let (x, y, w, h) = frame_extent((r.x * m[0] + m[4], r.y * m[3] + m[5]), (r.w * m[0], r.h * m[3]), image)?;
    let crop = (w < image.width as f32 || h < image.height as f32).then(|| Rect::new(0.0, 0.0, w, h));
    if crop.is_some() && !ext { return None; }
    Some((Rect::new((x - m[4]) / m[0], (y - m[5]) / m[3], w / m[0], h / m[3]), crop))
}

fn snap_edges(r: Rect) -> Rect {
    let (x0, y0) = (round_half_up(r.x), round_half_up(r.y));
    let (x1, y1) = (round_half_up(r.x + r.w), round_half_up(r.y + r.h));
    if (x1 <= x0 && r.w > 0.0) || (y1 <= y0 && r.h > 0.0) {
        return r;
    }
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

/// Pixels per CSS px for rendering a `w`×`h` vector image under `m`: the
/// device scale, doubled for images up to 1024 device px (the draw then
/// filters the rendering down: smoother, direction-independent edges).
fn vector_scale(m: &Matrix, w: f32, h: f32) -> f32 {
    let s = (m[0] * m[0] + m[1] * m[1]).sqrt().max((m[2] * m[2] + m[3] * m[3]).sqrt());
    if w.max(h) * s < 1024.0 { s * 2.0 } else { s }
}

/// CSS zoom enlarges the finished drawing, including non-scaling strokes.
/// Separate it from the SVG viewport without changing the pixel budget.
pub(crate) fn vector_at_size(
    image: &std::sync::Arc<rabbithole_gfx::Image>, w: f32, h: f32, scale: f32, zoom: f32,
) -> std::sync::Arc<rabbithole_gfx::Image> {
    if zoom != 1.0 && zoom > 0.0 && (w / zoom).is_finite() && (h / zoom).is_finite() && (scale * zoom).is_finite() {
        image.for_size(w / zoom, h / zoom, scale * zoom)
    } else {
        image.for_size(w, h, scale)
    }
}

fn is_translation(m: &Matrix) -> bool {
    (m[0] - 1.0).abs() < 1e-6 && m[1].abs() < 1e-6 && m[2].abs() < 1e-6 && (m[3] - 1.0).abs() < 1e-6
}

fn translate_radii(_r: Radii) -> Radii {
    _r
}

fn shift_paint(p: &Paint, dx: f32, dy: f32) -> Paint {
    match p {
        Paint::Solid(c) => Paint::Solid(*c),
        Paint::Linear { start, end, stops, repeat } => Paint::Linear {
            start: Point { x: start.x + dx, y: start.y + dy },
            end: Point { x: end.x + dx, y: end.y + dy },
            stops: stops.clone(),
            repeat: *repeat,
        },
        Paint::Radial { center, rx, ry, stops, repeat } => Paint::Radial {
            center: Point { x: center.x + dx, y: center.y + dy },
            rx: *rx,
            ry: *ry,
            stops: stops.clone(),
            repeat: *repeat,
        },
        Paint::Conic { center, angle, stops, repeat } => Paint::Conic {
            center: Point { x: center.x + dx, y: center.y + dy },
            angle: *angle,
            stops: stops.clone(),
            repeat: *repeat,
        },
        Paint::Tiled { paint, origin, size, step, repeat_x, repeat_y } => Paint::Tiled {
            paint: Box::new(shift_paint(paint, dx, dy)),
            origin: Point { x: origin.x + dx, y: origin.y + dy },
            size: *size,
            step: *step,
            repeat_x: *repeat_x,
            repeat_y: *repeat_y,
        },
    }
}

/// Average color of a paint (fallback when gradients are unavailable).
fn average_color(p: &Paint) -> Color {
    match p {
        Paint::Solid(c) => *c,
        Paint::Tiled { paint, .. } => average_color(paint),
        Paint::Linear { stops, .. } | Paint::Radial { stops, .. } | Paint::Conic { stops, .. } => {
            if stops.is_empty() {
                return Color::TRANSPARENT;
            }
            let n = stops.len() as u32;
            let (mut r, mut g, mut b, mut a) = (0u32, 0u32, 0u32, 0u32);
            for s in stops {
                r += s.color.r as u32;
                g += s.color.g as u32;
                b += s.color.b as u32;
                a += s.color.a as u32;
            }
            Color::rgba((r / n) as u8, (g / n) as u8, (b / n) as u8, (a / n) as u8)
        }
    }
}

enum Frame {
    /// Pure translation handled by the painter; holds the offset before it.
    Translate(f32, f32),
    /// Matrix pushed to the canvas.
    Canvas,
}

pub(crate) struct State {
    /// Current translation (document → canvas), including scroll.
    pub(crate) dx: f32,
    pub(crate) dy: f32,
    frames: Vec<Frame>,
    clips: Vec<bool>,
    layers: Vec<bool>,
    /// Alpha mask for the layer about to be closed (`mask-image`).
    mask: Option<Vec<u8>>,
    /// Blend mode of the layer about to be closed.
    blend: u8,
    /// Saved translation while inside the fixed layer.
    fixed_saved: Option<(f32, f32)>,
    /// Canvas offset of `position: fixed` content (the viewport origin).
    pub(crate) fixed_origin: (f32, f32),
    pub(crate) ext: bool,
    /// Under canvas transforms: the painted area mapped back into the
    /// items' coordinates (culling must not compare untransformed rects
    /// with the device area), one per pushed matrix.
    views: Vec<Rect>,
}

impl State {
    /// A fresh state for painting a sub-list offscreen.
    pub(crate) fn nested(dx: f32, dy: f32, fixed_origin: (f32, f32), ext: bool) -> State {
        State { dx, dy, frames: Vec::new(), clips: Vec::new(), layers: Vec::new(), fixed_saved: None, fixed_origin, ext, mask: None, blend: 0, views: Vec::new() }
    }

}

pub fn paint(list: &DisplayList, canvas: &mut Canvas, fonts: &dyn TextRaster, scroll_x: f32, scroll_y: f32) {
    paint_with_fixed_origin(list, canvas, fonts, scroll_x, scroll_y, (0.0, 0.0))
}

/// Like [`paint`], with `position: fixed` content (viewport coordinates)
/// painted at `fixed_origin` on the canvas — where the viewport lies in an
/// overscanned canvas.
pub fn paint_with_fixed_origin(list: &DisplayList, canvas: &mut Canvas, fonts: &dyn TextRaster, scroll_x: f32, scroll_y: f32, fixed_origin: (f32, f32)) {
    let view = Rect::new(0.0, 0.0, canvas.width as f32, canvas.height as f32);
    paint_items(&list.items, canvas, fonts, scroll_x, scroll_y, view, fixed_origin);
}

/// Paint only the device-space `region` (clipped; items outside it are
/// skipped), e.g. the damage of a scroll or a style change.
pub fn paint_region(list: &DisplayList, canvas: &mut Canvas, fonts: &dyn TextRaster, scroll_x: f32, scroll_y: f32, region: Rect) {
    paint_region_with_fixed_origin(list, canvas, fonts, scroll_x, scroll_y, region, (0.0, 0.0));
}

/// Paint a damaged region of an overscanned canvas at the same viewport
/// offset as a full paint, including fixed elements overlapping the damage.
pub fn paint_region_with_fixed_origin(list: &DisplayList, canvas: &mut Canvas, fonts: &dyn TextRaster, scroll_x: f32, scroll_y: f32, region: Rect, fixed_origin: (f32, f32)) {
    paint_items_region(&list.items, canvas, fonts, scroll_x, scroll_y, region, fixed_origin);
}

/// Clip as well as cull: glyphs and other ink can extend beyond the damage.
pub fn paint_items_region(items: &[DisplayItem], canvas: &mut Canvas, fonts: &dyn TextRaster, scroll_x: f32, scroll_y: f32, region: Rect, fixed_origin: (f32, f32)) {
    let view = region.intersect(&Rect::new(0.0, 0.0, canvas.width as f32, canvas.height as f32));
    if view.is_empty() {
        return;
    }
    canvas.push_clip(view);
    // `region` is in the canvas' user space. Items under a transform of their
    // own are culled by mapping the device area back through it, so that area
    // must be in device pixels: under a scale the region is smaller than what
    // it covers on the canvas, and transformed content next to the region's
    // edge was skipped. The union with `region` stays a superset when the
    // transform shrinks.
    let m = canvas.transform();
    let view = if rabbithole_gfx::path::is_identity(&m) {
        view
    } else {
        let d = rabbithole_gfx::path::transform_rect_bounds(&m, view);
        let (x0, y0) = (view.x.min(d.x), view.y.min(d.y));
        Rect::new(x0, y0, view.right().max(d.right()) - x0, view.bottom().max(d.bottom()) - y0)
    };
    paint_items(items, canvas, fonts, scroll_x, scroll_y, view, fixed_origin);
    canvas.pop_clip();
}

/// `items` open a fixed group whose first item is an opaque rectangle
/// covering the `w`x`h` device canvas drawn at `scale`.
fn opaque_cover(items: &[DisplayItem], w: u32, h: u32, scale: f32) -> bool {
    let [DisplayItem::PushFixed, DisplayItem::Rect { rect, color, radius }, ..] = items else { return false };
    color.a == 255 && *radius == 0.0 && rect.x * scale <= 0.0 && rect.y * scale <= 0.0
        && (rect.x + rect.w) * scale >= w as f32 && (rect.y + rect.h) * scale >= h as f32
}

/// Images (by `Arc` address) whose drawn size is changing right now.
pub type FastImageSet = std::sync::Arc<std::collections::HashSet<usize>>;

rabbithole_tls::thread_local! {
    static FAST_IMAGES: std::cell::RefCell<Option<FastImageSet>> = const { std::cell::RefCell::new(None) };
}

/// Images (by `Arc` address) whose drawn size is changing right now: drawn with the quicker
/// bilinear scaling while the set is installed on this thread (None: exact scaling everywhere).
/// Raster jobs carry the set with them (see `parallel::TileSource::fast`), so every tile of a
/// frame makes the same choice whatever thread rasters it.
pub fn set_fast_images(set: Option<FastImageSet>) {
    FAST_IMAGES.with(|f| *f.borrow_mut() = set);
}

/// The set installed on this thread (what a raster job started here should carry).
pub fn fast_images() -> Option<FastImageSet> {
    FAST_IMAGES.with(|f| f.borrow().clone())
}

/// Run `f` with `set` installed on this thread (None: exact scaling), and put back what was
/// installed before, also when `f` panics.
pub fn with_fast_images<R>(set: Option<&FastImageSet>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<FastImageSet>);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_fast_images(self.0.take());
        }
    }
    let _restore = Restore(FAST_IMAGES.with(|c| c.replace(set.cloned())));
    f()
}

fn image_is_fast(image: &std::sync::Arc<rabbithole_gfx::image::Image>) -> bool {
    FAST_IMAGES.with(|f| f.borrow().as_ref().is_some_and(|s| s.contains(&(std::sync::Arc::as_ptr(image) as usize))))
}

rabbithole_tls::thread_local! {
    static ITEM_PROFILE: std::cell::RefCell<Option<ItemProfile>> = const { std::cell::RefCell::new(None) };
}

/// Per-variant paint cost collected by [`start_item_profile`].
#[derive(Default)]
pub struct ItemProfile {
    /// Variant name -> (items, microseconds).
    pub by_kind: std::collections::HashMap<String, (u32, u64)>,
    /// The slowest single items: (microseconds, variant, short debug text).
    pub slowest: Vec<(u64, String, String)>,
}

/// Start collecting what each display item costs to paint on this thread
/// (diagnostics: scroll statistics on Android).
pub fn start_item_profile() {
    ITEM_PROFILE.with(|p| *p.borrow_mut() = Some(ItemProfile::default()));
}

/// Stop collecting and return the profile.
pub fn take_item_profile() -> Option<ItemProfile> {
    ITEM_PROFILE.with(|p| p.borrow_mut().take())
}

fn item_profile_on() -> bool {
    ITEM_PROFILE.with(|p| p.borrow().is_some())
}

/// The variant name of `item` (the identifier `Debug` writes first). The
/// writer fails once the name ends, so the item's fields are never
/// formatted: a page with thousands of items and large images costs
/// seconds to format in full.
pub fn item_kind_name(item: &DisplayItem) -> String {
    use std::fmt::Write;
    struct Name(String);
    impl Write for Name {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            for c in s.chars() {
                if !(c.is_alphanumeric() || c == '_') {
                    return Err(std::fmt::Error);
                }
                self.0.push(c);
            }
            Ok(())
        }
    }
    let mut name = Name(String::new());
    let _ = write!(name, "{item:?}");
    name.0
}

/// The first `limit` characters of `item`'s `Debug` text. Formatting
/// stops there: an image item would otherwise write every pixel value
/// (megabytes of text and hundreds of milliseconds on a phone).
fn debug_prefix(item: &DisplayItem, limit: usize) -> String {
    use std::fmt::Write;
    struct Prefix(String, usize);
    impl Write for Prefix {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            for c in s.chars() {
                if self.1 == 0 {
                    return Err(std::fmt::Error);
                }
                self.0.push(c);
                self.1 -= 1;
            }
            Ok(())
        }
    }
    let mut out = Prefix(String::new(), limit);
    let _ = write!(out, "{item:?}");
    out.0
}

/// Add a raster step outside the display items (allocation, alpha
/// recovery, band scan) to the profile, as `name`.
fn record_phase(name: &str, since: std::time::Instant) {
    let us = since.elapsed().as_micros() as u64;
    ITEM_PROFILE.with(|p| {
        if let Some(p) = p.borrow_mut().as_mut() {
            let e = p.by_kind.entry(name.to_string()).or_default();
            e.0 += 1;
            e.1 += us;
        }
    });
}

fn record_item(item: &DisplayItem, d: std::time::Duration) {
    let us = d.as_micros() as u64;
    ITEM_PROFILE.with(|p| {
        let mut p = p.borrow_mut();
        let Some(p) = p.as_mut() else { return };
        let name = item_kind_name(item);
        let e = p.by_kind.entry(name.clone()).or_default();
        e.0 += 1;
        e.1 += us;
        if us >= 20_000 {
            p.slowest.push((us, name, debug_prefix(item, 200)));
            p.slowest.sort_by(|a, b| b.0.cmp(&a.0));
            p.slowest.truncate(6);
        }
    });
}

/// Paint a balanced range of display items using the same origin and culling as a full paint.
pub fn paint_items(items: &[DisplayItem], canvas: &mut Canvas, fonts: &dyn TextRaster, scroll_x: f32, scroll_y: f32, view: Rect, fixed_origin: (f32, f32)) {
    paint_item_iter(items.iter(), canvas, fonts, scroll_x, scroll_y, view, fixed_origin);
}

/// [`paint_items`] over only the units of `items` that `index` says can
/// reach `view`: the same pixels inside `view` (the canvas must not show
/// anything else, as a tile canvas does not), without walking the whole
/// list. `index` must have been built from `items` (and sticky patches
/// as in [`crate::item_index::ItemIndex::build`]).
#[allow(clippy::too_many_arguments)]
pub fn paint_items_indexed(index: &crate::item_index::ItemIndex, items: &[DisplayItem], canvas: &mut Canvas, fonts: &dyn TextRaster, scroll_x: f32, scroll_y: f32, view: Rect, fixed_origin: (f32, f32)) {
    if index.len() != items.len() {
        return paint_items(items, canvas, fonts, scroll_x, scroll_y, view, fixed_origin);
    }
    let ranges = index.query(view, (scroll_x, scroll_y), fixed_origin);
    paint_item_iter(ranges.into_iter().flat_map(|r| items[r].iter()), canvas, fonts, scroll_x, scroll_y, view, fixed_origin);
}

fn paint_item_iter<'a>(items: impl Iterator<Item = &'a DisplayItem>, canvas: &mut Canvas, fonts: &dyn TextRaster, scroll_x: f32, scroll_y: f32, view: Rect, fixed_origin: (f32, f32)) {
    let mut st = State {
        dx: -scroll_x,
        dy: -scroll_y,
        frames: Vec::new(),
        clips: Vec::new(),
        layers: Vec::new(),
        mask: None,
        blend: 0,
        fixed_saved: None,
        fixed_origin,
        ext: gfx_ext_available(),
        views: Vec::new(),
    };
    if item_profile_on() {
        for item in items {
            let t = std::time::Instant::now();
            paint_item(item, canvas, fonts, &mut st, view);
            record_item(item, t.elapsed());
        }
    } else {
        for item in items {
            paint_item(item, canvas, fonts, &mut st, view);
        }
    }
    // Balance anything left open.
    while let Some(c) = st.clips.pop() {
        if c {
            canvas.pop_clip();
        }
    }
    while let Some(f) = st.frames.pop() {
        if let Frame::Canvas = f {
            canvas.pop_transform();
            st.views.pop();
        }
    }
    while let Some(l) = st.layers.pop() {
        if l {
            canvas.end_layer(1.0);
        }
    }
}

/// Alpha (one byte per pixel of the open layer's device bounds) of mask
/// items: they are painted over black and over white with the current
/// transform; where a pixel ends up the same on both, the mask is opaque.
fn layer_mask_alpha(items: &[DisplayItem], canvas: &Canvas, fonts: &dyn TextRaster, st: &State) -> Option<Vec<u8>> {
    if let [DisplayItem::MaskComposite(layers)] = items {
        return composite_mask(layers, canvas, fonts, st);
    }
    let (black, white) = mask_renders(items, canvas, fonts, st)?;
    Some(
        black
            .iter()
            .zip(white.iter())
            .map(|(b, wh)| {
                // Per channel: white - black = 255·(1 - alpha).
                let g = |v: u32| ((v >> 8) & 0xff) as i32;
                (255 - (g(*wh) - g(*b))).clamp(0, 255) as u8
            })
            .collect(),
    )
}

/// Mask layers combined with their compositing operators (CSS Masking 1
/// §7.6): from the bottom layer up, each layer is the source and the
/// layers below are the destination.
fn composite_mask(layers: &[(Vec<DisplayItem>, u8, bool)], canvas: &Canvas, fonts: &dyn TextRaster, st: &State) -> Option<Vec<u8>> {
    let mut acc: Option<Vec<f32>> = None;
    for (items, op, luminance) in layers.iter().rev() {
        let (black, white) = mask_renders(items, canvas, fonts, st)?;
        let src: Vec<f32> = black.iter().zip(white.iter()).map(|(b, wh)| {
            if *luminance {
                // Over black, the colors are premultiplied: their luminance
                // is luminance × alpha.
                let c = |v: u32, s: u32| ((v >> s) & 0xff) as f32 / 255.0;
                (0.2125 * c(*b, 16) + 0.7154 * c(*b, 8) + 0.0721 * c(*b, 0)).clamp(0.0, 1.0)
            } else {
                let g = |v: u32| ((v >> 8) & 0xff) as f32;
                (1.0 - (g(*wh) - g(*b)) / 255.0).clamp(0.0, 1.0)
            }
        }).collect();
        acc = Some(match acc {
            None => src,
            Some(dst) => src.iter().zip(dst.iter()).map(|(&s, &d)| match op {
                1 => s * (1.0 - d),
                2 => s * d,
                3 => s * (1.0 - d) + d * (1.0 - s),
                _ => s + d * (1.0 - s),
            }).collect(),
        });
    }
    Some(acc.unwrap_or_default().iter().map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8).collect())
}

/// `items` rendered over black and over white, in the current layer's
/// device bounds.
fn mask_renders(items: &[DisplayItem], canvas: &Canvas, fonts: &dyn TextRaster, st: &State) -> Option<(Vec<u32>, Vec<u32>)> {
    let (x0, y0, w, h) = canvas.layer_bounds()?;
    if w == 0 || h == 0 {
        return Some((Vec::new(), Vec::new()));
    }
    // Without a canvas transform the offset goes into the painter's own
    // translation, so boxes snap to pixels exactly as on the page.
    let plain_base = plain_base(canvas);
    let plain = plain_base.is_some();
    let (bx, by) = plain_base.unwrap_or((0, 0));
    let render = |bg: Color| {
        let mut c = Canvas::new(w as u32, h as u32);
        c.origin = (canvas.origin.0 + x0, canvas.origin.1 + y0);
        c.clear(bg);
        let (sdx, sdy) = if plain { (st.dx - (bx + x0) as f32, st.dy - (by + y0) as f32) } else { (st.dx, st.dy) };
        if !plain {
            c.push_surface_transform(canvas.surface_transform());
        }
        let mut s = State { dx: sdx, dy: sdy, frames: Vec::new(), clips: Vec::new(), layers: Vec::new(), fixed_saved: None, fixed_origin: st.fixed_origin, ext: st.ext, mask: None, blend: 0, views: Vec::new() };
        let all = Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7);
        for it in items {
            paint_item(it, &mut c, fonts, &mut s, all);
        }
        c.data
    };
    let black = render(Color::BLACK);
    let white = render(Color::WHITE);
    Some((black, white))
}

/// Device pixel bounds of a local rect under the canvas transform, within
/// the canvas.
fn device_bounds(canvas: &Canvas, r: Rect) -> Option<(i32, i32, usize, usize)> {
    device_bounds_padded(canvas, r, 0.0)
}

/// [`device_bounds`] extended by `pad` device px beyond the canvas edges
/// (never beyond `r`): a filter that spreads content then sees what lies just
/// outside the canvas, so pixels near its edge do not depend on where the
/// canvas happens to end (reused rows stay equal to a fresh paint).
fn device_bounds_padded(canvas: &Canvas, r: Rect, pad: f32) -> Option<(i32, i32, usize, usize)> {
    let d = rabbithole_gfx::path::transform_rect_bounds(&canvas.transform(), r);
    let x0 = d.x.floor().max(0.0) as i32;
    let y0 = d.y.floor().max(0.0) as i32;
    let x1 = (d.x + d.w).ceil().min(canvas.width as f32) as i32;
    let y1 = (d.y + d.h).ceil().min(canvas.height as f32) as i32;
    if x1 <= x0 || y1 <= y0 { return None; }
    // The group's output cannot affect any pixel outside these bounds.
    // Keep all input pixels when it overlaps: blur can sample past the clip.
    let output = Rect::new(x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32);
    if output.intersect(&canvas.clip()).is_empty() { return None; }
    if pad <= 0.0 {
        return Some((x0, y0, (x1 - x0) as usize, (y1 - y0) as usize));
    }
    let pad = pad.ceil().min(4096.0);
    let px0 = (d.x.floor() as f32).max(x0 as f32 - pad) as i32;
    let py0 = (d.y.floor() as f32).max(y0 as f32 - pad) as i32;
    let px1 = ((d.x + d.w).ceil() as f32).min(x1 as f32 + pad) as i32;
    let py1 = ((d.y + d.h).ceil() as f32).min(y1 as f32 + pad) as i32;
    Some((px0, py0, (px1 - px0) as usize, (py1 - py0) as usize))
}

/// Draw straight RGBA pixels at device position (x0, y0), clipped by the
/// canvas clips.
pub(crate) fn draw_device_pixels(canvas: &mut Canvas, rgba: Vec<u8>, x0: i32, y0: i32, w: usize, h: usize) {
    let img = rabbithole_gfx::Image::new(w as u32, h as u32, rgba);
    let smooth = canvas.image_smoothing;
    canvas.image_smoothing = false;
    // Under no transform at all: the pixels land where they are, whichever
    // transform the canvas has (cancelling it with its inverse leaves rounding
    // that depends on the canvas' position on the surface).
    canvas.draw_image_untransformed(&img, Rect::new(x0 as f32, y0 as f32, w as f32, h as f32), 1.0);
    canvas.image_smoothing = smooth;
}

/// Whether the painter's own translation alone places things on `canvas`
/// (no scale or rotation on it): `Some(offset)` where `offset` is how far the
/// page's pixels are shifted on the canvas: nothing on a whole canvas, and
/// the tile's position on a tile at scale 1. A group rendered offscreen then
/// gets the same arithmetic whether it is painted on the whole surface or on
/// a tile of it.
fn plain_base(canvas: &Canvas) -> Option<(i32, i32)> {
    let m = canvas.transform();
    if rabbithole_gfx::path::is_identity(&m) {
        return Some((0, 0));
    }
    let (ox, oy) = canvas.origin;
    (m == [1.0, 0.0, 0.0, 1.0, -(ox as f32), -(oy as f32)]).then_some((ox, oy))
}

fn device_scale(m: &Matrix) -> f32 {
    (m[0] * m[3] - m[1] * m[2]).abs().sqrt().max(0.01)
}

/// `filter`: render the group over black and over white offscreen,
/// recover its RGBA, filter it and composite the result.
#[allow(clippy::too_many_arguments)]
fn paint_filtered(bounds: Rect, filters: &[rabbithole_style::FilterOp], svg: Option<&std::sync::Arc<crate::filter::UrlFilters>>, items: &[DisplayItem], canvas: &mut Canvas, fonts: &dyn TextRaster, st: &mut State, view: Rect) {
    let local = bounds.translate(st.dx, st.dy);
    if !st.ext || local.intersect(&view).is_empty() && rabbithole_gfx::path::transform_rect_bounds(&canvas.transform(), local).intersect(&Rect::new(0.0, 0.0, canvas.width as f32, canvas.height as f32)).is_empty() {
        if !st.ext {
            for it in items {
                paint_item(it, canvas, fonts, st, view);
            }
        }
        return;
    }
    let pad = if svg.is_some() { 0.0 } else { crate::filter::spread(filters) * device_scale(&canvas.transform()) };
    let Some((mut x0, mut y0, mut w, mut h)) = device_bounds_padded(canvas, local, pad) else { return };
    // A lone wide blur is computed on a reduced copy: its blocks start on the
    // surface's own multiples of the reduction, whichever part of the surface
    // (tile) this canvas is.
    let reduction = match (svg, filters) {
        (None, [rabbithole_style::FilterOp::Blur(sigma)]) => crate::filter::blur_reduction(sigma * device_scale(&canvas.transform())),
        _ => 1,
    };
    // Every blur averages blocks that start at its buffer's origin (a wide
    // one again inside its reduced copy): the buffer starts on a multiple of
    // the largest block, so the blocks do not depend on the tile either.
    let align = if svg.is_some() { 1 } else { crate::filter::blur_alignment(filters, device_scale(&canvas.transform())).max(reduction) };
    if align > 1 {
        let f = align as i32;
        let (ax, ay) = ((canvas.origin.0 + x0).rem_euclid(f), (canvas.origin.1 + y0).rem_euclid(f));
        x0 -= ax;
        y0 -= ay;
        w += ax as usize;
        h += ay as usize;
    }
    let origin = (canvas.origin.0 + x0, canvas.origin.1 + y0);
    let m = rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, -(x0 as f32), -(y0 as f32)], canvas.transform());
    let place = filtered::Place { buffer: (x0, y0, w, h), origin: canvas.origin, transform: canvas.transform(), offset: (st.dx, st.dy), fixed_origin: st.fixed_origin };
    if let Some(rgba) = filtered::remembered(bounds, filters, svg, items, &place) {
        draw_device_pixels(canvas, rgba, x0, y0, w, h);
        return;
    }
    let finish = |canvas: &mut Canvas, rgba: Vec<u8>| {
        filtered::remember(bounds, filters, svg, items, &place, &rgba);
        draw_device_pixels(canvas, rgba, x0, y0, w, h);
    };
    // Without a canvas transform the offset goes into the painter's own
    // translation, so boxes snap to pixels exactly as on the page.
    let plain_base = plain_base(canvas);
    let plain = plain_base.is_some();
    let (bx, by) = plain_base.unwrap_or((0, 0));
    let render = |bg: Color| {
        let mut c = Canvas::new(w as u32, h as u32);
        c.origin = origin;
        c.clear(bg);
        let (sdx, sdy) = if plain { (st.dx - (bx + x0) as f32, st.dy - (by + y0) as f32) } else { (st.dx, st.dy) };
        if !plain {
            c.push_surface_transform(canvas.surface_transform());
        }
        let fixed_origin = if plain { (st.fixed_origin.0 - (bx + x0) as f32, st.fixed_origin.1 - (by + y0) as f32) } else { st.fixed_origin };
        let mut s = State { dx: sdx, dy: sdy, frames: Vec::new(), clips: Vec::new(), layers: Vec::new(), fixed_saved: None, fixed_origin, ext: st.ext, mask: None, blend: 0, views: Vec::new() };
        let all = Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7);
        for it in items {
            paint_item(it, &mut c, fonts, &mut s, all);
        }
        c.data
    };
    // A lone wide blur only needs a reduced copy of the group: render it
    // at 1 / f of the size, blur it and enlarge it (about f² times cheaper).
    if let (None, [rabbithole_style::FilterOp::Blur(_)]) = (svg, filters) {
        let scale = device_scale(&canvas.transform());
        let f = reduction;
        if f > 1 {
            let (rw, rh) = ((w as usize).div_ceil(f), (h as usize).div_ceil(f));
            let render_small = |bg: Color| {
                let mut c = Canvas::new(rw as u32, rh as u32);
                c.origin = (origin.0 / f as i32, origin.1 / f as i32);
                c.clear(bg);
                let reduced = rabbithole_style::multiply_matrix([1.0 / f as f32, 0.0, 0.0, 1.0 / f as f32, 0.0, 0.0], canvas.surface_transform());
                c.push_surface_transform(reduced);
                let mut s = State { dx: st.dx, dy: st.dy, frames: Vec::new(), clips: Vec::new(), layers: Vec::new(), fixed_saved: None, fixed_origin: st.fixed_origin, ext: st.ext, mask: None, blend: 0, views: Vec::new() };
                let all = Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7);
                for it in items {
                    paint_item(it, &mut c, fonts, &mut s, all);
                }
                c.data
            };
            let (black, white) = (render_small(Color::BLACK), render_small(Color::WHITE));
            let mut small = crate::filter::from_black_white(&black, &white, rw, rh);
            crate::filter::apply(&mut small, filters, scale / f as f32);
            let px = crate::filter::enlarged(&small, f, w as usize, h as usize);
            finish(canvas, crate::filter::to_rgba(&px));
            return;
        }
    }
    let black = render(Color::BLACK);
    let white = render(Color::WHITE);
    let mut px = crate::filter::from_black_white(&black, &white, w, h);
    match svg {
        Some(u) => {
            // Layout coordinates → buffer pixels.
            let lm = rabbithole_style::multiply_matrix(m, [1.0, 0.0, 0.0, 1.0, st.dx, st.dy]);
            px = u.apply(filters, px, &lm, device_scale(&canvas.transform()), fonts);
        }
        None => crate::filter::apply(&mut px, filters, device_scale(&canvas.transform())),
    }
    finish(canvas, crate::filter::to_rgba(&px));
}

/// The RGBA (premultiplied) painting of `items` within `bounds`, at the
/// device pixels it covers: (x0, y0, w, h, pixels).
fn offscreen_rgba(bounds: Rect, items: &[DisplayItem], canvas: &Canvas, fonts: &dyn TextRaster, st: &State) -> Option<(i32, i32, usize, usize, crate::filter::Pixels)> {
    let local = bounds.translate(st.dx, st.dy);
    let (x0, y0, w, h) = device_bounds(canvas, local)?;
    let plain_base = plain_base(canvas);
    let plain = plain_base.is_some();
    let (bx, by) = plain_base.unwrap_or((0, 0));
    let render = |bg: Color| {
        let mut c = Canvas::new(w as u32, h as u32);
        c.origin = (canvas.origin.0 + x0, canvas.origin.1 + y0);
        c.clear(bg);
        let (sdx, sdy) = if plain { (st.dx - (bx + x0) as f32, st.dy - (by + y0) as f32) } else { (st.dx, st.dy) };
        let fixed_origin = if plain { (st.fixed_origin.0 - (bx + x0) as f32, st.fixed_origin.1 - (by + y0) as f32) } else { st.fixed_origin };
        if !plain {
            c.push_surface_transform(canvas.surface_transform());
        }
        let mut s = State::nested(sdx, sdy, fixed_origin, st.ext);
        let all = Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7);
        for it in items {
            paint_item(it, &mut c, fonts, &mut s, all);
        }
        c.data
    };
    let black = render(Color::BLACK);
    let white = render(Color::WHITE);
    Some((x0, y0, w, h, crate::filter::from_black_white(&black, &white, w, h)))
}

/// Source over backdrop with a blend mode (CSS Compositing 1 §5.8):
/// `cs_p` / `a_s` the premultiplied source, `cb_p` / `a_b` the backdrop.
/// Returns the premultiplied result colour and alpha.
fn blend_over(mode: u8, cs_p: [f32; 3], a_s: f32, cb_p: [f32; 3], a_b: f32) -> ([f32; 3], f32) {
    let to = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let pack = |c: [f32; 3], a: f32| {
        let un = |v: f32| if a > 0.0 { v / a } else { 0.0 };
        (to(un(c[0])) << 16) | (to(un(c[1])) << 8) | to(un(c[2]))
    };
    let mixed = rabbithole_gfx::blend_pixel(mode, pack(cb_p, a_b), pack(cs_p, a_s));
    let ch = |s: u32| ((mixed >> s) & 0xff) as f32 / 255.0;
    let b = [ch(16), ch(8), ch(0)];
    let mut out = [0.0f32; 3];
    for k in 0..3 {
        out[k] = cs_p[k] * (1.0 - a_b) + cb_p[k] * (1.0 - a_s) + a_s * a_b * b[k];
    }
    (out, a_s + a_b - a_s * a_b)
}

/// `mode`-blended `p` (premultiplied source, alpha × `op`) over the opaque
/// pixel `cb`, in 8-bit steps like a blended layer.
fn blend_onto_opaque(mode: u8, p: [f32; 4], op: f32, cb: u32) -> [u8; 3] {
    let a = p[3];
    let alpha = (a * op * 255.0 + 0.5) as u32;
    let un = |v: f32| ((v / a).clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let cs = (un(p[0]) << 16) | (un(p[1]) << 8) | un(p[2]);
    let mixed = rabbithole_gfx::blend_pixel(mode, cb, cs);
    let ch = |v: u32, s: u32| (v >> s) & 0xff;
    [16u32, 8, 0].map(|s| ((ch(mixed, s) * alpha + ch(cb, s) * (255 - alpha.min(255)) + 127) / 255) as u8)
}

/// Opaque device pixels of `canvas` under (x0, y0, w, h), as colours in
/// 0..=1.
fn device_rgb(canvas: &Canvas, x: i32, y: i32) -> [f32; 3] {
    let v = canvas.data[y as usize * canvas.width as usize + x as usize];
    [((v >> 16) & 0xff) as f32 / 255.0, ((v >> 8) & 0xff) as f32 / 255.0, (v & 0xff) as f32 / 255.0]
}

/// A blended box: its painting offscreen, blended onto the canvas pixels.
fn paint_blended(bounds: Rect, mode: u8, opacity: f32, items: &[DisplayItem], canvas: &mut Canvas, fonts: &dyn TextRaster, st: &mut State, view: Rect) {
    if !st.ext {
        for it in items {
            paint_item(it, canvas, fonts, st, view);
        }
        return;
    }
    let Some((x0, y0, w, h, px)) = offscreen_rgba(bounds, items, canvas, fonts, st) else { return };
    let op = opacity.clamp(0.0, 1.0);
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let p = px.px[y * w + x];
            let a = p[3] * op;
            if a <= 0.0 {
                continue;
            }
            let cb = canvas.data[(y0 as usize + y) * canvas.width as usize + x0 as usize + x];
            let c = blend_onto_opaque(mode, p, op, cb);
            let o = (y * w + x) * 4;
            rgba[o..o + 3].copy_from_slice(&c);
            rgba[o + 3] = 255;
        }
    }
    draw_device_pixels(canvas, rgba, x0, y0, w, h);
}

/// A blended box inside an isolated group painted in lockstep over black
/// (`cb`) and white (`cw`): blended against the group's own backdrop,
/// whose alpha the two renderings give.
fn paint_blended_isolated(bounds: Rect, mode: u8, opacity: f32, items: &[DisplayItem], cb: &mut Canvas, cw: &mut Canvas, fonts: &dyn TextRaster, sb: &State) {
    let Some((x0, y0, w, h, px)) = offscreen_rgba(bounds, items, cb, fonts, sb) else { return };
    let op = opacity.clamp(0.0, 1.0);
    let mut rk = vec![0u8; w * h * 4];
    let mut rw = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let p = px.px[y * w + x];
            let a = p[3] * op;
            if a <= 0.0 {
                continue;
            }
            let (dx, dy) = (x0 + x as i32, y0 + y as i32);
            let o = (y * w + x) * 4;
            let (rawk, raww) = (cb.data[dy as usize * cb.width as usize + dx as usize], cw.data[dy as usize * cw.width as usize + dx as usize]);
            if rawk == raww {
                // Opaque group backdrop: as on the page.
                let c = blend_onto_opaque(mode, p, op, rawk);
                rk[o..o + 3].copy_from_slice(&c);
                rw[o..o + 3].copy_from_slice(&c);
                rk[o + 3] = 255;
                rw[o + 3] = 255;
                continue;
            }
            let (bk, bw) = (device_rgb(cb, dx, dy), device_rgb(cw, dx, dy));
            let ab = (1.0 - ((bw[0] - bk[0]) + (bw[1] - bk[1]) + (bw[2] - bk[2])) / 3.0).clamp(0.0, 1.0);
            let (c, ao) = blend_over(mode, [p[0] * op, p[1] * op, p[2] * op], a, bk, ab);
            for k in 0..3 {
                rk[o + k] = (c[k].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rw[o + k] = ((c[k] + 1.0 - ao).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
            rk[o + 3] = 255;
            rw[o + 3] = 255;
        }
    }
    draw_device_pixels(cb, rk, x0, y0, w, h);
    draw_device_pixels(cw, rw, x0, y0, w, h);
}

/// An isolated group: painted offscreen over black and over white in
/// lockstep (blended layers composite against the group's own, partly
/// transparent, backdrop), then composited normally.
fn paint_isolated(bounds: Rect, items: &[DisplayItem], canvas: &mut Canvas, fonts: &dyn TextRaster, st: &mut State, view: Rect) {
    let local = bounds.translate(st.dx, st.dy);
    if !st.ext {
        for it in items {
            paint_item(it, canvas, fonts, st, view);
        }
        return;
    }
    let Some((x0, y0, w, h)) = device_bounds(canvas, local) else { return };
    let plain_base = plain_base(canvas);
    let plain = plain_base.is_some();
    let (bx, by) = plain_base.unwrap_or((0, 0));
    let mut cb = Canvas::new(w as u32, h as u32);
    let mut cw = Canvas::new(w as u32, h as u32);
    cb.origin = (canvas.origin.0 + x0, canvas.origin.1 + y0);
    cw.origin = cb.origin;
    cb.clear(Color::BLACK);
    cw.clear(Color::WHITE);
    let (sdx, sdy) = if plain { (st.dx - (bx + x0) as f32, st.dy - (by + y0) as f32) } else { (st.dx, st.dy) };
    if !plain {
        cb.push_surface_transform(canvas.surface_transform());
        cw.push_surface_transform(canvas.surface_transform());
    }
    // Fixed items are in viewport coordinates: shift their origin with
    // the offscreen origin too.
    let fixed_origin = if plain { (st.fixed_origin.0 - (bx + x0) as f32, st.fixed_origin.1 - (by + y0) as f32) } else { st.fixed_origin };
    let mut sb = State::nested(sdx, sdy, fixed_origin, st.ext);
    let mut sw = State::nested(sdx, sdy, fixed_origin, st.ext);
    let all = Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7);
    for it in items {
        if let DisplayItem::Blended { bounds, mode, opacity, items } = it {
            paint_blended_isolated(*bounds, *mode, *opacity, items, &mut cb, &mut cw, fonts, &sb);
            continue;
        }
        if let DisplayItem::PopLayer(opacity) = it {
            if sb.blend != 0 && sb.layers.last() == Some(&true) && sw.layers.last() == Some(&true) {
                sb.layers.pop();
                sw.layers.pop();
                let mode = std::mem::take(&mut sb.blend);
                sw.blend = 0;
                let mask = sb.mask.take();
                sw.mask = None;
                rabbithole_gfx::Canvas::end_layer_blend_isolated(&mut cb, &mut cw, *opacity, mode, mask.as_deref());
                continue;
            }
        }
        paint_item(it, &mut cb, fonts, &mut sb, all);
        paint_item(it, &mut cw, fonts, &mut sw, all);
    }
    let px = crate::filter::from_black_white(&cb.data, &cw.data, w, h);
    draw_device_pixels(canvas, crate::filter::to_rgba(&px), x0, y0, w, h);
}

/// `backdrop-filter`: filter the canvas pixels under `rect`.
#[allow(clippy::too_many_arguments)]
fn paint_backdrop(rect: Rect, radii: Radii, filters: &[rabbithole_style::FilterOp], svg: Option<&crate::filter::UrlFilters>, canvas: &mut Canvas, fonts: &dyn TextRaster, st: &mut State, view: Rect) {
    let _ = view;
    backdrop_filter(rect, radii, filters, svg.map(|u| (u, fonts)), canvas, st.dx, st.dy, st.ext);
}

/// Filter what is on `canvas` inside `rect` (translated by `dx`, `dy`,
/// under the canvas transform) in place. `svg`: the `url()` filters with
/// the fonts their text needs; without it, `url()` entries are skipped.
#[allow(clippy::too_many_arguments)]
fn backdrop_filter(rect: Rect, radii: Radii, filters: &[rabbithole_style::FilterOp], svg: Option<(&crate::filter::UrlFilters, &dyn TextRaster)>, canvas: &mut Canvas, dx: f32, dy: f32, ext: bool) {
    let local = snap(rect.translate(dx, dy), canvas);
    if !ext {
        return;
    }
    let Some((x0, y0, w, h)) = device_bounds(canvas, local) else { return };
    let scale = device_scale(&canvas.transform());
    let urls = svg.map(|(u, fonts)| (u, fonts, rabbithole_style::multiply_matrix(canvas.transform(), [1.0, 0.0, 0.0, 1.0, dx, dy])));
    let rgba = filtered_box(canvas, (x0 as usize, y0 as usize, w, h), filters, urls, scale);
    canvas.push_clip_rounded(local, radii);
    draw_device_pixels(canvas, rgba, x0, y0, w, h);
    canvas.pop_clip();
}

/// Device pixels around a box of `w` by `h` its filters read.
fn filter_margin(filters: &[rabbithole_style::FilterOp], (w, h): (usize, usize), scale: f32) -> usize {
    (crate::filter::spread(filters) * scale).ceil().clamp(0.0, w.max(h) as f32) as usize
}

/// Device pixels [`filtered_box`] works on for a box of `w` by `h`, as many times as its filters count.
fn filtered_pixels(filters: &[rabbithole_style::FilterOp], (w, h): (usize, usize), scale: f32) -> u64 {
    let e = 2 * filter_margin(filters, (w, h), scale) as u64;
    (w as u64 + e) * (h as u64 + e) * filter_rounds(filters)
}

/// What a list of filters counts for against one or two: each goes over every pixel.
fn filter_rounds(filters: &[rabbithole_style::FilterOp]) -> u64 {
    filters.len().div_ceil(4).max(1) as u64
}

/// What `filters` give for the box (`x0`, `y0`, `w`, `h`, device px) of `canvas`, over what it
/// holds there: opaque RGBA. `svg`: the `url()` filters, the fonts their text needs and the
/// map from layout coordinates to `canvas`; without it `url()` entries are skipped.
fn filtered_box(canvas: &Canvas, (x0, y0, w, h): (usize, usize, usize, usize), filters: &[rabbithole_style::FilterOp], svg: Option<(&crate::filter::UrlFilters, &dyn TextRaster, Matrix)>, scale: f32) -> Vec<u8> {
    // The filter input is the backdrop within the border box; blurs see
    // it extended by mirroring at the box edges (no bleeding in from
    // outside).
    // Mirroring repeats the box beyond its size: no need for more margin.
    let e = filter_margin(filters, (w, h), scale) as i32;
    let (pw, ph) = (w + 2 * e as usize, h + 2 * e as usize);
    let mirror = |i: i32, n: usize| -> usize {
        let n = n as i32;
        let m = if i < 0 { -i - 1 } else if i >= n { 2 * n - i - 1 } else { i };
        m.clamp(0, n - 1) as usize
    };
    let cw = canvas.width as usize;
    let mut data = Vec::with_capacity(pw * ph);
    for py in 0..ph {
        let y = y0 + mirror(py as i32 - e, h);
        let start = y * cw + x0;
        let row = &canvas.data[start..start + w];
        data.extend((-e..0).map(|x| row[mirror(x, w)]));
        data.extend_from_slice(row);
        data.extend((0..e).map(|x| row[mirror(x + w as i32, w)]));
    }
    // A wide single blur: the reduced copy, enlarged and composited over the backdrop in one pass.
    let fast = match filters {
        [rabbithole_style::FilterOp::Blur(sigma)] => rabbithole_svg::filter::css::reduced_backdrop_over(&data, pw, ph, e as usize, sigma * scale),
        _ => None,
    };
    if let Some(rgba) = fast { return rgba; }
    {
        let mut px = crate::filter::from_opaque(&data, pw, ph);
        match svg {
            Some((u, fonts, lm)) => {
                // Layout coordinates → buffer pixels.
                let lm = rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, -(x0 as f32 - e as f32), -(y0 as f32 - e as f32)], lm);
                px = u.apply(filters, px, &lm, scale, fonts);
            }
            None => crate::filter::apply(&mut px, filters, scale),
        }
        // Keep the box's part, composited over the original backdrop (drop
        // shadows / opacity may leave it partly transparent).
        let mut rgba = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let i = (y + e as usize) * pw + x + e as usize;
                let c = px.px[(y + e as usize) * px.w + x + e as usize];
                let o = data[i];
                let ch = |s: u32| ((o >> s) & 0xff) as f32 / 255.0;
                let inv = 1.0 - c[3];
                for (k, s) in [16u32, 8, 0].into_iter().enumerate() {
                    rgba.push(((c[k] + ch(s) * inv).clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                }
                rgba.push(255);
            }
        }
        rgba
    }
}

pub(crate) fn paint_item(item: &DisplayItem, canvas: &mut Canvas, fonts: &dyn TextRaster, st: &mut State, device_view: Rect) {
    let (dx, dy) = (st.dx, st.dy);
    let view = st.views.last().copied().unwrap_or(device_view);
    match item {
        DisplayItem::PushClip(r) => {
            let r = snap(r.translate(dx, dy), canvas);
            canvas.push_clip(r);
            st.clips.push(true);
        }
        DisplayItem::PushClipRounded(r, radii) => {
            let r = r.translate(dx, dy);
            if st.ext && radii.iter().any(|(h, v)| *h > 0.0 && *v > 0.0) {
                canvas.push_clip_rounded(r, translate_radii(*radii));
            } else {
                canvas.push_clip(r);
            }
            st.clips.push(true);
        }
        DisplayItem::PushClipPath { bounds, clip, anchor } => {
            if st.ext {
                use crate::clip_path::PaintClip;
                // Follow the box when `snap` moves it to device pixels.
                let (mut dx, mut dy) = (dx, dy);
                if is_unit_shift(&canvas.transform()) {
                    let (ax, ay) = (anchor.x + dx, anchor.y + dy);
                    dx += round_half_up(ax) - ax;
                    dy += round_half_up(ay) - ay;
                }
                let shifted = dx != 0.0 || dy != 0.0;
                match clip {
                    PaintClip::Path { path, rule, rounded } => {
                        if let Some((r, radii)) = rounded.filter(|(_, q)| q.iter().any(|(h, v)| *h > 0.0 && *v > 0.0)) {
                            canvas.push_clip_rounded(r.translate(dx, dy), radii);
                        } else if shifted {
                            canvas.push_clip_path(&rabbithole_style::shapes::translate_path(path, dx, dy), *rule);
                        } else {
                            canvas.push_clip_path(path, *rule);
                        }
                    }
                    PaintClip::Svg(shape) => {
                        if shifted { canvas.push_transform([1.0, 0.0, 0.0, 1.0, dx, dy]); }
                        canvas.push_clip_shape(shape);
                        if shifted { canvas.pop_transform(); }
                    }
                }
            } else {
                canvas.push_clip(bounds.translate(dx, dy));
            }
            st.clips.push(true);
        }
        DisplayItem::PopClip => {
            if let Some(true) = st.clips.pop() {
                canvas.pop_clip();
            }
        }
        DisplayItem::PushTransform(m) => {
            if is_translation(m) {
                st.dx += m[4];
                st.dy += m[5];
                st.frames.push(Frame::Translate(dx, dy));
            } else if st.ext {
                // Compose: canvas space = translate(dx,dy) · M · doc. The
                // canvas transform applies to coordinates we already
                // translated, so conjugate M by the current translation.
                let t = [1.0, 0.0, 0.0, 1.0, dx, dy];
                let ti = [1.0, 0.0, 0.0, 1.0, -dx, -dy];
                let mm = rabbithole_style::multiply_matrix(rabbithole_style::multiply_matrix(t, *m), ti);
                canvas.push_transform(mm);
                st.frames.push(Frame::Canvas);
                let local = match crate::tree::invert_matrix(canvas.transform()) {
                    Some(inv) => rabbithole_gfx::path::transform_rect_bounds(&inv, canvas.clip()),
                    None => Rect::new(0.0, 0.0, 0.0, 0.0),
                };
                st.views.push(local);
            } else {
                // Approximate unsupported transforms by their translation.
                st.dx += m[4];
                st.dy += m[5];
                st.frames.push(Frame::Translate(dx, dy));
            }
        }
        DisplayItem::PopTransform => match st.frames.pop() {
            // Restore the saved offset: subtracting the delta again would
            // leave a rounding residue that depends on which earlier
            // groups were walked.
            Some(Frame::Translate(x, y)) => {
                st.dx = x;
                st.dy = y;
            }
            Some(Frame::Canvas) => {
                canvas.pop_transform();
                st.views.pop();
            }
            _ => {}
        },
        DisplayItem::PushLayer(bounds) => {
            if st.ext {
                canvas.begin_layer(bounds.translate(dx, dy));
                st.layers.push(true);
            } else {
                st.layers.push(false);
            }
        }
        DisplayItem::PopLayer(opacity) => {
            if let Some(true) = st.layers.pop() {
                let blend = std::mem::take(&mut st.blend);
                match (st.mask.take(), blend) {
                    (alpha, b) if b != 0 => canvas.end_layer_blend(*opacity, b, alpha.as_deref()),
                    (Some(alpha), _) => canvas.end_layer_masked(*opacity, &alpha),
                    (None, _) => canvas.end_layer(*opacity),
                }
            }
        }
        DisplayItem::Filtered { bounds, filters, items, svg } => {
            paint_filtered(*bounds, filters, svg.as_ref(), items, canvas, fonts, st, view);
        }
        DisplayItem::BackdropFilter { rect, radii, filters, svg } => {
            paint_backdrop(*rect, *radii, filters, svg.as_deref(), canvas, fonts, st, view);
        }
        DisplayItem::Blended { bounds, mode, opacity, items } => {
            paint_blended(*bounds, *mode, *opacity, items, canvas, fonts, st, view);
        }
        DisplayItem::Isolated { bounds, items } => {
            paint_isolated(*bounds, items, canvas, fonts, st, view);
        }
        DisplayItem::Transform3d(g) => {
            if st.ext {
                let region = canvas.clip();
                crate::paint3d::paint_group(g, canvas, fonts, st, region);
            } else {
                for it in &g.items {
                    paint_item(it, canvas, fonts, st, device_view);
                }
            }
        }
        DisplayItem::LayerBlend(mode) => {
            if st.layers.last() == Some(&true) {
                st.blend = *mode;
            }
        }
        // (Read by the enclosing LayerMask only.)
        DisplayItem::MaskComposite(_) => {}
        DisplayItem::LayerMask(items) => {
            st.mask = None;
            if st.layers.last() == Some(&true) {
                st.mask = layer_mask_alpha(items, canvas, fonts, st);
            }
        }
        DisplayItem::PushFixed => {
            // Fixed items are in viewport coordinates: drop the scroll.
            st.fixed_saved = Some((st.dx, st.dy));
            st.dx = st.fixed_origin.0;
            st.dy = st.fixed_origin.1;
        }
        DisplayItem::PopFixed => {
            if let Some((x, y)) = st.fixed_saved.take() {
                st.dx = x;
                st.dy = y;
            }
        }
        DisplayItem::Rect { rect, color, radius } => {
            let r = snap(rect.translate(dx, dy), canvas);
            if r.intersect(&view).is_empty() || color.is_transparent() {
                return;
            }
            if *radius > 0.5 {
                canvas.fill_rounded_rect(r, *radius, *color);
            } else {
                canvas.fill_rect(r, *color);
            }
        }
        DisplayItem::RectRadii { rect, radii, paint } => {
            let r = snap(rect.translate(dx, dy), canvas);
            if r.intersect(&view).is_empty() {
                return;
            }
            if st.ext {
                canvas.fill_rounded_rect_radii(r, *radii, &shift_paint(paint, dx, dy));
            } else {
                let c = average_color(paint);
                match uniform_radius(radii) {
                    Some(rad) if rad > 0.5 => canvas.fill_rounded_rect(r, rad, c),
                    _ => canvas.fill_rect(r, c),
                }
            }
        }
        DisplayItem::Border {
            rect,
            widths,
            colors,
            styles,
            radii,
        } => {
            let r = snap(rect.translate(dx, dy), canvas);
            if r.intersect(&view).is_empty() {
                return;
            }
            let mut w = *widths;
            let mut c = *colors;
            for i in 0..4 {
                if styles[i] == BorderStyle::None {
                    w[i] = 0.0;
                }
                if w[i] <= 0.0 {
                    c[i] = Color::TRANSPARENT;
                }
            }
            let s = [style_code(styles[0]), style_code(styles[1]), style_code(styles[2]), style_code(styles[3])];
            match uniform_radius(radii) {
                Some(rad) => canvas.stroke_rect(r, w, c, s, rad),
                None if st.ext => canvas.stroke_rect_radii(r, w, c, s, *radii),
                None => canvas.stroke_rect(r, w, c, s, radii[0].0.min(radii[0].1)),
            }
        }
        DisplayItem::BoxShadow {
            rect,
            radii,
            offset,
            blur,
            spread,
            color,
            inset,
        } => {
            let r = rect.translate(dx, dy);
            let reach = blur * 2.0 + spread.abs() + offset.0.abs().max(offset.1.abs());
            let test = Rect::new(r.x - reach, r.y - reach, r.w + 2.0 * reach, r.h + 2.0 * reach);
            if test.intersect(&view).is_empty() {
                return;
            }
            if st.ext {
                canvas.draw_box_shadow(r, *radii, *offset, *blur, *spread, *color, *inset);
            } else if !*inset {
                // Hard shadow fallback.
                let sr = Rect::new(r.x + offset.0 - spread, r.y + offset.1 - spread, r.w + 2.0 * spread, r.h + 2.0 * spread);
                let c = color.scale_alpha(if *blur > 0.0 { 0.5 } else { 1.0 });
                match uniform_radius(radii) {
                    Some(rad) if rad > 0.5 => canvas.fill_rounded_rect(sr, rad, c),
                    _ => canvas.fill_rect(sr, c),
                }
            }
        }
        DisplayItem::Text {
            x,
            y,
            font,
            size,
            color,
            text,
            letter_spacing,
            word_spacing,
            shadows,
            stroke,
            small_caps,
            oblique,
        } => {
            let (px, py) = (x + dx, y + dy);
            if !text_in_view(px, py, *size, shadows, *stroke, view) {
                return;
            }
            if *word_spacing != 0.0 {
                // A justified run: each word is drawn at its place, moved
                // by the extra space after the separators before it.
                let glyphs = fonts.shape(*font, *size, text, *letter_spacing);
                for (start, end, seps) in word_pieces(text) {
                    let off = glyphs.iter().find(|g| g.byte_index >= start).map_or(0.0, |g| g.x) + *word_spacing * seps as f32;
                    let item = DisplayItem::Text {
                        x: *x + off,
                        y: *y,
                        font: *font,
                        size: *size,
                        color: *color,
                        text: text[start..end].to_string(),
                        letter_spacing: *letter_spacing,
                        word_spacing: 0.0,
                        shadows: shadows.clone(),
                        stroke: *stroke,
                        small_caps: *small_caps,
                        oblique: *oblique,
                    };
                    paint_item(&item, canvas, fonts, st, device_view);
                }
                return;
            }
            if st.ext {
                for sh in shadows.iter().rev() {
                    canvas.draw_text_shadow(fonts, *font, *size, text, px + sh.x, py + sh.y, *letter_spacing, sh.color, sh.blur);
                }
            } else {
                for sh in shadows.iter().rev() {
                    draw_text_basic(canvas, fonts, *font, *size, text, px + sh.x, py + sh.y, sh.color, *letter_spacing);
                }
            }
            let outline = |canvas: &mut Canvas, s: crate::tree::GlyphStroke| {
                canvas.stroke_text_ext(fonts, *font, *size, text, px, py, s.color, s.width, *letter_spacing, *small_caps, *oblique);
            };
            if let Some(s) = stroke.filter(|s| s.first) { outline(canvas, s); }
            if color.a == 0 {
                // Invisible glyphs (only their shadows show).
            } else if st.ext && (*small_caps || *oblique || letter_spacing.abs() >= 0.01) {
                canvas.draw_text_ext(fonts, *font, *size, text, px, py, *color, *letter_spacing, *small_caps, *oblique);
            } else {
                draw_text_basic(canvas, fonts, *font, *size, text, px, py, *color, *letter_spacing);
            }
            if let Some(s) = stroke.filter(|s| !s.first) { outline(canvas, s); }
        }
        DisplayItem::Image { rect, src, image, opacity, zoom, pixelated } => {
            let placed = if image.frame_raster { frame_raster_rect(rect.translate(dx, dy), image, canvas, st.ext) } else { None };
            let (r, crop) = match placed {
                Some((r, crop)) => (r, crop),
                None => (snap(rect.translate(dx, dy), canvas), None),
            };
            let src = crop.as_ref().unwrap_or(src);
            if r.intersect(&view).is_empty() {
                return;
            }
            let full = src.x <= 0.0
                && src.y <= 0.0
                && (src.w - image.width as f32).abs() < 0.5
                && (src.h - image.height as f32).abs() < 0.5;
            canvas.image_smoothing = !*pixelated;
            canvas.fast_image_scaling = image_is_fast(image);
            if image.vector.is_some() && src.w > 0.0 && src.h > 0.0 {
                // Render vector images at the device size they cover.
                let m = canvas.transform();
                let whole = (rect.w / src.w * image.width as f32, rect.h / src.h * image.height as f32);
                let sized = vector_at_size(image, whole.0, whole.1, vector_scale(&m, whole.0, whole.1), *zoom);
                let (fx, fy) = (sized.width as f32 / image.width as f32, sized.height as f32 / image.height as f32);
                let src2 = Rect::new(src.x * fx, src.y * fy, src.w * fx, src.h * fy);
                if full && st.ext {
                    canvas.draw_image(&sized, r, *opacity);
                } else if st.ext {
                    canvas.draw_image_region(&sized, src2, r, *opacity);
                } else {
                    canvas.draw_image(&sized, r, *opacity);
                }
            } else if full || !st.ext {
                canvas.draw_image(image, r, *opacity);
            } else {
                canvas.draw_image_region(image, *src, r, *opacity);
            }
            canvas.image_smoothing = true;
            canvas.fast_image_scaling = false;
        }
        DisplayItem::ImageTiled {
            image,
            area,
            origin,
            tile,
            repeat_x,
            repeat_y,
            opacity,
            zoom,
            pixelated,
        } => {
            let a = snap(area.translate(dx, dy), canvas);
            if a.intersect(&view).is_empty() {
                return;
            }
            let o = if is_unit_shift(&canvas.transform()) { Point { x: round_half_up(origin.x + dx), y: round_half_up(origin.y + dy) } } else { Point { x: origin.x + dx, y: origin.y + dy } };
            canvas.image_smoothing = !*pixelated;
            let image = if image.vector.is_some() {
                let m = canvas.transform();
                vector_at_size(image, tile.0, tile.1, vector_scale(&m, tile.0, tile.1), *zoom)
            } else {
                image.clone()
            };
            let image = &image;
            if st.ext {
                canvas.draw_image_tiled(image, a, o, *tile, *repeat_x, *repeat_y, *opacity);
            } else {
                // Manual tiling with the basic API.
                canvas.push_clip(a);
                let (tw, th) = *tile;
                if tw > 0.5 && th > 0.5 {
                    let x0 = if *repeat_x { o.x - ((o.x - a.x) / tw).ceil() * tw } else { o.x };
                    let y0 = if *repeat_y { o.y - ((o.y - a.y) / th).ceil() * th } else { o.y };
                    let mut y = y0;
                    let mut guard = 0;
                    while y < a.bottom() && guard < 10_000 {
                        let mut x = x0;
                        while x < a.right() && guard < 10_000 {
                            canvas.draw_image(image, Rect::new(x, y, tw, th), *opacity);
                            guard += 1;
                            if !*repeat_x {
                                break;
                            }
                            x += tw;
                        }
                        if !*repeat_y {
                            break;
                        }
                        y += th;
                    }
                }
                canvas.pop_clip();
            }
            canvas.image_smoothing = true;
        }
        DisplayItem::Line {
            x0,
            y0,
            x1,
            y1,
            width,
            color,
            style,
        } => {
            let (ax, ay, bx, by) = (x0 + dx, y0 + dy, x1 + dx, y1 + dy);
            if ay.max(by) + width < view.y || ay.min(by) - width > view.bottom() || ax.max(bx) < view.x || ax.min(bx) > view.right() {
                return;
            }
            draw_decoration_line(canvas, ax, ay, bx, by, *width, *color, *style);
        }
    }
}

/// The words of a justified run as (start, end, separators before it): each
/// ends after a word separator or at the end of the text. Painting and font
/// preparation share this split.
pub(crate) fn word_pieces(text: &str) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut seps = 0usize;
    for (i, c) in text.char_indices() {
        let end = i + c.len_utf8();
        if crate::tree::is_word_separator(c) || end == text.len() {
            out.push((start, end, seps));
            start = end;
            seps += 1;
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
/// Whether a text run with its baseline origin at (`px`, `py`), or one of its
/// shadows (offset and blurred), can reach `view`. The run's own extent is
/// bounded vertically and on the right (nothing is culled on the left).
fn text_in_view(px: f32, py: f32, size: f32, shadows: &[Shadow], stroke: Option<crate::tree::GlyphStroke>, view: Rect) -> bool {
    let reaches = |ox: f32, oy: f32, pad: f32| {
        let (x, y) = (px + ox, py + oy);
        !(y + size + pad < view.y - 2.0 || y - size * 1.5 - pad > view.bottom() + 2.0 || x - pad > view.right())
    };
    reaches(0.0, 0.0, stroke.map_or(0.0, |s| s.outset())) || shadows.iter().any(|s| reaches(s.x, s.y, s.blur.abs() * 3.0 + 2.0))
}

fn draw_text_basic(canvas: &mut Canvas, fonts: &dyn TextRaster, font: FontId, size: f32, text: &str, px: f32, py: f32, color: Color, letter_spacing: f32) {
    if letter_spacing.abs() < 0.01 {
        canvas.draw_text(fonts, font, size, text, px, py, color);
    } else {
        for g in fonts.shape(font, size, text, letter_spacing) {
            let bmp = fonts.rasterize(g.font, g.glyph, size);
            if bmp.width == 0 || bmp.height == 0 {
                continue;
            }
            let gx = (px + g.x + g.dx).round() as i32 + bmp.left;
            let gy = (py - g.dy).round() as i32 - bmp.top;
            canvas.draw_glyph(&bmp, gx, gy, color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_decoration_line(canvas: &mut Canvas, ax: f32, ay: f32, bx: f32, by: f32, width: f32, color: Color, style: TextDecorationStyle) {
    let horizontal = (ay - by).abs() < 0.01;
    if !horizontal {
        canvas.draw_line(ax, ay, bx, by, width, color);
        return;
    }
    let (x0, x1) = (ax.min(bx), ax.max(bx));
    let y = ay - width / 2.0;
    match style {
        TextDecorationStyle::Solid => canvas.fill_rect(Rect::new(x0, y, x1 - x0, width), color),
        TextDecorationStyle::Double => {
            canvas.fill_rect(Rect::new(x0, y - width, x1 - x0, width), color);
            canvas.fill_rect(Rect::new(x0, y + width, x1 - x0, width), color);
        }
        TextDecorationStyle::Dotted | TextDecorationStyle::Dashed => {
            let dash = if style == TextDecorationStyle::Dotted { width.max(1.0) } else { width.max(1.0) * 3.0 };
            let gap = dash;
            let mut x = x0;
            let mut guard = 0;
            while x < x1 && guard < 100_000 {
                let w = dash.min(x1 - x);
                canvas.fill_rect(Rect::new(x, y, w, width), color);
                x += dash + gap;
                guard += 1;
            }
        }
        TextDecorationStyle::Wavy => {
            // A sine wave (Blink: amplitude ~1.5× the thickness, a period
            // of ~6× it), stroked as one polyline.
            let amp = (width * 1.5).max(1.0);
            let period = (width * 6.0).max(6.0);
            let mut path = vec![rabbithole_gfx::PathSeg::MoveTo(Point { x: x0, y: ay })];
            let n = (((x1 - x0) / 1.0).ceil() as usize).min(100_000);
            for i in 1..=n {
                let x = (x0 + i as f32).min(x1);
                let y = ay - amp * ((x - x0) / period * std::f32::consts::TAU).sin();
                path.push(rabbithole_gfx::PathSeg::LineTo(Point { x, y }));
            }
            let style = rabbithole_gfx::StrokeStyle { width: width.max(1.0), ..Default::default() };
            canvas.stroke_path(&path, &style, &Paint::Solid(color));
        }
    }
}

#[allow(dead_code)]
fn unused(_: &Shadow) {}

#[cfg(test)]
mod video_plane_tests {
    use super::*;
    use std::sync::Arc;
    use rabbithole_gfx::Image;

    #[test]
    fn promote_an_unobstructed_clipped_video_at_the_painted_scroll() {
        let image = Arc::new(Image::new(4, 4, vec![255; 64]));
        let src = Rect::new(1.0, 0.0, 3.0, 4.0);
        let mut list = DisplayList::default();
        let rect = Rect::new(5.0, 4.0, 18.0, 16.0);
        let viewport = Rect::new(0.0, 52.0, 80.0, 50.0);
        list.items = vec![
            DisplayItem::PushFixed,
            DisplayItem::PushClip(Rect::new(5.0, 5.0, 10.0, 9.0)),
            DisplayItem::Image { rect, src, image: image.clone(), opacity: 1.0, zoom: 1.0, pixelated: true },
            DisplayItem::PopClip, DisplayItem::PopFixed,
        ];
        let plane = video_plane(&list, &image, viewport, 2.0, &FontContext::new()).unwrap();
        assert_eq!(plane.dest.y, 56.0);
        assert_eq!((plane.clip.y, plane.clip.h), (57.0, 9.0));
        assert_eq!((plane.src.x, plane.src.w), (1.0, 3.0));
        assert!(plane.pixelated);
        list.items.push(DisplayItem::Rect { rect: plane.clip, color: Color::WHITE, radius: 0.0 });
        assert!(video_plane(&list, &image, viewport, 2.0, &FontContext::new()).is_none());
        list.items.pop();
        list.items.insert(0, DisplayItem::PushLayer(viewport));
        list.items.push(DisplayItem::PopLayer(0.5));
        assert!(video_plane(&list, &image, viewport, 2.0, &FontContext::new()).is_none());
    }

    #[test]
    fn fractional_video_matches_updated_content_on_the_device_grid() {
        let fonts = FontContext::new();
        let viewport = Rect::new(0.0, 8.0, 64.0, 48.0);
        let background = Color::rgb(27, 53, 91);
        let picture = |phase: u8| {
            let pixels = (0..72*48).flat_map(|i| [(i*19) as u8 ^ phase, (i*81) as u8,
                (i*13) as u8 ^ phase, 255]).collect();
            let mut image = Image::new(72, 48, pixels);
            image.video_frame = true;
            Arc::new(image)
        };
        let old = picture(0);
        let next = picture(219);
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let small = Rect::new(0.5, 0.25, 19.0, 15.0);
            let large = Rect::new(1.5, 0.25, 57.0, 41.0);
            for (pixelated, src) in [(false, small), (true, small), (false, large), (true, large)] {
                for controls in [false, true] {
                    let rect = Rect::new(3.25, 12.75, 26.5, 15.75);
                    let scene = |image: Arc<Image>| {
                        let mut list = DisplayList::default();
                        list.items.push(DisplayItem::Rect { rect: Rect::new(2.0, 9.0, 13.0, 24.0),
                            color: Color::rgb(187, 91, 29), radius: 0.0 });
                        list.items.push(DisplayItem::PushClip(Rect::new(4.25, 8.0, 38.0, 33.75)));
                        list.items.push(DisplayItem::Image { rect, src,
                            image, opacity: 1.0, zoom: 1.0, pixelated });
                        if controls {
                            list.items.push(DisplayItem::Rect { rect: Rect::new(13.5, 16.0, 22.0, 7.5),
                                color: Color::rgba(170, 80, 10, 140), radius: 1.0 });
                        }
                        list.items.push(DisplayItem::PopClip);
                        list
                    };
                    let paint = |list: &DisplayList| {
                        let mut c = Canvas::new((viewport.w * scale) as u32, (viewport.h * scale) as u32);
                        c.clear(background);
                        c.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
                        paint_with_fixed_origin(list, &mut c, &fonts, viewport.x, viewport.y, (0.0, 0.0));
                        c.pop_transform();
                        c
                    };
                    let first = scene(old.clone());
                    let mut actual = paint(&first);
                    let plane = video_plane_on_background(&first, &old, viewport, scale, &fonts, background).unwrap();
                    let area = Rect::new(0.0, 0.0, actual.width as f32, actual.height as f32);
                    for image in [&next, &old] {
                        let expected = paint(&scene(Arc::clone(image)));
                        assert!(plane.composite(&mut actual, image.pixels(), (72, 48), area,
                            (viewport.x, viewport.y), scale));
                        for (i, (&a,&b)) in actual.data.iter().zip(&expected.data).enumerate() {
                            for shift in [0,8,16] {
                                assert!(((a>>shift)&255u32).abs_diff((b>>shift)&255) <= if controls { 2 } else { 0 },
                                    "scale={scale} pixelated={pixelated} controls={controls} pixel={i} {a:x} {b:x}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn scrolled_video_matches_the_overscanned_page_blit() {
        let fonts = FontContext::new();
        let picture = |value: u8| {
            let mut image = Image::new(8, 6, (0..48).flat_map(|i|
                [value ^ (i * 19) as u8, (i * 7) as u8, value, 255]).collect());
            image.video_frame = true;
            Arc::new(image)
        };
        let old = picture(0x38);
        let new = picture(0xb5);
        let scene = |picture: &Arc<Image>, fixed: bool| {
            let mut list = DisplayList::default();
            if fixed { list.items.push(DisplayItem::PushFixed); }
            list.items.push(DisplayItem::PushClip(Rect::new(2.5, 3.75, 21.5, 24.75)));
            list.items.push(DisplayItem::Image { rect: Rect::new(1.75, 4.5, 18.5, 15.25),
                src: Rect::new(0.0, 0.0, 8.0, 6.0), image: picture.clone(), opacity: 1.0, zoom: 1.0, pixelated: false });
            list.items.push(DisplayItem::PopClip);
            if fixed { list.items.push(DisplayItem::PopFixed); }
            list.items.push(DisplayItem::PushFixed);
            list.items.push(DisplayItem::Rect { rect: Rect::new(4.25, 4.5, 11.0, 2.75),
                color: Color::rgba(110, 43, 92, 131), radius: 0.0 });
            list.items.push(DisplayItem::PopFixed);
            list
        };
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for phase in [0.25, 0.5, 0.75] {
                let canvas_y = 2.0 / scale;
                let viewport = Rect::new(0.0, canvas_y + (5.0 + phase) / scale, 32.0, 24.0);
                for fixed in [false, true] {
                    let render = |list: &DisplayList| {
                        let mut backing = Canvas::new((viewport.w * scale) as u32, (40.0 * scale) as u32);
                        backing.clear(Color::WHITE);
                        backing.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
                        paint_with_fixed_origin(list, &mut backing, &fonts, 0.0, canvas_y, (0.0, viewport.y - canvas_y));
                        let mut view = Canvas::new(backing.width, (viewport.h * scale) as u32);
                        let top = ((viewport.y - canvas_y) * scale).round() as usize * backing.width as usize;
                        let len = view.data.len();
                        view.data.copy_from_slice(&backing.data[top..top + len]);
                        view
                    };
                    let first = scene(&old, fixed);
                    let mut actual = render(&first);
                    let expected = render(&scene(&new, fixed));
                    let plane = video_plane_in_raster(&first, &old, viewport, scale, &fonts, Color::WHITE, canvas_y).unwrap();
                    let area = Rect::new(0.0, 0.0, actual.width as f32, actual.height as f32);
                    assert!(plane.composite(&mut actual, new.pixels(), (8, 6), area, (0.0, viewport.y), scale));
                    for (i, (&a, &b)) in actual.data.iter().zip(&expected.data).enumerate() {
                        for shift in [0, 8, 16] {
                            assert!(((a >> shift) & 255u32).abs_diff((b >> shift) & 255) <= 2,
                                "scale {scale}, phase {phase}, fixed {fixed}, pixel {i}: {a:x} vs {b:x}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn translucent_controls_and_subtitles_follow_video_scroll_and_zoom() {
        let fonts = FontContext::new();
        let mut image = Image::new(16, 16, [210, 92, 31, 255].repeat(256));
        image.video_frame = true;
        let image = Arc::new(image);
        let rect = Rect::new(4.0, 12.0, 48.0, 32.0);
        let viewport = Rect::new(0.0, 8.0, 64.0, 48.0);
        let mut list = DisplayList::default();
        list.items.push(DisplayItem::Image { rect, src: Rect::new(0.0, 0.0, 16.0, 16.0), image: image.clone(), opacity: 1.0, zoom: 1.0, pixelated: true });
        list.items.push(DisplayItem::PushLayer(rect));
        list.items.push(DisplayItem::Rect { rect: Rect::new(6.0, 21.0, 38.0, 19.0), color: Color::rgba(10, 40, 90, 148), radius: 2.0 });
        list.items.push(DisplayItem::Text {
            x: 7.0, y: 34.0, font: FontId(0), size: 12.0, color: Color::WHITE, text: "Play".into(),
            letter_spacing: 0.0, word_spacing: 0.0, shadows: Box::default(), stroke: None, small_caps: false, oblique: false,
        });
        list.items.push(DisplayItem::PopLayer(0.8));
        // An affine transform on a control uses the normal foreground painter.
        list.items.push(DisplayItem::PushTransform([0.0, 1.0, -1.0, 0.0, 48.0, 0.0]));
        list.items.push(DisplayItem::Rect { rect: Rect::new(18.0, 7.0, 6.0, 4.0), color: Color::rgba(21, 140, 32, 96), radius: 0.0 });
        list.items.push(DisplayItem::PopTransform);
        for scale in [1.0, 1.5, 2.0] {
            let mut a = Canvas::new((64.0 * scale) as u32, (48.0 * scale) as u32);
            let mut b = Canvas::new(a.width, a.height);
            a.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            paint_with_fixed_origin(&list, &mut a, &fonts, 0.0, 8.0, (0.0, 0.0));
            let v = video_plane(&list, &image, viewport, scale, &fonts).unwrap();
            let dest = Rect::new(rect.x * scale, (rect.y - 8.0) * scale, rect.w * scale, rect.h * scale);
            assert!(b.composite_video(image.pixels(), (16, 16), v.src, dest, dest, true));
            let before = b.data.clone();
            v.foreground.unwrap().paint(&mut b, dest, dest);
            assert_ne!(before, b.data);
            for (i, (reference, overlay)) in a.data.iter().zip(&b.data).enumerate() {
                for shift in [0, 8, 16] {
                    let (r, o) = ((reference >> shift) & 255u32, (overlay >> shift) & 255u32);
                    assert!(r.abs_diff(o) <= 2, "scale {scale} pixel {i}: {reference:x} vs {overlay:x}");
                }
            }
        }
        list.items.push(DisplayItem::Filtered { bounds: rect, filters: vec![rabbithole_style::FilterOp::Url("#f".into())], svg: None, items: Vec::new() });
        assert!(video_plane(&list, &image, viewport, 1.0, &fonts).is_none());
    }

    /// A video inside `border-radius` + `overflow: hidden` is still a layer: its
    /// corners show the page, and content above it stays visible.
    #[test]
    fn rounded_clip_keeps_the_corners_of_the_page() {
        let fonts = FontContext::new();
        let viewport = Rect::new(0.0, 0.0, 80.0, 50.0);
        let picture = |v: u8| {
            let mut image = Image::new(16, 16, [v, v, v, 255].repeat(256));
            image.video_frame = true;
            Arc::new(image)
        };
        let (old, new) = (picture(0), picture(255));
        let rect = Rect::new(10.0, 10.0, 40.0, 30.0);
        let scene = |image: Arc<Image>| {
            let mut list = DisplayList::default();
            list.items.push(DisplayItem::Rect { rect: viewport, color: Color::rgb(20, 60, 200), radius: 0.0 });
            list.items.push(DisplayItem::PushClipRounded(rect, [(12.0, 12.0); 4]));
            list.items.push(DisplayItem::Image { rect, src: Rect::new(0.0, 0.0, 16.0, 16.0), image, opacity: 1.0, zoom: 1.0, pixelated: false });
            list.items.push(DisplayItem::Rect { rect: Rect::new(14.0, 30.0, 20.0, 6.0), color: Color::rgb(200, 30, 30), radius: 0.0 });
            list.items.push(DisplayItem::PopClip);
            list
        };
        let (stale, fresh) = (scene(old), scene(new.clone()));
        for scale in [1.0f32, 2.0] {
            let (w, h) = ((80.0 * scale) as u32, (50.0 * scale) as u32);
            let mut reference = Canvas::new(w, h);
            reference.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            paint_with_fixed_origin(&fresh, &mut reference, &fonts, 0.0, 0.0, (0.0, 0.0));
            let mut page = Canvas::new(w, h);
            page.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            paint_with_fixed_origin(&stale, &mut page, &fonts, 0.0, 0.0, (0.0, 0.0));
            // Video compositing works in device pixels: it needs an identity transform.
            page.pop_transform();
            let plane = video_plane(&fresh, &new, viewport, scale, &fonts).expect("rounded clip is a layer");
            assert!(!plane.clipped.is_empty());
            assert!(plane.foreground.is_some());
            let area = Rect::new(0.0, 0.0, w as f32, h as f32);
            assert!(plane.composite(&mut page, new.pixels(), (16, 16), area, (0.0, 0.0), scale));
            let corner = (10.0 * scale) as usize * w as usize + (10.0 * scale) as usize;
            assert_eq!(page.data[corner] & 0xffffff, 0x143cc8, "scale {scale}: the corner shows the page");
            let centre = (25.0 * scale) as usize * w as usize + (20.0 * scale) as usize;
            assert_eq!(page.data[centre] & 0xffffff, 0xffffff);
            for (i, (a, b)) in reference.data.iter().zip(&page.data).enumerate() {
                for shift in [0, 8, 16] {
                    let (r, o) = ((a >> shift) & 255u32, (b >> shift) & 255u32);
                    assert!(r.abs_diff(o) <= 3, "scale {scale} pixel {i}: {a:x} vs {b:x}");
                }
            }
        }
    }

    /// A bar with `backdrop-filter` over the bottom of a video, holding a
    /// button, over a page: the picture is composited, then the filter runs
    /// on it, then the bar's own ink goes over.
    fn backdrop_scene(image: Arc<Image>, bar: Rect, filters: Vec<rabbithole_style::FilterOp>) -> DisplayList {
        let mut list = DisplayList::default();
        list.items.push(DisplayItem::Rect { rect: Rect::new(0.0, 0.0, 120.0, 90.0), color: Color::rgb(27, 53, 91), radius: 0.0 });
        list.items.push(DisplayItem::Image { rect: Rect::new(10.0, 8.0, 100.0, 70.0), src: Rect::new(0.0, 0.0, 72.0, 48.0), image, opacity: 1.0, zoom: 1.0, pixelated: false });
        list.items.push(DisplayItem::BackdropFilter { rect: bar, radii: [(0.0, 0.0); 4], filters, svg: None });
        list.items.push(DisplayItem::Rect { rect: bar, color: Color::rgba(0, 0, 0, 77), radius: 0.0 });
        list.items.push(DisplayItem::Rect { rect: Rect::new(bar.x + 6.0, bar.y + 4.0, 12.0, bar.h - 8.0), color: Color::rgba(240, 240, 240, 230), radius: 2.0 });
        list
    }

    fn pattern(phase: u8) -> Arc<Image> {
        let pixels = (0..72 * 48).flat_map(|i| [(i * 19) as u8 ^ phase, (i * 81) as u8, (i * 13) as u8 ^ phase, 255]).collect();
        let mut image = Image::new(72, 48, pixels);
        image.video_frame = true;
        Arc::new(image)
    }

    fn paint_scene(list: &DisplayList, fonts: &dyn TextRaster, scale: f32) -> Canvas {
        let mut c = Canvas::new((120.0 * scale) as u32, (90.0 * scale) as u32);
        c.clear(Color::WHITE);
        c.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
        paint_with_fixed_origin(list, &mut c, fonts, 0.0, 0.0, (0.0, 0.0));
        c.pop_transform();
        c
    }

    #[test]
    fn backdrop_filter_over_the_video_follows_each_new_picture() {
        use rabbithole_style::FilterOp;
        let fonts = FontContext::new();
        let viewport = Rect::new(0.0, 0.0, 120.0, 90.0);
        let (old, next) = (pattern(0), pattern(219));
        for scale in [1.0f32, 1.5, 2.0, 2.75] {
            for (bar, filters) in [
                (Rect::new(10.0, 52.0, 100.0, 26.0), vec![FilterOp::Blur(4.0)]),
                (Rect::new(30.0, 40.0, 50.0, 20.0), vec![FilterOp::Blur(2.0), FilterOp::Saturate(1.8)]),
            ] {
                let first = backdrop_scene(old.clone(), bar, filters.clone());
                let mut actual = paint_scene(&first, &fonts, scale);
                let plane = video_plane(&first, &old, viewport, scale, &fonts).expect("a backdrop over the video keeps the layer");
                assert_eq!(plane.backdrops().len(), 1);
                assert!(plane.foreground.is_some());
                let area = Rect::new(0.0, 0.0, actual.width as f32, actual.height as f32);
                for image in [&next, &old, &next] {
                    let expected = paint_scene(&backdrop_scene(image.clone(), bar, filters.clone()), &fonts, scale);
                    assert!(plane.composite(&mut actual, image.pixels(), (72, 48), area, (0.0, 0.0), scale));
                    // Tolerance 3 per channel: the picture is scaled by the
                    // compositor, and the filter sees those pixels.
                    let mut worst = 0;
                    for (a, b) in actual.data.iter().zip(&expected.data) {
                        for shift in [0, 8, 16] { worst = worst.max(((a >> shift) & 255u32).abs_diff((b >> shift) & 255)); }
                    }
                    assert!(worst <= 3, "scale {scale} bar {bar:?}: pixels differ by {worst}");
                }
                // The filter really changes the picture under the bar.
                let unfiltered = paint_scene(&backdrop_scene(next.clone(), bar, Vec::new()), &fonts, scale);
                assert_ne!(unfiltered.data, actual.data);
            }
        }
    }

    #[test]
    fn pixelwise_backdrop_wider_than_the_picture_matches_a_repaint() {
        use rabbithole_style::FilterOp;
        let fonts = FontContext::new();
        let viewport = Rect::new(0.0, 0.0, 120.0, 90.0);
        let (old, next) = (pattern(0), pattern(219));
        for scale in [1.0f32, 2.75] {
            for (bar, filters) in [
                // Wider than the picture (10..110) on both sides, and on one.
                (Rect::new(0.0, 52.0, 120.0, 26.0), vec![FilterOp::Saturate(1.8), FilterOp::Brightness(0.7)]),
                (Rect::new(40.0, 40.0, 80.0, 30.0), vec![FilterOp::Invert(0.8)]),
                (Rect::new(0.0, 52.0, 120.0, 26.0), vec![FilterOp::Blur(0.0), FilterOp::Contrast(1.6)]),
            ] {
                let first = backdrop_scene(old.clone(), bar, filters.clone());
                let mut actual = paint_scene(&first, &fonts, scale);
                let plane = video_plane(&first, &old, viewport, scale, &fonts).expect("a wide pixel-wise backdrop keeps the layer");
                assert_eq!(plane.backdrops().len(), 1);
                let area = Rect::new(0.0, 0.0, actual.width as f32, actual.height as f32);
                for image in [&next, &old, &next] {
                    let expected = paint_scene(&backdrop_scene(image.clone(), bar, filters.clone()), &fonts, scale);
                    assert!(plane.composite(&mut actual, image.pixels(), (72, 48), area, (0.0, 0.0), scale));
                    let mut worst = 0;
                    for (a, b) in actual.data.iter().zip(&expected.data) {
                        for shift in [0, 8, 16] { worst = worst.max(((a >> shift) & 255u32).abs_diff((b >> shift) & 255)); }
                    }
                    assert!(worst <= 3, "scale {scale} bar {bar:?}: pixels differ by {worst}");
                }
                let unfiltered = paint_scene(&backdrop_scene(next.clone(), bar, Vec::new()), &fonts, scale);
                assert_ne!(unfiltered.data, actual.data);
            }
        }
    }

    #[test]
    fn clips_and_transforms_before_a_backdrop_are_not_ink() {
        use rabbithole_style::FilterOp;
        let fonts = FontContext::new();
        let viewport = Rect::new(0.0, 0.0, 120.0, 90.0);
        let image = pattern(0);
        let bar = Rect::new(10.0, 52.0, 100.0, 26.0);
        let mut list = backdrop_scene(image.clone(), bar, vec![FilterOp::Blur(4.0)]);
        // Empty clip and transform scopes over the bar, after the video.
        for (i, item) in [DisplayItem::PushClip(Rect::new(0.0, 0.0, 120.0, 90.0)), DisplayItem::PopClip,
            DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]), DisplayItem::PopTransform,
            DisplayItem::PushFixed, DisplayItem::PopFixed].into_iter().enumerate() {
            list.items.insert(2 + i, item);
        }
        let plane = video_plane_checked(&list, &image, viewport, 1.0, &fonts, Color::WHITE, 0.0).expect("structure paints nothing");
        assert_eq!(plane.backdrops().len(), 1);
        // Ink over the bar still rejects.
        list.items.insert(2, DisplayItem::Rect { rect: Rect::new(40.0, 60.0, 8.0, 8.0), color: Color::rgba(255, 0, 0, 128), radius: 0.0 });
        assert_eq!(video_plane_checked(&list, &image, viewport, 1.0, &fonts, Color::WHITE, 0.0).err(), Some("backdrop-over-foreground"));
    }

    #[test]
    fn a_frame_raster_with_a_fractional_size_is_cropped_to_its_box() {
        let fonts = FontContext::new();
        // 220 CSS px at 2.625 is 577.5 device px: the raster has 578 rows.
        let (scale, width, height) = (2.625f32, 40.0f32, 30.0f32);
        let (w, h) = ((width * scale).ceil() as u32, (height * scale).ceil() as u32);
        assert_ne!(height * scale, h as f32);
        let mut image = Image::new(w, h, (0..w * h).flat_map(|i| [(i % 251) as u8, (i % 241) as u8, 9, 255]).collect());
        image.frame_raster = true;
        let image = Arc::new(image);
        let (ox, oy) = (3.3f32, 4.04f32); // 10.6 device px down: the box ends a row before the raster does
        let mut list = DisplayList::default();
        list.items.push(DisplayItem::Image { rect: Rect::new(ox, oy, width, height), src: Rect::new(0.0, 0.0, w as f32, h as f32), image: image.clone(), opacity: 1.0, zoom: 1.0, pixelated: false });
        let viewport = Rect::new(0.0, 0.0, 60.0, 50.0);
        let plane = video_plane_checked(&list, &image, viewport, scale, &fonts, Color::WHITE, 0.0).expect("a fractional frame is placed 1:1");
        let (x0, y0) = ((ox * scale).round(), (oy * scale).round());
        let (x1, y1) = (((ox + width) * scale).round(), ((oy + height) * scale).round());
        assert_eq!((plane.dest.w * scale, plane.dest.h * scale), (x1 - x0, y1 - y0));
        assert_eq!((plane.src.w, plane.src.h), (x1 - x0, y1 - y0));
        assert!(plane.src.h < h as f32 || plane.src.w < w as f32, "cropped to the box");
        // Painted: exactly the box's device pixels carry the raster, nothing else changes.
        let mut c = Canvas::new((60.0 * scale) as u32, (50.0 * scale) as u32);
        c.clear(Color::WHITE);
        c.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
        paint_with_fixed_origin(&list, &mut c, &fonts, 0.0, 0.0, (0.0, 0.0));
        c.pop_transform();
        for y in 0..c.height {
            for x in 0..c.width {
                let inside = (x as f32) >= x0 && (x as f32) < x1 && (y as f32) >= y0 && (y as f32) < y1;
                let got = c.data[(y * c.width + x) as usize] & 0xffffff;
                if inside {
                    let (sx, sy) = (x - x0 as u32, y - y0 as u32);
                    let i = sy * w + sx;
                    let want = ((i % 251) << 16) | ((i % 241) << 8) | 9;
                    assert_eq!(got, want, "pixel {x},{y} is the raster's {sx},{sy}");
                } else {
                    assert_eq!(got, 0xffffff, "pixel {x},{y} outside the box is untouched");
                }
            }
        }
    }

    fn plane_scene(image: Arc<Image>, rect: Rect, body: impl FnOnce(&mut DisplayList, DisplayItem)) -> DisplayList {
        let mut list = DisplayList::default();
        list.items.push(DisplayItem::Rect { rect: Rect::new(0.0, 0.0, 120.0, 90.0), color: Color::rgb(27, 53, 91), radius: 0.0 });
        let video = DisplayItem::Image { rect, src: Rect::new(0.0, 0.0, 72.0, 48.0), image, opacity: 1.0, zoom: 1.0, pixelated: false };
        body(&mut list, video);
        list
    }

    fn grow(r: Rect, e: f32) -> Rect { Rect::new(r.x - e, r.y - e, r.w + 2.0 * e, r.h + 2.0 * e) }

    /// Composite a new picture over a plane built for the old one and compare
    /// with painting the page again.
    fn assert_same_as_repaint(build: &dyn Fn(Arc<Image>) -> DisplayList, scales: &[f32], what: &str) {
        let fonts = FontContext::new();
        let viewport = Rect::new(0.0, 0.0, 120.0, 90.0);
        let (old, next) = (pattern(0), pattern(219));
        for &scale in scales {
            let first = build(old.clone());
            let mut actual = paint_scene(&first, &fonts, scale);
            let plane = video_plane_checked(&first, &old, viewport, scale, &fonts, Color::WHITE, 0.0)
                .unwrap_or_else(|e| panic!("{what} at {scale}: rejected with {e}"));
            let area = Rect::new(0.0, 0.0, actual.width as f32, actual.height as f32);
            for image in [&next, &old, &next] {
                let expected = paint_scene(&build(image.clone()), &fonts, scale);
                assert!(plane.composite(&mut actual, image.pixels(), (72, 48), area, (0.0, 0.0), scale));
                let mut worst = 0;
                for (a, b) in actual.data.iter().zip(&expected.data) {
                    for shift in [0, 8, 16] { worst = worst.max(((a >> shift) & 255u32).abs_diff((b >> shift) & 255)); }
                }
                assert!(worst <= 3, "{what} at {scale}: pixels differ by {worst}");
            }
        }
    }

    const SCALES: [f32; 4] = [1.0, 1.5, 2.0, 2.75];

    #[test]
    fn a_plane_from_kept_rasters_is_the_one_painted_afresh() {
        use DisplayItem as D;
        let fonts = FontContext::new();
        let image = pattern(0);
        // A rounded video at a fractional place with ink over it, a fixed box, and content far below.
        let scene = |under: Color, over: f32, fixed: f32, far: f32, extra: bool| plane_scene(image.clone(), Rect::new(10.3, 200.6, 100.0, 70.0), |list, v| {
            list.items.push(D::Rect { rect: Rect::new(0.0, 190.0, 120.0, 100.0), color: under, radius: 0.0 });
            if extra { list.items.push(D::Rect { rect: Rect::new(0.0, 5000.0, 9.0, 9.0), color: Color::BLACK, radius: 0.0 }); }
            list.items.push(D::PushClipRounded(Rect::new(10.3, 200.6, 100.0, 70.0), [(9.0, 9.0); 4]));
            list.items.push(v);
            list.items.push(D::PopClip);
            list.items.push(D::Rect { rect: Rect::new(over, 220.0, 20.0, 10.0), color: Color::rgba(200, 30, 30, 170), radius: 3.0 });
            list.items.push(D::PushFixed);
            list.items.push(D::Rect { rect: Rect::new(fixed, 60.0, 15.0, 12.0), color: Color::rgb(1, 200, 3), radius: 0.0 });
            list.items.push(D::PopFixed);
            list.items.push(D::Rect { rect: Rect::new(0.0, far, 50.0, 50.0), color: Color::rgb(9, 9, 9), radius: 0.0 });
        });
        let (a, b) = (Color::rgb(240, 200, 10), Color::rgb(20, 90, 200));
        let mut reused = 0;
        for scale in [1.0, 2.625] {
            let mut kept = None;
            let mut last: Option<VideoPlane> = None;
            for (list, y) in [
                (scene(a, 30.0, 40.0, 900.0, false), 180.0), (scene(a, 30.0, 40.0, 950.0, false), 180.0), (scene(a, 30.0, 40.0, 950.0, true), 180.0),
                (scene(b, 30.0, 40.0, 950.0, true), 180.0), (scene(b, 31.0, 40.0, 950.0, true), 180.0), (scene(b, 31.0, 48.0, 950.0, true), 180.0),
                (scene(b, 31.0, 48.0, 950.0, true), 171.0), (scene(b, 31.0, 48.0, 950.0, true), 215.0), (scene(b, 31.0, 48.0, 260.0, true), 215.0),
            ] {
                let view = Rect::new(0.0, y, 120.0, 90.0);
                let fresh = video_plane_checked(&list, &image, view, scale, &fonts, Color::WHITE, y).expect("a plane");
                let got = video_plane_kept(&list, &image, view, scale, &fonts, Color::WHITE, y, (0, 0), &mut kept).expect("a plane");
                let ink = |p: &VideoPlane| p.foreground.as_ref().map(|f| f.pixels.clone());
                assert!(ink(&fresh).is_some() && ink(&got) == ink(&fresh), "foreground at {y}, scale {scale}");
                assert!(got.edges == fresh.edges && got.clipped == fresh.clipped && !got.clipped.is_empty(), "edges and clip at {y}, scale {scale}");
                assert_eq!((got.dest, got.clip, got.device_clip), (fresh.dest, fresh.clip, fresh.device_clip));
                let same = |l: &VideoPlane| Arc::ptr_eq(l.foreground.as_ref().unwrap(), got.foreground.as_ref().unwrap());
                reused += last.as_ref().is_some_and(same) as u32;
                last = Some(got);
            }
        }
        assert_eq!(reused, 4, "content far from the video leaves what was painted as it is");
    }

    #[test]
    fn filtered_groups_over_the_video_keep_the_layer() {
        use rabbithole_style::FilterOp;
        let video = Rect::new(10.0, 8.0, 100.0, 70.0);
        // An icon with a drop shadow (the shadow is part of the group's own ink).
        let shadow = vec![FilterOp::DropShadow { x: 1.0, y: 2.0, blur: 4.0, color: Color::rgba(0, 0, 0, 200), current: false }];
        let icon = Rect::new(60.0, 30.0, 18.0, 18.0);
        let e = crate::filter::spread(&shadow);
        let with_icon = |filters: Vec<FilterOp>| move |image: Arc<Image>| plane_scene(image, video, |list, v| {
            list.items.push(v);
            list.items.push(DisplayItem::Filtered { bounds: grow(icon, e), filters: filters.clone(), svg: None, items: vec![
                DisplayItem::Rect { rect: icon, color: Color::rgb(240, 240, 240), radius: 5.0 },
                DisplayItem::Rect { rect: Rect::new(64.0, 36.0, 8.0, 6.0), color: Color::rgba(200, 30, 30, 170), radius: 0.0 },
            ] });
        });
        assert_same_as_repaint(&with_icon(shadow.clone()), &SCALES, "drop-shadow icon");
        assert_same_as_repaint(&with_icon(vec![FilterOp::Blur(1.5)]), &SCALES, "blurred icon");
        assert_same_as_repaint(&with_icon(vec![FilterOp::Opacity(0.6), FilterOp::Brightness(1.3)]), &SCALES, "faded icon");
        // A brightness overlay wider than the video (pixel-wise: nothing to spread).
        let overlay = |image: Arc<Image>| plane_scene(image, video, |list, v| {
            list.items.push(v);
            list.items.push(DisplayItem::Filtered { bounds: Rect::new(0.0, 40.0, 120.0, 50.0), filters: vec![FilterOp::Brightness(1.6), FilterOp::Saturate(1.4)], svg: None, items: vec![
                DisplayItem::Rect { rect: Rect::new(0.0, 40.0, 120.0, 50.0), color: Color::rgba(90, 40, 20, 140), radius: 0.0 },
            ] });
        });
        assert_same_as_repaint(&overlay, &SCALES, "brightness overlay");
    }

    #[test]
    fn filtered_groups_that_read_beyond_the_video_name_the_reason() {
        use rabbithole_style::FilterOp;
        let fonts = FontContext::new();
        let viewport = Rect::new(0.0, 0.0, 120.0, 90.0);
        let image = pattern(0);
        let video = Rect::new(10.0, 8.0, 100.0, 70.0);
        let reason = |filters: Vec<FilterOp>, bounds: Rect| {
            let list = plane_scene(image.clone(), video, |list, v| {
                list.items.push(v);
                list.items.push(DisplayItem::Filtered { bounds, filters, svg: None, items: vec![DisplayItem::Rect { rect: bounds, color: Color::rgba(9, 9, 9, 99), radius: 0.0 }] });
            });
            video_plane_checked(&list, &image, viewport, 1.0, &fonts, Color::WHITE, 0.0).err()
        };
        let inside = Rect::new(30.0, 20.0, 20.0, 20.0);
        assert_eq!(reason(vec![FilterOp::Brightness(0.5)], inside), None);
        assert_eq!(reason(vec![FilterOp::Blur(2.0)], grow(inside, 6.0)), None);
        // A blur whose source reaches past the picture.
        assert_eq!(reason(vec![FilterOp::Blur(2.0)], Rect::new(0.0, 40.0, 120.0, 50.0)), Some("filter-spatial-beyond-video"));
        assert_eq!(reason(vec![FilterOp::Url("#f".into())], inside), Some("filter-url"));
    }

    #[test]
    fn a_pixel_wise_filter_on_a_group_with_the_video_is_applied_to_each_picture() {
        use rabbithole_style::FilterOp;
        // Whole device pixels at every scale: 104 x 72 at 2.75 is 286 x 198.
        let video = Rect::new(8.0, 8.0, 104.0, 72.0);
        for filters in [vec![FilterOp::Brightness(0.7)], vec![FilterOp::Grayscale(0.8), FilterOp::Contrast(1.3)],
            vec![FilterOp::Sepia(0.5), FilterOp::HueRotate(1.0), FilterOp::Invert(0.2), FilterOp::Saturate(1.5)]] {
            // The filter is on the <video> itself, with a label over it.
            let on_video = |image: Arc<Image>| plane_scene(image, video, |list, v| {
                list.items.push(DisplayItem::Filtered { bounds: video, filters: filters.clone(), svg: None, items: vec![v] });
                list.items.push(DisplayItem::Rect { rect: Rect::new(20.0, 50.0, 40.0, 10.0), color: Color::rgba(255, 255, 255, 180), radius: 0.0 });
            });
            assert_same_as_repaint(&on_video, &[1.0, 2.75], "filter on the video");
            // The filter is on an ancestor with siblings under and over the video.
            let on_ancestor = |image: Arc<Image>| plane_scene(image, video, |list, v| {
                list.items.push(DisplayItem::Filtered { bounds: Rect::new(0.0, 0.0, 120.0, 90.0), filters: filters.clone(), svg: None, items: vec![
                    DisplayItem::Rect { rect: Rect::new(0.0, 0.0, 120.0, 90.0), color: Color::rgb(200, 120, 40), radius: 0.0 },
                    v,
                    DisplayItem::Rect { rect: Rect::new(14.0, 12.0, 50.0, 14.0), color: Color::rgba(20, 20, 220, 150), radius: 3.0 },
                    DisplayItem::Rect { rect: Rect::new(0.0, 82.0, 120.0, 8.0), color: Color::rgb(10, 140, 60), radius: 0.0 },
                ] });
                // Unfiltered content over everything, and over the video.
                list.items.push(DisplayItem::Rect { rect: Rect::new(70.0, 20.0, 30.0, 30.0), color: Color::rgba(255, 0, 0, 120), radius: 0.0 });
            });
            assert_same_as_repaint(&on_ancestor, &[1.0, 2.75], "filter on an ancestor");
        }
    }

    /// Cost of the composite-time group filter on a phone-sized video
    /// (`cargo test --release -p rabbithole-layout group_filter_cost -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn group_filter_cost() {
        use rabbithole_style::FilterOp;
        let mut canvas = Canvas::new(1080, 608);
        canvas.clear(Color::rgb(90, 140, 200));
        let area = Rect::new(0.0, 0.0, 1080.0, 608.0);
        for filters in [vec![FilterOp::Brightness(0.8)], vec![FilterOp::Grayscale(0.5), FilterOp::Brightness(0.8), FilterOp::Contrast(1.1)]] {
            let t = std::time::Instant::now();
            for _ in 0..20 { filter_region(&mut canvas, area, &filters); }
            eprintln!("group filter {} functions over 1080x608: {:?} per picture", filters.len(), t.elapsed() / 20);
        }
    }

    #[test]
    fn a_filter_that_cannot_follow_the_picture_names_the_reason() {
        use rabbithole_style::FilterOp;
        let fonts = FontContext::new();
        let viewport = Rect::new(0.0, 0.0, 120.0, 90.0);
        let image = pattern(0);
        let video = Rect::new(8.0, 8.0, 104.0, 72.0);
        let reason = |filters: Vec<FilterOp>, rect: Rect, scale: f32| {
            let list = plane_scene(image.clone(), rect, |list, v| {
                list.items.push(DisplayItem::Filtered { bounds: grow(rect, 6.0), filters, svg: None, items: vec![v] });
            });
            video_plane_checked(&list, &image, viewport, scale, &fonts, Color::WHITE, 0.0).err()
        };
        assert_eq!(reason(vec![FilterOp::Brightness(0.7)], video, 2.75), None);
        assert_eq!(reason(vec![FilterOp::Blur(3.0)], video, 1.0), Some("video-filter-spatial"));
        assert_eq!(reason(vec![FilterOp::DropShadow { x: 1.0, y: 1.0, blur: 1.0, color: Color::BLACK, current: false }], video, 1.0), Some("video-filter-spatial"));
        assert_eq!(reason(vec![FilterOp::Opacity(0.5)], video, 1.0), Some("video-filter-opacity"));
        assert_eq!(reason(vec![FilterOp::Url("#f".into())], video, 1.0), Some("video-filter-url"));
        // A picture covering partly a device pixel mixes with what is under the group.
        assert_eq!(reason(vec![FilterOp::Brightness(0.7)], Rect::new(10.0, 8.0, 100.0, 70.0), 2.75), Some("video-filter-edges"));
        // A group inside a group.
        let list = plane_scene(image.clone(), video, |list, v| {
            let inner = DisplayItem::Filtered { bounds: video, filters: vec![FilterOp::Brightness(0.9)], svg: None, items: vec![v] };
            list.items.push(DisplayItem::Filtered { bounds: video, filters: vec![FilterOp::Brightness(0.8)], svg: None, items: vec![inner] });
        });
        assert_eq!(video_plane_checked(&list, &image, viewport, 1.0, &fonts, Color::WHITE, 0.0).err(), Some("video-in-group"));
    }

    #[test]
    fn backdrop_filter_that_cannot_be_split_names_the_reason() {
        use rabbithole_style::FilterOp;
        let fonts = FontContext::new();
        let viewport = Rect::new(0.0, 0.0, 120.0, 90.0);
        let image = pattern(0);
        let bar = Rect::new(10.0, 52.0, 100.0, 26.0);
        let reason = |list: &DisplayList| video_plane_checked(list, &image, viewport, 1.0, &fonts, Color::WHITE, 0.0).err();
        let base = backdrop_scene(image.clone(), bar, vec![FilterOp::Blur(4.0)]);
        assert_eq!(reason(&base), None);
        // An SVG filter reference.
        assert_eq!(reason(&backdrop_scene(image.clone(), bar, vec![FilterOp::Url("#f".into())])), Some("backdrop-svg"));
        // Ink painted before the box, under it.
        let mut over = base.clone();
        over.items.insert(2, DisplayItem::Rect { rect: Rect::new(40.0, 60.0, 8.0, 8.0), color: Color::rgba(255, 0, 0, 128), radius: 0.0 });
        assert_eq!(reason(&over), Some("backdrop-over-foreground"));
        // The same ink away from the box is fine.
        let mut apart = base.clone();
        apart.items.insert(2, DisplayItem::Rect { rect: Rect::new(40.0, 12.0, 8.0, 8.0), color: Color::rgba(255, 0, 0, 128), radius: 0.0 });
        assert_eq!(reason(&apart), None);
        // A blurred box reaching past the video.
        let wide = backdrop_scene(image.clone(), Rect::new(10.0, 52.0, 110.0, 26.0), vec![FilterOp::Blur(4.0)]);
        assert_eq!(reason(&wide), Some("backdrop-beyond-video"));
        // A pixel-wise one may.
        let wide = backdrop_scene(image.clone(), Rect::new(10.0, 52.0, 110.0, 26.0), vec![FilterOp::Saturate(1.8)]);
        assert_eq!(reason(&wide), None);
        // A rotated one, and a scaled one.
        let mut rotated = base.clone();
        rotated.items.insert(2, DisplayItem::PushTransform([0.0, 1.0, -1.0, 0.0, 0.0, 0.0]));
        rotated.items.insert(4, DisplayItem::PopTransform);
        assert_eq!(reason(&rotated), Some("backdrop-transform"));
        let mut scaled = base.clone();
        scaled.items.insert(2, DisplayItem::PushTransform([1.1, 0.0, 0.0, 1.1, 0.0, 0.0]));
        scaled.items.insert(4, DisplayItem::PopTransform);
        assert_eq!(reason(&scaled), Some("backdrop-scaled"));
        // Inside an opacity group.
        let mut layer = base.clone();
        layer.items.insert(2, DisplayItem::PushLayer(viewport));
        layer.items.insert(4, DisplayItem::PopLayer(0.5));
        assert_eq!(reason(&layer), Some("backdrop-in-layer"));
        // Inside its own rounded clip.
        let mut rounded = base.clone();
        rounded.items.insert(2, DisplayItem::PushClipRounded(bar, [(6.0, 6.0); 4]));
        rounded.items.insert(4, DisplayItem::PopClip);
        assert_eq!(reason(&rounded), Some("backdrop-clipped"));
    }

    /// Per-frame cost of the filter for a 360x44 CSS px bar, blur(8px), at 2.75.
    #[test]
    fn backdrop_filter_cost_per_frame() {
        use rabbithole_style::FilterOp;
        let fonts = FontContext::new();
        let scale = 2.75f32;
        let (w, h) = (360.0f32, 203.0f32);
        let viewport = Rect::new(0.0, 0.0, w, h);
        let image = pattern(0);
        let scene = |filters: Vec<FilterOp>| {
            let mut list = DisplayList::default();
            list.items.push(DisplayItem::Image { rect: viewport, src: Rect::new(0.0, 0.0, 72.0, 48.0), image: image.clone(), opacity: 1.0, zoom: 1.0, pixelated: false });
            let bar = Rect::new(0.0, h - 44.0, w, 44.0);
            if !filters.is_empty() { list.items.push(DisplayItem::BackdropFilter { rect: bar, radii: [(0.0, 0.0); 4], filters, svg: None }); }
            list.items.push(DisplayItem::Rect { rect: bar, color: Color::rgba(0, 0, 0, 77), radius: 0.0 });
            list
        };
        let time = |list: &DisplayList| {
            let plane = video_plane(list, &image, viewport, scale, &fonts).expect("layer");
            let mut c = Canvas::new((w * scale) as u32, (h * scale) as u32);
            let area = Rect::new(0.0, 0.0, c.width as f32, c.height as f32);
            plane.composite(&mut c, image.pixels(), (72, 48), area, (0.0, 0.0), scale);
            let start = std::time::Instant::now();
            for _ in 0..20 { plane.composite(&mut c, image.pixels(), (72, 48), area, (0.0, 0.0), scale); }
            start.elapsed().as_secs_f64() * 1000.0 / 20.0
        };
        let (plain, blurred) = (time(&scene(Vec::new())), time(&scene(vec![FilterOp::Blur(8.0)])));
        eprintln!("rh_video backdrop cost: composite {plain:.2} ms without, {blurred:.2} ms with blur(8px) over 360x44 CSS px at scale {scale}");
    }

    #[test]
    fn checked_plane_names_the_reason() {
        let image = Arc::new(Image::new(4, 4, vec![255; 64]));
        let viewport = Rect::new(0.0, 0.0, 80.0, 50.0);
        let mut list = DisplayList::default();
        list.items = vec![
            DisplayItem::PushLayer(viewport),
            DisplayItem::Image { rect: viewport, src: Rect::new(0.0, 0.0, 4.0, 4.0), image: image.clone(), opacity: 1.0, zoom: 1.0, pixelated: true },
            DisplayItem::PopLayer(0.5),
        ];
        let fonts = FontContext::new();
        let reason = video_plane_checked(&list, &image, viewport, 1.0, &fonts, Color::WHITE, 0.0).err();
        assert_eq!(reason, Some("video-opacity-group"));
    }

    /// A video inside `transform: scale(1.005)` (a zoom some players apply) is
    /// placed by the transform and stays a layer.
    #[test]
    fn scaled_video_is_a_layer() {
        let fonts = FontContext::new();
        let viewport = Rect::new(0.0, 0.0, 80.0, 50.0);
        let picture = |v: u8| {
            let mut image = Image::new(16, 16, [v, v, v, 255].repeat(256));
            image.video_frame = true;
            Arc::new(image)
        };
        let (old, new) = (picture(0), picture(255));
        let rect = Rect::new(10.0, 10.0, 40.0, 30.0);
        let scene = |image: Arc<Image>| {
            let mut list = DisplayList::default();
            list.items.push(DisplayItem::Rect { rect: viewport, color: Color::rgb(20, 60, 200), radius: 0.0 });
            list.items.push(DisplayItem::PushClip(Rect::new(0.0, 0.0, 80.0, 50.0)));
            list.items.push(DisplayItem::PushTransform([1.1, 0.0, 0.0, 1.1, -3.0, -2.0]));
            list.items.push(DisplayItem::Image { rect, src: Rect::new(0.0, 0.0, 16.0, 16.0), image, opacity: 1.0, zoom: 1.0, pixelated: false });
            list.items.push(DisplayItem::Rect { rect: Rect::new(14.0, 30.0, 20.0, 6.0), color: Color::rgb(200, 30, 30), radius: 0.0 });
            list.items.push(DisplayItem::PopTransform);
            list.items.push(DisplayItem::PopClip);
            list
        };
        let (stale, fresh) = (scene(old), scene(new.clone()));
        let plane = video_plane(&fresh, &new, viewport, 1.0, &fonts).expect("a scaled video is a layer");
        assert!((plane.dest.x - 8.0).abs() < 1e-3 && (plane.dest.w - 44.0).abs() < 1e-3, "{:?}", plane.dest);
        assert!((plane.dest.y - 9.0).abs() < 1e-3 && (plane.dest.h - 33.0).abs() < 1e-3, "{:?}", plane.dest);
        // A rotation still is not.
        let mut rotated = fresh.clone();
        rotated.items[2] = DisplayItem::PushTransform([0.0, 1.0, -1.0, 0.0, 0.0, 0.0]);
        assert_eq!(video_plane_checked(&rotated, &new, viewport, 1.0, &fonts, Color::WHITE, 0.0).err(), Some("transformed-video"));
        let mut reference = Canvas::new(80, 50);
        reference.push_transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        paint_with_fixed_origin(&fresh, &mut reference, &fonts, 0.0, 0.0, (0.0, 0.0));
        let mut page = Canvas::new(80, 50);
        page.push_transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        paint_with_fixed_origin(&stale, &mut page, &fonts, 0.0, 0.0, (0.0, 0.0));
        let area = Rect::new(0.0, 0.0, 80.0, 50.0);
        assert!(plane.composite(&mut page, new.pixels(), (16, 16), area, (0.0, 0.0), 1.0));
        for y in 0..50usize {
            for x in 0..80usize {
                // Skip the antialiased perimeter of the scaled picture.
                if x < 10 || x > 50 || y < 11 || y > 40 { continue; }
                let (a, b) = (reference.data[y * 80 + x], page.data[y * 80 + x]);
                for shift in [0, 8, 16] {
                    assert!(((a >> shift) & 255).abs_diff((b >> shift) & 255) <= 3, "pixel {x},{y}: {a:x} vs {b:x}");
                }
            }
        }
    }
}

#[cfg(test)]
mod band_parts_tests {
    use super::*;

    #[test]
    fn a_tall_band_is_gathered_into_a_block_of_its_size() {
        let (w, h) = (1024u32, 2000u32);
        let ink = vec![0xff00_0001u32; 256 * 256];
        // Rows of tiles 0 to 5 and 7 have ink: a tall band that ends early, and a small one.
        let layer = PageLayer::from_tile_rows(w, h, (0, 0), 256, LayerMotion::Scroll, |_, r| if r == 6 { TileRef::Empty } else { TileRef::Pixels(&ink) });
        let at: Vec<(f32, f32)> = layer.bands.iter().map(|(r, _)| (r.y, r.h)).collect();
        assert_eq!(at, [(0.0, 1536.0), (1792.0, 208.0)]);
        for (r, b) in &layer.bands {
            assert_eq!(b.pixels.len(), w as usize * r.h as usize);
            assert!(b.pixels.iter().all(|&p| p == 0xff00_0001));
        }
        assert_eq!(layer.bands[0].1.pixels.capacity(), layer.bands[0].1.pixels.len());
    }

    #[test]
    fn sparse_fixed_layers_match_full_rasters_across_strip_edges() {
        let fonts = FontContext::new();
        let (w, h) = (400, 820);
        let list = [
            DisplayItem::PushFixed,
            DisplayItem::PushClip(Rect::new(0.0, 0.0, 186.0, 385.0)),
            DisplayItem::Rect { rect: Rect::new(10.0, 116.0, 187.0, 24.0), color: Color::WHITE, radius: 4.0 },
            DisplayItem::Rect { rect: Rect::new(0.0, 251.0, 140.0, 13.0), color: Color::BLACK, radius: 0.0 },
            DisplayItem::Rect { rect: Rect::new(0.0, 372.0, 50.0, 23.0), color: Color::WHITE, radius: 5.0 },
            DisplayItem::PopClip,
            DisplayItem::PopFixed,
        ];
        let full = PageLayer::fixed(&list, w, h, 2.0, &fonts);
        let bytes = full.approx_bytes();
        assert!(bytes > 0 && bytes < (w * h * 2) as usize);
        let limited = PageLayer::fixed_bounded(&list, w, h, 2.0, &fonts, bytes).unwrap();
        assert_eq!(limited.approx_bytes(), bytes);
        let render = |layer: &PageLayer| {
            let mut canvas = Canvas::new(w, h);
            canvas.clear(Color::rgb(21, 60, 110));
            layer.paint(&mut canvas, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, 0.0));
            canvas.data
        };
        assert!(render(&limited) == render(&full));
        assert!(PageLayer::fixed_bounded(&list, w, h, 2.0, &fonts, bytes - 1).is_none());
        assert!(PageLayer::fixed_bounded(&[], w, h, 2.0, &fonts, 0).unwrap().is_empty());
    }

    #[test]
    fn bands_rebuild_only_from_consistent_parts() {
        assert!(RasterForeground::from_parts(0, vec![1]).is_none());
        assert!(RasterForeground::from_parts(3, Vec::new()).is_none());
        assert!(RasterForeground::from_parts(3, vec![0; 7]).is_none());
        let f = RasterForeground::from_parts(3, vec![0xff00_0001; 6]).unwrap();
        assert_eq!(f.parts().0, 3);
        let ok = PageLayer::from_bands(LayerMotion::Scroll, vec![(Rect::new(0.0, 5.0, 3.0, 2.0), f)]).unwrap();
        assert_eq!(ok.band_list().len(), 1);
        let f = RasterForeground::from_parts(3, vec![0; 6]).unwrap();
        assert!(PageLayer::from_bands(LayerMotion::Scroll, vec![(Rect::new(0.0, 5.0, 3.0, 3.0), f)]).is_none());
        let f = RasterForeground::from_parts(3, vec![0; 6]).unwrap();
        assert!(PageLayer::from_bands(LayerMotion::Fixed, vec![(Rect::new(f32::NAN, 0.0, 3.0, 2.0), f)]).is_none());
    }
}

#[cfg(test)]
mod item_profile_tests {
    use super::*;

    /// A group of `n` nested rectangles under a blur.
    fn filtered(n: usize) -> DisplayItem {
        let rect = DisplayItem::Rect { rect: Rect::new(0.0, 0.0, 4.0, 4.0), color: Color::BLACK, radius: 0.0 };
        DisplayItem::Filtered { bounds: Rect::new(0.0, 0.0, 4.0, 4.0), filters: vec![rabbithole_style::FilterOp::Blur(1.0)], items: vec![rect; n], svg: None }
    }

    #[test]
    fn kind_name_is_the_variant_only() {
        assert_eq!(item_kind_name(&filtered(3)), "Filtered");
        let rect = DisplayItem::Rect { rect: Rect::new(0.0, 0.0, 1.0, 1.0), color: Color::BLACK, radius: 0.0 };
        assert_eq!(item_kind_name(&rect), "Rect");
        assert_eq!(item_kind_name(&DisplayItem::PopClip), "PopClip");
    }

    #[test]
    fn profile_of_a_large_list_does_not_format_every_item() {
        // 2000 groups of 500 rectangles: formatting each in full is ~10^6
        // Debug dumps; the profile must only name the variants.
        let items: Vec<DisplayItem> = (0..2000).map(|_| filtered(500)).collect();
        let t = std::time::Instant::now();
        start_item_profile();
        for item in &items {
            record_item(item, std::time::Duration::from_micros(10));
        }
        let profile = take_item_profile().unwrap();
        assert_eq!(profile.by_kind["Filtered"].0, 2000);
        assert!(profile.slowest.is_empty());
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "profiling formatted whole items: {:?}", t.elapsed());
    }

    #[test]
    fn slow_items_keep_a_bounded_prefix_of_their_text() {
        // A slow item's text stops at the limit instead of listing every
        // value of a large group first.
        let big = filtered(200_000);
        start_item_profile();
        record_item(&big, std::time::Duration::from_millis(30));
        let profile = take_item_profile().unwrap();
        let (_, name, text) = &profile.slowest[0];
        assert_eq!(name, "Filtered");
        assert_eq!(text.chars().count(), 200);
        assert!(text.starts_with("Filtered {"));
    }

    /// Pixels outside [`PageLayer::fixed_backdrop_reads`] may be anything:
    /// the layer is the same. And it is not when one it reads changes.
    #[test]
    fn a_fixed_backdrop_layer_depends_only_on_the_pixels_it_says_it_reads() {
        use rabbithole_style::FilterOp;
        let fonts = FontContext::new();
        let (w, h) = (300u32, 260u32);
        let r = |x, y, w, h| Rect::new(x, y, w, h);
        let filter = |rect, radius: f32, filters: Vec<FilterOp>| DisplayItem::BackdropFilter { rect, radii: [(radius, radius); 4], filters, svg: None };
        let tint = |rect, a| DisplayItem::Rect { rect, color: Color::rgba(15, 44, 80, a), radius: 5.0 };
        let box1 = r(10.3, 12.7, 41.2, 30.9);
        let runs: Vec<(&str, Vec<DisplayItem>, bool)> = vec![
            ("blur", vec![filter(box1, 6.0, vec![FilterOp::Blur(4.0)]), tint(box1, 120)], true),
            ("wide blur", vec![filter(box1, 0.0, vec![FilterOp::Blur(22.0)]), tint(box1, 90)], true),
            ("two that overlap", vec![filter(box1, 0.0, vec![FilterOp::Blur(3.0)]), filter(r(30.0, 30.0, 40.0, 40.0), 9.0, vec![FilterOp::Blur(6.0), FilterOp::Invert(1.0)])], true),
            ("moved", vec![DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, 17.4, 5.6]), filter(box1, 6.0, vec![FilterOp::Blur(5.0)]), tint(box1, 50), DisplayItem::PopTransform], true),
            ("scaled", vec![DisplayItem::PushTransform([1.5, 0.0, 0.0, 1.5, 3.0, 2.0]), filter(box1, 6.0, vec![FilterOp::Blur(5.0)]), DisplayItem::PopTransform], false),
            ("under other items", vec![tint(r(0.0, 20.0, 110.0, 12.0), 140), filter(box1, 6.0, vec![FilterOp::Blur(4.0)]), tint(r(5.0, 30.0, 90.0, 9.0), 100)], true),
            ("in a translucent layer", vec![DisplayItem::PushLayer(r(4.0, 6.0, 60.0, 50.0)), filter(box1, 6.0, vec![FilterOp::Blur(4.0)]), tint(box1, 120), DisplayItem::PopLayer(0.6)], true),
            ("cut by the viewport", vec![filter(r(-20.0, -8.0, 60.0, 40.0), 0.0, vec![FilterOp::Blur(4.0)])], true),
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut random = || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed >> 20) as u32 | 0xff00_0000 };
        for (name, items, bounded) in &runs {
            for scale in [1.0f32, 1.25, 2.625] {
                let index = Canvas::from_pixels(w, h, (0..w * h).collect());
                let read = PageLayer::fixed_backdrop_reads(items, scale, &index);
                assert_eq!(read.len() < (w * h) as usize, *bounded, "{name} at {scale}: reads {} pixels", read.len());
                let one = Canvas::from_pixels(w, h, (0..w * h).map(|_| random()).collect());
                let mut two = Canvas::from_pixels(w, h, (0..w * h).map(|_| random()).collect());
                for &i in &read { two.data[i as usize] = one.data[i as usize]; }
                assert_eq!(PageLayer::fixed_backdrop_reads(items, scale, &one), PageLayer::fixed_backdrop_reads(items, scale, &two));
                let show = |below: &Canvas| {
                    let layer = PageLayer::fixed_backdrop(items, w, h, scale, &fonts, below, None);
                    let mut c = Canvas::new(w, h);
                    layer.paint(&mut c, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, 0.0));
                    c.data
                };
                assert!(show(&one) == show(&two), "{name} at {scale}: a pixel that was not read changed the layer");
                // Over other pixels: what an earlier layer gives, a new one gives, and it is what
                // painting the whole run over them shows.
                let mut three = Canvas::from_pixels(w, h, (0..w * h).map(|_| random()).collect());
                let old = PageLayer::fixed_backdrop(items, w, h, scale, &fonts, &one, None);
                let shown = |layer: PageLayer| {
                    let mut c = Canvas::from_pixels(w, h, three.data.clone());
                    layer.paint(&mut c, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, 0.0));
                    c.data
                };
                let again = shown(PageLayer::fixed_backdrop(items, w, h, scale, &fonts, &three, Some(&old)));
                let new = shown(PageLayer::fixed_backdrop(items, w, h, scale, &fonts, &three, None));
                // And only what the effects draw, on a surface of its size.
                let regions = PageLayer::fixed_backdrop_regions(items, w, h, scale);
                let effects = PageLayer::fixed_backdrop_effects(items, &regions, scale, &fonts, &three);
                assert_eq!(effects.is_some(), *bounded, "{name} at {scale}: effects alone");
                if let Some((area, px)) = effects {
                    for r in &regions {
                        for y in r.y.floor() as u32..(r.bottom().ceil() as u32).min(h) {
                            for x in r.x.floor() as u32..(r.right().ceil() as u32).min(w) {
                                let got = px[((y - area.y as u32) * area.w as u32 + x - area.x as u32) as usize];
                                assert_eq!(got & 0xff_ffff, new[(y * w + x) as usize] & 0xff_ffff, "{name} at {scale}: the effects alone at {x},{y}");
                            }
                        }
                    }
                }
                three.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
                paint_items(items, &mut three, &fonts, 0.0, 0.0, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, 0.0));
                three.pop_transform();
                let differ = |a: &[u32], b: &[u32]| a.iter().zip(b).filter(|(a, b)| (**a ^ **b) & 0xff_ffff != 0).count();
                assert_eq!(differ(&again, &new), 0, "{name} at {scale}: painted over an earlier layer");
                // The same where the effects draw; elsewhere translucent boxes merged in the layer
                // are rounded once more than on the page.
                for (i, (a, b)) in new.iter().zip(&three.data).enumerate() {
                    let (x, y) = ((i as u32 % w) as f32, (i as u32 / w) as f32);
                    let inside = regions.iter().any(|r| x >= r.x.floor() && x < r.right().ceil() && y >= r.y.floor() && y < r.bottom().ceil());
                    let level = [0, 8, 16].map(|s| (a >> s & 0xff).abs_diff(b >> s & 0xff)).into_iter().max().unwrap();
                    assert!(level <= if inside { 0 } else { 2 }, "{name} at {scale}: {level} levels from painting the whole run at {x},{y} (in an effect: {inside})");
                }
                for p in &mut two.data { *p = random(); }
                assert!(show(&one) != show(&two), "{name} at {scale}: the layer shows nothing of what is below");
            }
        }
    }

    #[test]
    fn sticky_backdrop_rows_match_a_full_surface_with_fractional_scroll_and_scale() {
        use rabbithole_style::computed::{Edges, Length};
        let fonts = FontContext::new();
        let rect = Rect::new(8.0, 100.0, 78.0, 42.0);
        let patch = crate::display_list::StickyPatch {
            item: 0, scope: 0, margin_rect: rect, border_rect: rect, cb: Rect::new(0.0, 0.0, 160.0, 900.0),
            inset: Edges { top: Length::Px(0.0), right: Length::Auto, bottom: Length::Auto, left: Length::Auto },
            bounds: rect, port: None,
        };
        let (w, h) = (296u32, 1100u32);
        let full = Rect::new(0., 0., w as f32, h as f32);
        let mut background = Canvas::new(w, h);
        for (i, dst) in background.data.iter_mut().enumerate() {
            *dst = Color::rgb((i * 3) as u8, (i / 9) as u8, (i / 7) as u8).to_u32();
        }
        let viewport = (120., 300.);
        for scale in [1., 1.25, 2., 2.625] {
            for y in [0., 123.27, 207.75] {
                let origin = (0., (y - 91.25_f32).max(0.));
                let at = (0., y);
                let motion = LayerMotion::Sticky { patch, viewport, at };
                let (dx, dy) = patch.offset(Rect::new(0., y, viewport.0, viewport.1));
                let items = [
                    DisplayItem::PushTransform([1., 0., 0., 1., dx, dy]),
                    DisplayItem::BackdropFilter { rect, radii: [(6., 6.); 4], filters: vec![rabbithole_style::FilterOp::Blur(4.0)], svg: None },
                    DisplayItem::Rect { rect, color: Color::rgba(15, 44, 80, 207), radius: 5. },
                    DisplayItem::Rect { rect: Rect::new(10., 110., 50., 8.), color: Color::BLACK, radius: 0. },
                    DisplayItem::Rect { rect: Rect::new(2., 149., 32., 4.), color: Color::WHITE, radius: 0. },
                    DisplayItem::PopTransform,
                ];
                let fixed = (0., y - origin.1);
                let mut rows = 0;
                let layer = PageLayer::scrolling_backdrop_rows(&items, w, h, scale, &fonts, origin, fixed, motion, |top, bottom| {
                    rows = bottom - top;
                    let range = (top * w) as usize..(bottom * w) as usize;
                    Canvas::from_pixels(w, rows, background.data[range].to_vec())
                });
                assert!(rows > 0 && rows < h / 3, "rastered {rows} rows");
                let mut got = Canvas::from_pixels(w, h, background.data.clone());
                layer.paint(&mut got, full, (0., 0.));
                let mut reference = Canvas::from_pixels(w, h, background.data.clone());
                let shift = sticky_shift(motion, origin, scale);
                reference.push_transform([scale, 0., 0., scale, shift.0, shift.1]);
                paint_items(&items, &mut reference, &fonts, origin.0, origin.1, full, fixed);
                reference.pop_transform();
                assert_ne!(reference.data, background.data);
                let diff = got.data.iter().zip(&reference.data).filter(|(a, b)| a != b).count();
                assert_eq!(diff, 0, "scale={scale} y={y}");
            }
        }
    }

    #[test]
    fn a_stuck_sticky_layer_moved_with_the_page_matches_a_fresh_raster() {
        use rabbithole_style::computed::{Edges, Length};
        let fonts = FontContext::new();
        let patch = crate::display_list::StickyPatch {
            item: 0, scope: 0,
            margin_rect: Rect::new(10.0, 100.0, 80.0, 40.0), border_rect: Rect::new(10.0, 100.0, 80.0, 40.0), cb: Rect::new(0.0, 0.0, 200.0, 1000.0),
            inset: Edges { top: Length::Px(0.0), right: Length::Auto, bottom: Length::Auto, left: Length::Auto },
            bounds: Rect::new(10.0, 100.0, 80.0, 40.0), port: None,
        };
        let viewport = (200.0, 300.0);
        let (w, h, scale) = (400u32, 1200u32, 2.0f32);
        let run = |at: (f32, f32)| {
            let (dx, dy) = patch.offset(Rect::new(at.0, at.1, viewport.0, viewport.1));
            vec![
                DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, dx, dy]),
                DisplayItem::Rect { rect: Rect::new(10.0, 100.0, 80.0, 40.0), color: Color::rgba(20, 90, 200, 200), radius: 6.0 },
                DisplayItem::Rect { rect: Rect::new(30.3, 110.6, 20.0, 7.5), color: Color::rgb(250, 10, 10), radius: 0.0 },
                DisplayItem::PopTransform,
            ]
        };
        let layer = |at: (f32, f32), origin: (f32, f32)| {
            let motion = LayerMotion::Sticky { patch, viewport, at };
            (PageLayer::scrolling(&run(at), w, h, scale, &fonts, origin, (0.0, 0.0), motion), motion)
        };
        let show = |l: &PageLayer| {
            let mut c = Canvas::new(w, h);
            l.paint(&mut c, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, 0.0));
            c.data
        };
        let (old, _) = layer((0.0, 150.0), (0.0, 100.0));
        for (at, origin) in [((0.0, 170.0), (0.0, 120.0)), ((0.0, 171.5), (0.0, 121.5)), ((0.0, 260.0), (0.0, 200.0))] {
            let (fresh, motion) = layer(at, origin);
            let moved = old.sticky_moved(&run((0.0, 150.0)), (0.0, 100.0), h, origin, h, motion, scale).expect("moved");
            assert_eq!(show(&moved), show(&fresh), "{at:?}");
            assert_eq!(moved.motion, motion);
        }
        // A stuck box keeps its exact viewport phase whatever the canvas
        // origin: a quarter-pixel origin still moves it.
        let (fresh, motion) = layer((0.0, 170.0), (0.0, 120.125));
        let moved = old.sticky_moved(&run((0.0, 150.0)), (0.0, 100.0), h, (0.0, 120.125), h, motion, scale).expect("stuck");
        assert_eq!(show(&moved), show(&fresh));
        // Not stuck, it scrolls with the canvas: a quarter device pixel of
        // phase cannot be moved, paint again.
        let (unstuck, _) = layer((0.0, 40.0), (0.0, 0.0));
        let (_, motion) = layer((0.0, 41.0), (0.0, 0.125));
        assert!(unstuck.sticky_moved(&run((0.0, 40.0)), (0.0, 0.0), h, (0.0, 0.125), h, motion, scale).is_none());
        // Ink cut by the old canvas cannot be moved into view.
        assert!(old.sticky_moved(&run((0.0, 150.0)), (0.0, 100.0), 150, (0.0, 120.0), h, layer((0.0, 170.0), (0.0, 120.0)).1, scale).is_none());
    }

    #[test]
    fn rows_outside_kept_ranges_are_composited_and_the_rest_stays_a_layer() {
        let w = 4usize;
        let pixels: Vec<u32> = (0..10u32).flat_map(|row| [0xff00_0000 | row; 4]).collect();
        let band = RasterForeground::from_parts(w, pixels).unwrap();
        let layer = PageLayer::from_bands(LayerMotion::Scroll, vec![(Rect::new(0.0, 5.0, 4.0, 10.0), band)]).unwrap();
        let mut canvas = Canvas::new(4, 20);
        let kept = layer.merge_rows_outside(&mut canvas, &[(0, 3), (7, 9), (13, 30)]).unwrap();
        assert_eq!(kept.ink_rows(), vec![(7, 9), (13, 15)]);
        for y in 0..20u32 {
            let expected = match y { 5 | 6 | 9..=12 => y - 5, _ => 0xffffff };
            assert_eq!(canvas.data[(y * 4) as usize], expected, "row {y}");
        }
        // The kept rows hold the layer's own pixels at the same place.
        let mut a = Canvas::new(4, 20);
        let mut b = Canvas::new(4, 20);
        layer.paint(&mut a, Rect::new(0.0, 0.0, 4.0, 20.0), (0.0, 0.0));
        b.data.copy_from_slice(&canvas.data);
        kept.paint(&mut b, Rect::new(0.0, 0.0, 4.0, 20.0), (0.0, 0.0));
        assert_eq!(a.data, b.data);
        // Narrowed to the columns with ink, at the same place.
        let mut narrow = vec![0u32; 8 * 3];
        narrow[2] = 0xff00_0001;
        narrow[8 + 5] = 0x8000_0002;
        let wide = PageLayer::from_bands(LayerMotion::Scroll, vec![(Rect::new(0.0, 4.0, 8.0, 3.0), RasterForeground::from_parts(8, narrow).unwrap())]).unwrap();
        let crop = wide.cropped();
        assert_eq!(crop.band_list()[0].0, Rect::new(2.0, 4.0, 4.0, 3.0));
        assert_eq!(crop.approx_bytes(), 4 * 3 * 4);
        let (mut a, mut b) = (Canvas::new(8, 10), Canvas::new(8, 10));
        wide.paint(&mut a, Rect::new(0.0, 0.0, 8.0, 10.0), (0.0, 1.0));
        crop.paint(&mut b, Rect::new(0.0, 0.0, 8.0, 10.0), (0.0, 1.0));
        assert_eq!(a.data, b.data);
        assert!(PageLayer::from_bands(LayerMotion::Scroll, vec![(Rect::new(0.0, 0.0, 8.0, 1.0), RasterForeground::from_parts(8, vec![0; 8]).unwrap())]).unwrap().cropped().is_empty());
        // Compact fills are not split, and their bands keep full width.
        let solid = PageLayer::from_bands(LayerMotion::Fixed, Vec::new()).unwrap()
            .with_solids(vec![SolidBand::new(0, 1, 4, 0xff00_0000).unwrap()]).unwrap();
        assert!(solid.merge_rows_outside(&mut canvas, &[]).is_none());
        assert_eq!(solid.cropped().solid_bands(), solid.solid_bands());
    }
}

#[cfg(test)]
mod opaque_fixed_layer_tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32, color: Color) -> DisplayItem {
        DisplayItem::Rect { rect: Rect::new(x, y, w, h), color, radius: 0.0 }
    }

    /// The layer the two-raster path (over black and over white) makes.
    fn two_rasters(items: &[DisplayItem], w: u32, h: u32, scale: f32) -> PageLayer {
        PageLayer::from_paint(w, h, LayerMotion::Fixed, |canvas| {
            canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            paint_items(items, canvas, &FontContext::new(), 0.0, 0.0, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, 0.0));
            canvas.pop_transform();
        })
    }

    fn same(a: &PageLayer, b: &PageLayer) {
        let (x, y) = (a.band_list(), b.band_list());
        assert_eq!(x.len(), y.len());
        for ((ra, pa), (rb, pb)) in x.iter().zip(y) {
            assert_eq!((ra.x, ra.y, ra.w, ra.h), (rb.x, rb.y, rb.w, rb.h));
            assert_eq!(pa.parts(), pb.parts(), "pixels differ");
        }
    }

    #[test]
    fn an_opaque_cover_gives_the_same_layer_in_one_raster() {
        let fonts = FontContext::new();
        let scale = 2.625;
        let (w, h) = (1081u32, 600u32);
        let (cw, ch) = (w as f32 / scale + 1.0, h as f32 / scale + 1.0);
        let items = vec![
            DisplayItem::PushFixed,
            rect(0.0, 0.0, cw, ch, Color::rgb(240, 240, 235)),
            rect(10.3, 20.7, 200.0, 40.0, Color::rgba(200, 30, 30, 128)),
            rect(50.0, 30.0, 90.0, 300.0, Color::rgb(30, 90, 200)),
            DisplayItem::PushClip(Rect::new(20.0, 100.0, 120.5, 60.0)),
            rect(0.0, 90.0, 400.0, 100.0, Color::rgba(0, 0, 0, 60)),
            DisplayItem::PopClip,
            DisplayItem::PopFixed,
        ];
        assert!(opaque_cover(&items, w, h, scale));
        let one = PageLayer::fixed(&items, w, h, scale, &fonts);
        same(&one, &two_rasters(&items, w, h, scale));
        // A cover that stops short of the last device row is not taken for one.
        let mut short = items.clone();
        short[1] = rect(0.0, 0.0, cw, h as f32 / scale - 2.0, Color::rgb(240, 240, 235));
        assert!(!opaque_cover(&short, w, h, scale));
        same(&PageLayer::fixed(&short, w, h, scale, &fonts), &two_rasters(&short, w, h, scale));
        // Rounded corners (even 0.5 px) leave the corner pixels uncovered.
        let mut round = items.clone();
        round[1] = DisplayItem::Rect { rect: Rect::new(0.0, 0.0, cw, ch), color: Color::rgb(240, 240, 235), radius: 0.5 };
        assert!(!opaque_cover(&round, w, h, scale));
        // A translucent first item, or something before it, is not a cover.
        let mut soft = items.clone();
        soft[1] = rect(0.0, 0.0, cw, ch, Color::rgba(240, 240, 235, 200));
        assert!(!opaque_cover(&soft, w, h, scale));
        same(&PageLayer::fixed(&soft, w, h, scale, &fonts), &two_rasters(&soft, w, h, scale));
    }
}

#[cfg(test)]
mod fixed_patch_tests {
    use super::*;
    use crate::display_list::DisplayItem as D;
    use rabbithole_gfx::{FontContext, Image, Radii};
    use std::sync::Arc;

    /// A 300x150 canvas picture of one colour with a dot at `dot`.
    fn picture(colour: [u8; 4], dot: usize) -> D {
        let mut rgba: Vec<u8> = colour.iter().copied().cycle().take(300 * 150 * 4).collect();
        for y in 40..70 {
            rgba[(y * 300 + dot) * 4..(y * 300 + dot + 30) * 4].fill(255);
        }
        let image = Arc::new(Image::new(300, 150, rgba));
        D::Image { rect: Rect::new(50.25, 200.5, 300.0, 150.0), src: Rect::new(0.0, 0.0, 300.0, 150.0), image, opacity: 1.0, zoom: 1.0, pixelated: false }
    }

    /// A fixed box from row 60 with a gradient-like background, a rounded
    /// panel and a scroller around the picture.
    fn scene(inside: Vec<D>, background: Color) -> Vec<D> {
        let round = |rect, color: Color| D::RectRadii { rect, radii: [(24.0, 24.0); 4], paint: Paint::Solid(color) };
        let mut items = vec![D::PushFixed, D::Rect { rect: Rect::new(0.0, 60.0, 400.0, 540.0), color: background, radius: 0.0 },
            D::PushClip(Rect::new(0.0, 60.0, 400.0, 540.0)), D::PushTransform([1.0, 0.0, 0.0, 1.0, 0.0, -12.5]),
            round(Rect::new(20.0, 90.0, 360.0, 420.0), Color::rgba(255, 255, 255, 40))];
        items.extend(inside);
        items.extend([D::PopTransform, D::PopClip, D::PopFixed]);
        items
    }

    fn pixels(layer: &PageLayer) -> Vec<(Rect, usize, Vec<u32>)> {
        layer.band_list().iter().map(|(r, f)| (*r, f.parts().0, f.parts().1.to_vec())).collect()
    }

    fn patch(old: &[D], new: &[D], scale: f32) -> Option<(PageLayer, u64)> {
        let fonts = FontContext::new();
        let (w, h) = ((400.0 * scale) as u32, (640.0 * scale) as u32);
        PageLayer::fixed(old, w, h, scale, &fonts).fixed_patched(old, new, w, h, scale, &fonts)
    }

    const BACK: Color = Color::rgb(20, 40, 70);

    #[test]
    fn a_new_picture_gives_the_bands_of_a_whole_paint() {
        for background in [BACK, Color::rgba(20, 40, 70, 200)] {
            for scale in [1.0, 1.25, 2.0, 2.625] {
                let fonts = FontContext::new();
                let (w, h) = ((400.0 * scale) as u32, (640.0 * scale) as u32);
                let old = scene(vec![picture([200, 30, 30, 180], 10)], background);
                for new in [picture([30, 200, 30, 255], 90), picture([200, 30, 30, 180], 13)] {
                    let new = scene(vec![new], background);
                    let (patched, area) = patch(&old, &new, scale).expect("patched");
                    assert_eq!(pixels(&patched), pixels(&PageLayer::fixed(&new, w, h, scale, &fonts)), "scale {scale}");
                    let picture = (300.0 * scale) as u64 * (150.0 * scale) as u64;
                    assert!(area > 0 && area <= picture * 2, "scale {scale}: {area} of {picture}");
                }
            }
        }
    }

    #[test]
    fn a_group_over_the_change_is_painted_whole() {
        let group = |dot| scene(vec![D::PushLayer(Rect::new(40.0, 190.0, 320.0, 170.0)), picture([9, 9, 9, 255], dot), D::PopLayer(0.7)], BACK);
        assert!(patch(&group(10), &group(90), 1.0).is_none());
        let filtered = |dot| scene(vec![D::Filtered { bounds: Rect::new(50.0, 200.0, 300.0, 150.0), filters: vec![rabbithole_style::FilterOp::Blur(2.0)], items: vec![picture([9, 9, 9, 255], dot)], svg: None }], BACK);
        assert!(patch(&filtered(10), &filtered(90), 1.0).is_none());
        // A group elsewhere does not matter.
        let beside = |dot| scene(vec![picture([9, 9, 9, 255], dot), D::PushLayer(Rect::new(20.0, 500.0, 40.0, 20.0)), D::PopLayer(0.5)], BACK);
        assert!(patch(&beside(10), &beside(90), 1.0).is_some());
    }

    #[test]
    fn a_blended_and_masked_group_counts_only_where_it_lies() {
        let fonts = FontContext::new();
        let grouped = |area: Rect, inside: Vec<D>| {
            let half = D::Rect { rect: Rect::new(area.x, area.y, area.w / 2.0, area.h), color: Color::rgba(0, 0, 0, 160), radius: 0.0 };
            let mut group = vec![D::PushLayer(area), D::LayerBlend(1), D::LayerMask(vec![half]),
                D::Rect { rect: area, color: Color::rgb(200, 120, 40), radius: 0.0 }];
            group.extend(inside);
            group.push(D::PopLayer(0.8));
            group
        };
        for scale in [1.0, 2.625] {
            let (w, h) = ((400.0 * scale) as u32, (640.0 * scale) as u32);
            let beside = |dot| {
                let mut inside = grouped(Rect::new(30.0, 470.0, 300.0, 60.0), Vec::new());
                inside.insert(0, picture([9, 90, 9, 255], dot));
                scene(inside, BACK)
            };
            let (patched, _) = patch(&beside(10), &beside(90), scale).expect("a group away from the change");
            assert_eq!(pixels(&patched), pixels(&PageLayer::fixed(&beside(90), w, h, scale, &fonts)), "scale {scale}");
            let over = |dot| scene(grouped(Rect::new(40.0, 180.0, 320.0, 190.0), vec![picture([9, 90, 9, 255], dot)]), BACK);
            assert!(patch(&over(10), &over(90), scale).is_none());
        }
    }

    #[test]
    fn effects_elsewhere_in_a_scroller_beside_the_picture_leave_the_patch() {
        let fonts = FontContext::new();
        let tile = |y| Rect::new(40.0, y, 200.0, 40.0);
        let effects = |dot| {
            let ink = |y| D::Rect { rect: tile(y), color: Color::rgba(230, 140, 40, 200), radius: 6.0 };
            scene(vec![
                picture([9, 90, 9, 200], dot),
                D::BackdropFilter { rect: tile(400.0), radii: [(8.0, 8.0); 4], filters: vec![rabbithole_style::FilterOp::Blur(4.0)], svg: None },
                ink(400.0),
                D::Blended { bounds: tile(450.0), mode: 1, opacity: 0.9, items: vec![ink(450.0)] },
                D::PushLayer(tile(500.0)), D::LayerBlend(2), D::LayerMask(vec![ink(500.0)]), ink(500.0), D::PopLayer(0.8),
            ], BACK)
        };
        for scale in [1.0, 2.625] {
            let (w, h) = ((400.0 * scale) as u32, (640.0 * scale) as u32);
            let (patched, area) = patch(&effects(10), &effects(90), scale).expect("patched");
            assert!(area < u64::from(w) * u64::from(h) / 2);
            assert_eq!(pixels(&patched), pixels(&PageLayer::fixed(&effects(90), w, h, scale, &fonts)), "scale {scale}");
        }
    }

    #[test]
    fn a_large_change_or_one_that_moves_the_bands_is_painted_whole() {
        let old = scene(vec![picture([9, 9, 9, 255], 10)], BACK);
        assert!(patch(&old, &scene(vec![picture([9, 9, 9, 255], 10)], Color::BLACK), 1.0).is_none());
        // Ink in rows that had none, and rows that lose all of theirs.
        let lone = |y| vec![D::PushFixed, D::Rect { rect: Rect::new(10.0, y, 50.0, 20.0), color: BACK, radius: 0.0 }, D::PopFixed];
        assert!(patch(&lone(100.0), &lone(300.0), 1.0).is_none());
    }

    #[test]
    fn a_layer_painted_in_strips_is_patched_like_a_whole_one() {
        let fonts = FontContext::new();
        let (w, h) = (1000u32, 1600u32);
        let old = scene(vec![picture([200, 30, 30, 255], 10)], BACK);
        let new = scene(vec![picture([200, 30, 30, 255], 90)], BACK);
        let bounded = PageLayer::fixed_bounded(&old, w, h, 2.5, &fonts, 64 << 20).expect("bounded");
        let (patched, _) = bounded.fixed_patched(&old, &new, w, h, 2.5, &fonts).expect("patched");
        let want = PageLayer::fixed_bounded(&new, w, h, 2.5, &fonts, 64 << 20).expect("bounded");
        let show = |l: &PageLayer| {
            let mut canvas = Canvas::new(w, h);
            l.paint(&mut canvas, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, 0.0));
            canvas.data
        };
        assert_eq!(show(&patched), show(&want));
    }
}
