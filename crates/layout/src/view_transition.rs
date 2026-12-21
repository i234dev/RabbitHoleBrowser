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
use rabbithole_style::{ComputedStyle, Display, Visibility};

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

/// A positioned box of `s` in the containing block `cb`: the used size
/// (`auto` fills the containing block, or follows `aspect`, the height
/// over the width, for the height) at `inset-*` offsets (zero when `auto`).
fn abs_rect(s: &ComputedStyle, cb: Rect, aspect: Option<f32>) -> Rect {
    let (l, r) = (s.inset.left.resolve(cb.w), s.inset.right.resolve(cb.w));
    let (t, b) = (s.inset.top.resolve(cb.h), s.inset.bottom.resolve(cb.h));
    let w = s.width.resolve(cb.w).unwrap_or_else(|| cb.w - l.unwrap_or(0.0) - r.unwrap_or(0.0));
    let h = s.height.resolve(cb.h).unwrap_or_else(|| match aspect {
        Some(a) => w * a,
        None => cb.h - t.unwrap_or(0.0) - b.unwrap_or(0.0),
    });
    let x = l.or_else(|| r.map(|r| cb.w - r - w)).unwrap_or(0.0);
    let y = t.or_else(|| b.map(|b| cb.h - b - h)).unwrap_or(0.0);
    Rect::new(cb.x + x, cb.y + y, w.max(0.0), h.max(0.0))
}

/// The background (and border radius) of a pseudo-element box.
fn paint_box(out: &mut Vec<DisplayItem>, s: &ComputedStyle, rect: Rect) {
    if s.visibility != Visibility::Visible || s.background_color.is_transparent() || rect.w <= 0.0 || rect.h <= 0.0 {
        return;
    }
    out.push(DisplayItem::Rect { rect, color: s.background_color, radius: s.border_radius });
}

/// Wrap `inner` in an offscreen layer for `opacity` and `blend` (as the
/// painting of an element with these does).
fn layered(out: &mut Vec<DisplayItem>, opacity: f32, blend: u8, inner: Vec<DisplayItem>) {
    if inner.is_empty() {
        return;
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
/// `PushFixed`). `capture` paints the live element a new image shows.
pub(crate) fn overlay(vt: &VtPaint, viewport: (f32, f32), capture: &mut dyn FnMut(NodeId) -> Option<VtSnapshot>) -> Vec<DisplayItem> {
    let mut out = Vec::new();
    let s = &*vt.root_style;
    if s.display == Display::None {
        return out;
    }
    let vp = Rect::new(0.0, 0.0, viewport.0, viewport.1);
    out.push(DisplayItem::PushFixed);
    let root = abs_rect(s, vp, None);
    let mut tree = Vec::new();
    paint_box(&mut tree, s, root);
    for g in &vt.groups {
        group(&mut tree, g, root, capture);
    }
    layered(&mut out, s.opacity, s.mix_blend_mode, tree);
    out.push(DisplayItem::PopFixed);
    out
}

fn group(out: &mut Vec<DisplayItem>, g: &VtGroupPaint, root: Rect, capture: &mut dyn FnMut(NodeId) -> Option<VtSnapshot>) {
    let s = &*g.group;
    if s.display == Display::None {
        return;
    }
    let placed = abs_rect(s, root, None);
    let (w, h) = g.size.unwrap_or((placed.w, placed.h));
    let local = Rect::new(0.0, 0.0, w, h);
    let mut inner = Vec::new();
    paint_box(&mut inner, s, local);
    pair(&mut inner, g, local, capture);
    if inner.is_empty() {
        return;
    }
    let matrix = g.matrix.unwrap_or_else(|| {
        // The author's transform, about its origin (the box's center by default).
        let m = rabbithole_style::transform_matrix(&s.transform_ops(), w, h, s.font_size);
        let (ox, oy) = (s.transform_origin.0.resolve_or_zero(w), s.transform_origin.1.resolve_or_zero(h));
        let about = rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, ox, oy], rabbithole_style::multiply_matrix(m, [1.0, 0.0, 0.0, 1.0, -ox, -oy]));
        rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, placed.x, placed.y], about)
    });
    out.push(DisplayItem::PushTransform(matrix));
    // The group is its own stacking context: its opacity and blend apply to all of it.
    layered(out, s.opacity, s.mix_blend_mode, inner);
    out.push(DisplayItem::PopTransform);
}

fn pair(out: &mut Vec<DisplayItem>, g: &VtGroupPaint, group: Rect, capture: &mut dyn FnMut(NodeId) -> Option<VtSnapshot>) {
    let s = &*g.pair;
    if s.display == Display::None {
        return;
    }
    let rect = abs_rect(s, group, None);
    let mut inner = Vec::new();
    paint_box(&mut inner, s, rect);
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
        image(&mut inner, style, g.old_opacity, snap, rect, alone);
    }
    if let (true, Some(style), Some(node)) = (new_shown, g.new.as_ref(), g.new_node) {
        if let Some(snap) = capture(node) {
            backdrop |= snap.backdrop;
            image(&mut inner, style, g.new_opacity, &snap, rect, alone);
        }
    }
    if inner.is_empty() {
        return;
    }
    // The image pair is isolated: the images blend with each other only.
    let inner = if backdrop || alone { inner } else { vec![DisplayItem::Isolated { bounds: EVERYWHERE, items: inner }] };
    layered(out, s.opacity, s.mix_blend_mode, inner);
}

/// An old or new image: the snapshot scaled to the box the style gives
/// (by default the width of the pair and the height of the snapshot's
/// aspect ratio).
fn image(out: &mut Vec<DisplayItem>, s: &ComputedStyle, animated: Option<f32>, snap: &VtSnapshot, pair: Rect, alone: bool) {
    if s.display == Display::None {
        return;
    }
    let aspect = if snap.rect.w > 0.0 { snap.rect.h / snap.rect.w } else { 0.0 };
    let rect = abs_rect(s, pair, Some(aspect));
    paint_box(out, s, rect);
    if s.visibility != Visibility::Visible || snap.rect.w <= 0.0 || snap.rect.h <= 0.0 || rect.w <= 0.0 || rect.h <= 0.0 {
        return;
    }
    let placed = place(s, snap, rect);
    // (A replaced box overflowing its box shows all of it, unless the author clips.)
    let clipped = s.overflow_x.clips() || s.overflow_y.clips();
    let (sx, sy) = (placed.w / snap.rect.w, placed.h / snap.rect.h);
    let mut inner = Vec::new();
    if clipped {
        inner.push(DisplayItem::PushClip(rect));
    }
    inner.push(DisplayItem::PushTransform([sx, 0.0, 0.0, sy, placed.x - sx * snap.rect.x, placed.y - sy * snap.rect.y]));
    inner.extend(snap.items.iter().cloned());
    inner.push(DisplayItem::PopTransform);
    if clipped {
        inner.push(DisplayItem::PopClip);
    }
    // (A snapshot that filters its backdrop already holds the result of the page below.)
    layered(out, animated.unwrap_or(s.opacity), if snap.backdrop || alone { 0 } else { s.mix_blend_mode }, inner);
}

/// Where the snapshot lands in the image box `rect` under `object-fit`,
/// `object-position` and `object-view-box` (the snapshot is a replaced
/// element of its natural size, CSS Images 3 §5.5).
fn place(s: &ComputedStyle, snap: &VtSnapshot, rect: Rect) -> Rect {
    use rabbithole_style::{Length, ObjectFit};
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
