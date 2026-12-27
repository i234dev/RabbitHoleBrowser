//! A spatial index over a display list: which top-level items and scopes
//! can put ink in a given rectangle, so rastering one tile does not walk
//! the whole list.
//!
//! The list is flat, with `Push*` / `Pop*` pairs (clips, transforms,
//! layers, fixed groups). Every top-level item and every balanced
//! top-level scope is one *unit*; its bounds are the union of everything
//! it draws, mapped through the 2D transforms inside it and cut by the
//! rectangular clips inside it. A unit is always painted whole, so a
//! scope's `Push` and `Pop` stay together and the painting order is the
//! list order.
//!
//! The bounds are conservative: when they cannot be known (a 3D group, a
//! scope that holds `position: fixed` or `sticky` content below the top
//! level, an unbalanced list) the unit is *infinite* and is returned for
//! every query. Bounds are in document CSS px (fixed groups: viewport CSS
//! px) and independent of the device scale.

use crate::display_list::DisplayItem;
use rabbithole_gfx::Rect;
use std::ops::Range;

/// Height of a row bucket in CSS px.
const BUCKET: f32 = 256.0;
/// Margin added around every unit: the +2 px the damage code uses for
/// anti-aliasing and pixel snapping.
const MARGIN: f32 = 2.0;
/// Buckets above this count are folded into the last one.
const MAX_BUCKETS: usize = 1 << 16;
/// A unit spanning more buckets than this is scanned instead of bucketed.
const TALL: usize = 48;

/// Bounds of what a piece of the list draws.
#[derive(Clone, Copy, Debug)]
enum Bounds {
    Empty,
    Rect(Rect),
    Infinite,
}

impl Bounds {
    fn rect(r: Rect) -> Bounds {
        if r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite() {
            // A degenerate rectangle draws nothing, but keep it: a rule
            // or an empty-looking border may still have ink.
            Bounds::Rect(Rect::new(r.x, r.y, r.w.max(0.0), r.h.max(0.0)))
        } else {
            Bounds::Infinite
        }
    }

    fn union(self, o: Bounds) -> Bounds {
        match (self, o) {
            (Bounds::Infinite, _) | (_, Bounds::Infinite) => Bounds::Infinite,
            (Bounds::Empty, x) | (x, Bounds::Empty) => x,
            (Bounds::Rect(a), Bounds::Rect(b)) => Bounds::Rect(union_keep(&a, &b)),
        }
    }

    /// Cut by a clip rectangle (infinite content is bounded by the clip).
    fn clip(self, c: Rect) -> Bounds {
        match self {
            Bounds::Empty => Bounds::Empty,
            Bounds::Infinite => Bounds::rect(c),
            Bounds::Rect(r) => {
                if r.x >= c.right() || c.x >= r.right() || r.y >= c.bottom() || c.y >= r.bottom() {
                    Bounds::Empty
                } else {
                    Bounds::Rect(r.intersect(&c))
                }
            }
        }
    }

    fn transform(self, m: &[f32; 6]) -> Bounds {
        match self {
            Bounds::Empty => Bounds::Empty,
            Bounds::Infinite => Bounds::Infinite,
            Bounds::Rect(r) => {
                if m.iter().any(|v| !v.is_finite()) {
                    return Bounds::Infinite;
                }
                Bounds::rect(rabbithole_gfx::path::transform_rect_bounds(m, r))
            }
        }
    }
}

/// Union that keeps zero-size rectangles (`Rect::union` drops them).
fn union_keep(a: &Rect, b: &Rect) -> Rect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    Rect::new(x, y, a.right().max(b.right()) - x, a.bottom().max(b.bottom()) - y)
}

fn grow(r: Rect, e: f32) -> Rect {
    Rect::new(r.x - e, r.y - e, r.w + 2.0 * e, r.h + 2.0 * e)
}

/// Where the ink of a drawing item can lie, in its local coordinates.
/// More generous than `damage::item_bounds`: shadows are bounded by three
/// blur radii, filter groups by their spread, text by a wide estimate.
fn item_extent(item: &DisplayItem) -> Bounds {
    use DisplayItem as D;
    match item {
        D::Rect { rect, .. } | D::RectRadii { rect, .. } | D::Border { rect, .. } | D::Image { rect, .. } => Bounds::rect(*rect),
        D::ImageTiled { area, .. } => Bounds::rect(*area),
        D::BoxShadow { rect, offset, blur, spread, .. } => {
            let e = blur.abs() * 3.0 + spread.abs() + offset.0.abs().max(offset.1.abs()) + 1.0;
            Bounds::rect(grow(*rect, e))
        }
        D::Text { x, y, size, text, letter_spacing, word_spacing, shadows, stroke, .. } => {
            let n = text.chars().count() as f32;
            let w = n * (size * 1.5 + letter_spacing.abs() + word_spacing.abs()) + size * 2.0;
            let mut r = Rect::new(*x - size, *y - size * 2.0, w, size * 3.5);
            if let Some(s) = stroke { r = grow(r, s.outset()); }
            for s in shadows {
                let e = s.blur.abs() * 3.0 + 1.0;
                let sr = r.translate(s.x, s.y);
                r = union_keep(&r, &grow(sr, e));
            }
            Bounds::rect(r)
        }
        D::Line { x0, y0, x1, y1, width, .. } => {
            let w = width.abs() + 1.0;
            let (l, t) = (x0.min(*x1), y0.min(*y1));
            Bounds::rect(Rect::new(l - w, t - w, (x0 - x1).abs() + 2.0 * w, (y0 - y1).abs() + 2.0 * w))
        }
        // A filter group's output stays inside its bounds; widen by the
        // spread anyway (unknown `url()` filters keep their bounds).
        D::Filtered { bounds, filters, .. } => Bounds::rect(grow(*bounds, crate::filter::spread(filters).abs() * 1.5 + 1.0)),
        D::Isolated { bounds, .. } | D::Blended { bounds, .. } => Bounds::rect(grow(*bounds, 1.0)),
        D::BackdropFilter { rect, filters, .. } => Bounds::rect(grow(*rect, crate::filter::spread(filters).abs() * 1.5 + 1.0)),
        // Anything else (3D groups, state items) cannot be bounded here.
        _ => Bounds::Infinite,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scope {
    Clip,
    ClipPath,
    Transform,
    Layer,
    Fixed,
}

struct Frame {
    scope: Scope,
    start: usize,
    matrix: [f32; 6],
    clip: Option<Rect>,
    layer: Option<Rect>,
    content: Bounds,
    /// Holds something whose place the scope's own geometry does not
    /// give (fixed or sticky content nested below the top level).
    tainted: bool,
    sticky: bool,
}

#[derive(Clone, Copy, Debug)]
struct Unit {
    start: u32,
    end: u32,
    /// Bounds with the margin applied; ignored when `infinite`.
    rect: Rect,
    infinite: bool,
    fixed: bool,
}

/// See the module documentation.
#[derive(Clone, Debug)]
pub struct ItemIndex {
    len: usize,
    units: Vec<Unit>,
    /// Document-space units by row bucket (unit numbers, ascending).
    buckets: Vec<Vec<u32>>,
    /// Document-space units spanning many buckets.
    tall: Vec<u32>,
    /// Units that must always be painted.
    always: Vec<u32>,
    /// `position: fixed` groups (viewport space).
    fixed: Vec<u32>,
    /// The items hold a backdrop filter or a 3D group (see `paint::reach`).
    reach: bool,
}

/// Summary of an index, for diagnostics and measurements.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexStats {
    pub items: usize,
    pub units: usize,
    pub infinite: usize,
    pub fixed: usize,
    pub tall: usize,
    pub buckets: usize,
    pub bucket_entries: usize,
}

impl ItemIndex {
    /// Index `list`.
    pub fn build(list: &crate::display_list::DisplayList) -> ItemIndex {
        let sticky: Vec<usize> = list.sticky.iter().map(|p| p.item).collect();
        ItemIndex::build_items(&list.items, &sticky)
    }

    /// Index `items`; `sticky` lists the positions of the `PushTransform`
    /// items that `DisplayList::update_page_scroll` rewrites (their
    /// matrix is ignored and their scope is infinite).
    pub fn build_items(items: &[DisplayItem], sticky: &[usize]) -> ItemIndex {
        let mut sticky_at = sticky.to_vec();
        sticky_at.sort_unstable();
        let is_sticky = |i: usize| sticky_at.binary_search(&i).is_ok();
        let mut units: Vec<Unit> = Vec::new();
        let mut stack: Vec<Frame> = Vec::new();
        let ident = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        let push_unit = |units: &mut Vec<Unit>, start: usize, end: usize, b: Bounds, fixed: bool| match b {
            Bounds::Empty => {}
            Bounds::Rect(r) => units.push(Unit { start: start as u32, end: end as u32, rect: grow(r, MARGIN), infinite: false, fixed }),
            Bounds::Infinite => units.push(Unit { start: start as u32, end: end as u32, rect: Rect::new(0.0, 0.0, 0.0, 0.0), infinite: true, fixed: false }),
        };
        for (i, item) in items.iter().enumerate() {
            use DisplayItem as D;
            let open = |scope: Scope, matrix: [f32; 6], clip: Option<Rect>, layer: Option<Rect>, sticky: bool| Frame {
                scope,
                start: i,
                matrix,
                clip,
                layer,
                content: Bounds::Empty,
                tainted: false,
                sticky,
            };
            match item {
                D::PushClip(r) | D::PushClipRounded(r, _) => stack.push(open(Scope::Clip, ident, Some(grow(*r, 1.0)), None, false)),
                D::PushClipPath { .. } => stack.push(open(Scope::ClipPath, ident, None, None, false)),
                D::PushTransform(m) => {
                    let sticky = is_sticky(i);
                    stack.push(open(Scope::Transform, if sticky { ident } else { *m }, None, None, sticky));
                }
                D::PushLayer(r) => stack.push(open(Scope::Layer, ident, None, Some(*r), false)),
                D::PushFixed => {
                    if !stack.is_empty() {
                        // Fixed content nested in another scope: the
                        // top-level scope cannot be placed.
                        for f in stack.iter_mut() {
                            f.tainted = true;
                        }
                    }
                    let mut f = open(Scope::Fixed, ident, None, None, false);
                    f.tainted = !stack.is_empty();
                    stack.push(f);
                }
                D::PopClip | D::PopTransform | D::PopLayer(_) | D::PopFixed => {
                    let want = match item {
                        D::PopClip => Scope::Clip,
                        D::PopTransform => Scope::Transform,
                        D::PopLayer(_) => Scope::Layer,
                        _ => Scope::Fixed,
                    };
                    let Some(f) = stack.pop() else {
                        // A stray pop at the top level.
                        push_unit(&mut units, i, i + 1, Bounds::Infinite, false);
                        continue;
                    };
                    let matched = f.scope == want || (want == Scope::Clip && f.scope == Scope::ClipPath);
                    let mut b = f.content;
                    if f.tainted || f.sticky || !matched {
                        b = Bounds::Infinite;
                    }
                    if !f.tainted && matched {
                        if let Some(c) = f.clip {
                            b = b.clip(c);
                        }
                        if f.scope == Scope::Transform && !f.sticky {
                            b = b.transform(&f.matrix);
                        }
                        if let Some(l) = f.layer {
                            b = b.union(Bounds::rect(l));
                        }
                    }
                    if !matched {
                        for g in stack.iter_mut() {
                            g.tainted = true;
                        }
                    }
                    match stack.last_mut() {
                        Some(parent) => {
                            if f.tainted {
                                parent.tainted = true;
                            }
                            parent.content = parent.content.union(b);
                        }
                        None => push_unit(&mut units, f.start, i + 1, b, f.scope == Scope::Fixed && matched && !f.tainted),
                    }
                }
                // State items of a layer: they only act inside one.
                D::LayerBlend(_) | D::LayerMask(_) | D::MaskComposite(_) => {
                    if stack.is_empty() {
                        push_unit(&mut units, i, i + 1, Bounds::Infinite, false);
                    }
                }
                _ => {
                    let b = item_extent(item);
                    match stack.last_mut() {
                        Some(top) => top.content = top.content.union(b),
                        None => push_unit(&mut units, i, i + 1, b, false),
                    }
                }
            }
        }
        // Scopes left open run to the end of the list.
        if let Some(first) = stack.first() {
            push_unit(&mut units, first.start, items.len(), Bounds::Infinite, false);
        }
        let mut idx = ItemIndex::from_units(items.len(), units);
        idx.reach = crate::paint::has_reach(items);
        idx
    }

    fn from_units(len: usize, units: Vec<Unit>) -> ItemIndex {
        let mut max_bottom = 0.0f32;
        for u in units.iter().filter(|u| !u.infinite && !u.fixed) {
            max_bottom = max_bottom.max(u.rect.bottom());
        }
        let nb = ((max_bottom / BUCKET).floor().max(0.0) as usize + 1).min(MAX_BUCKETS);
        let mut idx = ItemIndex { len, units: Vec::new(), buckets: vec![Vec::new(); nb], tall: Vec::new(), always: Vec::new(), fixed: Vec::new(), reach: false };
        for (n, u) in units.iter().enumerate() {
            let n = n as u32;
            if u.infinite {
                idx.always.push(n);
            } else if u.fixed {
                idx.fixed.push(n);
            } else {
                let (b0, b1) = (idx.bucket(u.rect.y), idx.bucket(u.rect.bottom()));
                if b1 - b0 >= TALL {
                    idx.tall.push(n);
                } else {
                    for b in b0..=b1 {
                        idx.buckets[b].push(n);
                    }
                }
            }
        }
        idx.units = units;
        idx
    }

    fn bucket(&self, y: f32) -> usize {
        let b = (y / BUCKET).floor();
        if b.is_nan() || b <= 0.0 {
            0
        } else {
            (b as usize).min(self.buckets.len() - 1)
        }
    }

    /// Number of display items the index was built over.
    /// Everything the items can paint, in their own coordinates; `None`: nothing, or no telling.
    pub fn bounds(&self) -> Option<Rect> {
        if self.units.iter().any(|u| u.infinite || u.fixed) { return None; }
        self.units.iter().map(|u| u.rect).reduce(|a, b| a.union(&b))
    }

    /// Do the items hold a backdrop filter or a 3D group?
    pub fn has_reach(&self) -> bool {
        self.reach
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn stats(&self) -> IndexStats {
        IndexStats {
            items: self.len,
            units: self.units.len(),
            infinite: self.always.len(),
            fixed: self.fixed.len(),
            tall: self.tall.len(),
            buckets: self.buckets.len(),
            bucket_entries: self.buckets.iter().map(Vec::len).sum(),
        }
    }

    /// Item ranges (ascending, disjoint, in paint order) that can paint
    /// inside `view`, a rectangle in the space `paint_items` culls
    /// against (CSS px after scroll): document items are looked up at
    /// `view + scroll`, fixed groups at `view - fixed_origin`.
    pub fn query(&self, view: Rect, scroll: (f32, f32), fixed_origin: (f32, f32)) -> Vec<Range<usize>> {
        let doc = view.translate(scroll.0, scroll.1);
        let vp = view.translate(-fixed_origin.0, -fixed_origin.1);
        let mut ids: Vec<u32> = Vec::new();
        ids.extend_from_slice(&self.always);
        if doc.x.is_finite() && doc.y.is_finite() && doc.w.is_finite() && doc.h.is_finite() {
            let (b0, b1) = (self.bucket(doc.y), self.bucket(doc.bottom()));
            for b in b0..=b1 {
                ids.extend_from_slice(&self.buckets[b]);
            }
            ids.extend_from_slice(&self.tall);
        } else {
            // A view that cannot be bounded: everything.
            return if self.len == 0 { Vec::new() } else { vec![0..self.len] };
        }
        for &n in &self.fixed {
            if overlaps(&self.units[n as usize].rect, &vp) {
                ids.push(n);
            }
        }
        ids.sort_unstable();
        ids.dedup();
        let mut out: Vec<Range<usize>> = Vec::new();
        for n in ids {
            let u = &self.units[n as usize];
            let hit = u.infinite || if u.fixed { overlaps(&u.rect, &vp) } else { overlaps(&u.rect, &doc) };
            if !hit {
                continue;
            }
            let (s, e) = (u.start as usize, u.end as usize);
            match out.last_mut() {
                Some(last) if last.end == s => last.end = e,
                _ => out.push(s..e),
            }
        }
        out
    }

    /// [`ItemIndex::query`] for an unscrolled document rectangle.
    pub fn query_doc(&self, rect: Rect) -> Vec<Range<usize>> {
        self.query(rect, (0.0, 0.0), (0.0, 0.0))
    }
}

fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

#[cfg(test)]
mod tests;
