//! Grid lanes layout (CSS Grid Layout Level 3, `display: grid-lanes`,
//! <https://drafts.csswg.org/css-grid-3/>): tracks exist in one axis only
//! (the grid axis); items flow into the track ("lane") whose running
//! position is smallest, within the `fit-tolerance` (§4.4), and stack in
//! the other (stacking) axis.
//!
//! Column lanes (the default) take their tracks from
//! `grid-template-columns` and stack items downwards; row lanes
//! (`grid-lanes-direction: row`, or only `grid-template-rows` given) take
//! them from `grid-template-rows` and stack items in the inline direction.

use super::*;

/// An in-flow item of a grid lanes container.
#[derive(Clone, Copy)]
struct LaneItem {
    idx: usize,
    /// Number of tracks spanned.
    span: usize,
    /// Start track of a definite grid-axis placement.
    fixed: Option<usize>,
    edges: ItemEdges,
    justify: ItemAlign,
    align: ItemAlign,
    /// `safe` overflow alignment (justify, align).
    safe: (bool, bool),
}

/// Is `b` laid out in row lanes (block axis = grid axis)?
fn row_lanes(b: &LayoutBox) -> bool {
    if let Some(rows)=subgrid::rows(b) {return rows;}
    let style=&b.style;
    match style.grid_lanes_direction.rows {
        Some(r) => r,
        None => {
            // A computed subgrid request is not an independent explicit axis.
            // Once inherited, its actual tracks establish the used direction.
            let standalone = |list: &[TrackListItem]| !list.is_empty() && !matches!(list.first(), Some(TrackListItem::Subgrid { .. }));
            !standalone(&style.grid_template_columns) && standalone(&style.grid_template_rows)
        }
    }
}

/// The tie threshold of the placement algorithm (`fit-tolerance`; `normal`
/// is 1em), resolved against the grid-axis content size.
fn tolerance(style: &ComputedStyle, grid_size: impl FnOnce() -> f32) -> f32 {
    match style.fit_tolerance {
        None => style.font_size,
        Some(Length::Px(v)) => v.max(0.0),
        Some(l) => l.resolve_or_zero(grid_size()).max(0.0),
    }
}

fn intrinsic_row_content_height(style: &ComputedStyle, cbw: f32, rows_extent: f32) -> f32 {
    let min_h = definite_height_limit(style, cbw, false).unwrap_or(0.0);
    let max_h = definite_height_limit(style, cbw, true).unwrap_or(f32::INFINITY);
    rows_extent.min(max_h).max(min_h)
}

struct Placement {
    /// Start track per item.
    start: Vec<usize>,
    /// Offset of each item's margin box in the stacking axis.
    pos: Vec<f32>,
    /// End of the stacking range (0 without items).
    range: f32,
}

/// §4.4 placement over `n` tracks: `size(i, start)` lays item `i` out in
/// its tracks and returns its outer size in the stacking axis.
#[allow(clippy::too_many_arguments)]
fn place(items: &[LaneItem], tracks: &[Track], tol: f32, gap: f32, reverse: bool, dense: bool, mut size: impl FnMut(usize, usize) -> f32) -> Placement {
    let n = tracks.len();
    let mut running = vec![0.0f32; n];
    let mut used = vec![false; n];
    // Occupied [start, end) stacking intervals per track (dense packing).
    let mut taken: Vec<Vec<(f32, f32)>> = vec![Vec::new(); n];
    let mut cursor = 0usize;
    let mut pos = Vec::with_capacity(items.len());
    let mut item_starts = Vec::with_capacity(items.len());
    for (i, it) in items.iter().enumerate() {
        let span = it.span.min(n).max(1);
        let saved_cursor = cursor;
        let s = match it.fixed {
            Some(s) => s.min(n - span),
            None => {
                // Candidate start lines in placement order.
                let lines: Vec<usize> = if reverse { (0..=n - span).rev().collect() } else { (0..=n - span).collect() };
                let open = |l: usize| !tracks[l..l + span].iter().any(|t| t.collapsed);
                let max_pos = |l: usize| running[l..l + span].iter().cloned().fold(0.0f32, f32::max);
                let min = lines.iter().filter(|&&l| open(l)).map(|&l| max_pos(l)).fold(f32::INFINITY, f32::min);
                let possible: Vec<usize> = (0..lines.len()).filter(|&k| open(lines[k]) && max_pos(lines[k]) <= min + tol).collect();
                let k = possible.iter().copied().find(|&k| k >= cursor).or_else(|| possible.first().copied()).unwrap_or(0);
                cursor = k + span;
                lines[k]
            }
        };
        let p = running[s..s + span].iter().cloned().fold(0.0f32, f32::max);
        // A negative outer size (negative margins larger than the item)
        // takes back the gap after it, but never moves the running
        // position before the item's own start.
        let outer = size(i, s);
        let sz = outer.max(0.0);
        // §4.4 step 4: dense packing backfills an earlier skipped space of
        // the same total track size.
        if dense {
            let width = |l: usize| tracks[l..l + span].iter().map(|t| t.base).sum::<f32>();
            let w0 = width(s);
            let starts: Vec<usize> = match it.fixed {
                Some(_) => vec![s],
                None => (0..=n - span).filter(|&l| !tracks[l..l + span].iter().any(|t| t.collapsed)).collect(),
            };
            let mut fits_at: Vec<(f32, usize)> = Vec::new();
            for &l in &starts {
                if (width(l) - w0).abs() > 0.01 {
                    continue;
                }
                let mut cands: Vec<f32> = vec![0.0];
                for t in l..l + span {
                    cands.extend(taken[t].iter().map(|&(_, e)| e + gap));
                }
                cands.sort_by(|a, b| a.total_cmp(b));
                for y in cands {
                    let fits = (l..l + span).all(|t| y + sz + gap <= running[t] + 0.01 && taken[t].iter().all(|&(a, e)| y + 0.01 >= e + gap || y + sz + gap <= a + 0.01));
                    if fits {
                        fits_at.push((y, l));
                        break;
                    }
                }
            }
            // The highest space; among those within the tolerance of it,
            // the start-most.
            let top = fits_at.iter().map(|f| f.0).fold(f32::INFINITY, f32::min);
            let best = fits_at.iter().filter(|f| f.0 <= top + tol).min_by_key(|f| f.1).copied();
            if let Some((y, l)) = best {
                if y + 0.01 < p {
                    if l != s {
                        size(i, l);
                    }
                    for t in l..l + span {
                        taken[t].push((y, y + sz));
                    }
                    cursor = saved_cursor;
                    pos.push(y);
                    item_starts.push(l);
                    continue;
                }
            }
        }
        for t in s..s + span {
            taken[t].push((p, p + sz));
            running[t] = p.max(p + outer + gap);
            used[t] = true;
        }
        pos.push(p);
        item_starts.push(s);
    }
    let range = (0..n).filter(|&t| used[t]).map(|t| running[t] - gap).fold(0.0f32, f32::max);
    Placement { start: item_starts, pos, range }
}

/// The end of each item's stacking-axis alignment container (§6.4): the
/// next item in any of its tracks (less the gap), or `end` (the end of the
/// container's stacking extent) for the last items.
fn stacking_limits(items: &[LaneItem], pl: &Placement, gap: f32, end: f32) -> Vec<f32> {
    (0..items.len())
        .map(|i| {
            let (s, e) = (pl.start[i], pl.start[i] + items[i].span);
            let mut limit = end.max(pl.range);
            for j in 0..items.len() {
                let (sj, ej) = (pl.start[j], pl.start[j] + items[j].span);
                if j != i && sj < e && s < ej && pl.pos[j] > pl.pos[i] + 0.01 {
                    limit = limit.min(pl.pos[j] - gap);
                }
            }
            limit
        })
        .collect()
}

/// Its last baseline is the lowest of any item placed last in its track.
fn column_lanes_last_baseline(b: &LayoutBox, items: &[LaneItem], placement: &Placement, tracks: usize) -> u32 {
    let mut last_in_track = vec![None; tracks];
    for (index, item) in items.iter().enumerate() {
        let start = placement.start[index];
        let end = (start + item.span).min(tracks);
        for last in &mut last_in_track[start..end] {
            if last.is_none_or(|other: usize| placement.pos[index] >= placement.pos[other]) {
                *last = Some(index);
            }
        }
    }
    // Items with a baseline of their own come before synthesized ones.
    last_in_track.into_iter().flatten().map(|index| {
        let index = items[index].idx;
        let child = &b.children[index];
        let own = child.last_baseline();
        (index as u32, own.is_some(), own.unwrap_or_else(|| b.synthesized_baseline_of(child)))
    }).max_by(|a, b| a.1.cmp(&b.1).then(a.2.total_cmp(&b.2))).map_or(crate::tree::FLEX_BASELINE_NONE, |(index, ..)| index)
}

/// A column-lanes container takes its first stacking-axis baseline from
/// the highest baseline of any item placed first in its track (Grid3 §6.5).
fn column_lanes_first_baseline(b: &LayoutBox, items: &[LaneItem], placement: &Placement, tracks: usize) -> u32 {
    let mut first_in_track = vec![None; tracks];
    for (index, item) in items.iter().enumerate() {
        let start = placement.start[index];
        let end = (start + item.span).min(tracks);
        for first in &mut first_in_track[start..end] {
            if first.is_none_or(|other: usize| placement.pos[index] < placement.pos[other]) {
                *first = Some(index);
            }
        }
    }
    first_in_track.into_iter().flatten().map(|index| {
        let index = items[index].idx;
        let child = &b.children[index];
        let baseline = child.first_baseline().unwrap_or_else(|| b.synthesized_baseline_of(child));
        (index as u32, baseline)
    }).min_by(|a, b| a.1.total_cmp(&b.1)).map_or(crate::tree::FLEX_BASELINE_NONE, |(index, _)| index)
}

impl<'a> Layouter<'a> {
    /// Self-alignment of an item in the stacking axis within `free` space
    /// after it: stretch (re-laid out larger), center or end; the offset.
    fn lane_stack_align(&mut self, child: &mut LayoutBox, it: &LaneItem, align: ItemAlign, free: f32, cbw: f32, vertical: bool, cb_h: Option<f32>) -> f32 {
        if free <= 0.01 {
            return 0.0;
        }
        match align {
            ItemAlign::Stretch => {
                let bb = child.style.box_sizing == BoxSizing::BorderBox;
                let (size, pb, autos) = if vertical {
                    (child.style.height, it.edges.pb_v, it.edges.auto.top || it.edges.auto.bottom)
                } else {
                    (child.style.width, it.edges.pb_h, it.edges.auto.left || it.edges.auto.right)
                };
                if autos || child.kind == BoxKind::Image || resolve_size(size, if vertical { cb_h } else { Some(cbw) }, bb, pb).is_some() {
                    return 0.0;
                }
                let inner_w = (child.rect.w - it.edges.pb_h).max(0.0);
                let inner_h = (child.rect.h - it.edges.pb_v).max(0.0);
                let lcb = Cb { x: 0.0, width: if vertical { inner_w + it.edges.pb_h + it.edges.margin_sum(Axis::Row) } else { cbw }, height: cb_h };
                let mut bfc = Bfc::new();
                let margin = child.margin;
                if vertical {
                    self.forced_content_height = Some(inner_h + free);
                    self.layout_block(child, &lcb, 0.0, &mut bfc, WidthMode::Fixed(inner_w));
                } else {
                    self.forced_content_height = Some(inner_h);
                    self.layout_block(child, &lcb, 0.0, &mut bfc, WidthMode::Fixed(inner_w + free));
                }
                self.forced_content_height = None;
                child.margin = margin;
                0.0
            }
            ItemAlign::Center => free / 2.0,
            ItemAlign::FlexEnd => free,
            _ => 0.0,
        }
    }

    /// Absolutely positioned children (Grid3 §6.3): a positioned container
    /// gives those placed in the grid axis the span of their lines (the
    /// stacking axis spans the padding box); with auto insets they align
    /// in that span (or the content box) by their self-alignment, and
    /// start where a reversed track order or fill starts (`end` per axis).
    #[allow(clippy::too_many_arguments)]
    fn lanes_abspos(&mut self, b: &mut LayoutBox, tl: &TrackList, pos: &[f32], rows: bool, size: (f32, f32), mirror: bool, end: (bool, bool)) {
        if !b.children.iter().any(|c| c.flow == Flow::Absolute) {
            return;
        }
        let style = b.style.clone();
        let positioned = style.position != rabbithole_style::Position::Static;
        let (cx, cy) = (b.content_rect.x, b.content_rect.y);
        let pad = crate::block::resolve_edges(&style.padding, size.0);
        let n = tl.tracks.len() as i32 + 1;
        let line = |i: i32| -> f32 {
            match tl.tracks.len() {
                0 => 0.0,
                len => {
                    let i = i.clamp(0, len as i32) as usize;
                    if i < len { pos[i] } else { pos[len - 1] + tl.tracks[len - 1].base }
                }
            }
        };
        let rtl = style.direction == rabbithole_style::Direction::Rtl;
        for c in b.children.iter_mut().filter(|c| c.flow == Flow::Absolute) {
            let s = c.style.clone();
            let (gs, ge) = if rows { (&s.grid_row_start, &s.grid_row_end) } else { (&s.grid_column_start, &s.grid_column_end) };
            let (start, end_line) = line_specs(gs, ge, &tl.names, n);
            let a = match start { LineSpec::Line(l) => Some(l), _ => None };
            let e = match end_line {
                LineSpec::Line(l) => Some(l),
                LineSpec::Span(k) => a.map(|a| a.saturating_add(k)),
                LineSpec::Auto => None,
            };
            let a = match (a, start) { (None, LineSpec::Span(k)) => e.map(|e| e.saturating_sub(k)), (a, _) => a };
            let (a, e) = (a.filter(|l| (0..n).contains(l)), e.filter(|l| (0..n).contains(l)));
            let extent = if rows { size.1 } else { size.0 };
            let (g0, g1) = (a.map(line), e.map(line));
            let (lo, hi) = if mirror && !rows { (g1.map(|v| extent - v), g0.map(|v| extent - v)) } else { (g0, g1) };
            let justify = if s.justify_self == ItemAlign::Auto { (style.justify_items, style.justify_items_flags) } else { (s.justify_self, s.justify_self_flags) };
            let align = if s.align_self == ItemAlign::Auto { (style.align_items, style.align_items_flags) } else { (s.align_self, s.align_self_flags) };
            let explicit = |v: ItemAlign| matches!(v, ItemAlign::FlexStart | ItemAlign::FlexEnd | ItemAlign::Center);
            let fx = if end.0 && !explicit(justify.0) { 1.0 } else { static_align_factor(justify.0, justify.1, justify.0, justify.1, rtl, s.direction == rabbithole_style::Direction::Rtl) };
            let fy = if end.1 && !explicit(align.0) { 1.0 } else { static_align_factor(align.0, align.1, align.0, align.1, false, false) };
            // With the container as containing block, auto lines are its
            // padding edges, as in grid layout (Grid2 §9.1).
            let (px, py) = if positioned { ((pad.left, pad.right), (pad.top, pad.bottom)) } else { ((0.0, 0.0), (0.0, 0.0)) };
            let (grid_pad, other_pad, other_size) = if rows { (py, px, size.0) } else { (px, py, size.1) };
            let (s0, s1) = (lo.unwrap_or(-grid_pad.0), hi.unwrap_or(extent + grid_pad.1));
            let other = (-other_pad.0, other_size + other_pad.1);
            let (rect_x, rect_y) = if rows { (other, (s0, s1)) } else { ((s0, s1), other) };
            c.static_pos = (cx + rect_x.0, cy + rect_y.0);
            c.static_align = Some(crate::tree::StaticAlign { size: ((rect_x.1 - rect_x.0).max(0.0), (rect_y.1 - rect_y.0).max(0.0)), factor: (fx, fy), safe: (false, false) });
            if positioned && (lo.is_some() || hi.is_some()) {
                if let Some(node) = c.abs_node() {
                    let (p0, p1) = if rows { (cy - pad.top, cy + size.1 + pad.bottom) } else { (cx - pad.left, cx + size.0 + pad.right) };
                    let origin = if rows { cy } else { cx };
                    let (g0, g1) = (lo.map(|v| origin + v).unwrap_or(p0), hi.map(|v| origin + v).unwrap_or(p1));
                    let area = if rows {
                        Rect::new(cx - pad.left, g0, size.0 + pad.left + pad.right, (g1 - g0).max(0.0))
                    } else {
                        Rect::new(g0, cy - pad.top, (g1 - g0).max(0.0), size.1 + pad.top + pad.bottom)
                    };
                    self.abs_cb.insert(node, area);
                }
            }
        }
    }

    /// Build the grid-axis tracks and collect the items.
    #[allow(clippy::too_many_arguments)]
    fn lanes_setup(&mut self, b: &mut LayoutBox, style: &ComputedStyle, rows: bool, avail: Option<f32>, gap: f32, cbw: f32, origin: (f32, f32)) -> (TrackList, Vec<LaneItem>) {
        let list = if rows { &style.grid_template_rows } else { &style.grid_template_columns };
        if avail.is_none() || subgrid::shared(b, rows).is_some() || !intrinsic_auto_repeat(list) {
            let (tl, items, _) = self.lanes_setup_with(b, style, rows, avail, gap, cbw, origin, None, None);
            return (tl, items);
        }
        // Grid3 §3.2.1: an automatic repetition of intrinsic tracks is
        // counted from the sizes those tracks take when every item
        // contributes to each position it could occupy, with enough
        // repetitions for the largest span.
        let (before, per_rep) = auto_repeat_shape(list);
        let (_, items, _) = self.lanes_setup_with(b, style, rows, avail, gap, cbw, origin, None, Some(1));
        let span = items.iter().map(|it| it.span).max().unwrap_or(1);
        let provisional = span.div_ceil(per_rep.max(1)).clamp(1, 64);
        let (mut tl, items, lead) = self.lanes_setup_with(b, style, rows, avail, gap, cbw, origin, None, Some(provisional));
        let template = expand_tracks_sized(list, avail, gap, None, Some(provisional)).tracks.len();
        if rows {
            let widths = self.row_lane_widths(b, &tl, &items, gap, None, cbw, Some(cbw), MeasurePhase::Initial);
            self.size_row_lanes(b, &mut tl, &items, &widths, None, gap, cbw, false);
        } else {
            self.size_column_lanes(b, &mut tl, &items, GridSpace::MaxContent, gap, cbw, false);
        }
        let used: Vec<f32> = tl.tracks.iter().skip(lead).take(template).map(|t| t.base).collect();
        // The single-repetition sizes: the largest of each repeated track.
        let after = template.saturating_sub(before + per_rep * provisional);
        let mut sizes: Vec<f32> = used.iter().take(before).copied().collect();
        for j in 0..per_rep {
            sizes.push((0..provisional).filter_map(|r| used.get(before + r * per_rep + j)).copied().fold(0.0, f32::max));
        }
        sizes.extend(used.iter().skip(before + per_rep * provisional).take(after));
        let (tl, items, _) = self.lanes_setup_with(b, style, rows, avail, gap, cbw, origin, Some(&sizes), None);
        (tl, items)
    }

    /// [`Self::lanes_setup`] with the single-repetition `sizes` of an
    /// intrinsic automatic repetition; also returns the number of leading
    /// implicit tracks.
    #[allow(clippy::too_many_arguments)]
    fn lanes_setup_with(&mut self, b: &mut LayoutBox, style: &ComputedStyle, rows: bool, avail: Option<f32>, gap: f32, cbw: f32, origin: (f32, f32), sizes: Option<&[f32]>, reps: Option<usize>) -> (TrackList, Vec<LaneItem>, usize) {
        let (list, auto_list) = if rows { (&style.grid_template_rows, &style.grid_auto_rows) } else { (&style.grid_template_columns, &style.grid_auto_columns) };
        let mut tl = if subgrid::shared(b,rows).is_some() {subgrid::tracks(b,rows,avail,gap,self.repeat_cb)} else {if sizes.is_none()&&reps.is_none() {expand_tracks_for(style,rows,list,avail,gap,self.repeat_cb)} else {expand_tracks_sized(list,avail,gap,sizes,reps)}};
        let n_lines = tl.tracks.len() as i32 + 1;
        // Column lanes of an RTL container are mirrored after layout.
        let mirror = !rows && mirrored(b, &tl);
        let mut order: Vec<(i32, usize)> = Vec::new();
        for (i, c) in b.children.iter_mut().enumerate() {
            match c.flow {
                Flow::Absolute => {
                    c.static_pos = origin;
                    c.static_align = None;
                }
                _ => order.push((c.style.order, i)),
            }
        }
        order.sort_by_key(|&(o, i)| (o, i));
        let mut placements: Vec<(usize, Result<(i32, i32), i32>)> = Vec::new();
        for &(_, idx) in &order {
            let s = &b.children[idx].style;
            let (gs, ge) = if rows { (&s.grid_row_start, &s.grid_row_end) } else { (&s.grid_column_start, &s.grid_column_end) };
            let (start, end) = line_specs(gs, ge, &tl.names, n_lines);
            let mut p = self.item_pair(&b.children[idx],rows,start,end);
            if tl.inherited.is_some() {p=subgrid::clamp_placement(p,tl.tracks.len());}
            placements.push((idx, p));
        }
        // Leading implicit tracks for lines before the explicit grid.
        let min_line = placements.iter().filter_map(|(_, p)| p.ok().map(|(s, _)| s)).min().unwrap_or(0).min(0);
        tl.prepend(-min_line, |_| Track::new(Sizing::Auto, Sizing::Auto));
        let mut max_end = tl.tracks.len() as i32;
        for (_, p) in placements.iter_mut() {
            match p {
                Ok((s, e)) => {
                    *s -= min_line;
                    *e -= min_line;
                    max_end = max_end.max(*e);
                }
                Err(k) => max_end = max_end.max(*k),
            }
        }
        if !placements.is_empty() {
            max_end = max_end.max(1);
        }
        let mut ai = 0usize;
        while (tl.tracks.len() as i32) < max_end {
            let ts = auto_list.get(ai % auto_list.len().max(1)).cloned().unwrap_or(TrackSize::Length(Length::Auto));
            let (min, max) = sizing_of(&ts, avail);
            tl.tracks.push(Track::new(min, max));
            tl.names.push(Vec::new());
            std::rc::Rc::make_mut(&mut tl.css_names).push(Vec::new());
            ai += 1;
        }
        // repeat(auto-fit): explicitly occupied tracks stay, then as many
        // free tracks as the auto-placed items span (§3.3.1).
        if tl.tracks.iter().any(|t| t.auto_fit) {
            let mut occupied = vec![false; tl.tracks.len()];
            let mut auto_spans = 0usize;
            for (_, p) in &placements {
                match p {
                    Ok((s, e)) => (*s..*e).for_each(|t| occupied[t as usize] = true),
                    Err(k) => auto_spans += *k as usize,
                }
            }
            for (t, track) in tl.tracks.iter_mut().enumerate() {
                if occupied[t] || !track.auto_fit {
                    continue;
                }
                if auto_spans > 0 {
                    auto_spans -= 1;
                } else {
                    track.collapsed = true;
                }
            }
        }
        let dir = style.grid_lanes_direction;
        let align_row_baselines = rows && !dir.fill_reverse && !dir.track_reverse;
        let items = placements
            .into_iter()
            .map(|(idx, p)| {
                let cs = b.children[idx].style.clone();
                let (span, fixed) = match p {
                    Ok((s, e)) => ((e - s).max(1) as usize, Some(s as usize)),
                    Err(k) => (k.max(1) as usize, None),
                };
                let align = if cs.align_self == ItemAlign::Auto {
                    (style.align_items, style.align_items_flags)
                } else {
                    (cs.align_self, cs.align_self_flags)
                };
                LaneItem {
                    idx,
                    span,
                    fixed,
                    edges: ItemEdges::new(&cs, cbw),
                    justify: if cs.justify_self == ItemAlign::Auto {
                        justify_for_pass(style.justify_items, style.justify_items_flags, cs.direction == rabbithole_style::Direction::Rtl, mirror)
                    } else {
                        justify_for_pass(cs.justify_self, cs.justify_self_flags, cs.direction == rabbithole_style::Direction::Rtl, mirror)
                    },
                    safe: (
                        match cs.justify_self { ItemAlign::Auto => style.justify_items_flags, _ => cs.justify_self_flags }.has(rabbithole_style::AlignFlags::SAFE),
                        align.1.has(rabbithole_style::AlignFlags::SAFE),
                    ),
                    // Row lanes can share last baselines along their grid axis.
                    align: if align_row_baselines { align.0 } else { last_baseline_as_end(align) },
                }
            })
            .collect();
        (tl, items, (-min_line) as usize)
    }

    /// Every position an item may take in the grid axis (§3.4): its
    /// definite placement, or each start line for an auto-placed item.
    fn lane_positions(it: &LaneItem, tracks: &[Track]) -> Vec<usize> {
        let n = tracks.len();
        let span = it.span.min(n).max(1);
        match it.fixed {
            Some(s) => vec![s.min(n - span)],
            None => (0..=n - span).filter(|&l| !tracks[l..l + span].iter().any(|t| t.collapsed)).collect(),
        }
    }

    fn lane_grid_item(it: &LaneItem, start: usize, rows: bool) -> GridItem {
        let span = (start as i32, (start + it.span) as i32);
        GridItem {
            idx: it.idx,
            area: if rows { Area { row: span, col: (0, 1) } } else { Area { row: (0, 1), col: span } },
            edges: it.edges,
            justify: it.justify,
            align: it.align,
            column_names: !rows&&it.fixed.is_some(),
            row_names: rows&&it.fixed.is_some(),
            parent_lanes_auto: it.fixed.is_none(),
            safe: it.safe,
        }
    }

    /// Column-lane track sizing: every item contributes to every position
    /// it could take.
    fn size_column_lanes(&mut self, b: &mut LayoutBox, tl: &mut TrackList, items: &[LaneItem], space: GridSpace, gap: f32, cbw: f32, stretch: bool) {
        if tl.inherited.is_some() {return;}
        let mut virt = Vec::new();
        for it in items {
            if subgrid::requests(&b.children[it.idx])!=(false,false) {
                self.grid_work.charge(if it.fixed.is_some() {1} else {tl.tracks.len().saturating_sub(it.span.min(tl.tracks.len())).saturating_add(1)});
            }
            for s in Self::lane_positions(it, &tl.tracks) {
                let mut item=Self::lane_grid_item(it,s,false);
                subgrid::item_edges(b,&mut item,gap,0.);
                virt.push(item);
            }
        }
        let geometry=GridGeometry{inline:match space {GridSpace::Definite(size)=>Some(size),_=>None},block:subgrid::known_block_size(b,cbw)};
        let contribs = self.projected_columns(b,&virt,tl,None,gap,0.,cbw,geometry,MeasurePhase::Initial);
        size_tracks_with_space(&mut tl.tracks, &contribs, space, gap, stretch);
    }

    /// Inner (content-box) width of an item in the stacking axis of row
    /// lanes: definite, or fit-content within `avail` (`None` = the
    /// max-content size, `Some(0)` = min-content).
    fn lane_item_width(&mut self, child: &mut LayoutBox, it: &LaneItem, cbw: f32, avail: Option<f32>) -> f32 {
        let bb = child.style.box_sizing == BoxSizing::BorderBox;
        let style = child.style.clone();
        match resolve_size(style.width, Some(cbw), bb, it.edges.pb_h) {
            Some(w) => self.clamp_width(&style, w, cbw, it.edges.pb_h),
            None if child.kind == BoxKind::Image => self.replaced_size(child, Some(cbw), None, it.edges.pb_h).0,
            None => {
                let (min, max) = self.intrinsic(child);
                let room = avail.map(|a| (a - it.edges.pb_h - it.edges.margin_sum(Axis::Row)).max(0.0)).unwrap_or(f32::INFINITY);
                let width=match style.width {
                    Length::MinContent=>min,
                    Length::MaxContent=>max,
                    _=>crate::block::shrink_to_fit(min,max,room),
                };
                self.clamp_width(&style,width,cbw,it.edges.pb_h)
            }
        }
    }

    /// Outer height of a row-lane item laid out `inner_w` wide.
    fn lane_item_height(&mut self, child: &mut LayoutBox, it: &LaneItem, inner_w: f32, cbw: f32) -> f32 {
        let _probe = self.grid_publication.probe_grid();
        let bb = child.style.box_sizing == BoxSizing::BorderBox;
        let mv = it.edges.margin_sum(Axis::Column);
        if let Some(h) = resolve_size(child.style.height, None, bb, it.edges.pb_v) {
            return h + it.edges.pb_v + mv;
        }
        let cb = Cb { x: 0.0, width: cbw, height: None };
        let mut bfc = Bfc::new();
        self.forced_content_height = None;
        self.layout_block(child, &cb, 0.0, &mut bfc, WidthMode::Fixed(inner_w));
        child.rect.h + mv
    }

    /// Supply a definite shared row span before asking a subgrid for its
    /// inline contribution. Unresolved row tracks wait for the row pass.
    #[allow(clippy::too_many_arguments)]
    fn row_lane_widths(&mut self,b:&mut LayoutBox,tl:&TrackList,items:&[LaneItem],row_gap:f32,row_available:Option<f32>,cbw:f32,available:Option<f32>,phase:MeasurePhase)->Vec<f32> {
        let _probe = self.grid_publication.probe_grid();
        let align=b.style.align_content;
        items.iter().map(|it| {
            let child=&mut b.children[it.idx];
            let (columns,rows)=subgrid::requests(child);
            let start=it.fixed.unwrap_or(0);
            if rows {self.grid_work.tracks(tl);}
            // Rows of unknown sizes still give the span and line names.
            let rows=if !rows {None} else if phase==MeasurePhase::Initial {subgrid::fixed_section_aligned(tl,start,start+it.span,row_gap,it.fixed.is_some(),row_available,align).or_else(||Some(subgrid::sizing_section_aligned(tl,start,start+it.span,row_gap,it.fixed.is_some(),row_available,align)))}
                else {let (positions,_)=subgrid::positions(tl,row_gap,row_available,align);Some(subgrid::section(tl,&positions,start,start+it.span,row_gap,it.fixed.is_some()))};
            self.with_subgrid(child,columns.then_some(subgrid::AxisInheritance::Stacking),rows,cbw,|this,child|this.lane_item_width(child,it,cbw,available))
        }).collect()
    }

    /// Row-lane track sizing; the items are `widths[i]` wide.
    fn size_row_lanes(&mut self, b: &mut LayoutBox, tl: &mut TrackList, items: &[LaneItem], widths: &[f32], avail: Option<f32>, gap: f32, cbw: f32, stretch: bool) -> Vec<Contribution> {
        if tl.inherited.is_some() {return Vec::new();}
        let contribs=self.lane_row_contributions(b,tl,items,widths,gap,avail,cbw,MeasurePhase::Initial);
        size_tracks(&mut tl.tracks, &contribs, avail, gap, stretch);
        contribs
    }

    #[allow(clippy::too_many_arguments)]
    fn lane_row_contributions(&mut self,b:&mut LayoutBox,tl:&TrackList,items:&[LaneItem],widths:&[f32],gap:f32,row_available:Option<f32>,cbw:f32,phase:MeasurePhase)->Vec<Contribution> {
        let _probe = self.grid_publication.probe_grid();
        let align=b.style.align_content;
        let mut contribs = Vec::new();
        // Baseline-aligned items' contributions include their shims; those
        // of subgrid items share the groups too (Grid2 §11.5 step 1).
        let dir=b.style.grid_lanes_direction;
        let baselines_apply=!dir.fill_reverse&&!dir.track_reverse;
        let container=b.style.clone();
        let mut baselines:Vec<(usize,baseline::ItemBaseline)>=Vec::new();
        for (it, &w) in items.iter().zip(widths) {
            if !subgrid::requests(&b.children[it.idx]).1&&baselines_apply&&it.align==ItemAlign::Baseline {
                // Laid out once: positions differ only in the edge layers.
                let mut inner:Option<f32>=None;
                for s in Self::lane_positions(it,&tl.tracks) {
                    let mut gi=Self::lane_grid_item(it,s,true);
                    subgrid::item_edges(b,&mut gi,0.,gap);
                    let child=&mut b.children[it.idx];
                    if !baseline::eligible(child,&gi,&tl.tracks,true) {break;}
                    let mv=gi.edges.margin_sum(Axis::Column);
                    let h=match inner {
                        Some(inner)=>inner+mv,
                        None=>{
                            let mut lane=*it;lane.edges=gi.edges;
                            let h=self.lane_item_height(child,&lane,w,cbw);
                            if resolve_size(child.style.height,None,child.style.box_sizing==BoxSizing::BorderBox,it.edges.pb_v).is_some() {
                                let cb=Cb{x:0.0,width:cbw,height:None};
                                let mut bfc=Bfc::new();
                                self.forced_content_height=None;
                                self.layout_block(child,&cb,0.0,&mut bfc,WidthMode::Fixed(w));
                            }
                            inner=Some(h-mv);
                            h
                        }
                    };
                    baselines.push((contribs.len(),baseline::measure(&container,child,&gi,true)));
                    contribs.push(Contribution{start:s,end:s+it.span.min(tl.tracks.len()),min:h,max:h,auto_min:false,minimum:h,baseline:None});
                }
                if inner.is_some() {continue;}
            }
            if tl.inherited.is_none()&&subgrid::requests(&b.children[it.idx])==(false,false) {
                let h=self.lane_item_height(&mut b.children[it.idx],it,w,cbw);
                let low=self.orthogonal_min_height(&mut b.children[it.idx],it.edges.margin_sum(Axis::Column)).map_or(h,|low|low.min(h));
                let st=&b.children[it.idx].style;
                let auto_min=st.height.is_auto()&&st.min_height.is_auto()&&!crate::flex::is_scroll_container(st);
                let extras=it.edges.pb_v+it.edges.margin_sum(Axis::Column);
                for s in Self::lane_positions(it,&tl.tracks) {
                    let end=s+it.span.min(tl.tracks.len());
                    // The automatic minimum fits an area of fixed maximum tracks.
                    let min=match fixed_max_span(&tl.tracks,s as i32,end as i32,gap) {Some(limit) if auto_min=>low.min(limit.max(extras)),_=>low};
                    // An explicit minimum height with an automatic height is
                    // the minimum contribution (Grid2 §6.6).
                    let minimum=match st.min_height {Length::Px(m) if st.height.is_auto()=>{let bb=st.box_sizing==BoxSizing::BorderBox;let m=if bb {(m-it.edges.pb_v).max(0.)} else {m};(m+extras).min(min)},_=>min};
                    contribs.push(Contribution{start:s,end,min,max:h,auto_min,minimum,baseline:None});
                }
                continue;
            }
            self.grid_work.charge(if it.fixed.is_some() {1} else {tl.tracks.len().saturating_sub(it.span.min(tl.tracks.len())).saturating_add(1)});
            let positions=Self::lane_positions(it,&tl.tracks);
            let largest=if it.fixed.is_none() {subgrid::largest_automatic_layer(b,true,gap,it.span,&positions)} else {None};
            for s in positions {
                let mut item=Self::lane_grid_item(it,s,true);
                subgrid::item_edges(b,&mut item,0.,gap);
                if let Some((before,after))=largest {item.edges.margin.top=it.edges.margin.top+before;item.edges.margin.bottom=it.edges.margin.bottom+after;}
                let mut lane=*it;lane.edges=item.edges;
                let child=&mut b.children[it.idx];
                let (columns,rows)=subgrid::requests(child);
                if rows {self.grid_work.tracks(tl);}
                let columns=columns.then_some(subgrid::AxisInheritance::Stacking);
                let rows=rows.then(||subgrid::item_layer_source(subgrid::sizing_section_aligned(tl,s,s+it.span,gap,it.fixed.is_some(),row_available,align),&item,&child.style,true,cbw));
                let mut nested=self.with_subgrid(child,columns,rows,cbw,|this,child| {
                    if subgrid::shared(child,true).is_some() {this.subgrid_axis_contributions(child,true,GridGeometry { inline: Some(w), block: None },phase)}
                    else {let h=this.lane_item_height(child,&lane,w,cbw);vec![Contribution{start:0,end:it.span.min(tl.tracks.len()),min:h,max:h,auto_min:false,minimum:h,baseline:None}]}
                });
                if it.fixed.is_none() {nested=subgrid::automatic_contributions(&mut self.grid_work,nested,it.span);}
                for c in &mut nested {
                    c.start+=s;c.end+=s;
                    if let Some(tag)=&mut c.baseline {if baselines_apply {*tag=tag.shifted(s);} else {c.baseline=None;}}
                }
                self.grid_work.charge(nested.len());
                contribs.extend(nested);
            }
        }
        baseline::add_shims(&baselines,&mut contribs);
        baseline::reshare(&mut contribs);
        contribs
    }

    /// Lay out a grid lanes container's items; returns the content height.
    pub(crate) fn layout_grid_lanes(&mut self, b: &mut LayoutBox, cb: &Cb) -> f32 {
        self.grid_layouts += 1;
        b.column_groups = None;
        // Negative margins can stack items over earlier ones: items then
        // paint atomically, like inline blocks (Grid2 §9.5).
        b.grid_items_overlap = negative_item_margins(b);
        if self.grid_publication.enabled() { b.used_grid_tracks = [None, None]; }
        let style = b.style.clone();
        let rows = row_lanes(b);
        let cbw = cb.width;
        let (cx, cy) = (b.content_rect.x, b.content_rect.y);
        let col_gap = subgrid::gap(b,false,cbw);
        let row_gap = subgrid::gap(b,true,cb.height.unwrap_or(0.0));
        let dir = style.grid_lanes_direction;
        let dense = style.grid_lanes_dense || matches!(style.grid_auto_flow, GridAutoFlow::RowDense | GridAutoFlow::ColumnDense);
        if !rows {
            let avail = Some(cbw);
            let (mut tl, items) = self.lanes_setup(b, &style, false, avail, col_gap, cbw, (cx, cy));
            let stretch = stretches_tracks(&style, false);
            self.size_column_lanes(b, &mut tl, &items, GridSpace::Definite(cbw), col_gap, cbw, stretch);
            let (col_pos, _) = subgrid::positions(&tl, col_gap, avail, safe_fallback(style.justify_content, style.justify_content_flags, &tl, col_gap, avail));
            let mirror = mirrored(b, &tl);
            let tol = tolerance(&style, || cbw);
            let tracks = tl.tracks.clone();
            let mut placed: Vec<(f32, f32)> = vec![(0.0, 0.0); items.len()];
            let pl = place(&items, &tl.tracks, tol, row_gap, dir.track_reverse, dense, |i, s| {
                let it = &items[i];
                let mut gi = Self::lane_grid_item(it, s, false);
                subgrid::item_edges(b,&mut gi,col_gap,row_gap);
                let (ax, aw) = span_size(&tracks, &col_pos, s, s + it.span);
                let child = &mut b.children[it.idx];
                let (columns,rows)=subgrid::requests(child);
                if columns||rows {gi=subgrid::rebase_item(&gi,&child.style,cbw,aw);}
                let columns=columns.then(||subgrid::physical_columns(subgrid::section(&tl,&col_pos,s,s+it.span,col_gap,it.fixed.is_some()),mirror));
                let rows=rows.then_some(subgrid::AxisInheritance::Stacking);
                placed[i]=self.with_subgrid(child,columns,rows,aw,|this,child| {
                    subgrid::stretch_item(child,&mut gi);
                    let inner_w = this.grid_item_width(child, &gi, aw, cbw);
                    let lcb = Cb { x: 0.0, width: aw, height: cb.height };
                    if child.kind == BoxKind::Image && gi.justify == ItemAlign::Stretch && child.style.width.is_auto() && !gi.edges.auto.left && !gi.edges.auto.right {
                        // Stretched in the grid axis; a stretched stacking
                        // axis keeps the natural size instead of the ratio.
                        let h = (gi.align == ItemAlign::Stretch && child.style.height.is_auto()).then(|| this.replaced_size(child, None, None, gi.edges.pb_h).1);
                        this.layout_replaced_sized(child, &lcb, Some(inner_w), h, gi.edges.pb_h, gi.edges.pb_v);
                    } else {
                        let mut bfc = Bfc::new();
                        this.forced_content_height = None;
                        this.layout_block(child, &lcb, 0.0, &mut bfc, WidthMode::Fixed(inner_w));
                    }
                    let mut margin = gi.edges.margin;
                    let free = aw - (child.rect.w + margin.left + margin.right);
                    let free = if gi.safe.0 && free < 0.0 { 0.0 } else { free };
                    let dx = align_offset(gi.justify, gi.edges.auto.left, gi.edges.auto.right, free, &mut margin.left, &mut margin.right);
                    child.margin = margin;
                    (ax+dx+gi.edges.margin.left,child.rect.h+margin.top+margin.bottom)
                });
                placed[i].1
            });
            let extent = cb.height.unwrap_or(pl.range);
            let shift = stacking_shift(style.align_content, style.align_content_flags, extent - pl.range, dir.fill_reverse);
            let limits = stacking_limits(&items, &pl, row_gap, extent - shift);
            for (i, it) in items.iter().enumerate() {
                let (x, mut outer) = placed[i];
                let free = limits[i] - pl.pos[i] - outer;
                let s=pl.start[i];let (_,aw)=span_size(&tl.tracks,&col_pos,s,s+it.span);
                let mut item=Self::lane_grid_item(it,s,false);subgrid::item_edges(b,&mut item,col_gap,row_gap);
                let child=&mut b.children[it.idx];
                let (columns,rows)=subgrid::requests(child);
                let mut lane=*it;if columns||rows {lane.edges=subgrid::rebase_item(&item,&child.style,cbw,aw).edges;}
                let columns=columns.then(||subgrid::physical_columns(subgrid::section(&tl,&col_pos,s,s+it.span,col_gap,it.fixed.is_some()),mirror));
                let rows=rows.then_some(subgrid::AxisInheritance::Stacking);
                let off=self.with_subgrid(child,columns,rows,aw,|this,child|this.lane_stack_align(child,&lane,it.align,free,aw,true,cb.height));
                if it.align == ItemAlign::Stretch && free > 0.01 {
                    outer = b.children[it.idx].rect.h + b.children[it.idx].margin.top + b.children[it.idx].margin.bottom;
                }
                // A reversed fill mirrors the alignment container; the
                // self-alignment inside it keeps its physical start.
                let y = if dir.fill_reverse && matches!(it.align, ItemAlign::FlexStart | ItemAlign::FlexEnd) {
                    let rest = (limits[i] - pl.pos[i] - outer).max(0.0);
                    extent - (pl.pos[i] + shift) - outer - rest + off
                } else if dir.fill_reverse {
                    extent - (pl.pos[i] + shift + off) - outer
                } else {
                    pl.pos[i] + shift + off
                };
                let child = &mut b.children[it.idx];
                let (nx, ny) = (cx + x, cy + y + child.margin.top);
                child.translate(nx - child.rect.x, ny - child.rect.y);
                if mirror {
                    let (x, w, m) = (child.rect.x, child.rect.w, child.margin);
                    child.translate(2.0 * cx + cbw - 2.0 * x - w - m.right + m.left, 0.0);
                }
            }
            // Baseline self-alignment in the lanes (the grid axis); reversed
            // lanes keep the start fallback.
            if !mirror && !dir.fill_reverse && !dir.track_reverse && items.iter().any(|it| it.justify == ItemAlign::Baseline) {
                let lane_items: Vec<GridItem> = items.iter().enumerate().map(|(i, it)| { let mut gi = Self::lane_grid_item(it, pl.start[i], false); subgrid::item_edges(b, &mut gi, col_gap, row_gap); gi }).collect();
                self.align_item_baselines(b, &lane_items, (&tl.tracks, &col_pos), (&[], &[]), (cx, cy), false, &[false]);
            } else if !mirror && (dir.fill_reverse || dir.track_reverse) {
                // Without baseline alignment an item falls back to its own
                // start (end for `last baseline`, CSS Align 3 §9.3): a
                // `vertical-rl` item starts on the right.
                for (i, it) in items.iter().enumerate() {
                    let child = &mut b.children[it.idx];
                    if it.justify != ItemAlign::Baseline || !child.wm_wrapper || child.wm_transform.is_none_or(|m| m[2] > 0.0) {
                        continue;
                    }
                    let gi = Self::lane_grid_item(it, pl.start[i], false);
                    let (a, size) = span_size(&tl.tracks, &col_pos, gi.area.col.0.max(0) as usize, gi.area.col.1.max(0) as usize);
                    let x = if baseline::last_preference(&style, &child.style, false) { cx + a + child.margin.left } else { cx + a + size - child.margin.right - child.rect.w };
                    child.translate(x - child.rect.x, 0.0);
                }
            }
            b.flex_baselines[1] = column_lanes_last_baseline(b, &items, &pl, tl.tracks.len());
            if b.kind == BoxKind::InlineBlock {
                b.flex_baselines[0] = column_lanes_first_baseline(b, &items, &pl, tl.tracks.len());
            }
            if self.grid_publication.enabled() {
                b.used_grid_tracks[0] = resolved::capture(b, false, &tl, GridSpace::Definite(cbw), &mut self.grid_work);
            }
            let rtl = style.direction == rabbithole_style::Direction::Rtl;
            self.lanes_abspos(b, &tl, &col_pos, false, (cbw, extent), mirror, (dir.track_reverse != rtl, dir.fill_reverse));
            return pl.range;
        }

        // Row lanes: tracks are rows; items stack in the inline axis.
        let avail = cb.height;
        let (mut tl, items) = self.lanes_setup(b, &style, true, avail, row_gap, cbw, (cx, cy));
        let mut widths=self.row_lane_widths(b,&tl,&items,row_gap,avail,cbw,Some(cbw),MeasurePhase::Initial);
        let stretch = stretches_tracks(&style, true);
        let contribs = self.size_row_lanes(b, &mut tl, &items, &widths, avail, row_gap, cbw, stretch);
        let mut row_avail = avail;
        if avail.is_none() && tl.inherited.is_none() {
            row_avail = resize_rows_to_limits(&mut tl.tracks, &contribs, &style, cbw, None, row_gap, stretch);
        }
        // Percentage rows of an indefinite height resolve against the
        // height they sized as `auto` (as in grid layout, Grid2 §7.2.1).
        let mut content_height = None;
        if avail.is_none() && row_avail.is_none() && tl.inherited.is_none() && tl.tracks.iter().any(|t| t.deferred.is_some()) {
            let height = subgrid::positions(&tl, row_gap, row_avail, style.align_content).1;
            for t in tl.tracks.iter_mut() {
                if let Some(size) = t.deferred.take() {
                    (t.min, t.max) = super::sizing_of(&size, Some(height));
                }
                t.base = 0.0;
                t.limit = None;
                t.infinitely_growable = false;
            }
            super::size_tracks_with_space(&mut tl.tracks, &contribs, GridSpace::Definite(height), row_gap, stretch);
            row_avail = Some(height);
            content_height = Some(height);
        }
        if items.iter().any(|it|subgrid::requests(&b.children[it.idx]).1) {
            let adjusted=self.row_lane_widths(b,&tl,&items,row_gap,avail,cbw,Some(cbw),MeasurePhase::Adjusted);
            if adjusted!=widths {
                let contributions=self.lane_row_contributions(b,&tl,&items,&adjusted,row_gap,avail,cbw,MeasurePhase::Adjusted);
                if tl.inherited.is_none() {size_tracks(&mut tl.tracks,&contributions,avail,row_gap,stretch);}
                widths=adjusted;
            }
        }
        let (mut row_pos, rows_extent) = subgrid::positions(&tl, row_gap, row_avail, safe_fallback(style.align_content, style.align_content_flags, &tl, row_gap, row_avail));
        let rows_extent = content_height.unwrap_or(rows_extent);
        // A percentage row gap of an indefinite height is zero for sizing,
        // then resolves against the resulting height (CSS Align 3 §8.1).
        let row_gap = if avail.is_none() && tl.inherited.is_none() && !style.row_gap_normal && matches!(style.row_gap, Length::Percent(_) | Length::Calc(..) | Length::Math(_)) {
            // (Against the content height the container takes: the rows'
            // extent within its definite min-/max-height.)
            let used = style.row_gap.resolve_or_zero(intrinsic_row_content_height(&style, cbw, rows_extent)).max(0.0);
            if used != row_gap {
                row_pos = subgrid::positions(&tl, used, row_avail, safe_fallback(style.align_content, style.align_content_flags, &tl, used, row_avail)).0;
            }
            used
        } else {
            row_gap
        };
        let tol = tolerance(&style, || {
            avail.unwrap_or_else(|| intrinsic_row_content_height(&style, cbw, rows_extent))
        });
        let tracks = tl.tracks.clone();
        let mut placed = vec![(0.0, 0.0, None); items.len()];
        let pl = place(&items, &tl.tracks, tol, col_gap, dir.track_reverse, dense, |i, s| {
            let it = &items[i];
            let (ay, ah) = span_size(&tracks, &row_pos, s, s + it.span);
            let mut gi=Self::lane_grid_item(it,s,true);
            subgrid::item_edges(b,&mut gi,col_gap,row_gap);
            let child = &mut b.children[it.idx];
            let (columns,rows)=subgrid::requests(child);
            let block_basis = if rows {
                None
            } else {
                subgrid::item_block_basis(&tl, s, s + it.span, row_gap, ah)
            };
            let subgridded=columns||rows;
            let columns=columns.then_some(subgrid::AxisInheritance::Stacking);
            let rows=rows.then(||subgrid::section(&tl,&row_pos,s,s+it.span,row_gap,it.fixed.is_some()));
            let (y, outer_width) = self.with_subgrid(child,columns,rows,cbw,|this,child| {
                subgrid::stretch_item(child,&mut gi);
                let mut margin = gi.edges.margin;
                let stretch = matches!(gi.align, ItemAlign::Stretch | ItemAlign::Normal | ItemAlign::Auto)
                    && !gi.edges.auto.top && !gi.edges.auto.bottom
                    && child.style.height.is_auto() && child.kind != BoxKind::Image;
                let lcb = Cb { x:0.,width:cbw,height:Some(block_basis.unwrap_or(ah)) };
                let mut bfc = Bfc::new();
                if child.kind == BoxKind::Image && gi.align == ItemAlign::Stretch && child.style.height.is_auto() && !gi.edges.auto.top && !gi.edges.auto.bottom {
                    let h = (ah-gi.edges.pb_v-gi.edges.margin_sum(Axis::Column)).max(0.);
                    let w = (gi.justify == ItemAlign::Stretch && child.style.width.is_auto()).then(|| this.replaced_size(child, None, None, gi.edges.pb_h).0);
                    this.layout_replaced_sized(child, &lcb, w, Some(h), gi.edges.pb_h, gi.edges.pb_v);
                } else {
                    this.forced_content_height = if stretch {Some((ah-gi.edges.pb_v-gi.edges.margin_sum(Axis::Column)).max(0.))} else {None};
                    // The width of an orthogonal item is its block size: it
                    // follows from the height of its rows.
                    let orthogonal=!subgridded&&child.wm_wrapper&&child.wm_kind!=crate::tree::WmKind::Flip&&child.style.width.is_auto()
                        &&child.children.first().is_some_and(|inner|inner.kind!=BoxKind::Image);
                    let mode=if orthogonal {WidthMode::ShrinkToFit} else {WidthMode::Fixed(widths[i])};
                    this.layout_block(child,&lcb,0.,&mut bfc,mode);
                    this.forced_content_height = None;
                }
                let free=ah-(child.rect.h+margin.top+margin.bottom);
                let free=if gi.safe.1 && free<0. {0.} else {free};
                let dy=align_offset(gi.align,gi.edges.auto.top,gi.edges.auto.bottom,free,&mut margin.top,&mut margin.bottom);
                child.margin=margin;
                (ay+dy+gi.edges.margin.top,child.rect.w+margin.left+margin.right)
            });
            placed[i] = (y, outer_width, block_basis);
            outer_width
        });
        let extent = cbw;
        let rtl = style.direction == rabbithole_style::Direction::Rtl;
        let shift = stacking_shift(style.justify_content, style.justify_content_flags, extent - pl.range, dir.fill_reverse);
        let limits = stacking_limits(&items, &pl, col_gap, extent - shift);
        for (i, it) in items.iter().enumerate() {
            let (y, mut outer, block_basis) = placed[i];
            let free = limits[i] - pl.pos[i] - outer;
            let cb_height = block_basis.unwrap_or(b.children[it.idx].rect.h);
            let child=&mut b.children[it.idx];
            let (columns,rows)=subgrid::requests(child);
            let s=pl.start[i];
            let columns=columns.then_some(subgrid::AxisInheritance::Stacking);
            let rows=rows.then(||subgrid::section(&tl,&row_pos,s,s+it.span,row_gap,it.fixed.is_some()));
            let off=self.with_subgrid(child,columns,rows,cbw,|this,child|this.lane_stack_align(child,it,it.justify,free,cbw,false,Some(cb_height)));
            if it.justify == ItemAlign::Stretch && free > 0.01 {
                outer = b.children[it.idx].rect.w + b.children[it.idx].margin.left + b.children[it.idx].margin.right;
            }
            // The alignment container is mirrored by a reversed fill or RTL;
            // the self-alignment start is the right side only in RTL.
            let rest = (limits[i] - pl.pos[i] - outer).max(0.0);
            let x = if matches!(it.justify, ItemAlign::FlexStart | ItemAlign::FlexEnd) {
                let left = if dir.fill_reverse != rtl { extent - (pl.pos[i] + shift) - outer - rest } else { pl.pos[i] + shift };
                left + if rtl { rest - off } else { off }
            } else if dir.fill_reverse != rtl {
                extent - (pl.pos[i] + shift + off) - outer
            } else {
                pl.pos[i] + shift + off
            };
            let child = &mut b.children[it.idx];
            let (nx, ny) = (cx + x + child.margin.left, cy + y);
            child.translate(nx - child.rect.x, ny - child.rect.y);
        }
        // Baseline self-alignment in the lanes (the grid axis).
        if !dir.fill_reverse && !dir.track_reverse && items.iter().any(|it| it.align == ItemAlign::Baseline || b.children[it.idx].subgrid_baselines.is_some()) {
            let lane_items: Vec<GridItem> = items.iter().enumerate().map(|(i, it)| { let mut gi = Self::lane_grid_item(it, pl.start[i], true); subgrid::item_edges(b, &mut gi, col_gap, row_gap); gi }).collect();
            self.align_item_baselines(b, &lane_items, (&[], &[]), (&tl.tracks, &row_pos), (cx, cy), false, &[true]);
        }
        if self.grid_publication.enabled() {
            b.used_grid_tracks[1] = resolved::capture(b, true, &tl, subgrid::standalone_space(b, true, avail), &mut self.grid_work);
        }
        self.lanes_abspos(b, &tl, &row_pos, true, (cbw, row_avail.unwrap_or(rows_extent)), false, (dir.fill_reverse != rtl, dir.track_reverse));
        // The grid axis is the block axis. Preserve the used tracks,
        // not DOM order or the individual items' aligned border boxes.
        if self.in_column_flow && b.style.grid_lanes && tl.inherited.is_none() && tl.tracks.len() > 1
            && items.len() == b.children.len() && items.len() > tl.tracks.len()
            && items.iter().all(|it| it.span == 1)
        {
            let rows = tl.tracks.iter().zip(&row_pos).map(|(track, &y)| (cy + y, track.base)).collect();
            b.record_lane_rows(rows, items.iter().zip(pl.start).map(|(it, row)| (it.idx, row)));
        }
        rows_extent.max(0.0)
    }

    /// Intrinsic (min-content, max-content) widths of a grid lanes container.
    /// Project a subgrid's items through the parent's shared grid axis. Every
    /// possible automatic lane placement contributes, not just its final one.
    pub(super) fn lane_axis_contributions(&mut self,b:&mut LayoutBox,rows:bool,inline_size:Option<f32>,phase:MeasurePhase)->Vec<Contribution> {
        debug_assert_eq!(row_lanes(b),rows);
        let style=b.style.clone();
        let col_gap=subgrid::gap(b,false,inline_size.unwrap_or(0.));
        let row_gap=subgrid::gap(b,true,0.);
        let gap=if rows {row_gap} else {col_gap};
        let block=subgrid::known_block_size(b,inline_size.unwrap_or(0.));
        let geometry=GridGeometry{inline:inline_size,block};
        let (tl,items)=self.lanes_setup(b,&style,rows,if rows {block} else {inline_size},gap,inline_size.unwrap_or(0.),(0.,0.));
        let mut out=Vec::new();
        if !rows {
            let mut virtual_items=Vec::new();
            for it in &items {
                self.grid_work.charge(if it.fixed.is_some() {1} else {tl.tracks.len().saturating_sub(it.span.min(tl.tracks.len())).saturating_add(1)});
                let positions=Self::lane_positions(it,&tl.tracks);
                let largest=if it.fixed.is_none() {subgrid::largest_automatic_layer(b,false,col_gap,it.span,&positions)} else {None};
                for start in positions {
                let mut item=Self::lane_grid_item(it,start,false);
                subgrid::item_edges(b,&mut item,col_gap,row_gap);
                if let Some((before,after))=largest {item.edges.margin.left=it.edges.margin.left+before;item.edges.margin.right=it.edges.margin.right+after;}
                virtual_items.push(item);
            }}
            out=self.projected_columns(b,&virtual_items,&tl,None,col_gap,row_gap,inline_size.unwrap_or(0.),geometry,phase);
        } else {
            let widths=self.row_lane_widths(b,&tl,&items,row_gap,block,inline_size.unwrap_or(0.),inline_size,phase);
            out=self.lane_row_contributions(b,&tl,&items,&widths,row_gap,block,inline_size.unwrap_or(0.),phase);
        }
        subgrid::empty_edge_contributions(b,rows,gap,&mut out);
        out
    }

    /// Intrinsic (min-content, max-content) widths of a grid lanes container.
    pub(crate) fn grid_lanes_intrinsic(&mut self, b: &mut LayoutBox) -> (f32, f32) {
        let _probe = self.grid_publication.probe_grid();
        let style = b.style.clone();
        if let Some(axis)=subgrid::shared(b,false) {
            let width=(axis.extent()-axis.inset_start-axis.inset_end).max(0.);
            return (width,width);
        }
        let col_gap = subgrid::gap(b,false,0.);
        if !row_lanes(b) {
            let (tl, items) = self.lanes_setup(b, &style, false, None, col_gap, 0.0, (0.0, 0.0));
            let mut min_t = TrackList { tracks: tl.tracks.clone(), names: tl.names.clone(), css_names: tl.css_names.clone(), named_areas: tl.named_areas.clone(), inherited: tl.inherited.clone() };
            self.size_column_lanes(b, &mut min_t, &items, GridSpace::MinContent, col_gap, 0.0, false);
            let mut max_t = tl;
            self.size_column_lanes(b, &mut max_t, &items, GridSpace::MaxContent, col_gap, 0.0, false);
            let sum = |t: &[Track]| t.iter().filter(|t| !t.collapsed).map(|t| t.base).sum::<f32>() + col_gap * t.iter().filter(|t| !t.collapsed).count().saturating_sub(1) as f32;
            let (min, max) = (sum(&min_t.tracks), sum(&max_t.tracks));
            return (min, max.max(min));
        }
        // Row lanes: the stacking range with min-/max-content item widths.
        let row_gap = subgrid::gap(b,true,0.);
        let fixed_h=subgrid::known_block_size(b,0.);
        let mut out = [0.0f32; 2];
        for (k, avail_w) in [Some(0.0), None].into_iter().enumerate() {
            let (mut tl, items) = self.lanes_setup(b, &style, true, fixed_h, row_gap, 0.0, (0.0, 0.0));
            // A row-lanes subgrid has no standalone track axis to size here:
            // measure layout in its inherited geometry. The stacking-axis
            // available space is indefinite; do not turn it into a fabricated
            // zero-width containing block. Explicit min/max-content item
            // sizes still select their own contribution in lane_item_width.
            let available=if tl.inherited.as_ref().is_some_and(|axis|axis.definite) {None} else {avail_w};
            let widths=self.row_lane_widths(b,&tl,&items,row_gap,fixed_h,0.,available,MeasurePhase::Initial);
            self.size_row_lanes(b, &mut tl, &items, &widths, fixed_h, row_gap, 0.0, false);
            let tol = tolerance(&style, || {
                fixed_h.unwrap_or_else(|| {
                    let rows_extent = subgrid::positions(&tl, row_gap, None, style.align_content).1;
                    intrinsic_row_content_height(&style, 0.0, rows_extent)
                })
            });
            let pl = place(&items, &tl.tracks, tol, col_gap, style.grid_lanes_direction.track_reverse, false, |i, _| widths[i] + items[i].edges.pb_h + items[i].edges.margin_sum(Axis::Row));
            out[k] = pl.range;
        }
        (out[0], out[1].max(out[0]))
    }
}

/// Offset of an item in its area along one axis (auto margins first, then
/// the self-alignment value); adjusts the auto margins.
fn align_offset(align: ItemAlign, auto_start: bool, auto_end: bool, free: f32, m_start: &mut f32, m_end: &mut f32) -> f32 {
    if (auto_start || auto_end) && free > 0.0 {
        if auto_start && auto_end {
            *m_start += free / 2.0;
            *m_end += free / 2.0;
            free / 2.0
        } else if auto_start {
            *m_start += free;
            free
        } else {
            *m_end += free;
            0.0
        }
    } else {
        match align {
            ItemAlign::FlexEnd => free,
            ItemAlign::Center => free / 2.0,
            _ => 0.0,
        }
    }
}

/// `last baseline` items share the end edge (their fallback alignment);
/// lanes align them there.
fn last_baseline_as_end((align, flags): (ItemAlign, rabbithole_style::AlignFlags)) -> ItemAlign {
    if align == ItemAlign::Baseline && flags.has(rabbithole_style::AlignFlags::LAST) {
        ItemAlign::FlexEnd
    } else {
        align
    }
}

/// Content distribution of the stacking range (§6.3): only start, center
/// and end differ. The result is the space before the stacking start,
/// which a reversed fill places at the physical end. `start` and `end`
/// keep naming the container's own sides there; `flex-start`, `flex-end`
/// and `normal` follow the reversed fill.
fn stacking_shift(d: ContentDistribution, flags: rabbithole_style::AlignFlags, free: f32, fill_reverse: bool) -> f32 {
    use rabbithole_style::AlignFlags as F;
    let shift = match d {
        ContentDistribution::FlexEnd => free,
        ContentDistribution::Center | ContentDistribution::SpaceAround | ContentDistribution::SpaceEvenly => free / 2.0,
        _ => 0.0,
    };
    // `safe` falls back to start when the stacking overflows (CSS Align 3 §4.4).
    let shift = if flags.has(F::SAFE) && free < 0.0 { 0.0 } else { shift };
    let physical = matches!(d, ContentDistribution::FlexStart | ContentDistribution::FlexEnd) && !flags.has(F::FLEX) && !flags.has(F::NORMAL);
    if fill_reverse && physical { free - shift } else { shift }
}

/// `safe` overflow alignment of the tracks of a grid-lanes container: start
/// alignment when they overflow the content box (CSS Align 3 section 4.4).
fn safe_fallback(dist: ContentDistribution, flags: rabbithole_style::AlignFlags, list: &TrackList, gap: f32, avail: Option<f32>) -> ContentDistribution {
    let Some(avail) = avail.filter(|_| flags.has(rabbithole_style::AlignFlags::SAFE)) else { return dist };
    let visible = list.tracks.iter().filter(|t| !t.collapsed).count();
    let sum = list.tracks.iter().map(|t| t.base).sum::<f32>() + gap * visible.saturating_sub(1) as f32;
    if sum > avail { ContentDistribution::FlexStart } else { dist }
}
