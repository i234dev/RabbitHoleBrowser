//! Where the lines of a `<textarea>` lie: its caret, its selection, the
//! position of a press, and the keys that move by lines. Offsets are bytes of
//! the control's value; coordinates are the document's.

use crate::select::{index_at, x_at, TextRun};
use crate::Page;
use rabbithole_dom::NodeId;
use rabbithole_gfx::{FontContext, Rect};
use rabbithole_layout::selection::direction_mark;
use rabbithole_layout::LayoutBox;

struct Line {
    rect: Rect,
    /// The bytes on the line, without the newline that ends it.
    start: usize,
    end: usize,
    /// Its text, each piece with the offset it begins at.
    runs: Vec<(TextRun, usize)>,
}

fn collect(b: &LayoutBox, out: &mut Vec<(Rect, Vec<TextRun>)>) {
    // (An empty line may hold a zero width space.)
    out.extend(b.lines.iter().map(|line| (line.rect, crate::select::line_runs(line).filter(|run| &*run.text != "\u{200B}").collect())));
    for child in &b.children {
        collect(child, out);
    }
}

/// The offset behind the newline `rest` begins with, after the spaces that
/// ended the line and were not kept on it.
fn after_newline(rest: &str) -> Option<usize> {
    let tail = rest.trim_start_matches([' ', '\t']);
    tail.starts_with('\n').then(|| rest.len() - tail.len() + 1)
}

impl Page {
    fn textarea_lines(&self, control: NodeId) -> Vec<Line> {
        let Some(area) = self.layout.box_of(&self.doc, control) else { return Vec::new() };
        let mut boxes = Vec::new();
        collect(area, &mut boxes);
        let value = self.control_text(control);
        if value.is_empty() {
            // (The text there is the placeholder's.)
            boxes.truncate(1);
            return boxes.into_iter().map(|(rect, _)| Line { rect, start: 0, end: 0, runs: Vec::new() }).collect();
        }
        let mut lines: Vec<Line> = Vec::with_capacity(boxes.len() + 1);
        let mut at = 0;
        for (rect, texts) in boxes {
            if !lines.is_empty() {
                at += after_newline(&value[at..]).unwrap_or(0);
            }
            let mut line = Line { rect, start: at, end: at, runs: Vec::with_capacity(texts.len()) };
            for run in texts {
                // What lies between is white space the line did not keep.
                let shown = &run.text[direction_mark(&run.text)..];
                let start = value[at..].find(shown).map_or(at, |skipped| at + skipped);
                if line.runs.is_empty() {
                    line.start = start;
                }
                at = (start + shown.len()).min(value.len());
                while !value.is_char_boundary(at) {
                    at -= 1;
                }
                line.end = at;
                line.runs.push((run, start));
            }
            lines.push(line);
        }
        // A newline at the end of the text has a line behind it, without a box.
        while let (Some(next), Some(last)) = (after_newline(&value[at..]), lines.last()) {
            at += next;
            let rect = Rect { y: last.rect.bottom(), ..last.rect };
            lines.push(Line { rect, start: at, end: at, runs: Vec::new() });
        }
        lines
    }

    /// The caret before byte `at` of the value, as tall as its line.
    pub fn textarea_caret(&self, fonts: &FontContext, control: NodeId, at: usize) -> Option<Rect> {
        let lines = self.textarea_lines(control);
        let line = lines.iter().rev().find(|l| l.start <= at).or(lines.first())?;
        Some(Rect::new(line.x_of(fonts, at), line.rect.y, 0.0, line.rect.h))
    }

    /// The boxes of the bytes from `start` to `end`, one for each line.
    pub fn textarea_selection(&self, fonts: &FontContext, control: NodeId, start: usize, end: usize) -> Vec<Rect> {
        self.textarea_lines(control).iter().filter(|l| l.start < end && l.end >= start).flat_map(|l| {
            // Text of both directions is chosen in pieces.
            if l.runs.iter().any(|(run, _)| direction_mark(&run.text) > 0) {
                return l.runs.iter().filter_map(|(run, at)| {
                    let mark = direction_mark(&run.text);
                    let (a, b) = (start.max(*at), end.min(at + run.text.len() - mark));
                    if a >= b { return None; }
                    let (x0, x1) = (x_at(fonts, run, a - at + mark), x_at(fonts, run, b - at + mark));
                    Some(Rect::new(run.rect.x + x0.min(x1), l.rect.y, (x1 - x0).abs(), l.rect.h))
                }).collect::<Vec<_>>();
            }
            let (x0, x1) = (l.x_of(fonts, start.max(l.start)), l.x_of(fonts, end.min(l.end)));
            // A chosen newline shows as a little more of the line.
            let newline = if end > l.end { l.rect.h / 4.0 } else { 0.0 };
            let width = x1 - x0 + newline;
            (width > 0.0).then(|| Rect::new(x0, l.rect.y, width, l.rect.h)).into_iter().collect()
        }).collect()
    }

    /// From where to where the bytes from `start` to `end` of a control of
    /// one line go, in pieces, from the left edge of the control.
    pub fn control_spans(&self, fonts: &FontContext, control: NodeId, start: usize, end: usize) -> Vec<(f32, f32)> {
        let secret = self.control_kind(control) == crate::ControlKind::Password;
        let both_ways = !secret && self.textarea_lines(control).iter().flat_map(|l| &l.runs).any(|(run, _)| direction_mark(&run.text) > 0);
        if both_ways {
            let left = self.rect_of(control).map_or(0.0, |r| r.x);
            return self.textarea_selection(fonts, control, start, end).into_iter().map(|r| (r.x - left, r.right() - left)).collect();
        }
        let (Some(x0), Some(x1)) = (self.caret_x(fonts, control, start), self.caret_x(fonts, control, end)) else { return Vec::new() };
        vec![(x0.min(x1), x0.max(x1))]
    }

    /// The offset in the value nearest to a point.
    pub fn textarea_index_at(&self, fonts: &FontContext, control: NodeId, x: f32, y: f32) -> usize {
        let lines = self.textarea_lines(control);
        let away = |l: &Line| (l.rect.y - y).max(y - l.rect.bottom()).max(0.0);
        lines.iter().min_by(|a, b| away(a).total_cmp(&away(b))).map_or(0, |l| l.index_of(fonts, x))
    }

    /// Where the caret at `at` goes with Up (-1) or Down (1): the same place
    /// on the next line, or the end of the text when there is none.
    pub fn textarea_line_step(&self, fonts: &FontContext, control: NodeId, at: usize, step: isize) -> usize {
        self.textarea_row(fonts, control, at, step, None, 0.0).0
    }

    /// The same for a caret that keeps to `column` (where it is now, without
    /// one), over as many lines as fit in `height`, and one at least. The
    /// column comes back with the place.
    pub(crate) fn textarea_row(&self, fonts: &FontContext, control: NodeId, at: usize, step: isize, column: Option<f32>, height: f32) -> (usize, f32) {
        let lines = self.textarea_lines(control);
        let Some(here) = lines.iter().rposition(|l| l.start <= at) else { return (0, column.unwrap_or(0.0)) };
        let x = column.unwrap_or_else(|| lines[here].x_of(fonts, at));
        let mut found = None;
        let mut next = here;
        while let Some(n) = next.checked_add_signed(step).filter(|&n| n < lines.len()) {
            if found.is_some() && (lines[n].rect.y - lines[here].rect.y).abs() > height { break; }
            (found, next) = (Some(n), n);
        }
        let to = match found {
            Some(n) => lines[n].index_of(fonts, x),
            None if step < 0 => 0,
            None => self.control_text(control).len(),
        };
        (to, x)
    }

    /// The start and the end of the line the caret at `at` is on.
    pub fn textarea_line_ends(&self, control: NodeId, at: usize) -> (usize, usize) {
        self.textarea_lines(control).iter().rev().find(|l| l.start <= at).map_or((0, 0), |l| (l.start, l.end))
    }
}

impl Line {
    fn x_of(&self, fonts: &FontContext, at: usize) -> f32 {
        self.runs.iter().rev().find(|(_, start)| *start <= at).or(self.runs.first())
            .map_or(self.rect.x, |(run, start)| run.rect.x + x_at(fonts, run, at.saturating_sub(*start) + direction_mark(&run.text)))
    }

    fn index_of(&self, fonts: &FontContext, x: f32) -> usize {
        let away = |r: &Rect| (r.x - x).max(x - r.right()).max(0.0);
        self.runs.iter().min_by(|a, b| away(&a.0.rect).total_cmp(&away(&b.0.rect)))
            .map_or(self.start, |(run, start)| start + index_at(fonts, run, x - run.rect.x).saturating_sub(direction_mark(&run.text)))
    }
}
