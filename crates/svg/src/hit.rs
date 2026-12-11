//! Hit testing of the rendered tree (SVG 2 §15.6 "Hit-testing and
//! processing order for user interface events", the `pointer-events`
//! property).

use crate::paint::{clip_outline, layout_text, transform_path};
use crate::parse::{Built, Kind};
use crate::style::{ClipRef, PaintSpec, Props};
use crate::units::{invert, multiply, scale_factor, transform_point, translate, viewbox_transform};
use rabbithole_dom::NodeId;
use rabbithole_gfx::path::{flatten, Polylines};
use rabbithole_gfx::{FillRule, FontContext, Matrix, PathSeg, Point, Rect, StrokeStyle};
use rabbithole_style::PointerEvents;

const MAX_USE_DEPTH: usize = 16;

/// The elements hit at `point` (in the space `m` maps the root's user
/// space to), topmost first.
pub(crate) fn hit_test(tree: &Built, fonts: &FontContext, m: Matrix, viewport: (f32, f32), point: (f32, f32)) -> Vec<NodeId> {
    let mut h = Hitter { tree, fonts, point: Point { x: point.0, y: point.1 }, out: Vec::new(), use_depth: 0 };
    let root = &tree.nodes[tree.root];
    let props = Props::default().inherit(&root.spec, diag(viewport));
    h.children(&root.children, &props, m, viewport, None);
    h.out
}

fn diag((w, h): (f32, f32)) -> f32 {
    ((w * w + h * h) / 2.0).sqrt()
}

/// Which areas of a graphics element can be hit (fill, stroke) for its
/// `pointer-events`, `visibility` and paints.
pub(crate) fn hit_areas(pe: PointerEvents, visible: bool, fill: bool, stroke: bool) -> (bool, bool) {
    use PointerEvents as P;
    match pe {
        P::Auto | P::VisiblePainted => (visible && fill, visible && stroke),
        P::VisibleFill => (visible, false),
        P::VisibleStroke => (false, visible),
        P::Visible => (visible, visible),
        P::Painted => (fill, stroke),
        P::Fill => (true, false),
        P::Stroke => (false, true),
        P::All | P::BoundingBox => (true, true),
        P::None => (false, false),
    }
}

/// Point-in-polygon test of flattened contours (implicitly closed).
pub(crate) fn contains(poly: &Polylines, rule: FillRule, x: f32, y: f32) -> bool {
    let mut winding = 0i32;
    for c in &poly.contours {
        let n = c.points.len();
        if n < 2 {
            continue;
        }
        for i in 0..n {
            let a = c.points[i];
            let b = c.points[(i + 1) % n];
            if (a.y <= y) != (b.y <= y) {
                let t = (y - a.y) / (b.y - a.y);
                if x < a.x + t * (b.x - a.x) {
                    winding += if b.y > a.y { 1 } else { -1 };
                }
            }
        }
    }
    match rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => winding % 2 != 0,
    }
}

/// Whether local point `p` is in the fill of `path`.
pub(crate) fn in_fill(path: &[PathSeg], rule: FillRule, p: Point) -> bool {
    let poly = flatten(path, &rabbithole_gfx::IDENTITY, 0.05);
    contains(&poly, rule, p.x, p.y)
}

/// Whether local point `p` is in the stroke of `path` stroked `width`
/// wide (user units) with the other stroke properties of `props`.
pub(crate) fn in_stroke(path: &[PathSeg], props: &Props, width: f32, p: Point) -> bool {
    if width <= 0.0 {
        return false;
    }
    let poly = flatten(path, &rabbithole_gfx::IDENTITY, 0.05);
    let style = StrokeStyle {
        width,
        cap: props.stroke_linecap,
        join: props.stroke_linejoin,
        miter_limit: props.stroke_miterlimit,
        dashes: props.stroke_dasharray.clone(),
        dash_offset: props.stroke_dashoffset,
    };
    let outline = rabbithole_gfx::stroke::stroke_polylines(&poly, &style);
    contains(&outline, FillRule::NonZero, p.x, p.y)
}

struct Hitter<'a> {
    tree: &'a Built,
    fonts: &'a FontContext,
    point: Point,
    out: Vec<NodeId>,
    use_depth: usize,
}

impl Hitter<'_> {
    /// The point in the user space `m` maps from.
    fn local(&self, m: &Matrix) -> Option<Point> {
        invert(m).map(|inv| transform_point(&inv, self.point))
    }

    fn record(&mut self, node: NodeId) {
        if !self.out.contains(&node) {
            self.out.push(node);
        }
    }

    /// Children in reverse paint order (topmost first).
    fn children(&mut self, children: &[usize], props: &Props, m: Matrix, viewport: (f32, f32), host: Option<NodeId>) {
        for &c in children.iter().rev() {
            self.node(c, props, m, viewport, host);
        }
    }

    fn node(&mut self, idx: usize, parent: &Props, m: Matrix, viewport: (f32, f32), host: Option<NodeId>) {
        let tree = self.tree;
        let node = &tree.nodes[idx];
        if node.spec.display_none {
            return;
        }
        match node.kind {
            Kind::Defs | Kind::Gradient(_) | Kind::ClipPath { .. } | Kind::Mask { .. } | Kind::Pattern(_) | Kind::Symbol { .. } => return,
            _ => {}
        }
        let props = parent.inherit(&node.spec, diag(viewport));
        let m = multiply(&m, &node.transform);
        // Points outside the clip path miss the element and its content.
        if let Some(ClipRef::Id(id)) = &node.spec.clip_path {
            if let Some((mut path, rule, units_bbox)) = clip_outline(tree, id, None) {
                if units_bbox {
                    let b = node.bbox.unwrap_or_default();
                    path = transform_path(&path, &[b.w, 0.0, 0.0, b.h, b.x, b.y]);
                }
                match self.local(&m) {
                    Some(p) if in_fill(&path, rule, p) => {}
                    _ => return,
                }
            }
        }
        // (A use's shadow tree hits as the use.)
        let target = host.or(node.dom);
        match &node.kind {
            Kind::Root | Kind::Group => self.children(&node.children, &props, m, viewport, host),
            Kind::Svg { rect, viewbox, par, overflow_visible } => {
                if rect.w <= 0.0 || rect.h <= 0.0 {
                    return;
                }
                if !overflow_visible && !self.local(&m).is_some_and(|p| rect.contains(p.x, p.y)) {
                    return;
                }
                let inner = match viewbox {
                    Some(vb) => viewbox_transform(*vb, *rect, *par),
                    None => translate(rect.x, rect.y),
                };
                let view = viewbox.map_or((rect.w, rect.h), |vb| (vb.w, vb.h));
                self.children(&node.children, &props, multiply(&m, &inner), view, host);
            }
            Kind::Shape(path) => {
                let pe = props.pointer_events;
                let Some(p) = self.local(&m) else { return };
                if pe == PointerEvents::BoundingBox {
                    if node.bbox.is_some_and(|b| b.contains(p.x, p.y)) {
                        target.map(|t| self.record(t));
                    }
                    return;
                }
                let (fill, stroke) = hit_areas(pe, props.visible, props.fill != PaintSpec::None, props.stroke != PaintSpec::None);
                let mut width = props.stroke_width;
                if props.non_scaling_stroke {
                    let sf = scale_factor(&m);
                    if sf > 1e-6 {
                        width /= sf;
                    }
                }
                if (fill && in_fill(path, props.fill_rule, p)) || (stroke && in_stroke(path, &props, width, p)) {
                    target.map(|t| self.record(t));
                }
            }
            Kind::Text(text) => {
                let Some(p) = self.local(&m) else { return };
                // Text hits in its character cells, which are over both
                // its fill and its stroke.
                for run in layout_text(self.fonts, text, &props, diag(viewport)).into_iter().rev() {
                    let chunk = &text.chunks[run.chunk];
                    if chunk.text.is_empty() {
                        continue;
                    }
                    let rp = &run.props;
                    let element = chunk.dom.or(node.dom);
                    let (fill, stroke) = hit_areas(rp.pointer_events, rp.visible, rp.fill != PaintSpec::None, rp.stroke != PaintSpec::None);
                    if !fill && !stroke {
                        continue;
                    }
                    let metrics = self.fonts.metrics(run.font, rp.font_size);
                    let cell = Rect::new(run.x, run.y - metrics.ascent, run.width, metrics.ascent + metrics.descent);
                    if cell.contains(p.x, p.y) {
                        if let Some(t) = host.or(element) {
                            self.record(t);
                        }
                        return;
                    }
                }
            }
            Kind::Image { rect, .. } => {
                let (fill, _) = hit_areas(props.pointer_events, props.visible, true, false);
                if fill && self.local(&m).is_some_and(|p| rect.contains(p.x, p.y)) {
                    target.map(|t| self.record(t));
                }
            }
            Kind::Use { href, x, y, width, height } => {
                if self.use_depth >= MAX_USE_DEPTH {
                    return;
                }
                let Some(&t) = tree.ids.get(href) else { return };
                let tnode = &tree.nodes[t];
                if tnode.spec.display_none {
                    return;
                }
                self.use_depth += 1;
                let m = multiply(&m, &translate(*x, *y));
                match &tnode.kind {
                    Kind::Symbol { viewbox, par, width: sw, height: sh, overflow_visible } => {
                        let w = width.or(*sw).unwrap_or(viewport.0);
                        let h = height.or(*sh).unwrap_or(viewport.1);
                        let tprops = props.inherit(&tnode.spec, diag(viewport));
                        self.viewport_children(Rect::new(0.0, 0.0, w, h), *viewbox, *par, *overflow_visible, &tnode.children, &tprops, m, target);
                    }
                    Kind::Svg { rect, viewbox, par, overflow_visible } => {
                        let r = Rect::new(rect.x, rect.y, width.unwrap_or(rect.w), height.unwrap_or(rect.h));
                        let tprops = props.inherit(&tnode.spec, diag(viewport));
                        self.viewport_children(r, *viewbox, *par, *overflow_visible, &tnode.children, &tprops, m, target);
                    }
                    _ => self.node(t, &props, m, viewport, target),
                }
                self.use_depth -= 1;
            }
            Kind::Defs | Kind::Gradient(_) | Kind::ClipPath { .. } | Kind::Mask { .. } | Kind::Pattern(_) | Kind::Symbol { .. } => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn viewport_children(&mut self, rect: Rect, viewbox: Option<crate::units::ViewBox>, par: crate::units::AspectRatio, overflow_visible: bool, children: &[usize], props: &Props, m: Matrix, host: Option<NodeId>) {
        if rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        if !overflow_visible && !self.local(&m).is_some_and(|p| rect.contains(p.x, p.y)) {
            return;
        }
        let inner = match viewbox {
            Some(vb) => viewbox_transform(vb, rect, par),
            None => translate(rect.x, rect.y),
        };
        let view = viewbox.map_or((rect.w, rect.h), |vb| (vb.w, vb.h));
        self.children(children, props, multiply(&m, &inner), view, host);
    }
}
