//! Shared clip geometry for SVG painting and pointer hit testing.

use crate::parse::{Built, Kind, Node};
use crate::style::{ClipRef, PaintSpec, Props};
use crate::units::{multiply, translate};
use rabbithole_gfx::raster::ClipShape;
use rabbithole_gfx::{FillRule, FontContext, Matrix, Point, Rect, IDENTITY};
use rabbithole_style::{ClipPath, ShapeBox};

/// Bound both nesting and the total work when a graph of clip paths
/// reuses the same subtrees many times.
const MAX_DEPTH: usize = 16;
const MAX_PARTS: usize = 8192;
const MAX_SEGMENTS: usize = 1 << 18;

struct Resolver<'a, 'f> {
    fonts: &'f FontContext,
    tree: &'a Built,
    viewport: Rect,
    stack: Vec<usize>,
    parts: usize,
    segments: usize,
}

fn empty() -> ClipShape<'static> {
    ClipShape::Union(Vec::new())
}

pub fn for_node<'a>(tree: &'a Built, fonts: &FontContext, node: &Node, props: &Props, viewport: (f32, f32)) -> Option<ClipShape<'a>> {
    let clip = node.spec.clip_path.as_ref()?;
    let mut resolver = Resolver::new(tree, fonts, viewport);
    let shape = resolver.resolve(clip, node.bbox.unwrap_or(resolver.viewport), IDENTITY, props)?;
    Some(if resolver.parts == 0 { empty() } else { shape })
}

pub fn for_box(
    tree: &Built,
    fonts: &FontContext,
    id: &str,
    bbox: Rect,
    zoom: f32,
    viewport: (f32, f32),
    transform: Option<Matrix>,
) -> Option<ClipShape<'static>> {
    let mut resolver = Resolver::new(tree, fonts, viewport);
    // Resolve userSpaceOnUse in unzoomed CSS pixels, and apply the box's
    // zoom exactly once even when objectBoundingBox clips are nested.
    if !zoom.is_finite() || zoom <= 0.0 { return Some(empty()); }
    let local = Rect::new(0.0, 0.0, bbox.w / zoom, bbox.h / zoom);
    let matrix = [zoom, 0.0, 0.0, zoom, bbox.x, bbox.y];
    let shape = resolver.reference(id, local, matrix, transform)?;
    Some(if resolver.parts == 0 { empty() } else { shape.into_owned() })
}

impl<'a, 'f> Resolver<'a, 'f> {
    fn new(tree: &'a Built, fonts: &'f FontContext, viewport: (f32, f32)) -> Self {
        let viewport = Rect::new(0.0, 0.0, viewport.0, viewport.1);
        Self { tree, fonts, viewport, stack: Vec::new(), parts: MAX_PARTS, segments: MAX_SEGMENTS }
    }

    fn resolve(&mut self, clip: &ClipRef, fill: Rect, m: Matrix, props: &Props) -> Option<ClipShape<'a>> {
        let cp = match clip {
            ClipRef::Id(id) => return self.reference(id, fill, m, None),
            ClipRef::Css(cp) => cp.as_ref(),
        };
        // CSS Masking 1 §3.1 maps CSS reference boxes to SVG geometry.
        let reference = |b: ShapeBox| match b {
            ShapeBox::Content | ShapeBox::Padding | ShapeBox::Fill => fill,
            ShapeBox::View => self.viewport,
            ShapeBox::Border | ShapeBox::HalfBorder | ShapeBox::Margin | ShapeBox::Stroke => {
                let e = if props.stroke != PaintSpec::None { props.stroke_width.max(0.0) / 2.0 } else { 0.0 };
                Rect::new(fill.x - e, fill.y - e, fill.w + 2.0 * e, fill.h + 2.0 * e)
            }
        };
        let (path, rule) = match cp {
            ClipPath::Url(id) => return self.reference(id, fill, m, None),
            // (Only `shape-outside` takes an image.)
            ClipPath::Image(_) => return None,
            ClipPath::Box(b) => (rabbithole_gfx::path::rect_path(reference(*b)), FillRule::NonZero),
            ClipPath::Shape(shape, b) => rabbithole_style::shapes::basic_shape_path(shape, reference(*b)),
        };
        self.charge_path(path.len())?;
        Some(ClipShape::Path(path.into(), m, rule))
    }

    // Count each use of a path in the expanded clip, including CSS shapes
    // generated for individual children and nested references.
    fn charge_path(&mut self, len: usize) -> Option<()> {
        if len > self.segments {
            self.parts = 0;
            return None;
        }
        self.segments -= len;
        Some(())
    }

    fn reference(&mut self, id: &str, bbox: Rect, m: Matrix, transform: Option<Matrix>) -> Option<ClipShape<'a>> {
        // A missing reference disables the clip. A real, empty clipPath
        // instead hides the clipped element.
        let &idx = self.tree.ids.get(id)?;
        let clip = &self.tree.nodes[idx];
        let Kind::ClipPath { units_bbox } = clip.kind else { return None };
        // Ignore the invalid reference that closes a cycle. The shapes
        // already encountered in the outer clip remain in effect.
        if self.stack.contains(&idx) { return None; }
        if self.stack.len() >= MAX_DEPTH || self.parts == 0 {
            return Some(empty());
        }
        self.stack.push(idx);
        let space = if units_bbox {
            multiply(&m, &[bbox.w, 0.0, 0.0, bbox.h, bbox.x, bbox.y])
        } else {
            m
        };
        let local = multiply(&space, &transform.unwrap_or(clip.transform));
        let rule = clip.spec.clip_rule.unwrap_or(FillRule::NonZero);
        let visible = clip.spec.visibility.unwrap_or(true);
        let mut children = Vec::new();
        for &c in &clip.children {
            if self.parts == 0 { break; }
            if let Some(shape) = self.child(c, local, rule, visible) {
                children.push(shape);
            }
        }
        let union = if children.len() == 1 { children.pop().unwrap() } else { ClipShape::Union(children) };
        // A reference on the clipPath itself uses the original target's
        // coordinates. Its children are already in the clip's own space.
        let result = self.apply(clip, union, bbox, m);
        self.stack.pop();
        Some(result)
    }

    fn child(&mut self, idx: usize, m: Matrix, rule: FillRule, visible: bool) -> Option<ClipShape<'a>> {
        if self.parts == 0 { return None; }
        self.parts -= 1;
        let node = &self.tree.nodes[idx];
        if node.spec.display_none { return None; }
        let visible = node.spec.visibility.unwrap_or(visible);
        let rule = node.spec.clip_rule.unwrap_or(rule);
        let m = multiply(&m, &node.transform);
        let shape = match &node.kind {
            Kind::Shape { path, .. } if visible => {
                self.charge_path(path.len())?;
                ClipShape::Path(path.as_slice().into(), m, rule)
            }
            Kind::Text(t) => {
                let m = t.rotation().map_or(m, |r| multiply(&m, &r));
                let diag = self.viewport.w.hypot(self.viewport.h) / std::f32::consts::SQRT_2;
                let props = Props { visible, ..Props::default() }.inherit(&node.spec, diag);
                let mut path = Vec::new();
                for run in crate::paint::layout_text(self.fonts, t, &props, diag) {
                    if !run.style.props.visible || run.scale_x == 0.0 { continue; }
                    let size = run.style.props.font_size;
                    let origin = Point::new(run.x, run.y);
                    let mut append = |glyphs: &[rabbithole_gfx::ShapedGlyph], projection: Option<Matrix>| {
                        let start = path.len();
                        for glyph in glyphs {
                            if !self.fonts.append_glyph_path(&mut path, glyph, size, origin, self.segments) {
                                return false;
                            }
                        }
                        if run.scale_x == 1.0 && projection.is_none() { return true; }
                        // Font outlines contain lines and Bézier curves.
                        use rabbithole_gfx::PathSeg;
                        let adjust = |p: &mut Point| {
                            p.x = run.x + (p.x - run.x) * run.scale_x;
                            if let Some(m) = projection { *p = crate::units::transform_point(&m, *p); }
                        };
                        for seg in &mut path[start..] {
                            match seg {
                                PathSeg::MoveTo(p) | PathSeg::LineTo(p) => adjust(p),
                                PathSeg::QuadTo(a, b) => { adjust(a); adjust(b); }
                                PathSeg::CubicTo(a, b, c) => { adjust(a); adjust(b); adjust(c); }
                                PathSeg::ArcTo { .. } | PathSeg::Close => {}
                            }
                        }
                        true
                    };
                    let mut fits = true;
                    if let Some(guide) = t.path(run.chunk) {
                        crate::measure::on_path(self.fonts, &run, guide, |_, m, glyphs| {
                            if fits { fits = append(glyphs, Some(m)); }
                        });
                    } else {
                        fits = append(&run.glyphs(self.fonts), None);
                    }
                    if !fits {
                        self.parts = 0;
                        return None;
                    }
                }
                self.charge_path(path.len())?;
                ClipShape::Path(path.into(), m, rule)
            }
            Kind::Use { sheet: Some(_), .. } => return None,
            Kind::Use { href, x, y, .. } => {
                let &target = self.tree.ids.get(href)?;
                // Only a direct reference to a graphics shape is valid.
                if !matches!(self.tree.nodes[target].kind, Kind::Shape { .. } | Kind::Text(_)) {
                    return None;
                }
                self.child(target, multiply(&m, &translate(*x, *y)), rule, visible)?
            }
            _ => return None,
        };
        Some(self.apply(node, shape, node.bbox.unwrap_or(self.viewport), m))
    }

    fn apply(&mut self, node: &Node, shape: ClipShape<'a>, bbox: Rect, m: Matrix) -> ClipShape<'a> {
        let Some(clip) = &node.spec.clip_path else { return shape };
        let diag = self.viewport.w.hypot(self.viewport.h) / std::f32::consts::SQRT_2;
        let props = Props::default().inherit(&node.spec, diag);
        match self.resolve(clip, bbox, m, &props) {
            Some(other) => ClipShape::Intersect(Box::new((shape, other))),
            None => shape,
        }
    }
}

#[test]
fn css_shapes_share_the_expanded_clip_path_budget() {
    let tree = crate::SvgTree::parse("<svg/>").unwrap();
    let fonts = FontContext::new();
    let mut resolver = Resolver::new(&tree.built, &fonts, (100.0, 100.0));
    let clip = ClipRef::Css(std::sync::Arc::new(ClipPath::Box(ShapeBox::Fill)));
    let fill = Rect::new(0.0, 0.0, 20.0, 20.0);
    resolver.segments = rabbithole_gfx::path::rect_path(fill).len();
    assert!(resolver.resolve(&clip, fill, IDENTITY, &Props::default()).is_some());
    assert!(resolver.resolve(&clip, fill, IDENTITY, &Props::default()).is_none());
    assert_eq!(resolver.parts, 0);
}
