//! CSS 2.1 §17 table layout.
//!
//! The box tree (see `build.rs`) is already fixed up per §17.2.1: a table
//! box contains row groups, rows and column (group) boxes; rows contain
//! cells. Captions live in a table wrapper box around the table.
//!
//! Layout builds the cell grid (rowspan/colspan), resolves column widths
//! (automatic or fixed layout), lays out cells, computes row heights with
//! baseline alignment, applies `vertical-align` inside cells and positions
//! rows / row groups / columns. Both border models are supported: separated
//! borders with `border-spacing`, and collapsing borders (resolved per
//! §17.6.2 into per-cell half borders before layout).

use crate::block::{horizontal_extras, Cb, Layouter, WidthMode};
use crate::float::Bfc;
use crate::intrinsic::extras_px;
use crate::tree::{BoxKind, Flow, Formatting, LayoutBox, TableColumnBackground, TablePaint};
use rabbithole_gfx::{Color, Rect};
use rabbithole_style::{BorderStyle, BoxSizing, ComputedStyle, Display, Edges, Length, Position, VerticalAlign};
use std::ops::Range;
use std::rc::Rc;

pub(crate) fn is_row_group(b: &LayoutBox) -> bool {
    b.kind == BoxKind::Block
        && b.flow.is_in_flow()
        && matches!(b.style.display, Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup)
}

pub(crate) fn is_column(b: &LayoutBox) -> bool {
    b.kind == BoxKind::Block && matches!(b.style.display, Display::TableColumn | Display::TableColumnGroup)
}

pub(crate) fn is_caption(b: &LayoutBox) -> bool {
    b.flow.is_in_flow() && b.style.display == Display::TableCaption && b.kind == BoxKind::Block
}

/// Path from the table box to a row: `children[a]` or `children[a].children[b]`.
#[derive(Debug, Clone, Copy)]
struct RowPath(usize, Option<usize>);

#[derive(Debug, Clone, Copy)]
struct CellInfo {
    row_path: RowPath,
    /// Index of the cell in its row's children.
    idx: usize,
    row: usize,
    col: usize,
    rowspan: usize,
    colspan: usize,
    /// It spans columns in the markup, whether or not they were merged.
    spanning: bool,
}

struct MeasuredCell {
    height: f32,
    baseline: f32,
    /// An empty cell has no baseline to align its row with.
    no_baseline: bool,
    /// Content with the cell's padding and borders, before any extra
    /// space from a specified minimum height.
    occupied_height: f32,
}

#[derive(Debug, Clone, Copy)]
struct ColBox {
    /// `children[a]` or `children[a].children[b]` of the table.
    path: (usize, Option<usize>),
    first: usize,
    span: usize,
}

#[derive(Debug, Default)]
struct Grid {
    rows: Vec<RowPath>,
    /// Row group (table child index) of each row, if any.
    row_group: Vec<Option<usize>>,
    /// Empty row groups in visual order, paired with the next row index.
    empty_groups: Vec<(usize, usize)>,
    cells: Vec<CellInfo>,
    ncols: usize,
    /// Column / column-group boxes with the columns they cover.
    col_boxes: Vec<ColBox>,
    /// Specified width of each column (from `<col>` / `<colgroup>`).
    col_widths: Vec<Length>,
    /// `slots[r][c]` = index into `cells` of the cell covering the slot.
    slots: Vec<Vec<Option<usize>>>,
}

fn has_collapsed_columns(table: &LayoutBox) -> bool {
    table.children.iter().filter(|part| is_column(part)).any(|part| {
        part.style.visibility_collapse || part.children.iter().any(|column| is_column(column) && column.style.visibility_collapse)
    })
}

fn row_ref(table: &LayoutBox, p: RowPath) -> &LayoutBox {
    match p.1 {
        Some(j) => &table.children[p.0].children[j],
        None => &table.children[p.0],
    }
}

fn row_mut(table: &mut LayoutBox, p: RowPath) -> &mut LayoutBox {
    match p.1 {
        Some(j) => &mut table.children[p.0].children[j],
        None => &mut table.children[p.0],
    }
}

fn span_attr(doc: &rabbithole_dom::Document, b: &LayoutBox, name: &str) -> Option<u32> {
    let n = b.node?;
    if b.pseudo.is_some() {
        return None;
    }
    let v = doc.attr(n, name)?.trim();
    let digits: String = v.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().ok()
}

/// The width of a column (group) clamped by its `min-width` /
/// `max-width` (CSS 2.1 §10.4 applies them to columns): a fixed length
/// within the limits, or the minimum when the width is auto.
fn column_width(style: &ComputedStyle, width: Length) -> Length {
    let px = |l: Length| match l {
        Length::Px(v) => Some(v),
        _ => None,
    };
    let (min, max) = (px(style.min_width), px(style.max_width));
    match width {
        Length::Px(w) => Length::Px(w.min(max.unwrap_or(f32::INFINITY)).max(min.unwrap_or(0.0))),
        Length::Auto => match min {
            Some(m) if m > 0.0 => Length::Px(m),
            _ => width,
        },
        other => other,
    }
}

fn uses_fixed_layout(style: &ComputedStyle) -> bool {
    style.table_layout_fixed && !matches!(style.width, Length::Auto | Length::MaxContent)
}

/// Build the slot grid of a table (HTML table model, simplified).
/// In the automatic layout a column in which no cell starts, and which no
/// `col` gives a width, takes no room and no border spacing (CSS Tables 3,
/// "track merging"): it is removed from the grid. The first `explicit`
/// columns come from `col` elements: they stay where a cell spans them.
/// Returns the columns left.
fn merge_columns(g: &mut Grid, ncols: usize, explicit: usize) -> usize {
    if g.cells.is_empty() {
        return ncols;
    }
    let mut kept: Vec<bool> = g.col_widths.iter().map(|w| !matches!(w, Length::Auto | Length::Px(0.0))).collect();
    for c in &g.cells {
        kept[c.col] = true;
        kept[c.col..(c.col + c.colspan).min(explicit).max(c.col)].fill(true);
    }
    if kept.iter().all(|&k| k) {
        return ncols;
    }
    // The new index of each old column line.
    let mut line = Vec::with_capacity(ncols + 1);
    let mut n = 0;
    for &k in &kept {
        line.push(n);
        n += usize::from(k);
    }
    line.push(n);
    for c in &mut g.cells {
        c.colspan = line[c.col + c.colspan] - line[c.col];
        c.col = line[c.col];
    }
    for b in &mut g.col_boxes {
        b.span = line[(b.first + b.span).min(ncols)] - line[b.first.min(ncols)];
        b.first = line[b.first.min(ncols)];
    }
    let mut old = kept.iter();
    g.col_widths.retain(|_| old.next() == Some(&true));
    n
}

fn build_grid(table: &LayoutBox, doc: &rabbithole_dom::Document) -> Grid {
    let mut g = Grid::default();
    // Row order: the first header group, then the body, then the first
    // footer group (CSS 2.1 §17.2).
    let header = table.children.iter().position(|c| is_row_group(c) && c.style.display == Display::TableHeaderGroup);
    let footer = table.children.iter().position(|c| is_row_group(c) && c.style.display == Display::TableFooterGroup);
    let mut order: Vec<usize> = Vec::new();
    order.extend(header);
    order.extend((0..table.children.len()).filter(|&i| Some(i) != header && Some(i) != footer));
    order.extend(footer);
    for i in order {
        let c = &table.children[i];
        if c.kind == BoxKind::TableRow && c.flow.is_in_flow() {
            g.rows.push(RowPath(i, None));
            g.row_group.push(None);
        } else if is_row_group(c) {
            let first = g.rows.len();
            for (j, r) in c.children.iter().enumerate() {
                if r.kind == BoxKind::TableRow {
                    g.rows.push(RowPath(i, Some(j)));
                    g.row_group.push(Some(i));
                }
            }
            if g.rows.len() == first {
                g.empty_groups.push((i, first));
            }
        }
    }
    // Columns.
    let mut ncol_elems = 0usize;
    for (i, c) in table.children.iter().enumerate() {
        if !is_column(c) {
            continue;
        }
        if c.style.display == Display::TableColumnGroup {
            let start = ncol_elems;
            let cols: Vec<usize> = c.children.iter().enumerate().filter(|(_, k)| is_column(k)).map(|(j, _)| j).collect();
            if cols.is_empty() {
                let span = span_attr(doc, c, "span").unwrap_or(1).clamp(1, 1000) as usize;
                for _ in 0..span {
                    g.col_widths.push(column_width(&c.style, c.style.width));
                }
                ncol_elems += span;
            } else {
                for j in cols {
                    let k = &c.children[j];
                    let span = span_attr(doc, k, "span").unwrap_or(1).clamp(1, 1000) as usize;
                    let w = if k.style.width.is_auto() { column_width(&c.style, c.style.width) } else { column_width(&k.style, k.style.width) };
                    for _ in 0..span {
                        g.col_widths.push(w);
                    }
                    g.col_boxes.push(ColBox { path: (i, Some(j)), first: ncol_elems, span });
                    ncol_elems += span;
                }
            }
            g.col_boxes.push(ColBox { path: (i, None), first: start, span: ncol_elems - start });
        } else {
            let span = span_attr(doc, c, "span").unwrap_or(1).clamp(1, 1000) as usize;
            for _ in 0..span {
                g.col_widths.push(column_width(&c.style, c.style.width));
            }
            g.col_boxes.push(ColBox { path: (i, None), first: ncol_elems, span });
            ncol_elems += span;
        }
    }
    // Cells.
    let nrows = g.rows.len();
    let mut occupied: Vec<Vec<bool>> = vec![Vec::new(); nrows];
    let mut ncols = ncol_elems;
    for r in 0..nrows {
        let row = row_ref(table, g.rows[r]);
        // The rows of this row's group (rowspan cannot leave it).
        let mut group_end = r + 1;
        while group_end < nrows && g.row_group[group_end] == g.row_group[r] && g.row_group[r].is_some() {
            group_end += 1;
        }
        if g.row_group[r].is_none() {
            // Consecutive direct rows form an implicit group.
            while group_end < nrows && g.row_group[group_end].is_none() {
                group_end += 1;
            }
        }
        let mut col = 0usize;
        for (idx, cell) in row.children.iter().enumerate() {
            if cell.kind != BoxKind::TableCell {
                continue;
            }
            while occupied[r].get(col).copied().unwrap_or(false) {
                col += 1;
            }
            let colspan = (cell.colspan.max(1) as usize).min(1000);
            let rowspan = match span_attr(doc, cell, "rowspan") {
                Some(0) => group_end - r,
                Some(n) => (n as usize).min(group_end - r).max(1),
                None => 1,
            };
            for rr in r..r + rowspan {
                let o = &mut occupied[rr];
                if o.len() < col + colspan {
                    o.resize(col + colspan, false);
                }
                for slot in o.iter_mut().skip(col).take(colspan) {
                    *slot = true;
                }
            }
            g.cells.push(CellInfo { row_path: g.rows[r], idx, row: r, col, rowspan, colspan, spanning: colspan > 1 });
            col += colspan;
            ncols = ncols.max(col);
        }
    }
    g.col_widths.resize(ncols, Length::Auto);
    if !uses_fixed_layout(&table.style) {
        ncols = merge_columns(&mut g, ncols, ncol_elems);
    }
    g.ncols = ncols;
    g.slots = vec![vec![None; ncols]; nrows];
    for (i, c) in g.cells.iter().enumerate() {
        for rr in c.row..c.row + c.rowspan {
            for cc in c.col..c.col + c.colspan {
                g.slots[rr][cc] = Some(i);
            }
        }
    }
    g
}

/// The visible widths and spacing before each grid line, with a count of
/// visible tracks so that an empty span can be distinguished from width: 0.
struct ProjectedColumns {
    advances: Vec<(f32, usize)>,
    spacing: f32,
}

impl ProjectedColumns {
    fn new(table: &LayoutBox, grid: &Grid, widths: &[f32], spacing: f32) -> Option<Self> {
        let mut collapsed = Vec::new();
        for col in &grid.col_boxes {
            let part = &table.children[col.path.0];
            if part.style.visibility_collapse || col.path.1.is_some_and(|child| part.children[child].style.visibility_collapse) {
                if collapsed.is_empty() {
                    collapsed.resize(grid.ncols, false);
                }
                collapsed[col.first..col.first + col.span].fill(true);
            }
        }
        if collapsed.is_empty() {
            return None;
        }
        let mut advances = Vec::with_capacity(widths.len() + 1);
        let mut end = (0.0, 0);
        advances.push(end);
        for (&width, collapsed) in widths.iter().zip(collapsed) {
            if !collapsed {
                end.0 += width + spacing;
                end.1 += 1;
            }
            advances.push(end);
        }
        Some(Self { advances, spacing })
    }

    fn width(&self) -> f32 {
        let (advance, count) = *self.advances.last().unwrap();
        if count == 0 { 0.0 } else { advance + self.spacing }
    }

    fn span(&self, col: usize, span: usize, rtl: bool) -> (f32, f32, usize) {
        let (start, before) = self.advances[col];
        let (end, after) = self.advances[col + span];
        let (total, count) = *self.advances.last().unwrap();
        let visible = after - before;
        let width = if visible == 0 { 0.0 } else { (end - start - self.spacing).max(0.0) };
        let offset = if rtl { total - end } else { start };
        let spacing = if count == 0 { 0.0 } else { self.spacing };
        (offset + spacing, width, visible)
    }
}

fn cell_ref<'t>(table: &'t LayoutBox, c: &CellInfo) -> &'t LayoutBox {
    &row_ref(table, c.row_path).children[c.idx]
}

fn cell_mut<'t>(table: &'t mut LayoutBox, c: &CellInfo) -> &'t mut LayoutBox {
    &mut row_mut(table, c.row_path).children[c.idx]
}

fn column_backgrounds(table: &LayoutBox, grid: &Grid) -> Option<TablePaint> {
    let columns = grid.col_boxes.iter().filter(|col| {
        let part = &table.children[col.path.0];
        let part = col.path.1.map_or(part, |child| &part.children[child]);
        let style = &part.style;
        !style.background_color.is_transparent() || style.background_image.is_some() || !style.background_layers.is_empty()
    }).collect::<Vec<_>>();
    if columns.is_empty() {
        return None;
    }
    let mut layers = Vec::with_capacity(columns.len());
    let mut parts = vec![[None; 2]; grid.ncols];
    for (index, col) in columns.into_iter().enumerate() {
        let part = &table.children[col.path.0];
        let part = col.path.1.map_or(part, |child| &part.children[child]);
        let rank = usize::from(part.style.display == Display::TableColumn);
        let end = (col.first + col.span).min(grid.ncols);
        for column in &mut parts[col.first.min(end)..end] {
            column[rank] = Some((index, part.rect));
        }
        layers.push(TableColumnBackground { path: col.path, clips: Vec::new() });
    }
    for info in &grid.cells {
        let cell = cell_ref(table, info);
        if cell.style.empty_cells_hide && cell_is_empty(cell) {
            continue;
        }
        for &(index, rect) in parts[info.col].iter().flatten() {
            let clip = rect.intersect(&cell.rect);
            if !clip.is_empty() {
                layers[index].clips.push(clip.translate(-rect.x, -rect.y));
            }
        }
    }
    Some(TablePaint::ColumnBackgrounds(layers))
}

/// Tables with `border-shape` cells: row, row group and column backgrounds
/// are painted by each cell (CSS Backgrounds 3 §2.11.2) so that the cell's
/// shape clips them; the parts themselves then paint none.
fn fold_part_backgrounds(table: &mut LayoutBox, g: &Grid) {
    let has_bg = |s: &ComputedStyle| !s.background_color.is_transparent() || !s.background_layers.is_empty();
    for c in &g.cells {
        let mut parts: Vec<Rc<ComputedStyle>> = vec![row_ref(table, c.row_path).style.clone()];
        if let Some(i) = g.row_group[c.row] {
            parts.push(table.children[i].style.clone());
        }
        let mut cols: Vec<&ColBox> = g.col_boxes.iter().filter(|x| c.col >= x.first && c.col < x.first + x.span.max(1)).collect();
        cols.sort_by_key(|x| x.path.1.is_none());
        for x in cols {
            let bx = match x.path.1 {
                Some(j) => &table.children[x.path.0].children[j],
                None => &table.children[x.path.0],
            };
            parts.push(bx.style.clone());
        }
        if !parts.iter().any(|p| has_bg(p)) {
            continue;
        }
        let cell = cell_mut(table, c);
        let mut s = (*cell.style).clone();
        for p in &parts {
            if s.background_color.is_transparent() {
                s.background_color = p.background_color;
            }
            s.background_layers.extend(p.background_layers.iter().cloned());
        }
        cell.style = Rc::new(s);
    }
    let clear = |b: &mut LayoutBox| {
        if !b.style.background_color.is_transparent() || !b.style.background_layers.is_empty() {
            let mut s = (*b.style).clone();
            s.background_color = Color::TRANSPARENT;
            s.background_layers.clear();
            s.background_image = None;
            b.style = Rc::new(s);
        }
    };
    for p in &g.rows {
        clear(row_mut(table, *p));
    }
    for i in g.row_group.iter().flatten() {
        clear(&mut table.children[*i]);
    }
    for x in &g.col_boxes {
        match x.path.1 {
            Some(j) => clear(&mut table.children[x.path.0].children[j]),
            None => clear(&mut table.children[x.path.0]),
        }
    }
}

/// Horizontal padding + border of a cell in px (percent padding as 0).
fn cell_extras(style: &ComputedStyle) -> f32 {
    horizontal_extras(style, 0.0)
}

/// Spread `amount` over `cols` proportionally to `weights` (equally when
/// all weights are zero).
fn spread(target: &mut [f32], weights: &[f32], amount: f32) {
    if target.is_empty() || amount <= 0.0 {
        return;
    }
    let total: f32 = weights.iter().sum();
    let n = target.len() as f32;
    for (t, w) in target.iter_mut().zip(weights) {
        *t += if total > 0.0 { amount * w / total } else { amount / n };
    }
}

/// Grow the rows covered by a spanning cell. Later spanning origins take
/// precedence, then nonempty auto rows. An empty span grows at its end.
fn distribute_rowspan_height(heights: &mut [f32], fixed: &[bool], starts: &[bool], extra: f32) {
    let other_spans = starts.iter().skip(1).filter(|&&start| start).count();
    if other_spans > 0 {
        let each = extra / other_spans as f32;
        for (height, &starts_span) in heights.iter_mut().zip(starts).skip(1) {
            if starts_span {
                *height += each;
            }
        }
        return;
    }
    let auto: f32 = heights.iter().zip(fixed).filter(|(_, fixed)| !**fixed).map(|(&height, _)| height).sum();
    let total = if auto > 0.0 { auto } else { heights.iter().sum() };
    if total > 0.0 {
        for (height, &fixed) in heights.iter_mut().zip(fixed) {
            if auto == 0.0 || !fixed {
                *height += extra * *height / total;
            }
        }
    } else if let Some(last) = heights.last_mut() {
        *last += extra;
    }
}

/// A definite group or table height grows auto rows first.
fn distribute_row_height(heights: &mut [f32], constrained: &[bool], extra: f32) {
    if extra <= 0.0 {
        return;
    }
    let auto_nonempty = heights.iter().zip(constrained).any(|(&height, &fixed)| !fixed && height > 0.0);
    let auto_empty = constrained.contains(&false);
    let weights: Vec<f32> = heights.iter().zip(constrained).map(|(&height, &fixed)| {
        if auto_nonempty {
            if fixed { 0.0 } else { height }
        } else if auto_empty {
            if fixed { 0.0 } else { 1.0 }
        } else {
            height
        }
    }).collect();
    spread(heights, &weights, extra);
}

/// Percentage rows get as much of their preferred height as the definite
/// allocation can accommodate, without inflating the table's minimum size.
fn distribute_percentage_rows(table: &LayoutBox, rows: &[RowPath], heights: &mut [f32], target: f32, extra: f32) -> f32 {
    let needed = |path, height: f32| {
        let length = row_ref(table, path).style.height;
        if length.has_percent() {
            (length.resolve_or_zero(target) - height).max(0.0)
        } else {
            0.0
        }
    };
    let total: f32 = rows.iter().zip(heights.iter()).map(|(&path, &height)| needed(path, height)).sum();
    if total == 0.0 {
        return extra;
    }
    let allocated = extra.min(total);
    for (&path, height) in rows.iter().zip(heights) {
        *height += needed(path, *height) * (allocated / total);
    }
    extra - allocated
}

fn row_group_height(length: Length, table_height: Option<f32>) -> Option<f32> {
    let height = length.resolve_definite(table_height)?;
    // A percentage can use the table's allocated height, but cannot
    // enlarge that allocation on its own.
    Some(table_height.filter(|_| length.has_percent()).map_or(height, |table_height| height.min(table_height)))
}

/// A specified table height grows body sections before header/footer
/// sections, and prefers auto, fixed, then percentage sections within each.
fn distribute_table_height(table: &LayoutBox, grid: &Grid, heights: &mut [f32], constrained: &[bool], empty_heights: &mut [f32], target: f32, extra: f32) {
    if grid.empty_groups.is_empty() && grid.row_group.windows(2).all(|pair| pair[0] == pair[1]) {
        let extra = distribute_percentage_rows(table, &grid.rows, heights, target, extra);
        distribute_row_height(heights, constrained, extra);
        return;
    }
    struct Section {
        start: usize,
        end: usize,
        empty_group: Option<usize>,
        priority: (bool, u8),
        height: f32,
    }
    let priority_for = |style: Option<&ComputedStyle>| {
        let non_body = style.is_some_and(|style| style.display != Display::TableRowGroup);
        let constraint = style.map_or(0, |style| {
            if style.height.is_auto() { 0 } else if style.height.has_percent() { 2 } else { 1 }
        });
        (non_body, constraint)
    };
    let mut sections = Vec::new();
    let mut start = 0;
    for group in grid.row_group.chunk_by(|a, b| a == b) {
        let end = start + group.len();
        let style = group[0].map(|index| table.children[index].style.as_ref());
        let height = heights[start..end].iter().sum();
        sections.push(Section { start, end, empty_group: None, priority: priority_for(style), height });
        start = end;
    }
    for (index, (&(group, first), &height)) in grid.empty_groups.iter().zip(empty_heights.iter()).enumerate() {
        let priority = priority_for(Some(table.children[group].style.as_ref()));
        sections.push(Section { start: first, end: first, empty_group: Some(index), priority, height });
    }
    let Some(priority) = sections.iter().map(|section| section.priority).min() else { return };
    let selected = sections.iter().filter(|section| section.priority == priority);
    let total: f32 = selected.clone().map(|section| section.height).sum();
    let count = selected.clone().count() as f32;
    for section in selected {
        let share = if total > 0.0 { extra * section.height / total } else { extra / count };
        if share <= 0.0 {
            continue;
        }
        if let Some(index) = section.empty_group {
            empty_heights[index] += share;
            continue;
        }
        let range = section.start..section.end;
        let extra = distribute_percentage_rows(table, &grid.rows[range.clone()], &mut heights[range.clone()], section.height + share, share);
        distribute_row_height(&mut heights[range.clone()], &constrained[range], extra);
    }
}

/// Column constraints of the automatic table layout algorithm.
#[derive(Debug, Clone, Default)]
struct Columns {
    min: Vec<f32>,
    max: Vec<f32>,
    /// Fixed (px) width, border-box.
    fixed: Vec<Option<f32>>,
    pct: Vec<Option<f32>>,
}

impl<'a> Layouter<'a> {
    fn spacing(&self, table: &LayoutBox) -> (f32, f32) {
        if table.style.border_collapse {
            (0.0, 0.0)
        } else {
            table.style.border_spacing
        }
    }

    /// A spanning cell grows the columns it covers by the same width
    /// priorities as the table. In particular, auto columns take excess
    /// before columns with a declared width grow past that width.
    fn apply_mixed_colspan_widths(cols: &mut Columns, range: Range<usize>, min: f32, max: f32) {
        for c in range.clone() {
            cols.max[c] = cols.fixed[c].unwrap_or(cols.max[c]).max(cols.min[c]);
        }
        if min > cols.min[range.clone()].iter().sum::<f32>() {
            let fitted = Self::distribute(cols, range.clone(), min);
            for (c, fitted) in range.clone().zip(fitted) {
                cols.min[c] = cols.min[c].max(fitted);
                cols.max[c] = cols.max[c].max(cols.min[c]);
            }
        }
        if max > cols.max[range.clone()].iter().sum::<f32>() {
            let fitted = Self::distribute(cols, range.clone(), max);
            for (c, fitted) in range.zip(fitted) {
                cols.max[c] = cols.max[c].max(fitted);
            }
        }
    }

    /// The part of a spanning cell's percentage that its columns do not
    /// have yet goes to the columns without one, in proportion to their
    /// maximum widths, or evenly when they are all empty (CSS Tables 3
    /// §3.8.3).
    fn apply_colspan_percentage(cols: &mut Columns, range: Range<usize>, percent: f32) {
        let has: f32 = cols.pct[range.clone()].iter().flatten().sum();
        let rest: Vec<usize> = range.filter(|&c| cols.pct[c].is_none()).collect();
        let surplus = percent - has;
        if surplus <= 0.0 || rest.is_empty() {
            return;
        }
        let total: f32 = rest.iter().map(|&c| cols.max[c]).sum();
        for &c in &rest {
            let part = if total > 0.0 { cols.max[c] / total } else { 1.0 / rest.len() as f32 };
            cols.pct[c] = Some(surplus * part);
        }
    }

    /// Per-column min/max widths (cell border boxes).
    fn column_constraints(&mut self, table: &mut LayoutBox, g: &Grid) -> Columns {
        let n = g.ncols;
        let mut cols = Columns { min: vec![0.0; n], max: vec![0.0; n], fixed: vec![None; n], pct: vec![None; n] };
        let (hs, _) = self.spacing(table);
        for (c, w) in g.col_widths.iter().enumerate() {
            match *w {
                Length::Px(v) => {
                    cols.fixed[c] = Some(v);
                    cols.min[c] = cols.min[c].max(0.0);
                }
                Length::Percent(p) => cols.pct[c] = Some(p),
                _ => {}
            }
        }
        // What spanning cells ask of their columns' maximum widths (a
        // declared column width does not cap it).
        let mut span_max = vec![0.0f32; n];
        let mut order: Vec<usize> = (0..g.cells.len()).collect();
        order.sort_by_key(|&i| g.cells[i].colspan);
        for i in order {
            let info = g.cells[i];
            let cell = cell_mut(table, &info);
            let ex = cell_extras(&cell.style);
            let width = cell.style.width;
            let border_box = cell.style.box_sizing == BoxSizing::BorderBox;
            // A cell's own width does not make its contents' minimum: the
            // column may be narrower than the width, down to the contents.
            let (cmin, cmax) = if matches!(width, Length::Px(_)) && !cell.wm_wrapper {
                // (Remembered as long as the cell is not built again, unless
                // it depends on a height around the table.)
                let (lo, hi) = match cell.flex_content_cache {
                    Some(sizes) => sizes,
                    None => {
                        let used = std::mem::replace(&mut self.intrinsic_cb_used, false);
                        let sizes = self.intrinsic_contents(cell, None);
                        if !self.intrinsic_cb_used {
                            cell.flex_content_cache = Some(sizes);
                        }
                        self.intrinsic_cb_used |= used;
                        sizes
                    }
                };
                // (Still limited by the cell's own `max-width` / `min-width`.)
                let adj = |v: f32| if border_box { (v - ex).max(0.0) } else { v };
                let (mut lo, mut hi) = (lo, hi);
                if let Length::Px(m) = cell.style.max_width {
                    lo = lo.min(adj(m));
                    hi = hi.min(adj(m));
                }
                if let Length::Px(n) = cell.style.min_width {
                    lo = lo.max(adj(n));
                    hi = hi.max(adj(n));
                }
                (lo, hi)
            } else {
                self.intrinsic(cell)
            };
            let (mut cmin, mut cmax) = (cmin + ex, cmax + ex);
            // `max-width` / `min-width` limit a cell's fixed width.
            let width = match width {
                Length::Px(w) => Length::Px(match (cell.style.max_width, cell.style.min_width) {
                    (Length::Px(m), Length::Px(n)) => w.min(m).max(n),
                    (Length::Px(m), _) => w.min(m),
                    (_, Length::Px(n)) => w.max(n),
                    _ => w,
                }),
                other => other,
            };
            let fixed = match width {
                Length::Px(w) => {
                    let w = if border_box { w.max(ex) } else { w + ex };
                    cmin = cmin.max(if border_box { ex } else { 0.0 });
                    cmax = w.max(cmin);
                    Some(w)
                }
                _ => None,
            };
            let pct = match width {
                Length::Percent(p) => Some(p),
                _ => None,
            };
            let (s, e) = (info.col, info.col + info.colspan);
            if info.colspan > 1 {
                if let Some(p) = pct {
                    Self::apply_colspan_percentage(&mut cols, s..e, p);
                }
            }
            if info.colspan == 1 {
                cols.min[s] = cols.min[s].max(cmin);
                cols.max[s] = cols.max[s].max(cmax);
                // (A spanning cell's width does not constrain its columns,
                // also when they merged into one, Tables 3 §3.8.)
                if let Some(f) = fixed.filter(|_| !info.spanning) {
                    cols.fixed[s] = Some(cols.fixed[s].unwrap_or(0.0).max(f));
                }
                if let Some(p) = pct {
                    cols.pct[s] = Some(cols.pct[s].unwrap_or(0.0).max(p));
                }
            } else {
                let gaps = (info.colspan - 1) as f32 * hs;
                let range = s..e;
                let declared = fixed.is_some();
                let fixed = |c: usize| cols.fixed[c].is_some() && cols.pct[c].is_none();
                let auto = |c: usize| cols.fixed[c].is_none() && cols.pct[c].is_none();
                if !table.style.border_collapse && range.clone().any(fixed) && range.clone().any(auto) || range.clone().any(|c| cols.pct[c].is_some()) {
                    Self::apply_mixed_colspan_widths(&mut cols, range, cmin - gaps, cmax - gaps);
                    continue;
                }
                let sum_min: f32 = cols.min[s..e].iter().sum::<f32>() + gaps;
                let sum_max: f32 = cols.max[s..e].iter().sum::<f32>() + gaps;
                let weights: Vec<f32> = cols.max[s..e].to_vec();
                if cmin > sum_min {
                    spread(&mut cols.min[s..e], &weights, cmin - sum_min);
                }
                if cmax > sum_max {
                    spread(&mut cols.max[s..e], &weights, cmax - sum_max);
                    // Only a declared cell width does this; wide contents do not
                    // widen columns that have a declared width.
                    if declared {
                        for c in s..e {
                            span_max[c] = span_max[c].max(cols.max[c]);
                        }
                    }
                }
            }
        }
        for c in 0..n {
            if let Some(f) = cols.fixed[c] {
                cols.max[c] = f.max(cols.min[c]).max(span_max[c]);
            }
            cols.max[c] = cols.max[c].max(cols.min[c]);
        }
        cols
    }

    /// (min-content, max-content) width of a table's content box
    /// (columns plus border spacing). The caller has resolved collapsed
    /// border metrics before taking the table's outer dimensions.
    pub(crate) fn table_intrinsic(&mut self, table: &mut LayoutBox, available: Option<f32>) -> (f32, f32) {
        let _probe = self.grid_publication.probe();
        let g = build_grid(table, self.ctx.doc);
        let (hs, _) = self.spacing(table);
        let spacing = if g.ncols > 0 { (g.ncols + 1) as f32 * hs } else { 0.0 };
        if uses_fixed_layout(&table.style) {
            // Only column and first-row width declarations supply the
            // intrinsic floor in fixed mode, not the contents of the cells.
            let width = self.fixed_columns(table, &g, 0.0).iter().sum::<f32>() + spacing;
            table.width_from_outside = false;
            return (width, width);
        }
        let cols = self.column_constraints(table, &g);
        let min: f32 = cols.min.iter().sum::<f32>() + spacing;
        let mut max: f32 = cols.max.iter().sum::<f32>() + spacing;
        // Percentage columns ask for a table wide enough to honour them.
        let total_pct: f32 = cols.pct.iter().flatten().sum::<f32>().min(100.0);
        table.width_from_outside = false;
        if total_pct > 0.0 {
            for c in 0..g.ncols {
                if let Some(p) = cols.pct[c].filter(|p| *p > 0.0) {
                    max = max.max(cols.max[c] * 100.0 / p + spacing);
                }
            }
            let rest: f32 = (0..g.ncols).filter(|&c| cols.pct[c].is_none()).map(|c| cols.max[c]).sum();
            if total_pct < 100.0 {
                max = max.max(rest * 100.0 / (100.0 - total_pct) + spacing);
            } else if cols.pct.iter().zip(&cols.max).any(|(pct, max)| pct.unwrap_or(0.0) == 0.0 && *max > 0.0) {
                // There is no finite width that satisfies both 100% of
                // the assignable width and a positive non-percent width.
                table.width_from_outside = true;
                if let Some(available) = available {
                    max = max.max(available);
                }
            }
        }
        (min, max.max(min))
    }

    /// Distribute the available column width `w` (excluding spacing).
    fn distribute(cols: &Columns, range: Range<usize>, w: f32) -> Vec<f32> {
        let min = &cols.min[range.clone()];
        let max = &cols.max[range.clone()];
        let fixed_widths = &cols.fixed[range.clone()];
        let pct = &cols.pct[range];
        let n = min.len();
        let sum_min: f32 = min.iter().sum();
        if n == 0 {
            return Vec::new();
        }
        if w <= sum_min {
            return min.to_vec();
        }
        let mut out = min.to_vec();
        // Percentage columns first; when there is not room for all of them
        // each gets the same part of what it is missing (CSS Tables 3
        // §3.9.3, the min-content-percentage guess).
        let mut remaining = w - sum_min;
        let mut pct_total = 0.0;
        let want: Vec<f32> = (0..n).map(|c| pct[c].map_or(0.0, |p| {
            let p = p.min(100.0 - pct_total).max(0.0);
            pct_total += p;
            (w * p / 100.0 - min[c]).max(0.0)
        })).collect();
        let total: f32 = want.iter().sum();
        if total > 0.0 {
            let part = (remaining / total).min(1.0);
            for c in 0..n {
                out[c] += want[c] * part;
            }
            remaining -= total * part;
        }
        let fixed: Vec<usize> = (0..n).filter(|&c| pct[c].is_none() && fixed_widths[c].is_some()).collect();
        let auto: Vec<usize> = (0..n).filter(|&c| pct[c].is_none() && fixed_widths[c].is_none()).collect();
        // Grow fixed columns to their width, then auto columns to max.
        for set in [&fixed, &auto] {
            if remaining <= 0.0 {
                break;
            }
            let need: Vec<f32> = set.iter().map(|&c| (max[c] - out[c]).max(0.0)).collect();
            let total: f32 = need.iter().sum();
            if total <= 0.0 {
                continue;
            }
            let give = remaining.min(total);
            for (k, &c) in set.iter().enumerate() {
                out[c] += give * need[k] / total;
            }
            remaining -= give;
        }
        // Excess: to auto columns (by max width), else fixed, else percent.
        if remaining > 0.01 {
            let targets: Vec<usize> = if !auto.is_empty() {
                auto
            } else if !fixed.is_empty() {
                fixed
            } else {
                (0..n).collect()
            };
            // (Percentage columns share it by their percentages.)
            let weights: Vec<f32> = targets.iter().map(|&c| pct[c].filter(|p| *p > 0.0).unwrap_or(out[c])).collect();
            let mut add = vec![0.0; targets.len()];
            spread(&mut add, &weights, remaining);
            for (k, &c) in targets.iter().enumerate() {
                out[c] += add[k];
            }
        }
        out
    }

    /// `table-layout: fixed` column widths (CSS 2.1 §17.5.2.1).
    fn fixed_columns(&mut self, table: &mut LayoutBox, g: &Grid, w: f32) -> Vec<f32> {
        // (A `calc()` mixing a percentage in a fixed table's column or cell
        // width counts as `auto`.)
        let plain = |l: &Length| if matches!(l, Length::Calc(..) | Length::Math(_)) { None } else { l.resolve(w) };
        let mut widths: Vec<Option<f32>> = g.col_widths.iter().map(plain).collect();
        let mut percent: Vec<bool> = g.col_widths.iter().map(|l| matches!(l, Length::Percent(_))).collect();
        let mut border_floors = Vec::new();
        let spacing = self.spacing(table).0;
        let rtl = table.style.direction == rabbithole_style::Direction::Rtl;
        // Only the first row participates in fixed column sizing.
        for info in g.cells.iter().take_while(|c| c.row == 0) {
            let cell = cell_ref(table, info);
            if table.style.border_collapse {
                let b = &cell.style.border_width;
                if b.left > 0.0 || b.right > 0.0 {
                    if border_floors.is_empty() {
                        border_floors.resize(g.ncols, 0.0);
                    }
                    let (start, end) = if rtl { (b.right, b.left) } else { (b.left, b.right) };
                    border_floors[info.col] += start;
                    border_floors[info.col + info.colspan - 1] += end;
                }
            }
            let ex = cell_extras(&cell.style);
            let Some(cw) = plain(&cell.style.width) else { continue };
            let cw = if cell.style.box_sizing == BoxSizing::BorderBox { cw.max(ex) } else { cw + ex };
            let span = info.colspan as f32;
            // (A length covers the spacing between the columns too; a
            // percentage is shared as it is.)
            let share = if matches!(cell.style.width, Length::Percent(_)) { cw / span } else { (cw - (span - 1.0) * spacing).max(0.0) / span };
            for c in info.col..info.col + info.colspan {
                if widths[c].is_none() {
                    widths[c] = Some(share);
                    percent[c] = matches!(cell.style.width, Length::Percent(_));
                }
            }
        }
        // Percentages that do not fit beside the lengths share the room the
        // lengths leave.
        let sum = |percentages: bool| widths.iter().zip(&percent).filter(|(_, &p)| p == percentages).filter_map(|(x, _)| *x).sum::<f32>();
        let (lengths, percentages) = (sum(false), sum(true));
        if percentages > 0.0 && w > 0.0 && lengths + percentages > w + 0.01 {
            let part = (w - lengths).max(0.0) / percentages;
            for (x, _) in widths.iter_mut().zip(&percent).filter(|(_, &p)| p) {
                *x = x.map(|x| x * part);
            }
        }
        let used: f32 = widths.iter().flatten().sum();
        let free = widths.iter().filter(|width| width.is_none()).count();
        let available = (w - used).max(0.0);
        let mut share = if free > 0 { available / free as f32 } else { 0.0 };
        let unassigned = widths.iter().zip(&border_floors)
            .filter_map(|(width, &floor)| width.is_none().then_some(floor));
        if unassigned.clone().any(|floor| floor > share) {
            let mut floors: Vec<_> = unassigned.collect();
            // Keep the remaining column widths as equal as possible. Pin a
            // column only if its own border will not fit at the equal share.
            if floors.iter().sum::<f32>() <= available {
                floors.sort_unstable_by(|a, b| b.total_cmp(a));
                let mut remaining = available;
                let mut unpinned = free;
                for floor in floors {
                    if floor <= share {
                        break;
                    }
                    remaining -= floor;
                    unpinned -= 1;
                    share = if unpinned > 0 { remaining / unpinned as f32 } else { 0.0 };
                }
            } else {
                border_floors.clear();
            }
        }
        let mut out: Vec<f32> = widths.iter().enumerate().map(|(c, width)| {
            width.unwrap_or_else(|| share.max(border_floors.get(c).copied().unwrap_or(0.0)))
        }).collect();
        let total: f32 = out.iter().sum();
        if free == 0 && total == 0.0 && w > 0.0 && !out.is_empty() {
            let each = w / out.len() as f32;
            out.fill(each);
        } else if free == 0 && total < w && total > 0.0 {
            // All columns sized: the extra goes to them proportionally,
            // to the non-percentage ones when there are any.
            let fixed: f32 = out.iter().zip(&percent).filter(|(_, p)| !**p).map(|(x, _)| *x).sum();
            if fixed > 0.0 && fixed < total {
                let k = (w - (total - fixed)) / fixed;
                for (x, p) in out.iter_mut().zip(&percent) {
                    if !*p {
                        *x *= k;
                    }
                }
            } else {
                let k = w / total;
                for x in &mut out {
                    *x *= k;
                }
            }
        }
        out
    }

    fn column_widths(&mut self, table: &mut LayoutBox, grid: &Grid, width: f32, spacing: f32) -> Vec<f32> {
        let assignable = (width - spacing).max(0.0);
        if uses_fixed_layout(&table.style) {
            self.fixed_columns(table, grid, assignable)
        } else {
            let constraints = self.column_constraints(table, grid);
            Self::distribute(&constraints, 0..grid.ncols, assignable)
        }
    }

    /// Lay out a table's rows and return its content height.
    pub(crate) fn layout_table(&mut self, b: &mut LayoutBox, cb: &Cb) -> f32 {
        let g = build_grid(b, self.ctx.doc);
        let (hs, vs) = self.spacing(b);
        let n = g.ncols;
        let spacing = if n > 0 { (n + 1) as f32 * hs } else { 0.0 };
        let widths = self.column_widths(b, &g, cb.width, spacing);
        let table_w: f32 = widths.iter().sum::<f32>() + spacing;
        if table_w > cb.width + 0.01 {
            let extra = table_w - cb.width;
            b.rect.w += extra;
            b.content_rect.w += extra;
        }
        let projected = ProjectedColumns::new(b, &g, &widths, hs);
        if let Some(columns) = &projected {
            let width = (b.content_rect.w - table_w + columns.width()).max(0.0);
            b.rect.w += width - b.content_rect.w;
            b.content_rect.w = width;
        }
        let content_x = b.content_rect.x;
        let content_y = b.content_rect.y;
        let mut col_x = Vec::with_capacity(n);
        let mut x = content_x + hs;
        for w in &widths {
            col_x.push(x);
            x += w + hs;
        }
        // Right to left, the columns run from the right edge (CSS 2.1
        // §17.5: the table's direction orders them).
        let rtl = b.style.direction == rabbithole_style::Direction::Rtl;
        if rtl {
            let right = x - hs;
            for (cx, w) in col_x.iter_mut().zip(&widths) {
                *cx = content_x + hs + (right - (*cx + w));
            }
        }
        let span_w = |c: usize, span: usize| -> f32 { widths[c..c + span].iter().sum::<f32>() + (span.saturating_sub(1)) as f32 * hs };
        // The left edge of `span` columns from `c`.
        let span_x = |c: usize, span: usize| -> f32 { if rtl { col_x[c + span - 1] } else { col_x[c] } };
        let visible_span = |c, span| match &projected {
            Some(columns) => {
                let (x, width, visible) = columns.span(c, span, rtl);
                (content_x + x, width, visible)
            }
            None => (span_x(c, span), span_w(c, span), span),
        };

        // Pass 1: lay out cells (at y = 0) and measure them.
        let nrows = g.rows.len();
        let mut measured = Vec::with_capacity(g.cells.len());
        for info in &g.cells {
            let cw = span_w(info.col, info.colspan);
            let cell = cell_mut(b, info);
            if cell.style.empty_cells_hide && !cell.style.border_collapse && cell_is_empty(cell) {
                cell.style = Rc::new(hidden_cell_style(&cell.style));
            }
            let ex = cell_extras(&cell.style);
            let ccb = Cb { x: span_x(info.col, info.colspan), width: cw, height: None };
            let mut bfc = Bfc::new();
            let content_height = self.layout_block_measuring_content(
                cell, &ccb, 0.0, &mut bfc, WidthMode::Fixed((cw - ex).max(0.0)),
            );
            // Cells have no margins.
            let m = cell.margin;
            if m.left != 0.0 || m.top != 0.0 {
                cell.translate(-m.left, -m.top);
            }
            cell.margin = Edges::all(0.0);
            cell.rect.w = cw;
            let baseline = cell
                .first_baseline()
                .map(|bl| bl - cell.rect.y)
                .unwrap_or_else(|| cell.content_rect.bottom() - cell.rect.y);
            measured.push(MeasuredCell {
                height: cell.rect.h,
                baseline,
                no_baseline: cell_is_empty(cell) && cell.first_baseline().is_none(),
                occupied_height: content_height + (cell.rect.h - cell.content_rect.h),
            });
        }

        // Row heights.
        let mut row_h = vec![0.0f32; nrows];
        let mut row_base = vec![0.0f32; nrows];
        let separate = !b.style.border_collapse;
        let mut collapsed_rows = Vec::new();
        for (r, p) in g.rows.iter().enumerate() {
            let row = row_ref(b, *p);
            if let Length::Px(h) = row.style.height {
                row_h[r] = h.max(0.0);
            }
            if row.style.visibility_collapse || g.row_group[r].is_some_and(|group| b.children[group].style.visibility_collapse) {
                if collapsed_rows.is_empty() {
                    collapsed_rows.resize(nrows, false);
                }
                collapsed_rows[r] = true;
            }
        }
        let baseline_aligned = |s: &ComputedStyle| !matches!(cell_vertical_align(s), VerticalAlign::Top | VerticalAlign::Middle | VerticalAlign::Bottom);
        for (i, info) in g.cells.iter().enumerate() {
            if baseline_aligned(&cell_ref(b, info).style) && !measured[i].no_baseline {
                row_base[info.row] = row_base[info.row].max(measured[i].baseline);
            }
        }
        let mut spanning = Vec::new();
        for (i, info) in g.cells.iter().enumerate() {
            let measurement = &measured[i];
            let need = if baseline_aligned(&cell_ref(b, info).style) && !measurement.no_baseline {
                row_base[info.row] - measurement.baseline + measurement.height
            } else {
                measurement.height
            };
            if info.rowspan == 1 {
                row_h[info.row] = row_h[info.row].max(need);
            } else {
                spanning.push((info.row, info.row + info.rowspan, need));
            }
        }
        // Redistribute spanning cells from the inner intervals outward.
        // With identical intervals, the tallest cell establishes the need.
        if !spanning.is_empty() {
            let mut starts_span = vec![false; nrows];
            let mut fixed: Vec<_> = g.rows.iter().map(|&p| matches!(row_ref(b, p).style.height, Length::Px(_))).collect();
            for info in &g.cells {
                if info.rowspan > 1 {
                    starts_span[info.row] = true;
                } else if matches!(cell_ref(b, info).style.height, Length::Px(_)) {
                    fixed[info.row] = true;
                }
            }
            spanning.sort_by(|&(a_start, a_end, a_height), &(b_start, b_end, b_height)| {
                a_end.cmp(&b_end).then_with(|| b_start.cmp(&a_start)).then_with(|| b_height.total_cmp(&a_height))
            });
            for (start, end, need) in spanning {
                let have = row_h[start..end].iter().sum::<f32>() + (end - start - 1) as f32 * vs;
                if need > have {
                    distribute_rowspan_height(&mut row_h[start..end], &fixed[start..end], &starts_span[start..end], need - have);
                }
            }
        }
        let has_group_height = b.children.iter().any(|child| {
            is_row_group(child) && child.style.height.resolve_definite(cb.height).is_some()
        });
        let mut empty_heights: Vec<_> = g.empty_groups.iter().map(|&(i, _)| {
            row_group_height(b.children[i].style.height, cb.height).unwrap_or(0.0).max(0.0)
        }).collect();
        let empty_total = empty_heights.iter().sum::<f32>();
        let row_total = row_h.iter().sum::<f32>();
        let vs = if n == 0 && cb.height.is_none() && row_total == 0.0 && !has_group_height { 0.0 } else { vs };
        let outer_spacing = if nrows > 0 { (nrows + 1) as f32 * vs } else { 0.0 };
        let rows_total = row_total + empty_total + outer_spacing;
        if (nrows > 0 || !empty_heights.is_empty()) && (has_group_height || cb.height.is_some_and(|target| target > rows_total + 0.01)) {
            let mut constrained: Vec<_> = g.rows.iter().map(|&p| !row_ref(b, p).style.height.is_auto()).collect();
            for info in &g.cells {
                if info.rowspan == 1 && !cell_ref(b, info).style.height.is_auto() {
                    constrained[info.row] = true;
                }
            }
            // A row group's height acts as a minimum, with percentage rows
            // sized against the group before distributing its remaining space.
            if has_group_height {
                let mut first = 0;
                while first < nrows {
                    let group = g.row_group[first];
                    let end = first + g.row_group[first..].iter().take_while(|&&next| next == group).count();
                    if let Some(height) = group.and_then(|i| row_group_height(b.children[i].style.height, cb.height)) {
                        let target = (height - (end - first - 1) as f32 * vs).max(0.0);
                        let extra = target - row_h[first..end].iter().sum::<f32>();
                        if extra > 0.01 {
                            let heights = &mut row_h[first..end];
                            let extra = distribute_percentage_rows(b, &g.rows[first..end], heights, target, extra);
                            distribute_row_height(heights, &constrained[first..end], extra);
                        }
                    }
                    first = end;
                }
            }
            if let Some(target) = cb.height {
                let used = if has_group_height { row_h.iter().sum::<f32>() + empty_total + outer_spacing } else { rows_total };
                let extra = target - used;
                if extra > 0.01 {
                    distribute_table_height(b, &g, &mut row_h, &constrained, &mut empty_heights, target - outer_spacing, extra);
                }
            }
        }

        // Pass 2: project visible rows without changing the sizing of the
        // original grid. Only visible tracks keep their share of spacing.
        let keep_row = |r: usize| !collapsed_rows.get(r).copied().unwrap_or(false);
        let first = (0..nrows).find(|&r| keep_row(r));
        let last = (0..nrows).rfind(|&r| keep_row(r));
        let keep_group = |b: &LayoutBox, group: usize| !b.children[group].style.visibility_collapse;
        b.table_tracks_collapsed = !collapsed_rows.is_empty() || g.empty_groups.iter().any(|&(group, _)| !keep_group(b, group));
        let project_borders = !separate && (b.table_tracks_collapsed || projected.is_some());
        let mut row_y = vec![0.0f32; nrows];
        let grid_top = content_y + if first.is_some() { vs } else { 0.0 };
        let mut y = grid_top;
        let mut empty = g.empty_groups.iter().zip(empty_heights.iter()).peekable();
        let mut empty_y = Vec::new();
        for r in 0..=nrows {
            while empty.peek().is_some_and(|((_, first), _)| *first == r) {
                let (&(group, _), &height) = empty.next().unwrap();
                let height = if keep_group(b, group) { height } else { 0.0 };
                empty_y.push((group, y, height));
                y += height;
            }
            if r < nrows {
                row_y[r] = y;
                if keep_row(r) {
                    y += row_h[r] + vs;
                }
            }
        }
        let content_h = y - content_y;
        let (grid_x, grid_w) = if n > 0 {
            let (x, width, _) = visible_span(0, n);
            (x, width)
        } else {
            (content_x, b.content_rect.w)
        };
        for (i, info) in g.cells.iter().enumerate() {
            let end = info.row + info.rowspan;
            let total_h: f32 = row_h[info.row..end].iter().sum::<f32>() + (info.rowspan - 1) as f32 * vs;
            let measurement = &measured[i];
            let base = row_base[info.row];
            let cell = cell_mut(b, info);
            let dy = row_y[info.row] - cell.rect.y;
            let columns_collapsed = if let Some(columns) = &projected {
                let (offset, width, count) = columns.span(info.col, info.colspan, rtl);
                let dx = content_x + offset - span_x(info.col, info.colspan);
                cell.translate(dx, dy);
                let removed_w = cell.rect.w - width;
                cell.rect.w = width;
                cell.content_rect.w = (cell.content_rect.w - removed_w).max(0.0);
                // Keep the content laid out at the original width, anchored
                // to inline-start inside the projected cell.
                if count != info.colspan && cell.style.direction == rabbithole_style::Direction::Rtl {
                    shift_contents(cell, -removed_w, 0.0);
                }
                count != info.colspan
            } else {
                cell.translate(0.0, dy);
                false
            };
            let slack = (total_h - measurement.occupied_height).max(0.0);
            let shift = match cell_vertical_align(&cell.style) {
                VerticalAlign::Top => 0.0,
                VerticalAlign::Middle => slack / 2.0,
                VerticalAlign::Bottom => slack,
                _ if measurement.no_baseline => 0.0,
                _ => base - measurement.baseline,
            };
            if shift.abs() > 0.001 {
                shift_contents(cell, 0.0, shift);
            }
            let (used_h, visible_rows) = if collapsed_rows.is_empty() {
                (total_h, info.rowspan)
            } else {
                let (height, count) = (info.row..end).filter(|&r| keep_row(r))
                    .fold((0.0, 0usize), |(height, count), r| (height + row_h[r], count + 1));
                (height + count.saturating_sub(1) as f32 * vs, count)
            };
            cell.table_tracks_collapsed = columns_collapsed || visible_rows != info.rowspan;
            cell.projected_table_border = project_borders;
            let extra = used_h - cell.rect.h;
            cell.rect.h = used_h;
            cell.content_rect.h = (cell.content_rect.h + extra).max(0.0);
        }
        for (r, p) in g.rows.iter().enumerate() {
            let row = row_mut(b, *p);
            let height = if keep_row(r) { row_h[r] } else { 0.0 };
            row.projected_table_border = project_borders;
            row.rect = Rect::new(grid_x, row_y[r], grid_w, height);
            row.content_rect = row.rect;
            row.margin = Edges::all(0.0);
            row.rel_applied = (0.0, 0.0);
            row.col_pieces = None;
            // (Its cells were placed, and their contents aligned.)
            row.contents_fp.set(None);
            if self.in_column_flow || row.column_groups.is_some() {
                crate::multicol::record_cell_flows(row, self.in_column_flow);
            }
        }
        // The table's baselines: its first and last visible rows' (CSS 2.1
        // §17.5.3). A row without a baseline-aligned cell has the lowest
        // content edge of its cells.
        for (set, row) in [first, last].into_iter().enumerate() {
            let Some(r) = row else {
                b.flex_baselines[set] = crate::tree::FLEX_BASELINE_UNSET;
                continue;
            };
            let cells = || g.cells.iter().filter(|c| c.row == r).map(|c| cell_ref(b, c));
            let aligned = cells().any(|c| baseline_aligned(&c.style) && !(cell_is_empty(c) && c.first_baseline().is_none()));
            // (A row without cells has its baseline at its top.)
            let base = if aligned { Some(row_base[r]) } else { cells().map(|c| c.content_rect.bottom() - row_y[r]).reduce(f32::max).or(Some(0.0)) };
            b.edge_baselines = !aligned;
            b.flex_baselines[set] = base.map_or(crate::tree::FLEX_BASELINE_UNSET, |base| (row_y[r] + base - b.rect.y).to_bits());
        }
        // Row groups span their rows.
        let mut cursor = grid_top;
        let mut i = 0;
        while i < b.children.len() {
            if is_row_group(&b.children[i]) {
                let rows: Vec<usize> = (0..nrows).filter(|&r| g.row_group[r] == Some(i)).collect();
                let (top, bottom) = if let Some(&first) = rows.iter().find(|&&r| keep_row(r)) {
                    let last = rows.iter().copied().rfind(|&r| keep_row(r)).unwrap_or(first);
                    (row_y[first], row_y[last] + row_h[last])
                } else if let Some(&first) = rows.first() {
                    (row_y[first], row_y[first])
                } else {
                    empty_y.iter().find(|&&(group, _, _)| group == i)
                        .map_or((cursor, cursor), |&(_, top, height)| (top, top + height))
                };
                cursor = bottom;
                let grp = &mut b.children[i];
                grp.projected_table_border = project_borders;
                grp.rect = Rect::new(grid_x, top, grid_w, bottom - top);
                grp.content_rect = grp.rect;
                grp.margin = Edges::all(0.0);
                grp.rel_applied = (0.0, 0.0);
                grp.col_pieces = None;
                grp.contents_fp.set(None);
            } else if b.children[i].kind == BoxKind::TableRow {
                cursor = b.children[i].rect.bottom();
            }
            i += 1;
        }
        // Positioned rows and row groups are the containing blocks of
        // their absolutely positioned descendants (rows first: a group's
        // walk stops at positioned rows).
        // Transformed ones too (and of their fixed descendants).
        if g.rows.iter().any(|p| crate::block::contains_positioned(&row_ref(b, *p).style)) {
            for p in g.rows.iter() {
                let row = row_mut(b, *p);
                if crate::block::contains_positioned(&row.style) {
                    let r = row.rect;
                    self.layout_abs_descendants_of(row, r);
                }
            }
        }
        for i in 0..b.children.len() {
            if is_row_group(&b.children[i]) && crate::block::contains_positioned(&b.children[i].style) {
                let r = b.children[i].rect;
                self.layout_abs_descendants_of(&mut b.children[i], r);
            }
        }
        // Columns (painted beneath rows and cells).
        let (gy, gh) = match (first, last) {
            (Some(f), Some(l)) => (row_y[f], row_y[l] + row_h[l] - row_y[f]),
            _ => (content_y, 0.0),
        };
        for cbx in &g.col_boxes {
            if cbx.first >= n {
                continue;
            }
            let span = cbx.span.min(n - cbx.first).max(1);
            let (x, width, _) = visible_span(cbx.first, span);
            let r = Rect::new(x, gy, width, gh);
            let bx = match cbx.path.1 {
                Some(j) => &mut b.children[cbx.path.0].children[j],
                None => &mut b.children[cbx.path.0],
            };
            bx.rect = r;
            bx.content_rect = r;
            bx.rel_applied = (0.0, 0.0);
            bx.col_pieces = None;
        }
        if g.cells.iter().any(|c| cell_ref(b, c).style.border_shape.is_some()) {
            fold_part_backgrounds(b, &g);
        }
        if separate {
            b.table_paint = if hs != 0.0 || vs != 0.0 { column_backgrounds(b, &g).map(Box::new) } else { None };
        } else {
            let paint = if project_borders {
                let rows = (0..nrows).filter(|&r| keep_row(r)).map(|r| (r, row_y[r] - content_y, row_y[r] - content_y + row_h[r])).collect();
                let mut columns: Vec<_> = (0..n).filter_map(|c| {
                    let (x, width, count) = visible_span(c, 1);
                    (count != 0).then_some((c, x - content_x, x - content_x + width))
                }).collect();
                if rtl {
                    columns.reverse();
                }
                Some(self.projected_border_segments(b, &g, rows, columns, rtl))
            } else {
                None
            };
            if let Some(TablePaint::CollapsedBorders { projected, .. }) = b.table_paint.as_deref_mut() {
                *projected = paint;
            } else if paint.is_some() {
                b.table_paint = Some(Box::new(TablePaint::CollapsedBorders { edges: Vec::new(), projected: paint }));
            }
        }
        // Anything else (stray out-of-flow boxes) sits at the table origin.
        for c in b.children.iter_mut() {
            if c.flow == Flow::Absolute {
                c.static_pos = (content_x, content_y);
                c.static_align = None;
            }
        }
        content_h
    }

    fn projected_wrapper_width(&mut self, wrapper: &mut LayoutBox, cb: &Cb, caption_min: f32) -> Option<f32> {
        let table = wrapper.children.iter_mut().find(|child| child.formatting == Formatting::Table)?;
        if !has_collapsed_columns(table) {
            return None;
        }
        let grid = build_grid(table, self.ctx.doc);
        let hs = self.spacing(table).0;
        let spacing = if grid.ncols > 0 { (grid.ncols + 1) as f32 * hs } else { 0.0 };
        let extras = horizontal_extras(&table.style, cb.width);
        let unprojected = self.compute_width(table, cb.width, cb.height, extras, Some(0.0), Some(0.0), WidthMode::TableGrid(caption_min)).0;
        let widths = self.column_widths(table, &grid, unprojected, spacing);
        let projected = ProjectedColumns::new(table, &grid, &widths, hs)?;
        let tracks = widths.iter().sum::<f32>() + spacing;
        let width = (unprojected - tracks).max(0.0) + projected.width() + extras;
        Some(width.max(caption_min))
    }

    /// Lay out a table wrapper's contents: captions above/below the table.
    pub(crate) fn layout_table_wrapper(&mut self, b: &mut LayoutBox, cb: &Cb) -> f32 {
        let content_y = b.content_rect.y;
        let caption_min = self.table_caption_min_width(b);
        let mut caption_cb = *cb;
        if let Some(width) = self.projected_wrapper_width(b, cb, caption_min) {
            b.rect.w += width - b.content_rect.w;
            b.content_rect.w = width;
            caption_cb.width = width;
        }
        // A wrapper given a height (a stretched or flexed flex item) passes
        // what its captions leave to its table (CSS Tables 3 §3.9.2).
        let table_h = cb.height.map(|h| {
            let mut captions = 0.0;
            for c in b.children.iter_mut().filter(|c| c.formatting != Formatting::Table && c.flow.is_in_flow()) {
                let mut bfc = Bfc::new();
                self.layout_block(c, &caption_cb, 0.0, &mut bfc, WidthMode::Fill);
                captions += c.rect.h + c.margin.top + c.margin.bottom;
            }
            (h - captions).max(0.0)
        });
        let mut y = content_y;
        for i in 0..b.children.len() {
            let c = &mut b.children[i];
            let mut bfc = Bfc::new();
            if c.formatting == Formatting::Table {
                if let Some(h) = table_h {
                    let pad = crate::block::resolve_edges(&c.style.padding, cb.width);
                    let pb_v = pad.top + pad.bottom + c.style.border_width.top + c.style.border_width.bottom;
                    self.forced_content_height = Some((h - pb_v).max(0.0));
                }
                self.layout_block(c, cb, y, &mut bfc, WidthMode::TableGrid(caption_min));
                self.forced_content_height = None;
                y = c.rect.bottom();
            } else if c.flow.is_in_flow() {
                let mt = c.style.margin.top.resolve_or_zero(caption_cb.width);
                self.layout_block(c, &caption_cb, y + mt, &mut bfc, WidthMode::Fill);
                y = c.rect.bottom() + c.margin.bottom;
            }
        }
        y - content_y
    }

    /// CAPMIN is the largest min-content contribution of the captions.
    pub(crate) fn table_caption_min_width(&mut self, wrapper: &mut LayoutBox) -> f32 {
        let mut min: f32 = 0.0;
        for caption in wrapper.children.iter_mut().filter(|c| c.formatting != Formatting::Table && c.is_in_flow()) {
            let extras = extras_px(&caption.style);
            min = min.max(self.intrinsic(caption).0 + extras);
        }
        min
    }

    /// Border-box width of a wrapper's table (to size the wrapper).
    pub(crate) fn wrapped_table_width(&mut self, b: &mut LayoutBox, avail: f32, mode: WidthMode) -> f32 {
        let Some(t) = b.children.iter_mut().find(|c| c.formatting == Formatting::Table) else { return 0.0 };
        let width = match mode {
            WidthMode::Fixed(w) => w,
            _ => {
                let (min, max) = self.intrinsic_for_width(t, avail, None);
                let pb = horizontal_extras(&t.style, avail);
                let content = match t.style.width.resolve(avail) {
                    Some(w) => {
                        let w = if t.style.box_sizing == BoxSizing::BorderBox { w - pb } else { w };
                        self.clamp_width(&t.style.clone(), w.max(0.0), avail, pb).max(min)
                    }
                    None => crate::block::shrink_to_fit(min, max, (avail - pb).max(0.0)),
                };
                content + pb
            }
        };
        width.max(self.table_caption_min_width(b))
    }


    fn projected_border_segments(
        &self,
        table: &LayoutBox,
        grid: &Grid,
        rows: Vec<TrackBand>,
        columns: Vec<TrackBand>,
        rtl: bool,
    ) -> Vec<crate::tree::ProjectedTableBorder> {
        if rows.is_empty() || columns.is_empty() {
            return Vec::new();
        }
        let vertical = table.style.layout_transposed.then_some(table.style.writing_mode);
        let orig = |b: &LayoutBox| cascaded_table_border_style(self.ctx, b, vertical);
        let table_style = orig(table);
        let cells: Vec<_> = grid.cells.iter().map(|cell| {
            let cell = cell_ref(table, cell);
            (orig(cell), cell.has_straight_table_border())
        }).collect();
        let row_styles: Vec<_> = grid.rows.iter().map(|&row| orig(row_ref(table, row))).collect();
        let (col_styles, col_groups) = grid_column_border_styles(table, grid, &orig);
        let row_groups: Vec<_> = table.children.iter().map(|child| is_row_group(child).then(|| orig(child))).collect();
        let borders = VisibleTableBorders {
            grid, rows: &rows, columns: &columns, rtl, table: &table_style, cells: &cells,
            paint_outer: table.has_straight_table_border() && table_style.visibility != rabbithole_style::Visibility::Hidden,
            row_styles: &row_styles, row_groups: &row_groups, col_styles: &col_styles, col_groups: &col_groups,
        };
        borders.segments()
    }

    pub(crate) fn resolve_collapsed_borders(&mut self, table: &mut LayoutBox) {
        resolve_collapsed_borders(self.ctx, table);
    }
}

fn cascaded_table_border_style(ctx: &crate::LayoutContext, b: &LayoutBox, vertical: Option<rabbithole_style::WritingMode>) -> Rc<ComputedStyle> {
    if b.pseudo.is_none() {
        if let Some(style) = b.node.and_then(|n| ctx.styles.get(n)) {
            return match vertical {
                Some(wm) => Rc::new(crate::wm::transposed_as(style, wm)),
                None => style.clone(),
            };
        }
    }
    b.style.clone()
}

/// Resolve collapsed borders (CSS 2.1 §17.6.2): every cell gets half of
/// each winning border (style and color of the winner), the table gets
/// the outer halves and no padding.
pub(crate) fn resolve_collapsed_borders(ctx: &crate::LayoutContext, table: &mut LayoutBox) {
    let projection = match table.table_paint.take().as_deref_mut() {
        Some(TablePaint::CollapsedBorders { projected, .. }) => projected.take(),
        _ => None,
    };
    let g = build_grid(table, ctx.doc);
    let vertical = table.style.layout_transposed.then_some(table.style.writing_mode);
    let orig = |b: &LayoutBox| cascaded_table_border_style(ctx, b, vertical);
    let tstyle = orig(table);
    let nrows = g.rows.len();
    let ncols = g.ncols;
    if nrows == 0 || ncols == 0 {
        let mut s = (*tstyle).clone();
        s.padding = Edges::all(Length::ZERO);
        if nrows != 0 {
            // A zero-column row grid has no cell edges with which to
            // share or paint the table border.
            s.border_width = Edges::all(0.0);
            s.border_style = Edges::all(BorderStyle::None);
        }
        copy_wrapper_properties(&table.style, &mut s);
        table.style = Rc::new(s);
        return;
    }
    let cell_styles: Vec<Rc<ComputedStyle>> = g.cells.iter().map(|c| orig(cell_ref(table, c))).collect();
    let new_cells = collapsed_border_winners(table, &g, &tstyle, &cell_styles, &orig);
    // Table sizing uses the outer halves and cell sizing uses the
    // inner halves. Additional segment painting is planned separately.
    let mut tb: [BorderCandidate; 4] = [(0.0, BorderStyle::None, Color::TRANSPARENT, 0); 4];
    let mut tw = [0.0f32; 4];
    for (i, c) in g.cells.iter().enumerate() {
        let [top, right, bottom, left] = new_cells[i];
        let mut s = (*cell_styles[i]).clone();
        let last_col = c.col + c.colspan - 1;
        let last_row = c.row + c.rowspan - 1;
        s.border_width = Edges { top: later_border_half(top.0), right: earlier_border_half(right.0), bottom: earlier_border_half(bottom.0), left: later_border_half(left.0) };
        s.border_style = Edges { top: top.1, right: right.1, bottom: bottom.1, left: left.1 };
        s.border_color = Edges { top: top.2, right: right.2, bottom: bottom.2, left: left.2 };
        if c.row == 0 && earlier_border_half(top.0) >= tw[0] {
            tw[0] = earlier_border_half(top.0);
            tb[0] = top;
        }
        if last_col + 1 == ncols && later_border_half(right.0) >= tw[1] {
            tw[1] = later_border_half(right.0);
            tb[1] = right;
        }
        if last_row + 1 == nrows && later_border_half(bottom.0) >= tw[2] {
            tw[2] = later_border_half(bottom.0);
            tb[2] = bottom;
        }
        if c.col == 0 && earlier_border_half(left.0) >= tw[3] {
            tw[3] = earlier_border_half(left.0);
            tb[3] = left;
        }
        cell_mut(table, c).style = Rc::new(s);
    }
    let (segmented, edges) = collapsed_border_segments(table, &g, &new_cells, tw, tb);
    table.table_paint = if projection.is_none() && edges.is_empty() && !segmented.iter().any(|s| *s) {
        None
    } else {
        Some(Box::new(TablePaint::CollapsedBorders { edges, projected: projection }))
    };
    let mut ts = (*tstyle).clone();
    ts.padding = Edges::all(Length::ZERO);
    ts.border_width = Edges { top: tw[0], right: tw[1], bottom: tw[2], left: tw[3] };
    let style_of = |side: usize| if segmented[side] { BorderStyle::None } else { tb[side].1 };
    ts.border_style = Edges { top: style_of(0), right: style_of(1), bottom: style_of(2), left: style_of(3) };
    ts.border_color = Edges { top: tb[0].2, right: tb[1].2, bottom: tb[2].2, left: tb[3].2 };
    copy_wrapper_properties(&table.style, &mut ts);
    table.style = Rc::new(ts);
}

/// Copy the properties that a table hands to its wrapper box when it has
/// captions (`wrap_table` resets them on the table). The collapsed borders
/// start again from the cascaded style, where they still have their values:
/// applied there too, a margin or an opacity would count twice.
fn copy_wrapper_properties(from: &ComputedStyle, to: &mut ComputedStyle) {
    to.margin = from.margin.clone();
    to.position = from.position;
    to.inset = from.inset.clone();
    to.float = from.float;
    to.clear = from.clear;
    to.z_index = from.z_index;
    to.transform = from.transform.clone();
    to.opacity = from.opacity;
    to.filters = from.filters.clone();
}

// Collapsed border candidate: width, style, color, and origin rank.
type BorderCandidate = (f32, BorderStyle, Color, u8);

fn side(s: &ComputedStyle, k: usize, rank: u8) -> BorderCandidate {
    let (w, st, c) = match k {
        0 => (s.border_width.top, s.border_style.top, s.border_color.top),
        1 => (s.border_width.right, s.border_style.right, s.border_color.right),
        2 => (s.border_width.bottom, s.border_style.bottom, s.border_color.bottom),
        _ => (s.border_width.left, s.border_style.left, s.border_color.left),
    };
    (if st.is_visible() { w } else { 0.0 }, st, c, rank)
}
fn style_rank(s: BorderStyle) -> u8 {
    match s {
        BorderStyle::Double => 6,
        BorderStyle::Solid => 5,
        BorderStyle::Dashed => 4,
        BorderStyle::Dotted => 3,
        BorderStyle::Ridge => 2,
        BorderStyle::Groove => 1,
        BorderStyle::None | BorderStyle::Hidden => 0,
    }
}
fn better(a: BorderCandidate, b: BorderCandidate) -> BorderCandidate {
    // `hidden` suppresses every other border (CSS 2.1 §17.6.2.1).
    if a.1 == BorderStyle::Hidden {
        return a;
    }
    if b.1 == BorderStyle::Hidden {
        return b;
    }
    let ka = (a.0, style_rank(a.1), a.3);
    let kb = (b.0, style_rank(b.1), b.3);
    if kb.0 > ka.0 || (kb.0 == ka.0 && (kb.1 > ka.1 || (kb.1 == ka.1 && kb.2 > ka.2))) {
        b
    } else {
        a
    }
}
// Two cells' borders differing only in colour: the one nearer the
// start (left in ltr, right in rtl: the previous column) and the
// top wins (CSS 2.1 §17.6.2.1, rule 5).
fn earlier_wins(own: BorderCandidate, earlier: BorderCandidate) -> BorderCandidate {
    let b = better(own, earlier);
    if b.1 != BorderStyle::Hidden && own.1 != BorderStyle::Hidden && b == own && own.0 == earlier.0 && style_rank(own.1) == style_rank(earlier.1) && own.3 == earlier.3 {
        earlier
    } else {
        b
    }
}
const CELL: u8 = 6;
const ROW: u8 = 5;
const GROUP: u8 = 4;
const COL: u8 = 3;
const COLGROUP: u8 = 2;
const TABLE: u8 = 1;

type TrackBand = (usize, f32, f32);
type ColumnGroupBorderStyle = Option<(usize, Rc<ComputedStyle>)>;

fn grid_column_border_styles(
    table: &LayoutBox,
    g: &Grid,
    orig: &impl Fn(&LayoutBox) -> Rc<ComputedStyle>,
) -> (Vec<Option<Rc<ComputedStyle>>>, Vec<ColumnGroupBorderStyle>) {
    let ncols = g.ncols;
    // Column and column-group styles per column (their boxes carry no
    // borders: read them from the cascade).
    let mut col_style: Vec<Option<Rc<ComputedStyle>>> = vec![None; ncols];
    let mut colgroup: Vec<Option<(usize, Rc<ComputedStyle>)>> = vec![None; ncols];
    for x in &g.col_boxes {
        let bx = match x.path.1 {
            Some(j) => &table.children[x.path.0].children[j],
            None => &table.children[x.path.0],
        };
        let st = orig(bx);
        let is_group = x.path.1.is_none() && bx.style.display == Display::TableColumnGroup;
        for k in x.first..(x.first + x.span).min(ncols) {
            if is_group {
                colgroup[k] = Some((x.path.0, st.clone()));
            } else {
                col_style[k] = Some(st.clone());
            }
        }
    }
    (col_style, colgroup)
}

const NO_BORDER: BorderCandidate = (0.0, BorderStyle::None, Color::TRANSPARENT, 0);

struct VisibleTableBorders<'a> {
    grid: &'a Grid,
    rows: &'a [TrackBand],
    columns: &'a [TrackBand],
    rtl: bool,
    table: &'a ComputedStyle,
    cells: &'a [(Rc<ComputedStyle>, bool)],
    paint_outer: bool,
    row_styles: &'a [Rc<ComputedStyle>],
    row_groups: &'a [Option<Rc<ComputedStyle>>],
    col_styles: &'a [Option<Rc<ComputedStyle>>],
    col_groups: &'a [ColumnGroupBorderStyle],
}

#[derive(Clone, Copy)]
struct VisibleSeam {
    border: BorderCandidate,
    paint: [bool; 2],
}

impl VisibleSeam {
    fn widths(self) -> [f32; 2] {
        let w = self.border.0;
        [earlier_border_half(w), later_border_half(w)]
    }

    fn extent(self, side: usize) -> f32 {
        if self.paint[side] { self.widths()[side] } else { 0.0 }
    }

    fn segment(
        self,
        horizontal: bool,
        cross: f32,
        along: (f32, f32),
    ) -> Option<(BorderCandidate, crate::tree::ProjectedTableBorder)> {
        let (width, style, color, _) = self.border;
        if width <= 0.0 || !style.is_visible() || along.1 <= along.0 {
            return None;
        }
        let [first, second] = self.widths();
        let start = cross - first;
        let end = cross + second;
        let clip_start = if self.paint[0] { start } else { cross };
        let clip_end = if self.paint[1] { end } else { cross };
        if clip_end <= clip_start {
            return None;
        }
        let area = |lo, hi| if horizontal {
            Rect::new(along.0, lo, along.1 - along.0, hi - lo)
        } else {
            Rect::new(lo, along.0, hi - lo, along.1 - along.0)
        };
        let rect = area(start, end);
        let clip = (clip_start != start || clip_end != end).then(|| area(clip_start, clip_end));
        Some((self.border, crate::tree::ProjectedTableBorder { rect, clip, horizontal, width, style, color }))
    }
}

impl VisibleTableBorders<'_> {
    fn cell_candidates(&self, before: Option<usize>, after: Option<usize>, sides: [usize; 2], earlier: usize) -> VisibleSeam {
        let parts = [before, after];
        let candidate = |i: usize| parts[i].map_or(NO_BORDER, |c| side(&self.cells[c].0, sides[i], CELL));
        let paint = parts.map(|c| c.is_none_or(|c| self.cells[c].1 && self.cells[c].0.visibility != rabbithole_style::Visibility::Hidden));
        VisibleSeam { border: better(candidate(earlier), candidate(1 - earlier)), paint }
    }

    fn horizontal(&self, edge: usize, col: usize) -> VisibleSeam {
        let before = edge.checked_sub(1).map(|r| self.rows[r].0);
        let after = self.rows.get(edge).map(|r| r.0);
        let col = self.columns[col].0;
        let a = before.and_then(|r| self.grid.slots[r][col]);
        let b = after.and_then(|r| self.grid.slots[r][col]);
        if a.is_some() && a == b {
            return VisibleSeam { border: NO_BORDER, paint: [false; 2] };
        }
        let mut seam = self.cell_candidates(a, b, [2, 0], 0);
        let groups = [before, after].map(|r| r.and_then(|r| self.grid.row_group[r]));
        for (i, (row, edge_side)) in [(before, 2), (after, 0)].into_iter().enumerate() {
            if let Some(row) = row {
                seam.border = better(seam.border, side(&self.row_styles[row], edge_side, ROW));
                if groups[0] != groups[1] {
                    if let Some(group) = groups[i].and_then(|g| self.row_groups[g].as_ref()) {
                        seam.border = better(seam.border, side(group, edge_side, GROUP));
                    }
                }
            } else {
                let edge_side = 2 - edge_side;
                if let Some(col_style) = &self.col_styles[col] {
                    seam.border = better(seam.border, side(col_style, edge_side, COL));
                }
                if let Some((_, group)) = &self.col_groups[col] {
                    seam.border = better(seam.border, side(group, edge_side, COLGROUP));
                }
                seam.border = better(seam.border, side(self.table, edge_side, TABLE));
                seam.paint[i] = self.paint_outer;
            }
        }
        seam
    }

    fn vertical(&self, row: usize, edge: usize) -> VisibleSeam {
        let before = edge.checked_sub(1).map(|c| self.columns[c].0);
        let after = self.columns.get(edge).map(|c| c.0);
        let row = self.rows[row].0;
        let a = before.and_then(|c| self.grid.slots[row][c]);
        let b = after.and_then(|c| self.grid.slots[row][c]);
        if a.is_some() && a == b {
            return VisibleSeam { border: NO_BORDER, paint: [false; 2] };
        }
        let mut seam = self.cell_candidates(a, b, [1, 3], usize::from(self.rtl));
        let groups = [before, after].map(|c| c.and_then(|c| self.col_groups[c].as_ref().map(|g| g.0)));
        let owners = [(before, 1), (after, 3)];
        for i in [usize::from(self.rtl), usize::from(!self.rtl)] {
            let (col, edge_side) = owners[i];
            if let Some(col) = col {
                if let Some(col_style) = &self.col_styles[col] {
                    seam.border = better(seam.border, side(col_style, edge_side, COL));
                }
                if groups[0] != groups[1] {
                    if let Some((_, group)) = &self.col_groups[col] {
                        seam.border = better(seam.border, side(group, edge_side, COLGROUP));
                    }
                }
            } else {
                let edge_side = 4 - edge_side;
                seam.border = better(seam.border, side(&self.row_styles[row], edge_side, ROW));
                if let Some(group) = self.grid.row_group[row].and_then(|g| self.row_groups[g].as_ref()) {
                    seam.border = better(seam.border, side(group, edge_side, GROUP));
                }
                seam.border = better(seam.border, side(self.table, edge_side, TABLE));
                seam.paint[i] = self.paint_outer;
            }
        }
        seam
    }

    fn segments(&self) -> Vec<crate::tree::ProjectedTableBorder> {
        let nr = self.rows.len();
        let nc = self.columns.len();
        let horizontal: Vec<_> = (0..=nr).map(|r| (0..nc).map(|c| self.horizontal(r, c)).collect::<Vec<_>>()).collect();
        let vertical: Vec<_> = (0..nr).map(|r| (0..=nc).map(|c| self.vertical(r, c)).collect::<Vec<_>>()).collect();
        let mut segments = Vec::new();
        for r in 0..=nr {
            let before = r.checked_sub(1).map(|r| self.rows[r].2);
            let after = self.rows.get(r).map(|r| r.1);
            let y = before.or(after).unwrap();
            let join = |c: usize, side| {
                let extent = |row: &Vec<VisibleSeam>| row[c].extent(side);
                let before = r.checked_sub(1).map_or(0.0, |r| extent(&vertical[r]));
                let after = vertical.get(r).map_or(0.0, extent);
                before.max(after)
            };
            for (c, &(_, left, right)) in self.columns.iter().enumerate() {
                let along = (left - join(c, 0), right + join(c + 1, 1));
                let winner = horizontal[r][c];
                if let (Some(before), Some(after)) = (before, after) {
                    // (A sum of heights can miss the next row by a rounding.)
                    if after > before + 0.01 {
                        let first = VisibleSeam { paint: [winner.paint[0], false], ..winner };
                        let second = VisibleSeam { paint: [false, winner.paint[1]], ..winner };
                        segments.extend(first.segment(true, before, along));
                        segments.extend(second.segment(true, after, along));
                        continue;
                    }
                }
                segments.extend(winner.segment(true, y, along));
            }
        }
        for (r, &(_, top, bottom)) in self.rows.iter().enumerate() {
            let join = |c: usize, edge: usize, side| {
                let before = c.checked_sub(1).map_or(0.0, |c| horizontal[edge][c].extent(side));
                let after = horizontal[edge].get(c).map_or(0.0, |seam| seam.extent(side));
                before.max(after)
            };
            for c in 0..=nc {
                let x = self.columns.get(c).map_or(self.columns[nc - 1].2, |c| c.1);
                segments.extend(vertical[r][c].segment(
                    false, x, (top - join(c, r, 0), bottom + join(c, r + 1, 1)),
                ));
            }
        }
        // At crossings, paint higher-priority borders above weaker ones.
        segments.sort_by(|(a, _), (b, _)| a.0.total_cmp(&b.0).then_with(|| (style_rank(a.1), a.3).cmp(&(style_rank(b.1), b.3))));
        segments.into_iter().map(|(_, segment)| segment).collect()
    }
}

/// Find the winners on the sides of each cell in this grid. Cell identities
/// use tree paths independently of their track indices in the grid.
fn collapsed_border_winners(
    table: &LayoutBox,
    g: &Grid,
    tstyle: &ComputedStyle,
    cell_styles: &[Rc<ComputedStyle>],
    orig: &impl Fn(&LayoutBox) -> Rc<ComputedStyle>,
) -> Vec<[BorderCandidate; 4]> {
    let nrows = g.rows.len();
    let ncols = g.ncols;
    let row_styles: Vec<Rc<ComputedStyle>> = g.rows.iter().map(|p| orig(row_ref(table, *p))).collect();
    let group_style = |r: usize| -> Option<Rc<ComputedStyle>> { g.row_group[r].map(|i| orig(&table.children[i])) };
    let (col_style, colgroup) = grid_column_border_styles(table, g, orig);
    let has_cols = !g.col_boxes.is_empty();
    let group_id = |k: usize| colgroup[k].as_ref().map(|(i, _)| *i);
    let col_side = |cand: BorderCandidate, k: usize, sd: usize| -> BorderCandidate {
        let mut cand = cand;
        if let Some(cs) = &col_style[k] {
            cand = better(cand, side(cs, sd, COL));
        }
        cand
    };
    let group_side = |cand: BorderCandidate, k: usize, sd: usize| -> BorderCandidate {
        match &colgroup[k] {
            Some((_, gs)) => better(cand, side(gs, sd, COLGROUP)),
            None => cand,
        }
    };
    let mut new_cells: Vec<[BorderCandidate; 4]> = Vec::with_capacity(g.cells.len());
    for (i, c) in g.cells.iter().enumerate() {
        let s = &cell_styles[i];
        let last_row = c.row + c.rowspan - 1;
        let last_col = c.col + c.colspan - 1;
        // Top.
        let mut top = side(s, 0, CELL);
        top = better(top, side(&row_styles[c.row], 0, ROW));
        if c.row > 0 {
            if let Some(j) = g.slots[c.row - 1][c.col] {
                top = earlier_wins(top, side(&cell_styles[j], 2, CELL));
            }
            top = better(top, side(&row_styles[c.row - 1], 2, ROW));
        }
        if c.row == 0 || g.row_group[c.row - 1] != g.row_group[c.row] {
            if let Some(gs) = group_style(c.row) {
                top = better(top, side(&gs, 0, GROUP));
            }
            if c.row > 0 {
                if let Some(gs) = group_style(c.row - 1) {
                    top = better(top, side(&gs, 2, GROUP));
                }
            }
        }
        if c.row == 0 {
            if has_cols {
                for k in c.col..=last_col.min(ncols - 1) {
                    top = group_side(col_side(top, k, 0), k, 0);
                }
            }
            top = better(top, side(tstyle, 0, TABLE));
        }
        // Bottom.
        let mut bottom = side(s, 2, CELL);
        bottom = better(bottom, side(&row_styles[last_row], 2, ROW));
        if last_row + 1 < nrows {
            if let Some(j) = g.slots[last_row + 1][c.col] {
                bottom = better(bottom, side(&cell_styles[j], 0, CELL));
            }
            bottom = better(bottom, side(&row_styles[last_row + 1], 0, ROW));
        }
        if last_row + 1 == nrows || g.row_group[last_row + 1] != g.row_group[last_row] {
            if let Some(gs) = group_style(last_row) {
                bottom = better(bottom, side(&gs, 2, GROUP));
            }
            if last_row + 1 < nrows {
                if let Some(gs) = group_style(last_row + 1) {
                    bottom = better(bottom, side(&gs, 0, GROUP));
                }
            }
        }
        if last_row + 1 == nrows {
            if has_cols {
                for k in c.col..=last_col.min(ncols - 1) {
                    bottom = group_side(col_side(bottom, k, 2), k, 2);
                }
            }
            bottom = better(bottom, side(tstyle, 2, TABLE));
        }
        // Left.
        let mut left = side(s, 3, CELL);
        if has_cols && c.col < ncols {
            left = col_side(left, c.col, 3);
            if c.col > 0 {
                left = col_side(left, c.col - 1, 1);
            }
            if c.col == 0 || group_id(c.col - 1) != group_id(c.col) {
                left = group_side(left, c.col, 3);
                if c.col > 0 {
                    left = group_side(left, c.col - 1, 1);
                }
            }
        }
        if c.col > 0 {
            if let Some(j) = g.slots[c.row][c.col - 1] {
                left = earlier_wins(left, side(&cell_styles[j], 1, CELL));
            }
        } else {
            left = better(left, side(&row_styles[c.row], 3, ROW));
            if let Some(gs) = group_style(c.row) {
                left = better(left, side(&gs, 3, GROUP));
            }
            left = better(left, side(tstyle, 3, TABLE));
        }
        // Right.
        let mut right = side(s, 1, CELL);
        if has_cols && last_col < ncols {
            right = col_side(right, last_col, 1);
            if last_col + 1 < ncols {
                right = col_side(right, last_col + 1, 3);
            }
            if last_col + 1 == ncols || group_id(last_col + 1) != group_id(last_col) {
                right = group_side(right, last_col, 1);
                if last_col + 1 < ncols {
                    right = group_side(right, last_col + 1, 3);
                }
            }
        }
        if last_col + 1 < ncols {
            if let Some(j) = g.slots[c.row][last_col + 1] {
                right = better(right, side(&cell_styles[j], 3, CELL));
            }
        } else {
            right = better(right, side(&row_styles[c.row], 1, ROW));
            if let Some(gs) = group_style(c.row) {
                right = better(right, side(&gs, 1, GROUP));
            }
            right = better(right, side(tstyle, 1, TABLE));
        }
        new_cells.push([top, right, bottom, left]);
    }
    new_cells
}

/// Halves of a winning border. The later side takes the larger half.
fn earlier_border_half(width: f32) -> f32 {
    (width / 2.0).floor()
}

fn later_border_half(width: f32) -> f32 {
    width - earlier_border_half(width)
}

/// Plan the pieces that the table paints separately from its uniform
/// borders. These pieces use cell and row paths, so painting can position
/// them from the final rectangles without feeding them back into sizing.
fn collapsed_border_segments(
    table: &LayoutBox,
    g: &Grid,
    new_cells: &[[BorderCandidate; 4]],
    outer_widths: [f32; 4],
    outer_winners: [BorderCandidate; 4],
) -> ([bool; 4], Vec<crate::tree::CollapsedEdge>) {
    let nrows = g.rows.len();
    let ncols = g.ncols;
    // Sides along which the edge cells' outer halves differ (a border on
    // some cells only, mixed styles or colors) are painted per cell; the
    // table paints the uniform ones.
    let mut edges: Vec<crate::tree::CollapsedEdge> = Vec::new();
    let mut segmented = [false; 4];
    for side in 0..4 {
        let outer = |c: &BorderCandidate| if side == 0 || side == 3 { earlier_border_half(c.0) } else { later_border_half(c.0) };
        let on_side = |c: &CellInfo| match side {
            0 => c.row == 0,
            1 => c.col + c.colspan == ncols,
            2 => c.row + c.rowspan == nrows,
            _ => c.col == 0,
        };
        let uniform = g.cells.iter().enumerate().filter(|(_, c)| on_side(c)).all(|(i, _)| {
            let cand = new_cells[i][side];
            let w = outer(&cand);
            (w == outer_widths[side] && cand.1 == outer_winners[side].1 && cand.2 == outer_winners[side].2) || (w <= 0.0 && outer_widths[side] <= 0.0)
        });
        if uniform {
            continue;
        }
        segmented[side] = true;
        for (i, c) in g.cells.iter().enumerate().filter(|(_, c)| on_side(c)) {
            let cand = new_cells[i][side];
            let w = outer(&cand);
            if w > 0.0 && cand.1.is_visible() {
                // At a break in the outer border, extend its band
                // across the full width of a matching perpendicular
                // border. The other half crosses into the next cell.
                let (start, end, limit, fixed, cross) = match side {
                    0 => (c.col, c.col + c.colspan, ncols, 0, [3, 1]),
                    1 => (c.row, c.row + c.rowspan, nrows, ncols - 1, [0, 2]),
                    2 => (c.col, c.col + c.colspan, ncols, nrows - 1, [3, 1]),
                    _ => (c.row, c.row + c.rowspan, nrows, 0, [0, 2]),
                };
                let joins = |slot: usize, cross_side: usize| {
                    let neighbor = if side == 0 || side == 2 { g.slots[fixed][slot] } else { g.slots[slot][fixed] };
                    let cross = new_cells[i][cross_side];
                    if cross.1 == cand.1 && cross.2 == cand.2 && neighbor.is_none_or(|j| outer(&new_cells[j][side]) <= 0.0) {
                        cross.0
                    } else {
                        0.0
                    }
                };
                let before = if start > 0 { earlier_border_half(joins(start - 1, cross[0])) } else { 0.0 };
                let after = if end < limit { later_border_half(joins(end, cross[1])) } else { 0.0 };
                edges.push(crate::tree::CollapsedEdge {
                    path: (c.row_path.0, c.row_path.1, c.idx), side: side as u8, width: w, join: (before, after), gap_boundary: None, style: cand.1, color: cand.2,
                });
            }
        }
    }
    // An empty row has no cell to paint the other half of the border.
    // Find contiguous vacant tracks once, including rows with no
    // originating cells only if no earlier cell spans them.
    let empty_row = |r: usize| row_ref(table, g.rows[r]).children.is_empty() && g.slots[r].iter().all(Option::is_none);
    let mut gaps = Vec::new();
    let mut r = 0;
    while r < nrows {
        if !empty_row(r) {
            r += 1;
            continue;
        }
        let start = r;
        while r < nrows && empty_row(r) {
            r += 1;
        }
        if gaps.is_empty() {
            gaps.resize(nrows, None);
        }
        gaps[start..r].fill(Some((g.rows[start], g.rows[r - 1])));
    }
    if !gaps.is_empty() {
        for (i, c) in g.cells.iter().enumerate() {
            let above = c.row.checked_sub(1).and_then(|r| gaps[r]).map(|(first, _)| first);
            let below = gaps.get(c.row + c.rowspan).copied().flatten().map(|(_, last)| last);
            for (side, boundary) in [(0, above), (2, below)] {
                let Some(RowPath(group, row)) = boundary else { continue };
                let cand = new_cells[i][side];
                let width = if side == 0 { earlier_border_half(cand.0) } else { later_border_half(cand.0) };
                if width > 0.0 && cand.1.is_visible() {
                    edges.push(crate::tree::CollapsedEdge {
                        path: (c.row_path.0, c.row_path.1, c.idx), side: side as u8,
                        width, join: (0.0, 0.0), gap_boundary: Some((group, row)), style: cand.1, color: cand.2,
                    });
                }
            }
        }
    }
    (segmented, edges)
}

/// A cell with no in-flow content (for `empty-cells: hide`).
pub(crate) fn cell_is_empty(cell: &LayoutBox) -> bool {
    use crate::tree::InlineItem;
    cell.children.iter().all(|c| !c.is_in_flow())
        && cell.items.iter().all(|it| match it {
            InlineItem::Text { text, .. } => text.chars().all(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0c')),
            InlineItem::Open { .. } | InlineItem::Close | InlineItem::Float(_) | InlineItem::Absolute(_) => true,
            _ => false,
        })
}

fn hidden_cell_style(s: &ComputedStyle) -> ComputedStyle {
    let mut s = s.clone();
    s.background_color = Color::TRANSPARENT;
    s.background_layers.clear();
    s.background_image = None;
    s.border_color = Edges::all(Color::TRANSPARENT);
    s.box_shadow.clear();
    s
}

/// Translate the contents of a box without moving the box itself.
/// Move the contents of a box that was laid out to where they go in it: its
/// layout is still good for the next time, without this move.
pub(crate) fn shift_contents(b: &mut LayoutBox, dx: f32, dy: f32) {
    translate_contents(b, dx, dy);
    if let Some(c) = &mut b.layout_cache {
        c.shift.0 += dx;
        c.shift.1 += dy;
    }
}

pub(crate) fn translate_contents(b: &mut LayoutBox, dx: f32, dy: f32) {
    // The contents move relative to the box.
    b.contents_fp.set(None);
    for line in &mut b.lines {
        line.rect = line.rect.translate(dx, dy);
        line.baseline += dy;
        for f in &mut line.fragments {
            f.rect = f.rect.translate(dx, dy);
            f.baseline += dy;
        }
    }
    if let Some(m) = &mut b.marker {
        m.x += dx;
        m.baseline += dy;
    }
    b.move_empty_inlines(|_| (dx, dy));
    if let Some(r) = &mut b.col_rules {
        for r in r.iter_mut() {
            *r = r.translate(dx, dy);
        }
    }
    let inside = b.style.establishes_fixed_containing_block();
    for c in &mut b.children {
        c.translate_with_parent(dx, dy, inside);
    }
}

/// The vertical alignment of a table cell's content: a non-`normal`
/// `align-content` replaces `vertical-align` (CSS Align §5.4).
fn cell_vertical_align(s: &ComputedStyle) -> VerticalAlign {
    use rabbithole_style::{AlignFlags, ContentDistribution as CD};
    if s.align_content == CD::Stretch && (s.align_content_flags.has(AlignFlags::NORMAL) || !s.align_content_flags.has(AlignFlags::BASELINE)) {
        return s.vertical_align;
    }
    if s.align_content_flags.has(AlignFlags::BASELINE) {
        return if s.align_content_flags.has(AlignFlags::LAST) { VerticalAlign::Bottom } else { VerticalAlign::Baseline };
    }
    match s.align_content {
        CD::FlexStart | CD::SpaceBetween => VerticalAlign::Top,
        CD::Center | CD::SpaceAround | CD::SpaceEvenly => VerticalAlign::Middle,
        CD::FlexEnd => VerticalAlign::Bottom,
        _ => s.vertical_align,
    }
}
