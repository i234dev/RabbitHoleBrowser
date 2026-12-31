//! Rows of a table with every column in its place. A cell that spans rows or
//! columns stands in each of them, so what is under a heading can be told
//! from the position alone.

use std::collections::HashMap;

use rabbithole_engine::dom::{Document, NodeId};
use rabbithole_engine::style::Visibility;
use rabbithole_engine::Page;

/// Columns of one row looked at: attributes can ask for any number.
const MAX_COLUMNS: usize = 200;

/// What a row has in one column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Cell(NodeId),
    /// A cell of a row above that goes on through this one.
    Above(NodeId),
    /// The cell to the left goes on through this column.
    Left,
    /// No cell: only between others.
    Empty,
}

/// Mark before the text of a cell that comes from a row above.
pub const ABOVE: &str = "↑";
/// Mark of a column that belongs to the cell to its left.
pub const LEFT: &str = "←";

fn span(doc: &Document, cell: NodeId, name: &str) -> usize {
    doc.attr(cell, name).and_then(|v| v.trim().parse().ok()).unwrap_or(1)
}

/// The `tr` elements below `root` in document order, those of nested tables
/// too, each with its columns. Spans end with their row group (HTML, forming
/// a table).
pub fn rows(doc: &Document, root: NodeId) -> Vec<(NodeId, Vec<Slot>)> {
    // Per row group: what is still open in each column (cell, rows left, first column).
    let mut open: HashMap<Option<NodeId>, Vec<Option<(NodeId, usize, bool)>>> = HashMap::new();
    let mut out = Vec::new();
    for row in doc.descendants(root).filter(|&r| doc.is_element(r, "tr")) {
        let group = open.entry(doc.parent(row)).or_default();
        let mut slots = Vec::new();
        let mut cells = doc.child_elements(row).filter(|&c| matches!(doc.tag(c), Some("td" | "th")));
        while slots.len() < MAX_COLUMNS {
            let at = slots.len();
            if let Some(Some((cell, left, first))) = group.get_mut(at) {
                slots.push(if *first { Slot::Above(*cell) } else { Slot::Left });
                *left -= 1;
                if *left == 0 { group[at] = None; }
                continue;
            }
            let Some(cell) = cells.next() else {
                if group.iter().skip(at).any(Option::is_some) { slots.push(Slot::Empty); continue; }
                break;
            };
            let down = match span(doc, cell, "rowspan") { 0 => usize::MAX, n => n };
            for i in 0..span(doc, cell, "colspan").clamp(1, MAX_COLUMNS - at) {
                slots.push(if i == 0 { Slot::Cell(cell) } else { Slot::Left });
                if group.len() <= at + i { group.resize(at + i + 1, None); }
                if down > 1 { group[at + i] = Some((cell, down - 1, i == 0)); }
            }
        }
        out.push((row, slots));
    }
    out
}

/// Characters of a cell up to which a table can be one of data.
pub const CELL_CHARS: usize = 240;

/// The rows of a table that holds data. One that lays the page out (another
/// table inside, one column, long texts in its cells) is `None`.
pub fn of_data(page: &Page, table: NodeId) -> Option<Vec<(NodeId, Vec<Slot>)>> {
    let doc = &page.doc;
    if matches!(doc.attr(table, "role"), Some("presentation" | "none")) || doc.descendants(table).skip(1).any(|n| doc.is_element(n, "table")) { return None; }
    let rows = rows(doc, table);
    let wide = rows.iter().filter(|(_, slots)| slots.len() > 1).count();
    let long = |slot: &Slot| matches!(*slot, Slot::Cell(cell) if doc.text_content(cell).split_whitespace().map(|w| w.chars().count() + 1).sum::<usize>() > CELL_CHARS + 1);
    (wide > 1 && !rows.iter().flat_map(|(_, slots)| slots).any(long)).then_some(rows)
}

/// The text of a cell, with the mark of what nobody sees.
pub fn cell_text(page: &Page, cell: NodeId) -> String {
    if page.styles.get(cell).is_none_or(|s| s.visibility != Visibility::Visible) { return String::new(); }
    let text = crate::ax::content_text(page, cell);
    let unseen = std::iter::successors(Some(cell), |&n| page.doc.parent(n)).take_while(|&n| !page.doc.is_element(n, "table"))
        .any(|n| page.styles.get(n).is_some_and(|s| s.opacity < crate::ax::MIN_OPACITY));
    if unseen && !text.is_empty() { format!("({}) {text}", crate::ax::UNSEEN) } else { text }
}
