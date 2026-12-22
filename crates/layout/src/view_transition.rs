//! Painting of a view transition's pseudo-element tree (CSS View
//! Transitions 1 §3): `::view-transition` over the whole viewport, a group
//! per captured name, each holding an isolated image pair of the old and
//! new snapshots. The engine decides the tree, the styles and the animated
//! geometry of each frame ([`VtPaint`]); this module turns it into display
//! items, replaying the snapshots (display items of the captured elements).

use std::collections::HashSet;
use std::rc::Rc;

use rabbithole_dom::NodeId;
use rabbithole_gfx::{Matrix, Rect};
use rabbithole_style::{BoxSizing, ComputedStyle, Display, Length, Visibility};

use crate::display_list::DisplayItem;

/// What was captured of an element: its border box (document coordinates)
/// and the display items that paint it, without its own transform.
#[derive(Debug, Clone)]
pub struct VtSnapshot {
    pub rect: Rect,
    pub items: Vec<DisplayItem>,
    /// The painting filters what is behind it (`backdrop-filter`): it
    /// cannot be isolated from the page below.
    pub backdrop: bool,
}

/// One group of the transition at this frame.
#[derive(Debug, Clone)]
pub struct VtGroupPaint {
    pub group: Rc<ComputedStyle>,
    pub pair: Rc<ComputedStyle>,
    /// The group this one nests in (an earlier one), and, for a group others
    /// nest in, the box holding them.
    pub parent: Option<usize>,
    pub children: Option<Rc<ComputedStyle>>,
    pub old: Option<Rc<ComputedStyle>>,
    pub new: Option<Rc<ComputedStyle>>,
    /// The group's box size and its transform to the viewport (the UA
    /// animation's current values).
    /// (`None`: the group's own `width`, `height` and `transform` apply.)
    pub size: Option<(f32, f32)>,
    pub matrix: Option<Matrix>,
    pub old_snapshot: Option<Rc<VtSnapshot>>,
    /// The element whose live painting is the new image.
    pub new_node: Option<NodeId>,
    /// The new image is the `::backdrop` of `new_node`, not the element.
    pub new_backdrop: bool,
    /// The animated `opacity` of the old and new images, where an animation
    /// controls it (else the computed `opacity` applies).
    pub old_opacity: Option<f32>,
    pub new_opacity: Option<f32>,
}

/// The pseudo-element tree to paint over the page.
#[derive(Debug, Clone)]
pub struct VtPaint {
    pub root_style: Rc<ComputedStyle>,
    /// The root element (its group paints the whole page).
    pub root_node: NodeId,
    pub groups: Vec<VtGroupPaint>,
    /// The elements of the new state with a name: painted through their
    /// group only.
    pub hidden: HashSet<NodeId>,
    /// The elements whose `::backdrop` is captured: painted through its
    /// group only.
    pub hidden_backdrops: HashSet<NodeId>,
    /// The page has an opaque canvas of its own (a top-level page; a
    /// frame's canvas lets its parent show through).
    pub opaque_canvas: bool,
}

/// What a display list build paints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VtMode {
    /// The page without the hidden elements, then the pseudo-element tree.
    Page,
    /// The root element's painting without the hidden elements.
    CaptureRoot,
    /// Only this element's painting (the other hidden elements left out).
    Capture(NodeId),
}

const EVERYWHERE: Rect = Rect { x: -1.0e6, y: -1.0e6, w: 2.0e6, h: 2.0e6 };

/// An absolutely positioned box: its border box and content box.
#[derive(Debug, Clone, Copy)]
pub struct VtBox {
    pub border: Rect,
    pub content: Rect,
}

/// The border and padding of `s` on each side (percentages of `base`).
fn extras(s: &ComputedStyle, base: f32) -> (f32, f32, f32, f32) {
    let (b, p) = (s.border_width, s.padding);
    (b.left + p.left.resolve_or_zero(base), b.top + p.top.resolve_or_zero(base), b.right + p.right.resolve_or_zero(base), b.bottom + p.bottom.resolve_or_zero(base))
}

/// The absolutely positioned box of `s` in the containing block `cb` (CSS
/// 2.1 §10.3.7, §10.6.4 without auto margins): the used size (`auto` fills
/// the containing block, or follows `aspect`, the height over the width of
/// the content box, for the height) at the `inset-*` offsets (the start
/// edges when both are `auto`). `size` replaces the style's `width` and
/// `height` (an animation controls them).
pub fn abs_box(s: &ComputedStyle, cb: Rect, aspect: Option<f32>, size: Option<(f32, f32)>) -> VtBox {
    let (l, r) = (s.inset.left.resolve(cb.w), s.inset.right.resolve(cb.w));
    let (t, b) = (s.inset.top.resolve(cb.h), s.inset.bottom.resolve(cb.h));
    let m = |v: Length| v.resolve(cb.w).unwrap_or(0.0);
    let (ml, mt, mr, mb) = (m(s.margin.left), m(s.margin.top), m(s.margin.right), m(s.margin.bottom));
    let (el, et, er, eb) = extras(s, cb.w);
    let border_box = s.box_sizing == BoxSizing::BorderBox;
    let outer = |specified: f32, e: f32| if border_box { specified.max(e) } else { specified + e };
    let w = match size.map(|s| s.0).or_else(|| s.width.resolve(cb.w)) {
        Some(v) => outer(v, el + er),
        None => (cb.w - l.unwrap_or(0.0) - r.unwrap_or(0.0) - ml - mr).max(el + er),
    };
    let h = match size.map(|s| s.1).or_else(|| s.height.resolve(cb.h)) {
        Some(v) => outer(v, et + eb),
        None => match aspect {
            Some(a) => (w - el - er) * a + et + eb,
            None => (cb.h - t.unwrap_or(0.0) - b.unwrap_or(0.0) - mt - mb).max(et + eb),
        },
    };
    let x = l.map(|l| l + ml).or_else(|| r.map(|r| cb.w - r - w - mr)).unwrap_or(ml);
    let y = t.map(|t| t + mt).or_else(|| b.map(|b| cb.h - b - h - mb)).unwrap_or(mt);
    let border = Rect::new(cb.x + x, cb.y + y, w.max(0.0), h.max(0.0));
    let content = Rect::new(border.x + el, border.y + et, (border.w - el - er).max(0.0), (border.h - et - eb).max(0.0));
    VtBox { border, content }
}

/// The padding box of the box `b` of style `s`: the containing block of its
/// absolutely positioned children.
fn padding_box(s: &ComputedStyle, b: Rect) -> Rect {
    let w = s.border_width;
    Rect::new(b.x + w.left, b.y + w.top, (b.w - w.left - w.right).max(0.0), (b.h - w.top - w.bottom).max(0.0))
}

/// The clip to the padding box `inner` of the box `outer` of style `s`,
/// with the inner radii of its corners.
fn clip_of(s: &ComputedStyle, outer: Rect, inner: Rect) -> DisplayItem {
    let w = s.border_width;
    let insets = [(w.left, w.top), (w.right, w.top), (w.right, w.bottom), (w.left, w.bottom)];
    let radii: rabbithole_gfx::Radii = std::array::from_fn(|i| {
        let (x, y) = s.border_radii[i];
        let (x, y) = (x.resolve_or_zero(outer.w), y.resolve_or_zero(outer.h));
        ((x - insets[i].0).max(0.0), (y - insets[i].1).max(0.0))
    });
    if radii.iter().all(|r| r.0 <= 0.0 || r.1 <= 0.0) {
        DisplayItem::PushClip(inner)
    } else {
        DisplayItem::PushClipRounded(inner, radii)
    }
}

/// Paints the backgrounds, borders, shadows and outline of a box of the
/// pseudo-element tree at its border box (as an element's box paints).
pub(crate) type BoxPainter<'a> = dyn FnMut(&Rc<ComputedStyle>, Rect) -> Vec<DisplayItem> + 'a;

/// The `transform` of `s` on its border box `b`, about its transform origin
/// (the box's center by default).
fn own_transform(s: &ComputedStyle, b: Rect) -> Matrix {
    let ops = s.transform_ops();
    if ops.is_empty() {
        return [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    }
    let m = rabbithole_style::transform_matrix(&ops, b.w, b.h, s.font_size);
    let (ox, oy) = (b.x + s.transform_origin.0.resolve_or_zero(b.w), b.y + s.transform_origin.1.resolve_or_zero(b.h));
    rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, ox, oy], rabbithole_style::multiply_matrix(m, [1.0, 0.0, 0.0, 1.0, -ox, -oy]))
}

/// `inner` under the transform of the box `b` of style `s`.
fn transformed(s: &ComputedStyle, b: Rect, mut inner: Vec<DisplayItem>) -> Vec<DisplayItem> {
    if s.transform_ops().is_empty() || inner.is_empty() {
        return inner;
    }
    inner.insert(0, DisplayItem::PushTransform(own_transform(s, b)));
    inner.push(DisplayItem::PopTransform);
    inner
}

/// Wrap `inner` in an offscreen layer for the `filter` of `s`, `opacity`
/// and `blend` (as the painting of an element with these does).
fn layered(out: &mut Vec<DisplayItem>, s: &ComputedStyle, opacity: f32, blend: u8, mut inner: Vec<DisplayItem>) {
    if inner.is_empty() {
        return;
    }
    if !s.filters.is_empty() {
        inner = vec![DisplayItem::Filtered { bounds: EVERYWHERE, filters: s.filters.clone(), items: inner, svg: None }];
    }
    if opacity >= 1.0 && blend == 0 {
        out.extend(inner);
        return;
    }
    out.push(DisplayItem::PushLayer(EVERYWHERE));
    out.extend(inner);
    if blend != 0 {
        out.push(DisplayItem::LayerBlend(blend));
    }
    out.push(DisplayItem::PopLayer(opacity.clamp(0.0, 1.0)));
}

/// The items of the pseudo-element tree, in viewport coordinates (inside
/// `PushFixed`). `capture` paints the live element (or its `::backdrop`) a
/// new image shows.
pub(crate) fn overlay(vt: &VtPaint, viewport: (f32, f32), decorate: &mut BoxPainter, capture: &mut dyn FnMut(NodeId, bool) -> Option<VtSnapshot>) -> Vec<DisplayItem> {
    let mut out = Vec::new();
    let s = &vt.root_style;
    if s.display == Display::None {
        return out;
    }
    let vp = Rect::new(0.0, 0.0, viewport.0, viewport.1);
    out.push(DisplayItem::PushFixed);
    let root = abs_box(s, vp, None, None);
    let mut tree = decorate(s, root.border);
    for i in 0..vt.groups.len() {
        if vt.groups[i].parent.is_none() {
            group(&mut tree, &vt.groups, i, padding_box(s, root.border), decorate, capture);
        }
    }
    layered(&mut out, s, s.opacity, s.mix_blend_mode, tree);
    out.push(DisplayItem::PopFixed);
    out
}

fn group(out: &mut Vec<DisplayItem>, groups: &[VtGroupPaint], i: usize, root: Rect, decorate: &mut BoxPainter, capture: &mut dyn FnMut(NodeId, bool) -> Option<VtSnapshot>) {
    let g = &groups[i];
    let s = &g.group;
    if s.display == Display::None {
        return;
    }
    // Where `left` / `top` / ... put the box; its transform applies there.
    let placed = abs_box(s, root, None, g.size).border;
    let local = Rect::new(0.0, 0.0, placed.w, placed.h);
    let mut inner = decorate(s, local);
    pair(&mut inner, g, padding_box(s, local), decorate, capture);
    if let Some(c) = g.children.as_ref().filter(|c| c.display != Display::None) {
        let rect = abs_box(c, padding_box(s, local), None, None).border;
        let cb = padding_box(c, rect);
        let mut nested = Vec::new();
        for j in i + 1..groups.len() {
            if groups[j].parent == Some(i) {
                group(&mut nested, groups, j, cb, decorate, capture);
            }
        }
        // (`overflow: clip` clips the nested groups to the padding box.)
        if (c.overflow_x.clips() || c.overflow_y.clips()) && !nested.is_empty() {
            nested.insert(0, clip_of(c, rect, cb));
            nested.push(DisplayItem::PopClip);
        }
        let mut boxed = decorate(c, rect);
        boxed.extend(nested);
        layered(&mut inner, c, c.opacity, c.mix_blend_mode, transformed(c, rect, boxed));
    }
    if inner.is_empty() {
        return;
    }
    // (The author's transform where no animation moves the group.)
    let matrix = g.matrix.unwrap_or_else(|| own_transform(s, local));
    out.push(DisplayItem::PushTransform(rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, placed.x, placed.y], matrix)));
    // The group is its own stacking context: its opacity and blend apply to all of it.
    layered(out, s, s.opacity, s.mix_blend_mode, inner);
    out.push(DisplayItem::PopTransform);
}

fn pair(out: &mut Vec<DisplayItem>, g: &VtGroupPaint, group: Rect, decorate: &mut BoxPainter, capture: &mut dyn FnMut(NodeId, bool) -> Option<VtSnapshot>) {
    let s = &g.pair;
    if s.display == Display::None {
        return;
    }
    let rect = abs_box(s, group, None, None).border;
    let mut inner = decorate(s, rect);
    let cb = padding_box(s, rect);
    // An image that is not shown takes no part: the other one then paints
    // plainly (blending a single image with nothing changes no pixel).
    let shown = |style: &Option<Rc<ComputedStyle>>, animated: Option<f32>| {
        style.as_ref().is_some_and(|st| st.display != Display::None && st.visibility == Visibility::Visible && animated.unwrap_or(st.opacity) > 0.0)
    };
    let (old_shown, new_shown) = (shown(&g.old, g.old_opacity) && g.old_snapshot.is_some(), shown(&g.new, g.new_opacity) && g.new_node.is_some());
    let alone = old_shown != new_shown;
    let mut backdrop = false;
    if let (true, Some(style), Some(snap)) = (old_shown, g.old.as_ref(), g.old_snapshot.as_ref()) {
        backdrop |= snap.backdrop;
        image(&mut inner, style, g.old_opacity, snap, cb, decorate, alone);
    }
    if let (true, Some(style), Some(node)) = (new_shown, g.new.as_ref(), g.new_node) {
        if let Some(snap) = capture(node, g.new_backdrop) {
            backdrop |= snap.backdrop;
            image(&mut inner, style, g.new_opacity, &snap, cb, decorate, alone);
        }
    }
    if inner.is_empty() {
        return;
    }
    // The image pair is isolated: the images blend with each other only.
    let inner = if backdrop || alone { inner } else { vec![DisplayItem::Isolated { bounds: EVERYWHERE, items: inner }] };
    layered(out, s, s.opacity, s.mix_blend_mode, transformed(s, rect, inner));
}

/// An old or new image: the snapshot scaled to the content box the style
/// gives (by default the width of the pair and the height of the
/// snapshot's aspect ratio).
fn image(out: &mut Vec<DisplayItem>, s: &Rc<ComputedStyle>, animated: Option<f32>, snap: &VtSnapshot, pair: Rect, decorate: &mut BoxPainter, alone: bool) {
    if s.display == Display::None {
        return;
    }
    let aspect = if snap.rect.w > 0.0 { snap.rect.h / snap.rect.w } else { 0.0 };
    let boxed = abs_box(s, pair, Some(aspect), None);
    let rect = boxed.content;
    let mut inner = decorate(s, boxed.border);
    if s.visibility == Visibility::Visible && snap.rect.w > 0.0 && snap.rect.h > 0.0 && rect.w > 0.0 && rect.h > 0.0 {
        let placed = place(s, snap, rect);
        // (A replaced box overflowing its box shows all of it, unless the author clips.)
        let clipped = s.overflow_x.clips() || s.overflow_y.clips();
        let (sx, sy) = (placed.w / snap.rect.w, placed.h / snap.rect.h);
        if clipped {
            inner.push(DisplayItem::PushClip(rect));
        }
        inner.push(DisplayItem::PushTransform([sx, 0.0, 0.0, sy, placed.x - sx * snap.rect.x, placed.y - sy * snap.rect.y]));
        inner.extend(snap.items.iter().cloned());
        inner.push(DisplayItem::PopTransform);
        if clipped {
            inner.push(DisplayItem::PopClip);
        }
    }
    // (A snapshot that filters its backdrop already holds the result of the page below.)
    layered(out, s, animated.unwrap_or(s.opacity), if snap.backdrop || alone { 0 } else { s.mix_blend_mode }, transformed(s, boxed.border, inner));
}

/// Where the snapshot lands in the image box `rect` under `object-fit`,
/// `object-position` and `object-view-box` (the snapshot is a replaced
/// element of its natural size, CSS Images 3 §5.5).
fn place(s: &ComputedStyle, snap: &VtSnapshot, rect: Rect) -> Rect {
    use rabbithole_style::ObjectFit;
    if s.object_fit == ObjectFit::Fill && s.object_view_box.is_none() {
        return rect;
    }
    let n = (snap.rect.w, snap.rect.h);
    let view = crate::background::object_view_box(s, n);
    let natural = view.map_or(n, |v| (v.w, v.h));
    let ratio = natural.0 / natural.1;
    let boxed = (rect.w, rect.h);
    let contain = || crate::background::fit_ratio(ratio, boxed, false);
    let (dw, dh) = match s.object_fit {
        ObjectFit::Fill => boxed,
        ObjectFit::Contain => contain(),
        ObjectFit::Cover => crate::background::fit_ratio(ratio, boxed, true),
        ObjectFit::None => natural,
        ObjectFit::ScaleDown => {
            let c = contain();
            if natural.0 * natural.1 <= c.0 * c.1 { natural } else { c }
        }
    };
    let off = |l: Length, free: f32, whole: f32| match l {
        Length::Percent(p) => free * p / 100.0,
        l @ (Length::Calc(..) | Length::Math(_)) => l.resolve_or_zero(free),
        other => other.resolve_or_zero(whole),
    };
    let (ox, oy) = (off(s.object_position.0, rect.w - dw, rect.w), off(s.object_position.1, rect.h - dh, rect.h));
    let mut placed = Rect::new(rect.x + ox, rect.y + oy, dw, dh);
    if let Some(v) = view {
        // The placed rect is the view box: the whole image extends around it.
        let (sx, sy) = (dw / v.w, dh / v.h);
        placed = Rect::new(placed.x - v.x * sx, placed.y - v.y * sy, n.0 * sx, n.1 * sy);
    }
    placed
}

#[cfg(test)]
mod place_tests {
    use super::*;
    use rabbithole_style::{Length, ObjectFit};

    fn snap() -> VtSnapshot {
        VtSnapshot { rect: Rect::new(10.0, 20.0, 100.0, 100.0), items: Vec::new(), backdrop: false }
    }

    #[test]
    fn fill_stretches_to_the_box() {
        let s = ComputedStyle::initial();
        assert_eq!(place(&s, &snap(), Rect::new(0.0, 0.0, 50.0, 80.0)), Rect::new(0.0, 0.0, 50.0, 80.0));
    }

    #[test]
    fn none_keeps_the_natural_size_at_the_position() {
        let mut s = ComputedStyle::initial();
        s.object_fit = ObjectFit::None;
        s.object_position = (Length::Px(0.0), Length::Px(0.0));
        assert_eq!(place(&s, &snap(), Rect::new(5.0, 6.0, 50.0, 50.0)), Rect::new(5.0, 6.0, 100.0, 100.0));
    }

    #[test]
    fn the_view_box_fills_the_box_and_the_whole_image_extends_around_it() {
        let mut s = ComputedStyle::initial();
        s.object_view_box = Some([Length::Px(0.0), Length::Px(50.0), Length::Px(0.0), Length::Px(0.0)]);
        // Half the width shown over the 100px box: scaled by 2 horizontally.
        assert_eq!(place(&s, &snap(), Rect::new(0.0, 0.0, 100.0, 100.0)), Rect::new(0.0, 0.0, 200.0, 100.0));
    }
}
