//! Gap decorations (CSS Gaps 1 §3): the segments of the column and row
//! rules of grid and flex containers, and the per-gap values of
//! multi-column rules.

use rabbithole_gfx::{Color, Rect};
use rabbithole_style::props::gaps::{self, value_for_gap};
use rabbithole_style::{BorderStyle, ComputedStyle, GapAxis, GapEntry, GapInset, Length};

/// One painted rule segment: the border of the rect's side `edge` (0 top,
/// 1 right, 2 bottom, 3 left) as thick as the rect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RulePaint {
    pub rect: Rect,
    pub color: Color,
    pub style: BorderStyle,
    pub edge: u8,
}

impl RulePaint {
    pub(crate) fn translate(&self, dx: f32, dy: f32) -> RulePaint {
        RulePaint { rect: self.rect.translate(dx, dy), ..*self }
    }
}

/// Whether a container paints gap decorations in either direction (cheap
/// for the common case: no rule style).
pub(crate) fn has_rules(style: &ComputedStyle) -> bool {
    if style.column_rule_style.is_visible() || style.column_rule_list & 2 != 0 {
        return true;
    }
    style.rare.as_ref().and_then(|r| r.gaps()).is_some_and(|g| visible_styles(&g.row.style))
}

fn visible_styles(list: &[GapEntry<u8>]) -> bool {
    list.iter().any(|e| match e {
        GapEntry::One(s) => *s > 1,
        GapEntry::Repeat(_, v) => v.iter().any(|s| *s > 1),
    })
}

/// The used width, style and color of the rule in gap `i` of `count`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rule {
    pub width: f32,
    pub style: BorderStyle,
    pub color: Color,
}

impl Rule {
    fn visible(&self) -> bool {
        self.width > 0.0 && self.style.is_visible()
    }
}

/// The rule lists of one direction.
pub(crate) struct Lists {
    width: Vec<GapEntry<f32>>,
    style: Vec<GapEntry<u8>>,
    color: Vec<GapEntry<Option<Color>>>,
    current: Color,
}

impl Lists {
    pub(crate) fn of(style: &ComputedStyle, column: bool) -> Lists {
        let (width, st, color) = if column { gaps::column_lists(style) } else { gaps::row_lists(style) };
        Lists { width, style: st, color, current: style.color }
    }

    pub(crate) fn rule(&self, i: usize, count: usize) -> Rule {
        let style = gaps::border_style_of(value_for_gap(&self.style, i, count).unwrap_or(0));
        Rule {
            width: value_for_gap(&self.width, i, count).unwrap_or(3.0),
            style,
            color: value_for_gap(&self.color, i, count).flatten().unwrap_or(self.current),
        }
    }
}

/// The grid of a container in the logical axes of one rule direction:
/// `main` are the tracks the decorated gaps lie between, `cross` the
/// tracks the gaps run along. Positions are relative to the content box.
pub(crate) struct Tracks<'a> {
    pub main: &'a [(f32, f32)],
    pub cross: &'a [(f32, f32)],
}

/// Item areas as (main start, main end, cross start, cross end) track
/// indices (ends exclusive).
type Area = (usize, usize, usize, usize);

fn inset_px(v: GapInset, crossing: Option<(f32, f32)>) -> f32 {
    match (v, crossing) {
        (GapInset::OverlapJoin, Some((gap, rule))) => -(gap / 2.0 + rule / 2.0),
        (GapInset::OverlapJoin, None) => 0.0,
        (GapInset::Len(l), Some((gap, _))) => l.resolve_or_zero(gap),
        (GapInset::Len(Length::Px(v)), None) => v,
        (GapInset::Len(Length::Calc(v, _)), None) => v,
        (GapInset::Len(_), None) => 0.0,
    }
}

/// One bit per (main track, cross track) cell, so that asking about a cell
/// does not scan the items: decorations stay linear in the number of cells.
struct Cells {
    bits: Vec<u64>,
    row: usize,
}

impl Cells {
    fn new(main: usize, cross: usize) -> Cells {
        let row = cross.div_ceil(64);
        Cells { bits: vec![0; main * row], row }
    }

    /// Set the cells of the main tracks `m` in the cross tracks `c`.
    fn fill(&mut self, m: std::ops::Range<usize>, c: std::ops::Range<usize>) {
        let c = c.start..c.end.min(self.row * 64);
        if c.is_empty() {
            return;
        }
        let (first, last) = (c.start / 64, (c.end - 1) / 64);
        let (head, tail) = (u64::MAX << (c.start % 64), u64::MAX >> (63 - (c.end - 1) % 64));
        for row in self.bits.chunks_exact_mut(self.row).take(m.end).skip(m.start) {
            for (w, bits) in row.iter_mut().enumerate().take(last + 1).skip(first) {
                *bits |= if w == first { head } else { u64::MAX } & if w == last { tail } else { u64::MAX };
            }
        }
    }

    fn get(&self, m: usize, c: usize) -> bool {
        self.bits[m * self.row + c / 64] & (1 << (c % 64)) != 0
    }
}

/// The segments of the decorations of the gaps between `main` tracks
/// (CSS Gaps 1 §3.2–3.4), in logical coordinates: (main center, cross
/// start, cross end, rule).
fn segments(t: &Tracks, areas: &[Area], lists: &Lists, axis: &GapAxis, cross_lists: &Lists, cross_axis: &GapAxis, multicol: bool) -> Vec<(f32, f32, f32, Rule)> {
    let mut out = Vec::new();
    let (nm, nc) = (t.main.len(), t.cross.len());
    if nm < 2 || nc == 0 {
        return out;
    }
    let gaps_n = nm - 1;
    // The cells items occupy, those an item covers together with the next
    // main track, and those it covers together with the next cross track.
    let (mut taken, mut spanned, mut crossed) = (Cells::new(nm, nc), Cells::new(nm, nc), Cells::new(nm, nc));
    for &(m0, m1, c0, c1) in areas {
        taken.fill(m0..m1, c0..c1);
        spanned.fill(m0..m1.saturating_sub(1), c0..c1);
        crossed.fill(m0..m1, c0..c1.saturating_sub(1));
    }
    // An item spans across main gap `i` in cross track `c`.
    let blocked = |i: usize, c: usize| spanned.get(i, c);
    // The cross gap between cross tracks `j` and `j + 1` exists along
    // main track `m` (no item spans it there).
    let cross_gap = |m: usize, j: usize| !crossed.get(m, j);
    let occupied = |m: usize, c: usize| taken.get(m, c);
    let cross_rules_visible = (0..nc.saturating_sub(1)).any(|j| cross_lists.rule(j, nc - 1).visible());
    let visibility = match axis.visibility {
        3 if multicol => 2,
        3 => 0,
        v => v,
    };
    let cross_visibility = match cross_axis.visibility {
        3 => 0,
        v => v,
    };
    // The cross decoration of cross gap `j` is painted along main track `m`.
    let cross_painted = |m: usize, j: usize| cross_gap(m, j) && match cross_visibility {
        1 => occupied(m, j) || occupied(m, j + 1),
        2 => occupied(m, j) && occupied(m, j + 1),
        _ => true,
    };
    let brk = match axis.brk {
        1 if multicol => 2,
        b => b,
    };
    for i in 0..gaps_n {
        let rule = lists.rule(i, gaps_n);
        if !rule.visible() {
            continue;
        }
        let (a_end, b_start) = (t.main[i].0 + t.main[i].1, t.main[i + 1].0);
        let center = (a_end + b_start) / 2.0;
        let present: Vec<bool> = (0..nc)
            .map(|c| {
                // (`none` paints behind spanning items too.)
                if brk != 0 && blocked(i, c) {
                    return false;
                }
                match visibility {
                    1 => occupied(i, c) || occupied(i + 1, c),
                    2 => occupied(i, c) && occupied(i + 1, c),
                    _ => true,
                }
            })
            .collect();
        let joins = |j: usize| -> bool {
            let (l, r) = (cross_gap(i, j), cross_gap(i + 1, j));
            // (`normal` breaks only where spanning items interrupt the gap.)
            brk != 2 || (!l && !r)
        };
        // The crossing gap at junction `j` (between cross tracks j and
        // j + 1) with its rule, when a painted cross decoration meets it.
        let crossing = |j: usize| -> Option<(f32, f32)> {
            let gap = t.cross[j + 1].0 - (t.cross[j].0 + t.cross[j].1);
            let rule = cross_lists.rule(j, nc - 1);
            let painted = cross_rules_visible && rule.visible() && (cross_painted(i, j) || cross_painted(i + 1, j));
            painted.then_some((gap, rule.width))
        };
        let mut c = 0;
        while c < nc {
            if !present[c] {
                c += 1;
                continue;
            }
            let first = c;
            while c + 1 < nc && present[c + 1] && joins(c) {
                c += 1;
            }
            let last = c;
            c += 1;
            let start_x = if first == 0 { None } else { crossing(first - 1) };
            let end_x = if last + 1 >= nc { None } else { crossing(last) };
            let (s_inset, e_inset) = match (start_x, end_x) {
                (s, e) => (if s.is_some() { axis.inset[2] } else { axis.inset[0] }, if e.is_some() { axis.inset[3] } else { axis.inset[1] }),
            };
            let s = t.cross[first].0 + inset_px(s_inset, start_x);
            let e = t.cross[last].0 + t.cross[last].1 - inset_px(e_inset, end_x);
            if e > s {
                out.push((center, s, e, rule));
            }
        }
    }
    out
}

/// The gap decorations of a grid or flex-like container. `cols` / `rows`
/// are (offset, size) of the tracks relative to the content box (columns
/// in logical order; `mirror` places them right to left), `areas` the
/// item areas as (column start, column end, row start, row end).
#[allow(clippy::too_many_arguments)]
pub(crate) fn grid(style: &ComputedStyle, cols: &[(f32, f32)], rows: &[(f32, f32)], areas: &[(usize, usize, usize, usize)], origin: (f32, f32), width: f32, mirror: bool) -> Vec<RulePaint> {
    tracks(style, cols, rows, areas, origin, width, mirror, false)
}

/// The column and row rules of the rows of columns of a multi-column
/// container that lie together (no spanner between them): a grid whose
/// cells are the columns, `used[r]` of them filled in row `r`
/// (CSS Gaps 1 §3).
pub(crate) fn multicol(style: &ComputedStyle, cols: &[(f32, f32)], rows: &[(f32, f32)], used: &[usize], origin: (f32, f32), width: f32, mirror: bool) -> Vec<RulePaint> {
    let areas: Vec<Area> = used.iter().enumerate().flat_map(|(r, &n)| (0..n).map(move |k| (k, k + 1, r, r + 1))).collect();
    let mut rules = tracks(style, cols, rows, &areas, origin, width, mirror, true);
    // (Column rules keep the side they have always been drawn on, which
    // dashed and grooved styles show.)
    rules.iter_mut().filter(|r| r.edge == 1).for_each(|r| r.edge = 3);
    rules
}

#[allow(clippy::too_many_arguments)]
fn tracks(style: &ComputedStyle, cols: &[(f32, f32)], rows: &[(f32, f32)], areas: &[Area], origin: (f32, f32), width: f32, mirror: bool, multicol: bool) -> Vec<RulePaint> {
    let rules = gaps::rules(style);
    let col_lists = Lists::of(style, true);
    let row_lists = Lists::of(style, false);
    let x = |l: f32| if mirror { origin.0 + width - l } else { origin.0 + l };
    let mut columns = Vec::new();
    for (m, s, e, r) in segments(&Tracks { main: cols, cross: rows }, areas, &col_lists, &rules.column, &row_lists, &rules.row, multicol) {
        let xm = x(m);
        columns.push(RulePaint { rect: Rect::new(xm - r.width / 2.0, origin.1 + s, r.width, e - s), color: r.color, style: r.style, edge: 1 });
    }
    let swapped: Vec<Area> = areas.iter().map(|a| (a.2, a.3, a.0, a.1)).collect();
    let mut rows_out = Vec::new();
    for (m, s, e, r) in segments(&Tracks { main: rows, cross: cols }, &swapped, &row_lists, &rules.row, &col_lists, &rules.column, false) {
        let (x0, x1) = if mirror { (x(e), x(s)) } else { (x(s), x(e)) };
        rows_out.push(RulePaint { rect: Rect::new(x0, origin.1 + m - r.width / 2.0, x1 - x0, r.width), color: r.color, style: r.style, edge: 2 });
    }
    if rules.column_over_row {
        rows_out.extend(columns);
        rows_out
    } else {
        columns.extend(rows_out);
        columns
    }
}

/// Whether column rules are unbroken (`column-rule-break: none`).
pub(crate) fn breaks_nowhere(style: &ComputedStyle) -> bool {
    gaps::rules(style).column.brk == 0
}

/// One flex line for gap decorations: its cross offset and size, and the
/// main-axis ranges of its items (margin boxes) in main-axis order.
pub(crate) struct FlexLine {
    pub cross: (f32, f32),
    pub items: Vec<(f32, f32)>,
}

/// The gap between two consecutive items' (start, end) main ranges, in
/// either direction (an end may precede its start with negative margins).
fn gap_between(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    // (Ranges are (main-start edge, main-end edge) in flow order; a
    // reversed axis has them right to left.)
    (a.1.min(b.0), a.1.max(b.0))
}

/// The gap decorations of a flex container (CSS Gaps 1 §3.3): rules
/// between the items of each line, and between lines across the whole
/// container. Offsets are relative to the content box; `row_axis` when
/// the main axis is horizontal.
pub(crate) fn flex(style: &ComputedStyle, row_axis: bool, lines: &[FlexLine], main_size: f32, origin: (f32, f32)) -> Vec<RulePaint> {
    let rules = gaps::rules(style);
    let col_lists = Lists::of(style, true);
    let row_lists = Lists::of(style, false);
    // Gaps between items run along the cross axis: column gaps in a row
    // container.
    let (item_lists, item_axis, line_lists, line_axis) =
        if row_axis { (&col_lists, &rules.column, &row_lists, &rules.row) } else { (&row_lists, &rules.row, &col_lists, &rules.column) };
    let n = lines.len();
    // The gap between line `j` and `j + 1` (cross range) with its rule.
    let line_gap = |j: usize| -> (f32, f32, Rule) {
        let a = lines[j].cross.0 + lines[j].cross.1;
        let b = lines[j + 1].cross.0;
        (a.min(b), a.max(b), line_lists.rule(j, n - 1))
    };
    let mut item_segments = Vec::new();
    for (li, line) in lines.iter().enumerate() {
        let count = line.items.len().saturating_sub(1);
        for k in 0..count {
            let rule = item_lists.rule(k, count);
            if !rule.visible() {
                continue;
            }
            let (x0, x1) = gap_between(line.items[k], line.items[k + 1]);
            let center = (x0 + x1) / 2.0;
            let crossing = |j: Option<usize>| j.filter(|&j| j + 1 < n).map(|j| line_gap(j)).filter(|g| g.2.visible()).map(|(a, b, r)| (b - a, r.width));
            let before = crossing(li.checked_sub(1));
            let after = crossing(Some(li));
            let s_inset = if before.is_some() { item_axis.inset[2] } else { item_axis.inset[0] };
            let e_inset = if after.is_some() { item_axis.inset[3] } else { item_axis.inset[1] };
            let s = line.cross.0 + inset_px(s_inset, before);
            let e = line.cross.0 + line.cross.1 - inset_px(e_inset, after);
            if e > s {
                item_segments.push((center, s, e, rule));
            }
        }
    }
    let mut line_segments = Vec::new();
    for j in 0..n.saturating_sub(1) {
        let (a, b, rule) = line_gap(j);
        if !rule.visible() {
            continue;
        }
        let center = (a + b) / 2.0;
        // Junctions: the item gaps of the adjacent lines that touch it.
        let mut junctions: Vec<(f32, f32, f32)> = Vec::new();
        for li in [j, j + 1] {
            let line = &lines[li];
            let count = line.items.len().saturating_sub(1);
            for k in 0..count {
                let r = item_lists.rule(k, count);
                if r.visible() {
                    let (x0, x1) = gap_between(line.items[k], line.items[k + 1]);
                    junctions.push((x0, x1, r.width));
                }
            }
        }
        junctions.sort_by(|x, y| x.0.total_cmp(&y.0));
        let mut pieces = Vec::new();
        if line_axis.brk == 2 {
            let mut start: (f32, Option<(f32, f32)>) = (0.0, None);
            for &(x0, x1, w) in &junctions {
                pieces.push((start, (x0, Some((x1 - x0, w)))));
                start = (x1, Some((x1 - x0, w)));
            }
            pieces.push((start, (main_size, None)));
        } else {
            pieces.push(((0.0, None), (main_size, None)));
        }
        for ((s0, sj), (e0, ej)) in pieces {
            let s_inset = if sj.is_some() { line_axis.inset[2] } else { line_axis.inset[0] };
            let e_inset = if ej.is_some() { line_axis.inset[3] } else { line_axis.inset[1] };
            let s = s0 + inset_px(s_inset, sj);
            let e = e0 - inset_px(e_inset, ej);
            if e > s {
                line_segments.push((center, s, e, rule));
            }
        }
    }
    // Physical rects: (main center, cross start, cross end) for item gaps,
    // (cross center, main start, main end) for line gaps.
    let rect_across = |m: f32, s: f32, e: f32, w: f32| if row_axis {
        Rect::new(origin.0 + m - w / 2.0, origin.1 + s, w, e - s)
    } else {
        Rect::new(origin.0 + s, origin.1 + m - w / 2.0, e - s, w)
    };
    let rect_along = |c: f32, s: f32, e: f32, w: f32| if row_axis {
        Rect::new(origin.0 + s, origin.1 + c - w / 2.0, e - s, w)
    } else {
        Rect::new(origin.0 + c - w / 2.0, origin.1 + s, w, e - s)
    };
    let mut columns = Vec::new();
    let mut rows = Vec::new();
    for (m, s, e, r) in item_segments {
        let paint = RulePaint { rect: rect_across(m, s, e, r.width), color: r.color, style: r.style, edge: if row_axis { 1 } else { 2 } };
        if row_axis { columns.push(paint) } else { rows.push(paint) }
    }
    for (c, s, e, r) in line_segments {
        let paint = RulePaint { rect: rect_along(c, s, e, r.width), color: r.color, style: r.style, edge: if row_axis { 2 } else { 1 } };
        if row_axis { rows.push(paint) } else { columns.push(paint) }
    }
    if rules.column_over_row {
        rows.extend(columns);
        rows
    } else {
        columns.extend(rows);
        columns
    }
}
