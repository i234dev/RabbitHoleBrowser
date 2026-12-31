//! Rendering the semantic tree as compact text (see `docs/AI_INTERFACE.md`
//! for the grammar), fitting a token budget, and diffing two trees.

use std::collections::{HashMap, HashSet};

use rabbithole_engine::dom::NodeId;
use rabbithole_engine::gfx::Rect;

use crate::ax::{clip_text, esc, Ax, Cell, Kind, UNSEEN};
use crate::refs::RefMap;

/// Rough token estimate (characters / 4).
pub fn tokens(s: &str) -> usize {
    s.chars().count().div_ceil(4)
}

/// How much detail to render.
#[derive(Debug, Clone)]
pub struct Detail {
    /// Items shown per list before "+N more".
    pub list_keep: usize,
    /// The same inside header, nav, aside and footer landmarks: page chrome
    /// is cut before the main content.
    pub secondary_keep: usize,
    /// Characters per text item.
    pub text_max: usize,
    /// Landmark roles rendered as a one-line summary.
    pub collapse: HashSet<&'static str>,
    /// Show link targets.
    pub urls: bool,
}

impl Detail {
    pub fn level(l: usize, urls: bool) -> Detail {
        let (keep, text, collapse): (usize, usize, &[&'static str]) = match l {
            0 => (usize::MAX, 400, &[]),
            1 => (12, 240, &[]),
            2 => (8, 160, &["contentinfo"]),
            3 => (5, 120, &["contentinfo", "complementary"]),
            4 => (4, 90, &["contentinfo", "complementary", "navigation", "banner"]),
            5 => (3, 70, &["contentinfo", "complementary", "navigation", "banner", "search", "region", "form"]),
            _ => (2, 50, &["contentinfo", "complementary", "navigation", "banner", "search", "region", "form"]),
        };
        Detail { list_keep: keep, secondary_keep: keep, text_max: text, collapse: collapse.iter().copied().collect(), urls }
    }
}

/// Context needed to annotate the output.
pub struct RenderCtx<'a> {
    pub refs: &'a mut RefMap,
    /// Viewport rect of frame 0 (document coordinates).
    pub viewport: Rect,
    /// Overlays that cover content: node → note.
    pub overlay_notes: &'a HashMap<NodeId, String>,
    /// Texts the last [`render`] shortened.
    pub clipped: usize,
}

/// A rendered line before joining.
#[derive(Debug, Clone)]
struct Piece {
    depth: usize,
    text: String,
    rect: Option<Rect>,
    joinable: bool,
    /// Ends a visual block: 0 no, 1 soft (list item: controls on the same
    /// row may still share a line), 2 hard.
    brk: u8,
    /// A control (link, button…).
    control: bool,
}

fn landmark_label(role: &str) -> &str {
    match role {
        "banner" => "header",
        "navigation" => "nav",
        "contentinfo" => "footer",
        "complementary" => "aside",
        "alertdialog" => "dialog",
        r => r,
    }
}

/// One item rendered on its own (no indentation): used for lines and diffs.
pub fn leaf_text(a: &Ax, text_max: usize, urls: bool) -> String {
    let mut s = String::new();
    match a.kind {
        Kind::Text => {
            s.push_str("text \"");
            s.push_str(&esc(&clip_text(&a.name, text_max)));
            s.push('"');
        }
        Kind::Heading => {
            s.push_str(&format!("heading({}) \"{}\"", a.level, esc(&a.name)));
            // A heading whose content is one link: point at the link.
            if a.children.len() == 1 && a.children[0].role == "link" {
                if let Some(r) = a.children[0].reference {
                    s.push_str(&format!(" @e{r} → link"));
                    if urls {
                        if let Some(h) = &a.children[0].href {
                            s.push_str(&format!(" {}", esc(h)));
                        }
                    }
                }
            }
        }
        Kind::Image => {
            s.push_str(&format!("img \"{}\"", esc(&clip_text(&a.name, 80))));
        }
        _ => {
            s.push_str(&a.role);
            if a.level > 0 && a.role == "link" {
                s.push_str(&format!("(h{})", a.level));
            }
            if !a.name.is_empty() {
                s.push_str(&format!(" \"{}\"", esc(&a.name)));
            }
            if let Some(r) = a.reference {
                s.push_str(&format!(" @e{r}"));
            }
            for st in &a.states {
                s.push(' ');
                s.push_str(st);
            }
            if urls {
                if let Some(h) = &a.href {
                    s.push_str(&format!(" → {}", esc(&clip_text(h, 120))));
                }
            }
        }
    }
    if let Some(h) = a.hidden {
        s.push_str(&if h == UNSEEN { format!(" ({UNSEEN})") } else { format!(" (hidden: {h})") });
    }
    s
}

/// Summary of a collapsed container.
fn summary(a: &Ax) -> String {
    let (mut links, mut controls, mut headings, mut texts) = (0, 0, 0, 0);
    a.visit(&mut |x, _| match x.kind {
        Kind::Control if x.role == "link" => links += 1,
        Kind::Control => controls += 1,
        Kind::Heading => headings += 1,
        Kind::Text => texts += 1,
        _ => {}
    });
    let mut parts = Vec::new();
    if links > 0 {
        parts.push(format!("{links} links"));
    }
    if controls > 0 {
        parts.push(format!("{controls} controls"));
    }
    if headings > 0 {
        parts.push(format!("{headings} headings"));
    }
    if texts > 0 {
        parts.push(format!("{texts} texts"));
    }
    if parts.is_empty() {
        "empty".into()
    } else {
        parts.join(", ")
    }
}

struct Renderer<'a, 'b> {
    ctx: &'a mut RenderCtx<'b>,
    detail: &'a Detail,
    out: Vec<Piece>,
    /// Depth of `main` landmarks/dialogs we are inside (never collapsed).
    in_main: usize,
    /// Depth of header/nav/aside/footer landmarks we are inside.
    in_secondary: usize,
    /// Target of the last link printed with its URL: a following link or
    /// heading to the same place says `(same)` instead of repeating it.
    last_href: Option<String>,
}

impl Renderer<'_, '_> {
    fn push(&mut self, depth: usize, text: String, rect: Option<Rect>, joinable: bool) {
        self.out.push(Piece { depth, text, rect, joinable, brk: 0, control: false });
    }

    fn push_control(&mut self, depth: usize, text: String, rect: Option<Rect>, joinable: bool) {
        self.out.push(Piece { depth, text, rect, joinable, brk: 0, control: true });
    }

    fn brk(&mut self) {
        if let Some(l) = self.out.last_mut() {
            l.brk = 2;
        }
    }

    fn soft(&mut self) {
        if let Some(l) = self.out.last_mut() {
            l.brk = l.brk.max(1);
        }
    }

    fn container_header(&mut self, a: &Ax, depth: usize) {
        let mut s = format!("[{}", landmark_label(&a.role));
        if !a.name.is_empty() {
            s.push_str(&format!(" \"{}\"", esc(&a.name)));
        }
        s.push(']');
        if let Some(r) = a.reference {
            s.push_str(&format!(" @e{r}"));
        }
        for st in &a.states {
            s.push(' ');
            s.push_str(st);
        }
        // The tree flattens articles: without their number, a reader has to
        // infer it from whatever the page prints in them.
        if a.role == "main" {
            let articles = a.articles();
            if articles > 1 { s.push_str(&format!(" {articles} articles")); }
        }
        if a.kind == Kind::Frame {
            if let Some(h) = &a.href {
                s.push_str(&format!(" src={}", esc(&clip_text(h, 100))));
            }
        }
        if let Some(note) = self.ctx.overlay_notes.get(&a.node).filter(|_| a.frame == 0) {
            s.push_str("  ⚠ ");
            s.push_str(note);
        }
        self.brk();
        self.push(depth, s, None, false);
        self.brk();
    }

    fn node(&mut self, a: &Ax, depth: usize) {
        match a.kind {
            Kind::Break => self.brk(),
            Kind::Text | Kind::Image => {
                let t = leaf_text(a, self.detail.text_max, self.detail.urls);
                if a.kind == Kind::Text && a.name.chars().count() > self.detail.text_max { self.ctx.clipped += 1; }
                self.push(depth, t, a.rect, true);
            }
            Kind::Heading => {
                self.brk();
                let link_href = (a.children.len() == 1 && a.children[0].role == "link").then(|| a.children[0].href.clone()).flatten();
                let same = self.detail.urls && link_href.is_some() && link_href == self.last_href;
                let mut t = leaf_text(a, self.detail.text_max, self.detail.urls && !same);
                if same && a.children[0].reference.is_some() {
                    t.push_str(" (same)");
                }
                if link_href.is_some() {
                    self.last_href = link_href;
                }
                self.push(depth, t, a.rect, false);
                // Controls inside the heading other than the title link.
                if !(a.children.len() == 1 && a.children[0].role == "link") {
                    for c in &a.children {
                        let t = leaf_text(c, self.detail.text_max, self.detail.urls);
                        self.push(depth + 1, t, c.rect, true);
                    }
                }
                self.brk();
            }
            Kind::Control => {
                let same = self.detail.urls && a.href.is_some() && a.href == self.last_href;
                let mut t = leaf_text(a, self.detail.text_max, self.detail.urls && !same);
                if same {
                    t.push_str(" → (same)");
                }
                if a.href.is_some() {
                    self.last_href = a.href.clone();
                }
                self.push_control(depth, t, a.rect, a.children.is_empty());
                if !a.children.is_empty() {
                    self.brk();
                    self.children(&a.children, depth + 1);
                    self.brk();
                }
            }
            Kind::Landmark | Kind::Form | Kind::Dialog | Kind::Frame | Kind::Group => {
                let collapse = (a.kind == Kind::Landmark || a.kind == Kind::Form) && self.detail.collapse.contains(a.role.as_str()) && (self.in_main == 0 || a.role != "region");
                if collapse {
                    let r = match a.reference {
                        Some(r) => r,
                        None => self.ctx.refs.assign(a.frame, a.node, &a.role, &a.name),
                    };
                    self.brk();
                    let mut s = format!("[{}", landmark_label(&a.role));
                    if !a.name.is_empty() {
                        s.push_str(&format!(" \"{}\"", esc(&a.name)));
                    }
                    s.push_str(&format!("] @e{r} collapsed ({})", summary(a)));
                    self.push(depth, s, None, false);
                    self.brk();
                    return;
                }
                if a.kind == Kind::Group && a.name.is_empty() && a.reference.is_none() {
                    self.brk();
                    self.children(&a.children, depth);
                    self.brk();
                    return;
                }
                self.container_header(a, depth);
                let main = a.role == "main" || a.kind == Kind::Dialog;
                let secondary = a.kind == Kind::Landmark && matches!(a.role.as_str(), "banner" | "navigation" | "complementary" | "contentinfo");
                if main {
                    self.in_main += 1;
                }
                if secondary {
                    self.in_secondary += 1;
                }
                self.children(&a.children, depth + 1);
                if main {
                    self.in_main -= 1;
                }
                if secondary {
                    self.in_secondary -= 1;
                }
                self.brk();
            }
            Kind::List => {
                self.brk();
                let items: Vec<&Ax> = a.children.iter().filter(|c| c.kind != Kind::Break).collect();
                let keep = if self.in_secondary > 0 { self.detail.secondary_keep } else { self.detail.list_keep };
                if items.len() > keep.saturating_add(1) {
                    for it in items.iter().take(keep) {
                        self.node(it, depth);
                        self.soft();
                    }
                    let rest = &items[keep..];
                    let below = rest
                        .iter()
                        .filter(|it| it.frame == 0 && it.rect.map(|r| r.y >= self.ctx.viewport.bottom()).unwrap_or(false))
                        .count();
                    // The label remembers how many items were shown, so
                    // `snapshot ref=` returns only the rest.
                    let r = self.ctx.refs.assign(a.frame, a.node, "list", &format!("{TRUNCATED}{keep}"));
                    let mut s = format!("… +{} more items", rest.len());
                    if below > 0 {
                        s.push_str(&format!(" ({below} below the viewport)"));
                    }
                    s.push_str(&format!(", expand @e{r}"));
                    // Someone who scrolled past the first items is looking at
                    // the last ones: an answer must not be guessed from the
                    // first ones only.
                    let view = self.ctx.viewport;
                    let record = |it: &&Ax| matches!(it.role.as_str(), "listitem" | "row" | "article");
                    let last = rest.iter().copied().rfind(record).filter(|it| it.frame == 0 && self.in_secondary == 0)
                        .filter(|it| items[0].rect.is_some_and(|r| r.y < view.y) && it.rect.is_some_and(|r| r.y < view.bottom() && r.bottom() > view.y));
                    if last.is_some() { s.push_str("; the last one:"); }
                    self.push(depth, s, None, false);
                    self.brk();
                    if let Some(it) = last {
                        self.node(it, depth);
                        self.brk();
                    }
                } else {
                    for it in items {
                        self.node(it, depth);
                        self.soft();
                    }
                }
            }
            Kind::Item if a.role == "row" => match row_line(a, self.detail.text_max, self.detail.urls, true) {
                Some(line) => {
                    self.brk();
                    self.push(depth, line, a.rect, false);
                    self.brk();
                }
                None => {
                    self.soft();
                    self.children(&a.children, depth);
                    self.soft();
                }
            },
            Kind::Item => {
                self.soft();
                self.children(&a.children, depth);
                self.soft();
            }
        }
    }

    /// Children with heading-outline indentation.
    fn children(&mut self, kids: &[Ax], depth: usize) {
        let mut stack: Vec<u8> = Vec::new();
        for c in kids {
            if c.kind == Kind::Heading {
                while stack.last().is_some_and(|&l| l >= c.level) {
                    stack.pop();
                }
                self.node(c, depth + stack.len());
                stack.push(c.level);
            } else {
                // Landmarks and dialogs reset the outline.
                if matches!(c.kind, Kind::Landmark | Kind::Dialog) {
                    stack.clear();
                }
                self.node(c, depth + stack.len());
            }
        }
    }
}

/// Ref label of a list cut by the renderer: `truncated:<items shown>`.
pub const TRUNCATED: &str = "truncated:";

/// Items of one cell, and characters of a row with controls, up to which the
/// row is one line. Beyond them it is a table used for layout.
const CELL_ITEMS: usize = 6;
const ROW_CHARS: usize = 600;

/// A table row as one line, a column after another: `row "a" | link "b" @e2`.
fn row_line(a: &Ax, text_max: usize, urls: bool, states: bool) -> Option<String> {
    let quoted = |t: &str| format!("\"{}\"", esc(&clip_text(t, text_max)));
    if a.cells.is_empty() {
        return Some(format!("row {}", row_cells(a)?.iter().map(|c| quoted(c)).collect::<Vec<_>>().join(" | ")));
    }
    let mut columns = Vec::new();
    let mut controls = false;
    let mut filled = 0;
    for cell in &a.cells {
        let items: Vec<&Ax> = match cell {
            Cell::Spanned(mark) => { columns.push(quoted(mark)); filled += 1; continue; }
            Cell::Own(items) => items.iter().map(|&i| &a.children[i]).collect(),
        };
        filled += usize::from(!items.is_empty());
        if items.iter().all(|c| c.kind == Kind::Text && c.children.is_empty() && c.hidden.is_none()) {
            columns.push(quoted(&items.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(" ")));
            continue;
        }
        controls = true;
        let leaf = |c: &Ax| matches!(c.kind, Kind::Text | Kind::Image) || c.kind == Kind::Control && c.children.is_empty();
        if items.len() > CELL_ITEMS || !items.iter().all(|c| leaf(c)) { return None; }
        columns.push(items.iter().map(|c| match c.kind {
            Kind::Text if c.hidden.is_none() => quoted(&c.name),
            _ if states => leaf_text(c, text_max, urls),
            _ => leaf_text(&Ax { states: Vec::new(), ..(*c).clone() }, text_max, urls),
        }).collect::<Vec<_>>().join(" "));
    }
    let line = format!("row {}", columns.join(" | "));
    (filled >= 2 && !(controls && line.chars().count() > ROW_CHARS)).then_some(line)
}

/// Cell texts of a row that is not a `tr`, made only of text (no controls,
/// headings or images).
fn row_cells(a: &Ax) -> Option<Vec<String>> {
    let mut plain = true;
    a.visit(&mut |x, _| {
        if matches!(x.kind, Kind::Control | Kind::Heading | Kind::Image | Kind::List | Kind::Landmark | Kind::Form | Kind::Dialog | Kind::Frame) {
            plain = false;
        }
    });
    if !plain {
        return None;
    }
    let mut cells = Vec::new();
    for c in &a.children {
        let mut t = Vec::new();
        c.visit(&mut |x, _| {
            if x.kind == Kind::Text && !x.name.is_empty() {
                t.push(x.name.clone());
            }
        });
        if !t.is_empty() {
            cells.push(t.join(" "));
        }
    }
    (cells.len() >= 2).then_some(cells)
}

/// Join pieces into lines: items on the same visual row share a line.
fn assemble(pieces: Vec<Piece>) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur: Option<(usize, String, Option<Rect>, bool)> = None;
    let mut prev_brk = 2u8;
    let mut prev_control = false;
    for p in pieces {
        let can_join = match &cur {
            Some((d, text, rect, joinable)) => {
                *joinable
                    && p.joinable
                    && (prev_brk == 0 || (prev_brk == 1 && prev_control && p.control))
                    && *d == p.depth
                    && text.chars().count() + p.text.chars().count() < 170
                    && match (rect, p.rect) {
                        (Some(a), Some(b)) => b.y < a.bottom() - 1.0 && b.bottom() > a.y + 1.0,
                        _ => false,
                    }
            }
            None => false,
        };
        if can_join {
            let (_, text, rect, _) = cur.as_mut().unwrap();
            text.push_str("  ");
            text.push_str(&p.text);
            if let (Some(a), Some(b)) = (rect.as_mut(), p.rect) {
                // Keep the row of the last item.
                *a = b;
            }
        } else {
            if let Some((d, text, _, _)) = cur.take() {
                lines.push(format!("{}{}", "  ".repeat(d), text));
            }
            cur = Some((p.depth, p.text, p.rect, p.joinable));
        }
        prev_brk = p.brk;
        prev_control = p.control;
    }
    if let Some((d, text, _, _)) = cur.take() {
        lines.push(format!("{}{}", "  ".repeat(d), text));
    }
    lines
}

/// Order of top-level sections: dialogs/overlays, main, the rest.
fn top_sections(root: &Ax) -> Vec<&Ax> {
    let kids: Vec<&Ax> = root.children.iter().collect();
    let mut dialogs = Vec::new();
    let mut main = Vec::new();
    let mut rest = Vec::new();
    for c in kids {
        if c.kind == Kind::Dialog {
            dialogs.push(c);
        } else if c.kind == Kind::Landmark && c.role == "main" {
            main.push(c);
        } else {
            rest.push(c);
        }
    }
    dialogs.into_iter().chain(main).chain(rest).collect()
}

/// Render `root` (or the subtree) at a detail level.
pub fn render(root: &Ax, ctx: &mut RenderCtx, detail: &Detail, reorder: bool) -> Vec<String> {
    ctx.clipped = 0;
    let mut r = Renderer { ctx, detail, out: Vec::new(), in_main: 0, in_secondary: 0, last_href: None };
    if reorder && root.kind == Kind::Group && root.role == "document" {
        let secs = top_sections(root);
        // Outline indentation only applies within a section; top level
        // flows like children.
        let owned: Vec<Ax> = secs.into_iter().cloned().collect();
        r.children(&owned, 0);
    } else if root.role == "document" {
        r.children(&root.children, 0);
    } else {
        r.node(root, 0);
    }
    assemble(r.out)
}

/// Render within a token budget, lowering detail as needed.
pub fn render_budget(root: &Ax, ctx: &mut RenderCtx, max_tokens: usize, urls: bool, full: bool) -> (Vec<String>, bool) {
    let max_chars = max_tokens.saturating_mul(4);
    let mut last = Vec::new();
    let start = if full { 0 } else { 1 };
    let size = |lines: &[String]| lines.iter().map(|l| l.chars().count() + 1).sum::<usize>();
    for level in start..=6 {
        // At each level, page chrome (header, nav, aside, footer) is cut to
        // a few items before the main content loses any.
        let mut detail = Detail::level(level, urls);
        let mut lines = render(root, ctx, &detail, true);
        if size(&lines) > max_chars && level > 0 && detail.secondary_keep > 3 {
            detail.secondary_keep = 3;
            lines = render(root, ctx, &detail, true);
        }
        if size(&lines) <= max_chars || full && level == 0 && max_tokens >= 1_000_000 {
            // Spend what is left on complete main-content lists.
            if detail.list_keep != usize::MAX {
                let mut more = Detail::level(level, urls);
                more.secondary_keep = detail.secondary_keep;
                more.list_keep = usize::MAX;
                let all = render(root, ctx, &more, true);
                if size(&all) <= max_chars {
                    return (all, false);
                }
                // Re-render the chosen level: refs of the trial stay valid
                // and the expand labels must match what is shown.
                lines = render(root, ctx, &detail, true);
            }
            return (lines, false);
        }
        last = lines;
    }
    // Hard cut.
    let mut out = Vec::new();
    let mut used = 0;
    for l in last {
        let n = l.chars().count() + 1;
        if used + n > max_chars {
            break;
        }
        used += n;
        out.push(l);
    }
    (out, true)
}

/// Flat (key, line) list of every item, for diffs. A table row is one item,
/// its controls are items too.
pub fn flat_items(root: &Ax) -> Vec<((usize, NodeId, u16, bool), String)> {
    fn walk(a: &Ax, in_row: bool, out: &mut Vec<((usize, NodeId, u16, bool), String)>) {
        let mut in_row = in_row;
        match a.kind {
            Kind::Text if in_row => {}
            Kind::Text | Kind::Image | Kind::Control | Kind::Heading => out.push((a.key(), leaf_text(a, 160, false))),
            Kind::Landmark | Kind::Dialog | Kind::Form | Kind::Frame => {
                let mut s = format!("[{}", landmark_label(&a.role));
                if !a.name.is_empty() {
                    s.push_str(&format!(" \"{}\"", esc(&a.name)));
                }
                s.push(']');
                if let Some(r) = a.reference {
                    s.push_str(&format!(" @e{r}"));
                }
                out.push((a.key(), s));
            }
            Kind::Item if a.role == "row" => {
                if let Some(line) = row_line(a, 160, false, false) {
                    out.push((a.key(), line));
                    in_row = true;
                }
            }
            _ => {}
        }
        for c in &a.children { walk(c, in_row, out); }
    }
    let mut out = Vec::new();
    walk(root, false, &mut out);
    out
}

/// A diff between two flat item lists.
#[derive(Debug, Default)]
pub struct Diff {
    pub lines: Vec<String>,
    pub added: usize,
    pub removed: usize,
    pub changed: usize,
    pub total_after: usize,
    /// Nothing changed but which element has the focus.
    pub focus_only: bool,
}

impl Diff {
    pub fn is_empty(&self) -> bool {
        self.added + self.removed + self.changed == 0
    }
}

/// Items of a tree by node, for diffs (see [`flat_items`]).
pub type Items = [((usize, NodeId, u16, bool), String)];

/// `~ changed`, `+ added`, `- removed` lines (at most `max_lines`).
pub fn diff(before: &Items, after: &Items, max_lines: usize) -> Diff {
    let mut d = diff_touched(before, after, &[]);
    d.cap(max_lines);
    d
}

/// What identifies a control in its line: role, name and ref, not its states.
fn identity(line: &str) -> Option<&str> {
    let at = line.find("\" @e").map(|at| at + 1).or_else(|| line.find(" @e"))? + 3;
    Some(&line[..line[at..].find(' ').map_or(line.len(), |end| at + end)])
}

/// The refs named in a line.
fn refs_in(line: &str) -> impl Iterator<Item = &str> {
    line.split('@').skip(1).filter_map(|t| {
        let end = t.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(t.len());
        t[..end].strip_prefix('e').filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn is_row(line: &str) -> bool {
    line.starts_with("row ")
}

/// A row that changed: as it is now, and what its other cells said.
fn changed_row(old: &str, new: &str) -> String {
    let (before, after): (Vec<_>, Vec<_>) = (old[4..].split(" | ").collect(), new[4..].split(" | ").collect());
    if before.len() != after.len() { return format!("~ {old} ⇒ {new}"); }
    let was: Vec<_> = before.iter().zip(&after).filter(|(b, a)| b != a).map(|(b, _)| *b).collect();
    format!("~ {new} (was {})", was.join(" | "))
}

/// Every line of the diff. Of a control in `touched` (the ones the action was
/// for) only the new state is given, and a control that lost the focus is left
/// out when another line says who has it.
pub fn diff_touched(before: &Items, after: &Items, touched: &[(usize, NodeId)]) -> Diff {
    let b: HashMap<_, &String> = before.iter().map(|(k, v)| (*k, v)).collect();
    let a_keys: HashSet<_> = after.iter().map(|(k, _)| *k).collect();
    // Text identical before and after under another key is not a change
    // (re-rendered but same content).
    let before_texts: HashSet<&String> = before.iter().map(|(_, v)| v).collect();
    let after_texts: HashSet<&String> = after.iter().map(|(_, v)| v).collect();
    let mut d = Diff { total_after: after.len(), focus_only: true, ..Default::default() };
    let focused = |line: &str| line.ends_with(" focused");
    let mut blurred = None;
    let mut focus_given = false;
    // A new row names its controls: they need no line of their own.
    let new_rows: HashSet<&str> = after.iter().filter(|(k, v)| is_row(v) && b.get(k).is_none_or(|old| *old != v)).flat_map(|(_, v)| refs_in(v)).collect();
    let old_rows: HashSet<&str> = before.iter().filter(|(k, v)| is_row(v) && !a_keys.contains(k)).flat_map(|(_, v)| refs_in(v)).collect();
    let told = |rows: &HashSet<&str>, line: &str| !is_row(line) && identity(line) == Some(line) && refs_in(line).any(|r| rows.contains(r));
    for (k, v) in after {
        match b.get(k) {
            Some(old) if *old == v => {}
            Some(old) => {
                d.changed += 1;
                if is_row(old) && is_row(v) {
                    d.focus_only = false;
                    d.lines.push(changed_row(old, v));
                    continue;
                }
                let same_but_focus = old.trim_end_matches(" focused") == v.trim_end_matches(" focused");
                d.focus_only &= same_but_focus;
                focus_given |= focused(v);
                if same_but_focus && focused(old) { blurred = Some(d.lines.len()); }
                let known = touched.contains(&(k.0, k.1)) && identity(old).is_some() && identity(old) == identity(v);
                // "disabled ⇒ nothing" is easily read as still disabled.
                let has = |line: &str| line.rfind('"').map_or(line, |at| &line[at..]).split(' ').any(|state| state == "disabled");
                let enabled = if has(old) && !has(v) { " enabled" } else { "" };
                d.lines.push(if known { format!("~ {v}{enabled}") } else { format!("~ {old} ⇒ {v}{enabled}") });
            }
            None => {
                if before_texts.contains(v) || told(&new_rows, v) {
                    continue;
                }
                d.added += 1;
                focus_given |= focused(v);
                d.lines.push(format!("+ {v}"));
            }
        }
    }
    if let Some(line) = blurred.filter(|_| focus_given) { d.lines.remove(line); }
    for (k, v) in before {
        if !a_keys.contains(k) && !after_texts.contains(v) && !told(&old_rows, v) {
            d.removed += 1;
            // Which row it was is enough.
            d.lines.push(format!("- {}", if is_row(v) { clip_text(v, 60) } else { v.clone() }));
        }
    }
    d.focus_only &= d.changed > 0 && d.added + d.removed == 0;
    d
}

/// Plain texts added in a row before a brief reply leaves the first ones out,
/// and how many it keeps.
const BRIEF_RUN: usize = 8;
const BRIEF_KEEP: usize = 3;

fn plain(line: &str) -> bool {
    line.starts_with("+ text ") || line.starts_with("+ row ") && refs_in(line).next().is_none()
}

fn left_out(count: usize) -> String {
    format!("… {count} added texts left out")
}

impl Diff {
    pub(crate) fn cap(&mut self, max_lines: usize) {
        if self.lines.len() > max_lines {
            let extra = self.lines.len() - max_lines;
            // Rather from the middle of a long run of added texts than the
            // end: the last record and the changes ("40 of 60") come there.
            let mut at = 0;
            for run in self.lines.chunk_by(|a, b| plain(a) == plain(b)) {
                let end = at + run.len();
                if plain(&run[0]) && run.len() > extra + 1 + BRIEF_KEEP {
                    let to = end - BRIEF_KEEP;
                    drop(self.lines.splice(to - extra - 1..to, [left_out(extra + 1)]));
                    return;
                }
                at = end;
            }
            self.lines.truncate(max_lines);
            self.lines.push(format!("… and {extra} more changes"));
        }
    }

    /// Of each long run of added plain texts keep the last ones. Controls,
    /// headings, changes and removals stay.
    pub(crate) fn brief(&mut self) {
        let mut lines = Vec::new();
        for run in self.lines.chunk_by(|a, b| plain(a) == plain(b)) {
            let out = if plain(&run[0]) && run.len() >= BRIEF_RUN { run.len() - BRIEF_KEEP } else { 0 };
            if out > 0 { lines.push(left_out(out)); }
            lines.extend_from_slice(&run[out..]);
        }
        self.lines = lines;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_lines() {
        let k = |n| (0usize, n as NodeId, 0u16, false);
        let before = vec![(k(1), "button \"votar\" @e11".to_string()), (k(2), "text \"342 votos\"".to_string()), (k(3), "text \"old\"".to_string())];
        let after = vec![(k(1), "button \"votado\" @e11 disabled".to_string()), (k(2), "text \"343 votos\"".to_string()), (k(4), "text \"new\"".to_string())];
        let d = diff(&before, &after, 10);
        assert_eq!((d.added, d.removed, d.changed), (1, 1, 2));
        assert!(d.lines[0].starts_with("~ button \"votar\" @e11 ⇒ button \"votado\""));
        assert!(d.lines.iter().any(|l| l == "+ text \"new\""));
        assert!(d.lines.iter().any(|l| l == "- text \"old\""));
    }

    #[test]
    fn a_field_the_action_was_for_shows_its_new_state_only() {
        let k = |n| (0usize, n as NodeId, 0u16, false);
        let before = [(k(1), "textbox \"Name\" @e5 required focused".to_string()), (k(2), "spinbutton \"Places\" @e6 value=\"1\"".to_string()), (k(3), "combobox \"Topic\" @e7 value=\"--\" disabled".to_string())];
        let after = [(k(1), "textbox \"Name\" @e5 required".to_string()), (k(2), "spinbutton \"Places\" @e6 value=\"3\" focused".to_string()), (k(3), "combobox \"Topic\" @e7 value=\"--\"".to_string())];
        let d = diff_touched(&before, &after, &[(0, k(2).1)]);
        // Who lost the focus follows from who has it; what the action did not
        // aim at keeps both states.
        assert_eq!(d.lines, ["~ spinbutton \"Places\" @e6 value=\"3\" focused", "~ combobox \"Topic\" @e7 value=\"--\" disabled ⇒ combobox \"Topic\" @e7 value=\"--\" enabled"]);
        assert!(d.changed == 3 && !d.focus_only);
        // Focus that goes nowhere is said, and so is a new name.
        let d = diff_touched(&before[..1], &after[..1], &[(0, k(1).1)]);
        assert!(d.focus_only && d.lines == ["~ textbox \"Name\" @e5 required"], "{:?}", d.lines);
        let d = diff_touched(&before[..1], &after[..1], &[]);
        assert_eq!(d.lines, ["~ textbox \"Name\" @e5 required focused ⇒ textbox \"Name\" @e5 required"]);
        let d = diff_touched(&[(k(1), "button \"Buy\" @e5".into())], &[(k(1), "button \"Bought\" @e5".into())], &[(0, k(1).1)]);
        assert_eq!(d.lines, ["~ button \"Buy\" @e5 ⇒ button \"Bought\" @e5"]);
    }

    #[test]
    fn a_control_that_can_be_used_now_is_said_to_be_enabled() {
        let item = |state: &str| vec![((0, 5, 0, false), format!("button \"Reserve the disabled seat\" @e5{state}"))];
        assert_eq!(diff(&item(" disabled"), &item(""), 10).lines, ["~ button \"Reserve the disabled seat\" @e5 disabled ⇒ button \"Reserve the disabled seat\" @e5 enabled"]);
        assert_eq!(diff(&item(""), &item(" focused"), 10).lines, ["~ button \"Reserve the disabled seat\" @e5 ⇒ button \"Reserve the disabled seat\" @e5 focused"]);
    }

    #[test]
    fn a_shortened_diff_keeps_the_last_texts_and_everything_else() {
        let mut d = Diff { lines: (1..=9).map(|i| format!("+ text \"{i}\"")).collect(), ..Default::default() };
        d.lines.insert(0, "+ link \"Top\" @e1".into());
        d.lines.push("~ text \"10 records\" ⇒ text \"20 records\"".into());
        d.lines.extend((1..=7).map(|i| format!("+ text \"short {i}\"")));
        d.brief();
        assert_eq!(d.lines[..6], ["+ link \"Top\" @e1", "… 6 added texts left out", "+ text \"7\"", "+ text \"8\"", "+ text \"9\"", "~ text \"10 records\" ⇒ text \"20 records\""]);
        assert_eq!(d.lines.len(), 13, "a short run stays whole");
        // Over the limit, the texts of the middle go before the last changes.
        let mut d = Diff { lines: (1..=20).map(|i| format!("+ text \"{i}\"")).collect(), ..Default::default() };
        d.lines.push("~ text \"10\" ⇒ text \"20\"".into());
        d.cap(15);
        assert_eq!(d.lines.len(), 15);
        assert_eq!(d.lines[9..], ["+ text \"10\"", "… 7 added texts left out", "+ text \"18\"", "+ text \"19\"", "+ text \"20\"", "~ text \"10\" ⇒ text \"20\""]);
        let mut d = Diff { lines: (1..=20).map(|i| format!("- text \"{i}\"")).collect(), ..Default::default() };
        d.cap(15);
        assert!(d.lines.len() == 16 && d.lines[15] == "… and 5 more changes");
    }

    #[test]
    fn joins_same_row() {
        let p = |t: &str, y: f32, x: f32| Piece { depth: 1, text: t.into(), rect: Some(Rect::new(x, y, 40.0, 16.0)), joinable: true, brk: 0, control: false };
        let lines = assemble(vec![p("link \"a\" @e1", 0.0, 0.0), p("link \"b\" @e2", 0.0, 50.0), p("text \"c\"", 40.0, 0.0)]);
        assert_eq!(lines, vec!["  link \"a\" @e1  link \"b\" @e2", "  text \"c\""]);
    }
}
