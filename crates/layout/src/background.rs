//! CSS Backgrounds and Borders Level 3: background layers (colors, images,
//! gradients, sizing, positioning, repeat, origin/clip, attachment), per
//! corner radii and box shadows, emitted as display items.

use std::sync::Arc;
use crate::clip_path::PaintClip;
use crate::display_list::{DisplayItem, DisplayList};
use crate::tree::LayoutBox;
use rabbithole_gfx::{Color, ColorStop, Image, Paint, PathSeg, Point, Radii, Rect};
use rabbithole_style::{
    BackgroundImage, ColorInterp, BackgroundLayer, BackgroundRepeat, BackgroundSize, BoxArea, ComputedStyle, Edges, GradientDirection,
    GradientStop, Length, RadialShape, RadialSize, Shadow,
};
use std::collections::HashMap;

/// The pixels an image shows for `style`: without its EXIF orientation
/// under `image-orientation: none`, and a vector image in the color scheme
/// of the element.
pub(crate) fn oriented(img: &Arc<Image>, style: &ComputedStyle) -> Arc<Image> {
    if style.color_scheme_dark {
        if let Some(dark) = img.vector.as_ref().and_then(|v| v.dark.as_ref()) {
            let natural = (img.natural_width, img.natural_height);
            return if natural == (dark.natural_width, dark.natural_height) { dark.clone() } else { Arc::new((**dark).clone().with_natural_size(natural.0, natural.1)) };
        }
    }
    match (&img.unoriented, style.image_orientation_none) {
        (Some(raw), true) => raw.clone(),
        _ => img.clone(),
    }
}

/// The `object-view-box` of an image of natural size `natural`: the shown
/// region in natural CSS px (None: the whole image).
pub(crate) fn object_view_box(style: &ComputedStyle, natural: (f32, f32)) -> Option<Rect> {
    let [t, r, b, l] = style.object_view_box?;
    // (The insets are zoomed lengths: measure them against the zoomed image.)
    let z = if style.effective_zoom > 0.0 { style.effective_zoom } else { 1.0 };
    let (w, h) = (natural.0 * z, natural.1 * z);
    let at = |v: Length, base: f32| if v.is_auto() { 0.0 } else { v.resolve_or_zero(base) };
    let (top, right, bottom, left) = (at(t, h), at(r, w), at(b, h), at(l, w));
    // An empty view box is ignored.
    let (vw, vh) = (w - left - right, h - top - bottom);
    (vw > 0.0 && vh > 0.0).then(|| Rect::new(left / z, top / z, vw / z, vh / z))
}

/// The three boxes of an element plus its radii.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BoxGeometry {
    pub border: Rect,
    pub padding: Rect,
    pub content: Rect,
    /// Outer (border-box) radii.
    pub radii: Radii,
    pub border_width: Edges<f32>,
    /// A scroll container's padding box moved by the scroll offset and
    /// grown to its scrollable overflow (for `background-attachment: local`).
    pub scrolled: Option<Rect>,
}

impl BoxGeometry {
    /// The geometry of the scrolled contents: boxes relative to the
    /// scrollable overflow area.
    fn scrolled(&self) -> Option<BoxGeometry> {
        let p = self.scrolled?;
        let bw = &self.border_width;
        let pad = Edges {
            top: self.content.y - self.padding.y,
            right: self.padding.right() - self.content.right(),
            bottom: self.padding.bottom() - self.content.bottom(),
            left: self.content.x - self.padding.x,
        };
        Some(BoxGeometry {
            border: Rect::new(p.x - bw.left, p.y - bw.top, p.w + bw.left + bw.right, p.h + bw.top + bw.bottom),
            padding: p,
            content: Rect::new(p.x + pad.left, p.y + pad.top, (p.w - pad.left - pad.right).max(0.0), (p.h - pad.top - pad.bottom).max(0.0)),
            radii: self.radii,
            border_width: self.border_width,
            scrolled: None,
        })
    }
}

/// Resolved border-box radii of a laid out box.
pub(crate) fn box_radii(b: &LayoutBox) -> Radii {
    box_radii_in(b, b.rect)
}

/// The radii of `b` on the border box `rect`: that of the whole box for a
/// slice of one (`box-decoration-break: slice`, CSS Fragmentation 3 §5.4).
pub(crate) fn box_radii_in(b: &LayoutBox, rect: Rect) -> Radii {
    // The legacy single radius applies only when no corner radius was set
    // (`25px 0` is a square corner, not a fallback).
    let zero = |l: &Length| matches!(l, Length::Px(v) | Length::Percent(v) if *v == 0.0);
    let unset = b.style.border_radii.iter().all(|(h, v)| zero(h) && zero(v));
    if unset {
        // Older single-value radius (kept for compatibility).
        let v = b.style.border_radius.min(rect.w / 2.0).min(rect.h / 2.0).max(0.0);
        return [(v, v); 4];
    }
    b.style.resolved_radii(rect.w, rect.h)
}

/// A sliced inline box keeps its curved outer ends. Each edge at
/// which the box continues onto another line is square.
pub(crate) fn inline_radii(style: &ComputedStyle, rect: Rect, left_edge: bool, right_edge: bool) -> Radii {
    let mut radii = style.resolved_radii(rect.w, rect.h);
    if !left_edge {
        radii[0] = (0.0, 0.0);
        radii[3] = (0.0, 0.0);
    }
    if !right_edge {
        radii[1] = (0.0, 0.0);
        radii[2] = (0.0, 0.0);
    }
    radii
}

/// Curves drawn by the rounded background and border. Non-round
/// corner shapes are handled separately by the shape clip.
pub(crate) fn round_corners(style: &ComputedStyle, mut radii: Radii) -> Radii {
    if has_radii(&radii) {
        for (r, shape) in radii.iter_mut().zip(style.corner_shape) {
            if shape != rabbithole_style::CornerShape::Round {
                *r = (0.0, 0.0);
            }
        }
    }
    radii
}

/// A border box with shaped corners (`corner-shape`), whose other edges
/// follow from it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ShapedBox {
    pub border: Rect,
    pub radii: Radii,
    pub shapes: [rabbithole_style::CornerShape; 4],
}

impl ShapedBox {
    pub(crate) fn new(style: &ComputedStyle, border: Rect, radii: Radii) -> Option<ShapedBox> {
        shaped_corners(style, radii).then_some(ShapedBox { border, radii, shapes: style.corner_shape })
    }

    /// The contour of the edge at `rect`.
    pub(crate) fn edge(&self, rect: Rect) -> Vec<PathSeg> {
        if rect == self.border {
            rabbithole_style::shapes::corner_shaped_path(rect, self.radii, self.shapes)
        } else {
            rabbithole_style::shapes::inset_corner_path(self.border, self.radii, rect, self.shapes)
        }
    }

    /// Items inside a clip to `path` (within `bounds`).
    pub(crate) fn clipped(&self, list: &mut DisplayList, bounds: Rect, path: Vec<PathSeg>, rule: rabbithole_gfx::FillRule, f: impl FnOnce(&mut DisplayList)) {
        list.items.push(DisplayItem::PushClipPath { bounds, clip: PaintClip::path(path, rule, None), anchor: Point::new(self.border.x, self.border.y) });
        f(list);
        list.items.push(DisplayItem::PopClip);
    }

    /// The box shadows, like [`paint_box_shadows`].
    pub(crate) fn paint_shadows(&self, list: &mut DisplayList, padding: Rect, shadows: &[Shadow], inset: bool) {
        use rabbithole_gfx::FillRule::{EvenOdd, NonZero};
        let grow = |r: Rect, by: f32| Rect::new(r.x - by, r.y - by, (r.w + 2.0 * by).max(0.0), (r.h + 2.0 * by).max(0.0));
        let start = list.items.len();
        for sh in shadows.iter().rev().filter(|s| s.inset == inset && !s.color.is_transparent()) {
            let blur = sh.blur.max(0.0);
            // The edge that casts the shadow, where the shadow falls.
            let cast = grow(if inset { padding } else { self.border }, if inset { -sh.spread } else { sh.spread });
            let cast = cast.translate(sh.x, sh.y);
            let mut path = ShapedBox { border: self.border.translate(sh.x, sh.y), ..*self }.edge(cast);
            let mut bounds = grow(cast, 1.0);
            let mut rule = NonZero;
            if inset {
                // (Everything around the edge, seen through the padding box.)
                bounds = grow(bounds.union(&padding), 2.0 * blur + 1.0);
                path.extend(rabbithole_gfx::path::rect_path(bounds));
                rule = EvenOdd;
            }
            if path.is_empty() {
                continue;
            }
            let mut fill = DisplayList::default();
            self.clipped(&mut fill, bounds, path, rule, |l| l.items.push(DisplayItem::Rect { rect: bounds, color: sh.color, radius: 0.0 }));
            if blur > 0.0 {
                list.items.push(DisplayItem::Filtered { bounds, filters: vec![rabbithole_style::FilterOp::Blur(blur / 2.0)], items: fill.items, svg: None });
            } else {
                list.items.append(&mut fill.items);
            }
        }
        if list.items.len() == start {
            return;
        }
        // Outer shadows only show outside the border box, inner ones inside
        // the padding box.
        let items = list.items.split_off(start);
        if inset {
            self.clipped(list, padding, self.edge(padding), NonZero, |l| l.items.extend(items));
        } else {
            let reach = shadows.iter().map(|s| s.x.abs().max(s.y.abs()) + s.spread.abs() + 2.0 * s.blur.max(0.0)).fold(1.0, f32::max) + 1.0;
            let around = grow(self.border, reach);
            let mut path = self.edge(self.border);
            path.extend(rabbithole_gfx::path::rect_path(around));
            self.clipped(list, around, path, EvenOdd, |l| l.items.extend(items));
        }
    }
}

/// The rounded-box fast path also covers a shape on a square (zero-radius)
/// corner. Only an actual shaped curve needs the more general hit geometry.
pub(crate) fn shaped_corners(style: &ComputedStyle, radii: Radii) -> bool {
    radii.into_iter().zip(style.corner_shape).any(|((rx, ry), shape)| {
        rx > 0.0 && ry > 0.0 && shape != rabbithole_style::CornerShape::Round
    })
}

pub(crate) fn inside_border(style: &ComputedStyle, rect: Rect, radii: Radii, x: f32, y: f32) -> bool {
    if shaped_corners(style, radii) {
        let path = rabbithole_style::shapes::corner_shaped_path(rect, radii, style.corner_shape);
        let poly = rabbithole_gfx::path::flatten(&path, &rabbithole_gfx::IDENTITY, 0.1);
        crate::clip_path::contains(&poly, rabbithole_gfx::FillRule::NonZero, x, y)
    } else {
        inside_corners(rect, radii, x, y)
    }
}

/// Test the corner ellipses after a successful rectangle test. One
/// asymmetric radius can extend beyond the midpoint of a side, so the
/// point's quadrant alone cannot identify the relevant corner.
pub(crate) fn inside_corners(rect: Rect, radii: Radii, x: f32, y: f32) -> bool {
    let (left, top, right, bottom) = (x - rect.x, y - rect.y, rect.right() - x, rect.bottom() - y);
    let distances = [(left, top), (right, top), (right, bottom), (left, bottom)];
    radii.into_iter().zip(distances).all(|((rx, ry), (dx, dy))| {
        if dx >= rx || dy >= ry {
            return true;
        }
        let (u, v) = ((rx - dx) / rx, (ry - dy) / ry);
        u * u + v * v <= 1.0
    })
}

/// Radii of the padding box given the border-box radii (CSS Backgrounds 3
/// §5.2: inner radii are the outer radii minus the border widths).
pub(crate) fn inner_radii(outer: Radii, bw: &Edges<f32>) -> Radii {
    let sub = |r: f32, w: f32| (r - w).max(0.0);
    [
        (sub(outer[0].0, bw.left), sub(outer[0].1, bw.top)),
        (sub(outer[1].0, bw.right), sub(outer[1].1, bw.top)),
        (sub(outer[2].0, bw.right), sub(outer[2].1, bw.bottom)),
        (sub(outer[3].0, bw.left), sub(outer[3].1, bw.bottom)),
    ]
}

/// The overflow clip edge and its radii: the padding box, or for
/// `overflow: clip` / paint containment the `overflow-clip-margin`
/// visual box outset by its margin (CSS Overflow 3 §3.2).
pub(crate) fn overflow_clip_edge(b: &LayoutBox) -> (Rect, Radii) {
    use rabbithole_style::Overflow;
    let s = &b.style;
    let outer = box_radii(b);
    if b.clips_collapsed_table_cell() && !b.clips {
        return (b.rect, outer);
    }
    let padding_radii = || inner_radii(outer, &s.border_width);
    // The margin applies to `overflow: clip` (and paint containment
    // without a scroll container); replaced elements never scroll, so
    // any clipping overflow value clips at that edge.
    let scrolls = |o: Overflow| matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
    // A scroll container takes the margin only inward: its clip edge is
    // that of the margin intersected with its padding box (CSS Overflow 4
    // §3.3), so positive lengths have no effect on it and `border-box` is
    // ignored altogether.
    let scroller = b.kind != crate::tree::BoxKind::Image && (scrolls(s.overflow_x) || scrolls(s.overflow_y));
    let clip_kind = b.kind == crate::tree::BoxKind::Image && (s.overflow_x.clips() || s.overflow_y.clips())
        || !scroller && (s.contain_paint || s.overflow_x == Overflow::Clip || s.overflow_y == Overflow::Clip)
        || scroller;
    // (`border-box` is ignored on a scroll container, offset included.)
    if !clip_kind || s.overflow_clip_margin == (BoxArea::PaddingBox, 0.0) || scroller && s.overflow_clip_margin.0 == BoxArea::BorderBox {
        return (b.padding_rect(), padding_radii());
    }
    let (area, margin) = s.overflow_clip_margin;
    let (rect, radii) = match area {
        BoxArea::BorderBox => (b.rect, outer),
        BoxArea::PaddingBox => (b.padding_rect(), padding_radii()),
        BoxArea::ContentBox => {
            let p = b.padding_rect();
            let c = b.content_rect;
            let pad = rabbithole_style::Edges { top: c.y - p.y, right: p.right() - c.right(), bottom: p.bottom() - c.bottom(), left: c.x - p.x };
            (c, inner_radii(padding_radii(), &pad))
        }
    };
    let grown = rabbithole_gfx::path::outset_radii(rect, radii, margin);
    let rect = Rect::new(rect.x - margin, rect.y - margin, (rect.w + 2.0 * margin).max(0.0), (rect.h + 2.0 * margin).max(0.0));
    if scroller {
        let p = b.padding_rect();
        let inside = rect.x >= p.x && rect.y >= p.y && rect.right() <= p.right() && rect.bottom() <= p.bottom();
        let cut = rect.intersect(&p);
        let cut = Rect::new(cut.x, cut.y, cut.w.max(0.0), cut.h.max(0.0));
        return if inside { (rect, grown) } else { (cut, padding_radii()) };
    }
    let rect = if b.clips_collapsed_table_cell() { rect.intersect(&b.rect) } else { rect };
    (rect, grown)
}

pub(crate) fn has_radii(r: &Radii) -> bool {
    r.iter().any(|(h, v)| *h > 0.0 && *v > 0.0)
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

/// Emit a solid fill, using the fast `Rect` item when the radii are uniform.
pub(crate) fn push_fill(list: &mut DisplayList, rect: Rect, radii: Radii, color: Color) {
    if color.is_transparent() || rect.is_empty() {
        return;
    }
    match uniform_radius(&radii) {
        Some(r) => list.items.push(DisplayItem::Rect { rect, color, radius: r }),
        None => list.items.push(DisplayItem::RectRadii {
            rect,
            radii,
            paint: Paint::Solid(color),
        }),
    }
}

fn area_rect(geom: &BoxGeometry, area: BoxArea) -> Rect {
    match area {
        BoxArea::BorderBox => geom.border,
        BoxArea::PaddingBox => geom.padding,
        BoxArea::ContentBox => geom.content,
    }
}

fn area_radii(geom: &BoxGeometry, area: BoxArea) -> Radii {
    match area {
        BoxArea::BorderBox => geom.radii,
        BoxArea::PaddingBox => inner_radii(geom.radii, &geom.border_width),
        BoxArea::ContentBox => {
            let pad = Edges {
                top: geom.content.y - geom.padding.y,
                right: geom.padding.right() - geom.content.right(),
                bottom: geom.padding.bottom() - geom.content.bottom(),
                left: geom.content.x - geom.padding.x,
            };
            inner_radii(inner_radii(geom.radii, &geom.border_width), &pad)
        }
    }
}

/// Paint the box shadows of one box (outer ones when `inset == false`).
/// Later shadows in the list are painted first (CSS order: first = top).
pub(crate) fn paint_box_shadows(list: &mut DisplayList, geom: &BoxGeometry, shadows: &[Shadow], inset: bool) {
    for sh in shadows.iter().rev() {
        if sh.inset != inset || sh.color.is_transparent() {
            continue;
        }
        let (rect, radii) = if inset {
            (geom.padding, inner_radii(geom.radii, &geom.border_width))
        } else {
            (geom.border, geom.radii)
        };
        list.items.push(DisplayItem::BoxShadow {
            rect,
            radii,
            offset: (sh.x, sh.y),
            blur: sh.blur.max(0.0),
            spread: sh.spread,
            color: sh.color,
            inset,
        });
    }
}

/// The area that the background color covers: the clip of the last layer.
pub(crate) fn color_area(style: &ComputedStyle) -> BoxArea {
    let last = style.background_layers.len().max(1) - 1;
    style.background_spec.as_deref().and_then(|s| s.clip.as_ref()).map(|v| v[last % v.len()].0)
        .or_else(|| style.background_layers.last().map(|l| l.clip))
        .unwrap_or(BoxArea::BorderBox)
}

/// Paint `background-color` and all `background-image` layers.
pub(crate) fn paint_backgrounds(
    list: &mut DisplayList,
    geom: &BoxGeometry,
    style: &ComputedStyle,
    images: &HashMap<String, Arc<Image>>,
    viewport: Rect,
) {
    let layers: Vec<BackgroundLayer> = if style.background_layers.is_empty() {
        match &style.background_image {
            Some(url) => vec![BackgroundLayer {
                image: BackgroundImage::Url(url.clone()),
                ..BackgroundLayer::default()
            }],
            None => Vec::new(),
        }
    } else {
        style.background_layers.clone()
    };
    // Background color is clipped by the last layer's clip (or border-box),
    // and moves with the contents when that layer is `local`. The lists as
    // written decide it (they repeat over the layers; a color-only background
    // has no layer but keeps them).
    let spec = style.background_spec.as_deref();
    let last = layers.len().max(1) - 1;
    let color_clip = color_area(style);
    let color_local = spec.and_then(|s| s.attachment.as_ref()).map(|v| v[last % v.len()])
        .map(|(fixed, local)| local && !fixed)
        .or_else(|| layers.last().map(|l| l.local && !l.fixed))
        .unwrap_or(false);
    // `background-blend-mode`: the layers mix with each other and the
    // color, never with what is under the box (Compositing 1 §10.3).
    let blend = spec.and_then(|s| s.blend.as_deref());
    let group = list.items.len();
    if !style.background_color.is_transparent() {
        match geom.scrolled().filter(|_| color_local) {
            // `local` moves the color with the scrolled contents, seen
            // through the scrollport (CSS Backgrounds 3 §3.6).
            Some(scrolled) => {
                let port = area_rect(geom, BoxArea::PaddingBox);
                let port_radii = area_radii(geom, BoxArea::PaddingBox);
                list.items.push(if has_radii(&port_radii) { DisplayItem::PushClipRounded(port, port_radii) } else { DisplayItem::PushClip(port) });
                let clip = if color_clip == BoxArea::BorderBox { BoxArea::PaddingBox } else { color_clip };
                push_fill(list, area_rect(&scrolled, clip), area_radii(&scrolled, clip), style.background_color);
                list.items.push(DisplayItem::PopClip);
            }
            None => push_fill(list, area_rect(geom, color_clip), area_radii(geom, color_clip), style.background_color),
        }
    }
    // Layers: the first layer is on top, so paint from the last.
    for (i, layer) in layers.iter().enumerate().rev() {
        if matches!(layer.image, BackgroundImage::None) {
            continue;
        }
        let from = list.items.len();
        paint_layer(list, geom, layer, images, viewport, style, None);
        blend_from(list, from, blend, i, geom.border);
    }
    if blend.is_some() {
        isolate_from(list, group, geom.border);
    }
}

/// Mix the items from `from` on (layer `i`) with what is below them.
fn blend_from(list: &mut DisplayList, from: usize, modes: Option<&[u8]>, i: usize, bounds: Rect) {
    let Some(mode) = modes.filter(|m| !m.is_empty()).map(|m| m[i % m.len()]).filter(|m| *m != 0) else { return };
    if from < list.items.len() {
        let items = list.items.split_off(from);
        list.items.push(DisplayItem::Blended { bounds, mode, opacity: 1.0, items });
    }
}

fn isolate_from(list: &mut DisplayList, from: usize, bounds: Rect) {
    if from < list.items.len() {
        let items = list.items.split_off(from);
        list.items.push(DisplayItem::Isolated { bounds, items });
    }
}

/// The image layers of the background the canvas takes from the root (or
/// the body): positioned against the root element's boxes (`geom`), painted
/// over the whole `canvas` (CSS Backgrounds 3 §2.11.1).
pub(crate) fn paint_canvas_layers(list: &mut DisplayList, geom: &BoxGeometry, style: &ComputedStyle, images: &HashMap<String, Arc<Image>>, viewport: Rect, canvas: Rect) {
    let single;
    let layers: &[BackgroundLayer] = if style.background_layers.is_empty() {
        match &style.background_image {
            Some(url) => {
                single = [BackgroundLayer { image: BackgroundImage::Url(url.clone()), ..BackgroundLayer::default() }];
                &single
            }
            None => return,
        }
    } else {
        &style.background_layers
    };
    // (Blending layers of the canvas mix with its color, painted before.)
    let blend = style.background_spec.as_deref().and_then(|s| s.blend.as_deref());
    for (i, layer) in layers.iter().enumerate().rev() {
        if matches!(layer.image, BackgroundImage::None) {
            continue;
        }
        let mut layer = layer.clone();
        layer.local = false;
        let from = list.items.len();
        paint_layer(list, geom, &layer, images, viewport, style, Some(canvas));
        blend_from(list, from, blend, i, canvas);
    }
}

/// CSS Images 3 §5.2 default sizing algorithm: the concrete size of an
/// object with optional natural `(width, height, ratio)`, a `specified`
/// size (each axis optional) and a default object size.
pub(crate) fn concrete_size(specified: (Option<f32>, Option<f32>), natural: (Option<f32>, Option<f32>, Option<f32>), default: (f32, f32)) -> (f32, f32) {
    let (nw, nh, ratio) = natural;
    match specified {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, match ratio {
            Some(r) => w / r,
            None => nh.unwrap_or(default.1),
        }),
        (None, Some(h)) => (match ratio {
            Some(r) => h * r,
            None => nw.unwrap_or(default.0),
        }, h),
        (None, None) => match (nw, nh, ratio) {
            (Some(w), Some(h), _) => (w, h),
            (Some(w), None, Some(r)) => (w, w / r),
            (None, Some(h), Some(r)) => (h * r, h),
            (Some(w), None, None) => (w, default.1),
            (None, Some(h), None) => (default.0, h),
            (None, None, Some(r)) => fit_ratio(r, default, false),
            (None, None, None) => default,
        },
    }
}

/// The largest (`cover`: smallest) size with aspect ratio `r` that fits
/// in (covers) `area`.
pub(crate) fn fit_ratio(r: f32, area: (f32, f32), cover: bool) -> (f32, f32) {
    if r <= 0.0 || !r.is_finite() {
        return area;
    }
    // Scale a 1px-high object of ratio r; a zero-sized axis scales
    // nothing (`contain`) or defers to the other axis (`cover`).
    let (sx, sy) = (area.0 / r, area.1);
    let s = if cover { sx.max(sy) } else { sx.min(sy) };
    (r * s, s)
}

/// The image of a background layer, resolved.
enum LayerImage<'a> {
    /// A loaded image and its resolution (dppx; image-set()).
    Raster(Arc<Image>, f32),
    Gradient(&'a BackgroundImage),
    Fade(&'a [(BackgroundImage, Option<f32>)]),
}

/// What an image value shows (`None`: nothing, e.g. not loaded yet).
fn layer_image<'a>(image: &'a BackgroundImage, images: &HashMap<String, Arc<Image>>, style: &ComputedStyle) -> Option<LayerImage<'a>> {
    match image {
        BackgroundImage::None => None,
        BackgroundImage::Set(set) => layer_image(&set.used, images, style),
        BackgroundImage::Url(url) => images.get(url.key()).filter(|i| !i.broken).map(|i| LayerImage::Raster(oriented(i, style), 1.0)),
        BackgroundImage::ScaledUrl(url, res) => images.get(url.key()).filter(|i| !i.broken && *res > 0.0).map(|i| LayerImage::Raster(oriented(i, style), *res)),
        BackgroundImage::Fallback(list) => list.iter().find_map(|i| layer_image(i, images, style)),
        BackgroundImage::CrossFade(list) => Some(LayerImage::Fade(list)),
        g => Some(LayerImage::Gradient(g)),
    }
}

/// Natural (width, height, ratio) of what an image value shows.
fn layer_natural(image: &LayerImage, images: &HashMap<String, Arc<Image>>, style: &ComputedStyle) -> (Option<f32>, Option<f32>, Option<f32>) {
    match image {
        LayerImage::Raster(img, res) => {
            // (Whole pixels, like the natural size of a `srcset` density.)
            let (w, h, r) = img.natural_dimensions();
            // (`zoom` scales the natural size.)
            let z = style.effective_zoom;
            if (res - 1.0).abs() < 1e-6 {
                return (w.map(|w| w * z), h.map(|h| h * z), r);
            }
            (w.map(|w| (w / res).round().max(1.0) * z), h.map(|h| (h / res).round().max(1.0) * z), r)
        }
        LayerImage::Gradient(_) => (None, None, None),
        LayerImage::Fade(list) => {
            // The weighted average of the inputs with natural dimensions
            // (CSS Images 4 §2.6.1), by their percentages (omitted ones
            // share what remains), normalized over those inputs.
            let weights = fade_weights(list);
            let (mut w, mut h, mut total) = (0.0, 0.0, 0.0);
            for ((i, _), wt) in list.iter().zip(&weights) {
                let Some(li) = layer_image(i, images, style) else { continue };
                if let (Some(iw), Some(ih), _) = layer_natural(&li, images, style) {
                    w += iw * wt;
                    h += ih * wt;
                    total += wt;
                }
            }
            if total <= 0.0 {
                return (None, None, None);
            }
            let (w, h) = (w / total, h / total);
            (Some(w), Some(h), (h > 0.0).then(|| w / h))
        }
    }
}

/// Weights (fractions) of `cross-fade()` inputs: given percentages, the
/// rest shared by the inputs without one, scaled down to sum to 1.
fn fade_weights(list: &[(BackgroundImage, Option<f32>)]) -> Vec<f32> {
    let given: f32 = list.iter().filter_map(|(_, p)| *p).sum::<f32>() / 100.0;
    let omitted = list.iter().filter(|(_, p)| p.is_none()).count();
    let share = if omitted > 0 { ((1.0 - given) / omitted as f32).max(0.0) } else { 0.0 };
    let mut w: Vec<f32> = list.iter().map(|(_, p)| p.map_or(share, |p| p / 100.0)).collect();
    let sum: f32 = w.iter().sum();
    if sum > 1.0 {
        w.iter_mut().for_each(|v| *v /= sum);
    }
    w
}

/// Premultiplied RGBA (0..1) of an image value drawn at `w` x `h` pixels;
/// `None` for an image that shows nothing (transparent).
fn raster_premul(image: &LayerImage, w: u32, h: u32, images: &HashMap<String, Arc<Image>>, style: &ComputedStyle) -> Option<Vec<[f32; 4]>> {
    let n = (w * h) as usize;
    let premul = |c: [u8; 4]| {
        let a = c[3] as f32 / 255.0;
        [c[0] as f32 / 255.0 * a, c[1] as f32 / 255.0 * a, c[2] as f32 / 255.0 * a, a]
    };
    match image {
        LayerImage::Raster(img, _) => {
            let img = if img.vector.is_some() { crate::paint::vector_at_size(img, w as f32, h as f32, 1.0, style.effective_zoom) } else { img.clone() };
            let scaled = if img.width == w && img.height == h { None } else { Some(img.resized(w, h)) };
            let px = scaled.as_ref().map_or(img.pixels(), |s| s.pixels());
            if px.len() < n * 4 {
                return None;
            }
            Some(px.chunks_exact(4).take(n).map(|c| premul([c[0], c[1], c[2], c[3]])).collect())
        }
        LayerImage::Gradient(g) => {
            let paint = gradient_paint(g, Rect::new(0.0, 0.0, w as f32, h as f32))?;
            let shader = rabbithole_gfx::paint::Shader::new(&paint, &rabbithole_gfx::canvas::IDENTITY);
            let mut out = Vec::with_capacity(n);
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    let c = shader.color_at(x, y);
                    out.push(premul([c.r, c.g, c.b, c.a]));
                }
            }
            Some(out)
        }
        LayerImage::Fade(list) => {
            let mut acc = vec![[0.0f32; 4]; n];
            for ((i, _), wt) in list.iter().zip(fade_weights(list)) {
                let Some(px) = layer_image(i, images, style).and_then(|li| raster_premul(&li, w, h, images, style)) else { continue };
                for (a, p) in acc.iter_mut().zip(px) {
                    for k in 0..4 {
                        a[k] += p[k] * wt;
                    }
                }
            }
            Some(acc)
        }
    }
}

/// The float area of `shape-outside: <image>` (CSS Shapes 1 §3.2): the
/// image drawn over the content box, as one rectangle for each run of pixel
/// rows with the same first and last pixel of alpha above `threshold` (lines
/// only meet the outer edges of the shape).
///
/// `all` is the page's image map, and only its CORS entries are read: the
/// layout shows the alpha channel to the page. `None`: no shape (not loaded,
/// or the response did not allow this origin).
///
/// Rasterizing is remembered (see [`ShapeKey`]): floats are laid out again
/// and again with nothing changed.
pub(crate) fn shape_image_contours(image: &BackgroundImage, all: &HashMap<String, Arc<Image>>, style: &ComputedStyle, content: Rect, threshold: f32) -> Option<Vec<Vec<Point>>> {
    let mut images = HashMap::new();
    let mut sources = Vec::new();
    image.for_each_url(&mut |u| {
        if let Some(i) = all.get(&format!("{}{u}", crate::MASK_IMAGE_KEY_PREFIX)) {
            images.insert(u.clone(), i.clone());
            sources.push((u.clone(), Arc::downgrade(i)));
        }
    });
    if image.has_url() && images.is_empty() {
        return None;
    }
    let key = ShapeKey {
        image: image.clone(),
        sources,
        size: [content.w.to_bits(), content.h.to_bits()],
        threshold: threshold.to_bits(),
        unoriented: style.image_orientation_none,
        zoom: style.effective_zoom.to_bits(),
    };
    let cached = SHAPE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        // (Images the pages have dropped take their shapes with them.)
        cache.retain(|(k, _)| k.sources.iter().all(|(_, i)| i.strong_count() > 0));
        let at = cache.iter().position(|(k, _)| *k == key)?;
        let entry = cache.remove(at);
        let contours = entry.1.clone();
        cache.push(entry);
        Some(contours)
    });
    let contours = match cached {
        Some(contours) => contours,
        None => {
            let contours = raster_shape(image, &images, style, (content.w, content.h), threshold)?;
            SHAPE_CACHE.with(|cache| {
                let mut cache = cache.borrow_mut();
                if cache.len() >= SHAPE_CACHE_LEN {
                    cache.remove(0);
                }
                cache.push((key, contours.clone()));
            });
            contours
        }
    };
    Some(contours.iter().map(|c| c.iter().map(|p| Point::new(p.x + content.x, p.y + content.y)).collect()).collect())
}

/// Everything a shape image's contours depend on. A URL's image is told
/// apart by its allocation, which the weak reference keeps from being
/// reused: an entry never answers for another response.
struct ShapeKey {
    image: BackgroundImage,
    sources: Vec<(String, std::sync::Weak<Image>)>,
    size: [u32; 2],
    threshold: u32,
    unoriented: bool,
    zoom: u32,
}

impl PartialEq for ShapeKey {
    fn eq(&self, o: &ShapeKey) -> bool {
        self.size == o.size && self.threshold == o.threshold && self.unoriented == o.unoriented && self.zoom == o.zoom
            && self.sources.len() == o.sources.len()
            && self.sources.iter().zip(&o.sources).all(|(a, b)| a.0 == b.0 && std::sync::Weak::ptr_eq(&a.1, &b.1))
            && self.image == o.image
    }
}

const SHAPE_CACHE_LEN: usize = 32;

rabbithole_tls::thread_local! {
    /// The most recently used last.
    static SHAPE_CACHE: std::cell::RefCell<Vec<(ShapeKey, std::rc::Rc<Vec<Vec<Point>>>)>> = const { std::cell::RefCell::new(Vec::new()) };
    static SHAPE_RASTERS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many shape images this thread has rasterized (for tests).
#[cfg(test)]
fn shape_rasters() -> u64 {
    SHAPE_RASTERS.with(std::cell::Cell::get)
}

/// The contours of `image` in a content box of `size` at the origin.
fn raster_shape(image: &BackgroundImage, images: &HashMap<String, Arc<Image>>, style: &ComputedStyle, size: (f32, f32), threshold: f32) -> Option<std::rc::Rc<Vec<Vec<Point>>>> {
    SHAPE_RASTERS.with(|n| n.set(n.get() + 1));
    let resolved = layer_image(image, images, style)?;
    let (w, h) = (size.0.round().max(0.0), size.1.round().max(0.0));
    if w < 1.0 || h < 1.0 {
        return Some(Default::default());
    }
    const MAX_PIXELS: f32 = 4_000_000.0;
    let scale = (MAX_PIXELS / (w * h)).sqrt().min(1.0);
    // (A gradient's lengths are not scaled with its box.)
    if scale < 1.0 && matches!(resolved, LayerImage::Gradient(_)) {
        return None;
    }
    let (pw, ph) = (((w * scale).round() as u32).max(1), ((h * scale).round() as u32).max(1));
    let Some(pixels) = raster_premul(&resolved, pw, ph, images, style) else { return Some(Default::default()) };
    let (sx, sy) = (size.0 / pw as f32, size.1 / ph as f32);
    // (First and last opaque pixel, first row, end row.)
    let mut runs: Vec<(usize, usize, usize, usize)> = Vec::new();
    for (y, row) in pixels.chunks_exact(pw as usize).enumerate() {
        let Some(first) = row.iter().position(|p| p[3] > threshold) else { continue };
        let last = row.iter().rposition(|p| p[3] > threshold).unwrap_or(first);
        match runs.last_mut() {
            Some(run) if run.0 == first && run.1 == last && run.3 == y => run.3 = y + 1,
            _ => runs.push((first, last, y, y + 1)),
        }
    }
    Some(std::rc::Rc::new(runs.into_iter().map(|(first, last, top, bottom)| {
        let (x0, x1) = (first as f32 * sx, (last + 1) as f32 * sx);
        let (y0, y1) = (top as f32 * sy, bottom as f32 * sy);
        vec![Point::new(x0, y0), Point::new(x1, y0), Point::new(x1, y1), Point::new(x0, y1)]
    }).collect()))
}

/// A `cross-fade()` drawn into an image of the tile size (device pixels,
/// capped).
fn raster_fade(image: &LayerImage, tw: f32, th: f32, images: &HashMap<String, Arc<Image>>, style: &ComputedStyle) -> Option<Arc<Image>> {
    let scale = (2048.0 / tw.max(th)).min(1.0);
    let (w, h) = (((tw * scale).ceil() as u32).max(1), ((th * scale).ceil() as u32).max(1));
    let px = raster_premul(image, w, h, images, style)?;
    let mut rgba = Vec::with_capacity(px.len() * 4);
    for p in px {
        let a = p[3].clamp(0.0, 1.0);
        let un = |v: f32| if a > 0.0 { ((v / a).clamp(0.0, 1.0) * 255.0).round() as u8 } else { 0 };
        rgba.extend_from_slice(&[un(p[0]), un(p[1]), un(p[2]), (a * 255.0).round() as u8]);
    }
    Some(Arc::new(Image::new(w, h, rgba)))
}

/// CSS Lists 3 §3.1: use the default sizing algorithm, with a square
/// one em on a side when an image has no intrinsic dimensions.
pub(crate) fn marker_size(style: &ComputedStyle, images: &HashMap<String, Arc<Image>>) -> Option<(f32, f32)> {
    let image = layer_image(style.list_style_image.as_deref()?, images, style)?;
    let natural = layer_natural(&image, images, style);
    Some(concrete_size((None, None), natural, (style.font_size, style.font_size)))
}

pub(crate) fn paint_marker(list: &mut DisplayList, rect: Rect, style: &ComputedStyle, image: &BackgroundImage, images: &HashMap<String, Arc<Image>>) {
    let geom = BoxGeometry {
        border: rect, padding: rect, content: rect, radii: [(0.0, 0.0); 4],
        border_width: Edges::all(0.0), scrolled: None,
    };
    paint_generated_image(list, &geom, style, image, images);
}

/// Generated images paint in front of the element's own background and
/// within the content box. Gradients have no intrinsic size and need no
/// temporary bitmap. Composite images use the existing layer machinery.
pub(crate) fn paint_replacement(list: &mut DisplayList, b: &LayoutBox, image: &BackgroundImage, images: &HashMap<String, Arc<Image>>) {
    let geom = BoxGeometry {
        border: b.rect,
        padding: b.padding_rect(),
        content: b.content_rect,
        radii: box_radii(b),
        border_width: b.style.border_width,
        scrolled: None,
    };
    paint_generated_image(list, &geom, &b.style, image, images);
}

fn paint_generated_image(list: &mut DisplayList, geom: &BoxGeometry, style: &ComputedStyle, image: &BackgroundImage, images: &HashMap<String, Arc<Image>>) {
    if geom.content.is_empty() {
        return;
    }
    if let Some(paint) = gradient_paint(image, geom.content) {
        let radii = area_radii(geom, BoxArea::ContentBox);
        list.items.push(DisplayItem::RectRadii { rect: geom.content, radii, paint });
    } else {
        let layer = BackgroundLayer {
            image: image.clone(),
            origin: BoxArea::ContentBox,
            clip: BoxArea::ContentBox,
            repeat: (BackgroundRepeat::NoRepeat, BackgroundRepeat::NoRepeat),
            size: BackgroundSize::Explicit(Length::Percent(100.0), Length::Percent(100.0)),
            ..Default::default()
        };
        paint_layer(list, geom, &layer, images, geom.content, style, None);
    }
}

/// `canvas`: paint over this area instead of the layer's clip box.
fn paint_layer(list: &mut DisplayList, geom: &BoxGeometry, layer: &BackgroundLayer, images: &HashMap<String, Arc<Image>>, viewport: Rect, style: &ComputedStyle, canvas: Option<Rect>) {
    // `local`: positioned and painted in the scrolled contents, seen
    // through the scrollport (CSS Backgrounds 3 §3.6).
    if layer.local && !layer.fixed {
        if let Some(scrolled) = geom.scrolled() {
            // The scrolled contents never show under the borders.
            let port = area_rect(geom, BoxArea::PaddingBox);
            let radii = area_radii(geom, BoxArea::PaddingBox);
            list.items.push(if has_radii(&radii) { DisplayItem::PushClipRounded(port, radii) } else { DisplayItem::PushClip(port) });
            let mut inner = layer.clone();
            inner.local = false;
            if inner.clip == BoxArea::BorderBox {
                inner.clip = BoxArea::PaddingBox;
            }
            paint_layer(list, &scrolled, &inner, images, viewport, style, None);
            list.items.push(DisplayItem::PopClip);
            return;
        }
    }
    let pixelated = style.image_rendering_pixelated;
    let clip_rect = canvas.unwrap_or_else(|| area_rect(geom, layer.clip));
    let clip_radii = if canvas.is_some() { [(0.0, 0.0); 4] } else { area_radii(geom, layer.clip) };
    if clip_rect.is_empty() {
        return;
    }
    let area = if layer.fixed { viewport } else { area_rect(geom, layer.origin) };
    let Some(image) = layer_image(&layer.image, images, style) else { return };
    let natural = layer_natural(&image, images, style);
    let (tw, th) = tile_size(layer.size, natural, area);
    if !(tw > 0.0 && th > 0.0 && tw.is_finite() && th.is_finite()) {
        return;
    }
    // Round (CSS Backgrounds 3 §3.4): scale the tile so a whole number of
    // tiles fits; with `auto` on the other axis, keep the aspect ratio.
    let (tw, th) = {
        let (mut nw, mut nh) = (tw, th);
        let round_x = layer.repeat.0 == BackgroundRepeat::Round && area.w > 0.0;
        let round_y = layer.repeat.1 == BackgroundRepeat::Round && area.h > 0.0;
        if round_x {
            nw = area.w / (area.w / tw).round().max(1.0);
        }
        if round_y {
            nh = area.h / (area.h / th).round().max(1.0);
        }
        let auto_h = matches!(layer.size, BackgroundSize::Auto) || matches!(layer.size, BackgroundSize::Explicit(_, Length::Auto));
        let auto_w = matches!(layer.size, BackgroundSize::Auto) || matches!(layer.size, BackgroundSize::Explicit(Length::Auto, _));
        if round_x && !round_y && auto_h {
            nh = th * nw / tw;
        } else if round_y && !round_x && auto_w {
            nw = tw * nh / th;
        }
        (nw, nh)
    };
    let px = bg_position(layer.position.0, area.w, tw);
    let py = bg_position(layer.position.1, area.h, th);
    let repeat_x = !matches!(layer.repeat.0, BackgroundRepeat::NoRepeat);
    let repeat_y = !matches!(layer.repeat.1, BackgroundRepeat::NoRepeat);
    // Tile origins and steps per axis (space spreads the tiles out).
    let axis = |repeat: BackgroundRepeat, start: f32, len: f32, size: f32, pos: f32| -> (f32, f32) {
        if repeat == BackgroundRepeat::Space {
            let count = (len / size).floor();
            if count >= 2.0 {
                return (start, (len - size) / (count - 1.0));
            }
            return (start + pos, f32::INFINITY);
        }
        (start + pos, size)
    };
    let (ox, step_x) = axis(layer.repeat.0, area.x, area.w, tw, px);
    let (oy, step_y) = axis(layer.repeat.1, area.y, area.h, th, py);
    // A `space` axis with fewer than two copies places one tile.
    let repeat_x = repeat_x && step_x.is_finite();
    let repeat_y = repeat_y && step_y.is_finite();
    let tile = Rect::new(ox, oy, tw, th);
    // The painted region: the clip, limited to the tile on axes that do
    // not repeat.
    let mut fill = clip_rect;
    if !repeat_x {
        fill.x = tile.x;
        fill.w = tile.w;
    }
    if !repeat_y {
        fill.y = tile.y;
        fill.h = tile.h;
    }
    let fill = fill.intersect(&clip_rect);
    if fill.is_empty() {
        return;
    }

    let clipped = has_radii(&clip_radii);
    if clipped {
        list.items.push(DisplayItem::PushClipRounded(clip_rect, clip_radii));
    } else {
        list.items.push(DisplayItem::PushClip(clip_rect));
    }
    let image = match image {
        LayerImage::Fade(_) => match raster_fade(&image, tw, th, images, style) {
            Some(img) => LayerImage::Raster(img, 1.0),
            None => {
                list.items.push(DisplayItem::PopClip);
                return;
            }
        },
        other => other,
    };
    match image {
        LayerImage::Fade(_) => {}
        LayerImage::Raster(img, _) => {
            let spaced = (repeat_x && (step_x - tw).abs() > 0.01) || (repeat_y && (step_y - th).abs() > 0.01);
            if spaced {
                let xs = tile_origins(layer.repeat.0, area.x, area.w, tw, px, fill.x, fill.right());
                let ys = tile_origins(layer.repeat.1, area.y, area.h, th, py, fill.y, fill.bottom());
                if xs.len() * ys.len() <= 4096 {
                    for &y in &ys {
                        for &x in &xs {
                            let t = Rect::new(x, y, tw, th);
                            if t.intersect(&clip_rect).is_empty() {
                                continue;
                            }
                            list.items.push(DisplayItem::Image {
                                rect: t,
                                src: Rect::new(0.0, 0.0, img.width as f32, img.height as f32),
                                image: img.clone(),
                                opacity: 1.0,
                                zoom: style.effective_zoom,
                                pixelated,
                            });
                        }
                    }
                }
            } else if repeat_x || repeat_y {
                list.items.push(DisplayItem::ImageTiled {
                    image: img,
                    area: fill,
                    origin: Point { x: tile.x, y: tile.y },
                    tile: (tw, th),
                    repeat_x,
                    repeat_y,
                    opacity: 1.0,
                    zoom: style.effective_zoom,
                    pixelated,
                });
            } else {
                let shown = tile.intersect(&clip_rect);
                if !shown.is_empty() {
                    let src = Rect::new(
                        (shown.x - tile.x) / tw * img.width as f32,
                        (shown.y - tile.y) / th * img.height as f32,
                        shown.w / tw * img.width as f32,
                        shown.h / th * img.height as f32,
                    );
                    list.items.push(DisplayItem::Image { rect: shown, src, image: img, opacity: 1.0, zoom: style.effective_zoom, pixelated });
                }
            }
        }
        LayerImage::Gradient(g) => {
            if let Some(paint) = gradient_paint(g, tile) {
                // One tile covering the painted region needs no tiling.
                let covers = tile.x <= fill.x + 0.01 && tile.y <= fill.y + 0.01 && tile.right() >= fill.right() - 0.01 && tile.bottom() >= fill.bottom() - 0.01;
                let paint = if covers || !(repeat_x || repeat_y) {
                    paint
                } else {
                    Paint::Tiled {
                        paint: Box::new(paint),
                        origin: Point { x: tile.x, y: tile.y },
                        size: (tw, th),
                        step: (if repeat_x { step_x } else { tw }, if repeat_y { step_y } else { th }),
                        repeat_x,
                        repeat_y,
                    }
                };
                list.items.push(DisplayItem::RectRadii { rect: fill, radii: [(0.0, 0.0); 4], paint });
            }
        }
    }
    list.items.push(DisplayItem::PopClip);
}

/// The paint of a gradient image filling `tile`.
pub(crate) fn gradient_paint(g: &BackgroundImage, tile: Rect) -> Option<Paint> {
    match g {
        BackgroundImage::LinearGradient { direction, stops, repeating, interp } => linear_paint(direction, stops, *repeating, *interp, tile),
        BackgroundImage::RadialGradient { shape, size, position, stops, repeating, interp } => radial_paint(shape, size, *position, stops, *repeating, *interp, tile),
        BackgroundImage::ConicGradient { angle, position, stops, repeating, interp } => conic_paint(*angle, *position, stops, *repeating, *interp, tile),
        BackgroundImage::Solid(c, _) => Some(Paint::Solid(*c)),
        _ => None,
    }
}

/// Visible tile origins for an axis of a spaced background. The other axis
/// may repeat normally, round, or place just one tile. CSS Backgrounds 3 §2.4:
/// fewer than two copies makes `space` use background-position, even when the
/// image is larger than the positioning area. Otherwise position is ignored.
fn tile_origins(
    repeat: BackgroundRepeat,
    start: f32,
    length: f32,
    size: f32,
    position: f32,
    clip_start: f32,
    clip_end: f32,
) -> Vec<f32> {
    if ![start, length, size, position, clip_start, clip_end].iter().all(|v| v.is_finite())
        || size <= 0.0 || clip_end <= clip_start
    {
        return Vec::new();
    }
    let (start, length, size, position, clip_start, clip_end) = (
        start as f64, length as f64, size as f64, position as f64,
        clip_start as f64, clip_end as f64,
    );
    let (anchor, step) = if repeat == BackgroundRepeat::Space {
        let count = (length / size).floor();
        if count < 2.0 {
            return vec![(start + position) as f32];
        }
        (start, (length - size) / (count - 1.0))
    } else if repeat == BackgroundRepeat::NoRepeat {
        return vec![(start + position) as f32];
    } else {
        (start + position, size)
    };
    if !step.is_finite() || step <= 0.0 {
        return Vec::new();
    }
    // Normalize in constant time. Repeated subtraction can stop progressing
    // for large finite CSS offsets, and must not hang display-list creation.
    let mut first = clip_start - (clip_start - anchor).rem_euclid(step);
    if first + size <= clip_start {
        first += step;
    }
    let count = ((clip_end - first) / step).ceil().max(0.0).min(10_000.0) as usize;
    (0..count).map(|index| (first + index as f64 * step) as f32).collect()
}

/// Resolve `background-size` to a tile size (CSS Backgrounds 3 §3.9):
/// the default sizing algorithm with the positioning area as the default
/// object size.
fn tile_size(size: BackgroundSize, natural: (Option<f32>, Option<f32>, Option<f32>), area: Rect) -> (f32, f32) {
    let default = (area.w, area.h);
    match size {
        BackgroundSize::Auto => concrete_size((None, None), natural, default),
        BackgroundSize::Cover | BackgroundSize::Contain => match natural.2 {
            Some(r) => fit_ratio(r, default, matches!(size, BackgroundSize::Cover)),
            None => default,
        },
        BackgroundSize::Explicit(w, h) => {
            let rw = w.resolve(area.w).map(|v| v.max(0.0));
            let rh = h.resolve(area.h).map(|v| v.max(0.0));
            concrete_size((rw, rh), natural, default)
        }
    }
}

/// `background-position` component: percentages position the image so that
/// the same percentage point of the image and the area coincide.
fn bg_position(l: Length, area: f32, tile: f32) -> f32 {
    match l {
        Length::Percent(p) => (area - tile) * p / 100.0,
        Length::Calc(..) | Length::Math(_) => l.resolve_or_zero(area - tile),
        other => other.resolve_or_zero(area),
    }
}

/// A resolved stop with the full-precision color it was written with.
#[derive(Clone, Copy)]
struct WideStop {
    offset: f32,
    color: Color,
    wide: rabbithole_style::Wide,
}

/// Resolve gradient stops to offsets along a line of length `len` (1.0
/// = the end of the gradient line; offsets may lie outside 0..=1) per CSS
/// Images 3 §3.4.3, expanding color interpolation hints (CSS Images 4
/// §3.5.3) into intermediate stops.
pub(crate) fn resolve_stops(stops: &[GradientStop], len: f32) -> Vec<ColorStop> {
    resolve_wide_stops(stops, len, None).into_iter().map(|s| ColorStop { offset: s.offset, color: s.color }).collect()
}

/// [`resolve_stops`] keeping full-precision colors; hint transitions are
/// interpolated in `interp` (sRGB when `None`).
fn resolve_wide_stops(stops: &[GradientStop], len: f32, interp: Option<ColorInterp>) -> Vec<WideStop> {
    if stops.is_empty() {
        return Vec::new();
    }
    let n = stops.len();
    let mut pos: Vec<Option<f32>> = stops
        .iter()
        .map(|s| {
            s.position.map(|p| match p {
                Length::Percent(v) => v / 100.0,
                other => {
                    if len > 0.0 {
                        other.resolve_or_zero(len) / len
                    } else {
                        0.0
                    }
                }
            })
        })
        .collect();
    if pos[0].is_none() {
        pos[0] = Some(0.0);
    }
    if pos[n - 1].is_none() {
        pos[n - 1] = Some(1.0);
    }
    // Positions never decrease.
    let mut max = f32::MIN;
    for p in pos.iter_mut().flatten() {
        if *p < max {
            *p = max;
        }
        max = *p;
    }
    // Evenly distribute runs of unpositioned color stops between the
    // positioned stops around them (hints always have a position).
    let mut i = 0;
    while i < n {
        if pos[i].is_none() {
            let start = i - 1;
            let mut j = i;
            while j < n && pos[j].is_none() {
                j += 1;
            }
            let a = pos[start].unwrap_or(0.0);
            let b = pos[j].unwrap_or(1.0);
            let count = (j - start) as f32;
            for (k, slot) in pos.iter_mut().enumerate().take(j).skip(i) {
                *slot = Some(a + (b - a) * (k - start) as f32 / count);
            }
            i = j;
        } else {
            i += 1;
        }
    }
    let stop = |offset: f32, s: &GradientStop| WideStop { offset, color: s.color, wide: s.wide.unwrap_or_else(|| rabbithole_style::color_to_wide(s.color)) };
    let mut out: Vec<WideStop> = Vec::with_capacity(n);
    for k in 0..n {
        let offset = pos[k].unwrap_or(0.0);
        if !stops[k].hint {
            out.push(stop(offset, &stops[k]));
            continue;
        }
        // A hint between the previous and next color stops: the color
        // at fraction f between them is mix(f ^ (ln 0.5 / ln h)).
        let (Some(prev), Some(next)) = (out.last().copied(), stops.get(k + 1)) else { continue };
        let b = pos[k + 1].unwrap_or(offset);
        let next = stop(b, next);
        let a = prev.offset;
        if b - a <= 1e-6 {
            continue;
        }
        let h = ((offset - a) / (b - a)).clamp(0.0, 1.0);
        if h <= 1e-6 {
            // The transition happens at the first stop.
            out.push(WideStop { offset: a, ..next });
            continue;
        }
        if h >= 1.0 - 1e-6 {
            out.push(WideStop { offset: b, ..prev });
            continue;
        }
        if (h - 0.5).abs() < 1e-4 {
            continue;
        }
        let exp = 0.5f32.ln() / h.ln();
        const SAMPLES: usize = 16;
        for step in 1..SAMPLES {
            let f = step as f32 / SAMPLES as f32;
            let w = f.powf(exp);
            let (color, wide) = match interp {
                Some(m) => {
                    let wide = rabbithole_style::interpolate_wide(prev.wide, next.wide, w, m);
                    (rabbithole_style::wide_to_color(wide), wide)
                }
                None => {
                    let color = rabbithole_gfx::paint::lerp_premul(prev.color, next.color, w);
                    (color, rabbithole_style::color_to_wide(color))
                }
            };
            out.push(WideStop { offset: a + (b - a) * f, color, wide });
        }
    }
    out
}

/// A repeating gradient whose period is zero paints the color of its last
/// stop (CSS Images 4 §3.6 "gradient normalization").
fn degenerate_repeat(stops: &[ColorStop]) -> Option<Paint> {
    let first = stops.first()?.offset;
    let last = stops.last()?;
    (last.offset - first <= 1e-6).then(|| Paint::Solid(last.color))
}

/// Use a uniform density along the gradient line, so splitting a segment
/// at an intermediate stop samples the same offsets.
fn gradient_samples(span: f32) -> usize {
    (span * 256.0).ceil().clamp(4.0, 1024.0) as usize
}

/// Stops for a gradient interpolated in another color space, or between
/// colors outside the sRGB gamut: each segment is sampled from the
/// unclipped colors (the paint interpolates in sRGB between samples).
fn expand_interpolation(stops: &[WideStop], interp: ColorInterp) -> Vec<ColorStop> {
    // A long list of hard stops may need just one color per segment,
    // while a single long segment can need hundreds of samples.
    let count = |w: &[WideStop]| {
        let span = w[1].offset - w[0].offset;
        if span <= 1e-6 || w[0].wide == w[1].wide { 1 } else { gradient_samples(span) }
    };
    let mut out = Vec::with_capacity(stops.len());
    let mut expanded = false;
    // Stop colors are clipped like the samples between them.
    let clip = |s: &WideStop| rabbithole_style::wide_to_color(s.wide);
    out.push(ColorStop { offset: stops[0].offset, color: clip(&stops[0]) });
    for (i, w) in stops.windows(2).enumerate() {
        let (a, b) = (w[0], w[1]);
        let samples = count(w);
        if samples == 1 {
            out.push(ColorStop { offset: b.offset, color: clip(&b) });
            continue;
        }
        // Count the remaining samples once, and only if a segment
        // actually needs interpolation. Hard stops need no second pass.
        if !expanded {
            expanded = true;
            let tail = stops[i + 1..].windows(2).map(count).sum::<usize>();
            out.reserve_exact(samples + tail);
        }
        for k in 1..=samples {
            let f = k as f32 / samples as f32;
            let color = if k == samples { clip(&b) } else { rabbithole_style::wide_to_color(rabbithole_style::interpolate_wide(a.wide, b.wide, f, interp)) };
            out.push(ColorStop { offset: a.offset + (b.offset - a.offset) * f, color });
        }
    }
    out
}

/// Interpolate polar colors and colors with missing components in the
/// requested space. A component missing on one side takes its neighbour's
/// value, so a middle stop can differ between its two adjacent segments.
fn component_stops(stops: &[GradientStop], len: f32, interp: ColorInterp) -> Option<Vec<ColorStop>> {
    use rabbithole_style::color_model::{interpolate, Abs, Space};
    use rabbithole_style::InterpSpace as I;
    if stops.len() < 2 || stops.iter().any(|s| s.hint) {
        return None;
    }
    let space = match interp.space {
        I::Srgb => Space::Srgb,
        I::SrgbLinear => Space::SrgbLinear,
        I::DisplayP3 => Space::DisplayP3,
        I::DisplayP3Linear => Space::DisplayP3Linear,
        I::A98Rgb => Space::A98Rgb,
        I::ProPhotoRgb => Space::ProPhotoRgb,
        I::Rec2020 => Space::Rec2020,
        I::XyzD50 => Space::XyzD50,
        I::Xyz => Space::XyzD65,
        I::Oklab => Space::Oklab,
        I::Lab => Space::Lab,
        I::Hsl => Space::Hsl,
        I::Hwb => Space::Hwb,
        I::Lch => Space::Lch,
        I::Oklch => Space::Oklch,
    };
    // (Legacy sRGB colors miss nothing in an RGB space.)
    let polar = space.hue_index().is_some();
    if !polar && stops.iter().all(|s| s.components.as_ref().is_none_or(|c| c.0.missing == 0)) {
        return None;
    }
    let colors: Vec<Abs> = stops.iter().map(|s| s.components.as_ref().map(|c| c.0).unwrap_or_else(|| Abs::from_gfx(s.color)).convert(space)).collect();
    // Round-tripping a specified hue through linear RGB can turn equal
    // angles into a tiny positive difference. With `longer hue` this
    // reverses the direction of an entire turn. Use the original components
    // for the explicit and the missing-hue cases alike.
    let native_hue = polar && stops.iter().any(|s| s.components.as_ref().is_some_and(|c| c.0.space == space));
    if !native_hue && colors.iter().all(|c| c.missing == 0) {
        return None;
    }
    let offsets: Vec<f32> = resolve_wide_stops(stops, len, Some(interp)).iter().map(|w| w.offset).collect();
    if offsets.len() != colors.len() {
        return None;
    }
    // Missing components may change color on either side of a stop.
    // Allocate both endpoints of each segment, plus its interior samples.
    // The paint already interpolates in sRGB.
    let count = |span| if span <= 1e-6 || space == Space::Srgb { 1 } else { gradient_samples(span) };
    let capacity = offsets.windows(2).map(|w| 1 + count(w[1] - w[0])).sum();
    let mut out = Vec::with_capacity(capacity);
    for k in 0..colors.len() - 1 {
        let (a, b) = (&colors[k], &colors[k + 1]);
        let (oa, ob) = (offsets[k], offsets[k + 1]);
        let samples = count(ob - oa);
        out.push(ColorStop { offset: oa, color: interpolate(a, b, 0.0, interp.hue).to_gfx() });
        for j in 1..=samples {
            let f = j as f32 / samples as f32;
            out.push(ColorStop { offset: oa + (ob - oa) * f, color: interpolate(a, b, f as f64, interp.hue).to_gfx() });
        }
    }
    Some(out)
}

/// Is a full-precision color outside the sRGB gamut?
fn out_of_gamut(w: &rabbithole_style::Wide) -> bool {
    w[..3].iter().any(|v| !(-1e-4..=1.0001).contains(v))
}

/// Stops ready for a paint: at least two, average color for degenerate
/// repeating gradients.
fn prepare_stops(stops: &[GradientStop], len: f32, repeating: bool, interp: ColorInterp) -> Result<Vec<ColorStop>, Paint> {
    let mut resolved = if let Some(r) = component_stops(stops, len, interp) {
        r
    } else if !interp.is_srgb() || stops.iter().any(|s| s.wide.as_ref().is_some_and(out_of_gamut)) {
        let wide = resolve_wide_stops(stops, len, Some(interp));
        if wide.len() > 1 {
            expand_interpolation(&wide, interp)
        } else {
            wide.into_iter().map(|s| ColorStop { offset: s.offset, color: s.color }).collect()
        }
    } else {
        resolve_stops(stops, len)
    };
    if resolved.is_empty() {
        return Err(Paint::Solid(Color::TRANSPARENT));
    }
    if resolved.len() == 1 {
        return Err(Paint::Solid(resolved[0].color));
    }
    if repeating {
        if let Some(p) = degenerate_repeat(&resolved) {
            return Err(p);
        }
    }
    if resolved.iter().any(|s| !s.offset.is_finite()) {
        for s in &mut resolved {
            s.offset = s.offset.clamp(-1e6, 1e6);
        }
    }
    Ok(resolved)
}

/// Angle (radians, 0 = to top, clockwise) of a gradient direction.
pub(crate) fn direction_angle(direction: &GradientDirection, w: f32, h: f32) -> f32 {
    match direction {
        GradientDirection::Angle(a) => *a,
        GradientDirection::Corner(dx, dy) => {
            let (dx, dy) = (*dx as f32, *dy as f32);
            if dx == 0.0 && dy == 0.0 {
                return std::f32::consts::PI;
            }
            if dx == 0.0 || dy == 0.0 {
                (dx).atan2(-dy)
            } else {
                // Corner: the gradient line is perpendicular to the other
                // diagonal (CSS Images 3 §3.1.1).
                (dx * h).atan2(-dy * w)
            }
        }
    }
}

/// Build a linear gradient paint for `tile`.
pub(crate) fn linear_paint(direction: &GradientDirection, stops: &[GradientStop], repeating: bool, interp: ColorInterp, tile: Rect) -> Option<Paint> {
    if stops.is_empty() {
        return None;
    }
    let angle = direction_angle(direction, tile.w, tile.h);
    let (sin, cos) = angle.sin_cos();
    let len = (tile.w * sin).abs() + (tile.h * cos).abs();
    let cx = tile.x + tile.w / 2.0;
    let cy = tile.y + tile.h / 2.0;
    let dx = sin * len / 2.0;
    let dy = -cos * len / 2.0;
    let resolved = match prepare_stops(stops, len, repeating, interp) {
        Ok(r) => r,
        Err(p) => return Some(p),
    };
    Some(Paint::Linear {
        start: Point { x: cx - dx, y: cy - dy },
        end: Point { x: cx + dx, y: cy + dy },
        stops: resolved,
        repeat: repeating,
    })
}

/// Build a radial gradient paint for `tile` (CSS Images 3 §3.2).
pub(crate) fn radial_paint(
    shape: &RadialShape,
    size: &RadialSize,
    position: (Length, Length),
    stops: &[GradientStop],
    repeating: bool,
    interp: ColorInterp,
    tile: Rect,
) -> Option<Paint> {
    if stops.is_empty() {
        return None;
    }
    let cx = tile.x + position.0.resolve_or_zero(tile.w);
    let cy = tile.y + position.1.resolve_or_zero(tile.h);
    let dl = (cx - tile.x).abs();
    let dr = (tile.right() - cx).abs();
    let dt = (cy - tile.y).abs();
    let db = (tile.bottom() - cy).abs();
    let circle = matches!(shape, RadialShape::Circle);
    let (rx, ry) = match size {
        RadialSize::ClosestSide => {
            if circle {
                let r = dl.min(dr).min(dt).min(db);
                (r, r)
            } else {
                (dl.min(dr), dt.min(db))
            }
        }
        RadialSize::FarthestSide => {
            if circle {
                let r = dl.max(dr).max(dt).max(db);
                (r, r)
            } else {
                (dl.max(dr), dt.max(db))
            }
        }
        RadialSize::ClosestCorner | RadialSize::FarthestCorner => {
            let corners = [(dl, dt), (dr, dt), (dl, db), (dr, db)];
            let far = matches!(size, RadialSize::FarthestCorner);
            if circle {
                let d = corners
                    .iter()
                    .map(|(x, y)| (x * x + y * y).sqrt())
                    .fold(if far { f32::MIN } else { f32::MAX }, |a, b| if far { a.max(b) } else { a.min(b) });
                (d, d)
            } else {
                // Same aspect ratio as the corresponding *-side ellipse,
                // passing through the corner.
                let (sx, sy) = if far { (dl.max(dr), dt.max(db)) } else { (dl.min(dr), dt.min(db)) };
                let ratio = if sy > 0.0 { sx / sy } else { 1.0 };
                let (cxr, cyr) = corners
                    .iter()
                    .copied()
                    .map(|(x, y)| ((x * x + (y * ratio) * (y * ratio)).sqrt(), (x, y)))
                    .fold(
                        (if far { f32::MIN } else { f32::MAX }, (0.0, 0.0)),
                        |acc, (d, c)| if (far && d > acc.0) || (!far && d < acc.0) { (d, c) } else { acc },
                    )
                    .1;
                let rx = (cxr * cxr + (cyr * ratio) * (cyr * ratio)).sqrt();
                let ry = if ratio > 0.0 { rx / ratio } else { rx };
                (rx, ry)
            }
        }
        RadialSize::Explicit(a, b) => {
            let rx = a.resolve_or_zero(tile.w);
            let ry = if circle { rx } else { b.resolve_or_zero(tile.h) };
            (rx, ry)
        }
    };
    // A zero-size ending shape (CSS Images 3 §3.2.4): only the last
    // color shows for a plain gradient; a tiny shape approximates the rest.
    if !repeating && (rx <= 0.0 || ry <= 0.0) {
        let resolved = resolve_stops(stops, 0.0);
        return resolved.last().map(|s| Paint::Solid(s.color));
    }
    let rx = rx.max(0.01);
    let ry = ry.max(0.01);
    let resolved = match prepare_stops(stops, rx, repeating, interp) {
        Ok(r) => r,
        Err(p) => return Some(p),
    };
    Some(Paint::Radial {
        center: Point { x: cx, y: cy },
        rx,
        ry,
        stops: resolved,
        repeat: repeating,
    })
}

/// Build a conic gradient paint for `tile` (CSS Images 4 §3.3).
pub(crate) fn conic_paint(angle: f32, position: (Length, Length), stops: &[GradientStop], repeating: bool, interp: ColorInterp, tile: Rect) -> Option<Paint> {
    if stops.is_empty() {
        return None;
    }
    let cx = tile.x + position.0.resolve_or_zero(tile.w);
    let cy = tile.y + position.1.resolve_or_zero(tile.h);
    // Stop positions are fractions of a turn.
    let resolved = match prepare_stops(stops, 1.0, repeating, interp) {
        Ok(r) => r,
        Err(p) => return Some(p),
    };
    Some(Paint::Conic { center: Point { x: cx, y: cy }, angle, stops: resolved, repeat: repeating })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolated_gradients_keep_hard_stops_without_a_large_reservation() {
        let stop = |offset, color| WideStop { offset, color, wide: rabbithole_style::color_to_wide(color) };
        let interp = ColorInterp { space: rabbithole_style::InterpSpace::SrgbLinear, ..Default::default() };
        let mut stops = vec![stop(0.0, Color::BLACK)];
        for i in 0..1024 {
            stops.push(stop(0.5, if i % 2 == 0 { Color::WHITE } else { Color::BLACK }));
        }
        stops.push(stop(1.0, Color::WHITE));
        let samples = expand_interpolation(&stops, interp);
        // Each half of the line contains 128 intervals and each discontinuity
        // must keep its authored stop, even with no distance to the next one.
        assert_eq!(samples.len(), 128 + 1024 + 128);
        assert_eq!(samples[64].color, Color::rgb(188, 188, 188));
        for (sample, expected) in samples[128..128 + 1024].iter().zip(&stops[1..]) {
            assert_eq!(sample.offset, 0.5);
            assert_eq!(sample.color, expected.color);
        }
        assert!(samples.capacity() <= 2 * samples.len());
        let flat = expand_interpolation(&stops[1..=1024], interp);
        assert_eq!(flat.len(), 1024);
        assert!(flat.capacity() <= 2 * flat.len());
    }

    #[test]
    fn powerless_hues_keep_both_sides_of_each_hard_stop() {
        let tokens = rabbithole_css::Tokenizer::tokenize("linear-gradient(in oklch, black 50%, white 50%, black 50%)");
        let ctx = rabbithole_style::values::calc_context();
        let image = rabbithole_style::props::background::parse_gradient(&tokens, Color::BLACK, &ctx).unwrap();
        let BackgroundImage::LinearGradient { stops, interp, .. } = image else { panic!() };
        let samples = component_stops(&stops, 100.0, interp).unwrap();
        assert_eq!(samples.len(), 4);
        assert!(samples.iter().all(|sample| sample.offset == 0.5));
        assert_eq!(samples[0].color, Color::BLACK);
        assert_eq!(samples[1].color, Color::WHITE);
        assert_eq!(samples[2].color, Color::WHITE);
        assert_eq!(samples[3].color, Color::BLACK);
        assert!(samples.capacity() <= 2 * samples.len());
    }

    #[test]
    fn stops_distribute_evenly() {
        let stops = vec![
            GradientStop { color: Color::BLACK, position: None, hint: false, angular: false, wide: None, components: None },
            GradientStop { color: Color::WHITE, position: None, hint: false, angular: false, wide: None, components: None },
            GradientStop { color: Color::BLACK, position: None, hint: false, angular: false, wide: None, components: None },
        ];
        let r = resolve_stops(&stops, 100.0);
        assert_eq!(r.iter().map(|s| s.offset).collect::<Vec<_>>(), vec![0.0, 0.5, 1.0]);
        let stops = vec![
            GradientStop { color: Color::BLACK, position: Some(Length::Px(20.0)), hint: false, angular: false, wide: None, components: None },
            GradientStop { color: Color::WHITE, position: Some(Length::Percent(10.0)), hint: false, angular: false, wide: None, components: None },
        ];
        let r = resolve_stops(&stops, 100.0);
        assert_eq!(r[1].offset, 0.2, "never decreasing");
    }

    #[test]
    fn color_hints_curve_the_transition() {
        let stops = vec![
            GradientStop { color: Color::BLACK, position: None, hint: false, angular: false, wide: None, components: None },
            GradientStop { color: Color::TRANSPARENT, position: Some(Length::Percent(20.0)), hint: true, angular: false, wide: None, components: None },
            GradientStop { color: Color::WHITE, position: None, hint: false, angular: false, wide: None, components: None },
        ];
        let r = resolve_stops(&stops, 100.0);
        // Expanded into intermediate stops; halfway in color at the hint.
        assert!(r.len() > 3);
        let at = |o: f32| r.iter().min_by(|a, b| (a.offset - o).abs().total_cmp(&(b.offset - o).abs())).unwrap().color;
        let mid = at(0.1875).r as i32;
        assert!((100..=140).contains(&mid), "{mid}");
        // A hint at the midpoint is the plain linear transition.
        let stops = vec![stops[0].clone(), GradientStop { position: Some(Length::Percent(50.0)), ..stops[1].clone() }, stops[2].clone()];
        assert_eq!(resolve_stops(&stops, 100.0).len(), 2);
    }

    #[test]
    fn default_sizing_and_ratio_fitting() {
        assert_eq!(concrete_size((Some(10.0), None), (None, None, None), (50.0, 40.0)), (10.0, 40.0));
        assert_eq!(concrete_size((None, None), (None, Some(8.0), Some(2.0)), (50.0, 40.0)), (16.0, 8.0));
        assert_eq!(fit_ratio(2.0, (100.0, 100.0), false), (100.0, 50.0));
        assert_eq!(fit_ratio(2.0, (100.0, 100.0), true), (200.0, 100.0));
        // A zero-sized area: contain shows nothing, cover follows the other axis.
        assert_eq!(fit_ratio(2.0, (100.0, 0.0), false), (0.0, 0.0));
        assert_eq!(fit_ratio(2.0, (100.0, 0.0), true), (100.0, 50.0));
    }

    #[test]
    fn angles() {
        let w = 2.0;
        let h = 1.0;
        assert!((direction_angle(&GradientDirection::Corner(0, -1), w, h)).abs() < 1e-6);
        assert!((direction_angle(&GradientDirection::Corner(1, 0), w, h) - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        let tr = direction_angle(&GradientDirection::Corner(1, -1), w, h);
        assert!((tr - (1.0f32).atan2(2.0)).abs() < 1e-6, "{tr}");
    }

    #[test]
    fn linear_geometry() {
        let tile = Rect::new(0.0, 0.0, 100.0, 50.0);
        let stops = vec![
            GradientStop { color: Color::BLACK, position: None, hint: false, angular: false, wide: None, components: None },
            GradientStop { color: Color::WHITE, position: None, hint: false, angular: false, wide: None, components: None },
        ];
        match linear_paint(&GradientDirection::Angle(std::f32::consts::FRAC_PI_2), &stops, false, ColorInterp::default(), tile).unwrap() {
            Paint::Linear { start, end, .. } => {
                assert!((start.x).abs() < 1e-3 && (end.x - 100.0).abs() < 1e-3, "{start:?} {end:?}");
                assert!((start.y - 25.0).abs() < 1e-3);
            }
            _ => panic!(),
        }
    }

    #[test]
    fn sizes_and_positions() {
        let area = Rect::new(0.0, 0.0, 200.0, 100.0);
        let n = |w: f32, h: f32| (Some(w), Some(h), Some(w / h));
        assert_eq!(tile_size(BackgroundSize::Cover, n(50.0, 50.0), area), (200.0, 200.0));
        assert_eq!(tile_size(BackgroundSize::Contain, n(50.0, 50.0), area), (100.0, 100.0));
        assert_eq!(tile_size(BackgroundSize::Explicit(Length::Px(40.0), Length::Auto), n(50.0, 25.0), area), (40.0, 20.0));
        // Vector images: a natural width only, no ratio.
        assert_eq!(tile_size(BackgroundSize::Auto, (Some(8.0), None, None), area), (8.0, 100.0));
        assert_eq!(tile_size(BackgroundSize::Explicit(Length::Auto, Length::Px(32.0)), (Some(8.0), None, None), area), (8.0, 32.0));
        assert_eq!(tile_size(BackgroundSize::Auto, (None, None, Some(2.0)), Rect::new(0.0, 0.0, 100.0, 100.0)), (100.0, 50.0));
        assert_eq!(tile_size(BackgroundSize::Contain, (None, Some(8.0), None), area), (200.0, 100.0));
        assert_eq!(bg_position(Length::Percent(50.0), 200.0, 50.0), 75.0);
        assert_eq!(bg_position(Length::Px(10.0), 200.0, 50.0), 10.0);
    }
}

#[cfg(test)]
mod space_tiling_tests {
    use super::*;

    #[test]
    fn space_anchors_edges_and_ignores_position_when_two_copies_fit() {
        assert_eq!(tile_origins(BackgroundRepeat::Space, 0., 106., 32., 15., 0., 106.), [0., 37., 74.]);
        assert_eq!(tile_origins(BackgroundRepeat::Space, 35., 65., 30., 99., 0., 135.), [0., 35., 70., 105.]);
    }

    #[test]
    fn space_places_one_positioned_tile_even_when_it_is_oversized() {
        assert_eq!(tile_origins(BackgroundRepeat::Space, 0., 40., 80., -20., 0., 40.), [-20.]);
        assert_eq!(tile_origins(BackgroundRepeat::Space, 0., 100., 60., 30., -30., 130.), [30.]);
        assert_eq!(tile_origins(BackgroundRepeat::NoRepeat, 0., 70., 20., 8., 0., 70.), [8.]);
    }

    #[test]
    fn repeated_cross_axis_normalizes_large_offsets_without_subtraction_loops() {
        assert_eq!(tile_origins(BackgroundRepeat::Repeat, 0., 16., 8., 1e30, 0., 16.), [0., 8.]);
        assert_eq!(tile_origins(BackgroundRepeat::Repeat, 0., 16., 8., -1e30, 0., 16.), [0., 8.]);
    }

    #[test]
    fn tile_enumeration_is_bounded_and_invalid_geometry_emits_nothing() {
        assert_eq!(tile_origins(BackgroundRepeat::Repeat, 0., 100., 0.0001, 0., 0., 100.).len(), 10_000);
        assert!(tile_origins(BackgroundRepeat::Space, 0., 100., 0., 0., 0., 100.).is_empty());
        assert!(tile_origins(BackgroundRepeat::Space, 0., 100., f32::NAN, 0., 0., 100.).is_empty());
        assert!(tile_origins(BackgroundRepeat::Space, 0., 100., 10., 0., 100., 0.).is_empty());
    }
}

#[cfg(test)]
mod shape_cache_tests {
    use super::*;

    #[test]
    fn a_shape_image_is_rasterized_once_per_response_and_size() {
        let image = BackgroundImage::Url("https://a.test/s.png".into());
        let key = format!("{}https://a.test/s.png", crate::MASK_IMAGE_KEY_PREFIX);
        let response = |alpha: u8| Arc::new(Image::new(2, 2, [[0, 0, 0, alpha]; 4].concat()));
        let style = ComputedStyle::initial();
        let at = |all: &HashMap<String, Arc<Image>>, x: f32, w: f32, threshold: f32| shape_image_contours(&image, all, &style, Rect::new(x, 0.0, w, 2.0), threshold);
        let start = shape_rasters();
        let all = HashMap::from([(key.clone(), response(255))]);
        let first = at(&all, 0.0, 2.0, 0.0).expect("a shape");
        assert_eq!(at(&all, 0.0, 2.0, 0.0), Some(first.clone()));
        // Moved, not resized: the same shape, elsewhere.
        assert_eq!(at(&all, 5.0, 2.0, 0.0).expect("a shape")[0][0].x, first[0][0].x + 5.0);
        assert_eq!(shape_rasters(), start + 1);
        at(&all, 0.0, 4.0, 0.0);
        at(&all, 0.0, 2.0, 0.5);
        assert_eq!(shape_rasters(), start + 3);
        // Refused (not in the map), or another response under the same URL.
        assert_eq!(at(&HashMap::new(), 0.0, 2.0, 0.0), None);
        let other = HashMap::from([(key, response(0))]);
        assert_eq!(at(&other, 0.0, 2.0, 0.0), Some(Vec::new()));
        assert_eq!(shape_rasters(), start + 4);
    }
}
