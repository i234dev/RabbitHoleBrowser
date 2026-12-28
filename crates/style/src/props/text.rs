//! Text and font properties beyond the core set.

use super::ApplyCtx;
use crate::computed::*;
use crate::values::{self, ColorValue};
use std::rc::Rc;
use rabbithole_css::Token;

/// Family names (as written, generic keywords excluded) from a
/// comma-separated `font-family` component list.
/// Is the family list exactly the generic `monospace`?
pub fn monospace_only(comps: &[&[Token]]) -> bool {
    let fams = values::split_commas(comps);
    fams.len() == 1 && matches!(fams[0].as_slice(), [[Token::Ident(s)]] if s.eq_ignore_ascii_case("monospace"))
}

/// A parsed `line-clamp` value (CSS Overflow 4 §4.1): `none | [ <integer
/// [1,∞]> || auto || <'block-ellipsis'> ] -webkit-legacy?`.
#[derive(Default)]
pub struct LineClamp {
    pub none: bool,
    pub count: Option<u32>,
    pub auto: bool,
    /// The written block ellipsis: `Some(None)` is `no-ellipsis`.
    pub ellipsis: Option<Option<Rc<str>>>,
    pub legacy: bool,
}

/// `no-ellipsis | ellipsis | <string>`. The empty string is `no-ellipsis`.
pub fn block_ellipsis_value(c: &[Token]) -> Option<Option<Rc<str>>> {
    if let [Token::String(s)] = c {
        return Some(if s.is_empty() { None } else { Some(Rc::from(s.as_str())) });
    }
    match values::ident(c)?.as_str() {
        "no-ellipsis" => Some(None),
        "ellipsis" => Some(Some(default_block_ellipsis())),
        _ => None,
    }
}

pub fn line_clamp_value(comps: &[&[Token]]) -> Option<LineClamp> {
    let mut v = LineClamp::default();
    if let [c] = comps {
        if values::is_ident(c, "none") {
            v.none = true;
            return Some(v);
        }
    }
    let mut rest = comps;
    if let [head @ .., last] = comps {
        if values::is_ident(last, "-webkit-legacy") {
            v.legacy = true;
            rest = head;
        }
    }
    for c in rest {
        if let Some(n) = values::integer_at_least(c, 1.0) {
            if v.count.replace(n as u32).is_some() {
                return None;
            }
        } else if values::is_ident(c, "auto") {
            if std::mem::replace(&mut v.auto, true) {
                return None;
            }
        } else if v.ellipsis.replace(block_ellipsis_value(c)?).is_some() {
            return None;
        }
    }
    // (A block ellipsis alone clamps by height, like `auto`.)
    (v.count.is_some() || v.auto || v.ellipsis.is_some()).then_some(v)
}

/// `max-lines: auto | <integer [1,∞]> && auto?`, as (count, auto).
pub fn max_lines_value(comps: &[&[Token]]) -> Option<(Option<u32>, bool)> {
    let auto = |c: &[Token]| values::is_ident(c, "auto");
    let count = |c: &[Token]| values::integer_at_least(c, 1.0).map(|n| n as u32);
    match comps {
        [a] if auto(a) => Some((None, true)),
        [a] => Some((Some(count(a)?), false)),
        [a, b] if auto(b) => Some((Some(count(a)?), true)),
        [a, b] if auto(a) => Some((Some(count(b)?), true)),
        _ => None,
    }
}

/// `continue: normal | discard | collapse | -webkit-legacy`.
pub fn continue_value(comps: &[&[Token]]) -> Option<Continuation> {
    let [c] = comps else { return None };
    Some(match values::ident(c)?.as_str() {
        "normal" => Continuation::Normal,
        "discard" => Continuation::Discard,
        "collapse" => Continuation::Collapse,
        "-webkit-legacy" => Continuation::Legacy,
        _ => return None,
    })
}

/// Whether the value parses, for the line clamping longhands.
pub fn clamp_valid(name: &str, value: &[Token]) -> Option<bool> {
    let comps = || values::components(value);
    Some(match name {
        "line-clamp" => line_clamp_value(&comps()).is_some(),
        "max-lines" => max_lines_value(&comps()).is_some(),
        "continue" => continue_value(&comps()).is_some(),
        "block-ellipsis" => matches!(comps().as_slice(), [c] if block_ellipsis_value(c).is_some()),
        _ => return None,
    })
}

fn apply_clamp(name: &str, comps: &[&[Token]], style: &mut ComputedStyle) {
    match name {
        "-webkit-line-clamp" => {
            if matches!(comps, [c] if values::is_ident(c, "none")) {
                (style.max_lines, style.max_lines_auto, style.continuation) = (None, false, Continuation::Normal);
            } else if let Some(n) = comps.first().and_then(|c| values::integer_at_least(c, 1.0)).filter(|_| comps.len() == 1) {
                (style.max_lines, style.max_lines_auto, style.continuation) = (Some(n as u32), false, Continuation::Legacy);
                style.block_ellipsis = Some(default_block_ellipsis());
            }
        }
        "line-clamp" => {
            let Some(v) = line_clamp_value(comps) else { return };
            style.max_lines = v.count;
            // (`<integer> auto` counts lines: `auto` names the ellipsis.)
            style.max_lines_auto = v.count.is_none() && v.auto;
            style.continuation = if v.none {
                Continuation::Normal
            } else if v.legacy {
                Continuation::Legacy
            } else {
                Continuation::Collapse
            };
            // (A block ellipsis alone has no clamp.)
            style.block_ellipsis = v.ellipsis.unwrap_or_else(|| Some(default_block_ellipsis()));
        }
        "max-lines" => {
            if let Some((count, auto)) = max_lines_value(comps) {
                (style.max_lines, style.max_lines_auto) = (count, auto);
            }
        }
        "continue" => {
            if let Some(v) = continue_value(comps) {
                style.continuation = v;
            }
        }
        _ => {
            if let Some(v) = matches!(comps, [_]).then(|| block_ellipsis_value(comps[0])).flatten() {
                style.block_ellipsis = v;
            }
        }
    }
}

/// Does the comma-separated list match `<family-name>#`? Each entry is a
/// single string or a sequence of identifiers; anything else (functions,
/// blocks, numbers, delimiters, empty entries) invalidates the declaration.
pub fn valid_family_list(comps: &[&[Token]]) -> bool {
    values::split_commas(comps).iter().all(|fam| {
        match fam.as_slice() {
            [] => false,
            [[Token::String(_)]] => true,
            parts => parts.iter().all(|c| matches!(c, [Token::Ident(_)])),
        }
    })
}

pub fn family_names(comps: &[&[Token]]) -> Vec<String> {
    family_names_with(comps, false)
}

/// Store the family list of `comps` in `style`: the selection list and,
/// when the list names a generic family, the complete list.
pub fn set_family_list(style: &mut ComputedStyle, comps: &[&[Token]]) {
    style.font_family_list = family_names_with(comps, false);
    let full = family_names_with(comps, true);
    let generics = (full.len() != style.font_family_list.len()).then(|| std::rc::Rc::<[String]>::from(full));
    if generics.is_some() || style.rare.as_ref().is_some_and(|r| r.font_generics().is_some()) {
        style.rare_mut().set_more(|m| m.font_generics = generics);
    }
}

/// System fonts that lists often name after their generic family: the
/// fallback for single characters finds them without being told.
const SYSTEM_SYMBOLS: [&str; 7] = ["apple color emoji", "segoe ui emoji", "segoe ui symbol", "noto color emoji", "twemoji mozilla", "android emoji", "emojisymbols"];

fn family_names_with(comps: &[&[Token]], keep_generics: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut after_generic = false;
    for fam in values::split_commas(comps) {
        let mut name = String::new();
        let quoted = matches!(fam.as_slice(), [[Token::String(_)]]);
        for c in fam {
            match c {
                [Token::Ident(s)] | [Token::String(s)] => {
                    if !name.is_empty() {
                        name.push(' ');
                    }
                    name.push_str(s);
                }
                _ => {}
            }
        }
        let n = name.trim().to_string();
        if n.is_empty() {
            continue;
        }
        let lower = n.to_ascii_lowercase();
        // (A generic family always has a font: a name after it only serves
        // the characters that font lacks, and only a web font does.)
        if after_generic {
            if (quoted || !generic_keyword(&lower)) && !SYSTEM_SYMBOLS.contains(&lower.as_str()) {
                out.push(format!("{}{n}", rabbithole_gfx::AFTER_GENERIC));
            }
            continue;
        }
        // A quoted generic keyword is a family name, not the generic
        // family: it keeps its quotes so selection does not interpret it.
        if quoted && generic_keyword(&lower) {
            out.push(format!("\"{n}\""));
            continue;
        }
        if !keep_generics && !quoted && selected_generic(&lower).is_some() {
            after_generic = true;
            continue;
        }
        if keep_generics && !quoted && generic_keyword(&lower) {
            out.push(lower);
            continue;
        }
        // (A quoted `"inherit"` is a family name.)
        if !quoted && matches!(
            lower.as_str(),
            "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy" | "system-ui" | "ui-serif" | "ui-sans-serif"
                | "ui-monospace" | "ui-rounded" | "emoji" | "math" | "fangsong" | "inherit" | "initial" | "unset"
        ) {
            continue;
        }
        out.push(n);
    }
    out
}

/// The font a generic keyword selects by itself. (The others, such as
/// `emoji` and `math`, are skipped.)
pub(crate) fn selected_generic(lower: &str) -> Option<rabbithole_gfx::Family> {
    use rabbithole_gfx::Family;
    Some(match lower {
        "serif" | "ui-serif" => Family::Serif,
        "monospace" | "ui-monospace" => Family::Mono,
        "system-ui" | "ui-sans-serif" => Family::System,
        "sans-serif" | "cursive" | "fantasy" | "ui-rounded" => Family::Sans,
        _ => return None,
    })
}

fn generic_keyword(lower: &str) -> bool {
    matches!(
        lower,
        "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy" | "system-ui" | "ui-serif" | "ui-sans-serif" | "ui-monospace"
            | "ui-rounded" | "emoji" | "math" | "fangsong"
    ) || lower.starts_with("generic(")
}

fn decoration_style(kw: &str) -> Option<TextDecorationStyle> {
    Some(match kw {
        "solid" => TextDecorationStyle::Solid,
        "double" => TextDecorationStyle::Double,
        "dotted" => TextDecorationStyle::Dotted,
        "dashed" => TextDecorationStyle::Dashed,
        "wavy" => TextDecorationStyle::Wavy,
        _ => return None,
    })
}

fn emphasis_keyword(k: &str) -> bool {
    matches!(k, "none" | "filled" | "open" | "dot" | "circle" | "double-circle" | "triangle" | "sesame")
}

/// `text-emphasis-style`: none | [filled | open] || [dot | circle |
/// double-circle | triangle | sesame] | <string>.
fn emphasis_style(comps: &[&[Token]]) -> Option<EmphasisStyle> {
    if let [[Token::String(s)]] = comps {
        return Some(EmphasisStyle::Custom(s.to_string()));
    }
    let (mut open, mut shape): (Option<bool>, Option<u8>) = (None, None);
    for c in comps {
        match values::ident(c).as_deref() {
            Some("none") if comps.len() == 1 => return Some(EmphasisStyle::None),
            Some("filled") if open.is_none() => open = Some(false),
            Some("open") if open.is_none() => open = Some(true),
            Some(k) if shape.is_none() => {
                shape = Some(match k {
                    "dot" => 1,
                    "circle" => 2,
                    "double-circle" => 3,
                    "triangle" => 4,
                    "sesame" => 5,
                    _ => return None,
                })
            }
            _ => return None,
        }
    }
    if open.is_none() && shape.is_none() {
        return None;
    }
    Some(EmphasisStyle::Shape { open: open.unwrap_or(false), shape: shape.unwrap_or(0) })
}

pub(crate) fn combine_digits(c: &[Token]) -> Option<u8> {
    // A calculation must be of integers and come out at 2, 3 or 4.
    if let [Token::Function(_), ..] = c {
        if c.iter().any(|t| matches!(t, Token::Number(_, rabbithole_css::NumberType::Number))) {
            return None;
        }
        let n = values::number(c)?;
        return (n == 2.0 || n == 3.0 || n == 4.0).then(|| n as u8);
    }
    let n = values::integer_at_least(c, 2.0)?;
    (n <= 4.0).then(|| n as u8)
}

/// The shorthand accepts one of each component in either order. Retain
/// the component tokens for CSSOM, which must keep relative units.
#[derive(Default)]
pub struct TextStrokeParts<'a> {
    pub width: Option<(&'a [Token], f32)>,
    pub color: Option<(&'a [Token], ColorValue)>,
}

pub fn text_stroke_parts<'a>(name: &str, parts: &[&'a [Token]], ctx: &values::LengthContext) -> Option<TextStrokeParts<'a>> {
    if parts.is_empty() || parts.len() > 2 { return None; }
    let mut out = TextStrokeParts::default();
    for &c in parts {
        if let Some(color) = values::parse_color_component(c) {
            if name == "-webkit-text-stroke-width" || out.color.is_some() { return None; }
            out.color = Some((c, color));
        } else {
            if name == "-webkit-text-stroke-color" || out.width.is_some() { return None; }
            // Keyword widths scale with font size, unlike border widths.
            let px = match values::ident(c).as_deref() {
                Some("thin") => ctx.font_size / 48.0,
                Some("medium") => ctx.font_size / 16.0,
                Some("thick") => ctx.font_size * 5.0 / 48.0,
                Some(_) => return None,
                None => {
                    if values::negative_literal(c) || c.iter().any(|t| matches!(t, Token::Percentage(_))) {
                        return None;
                    }
                    let Length::Px(px) = values::parse_length(c)?.resolve(ctx) else { return None };
                    px.max(0.0)
                }
            };
            out.width = Some((c, px / ctx.zoom));
        }
    }
    Some(out)
}

pub fn apply(name: &str, comps: &[&[Token]], value: &[Token], style: &mut ComputedStyle, parent: &ComputedStyle, ctx: &ApplyCtx) -> bool {
    let name = match name {
        "word-wrap" => "overflow-wrap",
        "-webkit-text-decoration" => "text-decoration",
        "-webkit-text-decoration-color" => "text-decoration-color",
        "-webkit-text-decoration-style" => "text-decoration-style",
        "-webkit-text-decoration-line" => "text-decoration-line",
        "-webkit-font-smoothing" | "-moz-osx-font-smoothing" => "font-smoothing",
        "-webkit-text-size-adjust" | "-ms-text-size-adjust" | "-moz-text-size-adjust" => "text-size-adjust",
        "-webkit-hyphens" | "-ms-hyphens" => "hyphens",
        "-webkit-font-feature-settings" => "font-feature-settings",
        "-webkit-text-emphasis" => "text-emphasis",
        "-webkit-text-emphasis-style" => "text-emphasis-style",
        "-webkit-text-emphasis-color" => "text-emphasis-color",
        "-webkit-text-emphasis-position" => "text-emphasis-position",
        "-webkit-ruby-position" => "ruby-position",
        n => n,
    };
    let c0 = comps[0];
    match name {
        "text-overflow" => {
            if let Some(kw) = values::ident(c0) {
                style.text_overflow = match kw.as_str() {
                    "clip" => TextOverflow::Clip,
                    "ellipsis" => TextOverflow::Ellipsis,
                    _ => return true,
                };
            } else if let [Token::String(s)] = c0 {
                style.text_overflow = TextOverflow::String(s.to_string());
            }
        }
        "word-break" => {
            if let Some(kw) = values::ident(c0) {
                style.word_break = match kw.as_str() {
                    "normal" => WordBreak::Normal,
                    "break-all" => WordBreak::BreakAll,
                    "keep-all" => WordBreak::KeepAll,
                    "auto-phrase" => WordBreak::AutoPhrase,
                    "break-word" => WordBreak::BreakWord,
                    "manual" => WordBreak::Manual,
                    _ => return true,
                };
            }
        }
        "overflow-wrap" => {
            if let Some(kw) = values::ident(c0) {
                style.overflow_wrap = match kw.as_str() {
                    "normal" => OverflowWrap::Normal,
                    "anywhere" => OverflowWrap::Anywhere,
                    "break-word" => OverflowWrap::BreakWord,
                    _ => return true,
                };
            }
        }
        "text-decoration" => {
            // lines || style || color || thickness
            let mut dec = TextDecoration::default();
            let mut any_line = false;
            let mut dstyle = None;
            let mut dcolor: Option<Option<rabbithole_gfx::Color>> = None;
            let mut thickness: Option<Option<f32>> = None;
            let mut thickness_pct: Option<f32> = None;
            let mut from_font = false;
            for c in comps {
                if let Some(kw) = values::ident(c) {
                    match kw.as_str() {
                        "underline" => {
                            dec.underline = true;
                            any_line = true;
                        }
                        "overline" => {
                            dec.overline = true;
                            any_line = true;
                        }
                        "line-through" => {
                            dec.line_through = true;
                            any_line = true;
                        }
                        "none" => any_line = true,
                        "blink" => {
                            dec.blink = true;
                            any_line = true;
                        }
                        "auto" => thickness = Some(None),
                        "from-font" => {
                            thickness = Some(None);
                            from_font = true;
                        }
                        "currentcolor" => dcolor = Some(None),
                        k => {
                            if let Some(s) = decoration_style(k) {
                                dstyle = Some(s);
                            } else if let Some(ColorValue::Color(col)) = values::parse_color_component(c) {
                                dcolor = Some(Some(col));
                            } else {
                                return true;
                            }
                        }
                    }
                } else if let Some(ColorValue::Color(col)) = values::parse_color_component(c) {
                    dcolor = Some(Some(col));
                } else if let Some(t) = super::px(c, ctx) {
                    thickness = Some(Some(t));
                } else if let [Token::Percentage(p)] = c {
                    thickness = Some(Some(style.font_size * p / 100.0));
                    thickness_pct = Some(*p);
                } else {
                    return true;
                }
            }
            if any_line || dstyle.is_some() || dcolor.is_some() || thickness.is_some() {
                style.text_decoration = dec;
                style.text_decoration_style = dstyle.unwrap_or(TextDecorationStyle::Solid);
                style.text_decoration_color = dcolor.unwrap_or(None);
                style.text_decoration_thickness = thickness.unwrap_or(None);
                style.text_decoration_thickness_from_font = from_font;
                style.text_decoration_thickness_pct = thickness_pct;
            }
        }
        "text-decoration-line" => {
            let mut dec = TextDecoration::default();
            for c in comps {
                match values::ident(c).as_deref() {
                    Some("underline") => dec.underline = true,
                    Some("overline") => dec.overline = true,
                    Some("line-through") => dec.line_through = true,
                    Some("none") => {}
                    Some("blink") => dec.blink = true,
                    Some("spelling-error") => dec.error = 1,
                    Some("grammar-error") => dec.error = 2,
                    _ => return true,
                }
            }
            style.text_decoration = dec;
        }
        "text-decoration-color" => {
            if values::is_ident(c0, "currentcolor") {
                style.text_decoration_color = None;
            } else if let Some(ColorValue::Color(col)) = values::parse_color_component(c0) {
                style.text_decoration_color = Some(col);
            }
        }
        "text-decoration-style" => {
            if let Some(s) = values::ident(c0).and_then(|k| decoration_style(&k)) {
                style.text_decoration_style = s;
            }
        }
        "text-decoration-thickness" => {
            if matches!(values::ident(c0).as_deref(), Some("auto" | "from-font")) {
                style.text_decoration_thickness = None;
                style.text_decoration_thickness_from_font = values::is_ident(c0, "from-font");
                style.text_decoration_thickness_pct = None;
            } else if let Some(t) = super::px(c0, ctx) {
                style.text_decoration_thickness = Some(t);
                style.text_decoration_thickness_from_font = false;
                style.text_decoration_thickness_pct = None;
            } else if let [Token::Percentage(p)] = c0 {
                style.text_decoration_thickness = Some(style.font_size * p / 100.0);
                style.text_decoration_thickness_from_font = false;
                style.text_decoration_thickness_pct = Some(*p);
            } else if let Some(l) = super::len_no_auto(c0, ctx) {
                style.text_decoration_thickness = Some(l.resolve_or_zero(style.font_size));
                style.text_decoration_thickness_from_font = false;
                // (A calculation of percentages only stays a percentage.)
                style.text_decoration_thickness_pct = match l {
                    Length::Percent(p) => Some(p),
                    Length::Calc(v, p) if v == 0.0 => Some(p),
                    _ => None,
                };
            }
        }
        "text-underline-offset" => {
            if values::is_ident(c0, "auto") {
                style.text_underline_offset = UnderlineOffset::Auto;
            } else if let Some(t) = super::px(c0, ctx) {
                style.text_underline_offset = UnderlineOffset::Px(t);
            } else if let [Token::Percentage(p)] = c0 {
                style.text_underline_offset = UnderlineOffset::Percent(*p);
            } else if let Some(l) = super::len_no_auto(c0, ctx) {
                // calc() mixing lengths and percentages: resolve against
                // this element's font size.
                style.text_underline_offset = match l {
                    // (`calc(70% + 0em)` is `70%`.)
                    Length::Percent(p) | Length::Calc(_, p) if !matches!(l, Length::Calc(v, _) if v != 0.0) => UnderlineOffset::Percent(p),
                    l => UnderlineOffset::Px(l.resolve_or_zero(style.font_size)),
                };
            }
        }
        "text-underline-position" => {
            let mut pos = UnderlinePosition::default();
            for c in comps {
                match values::ident(c).as_deref() {
                    Some("auto") if comps.len() == 1 => {}
                    Some("from-font") if !pos.under => pos.from_font = true,
                    Some("under") if !pos.from_font && !pos.under => pos.under = true,
                    Some("left") if !pos.left && !pos.right => pos.left = true,
                    Some("right") if !pos.left && !pos.right => pos.right = true,
                    _ => return true,
                }
            }
            style.text_underline_position = pos;
        }
        "text-decoration-inset" => {
            style.text_decoration_inset_auto = false;
            if values::is_ident(c0, "auto") && comps.len() == 1 {
                // A UA-chosen trim at each end.
                let t = Length::Px(style.font_size / 8.0);
                style.text_decoration_inset = (t, t);
                style.text_decoration_inset_auto = true;
            } else if comps.len() <= 2 {
                let Some(a) = super::len_no_auto(c0, ctx) else { return true };
                let b = match comps.get(1) {
                    Some(c) => match super::len_no_auto(c, ctx) {
                        Some(b) => b,
                        None => return true,
                    },
                    None => a,
                };
                style.text_decoration_inset = (a, b);
            }
        }
        "writing-mode" | "-webkit-writing-mode" => {
            if let Some(kw) = values::ident(c0) {
                style.writing_mode = match kw.as_str() {
                    "horizontal-tb" | "lr" | "lr-tb" | "rl" | "rl-tb" => WritingMode::HorizontalTb,
                    "vertical-rl" | "sideways-rl" | "tb" | "tb-rl" => WritingMode::VerticalRl,
                    "vertical-lr" | "tb-lr" => WritingMode::VerticalLr,
                    "sideways-lr" => WritingMode::SidewaysLr,
                    _ => return true,
                };
                style.writing_sideways = matches!(kw.as_str(), "sideways-rl" | "sideways-lr");
            }
        }
        "unicode-bidi" => {
            if let Some(kw) = values::ident(c0) {
                style.unicode_bidi = match kw.as_str() {
                    "normal" => UnicodeBidi::Normal,
                    "embed" => UnicodeBidi::Embed,
                    "isolate" | "-webkit-isolate" => UnicodeBidi::Isolate,
                    "bidi-override" => UnicodeBidi::BidiOverride,
                    "isolate-override" | "-webkit-isolate-override" => UnicodeBidi::IsolateOverride,
                    "plaintext" | "-webkit-plaintext" => UnicodeBidi::Plaintext,
                    _ => return true,
                };
            }
        }
        "direction" => {
            if let Some(kw) = values::ident(c0) {
                style.direction = match kw.as_str() {
                    "ltr" => Direction::Ltr,
                    "rtl" => Direction::Rtl,
                    _ => return true,
                };
            }
        }
        "tab-size" => {
            // (A negative literal is invalid; a calculation that comes out
            // negative clamps to zero, CSS Values 4 §10.8.)
            let calculation = matches!(c0.first(), Some(Token::Function(_)));
            if let Some(n) = values::number(c0) {
                if n >= 0.0 || calculation {
                    style.tab_size = n.max(0.0);
                    style.tab_size_length = false;
                }
            } else if let Some(px) = super::px(c0, ctx) {
                if px >= 0.0 || calculation {
                    style.tab_size = px.max(0.0);
                    style.tab_size_length = true;
                }
            }
        }
        "-webkit-line-clamp" | "line-clamp" | "max-lines" | "continue" | "block-ellipsis" => apply_clamp(name, comps, style),
        "font-family" => {
            if !valid_family_list(comps) {
                return true;
            }
            style.font_monospace_only = monospace_only(comps);
            set_family_list(style, comps);
            if let Some(f) = crate::cascade::family_of(comps) {
                style.font_family = f;
            }
        }
        "font-variant" | "font-variant-caps" => {
            let kws: Vec<String> = comps.iter().filter_map(|c| values::ident(c)).collect();
            if kws.iter().any(|k| k == "small-caps" || k == "all-small-caps") {
                style.font_variant_small_caps = true;
            } else if kws.iter().any(|k| k == "normal" || k == "none") {
                style.font_variant_small_caps = false;
            }
            if name == "font-variant" {
                apply_font_variant(comps, style);
            }
            // The OpenType caps features (used when the font has them).
            let caps: Vec<rabbithole_gfx::FontFeature> = kws
                .iter()
                .flat_map(|k| -> Vec<rabbithole_gfx::FontFeature> {
                    match k.as_str() {
                        "small-caps" => vec![(*b"smcp", 1)],
                        "all-small-caps" => vec![(*b"c2sc", 1), (*b"smcp", 1)],
                        "petite-caps" => vec![(*b"pcap", 1)],
                        "all-petite-caps" => vec![(*b"c2pc", 1), (*b"pcap", 1)],
                        "unicase" => vec![(*b"unic", 1)],
                        "titling-caps" => vec![(*b"titl", 1)],
                        _ => Vec::new(),
                    }
                })
                .collect();
            if name == "font-variant-caps" || !caps.is_empty() || kws.iter().any(|k| k == "normal" || k == "none") {
                let mut f = style.font_features.as_deref().cloned().unwrap_or_default();
                f.caps = caps;
                style.font_features = if f == FontFeatureProps::default() { None } else { Some(Rc::new(f)) };
            }
        }
        // none | [ex-height | cap-height | ch-width | ic-width | ic-height]?
        // [from-font | <number [0,∞]>]
        "-webkit-text-stroke" | "-webkit-text-stroke-width" | "-webkit-text-stroke-color" => {
            if let Some(parts) = text_stroke_parts(name, comps, ctx) {
                let mut stroke = style.text_stroke();
                if name != "-webkit-text-stroke-color" {
                    stroke.width = parts.width.map_or(0.0, |(_, px)| px);
                }
                if name != "-webkit-text-stroke-width" {
                    stroke.color = match parts.color {
                        Some((_, ColorValue::Color(c))) => Some(c),
                        _ => None,
                    };
                }
                style.set_text_stroke(stroke);
            }
        }
        "-webkit-text-fill-color" => {
            match values::parse_color_component(c0) {
                Some(ColorValue::Color(col)) => style.text_fill_color = Some(col),
                Some(ColorValue::CurrentColor) => style.text_fill_color = None,
                None => {}
            }
        }
        "font-size-adjust" => {
            if comps.len() == 1 && values::is_ident(c0, "none") {
                style.font_size_adjust = None;
                return true;
            }
            let mut metric = None;
            let mut value: Option<Option<f32>> = None;
            for c in comps {
                if let Some(k) = values::ident(c) {
                    let m = match k.as_str() {
                        "ex-height" => FontSizeAdjust::ExHeight,
                        "cap-height" => FontSizeAdjust::CapHeight,
                        "ch-width" => FontSizeAdjust::ChWidth,
                        "ic-width" => FontSizeAdjust::IcWidth,
                        "ic-height" => FontSizeAdjust::IcHeight,
                        "from-font" if value.is_none() => {
                            value = Some(None);
                            continue;
                        }
                        _ => return true,
                    };
                    if metric.is_some() || value.is_some() {
                        return true;
                    }
                    metric = Some(m);
                } else if let Some(n) = values::number(c).filter(|_| !values::negative_literal(c)).map(|n| n.max(0.0)) {
                    if value.is_some() {
                        return true;
                    }
                    // (A negative calculation clamps; a literal is invalid.)
                    value = Some(Some(n.max(0.0)));
                } else {
                    return true;
                }
            }
            let Some(value) = value else { return true };
            style.font_size_adjust = Some((metric.unwrap_or(FontSizeAdjust::ExHeight), value));
        }
        "font-feature-settings" | "font-kerning" | "font-variant-ligatures" | "font-variant-position" | "font-variant-numeric"
        | "font-variant-east-asian" | "font-variant-alternates" | "font-language-override" => {
            let mut f = style.font_features.as_deref().cloned().unwrap_or_default();
            let ok = match name {
                "font-language-override" => match c0 {
                    _ if comps.len() == 1 && values::is_ident(c0, "normal") => {
                        f.language = None;
                        true
                    }
                    [Token::String(t)] if comps.len() == 1 && (1..=4).contains(&t.len()) && t.is_ascii() => {
                        let mut tag = [b' '; 4];
                        tag[..t.len()].copy_from_slice(t.as_bytes());
                        f.language = Some(tag);
                        true
                    }
                    _ => false,
                },
                "font-feature-settings" => parse_feature_settings(comps).map(|v| f.settings = v).is_some(),
                "font-kerning" => match values::ident(c0).as_deref() {
                    Some("auto") if comps.len() == 1 => {
                        f.kerning = None;
                        true
                    }
                    Some(k @ ("normal" | "none")) if comps.len() == 1 => {
                        f.kerning = Some(k == "normal");
                        true
                    }
                    _ => false,
                },
                "font-variant-alternates" => match parse_alternates(comps) {
                    Some((fixed, named)) => {
                        f.alternates = fixed;
                        f.alternates_named = named;
                        f.alternates_resolved.clear();
                        true
                    }
                    None => false,
                },
                _ => {
                    let kws: Option<Vec<String>> = comps.iter().map(|c| values::ident(c)).collect();
                    match kws.and_then(|k| variant_features(name, &k)) {
                        Some(v) => {
                            match name {
                                "font-variant-ligatures" => f.ligatures = v,
                                "font-variant-position" => f.position = v,
                                "font-variant-numeric" => f.numeric = v,
                                "font-variant-east-asian" => f.east_asian = v,
                                _ => f.alternates = v,
                            }
                            true
                        }
                        None => false,
                    }
                }
            };
            if ok {
                style.font_features = if f == FontFeatureProps::default() { None } else { Some(Rc::new(f)) };
            }
        }
        "font-variation-settings" => {
            if values::is_ident(c0, "normal") && comps.len() == 1 {
                style.font_variation_settings.clear();
                return true;
            }
            let mut out = Vec::new();
            for part in values::split_commas(comps) {
                let [s, v] = part.as_slice() else { return true };
                let [Token::String(tag)] = *s else { return true };
                if tag.len() != 4 || !tag.is_ascii() {
                    return true;
                }
                let Some(n) = values::number(v) else { return true };
                let b = tag.as_bytes();
                out.push(([b[0], b[1], b[2], b[3]], n));
            }
            style.font_variation_settings = out;
        }
        "text-emphasis-style" => match emphasis_style(comps) {
            Some(s) => style.text_emphasis_style = s,
            None => return true,
        },
        "text-emphasis-color" => {
            if values::is_ident(c0, "currentcolor") {
                style.text_emphasis_color = None;
            } else if let Some(ColorValue::Color(col)) = values::parse_color_component(c0) {
                style.text_emphasis_color = Some(col);
            }
        }
        "text-emphasis" => {
            // style || color
            let mut color: Option<Option<rabbithole_gfx::Color>> = None;
            let mut rest: Vec<&[Token]> = Vec::new();
            for c in comps {
                if values::is_ident(c, "currentcolor") {
                    color = Some(None);
                } else if let (None, Some(ColorValue::Color(col))) = (values::ident(c).filter(|k| emphasis_keyword(k)), values::parse_color_component(c)) {
                    color = Some(Some(col));
                } else {
                    rest.push(c);
                }
            }
            let st = if rest.is_empty() { Some(EmphasisStyle::None) } else { emphasis_style(&rest) };
            match st {
                Some(s) => {
                    style.text_emphasis_style = s;
                    style.text_emphasis_color = color.unwrap_or(None);
                }
                None => return true,
            }
        }
        "text-emphasis-position" => {
            let (mut over, mut side, mut auto) = (None, None, false);
            for c in comps {
                match values::ident(c).as_deref() {
                    Some("over") if over.is_none() => over = Some(true),
                    Some("under") if over.is_none() => over = Some(false),
                    Some("right") if side.is_none() => side = Some(true),
                    Some("left") if side.is_none() => side = Some(false),
                    Some("auto") if comps.len() == 1 => {
                        over = Some(true);
                        side = Some(true);
                        auto = true;
                    }
                    _ => return true,
                }
            }
            let Some(o) = over else { return true };
            style.text_emphasis_auto = auto;
            style.text_emphasis_over = o;
            style.text_emphasis_right = side.unwrap_or(true);
        }
        "wrap-inside" => match values::ident(c0).as_deref() {
            Some("auto") => style.wrap_inside_avoid = false,
            Some("avoid") => style.wrap_inside_avoid = true,
            _ => return true,
        },
        "text-autospace" => {
            if matches!(super::keyword_props::specified_checked(name, comps), Some(Some(_))) {
                super::keyword_props::apply(name, comps, style, &|_| None);
                style.text_autospace = super::keyword_props::autospace_on(style);
            }
        }
        "text-wrap-style" => match values::ident(c0).as_deref() {
            Some("auto") => style.text_wrap_style = 0,
            Some("balance") => style.text_wrap_style = 1,
            Some("stable") => style.text_wrap_style = 2,
            Some("pretty") => style.text_wrap_style = 3,
            _ => return true,
        },
        "font-synthesis" => {
            let kws: Vec<String> = comps.iter().filter_map(|c| values::ident(c)).collect();
            style.font_synthesis_style = kws.iter().any(|k| k == "style");
            style.font_synthesis_small_caps = kws.iter().any(|k| k == "small-caps");
            let (weight, position) = (kws.iter().any(|k| k == "weight"), kws.iter().any(|k| k == "position"));
            if style.rare.is_some() || !weight || !position {
                let r = style.rare_mut();
                (r.font_synthesis_weight, r.font_synthesis_position) = (weight, position);
            }
        }
        "font-synthesis-small-caps" => match comps {
            [c] => match values::ident(c).as_deref() {
                Some("auto") => style.font_synthesis_small_caps = true,
                Some("none") => style.font_synthesis_small_caps = false,
                _ => return true,
            },
            _ => return true,
        },
        // Bold is never synthesized: `auto` and `none` both render as
        // `none` does.
        "font-synthesis-weight" | "font-synthesis-position" => match comps {
            [c] => match values::ident(c).as_deref() {
                Some(k @ ("auto" | "none")) => {
                    let auto = k == "auto";
                    if style.rare.is_some() || !auto {
                        let r = style.rare_mut();
                        if name == "font-synthesis-weight" { r.font_synthesis_weight = auto } else { r.font_synthesis_position = auto }
                    }
                }
                _ => return true,
            },
            _ => return true,
        },
        "font-synthesis-style" => match comps {
            [c] => match values::ident(c).as_deref() {
                Some("auto") => style.font_synthesis_style = true,
                Some("none") => style.font_synthesis_style = false,
                _ => return true,
            },
            _ => return true,
        },
        "line-break" | "-webkit-line-break" => {
            style.line_break = match values::ident(c0).as_deref() {
                Some("auto") => 0,
                Some("loose") => 1,
                Some("strict") => 2,
                Some("anywhere") => 3,
                // (Breaks like `auto`; only the computed value differs.)
                Some("normal") => 4,
                _ => return true,
            }
        }
        "ruby-position" => {
            // (`alternate` may come with either side, in either order.)
            let has = |k: &str| comps.iter().any(|c| values::is_ident(c, k));
            if has("under") {
                style.ruby_under = true;
            } else if has("over") || has("alternate") || has("inter-character") {
                style.ruby_under = false;
            }
        }
        "white-space-collapse" => {
            if let Some(kw) = values::ident(c0) {
                let collapse = match kw.as_str() {
                    "collapse" => 0,
                    "preserve" => 1,
                    "preserve-breaks" => 2,
                    "break-spaces" => 3,
                    // Kept as their own computed values, laid out as the nearest
                    // supported behaviour (see `WhiteSpace::from_parts`).
                    "discard" => 4,
                    "preserve-spaces" => 5,
                    _ => return true,
                };
                style.set_white_space_parts(Some(collapse), None);
            }
        }
        "hyphens" => {
            style.hyphens = match values::ident(c0).as_deref() {
                Some("none") => 0,
                Some("manual") => 1,
                Some("auto") => 2,
                _ => return true,
            };
        }
        "hyphenate-character" => match c0 {
            [Token::String(s)] => style.hyphenate_character = Some(std::rc::Rc::from(&**s)),
            _ if values::is_ident(c0, "auto") => style.hyphenate_character = None,
            _ => return true,
        },
        "text-decoration-skip-ink" => {
            style.text_decoration_skip_ink = match values::ident(c0).as_deref() {
                Some("auto") => 0,
                Some("none") => 1,
                Some("all") => 2,
                _ => return true,
            };
        }
        "-rh-lang" => {
            if let Some(n) = values::number(c0) {
                style.lang = n as u8;
            }
        }
        "text-justify" => {
            style.text_justify = match values::ident(c0).as_deref() {
                Some("auto") => 0,
                Some("none") => 1,
                Some("inter-word") => 2,
                Some("inter-character") | Some("distribute") => 3,
                _ => return true,
            };
        }
        "text-orientation" | "-webkit-text-orientation" => {
            style.text_orientation = match values::ident(c0).as_deref() {
                Some("mixed") => TextOrientation::Mixed,
                Some("upright") => TextOrientation::Upright,
                Some("sideways" | "sideways-right") => TextOrientation::Sideways,
                _ => return true,
            };
        }
        "text-combine-upright" | "-webkit-text-combine" => {
            let kws: Vec<String> = comps.iter().filter_map(|c| values::ident(c)).collect();
            style.text_combine_upright = match kws.first().map(String::as_str) {
                Some("none") if comps.len() == 1 => 0,
                Some("all" | "horizontal") if comps.len() == 1 => 1,
                Some("digits") => match comps.get(1) {
                    None => 3,
                    Some(c) => match combine_digits(c) {
                        Some(n) if comps.len() == 2 => n + 1,
                        _ => return true,
                    },
                },
                _ => return true,
            };
        }
        "font-stretch"
        | "font-smoothing" | "word-spacing-x"
        | "text-spacing"
        | "-webkit-tap-highlight-color" | "-webkit-touch-callout" => {}
        _ => return false,
    }
    let _ = (value, parent);
    true
}

/// `font-feature-settings: normal | [<string> [<integer> | on | off]?]#`.
pub(crate) fn parse_feature_settings(comps: &[&[Token]]) -> Option<Vec<rabbithole_gfx::FontFeature>> {
    if comps.len() == 1 && values::is_ident(comps[0], "normal") {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for item in values::split_commas(comps) {
        let (tag, value) = match item.as_slice() {
            [t] => (t, 1),
            [t, v] => (t, match v {
                _ if values::is_ident(v, "on") => 1,
                _ if values::is_ident(v, "off") => 0,
                _ => values::integer_at_least(v, 0.0)? as u32,
            }),
            _ => return None,
        };
        let [Token::String(s)] = tag else { return None };
        let b = s.as_bytes();
        if b.len() != 4 || !b.iter().all(|c| (0x20..=0x7e).contains(c)) {
            return None;
        }
        out.retain(|f: &rabbithole_gfx::FontFeature| f.0 != [b[0], b[1], b[2], b[3]]);
        out.push(([b[0], b[1], b[2], b[3]], value));
    }
    Some(out)
}

/// The OpenType features of a `font-variant-*` longhand's keywords (None:
/// invalid).
fn variant_features(name: &str, kws: &[String]) -> Option<Vec<rabbithole_gfx::FontFeature>> {
    if kws.len() == 1 && kws[0] == "normal" {
        return Some(Vec::new());
    }
    let mut out: Vec<rabbithole_gfx::FontFeature> = Vec::new();
    let mut groups: Vec<u8> = Vec::new();
    let mut add = |group: u8, feats: &[(&[u8; 4], u32)]| -> bool {
        if groups.contains(&group) {
            return false;
        }
        groups.push(group);
        out.extend(feats.iter().map(|(t, v)| (**t, *v)));
        true
    };
    for k in kws {
        let ok = match (name, k.as_str()) {
            ("font-variant-ligatures", "none") if kws.len() == 1 => add(0, &[(b"liga", 0), (b"clig", 0), (b"dlig", 0), (b"hlig", 0), (b"calt", 0)]),
            ("font-variant-ligatures", "common-ligatures") => add(1, &[(b"liga", 1), (b"clig", 1)]),
            ("font-variant-ligatures", "no-common-ligatures") => add(1, &[(b"liga", 0), (b"clig", 0)]),
            ("font-variant-ligatures", "discretionary-ligatures") => add(2, &[(b"dlig", 1)]),
            ("font-variant-ligatures", "no-discretionary-ligatures") => add(2, &[(b"dlig", 0)]),
            ("font-variant-ligatures", "historical-ligatures") => add(3, &[(b"hlig", 1)]),
            ("font-variant-ligatures", "no-historical-ligatures") => add(3, &[(b"hlig", 0)]),
            ("font-variant-ligatures", "contextual") => add(4, &[(b"calt", 1)]),
            ("font-variant-ligatures", "no-contextual") => add(4, &[(b"calt", 0)]),
            ("font-variant-position", "sub") if kws.len() == 1 => add(0, &[(b"subs", 1)]),
            ("font-variant-position", "super") if kws.len() == 1 => add(0, &[(b"sups", 1)]),
            ("font-variant-numeric", "lining-nums") => add(1, &[(b"lnum", 1)]),
            ("font-variant-numeric", "oldstyle-nums") => add(1, &[(b"onum", 1)]),
            ("font-variant-numeric", "proportional-nums") => add(2, &[(b"pnum", 1)]),
            ("font-variant-numeric", "tabular-nums") => add(2, &[(b"tnum", 1)]),
            ("font-variant-numeric", "diagonal-fractions") => add(3, &[(b"frac", 1)]),
            ("font-variant-numeric", "stacked-fractions") => add(3, &[(b"afrc", 1)]),
            ("font-variant-numeric", "ordinal") => add(4, &[(b"ordn", 1)]),
            ("font-variant-numeric", "slashed-zero") => add(5, &[(b"zero", 1)]),
            ("font-variant-east-asian", "jis78") => add(1, &[(b"jp78", 1)]),
            ("font-variant-east-asian", "jis83") => add(1, &[(b"jp83", 1)]),
            ("font-variant-east-asian", "jis90") => add(1, &[(b"jp90", 1)]),
            ("font-variant-east-asian", "jis04") => add(1, &[(b"jp04", 1)]),
            ("font-variant-east-asian", "simplified") => add(1, &[(b"smpl", 1)]),
            ("font-variant-east-asian", "traditional") => add(1, &[(b"trad", 1)]),
            ("font-variant-east-asian", "full-width") => add(2, &[(b"fwid", 1)]),
            ("font-variant-east-asian", "proportional-width") => add(2, &[(b"pwid", 1)]),
            ("font-variant-east-asian", "ruby") => add(3, &[(b"ruby", 1)]),
            ("font-variant-alternates", "historical-forms") => add(1, &[(b"hist", 1)]),
            _ => false,
        };
        if !ok {
            return None;
        }
    }
    Some(out)
}

/// The `font-variant` shorthand: resets and sets every longhand.
fn apply_font_variant(comps: &[&[Token]], style: &mut ComputedStyle) {
    let Some(kws) = comps.iter().map(|c| values::ident(c)).collect::<Option<Vec<String>>>() else { return };
    let mut f = FontFeatureProps { kerning: style.font_features.as_ref().and_then(|f| f.kerning), language: style.font_features.as_ref().and_then(|f| f.language), settings: style.font_features.as_ref().map(|f| f.settings.clone()).unwrap_or_default(), ..Default::default() };
    if !(kws.len() == 1 && kws[0] == "normal") {
        if kws.len() == 1 && kws[0] == "none" {
            f.ligatures = variant_features("font-variant-ligatures", &kws).unwrap_or_default();
        } else {
            for (longhand, slot) in [
                ("font-variant-ligatures", 0),
                ("font-variant-position", 1),
                ("font-variant-numeric", 2),
                ("font-variant-east-asian", 3),
                ("font-variant-alternates", 4),
            ] {
                let mine: Vec<String> = kws.iter().filter(|k| variant_features(longhand, std::slice::from_ref(k)).is_some() && k.as_str() != "normal").cloned().collect();
                if mine.is_empty() {
                    continue;
                }
                let Some(v) = variant_features(longhand, &mine) else { return };
                match slot {
                    0 => f.ligatures = v,
                    1 => f.position = v,
                    2 => f.numeric = v,
                    3 => f.east_asian = v,
                    _ => f.alternates = v,
                }
            }
        }
    }
    style.font_features = if f == FontFeatureProps::default() { None } else { Some(Rc::new(f)) };
}

/// `font-variant-alternates: normal | [ stylistic(<name>) || historical-forms
/// || styleset(<name>#) || character-variant(<name>#) || swash(<name>) ||
/// ornaments(<name>) || annotation(<name>) ]`.
fn parse_alternates(comps: &[&[Token]]) -> Option<(Vec<rabbithole_gfx::FontFeature>, Vec<(String, Vec<String>)>)> {
    let mut fixed = Vec::new();
    let mut named: Vec<(String, Vec<String>)> = Vec::new();
    if comps.len() == 1 && values::is_ident(comps[0], "normal") {
        return Some((fixed, named));
    }
    for c in comps {
        if values::is_ident(c, "historical-forms") {
            if !fixed.is_empty() {
                return None;
            }
            fixed.push((*b"hist", 1));
            continue;
        }
        let f = super::fn_name(c)?;
        if !matches!(f.as_str(), "stylistic" | "styleset" | "character-variant" | "swash" | "ornaments" | "annotation") || named.iter().any(|(k, _)| *k == f) {
            return None;
        }
        let mut names = Vec::new();
        for arg in super::fn_args(c) {
            match arg.as_slice() {
                [[Token::Ident(n)]] => names.push(n.clone()),
                _ => return None,
            }
        }
        let multi = matches!(f.as_str(), "styleset" | "character-variant");
        if names.is_empty() || (!multi && names.len() > 1) {
            return None;
        }
        named.push((f, names));
    }
    Some((fixed, named))
}

rabbithole_tls::thread_local! {
    /// The document's `@font-feature-values`: lower-cased family →
    /// (block kind, value name, numbers).
    static FEATURE_VALUES: std::cell::RefCell<Rc<std::collections::HashMap<String, Vec<(String, String, Vec<u32>)>>>> = std::cell::RefCell::new(Rc::new(std::collections::HashMap::new()));
}

/// Install the `@font-feature-values` of the document being styled.
pub fn set_feature_values(values: Rc<std::collections::HashMap<String, Vec<(String, String, Vec<u32>)>>>) {
    FEATURE_VALUES.with(|v| *v.borrow_mut() = values);
}

/// Resolve named alternates against the element's font families (the
/// first family defining the name wins).
pub(crate) fn resolve_alternates(style: &mut ComputedStyle) {
    let Some(f) = style.font_features.as_ref() else { return };
    if f.alternates_named.is_empty() && f.alternates_resolved.is_empty() {
        return;
    }
    let out = FEATURE_VALUES.with(|fv| {
        let fv = fv.borrow();
        let mut out: Vec<rabbithole_gfx::FontFeature> = Vec::new();
        for (kind, names) in &f.alternates_named {
            let block = match kind.as_str() {
                "character-variant" => "character-variant",
                k => k,
            };
            for name in names {
                let nums = style.font_family_list.iter().find_map(|fam| {
                    fv.get(&fam.to_ascii_lowercase())?.iter().rev().find(|(k, n, _)| k == block && n == name).map(|(_, _, v)| v.clone())
                });
                let Some(nums) = nums else { continue };
                let tag2 = |p: &[u8; 2], n: u32| -> Option<[u8; 4]> {
                    (1..=99).contains(&n).then(|| [p[0], p[1], b'0' + (n / 10) as u8, b'0' + (n % 10) as u8])
                };
                match kind.as_str() {
                    "stylistic" if nums.len() == 1 => out.push((*b"salt", nums[0])),
                    "styleset" => {
                        for n in nums.iter().filter(|n| **n <= 20) {
                            if let Some(t) = tag2(b"ss", *n) {
                                out.push((t, 1));
                            }
                        }
                    }
                    "character-variant" if nums.len() <= 2 => {
                        if let Some(t) = tag2(b"cv", nums[0]) {
                            out.push((t, nums.get(1).copied().unwrap_or(1)));
                        }
                    }
                    "swash" if nums.len() == 1 => {
                        out.push((*b"swsh", nums[0]));
                        out.push((*b"cswh", nums[0]));
                    }
                    "ornaments" if nums.len() == 1 => out.push((*b"ornm", nums[0])),
                    "annotation" if nums.len() == 1 => out.push((*b"nalt", nums[0])),
                    _ => {}
                }
            }
        }
        out
    });
    if out != f.alternates_resolved {
        let mut nf = (**f).clone();
        nf.alternates_resolved = out;
        style.font_features = Some(Rc::new(nf));
    }
}
