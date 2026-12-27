//! `::first-letter` (CSS 2.1 §5.12.2, CSS Pseudo-Elements 4 §2.4).
//!
//! Applied to a finished block container: the first typographic letter of
//! its first formatted line (possibly inside a descendant block, an inline
//! element or `::before` content), with the punctuation around it, is
//! wrapped in an inline box with the pseudo-element's style — or moved into
//! a float when the pseudo-element floats.

use crate::tree::{BoxKind, Flow, Formatting, InlineItem, LayoutBox};
use rabbithole_css::PseudoElement;
use rabbithole_style::{ComputedStyle, Display, Float, Position, WhiteSpace};
use std::rc::Rc;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scan {
    /// No content yet: keep looking in following siblings.
    NotFound,
    /// The first line starts with something that is not a letter.
    Stop,
    Done,
}

/// Wrap the first letter of `b` (a block container) in a box styled `fl`.
pub(crate) fn apply(b: &mut LayoutBox, fl: &Rc<ComputedStyle>, fonts: &rabbithole_gfx::FontContext) {
    if fl.display == Display::None {
        return;
    }
    let origin = b.style.clone();
    // An `initial-letter` makes the letter a float sized and placed to
    // span its lines (CSS Inline 3 section 7).
    if let Some(style) = initial_letter(fl, &origin, fonts) {
        scan(b, &Rc::new(style), &origin, true);
        return;
    }
    scan(b, fl, &origin, false);
}

/// Is `b` the box of an initial letter?
pub(crate) fn is_initial_letter(b: &LayoutBox) -> bool {
    b.pseudo == Some(PseudoElement::FirstLetter) && rabbithole_style::props::keyword_props::initial_letter(&b.style).is_some()
}

/// The style of an initial letter. The letter's cap height is the distance
/// from the cap height of the first line to the baseline of the line it sinks
/// to (7.4, `alphabetic` alignment): its font size follows from the cap height
/// of its font; its baseline lies on the baseline of the sink-th line of
/// text, which comes after the `size - sink` lines that the letter rises above
/// (`initial_letter_rise`).
///
/// In vertical writing modes the letter is a float in the logical space of
/// the vertical subtree, so the computed margin moved here is the physical
/// one on the block-start side. Text set upright or mixed aligns on the
/// central baseline: the letter is centred on the `size` lines it spans.
fn initial_letter(fl: &ComputedStyle, origin: &ComputedStyle, fonts: &rabbithole_gfx::FontContext) -> Option<ComputedStyle> {
    use rabbithole_style::{Length, WritingMode};
    if fl.float != Float::None || fl.writing_mode != origin.writing_mode {
        return None;
    }
    let (size, sink) = rabbithole_style::props::keyword_props::initial_letter(fl)?;
    let root = fonts.unit_line_metrics(&origin.font_family_list, origin.font_family, origin.font_weight, origin.is_italic());
    let (root_asc, root_desc) = (root.ascent * origin.font_size, root.descent * origin.font_size);
    let line = origin.line_height_px();
    let root_cap = fonts.cap_height_em(&origin.font_family_list, origin.font_family, origin.font_weight, origin.is_italic()).map_or(root_asc, |c| c * origin.font_size);
    let letter = fonts.unit_line_metrics(&fl.font_family_list, fl.font_family, fl.font_weight, fl.is_italic());
    let letter_cap = fonts.cap_height_em(&fl.font_family_list, fl.font_family, fl.font_weight, fl.is_italic()).unwrap_or(letter.ascent);
    if !(line > 0.0 && letter_cap > 0.0) {
        return None;
    }
    let font_size = ((size - 1.0) * line + root_cap) / letter_cap;
    let (asc, desc) = (letter.ascent * font_size, letter.descent * font_size);
    // The letter's cap top is at the cap height of the first line it spans, so
    // its baseline is on the size-th line; the text starts below the lines the
    // letter rises over. `text-box-trim` at the start cuts that space off.
    let rise = (size - sink as f32).max(0.0);
    let trims = rabbithole_style::props::keyword_props::declared(origin, "text-box-trim").is_some_and(|t| matches!(t, "trim-start" | "trim-both"));
    let top = if origin.central_baseline() { (size * line - asc - desc) / 2.0 } else { (line - (root_asc + root_desc)) / 2.0 + root_asc + (size - 1.0) * line - asc };
    let top = top - if trims { rise * line } else { 0.0 };
    let rise = if trims { 0.0 } else { rise };
    let mut s = fl.clone();
    s.font_size = font_size;
    s.line_height = Some(asc + desc);
    s.line_height_number = None;
    let rtl = origin.direction == rabbithole_style::Direction::Rtl;
    s.float = if rtl { Float::Right } else { Float::Left };
    let m = &mut s.margin;
    let (before, after) = match origin.writing_mode {
        WritingMode::HorizontalTb => (&mut m.top, &mut m.bottom),
        WritingMode::VerticalRl => (&mut m.right, &mut m.left),
        _ => (&mut m.left, &mut m.right),
    };
    let margin_before = match *before {
        Length::Px(v) => v + top,
        _ => top,
    };
    *before = Length::Px(margin_before);
    // The letter keeps text off the lines it sinks into, however short it is.
    let margin_after = match *after {
        Length::Px(v) => v,
        _ => 0.0,
    };
    let reach = (rise + sink as f32) * line - (margin_before + asc + desc);
    *after = Length::Px(margin_after.max(reach));
    Some(s)
}

/// The lines, fractions included, that an initial letter of style `s` rises
/// above the first line of text, which starts that far below it.
pub(crate) fn initial_letter_rise(s: &ComputedStyle) -> f32 {
    rabbithole_style::props::keyword_props::initial_letter(s).map_or(0.0, |(size, sink)| (size - sink as f32).max(0.0))
}

/// `initial` is set for an initial letter.
fn scan(b: &mut LayoutBox, fl: &Rc<ComputedStyle>, origin: &Rc<ComputedStyle>, initial: bool) -> Scan {
    match b.formatting {
        Formatting::Inline => scan_inline(b, fl, origin, initial),
        Formatting::Block => {
            for c in b.children.iter_mut() {
                if !c.flow.is_in_flow() {
                    continue;
                }
                if !matches!(c.kind, BoxKind::Block | BoxKind::AnonymousBlock) || !matches!(c.formatting, Formatting::Inline | Formatting::Block) {
                    return Scan::Stop;
                }
                match scan(c, fl, origin, initial) {
                    Scan::NotFound => continue,
                    r => {
                        if r == Scan::Done {
                            // The box now holds content of an ancestor's
                            // pseudo-element: never reuse it on its own.
                            c.never_reuse = true;
                            // Nor what an earlier layout made of its items.
                            c.pieces = None;
                            c.intrinsic_cache = None;
                            c.flex_content_cache = None;
                            c.flex_measure = None;
                            c.layout_cache = None;
                            c.contents_fp.set(None);
                        }
                        return r;
                    }
                }
            }
            Scan::NotFound
        }
        _ => Scan::Stop,
    }
}

/// The pseudo-element's style for text styled `text`: the properties its
/// own rules leave inherited come from the text's parent (the innermost
/// element around the letter, CSS 2.1 §5.12.2 fictional tag sequence)
/// rather than from the originating element.
fn letter_style(fl: &Rc<ComputedStyle>, origin: &Rc<ComputedStyle>, text: &Rc<ComputedStyle>) -> ComputedStyle {
    let mut s = (**fl).clone();
    if !Rc::ptr_eq(origin, text) {
        macro_rules! inherit {
            ($($f:ident),*) => {$(
                if fl.$f == origin.$f && text.$f != origin.$f {
                    s.$f = text.$f.clone();
                }
            )*};
        }
        inherit!(color, font_family, font_family_list, font_weight, font_style, font_stretch, letter_spacing, word_spacing, text_transform, visibility, text_shadow, applied_decorations, font_variant_small_caps);
        if fl.font_size == origin.font_size && text.font_size != origin.font_size {
            s.font_size = text.font_size;
            if fl.line_height == origin.line_height && fl.line_height_number == origin.line_height_number {
                s.line_height = text.line_height;
                s.line_height_number = text.line_height_number;
            }
        }
    }
    s.position = Position::Static;
    s.display = if fl.float != Float::None { Display::Block } else { Display::Inline };
    s
}

fn scan_inline(b: &mut LayoutBox, fl: &Rc<ComputedStyle>, origin: &Rc<ComputedStyle>, initial: bool) -> Scan {
    // Punctuation-only text before the letter (e.g. an open quote from
    // `::before`): (item, start, end).
    let mut pending: Vec<(usize, usize, usize)> = Vec::new();
    let mut found = false;
    for i in 0..b.items.len() {
        let (text, style) = match &b.items[i] {
            InlineItem::Text { text, style, .. } => (text, style),
            InlineItem::Open { .. } | InlineItem::Close | InlineItem::Float(_) | InlineItem::Absolute(_) => continue,
            InlineItem::Atomic(_) | InlineItem::Break | InlineItem::ClearBreak(_) => return Scan::Stop,
        };
        match letter_range(text, style.white_space) {
            Extent::Skip => continue,
            Extent::Stop => return Scan::Stop,
            Extent::Punct(s, e) => pending.push((i, s, e)),
            Extent::Letter(s, e) => {
                pending.push((i, s, e));
                found = true;
                break;
            }
        }
    }
    if !found {
        return if pending.is_empty() { Scan::NotFound } else { Scan::Stop };
    }
    let floated = fl.float != Float::None;
    // Splice from the last piece backwards so earlier indices stay valid.
    let mut float_items: Vec<InlineItem> = Vec::new();
    for &(i, start, end) in pending.iter().rev() {
        let InlineItem::Text { text, style, node, elem } = &b.items[i] else { unreachable!() };
        let (text, style, node, elem) = (text.clone(), style.clone(), *node, *elem);
        let text_item = |t: &str, style: &Rc<ComputedStyle>| InlineItem::Text { text: Rc::from(t), style: style.clone(), node, elem };
        let s = Rc::new(letter_style(fl, origin, &style));
        let mut repl: Vec<InlineItem> = Vec::with_capacity(5);
        // Preserved white space before an initial letter is in its box, set
        // in its own font.
        let leading = initial && start > 0 && !matches!(style.white_space, WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine);
        if start > 0 && !leading {
            repl.push(text_item(&text[..start], &style));
        }
        if floated {
            float_items.insert(0, text_item(&text[start..end], &s));
            if leading {
                float_items.insert(0, text_item(&text[..start], &style));
            }
            if pending[0].0 == i {
                repl.push(InlineItem::Float(usize::MAX));
            }
        } else {
            repl.push(InlineItem::Open { node: None, style: s.clone() });
            repl.push(text_item(&text[start..end], &s));
            repl.push(InlineItem::Close);
        }
        if end < text.len() {
            repl.push(text_item(&text[end..], &style));
        }
        b.items.splice(i..i + 1, repl);
    }
    if floated {
        let i = pending[0].0;
        let at = (i..b.items.len()).find(|&k| matches!(b.items[k], InlineItem::Float(usize::MAX))).expect("float placeholder");
        let mut s = letter_style(fl, origin, origin);
        s.display = Display::Block;
        let mut fb = LayoutBox::new(BoxKind::Block, None, Rc::new(s));
        fb.pseudo = Some(PseudoElement::FirstLetter);
        fb.flow = if fl.float == Float::Right { Flow::FloatRight } else { Flow::FloatLeft };
        fb.bfc_root = true;
        fb.formatting = Formatting::Inline;
        fb.items = float_items;
        if initial {
            // The letter is on the first line, after its indent.
            let indent = origin.text_indent.resolve_or_zero(0.0);
            if indent != 0.0 {
                let mut s = (*fb.style).clone();
                let m = &mut s.margin;
                let start = match origin.writing_mode {
                    rabbithole_style::WritingMode::HorizontalTb => if origin.direction == rabbithole_style::Direction::Rtl { &mut m.right } else { &mut m.left },
                    rabbithole_style::WritingMode::SidewaysLr => &mut m.bottom,
                    _ => &mut m.top,
                };
                *start = rabbithole_style::Length::Px(start.resolve_or_zero(0.0) + indent);
                fb.style = Rc::new(s);
            }
        }
        // Atomic indices follow item order: insert the float at its
        // position among the container's children.
        let pos = b.items[..at].iter().filter(|it| matches!(it, InlineItem::Atomic(_) | InlineItem::Float(_) | InlineItem::Absolute(_))).count();
        for it in b.items.iter_mut() {
            if let InlineItem::Atomic(k) | InlineItem::Float(k) | InlineItem::Absolute(k) = it {
                if *k >= pos && *k != usize::MAX {
                    *k += 1;
                }
            }
        }
        b.children.insert(pos, fb);
        b.items[at] = InlineItem::Float(pos);
    }
    Scan::Done
}

#[derive(Debug, PartialEq, Eq)]
enum Extent {
    /// Only (collapsible) white space.
    Skip,
    /// Starts with something that cannot begin a first letter.
    Stop,
    /// Byte range of the first letter and its punctuation.
    Letter(usize, usize),
    /// Only punctuation up to the end: the letter may follow in the next
    /// text.
    Punct(usize, usize),
}

fn is_punct(c: char) -> bool {
    matches!(
        c.general_category(),
        GeneralCategory::ConnectorPunctuation
            | GeneralCategory::DashPunctuation
            | GeneralCategory::OpenPunctuation
            | GeneralCategory::ClosePunctuation
            | GeneralCategory::InitialPunctuation
            | GeneralCategory::FinalPunctuation
            | GeneralCategory::OtherPunctuation
    )
}

fn is_mark(c: char) -> bool {
    matches!(c.general_category(), GeneralCategory::NonspacingMark | GeneralCategory::SpacingMark | GeneralCategory::EnclosingMark)
}

/// Letters of cursive scripts that join their neighbours (Arabic, Syriac,
/// N'Ko, Mongolian).
fn joins(c: char) -> bool {
    matches!(c as u32, 0x0620..=0x064A | 0x066E..=0x06D3 | 0x06FA..=0x06FF | 0x0710..=0x074F | 0x0750..=0x077F | 0x07CA..=0x07EA | 0x0860..=0x086A | 0x08A0..=0x08C9 | 0x1820..=0x1878 | 0xFB50..=0xFDFF | 0xFE70..=0xFEFC)
}

fn letter_range(text: &str, ws: WhiteSpace) -> Extent {
    let newline_breaks = !matches!(ws, WhiteSpace::Normal | WhiteSpace::Nowrap);
    // White space, including non-collapsible spaces (Zs).
    let space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}') || c.general_category() == GeneralCategory::SpaceSeparator;
    let mut it = text.char_indices().peekable();
    // Leading white space.
    let mut start = None;
    while let Some(&(i, c)) = it.peek() {
        if c == '\n' && newline_breaks {
            return Extent::Stop;
        }
        if matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}' | '\u{200B}') {
            it.next();
            continue;
        }
        if space(c) {
            // Text starting with a non-collapsible space (no-break space,
            // en space, ...) has no first letter (as in browsers).
            return Extent::Stop;
        }
        start = Some(i);
        break;
    }
    let Some(start) = start else { return Extent::Skip };
    // Preceding punctuation (with spaces between it and the letter).
    let mut letter = None;
    for (i, c) in it.by_ref() {
        if is_punct(c) || (space(c) && c != '\n' && i > start) {
            continue;
        }
        if space(c) || c.is_control() {
            return Extent::Stop;
        }
        if joins(c) && text[i + c.len_utf8()..].chars().find(|&n| !is_mark(n)).is_some_and(joins) {
            // Splitting a cursive word would break its joining forms.
            return Extent::Stop;
        }
        letter = Some((i, c));
        break;
    }
    let Some((li, lc)) = letter else { return Extent::Punct(start, text.len()) };
    let mut end = li + lc.len_utf8();
    // A regional indicator pair is one grapheme (a flag).
    let regional = |c: char| ('\u{1F1E6}'..='\u{1F1FF}').contains(&c);
    if regional(lc) {
        if let Some(n) = text[end..].chars().next().filter(|&n| regional(n)) {
            end += n.len_utf8();
        }
    }
    // Combining marks of the letter, then following punctuation.
    let rest = &text[end..];
    let mut in_marks = true;
    // Typographic spaces (Zs other than word separators) between the
    // letter and following punctuation belong to it (CSS Pseudo 4 §2.3).
    let typographic_space = |c: char| c.general_category() == GeneralCategory::SpaceSeparator && !matches!(c, ' ' | '\u{a0}' | '\u{1361}');
    let mut pending = 0;
    for c in rest.chars() {
        if in_marks && is_mark(c) {
            end += c.len_utf8();
            continue;
        }
        in_marks = false;
        if is_punct(c) {
            end += pending + c.len_utf8();
            pending = 0;
        } else if typographic_space(c) {
            pending += c.len_utf8();
        } else {
            break;
        }
    }
    Extent::Letter(start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extent_includes_surrounding_punctuation() {
        assert_eq!(letter_range("  Test", WhiteSpace::Normal), Extent::Letter(2, 3));
        assert_eq!(letter_range("(T)est", WhiteSpace::Normal), Extent::Letter(0, 3));
        assert_eq!(letter_range("\u{201C}A\u{201D}, b", WhiteSpace::Normal), Extent::Letter(0, 8));
        assert_eq!(letter_range("   ", WhiteSpace::Normal), Extent::Skip);
        assert_eq!(letter_range("\u{a0}", WhiteSpace::Normal), Extent::Stop);
        assert_eq!(letter_range("\u{2002}B", WhiteSpace::Normal), Extent::Stop);
        assert_eq!(letter_range("\u{639}\u{627}", WhiteSpace::Normal), Extent::Stop);
        assert_eq!(letter_range("\u{201C}", WhiteSpace::Normal), Extent::Punct(0, 3));
        assert_eq!(letter_range("\nx", WhiteSpace::Pre), Extent::Stop);
        // Dash and connector punctuation (Pd, Pc) belong to the first
        // letter too (CSS Pseudo 4 §2.3), as do typographic spaces before
        // following punctuation.
        assert_eq!(letter_range("-x", WhiteSpace::Normal), Extent::Letter(0, 2));
        assert_eq!(letter_range("x\u{2001}!", WhiteSpace::Normal), Extent::Letter(0, 5));
        assert_eq!(letter_range("x !", WhiteSpace::Normal), Extent::Letter(0, 1));
        // Combining marks stay with their letter.
        assert_eq!(letter_range("e\u{301}t", WhiteSpace::Normal), Extent::Letter(0, 3));
        assert_eq!(letter_range("\u{1F1EC}\u{1F1E7} UK", WhiteSpace::Normal), Extent::Letter(0, 8));
    }
}

/// `::first-line` (CSS 2.1 §5.12.1), for its color: the text of the first
/// formatted line of `b` (possibly inside a descendant block) whose color
/// is inherited from `b` takes the pseudo-element's color. The blocks between
/// `b` and that line are not reused without `b`: the line is the first one
/// only as long as nothing comes before it.
pub(crate) fn apply_first_line_color(b: &mut LayoutBox, fl: &ComputedStyle) {
    let origin = b.style.color;
    let font_size = b.style.font_size;
    let own_cache = b.layout_cache.take();
    forget_first_line_layouts(b);
    b.layout_cache = own_cache;
    if fl.background_color.a > 0 || fl.background_layers.iter().any(|l| !matches!(l.image, rabbithole_style::BackgroundImage::None)) {
        if let Some(line) = first_line_box(b).and_then(|c| c.lines.first_mut()) {
            add_first_line_background(line, fl, font_size);
        }
    }
    if fl.color == origin {
        return;
    }
    if let Some(c) = first_line_box(b) {
        for letter in c.children.iter_mut().filter(|k| is_initial_letter(k)) {
            for line in &mut letter.lines {
                for f in &mut line.fragments {
                    if let crate::tree::FragmentKind::Text { color, .. } = &mut f.kind {
                        if *color == origin {
                            *color = fl.color;
                        }
                    }
                }
            }
        }
        if let Some(marker) = c.inline_overflow.as_deref_mut().and_then(|o| o.marker.as_mut()) {
            if marker.first_color == origin {
                marker.first_color = fl.color;
            }
        }
        for f in &mut c.lines[0].fragments {
            match &mut f.kind {
                crate::tree::FragmentKind::Text { color, shadows, .. } => {
                    if *color == origin {
                        *color = fl.color;
                        // (Shadows in `currentcolor` follow.)
                        shadows.iter_mut().filter(|s| s.color == origin).for_each(|s| s.color = fl.color);
                    }
                }
                // An inline box inheriting the line's color: its
                // `currentcolor` values take the first line's color.
                crate::tree::FragmentKind::InlineBox { style, .. } if style.color == origin => {
                    *style = std::rc::Rc::new(first_line_box_style(style, origin, fl.color));
                }
                _ => {}
            }
        }
    }
}

/// The background of `::first-line`, which wraps the line's content like
/// an inline box: from the leftmost to the rightmost fragment, as tall as
/// the text of the block's own font, painted under the line's content.
fn add_first_line_background(line: &mut crate::tree::LineBox, fl: &ComputedStyle, font_size: f32) {
    use crate::tree::{Fragment, FragmentKind};
    let mut x: Option<(f32, f32)> = None;
    let mut y: Option<(f32, f32)> = None;
    let mut any_y: Option<(f32, f32)> = None;
    let grow = |r: &mut Option<(f32, f32)>, a: f32, b: f32| *r = Some(r.map_or((a, b), |(lo, hi)| (lo.min(a), hi.max(b))));
    for f in &line.fragments {
        if f.rect.w <= 0.0 && !matches!(f.kind, FragmentKind::InlineBox { .. }) {
            continue;
        }
        grow(&mut x, f.rect.x, f.rect.x + f.rect.w);
        if let FragmentKind::Text { size, .. } = &f.kind {
            grow(&mut any_y, f.rect.y, f.rect.y + f.rect.h);
            if (*size - font_size).abs() < 0.01 {
                grow(&mut y, f.rect.y, f.rect.y + f.rect.h);
            }
        }
    }
    let (Some((x0, x1)), Some((y0, y1))) = (x, y.or(any_y)) else { return };
    let mut style = fl.clone();
    style.border_width = rabbithole_style::Edges::all(0.0);
    style.padding = rabbithole_style::Edges::all(rabbithole_style::Length::Px(0.0));
    style.box_shadow = Default::default();
    style.outline_width = 0.0;
    style.position = rabbithole_style::Position::Static;
    style.opacity = 1.0;
    line.fragments.insert(0, Fragment {
        rect: rabbithole_gfx::Rect::new(x0, y0, x1 - x0, y1 - y0),
        baseline: line.baseline,
        node: None,
        inert: true,
        kind: FragmentKind::InlineBox { style: std::rc::Rc::new(style), left_edge: true, right_edge: true },
    });
}

/// `style` (of an inline box on the first line) with `color` and the
/// colors equal to it (`currentcolor` values, as computed) in `to`.
fn first_line_box_style(style: &rabbithole_style::ComputedStyle, origin: rabbithole_gfx::Color, to: rabbithole_gfx::Color) -> rabbithole_style::ComputedStyle {
    let mut s = style.clone();
    s.color = to;
    let swap = |c: &mut rabbithole_gfx::Color| {
        if *c == origin {
            *c = to;
        }
    };
    swap(&mut s.background_color);
    swap(&mut s.border_color.top);
    swap(&mut s.border_color.right);
    swap(&mut s.border_color.bottom);
    swap(&mut s.border_color.left);
    s.box_shadow.iter_mut().for_each(|sh| swap(&mut sh.color));
    if let Some(c) = s.outline_color.as_mut() {
        swap(c);
    }
    use rabbithole_style::BackgroundImage as I;
    for l in s.background_layers.iter_mut() {
        if let I::LinearGradient { stops, .. } | I::RadialGradient { stops, .. } | I::ConicGradient { stops, .. } = &mut l.image {
            stops.iter_mut().for_each(|st| swap(&mut st.color));
        }
    }
    s
}

/// Drop the layout cache entries from `b` down to its first formatted line.
fn forget_first_line_layouts(b: &mut LayoutBox) {
    b.layout_cache = None;
    match b.formatting {
        Formatting::Inline => b.children.iter_mut().filter(|k| is_initial_letter(k)).for_each(|k| k.layout_cache = None),
        Formatting::Block => {
            if let Some(c) = b.children.iter_mut().find(|c| c.flow.is_in_flow() && has_line(c)) {
                forget_first_line_layouts(c);
            }
        }
        _ => {}
    }
}

fn first_line_box(b: &mut LayoutBox) -> Option<&mut LayoutBox> {
    match b.formatting {
        Formatting::Inline => (!b.lines.is_empty()).then_some(b),
        Formatting::Block => {
            for c in b.children.iter_mut() {
                if !c.flow.is_in_flow() {
                    continue;
                }
                if !matches!(c.kind, BoxKind::Block | BoxKind::AnonymousBlock) || !matches!(c.formatting, Formatting::Inline | Formatting::Block) {
                    return None;
                }
                if has_line(c) {
                    return first_line_box(c);
                }
            }
            None
        }
        _ => None,
    }
}

fn has_line(b: &LayoutBox) -> bool {
    match b.formatting {
        Formatting::Inline => !b.lines.is_empty(),
        Formatting::Block => b.children.iter().any(|c| c.flow.is_in_flow() && (!matches!(c.formatting, Formatting::Inline | Formatting::Block) || has_line(c))),
        _ => true,
    }
}
