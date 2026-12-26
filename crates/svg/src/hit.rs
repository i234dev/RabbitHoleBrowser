//! Hit testing of the rendered tree (SVG 2 §15.6 "Hit-testing and
//! processing order for user interface events", the `pointer-events`
//! property).

use crate::paint::layout_text;
use crate::parse::{Built, Kind};
use crate::style::{PaintSpec, Props};
use crate::units::{invert, multiply, transform_point, translate, viewbox_transform};
use rabbithole_dom::NodeId;
use rabbithole_gfx::path::{flatten, Polylines};
use rabbithole_gfx::{FillRule, FontContext, Matrix, PathSeg, Point, Rect};
use rabbithole_style::PointerEvents;

const MAX_USE_DEPTH: usize = 16;

/// The elements hit at `point` (in the space `m` maps the root's user
/// space to), topmost first.
pub(crate) fn hit_test(tree: &Built, fonts: &FontContext, m: Matrix, viewport: (f32, f32), point: (f32, f32)) -> Vec<NodeId> {
    let mut h = Hitter { tree, fonts, point: Point { x: point.0, y: point.1 }, out: Vec::new(), use_depth: 0, context: (false, false) };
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

fn in_clip(clip: &rabbithole_gfx::raster::ClipShape, point: Point) -> bool {
    use rabbithole_gfx::raster::ClipShape;
    match clip {
        ClipShape::Path(path, m, rule) => contains(&flatten(path, m, 0.05), *rule, point.x, point.y),
        ClipShape::Union(children) => children.iter().any(|part| in_clip(part, point)),
        ClipShape::Intersect(pair) => in_clip(&pair.0, point) && in_clip(&pair.1, point),
    }
}

/// Test the stroke in the same space where painting builds its outline.
fn in_stroke(path: &[PathSeg], props: &Props, to_stroke: &Matrix, p: Point, diag: f32) -> bool {
    if props.stroke_width <= 0.0 {
        return false;
    }
    let poly = flatten(path, to_stroke, 0.05);
    let style = props.stroke_style(diag);
    let outline = rabbithole_gfx::stroke::stroke_polylines(&poly, &style);
    contains(&outline, FillRule::NonZero, p.x, p.y)
}

struct Hitter<'a> {
    tree: &'a Built,
    fonts: &'a FontContext,
    point: Point,
    out: Vec<NodeId>,
    use_depth: usize,
    context: (bool, bool),
}

impl Hitter<'_> {
    fn painted(&self, spec: &PaintSpec) -> bool {
        match spec {
            PaintSpec::ContextFill => self.context.0,
            PaintSpec::ContextStroke => self.context.1,
            PaintSpec::None => false,
            _ => true,
        }
    }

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
            Kind::Defs | Kind::Marker(_) | Kind::Gradient(_) | Kind::ClipPath { .. } | Kind::Mask { .. } | Kind::Pattern(_) | Kind::Symbol { .. } => return,
            _ => {}
        }
        let props = parent.inherit(&node.spec, diag(viewport));
        let m = multiply(&m, &node.transform);
        // Points outside the clip path miss the element and its content.
        if let Some(clip) = crate::clip::for_node(tree, self.fonts, node, &props, viewport) {
            if !self.local(&m).is_some_and(|p| in_clip(&clip, p)) { return; }
        }
        // (A use's shadow tree hits as the use.)
        let target = host.or(node.dom);
        match &node.kind {
            Kind::Root | Kind::Group => self.children(&node.children, &props, m, viewport, host),
            Kind::Svg { rect, viewbox, par, overflow_visible } => {
                self.viewport_children(*rect, *viewbox, *par, *overflow_visible, &node.children, &props, m, host);
            }
            Kind::Shape { path, .. } => {
                let pe = props.pointer_events;
                let Some(p) = self.local(&m) else { return };
                if pe == PointerEvents::BoundingBox {
                    if node.bbox.is_some_and(|b| b.contains(p.x, p.y)) {
                        target.map(|t| self.record(t));
                    }
                    return;
                }
                let (fill, stroke) = hit_areas(pe, props.visible, self.painted(&props.fill), self.painted(&props.stroke));
                let (to_stroke, point) = if props.non_scaling_stroke { (&m, self.point) } else { (&rabbithole_gfx::IDENTITY, p) };
                if (fill && in_fill(path, props.fill_rule, p)) || (stroke && in_stroke(path, &props, to_stroke, point, diag(viewport))) {
                    target.map(|t| self.record(t));
                }
            }
            Kind::Text(text) => {
                let m = text.rotation().map_or(m, |r| multiply(&m, &r));
                let Some(p) = self.local(&m) else { return };
                // Text hits in its character cells, which are over both
                // its fill and its stroke.
                for run in layout_text(self.fonts, text, &props, diag(viewport)).into_iter().rev() {
                    let chunk = &text.chunks[run.chunk];
                    if chunk.text.is_empty() {
                        continue;
                    }
                    let rp = &run.style.props;
                    let element = Some(chunk.dom);
                    let (fill, stroke) = hit_areas(rp.pointer_events, rp.visible, self.painted(&rp.fill), self.painted(&rp.stroke));
                    if !fill && !stroke {
                        continue;
                    }
                    let metrics = self.fonts.metrics(run.style.font, rp.font_size);
                    let cell = Rect::new(run.x, run.y - metrics.ascent, run.width, metrics.ascent + metrics.descent);
                    let mut hit = cell.contains(p.x, p.y);
                    if let Some(path) = text.path(run.chunk) {
                        hit = false;
                        crate::measure::each_cluster(self.fonts, &run, 0, &(0..usize::MAX), |_, x, width| {
                            let cell = Rect::new(run.x + x, cell.y, width, cell.h);
                            if let Some(m) = path.matrix(cell.x + width * 0.5) {
                                hit |= crate::measure::in_cell(p, &m, cell);
                            }
                        });
                    } else if run.gap != 0.0 && p.y >= cell.y && p.y < cell.bottom() {
                        hit = false;
                        crate::measure::each_cluster(self.fonts, &run, 0, &(0..usize::MAX), |_, x, width| {
                            hit |= p.x >= run.x + x && p.x < run.x + x + width;
                        });
                    }
                    if hit {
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
            // (By its box: the other document's shapes are not looked at.)
            Kind::Use { sheet: Some(_), .. } => {
                let (fill, _) = hit_areas(props.pointer_events, props.visible, true, false);
                if fill && self.local(&m).zip(node.bbox).is_some_and(|(p, b)| b.contains(p.x, p.y)) {
                    target.map(|t| self.record(t));
                }
            }
            Kind::Use { href, x, y, width, height, .. } => {
                if self.use_depth >= MAX_USE_DEPTH {
                    return;
                }
                let Some(&t) = tree.ids.get(href) else { return };
                let tnode = &tree.nodes[t];
                if tnode.spec.display_none {
                    return;
                }
                self.use_depth += 1;
                let context = self.context;
                self.context = (self.painted(&props.fill), self.painted(&props.stroke));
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
                self.context = context;
                self.use_depth -= 1;
            }
            Kind::Defs | Kind::Marker(_) | Kind::Gradient(_) | Kind::ClipPath { .. } | Kind::Mask { .. } | Kind::Pattern(_) | Kind::Symbol { .. } => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn viewport_children(&mut self, rect: Rect, viewbox: Option<crate::units::ViewBox>, par: crate::units::AspectRatio, overflow_visible: bool, children: &[usize], props: &Props, m: Matrix, host: Option<NodeId>) {
        if rect.w <= 0.0 || rect.h <= 0.0 || viewbox.is_some_and(crate::units::ViewBox::is_empty) {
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
