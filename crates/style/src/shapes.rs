//! Geometry of `<basic-shape>` values (CSS Shapes 1/2): a shape resolved
//! in its reference box as a path.

use crate::computed::{BasicShape, ControlAnchor, ControlPoint, Length, ShapeCommand, ShapeRadius};
use rabbithole_gfx::path::{clamp_radii, ellipse_path, rounded_rect_path};
use rabbithole_gfx::{FillRule, PathSeg, Point, Radii, Rect};

fn res(l: Length, base: f32) -> f32 {
    l.resolve_or_zero(base)
}

/// Corner radii of a rectangle shape `r`: percentages resolve against the
/// reference box `rb`, then overlapping radii are scaled down.
fn radii_in(radii: &[(Length, Length); 4], r: Rect, rb: Rect) -> Radii {
    let mut out = [(0.0, 0.0); 4];
    for i in 0..4 {
        out[i] = (res(radii[i].0, rb.w).max(0.0), res(radii[i].1, rb.h).max(0.0));
    }
    clamp_radii(r, out)
}

/// A rectangle shape `r` with its radii.
fn rect_shape(r: Rect, radii: &[(Length, Length); 4], rb: Rect) -> (Rect, Radii) {
    (r, radii_in(radii, r, rb))
}

/// The shapes that are rounded rectangles (`inset()`, `xywh()`, `rect()`,
/// `circle()`, `ellipse()`) as their rectangle and corner radii, resolved in
/// the reference box `rb`; `None` for the others.
pub fn basic_shape_rounded(shape: &BasicShape, rb: Rect) -> Option<(Rect, Radii)> {
    let (w, h) = (rb.w, rb.h);
    Some(match shape {
        BasicShape::Inset { insets, radii } => {
            let (mut t, mut r, mut bo, mut l) = (res(insets[0], h), res(insets[1], w), res(insets[2], h), res(insets[3], w));
            // Insets adding up to more than the box are scaled down.
            if l + r > w && l + r > 0.0 {
                let f = w / (l + r);
                l *= f;
                r *= f;
            }
            if t + bo > h && t + bo > 0.0 {
                let f = h / (t + bo);
                t *= f;
                bo *= f;
            }
            let rr = Rect::new(rb.x + l, rb.y + t, (w - l - r).max(0.0), (h - t - bo).max(0.0));
            rect_shape(rr, radii, rb)
        }
        BasicShape::Xywh { x, y, w: rw, h: rh, radii } => {
            let rr = Rect::new(rb.x + res(*x, w), rb.y + res(*y, h), res(*rw, w).max(0.0), res(*rh, h).max(0.0));
            rect_shape(rr, radii, rb)
        }
        BasicShape::Rect { edges, radii } => {
            let edge = |l: Length, base: f32, auto: f32| if l.is_auto() { auto } else { res(l, base) };
            let top = edge(edges[0], h, 0.0);
            let right = edge(edges[1], w, w);
            let bottom = edge(edges[2], h, h);
            let left = edge(edges[3], w, 0.0);
            let rr = Rect::new(rb.x + left, rb.y + top, (right - left).max(0.0), (bottom - top).max(0.0));
            rect_shape(rr, radii, rb)
        }
        BasicShape::Circle { r, at } => {
            let (cx, cy) = (res(at.0, w), res(at.1, h));
            let (dl, dr, dt, db) = (cx.abs(), (w - cx).abs(), cy.abs(), (h - cy).abs());
            let corners = [(dl, dt), (dr, dt), (dl, db), (dr, db)].map(|(a, b)| a.hypot(b));
            let radius = match r {
                ShapeRadius::Len(l) => res(*l, w.hypot(h) / std::f32::consts::SQRT_2),
                ShapeRadius::ClosestSide => dl.min(dr).min(dt).min(db),
                ShapeRadius::FarthestSide => dl.max(dr).max(dt).max(db),
                ShapeRadius::ClosestCorner => corners.into_iter().fold(f32::INFINITY, f32::min),
                ShapeRadius::FarthestCorner => corners.into_iter().fold(0.0, f32::max),
            }
            .max(0.0);
            ellipse_box(rb.x + cx, rb.y + cy, radius, radius)
        }
        BasicShape::Ellipse { rx, ry, at } => {
            let (cx, cy) = (res(at.0, w), res(at.1, h));
            let (dl, dr, dt, db) = (cx.abs(), (w - cx).abs(), cy.abs(), (h - cy).abs());
            let corners = [(dl, dt), (dr, dt), (dl, db), (dr, db)].map(|(a, b)| a.hypot(b));
            let side = |r: &ShapeRadius, a: f32, b: f32, base: f32| -> f32 {
                match r {
                    ShapeRadius::Len(l) => res(*l, base),
                    ShapeRadius::ClosestSide => a.min(b),
                    ShapeRadius::FarthestSide => a.max(b),
                    // Corner keywords: the distance to the closest /
                    // farthest corner of the box, for either radius.
                    ShapeRadius::ClosestCorner => corners.into_iter().fold(f32::INFINITY, f32::min),
                    ShapeRadius::FarthestCorner => corners.into_iter().fold(0.0, f32::max),
                }
            };
            ellipse_box(rb.x + cx, rb.y + cy, side(rx, dl, dr, w).max(0.0), side(ry, dt, db, h).max(0.0))
        }
        _ => return None,
    })
}

fn ellipse_box(cx: f32, cy: f32, rx: f32, ry: f32) -> (Rect, Radii) {
    (Rect::new(cx - rx, cy - ry, 2.0 * rx, 2.0 * ry), [(rx, ry); 4])
}

/// A basic shape resolved in the reference box `rb`.
pub fn basic_shape_path(shape: &BasicShape, rb: Rect) -> (Vec<PathSeg>, FillRule) {
    let (w, h) = (rb.w, rb.h);
    let rule = |evenodd: bool| if evenodd { FillRule::EvenOdd } else { FillRule::NonZero };
    if let Some((r, radii)) = basic_shape_rounded(shape, rb) {
        let path = if matches!(shape, BasicShape::Circle { .. } | BasicShape::Ellipse { .. }) {
            ellipse_path(Point::new(r.x + r.w / 2.0, r.y + r.h / 2.0), r.w / 2.0, r.h / 2.0)
        } else {
            rounded_rect_path(r, radii)
        };
        return (path, FillRule::NonZero);
    }
    match shape {
        BasicShape::Polygon { evenodd, points, round } => {
            let pts: Vec<Point> = points.iter().map(|(x, y)| Point::new(rb.x + res(*x, w), rb.y + res(*y, h))).collect();
            (polygon_path(&pts, *round), rule(*evenodd))
        }
        BasicShape::Path { evenodd, path, .. } => (translate_path(path, rb.x, rb.y), rule(*evenodd)),
        BasicShape::Shape { evenodd, from, cmds } => (shape_fn_path(*from, cmds, rb), rule(*evenodd)),
        _ => (Vec::new(), FillRule::NonZero),
    }
}

/// A polygon, its corners rounded by `round` (clamped to half of the
/// adjacent edges).
fn polygon_path(pts: &[Point], round: f32) -> Vec<PathSeg> {
    let n = pts.len();
    let mut p = Vec::with_capacity(n + 2);
    if n == 0 {
        return p;
    }
    if round <= 0.0 || n < 3 {
        p.push(PathSeg::MoveTo(pts[0]));
        for q in &pts[1..] {
            p.push(PathSeg::LineTo(*q));
        }
        p.push(PathSeg::Close);
        return p;
    }
    for i in 0..n {
        let (a, v, b) = (pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]);
        let (ux, uy) = (a.x - v.x, a.y - v.y);
        let (wx, wy) = (b.x - v.x, b.y - v.y);
        let (lu, lw) = (ux.hypot(uy), wx.hypot(wy));
        let corner = if lu > 0.0 && lw > 0.0 {
            let cos = ((ux * wx + uy * wy) / (lu * lw)).clamp(-1.0, 1.0);
            let theta = cos.acos();
            let t = (theta / 2.0).tan();
            if t > 1e-4 && theta < std::f32::consts::PI - 1e-4 {
                let d = (round / t).min(lu / 2.0).min(lw / 2.0);
                let r = d * t;
                let p1 = Point::new(v.x + ux / lu * d, v.y + uy / lu * d);
                let p2 = Point::new(v.x + wx / lw * d, v.y + wy / lw * d);
                // Turning direction decides the arc sweep.
                let cross = (v.x - a.x) * (b.y - v.y) - (v.y - a.y) * (b.x - v.x);
                Some((p1, p2, r, cross > 0.0))
            } else {
                None
            }
        } else {
            None
        };
        let (start, seg) = match corner {
            Some((p1, p2, r, sweep)) => (p1, Some(PathSeg::ArcTo { rx: r, ry: r, rotation: 0.0, large_arc: false, sweep, to: p2 })),
            None => (v, None),
        };
        p.push(if i == 0 { PathSeg::MoveTo(start) } else { PathSeg::LineTo(start) });
        if let Some(s) = seg {
            p.push(s);
        }
    }
    p.push(PathSeg::Close);
    p
}

fn shift(p: Point, dx: f32, dy: f32) -> Point {
    Point::new(p.x + dx, p.y + dy)
}

/// `path` translated by (dx, dy).
pub fn translate_path(path: &[PathSeg], dx: f32, dy: f32) -> Vec<PathSeg> {
    path.iter()
        .map(|s| match *s {
            PathSeg::MoveTo(p) => PathSeg::MoveTo(shift(p, dx, dy)),
            PathSeg::LineTo(p) => PathSeg::LineTo(shift(p, dx, dy)),
            PathSeg::QuadTo(a, p) => PathSeg::QuadTo(shift(a, dx, dy), shift(p, dx, dy)),
            PathSeg::CubicTo(a, b, p) => PathSeg::CubicTo(shift(a, dx, dy), shift(b, dx, dy), shift(p, dx, dy)),
            PathSeg::ArcTo { rx, ry, rotation, large_arc, sweep, to } => PathSeg::ArcTo { rx, ry, rotation, large_arc, sweep, to: shift(to, dx, dy) },
            PathSeg::Close => PathSeg::Close,
        })
        .collect()
}

/// `shape()` commands to a path (CSS Shapes 2 §4.2).
fn shape_fn_path(from: (Length, Length), cmds: &[ShapeCommand], rb: Rect) -> Vec<PathSeg> {
    let (w, h) = (rb.w, rb.h);
    let o = |x: f32, y: f32| Point::new(rb.x + x, rb.y + y);
    let pos = |x: Length, y: Length| (res(x, w), res(y, h));
    let start = pos(from.0, from.1);
    let mut path = vec![PathSeg::MoveTo(o(start.0, start.1))];
    // Current point and subpath start, box-relative.
    let mut cur = start;
    let mut sub = start;
    // Second control point of the previous curve (for `smooth`).
    let mut last_ctrl: Option<(f32, f32)> = None;
    let end = |by: bool, cur: (f32, f32), x: Length, y: Length| {
        let (px, py) = pos(x, y);
        if by { (cur.0 + px, cur.1 + py) } else { (px, py) }
    };
    let ctrl = |c: &ControlPoint, s: (f32, f32), e: (f32, f32)| {
        let (px, py) = pos(c.x, c.y);
        match c.anchor {
            ControlAnchor::Origin => (px, py),
            ControlAnchor::Start => (s.0 + px, s.1 + py),
            ControlAnchor::End => (e.0 + px, e.1 + py),
        }
    };
    for c in cmds {
        let mut ctrl_out = None;
        match c {
            ShapeCommand::Move { by, x, y } => {
                cur = end(*by, cur, *x, *y);
                sub = cur;
                path.push(PathSeg::MoveTo(o(cur.0, cur.1)));
            }
            ShapeCommand::Line { by, x, y } => {
                cur = end(*by, cur, *x, *y);
                path.push(PathSeg::LineTo(o(cur.0, cur.1)));
            }
            ShapeCommand::HLine { by, x } => {
                let v = res(*x, w);
                cur.0 = if *by { cur.0 + v } else { v };
                path.push(PathSeg::LineTo(o(cur.0, cur.1)));
            }
            ShapeCommand::VLine { by, y } => {
                let v = res(*y, h);
                cur.1 = if *by { cur.1 + v } else { v };
                path.push(PathSeg::LineTo(o(cur.0, cur.1)));
            }
            ShapeCommand::Curve { by, x, y, c1, c2 } => {
                let e = end(*by, cur, *x, *y);
                let a = ctrl(c1, cur, e);
                match c2 {
                    Some(c2) => {
                        let b = ctrl(c2, cur, e);
                        path.push(PathSeg::CubicTo(o(a.0, a.1), o(b.0, b.1), o(e.0, e.1)));
                        ctrl_out = Some(b);
                    }
                    None => {
                        path.push(PathSeg::QuadTo(o(a.0, a.1), o(e.0, e.1)));
                        ctrl_out = Some(a);
                    }
                }
                cur = e;
            }
            ShapeCommand::Smooth { by, x, y, c } => {
                let e = end(*by, cur, *x, *y);
                // Reflection of the previous control point.
                let a = match last_ctrl {
                    Some(p) => (2.0 * cur.0 - p.0, 2.0 * cur.1 - p.1),
                    None => cur,
                };
                match c {
                    Some(c) => {
                        let b = ctrl(c, cur, e);
                        path.push(PathSeg::CubicTo(o(a.0, a.1), o(b.0, b.1), o(e.0, e.1)));
                        ctrl_out = Some(b);
                    }
                    None => {
                        path.push(PathSeg::QuadTo(o(a.0, a.1), o(e.0, e.1)));
                        ctrl_out = Some(a);
                    }
                }
                cur = e;
            }
            ShapeCommand::Arc { by, x, y, rx, ry, cw, large, rotation } => {
                let e = end(*by, cur, *x, *y);
                let (erx, ery) = match ry {
                    Some(ry) => (res(*rx, w), res(*ry, h)),
                    None => {
                        let r = res(*rx, w.hypot(h) / std::f32::consts::SQRT_2);
                        (r, r)
                    }
                };
                path.push(PathSeg::ArcTo { rx: erx, ry: ery, rotation: *rotation, large_arc: *large, sweep: *cw, to: o(e.0, e.1) });
                cur = e;
            }
            ShapeCommand::Close => {
                path.push(PathSeg::Close);
                cur = sub;
            }
        }
        last_ctrl = ctrl_out;
    }
    path
}


/// Bézier approximation constant for a quarter ellipse.
const KAPPA: f32 = 0.552_284_8;

/// The inner border edge of a shaped box: its outer edge (a closed,
/// clockwise polyline) offset inwards by the border widths (`[top, right,
/// bottom, left]`), each edge by the widths of the sides it faces.
pub fn inset_contour(points: &[Point], widths: [f32; 4]) -> Vec<Point> {
    let n = points.len();
    if n < 3 {
        return Vec::new();
    }
    // Drop repeated points (zero-length edges have no normal).
    let mut pts: Vec<Point> = Vec::with_capacity(n);
    for &p in points {
        if pts.last().is_none_or(|q: &Point| (q.x - p.x).abs() > 1e-4 || (q.y - p.y).abs() > 1e-4) {
            pts.push(p);
        }
    }
    while pts.len() > 1 && (pts[0].x - pts[pts.len() - 1].x).abs() <= 1e-4 && (pts[0].y - pts[pts.len() - 1].y).abs() <= 1e-4 {
        pts.pop();
    }
    let n = pts.len();
    if n < 3 {
        return Vec::new();
    }
    // Each edge as (point on the offset line, direction).
    let edges: Vec<(Point, Point)> = (0..n)
        .map(|i| {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            let len = ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt();
            let d = Point::new((b.x - a.x) / len, (b.y - a.y) / len);
            // Inward normal of a clockwise contour (y down).
            let nrm = Point::new(-d.y, d.x);
            let wx = if nrm.x > 0.0 { widths[3] } else { widths[1] };
            let wy = if nrm.y > 0.0 { widths[0] } else { widths[2] };
            let w = ((nrm.x * wx).powi(2) + (nrm.y * wy).powi(2)).sqrt();
            (Point::new(a.x + nrm.x * w, a.y + nrm.y * w), d)
        })
        .collect();
    (0..n)
        .map(|i| {
            let (p0, d0) = edges[(i + n - 1) % n];
            let (p1, d1) = edges[i];
            // Intersection of the two offset lines (their shared end when
            // they are parallel).
            let cross = d0.x * d1.y - d0.y * d1.x;
            if cross.abs() < 1e-6 {
                return p1;
            }
            let t = ((p1.x - p0.x) * d1.y - (p1.y - p0.y) * d1.x) / cross;
            Point::new(p0.x + d0.x * t, p0.y + d0.y * t)
        })
        .collect()
}

/// A superellipse corner from `s` to `e` around the inner point `o`
/// (CSS Borders 4 §5.2): the points `o + (s - o)·a + (e - o)·b` with
/// `a^c + b^c = 1`, `c = 2^K`; concave curves (`K < 0`) mirror the convex
/// curve of `-K` towards the corner.
fn superellipse_corner(p: &mut Vec<PathSeg>, s: Point, e: Point, o: Point, k: f32) {
    let at = |a: f32, b: f32| Point::new(o.x + (s.x - o.x) * a + (e.x - o.x) * b, o.y + (s.y - o.y) * a + (e.y - o.y) * b);
    let c = 2f32.powf(k.abs());
    const STEPS: usize = 64;
    for i in 1..=STEPS {
        // Sample by angle for an even spread along the curve.
        let th = i as f32 / STEPS as f32 * std::f32::consts::FRAC_PI_2;
        let (cs, sn) = (th.cos(), th.sin());
        let a = cs.signum() * cs.abs().powf(2.0 / c);
        let b = sn.signum() * sn.abs().powf(2.0 / c);
        let (a, b) = if k < 0.0 { (1.0 - b, 1.0 - a) } else { (a, b) };
        p.push(PathSeg::LineTo(if i == STEPS { e } else { at(a, b) }));
    }
}

/// The outer edge of a box with shaped corners, clockwise from the
/// top-left corner's end.
pub fn corner_shaped_path(rect: Rect, radii: Radii, shapes: [crate::computed::CornerShape; 4]) -> Vec<PathSeg> {
    // (The one kind of curve that only the general construction draws.)
    if shapes.iter().any(|c| c.parameter() > -1.0 && c.parameter() < 0.0) {
        return inset_corner_path(rect, radii, rect, shapes);
    }
    superellipse_path(rect, radii, shapes)
}

/// The box with a superellipse at each corner. A float's shape uses it as
/// it is, also at the margin box, whose radii have grown already.
pub fn superellipse_path(rect: Rect, radii: Radii, shapes: [crate::computed::CornerShape; 4]) -> Vec<PathSeg> {
    let r = clamp_radii(rect, radii);
    let (x0, y0, x1, y1) = (rect.x, rect.y, rect.right(), rect.bottom());
    // (start, corner, end) of each corner, clockwise.
    let corners = [
        (Point::new(x0, y0 + r[0].1), Point::new(x0, y0), Point::new(x0 + r[0].0, y0)),
        (Point::new(x1 - r[1].0, y0), Point::new(x1, y0), Point::new(x1, y0 + r[1].1)),
        (Point::new(x1, y1 - r[2].1), Point::new(x1, y1), Point::new(x1 - r[2].0, y1)),
        (Point::new(x0 + r[3].0, y1), Point::new(x0, y1), Point::new(x0, y1 - r[3].1)),
    ];
    corner_path(corners, shapes)
}

/// The edge of a box with shaped corners at another box `target` around or
/// inside its border box (CSS Borders 4, "Creating a corner path"): each
/// corner curve moves along the normals of its two ends. Simply changing
/// the radii moves a concave edge in the wrong direction.
pub fn inset_corner_path(border: Rect, radii: Radii, target: Rect, shapes: [crate::CornerShape; 4]) -> Vec<PathSeg> {
    if target.is_empty() { return Vec::new(); }
    let r = clamp_radii(border, radii);
    let (left, top) = (target.x - border.x, target.y - border.y);
    let (right, bottom) = (border.right() - target.right(), border.bottom() - target.bottom());
    let at = Point::new;
    // Clockwise, each from its start to its end: the target's corner, the
    // directions from there to the start and to the end of the curve, the
    // radius along the second and the first, and the insets of the side of
    // the start and of the end.
    let (tl, tr) = (at(target.x, target.y), at(target.right(), target.y));
    let (br, bl) = (at(target.right(), target.bottom()), at(target.x, target.bottom()));
    let insets = |c: usize, x: f32, y: f32| (corner_inset(border, r[c], x, r[c].0), corner_inset(border, r[c], y, r[c].1));
    let (tlx, tly) = insets(0, left, top);
    let (trx, try_) = insets(1, right, top);
    let (brx, bry) = insets(2, right, bottom);
    let (blx, bly) = insets(3, left, bottom);
    let corners = [
        (tl, (0.0, 1.0), (1.0, 0.0), r[0].0, r[0].1, tlx, tly),
        (tr, (-1.0, 0.0), (0.0, 1.0), r[1].1, r[1].0, try_, trx),
        (br, (0.0, -1.0), (-1.0, 0.0), r[2].0, r[2].1, brx, bry),
        (bl, (1.0, 0.0), (0.0, -1.0), r[3].1, r[3].0, bly, blx),
    ];
    let mut points = Vec::new();
    // What each shaped corner cuts off the target box.
    let mut cuts: Vec<Vec<Point>> = Vec::new();
    for (i, (t, to_start, to_end, start_radius, end_radius, start_inset, end_inset)) in corners.into_iter().enumerate() {
        let curve = offset_corner(start_radius, end_radius, start_inset, end_inset, shapes[i].parameter());
        if curve.is_empty() {
            points.push(t);
            continue;
        }
        let from = points.len();
        points.extend(curve.into_iter().map(|(a, b)| at(t.x + to_start.0 * a + to_end.0 * b, t.y + to_start.1 * a + to_end.1 * b)));
        let mut cut = points[from..].to_vec();
        cut.push(t);
        cuts.push(cut);
    }
    let bounds = |cut: &[Point]| {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
        for p in cut {
            (x0, y0, x1, y1) = (x0.min(p.x), y0.min(p.y), x1.max(p.x), y1.max(p.y));
        }
        Rect::new(x0, y0, x1 - x0, y1 - y0).intersect(&target)
    };
    let boxes: Vec<Rect> = cuts.iter().map(|c| bounds(c)).collect();
    let meet = |a: &Rect, b: &Rect| {
        let both = a.intersect(b);
        both.w > 0.01 && both.h > 0.01
    };
    if (1..boxes.len()).any(|i| boxes[..i].iter().any(|b| meet(b, &boxes[i]))) {
        return rect_without(target, &cuts);
    }
    // The ends of a curve can lie outside the target box, e.g. those of
    // bevels and scoops: intersect the actual segments with its sides.
    let mut clipped = Vec::with_capacity(points.len() + 4);
    for (a, b, d) in [(1.0, 0.0, target.x), (-1.0, 0.0, -target.right()),
                      (0.0, 1.0, target.y), (0.0, -1.0, -target.bottom())] {
        let distance = |p: Point| a * p.x + b * p.y - d;
        let Some(mut prev) = points.last().copied() else { return Vec::new(); };
        let mut from = distance(prev);
        clipped.clear();
        for &p in &points {
            let to = distance(p);
            if (from >= 0.0) != (to >= 0.0) {
                let t = from / (from - to);
                clipped.push(Point::new(prev.x + (p.x - prev.x) * t, prev.y + (p.y - prev.y) * t));
            }
            if to >= 0.0 { clipped.push(p); }
            prev = p;
            from = to;
        }
        std::mem::swap(&mut points, &mut clipped);
    }
    let mut path = Vec::with_capacity(points.len() + 1);
    push_polygon(&mut path, &points);
    path
}

fn push_polygon(path: &mut Vec<PathSeg>, points: &[Point]) {
    if let Some((first, rest)) = points.split_first() {
        path.push(PathSeg::MoveTo(*first));
        path.extend(rest.iter().copied().map(PathSeg::LineTo));
        path.push(PathSeg::Close);
    }
}

/// How far a side moves in at a corner of radii `radii`, `radius` being the
/// one along that inset. Outwards, a small radius grows less than the box,
/// so that a nearly sharp corner stays so (CSS Backgrounds 3 §6.1.1).
fn corner_inset(border: Rect, radii: (f32, f32), inset: f32, radius: f32) -> f32 {
    let outset = -inset;
    let coverage = 2.0 * (radii.0 / border.w).min(radii.1 / border.h);
    if outset <= 0.0 || radius > outset || coverage > 1.0 {
        return inset;
    }
    let ratio = radius / outset;
    -(outset * (1.0 - (1.0 - ratio).powi(3) * (1.0 - coverage.powi(3))))
}

/// The coordinate of the middle of a unit superellipse corner, from its
/// outer corner.
fn half_corner(k: f32) -> f32 {
    let half = 0.5_f32.powf((-k.abs()).exp2());
    if k < 0.0 { 1.0 - half } else { half }
}

/// One corner curve moved in by `start_inset` and `end_inset`, as distances
/// from the corner of the target box towards the start and towards the end.
/// Empty: the corner is sharp.
fn offset_corner(start_radius: f32, end_radius: f32, start_inset: f32, end_inset: f32, k: f32) -> Vec<(f32, f32)> {
    let (sr, er, si, ei) = (start_radius, end_radius, start_inset, end_inset);
    if sr <= 0.0 || er <= 0.0 || k == f32::INFINITY { return Vec::new(); }
    let diff = (ei - si).clamp(-sr, er);
    if k <= 0.0 && (diff == -sr || diff == er) { return Vec::new(); }
    // The normals at both ends: those of the quadratic curve through the
    // middle of the corner.
    let control = (half_corner(k) / (std::f32::consts::SQRT_2 - 1.0) - std::f32::consts::FRAC_1_SQRT_2).clamp(0.0, 1.0);
    let mut start_control = control;
    if diff != 0.0 {
        let root = (sr * sr + er * er - diff * diff).max(0.0).sqrt();
        let nx = er * diff + sr * root;
        let ny = -sr * diff + er * root;
        let bevel = sr * ny / (sr * ny + er * nx);
        start_control = if k < 0.0 { bevel * 2.0 * control } else { 1.0 - (1.0 - bevel) * 2.0 * (1.0 - control) };
    }
    let end_control = 2.0 * control - start_control;
    let normal = |a: f32, b: f32| {
        let len = a.hypot(b);
        if len > 0.0 { (a / len, b / len) } else { (0.0, 0.0) }
    };
    let sn = normal((1.0 - start_control) * sr, start_control * er);
    let en = normal(end_control * sr, (1.0 - end_control) * er);
    let mut start = (er - ei + sn.0 * si, sn.1 * si - si);
    let mut end = (en.0 * ei - ei, sr - si + en.1 * ei);
    // Outwards, straight lines along the tangents reach the new sides.
    let (mut miter_start, mut miter_end) = (start, end);
    let (st, et) = ((-sn.1, sn.0), (-en.1, en.0));
    if si < 0.0 {
        if st.1.abs() >= 1e-6 { miter_start = (start.0 - st.0 * start.1 / st.1, 0.0); }
        if k >= 0.0 { start = miter_start; }
    }
    if ei < 0.0 {
        if et.0.abs() >= 1e-6 { miter_end = (0.0, end.1 - et.1 * end.0 / et.0); }
        if k >= 0.0 { end = miter_end; }
    }
    let mut out = vec![miter_start];
    // A deep concave corner grown past itself keeps only the two lines.
    if k < 0.0 && si < 0.0 && ei < 0.0 && (-ei >= sr || -si >= er) {
        if let Some(p) = segment_crossing((miter_start, start), (miter_end, end)) {
            out.extend([p, miter_end]);
            return out;
        }
    }
    if k == f32::NEG_INFINITY {
        out.extend([start, (start.0, end.1), end]);
    } else if k != 0.0 {
        // Points `c + (end - c)·x + (start - c)·y`: around the inner point
        // of a convex corner and the outer one of a concave one. A shallow
        // concave curve is the conic that touches both tangents.
        let shallow = k > -1.0 && k < 0.0;
        let c = if shallow { line_crossing((start, st), (end, et)).unwrap_or(start) } else if k < 0.0 { (end.0, start.1) } else { (start.0, end.1) };
        let n = k.abs().exp2();
        const STEPS: usize = 64;
        out.extend((0..=STEPS).map(|i| {
            // Sample by angle for an even spread along the curve.
            let (sin, cos) = (i as f32 / STEPS as f32 * std::f32::consts::FRAC_PI_2).sin_cos();
            let (x, y) = if shallow { (1.0 - cos, 1.0 - sin) } else { (sin.max(0.0).powf(2.0 / n), cos.max(0.0).powf(2.0 / n)) };
            (c.0 + (end.0 - c.0) * x + (start.0 - c.0) * y, c.1 + (end.1 - c.1) * x + (start.1 - c.1) * y)
        }));
    }
    out.push(miter_end);
    out
}

type Pair = (f32, f32);

/// Where the lines through `a` and `b` (a point and a direction) cross.
fn line_crossing((a, ad): (Pair, Pair), (b, bd): (Pair, Pair)) -> Option<Pair> {
    let cross = ad.0 * bd.1 - ad.1 * bd.0;
    if cross.abs() < 1e-6 { return None; }
    let t = ((b.0 - a.0) * bd.1 - (b.1 - a.1) * bd.0) / cross;
    Some((a.0 + ad.0 * t, a.1 + ad.1 * t))
}

/// Where one of two segments crosses the line of the other.
fn segment_crossing((a0, a1): (Pair, Pair), (b0, b1): (Pair, Pair)) -> Option<Pair> {
    let (a, b) = ((a1.0 - a0.0, a1.1 - a0.1), (b1.0 - b0.0, b1.1 - b0.1));
    let cross = a.0 * b.1 - a.1 * b.0;
    if cross.abs() < 1e-6 { return None; }
    let d = (b0.0 - a0.0, b0.1 - a0.1);
    let (s, t) = ((d.0 * b.1 - d.1 * b.0) / cross, (d.0 * a.1 - d.1 * a.0) / cross);
    if (0.0..=1.0).contains(&s) {
        Some((a0.0 + a.0 * s, a0.1 + a.1 * s))
    } else if (0.0..=1.0).contains(&t) {
        Some((b0.0 + b.0 * t, b0.1 + b.1 * t))
    } else {
        None
    }
}

/// `rect` without the polygons `cuts`, which overlap: horizontal bands
/// between their vertices and crossings, each split into trapezoids.
fn rect_without(rect: Rect, cuts: &[Vec<Point>]) -> Vec<PathSeg> {
    let edges: Vec<Vec<(Point, Point)>> = cuts.iter()
        .map(|c| (0..c.len()).map(|i| (c[i], c[(i + 1) % c.len()])).filter(|(a, b)| a.y != b.y).collect())
        .collect();
    let mut ys = vec![rect.y, rect.bottom()];
    ys.extend(cuts.iter().flatten().map(|p| p.y));
    for (i, a) in edges.iter().enumerate() {
        for &(a0, a1) in a {
            for &(b0, b1) in edges[..i].iter().flatten() {
                if a0.y.max(a1.y) < b0.y.min(b1.y) || b0.y.max(b1.y) < a0.y.min(a1.y) || a0.x.max(a1.x) < b0.x.min(b1.x) || b0.x.max(b1.x) < a0.x.min(a1.x) {
                    continue;
                }
                ys.extend(line_crossing(((a0.x, a0.y), (a1.x - a0.x, a1.y - a0.y)), ((b0.x, b0.y), (b1.x - b0.x, b1.y - b0.y))).map(|p| p.1));
            }
            // (And where an edge leaves the box sideways.)
            for x in [rect.x, rect.right()] {
                if (a0.x < x) != (a1.x < x) {
                    ys.push(a0.y + (a1.y - a0.y) * (x - a0.x) / (a1.x - a0.x));
                }
            }
        }
    }
    ys.retain(|y| *y >= rect.y && *y <= rect.bottom());
    ys.sort_by(f32::total_cmp);
    ys.dedup_by(|a, b| *a - *b < 1e-3);
    let x_at = |(a, b): (Point, Point), y: f32| (a.x + (b.x - a.x) * (y - a.y) / (b.y - a.y)).clamp(rect.x, rect.right());
    let mut path = Vec::new();
    for band in ys.windows(2) {
        let (y0, y1) = (band[0], band[1]);
        let mid = (y0 + y1) * 0.5;
        // (left, right) sides of what is cut off, as (x at y0, x at y1).
        let mut gone: Vec<(Pair, Pair)> = Vec::new();
        for poly in &edges {
            let mut sides: Vec<Pair> = poly.iter().filter(|(a, b)| (a.y < mid) != (b.y < mid)).map(|&e| (x_at(e, y0), x_at(e, y1))).collect();
            sides.sort_by(|a, b| (a.0 + a.1).total_cmp(&(b.0 + b.1)));
            gone.extend(sides.chunks_exact(2).map(|c| (c[0], c[1])));
        }
        gone.sort_by(|a, b| (a.0.0 + a.0.1).total_cmp(&(b.0.0 + b.0.1)));
        let mut from = (rect.x, rect.x);
        let mut keep = |a: Pair, b: Pair| {
            if a.0 + a.1 < b.0 + b.1 {
                push_polygon(&mut path, &[Point::new(a.0, y0), Point::new(b.0, y0), Point::new(b.1, y1), Point::new(a.1, y1)]);
            }
        };
        for (l, r) in gone {
            keep(from, l);
            if r.0 + r.1 > from.0 + from.1 { from = r; }
        }
        keep(from, (rect.right(), rect.right()));
    }
    path
}

/// How much smaller radii `r` of a `w` by `h` box have to be so that no two
/// opposite corners overlap, when one of them is concave: their convex
/// hulls may only touch (CSS Borders 4, "Constraining radii").
pub fn opposite_corner_scale(w: f32, h: f32, r: Radii, shapes: [crate::CornerShape; 4]) -> f32 {
    let mut scale: f32 = 1.0;
    for (a, b) in [(0, 2), (1, 3)] {
        let k = [shapes[a].parameter(), shapes[b].parameter()];
        let (ra, rb) = (r[a], r[b]);
        if k[0] >= 0.0 && k[1] >= 0.0 || [ra.0, ra.1, rb.0, rb.1].iter().any(|v| *v <= 0.0) {
            continue;
        }
        // The hull of a corner is `u <= 1, v <= 1, u + v <= 1 + c` in its
        // radii. Boxes scaled by s are apart when the way from one corner to
        // the other is outside the sum of both hulls.
        let c = k.map(|k| if k < 0.0 { 1.0 - 2.0 * half_corner(k) } else { 0.0 });
        let reach = |(rx, ry): (f32, f32), c: f32, n: (f32, f32)| {
            let (x, y) = (rx * n.0, ry * n.1);
            (x + c * y).max(c * x + y)
        };
        let apart = [(1.0, 0.0), (0.0, 1.0), (1.0 / ra.0, 1.0 / ra.1), (1.0 / rb.0, 1.0 / rb.1)].into_iter()
            .map(|n| (w * n.0 + h * n.1) / (reach(ra, c[0], n) + reach(rb, c[1], n)))
            .fold(0.0, f32::max);
        scale = scale.min(apart);
    }
    scale
}

fn corner_path(corners: [(Point, Point, Point); 4], shapes: [crate::CornerShape; 4]) -> Vec<PathSeg> {
    use crate::computed::CornerShape;
    let lerp = |a: Point, b: Point, t: f32| Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
    let mut p = vec![PathSeg::MoveTo(corners[0].2)];
    for i in [1, 2, 3, 0] {
        let (s, c, e) = corners[i];
        p.push(PathSeg::LineTo(s));
        if s == c || e == c {
            p.push(PathSeg::LineTo(c));
            p.push(PathSeg::LineTo(e));
            continue;
        }
        // The corner's inner point (centre of the round corner).
        let o = Point::new(s.x + e.x - c.x, s.y + e.y - c.y);
        match shapes[i] {
            CornerShape::Round => p.push(PathSeg::CubicTo(lerp(s, c, KAPPA), lerp(e, c, KAPPA), e)),
            CornerShape::Square => {
                p.push(PathSeg::LineTo(c));
                p.push(PathSeg::LineTo(e));
            }
            CornerShape::Bevel => p.push(PathSeg::LineTo(e)),
            CornerShape::Notch => {
                p.push(PathSeg::LineTo(o));
                p.push(PathSeg::LineTo(e));
            }
            CornerShape::Scoop => p.push(PathSeg::CubicTo(lerp(s, o, KAPPA), lerp(e, o, KAPPA), e)),
            shape => superellipse_corner(&mut p, s, e, o, shape.parameter()),
        }
    }
    p.push(PathSeg::Close);
    p
}

#[cfg(test)]
mod corner_tests {
    use super::*;
    use crate::CornerShape::{Bevel, Notch, Round, Scoop, Squircle};

    fn points(path: &[PathSeg]) -> Vec<(f32, f32)> {
        path.iter().filter_map(|s| match s {
            PathSeg::MoveTo(p) | PathSeg::LineTo(p) => Some((p.x, p.y)),
            _ => None,
        }).collect()
    }

    fn has(path: &[PathSeg], x: f32, y: f32) -> bool {
        points(path).iter().any(|p| (p.0 - x).abs() < 0.01 && (p.1 - y).abs() < 0.01)
    }

    #[test]
    fn opposite_concave_corners_shrink_until_their_hulls_touch() {
        let scale = |w, h, r: (f32, f32), a, c| opposite_corner_scale(w, h, [r, (0.0, 0.0), r, (0.0, 0.0)], [a, Round, c, Round]);
        assert!((scale(300.0, 200.0, (280.0, 180.0), Scoop, Scoop) - 216.06 / 280.0).abs() < 1e-3);
        assert!((scale(240.0, 240.0, (220.0, 220.0), Notch, Notch) - 120.0 / 220.0).abs() < 1e-3);
        assert!((scale(240.0, 240.0, (220.0, 220.0), Scoop, Squircle) - 198.823 / 220.0).abs() < 1e-3);
        assert_eq!(scale(240.0, 240.0, (220.0, 220.0), Bevel, Squircle), 1.0);
        assert_eq!(scale(240.0, 240.0, (60.0, 60.0), Notch, Notch), 1.0);
    }

    #[test]
    fn an_edge_around_a_bevel_keeps_its_distance_and_meets_the_sides() {
        let path = inset_corner_path(Rect::new(40.0, 40.0, 80.0, 80.0), [(30.0, 30.0); 4], Rect::new(20.0, 20.0, 120.0, 120.0), [Bevel; 4]);
        assert!(has(&path, 98.284, 20.0) && has(&path, 140.0, 61.716), "{:?}", points(&path));
        assert_eq!(points(&path).len(), 8);
    }

    #[test]
    fn a_notch_moves_by_the_same_width_on_every_side() {
        let border = Rect::new(0.0, 0.0, 200.0, 200.0);
        let radii = [(0.0, 0.0), (100.0, 100.0), (0.0, 0.0), (0.0, 0.0)];
        let shapes = [Round, Notch, Round, Round];
        let path = inset_corner_path(border, radii, Rect::new(10.0, 10.0, 180.0, 180.0), shapes);
        for (x, y) in [(10.0, 10.0), (90.0, 10.0), (90.0, 110.0), (190.0, 110.0), (190.0, 190.0), (10.0, 190.0)] {
            assert!(has(&path, x, y), "({x}, {y}) in {:?}", points(&path));
        }
    }

    #[test]
    fn overlapping_inner_corners_leave_what_neither_covers() {
        // Four scoops of 75 px grown by a 20 px border leave a small star.
        let path = inset_corner_path(Rect::new(0.0, 0.0, 150.0, 150.0), [(75.0, 75.0); 4], Rect::new(20.0, 20.0, 110.0, 110.0), [Scoop; 4]);
        let ys = points(&path).iter().map(|p| p.1).fold((f32::MAX, f32::MIN), |a, y| (a.0.min(y), a.1.max(y)));
        assert!((ys.0 - 58.31).abs() < 0.3 && (ys.1 - 91.69).abs() < 0.3, "{ys:?}");
    }
}
