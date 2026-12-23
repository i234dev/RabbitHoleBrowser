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
/// viewport heights of it. The GUI rasterizes tiles up to two viewport
/// heights ahead of the scroll position, so the margin has to reach past
/// that or those tiles would be painted blank.
const MARGIN: f32 = 3.0;

/// The relevancy state of a page.
#[derive(Debug, Default)]
pub(crate) struct ContentRelevancy {
    /// The last determined state of each element (`true`: skips).
    skipped: HashMap<NodeId, bool>,
    /// State changes whose events have not been dispatched.
    pub(crate) events: Vec<(NodeId, bool)>,
    /// What the last determination looked at.
    checked: Option<Inputs>,
    /// The search in progress: elements showing a match are relevant.
    search: Option<Search>,
    /// The whole page is being captured or printed.
    all: bool,
}

/// The search in progress. The text each `auto` element shows is read once
/// per document mutation and matched once per query.
#[derive(Debug)]
struct Search {
    epoch: u64,
    texts: HashMap<NodeId, String>,
    query: String,
    matches: HashSet<NodeId>,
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
        // Contents that appear can move other elements into or out of
        // range. An element changes at most once per determination, so
        // that this always settles.
        let mut flipped = HashSet::new();
        for _ in 0..4 {
            self.flush_layout(page);
            // Keep what the reader is looking at in place before judging
            // what is near it.
            if changed {
                self.scroll_anchoring(page);
            }
            let view = Rect::new(page.page_scroll.0, page.page_scroll.1, page.viewport.width, page.viewport.height);
            let mut found = Vec::new();
            collect(&page.layout.root, false, &mut found);
            let margin = view.h * MARGIN;
            let mut relevant = HashSet::new();
            let mut states = HashMap::new();
            for (node, rect, moved) in found {
                if !page.doc.is_connected(node) || states.contains_key(&node) {
                    continue;
                }
                // (Transforms and turned writing modes need the slower path.)
                let rect = if moved { page.layout.box_in_document(&page.doc, node).map(|(_, r)| r) } else { Some(rect) };
                let near = rect.is_some_and(|r| {
                    r.bottom() >= view.y - margin && r.y <= view.bottom() + margin && r.right() >= view.x - margin && r.x <= view.right() + margin
                });
                let mut is_relevant = near || self.render_skipped_contents || user_relevant(page, node);
                if flipped.contains(&node) {
                    is_relevant = page.state.content_relevant.contains(&node);
                }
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
                // The size it had while shown stands in for it while it is
                // skipped (CSS Sizing 4 §6.3).
                if now && page.state.content_relevant.contains(&node) {
                    remember_size(page, node);
                }
                if page.content.skipped.insert(node, now) != Some(now) {
                    page.content.events.retain(|&(n, _)| n != node);
                    page.content.events.push((node, now));
                }
            }
            page.content.skipped.retain(|&n, _| page.doc.is_connected(n) && page.styles.get(n).is_some_and(|s| s.content_visibility_auto));
            if *page.state.content_relevant == relevant {
                break;
            }
            flipped.extend(page.state.content_relevant.symmetric_difference(&relevant).copied());
            page.state.content_relevant = Arc::new(relevant);
            changed = true;
        }
        self.flush_layout(page);
        page.content.checked = Some(inputs(page));
        changed
    }

    /// Case-insensitive find in page (see [`Page::find_text`]) that also
    /// finds text in skipped `content-visibility: auto` contents, which are
    /// laid out for as long as the query matches them (CSS Contain 2 §4).
    /// An empty query ends the search.
    pub fn find_in_page(&self, page: &mut Page, query: &str) -> Vec<Rect> {
        let searching = !query.trim().is_empty() && page.incr.has_content_auto && !self.render_skipped_contents;
        if searching {
            self.flush_display_list(page);
            let query = query.to_lowercase();
            let epoch = page.doc.epoch();
            let previous = page.content.search.take();
            if previous.as_ref().is_some_and(|s| s.query == query && s.epoch == epoch) {
                page.content.search = previous;
            } else {
                let texts = match previous {
                    Some(s) if s.epoch == epoch => s.texts,
                    _ => self.shown_texts(page),
                };
                let matches = texts.iter().filter(|(_, text)| text.contains(&query)).map(|(&n, _)| n).collect();
                page.content.search = Some(Search { epoch, texts, query, matches });
                page.content.checked = None;
                self.flush_display_list(page);
            }
        } else if page.content.search.take().is_some() {
            page.content.checked = None;
            self.flush_display_list(page);
        }
        page.find_text(&page.fonts, query)
    }

    /// The lowercase text runs every `auto` element shows when nothing is
    /// skipped. They are all laid out to be searched as laid out text is
    /// (collapsed white space, generated content, `text-transform`), and
    /// then skipped again without anything having seen it.
    fn shown_texts(&self, page: &mut Page) -> HashMap<NodeId, String> {
        let before = page.state.content_relevant.clone();
        let mut relevant = (*before).clone();
        let mut found = Vec::new();
        // (Elements nested in skipped ones appear a level at a time.)
        for _ in 0..8 {
            found.clear();
            collect(&page.layout.root, false, &mut found);
            let known = relevant.len();
            relevant.extend(found.iter().map(|f| f.0));
            if relevant.len() == known {
                break;
            }
            page.state.content_relevant = Arc::new(relevant.clone());
            self.flush_layout(page);
        }
        let mut texts = HashMap::new();
        box_texts(&page.layout.root, &mut texts);
        page.state.content_relevant = before;
        self.flush_layout(page);
        texts
    }

    /// Lay out everything, skipped contents included, while the whole page
    /// is printed or captured; `false` goes back to normal.
    pub fn render_whole_page(&self, page: &mut Page, on: bool) {
        if page.incr.has_content_auto && page.content.all != on {
            page.content.all = on;
            page.content.checked = None;
            self.flush_display_list(page);
        }
    }

    /// The geometry of `node`, in skipped contents, is asked for (by a
    /// script, or to scroll to it): lay them out until relevancy is next
    /// determined (§4.3).
    pub(crate) fn lay_out_skipped(&self, page: &mut Page, node: NodeId) {
        if !page.incr.has_content_auto {
            return;
        }
        let mut relevant = (*page.state.content_relevant).clone();
        let mut added = false;
        let mut cur = page.doc.flat_parent(node);
        while let Some(a) = cur {
            if page.styles.get(a).is_some_and(|s| s.content_visibility_auto) {
                added |= relevant.insert(a);
            }
            cur = page.doc.flat_parent(a);
        }
        if added {
            page.state.content_relevant = Arc::new(relevant);
            self.flush_layout(page);
            page.content.checked = Some(inputs(page));
        }
    }

    /// [`Page::fragment_scroll`] to a target that may be in skipped contents.
    pub fn fragment_scroll(&self, page: &mut Page, fragment: &str) -> Option<f32> {
        if page.incr.has_content_auto {
            let id = rabbithole_net::percent_decode(fragment.trim_start_matches('#'));
            if let Some(target) = page.anchor_node(&id) {
                self.lay_out_skipped(page, target);
            }
        }
        page.fragment_scroll(fragment)
    }
}

/// Record the size of `node` as it is laid out now for
/// `contain-intrinsic-size: auto`.
pub(crate) fn remember_size(page: &mut Page, node: NodeId) {
    let Some(style) = page.styles.get(node) else { return };
    let (auto_w, auto_h) = (style.contain_intrinsic_width_auto, style.contain_intrinsic_height_auto);
    if !(auto_w || auto_h) || style.content_visibility_hidden {
        return;
    }
    let Some(b) = page.layout.box_of(&page.doc, node) else { return };
    let (mut w, mut h) = (b.content_rect.w, b.content_rect.h);
    // (The element's own style is physical.)
    if b.style.layout_transposed || page.layout.box_turned(&page.doc, node) {
        std::mem::swap(&mut w, &mut h);
    }
    page.doc.remembered_sizes.insert(node, (auto_w.then_some(w), auto_h.then_some(h)));
}

/// Focused, selected, targeted, searched for, being captured or
/// in the top layer (§4.1).
fn user_relevant(page: &Page, node: NodeId) -> bool {
    let doc = &page.doc;
    let contains = |inner: NodeId| std::iter::successors(Some(inner), |&n| doc.flat_parent(n)).any(|n| n == node);
    if page.content.all || page.content.search.as_ref().is_some_and(|s| s.matches.contains(&node)) {
        return true;
    }
    if page.state.focused.is_some_and(contains) || doc.top_layer.iter().any(|&t| contains(t)) {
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

/// The text runs under `b`, one to a line, filed under each `auto` element
/// that contains them.
fn box_texts(b: &LayoutBox, out: &mut HashMap<NodeId, String>) -> String {
    let mut text = crate::select::box_text(b);
    for c in &b.children {
        text += &box_texts(c, out);
    }
    if b.style.content_visibility_auto && b.pseudo.is_none() {
        if let Some(node) = b.node {
            *out.entry(node).or_default() += &text;
        }
    }
    text
}

/// The `content-visibility: auto` boxes: element, border box and whether a
/// transform or turned writing mode above moves it.
fn collect(b: &LayoutBox, moved: bool, out: &mut Vec<(NodeId, Rect, bool)>) {
    let moved = moved || b.moves_contents();
    if b.style.content_visibility_auto && b.pseudo.is_none() {
        if let Some(node) = b.node {
            // (A fixed box is in the viewport's coordinates.)
            out.push((node, b.rect, moved || b.fixed));
        }
    }
    for c in &b.children {
        collect(c, moved, out);
    }
}
