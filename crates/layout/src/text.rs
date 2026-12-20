//! Text processing for inline layout: white-space handling, text-transform
//! and a width-measurement cache.

use rabbithole_gfx::{FontContext, FontId};
use rabbithole_style::{ComputedStyle, WhiteSpace};
#[cfg(test)]
use rabbithole_style::{TextTransform, LANG_EL, LANG_TR};
use std::collections::HashMap;

/// A unit of processed text.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Seg {
    /// A run of non-whitespace characters (may be a preserved space in
    /// `pre` modes).
    Word(String),
    /// A collapsible space (break opportunity).
    Space,
    /// A forced line break (`\n` in pre / pre-wrap / pre-line).
    Break,
    /// A break opportunity without width (U+200B, `<wbr>`).
    Opportunity,
    /// A space collapsed into the previous element's trailing space: it
    /// leaves no width but is still a break opportunity of its own element.
    CollapsedSpace,
}

/// Tracks collapsible-space state across adjacent text items.
#[derive(Debug, Default)]
pub(crate) struct Collapser {
    /// Whether the previous emitted thing was a space (or a line start).
    pub prev_space: bool,
    /// The last character other than white space and default ignorables
    /// (for the segment break transformation).
    pub last: Option<char>,
}

impl Collapser {
    pub fn new() -> Self {
        Collapser { prev_space: true, last: None }
    }
}

/// Default ignorable code points skipped by the segment break
/// transformation (U+200B is significant).
fn ignorable(c: char) -> bool {
    matches!(c as u32, 0xAD | 0x34F | 0x61C | 0x115F | 0x1160 | 0x17B4 | 0x17B5 | 0x180B..=0x180F | 0x200C..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0x3164 | 0xFE00..=0xFE0F | 0xFEFF | 0xFFA0 | 0xE0000..=0xE0FFF)
}

/// Bidi formatting characters (marks, embeddings, overrides, isolates).
fn bidi_control(c: char) -> bool {
    matches!(c as u32, 0x61C | 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069)
}

/// East Asian Width F, W or H, Hangul excluded.
fn ea_wide_not_hangul(c: char) -> bool {
    let u = c as u32;
    let hangul = matches!(u, 0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7FF | 0xFFA0..=0xFFDC);
    !hangul
        && matches!(u, 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA000..=0xA4CF | 0xF900..=0xFAFF | 0xFE10..=0xFE19 | 0xFE30..=0xFE6F | 0xFF00..=0xFFDC | 0xFFE0..=0xFFEE | 0x1F200..=0x1F2FF | 0x20000..=0x3FFFD)
}

/// Is a collapsible segment break between `prev` and `next` removed
/// (CSS Text 3 §4.1.2)? Next to a zero-width space, or between two East
/// Asian wide characters (not Hangul).
fn segment_break_removed(prev: Option<char>, next: Option<char>) -> bool {
    match (prev, next) {
        (Some('\u{200b}'), _) | (_, Some('\u{200b}')) => true,
        (Some(a), Some(b)) => ea_wide_not_hangul(a) && ea_wide_not_hangul(b),
        _ => false,
    }
}

/// Apply `text-transform` (the case, then `full-width` and
/// `full-size-kana`), with the case tailorings of the content language.
#[cfg(test)]
pub(crate) fn transform_style(text: &str, style: &ComputedStyle) -> String {
    transform_style_in(text, style, false)
}

/// [`transform_style`] for text that continues a word (`mid_word`: the
/// previous text of the paragraph ends with a letter or digit, so
/// `capitalize` leaves its first letter alone).
pub(crate) fn transform_style_in(text: &str, style: &ComputedStyle, mid_word: bool) -> String {
    rabbithole_style::text_transform::apply(text, style.text_transform, style.text_transform_extra, style.lang, mid_word)
}

#[cfg(test)]
fn transform(text: &str, t: TextTransform) -> String {
    rabbithole_style::text_transform::apply(text, t, 0, 0, false)
}

fn is_collapsible_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

/// Split `text` into segments according to `white-space`.
#[cfg(test)]
pub(crate) fn segment(text: &str, ws: WhiteSpace, st: &mut Collapser, out: &mut Vec<Seg>) {
    segment_tabs(text, ws, st, out, false)
}

/// Like [`segment`], with the `tab-size` (in spaces) for preserved tabs.
/// Soft hyphens (U+00AD) stay in the words when `keep_shy` (`hyphens`
/// other than `none`): they are break opportunities, shown as a hyphen
/// only at the end of a line.
pub(crate) fn segment_tabs(text: &str, ws: WhiteSpace, st: &mut Collapser, out: &mut Vec<Seg>, keep_shy: bool) {
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut Vec<Seg>| {
        if !word.is_empty() {
            out.push(Seg::Word(std::mem::take(word)));
        }
    };
    let preserve_spaces = matches!(ws, WhiteSpace::Pre | WhiteSpace::PreWrap) || ws.is_break_spaces();
    let preserve_newlines = ws.preserves_newlines();
    // Segment breaks may vanish only in texts that have one.
    let collapses_nl = !preserve_newlines && text.as_bytes().contains(&b'\n');
    let entry_len = out.len();
    let after_content = st.prev_space && st.last.is_some() && !preserve_spaces;
    for (i, ch) in text.char_indices() {
        match ch {
            '\u{ad}' => {
                if keep_shy {
                    word.push('\u{ad}');
                }
            }
            '\u{200b}' => {
                // Zero-width space: break opportunity without width.
                flush(&mut word, out);
                out.push(Seg::Opportunity);
                // Not white space: spaces around it are not collapsed.
                st.prev_space = false;
                st.last = Some(ch);
            }
            '\u{a0}' => {
                // Kept (not a collapsible, hanging or trimmed space): it
                // measures and paints as a space.
                word.push('\u{a0}');
                st.prev_space = false;
                st.last = Some(ch);
            }
            '\r' => {}
            // The other characters of the BK and NL line break classes
            // always end the line (UAX #14 LB4, LB5). U+000B is a control
            // character (Cc) that CSS Text 3 keeps visible, like U+0085, so
            // it stays in the text.
            '\u{c}' | '\u{2028}' | '\u{2029}' => {
                flush(&mut word, out);
                out.push(Seg::Break);
                st.prev_space = true;
            }
            '\n' if preserve_newlines => {
                flush(&mut word, out);
                out.push(Seg::Break);
                st.prev_space = true;
            }
            '\t' if preserve_spaces => {
                // A preserved tab: its width (up to the next tab stop) is
                // known only when it is placed on a line.
                flush(&mut word, out);
                out.push(Seg::Word("\t".into()));
                st.prev_space = false;
            }
            c if preserve_spaces && c == ' ' => {
                flush(&mut word, out);
                out.push(Seg::Word(" ".into()));
                st.prev_space = false;
            }
            c if is_collapsible_ws(c) => {
                if let Some(l) = word.chars().next_back() {
                    st.last = if ignorable(l) { word.chars().rev().find(|c| !ignorable(*c)).or(st.last) } else { Some(l) };
                }
                flush(&mut word, out);
                if !st.prev_space {
                    // A white space run with a segment break may vanish.
                    let removed = collapses_nl && {
                        let rest = &text[i..];
                        let run = rest.find(|c: char| !is_collapsible_ws(c)).unwrap_or(rest.len());
                        rest[..run].contains('\n') && segment_break_removed(st.last, rest[run..].chars().find(|c| !ignorable(*c)))
                    };
                    if !removed {
                        out.push(Seg::Space);
                    }
                    st.prev_space = true;
                } else if after_content && out.len() == entry_len {
                    out.push(Seg::CollapsedSpace);
                }
            }
            // CSS Text 3 §4.1.1: bidi formatting characters are ignored by
            // the collapsing of spaces, so a space that follows one still
            // collapses into the space before it.
            c if bidi_control(c) => word.push(c),
            c => {
                word.push(c);
                st.prev_space = false;
            }
        }
    }
    if let Some(l) = word.chars().rev().find(|c| !ignorable(*c)) {
        st.last = Some(l);
    }
    flush(&mut word, out);
}

/// Caches text widths per (font, size).
pub(crate) struct Measurer<'a> {
    pub fonts: &'a FontContext,
    cache: rabbithole_gfx::fxhash::FxHashMap<(usize, u32), rabbithole_gfx::fxhash::FxHashMap<String, f32>>,
}

impl<'a> Measurer<'a> {
    pub fn new(fonts: &'a FontContext) -> Self {
        Measurer {
            fonts,
            cache: Default::default(),
        }
    }

    pub fn width(&mut self, font: FontId, size: f32, text: &str) -> f32 {
        let key = (font.0, size.to_bits());
        let per_font = self.cache.entry(key).or_default();
        if let Some(w) = per_font.get(text) {
            return *w;
        }
        // Soft hyphens are invisible (the hyphen shown at a line end is
        // measured on its own).
        // (U+00AD and U+00A0 both start with the byte 0xC2: plain texts
        // skip the character search.)
        let w = if text.as_bytes().contains(&0xC2) && text.contains(['\u{ad}', '\u{a0}']) { self.fonts.measure(font, size, &text.replace('\u{ad}', "").replace('\u{a0}', " ")) } else { self.fonts.measure(font, size, text) };
        if text.len() <= 64 {
            per_font.insert(text.to_string(), w);
        }
        w
    }

    pub fn space_width(&mut self, font: FontId, size: f32) -> f32 {
        self.width(font, size, " ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapses_whitespace() {
        let mut st = Collapser::new();
        let mut out = Vec::new();
        segment("  hello \n  world  ", WhiteSpace::Normal, &mut st, &mut out);
        assert_eq!(
            out,
            vec![Seg::Word("hello".into()), Seg::Space, Seg::Word("world".into()), Seg::Space]
        );
        assert!(st.prev_space);
    }

    #[test]
    fn preserves_pre() {
        let mut st = Collapser::new();
        let mut out = Vec::new();
        segment("a  b\nc", WhiteSpace::Pre, &mut st, &mut out);
        assert_eq!(
            out,
            vec![
                Seg::Word("a".into()),
                Seg::Word(" ".into()),
                Seg::Word(" ".into()),
                Seg::Word("b".into()),
                Seg::Break,
                Seg::Word("c".into())
            ]
        );
    }

    #[test]
    fn segment_breaks_between_wide_characters_vanish() {
        let mut st = Collapser::new();
        let mut out = Vec::new();
        segment("中\n文 a\nb", WhiteSpace::Normal, &mut st, &mut out);
        assert_eq!(out, vec![Seg::Word("中".into()), Seg::Word("文".into()), Seg::Space, Seg::Word("a".into()), Seg::Space, Seg::Word("b".into())]);
    }

    #[test]
    fn spaces_around_bidi_controls_collapse_together() {
        let mut st = Collapser::new();
        let mut out = Vec::new();
        segment("RLO  \u{202e} \nlevel", WhiteSpace::Normal, &mut st, &mut out);
        let spaces = out.iter().filter(|s| **s == Seg::Space).count();
        assert_eq!(spaces, 1, "{out:?}");
    }

    #[test]
    fn transform_tailorings() {
        let mut st = ComputedStyle::initial();
        st.text_transform = TextTransform::Uppercase;
        st.lang = LANG_TR;
        assert_eq!(transform_style("istanbul", &st), "İSTANBUL");
        st.lang = LANG_EL;
        assert_eq!(transform_style("καλημέρα", &st), "ΚΑΛΗΜΕΡΑ");
        st.lang = 0;
        st.text_transform = TextTransform::Capitalize;
        assert_eq!(transform_style("(hello ǆx", &st), "(Hello ǅx");
        st.text_transform_extra = 1;
        assert_eq!(transform_style("ab c", &st), "Ａｂ Ｃ");
        st.text_transform_extra = 0;
        assert_eq!(transform_style_in("xx yy", &st, true), "xx Yy");
    }

    #[test]
    fn bk_and_nl_class_characters_break_the_line() {
        let mut st = Collapser::new();
        let mut out = Vec::new();
        segment("a\u{c}b\u{2028}c\u{2029}d", WhiteSpace::Normal, &mut st, &mut out);
        let breaks = out.iter().filter(|s| **s == Seg::Break).count();
        assert_eq!(breaks, 3);
    }

    #[test]
    fn vertical_tab_stays_a_visible_control_character() {
        let mut st = Collapser::new();
        let mut out = Vec::new();
        segment("a\u{b}b", WhiteSpace::Normal, &mut st, &mut out);
        assert!(out.iter().all(|s| *s != Seg::Break), "{out:?}");
        let text: String = out.iter().filter_map(|s| if let Seg::Word(w) = s { Some(w.as_str()) } else { None }).collect();
        assert_eq!(text, "a\u{b}b");
    }

    #[test]
    fn transforms() {
        assert_eq!(transform("hello big world", TextTransform::Capitalize), "Hello Big World");
        assert_eq!(transform("Ab", TextTransform::Uppercase), "AB");
    }
}
