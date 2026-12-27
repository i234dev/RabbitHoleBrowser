//! Vertical writing modes (CSS Writing Modes 3) by transposition.
//!
//! A box whose `writing-mode` is vertical while its parent's is not (or
//! the root element) starts a vertical subtree. The subtree is laid out by
//! the ordinary (horizontal) algorithms in its own *logical* coordinate
//! space — the inline axis along x, the block axis along y — with every
//! style transposed (physical `height` becomes the logical width, the
//! physical side at block-start becomes the logical top, ...). An
//! anonymous wrapper box takes the subtree's place in the physical tree:
//! it is sized from the logical result (width = logical height) and maps
//! the subtree onto the page with a transform:
//!
//! - `vertical-rl`: a 90° clockwise rotation (block-start on the right);
//!   text set sideways is exactly the rotated horizontal text;
//! - `vertical-lr`: a reflection about the diagonal (block-start on the
//!   left); text and images are flipped back locally when painted.

use crate::block::{Cb, Layouter, Margins, WidthMode};
use crate::float::Bfc;
use crate::tree::{BoxKind, Flow, Formatting, InlineItem, LayoutBox, WmKind};
use rabbithole_gfx::{Matrix, Rect};
use rabbithole_style::{ComputedStyle, Display, Edges, Float, ItemAlign, Length, Position, WritingMode};
use std::collections::HashMap;
use std::rc::Rc;

/// `style` transposed into the logical space of a `mode` subtree.
pub(crate) fn transposed_as(style: &ComputedStyle, mode: WritingMode) -> ComputedStyle {
    let mut s = style.clone();
    if style.layout_transposed || !mode.is_vertical() {
        return s;
    }
    let m = mode;
    fn map<T: Copy>(e: Edges<T>, m: WritingMode) -> Edges<T> {
        match m {
            WritingMode::VerticalRl => Edges { top: e.right, right: e.bottom, bottom: e.left, left: e.top },
            WritingMode::SidewaysLr => Edges { top: e.left, right: e.top, bottom: e.right, left: e.bottom },
            _ => Edges { top: e.left, right: e.bottom, bottom: e.right, left: e.top },
        }
    }
    s.margin = map(style.margin, m);
    s.padding = map(style.padding, m);
    s.border_width = map(style.border_width, m);
    s.border_style = map(style.border_style, m);
    s.border_color = map(style.border_color, m);
    s.inset = map(style.inset, m);
    s.width = style.height;
    s.height = style.width;
    s.contain_intrinsic_width = style.contain_intrinsic_height;
    s.contain_intrinsic_height = style.contain_intrinsic_width;
    s.contain_intrinsic_width_auto = style.contain_intrinsic_height_auto;
    s.contain_intrinsic_height_auto = style.contain_intrinsic_width_auto;
    s.min_width = style.min_height;
    s.min_height = style.min_width;
    s.max_width = style.max_height;
    s.max_height = style.max_width;
    // aspect-ratio is width / height: inverted in logical space, and a
    // definite logical height gives the logical width.
    if let Some(r) = style.aspect_ratio() {
        s.aspect_ratio_terms = style.aspect_ratio_terms.map(|(w, h)| (h, w));
        if let (Length::Auto, Length::Px(h)) = (s.width, s.height) {
            s.width = Length::Px(h / r);
        }
    }
    s.overflow_x = style.overflow_y;
    s.overflow_y = style.overflow_x;
    // Corners: [top-left, top-right, bottom-right, bottom-left], (h, v).
    let r = style.border_radii;
    let sw = |c: (Length, Length)| (c.1, c.0);
    s.border_radii = match m {
        WritingMode::VerticalRl => [sw(r[1]), sw(r[2]), sw(r[3]), sw(r[0])],
        WritingMode::SidewaysLr => [sw(r[3]), sw(r[0]), sw(r[1]), sw(r[2])],
        _ => [sw(r[0]), sw(r[3]), sw(r[2]), sw(r[1])],
    };
    // Upright vertical text is typeset left to right: its used direction
    // is ltr (CSS Writing Modes 3 §5.1).
    if style.text_orientation == rabbithole_style::TextOrientation::Upright && !style.writing_sideways {
        s.direction = rabbithole_style::Direction::Ltr;
    }
    s.layout_transposed = true;
    s
}

#[derive(Default)]
struct Cache {
    map: HashMap<*const ComputedStyle, Rc<ComputedStyle>>,
}

impl Cache {
    /// `s` in the logical space of a `mode` subtree.
    fn get(&mut self, s: &Rc<ComputedStyle>, mode: WritingMode) -> Rc<ComputedStyle> {
        if s.layout_transposed || !mode.is_vertical() {
            return s.clone();
        }
        self.map.entry(Rc::as_ptr(s)).or_insert_with(|| Rc::new(transposed_as(s, mode))).clone()
    }
}

/// The text runs of `text` combined upright by `text-combine-upright`
/// value `tcu` (1: all; n + 1: up to n ASCII digits in a row), as
/// `(start, end, combined)` byte ranges covering the text.
fn combined_runs(text: &str, tcu: u8) -> Vec<(usize, usize, bool)> {
    if tcu == 1 {
        return vec![(0, text.len(), true)];
    }
    let max = (tcu - 1) as usize;
    let mut out = Vec::new();
    let b = text.as_bytes();
    let (mut i, mut last) = (0, 0);
    while i < b.len() {
        if b[i].is_ascii_digit() {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i - start <= max {
                if start > last {
                    out.push((last, start, false));
                }
                out.push((start, i, true));
                last = i;
            }
        } else {
            i += 1;
        }
    }
    if last < b.len() {
        out.push((last, b.len(), false));
    }
    out
}

#[cfg(test)]
pub(crate) fn combined_runs_for_test(text: &str, tcu: u8) -> Vec<(usize, usize, bool)> {
    combined_runs(text, tcu)
}

/// `text-combine-upright` (CSS Writing Modes 3 §9.1): each combined text
/// run of the vertical inline formatting context `b` becomes an atomic
/// inline holding the run set horizontally (its wrapper turns it upright
/// and squeezes it into 1em).
fn combine_upright(b: &mut LayoutBox, cache: &mut Cache, mode: WritingMode) {
    let mut items = Vec::with_capacity(b.items.len() + 2);
    let mut children: Vec<LayoutBox> = Vec::with_capacity(b.children.len() + 1);
    let mut old_children = std::mem::take(&mut b.children).into_iter().map(Some).collect::<Vec<_>>();
    let mut take = |i: usize, children: &mut Vec<LayoutBox>| {
        children.push(old_children[i].take().unwrap_or_else(|| LayoutBox::new(BoxKind::Block, None, b.style.clone())));
        children.len() - 1
    };
    for it in std::mem::take(&mut b.items) {
        match it {
            InlineItem::Text { text, style, node, elem } if style.text_combine_upright != 0 && !style.writing_sideways && style.writing_mode.is_vertical() && !style.layout_transposed => {
                for (s, e, combined) in combined_runs(&text, style.text_combine_upright) {
                    let run: Rc<str> = Rc::from(&text[s..e]);
                    if !combined {
                        items.push(InlineItem::Text { text: run, style: style.clone(), node, elem });
                        continue;
                    }
                    let em = style.font_size;
                    let mut st = ComputedStyle::inherit_from(&style);
                    st.writing_mode = WritingMode::HorizontalTb;
                    st.writing_sideways = false;
                    st.text_combine_upright = 0;
                    st.display = Display::InlineBlock;
                    st.display_before_blockification = Display::InlineBlock;
                    st.width = Length::Px(em);
                    st.line_height = Some(em);
                    st.text_align = rabbithole_style::TextAlign::Center;
                    st.text_indent = Length::ZERO;
                    // One line: white space collapses (or not) as usual.
                    st.white_space = match style.white_space {
                        rabbithole_style::WhiteSpace::Normal | rabbithole_style::WhiteSpace::PreLine => rabbithole_style::WhiteSpace::Nowrap,
                        rabbithole_style::WhiteSpace::BreakSpacesNowrap => rabbithole_style::WhiteSpace::Pre,
                        rabbithole_style::WhiteSpace::PreWrap | rabbithole_style::WhiteSpace::BreakSpaces => rabbithole_style::WhiteSpace::Pre,
                        ws => ws,
                    };
                    st.unicode_bidi = style.unicode_bidi;
                    // (The composition is decorated as one glyph of the
                    // vertical line, not as horizontal text.)
                    st.applied_decorations = Vec::new();
                    st.text_orientation = rabbithole_style::TextOrientation::Mixed;
                    let st = Rc::new(st);
                    let mut inner = LayoutBox::new(BoxKind::InlineBlock, None, st.clone());
                    inner.formatting = Formatting::Inline;
                    inner.bfc_root = true;
                    inner.items.push(InlineItem::Text { text: run, style: st, node, elem });
                    let mut w = wrap(inner, cache, false, mode);
                    w.wm_tcy = true;
                    children.push(w);
                    items.push(InlineItem::Atomic(children.len() - 1));
                }
            }
            InlineItem::Atomic(i) => items.push(InlineItem::Atomic(take(i, &mut children))),
            InlineItem::Float(i) => items.push(InlineItem::Float(take(i, &mut children))),
            InlineItem::Absolute(i) => items.push(InlineItem::Absolute(take(i, &mut children))),
            other => items.push(other),
        }
    }
    // (Children no item refers to keep their place at the end.)
    children.extend(old_children.into_iter().flatten());
    b.items = items;
    b.children = children;
}

/// The contents of the table cell `cell`, whose writing mode is orthogonal
/// to the space it lives in (`outer`), moved into an orthogonal flow of
/// their own: an anonymous block with the cell's writing mode, wrapped. The
/// cell keeps its place (and box) in the table.
fn wrap_cell_contents(cell: &mut LayoutBox, cache: &mut Cache, outer: WritingMode) {
    // (The cell's own physical style: the contents' writing mode.)
    let phys = cell.style.clone();
    let mut st = ComputedStyle::inherit_from(&phys);
    st.writing_mode = phys.writing_mode;
    st.writing_sideways = phys.writing_sideways;
    st.direction = phys.direction;
    st.display = Display::Block;
    st.display_before_blockification = Display::Block;
    st.text_align = phys.text_align;
    // (The wrapper takes the cell's `vertical-align`, see
    // `layout_wm_wrapper`.)
    st.vertical_align = phys.vertical_align;
    let mut inner = LayoutBox::new(BoxKind::AnonymousBlock, None, Rc::new(st));
    inner.formatting = cell.formatting;
    inner.items = std::mem::take(&mut cell.items);
    inner.children = std::mem::take(&mut cell.children);
    inner.built_from = cell.built_from.clone();
    cell.formatting = Formatting::Block;
    let mut w = wrap(inner, cache, false, outer);
    w.wm_cell = true;
    cell.children.push(w);
}

/// Transpose a vertical subtree in place (styles of boxes and inline items).
fn transpose_subtree(b: &mut LayoutBox, cache: &mut Cache, mode: WritingMode) {
    if b.items.iter().any(|it| matches!(it, InlineItem::Text { style, .. } if style.text_combine_upright != 0)) {
        combine_upright(b, cache, mode);
    }
    b.style = cache.get(&b.style, mode);
    for it in &mut b.items {
        match it {
            InlineItem::Text { style, .. } | InlineItem::Open { style, .. } => *style = cache.get(style, mode),
            _ => {}
        }
    }
    for i in 0..b.children.len() {
        let c = &b.children[i];
        if c.wm_wrapper {
            continue;
        }
        // A top-layer box uses physical viewport coordinates. Its own
        // writing mode still determines how to lay out its contents.
        if c.is_top_layer_root() {
            if c.style.writing_mode.is_vertical() {
                let c = std::mem::replace(&mut b.children[i], LayoutBox::new(BoxKind::Block, None, b.style.clone()));
                b.children[i] = wrap(c, cache, false, WritingMode::HorizontalTb);
            } else {
                prepare_children(&mut b.children[i], cache);
            }
            continue;
        }
        // A horizontal block inside the vertical subtree is an orthogonal
        // flow of its own.
        // Images stay upright: they are wrapped like horizontal blocks.
        let image = c.kind == BoxKind::Image && !c.style.layout_transposed;
        let orthogonal = image
            || (!c.style.writing_mode.is_vertical() && !c.style.layout_transposed && !matches!(c.kind, BoxKind::Text | BoxKind::LineBreak | BoxKind::Inline) && !table_internal(b, c));
        if c.kind == BoxKind::TableCell && !c.style.writing_mode.is_vertical() && !c.style.layout_transposed {
            // An orthogonal cell: its contents form the orthogonal flow.
            wrap_cell_contents(&mut b.children[i], cache, mode);
            let cell = &mut b.children[i];
            cell.style = cache.get(&cell.style, mode);
            continue;
        }
        // A block with the opposite block flow direction (`vertical-rl` in
        // `vertical-lr`, or the reverse) is laid out in its own logical
        // space, its block axis reversed. A subgrid needs the same wrapper
        // so its shared tracks can be expressed in its own line order.
        let reversed = matches!((mode, c.style.writing_mode), (WritingMode::VerticalLr, WritingMode::VerticalRl) | (WritingMode::VerticalRl, WritingMode::VerticalLr))
            && !c.style.layout_transposed
            && matches!(c.kind, BoxKind::Block | BoxKind::InlineBlock)
            // (In-flow boxes only: floats and positioned boxes are placed
            // by their own algorithms.)
            && c.flow == Flow::InFlow
            && !table_internal(b, c)
            && (matches!(b.formatting, Formatting::Block | Formatting::Inline)
                || (b.formatting == Formatting::Grid && crate::grid::subgrid::requests(c) != (false, false)))
            // (Inside a reversed box left in place, its contents keep its
            // direction.)
            && b.style.writing_mode == mode;
        if reversed {
            let c = std::mem::replace(&mut b.children[i], LayoutBox::new(BoxKind::Block, None, b.style.clone()));
            b.children[i] = wrap(c, cache, false, mode);
            continue;
        }
        if orthogonal {
            let mut c = std::mem::replace(&mut b.children[i], LayoutBox::new(BoxKind::Block, None, b.style.clone()));
            if image {
                let mut st = (*c.style).clone();
                st.inline_size_is_height = st.writing_mode.is_vertical();
                st.writing_mode = WritingMode::HorizontalTb;
                c.style = Rc::new(st);
            }
            b.children[i] = wrap(c, cache, false, mode);
        } else {
            transpose_subtree(&mut b.children[i], cache, mode);
        }
    }
}

/// Wrap the box `r` (physical style) whose writing mode differs from its
/// parent's (`outer`, the mode of the space the wrapper lives in).
fn wrap(mut r: LayoutBox, cache: &mut Cache, is_root: bool, outer: WritingMode) -> LayoutBox {
    let phys = r.style.clone();
    // The wrapper keeps the outer role: margins, floating, positioning.
    let mut ws = ComputedStyle::inherit_from(&phys);
    ws.writing_mode = WritingMode::HorizontalTb;
    ws.display = if phys.display.is_inline_level() { Display::InlineBlock } else { Display::Block };
    ws.display_before_blockification = phys.display_before_blockification;
    ws.position = phys.position;
    ws.overlay = phys.overlay;
    ws.inset = phys.inset;
    ws.z_index = phys.z_index;
    // The legacy `clip` of an absolutely positioned box: the wrapper is
    // the positioned box now.
    ws.clip_rect = phys.clip_rect;
    ws.float = phys.float;
    ws.clear = phys.clear;
    ws.margin = phys.margin;
    ws.width = phys.width;
    ws.height = phys.height;
    ws.min_width = phys.min_width;
    ws.max_width = phys.max_width;
    ws.min_height = phys.min_height;
    ws.max_height = phys.max_height;
    ws.box_sizing = phys.box_sizing;
    ws.vertical_align = phys.vertical_align;
    ws.order = phys.order;
    ws.flex_grow = phys.flex_grow;
    ws.flex_shrink = phys.flex_shrink;
    ws.flex_basis = phys.flex_basis;
    ws.flex_basis_content = phys.flex_basis_content;
    ws.align_self = phys.align_self;
    ws.justify_self = phys.justify_self;
    ws.align_self_flags = phys.align_self_flags;
    ws.justify_self_flags = phys.justify_self_flags;
    ws.grid_row_start = phys.grid_row_start.clone();
    ws.grid_row_end = phys.grid_row_end.clone();
    ws.grid_column_start = phys.grid_column_start.clone();
    ws.grid_column_end = phys.grid_column_end.clone();
    if is_root {
        // The canvas takes the root's background (or the body's).
        ws.background_color = phys.background_color;
        if ws.background_color.is_transparent() {
            if let Some(body) = r.children.iter().find(|c| c.is_in_flow()) {
                ws.background_color = body.style.background_color;
            }
        }
    }
    if outer.is_vertical() {
        // In a vertical subtree's logical space.
        ws = transposed_as(&ws, outer);
        ws.writing_mode = outer;
    }
    let mut w = LayoutBox::new(if ws.display == Display::InlineBlock { BoxKind::InlineBlock } else { BoxKind::Block }, None, Rc::new(ws));
    w.wm_kind = match (outer, phys.writing_mode) {
        (WritingMode::HorizontalTb, WritingMode::VerticalRl) => WmKind::Cw,
        (WritingMode::VerticalRl, WritingMode::HorizontalTb) => WmKind::Ccw,
        (WritingMode::HorizontalTb, WritingMode::SidewaysLr) => WmKind::Ccw,
        (WritingMode::SidewaysLr, WritingMode::HorizontalTb) => WmKind::Cw,
        (WritingMode::VerticalLr, WritingMode::VerticalRl) | (WritingMode::VerticalRl, WritingMode::VerticalLr) => WmKind::Flip,
        _ => WmKind::Reflect,
    };
    w.flow = r.flow;
    w.fixed = r.fixed;
    w.bfc_root = true;
    w.formatting = Formatting::Block;
    w.wm_wrapper = true;
    w.built_from = r.built_from.clone();
    // The inner box: logical style without the outer role.
    if phys.writing_mode.is_vertical() {
        transpose_subtree(&mut r, cache, phys.writing_mode);
    } else {
        prepare_children(&mut r, cache);
    }
    let mut inner = (*r.style).clone();
    inner.overlay = false;
    // Background images and gradients are painted by the wrapper in
    // physical space (they must not turn with the contents).
    if outer == WritingMode::HorizontalTb && (phys.background_image.is_some() || !phys.background_layers.is_empty()) {
        let mut bg = (*phys).clone();
        bg.background_color = rabbithole_gfx::Color::TRANSPARENT;
        w.wm_background = Some(Rc::new(bg));
        inner.background_image = None;
        inner.background_layers = Vec::new();
    }
    inner.margin = Edges::all(Length::ZERO);
    inner.clip_rect = None;
    inner.float = Float::None;
    inner.clear = rabbithole_style::Clear::None;
    if phys.position != Position::Static {
        // Still the containing block of its positioned descendants.
        inner.position = Position::Relative;
        inner.inset = Edges::all(Length::Auto);
    }
    if inner.display.is_inline_level() {
        inner.display = match inner.display {
            Display::InlineFlex => Display::Flex,
            Display::InlineGrid => Display::Grid,
            Display::InlineTable => Display::Table,
            _ => Display::FlowRoot,
        };
    }
    r.style = Rc::new(inner);
    r.kind = if r.kind == BoxKind::InlineBlock { BoxKind::Block } else { r.kind };
    r.flow = Flow::InFlow;
    r.fixed = false;
    r.bfc_root = true;
    w.children.push(r);
    w
}

/// Table rows, cells and the table inside its wrapper must stay where
/// they are (their parents lay them out as table parts).
fn table_internal(parent: &LayoutBox, b: &LayoutBox) -> bool {
    let table = b.kind == BoxKind::Table || b.formatting == Formatting::Table;
    // (A table box outside a table wrapper box is the table itself.)
    (table && parent.formatting == Formatting::TableWrapper) || matches!(b.kind, BoxKind::TableRow | BoxKind::TableCell) || b.formatting == Formatting::TableRow || crate::table::is_row_group(b)
}

/// Find the vertical subtrees below `b` (whose mode is `mode`) and wrap them.
fn prepare_children(b: &mut LayoutBox, cache: &mut Cache) -> bool {
    let mut has_orthogonal_flow = false;
    for i in 0..b.children.len() {
        let c = &b.children[i];
        if c.wm_wrapper {
            has_orthogonal_flow = true;
            continue;
        }
        let vertical = c.style.writing_mode.is_vertical() && !c.style.layout_transposed;
        if vertical && c.kind == BoxKind::TableCell {
            // An orthogonal cell: its contents form the orthogonal flow.
            wrap_cell_contents(&mut b.children[i], cache, WritingMode::HorizontalTb);
            has_orthogonal_flow = true;
            continue;
        }
        // Images are not turned; table parts cannot leave their table.
        if vertical && !matches!(c.kind, BoxKind::Text | BoxKind::LineBreak | BoxKind::Image) && !table_internal(b, c) {
            let c = std::mem::replace(&mut b.children[i], LayoutBox::new(BoxKind::Block, None, b.style.clone()));
            b.children[i] = wrap(c, cache, false, WritingMode::HorizontalTb);
            has_orthogonal_flow = true;
        } else if !vertical && !c.all_horizontal {
            let c = &mut b.children[i];
            let found = prepare_children(c, cache);
            c.all_horizontal = !found;
            has_orthogonal_flow |= found;
        }
    }
    has_orthogonal_flow
}

/// Set up the vertical subtrees of a freshly built box tree; returns the
/// (possibly wrapped) root.
pub(crate) fn prepare(root: LayoutBox, body: Option<rabbithole_dom::NodeId>) -> (LayoutBox, bool) {
    let mut cache = Cache::default();
    let mut root = root;
    // The principal writing mode comes from the body when there is one
    // (CSS Writing Modes 3 §8): the root is laid out in it.
    // Layout, paint, size or style containment on the root or the body
    // stops it (CSS Contain 1 §3).
    let contained = |s: &ComputedStyle| s.contain_layout || s.contain_paint || s.contain_size || s.contain_style;
    if let Some(bs) = root.children.iter().find(|c| c.node.is_some() && c.node == body).map(|c| c.style.clone()) {
        if bs.writing_mode != root.style.writing_mode && !contained(&bs) && !contained(&root.style) && !root.style.layout_transposed && !root.wm_wrapper {
            let mut s = (*root.style).clone();
            s.writing_mode = bs.writing_mode;
            root.style = Rc::new(s);
        }
        // `direction` propagates the same way (CSS Writing Modes 4 §8): the
        // root's anonymous blocks (its own inline content) follow it.
        if bs.direction != root.style.direction && !contained(&bs) && !contained(&root.style) && !root.style.layout_transposed && !root.wm_wrapper {
            let mut s = (*root.style).clone();
            s.direction = bs.direction;
            root.style = Rc::new(s);
            for c in root.children.iter_mut().filter(|c| c.kind == BoxKind::AnonymousBlock) {
                let mut s = (*c.style).clone();
                s.direction = bs.direction;
                c.style = Rc::new(s);
            }
        }
    }
    if root.style.writing_mode.is_vertical() && !root.style.layout_transposed && !root.wm_wrapper {
        return (wrap(root, &mut cache, true, WritingMode::HorizontalTb), true);
    }
    let has_orthogonal_flow = prepare_children(&mut root, &mut cache) || root.wm_wrapper;
    (root, has_orthogonal_flow)
}

impl<'a> Layouter<'a> {
    pub(crate) fn orthogonal_inline_bound(&self, style: &ComputedStyle, block: Option<f32>) -> f32 {
        block.unwrap_or_else(|| {
            let viewport = icb_inline_size(self.ctx, style);
            self.ortho_cb_max.or(self.ortho_scroller).map_or(viewport, |limit| limit.min(viewport))
        })
    }

    fn fitted_grid_inline_mode(&mut self, inner: &mut LayoutBox, mode: WidthMode, available: f32) -> WidthMode {
        if matches!(mode, WidthMode::ShrinkToFit) {
            if let Some(size) = self.fit_wrapped_row_subgrid_inline(inner, available) {
                return WidthMode::Fixed(size);
            }
        }
        mode
    }

    /// Lay out a vertical subtree's wrapper `w` (physical, in a horizontal
    /// parent) at `top`: the inner box in its logical space, then the
    /// wrapper sized and mapped onto the page.
    pub(crate) fn layout_wm_wrapper(&mut self, w: &mut LayoutBox, cb: &Cb, top: f32, mode: WidthMode, forced_h: Option<f32>) {
        if w.wm_kind == WmKind::Flip {
            return self.layout_flip_wrapper(w, cb, top, mode, forced_h);
        }
        let phys = w.style.clone();
        let cbw = cb.width;
        let m = |l: Length| l.resolve(cbw).unwrap_or(0.0);
        let (ml, mr, mt, mb) = (m(phys.margin.left), m(phys.margin.right), m(phys.margin.top), m(phys.margin.bottom));
        let is_root = w.children.first().and_then(|r| r.node).is_some_and(|n| Some(n) == self.ctx.doc.html_element());
        let kind = w.wm_kind;
        let rl = kind == WmKind::Cw;
        let cell_contents = w.wm_cell;
        let Some(r) = w.children.first_mut() else { return };
        // The available inline size is the wrapper's height available;
        // without a definite one, the initial containing block's size in
        // the orthogonal box's inline axis (CSS Writing Modes 3 §7.3).
        let vp_h = icb_inline_size(self.ctx, &r.style);
        // Without a definite containing block height, the containing
        // block's max-height or the nearest scroll container's fixed size
        // stands in, when smaller than the initial containing block
        // (CSS Writing Modes 4 §7.3.1).
        // A `stretch` inline size fills the block axis of the parent like a stretched height
        // does: the margins that collapse through the parent's edges do not count (CSS Sizing 4).
        let (ignore_start, ignore_end) = if rabbithole_style::is_stretch(r.style.width) { self.stretch_ignores_margins } else { (false, false) };
        let (mt_used, mb_used) = (if ignore_start { 0.0 } else { mt }, if ignore_end { 0.0 } else { mb });
        let avail = if is_root { cb.height.unwrap_or(vp_h) } else { (self.orthogonal_inline_bound(&r.style, cb.height) - mt_used - mb_used).max(0.0) };
        let inline_auto = r.style.width.is_auto();
        let pb_inline = r.style.padding.left.resolve_or_zero(cbw) + r.style.padding.right.resolve_or_zero(cbw) + r.style.border_width.left + r.style.border_width.right;
        let lmode = match mode {
            // A physical height forced by the parent (stretched flex / grid
            // items) is the logical width.
            _ if forced_h.is_some() && !is_root => WidthMode::Fixed((forced_h.unwrap_or(0.0) - pb_inline).max(0.0)),
            // A definite physical width forced by the parent (flex / grid
            // items, cells) is the logical block size.
            WidthMode::Fixed(_) if !is_root => {
                if inline_auto {
                    WidthMode::ShrinkToFit
                } else {
                    WidthMode::Fill
                }
            }
            _ if is_root || !inline_auto => WidthMode::Fill,
            // The contents of an orthogonal cell fill a definite cell.
            _ if cell_contents && cb.height.is_some() => WidthMode::Fill,
            _ => WidthMode::ShrinkToFit,
        };
        // Normal block flow aligns the wrapper with `justify-self`.
        let in_flow = !is_root && !cell_contents && matches!(mode, WidthMode::Fill);
        let forced_block = match mode {
            WidthMode::Fixed(wv) if !is_root => Some(wv),
            // `justify-self: stretch` stretches an auto physical width.
            WidthMode::Fill if in_flow && phys.justify_self == ItemAlign::Stretch && phys.width.is_auto() => Some((cbw - ml - mr).max(0.0)),
            _ => None,
        };
        let lcb = Cb { x: 0.0, width: avail, height: Some((cbw - ml - mr).max(0.0)) };
        let mut bfc = Bfc::new();
        // Percentage paddings refer to the containing block's inline size,
        // the outer space's width (CSS Box 4 §4.2), not the logical width
        // of the transposed space.
        let pad = r.style.padding;
        let percent_padding = [pad.top, pad.right, pad.bottom, pad.left].iter().any(|l| l.has_percent());
        let own_style = percent_padding.then(|| {
            let mut st = (*r.style).clone();
            let px = |l: Length| Length::Px(l.resolve_or_zero(cbw));
            st.padding = Edges { top: px(pad.top), right: px(pad.right), bottom: px(pad.bottom), left: px(pad.left) };
            r.layout_cache = None;
            std::mem::replace(&mut r.style, Rc::new(st))
        });
        // The outer space's constraints do not apply to the other axis.
        let saved_ortho = (self.ortho_scroller.take(), self.ortho_cb_max.take());
        let lmode = self.fitted_grid_inline_mode(r, lmode, avail);
        let mut table_style = None;
        if let Some(h) = forced_block {
            let pb = r.style.padding.top.resolve_or_zero(cbw) + r.style.padding.bottom.resolve_or_zero(cbw) + r.style.border_width.top + r.style.border_width.bottom;
            self.forced_content_height = Some((h - pb).max(0.0));
            if matches!(r.formatting, Formatting::Table | Formatting::TableWrapper) && r.style.height != Length::Px(h) {
                // A table's height is a minimum: the size the parent
                // gives it (a flexed item) replaces it.
                let mut st = (*r.style).clone();
                st.height = Length::Px(h);
                st.box_sizing = rabbithole_style::BoxSizing::BorderBox;
                table_style = Some(std::mem::replace(&mut r.style, Rc::new(st)));
                r.layout_cache = None;
            }
        } else {
            self.forced_content_height = None;
        }
        self.layout_block(r, &lcb, 0.0, &mut bfc, lmode);
        (self.ortho_scroller, self.ortho_cb_max) = saved_ortho;
        self.forced_content_height = None;
        if let Some(st) = table_style {
            r.style = st;
            r.layout_cache = None;
        }
        if let Some(st) = own_style {
            r.style = st;
            r.layout_cache = None;
        }
        let lr = r.rect;
        let (pw, ph) = (lr.h, lr.w);
        // A combined-upright run wider than its 1em box is squeezed into it.
        let squeeze = if w.wm_tcy { tcy_squeeze(r) } else { None };
        let mut x = if is_root && rl { cb.x + cb.width - pw - mr } else { cb.x + ml };
        if in_flow {
            // `justify-self` (CSS Align §6.1) in the free space.
            let free = cbw - ml - mr - pw;
            let start = if self.cb_rtl { 1.0 } else { 0.0 };
            let mods = rabbithole_style::AlignMods::of_item(phys.justify_self, phys.justify_self_flags);
            let f = crate::block::abs_align_fraction(phys.justify_self, mods, self.cb_rtl, kind == WmKind::Cw, true);
            let mut f = f.unwrap_or(start);
            if mods.safe && free < 0.0 {
                f = start;
            }
            x = cb.x + ml + free * f;
        }
        // The horizontal contents of a cell in a vertical table: the cell's
        // `vertical-align` acts in their block axis, the physical vertical
        // one, which is the table space's inline axis.
        if cell_contents && phys.layout_transposed {
            let f = match phys.vertical_align {
                rabbithole_style::VerticalAlign::Middle => 0.5,
                rabbithole_style::VerticalAlign::Bottom => 1.0,
                _ => 0.0,
            };
            x += (cbw - ml - mr - pw).max(0.0) * f;
        }
        let y = top;
        // Logical → physical.
        let mtx: Matrix = match kind {
            WmKind::Cw => [0.0, 1.0, -1.0, 0.0, x + pw + lr.y, y - lr.x],
            WmKind::Reflect => [0.0, 1.0, 1.0, 0.0, x - lr.y, y - lr.x],
            WmKind::Ccw => [0.0, -1.0, 1.0, 0.0, x - lr.y, y + ph + lr.x],
            // (Laid out by `layout_flip_wrapper`.)
            WmKind::Flip => [1.0, 0.0, 0.0, 1.0, x - lr.x, y - lr.y],
        };
        let mtx = match squeeze {
            Some(sq) => rabbithole_style::multiply_matrix(mtx, sq),
            None => mtx,
        };
        w.wm_transform = Some(mtx);
        w.rect = Rect::new(x, y, pw, ph);
        w.content_rect = w.rect;
        w.margin = Edges { top: mt, right: mr, bottom: mb, left: ml };
        w.collapsed_bottom_margin = mb;
        w.bottom_margins = Margins::of(mb).pair();
        w.baseline = None;
        w.fixed = phys.position == Position::Fixed;
        w.lines.clear();
        crate::grid::subgrid::project_wrapper_baselines(w);
    }

    /// [`Self::layout_wm_wrapper`] for a block-axis reversal: the inner box
    /// is laid out in the same axes and mirrored in the block axis (the
    /// logical y of the space the wrapper lives in).
    fn layout_flip_wrapper(&mut self, w: &mut LayoutBox, cb: &Cb, top: f32, mode: WidthMode, forced_h: Option<f32>) {
        let st = w.style.clone();
        let cbw = cb.width;
        let m = |l: Length| l.resolve(cbw).unwrap_or(0.0);
        let (ml, mr, mt, mb) = (m(st.margin.left), m(st.margin.right), m(st.margin.top), m(st.margin.bottom));
        let Some(r) = w.children.first_mut() else { return };
        // A stretched block size counts the margins that do not collapse through the parent.
        let stretched = [r.style.height, r.style.min_height, r.style.max_height].into_iter().any(rabbithole_style::is_stretch);
        let (ignore_start, ignore_end) = if stretched { self.stretch_ignores_margins } else { (false, false) };
        let lheight = if stretched && !forced_h.is_some() { cb.height.map(|h| (h - if ignore_start { 0.0 } else { mt } - if ignore_end { 0.0 } else { mb }).max(0.0)) } else { cb.height };
        let lcb = Cb { x: 0.0, width: (cbw - ml - mr).max(0.0), height: lheight };
        let mut bfc = Bfc::new();
        self.forced_content_height = forced_h;
        self.layout_block(r, &lcb, 0.0, &mut bfc, mode);
        self.forced_content_height = None;
        // (The inner box keeps its inline offset: self-alignment.)
        let lr = r.rect;
        let (x, y) = (cb.x + ml, top);
        w.wm_transform = Some([1.0, 0.0, 0.0, -1.0, x, y + lr.h + lr.y]);
        w.rect = Rect::new(x + lr.x, y, lr.w, lr.h);
        w.content_rect = w.rect;
        w.margin = Edges { top: mt, right: mr, bottom: mb, left: ml };
        w.collapsed_bottom_margin = mb;
        w.bottom_margins = Margins::of(mb).pair();
        w.baseline = None;
        w.fixed = st.position == Position::Fixed;
        w.lines.clear();
        crate::grid::subgrid::project_wrapper_baselines(w);
    }

    /// Intrinsic widths of a vertical subtree's wrapper: its block size
    /// when laid out in the viewport height.
    pub(crate) fn wm_wrapper_intrinsic(&mut self, w: &mut LayoutBox) -> (f32, f32) {
        self.wm_wrapper_intrinsic_in(w, None)
    }

    /// The same in a containing block of definite height `cb_h`.
    pub(crate) fn wm_wrapper_intrinsic_in(&mut self, w: &mut LayoutBox, cb_h: Option<f32>) -> (f32, f32) {
        if w.wm_kind == WmKind::Flip {
            // (Same axes: the inner box's own intrinsic widths.)
            let Some(r) = w.children.first_mut() else { return (0.0, 0.0) };
            return self.intrinsic(r);
        }
        let _probe = self.grid_publication.probe();
        let margins = w.style.margin.top.resolve_or_zero(0.0) + w.style.margin.bottom.resolve_or_zero(0.0);
        let Some(r) = w.children.first_mut() else { return (0.0, 0.0) };
        let avail = cb_h.map(|h| (h - margins).max(0.0)).unwrap_or_else(|| icb_inline_size(self.ctx, &r.style));
        let lcb = Cb { x: 0.0, width: avail, height: None };
        let mut bfc = Bfc::new();
        self.forced_content_height = None;
        let mode = if r.style.width.is_auto() { WidthMode::ShrinkToFit } else { WidthMode::Fill };
        let mode = self.fitted_grid_inline_mode(r, mode, avail);
        self.layout_block(r, &lcb, 0.0, &mut bfc, mode);
        let h = r.rect.h;
        (h, h)
    }
}

/// The horizontal scale (as a matrix in `r`'s space) fitting the text of a
/// combined-upright box `r` into its content box, when it overflows.
fn tcy_squeeze(r: &mut LayoutBox) -> Option<Matrix> {
    let (mut x0, mut x1) = (f32::INFINITY, f32::NEG_INFINITY);
    for f in r.lines.iter().flat_map(|l| &l.fragments) {
        x0 = x0.min(f.rect.x);
        x1 = x1.max(f.rect.right());
    }
    let c = r.content_rect;
    let wid = x1 - x0;
    if !(wid > c.w + 0.01) || c.w <= 0.0 {
        return None;
    }
    // The text starts at the content box's left edge (whatever its
    // alignment and direction), then is scaled about that edge.
    let dx = c.x - x0;
    if dx != 0.0 {
        for f in r.lines.iter_mut().flat_map(|l| &mut l.fragments) {
            f.rect.x += dx;
        }
    }
    let sx = c.w / wid;
    Some([sx, 0.0, 0.0, 1.0, c.x * (1.0 - sx), 0.0])
}

/// The initial containing block's size in the inline axis of a box of
/// (physical) style `s`: the viewport height for vertical text.
fn icb_inline_size(ctx: &crate::LayoutContext, s: &ComputedStyle) -> f32 {
    if s.writing_mode.is_vertical() { ctx.viewport_height.max(1.0) } else { ctx.viewport_width.max(1.0) }
}

/// Map a physical rectangle into the logical space of a wrapper.
pub(crate) fn to_logical(m: Matrix, r: Rect) -> Rect {
    match crate::tree::invert_matrix(m) {
        Some(inv) => rabbithole_gfx::path::transform_rect_bounds(&inv, r),
        None => r,
    }
}
