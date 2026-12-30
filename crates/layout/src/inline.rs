//! Inline formatting: line breaking, fragment placement, vertical alignment.

use crate::block::{Cb, Layouter, Margins};
use crate::float::Bfc;
use crate::linebreak as lb;
use crate::text::{segment_tabs, transform_style_in, Collapser, Seg};
use crate::tree::{is_word_separator, DecorationInfo, Fragment, FragmentKind, InlineItem, LayoutBox, LineBox};
use rabbithole_dom::NodeId;
use rabbithole_gfx::{FontId, Rect};
use rabbithole_style::{
    ComputedStyle, Direction, ListStylePosition, OverflowWrap, TextAlign, TextOverflow, UnicodeBidi, VerticalAlign, Visibility, WordBreak,
};
use std::rc::Rc;

/// How a word that does not fit on the line may be broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BreakPolicy {
    /// `overflow-wrap: normal` + `word-break: normal|keep-all`: never split
    /// inside a word (it overflows).
    Never,
    /// `overflow-wrap: anywhere|break-word` / `word-break: break-word`:
    /// split only when the word does not fit on a line of its own.
    IfNeeded,
    /// `word-break: break-all` / `line-break: anywhere`: the words are cut
    /// at their (many) opportunities only where a line ends, rather than
    /// laid out in pieces.
    Anywhere,
}

/// The line breaking rules of a text's style.
pub(crate) fn line_rules(style: &ComputedStyle) -> lb::Rules {
    lb::Rules {
        line_break: if style.line_break == 3 && style.wrap_inside_avoid { 0 } else { style.line_break },
        word_break: match style.word_break {
            WordBreak::KeepAll => 1,
            WordBreak::AutoPhrase => 2,
            WordBreak::BreakAll => 3,
            WordBreak::Manual => 4,
            _ => 0,
        },
        cjk: matches!(style.lang, rabbithole_style::LANG_JA | rabbithole_style::LANG_ZH | rabbithole_style::LANG_ZH_HANT),
        break_spaces: style.white_space.is_break_spaces(),
    }
}

fn break_policy(style: &ComputedStyle) -> BreakPolicy {
    let r = line_rules(style);
    if r.word_break == 3 || r.line_break == 3 {
        return BreakPolicy::Anywhere;
    }
    match style.word_break {
        WordBreak::BreakWord | WordBreak::AutoPhrase => BreakPolicy::IfNeeded,
        _ => match style.overflow_wrap {
            OverflowWrap::Normal => BreakPolicy::Never,
            _ => BreakPolicy::IfNeeded,
        },
    }
}

/// Pseudo item index for the list marker rendered inside.
pub(crate) const MARKER_ITEM: usize = usize::MAX;

/// Across a line break browsers keep the opening side of a sliced
/// inline on its first line (CSS 2 §8.6), even when its direction
/// differs from the block's. Clones have both sides on each line,
/// but still consider the opening margin before fitting the text.
pub(crate) fn opening_right(style: &ComputedStyle) -> bool {
    style.direction == Direction::Rtl
}

/// Margin and decoration at one physical edge.
pub(crate) fn inline_edge(s: &ComputedStyle, width: f32, right: bool) -> (f32, f32) {
    let (margin, border, padding) = if right {
        (s.margin.right, s.border_width.right, s.padding.right)
    } else {
        (s.margin.left, s.border_width.left, s.padding.left)
    };
    (margin.resolve_or_zero(width), border + padding.resolve_or_zero(width))
}

/// A measured piece of inline content.
#[derive(Debug, Clone)]
pub(crate) enum Piece {
    Word {
        text: Rc<str>,
        width: f32,
        item: usize,
        break_before: bool,
    },
    Space {
        width: f32,
        item: usize,
    },
    Open(usize),
    Close(usize),
    /// An atomic inline; whether the line may break before it.
    Atomic(usize, bool),
    Float(usize),
    Abs(usize),
    Break,
    /// A forced break whose next line clears floats.
    ClearBreak(rabbithole_style::Clear),
    /// Extra space before the next word (`text-autospace`).
    Gap(f32),
}

/// Font metrics of a style, with the half-leading applied.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TextMetrics {
    pub asc: f32,
    pub desc: f32,
    pub above: f32,
    pub below: f32,
    pub font: FontId,
    pub size: f32,
}

/// Split an explicit line height around the rounded font metrics. The
/// smaller half of the leading goes above the alphabetic baseline, even
/// when negative. Keep the line advance exact.
pub(crate) fn line_extents(m: rabbithole_gfx::font::LineMetrics, height: Option<f32>, central: bool) -> (f32, f32) {
    if let Some(h) = height.filter(|_| !central) {
        let above = ((h + m.ascent.round() - m.descent.round()) * 0.5).floor();
        return (above, h - above);
    }
    // Normal line spacing and runs aligned on a central baseline retain
    // the fractional centre of the font box.
    let h = height.unwrap_or_else(|| rabbithole_gfx::font::normal_line_height(m));
    let half = (h - (m.ascent + m.descent)) * 0.5;
    (m.ascent + half, m.descent + half)
}

#[test]
fn normal_and_central_lines_keep_the_fractional_font_centre() {
    let m = rabbithole_gfx::font::LineMetrics { ascent: 13.75, descent: 3.5, line_gap: 0.0 };
    for (height, central) in [(Some(15.0), true), (None, false)] {
        let (above, below) = line_extents(m, height, central);
        assert_eq!(above + below, height.unwrap_or(18.0));
        assert_eq!(above - below, m.ascent - m.descent);
    }
}

pub(crate) fn item_style<'b>(items: &'b [InlineItem], container: &'b Rc<ComputedStyle>, idx: usize) -> &'b Rc<ComputedStyle> {
    if idx == MARKER_ITEM {
        return container;
    }
    match &items[idx] {
        InlineItem::Text { style, .. } | InlineItem::Open { style, .. } => style,
        _ => container,
    }
}

fn item_elem(items: &[InlineItem], idx: usize) -> Option<NodeId> {
    match items.get(idx) {
        Some(InlineItem::Text { elem, .. }) => *elem,
        Some(InlineItem::Open { node, .. }) => *node,
        _ => None,
    }
}

/// `position: relative` offsets of inline elements (CSS 2.1 §9.4.3),
/// accumulated through nested ones: per item, and per atomic child index.
/// Empty when no inline element is relatively positioned.
fn relative_offsets(items: &[InlineItem], children: usize, cbw: f32, cbh: Option<f32>) -> (Vec<(f32, f32)>, Vec<(f32, f32)>) {
    if !items.iter().any(|it| matches!(it, InlineItem::Open { style, .. } if style.position == rabbithole_style::Position::Relative)) {
        return (Vec::new(), Vec::new());
    }
    let mut out = vec![(0.0, 0.0); items.len()];
    let mut kids = vec![(0.0, 0.0); children];
    let mut stack: Vec<(f32, f32)> = vec![(0.0, 0.0)];
    for (i, it) in items.iter().enumerate() {
        let cur = *stack.last().unwrap_or(&(0.0, 0.0));
        match it {
            InlineItem::Open { style, .. } => {
                let mut o = cur;
                if style.position == rabbithole_style::Position::Relative {
                    let s = &style.inset;
                    o.0 += s.left.resolve(cbw).or_else(|| s.right.resolve(cbw).map(|v| -v)).unwrap_or(0.0);
                    o.1 += s.top.resolve_definite(cbh).or_else(|| s.bottom.resolve_definite(cbh).map(|v| -v)).unwrap_or(0.0);
                }
                out[i] = o;
                stack.push(o);
            }
            InlineItem::Close => {
                out[i] = cur;
                if stack.len() > 1 {
                    stack.pop();
                }
            }
            InlineItem::Atomic(c) | InlineItem::Float(c) | InlineItem::Absolute(c) => {
                out[i] = cur;
                if let Some(k) = kids.get_mut(*c) {
                    *k = cur;
                }
            }
            _ => out[i] = cur,
        }
    }
    (out, kids)
}

/// A decoration extent waiting for its decorating box's whole inline
/// size (see `InlineLayout::decoration_extents`); offsets relative to the
/// fragment's left edge.
#[derive(Debug, Clone)]
struct InsetFixup {
    line: usize,
    frag: usize,
    deco: usize,
    open: usize,
    lo: f32,
    hi: f32,
    w: f32,
    inset: (Option<rabbithole_style::Length>, Option<rabbithole_style::Length>),
}

/// The inline element (Open item) directly enclosing each item, when some
/// inline element insets its text decorations (`text-decoration-inset`);
/// empty otherwise.
fn has_inset(s: &ComputedStyle) -> bool {
    s.text_decoration.any() && (s.text_decoration_inset.0 != rabbithole_style::Length::ZERO || s.text_decoration_inset.1 != rabbithole_style::Length::ZERO)
}

/// Pseudo item index standing for the block container's root inline box
/// (a block decorating box insets its decorations per paragraph).
const BLOCK_BOX: usize = usize::MAX - 1;

/// The flattened text item already owns the whole string. Reuse it for
/// an unchanged word or line, including a line that overflows its box.
fn share_text(text: &str, item: Option<&InlineItem>) -> Rc<str> {
    match item {
        Some(InlineItem::Text { text: original, .. }) if &**original == text => original.clone(),
        _ => Rc::from(text),
    }
}

/// A fragment's text as painted: tabs and no-break spaces as spaces,
/// without soft hyphens.
fn paint_text(text: &str, item: Option<&InlineItem>) -> Rc<str> {
    let b = text.as_bytes();
    if !b.iter().any(|&x| x == b'\t' || x == 0xC2) {
        return share_text(text, item);
    }
    let tab = b.contains(&b'\t');
    let shy = text.contains('\u{ad}');
    let nbsp = text.contains('\u{a0}');
    match (tab, shy, nbsp) {
        (false, false, false) => share_text(text, item),
        (false, false, true) => Rc::from(text.replace('\u{a0}', " ")),
        _ => text.chars().filter(|c| *c != '\u{ad}').map(|c| if c == '\t' || c == '\u{a0}' { ' ' } else { c }).collect::<String>().into(),
    }
}

/// An inline box whose `vertical-align` moves it (and its text) as a whole.
fn aligns_as_a_whole(s: &ComputedStyle) -> bool {
    matches!(s.layout_vertical_align(), VerticalAlign::Top | VerticalAlign::Bottom | VerticalAlign::TextTop | VerticalAlign::TextBottom | VerticalAlign::Middle | VerticalAlign::Center)
}

/// Placement shared by every fragment of an inline, including across
/// line breaks. Populate each table only when that alignment is present.
#[derive(Default)]
struct InlineNesting {
    /// Outermost group aligned as a whole (Open index or usize::MAX).
    groups: Vec<usize>,
    /// Cumulative baseline raise by item, followed by atomic child index.
    raises: Vec<f32>,
}

fn line_raise(raise: f32, over_bottom: bool) -> f32 {
    if over_bottom { -raise } else { raise }
}

impl InlineNesting {
    fn new(items: &[InlineItem], children: usize) -> Self {
        let mut out = Self::default();
        let mut parents = Vec::new();
        let mut current = (usize::MAX, 0.0);
        for (i, it) in items.iter().enumerate() {
            match it {
                InlineItem::Open { style, .. } => {
                    parents.push(current);
                    if current.0 == usize::MAX && aligns_as_a_whole(style) {
                        if out.groups.is_empty() { out.groups.resize(items.len(), usize::MAX); }
                        current.0 = i;
                    }
                    current.1 += style.inline_baseline_raise();
                    if current.1 != 0.0 && out.raises.is_empty() { out.raises.resize(items.len() + children, 0.0); }
                }
                InlineItem::Close => current = parents.pop().unwrap_or((usize::MAX, 0.0)),
                InlineItem::Atomic(c) if !out.raises.is_empty() => out.raises[items.len() + *c] = current.1,
                _ => {}
            }
            if !out.groups.is_empty() { out.groups[i] = current.0; }
            if !out.raises.is_empty() { out.raises[i] = current.1; }
        }
        out
    }

    fn raise(&self, item: usize, over_bottom: bool) -> f32 {
        line_raise(self.raises.get(item).copied().unwrap_or(0.0), over_bottom)
    }
}

fn open_parents(items: &[InlineItem], container: &ComputedStyle) -> Vec<Option<usize>> {
    if !has_inset(container) && !items.iter().any(|it| matches!(it, InlineItem::Open { style, .. } if has_inset(style))) {
        return Vec::new();
    }
    let mut out = vec![None; items.len()];
    let mut stack: Vec<usize> = Vec::new();
    for (i, it) in items.iter().enumerate() {
        out[i] = stack.last().copied();
        match it {
            InlineItem::Open { .. } => stack.push(i),
            InlineItem::Close => {
                stack.pop();
            }
            _ => {}
        }
    }
    out
}

/// The emphasis marks of text in `style`, with the side resolved in the
/// line's logical space (vertical lines are laid out turned: the right
/// side is the logical top in `vertical-rl`, the bottom in `vertical-lr`
/// and `sideways-lr`).
pub(crate) fn emphasis_of(style: &ComputedStyle) -> Option<crate::tree::Emphasis> {
    let vertical = style.writing_mode.is_vertical();
    let mark = style.text_emphasis_style.mark(vertical)?;
    let over = if !vertical {
        style.text_emphasis_over
    } else if style.writing_mode == rabbithole_style::WritingMode::VerticalRl {
        style.text_emphasis_right
    } else {
        !style.text_emphasis_right
    };
    Some(crate::tree::Emphasis { mark: Rc::from(mark.as_str()), color: style.text_emphasis_color.unwrap_or(style.color), over })
}

/// Combining marks and variation selectors: they belong to the preceding
/// character, which stays the one that decides spacing and breaks.
fn attaches_to_previous(c: char) -> bool {
    matches!(
        c as u32,
        0x300..=0x36F
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE20..=0xFE2F
            | 0x180B..=0x180F
            | 0xFE00..=0xFE0F
            | 0xE0100..=0xE01EF
    )
}

/// Does `c` continue the grapheme cluster of the character before it
/// (combining marks, ZWJ, emoji modifiers, the Thai and Lao sara am)?
pub(crate) fn extends_cluster(c: char) -> bool {
    attaches_to_previous(c) || matches!(c as u32, 0x0E33 | 0x0EB3 | 0x200D | 0x1F3FB..=0x1F3FF) || matches!(lb::class(c), lb::Lb::CM | lb::Lb::ZWJ)
}

/// `text-autospace` applies between `a` and `b`: an ideograph next to a
/// letter or digit of another script.
fn autospace_between(a: char, b: char) -> bool {
    fn ideo(c: char) -> bool {
        matches!(c as u32, 0x3041..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3FFFD)
    }
    fn other(c: char) -> bool {
        c.is_alphanumeric() && (c as u32) < 0x2E80
    }
    (ideo(a) && other(b)) || (other(a) && ideo(b))
}

/// Does `hyphens: auto` hyphenate this text (English, wrapping, no
/// `line-break: anywhere` / `word-break: auto-phrase`)?
fn auto_hyphens(style: &ComputedStyle) -> bool {
    style.hyphens == 2
        && style.lang == rabbithole_style::LANG_EN
        && style.white_space.wraps()
        && style.line_break != 3
        && style.word_break != WordBreak::AutoPhrase
}

/// `hyphenate-limit-chars` (CSS Text 4 §5.3.2): the shortest word to
/// hyphenate and the fewest letters before and after a break.
fn hyphen_limits(style: &ComputedStyle) -> (usize, usize, usize) {
    let set = style.rare.as_ref().map_or([rabbithole_style::HYPHENATE_AUTO; 3], |r| r.hyphenate_limit_chars());
    let get = |v: i32, auto: usize| if v == rabbithole_style::HYPHENATE_AUTO { auto } else { v.max(1) as usize };
    (get(set[0], 5), get(set[1], 2), get(set[2], 3))
}

/// Does a word continue after `text` (it ends with a letter or digit;
/// empty text keeps the previous state)?
fn continues_word(text: &str, before: bool) -> bool {
    match text.chars().next_back() {
        Some(c) => c.is_alphanumeric(),
        None => before,
    }
}

/// The transformed texts of the items, with soft hyphens inserted at the
/// hyphenation points of the English words (runs of ASCII letters, across
/// inline element boundaries) whose letters all hyphenate; `None` for the
/// items left unchanged.
fn hyphenate_items(items: &[InlineItem]) -> Vec<Option<String>> {
    let mut mid_word = false;
    let texts: Vec<Option<String>> = items
        .iter()
        .map(|it| match it {
            InlineItem::Text { text, style, .. } => {
                let t = transform_style_in(text, style, mid_word);
                mid_word = continues_word(text, mid_word);
                Some(t)
            }
            InlineItem::Open { .. } | InlineItem::Close | InlineItem::Float(_) | InlineItem::Absolute(_) => None,
            _ => {
                mid_word = false;
                None
            }
        })
        .collect();
    // Insertion points: (item, byte offset).
    let mut inserts: Vec<(usize, usize)> = Vec::new();
    // The current word: (item, byte offset) of each letter.
    let mut word: Vec<(usize, usize)> = Vec::new();
    let mut letters = String::new();
    let mut glued_before = false;
    let mut pts = Vec::new();
    let mut flush = |word: &mut Vec<(usize, usize)>, letters: &mut String, glued: bool, inserts: &mut Vec<(usize, usize)>| {
        if !glued && word.len() >= 3 && word.iter().all(|(i, _)| matches!(&items[*i], InlineItem::Text { style, .. } if auto_hyphens(style))) {
            let (shortest, before, after) = match word.first().map(|w| &items[w.0]) {
                Some(InlineItem::Text { style, .. }) => hyphen_limits(style),
                _ => (5, 2, 3),
            };
            if word.len() >= shortest {
                lb::hyphenate_en(letters, (before, after), &mut pts);
            } else {
                pts.clear();
            }
            inserts.extend(pts.iter().map(|&p| word[p]));
        }
        word.clear();
        letters.clear();
    };
    for (i, it) in items.iter().enumerate() {
        match it {
            InlineItem::Text { .. } => {
                let t = texts[i].as_deref().unwrap_or("");
                for (b, c) in t.char_indices() {
                    if c.is_ascii_alphabetic() {
                        word.push((i, b));
                        letters.push(c);
                    } else if c == '\u{ad}' {
                        // Words with soft hyphens are not hyphenated
                        // automatically.
                        glued_before = true;
                    } else {
                        let glued = c.is_ascii_digit() || (c as u32 >= 0x80 && c.is_alphanumeric());
                        if !word.is_empty() {
                            flush(&mut word, &mut letters, glued_before || glued, &mut inserts);
                        }
                        glued_before = glued;
                    }
                }
            }
            InlineItem::Open { .. } | InlineItem::Close | InlineItem::Absolute(_) | InlineItem::Float(_) => {}
            _ => {
                if !word.is_empty() {
                    flush(&mut word, &mut letters, glued_before, &mut inserts);
                }
                glued_before = false;
            }
        }
    }
    if !word.is_empty() {
        flush(&mut word, &mut letters, glued_before, &mut inserts);
    }
    let mut out: Vec<Option<String>> = vec![None; items.len()];
    inserts.sort_unstable();
    let mut k = 0;
    while k < inserts.len() {
        let i = inserts[k].0;
        let t = texts[i].as_deref().unwrap_or("");
        let mut s = String::with_capacity(t.len() + 8);
        let mut last = 0;
        while k < inserts.len() && inserts[k].0 == i {
            let b = inserts[k].1;
            s.push_str(&t[last..b]);
            s.push('\u{ad}');
            last = b;
            k += 1;
        }
        s.push_str(&t[last..]);
        out[i] = Some(s);
    }
    out
}

/// Characters that glue to an adjacent atomic inline (CSS Text 3 §5.1):
/// GL (but NBSP), WJ and ZWJ.
fn glues_atomic(c: char) -> bool {
    c != '\u{a0}' && matches!(lb::class(c), lb::Lb::GL | lb::Lb::WJ | lb::Lb::ZWJ)
}


/// Default-ignorable format characters (bidi controls, joiners): they
/// form no justification opportunity of their own.
fn is_default_ignorable(c: char) -> bool {
    matches!(c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF | 0xAD)
}

/// Scripts whose letters join: never separated by inter-character
/// justification (CSS Text 3 §7.4).
fn is_cursive(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF | 0x1800..=0x18AF | 0xA840..=0xA87F | 0x10D00..=0x10D3F)
}

/// Is there a justification opportunity between the letter units `p` and
/// `c` under `text-justify` `mode` (0 auto, 1 none, 2 inter-word,
/// 3 inter-character)? `auto` also expands around ideographs.
fn justify_between(p: char, c: char, mode: u8) -> bool {
    fn ideo(c: char) -> bool {
        matches!(c as u32, 0x2E80..=0x2FFF | 0x3001..=0x303F | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFF01..=0xFF60 | 0x20000..=0x3FFFD)
    }
    // (Adjacent atomic inlines stay together, as in Chrome.)
    if p == '\u{FFFC}' && c == '\u{FFFC}' && mode == 3 {
        return false;
    }
    match mode {
        1 => false,
        2 => is_word_separator(p),
        3 => !(is_cursive(p) && is_cursive(c)),
        _ => is_word_separator(p) || ((ideo(p) || ideo(c)) && !is_word_separator(c)),
    }
}

impl<'a> Layouter<'a> {
    /// Prepare the decorations of either a natural run or its overflow
    /// marker, including the decorating font and baseline.
    pub(crate) fn fragment_decorations(&mut self, style: &ComputedStyle, tm: TextMetrics, baseline_shift: f32, (central, line_over_bottom): (bool, bool), skip_spaces: (f32, f32)) -> Box<DecorationInfo> {
        Box::new(DecorationInfo {
            list: style
                .applied_decorations
                .iter()
                .map(|d| {
                    let same = d.font_size == style.font_size
                        && d.font_family == style.font_family
                        && d.font_weight == style.font_weight
                        && d.font_style == style.font_style
                        && d.font_family_list == style.font_family_list;
                    let (a, de) = if same {
                        (tm.asc, tm.desc)
                    } else {
                        let mut s = ComputedStyle::initial();
                        s.font_size = d.font_size;
                        s.font_family = d.font_family;
                        s.font_family_list = d.font_family_list.clone();
                        s.font_weight = d.font_weight;
                        s.font_style = d.font_style;
                        let m = self.text_metrics(&s);
                        (m.asc, m.desc)
                    };
                    // (Relative to the decorating box's alphabetic
                    // baseline, below the central one in vertical lines.)
                    let shift = baseline_shift
                        + line_raise(d.baseline_shift, line_over_bottom)
                        + if central { (a - de) / 2.0 } else { 0.0 };
                    crate::tree::FragmentDecoration {
                        lines: d.lines,
                        color: d.color,
                        style: d.style,
                        thickness: d.thickness,
                        from_font: d.from_font,
                        underline_offset: d.underline_offset,
                        underline_position: d.underline_position,
                        metrics: (shift, a, de),
                        extent: None,
                    }
                })
                .collect(),
            variations: style.font_variation_settings.as_slice().into(),
            skip_ink: style.text_decoration_skip_ink,
            skip_spaces,
        })
    }

    /// The used line height of `style`: `normal` from its first available
    /// font's metrics.
    pub(crate) fn used_line_height(&mut self, style: &ComputedStyle) -> f32 {
        match style.line_height {
            Some(lh) => lh,
            None => {
                let font = self.font_for(style);
                self.ctx.fonts.normal_line_height(font, style.font_size)
            }
        }
    }

    pub(crate) fn text_metrics(&mut self, style: &ComputedStyle) -> TextMetrics {
        let font = self.font_for(style);
        let size = style.font_size;
        let m = self.ctx.fonts.line_metrics(font, size);
        let (above, below) = if style.line_height_tight {
            (m.ascent, m.descent)
        } else {
            line_extents(m, style.line_height, style.central_baseline())
        };
        TextMetrics {
            asc: m.ascent,
            desc: m.descent,
            above,
            below,
            font,
            size,
        }
    }

    /// The advance of a preserved tab at `pos` (from the line start) to
    /// the next tab stop (CSS Text 3 §4.2): stops are `tab-size` apart,
    /// a number of spaces measuring the block container's space advance
    /// with its letter and word spacing; a stop closer than 0.5ch is
    /// skipped.
    pub(crate) fn tab_width(&mut self, block: &ComputedStyle, style: &ComputedStyle, pos: f32) -> f32 {
        let font = self.font_for(block);
        let space = self.measurer.space_width(font, block.font_size) + block.letter_spacing + block.word_spacing;
        let tab = if style.tab_size_length { style.tab_size } else { style.tab_size * space };
        if tab <= 0.0 {
            return 0.0;
        }
        // (The block's `ch`: the advance of its "0".)
        let half_ch = 0.5 * self.measurer.width(font, block.font_size, "0");
        let mut next = ((pos + 0.01) / tab).floor() * tab + tab;
        if next - pos < half_ch {
            next = ((pos + half_ch) / tab).ceil() * tab;
        }
        (next - pos).max(0.0)
    }

    /// A marker's text with its tabs replaced by the spaces that reach the
    /// next tab stop of the marker's `tab-size`.
    pub(crate) fn expand_marker_tabs(&mut self, style: &ComputedStyle, text: &str) -> String {
        if !text.contains('\t') {
            return text.to_string();
        }
        let font = self.font_for(style);
        let space = self.measurer.space_width(font, style.font_size).max(0.01);
        let mut out = String::new();
        for ch in text.chars() {
            if ch == '\t' {
                let pos = self.measurer.width(font, style.font_size, &out);
                let n = (self.tab_width(style, style, pos) / space).round().max(1.0) as usize;
                out.extend(std::iter::repeat(' ').take(n));
            } else {
                out.push(ch);
            }
        }
        out
    }

    /// Build (and cache) the measured pieces of an inline container.
    pub(crate) fn ensure_pieces(&mut self, b: &mut LayoutBox) {
        if b.pieces.is_some() {
            return;
        }
        // Combined-upright compositions and ruby pairs break like their text
        // (a letter among letters, the base's letters), not like atomic
        // inlines (CSS Ruby 1 §3.4): (child, first, last).
        let tcy: Vec<(usize, char, char)> = b.children.iter().enumerate().filter(|(_, c)| c.wm_tcy || c.ruby == 1).filter_map(|(i, c)| atomic_text_ends(c).map(|(first, last)| (i, first, last))).collect();
        let pieces = self.build_pieces(&b.items, &b.style, &tcy);
        b.aligned_inline = b.items.iter().any(|it| matches!(it, InlineItem::Open { style, .. } if style.layout_vertical_align() != VerticalAlign::Baseline));
        b.fallback_text = b.items.iter().any(|it| match it {
            InlineItem::Text { text, style, .. } if style.line_height.is_none() && !style.line_height_tight => {
                let font = self.font_for(style);
                !self.ctx.fonts.fallback_faces(font, text).is_empty()
            }
            _ => false,
        });
        b.pieces = Some(pieces.into_boxed_slice());
    }

    fn build_pieces(&mut self, items: &[InlineItem], container: &Rc<ComputedStyle>, tcy: &[(usize, char, char)]) -> Vec<Piece> {
        let container_wraps = container.white_space.wraps();
        let mut col = Collapser::new();
        let mut stack: Vec<usize> = Vec::new();
        let mut pieces = Vec::new();
        let mut prev_break_opp = true;
        // Last character of the previous word (breaks between ideographs
        // need no space).
        let mut prev_char: Option<char> = None;
        // The last character before the current spaces, when a space ends
        // the previous word (its break may be forbidden by what follows).
        let mut last_char: Option<char> = None;
        let mut space_opp: Option<Option<char>> = None;
        let mut points = Vec::new();
        let mut after_atomic = false;
        // After an atomic inline: the depth of its parent and whether that
        // parent wraps (it owns a break before the next character when it
        // is the common ancestor).
        let mut atomic_ctx: Option<(Option<usize>, bool)> = None;
        let mut segs = Vec::new();
        // `hyphens: auto`: the texts with soft hyphens at the hyphenation
        // points of their English words (which may span inline elements).
        let mut hyphenated = if items.iter().any(|it| matches!(it, InlineItem::Text { style, .. } if auto_hyphens(style))) {
            Some(hyphenate_items(items))
        } else {
            None
        };
        // Does the text so far end inside a word (for `capitalize`)?
        let mut mid_word = false;
        // The fewest inline boxes open since the last word: the common
        // ancestor of it and the next one.
        let mut shallowest = 0;
        for (i, item) in items.iter().enumerate() {
            if !matches!(item, InlineItem::Text { .. } | InlineItem::Open { .. } | InlineItem::Close | InlineItem::Float(_) | InlineItem::Absolute(_)) {
                mid_word = false;
            }
            match item {
                InlineItem::Text { text, style, .. } => {
                    let font = self.font_for(style);
                    let size = style.font_size;
                    let ws = style.white_space;
                    let wraps = ws.wraps();
                    let t = match hyphenated.as_mut().and_then(|h| h[i].take()) {
                        Some(t) => t,
                        None => transform_style_in(text, style, mid_word),
                    };
                    mid_word = continues_word(text, mid_word);
                    segs.clear();
                    let keep_shy = style.hyphens != 0;
                    segment_tabs(&t, ws, &mut col, &mut segs, keep_shy);
                    // Most segments produce one piece. For a single text
                    // node this usually avoids both growth and shrinking
                    // the measured buffer to its final length.
                    if items.len() == 1 {
                        pieces.reserve_exact(segs.len());
                    }
                    let ls = style.letter_spacing;
                    let rules = line_rules(style);
                    let anywhere = rules.line_break == 3;

                    let full_width = style.text_transform_extra & 1 != 0;
                    for seg in segs.drain(..) {
                        // `full-width` turns the collapsed spaces into U+3000.
                        let seg = if full_width && seg == Seg::Space { Seg::Word("\u{3000}".into()) } else { seg };
                        match seg {
                            Seg::Word(w) => {
                                let w = if style.text_transform_extra & 1 != 0 && w.contains(' ') { w.replace(' ', "\u{3000}") } else { w };
                                let is_space_word = w.chars().all(|c| c == ' ' || c == '\t');

                                // A break between the previous word and this
                                // one when no space separates them
                                // (ideographs, punctuation), if the nearest
                                // common ancestor of the two wraps (CSS
                                // Text 3 §5.1)...
                                let wraps_between = if shallowest < stack.len() {
                                    shallowest.checked_sub(1).map_or(container_wraps, |d| item_style(items, container, stack[d]).white_space.wraps())
                                } else {
                                    wraps
                                };
                                shallowest = stack.len();
                                if wraps_between && !prev_break_opp {
                                    if let (Some(p), Some(c)) = (prev_char, w.chars().next()) {
                                        let something = Some(lb::Unit { c: 'a', cls: lb::Lb::AL });
                                        // `anywhere` breaks around preserved spaces too.
                                        if (anywhere && !attaches_to_previous(c)) || (p != ' ' && c != ' ' && lb::direct_break(&rules, something, rules.unit(p), rules.unit(c), w.chars().nth(1))) {
                                            prev_break_opp = true;
                                        }
                                    }
                                }
                                // ... and none at the spaces before closing
                                // punctuation or after opening punctuation
                                // (UAX #14 LB13-LB17).
                                if let (Some(before), Some(c)) = (space_opp.take(), w.chars().next()) {
                                    if prev_break_opp && !anywhere && c != ' ' && c != '\t' && !lb::break_after_spaces(&rules, before, c) {
                                        prev_break_opp = false;
                                    }
                                }
                                if std::mem::take(&mut after_atomic) && w.chars().next().is_some_and(glues_atomic) {
                                    prev_break_opp = false;
                                }
                                if let Some((parent, parent_wraps)) = atomic_ctx.take() {
                                    // (The parent is still open: it is the common ancestor.)
                                    if !parent_wraps && parent.is_some() && stack.contains(&parent.unwrap_or(0)) {
                                        prev_break_opp = false;
                                    }
                                }
                                let prev_before = prev_char;
                                prev_char = w.chars().rev().find(|&c| !attaches_to_previous(c)).or(w.chars().last());
                                let mut parts: Vec<(String, bool)> = Vec::new();
                                if wraps && !is_space_word && rules.word_break != 3 && !anywhere && {
                                    lb::split_points(&rules, &w, &mut points);
                                    !points.is_empty()
                                } {
                                    let mut start = 0;
                                    for &p in points.iter().chain(std::iter::once(&w.len())) {
                                        parts.push((w[start..p].to_string(), start > 0));
                                        start = p;
                                    }
                                } else {
                                    parts.push((w, false));
                                }
                                // `text-autospace`: 1/8ic between ideographs and
                                // other letters or digits.
                                let gap = if style.text_autospace && !is_space_word && !style.writing_mode.is_vertical() {
                                    style.font_size * rabbithole_style::values::font_units(style).2 / 8.0
                                } else {
                                    0.0
                                };
                                let mut gapped: Vec<(String, bool, bool)> = Vec::new();
                                let mut last = prev_before;
                                for (part, continuation) in parts {
                                    if gap > 0.0 {
                                        let mut cur = String::new();
                                        let mut first = true;
                                        for c in part.chars() {
                                            let g = last.is_some_and(|p| autospace_between(p, c));
                                            if g && !cur.is_empty() {
                                                gapped.push((std::mem::take(&mut cur), continuation || !first, false));
                                                first = false;
                                            }
                                            if g && cur.is_empty() {
                                                // Mark the gap before this sub-part.
                                                gapped.push((String::new(), false, true));
                                            }
                                            cur.push(c);
                                            if !attaches_to_previous(c) {
                                                last = Some(c);
                                            }
                                        }
                                        if !cur.is_empty() {
                                            gapped.push((cur, continuation || !first, false));
                                        }
                                    } else {
                                        gapped.push((part, continuation, false));
                                    }
                                }
                                // The parts of a word in a joining script measure
                                // as they are shaped together: by prefix widths.
                                let joined = gapped.len() > 1 && gapped.iter().any(|g| g.0.chars().any(is_cursive));
                                let mut prefix = String::new();
                                let mut prefix_w = 0.0;
                                for (part, continuation, is_gap) in gapped {
                                    if is_gap {
                                        pieces.push(Piece::Gap(gap));
                                        continue;
                                    }
                                    let width = if part == "\t" {
                                        self.tab_width(container, style, 0.0)
                                    } else if joined {
                                        prefix.push_str(&part);
                                        let pw = self.measurer.width(font, size, &prefix);
                                        let w = pw - prefix_w + ls * rabbithole_gfx::font::letter_spaced_chars(&part) as f32;
                                        prefix_w = pw;
                                        w
                                    } else {
                                        self.measurer.width(font, size, &part) + ls * rabbithole_gfx::font::letter_spaced_chars(&part) as f32
                                    };
                                    // Word-spacing also adds to the non-collapsible
                                    // separators (no-break spaces, preserved spaces).
                                    let width = if style.word_spacing != 0.0 { width + style.word_spacing * part.chars().filter(|c| crate::tree::is_word_separator(*c)).count() as f32 } else { width };
                                    // A break opportunity before a word comes from the
                                    // preceding whitespace (owned by whatever element
                                    // produced it); `nowrap` on this word only forbids
                                    // breaks at its own spaces.
                                    let bb = prev_break_opp || (wraps && continuation);
                                    pieces.push(Piece::Word {
                                        text: share_text(&part, Some(item)),
                                        width,
                                        item: i,
                                        break_before: bb,
                                    });
                                    prev_break_opp = false;
                                }
                                prev_break_opp = is_space_word && wraps;
                                if prev_break_opp {
                                    space_opp = Some(last_char);
                                } else {
                                    last_char = prev_char;
                                }
                            }
                            Seg::Space => {
                                let width = self.measurer.space_width(font, size) + style.word_spacing + ls;
                                pieces.push(Piece::Space { width, item: i });
                                atomic_ctx = None;
                                prev_break_opp = wraps;
                                if wraps {
                                    space_opp = Some(last_char);
                                }
                                prev_char = Some(' ');
                            }
                            Seg::CollapsedSpace => {
                                atomic_ctx = None;
                                if wraps {
                                    prev_break_opp = true;
                                    space_opp = Some(last_char);
                                }
                            }
                            Seg::Opportunity => {
                                atomic_ctx = None;
                                prev_break_opp = wraps;
                                prev_char = None;
                                space_opp = None;
                                last_char = None;
                            }
                            Seg::Break => {
                                pieces.push(Piece::Break);
                                prev_break_opp = true;
                                prev_char = None;
                                space_opp = None;
                                last_char = None;
                            }
                        }
                    }
                }
                InlineItem::Open { .. } => {
                    stack.push(i);
                    pieces.push(Piece::Open(i));
                }
                InlineItem::Close => {
                    if let Some(o) = stack.pop() {
                        shallowest = shallowest.min(stack.len());
                        pieces.push(Piece::Close(o));
                    }
                }
                InlineItem::Atomic(c) if tcy.iter().any(|t| t.0 == *c) => {
                    let &(_, first, last) = tcy.iter().find(|t| t.0 == *c).expect("composition");
                    let rules = line_rules(container);
                    let something = Some(lb::Unit { c: 'a', cls: lb::Lb::AL });
                    let before = container_wraps && (prev_break_opp || prev_char.is_some_and(|p| p != ' ' && lb::direct_break(&rules, something, rules.unit(p), rules.unit(first), None)));
                    pieces.push(Piece::Atomic(*c, before));
                    prev_char = Some(last);
                    last_char = Some(last);
                    space_opp = None;
                    prev_break_opp = false;
                    col.prev_space = false;
                }
                InlineItem::Atomic(c) => {
                    // Atomic inlines break on both sides, except next to
                    // glue (GL but NBSP, WJ, ZWJ).
                    // `nowrap` on a span stops the lines breaking around its atomics.
                    // (The break between two items is up to their nearest common
                    // ancestor: the holder's parent when the atomic opens it.)
                    let first_in_holder = matches!((pieces.last(), stack.last()), (Some(Piece::Open(o)), Some(h)) if o == h);
                    let owner = if first_in_holder { stack.len().checked_sub(2).map(|i| stack[i]) } else { stack.last().copied() };
                    let holder_wraps = owner.map_or(container_wraps, |o| item_style(items, container, o).white_space.wraps());
                    let before = holder_wraps && !prev_char.is_some_and(glues_atomic);
                    prev_char = None;
                    space_opp = None;
                    last_char = None;
                    pieces.push(Piece::Atomic(*c, before));
                    prev_break_opp = container_wraps;
                    after_atomic = true;
                    atomic_ctx = Some((stack.last().copied(), stack.last().map_or(container_wraps, |&o| item_style(items, container, o).white_space.wraps())));
                    // An atomic box interrupts the whitespace sequence, so a
                    // following space is not collapsed away.
                    col.prev_space = false;
                }
                InlineItem::Float(c) => pieces.push(Piece::Float(*c)),
                InlineItem::Absolute(c) => pieces.push(Piece::Abs(*c)),
                InlineItem::Break | InlineItem::ClearBreak(_) => {
                    pieces.push(match item {
                        InlineItem::ClearBreak(c) => Piece::ClearBreak(*c),
                        _ => Piece::Break,
                    });
                    col.prev_space = true;
                    prev_break_opp = true;
                    atomic_ctx = None;
                    space_opp = None;
                    last_char = None;
                }
            }
        }
        pieces
    }

    /// Lay out the inline content of `b`; returns the content height.
    pub(crate) fn layout_inline(&mut self, b: &mut LayoutBox, cb: &Cb, bfc: &mut Bfc) -> f32 {
        if let Some(screen) = self.ctx.styles.text_autosizing_width {
            if let Some(original) = crate::text_autosizing::prepare(self.ctx, b, cb.width, screen) {
                let height = self.layout_inline_runs(b, cb, bfc);
                original.restore(b);
                return height;
            }
        }
        self.layout_inline_runs(b, cb, bfc)
    }

    fn layout_inline_runs(&mut self, b: &mut LayoutBox, cb: &Cb, bfc: &mut Bfc) -> f32 {
        self.ensure_pieces(b);
        let pieces = b.pieces.as_deref().unwrap_or_default();
        b.inline_overflow = None;
        b.empty_inlines = None;
        let items = std::mem::take(&mut b.items);
        let clear_break = items.iter().any(|i| matches!(i, InlineItem::ClearBreak(_)));
        let cstyle = b.style.clone();
        // Inside markers are measured independently of the cached content
        // and placed once at the start of each balancing pass.
        let mut inside_marker = None;
        if let Some(mt) = &b.marker_text {
            if cstyle.list_style_position == ListStylePosition::Inside {
                let font = self.font_for(&cstyle);
                let mstyle = b.node.and_then(|n| crate::pseudo_style(self.ctx.styles, n, rabbithole_css::PseudoElement::Marker)).unwrap_or_else(|| cstyle.clone());
                let mt = self.expand_marker_tabs(&mstyle, mt);
                let text = if b.marker_raw { mt } else { format!("{mt} ") };
                let width = self.measurer.width(font, cstyle.font_size, &text);
                inside_marker = Some((Rc::from(text.as_str()), width));
            }
        }
        let content = b.content_rect;
        let mut strut = self.text_metrics(&cstyle);
        if cstyle.central_baseline() {
            // Vertical lines align on the central baseline: the strut is
            // centred on it.
            let half = (strut.above + strut.below) / 2.0;
            strut.above = half;
            strut.below = half;
        }
        // `::first-line` with its own line height or font: the first line's
        // strut is that of the pseudo-element (CSS Pseudo 4 §2.1).
        let mut later_strut = None;
        if let Some(fl) = b.node.filter(|_| self.ctx.styles.any_first_line).and_then(|n| self.ctx.styles.pseudo(n, rabbithole_css::PseudoElement::FirstLine)) {
            if fl.line_height != cstyle.line_height || fl.font_size != cstyle.font_size || fl.line_height_tight != cstyle.line_height_tight {
                let fl = fl.clone();
                let mut first = self.text_metrics(&fl);
                if cstyle.central_baseline() {
                    let half = (first.above + first.below) / 2.0;
                    first.above = half;
                    first.below = half;
                }
                later_strut = Some(std::mem::replace(&mut strut, first));
            }
        }
        let indent = cstyle.text_indent.resolve_or_zero(cb.width);
        // A clip in the block axis alone leaves the inline axis
        // visible. The other non-visible values make it scrollable.
        let clips = cstyle.overflow_x.clips() || matches!(cstyle.overflow_y,
            rabbithole_style::Overflow::Hidden | rabbithole_style::Overflow::Scroll | rabbithole_style::Overflow::Auto);
        // (An anonymous block has the value only when its container clips.)
        let ellipsis = cstyle.text_overflow != TextOverflow::Clip && (clips || b.kind == crate::tree::BoxKind::AnonymousBlock);
        // Lines left by the `line-clamp` in progress (this box's own
        // clamp is set up by the caller).
        let outer_clamp = self.clamp.as_ref().map(|c| c.remaining);
        let max_lines = outer_clamp.filter(|n| *n != usize::MAX);
        let ellipsize_final = self.clamp.as_ref().is_some_and(|c| c.ellipsize_last) && cstyle.block_ellipsis.is_some();
        if outer_clamp == Some(0) {
            // Clamped away: no lines.
            if !crate::block::inline_content_is_empty(b) {
                if let Some(c) = self.clamp.as_mut() {
                    c.content_after = true;
                }
            }
            b.items = items;
            b.lines = Vec::new();
            for c in &mut b.children {
                c.unplace(content.x, content.y);
            }
            return 0.0;
        }
        let (mut rel, mut rel_kids) = relative_offsets(&items, b.children.len(), cb.width, cb.height);
        // (Lines that are mirrored once laid out take their offsets
        // across the line mirrored in advance.)
        if cstyle.writing_mode == rabbithole_style::WritingMode::VerticalLr && cstyle.layout_transposed {
            rel.iter_mut().chain(rel_kids.iter_mut()).for_each(|r| r.1 = -r.1);
        }
        let parent_open = open_parents(&items, &cstyle);
        let in_inline = if b.aligned_inline { InlineNesting::new(&items, b.children.len()) } else { InlineNesting::default() };
        let bidi_items = items.iter().any(|it| matches!(it, InlineItem::Open { style, .. } if style.unicode_bidi != UnicodeBidi::Normal));
        // `text-wrap: balance` (CSS Text 4 §6.1.2): per group of lines
        // between forced breaks, the narrowest wrap width that keeps its
        // line count, found by bisection over trial layouts (groups of at
        // most 6 lines). The width is taken off every line's end, those
        // beside floats too, and a width that cuts a word which the plain
        // layout keeps whole does not fit.
        // `text-wrap: pretty` does the same for the final group only, and only
        // when its last line is a lone short word (an orphan).
        let pretty = cstyle.text_wrap_style == 3;
        let balance = (cstyle.text_wrap_style == 1 || pretty) && cstyle.white_space.wraps();
        // (Trial layouts place the block's own floats again each time.)
        let floats_before = (balance && items.iter().any(|it| matches!(it, InlineItem::Float(_)))).then(|| bfc.snapshot());
        // Groups whose words the plain layout had to cut or move down.
        let mut plain_cuts = 0u64;
        let mut wrap_limits: Vec<Option<f32>> = Vec::new();
        let mut passes = if balance { 14 } else { 0 };
        // Per group: (lo, hi, wanted lines, balanced).
        let mut groups: Vec<(f32, f32, usize, bool)> = Vec::new();
        let mut first_pass = true;
        loop {
        if let Some(floats) = floats_before.as_ref().filter(|_| !first_pass) {
            bfc.restore(floats.clone());
        }
        let mut lines = Vec::new();
        let group_stats;
        let cuts;
        let clamped;
        let end_overflow;
        let empty_inlines;
        let reversed;
        let height = {
            let mut il = InlineLayout {
                lay: self,
                children: &mut b.children,
                items: &items,
                cstyle: &cstyle,
                bfc,
                content_x: content.x,
                content_y: content.y,
                content_w: cb.width,
                cb_h: cb.height,
                strut,
                later_strut,
                lines: &mut lines,
                cur: Line::default(),
                pending_floats: Vec::new(),
                pending_abs: Vec::new(),
                line_abs: Vec::new(),
                first_line: true,
                after_forced: false,
                join_next: false,
                indent,
                end_overflow: 0.0,
                empty_inlines: Vec::new(),
                reversed: None,
                max_lines,
                ellipsize_final,
                final_flush: false,
                done: false,
                bidi_items,
                rel: rel.clone(),
                rel_kids: rel_kids.clone(),
                parent_open: parent_open.clone(),
                in_inline: &in_inline,
                inset_seen: std::collections::HashSet::new(),
                inset_fixups: Vec::new(),
                inset_total: std::collections::HashMap::new(),
                fallback_free: Vec::new(),
                fallback_text: b.fallback_text,
                wrap_limits: wrap_limits.clone(),
                group: 0,
                group_stats: Vec::new(),
                cuts: 0,
            };
            let h = il.run(pieces, inside_marker.as_ref());
            il.resolve_insets();
            group_stats = std::mem::take(&mut il.group_stats);
            cuts = il.cuts;
            clamped = il.done;
            end_overflow = il.end_overflow;
            empty_inlines = std::mem::take(&mut il.empty_inlines);
            reversed = il.reversed;
            h
        };
        if passes > 0 {
            if first_pass {
                first_pass = false;
                plain_cuts = cuts;
                let last = group_stats.len().saturating_sub(1);
                groups = group_stats
                    .iter()
                    .enumerate()
                    .map(|(g, &(n, used, orphan))| {
                        let wanted = if pretty { g == last && orphan && (2..=12).contains(&n) } else { (2..=6).contains(&n) };
                        // (Beside floats lines are shorter than the
                        // widest one: start from no reduction at all.)
                        let widest = if bfc.is_empty() { used.min(cb.width) } else { cb.width };
                        (0.0, widest, n, wanted)
                    })
                    .collect();
                if clamped || !groups.iter().any(|g| g.3) {
                    passes = 0;
                }
            } else {
                passes -= 1;
                for (g, st) in groups.iter_mut().enumerate().filter(|(_, st)| st.3) {
                    let limit = wrap_limits.get(g).copied().flatten().unwrap_or(f32::MAX);
                    let (n, used, _) = group_stats.get(g).copied().unwrap_or((usize::MAX, f32::MAX, false));
                    let cut = (cuts & !plain_cuts) & (1 << g.min(63)) != 0;
                    if !clamped && !cut && n <= st.2 && used <= limit + 0.01 {
                        st.1 = limit.min(st.1);
                    } else {
                        st.0 = limit;
                    }
                }
            }
            if passes > 1 && groups.iter().any(|g| g.3 && g.1 - g.0 > 0.5) {
                wrap_limits = groups.iter().map(|g| g.3.then_some(if g.1 - g.0 > 0.5 { (g.0 + g.1) / 2.0 } else { g.1 })).collect();
                continue;
            }
            let finals: Vec<Option<f32>> = groups.iter().map(|g| g.3.then_some(g.1)).collect();
            if passes > 0 && wrap_limits != finals {
                // The final layout at the narrowest widths that fit.
                wrap_limits = finals;
                passes = 0;
                continue;
            }
        }
        b.items = items;
        if let (Some(n), Some(c)) = (outer_clamp, self.clamp.as_mut()) {
            if c.record {
                c.bottoms.extend(lines.iter().map(|l| l.rect.bottom()));
                c.open_margins.extend(lines.iter().map(|_| Margins::default()));
            }
            c.remaining = n.saturating_sub(lines.len());
            if c.remaining == 0 {
                c.bottom = lines.last().map(|l| l.rect.bottom());
                // The clamp line ended this paragraph: an ellipsis is
                // needed only if content follows elsewhere.
                c.final_hit = !clamped;
            }
        }
        if b.style.writing_mode == rabbithole_style::WritingMode::VerticalLr && b.style.layout_transposed {
            mirror_reflected_lines(&mut lines, &mut b.children);
        }
        // (A clearing break does not let the trim cut into the floats.)
        let clear_floor = clear_break.then(|| bfc.max_bottom() - b.content_rect.y);
        let height = self.trim_text_box(b, &mut lines, height, clear_floor, self.trim_eff);
        // The height of a clamped container ends at its trimmed last line.
        if self.trim_eff.1 {
            if let Some(c) = self.clamp.as_mut().filter(|c| outer_clamp.is_some() && c.remaining == 0 && c.bottom.is_some()) {
                c.bottom = Some(b.content_rect.y + height);
            }
        }
        // Keep the natural line for scrolling, ranges and hit testing.
        // Only a marker's metrics are shared by all overflowing lines.
        let skip_last = clamped && cstyle.block_ellipsis.is_some();
        let marker = if ellipsis && lines.iter().take(lines.len().saturating_sub(usize::from(skip_last))).enumerate().any(|(index, line)| {
            let rtl = crate::ellipsis::line_rtl(&cstyle, index, reversed.as_deref().map(Vec::as_slice));
            line.fragments.iter().any(|f| {
                !matches!(f.kind, FragmentKind::InlineBox { .. }) && if rtl {
                    f.rect.x < line.rect.x - 0.5
                } else {
                    f.rect.right() > line.rect.right() + 0.5
                }
            })
        }) {
            Some(self.overflow_marker(&cstyle, skip_last, reversed))
        } else {
            None
        };
        b.lines = lines;
        b.empty_inlines = (!empty_inlines.is_empty()).then(|| empty_inlines.into_boxed_slice());
        let mut marker = marker;
        if let Some(marker) = &mut marker {
            marker.prepare(b, &mut self.measurer);
        }
        if marker.is_some() || (clips && end_overflow > 0.0) {
            b.inline_overflow = Some(Box::new(crate::ellipsis::InlineOverflow { end: end_overflow, marker }));
        }
        return height;
        }
    }

    /// The distances from the baseline of a line whose root inline box has
    /// `style` to its `text-box-edge`: (over edge above, under edge below).
    fn text_edge_metrics(&mut self, style: &Rc<ComputedStyle>) -> (f32, f32) {
        use rabbithole_style::props::keyword_props::computed;
        let edge = computed(style, "text-box-edge").unwrap_or_default();
        let mut parts = edge.split(' ');
        let over = match parts.next() {
            Some("auto") | None => "text",
            Some(o) => o,
        };
        let under = match parts.next() {
            Some(u) => u,
            None if matches!(over, "ideographic" | "ideographic-ink") => over,
            // A lone `alphabetic` is the under edge (the over edge is `text`).
            None if over == "alphabetic" => "alphabetic",
            None => "text",
        };
        let m = self.text_metrics(style);
        let size = m.size;
        let over_metric = match over {
            "cap" => self.ctx.fonts.cap_height_em(&style.font_family_list, style.font_family, style.font_weight, style.is_italic()).map_or(m.asc, |c| c * size),
            "ex" => self.ctx.fonts.x_height_em(&style.font_family_list, style.font_family, style.font_weight, style.is_italic()).unwrap_or(0.5) * size,
            _ => m.asc,
        };
        let under_metric = match under {
            "alphabetic" => 0.0,
            _ => m.desc,
        };
        (over_metric, under_metric)
    }

    /// `text-box-trim` (CSS Inline 3 §6): remove the half-leading above the
    /// first line and below the last one, down to the `text-box-edge`
    /// metrics of the block's font. Returns the new content height.
    fn trim_text_box(&mut self, b: &mut LayoutBox, lines: &mut [crate::tree::LineBox], height: f32, clear_floor: Option<f32>, eff: (bool, bool)) -> f32 {
        if (!eff.0 && !eff.1) || lines.is_empty() || !trims_text_box(&b.style) {
            return height;
        }
        // The first line takes its metrics from `::first-line`; the last
        // one does too when it is the first.
        let first_style = b.node.and_then(|n| crate::pseudo_style(self.ctx.styles, n, rabbithole_css::PseudoElement::FirstLine)).unwrap_or_else(|| b.style.clone());
        let last_style = if lines.len() == 1 { first_style.clone() } else { b.style.clone() };
        // The distances above and below the lines' baseline to the edges at
        // the block start and end. A central baseline sits above the
        // alphabetic one the metrics are measured from; a `vertical-lr`
        // line is mirrored, its line-over side at the block end.
        let central = b.style.central_baseline();
        let flipped = b.style.writing_mode == rabbithole_style::WritingMode::VerticalLr;
        let mut edges = |style: &Rc<ComputedStyle>| {
            let (mut over, mut under) = self.text_edge_metrics(style);
            if central {
                let m = self.text_metrics(style);
                let shift = (m.asc - m.desc) / 2.0;
                over -= shift;
                under += shift;
            }
            if flipped { (under, over) } else { (over, under) }
        };
        let over_metric = edges(&first_style).0;
        let under_metric = edges(&last_style).1;
        let mut height = height;
        let top = if eff.0 {
            let first = &lines[0];
            first.baseline - first.rect.y - over_metric
        } else {
            0.0
        };
        let bottom = if eff.1 {
            let last = &lines[lines.len() - 1];
            last.rect.bottom() - last.baseline - under_metric
        } else {
            0.0
        };
        if top != 0.0 {
            for line in lines.iter_mut() {
                line.rect.y -= top;
                line.baseline -= top;
                for f in &mut line.fragments {
                    f.rect.y -= top;
                    f.baseline -= top;
                    if let crate::tree::FragmentKind::Box(i) = f.kind {
                        if let Some(c) = b.children.get_mut(i) {
                            c.translate(0.0, -top);
                        }
                    }
                }
            }
            height -= top;
        }
        // (Clearance below the trimmed line wins.)
        match clear_floor {
            Some(floor) => (height - bottom).max(floor.min(height + top)),
            None => height - bottom,
        }
    }
}

/// Can the lines of `style` be trimmed: horizontal ones, and vertical ones
/// laid out in the logical space of their subtree.
pub(crate) fn trims_text_box(style: &rabbithole_style::ComputedStyle) -> bool {
    style.writing_mode == rabbithole_style::WritingMode::HorizontalTb || style.layout_transposed
}

/// Does the box's own `text-box-trim` trim the block start and the block end
/// of its first and last formatted line?
pub(crate) fn own_text_box_trim(style: &rabbithole_style::ComputedStyle) -> (bool, bool) {
    if style.rare.is_none() {
        return (false, false);
    }
    match rabbithole_style::props::keyword_props::declared(style, "text-box-trim") {
        Some("trim-start") => (true, false),
        Some("trim-end") => (false, true),
        Some("trim-both") => (true, true),
        _ => (false, false),
    }
}

/// A `vertical-lr` subtree is laid out reflected about the diagonal, which
/// puts the line-over side of its lines at the block start: each line's
/// contents are mirrored across the line (the glyphs themselves are flipped
/// back when painted), so that the line-over side ends up on the right and
/// the baselines of all its contents coincide again. A line's baseline is
/// the mirrored one; fragments keep their own (painted) baselines.
fn mirror_reflected_lines(lines: &mut [crate::tree::LineBox], children: &mut [LayoutBox]) {
    for line in lines {
        let sum = 2.0 * line.rect.y + line.rect.h;
        line.baseline = sum - line.baseline;
        for f in &mut line.fragments {
            let dy = sum - 2.0 * f.rect.y - f.rect.h;
            f.rect.y += dy;
            f.baseline += dy;
            if let crate::tree::FragmentKind::Box(i) = f.kind {
                if let Some(c) = children.get_mut(i) {
                    c.translate(0.0, dy);
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
enum PFKind {
    Text { text: String, item: usize },
    Box(usize),
}

#[derive(Debug, Clone)]
struct PF {
    x: f32,
    w: f32,
    kind: PFKind,
}

#[derive(Debug, Clone)]
struct OpenInline {
    item: usize,
    /// Lower bound on the indices of its atomic and absolute children.
    first_child: usize,
    start_x: f32,
    started_here: bool,
    /// Cloning the decoration on a continuation does not repeat the margin.
    start_margin: bool,
    /// Where the box's start margin begins (the line position when it
    /// opened).
    origin_x: f32,
    /// The width of the collapsible space pending when the box opened: it
    /// moves the box's start once placed (dropped at a line end, it does
    /// not).
    pending: f32,
}

/// The first and last characters of the text of a combined composition or a
/// ruby pair's base.
fn atomic_text_ends(b: &LayoutBox) -> Option<(char, char)> {
    let holder = if b.ruby == 1 { b.children.iter().find(|c| c.ruby == 2)? } else { b.children.first()? };
    let mut texts = holder.items.iter().filter_map(|it| match it {
        InlineItem::Text { text, .. } => Some(text.trim_matches([' ', '\t', '\n', '\r', '\u{200B}'])),
        _ => None,
    }).filter(|t| !t.is_empty());
    let head = texts.next()?;
    let tail = texts.next_back().unwrap_or(head);
    Some((head.chars().next()?, tail.chars().next_back()?))
}

/// Original text interval, with the margin and decoration at each side.
struct InlineEdges {
    index: usize,
    a: usize,
    z: usize,
    start: (f32, f32),
    end: (f32, f32),
}

#[derive(Debug, Clone)]
struct BgFrag {
    x: f32,
    w: f32,
    item: usize,
    left_edge: bool,
    right_edge: bool,
    /// A collapsible space of the box's own text is pending at its end: the
    /// box takes it in if it is placed (not at a line end).
    tail_space: bool,
    /// Margin-only boxes need a temporary position while resolving bidi.
    spacing_only: bool,
    start_margin: bool,
    end_margin: bool,
}

#[derive(Debug, Default)]
struct Line {
    /// The paragraph direction bidi reordering used, when it ran.
    rtl: Option<bool>,
    /// Line advances from the block's content top. Adding a fractional
    /// height to an absolute f32 position at each line made the block's
    /// height depend on where it was first laid out.
    offset_y: f64,
    left: f32,
    right: f32,
    x: f32,
    frags: Vec<PF>,
    bg: Vec<BgFrag>,
    /// Inline elements ended on the line without a box to paint whose
    /// line height differs from the block's: empty or not, they still
    /// contribute their strut (CSS 2.1 §10.8.1).
    struts: Vec<usize>,
    pending_space: Option<(f32, usize)>,
    /// `text-autospace` space before the next word: added when that word
    /// is placed on this line (none at a line end).
    pending_gap: f32,
    has_content: bool,
    /// An inline box with inline-axis margins, borders or padding started or
    /// ended on the line: it is not empty (CSS Inline 3 §2.3) even without
    /// content.
    boxed: bool,
    open: Vec<OpenInline>,
    /// Index of the first fragment of the current unbreakable run.
    break_at: Option<usize>,
    /// The line's end for alignment (`right` may be narrower when lines
    /// are balanced).
    align_right: f32,
    /// Space added by justification.
    justified: f32,
    /// Where the block ellipsis starts: inline boxes end there, the marker
    /// belongs to the block (CSS Overflow 4 §4.3).
    ellipsis_x: Option<f32>,
    /// Per fragment, the justification space after each word separator
    /// (empty when none).
    frag_ws: Vec<f32>,
}

struct InlineLayout<'l, 'a> {
    lay: &'l mut Layouter<'a>,
    children: &'l mut Vec<LayoutBox>,
    items: &'l [InlineItem],
    cstyle: &'l Rc<ComputedStyle>,
    bfc: &'l mut Bfc,
    content_x: f32,
    content_y: f32,
    content_w: f32,
    cb_h: Option<f32>,
    strut: TextMetrics,
    /// The block's own strut, after a first line with a `::first-line`
    /// strut.
    later_strut: Option<TextMetrics>,
    lines: &'l mut Vec<LineBox>,
    cur: Line,
    pending_floats: Vec<usize>,
    /// Hypothetical block-level absolutes met after inline content: their
    /// static position is below the line they would have broken.
    pending_abs: Vec<usize>,
    /// Inline-level absolutes met on the current line, with their static
    /// x before the line is aligned (and mirrored, right to left).
    line_abs: Vec<(usize, f32)>,
    first_line: bool,
    /// The previous line ended with a forced break.
    after_forced: bool,
    /// The previous line ended inside a word of a joining script.
    join_next: bool,
    indent: f32,
    end_overflow: f32,
    /// See [`LayoutBox::empty_inlines`].
    empty_inlines: Vec<(rabbithole_dom::NodeId, f32, f32)>,
    /// Plaintext lines that use the opposite paragraph direction.
    reversed: Option<Box<Vec<usize>>>,
    /// `line-clamp`: lines that may be shown.
    max_lines: Option<usize>,
    /// Ellipsize the clamp line even when it ends the paragraph.
    ellipsize_final: bool,
    /// Set for the last `finish_line` call (no content follows).
    final_flush: bool,
    /// Line clamp reached: remaining content is dropped.
    done: bool,
    /// Some inline element has a `unicode-bidi` other than `normal`.
    bidi_items: bool,
    /// Relative offsets per item / atomic child (see [`relative_offsets`]).
    rel: Vec<(f32, f32)>,
    rel_kids: Vec<(f32, f32)>,
    /// Lines wrap at this width (`text-wrap: balance`) but align in the
    /// full one.
    wrap_limits: Vec<Option<f32>>,
    /// The current group of lines (between forced breaks).
    group: usize,
    /// Per group: line count and widest line content (trailing hanging
    /// spaces and justification excluded).
    group_stats: Vec<(usize, f32, bool)>,
    /// Groups (a bit each) where a word was cut to fit a line, or made its
    /// line move below a float.
    cuts: u64,
    /// See [`open_parents`].
    parent_open: Vec<Option<usize>>,
    /// Baseline raises and groups computed once for the paragraph.
    in_inline: &'l InlineNesting,
    /// Inline elements with decoration insets already met on a line.
    inset_seen: std::collections::HashSet<usize>,
    inset_fixups: Vec<InsetFixup>,
    /// Inline size of the text of each inset decorating box, all lines.
    inset_total: std::collections::HashMap<usize, f32>,
    /// Per text item: 1 when font fallback draws none of its text, 2 when
    /// it may (0 not known yet), for `line-height: normal`.
    fallback_free: Vec<u8>,
    /// See `LayoutBox::fallback_text`.
    fallback_text: bool,
}

/// The extents above and below the line's baseline of the fonts that
/// fallback uses for a text fragment with `line-height: normal` (CSS
/// Inline 3 §5.1; Blink's used fonts), each with its own half-leading;
/// `None` when there are none. Whether fallback draws any of a text item
/// is found once per item (`memo`) for all its fragments.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn fallback_extents(memo: &mut Vec<u8>, lay: &Layouter, items: &[InlineItem], cstyle: &Rc<ComputedStyle>, item: usize, text: &str, tm: &TextMetrics, shift: f32) -> Option<(f32, f32)> {
    let st = item_style(items, cstyle, item);
    if st.line_height.is_some() || st.line_height_tight {
        return None;
    }
    if let Some(InlineItem::Text { text: all, .. }) = items.get(item) {
        if memo.is_empty() {
            *memo = vec![0; items.len()];
        }
        if memo[item] == 0 {
            memo[item] = if lay.ctx.fonts.fallback_faces(tm.font, all).is_empty() { 1 } else { 2 };
        }
        if memo[item] == 1 {
            return None;
        }
    }
    let mut out: Option<(f32, f32)> = None;
    for ff in lay.ctx.fonts.fallback_faces(tm.font, text) {
        let m = lay.ctx.fonts.metrics(ff, tm.size);
        let (above, below) = line_extents(m, None, false);
        let (fa, fd) = (above + shift, below - shift);
        out = Some(out.map_or((fa, fd), |(a, d)| (a.max(fa), d.max(fd))));
    }
    out
}

impl<'l, 'a> InlineLayout<'l, 'a> {
    fn style(&self, idx: usize) -> &Rc<ComputedStyle> {
        item_style(self.items, self.cstyle, idx)
    }

    /// Per applied decoration of text item `item` (a fragment at `x`, `w`
    /// wide), the line extent relative to `x` when its decorating inline
    /// box insets it (`text-decoration-inset` at the box's start and end).
    /// The extents are resolved once all lines are laid out (percentages
    /// refer to the box's whole inline size): this records them.
    fn decoration_extents(&mut self, item: usize, style: &ComputedStyle, box_ext: &std::collections::HashMap<usize, (f32, f32)>, x: f32, w: f32, frag: usize) {
        let list = &style.applied_decorations;
        let mut chain = Vec::new();
        let mut p = self.parent_open.get(item).copied().flatten();
        while let Some(o) = p {
            if self.style(o).text_decoration.any() {
                chain.push(o);
            }
            p = self.parent_open[o];
        }
        chain.reverse();
        if chain.len() > list.len() {
            return;
        }
        let first = list.len() - chain.len();
        for (j, &o) in chain.iter().enumerate() {
            let d = &list[first + j];
            let Some(&(lo, hi)) = box_ext.get(&o) else { continue };
            let starts = !self.inset_seen.contains(&o);
            let ends = !self.cur.open.iter().any(|e| e.item == o);
            self.inset_fixups.push(InsetFixup {
                line: self.lines.len(),
                frag,
                deco: first + j,
                open: o,
                lo: lo - x,
                hi: hi - x,
                w,
                inset: (if starts { Some(d.inset.0) } else { None }, if ends { Some(d.inset.1) } else { None }),
            });
        }
        // The block container's own decoration (the entry before the
        // inline elements' ones).
        if first > 0 && has_inset(self.cstyle) {
            let d = &list[first - 1];
            if d.lines == self.cstyle.text_decoration && d.inset == self.cstyle.text_decoration_inset {
                if let Some(&(lo, hi)) = box_ext.get(&BLOCK_BOX) {
                    let starts = !self.inset_seen.contains(&BLOCK_BOX);
                    let ends = self.final_flush;
                    self.inset_fixups.push(InsetFixup {
                        line: self.lines.len(),
                        frag,
                        deco: first - 1,
                        open: BLOCK_BOX,
                        lo: lo - x,
                        hi: hi - x,
                        w,
                        inset: (if starts { Some(d.inset.0) } else { None }, if ends { Some(d.inset.1) } else { None }),
                    });
                }
            }
        }
    }

    /// Resolve the recorded decoration insets (see `decoration_extents`).
    fn resolve_insets(&mut self) {
        let fixups = std::mem::take(&mut self.inset_fixups);
        for fx in fixups {
            let cw = self.content_w;
            let edges = if fx.open == BLOCK_BOX {
                0.0
            } else {
                let style = self.style(fx.open).clone();
                style.padding.left.resolve_or_zero(cw) + style.padding.right.resolve_or_zero(cw) + style.border_width.left + style.border_width.right
            };
            let base = self.inset_total.get(&fx.open).copied().unwrap_or(0.0) + edges;
            let l = fx.lo + fx.inset.0.map(|v| v.resolve_or_zero(base)).unwrap_or(0.0);
            let r = fx.hi - fx.inset.1.map(|v| v.resolve_or_zero(base)).unwrap_or(0.0);
            let a = if fx.lo.abs() < 0.01 { l } else { l.max(0.0) };
            let b = if (fx.w - fx.hi).abs() < 0.01 { r } else { r.min(fx.w) };
            if let Some(FragmentKind::Text { decoration_info: Some(info), .. }) = self.lines.get_mut(fx.line).and_then(|ln| ln.fragments.get_mut(fx.frag)).map(|f| &mut f.kind) {
                if let Some(entry) = info.list.get_mut(fx.deco) {
                    entry.extent = Some((a, b));
                }
            }
        }
    }

    fn rel_of(&self, idx: usize) -> (f32, f32) {
        self.rel.get(idx).copied().unwrap_or((0.0, 0.0))
    }

    fn strut_h(&self) -> f32 {
        (self.strut.above + self.strut.below).max(0.0)
    }

    fn line_y(&self) -> f32 {
        (f64::from(self.content_y) + self.cur.offset_y) as f32
    }

    /// Clearance and floats supply an absolute position in the BFC.
    fn move_line_to(&mut self, y: f32) {
        self.cur.offset_y = f64::from(y) - f64::from(self.content_y);
    }

    fn start_line(&mut self) {
        let y = self.line_y();
        let (l, r) = self.bfc.inline_available(y, self.strut_h().max(1.0), self.content_x, self.content_w);
        self.cur.rtl = None;
        self.cur.left = l;
        self.cur.align_right = r;
        self.cur.right = match self.wrap_limits.get(self.group).copied().flatten() {
            Some(w) => (r - (self.content_w - w).max(0.0)).max(l),
            None => r,
        };
        self.cur.x = l + if self.indented() { self.indent } else { 0.0 };
        self.cur.frags.clear();
        self.cur.bg.clear();
        self.cur.struts.clear();
        self.cur.pending_space = None;
        self.cur.pending_gap = 0.0;
        self.cur.has_content = false;
        self.cur.boxed = false;
        self.cur.break_at = None;
        self.cur.justified = 0.0;
        self.cur.ellipsis_x = None;
        self.cur.frag_ws.clear();
        let x = self.cur.x;
        for o in &mut self.cur.open {
            // The caller restores boxes that move to this line whole.
            // Charging a cloned opening here would duplicate their edge.
            if o.start_x == f32::MAX { continue; }
            o.start_x = x;
            o.started_here = false;
            o.start_margin = false;
            o.pending = 0.0;
        }
        // Clone the margin as well as the opening edge (CSS Break 3
        // §5.4). A continuation is still not a fresh inline after a
        // trailing line break, so it cannot make a line on its own.
        if self.cur.open.iter().any(|o| self.items_clone(o.item)) {
            let cw = self.content_w;
            let mut x = x;
            for i in 0..self.cur.open.len() {
                if self.cur.open[i].start_x == f32::MAX { continue; }
                self.cur.open[i].start_x = x;
                self.cur.open[i].origin_x = x;
                let st = self.style(self.cur.open[i].item);
                if st.box_decoration_clone {
                    let (margin, edge) = inline_edge(st, cw, opening_right(st));
                    self.cur.open[i].start_margin = margin != 0.0;
                    self.cur.open[i].start_x += margin;
                    x += margin + edge;
                }
            }
            self.cur.x = x;
        }
    }

    fn items_clone(&self, item: usize) -> bool {
        self.style(item).box_decoration_clone
    }

    /// A box after the clamp point, which gets no place.
    fn hide(&mut self, child: usize) {
        let c = &mut self.children[child];
        c.unplace(self.content_x, self.content_y);
        c.clamped = true;
    }

    fn run(&mut self, pieces: &[Piece], marker: Option<&(Rc<str>, f32)>) -> f32 {
        self.start_line();
        // Boxes hidden by an earlier clamped layout show again (only
        // line-clamp sets the flag: skip the walk otherwise).
        if self.max_lines.is_some() || self.children.iter().any(|c| c.clamped) {
            for p in pieces {
                if let Piece::Float(c) | Piece::Atomic(c, _) | Piece::Abs(c) = p {
                    self.children[*c].clamped = false;
                }
            }
        }
        if let Some((text, width)) = marker {
            self.place_word(text.clone(), *width, MARKER_ITEM, false, &[]);
        }
        // Flattening assigns child indices in logical order. Keep the
        // next one so an inline never has to scan past its own content.
        let mut next_child = 0;
        for (i, p) in pieces.iter().enumerate() {
            if self.done {
                // After the clamp point: floats that were not placed are
                // hidden (and atomic inlines, below).
                // (An absolutely positioned box is hidden only when its
                // containing block is a positioned inline box that starts
                // after the clamp point; otherwise it keeps its place.)
                let mut positioned: Vec<bool> = Vec::new();
                for q in &pieces[i..] {
                    match q {
                        Piece::Float(c) => self.hide(*c),
                        Piece::Open(it) => positioned.push(self.style(*it).position != rabbithole_style::Position::Static),
                        Piece::Close(_) => {
                            positioned.pop();
                        }
                        Piece::Abs(c) if positioned.contains(&true) && self.children[*c].style.position == rabbithole_style::Position::Absolute => self.hide(*c),
                        // (Its hypothetical box would follow the last line.)
                        Piece::Abs(c) => {
                            self.children[*c].static_pos = (self.content_x, self.line_y());
                            self.children[*c].static_align = None;
                        }
                        _ => {}
                    }
                }
                for c in std::mem::take(&mut self.pending_floats) {
                    self.hide(c);
                }
                break;
            }
            match p {
                Piece::Word {
                    text,
                    width,
                    item,
                    break_before,
                } => self.place_word(text.clone(), *width, *item, *break_before, &pieces[i + 1..]),
                Piece::Space { width, item } => {
                    if self.cur.has_content {
                        // Spaces only follow one another around a
                        // zero-width space, which does not collapse them.
                        if self.cur.pending_space.is_some() {
                            self.consume_pending_space();
                        }
                        self.cur.pending_space = Some((*width, *item));
                    }
                }
                Piece::Open(i) => self.open(*i, next_child),
                Piece::Close(i) => self.close(*i),
                Piece::Atomic(c, before) => {
                    self.place_atomic(*c, *before, self.closing_edges(&pieces[i + 1..]));
                    next_child = *c + 1;
                }
                Piece::Float(c) => self.place_float(*c),
                Piece::Abs(c) => {
                    next_child = *c + 1;
                    // A hypothetical block starts at its block container's
                    // edge, even when the absolute occurs after inline text.
                    let block = !self.children[*c].style.display_before_blockification.is_inline_level();
                    let x = if block {
                        self.content_x + if self.cstyle.direction == Direction::Rtl { self.content_w } else { 0.0 }
                    } else {
                        self.cur.x
                    };
                    let y = self.line_y();
                    let (rx, ry) = self.rel_kids.get(*c).copied().unwrap_or((0.0, 0.0));
                    self.children[*c].static_pos = (x + rx, y + ry);
                    if block && self.cur.has_content {
                        self.pending_abs.push(*c);
                    }
                    if !block {
                        self.line_abs.push((*c, x));
                    }
                    self.children[*c].static_align = None;
                }
                Piece::Break => {
                    // What follows the last allowed line makes no line of its
                    // own: nothing was cut (CSS Overflow 4 §4.4, phantom line
                    // boxes of CSS Inline 3).
                    if self.max_lines.is_some_and(|n| self.lines.len() + 1 >= n) && self.only_phantom(&pieces[i + 1..]) {
                        self.final_flush = true;
                    }
                    self.finish_line(true)
                }
                Piece::ClearBreak(c) => {
                    self.finish_line(true);
                    let y = self.bfc.clear_y(*c);
                    if y > self.line_y() {
                        self.move_line_to(y);
                        self.start_line();
                    }
                }
                Piece::Gap(w) => {
                    if self.cur.has_content {
                        self.cur.pending_gap += w;
                    }
                }
            }
        }
        if !self.done {
            self.final_flush = true;
            self.finish_line(false);
        }
        if self.done {
            // The atomic inlines on none of the lines: after the clamp point,
            // moved past the last line, or displaced by its ellipsis.
            for p in pieces {
                if let Piece::Atomic(c, _) = p {
                    if !self.lines.iter().any(|l| l.fragments.iter().any(|f| matches!(f.kind, FragmentKind::Box(b) if b == *c))) {
                        self.hide(*c);
                    }
                }
            }
        }
        // Floats still pending go at the current y.
        let pending = std::mem::take(&mut self.pending_floats);
        for c in pending {
            self.layout_float_at(c, self.line_y());
        }
        self.cur.offset_y.max(0.0) as f32
    }

    fn open(&mut self, i: usize, first_child: usize) {
        let style = self.style(i).clone();
        let cw = self.content_w;
        let (margin, decoration) = inline_edge(&style, cw, opening_right(&style));
        let start = margin + decoration;
        if start != 0.0 {
            self.cur.boxed = true;
        }
        // The box (its border edge) starts after its margin, and after the
        // collapsible space pending before it once that space is placed
        // (with the next content, inside the box, where it is invisible).
        let pending = if self.cur.has_content { self.pending_w() } else { 0.0 };
        self.cur.open.push(OpenInline {
            item: i,
            first_child,
            start_x: self.cur.x + margin,
            started_here: true,
            start_margin: margin != 0.0,
            origin_x: self.cur.x,
            pending,
        });
        self.cur.x += start;
    }

    fn close(&mut self, i: usize) {
        let pos = match self.cur.open.iter().rposition(|o| o.item == i) {
            Some(p) => p,
            None => return,
        };
        let o = self.cur.open.remove(pos);
        let style = self.style(i).clone();
        let cw = self.content_w;
        let (margin, decoration) = inline_edge(&style, cw, !opening_right(&style));
        let end = self.cur.x + decoration;
        // (Only a box that started on the line: the end of one continued
        // from the previous line, after a forced break, makes no line.)
        if (end != self.cur.x || margin != 0.0) && o.started_here {
            self.cur.boxed = true;
        }
        if o.started_here && style.layout_vertical_align() == VerticalAlign::Baseline && !needs_bg(&style) && (style.line_height != self.cstyle.line_height || style.font_size != self.cstyle.font_size) && !self.cstyle.line_height_tight {
            self.cur.struts.push(i);
        }
        // An empty inline on a real line has a zero-width box, even
        // without decoration. Record it here, before bidi and alignment,
        // so its offsets track the text. Do not make a line for it.
        // The child's outer margin belongs to this inline's border
        // box even when neither box paints a background.
        let nested_margin = self.cur.bg.last().is_some_and(|b| b.item > i && (b.start_margin || b.end_margin));
        let visible = needs_bg(&style) || nested_margin || (o.started_here && end == o.start_x && item_elem(self.items, i).is_some());
        if visible || margin != 0.0 || o.start_margin {
            let tail_space = end == self.cur.x && margin == 0.0 && self.cur.has_content && self.cur.pending_space.is_some_and(|(_, item)| item > i && item != MARKER_ITEM);
            let mut bg = BgFrag {
                x: o.start_x,
                w: (end - o.start_x).max(0.0),
                item: i,
                left_edge: o.started_here || style.box_decoration_clone,
                right_edge: true,
                tail_space,
                spacing_only: !visible,
                start_margin: o.start_margin,
                end_margin: margin != 0.0,
            };
            self.orient_edges(&mut bg, self.cur.bg.len(), o.first_child);
            self.cur.bg.push(bg);
        }
        self.cur.x = end + margin;
    }

    /// The line builder advances in the block's direction. An inline
    /// that runs the other way charges its own opening decoration
    /// first for wrapping, then needs that decoration after its content.
    /// Exchange physical sides before L2, preserving the total advance.
    /// This also works for empty inlines and negative margins, where the
    /// visual span alone does not identify which runs belong to the box.
    fn orient_edges(&mut self, bg: &mut BgFrag, closed: usize, first_child: usize) -> f32 {
        let i = bg.item;
        let style = self.style(i);
        if style.direction == self.cstyle.direction {
            return 0.0;
        }
        let rtl = style.direction == Direction::Rtl;
        let edge = |right: bool, side: bool| if side { inline_edge(style, self.content_w, right) } else { (0.0, 0.0) };
        let (a, start) = edge(rtl, bg.left_edge);
        let (z, end) = edge(!rtl, bg.right_edge);
        bg.x += z - a;
        std::mem::swap(&mut bg.left_edge, &mut bg.right_edge);
        std::mem::swap(&mut bg.start_margin, &mut bg.end_margin);
        let dx = (z + end) - (a + start);
        if dx == 0.0 {
            return 0.0;
        }
        // Still in logical order. The descendants form a suffix of the
        // text, closed boxes and hypothetical inlines placed so far.
        for f in self.cur.frags.iter_mut().rev() {
            match f.kind {
                PFKind::Text { item, .. } if item >= self.items.len() => continue,
                PFKind::Text { item, .. } if item <= i => break,
                PFKind::Box(c) if c < first_child => break,
                _ => f.x += dx,
            }
        }
        for b in self.cur.bg[..closed].iter_mut().rev().take_while(|b| b.item > i) {
            b.x += dx;
        }
        for (c, x) in self.line_abs.iter_mut().rev() {
            if *c < first_child { break; }
            *x += dx;
        }
        dx
    }

    /// Distance from the content box's start edge to the line's start
    /// (floats shorten lines; tab stops are measured from the content box).
    fn line_start_offset(&self) -> f32 {
        if self.cstyle.direction == Direction::Rtl {
            (self.content_x + self.content_w - self.cur.align_right).max(0.0)
        } else {
            (self.cur.left - self.content_x).max(0.0)
        }
    }

    /// Is the current line indented (`text-indent`)? The first line, also
    /// those after a forced break with `each-line`; `hanging` inverts it.
    fn indented(&self) -> bool {
        let flags = self.cstyle.text_indent_flags;
        let first = self.first_line || (flags & 1 != 0 && self.after_forced);
        first != (flags & 2 != 0)
    }

    /// Margin and decoration at the end of each cloned fragment.
    fn clone_end(&self, item: usize) -> (f32, f32) {
        let st = self.style(item);
        if st.box_decoration_clone {
            inline_edge(st, self.content_w, !opening_right(st))
        } else {
            (0., 0.)
        }
    }

    /// Would `rest` leave only a phantom line: collapsible spaces and
    /// inline boxes without margins, borders or padding?
    fn only_phantom(&self, rest: &[Piece]) -> bool {
        rest.iter().all(|p| match p {
            Piece::Space { .. } | Piece::Gap(_) | Piece::Close(_) => true,
            Piece::Open(i) => {
                let style = self.style(*i);
                inline_edge(style, self.content_w, false) == (0., 0.) && inline_edge(style, self.content_w, true) == (0., 0.)
            }
            _ => false,
        })
    }

    fn clone_end_w(&self) -> f32 {
        self.cur.open.iter().map(|o| {
            let (margin, edge) = self.clone_end(o.item);
            margin + edge
        }).sum()
    }

    /// Closing edges move with their last inline, including when a
    /// descendant ends a stack of nested spans. Cloned decorations are
    /// already reserved on every line along with their margins.
    fn closing_edges(&self, tail: &[Piece]) -> f32 {
        let mut width = 0.0;
        for piece in tail {
            match piece {
                Piece::Close(i) => {
                    let style = self.style(*i);
                    if style.box_decoration_clone { continue; }
                    let (margin, edge) = inline_edge(style, self.content_w, !opening_right(style));
                    width += margin + edge;
                }
                Piece::Space { .. } | Piece::Abs(_) => {}
                _ => break,
            }
        }
        width
    }

    fn pending_w(&self) -> f32 {
        self.cur.pending_space.map(|p| p.0).unwrap_or(0.0) + self.cur.pending_gap
    }

    fn place_word(&mut self, text: Rc<str>, width: f32, item: usize, break_before: bool, tail: &[Piece]) {
        let wraps = self.style(item).white_space.wraps();
        let closing = if wraps || break_before { self.closing_edges(tail) } else { 0.0 };
        let mut policy = break_policy(self.style(item));
        // `auto-phrase` falls back to ordinary breaking only inside
        // ideographic text too long for a line.
        if self.style(item).word_break == rabbithole_style::WordBreak::AutoPhrase && !text.chars().any(|c| c as u32 >= 0x2E80) {
            policy = BreakPolicy::Never;
        }
        let mut text: String = text.to_string();
        let mut width = width;
        let tab = text == "\t";
        let mut break_before = break_before;
        let mut guard = 0;
        // The rest of a word split at a line end.
        let mut is_tail = false;
        loop {
            guard += 1;
            if self.done {
                return;
            }
            // An opening mark that moves to a new line is no longer
            // adjacent to the previous glyph. Re-measure it before fitting.
            if !self.cur.has_content && self.style(item).font_features.as_ref().and_then(|f| f.punctuation_trim).is_some_and(|(a, b)| a != b) {
                let style = self.style(item).clone();
                let font = self.lay.run_font(&style, true);
                width = self.lay.measurer.width(font, style.font_size, &text)
                    + style.letter_spacing * rabbithole_gfx::font::letter_spaced_chars(&text) as f32;
            }
            if tab {
                let pos = self.cur.x + self.pending_w() - self.cur.left + self.line_start_offset();
                let style = self.style(item).clone();
                width = self.lay.tab_width(self.cstyle, &style, pos);
            }
            if !wraps && !break_before {
                self.push_text(text, width, item, false);
                return;
            }
            // (The letter-spacing after the word is dropped at a line end.)
            let trailing_ls = if self.cstyle.line_height_tight { 0.0 } else { self.style(item).letter_spacing.max(0.0) };
            // Other space separators (U+3000...) at the end of a line hang
            // as well, whatever `white-space` says (but `break-spaces`).
            let sep_hang = if wraps && text.chars().next_back().is_some_and(lb::is_space_separator) &&  !self.style(item).white_space.is_break_spaces() {
                let st = self.style(item).clone();
                let font = self.lay.font_for(&st);
                let sep: String = text.chars().rev().take_while(|c| lb::is_space_separator(*c)).collect();
                (self.lay.measurer.width(font, st.font_size, &sep) + st.letter_spacing * rabbithole_gfx::font::letter_spaced_chars(&sep) as f32).min(width)
            } else {
                0.0
            };
            // The word must fit on its own. Negative end margins can
            // compensate for decoration but cannot pull back a glyph
            // already past the break. Atomic boxes fit as a whole.
            let cloned = self.clone_end_w();
            let end = (cloned + closing).max(0.0);
            let fits = self.cur.x + self.pending_w() + width - trailing_ls - sep_hang + end <= self.cur.right + 0.01;
            // Preserved spaces at the end of a `pre-wrap` line hang: they
            // never move to the next line (CSS Text 3 §4.1.3).
            // (Other space separators hang the same way when they follow
            // preserved spaces or text, but after a collapsible space they
            // start the next line, as in browsers.)
            let hangs = wraps && !self.style(item).white_space.is_break_spaces() && self.cur.has_content && !text.is_empty()
                && text.chars().all(|c| c == ' ' || c == '\t' || (self.cur.pending_space.is_none() && lb::is_space_separator(c)));
            if fits || hangs || guard > 10_000 {
                self.push_text(text, width, item, break_before);
                return;
            }
            // Nothing on a line shortened by floats yet and the word does
            // not fit beside them: the line moves down past them
            // (CSS 2.1 §9.5), even when it overflows the full width too.
            // (Only on the first line: later ones keep their place, as in
            // browsers.)
            if self.lines.is_empty() && !is_tail && wraps && policy != BreakPolicy::Anywhere && !self.cur.has_content && self.cur.frags.is_empty() && self.cur.right - self.cur.left < self.content_w - 0.01 {
                if let Some(ny) = self.bfc.next_y(self.line_y()) {
                    let (l, r) = self.bfc.inline_available(ny, self.strut_h().max(1.0), self.content_x, self.content_w);
                    self.cuts |= 1 << self.group.min(63);
                    self.move_line_to(ny);
                    self.narrow_line(l, r);
                    continue;
                }
            }
            // (A word that does not wrap moves whole to the next line,
            // however the words around it may be cut.)
            if self.cur.has_content && (policy != BreakPolicy::Anywhere || !wraps) {
                if break_before {
                    // A soft hyphen whose hyphenation character would
                    // overflow the line is not an opportunity (CSS Text 3
                    // §5.4): the line ends at the one before it.
                    if let Some(idx) = self.cur.break_at.filter(|i| *i > 0 && self.hyphen_overflows()) {
                        self.carry_over(idx);
                        continue;
                    }
                    self.break_before_open_boxes();
                    break_before = false;
                    continue;
                }
                if self.split_last_anywhere() {
                    continue;
                }
                if let Some(idx) = self.cur.break_at.filter(|i| *i > 0) {
                    self.carry_over(idx);
                    continue;
                }
            }
            if policy == BreakPolicy::Never || !wraps {
                // The word may not be split: it overflows the line.
                self.push_text(text, width, item, break_before);
                return;
            }
            // Split the word by characters.
            let avail = self.cur.right - self.cur.x - self.pending_w() - cloned.max(0.0);
            let (head, head_w, tail) = self.split_to_fit(&text, item, avail, end - cloned.max(0.0), !self.cur.has_content, policy == BreakPolicy::Anywhere);
            if head.is_empty() {
                if self.cur.has_content {
                    if break_before || policy != BreakPolicy::Anywhere {
                        self.break_before_open_boxes();
                        break_before = false;
                        continue;
                    }
                    if self.split_last_anywhere() {
                        continue;
                    }
                    if let Some(idx) = self.cur.break_at.filter(|i| *i > 0) {
                        self.carry_over(idx);
                        continue;
                    }
                    // Glued to what precedes with no opportunity: it
                    // overflows.
                    self.push_text(text, width, item, break_before);
                    return;
                }
                // Cannot happen (split forces one char on an empty line).
                self.push_text(text, width, item, break_before);
                return;
            }
            self.push_text(head, head_w, item, break_before);
            if tail.is_empty() {
                return;
            }
            if policy == BreakPolicy::IfNeeded {
                self.cuts |= 1 << self.group.min(63);
            }
            self.finish_line(false);
            let style = self.style(item).clone();
            let font = self.lay.font_for(&style);
            width = self.lay.measurer.width(font, style.font_size, &tail) + style.letter_spacing * rabbithole_gfx::font::letter_spaced_chars(&tail) as f32;
            text = tail;
            is_tail = true;
            break_before = false;
        }
    }

    /// Longest prefix of `text` fitting in `avail`. Forces at least one
    /// character when `force`.
    /// Width of `text` in item `item`'s style (as `split_to_fit` measures).
    fn text_width(&mut self, text: &str, item: usize) -> f32 {
        let style = self.style(item).clone();
        let font = self.lay.font_for(&style);
        self.lay.measurer.width(font, style.font_size, text) + style.letter_spacing * rabbithole_gfx::font::letter_spaced_chars(text) as f32
    }

    /// Content glued to the end of the line does not fit: when the line
    /// ends with a `break-all` / `anywhere` word (kept whole), cut it at its
    /// last opportunity and carry the rest to the next line with what
    /// follows. Returns whether it did.
    fn split_last_anywhere(&mut self) -> bool {
        let n = self.cur.frags.len();
        if n == 0 || self.cur.pending_space.is_some() {
            return false;
        }
        let Some(PF { x, kind: PFKind::Text { text, item }, .. }) = self.cur.frags.last() else { return false };
        let (x, item) = (*x, *item);
        if item == MARKER_ITEM || break_policy(self.style(item)) != BreakPolicy::Anywhere || !self.style(item).white_space.wraps() {
            return false;
        }
        let text = text.clone();
        let mut points = Vec::new();
        lb::split_points(&line_rules(self.style(item)), &text, &mut points);
        let Some(&p) = points.last() else { return false };
        let head = text[..p].to_string();
        let tail = text[p..].to_string();
        let head_w = self.text_width(&head, item);
        let tail_w = self.text_width(&tail, item);
        if let Some(PF { w, kind: PFKind::Text { text, .. }, .. }) = self.cur.frags.last_mut() {
            *text = head;
            *w = head_w;
        }
        self.cur.frags.push(PF { x: x + head_w, w: tail_w, kind: PFKind::Text { text: tail, item } });
        self.cur.x = x + head_w + tail_w;
        self.carry_over(n);
        true
    }

    /// `opportunities`: cut only at the word's line break opportunities
    /// (`break-all`, `anywhere`), not between any characters.
    fn split_to_fit(&mut self, text: &str, item: usize, avail: f32, closing: f32, force: bool, opportunities: bool) -> (String, f32, String) {
        let style = self.style(item).clone();
        let font = self.lay.font_for(&style);
        let size = style.font_size;
        let ls = style.letter_spacing;
        let mut best_end = 0;
        let mut best_w = 0.0;
        let mut count = 0;
        let mut points = Vec::new();
        if opportunities {
            lb::split_points(&line_rules(&style), text, &mut points);
            points.push(text.len());
        }
        let mut next_point = 0;
        for (i, ch) in text.char_indices() {
            let end = i + ch.len_utf8();
            if !rabbithole_gfx::font::is_zero_width(ch) {
                count += 1;
            }
            if opportunities {
                if points.get(next_point) != Some(&end) {
                    continue;
                }
                next_point += 1;
                let w = self.lay.measurer.width(font, size, &text[..end]) + ls * count as f32;
                if w + (if end == text.len() { closing } else { 0.0 }) <= avail + 0.01 || (force && best_end == 0) {
                    best_end = end;
                    best_w = w;
                    continue;
                }
                break;
            }
            // Only whole grapheme clusters are kept.
            if text[end..].chars().next().is_some_and(extends_cluster) || ch == '\u{200D}' {
                continue;
            }
            let w = self.lay.measurer.width(font, size, &text[..end]) + ls * count as f32;
            if w + (if end == text.len() { closing } else { 0.0 }) <= avail + 0.01 || (force && best_end == 0) {
                best_end = end;
                best_w = w;
            } else {
                break;
            }
        }
        (text[..best_end].to_string(), best_w, text[best_end..].to_string())
    }

    fn consume_pending_space(&mut self) {
        if self.cur.pending_gap > 0.0 {
            self.cur.x += std::mem::take(&mut self.cur.pending_gap);
            for o in &mut self.cur.open {
                o.start_x += std::mem::take(&mut o.pending);
            }
        }
        if let Some((sw, sitem)) = self.cur.pending_space.take() {
            if !self.cur.has_content {
                for o in &mut self.cur.open {
                    o.pending = 0.0;
                }
                return;
            }
            match self.cur.frags.last_mut() {
                Some(PF {
                    kind: PFKind::Text { text, item },
                    w,
                    ..
                }) if *item == sitem => {
                    text.push(' ');
                    *w += sw;
                }
                _ => {
                    let x = self.cur.x;
                    self.cur.frags.push(PF {
                        x,
                        w: sw,
                        kind: PFKind::Text {
                            text: " ".into(),
                            item: sitem,
                        },
                    });
                }
            }
            self.cur.x += sw;
            for o in &mut self.cur.open {
                o.start_x += std::mem::take(&mut o.pending);
            }
            for bg in &mut self.cur.bg {
                if std::mem::take(&mut bg.tail_space) {
                    bg.w += sw;
                }
            }
        }
    }

    fn push_text(&mut self, text: String, width: f32, item: usize, break_before: bool) {
        self.consume_pending_space();
        if break_before {
            self.cur.break_at = Some(self.cur.frags.len());
        }
        let spaced = self.style(item).word_spacing.abs() > 0.001;
        let cur_x = self.cur.x;
        let appended = if !break_before {
            match self.cur.frags.last_mut() {
                Some(PF {
                    kind: PFKind::Text { text: t, item: it },
                    w,
                    x,
                }) if *it == item && !(spaced && (t.ends_with(' ') || text.starts_with(' '))) && text != "\t" && !t.ends_with('\t') && (*x + *w - cur_x).abs() < 0.01 => {
                    t.push_str(&text);
                    *w += width;
                    true
                }
                _ => false,
            }
        } else {
            false
        };
        if !appended {
            let x = self.cur.x;
            self.cur.frags.push(PF {
                x,
                w: width,
                kind: PFKind::Text { text, item },
            });
        }
        self.cur.x += width;
        self.cur.has_content = true;
    }

    fn place_atomic(&mut self, c: usize, break_before: bool, closing: f32) {
        let avail = self.content_w;
        let cb_h = self.cb_h;
        self.lay.layout_atomic(&mut self.children[c], avail, cb_h);
        let w = self.children[c].margin_rect().w;
        let mut guard = 0;
        loop {
            guard += 1;
            let fits = self.cur.x + self.pending_w() + w + self.clone_end_w() + closing <= self.cur.right + 0.01;
            if fits || !self.cur.has_content || guard > 100 {
                break;
            }
            if !break_before {
                // Glued to what precedes: both move to the next line from
                // the last opportunity, if any (otherwise they overflow).
                if self.cstyle.white_space.wraps() {
                    if let Some(idx) = self.cur.break_at.filter(|i| *i > 0) {
                        self.carry_over(idx);
                        continue;
                    }
                }
                break;
            }
            self.break_before_open_boxes();
        }
        if !self.cur.has_content && !self.bfc.is_empty() {
            // The line is at least as tall as the box: it must clear the
            // floats beside that whole height (CSS 2.1 §9.5), moving down
            // when the box does not fit beside them.
            let h = self.children[c].margin_rect().h.max(self.strut_h());
            for _ in 0..64 {
                let (l, r) = self.bfc.inline_available(self.line_y(), h, self.content_x, self.content_w);
                let unchanged = (l - self.cur.left).abs() < 0.01 && (r - self.cur.align_right).abs() < 0.01;
                if unchanged && w <= r - l + 0.01 {
                    break;
                }
                if w > r - l + 0.01 && w <= self.content_w + 0.01 && self.cur.frags.is_empty() {
                    if let Some(ny) = self.bfc.next_y(self.line_y()) {
                        self.move_line_to(ny);
                        self.start_line();
                        continue;
                    }
                }
                if !unchanged {
                    self.narrow_line(l, r);
                }
                break;
            }
        }
        self.consume_pending_space();
        if break_before {
            self.cur.break_at = Some(self.cur.frags.len());
        }
        let x = self.cur.x;
        self.cur.frags.push(PF {
            x,
            w,
            kind: PFKind::Box(c),
        });
        self.cur.x += w;
        self.cur.has_content = true;
    }

    fn place_float(&mut self, c: usize) {
        if !self.cur.has_content && crate::first_letter::is_initial_letter(&self.children[c]) {
            self.prepare_initial_letter(c);
        }
        let mut y = self.line_y();
        // A float behind one that waits for the next line waits too: floats
        // keep their source order (CSS 2.1 §9.5.1 rule 5).
        if !self.pending_floats.is_empty() {
            self.pending_floats.push(c);
            return;
        }
        if self.cur.has_content {
            // A float met in the middle of a line goes at the top of that
            // line when it fits beside the line's content (CSS 2.1 §9.5.1);
            // otherwise it waits for the next line.
            self.layout_float_at(c, y);
            let placed_here = self.bfc.last().map(|r| (r.y - y).abs() < 0.01).unwrap_or(false);
            let (l, r) = self.bfc.inline_available(y, self.strut_h().max(1.0), self.content_x, self.content_w);
            let used = self.cur.x - self.cur.left;
            if !placed_here || r - l + 0.01 < used {
                self.bfc.pop();
                self.pending_floats.push(c);
                return;
            }
        } else {
            self.layout_float_at(c, y);
            if crate::first_letter::is_initial_letter(&self.children[c]) && !self.lay.trim_eff.0 {
                // The text starts below the lines the letter rises over.
                let rise = crate::first_letter::initial_letter_rise(&self.children[c].style) * self.cstyle.line_height_px();
                self.cur.offset_y += f64::from(rise);
                y = self.line_y();
            }
        }
        // The current (empty) line shrinks around the new float.
        let (l, r) = self.bfc.inline_available(y, self.strut_h().max(1.0), self.content_x, self.content_w);
        self.narrow_line(l, r);
    }

    /// The line an initial letter starts: it starts below the initial
    /// letters before it on that side, and the letter takes the line's
    /// indent (its margin includes it).
    #[cold]
    fn prepare_initial_letter(&mut self, c: usize) {
        let child = &self.children[c];
        let margin_top = child.style.margin.top.resolve_or_zero(self.content_w);
        let below = self.bfc.initial_bottom(child.flow == crate::tree::Flow::FloatLeft) - margin_top;
        if below > self.line_y() {
            self.move_line_to(below);
        }
        if self.indented() {
            self.cur.x -= self.indent;
        }
    }

    /// Move the current line's edges to `[l, r)` (floats beside it).
    fn narrow_line(&mut self, l: f32, r: f32) {
        let shift = l - self.cur.left;
        self.cur.left = l;
        self.cur.right = match self.wrap_limits.get(self.group).copied().flatten() {
            Some(w) => (r - (self.content_w - w).max(0.0)).max(l),
            None => r,
        };
        self.cur.align_right = r;
        self.cur.x += shift;
        for o in &mut self.cur.open {
            o.start_x += shift;
            o.origin_x += shift;
        }
        for f in &mut self.cur.frags {
            f.x += shift;
        }
    }

    fn layout_float_at(&mut self, c: usize, y: f32) {
        let cb = Cb {
            x: self.content_x,
            width: self.content_w,
            height: self.cb_h,
        };
        self.lay.layout_float(&mut self.children[c], &cb, y, self.bfc);
    }

    /// End the line at the break opportunity before the word being placed:
    /// inline boxes opened after the line's last content (with nothing in
    /// them yet) start the next line, with their start margins, borders
    /// and padding.
    fn break_before_open_boxes(&mut self) {
        let content_end = self.cur.frags.last().map(|f| f.x + f.w).unwrap_or(self.cur.left);
        let trailing: Vec<usize> = self.cur.open.iter().enumerate().filter(|(_, o)| o.started_here && o.origin_x >= content_end - 0.01).map(|(i, _)| i).collect();
        if trailing.is_empty() {
            return self.finish_line(false);
        }
        let first = trailing.iter().map(|&i| self.cur.open[i].origin_x).fold(f32::INFINITY, f32::min);
        let advance = self.cur.x - first;
        // A clone with only an end decoration would still leave
        // that edge on the previous line if we kept its opening.
        if advance <= 0.01 && !trailing.iter().any(|&i| self.items_clone(self.cur.open[i].item)) {
            return self.finish_line(false);
        }
        let saved: Vec<(usize, f32, f32)> = trailing.iter().map(|&i| (i, self.cur.open[i].start_x - first, self.cur.open[i].origin_x - first)).collect();
        for &i in &trailing {
            // Hidden from this line's backgrounds (see `carry_over`).
            self.cur.open[i].start_x = f32::MAX;
        }
        self.cur.x = first;
        self.finish_line(false);
        let x = self.cur.x;
        for (i, start, origin) in saved {
            if let Some(o) = self.cur.open.get_mut(i) {
                o.start_x = x + start;
                o.origin_x = x + origin;
                o.started_here = true;
                o.pending = 0.0;
            }
        }
        self.cur.x = x + advance;
    }

    /// Move the fragments from `idx` on to a fresh line.
    fn carry_over(&mut self, idx: usize) {
        let carried = self.cur.frags.split_off(idx);
        let carried_start = carried.first().map(|f| f.x).unwrap_or(self.cur.x);
        // Trim the x of the line to the end of what stays.
        self.cur.x = self.cur.frags.last().map(|f| f.x + f.w).unwrap_or(self.cur.left);
        self.cur.pending_space = None;
        self.cur.pending_gap = 0.0;
        for o in &mut self.cur.open {
            o.pending = 0.0;
        }
        // Open inlines that started inside the carried region move with it.
        let mut moved: Vec<usize> = Vec::new();
        for (i, o) in self.cur.open.iter().enumerate() {
            if o.started_here && o.start_x >= carried_start - 0.01 {
                moved.push(i);
            }
        }
        let saved: Vec<(usize, f32, f32)> = moved.iter().map(|&i| (i, self.cur.open[i].start_x, self.cur.open[i].origin_x)).collect();
        for &i in &moved {
            // Hide from finish_line's bg emission by marking as not started here
            // with a start beyond the line end.
            self.cur.open[i].start_x = f32::MAX;
        }
        self.finish_line(false);
        let dx = self.cur.x - carried_start;
        for (i, sx, ox) in saved {
            if let Some(o) = self.cur.open.get_mut(i) {
                o.start_x = sx + dx;
                o.origin_x = ox + dx;
                o.started_here = true;
            }
        }
        for mut f in carried {
            f.x += dx;
            self.cur.x = f.x + f.w;
            self.cur.frags.push(f);
        }
        self.cur.has_content = !self.cur.frags.is_empty();
        self.cur.break_at = Some(0);
    }

    /// Merge adjacent text fragments of the same item into one run.
    fn merge_frags(&mut self) {
        let frags = std::mem::take(&mut self.cur.frags);
        let mut out: Vec<PF> = Vec::with_capacity(frags.len());
        for f in frags {
            if let (
                Some(PF {
                    x: px,
                    w: pw,
                    kind: PFKind::Text { text: pt, item: pi },
                }),
                PFKind::Text { text, item },
            ) = (out.last_mut(), &f.kind)
            {
                // With word-spacing the painter cannot place the words of
                // one run: keep the words apart.
                let spaced = (pt.ends_with(' ') || text.starts_with(' ')) && item_style(self.items, self.cstyle, *item).word_spacing.abs() > 0.001;
                // A tab is placed on its own (its advance is not the glyph's).
                let tab = text.ends_with('\t') || pt.ends_with('\t') || text.starts_with('\t');
                if *pi == *item && (*px + *pw - f.x).abs() < 0.05 && !spaced && !tab {
                    pt.push_str(text);
                    *pw += f.w;
                    continue;
                }
            }
            out.push(f);
        }
        self.cur.frags = out;
    }

    /// A word of a joining script (Arabic) broken across lines keeps its
    /// joined forms (as in browsers): the line ends with a ZWJ after a
    /// dual-joining letter and the next line starts with one.
    fn join_across_break(&mut self, forced: bool) {
        fn dual_joining(c: char) -> bool {
            let u = c as u32;
            matches!(u, 0x0620..=0x064A | 0x066E..=0x06D3 | 0x06FA..=0x06FC | 0x0750..=0x077F)
                && !matches!(u, 0x0622..=0x0625 | 0x0627 | 0x0629 | 0x062F..=0x0632 | 0x0648 | 0x0671..=0x0673 | 0x0675..=0x0677 | 0x0688..=0x0699 | 0x06C0 | 0x06C3..=0x06CB | 0x06CD | 0x06CF | 0x06D2 | 0x06D3)
        }
        if std::mem::take(&mut self.join_next) {
            let mut delta = 0.0;
            if let Some(PF { kind: PFKind::Text { text, item }, w, .. }) = self.cur.frags.first_mut() {
                if text.chars().next().is_some_and(is_cursive) {
                    text.insert(0, '\u{200D}');
                    // It is drawn on its own: measure it so.
                    let style = item_style(self.items, self.cstyle, *item).clone();
                    let font = self.lay.font_for(&style);
                    let painted = self.lay.measurer.width(font, style.font_size, text) + style.letter_spacing * rabbithole_gfx::font::letter_spaced_chars(text).saturating_sub(1) as f32;
                    delta = painted - *w;
                    *w = painted;
                }
            }
            if delta != 0.0 {
                for f in self.cur.frags.iter_mut().skip(1) {
                    f.x += delta;
                }
                self.cur.x += delta;
            }
        }
        if forced || self.final_flush {
            return;
        }
        if let Some(PF { kind: PFKind::Text { text, item }, .. }) = self.cur.frags.last_mut() {
            if *item != MARKER_ITEM && text.chars().next_back().is_some_and(dual_joining) {
                text.push('\u{200D}');
                self.join_next = true;
            }
        }
    }

    /// The hyphenation character of `item` (`hyphenate-character`; U+2010,
    /// or `-` when the font lacks it) and its advance.
    fn hyphen(&mut self, item: usize) -> (Rc<str>, f32) {
        let style = item_style(self.items, self.cstyle, item).clone();
        let font = self.lay.font_for(&style);
        let hyphen: Rc<str> = match &style.hyphenate_character {
            Some(h) => h.clone(),
            None if self.lay.ctx.fonts.has_glyph(font, '\u{2010}') => Rc::from("\u{2010}"),
            None => Rc::from("-"),
        };
        let width = if hyphen.is_empty() { 0.0 } else { self.lay.measurer.width(font, style.font_size, &hyphen) + style.letter_spacing * rabbithole_gfx::font::letter_spaced_chars(&hyphen) as f32 };
        (hyphen, width)
    }

    /// Would ending the line at its last fragment's soft hyphen push the
    /// hyphenation character past the line's end?
    fn hyphen_overflows(&mut self) -> bool {
        let Some(PF { kind: PFKind::Text { text, item }, .. }) = self.cur.frags.last() else { return false };
        if !text.ends_with('\u{ad}') {
            return false;
        }
        let item = *item;
        self.cur.x + self.hyphen(item).1 > self.cur.right + 0.01
    }

    /// A line broken at a soft hyphen ends with the hyphenation character.
    fn show_hyphen(&mut self) {
        let Some(PF { kind: PFKind::Text { text, item }, .. }) = self.cur.frags.last() else { return };
        if !text.ends_with('\u{ad}') {
            return;
        }
        let (hyphen, hw) = self.hyphen(*item);
        let Some(PF { kind: PFKind::Text { text, .. }, w, .. }) = self.cur.frags.last_mut() else { return };
        text.pop();
        text.push_str(&hyphen);
        *w += hw;
        self.cur.x += hw;
    }

    /// `soft`: the line ends at a soft wrap opportunity.
    fn trim_trailing_space(&mut self, soft: bool) {
        // Preserved spaces stay (they hang or overflow instead). Hanging is
        // not modelled in right-to-left lines: they drop what hangs at a
        // soft wrap, and one space elsewhere.
        let rtl = self.cstyle.direction == Direction::Rtl;
        loop {
            let pieces = self.cur.frags.len();
            let Some(PF { kind: PFKind::Text { text, item }, w, .. }) = self.cur.frags.last_mut() else { return };
            let ws = item_style(self.items, self.cstyle, *item).white_space;
            let preserved = matches!(ws, rabbithole_style::WhiteSpace::Pre | rabbithole_style::WhiteSpace::PreWrap) || ws.is_break_spaces();
            if !text.ends_with(' ') || (preserved && !rtl) {
                return;
            }
            let hangs = soft && ws == rabbithole_style::WhiteSpace::PreWrap;
            let spaces = if hangs { text.len() - text.trim_end_matches(' ').len() } else { 1 };
            if spaces == text.len() {
                // Nothing but spaces: they go with the fragment, unless the
                // line has no other.
                if hangs && pieces > 1 {
                    self.cur.x -= *w;
                    self.cur.frags.pop();
                    continue;
                }
                return;
            }
            text.truncate(text.len() - spaces);
            let style = item_style(self.items, self.cstyle, *item).clone();
            let font = self.lay.font_for(&style);
            let sw = self.lay.measurer.space_width(font, style.font_size) * spaces as f32;
            *w -= sw;
            self.cur.x -= sw;
            return;
        }
    }

    /// Whether the atomic inline `c` is a form control or replaced image.
    fn keeps_at_clamp(&self, c: usize) -> bool {
        let b = &self.children[c];
        b.kind == crate::tree::BoxKind::Image || self.lay.control_kind(b) != crate::block::CONTROL_NONE
    }

    /// A block ellipsis displaces the remainder at the clamp point.
    /// Inline overflow is independent and only affects painting.
    fn ellipsize_block(&mut self) {
        let cstyle = self.cstyle.clone();
        let font = self.lay.font_for(&cstyle);
        let size = cstyle.font_size;
        let ell = cstyle.block_ellipsis.as_deref().unwrap_or("\u{2026}");
        let ell_w = self.lay.measurer.width(font, size, ell) + cstyle.letter_spacing * rabbithole_gfx::font::letter_spaced_chars(ell) as f32;
        let limit = self.cur.right - ell_w;
        // Drop / trim fragments from the end until the text fits.
        while let Some(last) = self.cur.frags.last() {
            if last.x + last.w <= limit + 0.01 {
                break;
            }
            let (x, item, text) = match &last.kind {
                PFKind::Text { text, item } => (last.x, *item, text.clone()),
                // Form controls and replaced boxes at the clamp point stay
                // visible; the marker follows them. An empty-line inline
                // block is displaced by the block ellipsis.
                PFKind::Box(c) if self.cur.frags.len() == 1 && self.keeps_at_clamp(*c) => break,
                PFKind::Box(_) => {
                    self.cur.frags.pop();
                    continue;
                }
            };
            let avail = limit - x;
            // The block ellipsis goes after the last soft wrap
            // opportunity that leaves room for it (CSS Overflow 4 §4.3).
            let mut fitted: Option<(String, f32)> = None;
            let t = text.trim_end();
            // Prefix widths grow with the prefix: binary search the
            // last break (space) whose head fits.
            // Text that does not wrap (`nowrap`, `pre`) has no soft
            // wrap opportunities to place the ellipsis at.
            let wraps = item_style(self.items, self.cstyle, item).white_space.wraps();
            // Every soft wrap opportunity counts (UAX #14: spaces,
            // hyphens, between ideographs, ZWSP ...).
            let breaks: Vec<usize> = if wraps {
                let st = self.style(item).clone();
                let rules = line_rules(&st);
                let (mut pts, mut inner) = (Vec::new(), Vec::new());
                let mut start = 0;
                for (i, ch) in t.char_indices().chain(std::iter::once((t.len(), ' '))) {
                    if ch != ' ' {
                        continue;
                    }
                    // Opportunities inside the word before this space.
                    lb::split_points(&rules, &t[start..i], &mut inner);
                    pts.extend(inner.iter().map(|p| start + p));
                    if i < t.len() {
                        pts.push(i);
                    }
                    start = i + 1;
                }
                pts.retain(|&p| p > 0 && p < t.len() && t.is_char_boundary(p) && !t[..p].trim_end().is_empty());
                pts.sort_unstable();
                pts.dedup();
                pts
            } else {
                Vec::new()
            };
            let (mut lo, mut hi) = (0usize, breaks.len());
            while lo < hi {
                let mid = (lo + hi) / 2;
                let head = t[..breaks[mid]].trim_end();
                let w = self.text_width(head, item);
                if w <= avail + 0.01 {
                    fitted = Some((head.to_string(), w));
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            match fitted {
                Some((head, w)) => {
                    if let Some(f) = self.cur.frags.last_mut() {
                        f.w = w;
                        if let PFKind::Text { text, .. } = &mut f.kind {
                            *text = head;
                        }
                    }
                    break;
                }
                // No opportunity leaves room: the content is displaced
                // entirely, leaving just the ellipsis.
                None => {
                    self.cur.frags.pop();
                    continue;
                }
            }
        }
        let x = self.cur.frags.last().map(|f| f.x + f.w).unwrap_or(self.cur.left);
        self.cur.frags.push(PF {
            x,
            w: ell_w,
            kind: PFKind::Text {
                text: ell.to_string(),
                item: MARKER_ITEM,
            },
        });
        self.cur.x = x + ell_w;
        self.cur.has_content = true;
        // Inline boxes still open end before the marker, which is part of
        // the block, not of them.
        self.cur.ellipsis_x = Some(x);
        for bg in &mut self.cur.bg {
            if bg.x + bg.w > x {
                bg.w = (x - bg.x).max(0.0);
            }
        }
    }

    /// Bidi controls opening (and closing) the inline element `item`'s
    /// `unicode-bidi` embedding / override / isolate.
    fn bidi_controls(&self, item: usize) -> (Vec<char>, Vec<char>) {
        use crate::bidi::*;
        let s = self.style(item);
        let rtl = s.direction == Direction::Rtl;
        let (emb, ovr, iso) = (if rtl { RLE_CH } else { LRE_CH }, if rtl { RLO_CH } else { LRO_CH }, if rtl { RLI_CH } else { LRI_CH });
        match s.unicode_bidi {
            UnicodeBidi::Normal => (vec![], vec![]),
            UnicodeBidi::Embed => (vec![emb], vec![PDF_CH]),
            UnicodeBidi::BidiOverride => (vec![ovr], vec![PDF_CH]),
            UnicodeBidi::Isolate => (vec![iso], vec![PDI_CH]),
            UnicodeBidi::IsolateOverride => (vec![iso, ovr], vec![PDF_CH, PDI_CH]),
            UnicodeBidi::Plaintext => (vec![FSI_CH], vec![PDI_CH]),
        }
    }

    /// Inline elements (item indices, outermost first) enclosing item `idx`
    /// that have a `unicode-bidi` other than `normal`.
    fn bidi_chain(&self, idx: usize) -> Vec<usize> {
        let mut out = Vec::new();
        if idx == MARKER_ITEM || idx >= self.items.len() {
            return out;
        }
        // Walk back over the items: an unmatched Open is an ancestor.
        let mut depth = 0usize;
        for j in (0..idx).rev() {
            match &self.items[j] {
                InlineItem::Close => depth += 1,
                InlineItem::Open { style, .. } => {
                    if depth == 0 {
                        if style.unicode_bidi != UnicodeBidi::Normal {
                            out.push(j);
                        }
                    } else {
                        depth -= 1;
                    }
                }
                _ => {}
            }
        }
        out.reverse();
        out
    }

    /// Reorder the line's fragments with the Unicode Bidirectional
    /// Algorithm (UAX #9): levels from the paragraph direction, the
    /// characters and the `unicode-bidi` / `direction` of inline elements;
    /// then runs of increasing level are reversed (L2) by mirroring their
    /// positions within the span they occupy.
    /// `forced`: the line ends in a forced break, which ends its bidi
    /// paragraph.
    fn bidi_line(&mut self, forced: bool) {
        use crate::bidi::*;
        let base_rtl = self.cstyle.direction == Direction::Rtl;
        let container_bidi = self.cstyle.unicode_bidi;
        let chains: Vec<Vec<usize>> = self
            .cur
            .frags
            .iter()
            .map(|f| match &f.kind {
                _ if !self.bidi_items => Vec::new(),
                PFKind::Text { item, .. } => self.bidi_chain(*item),
                PFKind::Box(c) => self.items.iter().position(|it| matches!(it, InlineItem::Atomic(a) if a == c)).map(|i| self.bidi_chain(i)).unwrap_or_default(),
            })
            .collect();
        let explicit = chains.iter().any(|c| !c.is_empty()) || matches!(container_bidi, UnicodeBidi::BidiOverride | UnicodeBidi::IsolateOverride | UnicodeBidi::Plaintext);
        let rtl_text = self.cur.frags.iter().any(|f| matches!(&f.kind, PFKind::Text { text, .. } if needs_bidi(text)));
        // Left-to-right text spread over several fragments of a right-to-
        // left line keeps its order: it needs the full algorithm.
        // So do numbers among neutrals (with no left-to-right letters, which
        // would carry the neutrals along): each number reads left to right
        // in place, the neutrals between them go right to left.
        let classes = |f: &PF, pred: &dyn Fn(BidiClass) -> bool| matches!(&f.kind, PFKind::Text { text, .. } if text.chars().any(|c| pred(class(c))));
        let ltr_runs = base_rtl && {
            let has_l = self.cur.frags.iter().any(|f| classes(f, &|c| c == BidiClass::L));
            (self.cur.frags.len() > 1 && has_l)
                // Left-to-right text with neutrals after its last letter at
                // the end of the paragraph: those go right to left ("abc."
                // reads ".abc"). (Levels are resolved per line: elsewhere the
                // paragraph's letters after the line would hold them.)
                || (has_l && (self.final_flush || forced) && self.cur.frags.iter().any(|f| matches!(&f.kind, PFKind::Text { text, .. } if ltr_text_outer_neutrals(text).1)))
                || (!has_l
                    && self.cur.frags.iter().any(|f| classes(f, &|c| matches!(c, BidiClass::EN | BidiClass::AN)))
                    && self.cur.frags.iter().any(|f| classes(f, &|c| !matches!(c, BidiClass::EN | BidiClass::AN))))
        };
        if !explicit && !rtl_text && !ltr_runs {
            if base_rtl {
                self.mirror_line();
            }
            return;
        }
        // The line's characters with the controls of the inline elements.
        let mut chars: Vec<char> = Vec::new();
        // (fragment, char offset within it) of each non-control character.
        let mut origin: Vec<Option<(usize, usize)>> = Vec::new();
        let push = |chars: &mut Vec<char>, origin: &mut Vec<Option<(usize, usize)>>, c: char, o: Option<(usize, usize)>| {
            chars.push(c);
            origin.push(o);
        };
        if matches!(container_bidi, UnicodeBidi::BidiOverride | UnicodeBidi::IsolateOverride) {
            push(&mut chars, &mut origin, if base_rtl { RLO_CH } else { LRO_CH }, None);
        }
        let mut open: Vec<usize> = Vec::new();
        for (fi, f) in self.cur.frags.iter().enumerate() {
            let chain = &chains[fi];
            let common = open.iter().zip(chain.iter()).take_while(|(a, b)| a == b).count();
            while open.len() > common {
                let it = open.pop().unwrap();
                for c in self.bidi_controls(it).1 {
                    push(&mut chars, &mut origin, c, None);
                }
            }
            for &it in &chain[common..] {
                for c in self.bidi_controls(it).0 {
                    push(&mut chars, &mut origin, c, None);
                }
                open.push(it);
            }
            match &f.kind {
                PFKind::Text { text, item } => {
                    // Overflow markers form an independent bidi paragraph,
                    // taking their base direction from the containing line.
                    // In plaintext, the content before the marker determines it.
                    let marker = *item == MARKER_ITEM;
                    if marker {
                        let rtl = if container_bidi == UnicodeBidi::Plaintext { first_strong(&chars).unwrap_or(base_rtl) } else { base_rtl };
                        push(&mut chars, &mut origin, if rtl { RLI_CH } else { LRI_CH }, None);
                    }
                    for (k, c) in text.chars().enumerate() {
                        push(&mut chars, &mut origin, c, Some((fi, k)));
                    }
                    if marker { push(&mut chars, &mut origin, PDI_CH, None); }
                }
                PFKind::Box(_) => push(&mut chars, &mut origin, '\u{FFFC}', Some((fi, 0))),
            }
        }
        let base_rtl = if container_bidi == UnicodeBidi::Plaintext { first_strong(&chars).unwrap_or(base_rtl) } else { base_rtl };
        if base_rtl != (self.cstyle.direction == Direction::Rtl) && self.cstyle.text_overflow != TextOverflow::Clip {
            self.reversed.get_or_insert_with(Default::default).push(self.lines.len());
        }
        self.cur.rtl = Some(base_rtl);
        let base = base_rtl as u8;
        let mut levels = resolve_levels(&chars, base);
        reset_line_end(&chars, &mut levels, base);
        // Per-fragment character levels.
        let mut frag_levels: Vec<Vec<u8>> = self
            .cur
            .frags
            .iter()
            .map(|f| match &f.kind {
                PFKind::Text { text, .. } => vec![base; text.chars().count()],
                PFKind::Box(_) => vec![base],
            })
            .collect();
        // X9 removes embedding controls, but preserves isolate initiators
        // and PDI. They have no painted fragment. Keep the lowest level
        // of any such controls between two fragments as a boundary for L2.
        let mut boundaries = Vec::new();
        let mut between = u8::MAX;
        for (i, o) in origin.iter().enumerate() {
            if let Some((fi, k)) = o {
                if between != u8::MAX {
                    if *fi != 0 { boundaries.push((*fi, between)); }
                    between = u8::MAX;
                }
                frag_levels[*fi][*k] = levels[i];
            } else if matches!(chars[i], LRI_CH | RLI_CH | FSI_CH | PDI_CH) {
                between = between.min(levels[i]);
            }
        }
        // An overflow marker isolated in the paragraph's own direction sits
        // where its isolate initiator does (at the paragraph level): the
        // dropped controls must not join it to a run of higher levels.
        if base_rtl && container_bidi != UnicodeBidi::Plaintext {
            for (fi, f) in self.cur.frags.iter().enumerate() {
                if matches!(&f.kind, PFKind::Text { item, text } if *item == MARKER_ITEM && !text.chars().any(|c| matches!(class(c), BidiClass::L | BidiClass::R | BidiClass::AL))) {
                    frag_levels[fi].iter_mut().for_each(|l| *l = base);
                }
            }
        }
        // Split text fragments into units of one level (leading / trailing
        // neutrals of right-to-left runs apart from the letters, which the
        // shaper orders on its own).
        let frags = std::mem::take(&mut self.cur.frags);
        let mut units: Vec<(PF, u8)> = Vec::new();
        let mut boundary = 0;
        for (fi, f) in frags.into_iter().enumerate() {
            // Convert each boundary from a fragment index to the index
            // of its first directional run.
            if boundaries.get(boundary).is_some_and(|v| v.0 == fi) {
                boundaries[boundary].0 = units.len();
                boundary += 1;
            }
            let lv = &frag_levels[fi];
            let (text, item) = match &f.kind {
                PFKind::Text { text, item } => (text.clone(), *item),
                PFKind::Box(_) => {
                    units.push((f, lv[0]));
                    continue;
                }
            };
            let cs: Vec<(usize, char)> = text.char_indices().collect();
            let cuts = run_cuts(&cs, lv);
            let style = self.style(item).clone();
            let font = self.lay.font_for(&style);
            let ls = style.letter_spacing;
            let mut x = f.x;
            for w in cuts.windows(2) {
                let (a, b) = (w[0], w[1]);
                if a >= b {
                    continue;
                }
                let start = cs[a].0;
                let end = if b < cs.len() { cs[b].0 } else { text.len() };
                let piece = &text[start..end];
                let width = if a == 0 && b >= cs.len() {
                    f.w
                } else if b >= cs.len() {
                    (f.x + f.w - x).max(0.0)
                } else {
                    self.lay.measurer.width(font, style.font_size, piece) + ls * rabbithole_gfx::font::letter_spaced_chars(piece) as f32
                };
                let level = lv[a];
                let shown = shaping_text(piece, level);
                units.push((PF { x, w: width, kind: PFKind::Text { text: shown, item } }, level));
                x += width;
            }
        }
        // L2: reverse runs of level >= k, highest k first. In an RTL
        // paragraph the final reversal mirrors the whole line.
        let max = units.iter().map(|u| u.1).max().unwrap_or(0);
        let base = u8::from(base_rtl);
        if max > base {
            let edges = self.detach_inline_edges(&mut units, base_rtl);
            // Zero-width boxes have no bidi unit. Keep their positions
            // ordered so each level visits them at most once.
            let mut empty: Vec<usize> = self.cur.bg.iter().enumerate().filter_map(|(i, b)| (b.w == 0.0).then_some(i)).collect();
            empty.sort_unstable_by(|&a, &b| self.cur.bg[a].x.total_cmp(&self.cur.bg[b].x));
            let mut idx: Vec<_> = (0..units.len()).collect();
            for k in (base + 1..=max).rev() {
                let mut i = 0;
                let mut next_empty = 0;
                // A control below k cannot have moved in any of the
                // preceding (higher-level) reversals.
                let mut stops = boundaries.iter().filter_map(|&(at, level)| (level < k).then_some(at)).peekable();
                while i < idx.len() {
                    if units[idx[i]].1 < k {
                        i += 1;
                        continue;
                    }
                    while stops.peek().is_some_and(|&at| at <= i) { stops.next(); }
                    let end = stops.peek().copied().unwrap_or(idx.len());
                    let mut j = i + 1;
                    while j < end && units[idx[j]].1 >= k {
                        j += 1;
                    }
                    let s = units[idx[i]].0.x;
                    let e = units[idx[j - 1]].0.x + units[idx[j - 1]].0.w;
                    // Reverse only stops strictly inside the directional run.
                    while next_empty < empty.len() && self.cur.bg[empty[next_empty]].x <= s {
                        next_empty += 1;
                    }
                    let first = next_empty;
                    while next_empty < empty.len() && self.cur.bg[empty[next_empty]].x < e {
                        let bg = &mut self.cur.bg[empty[next_empty]];
                        bg.x = s + e - bg.x;
                        next_empty += 1;
                    }
                    empty[first..next_empty].reverse();
                    // A singleton stays put. Recomputing its coordinate
                    // as (left + right) - right can lose a subpixel.
                    if j > i + 1 {
                        for &u in &idx[i..j] {
                            let f = &mut units[u].0;
                            f.x = s + e - (f.x + f.w);
                        }
                        // Follow L2 order explicitly. Sorting by x loses
                        // it for overlapping or zero-width runs.
                        idx[i..j].reverse();
                    }
                    i = j;
                }
            }
            if !edges.is_empty() {
                self.restore_inline_edges(&mut units, &mut idx, edges, &empty);
            }
        }
        self.cur.frags = units.into_iter().map(|u| u.0).collect();
        if base_rtl { self.mirror_line(); }
    }

    /// The physical sides of an inline belong to its outermost visual
    /// pieces, even when the bidi algorithm separates its text into
    /// several runs (CSS Writing Modes §2.4). Reorder the glyph advances
    /// first, without dragging any margin or decoration through a word.
    fn detach_inline_edges(&mut self, units: &mut [(PF, u8)], rtl: bool) -> Vec<InlineEdges> {
        let mut edges = Vec::new();
        if self.cur.bg.is_empty() || units.windows(2).any(|p| p[0].0.x + p[0].0.w > p[1].0.x + 0.01) {
            return edges;
        }
        for (index, b) in self.cur.bg.iter().enumerate() {
            if b.w <= 0.0 { continue; }
            let style = self.style(b.item);
            let edge = |right: bool, side: bool, margin: bool| {
                if !side { return (0.0, 0.0); }
                let (m, d) = inline_edge(style, self.content_w, right);
                (if margin { m } else { 0.0 }, d)
            };
            let start = edge(rtl, b.left_edge, b.start_margin);
            let end = edge(!rtl, b.right_edge, b.end_margin);
            let a = units.partition_point(|(f, _)| f.x + f.w <= b.x + start.1 + 0.01);
            let z = units.partition_point(|(f, _)| f.x < b.x + b.w - end.1 - 0.01);
            if a < z && start.0 + start.1 >= 0.0 && end.0 + end.1 >= 0.0 {
                edges.push(InlineEdges { index, a, z, start, end });
            }
        }
        if edges.is_empty() { return edges; }
        let mut offsets = vec![0.0; units.len() + 1];
        for e in &edges {
            offsets[e.a] += e.start.0 + e.start.1;
            offsets[e.z] += e.end.0 + e.end.1;
        }
        for i in 1..offsets.len() { offsets[i] += offsets[i - 1]; }
        for b in self.cur.bg.iter_mut().filter(|b| b.w == 0.0) {
            let at = units.partition_point(|(f, _)| f.x + f.w <= b.x + 0.01);
            b.x -= offsets[at];
            if at > 0 {
                let f = &units[at - 1].0;
                b.x = b.x.max(f.x + f.w - offsets[at - 1]);
            }
        }
        for ((f, _), dx) in units.iter_mut().zip(offsets) { f.x -= dx; }
        edges
    }

    /// Split each box at gaps between its visual runs. At a shared
    /// boundary close descendants first, then open ancestors first.
    fn restore_inline_edges(&mut self, units: &mut [(PF, u8)], order: &mut [usize], edges: Vec<InlineEdges>, empty: &[usize]) {
        order.sort_by(|&a, &b| units[a].0.x.total_cmp(&units[b].0.x));
        let mut ranks = vec![0; units.len()];
        for (i, &u) in order.iter().enumerate() { ranks[u] = i; }
        let mut events = Vec::with_capacity(edges.len() * 2);
        let mut spans = Vec::new();
        for edge in edges {
            spans.clear();
            spans.extend_from_slice(&ranks[edge.a..edge.z]);
            spans.sort_unstable();
            let original = self.cur.bg[edge.index].clone();
            let mut i = 0;
            while i < spans.len() {
                let mut j = i + 1;
                while j < spans.len() && spans[j] == spans[j - 1] + 1 { j += 1; }
                let (a, z) = (spans[i], spans[j - 1] + 1);
                let idx = if i == 0 { edge.index } else {
                    self.cur.bg.push(original.clone());
                    self.cur.bg.len() - 1
                };
                let b = &mut self.cur.bg[idx];
                b.left_edge &= i == 0;
                b.right_edge &= j == spans.len();
                let start = if i == 0 { edge.start } else { (0.0, 0.0) };
                let end = if j == spans.len() { edge.end } else { (0.0, 0.0) };
                let first = &units[order[a]].0;
                let last = &units[order[z - 1]].0;
                events.push((a, true, b.item, idx, first.x, start));
                events.push((z, false, usize::MAX - b.item, idx, last.x + last.w, end));
                i = j;
            }
        }
        events.sort_unstable_by_key(|e| (e.0, e.1, e.2));
        let mut delta = vec![0.0; order.len() + 1];
        let mut advance = 0.0;
        for (at, open, _, idx, x, (margin, decoration)) in events {
            let b = &mut self.cur.bg[idx];
            if open {
                b.x = x + advance + margin;
            } else {
                b.w = (x + advance + decoration - b.x).max(0.0);
            }
            advance += margin + decoration;
            delta[at] += margin + decoration;
        }
        for i in 1..delta.len() { delta[i] += delta[i - 1]; }
        for &i in empty {
            let b = &mut self.cur.bg[i];
            let at = order.partition_point(|&u| units[u].0.x + units[u].0.w <= b.x + 0.01);
            b.x += delta[at];
        }
        for (&i, dx) in order.iter().zip(delta) { units[i].0.x += dx; }
    }

    /// The static positions of the line's inline-level absolutes, moved
    /// with the line's content: mirrored in a right-to-left line (where
    /// the position is the hypothetical box's right edge), then aligned.
    #[cold]
    #[inline(never)]
    fn place_line_abs(&mut self, shift_x: f32) {
        if self.line_abs.is_empty() {
            return;
        }
        let rtl = self.cstyle.direction == Direction::Rtl;
        let (l, r) = (self.cur.left, self.cur.right);
        for (c, x) in std::mem::take(&mut self.line_abs) {
            let rx = self.rel_kids.get(c).map_or(0.0, |r| r.0);
            let x = if rtl { r - (x - l) } else { x };
            self.children[c].static_pos.0 = x + shift_x + rx;
        }
    }

    /// The empty inlines of a line that is not made (nothing on it takes
    /// space) keep the place they would have on it, as in other browsers.
    fn place_empty_inlines(&mut self) {
        let free = self.cur.align_right - self.cur.x;
        let shift = self.align_shift(self.line_align(true), free);
        let rtl = self.cstyle.direction == Direction::Rtl;
        let (l, r) = (self.cur.left, self.cur.right);
        let y = self.line_y();
        for bg in &self.cur.bg {
            let Some(node) = item_elem(self.items, bg.item) else { continue };
            let (rx, ry) = self.rel_of(bg.item);
            let x = if rtl { r - (bg.x - l) } else { bg.x };
            self.empty_inlines.push((node, x + shift + rx, y + ry));
        }
    }

    fn mirror_line(&mut self) {
        let (l, r) = (self.cur.left, self.cur.right);
        let used = self.cur.x - l;
        let mirror = |x: f32, w: f32| r - (x - l) - w;
        for f in &mut self.cur.frags {
            f.x = mirror(f.x, f.w);
        }
        for bg in &mut self.cur.bg {
            bg.x = mirror(bg.x, bg.w);
            std::mem::swap(&mut bg.left_edge, &mut bg.right_edge);
        }
        for o in &mut self.cur.open {
            if o.start_x <= self.cur.x + 0.01 {
                // An open inline box spans to the line end: its mirrored
                // start is the left edge of the used area.
                o.start_x = r - used + (self.cur.x - o.start_x) - (self.cur.x - o.start_x);
                o.start_x = r - used;
            }
        }
        // Keep `cur.x` meaning "end of content" for the alignment maths.
        self.cur.x = l + used;
    }

    /// Per fragment of the current line, the widths of the leading and
    /// trailing spaces of the line it holds (not decorated); empty when
    /// there is none or the line is right-to-left.
    fn decoration_space_skips(&mut self) -> Vec<(f32, f32)> {
        let is_space = |c: char| c == ' ' || c == '\t' || lb::is_space_separator(c) || matches!(c, '\u{2007}' | '\u{202F}');
        // (Most lines neither start nor end with a space.)
        let starts = matches!(self.cur.frags.first(), Some(PF { kind: PFKind::Text { text, .. }, .. }) if text.chars().next().is_some_and(is_space));
        let ends = matches!(self.cur.frags.last(), Some(PF { kind: PFKind::Text { text, .. }, .. }) if text.chars().next_back().is_some_and(is_space));
        if !starts && !ends {
            return Vec::new();
        }
        if self.cstyle.direction == Direction::Rtl || !self.cur.frags.iter().any(|f| matches!(&f.kind, PFKind::Text { item, .. } if *item != MARKER_ITEM && !self.style(*item).applied_decorations.is_empty())) {
            return Vec::new();
        }
        let n = self.cur.frags.len();
        let mut out = vec![(0.0f32, 0.0f32); n];
        let mut any = false;
        for from_end in [false, true] {
            let order: Vec<usize> = if from_end { (0..n).rev().collect() } else { (0..n).collect() };
            for i in order {
                let (text, item, w) = match &self.cur.frags[i].kind {
                    PFKind::Text { text, item } if *item != MARKER_ITEM => (text.clone(), *item, self.cur.frags[i].w),
                    _ => break,
                };
                let count = if from_end { text.chars().rev().take_while(|c| is_space(*c)).count() } else { text.chars().take_while(|c| is_space(*c)).count() };
                if count == 0 {
                    break;
                }
                let all = count == text.chars().count();
                let sw = if all {
                    w
                } else {
                    let st = self.style(item).clone();
                    let font = self.lay.font_for(&st);
                    let part: String = if from_end { text.chars().rev().take(count).collect() } else { text.chars().take(count).collect() };
                    (self.lay.measurer.width(font, st.font_size, &part) + st.letter_spacing * count as f32).min(w)
                };
                if from_end {
                    out[i].1 = sw;
                } else {
                    out[i].0 = sw;
                }
                any = true;
                if !all {
                    break;
                }
            }
        }
        if any {
            out
        } else {
            Vec::new()
        }
    }

    /// How far a line's content moves for `align` with `free` space left.
    fn align_shift(&self, align: TextAlign, free: f32) -> f32 {
        // (A `plaintext` line has a direction of its own: its content is
        // already at that start edge, CSS Text 3 §7.1.)
        if self.cur.rtl.unwrap_or(self.cstyle.direction == Direction::Rtl) {
            // Content was mirrored to the right edge (start); `right` means
            // the end (left) edge.
            match align {
                TextAlign::End | TextAlign::Left => -free.max(0.0),
                TextAlign::Center => -(free / 2.0).max(0.0),
                _ => 0.0,
            }
        } else {
            match align {
                TextAlign::End | TextAlign::Right => free.max(0.0),
                TextAlign::Center => (free / 2.0).max(0.0),
                _ => 0.0,
            }
        }
    }

    /// The alignment of the current line: `text-align-last` applies to
    /// the last line of the block and lines ending in a forced break.
    fn line_align(&self, last: bool) -> TextAlign {
        let a = self.cstyle.text_align;
        if !last {
            return a;
        }
        match self.cstyle.text_align_last {
            Some(l) => l,
            None if a == TextAlign::Justify => TextAlign::Start,
            None => a,
        }
    }

    /// Distribute the free space of the line over its justification
    /// opportunities (CSS Text 3 §7.3): after word separators, and between
    /// typographic letter units for `text-justify: inter-character` (with
    /// `auto`, around ideographs). Trailing (hanging) spaces are not
    /// expanded. Text fragments are cut at the opportunities and moved.
    fn justify(&mut self) {
        if self.cur.frags.is_empty() {
            return;
        }
        // Trailing preserved spaces hang outside the line.
        let mut trailing_w = 0.0;
        let mut trailing_n = 0;
        if let Some(PF { kind: PFKind::Text { text, item }, w, .. }) = self.cur.frags.last() {
            let n = text.chars().rev().take_while(|c| *c == ' ').count();
            if n > 0 && *item != MARKER_ITEM {
                let st = self.style(*item).clone();
                let font = self.lay.font_for(&st);
                let sw = self.lay.measurer.space_width(font, st.font_size) + st.letter_spacing;
                trailing_w = (sw * n as f32).min(*w);
                trailing_n = n;
            }
        }
        let free = self.cur.align_right - self.cur.x + trailing_w;
        if free <= 0.01 {
            return;
        }
        // Opportunities after each character (by fragment and char index).
        let nfr = self.cur.frags.len();
        // Tab stops must keep lining up: only what follows the last tab
        // is expanded.
        let after_tab = self.cur.frags.iter().rposition(|f| matches!(&f.kind, PFKind::Text { text, .. } if text.contains('\t'))).map_or(0, |i| i + 1);
        let mut opp: Vec<Vec<bool>> = Vec::with_capacity(nfr);
        let mut count = 0usize;
        // The previous letter unit: fragment, char index, char, `text-justify`.
        let mut prev: Option<(usize, usize, char, u8)> = None;
        for (fi, f) in self.cur.frags.iter().enumerate() {
            let (chars, mode): (Vec<char>, u8) = match &f.kind {
                PFKind::Text { text, item } if *item != MARKER_ITEM => (text.chars().collect(), self.style(*item).text_justify),
                PFKind::Text { text, .. } => {
                    opp.push(vec![false; text.chars().count()]);
                    prev = None;
                    continue;
                }
                // An atomic inline is one letter unit.
                PFKind::Box(_) => (vec!['\u{FFFC}'], self.cstyle.text_justify),
            };
            let mut v = vec![false; chars.len()];
            if fi < after_tab {
                opp.push(v);
                prev = None;
                continue;
            }
            let limit = if fi + 1 == nfr { chars.len() - trailing_n.min(chars.len()) } else { chars.len() };
            for (k, &c) in chars.iter().enumerate() {
                if k >= limit {
                    break;
                }
                if attaches_to_previous(c) || is_default_ignorable(c) {
                    continue;
                }
                if let Some((pf, pk, p, pmode)) = prev {
                    if justify_between(p, c, pmode) || justify_between(p, c, mode) {
                        if pf == fi {
                            v[pk] = true;
                        } else {
                            opp[pf][pk] = true;
                        }
                        count += 1;
                    }
                }
                prev = Some((fi, k, c, mode));
            }
            opp.push(v);
        }
        if count == 0 {
            return;
        }
        let extra = free / count as f32;
        // Old x of each opportunity, for moving inline box edges.
        let mut marks: Vec<f32> = Vec::with_capacity(count);
        let frags = std::mem::take(&mut self.cur.frags);
        let mut out: Vec<PF> = Vec::with_capacity(frags.len() + count);
        let mut shift = 0.0;
        // Lines without bidi reordering keep a text fragment whole when all
        // its opportunities follow word separators: the painter spaces its
        // words (`word_spacing`). Others are cut at the opportunities.
        let whole = !self.bidi_items
            && self.cstyle.direction != Direction::Rtl
            && !frags.iter().any(|f| matches!(&f.kind, PFKind::Text { text, .. } if crate::bidi::needs_bidi(text)));
        let mut frag_ws: Vec<f32> = Vec::new();
        for (fi, f) in frags.into_iter().enumerate() {
            match f.kind {
                PFKind::Text { text, item }
                    if whole && opp[fi].iter().any(|o| *o) && text.chars().zip(opp[fi].iter()).all(|(c, o)| !*o || is_word_separator(c)) =>
                {
                    let k = opp[fi].iter().filter(|o| **o).count();
                    frag_ws.resize(out.len(), 0.0);
                    frag_ws.push(extra);
                    out.push(PF { x: f.x + shift, w: f.w + extra * k as f32, kind: PFKind::Text { text, item } });
                    // (Inline box edges fall on fragment edges.)
                    marks.extend(std::iter::repeat_n(f.x + f.w, k));
                    shift += extra * k as f32;
                }
                PFKind::Text { text, item } if opp[fi].iter().any(|o| *o) => {
                    let style = self.style(item).clone();
                    let font = self.lay.font_for(&style);
                    let ls = style.letter_spacing;
                    let mut x = f.x;
                    let mut start = 0;
                    let n = opp[fi].len();
                    for (k, (bi, ch)) in text.char_indices().enumerate() {
                        let end = bi + ch.len_utf8();
                        if !opp[fi][k] && k + 1 < n {
                            continue;
                        }
                        let piece = &text[start..end];
                        let w = if end == text.len() {
                            (f.x + f.w - x).max(0.0)
                        } else {
                            self.lay.measurer.width(font, style.font_size, piece) + ls * rabbithole_gfx::font::letter_spaced_chars(piece) as f32
                        };
                        out.push(PF { x: x + shift, w, kind: PFKind::Text { text: piece.to_string(), item } });
                        x += w;
                        if opp[fi][k] {
                            marks.push(x);
                            shift += extra;
                        }
                        start = end;
                    }
                }
                kind => {
                    let opened = opp[fi].iter().any(|o| *o);
                    out.push(PF { x: f.x + shift, w: f.w, kind });
                    if opened {
                        marks.push(f.x + f.w);
                        shift += extra;
                    }
                }
            }
        }
        self.cur.frags = out;
        self.cur.frag_ws = frag_ws;
        let map = |x: f32| x + extra * marks.iter().take_while(|m| **m <= x + 0.01).count() as f32;
        for bg in &mut self.cur.bg {
            let (a, b) = (map(bg.x), map(bg.x + bg.w));
            bg.x = a;
            bg.w = (b - a).max(0.0);
        }
        for o in &mut self.cur.open {
            if o.start_x <= self.cur.x + 0.01 {
                o.start_x = map(o.start_x);
            }
        }
        self.cur.x += shift;
        self.cur.justified = shift;
    }

    /// The inline boxes of the current line aligned by `top` / `bottom` /
    /// `text-*` / `middle`, which move as a whole: (box, mode, raise of
    /// its alphabetic baseline, extents above / below it, its central
    /// shift).
    #[cold]
    #[inline(never)]
    fn aligned_groups(&mut self, central: bool, line_over_bottom: bool) -> Vec<(usize, u8, f32, f32, f32, f32)> {
        let central_shift = |tm: &TextMetrics| if central { (tm.asc - tm.desc) / 2.0 } else { 0.0 };
        let mut groups: Vec<(usize, u8, f32, f32, f32, f32)> = Vec::new();
        // One pass over the line: each aligned box's extents from its
        // own strut and its text.
        let mut last_item = usize::MAX;
        for f in &self.cur.frags {
            let PFKind::Text { item, .. } = &f.kind else { continue };
            let g = self.in_inline.groups.get(*item).copied().unwrap_or(usize::MAX);
            if g == usize::MAX || *item == last_item {
                continue;
            }
            last_item = *item;
            let k = match groups.iter().position(|x| x.0 == g) {
                Some(k) => k,
                None => {
                    let gtm = self.lay.text_metrics(&self.style(g).clone());
                    groups.push((g, 0, 0.0, gtm.above, gtm.below, central_shift(&gtm)));
                    groups.len() - 1
                }
            };
            let tm = self.lay.text_metrics(&self.style(*item).clone());
            let rel = central_shift(&tm) - groups[k].5 - self.in_inline.raise(*item, line_over_bottom);
            groups[k].3 = groups[k].3.max(tm.above - rel);
            groups[k].4 = groups[k].4.max(tm.below + rel);
        }
        let (asc_p, desc_p, c_p) = (self.strut.asc, self.strut.desc, central_shift(&self.strut));
        for grp in &mut groups {
            let (ga, gb) = (grp.3, grp.4);
            let va = match (self.style(grp.0).layout_vertical_align(), line_over_bottom) {
                (VerticalAlign::Top, true) => VerticalAlign::Bottom,
                (VerticalAlign::Bottom, true) => VerticalAlign::Top,
                (VerticalAlign::TextTop, true) => VerticalAlign::TextBottom,
                (VerticalAlign::TextBottom, true) => VerticalAlign::TextTop,
                (v, _) => v,
            };
            (grp.1, grp.2) = match va {
                VerticalAlign::Top => (1, 0.0),
                VerticalAlign::Bottom => (2, 0.0),
                VerticalAlign::Center => (3, 0.0),
                VerticalAlign::TextTop => (0, asc_p - c_p - ga),
                VerticalAlign::TextBottom => (0, gb - desc_p - c_p),
                VerticalAlign::Middle if central => (0, -(ga - gb) / 2.0),
                _ => (0, 0.25 * self.strut.size - (ga - gb) / 2.0),
            };
        }
        groups
    }

    fn finish_line(&mut self, forced: bool) {
        if !self.cur.has_content && !self.cur.boxed && !forced {
            if self.cur.frags.is_empty() {
                if !self.line_abs.is_empty() {
                    // An empty line still aligns the static position of its
                    // inline-level absolutes (a zero-width hypothetical box).
                    let align = self.line_align(true);
                    let free = self.cur.align_right - self.cur.left;
                    let shift = self.align_shift(align, free);
                    self.place_line_abs(shift);
                }
                if !self.cur.bg.is_empty() {
                    self.place_empty_inlines();
                }
                return;
            }
        }
        // (Whether the line ends at a space, for joining scripts.)
        let mut at_space = self.cur.pending_space.take().is_some();
        at_space |= matches!(self.cur.frags.last(), Some(PF { kind: PFKind::Text { text, .. }, .. }) if text.ends_with(' '));
        self.trim_trailing_space(!forced && !self.final_flush);
        if !forced && !self.final_flush {
            self.show_hyphen();
        }
        self.join_across_break(forced || at_space);
        // No letter-spacing at the end of a line (CSS Text 3 §8.2); the
        // lines of ruby bases and annotations are not line ends.
        if let Some(PF { kind: PFKind::Text { item, .. }, w, .. }) = self.cur.frags.last_mut().filter(|_| !self.cstyle.line_height_tight) {
            let ls = item_style(self.items, self.cstyle, *item).letter_spacing;
            // (A negative one stays, as in the intrinsic widths and in other
            // browsers: without it the text would pass the width it gives a box.)
            if ls > 0.0 && *item != MARKER_ITEM {
                *w -= ls;
                self.cur.x -= ls;
            }
        }
        self.merge_frags();

        // Line clamp: this is the last allowed line and content follows.
        let more_follows = !self.final_flush || self.ellipsize_final;
        let clamp_hit = matches!(self.max_lines, Some(n) if self.lines.len() + 1 >= n) && more_follows;
        // An outer fragment encloses the end margins of inner clones,
        // never its own. The full advance participates in alignment.
        let mut tail = 0.0;
        let mut ends = Vec::new();
        if self.cur.open.iter().any(|o| self.items_clone(o.item)) {
            ends.resize(self.cur.open.len(), (0.0, false));
            for (end, item) in ends.iter_mut().zip(&self.cur.open).rev() {
                if item.start_x == f32::MAX { continue; }
                let (margin, edge) = self.clone_end(item.item);
                *end = (tail + edge, margin != 0.0);
                tail += margin + edge;
            }
        }
        let advance = self.cur.x + tail;
        let overflows = advance > self.cur.right + 0.5;
        // A line can end in an inline margin, outside the last glyph or
        // the inline border box. Count the final advance, not each margin
        // separately: a negative margin can pull a later inline back.
        if overflows && self.cur.frags.last().is_some_and(|f| f.x + f.w < advance) {
            self.end_overflow = self.end_overflow.max(advance - self.content_x - self.content_w);
        }
        let block_ellipsis = clamp_hit && self.cstyle.block_ellipsis.is_some();
        if block_ellipsis {
            self.ellipsize_block();
        }
        if clamp_hit {
            self.done = true;
        }
        self.cur.x += tail;
        let mut align = self.line_align(forced || self.final_flush);
        // A justified line without content to justify (only empty inline
        // boxes) is centered (as Blink).
        if align == TextAlign::Justify && self.cur.frags.is_empty() {
            align = TextAlign::Center;
        }
        if align == TextAlign::Justify && !overflows {
            self.justify();
        }
        // Complete open inline fragments in the same coordinates as closed
        // ones. Bidi mirroring must transform their full widths, before it
        // updates the cursor/open markers for the next line.
        let line_end = self.cur.ellipsis_x.map_or(self.cur.x - tail, |e| e.min(self.cur.x - tail));
        let closed = self.cur.bg.len();
        let mut inner_shift = 0.0;
        for idx in 0..self.cur.open.len() {
            let (start_x, item, started_here) = {
                let o = &self.cur.open[idx];
                (o.start_x, o.item, o.started_here)
            };
            if start_x > line_end + 0.01 {
                continue;
            }
            let style = self.style(item);
            let clone = style.box_decoration_clone;
            let (extra, end_margin) = ends.get(idx).copied().unwrap_or_default();
            let visible = needs_bg(style);
            let start_margin = self.cur.open[idx].start_margin;
            if visible || start_margin || end_margin {
                let mut bg = BgFrag {
                    x: start_x + inner_shift,
                    w: (line_end + extra - start_x).max(0.0),
                    item,
                    left_edge: started_here || clone,
                    right_edge: clone,
                    tail_space: false,
                    spacing_only: !visible,
                    start_margin,
                    end_margin,
                };
                inner_shift += self.orient_edges(&mut bg, closed, self.cur.open[idx].first_child);
                self.cur.bg.push(bg);
            }
            self.cur.open[idx].started_here = false;
        }
        // A reversed opening margin can now trail the last glyph.
        if inner_shift < 0.0 && overflows {
            self.end_overflow = self.end_overflow.max(self.cur.x - self.content_x - self.content_w);
        }
        self.bidi_line(forced);
        self.cur.bg.retain(|b| !b.spacing_only);

        // Vertical metrics.
        #[derive(Clone, Copy)]
        struct FM {
            above: f32,
            below: f32,
            mode: u8, // 0 baseline, 1 top, 2 bottom
            shift: f32,
            tm: Option<TextMetrics>,
            // Top / bottom aligned text: its baseline's offset below the
            // aligned box's, whose extents are `above` / `below`.
            rel: f32,
        }
        // Vertical text (not sideways) aligns on the central baseline,
        // halfway between the ascent and descent: each text run's
        // alphabetic baseline sits below it, each atomic inline is centred.
        let central = self.cstyle.central_baseline();
        // (A reflected line is mirrored as a whole once laid out.)
        let line_over_bottom = self.cstyle.writing_mode == rabbithole_style::WritingMode::VerticalLr && !self.cstyle.layout_transposed;
        let central_shift = |tm: &TextMetrics| if central { (tm.asc - tm.desc) / 2.0 } else { 0.0 };
        let mut fms: Vec<FM> = Vec::with_capacity(self.cur.frags.len());
        // Inline boxes aligned by `top` / `bottom` / `text-*` / `middle`
        // move as a whole: (box, mode, raise of its alphabetic baseline or
        // its extents above / below it).
        let mut groups: Vec<(usize, u8, f32, f32, f32, f32)> = Vec::new();
        if !self.in_inline.groups.is_empty() {
            groups = self.aligned_groups(central, line_over_bottom);
        }
        let mut a = self.strut.above;
        let mut d = self.strut.below;
        let mut extra_h: f32 = 0.0;
        // Whether the tallest `top` / `bottom` aligned box is a `bottom` one.
        let mut extra_bottom = false;
        // (Or a `center` one: the line grows on both sides.)
        let mut extra_center = false;
        // (Consecutive fragments of one text item share their metrics:
        // justified lines have one per word.)
        let mut last_text: Option<(usize, FM)> = None;
        for f in &self.cur.frags {
            let fm = match &f.kind {
                PFKind::Text { item, .. } if last_text.is_some_and(|l| l.0 == *item) => last_text.unwrap().1,
                PFKind::Text { item, .. } => {
                    let style = self.style(*item).clone();
                    let mut tm = self.lay.text_metrics(&style);
                    if fms.is_empty() && style.font_features.as_ref().is_some_and(|f| f.punctuation_trim.is_some()) {
                        tm.font = self.lay.run_font(&style, true);
                    }
                    // The raise of the text's alphabetic baseline above the
                    // line's (CSS 2.1 §10.8.1; `text-*` against the block's
                    // strut). In vertical-lr the line's over side is the
                    // logical bottom: the raises flip.
                    let c = central_shift(&tm);
                    let raise = self.in_inline.raise(*item, line_over_bottom);
                    let group = if groups.is_empty() { None } else {
                        self.in_inline.groups.get(*item).and_then(|g| groups.iter().find(|x| x.0 == *g)).copied()
                    };
                    let (mut mode, mut rel) = (0, 0.0);
                    let shift = if let Some((_, gmode, group_raise, _, _, cg)) = group {
                        mode = gmode;
                        rel = c - cg - raise;
                        group_raise - rel
                    } else {
                        raise - c
                    };
                    let (mut above, mut below) = (tm.above + shift, tm.below - shift);
                    // Emphasis marks need room beside the glyphs.
                    if let Some(e) = emphasis_of(&style) {
                        let m = self.lay.ctx.fonts.metrics(tm.font, tm.size / 2.0);
                        let mh = m.ascent + m.descent;
                        // (A reflected line is mirrored once laid out: its
                        // room goes on the other side first.)
                        let reflected = self.cstyle.writing_mode == rabbithole_style::WritingMode::VerticalLr && self.cstyle.layout_transposed;
                        if e.over != reflected {
                            above = above.max(tm.asc + shift + mh);
                        } else {
                            below = below.max(tm.desc - shift + mh);
                        }
                    }
                    if mode != 0 {
                        // The aligned box's extents (it sits at the line's
                        // top or bottom edge).
                        let g = group.expect("aligned box");
                        above = g.3;
                        below = g.4;
                    }
                    FM {
                        above,
                        below,
                        mode,
                        shift,
                        tm: Some(tm),
                        rel,
                    }
                }
                PFKind::Box(c) => {
                    let child = &self.children[*c];
                    let mr = child.margin_rect();
                    let h = mr.h;
                    // (Without a baseline of its own, a box's central
                    // baseline is synthesized halfway across its margin box.)
                    // (In a reflected `vertical-lr` line, which is mirrored
                    // once laid out, a box's baseline counts from its end.)
                    let reflected = self.cstyle.writing_mode == rabbithole_style::WritingMode::VerticalLr && self.cstyle.layout_transposed;
                    let base = child.baseline.map(|bo| if reflected { child.margin.bottom + child.rect.h - bo } else { child.margin.top + bo }).unwrap_or(if central { h / 2.0 } else { h });
                    let fs = self
                        .cur
                        .open
                        .last()
                        .map(|o| self.style(o.item).font_size)
                        .unwrap_or(self.cstyle.font_size);
                    let mut fm = match child.style.layout_vertical_align() {
                        VerticalAlign::Top => FM {
                            above: 0.0,
                            below: 0.0,
                            mode: 1,
                            shift: 0.0,
                            tm: None,
                            rel: 0.0,
                        },
                        VerticalAlign::Bottom => FM {
                            above: 0.0,
                            below: 0.0,
                            mode: 2,
                            shift: 0.0,
                            tm: None,
                            rel: 0.0,
                        },
                        VerticalAlign::Center => FM { above: 0.0, below: 0.0, mode: 3, shift: 0.0, tm: None, rel: 0.0 },
                        VerticalAlign::Middle => {
                            let above = h / 2.0 + if central { 0.0 } else { 0.25 * fs };
                            FM { above, below: h - above, mode: 0, shift: 0.0, tm: None, rel: 0.0 }
                        }
                        VerticalAlign::TextTop => {
                            let above = self.strut.asc;
                            FM { above, below: h - above, mode: 0, shift: 0.0, tm: None, rel: 0.0 }
                        }
                        VerticalAlign::TextBottom => {
                            let below = self.strut.desc;
                            FM { above: h - below, below, mode: 0, shift: 0.0, tm: None, rel: 0.0 }
                        }
                        VerticalAlign::Sub => FM { above: base - 0.25 * fs, below: h - base + 0.25 * fs, mode: 0, shift: 0.0, tm: None, rel: 0.0 },
                        VerticalAlign::Super => FM { above: base + 0.35 * fs, below: h - base - 0.35 * fs, mode: 0, shift: 0.0, tm: None, rel: 0.0 },
                        VerticalAlign::Length(v) => FM { above: base + v, below: h - base - v, mode: 0, shift: 0.0, tm: None, rel: 0.0 },
                        VerticalAlign::Baseline => FM { above: base, below: h - base, mode: 0, shift: 0.0, tm: None, rel: 0.0 },
                    };
                    if fm.mode == 0 {
                        let raise = self.in_inline.raise(self.items.len() + *c, line_over_bottom);
                        fm.above += raise;
                        fm.below -= raise;
                    }
                    fm
                }
            };
            if let PFKind::Text { item, .. } = &f.kind {
                last_text = Some((*item, fm));
            }
            // With `line-height: normal`, the fonts that fallback uses for
            // the text count too, each with its own half-leading (CSS
            // Inline 3 §5.1; Blink's used fonts).
            // (Not for a block ellipsis: its line height is zero.)
            if let (PFKind::Text { text, item }, Some(tm), 0, false) = (&f.kind, fm.tm, fm.mode, central || (block_ellipsis && matches!(&f.kind, PFKind::Text { item: MARKER_ITEM, .. }))) {
                if self.fallback_text || *item == MARKER_ITEM {
                    if let Some((fa, fd)) = fallback_extents(&mut self.fallback_free, &*self.lay, self.items, self.cstyle, *item, text, &tm, fm.shift) {
                        a = a.max(fa);
                        d = d.max(fd);
                    }
                }
            }
            if fm.mode == 0 {
                a = a.max(fm.above);
                d = d.max(fm.below);
            } else {
                let e = if let PFKind::Box(c) = &f.kind {
                    self.children[*c].margin_rect().h
                } else if fm.tm.is_some() {
                    fm.above + fm.below
                } else {
                    0.0
                };
                if e > extra_h {
                    extra_h = e;
                    extra_bottom = fm.mode == 2;
                    extra_center = fm.mode == 3;
                }
            }
            fms.push(fm);
        }
        // Backgrounds in tree order: an inline element's under those of the
        // elements inside it (which close, and push theirs, first).
        if self.cur.bg.windows(2).any(|w| w[0].item > w[1].item) {
            self.cur.bg.sort_by_key(|bg| bg.item);
        }
        for bg in &self.cur.bg {
            let style = self.style(bg.item).clone();
            // The struts below already account for undecorated inlines.
            if bg.w == 0.0 && !needs_bg(&style) {
                continue;
            }
            let tm = self.lay.text_metrics(&style);
            let c = central_shift(&tm) - self.in_inline.raise(bg.item, line_over_bottom);
            a = a.max(tm.above - c);
            d = d.max(tm.below + c);
        }
        for &i in &self.cur.struts {
            let style = self.style(i).clone();
            let tm = self.lay.text_metrics(&style);
            let c = central_shift(&tm) - self.in_inline.raise(i, line_over_bottom);
            a = a.max(tm.above - c);
            d = d.max(tm.below + c);
        }
        let h = (a + d).max(extra_h).max(0.0);
        let y = self.line_y();
        // A `bottom` aligned box taller than the rest of the line extends
        // it upwards: the line's own content stays at the bottom.
        let baseline = y + a + if extra_bottom && extra_h > a + d { extra_h - (a + d) } else if extra_center && extra_h > a + d { (extra_h - (a + d)) / 2.0 } else { 0.0 };

        // Horizontal alignment. Preserved spaces at the end of a `pre-wrap`
        // line, and other space separators (U+3000...) at the end of any
        // line but `break-spaces` ones, hang: they do not count.
        let mut hang = 0.0;
        if let Some(PF { kind: PFKind::Text { text, item }, w, .. }) = self.cur.frags.last().filter(|f| matches!(&f.kind, PFKind::Text { text, .. } if text.chars().next_back().is_some_and(|c| c == ' ' || lb::is_space_separator(c)))) {
            let st = self.style(*item).clone();
            let ws = st.white_space;
            let pre_wrap = ws == rabbithole_style::WhiteSpace::PreWrap;
            if !ws.is_break_spaces() && *item != MARKER_ITEM {
                let hangs = |c: char| (c == ' ' && pre_wrap) || lb::is_space_separator(c);
                let n = text.chars().rev().take_while(|c| hangs(*c)).count();
                if n > 0 {
                    let font = self.lay.font_for(&st);
                    let suffix_start = text.char_indices().rev().nth(n - 1).map_or(0, |(i, _)| i);
                    let suffix = &text[suffix_start..];
                    let width = if suffix.bytes().all(|b| b == b' ') {
                        self.lay.measurer.space_width(font, st.font_size) * n as f32
                    } else {
                        self.lay.measurer.width(font, st.font_size, suffix)
                    } + st.letter_spacing * n as f32;
                    let spaces = width.min(*w);
                    // Preserved spaces hang unconditionally at a soft wrap;
                    // before a forced break (or the end of the paragraph)
                    // only what overflows. Other space separators always.
                    hang = if pre_wrap && (forced || self.final_flush) { (self.cur.x - self.cur.right).clamp(0.0, spaces) } else { spaces };
                }
            }
        }
        let used = self.cur.x - self.cur.left - hang;
        if self.group_stats.len() <= self.group {
            self.group_stats.resize(self.group + 1, (0, 0.0, false));
        }
        // A lone word on the line, a third of the width or less.
        let line_text: Option<String> = (self.cstyle.text_wrap_style == 3).then(|| {
            self.cur
                .frags
                .iter()
                .map(|f| match &f.kind {
                    PFKind::Text { text, .. } => Some(text.as_str()),
                    PFKind::Box(_) => None,
                })
                .collect::<Option<String>>()
        }).flatten();
        let orphan = used <= (self.cur.align_right - self.cur.left) / 3.0
            && line_text.is_some_and(|t| !t.trim().is_empty() && !t.trim().chars().any(char::is_whitespace));
        let gs = &mut self.group_stats[self.group];
        gs.0 += 1;
        gs.1 = gs.1.max(used - self.cur.justified);
        gs.2 = orphan;
        let free = (self.cur.align_right - self.cur.left) - used;
        let shift_x = self.align_shift(align, free);

        if !self.line_abs.is_empty() {
            self.place_line_abs(shift_x);
        }
        let mut fragments: Vec<Fragment> = Vec::with_capacity(self.cur.frags.len() + self.cur.bg.len());
        for bg in &self.cur.bg {
            let style = self.style(bg.item).clone();
            let tm = self.lay.text_metrics(&style);
            let cw = self.content_w;
            let pt = style.padding.top.resolve_or_zero(cw) + style.border_width.top;
            let pb = style.padding.bottom.resolve_or_zero(cw) + style.border_width.bottom;
            let (rx, ry) = self.rel_of(bg.item);
            let ry = ry - self.in_inline.raise(bg.item, line_over_bottom);
            let (mut top, mut height) = (baseline + central_shift(&tm) - tm.asc - pt + ry, tm.asc + tm.desc + pt + pb);
            // `text-box-trim` on an inline box moves the edges of its content
            // area (and with them its padding and border) to the text edges;
            // the line box is not affected.
            let (trim_over, trim_under) = own_text_box_trim(&style);
            if trim_over || trim_under {
                let (over, under) = self.lay.text_edge_metrics(&style);
                if trim_over {
                    let d = tm.asc - over;
                    top += d;
                    height -= d;
                }
                if trim_under {
                    height -= tm.desc - under;
                }
            }
            fragments.push(Fragment {
                rect: Rect::new(bg.x + shift_x + rx, top, bg.w, height),
                baseline: baseline + ry,
                node: item_elem(self.items, bg.item),
                inert: style.pointer_events == rabbithole_style::PointerEvents::None,
                kind: FragmentKind::InlineBox {
                    style,
                    left_edge: bg.left_edge,
                    right_edge: bg.right_edge,
                },
            });
        }
        // Extents (on this line) of the inline elements that inset their
        // decorations.
        let mut box_ext: std::collections::HashMap<usize, (f32, f32)> = std::collections::HashMap::new();
        if !self.parent_open.is_empty() {
            let block = has_inset(self.cstyle);
            for f in &self.cur.frags {
                if let PFKind::Text { item, .. } = &f.kind {
                    if block && *item != MARKER_ITEM {
                        let e = box_ext.entry(BLOCK_BOX).or_insert((f.x, f.x + f.w));
                        e.0 = e.0.min(f.x);
                        e.1 = e.1.max(f.x + f.w);
                    }
                    let mut p = self.parent_open.get(*item).copied().flatten();
                    while let Some(o) = p {
                        let e = box_ext.entry(o).or_insert((f.x, f.x + f.w));
                        e.0 = e.0.min(f.x);
                        e.1 = e.1.max(f.x + f.w);
                        p = self.parent_open[o];
                    }
                }
            }
        }
        // `text-decoration-skip-spaces: start end`: no decoration under
        // the spaces starting or ending the line (left-to-right lines).
        let skip_spaces = self.decoration_space_skips();
        let frags = std::mem::take(&mut self.cur.frags);
        for (fi, (f, fm)) in frags.into_iter().zip(fms.into_iter()).enumerate() {
            match f.kind {
                PFKind::Text { text, item } => {
                    let tm = fm.tm.expect("text metrics");
                    let style = self.style(item).clone();
                    let (rx, ry) = if item == MARKER_ITEM { (0.0, 0.0) } else { self.rel_of(item) };
                    // `top` / `bottom`: against the line box's edges.
                    let fm = match fm.mode {
                        1 => FM { shift: baseline - (y + fm.above + fm.rel), ..fm },
                        2 => FM { shift: baseline - (y + h - fm.below + fm.rel), ..fm },
                        3 => FM { shift: baseline - (y + (h - fm.above - fm.below) / 2.0 + fm.above + fm.rel), ..fm },
                        _ => fm,
                    };
                    let bl = baseline - fm.shift + ry;
                    let oblique = self.lay.synthetic_oblique(tm.font, &style);
                    let decorated = !style.applied_decorations.is_empty();
                    if decorated && !box_ext.is_empty() && item != MARKER_ITEM {
                        self.decoration_extents(item, &style, &box_ext, f.x, f.w, fragments.len());
                    }
                    fragments.push(Fragment {
                        rect: Rect::new(f.x + shift_x + rx, bl - tm.asc, f.w, tm.asc + tm.desc),
                        baseline: bl,
                        node: if item == MARKER_ITEM { None } else { item_elem(self.items, item) },
                        inert: style.pointer_events == rabbithole_style::PointerEvents::None,
                        kind: FragmentKind::Text {
                            src: match self.items.get(item) {
                                Some(InlineItem::Text { node: Some(n), .. }) if item != MARKER_ITEM && *n < crate::tree::NO_SRC as NodeId => *n as u32,
                                _ => crate::tree::NO_SRC,
                            },
                            text: paint_text(&text, self.items.get(item)),
                            font: tm.font,
                            size: tm.size,
                            color: style.text_fill_color.unwrap_or(style.color),
                            letter_spacing: style.letter_spacing,
                            // (A fragment's inner word separators are
                            // no-break spaces: `word-spacing` widens them
                            // too, as its measured width already does.)
                            word_spacing: self.cur.frag_ws.get(fi).copied().unwrap_or(0.0) + style.word_spacing,
                            hidden: style.visibility == Visibility::Hidden,
                            decoration_info: decorated.then(|| {
                                let spaces = skip_spaces.get(fi).copied().unwrap_or((0.0, 0.0));
                                let baseline_shift = fm.shift - self.in_inline.raise(item, line_over_bottom);
                                self.lay.fragment_decorations(&style, tm, baseline_shift, (central, line_over_bottom), spaces)
                            }),
                            shadows: style.text_shadow.as_slice().into(),
                            stroke: crate::tree::GlyphStroke::for_style(&style).map(Box::new),
                            // Real small capitals when the face has them (the
                            // smcp feature); otherwise synthesized, unless
                            // font-synthesis-small-caps forbids it.
                            small_caps: style.font_variant_small_caps && style.font_synthesis_small_caps && !self.lay.ctx.fonts.has_feature(tm.font, *b"smcp"),
                            oblique,
                            emphasis: if item == MARKER_ITEM { None } else { emphasis_of(&style) },
                        },
                    });
                }
                PFKind::Box(c) => {
                    let child = &mut self.children[c];
                    let mr = child.margin_rect();
                    let top = match fm.mode {
                        1 => y,
                        2 => y + h - mr.h,
                        3 => y + (h - mr.h) / 2.0,
                        _ => baseline - fm.above,
                    };
                    let m = child.margin;
                    let (rx, ry) = self.rel_kids.get(c).copied().unwrap_or((0.0, 0.0));
                    child.translate(f.x + shift_x + m.left + rx - child.rect.x, top + m.top + ry - child.rect.y);
                    let node = child.node;
                    let rect = child.margin_rect();
                    fragments.push(Fragment {
                        rect,
                        baseline,
                        node,
                        inert: false,
                        kind: FragmentKind::Box(c),
                    });
                }
            }
        }
        for (o, (lo, hi)) in &box_ext {
            self.inset_seen.insert(*o);
            *self.inset_total.entry(*o).or_insert(0.0) += hi - lo;
        }
        self.lines.push(LineBox {
            rect: Rect::new(self.cur.left, y, (self.cur.align_right - self.cur.left).max(0.0), h),
            baseline,
            hanging: hang,
            fragments,
        });
        self.first_line = false;
        if let Some(s) = self.later_strut.take() {
            self.strut = s;
        }
        self.after_forced = forced;
        if forced {
            self.group += 1;
        }
        self.cur.offset_y += f64::from(h);
        let new_y = self.line_y();
        for c in std::mem::take(&mut self.pending_abs) {
            let ry = self.rel_kids.get(c).map_or(0.0, |r| r.1);
            self.children[c].static_pos.1 = new_y + ry;
        }
        let pending = std::mem::take(&mut self.pending_floats);
        for c in pending {
            self.layout_float_at(c, new_y);
        }
        self.start_line();
    }
}

fn needs_bg(style: &ComputedStyle) -> bool {
    // Even a transparent positioned (or filtered) inline establishes a
    // containing block. Preserve its fragments so absolute descendants can
    // use its edges.
    style.position != rabbithole_style::Position::Static
        || style.will_change_abs_cb
        || !style.filters.is_empty()
        || !style.backdrop_filters.is_empty()
        || !style.background_color.is_transparent()
        // A transparent padded inline still has a border box. It anchors
        // CSSOM rects and contributes to hit testing and overflow.
        || style.padding.left != rabbithole_style::Length::ZERO
        || style.padding.right != rabbithole_style::Length::ZERO
        || style.has_visible_border()
        || style.background_image.is_some()
        || !style.background_layers.is_empty()
        || !style.box_shadow.is_empty()
        || (style.outline_width > 0.0 && style.outline_style.is_visible())
        // Its images are asked for by its place, before there are any.
        || style.content.has_image()
}


