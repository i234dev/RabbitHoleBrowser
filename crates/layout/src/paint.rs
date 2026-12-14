//! Display list rasterization onto a `Canvas`.
//!
//! Pure translations (sticky offsets, `transform: translate()`) are applied
//! by the painter itself; other matrices, gradients, per-corner radii,
//! shadows and layers use the extended canvas API. When that API is not
//! available (`gfx_ext_available() == false`, during bring-up) the painter
//! degrades gracefully to the basic primitives.

use crate::display_list::{DisplayItem, DisplayList};
use rabbithole_gfx::{Canvas, Color, FontContext, FontId, Matrix, Paint, Point, Radii, Rect};
use rabbithole_style::{BorderStyle, Shadow, TextDecorationStyle};
use std::sync::OnceLock;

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

pub fn video_plane(list: &DisplayList, target: &std::sync::Arc<rabbithole_gfx::Image>, viewport: Rect, scale: f32, fonts: &FontContext) -> Option<VideoPlane> {
    video_plane_on_background(list, target, viewport, scale, fonts, Color::WHITE)
}

pub fn video_plane_on_background(list: &DisplayList, target: &std::sync::Arc<rabbithole_gfx::Image>,
    viewport: Rect, scale: f32, fonts: &FontContext, background: Color) -> Option<VideoPlane> {
    video_plane_in_raster(list, target, viewport, scale, fonts, background, viewport.y)
}

/// Place the video on the device grid used to blit the backing canvas. Fixed
/// content still uses the logical viewport, including its fractional scroll.
pub fn video_plane_in_raster(list: &DisplayList, target: &std::sync::Arc<rabbithole_gfx::Image>,
    viewport: Rect, scale: f32, fonts: &FontContext, background: Color, canvas_y: f32) -> Option<VideoPlane> {
    video_plane_checked(list, target, viewport, scale, fonts, background, canvas_y).ok()
}

/// Like [`video_plane_in_raster`], naming the reason when the video cannot be a layer.
pub fn video_plane_checked(list: &DisplayList, target: &std::sync::Arc<rabbithole_gfx::Image>,
    viewport: Rect, scale: f32, fonts: &FontContext, background: Color, canvas_y: f32) -> Result<VideoPlane, &'static str> {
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
            D::Image { rect, src, image, opacity, pixelated } if std::sync::Arc::ptr_eq(image, target) => {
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
                    if !matches!(item, D::Text { .. }) {
                        if let Some(bounds) = crate::damage::item_bounds(item) {
                            if map_rect(a, bounds).intersect(&clip).intersect(&v.clip).is_empty() { continue; }
                        }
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
    if !foreground_items.is_empty() {
        plane.foreground = RasterForeground::raster(&items, target_index, &foreground_items, plane.clip, viewport, scale, fonts).ok_or("foreground-unrenderable")?;
    }
    if let Some((_, _, filters)) = split {
        // The filter is applied to the composited rectangle: a pixel the
        // video covers only partly mixes in the group's own content below
        // it and the page, which a filter on the group handles differently.
        if masked { fallback!("video-filter-clip", target_index) }
        let inner = if inner_items.is_empty() { None } else {
            RasterForeground::raster(&items, target_index, &inner_items, plane.clip, viewport, scale, fonts).ok_or("foreground-unrenderable")?
        };
        plane.group = Some(std::sync::Arc::new(VideoGroupFilter { filters: filters.to_vec(), inner }));
    }
    let device_dest = Rect::new((plane.dest.x - viewport.x) * scale, (plane.dest.y - raster_y) * scale,
        plane.dest.w * scale, plane.dest.h * scale);
    if [device_dest.x, device_dest.y, device_dest.right(), device_dest.bottom()].iter().any(|v| v.fract() != 0.0) {
        if split.is_some() { fallback!("video-filter-edges", target_index) }
        plane.capture_edges(&items, target_index, viewport, scale, fonts, background, device_dest);
    }
    if masked { plane.capture_clip_mask(&items, target_index, viewport, scale, fonts, background); }
    // A box over a pixel the clip leaves partly uncovered would filter the
    // restored mix instead of the page.
    for b in &backdrops {
        let device = Rect::new(b.rect.x * scale, b.rect.y * scale, b.rect.w * scale, b.rect.h * scale);
        if plane.clipped.iter().any(|&(x, y, _, _)| !Rect::new(x as f32, y as f32, 1.0, 1.0).intersect(&device).is_empty()) {
            fallback!("backdrop-rounded", target_index);
        }
    }
    plane.backdrops = backdrops.into();
    Ok(plane)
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
        fonts: &FontContext, background: Color) {
        use DisplayItem as D;
        let clip = self.device_clip;
        let (w, h) = (clip.w as u32, clip.h as u32);
        if w == 0 || h == 0 { return; }
        let fixed = (viewport.x - self.clip.x, viewport.y - self.clip.y);
        let view = Rect::new(-1e7, -1e7, 2e7, 2e7);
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
        fonts: &FontContext, background: Color, dest: Rect) {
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
        let view = Rect::new(-1e7, -1e7, 2e7, 2e7);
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
        for b in self.backdrops.iter() {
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
#[derive(Debug)]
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

    fn raster(list: &[&DisplayItem], target: usize, foreground: &[usize], clip: Rect, viewport: Rect, scale: f32, fonts: &FontContext) -> Option<Option<std::sync::Arc<Self>>> {
        use DisplayItem as D;
        let (w, h) = ((clip.w * scale).round() as u32, (clip.h * scale).round() as u32);
        if w == 0 || h == 0 { return None; }
        let render = |background| {
            let mut canvas = Canvas::new(w, h);
            canvas.clear(background);
            canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            let fixed = (viewport.x - clip.x, viewport.y - clip.y);
            let mut state = State::nested(-clip.x, -clip.y, fixed, gfx_ext_available());
            // Use a conservative culling region. The device canvas itself
            // clips pixels; glyph ink may overhang its layout bounds.
            let view = Rect::new(-1e7, -1e7, 2e7, 2e7);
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
    pub motion: LayerMotion,
}

impl std::fmt::Debug for PageLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageLayer").field("motion", &self.motion).field("bands", &self.bands.iter().map(|b| b.0).collect::<Vec<_>>()).finish()
    }
}

impl PageLayer {
    /// The occupied bands (bounds in canvas device px, pixels), for
    /// serialization between processes.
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
        Some(Self { bands, motion })
    }

    /// Rough pixel bytes of the layer's bands (device px × 4), for diagnostics.
    pub fn approx_bytes(&self) -> usize {
        self.bands.iter().map(|(r, _)| (r.w.max(0.0) * r.h.max(0.0)) as usize * 4).sum()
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
            return Self { bands: Vec::new(), motion };
        }
        let render = |bg| {
            let mut canvas = Canvas::new(w, h);
            canvas.clear(bg);
            paint(&mut canvas);
            canvas.data
        };
        let (layer, _, _) = RasterForeground::from_backdrops(w, render(Color::BLACK), render(Color::WHITE));
        Self { bands: Self::bands(w as usize, top, &layer.pixels), motion }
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
    pub fn fixed(items: &[DisplayItem], w: u32, h: u32, scale: f32, fonts: &FontContext) -> Self {
        Self::from_paint(w, h, LayerMotion::Fixed, |canvas| {
            canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            paint_items(items, canvas, fonts, 0.0, 0.0, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, 0.0));
            canvas.pop_transform();
        })
    }

    /// Like `fixed`, but bound the scratch rasters and count only rows
    /// with ink against the output budget. A viewport-sized element with
    /// a small button in a corner can still be a very small layer.
    /// Return `None` if it needs the single-canvas path instead.
    pub fn fixed_bounded(items: &[DisplayItem], w: u32, h: u32, scale: f32, fonts: &FontContext, mut bytes: usize) -> Option<Self> {
        if w == 0 || h == 0 {
            return Some(Self { bands: Vec::new(), motion: LayerMotion::Fixed });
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
            bytes = bytes.checked_sub(strip.approx_bytes())?;
            bands.extend(strip.bands);
            top += count;
        }
        Some(Self { bands, motion: LayerMotion::Fixed })
    }

    /// Viewport-fixed items that read the pixels below them, painted over
    /// `below` (the page as shown at the frame's scroll, `w`×`h`). Where
    /// such an effect draws, the layer is opaque: a snapshot of its result
    /// that stays in place until the next repaint.
    pub fn fixed_backdrop(items: &[DisplayItem], w: u32, h: u32, scale: f32, fonts: &FontContext, below: &Canvas) -> Self {
        let paint = |canvas: &mut Canvas| {
            canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            paint_items(items, canvas, fonts, 0.0, 0.0, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, 0.0));
            canvas.pop_transform();
        };
        let full = Rect::new(0.0, 0.0, w as f32, h as f32);
        let regions: Vec<Rect> = match backdrop_regions(items) {
            Some(regions) => regions.into_iter().map(|r| Rect::new(r.x * scale, r.y * scale, r.w * scale, r.h * scale).intersect(&full)).filter(|r| !r.is_empty()).collect(),
            None => vec![full],
        };
        let mut page = Canvas::new(w, h);
        page.data.copy_from_slice(&below.data[..(w * h) as usize]);
        paint(&mut page);
        let width = w as usize;
        let covers = |r: &Rect| r.x <= 0.0 && r.y <= 0.0 && r.right() >= full.w && r.bottom() >= full.h;
        if regions.iter().any(covers) {
            // (A full-viewport overlay: the snapshot is all there is.)
            for p in &mut page.data { *p |= 0xff00_0000; }
            return Self { bands: vec![(full, RasterForeground { width, pixels: page.data })], motion: LayerMotion::Fixed };
        }
        // Effects only change their regions, which the snapshot replaces:
        // the transparent layer is painted without them.
        let plain: Vec<DisplayItem> = items.iter()
            .filter(|i| !matches!(i, DisplayItem::BackdropFilter { .. } | DisplayItem::LayerBlend(_) | DisplayItem::Blended { .. }))
            .cloned().collect();
        let mut layer = Self::from_paint(w, h, LayerMotion::Fixed, |canvas| {
            canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            paint_items(&plain, canvas, fonts, 0.0, 0.0, full, (0.0, 0.0));
            canvas.pop_transform();
        });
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
    pub fn scrolling(items: &[DisplayItem], w: u32, h: u32, scale: f32, fonts: &FontContext, origin: (f32, f32), fixed_origin: (f32, f32), motion: LayerMotion) -> Self {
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
            canvas.push_transform([scale, 0.0, 0.0, scale, shift.0, shift.1 - top as f32]);
            paint_items(items, canvas, fonts, origin.0, origin.1, view, fixed_origin);
            canvas.pop_transform();
        })
    }

    /// A page-scrolled sticky run that reads the pixels below it (see
    /// [`PageLayer::fixed_backdrop`]), painted over `below`: the page
    /// canvas at `origin` with the layers under the run. Where such an
    /// effect draws, the layer is a snapshot that moves with the box until
    /// the next repaint.
    #[allow(clippy::too_many_arguments)]
    pub fn scrolling_backdrop(items: &[DisplayItem], w: u32, h: u32, scale: f32, fonts: &FontContext, origin: (f32, f32), fixed_origin: (f32, f32), motion: LayerMotion, below: &Canvas) -> Self {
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
        let mut page = Canvas::new(w, h);
        page.data.copy_from_slice(&below.data[..(w * h) as usize]);
        page.push_transform([scale, 0.0, 0.0, scale, shift.0, shift.1]);
        paint_items(items, &mut page, fonts, origin.0, origin.1, full, fixed_origin);
        page.pop_transform();
        let width = w as usize;
        let mut pixels = vec![0u32; width * h as usize];
        for (bounds, band) in &layer.bands {
            let y0 = bounds.y as usize;
            pixels[y0 * width..y0 * width + band.pixels.len()].copy_from_slice(&band.pixels);
        }
        for r in regions {
            let (x0, x1) = (r.x.max(0.0).floor() as usize, (r.right().ceil() as usize).min(width));
            for y in r.y.max(0.0).floor() as usize..(r.bottom().ceil() as usize).min(h as usize) {
                for x in x0..x1 {
                    pixels[y * width + x] = page.data[y * width + x] & 0xffffff | 0xff00_0000;
                }
            }
        }
        Self { bands: Self::bands(width, 0, &pixels), motion }
    }

    /// A document-anchored layer (see [`LayerMotion::Scroll`]) after its
    /// `w`x`h` canvas moved by `dy` device rows (rows `y + dy` of the old
    /// canvas are now at `y`): the old pixels, shifted, with the (sorted,
    /// disjoint) row ranges `rows` painted again by `paint(canvas, top,
    /// bottom)`, which draws those canvas rows at the top of `canvas`. Equal
    /// to painting the whole layer when `rows` covers everything that
    /// changed or came into view.
    pub fn shifted(&self, w: u32, h: u32, dy: i64, rows: &[(u32, u32)], paint: impl Fn(&mut Canvas, u32, u32)) -> Self {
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
        Self { bands, motion: self.motion }
    }

    pub fn is_empty(&self) -> bool {
        self.bands.is_empty()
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
        for (bounds, band) in &self.bands {
            band.paint(dst, bounds.translate(at.0, at.1), area);
        }
    }
}

/// Sub-pixel offset that keeps a stuck sticky box at its exact viewport
/// position (see [`PageLayer::scrolling`]).
fn sticky_shift(motion: LayerMotion, origin: (f32, f32), scale: f32) -> (f32, f32) {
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
    if !rabbithole_gfx::path::is_identity(&m) {
        // Under mirrors / offsets the pixel grid maps onto itself: snap
        // the device rect and map it back.
        if m[1] == 0.0 && m[2] == 0.0 && m[0].abs() == 1.0 && m[3].abs() == 1.0 {
            let (ax, bx) = (m[0] * r.x + m[4], m[0] * (r.x + r.w) + m[4]);
            let (ay, by) = (m[3] * r.y + m[5], m[3] * (r.y + r.h) + m[5]);
            let (x0, x1) = (ax.min(bx).round(), ax.max(bx).round());
            let (y0, y1) = (ay.min(by).round(), ay.max(by).round());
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
    let (x0, y0) = (r.x.round(), r.y.round());
    let (x1, y1) = ((r.x + r.w).round(), (r.y + r.h).round());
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
    /// Pure translation handled by the painter.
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

pub fn paint(list: &DisplayList, canvas: &mut Canvas, fonts: &FontContext, scroll_x: f32, scroll_y: f32) {
    paint_with_fixed_origin(list, canvas, fonts, scroll_x, scroll_y, (0.0, 0.0))
}

/// Like [`paint`], with `position: fixed` content (viewport coordinates)
/// painted at `fixed_origin` on the canvas — where the viewport lies in an
/// overscanned canvas.
pub fn paint_with_fixed_origin(list: &DisplayList, canvas: &mut Canvas, fonts: &FontContext, scroll_x: f32, scroll_y: f32, fixed_origin: (f32, f32)) {
    let view = Rect::new(0.0, 0.0, canvas.width as f32, canvas.height as f32);
    paint_items(&list.items, canvas, fonts, scroll_x, scroll_y, view, fixed_origin);
}

/// Paint only the device-space `region` (clipped; items outside it are
/// skipped), e.g. the damage of a scroll or a style change.
pub fn paint_region(list: &DisplayList, canvas: &mut Canvas, fonts: &FontContext, scroll_x: f32, scroll_y: f32, region: Rect) {
    paint_region_with_fixed_origin(list, canvas, fonts, scroll_x, scroll_y, region, (0.0, 0.0));
}

/// Paint a damaged region of an overscanned canvas at the same viewport
/// offset as a full paint, including fixed elements overlapping the damage.
pub fn paint_region_with_fixed_origin(list: &DisplayList, canvas: &mut Canvas, fonts: &FontContext, scroll_x: f32, scroll_y: f32, region: Rect, fixed_origin: (f32, f32)) {
    paint_items_region(&list.items, canvas, fonts, scroll_x, scroll_y, region, fixed_origin);
}

/// Clip as well as cull: glyphs and other ink can extend beyond the damage.
pub fn paint_items_region(items: &[DisplayItem], canvas: &mut Canvas, fonts: &FontContext, scroll_x: f32, scroll_y: f32, region: Rect, fixed_origin: (f32, f32)) {
    let view = region.intersect(&Rect::new(0.0, 0.0, canvas.width as f32, canvas.height as f32));
    if view.is_empty() {
        return;
    }
    canvas.push_clip(view);
    paint_items(items, canvas, fonts, scroll_x, scroll_y, view, fixed_origin);
    canvas.pop_clip();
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
fn item_kind_name(item: &DisplayItem) -> String {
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
            let dbg = format!("{item:?}");
            p.slowest.push((us, name, dbg.chars().take(200).collect()));
            p.slowest.sort_by(|a, b| b.0.cmp(&a.0));
            p.slowest.truncate(6);
        }
    });
}

/// Paint a balanced range of display items using the same origin and culling as a full paint.
pub fn paint_items(items: &[DisplayItem], canvas: &mut Canvas, fonts: &FontContext, scroll_x: f32, scroll_y: f32, view: Rect, fixed_origin: (f32, f32)) {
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
fn layer_mask_alpha(items: &[DisplayItem], canvas: &Canvas, fonts: &FontContext, st: &State) -> Option<Vec<u8>> {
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
fn composite_mask(layers: &[(Vec<DisplayItem>, u8, bool)], canvas: &Canvas, fonts: &FontContext, st: &State) -> Option<Vec<u8>> {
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
fn mask_renders(items: &[DisplayItem], canvas: &Canvas, fonts: &FontContext, st: &State) -> Option<(Vec<u32>, Vec<u32>)> {
    let (x0, y0, w, h) = canvas.layer_bounds()?;
    if w == 0 || h == 0 {
        return Some((Vec::new(), Vec::new()));
    }
    let m = rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, -(x0 as f32), -(y0 as f32)], canvas.transform());
    // Without a canvas transform the offset goes into the painter's own
    // translation, so boxes snap to pixels exactly as on the page.
    let plain = rabbithole_gfx::path::is_identity(&canvas.transform());
    let render = |bg: Color| {
        let mut c = Canvas::new(w as u32, h as u32);
        c.clear(bg);
        let (sdx, sdy) = if plain { (st.dx - x0 as f32, st.dy - y0 as f32) } else { (st.dx, st.dy) };
        if !plain {
            c.push_transform(m);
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
    let inv = crate::tree::invert_matrix(canvas.transform());
    if let Some(inv) = inv {
        canvas.push_transform(inv);
    }
    let smooth = canvas.image_smoothing;
    canvas.image_smoothing = false;
    canvas.draw_image(&img, Rect::new(x0 as f32, y0 as f32, w as f32, h as f32), 1.0);
    canvas.image_smoothing = smooth;
    if inv.is_some() {
        canvas.pop_transform();
    }
}

fn device_scale(m: &Matrix) -> f32 {
    (m[0] * m[3] - m[1] * m[2]).abs().sqrt().max(0.01)
}

/// `filter`: render the group over black and over white offscreen,
/// recover its RGBA, filter it and composite the result.
#[allow(clippy::too_many_arguments)]
fn paint_filtered(bounds: Rect, filters: &[rabbithole_style::FilterOp], svg: Option<&crate::filter::UrlFilters>, items: &[DisplayItem], canvas: &mut Canvas, fonts: &FontContext, st: &mut State, view: Rect) {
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
    let Some((x0, y0, w, h)) = device_bounds_padded(canvas, local, pad) else { return };
    let m = rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, -(x0 as f32), -(y0 as f32)], canvas.transform());
    // Without a canvas transform the offset goes into the painter's own
    // translation, so boxes snap to pixels exactly as on the page.
    let plain = rabbithole_gfx::path::is_identity(&canvas.transform());
    let render = |bg: Color| {
        let mut c = Canvas::new(w as u32, h as u32);
        c.clear(bg);
        let (sdx, sdy) = if plain { (st.dx - x0 as f32, st.dy - y0 as f32) } else { (st.dx, st.dy) };
        if !plain {
            c.push_transform(m);
        }
        let fixed_origin = if plain { (st.fixed_origin.0 - x0 as f32, st.fixed_origin.1 - y0 as f32) } else { st.fixed_origin };
        let mut s = State { dx: sdx, dy: sdy, frames: Vec::new(), clips: Vec::new(), layers: Vec::new(), fixed_saved: None, fixed_origin, ext: st.ext, mask: None, blend: 0, views: Vec::new() };
        let all = Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7);
        for it in items {
            paint_item(it, &mut c, fonts, &mut s, all);
        }
        c.data
    };
    // A lone wide blur only needs a reduced copy of the group: render it
    // at 1 / f of the size, blur it and enlarge it (about f² times cheaper).
    if let (None, [rabbithole_style::FilterOp::Blur(sigma)]) = (svg, filters) {
        let scale = device_scale(&canvas.transform());
        let f = crate::filter::blur_reduction(sigma * scale);
        if f > 1 {
            let (rw, rh) = ((w as usize).div_ceil(f), (h as usize).div_ceil(f));
            let mr = rabbithole_style::multiply_matrix([1.0 / f as f32, 0.0, 0.0, 1.0 / f as f32, 0.0, 0.0], m);
            let render_small = |bg: Color| {
                let mut c = Canvas::new(rw as u32, rh as u32);
                c.clear(bg);
                c.push_transform(mr);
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
            draw_device_pixels(canvas, crate::filter::to_rgba(&px), x0, y0, w, h);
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
    draw_device_pixels(canvas, crate::filter::to_rgba(&px), x0, y0, w, h);
}

/// The RGBA (premultiplied) painting of `items` within `bounds`, at the
/// device pixels it covers: (x0, y0, w, h, pixels).
fn offscreen_rgba(bounds: Rect, items: &[DisplayItem], canvas: &Canvas, fonts: &FontContext, st: &State) -> Option<(i32, i32, usize, usize, crate::filter::Pixels)> {
    let local = bounds.translate(st.dx, st.dy);
    let (x0, y0, w, h) = device_bounds(canvas, local)?;
    let m = rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, -(x0 as f32), -(y0 as f32)], canvas.transform());
    let plain = rabbithole_gfx::path::is_identity(&canvas.transform());
    let render = |bg: Color| {
        let mut c = Canvas::new(w as u32, h as u32);
        c.clear(bg);
        let (sdx, sdy) = if plain { (st.dx - x0 as f32, st.dy - y0 as f32) } else { (st.dx, st.dy) };
        let fixed_origin = if plain { (st.fixed_origin.0 - x0 as f32, st.fixed_origin.1 - y0 as f32) } else { st.fixed_origin };
        if !plain {
            c.push_transform(m);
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
fn paint_blended(bounds: Rect, mode: u8, opacity: f32, items: &[DisplayItem], canvas: &mut Canvas, fonts: &FontContext, st: &mut State, view: Rect) {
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
fn paint_blended_isolated(bounds: Rect, mode: u8, opacity: f32, items: &[DisplayItem], cb: &mut Canvas, cw: &mut Canvas, fonts: &FontContext, sb: &State) {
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
fn paint_isolated(bounds: Rect, items: &[DisplayItem], canvas: &mut Canvas, fonts: &FontContext, st: &mut State, view: Rect) {
    let local = bounds.translate(st.dx, st.dy);
    if !st.ext {
        for it in items {
            paint_item(it, canvas, fonts, st, view);
        }
        return;
    }
    let Some((x0, y0, w, h)) = device_bounds(canvas, local) else { return };
    let m = rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, -(x0 as f32), -(y0 as f32)], canvas.transform());
    let plain = rabbithole_gfx::path::is_identity(&canvas.transform());
    let mut cb = Canvas::new(w as u32, h as u32);
    let mut cw = Canvas::new(w as u32, h as u32);
    cb.clear(Color::BLACK);
    cw.clear(Color::WHITE);
    let (sdx, sdy) = if plain { (st.dx - x0 as f32, st.dy - y0 as f32) } else { (st.dx, st.dy) };
    if !plain {
        cb.push_transform(m);
        cw.push_transform(m);
    }
    // Fixed items are in viewport coordinates: shift their origin with
    // the offscreen origin too.
    let fixed_origin = if plain { (st.fixed_origin.0 - x0 as f32, st.fixed_origin.1 - y0 as f32) } else { st.fixed_origin };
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
fn paint_backdrop(rect: Rect, radii: Radii, filters: &[rabbithole_style::FilterOp], svg: Option<&crate::filter::UrlFilters>, canvas: &mut Canvas, fonts: &FontContext, st: &mut State, view: Rect) {
    let _ = view;
    backdrop_filter(rect, radii, filters, svg.map(|u| (u, fonts)), canvas, st.dx, st.dy, st.ext);
}

/// Filter what is on `canvas` inside `rect` (translated by `dx`, `dy`,
/// under the canvas transform) in place. `svg`: the `url()` filters with
/// the fonts their text needs; without it, `url()` entries are skipped.
#[allow(clippy::too_many_arguments)]
fn backdrop_filter(rect: Rect, radii: Radii, filters: &[rabbithole_style::FilterOp], svg: Option<(&crate::filter::UrlFilters, &FontContext)>, canvas: &mut Canvas, dx: f32, dy: f32, ext: bool) {
    let local = snap(rect.translate(dx, dy), canvas);
    if !ext {
        return;
    }
    let Some((x0, y0, w, h)) = device_bounds(canvas, local) else { return };
    // The filter input is the backdrop within the border box; blurs see
    // it extended by mirroring at the box edges (no bleeding in from
    // outside).
    // Mirroring repeats the box beyond its size: no need for more margin.
    let e = (crate::filter::spread(filters) * device_scale(&canvas.transform())).ceil().min(w.max(h) as f32) as i32;
    let (pw, ph) = (w + 2 * e as usize, h + 2 * e as usize);
    let mirror = |i: i32, n: usize| -> usize {
        let n = n as i32;
        let m = if i < 0 { -i - 1 } else if i >= n { 2 * n - i - 1 } else { i };
        m.clamp(0, n - 1) as usize
    };
    let cw = canvas.width as usize;
    let mut data = Vec::with_capacity(pw * ph);
    for py in 0..ph {
        let y = y0 as usize + mirror(py as i32 - e, h);
        for px in 0..pw {
            let x = x0 as usize + mirror(px as i32 - e, w);
            data.push(canvas.data[y * cw + x]);
        }
    }
    let mut px = crate::filter::from_opaque(&data, pw, ph);
    match svg {
        Some((u, fonts)) => {
            // Layout coordinates → buffer pixels.
            let m = rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, -((x0 - e) as f32), -((y0 - e) as f32)], canvas.transform());
            let lm = rabbithole_style::multiply_matrix(m, [1.0, 0.0, 0.0, 1.0, dx, dy]);
            px = u.apply(filters, px, &lm, device_scale(&canvas.transform()), fonts);
        }
        None => crate::filter::apply(&mut px, filters, device_scale(&canvas.transform())),
    }
    // Keep the box's part, composited over the original backdrop (drop
    // shadows / opacity may leave it partly transparent).
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let i = (y + e as usize) * pw + x + e as usize;
            let c = px.px[i];
            let o = data[i];
            let ch = |s: u32| ((o >> s) & 0xff) as f32 / 255.0;
            let inv = 1.0 - c[3];
            for (k, s) in [16u32, 8, 0].into_iter().enumerate() {
                rgba.push(((c[k] + ch(s) * inv).clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
            }
            rgba.push(255);
        }
    }
    canvas.push_clip_rounded(local, radii);
    draw_device_pixels(canvas, rgba, x0, y0, w, h);
    canvas.pop_clip();
}

pub(crate) fn paint_item(item: &DisplayItem, canvas: &mut Canvas, fonts: &FontContext, st: &mut State, device_view: Rect) {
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
        DisplayItem::PushClipPath { bounds, path, evenodd, anchor, rounded } => {
            if st.ext {
                let rule = if *evenodd { rabbithole_gfx::FillRule::EvenOdd } else { rabbithole_gfx::FillRule::NonZero };
                // Follow the box when `snap` moves it to device pixels.
                let (mut dx, mut dy) = (dx, dy);
                if rabbithole_gfx::path::is_identity(&canvas.transform()) {
                    let (ax, ay) = (anchor.x + dx, anchor.y + dy);
                    dx += ax.round() - ax;
                    dy += ay.round() - ay;
                }
                if let Some((r, radii)) = rounded.filter(|(_, q)| q.iter().any(|(h, v)| *h > 0.0 && *v > 0.0)) {
                    canvas.push_clip_rounded(r.translate(dx, dy), radii);
                } else if dx == 0.0 && dy == 0.0 {
                    canvas.push_clip_path(path, rule);
                } else {
                    canvas.push_clip_path(&rabbithole_style::shapes::translate_path(path, dx, dy), rule);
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
                st.frames.push(Frame::Translate(m[4], m[5]));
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
                    Some(inv) => rabbithole_gfx::path::transform_rect_bounds(&inv, device_view),
                    None => Rect::new(0.0, 0.0, 0.0, 0.0),
                };
                st.views.push(local);
            } else {
                // Approximate unsupported transforms by their translation.
                st.dx += m[4];
                st.dy += m[5];
                st.frames.push(Frame::Translate(m[4], m[5]));
            }
        }
        DisplayItem::PopTransform => match st.frames.pop() {
            Some(Frame::Translate(x, y)) => {
                st.dx -= x;
                st.dy -= y;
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
            paint_filtered(*bounds, filters, svg.as_deref(), items, canvas, fonts, st, view);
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
                crate::paint3d::paint_group(g, canvas, fonts, st, device_view);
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
            small_caps,
            oblique,
        } => {
            let (px, py) = (x + dx, y + dy);
            if py + size < view.y - 2.0 || py - size * 1.5 > view.bottom() + 2.0 || px > view.right() {
                return;
            }
            if *word_spacing != 0.0 {
                // A justified run: each word is drawn at its place, moved
                // by the extra space after the separators before it.
                let glyphs = fonts.shape(*font, *size, text, *letter_spacing);
                let mut start = 0;
                let mut seps = 0usize;
                for (i, c) in text.char_indices() {
                    let end = i + c.len_utf8();
                    if crate::tree::is_word_separator(c) || end == text.len() {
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
                            small_caps: *small_caps,
                            oblique: *oblique,
                        };
                        paint_item(&item, canvas, fonts, st, device_view);
                        start = end;
                        seps += 1;
                    }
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
            if color.a == 0 {
                // Invisible glyphs (only their shadows show).
            } else if st.ext && (*small_caps || *oblique || letter_spacing.abs() >= 0.01) {
                canvas.draw_text_ext(fonts, *font, *size, text, px, py, *color, *letter_spacing, *small_caps, *oblique);
            } else {
                draw_text_basic(canvas, fonts, *font, *size, text, px, py, *color, *letter_spacing);
            }
        }
        DisplayItem::Image { rect, src, image, opacity, pixelated } => {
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
            if image.vector.is_some() && src.w > 0.0 && src.h > 0.0 {
                // Render vector images at the device size they cover.
                let m = canvas.transform();
                let whole = (rect.w / src.w * image.width as f32, rect.h / src.h * image.height as f32);
                let sized = image.for_size(whole.0, whole.1, vector_scale(&m, whole.0, whole.1));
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
        }
        DisplayItem::ImageTiled {
            image,
            area,
            origin,
            tile,
            repeat_x,
            repeat_y,
            opacity,
            pixelated,
        } => {
            let a = snap(area.translate(dx, dy), canvas);
            if a.intersect(&view).is_empty() {
                return;
            }
            let o = if rabbithole_gfx::path::is_identity(&canvas.transform()) { Point { x: (origin.x + dx).round(), y: (origin.y + dy).round() } } else { Point { x: origin.x + dx, y: origin.y + dy } };
            canvas.image_smoothing = !*pixelated;
            let image = if image.vector.is_some() {
                let m = canvas.transform();
                image.for_size(tile.0, tile.1, vector_scale(&m, tile.0, tile.1))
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

#[allow(clippy::too_many_arguments)]
fn draw_text_basic(canvas: &mut Canvas, fonts: &FontContext, font: FontId, size: f32, text: &str, px: f32, py: f32, color: Color, letter_spacing: f32) {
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
            DisplayItem::Image { rect, src, image: image.clone(), opacity: 1.0, pixelated: true },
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
                            image, opacity: 1.0, pixelated });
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
                src: Rect::new(0.0, 0.0, 8.0, 6.0), image: picture.clone(), opacity: 1.0, pixelated: false });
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
        list.items.push(DisplayItem::Image { rect, src: Rect::new(0.0, 0.0, 16.0, 16.0), image: image.clone(), opacity: 1.0, pixelated: true });
        list.items.push(DisplayItem::PushLayer(rect));
        list.items.push(DisplayItem::Rect { rect: Rect::new(6.0, 21.0, 38.0, 19.0), color: Color::rgba(10, 40, 90, 148), radius: 2.0 });
        list.items.push(DisplayItem::Text {
            x: 7.0, y: 34.0, font: FontId(0), size: 12.0, color: Color::WHITE, text: "Play".into(),
            letter_spacing: 0.0, word_spacing: 0.0, shadows: Vec::new(), small_caps: false, oblique: false,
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
            list.items.push(DisplayItem::Image { rect, src: Rect::new(0.0, 0.0, 16.0, 16.0), image, opacity: 1.0, pixelated: false });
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
        list.items.push(DisplayItem::Image { rect: Rect::new(10.0, 8.0, 100.0, 70.0), src: Rect::new(0.0, 0.0, 72.0, 48.0), image, opacity: 1.0, pixelated: false });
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

    fn paint_scene(list: &DisplayList, fonts: &FontContext, scale: f32) -> Canvas {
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
        list.items.push(DisplayItem::Image { rect: Rect::new(ox, oy, width, height), src: Rect::new(0.0, 0.0, w as f32, h as f32), image: image.clone(), opacity: 1.0, pixelated: false });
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
        let video = DisplayItem::Image { rect, src: Rect::new(0.0, 0.0, 72.0, 48.0), image, opacity: 1.0, pixelated: false };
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
            list.items.push(DisplayItem::Image { rect: viewport, src: Rect::new(0.0, 0.0, 72.0, 48.0), image: image.clone(), opacity: 1.0, pixelated: false });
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
            DisplayItem::Image { rect: viewport, src: Rect::new(0.0, 0.0, 4.0, 4.0), image: image.clone(), opacity: 1.0, pixelated: true },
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
            list.items.push(DisplayItem::Image { rect, src: Rect::new(0.0, 0.0, 16.0, 16.0), image, opacity: 1.0, pixelated: false });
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
}
