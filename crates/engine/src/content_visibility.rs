//! `content-visibility: auto` (CSS Contain 2 §4): which elements are
//! relevant to the user (near the viewport, focused, selected, targeted or
//! in the top layer). The others skip their contents, and each change of
//! that state is reported by `contentvisibilityautostatechange`. Pages
//! without such elements pay nothing.

use crate::{Engine, Page};
use rabbithole_dom::{BoundaryPoint, Document, NodeId};
use rabbithole_gfx::Rect;
use rabbithole_layout::LayoutBox;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// "Close to the viewport" (§4.1 leaves it to the UA): within this many
/// viewport heights of it.
const MARGIN: f32 = 1.5;

/// The relevancy state of a page.
#[derive(Debug, Default)]
pub(crate) struct ContentRelevancy {
    /// The last determined state of each element (`true`: skips).
    skipped: HashMap<NodeId, bool>,
    /// State changes whose events have not been dispatched.
    pub(crate) events: Vec<(NodeId, bool)>,
    /// What the last determination looked at.
    checked: Option<Inputs>,
    /// Elements made relevant to be scrolled to, until the next one.
    revealed: Vec<NodeId>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Inputs {
    layouts: u64,
    scroll: (f32, f32),
    viewport: (f32, f32),
    focused: Option<NodeId>,
    selection: u64,
}

fn inputs(page: &Page) -> Inputs {
    Inputs {
        layouts: (page.incr.stats.layout_full + page.incr.stats.layout_incremental) as u64,
        scroll: page.page_scroll,
        viewport: (page.viewport.width, page.viewport.height),
        focused: page.state.focused,
        selection: page.doc.selection_generation(),
    }
}

impl Engine {
    /// Has something changed since relevancy was last determined?
    pub(crate) fn content_relevancy_stale(&self, page: &Page) -> bool {
        page.incr.has_content_auto && page.content.checked != Some(inputs(page))
    }

    /// Determine relevancy in the current layout and lay out again while
    /// elements start or stop skipping. Returns whether the layout changed.
    pub(crate) fn update_content_relevancy(&self, page: &mut Page) -> bool {
        if !self.content_relevancy_stale(page) {
            return false;
        }
        let mut changed = false;
        // Contents that appear can move other elements into or out of range.
        for _ in 0..4 {
            self.flush_layout(page);
            let mut found = Vec::new();
            collect(&page.layout.root, &mut found);
            let view = Rect::new(page.page_scroll.0, page.page_scroll.1, page.viewport.width, page.viewport.height);
            let margin = view.h * MARGIN;
            let mut relevant = HashSet::new();
            let mut states = HashMap::new();
            for node in found {
                if !page.doc.is_connected(node) || states.contains_key(&node) {
                    continue;
                }
                let near = page.layout.box_in_document(&page.doc, node).is_some_and(|(_, r)| {
                    r.bottom() >= view.y - margin && r.y <= view.bottom() + margin && r.right() >= view.x - margin && r.x <= view.right() + margin
                });
                let is_relevant = near || user_relevant(page, node);
                if is_relevant {
                    relevant.insert(node);
                }
                states.insert(node, !is_relevant);
            }
            // Elements inside skipped contents have no box: they keep the
            // state they had until their ancestor is relevant again.
            for &node in page.state.content_relevant.iter() {
                if !states.contains_key(&node) && page.doc.is_connected(node) && page.layout.box_of(&page.doc, node).is_none() && page.styles.get(node).is_some_and(|s| s.content_visibility_auto) {
                    relevant.insert(node);
                }
            }
            let mut order: Vec<NodeId> = states.keys().copied().collect();
            order.sort_unstable();
            for node in order {
                let now = states[&node];
                if page.content.skipped.insert(node, now) != Some(now) {
                    page.content.events.retain(|&(n, _)| n != node);
                    page.content.events.push((node, now));
                }
            }
            page.content.skipped.retain(|&n, _| page.doc.is_connected(n) && page.styles.get(n).is_some_and(|s| s.content_visibility_auto));
            if *page.state.content_relevant == relevant {
                break;
            }
            page.state.content_relevant = Arc::new(relevant);
            page.incr.invalidate_layout();
            changed = true;
        }
        self.flush_layout(page);
        page.content.checked = Some(inputs(page));
        changed
    }

    /// A script asks for the geometry of `node` in skipped contents: lay
    /// them out until relevancy is next determined (§4.3).
    pub(crate) fn lay_out_skipped(&self, page: &mut Page, node: NodeId) {
        if self.unskip_ancestors(page, node).is_empty() {
            return;
        }
        self.flush_layout(page);
        page.content.checked = Some(inputs(page));
    }

    /// Make the skipping ancestors of `node` relevant before it is scrolled
    /// to (fragment navigation, `scrollIntoView`), so that it has a box.
    pub(crate) fn reveal_skipped(&self, page: &mut Page, node: NodeId) {
        if !page.incr.has_content_auto {
            return;
        }
        let revealed = self.unskip_ancestors(page, node);
        if revealed.is_empty() {
            return;
        }
        page.content.revealed = revealed;
        self.flush_layout(page);
    }

    fn unskip_ancestors(&self, page: &mut Page, node: NodeId) -> Vec<NodeId> {
        let mut relevant = (*page.state.content_relevant).clone();
        let mut revealed = Vec::new();
        let mut cur = page.doc.flat_parent(node);
        while let Some(a) = cur {
            if page.styles.get(a).is_some_and(|s| s.content_visibility_auto) && relevant.insert(a) {
                revealed.push(a);
            }
            cur = page.doc.flat_parent(a);
        }
        if !revealed.is_empty() {
            page.state.content_relevant = Arc::new(relevant);
            page.incr.invalidate_layout();
        }
        revealed
    }
}

/// Focused, selected, targeted, revealed or in the top layer (§4.1).
fn user_relevant(page: &Page, node: NodeId) -> bool {
    let doc = &page.doc;
    let contains = |inner: NodeId| std::iter::successors(Some(inner), |&n| doc.flat_parent(n)).any(|n| n == node);
    if page.state.focused.is_some_and(contains) || doc.top_layer.iter().any(|&t| contains(t)) || page.content.revealed.contains(&node) {
        return true;
    }
    if page.state.target_id.as_deref().and_then(|id| doc.element_by_id(id)).is_some_and(contains) {
        return true;
    }
    doc.selection().is_some_and(|s| selected(doc, node, s.start, s.end) || contains(s.start.node) || contains(s.end.node))
}

/// Does the range from `start` to `end` cover part of `node`?
fn selected(doc: &Document, node: NodeId, start: BoundaryPoint, end: BoundaryPoint) -> bool {
    if start == end {
        return false;
    }
    let Some(parent) = doc.parent(node) else { return false };
    let index = doc.children(parent).position(|c| c == node).unwrap_or(0);
    let before = BoundaryPoint { node: parent, offset: index };
    let after = BoundaryPoint { node: parent, offset: index + 1 };
    doc.compare_points(start, after) == Ordering::Less && doc.compare_points(end, before) == Ordering::Greater
}

fn collect(b: &LayoutBox, out: &mut Vec<NodeId>) {
    if b.style.content_visibility_auto && b.pseudo.is_none() {
        if let Some(node) = b.node {
            out.push(node);
        }
    }
    for c in &b.children {
        collect(c, out);
    }
}
