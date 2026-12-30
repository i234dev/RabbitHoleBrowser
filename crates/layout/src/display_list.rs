//! Display list generation (document coordinates) with CSS 2.1 Appendix E
//! stacking order, transforms, opacity layers, fixed positioning and the
//! sticky offset applied at paint time.

use std::collections::HashMap;
use std::sync::Arc;
use crate::background::{self, box_radii, BoxGeometry};
use crate::tree::{BoxKind, DecorationInfo, Flow, Formatting, Fragment, FragmentKind, LayoutBox, LayoutTree, TablePaint};
use crate::LayoutContext;
use crate::clip_path::{HitClip, PaintClip};
use rabbithole_css::PseudoElement;
use rabbithole_dom::NodeId;
use rabbithole_gfx::{Color, FillRule, FontId, Image, Matrix, Paint, PathSeg, Point, Radii, Rect};
use rabbithole_style::{BorderStyle, Display, ObjectFit, PointerEvents, Shadow, TextDecorationStyle, Visibility};

#[derive(Debug, Clone)]
pub enum DisplayItem {
    /// Solid fill with a uniform corner radius (fast path).
    Rect {
        rect: Rect,
        color: Color,
        radius: f32,
    },
    /// Fill with per-corner radii and any paint (solid / gradients).
    RectRadii {
        rect: Rect,
        radii: Radii,
        paint: Paint,
    },
    Border {
        rect: Rect,
        widths: [f32; 4],
        colors: [Color; 4],
        styles: [BorderStyle; 4],
        radii: Radii,
    },
    BoxShadow {
        rect: Rect,
        radii: Radii,
        offset: (f32, f32),
        blur: f32,
        spread: f32,
        color: Color,
        inset: bool,
    },
    Text {
        /// Left edge of the run.
        x: f32,
        /// Baseline.
        y: f32,
        font: FontId,
        size: f32,
        color: Color,
        text: String,
        letter_spacing: f32,
        /// Extra space after each word separator (justification).
        word_spacing: f32,
        shadows: Box<[Shadow]>,
        stroke: Option<crate::tree::GlyphStroke>,
        small_caps: bool,
        oblique: bool,
    },
    /// An image (or the `src` sub-rectangle of it) scaled into `rect`.
    Image {
        rect: Rect,
        src: Rect,
        image: Arc<Image>,
        opacity: f32,
        /// Effective CSS zoom included in the layout size.
        zoom: f32,
        /// Nearest-neighbour scaling (`image-rendering: pixelated`).
        pixelated: bool,
    },
    /// An image tiled over `area` (CSS background-repeat).
    ImageTiled {
        image: Arc<Image>,
        area: Rect,
        origin: Point,
        tile: (f32, f32),
        repeat_x: bool,
        repeat_y: bool,
        opacity: f32,
        /// Effective CSS zoom included in the layout size.
        zoom: f32,
        /// Nearest-neighbour scaling (`image-rendering: pixelated`).
        pixelated: bool,
    },
    /// Horizontal/vertical line (text decorations, hr).
    Line {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        width: f32,
        color: Color,
        style: TextDecorationStyle,
    },
    PushClip(Rect),
    PushClipRounded(Rect, Radii),
    /// Clip to a path (`clip-path`) in document coordinates; `bounds`
    /// covers it. Closed by `PopClip`.
    PushClipPath {
        bounds: Rect,
        clip: PaintClip,
        /// The clipped box's origin: the path moves with it when boxes are
        /// snapped to device pixels.
        anchor: Point,
    },
    PopClip,
    PushTransform(Matrix),
    PopTransform,
    /// Offscreen layer for `opacity`; `PopLayer` composites it.
    PushLayer(Rect),
    PopLayer(f32),
    /// Mask of the layer closed by the next `PopLayer` (`mask-image`):
    /// the alpha of these items scales the layer's contribution.
    LayerMask(Vec<DisplayItem>),
    /// Inside a `LayerMask`: mask layers combined with their
    /// `mask-composite` operators, bottom layer first in the list's end
    /// (CSS order), each as (items, operator, luminance).
    MaskComposite(Vec<(Vec<DisplayItem>, u8, bool)>),
    /// Blend mode (`mix-blend-mode`) of the layer closed by the next
    /// `PopLayer`.
    LayerBlend(u8),
    /// `filter`: `items` (the element's painting) rendered offscreen
    /// within `bounds` and filtered before being composited.
    Filtered {
        bounds: Rect,
        filters: Vec<rabbithole_style::FilterOp>,
        items: Vec<DisplayItem>,
        /// The `<filter>` elements of `url()` entries.
        svg: Option<std::sync::Arc<crate::filter::UrlFilters>>,
    },
    /// `backdrop-filter`: what is already painted inside `rect` (clipped to
    /// `radii`) is filtered in place.
    BackdropFilter {
        rect: Rect,
        radii: Radii,
        filters: Vec<rabbithole_style::FilterOp>,
        /// The `<filter>` elements of `url()` entries.
        svg: Option<std::sync::Arc<crate::filter::UrlFilters>>,
    },
    /// Items inside are in viewport coordinates (not scrolled).
    PushFixed,
    PopFixed,
    /// A box with `mix-blend-mode`: `items` painted offscreen (with their
    /// coverage) and blended onto what is below with `mode` (see
    /// `rabbithole_gfx::blend_mode_index`) and `opacity`.
    Blended {
        bounds: Rect,
        mode: u8,
        opacity: f32,
        items: Vec<DisplayItem>,
    },
    /// An isolated group (a stacking context with blended descendants):
    /// `items` composited offscreen from a transparent backdrop, so that
    /// blend modes inside mix with the group only (CSS Compositing 1 §3.2).
    Isolated {
        bounds: Rect,
        items: Vec<DisplayItem>,
    },
    /// A box with a 3D transform, or a plane of a 3D rendering context
    /// (CSS Transforms 2): its painting mapped through a 4×4 matrix.
    Transform3d(Box<Group3d>),
}

impl DisplayItem {
    /// Can an existing raster be reused for these images at the same
    /// destination size? Only vectors have a viewport in pre-zoom units.
    pub fn same_image_pixels(a: &Arc<Image>, za: f32, b: &Arc<Image>, zb: f32) -> bool {
        Arc::ptr_eq(a, b) && !a.is_animated() && (a.vector.is_none() || za == zb)
    }
}

/// The painting of a box under a 3D transform.
#[derive(Debug, Clone)]
pub struct Group3d {
    /// Maps the items' (document) coordinates into the parent's: the
    /// box's transform preceded by its containing block's perspective.
    pub matrix: rabbithole_gfx::mat4::Mat4,
    /// `backface-visibility: hidden`.
    pub backface_hidden: bool,
    /// The used `transform-style` is `preserve-3d`: nested groups are
    /// planes of the same 3D rendering context instead of being
    /// flattened into this one.
    pub preserve: bool,
    /// `mix-blend-mode` of the box, applied when the group is composited.
    pub blend: u8,
    pub items: Vec<DisplayItem>,
}

/// How a box's containing block affects its 3D transform.
#[derive(Debug, Clone, Copy)]
struct Parent3d {
    /// The containing block's `perspective` (document coordinates).
    perspective: Option<rabbithole_gfx::mat4::Mat4>,
    /// The containing block preserves 3D: the box is a plane of its 3D
    /// rendering context.
    preserve: bool,
    /// Its element: only its DOM children are affected (not boxes inside
    /// an inline child, CSS Transforms 2 §perspective).
    node: Option<NodeId>,
}

#[derive(Debug, Clone, Default)]
pub struct DisplayList {
    pub items: Vec<DisplayItem>,
    /// Hit-test regions recorded in paint order (what is painted on top is
    /// hit first), so clicks land on what the user sees.
    pub hits: HitList,
    /// Scroll-dependent translations of `position: sticky` boxes, patched in
    /// place by [`DisplayList::update_page_scroll`] instead of rebuilding.
    pub sticky: Vec<StickyPatch>,
    /// Bounds of `position: fixed` boxes (viewport coordinates): what must
    /// be repainted when the page scrolls under them.
    pub fixed_bounds: Vec<Rect>,
    /// Scroll containers whose scrolled contents are an overflow clip scope
    /// of the list (see [`ScrollerSpan`]).
    pub scrollers: Vec<ScrollerSpan>,
    /// Elements built for a compositor that animates their transform and
    /// opacity (see [`AnimatedRun`]); empty unless the build promoted some.
    pub animated: Vec<AnimatedRun>,
    /// The (non-collapsed) document selection this list paints.
    pub selection: Option<rabbithole_dom::SelectionRange>,
    /// [`rabbithole_dom::Document::custom_highlights_key`] when built.
    pub highlights_key: u64,
}

impl DisplayList {
    /// A cached fixed overlay can be reused across scrolls or list rebuilds
    /// only if its inputs still paint the same pixels. Animated image
    /// frames can change behind an unchanged Arc.
    pub fn same_fixed_items(old: &[DisplayItem], new: &[DisplayItem]) -> bool {
        use DisplayItem::*;
        old.len() == new.len() && old.iter().zip(new).all(|(a, b)| match b {
            Image { image, .. } | ImageTiled { image, .. } if image.is_animated() => false,
            _ => crate::damage::item_eq(a, b),
        })
    }

    /// Does this list paint what `old` painted, in the same layers? (An animated picture is the
    /// same when it is the same picture in the same place: which of its frames shows is not in
    /// the list.)
    pub fn same_paint(&self, old: &DisplayList) -> bool {
        self.same_items(old, false, false)
    }

    /// Split the list into an opaque page canvas (`..base`) followed by
    /// runs that move differently while the UI scrolls ahead of a
    /// repaint: viewport-fixed groups, page-scrolled sticky boxes and the
    /// scrolling content painted between or above them. Each run is
    /// painted source-over on what is below, so nothing after `base` may
    /// read the pixels below it, and runs only split at the top level (a
    /// clip, transform or group spanning a split would change the meaning
    /// of painting either side alone). Fixed or sticky boxes nested in
    /// such a scope stay in the run that contains them.
    pub fn layer_plan(&self) -> Result<LayerPlan, &'static str> {
        self.layer_plan_with_limit(LayerPlan::MAX_LAYERS)
    }

    /// [`DisplayList::layer_plan`] with room for `max_layers` runs (a plan
    /// whose layers are tiles pays no raster per run and frame, so it can be
    /// cut finer than one whose layers are bands).
    pub fn layer_plan_with_limit(&self, max_layers: usize) -> Result<LayerPlan, &'static str> {
        self.layer_plan_around(max_layers, &[])
    }

    /// Per sticky box, whether it has the same displacement as now at every page scroll between
    /// `from` and `to` (one that has not reached its inset, is at the end of its container or
    /// has no room in it): it moves with what is around it there.
    pub fn still_sticky(&self, x: f32, (from, to): (f32, f32), viewport: (f32, f32)) -> Vec<bool> {
        let mut still = Vec::with_capacity(self.sticky.len());
        for p in &self.sticky {
            let now = match self.hits.scopes.get(p.scope as usize).map(|n| n.scope) {
                // (Its parent, which comes before it, displaces it too.)
                Some(HitScope::Sticky { ancestor, delta, .. }) if p.port.is_none() => {
                    let parent = ancestor.is_none_or(|a| self.sticky.iter().zip(&still).any(|(q, s)| q.scope == a && *s));
                    parent.then(|| (self.hits.sticky_total(ancestor), delta))
                }
                _ => None,
            };
            // The displacement never decreases as the page scrolls down.
            still.push(now.is_some_and(|((ax, ay), delta)| [from, to].iter().all(|&y| p.offset(Rect::new(x - ax, y - ay, viewport.0, viewport.1)) == delta)));
        }
        still
    }

    /// The page scrolls around `from` to `to`, where the sticky boxes marked in `boxes` have the
    /// displacement they have now, at which they still have it (from 0 to `end` at most).
    pub fn still_range(&self, x: f32, (from, to): (f32, f32), end: f32, viewport: (f32, f32), boxes: &[bool]) -> (f32, f32) {
        let marked: Vec<_> = self.sticky.iter().zip(boxes).filter(|(_, b)| **b).filter_map(|(p, _)| match self.hits.scopes.get(p.scope as usize)?.scope {
            HitScope::Sticky { ancestor, delta, .. } => Some((p, self.hits.sticky_total(ancestor), delta)),
            _ => None,
        }).collect();
        let still = |y: f32| marked.iter().all(|&(p, (ax, ay), delta)| p.offset(Rect::new(x - ax, y - ay, viewport.0, viewport.1)) == delta);
        // (The displacement never decreases as the page scrolls down: those scrolls are one stretch.)
        let reach = |mut good: f32, mut bad: f32| {
            if still(bad) { return bad; }
            for _ in 0..32 {
                let mid = (good + bad) / 2.0;
                if still(mid) { good = mid } else { bad = mid }
            }
            good
        };
        (reach(from, 0.0f32.min(from)), reach(to, end.max(to)))
    }

    /// Where the sticky boxes marked in `boxes` are laid out, and how far they are displaced now
    /// with what they are in.
    pub fn sticky_places(&self, boxes: &[bool]) -> Vec<(Rect, (f32, f32))> {
        self.sticky.iter().zip(boxes).filter(|(_, b)| **b).map(|(p, _)| (p.border_rect, self.hits.sticky_total(Some(p.scope)))).collect()
    }

    /// [`DisplayList::layer_plan_with_limit`] with the sticky boxes marked in `still` left in the
    /// content around them.
    pub fn layer_plan_around(&self, max_layers: usize, still: &[bool]) -> Result<LayerPlan, &'static str> {
        use DisplayItem::*;
        let mut starts: Vec<(usize, usize)> = self.sticky.iter().enumerate()
            .filter(|(n, p)| p.port.is_none() && !still.get(*n).is_some_and(|s| *s)).map(|(n, p)| (p.item, n)).collect();
        starts.sort_unstable();
        let sticky_at = |i: usize| starts.binary_search_by_key(&i, |s| s.0).ok().map(|k| starts[k].1);
        let animated_at = |i: usize| self.animated.iter().position(|r| r.start == i);
        // First top-level fixed group or sticky box.
        let mut depth = 0usize;
        let mut base = None;
        for (i, item) in self.items.iter().enumerate() {
            if depth == 0 && (matches!(item, PushFixed) || sticky_at(i).is_some() || animated_at(i).is_some()) {
                base = Some(i);
                break;
            }
            match item {
                PushClip(_) | PushClipRounded(..) | PushClipPath { .. } | PushTransform(_) | PushLayer(_) => depth += 1,
                PopClip | PopTransform | PopLayer(_) => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        let base = base.ok_or(if self.fixed_bounds.is_empty() && self.animated.is_empty() { "no-layers" } else { "nested-fixed" })?;
        let mut layers: Vec<(LayerKind, std::ops::Range<usize>)> = Vec::new();
        let mut open: Option<LayerKind> = None;
        let (mut depth, mut fixed) = (0usize, 0usize);
        for (i, item) in self.items.iter().enumerate().skip(base) {
            if depth == 0 && fixed == 0 && open != Some(LayerKind::Fixed) {
                let kind = match item {
                    PushFixed => Some(LayerKind::Fixed),
                    _ => sticky_at(i).map(LayerKind::Sticky).or_else(|| animated_at(i).map(LayerKind::Animated)),
                };
                let kind = kind.unwrap_or(LayerKind::Scroll);
                // Adjacent fixed groups share a layer.
                let continues = match (open, kind) {
                    (Some(LayerKind::Scroll), LayerKind::Scroll) => true,
                    (None, LayerKind::Fixed) => layers.last().is_some_and(|l| matches!(l.0, LayerKind::Fixed | LayerKind::FixedBackdrop) && l.1.end == i),
                    _ => false,
                };
                if !continues {
                    layers.push((kind, i..i));
                }
                open = Some(kind);
            }
            let backdrop = matches!(item, BackdropFilter { .. } | LayerBlend(_) | Blended { .. })
                || matches!(item, Transform3d(g) if g.blend != 0);
            if backdrop {
                // These draws read the pixels below them, which are in other
                // layers now. A fixed layer can keep a snapshot of them.
                match layers.last_mut() {
                    Some(last) if fixed > 0 && matches!(open, Some(LayerKind::Fixed)) => last.0 = LayerKind::FixedBackdrop,
                    // A sticky box keeps one too, moving with it.
                    Some(last) if matches!(open, Some(LayerKind::Sticky(_))) => {
                        if let Some(LayerKind::Sticky(n)) = open { last.0 = LayerKind::StickyBackdrop(n); }
                    }
                    _ => return Err("unsupported-effect"),
                }
            }
            match item {
                PushFixed => fixed += 1,
                PopFixed => fixed = fixed.checked_sub(1).ok_or("unbalanced")?,
                PushClip(_) | PushClipRounded(..) | PushClipPath { .. } | PushTransform(_) | PushLayer(_) => depth += 1,
                PopClip | PopTransform | PopLayer(_) => depth = depth.checked_sub(1).ok_or("unbalanced")?,
                _ => {}
            }
            let last = layers.last_mut().expect("a layer is open");
            last.1.end = i + 1;
            // A group is complete when its scope closes.
            if depth == 0 && fixed == 0 && matches!(open, Some(LayerKind::Fixed | LayerKind::Sticky(_) | LayerKind::Animated(_))) {
                open = None;
            }
        }
        if depth != 0 || fixed != 0 { return Err("unbalanced"); }
        // Each layer costs a raster and a composite per frame.
        if layers.len() > max_layers { return Err("too-many-layers"); }
        Ok(LayerPlan { base, layers })
    }

    /// Is this list the same as `old` except for the matrices and opacities
    /// of its [`AnimatedRun`]s (and the displacements of sticky boxes,
    /// which a compositor positions by itself)? Then a frame painted from
    /// `old` only needs new layer properties. Anything the item comparison
    /// cannot vouch for counts as a difference.
    pub fn same_but_animation(&self, old: &DisplayList) -> bool {
        self.same_but_animation_with(old, true)
    }

    /// [`DisplayList::same_but_animation`] where `pictures_moved` says whether
    /// an animated picture (a GIF) shows another frame than the one `old` was
    /// painted with. The frame lives behind the picture's shared `Arc`, so the
    /// items cannot tell: the caller knows (the engine records the pictures
    /// that advanced since the last paint). With no picture moved, an animated
    /// picture is an item like any other; with `true` it counts as a difference.
    pub fn same_but_animation_with(&self, old: &DisplayList, pictures_moved: bool) -> bool {
        self.same_items(old, pictures_moved, true)
    }

    /// Do the last `n` items of this list paint what the last `n` of `old` painted, and does what
    /// comes before them hold as many sticky, fixed, scrolled and animated boxes? (The runs that
    /// are layers of their own are then the same, wherever they start.)
    pub fn same_tail(&self, old: &DisplayList, n: usize) -> bool {
        let (Some(a), Some(b)) = (old.items.len().checked_sub(n), self.items.len().checked_sub(n)) else { return false };
        self.animated.is_empty() && old.animated.is_empty() && self.scrollers.len() == old.scrollers.len() && self.fixed_bounds.len() == old.fixed_bounds.len()
            && self.sticky.len() == old.sticky.len()
            && self.sticky.iter().zip(&old.sticky).all(|(x, y)| {
                let moved = StickyPatch { item: x.item + a, ..*x } == StickyPatch { item: y.item + b, ..*y };
                moved || x.port.is_some() && x.item < b && y.item < a
            })
            && DisplayList::same_fixed_items(&old.items[a..], &self.items[b..])
    }

    fn same_items(&self, old: &DisplayList, pictures_moved: bool, but_animation: bool) -> bool {
        use DisplayItem::*;
        if self.items.len() != old.items.len()
            || self.animated != old.animated
            || self.scrollers != old.scrollers
            || self.sticky != old.sticky
            || self.fixed_bounds != old.fixed_bounds
            || self.selection != old.selection
            || self.highlights_key != old.highlights_key
        {
            return false;
        }
        let mut skip: Vec<usize> = if !but_animation { Vec::new() } else { self.animated.iter().flat_map(|r| [r.transform, r.pop_layer]).chain(self.sticky.iter().filter(|p| p.port.is_none()).map(|p| p.item)).collect() };
        skip.sort_unstable();
        let mut next = skip.iter().copied().peekable();
        for (i, (a, b)) in old.items.iter().zip(&self.items).enumerate() {
            while next.next_if(|&k| k < i).is_some() {}
            if next.peek() == Some(&i) {
                if !matches!((a, b), (PushTransform(_), PushTransform(_)) | (PopLayer(_), PopLayer(_))) {
                    return false;
                }
                continue;
            }
            match (a, b) {
                (_, Image { image, .. } | ImageTiled { image, .. }) if pictures_moved && image.is_animated() => return false,
                // `item_eq` never vouches for an animated picture (its frame is not in the item).
                // Nothing moved: the same picture in the same place shows what it showed.
                (Image { rect: r1, src: s1, image: i1, opacity: o1, zoom: z1, pixelated: p1 }, Image { rect: r2, src: s2, image: i2, opacity: o2, zoom: z2, pixelated: p2 }) if i1.is_animated() => {
                    if !(r1 == r2 && s1 == s2 && std::sync::Arc::ptr_eq(i1, i2) && o1 == o2 && z1 == z2 && p1 == p2) {
                        return false;
                    }
                }
                (ImageTiled { image: i1, area: a1, origin: g1, tile: t1, repeat_x: x1, repeat_y: y1, opacity: o1, zoom: z1, pixelated: p1 }, ImageTiled { image: i2, area: a2, origin: g2, tile: t2, repeat_x: x2, repeat_y: y2, opacity: o2, zoom: z2, pixelated: p2 }) if i1.is_animated() => {
                    if !(std::sync::Arc::ptr_eq(i1, i2) && a1 == a2 && g1 == g2 && t1 == t2 && x1 == x2 && y1 == y2 && o1 == o2 && z1 == z2 && p1 == p2) {
                        return false;
                    }
                }
                _ if !crate::damage::item_eq(a, b) => return false,
                _ => {}
            }
        }
        true
    }

    /// Does the page canvas (`items[..plan.base]`) paint the same pixels at
    /// any page scroll? True when every fixed group and every page-scrolled
    /// sticky box of the list starts a layer of `plan` that the compositor
    /// positions by itself, and no layer snapshots the pixels below it.
    /// (Fixed backgrounds, which rebuild the list on scroll, are not
    /// visible here: see [`crate::LayoutTree::depends_on_page_scroll`].)
    pub fn plan_is_scroll_independent(&self, plan: &LayerPlan) -> bool {
        if plan.layers.iter().any(|l| matches!(l.0, LayerKind::FixedBackdrop | LayerKind::StickyBackdrop(_))) {
            return false;
        }
        // Every sticky box is the start of a layer (not nested in another).
        let sticky = self.sticky.iter().filter(|p| p.port.is_none()).count();
        if plan.layers.iter().filter(|l| matches!(l.0, LayerKind::Sticky(_))).count() != sticky {
            return false;
        }
        // Fixed groups only as top-level layer starts, never wrapped in an
        // effect group or inside the base.
        let (mut depth, mut fixed) = (0usize, 0usize);
        for (i, item) in self.items.iter().enumerate() {
            match item {
                DisplayItem::PushFixed => {
                    if i < plan.base || depth != 0 || fixed != 0 {
                        return false;
                    }
                    fixed += 1;
                }
                DisplayItem::PopFixed => fixed = fixed.saturating_sub(1),
                DisplayItem::PushClip(_) | DisplayItem::PushClipRounded(..) | DisplayItem::PushClipPath { .. } | DisplayItem::PushTransform(_) | DisplayItem::PushLayer(_) => depth += 1,
                DisplayItem::PopClip | DisplayItem::PopTransform | DisplayItem::PopLayer(_) => depth = depth.saturating_sub(1),
                other => {
                    if Self::nested_has_fixed(other) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// A group item (filter, blend, isolation, 3D) holds a fixed scope.
    fn nested_has_fixed(item: &DisplayItem) -> bool {
        let any = |items: &[DisplayItem]| items.iter().any(|i| matches!(i, DisplayItem::PushFixed) || Self::nested_has_fixed(i));
        match item {
            DisplayItem::Filtered { items, .. } | DisplayItem::Blended { items, .. } | DisplayItem::Isolated { items, .. } => any(items),
            DisplayItem::Transform3d(g) => any(&g.items),
            _ => false,
        }
    }
}

/// A scroll container's overflow clip scope in the list: `items[item]` is its
/// `PushClip` and `items[end]` the matching `PopClip`. The contents inside
/// are laid out translated by `-offset`, so they move by whole translations
/// as the container scrolls. A container paints one scope per paint phase of
/// its stacking context, so one container may have several spans.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollerSpan {
    /// Identifies the container within one list.
    pub id: usize,
    pub item: usize,
    pub end: usize,
    /// The clip (the container's padding box), in the coordinates of the scope around it.
    pub clip: Rect,
    /// The scroll offset the contents are painted at (CSS px).
    pub offset: (f32, f32),
}

/// How a run of display items moves while the page scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerKind {
    /// Document content painted above a fixed or sticky run.
    Scroll,
    /// `position: fixed` content, in viewport coordinates.
    Fixed,
    /// Fixed content that filters or blends with what is below it
    /// (`backdrop-filter`, `mix-blend-mode`): painted over a snapshot of
    /// the page below, which it keeps until the next repaint.
    FixedBackdrop,
    /// A page-scrolled `position: sticky` box (index into
    /// [`DisplayList::sticky`]).
    Sticky(usize),
    /// A sticky box that filters or blends with what is below it: like
    /// [`LayerKind::FixedBackdrop`], over a snapshot of the page below.
    StickyBackdrop(usize),
    /// An element whose transform and opacity the compositor animates
    /// (index into [`DisplayList::animated`]), painted without them.
    Animated(usize),
}

/// See [`DisplayList::layer_plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerPlan {
    /// Items before this index paint the page canvas.
    pub base: usize,
    /// Every item from `base` on, in paint order.
    pub layers: Vec<(LayerKind, std::ops::Range<usize>)>,
}

impl LayerPlan {
    pub const MAX_LAYERS: usize = 16;
}

/// An element whose own transform and opacity a compositor animates: its
/// stacking context is a top-level run of the list
/// (`items[start..end]`, from its `PushTransform` to the matching
/// `PopTransform`), with a group around its painting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnimatedRun {
    pub node: NodeId,
    pub start: usize,
    pub end: usize,
    /// Index of its own `PushTransform` (the same as `start`).
    pub transform: usize,
    /// Indices of its group's `PushLayer` and `PopLayer(opacity)`.
    pub layer: usize,
    pub pop_layer: usize,
}

impl AnimatedRun {
    /// The element's matrix (document coordinates) and opacity in `items`.
    pub fn values(&self, items: &[DisplayItem]) -> Option<([f32; 6], f32)> {
        match (items.get(self.transform), items.get(self.pop_layer)) {
            (Some(DisplayItem::PushTransform(m)), Some(DisplayItem::PopLayer(o))) => Some((*m, *o)),
            _ => None,
        }
    }

    /// `items[start..end]` painted with an identity transform and full
    /// opacity: what the compositor rasterizes once.
    pub fn neutral_items(&self, items: &[DisplayItem]) -> Vec<DisplayItem> {
        let mut out = items[self.start..self.end].to_vec();
        out[self.transform - self.start] = DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        out[self.pop_layer - self.start] = DisplayItem::PopLayer(1.0);
        out
    }
}

/// Where a sticky box's displacement lives in the list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StickyPatch {
    /// Index of its `PushTransform` item.
    pub item: usize,
    /// Index of its hit-test transform scope.
    pub scope: u32,
    pub margin_rect: Rect,
    /// Its border box.
    pub border_rect: Rect,
    pub cb: Rect,
    pub inset: rabbithole_style::Edges<rabbithole_style::Length>,
    /// Painted bounds of the sticky subtree (document coordinates, before
    /// the sticky displacement).
    pub bounds: Rect,
    /// The scrollport of an inner scroll container (the box does not
    /// follow the page scroll); `None` = the viewport.
    pub port: Option<Rect>,
}

/// Geometry needed by an independently composited descendant of a single
/// viewport sticky box. Resolve lengths in the owner's CSS environment.
/// A receiver needs neither the display list nor the CSS math table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StickyAnchor {
    pub border: Rect,
    pub margin: Rect,
    pub container: Rect,
    pub viewport: (f32, f32),
    pub inset: [Option<f32>; 4],
}

impl StickyAnchor {
    pub fn offset(&self, scroll: (f32, f32)) -> (f32, f32) {
        use rabbithole_style::{Edges, Length};
        let [top, right, bottom, left] = self.inset.map(|v| v.map_or(Length::Auto, Length::Px));
        let port = Rect::new(scroll.0, scroll.1, self.viewport.0, self.viewport.1);
        crate::tree::sticky_offset_for(&Edges { top, right, bottom, left }, self.border, self.margin, port, self.container)
    }
}

impl StickyPatch {
    /// Inner scroll containers are positioned by their own document.
    pub fn viewport_anchor(&self, viewport: (f32, f32)) -> Option<StickyAnchor> {
        // Negative CSS margins can invert the margin box. Keep those
        // placements on the normal layout path.
        if self.port.is_some() || self.margin_rect.w < 0. || self.margin_rect.h < 0. { return None; }
        let (w, h) = viewport;
        Some(StickyAnchor {
            border: self.border_rect, margin: self.margin_rect, container: self.cb, viewport,
            inset: [self.inset.top.resolve(h), self.inset.right.resolve(w),
                self.inset.bottom.resolve(h), self.inset.left.resolve(w)],
        })
    }

    /// Displacement for a scrollport (document coordinates).
    pub fn offset(&self, port: Rect) -> (f32, f32) {
        crate::tree::sticky_offset_for(&self.inset, self.border_rect, self.margin_rect, port, self.cb)
    }
}

impl DisplayList {
    /// Re-position sticky boxes for a new page scroll position (the rest of
    /// the list is in document coordinates and does not change).
    pub fn update_page_scroll(&mut self, page_scroll: (f32, f32), viewport: (f32, f32)) {
        let port = Rect::new(page_scroll.0, page_scroll.1, viewport.0, viewport.1);
        for p in &self.sticky {
            if p.port.is_some() {
                continue;
            }
            // Parents precede children in paint order. Their accumulated
            // displacement puts the viewport in the child's local space.
            let HitScope::Sticky { ancestor, .. } = self.hits.scopes[p.scope as usize].scope else { continue };
            let (x, y) = self.hits.sticky_total(ancestor);
            let (dx, dy) = p.offset(port.translate(-x, -y));
            self.items[p.item] = DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, dx, dy]);
            self.hits.scopes[p.scope as usize].scope = HitScope::Sticky { ancestor, delta: (dx, dy), total: (x + dx, y + dy) };
        }
    }
}

/// A clip / transform / fixed-layer scope enclosing hit regions.
#[derive(Debug, Clone, Copy)]
pub enum HitScope {
    /// Points outside the rectangle (current local coordinates) miss.
    Clip(Rect),
    /// Maps parent coordinates into local ones (the *inverse* of the
    /// paint transform); `None` for a singular transform (nothing hits).
    Transform(Option<Matrix>),
    /// Local sticky translation for hit testing, and the total through
    /// this scope for nested sticky boxes sharing the same scrollport.
    Sticky { ancestor: Option<u32>, delta: (f32, f32), total: (f32, f32) },
    /// Contents are in viewport coordinates (`position: fixed`).
    Fixed,
    /// Reject points outside the shape's bounds before walking any
    /// contours. Both fields fit in the space already needed for transforms.
    Shape { index: u32, bounds: Rect },
}

impl HitScope {
    fn local_point(self, (x, y): (f32, f32), view: (f32, f32)) -> Option<(f32, f32)> {
        match self {
            Self::Fixed => Some(view),
            Self::Transform(m) => m.map(|m| crate::tree::map_point(m, x, y)),
            Self::Sticky { delta, .. } => Some((x - delta.0, y - delta.1)),
            Self::Clip(_) | Self::Shape { .. } => Some((x, y)),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HitScopeNode {
    pub parent: Option<u32>,
    pub scope: HitScope,
}

/// A hit-testable rectangle of an element.
#[derive(Debug, Clone, Copy)]
pub struct HitEntry {
    pub rect: Rect,
    pub node: NodeId,
    pub scope: Option<u32>,
}

/// Only rounded boxes and clips need extra geometry. Keys are appended
/// in paint order, leaving ordinary hit entries and scope nodes compact.
#[derive(Debug, Clone, Default)]
struct RoundedHits(Vec<(usize, Radii)>);

impl RoundedHits {
    fn record(&mut self, index: usize, rect: Rect, radii: Radii) {
        self.0.push((index, rabbithole_gfx::path::clamp_radii(rect, radii)));
    }

    fn contains(&self, index: usize, rect: Rect, x: f32, y: f32) -> bool {
        if !rect.contains(x, y) {
            return false;
        }
        if self.0.is_empty() {
            return true;
        }
        match self.0.binary_search_by_key(&index, |e| e.0) {
            Ok(k) => background::inside_corners(rect, self.0[k].1, x, y),
            Err(_) => true,
        }
    }

    fn truncate(&mut self, len: usize) {
        self.0.truncate(self.0.partition_point(|entry| entry.0 < len));
    }
}

/// Hit regions in paint order plus their clip/transform scopes.
#[derive(Debug, Clone, Default)]
pub struct HitList {
    pub scopes: Vec<HitScopeNode>,
    pub entries: Vec<HitEntry>,
    /// Flattened `clip-path` shapes of [`HitScope::Shape`] scopes.
    pub shapes: Vec<HitClip>,
    rounded_boxes: RoundedHits,
    rounded_clips: RoundedHits,
    /// Paint-order entries for anonymous summaries, which hit their details host.
    details_summaries: Vec<usize>,
    /// Entries of inline `<svg>` roots (ascending) with their content
    /// boxes: their graphics elements are hit inside.
    svg_roots: Vec<(usize, Rect)>,
    /// Scope and paint box only. Never considered by hit testing.
    passive_frames: Vec<HitEntry>,
}

impl HitList {
    /// Whether the scopes from `scope` outwards cut by a shape (`clip-path`, rounded corners of the
    /// box or of an overflow clip), not just by rectangles.
    pub fn shaped(&self, mut scope: Option<u32>) -> bool {
        while let Some(index) = scope {
            let Some(item) = self.scopes.get(index as usize) else { return true };
            match item.scope {
                HitScope::Shape { .. } => return true,
                HitScope::Clip(_) if self.rounded_clips.0.binary_search_by_key(&(index as usize), |e| e.0).is_ok() => return true,
                _ => {}
            }
            scope = item.parent;
        }
        false
    }

    pub fn passive_frame(&self, node: NodeId) -> Option<&HitEntry> {
        self.passive_frames.iter().rev().find(|e| e.node == node)
    }

    /// Map a point into the coordinate space of an already targeted frame.
    /// Clips govern the initial hit, but a captured pointer or touch may have
    /// moved outside them. Only the transforms apply to that sequence.
    pub fn frame_point(&self, node: NodeId, view: (f32, f32), page_scroll: (f32, f32)) -> Option<(f32, f32)> {
        fn map(list: &HitList, scope: Option<u32>, doc: (f32, f32), view: (f32, f32)) -> Option<(f32, f32)> {
            let Some(index) = scope else { return Some(doc) };
            let item = list.scopes[index as usize];
            item.scope.local_point(map(list, item.parent, doc, view)?, view)
        }
        let doc = (view.0 + page_scroll.0, view.1 + page_scroll.1);
        if self.scopes.is_empty() {
            return Some(doc);
        }
        let entry = self.entries.iter().rev().find(|e| e.node == node).or_else(|| self.passive_frame(node))?;
        map(self, entry.scope, doc, view)
    }

    fn sticky_total(&self, ancestor: Option<u32>) -> (f32, f32) {
        match ancestor.map(|i| self.scopes[i as usize].scope) {
            Some(HitScope::Sticky { total, .. }) => total,
            _ => (0.0, 0.0),
        }
    }

    /// Topmost element at viewport point `(vx, vy)` with the page scrolled
    /// by `page_scroll` (document = viewport + scroll, except inside the
    /// fixed layer).
    pub fn hit_test(&self, vx: f32, vy: f32, page_scroll: (f32, f32)) -> Option<NodeId> {
        self.hits_at(vx, vy, page_scroll, true, &mut |_, _, _, _| Vec::new()).into_iter().next()
    }

    /// All elements under the point, topmost first (like
    /// `document.elementsFromPoint`, without ancestors that were not hit).
    pub fn hit_test_all(&self, vx: f32, vy: f32, page_scroll: (f32, f32)) -> Vec<NodeId> {
        self.hit_test_all_in(vx, vy, page_scroll, &mut |_, _, _, _| Vec::new())
    }

    /// [`Self::hit_test_all`] where `svg(root, content_box, x, y)` gives
    /// the elements hit inside an inline `<svg>` root at local point
    /// `(x, y)`, topmost first (they come before the root).
    pub fn hit_test_all_in(&self, vx: f32, vy: f32, page_scroll: (f32, f32), svg: &mut dyn FnMut(NodeId, Rect, f32, f32) -> Vec<NodeId>) -> Vec<NodeId> {
        self.hits_at(vx, vy, page_scroll, false, svg)
    }

    /// `first`: the topmost one is enough.
    fn hits_at(&self, vx: f32, vy: f32, page_scroll: (f32, f32), first: bool, svg: &mut dyn FnMut(NodeId, Rect, f32, f32) -> Vec<NodeId>) -> Vec<NodeId> {
        // Memoized point of each scope: None = not computed, Some(None) =
        // clipped out, Some(Some(p)) = local point.
        let mut memo: Vec<Option<Option<(f32, f32)>>> = vec![None; self.scopes.len()];
        let doc = (vx + page_scroll.0, vy + page_scroll.1);
        let mut out = Vec::new();
        for (i, e) in self.entries.iter().enumerate().rev() {
            let p = match e.scope {
                None => Some(doc),
                Some(s) => self.scope_point(s, doc, (vx, vy), &mut memo),
            };
            if let Some((x, y)) = p {
                if self.rounded_boxes.contains(i, e.rect, x, y) && !out.contains(&e.node) {
                    if !self.svg_roots.is_empty() {
                        if let Ok(k) = self.svg_roots.binary_search_by_key(&i, |r| r.0) {
                            for n in svg(e.node, self.svg_roots[k].1, x, y) {
                                if !out.contains(&n) {
                                    out.push(n);
                                }
                            }
                        }
                    }
                    out.push(e.node);
                    if first {
                        break;
                    }
                }
            }
        }
        out
    }

    /// Whether a hit on this details host came from its anonymous summary.
    pub fn hits_details_summary(&self, host: NodeId, vx: f32, vy: f32, page_scroll: (f32, f32)) -> bool {
        if self.details_summaries.is_empty() {
            return false;
        }
        let doc = (vx + page_scroll.0, vy + page_scroll.1);
        let mut memo = vec![None; self.scopes.len()];
        self.entries.iter().enumerate().rev().filter(|(_, entry)| entry.node == host)
            .find(|(i, entry)| {
                let point = match entry.scope {
                    None => Some(doc),
                    Some(scope) => self.scope_point(scope, doc, (vx, vy), &mut memo),
                };
                point.is_some_and(|(x, y)| self.rounded_boxes.contains(*i, entry.rect, x, y))
            })
            .is_some_and(|(index, _)| self.details_summaries.binary_search(&index).is_ok())
    }

    fn scope_point(&self, s: u32, doc: (f32, f32), view: (f32, f32), memo: &mut Vec<Option<Option<(f32, f32)>>>) -> Option<(f32, f32)> {
        if let Some(p) = memo[s as usize] {
            return p;
        }
        let node = self.scopes[s as usize];
        let base = match node.parent {
            None => Some(doc),
            Some(p) => self.scope_point(p, doc, view, memo),
        };
        let r = base.and_then(|(x, y)| match node.scope {
            HitScope::Clip(r) => self.rounded_clips.contains(s as usize, r, x, y).then_some((x, y)),
            HitScope::Shape { index, bounds } => {
                (bounds.contains(x, y) && self.shapes[index as usize].contains(x, y)).then_some((x, y))
            }
            scope => scope.local_point((x, y), view),
        });
        memo[s as usize] = Some(r);
        r
    }
}

/// The opaque glyphs (and the clips and transforms around them) of a painted
/// item, flattening the groups (filter, blend, isolation) they sit in.
fn mask_glyphs(it: DisplayItem, out: &mut Vec<DisplayItem>) {
    match it {
        DisplayItem::Text { x, y, font, size, text, letter_spacing, word_spacing, small_caps, oblique, .. } => {
            out.push(DisplayItem::Text { x, y, font, size, color: Color::BLACK, text, letter_spacing, word_spacing, shadows: Box::default(), stroke: None, small_caps, oblique });
        }
        it @ (DisplayItem::PushClip(_) | DisplayItem::PushClipRounded(..) | DisplayItem::PushClipPath { .. } | DisplayItem::PopClip | DisplayItem::PushTransform(_) | DisplayItem::PopTransform) => out.push(it),
        DisplayItem::Filtered { items, .. } | DisplayItem::Blended { items, .. } | DisplayItem::Isolated { items, .. } => {
            for it in items {
                mask_glyphs(it, out);
            }
        }
        _ => {}
    }
}

impl DisplayList {
    fn push(&mut self, item: DisplayItem) {
        self.items.push(item);
    }
}

/// Only an all-opacity filter chain can share the element's opacity
/// layer. Keep its computed value intact for layout, CSSOM and animation.
fn paint_effects(style: &rabbithole_style::ComputedStyle) -> (f32, &[rabbithole_style::FilterOp]) {
    let opacity = style.opacity.clamp(0.0, 1.0);
    let mut alpha = opacity;
    for op in &style.filters {
        let rabbithole_style::FilterOp::Opacity(v) = op else { return (opacity, &style.filters) };
        alpha *= v.clamp(0.0, 1.0);
    }
    (alpha, &[])
}

pub fn build(tree: &LayoutTree, ctx: &LayoutContext, highlights: Option<&rabbithole_style::highlight::PaintHighlights>, filter_resources: Option<&dyn rabbithole_svg::FilterResources>) -> DisplayList {
    build_promoting(tree, ctx, highlights, filter_resources, None)
}

/// [`build`], recording in [`DisplayList::animated`] the elements of
/// `promoted` whose stacking context is simple enough for a compositor to
/// move and fade on its own (no filter, mask, blend mode, clip or 3D
/// transform, nothing fixed or sticky inside). Their transform and group
/// are always emitted, so the list keeps its shape while they animate.
pub fn build_promoting(tree: &LayoutTree, ctx: &LayoutContext, highlights: Option<&rabbithole_style::highlight::PaintHighlights>, filter_resources: Option<&dyn rabbithole_svg::FilterResources>, promoted: Option<&std::collections::HashSet<NodeId>>) -> DisplayList {
    build_with_vt(tree, ctx, highlights, filter_resources, promoted, None)
}

/// The snapshot of element `n` for the transition `vt`: what it paints
/// (the whole page for the root element) without the elements `vt` hides.
pub fn capture_snapshot(tree: &LayoutTree, ctx: &LayoutContext, highlights: Option<&rabbithole_style::highlight::PaintHighlights>, filter_resources: Option<&dyn rabbithole_svg::FilterResources>, vt: &crate::view_transition::VtPaint, n: NodeId) -> Option<crate::view_transition::VtSnapshot> {
    use crate::view_transition::VtMode;
    let root = n == vt.root_node;
    let rect = if root {
        Rect::new(0.0, 0.0, ctx.viewport_width, ctx.viewport_height)
    } else {
        match tree.box_in_document(ctx.doc, n) {
            Some((_, rect)) => rect,
            None => tree.inline_client_rects(ctx.doc, n).into_iter().reduce(|a, b| a.union(&b))?,
        }
    };
    let mode = if root { VtMode::CaptureRoot } else { VtMode::Capture(n) };
    let mut items = build_with_vt(tree, ctx, highlights, filter_resources, None, Some((vt, mode))).items;
    let (sx, sy) = ctx.page_scroll;
    if root && (sx != 0.0 || sy != 0.0) {
        // The root's snapshot is the viewport: the scrolled content moves
        // back by the scroll offset, the viewport-fixed parts stay.
        for item in items.iter_mut() {
            match item {
                DisplayItem::PushFixed => *item = DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, sx, sy]),
                DisplayItem::PopFixed => *item = DisplayItem::PopTransform,
                _ => {}
            }
        }
        items.insert(0, DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, -sx, -sy]));
        items.push(DisplayItem::PopTransform);
    } else {
        // (Fixed parts of an element's snapshot are flattened.)
        items.retain(|i| !matches!(i, DisplayItem::PushFixed | DisplayItem::PopFixed));
        // Inside the wrapper of a vertical writing mode the element paints
        // in its logical coordinates: the wrappers around it turn them to
        // the physical ones its rect is in.
        if let Some((_, Some(m))) = tree.box_and_coordinates(ctx.doc, n) {
            items.insert(0, DisplayItem::PushTransform(m));
            items.push(DisplayItem::PopTransform);
        }
    }
    if root && vt.opaque_canvas {
        // The root's image includes the canvas under the page (CSS View
        // Transitions 1 §capture the image): it is opaque.
        items.insert(0, DisplayItem::Rect { rect, color: Color::WHITE, radius: 0.0 });
    }
    let backdrop = items.iter().any(|i| matches!(i, DisplayItem::BackdropFilter { .. }));
    Some(crate::view_transition::VtSnapshot { rect, items, backdrop })
}

/// The snapshot of the `::backdrop` of the top-layer element `n`: its own
/// painting at its box in the viewport.
pub fn capture_backdrop_snapshot(tree: &LayoutTree, ctx: &LayoutContext, filter_resources: Option<&dyn rabbithole_svg::FilterResources>, n: NodeId) -> Option<crate::view_transition::VtSnapshot> {
    if !ctx.doc.top_layer.contains(&n) || tree.top_layer_box(ctx.doc, n).is_none() {
        return None;
    }
    let style = crate::pseudo_style(ctx.styles, n, rabbithole_css::PseudoElement::Marker).filter(|s| s.display != rabbithole_style::Display::None)?;
    let rect = crate::view_transition::abs_box(&style, Rect::new(0.0, 0.0, ctx.viewport_width, ctx.viewport_height), None).border;
    let items = paint_detached_box(ctx, filter_resources, &style, rect);
    Some(crate::view_transition::VtSnapshot { rect, items, backdrop: false })
}

/// [`build_promoting`] during a view transition (see
/// [`crate::view_transition`]): `vt` is the pseudo-element tree and what to
/// build, where the elements it hides are left out of the page.
pub fn build_with_vt(tree: &LayoutTree, ctx: &LayoutContext, highlights: Option<&rabbithole_style::highlight::PaintHighlights>, filter_resources: Option<&dyn rabbithole_svg::FilterResources>, promoted: Option<&std::collections::HashSet<NodeId>>, vt: Option<(&crate::view_transition::VtPaint, crate::view_transition::VtMode)>) -> DisplayList {
    use crate::view_transition::VtMode;
    let mut list = DisplayList::default();
    // The selection and custom highlights (nothing to do, and no
    // per-fragment cost, without them).
    let sel = crate::selection::highlight_paint(&tree.root, ctx.doc, ctx.styles, highlights);
    list.selection = ctx.doc.selection().filter(|s| !s.is_collapsed());
    list.highlights_key = ctx.doc.custom_highlights_key();
    let mut bounds = Rect::new(0.0, 0.0, tree.width, tree.height);
    // A captured element may lie outside the page (a fixed one past its
    // end, in any writing mode): culling must not drop it.
    if let Some((_, VtMode::Capture(_))) = vt {
        bounds = Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7);
    }
    // Canvas background: the root's background propagates to the viewport,
    // falling back to the body's.
    let root = &tree.root;
    // A root with `display: none` renders nothing.
    if root.style.display == rabbithole_style::Display::None {
        return list;
    }
    let mut bg = root.style.background_color;
    let mut root_bg_painted = false;
    let has_layers = |s: &rabbithole_style::ComputedStyle| s.background_image.is_some() || s.background_layers.iter().any(|l| !matches!(l.image, rabbithole_style::BackgroundImage::None));
    let masked = |s: &rabbithole_style::ComputedStyle| s.background_layers.iter().any(|l| l.clip_text || l.clip_border_area);
    // The box whose background images cover the canvas (the root's, else
    // the body's), and the body when its background propagated.
    let mut canvas_source: Option<&LayoutBox> = None;
    let mut propagated_body = 0usize;
    if bg.is_transparent() && !has_layers(&root.style) {
        // (Not when the root or the body has containment.)
        let body = root.children.iter().find(|c| c.is_in_flow() && c.node.is_some_and(|n| ctx.doc.is_element(n, "body")));
        if let Some(body) = body.filter(|b| !root.style.has_containment() && !b.style.has_containment() && !masked(&b.style)) {
            bg = body.style.background_color;
            if !bg.is_transparent() || has_layers(&body.style) {
                propagated_body = body as *const LayoutBox as usize;
                if has_layers(&body.style) {
                    canvas_source = Some(body);
                }
            }
        }
    } else {
        root_bg_painted = !masked(&root.style) || !bg.is_transparent();
        if !masked(&root.style) && has_layers(&root.style) {
            canvas_source = Some(root);
        }
    }
    // The root's opacity also fades the canvas background over the white
    // page backdrop (CSS Compositing 1 §4.1: the root group blends with
    // it).
    let (root_opacity, root_filters) = paint_effects(&root.style);
    if root_opacity < 1.0 && !bg.is_transparent() {
        let a = bg.a as f32 / 255.0 * root_opacity;
        let mix = |c: u8| (255.0 * (1.0 - a) + c as f32 * a + 0.5) as u8;
        bg = Color::rgb(mix(bg.r), mix(bg.g), mix(bg.b));
        root_bg_painted = true;
    }
    let canvas_start = list.items.len();
    if !bg.is_transparent() {
        list.push(DisplayItem::Rect {
            rect: bounds,
            color: bg,
            radius: 0.0,
        });
    }
    // Its images go with it, under (and not transformed with) the root,
    // unless the root's opacity fades them (then the root paints them).
    if let Some(src) = canvas_source.filter(|_| root_opacity >= 1.0) {
        let g = crate::background::BoxGeometry { border: root.rect, padding: root.padding_rect(), content: root.content_rect, radii: [(0.0, 0.0); 4], border_width: root.style.border_width, scrolled: None };
        let vp = Rect::new(ctx.page_scroll.0, ctx.page_scroll.1, ctx.viewport_width, ctx.viewport_height);
        background::paint_canvas_layers(&mut list, &g, &src.style, ctx.background_images, vp, bounds);
        canvas_source = None;
    }
    // The root element's filter applies to the canvas background it
    // propagated (CSS Filter Effects 1 §3). Colour filters need no
    // neighbours, so the page-sized canvas is filtered alone (blurs and
    // shadows would smear its edges: left out).
    let colour_only = |f: &rabbithole_style::FilterOp| !matches!(f, rabbithole_style::FilterOp::Blur(_) | rabbithole_style::FilterOp::DropShadow { .. } | rabbithole_style::FilterOp::Url(_));
    if list.items.len() > canvas_start && !root_filters.is_empty() && root_filters.iter().all(colour_only) {
        let items: Vec<DisplayItem> = list.items.drain(canvas_start..).collect();
        list.push(DisplayItem::Filtered { bounds, filters: root_filters.to_vec(), items, svg: None });
    }
    // The top layer (modal dialogs): painted after everything else, in
    // viewport coordinates, each over its `::backdrop`.
    let top_layer: Vec<(NodeId, &LayoutBox)> = ctx
        .doc
        .top_layer
        .iter()
        .filter(|&&n| ctx.doc.is_connected(n))
        .filter_map(|&n| tree.top_layer_box(ctx.doc, n).map(|b| (n, b)))
        .collect();
    // Inline elements with opacity paint as groups; with an outline, their
    // fragments get one (both rare: one pass over the styles finds them).
    let (any_inline_opacity, any_inline_outline) = ctx.styles.styles.iter().flatten().filter(|s| s.display == rabbithole_style::Display::Inline).fold((false, false), |(o, l), s| {
        (o || paint_effects(s).0 < 1.0, l || (s.outline_width > 0.0 && s.outline_style.is_visible()))
    });
    let mut p = Painter {
        skip_root_bg: root_bg_painted,
        canvas_source,
        propagated_body,
        canvas_bg: !bg.is_transparent(),
        hoisted: top_layer.iter().map(|(_, b)| *b as *const LayoutBox as usize).collect(),
        any_inline_opacity,
        any_inline_outline,
        sel,
        promoted,
        vt_hidden: vt.map(|(v, _)| &v.hidden),
        vt_hidden_backdrops: vt.map(|(v, _)| &v.hidden_backdrops),
        vt_keep: vt.and_then(|(v, m)| match m {
            VtMode::Page => None,
            VtMode::CaptureRoot => Some(v.root_node),
            VtMode::Capture(n) => Some(n),
        }),
        ..Painter::new(ctx, &mut list, root, bounds, filter_resources)
    };
    if let Some((_, VtMode::Capture(n))) = vt {
        // One element: what it paints without its own transform (the
        // group of the transition carries it).
        let Some(b) = tree.box_of(ctx.doc, n) else {
            // An inline element: its pieces in the lines of its block.
            let mut parent = ctx.doc.flat_parent(n);
            while let Some(a) = parent {
                if let Some(b) = tree.box_of(ctx.doc, a) {
                    p.list.items.clear();
                    p.paint_inline_capture(b, n);
                    break;
                }
                parent = ctx.doc.flat_parent(a);
            }
            drop(p);
            return list;
        };
        p.list.items.clear();
        let start = p.list.items.len();
        // (The snapshot goes under the mapping of the wrappers around the
        // element: a reflecting one flips its text back.)
        p.flipped = tree.box_and_coordinates(ctx.doc, n).and_then(|(_, m)| m).is_some_and(|m| m[0] * m[3] - m[1] * m[2] < 0.0);
        p.paint_stacking_context(b, bounds);
        // (A vertical writing mode's own transform stays.)
        if let Some(inverse) = b.transform_matrix().filter(|_| b.wm_transform.is_none()).and_then(crate::tree::invert_matrix) {
            p.list.items.insert(start, DisplayItem::PushTransform(inverse));
            p.list.items.push(DisplayItem::PopTransform);
        }
    } else {
        p.paint_stacking_context(root, bounds);
        for (node, b) in top_layer {
            p.paint_top_layer(node, b);
        }
    }
    let hits = std::mem::take(&mut p.hits);
    list.hits = hits;
    if let Some((v, VtMode::Page)) = vt {
        // The root group shows the whole page: nothing of it is painted
        // here, not even its canvas.
        if v.hidden.contains(&v.root_node) {
            list.items.clear();
        }
        let viewport = (ctx.viewport_width, ctx.viewport_height);
        let mut capture = |n: NodeId, backdrop: bool| if backdrop {
            capture_backdrop_snapshot(tree, ctx, filter_resources, n)
        } else {
            capture_snapshot(tree, ctx, highlights, filter_resources, v, n)
        };
        let mut decorate = |style: &std::rc::Rc<rabbithole_style::ComputedStyle>, rect: Rect| paint_detached_box(ctx, filter_resources, style, rect);
        let overlay = crate::view_transition::overlay(v, viewport, &mut decorate, &mut capture);
        list.items.extend(overlay);
    }
    list.validate_animated();
    if root.gutter.is_some() {
        crate::scrollbars::paint_viewport(root, &mut list.items, (ctx.viewport_width, ctx.viewport_height), (tree.width, tree.height), ctx.page_scroll);
    }
    list
}

impl DisplayList {
    /// Keep only the runs whose items still have the recorded shape (an
    /// enclosing group may have moved items around).
    fn validate_animated(&mut self) {
        if self.animated.is_empty() {
            return;
        }
        let items = &self.items;
        // Only runs that start a layer of a plan (outside every clip, group,
        // transform and fixed scope) are kept: a compositor cannot move the
        // others without the group around them.
        let (mut depth, mut fixed) = (0usize, 0usize);
        let mut top = std::collections::HashSet::new();
        for (i, item) in items.iter().enumerate() {
            if depth == 0 && fixed == 0 {
                top.insert(i);
            }
            match item {
                DisplayItem::PushFixed => fixed += 1,
                DisplayItem::PopFixed => fixed = fixed.saturating_sub(1),
                DisplayItem::PushClip(_) | DisplayItem::PushClipRounded(..) | DisplayItem::PushClipPath { .. } | DisplayItem::PushTransform(_) | DisplayItem::PushLayer(_) => depth += 1,
                DisplayItem::PopClip | DisplayItem::PopTransform | DisplayItem::PopLayer(_) => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        self.animated.retain(|r| {
            top.contains(&r.start) &&
            r.start == r.transform
                && r.end <= items.len()
                && r.start < r.layer
                && r.layer < r.pop_layer
                && r.pop_layer + 1 < r.end
                && matches!(items[r.start], DisplayItem::PushTransform(_))
                && matches!(items[r.end - 1], DisplayItem::PopTransform)
                && matches!(items[r.layer], DisplayItem::PushLayer(_))
                && matches!(items[r.pop_layer], DisplayItem::PopLayer(_))
        });
    }
}

/// The outer edge of an outline of width `w` drawn `off` outside `rect`
/// (a negative offset shrinks the inner edge down to the center at most).
fn outline_rect(rect: Rect, w: f32, off: f32) -> Rect {
    let (ix, iw) = if rect.w + 2.0 * off >= 0.0 { (rect.x - off, rect.w + 2.0 * off) } else { (rect.x + rect.w / 2.0, 0.0) };
    let (iy, ih) = if rect.h + 2.0 * off >= 0.0 { (rect.y - off, rect.h + 2.0 * off) } else { (rect.y + rect.h / 2.0, 0.0) };
    Rect::new(ix - w, iy - w, iw + 2.0 * w, ih + 2.0 * w)
}

impl<'l, 't, 'a> Painter<'l, 't, 'a> {
    /// A painter of `list` with nothing special about the page: no canvas,
    /// top layer, highlights or view transition.
    fn new(ctx: &'l LayoutContext<'a>, list: &'l mut DisplayList, root: &'t LayoutBox, bounds: Rect, filter_resources: Option<&'l dyn rabbithole_svg::FilterResources>) -> Self {
        Painter {
            ellipsis_widths: crate::text::Measurer::new(ctx.fonts),
            list,
            ctx,
            filter_resources,
            bounds,
            root,
            skip_root_bg: false,
            canvas_source: None,
            propagated_body: 0,
            canvas_bg: false,
            blends: 0,
            snap_origin: (0.0, 0.0),
            sticky_scrollport: Rect::new(ctx.page_scroll.0, ctx.page_scroll.1, ctx.viewport_width, ctx.viewport_height),
            nested_port: false,
            collecting_scroller: None,
            page_sticky: None,
            flow_cb: Rect::default(),
            hits: HitList::default(),
            scope: None,
            hoisted: Default::default(),
            listed: std::collections::HashSet::new(),
            flipped: false,
            wm_bg: None,
            piece_geom: None,
            column_background_table: None,
            collapsed_cell_borders: Vec::new(),
            wm_m: None,
            in_clamped: false,
            parents3d: Vec::new(),
            child3d: 0,
            next3d: 0,
            split_clips: None,
            inline_group: None,
            any_inline_opacity: false,
            any_inline_outline: false,
            sel: None,
            promoted: None,
            vt_hidden: None,
            vt_hidden_backdrops: None,
            vt_keep: None,
        }
    }
}

/// The backgrounds, borders, shadows and outline of a box of `style` whose
/// border box is `rect`: the painting of the view transition
/// pseudo-elements, which have no boxes in the layout tree.
pub(crate) fn paint_detached_box(ctx: &LayoutContext, filter_resources: Option<&dyn rabbithole_svg::FilterResources>, style: &std::rc::Rc<rabbithole_style::ComputedStyle>, rect: Rect) -> Vec<DisplayItem> {
    let mut list = DisplayList::default();
    if rect.w > 0.0 || rect.h > 0.0 {
        let mut b = LayoutBox::new(crate::tree::BoxKind::Block, None, style.clone());
        let (bw, p) = (style.border_width, style.padding);
        let pad = |l: rabbithole_style::Length| l.resolve_or_zero(rect.w);
        b.rect = rect;
        b.content_rect = Rect::new(rect.x + bw.left + pad(p.left), rect.y + bw.top + pad(p.top), (rect.w - bw.left - bw.right - pad(p.left) - pad(p.right)).max(0.0), (rect.h - bw.top - bw.bottom - pad(p.top) - pad(p.bottom)).max(0.0));
        let mut painter = Painter::new(ctx, &mut list, &b, Rect::new(-1.0e6, -1.0e6, 2.0e6, 2.0e6), filter_resources);
        painter.paint_background_and_border(&b, false);
        painter.paint_outline(&b);
    }
    list.items
}

struct Painter<'l, 't, 'a> {
    /// Share short widths across overflowing lines within this display
    /// list. The first actual cut allocates the lookup table.
    ellipsis_widths: crate::text::Measurer<'a>,
    list: &'l mut DisplayList,
    /// Elements to record as [`AnimatedRun`]s.
    promoted: Option<&'l std::collections::HashSet<NodeId>>,
    /// Elements a view transition paints through its pseudo-elements
    /// instead (left out here), except `vt_keep`.
    vt_hidden: Option<&'l std::collections::HashSet<NodeId>>,
    /// Elements whose `::backdrop` a view transition paints instead.
    vt_hidden_backdrops: Option<&'l std::collections::HashSet<NodeId>>,
    vt_keep: Option<NodeId>,
    /// While painting an inline element with opacity as a group: only its
    /// fragments (and floats) are painted.
    inline_group: Option<NodeId>,
    /// Some inline element has `opacity` below 1 (otherwise no group
    /// search is needed).
    any_inline_opacity: bool,
    /// Some inline element has a visible outline.
    any_inline_outline: bool,
    /// The selected parts of text fragments (`None`: nothing selected).
    sel: Option<crate::selection::HighlightPaint<'l>>,
    ctx: &'l LayoutContext<'a>,
    filter_resources: Option<&'l dyn rabbithole_svg::FilterResources>,
    bounds: Rect,
    root: &'t LayoutBox,
    skip_root_bg: bool,
    /// The box (the root or the body) whose background images the root
    /// paints over the whole canvas.
    canvas_source: Option<&'t LayoutBox>,
    /// The body whose background propagated to the canvas (by address; 0:
    /// none): it does not paint it itself.
    propagated_body: usize,
    /// A page background was painted under the root group.
    canvas_bg: bool,
    /// Blended layers pushed so far (a stacking context whose painting
    /// added some is isolated).
    blends: usize,
    /// Position of the nearest box under a 3D transform (its descendants'
    /// offsets from it snap to whole pixels).
    snap_origin: (f32, f32),
    sticky_scrollport: Rect,
    /// The sticky scrollport is an inner scroll container's.
    nested_port: bool,
    /// Innermost scroll container encountered while collecting descendants
    /// for the current stacking context. A clip alone never establishes one.
    collecting_scroller: Option<&'t LayoutBox>,
    /// Nearest sticky hit scope whose offset follows the page scroll.
    page_sticky: Option<u32>,
    /// While collecting deferred boxes: the containing block content rect
    /// of in-flow boxes inside an anonymous block (its parent's: anonymous
    /// blocks form no containing block).
    flow_cb: Rect,
    /// Hit regions recorded while painting.
    hits: HitList,
    /// Current hit scope (clip / transform / fixed layer).
    scope: Option<u32>,
    /// Boxes (by address) already taken into an outer stacking context
    /// from inside a positioned `z-index: auto` ancestor (see
    /// [`Painter::collect_hoisted`]); that ancestor skips them.
    hoisted: std::collections::HashSet<usize>,
    /// Boxes (by address) already listed as deferred by a stacking
    /// context: floats and inline-blocks are painted like stacking
    /// contexts inside it, and must not list (and paint) them again.
    listed: std::collections::HashSet<usize>,
    /// Inside an odd number of reflections (`vertical-lr` subtrees): text
    /// is flipped back locally so glyphs read sideways, not mirrored.
    flipped: bool,
    /// The box a vertical-mode wrapper turns, with the wrapper's physical
    /// rect, mapping and background layers: painted in physical space.
    wm_bg: Option<(usize, Rect, Matrix, std::rc::Rc<rabbithole_style::ComputedStyle>)>,
    /// While painting one column fragment of a box broken across columns:
    /// its unfragmented border, padding and content boxes.
    piece_geom: Option<(Rect, Rect, Rect)>,
    /// The table owning the in-flow column backgrounds in this phase.
    column_background_table: Option<&'t LayoutBox>,
    /// Borders collected after cell backgrounds, for the current table and
    /// any containing table whose background phase is still in progress.
    collapsed_cell_borders: Vec<DisplayItem>,
    /// Inside vertical subtrees: their wrappers' mappings composed (the
    /// current logical space onto the outermost horizontal one).
    wm_m: Option<Matrix>,
    /// Collecting inside a box after a line-clamp point.
    in_clamped: bool,
    /// 3D parents (perspective / preserve-3d containing blocks); deferred
    /// boxes refer to them by index + 1 (0 = none).
    parents3d: Vec<Parent3d>,
    /// While collecting: the 3D parent of the children being collected.
    child3d: u32,
    /// The 3D parent of the stacking context about to be painted.
    next3d: u32,
    /// For the group (opacity, mask, blend) about to be painted: the
    /// ancestors' clips moved inside it, for its in-flow content and the
    /// descendants they apply to (first), and for its escaping absolutely
    /// positioned descendants (second).
    split_clips: Option<(Vec<ClipEdge>, Vec<ClipEdge>)>,
}

/// Painting phases of the in-flow content of a stacking context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Backgrounds,
    Floats,
    Content,
}

/// An overflow clip of an ancestor, as it applies to a deferred
/// descendant: the clipped rect and the rounding of its corners.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ClipEdge {
    rect: Rect,
    radii: Radii,
    /// Its corners are not round (`corner-shape`): the box they come from.
    shaped: Option<background::ShapedBox>,
}

/// A positioned / stacking descendant deferred to its stacking context.
struct Deferred<'t> {
    z: i32,
    order: usize,
    b: &'t LayoutBox,
    /// Containing-block content rect for sticky offsets.
    cb: Rect,
    /// A scroll container between this box and the enclosing stacking context.
    scroller: Option<&'t LayoutBox>,
    /// Overflow clips (padding boxes) of ancestors between the stacking
    /// context root and this box that apply to it.
    clips: Vec<ClipEdge>,
    /// For an in-flow box: the clips (of the same ancestors) that apply to
    /// its absolutely positioned descendants whose containing block is
    /// outside it, when they differ from `clips`.
    abs_clips: Option<Vec<ClipEdge>>,
    /// An absolutely positioned box whose containing block is outside the
    /// stacking context root (unless the root is positioned).
    escapes: bool,
    /// Collected outside an atomic inline elided by text-overflow.
    elided: bool,
    /// Its 3D parent (index + 1 into `Painter::parents3d`, 0 = none).
    p3d: u32,
}

impl<'l, 't, 'a> Painter<'l, 't, 'a> {
    fn visible(&self, r: &Rect) -> bool {
        !r.intersect(&self.bounds).is_empty() || r.is_empty()
    }

    /// Enter a hit scope; returns the scope to restore.
    fn push_scope(&mut self, scope: HitScope) -> Option<u32> {
        let saved = self.scope;
        self.hits.scopes.push(HitScopeNode { parent: saved, scope });
        self.scope = Some((self.hits.scopes.len() - 1) as u32);
        saved
    }

    /// Record a hit region for `node` in the current scope.
    fn record_hit(&mut self, rect: Rect, node: Option<NodeId>) {
        if let Some(node) = node {
            if rect.w > 0.0 && rect.h > 0.0 {
                self.hits.entries.push(HitEntry { rect, node, scope: self.scope });
            }
        }
    }

    fn record_rounded_hit(&mut self, rect: Rect, node: Option<NodeId>, radii: Radii, style: &rabbithole_style::ComputedStyle) {
        if node.is_some() && !rect.is_empty() && background::shaped_corners(style, radii) {
            let path = rabbithole_style::shapes::corner_shaped_path(rect, radii, style.corner_shape);
            let poly = rabbithole_gfx::path::flatten(&path, &rabbithole_gfx::IDENTITY, 0.1);
            let index = self.hits.shapes.len() as u32;
            self.hits.shapes.push(HitClip::Path(poly, FillRule::NonZero));
            // Only clip this hit entry. A visible child can overflow the edge.
            let previous = self.push_scope(HitScope::Shape { index, bounds: rect });
            self.record_hit(rect, node);
            self.scope = previous;
            return;
        }
        let index = self.hits.entries.len();
        self.record_hit(rect, node);
        if self.hits.entries.len() != index && background::has_radii(&radii) {
            self.hits.rounded_boxes.record(index, rect, radii);
        }
    }

    fn record_box_hit(&mut self, rect: Rect, b: &LayoutBox, radii: Radii) {
        let entry = self.hits.entries.len();
        self.record_rounded_hit(rect, b.node, radii, &b.style);
        if self.hits.entries.len() == entry {
            return;
        }
        if b.image.is_some() && b.node.is_some_and(|n| self.ctx.doc.is_element(n, "svg")) {
            self.hits.svg_roots.push((entry, b.content_rect));
        }
        if b.pseudo == Some(PseudoElement::DetailsSummary) {
            self.hits.details_summaries.push(entry);
        }
    }

    /// Inline shadow hosts can have only implicit fragments. A block child
    /// can also split the host's inline box into empty pieces. Record the
    /// host under the descendant that supplies its hit geometry.
    fn record_inline_shadow_hosts(&mut self, rect: Rect, node: NodeId, line_fragments: &[Fragment]) {
        let doc = self.ctx.doc;
        if rect.is_empty() {
            return;
        }
        let mut hosts = Vec::new();
        let mut parent = doc.flat_parent(node);
        while let Some(ancestor) = parent {
            if doc.tag(ancestor) != Some("slot") {
                let Some(style) = self.ctx.styles.get(ancestor) else { break };
                match style.display {
                    Display::Inline => {
                        let has_inline_box = || line_fragments.iter().any(|f| {
                            f.node == Some(ancestor) && matches!(f.kind, FragmentKind::InlineBox { .. })
                        });
                        if doc.shadow_root(ancestor).is_some()
                            && style.pointer_events != PointerEvents::None
                            && style.visibility != Visibility::Hidden
                            && !has_inline_box()
                        {
                            hosts.push(ancestor);
                        }
                    }
                    Display::Contents => {}
                    _ => break,
                }
            }
            // A parent box above a block is recorded with that block's hit,
            // so a descendant's hit cannot move the host above the block.
            parent = doc.flat_parent(ancestor);
        }
        for host in hosts.into_iter().rev() {
            self.record_hit(rect, Some(host));
        }
    }

    /// Overflow clipping in local coordinates for both normal and deferred
    /// painting. A single clipped axis keeps a square edge (CSS Overflow 3).
    fn overflow_clip(&self, b: &LayoutBox) -> ClipEdge {
        let (pr, radii) = background::overflow_clip_edge(b);
        let (clip_x, clip_y) = b.overflow_clip_axes();
        // The unconstrained axis needs only cover the current painting area.
        // Bounds are already mapped back through any ancestor transforms.
        let rect = Rect::new(
            if clip_x { pr.x } else { self.bounds.x },
            if clip_y { pr.y } else { self.bounds.y },
            if clip_x { pr.w } else { self.bounds.w },
            if clip_y { pr.h } else { self.bounds.h },
        );
        let rounded = b.col_pieces.is_none() && clip_x && clip_y;
        let shaped = if rounded && !rect.is_empty() { background::ShapedBox::new(&b.style, b.rect, box_radii(b)) } else { None };
        ClipEdge { rect, radii: if rounded { radii } else { [(0.0, 0.0); 4] }, shaped }
    }

    /// Push an overflow clip (paint + hit scope); returns the scope to
    /// restore with `pop_clip`.
    fn push_clip(&mut self, b: &LayoutBox) -> Option<u32> {
        if let Some(p) = b.col_pieces.as_deref() {
            return self.push_piece_clip(b, p);
        }
        let saved = self.scope;
        self.push_clip_edge(&self.overflow_clip(b));
        saved
    }

    /// Record the overflow clip just pushed for `b` as a scroller span when
    /// `b` can scroll (its content is larger than its padding box, or it is
    /// scrolled). Returns the span's index; its `end` is set when the clip closes.
    fn open_scroller(&mut self, b: &LayoutBox) -> Option<usize> {
        if !b.scroll_container || std::ptr::eq(b, self.root) {
            return None;
        }
        let DisplayItem::PushClip(clip) = *self.list.items.last()? else { return None };
        let p = b.padding_rect();
        if b.scroll_offset == (0.0, 0.0) && b.scroll_width <= p.w + 0.5 && b.scroll_height <= p.h + 0.5 {
            return None;
        }
        self.list.scrollers.push(ScrollerSpan { id: b as *const LayoutBox as usize, item: self.list.items.len() - 1, end: usize::MAX, clip, offset: b.scroll_offset });
        Some(self.list.scrollers.len() - 1)
    }

    /// Forget the spans that opened at or after item `from` (the items were
    /// dropped or moved into a group).
    fn forget_scrollers(&mut self, from: usize) {
        self.list.scrollers.retain(|s| s.item < from);
    }

    /// The overflow clip of a box broken across columns: its clip edge
    /// sliced by each fragment, in the fragment's column.
    fn push_piece_clip(&mut self, b: &LayoutBox, p: &crate::multicol::ColPieces) -> Option<u32> {
        let rects = self.piece_clips(b, p);
        let mut path = Vec::new();
        let mut bounds: Option<Rect> = None;
        for r in rects {
            bounds = Some(bounds.map_or(r, |u| u.union(&r)));
            path.push(PathSeg::MoveTo(Point::new(r.x, r.y)));
            path.push(PathSeg::LineTo(Point::new(r.right(), r.y)));
            path.push(PathSeg::LineTo(Point::new(r.right(), r.bottom())));
            path.push(PathSeg::LineTo(Point::new(r.x, r.bottom())));
            path.push(PathSeg::Close);
        }
        let bounds = bounds.unwrap_or_default();
        self.list.push(DisplayItem::PushClipPath { bounds, clip: PaintClip::path(path, FillRule::NonZero, None), anchor: Point::new(bounds.x, bounds.y) });
        self.push_scope(HitScope::Clip(bounds))
    }

    /// The overflow clip rects of a box broken across columns, one per
    /// fragment (document coordinates).
    fn piece_clips(&self, b: &LayoutBox, p: &crate::multicol::ColPieces) -> Vec<Rect> {
        use rabbithole_style::{BoxArea, Overflow};
        let s = &b.style;
        let scrolls = |o: Overflow| matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
        let clip_kind = !scrolls(s.overflow_x) && !scrolls(s.overflow_y) && (s.contain_paint || s.overflow_x == Overflow::Clip || s.overflow_y == Overflow::Clip);
        let (area, margin) = if clip_kind { s.overflow_clip_margin } else { (BoxArea::PaddingBox, 0.0) };
        let edge = match area {
            BoxArea::BorderBox => p.border,
            BoxArea::PaddingBox => p.padding,
            BoxArea::ContentBox => p.content,
        };
        let edge = Rect::new(edge.x - margin, edge.y - margin, edge.w + 2.0 * margin, edge.h + 2.0 * margin);
        let (clip_x, clip_y) = b.overflow_clip_axes();
        let mut out = Vec::new();
        for piece in &p.pieces {
            // The fragment's slice of the flow, unbounded across.
            let (lo, hi) = (piece.rect.y - piece.dy, piece.rect.bottom() - piece.dy);
            let (y0, y1) = if clip_y { (edge.y.max(lo), edge.bottom().min(hi)) } else { (lo, hi) };
            let (x0, x1) = if clip_x { (edge.x, edge.right()) } else { (self.bounds.x - piece.dx, self.bounds.right() - piece.dx) };
            if y1 <= y0 || x1 <= x0 {
                continue;
            }
            out.push(Rect::new(x0 + piece.dx, y0 + piece.dy, x1 - x0, y1 - y0));
        }
        out
    }

    /// Deferred descendants of a clipping box broken across columns are
    /// clipped by the fragment they are in (`at` indexes its clip).
    fn clip_deferred_by_pieces(&self, c: &LayoutBox, out: &mut [Deferred<'t>], at: usize) {
        let Some(p) = c.col_pieces.as_deref() else { return };
        let clips = self.piece_clips(c, p);
        for d in out {
            let r = d.b.rect;
            // A descendant broken along with the box has a part in
            // several of its fragments.
            let area = |x: &Rect| { let i = x.intersect(&r); i.w.max(0.0) * i.h.max(0.0) };
            let touched = clips.iter().filter(|c| area(c) > 0.0).fold(None::<Rect>, |u, c| Some(u.map_or(*c, |u| u.union(c))));
            if let (Some(rect), Some(slot)) = (touched.or_else(|| clips.first().copied()), d.clips.get_mut(at)) {
                *slot = ClipEdge { rect, radii: [(0.0, 0.0); 4], shaped: None };
            }
        }
    }

    fn pop_clip(&mut self, saved: Option<u32>) {
        self.list.push(DisplayItem::PopClip);
        self.scope = saved;
    }

    // ------------------------------------------------------ stacking contexts

    /// Paint `root` as a stacking context (CSS 2.1 Appendix E).
    fn paint_stacking_context(&mut self, root: &'t LayoutBox, cb: Rect) {
        let split = self.split_clips.take();
        if let (Some(hidden), Some(n)) = (self.vt_hidden, root.node) {
            if root.pseudo.is_none() && hidden.contains(&n) && self.vt_keep != Some(n) {
                return;
            }
        }
        // (`url()` filters can paint without any content: feFlood.)
        if root.is_fully_collapsed_table_cell() {
            return;
        }
        if root.style.visibility == Visibility::Hidden && root.children.is_empty() && root.lines.is_empty() && !root.style.filters.iter().any(|f| matches!(f, rabbithole_style::FilterOp::Url(_))) {
            return;
        }
        let saved_scope = self.scope;
        // Culling (`visible`) compares the boxes' own (pre-transform)
        // coordinates with the painted area: inside the wrappers below, the
        // area is mapped back into the subtree's coordinates (a scaled-down
        // container shows children laid out far outside the viewport).
        let saved_bounds = self.bounds;
        // Sticky displacement, transform and opacity wrappers.
        let (sdx, sdy) = root.sticky_offset(self.sticky_scrollport, cb);
        let start = self.list.items.len();
        let sticky_start = self.list.sticky.len();
        let mut pushed_transform = false;
        let sticky = root.style.position == rabbithole_style::Position::Sticky;
        // A compositor patches the raw opacity property. Exclude even
        // opacity-only filters so a patch cannot lose their multiplier.
        let promote = self.promoted.is_some_and(|p| root.node.is_some_and(|n| p.contains(&n)))
            && root.pseudo.is_none()
            && !std::ptr::eq(root, self.root)
            && !sticky
            && sdx == 0.0
            && sdy == 0.0
            && root.wm_transform.is_none()
            && root.style.filters.is_empty()
            && root.style.backdrop_filters.is_empty()
            && root.style.mix_blend_mode == 0
            && root.style.clip_rect.is_none()
            && root.style.clip_path.is_none()
            && !root.style.has_motion_path()
            && !root.style.mask_layers.iter().any(|l| !matches!(l.image, rabbithole_style::BackgroundImage::None));
        if sdx != 0.0 || sdy != 0.0 || sticky {
            // Sticky boxes always get the wrapper so scrolling can patch it.
            self.list.push(DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, sdx, sdy]));
            let ancestor = if self.nested_port { None } else { self.page_sticky };
            let (x, y) = self.hits.sticky_total(ancestor);
            self.push_scope(HitScope::Sticky { ancestor, delta: (sdx, sdy), total: (x + sdx, y + sdy) });
            pushed_transform = true;
            // No culling inside a sticky box: its offset changes with
            // scrolling, which patches the wrapper without rebuilding the
            // list, so what is culled must not depend on the current one.
            self.bounds = if sticky { Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7) } else { Rect::new(self.bounds.x - sdx, self.bounds.y - sdy, self.bounds.w, self.bounds.h) };
            if sticky {
                self.list.sticky.push(StickyPatch {
                    item: start,
                    scope: (self.hits.scopes.len() - 1) as u32,
                    margin_rect: root.sticky_margin_rect_for(cb.w),
                    border_rect: root.rect,
                    cb,
                    inset: root.sticky_inset(self.sticky_scrollport.w),
                    bounds: root.subtree_bounds(),
                    port: self.nested_port.then_some(self.sticky_scrollport),
                });
            }
        }
        // Descendants are painted inside this box's translation. A new
        // scroll container or fixed context overrides the inherited port.
        let sticky_scope = self.scope.filter(|_| sticky);
        let paint_inner = |p: &mut Self| {
            let saved = (p.sticky_scrollport, p.page_sticky);
            if let Some(scope) = sticky_scope {
                p.sticky_scrollport = p.sticky_scrollport.translate(-sdx, -sdy);
                if !p.nested_port { p.page_sticky = Some(scope); }
            }
            p.paint_stacking_context_inner(root);
            (p.sticky_scrollport, p.page_sticky) = saved;
        };
        let mut pushed_matrix = false;
        let saved_flip = self.flipped;
        let saved_wm_bg = self.wm_bg.take();
        // A positioned vertical box is its own stacking context: its
        // wrapper's background must still reach it.
        if saved_wm_bg.as_ref().is_some_and(|w| w.0 == root as *const LayoutBox as usize) {
            self.wm_bg = saved_wm_bg.clone();
        }
        if let (Some(m), Some(bg), Some(inner)) = (root.transform_matrix().filter(|_| root.wm_transform.is_some()), root.wm_background.clone(), root.children.first()) {
            self.wm_bg = Some((inner as *const LayoutBox as usize, root.rect, m, bg));
        }
        let saved_wm_m = self.wm_m;
        if let Some(m) = root.wm_transform {
            if m[0] * m[3] - m[1] * m[2] < 0.0 {
                self.flipped = !self.flipped;
            }
            let m = root.transform_matrix().unwrap_or(m);
            self.wm_m = Some(match self.wm_m {
                Some(outer) => rabbithole_style::multiply_matrix(outer, m),
                None => m,
            });
        }
        let parent3d = std::mem::take(&mut self.next3d);
        let mut saved_snap = None;
        let mut singular = false;
        // A box under a 3D transform or in a 3D rendering context: its
        // items are grouped (from `group3d.0`) and mapped at paint time.
        let mut group3d: Option<(usize, usize, Group3d)> = None;
        let blended = root.style.mix_blend_mode != 0 && root.style.has_transform();
        let matrix = if root.wm_transform.is_none() && (parent3d != 0 || blended || root.style.transform3d.is_some() || !root.style.transform.iter().all(rabbithole_style::TransformOp::is_2d)) {
            use rabbithole_gfx::mat4;
            let mut dom_parent = if root.pseudo.is_some() { root.node } else { root.node.and_then(|n| self.ctx.doc.flat_parent(n)) };
            // `display: contents` elements have no box: skip them.
            while let Some(n) = dom_parent.filter(|&n| self.ctx.styles.get(n).is_some_and(|s| s.display == rabbithole_style::Display::Contents)) {
                dom_parent = self.ctx.doc.flat_parent(n);
            }
            let p3d = (parent3d != 0).then(|| self.parents3d[parent3d as usize - 1]).filter(|p| p.node.is_some() && p.node == dom_parent);
            let own = root.transform_matrix_3d().unwrap_or(mat4::IDENTITY4);
            // A non-invertible transform hides the box and its content
            // (CSS Transforms 2 §transform-rendering).
            singular = mat4::determinant(&own).abs() < 1e-12;
            let full = match p3d.and_then(|p| p.perspective) {
                Some(p) => mat4::mul(&p, &own),
                None => own,
            };
            let in_context = p3d.is_some_and(|p| p.preserve);
            let preserve = root.style.preserves_3d();
            let backface_hidden = root.style.backface_hidden();
            // A blended box under a transform that resamples it composites
            // from an offscreen group (its edges' coverage blends exactly).
            let resampled = !(mat4::is_2d(&full) && full[0] == 1.0 && full[1] == 0.0 && full[4] == 0.0 && full[5] == 1.0);
            // Like a composited layer painted at a whole-pixel offset, a
            // box under a 3D transform has the fraction of its position
            // applied after the transform (2D transforms keep painting at
            // subpixel offsets).
            // (Its offset from the nearest such ancestor, whose position
            // already snapped.)
            let snapped = if mat4::is_2d(&full) {
                full
            } else {
                let (rx, ry) = (root.rect.x - self.snap_origin.0, root.rect.y - self.snap_origin.1);
                saved_snap = Some(std::mem::replace(&mut self.snap_origin, (root.rect.x, root.rect.y)));
                mat4::mul(&mat4::translate(rx.round() - rx, ry.round() - ry, 0.0), &full)
            };
            if in_context || preserve || mat4::is_projective(&full) || backface_hidden && !mat4::is_2d(&full) || blended && resampled {
                let flat = mat4::flatten_2d(&full);
                let inverse = crate::tree::invert_matrix(flat);
                self.push_scope(HitScope::Transform(inverse));
                // The mapping is not affine: no culling inside.
                self.bounds = Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7);
                group3d = Some((self.list.items.len(), self.list.sticky.len(), Group3d { matrix: snapped, backface_hidden, preserve, blend: 0, items: Vec::new() }));
                None
            } else if mat4::is_2d(&full) && p3d.and_then(|p| p.perspective).is_none() {
                // The 2D path (same arithmetic as without 3D properties).
                root.transform_matrix()
            } else {
                Some(mat4::flatten_2d(&snapped))
            }
        } else {
            root.transform_matrix()
        };
        if singular {
            self.list.items.truncate(start);
            self.forget_scrollers(start);
            self.list.sticky.truncate(sticky_start);
            self.forget_runs(start);
            self.scope = saved_scope;
            self.bounds = saved_bounds;
            self.flipped = saved_flip;
            self.wm_bg = saved_wm_bg;
            if let Some(o) = saved_snap {
                self.snap_origin = o;
            }
            return;
        }
        // Promoted: always a transform, so the list keeps its shape.
        let promote = promote && group3d.is_none();
        let matrix = if promote && matrix.is_none() { Some([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]) } else { matrix };
        let run_transform = self.list.items.len();
        if let Some(m) = matrix {
            self.list.push(DisplayItem::PushTransform(m));
            let inverse = crate::tree::invert_matrix(m);
            self.push_scope(HitScope::Transform(inverse));
            pushed_matrix = true;
            self.bounds = match inverse {
                Some(inv) => rabbithole_gfx::path::transform_rect_bounds(&inv, self.bounds),
                // Flattened to nothing (scale(0)): nothing shows.
                None => Rect::new(self.bounds.x, self.bounds.y, 0.0, 0.0),
            };
        }
        // Legacy `clip` of absolutely positioned boxes.
        let rect_clipped = match root.style.clip_rect {
            Some(edges) if root.flow == Flow::Absolute => {
                // (The clip is physical: a vertical-mode wrapper — whose
                // contents are already turned here — maps it.)
                let turned = self.wm_m;
                let outer = if root.wm_transform.is_some() { saved_wm_m } else { self.wm_m };
                let r = match outer {
                    Some(o) => rabbithole_gfx::path::transform_rect_bounds(&o, root.rect),
                    None => root.rect,
                };
                let at = |l: rabbithole_style::Length, auto: f32| if l.is_auto() { auto } else { l.resolve_or_zero(0.0) };
                let (top, right, bottom, left) = (at(edges[0], 0.0), at(edges[1], r.w), at(edges[2], r.h), at(edges[3], 0.0));
                let c = Rect::new(r.x + left, r.y + top, (right - left).max(0.0), (bottom - top).max(0.0));
                let c = match turned.and_then(crate::tree::invert_matrix) {
                    Some(inv) => rabbithole_gfx::path::transform_rect_bounds(&inv, c),
                    None => c,
                };
                self.list.push(DisplayItem::PushClip(c));
                self.push_scope(HitScope::Clip(c));
                true
            }
            _ => false,
        };
        // `clip-path`: clips the element's whole painting (after filters,
        // before masks and opacity) and its hit testing.
        let clipped = match root.style.clip_path.as_deref() {
            Some(cp) => self.push_clip_path(root, cp),
            None => false,
        };
        let (opacity, filters) = paint_effects(&root.style);
        let layer = opacity < 1.0 || root.style.mix_blend_mode != 0;
        if layer && opacity <= 0.0 && !promote {
            // Invisible but still hit-testable (transparent overlays,
            // styled file inputs, ...): record hits, drop the paint.
            paint_inner(self);
            self.list.items.truncate(start);
            self.forget_scrollers(start);
            self.list.sticky.truncate(sticky_start);
            self.forget_runs(start);
            self.scope = saved_scope;
            self.bounds = saved_bounds;
            self.flipped = saved_flip;
            self.wm_bg = saved_wm_bg;
            self.wm_m = saved_wm_m;
            if let Some(o) = saved_snap {
                self.snap_origin = o;
            }
            return;
        }
        let mask = self.mask_items(root);
        // A 3D group is painted offscreen: its blend mode applies when it
        // is composited (outside the group), opacity and masks inside.
        let blend_outside = group3d.is_some() && root.style.mix_blend_mode != 0;
        // Other blended boxes (without masks) paint into an offscreen
        // group composited with exact alpha (antialiased edges blend).
        let blend_group = root.style.mix_blend_mode != 0 && !blend_outside && mask.is_none() && self.list.sticky.len() == sticky_start;
        let layer = (layer || mask.is_some() || promote) && !(blend_outside && opacity >= 1.0 && mask.is_none()) && !blend_group;
        // The root element's group also holds the canvas background
        // images it paints, which can extend past its own boxes.
        // (Computed only when a layer or filter needs it: it walks the subtree.)
        let (area0, is_root0) = (self.bounds, std::ptr::eq(root, self.root) && self.canvas_source.is_some());
        let group_bounds_of = move || if is_root0 { root.subtree_bounds().union(&area0) } else { root.subtree_bounds() };
        let layer_at = self.list.items.len();
        if layer {
            let group_bounds = group_bounds_of();
            self.list.push(DisplayItem::PushLayer(group_bounds));
        }
        // (Inside the element's opacity / mask group: they apply to the
        // filtered backdrop too.)
        let backdrop_urls = crate::filter::resolve_urls(root, &root.style.backdrop_filters, self.ctx, &[], self.filter_resources);
        if !root.style.backdrop_filters.is_empty() && root.style.visibility != Visibility::Hidden && !matches!(backdrop_urls, Some(None)) {
            let r = root.rect;
            // Shaped corners / `border-shape` bound the backdrop too.
            let shaped = self.push_border_shape(root, box_radii(root), true);
            let mut radii = root.style.resolved_radii(r.w, r.h);
            for (i, c) in root.style.corner_shape.iter().enumerate() {
                if *c != rabbithole_style::CornerShape::Round {
                    radii[i] = (0.0, 0.0);
                }
            }
            self.list.push(DisplayItem::BackdropFilter { rect: r, radii, filters: root.style.backdrop_filters.clone(), svg: backdrop_urls.flatten() });
            if shaped {
                self.list.push(DisplayItem::PopClip);
            }
        }
        // A filter can bring painting from outside the painted area into
        // it (a drop-shadow offset, a blur): cull against the grown area.
        if !filters.is_empty() {
            let e = crate::filter::spread(filters);
            let b = self.bounds;
            self.bounds = Rect::new(b.x - e, b.y - e, b.w + 2.0 * e, b.h + 2.0 * e);
        }
        let filter_start = (self.list.items.len(), self.list.sticky.len());
        let blends_before = self.blends;
        self.split_clips = split;
        paint_inner(self);
        // `filter`: the painted items move into a filtered group (not
        // around sticky descendants, whose items are patched in place).
        // A `url()` that names no `<filter>` disables the whole list.
        let url_filters = crate::filter::resolve_urls(root, filters, self.ctx, &self.list.items[filter_start.0..], self.filter_resources);
        if !filters.is_empty() && self.list.sticky.len() == filter_start.1 && !matches!(url_filters, Some(None)) {
            let items: Vec<DisplayItem> = self.list.items.drain(filter_start.0..).collect();
            self.forget_scrollers(filter_start.0);
            self.forget_runs(filter_start.0);
            let e = crate::filter::spread(filters);
            let mut b = group_bounds_of();
            // 3D-transformed descendants may project far outside the boxes.
            if items.iter().any(|it| matches!(it, DisplayItem::Transform3d(_))) {
                if let Some(x) = crate::paint3d::extent(items.iter()) {
                    // (A margin for the resampled edges.)
                    b = b.union(&Rect::new(x.x - 2.0, x.y - 2.0, x.w + 4.0, x.h + 4.0));
                }
            }
            let svg = url_filters.flatten();
            let bounds = match &svg {
                Some(u) => u.bounds(filters, b),
                None => Rect::new(b.x - e, b.y - e, b.w + 2.0 * e, b.h + 2.0 * e),
            };
            self.list.push(DisplayItem::Filtered { bounds, filters: filters.to_vec(), items, svg });
        }
        // Blended descendants mix with this group only: isolate it (the
        // root element's group too, unless the page background painted
        // under it is the root element's: CSS Compositing 1 §4.1).
        if filters.is_empty()
            && (!std::ptr::eq(root, self.root) || !self.canvas_bg)
            && self.list.sticky.len() == filter_start.1
            && self.blends > blends_before
        {
            let items: Vec<DisplayItem> = self.list.items.drain(filter_start.0..).collect();
            self.forget_scrollers(filter_start.0);
            self.forget_runs(filter_start.0);
            let mut bounds = root.subtree_bounds();
            if let Some(x) = crate::paint3d::extent(items.iter()) {
                bounds = bounds.union(&x);
            }
            self.list.push(DisplayItem::Isolated { bounds, items });
            // Its blends need no outer isolation.
            self.blends = blends_before;
        }
        let mask_none = mask.is_none();
        if let Some(items) = mask {
            self.list.push(DisplayItem::LayerMask(items));
        }
        if blend_group && self.list.sticky.len() == filter_start.1 {
            let items: Vec<DisplayItem> = self.list.items.drain(filter_start.0..).collect();
            self.forget_scrollers(filter_start.0);
            self.forget_runs(filter_start.0);
            let mut bounds = root.subtree_bounds();
            if let Some(x) = crate::paint3d::extent(items.iter()) {
                bounds = bounds.union(&x);
            }
            self.list.push(DisplayItem::Blended { bounds, mode: root.style.mix_blend_mode, opacity, items });
            self.blends += 1;
        } else if root.style.mix_blend_mode != 0 && !blend_outside {
            self.list.push(DisplayItem::LayerBlend(root.style.mix_blend_mode));
            self.blends += 1;
        }
        let pop_at = self.list.items.len();
        if layer {
            self.list.push(DisplayItem::PopLayer(opacity));
        }
        if clipped {
            self.list.push(DisplayItem::PopClip);
        }
        if rect_clipped {
            self.list.push(DisplayItem::PopClip);
        }
        if let Some((start, sticky_start, mut g)) = group3d {
            // Sticky descendants keep the offset of this layout (they are
            // not patched on scroll inside a 3D group).
            self.list.sticky.truncate(sticky_start);
            g.items = self.list.items.drain(start..).collect();
            self.forget_scrollers(start);
            self.forget_runs(start);
            if blend_outside {
                g.blend = root.style.mix_blend_mode;
            }
            self.list.push(DisplayItem::Transform3d(Box::new(g)));
        }
        self.pop_wrappers(pushed_matrix, pushed_transform);
        if promote && layer && pushed_matrix && !pushed_transform && !clipped && !rect_clipped && mask_none && self.list.sticky.len() == sticky_start && run_transform == start {
            let fixed_inside = self.list.items[start..].iter().any(|i| matches!(i, DisplayItem::PushFixed) || DisplayList::nested_has_fixed(i));
            if let (Some(node), false) = (root.node, fixed_inside) {
                self.list.animated.push(AnimatedRun { node, start, end: self.list.items.len(), transform: run_transform, layer: layer_at, pop_layer: pop_at });
            }
        }
        if let Some(o) = saved_snap {
            self.snap_origin = o;
        }
        self.scope = saved_scope;
        self.bounds = saved_bounds;
        self.flipped = saved_flip;
        self.wm_bg = saved_wm_bg;
        self.wm_m = saved_wm_m;
    }

    /// Items from `from` on were removed or regrouped: runs recorded in
    /// them no longer point at their items.
    fn forget_runs(&mut self, from: usize) {
        if !self.list.animated.is_empty() {
            self.list.animated.retain(|r| r.start < from);
        }
    }

    /// Push the `clip-path` of `b` (paint clip + hit scope); false when it
    /// clips nothing (an invalid `url()` reference).
    fn push_clip_path(&mut self, b: &LayoutBox, cp: &rabbithole_style::ClipPath) -> bool {
        let (clip, hit, bounds) = match cp {
            rabbithole_style::ClipPath::Url(id) => {
                let Some(shape) = crate::clip_path::url_geometry(b, id, self.ctx) else { return false };
                let (hit, bounds) = HitClip::from_svg(&shape);
                (PaintClip::Svg(Arc::new(shape)), hit, bounds)
            }
            _ => {
                let Some(g) = crate::clip_path::geometry(b, cp) else { return false };
                let poly = rabbithole_gfx::path::flatten(&g.path, &rabbithole_gfx::IDENTITY, 0.25);
                let bounds = rabbithole_gfx::path::polylines_bounds(&poly).unwrap_or_default();
                (PaintClip::path(g.path, g.rule, g.rounded), HitClip::Path(poly, g.rule), bounds)
            }
        };
        let anchor = Point::new(b.rect.x, b.rect.y);
        self.list.push(DisplayItem::PushClipPath { bounds, clip, anchor });
        self.hits.shapes.push(hit);
        let i = (self.hits.shapes.len() - 1) as u32;
        self.push_scope(HitScope::Shape { index: i, bounds });
        true
    }

    /// The mask of a box with `mask-image` layers: its mask layers painted
    /// like backgrounds (only their alpha matters). An image that has not
    /// loaded yet masks everything out, like in browsers.
    /// A mask layer `url(#id)` naming an SVG `<mask>` of the document:
    /// its content rendered for the box's border box.
    fn svg_mask_image(&self, b: &LayoutBox, layer: &rabbithole_style::BackgroundLayer) -> Option<Arc<rabbithole_gfx::Image>> {
        let rabbithole_style::BackgroundImage::Url(url) = layer.image.used() else { return None };
        let (base, id) = url.split_once('#')?;
        // A failed external image must not select a local mask with
        // the same name. An absolute URL can still name this document.
        if !base.is_empty() && self.filter_resources?.local_filter_id(url).is_none() {
            return None;
        }
        let doc = self.ctx.doc;
        let node = doc.element_by_id(id)?;
        if !doc.tag(node)?.eq_ignore_ascii_case("mask") {
            return None;
        }
        let svg = doc.ancestor_or_self(node, |a| doc.is_element(a, "svg"))?;
        let styles = self.ctx.styles;
        let style_of = |n: NodeId, prop: &str| -> Option<String> {
            let s = styles.get(n)?;
            match prop {
                "display" if s.display.is_none() => Some("none".into()),
                _ => s.svg_props.iter().find(|(p, _)| p == prop).map(|(_, v)| rabbithole_svg::tokens_to_string(v).trim().to_string()),
            }
        };
        let tree = rabbithole_svg::SvgTree::from_dom(doc, svg, &style_of)?;
        let bbox = Rect::new(0.0, 0.0, b.rect.w, b.rect.h);
        tree.render_mask(self.ctx.fonts, id, bbox, 1.0).map(Arc::new)
    }

    fn mask_items(&self, b: &LayoutBox) -> Option<Vec<DisplayItem>> {
        // `none` layers mask nothing; no image at all means no mask.
        if !b.style.mask_layers.iter().any(|l| !matches!(l.image, rabbithole_style::BackgroundImage::None)) || b.rect.is_empty() {
            return None;
        }
        let mut style = (*b.style).clone();
        style.background_layers = b.style.mask_layers.clone();
        style.background_color = Color::TRANSPARENT;
        style.background_image = None;
        let geom = BoxGeometry { border: b.rect, padding: b.padding_rect(), content: b.content_rect, radii: [(0.0, 0.0); 4], border_width: style.border_width, scrolled: None };
        let vp = Rect::new(self.ctx.page_scroll.0, self.ctx.page_scroll.1, self.ctx.viewport_width, self.ctx.viewport_height);
        // (Mask images are asked for with CORS and kept under keys of their
        // own.)
        let mut images = HashMap::new();
        for layer in b.style.mask_layers.iter() {
            layer.image.for_each_url(&mut |u| {
                if let Some(image) = self.ctx.background_images.get(&format!("{}{u}", crate::MASK_IMAGE_KEY_PREFIX)) {
                    images.insert(u.clone(), image.clone());
                }
            });
        }
        // Layers combined by other operators than `add`, read by their
        // luminance, or referencing an SVG `<mask>`, are rendered one by one.
        let layers = &b.style.mask_layers;
        let svg_masks: Vec<Option<Arc<rabbithole_gfx::Image>>> = layers.iter().map(|l| self.svg_mask_image(b, l)).collect();
        if layers.iter().any(|l| l.mask_composite != 0 || l.mask_mode == 2) || svg_masks.iter().any(Option::is_some) {
            let parts = layers.iter().zip(svg_masks).map(|(l, svg)| match svg {
                // (An SVG mask is read by luminance unless mask-mode says alpha.)
                Some(image) => {
                    let src = Rect::new(0.0, 0.0, image.width as f32, image.height as f32);
                    (vec![DisplayItem::Image { rect: b.rect, src, image, opacity: 1.0, zoom: b.style.effective_zoom, pixelated: false }], l.mask_composite, l.mask_mode != 1)
                }
                None => {
                    let mut one = style.clone();
                    one.background_layers = vec![l.clone()];
                    let mut tmp = DisplayList::default();
                    background::paint_backgrounds(&mut tmp, &geom, &one, &images, vp);
                    (tmp.items, l.mask_composite, l.mask_mode == 2)
                }
            }).collect();
            return Some(vec![DisplayItem::MaskComposite(parts)]);
        }
        let mut tmp = DisplayList::default();
        background::paint_backgrounds(&mut tmp, &geom, &style, &images, vp);
        Some(tmp.items)
    }

    /// The contents of a stacking context in CSS 2.1 Appendix E order
    /// (wrappers already pushed).
    fn paint_stacking_context_inner(&mut self, root: &'t LayoutBox) {
        let (inner, escaped) = self.split_clips.take().unwrap_or_default();
        let escapes_root = !Self::contains_absolute_descendants(root);

        // Collect deferred descendants. The root's own overflow clip
        // applies to them, except to absolutely positioned ones whose
        // containing block lies outside a non-positioned root.
        let mut deferred: Vec<Deferred<'t>> = Vec::new();
        let mut order = 0usize;
        let (flow_clips, abs_clips) = if root.clips_painted_contents() && !std::ptr::eq(root, self.root) {
            let pr = self.overflow_clip(root);
            let abs = if root.clips_collapsed_table_cell() || !escapes_root {
                vec![pr]
            } else {
                Vec::new()
            };
            (vec![pr], abs)
        } else {
            (Vec::new(), Vec::new())
        };
        self.collect_deferred(root, root.content_rect, &mut deferred, &mut order, &flow_clips, &abs_clips);
        let mut negative: Vec<&Deferred<'t>> = deferred.iter().filter(|d| d.z < 0).collect();
        let mut zero: Vec<&Deferred<'t>> = deferred.iter().filter(|d| d.z == 0).collect();
        let mut positive: Vec<&Deferred<'t>> = deferred.iter().filter(|d| d.z > 0).collect();
        negative.sort_by_key(|d| (d.z, d.order));
        zero.sort_by_key(|d| d.order);
        positive.sort_by_key(|d| (d.z, d.order));

        // Clips moved inside this group apply to each part they clip.
        let clips_of = |d: &Deferred<'t>| if d.escapes && escapes_root { &escaped } else { &inner };
        // 1. Background and borders of the root.
        let skip_bg = self.skip_root_bg && std::ptr::eq(root, self.root);
        if root.kind != BoxKind::Text {
            self.with_clips(&inner, |p| p.paint_background_and_border(root, skip_bg));
        }
        // 2. Negative z-index stacking contexts.
        for d in negative {
            self.with_clips(clips_of(d), |p| p.paint_deferred(d));
        }
        // 3–5. In-flow content (block backgrounds, floats, inline content).
        self.with_clips(&inner, |p| p.paint_contents(root));
        // 6. Positioned descendants with z-index auto / 0, in tree order.
        for d in zero {
            self.with_clips(clips_of(d), |p| p.paint_deferred(d));
        }
        // 7. Positive z-index stacking contexts.
        for d in positive {
            self.with_clips(clips_of(d), |p| p.paint_deferred(d));
        }
        // Outline is painted above everything of the element.
        self.with_clips(&inner, |p| p.paint_outline(root));
    }

    /// Paint a deferred box inside the overflow clips of its ancestors.
    fn paint_deferred(&mut self, d: &Deferred<'t>) {
        if d.elided {
            self.hits_only(|p| p.paint_deferred_box(d));
        } else {
            self.paint_deferred_box(d);
        }
    }

    fn paint_deferred_box(&mut self, d: &Deferred<'t>) {
        let saved = self.scope;
        if d.b.fixed && d.b.flow == Flow::Absolute {
            // `position: fixed`: painted in its stacking context's order,
            // in viewport coordinates (not scrolled, not clipped by
            // scrolling ancestors).
            self.list.push(DisplayItem::PushFixed);
            self.push_scope(HitScope::Fixed);
            let vp = Rect::new(0.0, 0.0, self.ctx.viewport_width, self.ctx.viewport_height);
            self.list.fixed_bounds.push(d.b.subtree_bounds());
            self.next3d = d.p3d;
            self.paint_fixed_context(d.b, vp);
            self.list.push(DisplayItem::PopFixed);
            self.scope = saved;
            return;
        }
        // A group (opacity, mask, blend) whose absolutely positioned
        // descendants escape some of its ancestors' clips: those clips move
        // inside the group, around the content they apply to (the group
        // still composites as one).
        let shared = match &d.abs_clips {
            Some(abs) if Self::forms_group(d.b) && Self::has_escaping_abs(d.b) => d.clips.iter().zip(abs).take_while(|(a, b)| a == b).count(),
            _ => d.clips.len(),
        };
        let outer = &d.clips[..shared];
        for r in outer {
            self.push_clip_edge(r);
        }
        // A padding-box clip and the content edge used by sticky insets
        // differ when the scroller has padding. A closer overflow:clip
        // still clips the result, without changing its scroll container.
        let saved_port = (self.sticky_scrollport, self.nested_port);
        if let Some(scroller) = d.scroller {
            self.sticky_scrollport = scroller.content_rect;
            self.nested_port = true;
        }
        self.next3d = d.p3d;
        if shared < d.clips.len() {
            let abs = d.abs_clips.as_deref().unwrap_or(&[]);
            self.split_clips = Some((d.clips[shared..].to_vec(), abs[shared.min(abs.len())..].to_vec()));
        }
        self.paint_stacking_context(d.b, d.cb);
        self.split_clips = None;
        (self.sticky_scrollport, self.nested_port) = saved_port;
        for _ in outer {
            self.list.push(DisplayItem::PopClip);
        }
        self.scope = saved;
    }

    fn paint_fixed_context(&mut self, root: &'t LayoutBox, viewport: Rect) {
        // The fixed subtree and its sticky descendants are both in
        // viewport coordinates. Page scroll cannot patch their offsets.
        let saved_port = (self.sticky_scrollport, self.nested_port);
        (self.sticky_scrollport, self.nested_port) = (viewport, true);
        self.paint_stacking_context(root, viewport);
        (self.sticky_scrollport, self.nested_port) = saved_port;
    }

    /// Does `b` paint as one composited group of its own (where clips
    /// can move inside without changing the result)?
    fn forms_group(b: &LayoutBox) -> bool {
        let (opacity, filters) = paint_effects(&b.style);
        filters.is_empty() && b.style.backdrop_filters.is_empty() && (opacity < 1.0 || b.style.mix_blend_mode != 0)
    }

    /// Has `b` absolutely positioned descendants whose containing block is
    /// outside it?
    fn has_escaping_abs(b: &LayoutBox) -> bool {
        if Self::contains_absolute_descendants(b) {
            return false;
        }
        b.children.iter().any(|c| (c.flow == Flow::Absolute && !c.fixed) || (c.flow != Flow::Absolute && Self::has_escaping_abs(c)))
    }

    fn contains_absolute_descendants(b: &LayoutBox) -> bool {
        b.is_positioned() || b.style.establishes_fixed_containing_block() || b.transform_matrix().is_some()
    }

    fn push_clip_edge(&mut self, e: &ClipEdge) {
        if let Some(shaped) = &e.shaped {
            let path = shaped.edge(e.rect);
            let poly = rabbithole_gfx::path::flatten(&path, &rabbithole_gfx::IDENTITY, 0.1);
            self.list.push(DisplayItem::PushClipPath { bounds: e.rect, clip: PaintClip::path(path, FillRule::NonZero, None), anchor: Point::new(shaped.border.x, shaped.border.y) });
            let index = self.hits.shapes.len() as u32;
            self.hits.shapes.push(HitClip::Path(poly, FillRule::NonZero));
            self.push_scope(HitScope::Shape { index, bounds: e.rect });
            return;
        }
        if background::has_radii(&e.radii) {
            self.list.push(DisplayItem::PushClipRounded(e.rect, e.radii));
            self.hits.rounded_clips.record(self.hits.scopes.len(), e.rect, e.radii);
        } else {
            self.list.push(DisplayItem::PushClip(e.rect));
        }
        self.push_scope(HitScope::Clip(e.rect));
    }

    /// Push `clips` (with their hit scopes) for `f`.
    fn with_clips(&mut self, clips: &[ClipEdge], f: impl FnOnce(&mut Self)) {
        if clips.is_empty() {
            return f(self);
        }
        let saved = self.scope;
        for r in clips {
            self.push_clip_edge(r);
        }
        f(self);
        for _ in clips {
            self.list.push(DisplayItem::PopClip);
        }
        self.scope = saved;
    }

    /// A top-layer element: its `::backdrop` over the whole viewport (it
    /// takes the clicks outside the element: they target the element, as
    /// in browsers), then the element as a stacking context of its own.
    fn paint_top_layer(&mut self, node: NodeId, b: &'t LayoutBox) {
        let saved = self.scope;
        let saved_bounds = self.bounds;
        self.list.push(DisplayItem::PushFixed);
        self.push_scope(HitScope::Fixed);
        let vp = Rect::new(0.0, 0.0, self.ctx.viewport_width, self.ctx.viewport_height);
        self.bounds = vp;
        let mut backdrop_hit = self.ctx.doc.is_modal(node);
        if let Some(bs) = crate::pseudo_style(self.ctx.styles, node, rabbithole_css::PseudoElement::Marker) {
            let visible = bs.display != rabbithole_style::Display::None && bs.visibility == Visibility::Visible;
            backdrop_hit = visible && bs.pointer_events != PointerEvents::None;
            if visible && !self.vt_hidden_backdrops.is_some_and(|h| h.contains(&node)) {
                // The backdrop is a positioned box (UA: `inset: 0`) the
                // author may size.
                let rect = crate::view_transition::abs_box(&bs, vp, None).border;
                let mut items = paint_detached_box(self.ctx, self.filter_resources, &bs, rect);
                let opacity = paint_effects(&bs).0;
                if opacity < 1.0 && !items.is_empty() {
                    items.insert(0, DisplayItem::PushLayer(vp));
                    items.push(DisplayItem::PopLayer(opacity));
                }
                self.list.items.extend(items);
            }
        }
        if backdrop_hit { self.record_hit(vp, Some(node)); }
        self.list.fixed_bounds.push(vp);
        if b.fixed && b.flow == Flow::Absolute {
            self.paint_fixed_context(b, vp);
        } else {
            // Not fixed (author styles): painted where it is, still on top.
            self.list.push(DisplayItem::PopFixed);
            self.scope = saved;
            self.bounds = saved_bounds;
            self.paint_stacking_context(b, saved_bounds);
            self.list.push(DisplayItem::PushFixed);
        }
        self.list.push(DisplayItem::PopFixed);
        self.bounds = saved_bounds;
        self.scope = saved;
    }

    fn pop_wrappers(&mut self, matrix: bool, translate: bool) {
        if matrix {
            self.list.push(DisplayItem::PopTransform);
        }
        if translate {
            self.list.push(DisplayItem::PopTransform);
        }
    }

    /// Walk `b`'s subtree collecting positioned boxes and stacking contexts
    /// that belong to the current stacking context. Does not enter boxes
    /// that are themselves deferred.
    fn collect_deferred(&mut self, b: &'t LayoutBox, cb: Rect, out: &mut Vec<Deferred<'t>>, order: &mut usize, flow_clips: &[ClipEdge], abs_clips: &[ClipEdge]) {
        let saved3d = self.child3d;
        if b.kind != BoxKind::AnonymousBlock {
            self.child3d = self.parent3d_of(b);
        }
        let saved_scroller = self.collecting_scroller;
        if b.scroll_container && !std::ptr::eq(b, self.root) {
            self.collecting_scroller = Some(b);
        }
        let begin = out.len();
        self.collect_deferred_in(b, cb, out, order, flow_clips, abs_clips);
        if begin < out.len() && b.inline_overflow.is_some() {
            self.elide_deferred(b, &mut out[begin..]);
        }
        self.collecting_scroller = saved_scroller;
        self.child3d = saved3d;
    }

    /// The 3D parent `b` is for its children (0 = none).
    fn parent3d_of(&mut self, b: &LayoutBox) -> u32 {
        let Some(t) = b.style.transform3d.as_deref() else { return 0 };
        if t.perspective.is_none() && !t.preserve_3d {
            return 0;
        }
        let p = Parent3d { perspective: b.child_perspective(), preserve: b.style.preserves_3d(), node: b.node };
        if p.perspective.is_none() && !p.preserve {
            return 0;
        }
        self.parents3d.push(p);
        self.parents3d.len() as u32
    }

    fn collect_deferred_in(&mut self, b: &'t LayoutBox, cb: Rect, out: &mut Vec<Deferred<'t>>, order: &mut usize, flow_clips: &[ClipEdge], abs_clips: &[ClipEdge]) {
        let cb_for_children = if b.is_positioned() { b.padding_rect() } else { cb };
        let flow_cb = b.flow_containing_block(self.flow_cb);
        let saved_flow_cb = std::mem::replace(&mut self.flow_cb, flow_cb);
        for c in &b.children {
            if self.hoisted.contains(&(c as *const LayoutBox as usize)) || c.clamped && c.is_positioned() || c.is_fully_collapsed_table_cell() {
                continue;
            }
            let deferred = c.is_positioned() || c.is_stacking_context() || c.flow == Flow::Absolute;
            // After a line-clamp point only absolutely positioned boxes
            // whose containing block is outside the clamped boxes show.
            if (self.in_clamped || c.clamped) && deferred && c.flow != Flow::Absolute {
                continue;
            }
            if deferred && !self.listed.insert(c as *const LayoutBox as usize) {
                continue;
            }
            let saved_clamped = self.in_clamped;
            self.in_clamped |= c.clamped;
            if c.fixed && c.flow == Flow::Absolute {
                *order += 1;
                out.push(Deferred { z: c.style.z_index.unwrap_or(0), order: *order, b: c, cb: self.bounds, scroller: None, clips: Vec::new(), abs_clips: None, escapes: false, elided: false, p3d: self.child3d });
                continue;
            }
            if deferred {
                *order += 1;
                let cb_rect = if c.flow == Flow::Absolute { cb_for_children } else { flow_cb };
                let clips = if c.flow == Flow::Absolute { abs_clips.to_vec() } else { flow_clips.to_vec() };
                out.push(Deferred {
                    z: Self::z_index(b, c),
                    order: *order,
                    b: c,
                    cb: cb_rect,
                    scroller: self.collecting_scroller,
                    clips: clips.clone(),
                    // The clips of absolutely positioned descendants whose
                    // containing block is outside it (see `paint_deferred`).
                    abs_clips: (c.flow != Flow::Absolute && flow_clips != abs_clips).then(|| abs_clips.to_vec()),
                    escapes: c.flow == Flow::Absolute,
                    elided: false,
                    p3d: self.child3d,
                });
                if Self::is_pseudo_stacking(c) {
                    let mut inner = clips;
                    if c.clips_painted_contents() {
                        inner.push(self.overflow_clip(c));
                    }
                    let before = out.len();
                    self.collect_hoisted(c, c.padding_rect(), out, order, &inner, &inner);
                    if c.clips_painted_contents() {
                        self.clip_deferred_by_pieces(c, &mut out[before..], inner.len() - 1);
                    }
                }
            } else if c.clips_painted_contents() {
                // A non-positioned clipping box clips in-flow (relative,
                // sticky, stacking) descendants but not absolutely
                // positioned ones (their containing block is outside it).
                let rect = self.overflow_clip(c);
                let mut fc = flow_clips.to_vec();
                fc.push(rect);
                let collapse_clip: Vec<_> = if c.clips_collapsed_table_cell() {
                    abs_clips.iter().copied().chain(std::iter::once(rect)).collect()
                } else {
                    Vec::new()
                };
                let absolute = if collapse_clip.is_empty() { abs_clips } else { &collapse_clip };
                let before = out.len();
                self.collect_deferred(c, cb_for_children, out, order, &fc, absolute);
                self.clip_deferred_by_pieces(c, &mut out[before..], fc.len() - 1);
            } else {
                self.collect_deferred(c, cb_for_children, out, order, flow_clips, abs_clips);
            }
            self.in_clamped = saved_clamped;
            self.flow_cb = flow_cb;
        }
        self.flow_cb = saved_flow_cb;
    }

    /// A positioned box with `z-index: auto`: painted like a stacking
    /// context, but it is not one (CSS 2.1 Appendix E).
    fn is_pseudo_stacking(c: &LayoutBox) -> bool {
        c.is_positioned() && !c.is_stacking_context() && !(c.fixed && c.flow == Flow::Absolute) && c.style.position != rabbithole_style::Position::Sticky
    }

    /// Inside a positioned `z-index: auto` box `b`: collect the descendant
    /// stacking contexts with a non-zero z-index, which belong to the
    /// enclosing stacking context (a `z-index: 1` flex item inside a
    /// `position: relative` wrapper must paint, and take clicks, above a
    /// later absolutely positioned sibling of that wrapper). Descendants
    /// with z-index auto / 0 keep painting inside `b`: in tree order that
    /// is the same place.
    fn collect_hoisted(&mut self, b: &'t LayoutBox, cb: Rect, out: &mut Vec<Deferred<'t>>, order: &mut usize, flow_clips: &[ClipEdge], abs_clips: &[ClipEdge]) {
        let saved3d = self.child3d;
        if b.kind != BoxKind::AnonymousBlock {
            self.child3d = self.parent3d_of(b);
        }
        let saved_scroller = self.collecting_scroller;
        if b.scroll_container && !std::ptr::eq(b, self.root) {
            self.collecting_scroller = Some(b);
        }
        let begin = out.len();
        self.collect_hoisted_in(b, cb, out, order, flow_clips, abs_clips);
        if begin < out.len() && b.inline_overflow.is_some() {
            self.elide_deferred(b, &mut out[begin..]);
        }
        self.collecting_scroller = saved_scroller;
        self.child3d = saved3d;
    }

    fn collect_hoisted_in(&mut self, b: &'t LayoutBox, cb: Rect, out: &mut Vec<Deferred<'t>>, order: &mut usize, flow_clips: &[ClipEdge], abs_clips: &[ClipEdge]) {
        let cb_for_children = if b.is_positioned() { b.padding_rect() } else { cb };
        for c in &b.children {
            if self.hoisted.contains(&(c as *const LayoutBox as usize)) || c.clamped || c.is_fully_collapsed_table_cell() {
                // Already taken by an outer stacking context.
                continue;
            }
            if c.fixed && c.flow == Flow::Absolute {
                if c.style.z_index.unwrap_or(0) != 0 {
                    *order += 1;
                    self.hoisted.insert(c as *const LayoutBox as usize);
                    out.push(Deferred { z: c.style.z_index.unwrap_or(0), order: *order, b: c, cb: self.bounds, scroller: None, clips: Vec::new(), abs_clips: None, escapes: false, elided: false, p3d: self.child3d });
                }
                continue;
            }
            let deferred = Self::is_deferred(c);
            let clips = if c.flow == Flow::Absolute { abs_clips } else { flow_clips };
            if deferred && c.is_stacking_context() {
                let z = Self::z_index(b, c);
                if z != 0 {
                    *order += 1;
                    self.hoisted.insert(c as *const LayoutBox as usize);
                    let cb_rect = if c.flow == Flow::Absolute { cb_for_children } else { b.content_rect };
                    out.push(Deferred { z, order: *order, b: c, cb: cb_rect, scroller: self.collecting_scroller, clips: clips.to_vec(), abs_clips: None, escapes: false, elided: false, p3d: self.child3d });
                }
            } else if deferred {
                if Self::is_pseudo_stacking(c) {
                    let mut inner = clips.to_vec();
                    if c.clips_painted_contents() {
                        inner.push(self.overflow_clip(c));
                    }
                    self.collect_hoisted(c, c.padding_rect(), out, order, &inner, &inner);
                }
            } else if c.clips_painted_contents() {
                let rect = self.overflow_clip(c);
                let mut fc = flow_clips.to_vec();
                fc.push(rect);
                let collapse_clip: Vec<_> = if c.clips_collapsed_table_cell() {
                    abs_clips.iter().copied().chain(std::iter::once(rect)).collect()
                } else {
                    Vec::new()
                };
                let absolute = if collapse_clip.is_empty() { abs_clips } else { &collapse_clip };
                self.collect_hoisted(c, cb_for_children, out, order, &fc, absolute);
            } else {
                self.collect_hoisted(c, cb_for_children, out, order, flow_clips, abs_clips);
            }
        }
    }

    /// The used `z-index` of `c` (a child of `b`): it applies to
    /// positioned boxes and to flex and grid items only (CSS 2.1 §9.9.1,
    /// Flexbox §4.3, Grid §9.5).
    fn z_index(b: &LayoutBox, c: &LayoutBox) -> i32 {
        if c.is_positioned() || matches!(b.formatting, Formatting::Flex | Formatting::Grid) {
            c.style.z_index.unwrap_or(0)
        } else {
            0
        }
    }

    fn is_deferred(c: &LayoutBox) -> bool {
        c.is_positioned() || c.is_stacking_context() || c.flow == Flow::Absolute
    }

    /// Paint the in-flow contents of `b` (not its own background) in tree
    /// order, skipping deferred boxes.
    fn paint_contents(&mut self, b: &'t LayoutBox) {
        // CSS 2.1 Appendix E, steps 4-7 for the in-flow subtree: first the
        // backgrounds of all block-level descendants, then floats, then
        // inline content. (A later block's background must not cover an
        // earlier float's content, e.g. a floated toolbar of links followed
        // by a full-width sibling.)
        self.paint_phase(b, Phase::Backgrounds);
        self.paint_phase(b, Phase::Floats);
        self.paint_phase(b, Phase::Content);
    }

    /// One painting phase over `b`'s in-flow, non-deferred subtree (`b`'s
    /// own background is painted by the caller).
    fn paint_phase(&mut self, b: &'t LayoutBox, phase: Phase) {
        let table_scope = (phase == Phase::Backgrounds && b.formatting == Formatting::Table)
            .then(|| self.column_background_table.replace(b));
        let collapsed_border_start = (table_scope.is_some() && Self::table_border_layer(b))
            .then_some(self.collapsed_cell_borders.len());
        if phase == Phase::Content {
            if let Some(m) = b.marker.as_ref().filter(|_| b.style.visibility != Visibility::Hidden) {
                // An outside marker is hit as its list item (CSS Pseudo 4:
                // events on a pseudo-element target its element). Its box is
                // as tall as a line, centred on the middle of the text.
                if b.style.pointer_events != PointerEvents::None {
                    let height = if m.height > 0.0 { m.height } else { b.style.line_height.unwrap_or(m.size * 1.15) };
                    let top = if m.height > 0.0 { m.baseline - m.height } else { m.baseline - m.size * 0.3 - height / 2.0 };
                    self.record_hit(Rect::new(m.x, top, m.width, height), b.node);
                }
                if let Some(image) = b.style.list_style_image.as_deref().filter(|_| b.marker_image.is_some()) {
                    let rect = Rect::new(m.x, m.baseline - m.height, m.width, m.height);
                    background::paint_marker(self.list, rect, &b.style, image, self.ctx.background_images);
                } else {
                    self.list.push(DisplayItem::Text {
                        x: m.x,
                        y: m.baseline,
                        font: m.font,
                        size: m.size,
                        color: m.color,
                        text: m.text.to_string(),
                        letter_spacing: 0.0,
                        word_spacing: 0.0,
                        shadows: Box::default(),
                        stroke: None,
                        small_caps: false,
                        oblique: false,
                    });
                }
            }
            if b.kind == BoxKind::Image {
                // A replaced element's content is clipped to its
                // `border-shape` (its overflow clip).
                let shaped = b.style.border_shape.is_some() && self.push_border_shape(b, box_radii(b), false);
                self.paint_image_box(b);
                if shaped {
                    self.list.push(DisplayItem::PopClip);
                }
            }
        }
        let clip = b.clips_painted_contents();
        let saved_scope = if clip { Some(self.push_clip(b)) } else { None };
        let span = if clip { self.open_scroller(b) } else { None };
        // `border-shape` also shapes the overflow clip.
        let shape_clip = clip && b.style.border_shape.is_some() && self.push_border_shape(b, box_radii(b), false);
        if phase == Phase::Floats {
            let groups = self.inline_opacity_roots(b);
            for &r in &groups {
                if !b.lines.iter().flat_map(|l| l.fragments.iter()).any(|f| self.in_inline(f.node, r, b)) {
                    self.paint_inline_group(b, r);
                }
            }
            for c in b.children.iter().filter(|c| c.flow.is_float() && !Self::is_deferred(c) && !c.clamped) {
                if groups.iter().any(|&r| self.in_inline(c.node, r, b)) {
                    continue;
                }
                self.paint_float_or_atomic(c);
            }
        }
        if matches!(b.formatting, Formatting::Grid | Formatting::Flex) && b.lines.is_empty() {
            // Grid and flex items paint as inline blocks in order-modified
            // document order (Grid2 §6.5, Grid3 §2, Flexbox §4.3). Ink can
            // overlap disjoint areas. Positioned descendants stay with the
            // enclosing context.
            if phase == Phase::Content {
                let mut ordered = Vec::new();
                let children = if b.children.windows(2).any(|pair| pair[0].style.order > pair[1].style.order) {
                    ordered.extend(b.children.iter());
                    ordered.sort_by_key(|c| c.style.order);
                    None
                } else {
                    Some(b.children.iter())
                };
                for c in children.into_iter().flatten().chain(ordered).filter(|c| {
                    c.flow == Flow::InFlow && !Self::is_deferred(c) && !c.clamped
                }) {
                    if c.kind != BoxKind::Text {
                        self.paint_background_and_border(c, false);
                    }
                    self.paint_contents(c);
                    self.paint_outline(c);
                }
            }
        } else if b.lines.is_empty() {
            for c in b.children.iter().filter(|c| c.flow == Flow::InFlow && !Self::is_deferred(c) && !c.clamped) {
                if c.is_fully_collapsed_table_cell() {
                    continue;
                }
                if phase == Phase::Backgrounds && c.kind != BoxKind::Text {
                    self.paint_background_and_border(c, false);
                }
                self.paint_phase(c, phase);
                if phase == Phase::Content {
                    self.paint_outline(c);
                }
            }
        } else if phase == Phase::Content {
            self.paint_lines(b);
        }
        if shape_clip {
            self.list.push(DisplayItem::PopClip);
        }
        if let Some(k) = span {
            let end = self.list.items.len();
            // The background, float and content phases each open a clip.
            // An empty phase has no tiles to move. Keep its clip items and
            // discard just the last, still-open span, preserving all indices.
            if self.list.scrollers[k].item + 1 == end && k + 1 == self.list.scrollers.len() {
                self.list.scrollers.pop();
            } else {
                self.list.scrollers[k].end = end;
            }
        }
        if let Some(saved) = saved_scope {
            self.pop_clip(saved);
        }
        if let Some(start) = collapsed_border_start {
            self.paint_table_border_layer(b, start);
        }
        if let Some(previous) = table_scope {
            self.column_background_table = previous;
        }
    }

    /// Floats and atomic inline-level boxes paint atomically (as if they
    /// were stacking contexts with z-index 0 that don't capture positioned
    /// descendants — approximated by a full stacking context).
    /// The glyphs of a box's text (and its in-flow descendants'), opaque,
    /// as a layer mask for `background-clip: text`.
    fn text_mask_items(&mut self, b: &'t LayoutBox) -> Vec<DisplayItem> {
        let start = self.list.items.len();
        let (hits, scopes, scope) = (self.hits.entries.len(), self.hits.scopes.len(), self.scope);
        let (summaries, svgs) = (self.hits.details_summaries.len(), self.hits.svg_roots.len());
        let passive = self.hits.passive_frames.len();
        // (Painting the contents again must not leave their nested
        // stacking contexts marked as painted.)
        let listed = std::mem::take(&mut self.listed);
        self.paint_phase(b, Phase::Floats);
        self.paint_phase(b, Phase::Content);
        // Descendants that form stacking contexts or are positioned paint
        // later in their own order, but their glyphs belong to the mask too.
        let mut deferred: Vec<Deferred<'t>> = Vec::new();
        let mut order = 0usize;
        self.collect_deferred(b, b.content_rect, &mut deferred, &mut order, &[], &[]);
        for d in deferred.iter().filter(|d| !(d.b.fixed && d.b.flow == Flow::Absolute)) {
            self.paint_deferred(d);
        }
        self.listed = listed;
        self.hits.entries.truncate(hits);
        self.hits.details_summaries.truncate(summaries);
        self.hits.svg_roots.truncate(svgs);
        self.hits.passive_frames.truncate(passive);
        self.hits.scopes.truncate(scopes);
        self.hits.rounded_boxes.truncate(hits);
        self.hits.rounded_clips.truncate(scopes);
        self.scope = scope;
        self.forget_scrollers(start);
        self.forget_runs(start);
        let mut out = Vec::new();
        for it in self.list.items.drain(start..) {
            mask_glyphs(it, &mut out);
        }
        out
    }

    /// The glyphs (opaque) of a line's text fragments inside the inline
    /// element `node`, as a layer mask for its `background-clip: text`.
    fn inline_text_mask(&self, line: &crate::tree::LineBox, node: Option<NodeId>) -> Vec<DisplayItem> {
        let Some(node) = node else { return Vec::new() };
        let doc = self.ctx.doc;
        let inside = |t: NodeId| {
            let mut p = doc.flat_parent(t).or_else(|| doc.parent(t));
            while let Some(n) = p {
                if n == node {
                    return true;
                }
                p = doc.flat_parent(n).or_else(|| doc.parent(n));
            }
            false
        };
        line.fragments
            .iter()
            .filter_map(|g| match &g.kind {
                FragmentKind::Text { text, font, size, letter_spacing, word_spacing, hidden: false, small_caps, oblique, src, .. }
                    if crate::tree::text_src(*src).is_some_and(inside) =>
                {
                    Some(DisplayItem::Text {
                        x: g.rect.x,
                        y: g.baseline,
                        font: *font,
                        size: *size,
                        color: Color::BLACK,
                        text: text.to_string(),
                        letter_spacing: *letter_spacing,
                        word_spacing: *word_spacing,
                        shadows: Box::default(),
                        stroke: None,
                        small_caps: *small_caps,
                        oblique: *oblique,
                    })
                }
                _ => None,
            })
            .collect()
    }

    fn paint_float_or_atomic(&mut self, c: &'t LayoutBox) {
        self.paint_stacking_context(c, c.content_rect);
    }

    // -------------------------------------------------------- backgrounds

    fn append_table_clip(path: &mut Vec<PathSeg>, area: Rect) {
        path.push(PathSeg::MoveTo(Point::new(area.x, area.y)));
        path.push(PathSeg::LineTo(Point::new(area.right(), area.y)));
        path.push(PathSeg::LineTo(Point::new(area.right(), area.bottom())));
        path.push(PathSeg::LineTo(Point::new(area.x, area.bottom())));
        path.push(PathSeg::Close);
    }

    /// Bounds of the visible cells a table part paints through when
    /// borders are separate. Background positioning stays on the part box.
    fn table_part_background_clip(&self, b: &LayoutBox, rect: Rect) -> Option<Vec<PathSeg>> {
        if crate::table::is_column(b) {
            let table = self.column_background_table?;
            let TablePaint::ColumnBackgrounds(layers) = table.table_paint.as_deref()? else { return None };
            let layer = layers.iter().find(|layer| {
                let part = &table.children[layer.path.0];
                let part = layer.path.1.map_or(part, |child| &part.children[child]);
                std::ptr::eq(part, b)
            })?;
            let mut path = Vec::new();
            for clip in &layer.clips {
                Self::append_table_clip(&mut path, clip.translate(rect.x, rect.y));
            }
            return Some(path);
        }
        let rows = if b.kind == BoxKind::TableRow {
            std::slice::from_ref(b)
        } else if crate::table::is_row_group(b) {
            b.children.as_slice()
        } else {
            return None;
        };
        let mut cells = rows.iter().filter(|row| row.kind == BoxKind::TableRow)
            .flat_map(|row| row.children.iter().filter(|cell| cell.kind == BoxKind::TableCell));
        if b.style.border_spacing == (0.0, 0.0) {
            // An empty row or group can reserve space without any cells
            // through which to paint its background.
            return cells.next().is_none().then(Vec::new);
        }
        let mut path = Vec::new();
        for cell in cells {
            if cell.style.empty_cells_hide && crate::table::cell_is_empty(cell) {
                continue;
            }
            let area = rect.intersect(&cell.rect);
            if !area.is_empty() {
                Self::append_table_clip(&mut path, area);
            }
        }
        Some(path)
    }

    /// Paint the backgrounds of `geom` (logical, in a vertical subtree)
    /// in the physical space of the subtree's horizontal ancestor.
    #[cold]
    #[inline(never)]
    fn paint_unturned_backgrounds(&mut self, geom: &BoxGeometry, style: &rabbithole_style::ComputedStyle, vp: Rect) {
        let Some(m) = self.wm_m else { return };
        let Some(inv) = crate::tree::invert_matrix(m) else { return };
        let mut color = style.clone();
        color.background_image = None;
        // The last layer's clip still applies to the colour.
        color.background_layers = style.background_layers.last().map(|l| rabbithole_style::BackgroundLayer { image: rabbithole_style::BackgroundImage::None, ..l.clone() }).into_iter().collect();
        background::paint_backgrounds(self.list, geom, &color, self.ctx.background_images, vp);
        let map = |r: Rect| rabbithole_gfx::path::transform_rect_bounds(&m, r);
        let (border, padding, content) = (map(geom.border), map(geom.padding), map(geom.content));
        // Corners [tl, tr, br, bl]: each logical corner lands on a physical
        // one, with its radii's axes swapped.
        let mut radii = geom.radii;
        let corners = [(geom.border.x, geom.border.y), (geom.border.right(), geom.border.y), (geom.border.right(), geom.border.bottom()), (geom.border.x, geom.border.bottom())];
        let (cx, cy) = (border.x + border.w / 2.0, border.y + border.h / 2.0);
        for (i, (x, y)) in corners.into_iter().enumerate() {
            let (px, py) = crate::tree::map_point(m, x, y);
            let j = match (px > cx, py > cy) {
                (false, false) => 0,
                (true, false) => 1,
                (true, true) => 2,
                (false, true) => 3,
            };
            radii[j] = (geom.radii[i].1, geom.radii[i].0);
        }
        let border_width = rabbithole_style::Edges { top: padding.y - border.y, right: border.right() - padding.right(), bottom: border.bottom() - padding.bottom(), left: padding.x - border.x };
        let pgeom = BoxGeometry { border, padding, content, radii, border_width, scrolled: None };
        let mut images = style.clone();
        images.background_color = Color::TRANSPARENT;
        self.list.push(DisplayItem::PushTransform(inv));
        background::paint_backgrounds(self.list, &pgeom, &images, self.ctx.background_images, vp);
        self.list.push(DisplayItem::PopTransform);
    }

    fn paint_background_and_border(&mut self, b: &'t LayoutBox, skip_bg: bool) {
        let in_flow_block = b.node.filter(|_| !self.ctx.doc.shadow_roots.is_empty()
            && b.flow == Flow::InFlow && matches!(b.kind, BoxKind::Block | BoxKind::Table));
        if let Some(p) = b.col_pieces.as_deref().filter(|_| self.piece_geom.is_none()) {
            // Broken across columns: each fragment is a slice of the
            // unfragmented box (`box-decoration-break: slice`).
            for (index, piece) in p.pieces.iter().enumerate() {
                if let Some(node) = in_flow_block {
                    self.record_inline_shadow_hosts(piece.rect, node, &[]);
                }
                if b.style.visibility != Visibility::Hidden && b.style.pointer_events != PointerEvents::None {
                    self.record_box_hit(piece.rect, b, [(0.0, 0.0); 4]);
                }
                if b.style.visibility == Visibility::Hidden || !self.visible(&piece.rect) {
                    continue;
                }
                // (Unclipped across the column: shadows and outsets.)
                let clone = b.style.box_decoration_clone;
                let geom = if clone {
                    // Each fragment is a box of its own, with all its
                    // borders, padding and shadows.
                    let border = Rect::new(p.border.x, piece.rect.y - piece.dy, p.border.w, piece.rect.h);
                    let inset = |outer: Rect, inner: Rect| {
                        let (left, top) = (inner.x - outer.x, inner.y - outer.y);
                        let (right, bottom) = (outer.right() - inner.right(), outer.bottom() - inner.bottom());
                        Rect::new(border.x + left, border.y + top, (border.w - left - right).max(0.0), (border.h - top - bottom).max(0.0))
                    };
                    (border, inset(p.border, p.padding), inset(p.border, p.content))
                } else {
                    // The box's own start and end are not cuts: its shadows
                    // spill past them.
                    let shadowed = !b.style.box_shadow.is_empty();
                    let above = if shadowed && index == 0 { 1.0e4 } else { 0.0 };
                    let below = if shadowed && index + 1 == p.pieces.len() { 1.0e4 } else { 0.0 };
                    let clip = Rect::new(piece.rect.x - 1.0e4, piece.rect.y - above, piece.rect.w + 2.0e4, piece.rect.h + above + below);
                    self.list.push(DisplayItem::PushClip(clip));
                    (p.border, p.padding, p.content)
                };
                self.list.push(DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, piece.dx, piece.dy]));
                self.piece_geom = Some(geom);
                self.paint_background_and_border(b, skip_bg);
                self.piece_geom = None;
                self.list.push(DisplayItem::PopTransform);
                if !clone {
                    self.list.push(DisplayItem::PopClip);
                }
            }
            return;
        }
        let pieced = self.piece_geom.is_some();
        if !pieced {
            if let Some(node) = in_flow_block {
                self.record_inline_shadow_hosts(b.rect, node, &[]);
            }
        }
        let style = &b.style;
        let rect = self.piece_geom.map_or(b.rect, |g| g.0);
        // The canvas background's images, positioned against the root.
        if !pieced && std::ptr::eq(b, self.root) {
            if let Some(src) = self.canvas_source {
                let g = BoxGeometry { border: rect, padding: b.padding_rect(), content: b.content_rect, radii: [(0.0, 0.0); 4], border_width: style.border_width, scrolled: None };
                let vp = Rect::new(self.ctx.page_scroll.0, self.ctx.page_scroll.1, self.ctx.viewport_width, self.ctx.viewport_height);
                background::paint_canvas_layers(self.list, &g, &src.style, self.ctx.background_images, vp, self.bounds);
            }
        }
        // A body whose background went to the canvas paints none.
        let skip_bg = skip_bg || (self.propagated_body != 0 && self.propagated_body == b as *const LayoutBox as usize);
        let visible = pieced || self.visible(&rect);
        let hit = !pieced && style.pointer_events != PointerEvents::None && b.node.is_some();
        // (An empty box still casts the shadows its spread and blur size.)
        let empty = rect.is_empty() && style.box_shadow.iter().all(|s| s.inset || (s.spread <= 0.0 && s.blur <= 0.0));
        if style.visibility == Visibility::Hidden || empty || (!visible && !hit) {
            return;
        }
        let mut shaped_radii = crate::background::box_radii_in(b, rect);
        if crate::widgets::native_rounding(b, self.ctx) {
            shaped_radii = [(2.0, 2.0); 4];
        }
        let radii = background::round_corners(style, shaped_radii);
        if hit {
            // The border edge limits the box itself, not overflowing
            // descendants. Their padding-edge clip is recorded separately.
            self.record_box_hit(rect, b, if style.border_shape.is_none() { shaped_radii } else { [(0.0, 0.0); 4] });
        }
        if !visible {
            return;
        }
        // A scroll container's scrolled padding box (`background-attachment:
        // local` positions against its scrollable overflow area).
        // The overflow area starts at the far edge in right-to-left flow and in
        // reversed flex containers, where the scroll offset counts from there.
        let scrolled = b.scroll_container.then(|| {
            let p = b.padding_rect();
            let (far_x, far_y) = crate::block::scroll_origin_far_sides(&b.style);
            let (w, h) = (b.scroll_width.max(p.w), b.scroll_height.max(p.h));
            let x = if far_x { p.right() - w } else { p.x };
            let y = if far_y { p.bottom() - h } else { p.y };
            Rect::new(x - b.scroll_offset.0, y - b.scroll_offset.1, w, h)
        });
        let geom = BoxGeometry {
            border: rect,
            padding: self.piece_geom.map_or_else(|| b.padding_rect(), |g| g.1),
            content: self.piece_geom.map_or(b.content_rect, |g| g.2),
            radii,
            border_width: style.border_width,
            scrolled,
        };
        let vp = Rect::new(self.ctx.page_scroll.0, self.ctx.page_scroll.1, self.ctx.viewport_width, self.ctx.viewport_height);
        let widget = crate::widgets::widget(b, self.ctx);
        // With `border-shape`, shadows follow the edges of the shaped border.
        let shape_geom = style.border_shape.as_deref().and_then(|s| Self::border_shape_geometry(b, s, &geom));
        let shaped_box = if style.box_shadow.is_empty() || style.border_shape.is_some() { None } else { background::ShapedBox::new(style, rect, shaped_radii) };
        match &shaped_box {
            Some(s) => s.paint_shadows(self.list, geom.padding, &style.box_shadow, false),
            None => background::paint_box_shadows(self.list, shape_geom.as_ref().unwrap_or(&geom), &style.box_shadow, false),
        }
        // `corner-shape`: the background and border are clipped to the
        // shape. `border-shape`: the background is, and the border follows.
        let mut shaped = self.push_border_shape(b, shaped_radii, true);
        // A border along shaped corners. An opaque one is painted first, as
        // the whole shape, with the backgrounds over it inside its inner
        // edge (no background shows through the antialiased edges).
        let shaped_border = if shaped && style.has_visible_border() && style.border_image.is_none() { self.shaped_border(b, shaped_radii) } else { None };
        // (Only under a background that covers it: a color inside the
        // padding box at least.)
        let covered = || style.background_color.a == 255 && background::color_area(style) != rabbithole_style::BoxArea::ContentBox
            && !style.background_layers.iter().any(|l| l.clip_text || l.clip_border_area);
        let border_first = shaped_border.as_ref().is_some_and(|sb| sb.2.a == 255) && widget.is_none() && !skip_bg && covered();
        if let Some((_, inner, color)) = shaped_border.as_ref().filter(|_| border_first) {
            self.list.push(DisplayItem::Rect { rect, color: *color, radius: 0.0 });
            self.list.push(DisplayItem::PushClipPath { bounds: rect, clip: PaintClip::path(inner.clone(), FillRule::NonZero, None), anchor: Point::new(rect.x, rect.y) });
        }
        if let Some(crate::widgets::Widget::Replace(items)) = widget {
            // Native checkbox / radio / slider / progress / meter.
            for it in items {
                self.list.push(it);
            }
            if shaped {
                self.list.push(DisplayItem::PopClip);
            }
            return;
        }
        let table_clip = if !skip_bg && !pieced && !style.border_collapse
            && (!style.background_color.is_transparent() || style.background_image.is_some() || !style.background_layers.is_empty())
        {
            self.table_part_background_clip(b, rect)
        } else {
            None
        };
        let skip_bg = skip_bg || table_clip.as_ref().is_some_and(Vec::is_empty);
        let clipped_table_part = table_clip.is_some() && !skip_bg;
        if let Some(path) = table_clip.filter(|_| clipped_table_part) {
            self.list.push(DisplayItem::PushClipPath { bounds: rect, clip: PaintClip::path(path, FillRule::NonZero, None), anchor: Point::new(rect.x, rect.y) });
        }
        if !skip_bg && style.background_layers.iter().any(|l| l.clip_text || l.clip_border_area) {
            // `background-clip: text` / `border-area`: those layers (and the
            // color when the last layer is one) show only through the glyphs
            // or the painted border. (Mixing both kinds masks by the first.)
            let (boxed, texty, by_text) = split_masked_backgrounds(style);
            background::paint_backgrounds(self.list, &geom, &boxed, self.ctx.background_images, vp);
            // The border of a `border-shape` lies around the shape that clips
            // the other backgrounds, and may leave the border box: those
            // layers repeat over all of it.
            let ring = style.border_shape.as_deref().filter(|_| !by_text && shaped && !clipped_table_part).map(|s| Self::border_shape_ring(b, s));
            if let Some(ring) = ring {
                self.list.push(DisplayItem::PopClip);
                if let Some((bounds, clip, _)) = ring {
                    self.list.push(DisplayItem::PushClipPath { bounds, clip, anchor: Point::new(b.rect.x, b.rect.y) });
                    if !texty.background_color.is_transparent() {
                        self.list.push(DisplayItem::Rect { rect: bounds, color: texty.background_color, radius: 0.0 });
                    }
                    background::paint_canvas_layers(self.list, &geom, &texty, self.ctx.background_images, vp, bounds);
                    self.list.push(DisplayItem::PopClip);
                }
                shaped = self.push_border_shape(b, shaped_radii, true);
            } else {
                let mask = if by_text {
                    self.text_mask_items(b)
                } else {
                    // The border's painted shape (styles, widths, radii), opaque.
                    let bw = style.border_width;
                    let bs = style.border_style;
                    match background::ShapedBox::new(style, rect, shaped_radii).filter(|_| style.border_shape.is_none()) {
                        Some(s) => {
                            let mut ring = s.edge(rect);
                            ring.extend(s.edge(geom.padding));
                            let mut mask = DisplayList::default();
                            s.clipped(&mut mask, rect, ring, FillRule::EvenOdd, |l| l.push(DisplayItem::Border { rect, widths: [bw.top, bw.right, bw.bottom, bw.left], colors: [Color::BLACK; 4], styles: [bs.top, bs.right, bs.bottom, bs.left], radii: [(0.0, 0.0); 4] }));
                            mask.items
                        }
                        None => vec![DisplayItem::Border { rect, widths: [bw.top, bw.right, bw.bottom, bw.left], colors: [Color::BLACK; 4], styles: [bs.top, bs.right, bs.bottom, bs.left], radii: geom.radii }],
                    }
                };
                self.list.push(DisplayItem::PushLayer(rect));
                background::paint_backgrounds(self.list, &geom, &texty, self.ctx.background_images, vp);
                self.list.push(DisplayItem::LayerMask(mask));
                self.list.push(DisplayItem::PopLayer(1.0));
            }
        } else if !skip_bg && self.wm_m.is_some_and(|m| m[0] == 0.0) && style.layout_transposed && (style.background_image.is_some() || !style.background_layers.is_empty()) {
            // A box of a vertical subtree: its background images keep the
            // page's orientation (only the box turns).
            self.paint_unturned_backgrounds(&geom, style, vp);
        } else if !skip_bg {
            background::paint_backgrounds(self.list, &geom, style, self.ctx.background_images, vp);
            // A vertical box's background images, unturned.
            if let Some((ptr, prect, m, bg)) = self.wm_bg.clone() {
                if ptr == b as *const LayoutBox as usize {
                    if let Some(inv) = crate::tree::invert_matrix(m) {
                        self.list.push(DisplayItem::PushTransform(inv));
                        let bw = bg.border_width;
                        let pad = crate::block::resolve_edges(&bg.padding, prect.w);
                        let padding = Rect::new(prect.x + bw.left, prect.y + bw.top, (prect.w - bw.left - bw.right).max(0.0), (prect.h - bw.top - bw.bottom).max(0.0));
                        let content = Rect::new(padding.x + pad.left, padding.y + pad.top, (padding.w - pad.left - pad.right).max(0.0), (padding.h - pad.top - pad.bottom).max(0.0));
                        let pgeom = BoxGeometry { border: prect, padding, content, radii: bg.resolved_radii(prect.w, prect.h), border_width: bw, scrolled: None };
                        background::paint_backgrounds(self.list, &pgeom, &bg, self.ctx.background_images, vp);
                        self.list.push(DisplayItem::PopTransform);
                    }
                }
            }
        }
        if clipped_table_part {
            self.list.push(DisplayItem::PopClip);
        }
        if border_first {
            self.list.push(DisplayItem::PopClip);
        }
        match &shaped_box {
            Some(s) => s.paint_shadows(self.list, geom.padding, &style.box_shadow, true),
            None => background::paint_box_shadows(self.list, shape_geom.as_ref().unwrap_or(&geom), &style.box_shadow, true),
        }
        if shaped && style.border_shape.is_some() {
            self.list.push(DisplayItem::PopClip);
            shaped = false;
        }
        // A border image replaces the border styles (CSS Backgrounds 3 §6).
        let border_image = style.border_image.as_deref().is_some_and(|bi| {
            crate::border_image::paint_border_image(self.list, &geom, bi, self.ctx.background_images, style)
        });
        if let Some(sb) = shaped_border.filter(|_| !border_image) {
            if !border_first {
                // (The band has the outer edge itself: inside the clip to it
                // that edge would be antialiased twice.)
                if shaped {
                    self.list.push(DisplayItem::PopClip);
                    shaped = false;
                }
                self.paint_shaped_border(b, sb);
            }
        } else if let Some(shape) = style.border_shape.as_deref().filter(|_| !border_image) {
            self.paint_border_shape(b, shape);
        } else if style.has_visible_border() && !border_image
            && !(b.has_straight_table_border() && (Self::table_border_layer(b) || b.projected_table_border))
        {
            let item = Self::regular_border_item(style, rect, geom.radii);
            if b.kind == BoxKind::TableCell && b.has_straight_table_border()
                && self.column_background_table.is_some_and(Self::table_border_layer)
            {
                self.collapsed_cell_borders.push(item);
            } else {
                self.list.push(item);
            }
        }
        if !Self::table_border_layer(b) {
            if let Some(TablePaint::CollapsedBorders { edges, projected: None }) = b.table_paint.as_deref() {
                self.paint_collapsed_edges(b, edges);
            }
        }
        if b.gutter.is_some() {
            crate::scrollbars::paint(b, &mut self.list.items);
        }
        if let Some(crate::widgets::Widget::Overlay(items)) = widget {
            for it in items {
                self.list.push(it);
            }
        }
        if shaped {
            self.list.push(DisplayItem::PopClip);
        }
        if let Some(rules) = &b.col_rules {
            // (Gap decorations are clipped like the contents.)
            let (cx, cy) = b.overflow_clip_axes();
            let clip = (cx || cy).then(|| self.overflow_clip(b).rect);
            if let Some(c) = clip {
                self.list.push(DisplayItem::PushClip(c));
            }
            self.paint_column_rules(rules);
            if clip.is_some() {
                self.list.push(DisplayItem::PopClip);
            }
        }
    }

    fn table_border_layer(b: &LayoutBox) -> bool {
        b.formatting == Formatting::Table && b.style.border_collapse
            && (b.has_straight_table_border() || matches!(b.table_paint.as_deref(), Some(TablePaint::CollapsedBorders { projected: Some(_), .. })))
    }

    fn regular_border_item(style: &rabbithole_style::ComputedStyle, rect: Rect, radii: Radii) -> DisplayItem {
        let bw = style.border_width;
        let bs = style.border_style;
        let bc = style.border_color;
        DisplayItem::Border {
            rect,
            widths: [bw.top, bw.right, bw.bottom, bw.left],
            colors: [bc.top, bc.right, bc.bottom, bc.left],
            styles: [bs.top, bs.right, bs.bottom, bs.left],
            radii,
        }
    }

    fn paint_table_border_layer(&mut self, table: &LayoutBox, start: usize) {
        if let Some(TablePaint::CollapsedBorders { projected: Some(borders), .. }) = table.table_paint.as_deref() {
            for border in borders {
                let (x, y) = (table.content_rect.x, table.content_rect.y);
                let rect = border.rect.translate(x, y);
                let clip = border.clip.map(|clip| clip.translate(x, y));
                if !self.visible(&clip.unwrap_or(rect)) {
                    continue;
                }
                if let Some(clip) = clip {
                    self.list.push(DisplayItem::PushClip(clip));
                }
                let mut widths = [0.0; 4];
                widths[usize::from(!border.horizontal)] = border.width;
                self.list.push(DisplayItem::Border {
                    rect,
                    widths,
                    colors: [border.color; 4],
                    styles: [border.style; 4],
                    radii: [(0.0, 0.0); 4],
                });
                if clip.is_some() {
                    self.list.push(DisplayItem::PopClip);
                }
            }
        } else if table.style.visibility != Visibility::Hidden && self.visible(&table.rect) {
            if table.style.has_visible_border() {
                self.list.push(Self::regular_border_item(&table.style, table.rect, box_radii(table)));
            }
            if let Some(TablePaint::CollapsedBorders { edges, .. }) = table.table_paint.as_deref() {
                self.paint_collapsed_edges(table, edges);
            }
        }
        self.list.items.extend(self.collapsed_cell_borders.drain(start..));
    }

    /// Cell halves drawn along non-uniform outer sides or into empty rows.
    fn paint_collapsed_edges(&mut self, table: &LayoutBox, edges: &[crate::tree::CollapsedEdge]) {
        for e in edges {
            let Some(row) = table.children.get(e.path.0).and_then(|c| match e.path.1 { Some(j) => c.children.get(j), None => Some(c) }) else { continue };
            let Some(cell) = row.children.get(e.path.2) else { continue };
            let (t, w) = (table, e.width);
            // A cell broken across columns has one rectangle in each.
            let mut pieces = vec![cell.rect];
            if let Some(p) = cell.col_pieces.as_deref() {
                pieces = p.pieces.iter().map(|p| p.rect).collect();
            }
            for (k, &c) in pieces.iter().enumerate() {
                if (e.side == 0 && k > 0) || (e.side == 2 && k + 1 < pieces.len()) {
                    continue;
                }
                // (The table's own edges are those of its fragment here.)
                let part = t.col_pieces.as_deref().and_then(|p| p.pieces.iter().find(|p| c.x >= p.rect.x - 0.5 && c.x < p.rect.right()));
                let (outer, inner) = match part {
                    Some(p) => (p.rect, Rect::new(t.content_rect.x + p.dx, 0.0, t.content_rect.w, 0.0)),
                    None => (t.rect, t.content_rect),
                };
                let x0 = if (c.x - inner.x).abs() < 0.5 { outer.x } else { c.x };
                let x1 = if (c.right() - inner.right()).abs() < 0.5 { outer.right() } else { c.right() };
                let (before, after) = e.join;
                let (rect, widths) = match e.side {
                    0 => (Rect::new(x0 - before, c.y - w, x1 - x0 + before + after, w), [w, 0.0, 0.0, 0.0]),
                    1 => (Rect::new(c.right(), c.y - before, w, c.h + before + after), [0.0, w, 0.0, 0.0]),
                    2 => (Rect::new(x0 - before, c.bottom(), x1 - x0 + before + after, w), [0.0, 0.0, w, 0.0]),
                    _ => (Rect::new(c.x - w, c.y - before, w, c.h + before + after), [0.0, 0.0, 0.0, w]),
                };
                let clip = if let Some((part, index)) = e.gap_boundary {
                    let Some(row) = table.children.get(part).and_then(|part| match index { Some(index) => part.children.get(index), None => Some(part) }) else { continue };
                    let gap = match e.side {
                        0 => Rect::new(rect.x, row.rect.y, rect.w, (c.y - row.rect.y).max(0.0)),
                        _ => Rect::new(rect.x, c.bottom(), rect.w, (row.rect.bottom() - c.bottom()).max(0.0)),
                    };
                    Some(rect.intersect(&gap))
                } else {
                    None
                };
                let visible = clip.unwrap_or(rect);
                if visible.is_empty() || !self.visible(&visible) {
                    continue;
                }
                if let Some(clip) = clip {
                    self.list.push(DisplayItem::PushClip(clip));
                }
                self.list.push(DisplayItem::Border { rect, widths, colors: [e.color; 4], styles: [e.style; 4], radii: [(0.0, 0.0); 4] });
                if clip.is_some() {
                    self.list.push(DisplayItem::PopClip);
                }
            }
        }
    }

    /// A multi-column container's column rules (Multicol 1 §4), over its
    /// background and border, under its contents.
    fn paint_column_rules(&mut self, rules: &[crate::gap_rules::RulePaint]) {
        for r in rules {
            if !self.visible(&r.rect) {
                continue;
            }
            self.list.push(DisplayItem::Border {
                rect: r.rect,
                widths: match r.edge {
                    0 => [r.rect.h, 0.0, 0.0, 0.0],
                    1 => [0.0, r.rect.w, 0.0, 0.0],
                    2 => [0.0, 0.0, r.rect.h, 0.0],
                    _ => [0.0, 0.0, 0.0, r.rect.w],
                },
                colors: [r.color; 4],
                styles: [r.style; 4],
                radii: [(0.0, 0.0); 4],
            });
        }
    }

    /// A solid one-color border along shaped corners (`corner-shape`):
    /// the shaped outer edge, that edge moved in by the border widths, and
    /// the color. `None` when the border is not of that kind.
    fn shaped_border(&self, b: &LayoutBox, radii: Radii) -> Option<(Vec<PathSeg>, Vec<PathSeg>, Color)> {
        let style = &b.style;
        if style.border_shape.is_some() || !style.corner_shape.iter().any(|c| *c != rabbithole_style::CornerShape::Round) || !background::has_radii(&radii) {
            return None;
        }
        let (bc, bs, bw) = (style.border_color, style.border_style, style.border_width);
        let colors = [bc.top, bc.right, bc.bottom, bc.left];
        let styles = [bs.top, bs.right, bs.bottom, bs.left];
        let widths = [bw.top, bw.right, bw.bottom, bw.left];
        let visible = |i: usize| widths[i] > 0.0 && styles[i].is_visible();
        let first = (0..4).find(|&i| visible(i))?;
        if (0..4).any(|i| visible(i) && (colors[i] != colors[first] || styles[i] != rabbithole_style::BorderStyle::Solid)) {
            return None;
        }
        let widths = [0, 1, 2, 3].map(|i| if visible(i) { widths[i] } else { 0.0 });
        let shaped = background::ShapedBox { border: b.rect, radii, shapes: style.corner_shape };
        // (No inner edge is left inside a border that fills the box.)
        let inner = shaped.edge(Self::inside(b.rect, widths));
        Some((shaped.edge(b.rect), inner, colors[first]))
    }

    fn inside(r: Rect, widths: [f32; 4]) -> Rect {
        Rect::new(r.x + widths[3], r.y + widths[0], (r.w - widths[1] - widths[3]).max(0.0), (r.h - widths[0] - widths[2]).max(0.0))
    }

    fn polygon_path(points: &[Point]) -> Vec<PathSeg> {
        let mut p = Vec::with_capacity(points.len() + 2);
        if let Some((first, rest)) = points.split_first() {
            p.push(PathSeg::MoveTo(*first));
            p.extend(rest.iter().map(|q| PathSeg::LineTo(*q)));
            p.push(PathSeg::Close);
        }
        p
    }

    /// Paint a [`Self::shaped_border`] as the band between its edges.
    fn paint_shaped_border(&mut self, b: &LayoutBox, (outer, inner, color): (Vec<PathSeg>, Vec<PathSeg>, Color)) {
        let mut ring = outer;
        ring.extend(inner);
        self.list.push(DisplayItem::PushClipPath { bounds: b.rect, clip: PaintClip::path(ring, FillRule::EvenOdd, None), anchor: Point::new(b.rect.x, b.rect.y) });
        self.list.push(DisplayItem::Rect { rect: b.rect, color, radius: 0.0 });
        self.list.push(DisplayItem::PopClip);
    }

    /// Clip the box's own painting to its `border-shape` or shaped corners
    /// (the hit region of a shaped corner is recorded separately).
    /// `corners`: also shaped corners (`corner-shape`), not only
    /// `border-shape`.
    fn push_border_shape(&mut self, b: &LayoutBox, radii: Radii, corners: bool) -> bool {
        let style = &b.style;
        // The background and the contents stay inside the inner shape.
        let border_shape = style.border_shape.as_deref().map(|s| s.inner.as_ref().unwrap_or(&s.outer));
        let path = match border_shape {
            Some(rabbithole_style::ClipPath::Shape(shape, which)) => {
                let (r, _) = crate::clip_path::reference_box(b, *which);
                rabbithole_style::shapes::basic_shape_path(shape, r)
            }
            _ if corners && style.corner_shape.iter().any(|c| *c != rabbithole_style::CornerShape::Round) && background::has_radii(&radii) => {
                (rabbithole_style::shapes::corner_shaped_path(b.rect, radii, style.corner_shape), FillRule::NonZero)
            }
            _ => return false,
        };
        let anchor = Point::new(b.rect.x, b.rect.y);
        // Circles and ellipses clip like `clip-path` ones (rounded-box
        // coverage).
        let rounded = match border_shape {
            Some(rabbithole_style::ClipPath::Shape(shape @ (rabbithole_style::BasicShape::Circle { .. } | rabbithole_style::BasicShape::Ellipse { .. }), which)) => {
                rabbithole_style::shapes::basic_shape_rounded(shape, crate::clip_path::reference_box(b, *which).0)
            }
            _ => None,
        };
        // The contents stay inside the inner edge of a border stroked along
        // a lone shape.
        let half = style.border_shape.as_deref().filter(|s| !corners && s.inner.is_none())
            .and_then(|_| Self::border_shape_side(b)).map_or(0.0, |(w, _)| w / 2.0);
        // (Not as a rounded box: its pixels have to match the stroke's.)
        let (path, rounded) = if half > 0.0 { (Self::inside_stroke(b, path, half), None) } else { (path, rounded) };
        let poly = rabbithole_gfx::path::flatten(&path.0, &rabbithole_gfx::IDENTITY, 0.25);
        let bounds = rabbithole_gfx::path::polylines_bounds(&poly).unwrap_or_default();
        self.list.push(DisplayItem::PushClipPath { bounds, clip: PaintClip::path(path.0, path.1, rounded), anchor });
        true
    }

    /// The part of a lone `border-shape` (`path`) inside a stroke that
    /// reaches `half` into it. Shapes of several contours keep their own edge.
    fn inside_stroke(b: &LayoutBox, path: (Vec<PathSeg>, FillRule), half: f32) -> (Vec<PathSeg>, FillRule) {
        let shape = match b.style.border_shape.as_deref().map(|s| &s.outer) {
            Some(rabbithole_style::ClipPath::Shape(s, which)) => rabbithole_style::shapes::basic_shape_rounded(s, crate::clip_path::reference_box(b, *which).0),
            _ => None,
        };
        // (Corners narrower than the stroke turn into sharp ones.)
        if let Some((r, radii)) = shape.filter(|(_, radii)| radii.iter().any(|(x, y)| x.min(*y) < half)) {
            let r = Rect::new(r.x + half, r.y + half, (r.w - 2.0 * half).max(0.0), (r.h - 2.0 * half).max(0.0));
            let radii = radii.map(|(x, y)| ((x - half).max(0.0), (y - half).max(0.0)));
            return (rabbithole_gfx::path::rounded_rect_path(r, radii), FillRule::NonZero);
        }
        // (Flattened like the stroke, so that both edges are the same.)
        let flat = rabbithole_gfx::path::flatten(&path.0, &rabbithole_gfx::IDENTITY, 0.02);
        let [contour] = &flat.contours[..] else { return path };
        let mut points = contour.points.clone();
        let twice_area = |p: &[Point]| (0..p.len()).map(|i| (p[i], p[(i + 1) % p.len()])).map(|(a, b)| a.x * b.y - b.x * a.y).sum::<f32>();
        if twice_area(&points) < 0.0 {
            points.reverse();
        }
        let inner = rabbithole_style::shapes::inset_contour(&points, [half; 4]);
        if inner.len() < 3 {
            return path;
        }
        (Self::polygon_path(&inner), path.1)
    }

    /// The boxes that stand for a `border-shape` when painting shadows: the
    /// outer and inner edge of its border. `None` unless both edges are
    /// rounded rectangles or ellipses.
    fn border_shape_geometry(b: &LayoutBox, shape: &rabbithole_style::BorderShape, geom: &BoxGeometry) -> Option<BoxGeometry> {
        let (outer, radii) = Self::border_shape_edge(b, shape)?;
        let inner = match &shape.inner {
            Some(rabbithole_style::ClipPath::Shape(s, which)) => rabbithole_style::shapes::basic_shape_rounded(s, crate::clip_path::reference_box(b, *which).0)?.0,
            Some(_) => return None,
            None => {
                let w = Self::border_shape_side(b).map_or(0.0, |(w, _)| w);
                Rect::new(outer.x + w, outer.y + w, (outer.w - 2.0 * w).max(0.0), (outer.h - 2.0 * w).max(0.0))
            }
        };
        Some(BoxGeometry {
            border: outer,
            padding: inner,
            content: inner,
            radii,
            border_width: rabbithole_style::Edges {
                top: (inner.y - outer.y).max(0.0),
                right: (outer.right() - inner.right()).max(0.0),
                bottom: (outer.bottom() - inner.bottom()).max(0.0),
                left: (inner.x - outer.x).max(0.0),
            },
            scrolled: geom.scrolled,
        })
    }

    /// The outer edge of a `border-shape`'s border, when it is a rounded
    /// rectangle or an ellipse: the outer shape, or a lone shape grown by
    /// half the stroke.
    fn border_shape_edge(b: &LayoutBox, shape: &rabbithole_style::BorderShape) -> Option<(Rect, Radii)> {
        let rabbithole_style::ClipPath::Shape(s, which) = &shape.outer else { return None };
        let (r, radii) = rabbithole_style::shapes::basic_shape_rounded(s, crate::clip_path::reference_box(b, *which).0)?;
        if shape.inner.is_some() {
            return Some((r, radii));
        }
        let half = Self::border_shape_side(b).map_or(0.0, |(w, _)| w / 2.0);
        let grow = |v: f32| if v > 0.0 { v + half } else { 0.0 };
        Some((Rect::new(r.x - half, r.y - half, r.w + 2.0 * half, r.h + 2.0 * half), radii.map(|(x, y)| (grow(x), grow(y)))))
    }

    /// The width and color a lone `border-shape` is stroked with: those of
    /// the first side that has a visible border (from the top, clockwise).
    fn border_shape_side(b: &LayoutBox) -> Option<(f32, Color)> {
        let (bw, bs, bc) = (b.style.border_width, b.style.border_style, b.style.border_color);
        [(bw.top, bs.top, bc.top), (bw.right, bs.right, bc.right), (bw.bottom, bs.bottom, bc.bottom), (bw.left, bs.left, bc.left)]
            .into_iter()
            .find(|(w, s, _)| *w > 0.0 && s.is_visible())
            .map(|(w, _, c)| (w, c))
    }

    /// The border of a `border-shape`, with its bounds and color: the area
    /// between two shapes (in the top border color, whatever its style), or
    /// a stroke along one.
    fn border_shape_ring(b: &LayoutBox, shape: &rabbithole_style::BorderShape) -> Option<(Rect, PaintClip, Color)> {
        let path = |clip: &rabbithole_style::ClipPath| match clip {
            rabbithole_style::ClipPath::Shape(s, which) => Some(rabbithole_style::shapes::basic_shape_path(s, crate::clip_path::reference_box(b, *which).0).0),
            _ => None,
        };
        let mut outer = path(&shape.outer)?;
        let (ring, rule, color) = if let Some(inner) = shape.inner.as_ref() {
            outer.extend(path(inner)?);
            (outer, FillRule::EvenOdd, b.style.border_color.top)
        } else {
            let (width, color) = Self::border_shape_side(b)?;
            let flat = rabbithole_gfx::path::flatten(&outer, &rabbithole_gfx::IDENTITY, 0.02);
            let stroke = rabbithole_gfx::StrokeStyle { width, miter_limit: 1000.0, ..Default::default() };
            let outline = rabbithole_gfx::stroke::stroke_polylines(&flat, &stroke);
            (outline.contours.iter().flat_map(|c| Self::polygon_path(&c.points)).collect(), FillRule::NonZero, color)
        };
        let flat = rabbithole_gfx::path::flatten(&ring, &rabbithole_gfx::IDENTITY, 0.25);
        Some((rabbithole_gfx::path::polylines_bounds(&flat)?, PaintClip::path(ring, rule, None), color))
    }

    /// Paint the border of a `border-shape`.
    fn paint_border_shape(&mut self, b: &LayoutBox, shape: &rabbithole_style::BorderShape) {
        let Some((bounds, clip, color)) = Self::border_shape_ring(b, shape).filter(|r| !r.2.is_transparent()) else { return };
        self.list.push(DisplayItem::PushClipPath { bounds, clip, anchor: Point::new(b.rect.x, b.rect.y) });
        self.list.push(DisplayItem::Rect { rect: bounds, color, radius: 0.0 });
        self.list.push(DisplayItem::PopClip);
    }

    fn paint_outline(&mut self, b: &LayoutBox) {
        let s = &b.style;
        if s.outline_width <= 0.0 || !s.outline_style.is_visible() || s.visibility == Visibility::Hidden || b.kind == BoxKind::Text {
            return;
        }
        // Table columns and column groups render no boxes of their own.
        if matches!(s.display, rabbithole_style::Display::TableColumn | rabbithole_style::Display::TableColumnGroup) {
            return;
        }
        // Each cloned fragment has an outline of its own.
        match b.col_pieces.as_deref().filter(|_| s.box_decoration_clone) {
            Some(p) => p.pieces.iter().for_each(|piece| self.paint_outline_at(b, piece.rect)),
            None => self.paint_outline_at(b, b.rect),
        }
    }

    fn paint_outline_at(&mut self, b: &LayoutBox, rect: Rect) {
        let s = &b.style;
        let w = s.outline_width;
        let off = s.used_outline_offset();
        // An outline follows a rounded `border-shape`.
        let edge = s.border_shape.as_deref().and_then(|shape| Self::border_shape_edge(b, shape));
        let r = outline_rect(edge.map_or(rect, |e| e.0), w, off);
        if !self.visible(&r) {
            return;
        }
        let color = s.outline_color.unwrap_or(if s.outline_auto { s.accent_color.unwrap_or(s.color) } else { s.color });
        let radii = edge.map_or_else(|| box_radii(b), |e| e.1);
        if let Some(shaped) = background::ShapedBox::new(s, rect, radii).filter(|_| s.border_shape.is_none()) {
            let inner = Rect::new(r.x + w, r.y + w, (r.w - 2.0 * w).max(0.0), (r.h - 2.0 * w).max(0.0));
            let mut ring = shaped.edge(r);
            ring.extend(shaped.edge(inner));
            shaped.clipped(self.list, r, ring, FillRule::EvenOdd, |l| l.push(DisplayItem::Rect { rect: r, color, radius: 0.0 }));
            return;
        }
        let g = |r: f32| (r + off + w).max(0.0);
        let grown: Radii = [(g(radii[0].0), g(radii[0].1)), (g(radii[1].0), g(radii[1].1)), (g(radii[2].0), g(radii[2].1)), (g(radii[3].0), g(radii[3].1))];
        let has_radius = radii.iter().any(|(h, v)| *h > 0.0 && *v > 0.0);
        self.list.push(DisplayItem::Border {
            rect: r,
            widths: [w; 4],
            colors: [color; 4],
            styles: [s.outline_style; 4],
            radii: if has_radius { grown } else { [(0.0, 0.0); 4] },
        });
    }

    fn paint_image_box(&mut self, b: &LayoutBox) {
        if b.style.visibility == Visibility::Hidden || !self.visible(&b.content_rect) || b.content_rect.is_empty() {
            return;
        }
        if let Some(image) = b.style.content.generated_image() {
            background::paint_replacement(self.list, b, image, self.ctx.background_images);
            return;
        }
        if b.style.pointer_events == PointerEvents::None && b.image.as_ref().is_some_and(|i| i.frame_raster) {
            if let Some(node) = b.node {
                self.hits.passive_frames.push(HitEntry { rect: b.content_rect, node, scope: self.scope });
            }
        }
        let tag = b.node.and_then(|n| self.ctx.doc.element(n)).map(|e| e.tag.as_str()).unwrap_or("");
        let is_media = matches!(tag, "video" | "audio");
        // A poster is drawn like an image: object-fit leaves the rest of the
        // box transparent (HTML: the poster frame is the video's content).
        let poster = tag == "video" && b.image.as_ref().is_some_and(|i| !i.broken);
        let controls = is_media && b.node.map(|n| self.ctx.doc.attr(n, "controls").is_some()).unwrap_or(false);
        if tag == "video" && !poster && controls {
            // The native controls sit on a dark player surface.
            self.list.push(DisplayItem::Rect { rect: b.content_rect, color: Color::rgb(0, 0, 0), radius: 0.0 });
        }
        match &b.image {
            Some(img) if img.broken => self.paint_broken_image(b),
            Some(img) => self.paint_image_content(b, img.clone()),
            None if b.text.is_some() => self.paint_pending_image_alt(b),
            None => {}
        }
        // Without controls a video with neither a poster nor a frame
        // represents nothing (HTML "the video element represents nothing"):
        // it stays transparent, so what is behind it (often the page's
        // fallback image) shows, as in browsers.
        if is_media && (controls || tag == "audio") {
            self.paint_media_controls(b, tag == "audio");
        } else if tag == "video" && b.node.and_then(|n| self.ctx.doc.media_ui.get(&n)).is_some_and(|u| u.blocked) {
            self.paint_blocked_play(b, poster);
        }
    }

    /// A video that waits for a tap: a dark box when it has no poster, and a
    /// round play button in the middle.
    fn paint_blocked_play(&mut self, b: &LayoutBox, poster: bool) {
        let r = b.content_rect;
        if !poster {
            self.list.push(DisplayItem::Rect { rect: r, color: Color::rgb(24, 24, 24), radius: 0.0 });
        }
        let Some((circle, _)) = crate::button_hit::blocked_play_button(r) else { return };
        self.list.push(DisplayItem::Rect { rect: circle, color: Color::rgba(0, 0, 0, 160), radius: circle.w / 2.0 });
        let t = crate::button_hit::circle_triangle_size(&circle);
        self.push_triangle(circle.x + circle.w / 2.0 - t * 0.35, circle.y + circle.h / 2.0, t, Color::rgb(255, 255, 255));
    }

    /// The image is unfetched/pending, not a failed resource. Show its label
    /// in the ordinary box without drawing a broken-resource icon.
    fn paint_pending_image_alt(&mut self, b: &LayoutBox) {
        let Some(text) = b.text.as_deref() else { return };
        let r = b.content_rect;
        let st = &b.style;
        let font = self.ctx.fonts.select_family_stretch(&st.font_family_list, st.font_family, st.font_weight, st.is_italic(), st.font_stretch_percent());
        let metrics = self.ctx.fonts.metrics(font, st.font_size);
        self.list.push(DisplayItem::PushClip(r));
        self.list.push(DisplayItem::Text {
            x: r.x,
            y: r.y + metrics.ascent,
            font,
            size: st.font_size,
            color: st.color,
            text: text.to_string(),
            letter_spacing: st.letter_spacing,
            word_spacing: 0.0,
            shadows: Box::default(),
            stroke: None,
            small_caps: false,
            oblique: false,
        });
        self.list.push(DisplayItem::PopClip);
    }

    /// Broken image: light frame, the broken-image icon and the alt text
    /// (clipped to the box).
    fn paint_broken_image(&mut self, b: &LayoutBox) {
        let r = b.content_rect;
        let alt = b.node.and_then(|n| self.ctx.doc.attr(n, "alt")).unwrap_or("").trim().to_string();
        if r.w >= 20.0 && r.h >= 20.0 {
            self.list.push(DisplayItem::Border {
                rect: r,
                widths: [1.0; 4],
                colors: [Color::rgb(192, 192, 192); 4],
                styles: [BorderStyle::Solid; 4],
                radii: [(0.0, 0.0); 4],
            });
        }
        self.list.push(DisplayItem::PushClip(r));
        let inset = if r.w >= 20.0 && r.h >= 20.0 { 2.0 } else { 0.0 };
        let (ix, iy) = (r.x + inset, r.y + inset);
        if r.w >= 14.0 && r.h >= 16.0 {
            self.paint_broken_icon(ix, iy);
        }
        if !alt.is_empty() {
            let st = &b.style;
            let font = self.ctx.fonts.select(st.font_family, st.font_weight, st.is_italic());
            let size = st.font_size;
            let x = if r.w >= 40.0 && r.h >= 16.0 { ix + 18.0 } else { r.x + 2.0 };
            self.list.push(DisplayItem::Text {
                x,
                y: iy + size * 0.9,
                font,
                size,
                color: st.color,
                text: alt,
                letter_spacing: 0.0,
                        word_spacing: 0.0,
                shadows: Box::default(),
                stroke: None,
                small_caps: false,
                oblique: false,
            });
        }
        self.list.push(DisplayItem::PopClip);
    }

    /// 14×16 "broken picture" glyph built from rectangles.
    fn paint_broken_icon(&mut self, x: f32, y: f32) {
        let mut push = |rx: f32, ry: f32, w: f32, h: f32, c: Color| self.list.push(DisplayItem::Rect { rect: Rect::new(x + rx, y + ry, w, h), color: c, radius: 0.0 });
        let frame = Color::rgb(140, 140, 140);
        push(0.0, 0.0, 14.0, 16.0, Color::rgb(250, 250, 250));
        push(0.0, 0.0, 14.0, 1.0, frame);
        push(0.0, 15.0, 14.0, 1.0, frame);
        push(0.0, 0.0, 1.0, 16.0, frame);
        push(13.0, 0.0, 1.0, 16.0, frame);
        // Sky, hill and sun.
        push(2.0, 2.0, 10.0, 6.0, Color::rgb(168, 204, 240));
        push(2.0, 8.0, 10.0, 5.0, Color::rgb(96, 168, 80));
        push(8.0, 3.0, 2.0, 2.0, Color::rgb(240, 200, 40));
        // The tear.
        for i in 0..5 {
            let fi = i as f32;
            push(1.0 + fi * 2.4, 7.0 + if i % 2 == 0 { 0.0 } else { 1.5 }, 2.4, 1.5, Color::rgb(250, 250, 250));
        }
    }

    /// Native media controls: a bar along the bottom with play button,
    /// time, a timeline and a volume glyph.
    fn paint_media_controls(&mut self, b: &LayoutBox, audio: bool) {
        let r = b.content_rect;
        let h = if audio { r.h.min(54.0) } else { 40.0f32.min(r.h) };
        if h < 16.0 || r.w < 60.0 {
            return;
        }
        let bar = Rect::new(r.x, r.bottom() - h, r.w, h);
        let (bg, fg, track) = if audio && b.style.color_scheme_dark {
            (Color::rgb(41, 42, 45), Color::rgb(232, 234, 237), Color::rgb(95, 99, 104))
        } else if audio {
            (Color::rgb(241, 243, 244), Color::rgb(32, 33, 36), Color::rgb(190, 190, 190))
        } else {
            (Color::rgba(0, 0, 0, 140), Color::rgb(255, 255, 255), Color::rgba(255, 255, 255, 110))
        };
        self.list.push(DisplayItem::Rect { rect: bar, color: bg, radius: if audio { (h / 2.0).min(27.0) } else { 0.0 } });
        let cy = bar.y + bar.h / 2.0;
        // Playback state (set by the media bindings).
        let ui = b.node.and_then(|n| self.ctx.doc.media_ui.get(&n).copied()).unwrap_or(rabbithole_dom::MediaUi { paused: true, duration: f64::NAN, volume: 1.0, ..Default::default() });
        // Play triangle / pause bars.
        let px = bar.x + 14.0;
        if ui.paused {
            self.push_triangle(px, cy, 12.0, fg);
        } else {
            self.list.push(DisplayItem::Rect { rect: Rect::new(px, cy - 6.0, 4.0, 12.0), color: fg, radius: 0.0 });
            self.list.push(DisplayItem::Rect { rect: Rect::new(px + 7.0, cy - 6.0, 4.0, 12.0), color: fg, radius: 0.0 });
        }
        let fmt = |t: f64| -> String {
            if !t.is_finite() || t < 0.0 {
                return if t.is_infinite() { "LIVE".into() } else { "0:00".into() };
            }
            let s = t.floor() as u64;
            if s >= 3600 {
                format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
            } else {
                format!("{}:{:02}", s / 60, s % 60)
            }
        };
        let label = format!("{} / {}", fmt(ui.time), fmt(ui.duration));
        // Time label.
        let font = self.ctx.fonts.select(rabbithole_gfx::Family::Sans, 400, false);
        let size = 12.0;
        self.list.push(DisplayItem::Text {
            x: px + 22.0,
            y: cy + size * 0.35,
            font,
            size,
            color: fg,
            text: label,
            letter_spacing: 0.0,
                        word_spacing: 0.0,
            shadows: Box::default(),
            stroke: None,
            small_caps: false,
            oblique: false,
        });
        // Timeline and volume.
        // Videos have a fullscreen button at the right end.
        let fs_w = if audio { 0.0 } else { 36.0 };
        let tl_x = px + 110.0;
        let tl_end = bar.right() - 44.0 - fs_w;
        if tl_end - tl_x > 20.0 {
            let w = tl_end - tl_x;
            let frac = |t: f64| if ui.duration.is_finite() && ui.duration > 0.0 { (t / ui.duration).clamp(0.0, 1.0) as f32 } else { 0.0 };
            self.list.push(DisplayItem::Rect { rect: Rect::new(tl_x, cy - 2.0, w, 4.0), color: track, radius: 2.0 });
            let buffered = frac(ui.buffered_end);
            if buffered > 0.0 {
                self.list.push(DisplayItem::Rect { rect: Rect::new(tl_x, cy - 2.0, w * buffered, 4.0), color: track, radius: 2.0 });
            }
            let played = frac(ui.time);
            if played > 0.0 {
                self.list.push(DisplayItem::Rect { rect: Rect::new(tl_x, cy - 2.0, w * played, 4.0), color: fg, radius: 2.0 });
            }
            self.list.push(DisplayItem::Rect { rect: Rect::new(tl_x + w * played - 5.0, cy - 5.0, 10.0, 10.0), color: fg, radius: 5.0 });
        }
        if !audio {
            // Four corner brackets.
            let (fx, l, t) = (bar.right() - 18.0, 4.0, 1.5);
            for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let (cx, cy2) = (fx + sx * 6.0, cy + sy * 6.0);
                let x0 = if sx < 0.0 { cx } else { cx - t };
                let y0 = if sy < 0.0 { cy2 } else { cy2 - t };
                let hx = if sx < 0.0 { cx } else { cx - l };
                let vy = if sy < 0.0 { cy2 } else { cy2 - l };
                self.list.push(DisplayItem::Rect { rect: Rect::new(hx, y0, l, t), color: fg, radius: 0.0 });
                self.list.push(DisplayItem::Rect { rect: Rect::new(x0, vy, t, l), color: fg, radius: 0.0 });
            }
        }
        let vx = bar.right() - 30.0 - fs_w;
        if vx > px + 30.0 {
            self.list.push(DisplayItem::Rect { rect: Rect::new(vx, cy - 3.0, 4.0, 6.0), color: fg, radius: 0.0 });
            if ui.muted || ui.volume <= 0.0 {
                // Speaker with a cross.
                for i in 0..5 {
                    let fi = i as f32;
                    self.list.push(DisplayItem::Rect { rect: Rect::new(vx + 7.0 + fi, cy - 3.0 + fi * 1.5, 1.5, 1.5), color: fg, radius: 0.0 });
                    self.list.push(DisplayItem::Rect { rect: Rect::new(vx + 7.0 + fi, cy + 3.0 - fi * 1.5, 1.5, 1.5), color: fg, radius: 0.0 });
                }
            } else {
                let bars = (ui.volume * 5.0).ceil().clamp(1.0, 5.0) as i32;
                for i in 0..bars {
                    let fi = i as f32;
                    self.list.push(DisplayItem::Rect { rect: Rect::new(vx + 4.0 + fi, cy - 3.0 - fi, 1.0, 6.0 + 2.0 * fi), color: fg, radius: 0.0 });
                }
            }
        }
    }

    /// Right-pointing triangle with its left edge at `x`, centred on `cy`.
    fn push_triangle(&mut self, x: f32, cy: f32, size: f32, color: Color) {
        let steps = size.ceil().max(2.0) as i32;
        let w = size * 0.87;
        let sw = w / steps as f32;
        for i in 0..steps {
            let t = (i as f32 + 0.5) / steps as f32;
            // Slice height shrinks linearly towards the tip.
            let sh = size * (1.0 - t);
            self.list.push(DisplayItem::Rect { rect: Rect::new(x + i as f32 * sw, cy - sh / 2.0, sw + 0.3, sh), color, radius: 0.0 });
        }
    }

    fn paint_image_content(&mut self, b: &LayoutBox, img: Arc<Image>) {
        let img = &img;
        let (iw, ih) = (img.width as f32, img.height as f32);
        let dest = b.content_rect;
        // Concrete object size (CSS Images 3 §5.5) from the natural
        // dimensions, with the content box as the default object size.
        let mut natural = img.natural_dimensions();
        let view = img.natural_dimensions().0.zip(img.natural_dimensions().1).and_then(|n| crate::background::object_view_box(&b.style, n).map(|v| (v, n)));
        if let Some((v, _)) = view {
            natural = (Some(v.w), Some(v.h), (v.h > 0.0).then(|| v.w / v.h));
        }
        let boxed = (dest.w, dest.h);
        let fit = b.style.object_fit;
        let contain = || match natural.2 {
            Some(r) => crate::background::fit_ratio(r, boxed, false),
            None => boxed,
        };
        let (dw, dh) = match fit {
            ObjectFit::Fill => boxed,
            ObjectFit::Contain => contain(),
            ObjectFit::Cover => match natural.2 {
                Some(r) => crate::background::fit_ratio(r, boxed, true),
                None => boxed,
            },
            ObjectFit::None => crate::background::concrete_size((None, None), natural, boxed),
            ObjectFit::ScaleDown | ObjectFit::CoverScaleDown => {
                let none = crate::background::concrete_size((None, None), natural, boxed);
                let c = match natural.2 {
                    Some(r) if fit == ObjectFit::CoverScaleDown => crate::background::fit_ratio(r, boxed, true),
                    _ => contain(),
                };
                if none.0 * none.1 <= c.0 * c.1 { none } else { c }
            }
        };
        let px = b.style.object_position.0;
        let py = b.style.object_position.1;
        let ox = match px {
            rabbithole_style::Length::Percent(p) => (dest.w - dw) * p / 100.0,
            l @ (rabbithole_style::Length::Calc(..) | rabbithole_style::Length::Math(_)) => l.resolve_or_zero(dest.w - dw),
            other => other.resolve_or_zero(dest.w),
        };
        let oy = match py {
            rabbithole_style::Length::Percent(p) => (dest.h - dh) * p / 100.0,
            l @ (rabbithole_style::Length::Calc(..) | rabbithole_style::Length::Math(_)) => l.resolve_or_zero(dest.h - dh),
            other => other.resolve_or_zero(dest.h),
        };
        let mut placed = Rect::new(dest.x + ox, dest.y + oy, dw, dh);
        // With a view box, the placed rect is the view box: the whole image
        // extends around it (cut by the overflow clip, not the view box).
        if let Some((v, n)) = view {
            if v.w <= 0.0 || v.h <= 0.0 {
                return;
            }
            let (sx, sy) = (dw / v.w, dh / v.h);
            placed = Rect::new(placed.x - v.x * sx, placed.y - v.y * sy, n.0 * sx, n.1 * sy);
        }
        let (dw, dh) = (placed.w, placed.h);
        // Clip the placed image to the overflow clip edge (the content box
        // by default: `overflow: clip; overflow-clip-margin: content-box`)
        // on clipped axes, and compute the source sub-rectangle shown.
        let (clip_x, clip_y) = (b.style.overflow_x.clips(), b.style.overflow_y.clips());
        let (edge, radii) = if clip_x || clip_y { background::overflow_clip_edge(b) } else { (placed, [(0.0, 0.0); 4]) };
        let clip = Rect::new(
            if clip_x { edge.x } else { placed.x },
            if clip_y { edge.y } else { placed.y },
            if clip_x { edge.w } else { placed.w },
            if clip_y { edge.h } else { placed.h },
        );
        let shown = placed.intersect(&clip);
        if shown.is_empty() || dw <= 0.0 || dh <= 0.0 {
            return;
        }
        let src = Rect::new(
            (shown.x - placed.x) / dw * iw,
            (shown.y - placed.y) / dh * ih,
            shown.w / dw * iw,
            shown.h / dh * ih,
        );
        // Replaced content uses the curve of its overflow clip edge. The
        // rectangular intersection above only computes the sampled region.
        let shaped = if clip_x && clip_y && b.style.border_shape.is_none() { background::ShapedBox::new(&b.style, b.rect, box_radii(b)) } else { None };
        let rounded = clip_x && clip_y && background::has_radii(&radii) || shaped.is_some();
        if let Some(s) = shaped {
            self.list.push(DisplayItem::PushClipPath { bounds: edge, clip: PaintClip::path(s.edge(edge), FillRule::NonZero, None), anchor: Point::new(b.rect.x, b.rect.y) });
        } else if rounded {
            self.list.push(DisplayItem::PushClipRounded(edge, radii));
        }
        self.list.push(DisplayItem::Image {
            rect: shown,
            src,
            image: img.clone(),
            opacity: 1.0,
            zoom: b.style.effective_zoom,
            pixelated: b.style.image_rendering_pixelated,
        });
        if self.list.selection.is_some() {
            self.paint_replaced_selection(b, shown);
        }
        if rounded {
            self.list.push(DisplayItem::PopClip);
        }
    }

    /// A replaced element inside the selection is shown selected: its
    /// `::selection` background (else the default highlight) tints it.
    #[cold]
    fn paint_replaced_selection(&mut self, b: &LayoutBox, rect: Rect) {
        let (Some(sel), Some(node)) = (self.list.selection, b.node) else { return };
        if b.style.user_select == rabbithole_style::UserSelect::None {
            return;
        }
        let doc = self.ctx.doc;
        let Some(parent) = doc.parent(node) else { return };
        let Some(idx) = doc.children(parent).position(|c| c == node) else { return };
        let before = rabbithole_dom::BoundaryPoint { node: parent, offset: idx };
        let after = rabbithole_dom::BoundaryPoint { node: parent, offset: idx + 1 };
        if doc.compare_points(sel.start, before) == std::cmp::Ordering::Greater || doc.compare_points(after, sel.end) == std::cmp::Ordering::Greater {
            return;
        }
        let styled = self.sel.as_ref().and_then(|h| h.overlays.iter().rev().find(|o| o.is_selection)).and_then(|o| o.styles).and_then(|s| s.get(node));
        let color = match styled {
            Some(h) => match h.background {
                Some(c) => c,
                None => return,
            },
            None => rabbithole_style::highlight::default_selection_colors().0,
        };
        if color.is_transparent() {
            return;
        }
        let tint = Color { a: (color.a as u16 / 2) as u8, ..color };
        self.list.push(DisplayItem::Rect { rect, color: tint, radius: 0.0 });
    }

    // --------------------------------------------------------------- lines

    /// Inline elements of `b`'s lines with `opacity` below 1: each paints
    /// as one group (CSS Color 4 §3.2 applies opacity to the element and
    /// its descendants as a whole, across line boxes, floats included).
    fn inline_opacity_roots(&self, b: &'t LayoutBox) -> Vec<NodeId> {
        if self.inline_group.is_some() || !self.any_inline_opacity {
            return Vec::new();
        }
        // Inline ancestors (below `b`) of the fragments and floats.
        let mut seen: Vec<NodeId> = Vec::new();
        let mut roots: Vec<NodeId> = Vec::new();
        let starts = b.lines.iter().flat_map(|l| l.fragments.iter()).map(|f| f.node)
            .chain(b.children.iter().filter(|c| c.flow.is_float()).map(|c| c.node.and_then(|n| self.ctx.doc.parent(n))));
        for start in starts {
            let mut cur = start;
            while let Some(n) = cur {
                if Some(n) == b.node || seen.contains(&n) {
                    break;
                }
                seen.push(n);
                if self.ctx.styles.get(n).is_some_and(|st| st.display == rabbithole_style::Display::Inline && paint_effects(st).0 < 1.0 && st.visibility != Visibility::Hidden) {
                    roots.retain(|&r| !self.in_inline(Some(r), n, b));
                    if !roots.iter().any(|&r| self.in_inline(Some(n), r, b)) {
                        roots.push(n);
                    }
                }
                cur = self.ctx.doc.parent(n);
            }
        }
        roots
    }

    /// Is `node` `root` or inside it (stopping at the block `b`)?
    fn in_inline(&self, node: Option<NodeId>, root: NodeId, b: &'t LayoutBox) -> bool {
        let mut cur = node;
        while let Some(n) = cur {
            if n == root {
                return true;
            }
            if Some(n) == b.node {
                return false;
            }
            cur = self.ctx.doc.parent(n);
        }
        false
    }

    fn paint_lines(&mut self, b: &'t LayoutBox) {
        self.paint_lines_grouped(b);
        if self.any_inline_outline && self.inline_group.is_none() {
            self.paint_inline_outlines(b);
        }
    }

    /// The outlines of the inline elements' fragments, over the lines.
    fn paint_inline_outlines(&mut self, b: &'t LayoutBox) {
        for line in &b.lines {
            for f in &line.fragments {
                let FragmentKind::InlineBox { style, .. } = &f.kind else { continue };
                // (Empty pieces at line ends get none; a clip-path, which
                // would clip the outline, is left to the element's group.)
                if style.outline_width <= 0.0 || !style.outline_style.is_visible() || style.visibility == Visibility::Hidden || f.rect.w <= 0.01 || f.rect.h <= 0.01 || style.clip_path.is_some() {
                    continue;
                }
                let w = style.outline_width;
                let r = outline_rect(f.rect, w, style.used_outline_offset());
                if !self.visible(&r) {
                    continue;
                }
                let color = style.outline_color.unwrap_or(if style.outline_auto { style.accent_color.unwrap_or(style.color) } else { style.color });
                self.list.push(DisplayItem::Border { rect: r, widths: [w; 4], colors: [color; 4], styles: [style.outline_style; 4], radii: [(0.0, 0.0); 4] });
            }
        }
    }

    /// Keep the original hit regions, including transformed children,
    /// but discard the ink and every index into the discarded items.
    fn hits_only(&mut self, paint: impl FnOnce(&mut Self)) {
        let start = self.list.items.len();
        let sticky = self.list.sticky.len();
        let fixed = self.list.fixed_bounds.len();
        let blends = self.blends;
        paint(self);
        self.list.items.truncate(start);
        self.list.sticky.truncate(sticky);
        self.list.fixed_bounds.truncate(fixed);
        self.forget_scrollers(start);
        self.forget_runs(start);
        self.blends = blends;
    }

    /// Positioned descendants can paint in another phase, even before
    /// the line itself. Tag only those originating in an elided atomic
    /// inline, leaving their place in the hit order intact.
    fn elide_deferred(&self, b: &'t LayoutBox, out: &mut [Deferred<'t>]) {
        fn collect(c: &LayoutBox, hidden: &mut std::collections::HashSet<usize>) {
            if c.is_positioned() || c.is_stacking_context() || c.flow == Flow::Absolute {
                hidden.insert(c as *const LayoutBox as usize);
                if c.is_stacking_context() { return; }
            }
            for child in &c.children {
                collect(child, hidden);
            }
        }
        let mut hidden = std::collections::HashSet::new();
        for (index, line) in b.lines.iter().enumerate() {
            let Some(mut marker) = self.line_ellipsis(b, line, index) else { continue };
            for f in &line.fragments {
                if let FragmentKind::Box(index) = f.kind {
                    if !marker.atomic(f) {
                        collect(&b.children[index], &mut hidden);
                    }
                }
            }
        }
        if !hidden.is_empty() {
            for d in out {
                d.elided |= hidden.contains(&(d.b as *const LayoutBox as usize));
            }
        }
    }

    fn line_ellipsis(&self, b: &'t LayoutBox, line: &'t crate::tree::LineBox, index: usize) -> Option<crate::ellipsis::Ellipsis<'t>> {
        let marker = b.inline_overflow.as_deref()?.marker.as_ref()?;
        // Show selected text, including the part displaced by the marker.
        if self.list.selection.is_some() && self.sel.as_ref().is_some_and(|s| line.fragments.iter().any(|f| {
            s.frags.get(&(f as *const Fragment as usize)).is_some_and(|r| r.iter().any(|&(_, _, i)| s.overlays[i].is_selection))
        })) {
            return None;
        }
        crate::ellipsis::Ellipsis::new(b, line, index, marker)
    }

    fn paint_lines_grouped(&mut self, b: &'t LayoutBox) {
        let groups = self.inline_opacity_roots(b);
        if groups.is_empty() {
            return self.paint_lines_only(b);
        }
        // Each group is painted, in one layer, where its first fragment is
        // (groups holding only floats paint in the float phase).
        let mut painted: Vec<NodeId> = Vec::new();

        for (index, line) in b.lines.iter().enumerate() {
            let mut ellipsis = self.line_ellipsis(b, line, index);
            for f in &line.fragments {
                let group = groups.iter().copied().find(|&r| self.in_inline(f.node, r, b));
                // The marker belongs to the block, outside the group.
                // Its position still depends on the text inside the group.
                if let (Some(_), Some(e)) = (group, ellipsis.as_mut()) {
                    match f.kind {
                        FragmentKind::Text { .. } => { let _ = e.text(f, &mut self.ellipsis_widths); }
                        FragmentKind::Box(_) => { e.atomic(f); }
                        _ => {}
                    }
                }
                match group {
                    Some(r) if !painted.contains(&r) => {
                        painted.push(r);
                        self.paint_inline_group(b, r);
                    }
                    Some(_) => {}
                    None => self.paint_fragment(b, line, f, ellipsis.as_mut()),
                }
            }
            if let Some(marker) = ellipsis {
                marker.paint(b, line, self.flipped, |f| self.paint_fragment(b, line, f, None));
            }
        }
    }

    /// What the inline element `root` paints in the block `b`: its pieces
    /// on the lines and the blocks that split it.
    fn paint_inline_capture(&mut self, b: &'t LayoutBox, root: NodeId) {
        let saved = self.inline_group.replace(root);
        for (index, line) in b.lines.iter().enumerate() {
            let mut ellipsis = self.line_ellipsis(b, line, index);
            for f in &line.fragments {
                if self.in_inline(f.node, root, b) {
                    self.paint_fragment(b, line, f, ellipsis.as_mut());
                }
            }
        }
        self.inline_group = saved;
        for c in &b.children {
            match c.node {
                Some(n) if self.ctx.doc.is_shadow_including_inclusive_ancestor(root, n) => {
                    if !b.lines.iter().flat_map(|l| l.fragments.iter()).any(|f| f.node == Some(n)) {
                        self.paint_stacking_context(c, c.rect);
                    }
                }
                None => self.paint_inline_capture(c, root),
                Some(_) if c.kind == BoxKind::AnonymousBlock => self.paint_inline_capture(c, root),
                Some(_) => {}
            }
        }
    }

    /// Whether the fragment `f` of the block `b` belongs to an inline element
    /// a view transition paints through its pseudo-elements.
    fn vt_hides_fragment(&self, f: &Fragment, b: &LayoutBox) -> bool {
        let Some(hidden) = self.vt_hidden.filter(|h| !h.is_empty()) else { return false };
        let mut cur = f.node;
        while let Some(n) = cur.filter(|&n| Some(n) != b.node) {
            if hidden.contains(&n) {
                return self.vt_keep != Some(n);
            }
            cur = self.ctx.doc.parent(n);
        }
        false
    }

    /// One inline element with opacity, its fragments on every line and its
    /// floats, composited as a single layer.
    fn paint_inline_group(&mut self, b: &'t LayoutBox, root: NodeId) {
        let mut bounds: Option<Rect> = None;
        let mut grow = |r: Rect| bounds = Some(bounds.map_or(r, |b| b.union(&r)));
        let mut opacity = 1.0;
        for f in b.lines.iter().flat_map(|l| l.fragments.iter()) {
            if self.in_inline(f.node, root, b) {
                grow(f.rect);
                if f.node == Some(root) {
                    if let FragmentKind::InlineBox { style, .. } = &f.kind {
                        opacity = paint_effects(style).0;
                    }
                }
            }
        }
        if let Some(st) = self.ctx.styles.get(root) {
            opacity = paint_effects(st).0;
        }
        let floats: Vec<&'t LayoutBox> = b.children.iter().filter(|c| c.flow.is_float() && !Self::is_deferred(c) && !c.clamped && self.in_inline(c.node, root, b)).collect();
        for c in &floats {
            grow(c.subtree_bounds());
        }
        let Some(r) = bounds else { return };
        // (Room for glyph overhang, shadows and outlines.)
        let pad = 64.0;
        let r = Rect::new(r.x - pad, r.y - pad, r.w + 2.0 * pad, r.h + 2.0 * pad);
        let start = self.list.items.len();
        self.list.push(DisplayItem::PushLayer(r));
        let saved = self.inline_group.replace(root);
        for c in floats {
            self.paint_float_or_atomic(c);
        }
        for (index, line) in b.lines.iter().enumerate() {
            let mut ellipsis = self.line_ellipsis(b, line, index);
            for f in &line.fragments {
                if self.in_inline(f.node, root, b) {
                    self.paint_fragment(b, line, f, ellipsis.as_mut());
                }
            }
        }
        self.inline_group = saved;
        if opacity <= 0.0 {
            // Invisible: keep the hits, drop the paint.
            self.list.items.truncate(start);
            self.forget_scrollers(start);
            self.forget_runs(start);
            return;
        }
        self.list.push(DisplayItem::PopLayer(opacity));
    }

    /// The box shadows of an inline box fragment. `cut` names the broken
    /// (left, right) sides of a sliced one: its shadows are those of a box
    /// that goes on past them, cut off there (`box-decoration-break: slice`).
    fn paint_fragment_shadows(&mut self, geom: &BoxGeometry, shadows: &[Shadow], cut: Option<(bool, bool)>, inset: bool) {
        let Some((left, right)) = cut else {
            background::paint_box_shadows(self.list, geom, shadows, inset);
            return;
        };
        let reach = shadows.iter().map(|s| s.x.abs() + s.y.abs() + s.spread.abs() + 2.0 * s.blur).fold(1.0, f32::max);
        let (before, after) = (if left { 2.0 * reach } else { 0.0 }, if right { 2.0 * reach } else { 0.0 });
        let widen = |r: Rect| Rect::new(r.x - before, r.y, r.w + before + after, r.h);
        let longer = BoxGeometry { border: widen(geom.border), padding: widen(geom.padding), ..*geom };
        let b = geom.border;
        let from = if left { b.x } else { b.x - 1.0e4 };
        let to = if right { b.right() } else { b.right() + 1.0e4 };
        self.list.push(DisplayItem::PushClip(Rect::new(from, b.y - 1.0e4, to - from, b.h + 2.0e4)));
        background::paint_box_shadows(self.list, &longer, shadows, inset);
        self.list.push(DisplayItem::PopClip);
    }

    fn paint_lines_only(&mut self, b: &'t LayoutBox) {
        for (index, line) in b.lines.iter().enumerate() {
            if !self.visible(&line.rect) && !line.rect.is_empty() && line.fragments.iter().all(|f| !self.visible(&f.rect)) {
                continue;
            }
            let mut ellipsis = self.line_ellipsis(b, line, index);
            for f in &line.fragments {
                self.paint_fragment(b, line, f, ellipsis.as_mut());
            }
            if let Some(marker) = ellipsis {
                marker.paint(b, line, self.flipped, |f| self.paint_fragment(b, line, f, None));
            }
        }
    }

    fn paint_fragment(&mut self, b: &'t LayoutBox, line: &'t crate::tree::LineBox, f: &Fragment, ellipsis: Option<&mut crate::ellipsis::Ellipsis<'_>>) {
        if self.vt_hides_fragment(f, b) {
            return;
        }
        {
            {
                match &f.kind {
                    FragmentKind::InlineBox {
                        style,
                        left_edge,
                        right_edge,
                    } => {
                        if style.visibility == Visibility::Hidden {
                            return;
                        }
                        let radii = background::inline_radii(style, f.rect, *left_edge, *right_edge);
                        if !f.inert {
                            self.record_rounded_hit(f.rect, f.node, radii, style);
                        }
                        let shaped = background::shaped_corners(style, radii);
                        let shaped_radii = radii;
                        let radii = background::round_corners(style, radii);
                        let bw = style.border_width;
                        let widths = [bw.top, if *right_edge { bw.right } else { 0.0 }, bw.bottom, if *left_edge { bw.left } else { 0.0 }];
                        let geom = BoxGeometry {
                            border: f.rect,
                            padding: Rect::new(f.rect.x + widths[3], f.rect.y + widths[0], (f.rect.w - widths[1] - widths[3]).max(0.0), (f.rect.h - widths[0] - widths[2]).max(0.0)),
                            content: f.rect,
                            radii,
                            border_width: rabbithole_style::Edges { top: widths[0], right: widths[1], bottom: widths[2], left: widths[3] },
                            scrolled: None,
                        };
                        let vp = Rect::new(self.ctx.page_scroll.0, self.ctx.page_scroll.1, self.ctx.viewport_width, self.ctx.viewport_height);
                        let cut = (!style.box_shadow.is_empty() && !(*left_edge && *right_edge)).then_some((!*left_edge, !*right_edge));
                        self.paint_fragment_shadows(&geom, &style.box_shadow, cut, false);
                        if shaped {
                            let path = rabbithole_style::shapes::corner_shaped_path(f.rect, shaped_radii, style.corner_shape);
                            self.list.push(DisplayItem::PushClipPath {
                                bounds: f.rect, clip: PaintClip::path(path, FillRule::NonZero, None),
                                anchor: Point::new(f.rect.x, f.rect.y),
                            });
                        }
                        if style.background_layers.iter().any(|l| l.clip_text) {
                            // `background-clip: text` on an inline box: the
                            // masked layers show only through the glyphs of
                            // the element's text on this line.
                            let (boxed, texty, _) = split_masked_backgrounds(style);
                            background::paint_backgrounds(self.list, &geom, &boxed, self.ctx.background_images, vp);
                            let mask = self.inline_text_mask(line, f.node);
                            self.list.push(DisplayItem::PushLayer(f.rect));
                            background::paint_backgrounds(self.list, &geom, &texty, self.ctx.background_images, vp);
                            self.list.push(DisplayItem::LayerMask(mask));
                            self.list.push(DisplayItem::PopLayer(1.0));
                        } else {
                            background::paint_backgrounds(self.list, &geom, style, self.ctx.background_images, vp);
                        }
                        self.paint_fragment_shadows(&geom, &style.box_shadow, cut, true);
                        if style.has_visible_border() {
                            let bs = style.border_style;
                            let bc = style.border_color;
                            self.list.push(DisplayItem::Border {
                                rect: f.rect,
                                widths,
                                colors: [bc.top, bc.right, bc.bottom, bc.left],
                                styles: [bs.top, bs.right, bs.bottom, bs.left],
                                radii,
                            });
                        }
                        if shaped {
                            self.list.push(DisplayItem::PopClip);
                        }
                    }
                    FragmentKind::Text {
                        text,
                        font,
                        size,
                        color,
                        letter_spacing,
                        word_spacing,
                        hidden,
                        decoration_info,
                        shadows,
                        stroke,
                        small_caps,
                        oblique,
                        emphasis,
                        src,
                    } => {
                        if *hidden {
                            return;
                        }
                        if !f.inert {
                            let mut node = f.node;
                            let doc = self.ctx.doc;
                            if !doc.shadow_roots.is_empty() {
                                if let Some(parent) = crate::tree::text_src(*src).and_then(|source| doc.parent(source)) {
                                    // Flattening a slot omits its box, but
                                    // a hit on fallback text targets its
                                    // parent slot. Direct shadow-root text
                                    // targets the host.
                                    node = match doc.tag(parent) {
                                        Some("slot") => Some(parent),
                                        Some("#shadow-root") => doc.shadow_host(parent).or(node),
                                        _ => node,
                                    };
                                }
                                if let Some(node) = node {
                                    self.record_inline_shadow_hosts(f.rect, node, &line.fragments);
                                }
                            }
                            if b.pseudo == Some(PseudoElement::DetailsSummary) {
                                self.record_box_hit(f.rect, b, [(0.0, 0.0); 4]);
                            } else {
                                self.record_hit(f.rect, node);
                            }
                        }
                        let cut = if let Some(ellipsis) = ellipsis {
                            let Some(run) = ellipsis.text(f, &mut self.ellipsis_widths) else { return };
                            Some(run)
                        } else {
                            None
                        };
                        let (rect, text): (_, &str) = match &cut {
                            Some((r, t, _)) => (*r, t),
                            None => (f.rect, text),
                        };
                        if !self.visible(&rect) {
                            return;
                        }
                        // Its web font in the `font-display` block period:
                        // laid out with the fallback, painted invisible.
                        let mut shown = None;
                        if self.ctx.fonts.awaits_faces() {
                            shown = f.node.and_then(|n| self.ctx.styles.get(n)).and_then(|s| {
                                self.ctx.fonts.parts_painted(&s.font_family_list, s.font_weight, s.is_italic(), s.font_stretch_percent(), text)
                            });
                            if shown.as_ref().is_some_and(|parts| parts.is_empty()) {
                                return;
                            }
                        }
                        let from = self.list.items.len();
                        if self.flipped {
                            let cy = rect.y + rect.h / 2.0;
                            self.list.push(DisplayItem::PushTransform([1.0, 0.0, 0.0, -1.0, 0.0, 2.0 * cy]));
                        }
                        // Underlines and overlines go under the text,
                        // line-throughs over it (CSS Text Decoration 3 §2.1).
                        // Text shadows also shadow the decorations, all
                        // below the text and its decorations (CSS Text
                        // Decoration 3 §4): one layer per shadow, the
                        // first on top.
                        let decoration_info = decoration_info.as_deref();
                        if let Some(decoration_info) = decoration_info {
                            for sh in shadows.iter().rev() {
                                let off = Some((sh.x, sh.y, sh.color));
                                self.paint_decorations(rect, f.baseline, *font, *size, (text, *letter_spacing, *word_spacing), decoration_info, false, off);
                                self.list.push(DisplayItem::Text {
                                    x: rect.x,
                                    y: f.baseline,
                                    font: *font,
                                    size: *size,
                                    color: Color::TRANSPARENT,
                                    text: text.to_string(),
                                    letter_spacing: *letter_spacing,
                                    word_spacing: *word_spacing,
                                    shadows: Box::new([sh.clone()]),
                                    stroke: None,
                                    small_caps: *small_caps,
                                    oblique: *oblique,
                                });
                                self.paint_decorations(rect, f.baseline, *font, *size, (text, *letter_spacing, *word_spacing), decoration_info, true, off);
                            }
                            self.paint_decorations(rect, f.baseline, *font, *size, (text, *letter_spacing, *word_spacing), decoration_info, false, None);
                        }
                        let item = DisplayItem::Text {
                            x: rect.x,
                            y: f.baseline,
                            font: *font,
                            size: *size,
                            color: *color,
                            text: text.to_string(),
                            letter_spacing: *letter_spacing,
                            word_spacing: *word_spacing,
                            shadows: if decoration_info.is_some() { Box::default() } else { shadows.clone() },
                            stroke: stroke.as_deref().copied(),
                            small_caps: *small_caps,
                            oblique: *oblique,
                        };
                        match self.sel.as_ref().and_then(|s| s.frags.get(&(f as *const Fragment as usize)).cloned()) {
                            None => self.list.push(item),
                            Some(mut ranges) => {
                                if let Some((_, _, removed)) = &cut {
                                    crate::ellipsis::clip_highlights(text, *removed, &mut ranges);
                                }
                                if ranges.is_empty() {
                                    self.list.push(item);
                                } else {
                                    self.paint_highlighted_text(rect, f.baseline, item, &ranges, crate::tree::text_src(*src), decoration_info);
                                }
                            }
                        }
                        if let Some(decoration_info) = decoration_info {
                            self.paint_decorations(rect, f.baseline, *font, *size, (text, *letter_spacing, *word_spacing), decoration_info, true, None);
                        }
                        if self.flipped {
                            self.list.push(DisplayItem::PopTransform);
                        }
                        if let Some(e) = emphasis {
                            self.paint_emphasis(rect, *font, *size, text, (*letter_spacing, *word_spacing), e);
                        }
                        if let Some(parts) = shown {
                            self.keep_text_parts(from, rect, (text, *font, *size, *letter_spacing, *word_spacing), &parts);
                        }
                    }
                    FragmentKind::Box(i) => {
                        let c = &b.children[*i];
                        let elided = ellipsis.is_some_and(|e| !e.atomic(f));
                        if !Self::is_deferred(c) {
                            if elided {
                                self.hits_only(|p| p.paint_float_or_atomic(c));
                            } else {
                                self.paint_float_or_atomic(c);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Of the items from `from` on, which paint the text in `rect`, keep
    /// what shows the given parts of it (byte ranges): the rest waits for
    /// its web font.
    #[cold]
    fn keep_text_parts(&mut self, from: usize, rect: Rect, (text, font, size, letter_spacing, word_spacing): (&str, FontId, f32, f32, f32), parts: &[(usize, usize)]) {
        let items = self.list.items.split_off(from);
        let run = self.ctx.fonts.shape(font, size, text, letter_spacing);
        // (Reordered text has no place per byte range: all of it waits.)
        if !run.is_sorted_by_key(|g| g.byte_index) {
            return;
        }
        let pad = rect.h.max(size) * 2.0 + 64.0;
        let x_at = |b: usize| match run.get(run.partition_point(|g| g.byte_index < b)) {
            Some(g) => rect.x + g.x + crate::tree::word_spacing_before(text, b, word_spacing),
            None => rect.right(),
        };
        for &(a, b) in parts {
            let x0 = if a == 0 { rect.x - pad } else { x_at(a) };
            let x1 = if b >= text.len() { rect.right() + pad } else { x_at(b) };
            self.list.push(DisplayItem::PushClip(Rect::new(x0, rect.y - pad, (x1 - x0).max(0.0), rect.h + 2.0 * pad)));
            self.list.items.extend(items.iter().cloned());
            self.list.push(DisplayItem::PopClip);
        }
    }

    /// Paint a text fragment with highlighted parts (the selection, custom
    /// highlights): `ranges` are (start byte, end byte, overlay) in
    /// overlay order. Highlight backgrounds go under the text; each part
    /// of the text takes the colors of the topmost highlight that sets
    /// them (CSS Pseudo-Elements 4 §3.6, CSS Custom Highlight API §5).
    fn paint_highlighted_text(&mut self, rect: Rect, baseline: f32, item: DisplayItem, ranges: &[(usize, usize, usize)], src: Option<NodeId>, decorations: Option<&DecorationInfo>) {
        use rabbithole_style::highlight::HighlightStyle;
        let DisplayItem::Text { font, size, ref text, letter_spacing, word_spacing, stroke, .. } = item else {
            self.list.push(item);
            return;
        };
        let fonts = self.ctx.fonts;
        let advance = |b: usize| -> f32 {
            let b = b.min(text.len());
            if b >= text.len() && b > 0 {
                return rect.w.max(fonts.measure(font, size, text) + letter_spacing * text.chars().count() as f32 + crate::tree::word_spacing_before(text, text.len(), word_spacing));
            }
            let prefix = &text[..b];
            if prefix.is_empty() {
                return 0.0;
            }
            fonts.measure(font, size, prefix) + letter_spacing * prefix.chars().count() as f32 + crate::tree::word_spacing_before(prefix, prefix.len(), word_spacing)
        };
        // From the left edge to each end of a part, whichever way it runs.
        let leftwards = crate::selection::runs_leftwards(text);
        let ends = |b0: usize, b1: usize| -> (f32, f32) {
            let (a, b) = (advance(b0), advance(b1));
            if leftwards { (rect.right() - b.min(rect.w), rect.right() - a) } else { (rect.x + a, rect.x + b) }
        };
        let originating = src.and_then(|t| self.ctx.doc.flat_parent(t).or_else(|| self.ctx.doc.parent(t)));
        // Resolved colors per overlay: (background, text color, shadows,
        // decoration); None when the overlay paints nothing here.
        let defaults = rabbithole_style::highlight::default_selection_colors();
        let resolve = |oi: usize| -> Option<HighlightStyle> {
            let o = &self.sel.as_ref()?.overlays[oi];
            match (originating.and_then(|e| o.styles.and_then(|s| s.get(e))), o.is_selection) {
                (Some(h), _) => Some(h.clone()),
                (None, true) => Some(HighlightStyle { background: Some(defaults.0), color: Some(defaults.1), ..Default::default() }),
                (None, false) => None,
            }
        };
        let base_color = match &item {
            DisplayItem::Text { color, .. } => *color,
            _ => Color::BLACK,
        };
        let styles: Vec<Option<HighlightStyle>> = ranges
            .iter()
            .map(|r| {
                resolve(r.2).map(|mut h| {
                    if h.background_is_currentcolor {
                        h.background = Some(h.color.unwrap_or(base_color));
                    }
                    h
                })
            })
            .collect();
        // Clips extend well past the glyph box (ascenders, italics).
        let pad = rect.h.max(size) * 2.0 + 64.0;
        let (top, height) = (rect.y - pad, rect.h + 2.0 * pad);
        let span = |b0: usize, b1: usize| -> (f32, f32) {
            let (x0, x1) = ends(b0, b1);
            let (first, last) = (b0 <= crate::selection::direction_mark(text), b1 >= text.len());
            let (left, right) = if leftwards { (last, first) } else { (first, last) };
            (if left { rect.x - pad } else { x0 }, if right { rect.right() + pad } else { x1 })
        };
        // Backgrounds, lowest highlight first.
        for (&(b0, b1, _), st) in ranges.iter().zip(&styles) {
            let Some(bg) = st.as_ref().and_then(|s| s.background).filter(|c| !c.is_transparent()) else { continue };
            let (x0, x1) = ends(b0, b1);
            if x1 > x0 {
                self.list.push(DisplayItem::Rect { rect: Rect::new(x0, rect.y, x1 - x0, rect.h), color: bg, radius: 0.0 });
                if let Some(decorations) = decorations {
                    // The originating underlines stay visible over it.
                    self.list.push(DisplayItem::PushClip(Rect::new(x0, top, x1 - x0, height)));
                    self.paint_decorations(rect, baseline, font, size, (text, letter_spacing, word_spacing), decorations, false, None);
                    self.list.push(DisplayItem::PopClip);
                }
            }
        }
        // Text, in parts colored by the topmost highlight that sets a color
        // or shadows there (None: the originating text).
        let mut cuts: Vec<usize> = vec![0, text.len()];
        for &(b0, b1, _) in ranges {
            cuts.push(b0);
            cuts.push(b1);
        }
        cuts.sort_unstable();
        cuts.dedup();
        let mut parts: Vec<(usize, usize, Option<usize>)> = Vec::new();
        for w in cuts.windows(2) {
            let (a, b) = (w[0], w[1]);
            if a >= b {
                continue;
            }
            let mut active = ranges.iter().enumerate().rev()
                .filter(|(i, r)| r.0 <= a && b <= r.1 && styles[*i].is_some())
                .map(|(i, _)| i);
            // Compatibility fill/stroke properties do not apply to a
            // highlight. Even an overlay with only a background drops the
            // originating outline, without hiding a lower highlight color.
            let outlined = stroke.and_then(|_| active.clone().next());
            let top_style = active.find(|&i| styles[i].as_ref().is_some_and(|s| s.color.is_some() || s.shadows.is_some())).or(outlined);
            match parts.last_mut() {
                Some(last) if last.1 == a && last.2.map(|i| &styles[i]) == top_style.map(|i| &styles[i]) => last.1 = b,
                _ => parts.push((a, b, top_style)),
            }
        }
        // A stroke belongs to the whole glyph, even when it extends into
        // an adjacent highlight. Paint independent pieces without a clip
        // only if shaping them separately gives the very same glyphs at
        // the same positions. Joined scripts, ligatures split by the
        // boundary and reordered text keep the full-run clip below.
        let shaped = match &item {
            DisplayItem::Text { stroke: Some(_), small_caps: false, shadows, .. }
                if parts.len() > 1 && shadows.is_empty() && word_spacing == 0.0 =>
            {
                Some(fonts.shape(font, size, text, letter_spacing))
                    .filter(|run| run.is_sorted_by_key(|g| g.byte_index))
            }
            _ => None,
        };
        for &(a, b, st) in &parts {
            let whole = a == 0 && b >= text.len();
            let mut piece = match st.and_then(|i| styles[i].as_ref()) {
                None => item.clone(),
                Some(h) => match &item {
                    DisplayItem::Text { x, y, font, size, color, text, letter_spacing, word_spacing, shadows, small_caps, oblique, .. } => DisplayItem::Text {
                        x: *x,
                        y: *y,
                        font: *font,
                        size: *size,
                        color: h.color.unwrap_or(*color),
                        text: text.clone(),
                        letter_spacing: *letter_spacing,
                        word_spacing: *word_spacing,
                        shadows: h.shadows.as_deref().map_or_else(|| shadows.clone(), Box::from),
                        stroke: None,
                        small_caps: *small_caps,
                        oblique: *oblique,
                    },
                    other => other.clone(),
                },
            };
            if let (Some(run), DisplayItem::Text { x, text, .. }) = (&shaped, &mut piece) {
                let glyphs = &run[run.partition_point(|g| g.byte_index < a)..run.partition_point(|g| g.byte_index < b)];
                if let (Some(first), Some(sub)) = (glyphs.first(), text.get(a..b)) {
                    let mut isolated = fonts.shape(font, size, sub, letter_spacing);
                    for g in &mut isolated {
                        g.byte_index += a;
                        g.x += first.x;
                    }
                    if isolated == glyphs {
                        *x += first.x;
                        text.truncate(b);
                        text.drain(..a);
                        self.list.push(piece);
                        continue;
                    }
                }
            }
            if whole {
                self.list.push(piece);
            } else {
                let (x0, x1) = span(a, b);
                self.list.push(DisplayItem::PushClip(Rect::new(x0, top, (x1 - x0).max(0.0), height)));
                self.list.push(piece);
                self.list.push(DisplayItem::PopClip);
            }
        }
        // The highlights' own text decorations (simple metrics).
        for (&(b0, b1, _), st) in ranges.iter().zip(&styles) {
            let Some(h) = st else { continue };
            let Some((lines, dcolor, style)) = h.decoration else { continue };
            if !lines.any() {
                continue;
            }
            let dc = dcolor.or(h.color).unwrap_or(Color::BLACK);
            let (x0, x1) = ends(b0, b1);
            let m = fonts.metrics(font, size);
            let w = (size / 14.0).max(1.0);
            let mut line = |y: f32| self.list.push(DisplayItem::Line { x0, y0: y, x1, y1: y, width: w, color: dc, style });
            if lines.underline {
                line(baseline + (m.descent * 0.5).max(w));
            }
            if lines.overline {
                line(baseline - m.ascent + w / 2.0);
            }
            if lines.line_through {
                line(baseline - m.ascent * 0.3);
            }
        }
    }

    /// Paint emphasis marks centered over (or under) each character of a
    /// text fragment, at half the font size, touching the glyph box.
    fn paint_emphasis(&mut self, rect: Rect, font: rabbithole_gfx::FontId, size: f32, text: &str, (letter_spacing, word_spacing): (f32, f32), e: &crate::tree::Emphasis) {
        let fonts = self.ctx.fonts;
        let msize = size / 2.0;
        let mm = fonts.metrics(font, msize);
        let mw = fonts.measure(font, msize, &e.mark);
        let y = if e.over { rect.y - mm.descent } else { rect.bottom() + mm.ascent };
        let glyphs = fonts.shape(font, size, text, letter_spacing);
        let mut i = 0;
        while i < glyphs.len() {
            let g = glyphs[i];
            let mut adv = g.advance;
            let mut j = i + 1;
            while j < glyphs.len() && glyphs[j].byte_index == g.byte_index {
                adv += glyphs[j].advance;
                j += 1;
            }
            i = j;
            let Some(ch) = text.get(g.byte_index..).and_then(|t| t.chars().next()) else { continue };
            if emphasis_skips(ch) {
                continue;
            }
            let x = rect.x + g.x + crate::tree::word_spacing_before(text, g.byte_index, word_spacing) + (adv - letter_spacing - mw) / 2.0;
            if self.flipped {
                let cy = y - mm.ascent + (mm.ascent + mm.descent) / 2.0;
                self.list.push(DisplayItem::PushTransform([1.0, 0.0, 0.0, -1.0, 0.0, 2.0 * cy]));
            }
            self.list.push(DisplayItem::Text {
                x,
                y,
                font,
                size: msize,
                color: e.color,
                text: e.mark.to_string(),
                letter_spacing: 0.0,
                        word_spacing: 0.0,
                shadows: Box::default(),
                stroke: None,
                small_caps: false,
                oblique: false,
            });
            if self.flipped {
                self.list.push(DisplayItem::PopTransform);
            }
        }
    }

    /// Paint the underlines and overlines (`through` false) or the
    /// line-throughs (`through` true) of a text fragment.
    #[allow(clippy::too_many_arguments)]
    /// `shadow`: paint them as the shadow (offset, color) of a text-shadow.
    fn paint_decorations(&mut self, rect: Rect, baseline: f32, font: rabbithole_gfx::FontId, size: f32, text: (&str, f32, f32), info: &DecorationInfo, through: bool, shadow: Option<(f32, f32, Color)>) {
        let (rect, baseline) = match shadow {
            Some((dx, dy, _)) => (Rect::new(rect.x + dx, rect.y + dy, rect.w, rect.h), baseline + dy),
            None => (rect, baseline),
        };
        // Ink of the glyphs crossing underlines and overlines (skipped),
        // computed once per fragment.
        let mut ink: Option<std::rc::Rc<Vec<(f32, f32, f32, f32)>>> = None;
        let text_baseline = baseline;
        let fm = self.ctx.fonts.decoration_metrics(font, size, &info.variations);
        for d in &info.list {
            let (x0, x1) = d.extent.map(|(a, b)| (rect.x + a, rect.x + b)).unwrap_or((rect.x, rect.right()));
            let x0 = if info.skip_spaces.0 > 0.0 { x0.max(rect.x + info.skip_spaces.0) } else { x0 };
            let x1 = if info.skip_spaces.1 > 0.0 { x1.min(rect.right() - info.skip_spaces.1) } else { x1 };
            let (bo, asc, desc) = d.metrics;
            let baseline = baseline + bo;
            if x1 <= x0 {
                continue;
            }
            let auto_t = (size / 16.0).max(1.0);
            let thick = |from: Option<(f32, f32)>| -> f32 {
                match d.thickness {
                    Some(t) => t.max(0.0),
                    None if d.from_font => from.map(|m| m.1).filter(|t| *t > 0.0).unwrap_or(auto_t),
                    None => auto_t,
                }
            };
            // Decoration lines are snapped to device pixels (whole-pixel
            // thickness, at least 1px; pixel-aligned ends so the pieces of a
            // line over adjacent fragments join seamlessly), as in Blink.
            let (x0, x1) = (x0.round(), x1.round());
            // (Not for a decoration propagated across a baseline shift: its
            // line does not follow these glyphs.)
            let skip = !through && info.skip_ink != 1 && bo.abs() < 0.01 && (d.lines.underline || d.lines.overline);
            if skip && ink.is_none() {
                ink = Some(glyph_ink(self.ctx.fonts, font, size, text.0, (text.1, text.2), info.skip_ink == 2));
            }
            let (ink_x, ink_y) = (rect.x, text_baseline);
            let list = &mut self.list;
            let mut line = |top: f32, t: f32| {
                if t <= 0.0 || x1 <= x0 {
                    return;
                }
                let t = t.round().max(1.0);
                let top = top.round();
                let y = top + t / 2.0;
                let color = shadow.map_or(d.color, |s| s.2);
                let mut push = |a: f32, b: f32| {
                    if b > a {
                        list.push(DisplayItem::Line { x0: a, y0: y, x1: b, y1: y, width: t, color, style: d.style });
                    }
                };
                match ink.as_deref().filter(|_| skip) {
                    Some(ink) => {
                        // `text-decoration-skip-ink`: gaps where glyphs
                        // cross the line, padded by its thickness.
                        let mut gaps: Vec<(f32, f32)> = Vec::new();
                        for &(gx0, gx1, gy0, gy1) in ink.iter() {
                            let (gx0, gx1, gy0, gy1) = (gx0 + ink_x, gx1 + ink_x, gy0 + ink_y, gy1 + ink_y);
                            if gy1 < top || gy0 > top + t {
                                continue;
                            }
                            // (The clearance stops growing with thick lines.)
                            gaps.push((gx0 - t.min(13.0), gx1 + t.min(13.0)));
                        }
                        gaps.sort_by(|a, b| a.0.total_cmp(&b.0));
                        let mut x = x0;
                        for (a, b) in gaps {
                            if a > x {
                                push(x, a.min(x1).round());
                            }
                            x = x.max(b.round());
                        }
                        push(x, x1);
                    }
                    None => push(x0, x1),
                }
            };
            if through {
                if d.lines.line_through {
                    let t = thick(fm.strikeout);
                    line(baseline - size * 0.3 - t / 2.0, t);
                }
                continue;
            }
            if d.lines.underline {
                let t = thick(fm.underline);
                let pos = d.underline_position;
                let top = if pos.under {
                    baseline + desc + d.underline_offset.unwrap_or(0.0)
                } else if pos.from_font && fm.underline.is_some() {
                    fm.underline.map(|(p, _)| baseline - p).unwrap_or(baseline) + d.underline_offset.unwrap_or(0.0)
                } else if let Some(o) = d.underline_offset {
                    baseline + o
                } else {
                    // The gap below the baseline is the automatic
                    // thickness: a thicker line grows downwards.
                    baseline + if d.thickness.is_some() { auto_t.min(t) } else { t }
                };
                line(top, t);
            }
            if d.lines.overline {
                let t = thick(fm.underline);
                // A thicker overline grows upwards, away from the text.
                let grown = if d.thickness.is_some() { (t - auto_t).max(0.0) } else { 0.0 };
                line(baseline - asc - grown, t);
            }
        }
    }
}

/// For `text-decoration-skip-ink`: per glyph of `text` (drawn at `x` on
/// `baseline`), the extent of its ink in each band of rows, as
/// (x0, x1, y0, y1) boxes — one per bitmap row with ink, so a line only
/// skips where the glyph actually crosses it. Ideographs are skipped
/// only with `all`.
#[allow(clippy::too_many_arguments)]
fn glyph_ink(fonts: &rabbithole_gfx::FontContext, font: rabbithole_gfx::FontId, size: f32, text: &str, (letter_spacing, word_spacing): (f32, f32), all: bool) -> std::rc::Rc<Vec<(f32, f32, f32, f32)>> {
    // The ink relative to the origin is cached across display list builds
    // (the same texts are decorated again on every rebuild), looked up by
    // a hash of the run without allocating.
    type Key = (usize, u32, u32, u32, bool, u64);
    type Ink = std::rc::Rc<Vec<(f32, f32, f32, f32)>>;
    rabbithole_tls::thread_local! {
        static INK: std::cell::RefCell<std::collections::HashMap<Key, (Box<str>, Ink)>> = Default::default();
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    let key: Key = (font.0 ^ ((fonts as *const rabbithole_gfx::FontContext as usize) << 20), size.to_bits(), letter_spacing.to_bits(), word_spacing.to_bits(), all, h);
    if let Some(r) = INK.with(|c| c.borrow().get(&key).filter(|e| &*e.0 == text).map(|e| e.1.clone())) {
        return r;
    }
    let r = std::rc::Rc::new(glyph_ink_rel(fonts, font, size, text, letter_spacing, word_spacing, all));
    INK.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() > 2048 {
            c.clear();
        }
        c.insert(key, (Box::from(text), r.clone()));
    });
    r
}

/// [`glyph_ink`] relative to the run's origin on its baseline.
fn glyph_ink_rel(fonts: &rabbithole_gfx::FontContext, font: rabbithole_gfx::FontId, size: f32, text: &str, letter_spacing: f32, word_spacing: f32, all: bool) -> Vec<(f32, f32, f32, f32)> {
    let (x, baseline) = (0.0f32, 0.0f32);
    let mut out: Vec<(f32, f32, f32, f32)> = Vec::new();
    for g in fonts.shape(font, size, text, letter_spacing) {
        if !all {
            if let Some(c) = text.get(g.byte_index..).and_then(|t| t.chars().next()) {
                if matches!(c as u32, 0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3FFFD) {
                    continue;
                }
            }
        }
        let bmp = fonts.rasterize(g.font, g.glyph, size);
        if bmp.is_empty() {
            continue;
        }
        let gx = x + g.x + g.dx + bmp.left as f32 + crate::tree::word_spacing_before(text, g.byte_index, word_spacing);
        let gy = baseline - g.dy - bmp.top as f32;
        let w = bmp.width as usize;
        for r in 0..bmp.height as usize {
            let row = &bmp.coverage[r * w..(r + 1) * w];
            let (Some(a), Some(b)) = (row.iter().position(|&c| c > 96), row.iter().rposition(|&c| c > 96)) else { continue };
            let y = gy + r as f32;
            let (x0, x1) = (gx + a as f32, gx + b as f32 + 1.0);
            // Rows with the same extent merge into one box.
            match out.last_mut() {
                Some(last) if last.0 == x0 && last.1 == x1 && (last.3 - y).abs() < 0.01 => last.3 = y + 1.0,
                _ => out.push((x0, x1, y, y + 1.0)),
            }
        }
    }
    out
}

/// Characters that get no emphasis mark: separators, controls and
/// punctuation, other (format, unassigned...) characters (CSS Text
/// Decoration 3 §3.1: Unicode categories Z*, P* and C*).
fn emphasis_skips(c: char) -> bool {
    use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};
    c.is_whitespace()
        || matches!(c.general_category_group(), GeneralCategoryGroup::Punctuation | GeneralCategoryGroup::Separator | GeneralCategoryGroup::Other)
}

/// Split a style's backgrounds for `background-clip: text` /
/// `border-area`: (the layers painted normally, the masked layers clipped
/// to the border box, whether the mask is the text). The background color
/// goes with the masked part when the last layer is masked. (Mixing both
/// kinds masks by the first.)
fn split_masked_backgrounds(style: &rabbithole_style::ComputedStyle) -> (rabbithole_style::ComputedStyle, rabbithole_style::ComputedStyle, bool) {
    let by_text = style.background_layers.iter().any(|l| l.clip_text);
    let masked = |l: &rabbithole_style::BackgroundLayer| if by_text { l.clip_text } else { l.clip_border_area };
    let mut boxed = style.clone();
    let mut texty = style.clone();
    let text_color = style.background_layers.last().is_some_and(|l| masked(l));
    boxed.background_layers.retain(|l| !masked(l));
    texty.background_layers.retain(|l| masked(l));
    // (The image of a box without layers: here either half may have none.)
    boxed.background_image = None;
    texty.background_image = None;
    for l in &mut texty.background_layers {
        l.clip = rabbithole_style::BoxArea::BorderBox;
    }
    if text_color {
        boxed.background_color = Color::TRANSPARENT;
    } else {
        texty.background_color = Color::TRANSPARENT;
    }
    if let Some(last) = boxed.background_layers.last_mut().filter(|_| text_color) {
        last.clip = rabbithole_style::BoxArea::BorderBox;
    }
    (boxed, texty, by_text)
}

// Tiles are rastered on other threads from one shared display list: the list
// and its items must be shareable across threads.
const _: fn() = || {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<DisplayList>();
    send_sync::<DisplayItem>();
    send_sync::<LayerPlan>();
};
