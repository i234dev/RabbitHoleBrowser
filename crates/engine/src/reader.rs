//! Reader mode: a readability-style extractor.
//!
//! [`extract`] takes a parsed document and returns the main article as a
//! small, clean HTML subset ([`Article::content_html`]) plus metadata. It
//! works on the DOM only (no styles, no layout), so it is usable by the GUI
//! and by the headless CLI alike. The heuristic is a simplified version of
//! the well-known "readability" family: paragraph-like blocks are scored by
//! text length and commas, the score is propagated to their ancestors, the
//! best container (and its qualifying siblings) is kept and cleaned. It is a
//! heuristic and will misjudge some pages; see `docs/reader-mode.md`.

use rabbithole_dom::{Document, NodeId};
use rabbithole_net::Url;
use std::collections::HashMap;

/// Deepest nesting the extractor follows (guards the recursion).
const MAX_DEPTH: usize = 160;
/// Less cleaned text than this and the page is not treated as an article.
const MIN_TEXT_CHARS: usize = 200;

/// An extracted article.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Article {
    pub title: String,
    pub byline: Option<String>,
    pub site_name: Option<String>,
    /// Publish date as found in the page (ISO date when it looks like one).
    pub published: Option<String>,
    /// Absolute URL of the lead image (only when the content does not show it).
    pub lead_image: Option<String>,
    /// Cleaned content: only `p h2-h6 ul ol li blockquote pre code figure
    /// figcaption img a em strong br table thead tbody tr td th`, with just
    /// `href`/`src`/`alt`/`title` attributes. Everything else is escaped.
    pub content_html: String,
    /// Characters of text in the content.
    pub text_len: usize,
}

// ------------------------------------------------------------- hint tables

const NEGATIVE_PREFIXES: &[&str] = &[
    "comment",
    "sidebar",
    "advert",
    "promo",
    "cookie",
    "newsletter",
    "subscri",
    "breadcrumb",
    "related",
    "sponsor",
    "social",
    "share",
    "popup",
    "modal",
    "masthead",
    "footer",
    "nav",
    "menu",
    "widget",
    "toolbar",
    "outbrain",
    "taboola",
    "recommend",
    "pagination",
    "pager",
    "skip",
];
const NEGATIVE_EXACT: &[&str] = &[
    "ad",
    "ads",
    "adv",
    "aside",
    "rail",
    "sharetools",
    "disqus",
    "hidden",
    "banner-ad",
];
const POSITIVE_PREFIXES: &[&str] = &[
    "article", "entry", "post", "story", "content", "body", "text", "main", "hentry", "blog",
    "prose",
];
/// Positive hints strong enough to keep an element despite a negative hint.
const STRONG_POSITIVE: &[&str] = &["article", "articlebody", "main", "hentry"];

fn tokens(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

fn hint_tokens(doc: &Document, n: NodeId) -> Vec<String> {
    let mut t = Vec::new();
    for attr in ["class", "id"] {
        if let Some(v) = doc.attr(n, attr) {
            t.extend(tokens(v));
        }
    }
    t
}

fn is_negative(t: &str) -> bool {
    NEGATIVE_EXACT.contains(&t) || NEGATIVE_PREFIXES.iter().any(|p| t.starts_with(p))
}

fn is_positive(t: &str) -> bool {
    POSITIVE_PREFIXES.iter().any(|p| t.starts_with(p))
}

/// Class/id weight: +25 for a positive hint, -25 for a negative one (each
/// of `class` and `id` counted separately).
fn class_weight(doc: &Document, n: NodeId) -> f32 {
    let mut w = 0.0;
    for attr in ["class", "id"] {
        if let Some(v) = doc.attr(n, attr) {
            let t = tokens(v);
            if t.iter().any(|x| is_negative(x)) {
                w -= 25.0;
            }
            if t.iter().any(|x| is_positive(x)) {
                w += 25.0;
            }
        }
    }
    w
}

// ------------------------------------------------------------------ text

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_dropped_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script"
            | "style"
            | "noscript"
            | "template"
            | "nav"
            | "aside"
            | "footer"
            | "header"
            | "form"
            | "iframe"
            | "frame"
            | "frameset"
            | "svg"
            | "math"
            | "button"
            | "select"
            | "input"
            | "textarea"
            | "object"
            | "embed"
            | "dialog"
            | "link"
            | "meta"
            | "canvas"
            | "audio"
            | "video"
            | "map"
            | "head"
            | "title"
            | "label"
            | "menu"
            | "datalist"
            | "fieldset"
    )
}

fn is_hidden(doc: &Document, n: NodeId) -> bool {
    if doc.attr(n, "hidden").is_some() || doc.attr(n, "aria-hidden") == Some("true") {
        return true;
    }
    if let Some(style) = doc.attr(n, "style") {
        let s: String = style
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        if s.contains("display:none") || s.contains("visibility:hidden") {
            return true;
        }
    }
    false
}

/// Text of a subtree without script/style/template content, whitespace
/// collapsed.
fn inner_text(doc: &Document, n: NodeId) -> String {
    let mut out = String::new();
    gather_text(doc, n, &mut out, 0);
    collapse(&out)
}

fn gather_text(doc: &Document, n: NodeId, out: &mut String, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    if let Some(t) = doc.text(n) {
        out.push_str(t);
        return;
    }
    if let Some(tag) = doc.tag(n) {
        if matches!(tag, "script" | "style" | "noscript" | "template") {
            return;
        }
        if tag == "br" {
            out.push(' ');
        }
    }
    for c in doc.children(n) {
        gather_text(doc, c, out, depth + 1);
    }
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

/// Share of the text that sits inside links (same-page `#` links weigh 0.3).
fn link_density(doc: &Document, n: NodeId) -> f32 {
    let total = char_len(&inner_text(doc, n));
    if total == 0 {
        return 0.0;
    }
    let mut linked = 0.0f32;
    for d in doc.descendants(n) {
        if doc.is_element(d, "a") {
            // Count outermost links only.
            let nested = doc
                .ancestor_or_self(doc.parent(d).unwrap_or(d), |x| {
                    x != n && doc.is_element(x, "a")
                })
                .is_some();
            if nested {
                continue;
            }
            let w = if doc
                .attr(d, "href")
                .map(|h| h.starts_with('#'))
                .unwrap_or(false)
            {
                0.3
            } else {
                1.0
            };
            linked += w * char_len(&inner_text(doc, d)) as f32;
        }
    }
    (linked / total as f32).min(1.0)
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "div"
            | "p"
            | "section"
            | "article"
            | "main"
            | "ul"
            | "ol"
            | "li"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "blockquote"
            | "pre"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "figure"
            | "figcaption"
            | "dl"
            | "dt"
            | "dd"
            | "hr"
            | "details"
            | "summary"
            | "center"
            | "address"
            | "body"
    )
}

// ----------------------------------------------------------- removal rules

fn looks_like_byline(doc: &Document, n: NodeId) -> bool {
    let el = match doc.element(n) {
        Some(e) => e,
        None => return false,
    };
    let rel = el
        .attr("rel")
        .map(|r| {
            r.split_whitespace()
                .any(|x| x.eq_ignore_ascii_case("author"))
        })
        .unwrap_or(false);
    let prop = el
        .attr("itemprop")
        .map(|p| p.split_whitespace().any(|x| x == "author"))
        .unwrap_or(false);
    let cls = hint_tokens(doc, n)
        .iter()
        .any(|t| t == "byline" || t == "dateline" || t == "author" || t == "authors");
    if !(rel || prop || cls) {
        return false;
    }
    let len = char_len(&inner_text(doc, n));
    len > 0 && len < 100
}

/// Whether the element (with its whole subtree) is left out of the article.
fn is_removed(doc: &Document, n: NodeId) -> bool {
    let Some(el) = doc.element(n) else {
        return false;
    };
    let tag = el.tag.as_str();
    if tag == "body" || tag == "html" {
        return false;
    }
    if is_dropped_tag(tag) || is_hidden(doc, n) {
        return true;
    }
    if let Some(role) = el.attr("role") {
        if matches!(
            role,
            "navigation"
                | "banner"
                | "complementary"
                | "contentinfo"
                | "search"
                | "dialog"
                | "alertdialog"
                | "menu"
                | "menubar"
        ) {
            return true;
        }
    }
    if matches!(tag, "article" | "main" | "a") {
        return false;
    }
    let t = hint_tokens(doc, n);
    if t.iter().any(|x| is_negative(x)) && !t.iter().any(|x| STRONG_POSITIVE.contains(&x.as_str()))
    {
        return true;
    }
    false
}

/// Removed itself or inside a removed element.
fn in_removed(doc: &Document, n: NodeId) -> bool {
    let mut cur = Some(n);
    while let Some(c) = cur {
        if is_removed(doc, c) {
            return true;
        }
        cur = doc.parent(c);
    }
    false
}

// ------------------------------------------------------------------ scoring

fn base_score(tag: &str) -> f32 {
    match tag {
        "div" => 5.0,
        "pre" | "td" | "blockquote" => 3.0,
        "address" | "ol" | "ul" | "dl" | "dd" | "dt" | "li" | "form" => -3.0,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "th" => -5.0,
        _ => 0.0,
    }
}

fn is_paragraph_like(doc: &Document, n: NodeId, tag: &str) -> bool {
    match tag {
        "p" | "pre" | "td" | "blockquote" => true,
        // A div whose children are all inline holds loose text.
        "div" | "section" => !doc
            .child_elements(n)
            .any(|c| doc.tag(c).map(is_block_tag).unwrap_or(false)),
        _ => false,
    }
}

fn score_walk(doc: &Document, n: NodeId, scores: &mut HashMap<NodeId, f32>, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    for c in doc.child_elements(n).collect::<Vec<_>>() {
        if is_removed(doc, c) {
            continue;
        }
        let tag = doc.tag(c).unwrap_or("");
        if is_paragraph_like(doc, c, tag) {
            let text = inner_text(doc, c);
            let len = char_len(&text);
            if len >= 25 {
                let points = 1.0
                    + text.matches([',', '，', '、']).count() as f32
                    + (len / 100).min(3) as f32;
                let mut anc = doc.parent(c);
                let mut level = 0usize;
                while let Some(a) = anc {
                    if level >= 5 || doc.element(a).is_none() || doc.is_element(a, "html") {
                        break;
                    }
                    let atag = doc.tag(a).unwrap_or("");
                    let entry = scores
                        .entry(a)
                        .or_insert_with(|| base_score(atag) + class_weight(doc, a));
                    let divider = match level {
                        0 => 1.0,
                        1 => 2.0,
                        l => l as f32 * 3.0,
                    };
                    *entry += points / divider;
                    anc = doc.parent(a);
                    level += 1;
                }
            }
        }
        score_walk(doc, c, scores, depth + 1);
    }
}

/// The best container for the article (scored), plus siblings to include.
fn pick_scored(doc: &Document, body: NodeId) -> Vec<NodeId> {
    let mut scores = HashMap::new();
    score_walk(doc, body, &mut scores, 0);
    for (n, s) in scores.iter_mut() {
        *s *= 1.0 - link_density(doc, *n);
    }
    // Deterministic: highest score, earliest in the document on ties.
    let order: HashMap<NodeId, usize> = doc
        .descendants(body)
        .enumerate()
        .map(|(i, n)| (n, i))
        .collect();
    let mut best: Option<(NodeId, f32)> = None;
    for (&n, &s) in scores.iter() {
        let better = match best {
            None => true,
            Some((bn, bs)) => s > bs || (s == bs && order.get(&n) < order.get(&bn)),
        };
        if better {
            best = Some((n, s));
        }
    }
    // No paragraph-like block at all: nothing to read.
    let Some((mut top, mut top_score)) = best else {
        return Vec::new();
    };
    // Climb to a parent that gathers more than its best child.
    let mut last = top_score;
    let threshold = last / 3.0;
    let mut cur = top;
    while let Some(p) = doc.parent(cur) {
        if doc.is_element(p, "body") || doc.element(p).is_none() {
            break;
        }
        let Some(&ps) = scores.get(&p) else {
            cur = p;
            continue;
        };
        if ps < threshold {
            break;
        }
        if ps > last {
            top = p;
            top_score = ps;
            break;
        }
        last = ps;
        cur = p;
    }
    // Qualifying siblings.
    let Some(parent) = doc.parent(top) else {
        return vec![top];
    };
    if doc.is_element(parent, "html") {
        return vec![top];
    }
    let sibling_threshold = (top_score * 0.2).max(10.0);
    let top_class = doc.attr(top, "class").unwrap_or("").trim().to_string();
    let mut out = Vec::new();
    for s in doc.child_elements(parent).collect::<Vec<_>>() {
        if is_removed(doc, s) {
            continue;
        }
        if s == top {
            out.push(s);
            continue;
        }
        let mut bonus = 0.0;
        if !top_class.is_empty() && doc.attr(s, "class").map(str::trim) == Some(top_class.as_str())
        {
            bonus = top_score * 0.2;
        }
        if scores
            .get(&s)
            .map(|v| v + bonus >= sibling_threshold)
            .unwrap_or(false)
        {
            out.push(s);
        } else if doc.is_element(s, "p") {
            let text = inner_text(doc, s);
            let len = char_len(&text);
            let ld = link_density(doc, s);
            if (len > 80 && ld < 0.25) || (len > 0 && len <= 80 && ld == 0.0 && text.contains(". "))
            {
                out.push(s);
            }
        }
    }
    if out.is_empty() {
        out.push(top);
    }
    out
}

fn rich(doc: &Document, n: NodeId) -> bool {
    char_len(&inner_text(doc, n)) >= 400 && link_density(doc, n) < 0.5
}

/// Prefer explicit semantic containers when exactly one is present and rich.
fn pick_semantic(doc: &Document, body: NodeId) -> Option<NodeId> {
    let live = |tag: Option<&str>, prop: Option<&str>| -> Vec<NodeId> {
        doc.descendants(body)
            .filter(|&n| {
                tag.map(|t| doc.is_element(n, t)).unwrap_or(false)
                    || prop
                        .map(|p| doc.attr(n, "itemprop") == Some(p))
                        .unwrap_or(false)
            })
            .filter(|&n| !in_removed(doc, n))
            .collect()
    };
    let bodies = live(None, Some("articleBody"));
    if let Some(&b) = bodies.first() {
        if rich(doc, b) {
            return Some(b);
        }
    }
    let articles = live(Some("article"), None);
    if articles.len() == 1 && rich(doc, articles[0]) {
        return Some(articles[0]);
    }
    let mains = live(Some("main"), None);
    if mains.len() == 1 && rich(doc, mains[0]) {
        // A single <article> inside <main> is the better pick.
        let inner: Vec<NodeId> = doc
            .descendants(mains[0])
            .filter(|&n| doc.is_element(n, "article") && !in_removed(doc, n))
            .collect();
        if inner.len() == 1 && rich(doc, inner[0]) {
            return Some(inner[0]);
        }
        return Some(mains[0]);
    }
    None
}

// ---------------------------------------------------------------- metadata

fn meta(doc: &Document, keys: &[&str]) -> Option<String> {
    for n in doc.descendants(Document::ROOT) {
        if !doc.is_element(n, "meta") {
            continue;
        }
        let key = doc
            .attr(n, "property")
            .or_else(|| doc.attr(n, "name"))
            .or_else(|| doc.attr(n, "itemprop"));
        let Some(key) = key else { continue };
        let key = key.to_ascii_lowercase();
        if keys.iter().any(|k| *k == key) {
            if let Some(v) = doc.attr(n, "content") {
                let v = collapse(v);
                if !v.is_empty() {
                    return Some(v);
                }
            }
        }
    }
    None
}

const TITLE_SEPARATORS: &[&str] = &[" | ", " - ", " – ", " — ", " :: ", " » ", " · "];

fn find_title(doc: &Document) -> String {
    if let Some(t) = meta(doc, &["og:title", "twitter:title"]) {
        return t;
    }
    let doc_title = doc.title().map(|t| collapse(&t)).unwrap_or_default();
    let h1 = doc
        .descendants(Document::ROOT)
        .filter(|&n| doc.is_element(n, "h1") && !in_removed(doc, n))
        .map(|n| inner_text(doc, n))
        .find(|t| (5..=200).contains(&char_len(t)));
    let has_sep = TITLE_SEPARATORS.iter().any(|s| doc_title.contains(s));
    if doc_title.is_empty() {
        return h1.unwrap_or_default();
    }
    if has_sep {
        if let Some(h) = h1 {
            return h;
        }
        // Keep the longest segment (the site name is usually shorter).
        let mut segs = vec![doc_title.as_str()];
        for s in TITLE_SEPARATORS {
            segs = segs.into_iter().flat_map(|x| x.split(s)).collect();
        }
        if let Some(best) = segs.into_iter().max_by_key(|s| char_len(s)) {
            return best.trim().to_string();
        }
    }
    doc_title
}

fn find_byline(doc: &Document) -> Option<String> {
    if let Some(a) = meta(
        doc,
        &[
            "author",
            "article:author",
            "dc.creator",
            "byl",
            "twitter:creator",
            "parsely-author",
        ],
    ) {
        if !a.starts_with("http://") && !a.starts_with("https://") && char_len(&a) < 100 {
            return Some(a);
        }
    }
    for n in doc.descendants(Document::ROOT) {
        if doc.element(n).is_some()
            && !doc.is_element(n, "meta")
            && !doc.is_element(n, "link")
            && looks_like_byline(doc, n)
            && !in_removed_ignoring_byline(doc, n)
        {
            let t = inner_text(doc, n);
            let t = strip_by(&t);
            if !t.is_empty() {
                return Some(t);
            }
        }
    }
    None
}

/// `in_removed` for byline candidates: a byline may sit in a `header`, which
/// is otherwise dropped.
fn in_removed_ignoring_byline(doc: &Document, n: NodeId) -> bool {
    let mut cur = Some(n);
    while let Some(c) = cur {
        if is_hidden(doc, c) {
            return true;
        }
        if let Some(tag) = doc.tag(c) {
            if matches!(
                tag,
                "script" | "style" | "template" | "nav" | "aside" | "footer" | "form"
            ) {
                return true;
            }
        }
        cur = doc.parent(c);
    }
    false
}

fn strip_by(s: &str) -> String {
    let t = s.trim();
    let lower = t.to_ascii_lowercase();
    let t = if lower.starts_with("by ") { &t[3..] } else { t };
    t.trim_matches(|c: char| c.is_whitespace() || c == ',' || c == '|' || c == '-')
        .to_string()
}

fn find_published(doc: &Document) -> Option<String> {
    if let Some(v) = meta(
        doc,
        &[
            "article:published_time",
            "og:article:published_time",
            "datepublished",
            "date",
            "dc.date",
            "dc.date.issued",
            "pubdate",
            "publishdate",
        ],
    ) {
        return Some(short_date(&v));
    }
    for n in doc.descendants(Document::ROOT) {
        if doc.is_element(n, "time") && !in_removed_ignoring_byline(doc, n) {
            if let Some(d) = doc.attr(n, "datetime") {
                let d = d.trim();
                if !d.is_empty() {
                    return Some(short_date(d));
                }
            }
        }
    }
    None
}

fn short_date(s: &str) -> String {
    let b = s.as_bytes();
    let iso = b.len() >= 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit);
    if iso {
        s[..10].to_string()
    } else {
        s.chars().take(40).collect()
    }
}

fn resolve(base: &Url, reference: &str) -> Option<String> {
    let r = reference.trim();
    if r.is_empty() {
        return None;
    }
    let u = base.join(r)?;
    // Only a local article may point at local files.
    (matches!(u.scheme.as_str(), "http" | "https") || u.scheme == "file" && base.scheme == "file").then(|| u.to_string())
}

fn site_name(doc: &Document, base: &Url) -> Option<String> {
    meta(doc, &["og:site_name", "application-name"]).or_else(|| {
        if base.host.is_empty() {
            None
        } else {
            Some(base.host.trim_start_matches("www.").to_string())
        }
    })
}

// ---------------------------------------------------------------- rendering

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

struct Renderer<'a> {
    doc: &'a Document,
    base: &'a Url,
    title: String,
    images: Vec<String>,
    chars: usize,
}

impl<'a> Renderer<'a> {
    fn img(&mut self, n: NodeId) -> String {
        let doc = self.doc;
        let small = |a: &str| {
            doc.attr(n, a)
                .and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok())
                .map(|v| v <= 3.0)
                .unwrap_or(false)
        };
        if small("width") || small("height") {
            return String::new();
        }
        let mut src = doc.attr(n, "src").map(str::trim).unwrap_or("").to_string();
        if src.is_empty() || src.starts_with("data:") {
            for a in ["data-src", "data-lazy-src", "data-original"] {
                if let Some(v) = doc.attr(n, a).map(str::trim).filter(|v| !v.is_empty()) {
                    src = v.to_string();
                    break;
                }
            }
        }
        if src.is_empty() || src.starts_with("data:") {
            if let Some(set) = doc.attr(n, "srcset").or_else(|| doc.attr(n, "data-srcset")) {
                // Last candidate: the largest by convention.
                if let Some(last) = set
                    .split(',')
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .last()
                {
                    src = last.split_whitespace().next().unwrap_or("").to_string();
                }
            }
        }
        let Some(abs) = resolve(self.base, &src) else {
            return String::new();
        };
        self.images.push(abs.clone());
        let mut tag = format!("<img src=\"{}\"", escape(&abs));
        if let Some(a) = doc.attr(n, "alt") {
            tag.push_str(&format!(" alt=\"{}\"", escape(&collapse(a))));
        } else {
            tag.push_str(" alt=\"\"");
        }
        if let Some(t) = doc.attr(n, "title").map(collapse).filter(|t| !t.is_empty()) {
            tag.push_str(&format!(" title=\"{}\"", escape(&t)));
        }
        tag.push('>');
        tag
    }

    fn inline(&mut self, n: NodeId, out: &mut String, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let doc = self.doc;
        if let Some(t) = doc.text(n) {
            let c = collapse(t);
            if c.is_empty() {
                if !t.is_empty() {
                    out.push(' ');
                }
                return;
            }
            if t.starts_with(char::is_whitespace) {
                out.push(' ');
            }
            out.push_str(&escape(&c));
            self.chars += char_len(&c);
            if t.ends_with(char::is_whitespace) {
                out.push(' ');
            }
            return;
        }
        let Some(tag) = doc.tag(n) else { return };
        if is_removed(doc, n) || (looks_like_byline(doc, n) && !is_block_tag(tag)) {
            return;
        }
        if tag == "time" {
            // A date alone in its container is shown in the header instead.
            let alone = doc
                .parent(n)
                .map(|p| inner_text(doc, p) == inner_text(doc, n))
                .unwrap_or(false);
            if alone {
                return;
            }
        }
        match tag {
            "br" => out.push_str("<br>"),
            "img" => {
                let i = self.img(n);
                out.push_str(&i);
            }
            "em" | "i" | "cite" | "dfn" | "var" => self.wrap(n, "em", out, depth),
            "strong" | "b" => self.wrap(n, "strong", out, depth),
            "code" | "kbd" | "samp" | "tt" => self.wrap(n, "code", out, depth),
            "a" => {
                let href = doc.attr(n, "href").map(str::trim).filter(|h| {
                    !h.starts_with('#') && !h.to_ascii_lowercase().starts_with("javascript:")
                });
                let abs = href.and_then(|h| {
                    if h.to_ascii_lowercase().starts_with("mailto:") {
                        Some(h.to_string())
                    } else {
                        resolve(self.base, h)
                    }
                });
                match abs {
                    Some(h) => {
                        let mut inner = String::new();
                        for c in doc.children(n).collect::<Vec<_>>() {
                            self.inline(c, &mut inner, depth + 1);
                        }
                        if inner.trim().is_empty() {
                            return;
                        }
                        out.push_str(&format!("<a href=\"{}\">{}</a>", escape(&h), inner));
                    }
                    None => {
                        for c in doc.children(n).collect::<Vec<_>>() {
                            self.inline(c, out, depth + 1);
                        }
                    }
                }
            }
            _ => {
                for c in doc.children(n).collect::<Vec<_>>() {
                    self.inline(c, out, depth + 1);
                }
            }
        }
    }

    fn wrap(&mut self, n: NodeId, tag: &str, out: &mut String, depth: usize) {
        let mut inner = String::new();
        for c in self.doc.children(n).collect::<Vec<_>>() {
            self.inline(c, &mut inner, depth + 1);
        }
        if !inner.trim().is_empty() {
            out.push_str(&format!("<{tag}>{inner}</{tag}>"));
        }
    }

    fn flush(run: &mut String, out: &mut String, wrap_p: bool) {
        let t = run.trim();
        let has_content =
            !t.is_empty() && (t.contains("<img") || t.replace("<br>", "").trim().len() > 0);
        if has_content {
            // Trim stray <br> at the ends.
            let mut t = t;
            while let Some(s) = t.strip_prefix("<br>") {
                t = s.trim_start();
            }
            while let Some(s) = t.strip_suffix("<br>") {
                t = s.trim_end();
            }
            if wrap_p {
                out.push_str(&format!("<p>{t}</p>"));
            } else {
                out.push_str(t);
            }
        }
        run.clear();
    }

    /// Children of a container: loose inline runs become paragraphs (or stay
    /// raw when `wrap_p` is false), block children are handled in turn.
    fn blocks(&mut self, parent: NodeId, out: &mut String, wrap_p: bool, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let doc = self.doc;
        let mut run = String::new();
        for c in doc.children(parent).collect::<Vec<_>>() {
            let block = doc.tag(c).map(is_block_tag).unwrap_or(false);
            if block && !is_removed(doc, c) {
                Self::flush(&mut run, out, wrap_p);
                self.block(c, out, depth + 1);
            } else if !block {
                self.inline(c, &mut run, depth + 1);
            }
        }
        Self::flush(&mut run, out, wrap_p);
    }

    fn inline_children(&mut self, n: NodeId, depth: usize) -> String {
        let mut s = String::new();
        for c in self.doc.children(n).collect::<Vec<_>>() {
            self.inline(c, &mut s, depth + 1);
        }
        s
    }

    fn low_quality(&self, n: NodeId, max_chars: usize) -> bool {
        let len = char_len(&inner_text(self.doc, n));
        link_density(self.doc, n) > 0.5 && len < max_chars
    }

    fn block(&mut self, n: NodeId, out: &mut String, depth: usize) {
        let doc = self.doc;
        let Some(tag) = doc.tag(n) else { return };
        if looks_like_byline(doc, n) {
            return;
        }
        match tag {
            "p" | "dt" | "dd" | "address" | "summary" => {
                let mut run = self.inline_children(n, depth);
                if tag == "dt" {
                    run = if run.trim().is_empty() {
                        run
                    } else {
                        format!("<strong>{}</strong>", run.trim())
                    };
                }
                Self::flush(&mut run, out, true);
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let text = inner_text(doc, n);
                if text.is_empty() {
                    return;
                }
                if tag == "h1"
                    && !self.title.is_empty()
                    && (self.title == text
                        || self.title.contains(&text)
                        || text.contains(&self.title))
                {
                    return;
                }
                let level = if tag == "h1" { "h2" } else { tag };
                let inner = self.inline_children(n, depth);
                if !inner.trim().is_empty() {
                    out.push_str(&format!("<{level}>{}</{level}>", inner.trim()));
                }
            }
            "ul" | "ol" => {
                if self.low_quality(n, usize::MAX) {
                    return;
                }
                let mut items = String::new();
                for li in doc.child_elements(n).collect::<Vec<_>>() {
                    if doc.is_element(li, "li") && !is_removed(doc, li) {
                        let mut inner = String::new();
                        self.blocks(li, &mut inner, false, depth + 1);
                        if !inner.trim().is_empty() {
                            items.push_str(&format!("<li>{}</li>", inner.trim()));
                        }
                    }
                }
                if !items.is_empty() {
                    out.push_str(&format!("<{tag}>{items}</{tag}>"));
                }
            }
            "blockquote" => {
                let mut inner = String::new();
                self.blocks(n, &mut inner, true, depth);
                if !inner.trim().is_empty() {
                    out.push_str(&format!("<blockquote>{inner}</blockquote>"));
                }
            }
            "pre" => {
                let mut raw = String::new();
                for d in doc.descendants(n) {
                    if let Some(t) = doc.text(d) {
                        raw.push_str(t);
                    }
                }
                let raw = raw.trim_matches('\n');
                if !raw.trim().is_empty() {
                    self.chars += char_len(raw);
                    out.push_str(&format!("<pre>{}</pre>", escape(raw)));
                }
            }
            "figure" => {
                let mut inner = String::new();
                self.blocks(n, &mut inner, false, depth);
                if inner.contains("<img") || !inner.trim().is_empty() {
                    out.push_str(&format!("<figure>{inner}</figure>"));
                }
            }
            "figcaption" => {
                let s = self.inline_children(n, depth);
                if !s.trim().is_empty() {
                    out.push_str(&format!("<figcaption>{}</figcaption>", s.trim()));
                }
            }
            "table" => {
                if self.low_quality(n, 600) {
                    return;
                }
                let mut rows = String::new();
                self.table_rows(n, &mut rows, depth);
                if !rows.is_empty() {
                    out.push_str(&format!("<table>{rows}</table>"));
                }
            }
            "tr" | "td" | "th" | "thead" | "tbody" | "tfoot" => {
                // Stray table parts outside a table: just their content.
                self.blocks(n, out, true, depth);
            }
            "hr" => {}
            "div" | "section" | "dl" | "details" | "center" | "article" | "main" | "li"
            | "body" => {
                if matches!(tag, "div" | "section") && self.low_quality(n, 400) {
                    return;
                }
                self.blocks(n, out, true, depth);
            }
            _ => self.blocks(n, out, true, depth),
        }
    }

    fn table_rows(&mut self, n: NodeId, out: &mut String, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let doc = self.doc;
        for c in doc.child_elements(n).collect::<Vec<_>>() {
            if is_removed(doc, c) {
                continue;
            }
            match doc.tag(c).unwrap_or("") {
                "thead" | "tbody" | "tfoot" => self.table_rows(c, out, depth + 1),
                "tr" => {
                    let mut cells = String::new();
                    for cell in doc.child_elements(c).collect::<Vec<_>>() {
                        let t = doc.tag(cell).unwrap_or("");
                        if (t == "td" || t == "th") && !is_removed(doc, cell) {
                            let mut inner = String::new();
                            self.blocks(cell, &mut inner, false, depth + 1);
                            cells.push_str(&format!("<{t}>{}</{t}>", inner.trim()));
                        }
                    }
                    if !cells.is_empty() {
                        out.push_str(&format!("<tr>{cells}</tr>"));
                    }
                }
                _ => {}
            }
        }
    }
}

// --------------------------------------------------------------- public API

/// Extract the main article of `doc` (`base` resolves relative URLs).
/// `None` when no body is found or too little text remains.
pub fn extract(doc: &Document, base: &Url) -> Option<Article> {
    let body = doc.body()?;
    let title = find_title(doc);
    let roots = match pick_semantic(doc, body) {
        Some(n) => vec![n],
        None => pick_scored(doc, body),
    };
    let mut r = Renderer {
        doc,
        base,
        title: title.clone(),
        images: Vec::new(),
        chars: 0,
    };
    let mut html = String::new();
    for root in roots {
        // The container itself is rendered as a block container so that the
        // same cleaning applies to its children.
        r.blocks(root, &mut html, true, 0);
    }
    if r.chars < MIN_TEXT_CHARS {
        return None;
    }
    let lead = meta(
        doc,
        &[
            "og:image",
            "og:image:url",
            "twitter:image",
            "twitter:image:src",
            "image",
        ],
    )
    .and_then(|u| resolve(base, &u))
    .filter(|u| !r.images.iter().any(|i| i == u));
    // A lead image is shown only when the content does not start with an image.
    let lead = lead.filter(|_| !html.starts_with("<figure><img") && !html.starts_with("<p><img"));
    Some(Article {
        title,
        byline: find_byline(doc),
        site_name: site_name(doc, base),
        published: find_published(doc),
        lead_image: lead,
        content_html: html,
        text_len: r.chars,
    })
}

/// Cheap check whether the page looks like an article: at least three
/// paragraph blocks of 50+ characters (not link lists) totalling 500+
/// characters, outside navigation/sidebar/comment sections.
pub fn is_probably_readerable(doc: &Document) -> bool {
    let mut count = 0;
    let mut total = 0;
    for n in doc.descendants(Document::ROOT) {
        let Some(tag) = doc.tag(n) else { continue };
        if !matches!(tag, "p" | "pre" | "blockquote") {
            continue;
        }
        if in_removed(doc, n) {
            continue;
        }
        let len = char_len(&inner_text(doc, n));
        if len >= 50 && link_density(doc, n) < 0.5 {
            count += 1;
            total += len;
        }
    }
    count >= 3 && total >= 500
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(html: &str) -> Document {
        rabbithole_html::parse(html)
    }

    fn base() -> Url {
        Url::parse("https://news.example.com/2026/03/story.html").unwrap()
    }

    const PARA1: &str = "The city council voted on Tuesday night to approve a new budget, which includes funding for road repairs, a library extension, and a pilot programme for community gardens, after a debate that lasted well past midnight.";
    const PARA2: &str = "Residents who attended the meeting said they were pleased with the outcome, although several raised concerns about the timeline, the cost of materials, and whether the work would disturb local businesses during the summer months.";
    const PARA3: &str = "A spokesperson for the mayor's office said that construction would begin in the spring, subject to weather, and that updates would be published every month on the official website, with a public question session planned for June.";

    fn news_fixture() -> String {
        format!(
            r#"<!doctype html><html><head><title>Council approves budget | Example News</title>
<meta property="og:site_name" content="Example News">
<meta name="author" content="Jane Doe">
<meta property="article:published_time" content="2026-03-04T09:30:00Z">
<meta property="og:image" content="/img/lead.jpg">
<script>var tracking = "do not show";</script><style>.x{{color:red}}</style></head>
<body>
<header><a href="/">Example News</a> <nav><a href="/world">World</a> <a href="/sport">Sport</a></nav></header>
<div class="layout">
 <div id="sidebar"><h3>Most read</h3><ul><li><a href="/a">One</a></li><li><a href="/b">Two</a></li><li><a href="/c">Three</a></li></ul></div>
 <div class="story-body entry-content">
  <h1>Council approves budget</h1>
  <p class="byline">By Jane Doe</p>
  <p>{PARA1}</p>
  <div class="ad-slot"><p>Buy our product now, it is amazing and wonderful, truly special offer for you today only.</p></div>
  <p>{PARA2}</p>
  <h2>What happens next</h2>
  <p>{PARA3} <a href="/related/budget">Read the budget summary</a>.</p>
  <blockquote><p>"We have waited years for this," one resident said.</p></blockquote>
  <ul><li>Roads</li><li>Library</li><li>Gardens</li></ul>
 </div>
 <div id="comments" class="comments"><h3>Comments</h3><p>First! I really think that this is a very long comment which should not be part of the article at all, yes.</p></div>
</div>
<footer><p>Copyright 2026 Example News. All rights reserved, terms and conditions apply to everything here.</p></footer>
</body></html>"#
        )
    }

    #[test]
    fn news_article_keeps_body_and_drops_chrome() {
        let doc = parse(&news_fixture());
        let a = extract(&doc, &base()).expect("article");
        assert_eq!(a.title, "Council approves budget");
        assert_eq!(a.byline.as_deref(), Some("Jane Doe"));
        assert_eq!(a.site_name.as_deref(), Some("Example News"));
        assert_eq!(a.published.as_deref(), Some("2026-03-04"));
        assert_eq!(
            a.lead_image.as_deref(),
            Some("https://news.example.com/img/lead.jpg")
        );
        let h = &a.content_html;
        assert!(h.contains("approve a new budget"), "{h}");
        assert!(h.contains("Residents who attended"));
        assert!(h.contains("<h2>What happens next</h2>"));
        assert!(h.contains(
            "<a href=\"https://news.example.com/related/budget\">Read the budget summary</a>"
        ));
        assert!(h.contains("<blockquote>") && h.contains("<li>Roads</li>"));
        for junk in [
            "Most read",
            "First!",
            "Copyright",
            "tracking",
            "Buy our product",
            "World",
            "By Jane Doe",
            "<h1",
        ] {
            assert!(!h.contains(junk), "unexpected {junk:?} in {h}");
        }
        assert!(is_probably_readerable(&doc));
    }

    #[test]
    fn blog_post_with_article_element() {
        let html = format!(
            r#"<html><head><title>My week in review</title></head><body>
<div class="top"><a href="/">Home</a> | <a href="/about">About</a> | <a href="/archive">Archive</a></div>
<article itemscope><h1>My week in review</h1><time datetime="2026-02-01">1 Feb</time>
<p>{PARA1}</p><p>{PARA2}</p>
<pre>fn main() {{
    println!("a < b");
}}</pre>
<p>Some <em>emphasis</em>, some <strong>strong</strong> and <code>inline code</code>.</p><p>{PARA3}</p></article>
<div class="widget"><p>Subscribe to my newsletter and get all the latest news straight into your inbox every week.</p></div>
</body></html>"#
        );
        let doc = parse(&html);
        let a = extract(&doc, &base()).unwrap();
        assert_eq!(a.title, "My week in review");
        assert_eq!(a.published.as_deref(), Some("2026-02-01"));
        assert!(a.content_html.contains("<pre>fn main() {"));
        assert!(a.content_html.contains("a &lt; b"));
        assert!(
            a.content_html.contains("<em>emphasis</em>")
                && a.content_html.contains("<strong>strong</strong>")
                && a.content_html.contains("<code>inline code</code>")
        );
        assert!(!a.content_html.contains("newsletter") && !a.content_html.contains("Archive"));
        assert!(!a.content_html.contains("<h2>My week"));
        assert!(is_probably_readerable(&doc));
    }

    #[test]
    fn home_page_link_list_is_not_readerable() {
        let mut items = String::new();
        for i in 0..40 {
            items.push_str(&format!("<li><a href=\"/story/{i}\">Headline number {i} about something that happened today</a></li>"));
        }
        let html = format!("<html><head><title>Example News</title></head><body><h1>Example News</h1><div class=\"top-stories\"><ul>{items}</ul></div><p>Short intro.</p></body></html>");
        let doc = parse(&html);
        assert!(!is_probably_readerable(&doc));
        assert!(extract(&doc, &base()).is_none());
    }

    #[test]
    fn lead_image_figure_and_relative_urls() {
        let html = format!(
            r##"<html><head><title>Photos</title><meta property="og:image" content="https://cdn.example.com/hero.jpg"></head><body>
<main><h1>Photos from the harbour</h1>
<p>{PARA1}</p>
<figure><img src="../pics/harbour.jpg" alt="The harbour at dawn" width="800"><figcaption>The harbour at dawn.</figcaption></figure>
<p>{PARA2}</p>
<p><img src="data:image/gif;base64,R0lGOD" data-src="/pics/lazy.jpg" alt="Lazy"><img src="/t.gif" width="1" height="1"></p>
<p>{PARA3} <a href="javascript:void(0)">Do not link</a> <a href="#top">Top</a> <a href="page2.html" onclick="evil()" class="x">Next page</a></p>
</main></body></html>"##
        );
        let doc = parse(&html);
        let a = extract(&doc, &base()).unwrap();
        assert_eq!(
            a.lead_image.as_deref(),
            Some("https://cdn.example.com/hero.jpg")
        );
        let h = &a.content_html;
        assert!(h.contains("<figure><img src=\"https://news.example.com/2026/pics/harbour.jpg\" alt=\"The harbour at dawn\"><figcaption>The harbour at dawn.</figcaption></figure>"), "{h}");
        assert!(h.contains("https://news.example.com/pics/lazy.jpg"));
        assert!(
            !h.contains("t.gif")
                && !h.contains("javascript")
                && !h.contains("onclick")
                && !h.contains("class=")
        );
        assert!(h.contains("<a href=\"https://news.example.com/2026/03/page2.html\">Next page</a>"));
        assert!(h.contains("Top") && !h.contains("#top"));
    }

    #[test]
    fn content_image_equal_to_og_image_is_not_repeated() {
        let html = format!(
            r#"<html><head><title>T</title><meta property="og:image" content="/pics/a.jpg"></head><body><article><h1>Heading here</h1><p>{PARA1}</p><p><img src="/pics/a.jpg" alt=""></p><p>{PARA2}</p><p>{PARA3}</p></article></body></html>"#
        );
        let a = extract(&parse(&html), &base()).unwrap();
        assert!(a.lead_image.is_none());
    }

    #[test]
    fn output_is_escaped_and_attribute_free() {
        let html = format!(
            r#"<html><head><title>x</title></head><body><article>
<p onclick="alert(1)" style="color:red" class="a">{PARA1} &lt;script&gt;alert(1)&lt;/script&gt; Fish &amp; chips.</p>
<p>{PARA2}</p><p>{PARA3}</p><table><tr><th>Name</th><td>Value</td></tr></table></article></body></html>"#
        );
        let a = extract(&parse(&html), &base()).unwrap();
        let h = &a.content_html;
        assert!(!h.contains("onclick") && !h.contains("style=") && !h.contains("<script"));
        assert!(
            h.contains("&lt;script&gt;alert(1)&lt;/script&gt;") && h.contains("Fish &amp; chips")
        );
        assert!(
            h.contains("<table><tr><th>Name</th><td>Value</td></tr></table>"),
            "{h}"
        );
    }

    #[test]
    fn div_soup_without_article_tag() {
        let html = format!(
            r#"<html><head><title>Plain page - Some Site</title></head><body>
<div id="header"><div class="menu"><a href="/">Home</a><a href="/x">X</a></div></div>
<div id="wrapper"><div id="content"><div class="inner">{PARA1}<br><br>{PARA2}<br><br>{PARA3}</div></div>
<div id="footer">All rights reserved. This is some footer text that is rather long and should be dropped.</div></div></body></html>"#
        );
        let a = extract(&parse(&html), &base()).unwrap();
        assert!(
            a.content_html.contains("<p>") && a.content_html.contains("Residents who attended")
        );
        assert!(!a.content_html.contains("footer text"));
        assert_eq!(a.site_name.as_deref(), Some("news.example.com"));
    }
}
