//! The boxes of the CSS carousel pseudo-elements (CSS Overflow 5 §3): a
//! scroller's `::scroll-marker-group` and `::scroll-button()`s are siblings
//! of its box, and the group holds the `::scroll-marker`s of the scroller's
//! columns and descendants.

use crate::build::Builder;
use crate::tree::{BoxKind, LayoutBox};
use rabbithole_css::selector::{CarouselPart, CarouselPseudo};
use rabbithole_css::PseudoElement;
use rabbithole_dom::{NodeData, NodeId};
use rabbithole_style::{ComputedStyle, Content, ContentItem, Display, Position};
use std::rc::Rc;

fn pseudo(part: CarouselPart) -> PseudoElement {
    PseudoElement::Carousel(CarouselPseudo { part, states: 0 })
}

/// The `scroll-marker-group` of a style: (generates a group, before).
pub fn marker_group_position(style: &ComputedStyle) -> Option<bool> {
    let value = rabbithole_style::props::keyword_props::declared(style, "scroll-marker-group")?;
    Some(value.starts_with("before"))
}

/// Whether the absolutely positioned or fixed descendants of an element are
/// laid out within it.
fn contains_positioned(style: &ComputedStyle) -> (bool, bool) {
    let fixed = style.has_transform() || style.contain_layout || style.contain_paint;
    (fixed || style.position != Position::Static, fixed)
}

impl Builder<'_> {
    /// Whether `node` has boxes to add beside its own.
    pub(crate) fn has_carousel_boxes(&self, node: NodeId) -> bool {
        !self.ctx.styles.carousel.is_empty()
            && self.ctx.styles.carousel.get(&node).is_some_and(|c| c.group.is_some() || !c.buttons.is_empty())
    }

    /// Put the group and the buttons of `node` around its boxes, which start
    /// at `at` in `out`: a group "before", the element, the buttons, a group
    /// "after". (CSS Overflow 5 §3.2 says the buttons precede the element;
    /// the engine that ships them, and the web-platform-tests, have them
    /// follow it.)
    pub(crate) fn add_carousel_boxes(&self, node: NodeId, out: &mut Vec<LayoutBox>, at: usize) {
        let Some(styles) = self.ctx.styles.carousel.get(&node) else { return };
        let Some(own) = self.ctx.styles.get(node) else { return };
        if own.display == Display::Contents {
            return;
        }
        // Only a scroll container has a marker group (§3.2).
        let scrolls = self.ctx.doc.html_element() == Some(node) || crate::flex::is_scroll_container(own);
        let mut before = Vec::new();
        let mut group_after = None;
        if let (Some(group), Some(first), true) = (&styles.group, marker_group_position(own), scrolls) {
            let mut markers = Vec::new();
            // (Skipped contents have no boxes, so no markers either.)
            if !own.content_visibility_hidden {
                // (The markers of a flex or grid group are its items, so
                // blockified.)
                let items = matches!(group.display, Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid);
                self.own_column_markers(node, items, &mut markers);
                let (absolute, fixed) = contains_positioned(own);
                self.collect_markers(node, absolute, fixed, items, &mut markers);
            }
            let built = self.build_generated(node, pseudo(CarouselPart::Group), group.clone(), &[], markers);
            if first {
                before.extend(built);
            } else {
                group_after = built;
            }
        }
        for (direction, style) in &styles.buttons {
            out.extend(self.build_carousel_box(node, pseudo(CarouselPart::Button(*direction)), style));
        }
        out.splice(at..at, before);
        out.extend(group_after);
    }

    fn build_carousel_box(&self, node: NodeId, which: PseudoElement, style: &Rc<ComputedStyle>) -> Option<LayoutBox> {
        let Content::Items(items) = &style.content else { return None };
        self.build_generated(node, which, style.clone(), items, Vec::new())
    }

    fn build_marker(&self, node: NodeId, part: CarouselPart, style: &Rc<ComputedStyle>, item: bool) -> Option<LayoutBox> {
        let blockified = match style.display {
            Display::Inline | Display::InlineBlock if item => Display::Block,
            Display::InlineFlex if item => Display::Flex,
            Display::InlineGrid if item => Display::Grid,
            Display::InlineTable if item => Display::Table,
            _ => return self.build_carousel_box(node, pseudo(part), style),
        };
        let mut style = (**style).clone();
        style.display = blockified;
        self.build_carousel_box(node, pseudo(part), &Rc::new(style))
    }

    /// The `::column::scroll-marker`s of `node`, one for each column the
    /// last layout gave it.
    fn own_column_markers(&self, node: NodeId, item: bool, out: &mut Vec<LayoutBox>) {
        let Some((normal, current)) = self.ctx.styles.carousel.get(&node).and_then(|c| c.column_marker.as_ref()) else { return };
        let Some(&(count, active)) = self.ctx.styles.carousel_columns.get(&node) else { return };
        for i in 0..count {
            let style = if i == active { current } else { normal };
            out.extend(self.build_marker(node, CarouselPart::ColumnMarker, style, item));
        }
    }

    /// The `::scroll-marker`s of the descendants of `parent`, in tree order.
    /// A scroller with a group of its own keeps its descendants' markers; a
    /// positioned box laid out outside the scroller is no part of it.
    fn collect_markers(&self, parent: NodeId, absolute: bool, fixed: bool, item: bool, out: &mut Vec<LayoutBox>) {
        let doc = self.ctx.doc;
        for child in doc.flat_children(parent) {
            if !matches!(doc.node(child).data, NodeData::Element(_)) {
                continue;
            }
            let Some(style) = self.ctx.styles.get(child) else { continue };
            if style.display == Display::None {
                continue;
            }
            let contained = match style.position {
                Position::Absolute => absolute,
                Position::Fixed => fixed,
                _ => true,
            };
            let carousel = self.ctx.styles.carousel.get(&child);
            if contained {
                self.own_column_markers(child, item, out);
                if let Some(marker) = carousel.and_then(|c| c.marker.as_ref()) {
                    out.extend(self.build_marker(child, CarouselPart::Marker, marker, item));
                }
            }
            if style.content_visibility_hidden || carousel.is_some_and(|c| c.group.is_some()) && crate::flex::is_scroll_container(style) {
                continue;
            }
            let (a, f) = contains_positioned(style);
            self.collect_markers(child, absolute || a, fixed || f, item, out);
        }
    }
}
