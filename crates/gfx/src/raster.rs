//! Scanline coverage rasterizer for polygons (non-zero / even-odd) and
//! analytic coverage for axis-aligned rounded rectangles.
//!
//! Polygons are sampled on `SUBSAMPLES` sub-scanlines per pixel row; the
//! horizontal extent of every span is accumulated with exact fractional
//! coverage, so edges are smooth in both directions.

use crate::canvas::{FillRule, Matrix, PathSeg, Radii, Rect};
use std::borrow::Cow;
use crate::path::{Contour, Polylines};

/// 8-bit coverage of a rectangular pixel region.
#[derive(Debug, Clone)]
pub struct Mask {
    pub x0: i32,
    pub y0: i32,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Mask {
    pub fn empty() -> Mask {
        Mask { x0: 0, y0: 0, width: 0, height: 0, data: Vec::new() }
    }
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
    #[inline]
    pub fn get(&self, x: i32, y: i32) -> u8 {
        let lx = x - self.x0;
        let ly = y - self.y0;
        if lx < 0 || ly < 0 || lx >= self.width as i32 || ly >= self.height as i32 {
            return 0;
        }
        self.data[ly as usize * self.width as usize + lx as usize]
    }
    pub fn rect(&self) -> Rect {
        Rect::new(self.x0 as f32, self.y0 as f32, self.width as f32, self.height as f32)
    }
}

const SUBSAMPLES: usize = 5;

// The scanline rasterizer works in double precision: every edge position is
// then an exact whole-number-shifted copy on a canvas whose origin is shifted
// (a tile), and so is every coverage computed from it.
struct Edge {
    x0: f64,
    y0: f64,
    y1: f64,
    dir: i32,
    group: u32,
    /// dx/dy
    slope: f64,
}

struct Crossing {
    x: f64,
    dir: i32,
    group: u32,
}

/// Rasterize polylines (device coordinates) into a mask limited to the
/// integer `limit` rectangle (clip ∩ canvas), as [x0, y0, x1, y1).
pub fn rasterize(poly: &Polylines, rule: FillRule, limit: (i32, i32, i32, i32)) -> Mask {
    let mut winding = 0;
    rasterize_parts(std::iter::once((0, Cow::Borrowed(poly))), limit, |edge, first| {
        if first { winding = 0; }
        winding += edge.dir;
        match rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => winding % 2 != 0,
        }
    })
}

/// Clip silhouettes are unioned, while a clip on an element or on the
/// clip path itself intersects the corresponding silhouette.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipShape<'a> {
    Path(Cow<'a, [PathSeg]>, Matrix, FillRule),
    Union(Vec<Self>),
    Intersect(Box<(Self, Self)>),
}

impl ClipShape<'_> {
    /// Retain the resolved paths in a display list after the SVG tree is dropped.
    pub fn into_owned(self) -> ClipShape<'static> {
        match self {
            Self::Path(path, m, rule) => ClipShape::Path(Cow::Owned(path.into_owned()), m, rule),
            Self::Union(parts) => ClipShape::Union(parts.into_iter().map(Self::into_owned).collect()),
            Self::Intersect(pair) => {
                let (a, b) = *pair;
                ClipShape::Intersect(Box::new((a.into_owned(), b.into_owned())))
            }
        }
    }
}

/// Evaluate the Boolean expression at scanline crossings, before coverage
/// accumulation. Adjacent children then share an antialiased edge without
/// a seam, and even nested clips only allocate one coverage mask.
pub(crate) fn rasterize_clip(shape: &ClipShape, m: &Matrix, tolerance: f32, limit: (i32, i32, i32, i32)) -> Mask {
    use crate::path::{flatten, multiply};
    enum Op {
        Path(FillRule),
        Union,
        Intersection,
    }
    struct Group {
        parent: usize,
        // A path counts winding, an internal group counts active children.
        op: Op,
        count: i32,
        sample: usize,
    }
    impl Group {
        fn active(&self) -> bool {
            match self.op {
                Op::Path(FillRule::NonZero) | Op::Union => self.count != 0,
                Op::Path(FillRule::EvenOdd) => self.count % 2 != 0,
                Op::Intersection => self.count == 2,
            }
        }
    }
    fn visit<'a>(shape: &'a ClipShape, parent: usize, groups: &mut Vec<Group>, paths: &mut Vec<(u32, &'a [PathSeg], Matrix)>) {
        let id = groups.len();
        let op = match shape {
            ClipShape::Path(_, _, rule) => Op::Path(*rule),
            ClipShape::Union(_) => Op::Union,
            ClipShape::Intersect(_) => Op::Intersection,
        };
        groups.push(Group { parent, op, count: 0, sample: 0 });
        match shape {
            ClipShape::Path(path, transform, _) => paths.push((id as u32, path, *transform)),
            ClipShape::Union(parts) => {
                for part in parts { visit(part, id, groups, paths); }
            }
            ClipShape::Intersect(pair) => {
                visit(&pair.0, id, groups, paths);
                visit(&pair.1, id, groups, paths);
            }
        }
    }
    let mut groups = Vec::new();
    let mut paths = Vec::new();
    visit(shape, 0, &mut groups, &mut paths);
    let shapes = paths.into_iter().map(|(group, path, local)| (group, Cow::Owned(flatten(path, &multiply(m, &local), tolerance))));
    let mut sample = 0;
    rasterize_parts(shapes, limit, |edge, first| {
        // Lazily reset only the groups touched on this sample line.
        if first { sample += 1; }
        let mut id = edge.group as usize;
        let mut delta = edge.dir;
        loop {
            let g = &mut groups[id];
            if g.sample != sample {
                g.sample = sample;
                g.count = 0;
            }
            let was = g.active();
            g.count += delta;
            let now = g.active();
            if was == now || id == 0 { break; }
            id = g.parent;
            delta = if now { 1 } else { -1 };
        }
        groups[0].sample == sample && groups[0].active()
    })
}

fn rasterize_parts<'a>(
    parts: impl Iterator<Item = (u32, Cow<'a, Polylines>)>,
    limit: (i32, i32, i32, i32),
    mut inside: impl FnMut(&Crossing, bool) -> bool,
) -> Mask {
    let mut edges: Vec<Edge> = Vec::new();
    let mut miny = f32::MAX;
    let mut maxy = f32::MIN;
    let mut minx = f32::MAX;
    let mut maxx = f32::MIN;
    for (group, poly) in parts {
        for c in &poly.contours {
            add_contour_edges(c, group, &mut edges);
            for p in &c.points {
                miny = miny.min(p.y);
                maxy = maxy.max(p.y);
                minx = minx.min(p.x);
                maxx = maxx.max(p.x);
            }
        }
    }
    if edges.is_empty() || !miny.is_finite() || !maxy.is_finite() {
        return Mask::empty();
    }
    let (lx0, ly0, lx1, ly1) = limit;
    let x0 = (minx.floor() as i32).max(lx0);
    let y0 = (miny.floor() as i32).max(ly0);
    let x1 = (maxx.ceil() as i32).min(lx1);
    let y1 = (maxy.ceil() as i32).min(ly1);
    if x1 <= x0 || y1 <= y0 {
        return Mask::empty();
    }
    let width = (x1 - x0) as usize;
    let height = (y1 - y0) as usize;
    let Some(mut data) = try_zeroed(width * height) else { return Mask::empty() };
    edges.sort_by(|a, b| a.y0.partial_cmp(&b.y0).unwrap_or(std::cmp::Ordering::Equal));

    let mut row_deltas = Deltas::new(width);
    let mut active: Vec<usize> = Vec::new();
    let mut next_edge = 0;
    let mut crossings: Vec<Crossing> = Vec::new();
    let inc = 1.0 / SUBSAMPLES as f64;

    for row in 0..height {
        let py = (y0 + row as i32) as f64;
        let mut touched = false;
        for s in 0..SUBSAMPLES {
            let sy = py + (s as f64 + 0.5) * inc;
            // Activate edges starting above this sample line.
            while next_edge < edges.len() && edges[next_edge].y0 <= sy {
                active.push(next_edge);
                next_edge += 1;
            }
            // Drop finished edges.
            active.retain(|&i| edges[i].y1 > sy);
            if active.is_empty() {
                continue;
            }
            crossings.clear();
            for &i in &active {
                let e = &edges[i];
                if e.y0 <= sy && sy < e.y1 {
                    let x = e.x0 + (sy - e.y0) * e.slope;
                    crossings.push(Crossing { x, dir: e.dir, group: e.group });
                }
            }
            if crossings.len() < 2 {
                continue;
            }
            crossings.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
            for i in 0..crossings.len() - 1 {
                if !inside(&crossings[i], i == 0) {
                    continue;
                }
                let xa = crossings[i].x.max(x0 as f64);
                let xb = crossings[i + 1].x.min(x1 as f64);
                if xb <= xa {
                    continue;
                }
                touched = true;
                row_deltas.add_span(xa - x0 as f64, xb - x0 as f64, inc);
            }
        }
        if !touched {
            continue;
        }
        row_deltas.resolve(&mut data[row * width..(row + 1) * width]);
    }
    Mask { x0, y0, width: width as u32, height: height as u32, data }
}

/// The coverage of one row of pixels as it is added up: the difference
/// between each pixel and the one before it. Most rows change in a few places
/// only (the edges of a stroke), so those are marked and the rest is skipped.
struct Deltas {
    /// (Two more than the pixels, for spans that end at the right edge.)
    acc: Vec<f64>,
    /// One bit per entry of `acc` that was added to.
    marked: Vec<u64>,
    width: usize,
}

impl Deltas {
    fn new(width: usize) -> Deltas {
        Deltas { acc: vec![0.0; width + 2], marked: vec![0; (width + 2).div_ceil(64)], width }
    }

    #[inline]
    fn add(&mut self, x: usize, delta: f64) {
        self.acc[x] += delta;
        self.marked[x / 64] |= 1 << (x % 64);
    }

    /// Add `weight` coverage over the horizontal interval [xa, xb) (local
    /// coordinates), with fractional ends.
    #[inline]
    fn add_span(&mut self, xa: f64, xb: f64, weight: f64) {
        let ia = xa.floor() as usize;
        let ib = xb.floor() as usize;
        if ia >= self.width {
            return;
        }
        if ia == ib {
            // Within a single pixel
            let c = (xb - xa) * weight;
            self.add(ia, c);
            self.add(ia + 1, -c);
            return;
        }
        // First partial pixel
        let ca = (ia as f64 + 1.0 - xa) * weight;
        self.add(ia, ca);
        self.add(ia + 1, -ca);
        // Full pixels ia+1 .. ib-1
        if ib > ia + 1 {
            self.add(ia + 1, weight);
            self.add(ib.min(self.width), -weight);
        }
        // Last partial pixel
        if ib < self.width {
            let cb = (xb - ib as f64) * weight;
            self.add(ib, cb);
            self.add(ib + 1, -cb);
        }
    }

    /// Write the coverage into the zeroed `row` and start another one.
    fn resolve(&mut self, row: &mut [u8]) {
        let (mut running, mut from, mut coverage) = (0.0f64, 0, 0u8);
        for (word, bits) in self.marked.iter_mut().enumerate() {
            let mut left = std::mem::take(bits);
            while left != 0 {
                let x = word * 64 + left.trailing_zeros() as usize;
                left &= left - 1;
                let delta = std::mem::take(&mut self.acc[x]);
                if x >= row.len() {
                    continue;
                }
                if coverage != 0 {
                    row[from..x].fill(coverage);
                }
                running += delta;
                coverage = (running.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                from = x;
            }
        }
        if coverage != 0 {
            row[from..].fill(coverage);
        }
    }
}

fn add_contour_edges(c: &Contour, group: u32, edges: &mut Vec<Edge>) {
    let n = c.points.len();
    if n < 2 {
        return;
    }
    // Polygons are always treated as closed for filling.
    for i in 0..n {
        let a = c.points[i];
        let b = c.points[(i + 1) % n];
        if (a.y - b.y).abs() < 1e-9 {
            continue;
        }
        let (p, q, dir) = if a.y < b.y { (a, b, 1) } else { (b, a, -1) };
        edges.push(Edge { x0: p.x as f64, y0: p.y as f64, y1: q.y as f64, dir, group, slope: (q.x as f64 - p.x as f64) / (q.y as f64 - p.y as f64) });
    }
}

/// Coverage evaluator for an axis-aligned rounded rectangle with
/// per-corner elliptical radii. Straight runs use exact span coverage;
/// corner cells are 4×4 supersampled.
#[derive(Clone, Copy)]
pub struct RoundedBox {
    pub r: Rect,
    pub radii: Radii,
}

/// The geometry of a [`RoundedBox`] in double precision. A box's edges are
/// whole-number-shifted copies of each other on a canvas whose origin is
/// shifted (a tile); sums and differences of them are exact in f64, so every
/// coverage computed from them is the same on both.
#[derive(Clone, Copy)]
struct Geo {
    x: f64,
    y: f64,
    right: f64,
    bottom: f64,
    radii: [(f64, f64); 4],
}

impl RoundedBox {
    pub fn new(r: Rect, radii: Radii) -> RoundedBox {
        RoundedBox { r, radii: crate::path::clamp_radii(r, radii) }
    }

    pub fn is_plain(&self) -> bool {
        self.radii.iter().all(|c| c.0 <= 0.0 || c.1 <= 0.0)
    }

    fn geo(&self) -> Geo {
        let r = &self.r;
        Geo {
            x: r.x as f64,
            y: r.y as f64,
            right: r.x as f64 + r.w as f64,
            bottom: r.y as f64 + r.h as f64,
            radii: self.radii.map(|(h, v)| (h as f64, v as f64)),
        }
    }

    #[inline]
    fn inside(g: &Geo, px: f64, py: f64) -> bool {
        if px < g.x || py < g.y || px >= g.right || py >= g.bottom {
            return false;
        }
        let rd = &g.radii;
        let corners = [
            (0, g.x + rd[0].0, g.y + rd[0].1, px < g.x + rd[0].0 && py < g.y + rd[0].1),
            (1, g.right - rd[1].0, g.y + rd[1].1, px > g.right - rd[1].0 && py < g.y + rd[1].1),
            (2, g.right - rd[2].0, g.bottom - rd[2].1, px > g.right - rd[2].0 && py > g.bottom - rd[2].1),
            (3, g.x + rd[3].0, g.bottom - rd[3].1, px < g.x + rd[3].0 && py > g.bottom - rd[3].1),
        ];
        for (i, cx, cy, in_corner) in corners {
            if in_corner {
                let (rx, ry) = rd[i];
                if rx <= 0.0 || ry <= 0.0 {
                    return true;
                }
                let dx = (px - cx) / rx;
                let dy = (py - cy) / ry;
                return dx * dx + dy * dy <= 1.0;
            }
        }
        true
    }

    /// Does pixel (x, y) touch any corner region?
    #[inline]
    fn in_corner_cell(g: &Geo, fx: f64, fy: f64) -> bool {
        let rd = &g.radii;
        let tl = fx + 1.0 > g.x && fx < g.x + rd[0].0 && fy + 1.0 > g.y && fy < g.y + rd[0].1;
        let tr = fx + 1.0 > g.right - rd[1].0 && fx < g.right && fy + 1.0 > g.y && fy < g.y + rd[1].1;
        let br = fx + 1.0 > g.right - rd[2].0 && fx < g.right && fy + 1.0 > g.bottom - rd[2].1 && fy < g.bottom;
        let bl = fx + 1.0 > g.x && fx < g.x + rd[3].0 && fy + 1.0 > g.bottom - rd[3].1 && fy < g.bottom;
        tl || tr || br || bl
    }

    /// The 4×4 supersampled coverage of a corner cell when all its samples
    /// lie in one corner's region and are all inside or all outside that
    /// corner's ellipse (the distance to the ellipse centre is monotonic
    /// in each coordinate there): 1, 0, or None when it must be sampled.
    #[inline]
    fn corner_cell_fast(g: &Geo, fx: f64, fy: f64) -> Option<f32> {
        let (sx0, sx1, sy0, sy1) = (fx + 0.125, fx + 0.875, fy + 0.125, fy + 0.875);
        if sx0 < g.x || sy0 < g.y || sx1 >= g.right || sy1 >= g.bottom {
            return None;
        }
        for i in 0..4 {
            let (rx, ry) = g.radii[i];
            if rx <= 0.0 || ry <= 0.0 {
                continue;
            }
            let left = i == 0 || i == 3;
            let top = i == 0 || i == 1;
            let cx = if left { g.x + rx } else { g.right - rx };
            let cy = if top { g.y + ry } else { g.bottom - ry };
            let touch_x = if left { sx0 < cx } else { sx1 > cx };
            let touch_y = if top { sy0 < cy } else { sy1 > cy };
            if !(touch_x && touch_y) {
                continue;
            }
            // The first corner region the samples reach decides them all
            // only when it holds all of them.
            let in_x = if left { sx1 < cx } else { sx0 > cx };
            let in_y = if top { sy1 < cy } else { sy0 > cy };
            if !(in_x && in_y) {
                return None;
            }
            let (near_x, far_x) = if left { (sx1, sx0) } else { (sx0, sx1) };
            let (near_y, far_y) = if top { (sy1, sy0) } else { (sy0, sy1) };
            let d = |px: f64, py: f64| {
                let dx = (px - cx) / rx;
                let dy = (py - cy) / ry;
                dx * dx + dy * dy
            };
            if d(near_x, near_y) > 1.0 {
                return Some(0.0);
            }
            if d(far_x, far_y) <= 1.0 {
                return Some(1.0);
            }
            return None;
        }
        None
    }

    pub fn coverage(&self, x: i32, y: i32) -> f32 {
        self.coverage_in(&self.geo(), x, y)
    }

    fn coverage_in(&self, g: &Geo, x: i32, y: i32) -> f32 {
        let fx = x as f64;
        let fy = y as f64;
        if Self::in_corner_cell(g, fx, fy) {
            if let Some(c) = Self::corner_cell_fast(g, fx, fy) {
                return c;
            }
            let mut hits = 0;
            for sy in 0..4 {
                let py = fy + (sy as f64 + 0.5) / 4.0;
                for sx in 0..4 {
                    let px = fx + (sx as f64 + 0.5) / 4.0;
                    if Self::inside(g, px, py) {
                        hits += 1;
                    }
                }
            }
            hits as f32 / 16.0
        } else {
            (span64(fx, g.x, g.right) * span64(fy, g.y, g.bottom)) as f32
        }
    }

    /// Row limits for a box with four equal, rounded corners. For an
    /// outer edge, include every pixel touched by the ellipse. For an
    /// inner edge, skip only pixels entirely covered. The two extremes
    /// of the row bound all the 4x4 antialiasing samples within it.
    pub(crate) fn arc_span(&self, y: i32, inner: bool) -> Option<(i32, i32)> {
        let (rx, ry) = self.radii[0];
        if rx < 8. || ry < 8. || !self.radii.iter().all(|r| *r == (rx, ry)) { return None; }
        let (rx, ry) = (rx as f64, ry as f64);
        let r = self.r;
        let edge = (y as f64 - r.y as f64).min(r.y as f64 + r.h as f64 - y as f64 - 1.);
        if edge >= ry || inner && edge < 0. { return None; }
        let depth = (edge + if inner { 0. } else { 1. }).clamp(0., ry);
        let v = 1. - depth / ry;
        let inset = rx * (1. - (1. - v * v).sqrt());
        if !inset.is_finite() { return None; }
        // Keep a guard pixel at either end for rounding of the ellipse.
        let (left, right) = (r.x as f64 + inset, r.x as f64 + r.w as f64 - inset);
        if inner {
            let a = (left + 1.).ceil() as i32;
            let b = (right - 1.).floor() as i32;
            (a < b).then_some((a, b))
        } else {
            Some(((left - 1.).floor() as i32, (right + 1.).ceil() as i32))
        }
    }

    /// Full device pixels between the left and right corner bands.
    /// On a rounded edge a tighter bound is available for equal radii.
    pub(crate) fn solid_span(&self, y: i32) -> Option<(i32, i32)> {
        let g = self.geo();
        let fy = y as f64;
        if fy < g.y || fy + 1. > g.bottom {
            return None;
        }
        let r = g.radii;
        let mut left = g.x;
        let mut right = g.right;
        if fy < g.y + r[0].1.max(r[1].1) || fy + 1. > g.bottom - r[2].1.max(r[3].1) {
            if let Some(span) = self.arc_span(y, true) {
                return Some(span);
            }
            left += r[0].0.max(r[3].0);
            right -= r[1].0.max(r[2].0);
        }
        let span = (left.ceil() as i32, right.floor() as i32);
        (span.0 < span.1).then_some(span)
    }

    /// The rows between the top and the bottom corners that the box covers
    /// from edge to edge of the pixel: all have the same coverage.
    pub(crate) fn straight_rows(&self) -> (i32, i32) {
        let g = self.geo();
        let top = g.y + g.radii[0].1.max(g.radii[1].1);
        let bottom = g.bottom - g.radii[2].1.max(g.radii[3].1);
        (top.max(g.y).ceil() as i32, bottom.min(g.bottom).floor() as i32)
    }

    /// Is every pixel of `limit` [x0,y0,x1,y1) covered whole?
    pub(crate) fn holds(&self, limit: (i32, i32, i32, i32)) -> bool {
        let (x0, y0, x1, y1) = limit;
        let whole = |y: i32| self.solid_span(y).is_some_and(|(a, b)| a <= x0 && b >= x1);
        // (The first and the last row are the ones that fail.)
        x0 < x1 && y0 < y1 && whole(y0) && whole(y1 - 1) && (y0 + 1..y1 - 1).all(whole)
    }

    /// Render the coverage into a mask limited to `limit` [x0,y0,x1,y1).
    pub fn mask(&self, limit: (i32, i32, i32, i32)) -> Mask {
        let r = self.r;
        let g = self.geo();
        let x0 = (g.x.floor() as i32).max(limit.0);
        let y0 = (g.y.floor() as i32).max(limit.1);
        let x1 = (g.right.ceil() as i32).min(limit.2);
        let y1 = (g.bottom.ceil() as i32).min(limit.3);
        if x1 <= x0 || y1 <= y0 {
            return Mask::empty();
        }
        let _ = r;
        let w = (x1 - x0) as usize;
        let h = (y1 - y0) as usize;
        let Some(mut data) = try_zeroed(w * h) else { return Mask::empty() };
        let rd = &g.radii;
        // Vertical extent of the corner bands.
        let top_band = g.y + rd[0].1.max(rd[1].1);
        let bottom_band = g.bottom - rd[2].1.max(rd[3].1);
        // Horizontal extent of the corner columns.
        let left_cols = g.x + rd[0].0.max(rd[3].0);
        let right_cols = g.right - rd[1].0.max(rd[2].0);
        let byte = |c: f64| (c * 255.0 + 0.5) as u8;
        for y in y0..y1 {
            let row = (y - y0) as usize * w;
            let fy = y as f64;
            let cy = span64(fy, g.y, g.bottom);
            if cy <= 0.0 {
                continue;
            }
            let in_band = fy < top_band || fy + 1.0 > bottom_band;
            if !in_band {
                // Straight run: interior pixels are fully covered (× cy);
                // only the two edge columns are partial.
                let full = byte(cy);
                let xa = (g.x.ceil() as i32).clamp(x0, x1);
                let xb = (g.right.floor() as i32).clamp(x0, x1);
                for x in x0..xa.min(x1) {
                    data[row + (x - x0) as usize] = byte(span64(x as f64, g.x, g.right) * cy);
                }
                if xb > xa {
                    data[row + (xa - x0) as usize..row + (xb - x0) as usize].fill(full);
                }
                for x in xb.max(x0)..x1 {
                    data[row + (x - x0) as usize] = byte(span64(x as f64, g.x, g.right) * cy);
                }
                continue;
            }
            // On a large ellipse the corner columns alone can cover
            // the entire box. Sample only the uncertain pixels at its edges.
            let (lo, hi) = self.arc_span(y, false).unwrap_or((x0, x1));
            let (lo, hi) = (lo.max(x0), hi.min(x1));
            if hi <= lo { continue; }
            let (a, b) = self.arc_span(y, true)
                .unwrap_or((left_cols.ceil() as i32, right_cols.floor() as i32));
            let (ma, mb) = (a.clamp(lo, hi), b.clamp(lo, hi));
            if mb > ma {
                data[row + (ma - x0) as usize..row + (mb - x0) as usize].fill(byte(cy));
            }
            let (ma, mb) = if mb > ma { (ma, mb) } else { (hi, hi) };
            for x in (lo..ma).chain(mb..hi) {
                let fx = x as f64;
                let in_cols = fx < left_cols || fx + 1.0 > right_cols;
                let c = if in_cols && Self::in_corner_cell(&g, fx, fy) {
                    self.coverage_in(&g, x, y) as f64
                } else {
                    span64(fx, g.x, g.right) * cy
                };
                data[row + (x - x0) as usize] = byte(c);
            }
        }
        Mask { x0, y0, width: w as u32, height: h as u32, data }
    }
}

/// [`span`] in double precision.
#[inline(always)]
fn span64(p: f64, a: f64, b: f64) -> f64 {
    (b.min(p + 1.0) - a.max(p)).clamp(0.0, 1.0)
}

/// Coverage of the pixel span [p, p+1) by the interval [a, b), in 0..=1.
#[inline(always)]
pub fn span(p: f32, a: f32, b: f32) -> f32 {
    (b.min(p + 1.0) - a.max(p)).clamp(0.0, 1.0)
}

/// `len` zero bytes, or None when the memory is not to be had: what would
/// have been painted through them is then left out, not the process ended.
fn try_zeroed(len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(len).ok()?;
    out.resize(len, 0);
    Some(out)
}

/// Separable box blur of an 8-bit mask, applied `passes` times (3 passes ≈
/// gaussian). `radius` is the half-width of the box in pixels.
pub fn box_blur(data: &mut [u8], width: usize, height: usize, radius: usize, passes: usize) {
    if radius == 0 || width == 0 || height == 0 || passes == 0 {
        return;
    }
    let win = (radius as u64).saturating_mul(2).saturating_add(1);
    // With transparent edges, even a solid white row (or column) of
    // this length cannot contribute one unit to the first pass.
    if win > (width.min(height) as u64).saturating_mul(255) {
        data[..width * height].fill(0);
        return;
    }
    let Some(mut tmp) = try_zeroed(width * height) else {
        data[..width * height].fill(0);
        return;
    };
    let mut sums = vec![0u64; width];
    if win <= 4095 {
        // For sum <= 255*win the rounded-up reciprocal adds strictly
        // less than 1/win to the quotient (255*win² < 2³²). Its integer
        // part therefore matches floor(sum/win), including exact multiples.
        let inv = (1u64 << 32).div_ceil(win);
        let avg = |s: u64| ((s * inv) >> 32) as u8;
        for _ in 0..passes {
            blur_horizontal(data, &mut tmp, width, radius, avg);
            blur_vertical(&tmp, data, &mut sums, height, radius, avg);
        }
    } else {
        let avg = |s: u64| (s / win) as u8;
        for _ in 0..passes {
            blur_horizontal(data, &mut tmp, width, radius, avg);
            blur_vertical(&tmp, data, &mut sums, height, radius, avg);
        }
    }
}

fn blur_horizontal(src: &[u8], dst: &mut [u8], width: usize, radius: usize, avg: impl Fn(u64) -> u8) {
    // Split off the clipped ends so the rolling window in the middle
    // does not test its bounds for every pixel.
    let start = radius.min(width);
    let end = width - start;
    let head = start.min(end);
    let tail = start.max(end);
    for (row, out) in src.chunks_exact(width).zip(dst.chunks_exact_mut(width)) {
        let mut sum = row[..start].iter().map(|&v| v as u64).sum::<u64>();
        for (pixel, &add) in out[..head].iter_mut().zip(&row[start..]) {
            sum += add as u64;
            *pixel = avg(sum);
        }
        if start < end {
            for ((pixel, &add), &remove) in out[start..end].iter_mut().zip(&row[2 * start..]).zip(row) {
                sum += add as u64;
                *pixel = avg(sum);
                sum -= remove as u64;
            }
        } else {
            // The window covers the entire row here.
            out[end..start].fill(avg(sum));
        }
        for (pixel, &remove) in out[tail..].iter_mut().zip(&row[tail - start..]) {
            *pixel = avg(sum);
            sum -= remove as u64;
        }
    }
}

fn blur_vertical(src: &[u8], dst: &mut [u8], sums: &mut [u64], height: usize, radius: usize, avg: impl Fn(u64) -> u8) {
    let width = sums.len();
    let row = |y: usize| &src[y * width..(y + 1) * width];
    sums.fill(0);
    for y in 0..radius.min(height) {
        for (sum, &v) in sums.iter_mut().zip(row(y)) {
            *sum += v as u64;
        }
    }
    for (y, out) in dst.chunks_exact_mut(width).take(height).enumerate() {
        if y < height.saturating_sub(radius) {
            for (sum, &v) in sums.iter_mut().zip(row(y + radius)) {
                *sum += v as u64;
            }
        }
        for (pixel, &sum) in out.iter_mut().zip(sums.iter()) {
            *pixel = avg(sum);
        }
        if y >= radius {
            for (sum, &v) in sums.iter_mut().zip(row(y - radius)) {
                *sum -= v as u64;
            }
        }
    }
}

#[test]
fn box_blur_preserves_floor_and_transparent_edges() {
    fn reference(p: &[u8], w: usize, h: usize, r: usize, step: usize) -> Vec<u8> {
        (0..w*h).map(|i| {
            let at = if step == 1 { i % w } else { i / w };
            let n = if step == 1 { w } else { h };
            let end = (at + r + 1).min(n);
            let sum: u64 = (at.saturating_sub(r)..end).map(|k| p[i - at * step + k * step] as u64).sum();
            (sum / (2 * r + 1) as u64) as u8
        }).collect()
    }
    for (w, h) in [(1, 1), (2, 9), (8, 2), (7, 11), (12, 12), (47, 31)] {
        for r in [0, 1, 2, 3, 5, 6, 8, 13, 30, 2047, 2048] {
            let mut got: Vec<u8> = (0..w*h).map(|i| ((i * 73 + i / 3) & 255) as u8).collect();
            let mut want = got.clone();
            for _ in 0..3 {
                want = reference(&reference(&want, w, h, r, 1), w, h, r, w);
            }
            box_blur(&mut got, w, h, r, 3);
            assert_eq!(got, want, "{w}×{h} r={r}");
        }
    }
    // Cross the reciprocal cutoff with a nonzero result and no
    // unblurred interior. Each pass still rounds down independently.
    for r in [2047, 2048] {
        let mut pixels = vec![255; 400 * 350];
        let win = 2 * r + 1;
        let expected = ((255 * 400 / win) * 350 / win) as u8;
        box_blur(&mut pixels, 400, 350, r, 1);
        assert!(pixels.iter().all(|&v| v == expected));
    }
    let mut extreme = [255; 8];
    box_blur(&mut extreme, 4, 2, usize::MAX, 1);
    assert_eq!(extreme, [0; 8]);
}

/// Box radius for 3-pass blur approximating a gaussian with `sigma`.
pub fn blur_radius_for_sigma(sigma: f32) -> usize {
    if sigma <= 0.0 {
        return 0;
    }
    // Ideal box width for 3 passes: w = sqrt(12σ²/3 + 1)
    let w = (12.0 * sigma * sigma / 3.0 + 1.0).sqrt();
    (((w - 1.0) / 2.0).round() as usize).max(1)
}

#[cfg(test)]
mod rounded_box_tests {
    use super::RoundedBox;
    use crate::canvas::Rect;

    /// Reference: plain 4×4 supersampling of every pixel.
    fn sampled(b: &RoundedBox, x: i32, y: i32) -> f32 {
        let mut hits = 0;
        for sy in 0..4 {
            for sx in 0..4 {
                if RoundedBox::inside(&b.geo(), x as f64 + (sx as f64 + 0.5) / 4.0, y as f64 + (sy as f64 + 0.5) / 4.0) {
                    hits += 1;
                }
            }
        }
        hits as f32 / 16.0
    }

    #[test]
    fn rounded_border_row_limits_exclude_only_untouched_pixels() {
        let mut count = 0;
        for (w, h) in [(93., 93.), (130.25, 45.75), (46.125, 172.375), (127., 92.)] {
            for left in [-15., 0.2, 1.9375] {
                for (rx, ry) in [(400., 400.), (w / 2., h / 2.), (15.75, 12.125), (12., 200.)] {
                    let r = Rect::new(left, -3.25 + left / 2., w, h);
                    let shape = RoundedBox::new(r, [(rx, ry); 4]);
                    for y in r.y.floor() as i32..r.bottom().ceil() as i32 {
                        let outer = shape.arc_span(y, false);
                        let inner = shape.arc_span(y, true);
                        for x in r.x.floor() as i32..r.right().ceil() as i32 {
                            if outer.is_some_and(|(a, b)| x < a || x >= b) {
                                assert_eq!(shape.coverage(x, y), 0.);
                                count += 1;
                            }
                            if inner.is_some_and(|(a, b)| x >= a && x < b) {
                                assert_eq!(shape.coverage(x, y), 1.);
                                count += 1;
                            }
                        }
                    }
                }
            }
        }
        assert!(count > 50_000);
    }

    #[test]
    fn fast_paths_match_supersampling() {
        let mut seed = 12345u32;
        let mut rnd = |m: f32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * m
        };
        for _ in 0..300 {
            let r = Rect::new(rnd(10.0), rnd(10.0), 1.0 + rnd(80.0), 1.0 + rnd(80.0));
            let radii = [(rnd(50.0), rnd(50.0)), (rnd(50.0), rnd(50.0)), (rnd(50.0), rnd(50.0)), (rnd(50.0), rnd(50.0))];
            let b = RoundedBox::new(r, radii);
            let lim = (0, 0, 100, 100);
            let m = b.mask(lim);
            for y in r.y.floor() as i32..r.bottom().ceil() as i32 {
                for x in r.x.floor() as i32..r.right().ceil() as i32 {
                    let want = if RoundedBox::in_corner_cell(&b.geo(), x as f64, y as f64) { sampled(&b, x, y) } else { b.coverage(x, y) };
                    assert_eq!(b.coverage(x, y), want, "coverage at {x},{y} of {r:?} {radii:?}");
                    let mv = m.get(x, y);
                    assert_eq!(mv, (want * 255.0 + 0.5) as u8, "mask at {x},{y} of {r:?} {radii:?}");
                }
            }
        }
    }
}

#[test]
fn compound_clips_combine_coverage_before_antialiasing() {
    use crate::canvas::IDENTITY;
    let rect = |x, w| ClipShape::Path(Cow::Owned(crate::path::rect_path(Rect::new(x, 0.0, w, 2.0))), IDENTITY, FillRule::NonZero);
    let touching = ClipShape::Union(vec![rect(0.0, 1.5), rect(1.5, 1.5)]);
    let cropped = ClipShape::Intersect(Box::new((touching, rect(0.5, 2.0))));
    let mask = rasterize_clip(&cropped, &IDENTITY, 0.1, (0, 0, 3, 2));
    assert_eq!(mask.data, [128, 255, 128, 128, 255, 128]);
}

#[cfg(test)]
mod row_tests {
    use super::*;
    use crate::canvas::Point;

    /// The same rasterizer with a plain sum over every pixel of a row.
    fn plain(poly: &Polylines, rule: FillRule, limit: (i32, i32, i32, i32)) -> Vec<(i32, i32, u8)> {
        let mut edges = Vec::new();
        for c in &poly.contours {
            add_contour_edges(c, 0, &mut edges);
        }
        let mut out = Vec::new();
        let width = (limit.2 - limit.0) as usize;
        for y in limit.1..limit.3 {
            let mut acc = vec![0.0f64; width + 2];
            for s in 0..SUBSAMPLES {
                let inc = 1.0 / SUBSAMPLES as f64;
                let sy = y as f64 + (s as f64 + 0.5) * inc;
                let mut at: Vec<(f64, i32)> = edges.iter().filter(|e| e.y0 <= sy && sy < e.y1).map(|e| (e.x0 + (sy - e.y0) * e.slope, e.dir)).collect();
                at.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
                let mut winding = 0;
                for w in at.windows(2) {
                    winding += w[0].1;
                    let (xa, xb) = (w[0].0.max(limit.0 as f64) - limit.0 as f64, w[1].0.min(limit.2 as f64) - limit.0 as f64);
                    if xb <= xa || if rule == FillRule::EvenOdd { winding % 2 == 0 } else { winding == 0 } {
                        continue;
                    }
                    let cover = |x: usize| ((x as f64 + 1.0).min(xb) - (x as f64).max(xa)).max(0.0) * inc;
                    for x in 0..width {
                        acc[x] += cover(x);
                    }
                }
            }
            out.extend((0..width).map(|x| (limit.0 + x as i32, y, (acc[x].clamp(0.0, 1.0) * 255.0 + 0.5) as u8)));
        }
        out
    }

    #[test]
    fn skipping_unchanged_pixels_changes_no_coverage() {
        let mut seed = 0x9E37_79B9u32;
        let mut next = |to: f32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * to
        };
        for round in 0..150 {
            let contours = (0..1 + round % 3)
                .map(|_| {
                    let whole = next(1.0) < 0.3;
                    let points = (0..3 + next(6.0) as usize).map(|_| (next(220.0) - 30.0, next(60.0) - 10.0)).map(|(x, y)| if whole { Point { x: x.floor(), y: y.floor() } } else { Point { x, y } }).collect();
                    Contour { points, closed: true }
                })
                .collect();
            let poly = Polylines { contours };
            for rule in [FillRule::NonZero, FillRule::EvenOdd] {
                let limit = (0, 0, [150, 64, 63, 62][round % 4], 40);
                let mask = rasterize(&poly, rule, limit);
                for (x, y, expected) in plain(&poly, rule, limit) {
                    // (The two add the same numbers in another order.)
                    assert!(mask.get(x, y).abs_diff(expected) <= 1, "round {round} at {x},{y}: {} for {expected}", mask.get(x, y));
                }
            }
        }
    }
}
