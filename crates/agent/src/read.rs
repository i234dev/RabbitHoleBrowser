//! Read mode: the main content of a page as clean Markdown
//! (Readability-style scoring), links as refs, without navigation,
//! footers, related-content blocks or hidden text.

use std::collections::HashMap;

use rabbithole_engine::dom::{Document, NodeId};
use rabbithole_engine::style::{Display, Length, Visibility};
use rabbithole_engine::Page;

use crate::ax::{clip_text, GeoMap};
use crate::refs::RefMap;
use crate::table::{self, Slot};

const POSITIVE: &[&str] = &["article", "body", "content", "entry", "hentry", "main", "page", "post", "text", "blog", "story", "prose", "markdown"];
const NEGATIVE: &[&str] = &[
    "comment", "meta", "footer", "footnote", "sidebar", "nav", "menu", "related", "share", "social", "promo", "advert", "ad-", "banner", "cookie", "newsletter",
    "subscribe", "popup", "modal", "breadcrumb", "widget", "masthead", "outbrain", "taboola", "recommend",
];

fn class_id(doc: &Document, n: NodeId) -> String {
    format!("{} {}", doc.attr(n, "class").unwrap_or(""), doc.attr(n, "id").unwrap_or("")).to_lowercase()
}

fn class_weight(doc: &Document, n: NodeId) -> f32 {
    let s = class_id(doc, n);
    if s.trim().is_empty() {
        return 0.0;
    }
    let mut w = 0.0;
    if NEGATIVE.iter().any(|k| s.contains(k)) {
        w -= 25.0;
    }
    if POSITIVE.iter().any(|k| s.contains(k)) {
        w += 25.0;
    }
    w
}

fn is_junk(doc: &Document, n: NodeId) -> bool {
    let s = class_id(doc, n);
    !s.trim().is_empty() && NEGATIVE.iter().any(|k| s.contains(k)) && !POSITIVE.iter().any(|k| s.contains(k))
}

fn subtree_visible(page: &Page, n: NodeId) -> bool {
    let doc = &page.doc;
    if doc.attr(n, "aria-hidden") == Some("true") {
        return false;
    }
    let Some(st) = page.styles.get(n) else { return false };
    if st.display == Display::None {
        return false;
    }
    if st.opacity < 0.05 {
        return false;
    }
    true
}

fn style_visible(page: &Page, n: NodeId) -> bool {
    subtree_visible(page, n) && page.styles.get(n).map(|s| s.visibility != Visibility::Hidden).unwrap_or(false)
}

fn visible(page: &Page, geo: &GeoMap, n: NodeId) -> bool {
    if !style_visible(page, n) { return false; }
    match geo.get(n) {
        Some(g) => !((g.raw.w < 1.5 && g.raw.h < 1.5) || g.rect.right() <= 0.0 || g.rect.bottom() <= 0.0),
        None => true,
    }
}

fn body_visible(page: &Page) -> bool {
    let mut current = page.doc.body();
    while let Some(n) = current {
        if page.doc.element(n).is_some() && !subtree_visible(page, n) { return false; }
        current = page.doc.parent(n);
    }
    // visibility:hidden is overridable on descendants. Nor does a body with
    // positioned children need a nonempty own rectangle to have visible prose.
    true
}

// Keep main-content selection and the body fallback on the same exclusions.
// Explicit read(ref) still starts at the requested node, as before.
fn omitted_block(doc: &Document, n: NodeId) -> bool {
    matches!(doc.tag(n), Some("script" | "style" | "noscript" | "template" | "nav" | "aside" | "footer" | "form" | "button" | "select" | "input" | "textarea" | "iframe" | "frame" | "dialog" | "svg" | "menu"))
        || is_junk(doc, n)
        || matches!(doc.attr(n, "role"), Some("navigation" | "complementary" | "contentinfo" | "dialog" | "alertdialog"))
}

#[derive(Clone, Copy, Default)]
struct TextStats {
    // Unicode scalar values, with whitespace and text-node boundaries normalized
    // to one space. Neither hidden text nor control values enter this count.
    chars: usize,
    links: usize,
    commas: usize,
}

impl TextStats {
    fn append(&mut self, other: Self) {
        if self.chars > 0 && other.chars > 0 { self.chars += 1; }
        self.chars += other.chars;
        self.links += other.links;
        self.commas += other.commas;
    }
}

struct Content {
    root: NodeId,
    order: Vec<NodeId>,
    stats: HashMap<NodeId, TextStats>,
}

impl Content {
    fn of(page: &Page) -> Self {
        let doc = &page.doc;
        let geo = GeoMap::build(page);
        let root = doc.body().unwrap_or(Document::ROOT);
        let mut content = Self { root, order: Vec::new(), stats: HashMap::new() };
        if !body_visible(page) { return content; }
        let mut stack = vec![(root, false)];
        while let Some((n, visited)) = stack.pop() {
            if let Some(text) = doc.text(n) {
                // The root is traversed even when visibility:hidden, because
                // a child may restore visibility. Its own text stays hidden.
                if doc.parent(n) == Some(root) && !style_visible(page, root) { continue; }
                let mut stats = TextStats::default();
                for word in text.split_whitespace() {
                    if stats.chars > 0 { stats.chars += 1; }
                    stats.chars += word.chars().count();
                    stats.commas += word.matches(',').count();
                }
                content.stats.insert(n, stats);
                continue;
            }
            if n != root && (omitted_block(doc, n) || !visible(page, &geo, n)) { continue; }
            if !visited {
                if doc.element(n).is_some() { content.order.push(n); }
                stack.push((n, true));
                stack.extend(doc.flat_children(n).into_iter().rev().map(|c| (c, false)));
            } else {
                let mut stats = TextStats::default();
                for c in doc.flat_children(n) {
                    stats.append(content.get(c));
                }
                if doc.is_element(n, "a") { stats.links = stats.chars; }
                content.stats.insert(n, stats);
            }
        }
        content
    }

    fn get(&self, n: NodeId) -> TextStats { self.stats.get(&n).copied().unwrap_or_default() }

    fn substantial(&self, n: NodeId) -> bool {
        // A small shell labelled main must not hide the prose elsewhere. With
        // several substantial regions the filtered body is the safe fallback.
        self.get(n).chars.saturating_mul(2) >= self.get(self.root).chars
    }
}

/// The element holding the main content.
pub fn main_content(page: &Page) -> Option<NodeId> {
    let content = Content::of(page);
    select_main(page, &content)
}

/// Visible, normalized prose in the same live subtree used by read without ref.
pub(crate) fn main_text_chars(page: &Page) -> usize {
    let content = Content::of(page);
    let root = select_main(page, &content).unwrap_or(content.root);
    content.get(root).chars
}

fn select_main(page: &Page, content: &Content) -> Option<NodeId> {
    let doc = &page.doc;
    let all = &content.order;
    // Explicit markers first.
    let explicit: Vec<NodeId> = all.iter().copied().filter(|&n| doc.is_element(n, "main") || doc.attr(n, "role") == Some("main")).collect();
    if let Some(&m) = explicit.iter().max_by_key(|&&n| content.get(n).chars) {
        if content.get(m).chars > 200 && content.substantial(m) {
            // A single big <article> inside main is even better.
            let arts: Vec<NodeId> = doc.descendants(m).filter(|&d| doc.is_element(d, "article") && content.get(d).chars > 0).collect();
            if arts.len() == 1 && content.get(arts[0]).chars * 2 > content.get(m).chars && content.substantial(arts[0]) {
                return Some(arts[0]);
            }
            return Some(m);
        }
    }
    let arts: Vec<NodeId> = all.iter().copied().filter(|&n| doc.is_element(n, "article")).collect();
    if arts.len() == 1 && content.get(arts[0]).chars > 500 && content.substantial(arts[0]) {
        return Some(arts[0]);
    }
    // Readability scoring.
    let mut scores: HashMap<NodeId, f32> = HashMap::new();
    for &n in all {
        let tag = doc.tag(n).unwrap_or("");
        // A div made of spans/links is prose too (including JS-created cards).
        // Divs containing paragraphs already receive their children's scores.
        let inline_div = tag == "div" && !doc.flat_children(n).into_iter().any(|c| {
            content.get(c).chars > 0 && page.styles.get(c).map(|s| s.display.is_block_level()).unwrap_or(false)
        });
        if !matches!(tag, "p" | "pre" | "td" | "blockquote" | "li" | "dd") && !inline_div {
            continue;
        }
        let stats = content.get(n);
        let len = stats.chars;
        if len < 25 {
            continue;
        }
        let score = 1.0 + stats.commas as f32 + (len as f32 / 100.0).min(3.0);
        let mut cur = doc.parent(n);
        let mut div = 1.0;
        for _ in 0..3 {
            let Some(p) = cur else { break };
            if doc.element(p).is_none() || !content.stats.contains_key(&p) {
                break;
            }
            let base = scores.entry(p).or_insert_with(|| {
                let t = doc.tag(p).unwrap_or("");
                let b = match t {
                    "div" | "article" | "section" | "main" => 5.0,
                    "pre" | "td" | "blockquote" => 3.0,
                    "ol" | "ul" | "dl" | "form" | "li" => -3.0,
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "th" => -5.0,
                    _ => 0.0,
                };
                b + class_weight(doc, p)
            });
            *base += score / div;
            div = if div == 1.0 { 2.0 } else { div * 1.5 };
            cur = doc.parent(p);
        }
    }
    let mut best: Option<(NodeId, f32)> = None;
    // DOM order also makes ties deterministic, unlike HashMap iteration.
    for &n in all {
        let Some(&s) = scores.get(&n) else { continue };
        if !content.substantial(n) { continue; }
        let stats = content.get(n);
        let ld = stats.links as f32 / stats.chars.max(1) as f32;
        let fs = s * (1.0 - ld);
        if best.map(|(_, b)| fs > b).unwrap_or(true) {
            best = Some((n, fs));
        }
    }
    let Some((mut n, s)) = best else { return Some(content.root) };
    // Climb while the parent holds clearly more of the same content.
    while let Some(p) = doc.parent(n) {
        if doc.element(p).is_none() || doc.is_element(p, "body") || !content.stats.contains_key(&p) {
            break;
        }
        let ps = scores.get(&p).copied().unwrap_or(0.0);
        if ps >= s * 0.8 && content.get(p).chars < content.get(n).chars * 2 {
            n = p;
        } else {
            break;
        }
    }
    Some(n)
}

struct Md<'a> {
    page: &'a Page,
    geo: &'a GeoMap,
    refs: &'a mut RefMap,
    frame: usize,
    links: bool,
    cites: bool,
    omit_root_text: Option<NodeId>,
    out: String,
}

/// A boundary the reader adds where boxes are apart on screen but the source
/// has no space (a noncharacter, dropped from page text). [`clean_inline`]
/// turns it into a space, except before closing punctuation.
const SOFT: char = '\u{FDD0}';
const SOFT_STR: &str = "\u{FDD0}";

fn esc_md(s: &str) -> String {
    s.replace(['⟦', '⟧'], "|").replace(SOFT, "")
}

/// One text node of prose: each run of whitespace is one space, and the edges
/// stay, because they belong to the text (`reading! ... When`).
fn prose(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if !ch.is_whitespace() { out.push(ch); }
        else if !out.ends_with(' ') { out.push(' '); }
    }
    esc_md(&out)
}

/// Normalize prose only: code spans are opaque to whitespace cleanup. A space
/// of the source is kept wherever it is; only a [`SOFT`] boundary gives way to
/// closing punctuation.
fn clean_inline(input: &str) -> String {
    let mut out = String::new();
    // Whitespace of the source, or only a boundary of ours, before the next character.
    let mut space = false;
    let mut soft = false;
    let mut pos = 0;
    while pos < input.len() {
        let rest = &input[pos..];
        if rest.starts_with('`') {
            let count = rest.bytes().take_while(|&b| b == b'`').count();
            let delimiter = "`".repeat(count);
            if (space || soft) && !out.is_empty() { out.push(' '); }
            (space, soft) = (false, false);
            // Consume an unmatched run together (a long literal run must not
            // rescan its remaining suffix once per backtick).
            let length = rest[count..].find(&delimiter).map_or(count, |end| count + end + count);
            out.push_str(&rest[..length]);
            pos += length;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        pos += ch.len_utf8();
        if ch == SOFT { soft = true; }
        else if ch.is_whitespace() { space = true; }
        else {
            let apart = space || soft && !matches!(ch, ',' | '.' | ';' | ':' | ')');
            if apart && !out.is_empty() { out.push(' '); }
            out.push(ch);
            (space, soft) = (false, false);
        }
    }
    out
}

fn tick_run(input: &str) -> usize {
    input.split(|ch| ch != '`').map(str::len).max().unwrap_or(0)
}

fn inline_code(input: &str) -> String {
    let input = esc_md(input);
    if input.is_empty() { return String::new(); }
    let delimiter = "`".repeat(tick_run(&input) + 1);
    let padded_spaces = input.starts_with(' ') && input.ends_with(' ') && input.chars().any(|ch| ch != ' ');
    let padding = if input.starts_with('`') || input.ends_with('`') || padded_spaces { " " } else { "" };
    format!("{delimiter}{padding}{input}{padding}{delimiter}")
}

// Keep structural indentation, fences and every byte of preformatted lines.
fn clean_blocks(input: &str) -> String {
    let mut lines = Vec::new();
    let mut fence = None;
    let mut code_span = None;
    let mut span_lines = Vec::new();
    let mut span_indent = 0;
    let mut blank = false;
    for line in input.lines() {
        let mut marker = line.trim_start();
        while let Some(rest) = marker.strip_prefix('>') { marker = rest.trim_start(); }
        let ticks = marker.bytes().take_while(|&b| b == b'`').count();
        let boundary = ticks >= 3 && marker.len() == ticks;
        if let Some(length) = fence {
            lines.push(line.to_string());
            if boundary && ticks == length { fence = None; }
            continue;
        }
        // Inline code may cross a source line. Keep such lines opaque too;
        // collapsing per-line whitespace would change code before its closer.
        let was_span = code_span.is_some();
        if !boundary || was_span {
            let mut scan = line;
            while let Some(at) = scan.find('`') {
                scan = &scan[at..];
                let run = scan.bytes().take_while(|&b| b == b'`').count();
                if code_span == Some(run) { code_span = None; }
                else if code_span.is_none() { code_span = Some(run); }
                scan = &scan[run..];
            }
        }
        if was_span || code_span.is_some() {
            if !was_span { span_indent = line.len() - line.trim_start_matches(' ').len(); }
            span_lines.push(line.to_string());
            if code_span.is_none() {
                let joined = span_lines.join("\n");
                lines.push(format!("{}{}", &joined[..span_indent], clean_inline(&joined[span_indent..])));
                span_lines.clear();
            }
            blank = false;
        } else if boundary {
            fence = Some(ticks);
            blank = false;
            lines.push(line.to_string());
        } else if line.chars().all(|ch| ch.is_whitespace() || ch == SOFT) {
            if !blank { lines.push(String::new()); }
            blank = true;
        } else {
            let indent = line.len() - line.trim_start_matches(' ').len();
            lines.push(format!("{}{}", &line[..indent], clean_inline(&line[indent..])));
            blank = false;
        }
    }
    if !span_lines.is_empty() {
        // An unmatched literal backtick is prose, not a code delimiter.
        for line in span_lines {
            let indent = line.len() - line.trim_start_matches(' ').len();
            lines.push(format!("{}{}", &line[..indent], clean_inline(&line[indent..])));
        }
    }
    lines.join("\n").trim().to_string()
}

impl Md<'_> {
    fn block_sep(&mut self) {
        let t = self.out.trim_end_matches([' ', SOFT]);
        let len = t.len();
        self.out.truncate(len);
        if self.out.is_empty() || self.out.ends_with("\n\n") {
            return;
        }
        if self.out.ends_with('\n') {
            self.out.push('\n');
        } else {
            self.out.push_str("\n\n");
        }
    }

    fn inline(&mut self, n: NodeId) -> String {
        let mut s = String::new();
        self.inline_into(n, &mut s);
        clean_inline(&s)
    }

    fn inline_into(&mut self, n: NodeId, s: &mut String) {
        let doc = &self.page.doc;
        for c in doc.flat_children(n) {
            if let Some(t) = doc.text(c) {
                s.push_str(&if self.links { prose(t) } else { esc_md(t) });
                continue;
            }
            let Some(el) = doc.element(c) else { continue };
            if let Some(state) = self.toggle(c) { s.push(SOFT); s.push_str(&state); s.push(SOFT); continue; }
            if !visible(self.page, self.geo, c) || matches!(el.tag.as_str(), "script" | "style" | "noscript" | "template" | "button" | "svg") {
                continue;
            }
            self.inline_one(c, s);
        }
    }

    /// `[x]`, `[ ]`, `[-]`: what a switch, checkbox or radio button is set to.
    /// Its label is text of the page, which alone would read as a plain list.
    fn toggle(&self, n: NodeId) -> Option<String> {
        let doc = &self.page.doc;
        let role = doc.attr(n, "role").and_then(|r| r.split_whitespace().next()).unwrap_or("");
        let native = doc.tag(n) == Some("input") && doc.attr(n, "type").is_some_and(|t| matches!(t.trim().to_ascii_lowercase().as_str(), "checkbox" | "radio"));
        if !native && !matches!(role, "switch" | "checkbox" | "radio") || !visible(self.page, self.geo, n) { return None; }
        let states = crate::ax::states_of(self.page, n, if native && role != "switch" { "checkbox" } else { "switch" }, false);
        let is = |s: &str| states.iter().any(|x| x == s);
        let mark = if is("mixed") { '-' } else if is("checked") { 'x' } else { ' ' };
        // A widget that contains its label shows it here.
        let label = if native { String::new() } else { crate::ax::content_text(self.page, n) };
        let label = if label.is_empty() { label } else { format!(" {}", esc_md(&label)) };
        Some(format!("[{mark}]{label}{}", if is("disabled") { " (disabled)" } else { "" }))
    }

    /// `**bold**`, `*em*`, `[link](@e1)`: the spaces at the edges of the
    /// element stay outside its marks.
    fn wrap(raw: &str, text: &str, open: &str, close: &str, out: &mut String) {
        let edge = |run: &str| if run.contains(char::is_whitespace) { " " } else if run.is_empty() { "" } else { SOFT_STR };
        let blank = |ch: char| ch.is_whitespace() || ch == SOFT;
        let inner = raw.trim_start_matches(blank);
        out.push_str(edge(&raw[..raw.len() - inner.len()]));
        if text.is_empty() { return; }
        out.push_str(open); out.push_str(text); out.push_str(close);
        out.push_str(edge(&inner[inner.trim_end_matches(blank).len()..]));
    }

    fn marked_inline(&mut self, node: NodeId, marker: &str, out: &mut String) {
        let mut raw = String::new();
        self.inline_into(node, &mut raw);
        Self::wrap(&raw, &clean_inline(&raw), marker, marker, out);
    }

    /// Is an inline element drawn apart from what is before / after it, so
    /// that "A" and "B" with no space in the source do not read as "AB"?
    fn apart(&self, n: NodeId) -> (bool, bool) {
        if self.block_element(n) { return (true, true); }
        // Plain text is exactly the text of the source.
        if !self.links { return (false, false); }
        let Some(style) = self.page.styles.get(n) else { return (false, false) };
        if style.display.is_atomic_inline() { return (true, true); }
        let parent = self.page.doc.parent(n).and_then(|p| self.page.styles.get(p));
        if parent.is_some_and(|p| matches!(p.display, Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid)) {
            return (true, true);
        }
        let gap = |lengths: [Length; 2]| lengths.iter().map(|l| if let Length::Px(px) = l { *px } else { 0.0 }).sum::<f32>() >= 3.0;
        (gap([style.margin.left, style.padding.left]), gap([style.margin.right, style.padding.right]))
    }

    fn omit_citation(&self, n: NodeId) -> bool {
        if self.cites { return false; }
        let doc = &self.page.doc;
        let mut parent = doc.parent(n);
        let mut in_sup = false;
        while let Some(node) = parent {
            if doc.is_element(node, "sup") { in_sup = true; break; }
            parent = doc.parent(node);
        }
        in_sup && doc.attr(n, "href").and_then(|href| self.page.resolve(href)).is_some_and(|url|
            url.fragment.is_some() && url.without_fragment() == self.page.url.without_fragment())
    }

    fn block_element(&self, n: NodeId) -> bool {
        matches!(
            self.page.doc.tag(n),
            Some("p" | "div" | "section" | "article" | "ul" | "ol" | "table" | "pre" | "blockquote" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "figure" | "header" | "dl" | "hr" | "main" | "aside" | "nav" | "footer" | "form" | "details")
        ) || self.page.styles.get(n).is_some_and(|style| style.display.is_block_level())
    }

    fn has_block_child(&self, n: NodeId) -> bool {
        self.page.doc.child_elements(n).any(|c| self.block_element(c))
    }

    fn block(&mut self, n: NodeId, list_depth: usize) {
        self.blocks(n, self.page.doc.flat_children(n), list_depth);
    }

    /// Some nodes of `n`, as blocks.
    fn blocks(&mut self, n: NodeId, nodes: Vec<NodeId>, list_depth: usize) {
        let doc = &self.page.doc;
        for c in nodes {
            if let Some(t) = doc.text(c) {
                if self.omit_root_text == Some(n) { continue; }
                if !self.links { self.out.push_str(&esc_md(t)); continue; }
                let t = prose(t);
                // A line does not start with a space: it would be indentation.
                let line_start = self.out.is_empty() || self.out.ends_with('\n');
                self.out.push_str(if line_start { t.trim_start() } else { &t });
                continue;
            }
            let Some(el) = doc.element(c) else { continue };
            let tag = el.tag.clone();
            if let Some(state) = self.toggle(c) { self.out.push(SOFT); self.out.push_str(&state); self.out.push(SOFT); continue; }
            if omitted_block(doc, c) || !visible(self.page, self.geo, c) {
                continue;
            }
            match tag.as_str() {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    let level: usize = tag[1..].parse().unwrap_or(2);
                    let t = self.inline(c);
                    if !t.is_empty() {
                        self.block_sep();
                        self.out.push_str(&format!("{} {}", "#".repeat(level), t));
                        self.block_sep();
                    }
                }
                "p" => {
                    let t = self.inline(c);
                    if !t.is_empty() {
                        self.block_sep();
                        self.out.push_str(&t);
                        self.block_sep();
                    }
                }
                "ul" | "ol" | "dl" => {
                    self.block_sep();
                    self.block_list(c, list_depth);
                    self.block_sep();
                }
                "pre" => {
                    self.block_sep();
                    let t = doc.text_content(c);
                    let delimiter = "`".repeat((tick_run(&t) + 1).max(3));
                    self.out.push_str(&delimiter);
                    self.out.push('\n');
                    self.out.push_str(&esc_md(&t));
                    if !t.ends_with('\n') { self.out.push('\n'); }
                    self.out.push_str(&delimiter);
                    self.block_sep();
                }
                "blockquote" => {
                    self.block_sep();
                    let save = std::mem::take(&mut self.out);
                    self.block(c, list_depth);
                    let inner = std::mem::replace(&mut self.out, save);
                    for l in inner.trim().lines() {
                        self.out.push_str("> ");
                        self.out.push_str(l);
                        self.out.push('\n');
                    }
                    self.block_sep();
                }
                "table" => {
                    self.block_sep();
                    if let Some(caption) = doc.child_elements(c).find(|&x| doc.is_element(x, "caption") && visible(self.page, self.geo, x)) {
                        let t = self.inline(caption);
                        if !t.is_empty() { self.out.push_str(&t); self.block_sep(); }
                    }
                    for (i, (_, slots)) in table::rows(doc, c).into_iter().enumerate() {
                        let cells: Vec<String> = slots.into_iter().map(|slot| match slot {
                            Slot::Cell(x) => clip_text(&self.inline(x).replace('|', "/"), 240),
                            // Its text only: a second ref would be a second link.
                            Slot::Above(x) => {
                                let text = crate::ax::content_text(self.page, x);
                                if text.is_empty() { text } else { format!("{} {}", table::ABOVE, esc_md(&clip_text(&text, 60).replace('|', "/"))) }
                            }
                            Slot::Left => table::LEFT.to_string(),
                            Slot::Empty => String::new(),
                        }).collect();
                        if cells.is_empty() {
                            continue;
                        }
                        self.out.push_str(&format!("| {} |\n", cells.join(" | ")));
                        if i == 0 {
                            self.out.push_str(&format!("|{}\n", " --- |".repeat(cells.len())));
                        }
                    }
                    self.block_sep();
                }
                "hr" => {
                    self.block_sep();
                    self.out.push_str("---");
                    self.block_sep();
                }
                "img" => {
                    if let Some(alt) = el.attr("alt").filter(|a| !a.trim().is_empty()) {
                        self.block_sep();
                        self.out.push_str(&format!("![{}]", esc_md(alt.trim())));
                        self.block_sep();
                    }
                }
                "figcaption" => {
                    let t = self.inline(c);
                    if !t.is_empty() {
                        self.block_sep();
                        self.out.push_str(&format!("*{t}*"));
                        self.block_sep();
                    }
                }
                "a" | "strong" | "b" | "em" | "i" | "code" | "span" | "small" | "time" | "abbr" | "mark" | "label" | "cite" | "q" | "sup" | "sub" | "br" => {
                    // Into the text already there: whether a boundary is
                    // needed can depend on it.
                    let mut line = std::mem::take(&mut self.out);
                    let line_start = line.is_empty() || line.ends_with('\n');
                    let from = line.len();
                    self.inline_one(c, &mut line);
                    if self.links && line_start && line[from..].starts_with(' ') { line.remove(from); }
                    self.out = line;
                }
                _ => {
                    // Generic containers: recurse, separating blocks.
                    let block_like = self.page.styles.get(c).map(|st| !matches!(st.display, Display::Inline)).unwrap_or(true);
                    if block_like {
                        self.block_sep();
                    }
                    self.block(c, list_depth);
                    if block_like {
                        self.block_sep();
                    }
                }
            }
        }
    }

    /// A list and the lists in its items, at any depth.
    fn block_list(&mut self, list: NodeId, depth: usize) {
        let doc = &self.page.doc;
        let ordered = doc.is_element(list, "ol");
        let number = |n: NodeId, name: &str| doc.attr(n, name).and_then(|v| v.trim().parse::<i64>().ok());
        let mut i = number(list, "start").filter(|_| ordered).unwrap_or(1).saturating_sub(1);
        let nested = |n: NodeId| matches!(doc.tag(n), Some("ul" | "ol"));
        for li in doc.child_elements(list).collect::<Vec<_>>() {
            if !visible(self.page, self.geo, li) {
                continue;
            }
            // Old markup puts the inner list between the items.
            if nested(li) { self.block_list(li, depth + 1); continue; }
            i = number(li, "value").filter(|_| ordered).unwrap_or(i.saturating_add(1));
            let marker = if ordered { format!("{i}.") } else { "-".to_string() };
            let indent = "  ".repeat(depth);
            if !self.has_block_child(li) {
                let t = self.inline(li);
                if !t.is_empty() {
                    self.out.push_str(&format!("{indent}{marker} {t}\n"));
                }
                continue;
            }
            // Inline part first, nested lists after.
            let mut head = String::new();
            for c in doc.flat_children(li) {
                if nested(c) { continue; }
                if let Some(t) = doc.text(c) {
                    head.push_str(&esc_md(t));
                } else if doc.element(c).is_some() && visible(self.page, self.geo, c) {
                    self.inline_one(c, &mut head);
                }
            }
            let head = clean_inline(&head);
            self.out.push_str(&format!("{indent}{marker} {head}\n"));
            for c in doc.child_elements(li).filter(|&c| nested(c)).collect::<Vec<_>>() {
                if visible(self.page, self.geo, c) { self.block_list(c, depth + 1); }
            }
        }
    }

    /// Inline conversion of a single element (including itself).
    fn inline_one(&mut self, n: NodeId, s: &mut String) {
        let doc = &self.page.doc;
        let Some(el) = doc.element(n) else { return };
        let link = el.tag == "a" && el.attr("href").is_some();
        if link && self.omit_citation(n) { return; }
        let (before, after) = self.apart(n);
        if before { s.push(SOFT); }
        match el.tag.as_str() {
            "a" if link && self.links => {
                let mut raw = String::new();
                self.inline_into(n, &mut raw);
                let text = clean_inline(&raw);
                let close = if text.is_empty() { String::new() } else { format!("](@e{})", self.refs.assign(self.frame, n, "link", &text)) };
                // Two links with nothing between them (a pager, tags).
                let after_link = s.strip_suffix(')').is_some_and(|t| t.trim_end_matches(|ch: char| ch.is_ascii_digit()).ends_with("](@e"));
                if after_link && !text.is_empty() { s.push(SOFT); }
                Self::wrap(&raw, &text, "[", &close, s);
            }
            "strong" | "b" => self.marked_inline(n, "**", s),
            "em" | "i" => self.marked_inline(n, "*", s),
            "code" | "kbd" | "samp" => s.push_str(&inline_code(&doc.text_content(n))),
            "br" => s.push(if self.links { ' ' } else { '\n' }),
            "img" => {
                if let Some(alt) = el.attr("alt").filter(|a| !a.trim().is_empty()) {
                    s.push_str(&format!("{SOFT}![{}]{SOFT}", prose(alt.trim())));
                }
            }
            _ => self.inline_into(n, s),
        }
        if after { s.push(SOFT); }
    }
}

/// Byline / date metadata.
fn metadata(page: &Page) -> Vec<String> {
    let doc = &page.doc;
    let mut out = Vec::new();
    let meta = |name: &str| {
        doc.descendants(Document::ROOT)
            .find(|&n| doc.is_element(n, "meta") && (doc.attr(n, "name") == Some(name) || doc.attr(n, "property") == Some(name)))
            .and_then(|n| doc.attr(n, "content"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    if let Some(a) = meta("author").or_else(|| meta("article:author").filter(|a| !a.starts_with("http"))) {
        out.push(format!("By {}", clip_text(&a, 80)));
    }
    let date = meta("article:published_time").or_else(|| meta("date")).or_else(|| {
        doc.descendants(Document::ROOT).find(|&n| doc.is_element(n, "time")).and_then(|n| doc.attr(n, "datetime").map(|s| s.to_string()))
    });
    if let Some(d) = date {
        out.push(clip_text(&d, 40));
    }
    out
}

/// Visible articles in what `read` returns, those inside another not counted.
/// An article read by itself has none: the ones inside are its comments.
pub fn articles(page: &Page, root: Option<NodeId>) -> usize {
    let doc = &page.doc;
    let article = |n: NodeId| doc.is_element(n, "article") || doc.attr(n, "role") == Some("article");
    let Some(root) = root.or_else(|| main_content(page)).or_else(|| doc.body()) else { return 0 };
    let mut count = 0;
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n != root && (omitted_block(doc, n) || !subtree_visible(page, n)) { continue; }
        if article(n) { count += 1; } else { stack.extend(doc.child_elements(n)); }
    }
    count
}

/// One element's content as Markdown. For a heading, its section.
pub fn read_subtree(page: &Page, refs: &mut RefMap, frame: usize, root: NodeId) -> String {
    read_subtree_with_options(page, refs, frame, root, true, false)
}

pub fn read_subtree_with_options(page: &Page, refs: &mut RefMap, frame: usize, root: NodeId, links: bool, cites: bool) -> String {
    let geo = GeoMap::build(page);
    let mut md = Md { page, geo: &geo, refs, frame, links, cites, omit_root_text: None, out: String::new() };
    if page.doc.is_element(root, "a") && md.omit_citation(root) { return String::new(); }
    if let Some(level) = heading_level(&page.doc, root) {
        // A heading stands for its section: alone it says nothing its ref did
        // not say already.
        let title = md.inline(root);
        md.out.push_str(&format!("{} {title}\n\n", "#".repeat(level.into())));
        md.blocks(root, section(&page.doc, root, level), 0);
        return clean_blocks(&md.out);
    }
    md.block(root, 0);
    clean_blocks(&md.out)
}

fn heading_level(doc: &Document, n: NodeId) -> Option<u8> {
    match doc.tag(n)? {
        "h1" => Some(1), "h2" => Some(2), "h3" => Some(3), "h4" => Some(4), "h5" => Some(5), "h6" => Some(6),
        _ if doc.attr(n, "role") == Some("heading") => Some(doc.attr(n, "aria-level").and_then(|l| l.trim().parse().ok()).unwrap_or(2).clamp(1, 6)),
        _ => None,
    }
}

/// The nodes after a heading that belong to it: up to the next heading of its
/// level or above, or the end of the element that holds the section. A
/// heading in a wrapper of its own is followed by what is after the wrapper.
fn section(doc: &Document, heading: NodeId, level: u8) -> Vec<NodeId> {
    let ends = |n: NodeId| heading_level(doc, n).is_some_and(|l| l <= level);
    let mut nodes = Vec::new();
    let mut cur = heading;
    while let Some(parent) = doc.parent(cur) {
        let siblings = doc.flat_children(parent);
        let Some(at) = siblings.iter().position(|&n| n == cur) else { break };
        let mut found = false;
        for &n in &siblings[at + 1..] {
            if ends(n) || doc.descendants(n).any(ends) { return nodes; }
            // An edit link or an anchor beside the title is not the section.
            found |= match doc.tag(n) {
                Some("script" | "style" | "template" | "a" | "span" | "button" | "small" | "br") | None => false,
                Some(_) => doc.descendants(n).any(|d| doc.text(d).is_some_and(|t| !t.trim().is_empty())),
            };
            nodes.push(n);
        }
        if found || matches!(doc.tag(parent), None | Some("body" | "main" | "article" | "section" | "aside" | "td" | "li" | "dialog")) { break; }
        cur = parent;
    }
    nodes
}

/// The visible words after a heading, up to the next heading of any level, to
/// an element of `stop` or to `max` characters (then it ends in `…`).
pub(crate) fn section_excerpt(page: &Page, geo: &GeoMap, heading: NodeId, stop: &std::collections::HashSet<NodeId>, max: usize) -> String {
    /// False: the excerpt ends here.
    fn walk(page: &Page, geo: &GeoMap, n: NodeId, stop: &std::collections::HashSet<NodeId>, max: usize, out: &mut String) -> bool {
        let doc = &page.doc;
        if let Some(text) = doc.text(n) {
            out.push_str(text);
            return out.len() <= max.saturating_mul(8);
        }
        if stop.contains(&n) || heading_level(doc, n).is_some() { return false; }
        if doc.element(n).is_none() || omitted_block(doc, n) || !visible(page, geo, n) { return true; }
        let inline = page.styles.get(n).is_some_and(|s| matches!(s.display, Display::Inline | Display::Contents)) && !doc.is_element(n, "br");
        if !inline { out.push(' '); }
        let more = doc.flat_children(n).into_iter().all(|c| walk(page, geo, c, stop, max, out));
        if !inline { out.push(' '); }
        more
    }
    let Some(level) = heading_level(&page.doc, heading) else { return String::new() };
    let mut out = String::new();
    for n in section(&page.doc, heading, level) {
        if !walk(page, geo, n, stop, max, &mut out) { break; }
    }
    clip_text(prose(&out).trim(), max)
}

/// Main content as Markdown.
pub fn read(page: &Page, refs: &mut RefMap, frame: usize) -> String {
    read_with_options(page, refs, frame, true, false)
}

/// A frameset is a document composed of child documents rather than prose in
/// its own body. Preserve document/frame order and assign links to each actual
/// child context so refs remain usable by actions. Ordinary article reads keep
/// their existing readability exclusions.
pub(crate) fn read_frameset_with_options(frames: &[crate::ax::FrameView<'_>], refs: &mut RefMap, root: usize, links: bool, cites: bool) -> String {
    fn visit(frames: &[crate::ax::FrameView<'_>], refs: &mut RefMap, frame: usize, links: bool, cites: bool, seen: &mut [bool], out: &mut String) {
        let Some(view) = frames.get(frame) else { return };
        if seen[frame] { return; }
        seen[frame] = true;
        if !body_visible(view.page) { return; }
        let is_frameset = view.page.doc.body().is_some_and(|body| view.page.doc.is_element(body, "frameset"));
        if is_frameset {
            for &(node, child) in &view.children {
                let label = view.page.doc.attr(node,"title").or_else(|| view.page.doc.attr(node,"name")).unwrap_or("frame");
                out.push_str(&format!("## Frame: {}\n\n", esc_md(label)));
                visit(frames, refs, child, links, cites, seen, out);
            }
        } else {
            out.push_str(&read_with_options(view.page, refs, frame, links, cites));
            out.push_str("\n\n");
        }
    }
    let mut out = String::new();
    if let Some(view) = frames.get(root) {
        if !body_visible(view.page) { return out; }
        if !view.page.title.trim().is_empty() { out.push_str(&format!("# {}\n\n", esc_md(view.page.title.trim()))); }
    }
    visit(frames, refs, root, links, cites, &mut vec![false;frames.len()], &mut out);
    clean_blocks(&out)
}

pub fn read_with_options(page: &Page, refs: &mut RefMap, frame: usize, links: bool, cites: bool) -> String {
    if !body_visible(page) { return String::new(); }
    let geo = GeoMap::build(page);
    let doc = &page.doc;
    let root = main_content(page).or_else(|| doc.body()).unwrap_or(Document::ROOT);
    let omit_root_text = if doc.element(root).is_some() && !style_visible(page, root) { Some(root) } else { None };
    let mut md = Md { page, geo: &geo, refs, frame, links, cites, omit_root_text, out: String::new() };
    md.block(root, 0);
    let body = clean_blocks(&md.out);
    let mut out = String::new();
    let title = page.title.trim();
    if !body.starts_with("# ") && !title.is_empty() {
        out.push_str(&format!("# {}\n\n", clean_inline(&esc_md(title))));
    }
    let meta = metadata(page);
    if !meta.is_empty() {
        out.push_str(&format!("_{}_\n\n", clean_inline(&esc_md(&meta.join(" · ")))));
    }
    out.push_str(&body);
    out
}

#[cfg(test)]
mod tests {
    use super::{clean_blocks,clean_inline,inline_code};
    #[test]
    fn prose_cleanup_preserves_markdown_links_and_code_contents(){
        assert_eq!(clean_inline("  A\u{a0}\u{a0} [link](@e12) , **bold** ; `x  , y` . ( tail )  "),"A [link](@e12) , **bold** ; `x  , y` . ( tail )");
        assert_eq!(clean_inline("a\u{FDD0}. b\u{FDD0} , c\u{FDD0}d\u{FDD0}`e`\u{FDD0}) \u{FDD0}"),"a. b , c d `e`)");
        assert_eq!(clean_inline(&inline_code("`a  b`")),"`` `a  b` ``");
        assert_eq!(inline_code(" a "),"`  a  `");
        assert_eq!(inline_code("   "),"`   `");
        assert_eq!(inline_code(""),"");
        assert_eq!(clean_blocks("- one  , two\n  - nested   item\n\n\nend"),"- one , two\n  - nested item\n\nend");
        assert_eq!(clean_blocks("before `a  \n\n b  ` , after ."),"before `a  \n\n b  ` , after .");
    }
}
