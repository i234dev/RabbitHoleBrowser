//! Used text sizes for a desktop page fitted to a phone. Choose the size
//! after the column width is known, before measuring the words and lines.
//! Keep intrinsic widths and the cascade at the author's sizes so changes
//! to the text cannot feed back into the width of the column.

use crate::tree::{BoxKind, InlineItem, LayoutBox};
use crate::LayoutContext;
use rabbithole_dom::NodeId;
use rabbithole_style::props::keyword_props::declared;
use rabbithole_style::{ComputedStyle, Position, TextOverflow, Visibility};
use std::collections::HashMap;
use std::rc::Rc;

/// A reader should be able to follow a line across a broad paragraph.
/// Narrow sidebars, menus and controls have little room to grow.
fn reading_block(ctx: &LayoutContext, b: &LayoutBox, width: f32) -> bool {
    let s = &b.style;
    if !matches!(b.kind, BoxKind::Block | BoxKind::AnonymousBlock) || b.pseudo.is_some()
        || !s.white_space.wraps() || s.writing_mode.is_vertical() || s.line_clamp.is_some()
        || s.text_overflow != TextOverflow::Clip || !s.height.is_auto() || !s.max_height.is_auto()
        || s.line_height == Some(0.0) || b.marker_text.is_some()
    {
        return false;
    }

    // Estimate two lines at the specified size without shaping everything
    // twice. Count ordinary text, skipping generated runs and controls.
    // Ideographs already offer breaks between adjacent characters.
    let mut length = 0.0;
    let mut breaks = 0;
    let mut node = b.node;
    for item in &b.items {
        let InlineItem::Text { text, style, node: Some(id), elem } = item else { continue };
        if elem.is_some_and(|n| matches!(ctx.doc.tag(n), Some("a" | "button" | "code")))
            || !style.white_space.wraps() || style.visibility != Visibility::Visible || style.font_size < 6.0
        {
            continue;
        }
        node.get_or_insert(*id);
        let mut space = true;
        for c in text.chars() {
            if c.is_whitespace() {
                if !space { breaks += 1; }
                space = true;
            } else {
                space = false;
                let wide = matches!(c as u32, 0x2e80..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff | 0x20000..=0x3ffff);
                if wide { breaks += 1; }
                length += style.font_size.min(24.0) * if wide { 1.0 } else { 0.55 };
            }
            if length >= 2.0 * width && breaks >= 5 {
                return node.is_some_and(|n| room_to_grow(ctx, n));
            }
        }
    }
    false
}

fn room_to_grow(ctx: &LayoutContext, mut node: NodeId) -> bool {
    loop {
        if let Some(el) = ctx.doc.element(node) {
            if matches!(el.tag.as_str(), "nav" | "menu" | "button" | "select" | "textarea" | "input"
                | "pre" | "code" | "table" | "svg" | "math" | "option" | "summary")
                || el.attr("contenteditable").is_some_and(|v| !v.eq_ignore_ascii_case("false"))
                || el.attr("role").is_some_and(|v| matches!(v, "button" | "menu" | "menubar" | "navigation" | "toolbar"))
            {
                return false;
            }
            if let Some(style) = ctx.styles.get(node) {
                if matches!(style.position, Position::Fixed | Position::Sticky | Position::Absolute)
                    || style.line_clamp.is_some()
                    || (!matches!(el.tag.as_str(), "body" | "html") && (!style.height.is_auto() || !style.max_height.is_auto()))
                {
                    return false;
                }
            }
        }
        let Some(parent) = ctx.doc.box_parent(node) else { return true };
        node = parent;
    }
}

fn adjusted(s: &Rc<ComputedStyle>, auto: f32) -> Rc<ComputedStyle> {
    let scale = match declared(s, "text-size-adjust") {
        // The parser normalizes none to 100%, including the prefixed form.
        Some(v) if v != "auto" => v.strip_suffix('%').and_then(|v| v.parse::<f32>().ok())
            .map_or(1.0, |percent| (percent / 100.0).clamp(0.0, 4.0)),
        _ if s.font_size >= 6.0 && s.white_space.wraps() => {
            // Larger faces need less help. Preserve the difference in size
            // between the body text and a heading without scaling it twice.
            1.0 + (auto - 1.0) * (18.0 / s.font_size).min(1.0)
        }
        _ => 1.0,
    };
    if scale == 1.0 {
        return s.clone();
    }
    let mut used = (**s).clone();
    used.font_size *= scale;
    used.font_size_unadjusted = used.font_size_unadjusted.map(|px| px * scale);
    used.line_height = used.line_height.map(|px| px * scale);
    for d in &mut used.applied_decorations {
        d.font_size *= scale;
    }
    Rc::new(used)
}

/// Temporary inputs to the inline formatter. Each line fragment keeps its
/// final metrics for painting, selections and hit testing.
pub(super) struct Original {
    style: Rc<ComputedStyle>,
    items: Vec<InlineItem>,
    pieces: Option<Box<[crate::inline::Piece]>>,
}

impl Original {
    pub(super) fn restore(self, b: &mut LayoutBox) {
        b.style = self.style;
        b.items = self.items;
        b.pieces = self.pieces;
    }
}

pub(super) fn prepare(ctx: &LayoutContext, b: &mut LayoutBox, width: f32, screen: f32) -> Option<Original> {
    let width = width.min(ctx.viewport_width);
    if width <= screen || screen < 1.0 || !reading_block(ctx, b, width) {
        return None;
    }
    // Fit a column to the screen. Aim for 12 device-independent px when
    // the column still has room for 18 em, up to the original text size
    // on screen. Extremely small windows do not magnify without bound.
    let inverse = (ctx.viewport_width / screen).clamp(1.0, 4.0);
    let floor = (12.0 * inverse).min(width / 18.0) / b.style.font_size.max(6.0);
    let auto = (width / screen).max(floor).min(inverse);
    let mut scaled = HashMap::new();
    let mut enlarge = |style: &Rc<ComputedStyle>| {
        scaled.entry(Rc::as_ptr(style)).or_insert_with(|| adjusted(style, auto)).clone()
    };
    let style = enlarge(&b.style);
    let mut items = b.items.clone();
    let mut changed = false;
    for item in &mut items {
        match item {
            InlineItem::Text { style, .. } | InlineItem::Open { style, .. } => {
                let next = enlarge(style);
                changed |= !Rc::ptr_eq(style, &next);
                *style = next;
            }
            _ => {}
        }
    }
    if !changed { return None; }
    Some(Original {
        style: std::mem::replace(&mut b.style, style),
        items: std::mem::replace(&mut b.items, items),
        pieces: b.pieces.take(),
    })
}
