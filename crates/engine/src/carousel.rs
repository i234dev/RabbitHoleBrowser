//! The CSS carousel pseudo-elements (CSS Overflow 5 §3): their styles are
//! computed once the elements have theirs, and the states that depend on
//! layout (the current scroll marker, the disabled scroll buttons) are read
//! back from it.

use crate::{Engine, Page};
use rabbithole_css::selector::{carousel_state as state, ButtonDirection, CarouselPart};
use rabbithole_css::PseudoElement;
use rabbithole_layout::LayoutBox;
use rabbithole_dom::NodeId;
use rabbithole_style::carousel::{CarouselStates, CarouselStyles};
use rabbithole_style::{Overflow, StyleOptions};
use std::collections::HashMap;

/// What a page keeps for its carousel pseudo-elements.
#[derive(Default)]
pub(crate) struct CarouselPage {
    pub states: CarouselStates,
    /// The marker last activated: it stays current until its scroller
    /// moves (group, marker, offset). For a `scroll-target-group` the
    /// second is the target scrolled to.
    pinned: Option<(NodeId, NodeId, (f32, f32))>,
    /// The column likewise (element, column, offset).
    pinned_column: Option<(NodeId, u32, (f32, f32))>,
    /// The columns of the elements with `::column::scroll-marker` and the
    /// current one.
    pub columns: HashMap<NodeId, (u32, u32)>,
    /// The style passes `styles.carousel` was computed after.
    computed_after: Option<(u64, u64)>,
}

/// The markers of each group, in the order of their boxes: the originating
/// element, and the column of a `::column::scroll-marker`.
fn group_markers(page: &Page, origin: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack: Vec<NodeId> = page.doc.flat_children(origin);
    stack.reverse();
    while let Some(node) = stack.pop() {
        let styles = page.styles.carousel.get(&node);
        if styles.is_some_and(|c| c.marker.is_some()) {
            out.push(node);
        }
        if page.styles.get(node).is_some_and(|s| s.content_visibility_hidden) {
            continue;
        }
        if styles.is_some_and(|c| c.group.is_some()) && is_scroll_container(page, node) {
            continue;
        }
        stack.extend(page.doc.flat_children(node).into_iter().rev());
    }
    out
}

fn is_scroll_container(page: &Page, node: NodeId) -> bool {
    let scrolls = |o| matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
    page.styles.get(node).is_some_and(|s| scrolls(s.overflow_x) || scrolls(s.overflow_y))
}

/// The links of a `scroll-target-group` element whose fragment names an
/// element with a box, with those targets, in tree order.
fn target_group_links(page: &Page, group: NodeId) -> Vec<(NodeId, NodeId)> {
    let here = page.base_url.without_fragment();
    let mut out = Vec::new();
    let mut stack: Vec<NodeId> = page.doc.flat_children(group).into_iter().rev().collect();
    while let Some(node) = stack.pop() {
        if page.styles.carousel.get(&node).is_some_and(|c| c.target_group) {
            continue;
        }
        if page.doc.is_element(node, "a") || page.doc.is_element(node, "area") {
            let url = page.doc.attr(node, "href").and_then(|href| crate::resolve_url(&page.base_url.to_string(), href));
            let target = url
                .and_then(|u| rabbithole_net::Url::parse(&u))
                .filter(|u| u.without_fragment() == here)
                .and_then(|u| page.anchor_node(&rabbithole_net::percent_decode(u.fragment.as_deref()?)))
                .filter(|&t| page.layout.box_of(&page.doc, t).is_some());
            out.extend(target.map(|t| (node, t)));
        }
        stack.extend(page.doc.flat_children(node).into_iter().rev());
    }
    out
}

/// The viewport as a scroller, in document coordinates.
fn viewport_scroller(page: &Page) -> Scroller {
    let now = page.page_scroll;
    let offset = page.viewport_destination().unwrap_or(now);
    // (The horizontal end is negative when the page extends to the left.)
    let end = page.viewport_scroll_end();
    Scroller {
        port: rabbithole_gfx::Rect::new(now.0, now.1, page.viewport.width, page.viewport.height),
        offset,
        shown: now,
        x: (end.0.min(0.0), end.0.max(0.0)),
        y: (0.0, end.1),
    }
}

/// The carousel pseudo-element box under a point of the document: its
/// originating element, its part and, for a column marker, its column. A
/// subtree made inert has none.
fn box_under(page: &Page, x: f32, y: f32) -> Option<(NodeId, CarouselPart, u32)> {
    fn find(b: &LayoutBox, x: f32, y: f32, column: u32, out: &mut Option<(NodeId, CarouselPart, u32)>) {
        if let (Some(PseudoElement::Carousel(c)), Some(node)) = (b.pseudo, b.node) {
            if rabbithole_style::props::keyword_props::computed(&b.style, "interactivity").as_deref() == Some("inert") {
                return;
            }
            let r = b.rect;
            if c.part != CarouselPart::Group && x >= r.x && y >= r.y && x < r.right() && y < r.bottom() {
                *out = Some((node, c.part, column));
            }
        }
        let mut columns = 0;
        let (x, y) = b.to_contents((x, y));
        for child in &b.children {
            find(child, x, y, columns, out);
            if matches!(child.pseudo, Some(PseudoElement::Carousel(c)) if c.part == CarouselPart::ColumnMarker) {
                columns += 1;
            }
        }
    }
    let mut found = None;
    find(&page.layout.root, x, y, 0, &mut found);
    found
}

impl Engine {
    /// Recompute the carousel pseudo-element styles after a style pass.
    /// A change lays everything out again: their boxes are not the
    /// originating element's children.
    pub(crate) fn update_carousel_styles(&self, page: &mut Page, states_changed: bool) {
        let Some(engine) = page.incr.style_engine() else { return };
        if !engine.has_carousel() && page.styles.carousel.is_empty() {
            return;
        }
        let pass = (page.incr.stats.style_full, page.incr.stats.style_incremental);
        if !states_changed && page.carousel.computed_after == Some(pass) {
            return;
        }
        page.carousel.computed_after = Some(pass);
        let base = page.base_url.to_string();
        let opts = StyleOptions { state: &page.state, resolve_url: &crate::resolve_url, document_base: &base };
        page.styles.carousel_columns = page.carousel.columns.clone();
        let styles = engine.carousel_styles(&page.doc, &opts, &page.styles, &page.carousel.states);
        if styles != page.styles.carousel {
            page.styles.carousel = styles;
            page.incr.invalidate_layout();
        }
    }

    /// Read the states of the carousel pseudo-elements from the layout just
    /// done; whether their styles changed with them (layout runs again).
    pub(crate) fn sync_carousel_states(&self, page: &mut Page) -> bool {
        if page.styles.carousel.is_empty() && page.state.scroll_markers.is_empty() {
            return false;
        }
        // The links of scroll target groups take their states as elements:
        // the next style pass sees them.
        let links = self.link_marker_states(page);
        let links_changed = *page.state.scroll_markers != links;
        if links_changed {
            page.state.scroll_markers = std::sync::Arc::new(links);
        }
        let states = self.carousel_states(page);
        let columns = self.carousel_columns(page);
        if states == page.carousel.states && columns == page.carousel.columns {
            return links_changed;
        }
        let columns_changed = columns != page.carousel.columns;
        page.carousel.states = states;
        page.carousel.columns = columns;
        let before = page.styles.carousel.clone();
        self.update_carousel_styles(page, true);
        // (New columns need their boxes whatever the styles say.)
        if columns_changed {
            page.incr.invalidate_layout();
        }
        links_changed || columns_changed || before != page.styles.carousel
    }

    /// `:target-current`, `:target-before` and `:target-after` of the links
    /// in each `scroll-target-group: auto` element (CSS Overflow 5 §3.1,
    /// §3.4).
    fn link_marker_states(&self, page: &Page) -> HashMap<NodeId, u16> {
        let mut out = HashMap::new();
        for (&group, _) in page.styles.carousel.iter().filter(|(_, c)| c.target_group) {
            let links = target_group_links(page, group);
            let Some(&(_, first)) = links.first() else { continue };
            // The scroller the first link's target scrolls in decides.
            let container = std::iter::successors(page.doc.flat_parent(first), |&n| page.doc.flat_parent(n))
                .find(|&n| !page.doc.is_element(n, "html") && !page.doc.is_element(n, "body") && is_scroll_container(page, n));
            let scroller = match container {
                Some(n) => self.carousel_scroller(page, n),
                None => Some(viewport_scroller(page)),
            };
            let Some(scroller) = scroller else { continue };
            let pinned = page.carousel.pinned.filter(|p| p.0 == group && unmoved(p.2, scroller.offset)).and_then(|p| links.iter().position(|&(_, target)| target == p.1));
            let at = pinned.or_else(|| {
                let targets: Vec<NodeId> = links.iter().map(|&(_, target)| target).collect();
                let current = self.current_marker(page, &scroller, &targets)?;
                targets.iter().position(|&t| t == current)
            });
            let at = at.unwrap_or(0);
            for (i, &(link, _)) in links.iter().enumerate() {
                let bit = match i.cmp(&at) {
                    std::cmp::Ordering::Less => state::TARGET_BEFORE,
                    std::cmp::Ordering::Equal => state::TARGET_CURRENT,
                    std::cmp::Ordering::Greater => state::TARGET_AFTER,
                };
                out.insert(link, bit);
            }
        }
        out
    }

    /// The columns of the elements with column markers, and the column the
    /// scroll position is at.
    fn carousel_columns(&self, page: &Page) -> HashMap<NodeId, (u32, u32)> {
        let mut out = HashMap::new();
        for (&node, styles) in &page.styles.carousel {
            if styles.column_marker.is_none() {
                continue;
            }
            let Some(b) = page.layout.box_of(&page.doc, node) else { continue };
            let columns: Vec<(f32, f32)> = b.columns.offsets().collect();
            let count = columns.len() as u32;
            if count == 0 {
                continue;
            }
            let offset = self.element_scroll(page, node).map_or((0.0, 0.0), |s| page.scroll_destination(node).unwrap_or(s.0));
            let offset = (offset.0.abs(), offset.1);
            let port = b.padding_rect();
            let max = self.element_scroll(page, node).map_or((0.0, 0.0), |s| ((s.1 .0 - port.w).max(0.0), (s.1 .1 - port.h).max(0.0)));
            let pinned = page.carousel.pinned_column.filter(|p| {
                p.0 == node && p.1 < count && unmoved(p.2, page.scroll_destination(node).unwrap_or_else(|| self.element_scroll(page, node).map_or((0.0, 0.0), |s| s.0)))
            });
            // (At the end of the scroll range the last column is current.)
            let at = if let Some((_, column, _)) = pinned {
                column
            } else if (max.0 > 0.0 || max.1 > 0.0) && offset.0 >= max.0 - 0.5 && offset.1 >= max.1 - 0.5 {
                count - 1
            } else {
                let distance = |c: (f32, f32)| (c.0.min(max.0) - offset.0).abs() + (c.1.min(max.1) - offset.1).abs();
                (0..count).min_by(|&i, &j| distance(columns[i as usize]).total_cmp(&distance(columns[j as usize]))).unwrap_or(0)
            };
            out.insert(node, (count, at));
        }
        out
    }

    /// `target` was scrolled into view: in each scroller around it, its
    /// marker (and its column's) is current until the scroller moves, even
    /// where the scroll position alone would pick another (CSS Overflow 5
    /// §3.4).
    pub(crate) fn target_scroll_markers(&self, page: &mut Page, target: NodeId) {
        if page.styles.carousel.is_empty() {
            return;
        }
        self.flush_layout(page);
        // While `scrollIntoView` runs, the scrollers already stand where
        // their scrolls will end (a scroll still being finished has not).
        let preview = page.scroll_preview.is_some();
        let end = |s: &Scroller| if preview { s.shown } else { s.offset };
        let around: Vec<NodeId> = std::iter::successors(Some(target), |&n| page.doc.flat_parent(n)).collect();
        let groups: Vec<NodeId> = page.styles.carousel.iter().filter(|(_, c)| c.target_group).map(|(n, _)| *n).collect();
        for group in groups {
            let Some((_, to)) = target_group_links(page, group).into_iter().find(|l| around.contains(&l.1)) else { continue };
            let container = std::iter::successors(page.doc.flat_parent(to), |&n| page.doc.flat_parent(n))
                .find(|&n| !page.doc.is_element(n, "html") && !page.doc.is_element(n, "body") && is_scroll_container(page, n));
            let offset = match container {
                Some(n) => self.carousel_scroller(page, n).map(|s| end(&s)),
                None => Some(end(&viewport_scroller(page))),
            };
            if let Some(offset) = offset {
                page.carousel.pinned = Some((group, to, offset));
            }
        }
        for &origin in &around[1..] {
            let Some(styles) = page.styles.carousel.get(&origin) else { continue };
            let Some(s) = self.carousel_scroller(page, origin) else { continue };
            if styles.group.is_some() {
                let markers = group_markers(page, origin);
                if let Some(&marker) = around.iter().find(|n| markers.contains(n)) {
                    page.carousel.pinned = Some((origin, marker, end(&s)));
                }
            }
            if styles.column_marker.is_some() {
                let Some(b) = page.layout.box_of(&page.doc, origin) else { continue };
                let Some(at) = page.layout.box_of(&page.doc, target).map(|t| t.rect) else { continue };
                let at = ((at.x - s.port.x + s.shown.0).abs(), at.y - s.port.y + s.shown.1);
                let column = b.columns.offsets().enumerate().filter(|(_, c)| c.0 <= at.0 + 0.5 && c.1 <= at.1 + 0.5).map(|(i, _)| i).last();
                if let Some(column) = column {
                    page.carousel.pinned_column = Some((origin, column as u32, end(&s)));
                }
            }
        }
        // The states follow, though nothing may have scrolled.
        self.flush_layout(page);
    }

    /// The activation behaviour of the `::scroll-button()` or
    /// `::scroll-marker` under a click at the viewport point (`x`, `y`)
    /// whose event went to `target` (CSS Overflow 5 §3.3, §3.4). Whether
    /// there was one.
    pub(crate) fn activate_carousel(&self, page: &mut Page, target: NodeId, x: f32, y: f32) -> bool {
        if page.styles.carousel.is_empty() {
            return false;
        }
        let found = box_under(page, x + page.page_scroll.0, y + page.page_scroll.1);
        let Some((node, part, column)) = found.filter(|f| f.0 == target || page.doc.descendants(f.0).any(|d| d == target)) else { return false };
        match part {
            CarouselPart::Button(direction) => {
                if page.carousel.states.get(&(node, part)).is_some_and(|s| s & state::DISABLED != 0) {
                    return true;
                }
                let Some(s) = self.carousel_scroller(page, node) else { return true };
                // (A page of the scrollport, less some context, as browsers do.)
                let (dx, dy) = match direction {
                    ButtonDirection::Up => (0.0, -0.85 * s.port.h),
                    ButtonDirection::Down => (0.0, 0.85 * s.port.h),
                    ButtonDirection::Left => (-0.85 * s.port.w, 0.0),
                    ButtonDirection::Right => (0.85 * s.port.w, 0.0),
                    _ => return true,
                };
                let relative = std::mem::replace(&mut page.scroll_by, true);
                self.set_element_scroll(page, node, s.offset.0 + dx, s.offset.1 + dy);
                page.scroll_by = relative;
            }
            CarouselPart::ColumnMarker => {
                let Some(b) = page.layout.box_of(&page.doc, node) else { return true };
                let columns = b.columns.clone();
                let Some(s) = self.carousel_scroller(page, node) else { return true };
                let Some((x, y)) = columns.offsets().nth(column as usize) else { return true };
                let next_row = columns.offsets().map(|c| c.1).find(|&top| top > y + 0.5).unwrap_or(f32::INFINITY);
                self.set_element_scroll(page, node, x.clamp(s.x.0, s.x.1), y.clamp(s.y.0, s.y.1));
                self.flush_layout(page);
                // Sequential navigation goes on from the column's start.
                let Some(now) = self.carousel_scroller(page, node) else { return true };
                let first = page.doc.descendants(node).find(|&n| {
                    matches!(page.doc.node(n).data, rabbithole_dom::NodeData::Element(_))
                        // (Where it starts: an inline element has a
                        // rectangle for each line it is on.)
                        && page.layout.box_of(&page.doc, n).map(|b| b.rect).or_else(|| {
                            page.client_rects_of(n).into_iter().min_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)))
                        }).is_some_and(|r| {
                            let (cx, cy) = (r.x - now.port.x + now.offset.0, r.y - now.port.y + now.offset.1);
                            cy >= next_row - 0.5 || (cy >= y - 0.5 && cx >= x - 0.5)
                        })
                });
                if let Some(first) = first {
                    self.start_focus_before(page, first);
                }
            }
            CarouselPart::Marker => {
                let Some((&origin, _)) = page.styles.carousel.iter().find(|(&n, c)| c.group.is_some() && group_markers(page, n).contains(&node)) else { return true };
                let Some(s) = self.carousel_scroller(page, origin) else { return true };
                let Some((_, rect)) = page.layout.box_in_document(&page.doc, node) else { return true };
                let at = s.start_position(rect);
                let to = (
                    if s.x.1 > s.x.0 { at.0.clamp(s.x.0, s.x.1) } else { s.offset.0 },
                    if s.y.1 > s.y.0 { at.1.clamp(s.y.0, s.y.1) } else { s.offset.1 },
                );
                self.set_element_scroll(page, origin, to.0, to.1);
                let offset = self.carousel_scroller(page, origin).map_or(to, |s| s.offset);
                page.carousel.pinned = Some((origin, node, offset));
                self.start_focus_before(page, node);
            }
            _ => return false,

        }
        self.flush_layout(page);
        true
    }

    /// Make the next sequential focus navigation start at `node`, itself
    /// included.
    fn start_focus_before(&self, page: &mut Page, node: NodeId) {
        let mut before = None;
        for n in page.doc.descendants(rabbithole_dom::Document::ROOT) {
            if n == node {
                break;
            }
            before = Some(n);
        }
        if page.state.focused.is_some() {
            self.set_focus(page, None);
        }
        page.pointer.sequential_focus_start = before;
    }

    fn carousel_states(&self, page: &Page) -> CarouselStates {
        let mut states = CarouselStates::new();
        let originators: HashMap<NodeId, &CarouselStyles> = page.styles.carousel.iter().filter(|(_, c)| c.group.is_some() || !c.buttons.is_empty()).map(|(n, c)| (*n, c)).collect();
        for (&node, styles) in &originators {
            let scroller = self.carousel_scroller(page, node);
            for (direction, _) in &styles.buttons {
                if !scroller.as_ref().is_some_and(|s| s.can_scroll(*direction)) {
                    states.insert((node, CarouselPart::Button(*direction)), state::DISABLED);
                }
            }
            if styles.group.is_some() {
                let markers = group_markers(page, node);
                let pinned = page.carousel.pinned.filter(|p| p.0 == node && markers.contains(&p.1) && scroller.as_ref().is_some_and(|s| unmoved(p.2, s.offset))).map(|p| p.1);
                let current = pinned.or_else(|| scroller.as_ref().and_then(|s| self.current_marker(page, s, &markers))).or_else(|| markers.first().copied());
                if let Some(current) = current {
                    states.insert((current, CarouselPart::Marker), state::TARGET_CURRENT);
                    let at = markers.iter().position(|&m| m == current).unwrap_or(0);
                    for (i, &m) in markers.iter().enumerate() {
                        if i != at {
                            states.insert((m, CarouselPart::Marker), if i < at { state::TARGET_BEFORE } else { state::TARGET_AFTER });
                        }
                    }
                }
            }
        }
        // The user action states of the box under the pointer.
        if let Some((x, y)) = page.pointer.last_pos {
            if let Some((node, part, _)) = box_under(page, x + page.page_scroll.0, y + page.page_scroll.1) {
                if part != CarouselPart::ColumnMarker {
                    let held = if page.pointer.buttons & 1 != 0 { state::HOVER | state::ACTIVE } else { state::HOVER };
                    *states.entry((node, part)).or_default() |= held;
                }
            }
        }
        states
    }

    /// The scroll container an element is, with its offset and ranges in
    /// physical axes.
    fn carousel_scroller(&self, page: &Page, node: NodeId) -> Option<Scroller> {
        let (b, port, axes) = page.layout.scrollport(&page.doc, node)?;
        if !b.scroll_container {
            return None;
        }
        let (offset, size) = self.element_scroll(page, node)?;
        let shown = offset;
        let offset = page.scroll_destination(node).unwrap_or(offset);
        let sign = axes.to_physical((1.0, 1.0));
        let range = |sign: f32, size: f32, client: f32| {
            let end = (size - client).max(0.0);
            if sign < 0.0 { (-end, 0.0) } else { (0.0, end) }
        };
        Some(Scroller { port, offset, shown, x: range(sign.0, size.0, port.w), y: range(sign.1, size.1, port.h) })
    }

    /// The marker whose target the scroll position is closest to showing at
    /// the start of the scrollport (CSS Overflow 5 §3.4).
    fn current_marker(&self, page: &Page, scroller: &Scroller, markers: &[NodeId]) -> Option<NodeId> {
        let mut best: Option<((f32, f32), NodeId)> = None;
        let vertical = scroller.y.1 > scroller.y.0;
        for &marker in markers {
            let Some((_, rect)) = page.layout.box_in_document(&page.doc, marker) else { continue };
            // (The distance is from where a smooth scroll will end.)
            let at = scroller.start_position(rect);
            let (wanted, offset, range) = if vertical { (at.1, scroller.offset.1, scroller.y) } else { (at.0, scroller.offset.0, scroller.x) };
            let distance = ((wanted.clamp(range.0, range.1) - offset).abs(), (wanted - offset).abs());
            if best.is_none_or(|(d, _)| distance.0 < d.0 - 0.5 || (distance.0 < d.0 + 0.5 && distance.1 < d.1)) {
                best = Some((distance, marker));
            }
        }
        best.map(|(_, m)| m)
    }
}

/// Whether a scroll position is still the one recorded (layout rounding
/// aside).
fn unmoved(recorded: (f32, f32), now: (f32, f32)) -> bool {
    (recorded.0 - now.0).abs() < 1.0 && (recorded.1 - now.1).abs() < 1.0
}

struct Scroller {
    port: rabbithole_gfx::Rect,
    /// Where the scroll position is, or will be once a smooth scroll ends.
    offset: (f32, f32),
    /// Where it is now.
    shown: (f32, f32),
    x: (f32, f32),
    y: (f32, f32),
}

impl Scroller {
    /// The scroll position that shows `rect` (where it is now, on the page)
    /// at the start of the scrollport: its right side when the contents
    /// extend to the left.
    fn start_position(&self, rect: rabbithole_gfx::Rect) -> (f32, f32) {
        let x = if self.x.0 < 0.0 { rect.right() - self.port.right() } else { rect.x - self.port.x };
        (x + self.shown.0, rect.y - self.port.y + self.shown.1)
    }

    fn can_scroll(&self, direction: ButtonDirection) -> bool {
        match direction {
            ButtonDirection::Up => self.offset.1 > self.y.0 + 0.5,
            ButtonDirection::Down => self.offset.1 < self.y.1 - 0.5,
            ButtonDirection::Left => self.offset.0 > self.x.0 + 0.5,
            ButtonDirection::Right => self.offset.0 < self.x.1 - 0.5,
            _ => false,
        }
    }
}
