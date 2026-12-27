//! Damage between two display lists: the device-space rectangles that
//! must be repainted to turn a frame of `old` into a frame of `new`.
//!
//! The lists are compared item by item; the common prefix and suffix are
//! skipped and the bounds of the differing items (in both lists) are
//! mapped through the translations / fixed layers active at their
//! position. Anything that cannot be bounded cheaply (non-translation
//! transforms around a change) asks for a full repaint.

use crate::display_list::{DisplayItem, DisplayList};
use rabbithole_gfx::Rect;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Are two items identical for painting purposes?
pub(crate) fn item_eq(a: &DisplayItem, b: &DisplayItem) -> bool {
    use DisplayItem as D;
    match (a, b) {
        (D::Rect { rect: r1, color: c1, radius: q1 }, D::Rect { rect: r2, color: c2, radius: q2 }) => r1 == r2 && c1 == c2 && q1 == q2,
        (D::RectRadii { rect: r1, radii: q1, paint: p1 }, D::RectRadii { rect: r2, radii: q2, paint: p2 }) => r1 == r2 && q1 == q2 && p1 == p2,
        (D::Border { rect: r1, widths: w1, colors: c1, styles: s1, radii: q1 }, D::Border { rect: r2, widths: w2, colors: c2, styles: s2, radii: q2 }) => {
            r1 == r2 && w1 == w2 && c1 == c2 && s1 == s2 && q1 == q2
        }
        (
            D::BoxShadow { rect: r1, radii: q1, offset: o1, blur: b1, spread: s1, color: c1, inset: i1 },
            D::BoxShadow { rect: r2, radii: q2, offset: o2, blur: b2, spread: s2, color: c2, inset: i2 },
        ) => r1 == r2 && q1 == q2 && o1 == o2 && b1 == b2 && s1 == s2 && c1 == c2 && i1 == i2,
        (
            D::Text { x: x1, y: y1, font: f1, size: z1, color: c1, text: t1, letter_spacing: l1, word_spacing: w1, shadows: h1, stroke: g1, small_caps: s1, oblique: o1 },
            D::Text { x: x2, y: y2, font: f2, size: z2, color: c2, text: t2, letter_spacing: l2, word_spacing: w2, shadows: h2, stroke: g2, small_caps: s2, oblique: o2 },
        ) => w1 == w2 && x1 == x2 && y1 == y2 && f1 == f2 && z1 == z2 && c1 == c2 && t1 == t2 && l1 == l2 && h1 == h2 && g1 == g2 && s1 == s2 && o1 == o2,
        (D::Image { rect: r1, src: s1, image: i1, opacity: o1, zoom: z1, pixelated: p1 }, D::Image { rect: r2, src: s2, image: i2, opacity: o2, zoom: z2, pixelated: p2 }) => {
            r1 == r2 && s1 == s2 && D::same_image_pixels(i1, *z1, i2, *z2) && o1 == o2 && p1 == p2
        }
        (
            D::ImageTiled { image: i1, area: a1, origin: g1, tile: t1, repeat_x: x1, repeat_y: y1, opacity: o1, zoom: z1, pixelated: p1 },
            D::ImageTiled { image: i2, area: a2, origin: g2, tile: t2, repeat_x: x2, repeat_y: y2, opacity: o2, zoom: z2, pixelated: p2 },
        ) => D::same_image_pixels(i1, *z1, i2, *z2) && a1 == a2 && g1 == g2 && t1 == t2 && x1 == x2 && y1 == y2 && o1 == o2 && p1 == p2,
        (D::Line { x0: a0, y0: b0, x1: a1, y1: b1, width: w1, color: c1, style: s1 }, D::Line { x0: a2, y0: b2, x1: a3, y1: b3, width: w2, color: c2, style: s2 }) => {
            a0 == a2 && b0 == b2 && a1 == a3 && b1 == b3 && w1 == w2 && c1 == c2 && s1 == s2
        }
        (D::PushClip(a), D::PushClip(b)) => a == b,
        (D::PushClipRounded(a, q1), D::PushClipRounded(b, q2)) => a == b && q1 == q2,
        (D::PushClipPath { bounds: a, clip: p1, anchor: o1 }, D::PushClipPath { bounds: b, clip: p2, anchor: o2 }) => {
            a == b && o1 == o2 && p1.same(p2)
        }
        (D::PopClip, D::PopClip) | (D::PopTransform, D::PopTransform) | (D::PushFixed, D::PushFixed) | (D::PopFixed, D::PopFixed) => true,
        (D::PushTransform(a), D::PushTransform(b)) => a == b,
        (D::PushLayer(a), D::PushLayer(b)) => a == b,
        (D::PopLayer(a), D::PopLayer(b)) => a == b,
        (D::LayerBlend(a), D::LayerBlend(b)) => a == b,
        (D::LayerMask(a), D::LayerMask(b)) => nested_eq(a, b),
        (D::MaskComposite(a), D::MaskComposite(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|((i1, o1, l1), (i2, o2, l2))| o1 == o2 && l1 == l2 && nested_eq(i1, i2))
        }
        (D::Filtered { bounds: r1, filters: f1, items: i1, svg: s1 }, D::Filtered { bounds: r2, filters: f2, items: i2, svg: s2 }) => {
            r1 == r2 && f1 == f2 && same_svg(s1, s2) && nested_eq(i1, i2)
        }
        (D::BackdropFilter { rect: r1, radii: q1, filters: f1, svg: s1 }, D::BackdropFilter { rect: r2, radii: q2, filters: f2, svg: s2 }) => {
            r1 == r2 && q1 == q2 && f1 == f2 && same_svg(s1, s2)
        }
        (D::Blended { bounds: r1, mode: m1, opacity: o1, items: i1 }, D::Blended { bounds: r2, mode: m2, opacity: o2, items: i2 }) => {
            r1 == r2 && m1 == m2 && o1 == o2 && nested_eq(i1, i2)
        }
        (D::Isolated { bounds: r1, items: i1 }, D::Isolated { bounds: r2, items: i2 }) => r1 == r2 && nested_eq(i1, i2),
        (D::Transform3d(g1), D::Transform3d(g2)) => {
            g1.matrix == g2.matrix && g1.backface_hidden == g2.backface_hidden && g1.preserve == g2.preserve && g1.blend == g2.blend && nested_eq(&g1.items, &g2.items)
        }
        _ => false,
    }
}

/// `url()` filter definitions are the same object (or both absent).
fn same_svg<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        _ => false,
    }
}

/// Two item lists nested in a group (filter, blend, mask) paint the same
/// pixels. Animated images can change behind an unchanged `Arc`: never equal.
fn nested_eq(a: &[DisplayItem], b: &[DisplayItem]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| match y {
        DisplayItem::Image { image, .. } | DisplayItem::ImageTiled { image, .. } if image.is_animated() => false,
        _ => item_eq(x, y),
    })
}

/// Painted bounds of a drawing item in its local coordinates.
pub fn item_bounds(item: &DisplayItem) -> Option<Rect> {
    use DisplayItem as D;
    Some(match item {
        D::Rect { rect, .. } | D::RectRadii { rect, .. } | D::Border { rect, .. } | D::Image { rect, .. } => *rect,
        D::BoxShadow { rect, offset, blur, spread, .. } => {
            let e = blur.abs() * 2.0 + spread.abs() + offset.0.abs().max(offset.1.abs());
            Rect::new(rect.x - e, rect.y - e, rect.w + 2.0 * e, rect.h + 2.0 * e)
        }
        D::Text { x, y, size, text, letter_spacing, word_spacing, shadows, stroke, .. } => {
            // Generous: no glyph is wider than 1.5em plus spacing.
            let n = text.chars().count() as f32;
            let w = n * (size * 1.5 + letter_spacing.abs() + word_spacing.abs());
            let mut r = Rect::new(*x - size * 0.5, *y - size * 1.5, w + size, size * 2.3);
            if let Some(s) = stroke {
                let p = s.outset();
                r = r.inset(-p, -p, -p, -p);
            }
            for s in shadows {
                let e = s.blur.abs() * 2.0;
                let sr = r.translate(s.x, s.y);
                r = r.union(&Rect::new(sr.x - e, sr.y - e, sr.w + 2.0 * e, sr.h + 2.0 * e));
            }
            r
        }
        D::ImageTiled { area, .. } => *area,
        D::Line { x0, y0, x1, y1, width, .. } => {
            let (l, t) = (x0.min(*x1), y0.min(*y1));
            Rect::new(l - width, t - width, (x0 - x1).abs() + 2.0 * width, (y0 - y1).abs() + 2.0 * width)
        }
        D::PushLayer(r) | D::PushClip(r) | D::PushClipRounded(r, _) | D::PushClipPath { bounds: r, .. } => *r,
        D::Filtered { bounds, .. } | D::Isolated { bounds, .. } | D::Blended { bounds, .. } => *bounds,
        D::BackdropFilter { rect, filters, .. } => {
            let e = crate::filter::spread(filters);
            Rect::new(rect.x - e, rect.y - e, rect.w + 2.0 * e, rect.h + 2.0 * e)
        }
        _ => return None,
    })
}

/// Paint-state at a position in a list.
#[derive(Clone, Default)]
struct State {
    /// The pushed transforms, outermost first.
    transforms: Vec<rabbithole_gfx::Matrix>,
    fixed: bool,
    layers: Vec<Rect>,
    /// With a scroll position: the device bounds of the pushed clips
    /// (None: not known, no limit), and for each layer how many clips were
    /// open when it was pushed. Bounds of what changes are cut to them.
    clip_scroll: Option<(f32, f32)>,
    clips: Vec<Option<Rect>>,
    layer_clips: Vec<usize>,
}

impl State {
    fn clipped(scroll: (f32, f32)) -> State {
        State { clip_scroll: Some(scroll), ..State::default() }
    }

    fn step(&mut self, item: &DisplayItem) {
        use DisplayItem as D;
        match item {
            D::PushTransform(m) => self.transforms.push(*m),
            D::PopTransform => {
                self.transforms.pop();
            }
            D::PushFixed => self.fixed = true,
            D::PopFixed => self.fixed = false,
            D::PushLayer(r) => {
                self.layers.push(*r);
                self.layer_clips.push(self.clips.len());
            }
            D::PopLayer(_) => {
                self.layers.pop();
                self.layer_clips.pop();
            }
            D::PushClip(r) | D::PushClipRounded(r, _) | D::PushClipPath { bounds: r, .. } => {
                if let Some(sc) = self.clip_scroll {
                    let d = self.raw_device(*r, sc);
                    self.clips.push(d);
                }
            }
            D::PopClip => {
                self.clips.pop();
            }
            _ => {}
        }
    }

    /// Local coordinates at this position to device space.
    fn matrix(&self, scroll: (f32, f32)) -> rabbithole_gfx::Matrix {
        let mut m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        for t in &self.transforms {
            m = rabbithole_style::multiply_matrix(m, *t);
        }
        if !self.fixed {
            m = rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, -scroll.0, -scroll.1], m);
        }
        m
    }

    fn raw_device(&self, r: Rect, scroll: (f32, f32)) -> Option<Rect> {
        let m = self.matrix(scroll);
        if m.iter().any(|v| !v.is_finite()) {
            return None;
        }
        Some(rabbithole_gfx::path::transform_rect_bounds(&m, r))
    }

    fn cut(&self, mut r: Rect, clips: usize) -> Rect {
        for c in self.clips.iter().take(clips).flatten() {
            r = r.intersect(c);
        }
        r
    }

    /// Map local bounds to device space (the bounding box under any 2D
    /// transforms; None only for a transform that cannot be applied), cut to
    /// the clips open at this position when the state tracks them.
    fn to_device(&self, r: Rect, scroll: (f32, f32)) -> Option<Rect> {
        self.raw_device(r, scroll).map(|d| self.cut(d, self.clips.len()))
    }

    /// Device bounds of a 3D group at this position, cut like
    /// [`State::to_device`].
    fn group_device(&self, g: &crate::display_list::Group3d, scroll: (f32, f32)) -> Option<Rect> {
        let m = self.matrix(scroll);
        if m.iter().any(|v| !v.is_finite()) {
            return None;
        }
        let b = crate::paint3d::front_bounds(g, &m)?;
        (b.x.is_finite() && b.y.is_finite() && b.w.is_finite() && b.h.is_finite()).then(|| self.cut(b, self.clips.len()))
    }

    /// Device bounds of the `i`th open layer, cut to the clips that were open
    /// around it (a clip inside the layer does not limit its composite).
    fn layer_device(&self, i: usize, scroll: (f32, f32)) -> Option<Rect> {
        self.raw_device(self.layers[i], scroll).map(|d| self.cut(d, self.layer_clips[i]))
    }
}

/// Painted bounds of a balanced top-level run of items relative to
/// `scroll` (CSS px), if only translations apply and nothing in it is fixed.
pub fn run_bounds(items: &[DisplayItem], scroll: (f32, f32)) -> Option<Rect> {
    if items.iter().any(|i| matches!(i, DisplayItem::PushFixed)) {
        return None;
    }
    let mut out = Vec::new();
    if !range_damage_in(items, 0, items.len(), scroll, &mut out, &mut Walk::new(State::default())) {
        return None;
    }
    Some(out.into_iter().reduce(|a, b| a.union(&b)).unwrap_or(Rect::new(0.0, 0.0, 0.0, 0.0)))
}

/// Bounds of `items[from..to]` given the state before `from`.
fn range_damage(items: &[DisplayItem], from: usize, to: usize, scroll: (f32, f32), out: &mut Vec<Rect>) -> bool {
    range_damage_in(items, from, to, scroll, out, &mut Walk::new(State::clipped(scroll)))
}

/// The state before the item `at` of a list. Ranges asked for in list order
/// go on from the end of the one before instead of from the first item: a
/// change in every row of a long list walks the list once.
struct Walk {
    start: State,
    st: State,
    at: usize,
}

impl Walk {
    fn new(start: State) -> Walk {
        Walk { st: start.clone(), start, at: 0 }
    }

    fn go(&mut self, items: &[DisplayItem], to: usize) {
        if to < self.at {
            self.st = self.start.clone();
            self.at = 0;
        }
        for it in &items[self.at..to] {
            self.st.step(it);
        }
        self.at = to;
    }
}

/// [`range_damage`] with the state kept by `walk`, which says whether the
/// bounds are cut to the clips around them. `walk` ends at `to` when the
/// bounds are known.
fn range_damage_in(items: &[DisplayItem], from: usize, to: usize, scroll: (f32, f32), out: &mut Vec<Rect>, walk: &mut Walk) -> bool {
    let clip = walk.start.clip_scroll.is_some();
    walk.go(items, from);
    let st = &mut walk.st;
    // A changed item inside a layer changes the composite of the layer.
    for i in 0..st.layers.len() {
        match st.layer_device(i, scroll) {
            Some(r) => out.push(r),
            None => return false,
        }
    }
    // A transform / clip / layer / fixed scope opened or closed inside the
    // range whose partner lies outside changes unchanged items too.
    let mut depth = 0i32;
    for it in &items[from..to] {
        use DisplayItem as D;
        match it {
            D::PushTransform(_) | D::PushClip(_) | D::PushClipRounded(..) | D::PushClipPath { .. } | D::PushLayer(_) | D::PushFixed => depth += 1,
            D::PopTransform | D::PopClip | D::PopLayer(_) | D::PopFixed => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return false;
    }
    for it in &items[from..to] {
        if let DisplayItem::PopLayer(_) = it {
            if !st.layers.is_empty() {
                match st.layer_device(st.layers.len() - 1, scroll) {
                    Some(r) => out.push(r),
                    None => return false,
                }
            }
        }
        if let DisplayItem::Transform3d(g) = it {
            // (The bounds of a run place a layer: those stay unknown.)
            match st.group_device(g, scroll).filter(|_| clip) {
                Some(r) => out.push(r),
                None => return false,
            }
        }
        st.step(it);
        // A clip paints nothing: the items it clips (all inside the balanced
        // range) bound what changes, so a clip as large as the page is no damage.
        if clip && matches!(it, DisplayItem::PushClip(_) | DisplayItem::PushClipRounded(..) | DisplayItem::PushClipPath { .. }) {
            continue;
        }
        if let Some(b) = item_bounds(it) {
            match st.to_device(b, scroll) {
                Some(r) => out.push(r),
                None => return false,
            }
        }
    }
    walk.at = to;
    true
}

/// Device-space rectangles to repaint to go from a frame of `old` to one of
/// `new` at the same scroll position, or `None` for "repaint everything".
pub fn damage(old: &DisplayList, new: &DisplayList, scroll: (f32, f32)) -> Option<Vec<Rect>> {
    damage_by(&old.items, &new.items, scroll, item_eq)
}

/// [`damage`] between two runs of items (a layer of the plan, say) instead of
/// two whole lists. Rectangles are in the run's own space: viewport CSS px
/// for a fixed run, document CSS px less `scroll` for the others.
pub fn items_damage(old: &[DisplayItem], new: &[DisplayItem], scroll: (f32, f32)) -> Option<Vec<Rect>> {
    damage_by(old, new, scroll, item_eq)
}

/// Whether `items` (or a group inside them) draws a picture `shown_new` holds for.
fn has_picture(items: &[DisplayItem], shown_new: &dyn Fn(&rabbithole_gfx::Image) -> bool) -> bool {
    use DisplayItem as D;
    items.iter().any(|it| match it {
        D::Image { image, .. } | D::ImageTiled { image, .. } => shown_new(image),
        D::Filtered { items, .. } | D::Isolated { items, .. } | D::Blended { items, .. } | D::LayerMask(items) => has_picture(items, shown_new),
        D::MaskComposite(layers) => layers.iter().any(|(items, ..)| has_picture(items, shown_new)),
        D::Transform3d(g) => has_picture(&g.items, shown_new),
        _ => false,
    })
}

/// Device-space rectangles of the pictures of `list` for which `shown_new`
/// holds (an animated picture that changed its frame in place, behind the
/// same `Arc`): what to repaint when only those pictures changed.
///
/// - A picture inside a `filter`, blend or isolated group damages the whole
///   group (its bounds, grown by the filter's reach), since the group is
///   composited from its own offscreen pixels.
/// - Items that read what is painted below them (`backdrop-filter`, blend
///   modes) add their own rectangle when it meets the damage so far.
/// - `None` ("repaint everything") when a picture sits inside a 3D
///   transform or a mask, or a 3D blended plane could read the damage.
///
/// (A picture shared by several pages through one `Arc` advances for all of
/// them; each page repaints only after its own list reports it.)
pub fn picture_damage(list: &DisplayList, scroll: (f32, f32), shown_new: impl Fn(&rabbithole_gfx::Image) -> bool) -> Option<Vec<Rect>> {
    use DisplayItem as D;
    let shown_new: &dyn Fn(&rabbithole_gfx::Image) -> bool = &shown_new;
    let mut st = State::default();
    let mut out: Vec<Rect> = Vec::new();
    let meets = |out: &[Rect], r: &Rect| out.iter().any(|d| !d.intersect(r).is_empty());
    for it in &list.items {
        match it {
            D::Image { image, .. } | D::ImageTiled { image, .. } if shown_new(image) => {
                for l in &st.layers {
                    out.push(st.to_device(*l, scroll)?);
                }
                out.push(st.to_device(item_bounds(it)?, scroll)?);
            }
            D::Filtered { bounds, filters, items, .. } if has_picture(items, shown_new) => {
                let e = crate::filter::spread(filters);
                for l in &st.layers {
                    out.push(st.to_device(*l, scroll)?);
                }
                out.push(st.to_device(Rect::new(bounds.x - e, bounds.y - e, bounds.w + 2.0 * e, bounds.h + 2.0 * e), scroll)?);
            }
            D::Isolated { bounds, items } | D::Blended { bounds, items, .. } if has_picture(items, shown_new) => {
                for l in &st.layers {
                    out.push(st.to_device(*l, scroll)?);
                }
                out.push(st.to_device(*bounds, scroll)?);
            }
            D::Blended { bounds, .. } => {
                let r = st.to_device(*bounds, scroll)?;
                if meets(&out, &r) {
                    out.push(r);
                }
            }
            D::BackdropFilter { rect, filters, .. } => {
                let e = crate::filter::spread(filters);
                let r = st.to_device(Rect::new(rect.x - e, rect.y - e, rect.w + 2.0 * e, rect.h + 2.0 * e), scroll)?;
                if meets(&out, &r) {
                    out.push(r);
                }
            }
            D::LayerBlend(_) => {
                // Blends the layer being closed with what is below it.
                if let Some(l) = st.layers.last() {
                    let r = st.to_device(*l, scroll)?;
                    if meets(&out, &r) {
                        out.push(r);
                    }
                }
            }
            D::LayerMask(items) if has_picture(items, shown_new) => return None,
            D::MaskComposite(_) if has_picture(std::slice::from_ref(it), shown_new) => return None,
            D::Transform3d(g) => {
                if has_picture(&g.items, shown_new) || (g.blend != 0 && !out.is_empty()) {
                    return None;
                }
            }
            _ => {}
        }
        st.step(it);
    }
    let rects: Vec<Rect> = out.into_iter().map(|r| Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0)).collect();
    Some(merge_rects(rects))
}

/// Diagnostics: where two lists differ and why [`damage`] gives up.
pub fn diagnose(old: &DisplayList, new: &DisplayList, scroll: (f32, f32)) -> String {
    let (a, b) = (&old.items, &new.items);
    let n = a.len().min(b.len());
    let mut pre = 0;
    while pre < n && item_eq(&a[pre], &b[pre]) {
        pre += 1;
    }
    let mut suf = 0;
    while suf < n - pre && item_eq(&a[a.len() - 1 - suf], &b[b.len() - 1 - suf]) {
        suf += 1;
    }
    let name = |i: Option<&DisplayItem>| i.map_or(String::new(), |i| format!("{i:?}").chars().take_while(|c| c.is_alphanumeric()).collect());
    let (mut x, mut y) = (Vec::new(), Vec::new());
    let ok_a = balanced(a, pre, a.len() - suf).is_some_and(|(f, t)| range_damage(a, f, t, scroll, &mut x));
    let ok_b = balanced(b, pre, b.len() - suf).is_some_and(|(f, t)| range_damage(b, f, t, scroll, &mut y));
    format!("old={} new={} pre={pre} suf={suf} first_old={} first_new={} bounded_old={ok_a} bounded_new={ok_b}", a.len(), b.len(), name(a.get(pre)), name(b.get(pre)))
}

/// A static filtered subtree around a sibling of a video need not expand
/// the repaint to the whole group on every decoded frame. URL filters
/// and items with external paint state retain the conservative fallback.
pub fn video_damage(old: &DisplayList, new: &DisplayList, scroll: (f32, f32)) -> Option<Vec<Rect>> {
    video_items_damage(&old.items, &new.items, scroll)
}

/// [`video_damage`] between two runs of items.
pub fn video_items_damage(old: &[DisplayItem], new: &[DisplayItem], scroll: (f32, f32)) -> Option<Vec<Rect>> {
    fn equal(a: &DisplayItem, b: &DisplayItem) -> bool {
        use DisplayItem as D;
        match (a, b) {
            (D::Filtered { bounds: x, filters: fx, items: xs, svg: None },
             D::Filtered { bounds: y, filters: fy, items: ys, svg: None }) =>
                x == y && fx == fy && xs.len() == ys.len() && xs.iter().zip(ys).all(|(a, b)| equal(a, b)),
            (D::Image { image, .. } | D::ImageTiled { image, .. }, _) if image.is_animated() => false,
            _ => item_eq(a, b),
        }
    }
    damage_by(old, new, scroll, equal)
}

fn damage_by(a: &[DisplayItem], b: &[DisplayItem], scroll: (f32, f32), equal: impl Fn(&DisplayItem, &DisplayItem) -> bool) -> Option<Vec<Rect>> {
    let rects = changed_rects(a, b, scroll, equal)?;
    if rects.is_empty() { return Some(rects); }
    hold_groups(b, rects, scroll)
}

/// Does the item paint a 3D group (itself, or in a group that is composited
/// from its own pixels)?
fn has_group3d(it: &DisplayItem) -> bool {
    use DisplayItem as D;
    match it {
        D::Transform3d(_) => true,
        D::Filtered { items, .. } | D::Isolated { items, .. } | D::Blended { items, .. } | D::LayerMask(items) => items.iter().any(has_group3d),
        D::MaskComposite(layers) => layers.iter().any(|(items, ..)| items.iter().any(has_group3d)),
        _ => false,
    }
}

/// Grow the rectangles that meet a 3D group until they hold what shows of
/// it: a group is one texture sampled over its visible part, so painting a
/// piece of it alone would resample it on another grid (and draw its vector
/// pictures again at another size).
fn hold_groups(items: &[DisplayItem], rects: Vec<Rect>, scroll: (f32, f32)) -> Option<Vec<Rect>> {
    hold_groups_moved(items, rects, scroll, None)
}

/// [`hold_groups`] for the rectangles an embedder is about to paint, once it
/// has widened them to rows, joined them or added what a scroll exposes.
/// `windows`: what the kept pixels show and what they are to show now, both
/// relative to `scroll`. A group that the edge of either cuts was painted
/// from another part of itself and is painted again. `None`: a group has no
/// bounds, paint everything.
pub fn hold_groups_moved(items: &[DisplayItem], mut rects: Vec<Rect>, scroll: (f32, f32), windows: Option<(Rect, Rect)>) -> Option<Vec<Rect>> {
    if !items.iter().any(has_group3d) {
        return Some(rects);
    }
    let mut st = State::clipped(scroll);
    let mut groups = Vec::new();
    for it in items {
        if let DisplayItem::Transform3d(g) = it {
            groups.push(st.group_device(g, scroll)?);
        } else if has_group3d(it) {
            groups.push(st.to_device(item_bounds(it)?, scroll)?);
        }
        st.step(it);
    }
    let groups = groups.into_iter().filter(|g| !g.is_empty()).map(|g| Rect::new(g.x - 2.0, g.y - 2.0, g.w + 4.0, g.h + 4.0));
    let groups: Vec<Rect> = match windows {
        None => groups.collect(),
        Some((old, new)) => groups.filter_map(|g| {
            let shows = g.intersect(&new);
            if shows.is_empty() { return None; }
            if g.intersect(&old) != shows { rects.push(shows); }
            Some(shows)
        }).collect(),
    };
    loop {
        let mut grown = false;
        for r in &mut rects {
            for g in &groups {
                let holds = g.x > r.x - 0.5 && g.y > r.y - 0.5 && g.right() < r.right() + 0.5 && g.bottom() < r.bottom() + 0.5;
                if !holds && !r.intersect(g).is_empty() {
                    *r = r.union(g);
                    grown = true;
                }
            }
        }
        if !grown {
            return Some(rects);
        }
        rects = merge_rects(rects);
    }
}

fn changed_rects(a: &[DisplayItem], b: &[DisplayItem], scroll: (f32, f32), equal: impl Fn(&DisplayItem, &DisplayItem) -> bool) -> Option<Vec<Rect>> {
    // A layer that only changed its opacity keeps the structure of the list
    // (the same group opens and closes): lists are lined up ignoring the
    // opacity, and the layer's own rectangle is damage. Else one fading
    // layer among many (an animated grid of dots) makes the lines up fail,
    // and the run grows to the scope around the layer: the whole page.
    let aligned = |x: &DisplayItem, y: &DisplayItem| equal(x, y) || matches!((x, y), (DisplayItem::PopLayer(_), DisplayItem::PopLayer(_)));
    let n = a.len().min(b.len());
    let mut pre = 0;
    while pre < n && aligned(&a[pre], &b[pre]) {
        pre += 1;
    }
    let mut suf = 0;
    while suf < n - pre && aligned(&a[a.len() - 1 - suf], &b[b.len() - 1 - suf]) {
        suf += 1;
    }
    let margin = |v: Vec<Rect>| -> Vec<Rect> { v.into_iter().filter(|r| !r.is_empty()).map(|r| Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0)).collect() };
    // Lists of one length are compared item by item first. Lining them up
    // (`changed_runs`) tries many places for each change, is only needed when
    // their scopes do not match, and leaves out of the lined-up parts what
    // lies between two changes, a layer that fades there included.
    if a.len() == b.len() {
        let all = [(0, 0, a.len())];
        if pre == a.len() {
            return Some(merge_rects(margin(faded_layers(a, b, &all, scroll)?)));
        }
        // One picture replaced by another of the same size and place (a video
        // frame, an iframe's raster): only the pixels that differ.
        if a.len() - suf == pre + 1 {
            if let Some(area) = changed_picture_area(a, b, pre, scroll) {
                let mut rects = margin(faded_layers(a, b, &all, scroll)?);
                rects.extend(area.map(|r| Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0)));
                return Some(merge_rects(rects));
            }
        }
        // Lists whose scopes all match differ in single items (images
        // arriving, text updates): damage is just those items, not
        // everything between the first and the last.
        if let Some(rects) = pairwise_damage(a, b, scroll, &aligned) {
            let mut rects = margin(rects);
            rects.extend(margin(faded_layers(a, b, &all, scroll)?));
            return Some(merge_rects(rects));
        }
    }
    let runs = changed_runs(a, b, pre, suf, &aligned);
    let mut lined_up = Vec::new();
    let (mut ca, mut cb) = (0, 0);
    for &(af, at, _, bt) in &runs {
        lined_up.push((ca, cb, af - ca));
        (ca, cb) = (at, bt);
    }
    lined_up.push((ca, cb, a.len() - ca));
    let mut out = faded_layers(a, b, &lined_up, scroll)?;
    // Changes at several places of the list (an image arriving near the
    // viewport, a filtered one far below, painted in a later group) are
    // separate runs: one run from the first to the last would cover the
    // page in between. Each run that opens or closes a scope outside it
    // grows to the whole enclosing scope.
    let (mut walk_a, mut walk_b) = (Walk::new(State::clipped(scroll)), Walk::new(State::clipped(scroll)));
    for (af, at, bf, bt) in runs {
        let (Some((af, at)), Some((bf, bt))) = (balanced(a, af, at), balanced(b, bf, bt)) else { return None };
        if !range_damage_in(a, af, at, scroll, &mut out, &mut walk_a) || !range_damage_in(b, bf, bt, scroll, &mut out, &mut walk_b) {
            return None;
        }
    }
    // Anti-aliasing margin, then merge into a few rectangles.
    Some(merge_rects(margin(out)))
}

/// Bounds of the layers whose opacity differs between the lists, looking at
/// the stretches (start in `a`, start in `b`, length) that line up. `None`:
/// a layer without bounds, paint everything.
fn faded_layers(a: &[DisplayItem], b: &[DisplayItem], lined_up: &[(usize, usize, usize)], scroll: (f32, f32)) -> Option<Vec<Rect>> {
    let mut faded = Vec::new();
    for &(ia, ib, len) in lined_up {
        for (k, pair) in a[ia..ia + len].iter().zip(&b[ib..ib + len]).enumerate() {
            if matches!(pair, (DisplayItem::PopLayer(x), DisplayItem::PopLayer(y)) if x != y) {
                faded.push(ia + k);
            }
        }
    }
    let mut out = Vec::new();
    let mut st = State::clipped(scroll);
    let mut from = 0;
    for i in faded {
        for it in &a[from..i] {
            st.step(it);
        }
        from = i;
        out.push(st.layer_device(st.layers.len().checked_sub(1)?, scroll)?);
    }
    Some(out)
}

/// Items that must match again, and the furthest each list is searched for
/// them, before two differing places count as separate changes.
const RESYNC_RUN: usize = 8;
const RESYNC_SKIP: usize = 64;

/// The runs `(old from, old to, new from, new to)` where two lists differ
/// between their common prefix and suffix. Insertions, removals and
/// replacements of a few items apart make separate runs, so the items
/// between them stay out of the damage. Nothing found to line the lists up
/// again: the rest is one run.
fn changed_runs(a: &[DisplayItem], b: &[DisplayItem], pre: usize, suf: usize, equal: &impl Fn(&DisplayItem, &DisplayItem) -> bool) -> Vec<(usize, usize, usize, usize)> {
    let (a_end, b_end) = (a.len() - suf, b.len() - suf);
    let mut runs = Vec::new();
    let (mut i, mut j) = (pre, pre);
    loop {
        while i < a_end && j < b_end && equal(&a[i], &b[j]) {
            i += 1;
            j += 1;
        }
        if i >= a_end && j >= b_end {
            break;
        }
        // The smallest skip that lines the lists up again: the ends of the
        // differing range, or RESYNC_RUN items that are equal.
        let mut next = None;
        'search: for skip in 1..=RESYNC_SKIP {
            for di in 0..=skip {
                let (ii, jj) = (i + di, j + skip - di);
                if ii > a_end || jj > b_end {
                    continue;
                }
                if ii == a_end && jj == b_end || (ii + RESYNC_RUN <= a.len() && jj + RESYNC_RUN <= b.len() && (0..RESYNC_RUN).all(|k| equal(&a[ii + k], &b[jj + k]))) {
                    next = Some((ii, jj));
                    break 'search;
                }
            }
        }
        let (ii, jj) = next.unwrap_or((a_end, b_end));
        runs.push((i, ii, j, jj));
        (i, j) = (ii, jj);
    }
    runs
}

/// Bounds of the items that differ between two equally long lists whose
/// scope structure is the same (None: a scope item or a group differs).
fn pairwise_damage(a: &[DisplayItem], b: &[DisplayItem], scroll: (f32, f32), equal: &impl Fn(&DisplayItem, &DisplayItem) -> bool) -> Option<Vec<Rect>> {
    use DisplayItem as D;
    let mut st = State::clipped(scroll);
    let mut out = Vec::new();
    for (x, y) in a.iter().zip(b) {
        if equal(x, y) {
            st.step(x);
            continue;
        }
        let leaf = |i: &DisplayItem| !opens(i) && !closes(i) && !matches!(i, D::LayerMask(_) | D::MaskComposite(_) | D::LayerBlend(_));
        if !leaf(x) || !leaf(y) {
            return None;
        }
        let bounds = |i: &DisplayItem| match i {
            D::Transform3d(g) => st.group_device(g, scroll),
            _ => st.to_device(item_bounds(i)?, scroll),
        };
        let (dx, dy) = (bounds(x)?, bounds(y)?);
        for i in 0..st.layers.len() {
            out.push(st.layer_device(i, scroll)?);
        }
        out.push(dx);
        out.push(dy);
    }
    Some(out)
}

fn opens(i: &DisplayItem) -> bool {
    use DisplayItem as D;
    matches!(i, D::PushTransform(_) | D::PushClip(_) | D::PushClipRounded(..) | D::PushClipPath { .. } | D::PushLayer(_) | D::PushFixed)
}

fn closes(i: &DisplayItem) -> bool {
    use DisplayItem as D;
    matches!(i, D::PopTransform | D::PopClip | D::PopLayer(_) | D::PopFixed)
}

/// `items[from..to]` widened to a run whose scopes are all opened and
/// closed inside it (None: cannot be balanced).
fn balanced(items: &[DisplayItem], from: usize, to: usize) -> Option<(usize, usize)> {
    let (mut depth, mut unmatched_closes) = (0i64, 0usize);
    for it in &items[from..to] {
        if opens(it) {
            depth += 1;
        } else if closes(it) {
            if depth == 0 { unmatched_closes += 1 } else { depth -= 1 }
        }
    }
    let mut unmatched_opens = depth as usize;
    let (mut f, mut t) = (from, to);
    let mut nest = 0usize;
    while unmatched_closes > 0 {
        f = f.checked_sub(1)?;
        if closes(&items[f]) {
            nest += 1;
        } else if opens(&items[f]) {
            if nest > 0 { nest -= 1 } else { unmatched_closes -= 1 }
        }
    }
    nest = 0;
    while unmatched_opens > 0 {
        let it = items.get(t)?;
        t += 1;
        if opens(it) {
            nest += 1;
        } else if closes(it) {
            if nest > 0 { nest -= 1 } else { unmatched_opens -= 1 }
        }
    }
    Some((f, t))
}

rabbithole_tls::thread_local! {
    static WINDOW: std::cell::Cell<Option<Rect>> = const { std::cell::Cell::new(None) };
}

/// Run `f` (which computes damage) knowing that only the rectangles that
/// touch `window` (the same space as the damage) will be painted: the others
/// are dropped before the rest are merged, so pieces that move far off the
/// screen do not widen the repaint on it.
pub fn with_damage_window<R>(window: Rect, f: impl FnOnce() -> R) -> R {
    let old = WINDOW.with(|w| w.replace(Some(window)));
    let r = f();
    WINDOW.with(|w| w.set(old));
    r
}

/// Merge damage rectangles into a few (every pass over the display list
/// costs a full item walk, so fewer, slightly larger regions win).
pub fn merge_rects(rects: Vec<Rect>) -> Vec<Rect> {
    let window = WINDOW.with(|w| w.get());
    let mut rects: Vec<Rect> = rects.into_iter().filter(|r| r.w > 0.0 && r.h > 0.0 && window.map_or(true, |w| !w.intersect(r).is_empty())).collect();
    if rects.is_empty() {
        return rects;
    }
    rects.sort_by(|p, q| p.y.partial_cmp(&q.y).unwrap_or(std::cmp::Ordering::Equal));
    let mut merged: Vec<Rect> = Vec::new();
    for r in rects {
        match merged.last_mut() {
            Some(m) if !m.intersect(&r).is_empty() || (r.y <= m.bottom() + 8.0 && (m.union(&r).w * m.union(&r).h) < 1.5 * (m.w * m.h + r.w * r.h)) => {
                *m = m.union(&r);
            }
            _ => merged.push(r),
        }
    }
    let all = merged.iter().skip(1).fold(merged[0], |acc, r| acc.union(r));
    let sum: f32 = merged.iter().map(|r| r.w * r.h).sum();
    if merged.len() > 4 && all.w * all.h < 2.0 * sum {
        return vec![all];
    }
    // Many separate rectangles (a page full of moving pieces): merge the
    // neighbours that waste the least area, not everything into the box
    // around the page, which repaints the screen for pieces far off it.
    while merged.len() > 16 {
        let waste = |a: &Rect, b: &Rect| {
            let u = a.union(b);
            u.w * u.h - a.w * a.h - b.w * b.h
        };
        let mut best = (0, f32::MAX);
        for i in 0..merged.len() - 1 {
            let w = waste(&merged[i], &merged[i + 1]);
            if w < best.1 {
                best = (i, w);
            }
        }
        let b = merged.remove(best.0 + 1);
        merged[best.0] = merged[best.0].union(&b);
    }
    merged
}


/// The device-space area of `old[at]` that shows different pixels in
/// `new[at]`, when both are the same picture drawn the same way with only
/// its pixels replaced (outer None: not that case, or not cheaply bounded;
/// inner None: the pixels are the same).
fn changed_picture_area(old: &[DisplayItem], new: &[DisplayItem], at: usize, scroll: (f32, f32)) -> Option<Option<Rect>> {
    use DisplayItem as D;
    let (D::Image { rect: r1, src: s1, image: i1, opacity: o1, pixelated: p1, .. }, D::Image { rect: r2, src: s2, image: i2, opacity: o2, pixelated: p2, .. }) = (&old[at], &new[at]) else { return None };
    if r1 != r2 || s1 != s2 || o1 != o2 || p1 != p2 || (i1.width, i1.height) != (i2.width, i2.height) || i1.rgba.len() != i2.rgba.len()
        || i1.is_animated() || i2.is_animated() || i1.vector.is_some() || i2.vector.is_some() || s1.w <= 0.0 || s1.h <= 0.0 {
        return None;
    }
    let mut st = State::default();
    for it in &old[..at] {
        st.step(it);
    }
    if !st.layers.is_empty() {
        return None;
    }
    let (w, h) = (i1.width as usize, i1.height as usize);
    if i1.rgba.len() != w * h * 4 || w == 0 {
        return None;
    }
    let row = w * 4;
    let (mut y0, mut y1, mut x0, mut x1) = (usize::MAX, 0usize, usize::MAX, 0usize);
    for y in 0..h {
        let (a, b) = (&i1.rgba[y * row..(y + 1) * row], &i2.rgba[y * row..(y + 1) * row]);
        if a == b {
            continue;
        }
        // First and last differing 32-byte blocks, then their pixels.
        let first = a.chunks(32).zip(b.chunks(32)).position(|(p, q)| p != q).unwrap_or(0) * 32;
        let last_chunk = a.chunks(32).zip(b.chunks(32)).rposition(|(p, q)| p != q).unwrap_or(0);
        let last = (last_chunk * 32 + 32).min(row);
        y0 = y0.min(y);
        y1 = y;
        x0 = x0.min(first / 4);
        x1 = x1.max(last.div_ceil(4));
    }
    if y0 == usize::MAX {
        return Some(None);
    }
    // Source pixels -> destination, one source pixel of margin for sampling.
    let (kx, ky) = (r1.w / s1.w, r1.h / s1.h);
    let margin = 1.0;
    let dest = Rect::new(
        r1.x + (s1.x + x0 as f32 - margin) * kx,
        r1.y + (s1.y + y0 as f32 - margin) * ky,
        ((x1 - x0) as f32 + 2.0 * margin) * kx,
        ((y1 - y0 + 1) as f32 + 2.0 * margin) * ky,
    );
    st.to_device(dest.intersect(r1), scroll).map(Some)
}

#[cfg(test)]
mod picture_tests {
    use super::*;
    use rabbithole_gfx::Image;

    #[test]
    fn changing_the_vector_viewport_damages_the_existing_destination() {
        use rabbithole_gfx::{image::{Vector, VectorRender}, Point};
        struct Probe;
        impl VectorRender for Probe {
            fn render(&self, _: f32, _: f32, _: f32) -> Option<Image> { None }
        }
        let mut image = Image::new(1, 1, vec![0; 4]);
        image.vector = Some(Arc::new(Vector::new(None, None, None, Box::new(Probe))));
        let image = Arc::new(image);
        let rect = Rect::new(10.0, 20.0, 40.0, 20.0);
        let src = Rect::new(0.0, 0.0, 1.0, 1.0);
        let items = |zoom| [
            DisplayItem::Image { rect, src, image: image.clone(), opacity: 1.0, zoom, pixelated: false },
            DisplayItem::ImageTiled {
                image: image.clone(), area: rect, origin: Point { x: 10.0, y: 20.0 }, tile: (10.0, 10.0),
                repeat_x: true, repeat_y: true, opacity: 1.0, zoom, pixelated: false,
            },
        ];
        for (old, new) in items(1.0).into_iter().zip(items(2.0)) {
            let old = [old];
            assert!(items_damage(&old, &old, (0.0, 0.0)).unwrap().is_empty());
            let damage = items_damage(&old, &[new], (0.0, 0.0)).unwrap();
            assert_eq!(damage.len(), 1);
            assert_eq!(damage[0].intersect(&rect), rect);
        }
    }

    fn list(image: Image) -> DisplayList {
        let mut l = DisplayList::default();
        l.items.push(DisplayItem::Rect { rect: Rect::new(0.0, 0.0, 100.0, 100.0), color: rabbithole_gfx::Color::WHITE, radius: 0.0 });
        l.items.push(DisplayItem::Image { rect: Rect::new(10.0, 20.0, 40.0, 20.0), src: Rect::new(0.0, 0.0, 80.0, 40.0), image: Arc::new(image), opacity: 1.0, zoom: 1.0, pixelated: false });
        l.items.push(DisplayItem::Rect { rect: Rect::new(0.0, 90.0, 100.0, 10.0), color: rabbithole_gfx::Color::WHITE, radius: 0.0 });
        l
    }

    fn picture(changed: Option<(usize, usize, usize, usize)>) -> Image {
        let mut px = vec![200u8; 80 * 40 * 4];
        if let Some((x0, y0, x1, y1)) = changed {
            for y in y0..y1 {
                for x in x0..x1 {
                    px[(y * 80 + x) * 4] = 7;
                }
            }
        }
        Image::new(80, 40, px)
    }

    #[test]
    fn a_replaced_picture_damages_only_the_pixels_that_changed() {
        let old = list(picture(None));
        let new = list(picture(Some((40, 10, 60, 30))));
        let d = damage(&old, &new, (0.0, 0.0)).expect("bounded");
        assert_eq!(d.len(), 1);
        // Source pixels 40..60 x 10..30 are drawn at half size from (10, 20).
        let r = d[0];
        assert!(r.x <= 30.0 && r.right() >= 40.0 && r.y <= 25.0 && r.bottom() >= 35.0, "{r:?}");
        assert!(r.w < 25.0 && r.h < 17.0, "tighter than the whole picture: {r:?}");
        // Identical pixels in a new image: nothing to repaint.
        assert_eq!(damage(&old, &list(picture(None)), (0.0, 0.0)).unwrap(), Vec::<Rect>::new());
    }
}

#[cfg(test)]
mod filtered_tests {
    use super::*;
    use rabbithole_gfx::Color;
    use rabbithole_style::FilterOp;

    fn rect(y: f32) -> DisplayItem {
        DisplayItem::Rect { rect: Rect::new(0.0, y, 100.0, 50.0), color: Color::WHITE, radius: 0.0 }
    }

    fn list(tail_y: f32) -> DisplayList {
        let mut l = DisplayList::default();
        l.items.push(rect(0.0));
        l.items.push(DisplayItem::Filtered { bounds: Rect::new(0.0, 100.0, 100.0, 400.0), filters: vec![FilterOp::Blur(24.0)], items: vec![rect(100.0)], svg: None });
        l.items.push(rect(600.0));
        l.items.push(DisplayItem::Isolated { bounds: Rect::new(0.0, 700.0, 100.0, 50.0), items: vec![rect(700.0)] });
        l.items.push(rect(tail_y));
        l
    }

    /// Unchanged filtered / isolated groups are not damage: only the item
    /// that moved is repainted.
    #[test]
    fn unchanged_filtered_items_are_not_damage() {
        assert_eq!(damage(&list(900.0), &list(900.0), (0.0, 0.0)).unwrap(), Vec::<Rect>::new());
        let d = damage(&list(900.0), &list(950.0), (0.0, 0.0)).unwrap();
        assert!(d.iter().all(|r| r.y >= 890.0), "{d:?}");
        // A changed filter is damage over its bounds.
        let mut other = list(900.0);
        if let DisplayItem::Filtered { filters, .. } = &mut other.items[1] {
            *filters = vec![FilterOp::Blur(10.0)];
        }
        let d = damage(&list(900.0), &other, (0.0, 0.0)).unwrap();
        assert!(d.iter().any(|r| r.y <= 100.0 && r.bottom() >= 500.0), "{d:?}");
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;
    use rabbithole_gfx::Color;

    fn rect(y: f32) -> DisplayItem {
        DisplayItem::Rect { rect: Rect::new(0.0, y, 100.0, 50.0), color: Color::WHITE, radius: 0.0 }
    }

    #[test]
    fn text_outline_damage_covers_the_old_and_new_ink() {
        let run = |width, color| DisplayItem::Text {
            x: 100.0, y: 120.0, font: rabbithole_gfx::FontId(0), size: 12.0, color: Color::TRANSPARENT,
            text: "M".into(), letter_spacing: 0.0, word_spacing: 0.0, shadows: Box::default(),
            stroke: Some(crate::tree::GlyphStroke { width, color, first: false }),
            small_caps: false, oblique: false,
        };
        let old = [run(80.0, Color::BLACK)];
        for new in [[run(1.0, Color::BLACK)], [run(80.0, Color::WHITE)]] {
            let changed = items_damage(&old, &new, (0.0, 0.0)).expect("bounded");
            assert!(changed.iter().any(|r| r.x <= 60.0 && r.right() >= 140.0 && r.y <= 80.0 && r.bottom() >= 160.0));
        }
    }

    fn list(clip_h: f32) -> DisplayList {
        let mut l = DisplayList::default();
        l.items.push(rect(0.0));
        l.items.push(DisplayItem::PushClip(Rect::new(0.0, 100.0, 100.0, clip_h)));
        l.items.push(rect(100.0));
        l.items.push(DisplayItem::PopClip);
        l.items.push(rect(900.0));
        l
    }

    /// A changed scope opener (its closer is unchanged) damages what the
    /// scope paints instead of giving up; the clip itself paints nothing,
    /// so a clip as large as the page is no damage.
    #[test]
    fn a_changed_clip_damages_its_scope() {
        let d = damage(&list(200.0), &list(150.0), (0.0, 0.0)).expect("bounded");
        assert!(d.iter().any(|r| r.y <= 100.0 && r.bottom() >= 150.0), "{d:?}");
        let page_clip = |h: f32| {
            let mut l = list(h);
            l.items[1] = DisplayItem::PushClip(Rect::new(0.0, 0.0, 1200.0, h));
            l
        };
        let d = damage(&page_clip(6000.0), &page_clip(6050.0), (0.0, 0.0)).expect("bounded");
        assert!(d.iter().all(|r| r.bottom() < 500.0), "{d:?}");
        assert!(d.iter().all(|r| r.bottom() < 500.0), "{d:?}");
    }

    fn scaled(color: Color) -> DisplayList {
        let mut l = DisplayList::default();
        l.items.push(rect(0.0));
        l.items.push(DisplayItem::PushTransform([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]));
        l.items.push(DisplayItem::Rect { rect: Rect::new(0.0, 100.0, 100.0, 50.0), color, radius: 0.0 });
        l.items.push(rect(300.0));
        l.items.push(DisplayItem::PopTransform);
        l.items.push(rect(2000.0));
        l
    }

    /// A changed item under a scaling transform is bounded in device space,
    /// and the unchanged items around it are left alone.
    #[test]
    fn a_changed_item_under_a_scale_is_bounded() {
        let d = damage(&scaled(Color::WHITE), &scaled(Color::BLACK), (0.0, 0.0)).expect("bounded");
        assert!(d.iter().any(|r| r.y <= 200.0 && r.bottom() >= 300.0 && r.right() >= 200.0), "{d:?}");
        assert!(d.iter().all(|r| r.bottom() < 400.0), "{d:?}");
    }
}

#[cfg(test)]
mod separate_change_tests {
    use super::*;
    use rabbithole_gfx::Color;

    fn rect(y: f32) -> DisplayItem {
        DisplayItem::Rect { rect: Rect::new(0.0, y, 100.0, 10.0), color: Color::WHITE, radius: 0.0 }
    }

    /// 40 rows, then 40 more painted later (as filtered items are); `first`
    /// and `second` add one extra item at the given row of each group.
    fn list(first: Option<usize>, second: Option<usize>) -> DisplayList {
        let mut l = DisplayList::default();
        for group in 0..2 {
            for row in 0..40 {
                l.items.push(rect((group * 1000 + row * 20) as f32));
                if (group == 0 && first == Some(row)) || (group == 1 && second == Some(row)) {
                    l.items.push(rect((group * 1000 + row * 20 + 5) as f32));
                }
            }
        }
        l
    }

    /// Items inserted far apart in the list are separate damage: the rows
    /// between them are not repainted.
    #[test]
    fn insertions_far_apart_do_not_damage_what_lies_between() {
        let d = damage(&list(None, None), &list(Some(35), Some(3)), (0.0, 0.0)).expect("bounded");
        assert!(!d.is_empty());
        let covered = |y: f32| d.iter().any(|r| r.y <= y && r.bottom() >= y);
        assert!(!covered(400.0) && !covered(1200.0), "unchanged rows between the changes: {d:?}");
        assert!(covered(705.0) && covered(1065.0), "{d:?}");
    }
}

/// Where an animated picture is painted, for the damage of one animation
/// step without comparing display lists (see [`AnimTable`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnimSpace {
    /// Rectangles in document CSS px (transforms applied, scroll not).
    Page,
    /// Rectangles in viewport CSS px (inside a `position: fixed` group).
    Fixed,
    /// Inside the `position: sticky` box `list.sticky[i]`: its painted
    /// bounds move by the box's current displacement, read when the damage
    /// is asked for (it follows the scroll, the table does not).
    Sticky(usize),
    /// Not known cheaply (3D transform, mask, nested or mixed sticky/fixed
    /// scopes): the damage is the whole list diff.
    Unknown,
}

/// One painting of an animated picture: the rectangles it (and the layers
/// around it) can change.
#[derive(Debug, Clone)]
pub struct AnimUse {
    pub space: AnimSpace,
    pub rects: Vec<Rect>,
}

/// Side table of a display list: for every animated image (identity: the
/// `Arc` pointer) where it is painted. Built in one pass over the list;
/// valid until the list is rebuilt or its images are swapped. A step of an
/// animation asks it for damage rectangles directly, with no clone of the
/// list and no diff.
#[derive(Debug, Default, Clone)]
pub struct AnimTable {
    images: Vec<Arc<rabbithole_gfx::Image>>,
    uses: HashMap<usize, Vec<AnimUse>>,
}

fn image_key(i: &Arc<rabbithole_gfx::Image>) -> usize {
    Arc::as_ptr(i) as *const u8 as usize
}

impl AnimTable {
    pub fn build(list: &DisplayList) -> AnimTable {
        let mut t = AnimTable::default();
        let sticky: HashMap<usize, usize> = list.sticky.iter().enumerate().filter(|(_, p)| p.port.is_none()).map(|(n, p)| (p.item, n)).collect();
        let mut st = State::default();
        // Per open transform: the sticky box it is, if any.
        let mut open: Vec<Option<usize>> = Vec::new();
        for (i, it) in list.items.iter().enumerate() {
            use DisplayItem as D;
            match it {
                D::PushTransform(_) => open.push(sticky.get(&i).copied()),
                D::PopTransform => {
                    open.pop();
                }
                _ => {}
            }
            let sticks: Vec<usize> = open.iter().flatten().copied().collect();
            match it {
                D::Image { image, .. } | D::ImageTiled { image, .. } => {
                    if image.is_animated() {
                        let b = item_bounds(it).unwrap_or_default();
                        t.add(&st, &sticks, image, vec![b], false);
                    }
                }
                D::Filtered { items, .. } | D::Blended { items, .. } | D::Isolated { items, .. } => {
                    let b = item_bounds(it).unwrap_or_default();
                    t.nested(&st, &sticks, items, b, false);
                }
                D::Transform3d(g) => t.nested(&st, &sticks, &g.items, Rect::default(), true),
                D::LayerMask(items) => t.nested(&st, &sticks, items, Rect::default(), true),
                D::MaskComposite(parts) => {
                    for (items, _, _) in parts {
                        t.nested(&st, &sticks, items, Rect::default(), true);
                    }
                }
                _ => {}
            }
            st.step(it);
        }
        t
    }

    fn nested(&mut self, st: &State, sticks: &[usize], items: &[DisplayItem], group: Rect, unknown: bool) {
        for it in items {
            use DisplayItem as D;
            match it {
                D::Image { image, .. } | D::ImageTiled { image, .. } => {
                    if image.is_animated() {
                        self.add(st, sticks, image, vec![group], unknown);
                    }
                }
                D::Filtered { items, .. } | D::Blended { items, .. } | D::Isolated { items, .. } => self.nested(st, sticks, items, group, unknown),
                D::Transform3d(g) => self.nested(st, sticks, &g.items, group, true),
                D::LayerMask(items) => self.nested(st, sticks, items, group, true),
                D::MaskComposite(parts) => {
                    for (items, _, _) in parts {
                        self.nested(st, sticks, items, group, true);
                    }
                }
                _ => {}
            }
        }
    }

    /// `local`: the bounds in the coordinates of the current scope (the
    /// layers around it are added here).
    fn add(&mut self, st: &State, sticks: &[usize], image: &Arc<rabbithole_gfx::Image>, local: Vec<Rect>, unknown: bool) {
        let mut local = local;
        local.extend(st.layers.iter().copied());
        let space = if unknown || sticks.len() > 1 || (sticks.len() == 1 && (st.fixed || st.transforms.len() != 1 || !st.layers.is_empty())) {
            AnimSpace::Unknown
        } else if let Some(&n) = sticks.first() {
            AnimSpace::Sticky(n)
        } else if st.fixed {
            AnimSpace::Fixed
        } else {
            AnimSpace::Page
        };
        let mut rects = Vec::new();
        let mut space = space;
        if space != AnimSpace::Unknown {
            for r in local {
                if r.w <= 0.0 && r.h <= 0.0 {
                    continue;
                }
                match st.to_device(r, (0.0, 0.0)) {
                    Some(d) => rects.push(d),
                    None => space = AnimSpace::Unknown,
                }
            }
        }
        if !self.uses.contains_key(&image_key(image)) {
            self.images.push(image.clone());
        }
        self.uses.entry(image_key(image)).or_default().push(AnimUse { space, rects });
    }

    /// The animated images of the list (to freeze their frames for a paint).
    pub fn images(&self) -> &[Arc<rabbithole_gfx::Image>] {
        &self.images
    }

    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }

    /// Every painting of `image` has a known place.
    pub fn bounded(&self, image: &Arc<rabbithole_gfx::Image>) -> bool {
        self.uses.get(&image_key(image)).is_some_and(|u| u.iter().all(|u| u.space != AnimSpace::Unknown))
    }

    /// Rectangles (CSS px, relative to `scroll` like [`damage`]) that
    /// repaint every painting of the images `stepped`; `None` when one has
    /// no known place (repaint everything).
    pub fn damage(&self, stepped: &HashSet<usize>, list: &DisplayList, scroll: (f32, f32)) -> Option<Vec<Rect>> {
        let mut out = Vec::new();
        for key in stepped {
            for u in self.uses.get(key)? {
                match u.space {
                    AnimSpace::Page => out.extend(u.rects.iter().map(|r| r.translate(-scroll.0, -scroll.1))),
                    AnimSpace::Fixed => out.extend(u.rects.iter().copied()),
                    AnimSpace::Sticky(n) => {
                        let p = list.sticky.get(n)?;
                        // Where the box is painted now: its bounds (before the
                        // displacement) moved by the current PushTransform.
                        let DisplayItem::PushTransform(m) = list.items.get(p.item)? else { return None };
                        out.push(p.bounds.translate(m[4] - scroll.0, m[5] - scroll.1));
                    }
                    AnimSpace::Unknown => return None,
                }
            }
        }
        let rects: Vec<Rect> = out.into_iter().map(|r| Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0)).collect();
        Some(merge_rects(rects))
    }
}

/// Image keys (see [`AnimTable`]) are `Arc` pointers.
pub fn anim_key(image: &Arc<rabbithole_gfx::Image>) -> usize {
    image_key(image)
}

#[cfg(test)]
mod anim_table_tests {
    use super::*;
    use rabbithole_gfx::image::AnimFrame;
    use rabbithole_gfx::Color;

    fn gif() -> Arc<rabbithole_gfx::Image> {
        let mut i = rabbithole_gfx::Image::new(2, 2, vec![0; 16]);
        i.anim = Some(Arc::new(rabbithole_gfx::image::Animation::new(
            vec![AnimFrame { rgba: vec![0; 16], delay_ms: 50 }, AnimFrame { rgba: vec![255; 16], delay_ms: 50 }],
            0,
        )));
        Arc::new(i)
    }

    fn pic(image: &Arc<rabbithole_gfx::Image>, x: f32, y: f32) -> DisplayItem {
        DisplayItem::Image { rect: Rect::new(x, y, 60.0, 40.0), src: Rect::new(0.0, 0.0, 2.0, 2.0), image: image.clone(), opacity: 1.0, zoom: 1.0, pixelated: false }
    }

    fn list(items: Vec<DisplayItem>) -> DisplayList {
        DisplayList { items, ..Default::default() }
    }

    /// The table's rectangles cover what the list diff gives for a step.
    fn covers_the_diff(l: &DisplayList, image: &Arc<rabbithole_gfx::Image>, scroll: (f32, f32)) -> Vec<Rect> {
        let table = AnimTable::build(l);
        assert!(table.bounded(image), "{table:?}");
        let got = table.damage(&HashSet::from([anim_key(image)]), l, scroll).expect("bounded");
        let diff = damage(l, &l.clone(), scroll).expect("diff bounded");
        assert!(!diff.is_empty());
        for d in &diff {
            assert!(got.iter().any(|g| g.x <= d.x + 0.01 && g.y <= d.y + 0.01 && g.right() >= d.right() - 0.01 && g.bottom() >= d.bottom() - 0.01), "diff {d:?} not in {got:?}");
        }
        got
    }

    #[test]
    fn a_page_picture_has_its_document_rectangle() {
        let g = gif();
        let l = list(vec![DisplayItem::Rect { rect: Rect::new(0.0, 0.0, 10.0, 10.0), color: Color::WHITE, radius: 0.0 }, pic(&g, 5.0, 300.0)]);
        let got = covers_the_diff(&l, &g, (0.0, 200.0));
        assert_eq!(got.len(), 1);
        assert!((got[0].y - 98.0).abs() < 0.01, "{got:?}");
    }

    #[test]
    fn a_fixed_picture_does_not_follow_the_scroll() {
        let g = gif();
        let l = list(vec![DisplayItem::PushFixed, pic(&g, 0.0, 10.0), DisplayItem::PopFixed]);
        let got = covers_the_diff(&l, &g, (0.0, 500.0));
        assert!((got[0].y - 8.0).abs() < 0.01, "{got:?}");
    }

    #[test]
    fn a_transform_and_a_layer_widen_the_rectangle() {
        let g = gif();
        let layer = Rect::new(0.0, 0.0, 400.0, 400.0);
        let l = list(vec![DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, 100.0, 50.0]), DisplayItem::PushLayer(layer), pic(&g, 0.0, 0.0), DisplayItem::PopLayer(0.5), DisplayItem::PopTransform]);
        let got = covers_the_diff(&l, &g, (0.0, 0.0));
        assert!(got.iter().any(|r| r.x <= 100.0 && r.right() >= 500.0 && r.bottom() >= 450.0), "the layer is damaged too: {got:?}");
    }

    #[test]
    fn a_picture_inside_a_filtered_group_damages_the_group() {
        let g = gif();
        let l = list(vec![DisplayItem::Filtered { bounds: Rect::new(10.0, 10.0, 200.0, 100.0), filters: Vec::new(), items: vec![pic(&g, 20.0, 20.0)], svg: None }]);
        let table = AnimTable::build(&l);
        let got = table.damage(&HashSet::from([anim_key(&g)]), &l, (0.0, 0.0)).expect("bounded");
        assert!(got[0].w >= 200.0 && got[0].h >= 100.0, "{got:?}");
    }

    #[test]
    fn two_uses_of_one_picture_both_count_and_an_unknown_image_asks_for_the_diff() {
        let g = gif();
        let h = gif();
        let l = list(vec![pic(&g, 0.0, 0.0), pic(&g, 0.0, 500.0), pic(&h, 0.0, 900.0)]);
        let table = AnimTable::build(&l);
        let got = table.damage(&HashSet::from([anim_key(&g)]), &l, (0.0, 0.0)).expect("bounded");
        assert_eq!(got.len(), 2, "both uses of one image: {got:?}");
        assert_eq!(table.images().len(), 2);
        assert!(table.damage(&HashSet::from([12345usize]), &l, (0.0, 0.0)).is_none(), "an unknown image asks for the full diff");
    }
}


#[cfg(test)]
mod fade_tests {
    use super::*;
    use rabbithole_gfx::Color;

    fn dot(i: usize, opacity: f32, items: &mut Vec<DisplayItem>) {
        let r = Rect::new(10.0 + 8.0 * i as f32, 500.0, 3.0, 3.0);
        items.push(DisplayItem::PushLayer(r));
        items.push(DisplayItem::Rect { rect: r, color: Color::WHITE, radius: 0.0 });
        items.push(DisplayItem::PopLayer(opacity));
    }

    /// A page-wide clip around a grid of dots that fade, and a long tail.
    fn page(opacity: impl Fn(usize) -> f32) -> DisplayList {
        let mut items = vec![DisplayItem::PushClip(Rect::new(0.0, 0.0, 1200.0, 6000.0))];
        for i in 0..40 {
            dot(i, opacity(i), &mut items);
            // Something unchanged and short between the dots.
            items.push(DisplayItem::Rect { rect: Rect::new(0.0, 900.0 + i as f32, 100.0, 1.0), color: Color::WHITE, radius: 0.0 });
        }
        for i in 0..30 {
            items.push(DisplayItem::Rect { rect: Rect::new(0.0, 2000.0 + 20.0 * i as f32, 200.0, 10.0), color: Color::WHITE, radius: 0.0 });
        }
        items.push(DisplayItem::PopClip);
        let mut l = DisplayList::default();
        l.items = items;
        l
    }

    fn area(d: &[Rect]) -> f32 {
        d.iter().map(|r| r.w * r.h).sum()
    }

    /// Layers that only changed their opacity damage their own rectangles,
    /// not the scope around them.
    #[test]
    fn fading_layers_damage_only_their_own_rectangles() {
        let d = damage(&page(|i| 0.5 + 0.01 * i as f32), &page(|i| 0.4 + 0.01 * i as f32), (0.0, 0.0)).unwrap();
        assert!(!d.is_empty());
        assert!(area(&d) < 1200.0 * 6000.0 * 0.05, "{d:?}");
        assert!(d.iter().all(|r| r.y >= 490.0 && r.bottom() <= 515.0), "{d:?}");
    }

    /// Dots that start or stop being a layer (opacity 1 draws no layer) among
    /// dots that keep fading still damage only where they are.
    #[test]
    fn a_fading_grid_with_changing_dots_stays_local() {
        let mut a = page(|i| 0.5 + 0.01 * i as f32);
        let mut b = page(|i| 0.3 + 0.01 * i as f32);
        // Dot 5 of the second frame is fully opaque: a plain rectangle.
        let at = b.items.iter().position(|i| matches!(i, DisplayItem::PushLayer(r) if r.x == 50.0)).unwrap();
        b.items.splice(at..at + 3, [DisplayItem::Rect { rect: Rect::new(50.0, 500.0, 3.0, 3.0), color: Color::WHITE, radius: 0.0 }]);
        let d = damage(&a, &b, (0.0, 0.0)).unwrap();
        assert!(area(&d) < 1200.0 * 6000.0 * 0.05, "{d:?}");
        a.items.clear();
    }

    #[test]
    fn equal_opacity_is_no_damage() {
        assert_eq!(damage(&page(|_| 0.5), &page(|_| 0.5), (0.0, 0.0)).unwrap(), Vec::<Rect>::new());
    }
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    /// Many small pieces spread over a tall page do not become one rectangle
    /// around the page.
    /// Pieces that move far off the painted window do not widen the repaint on it.
    #[test]
    fn rectangles_outside_the_window_are_left_out_before_merging() {
        let rects: Vec<Rect> = (0..40).map(|i| Rect::new(100.0, 100.0 + 400.0 * i as f32, 50.0, 50.0)).collect();
        let all = merge_rects(rects.clone());
        let area = |v: &[Rect]| v.iter().map(|r| r.w * r.h).sum::<f32>();
        let win = with_damage_window(Rect::new(0.0, 0.0, 1200.0, 1000.0), || merge_rects(rects));
        assert!(win.len() <= 3 && area(&win) < 1200.0 * 1000.0, "{win:?}");
        assert!(win.iter().all(|r| r.y < 1000.0), "{win:?}");
        assert!(area(&all) > area(&win));
        // The window is gone afterwards.
        assert_eq!(merge_rects(vec![Rect::new(0.0, 5000.0, 10.0, 10.0)]).len(), 1);
    }

    #[test]
    fn many_distant_rectangles_do_not_merge_into_the_page() {
        let rects: Vec<Rect> = (0..60).map(|i| Rect::new(100.0 + (i % 3) as f32 * 300.0, 100.0 + 250.0 * i as f32, 80.0, 40.0)).collect();
        let m = merge_rects(rects.clone());
        assert!(m.len() <= 16, "{}", m.len());
        let area: f32 = m.iter().map(|r| r.w * r.h).sum();
        assert!(area < 1200.0 * 15000.0 * 0.5, "{area}");
        // Every piece stays covered.
        assert!(rects.iter().all(|r| m.iter().any(|g| g.x <= r.x && g.y <= r.y && g.right() >= r.right() && g.bottom() >= r.bottom())));
    }
}

#[cfg(test)]
mod clip_tests {
    use super::*;
    use rabbithole_gfx::Color;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> DisplayItem {
        DisplayItem::Rect { rect: Rect::new(x, y, w, h), color: Color::WHITE, radius: 0.0 }
    }

    /// A horizontal track of tall panels that slides inside a window: the
    /// page-sized panels are clipped to the window.
    fn page(shift: f32) -> DisplayList {
        let mut l = DisplayList::default();
        l.items.push(rect(0.0, 0.0, 1200.0, 6000.0));
        l.items.push(DisplayItem::PushClip(Rect::new(0.0, 100.0, 1200.0, 700.0)));
        l.items.push(DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, shift, 0.0]));
        for i in 0..5 {
            l.items.push(rect(1200.0 * i as f32, 0.0, 1200.0, 6000.0));
        }
        l.items.push(DisplayItem::PopTransform);
        l.items.push(DisplayItem::PopClip);
        l.items.push(rect(0.0, 5000.0, 100.0, 10.0));
        l
    }

    #[test]
    fn a_sliding_track_damages_only_its_window() {
        let d = damage(&page(0.0), &page(-2.5), (0.0, 0.0)).unwrap();
        assert!(!d.is_empty());
        assert!(d.iter().all(|r| r.y >= 90.0 && r.bottom() <= 810.0 && r.x >= -10.0 && r.right() <= 1210.0), "{d:?}");
    }

    /// The same list scrolled: the window is where the clip lands on screen.
    #[test]
    fn the_window_follows_the_scroll() {
        let d = damage(&page(0.0), &page(-2.5), (0.0, 50.0)).unwrap();
        assert!(d.iter().all(|r| r.y >= 40.0 && r.bottom() <= 760.0), "{d:?}");
    }
}

#[cfg(test)]
mod row_tests {
    use super::*;
    use rabbithole_gfx::Color;
    use std::cell::Cell;

    fn rect(y: f32, w: f32, color: Color) -> DisplayItem {
        DisplayItem::Rect { rect: Rect::new(0.0, y, w, 10.0), color, radius: 0.0 }
    }

    /// Most rows of a long list change at once (every entry of a list is
    /// marked as done): finding what to paint takes a few looks at each item.
    #[test]
    fn a_change_of_every_row_is_compared_item_by_item() {
        let list = |color| (0..400).flat_map(|i| [rect(i as f32 * 40.0, 300.0, Color::WHITE), rect(i as f32 * 40.0 + 20.0, 100.0, color)]).collect::<Vec<_>>();
        let (a, b) = (list(Color::WHITE), list(Color::BLACK));
        let looks = Cell::new(0usize);
        let rects = changed_rects(&a, &b, (0.0, 0.0), |x, y| {
            looks.set(looks.get() + 1);
            item_eq(x, y)
        }).unwrap();
        assert!(!rects.is_empty() && rects.iter().all(|r| r.right() <= 102.0), "{rects:?}");
        assert!(looks.get() <= 4 * a.len(), "{} comparisons for {} items", looks.get(), a.len());
    }

    /// Every row gets one item more, inside clips, moved boxes and layers: the
    /// places found on one walk of the lists are those found from the start.
    #[test]
    fn a_new_item_in_every_row_is_found_on_one_walk() {
        let list = |more: bool| {
            let mut l = Vec::new();
            for i in 0..60 {
                let y = i as f32 * 60.0;
                l.push(rect(y, 400.0, Color::WHITE));
                l.push(DisplayItem::PushClip(Rect::new(0.0, y, 300.0 - i as f32, 50.0)));
                l.push(DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, 10.0, 5.0]));
                if i % 7 == 3 { l.push(DisplayItem::PushLayer(Rect::new(0.0, y, 250.0, 40.0))); }
                l.push(rect(y, 200.0, Color::WHITE));
                if more { l.push(rect(y + 20.0, 500.0, Color::BLACK)); }
                if i % 7 == 3 { l.push(DisplayItem::PopLayer(0.5)); }
                l.push(DisplayItem::PopTransform);
                l.push(DisplayItem::PopClip);
                for k in 0..8 { l.push(rect(y + 50.0 + k as f32, 400.0, Color::WHITE)); }
            }
            l
        };
        let (a, b) = (list(false), list(true));
        for scroll in [(0.0, 0.0), (15.0, 900.0)] {
            let runs = changed_runs(&a, &b, 0, 0, &item_eq);
            assert!(runs.len() >= 50, "{}", runs.len());
            let mut out = Vec::new();
            for (af, at, bf, bt) in runs {
                let ((af, at), (bf, bt)) = (balanced(&a, af, at).unwrap(), balanced(&b, bf, bt).unwrap());
                assert!(range_damage(&a, af, at, scroll, &mut out) && range_damage(&b, bf, bt, scroll, &mut out));
            }
            let out = out.into_iter().filter(|r| !r.is_empty()).map(|r| Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0)).collect();
            assert_eq!(items_damage(&a, &b, scroll).unwrap(), merge_rects(out));
        }
    }

    /// A layer fades between two changed items that lie outside it.
    #[test]
    fn a_layer_that_fades_between_changed_items_is_damage() {
        let list = |color, opacity| vec![
            rect(0.0, 100.0, color),
            DisplayItem::PushLayer(Rect::new(0.0, 500.0, 100.0, 10.0)),
            rect(500.0, 100.0, Color::WHITE),
            DisplayItem::PopLayer(opacity),
            rect(1000.0, 100.0, color),
        ];
        let d = items_damage(&list(Color::WHITE, 0.5), &list(Color::BLACK, 0.8), (0.0, 0.0)).unwrap();
        for y in [0.0, 500.0, 1000.0] {
            assert!(d.iter().any(|r| r.y <= y && r.bottom() >= y + 10.0 && r.right() >= 100.0), "{y}: {d:?}");
        }
        assert!(d.iter().all(|r| r.h < 20.0), "{d:?}");
    }
}

#[cfg(test)]
mod group3d_tests {
    use super::*;
    use crate::display_list::Group3d;
    use rabbithole_gfx::{mat4, Color};

    fn rect(x: f32, y: f32, color: Color) -> DisplayItem {
        DisplayItem::Rect { rect: Rect::new(x, y, 100.0, 50.0), color, radius: 0.0 }
    }

    /// A row, a clipped 3D group turned about a vertical axis at y = 200, and a row below.
    fn list(turn: f32, inside: Color, below: Color) -> Vec<DisplayItem> {
        let turned = mat4::mul(&mat4::translate(50.0, 0.0, 0.0), &mat4::mul(&mat4::rotate(0.0, 1.0, 0.0, turn as _), &mat4::translate(-50.0, 0.0, 0.0)));
        vec![
            rect(0.0, 0.0, Color::WHITE),
            DisplayItem::PushClip(Rect::new(0.0, 200.0, 300.0, 50.0)),
            DisplayItem::Transform3d(Box::new(Group3d { matrix: turned, backface_hidden: false, preserve: false, blend: 0, items: vec![rect(0.0, 200.0, inside)] })),
            DisplayItem::PopClip,
            rect(0.0, 1000.0, below),
        ]
    }

    /// A list built again with the same 3D group in it asked for a repaint
    /// of everything, whatever had changed.
    #[test]
    fn an_unchanged_group_is_no_damage() {
        let a = list(0.7, Color::WHITE, Color::WHITE);
        assert_eq!(items_damage(&a, &list(0.7, Color::WHITE, Color::WHITE), (0.0, 0.0)).unwrap(), Vec::<Rect>::new());
        let d = items_damage(&a, &list(0.7, Color::WHITE, Color::BLACK), (0.0, 0.0)).expect("bounded");
        assert!(!d.is_empty() && d.iter().all(|r| r.y > 900.0), "{d:?}");
    }

    #[test]
    fn a_changed_group_damages_what_shows_of_it() {
        let a = list(0.7, Color::WHITE, Color::WHITE);
        for b in [list(0.2, Color::WHITE, Color::WHITE), list(0.7, Color::BLACK, Color::WHITE)] {
            let d = items_damage(&a, &b, (0.0, 0.0)).expect("bounded");
            assert!(d.iter().any(|r| r.y <= 200.0 && r.bottom() >= 250.0 && r.x <= 12.0 && r.right() >= 88.0), "{d:?}");
            assert!(d.iter().all(|r| r.y > 190.0 && r.bottom() < 260.0), "{d:?}");
        }
        // Added next to unchanged items.
        let mut without = a.clone();
        without.remove(2);
        let d = items_damage(&without, &a, (0.0, 0.0)).expect("bounded");
        assert!(d.iter().all(|r| r.y > 190.0 && r.bottom() < 260.0) && !d.is_empty(), "{d:?}");
    }

    /// A plane that reaches behind the viewer has no bounds: a change of it
    /// repaints everything, an unchanged one is still no damage.
    #[test]
    fn a_group_behind_the_viewer_is_not_bounded() {
        let near = |color, below| {
            let mut l = list(0.7, color, below);
            let DisplayItem::Transform3d(g) = &mut l[2] else { unreachable!() };
            g.matrix = mat4::mul(&mat4::perspective(Some(20.0)), &g.matrix);
            l
        };
        let a = near(Color::WHITE, Color::WHITE);
        assert_eq!(items_damage(&a, &near(Color::WHITE, Color::WHITE), (0.0, 0.0)).unwrap(), Vec::<Rect>::new());
        assert!(items_damage(&a, &near(Color::BLACK, Color::WHITE), (0.0, 0.0)).is_none());
    }

    /// Every input of the group counts.
    #[test]
    fn each_part_of_a_group_is_compared() {
        let a = list(0.7, Color::WHITE, Color::WHITE);
        let changes: [fn(&mut Group3d); 5] = [
            |g| g.matrix[14] += 1.0,
            |g| g.backface_hidden = true,
            |g| g.preserve = true,
            |g| g.blend = 1,
            |g| g.items.push(rect(0.0, 200.0, Color::BLACK)),
        ];
        for (n, change) in changes.iter().enumerate() {
            let mut b = a.clone();
            let DisplayItem::Transform3d(g) = &mut b[2] else { unreachable!() };
            change(g);
            assert!(items_damage(&a, &b, (0.0, 0.0)).is_none_or(|d| !d.is_empty()), "change {n}");
        }
    }

    /// Damage that meets a group holds all that shows of it.
    #[test]
    fn damage_over_a_part_of_a_group_holds_the_group() {
        let with = |color| {
            let mut l = list(0.7, Color::WHITE, Color::WHITE);
            l.push(DisplayItem::Rect { rect: Rect::new(45.0, 220.0, 4.0, 4.0), color, radius: 0.0 });
            l
        };
        let d = items_damage(&with(Color::WHITE), &with(Color::BLACK), (0.0, 0.0)).expect("bounded");
        assert!(d.iter().any(|r| r.y <= 200.0 && r.bottom() >= 250.0 && r.x <= 12.0 && r.right() >= 88.0), "{d:?}");
        assert!(d.iter().all(|r| r.y > 190.0 && r.bottom() < 260.0), "{d:?}");
    }

    /// Rectangles widened or joined after the damage was found hold the
    /// groups they meet, and a group cut by the edge of what is kept is
    /// painted again.
    #[test]
    fn widened_rectangles_hold_the_groups_they_meet() {
        let l = list(0.7, Color::WHITE, Color::WHITE);
        let strip = Rect::new(-1000.0, 210.0, 3000.0, 5.0);
        let held = hold_groups_moved(&l, vec![strip], (0.0, 0.0), None).unwrap();
        assert!(held.len() == 1 && held[0].y <= 200.0 && held[0].bottom() >= 250.0, "{held:?}");
        let inside = vec![DisplayItem::Filtered { bounds: Rect::new(0.0, 200.0, 100.0, 50.0), filters: Vec::new(), svg: None, items: l[1..4].to_vec() }];
        let held = hold_groups_moved(&inside, vec![strip], (0.0, 0.0), None).unwrap();
        assert!(held[0].y <= 200.0 && held[0].bottom() >= 250.0, "in a filter: {held:?}");
        let below = vec![Rect::new(-1000.0, 300.0, 3000.0, 5.0)];
        assert_eq!(hold_groups_moved(&l, below.clone(), (0.0, 0.0), None).unwrap(), below);
        let window = |y: f32| Rect::new(0.0, y, 300.0, 400.0);
        assert_eq!(hold_groups_moved(&l, Vec::new(), (0.0, 0.0), Some((window(100.0), window(0.0)))).unwrap(), Vec::new());
        assert_eq!(hold_groups_moved(&l, Vec::new(), (0.0, 0.0), Some((window(220.0), window(0.0)))).unwrap().len(), 1);
    }
}
