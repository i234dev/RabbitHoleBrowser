//! CSS Scroll Anchoring (https://drafts.csswg.org/css-scroll-anchoring/)
//! for the viewport and for element scroll containers. The engine selects
//! an anchor per scroller in an up-to-date layout (§2.1) and keeps it until
//! the scroll position changes, an adjustment is suppressed or the anchor
//! goes away. After the next layout the scroller moves by the distance the
//! anchor moved, unless a suppression trigger (§2.2.2) applied. Content
//! inserted or resized above the visible area then does not push what the
//! reader is looking at.

use crate::tree::{BoxKind, Flow, FragmentKind, LayoutBox, LayoutTree};
use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::Rect;
use rabbithole_style::{ComputedStyle, Length, Position, StyledTree};
use std::rc::Rc;

/// A selected anchor: its border box when selected (document
/// coordinates; relative to the scroller's content box for an element
/// scroller), the scroll offset then and the computed styles of the elements on its path to
/// the root then, for the suppression triggers.
#[derive(Debug, Clone)]
pub struct ScrollAnchor {
    pub node: NodeId,
    pub rect: Rect,
    /// The element scroller's offset at selection time: the adjustment
    /// starts from it, not from an offset a shrinking layout clamped.
    pub offset: (f32, f32),
    scroller: Option<NodeId>,
    /// The text node in `node`'s lines that was selected: `rect` is that
    /// of its first fragment.
    text: Option<NodeId>,
    path: Vec<(NodeId, Option<Rc<ComputedStyle>>)>,
}

impl LayoutTree {
    /// Select the anchor node for the viewport scrolled to `scroll`
    /// (§2.1). `priority` is a priority candidate (the focused editable
    /// element), used when it is viable. Otherwise the first box in tree
    /// order that is fully visible is selected, descending into partially
    /// visible boxes (one without a selected box inside is selected
    /// itself). Excluded subtrees: `overflow-anchor: none`, fixed, sticky
    /// and absolutely positioned boxes; inner scroll containers are not
    /// descended into (they anchor their own contents). Nothing is
    /// selected at the top of the page.
    pub fn scroll_anchor(&self, scroll: (f32, f32), doc: &Document, styles: &StyledTree, priority: Option<NodeId>) -> Option<ScrollAnchor> {
        let root = &self.root;
        if scroll.1 <= 0.0 || root.style.overflow_anchor_none || root.wm_transform.is_some() {
            return None;
        }
        let pad = root.style.rare.as_ref().and_then(|r| r.scroll()).map(|e| e.padding);
        let view = optimal_region(Rect::new(scroll.0, scroll.1, self.viewport.0, self.viewport.1), pad);
        // (The initial containing block is inside the document scroller.)
        let (node, rect, text) = priority
            .and_then(|p| self.priority_candidate(doc, styles, p, view))
            .map(|(n, r)| (n, r, None))
            .or_else(|| find(root, view, true, &|t| opted_out(doc, styles, t, None)))?;
        Some(ScrollAnchor { node, rect, offset: scroll, scroller: None, text, path: path_of(doc, styles, node, None) })
    }

    /// Select the anchor node of the element scroller `scroller` (§2.1);
    /// `None` when it is not scrolled down or opts out.
    pub fn element_scroll_anchor(&self, scroller: NodeId, doc: &Document, styles: &StyledTree, priority: Option<NodeId>) -> Option<ScrollAnchor> {
        let s = self.box_of(doc, scroller)?;
        let offset = s.scroll_offset;
        if !s.scroll_container || offset.1 <= 0.0 || s.style.overflow_anchor_none || s.wm_transform.is_some() || s.style.writing_mode.is_vertical() {
            return None;
        }
        let p = s.padding_rect();
        let pad = s.style.rare.as_ref().and_then(|r| r.scroll()).map(|e| e.padding);
        // (Layout has already moved the contents by the offset.)
        let view = optimal_region(p, pad);
        let priority = priority.filter(|&n| std::iter::successors(doc.flat_parent(n), |&a| doc.flat_parent(a)).any(|a| a == scroller));
        let skip = |t: NodeId| opted_out(doc, styles, t, Some(scroller));
        let (node, mut rect, text) = priority
            .and_then(|n| self.priority_candidate(doc, styles, n, view))
            .map(|(n, r)| (n, r, None))
            .or_else(|| find(s, view, s.style.establishes_abs_containing_block(), &skip))
            .or_else(|| first_text(s, view, &skip).map(|(t, r)| (scroller, r, Some(t))))?;
        rect.x -= s.content_rect.x - offset.0;
        rect.y -= s.content_rect.y - offset.1;
        Some(ScrollAnchor { node, rect, offset, scroller: Some(scroller), text, path: path_of(doc, styles, node, Some(scroller)) })
    }

    /// The box selected for priority candidate `node` when it is viable:
    /// a non-atomic inline stands for its nearest block-level ancestor; the
    /// box must be visible and outside excluded subtrees.
    fn priority_candidate(&self, doc: &Document, styles: &StyledTree, node: NodeId, view: Rect) -> Option<(NodeId, Rect)> {
        let mut n = node;
        let b = loop {
            // Inline elements may have no box of their own (only line
            // fragments): they stand for their block too.
            if let Some(b) = self.box_of(doc, n) {
                let atomic = matches!(b.kind, BoxKind::Image | BoxKind::InlineBlock) || b.children.iter().any(|c| !c.is_inline_level());
                if !b.is_inline_level() || atomic {
                    break b;
                }
            }
            n = doc.flat_parent(n).filter(|p| doc.element(*p).is_some())?;
        };
        if (b.rect.w <= 0.0 && b.rect.h <= 0.0) || !overlaps(b.rect, view) {
            return None;
        }
        let mut cur = Some(node);
        while let Some(a) = cur {
            if styles.get(a).is_some_and(|s| excluded_style(s)) {
                return None;
            }
            cur = doc.flat_parent(a);
        }
        Some((n, b.rect))
    }

    /// How far `anchor` moved since it was selected (§2.2), or `None`
    /// when it did not move, lost its box, or a suppression trigger
    /// (§2.2.2) applies: a change of `position`, insets, margins, padding,
    /// sizes or transform on an element of its path to the root.
    pub fn scroll_anchor_shift(&self, doc: &Document, styles: &StyledTree, anchor: &ScrollAnchor) -> Option<f32> {
        if !doc.is_connected(anchor.node) {
            return None;
        }
        for (n, old) in &anchor.path {
            match (old, styles.get(*n)) {
                (Some(a), Some(b)) if Rc::ptr_eq(a, b) || !suppresses(a, b) && !b.overflow_anchor_none => {}
                (None, None) => {}
                _ => return None,
            }
        }
        let b = self.box_of(doc, anchor.node)?;
        if b.wm_transform.is_some() {
            return None;
        }
        let origin = match anchor.scroller {
            Some(s) => {
                let s = self.box_of(doc, s).filter(|s| s.scroll_container && !s.style.overflow_anchor_none)?;
                s.content_rect.y - s.scroll_offset.1
            }
            None => 0.0,
        };
        let y = match anchor.text {
            Some(t) => text_rect(b, t)?.y,
            None => b.rect.y,
        };
        let dy = y - origin - anchor.rect.y;
        (dy.abs() >= 0.5 && dy.is_finite()).then_some(dy)
    }
}

/// The optimal viewing region: the scrollport deflated by
/// `scroll-padding` (CSS Scroll Snap 1 §6.2).
fn optimal_region(port: Rect, padding: Option<[Length; 4]>) -> Rect {
    let Some([top, _, bottom, _]) = padding else { return port };
    let px = |l: Length| l.resolve(port.h).unwrap_or(0.0).max(0.0);
    let (top, bottom) = (px(top), px(bottom));
    Rect::new(port.x, port.y + top, port.w, (port.h - top - bottom).max(0.0))
}

/// `node` and its element ancestors up to `scroller` (or the root), with
/// their styles.
fn path_of(doc: &Document, styles: &StyledTree, node: NodeId, scroller: Option<NodeId>) -> Vec<(NodeId, Option<Rc<ComputedStyle>>)> {
    let mut path = Vec::new();
    let mut cur = Some(node);
    while let Some(n) = cur {
        if doc.element(n).is_some() {
            path.push((n, styles.get(n).cloned()));
        }
        if Some(n) == scroller {
            break;
        }
        cur = doc.flat_parent(n);
    }
    path
}

/// Does the change from `a` to `b` suppress an adjustment (§2.2.2)?
fn suppresses(a: &ComputedStyle, b: &ComputedStyle) -> bool {
    a.position != b.position
        || a.inset != b.inset
        || a.margin != b.margin
        || a.padding != b.padding
        || a.width != b.width
        || a.height != b.height
        || a.min_width != b.min_width
        || a.max_width != b.max_width
        || a.min_height != b.min_height
        || a.max_height != b.max_height
        || a.transform != b.transform
}

fn excluded_style(s: &ComputedStyle) -> bool {
    s.overflow_anchor_none || s.display.is_none() || matches!(s.position, Position::Fixed | Position::Sticky | Position::Absolute)
}

/// Is `b` (and so its contents) excluded from anchor selection?
/// `contained`: an absolutely positioned box here has its containing block
/// inside the scroller, and so moves with its contents.
fn excluded(b: &LayoutBox, contained: bool) -> bool {
    b.style.overflow_anchor_none || b.flow == Flow::Absolute && (!contained || b.style.position == Position::Fixed) || b.style.position == Position::Sticky || b.wm_transform.is_some()
}

/// The text fragments of `b` and of the anonymous boxes in it, in order.
fn text_fragments(b: &LayoutBox, out: &mut Vec<(NodeId, Rect)>) {
    for f in b.lines.iter().flat_map(|l| &l.fragments) {
        if let FragmentKind::Text { hidden: false, src, .. } = &f.kind {
            if let Some(t) = crate::tree::text_src(*src) {
                out.push((t, f.rect));
            }
        }
    }
    for c in b.children.iter().filter(|c| c.node.is_none()) {
        text_fragments(c, out);
    }
}

/// Is text node `t` in an `overflow-anchor: none` element inside `scroller`
/// (`None`: the viewport)? Inline elements have no box for [`find`] to skip.
fn opted_out(doc: &Document, styles: &StyledTree, t: NodeId, scroller: Option<NodeId>) -> bool {
    std::iter::successors(doc.flat_parent(t), |&a| doc.flat_parent(a))
        .take_while(|&a| Some(a) != scroller)
        .any(|a| styles.get(a).is_some_and(|s| s.overflow_anchor_none))
}

/// The first text node of `b`'s lines whose start is fully in view, but
/// those `skip` names.
fn first_text(b: &LayoutBox, view: Rect, skip: &dyn Fn(NodeId) -> bool) -> Option<(NodeId, Rect)> {
    let mut all = Vec::new();
    text_fragments(b, &mut all);
    let mut seen = std::collections::HashSet::new();
    all.into_iter().find(|&(t, r)| seen.insert(t) && r.y >= view.y && r.bottom() <= view.bottom() && overlaps(r, view) && !skip(t))
}

/// Where the first fragment of text node `t` in `b`'s lines is.
fn text_rect(b: &LayoutBox, t: NodeId) -> Option<Rect> {
    let mut all = Vec::new();
    text_fragments(b, &mut all);
    all.into_iter().find(|&(node, _)| node == t).map(|(_, r)| r)
}

fn find(parent: &LayoutBox, view: Rect, contained: bool, skip: &dyn Fn(NodeId) -> bool) -> Option<(NodeId, Rect, Option<NodeId>)> {
    for c in &parent.children {
        if excluded(c, contained) {
            continue;
        }
        let r = c.rect;
        let Some(node) = c.node else {
            // Anonymous boxes (block-in-inline splits, line wrappers,
            // table parts) are transparent.
            if r.w > 0.0 && r.h > 0.0 && overlaps(r, view) {
                if let Some(found) = find(c, view, contained, skip) {
                    return Some(found);
                }
                // Text of the parent that an anonymous box holds.
                if let (Some(p), Some((t, at))) = (parent.node, first_text(c, view, skip)) {
                    return Some((p, at, Some(t)));
                }
            }
            continue;
        };
        let inside = contained || c.style.establishes_abs_containing_block();
        if r.w <= 0.0 || r.h <= 0.0 {
            // An empty box may still have visible overflow or floats.
            if !c.scroll_container {
                if let Some(found) = find(c, view, inside, skip) {
                    return Some(found);
                }
            }
            continue;
        }
        if !overlaps(r, view) {
            continue;
        }
        if r.y >= view.y && r.bottom() <= view.bottom() {
            return Some((node, r, None));
        }
        if !c.scroll_container {
            if let Some(found) = find(c, view, inside, skip) {
                return Some(found);
            }
            // A partly visible block with no box to choose: its text.
            if let Some((t, at)) = first_text(c, view, skip) {
                return Some((node, at, Some(t)));
            }
        }
        return Some((node, r, None));
    }
    None
}

fn overlaps(r: Rect, view: Rect) -> bool {
    r.bottom() > view.y && r.y < view.bottom() && r.right() > view.x && r.x < view.right()
}
