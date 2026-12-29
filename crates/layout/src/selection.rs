//! The document selection over laid out text: which characters of each
//! text fragment come from which offsets of its DOM text node, and which
//! part of each fragment is selected.
//!
//! Nothing here runs unless something is selected (or the user agent maps
//! a point to a DOM position), so unselected pages pay nothing for it.

use crate::tree::{Fragment, FragmentKind, LayoutBox};
use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::{FontContext, Matrix, Rect};
use rabbithole_style::highlight::{PaintHighlights, SelectionStyles};
use rabbithole_style::{StyledTree, UserSelect};
use std::collections::HashMap;

/// Combining marks (the common blocks).
fn is_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c' | '\u{a0}')
}

/// Visit rendered text in line order. Apply the layout-only coordinate
/// system of each writing mode separately from author CSS transforms.
fn walk_text<'a>(b: &'a LayoutBox, coordinates: Option<Matrix>, visit: &mut impl FnMut(NodeId, &'a Fragment, Option<Matrix>)) {
    let coordinates = if b.is_top_layer_root() { None } else { coordinates };
    for line in &b.lines {
        for f in &line.fragments {
            if let FragmentKind::Text { src, .. } = &f.kind {
                if let Some(n) = crate::tree::text_src(*src) { visit(n, f, coordinates); }
            }
        }
    }
    let coordinates = b.child_coordinates(coordinates);
    for c in &b.children {
        walk_text(c, coordinates, visit);
    }
}

fn collect<'a>(root: &'a LayoutBox, want: &dyn Fn(NodeId) -> bool, out: &mut HashMap<NodeId, Vec<&'a Fragment>>) {
    walk_text(root, None, &mut |node, f, _| {
        if want(node) { out.entry(node).or_default().push(f); }
    });
}

/// The fragments of the text `node` in line order, each with its source
/// offsets (see [`align_fragments`]), and how many fragments were looked at:
/// those in the lines of the box that holds the text, wherever the rest of
/// the document is.
pub fn node_fragments<'a>(layout: &'a crate::tree::LayoutTree, doc: &Document, node: NodeId) -> (Vec<(&'a Fragment, Vec<u32>)>, usize) {
    fn walk<'a>(b: &'a LayoutBox, node: NodeId, around: &[NodeId], out: &mut Vec<&'a Fragment>, looked: &mut usize) {
        for f in b.lines.iter().flat_map(|l| &l.fragments) {
            *looked += 1;
            if matches!(&f.kind, FragmentKind::Text { src, .. } if crate::tree::text_src(*src) == Some(node)) { out.push(f); }
        }
        // Anonymous and generated boxes (a first letter), and those of what the text is in.
        for c in b.children.iter().filter(|c| c.pseudo.is_some() || c.node.is_none_or(|n| around.contains(&n))) {
            walk(c, node, around, out, looked);
        }
    }
    let around = crate::tree::flat_ancestors(doc, node);
    let (mut found, mut looked) = (Vec::new(), 0);
    if let (Some(b), Some(_)) = (around.iter().find_map(|&n| layout.box_of(doc, n)), doc.text(node)) {
        walk(b, node, &around, &mut found, &mut looked);
    }
    let texts: Vec<&str> = found.iter().map(|f| match &f.kind { FragmentKind::Text { text, .. } => &**text, _ => "" }).collect();
    let offsets = align_fragments(doc.text(node).unwrap_or(""), &texts);
    (found.into_iter().zip(offsets).collect(), looked)
}

/// Is `text`, as a fragment holds it, shown from right to left?
pub fn runs_leftwards(text: &str) -> bool {
    text.starts_with(crate::bidi::RLO_CH)
}

/// How long the mark is that gives a fragment its direction.
pub fn direction_mark(text: &str) -> usize {
    if text.starts_with([crate::bidi::RLO_CH, crate::bidi::LRO_CH]) { crate::bidi::RLO_CH.len_utf8() } else { 0 }
}

/// The place `advance` px behind the first letter of a fragment `width` px
/// wide, from its left edge.
pub fn from_left(text: &str, width: f32, advance: f32) -> f32 {
    if runs_leftwards(text) { width - advance } else { advance }
}

/// For each character of `text`: can the caret stand before it? (Not inside
/// a letter with its marks, a joined emoji or a flag.)
fn caret_breaks(text: &str) -> Vec<bool> {
    let mut before = None;
    let mut flags = 0;
    text.chars().map(|c| {
        let flag = matches!(c as u32, 0x1F1E6..=0x1F1FF);
        let inside = before.is_some() && (before == Some('\u{200d}') || crate::inline::extends_cluster(c) || flag && flags % 2 == 1);
        flags = if flag { flags + 1 } else { 0 };
        before = Some(c);
        !inside
    }).collect()
}

/// The byte after the letter at byte `at` of `text`.
pub fn letter_after(text: &str, at: usize) -> usize {
    text.char_indices().zip(caret_breaks(text)).find(|((byte, _), free)| *byte > at && *free).map_or(text.len(), |((byte, _), _)| byte)
}

/// The byte before the letter that ends at byte `at` of `text`.
pub fn letter_before(text: &str, at: usize) -> usize {
    text.char_indices().zip(caret_breaks(text)).take_while(|((byte, _), _)| *byte < at).filter(|(_, free)| *free).last().map_or(0, |((byte, _), _)| byte)
}

/// The places of the caret in the text of a fragment, with its source
/// offsets: the byte, the offset, and the character crossed on the way there
/// from the place before.
pub fn caret_places(text: &str, offsets: &[u32]) -> Vec<(usize, u32, Option<char>)> {
    let mark = direction_mark(text);
    let mut places: Vec<(usize, u32, Option<char>)> = Vec::new();
    let mut crossed = None;
    let ends = text.char_indices().zip(caret_breaks(text)).map(|((byte, c), free)| (byte, Some(c), free)).chain([(text.len(), None, true)]);
    for (i, (byte, c, free)) in ends.enumerate() {
        let Some(&offset) = offsets.get(i) else { break };
        // (One letter shown as two, or a hyphen of the line's own, is not in the source.)
        if byte >= mark && (free || byte == mark) && places.last().is_none_or(|p| offset > p.1) {
            places.push((byte, offset, crossed));
            crossed = c;
        }
    }
    places
}

/// Align the texts shown for one text node with its data: for each
/// fragment, the UTF-16 offset in `data` of every character boundary of
/// its text (one more entry than characters). Collapsed white space,
/// soft hyphens and inserted hyphens are accounted for.
pub fn align_fragments(data: &str, shown: &[&str]) -> Vec<Vec<u32>> {
    let src: Vec<char> = data.chars().collect();
    let mut u16_at = Vec::with_capacity(src.len() + 1);
    let mut acc = 0u32;
    for c in &src {
        u16_at.push(acc);
        acc += c.len_utf16() as u32;
    }
    u16_at.push(acc);
    let mut pos = 0usize;
    let mut out = Vec::with_capacity(shown.len());
    for text in shown {
        let chars: Vec<char> = text.chars().collect();
        let mut offs = Vec::with_capacity(chars.len() + 1);
        let mut next = 0;
        while next < chars.len() {
            let i = next;
            let c = chars[i];
            next += 1;
            // What gives the fragment its direction is not in the source.
            if i == 0 && direction_mark(text) > 0 {
                offs.push(u16_at[pos.min(src.len())]);
                continue;
            }
            if is_space(c) {
                if pos < src.len() && is_space(src[pos]) {
                    offs.push(u16_at[pos]);
                    pos += 1;
                    // A collapsed run shows as one space.
                    let next_is_space = chars.get(i + 1).is_some_and(|&n| is_space(n));
                    if !next_is_space {
                        while pos < src.len() && is_space(src[pos]) && src[pos] != '\u{a0}' {
                            pos += 1;
                        }
                    }
                } else {
                    offs.push(u16_at[pos.min(src.len())]);
                }
                continue;
            }
            // Collapsed spaces, soft hyphens and combining marks a
            // transform removed are not shown.
            while pos < src.len() && (is_space(src[pos]) || src[pos] == '\u{ad}' || (is_mark(src[pos]) && !is_mark(c) && src[pos] != c)) && !(src[pos] == '\u{ad}' && matches!(c, '-' | '\u{2010}')) {
                pos += 1;
            }
            let inserted_hyphen = matches!(c, '-' | '\u{2010}') && i + 1 == chars.len() && src.get(pos).is_none_or(|&s| s != c && s != '\u{ad}');
            offs.push(u16_at[pos.min(src.len())]);
            // A character that text-transform expands (ß -> SS): its
            // extra characters map to it too.
            if let Some(&sc) = src.get(pos).filter(|&&sc| sc != c) {
                for exp in [sc.to_uppercase().collect::<Vec<char>>(), sc.to_lowercase().collect::<Vec<char>>()] {
                    if exp.len() > 1 && chars[i..].starts_with(&exp) {
                        for _ in 1..exp.len() {
                            offs.push(u16_at[pos]);
                        }
                        next += exp.len() - 1;
                        break;
                    }
                }
            }
            if !inserted_hyphen && pos < src.len() {
                pos += 1;
            }
        }
        offs.push(u16_at[pos.min(src.len())]);
        out.push(offs);
    }
    out
}

/// A text fragment and the mapping from its line to document space.
pub struct RangeFragment<'a> {
    fragment: &'a Fragment,
    coordinates: Option<Matrix>,
}

/// Fragments in line order, scoped to the text nodes in a range.
pub fn range_fragments<'a>(root: &'a LayoutBox, want: &dyn Fn(NodeId) -> bool) -> HashMap<NodeId, Vec<RangeFragment<'a>>> {
    let mut result = HashMap::<_, Vec<_>>::new();
    walk_text(root, None, &mut |node, fragment, coordinates| {
        if want(node) { result.entry(node).or_default().push(RangeFragment { fragment, coordinates }); }
    });
    result
}

/// Byte boundaries of the displayed clusters intersecting a DOM range.
/// Partial surrogate pairs, combining marks and joined emoji include the
/// whole cluster. A collapsed range has one zero-width caret instead.
fn range_bytes(text: &str, offsets: &[u32], range: &std::ops::Range<usize>) -> Option<(usize, usize)> {
    let lo = *offsets.first()? as usize;
    let hi = *offsets.last()? as usize;
    if range.is_empty() {
        if range.start < lo || range.start > hi { return None; }
        let index = offsets.partition_point(|&off| (off as usize) < range.start);
        let b = text.char_indices().nth(index).map_or(text.len(), |(b, _)| b);
        return Some((b, b));
    }
    if range.start >= hi || range.end <= lo { return None; }
    let mut start = None;
    let mut end = 0;
    let mut cluster = 0;
    let mut join = false;
    for (i, (byte, ch)) in text.char_indices().enumerate() {
        if !join && !crate::inline::extends_cluster(ch) && (i == 0 || offsets[i] != offsets[i - 1]) {
            cluster = byte;
        }
        let from = offsets[i] as usize;
        let to = offsets[i + 1] as usize;
        if from < range.end && to > range.start {
            start.get_or_insert(cluster);
            end = byte + ch.len_utf8();
        } else if start.is_some() {
            if cluster >= end { break; }
            end = byte + ch.len_utf8();
        }
        join = ch == '\u{200d}';
    }
    start.map(|b| (b, end))
}

/// Measure only the selected part of each rendered line fragment. Layout
/// has already resolved line breaks, font fallback and collapsed spaces.
pub fn text_range_rects(
    fragments: &[RangeFragment<'_>], source: &str, range: std::ops::Range<usize>, fonts: &FontContext,
) -> Vec<Rect> {
    let texts: Vec<&str> = fragments.iter().map(|f| match &f.fragment.kind {
        FragmentKind::Text { text, .. } => text.as_ref(),
        _ => "",
    }).collect();
    let mut boxes = Vec::new();
    for (placed, offsets) in fragments.iter().zip(align_fragments(source, &texts)) {
        let f = placed.fragment;
        let FragmentKind::Text { text, font, size, letter_spacing, word_spacing, .. } = &f.kind else { continue };
        let Some((lo, hi)) = range_bytes(text, &offsets, &range) else { continue };
        let mut r = f.rect;
        let advance = r.w;
        let measure = |byte: usize| {
            if byte == 0 { return 0.0; }
            if byte == text.len() { return advance; }
            let prefix = &text[..byte];
            fonts.measure(*font, *size, prefix) + *letter_spacing * rabbithole_gfx::font::letter_spaced_chars(prefix) as f32
                + crate::tree::word_spacing_before(text, byte, *word_spacing)
        };
        let (a, b) = (from_left(text, advance, measure(lo)), from_left(text, advance, measure(hi)));
        r.x += a.min(b);
        r.w = (b - a).abs();
        boxes.push(crate::tree::physical_rect(placed.coordinates, r));
        if range.is_empty() { break; }
    }
    boxes
}

/// Source offsets of every text fragment of the nodes accepted by `want`
/// (keyed by fragment address; see [`align_fragments`]).
pub fn fragment_sources(root: &LayoutBox, doc: &Document, want: &dyn Fn(NodeId) -> bool) -> HashMap<usize, Vec<u32>> {
    let mut per_node = HashMap::new();
    collect(root, want, &mut per_node);
    let mut out = HashMap::new();
    for (node, frags) in per_node {
        let Some(data) = doc.text(node) else { continue };
        let texts: Vec<&str> = frags
            .iter()
            .map(|f| match &f.kind {
                FragmentKind::Text { text, .. } => &**text,
                _ => "",
            })
            .collect();
        for (f, offs) in frags.iter().zip(align_fragments(data, &texts)) {
            out.insert(*f as *const Fragment as usize, offs);
        }
    }
    out
}

/// One highlight overlay: the selection or a custom highlight.
pub(crate) struct Overlay<'s> {
    pub styles: Option<&'s SelectionStyles>,
    /// The selection: unstyled text gets the default highlight colors.
    pub is_selection: bool,
}

/// The highlighted parts of text fragments, for painting.
pub(crate) struct HighlightPaint<'s> {
    /// Overlays in painting order (lowest first; the selection last).
    pub overlays: Vec<Overlay<'s>>,
    /// Highlighted byte ranges of each fragment's text (by fragment
    /// address): (start, end, overlay index), in overlay order.
    pub frags: HashMap<usize, Vec<(usize, usize, usize)>>,
}

/// What the selection and the custom highlights cover, if anything.
pub(crate) fn highlight_paint<'s>(root: &LayoutBox, doc: &Document, tree: &StyledTree, highlights: Option<&'s PaintHighlights>) -> Option<HighlightPaint<'s>> {
    let sel = doc.selection().filter(|s| !s.is_collapsed());
    let custom = highlights.map(|h| &h.custom[..]).unwrap_or(&[]);
    if sel.is_none() && custom.is_empty() {
        return None;
    }
    let mut overlays = Vec::new();
    // Per overlay: text node -> highlighted UTF-16 ranges.
    let mut covered: Vec<HashMap<NodeId, Vec<(usize, usize)>>> = Vec::new();
    let add = |ranges: &mut dyn Iterator<Item = (rabbithole_dom::BoundaryPoint, rabbithole_dom::BoundaryPoint)>, filter: &dyn Fn(NodeId) -> bool| {
        let mut map: HashMap<NodeId, Vec<(usize, usize)>> = HashMap::new();
        for (a, b) in ranges {
            for (n, s, e) in doc.text_in_range(a, b) {
                if filter(n) {
                    map.entry(n).or_default().push((s, e));
                }
            }
        }
        map
    };
    for (ranges, styles) in custom {
        if !styles.any {
            continue; // no ::highlight() rule: nothing to paint
        }
        overlays.push(Overlay { styles: Some(styles), is_selection: false });
        covered.push(add(&mut ranges.iter().copied(), &|_| true));
    }
    if let Some(sel) = sel {
        // `user-select: none` text is never shown selected.
        let selectable = |t: NodeId| doc.parent(t).and_then(|p| tree.get(p)).is_none_or(|s| s.user_select != UserSelect::None);
        overlays.push(Overlay { styles: highlights.and_then(|h| h.selection.as_ref()), is_selection: true });
        covered.push(add(&mut std::iter::once((sel.start, sel.end)), &selectable));
    }
    if covered.iter().all(|m| m.is_empty()) {
        return None;
    }
    let mut per_node: HashMap<NodeId, Vec<&Fragment>> = HashMap::new();
    collect(root, &|n| covered.iter().any(|m| m.contains_key(&n)), &mut per_node);
    let mut frags: HashMap<usize, Vec<(usize, usize, usize)>> = HashMap::new();
    for (node, list) in per_node {
        let Some(data) = doc.text(node) else { continue };
        let shown: Vec<&str> = list
            .iter()
            .map(|f| match &f.kind {
                FragmentKind::Text { text, .. } => &**text,
                _ => "",
            })
            .collect();
        for ((f, text), offs) in list.iter().zip(shown.iter()).zip(align_fragments(data, &shown)) {
            for (oi, map) in covered.iter().enumerate() {
                for &(s, e) in map.get(&node).map(|v| &v[..]).unwrap_or(&[]) {
                    if let Some((b0, b1)) = selected_bytes(text, &offs, s as u32, e as u32) {
                        frags.entry(*f as *const Fragment as usize).or_default().push((b0, b1, oi));
                    }
                }
            }
        }
    }
    Some(HighlightPaint { overlays, frags })
}

/// Byte range of `text` whose characters start inside `[s, e)` of the
/// source (offsets from [`align_fragments`]).
pub fn selected_bytes(text: &str, offs: &[u32], s: u32, e: u32) -> Option<(usize, usize)> {
    let mut first = None;
    let mut last = 0;
    for (i, (b, ch)) in text.char_indices().enumerate() {
        let o = offs.get(i).copied().unwrap_or(u32::MAX);
        if o >= s && o < e {
            if first.is_none() {
                first = Some(b);
            }
            last = b + ch.len_utf8();
        }
    }
    first.map(|f| (f, last))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapsed_space_and_lines() {
        // "  Hello   big\n world" shown as "Hello big " / "world".
        let offs = align_fragments("  Hello   big\n world", &["Hello big ", "world"]);
        assert_eq!(offs[0][0], 2); // H
        assert_eq!(offs[0][5], 7); // the collapsed space
        assert_eq!(offs[0][6], 10); // b
        assert_eq!(offs[0][9], 13); // the line-end space
        assert_eq!(offs[1][0], 15); // w
        assert_eq!(*offs[1].last().unwrap(), 20);
        assert_eq!(selected_bytes("Hello big ", &offs[0], 3, 11), Some((1, 7)));
    }

    #[test]
    fn hyphens_and_utf16() {
        assert_eq!(align_fragments("\u{ad}", &["\u{2010}"]), vec![vec![0, 1]]);
        let offs = align_fragments("hy\u{ad}phen 😀x", &["hy-", "phen 😀x"]);
        assert_eq!(offs[0], vec![0, 1, 2, 3]);
        assert_eq!(offs[1][0], 3);
        assert_eq!(offs[1][6], 10); // x after the surrogate pair
        let sharp = align_fragments("straße x", &["STRASSE X"]);
        assert_eq!(sharp[0], vec![0, 1, 2, 3, 4, 4, 5, 6, 7, 8]);
        let auto = align_fragments("hyphen", &["hy-", "phen"]);
        assert_eq!(auto[0], vec![0, 1, 2, 2]);
        assert_eq!(auto[1][0], 2);
    }

    #[test]
    fn preserved_spaces() {
        let offs = align_fragments("a  b", &["a  b"]);
        assert_eq!(offs[0], vec![0, 1, 2, 3, 4]);
    }
}

#[cfg(test)]
mod caret_tests {
    use super::*;

    #[test]
    fn the_caret_stands_between_whole_letters() {
        let places = |data: &str, shown: &str| caret_places(shown, &align_fragments(data, &[shown])[0]).iter().map(|p| p.1).collect::<Vec<_>>();
        assert_eq!(places("ab", "ab"), [0, 1, 2]);
        // A letter with its mark, a joined emoji and two flags.
        assert_eq!(places("e\u{301}x", "e\u{301}x"), [0, 2, 3]);
        assert_eq!(places("\u{1F468}\u{200D}\u{1F469}a", "\u{1F468}\u{200D}\u{1F469}a"), [0, 5, 6]);
        assert_eq!(places("\u{1F1EA}\u{1F1F8}\u{1F1EB}\u{1F1F7}", "\u{1F1EA}\u{1F1F8}\u{1F1EB}\u{1F1F7}"), [0, 4, 8]);
        // Spaces shown as one, and the mark of a direction, which is not in the source.
        assert_eq!(places("a  b", "a b"), [0, 1, 3, 4]);
        assert_eq!(places("\u{5d0}\u{5d1}", "\u{202E}\u{5d0}\u{5d1}"), [0, 1, 2]);
        assert_eq!((letter_after("e\u{301}x", 0), letter_before("e\u{301}x", 3)), (3, 0));
    }
}
