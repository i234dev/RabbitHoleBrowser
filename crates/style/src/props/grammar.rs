//! Strict grammar checks for declarations whose parsers keep what they can
//! and drop the rest without telling (boxes, gaps, a few keyword
//! properties) and for longhands the engine only keeps as written. The
//! `@supports` validator and the CSSOM setters share them, so a value is
//! either valid everywhere or nowhere.

use crate::computed::CURSOR_KEYWORDS;
use crate::values::{self, components, ident, is_ident, split_commas, LengthContext};
use rabbithole_css::Token;

/// Which grammar a property has here.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Margin,
    Padding,
    Gap,
    Gaps,
    Float,
    Clear,
    Position,
    Visibility,
    MarginTrim,
    ColorScheme,
    Keyword,
    Cursor,
    OutlineColor,
    Color,
    Opacity,
    TextSpacing,
    TextAlignAll,
    WhiteSpaceTrim,
    WordSpaceTransform,
    AutospaceSize,
    CaretShape,
    CaretAnimation,
    TextFit,
    BlockStep,
    MinSize,
    MaxSize,
    Size,
    ShadowOffset,
    ShadowBlur,
    ShadowSpread,
    ShadowPosition,
    BorderClip,
}

fn kind(name: &str) -> Option<Kind> {
    Some(match name {
        "margin" | "margin-top" | "margin-right" | "margin-bottom" | "margin-left" | "margin-block" | "margin-inline"
        | "margin-block-start" | "margin-block-end" | "margin-inline-start" | "margin-inline-end" => Kind::Margin,
        "padding" | "padding-top" | "padding-right" | "padding-bottom" | "padding-left" | "padding-block" | "padding-inline"
        | "padding-block-start" | "padding-block-end" | "padding-inline-start" | "padding-inline-end" => Kind::Padding,
        "row-gap" | "column-gap" | "grid-row-gap" | "grid-column-gap" => Kind::Gap,
        "gap" | "grid-gap" => Kind::Gaps,
        "float" => Kind::Float,
        "clear" => Kind::Clear,
        "position" => Kind::Position,
        "visibility" => Kind::Visibility,
        "margin-trim" => Kind::MarginTrim,
        "color-scheme" => Kind::ColorScheme,
        "block-step-align" | "block-step-insert" | "block-step-round" | "block-step-size" | "forced-color-adjust"
        | "interactivity" | "text-size-adjust" | "-webkit-text-size-adjust" | "-moz-text-size-adjust" | "-ms-text-size-adjust" => Kind::Keyword,
        "cursor" => Kind::Cursor,
        "outline-color" => Kind::OutlineColor,
        "color" => Kind::Color,
        "opacity" => Kind::Opacity,
        "text-spacing" => Kind::TextSpacing,
        "text-align-all" => Kind::TextAlignAll,
        "white-space-trim" => Kind::WhiteSpaceTrim,
        "word-space-transform" => Kind::WordSpaceTransform,
        "text-autospace-size" => Kind::AutospaceSize,
        "caret-shape" => Kind::CaretShape,
        "caret-animation" => Kind::CaretAnimation,
        "text-fit" => Kind::TextFit,
        "block-step" => Kind::BlockStep,
        "min-size" => Kind::MinSize,
        "max-size" => Kind::MaxSize,
        "size" => Kind::Size,
        "box-shadow-offset" => Kind::ShadowOffset,
        "box-shadow-blur" => Kind::ShadowBlur,
        "box-shadow-spread" => Kind::ShadowSpread,
        "box-shadow-position" => Kind::ShadowPosition,
        "border-clip" => Kind::BorderClip,
        _ => return None,
    })
}

/// Whether `name` has a grammar here.
pub fn covers(name: &str) -> bool {
    kind(name).is_some()
}

fn wide(k: &str) -> bool {
    ["initial", "inherit", "unset", "revert", "revert-layer", "revert-rule"].iter().any(|w| k.eq_ignore_ascii_case(w))
}

fn tree_counting(name: &str) -> bool {
    name.eq_ignore_ascii_case("sibling-index") || name.eq_ignore_ascii_case("sibling-count")
}

/// The tokens with each `sibling-index()` / `sibling-count()` replaced by the
/// number it stands for (a number, whatever the element), so that the types
/// around it can be checked.
fn with_tree_counts(tokens: &[Token]) -> Vec<Token> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut skipping = false;
    for t in tokens {
        match t {
            Token::Function(f) if tree_counting(f) => {
                out.push(Token::Number(1.0, rabbithole_css::NumberType::Integer));
                skipping = true;
            }
            Token::CloseParen if skipping => skipping = false,
            _ if skipping => {}
            t => out.push(t.clone()),
        }
    }
    out
}

/// Whether `tokens` are a valid value of `name`. `None` when the property has
/// no grammar here, the value is only known after substitution (`var()`
/// and friends), is a CSS-wide keyword, or is left to the property's parser.
pub fn valid(name: &str, tokens: &[Token]) -> Option<bool> {
    let kind = kind(name)?;
    let mut counting = false;
    for t in tokens {
        if let Token::Function(f) = t {
            counting |= tree_counting(f);
            if !tree_counting(f) && (f.starts_with("--") || ["var", "env", "attr", "if", "inherit", "random", "random-item", "ident"].iter().any(|n| f.eq_ignore_ascii_case(n))) {
                return None;
            }
        }
    }
    // (Colors and opacity have their own parsers: only the types around the
    // tree-counting functions are checked here.)
    if matches!(kind, Kind::Color | Kind::Opacity) && !counting {
        return None;
    }
    let substituted;
    let tokens = if counting {
        substituted = with_tree_counts(tokens);
        &substituted[..]
    } else {
        tokens
    };
    let comps = components(tokens);
    if let [c] = comps.as_slice() {
        if ident(c).is_some_and(|k| wide(&k)) {
            return None;
        }
    }
    let valid = !comps.is_empty() && check(kind, name, &comps);
    // (Only told apart from other invalid values here.)
    let partial = kind == Kind::OutlineColor || (kind == Kind::Cursor && comps.len() == 1);
    if valid && partial { None } else { Some(valid) }
}

/// A `<length-percentage>`; `math` functions are left to their parsers.
fn length(c: &[Token], negative: bool, percent: bool) -> bool {
    match c {
        [Token::Number(n, _)] => *n == 0.0,
        [Token::Dimension(v, _)] => (negative || *v >= 0.0) && values::parse_length(c).is_some(),
        [Token::Percentage(p)] => percent && (negative || *p >= 0.0),
        [Token::Function(f), ..] => crate::color_calc::is_math_function(f) || f.starts_with("-webkit-") || f.starts_with("-moz-"),
        _ => false,
    }
}

/// A side of a box: a length or, for margins, `auto` or an anchor function.
fn side(c: &[Token], margin: bool) -> bool {
    length(c, margin, true) || matches!(c, [Token::Function(_), ..]) || (margin && is_ident(c, "auto"))
}

/// Keywords, each used once, at most one from each group.
fn some_of(comps: &[&[Token]], groups: &[&[&str]]) -> bool {
    let mut used = 0u32;
    !comps.is_empty() && comps.iter().all(|c| {
        let Some(k) = ident(c) else { return false };
        let Some(group) = groups.iter().position(|g| g.contains(&k.as_str())) else { return false };
        let new = used & (1 << group) == 0;
        used |= 1 << group;
        new
    })
}

fn one(comps: &[&[Token]], set: &[&str]) -> bool {
    matches!(comps, [c] if ident(c).is_some_and(|k| set.contains(&k.as_str())))
}

/// A comma-separated list of items.
fn list(comps: &[&[Token]], item: impl Fn(&[&[Token]]) -> bool) -> bool {
    split_commas(comps).iter().all(|i| !i.is_empty() && item(i))
}

/// An image of `cursor`: a file, never a generated image.
fn cursor_image(c: &[Token]) -> bool {
    // (Asked once, before going down into the functions.)
    super::background::fits_image_depth(c, 0) && cursor_image_value(c)
}

fn cursor_image_value(c: &[Token]) -> bool {
    match super::fn_name(c).as_deref() {
        Some("image-set" | "-webkit-image-set") => {
            !c.iter().any(|t| matches!(t, Token::Function(g) if g.to_ascii_lowercase().ends_with("gradient")))
                && super::background::is_image(c)
        }
        // (Both sides, whichever the color scheme takes.)
        Some("light-dark") => matches!(super::fn_args(c).as_slice(), [light, dark]
            if [light, dark].iter().all(|side| matches!(side.as_slice(), [image] if cursor_image_value(image)))),
        _ => rabbithole_css::urls::parse_url(c).is_some(),
    }
}

/// `[ <url> | <image-set()> | <light-dark()> ] [ <number> <number> ]?`, then a keyword.
fn cursor(comps: &[&[Token]]) -> bool {
    let items = split_commas(comps);
    let Some((last, images)) = items.split_last() else { return false };
    let number = |c: &[Token]| match c {
        [Token::Number(..)] => true,
        [Token::Function(f), ..] => crate::color_calc::is_math_function(f),
        _ => false,
    };
    images.iter().all(|i| match i.as_slice() {
        [a] => cursor_image(a),
        [a, x, y] => cursor_image(a) && number(x) && number(y),
        _ => false,
    }) && matches!(last.as_slice(), [c] if ident(c).is_some_and(|k| {
        // (The prefixed spellings browsers still take.)
        let k = k.strip_prefix("-webkit-").or_else(|| k.strip_prefix("-moz-")).unwrap_or(&k);
        CURSOR_KEYWORDS.contains(&k)
    }))
}

/// `normal | [ light | dark | <custom-ident> ]+ && only?`
fn color_scheme(comps: &[&[Token]]) -> bool {
    if one(comps, &["normal"]) {
        return true;
    }
    let mut only = None;
    for (i, c) in comps.iter().enumerate() {
        let Some(k) = ident(c) else { return false };
        if wide(&k) || k == "default" || k == "normal" || (k == "only" && only.replace(i).is_some()) {
            return false;
        }
    }
    match only {
        Some(i) => comps.len() > 1 && (i == 0 || i + 1 == comps.len()),
        None => true,
    }
}

/// `normal | none | auto | <'text-spacing-trim'> || <'text-autospace'>`
fn text_spacing(comps: &[&[Token]]) -> bool {
    if one(comps, &["none", "auto"]) {
        return true;
    }
    let (mut trim, mut normal, mut alone, mut parts, mut mode) = (0, 0, false, Vec::new(), 0);
    for c in comps {
        let Some(k) = ident(c) else { return false };
        match k.as_str() {
            "space-all" | "space-first" | "trim-start" | "trim-both" | "trim-all" => trim += 1,
            "normal" => normal += 1,
            "no-autospace" => {
                if alone {
                    return false;
                }
                alone = true;
            }
            "ideograph-alpha" | "ideograph-numeric" | "punctuation" => {
                if parts.contains(&k) {
                    return false;
                }
                parts.push(k);
            }
            "insert" | "replace" => mode += 1,
            _ => return false,
        }
    }
    let autospace = usize::from(alone) + usize::from(!parts.is_empty() || mode > 0);
    trim <= 1 && mode <= 1 && autospace <= 1 && trim + autospace + normal <= 2
}

/// `<'block-step-size'> || <'block-step-insert'> || <'block-step-align'> ||
/// <'block-step-round'>`, as the four parts.
fn block_step<'a>(comps: &[&'a [Token]]) -> Option<[Option<&'a [Token]>; 4]> {
    let mut parts: [Option<&[Token]>; 4] = [None; 4];
    for &c in comps {
        let i = match ident(c).as_deref() {
            Some("none") => 0,
            Some("margin-box" | "padding-box" | "content-box") => 1,
            Some("auto" | "center" | "start" | "end") => 2,
            Some("up" | "down" | "nearest") => 3,
            Some(_) => return None,
            None if length(c, false, false) => 0,
            None => return None,
        };
        if parts[i].replace(c).is_some() {
            return None;
        }
    }
    Some(parts)
}

fn check(kind: Kind, name: &str, comps: &[&[Token]]) -> bool {
    let longhand_or = |max: usize| {
        // (A shorthand takes a value per side, a longhand one.)
        let max = match name {
            "margin" | "padding" => 4,
            "margin-block" | "margin-inline" | "padding-block" | "padding-inline" => 2,
            _ => max,
        };
        comps.len() <= max
    };
    let gap = |c: &[Token]| is_ident(c, "normal") || length(c, false, true);
    match kind {
        Kind::Margin => longhand_or(1) && comps.iter().all(|c| side(c, true)),
        Kind::Padding => longhand_or(1) && comps.iter().all(|c| side(c, false)),
        Kind::Gap => matches!(comps, [c] if gap(c)),
        Kind::Gaps => comps.len() <= 2 && comps.iter().all(|c| gap(c)),
        Kind::Float => one(comps, &["none", "left", "right", "inline-start", "inline-end"]),
        Kind::Clear => one(comps, &["none", "left", "right", "both", "inline-start", "inline-end"]),
        Kind::Position => one(comps, &["static", "relative", "absolute", "fixed", "sticky", "-webkit-sticky"]),
        Kind::Visibility => one(comps, &["visible", "hidden", "collapse"]),
        Kind::MarginTrim => one(comps, &["none", "block"]) || some_of(comps, &[&["block-start"], &["block-end"]]),
        Kind::ColorScheme => color_scheme(comps),
        Kind::Keyword => {
            let ctx = LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 0.5, ex: 0.5, ic: 1.0, lh: 19.2 };
            super::keyword_props::valid(name, comps, &|c| super::px(c, &ctx)) == Some(true)
        }
        // (A lone keyword is left to the parsers that already read it.)
        Kind::Cursor => comps.len() == 1 || cursor(comps),
        Kind::OutlineColor => !one(comps, &["invert", "none"]),
        Kind::Color => matches!(comps, [c] if crate::color_model::Spec::parse(c).is_some() || values::parse_color_component(c).is_some()),
        Kind::Opacity => matches!(comps, [c] if values::computed_opacity(c).is_some()),
        Kind::TextSpacing => text_spacing(comps),
        Kind::TextAlignAll => one(comps, &["start", "end", "left", "right", "center", "justify", "match-parent"]),
        Kind::WhiteSpaceTrim => one(comps, &["none"]) || some_of(comps, &[&["discard-before"], &["discard-after"], &["discard-inner"]]),
        Kind::WordSpaceTransform => one(comps, &["none"])
            || (some_of(comps, &[&["space", "ideographic-space"], &["auto-phrase"]]) && comps.iter().any(|c| !is_ident(c, "auto-phrase"))),
        Kind::AutospaceSize => matches!(comps, [c] if matches!(c, [Token::Number(..)])
            || matches!(c, [Token::Function(_), ..] if crate::color_calc::parse_tree(c).is_some_and(|n| n.ty() == Some(crate::color_calc::Ty::NUMBER)))),
        Kind::CaretShape => one(comps, &["auto", "bar", "block", "underscore"]),
        Kind::CaretAnimation => one(comps, &["auto", "manual"]),
        Kind::TextFit => {
            if one(comps, &["none"]) {
                return true;
            }
            let Some((first, mut rest)) = comps.split_first() else { return false };
            if !ident(first).is_some_and(|k| k == "grow" || k == "shrink") {
                return false;
            }
            if rest.first().and_then(|c| ident(c)).is_some_and(|k| matches!(k.as_str(), "consistent" | "per-line" | "per-line-all")) {
                rest = &rest[1..];
            }
            match rest {
                [] => true,
                [[Token::Percentage(p)]] => *p >= 0.0,
                [[Token::Function(f), ..]] => crate::color_calc::is_math_function(f),
                _ => false,
            }
        }
        Kind::BlockStep => block_step(comps).is_some(),
        Kind::MinSize | Kind::MaxSize => {
            let longhand = if kind == Kind::MinSize { "min-width" } else { "max-width" };
            comps.len() <= 2 && comps.iter().all(|c| crate::cascade::sizing_value_valid(longhand, c) != Some(false))
        }
        Kind::Size => comps.len() <= 2 && comps.iter().all(|c| is_ident(c, "auto") || length(c, false, true)),
        Kind::ShadowOffset => list(comps, |i| one(i, &["none"]) || (i.len() <= 2 && i.iter().all(|c| length(c, true, false)))),
        Kind::ShadowBlur => list(comps, |i| matches!(i, [c] if length(c, false, false))),
        Kind::ShadowSpread => list(comps, |i| matches!(i, [c] if length(c, true, false))),
        Kind::ShadowPosition => list(comps, |i| one(i, &["outset", "inset"])),
        Kind::BorderClip => list(comps, |i| one(i, &["normal"]) || i.iter().all(|c| {
            length(c, false, true) || matches!(c, [Token::Dimension(v, u)] if *v >= 0.0 && u.eq_ignore_ascii_case("fr"))
        })),
    }
}

/// The canonical text of a valid value where it is not the value as written;
/// `css` writes one component.
pub fn serialization(name: &str, tokens: &[Token], css: &dyn Fn(&[Token]) -> String) -> Option<String> {
    let kind = kind(name)?;
    let comps = components(tokens);
    let zero = |c: &[Token]| matches!(c, [Token::Number(n, _)] if *n == 0.0);
    let text = |c: &[Token]| if zero(c) { "0px".to_string() } else { css(c) };
    let ordered = |order: &[&str]| {
        let words: Vec<String> = comps.iter().filter_map(|c| ident(c)).collect();
        (words.len() == comps.len()).then(|| order.iter().filter(|o| words.iter().any(|w| w == *o)).copied().collect::<Vec<_>>().join(" "))
    };
    match kind {
        // (A unitless zero is written with its unit.)
        Kind::Margin | Kind::Padding | Kind::Gap | Kind::Gaps if comps.iter().any(|c| zero(c)) => {
            Some(comps.iter().map(|c| text(c)).collect::<Vec<_>>().join(" "))
        }
        Kind::Keyword if matches!(comps.as_slice(), [c] if zero(c)) => Some("0px".into()),
        Kind::MarginTrim if comps.len() == 2 => Some("block".into()),
        Kind::ColorScheme => {
            let mut words = Vec::new();
            let mut only = false;
            for c in &comps {
                match ident(c) {
                    Some(k) if k == "only" => only = true,
                    Some(k) if matches!(k.as_str(), "light" | "dark" | "normal") => words.push(k),
                    Some(_) => words.push(css(c)),
                    None => return None,
                }
            }
            if only {
                words.push("only".into());
            }
            Some(words.join(" "))
        }
        Kind::WhiteSpaceTrim => ordered(&["none", "discard-before", "discard-after", "discard-inner"]),
        Kind::MinSize | Kind::MaxSize | Kind::Size => match comps.as_slice() {
            [a, b] => {
                let (a, b) = (text(a), text(b));
                Some(if a == b { a } else { format!("{a} {b}") })
            }
            [a] if zero(a) => Some("0px".into()),
            _ => None,
        },
        Kind::BlockStep => {
            let [size, insert, align, round] = block_step(&comps)?;
            let initial = [["none"], ["margin-box"], ["auto"], ["up"]];
            let kept: Vec<String> = [size, insert, align, round].into_iter().zip(initial)
                .filter_map(|(part, initial)| part.filter(|p| !is_ident(p, initial[0])).map(text))
                .collect();
            Some(if kept.is_empty() { "none".into() } else { kept.join(" ") })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, value: &str) -> Option<bool> {
        valid(name, &rabbithole_css::Tokenizer::tokenize(value))
    }

    fn all(name: &str, expected: bool, values: &[&str]) {
        for value in values {
            assert_eq!(check(name, value), Some(expected), "{name}: {value}");
        }
    }

    #[test]
    fn box_and_gap_values() {
        all("margin", true, &["0", "1px auto", "-1px 2% 3em 4px", "calc(1px + 1%)"]);
        all("margin", false, &["1px 2px 3px 4px 5px", "none", "10"]);
        all("padding-left", true, &["0", "5%", "2em"]);
        all("padding-left", false, &["-1px", "auto", "1px 2px"]);
        all("column-gap", true, &["normal", "0", "10px", "10%"]);
        all("column-gap", false, &["10px 1px", "-1px", "none"]);
        all("gap", true, &["10px", "normal 10px"]);
        all("gap", false, &["10px 10px 10px", "-1px"]);
    }

    #[test]
    fn keyword_and_color_values() {
        all("float", true, &["none", "left", "right", "inline-start", "inline-end"]);
        all("float", false, &["center", "left right"]);
        assert_eq!(check("outline-color", "red"), None);
        all("outline-color", false, &["none", "invert"]);
        all("color-scheme", true, &["normal", "light dark", "only light"]);
        all("margin-trim", false, &["inline", "inline-start"]);
    }

    #[test]
    fn cursor_images() {
        all("cursor", true, &[
            "url(a.png), pointer", "url('a.png' cross-origin(anonymous)) 1 calc(2 + 0), grab", "image-set('a.png' 1x, url(b.png) 2x) 5 6, grab",
            "light-dark(url(a.png), url(b.png)), pointer", "url(a.png), LIGHT-DARK(url(a.png), url('b.png' referrer-policy(origin))) 3 4, move",
            "light-dark(image-set('a.png' 1x), url(b.png)) 5 6, grab", "light-dark(light-dark(url(a.png), url(b.png)), url(c.png)), pointer",
        ]);
        // (No generated image, on either side; nor two images, or what is no image.)
        all("cursor", false, &[
            "linear-gradient(red, blue), pointer", "light-dark(linear-gradient(red, blue), none), pointer", "light-dark(url(a.png), linear-gradient(red, blue)), pointer",
            "light-dark(radial-gradient(red, blue), url(a.png)), pointer", "light-dark(image-set(linear-gradient(red, blue) 1x), url(a.png)), pointer",
            "light-dark(url(a.png)), pointer", "light-dark(url(a.png), url(b.png), url(c.png)), pointer", "light-dark(url(a.png) 1 2, url(b.png)), pointer",
            "light-dark(url(a.png), none), pointer", "light-dark(red, blue), pointer", "light-dark(url(a.png), url(b.png))  1, pointer",
            "cross-fade(url(a.png), url(b.png)), pointer", "image(url(a.png)), pointer", "paint(a), pointer", "bogus(url(a.png)), pointer",
            "url('a.png' other(x)), pointer",
        ]);
    }

    #[test]
    fn nested_cursor_images_have_a_depth_limit() {
        // Each wrapper contributes one level. The unquoted URLs are single tokens.
        let nested = |levels: usize| format!("{}url(a.png){}, pointer", "light-dark(".repeat(levels), ", url(b.png))".repeat(levels));
        all("cursor", true, &[&nested(1), &nested(63), &nested(64)]);
        all("cursor", false, &[&nested(65), &nested(1000)]);
        // Refused before any of it is gone into: a small stack is enough.
        let tokens = rabbithole_css::Tokenizer::tokenize(&nested(100_000));
        let valid = std::thread::Builder::new().stack_size(256 << 10).spawn(move || valid("cursor", &tokens)).unwrap().join().unwrap();
        assert_eq!(valid, Some(false));
    }

    #[test]
    fn substitutions_are_left_to_computed_value_time() {
        assert_eq!(check("margin", "var(--a)"), None);
        assert_eq!(check("margin", "inherit"), None);
        assert_eq!(check("display", "grid"), None);
    }
}
