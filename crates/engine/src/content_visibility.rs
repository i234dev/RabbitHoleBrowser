//! `content-visibility: auto` (CSS Contain 2 §4): which elements are
//! relevant to the user (near the viewport, focused, selected, targeted or
//! in the top layer). The others skip their contents, and each change of
//! that state is reported by `contentvisibilityautostatechange`. Pages
//! without such elements pay nothing.

use crate::{Engine, Page};
use rabbithole_dom::{BoundaryPoint, Document, Mutation, MutationLog, NodeId};
use rabbithole_gfx::Rect;
use rabbithole_layout::LayoutBox;
use rabbithole_style::RestyleOutcome;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
    scans: u64,
    /// The whole page is being captured or printed.
    all: bool,
}

/// The search in progress. The text each `auto` element shows is kept until
/// something under the element changes.
#[derive(Debug)]
struct Search {
    texts: HashMap<NodeId, String>,
    query: String,
    matches: HashSet<NodeId>,
    /// `texts` has entries that `matches` does not account for yet, or
    /// lost some.
    changed: bool,
    /// Something changed that cannot be pinned on elements (a full
    /// restyle): everything is read again, at most once per [`RESCAN`].
    unsure: bool,
    scanned: Instant,
}

/// The least time between two readings of the whole document for a search.
const RESCAN: Duration = Duration::from_secs(1);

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

impl ContentRelevancy {
    /// The document was restyled: forget the text of the `auto` elements
    /// that the changes are under. `outcome` is `None` when everything was
    /// recomputed.
    pub(crate) fn restyled(&mut self, doc: &Document, log: &MutationLog, outcome: Option<&RestyleOutcome>) {
        let Some(search) = self.search.as_mut() else { return };
        if log.overflow || outcome.is_none_or(|o| o.full) {
            search.unsure = true;
        }
        let known = search.texts.len();
        let mut forget = |from: NodeId| {
            for n in std::iter::successors(Some(from), |&n| doc.flat_parent(n)) {
                search.texts.remove(&n);
            }
        };
        for m in &log.entries {
            forget(match m {
                Mutation::Attr { node, .. } | Mutation::Text { node } | Mutation::Node { node } => *node,
                Mutation::Children { parent, .. } => *parent,
            });
        }
        if let Some(o) = outcome {
            for c in &o.changes {
                // (An element starting or ending to skip changes no text.)
                let flipped = matches!((&c.old, &c.new), (Some(a), Some(b)) if a.content_visibility_auto && a.content_visibility_hidden != b.content_visibility_hidden);
                if !flipped || c.pseudo_changed {
                    forget(c.node);
                }
            }
            for &n in &o.flat_changed {
                forget(n);
            }
        }
        search.changed |= search.texts.len() != known;
    }
}

impl Page {
    /// How long until [`Engine::find_in_page`] should be called again for a
    /// change it has put off reading.
    pub fn find_retry_in(&self) -> Option<Duration> {
        self.content.search.as_ref().filter(|s| s.unsure).map(|s| RESCAN.saturating_sub(s.scanned.elapsed()))
    }

    /// How many `auto` elements searches have read so far (for tests).
    pub fn find_scans(&self) -> u64 {
        self.content.scans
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
            let previous = page.content.search.take();
            let mut search = previous.unwrap_or_else(|| Search { texts: HashMap::new(), query: String::new(), matches: HashSet::new(), changed: true, unsure: false, scanned: Instant::now() });
            if search.unsure && search.scanned.elapsed() >= RESCAN {
                search.unsure = false;
                search.texts.clear();
            }
            if search.texts.is_empty() {
                search.scanned = Instant::now();
            }
            search.changed |= self.read_texts(page, &mut search.texts);
            if search.changed || search.query != query {
                search.changed = false;
                search.query = query;
                let matches: HashSet<NodeId> = search.texts.iter().filter(|(_, text)| text.contains(&search.query)).map(|(&n, _)| n).collect();
                let moved = matches != search.matches;
                search.matches = matches;
                page.content.search = Some(search);
                if moved {
                    page.content.checked = None;
                    self.flush_display_list(page);
                }
            } else {
                page.content.search = Some(search);
            }
        } else if page.content.search.take().is_some() {
            page.content.checked = None;
            self.flush_display_list(page);
        }
        page.find_text(&page.fonts, query)
    }

    /// Add the lowercase text runs of the `auto` elements not yet in
    /// `texts`: what they show when not skipped. They are laid out to be
    /// searched as laid out text is (collapsed white space, generated
    /// content, `text-transform`), and then skipped again without anything
    /// having seen it. Returns whether there were any.
    fn read_texts(&self, page: &mut Page, texts: &mut HashMap<NodeId, String>) -> bool {
        texts.retain(|&n, _| page.doc.is_connected(n));
        let before = page.state.content_relevant.clone();
        let mut relevant = (*before).clone();
        let mut unknown = HashSet::new();
        let mut found = Vec::new();
        let mut laid_out = false;
        // (Elements nested in skipped ones appear a level at a time.)
        for _ in 0..8 {
            found.clear();
            collect(&page.layout.root, false, &mut found);
            let mut added = false;
            for &(node, ..) in &found {
                if !texts.contains_key(&node) && unknown.insert(node) {
                    added |= relevant.insert(node);
                }
            }
            if !added {
                break;
            }
            page.state.content_relevant = Arc::new(relevant.clone());
            self.flush_layout(page);
            laid_out = true;
        }
        if unknown.is_empty() {
            return false;
        }
        page.content.scans += unknown.len() as u64;
        let mut read = HashMap::new();
        box_texts(&page.layout.root, texts, &mut read);
        texts.extend(read);
        if laid_out {
            page.state.content_relevant = before;
            self.flush_layout(page);
        }
        true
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

    /// The same for contents hidden by `content-visibility: hidden`: they
    /// stay laid out, though never painted, until the next frame.
    pub(crate) fn lay_out_hidden(&self, page: &mut Page, node: NodeId) {
        // Nothing under `display: none` gets a box however it is laid out,
        // and a `display: contents` element has none of its own.
        let mut hidden = Vec::new();
        let mut cur = Some(node);
        while let Some(a) = cur.filter(|&a| a != Document::ROOT) {
            let Some(s) = page.styles.get(a) else { return };
            if s.display.is_none() || a == node && s.display == rabbithole_style::Display::Contents {
                return;
            }
            if a != node && s.content_visibility_hidden && !s.content_visibility_auto {
                hidden.push(a);
            }
            cur = page.doc.flat_parent(a);
        }
        let mut added = false;
        for a in hidden {
            added |= page.doc.forced_contents.insert(a);
        }
        if added {
            page.incr.invalidate_layout();
            self.flush_layout(page);
        }
    }

    /// Leave hidden contents out again, before anything is painted or
    /// hit tested.
    pub(crate) fn drop_forced_contents(&self, page: &mut Page) {
        if !page.doc.forced_contents.is_empty() {
            page.doc.forced_contents.clear();
            page.incr.invalidate_layout();
        }
    }

    /// [`Page::fragment_scroll`] to a target that may be in skipped contents.
    pub fn fragment_scroll(&self, page: &mut Page, fragment: &str) -> Option<f32> {
        self.target_fragment(page, Some(fragment.trim_start_matches('#')));
        if page.incr.has_content_auto {
            if let Some(target) = page.indicated_node(fragment.trim_start_matches('#')) {
                self.lay_out_skipped(page, target);
            }
        }
        page.fragment_scroll(fragment)
    }

    pub(crate) fn target_fragment(&self, page: &mut Page, fragment: Option<&str>) {
        if page.set_target(fragment) && page.has_dynamic_rules {
            self.restyle(page);
        }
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

/// The text runs under `b`, one to a line, filed in `out` under each `auto`
/// element that contains them. A skipped element stands for what `known`
/// says it shows.
fn box_texts(b: &LayoutBox, known: &HashMap<NodeId, String>, out: &mut HashMap<NodeId, String>) -> String {
    let auto = b.node.filter(|_| b.style.content_visibility_auto && b.pseudo.is_none());
    if let Some(text) = auto.filter(|_| b.style.content_visibility_hidden).and_then(|n| known.get(&n)) {
        return text.clone();
    }
    let mut text = crate::select::box_text(b);
    for c in &b.children {
        text += &box_texts(c, known, out);
    }
    if let Some(node) = auto {
        *out.entry(node).or_default() += &text;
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
