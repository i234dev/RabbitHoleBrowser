//! CSS Scroll Anchoring (https://drafts.csswg.org/css-scroll-anchoring/)
//! for the viewport. The engine selects an anchor in an up-to-date layout
//! (§2.1) and keeps it until the scroll position changes, an adjustment is
//! suppressed or the anchor goes away. At the end of the suppression
//! window (§2.2.1: the event loop task, not layouts forced inside it) the
//! page scrolls by the distance the anchor moved, unless a suppression
//! trigger (§2.2.2) applied. Content inserted or resized above the
//! visible area then does not push what the reader is looking at.

use crate::tree::{BoxKind, Flow, LayoutBox, LayoutTree};
use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::Rect;
use rabbithole_style::{ComputedStyle, Position, StyledTree};
use std::rc::Rc;

/// A selected anchor: its border box when selected (document
/// coordinates) and the computed styles of the elements on its path to
/// the root then, for the suppression triggers.
#[derive(Debug, Clone)]
pub struct ScrollAnchor {
    pub node: NodeId,
    pub rect: Rect,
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
        let view = Rect::new(scroll.0, scroll.1, self.viewport.0, self.viewport.1);
        let (node, rect) = priority.and_then(|p| self.priority_candidate(doc, styles, p, view)).or_else(|| find(root, view))?;
        let mut path = Vec::new();
        let mut cur = Some(node);
        while let Some(n) = cur {
            if doc.element(n).is_some() {
                path.push((n, styles.get(n).cloned()));
            }
            cur = doc.flat_parent(n);
        }
        Some(ScrollAnchor { node, rect, path })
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
                (Some(a), Some(b)) if Rc::ptr_eq(a, b) || !suppresses(a, b) => {}
                (None, None) => {}
                _ => return None,
            }
        }
        let b = self.box_of(doc, anchor.node)?;
        if b.flow == Flow::Absolute || b.wm_transform.is_some() {
            return None;
        }
        let dy = b.rect.y - anchor.rect.y;
        (dy.abs() >= 0.5 && dy.is_finite()).then_some(dy)
    }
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
fn excluded(b: &LayoutBox) -> bool {
    b.style.overflow_anchor_none || b.flow == Flow::Absolute || b.style.position == Position::Sticky || b.wm_transform.is_some()
}

fn find(parent: &LayoutBox, view: Rect) -> Option<(NodeId, Rect)> {
    for c in &parent.children {
        if excluded(c) {
            continue;
        }
        let r = c.rect;
        let Some(node) = c.node else {
            // Anonymous boxes (block-in-inline splits, line wrappers,
            // table parts) are transparent.
            if r.w > 0.0 && r.h > 0.0 && overlaps(r, view) {
                if let Some(found) = find(c, view) {
                    return Some(found);
                }
            }
            continue;
        };
        if r.w <= 0.0 || r.h <= 0.0 || !overlaps(r, view) {
            continue;
        }
        if r.y >= view.y && r.bottom() <= view.bottom() {
            return Some((node, r));
        }
        if !c.scroll_container {
            if let Some(found) = find(c, view) {
                return Some(found);
            }
        }
        return Some((node, r));
    }
    None
}

fn overlaps(r: Rect, view: Rect) -> bool {
    r.bottom() > view.y && r.y < view.bottom() && r.right() > view.x && r.x < view.right()
}
