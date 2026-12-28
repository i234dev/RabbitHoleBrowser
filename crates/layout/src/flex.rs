//! Flexbox layout per CSS Flexible Box Layout Module Level 1
//! (<https://www.w3.org/TR/css-flexbox-1/>): §9 "Flex Layout Algorithm".
//!
//! Items are the container's in-flow children (text is already wrapped in
//! anonymous blocks by the builder). Each item is laid out with the normal
//! block machinery (`layout_block`) given a fixed main size, measured, and
//! translated into its final position.

use crate::block::{calc_size_of_inner, is_auto_calc_size, resolve_edges, Cb, Layouter, WidthMode};
use crate::float::Bfc;
use crate::tree::{BoxKind, Flow, LayoutBox};
use rabbithole_style::{AlignMods, AlignPos, BoxSizing, ComputedStyle, ContentDistribution, Direction, Edges, FlexDirection, FlexWrap, ItemAlign, Length, Overflow};

/// Main axis direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Axis {
    Row,
    Column,
}

/// Resolved margins / padding / border of a flex or grid item.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ItemEdges {
    pub margin: Edges<f32>,
    /// Which margins were `auto`.
    pub auto: Edges<bool>,
    pub pb_h: f32,
    pub pb_v: f32,
}

impl ItemEdges {
    pub fn new(style: &ComputedStyle, cbw: f32) -> ItemEdges {
        let pad = resolve_edges(&style.padding, cbw);
        let bw = style.border_width;
        let m = |l: Length| l.resolve(cbw);
        let (ml, mr, mt, mb) = (m(style.margin.left), m(style.margin.right), m(style.margin.top), m(style.margin.bottom));
        ItemEdges {
            margin: Edges {
                top: mt.unwrap_or(0.0),
                right: mr.unwrap_or(0.0),
                bottom: mb.unwrap_or(0.0),
                left: ml.unwrap_or(0.0),
            },
            auto: Edges {
                top: mt.is_none(),
                right: mr.is_none(),
                bottom: mb.is_none(),
                left: ml.is_none(),
            },
            pb_h: pad.left + pad.right + bw.left + bw.right,
            pb_v: pad.top + pad.bottom + bw.top + bw.bottom,
        }
    }

    pub fn pb(&self, axis: Axis) -> f32 {
        match axis {
            Axis::Row => self.pb_h,
            Axis::Column => self.pb_v,
        }
    }
    /// (start, end) margins along `axis`.
    pub fn margins(&self, axis: Axis) -> (f32, f32) {
        match axis {
            Axis::Row => (self.margin.left, self.margin.right),
            Axis::Column => (self.margin.top, self.margin.bottom),
        }
    }
    pub fn autos(&self, axis: Axis) -> (bool, bool) {
        match axis {
            Axis::Row => (self.auto.left, self.auto.right),
            Axis::Column => (self.auto.top, self.auto.bottom),
        }
    }
    pub fn margin_sum(&self, axis: Axis) -> f32 {
        let (a, b) = self.margins(axis);
        a + b
    }
}

/// Resolve a size property (`width`/`height`/`min-*`/`max-*`) to an inner
/// (content-box) size in px. `avail` is the containing block size in that
/// axis (None = indefinite: percentages behave as `auto`).
/// The passes of a flex layout with `visibility: collapse` items (§9.4
/// step 8).
enum CollapsePass<'a> {
    None,
    /// The first pass: collects (child, strut size) of the collapsed items.
    Measure(&'a mut Vec<(usize, f32)>),
    /// The second pass, without the collapsed items.
    Struts(&'a [(usize, f32)]),
}

pub(crate) fn resolve_size(l: Length, avail: Option<f32>, border_box: bool, pb: f32) -> Option<f32> {
    let v = match l {
        Length::Px(v) => v,
        Length::Percent(p) => avail? * p / 100.0,
        // (Its `size` is a content size the caller has to find.)
        Length::Math(_) if rabbithole_style::is_calc_size(l) && rabbithole_style::calc_size_needs_intrinsic(l, avail) => return None,
        Length::Calc(..) | Length::Math(_) => l.resolve(avail?)?,
        _ => return None,
    };
    Some(if border_box { (v - pb).max(0.0) } else { v.max(0.0) })
}

/// The definite size of an item's main size property (None for `auto`
/// and intrinsic sizes).
fn basis_of_size_prop(l: Length, avail: Option<f32>, border_box: bool, pb: f32) -> Option<f32> {
    if rabbithole_style::is_calc_size(l) {
        return None;
    }
    resolve_size(l, avail, border_box, pb)
}

/// Distribute free space between `n` items according to a content
/// distribution keyword. Returns (leading offset, spacing between items).
pub(crate) fn distribute(kind: ContentDistribution, free: f32, n: usize) -> (f32, f32) {
    if n == 0 {
        return (0.0, 0.0);
    }
    let nf = n as f32;
    match kind {
        ContentDistribution::FlexStart | ContentDistribution::Stretch => (0.0, 0.0),
        ContentDistribution::FlexEnd => (free, 0.0),
        ContentDistribution::Center => (free / 2.0, 0.0),
        ContentDistribution::SpaceBetween => {
            if n == 1 || free < 0.0 {
                (0.0, 0.0)
            } else {
                (0.0, free / (nf - 1.0))
            }
        }
        ContentDistribution::SpaceAround => {
            if free < 0.0 {
                (free / 2.0, 0.0)
            } else {
                let s = free / nf;
                (s / 2.0, s)
            }
        }
        ContentDistribution::SpaceEvenly => {
            if free < 0.0 {
                (free / 2.0, 0.0)
            } else {
                let s = free / (nf + 1.0);
                (s, s)
            }
        }
    }
}

/// Per-container working storage of [`Layouter::layout_flex`], pooled on
/// the layouter.
#[derive(Default)]
pub(crate) struct FlexScratch {
    order: Vec<(i32, usize)>,
    items: Vec<FlexItem>,
    lines: Vec<std::ops::Range<usize>>,
    ids: Vec<usize>,
    metrics: Vec<[f32; 3]>,
}

struct FlexItem {
    idx: usize,
    edges: ItemEdges,
    grow: f32,
    shrink: f32,
    /// Flex base size (inner, content-box).
    base: f32,
    /// Hypothetical main size (base clamped by min/max).
    hyp: f32,
    min: f32,
    max: f32,
    /// Used main size (inner).
    main: f32,
    /// Hypothetical cross size (inner) after laying out with the main size.
    cross_hyp: f32,
    /// The used main size is a definite base for the contents'
    /// percentages (§9.8: the container's main size is definite, or the
    /// item's flex basis is).
    main_definite: bool,
    /// Whether the cross size property is `auto` (stretchable).
    cross_auto: bool,
    /// Free cross space shared by auto cross-axis margins (their used values).
    auto_free: f32,
    /// The item is stretched to its line (stretch alignment, auto cross
    /// size, no auto cross margins).
    stretches: bool,
    /// The measuring layout was skipped: lay out in the stretch step.
    must_relayout: bool,
    /// Its measuring layout was not run: `cross_hyp` is remembered.
    remembered: bool,
    /// Resolved `align-self` (flex-relative: `start`/`end`/`self-*` are
    /// mapped to `FlexStart`/`FlexEnd`).
    align: ItemAlign,
    /// `safe` alignment: overflowing items align to the start.
    align_safe: bool,
    /// `last baseline` alignment: the item's group is aligned at the
    /// cross end.
    last_baseline: bool,
    /// The item asks for the last baseline (across a column the group it
    /// joins also depends on its block flow).
    last_preference: bool,
    /// The item sets its own writing mode (an orthogonal flow wrapper).
    orthogonal: bool,
    /// Distance from the margin-box top to the first baseline (row axis).
    ascent: f32,
    /// Distance from the last baseline to the margin-box bottom.
    below: f32,
    frozen: bool,
    /// Final outer main / cross positions relative to the content box.
    main_pos: f32,
    cross_pos: f32,
    /// Margins after auto-margin distribution.
    margin: Edges<f32>,
}

impl FlexItem {
    fn outer_main(&self, axis: Axis) -> f32 {
        self.main + self.edges.pb(axis) + self.margin_sum_axis(axis)
    }
    fn margin_sum_axis(&self, axis: Axis) -> f32 {
        match axis {
            Axis::Row => self.margin.left + self.margin.right,
            Axis::Column => self.margin.top + self.margin.bottom,
        }
    }
    fn outer_cross(&self, axis: Axis) -> f32 {
        let cross_axis = other(axis);
        self.cross_hyp + self.edges.pb(cross_axis) + self.margin_sum_axis(cross_axis)
    }
}

fn other(axis: Axis) -> Axis {
    match axis {
        Axis::Row => Axis::Column,
        Axis::Column => Axis::Row,
    }
}

pub(crate) fn is_scroll_container(style: &ComputedStyle) -> bool {
    // Flex §4.5 and Grid §6.6 use the computed scrollable overflow values,
    // not whether the element clips its painting or currently overflows.
    // `clip`, like `visible`, preserves the content-based automatic minimum.
    let scrollable = |overflow| matches!(overflow, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
    scrollable(style.overflow_x) || scrollable(style.overflow_y)
}

impl<'a> Layouter<'a> {
    /// Lay out the flex items of `b`; returns the content height.
    pub(crate) fn layout_flex(&mut self, b: &mut LayoutBox, cb: &Cb) -> f32 {
        if !b.children.iter().any(|c| c.style.visibility_collapse && c.flow != Flow::Absolute) {
            return self.layout_flex_pass(b, cb, &mut CollapsePass::None);
        }
        // §9.4 step 8 (visibility: collapse): lay out once to learn the
        // cross size of each collapsed item's line, its strut, then again
        // without the collapsed items, whose lines are at least as tall as
        // their struts.
        let limits = self.flex_limits;
        let mut struts = Vec::new();
        self.layout_flex_pass(b, cb, &mut CollapsePass::Measure(&mut struts));
        self.flex_limits = limits;
        self.layout_flex_pass(b, cb, &mut CollapsePass::Struts(&struts))
    }

    fn layout_flex_pass(&mut self, b: &mut LayoutBox, cb: &Cb, pass: &mut CollapsePass) -> f32 {
        // Items pulled over each other by negative margins paint
        // atomically, like inline blocks (CSS Flexbox §5).
        b.grid_items_overlap = crate::grid::negative_item_margins(b);
        // The container's (min, max) content heights when its height is
        // indefinite (set by `layout_block` just before this call).
        let limits = self.flex_limits.take();
        let style = b.style.clone();
        let axis = match style.flex_direction {
            FlexDirection::Row | FlexDirection::RowReverse => Axis::Row,
            FlexDirection::Column | FlexDirection::ColumnReverse => Axis::Column,
        };
        let dir_reverse = matches!(style.flex_direction, FlexDirection::RowReverse | FlexDirection::ColumnReverse);
        // Right-to-left rows start at the right; right-to-left columns
        // have their cross start at the right.
        let rtl = style.direction == Direction::Rtl;
        let reverse_main = dir_reverse ^ (axis == Axis::Row && rtl);
        let wrap_reverse = style.flex_wrap == FlexWrap::WrapReverse;
        // `left`/`right` name physical sides along a horizontal axis, and
        // line-left / line-right along a vertical inline axis (Align 3 §5.1).
        let physical = match (axis, style.writing_mode) {
            (Axis::Row, rabbithole_style::WritingMode::SidewaysLr) => Some(!reverse_main),
            (Axis::Row, _) => Some(reverse_main),
            // A column's block axis is horizontal in vertical writing modes.
            (Axis::Column, rabbithole_style::WritingMode::VerticalRl) => Some(!dir_reverse),
            (Axis::Column, rabbithole_style::WritingMode::VerticalLr | rabbithole_style::WritingMode::SidewaysLr) => Some(dir_reverse),
            _ => None,
        };
        let justify = flex_relative(style.justify_content, rabbithole_style::AlignMods::of_content(style.justify_content, style.justify_content_flags), dir_reverse, physical);
        let align_content = flex_relative(style.align_content, rabbithole_style::AlignMods::of_content(style.align_content, style.align_content_flags), wrap_reverse, None);
        let cbw = cb.width;
        let content_x = b.content_rect.x;
        let content_y = b.content_rect.y;
        let (mut avail_main, avail_cross) = match axis {
            Axis::Row => (Some(cbw), cb.height),
            Axis::Column => (cb.height, Some(cbw)),
        };
        let gap_main = match axis {
            Axis::Row => style.column_gap.resolve_or_zero(cbw),
            Axis::Column => style.row_gap.resolve_or_zero(cb.height.unwrap_or(0.0)),
        };
        let gap_cross = match axis {
            Axis::Row => style.row_gap.resolve_or_zero(cb.height.unwrap_or(0.0)),
            Axis::Column => style.column_gap.resolve_or_zero(cbw),
        };

        // Working storage, reused across containers (nested containers
        // take their own).
        let FlexScratch { mut order, mut items, mut lines, mut ids, metrics: mut line_metrics } = self.flex_scratch.pop().unwrap_or_default();
        order.clear();
        items.clear();
        lines.clear();
        ids.clear();
        line_metrics.clear();
        // §9.1 collect items in order-modified document order.
        for (i, c) in b.children.iter_mut().enumerate() {
            match c.flow {
                Flow::Absolute => {
                    c.static_pos = (content_x, content_y);
                    c.static_align = None;
                }
                // Collapsed items are left out of the second pass.
                _ if c.style.visibility_collapse && matches!(pass, CollapsePass::Struts(_)) => {
                    c.translate(content_x - c.rect.x, content_y - c.rect.y);
                }
                _ => order.push((c.style.order, i)),
            }
        }
        order.sort_by_key(|&(o, i)| (o, i));

        // The cross size of the single line of a container with a definite
        // cross size, which stretched items take (§9.8).
        let stretch_line = if !is_multi_line(&style) { avail_cross } else { None };
        // §9.2 determine flex base size and hypothetical main size.
        items.reserve(order.len());
        for &(_, idx) in &order {
            let item = self.measure_flex_item(b, idx, axis, cbw, cb.height, avail_main, stretch_line, &style);
            items.push(item);
        }

        // §9.3 collect into flex lines: ranges of `ids` (the item indices
        // in order).
        ids.extend(0..items.len());
        let wraps = is_multi_line(&style);
        // A column container with an indefinite height breaks lines at its
        // maximum height (§9.2 step 2).
        let break_main = avail_main.or_else(|| limits.map(|(_, max)| max).filter(|m| m.is_finite()));
        if !wraps || break_main.is_none() {
            lines.push(0..items.len());
        } else {
            let outers: Vec<f32> = items.iter().map(|it| it.hyp + it.edges.pb(axis) + it.edges.margin_sum(axis)).collect();
            let mut avail = break_main.unwrap_or(f32::INFINITY);
            if style.flex_wrap_balance && outers.len() > 1 {
                avail = balanced_width(&outers, gap_main, avail, style.flex_line_count);
            }
            break_line_ranges(&outers, gap_main, avail, &mut lines);
        }

        // §9.2 step 3: an indefinite column container is as tall as its
        // largest line of hypothetical sizes, clamped by min/max-height;
        // its items then flex within that size.
        if avail_main.is_none() {
            if let Some((min, max)) = limits {
                let longest = lines
                    .iter()
                    .map(|r| &ids[r.clone()])
                    .map(|line| line.iter().map(|&i| items[i].hyp + items[i].edges.pb(axis) + items[i].edges.margin_sum(axis)).sum::<f32>() + gap_main * line.len().saturating_sub(1) as f32)
                    .fold(0.0f32, f32::max);
                let clamped = longest.clamp(min, max);
                // Shorter lines flex within the container's size too.
                if (clamped - longest).abs() > 0.01 || lines.len() > 1 {
                    avail_main = Some(clamped);
                }
            }
        }

        // §9.7 resolve flexible lengths per line.
        for r in &lines {
            self.resolve_flexible_lengths(&mut items, &ids[r.clone()], axis, avail_main, gap_main);
        }

        // §9.4 cross size: lay out every item with its used main size.
        // A stretched row item whose contents depend on a definite height
        // is laid out again with its line's height, so its measured height
        // is remembered from the previous layout instead of measuring the
        // subtree again (nested containers would otherwise be laid out
        // twice per level on every layout).
        for it in items.iter_mut() {
            let child = &b.children[it.idx];
            // Inside a relayout for definiteness the second one below is
            // not run: a single line of a definite height already knows
            // its items' stretched size (§9.8).
            if axis == Axis::Row && it.stretches && child.kind != BoxKind::Image && self.definite_relayouts > 0 && !is_multi_line(&b.style) && depends_on_definite_height(child) {
                if let Some(line) = cb.height {
                    let (min, max) = self.height_limits(&child.style, cb.height, it.edges.pb_v);
                    let inner = (line - it.edges.pb_v - it.edges.margin_sum(Axis::Column)).max(0.0).min(max).max(min);
                    self.layout_flex_item(b, it, axis, cbw, cb.height, Some(inner));
                    continue;
                }
            }
            let by_percentage = axis == Axis::Row && it.stretches && child.kind != BoxKind::Image && self.definite_relayouts == 0 && depends_on_definite_height(child);
            if by_percentage || axis == Axis::Row && it.stretches && self.may_remember_measure() && column_with_growing_items(child) {
                let key = MeasureKey { column: false, size: Some(it.main), cbw, cbh: cb.height, ortho_scroller: self.ortho_scroller };
                if let Some(m) = child.flex_measure.as_deref().filter(|m| m.key == key) {
                    it.cross_hyp = m.cross;
                    it.ascent = m.ascent;
                    it.must_relayout = by_percentage;
                    it.remembered = true;
                    continue;
                }
                self.layout_flex_item(b, it, axis, cbw, cb.height, None);
                Measured { key, cross: it.cross_hyp, ascent: it.ascent }.keep(&mut b.children[it.idx]);
            } else {
                self.layout_flex_item(b, it, axis, cbw, cb.height, None);
            }
        }

        // Line cross sizes.
        let single_definite = lines.len() == 1 && avail_cross.is_some() && !wraps;
        // Per line: cross size, first-baseline ascent, last-baseline
        // distance to the bottom (one allocation).
        line_metrics.reserve(lines.len());
        for r in &lines {
            let line = &ids[r.clone()];
            let mut max_asc: f32 = 0.0;
            let mut max_desc: f32 = 0.0;
            let mut max_outer: f32 = 0.0;
            // The `last baseline` group shares the last baselines.
            let (mut last_above, mut last_below) = (0.0f32, 0.0f32);
            for &i in line {
                let it = &items[i];
                let outer = it.outer_cross(axis);
                if participates_in_baseline(it, axis) {
                    if it.last_baseline {
                        last_below = last_below.max(it.below);
                        last_above = last_above.max(outer - it.below);
                    } else {
                        max_asc = max_asc.max(it.ascent);
                        max_desc = max_desc.max(outer - it.ascent);
                    }
                } else {
                    max_outer = max_outer.max(outer);
                }
            }
            let cross = max_outer.max(max_asc + max_desc).max(last_above + last_below);
            let lc = if single_definite {
                avail_cross.unwrap_or(cross)
            } else if !wraps && lines.len() == 1 {
                // §9.4 step 15: a single line is clamped by the
                // container's min/max cross size.
                match (axis, limits) {
                    (Axis::Row, Some((min, max))) => cross.clamp(min, max),
                    _ => cross,
                }
            } else {
                cross
            };
            line_metrics.push([lc, max_asc, last_below]);
        }

        // A line holding a collapsed item is at least as tall as its strut.
        // (A collapsed item has no main size: it joins the line of the
        // item before it.)
        if let CollapsePass::Struts(struts) = pass {
            let mut full: Vec<(i32, usize)> = b.children.iter().enumerate().filter(|(_, c)| c.flow != Flow::Absolute).map(|(i, c)| (c.style.order, i)).collect();
            full.sort_by_key(|&(o, i)| (o, i));
            for &(s, size) in struts.iter() {
                let Some(at) = full.iter().position(|&(_, i)| i == s) else { continue };
                let prev = full[..at].iter().rev().find(|&&(_, i)| !b.children[i].style.visibility_collapse).map(|&(_, i)| i);
                let li = prev.and_then(|p| lines.iter().position(|r| ids[r.clone()].iter().any(|&k| items[k].idx == p))).unwrap_or(0);
                if let Some(m) = line_metrics.get_mut(li) {
                    m[0] = m[0].max(size);
                }
            }
        }

        // §9.6 align-content: distribute free cross space between lines.
        let n_lines = lines.len();
        let total_cross: f32 = line_metrics.iter().map(|m| m[0]).sum::<f32>() + gap_cross * (n_lines.saturating_sub(1)) as f32;
        // An indefinite row container's height is its lines' total clamped
        // by min/max-height; align-content distributes the difference.
        let avail_cross = avail_cross.or_else(|| match (axis, limits) {
            (Axis::Row, Some((min, max))) if (total_cross.clamp(min, max) - total_cross).abs() > 0.01 => Some(total_cross.clamp(min, max)),
            _ => None,
        });
        let (mut cross_offset, cross_spacing) = match avail_cross {
            Some(ac) if n_lines > 0 && (wraps || n_lines > 1) => {
                let free = ac - total_cross;
                let dist = overflow_fallback(align_content, rabbithole_style::AlignMods::of_content(style.align_content, style.align_content_flags), free, wrap_reverse);
                if dist == ContentDistribution::Stretch && free > 0.0 {
                    let add = free / n_lines as f32;
                    for m in line_metrics.iter_mut() {
                        m[0] += add;
                    }
                    (0.0, 0.0)
                } else {
                    distribute(dist, free, n_lines)
                }
            }
            _ => (0.0, 0.0),
        };
        let container_cross = avail_cross.unwrap_or(line_metrics.iter().map(|m| m[0]).sum::<f32>() + gap_cross * (n_lines.saturating_sub(1)) as f32);
        if style.flex_wrap == FlexWrap::WrapReverse {
            // Lines run from the cross end.
            cross_offset = container_cross - cross_offset;
        }

        // §9.4 step 11 / §9.5 / §9.6: per-line item alignment and main-axis
        // distribution.
        let mut max_main_extent: f32 = 0.0;
        let gap_rules = crate::gap_rules::has_rules(&style);
        let mut line_cross: Vec<(f32, f32)> = Vec::new();
        let in_columns = self.in_column_flow && b.flow == Flow::InFlow;
        let mut gaps = Vec::new();
        let parallel_flow = in_columns
            && b.children.iter().all(|i| i.flow == Flow::Absolute || (i.flow == Flow::InFlow && !i.clamped && !i.style.visibility_collapse && !i.style.multicol));
        let parallel = parallel_flow && axis == Axis::Column && n_lines > 1 && !style.height.is_auto();
        let parallel_rows = parallel_flow && axis == Axis::Row && n_lines < items.len();
        let mut reserves = if parallel_rows && style.height.is_auto() && items.iter().any(|it| it.stretches) {
            vec![None; b.children.len()]
        } else {
            Vec::new()
        };
        let mirror_baseline = axis == Axis::Column && rtl && style.writing_mode.is_vertical();
        for (li, r) in lines.iter().enumerate() {
            let line = &ids[r.clone()];
            let lc = line_metrics[li][0];
            if let CollapsePass::Measure(struts) = pass {
                struts.extend(line.iter().map(|&i| items[i].idx).filter(|&c| b.children[c].style.visibility_collapse).map(|c| (c, lc)));
            }
            // Main axis.
            let sum_outer: f32 = line.iter().map(|&i| items[i].outer_main(axis)).sum::<f32>() + gap_main * (line.len().saturating_sub(1)) as f32;
            let container_main = avail_main.unwrap_or(sum_outer);
            let mut free = container_main - sum_outer;
            // Auto margins absorb positive free space.
            let auto_count: usize = line
                .iter()
                .map(|&i| {
                    let (a, bb) = items[i].edges.autos(axis);
                    a as usize + bb as usize
                })
                .sum();
            if free > 0.0 && auto_count > 0 {
                let each = free / auto_count as f32;
                for &i in line {
                    let (a, bb) = items[i].edges.autos(axis);
                    match axis {
                        Axis::Row => {
                            if a {
                                items[i].margin.left += each;
                            }
                            if bb {
                                items[i].margin.right += each;
                            }
                        }
                        Axis::Column => {
                            if a {
                                items[i].margin.top += each;
                            }
                            if bb {
                                items[i].margin.bottom += each;
                            }
                        }
                    }
                }
                free = 0.0;
            }
            let (lead, spacing) = distribute(overflow_fallback(justify, rabbithole_style::AlignMods::of_content(style.justify_content, style.justify_content_flags), free, dir_reverse), free, line.len());
            let mut pos = lead;
            for (k, &i) in line.iter().enumerate() {
                if k > 0 {
                    pos += gap_main + spacing;
                }
                let outer = items[i].outer_main(axis);
                items[i].main_pos = if reverse_main { container_main - pos - outer } else { pos };
                if in_columns && axis == Axis::Column && (n_lines == 1 || parallel) && gap_main + spacing > 0.0
                    && (if dir_reverse { k + 1 < line.len() } else { k > 0 })
                {
                    gaps.push(crate::multicol::FlexGap { item: items[i].idx, end: items[i].main_pos, size: gap_main + spacing });
                }
                pos += outer;
            }
            max_main_extent = max_main_extent.max(sum_outer);

            // Cross axis.
            let line_start = if style.flex_wrap == FlexWrap::WrapReverse { cross_offset - lc } else { cross_offset };
            if gap_rules || parallel_rows {
                line_cross.push((line_start, lc));
            }
            // (Wrap-reverse: the largest descent of the first-baseline group.)
            let first_below = if wrap_reverse {
                line.iter()
                    .filter(|&&k| participates_in_baseline(&items[k], axis) && !items[k].last_baseline)
                    .map(|&k| items[k].outer_cross(axis) - items[k].ascent)
                    .fold(0.0f32, f32::max)
            } else {
                0.0
            };
            // (A wrap-reverse column's last-baseline group.)
            let last_above = if wrap_reverse && axis == Axis::Column {
                line.iter()
                    .filter(|&&k| participates_in_baseline(&items[k], axis) && items[k].last_baseline)
                    .map(|&k| items[k].outer_cross(axis) - items[k].below)
                    .fold(0.0f32, f32::max)
            } else {
                0.0
            };
            for &i in line {
                let it = &mut items[i];
                let cross_axis = other(axis);
                let (ma, mb) = it.edges.autos(cross_axis);
                let outer = it.outer_cross(axis);
                let free_cross = lc - outer;
                let mut stretch_to: Option<f32> = None;
                let offset = if (ma || mb) && free_cross > 0.0 {
                    it.auto_free = free_cross;
                    if ma && mb {
                        free_cross / 2.0
                    } else if ma {
                        free_cross
                    } else {
                        0.0
                    }
                } else {
                    let align = if it.align_safe && free_cross < 0.0 { ItemAlign::FlexStart } else { it.align };
                    match align {
                        ItemAlign::Stretch | ItemAlign::Normal | ItemAlign::Auto => {
                            // Auto margins keep the item from stretching.
                            if it.cross_auto && !ma && !mb {
                                let inner = (lc - it.edges.pb(cross_axis) - it.margin_sum_axis(cross_axis)).max(0.0);
                                let cs = &b.children[it.idx].style;
                                let (size, base) = match axis {
                                    Axis::Row => (cs.height, cb.height),
                                    Axis::Column => (cs.width, Some(cbw)),
                                };
                                stretch_to = Some(calc_size_of_inner(size, base, inner, cs.box_sizing == BoxSizing::BorderBox, it.edges.pb(cross_axis)));
                            }
                            // A non-stretched item sits at the cross start,
                            // which wrap-reverse puts at the far edge.
                            if wrap_reverse && stretch_to.is_none() { free_cross } else { 0.0 }
                        }
                        ItemAlign::FlexStart => 0.0,
                        ItemAlign::FlexEnd => free_cross,
                        ItemAlign::Center => free_cross / 2.0,
                        ItemAlign::Baseline => {
                            if participates_in_baseline(it, axis) {
                                if it.last_baseline && wrap_reverse && axis == Axis::Column {
                                    // The cross end is on the left: the
                                    // group sits flush against it.
                                    last_above - (outer - it.below)
                                } else if it.last_baseline {
                                    lc - line_metrics[li][2] - (outer - it.below)
                                } else if wrap_reverse && !it.last_baseline {
                                    // Wrap-reverse puts the cross start at the
                                    // bottom: the baseline group sits flush
                                    // against it.
                                    line_metrics[li][1] - it.ascent + (lc - line_metrics[li][1] - first_below).max(0.0)
                                } else {
                                    line_metrics[li][1] - it.ascent
                                }
                            } else if it.last_baseline && axis == Axis::Row {
                                // Fallback alignment of `last baseline`: end.
                                // (Column items keep the start until
                                // orthogonal baselines are supported.)
                                free_cross
                            } else {
                                0.0
                            }
                        }
                    }
                };
                if let Some(inner) = stretch_to {
                    if !reserves.is_empty() {
                        let c = &b.children[it.idx];
                        if c.style.max_height.is_auto() && !c.style.contain_size && !depends_on_definite_height(c) {
                            reserves[it.idx] = Some((inner - it.cross_hyp).max(0.0));
                        }
                    }
                    // The stretched size is definite (§9.4 step 11): lay
                    // out again when it differs, or when the contents
                    // resolve percentages against it.
                    // A same-size relayout only for definiteness is not
                    // repeated inside another one: nested containers would
                    // otherwise be laid out exponentially often.
                    let for_definiteness = (inner - it.cross_hyp).abs() <= 0.01
                        && !it.must_relayout
                        && axis == Axis::Row
                        && self.definite_relayouts == 0
                        && depends_on_definite_height(&b.children[it.idx]);
                    if it.must_relayout || (inner - it.cross_hyp).abs() > 0.01 || for_definiteness {
                        let b_ptr: &mut LayoutBox = b;
                        self.definite_relayouts += for_definiteness as u32;
                        self.layout_flex_item(b_ptr, it, axis, cbw, cb.height, Some(inner));
                        self.definite_relayouts -= for_definiteness as u32;
                    } else if it.remembered {
                        // The measured layout is the final one: run it.
                        self.layout_flex_item(b, it, axis, cbw, cb.height, None);
                    }
                }
                it.cross_pos = line_start + offset;
                if mirror_baseline && participates_in_baseline(it, axis) {
                    // Placed from the line-left edge: pre-mirror it, as the
                    // final placement mirrors the cross axis of a right-to-left column.
                    it.cross_pos = container_cross - (container_cross - line_start - lc + offset) - outer;
                }
            }
            if in_columns && axis == Axis::Row && gap_cross + cross_spacing >= 0.0
                && (if wrap_reverse { li + 1 < n_lines } else { li > 0 })
            {
                // The gap is shared by the whole row. Attach it only
                // to the first item encountered in block progression.
                if let Some(first) = line.iter().map(|&i| &items[i]).min_by(|a, b| a.cross_pos.total_cmp(&b.cross_pos).then(a.idx.cmp(&b.idx))) {
                    gaps.push(crate::multicol::FlexGap { item: first.idx, end: line_start, size: gap_cross + cross_spacing });
                }
            }
            if style.flex_wrap == FlexWrap::WrapReverse {
                cross_offset -= lc + gap_cross + cross_spacing;
            } else {
                cross_offset += lc + gap_cross + cross_spacing;
            }
        }

        // Final placement.
        let flip_cross = axis == Axis::Column && rtl;
        for it in items.iter_mut() {
            if flip_cross {
                it.cross_pos = container_cross - it.cross_pos - it.outer_cross(axis);
            }
            let child = &mut b.children[it.idx];
            let (x, y) = match axis {
                Axis::Row => (content_x + it.main_pos + it.margin.left, content_y + it.cross_pos + it.margin.top),
                Axis::Column => (content_x + it.cross_pos + it.margin.left, content_y + it.main_pos + it.margin.top),
            };
            child.translate(x - child.rect.x, y - child.rect.y);
            child.margin = it.margin;
            // Auto cross-axis margins take the free space (their used values).
            if it.auto_free > 0.0 && !flip_cross {
                let (ma, mb) = it.edges.autos(other(axis));
                let (a, z) = match (ma, mb) {
                    (true, true) => (it.auto_free / 2.0, it.auto_free / 2.0),
                    (true, false) => (it.auto_free, 0.0),
                    _ => (0.0, it.auto_free),
                };
                match axis {
                    Axis::Row => {
                        child.margin.top += a;
                        child.margin.bottom += z;
                    }
                    Axis::Column => {
                        child.margin.left += a;
                        child.margin.right += z;
                    }
                }
            }
        }

        // Absolutely positioned children: their static position is that of
        // a sole flex item (Flexbox §4.1): justify-content along the main
        // axis, align-self across it.
        if b.children.iter().any(|c| c.flow == Flow::Absolute) {
            let main_extent = avail_main.unwrap_or(max_main_extent);
            let lead = |dist: ContentDistribution| distribute(dist, 1.0, 1).0;
            let mut main_factor = lead(justify);
            if reverse_main {
                main_factor = 1.0 - main_factor;
            }
            let (w, h) = match axis {
                Axis::Row => (main_extent, container_cross),
                Axis::Column => (container_cross, main_extent),
            };
            for c in b.children.iter_mut().filter(|c| c.flow == Flow::Absolute) {
                let (align, flags) = match c.style.align_self {
                    ItemAlign::Auto => (style.align_items, style.align_items_flags),
                    a => (a, c.style.align_self_flags),
                };
                let mods = rabbithole_style::AlignMods::of_item(align, flags);
                // `self-start` / `self-end` follow the child's own writing
                // mode (Align 3 §6.1); the factor is turned with the cross
                // axis below.
                let own = if c.wm_wrapper { c.children.first().map_or(&c.style, |r| &r.style) } else { &c.style };
                let cross_horizontal = (axis == Axis::Column) != style.writing_mode.is_vertical();
                let flip_self = crate::block::self_start_is_far(style.writing_mode, own.writing_mode, own.direction == Direction::Rtl, cross_horizontal) ^ flip_cross;
                let at_end = match (mods.pos, align) {
                    (AlignPos::Start | AlignPos::Left | AlignPos::Right, _) => Some(false),
                    (AlignPos::End, _) => Some(true),
                    (AlignPos::SelfStart, _) => Some(flip_self),
                    (AlignPos::SelfEnd, _) => Some(!flip_self),
                    (AlignPos::Flex, ItemAlign::FlexEnd) => Some(true),
                    (AlignPos::Flex, ItemAlign::Center) => None,
                    _ => Some(false),
                };
                let mut cross_factor = match at_end { Some(true) => 1.0, Some(false) => 0.0, None => 0.5 };
                // (Baseline alignment falls back to the start; `start` /
                // `end` follow the writing mode, the flex-relative values
                // the cross direction, which wrap-reverse turns.)
                // (Css Align 3 §9.3 fallback alignment: `baseline` falls back to
                // `start` and `last baseline` to `end`, which follow the writing
                // mode and so the direction of a column, but not wrap-reverse.)
                let flex_relative = mods.pos == AlignPos::Flex;
                if align == ItemAlign::Baseline {
                    cross_factor = if mods.last { 1.0 } else { 0.0 };
                    if flip_cross {
                        cross_factor = 1.0 - cross_factor;
                    }
                } else if ((wrap_reverse && flex_relative) ^ flip_cross) && cross_factor != 0.5 {
                    cross_factor = 1.0 - cross_factor;
                }
                let factor = match axis {
                    Axis::Row => (main_factor, cross_factor),
                    Axis::Column => (cross_factor, main_factor),
                };
                let main_safe = rabbithole_style::AlignMods::of_content(style.justify_content, style.justify_content_flags).safe;
                let safe = match axis {
                    Axis::Row => (main_safe, mods.safe),
                    Axis::Column => (mods.safe, main_safe),
                };
                c.static_pos = (content_x, content_y);
                c.static_align = Some(crate::tree::StaticAlign { size: (w, h), factor, safe });
            }
        }

        // Gap decorations (CSS Gaps 1), only for containers with rules.
        if gap_rules {
            let flip = flip_cross;
            let lines_out: Vec<crate::gap_rules::FlexLine> = lines.iter().zip(&line_cross).map(|(r, &(start, size))| {
                // (In flex order, from the main start; a reversed main axis
                // places them right to left.)
                let ranges: Vec<(f32, f32)> = ids[r.clone()].iter().map(|&i| {
                    let (p, o) = (items[i].main_pos, items[i].outer_main(axis));
                    if reverse_main { (p + o, p) } else { (p, p + o) }
                }).collect();
                let cross = if flip { (container_cross - start - size, size) } else { (start, size) };
                crate::gap_rules::FlexLine { cross, items: ranges }
            }).collect();
            let main_size = avail_main.unwrap_or(max_main_extent);
            let rules = crate::gap_rules::flex(&style, axis == Axis::Row, &lines_out, main_size, (content_x, content_y));
            b.col_rules = (!rules.is_empty()).then(|| Box::new(rules));
        } else if b.col_rules.is_some() {
            b.col_rules = None;
        }

        // CSS Flexbox §10. Use the actual flex lines: alignment can
        // put two items of the same line at different block offsets.
        if in_columns {
            let mut breaks = crate::multicol::FlexBreaks::default();
            for start in [true, false] {
                if axis == Axis::Row {
                    if let Some(r) = if start ^ wrap_reverse { lines.first() } else { lines.last() } {
                        for &i in &ids[r.clone()] {
                            breaks.include(&b.children[items[i].idx], start);
                        }
                    }
                } else {
                    for r in &lines {
                        let line = &ids[r.clone()];
                        if let Some(&i) = if start ^ dir_reverse { line.first() } else { line.last() } {
                            breaks.include(&b.children[items[i].idx], start);
                        }
                    }
                }
            }
            crate::multicol::trim_margin_tails(b, &mut gaps);
            let mut columns = Vec::new();
            let mut rows = Vec::new();
            if (parallel && !gaps.is_empty()) || ((parallel || parallel_rows) && !crate::multicol::sliceable_flex(b)) {
                use crate::multicol::FlexMember;
                columns.reserve(b.children.len());
                columns.extend(b.children.iter().enumerate().filter(|(_, c)| c.flow == Flow::Absolute)
                    .map(|(item, _)| FlexMember::new(item, false, None)));
                for li in 0..n_lines {
                    let index = if parallel_rows && wrap_reverse { n_lines - 1 - li } else { li };
                    let line = &ids[lines[index].clone()];
                    let start = columns.len();
                    for j in 0..line.len() {
                        let i = line[if parallel && dir_reverse { line.len() - 1 - j } else { j }];
                        let item = items[i].idx;
                        columns.push(FlexMember::new(item, j == 0, reserves.get(item).copied().flatten()));
                    }
                    if parallel_rows {
                        let members = &mut columns[start..];
                        members.sort_by(|a, d| b.children[a.item].margin_rect().y.total_cmp(&b.children[d.item].margin_rect().y).then(a.item.cmp(&d.item)));
                        for (j, m) in members.iter_mut().enumerate() {
                            m.first = j == 0;
                        }
                        rows.push(crate::multicol::FlexRow::new(line_cross[index], b, members));
                    }
                }
            }
            breaks.store(b, gaps, columns, rows);
        } else if b.column_groups.is_some() {
            b.column_groups = None;
        }

        // §8.5 the container's first / last baselines: those of the items
        // baseline-aligned in its first / last line, else of the line's
        // first / last item.
        // (Only the items are recorded: their baselines are looked up when
        // asked for, which most containers never are.)
        // (Start- and endmost in the container's writing mode: a reversed
        // main axis takes the first baseline from its last item.)
        let line_baseline = |line: &[usize], last: bool| -> Option<u32> {
            // (Items aligned by the other baseline still share one.)
            // (Only a row's items share baselines along its main axis.)
            let shared = line.iter().find(|&&i| axis == Axis::Row && participates_in_baseline(&items[i], axis) && items[i].last_baseline == last)
                .or_else(|| line.iter().find(|&&i| axis == Axis::Row && participates_in_baseline(&items[i], axis)));
            let &i = shared.or(if last != dir_reverse { line.last() } else { line.first() })?;
            Some(items[i].idx as u32)
        };
        // (Lines likewise: `wrap-reverse` stacks the first line last.)
        let wrap_reverse = style.flex_wrap == FlexWrap::WrapReverse;
        let (first_line, last_line) = if wrap_reverse { (lines.last(), lines.first()) } else { (lines.first(), lines.last()) };
        let baselines = (first_line.and_then(|r| line_baseline(&ids[r.clone()], false)), last_line.and_then(|r| line_baseline(&ids[r.clone()], true)));
        let none = crate::tree::FLEX_BASELINE_NONE;
        b.flex_baselines = [baselines.0.unwrap_or(none), baselines.1.unwrap_or(none)];

        let size = match axis {
            Axis::Row => line_metrics.iter().map(|m| m[0]).sum::<f32>() + gap_cross * (n_lines.saturating_sub(1)) as f32,
            Axis::Column => avail_main.unwrap_or(max_main_extent),
        };
        self.flex_scratch.push(FlexScratch { order, items, lines, ids, metrics: line_metrics });
        size
    }

    /// §9.2: flex base size, hypothetical main size, min/max and the
    /// cross-size-related facts of one item.
    #[allow(clippy::too_many_arguments)]
    fn measure_flex_item(&mut self, b: &mut LayoutBox, idx: usize, axis: Axis, cbw: f32, cbh: Option<f32>, avail_main: Option<f32>, stretch_line: Option<f32>, container: &ComputedStyle) -> FlexItem {
        let child_style = b.children[idx].style.clone();
        let mut edges = ItemEdges::new(&child_style, cbw);
        let bb = child_style.box_sizing == BoxSizing::BorderBox;
        let pb_main = edges.pb(axis);
        let (size_prop, min_prop, max_prop, cross_prop) = match axis {
            Axis::Row => (child_style.width, child_style.min_width, child_style.max_width, child_style.height),
            Axis::Column => (child_style.height, child_style.min_height, child_style.max_height, child_style.width),
        };
        // A control whose cross size is only the UA's default stretches.
        let cross_prop = if child_style.ua_default_size & (if axis == Axis::Row { 2 } else { 1 }) != 0 { Length::Auto } else { cross_prop };
        // A `stretch` cross size fills the line whatever the item's
        // alignment, auto margins counting as zero (CSS Sizing 4 §6).
        let cross_stretch = rabbithole_style::is_stretch(cross_prop) && !b.children[idx].wm_wrapper;
        let cross_prop = if cross_stretch { Length::Auto } else { cross_prop };
        if cross_stretch {
            match axis {
                Axis::Row => (edges.auto.top, edges.auto.bottom) = (false, false),
                Axis::Column => (edges.auto.left, edges.auto.right) = (false, false),
            }
        }
        // `stretch` in the main axis: the margin box fills the space.
        let resolve_main = |l: Length| {
            if rabbithole_style::is_stretch(l) {
                avail_main.map(|a| (a - edges.margin_sum(axis) - pb_main).max(0.0))
            } else {
                resolve_size(l, avail_main, bb, pb_main)
            }
        };
        let specified = resolve_main(size_prop);

        let (align, flags) = match child_style.align_self {
            ItemAlign::Auto => (container.align_items, container.align_items_flags),
            a => (a, child_style.align_self_flags),
        };
        // (Most values carry no keyword details worth decoding.)
        let mods = if flags.0 & !rabbithole_style::AlignFlags::NORMAL == 0 && !matches!(align, ItemAlign::FlexStart | ItemAlign::FlexEnd) {
            rabbithole_style::AlignMods::default()
        } else {
            rabbithole_style::AlignMods::of_item(align, flags)
        };
        let wrap_reverse = container.flex_wrap == FlexWrap::WrapReverse;
        // `start`/`end` follow the writing mode, so flip with wrap-reverse;
        // `self-start`/`self-end` also follow the item's direction in the
        // (inline) cross axis of a column container.
        // (An item in a vertical writing mode inside a horizontal row is
        // aligned along its own inline axis, which a right-to-left direction
        // reverses.)
        let orthogonal_rtl = axis == Axis::Row && !container.writing_mode.is_vertical() && b.children[idx].wm_wrapper
            && b.children[idx].children.first().is_some_and(|inner| inner.style.direction == Direction::Rtl);
        let flip_self = (axis == Axis::Column && child_style.direction != container.direction) || orthogonal_rtl;
        let align = match (mods.pos, align) {
            (AlignPos::Start | AlignPos::Left | AlignPos::Right, _) => if wrap_reverse { ItemAlign::FlexEnd } else { ItemAlign::FlexStart },
            (AlignPos::End, _) => if wrap_reverse { ItemAlign::FlexStart } else { ItemAlign::FlexEnd },
            (AlignPos::SelfStart, _) => if wrap_reverse ^ flip_self { ItemAlign::FlexEnd } else { ItemAlign::FlexStart },
            (AlignPos::SelfEnd, _) => if wrap_reverse ^ flip_self { ItemAlign::FlexStart } else { ItemAlign::FlexEnd },
            (AlignPos::Flex, a) => a,
        };
        // Lay out in physical terms: wrap-reverse puts cross-start at the
        // bottom (right).
        let align = match align {
            ItemAlign::FlexStart if wrap_reverse => ItemAlign::FlexEnd,
            ItemAlign::FlexEnd if wrap_reverse => ItemAlign::FlexStart,
            a => a,
        };

        let align = if cross_stretch { ItemAlign::Stretch } else { align };

        // Items with a preferred aspect ratio and a definite cross size
        // (specified, or stretched in a single-line container with a
        // definite cross size, §9.8) transfer it to the main axis.
        let cross_axis = other(axis);
        let pb_cross = edges.pb(cross_axis);
        let (avail_cross, cross_min_prop, cross_max_prop) = match axis {
            Axis::Row => (cbh, child_style.min_height, child_style.max_height),
            Axis::Column => (Some(cbw), child_style.min_width, child_style.max_width),
        };
        let ratio = if child_style.aspect_ratio().is_none() && b.children[idx].kind != BoxKind::Image { None } else { item_ratio(&b.children[idx]) };
        let is_replaced = b.children[idx].kind == BoxKind::Image;
        // The ratio relates content boxes for natural ratios and the
        // box-sizing boxes for `aspect-ratio`.
        let ratio_border_box = bb && child_style.aspect_ratio().is_some() && !child_style.aspect_ratio_auto && item_ratio_is_css(&b.children[idx]);
        let transfer = |cross: f32| -> Option<f32> {
            let r = ratio?;
            let main_per_cross = match axis {
                Axis::Row => r,
                Axis::Column => 1.0 / r,
            };
            Some(if ratio_border_box { ((cross + pb_cross) * main_per_cross - pb_main).max(0.0) } else { (cross * main_per_cross).max(0.0) })
        };
        // (Cross limits only matter for ratios and stretched sizes.)
        let (cross_min, cross_max) = if ratio.is_some() || stretch_line.is_some() {
            // An intrinsic keyword limit of a replaced item is its automatic
            // size in that axis (CSS Sizing 3 §5.1).
            let natural = (is_replaced && (cross_min_prop.is_intrinsic() || cross_max_prop.is_intrinsic())).then(|| {
                let mut st = (*child_style).clone();
                (st.width, st.min_width, st.max_width) = (Length::Auto, Length::Auto, Length::Auto);
                (st.height, st.min_height, st.max_height) = (Length::Auto, Length::Auto, Length::Auto);
                let original = std::mem::replace(&mut b.children[idx].style, std::rc::Rc::new(st));
                let size = self.replaced_size(&b.children[idx], Some(cbw), cbh, edges.pb_h);
                b.children[idx].style = original;
                if axis == Axis::Row { size.1 } else { size.0 }
            });
            let limit = |l: Length| if l.is_intrinsic() { natural } else { resolve_size(l, avail_cross, bb, pb_cross) };
            let lo = limit(cross_min_prop).unwrap_or(0.0);
            (lo, limit(cross_max_prop).unwrap_or(f32::INFINITY).max(lo))
        } else {
            (0.0, f32::INFINITY)
        };
        let (ma, mb) = edges.autos(cross_axis);
        let cross_auto = cross_prop.is_auto() || ratio.is_none() && !is_replaced && is_auto_calc_size(cross_prop);
        let stretch_like = cross_auto && matches!(align, ItemAlign::Stretch | ItemAlign::Normal) && !ma && !mb;
        let stretched_cross = {
            let stretched = stretch_like;
            stretch_line.filter(|_| stretched).map(|line| calc_size_of_inner(cross_prop, avail_cross, (line - pb_cross - edges.margin_sum(cross_axis)).max(0.0), bb, pb_cross).clamp(cross_min, cross_max))
        };
        let definite_cross = ratio.and_then(|_| resolve_size(cross_prop, avail_cross, bb, pb_cross).map(|c| c.clamp(cross_min, cross_max)).or(stretched_cross));
        let transferred = definite_cross.and_then(transfer);

        // Flex §7.2.3 / §9.2: `auto` retrieves the preferred main-size
        // property, including its intrinsic keyword; `content` does not.
        // Keep `specified` numeric for the separate automatic-minimum rule.
        let used_basis = if child_style.flex_basis == Length::Auto && !child_style.flex_basis_content {
            size_prop
        } else {
            child_style.computed_flex_basis()
        };
        let basis = resolve_main(used_basis);
        // Content size along the main axis (also the automatic minimum).
        let (mut content_min, mut content_max) = self.flex_content_sizes(b, idx, axis, cbw, cbh, stretched_cross, stretch_like);
        // A checkbox or radio button is a replaced-like control: its content
        // size is its default size (13px in the UA style sheet), whatever the
        // author sets, so it does not shrink below it (§4.5).
        if axis == Axis::Row && child_style.appearance != rabbithole_style::Appearance::None {
            if let Some(node) = b.children[idx].abs_node() {
                if self.ctx.doc.tag(node) == Some("input") && matches!(crate::build::input_type(self.ctx.doc, node).as_str(), "checkbox" | "radio") {
                    let default = 13.0 * child_style.effective_zoom;
                    content_min = content_min.max(default);
                    content_max = content_max.max(default);
                }
            }
        }
        if let Some(t) = transferred {
            // A replaced item's contents are its ratio; other boxes keep at
            // least their min-content contents.
            if is_replaced {
                (content_min, content_max) = (t, t);
            } else {
                content_min = content_min.max(t);
                content_max = content_min;
            }
        }
        // Intrinsic size keywords of min/max-width/height in the main axis.
        let keyword = |l: Length| match l {
            Length::MinContent => Some(content_min),
            Length::MaxContent => Some(content_max),
            Length::FitContent => Some(avail_main.map(|a| content_max.min((a - pb_main - edges.margin_sum(axis)).max(0.0)).max(content_min)).unwrap_or(content_max)),
            _ => None,
        };
        // `min-width: calc-size(auto, size + 20px)`: the expression of the
        // basis' size in the main axis (`auto` is the contents' minimum for
        // a minimum and the max-content size for a maximum).
        let calc_limit = |l: Length, auto_min: Option<f32>| -> Option<f32> {
            let kw = match rabbithole_style::calc_size_of(l).as_deref() {
                Some(rabbithole_style::MathNode::CalcSize(c)) => crate::block::innermost_keyword(&c.0),
                _ => return None,
            };
            let fit = avail_main.map(|space| content_max.min((space - pb_main - edges.margin_sum(axis)).max(0.0)).max(content_min)).unwrap_or(content_max);
            let c = match kw {
                Some("min-content") => content_min,
                Some("fit-content") => fit,
                Some("auto") if auto_min.is_some() => auto_min.unwrap_or(content_min),
                _ => content_max,
            };
            let size = if bb { c + pb_main } else { c };
            rabbithole_style::resolve_calc_size(l, avail_main, Some(size)).map(|v| if bb { (v - pb_main).max(0.0) } else { v.max(0.0) })
        };
        let max = if rabbithole_style::is_calc_size(max_prop) { calc_limit(max_prop, None) } else { resolve_main(max_prop) }.or_else(|| keyword(max_prop)).unwrap_or(f32::INFINITY);
        let base = match used_basis {
            // `calc-size()`: its expression of the basis' size.
            l if rabbithole_style::is_calc_size(l) => {
                let fit = avail_main.map(|space| content_max.min((space - pb_main - edges.margin_sum(axis)).max(0.0)).max(content_min)).unwrap_or(content_max);
                let intrinsic = match rabbithole_style::calc_size_of(l).as_deref() {
                    Some(rabbithole_style::MathNode::CalcSize(c)) => match &c.0 {
                        rabbithole_style::CalcSizeBasis::Keyword("min-content") => content_min,
                        rabbithole_style::CalcSizeBasis::Keyword("fit-content") => fit,
                        rabbithole_style::CalcSizeBasis::Keyword("auto") => basis_of_size_prop(size_prop, avail_main, bb, pb_main).unwrap_or(content_max),
                        _ => content_max,
                    },
                    _ => content_max,
                };
                let intrinsic = if bb { intrinsic + pb_main } else { intrinsic };
                let v = rabbithole_style::resolve_calc_size(l, avail_main, Some(intrinsic)).unwrap_or(intrinsic);
                if bb { v - pb_main } else { v }
            }
            Length::MinContent => content_min,
            Length::MaxContent => content_max,
            Length::FitContent => {
                let available = avail_main.map(|space| (space - pb_main - edges.margin_sum(axis)).max(0.0));
                available.map(|space| content_max.min(space).max(content_min)).unwrap_or(content_max)
            }
            _ => basis.or(transferred).unwrap_or(content_max),
        }
        .max(0.0);

        // A compressible replaced element with a percentage preferred or
        // maximum size contributes that size with the percentage as zero
        // (CSS Sizing 3 §5.2.2), not its content's.
        let compressed = [size_prop, max_prop].into_iter().filter(|l| l.has_percent()).filter_map(|l| resolve_size(l, Some(0.0), bb, pb_main)).reduce(f32::min)
            .filter(|_| self.compressible(&b.children[idx]));
        // §4.5 automatic minimum size.
        let auto_min = || -> f32 {
            if is_scroll_container(&child_style) {
                return 0.0;
            }
            let mut content_based = compressed.unwrap_or(content_min);
            // Definite min/max cross sizes limit it through the ratio.
            if ratio.is_some() {
                if let Some(hi) = transfer(cross_max).filter(|v| v.is_finite()) {
                    content_based = content_based.min(hi);
                }
                if let Some(lo) = transfer(cross_min).filter(|_| cross_min > 0.0) {
                    content_based = content_based.max(lo);
                }
            }
            let content_based = content_based.min(max);
            match specified {
                Some(s) => content_based.min(s),
                None => content_based,
            }
        };
        let min = match if rabbithole_style::is_calc_size(min_prop) { calc_limit(min_prop, Some(auto_min())) } else { resolve_main(min_prop) } {
            Some(m) => m,
            // Items of a legacy `-webkit-box` have no automatic minimum
            // size (Compat §5), except fieldsets (as in browsers).
            None if min_prop == Length::Auto && b.style.webkit_box && b.children[idx].abs_node().and_then(|n| self.ctx.doc.tag(n)) != Some("fieldset") => 0.0,
            None if min_prop == Length::Auto => auto_min(),
            None => keyword(min_prop).unwrap_or(0.0),
        };
        let max = max.max(min);
        let hyp = base.clamp(min, max);
        // (Only an automatic cross size stretches: `max-content` & co.
        // keep their size.)
        FlexItem {
            idx,
            edges,
            grow: child_style.flex_grow.max(0.0),
            // `-webkit-box-flex` (stored as the grow factor, 0 by default)
            // shrinks legacy box items too.
            shrink: if b.style.webkit_box { child_style.flex_grow.max(0.0) } else { child_style.flex_shrink.max(0.0) },
            base,
            hyp,
            min,
            max,
            main: hyp,
            cross_hyp: 0.0,
            stretches: stretch_like,
            must_relayout: false,
            remembered: false,
            // (Flex and grid containers as items of a column container of
            // indefinite height are no more definite than blocks: their
            // percentage children resolve as auto.)
            main_definite: basis.is_some() || transferred.is_some() || (!matches!(b.children[idx].formatting, crate::tree::Formatting::Block | crate::tree::Formatting::Inline) && (axis == Axis::Row || cbh.is_some())),
            cross_auto,
            auto_free: 0.0,
            align,
            align_safe: mods.safe,
            // (Across a column the baseline is synthesized at the same edge
            // whichever baseline is asked for.)
            last_baseline: mods.last && align == ItemAlign::Baseline && axis == Axis::Row,
            last_preference: mods.last && align == ItemAlign::Baseline,
            orthogonal: b.children[idx].wm_wrapper,
            ascent: 0.0,
            below: 0.0,
            frozen: false,
            main_pos: 0.0,
            cross_pos: 0.0,
            margin: edges.margin,
        }
    }

    /// Is a layout made now the same as any other with the same inputs?
    /// (Not while lines are clamped or content is broken into columns.)
    fn may_remember_measure(&self) -> bool {
        self.definite_relayouts == 0 && self.clamp.is_none() && self.column_frame.is_none() && !self.in_column_flow
    }

    /// (min-content, max-content) sizes of an item along the main axis.
    #[allow(clippy::too_many_arguments)]
    fn flex_content_sizes(&mut self, b: &mut LayoutBox, idx: usize, axis: Axis, cbw: f32, cbh: Option<f32>, stretched_cross: Option<f32>, stretch_like: bool) -> (f32, f32) {
        let multi_line = is_multi_line(&b.style);
        let _probe = self.grid_publication.probe();
        let child = &mut b.children[idx];
        // Content suggestions and content flex bases measure the item's
        // contents, not its own preferred/min/max main size (Flex §4.5, §9.2).
        // The normal intrinsic cache includes those constraints, so isolate
        // the temporary measurement and restore it for ordinary block sizing.
        // Replaced, ratio and orthogonal-wrapper sizing retain their existing
        // measurement paths; a wrapper's logical child owns those properties.
        let (size, min, max) = match axis {
            Axis::Row => (child.style.width, child.style.min_width, child.style.max_width),
            Axis::Column => (child.style.height, child.style.min_height, child.style.max_height),
        };
        let unconstrain = child.kind != BoxKind::Image && !child.wm_wrapper && child.style.aspect_ratio().is_none()
            && (size != Length::Auto || (min != Length::Auto && min != Length::Px(0.0)) || max != Length::Auto);
        // Measured with its stretched height when that can matter.
        let forced_h = if axis == Axis::Row && child.kind != BoxKind::Image { stretched_cross.filter(|_| may_use_definite_height(child)) } else { None };
        // The width of an orthogonal item is its block size: its lines wrap at
        // the stretched height of a single line, or else in the container's
        // definite height (CSS Writing Modes 4 §7.3.1).
        let orthogonal_height = if axis == Axis::Row && lines_run_across_row(child) {
            let margins = child.style.margin.top.resolve_or_zero(cbw) + child.style.margin.bottom.resolve_or_zero(cbw);
            stretched_cross.map(|h| h + margins).or(cbh.filter(|_| !multi_line))
        } else {
            None
        };
        // The unconstrained row measurement is remembered like the
        // ordinary intrinsic sizes (when those could be cached).
        if unconstrain && axis == Axis::Row && forced_h.is_none() {
            if let Some(c) = child.flex_content_cache {
                return c;
            }
        }
        // (A column's orthogonal item with a percentage height is measured
        // without it: its content is not that percentage.)
        let free_wrapper = child.wm_wrapper && axis == Axis::Column && size.has_percent();
        let original = if unconstrain || free_wrapper {
            let original = (child.style.clone(), child.intrinsic_cache.take());
            let mut style = (*child.style).clone();
            match axis {
                Axis::Row => { style.width = Length::Auto; style.min_width = Length::Px(0.0); style.max_width = Length::Auto; }
                Axis::Column => { style.height = Length::Auto; style.min_height = Length::Px(0.0); style.max_height = Length::Auto; }
            }
            child.style = std::rc::Rc::new(style);
            Some(original)
        } else { None };
        // An orthogonal wrapper in a row is measured without the wrapped
        // box's own logical block size (its physical width) either.
        // (A column measures the wrapped box laid out at its own inline
        // size: an intrinsic keyword there is the content measure.)
        let inner_original = if free_wrapper {
            child.children.first_mut().map(|r| {
                let original = (r.style.clone(), r.intrinsic_cache.take(), r.layout_cache.take());
                let mut style = (*r.style).clone();
                style.width = Length::Auto;
                r.style = std::rc::Rc::new(style);
                (original, child.intrinsic_cache.take())
            })
        } else if child.wm_wrapper && axis == Axis::Row {
            child.children.first_mut().filter(|r| matches!(r.style.height, Length::Px(_)) || r.style.min_height != Length::Auto || r.style.max_height != Length::Auto).map(|r| {
                let original = (r.style.clone(), r.intrinsic_cache.take(), r.layout_cache.take());
                let mut style = (*r.style).clone();
                style.height = Length::Auto;
                style.min_height = Length::Auto;
                style.max_height = Length::Auto;
                r.style = std::rc::Rc::new(style);
                (original, child.intrinsic_cache.take())
            })
        } else {
            None
        };
        let sizes = match axis {
            Axis::Row => {
                if child.kind == BoxKind::Image {
                    let pb = child.style.padding.left.resolve_or_zero(cbw) + child.style.padding.right.resolve_or_zero(cbw) + child.style.border_width.left + child.style.border_width.right;
                    // A replaced item with only an intrinsic ratio and an
                    // automatic width fills the space left by its margins
                    // (CSS 2 §10.3.2, Flexbox §9.2 part E).
                    let fill = if child.style.width == Length::Auto {
                        cbw - child.style.margin.left.resolve_or_zero(cbw) - child.style.margin.right.resolve_or_zero(cbw)
                    } else {
                        cbw
                    };
                    // The content size ignores the item's own min/max-width.
                    let (w, _) = self.replaced_size_with(child, Some(fill), cbh, pb, false);
                    (w, w)
                } else if let Some(line) = orthogonal_height {
                    self.wm_wrapper_intrinsic_in(child, Some(line))
                } else {
                    self.intrinsic_forced_h = forced_h;
                    let r = self.intrinsic_in(child, cbh);
                    self.intrinsic_forced_h = None;
                    r
                }
            }
            Axis::Column => {
                // Content height with the cross (width) size the item will get.
                let edges = ItemEdges::new(&child.style, cbw);
                let bb = child.style.box_sizing == BoxSizing::BorderBox;
                let mode = match resolve_size(child.style.width, Some(cbw), bb, edges.pb_h) {
                    Some(w) => WidthMode::Fixed(w),
                    // In a multi-line container the line's cross size is not
                    // known yet: the hypothetical cross size is fit-content.
                    None if stretch_like && !(multi_line && stretched_cross.is_none()) => WidthMode::Fixed(stretched_cross.unwrap_or_else(|| calc_size_of_inner(child.style.width, Some(cbw), (cbw - edges.pb_h - edges.margin_sum(Axis::Row)).max(0.0), bb, edges.pb_h)).max(0.0)),
                    None => WidthMode::ShrinkToFit,
                };
                let cb = Cb {
                    x: 0.0,
                    width: cbw,
                    height: cbh,
                };
                // Contents that depend on the item's used height are laid out
                // with it afterwards; measured again here each time, they
                // would never be found laid out.
                let size = match mode {
                    WidthMode::Fixed(w) => Some(w),
                    _ => None,
                };
                let key = MeasureKey { column: true, size, cbw, cbh, ortho_scroller: self.ortho_scroller };
                let remember = child.kind != BoxKind::Image && !child.wm_wrapper && self.may_remember_measure();
                match child.flex_measure.as_deref().filter(|m| remember && m.key == key) {
                    Some(m) => (m.cross, m.cross),
                    None => {
                        let mut bfc = Bfc::new();
                        self.layout_block(child, &cb, 0.0, &mut bfc, mode);
                        let h = child.content_rect.h;
                        if remember {
                            Measured { key, cross: h, ascent: 0.0 }.keep(child);
                        }
                        (h, h)
                    }
                }
            }
        };
        if let Some(((style, icache, lcache), wcache)) = inner_original {
            if let Some(r) = child.children.first_mut() {
                r.style = style;
                r.intrinsic_cache = icache;
                r.layout_cache = lcache;
            }
            child.intrinsic_cache = wcache;
        }
        if let Some((style, cache)) = original {
            child.style = style;
            // (Set only when the measurement was cacheable.)
            let measured = std::mem::replace(&mut child.intrinsic_cache, cache);
            if axis == Axis::Row && forced_h.is_none() {
                child.flex_content_cache = measured;
            }
        }
        sizes
    }

    /// Lay out an item with its used main size; `forced_cross` stretches
    /// the cross size. Records the hypothetical cross size and baseline.
    fn layout_flex_item(&mut self, b: &mut LayoutBox, it: &mut FlexItem, axis: Axis, cbw: f32, cbh: Option<f32>, forced_cross: Option<f32>) {
        let multi_line = is_multi_line(&b.style);
        let child = &mut b.children[it.idx];
        let cb = Cb {
            x: 0.0,
            width: cbw,
            height: cbh,
        };
        let mut bfc = Bfc::new();
        match axis {
            Axis::Row => {
                self.forced_content_height = forced_cross;
                let main = it.main;
                if child.kind == BoxKind::Image {
                    // Replaced items: size via a temporary explicit width.
                    let mut st = (*child.style).clone();
                    st.width = Length::Px(main);
                    // (Switching to content-box: the specified cross-axis
                    // sizes keep meaning border-box ones.)
                    if st.box_sizing == BoxSizing::BorderBox {
                        let (pb_h, pb_v) = (it.edges.pb_h, it.edges.pb_v);
                        for (l, pb) in [(&mut st.height, pb_v), (&mut st.min_height, pb_v), (&mut st.max_height, pb_v), (&mut st.min_width, pb_h), (&mut st.max_width, pb_h)] {
                            if let Length::Px(v) = *l {
                                *l = Length::Px((v - pb).max(0.0));
                            }
                        }
                    }
                    st.box_sizing = BoxSizing::ContentBox;
                    if let Some(h) = forced_cross {
                        st.height = Length::Px(h);
                    }
                    let orig = child.style.clone();
                    child.style = std::rc::Rc::new(st);
                    self.forced_content_height = None;
                    self.layout_block(child, &cb, 0.0, &mut bfc, WidthMode::Fixed(main));
                    child.style = orig;
                } else if child.style.min_width.is_intrinsic() && child.style.max_width != Length::Auto {
                    // An intrinsic min-width wins over a smaller max-width
                    // (§4.5); the used main size already reflects it.
                    let mut st = (*child.style).clone();
                    st.max_width = Length::Auto;
                    let orig = std::mem::replace(&mut child.style, std::rc::Rc::new(st));
                    self.layout_block(child, &cb, 0.0, &mut bfc, WidthMode::Fixed(main));
                    child.style = orig;
                } else {
                    self.layout_block(child, &cb, 0.0, &mut bfc, WidthMode::Fixed(main));
                }
                it.cross_hyp = child.content_rect.h;
            }
            Axis::Column => {
                let bb = child.style.box_sizing == BoxSizing::BorderBox;
                let mode = match forced_cross {
                    Some(w) => WidthMode::Fixed(w),
                    None => match resolve_size(child.style.width, Some(cbw), bb, it.edges.pb_h) {
                        Some(w) => WidthMode::Fixed(w),
                        None => {
                            // (Multi-line: the line's size decides; fit-content here.)
                            if !multi_line && it.cross_auto && matches!(it.align, ItemAlign::Stretch | ItemAlign::Normal | ItemAlign::Auto) && !it.edges.auto.left && !it.edges.auto.right {
                                WidthMode::Fixed(calc_size_of_inner(child.style.width, Some(cbw), (cbw - it.edges.pb_h - it.edges.margin_sum(Axis::Row)).max(0.0), bb, it.edges.pb_h))
                            } else {
                                WidthMode::ShrinkToFit
                            }
                        }
                    },
                };
                if child.kind == BoxKind::Image {
                    let mut st = (*child.style).clone();
                    st.height = Length::Px(it.main);
                    if st.box_sizing == BoxSizing::BorderBox {
                        let (pb_h, pb_v) = (it.edges.pb_h, it.edges.pb_v);
                        for (l, pb) in [(&mut st.width, pb_h), (&mut st.min_width, pb_h), (&mut st.max_width, pb_h), (&mut st.min_height, pb_v), (&mut st.max_height, pb_v)] {
                            if let Length::Px(v) = *l {
                                *l = Length::Px((v - pb).max(0.0));
                            }
                        }
                    }
                    st.box_sizing = BoxSizing::ContentBox;
                    if let WidthMode::Fixed(w) = mode {
                        st.width = Length::Px(w);
                    }
                    let orig = child.style.clone();
                    child.style = std::rc::Rc::new(st);
                    self.layout_block(child, &cb, 0.0, &mut bfc, WidthMode::Fill);
                    child.style = orig;
                } else {
                    self.forced_content_height = Some(it.main);
                    self.forced_height_indefinite = cbh.is_none() && !it.main_definite;
                    if child.style.min_height.is_intrinsic() && child.style.max_height != Length::Auto {
                        // (An intrinsic min-height beats a smaller max-height.)
                        let mut st = (*child.style).clone();
                        st.max_height = Length::Auto;
                        let orig = std::mem::replace(&mut child.style, std::rc::Rc::new(st));
                        self.layout_block(child, &cb, 0.0, &mut bfc, mode);
                        child.style = orig;
                    } else {
                        self.layout_block(child, &cb, 0.0, &mut bfc, mode);
                    }
                }
                it.cross_hyp = child.content_rect.w;
            }
        }
        self.forced_content_height = None;
        // Baselines relative to the margin box; an item without one has
        // a baseline synthesized from its border box's bottom edge.
        // (Vertical containers align central baselines: synthesized
        // halfway across the border box.)
        if axis == Axis::Column {
            // The cross axis is the inline axis: items in the container's
            // writing mode have no alphabetic baseline across it, so their
            // baseline is synthesized at the line-left border edge (Align 3
            // section 9.1). The offset is measured from the cross-start
            // margin edge, which is the right edge of a right-to-left column.
            // (Only a horizontal right-to-left column mirrors this; in a
            // vertical writing mode the group stays on the line-left side.)
            it.ascent = if b.style.direction == Direction::Rtl && !b.style.writing_mode.is_vertical() { it.outer_cross(axis) - it.edges.margin.left } else { it.edges.margin.left };
            // An orthogonal item has its own baselines across the column.
            // One whose block flow runs against the cross axis shares the
            // group of the opposite preference (Align 3 §9.1), aligned at
            // the cross end.
            if it.orthogonal && it.align == ItemAlign::Baseline && b.style.direction != Direction::Rtl {
                if let (Some(m), Some(inner)) = (child.wm_transform, child.children.first()) {
                    let line = if it.last_preference { inner.last_baseline() } else { inner.first_baseline() };
                    let under = child.rect.x;
                    let at = line.map_or(under, |y| m[2] * y + m[4]);
                    it.last_baseline = it.last_preference != (m[2] <= 0.0);
                    it.ascent = at - (child.rect.x - it.edges.margin.left);
                    it.below = child.rect.right() + it.edges.margin.right - at;
                }
            }
            return;
        }
        let margin_top = child.rect.y - it.edges.margin.top;
        let margin_bottom = child.rect.bottom() + it.edges.margin.bottom;
        let synthesized = if b.style.central_baseline() { child.rect.y + child.rect.h / 2.0 } else { child.rect.bottom() };
        // An item whose block flow runs against the cross axis shares the
        // group of the opposite preference (Align 3 §9.1).
        if it.align == ItemAlign::Baseline && crate::grid::runs_against(&b.style, child) {
            let at = crate::grid::line_baseline(child, !it.last_preference).unwrap_or(synthesized);
            it.last_baseline = !it.last_preference;
            it.ascent = at - margin_top;
            it.below = margin_bottom - at;
            return;
        }
        it.ascent = child.first_baseline().unwrap_or(synthesized) - margin_top;
        if it.last_baseline {
            it.below = margin_bottom - child.last_baseline().unwrap_or(synthesized);
        }
    }

    /// Whether `b` is a compressible form control (CSS Sizing 3 §5.2.1):
    /// one with a value of its own, not a button or a toggle. (Images keep
    /// their content size suggestion, §4.5 taking the smaller of it and
    /// the resolved size.)
    pub(crate) fn compressible(&self, b: &LayoutBox) -> bool {
        // (An orthogonal control is inside its writing-mode wrapper.)
        let b = if b.wm_wrapper { b.children.first().unwrap_or(b) } else { b };
        // (Sliders are widgets, known by their node only.)
        let Some(node) = b.abs_node() else { return false };
        match self.ctx.doc.tag(node) {
            Some("textarea" | "select") => true,
            Some("input") => !matches!(crate::build::input_type(self.ctx.doc, node).as_str(), "button" | "submit" | "reset" | "checkbox" | "radio"),
            _ => false,
        }
    }

    /// §9.7 Resolving Flexible Lengths.
    fn resolve_flexible_lengths(&mut self, items: &mut [FlexItem], line: &[usize], axis: Axis, avail_main: Option<f32>, gap: f32) {
        let avail = match avail_main {
            Some(a) => a,
            None => {
                for &i in line {
                    items[i].main = items[i].hyp;
                }
                return;
            }
        };
        let gaps = gap * (line.len().saturating_sub(1)) as f32;
        let outer_fixed = |it: &FlexItem| it.edges.pb(axis) + it.edges.margin_sum(axis);
        // 1. Determine the used flex factor.
        let sum_hyp: f32 = line.iter().map(|&i| items[i].hyp + outer_fixed(&items[i])).sum::<f32>() + gaps;
        let grow = sum_hyp < avail;
        // 2. Size inflexible items.
        for &i in line {
            let it = &mut items[i];
            let factor = if grow { it.grow } else { it.shrink };
            if factor == 0.0 || (grow && it.base > it.hyp) || (!grow && it.base < it.hyp) {
                it.frozen = true;
                it.main = it.hyp;
            } else {
                it.frozen = false;
                it.main = it.base;
            }
        }
        // 3. Initial free space.
        let free_space = |items: &[FlexItem]| -> f32 {
            let used: f32 = line
                .iter()
                .map(|&i| {
                    let it = &items[i];
                    (if it.frozen { it.main } else { it.base }) + outer_fixed(it)
                })
                .sum::<f32>()
                + gaps;
            avail - used
        };
        let initial_free = free_space(items);
        // 4. Loop.
        let mut guard = 0;
        loop {
            guard += 1;
            if guard > 64 {
                break;
            }
            let unfrozen: Vec<usize> = line.iter().copied().filter(|&i| !items[i].frozen).collect();
            if unfrozen.is_empty() {
                break;
            }
            let mut sum_factors: f32 = unfrozen.iter().map(|&i| if grow { items[i].grow } else { items[i].shrink }).sum();
            if sum_factors.is_infinite() {
                // Infinite factors share the free space; finite ones get none.
                for &i in &unfrozen {
                    let it = &mut items[i];
                    let f = if grow { &mut it.grow } else { &mut it.shrink };
                    *f = if f.is_infinite() { 1.0 } else { 0.0 };
                }
                sum_factors = unfrozen.iter().map(|&i| if grow { items[i].grow } else { items[i].shrink }).sum();
            }
            let mut remaining = free_space(items);
            if sum_factors < 1.0 {
                let scaled = initial_free * sum_factors;
                if scaled.abs() < remaining.abs() {
                    remaining = scaled;
                }
            }
            if grow {
                if sum_factors > 0.0 {
                    for &i in &unfrozen {
                        let it = &mut items[i];
                        it.main = it.base + remaining * it.grow / sum_factors;
                    }
                }
            } else {
                let sum_scaled: f32 = unfrozen.iter().map(|&i| items[i].shrink * items[i].base).sum();
                if sum_scaled > 0.0 {
                    for &i in &unfrozen {
                        let it = &mut items[i];
                        let ratio = it.shrink * it.base / sum_scaled;
                        it.main = it.base - remaining.abs() * ratio;
                    }
                }
            }
            // Fix min/max violations.
            let mut total_violation = 0.0f32;
            let mut violations: Vec<(usize, i8)> = Vec::new();
            for &i in &unfrozen {
                let it = &mut items[i];
                let clamped = it.main.clamp(it.min, it.max);
                if clamped > it.main + 0.001 {
                    violations.push((i, 1));
                } else if clamped < it.main - 0.001 {
                    violations.push((i, -1));
                }
                total_violation += clamped - it.main;
                it.main = clamped;
            }
            if total_violation.abs() < 0.001 {
                for &i in &unfrozen {
                    items[i].frozen = true;
                }
            } else if total_violation > 0.0 {
                for (i, v) in violations {
                    if v > 0 {
                        items[i].frozen = true;
                    }
                }
            } else {
                for (i, v) in violations {
                    if v < 0 {
                        items[i].frozen = true;
                    }
                }
            }
        }
        for &i in line {
            let it = &mut items[i];
            it.main = it.main.max(0.0);
        }
    }

    /// Intrinsic (min-content, max-content) widths of a flex container.
    pub(crate) fn flex_intrinsic(&mut self, b: &mut LayoutBox, outer_h: Option<f32>) -> (f32, f32) {
        let style = b.style.clone();
        let row = matches!(style.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
        let wraps = is_multi_line(&style);
        if !row && wraps {
            // Column wrap: the lines' widths depend on how the items break
            // at the container's (maximum) height.
            let pb_v = crate::block::vertical_extras(&style);
            let (min_h, max_h) = self.height_limits(&style, outer_h, pb_v);
            let limit = self.intrinsic_cb_h
                .map(|h| h.clamp(min_h, max_h))
                .or_else(|| max_h.is_finite().then_some(max_h));
            if let Some(limit) = limit {
                self.intrinsic_cb_used |= self.intrinsic_cb_h.is_some();
                return self.column_wrap_intrinsic(b, limit);
            }
        }
        let gap = if row { px_or_zero(style.column_gap) } else { 0.0 };
        let mut min: f32 = 0.0;
        let mut max: f32 = 0.0;
        let mut count = 0usize;
        // Balanced lines with a line count: max-content is the narrowest
        // length that fits the items in that many lines.
        let balanced_count = style.flex_line_count.filter(|_| row && wraps && style.flex_wrap_balance);
        let mut contributions: Vec<f32> = Vec::new();
        let mut fractions: Vec<FlexFraction> = Vec::new();
        // Across a column the baseline-aligned items share their line-left
        // border edge: (largest leading margin, largest remainder) of the
        // min- and max-content widths.
        let mut shared = BaselineGroup::default();
        for idx in 0..b.children.len() {
            // (Collapsed items take no main size, nor gaps.)
            if !b.children[idx].is_in_flow() || (row && b.children[idx].style.visibility_collapse) {
                continue;
            }
            // A definite flex basis replaces the preferred size: the item's
            // min- and max-content sizes are those of its contents, whatever
            // its `width` and `min-width` say (Flex §9.9.1, §4.5).
            let content_sized = row && matches!(b.children[idx].style.computed_flex_basis(), Length::Px(_)) && b.children[idx].kind != BoxKind::Image
                && (b.children[idx].style.width != Length::Auto || b.children[idx].style.min_width != Length::Auto || b.children[idx].style.max_width != Length::Auto);
            let content_sizes = if content_sized { Some(self.flex_content_sizes(b, idx, Axis::Row, 0.0, None, None, false)) } else { None };
            let c = &mut b.children[idx];
            let ex = crate::intrinsic::extras_px(&c.style);
            // Items stretched in a single line of a definite height are
            // measured with that height (it transfers through ratios and
            // resolves percentages).
            if row && !wraps {
                if let Some(h) = self.intrinsic_cb_h.filter(|_| stretches_in_cross(c, &style) && may_use_definite_height(c)) {
                    let pb_v = crate::block::vertical_extras(&c.style);
                    let m = px_or_zero(c.style.margin.top) + px_or_zero(c.style.margin.bottom);
                    let mut inner = (h - pb_v - m).max(0.0);
                    if let Some(max) = resolve_size(c.style.max_height, None, c.style.box_sizing == BoxSizing::BorderBox, pb_v) {
                        inner = inner.min(max);
                    }
                    if let Some(min) = resolve_size(c.style.min_height, None, c.style.box_sizing == BoxSizing::BorderBox, pb_v) {
                        inner = inner.max(min);
                    }
                    self.intrinsic_forced_h = Some(inner);
                }
            }
            let (mut cmin, mut cmax) = match content_sizes {
                Some((content_min, content_max)) => {
                    // The preferred width still counts, but the item never
                    // contributes less than its contents (it flexes below
                    // them only through its used minimum size).
                    let (border_box, pb) = (c.style.box_sizing == BoxSizing::BorderBox, crate::block::horizontal_extras(&c.style, 0.0));
                    let preferred = resolve_size(c.style.width, None, border_box, pb);
                    if is_scroll_container(&c.style) {
                        (preferred.unwrap_or(content_min), preferred.unwrap_or(content_max))
                    } else {
                        (content_min.max(preferred.unwrap_or(0.0)), content_max.max(preferred.unwrap_or(0.0)))
                    }
                }
                None => match self.intrinsic_cb_h.filter(|_| row && !wraps && lines_run_across_row(c)) {
                    // (As in `flex_content_sizes`; not cached.)
                    Some(h) => {
                        self.intrinsic_cb_used = true;
                        self.wm_wrapper_intrinsic_in(c, Some(h))
                    }
                    None => self.intrinsic(c),
                },
            };
            self.intrinsic_forced_h = None;
            let mut lo_hi = (0.0f32, f32::INFINITY);
            if row {
                let pb = crate::block::horizontal_extras(&c.style, 0.0);
                let border_box = c.style.box_sizing == BoxSizing::BorderBox;
                let mut lo = resolve_size(c.style.min_width, None, border_box, pb).unwrap_or(0.0);
                // The automatic minimum size (§4.5): the item's min-content
                // (an item with a specified width also has the smaller of
                // the two, which is not known here).
                if c.style.min_width.is_auto() && !is_scroll_container(&c.style) {
                    if c.style.width.is_auto() {
                        lo = cmin;
                    } else if let Some((content_min, _)) = content_sizes {
                        // The smaller of the content size and the specified size.
                        lo = match resolve_size(c.style.width, None, border_box, pb) {
                            Some(specified) => content_min.min(specified),
                            None => content_min,
                        };
                    }
                }
                let hi = resolve_size(c.style.max_width, None, border_box, pb).unwrap_or(f32::INFINITY).max(lo);
                let base = match c.style.computed_flex_basis() {
                    Length::Px(basis) => Some(if border_box { (basis - pb).max(0.0) } else { basis }),
                    _ => None,
                };
                lo_hi = (lo, hi);
                fractions.push(FlexFraction { min: cmin, max: cmax, extras: ex, base, grow: c.style.flex_grow, shrink: c.style.flex_shrink, lo, hi });
            }
            if let Some(inner) = fractions.last().filter(|_| row).and_then(|f| f.base) {
                let inner = inner.clamp(lo_hi.0, lo_hi.1);
                cmax = cmax.max(inner);
                // An item that cannot shrink keeps its flex basis; one that
                // cannot grow contributes no more than it (Flex §9.9.1).
                cmin = if content_sizes.is_some() {
                    fractions.last().map_or(cmin, |f| f.contribution(false))
                } else if c.style.flex_shrink == 0.0 {
                    cmin.max(inner)
                } else {
                    cmin.min(inner)
                };
            }
            if balanced_count.is_some() {
                contributions.push(cmax + ex);
            }
            if row {
                if wraps {
                    min = min.max(cmin + ex);
                } else {
                    min += cmin + ex;
                }
                max += cmax + ex;
            } else if let Some(lead) = baseline_lead(&c.style, &style, c.wm_wrapper) {
                shared.add(lead, cmin + ex, cmax + ex);
            } else {
                min = min.max(cmin + ex);
                max = max.max(cmax + ex);
            }
            count += 1;
        }
        if !row {
            min = min.max(shared.extent(false));
            max = max.max(shared.extent(true));
        }
        if row && count > 1 {
            let g = gap * (count - 1) as f32;
            max += g;
            if !wraps {
                min += g;
            }
        }
        if balanced_count.is_some() && contributions.len() > 1 {
            max = balanced_width(&contributions, gap, f32::INFINITY, balanced_count).max(min);
        }
        // Items with a definite flex basis size the container through the
        // flex fraction (Flex §9.9.1); the other bases are their contents'.
        if row && balanced_count.is_none() && fractions.iter().any(|f| f.base.is_some()) {
            let g = gap * count.saturating_sub(1) as f32;
            max = flex_fraction_size(&fractions, true) + g;
            if !wraps {
                min = flex_fraction_size(&fractions, false) + g;
            }
        }
        (min, max)
    }
}

impl<'a> Layouter<'a> {
    /// Intrinsic widths of a column-wrap container whose lines break at
    /// `limit` (its definite or maximum content height): the sum of its
    /// lines' widths after the items are broken into lines and flexed.
    fn column_wrap_intrinsic(&mut self, b: &mut LayoutBox, limit: f32) -> (f32, f32) {
        let style = b.style.clone();
        let gap_main = px_or_zero(style.row_gap);
        let gap_cross = px_or_zero(style.column_gap);
        let mut order: Vec<(i32, usize)> = b.children.iter().enumerate().filter(|(_, c)| c.is_in_flow()).map(|(i, c)| (c.style.order, i)).collect();
        order.sort();
        // (outer main, grow, outer min/max widths, ratio data)
        struct Col {
            main: f32,
            extra_main: f32,
            grow: f32,
            min_w: f32,
            max_w: f32,
            ratio: Option<(f32, f32)>,
            /// The leading margin of a baseline-aligned item.
            lead: Option<f32>,
        }
        let mut cols: Vec<Col> = Vec::with_capacity(order.len());
        for &(_, i) in &order {
            let c = &mut b.children[i];
            let cs = c.style.clone();
            let ex = crate::intrinsic::extras_px(&cs);
            let (cmin, cmax) = self.intrinsic(c);
            let bb = cs.box_sizing == BoxSizing::BorderBox;
            let pb_v = crate::block::vertical_extras(&cs);
            let extra_main = pb_v + px_or_zero(cs.margin.top) + px_or_zero(cs.margin.bottom);
            let px_inner = |l: Length| match l {
                Length::Px(v) => Some(if bb { (v - pb_v).max(0.0) } else { v.max(0.0) }),
                _ => None,
            };
            let basis = if cs.flex_basis == Length::Auto && !cs.flex_basis_content { cs.height } else { cs.computed_flex_basis() };
            let mut main = match px_inner(basis) {
                Some(v) => v,
                None => {
                    // Content height at the item's max-content width.
                    let cb = Cb { x: 0.0, width: cmax + ex, height: None };
                    let mut bfc = Bfc::new();
                    self.layout_block(c, &cb, 0.0, &mut bfc, WidthMode::Fixed(cmax));
                    c.content_rect.h
                }
            };
            if let Some(max) = px_inner(cs.max_height) {
                main = main.min(max);
            }
            if let Some(min) = px_inner(cs.min_height) {
                main = main.max(min);
            }
            let ratio = item_ratio(c).filter(|_| cs.width.is_auto()).map(|r| (r, crate::block::horizontal_extras(&cs, 0.0)));
            let lead = baseline_lead(&cs, &style, c.wm_wrapper);
            cols.push(Col { main, extra_main, grow: cs.flex_grow.max(0.0), min_w: cmin + ex, max_w: cmax + ex, ratio, lead });
        }
        let outers: Vec<f32> = cols.iter().map(|c| c.main + c.extra_main).collect();
        let lines = break_lines(&outers, gap_main, limit);
        let (mut min, mut max) = (0.0f32, 0.0f32);
        for (li, line) in lines.iter().enumerate() {
            let used: f32 = line.iter().map(|&k| outers[k]).sum::<f32>() + gap_main * line.len().saturating_sub(1) as f32;
            let free = (limit - used).max(0.0);
            let grow: f32 = line.iter().map(|&k| cols[k].grow).sum();
            let (mut lmin, mut lmax) = (0.0f32, 0.0f32);
            let mut shared = BaselineGroup::default();
            for &k in line {
                let c = &cols[k];
                let main = c.main + if grow > 0.0 { free * c.grow / grow } else { 0.0 };
                let (wmin, wmax) = match c.ratio {
                    // A ratio item's width follows its flexed height.
                    Some((r, pb_h)) => {
                        let w = main * r + pb_h;
                        (w, w)
                    }
                    None => (c.min_w, c.max_w),
                };
                match c.lead {
                    Some(lead) => shared.add(lead, wmin, wmax),
                    None => {
                        lmin = lmin.max(wmin);
                        lmax = lmax.max(wmax);
                    }
                }
            }
            lmin = lmin.max(shared.extent(false));
            lmax = lmax.max(shared.extent(true));
            let gap = if li > 0 { gap_cross } else { 0.0 };
            min += lmin + gap;
            max += lmax + gap;
        }
        (min, max)
    }
}

/// The leading margin (the physical left one) of an item that is
/// baseline-aligned across a column container, whose baselines are
/// synthesized at the line-left border edge; None when it is not.
fn baseline_lead(item: &ComputedStyle, container: &ComputedStyle, orthogonal: bool) -> Option<f32> {
    let align = if item.align_self == ItemAlign::Auto { container.align_items } else { item.align_self };
    (align == ItemAlign::Baseline && !orthogonal && !item.margin.left.is_auto() && !item.margin.right.is_auto()).then(|| px_or_zero(item.margin.left))
}

/// Baseline-aligned items of one line: they share an edge, so the line is as
/// wide as the largest leading margin plus the largest remainder.
#[derive(Default)]
struct BaselineGroup {
    lead: f32,
    min_rest: f32,
    max_rest: f32,
    any: bool,
}

impl BaselineGroup {
    /// Add an item with leading margin `lead` and outer min/max widths.
    fn add(&mut self, lead: f32, outer_min: f32, outer_max: f32) {
        self.any = true;
        self.lead = self.lead.max(lead);
        self.min_rest = self.min_rest.max(outer_min - lead);
        self.max_rest = self.max_rest.max(outer_max - lead);
    }

    fn extent(&self, use_max: bool) -> f32 {
        if !self.any { 0.0 } else { self.lead + if use_max { self.max_rest } else { self.min_rest } }
    }
}

/// One row item's data for the intrinsic flex fraction (inner sizes).
struct FlexFraction {
    min: f32,
    max: f32,
    extras: f32,
    base: Option<f32>,
    grow: f32,
    shrink: f32,
    lo: f32,
    hi: f32,
}

impl FlexFraction {
    /// The item's min- or max-content contribution to the container: the
    /// content size, held to its flex basis when it cannot grow (floor when it
    /// cannot shrink) and then clamped by its minimum and maximum size.
    fn contribution(&self, use_max: bool) -> f32 {
        let base = self.base.unwrap_or(self.max);
        let mut contribution = if use_max { self.max } else { self.min };
        if self.grow == 0.0 {
            contribution = contribution.min(base);
        }
        if self.shrink == 0.0 {
            contribution = contribution.max(base);
        }
        contribution.clamp(self.lo, self.hi)
    }
}

/// Flex §9.9.1: the intrinsic main size of a row container from its items'
/// min- or max-content contributions, flexed with the chosen flex fraction.
fn flex_fraction_size(items: &[FlexFraction], use_max: bool) -> f32 {
    struct Row {
        base: f32,
        grow: f32,
        scaled_shrink: f32,
        fraction: f32,
        contribution: f32,
    }
    let rows: Vec<Row> = items
        .iter()
        .map(|f| {
            let base = f.base.unwrap_or(f.max);
            let contribution = f.contribution(use_max);
            let diff = contribution - base;
            let scaled_shrink = f.shrink * base;
            let scale = |d: f32, factor: f32| if factor > 1.0 { d / factor } else { d * factor };
            let fraction = if diff > 0.0 { scale(diff, f.grow) } else if diff < 0.0 { scale(diff, scaled_shrink) } else { 0.0 };
            Row { base, grow: f.grow, scaled_shrink, fraction, contribution }
        })
        .collect();
    let mut chosen = rows.iter().map(|r| r.fraction).fold(f32::NEG_INFINITY, f32::max);
    if !chosen.is_finite() {
        chosen = 0.0;
    }
    if chosen <= 0.0 {
        // (A fraction of zero or less: each item keeps its own, floored and
        // clamped contribution, as an item that cannot shrink keeps its basis.)
        return rows.iter().zip(items).map(|(r, f)| r.contribution + f.extras).sum();
    }
    let sum_grow: f32 = rows.iter().map(|r| r.grow).sum();
    let sum_shrink: f32 = rows.iter().map(|r| r.scaled_shrink).sum();
    if chosen > 0.0 && sum_grow < 1.0 && sum_grow > 0.0 {
        chosen /= sum_grow;
    } else if chosen < 0.0 && sum_shrink < 1.0 {
        chosen *= sum_shrink;
    }
    rows.iter()
        .zip(items)
        .map(|(r, f)| {
            let flex = if chosen > 0.0 { r.grow * chosen } else if chosen < 0.0 { r.scaled_shrink * chosen } else { 0.0 };
            (r.base + flex).clamp(f.lo, f.hi).max(0.0) + f.extras
        })
        .sum()
}

/// Is `c` an item in an orthogonal writing mode, whose lines run along the
/// cross axis of a row?
pub(crate) fn lines_run_across_row(c: &LayoutBox) -> bool {
    c.wm_wrapper && c.wm_kind != crate::tree::WmKind::Flip && c.children.first().is_some_and(|r| r.kind != BoxKind::Image)
}

/// Whether a flex container is multi-line (`-webkit-box` does not
/// balance lines).
fn is_multi_line(style: &ComputedStyle) -> bool {
    style.flex_wrap != FlexWrap::NoWrap && !(style.webkit_box && style.flex_wrap_balance)
}

pub(crate) fn wraps_columns(style: &ComputedStyle) -> bool {
    matches!(style.flex_direction, FlexDirection::Column | FlexDirection::ColumnReverse) && is_multi_line(style)
}

/// [`break_lines`] as ranges of item indices, into `out`.
fn break_line_ranges(outers: &[f32], gap: f32, avail: f32, out: &mut Vec<std::ops::Range<usize>>) {
    let mut start = 0;
    let mut used = 0.0f32;
    for (i, &outer) in outers.iter().enumerate() {
        let needed = if i == start { outer } else { used + gap + outer };
        if i > start && needed > avail + 0.01 {
            out.push(start..i);
            start = i;
            used = outer;
        } else {
            used = needed;
        }
    }
    out.push(start..outers.len());
}

/// Greedy line breaking of outer main sizes in `avail` (§9.3).
fn break_lines(outers: &[f32], gap: f32, avail: f32) -> Vec<Vec<usize>> {
    let mut lines: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut used = 0.0f32;
    for (i, &outer) in outers.iter().enumerate() {
        let needed = if cur.is_empty() { outer } else { used + gap + outer };
        if !cur.is_empty() && needed > avail + 0.01 {
            lines.push(std::mem::take(&mut cur));
            used = outer;
        } else {
            used = needed;
        }
        cur.push(i);
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

/// `flex-wrap: balance`: the narrowest line length that breaks the items
/// into as many lines as greedy breaking in `avail` does (at least
/// `flex-line-count`, at most one line per item).
fn balanced_width(outers: &[f32], gap: f32, avail: f32, line_count: Option<u32>) -> f32 {
    let count = |w: f32| break_lines(outers, gap, w).len();
    let target = count(avail).max(line_count.unwrap_or(1) as usize).min(outers.len());
    let widest = outers.iter().copied().fold(0.0f32, f32::max);
    let total: f32 = outers.iter().sum::<f32>() + gap * (outers.len() - 1) as f32;
    let (mut lo, mut hi) = (widest, total.min(avail).max(widest));
    if count(lo) > target {
        // Searching between the widest item and the greedy length.
        for _ in 0..40 {
            let mid = (lo + hi) / 2.0;
            if count(mid) <= target {
                hi = mid;
            } else {
                lo = mid;
            }
            if hi - lo < 0.01 {
                break;
            }
        }
        hi
    } else {
        lo
    }
}

/// Whether a box's intrinsic widths can depend on its definite height:
/// replaced and aspect-ratio boxes, flex/grid containers, and contents
/// with percentage heights.
fn may_use_definite_height(c: &LayoutBox) -> bool {
    use crate::tree::Formatting;
    // Memoized in bits 2-3 of `pct_dependent` while the box is reused.
    match c.pct_dependent.get() >> 2 {
        1 => return false,
        2 => return true,
        _ => {}
    }
    let r = c.kind == BoxKind::Image
        || c.style.aspect_ratio().is_some()
        // (A column-wrap container's width follows its height.)
        || (c.formatting == Formatting::Flex && is_multi_line(&c.style) && matches!(c.style.flex_direction, FlexDirection::Column | FlexDirection::ColumnReverse))
        || c.children.iter().any(|g| g.style.height.has_percent() || g.style.max_height.has_percent() || g.style.min_height.has_percent());
    c.pct_dependent.set((c.pct_dependent.get() & 3) | if r { 8 } else { 4 });
    r
}

/// Whether a flex item is stretched in the cross axis of `container`:
/// `align-self` stretch (or normal), an auto cross size and no auto
/// cross-axis margins (row containers).
pub(crate) fn stretches_in_cross(c: &LayoutBox, container: &ComputedStyle) -> bool {
    let align = if c.style.align_self == ItemAlign::Auto { container.align_items } else { c.style.align_self };
    let mods = if c.style.align_self == ItemAlign::Auto { rabbithole_style::AlignMods::of_item(container.align_items, container.align_items_flags) } else { rabbithole_style::AlignMods::of_item(c.style.align_self, c.style.align_self_flags) };
    matches!(align, ItemAlign::Stretch | ItemAlign::Normal) && mods.pos == AlignPos::Flex && c.style.height.is_auto() && !c.style.margin.top.is_auto() && !c.style.margin.bottom.is_auto()
}

/// The preferred aspect ratio (width / height) of a flex item: its
/// `aspect-ratio`, else a replaced element's natural ratio.
pub(crate) fn item_ratio(b: &LayoutBox) -> Option<f32> {
    let css = b.style.aspect_ratio();
    if b.style.aspect_ratio_auto && b.kind == BoxKind::Image {
        return natural_ratio(b).or(css);
    }
    css.or_else(|| natural_ratio(b))
}

/// Whether [`item_ratio`] comes from the `aspect-ratio` property.
fn item_ratio_is_css(b: &LayoutBox) -> bool {
    !(b.style.aspect_ratio_auto && b.kind == BoxKind::Image && natural_ratio(b).is_some())
}

/// A replaced element's natural aspect ratio.
fn natural_ratio(b: &LayoutBox) -> Option<f32> {
    if b.kind != BoxKind::Image {
        return None;
    }
    if let Some(img) = b.image.as_ref().filter(|i| !i.broken) {
        return img.natural_ratio();
    }
    let (w, h) = (b.attr_size.0.unwrap_or(0.0), b.attr_size.1.unwrap_or(0.0));
    (w > 0.0 && h > 0.0).then(|| w / h)
}

/// Whether an item takes part in baseline alignment: `baseline` items of
/// a row container without cross-axis auto margins.
fn participates_in_baseline(it: &FlexItem, axis: Axis) -> bool {
    it.align == ItemAlign::Baseline
        && match axis {
            Axis::Row => !it.edges.auto.top && !it.edges.auto.bottom,
            Axis::Column => !it.edges.auto.left && !it.edges.auto.right,
        }
}

/// Map `start`/`end`/`left`/`right` of a content-distribution value to
/// flex-relative positions. `reversed` says whether the axis runs against
/// the writing mode (reverse direction or wrap-reverse); `physical` is
/// Some(whether main-start is at the right) for a horizontal main axis.
fn flex_relative(dist: ContentDistribution, mods: AlignMods, reversed: bool, physical: Option<bool>) -> ContentDistribution {
    let start = |at_start: bool| if at_start { ContentDistribution::FlexStart } else { ContentDistribution::FlexEnd };
    match (mods.pos, physical) {
        (AlignPos::Start | AlignPos::SelfStart, _) | (AlignPos::Left | AlignPos::Right, None) => start(!reversed),
        (AlignPos::End | AlignPos::SelfEnd, _) => start(reversed),
        (AlignPos::Left, Some(right_start)) => start(!right_start),
        (AlignPos::Right, Some(right_start)) => start(right_start),
        (AlignPos::Flex, _) => dist,
    }
}

/// The alignment used when the items overflow (negative free space):
/// `safe` aligns to the start, and the distributed values fall back to
/// `flex-start` / `safe center` (CSS Align §4.3).
fn overflow_fallback(dist: ContentDistribution, mods: AlignMods, free: f32, reversed: bool) -> ContentDistribution {
    if free >= 0.0 {
        return dist;
    }
    match dist {
        ContentDistribution::SpaceAround | ContentDistribution::SpaceEvenly | ContentDistribution::SpaceBetween | ContentDistribution::Stretch => ContentDistribution::FlexStart,
        _ if mods.safe => if reversed { ContentDistribution::FlexEnd } else { ContentDistribution::FlexStart },
        d => d,
    }
}

/// What a flex item was measured with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MeasureKey {
    /// For the height of a column's item (else for a row's, at its width).
    column: bool,
    /// Its content width (`None`: shrink to fit).
    size: Option<f32>,
    cbw: f32,
    cbh: Option<f32>,
    ortho_scroller: Option<f32>,
}

/// A flex item's measuring layout: see `LayoutBox::flex_measure`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Measured {
    key: MeasureKey,
    /// The height it came out with, and in a row its baseline.
    cross: f32,
    ascent: f32,
}

impl Measured {
    fn keep(self, item: &mut LayoutBox) {
        match &mut item.flex_measure {
            Some(slot) => **slot = self,
            slot => *slot = Some(Box::new(self)),
        }
    }
}

/// A column whose items grow into a height it is given.
fn column_with_growing_items(b: &LayoutBox) -> bool {
    b.formatting == crate::tree::Formatting::Flex
        && matches!(b.style.flex_direction, rabbithole_style::FlexDirection::Column | rabbithole_style::FlexDirection::ColumnReverse)
        && b.children.iter().any(|c| c.is_in_flow() && c.style.flex_grow > 0.0)
}

/// Whether laying out `b` with a definite content height (rather than an
/// auto one that comes out the same) can change its contents: children
/// sized by percentages of that height, also through nested flex and grid
/// containers (whose stretched or flexed items become definite).
pub(crate) fn depends_on_definite_height(b: &LayoutBox) -> bool {
    use crate::tree::Formatting;
    match b.pct_dependent.get() & 3 {
        1 => return false,
        2 => return true,
        _ => {}
    }
    let pct = |c: &LayoutBox| c.style.height.has_percent() || c.style.min_height.has_percent() || c.style.max_height.has_percent();
    let dep = if matches!(b.formatting, Formatting::Flex | Formatting::Grid) {
        // Items with percentage sizes or flex bases, and items whose
        // contents resolve percentages against them.
        b.children.iter().any(|c| {
            c.is_in_flow()
                && (pct(c) || c.style.flex_basis.has_percent()
                    || match c.formatting {
                    Formatting::Flex | Formatting::Grid => depends_on_definite_height(c),
                    Formatting::Block | Formatting::Inline => c.children.iter().any(|g| g.is_in_flow() && pct(g)),
                    _ => false,
                })
        })
    } else {
        b.children.iter().any(|c| c.is_in_flow() && (pct(c) || (matches!(c.formatting, Formatting::Flex | Formatting::Grid) && depends_on_definite_height(c))))
    };
    b.pct_dependent.set((b.pct_dependent.get() & !3) | if dep { 2 } else { 1 });
    dep
}

pub(crate) fn px_or_zero(l: Length) -> f32 {
    match l {
        Length::Px(v) => v,
        _ => 0.0,
    }
}
