//! Specified values of the Filter Effects, Compositing and Images
//! properties that have a closed grammar: `filter` / `backdrop-filter`,
//! the blend modes, `isolation`, `object-fit`, `image-*`, the filter
//! colors and `object-view-box`.

use super::{css_wide, specified_color, tokens_to_css};
use rabbithole_css::Token;
use rabbithole_style::values::{components, ident, parse_length, split_commas, LengthValue};

pub(super) fn handles(name: &str) -> bool {
    matches!(name, "filter" | "-webkit-filter" | "backdrop-filter" | "-webkit-backdrop-filter" | "mix-blend-mode" | "background-blend-mode"
        | "isolation" | "object-fit" | "image-rendering" | "image-orientation" | "color-interpolation-filters"
        | "color-interpolation" | "flood-color" | "lighting-color" | "object-view-box" | "image-resolution")
}

const BLEND_MODES: [&str; 18] = [
    "normal", "multiply", "screen", "overlay", "darken", "lighten", "color-dodge", "color-burn", "hard-light", "soft-light",
    "difference", "exclusion", "hue", "saturation", "color", "luminosity", "plus-darker", "plus-lighter",
];

/// The specified value of a handled property: `None` when the caller keeps
/// the text as written (CSS-wide keywords, substitutions), `Some(None)` when
/// the value is invalid, else its canonical serialization.
pub(super) fn specified(name: &str, tokens: &[Token]) -> Option<Option<String>> {
    if !handles(name) {
        return None;
    }
    let parts = components(tokens);
    if matches!(parts.as_slice(), [c] if ident(c).is_some_and(|k| css_wide(&k))) {
        return None;
    }
    let substituted = |t: &Token| matches!(t, Token::Function(f) if ["var", "env", "attr", "if", "random", "random-item"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"));
    if tokens.iter().any(substituted) || rabbithole_css::value_uses_custom_function(tokens) {
        return None;
    }
    Some(value(name, &parts))
}

fn keyword(parts: &[&[Token]], set: &[&str]) -> Option<String> {
    match parts {
        [c] => ident(c).filter(|k| set.contains(&k.as_str())),
        _ => None,
    }
}

fn value(name: &str, parts: &[&[Token]]) -> Option<String> {
    match name {
        "filter" | "-webkit-filter" | "backdrop-filter" | "-webkit-backdrop-filter" => filter_list(parts),
        // (`plus-darker` and `plus-lighter` mix layers of one element only
        // through `mix-blend-mode`.)
        "mix-blend-mode" => keyword(parts, &BLEND_MODES),
        "background-blend-mode" => split_commas(parts)
            .iter()
            .map(|layer| keyword(layer, &BLEND_MODES[..16]))
            .collect::<Option<Vec<_>>>()
            .map(|v| v.join(", ")),
        "isolation" => keyword(parts, &["auto", "isolate"]),
        "object-fit" => object_fit(parts),
        "image-rendering" => keyword(parts, &["auto", "smooth", "high-quality", "pixelated", "crisp-edges", "-webkit-optimize-contrast", "optimizespeed", "optimizequality", "-moz-crisp-edges"]),
        "image-orientation" => keyword(parts, &["from-image", "none"]),
        "color-interpolation-filters" | "color-interpolation" => keyword(parts, &["auto", "srgb", "linearrgb"]),
        "flood-color" | "lighting-color" => match parts {
            [c] => specified_color("color", c),
            _ => None,
        },
        "object-view-box" => object_view_box(parts),
        "image-resolution" => image_resolution(parts),
        _ => None,
    }
}

/// `fill | none | [contain | cover] || scale-down`, where `contain
/// scale-down` is `scale-down`.
fn object_fit(parts: &[&[Token]]) -> Option<String> {
    let words: Vec<String> = parts.iter().map(|c| ident(c)).collect::<Option<_>>()?;
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        [k @ ("fill" | "none" | "contain" | "cover" | "scale-down")] => Some(k.to_string()),
        ["contain", "scale-down"] | ["scale-down", "contain"] => Some("scale-down".into()),
        ["cover", "scale-down"] | ["scale-down", "cover"] => Some("cover scale-down".into()),
        _ => None,
    }
}

/// `[ from-image || <resolution> ] && snap?`, in that order.
fn image_resolution(parts: &[&[Token]]) -> Option<String> {
    let (mut from_image, mut resolution, mut snap) = (false, None, None);
    for (i, c) in parts.iter().enumerate() {
        match ident(c).as_deref() {
            Some("from-image") if !from_image => from_image = true,
            Some("snap") if snap.is_none() => snap = Some(i),
            Some(_) => return None,
            None => {
                let unit = |u: &str| ["dpi", "dpcm", "dppx", "x"].iter().any(|k| u.eq_ignore_ascii_case(k));
                if resolution.is_some() || !(matches!(c, [Token::Dimension(_, u)] if unit(u)) || is_math(c)) {
                    return None;
                }
                resolution = Some(math("image-resolution", c));
            }
        }
    }
    // (`snap` does not split the other two.)
    if (!from_image && resolution.is_none()) || snap.is_some_and(|i| i != 0 && i + 1 != parts.len()) {
        return None;
    }
    let words = [from_image.then(|| "from-image".to_string()), resolution, snap.map(|_| "snap".to_string())];
    Some(words.into_iter().flatten().collect::<Vec<_>>().join(" "))
}

/// `none | <basic-shape-rect> || <geometry-box>`: only `inset()`, `rect()`
/// and `xywh()`.
fn object_view_box(parts: &[&[Token]]) -> Option<String> {
    if keyword(parts, &["none"]).is_some() {
        return Some("none".into());
    }
    let [c] = parts else { return None };
    let Some(Token::Function(f)) = c.first() else { return None };
    if !["inset", "rect", "xywh"].iter().any(|n| f.eq_ignore_ascii_case(n)) {
        return None;
    }
    let tokens: Vec<Token> = c.to_vec();
    let ctx = rabbithole_style::values::calc_context();
    rabbithole_style::props::clip_path::parse_basic_shape(&tokens, &ctx)?;
    Some(super::shapes::specified(&tokens, ""))
}

/// The arguments of a function token run.
fn arguments(c: &[Token]) -> Option<Vec<&[Token]>> {
    matches!(c.last(), Some(Token::CloseParen)).then(|| components(&c[1..c.len() - 1]))
}

fn math(name: &str, c: &[Token]) -> String {
    match rabbithole_style::specified_math::specified(name, c, &tokens_to_css) {
        Some(Some(text)) => text,
        _ => tokens_to_css(c),
    }
}

fn is_math(c: &[Token]) -> bool {
    matches!(c.first(), Some(Token::Function(f)) if rabbithole_style::color_calc::is_math_function(f))
}

/// A length of a filter function (`0` is `0px`); percentages are not one.
fn length(c: &[Token], negative: bool) -> Option<String> {
    match c {
        [Token::Number(n, _)] => (*n == 0.0).then(|| "0px".into()),
        [Token::Dimension(v, _)] => {
            let ok = matches!(parse_length(c), Some(v) if !matches!(v, LengthValue::Percent(_)));
            (ok && (negative || *v >= 0.0)).then(|| tokens_to_css(c))
        }
        _ if is_math(c) => Some(math("width", c)),
        _ => None,
    }
}

/// `[<number> | <percentage>]?`, not negative; `clamp` caps it at 100%.
fn amount(args: &[&[Token]], clamp: bool) -> Option<String> {
    match args {
        [] => Some(String::new()),
        [c] => match c {
            [Token::Number(n, _)] if *n >= 0.0 => Some(if clamp && *n > 1.0 { "1".into() } else { tokens_to_css(c) }),
            [Token::Percentage(p)] if *p >= 0.0 => Some(if clamp && *p > 100.0 { "100%".into() } else { tokens_to_css(c) }),
            _ if is_math(c) => Some(math("opacity", c)),
            _ => None,
        },
        _ => None,
    }
}

fn filter_function(c: &[Token]) -> Option<String> {
    let Some(Token::Function(f)) = c.first() else { return None };
    let name = f.to_ascii_lowercase();
    let args = arguments(c)?;
    let inner = match name.as_str() {
        "blur" => match args.as_slice() {
            [] => String::new(),
            [c] => length(c, false)?,
            _ => return None,
        },
        "brightness" | "contrast" | "saturate" => amount(&args, false)?,
        "grayscale" | "invert" | "opacity" | "sepia" => amount(&args, true)?,
        "hue-rotate" => match args.as_slice() {
            [] => String::new(),
            [c @ [Token::Number(n, _)]] if *n == 0.0 => {
                let _ = c;
                "0deg".into()
            }
            [c @ [Token::Dimension(_, u)]] if ["deg", "grad", "rad", "turn"].iter().any(|k| u.eq_ignore_ascii_case(k)) => tokens_to_css(c),
            // (Percentages have nothing to refer to here.)
            [c] if is_math(c) && rabbithole_style::props::angle_degrees(c).is_some() => math("rotate", c),
            _ => return None,
        },
        "drop-shadow" => {
            let (mut color, mut lengths) = (None, Vec::new());
            // The color goes before or after the lengths, which are
            // together.
            let mut closed = false;
            for c in &args {
                if let Some(l) = length(c, true) {
                    if closed || lengths.len() == 3 || (lengths.len() == 2 && length(c, false).is_none()) {
                        return None;
                    }
                    lengths.push(l);
                } else {
                    closed = !lengths.is_empty();
                    if color.replace(specified_color("color", c)?).is_some() {
                        return None;
                    }
                }
            }
            if lengths.len() < 2 {
                return None;
            }
            color.into_iter().chain(lengths).collect::<Vec<_>>().join(" ")
        }
        _ => return None,
    };
    Some(format!("{name}({inner})"))
}

fn filter_list(parts: &[&[Token]]) -> Option<String> {
    if keyword(parts, &["none"]).is_some() {
        return Some("none".into());
    }
    let mut out = Vec::new();
    for c in parts {
        match c {
            [Token::Url(u)] => out.push(format!("url({})", tokens_to_css(&[Token::String(u.clone())]))),
            [Token::Function(f), ..] if f.eq_ignore_ascii_case("url") => out.push(tokens_to_css(c)),
            _ => out.push(filter_function(c)?),
        }
    }
    (!out.is_empty()).then(|| out.join(" "))
}
