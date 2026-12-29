//! CSS Multi-column Layout 1.
//!
//! A multi-column container lays its contents out once as a single
//! column as wide as its columns (the *flow thread*), then fragments that
//! flow into columns (CSS Fragmentation 3):
//!
//! 1. The flow is flattened into break-relevant events in document order:
//!    the starts and ends of fragmentable block containers, and
//!    unbreakable pieces (line boxes, monolithic boxes, floats).
//! 2. A column height is chosen: balanced (the smallest height for which
//!    the flow fits in the columns) or the container's available height.
//! 3. Pieces that would cross the end of a column are pushed to the start
//!    of the next one (a *strut*), honouring forced breaks, `break-*:
//!    avoid`, `orphans` and `widows`. Margins adjoining an unforced break
//!    are truncated.
//! 4. Each piece moves to its column; block containers crossing column
//!    ends get one fragment per column ([`ColPieces`]), painted as slices
//!    of the unfragmented box (`box-decoration-break: slice`) and reported
//!    by `getClientRects()`.
//!
//! `column-span: all` children split the contents into column sets laid
//! out (and balanced) separately, with the spanners between them.

use crate::block::{Cb, Layouter, WidthMode};
use crate::float::Bfc;
use crate::tree::{BoxKind, Flow, Formatting, FragmentKind, LayoutBox};
use rabbithole_gfx::Rect;
use rabbithole_style::props::multicol as mc;
use rabbithole_style::{ComputedStyle, FlexDirection, Overflow};

/// A fragment of a box broken across columns.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ColPiece {
    /// The fragment's border box (document coordinates).
    pub rect: Rect,
    /// Translation from the flow thread to the fragment's column.
    pub dx: f32,
    pub dy: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ColumnGroups {
    Rows(ColRows),
    Flex(FlexFlow),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FlexFlow {
    edges: FlexBreaks,
    gaps: Box<[FlexGap]>,
    /// Child indices in flex line order, marking the first box of
    /// each line. Empty for a single or sliceable flow.
    order: Box<[FlexMember]>,
    rows: Box<[FlexRow]>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FlexMember {
    pub item: usize,
    pub first: bool,
    /// Unused space from stretching to the line's cross size. Breaks
    /// inside the item can consume it before enlarging the row.
    reserve: f32,
    stretch: bool,
}

impl FlexMember {
    pub(crate) fn new(item: usize, first: bool, reserve: Option<f32>) -> Self {
        Self { item, first, reserve: reserve.unwrap_or_default(), stretch: reserve.is_some() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FlexRow {
    top: f32,
    height: f32,
    edges: FlexBreaks,
    /// Extent that an item needs to remain unbroken, measured from
    /// the row start. A shorter item need not keep its taller peers
    /// together when they can fragment independently.
    keep: f32,
}

impl FlexRow {
    pub(crate) fn new((top, height): (f32, f32), b: &LayoutBox, members: &[FlexMember]) -> Self {
        let mut edges = FlexBreaks::default();
        let mut keep = 0.0f32;
        for m in members {
            let item = &b.children[m.item];
            edges.include(item, true);
            edges.include(item, false);
            // A break before the first unbreakable child can move
            // the entire row. Once a margin or padding precedes it,
            // that break is local to this item instead.
            let origin = b.content_rect.y + top;
            let mut first = item;
            while (first.rect.y - origin).abs() <= EPS {
                if mc::avoids_column_break(first.style.break_inside) || !can_fragment(first) {
                    keep = keep.max(first.rect.bottom() - origin);
                    break;
                }
                if first.formatting != Formatting::Block {
                    break;
                }
                let Some(child) = first.children.iter().find(|c| c.flow == Flow::InFlow && !c.clamped) else { break };
                first = child;
            }
        }
        Self { top, height, edges, keep }
    }
}

impl LayoutBox {
    /// Parallel items in a row lane move as a unit at a break between
    /// tracks. Limit this to atomic contents contained in their own
    /// track, so the row can be recovered from each item's position.
    pub(crate) fn record_lane_rows(&mut self, rows: Vec<(f32, f32)>, mut items: impl Iterator<Item = (usize, usize)>) {
        if self.flow != Flow::InFlow || !can_fragment(self) || !self.style.height.is_auto()
            || mc::avoids_column_break(self.style.break_inside) || crate::gap_rules::has_rules(&self.style)
            || rows.iter().any(|&(_, h)| h <= EPS)
            || rows.windows(2).any(|p| p[0].0 + p[0].1 > p[1].0 + EPS)
        {
            return;
        }
        if items.all(|(i, r)| {
            let item = &self.children[i];
            let (top, h) = rows[r];
            item.flow == Flow::InFlow && !item.clamped && item.children.is_empty() && item.lines.is_empty()
                && item.breaks() == FlexBreaks::default()
                && item.rect.y >= top - EPS && item.rect.y < top + h - EPS && item.rect.bottom() <= top + h + EPS
        }) {
            self.column_groups = Some(Box::new(ColumnGroups::Rows(ColRows { rows, ..ColRows::default() })));
        }
    }

    fn column_rows(&self) -> Option<&ColRows> {
        match self.column_groups.as_deref()? {
            ColumnGroups::Rows(rows) => Some(rows),
            _ => None,
        }
    }

    fn flex_order(&self) -> Option<&[FlexMember]> {
        match self.column_groups.as_deref()? {
            ColumnGroups::Flex(flow) if !flow.order.is_empty() && flow.order.len() == self.children.len() => Some(&flow.order),
            _ => None,
        }
    }

    fn flex_rows(&self) -> &[FlexRow] {
        match self.column_groups.as_deref() {
            Some(ColumnGroups::Flex(flow)) if flow.order.len() == self.children.len() => &flow.rows,
            _ => &[],
        }
    }

    /// The same sequence for collecting breakpoints and moving boxes.
    /// Each flex column starts an independent flow at the container's
    /// original offset. Its out-of-flow boxes are relative to that same
    /// origin, independent of the order of its flex items.
    fn break_order(&self) -> impl Iterator<Item = FlexMember> {
        let (columns, children) = match self.flex_order() {
            Some(columns) => (columns.to_vec(), Vec::new()),
            None => (Vec::new(), child_order(self)),
        };
        columns.into_iter().chain(children.into_iter().map(|item| FlexMember::new(item, false, None)))
    }

    fn flex_gap_before(&self, item: usize) -> Option<(f32, f32)> {
        let ColumnGroups::Flex(flow) = self.column_groups.as_deref()? else { return None };
        let gap = &flow.gaps[flow.gaps.binary_search_by_key(&item, |g| g.item).ok()?];
        let bottom = self.content_rect.y + gap.end;
        Some((bottom - gap.size, bottom))
    }

    fn breaks(&self) -> FlexBreaks {
        let mut edges = FlexBreaks {
            before: BreakBetween::of(self.style.break_before),
            after: BreakBetween::of(self.style.break_after),
        };
        if let Some(ColumnGroups::Flex(flow)) = self.column_groups.as_deref() {
            edges.before = edges.before.max(flow.edges.before);
            edges.after = edges.after.max(flow.edges.after);
        }
        edges
    }
}

/// The cells of a table row in a column flow are parallel flows, like
/// the items of a flex line (CSS Fragmentation 3 §4). A row holding part
/// of a cell that spans rows stays whole.
pub(crate) fn record_cell_flows(row: &mut LayoutBox, in_columns: bool) {
    row.column_groups = None;
    let cells = |c: &&LayoutBox| c.flow == Flow::InFlow && c.kind == BoxKind::TableCell;
    if !in_columns || row.children.iter().filter(cells).nth(1).is_none()
        || !row.children.iter().all(|c| c.flow == Flow::Absolute || (cells(&c) && !c.clamped && c.rect.bottom() <= row.rect.bottom() + EPS))
    {
        return;
    }
    let mut order: Vec<FlexMember> = Vec::with_capacity(row.children.len());
    order.extend(row.children.iter().enumerate().filter(|(_, c)| c.flow == Flow::Absolute).map(|(i, _)| FlexMember::new(i, false, None)));
    let start = order.len();
    for (i, cell) in row.children.iter().enumerate().filter(|(_, c)| cells(c)) {
        // The room a cell has beyond its content: a break inside it can
        // use that before the row grows.
        let used = cell.lines.iter().map(|l| l.rect.bottom())
            .chain(cell.children.iter().filter(|c| c.flow == Flow::InFlow).map(|c| c.margin_rect().bottom()))
            .fold(cell.content_rect.y, f32::max);
        order.push(FlexMember::new(i, order.len() == start, Some((cell.content_rect.bottom() - used).max(0.0))));
    }
    let lines = FlexRow::new((0.0, row.rect.h), row, &order[start..]);
    FlexBreaks::default().store(row, Vec::new(), order, vec![lines]);
}

/// The items sharing a grid row are parallel flows too, and a row gap is
/// truncated at a break (CSS Grid 2 §12). `rows` are the tracks as
/// (offset in the content box, size), `items` (child, row). Only grids
/// whose items stay within one row each are broken this way; others are
/// left to break as stacked boxes, if they are stacked.
pub(crate) fn record_grid_rows(grid: &mut LayoutBox, rows: &[(f32, f32)], mut items: Vec<(usize, usize)>, row_gap: f32) {
    items.sort_unstable_by_key(|&(i, r)| (r, i));
    // (A decorated grid records its rows even with one item each: its
    // rules follow them.)
    if !(items.windows(2).any(|p| p[0].1 == p[1].1) || crate::gap_rules::has_rules(&grid.style))
        || items.len() != grid.children.iter().filter(|c| c.flow != Flow::Absolute).count()
        || !items.iter().all(|&(i, r)| {
            let (item, origin) = (&grid.children[i], grid.content_rect.y);
            item.flow == Flow::InFlow && !item.clamped && !item.style.multicol && rows.get(r).is_some_and(|&(top, h)| {
                item.rect.y >= origin + top - EPS && item.rect.bottom() <= origin + top + h + EPS
            })
        })
    {
        return;
    }
    let mut order: Vec<FlexMember> = Vec::with_capacity(grid.children.len());
    order.extend(grid.children.iter().enumerate().filter(|(_, c)| c.flow == Flow::Absolute).map(|(i, _)| FlexMember::new(i, false, None)));
    let (mut lines, mut gaps) = (Vec::new(), Vec::new());
    for line in items.chunk_by(|a, b| a.1 == b.1) {
        let (top, height) = rows[line[0].1];
        let start = order.len();
        for (n, &(i, _)) in line.iter().enumerate() {
            let item = &grid.children[i];
            let used = item.lines.iter().map(|l| l.rect.bottom())
                .chain(item.children.iter().filter(|c| c.flow == Flow::InFlow).map(|c| c.margin_rect().bottom()))
                .fold(item.content_rect.y, f32::max);
            let reserve = (item.style.height.is_auto()).then(|| (item.content_rect.bottom() - used).max(0.0));
            order.push(FlexMember::new(i, n == 0, reserve));
        }
        if !lines.is_empty() {
            gaps.push(FlexGap { item: line[0].0, end: top, size: row_gap });
        }
        lines.push(FlexRow::new((top, height), grid, &order[start..]));
    }
    trim_margin_tails(grid, &mut gaps);
    let mut edges = FlexBreaks::default();
    if let (Some(first), Some(last)) = (lines.first(), lines.last()) {
        edges = FlexBreaks { before: first.edges.before, after: last.edges.after };
    }
    edges.store(grid, gaps, order, lines);
}

/// The margin that ends a line of items goes with the gap after it: both
/// are dropped when a column ends there (CSS Fragmentation 3 §5.2). Gaps
/// that are left with no size are removed.
pub(crate) fn trim_margin_tails(b: &LayoutBox, gaps: &mut Vec<FlexGap>) {
    // Per box in order of its top: the lowest border box so far (its bottom
    // and its margin).
    let mut lowest: Vec<(f32, f32, f32)> = b.children.iter()
        .filter(|c| !gaps.is_empty() && c.flow == Flow::InFlow && !c.clamped)
        .map(|c| (c.rect.y, c.rect.bottom(), c.margin.bottom))
        .collect();
    lowest.sort_by(|a, b| a.0.total_cmp(&b.0));
    for i in 1..lowest.len() {
        let (before, this) = (lowest[i - 1], lowest[i]);
        if before.1.total_cmp(&this.1).then(before.2.total_cmp(&this.2)).is_gt() {
            (lowest[i].1, lowest[i].2) = (before.1, before.2);
        }
    }
    for gap in gaps.iter_mut() {
        let top = b.content_rect.y + gap.end - gap.size;
        let above = lowest.partition_point(|b| b.0 < top - EPS);
        if let Some(&(_, bottom, margin)) = above.checked_sub(1).map(|i| &lowest[i]) {
            if bottom < top - EPS && bottom + margin >= top - EPS {
                gap.size += top - bottom;
            }
        }
    }
    gaps.retain(|g| g.size > EPS);
}

/// Rows of a nested multi-column container or horizontal grid lanes.
/// Each has (top, height) in the enclosing flow. The container either
/// fits at the current position or starts at the next fragmentainer.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct ColRows {
    pub rows: Vec<(f32, f32)>,
    pub break_before: bool,
    /// The space assumed left for the first row. Independent sets
    /// separated by spanners were balanced without that assumption.
    pub room: Option<f32>,
}

/// The fragments of a box broken across columns, with its unfragmented
/// geometry in the flow thread (painting translates it into each column
/// and clips it to the fragment).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ColPieces {
    pub border: Rect,
    pub padding: Rect,
    pub content: Rect,
    pub pieces: Vec<ColPiece>,
}

impl ColPieces {
    /// An outside containing block resolves static alignment after
    /// measuring the absolute child. Map its final start through the
    /// fragments of the flex box that supplied the static rectangle.
    pub(crate) fn static_shift(&self, origin: (f32, f32), y: f32) -> (f32, f32) {
        let start = self.content.y + (y - origin.1);
        let piece = self.pieces.iter().rev().find(|p| p.rect.y - p.dy <= start + EPS).or_else(|| self.pieces.first());
        piece.map_or((0.0, 0.0), |p| (self.content.x + p.dx - origin.0, self.content.y + p.dy - origin.1))
    }

    pub(crate) fn translate(&mut self, dx: f32, dy: f32) {
        self.border = self.border.translate(dx, dy);
        self.padding = self.padding.translate(dx, dy);
        self.content = self.content.translate(dx, dy);
        for p in &mut self.pieces {
            p.rect = p.rect.translate(dx, dy);
        }
    }
}

/// Used column count and width (Multicol 1 §3.4).
pub(crate) fn used_columns(count: Option<u32>, width: Option<f32>, avail: f32, gap: f32) -> (u32, f32) {
    let avail = avail.max(0.0);
    let n = match (width, count) {
        (None, Some(n)) => n.max(1),
        (Some(w), count) => {
            let fit = ((avail + gap) / (w.max(1.0) + gap)).floor().max(1.0);
            let fit = if fit.is_finite() { fit as u32 } else { 1 };
            count.map_or(fit, |c| c.min(fit)).max(1)
        }
        (None, None) => 1,
    };
    let w = ((avail - (n as f32 - 1.0) * gap) / n as f32).max(0.0);
    (n, w)
}

/// The distance between the starts of adjacent columns, in f64 so that
/// fractional widths and gaps add up exactly across many columns.
fn column_step(n: u32, avail: f32, gap: f32) -> f64 {
    let (n, avail, gap) = (f64::from(n), f64::from(avail.max(0.0)), f64::from(gap));
    ((avail - (n - 1.0) * gap) / n).max(0.0) + gap
}

/// The used `column-gap` of a multicol container (`normal` = 1em).
pub(crate) fn used_gap(style: &ComputedStyle, basis: f32) -> f32 {
    if style.column_gap_normal {
        style.font_size
    } else {
        style.column_gap.resolve_or_zero(basis).max(0.0)
    }
}

/// Intrinsic (min, max) content widths of a multicol container from those
/// of its contents (the old CSS Sizing 3 definition browsers follow).
/// `nested_spanner`: the contents hold a spanner below their first level,
/// whose width is not that of a column.
pub(crate) fn intrinsic(style: &ComputedStyle, (mut min, mut max): (f32, f32), nested_spanner: bool) -> (f32, f32) {
    if let Some(w) = style.column_width {
        min = min.min(w);
        max = max.max(w).max(min);
    }
    if let Some(n) = style.column_count {
        let gap = used_gap(style, 0.0);
        let all = |w: f32| w * n as f32 + gap * (n as f32 - 1.0);
        max = all(max);
        // (With the count alone, every column is as wide as the widest
        // piece that cannot be broken.)
        if style.column_width.is_none() && !nested_spanner {
            min = all(min);
        }
    }
    (min, max.max(min))
}

/// A box whose contents the fragmentation descends into (a block
/// container in the same formatting context); other boxes are monolithic.
fn fragmentable(c: &LayoutBox) -> bool {
    c.flow == Flow::InFlow && fragmentable_box(c)
}

/// Can the contents of in-flow box `c` break across the columns of an
/// enclosing multi-column flow?
pub(crate) fn breaks_inside(c: &LayoutBox) -> bool {
    fragmentable_box(c)
}

/// A block container whose contents can break across columns.
fn fragmentable_box(c: &LayoutBox) -> bool {
    can_fragment(c)
        && ((matches!(c.kind, BoxKind::Block | BoxKind::AnonymousBlock)
            && (matches!(c.formatting, Formatting::Block | Formatting::Inline) || c.flex_order().is_some() || stacked_items(c) || sliceable_flex(c)))
            || table_part(c))
}

fn can_fragment(c: &LayoutBox) -> bool {
    // Scroll containers are monolithic. Overflow: clip is not (CSS Overflow 3 §3.1).
    !(c.clips && [c.style.overflow_x, c.style.overflow_y].iter().any(|o| matches!(o, Overflow::Hidden | Overflow::Auto | Overflow::Scroll)))
        && !c.wm_wrapper
        && !c.style.multicol
        // Size containment makes a box monolithic (CSS Contain 2 §3).
        && !c.style.contain_size
}

/// When there is no internal breakpoint that could move an item, each
/// parallel flow can be sliced at the same column boundaries. Its items
/// keep their flex positions, even if they end in different columns.
pub(crate) fn sliceable_flex(c: &LayoutBox) -> bool {
    fn sliceable(item: &LayoutBox, flex_item: bool) -> bool {
        if item.clamped || item.flow == Flow::Absolute {
            return true;
        }
        let s = &item.style;
        item.flow == Flow::InFlow
            // A trailing flex margin can need truncation at a break.
            && (!flex_item || item.margin.bottom <= EPS)
            && matches!(item.kind, BoxKind::Block | BoxKind::AnonymousBlock)
            && matches!(item.formatting, Formatting::Block | Formatting::Inline | Formatting::Flex)
            && can_fragment(item)
            // Trimming a nested gap could change only this branch.
            && !matches!(item.column_groups.as_deref(), Some(ColumnGroups::Flex(flow)) if !flow.gaps.is_empty() || !flow.order.is_empty())
            && item.lines.is_empty()
            && (item.content_rect.h > EPS || item.rect.h <= EPS)
            && !mc::is_forced_break(s.break_before)
            && !mc::is_forced_break(s.break_after)
            && !mc::avoids_column_break(s.break_before)
            && !mc::avoids_column_break(s.break_after)
            && !mc::avoids_column_break(s.break_inside)
            && item.children.iter().all(|child| sliceable(child, item.formatting == Formatting::Flex))
    }

    c.formatting == Formatting::Flex && c.children.iter().all(|item| sliceable(item, true))
}

fn children_within(c: &LayoutBox) -> bool {
    c.flex_order().is_none() && c.children.iter().all(|i| i.flow != Flow::InFlow || i.clamped || i.rect.bottom() <= c.rect.bottom() + EPS)
}

/// What overflows a block of definite or clamped height is a parallel flow: its
/// breaks do not move what follows the box (CSS Fragmentation 3 §4).
fn overflows_height(c: &LayoutBox) -> bool {
    c.formatting == Formatting::Block && (!c.style.height.is_auto() || !c.style.max_height.is_auto()) && !c.clips && !children_within(c)
}

/// A definite flex block size is not enlarged by interior breaks.
/// Content that moves beyond it overflows independently.
fn fixed_flex_box(parent: Formatting, direction: FlexDirection, child: &LayoutBox) -> bool {
    if parent == Formatting::Flex {
        if matches!(direction, FlexDirection::Column | FlexDirection::ColumnReverse) && child.style.flex_basis_content {
            return false;
        }
    } else if child.formatting != Formatting::Flex {
        return false;
    }
    child.style.height.resolve_definite(None).is_some()
}

/// Only the remaining block-size budget of an auto-sized flex
/// container can absorb breaks. The unfragmented size already includes
/// any larger minimum imposed by min-block-size.
fn flex_growth_limit(c: &LayoutBox) -> f32 {
    if c.formatting != Formatting::Flex || c.style.height.resolve_definite(None).is_some() {
        return f32::INFINITY;
    }
    let Some(max) = c.style.max_height.resolve_definite(None) else { return f32::INFINITY };
    let used = if c.style.box_sizing == rabbithole_style::BoxSizing::BorderBox { c.rect.h } else { c.content_rect.h };
    (max - used).max(0.0)
}

/// A flex or grid container whose in-flow items follow each other down
/// the flow in document order (a column flex container, a one-column
/// grid, a row of single-item lines): the items break across columns like
/// block children. Items placed side by side have parallel flows and
/// cannot share the same break decisions.
fn stacked_items(c: &LayoutBox) -> bool {
    matches!(c.formatting, Formatting::Flex | Formatting::Grid)
        // A small aligned item can look stacked with a peer in the
        // same track. Preserve the track as the unit of fragmentation.
        && (c.formatting != Formatting::Grid || c.column_rows().is_none())
        // A nested multicol item must expose its own row breaks.
        && !c.children.iter().any(|i| i.flow == Flow::InFlow && (i.style.column_count.is_some() || i.style.column_width.is_some())
            && (c.formatting != Formatting::Flex || i.column_rows().is_none()))
        && !starts_with_forced_break(c)
        && !ends_with_margin(c)
        && stacked_children(c)
}

/// Does the first in-flow descendant chain of `c` start with a forced
/// break (which would propagate to the container)?
fn starts_with_forced_break(c: &LayoutBox) -> bool {
    let mut cur = c;
    let mut propagated = c.formatting == Formatting::Flex && c.breaks().before == BreakBetween::Force;
    while let Some(first) = child_order(cur).into_iter().map(|i| &cur.children[i]).find(|i| i.flow == Flow::InFlow && !i.clamped) {
        if !propagated && mc::is_forced_break(first.style.break_before) {
            return true;
        }
        propagated = false;
        cur = first;
    }
    false
}

/// Does the last in-flow item end with a bottom margin that sticks out of
/// the container (it would have to be truncated at a break)?
fn ends_with_margin(c: &LayoutBox) -> bool {
    let Some(last) = child_order(c).into_iter().rev().map(|i| &c.children[i]).find(|i| i.flow == Flow::InFlow && !i.clamped) else { return false };
    if last.margin.bottom <= EPS {
        return false;
    }
    if c.formatting != Formatting::Flex {
        return true;
    }
    // A definite container keeps its size and resolved auto margins
    // belong to the alignment area. Otherwise account for the final
    // margin explicitly, as a gap after the last item.
    c.style.height.resolve_definite(None).is_none()
        && !last.style.margin.bottom.is_auto() && trailing_margin(c).is_none()
}

/// A final, enclosed margin contributes to auto height only as far
/// as the column containing the preceding border edge. A flow root
/// keeps the last child's margin from collapsing through its bottom.
fn trailing_margin(c: &LayoutBox) -> Option<(f32, f32)> {
    if !c.style.height.is_auto() {
        return None;
    }
    let bottom = c.content_rect.bottom();
    let mut items = c.children.iter().filter(|i| i.flow == Flow::InFlow && !i.clamped);
    let last = match c.formatting {
        Formatting::Flex if c.flex_order().is_none() => items.max_by(|a, b| a.rect.bottom().total_cmp(&b.rect.bottom()))?,
        Formatting::Block if c.bfc_root && !c.style.multicol && c.style.min_height.is_auto() => items.next_back()?,
        _ => return None,
    };
    (!last.style.margin.bottom.is_auto() && last.margin.bottom > EPS && (last.margin_rect().bottom() - bottom).abs() <= EPS)
        .then_some((last.rect.bottom(), bottom))
}

/// The order in which the children of `b` are met down the flow: document
/// order, except that the in-flow items of a flex or grid container
/// (`order`, `*-reverse`, grid placement) are taken in visual order.
fn child_order(b: &LayoutBox) -> Vec<usize> {
    let mut order: Vec<usize> = (0..b.children.len()).collect();
    if matches!(b.formatting, Formatting::Flex | Formatting::Grid) {
        let slots: Vec<usize> = order.iter().copied().filter(|&i| b.children[i].flow == Flow::InFlow).collect();
        let mut items = slots.clone();
        items.sort_by(|&x, &y| b.children[x].margin_rect().y.total_cmp(&b.children[y].margin_rect().y));
        for (slot, item) in slots.into_iter().zip(items) {
            order[slot] = item;
        }
    }
    order
}

/// Do the in-flow children of `c` follow each other down the flow?
fn stacked_children(c: &LayoutBox) -> bool {
    let mut bottom = f32::NEG_INFINITY;
    for i in child_order(c).into_iter().map(|i| &c.children[i]) {
        if i.flow != Flow::InFlow || i.clamped || crate::table::is_column(i) {
            if i.flow.is_float() {
                return false;
            }
            continue;
        }
        if i.is_inline_level() {
            return false;
        }
        let r = i.margin_rect();
        if r.y < bottom - EPS && !(r.h <= EPS && r.y >= bottom - EPS) {
            return false;
        }
        bottom = bottom.max(r.bottom());
    }
    true
}

/// The parts of a table that break across columns: the wrapper, the
/// table (with separated borders), row groups, rows of one cell, and cells.
/// Rows of several cells hold parallel flows and stay whole.
fn table_part(c: &LayoutBox) -> bool {
    use crate::table::is_row_group;
    match c.kind {
        BoxKind::Block if c.formatting == Formatting::TableWrapper || is_row_group(c) => stacked_children(c),
        // (Collapsed border edges follow their cells; column backgrounds
        // and projected borders do not break yet.)
        BoxKind::Table => matches!(c.table_paint.as_deref(), None | Some(crate::tree::TablePaint::CollapsedBorders { projected: None, .. })) && stacked_children(c),
        BoxKind::TableRow if c.flex_order().is_some() => true,
        BoxKind::TableRow => {
            let mut cells = c.children.iter().filter(|i| i.flow == Flow::InFlow && i.kind == BoxKind::TableCell);
            match (cells.next(), cells.next()) {
                (Some(cell), None) => cell.rect.bottom() <= c.rect.bottom() + EPS && stacked_children(c),
                _ => false,
            }
        }
        BoxKind::TableCell => matches!(c.formatting, Formatting::Block | Formatting::Inline),
        _ => false,
    }
}

/// Only the precedence relevant to a column break. A forced break
/// always wins over a request to avoid the same breakpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum BreakBetween {
    #[default]
    Auto,
    Avoid,
    Force,
}

impl BreakBetween {
    fn of(value: u8) -> Self {
        if mc::is_forced_break(value) {
            Self::Force
        } else if mc::avoids_column_break(value) {
            Self::Avoid
        } else {
            Self::Auto
        }
    }
}

/// A gap in block progression, including distributed space. The end
/// is relative to the flex content box so translations preserve it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FlexGap {
    pub item: usize,
    pub end: f32,
    pub size: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FlexBreaks {
    before: BreakBetween,
    after: BreakBetween,
}

impl FlexBreaks {
    /// An item's first/last in-flow descendant can carry a break up
    /// through a chain of block containers. Nested flex containers have
    /// already recorded the contributions from their own lines.
    pub(crate) fn include(&mut self, item: &LayoutBox, start: bool) {
        let edge = if start { &mut self.before } else { &mut self.after };
        let mut c = item;
        while !c.clamped && *edge != BreakBetween::Force {
            let breaks = c.breaks();
            *edge = (*edge).max(if start { breaks.before } else { breaks.after });
            if c.formatting != Formatting::Block || !can_fragment(c) {
                break;
            }
            let mut children = c.children.iter().filter(|i| i.flow == Flow::InFlow && !i.clamped);
            let Some(child) = (if start { children.next() } else { children.next_back() }) else { break };
            c = child;
        }
    }

    pub(crate) fn store(self, b: &mut LayoutBox, mut gaps: Vec<FlexGap>, columns: Vec<FlexMember>, rows: Vec<FlexRow>) {
        gaps.sort_unstable_by_key(|g| g.item);
        b.column_groups = (self != Self::default() || !gaps.is_empty() || !columns.is_empty())
            .then(|| Box::new(ColumnGroups::Flex(FlexFlow { edges: self, gaps: gaps.into_boxed_slice(), order: columns.into_boxed_slice(), rows: rows.into_boxed_slice() })));
    }
}

const NONE: u32 = u32::MAX;

#[derive(Debug, Clone, Copy)]
struct LineInfo {
    idx: u32,
    count: u32,
    orphans: u16,
    widows: u16,
}

impl LineInfo {
    /// Would a break before this line leave fewer lines than `orphans`
    /// before it or `widows` after it (CSS Fragmentation 3 §3.3)?
    fn breaks_the_block_badly(self) -> bool {
        self.idx > 0 && (self.idx < u32::from(self.orphans) || self.count - self.idx < u32::from(self.widows))
    }
}

#[derive(Debug, Clone, Copy)]
enum Ev {
    /// A fragmentable block container begins (its border edge).
    Start { top: f32, h: f32, edge: bool, forced: bool, avoid_before: bool, avoid_inside: bool, keep: f32, prev: u32, mt: f32, solid: bool },
    /// A container ends: its border edge, whether it has a block-end
    /// border or padding, and its last child's event.
    End { bottom: f32, edge: bool, last: u32, fixed: u32, compact: bool, max_growth: f32 },
    /// An unbreakable piece (line box, monolithic box, float).
    Leaf { top: f32, bottom: f32, forced: bool, avoid_before: bool, prev: u32, mt: f32, line: Option<LineInfo> },
    /// Restore the common origin of a group of parallel flows.
    Resume { start: usize, previous: u32, reserve: Option<f32>, below: f32, later_column: bool },
    /// End of a row: the greatest displacement of its parallel items.
    Join { last: u32 },
    /// A flex gap, truncated at the first fragmentainer boundary.
    Gap { top: f32, bottom: f32 },
    /// A spanner (`column-span: all`): ends a column set. `h` is its height
    /// laid out across the container, `delta` how much taller that is than
    /// in the flow.
    Span { top: f32, h: f32, mt: f32, mb: f32, delta: f32 },
}

impl Ev {
    fn top(&self) -> Option<f32> {
        match *self {
            Ev::Start { top, .. } | Ev::Leaf { top, .. } | Ev::Span { top, .. } => Some(top),
            Ev::End { .. } | Ev::Gap { .. } | Ev::Resume { .. } | Ev::Join { .. } => None,
        }
    }
}

/// Does `c` start a context in which descendants are not spanners of the
/// enclosing flow (a new formatting context, or a containing block for
/// fixed-position descendants)?
fn spanner_barrier(c: &LayoutBox) -> bool {
    c.bfc_root || c.style.establishes_fixed_containing_block() || c.style.contain_paint || c.style.contain_layout
}

/// Is `c` a spanner of the multicol flow it is in (Multicol 1 §6.1)?
pub(crate) fn is_spanner(c: &LayoutBox) -> bool {
    c.style.column_span_all && c.flow == Flow::InFlow && !c.is_inline_level() && c.kind != BoxKind::Text
}

/// The order in which an inline container's lines and floats are met.
fn inline_order(b: &LayoutBox) -> Vec<(f32, bool, usize)> {
    let mut v: Vec<(f32, bool, usize)> = b.lines.iter().enumerate().map(|(i, l)| (l.rect.y, true, i)).collect();
    for (i, c) in b.children.iter().enumerate() {
        if c.flow.is_float() && !c.clamped {
            v.push((c.margin_rect().y, false, i));
        }
    }
    if v.iter().any(|e| !e.1) {
        // Floats sit at the top of the line they were met on.
        v.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    }
    v
}

#[derive(Default)]
struct Collector {
    evs: Vec<Ev>,
    /// Whether each event is inside a box that clips its overflow.
    clipped: Vec<bool>,
    clip_depth: u32,
    /// Inside a nested formatting context (no spanners there).
    nested: u32,
    /// Height changes of the spanners, in tree order.
    deltas: std::collections::VecDeque<f32>,
    /// Boxes with cloned decorations, in tree order.
    clones: Vec<Cloned>,
    /// The events of the blocks only margins separate from their
    /// previous sibling, in order.
    margins: Vec<usize>,
}

impl Collector {
    fn push(&mut self, e: Ev) {
        self.evs.push(e);
        self.clipped.push(self.clip_depth > 0);
    }

    fn inline(&mut self, b: &LayoutBox) {
        let count = b.lines.len() as u32;
        let mut idx = 0;
        for (_, line, i) in inline_order(b) {
            if line {
                let r = b.lines[i].rect;
                self.push(Ev::Leaf {
                    top: r.y,
                    bottom: r.bottom(),
                    forced: false,
                    avoid_before: false,
                    prev: NONE,
                    mt: 0.0,
                    line: Some(LineInfo { idx, count, orphans: b.style.orphans, widows: b.style.widows }),
                });
                idx += 1;
            } else {
                self.float(&b.children[i], NONE);
            }
        }
    }

    /// A fragmentable container: its start, contents and end. Breaks
    /// fall between its children only (not inside its borders and
    /// padding, CSS Fragmentation 3 §4.4).
    fn container(&mut self, c: &LayoutBox, forced: bool, avoid_before: bool, prev: u32, fixed: bool) {
        let s = &c.style;
        let edge = s.border_width.top > 0.0 || c.content_rect.y > c.rect.y + 0.01;
        let at = self.evs.len();
        self.push(Ev::Start {
            top: c.rect.y,
            h: c.rect.h,
            edge,
            forced,
            avoid_before,
            avoid_inside: mc::avoids_column_break(s.break_inside),
            // (There is no breakpoint inside the start border; there is
            // inside the padding, as in browsers.)
            keep: s.border_width.top,
            prev,
            mt: c.margin.top,
            solid: false,
        });
        // (A definite border-box height includes the repeated
        // decorations, so nothing grows.)
        if s.box_decoration_clone && (s.height.is_auto() || s.box_sizing != rabbithole_style::BoxSizing::BorderBox) {
            let (top, bottom) = (c.content_rect.y - c.rect.y, c.rect.bottom() - c.content_rect.bottom());
            if top > EPS || bottom > EPS {
                let end = if s.height.is_auto() { f32::INFINITY } else { c.content_rect.bottom() };
                self.clones.push(Cloned { at, top: top.max(0.0), bottom: bottom.max(0.0), end });
            }
        }
        let barrier = spanner_barrier(c) as u32;
        self.nested += barrier;
        // (Only what clips in the block axis hides what overflows there.)
        let clips = u32::from(c.overflow_clip_axes().1);
        self.clip_depth += clips;
        self.contents(c);
        self.clip_depth -= clips;
        self.nested -= barrier;
        let empty = self.evs.len() == at + 1;
        if empty && c.content_rect.h <= 0.01 {
            // Only borders and padding: unbreakable.
            if let Ev::Start { solid, .. } = &mut self.evs[at] {
                *solid = true;
            }
        }
        // The last unbreakable piece inside (the block-end padding goes
        // with it).
        let last = (at + 1..self.evs.len())
            .rev()
            .find(|&j| matches!(self.evs[j], Ev::Leaf { .. } | Ev::Start { solid: true, .. } | Ev::Start { avoid_inside: true, .. }))
            .map_or(NONE, |j| j as u32);
        let bottom_edge = s.border_width.bottom > 0.0 || c.rect.bottom() > c.content_rect.bottom() + 0.01;
        let compact = fixed && c.formatting == Formatting::Flex && !c.clips && children_within(c);
        let fixed = if fixed { at as u32 } else { NONE };
        self.push(Ev::End { bottom: c.rect.bottom(), edge: bottom_edge, last, fixed, compact, max_growth: flex_growth_limit(c) });
    }

    /// Each row of columns or grid lane is an unbreakable piece.
    fn rows(&mut self, c: &LayoutBox, rows: &[(f32, f32)], forced: bool, avoid_before: bool, prev: u32) {
        let s = &c.style;
        self.push(Ev::Start {
            top: c.rect.y,
            h: c.rect.h,
            edge: s.border_width.top > 0.0 || c.content_rect.y > c.rect.y + 0.01,
            forced,
            avoid_before,
            avoid_inside: false,
            keep: 0.0,
            prev,
            mt: c.margin.top,
            solid: false,
        });
        let mut last = NONE;
        for &(top, h) in rows {
            last = self.evs.len() as u32;
            self.push(Ev::Leaf { top, bottom: top + h, forced: false, avoid_before: false, prev: NONE, mt: 0.0, line: None });
        }
        let bottom_edge = s.border_width.bottom > 0.0 || c.rect.bottom() > c.content_rect.bottom() + 0.01;
        self.push(Ev::End { bottom: c.rect.bottom(), edge: bottom_edge, last, fixed: NONE, compact: false, max_growth: f32::INFINITY });
    }

    /// A float: fragmented like a block when it is a block container.
    fn float(&mut self, c: &LayoutBox, prev: u32) {
        if fragmentable_box(c) {
            self.container(c, false, false, prev, false);
        } else {
            let r = c.margin_rect();
            self.push(Ev::Leaf { top: r.y, bottom: r.bottom(), forced: false, avoid_before: false, prev, mt: 0.0, line: None });
        }
    }

    fn contents(&mut self, b: &LayoutBox) {
        match b.formatting {
            Formatting::Inline => self.inline(b),
            _ => self.block(b),
        }
    }

    fn end_row(&mut self, (bottom, last): (f32, u32)) {
        self.push(Ev::Join { last });
        self.push(Ev::End { bottom, edge: false, last: NONE, fixed: NONE, compact: false, max_growth: f32::INFINITY });
    }

    fn block(&mut self, b: &LayoutBox) {
        let mut prev = NONE;
        let mut previous = BreakBetween::Auto;
        let start = self.evs.len().saturating_sub(1);
        let mut rows = b.flex_rows().iter();
        let mut current = None;
        let mut started = false;
        // The border box end and bottom margin of the previous block.
        let mut above: Option<(f32, f32)> = None;
        for FlexMember { item: i, first: new_line, reserve, stretch } in b.break_order() {
            let later_column = new_line && b.flex_rows().is_empty() && started;
            if new_line {
                started = true;
                if let Some(row) = current.take() {
                    self.end_row(row);
                }
                if b.flex_rows().is_empty() {
                    self.push(Ev::Resume { start, previous: NONE, reserve: None, below: 0.0, later_column });
                    prev = NONE;
                    previous = BreakBetween::Auto;
                }
            }
            if let Some((top, bottom)) = b.flex_gap_before(i) {
                self.push(Ev::Gap { top, bottom });
            }
            if new_line {
                if let Some(row) = rows.next() {
                    let before = if prev == NONE { BreakBetween::Auto } else { previous.max(row.edges.before) };
                    let at = self.evs.len() as u32;
                    let top = b.content_rect.y + row.top;
                    self.push(Ev::Start {
                        top,
                        h: row.height,
                        edge: false,
                        forced: before == BreakBetween::Force,
                        avoid_before: before == BreakBetween::Avoid,
                        avoid_inside: false,
                        keep: row.keep,
                        prev,
                        mt: 0.0,
                        solid: false,
                    });
                    current = Some((top + row.height, NONE));
                    prev = at;
                    previous = row.edges.after;
                }
            }
            let c = &b.children[i];
            if let Some((bottom, last)) = &mut current {
                let previous = *last;
                *last = self.evs.len() as u32;
                let below = if stretch { 0.0 } else { (*bottom - c.margin_rect().bottom()).max(0.0) };
                self.push(Ev::Resume { start: prev as usize, previous, reserve: stretch.then_some(reserve), below, later_column: false });
            }
            if c.clamped || crate::table::is_column(c) {
                continue;
            }
            match c.flow {
                Flow::Absolute => {}
                Flow::FloatLeft | Flow::FloatRight => {
                    // A float a margin parts from the box above: that
                    // margin goes when a column ends in it, too.
                    let after_margin = b.formatting == Formatting::Block && c.margin.top <= EPS
                        && above.is_some_and(|(bottom, margin)| c.rect.y - bottom > EPS && c.rect.y - bottom <= margin + EPS);
                    if after_margin {
                        self.margins.push(self.evs.len());
                    }
                    self.float(c, if after_margin { prev } else { NONE });
                }
                Flow::InFlow if is_spanner(c) && self.nested == 0 => {
                    let delta = self.deltas.pop_front().unwrap_or(0.0);
                    self.push(Ev::Span { top: c.rect.y, h: c.rect.h, mt: c.margin.top, mb: c.margin.bottom, delta });
                    prev = NONE;
                    previous = BreakBetween::Auto;
                }
                Flow::InFlow => {
                    let breaks = if current.is_none() && b.formatting == Formatting::Flex {
                        // A single item can occupy a whole row or be
                        // stacked in a column. Propagate its inner
                        // edges just as for a shared flex row.
                        let mut edges = FlexBreaks::default();
                        edges.include(c, true);
                        edges.include(c, false);
                        edges
                    } else {
                        c.breaks()
                    };
                    // A leading break on a flex item was already
                    // considered at its container's outer edge.
                    let before = if current.is_some() || (prev == NONE && b.formatting == Formatting::Flex && !later_column) {
                        BreakBetween::Auto
                    } else {
                        previous.max(breaks.before)
                    };
                    let forced = before == BreakBetween::Force;
                    let avoid_before = before == BreakBetween::Avoid;
                    let here = self.evs.len() as u32;
                    // (Margins of stacked flex and grid items do not
                    // collapse: they add up, with the gap between them.)
                    if current.is_none() && matches!(b.formatting, Formatting::Block | Formatting::Flex | Formatting::Grid) {
                        let gap = above.map_or(0.0, |(bottom, _)| c.rect.y - bottom);
                        if gap > EPS && above.is_some_and(|(_, margin)| {
                            if b.formatting == Formatting::Block {
                                gap <= margin.max(c.margin.top) + EPS
                            } else {
                                // (The start margin of a flex or grid item
                                // is kept after a break.)
                                margin > EPS && c.margin.top <= EPS
                                    && gap <= margin + b.flex_gap_before(i).map_or(0.0, |(top, bottom)| bottom - top) + EPS
                            }
                        }) {
                            self.margins.push(here as usize);
                        }
                        above = Some((c.rect.bottom(), c.margin.bottom));
                    }
                    if fragmentable(c) {
                        let fixed = fixed_flex_box(b.formatting, b.style.flex_direction, c) || overflows_height(c);
                        self.container(c, forced, avoid_before, prev, fixed);
                    } else if let Some(rows) = c.column_rows() {
                        self.rows(c, &rows.rows, forced || rows.break_before, avoid_before, prev);
                    } else {
                        self.push(Ev::Leaf { top: c.rect.y, bottom: c.rect.bottom(), forced, avoid_before, prev, mt: c.margin.top, line: None });
                    }
                    if current.is_none() {
                        prev = here;
                        previous = breaks.after;
                    }
                }
            }
        }
        if let Some(row) = current {
            self.end_row(row);
        } else if b.flex_order().is_some() {
            self.push(Ev::Resume { start, previous: NONE, reserve: None, below: 0.0, later_column: false });
        }
        if let Some((top, bottom)) = trailing_margin(b) {
            self.push(Ev::Gap { top, bottom });
        }
    }
}

/// What an event's `box-decoration-break: clone` ancestors repeat at
/// the two ends of every column (CSS Fragmentation 3 §5.4), and what the
/// box starting or ending at the event repeats itself.
#[derive(Debug, Clone, Copy, Default)]
struct Inset {
    top: f32,
    bottom: f32,
    own_top: f32,
    own_bottom: f32,
    /// Where the content of a cloning box of definite height ends: no
    /// decorations repeat for what overflows past it.
    end: f32,
}

/// A box with cloned decorations, by its start event.
#[derive(Debug, Clone, Copy)]
struct Cloned {
    at: usize,
    top: f32,
    bottom: f32,
    end: f32,
}

/// Per-event facts about the flow besides the events themselves.
struct Marks {
    /// Whether each event is inside a box that clips its overflow.
    clipped: Vec<bool>,
    /// Empty when nothing in the flow clones its decorations.
    insets: Vec<Inset>,
    /// See [`Collector::margins`].
    margins: Vec<usize>,
    /// (top, bottom) of the positioned boxes whose containing block is
    /// inside the flow: balanced columns are tall enough for them.
    positioned: Vec<(f32, f32)>,
}

/// Sum the decorations of the cloning boxes (start event, top, bottom)
/// around each event.
fn clone_insets(evs: &[Ev], clones: &[Cloned]) -> Vec<Inset> {
    if clones.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(evs.len());
    let (mut top, mut bottom) = (0.0f32, 0.0f32);
    // (Own top and bottom, and the content end around.)
    let mut open: Vec<(f32, f32, f32)> = Vec::new();
    let mut next = clones.iter().peekable();
    for (j, e) in evs.iter().enumerate() {
        let end = open.last().map_or(f32::INFINITY, |o| o.2);
        let mut inset = Inset { top, bottom, own_top: 0.0, own_bottom: 0.0, end };
        match e {
            Ev::Start { .. } => {
                let own = next.next_if(|c| c.at == j).map_or((0.0, 0.0, f32::INFINITY), |c| (c.top, c.bottom, c.end));
                (inset.own_top, inset.own_bottom) = (own.0, own.1);
                open.push((own.0, own.1, end.min(own.2)));
                top += own.0;
                bottom += own.1;
            }
            Ev::End { .. } => {
                let own = open.pop().unwrap_or_default();
                top -= own.0;
                bottom -= own.1;
                inset = Inset { top, bottom, own_top: own.0, own_bottom: own.1, end };
            }
            _ => {}
        }
        out.push(inset);
    }
    out
}

/// Where the pieces of a column set go for one column height.
struct Plan {
    /// Strut before each event (moves it and what follows down the flow).
    struts: Vec<f32>,
    /// Columns holding content.
    used: usize,
    /// Smallest column height increase that would avoid a break that was
    /// taken (balancing), `INFINITY` when none would.
    shortfall: f32,
    /// The flow offset after the set.
    off: f32,
    /// A break was taken where `break-*: avoid` asked for none.
    violated: bool,
    /// A break left fewer lines than `orphans` / `widows` asked for.
    orphaned: bool,
    /// A column ends between two such lines: taller ones avoid it.
    stretch: bool,
    /// Containers kept whole in their column (`break-inside: avoid` that
    /// fits), by event index.
    locked: Vec<bool>,
}

/// The columns of a column set: flow position `y0` (strip coordinates
/// plus struts) starts the first column; a flow position `t` in column `k`
/// is at `t - lift - k * colh` in the document.
#[derive(Debug, Clone, Copy)]
struct Geometry {
    y0: f32,
    colh: f32,
    lift: f32,
    /// Horizontal distance between adjacent columns (f64: column `k`
    /// is placed at `k * step` without accumulating rounding errors).
    step: f64,
    /// Columns per row (`column-wrap`; `usize::MAX` without wrapping) and
    /// the gap between rows.
    per_row: usize,
    row_gap: f32,
    /// The height of the columns of the first row when it differs (a
    /// multicol broken by an enclosing one starts in the space left in
    /// the enclosing fragmentainer).
    first: Option<f32>,
}

impl Geometry {
    /// A negative start margin can paint above the fragment it
    /// belongs to, at the start of the set or after a forced break.
    fn negative_origin(&self, t: f32, mt: f32, forced: bool) -> Option<usize> {
        if mt >= -EPS {
            return None;
        }
        let edge = t - mt;
        ((forced || (edge - self.y0).abs() <= EPS) && at_column_top(self, edge)).then(|| self.col(edge))
    }

    fn column_at(&self, t: f32, minimum: Option<(f32, usize)>) -> usize {
        let k = self.col(t);
        minimum.filter(|m| m.0 == self.y0).map_or(k, |m| k.max(m.1))
    }

    fn col(&self, t: f32) -> usize {
        let rel = t - self.y0;
        if let Some(h0) = self.first {
            let k = (rel / h0 + 1e-4).floor();
            if k < self.per_row as f32 {
                return if k > 0.0 { k as usize } else { 0 };
            }
            let k = ((rel - self.per_row as f32 * h0) / self.colh + 1e-4).floor();
            return self.per_row + if k > 0.0 { k as usize } else { 0 };
        }
        let k = (rel / self.colh + 1e-4).floor();
        if k > 0.0 {
            k as usize
        } else {
            0
        }
    }
    /// A block end on a column boundary belongs to the preceding
    /// column. Subtracting a fixed epsilon before `col` is insufficient
    /// for tall columns, where its relative rounding tolerance is larger.
    fn end_column(&self, t: f32) -> usize {
        let k = self.col(t);
        if k != 0 && t <= self.start(k) + EPS { k - 1 } else { k }
    }
    /// The height of column `k`.
    fn height(&self, k: usize) -> f32 {
        match self.first {
            Some(h0) if k < self.per_row => h0,
            _ => self.colh,
        }
    }
    fn start(&self, k: usize) -> f32 {
        match self.first {
            Some(h0) if k < self.per_row => self.y0 + k as f32 * h0,
            Some(h0) => self.y0 + self.per_row as f32 * h0 + (k - self.per_row) as f32 * self.colh,
            None => self.y0 + k as f32 * self.colh,
        }
    }
    fn end(&self, k: usize) -> f32 {
        self.start(k + 1)
    }
    /// Vertical translation from the flow into column `k`.
    fn dy(&self, k: usize) -> f32 {
        let row = k / self.per_row;
        if let Some(h0) = self.first {
            let phys = self.y0 - self.lift;
            let top = if row == 0 { phys } else { phys + h0 + self.row_gap + (row - 1) as f32 * (self.colh + self.row_gap) };
            return top - self.start(k);
        }
        let row = row as f32;
        -self.lift - k as f32 * self.colh + row * (self.colh + self.row_gap)
    }
    /// Horizontal translation from the flow into column `k`.
    fn dx(&self, k: usize) -> f32 {
        ((k % self.per_row) as f64 * self.step) as f32
    }
}

const EPS: f32 = 0.01;

/// Paginate events `a..b` (one column set) starting at flow offset `off0`.
fn paginate(evs: &[Ev], marks: &Marks, a: usize, b: usize, g: &Geometry, off0: f32) -> Plan {
    let n = evs.len();
    let mut struts = vec![0.0f32; n + 1];
    // (origin event, strut index, amount)
    let mut pushes: Vec<(usize, usize, f32)> = Vec::new();
    let mut offsets = vec![0.0f32; n + 1];
    let mut placed_at = vec![false; n + 1];
    // Only forced negative margins need this. A descendant painted
    // above the fragment starts in that fragment all the same.
    let mut minimum = Vec::<usize>::new();
    let mut pos = vec![f32::NAN; n];
    let mut off = off0;
    let mut placed = false;
    let mut force_at = usize::MAX;
    let mut shortfall = f32::INFINITY;
    let mut budget = 4 * (b - a) + 64;
    let mut used = 0usize;
    let mut violated = false;
    let mut orphaned = false;
    let mut stretch = false;
    let mut locked = vec![false; n];
    // Matching container boundary, or the parent of a leaf.
    let mut ends = vec![usize::MAX; n];
    {
        let mut stack = Vec::new();
        for (j, e) in evs.iter().enumerate().take(b).skip(a) {
            match e {
                Ev::Start { .. } => stack.push(j),
                Ev::Leaf { .. } => ends[j] = stack.last().copied().unwrap_or(usize::MAX),
                Ev::End { .. } => {
                    if let Some(s) = stack.pop() {
                        ends[s] = j;
                        ends[j] = s;
                    }
                }
                _ => {}
            }
        }
    }
    // Cloned decorations take room at both ends of every column (unless
    // they would leave none for content).
    let reserve = |j: usize, own: bool| {
        let r = marks.insets.get(j).copied().unwrap_or_default();
        let (top, bottom) = if own { (r.top + r.own_top, r.bottom + r.own_bottom) } else { (r.top, r.bottom) };
        if top + bottom + 1.0 < g.colh { (top, bottom) } else { (0.0, 0.0) }
    };
    // The furthest flow position that content has reached.
    let mut filled = f32::MIN;
    // How much repeating cloned decorations has added so far, and before
    // each box started. A box of fixed size grows by that too.
    let mut repeated = 0.0f32;
    let mut repeated_at = if marks.insets.is_empty() { Vec::new() } else { vec![0.0f32; n] };
    let grown = |at: usize, repeated: f32, before: &[f32]| before.get(at).map_or(0.0, |b| repeated - b);
    let mut i = a;
    // Push event `i` (at flow position `t`) so that it starts at `target`;
    // the strut goes before the outermost container starting right there
    // without a border or padding of its own.
    let push = |i: usize, t: f32, target: f32, off: &mut f32, struts: &mut Vec<f32>, pushes: &mut Vec<(usize, usize, f32)>, pos: &mut Vec<f32>| {
        // (The first child of a container goes with the container's start
        // unless that starts a column.)
        let top = evs[i].top().unwrap_or(t);
        let mut at = i;
        while at > a {
            match evs[at - 1] {
                Ev::Start { top: st, .. } if g.col(st + (t - top)) == g.col(t) && !at_column_top(g, st + (t - top)) => at -= 1,
                _ => break,
            }
        }
        let start = evs[at].top().map_or(t, |st| st + (t - top));
        let amount = target + reserve(at, false).0 - start;
        if amount <= 0.0 {
            return false;
        }
        struts[at] += amount;
        pushes.push((i, at, amount));
        *off += amount;
        for p in &mut pos[at..i] {
            *p += amount;
        }
        // (A first child leaving its container's start behind breaks
        // inside the container's padding.)
        at == i && i > a && matches!(evs[i - 1], Ev::Start { edge: true, .. })
    };
    // A shorter, non-stretched member may move down within its
    // own row. Only the excess beyond the row end grows the row.
    let row_end = |member: u32, off: f32, pos: &[f32]| {
        let at = member as usize;
        let space = match evs[at] {
            Ev::Resume { below, .. } => below,
            _ => 0.0,
        };
        (off - space).max(pos[at])
    };
    // The margin between a box and its previous sibling that a column
    // ends in is truncated (CSS Fragmentation 3 §5.2): how far the box
    // at flow position `t` moves back to the start of the next column.
    let truncated = |i: usize, prev: u32, t: f32, off: f32| -> Option<f32> {
        if prev == NONE || !marks.insets.is_empty() || marks.margins.binary_search(&i).is_err() {
            return None;
        }
        let prev = prev as usize;
        let bottom = match evs[prev] {
            Ev::Leaf { bottom, .. } => bottom,
            Ev::Start { .. } => match evs.get(ends[prev]) {
                Some(&Ev::End { bottom, .. }) => bottom,
                _ => return None,
            },
            _ => return None,
        };
        let bottom = bottom + off;
        if bottom <= g.y0 + EPS {
            return None;
        }
        let edge = g.end(g.end_column(bottom));
        (bottom <= edge + EPS && t > edge + EPS).then_some(edge - t)
    };
    while i < b {
        if budget == 0 {
            break;
        }
        budget -= 1;
        offsets[i] = off;
        placed_at[i] = placed;
        let floor = minimum.get(i).copied().unwrap_or(0);
        let (rt, rb) = reserve(i, false);
        // Room runs out inside a box with cloned decorations, between
        // or after its content: repeat them across the column end.
        if let Ev::End { bottom, .. } = evs[i] {
            let own = marks.insets.get(i).map_or(0.0, |r| r.own_bottom);
            let (top, low) = reserve(i, true);
            let start = ends[i];
            if top + low > 0.0 && start < i && !locked[start] && pos[start].is_finite() {
                let mut k = g.col(pos[start]).max(g.end_column(filled)).max(floor);
                let content = (bottom - own).min(marks.insets.get(i).map_or(f32::INFINITY, |r| r.end));
                let mut rounds = 0;
                while content + off > g.end(k) - low + EPS && rounds < 512 {
                    shortfall = shortfall.min(content + off - (g.end(k) - low));
                    struts[i] += top + low;
                    pushes.push((i, i, top + low));
                    off += top + low;
                    repeated += top + low;
                    k += 1;
                    rounds += 1;
                }
                offsets[i] = off;
            }
        }
        // A natural boundary, without any overflow, can also separate
        // siblings that requested to stay together. If moving the
        // predecessor costs an extra column, balancing can instead
        // grow the column by the amount needed to fit the next box.
        let avoid = match evs[i] {
            Ev::Start { top, h, forced: false, avoid_before: true, prev, .. } => Some((top, h, prev)),
            Ev::Leaf { top, bottom, forced: false, avoid_before: true, prev, .. } => Some((top, bottom - top, prev)),
            _ => None,
        };
        if let Some((top, h, prev)) = avoid.filter(|_| force_at == usize::MAX) {
            let t = top + off;
            if h > EPS && at_column_start(g, t) {
                if let Some(j) = previous_boundary(evs, &pos, &ends, g, a, prev, t) {
                    shortfall = shortfall.min(h);
                    backtrack(j, &mut i, &mut off, &offsets, &mut placed, &placed_at, &mut struts, &mut pushes, &mut force_at, &mut pos);
                    continue;
                }
            }
        }
        if let (Some(before), Ev::Start { .. }) = (repeated_at.get_mut(i), evs[i]) {
            *before = repeated;
        }
        match evs[i] {
            Ev::Span { .. } => {}
            Ev::Join { last } => {
                let amount = row_end(last, off, &pos) - off;
                if amount.abs() > EPS {
                    struts[i] += amount;
                    pushes.push((i, i, amount));
                    off += amount;
                }
                // Match every stretched item to the new row end,
                // cancelling the extra strut before its next peer.
                let (mut current, mut next) = (last, i);
                while current != NONE && (current as usize) >= a {
                    let at = current as usize;
                    let Ev::Resume { previous, reserve, .. } = evs[at] else { break };
                    if reserve.is_some() && next > at + 1 && matches!(evs[next - 1], Ev::End { .. }) {
                        let amount = off - offsets[next];
                        if amount > EPS {
                            struts[next - 1] += amount;
                            struts[next] -= amount;
                            pushes.push((i, next - 1, amount));
                            pushes.push((i, next, -amount));
                        }
                    }
                    next = at;
                    current = previous;
                }
            }
            Ev::Resume { start, previous, later_column, .. } => {
                pos[i] = if previous == NONE { off } else { row_end(previous, off, &pos) };
                // A break in one flex item cannot move its peers or
                // grow the definite block size of their container.
                let base = match evs[start] {
                    Ev::Start { top, .. } if pos[start].is_finite() => pos[start] - top,
                    _ => off0,
                };
                let amount = base - off;
                if amount != 0.0 {
                    struts[i] += amount;
                    pushes.push((i, i, amount));
                    off = base;
                }
                // A wrapped flex column has its own preceding line.
                // Honor its leading break once it has consumed space.
                placed = later_column;
            }
            Ev::Gap { top, bottom } => {
                // A gutter belongs to the preceding fragment. If it
                // reaches the end of the column, discard the remainder
                // before considering any break on the following item.
                let end = g.end(g.end_column(top + off));
                let amount = end - (bottom + off);
                if amount < -EPS {
                    struts[i] += amount;
                    pushes.push((i, i, amount));
                    off += amount;
                }
            }
            // Monolithic children taller than a column consume only
            // that column in the flow thread. Their overflow is covered
            // by the fragment of the parent that holds each one.
            Ev::End { fixed, compact, .. } if fixed != NONE => {
                let j = fixed as usize;
                if let Ev::Start { top, .. } = evs[j] {
                    let mut base = pos[j] - top + grown(j, repeated, &repeated_at);
                    if compact {
                        for &(origin, _, amount) in pushes.iter().rev().take_while(|p| p.0 > j) {
                            if amount < 0.0 && ends[origin] == j && matches!(evs[origin], Ev::Leaf { .. }) {
                                base += amount;
                            }
                        }
                    }
                    let amount = base - off;
                    if amount.is_finite() && amount.abs() > EPS {
                        struts[i] += amount;
                        pushes.push((i, i, amount));
                        off += amount;
                    }
                }
            }
            // (A cloned block-end border is repeated, not carried along
            // with the last child.)
            Ev::End { bottom, edge: true, last, .. } if last != NONE && force_at == usize::MAX
                && marks.insets.get(i).is_none_or(|r| r.own_bottom <= 0.0) => {
                // The block-end border and padding go with the last child.
                let bt = bottom + off + rb;
                let j = last as usize;
                let tj = pos[j];
                if tj.is_finite() {
                    let k = g.col(tj);
                    if bt > g.end(k) + EPS && tj <= g.start(k) + EPS {
                        // (It cannot move: the break falls in the padding.)
                        violated = true;
                        shortfall = shortfall.min(bt - g.end(k));
                    } else if bt > g.end(k) + EPS {
                        shortfall = shortfall.min(bt - g.end(k));
                        backtrack(j, &mut i, &mut off, &offsets, &mut placed, &placed_at, &mut struts, &mut pushes, &mut force_at, &mut pos);
                        continue;
                    }
                }
            }
            Ev::End { .. } => {}
            Ev::Start { top, h, edge, forced, avoid_before, avoid_inside, keep, prev, mt, solid } => {
                if let Some(back) = truncated(i, prev, top + off, off).filter(|_| !forced && force_at != i) {
                    struts[i] += back;
                    pushes.push((i, i, back));
                    off += back;
                }
                let t = top + off;
                let k = g.col(t).max(floor);
                let avoid_inside = avoid_inside || solid;
                let own = marks.insets.get(i).map_or(0.0, |r| r.own_top + r.own_bottom);
                let need = if avoid_inside { h } else { keep.max(own) };
                // (No room is left between the cloned decorations.)
                let no_room = rt + rb > 0.0 && t > g.end(k) - rb - EPS && t > g.start(k) + rt + EPS;
                if force_at == i || (forced && placed) {
                    if t > g.y0 + EPS || (forced && mt < 0.0 && t - mt >= g.y0 - EPS) {
                        let target = forced_target(g, t, mt, force_at == i, prev, evs, &pos);
                        let glue = push(i, t, target, &mut off, &mut struts, &mut pushes, &mut pos);
                        violated |= glue && force_at == i;
                    }
                } else if no_room {
                    let _ = push(i, t, g.end(k), &mut off, &mut struts, &mut pushes, &mut pos);
                } else if need > EPS && skip_short_row(g, t, need) {
                    let _ = push(i, t, g.start(g.per_row), &mut off, &mut struts, &mut pushes, &mut pos);
                } else if need > EPS && t + need > g.end(k) - rb + EPS && t > g.start(k) + rt + EPS
                    // Prefer a break between siblings to splitting an
                    // oversized box marked avoid. A float or an initial
                    // box has no preceding sibling breakpoint here.
                    && (need <= g.height(k) + EPS || (avoid_inside && prev != NONE))
                {
                    shortfall = shortfall.min(t + need - (g.end(k) - rb));
                    if let Some(j) = earlier_break(evs, &pos, g, avoid_before, prev) {
                        backtrack(j, &mut i, &mut off, &offsets, &mut placed, &placed_at, &mut struts, &mut pushes, &mut force_at, &mut pos);
                        continue;
                    }
                    violated |= avoid_before;
                    let _ = push(i, t, g.end(k), &mut off, &mut struts, &mut pushes, &mut pos);
                }
                if force_at == i {
                    force_at = usize::MAX;
                }
                pos[i] = top + off;
                if avoid_before && !forced && at_column_start(g, pos[i]) {
                    // A break against `avoid` fell right before it.
                    violated = true;
                    shortfall = shortfall.min(h.max(EPS));
                }
                placed |= edge;
                let end = ends[i];
                let origin = g.negative_origin(pos[i], mt, forced);
                let k = origin.unwrap_or_else(|| g.col(pos[i])).max(floor);
                if origin.is_some() && end < b && (k > floor || !minimum.is_empty()) {
                    minimum.resize(n, 0);
                    minimum[i + 1..=end].fill(k);
                }
                // (A box with no height of its own keeps nothing whole:
                // its positioned descendants still break.)
                if avoid_inside && (!solid || h > EPS) && h <= g.height(k) + EPS && end < b {
                    // Kept whole: nothing inside breaks (what overflows it
                    // stays in its column).
                    locked[i] = true;
                    for p in &mut pos[i + 1..end] {
                        *p = f32::NAN;
                    }
                    if h > EPS || end > i + 1 {
                        placed = true;
                        used = used.max(k + 1);
                    }
                    i = end;
                    continue;
                }
            }
            Ev::Leaf { top, bottom, forced, avoid_before, prev, mt, line } => {
                if let Some(back) = truncated(i, prev, top + off, off).filter(|_| !forced && force_at != i) {
                    struts[i] += back;
                    pushes.push((i, i, back));
                    off += back;
                }
                let t = top + off;
                let bt = bottom + off;
                let k = g.col(t).max(floor);
                if force_at == i || (forced && placed) {
                    if t > g.y0 + EPS || (forced && mt < 0.0 && t - mt >= g.y0 - EPS) {
                        let target = forced_target(g, t, mt, force_at == i, prev, evs, &pos);
                        let glue = push(i, t, target, &mut off, &mut struts, &mut pushes, &mut pos);
                        violated |= glue && force_at == i;
                    }
                } else if bt > g.end(k) - rb + EPS && t > g.start(k) + rt + EPS {
                    shortfall = shortfall.min(bt - (g.end(k) - rb));
                    let earlier = earlier_break(evs, &pos, g, avoid_before, prev).or_else(|| line.and_then(|l| line_break(evs, &pos, g, a, i, k, l)));
                    if let Some(j) = earlier.filter(|&j| j >= a) {
                        backtrack(j, &mut i, &mut off, &offsets, &mut placed, &placed_at, &mut struts, &mut pushes, &mut force_at, &mut pos);
                        continue;
                    }
                    // (A first child that cannot take its container's start
                    // along breaks inside the container's padding.)
                    let glue = i > a && matches!(evs[i - 1], Ev::Start { edge: true, .. }) && at_column_top(g, pos[i - 1]);
                    violated |= avoid_before || glue || inside_avoid(evs, a, i);
                    orphaned |= line.is_some_and(LineInfo::breaks_the_block_badly);
                    let target = if skip_short_row(g, t, bt - t) { g.start(g.per_row) } else { g.end(k) };
                    let _ = push(i, t, target, &mut off, &mut struts, &mut pushes, &mut pos);
                } else if skip_short_row(g, t, bt - t) {
                    let _ = push(i, t, g.start(g.per_row), &mut off, &mut struts, &mut pushes, &mut pos);
                } else if let Some(l) = line.filter(|l| force_at != i && l.breaks_the_block_badly() && at_column_start(g, t)) {
                    // The column before ends exactly between two lines
                    // that `orphans` or `widows` keep together. (Moving
                    // the whole block is not worth breaking against an
                    // `avoid`, CSS Fragmentation 3 §4.4.)
                    let movable = |j: &usize| *j >= a && !evs[a..*j].iter().rev().take_while(|e| matches!(e, Ev::Start { .. })).any(|e| matches!(e, Ev::Start { avoid_before: true, .. }));
                    if let Some(j) = line_break(evs, &pos, g, a, i, g.col(t) - 1, l).filter(movable) {
                        shortfall = shortfall.min(bt - t);
                        backtrack(j, &mut i, &mut off, &offsets, &mut placed, &placed_at, &mut struts, &mut pushes, &mut force_at, &mut pos);
                        continue;
                    }
                    shortfall = shortfall.min((bt - t).max(EPS));
                    stretch = true;
                }
                if force_at == i {
                    force_at = usize::MAX;
                }
                let (t, bt) = (top + off, bottom + off);
                pos[i] = t;
                if avoid_before && !forced && at_column_start(g, t) {
                    violated = true;
                    shortfall = shortfall.min((bt - t).max(EPS));
                }
                let k = g.negative_origin(t, mt, forced).unwrap_or_else(|| g.col(t)).max(floor);
                if bt > t {
                    placed = true;
                    used = used.max(k + 1);
                }
                let room = g.height(k) - rt - rb;
                if bt - t > room + EPS {
                    // Taller than a column: it overflows its column, and
                    // what follows starts in the next one.
                    shortfall = shortfall.min(bt - t - room);
                    let next = g.end(k);
                    if bt > next && i + 1 < b {
                        let amount = next - bt;
                        struts[i + 1] += amount;
                        pushes.push((i, i + 1, amount));
                        off += amount;
                    }
                }
            }
        }
        // A stretched item already has room for part of its growth.
        // Consume it before counting columns and joining the row.
        if let Ev::End { max_growth, .. } = evs[i] {
            let start = ends[i];
            if start > a && start < i {
                if let Ev::Resume { reserve: Some(space), .. } = evs[start - 1] {
                    let amount = (off - offsets[start]).clamp(0.0, space);
                    if amount > EPS {
                        struts[i] -= amount;
                        pushes.push((i, i, -amount));
                        off -= amount;
                    }
                }
            }
            // Keep the overflow at its chosen column. Only the space
            // occupied by the container and the following flow is capped.
            if max_growth.is_finite() && start < i {
                if let Ev::Start { top, .. } = evs[start] {
                    let excess = off - (pos[start] - top) - max_growth - grown(start, repeated, &repeated_at);
                    if excess > EPS {
                        struts[i] -= excess;
                        pushes.push((i, i, -excess));
                        off -= excess;
                    }
                }
            }
        }
        if !marks.insets.is_empty() {
            if let Ev::Leaf { bottom, .. } | Ev::End { bottom, .. } = evs[i] {
                filled = filled.max(bottom + off);
            }
        }
        if let (Ev::End { bottom, .. }, false) = (evs[i], marks.clipped.get(i).copied().unwrap_or(false)) {
            // (A container's own extent uses columns too.)
            let bt = bottom + off;
            let above = match evs.get(ends[i]) {
                Some(Ev::Start { h, mt, forced, .. }) if *h > EPS && *h + *mt <= EPS => {
                    g.negative_origin(pos[ends[i]], *mt, *forced)
                }
                _ => None,
            };
            if bt > g.y0 + EPS || above.is_some() {
                // In-flow blocks with a definite size occupy space even
                // without line boxes. A forced break after one must fire.
                placed = true;
                used = used.max(above.unwrap_or_else(|| g.end_column(bt)).max(floor) + 1);
            }
        }
        i += 1;
    }
    struts.truncate(n);
    Plan { struts, used, shortfall, off, violated, orphaned, stretch, locked }
}

/// Does flow position `t` start a column (or the set)?
/// Does an unbreakable piece `h` tall at `t`, in the shorter first row of
/// a multicol broken by an enclosing one, fit only in the next rows (it
/// then moves to the next enclosing fragmentainer)?
fn skip_short_row(g: &Geometry, t: f32, h: f32) -> bool {
    g.first.is_some_and(|h0| g.col(t) < g.per_row && h > h0 + EPS && h <= g.colh + EPS)
}

/// A forced break precedes the following margin. Locate the break
/// at the margin edge even when a tall margin reaches a later column.
fn forced_target(g: &Geometry, t: f32, mt: f32, retry: bool, prev: u32, evs: &[Ev], pos: &[f32]) -> f32 {
    let margin = if retry { 0.0 } else { mt };
    let mut before = g.end_column(t - margin);
    if !retry && prev != NONE {
        // Even a sibling painted entirely above its column consumes
        // that column for the purpose of the next forced break.
        let j = prev as usize;
        if let Ev::Start { mt, forced, .. } | Ev::Leaf { mt, forced, .. } = evs[j] {
            if let Some(k) = g.negative_origin(pos[j], mt, forced) {
                before = before.max(k);
            }
        }
    }
    g.start(before + 1) + margin
}

fn at_column_top(g: &Geometry, t: f32) -> bool {
    (t - g.start(g.col(t))).abs() < EPS
}

/// Does flow position `t` start a column other than the first?
fn at_column_start(g: &Geometry, t: f32) -> bool {
    let k = g.col(t);
    k > 0 && (t - g.start(k)).abs() < EPS
}

/// Is event `i` inside a container with `break-inside: avoid`?
fn inside_avoid(evs: &[Ev], a: usize, i: usize) -> bool {
    let mut depth = 0i32;
    for e in evs[a..i].iter().rev() {
        match e {
            Ev::End { .. } => depth += 1,
            Ev::Start { avoid_inside, .. } => {
                if depth == 0 && *avoid_inside {
                    return true;
                }
                depth = (depth - 1).max(0);
            }
            _ => {}
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn backtrack(j: usize, i: &mut usize, off: &mut f32, offsets: &[f32], placed: &mut bool, placed_at: &[bool], struts: &mut [f32], pushes: &mut Vec<(usize, usize, f32)>, force_at: &mut usize, pos: &mut [f32]) {
    pushes.retain(|&(origin, at, amount)| {
        if origin >= j {
            struts[at] -= amount;
            for p in pos.iter_mut().take(j).skip(at) {
                *p -= amount;
            }
            false
        } else {
            true
        }
    });
    *off = offsets[j];
    *placed = placed_at[j];
    *force_at = j;
    *i = j;
}

/// Prefer a break before the final child of the previous container
/// over displacing the entire container. Descend only through the
/// trailing flow of an auto-height, breakable box.
fn previous_boundary(evs: &[Ev], pos: &[f32], ends: &[usize], g: &Geometry, a: usize, prev: u32, t: f32) -> Option<usize> {
    if prev == NONE {
        return None;
    }
    let before = g.end_column(t);
    let valid = |j: usize| j >= a && pos[j].is_finite() && g.col(pos[j]) == before;
    let mut result = earlier_break(evs, pos, g, true, prev).filter(|&j| valid(j));
    let mut at = prev as usize;
    while at >= a && matches!(evs[at], Ev::Start { avoid_inside: false, .. }) {
        let end = ends[at];
        if end <= at + 1 || !matches!(evs.get(end), Some(Ev::End { fixed: NONE, .. })) {
            break;
        }
        let last = match evs[end - 1] {
            Ev::End { .. } => ends[end - 1],
            Ev::Leaf { line: None, .. } => end - 1,
            _ => break,
        };
        if last <= at || last >= end || !valid(last) {
            break;
        }
        match evs[last] {
            Ev::Start { prev, forced: false, avoid_before: false, .. }
            | Ev::Leaf { prev, forced: false, avoid_before: false, .. }
                if prev != NONE && !at_column_top(g, pos[last]) => result = Some(last),
            _ => {}
        }
        at = last;
    }
    result
}

/// `break-before: avoid` (or the previous sibling's `break-after:
/// avoid`): break before the previous sibling instead, unless it starts
/// its column.
fn earlier_break(evs: &[Ev], pos: &[f32], g: &Geometry, avoid_before: bool, prev: u32) -> Option<usize> {
    if !avoid_before || prev == NONE {
        return None;
    }
    let mut j = prev as usize;
    let column = g.col(pos[j]);
    // Do not replace a forced break with an unforced one: the margin
    // following the original break must be preserved.
    let movable = |i: usize| pos[i].is_finite() && g.col(pos[i]) == column && pos[i] > g.start(column) + EPS
        && !matches!(evs[i], Ev::Start { forced: true, .. } | Ev::Leaf { forced: true, .. });
    if !movable(j) {
        return None;
    }
    // Keep consecutive avoided boundaries together while there is
    // still room to move their first box.
    while let Ev::Start { prev, avoid_before: true, .. } | Ev::Leaf { prev, avoid_before: true, .. } = evs[j] {
        let p = prev as usize;
        if p >= j || !movable(p) {
            break;
        }
        j = p;
    }
    Some(j)
}

/// `orphans` / `widows` (CSS Fragmentation 3 §4.4): a break before line
/// `l.idx` of a block that would leave too few lines on either side moves
/// to an earlier line when that satisfies both.
fn line_break(evs: &[Ev], pos: &[f32], g: &Geometry, a: usize, i: usize, k: usize, l: LineInfo) -> Option<usize> {
    if l.idx == 0 {
        return None;
    }
    // The block's earlier lines in this column, newest first.
    let mut here: Vec<(usize, u32)> = Vec::new();
    let mut j = i;
    while j > a {
        j -= 1;
        match evs[j] {
            Ev::Leaf { line: Some(o), .. } => {
                if g.col(pos[j]) != k {
                    break;
                }
                here.push((j, o.idx));
                if o.idx == 0 {
                    break;
                }
            }
            Ev::Leaf { line: None, .. } => {}
            _ => break,
        }
    }
    let first = here.last().map(|e| e.1)?;
    let before = l.idx - first;
    let orphans = l.orphans.max(1) as u32;
    let widows = l.widows.max(1) as u32;
    if before < orphans {
        // Too few lines would stay: move the whole block's lines on, if
        // they started in this column below its top.
        let (j, idx) = *here.last()?;
        return (idx == 0 && pos[j] > g.start(k) + EPS).then_some(j);
    }
    let after = l.count - l.idx;
    if after < widows {
        let want = l.count.saturating_sub(widows);
        if want > first && want - first >= orphans && want < l.idx {
            return here.iter().find(|e| e.1 == want).map(|e| e.0);
        }
    }
    None
}

/// A column set of the flow: its events, column geometry, and the flow
/// range it holds.
#[derive(Debug, Clone, Copy)]
struct Set {
    first: usize,
    end: usize,
    g: Geometry,
    /// Flow position where the set's content ends (a spanner's margin
    /// edge, or infinity for the last set).
    flow_end: f32,
}

/// The positioned containing block's own shift and any constraint
/// keeping it whole. Breaks inside descendants do not move this origin.
#[derive(Clone, Copy)]
struct Positioned {
    off: f32,
    lock: Option<usize>,
    minimum: Option<(f32, usize)>,
    grid: bool,
    definite: bool,
}

impl Positioned {
    fn new(b: &LayoutBox, off: f32, lock: Option<usize>, minimum: Option<(f32, usize)>) -> Self {
        Self { off, lock, minimum, grid: b.formatting == Formatting::Grid, definite: !b.style.height.is_auto() }
    }
}

/// The block-axis extent of a positioned box's subtree in the flow:
/// its border box, what overflows it, and the boxes positioned in it.
fn flow_extent(b: &LayoutBox) -> (f32, f32) {
    let mut extent = (b.rect.y, b.rect.bottom());
    if !b.overflow_clip_axes().1 && !b.wm_wrapper {
        for l in &b.lines {
            extent = (extent.0.min(l.rect.y), extent.1.max(l.rect.bottom()));
        }
        for c in b.children.iter().filter(|c| !c.clamped && !c.fixed) {
            let (top, bottom) = flow_extent(c);
            // (A box without a size of its own, such as a table column,
            // extends nothing.)
            if bottom > top {
                extent = (extent.0.min(top), extent.1.max(bottom));
            }
        }
    }
    extent
}

/// Moves the flow's pieces into their columns.
struct Mover<'p> {
    evs: &'p [Ev],
    insets: &'p [Inset],
    // A negative margin after a forced break can paint above the
    // new column. It cannot send a box back to an earlier column.
    minimum: Option<(f32, usize)>,
    struts: &'p [f32],
    sets: &'p [Set],
    /// Vertical translation of each spanner (by event index).
    spans: &'p [(usize, f32)],
    i: usize,
    off: f32,
    g: Geometry,
    /// Nearest positioned containing block inside this flow.
    positioned: Option<Positioned>,
    /// Nearest containing block of fixed boxes inside this flow (a
    /// transformed box, or one with layout or paint containment).
    fixed_owner: Option<Positioned>,
    /// The translation of the first piece placed in the current container
    /// (for its list marker).
    first: Option<(f32, f32)>,
    /// Containers kept whole (by event index), and the column of the one
    /// being moved.
    locked: &'p [bool],
    lock: Option<usize>,
    /// Inside a nested formatting context (no spanners there).
    nested: u32,
    /// A descendant was split or grew in this flow. Its column
    /// geometry must not be reused as an unbroken strip on relayout.
    changed: bool,
    /// How the pieces met since the start of the current box moved.
    spread: Spread,
    /// Nested multi-column containers broken into rows whose first row
    /// did not get the space assumed: (element, space left there).
    misplaced: Vec<(rabbithole_dom::NodeId, f32)>,
}

/// Whether the pieces of a box all moved by the same distance: if not, its
/// contents cannot be used again by moving them with the box.
#[derive(Clone, Copy, Default)]
struct Spread {
    by: Option<(f32, f32)>,
    uneven: bool,
}

impl Spread {
    fn add(&mut self, d: (f32, f32)) {
        let by = *self.by.get_or_insert(d);
        self.uneven |= (by.0 - d.0).abs() > EPS || (by.1 - d.1).abs() > EPS;
    }
}

impl Mover<'_> {
    fn column(&self, t: f32) -> usize {
        self.g.column_at(t, self.minimum)
    }

    fn keep_negative(&mut self, at: usize, c: &LayoutBox) {
        if c.margin.top >= -EPS {
            return;
        }
        let forced = matches!(self.evs.get(at), Some(Ev::Start { forced: true, .. } | Ev::Leaf { forced: true, .. }));
        if let Some(k) = self.g.negative_origin(c.rect.y + self.off, c.margin.top, forced) {
            self.minimum = Some((self.g.y0, k.max(self.column(c.rect.y + self.off))));
        }
    }

    fn next(&mut self) {
        self.off += self.struts.get(self.i).copied().unwrap_or(0.0);
        if let Some(s) = self.sets.iter().find(|s| s.first <= self.i && self.i < s.end.max(s.first + 1)) {
            self.g = s.g;
        }
        self.i += 1;
    }

    /// Whether the last break before this point is at `y`.
    fn broken_at(&self, y: f32) -> bool {
        let last = (0..self.i.min(self.struts.len())).rev().find(|&i| self.struts[i].abs() > EPS);
        last.is_some_and(|i| matches!(self.evs.get(i), Some(Ev::Start { top, .. } | Ev::Leaf { top, .. }) if (top - y).abs() <= EPS))
    }

    /// Translation of a piece at flow position `t` (strip coordinates)
    /// into its column.
    fn shift(&mut self, top: f32) -> (f32, f32) {
        let t = top + self.off;
        let k = self.lock.unwrap_or_else(|| self.column(t));
        let d = (self.g.dx(k), self.off + self.g.dy(k));
        if self.first.is_none() {
            self.first = Some(d);
        }
        self.spread.add(d);
        d
    }

    /// An absolutely positioned box whose containing block is inside the
    /// flow is fragmented by the columns where it lies (CSS Fragmentation
    /// 3 §4.1: no content moves past breaks inside it).
    fn move_abs(&mut self, c: &mut LayoutBox, overflow: Option<usize>) {
        self.move_abs_at(c, overflow, self.off);
    }

    fn move_abs_at(&mut self, c: &mut LayoutBox, overflow: Option<usize>, off: f32) {
        if c.fixed {
            return;
        }
        let fixed = c.style.position == rabbithole_style::Position::Fixed;
        let Some(owner) = (if fixed { self.fixed_owner } else { self.positioned }) else {
            // The outside containing block lays out its descendants
            // later. Move just the static position of the placeholder.
            let k = self.lock.or(overflow).unwrap_or_else(|| self.column(c.static_pos.1 + off));
            c.static_pos.0 += self.g.dx(k);
            c.static_pos.1 += off + self.g.dy(k);
            self.spread.add((self.g.dx(k), off + self.g.dy(k)));
            return;
        };
        let from = (c.rect.x, c.rect.y);
        // Explicit top insets stay relative to the containing block.
        // A bottom inset depends on growth if the size is automatic.
        // Grid descendants may be anchored to a later track instead.
        let top = !c.style.inset.top.is_auto();
        let bottom = !c.style.inset.bottom.is_auto();
        let (off, minimum) = if !owner.grid && (top || (bottom && owner.definite)) {
            (owner.off, owner.minimum)
        } else {
            (off, self.minimum)
        };
        let start = c.rect.y + off;
        // A relayout can turn a fragmented positioned box into a single
        // piece. Rebuild its geometry to clear the old fragments too.
        // What overflows the box breaks too, and so do the positioned
        // boxes it contains.
        let parallel = owner.lock.is_none() && fragmentable_box(c) && (c.col_pieces.is_some() || {
            let (top, bottom) = flow_extent(c);
            self.g.column_at(top + off, minimum) < self.g.end_column(bottom + off)
        });
        if parallel {
            // Its contents are a parallel flow: they break by the same
            // rules as the content of the columns.
            let mut collector = Collector { evs: Vec::new(), clipped: Vec::new(), clip_depth: u32::from(c.overflow_clip_axes().1), deltas: Default::default(), nested: 1, clones: Vec::new(), margins: Vec::new() };
            collector.contents(c);
            let marks = Marks { insets: clone_insets(&collector.evs, &collector.clones), clipped: std::mem::take(&mut collector.clipped), positioned: Vec::new(), margins: std::mem::take(&mut collector.margins) };
            let plan = paginate(&collector.evs, &marks, 0, collector.evs.len(), &self.g, off);
            let sets = [Set { first: 0, end: collector.evs.len(), g: self.g, flow_end: f32::INFINITY }];
            let mut sub = Mover { evs: &collector.evs, insets: &marks.insets, minimum, struts: &plan.struts, sets: &sets, spans: &[], i: 0, off, g: self.g, positioned: Some(Positioned::new(c, off, None, minimum)), fixed_owner: if c.style.establishes_fixed_containing_block() { Some(Positioned::new(c, off, None, minimum)) } else { self.fixed_owner }, first: None, locked: &plan.locked, lock: None, nested: 1, changed: false, spread: Spread::default(), misplaced: Vec::new() };
            let _ = sub.contents(c);
            let grown = if c.style.height.is_auto() { sub.off } else { off };
            let end = (c.rect.bottom() + grown).max(start);
            sub.fragment(c, start, end, false, &[], (0.0, 0.0, 0.0));
            self.changed |= sub.changed;
        } else {
            let k = owner.lock.unwrap_or_else(|| self.g.column_at(start, minimum));
            c.translate(self.g.dx(k), off + self.g.dy(k));
        }
        self.spread.add((c.rect.x - from.0, c.rect.y - from.1));
    }

    /// Move a monolithic box into its column; absolutely positioned
    /// descendants whose containing block is outside it follow their own
    /// containing block.
    fn move_leaf(&mut self, c: &mut LayoutBox, dx: f32, dy: f32) {
        c.translate(dx, dy);
        if self.positioned.is_some() && !crate::block::contains_positioned(&c.style) {
            self.changed |= self.reposition_abs(c, dx, dy);
        }
    }

    /// Whether one of them went elsewhere than `b`.
    fn reposition_abs(&mut self, b: &mut LayoutBox, dx: f32, dy: f32) -> bool {
        // Translation stops at a writing-mode wrapper. Its transform
        // moved, but its children's logical coordinates never did.
        if b.wm_wrapper || (b.no_abs_below && !b.children.iter().any(|c| c.flow == Flow::Absolute)) {
            return false;
        }
        let mut apart = false;
        for c in &mut b.children {
            if c.flow == Flow::Absolute {
                c.translate(-dx, -dy);
                let outer = std::mem::replace(&mut self.spread, Spread { by: Some((dx, dy)), uneven: false });
                self.move_abs(c, None);
                apart |= std::mem::replace(&mut self.spread, outer).uneven;
            } else if !crate::block::contains_positioned(&c.style) {
                apart |= self.reposition_abs(c, dx, dy);
            }
        }
        if apart {
            b.layout_cache = None;
            b.contents_fp.set(None);
        }
        apart
    }

    fn inline(&mut self, b: &mut LayoutBox) {
        for (_, line, i) in inline_order(b) {
            self.next();
            if line {
                let (dx, dy) = self.shift(b.lines[i].rect.y);
                let l = &mut b.lines[i];
                l.rect = l.rect.translate(dx, dy);
                l.baseline += dy;
                let mut boxes = Vec::new();
                for f in &mut l.fragments {
                    f.rect = f.rect.translate(dx, dy);
                    f.baseline += dy;
                    if let FragmentKind::Box(c) = f.kind {
                        boxes.push(c);
                    }
                }
                for c in boxes {
                    if let Some(c) = b.children.get_mut(c) {
                        self.move_leaf(c, dx, dy);
                    }
                }
            } else {
                self.float(&mut b.children[i]);
            }
        }
        for c in &mut b.children {
            if c.flow == Flow::Absolute {
                self.move_abs(c, None);
            }
        }
        // Those that no line holds take no height: at the exact end of a
        // column they stay in it, unless a break put them in the next one.
        b.move_empty_inlines(|y| {
            let k = self.lock.unwrap_or_else(|| if self.broken_at(y) { self.column(y + self.off) } else { self.g.end_column(y + self.off) });
            let d = (self.g.dx(k), self.off + self.g.dy(k));
            self.spread.add(d);
            d
        });
    }

    fn contents(&mut self, b: &mut LayoutBox) -> Vec<(f32, f32)> {
        let outer_changed = std::mem::take(&mut self.changed);
        let overflows = match b.formatting {
            Formatting::Inline => {
                self.inline(b);
                Vec::new()
            }
            _ => self.block(b),
        };
        if let Some((dx, dy)) = self.first {
            if let Some(m) = &mut b.marker {
                m.x += dx;
                m.baseline += dy;
            }
        }
        // An overflowing float can be split without its line box or
        // parent being split. Translating the parent's cached contents
        // on the next pass would lay out the union of the old pieces.
        if self.changed {
            b.layout_cache = None;
            b.contents_fp.set(None);
        }
        self.changed |= outer_changed;
        overflows
    }

    fn end_row(&mut self) {
        self.next(); // Join the parallel flows.
        self.next(); // End of the row.
    }

    fn block(&mut self, b: &mut LayoutBox) -> Vec<(f32, f32)> {
        let mut overflow = None;
        let mut preceding_end = None;
        let trailing_margin = trailing_margin(b);
        let mut overflows = Vec::new();
        let flex = b.formatting == Formatting::Flex && !b.clips && b.flex_order().is_none();
        let start = self.off;
        let mut gutters = Vec::new();
        // Where the rows of a decorated flex or grid box moved to, for
        // its rules: (start in the unfragmented box, offset).
        let decorated = b.col_rules.is_some() && !b.style.multicol && matches!(b.formatting, Formatting::Flex | Formatting::Grid);
        let mut moved: Vec<(f32, f32)> = Vec::new();
        // (And where each row ended.)
        let mut ended: Vec<(f32, f32)> = Vec::new();
        let mut row_bottom = f32::MIN;
        let anchor = self.positioned.is_some() && b.formatting != Formatting::Grid && crate::block::contains_positioned(&b.style);
        let mut aligned = Vec::new();
        let rows = !b.flex_rows().is_empty();
        let mut in_row = false;
        for FlexMember { item: i, first: new_line, .. } in b.break_order() {
            if new_line {
                if in_row {
                    self.end_row();
                    if decorated {
                        ended.push((std::mem::replace(&mut row_bottom, f32::MIN), self.off));
                    }
                } else if !rows {
                    self.next(); // Resume the flex column.
                }
            }
            if let Some((top, bottom)) = b.flex_gap_before(i) {
                let before = self.off;
                self.next();
                if b.col_rules.is_some() {
                    let after = self.off + self.struts.get(self.i).copied().unwrap_or(0.0);
                    let split = self.lock.is_none() && (self.off < before - EPS
                        || self.g.col(bottom + after) > self.g.end_column(top + before));
                    gutters.push((top, bottom, after, split));
                }
            }
            if new_line && rows {
                self.next(); // Row start.
                in_row = true;
                if decorated {
                    moved.push((b.children[i].rect.y, self.off));
                }
            }
            if in_row {
                self.next(); // Resume the item at the row's origin.
            }
            let c = &mut b.children[i];
            if in_row && decorated && c.flow == Flow::InFlow {
                row_bottom = row_bottom.max(c.margin_rect().bottom());
            }
            if c.clamped || crate::table::is_column(c) {
                continue;
            }
            if c.flow == Flow::InFlow {
                overflow = None;
                preceding_end = Some(c.rect.bottom());
            }
            match c.flow {
                Flow::Absolute if anchor && !c.fixed && c.style.position != rabbithole_style::Position::Fixed
                    && c.style.inset.top.is_auto()
                    && (!c.style.inset.bottom.is_auto() || (b.formatting == Formatting::Flex && c.static_align.is_some())) => aligned.push(i),
                Flow::Absolute => {
                    // When only its inline position is static, a
                    // placeholder at the preceding block's exact end
                    // belongs to that block's last column.
                    let trailing = preceding_end.filter(|y: &f32| (c.static_pos.1 - *y).abs() <= EPS
                        && c.style.inset.left.is_auto() && c.style.inset.right.is_auto()
                        && (!c.style.inset.top.is_auto() || !c.style.inset.bottom.is_auto()))
                        .map(|y| self.g.end_column(y + self.off));
                    self.move_abs(c, overflow.or(trailing));
                }
                Flow::FloatLeft | Flow::FloatRight => self.float(c),
                Flow::InFlow if is_spanner(c) && self.nested == 0 => {
                    let at = self.i;
                    self.next();
                    if let Some(&(_, dy)) = self.spans.iter().find(|s| s.0 == at) {
                        c.translate(0.0, dy);
                        self.spread.add((0.0, dy));
                    }
                    // What is positioned after the spanner is in the
                    // columns after it, content or not.
                    if let Some(set) = self.sets.iter().find(|s| s.first == self.i) {
                        self.g = set.g;
                    }
                }
                Flow::InFlow if fragmentable(c) => self.container(c, fixed_flex_box(b.formatting, b.style.flex_direction, c)),
                Flow::InFlow if c.column_rows().is_some() => self.rows(c),
                Flow::InFlow => {
                    self.next();
                    let outer_minimum = self.minimum;
                    self.keep_negative(self.i - 1, c);
                    // A monolithic leaf taller than a column overflows
                    // that column. Its trailing static placeholders are
                    // there too, before the next in-flow box advances.
                    let k = self.column(c.rect.y + self.off);
                    if c.rect.h > self.g.height(k) + EPS {
                        overflow = Some(k);
                        if flex {
                            overflows.push((c.rect.y + self.off, c.rect.bottom() + self.off));
                        }
                    }
                    let (dx, dy) = self.shift(c.rect.y);
                    self.move_leaf(c, dx, dy);
                    self.minimum = outer_minimum;
                }
            }
        }
        if in_row {
            self.end_row();
            if decorated {
                ended.push((row_bottom, self.off));
            }
        } else if b.flex_order().is_some() {
            self.next();
        }
        if let Some((top, bottom)) = trailing_margin {
            let before = self.off;
            self.next();
            // A flex box still paints to its unfragmented bottom.
            // A block flow root discards the rest of the margin.
            if b.formatting == Formatting::Flex && self.off < before - EPS {
                overflows.push((top + before, bottom + before));
            }
        }
        // An automatic height can grow. Wait until all in-flow
        // children are placed to resolve bottom and flex alignment.
        for i in aligned {
            // A stretched item can gain or release space at its End.
            let end = self.off + self.struts.get(self.i).copied().unwrap_or_default();
            let c = &mut b.children[i];
            if let Some(a) = c.static_align.filter(|_| c.style.inset.bottom.is_auto()) {
                let growth = if b.style.height.is_auto() { end - start } else { 0.0 };
                let free = a.size.1 - c.margin_rect().h;
                let align = |v: f32| (if a.safe.1 { v.max(0.0) } else { v }) * a.factor.1;
                let by = align(free + growth) - align(free);
                c.translate(0.0, by);
                self.spread.uneven |= by.abs() > EPS;
                self.move_abs_at(c, None, start);
            } else {
                self.move_abs_at(c, None, end);
            }
        }
        // Rules are painted in the unfragmented box, then clipped to
        // each piece. Move them by the intervening struts, suppressing
        // row rules between items in different columns.
        if let Some(rules) = b.col_rules.as_mut().filter(|_| decorated) {
            gutters.sort_by(|a, b| a.0.total_cmp(&b.0));
            moved.extend(gutters.iter().map(|g| (g.1, g.2)));
            moved.sort_by(|a, b| a.0.total_cmp(&b.0));
            let offset = |y: f32| moved[..moved.partition_point(|m| m.0 <= y + EPS)].last().map_or(start, |m| m.1);
            // The end of a rule moves with the row it ends in.
            let end_offset = |y: f32| ended.iter().find(|r| r.0 >= y - 0.5).map_or_else(|| offset(y - 2.0 * EPS), |r| r.1);
            rules.retain_mut(|rule| {
                // A rule along the block axis stretches with what it
                // runs past.
                if rule.edge != 2 {
                    let (top, bottom) = (rule.rect.y, rule.rect.bottom());
                    let (from, to) = (offset(top), end_offset(bottom));
                    rule.rect.y = top + from;
                    rule.rect.h = (bottom + to - rule.rect.y).max(0.0);
                    return true;
                }
                let y = rule.rect.y + 0.5 * rule.rect.h;
                let count = gutters.partition_point(|g| g.0 <= y + EPS);
                if let Some(&(_, end, _, split)) = gutters[..count].last() {
                    if y <= end + EPS && split {
                        return false;
                    }
                }
                rule.rect.y += offset(y);
                true
            });
        }
        overflows
    }

    /// A fragmentable container: its contents, then its fragments.
    fn container(&mut self, c: &mut LayoutBox, fixed: bool) {
        let at = self.i;
        // (Whether its in-flow children lie inside it: what overflows it
        // is not part of its fragments.)
        let contained = children_within(c);
        self.next();
        let start = c.rect.y + self.off;
        let outer_minimum = self.minimum;
        self.keep_negative(at, c);
        let outer_lock = self.lock;
        if self.lock.is_none() && self.locked.get(at).copied().unwrap_or(false) {
            self.lock = Some(self.column(start));
        }
        let outer_first = self.first.take();
        let outer_spread = std::mem::take(&mut self.spread);
        let outer_positioned = self.positioned;
        let outer_fixed = self.fixed_owner;
        if crate::block::contains_positioned(&c.style) {
            self.positioned = Some(Positioned::new(c, self.off, self.lock, self.minimum));
            if c.style.establishes_fixed_containing_block() {
                self.fixed_owner = self.positioned;
            }
        }
        let barrier = spanner_barrier(c) as u32;
        self.nested += barrier;
        let overflows = self.contents(c);
        self.nested -= barrier;
        self.positioned = outer_positioned;
        self.fixed_owner = outer_fixed;
        self.next();
        let end = (c.rect.bottom() + self.off).max(start);
        let around = self.insets.get(at).map_or((0.0, 0.0, 0.0), |r| (r.top, r.bottom, r.end + self.off));
        self.fragment(c, start, end, contained && !fixed, if contained { &overflows } else { &[] }, around);
        self.leave(outer_spread);
        self.lock = outer_lock;
        self.minimum = outer_minimum;
        self.first = outer_first.or(self.first);
    }

    /// Go on with the box around the one just placed, which counts there as
    /// one piece ([`Mover::fragment`] left how it moved).
    fn leave(&mut self, outer: Spread) {
        let inner = std::mem::replace(&mut self.spread, outer);
        if let Some(d) = inner.by {
            self.spread.add(d);
        }
    }

    /// A row moves to its assigned column along with its contents.
    fn rows(&mut self, c: &mut LayoutBox) {
        self.next();
        let start = c.rect.y + self.off;
        let Some(ColumnGroups::Rows(data)) = c.column_groups.take().map(|g| *g) else { return };
        let outer_spread = std::mem::take(&mut self.spread);
        let outer_minimum = self.minimum;
        self.keep_negative(self.i - 1, c);
        let (rows, assumed) = (data.rows, data.room);
        let mut shifts: Vec<(f32, f32, (f32, f32))> = Vec::with_capacity(rows.len());
        for (r, &(top, h)) in rows.iter().enumerate() {
            self.next();
            if let Some(assumed) = assumed.filter(|_| r == 0 && self.lock.is_none()) {
                // Where the first row really starts (what came before may
                // have been pushed): the space left there.
                let t = top + self.off;
                let room = self.g.end(self.column(t)) - t;
                if (room - assumed).abs() > EPS && room > EPS && h > 0.0 {
                    if let Some(node) = c.node {
                        self.misplaced.push((node, room));
                    }
                }
            }
            shifts.push((top, top + h, self.shift(top)));
        }
        let last_offset = self.off;
        self.next();
        let end = (c.rect.bottom() + self.off).max(start);
        let apart = std::cell::Cell::new(false);
        let shift_at = |y: f32| -> (f32, f32) {
            // Positioned descendants beyond the in-flow rows follow the
            // enclosing columns without extending the inner box.
            if self.lock.is_none() && shifts.last().is_some_and(|r| y >= r.1 - EPS) {
                let k = self.column(y + last_offset);
                apart.set(true);
                return (self.g.dx(k), last_offset + self.g.dy(k));
            }
            shifts.iter().rev().find(|r| y >= r.0 - EPS).or(shifts.first()).map_or((0.0, self.off), |r| r.2)
        };
        if c.style.grid_lanes && !c.style.multicol {
            // These are single-track items in disjoint, sorted rows.
            // Avoid scanning all tracks for each interleaved item.
            for child in &mut c.children {
                let end = shifts.partition_point(|r| child.rect.y >= r.0 - EPS);
                let (dx, dy) = shifts[end.saturating_sub(1)].2;
                child.translate(dx, dy);
            }
        } else {
            move_rows(c, &shift_at);
        }
        if let Some(rules) = &mut c.col_rules {
            for r in rules.iter_mut() {
                let (dx, dy) = shift_at(r.rect.y);
                *r = r.translate(dx, dy);
            }
        }
        self.spread.uneven |= apart.get();
        self.fragment(c, start, end, false, &[], (0.0, 0.0, 0.0));
        self.leave(outer_spread);
        self.minimum = outer_minimum;
    }

    fn float(&mut self, c: &mut LayoutBox) {
        if fragmentable_box(c) {
            let first = self.first;
            self.container(c, false);
            // (A float's marker position is not the container's.)
            self.first = first.or(self.first);
        } else {
            self.next();
            let (dx, dy) = self.shift(c.margin_rect().y);
            self.move_leaf(c, dx, dy);
        }
    }

    /// Place a fragmentable container spanning `[start, end)` of the
    /// flow (strut-adjusted strip coordinates); its contents were moved.
    fn fragment(&mut self, c: &mut LayoutBox, start: f32, end: f32, contained: bool, overflows: &[(f32, f32)], around: (f32, f32, f32)) {
        let growth = (end - start) - c.rect.h;
        let content = Rect::new(c.content_rect.x, c.content_rect.y + (start - c.rect.y), c.content_rect.w, (c.content_rect.h + growth).max(0.0));
        let border = Rect::new(c.rect.x, start, c.rect.w, end - start);
        // The columns (set, column) the box has a part in.
        let mut parts: Vec<(Geometry, usize, f32, f32)> = Vec::new();
        for s in self.sets {
            if self.minimum.is_some_and(|m| s.g.y0 < m.0) {
                continue;
            }
            let floor = self.minimum.filter(|m| s.g.y0 == m.0);
            let lo = if floor.is_some() { start } else { start.max(s.g.y0) };
            let hi = end.min(s.flow_end);
            if hi < lo || (hi == lo && !(start == end && start >= s.g.y0 && start <= s.flow_end)) {
                continue;
            }
            let k0 = s.g.col(lo).max(floor.map_or(0, |m| m.1));
            let k1 = s.g.end_column(hi).max(k0);
            for k in k0..=k1 {
                // (Cloned decorations of the boxes around take the two
                // ends of the column.)
                let plo = if k == k0 {
                    lo
                } else if around.2 <= s.g.start(k) {
                    s.g.start(k)
                } else {
                    s.g.start(k) + around.0
                };
                let phi = if k == k1 { hi } else if around.2 <= s.g.end(k) - around.1 { s.g.end(k) } else { s.g.end(k) - around.1 };
                parts.push((s.g, k, plo, phi));
            }
        }
        if let Some(k) = self.lock {
            parts.clear();
            parts.push((self.g, k, start, end));
        }
        if parts.is_empty() {
            parts.push((self.g, self.column(start), start, end));
        }
        // A monolithic child taller than what is left of the last column
        // overflows it: the fragment holding it covers it.
        let (mut border, mut content) = (border, content);
        // Keep the overflow at the item's own column, even when there
        // are later fragments. The original, uncut painting area must
        // be tall enough to reach the new physical bottom too.
        let max_end = start + c.rect.h + flex_growth_limit(c);
        for &(top, bottom) in overflows {
            let bottom = bottom.min(max_end);
            let count = parts.partition_point(|p| p.2 <= top + EPS);
            if let Some(part) = parts[..count].last_mut() {
                part.3 = part.3.max(bottom);
                let more = (part.3 - border.bottom()).max(0.0);
                border.h += more;
                content.h += more;
            }
        }
        if contained {
            if let Some(&(g, k, _, hi)) = parts.last() {
                let (dx, dy) = (g.dx(k), g.dy(k));
                let (x0, x1) = (border.x + dx - EPS, border.x + dx + border.w + EPS);
                let deepest = c
                    .children
                    .iter()
                    .filter(|i| i.flow == Flow::InFlow && !i.clamped && i.rect.x >= x0 && i.rect.x < x1)
                    .map(|i| i.rect.bottom() - dy)
                    .fold(f32::NEG_INFINITY, f32::max)
                    .min(max_end);
                if deepest > hi + EPS {
                    let more = deepest - hi;
                    if let Some(l) = parts.last_mut() {
                        l.3 += more;
                    }
                    if parts.len() == 1 {
                        border.h += more;
                        content.h += more;
                    }
                }
            }
        }
        if parts.len() == 1 {
            let (g, k, _, _) = parts[0];
            let (dx, dy) = (g.dx(k), g.dy(k));
            // (An empty box at its very end can be in the next column.)
            let moved = (dx, start - c.rect.y + dy);
            self.spread.add(moved);
            let apart = self.spread.uneven;
            self.spread = Spread { by: Some(moved), uneven: false };
            c.rect = border.translate(dx, dy);
            c.content_rect = content.translate(dx, dy);
            if let Some(rules) = c.col_rules.as_mut().filter(|_| !c.style.multicol && matches!(c.formatting, Formatting::Flex | Formatting::Grid)) {
                for rule in rules.iter_mut() {
                    *rule = rule.translate(dx, dy);
                }
            }
            if growth.abs() > EPS || border.h > end - start + EPS || apart {
                self.changed = true;
                c.layout_cache = None;
                c.contents_fp.set(None);
            }
            c.col_pieces = None;
            return;
        }
        let bw = c.style.border_width;
        let padding = Rect::new(border.x + bw.left, border.y + bw.top, (border.w - bw.left - bw.right).max(0.0), (border.h - bw.top - bw.bottom).max(0.0));
        let mut pieces = Vec::new();
        let mut union: Option<Rect> = None;
        let mut content_union: Option<Rect> = None;
        for (g, k, lo, hi) in parts {
            let (dx, dy) = (g.dx(k), g.dy(k));
            let rect = Rect::new(border.x + dx, lo + dy, border.w, (hi - lo).max(0.0));
            union = Some(union.map_or(rect, |u| u.union(&rect)));
            let (clo, chi) = (lo.max(content.y), hi.min(content.bottom()));
            if chi >= clo {
                let cr = Rect::new(content.x + dx, clo + dy, content.w, chi - clo);
                content_union = Some(content_union.map_or(cr, |u| u.union(&cr)));
            }
            pieces.push(ColPiece { rect, dx, dy });
        }
        c.rect = union.unwrap_or(border);
        c.content_rect = content_union.unwrap_or(content);
        c.col_pieces = Some(Box::new(ColPieces { border, padding, content, pieces }));
        // Its contents are no longer where a translation of the box would
        // put them.
        self.changed = true;
        c.layout_cache = None;
        c.contents_fp.set(None);
    }
}

/// Move the contents of a multi-column container broken into rows by the
/// translation of the row each piece lies in (`shift_at` of its top).
fn move_rows(b: &mut LayoutBox, shift_at: &dyn Fn(f32) -> (f32, f32)) {
    let mut moved = vec![false; b.children.len()];
    b.move_empty_inlines(shift_at);
    for line in &mut b.lines {
        let (dx, dy) = shift_at(line.rect.y);
        line.rect = line.rect.translate(dx, dy);
        line.baseline += dy;
        for f in &mut line.fragments {
            f.rect = f.rect.translate(dx, dy);
            f.baseline += dy;
            if let FragmentKind::Box(i) = f.kind {
                if let Some(c) = b.children.get_mut(i) {
                    if !moved[i] {
                        c.translate(dx, dy);
                        moved[i] = true;
                    }
                }
            }
        }
    }
    for (i, c) in b.children.iter_mut().enumerate() {
        if !moved[i] {
            move_row_box(c, shift_at);
        }
    }
}

fn move_row_box(c: &mut LayoutBox, shift_at: &dyn Fn(f32) -> (f32, f32)) {
    match c.col_pieces.as_deref_mut() {
        Some(p) => {
            // Broken across the inner columns: each fragment moves
            // with its row, then what lies inside.
            let mut union: Option<Rect> = None;
            for piece in &mut p.pieces {
                let (dx, dy) = shift_at(piece.rect.y);
                piece.rect = piece.rect.translate(dx, dy);
                piece.dx += dx;
                piece.dy += dy;
                union = Some(union.map_or(piece.rect, |u| u.union(&piece.rect)));
            }
            if let Some(u) = union {
                let (dx, dy) = (u.x - c.rect.x, u.y - c.rect.y);
                c.content_rect = c.content_rect.translate(dx, dy);
                c.rect = u;
            }
            move_rows(c, shift_at);
        }
        None => {
            let by = shift_at(c.rect.y);
            c.translate(by.0, by.1);
            if has_positioned_fragments(c, false) {
                move_positioned(c, by, shift_at);
            }
        }
    }
}

/// The positioned boxes in a box that moved with one row can lie in
/// other rows: move each by the row it is in.
fn move_positioned(b: &mut LayoutBox, by: (f32, f32), shift_at: &dyn Fn(f32) -> (f32, f32)) {
    if b.wm_wrapper {
        return;
    }
    for c in &mut b.children {
        if c.flow != Flow::Absolute {
            move_positioned(c, by, shift_at);
        } else if !c.fixed && c.style.position != rabbithole_style::Position::Fixed {
            c.translate(-by.0, -by.1);
            move_row_box(c, shift_at);
        }
    }
}

/// The block-axis extents of the positioned boxes of the flow under `b`
/// whose containing block is inside the flow (`inside`: one is around `b`).
fn positioned_extents(b: &LayoutBox, inside: bool, out: &mut Vec<(f32, f32)>) {
    // Like flow_extent, count the monolithic wrapper in this flow.
    // The logical block axis inside it need not even point down.
    if b.wm_wrapper {
        return;
    }
    for c in b.children.iter().filter(|c| !c.clamped) {
        if c.flow != Flow::Absolute {
            positioned_extents(c, inside || crate::block::contains_positioned(&c.style), out);
        } else if inside && !c.fixed && c.style.position != rabbithole_style::Position::Fixed {
            out.push(flow_extent(c));
        }
    }
}

/// A positioned box whose containing block belongs to these columns
/// can overflow into later rows even when all in-flow content fits.
fn has_positioned_fragments(b: &LayoutBox, positioned: bool) -> bool {
    if b.wm_wrapper {
        return false;
    }
    let positioned = positioned || crate::block::contains_positioned(&b.style);
    b.children.iter().any(|c| {
        (positioned && c.flow == Flow::Absolute && !c.fixed && c.style.position != rabbithole_style::Position::Fixed)
            || (c.flow != Flow::Absolute && has_positioned_fragments(c, positioned))
    })
}

/// A laid out column set (a row of columns): its top, column height, and
/// how many columns hold content.
struct RowOut {
    top: f32,
    height: f32,
    used: usize,
}

/// Lay out spanners nested in the flow of `b` across the whole container
/// (`full`); returns how much taller each became, in tree order.
fn spanner_widths(lay: &mut Layouter, b: &mut LayoutBox, full: &Cb, out: &mut std::collections::VecDeque<f32>) {
    if b.formatting != Formatting::Block {
        return;
    }
    for c in &mut b.children {
        if c.clamped || c.flow != Flow::InFlow {
            continue;
        }
        if is_spanner(c) {
            let old = c.rect.h;
            let mut bfc = Bfc::new();
            let top = c.rect.y;
            lay.layout_block(c, full, top, &mut bfc, WidthMode::Fill);
            out.push_back(c.rect.h - old);
        } else if fragmentable(c) && !spanner_barrier(c) {
            spanner_widths(lay, c, full, out);
        }
    }
}

/// Balanced column sets separated by direct, indivisible spanners
/// can move as whole rows of the enclosing fragmentation context.
fn independent_spanner_rows(b: &LayoutBox, rows: &mut Vec<(f32, f32)>) -> bool {
    if !b.children.iter().any(|c| !c.clamped && is_spanner(c)) {
        return false;
    }
    for child in b.children.iter().filter(|c| c.flow == Flow::InFlow && !c.clamped) {
        if is_spanner(child) {
            if !mc::avoids_column_break(child.style.break_inside) || child.rect.h <= EPS
                || child.breaks() != FlexBreaks::default()
            {
                return false;
            }
            rows.push((child.rect.y, child.rect.h));
        } else if fragmentable(child) && !spanner_barrier(child) && has_spanner(child) {
            return false;
        }
    }
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.windows(2).all(|p| p[0].0 + p[0].1 <= p[1].0 + EPS)
}

pub(crate) fn has_spanner(b: &LayoutBox) -> bool {
    b.formatting == Formatting::Block && b.children.iter().any(|c| c.flow == Flow::InFlow && !c.clamped && (is_spanner(c) || (fragmentable(c) && !spanner_barrier(c) && has_spanner(c))))
}

/// Intrinsic (min, max) widths of a multicol container whose direct
/// children include spanners: the columns hold the other children, the
/// spanners take the whole width (Blink's model).
pub(crate) fn spanner_intrinsic(lay: &mut Layouter, b: &mut LayoutBox) -> Option<(f32, f32)> {
    if b.formatting != Formatting::Block || !b.children.iter().any(|c| c.flow == Flow::InFlow && is_spanner(c)) {
        return None;
    }
    let style = b.style.clone();
    let (mut cols, mut span) = ((0.0f32, 0.0f32), (0.0f32, 0.0f32));
    for c in &mut b.children {
        if !(c.is_in_flow() || c.flow.is_float()) {
            continue;
        }
        let ex = crate::intrinsic::extras_px(&c.style);
        let (lo, hi) = lay.intrinsic(c);
        let t = if c.flow == Flow::InFlow && is_spanner(c) { &mut span } else { &mut cols };
        t.0 = t.0.max(lo + ex);
        t.1 = t.1.max(hi + ex);
    }
    let (lo, hi) = intrinsic(&style, cols, false);
    Some((lo.max(span.0), hi.max(span.1)))
}

impl Layouter<'_> {
    /// Lay out the contents of a multi-column container (`b` is a block
    /// container with `column-count` or `column-width`); returns their
    /// height. `cb` is its content box.
    pub(crate) fn layout_multicol(&mut self, b: &mut LayoutBox, cb: &Cb) -> f32 {
        let (mut h, misplaced, empty_first, too_many) = self.layout_multicol_pass(b, cb, false, false);
        if too_many {
            return self.layout_multicol_pass(b, cb, false, true).0;
        }
        if empty_first {
            // Nothing fitted in the space left in the enclosing column:
            // start at the next one.
            let (h2, _, _, too_many) = self.layout_multicol_pass(b, cb, true, false);
            h = if too_many { self.layout_multicol_pass(b, cb, false, true).0 } else { h2 };
        }
        if !misplaced.is_empty() && !self.column_retry {
            // Nested multi-column containers did not start where assumed
            // (content before them was pushed): lay out again with the
            // space they really got.
            self.column_retry = true;
            let before = self.column_rooms.len();
            self.column_rooms.extend(misplaced);
            let (h2, _, empty_first, too_many) = self.layout_multicol_pass(b, cb, false, false);
            h = if too_many {
                self.layout_multicol_pass(b, cb, false, true).0
            } else if empty_first {
                self.layout_multicol_pass(b, cb, true, false).0
            } else {
                h2
            };
            self.column_rooms.truncate(before);
            self.column_retry = false;
        }
        h
    }

    fn layout_multicol_pass(&mut self, b: &mut LayoutBox, cb: &Cb, restart: bool, unbroken: bool) -> (f32, Vec<(rabbithole_dom::NodeId, f32)>, bool, bool) {
        // (Fragments in an enclosing flow are placed again after this.)
        b.col_pieces = None;
        let style = b.style.clone();
        let avail_w = cb.width;
        let gap = used_gap(&style, avail_w);
        let (n, w) = used_columns(style.column_count, style.column_width, avail_w, gap);
        let rtl = style.direction == rabbithole_style::Direction::Rtl;
        let x0 = if rtl { cb.x + avail_w - w } else { cb.x };
        let step = column_step(n, avail_w, gap) * if rtl { -1.0 } else { 1.0 };
        // The height available to the columns: a definite height, else the
        // maximum height.
        let pb_v = crate::block::vertical_extras(&style);
        let max_h = self.clamp_height(&style, f32::INFINITY, None, pb_v);
        let avail_h = cb.height.or(max_h.is_finite().then_some(max_h));
        let content_y = b.content_rect.y;
        // A fieldset's rendered legend is not in its columns (HTML §15.3.12:
        // the multi-column layout applies to its anonymous content box).
        if let Some(legend) = self.rendered_legend(b) {
            if !b.children[legend].style.column_span_all {
                let mut st = (*b.children[legend].style).clone();
                st.column_span_all = true;
                b.children[legend].style = std::rc::Rc::new(st);
            }
        }
        // Broken by an enclosing multi-column container whose columns
        // have a known height: rows of columns, the first in the space
        // left in the enclosing column (CSS Multicol 1 §8.1).
        let outer_frame = self.column_frame.take();
        let nested_frame = outer_frame.filter(|_| style.column_height.is_none() && style.column_wrap != 2 && !has_spanner(b));
        let first_row = nested_frame.filter(|_| !unbroken).and_then(|(y, h, _)| {
            let room = if restart {
                h
            } else if let Some(&(_, r)) = b.node.and_then(|n| self.column_rooms.iter().rev().find(|e| e.0 == n)) {
                r
            } else {
                let used = (content_y - y).rem_euclid(h.max(1.0));
                if h - used < EPS { h } else { h - used }
            };
            // (A definite height that fits is not broken.)
            match cb.height {
                Some(ch) if ch <= room + EPS => None,
                _ => Some(room),
            }
        });
        // This container's own columns frame its nested ones when their
        // height is known before balancing.
        self.column_frame = if style.column_fill_auto && !has_spanner(b) {
            style.column_height.or(avail_h).filter(|h| *h > 0.0).map(|h| (content_y, h, if style.column_height.is_some() { u32::MAX } else { n }))
        } else {
            None
        };
        // The flow: the contents laid out as one column.
        let saved = b.content_rect;
        b.content_rect.x = x0;
        b.content_rect.w = w;
        let mut local = Bfc::new();
        let flow_cb = Cb { x: x0, width: w, height: cb.height };
        self.saw_columns = true;
        let in_columns = std::mem::replace(&mut self.in_column_flow, true);
        let h = match b.formatting {
            Formatting::Inline => self.layout_inline(b, &flow_cb, &mut local),
            _ => self.layout_block_children_of(b, &flow_cb, &mut local),
        };
        self.in_column_flow = in_columns;
        let total = if local.is_empty() { h } else { h.max(local.max_bottom() - content_y) };
        b.content_rect.x = saved.x;
        b.content_rect.w = saved.w;
        let mut deltas = std::collections::VecDeque::new();
        if has_spanner(b) {
            spanner_widths(self, b, &Cb { x: cb.x, width: avail_w, height: cb.height }, &mut deltas);
        }
        // `column-wrap: auto` wraps when the columns have a height.
        self.column_frame = outer_frame;
        let wrap = match style.column_wrap {
            1 => false,
            2 => true,
            _ => style.column_height.is_some(),
        } || first_row.is_some();
        let column_height = style.column_height.or(first_row.and(nested_frame).map(|f| f.1));
        // The enclosing columns left from where this one starts.
        let columns_left = nested_frame.map_or(usize::MAX, |(y, h, count)| (count as usize).saturating_sub(((content_y - y) / h.max(1.0) + 1e-4).floor().max(0.0) as usize));
        let row_gap = if first_row.is_some() || style.row_gap_normal { 0.0 } else { style.row_gap.resolve_or_zero(cb.height.unwrap_or(0.0)).max(0.0) };
        // (Inside an enclosing flow its columns end where those do.)
        // (A keyword `max-height` limits them too.)
        let sequential = style.column_fill_auto && avail_h.is_none() && style.max_height.is_auto() && !wrap && first_row.is_none() && !in_columns;
        let params = FlowParams { y0: content_y, total, n, fill_auto: style.column_fill_auto, avail: avail_h, step, trim: style.margin_trim, column_height, wrap, row_gap, first_row, definite: cb.height.is_some(), sequential };
        let (rows, end, misplaced, violated_first) = fragment_flow(b, deltas, params);
        b.columns = crate::tree::ColumnRows { step: step as f32, rows: rows.iter().map(|r| (r.top, r.used as u32)).collect() };
        let mut rules = Vec::new();
        if crate::gap_rules::has_rules(&style) && !rows.is_empty() {
            // Rows that wrapped one into the next form a grid of columns;
            // spanners (and the enclosing columns of a broken box) part
            // them.
            // With `column-rule-break: none` the column rules run behind
            // the spanners too.
            let through = !wrap && first_row.is_none() && crate::gap_rules::breaks_nowhere(&style);
            let together = |p: &RowOut, q: &RowOut| through || wrap && first_row.is_none() && (q.top - p.top - p.height - row_gap).abs() < 0.5;
            for group in rows.chunk_by(together) {
                let mut above = None;
                let count = group.iter().map(|r| if wrap { r.used.min(n as usize) } else { r.used }).max().unwrap_or(0).max(n as usize);
                let cols: Vec<(f32, f32)> = (0..count).map(|k| ((k as f64 * step.abs()) as f32, w)).collect();
                let tracks: Vec<(f32, f32)> = group
                    .iter()
                    .map(|r| {
                        // The rules of a last row (after the last spanner)
                        // reach the container's content end (CSSWG issue
                        // 2309).
                        let h = match cb.height {
                            Some(ch) if first_row.is_none() && (r.top + r.height - end).abs() < EPS => r.height.max(content_y + ch - r.top),
                            _ => r.height,
                        };
                        let bottom = r.top + h.max(0.0);
                        let top = above.filter(|_| through).unwrap_or(r.top);
                        above = Some(bottom);
                        (top - content_y, bottom - top)
                    })
                    .collect();
                let used: Vec<usize> = group.iter().map(|r| r.used).collect();
                let painted = crate::gap_rules::multicol(&style, &cols, &tracks, &used, (x0, content_y), w, step < 0.0);
                // (No row rules where only a spanner parts the rows.)
                rules.extend(painted.into_iter().filter(|r| !through || r.edge == 3));
            }
        }
        b.col_rules = (!rules.is_empty()).then(|| Box::new(rules));
        let mut row_list: Vec<(f32, f32)> = rows.iter().map(|r| (r.top, r.height)).collect();
        if let (Some(h0), Some((_, colh, _)), Some(ch)) = (first_row, nested_frame, cb.height) {
            // A definite height is broken at the enclosing column ends
            // whatever its content.
            row_list.clear();
            let (mut top, mut h) = (content_y, h0);
            while top < content_y + ch - EPS {
                let piece = h.min(content_y + ch - top);
                row_list.push((top, piece));
                top += piece;
                h = colh;
            }
        }
        // Did nothing fit in a first row shorter than the enclosing
        // columns?
        let empty_first = match (first_row, nested_frame) {
            (Some(h0), Some((_, colh, _))) if !restart && h0 < colh - EPS => violated_first || !has_content_in(b, content_y, content_y + h0) || overflows(b, content_y + h0),
            _ => false,
        };
        // More rows than enclosing columns left: not broken, what does not
        // fit overflows the enclosing column as a whole.
        let too_many = first_row.is_some() && row_list.len() > columns_left;
        b.column_groups = if self.in_column_flow && b.flow == Flow::InFlow && first_row.is_none() && style.height.is_auto()
            && !b.clips && !b.wm_wrapper && !style.contain_size && !row_list.is_empty() && independent_spanner_rows(b, &mut row_list)
        {
            Some(Box::new(ColumnGroups::Rows(ColRows { rows: row_list, break_before: false, room: None })))
        } else {
            first_row
                .filter(|_| !too_many && (row_list.len() > 1 || restart || (!row_list.is_empty() && has_positioned_fragments(b, false))))
                .map(|room| Box::new(ColumnGroups::Rows(ColRows { rows: row_list, break_before: restart, room: Some(room) })))
        };
        ((end - content_y).max(0.0), misplaced, empty_first, too_many)
    }
}

impl Layouter<'_> {
    /// The index of a fieldset's rendered legend among its children.
    fn rendered_legend(&self, b: &LayoutBox) -> Option<usize> {
        let node = b.node?;
        if b.formatting != Formatting::Block || self.ctx.doc.tag(node) != Some("fieldset") {
            return None;
        }
        let i = b.children.iter().position(|c| c.flow == Flow::InFlow && c.pseudo.is_none())?;
        let legend = b.children[i].node.is_some_and(|n| self.ctx.doc.tag(n) == Some("legend"));
        legend.then_some(i)
    }
}

struct FlowParams {
    y0: f32,
    total: f32,
    n: u32,
    fill_auto: bool,
    avail: Option<f32>,
    step: f64,
    /// The container's `margin-trim`.
    trim: u8,
    /// `column-height` (Multicol 2), whether columns wrap into rows, and
    /// the gap between rows.
    column_height: Option<f32>,
    wrap: bool,
    row_gap: f32,
    /// The height of the first row's columns, when shorter (see
    /// [`Geometry::first`]).
    first_row: Option<f32>,
    /// The container has a definite height.
    definite: bool,
    /// `column-fill: auto` with nothing that limits the column height.
    sequential: bool,
}

/// Choose the column heights of a laid out flow (the contents of `root`)
/// and move its pieces into columns; returns the rows of columns.
/// Does anything of the flow of `b` lie between `lo` and `hi`?
fn has_content_in(b: &LayoutBox, lo: f32, hi: f32) -> bool {
    let within = |r: &Rect| r.h > 0.0 && r.y < hi - EPS && r.bottom() > lo + EPS;
    b.lines.iter().any(|l| within(&l.rect))
        || b.children.iter().any(|c| {
            (c.flow == Flow::InFlow || c.flow.is_float())
                && match &c.col_pieces {
                    Some(p) => p.pieces.iter().any(|q| within(&q.rect)),
                    None => within(&c.rect),
                }
        })
}

/// Does an unbreakable piece of the flow of `b` that starts above `end`
/// overflow it?
fn overflows(b: &LayoutBox, end: f32) -> bool {
    let over = |r: &Rect| r.h > 0.0 && r.y < end - EPS && r.bottom() > end + EPS;
    b.lines.iter().any(|l| over(&l.rect)) || b.children.iter().any(|c| (c.flow == Flow::InFlow || c.flow.is_float()) && c.col_pieces.is_none() && over(&c.rect))
}

fn fragment_flow(root: &mut LayoutBox, deltas: std::collections::VecDeque<f32>, p: FlowParams) -> (Vec<RowOut>, f32, Vec<(rabbithole_dom::NodeId, f32)>, bool) {
    let mut collector = Collector { evs: Vec::new(), clipped: Vec::new(), clip_depth: 0, deltas, nested: 0, clones: Vec::new(), margins: Vec::new() };
    collector.contents(root);
    let evs = collector.evs;
    let mut positioned = Vec::new();
    positioned_extents(root, false, &mut positioned);
    let marks = Marks { insets: clone_insets(&evs, &collector.clones), clipped: collector.clipped, margins: collector.margins, positioned };
    let n = p.n.max(1) as usize;
    let floor = |h: f32| h.max(1.0);
    let mut struts = vec![0.0f32; evs.len()];
    let mut locked = vec![false; evs.len()];
    let mut sets: Vec<Set> = Vec::new();
    let mut spans: Vec<(usize, f32)> = Vec::new();
    let mut rows: Vec<RowOut> = Vec::new();
    let mut off = 0.0f32;
    // Document position where the next row (or spanner) goes, and the
    // strip position where the next set's content starts.
    let mut phys = p.y0;
    // The bottom margin of the last spanner, collapsing with the top
    // margin of a following spanner.
    let mut pending_mb = 0.0f32;
    let mut strip_start = p.y0;
    let mut violated_first = false;
    // Rows of `column-height` columns are shared with the spanners: how
    // much of the current row is used, and where that was last measured
    // (CSS Multicol 2 §7).
    let row_height = p.column_height.filter(|h| p.wrap && p.first_row.is_none() && *h > 0.0);
    let mut row_used = 0.0f32;
    let mut measured = p.y0;
    let mut a = 0;
    loop {
        let b = (a..evs.len()).find(|&i| matches!(evs[i], Ev::Span { .. })).unwrap_or(evs.len());
        let last = b == evs.len();
        // The set's extent in the strip: up to the spanner's margin edge.
        let strip_end = match evs.get(b) {
            Some(Ev::Span { top, mt, .. }) => top - mt.max(0.0),
            _ => p.y0 + p.total,
        };
        let y0 = strip_start + off;
        let total = (strip_end - strip_start).max(0.0);
        // (After a spanner, positioned boxes alone need columns too.)
        let has_content = evs[a..b].iter().any(|e| !matches!(e, Ev::End { .. }))
            || a > 0 && marks.positioned.iter().any(|p| p.0 >= strip_start - EPS && p.0 <= strip_end + EPS);
        let rows_before = rows.len();
        if has_content {
            phys += std::mem::take(&mut pending_mb);
            // A spanner that used up the row ends it.
            let rest = row_height.and_then(|h| {
                row_used += phys - measured;
                if row_used >= h - EPS {
                    row_used = 0.0;
                }
                (row_used > EPS).then(|| h - row_used)
            });
            // The height left for the last row of a container with a
            // height limit.
            let room = p.avail.map(|h| (p.y0 + h - phys).max(0.0));
            // (Wrapping columns are as tall as `column-height`, else as the
            // container.)
            // Filled in order with no height to fill up to, the last set
            // is one column as tall as its content (Multicol 1 §7.1). Forced
            // breaks still start columns: those are left to balancing.
            let whole = (last && p.sequential && !evs[a..].iter().any(|e| matches!(e, Ev::Start { forced: true, .. } | Ev::Leaf { forced: true, .. }))).then(|| {
                evs[a..].iter().enumerate().fold(total, |m, (i, e)| match *e {
                    Ev::Leaf { bottom, .. } | Ev::End { bottom, .. } if !marks.clipped[a + i] => m.max(bottom + off - y0),
                    _ => m,
                })
            });
            let fixed = if p.column_height.is_some() { p.column_height } else if last && (p.fill_auto || p.wrap) { room.or(whole) } else { None };
            let cap = if last { room } else { None };
            // (Only the first set of a broken multicol starts in the space
            // left in the enclosing fragmentainer.)
            let first = p.first_row.filter(|_| a == 0 && p.wrap).or(rest);
            // Columns before a spanner are balanced, in what is left of
            // the row when they fit.
            let balanced = row_height.filter(|_| !last).and_then(|h| {
                let (h, plan) = choose_height(&evs, &marks, a, b, y0, phys, total, n, None, Some(rest.unwrap_or(h)), off, None);
                (plan.used <= n && !plan.violated).then_some((h, plan))
            });
            let before_spanner = row_height.is_some() && !last;
            let fits_row = balanced.is_some();
            let first = first.filter(|_| !fits_row);
            let (colh, plan) = balanced.unwrap_or_else(|| match first {
                // Balanced, and all in the first row: balance in it.
                Some(h0) if !p.fill_auto => {
                    let (h, plan) = choose_height(&evs, &marks, a, b, y0, phys, total, n, None, Some(h0), off, None);
                    // (Nothing unbreakable may overflow the first row.)
                    let tallest = evs[a..b].iter().fold(0.0f32, |m, e| match *e {
                        Ev::Leaf { top, bottom, .. } => m.max(bottom - top),
                        Ev::Start { h, avoid_inside: true, .. } | Ev::Start { h, solid: true, .. } => m.max(h),
                        _ => m,
                    });
                    if plan.used <= n && tallest <= h0 + EPS { (h, plan) } else { choose_height(&evs, &marks, a, b, y0, phys, total, n, fixed, cap, off, first) }
                }
                _ => choose_height(&evs, &marks, a, b, y0, phys, total, n, fixed, cap, off, first),
            });
            let first = first.filter(|_| p.fill_auto || before_spanner || plan.used > n);
            // (Breaking against `avoid`, orphans or widows in a shorter first
            // row: better start at the next enclosing fragmentainer.)
            violated_first |= first.is_some() && (plan.violated || plan.orphaned);
            let colh = if fixed.is_some() && !fits_row { floor(colh) } else { colh };
            let per_row = if p.wrap { n } else { usize::MAX };
            let g = Geometry { first, y0, colh: floor(colh), lift: y0 - phys, step: p.step, per_row, row_gap: p.row_gap };
            let used = plan.used.max(1);
            let count = if p.wrap { used.div_ceil(n) } else { 1 };
            // With wrapping rows and `column-fill: balance`, the last row
            // is balanced (Multicol 2 §7).
            let split = (count > 1 && (!p.fill_auto || before_spanner)).then(|| {
                let k = (count - 1) * n;
                let mut o = off;
                let j = (a..b).find(|&i| {
                    o += plan.struts[i];
                    evs[i].top().is_some_and(|t| g.col(t + o) >= k)
                });
                (j, k)
            });
            match split {
                Some((Some(j), k)) if j > a => {
                    for i in a..j {
                        struts[i] += plan.struts[i];
                        locked[i] |= plan.locked[i];
                    }
                    let f = g.start(k);
                    sets.push(Set { first: a, end: j, g, flow_end: f });
                    for r in 0..count - 1 {
                        let h = g.height(r * n);
                        rows.push(RowOut { top: phys, height: h, used: (used - r * n).min(n) });
                        phys += h + p.row_gap;
                    }
                    let off_j = off + plan.struts[a..j].iter().sum::<f32>();
                    let rest = (strip_end + plan.off - f).max(0.0);
                    let (h2, plan2) = choose_height(&evs, &marks, j, b, f, phys, rest, n, None, Some(colh), off_j, None);
                    for i in j..b {
                        struts[i] += plan2.struts[i];
                        locked[i] |= plan2.locked[i];
                    }
                    let g2 = Geometry { first: None, y0: f, colh: floor(h2), lift: f - phys, step: p.step, per_row, row_gap: p.row_gap };
                    off = plan2.off;
                    sets.push(Set { first: j, end: b, g: g2, flow_end: if last { f32::INFINITY } else { strip_end + off } });
                    // (A row of `column-height` columns, or of a broken box
                    // of definite height, keeps the full height unless a
                    // spanner cuts it short.)
                    let full = row_height.or(p.column_height.filter(|_| p.definite));
                    let height = full.filter(|_| !before_spanner).unwrap_or(h2);
                    rows.push(RowOut { top: phys, height, used: plan2.used.clamp(1, n) });
                    phys += height;
                }
                // The last row holds only what is left of boxes that
                // started before it: balance that.
                Some((None, k)) if p.column_height.is_none() && strip_end + plan.off > g.start(k) + EPS => {
                    for i in a..b {
                        struts[i] += plan.struts[i];
                        locked[i] |= plan.locked[i];
                    }
                    off = plan.off;
                    let (f, end) = (g.start(k), strip_end + off);
                    sets.push(Set { first: a, end: b, g, flow_end: f });
                    for r in 0..count - 1 {
                        let h = g.height(r * n);
                        rows.push(RowOut { top: phys, height: h, used: n });
                        phys += h + p.row_gap;
                    }
                    let h2 = floor(((end - f) / n as f32).min(colh));
                    let g2 = Geometry { first: None, y0: f, colh: h2, lift: f - phys, step: p.step, per_row, row_gap: p.row_gap };
                    sets.push(Set { first: b, end: b, g: g2, flow_end: if last { f32::INFINITY } else { end } });
                    rows.push(RowOut { top: phys, height: h2, used: (((end - f) / h2 - 1e-4).ceil() as usize).clamp(1, n) });
                    phys += h2;
                }
                _ => {
                    for i in a..b {
                        struts[i] += plan.struts[i];
                        locked[i] |= plan.locked[i];
                    }
                    off = plan.off;
                    sets.push(Set { first: a, end: b, g, flow_end: if last { f32::INFINITY } else { strip_end + off } });
                    // (The last row of a broken multicol filled in order
                    // is as tall as its content when that fits.)
                    let content_end = strip_end + plan.off;
                    for r in 0..count {
                        let mut h = if p.wrap { g.height(r * n) } else { colh };
                        if r + 1 == count && p.fill_auto && p.first_row.is_some() && (used - r * n) <= 1 {
                            h = h.min((content_end - g.start(r * n)).max(0.0));
                        }
                        rows.push(RowOut { top: phys, height: h, used: if p.wrap { (used - r * n).min(n) } else { used } });
                        phys += h + if r + 1 < count { p.row_gap } else { 0.0 };
                    }
                }
            }
        }
        if let Some(row) = rows.last().filter(|_| row_height.is_some() && rows.len() > rows_before) {
            if rows.len() - rows_before > 1 {
                row_used = 0.0;
            }
            row_used += row.height;
            measured = phys;
        }
        let Some(Ev::Span { top, h, mut mt, mut mb, delta }) = evs.get(b).copied() else { break };
        // `margin-trim` on the container trims a spanner's margins at its
        // block start / end (CSS Box 4 §3.3).
        if p.trim & rabbithole_style::MARGIN_TRIM_BLOCK_START != 0 && spans.is_empty() && rows.iter().all(|r| r.height <= 0.0) {
            mt = 0.0;
        }
        // (Any box after it counts, an empty block too.)
        if p.trim & rabbithole_style::MARGIN_TRIM_BLOCK_END != 0 && !evs[b + 1..].iter().any(|e| matches!(e, Ev::Leaf { .. } | Ev::Span { .. } | Ev::Start { .. })) {
            mb = 0.0;
        }
        // The spanner, across the container below the row.
        let sp_top = phys + std::mem::take(&mut pending_mb).max(mt.max(0.0));
        spans.push((b, sp_top - top));
        phys = sp_top + h;
        pending_mb = mb.max(0.0);
        // The flow after it moves by its change of height.
        if b + 1 < evs.len() {
            struts[b + 1] += delta;
        }
        off += delta;
        strip_start = top - delta + h + mb.max(0.0);
        a = b + 1;
    }
    phys += pending_mb;
    if sets.is_empty() {
        // (Spanners only.)
        let g = Geometry { first: None, y0: p.y0, colh: 1.0, lift: 0.0, step: p.step, per_row: usize::MAX, row_gap: 0.0 };
        let mut mover = Mover { evs: &evs, insets: &marks.insets, minimum: None, struts: &struts, sets: &[], spans: &spans, i: 0, off: 0.0, g, positioned: None, fixed_owner: None, first: None, locked: &locked, lock: None, nested: 0, changed: false, spread: Spread::default(), misplaced: Vec::new() };
        let _ = mover.contents(root);
        return (rows, phys, mover.misplaced, violated_first);
    }
    let g = sets[0].g;
    let mut mover = Mover { evs: &evs, insets: &marks.insets, minimum: None, struts: &struts, sets: &sets, spans: &spans, i: 0, off: 0.0, g, positioned: None, fixed_owner: None, first: None, locked: &locked, lock: None, nested: 0, changed: false, spread: Spread::default(), misplaced: Vec::new() };
    let _ = mover.contents(root);
    (rows, phys, mover.misplaced, violated_first)
}

/// The column height of one column set (events `a..b`, flow from `y0`,
/// `total` tall, the row at document position `phys`), with its plan.
#[allow(clippy::too_many_arguments)]
fn choose_height(evs: &[Ev], marks: &Marks, a: usize, b: usize, y0: f32, phys: f32, total: f32, n: usize, fixed: Option<f32>, cap: Option<f32>, off: f32, first: Option<f32>) -> (f32, Plan) {
    // (A shorter first row: rows of `n` columns.)
    let per_row = if first.is_some() { n } else { usize::MAX };
    let geom = |h: f32| Geometry { first: first.map(|f| f.max(1.0)), y0, colh: h.max(1.0), lift: y0 - phys, step: 0.0, per_row, row_gap: 0.0 };
    if let Some(h) = fixed {
        return (h.max(0.0), paginate(evs, marks, a, b, &geom(h), off));
    }
    // Balance: the smallest height that fits the set in `n` columns,
    // starting from the average (never shorter than an unbreakable piece)
    // and growing by the least amount that avoids a break taken.
    let tallest = evs[a..b].iter().fold(0.0f32, |m, e| match *e {
        Ev::Leaf { top, bottom, .. } => m.max(bottom - top),
        Ev::Start { h, avoid_inside: true, .. } | Ev::Start { h, solid: true, .. } => m.max(h),
        _ => m,
    });
    let cap = cap.unwrap_or(f32::INFINITY);
    // (Content overflowing its boxes counts in the flow's extent.)
    // (Not what a clipping box hides.)
    let bottom = (a..b).filter(|&i| !marks.clipped.get(i).copied().unwrap_or(false)).fold(f32::MIN, |m, i| match evs[i] {
        Ev::Leaf { bottom, .. } | Ev::End { bottom, .. } => m.max(bottom),
        _ => m,
    });
    let total_before_overflow = total;
    let total = total.max(bottom + off - y0);
    // Positioned boxes are fragmented with the columns and take part in
    // balancing them.
    let lo = y0 - off;
    let extent = total_before_overflow;
    let reach = marks.positioned.iter().filter(|p| p.0 >= lo - EPS && p.0 <= lo + extent + EPS).fold(0.0f32, |m, p| m.max(p.1 - lo));
    let mut h = (total / n as f32).max(reach / n as f32).max(tallest).max(0.0).min(cap);
    let mut plan = paginate(evs, marks, a, b, &geom(h), off);
    let mut rounds = 0;
    // (A break against `break-*: avoid`, `orphans` or `widows` is also
    // avoided when a taller column can.)
    while (plan.used > n || ((plan.violated || plan.orphaned || plan.stretch) && h < total)) && plan.shortfall.is_finite() && h < cap && rounds < 64 {
        rounds += 1;
        h = (h + plan.shortfall.max(0.05)).min(cap);
        plan = paginate(evs, marks, a, b, &geom(h), off);
    }
    if plan.used > n && h < total && h < cap && rounds >= 64 {
        h = total.min(cap);
        plan = paginate(evs, marks, a, b, &geom(h), off);
    }
    // A forced break can leave unused space before a stretch of
    // freely fragmentable content. There is then no soft breakpoint
    // to supply a shortfall. Bracket a fitting height, if one exists,
    // before refining it at layout precision. An excess of mandatory
    // breaks cannot be remedied by making the columns taller.
    let upper = total.min(cap);
    if plan.used > n && !plan.shortfall.is_finite() && first.is_none() && upper.is_finite() && upper > h + EPS
        && evs[a..b].iter().any(|e| matches!(e, Ev::Start { forced: true, .. } | Ev::Leaf { forced: true, .. }))
    {
        let fit = paginate(evs, marks, a, b, &geom(upper), off);
        if fit.used > n && upper < total {
            // A constrained set can overflow into additional columns.
            return (upper, fit);
        }
        if fit.used <= n {
            // Within one arrangement of forced breaks, the overflow
            // varies linearly with column height. Interpolating finds
            // the fit in one trial in the common case. Bisect if the
            // break arrangement changes or the estimate stops moving.
            let overflow = |plan: &Plan, height: f32| {
                let mut shift = off - y0;
                let mut end = 0.0f32;
                for i in a..b {
                    shift += plan.struts[i];
                    if !marks.clipped.get(i).copied().unwrap_or(false) {
                        if let Ev::Leaf { bottom, .. } | Ev::End { bottom, .. } = evs[i] {
                            end = end.max(bottom + shift);
                        }
                    }
                }
                end - height * n as f32
            };
            let mut low = h;
            let mut excess = overflow(&plan, low);
            h = upper;
            plan = fit;
            let mut spare = -overflow(&plan, h);
            for round in 0..20 {
                if h - low < EPS || spare.abs() < EPS {
                    break;
                }
                let estimate = low + (h - low) * excess / (excess + spare);
                let mid = if round % 2 == 0 && estimate > low + EPS && estimate < h - EPS {
                    estimate
                } else {
                    low + (h - low) * 0.5
                };
                if mid <= low || mid >= h {
                    break;
                }
                let trial = paginate(evs, marks, a, b, &geom(mid), off);
                if trial.used <= n {
                    spare = -overflow(&trial, mid);
                    h = mid;
                    plan = trial;
                } else {
                    excess = overflow(&trial, mid);
                    low = mid;
                }
            }
        }
    }
    (h, plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn used_column_count_and_width() {
        assert_eq!(used_columns(Some(3), None, 320.0, 10.0), (3, 100.0));
        assert_eq!(used_columns(None, Some(100.0), 320.0, 10.0), (3, 100.0));
        assert_eq!(used_columns(None, Some(100.0), 330.0, 10.0), (3, 103.333336));
        assert_eq!(used_columns(Some(2), Some(100.0), 320.0, 10.0), (2, 155.0));
        // Narrower than one column: one column as wide as the space.
        assert_eq!(used_columns(None, Some(500.0), 320.0, 10.0), (1, 320.0));
    }

    fn plain() -> Marks {
        Marks { clipped: Vec::new(), insets: Vec::new(), margins: Vec::new(), positioned: Vec::new() }
    }

    fn leaf(top: f32, bottom: f32) -> Ev {
        Ev::Leaf { top, bottom, forced: false, avoid_before: false, prev: NONE, mt: 0.0, line: None }
    }

    #[test]
    fn pieces_crossing_a_column_end_move_to_the_next_column() {
        let evs = [leaf(0.0, 40.0), leaf(40.0, 80.0), leaf(80.0, 120.0)];
        let plan = paginate(&evs, &plain(), 0, evs.len(), &Geometry { first: None, y0: 0.0, colh: 100.0, lift: 0.0, step: 0.0, per_row: usize::MAX, row_gap: 0.0 }, 0.0);
        assert_eq!(plan.struts, vec![0.0, 0.0, 20.0]);
        assert_eq!(plan.used, 2);
        assert_eq!(plan.shortfall, 20.0);
    }

    #[test]
    fn widows_move_the_break_earlier() {
        let line = |idx: u32, top: f32| Ev::Leaf {
            top,
            bottom: top + 20.0,
            forced: false,
            avoid_before: false,
            prev: NONE,
            mt: 0.0,
            line: Some(LineInfo { idx, count: 5, orphans: 2, widows: 2 }),
        };
        let evs: Vec<Ev> = (0..5).map(|i| line(i, i as f32 * 20.0)).collect();
        // Four lines fit in a 90px column; the last one alone would be a
        // widow: the fourth line moves on too.
        let plan = paginate(&evs, &plain(), 0, evs.len(), &Geometry { first: None, y0: 0.0, colh: 90.0, lift: 0.0, step: 0.0, per_row: usize::MAX, row_gap: 0.0 }, 0.0);
        assert_eq!(plan.struts[3], 30.0);
        assert_eq!(plan.used, 2);
    }

    #[test]
    fn forced_breaks_start_a_new_column() {
        let mut evs = vec![leaf(0.0, 10.0), leaf(10.0, 20.0)];
        if let Ev::Leaf { forced, .. } = &mut evs[1] {
            *forced = true;
        }
        let plan = paginate(&evs, &plain(), 0, evs.len(), &Geometry { first: None, y0: 0.0, colh: 100.0, lift: 0.0, step: 0.0, per_row: usize::MAX, row_gap: 0.0 }, 0.0);
        assert_eq!(plan.struts[1], 90.0);
        assert_eq!(plan.used, 2);
    }
}
