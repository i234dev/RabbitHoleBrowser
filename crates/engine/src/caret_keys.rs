//! The keys that move the caret, in the text controls and the editable
//! elements of any document: by letter, word, line, page and paragraph, to
//! the ends of a line and of the text, and with Shift to select. Reached
//! after an uncanceled `keydown`; a key that cannot move the caret up or down
//! is left to scroll the page.

use crate::keyscroll::{ScrollTarget, LINE_STEP};
use crate::scripting::ScriptOutcome;
use crate::select::{run_of, x_at, TextRun};
use crate::{ControlKind, Engine, Modifiers, Page};
use rabbithole_dom::{BoundaryPoint, ControlDirection, Document, NodeId};
use rabbithole_gfx::Rect;
use rabbithole_layout::selection::{align_fragments, caret_places, letter_after, letter_before, runs_leftwards};
use rabbithole_layout::tree::{text_src, Fragment};
use rabbithole_layout::{FragmentKind, LayoutBox};
use rabbithole_script::EventInit;
use rabbithole_style::{Direction, Display};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// How far a key takes the caret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    Letter,
    Word,
    /// To the left or the right end of the line.
    Side,
    /// To where the line begins or ends (Home, End).
    Edge,
    Row,
    Page,
    Paragraph,
    All,
}

/// What `key` does with the modifiers of the system (`mac`: of macOS), and
/// whether it goes right or down.
fn reach(key: &str, m: Modifiers, mac: bool) -> Option<(Reach, bool)> {
    let forward = matches!(key, "ArrowRight" | "ArrowDown" | "End" | "PageDown");
    let held = (m.ctrl, m.alt, m.meta);
    const NONE: (bool, bool, bool) = (false, false, false);
    const CTRL: (bool, bool, bool) = (true, false, false);
    const ALT: (bool, bool, bool) = (false, true, false);
    const META: (bool, bool, bool) = (false, false, true);
    let reach = match key {
        "ArrowLeft" | "ArrowRight" => match held {
            NONE => Reach::Letter,
            ALT if mac => Reach::Word,
            CTRL | META if mac => Reach::Side,
            CTRL => Reach::Word,
            _ => return None,
        },
        "ArrowUp" | "ArrowDown" => match held {
            NONE => Reach::Row,
            ALT if mac => Reach::Paragraph,
            META if mac => Reach::All,
            CTRL if !mac => Reach::Paragraph,
            _ => return None,
        },
        "Home" | "End" => match held {
            NONE => Reach::Edge,
            CTRL => Reach::All,
            META if mac => Reach::All,
            _ => return None,
        },
        "PageUp" | "PageDown" => match held {
            NONE => Reach::Page,
            ALT if mac => Reach::Page,
            _ => return None,
        },
        _ => return None,
    };
    Some((reach, forward))
}

/// Where a key left the caret, as long as it stays there.
#[derive(Debug, Clone)]
pub(crate) struct CaretPlace {
    /// (Of a control, the control and the offset in its text.)
    at: BoundaryPoint,
    /// The selection of the document it holds for.
    generation: u64,
    /// The column that Up and Down keep to.
    column: Option<f32>,
    /// `at` ends a line and begins the next: the caret is on the next.
    below: bool,
}

/// What lies between a place of the caret and the one before it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Crossed {
    /// The end of a block or of a forced line.
    Break,
    /// Nothing: the line is full.
    Wrap,
    Letter(char),
    /// A picture, a control or something not editable.
    Thing,
}

struct Line {
    rect: Rect,
    /// Its block runs from right to left.
    rtl: bool,
    /// It has text that runs from right to left.
    mixed: bool,
    empty: bool,
    /// The element whose box it is in.
    holder: Option<NodeId>,
    /// Its places, in the order of the text.
    stops: Vec<usize>,
}

/// How far across a place of the caret is: measured only when it is needed.
#[derive(Clone, Copy)]
enum Across {
    At(f32),
    /// Before this byte of a run of text.
    In(usize, usize),
}

impl Across {
    fn x(self, page: &Page, runs: &[TextRun]) -> f32 {
        match self {
            Across::At(x) => x,
            Across::In(run, byte) => runs[run].rect.x + x_at(&page.fonts, &runs[run], byte),
        }
    }
}

struct Stop {
    at: BoundaryPoint,
    /// Another name of the same place.
    also: Option<BoundaryPoint>,
    line: usize,
    across: Across,
    y: f32,
    h: f32,
    crossed: Crossed,
}

/// The places of the caret in an editable element, in the order of the text.
struct CaretMap {
    runs: Vec<TextRun>,
    lines: Vec<Line>,
    stops: Vec<Stop>,
}

/// The lines on the page, before the text is read.
struct Shown<'a> {
    lines: Vec<Line>,
    texts: HashMap<NodeId, Vec<(usize, &'a Fragment)>>,
    things: HashMap<NodeId, (usize, Rect)>,
    /// Lines and pieces of them looked at.
    looked: usize,
}

impl<'a> Shown<'a> {
    fn read(&mut self, b: &'a LayoutBox, holder: Option<NodeId>, generated: bool, wanted: &dyn Fn(NodeId) -> bool) {
        let holder = b.node.or(holder);
        let generated = generated || b.pseudo.is_some();
        for line in &b.lines {
            let id = self.lines.len();
            self.looked += 1 + line.fragments.len();
            let (mut empty, mut mixed, mut used) = (true, false, false);
            for f in &line.fragments {
                match &f.kind {
                    FragmentKind::Text { text, src, .. } => {
                        mixed |= runs_leftwards(text);
                        let Some(node) = text_src(*src) else { continue };
                        empty = false;
                        if wanted(node) {
                            used = true;
                            self.texts.entry(node).or_default().push((id, f));
                        }
                    }
                    FragmentKind::Box(i) => {
                        empty = false;
                        if let Some(node) = b.children.get(*i).and_then(|c| c.node).or(f.node).filter(|&n| wanted(n)) {
                            used = true;
                            self.things.insert(node, (id, f.rect));
                        }
                    }
                    FragmentKind::InlineBox { .. } => {}
                }
            }
            empty &= !generated;
            if used || empty && holder.is_some_and(wanted) {
                self.lines.push(Line { rect: line.rect, rtl: b.style.direction == Direction::Rtl, mixed, empty, holder, stops: Vec::new() });
            }
        }
        for c in &b.children {
            self.read(c, holder, generated, wanted);
        }
    }
}

/// Reads the content of an editable element in order.
struct Reader<'a> {
    page: &'a Page,
    texts: HashMap<NodeId, Vec<(usize, &'a Fragment)>>,
    things: HashMap<NodeId, (usize, Rect)>,
    runs: Vec<TextRun>,
    lines: Vec<Line>,
    stops: Vec<Stop>,
    /// The line reached, of those laid out.
    line: Option<usize>,
    /// Nothing shows yet on the line.
    fresh: bool,
    /// The last place is beside what comes next, if on the same line.
    joined: bool,
    /// It is the edge of a thing: text after it says better where it is.
    edge: bool,
}

impl Reader<'_> {
    fn stop(&mut self, at: BoundaryPoint, line: usize, across: Across, (y, h): (f32, f32), crossed: Crossed) {
        self.lines[line].stops.push(self.stops.len());
        self.stops.push(Stop { at, also: None, line, across, y, h, crossed });
        self.edge = false;
    }

    /// The first place of something. Beside the last one it is the same.
    fn begin(&mut self, at: BoundaryPoint, line: usize, across: Across, tall: (f32, f32), text: bool) {
        if self.joined {
            if let Some(last) = self.stops.last_mut().filter(|last| last.line == line) {
                // Words of a line may lie apart, without the space between them; and where
                // the direction changes, one place of the text has two on the line.
                let spaced = text && last.at.node == at.node && last.at.offset < at.offset;
                let apart = (spaced || self.lines[line].mixed) && (last.across.x(self.page, &self.runs) - across.x(self.page, &self.runs)).abs() > 0.5;
                if apart {
                    self.stop(at, line, across, tall, if spaced { Crossed::Letter(' ') } else { Crossed::Wrap });
                    return;
                }
                if text && self.edge {
                    last.also = Some(std::mem::replace(&mut last.at, at));
                    (last.across, last.y, last.h) = (across, tall.0, tall.1);
                } else {
                    last.also = Some(at);
                }
                self.edge = false;
                return;
            }
        }
        let crossed = match self.stops.last() {
            Some(last) if self.joined => {
                let whole = last.at.node != at.node && at.offset == 0 && last.at.offset == self.page.doc.node_length(last.at.node);
                if last.at == at || whole { Crossed::Wrap } else { Crossed::Letter(' ') }
            }
            _ => Crossed::Break,
        };
        self.stop(at, line, across, tall, crossed);
    }

    /// The next line with nothing on it, in the block `node` is in.
    fn empty_line(&mut self, node: NodeId, at: BoundaryPoint) {
        let doc = &self.page.doc;
        let from = self.line.map_or(0, |l| l + 1);
        let found = (from..self.lines.len()).find(|&l| {
            let line = &self.lines[l];
            line.empty && line.holder.is_some_and(|h| h == node || doc.is_ancestor(h, node))
        });
        let Some(l) = found else { return };
        self.line = Some(l);
        let (rect, rtl) = (self.lines[l].rect, self.lines[l].rtl);
        self.stop(at, l, Across::At(if rtl { rect.right() } else { rect.x }), (rect.y, rect.h), Crossed::Break);
    }

    fn text(&mut self, node: NodeId) {
        let page = self.page;
        let Some(data) = page.doc.text(node) else { return };
        let kept = page.doc.flat_parent(node).and_then(|p| page.styles.get(p)).is_some_and(|s| s.white_space.preserves_newlines());
        let mut breaks = Vec::new();
        if kept {
            let mut at = 0;
            for c in data.chars() {
                if c == '\n' { breaks.push(at); }
                at += c.len_utf16();
            }
        }
        let mut breaks = breaks.into_iter().peekable();
        let found = self.texts.remove(&node).unwrap_or_default();
        let shown: Vec<&str> = found.iter().map(|(_, f)| match &f.kind { FragmentKind::Text { text, .. } => &**text, _ => "" }).collect();
        for ((line, f), offsets) in found.iter().zip(align_fragments(data, &shown)) {
            let Some(run) = run_of(f) else { continue };
            let (text, tall, n) = (run.text.clone(), (run.rect.y, run.rect.h), self.runs.len());
            self.runs.push(run);
            for (i, (byte, offset, crossed)) in caret_places(&text, &offsets).into_iter().enumerate() {
                let at = BoundaryPoint { node, offset: offset as usize };
                let across = Across::In(n, byte);
                if i > 0 {
                    self.stop(at, *line, across, tall, Crossed::Letter(crossed.unwrap_or(' ')));
                    continue;
                }
                while let Some(end) = breaks.next_if(|&b| b < at.offset) {
                    self.newline(node, end);
                }
                self.begin(at, *line, across, tall, true);
                self.line = Some(*line);
                (self.fresh, self.joined) = (false, true);
            }
        }
        for end in breaks {
            self.newline(node, end);
        }
    }

    /// A newline kept in the text `node`.
    fn newline(&mut self, node: NodeId, offset: usize) {
        if self.fresh {
            self.empty_line(node, BoundaryPoint { node, offset });
        }
        (self.fresh, self.joined) = (true, false);
    }

    /// Where a thing of the content is: its line and its two ends, in the order of the text.
    fn thing(&mut self, node: NodeId, parent: NodeId) -> Option<((usize, f32), (usize, f32), bool)> {
        let page = self.page;
        let rtl = page.styles.get(parent).is_some_and(|s| s.direction == Direction::Rtl);
        let ends = |r: Rect| if rtl { (r.right(), r.x) } else { (r.x, r.right()) };
        if let Some(&(line, rect)) = self.things.get(&node) {
            let (a, b) = ends(rect);
            return Some(((line, a), (line, b), true));
        }
        if page.styles.get(node).is_some_and(|s| s.display == Display::Inline) {
            // Text that is not editable, in the lines around it.
            let inside: Vec<(usize, Rect)> = page.doc.descendants(node).flat_map(|n| {
                self.texts.get(&n).into_iter().flatten().map(|(line, f)| (*line, f.rect)).chain(self.things.get(&n).copied())
            }).collect();
            let (first, last) = (inside.first()?.0, inside.last()?.0);
            let on = |line: usize| inside.iter().filter(|p| p.0 == line).map(|p| p.1).reduce(|a, b| a.union(&b));
            return Some(((first, ends(on(first)?).0), (last, ends(on(last)?).1), true));
        }
        let rect = page.layout_rect_of(node).filter(|r| r.h > 0.0)?;
        let line = self.lines.len();
        self.lines.push(Line { rect, rtl, mixed: false, empty: false, holder: Some(node), stops: Vec::new() });
        let (a, b) = ends(rect);
        Some(((line, a), (line, b), false))
    }

    fn edge_of(&mut self, at: BoundaryPoint, (line, x): (usize, f32), first: bool) {
        let rect = self.lines[line].rect;
        if first {
            self.begin(at, line, Across::At(x), (rect.y, rect.h), false);
        } else {
            self.stop(at, line, Across::At(x), (rect.y, rect.h), Crossed::Thing);
            self.edge = true;
        }
    }

    fn read(&mut self, host: NodeId) {
        enum Task {
            Enter(NodeId, NodeId, usize),
            /// The end of a block.
            Block,
            /// The end of an editable box in a line.
            After(BoundaryPoint, (usize, f32)),
        }
        let page = self.page;
        let doc = &page.doc;
        let inside = |tasks: &mut Vec<Task>, parent: NodeId| {
            let from = tasks.len();
            tasks.extend(doc.children(parent).enumerate().map(|(i, n)| Task::Enter(n, parent, i)));
            tasks[from..].reverse();
        };
        let mut tasks = Vec::new();
        inside(&mut tasks, host);
        while let Some(task) = tasks.pop() {
            let (node, parent, index) = match task {
                Task::Block => {
                    (self.fresh, self.joined) = (true, false);
                    continue;
                }
                Task::After(at, place) => {
                    self.edge_of(at, place, false);
                    self.line = Some(place.0);
                    (self.fresh, self.joined) = (false, true);
                    continue;
                }
                Task::Enter(node, parent, index) => (node, parent, index),
            };
            if doc.is_text(node) {
                self.text(node);
                continue;
            }
            let Some(style) = doc.element(node).and_then(|_| page.styles.get(node)).filter(|s| s.display != Display::None) else { continue };
            let (before, after) = (BoundaryPoint { node: parent, offset: index }, BoundaryPoint { node: parent, offset: index + 1 });
            if doc.is_element(node, "br") {
                if self.fresh { self.empty_line(parent, before); }
                (self.fresh, self.joined) = (true, false);
                continue;
            }
            if is_thing(doc, node) {
                let Some((first, last, in_line)) = self.thing(node, parent) else { continue };
                if !in_line { self.joined = false; }
                self.edge_of(before, first, true);
                self.edge_of(after, last, false);
                if in_line { self.line = Some(last.0); }
                (self.fresh, self.joined) = (!in_line, in_line);
                continue;
            }
            if style.display.is_atomic_inline() && self.things.contains_key(&node) {
                let Some((first, last, _)) = self.thing(node, parent) else { continue };
                self.edge_of(before, first, true);
                tasks.push(Task::After(after, last));
                (self.fresh, self.joined) = (true, false);
            } else if !matches!(style.display, Display::Inline | Display::Contents) {
                (self.fresh, self.joined) = (true, false);
                tasks.push(Task::Block);
            }
            inside(&mut tasks, node);
        }
    }
}

/// Is `node` one step for the caret, whatever is in it?
fn is_thing(doc: &Document, node: NodeId) -> bool {
    doc.attr(node, "contenteditable").is_some_and(|v| v.eq_ignore_ascii_case("false"))
        || matches!(doc.tag(node), Some("img" | "video" | "audio" | "canvas" | "svg" | "iframe" | "object" | "embed" | "input" | "textarea" | "select" | "button" | "meter" | "progress" | "hr"))
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl CaretMap {
    fn of(page: &Page, host: NodeId) -> CaretMap {
        // (An inline host is in the lines of another.)
        let around = page.layout.line_container(&page.doc, host).filter(|_| page.layout.box_of(&page.doc, host).is_none());
        CaretMap::read(page, &page.layout.root, host, around)
    }

    /// The places in the box of `node` alone, without a look at the rest of the page.
    fn within(page: &Page, node: NodeId) -> Option<CaretMap> {
        Some(CaretMap::read(page, page.layout.box_of(&page.doc, node)?, node, None))
    }

    fn read(page: &Page, from: &LayoutBox, host: NodeId, around: Option<NodeId>) -> CaretMap {
        let mut nodes: HashSet<NodeId> = page.doc.descendants(host).collect();
        nodes.insert(host);
        nodes.extend(around);
        let mut shown = Shown { lines: Vec::new(), texts: HashMap::new(), things: HashMap::new(), looked: 0 };
        shown.read(from, None, false, &|n| nodes.contains(&n));
        page.incr.caret_looks.set(page.incr.caret_looks.get() + shown.looked as u64);
        let mut reader = Reader {
            page, texts: shown.texts, things: shown.things, runs: Vec::new(), lines: shown.lines, stops: Vec::new(),
            line: None, fresh: true, joined: false, edge: false,
        };
        reader.read(host);
        CaretMap { runs: reader.runs, lines: reader.lines, stops: reader.stops }
    }

    fn x(&self, page: &Page, i: usize) -> f32 {
        self.stops[i].across.x(page, &self.runs)
    }

    fn named(&self, at: BoundaryPoint, below: bool) -> Option<usize> {
        let named = |s: &Stop| s.at == at || s.also == Some(at);
        let i = self.stops.iter().position(named)?;
        Some(if below && self.stops.get(i + 1).is_some_and(named) { i + 1 } else { i })
    }

    /// The place at `at`, or the next one.
    fn find(&self, doc: &Document, at: BoundaryPoint, below: bool) -> Option<usize> {
        if let Some(i) = self.named(at, below) { return Some(i); }
        let next = self.stops.partition_point(|s| doc.compare_points(s.at, at) == Ordering::Less);
        Some(next.min(self.stops.len().checked_sub(1)?))
    }

    /// Is the place `i` the end of the line above, too?
    fn below(&self, i: usize) -> bool {
        i > 0 && self.stops[i - 1].at == self.stops[i].at
    }

    fn neighbour(&self, i: usize, forward: bool) -> Option<usize> {
        // (One place of the text may have two on the page, also with a name in each of two nodes.)
        let again = |s: usize| self.stops.get(s).is_some_and(|s| s.crossed == Crossed::Wrap);
        if !forward {
            let mut first = i;
            while again(first) { first = first.checked_sub(1)?; }
            return first.checked_sub(1);
        }
        let mut to = i + 1;
        while again(to) { to += 1; }
        self.stops.get(to)?;
        // (At the start of the line below, not at the end of the full one.)
        while again(to + 1) { to += 1; }
        Some(to)
    }

    /// One letter to the left or the right of what is seen.
    fn sideways(&self, page: &Page, i: usize, right: bool) -> Option<usize> {
        let line = &self.lines[self.stops[i].line];
        if !line.rtl && !line.mixed {
            return self.neighbour(i, right);
        }
        let x = self.x(page, i);
        let away = |s: usize| if right { self.x(page, s) - x } else { x - self.x(page, s) };
        let near = line.stops.iter().copied().filter(|&s| away(s) > 0.5)
            .min_by(|&a, &b| away(a).total_cmp(&away(b)).then(a.abs_diff(i).cmp(&b.abs_diff(i))));
        if near.is_some() { return near; }
        let forward = right != line.rtl;
        let to = if forward { line.stops.last()? + 1 } else { line.stops.first()?.checked_sub(1)? };
        let next = &self.lines[self.stops.get(to)?.line];
        if !next.rtl && !next.mixed { return Some(to); }
        next.stops.iter().copied().min_by(|&a, &b| {
            let order = self.x(page, a).total_cmp(&self.x(page, b));
            if right { order } else { order.reverse() }
        })
    }

    fn word(&self, i: usize, forward: bool) -> usize {
        let mut at = i;
        let mut in_word = false;
        loop {
            let crossed = if forward {
                let Some(s) = self.stops.get(at + 1) else { break };
                s.crossed
            } else {
                if at == 0 { break; }
                self.stops[at].crossed
            };
            let next = if forward { at + 1 } else { at - 1 };
            match crossed {
                Crossed::Letter(c) if is_word(c) => in_word = true,
                Crossed::Wrap => {}
                Crossed::Thing if !in_word => return next,
                _ if in_word => break,
                _ => {}
            }
            at = next;
        }
        at
    }

    fn paragraph(&self, i: usize, forward: bool) -> Option<usize> {
        let starts = |s: usize| s == 0 || self.stops[s].crossed == Crossed::Break;
        if forward {
            (i + 1..self.stops.len()).find(|&s| s + 1 == self.stops.len() || starts(s + 1))
        } else {
            (0..i).rev().find(|&s| starts(s))
        }
    }

    /// The place at `column` of the line above or below, and as many more
    /// lines as fit in `height`.
    fn row(&self, page: &Page, i: usize, down: bool, column: f32, height: f32) -> Option<usize> {
        let top = self.lines[self.stops[i].line].rect.y;
        let mut line = self.stops[i].line;
        let mut found = None;
        while let Some(next) = self.next_line(page, line, down, column) {
            if found.is_some() && (self.lines[next].rect.y - top).abs() > height { break; }
            (line, found) = (next, Some(next));
        }
        self.lines[found?].stops.iter().copied().min_by(|&a, &b| (self.x(page, a) - column).abs().total_cmp(&(self.x(page, b) - column).abs()))
    }

    /// Are two lines in boxes that lie side by side, as the cells of a row?
    fn beside(&self, page: &Page, a: usize, b: usize) -> bool {
        let doc = &page.doc;
        let up = |line: usize| std::iter::successors(self.lines[line].holder, |&n| doc.flat_parent(n));
        if self.lines[a].holder == self.lines[b].holder { return false; }
        let own: Vec<NodeId> = up(a).collect();
        // The box of each just below the innermost that holds both.
        let mut theirs = None;
        for n in up(b) {
            let Some(at) = own.iter().position(|&o| o == n) else {
                theirs = Some(n);
                continue;
            };
            let mine = at.checked_sub(1).and_then(|at| page.layout_rect_of(own[at]));
            let (Some(a), Some(b)) = (mine, theirs.and_then(|n| page.layout_rect_of(n))) else { return false };
            return a.y + 1.0 < b.bottom() && b.y + 1.0 < a.bottom() && (a.right() < b.x + 1.0 || b.right() < a.x + 1.0);
        }
        false
    }

    /// The line below (or above) `line`: the nearest one from top to bottom,
    /// or what is nearer to `column` beside that. What lies beside `line`
    /// itself, as the rest of the next cell, is not below it.
    fn next_line(&self, page: &Page, line: usize, down: bool, column: f32) -> Option<usize> {
        let here = self.lines[line].rect;
        let middle = |r: Rect| r.y + r.h / 2.0;
        let mut found: Vec<(usize, Rect)> = self.lines.iter().enumerate()
            .filter(|(n, l)| *n != line && !l.stops.is_empty() && if down { middle(l.rect) > here.bottom() } else { middle(l.rect) < here.y })
            .map(|(n, l)| (n, l.rect)).collect();
        found.sort_by(|a, b| if down { a.1.y.total_cmp(&b.1.y) } else { b.1.bottom().total_cmp(&a.1.bottom()) });
        let first = found.iter().position(|&(n, _)| !self.beside(page, line, n))?;
        // (Where two cells touch the column is in both: that of `line` counts.)
        let away = |r: Rect| ((r.x - column).max(column - r.right()).max(0.0), r.x >= here.right() || r.right() <= here.x);
        // Nothing beyond the outermost box of a line that `line` is not in can be beside it.
        let doc = &page.doc;
        let own: HashSet<NodeId> = std::iter::successors(self.lines[line].holder, |&n| doc.flat_parent(n)).collect();
        let around = |(n, r): (usize, Rect)| std::iter::successors(self.lines[n].holder, |&n| doc.flat_parent(n))
            .take_while(|n| !own.contains(n)).last().and_then(|n| page.layout_rect_of(n)).map_or(r, |b| b.union(&r));
        let mut best = found[first];
        let mut bounds = around(best);
        for &(n, r) in &found[first + 1..] {
            let beyond = if down { r.y >= bounds.bottom() } else { r.bottom() <= bounds.y };
            if beyond || away(best.1) == (0.0, false) { break; }
            let level = middle(r) > best.1.y && middle(r) < best.1.bottom();
            if away(r) < away(best.1) && (level || self.beside(page, best.0, n)) && !self.beside(page, line, n) {
                best = (n, r);
                bounds = around(best);
            }
        }
        Some(best.0)
    }

    /// Where the line of the place `i` begins or ends.
    fn line_end(&self, i: usize, end: bool) -> usize {
        let stops = &self.lines[self.stops[i].line].stops;
        (if end { stops.last() } else { stops.first() }).copied().unwrap_or(i)
    }

    /// Where a key takes the caret from the place `i`, and the column it keeps to.
    fn moved(&self, page: &Page, i: usize, reach: Reach, forward: bool, extend: bool, column: Option<f32>, height: f32) -> (usize, Option<f32>) {
        let rtl = self.lines[self.stops[i].line].rtl;
        let column = column.unwrap_or_else(|| if matches!(reach, Reach::Row | Reach::Page) { self.x(page, i) } else { 0.0 });
        let to = match reach {
            // Selecting follows the text, moving what is seen.
            Reach::Letter if extend => self.neighbour(i, forward != rtl).unwrap_or(i),
            Reach::Letter => self.sideways(page, i, forward).unwrap_or(i),
            Reach::Word => self.word(i, forward != rtl),
            Reach::Side => self.line_end(i, forward != rtl),
            Reach::Edge => self.line_end(i, forward),
            Reach::Row | Reach::Page => {
                let height = if reach == Reach::Page { height } else { 0.0 };
                return (self.row(page, i, forward, column, height).unwrap_or_else(|| self.line_end(i, forward)), Some(column));
            }
            Reach::Paragraph => self.paragraph(i, forward).unwrap_or(i),
            Reach::All => if forward { self.stops.len() - 1 } else { 0 },
        };
        (to, None)
    }
}

/// The start of the word before byte `at` of the text of a control, and its spaces.
pub fn word_before(text: &str, at: usize) -> usize {
    let word = text[..at].trim_end();
    word.char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8())
}

/// The end of the word at byte `at` of the text of a control, and of the spaces behind it.
pub fn word_after(text: &str, at: usize) -> usize {
    let rest = text[at..].trim_start_matches(|c: char| !c.is_whitespace());
    text.len() - rest.trim_start().len()
}

impl Page {
    /// Did a key leave the caret at `at` on the lower of its two lines?
    pub(crate) fn caret_is_below(&self, at: BoundaryPoint) -> bool {
        self.caret_place(at).is_some_and(|p| p.below)
    }

    fn caret_place(&self, at: BoundaryPoint) -> Option<&CaretPlace> {
        self.pointer.caret_place.as_ref().filter(|p| p.at == at && p.generation == self.doc.selection_generation())
    }

    /// The caret at a point that is not beside a letter: at a picture, on an
    /// empty line, or between blocks. It is looked for in the block it is in
    /// first, so that the rest of a long text costs nothing.
    pub(crate) fn stop_box(&self, at: BoundaryPoint) -> Option<Rect> {
        let doc = &self.doc;
        let place = |map: &CaretMap, i: usize| Rect::new(map.x(self, i), map.stops[i].y, 1.0, map.stops[i].h);
        let boxed = |n: NodeId| self.layout.box_of(doc, n).is_some();
        let container = |n: NodeId| if boxed(n) { Some(n) } else { self.layout.line_container(doc, n) };
        if let Some(text) = doc.text(at.node) {
            let kept = doc.flat_parent(at.node).and_then(|p| self.styles.get(p)).is_some_and(|s| s.white_space.preserves_newlines());
            if !kept || !text.contains('\n') { return None; }
            let map = CaretMap::within(self, container(at.node)?)?;
            return map.named(at, false).map(|i| place(&map, i));
        }
        // Before a block: at the start of the first block in it.
        let block = |n: NodeId| boxed(n) && !is_thing(doc, n) && self.styles.get(n).is_some_and(|s| s.display.is_block_level());
        // Behind the last one: at the end of the last block in that.
        let shows = |c: &NodeId| doc.text(*c).map_or_else(|| doc.element(*c).is_some(), |t| !t.trim().is_empty());
        let after = doc.children(at.node).skip(at.offset).find(shows);
        let behind = after.is_none();
        let beside = if behind { doc.children(at.node).take(at.offset).filter(shows).last() } else { after };
        let mut next = beside.filter(|&n| block(n));
        while let Some(n) = next {
            let inner = if behind { doc.children(n).filter(shows).last() } else { doc.children(n).find(shows) };
            next = inner.filter(|&c| block(c));
            if next.is_none() {
                let map = CaretMap::within(self, n)?;
                if let Some(last) = map.stops.len().checked_sub(1) { return Some(place(&map, if behind { last } else { 0 })); }
            }
        }
        if let Some(map) = container(at.node).and_then(|n| CaretMap::within(self, n)) {
            if let Some(i) = map.named(at, false) { return Some(place(&map, i)); }
        }
        let map = CaretMap::of(self, doc.editing_host(at.node)?);
        map.find(doc, at, false).map(|i| place(&map, i))
    }

    /// How far Page Up and Page Down go: what shows of the nearest box that
    /// scrolls, less a line.
    fn caret_page(&self, node: NodeId) -> f32 {
        let mut cur = Some(node);
        let mut height = self.viewport.height;
        while let Some(n) = cur {
            if self.doc.is_element(n, "html") || self.doc.is_element(n, "body") { break; }
            if let Some((b, port, axes)) = self.layout.scrollport(&self.doc, n) {
                if axes.pair(b.user_scroll_axes()).1 {
                    height = height.min(port.h);
                    break;
                }
            }
            cur = self.doc.flat_parent(n);
        }
        (height - LINE_STEP).max(0.0)
    }
}

impl Engine {
    /// Move the caret of the field that has the keyboard, after an uncanceled
    /// keydown. `None`: the key is not one of the caret, or cannot move it up
    /// or down any more, and the page may scroll.
    pub fn caret_key_default(&self, page: &mut Page, key: &str, mods: Modifiers) -> Option<ScriptOutcome> {
        self.caret_key_of(page, key, mods, cfg!(target_os = "macos"))
    }

    /// The same with the modifiers of macOS or of the other systems.
    #[doc(hidden)]
    pub fn caret_key_of(&self, page: &mut Page, key: &str, mods: Modifiers, mac: bool) -> Option<ScriptOutcome> {
        let (reach, forward) = reach(key, mods, mac)?;
        let field = page.ime_field()?;
        self.flush_display_list(page);
        if page.is_control(field) {
            self.control_caret_key(page, field, reach, forward, mods.shift)
        } else {
            self.host_caret_key(page, field, reach, forward, mods.shift)
        }
    }

    /// What a key does that leaves the caret where it is.
    fn caret_stays(reach: Reach, extend: bool) -> Option<ScriptOutcome> {
        (extend || !matches!(reach, Reach::Row | Reach::Page)).then(ScriptOutcome::default)
    }

    fn host_caret_key(&self, page: &mut Page, host: NodeId, reach: Reach, forward: bool, extend: bool) -> Option<ScriptOutcome> {
        let selection = page.doc.selection()?;
        let focus = selection.focus();
        if page.doc.editing_host(focus.node) != Some(host) { return None; }
        let map = CaretMap::of(page, host);
        let known = page.caret_place(focus);
        let (below, column) = known.map_or((false, None), |p| (p.below, p.column));
        let here = map.find(&page.doc, focus, below);
        let Some(here) = here else { return Self::caret_stays(reach, extend) };
        let chosen = !selection.is_collapsed() && !extend;
        let (to, column) = if chosen {
            // From the end of the selection the key points at.
            let rtl = map.lines[map.stops[here].line].rtl;
            let ahead = if matches!(reach, Reach::Letter | Reach::Word | Reach::Side) { forward != rtl } else { forward };
            let from = map.find(&page.doc, if ahead { selection.end } else { selection.start }, false)?;
            if reach == Reach::Letter { (from, None) } else { map.moved(page, from, reach, forward, false, None, page.caret_page(host)) }
        } else {
            map.moved(page, here, reach, forward, extend, column, page.caret_page(host))
        };
        if to == here && !chosen { return Self::caret_stays(reach, extend); }
        let (at, below) = (map.stops[to].at, map.below(to));
        let mut out = ScriptOutcome { relayout: true, ..Default::default() };
        self.change_document_selection(page, &mut out, |doc| if extend { doc.extend_selection(at) } else { doc.set_selection(at, at) });
        // (The page has heard of it, and may have moved it on.)
        if page.doc.selection().is_some_and(|s| s.focus() == at) {
            page.pointer.caret_place = Some(CaretPlace { at, generation: page.doc.selection_generation(), column, below });
            self.reveal_caret(page, &mut out);
        }
        Some(out)
    }

    fn control_caret_key(&self, page: &mut Page, node: NodeId, reach: Reach, forward: bool, extend: bool) -> Option<ScriptOutcome> {
        use crate::ime::{byte_at, units};
        let area = page.control_kind(node) == ControlKind::TextArea;
        // (Up and Down step a number.)
        if reach == Reach::Row && !area && page.doc.attr(node, "type").is_some_and(|t| t.eq_ignore_ascii_case("number")) { return None; }
        if reach == Reach::Page && !area { return Self::caret_stays(reach, extend); }
        // (The keys that go to a side go with a field that runs to the left.)
        let sides = matches!(reach, Reach::Letter | Reach::Word | Reach::Side);
        let forward = forward != (sides && page.styles.get(node).is_some_and(|s| s.direction == Direction::Rtl));
        let text = page.control_text(node);
        let old = page.doc.control_selection(node);
        let (start, end) = (byte_at(&text, old.start), byte_at(&text, old.end));
        let (anchor, focus) = if old.direction == ControlDirection::Backward { (end, start) } else { (start, end) };
        let chosen = start != end && !extend;
        let from = if !chosen { focus } else if forward { end } else { start };
        let known = page.caret_place(BoundaryPoint { node, offset: units(&text[..from]) }).filter(|_| !chosen).and_then(|p| p.column);
        let mut column = None;
        let edge = if forward { text.len() } else { 0 };
        let to = match reach {
            Reach::Letter | Reach::Word if chosen => from,
            Reach::Letter => if forward { letter_after(&text, from) } else { letter_before(&text, from) },
            Reach::Word => if forward { word_after(&text, from) } else { word_before(&text, from) },
            Reach::Side | Reach::Edge if area => {
                let (first, last) = page.textarea_line_ends(node, from);
                if forward { last } else { first }
            }
            Reach::Row | Reach::Page if area => {
                let height = if reach == Reach::Page { page.caret_page(node) } else { 0.0 };
                let (to, x) = page.textarea_row(&page.fonts, node, from, if forward { 1 } else { -1 }, known, height);
                column = Some(x);
                to
            }
            Reach::Paragraph if area && forward => text[from..].char_indices().skip(1).find(|(_, c)| *c == '\n').map_or(edge, |(i, _)| from + i),
            Reach::Paragraph if area => text[..from].char_indices().rev().skip(1).find(|(_, c)| *c == '\n').map_or(edge, |(i, _)| i + 1),
            _ => edge,
        };
        if to == focus && !chosen { return Self::caret_stays(reach, extend); }
        let anchor = if extend { anchor } else { to };
        let direction = match to.cmp(&anchor) {
            Ordering::Less => ControlDirection::Backward,
            Ordering::Equal => ControlDirection::None,
            Ordering::Greater => ControlDirection::Forward,
        };
        let at = BoundaryPoint { node, offset: units(&text[..to]) };
        let other = units(&text[..anchor]);
        page.doc.set_control_selection(node, at.offset.min(other), at.offset.max(other), direction);
        page.pointer.caret_place = Some(CaretPlace { at, generation: page.doc.selection_generation(), column, below: false });
        let mut out = ScriptOutcome { relayout: true, ..Default::default() };
        self.reveal_caret(page, &mut out);
        self.dispatch_into(page, &mut out, node, "selectionchange", EventInit::simple(true, false));
        Some(out)
    }

    /// Scroll what the caret is in until it shows.
    fn reveal_caret(&self, page: &mut Page, out: &mut ScriptOutcome) {
        let Some((node, mut caret)) = page.caret_in_layout() else { return };
        let by = |lo: f32, hi: f32, a: f32, b: f32| if a < lo { a - lo } else if b > hi && b - a <= hi - lo { b - hi } else { 0.0 };
        let mut cur = Some(node);
        while let Some(n) = cur {
            cur = page.doc.flat_parent(n);
            if page.doc.is_element(n, "html") || page.doc.is_element(n, "body") { continue; }
            if let Some((b, port, _)) = page.layout.scrollport(&page.doc, n) {
                if b.scroll_container {
                    let (dx, dy) = (by(port.x, port.right(), caret.x, caret.right()), by(port.y, port.bottom(), caret.y, caret.bottom()));
                    if let Some((from, _)) = self.element_scroll(page, n).filter(|_| dx != 0.0 || dy != 0.0) {
                        if self.set_element_scroll_with_intent(page, n, from.0 + dx, from.1 + dy, false, false) {
                            let to = self.element_scroll(page, n).map_or(from, |s| s.0);
                            caret = caret.translate(from.0 - to.0, from.1 - to.1);
                            page.script.queue_element_scroll(&page.doc, n);
                            out.relayout = true;
                        }
                    }
                }
            }
            if page.styles.get(n).is_some_and(|s| s.position == rabbithole_style::Position::Fixed) { return; }
        }
        let (at, end, view) = (page.page_scroll, page.viewport_scroll_end(), page.viewport);
        let clamp = rabbithole_layout::tree::clamp_scroll;
        let to = (
            clamp(at.0 + by(at.0, at.0 + view.width, caret.x, caret.right()), end.0),
            clamp(at.1 + by(at.1, at.1 + view.height, caret.y, caret.bottom()), end.1),
        );
        if to != at {
            out.merge(self.set_scroll_position(page, ScrollTarget::Viewport { relative: false }, to));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_system_has_its_modifiers() {
        let held = |ctrl, alt, meta| Modifiers { ctrl, alt, meta, ..Default::default() };
        let (none, ctrl, alt, meta) = (held(false, false, false), held(true, false, false), held(false, true, false), held(false, false, true));
        for mac in [false, true] {
            assert_eq!(reach("ArrowLeft", none, mac), Some((Reach::Letter, false)));
            assert_eq!(reach("ArrowDown", none, mac), Some((Reach::Row, true)));
            assert_eq!(reach("End", none, mac), Some((Reach::Edge, true)));
            assert_eq!(reach("PageUp", none, mac), Some((Reach::Page, false)));
            assert_eq!(reach("Home", ctrl, mac), Some((Reach::All, false)));
            assert_eq!(reach("a", ctrl, mac), None);
        }
        assert_eq!(reach("ArrowRight", ctrl, false), Some((Reach::Word, true)));
        assert_eq!(reach("ArrowUp", ctrl, false), Some((Reach::Paragraph, false)));
        assert_eq!(reach("ArrowRight", alt, false), None);
        assert_eq!(reach("ArrowRight", meta, false), None);
        assert_eq!(reach("ArrowRight", alt, true), Some((Reach::Word, true)));
        assert_eq!(reach("ArrowRight", meta, true), Some((Reach::Side, true)));
        assert_eq!(reach("ArrowUp", meta, true), Some((Reach::All, false)));
        assert_eq!(reach("ArrowUp", alt, true), Some((Reach::Paragraph, false)));
        assert_eq!(reach("ArrowUp", ctrl, true), None);
    }

    #[test]
    fn words_of_a_control_take_the_spaces_with_them() {
        let text = "one  two ñu";
        assert_eq!([0, 2, 3, 5, 9].map(|at| word_after(text, at)), [5, 5, 5, 9, text.len()]);
        assert_eq!([text.len(), 9, 8, 5, 0].map(|at| word_before(text, at)), [9, 5, 5, 0, 0]);
    }
}
