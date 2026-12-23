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
use rabbithole_style::StyleOptions;
use std::collections::HashMap;

/// What a page keeps for its carousel pseudo-elements.
#[derive(Default)]
pub(crate) struct CarouselPage {
    pub states: CarouselStates,
    /// The marker last activated: it stays current until its scroller
    /// moves (group, marker, offset).
    pinned: Option<(NodeId, NodeId, (f32, f32))>,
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
        if styles.is_some_and(|c| c.group.is_some()) {
            continue;
        }
        stack.extend(page.doc.flat_children(node).into_iter().rev());
    }
    out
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
        if page.styles.carousel.is_empty() {
            return false;
        }
        let states = self.carousel_states(page);
        let columns = self.carousel_columns(page);
        if states == page.carousel.states && columns == page.carousel.columns {
            return false;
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
        columns_changed || before != page.styles.carousel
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
            let (count, step) = b.columns;
            if count == 0 {
                continue;
            }
            let offset = self.element_scroll(page, node).map_or(0.0, |s| s.0 .0.abs());
            let max = self.element_scroll(page, node).map_or(0.0, |s| (s.1 .0 - b.padding_rect().w).max(0.0));
            // (At the end of the scroll range the last column is current.)
            let at = if max > 0.0 && offset >= max - 0.5 { count - 1 } else { ((offset / step.max(1.0)).round() as u32).min(count - 1) };
            out.insert(node, (count, at));
        }
        out
    }

    /// The activation behaviour of the `::scroll-button()` or
    /// `::scroll-marker` under a click at the viewport point (`x`, `y`)
    /// whose event went to `target` (CSS Overflow 5 §3.3, §3.4). Whether
    /// there was one.
    pub(crate) fn activate_carousel(&self, page: &mut Page, target: NodeId, x: f32, y: f32) -> bool {
        if page.styles.carousel.is_empty() {
            return false;
        }
        fn find(b: &LayoutBox, x: f32, y: f32, out: &mut Option<(NodeId, CarouselPart)>) {
            if let (Some(PseudoElement::Carousel(c)), Some(node)) = (b.pseudo, b.node) {
                let r = b.rect;
                if matches!(c.part, CarouselPart::Button(_) | CarouselPart::Marker) && x >= r.x && y >= r.y && x < r.right() && y < r.bottom() {
                    *out = Some((node, c.part));
                }
            }
            for child in &b.children {
                find(child, x, y, out);
            }
        }
        let mut found = None;
        find(&page.layout.root, x + page.page_scroll.0, y + page.page_scroll.1, &mut found);
        let Some((node, part)) = found.filter(|f| f.0 == target || page.doc.descendants(f.0).any(|d| d == target)) else { return false };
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
            _ => {
                let Some((&origin, _)) = page.styles.carousel.iter().find(|(&n, c)| c.group.is_some() && group_markers(page, n).contains(&node)) else { return true };
                let Some(s) = self.carousel_scroller(page, origin) else { return true };
                let Some(rect) = page.layout.box_of(&page.doc, node).map(|b| b.rect) else { return true };
                let wanted = |at: f32, offset: f32, range: (f32, f32)| (at + offset).clamp(range.0, range.1);
                let to = (
                    if s.x.1 > s.x.0 { wanted(rect.x - s.port.x, s.offset.0, s.x) } else { s.offset.0 },
                    if s.y.1 > s.y.0 { wanted(rect.y - s.port.y, s.offset.1, s.y) } else { s.offset.1 },
                );
                self.set_element_scroll(page, origin, to.0, to.1);
                let offset = self.carousel_scroller(page, origin).map_or(to, |s| s.offset);
                page.carousel.pinned = Some((origin, node, offset));
            }
        }
        self.flush_layout(page);
        true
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
                let pinned = page.carousel.pinned.filter(|p| p.0 == node && markers.contains(&p.1) && scroller.as_ref().is_some_and(|s| s.offset == p.2)).map(|p| p.1);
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
        let sign = axes.to_physical((1.0, 1.0));
        let range = |sign: f32, size: f32, client: f32| {
            let end = (size - client).max(0.0);
            if sign < 0.0 { (-end, 0.0) } else { (0.0, end) }
        };
        Some(Scroller { port, offset, x: range(sign.0, size.0, port.w), y: range(sign.1, size.1, port.h) })
    }

    /// The marker whose target the scroll position is closest to showing at
    /// the start of the scrollport (CSS Overflow 5 §3.4).
    fn current_marker(&self, page: &Page, scroller: &Scroller, markers: &[NodeId]) -> Option<NodeId> {
        let mut best: Option<((f32, f32), NodeId)> = None;
        let vertical = scroller.y.1 > scroller.y.0;
        for &marker in markers {
            let Some(target) = page.layout.box_of(&page.doc, marker) else { continue };
            let (at, offset, range) = if vertical {
                (target.rect.y - scroller.port.y, scroller.offset.1, scroller.y)
            } else {
                (target.rect.x - scroller.port.x, scroller.offset.0, scroller.x)
            };
            let wanted = at + offset;
            let distance = ((wanted.clamp(range.0, range.1) - offset).abs(), (wanted - offset).abs());
            if best.is_none_or(|(d, _)| distance.0 < d.0 - 0.5 || (distance.0 < d.0 + 0.5 && distance.1 < d.1)) {
                best = Some((distance, marker));
            }
        }
        best.map(|(_, m)| m)
    }
}

struct Scroller {
    port: rabbithole_gfx::Rect,
    offset: (f32, f32),
    x: (f32, f32),
    y: (f32, f32),
}

impl Scroller {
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
