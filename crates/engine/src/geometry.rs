//! CSSOM View §11.1. A fragment is a rectangle in physical layout space.
//! Keep all four corners until the final projection, including the inverse
//! mapping to the requested reference box.

use crate::scripting::EngineEnv;
use crate::Page;
use rabbithole_dom::{BoundaryPoint, Document, NodeId};
use rabbithole_gfx::mat4::{self, Mat4};
use rabbithole_gfx::Rect;
use rabbithole_layout::{LayoutBox, LayoutContext, LayoutTree};
use rabbithole_script::geometry::{Area, Error, Node};
use rabbithole_script::HostEnv;
use rabbithole_style::{ComputedStyle, Direction, Position, WritingMode};
use std::rc::Rc;

pub(crate) fn box_edges(b: &LayoutBox) -> ([f32; 4], [f32; 4]) {
    let (r, c, bw) = (b.rect, b.content_rect, b.style.border_width);
    let m = b.margin;
    // (Classic scrollbars sit between the border and the padding.)
    let [st, sr, sb, sl] = b.scrollbar_space().0;
    let padding = [c.y - r.y - bw.top - st, r.x + r.w - (c.x + c.w) - bw.right - sr, r.y + r.h - (c.y + c.h) - bw.bottom - sb, c.x - r.x - bw.left - sl];
    let (margin, padding) = ([m.top, m.right, m.bottom, m.left], padding.map(|v| v.max(0.0)));
    // A box of a vertical subtree is laid out in its logical space:
    // its edges map back to their physical sides (the inverse of the
    // transposition of its style).
    if !b.style.layout_transposed {
        return (margin, padding);
    }
    let mode = b.style.writing_mode;
    let physical = |[t, r, bo, l]: [f32; 4]| match mode {
        rabbithole_style::WritingMode::VerticalRl => [l, t, r, bo],
        rabbithole_style::WritingMode::SidewaysLr => [r, bo, l, t],
        _ => [l, bo, r, t],
    };
    (physical(margin), physical(padding))
}

/// A non-atomic inline has line fragments instead of a layout box.
/// Its horizontal and vertical percentages use the containing inline size.
fn inline_edges(page: &Page, node: NodeId, s: &ComputedStyle) -> ([f32; 4], [f32; 4]) {
    let mut parent = page.doc.flat_parent(node);
    let mut basis = page.viewport.width;
    while let Some(n) = parent {
        if let Some(b) = page.layout.box_of(&page.doc, n) {
            basis = b.content_rect.w;
            break;
        }
        parent = page.doc.flat_parent(n);
    }
    (s.margin.as_array().map(|l| l.resolve_or_zero(basis)), s.padding.as_array().map(|l| l.resolve_or_zero(basis)))
}

fn adjust_boxes(page: &Page, node: Node, rects: &mut [Rect]) {
    if node.area == Area::Border || rects.is_empty() {
        return;
    }
    let style = match node.pseudo {
        Some(p) => page.styles.pseudo(node.id, p),
        None => page.styles.get(node.id),
    };
    let Some(s) = style else { return };
    let b = node.pseudo.is_none().then(|| page.layout.box_of(&page.doc, node.id)).flatten();
    let mut inset = s.border_width.as_array();
    if node.area != Area::Padding {
        let (margin, padding) = b.map(box_edges).unwrap_or_else(|| inline_edges(page, node.id, s));
        if node.area == Area::Margin {
            inset = margin.map(|m| -m);
        } else {
            for i in 0..4 {
                inset[i] += padding[i];
            }
        }
    }
    // A sliced inline owns the first and last inline edges. A block
    // broken across columns instead owns its first and last block edges.
    let vertical = s.writing_mode.is_vertical();
    let start = if b.is_none() {
        let rtl = (s.direction == Direction::Rtl) ^ (s.writing_mode == WritingMode::SidewaysLr);
        if vertical { if rtl { 2 } else { 0 } } else if rtl { 1 } else { 3 }
    } else if s.writing_mode == WritingMode::VerticalRl {
        1
    } else if vertical { 3 } else { 0 };
    let count = rects.len();
    for (i, r) in rects.iter_mut().enumerate() {
        let mut edges = inset;
        if !s.box_decoration_clone && count > 1 {
            if i != 0 { edges[start] = 0.0; }
            if i + 1 != count { edges[(start + 2) % 4] = 0.0; }
        }
        let [top, right, bottom, left] = edges;
        *r = Rect::new(r.x + left, r.y + top, r.w - left - right, r.h - top - bottom);
    }
}

fn transform(s: &ComputedStyle, r: Rect) -> Mat4 {
    let ops = rabbithole_style::transform_matrix_3d(&s.transform_ops(), r.w, r.h);
    let x = r.x + s.transform_origin.0.resolve_or_zero(r.w);
    let y = r.y + s.transform_origin.1.resolve_or_zero(r.h);
    let z = s.transform3d.as_ref().map_or(0.0, |t| t.origin_z);
    mat4::mul(&mat4::translate(x, y, z), &mat4::mul(&ops, &mat4::translate(-x, -y, -z)))
}

fn to_viewport(page: &Page, node: Node, first: Rect) -> Mat4 {
    let mut m = mat4::IDENTITY4;
    if let Some(s) = node.pseudo.and_then(|p| page.styles.pseudo(node.id, p)).filter(|s| s.has_transform()) {
        m = transform(s, first);
    }
    ancestor_transform(page, node.id, m, Destination::Viewport)
}

enum Destination {
    Viewport,
    Snap(Option<NodeId>),
}

/// Snap areas are measured in the scroll container's coordinate system.
/// Its perspective applies to its children, its own transform does not.
/// Sticky and page scrolling must not move snap positions.
pub(crate) fn transformed_snap_area(page: &Page, target: NodeId, container: Option<NodeId>, rect: Rect) -> Option<Rect> {
    let m = ancestor_transform(page, target, mat4::IDENTITY4, Destination::Snap(container));
    if m[12] == 0.0 && m[13] == 0.0 && m[15] == 1.0 {
        let r = rabbithole_gfx::path::transform_rect_bounds(&mat4::flatten_2d(&m), rect);
        return (r.x.is_finite() && r.y.is_finite() && r.right().is_finite() && r.bottom().is_finite()).then_some(r);
    }
    rabbithole_layout::project_rect(&m, rect)
}

/// Accumulate in physical coordinates. At each flattening boundary, keep
/// the homogeneous divisor for perspective but discard the outgoing z.
fn ancestor_transform(page: &Page, id: NodeId, mut m: Mat4, destination: Destination) -> Mat4 {
    let mut cur = Some(id);
    while let Some(n) = cur {
        if matches!(destination, Destination::Snap(Some(port)) if port == n) {
            break;
        }
        let top = page.doc.top_layer.contains(&n);
        if let Some(s) = page.styles.get(n) {
            if s.has_transform() {
                let motion = s.has_motion_path().then(|| page.layout.motion_matrix_in_document(&page.doc, n)).flatten();
                if let Some(motion) = motion {
                    m = mat4::mul(&mat4::from_2d(&motion), &m);
                } else if let Some(r) = page.layout_rect_of(n) {
                    m = mat4::mul(&transform(s, r), &m);
                }
            }
            if matches!(destination, Destination::Viewport) && s.position == Position::Sticky {
                let (x, y) = page.layout.sticky_offset_in_document(&page.doc, n, page.page_scroll);
                m = mat4::mul(&mat4::translate(x, y, 0.0), &m);
            }
            if s.position == Position::Fixed {
                let b = if top { page.layout.top_layer_box(&page.doc, n) } else { page.layout.box_of(&page.doc, n) };
                if b.is_some_and(|b| b.fixed) {
                    return m;
                }
            }
        }
        if top { break; }
        cur = page.doc.flat_parent(n);
        if let Some(parent) = cur {
            if let Some(s) = page.styles.get(parent) {
                if s.transform3d.is_some() {
                    if let Some(p) = page.layout.box_of(&page.doc, parent).and_then(|b| b.child_perspective()) {
                        m = mat4::mul(&p, &m);
                    }
                }
                if !s.preserves_3d() {
                    m[8..12].fill(0.0);
                }
            }
        }
    }
    if matches!(destination, Destination::Snap(_)) {
        return m;
    }
    let (x, y) = page.page_scroll;
    if x == 0.0 && y == 0.0 { m } else { mat4::mul(&mat4::translate(-x, -y, 0.0), &m) }
}

struct Boxes {
    rects: Vec<Rect>,
    viewport: Mat4,
}

impl Boxes {
    fn of(page: &Page, node: Node) -> Self {
        let id = node.id;
        if id >= page.doc.nodes.len() { return Self { rects: Vec::new(), viewport: mat4::IDENTITY4 }; }
        if id == Document::ROOT {
            return Self { rects: vec![Rect::new(0.0, 0.0, page.viewport.width, page.viewport.height)], viewport: mat4::IDENTITY4 };
        }
        if let Some(text) = page.doc.text(id) {
            let start = BoundaryPoint { node: id, offset: 0 };
            let end = BoundaryPoint { node: id, offset: text.encode_utf16().count() };
            return Self { rects: page.range_client_rects(start, end), viewport: mat4::IDENTITY4 };
        }
        let mut rects = match node.pseudo {
            Some(p) => page.layout.pseudo_box_rect(id, p).into_iter().collect(),
            None => page.fragment_boxes(id),
        };
        let viewport = rects.first().map_or(mat4::IDENTITY4, |r| to_viewport(page, node, *r));
        adjust_boxes(page, node, &mut rects);
        Self { rects, viewport }
    }

    /// The reference origin is the first fragment, never the union.
    fn local(&self) -> Result<Mat4, Error> {
        let r = self.rects.first().ok_or(Error::NoBox)?;
        Ok(mat4::mul(&self.viewport, &mat4::translate(r.x, r.y, 0.0)))
    }
}

/// A request below content-visibility:hidden needs geometry for boxes
/// omitted from the painted tree. Only that request gets an unskipped
/// measurement. Restore the exact style handles, layout and lookup caches
/// before returning to script, including on unwind.
struct Measurement<'a> {
    page: &'a mut Page,
    hidden: Vec<(NodeId, Rc<ComputedStyle>)>,
    saved: Option<Box<(LayoutTree, crate::incremental::IncrementalState)>>,
}

impl Drop for Measurement<'_> {
    fn drop(&mut self) {
        if let Some(saved) = self.saved.take() {
            (self.page.layout, self.page.incr) = *saved;
        }
        for (id, style) in self.hidden.drain(..) {
            self.page.styles.styles[id] = Some(style);
        }
    }
}

fn measure(page: &mut Page, from: Node, to: Option<Node>) -> (Boxes, Option<Boxes>) {
    let mut m = Measurement { page, hidden: Vec::new(), saved: None };
    for n in [Some(from), to].into_iter().flatten() {
        if n.id >= m.page.doc.nodes.len() { continue; }
        let mut cur = if n.pseudo.is_some() { Some(n.id) } else { m.page.doc.flat_parent(n.id) };
        while let Some(id) = cur {
            if let Some(s) = m.page.styles.styles.get_mut(id).and_then(Option::as_mut).filter(|s| s.content_visibility_hidden) {
                m.hidden.push((id, s.clone()));
                Rc::make_mut(s).content_visibility_hidden = false;
            }
            cur = m.page.doc.flat_parent(id);
        }
    }
    if !m.hidden.is_empty() {
        let p = &mut *m.page;
        let _fonts = rabbithole_style::values::scope_unit_fonts(Some(p.fonts.clone()), rabbithole_style::values::font_unit_skip(&p.styles.font_faces));
        let layout = rabbithole_layout::layout(&LayoutContext {
            doc: &p.doc, styles: &p.styles, fonts: &p.fonts, images: &p.images,
            background_images: &p.background_images, viewport_width: p.viewport.width,
            viewport_height: p.viewport.height, scroll_offsets: &p.scroll_offsets, page_scroll: p.page_scroll,
        });
        m.saved = Some(Box::new((std::mem::replace(&mut p.layout, layout), std::mem::take(&mut p.incr))));
    }
    (Boxes::of(m.page, from), to.map(|n| Boxes::of(m.page, n)))
}

fn ancestry(env: &EngineEnv<'_>, frame: u64) -> Vec<u64> {
    let mut path = vec![frame];
    while let Some(parent) = env.frame_parent(*path.last().unwrap()) {
        if path.contains(&parent) { break; }
        path.push(parent);
    }
    path
}

/// Map a viewport into the nearest common document. Read every owner
/// through the same-origin gate, including intermediate documents even
/// when both endpoint documents have the same origin (A → B → A).
fn embed(env: &mut EngineEnv<'_>, path: &[u64]) -> Result<Mat4, Error> {
    let mut m = mat4::IDENTITY4;
    for pair in path.windows(2) {
        let owner = env.with_frame_layout_mut(Some(pair[1]), |page| {
            let id = page.frames.children.iter().find(|c| c.id == pair[0])?.node;
            let node = Node { id, frame: None, area: Area::Content, pseudo: None };
            Some(measure(page, node, None).0.local())
        }).ok_or(Error::CrossOrigin)??;
        m[8..12].fill(0.0);
        m = mat4::mul(&owner, &m);
    }
    Ok(m)
}

fn project(m: &[f64; 9], [x, y]: [f64; 2]) -> [f64; 2] {
    let w = m[6] * x + m[7] * y + m[8];
    [(m[0] * x + m[1] * y + m[2]) / w, (m[3] * x + m[4] * y + m[5]) / w]
}

pub(crate) fn convert(
    env: &mut EngineEnv<'_>, from: Node, to: Option<Node>, points: Option<&[[f64; 2]]>,
) -> Result<Vec<[f64; 2]>, Error> {
    let local = env.frame_id();
    let a = from.frame.unwrap_or(local);
    let b = to.map_or(a, |n| n.frame.unwrap_or(local));
    let (mut ma, mut mb) = (mat4::IDENTITY4, mat4::IDENTITY4);
    let (source, target) = if a == b {
        env.with_frame_layout_mut(from.frame, |page| Some(measure(page, from, to))).ok_or(Error::CrossOrigin)?
    } else {
        let (p, q) = (ancestry(env, a), ancestry(env, b));
        if let Some((i, j)) = p.iter().enumerate().find_map(|(i, f)| q.iter().position(|g| g == f).map(|j| (i, j))) {
            ma = embed(env, &p[..=i])?;
            mb = embed(env, &q[..=j])?;
        }
        let src = env.with_frame_layout_mut(Some(a), |page| Some(measure(page, from, None).0)).ok_or(Error::CrossOrigin)?;
        let dst = env.with_frame_layout_mut(Some(b), |page| to.map(|n| measure(page, n, None).0)).ok_or(Error::CrossOrigin)?;
        (src, Some(dst))
    };
    if points.is_none() && source.rects.is_empty() { return Ok(Vec::new()); }
    let from_view = if points.is_some() { source.local()? } else { source.viewport };
    let forward = mat4::plane_homography(&mat4::mul(&ma, &from_view));
    let inverse = if let Some(t) = target {
        let plane = mat4::plane_homography(&mat4::mul(&mb, &t.local()?));
        Some(mat4::invert3(&plane).unwrap_or([f64::NAN; 9]))
    } else {
        None
    };
    let map = |p| {
        let projected = project(&forward, p);
        inverse.as_ref().map_or(projected, |m| project(m, projected))
    };
    if let Some(points) = points {
        return Ok(points.iter().copied().map(map).collect());
    }
    let mut out = Vec::with_capacity(source.rects.len() * 4);
    for r in source.rects {
        let [x, y, right, bottom] = [r.x, r.y, r.right(), r.bottom()].map(f64::from);
        out.extend([[x, y], [right, y], [right, bottom], [x, bottom]].map(map));
    }
    Ok(out)
}

/// The transform from the border box of `node` (origin at its top left
/// corner, `rect` in document coordinates) to the viewport, ancestors'
/// transforms and the page scroll included, as a 2D matrix.
pub(crate) fn border_box_to_viewport(page: &Page, node: NodeId, rect: Rect) -> [f32; 6] {
    let m = ancestor_transform(page, node, mat4::IDENTITY4, Destination::Viewport);
    mat4::flatten_2d(&mat4::mul(&m, &mat4::translate(rect.x, rect.y, 0.0)))
}
