//! End-of-gesture snapping for ordinary vertical touch scrollers.

use rabbithole_dom::{DocumentWeak, NodeId};
use rabbithole_layout::{BoxKind, Formatting, InlineItem, LayoutBox};
use rabbithole_style::props::keyword_props::computed_keyword;
use rabbithole_style::{Length, Overflow, Overscroll, Position, WritingMode};

use crate::{Engine, Page, ScriptOutcome, element_scroll_range};

type Offset = (f32, f32);

/// The target which actually consumed a relative scroll step.
#[derive(Clone, Copy, PartialEq)]
pub enum ScrollMovement {
    Unmoved,
    Frame,
    Element { node: NodeId, from: Offset, to: Offset },
}

pub(crate) struct Gesture {
    document: DocumentWeak,
    target: Option<Target>,
}

struct Target {
    node: NodeId,
    offset: Offset,
    down: bool,
}

impl Gesture {
    pub(crate) fn tracks(&self, node: NodeId) -> bool {
        self.target.as_ref().is_some_and(|target| target.node == node)
    }
}

impl Engine {
    /// Allow a closing touch gesture to settle its one inner scroller.
    /// Embedders opt in per gesture, leaving existing scroll routes unchanged.
    pub fn begin_touch_scroll(&self, page: &mut Page) {
        page.touch_scroll = Some(Gesture { document: page.doc.weak_identity(), target: None });
    }

    pub fn cancel_touch_scroll(&self, page: &mut Page) {
        page.touch_scroll = None;
    }

    /// Apply a raw touch step and record the element that consumed it. A change
    /// of target, frame scrolling or handoff ends snap tracking for the gesture.
    pub fn touch_scroll_delta(&self, page: &mut Page, doc: Offset, view: Offset, dx: f32, dy: f32) -> ScrollMovement {
        let movement = self.scroll_movement_at_view(page, doc, view, dx, dy);
        let Some(mut gesture) = page.touch_scroll.take() else { return movement };
        let ScrollMovement::Element { node, from, to } = movement else { return movement };
        if !gesture.document.is_for(&page.doc) || from.0 != to.0 || from.1 == to.1
            || gesture.target.as_ref().is_some_and(|target| target.node != node || target.offset != from)
        {
            return movement;
        }
        gesture.target = Some(Target { node, offset: to, down: to.1 > from.1 });
        page.touch_scroll = Some(gesture);
        movement
    }

    /// Consume the gesture before firing events so callbacks cannot finalize
    /// it again. Geometry is read from the current layout at the terminal.
    pub fn end_touch_scroll(&self, page: &mut Page) -> ScriptOutcome {
        let Some(Gesture { document, target: Some(target) }) = page.touch_scroll.take() else {
            return ScriptOutcome::default();
        };
        let node = target.node;
        if !document.is_for(&page.doc) || !page.doc.is_connected(node) {
            return ScriptOutcome::default();
        }
        let Some(y) = snap_destination(page, &target) else { return ScriptOutcome::default() };
        let to = (target.offset.0, y);
        let mut out = self.set_scroll_position(page, Some(node), to);
        if out.navigation.is_none() && document.is_for(&page.doc) && page.doc.is_connected(node)
            && self.element_scroll(page, node).is_some_and(|(offset, _)| offset == to)
        {
            out.merge(self.fire_scrollend(page, Some(node)));
        }
        out
    }
}

fn snap_destination(page: &Page, target: &Target) -> Option<f32> {
    let node = target.node;
    if page.doc.is_element(node, "html") || page.doc.is_element(node, "body") {
        return None;
    }
    let scroller = page.layout.untransformed_box_of(&page.doc, node)?;
    let style = &scroller.style;
    if scroller.kind != BoxKind::Block || scroller.formatting != Formatting::Block
        || !scroller.scroll_container || !matches!(style.overflow_y, Overflow::Auto | Overflow::Scroll)
        || style.writing_mode != WritingMode::HorizontalTb || style.overscroll_y != Overscroll::Auto
        || computed_keyword(style, "scroll-snap-type") != Some("y mandatory")
        || style.rare.as_deref().and_then(|rare| rare.scroll()).is_some_and(|edges| edges.padding != [Length::Auto; 4])
        || scroller.scroll_offset != target.offset
    {
        return None;
    }
    let port = scroller.padding_rect();
    let (max_x, max_y) = element_scroll_range(scroller);
    if max_x > 0.0 || !max_y.is_finite() || max_y <= 0.0 || !port.y.is_finite() || port.h <= 0.0 {
        return None;
    }

    let natural = target.offset.1;
    let mut best: Option<(f32, f32)> = None;
    let mut pending = vec![scroller];
    while let Some(parent) = pending.pop() {
        // An inline snap area has no standalone LayoutBox. Encountering
        // one also puts the scroller outside this experiment's scope.
        if parent.items.iter().any(|item| matches!(item, InlineItem::Open { style, .. }
            if computed_keyword(style, "scroll-snap-align") != Some("none")))
        {
            return None;
        }
        let direct_children = std::ptr::eq(parent, scroller);
        for b in &parent.children {
            match computed_keyword(&b.style, "scroll-snap-align") {
                Some("none" | "none start" | "none center" | "none end") => {}
                Some("start" | "start none" | "start center" | "start end")
                    if direct_children && ordinary_panel(b, port.h) =>
                {
                    let y = natural + (b.rect.y - port.y);
                    if !y.is_finite() {
                        return None;
                    }
                    let y = y.clamp(0.0, max_y);
                    let distance = (y - natural).abs();
                    if best.is_none_or(|(offset, previous)| {
                        distance < previous || (distance == previous && if target.down { y > offset } else { y < offset })
                    }) {
                        best = Some((y, distance));
                    }
                }
                _ => return None,
            }
            if !b.scroll_container {
                pending.push(b);
            }
        }
    }
    best.map(|(offset, _)| offset)
}

fn ordinary_panel(b: &LayoutBox, port_height: f32) -> bool {
    b.kind == BoxKind::Block && b.node.is_some() && b.flow.is_in_flow()
        && !b.fixed && !b.clamped && b.unfragmented_rect().is_none()
        && b.style.writing_mode == WritingMode::HorizontalTb
        && b.style.position == Position::Static && !b.style.has_transform()
        && b.rect.h > 0.0 && b.rect.h <= port_height
        && computed_keyword(&b.style, "scroll-snap-stop") == Some("normal")
        && b.style.rare.as_deref().and_then(|rare| rare.scroll()).is_none_or(|edges| edges.margin == [0.0; 4])
}
