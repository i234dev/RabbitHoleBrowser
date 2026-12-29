//! Rendering of the tree onto a gfx `Canvas`.

use crate::parse::{Built, Gradient, Kind, Node, Spread};
use crate::style::{DominantBaseline, PaintSpec, Props, TextAnchor};
use crate::units::{is_identity, multiply, scale_factor, transform_point, translate, viewbox_transform, Length, ViewBox};
use rabbithole_gfx::{Canvas, Color, ColorStop, FontContext, Paint, PathSeg, Point, Rect};
use std::borrow::Cow;
use std::rc::Rc;

const MAX_USE_DEPTH: usize = 16;
// Markers multiply the definition's cost by the vertex count, and can
// themselves contain marked paths. Bound both depth and aggregate work.
const MAX_MARKER_VISITS: usize = 65_536;

rabbithole_tls::thread_local! {
    /// Nesting of filtered painting (feImage can reach filtered content).
    static FILTER_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Render the element `id` of `tree` (feImage) through `m` into a
/// transparent `w`×`h` buffer.
pub(crate) fn render_element(tree: &Built, fonts: &FontContext, viewport: (f32, f32), id: &str, m: &rabbithole_gfx::Matrix, w: usize, h: usize) -> Option<crate::filter::Pixels> {
    let &target = tree.ids.get(id)?;
    let render = |bg: Color| {
        let mut c = Canvas::new(w as u32, h as u32);
        c.clear(bg);
        c.push_transform(*m);
        {
            let mut p = Painter::new(tree, &mut c, fonts, viewport, rabbithole_gfx::IDENTITY);
            let props = Props::default();
            p.paint_node(target, &props);
        }
        c.data
    };
    let black = render(Color::BLACK);
    let white = render(Color::WHITE);
    Some(crate::filter::css::from_black_white(&black, &white, w, h))
}

/// The content of the `<mask>` `id` for a CSS box of `bbox` size (user
/// units, origin at the box), clipped to the mask region and rendered
/// `scale` pixels per unit into a transparent buffer.
pub(crate) fn render_mask(tree: &Built, fonts: &FontContext, id: &str, bbox: Rect, scale: f32) -> Option<crate::filter::Pixels> {
    let &mask = tree.ids.get(id)?;
    let Kind::Mask { units_bbox, content_bbox, x, y, width, height } = tree.nodes[mask].kind else { return None };
    let frac = |l: Length| match l {
        Length::Px(v) => v,
        Length::Percent(p) => p / 100.0,
    };
    let (x, y, w, h) = (x.unwrap_or(Length::Percent(-10.0)), y.unwrap_or(Length::Percent(-10.0)), width.unwrap_or(Length::Percent(120.0)), height.unwrap_or(Length::Percent(120.0)));
    let region = if units_bbox {
        Rect::new(bbox.x + frac(x) * bbox.w, bbox.y + frac(y) * bbox.h, frac(w) * bbox.w, frac(h) * bbox.h)
    } else {
        Rect::new(x.resolve(bbox.w), y.resolve(bbox.h), w.resolve(bbox.w), h.resolve(bbox.h))
    };
    let (pw, ph) = ((bbox.w * scale).ceil().max(1.0) as usize, (bbox.h * scale).ceil().max(1.0) as usize);
    if pw * ph > 1 << 24 {
        return None;
    }
    let viewport = (bbox.w, bbox.h);
    let render = |bg: Color| {
        let mut c = Canvas::new(pw as u32, ph as u32);
        c.clear(bg);
        c.push_transform([scale, 0.0, 0.0, scale, -bbox.x * scale, -bbox.y * scale]);
        c.push_clip(region);
        if content_bbox {
            c.push_transform([bbox.w, 0.0, 0.0, bbox.h, bbox.x, bbox.y]);
        }
        {
            let host = [scale, 0.0, 0.0, scale, 0.0, 0.0];
            let mut p = Painter::new(tree, &mut c, fonts, viewport, host);
            let props = Props::default().inherit(&tree.nodes[mask].spec, p.diag());
            for &ch in &tree.nodes[mask].children.clone() {
                p.paint_node(ch, &props);
            }
        }
        c.data
    };
    let black = render(Color::BLACK);
    let white = render(Color::WHITE);
    Some(crate::filter::css::from_black_white(&black, &white, pw, ph))
}

/// The coordinate system and bounding box belong to the element
/// providing the paint, not necessarily the shape receiving it.
#[derive(Clone, Copy)]
struct PaintSpace {
    bbox: Rect,
    viewport: (f32, f32),
    transform: rabbithole_gfx::Matrix,
    color: Color,
}

struct Context {
    fill: PaintSpec,
    stroke: PaintSpec,
    space: PaintSpace,
}

pub struct Painter<'a> {
    pub tree: &'a Built,
    pub canvas: &'a mut Canvas,
    pub fonts: &'a FontContext,
    /// Root viewport size (user units) for percentage resolution.
    pub viewport: (f32, f32),
    /// Transform from the outer SVG viewport to the raster surface.
    host: rabbithole_gfx::Matrix,
    use_depth: usize,
    active_markers: Vec<usize>,
    contexts: Vec<Context>,
    marker_budget: usize,
    pub selection: Option<&'a crate::TextSelection<'a>>,
}

impl<'a> Painter<'a> {
    pub fn new(tree: &'a Built, canvas: &'a mut Canvas, fonts: &'a FontContext, viewport: (f32, f32), host: rabbithole_gfx::Matrix) -> Self {
        Painter { tree, canvas, fonts, viewport, host, use_depth: 0, active_markers: Vec::new(), contexts: Vec::new(), marker_budget: MAX_MARKER_VISITS, selection: None }
    }

    fn diag(&self) -> f32 {
        let (w, h) = self.viewport;
        ((w * w + h * h) / 2.0).sqrt()
    }

    /// Paint the root's children (the caller set up the viewport transform).
    pub fn paint_root(&mut self) {
        let root = self.tree.root;
        let props = Props::default().inherit(&self.tree.nodes[root].spec, self.diag());
        let children = self.tree.nodes[root].children.clone();
        for c in children {
            self.paint_node(c, &props);
        }
    }

    fn paint_node(&mut self, idx: usize, parent: &Props) {
        let node = &self.tree.nodes[idx];
        if !self.active_markers.is_empty() {
            let cost = match &node.kind {
                Kind::Shape { path, .. } => path.len(),
                Kind::Text(t) => t.chunks.iter().map(|c| c.text.len()).sum(),
                _ => 1,
            }.max(1);
            let Some(left) = self.marker_budget.checked_sub(cost) else {
                self.marker_budget = 0;
                return;
            };
            self.marker_budget = left;
        }
        if node.spec.display_none {
            return;
        }
        match node.kind {
            // Suppress filters and other effects along with the viewport.
            Kind::Svg { viewbox: Some(vb), .. } if vb.is_empty() => return,
            Kind::Defs | Kind::Marker(_) | Kind::Gradient(_) | Kind::ClipPath { .. } | Kind::Mask { .. } | Kind::Pattern(_) | Kind::Symbol { .. } => return,
            _ => {}
        }
        let props = parent.inherit(&node.spec, self.diag());
        let pushed_transform = !is_identity(&node.transform);
        if pushed_transform {
            self.canvas.push_transform(node.transform);
        }
        let opacity = node.spec.opacity.unwrap_or(1.0);
        let layered = opacity < 1.0;
        if layered {
            let bounds = self.layer_bounds(node, &props);
            self.canvas.begin_layer(bounds);
        }
        let clipped = if let Some(shape) = crate::clip::for_node(self.tree, self.fonts, node, &props, self.viewport) {
            self.canvas.push_clip_shape(&shape);
            true
        } else {
            false
        };

        let mask = node.spec.mask.as_deref().and_then(|id| self.tree.ids.get(id)).copied().filter(|&m| matches!(self.tree.nodes[m].kind, Kind::Mask { .. }));
        match mask {
            Some(m) if FILTER_DEPTH.with(|d| d.get()) <= 6 => {
                FILTER_DEPTH.with(|d| d.set(d.get() + 1));
                self.paint_masked(idx, &props, m);
                FILTER_DEPTH.with(|d| d.set(d.get() - 1));
            }
            _ => self.paint_effects(idx, &props),
        }

        if clipped {
            self.canvas.pop_clip();
        }
        if layered {
            self.canvas.end_layer(opacity);
        }
        if pushed_transform {
            self.canvas.pop_transform();
        }
    }

    /// Paint what the element `idx` itself draws (no transform, opacity,
    /// clip or filter).
    fn paint_content(&mut self, idx: usize, props: &Props) {
        let node: &Node = &self.tree.nodes[idx];
        match &node.kind {
            Kind::Root | Kind::Group => {
                for &c in &node.children {
                    self.paint_node(c, props);
                }
            }
            Kind::Svg { rect, viewbox, par, overflow_visible } => {
                self.paint_viewport(*rect, *viewbox, *par, *overflow_visible, props, &node.children);
            }
            Kind::Shape { path, markable } => {
                if props.visible {
                    let bbox = node.bbox.unwrap_or(Rect::new(0.0, 0.0, 1.0, 1.0));
                    self.paint_shape(path, props, bbox, *markable);
                }
            }
            // Visibility is resolved per span, including overrides in
            // descendants of a hidden text element.
            Kind::Text(text) => {
                let rotation = text.rotation();
                if let Some(m) = rotation { self.canvas.push_transform(m); }
                self.paint_text(text, props);
                if rotation.is_some() { self.canvas.pop_transform(); }
            }
            Kind::Image { image, rect, par } => {
                if props.visible && rect.w > 0.0 && rect.h > 0.0 {
                    // The decoded raster need not have the same aspect
                    // ratio as the source, e.g. after capping one axis.
                    let (iw, ih) = image.natural_size();
                    let dest = if image.no_ratio { *rect } else { fit_image(iw, ih, *rect, *par) };
                    let src = Rect::new(0.0, 0.0, image.width as f32, image.height as f32);
                    if par.slice {
                        self.canvas.push_clip(*rect);
                        self.canvas.draw_image_region(image, src, dest, 1.0);
                        self.canvas.pop_clip();
                    } else {
                        self.canvas.draw_image_region(image, src, dest, 1.0);
                    }
                }
            }
            Kind::Use { href, x, y, width, height, sheet } => {
                if self.tree.context_paint {
                    let bbox = node.bbox.unwrap_or(Rect::new(*x, *y, 0.0, 0.0));
                    self.push_context(props, bbox);
                }
                match sheet {
                    None => self.paint_use(href, *x, *y, *width, *height, props),
                    // The other document's own ids and definitions, with
                    // the properties the reference inherits.
                    Some(sheet) if self.use_depth < MAX_USE_DEPTH => {
                        let mut other = Painter::new(sheet.built(), self.canvas, self.fonts, self.viewport, self.host);
                        other.use_depth = self.use_depth + 1;
                        other.marker_budget = self.marker_budget;
                        other.paint_use(href, *x, *y, *width, *height, props);
                        self.marker_budget = other.marker_budget;
                    }
                    Some(_) => {}
                }
                if self.tree.context_paint { self.contexts.pop(); }
            }
            Kind::Defs | Kind::Marker(_) | Kind::Gradient(_) | Kind::ClipPath { .. } | Kind::Mask { .. } | Kind::Pattern(_) | Kind::Symbol { .. } => {}
        }
    }

    /// `filter`: paint the element offscreen (over black and over white to
    /// recover its alpha), run the filter chain and draw the result.
    /// Device pixels (x0, y0, w, h) covering the user-space `area` (limited
    /// around the canvas) and the matrix from user space to them.
    fn offscreen_geometry(&self, area: Rect) -> Option<(i32, i32, usize, usize, rabbithole_gfx::Matrix)> {
        let t = self.canvas.transform();
        let (cw, ch) = (self.canvas.width as f32, self.canvas.height as f32);
        let dev = crate::units::transform_rect_bounds(&t, area).intersect(&Rect::new(-cw, -ch, 3.0 * cw, 3.0 * ch));
        if dev.w <= 0.0 || dev.h <= 0.0 {
            return None;
        }
        let (x0, y0) = (dev.x.floor() as i32, dev.y.floor() as i32);
        let (w, h) = (((dev.x + dev.w).ceil() as i32 - x0) as usize, ((dev.y + dev.h).ceil() as i32 - y0) as usize);
        if w == 0 || h == 0 || w * h > 1 << 24 {
            return None;
        }
        Some((x0, y0, w, h, multiply(&translate(-(x0 as f32), -(y0 as f32)), &t)))
    }

    /// What `f` paints, rendered through `m` into a transparent `w`×`h`
    /// buffer (over black and over white to recover the alpha).
    fn render_offscreen(&mut self, w: usize, h: usize, (x0, y0): (i32, i32), m: rabbithole_gfx::Matrix, f: &mut dyn FnMut(&mut Self)) -> crate::filter::Pixels {
        let mut render = |bg: Color, me: &mut Self| {
            let mut c = Canvas::new(w as u32, h as u32);
            c.clear(bg);
            // Context paints may be defined outside this offscreen area.
            // Keep their surface origin even for nested masks and filters.
            if !me.contexts.is_empty() {
                let (ox, oy) = me.canvas.origin;
                c.origin = (ox.saturating_add(x0), oy.saturating_add(y0));
            }
            c.push_transform(m);
            std::mem::swap(me.canvas, &mut c);
            f(me);
            std::mem::swap(me.canvas, &mut c);
            c.data
        };
        // Alpha reconstruction requires two identical passes. Split the
        // remaining marker budget equally and charge both passes.
        let allowance = self.marker_budget / 2;
        let spare = self.marker_budget % 2;
        self.marker_budget = allowance;
        let black = render(Color::BLACK, self);
        let remaining = self.marker_budget + spare;
        self.marker_budget = allowance;
        let white = render(Color::WHITE, self);
        self.marker_budget += remaining;
        crate::filter::css::from_black_white(&black, &white, w, h)
    }

    /// Draw premultiplied pixels at device position (x0, y0).
    fn draw_device(&mut self, px: &crate::filter::Pixels, x0: i32, y0: i32) {
        let img = rabbithole_gfx::Image::new(px.w as u32, px.h as u32, crate::filter::css::to_rgba(px));
        let inv = crate::units::invert(&self.canvas.transform());
        if let Some(inv) = inv {
            self.canvas.push_transform(inv);
        }
        let smooth = self.canvas.image_smoothing;
        self.canvas.image_smoothing = false;
        self.canvas.draw_image(&img, Rect::new(x0 as f32, y0 as f32, px.w as f32, px.h as f32), 1.0);
        self.canvas.image_smoothing = smooth;
        if inv.is_some() {
            self.canvas.pop_transform();
        }
    }

    /// The element's painting with its filter applied.
    fn paint_effects(&mut self, idx: usize, props: &Props) {
        match self.tree.nodes[idx].spec.filter.as_deref() {
            Some(items) if !items.is_empty() => {
                let items = items.to_vec();
                self.paint_filtered(idx, &items, props);
            }
            _ => self.paint_content(idx, props),
        }
    }

    /// `mask`: the element's painting scaled by the luminance × alpha of
    /// the `<mask>` content (CSS Masking 1 §7), within the mask region.
    fn paint_masked(&mut self, idx: usize, props: &Props, mask: usize) {
        let tree = self.tree;
        let node = &tree.nodes[idx];
        let Kind::Mask { units_bbox, content_bbox, x, y, width, height } = tree.nodes[mask].kind else { return };
        let bbox = node.bbox.unwrap_or_default();
        let (vw, vh) = self.viewport;
        let frac = |l: Length| match l {
            Length::Px(v) => v,
            Length::Percent(p) => p / 100.0,
        };
        let (x, y, w, h) = (x.unwrap_or(Length::Percent(-10.0)), y.unwrap_or(Length::Percent(-10.0)), width.unwrap_or(Length::Percent(120.0)), height.unwrap_or(Length::Percent(120.0)));
        let region = if units_bbox {
            Rect::new(bbox.x + frac(x) * bbox.w, bbox.y + frac(y) * bbox.h, frac(w) * bbox.w, frac(h) * bbox.h)
        } else {
            Rect::new(x.resolve(vw), y.resolve(vh), w.resolve(vw), h.resolve(vh))
        };
        if region.w <= 0.0 || region.h <= 0.0 || (content_bbox && (bbox.w <= 0.0 || bbox.h <= 0.0)) {
            return;
        }
        let Some((x0, y0, pw, ph, m)) = self.offscreen_geometry(region) else { return };
        let mut content = self.render_offscreen(pw, ph, (x0, y0), m, &mut |me: &mut Self| me.paint_effects(idx, props));
        let mprops = Props::default().inherit(&tree.nodes[mask].spec, self.diag());
        let children = tree.nodes[mask].children.clone();
        let cm = if content_bbox { [bbox.w, 0.0, 0.0, bbox.h, bbox.x, bbox.y] } else { rabbithole_gfx::IDENTITY };
        let lum = self.render_offscreen(pw, ph, (x0, y0), multiply(&m, &cm), &mut |me: &mut Self| {
            for &c in &children {
                me.paint_node(c, &mprops);
            }
        });
        let keep = crate::units::transform_rect_bounds(&m, region);
        let (kx0, ky0, kx1, ky1) = (keep.x.round() as i32, keep.y.round() as i32, (keep.x + keep.w).round() as i32, (keep.y + keep.h).round() as i32);
        for yy in 0..ph {
            for xx in 0..pw {
                let i = yy * pw + xx;
                let inside = (xx as i32) >= kx0 && (xx as i32) < kx1 && (yy as i32) >= ky0 && (yy as i32) < ky1;
                let l = lum.px[i];
                // Premultiplied luminance = luminance × alpha.
                let f = if inside { (0.2125 * l[0] + 0.7154 * l[1] + 0.0721 * l[2]).clamp(0.0, 1.0) } else { 0.0 };
                for v in content.px[i].iter_mut() {
                    *v *= f;
                }
            }
        }
        self.draw_device(&content, x0, y0);
    }

    fn paint_filtered(&mut self, idx: usize, items: &[crate::filter::FilterItem], props: &Props) {
        use crate::filter::{FilterEnv, FilterItem};
        let tree = self.tree;
        let node = &tree.nodes[idx];
        // A missing `url()` target: the filter is ignored. Deep nesting
        // (feImage cycles) paints unfiltered.
        let missing = items.iter().any(|i| matches!(i, FilterItem::Url(id) if !tree.filters.contains_key(id.key())));
        let depth = FILTER_DEPTH.with(|d| d.get());
        if missing || depth > 6 {
            self.paint_content(idx, props);
            return;
        }
        let bbox = node.bbox.unwrap_or_default();
        let defs = |id: &str| tree.filters.get(id).cloned();
        let scale = scale_factor(&self.canvas.transform());
        let painted = self.layer_bounds(node, props);
        let area = crate::filter::chain_bounds(items, &defs, bbox, painted, self.viewport);
        let Some((x0, y0, w, h, m)) = self.offscreen_geometry(area) else { return };
        FILTER_DEPTH.with(|d| d.set(depth + 1));
        let src = self.render_offscreen(w, h, (x0, y0), m, &mut |me: &mut Self| me.paint_content(idx, props));
        let (fonts, viewport) = (self.fonts, self.viewport);
        let element = |id: &str, m: &rabbithole_gfx::Matrix, w: usize, h: usize| render_element(tree, fonts, viewport, id, m, w, h);
        let env = FilterEnv { m, bbox, viewport: self.viewport, element: Some(&element), fonts: Some(fonts) };
        let out = crate::filter::apply_chain(items, &defs, src, &env, scale);
        FILTER_DEPTH.with(|d| d.set(depth));
        let Some(out) = out else { return };
        self.draw_device(&out, x0, y0);
    }

    fn marker_unit(&self, marker: &crate::marker::Marker, props: &Props, transform: &rabbithole_gfx::Matrix) -> Option<f32> {
        if !marker.stroke_units { return Some(1.0); }
        let mut unit = props.stroke_width;
        if props.non_scaling_stroke {
            let inv = crate::units::invert(&self.host)?;
            unit /= scale_factor(&multiply(&inv, transform));
        }
        (unit > 0.0 && unit.is_finite()).then_some(unit)
    }

    /// The geometry box excludes marker decorations, but the offscreen
    /// layer for a shape or group must include them. Only visit a marked
    /// tree when preparing a layer, without allocating per-node bounds.
    fn marker_outset(&self, node: &Node, props: &Props, m: rabbithole_gfx::Matrix, depth: usize, work: &mut usize) -> f32 {
        if *work == 0 || depth > 64 { return 0.0; }
        *work -= 1;
        let children = match &node.kind {
            Kind::Shape { markable: true, .. } => {
                let Some(refs) = &props.markers else { return 0.0 };
                let transform = multiply(&self.canvas.surface_transform(), &m);
                let scale = m[0].hypot(m[2]).max(m[1].hypot(m[3]));
                return refs.iter().flatten().filter_map(|id| {
                    let &idx = self.tree.ids.get(id.as_ref())?;
                    let Kind::Marker(marker) = &self.tree.nodes[idx].kind else { return None };
                    Some(marker.radius * scale * self.marker_unit(marker, props, &transform)?)
                }).fold(0.0, f32::max);
            }
            Kind::Root | Kind::Group | Kind::Svg { .. } | Kind::Symbol { .. } => node.children.as_slice(),
            Kind::Use { sheet: Some(_), .. } => return 0.0,
            Kind::Use { href, .. } => {
                let Some(target) = self.tree.ids.get(href) else { return 0.0 };
                std::slice::from_ref(target)
            }
            _ => return 0.0,
        };
        let mut outset = 0.0f32;
        for &idx in children {
            if *work == 0 { break; }
            let child = &self.tree.nodes[idx];
            let props = props.inherit(&child.spec, self.diag());
            outset = outset.max(self.marker_outset(child, &props, multiply(&m, &child.transform), depth + 1, work));
        }
        outset
    }

    fn layer_bounds(&self, node: &Node, props: &Props) -> Rect {
        if let Kind::Text(t) = &node.kind {
            // The parse-time estimate has neither the inherited font size
            // nor shaped advances. Use the same extents for text and spans.
            return t.physical_bounds(self.text_bounds(Some(t), &layout_text(self.fonts, t, props, self.diag()), None));
        }
        match node.bbox {
            Some(b) => {
                let mut pad = props.stroke_width.max(1.0) * 2.0;
                if self.tree.has_markers {
                    let mut work = MAX_MARKER_VISITS;
                    pad = pad.max(self.marker_outset(node, props, rabbithole_gfx::IDENTITY, 0, &mut work));
                }
                pad += 2.0;
                Rect::new(b.x - pad, b.y - pad, b.w + 2.0 * pad, b.h + 2.0 * pad)
            }
            None => {
                let (w, h) = self.viewport;
                Rect::new(-w, -h, w * 3.0, h * 3.0)
            }
        }
    }

    fn paint_viewport(&mut self, rect: Rect, viewbox: Option<ViewBox>, par: crate::units::AspectRatio, overflow_visible: bool, props: &Props, children: &[usize]) {
        if rect.w <= 0.0 || rect.h <= 0.0 || viewbox.is_some_and(ViewBox::is_empty) {
            return;
        }
        if !overflow_visible {
            self.canvas.push_clip(rect);
        }
        let m = match viewbox {
            Some(vb) => viewbox_transform(vb, rect, par),
            None => translate(rect.x, rect.y),
        };
        self.canvas.push_transform(m);
        let saved = self.viewport;
        self.viewport = match viewbox {
            Some(vb) => (vb.w, vb.h),
            None => (rect.w, rect.h),
        };
        for &c in children {
            self.paint_node(c, props);
        }
        self.viewport = saved;
        self.canvas.pop_transform();
        if !overflow_visible {
            self.canvas.pop_clip();
        }
    }

    fn paint_use(&mut self, href: &str, x: f32, y: f32, width: Option<f32>, height: Option<f32>, props: &Props) {
        if self.use_depth >= MAX_USE_DEPTH {
            return;
        }
        let Some(&target) = self.tree.ids.get(href) else { return };
        self.use_depth += 1;
        let moved = x != 0.0 || y != 0.0;
        if moved {
            self.canvas.push_transform(translate(x, y));
        }
        let tnode = &self.tree.nodes[target];
        match &tnode.kind {
            Kind::Symbol { viewbox, par, width: sw, height: sh, overflow_visible } => {
                let (vw, vh) = self.viewport;
                let w = width.or(*sw).unwrap_or(vw);
                let h = height.or(*sh).unwrap_or(vh);
                let tprops = props.inherit(&tnode.spec, self.diag());
                let children = tnode.children.clone();
                let (viewbox, par, ov) = (*viewbox, *par, *overflow_visible);
                if !tnode.spec.display_none {
                    self.paint_viewport(Rect::new(0.0, 0.0, w, h), viewbox, par, ov, &tprops, &children);
                }
            }
            Kind::Svg { rect, viewbox, par, overflow_visible } => {
                let w = width.unwrap_or(rect.w);
                let h = height.unwrap_or(rect.h);
                let tprops = props.inherit(&tnode.spec, self.diag());
                let children = tnode.children.clone();
                let (viewbox, par, ov) = (*viewbox, *par, *overflow_visible);
                if !tnode.spec.display_none {
                    self.paint_viewport(Rect::new(rect.x, rect.y, w, h), viewbox, par, ov, &tprops, &children);
                }
            }
            _ => {
                self.paint_node(target, props);
            }
        }
        if moved {
            self.canvas.pop_transform();
        }
        self.use_depth -= 1;
    }

    /// A singular transform makes the referenced paint server unavailable.
    /// Test the resolved matrix after template inheritance, before any
    /// constant-color fast path. Even a very small nonzero scale is valid.
    fn paint_server(&self, id: &str) -> Option<usize> {
        let &idx = self.tree.ids.get(id)?;
        let node = &self.tree.nodes[idx];
        let (transform, empty, template) = match &node.kind {
            Kind::Gradient(g) => (g.transform, g.stops.is_empty(), g.href.as_deref()),
            Kind::Pattern(p) => (p.transform, node.children.is_empty(), p.href.as_deref()),
            _ => return None,
        };
        // A missing template defeats an otherwise empty reference. A
        // definition with its own stops or tile can still paint normally.
        if empty && template.is_some_and(|id| !self.tree.ids.contains_key(id)) {
            return None;
        }
        if let Some(m) = transform {
            let [a, b, c, d, _, _] = m.map(f64::from);
            if !m.iter().all(|v| v.is_finite()) || a * d == b * c {
                return None;
            }
        }
        Some(idx)
    }

    /// The `<pattern>` a paint refers to, if any.
    fn pattern_of(&self, spec: &PaintSpec) -> Option<usize> {
        let PaintSpec::Url(url) = spec else { return None };
        let idx = self.paint_server(&url.id)?;
        matches!(self.tree.nodes[idx].kind, Kind::Pattern(_)).then_some(idx)
    }

    /// Fill the current clip with the tiles of pattern `idx` for a shape
    /// with bounding box `bbox` (SVG 1.1 §13.3).
    fn paint_pattern(&mut self, idx: usize, bbox: Rect, coverage: Rect, opacity: f32) {
        let Kind::Pattern(pat) = &self.tree.nodes[idx].kind else { return };
        if self.use_depth >= MAX_USE_DEPTH || pat.viewbox.is_some_and(ViewBox::is_empty) {
            return;
        }
        let units_bbox = pat.units_bbox.unwrap_or(true);
        let (vw, vh) = self.viewport;
        // In bbox units a bare number is a fraction of the box.
        let res = |l: Option<Length>, origin: f32, size: f32, reference: f32| -> f32 {
            match (l, units_bbox) {
                (None, true) => origin,
                (None, false) => 0.0,
                (Some(Length::Px(v)), true) => origin + v * size,
                (Some(Length::Percent(p)), true) => origin + p / 100.0 * size,
                (Some(l), false) => l.resolve(reference),
            }
        };
        let len = |l: Option<Length>, size: f32, reference: f32| -> f32 {
            match (l, units_bbox) {
                (None, _) => 0.0,
                (Some(Length::Px(v)), true) => v * size,
                (Some(Length::Percent(p)), true) => p / 100.0 * size,
                (Some(l), false) => l.resolve(reference),
            }
        };
        let tx = res(pat.x, bbox.x, bbox.w, vw);
        let ty = res(pat.y, bbox.y, bbox.h, vh);
        let tw = len(pat.width, bbox.w, vw);
        let th = len(pat.height, bbox.h, vh);
        if tw <= 0.0 || th <= 0.0 || !tw.is_finite() || !th.is_finite() {
            return;
        }
        let content = match pat.viewbox {
            Some(vb) => viewbox_transform(vb, Rect::new(0.0, 0.0, tw, th), pat.par.unwrap_or_default()),
            _ if pat.content_bbox.unwrap_or(false) => [bbox.w, 0.0, 0.0, bbox.h, 0.0, 0.0],
            _ => rabbithole_gfx::IDENTITY,
        };
        let pt = pat.transform.unwrap_or(rabbithole_gfx::IDENTITY);
        // The tiles covering the shape's box, in pattern space.
        let Some(inv) = crate::units::invert(&pt) else { return };
        let area = crate::units::transform_rect_bounds(&inv, coverage);
        let (i0, i1) = (((area.x - tx) / tw).floor() as i64, ((area.x + area.w - tx) / tw).ceil() as i64);
        let (j0, j1) = (((area.y - ty) / th).floor() as i64, ((area.y + area.h - ty) / th).ceil() as i64);
        if i1 <= i0 || j1 <= j0 || i1.saturating_sub(i0).saturating_mul(j1.saturating_sub(j0)) > 4096 {
            return;
        }
        let layered = opacity < 1.0;
        if layered {
            self.canvas.begin_layer(coverage);
        }
        let props = Props::default().inherit(&self.tree.nodes[idx].spec, self.diag());
        let children = &self.tree.nodes[idx].children;
        self.use_depth += 1;
        self.canvas.push_transform(pt);
        for j in j0..j1 {
            for i in i0..i1 {
                let (ox, oy) = (tx + i as f32 * tw, ty + j as f32 * th);
                self.canvas.push_transform(translate(ox, oy));
                self.canvas.push_clip(Rect::new(0.0, 0.0, tw, th));
                self.canvas.push_transform(content);
                for &c in children {
                    self.paint_node(c, &props);
                }
                self.canvas.pop_transform();
                self.canvas.pop_clip();
                self.canvas.pop_transform();
            }
        }
        self.canvas.pop_transform();
        self.use_depth -= 1;
        if layered {
            self.canvas.end_layer(opacity);
        }
    }

    fn space(&self, props: &Props, bbox: Rect) -> PaintSpace {
        PaintSpace { bbox, viewport: self.viewport, transform: self.canvas.surface_transform(), color: props.color }
    }

    fn push_context(&mut self, props: &Props, bbox: Rect) {
        self.contexts.push(Context { fill: props.fill.clone(), stroke: props.stroke.clone(), space: self.space(props, bbox) });
    }

    /// Nested markers and use instances may themselves refer to an
    /// enclosing context. Walk only those ancestors referenced by spec.
    fn source<'b>(&'b self, mut spec: &'b PaintSpec, mut space: PaintSpace) -> (&'b PaintSpec, PaintSpace) {
        for context in self.contexts.iter().rev() {
            spec = match spec {
                PaintSpec::ContextFill => &context.fill,
                PaintSpec::ContextStroke => &context.stroke,
                _ => break,
            };
            // The context supplies the paint server and its coordinate
            // system. currentColor still resolves on the receiving shape.
            space = PaintSpace { color: space.color, ..context.space };
        }
        (spec, space)
    }

    fn paint_shape(&mut self, path: &[PathSeg], props: &Props, bbox: Rect, markable: bool) {
        let local = self.space(props, bbox);
        let fill = |p: &mut Self| {
            // A line has no interior, but its fill can still supply a marker.
            if matches!(path, [PathSeg::MoveTo(_), PathSeg::LineTo(_)]) { return; }
            let (spec, space) = p.source(&props.fill, local);
            if let Some(idx) = p.pattern_of(spec) {
                let changed = space.transform != local.transform;
                let transform = if changed {
                    let Some(inv) = crate::units::invert(&local.transform) else { return };
                    multiply(&inv, &space.transform)
                } else {
                    rabbithole_gfx::IDENTITY
                };
                // Pattern units belong to the context. Tile across the
                // receiving geometry, including any parts outside its box.
                let coverage = if changed {
                    let Some(inv) = crate::units::invert(&transform) else { return };
                    crate::units::transform_rect_bounds(&inv, bbox)
                } else {
                    bbox
                };
                p.canvas.push_clip_path(path, props.fill_rule);
                if changed { p.canvas.push_transform(transform); }
                p.viewport = space.viewport;
                p.paint_pattern(idx, space.bbox, coverage, props.fill_opacity);
                p.viewport = local.viewport;
                if changed { p.canvas.pop_transform(); }
                p.canvas.pop_clip();
            } else if let Some(paint) = p.make_paint(spec, props.fill_opacity, space) {
                p.canvas.fill_path_with_paint_transform(path, props.fill_rule, &paint, &space.transform);
            }
        };
        let stroke = |p: &mut Self| {
            if props.stroke_width > 0.0 {
                let (spec, space) = p.source(&props.stroke, local);
                if let Some(paint) = p.make_paint(spec, props.stroke_opacity, space) {
                    p.paint_stroke(path, props, &paint, &space.transform, props.stroke_width);
                }
            }
        };
        let markers = |p: &mut Self, slot| {
            if markable && props.marker_order == slot {
                if let Some(refs) = &props.markers {
                    if p.tree.context_paint { p.push_context(props, bbox); }
                    p.paint_markers(path, props, refs);
                    if p.tree.context_paint { p.contexts.pop(); }
                }
            }
        };
        markers(self, 0);
        if props.paint_order_stroke_first { stroke(self); } else { fill(self); }
        markers(self, 1);
        if props.paint_order_stroke_first { fill(self); } else { stroke(self); }
        markers(self, 2);
    }

    fn paint_markers(&mut self, path: &[PathSeg], props: &Props, refs: &crate::marker::Refs) {
        if self.use_depth >= MAX_USE_DEPTH || self.marker_budget == 0 { return; }
        let tree = self.tree;
        let targets = refs.each_ref().map(|id| {
            let &idx = tree.ids.get(id.as_deref()?)?;
            let node = &tree.nodes[idx];
            let Kind::Marker(marker) = &node.kind else { return None };
            if self.active_markers.contains(&idx) { return None; }
            let unit = self.marker_unit(marker, props, &self.canvas.surface_transform())?;
            Some((idx, node, marker, unit))
        });
        if targets.iter().all(Option::is_none) { return; }
        self.use_depth += 1;
        crate::marker::positions(path, |slot, point, angle| {
            if let Some((idx, node, marker, unit)) = targets[slot] {
                self.marker_budget -= 1;
                self.active_markers.push(idx);
                self.canvas.push_transform(marker.placement(slot == 0, point, angle, unit));
                if let Some(rect) = &marker.clip {
                    self.canvas.push_clip_path(rect, rabbithole_gfx::FillRule::NonZero);
                }
                self.paint_viewport(marker.viewport, marker.viewbox, marker.par, true, &marker.props, &node.children);
                if marker.clip.is_some() { self.canvas.pop_clip(); }
                self.canvas.pop_transform();
                self.active_markers.pop();
            }
            self.marker_budget != 0
        });
        self.use_depth -= 1;
    }

    fn paint_stroke(&mut self, path: &[PathSeg], props: &Props, paint: &Paint, transform: &rabbithole_gfx::Matrix, width: f32) {
        let mut style = props.stroke_style(self.diag());
        style.width = width;
        if props.non_scaling_stroke {
            let Some(inv) = crate::units::invert(&self.host) else { return };
            let to_host = multiply(&inv, &self.canvas.surface_transform());
            if crate::units::invert(&to_host).is_none() { return; }
            self.canvas.stroke_path_with_paint_transform(path, &style, paint, &to_host, &self.host, transform);
        } else {
            self.canvas.stroke_path_with_paint_transform(path, &style, paint, &rabbithole_gfx::IDENTITY, &self.canvas.surface_transform(), transform);
        }
    }

    fn make_paint(&self, spec: &PaintSpec, opacity: f32, space: PaintSpace) -> Option<Paint> {
        match spec {
            PaintSpec::Url(url) => {
                if let Some(idx) = self.paint_server(&url.id) {
                    match &self.tree.nodes[idx].kind {
                        Kind::Gradient(g) => return self.gradient_paint(g, opacity, space),
                        // Pattern strokes are not supported: no paint.
                        Kind::Pattern(_) => return None,
                        _ => {}
                    }
                }
                url.fallback(space.color).map(|c| Paint::Solid(c.scale_alpha(opacity)))
            }
            _ => spec.resolve_color(space.color).map(|c| Paint::Solid(c.scale_alpha(opacity))),
        }
    }

    fn gradient_paint(&self, g: &Gradient, opacity: f32, space: PaintSpace) -> Option<Paint> {
        let bbox = space.bbox;
        if g.stops.is_empty() {
            return None;
        }
        let mut stops: Vec<ColorStop> = g.stops.iter().map(|s| ColorStop { offset: s.offset, color: s.color.scale_alpha(opacity) }).collect();
        if stops.len() == 1 {
            return Some(Paint::Solid(stops[0].color));
        }
        // SVG offsets lie in 0..=1 and the gradient vector is the whole
        // period: pad the ends so the painted domain is exactly 0..=1.
        for s in &mut stops {
            s.offset = s.offset.clamp(0.0, 1.0);
        }
        if stops[0].offset > 0.0 {
            stops.insert(0, ColorStop { offset: 0.0, color: stops[0].color });
        }
        if let Some(&last) = stops.last().filter(|s| s.offset < 1.0) {
            stops.push(ColorStop { offset: 1.0, color: last.color });
        }
        let units_bbox = g.units_bbox.unwrap_or(true);
        let gt = g.transform.unwrap_or(rabbithole_gfx::IDENTITY);
        // Coordinates: in bbox units a bare number is a fraction, a percent is a percent.
        let resolve = |l: Option<Length>, default: f32, reference: f32| -> f32 {
            match l {
                None => {
                    if units_bbox {
                        default
                    } else {
                        default * reference
                    }
                }
                Some(Length::Px(v)) => v,
                Some(Length::Percent(p)) => {
                    if units_bbox {
                        p / 100.0
                    } else {
                        reference * p / 100.0
                    }
                }
            }
        };
        let (vw, vh) = space.viewport;
        // Map a gradient-space point to user space.
        let to_user = |x: f32, y: f32| -> Point {
            let p = transform_point(&gt, Point { x, y });
            if units_bbox {
                Point { x: bbox.x + p.x * bbox.w, y: bbox.y + p.y * bbox.h }
            } else {
                p
            }
        };
        let spread = g.spread.unwrap_or(Spread::Pad);
        let repeat = spread != Spread::Pad;
        if g.linear {
            let x1 = resolve(g.x1, 0.0, vw);
            let y1 = resolve(g.y1, 0.0, vh);
            let x2 = resolve(g.x2, 1.0, vw);
            let y2 = resolve(g.y2, 0.0, vh);
            let mut start = to_user(x1, y1);
            let mut end = to_user(x2, y2);
            if spread == Spread::Reflect {
                // Mirror the stops over a doubled vector.
                end = Point { x: start.x + 2.0 * (end.x - start.x), y: start.y + 2.0 * (end.y - start.y) };
                stops = reflect_stops(&stops);
            }
            if (start.x - end.x).abs() < 1e-6 && (start.y - end.y).abs() < 1e-6 {
                // Degenerate: last stop color.
                return Some(Paint::Solid(stops.last().unwrap().color));
            }
            if start.x.is_nan() || end.x.is_nan() {
                start = Point { x: bbox.x, y: bbox.y };
                end = Point { x: bbox.right(), y: bbox.y };
            }
            Some(Paint::Linear { start, end, stops, repeat })
        } else {
            let cx = resolve(g.cx, 0.5, vw);
            let cy = resolve(g.cy, 0.5, vh);
            let diagonal = ((vw * vw + vh * vh) / 2.0).sqrt();
            let mut r = resolve(g.r, 0.5, diagonal);
            let mut fr = resolve(g.fr, 0.0, diagonal);
            // The radial shader measures distance from a single center.
            // Keep the existing centered approximation for offset foci.
            if g.fx.is_some_and(|x| resolve(Some(x), 0.0, vw) != cx)
                || g.fy.is_some_and(|y| resolve(Some(y), 0.0, vh) != cy)
            {
                fr = 0.0;
            }
            if r <= 0.0 || fr == r {
                return Some(Paint::Solid(stops.last().unwrap().color));
            }
            if fr > r {
                std::mem::swap(&mut fr, &mut r);
                stops.reverse();
                for stop in &mut stops { stop.offset = 1.0 - stop.offset; }
            }
            if spread == Spread::Reflect {
                r += r - fr;
                stops = reflect_stops(&stops);
            }
            // The stop domain is the annulus. Its inner edge pads with
            // the first color or starts the repeat/reflect period.
            if fr > 0.0 {
                let start = fr / r;
                for stop in &mut stops {
                    stop.offset = start + (1.0 - start) * stop.offset;
                }
            }
            let center = to_user(cx, cy);
            let s = scale_factor(&gt);
            let (rx, ry) = if units_bbox { (r * bbox.w * s, r * bbox.h * s) } else { (r * s, r * s) };
            if rx <= 0.0 || ry <= 0.0 {
                return Some(Paint::Solid(stops.last().unwrap().color));
            }
            Some(Paint::Radial { center, rx, ry, stops, repeat })
        }
    }

    fn text_stroke_width(&self, p: &Props, ink: Option<&crate::SelectedText>) -> f32 {
        ink.and_then(|s| s.stroke_width).map_or(p.stroke_width, |w| w.resolve_or_zero(self.diag()).max(0.0))
    }

    /// Include glyph overhangs and the outer side of stroked text. An
    /// unscaled stroke has its width in host units, not scaled font units.
    fn text_bounds(&self, text: Option<&crate::text::TextNode>, runs: &[TextRun],
        ink: Option<&crate::SelectedText>) -> Rect
    {
        let mut host_radius = None;
        runs.iter().filter(|r| r.style.props.visible && !r.text.is_empty()).filter_map(|r| {
            let p = &r.style.props;
            let size = p.font_size.max(1.0);
            let mut pad = size;
            let selected = ink.or_else(|| self.selection?.sources.get(&text?.chunks[r.chunk].source));
            // One layer can contain ordinary and selected glyphs.
            let width = p.stroke_width.max(self.text_stroke_width(p, selected));
            if (p.stroke != PaintSpec::None || selected.is_some()) && width > 0.0 {
                let mut stroke = width * p.stroke_miterlimit.max(2.0) / 2.0;
                if p.non_scaling_stroke {
                    stroke *= *host_radius.get_or_insert_with(|| {
                        let Some(inv) = crate::units::invert(&self.canvas.surface_transform()) else { return 1.0 };
                        let m = multiply(&inv, &self.host);
                        m[0].hypot(m[2]).max(m[1].hypot(m[3]))
                    });
                }
                pad += stroke;
            }
            let pad_x = pad * r.scale_x.max(1.0);
            if let Some(path) = text.and_then(|t| t.path(r.chunk)) {
                return path.bounds(pad_x + size + r.y.abs());
            }
            Some(Rect::new(r.x - pad_x + r.extra.min(0.0), r.y - size - pad,
                r.width + r.extra.abs() + 2.0 * pad_x, size + 2.0 * pad))
        }).reduce(|a, b| a.union(&b)).unwrap_or(Rect::new(0.0, 0.0, 0.0, 0.0))
    }

    fn paint_text(&mut self, text: &crate::text::TextNode, base: &Props) {
        let runs = layout_text(self.fonts, text, base, self.diag());
        let selection = self.selection.filter(|_| self.use_depth == 0 && self.active_markers.is_empty());
        // Usually no boundary falls inside this text. Only align the
        // chunks of a source when a selection actually divides it.
        let mut partial = Vec::new();
        if let Some(selected) = selection {
            let mut first = 0;
            for group in text.chunks.chunk_by(|a, b| a.source == b.source) {
                let source = group[0].source;
                if let Some(range) = selected.sources.get(&source).and_then(|s| s.range) {
                    let shown: Vec<&str> = runs[first..first + group.len()].iter().map(|r| r.text.as_ref()).collect();
                    partial.push((first, (selected.offsets)(source, &shown, range)));
                }
                first += group.len();
            }
        }
        let draw = |painter: &mut Self, run: &TextRun| {
            let ink = selection.and_then(|s| s.sources.get(&text.chunks[run.chunk].source));
            let range = ink.and_then(|_| partial.iter().find_map(|(first, offsets)| {
                offsets.get(run.chunk.checked_sub(*first)?)?.as_ref()
            }));
            let path = text.path(run.chunk);
            if let Some(path) = path {
                if let Some(m) = path.translation(run.x, run.x + run.advance()).filter(|_| run.gap == 0.0) {
                    painter.canvas.push_transform(m);
                } else {
                    if !run.style.props.visible || run.scale_x == 0.0 { return; }
                    crate::measure::on_path(painter.fonts, run, path, |indices, m, glyphs| {
                        let ink = ink.filter(|s| s.range.is_none() ||
                            range.is_some_and(|r| indices.end > r.start && indices.start < r.end));
                        painter.canvas.push_transform(m);
                        painter.paint_text_part(run, ink, Some(glyphs));
                        painter.canvas.pop_transform();
                    });
                    return;
                }
            }
            if let Some(ink) = ink { painter.paint_selected_run(run, ink, range); }
            else { painter.paint_text_run(run, None); }
            if path.is_some() { painter.canvas.pop_transform(); }
        };
        if text.groups.is_empty() {
            for run in &runs { draw(self, run); }
            return;
        }
        // Keep the combined temporary storage of nested spans bounded
        // even at large zoom. A group saves at most the current clip,
        // so paint tall groups in disjoint bands of whole device pixels.
        const MAX_SAVED_PIXELS: usize = 1024 * 1024;
        let mut active: Vec<&crate::text::OpacityGroup> = Vec::new();
        let mut depth = 1;
        for g in &text.groups {
            while active.last().is_some_and(|p| p.end <= g.start) { active.pop(); }
            active.push(g);
            depth = depth.max(active.len());
        }
        let mut paint = |painter: &mut Self| {
            active.clear();
            let mut groups = text.groups.iter().peekable();
            for run in &runs {
                while let Some(group) = groups.next_if(|g| g.start == run.chunk) {
                    painter.canvas.begin_layer(painter.text_bounds(Some(text), &runs[group.start..group.end], None));
                    active.push(group);
                }
                draw(painter, run);
                while active.last().is_some_and(|g| g.end == run.chunk + 1) {
                    painter.canvas.end_layer(active.pop().unwrap().opacity);
                }
            }
        };
        let clip = self.canvas.clip();
        if clip.is_empty() { return; }
        let width = (clip.right().ceil() - clip.x.floor()) as usize;
        let rows = (MAX_SAVED_PIXELS / depth / width.max(1)).max(1);
        let y0 = clip.y.floor() as usize;
        let y1 = clip.bottom().ceil() as usize;
        if y1 - y0 <= rows { return paint(self); }
        let (ox, oy) = self.canvas.origin;
        for y in (y0..y1).step_by(rows) {
            self.canvas.push_surface_transform(translate(ox as f32, oy as f32));
            self.canvas.push_clip(Rect::new(clip.x.floor(), y as f32, width as f32, rows as f32));
            self.canvas.pop_transform();
            paint(self);
            self.canvas.pop_clip();
        }
    }

    fn paint_selected_run(&mut self, run: &TextRun, ink: &crate::SelectedText,
        range: Option<&std::ops::Range<usize>>)
    {
        if ink.range.is_none() {
            return self.paint_text_run(run, Some(ink));
        }
        let Some(range) = range else { return self.paint_text_run(run, None) };
        let full_end = range.end == run.text.encode_utf16().count();
        if range.start == 0 && full_end {
            return self.paint_text_run(run, Some(ink));
        }
        // Keep shaping, kerning and anchoring intact on both sides of
        // the range. A partial cluster selects the entire glyph cell.
        let (mut left, mut right) = (f32::INFINITY, f32::NEG_INFINITY);
        crate::measure::each_cluster(self.fonts, run, 0, range, |_, x, width| {
            left = left.min(run.x + x);
            right = right.max(run.x + x + width);
        });
        if left >= right { return self.paint_text_run(run, None); }
        let bounds = self.text_bounds(None, std::slice::from_ref(run), Some(ink));
        if range.start == 0 { left = bounds.x; }
        if full_end { right = bounds.right(); }
        for (start, end, select) in [(bounds.x, left, None), (left, right, Some(ink)), (right, bounds.right(), None)] {
            if end <= start { continue; }
            self.canvas.push_clip(Rect::new(start, bounds.y, end - start, bounds.h));
            self.paint_text_run(run, select);
            self.canvas.pop_clip();
        }
    }

    fn paint_text_run(&mut self, run: &TextRun, ink: Option<&crate::SelectedText>) {
        self.paint_text_part(run, ink, None);
    }

    fn paint_text_part(&mut self, run: &TextRun, ink: Option<&crate::SelectedText>,
        cluster: Option<&[rabbithole_gfx::ShapedGlyph]>)
    {
        let p = &run.style.props;
        if !p.visible || run.text.is_empty() || run.scale_x == 0.0 { return; }
        if run.scale_x != 1.0 {
            self.canvas.push_transform([run.scale_x, 0.0, 0.0, 1.0, run.x * (1.0 - run.scale_x), 0.0]);
        }
        let fill = |painter: &mut Self| {
            let fill = ink.and_then(|s| s.fill).map(|c| c.scale_alpha(p.fill_opacity));
            if let Some(color) = fill.or_else(|| painter.text_color(p)) {
                if cluster.is_some() || run.scale_x != 1.0 || run.gap != 0.0 {
                    // Use the same spaced outlines as the clip. This also
                    // avoids a square intermediate bitmap for stretched
                    // text and keeps marks and ligatures together.
                    let glyphs = cluster.map(Cow::Borrowed).unwrap_or_else(|| Cow::Owned(run.glyphs(painter.fonts)));
                    let mut drew = false;
                    rabbithole_gfx::raster_fonts::glyph_paths(painter.fonts, &glyphs, p.font_size,
                        Point::new(run.x, run.y), None, |path| {
                            painter.canvas.fill_path(path, rabbithole_gfx::FillRule::NonZero, &Paint::Solid(color));
                            drew = true;
                        });
                    if drew || cluster.is_some() { return; }
                }
                painter.canvas.draw_text_ext(painter.fonts, run.style.font, p.font_size, &run.text, run.x, run.y, color, run.gap / run.scale_x, false, false);
            }
        };
        if !p.paint_order_stroke_first { fill(self); }
        let selected = ink.and_then(|s| s.stroke).map(PaintSpec::Color);
        let source = selected.as_ref().unwrap_or(&p.stroke);
        let width = self.text_stroke_width(p, ink);
        if width > 0.0 && p.stroke_opacity > 0.0 && source != &PaintSpec::None {
            let bbox = Rect::new(run.x, run.y - p.font_size, run.advance() / run.scale_x, p.font_size);
            let (spec, space) = self.source(source, self.space(p, bbox));
            if let Some(stroke) = self.make_paint(spec, p.stroke_opacity, space) {
                self.stroke_text(run, &stroke, &space.transform, cluster, width);
            }
        }
        if p.paint_order_stroke_first { fill(self); }
        if run.scale_x != 1.0 { self.canvas.pop_transform(); }
    }

    /// Only stroked text needs outlines. Batch whole glyphs so the
    /// temporary path and its expanded stroke stay bounded on long runs.
    fn stroke_text(&mut self, run: &TextRun, stroke: &Paint, transform: &rabbithole_gfx::Matrix,
        cluster: Option<&[rabbithole_gfx::ShapedGlyph]>, width: f32)
    {
        let size = run.style.props.font_size;
        let origin = Point::new(run.x, run.y);
        // A complete glyph outline outside an expanded clip need never
        // be flattened or stroked. Allow for AA, caps and miter joins.
        let clip = if run.style.props.non_scaling_stroke {
            None
        } else {
            crate::units::invert(&self.canvas.transform()).map(|inv| {
                let r = crate::units::transform_rect_bounds(&inv, self.canvas.clip().inset(-1.0, -1.0, -1.0, -1.0));
                let pad = width.max(0.1) * run.style.props.stroke_miterlimit.max(2.0) / 2.0;
                r.inset(-pad, -pad, -pad, -pad)
            })
        };
        let glyphs = cluster.map(Cow::Borrowed).unwrap_or_else(|| Cow::Owned(run.glyphs(self.fonts)));
        rabbithole_gfx::raster_fonts::glyph_paths(self.fonts, &glyphs, size, origin, clip, |path| {
            self.paint_stroke(path, &run.style.props, stroke, transform, width);
        });
    }

    fn text_color(&self, p: &Props) -> Option<Color> {
        let (spec, space) = self.source(&p.fill, self.space(p, Rect::new(0.0, 0.0, 0.0, 0.0)));
        match spec {
            PaintSpec::Url(url) => {
                if let Some(idx) = self.paint_server(&url.id) {
                    if let Kind::Gradient(g) = &self.tree.nodes[idx].kind {
                        if let Some(s) = g.stops.first() {
                            return Some(s.color.scale_alpha(p.fill_opacity));
                        }
                    }
                }
                url.fallback(space.color).map(|c| c.scale_alpha(p.fill_opacity))
            }
            _ => spec.resolve_color(space.color).map(|c| c.scale_alpha(p.fill_opacity)),
        }
    }
}

fn reflect_stops(stops: &[ColorStop]) -> Vec<ColorStop> {
    let mut out: Vec<ColorStop> = stops.iter().map(|s| ColorStop { offset: s.offset / 2.0, color: s.color }).collect();
    for s in stops.iter().rev() {
        out.push(ColorStop { offset: 1.0 - s.offset / 2.0, color: s.color });
    }
    out
}

/// Destination rect for an image of (iw, ih) inside `rect` per preserveAspectRatio.
pub fn fit_image(iw: f32, ih: f32, rect: Rect, par: crate::units::AspectRatio) -> Rect {
    if iw <= 0.0 || ih <= 0.0 {
        return rect;
    }
    match par.align {
        None => rect,
        Some((ax, ay)) => {
            let sx = rect.w / iw;
            let sy = rect.h / ih;
            let s = if par.slice { sx.max(sy) } else { sx.min(sy) };
            let w = iw * s;
            let h = ih * s;
            Rect::new(rect.x + (rect.w - w) * ax, rect.y + (rect.h - h) * ay, w, h)
        }
    }
}

/// A chunk of `<text>` placed on its baseline.
pub(crate) struct TextRun<'a> {
    /// The rendered characters. The source chunk still owns its DOM
    /// identity and positions when a case mapping expands a character.
    pub text: Cow<'a, str>,
    /// Index into the text's chunks.
    pub chunk: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub scale_x: f32,
    /// Inter-cluster gap and total added advance (including any gap
    /// before the next span), both in user coordinates after scaling.
    pub gap: f32,
    extra: f32,
    pub style: Rc<RunStyle>,
}

// All runs sharing the resolved properties also share the font.
// Keep one font ID per style instead of one per positioned chunk.
pub(crate) struct RunStyle {
    pub props: Props,
    pub font: rabbithole_gfx::FontId,
}

impl TextRun<'_> {
    fn advance(&self) -> f32 { self.width + self.extra }

    /// Keep shaping, ligatures and marks unchanged when inserting
    /// space. Only the positions of complete clusters move.
    pub(crate) fn glyphs(&self, fonts: &FontContext) -> Vec<rabbithole_gfx::ShapedGlyph> {
        let mut glyphs = fonts.shape(self.style.font, self.style.props.font_size, &self.text, 0.0);
        if self.gap != 0.0 && self.scale_x > 0.0 {
            let step = self.gap / self.scale_x;
            let mut index = 0usize;
            for cluster in glyphs.chunk_by_mut(|a, b| a.byte_index == b.byte_index) {
                let dx = index as f32 * step;
                for g in cluster.iter_mut() { g.x += dx; }
                if cluster.iter().any(|g| g.advance != 0.0) { index += 1; }
            }
        }
        glyphs
    }

    pub(crate) fn baseline_shift(&self, fonts: &FontContext, text: &crate::text::TextNode) -> f32 {
        let size = self.style.props.font_size;
        let fm = fonts.metrics(self.style.font, size);
        // The alignment point of the run: the baseline moves by the distance
        // from it to the chosen baseline.
        match self.style.props.dominant_baseline {
            DominantBaseline::Auto if !text.central => 0.0,
            DominantBaseline::Alphabetic => 0.0,
            DominantBaseline::Central | DominantBaseline::Auto => (fm.ascent - fm.descent) / 2.0,
            DominantBaseline::Middle => size * 0.25,
            DominantBaseline::Hanging => fm.ascent * 0.8,
            DominantBaseline::Mathematical => fm.ascent * 0.5,
            DominantBaseline::TextTop => fm.ascent,
            DominantBaseline::TextBottom => -fm.descent,
        }
    }
}

/// Resolve textLength before anchoring. Absolute positions are not
/// advances. A descendant with its own length forms one spacing unit
/// for an ancestor, so its internal glyphs are never stretched apart.
fn adjust_lengths(text: &crate::text::TextNode, runs: &mut [TextRun], counts: &mut [usize]) {
    for group in &text.lengths {
        let span = &mut runs[group.start..group.end];
        let measured: f32 = span.iter().map(TextRun::advance).sum();
        if group.spacing {
            let units = &counts[group.start..group.end];
            let mut remaining: usize = units.iter().sum();
            if remaining > 1 {
                let gap = (group.width - measured) / (remaining - 1) as f32;
                if !gap.is_finite() { continue; }
                for (run, &n) in span.iter_mut().zip(units) {
                    if n == 0 { continue; }
                    remaining -= n;
                    if n > 1 { run.gap = gap; }
                    // A gap cannot trail the last cluster or displace
                    // the end of a separately anchored group.
                    let end = remaining == 0 || text.chunks.get(run.chunk + 1)
                        .is_some_and(|c| c.x.is_some() || c.breaks > 0);
                    run.extra += gap * (n - usize::from(end)) as f32;
                }
            }
        } else if let Some(factor) = group.scale(measured) {
            for run in span {
                run.width *= factor;
                run.scale_x *= factor;
                run.gap *= factor;
                run.extra *= factor;
            }
        }
        if !counts.is_empty() {
            counts[group.start..group.end].fill(0);
            counts[group.end - 1] = 1;
        }
    }
}

/// Where the chunks of `text` go (anchored runs, `x` / `y` / `dx` / `dy`).
pub(crate) fn layout_text<'a>(fonts: &FontContext, text: &'a crate::text::TextNode, base: &Props, diag: f32) -> Vec<TextRun<'a>> {
    let mut out: Vec<TextRun> = Vec::with_capacity(text.chunks.len());
    let mut cursor_x = 0.0f32;
    let mut cursor_y = 0.0f32;
    let mut i = 0;
    let chunks = &text.chunks;
    let spacing = text.lengths.iter().any(|g| g.spacing);
    let mut counts = if spacing { Vec::with_capacity(chunks.len()) } else { Vec::new() };
    let mut mid_word = false;
    // Build each run once. Advance, anchoring, outlines and hit cells
    // must all use the same transformed and shaped text.
    for (i, c) in chunks.iter().enumerate() {
        if c.breaks > 0 { mid_word = false; }
        // Splitting one span into lines must not duplicate its dash
        // array, font list and other owned properties for each line.
        let style = if i > 0 && std::sync::Arc::ptr_eq(&chunks[i - 1].spec, &c.spec) {
            let previous = &out[i - 1];
            previous.style.clone()
        } else {
            let props = base.inherit(&c.spec, diag);
            let font = props.font_family.select(fonts, props.font_weight, props.font_italic);
            Rc::new(RunStyle { props, font })
        };
        let props = &style.props;
        let (case, extra) = props.text_transform;
        let text = if case == rabbithole_style::TextTransform::None && extra == 0 {
            Cow::Borrowed(c.text.as_str())
        } else {
            Cow::Owned(rabbithole_style::text_transform::apply(&c.text, case, extra, props.lang, mid_word))
        };
        if let Some(last) = c.text.chars().next_back() {
            mid_word = last.is_alphanumeric();
        }
        let width = if spacing {
            // Count adjustable clusters during the same shaping operation
            // that measures each run. Retain no per-character objects.
            let glyphs = fonts.shape(style.font, props.font_size, &text, 0.0);
            counts.push(glyphs.chunk_by(|a, b| a.byte_index == b.byte_index)
                .filter(|cluster| cluster.iter().any(|g| g.advance != 0.0)).count());
            glyphs.last().map_or(0.0, |g| g.x + g.advance)
        } else {
            fonts.measure(style.font, props.font_size, &text)
        };
        out.push(TextRun { chunk: i, text, x: 0.0, y: 0.0, width, scale_x: 1.0, gap: 0.0, extra: 0.0, style });
    }
    adjust_lengths(text, &mut out, &mut counts);
    while i < chunks.len() {
        // A positioned run: this chunk and the following ones without an explicit x.
        let mut j = i + 1;
        while j < chunks.len() && chunks[j].x.is_none() && chunks[j].breaks == 0 {
            j += 1;
        }
        let run = &chunks[i..j];
        let placed = &mut out[i..j];
        let total: f32 = placed.iter().map(TextRun::advance).sum();
        let size = placed[0].style.props.font_size;
        run[0].position(chunks[0].x.unwrap_or(0.0), &mut cursor_x, &mut cursor_y, size,
            || fonts.normal_line_height(placed[0].style.font, size));
        let anchor_shift = match placed[0].style.props.text_anchor {
            TextAnchor::Start => 0.0,
            TextAnchor::Middle => total / 2.0,
            TextAnchor::End => total,
        };
        cursor_x -= anchor_shift;
        let baseline_shift = placed[0].baseline_shift(fonts, text);
        for (k, (c, item)) in run.iter().zip(placed).enumerate() {
            cursor_x += c.dx;
            cursor_y += c.dy;
            if k > 0 {
                if let Some(y) = c.y {
                    cursor_y = y;
                }
            }
            item.x = cursor_x;
            item.y = cursor_y + baseline_shift - item.style.props.baseline_raise;
            cursor_x += item.advance();
        }
        i = j;
    }
    out
}
