//! CSSOM: `element.style`, `getComputedStyle`, `matchMedia`, `CSS`.

use crate::element::{get_attribute, make_proxy, set_attribute};
use rabbithole_js::V;
use crate::env::with_env;
use std::rc::Rc;
use crate::host::*;
use rabbithole_css::{parse_declaration_list, parse_declaration_list_in, Declaration, PseudoElement, Token};
use rabbithole_js::{JsResult, ObjectId, Realm, Value};
use rabbithole_style::{ComputedStyle, Display, Length, Position};

mod alignment;
mod background;
mod border_image;
use rabbithole_style::props::background::BORDER_IMAGE;
pub(crate) mod corners;
use rabbithole_style::props::corners as corner_groups;
mod effect_values;
mod effects;
mod font_props;
mod fonts;
mod gaps;
use rabbithole_style::props::trigger;
mod generated;
pub(crate) mod page;
mod grid;
mod images;
mod svg;
mod timeline;
mod keywords;
mod mask;
mod shapes;
mod textdecor;
mod ui;
mod textprops;
pub(crate) mod transforms;

/// Serialize CSS tokens back to text.
pub(crate) fn tokens_to_css(tokens: &[Token]) -> String {
    serialize_tokens(tokens, false)
}

/// Whether two adjacent tokens would read back as different tokens when
/// written without anything between them (CSS Syntax 3 §9.2).
fn needs_comment(a: &Token, b: &Token) -> bool {
    use Token::*;
    let name_like = |t: &Token| matches!(t, Ident(_) | Function(_) | Url(_) | BadUrl);
    let digits = |t: &Token| matches!(t, Number(..) | Percentage(_) | Dimension(..));
    match a {
        Ident(_) => name_like(b) || digits(b) || matches!(b, Delim('-') | Cdc | OpenParen),
        AtKeyword(_) | Hash(_) | HashUnrestricted(_) | Dimension(..) => name_like(b) || digits(b) || matches!(b, Delim('-') | Cdc),
        Number(..) => name_like(b) || digits(b) || matches!(b, Delim('%')),
        Delim('#') => name_like(b) || digits(b) || matches!(b, Delim('-')),
        Delim('-') => name_like(b) || digits(b) || matches!(b, Delim('-')),
        Delim('.') | Delim('+') => digits(b),
        Delim('@') => name_like(b) || matches!(b, Delim('-')),
        Delim('/') => matches!(b, Delim('*')),
        _ => false,
    }
}

/// A custom property's tokens: adjacent tokens that would merge keep a
/// comment between them, and a `url()` stays unquoted when it can.
pub(crate) fn custom_tokens_to_css(tokens: &[Token]) -> String {
    serialize_tokens(tokens, true)
}

/// Registered <number> values follow CSS numeric serialization. Keep
/// full precision in the computed tokens used for var() substitution.
pub(crate) fn computed_custom_css(name: &str, tokens: &[Token]) -> String {
    if !tokens.iter().all(|t| matches!(t, Token::Number(..) | Token::Whitespace | Token::Comma))
        || !rabbithole_style::registered::lookup(name)
            .is_some_and(|r| r.syntax.components().any(|(n, typed, _)| typed && n == "number"))
    {
        return custom_tokens_to_css(tokens);
    }
    let mut out = String::new();
    for token in tokens {
        match token {
            Token::Number(n, _) if *n == 0.0 => out.push('0'),
            Token::Number(n, _) if n.is_finite() => {
                let digits = format!("{n:.5e}");
                let (mantissa, exponent) = digits.split_once('e').unwrap();
                let exponent: i32 = exponent.parse().unwrap();
                if (-4..6).contains(&exponent) {
                    out.push_str(&digits.parse::<f64>().unwrap().to_string());
                } else {
                    out.push_str(mantissa.trim_end_matches('0').trim_end_matches('.'));
                    out.push_str(&format!("e{exponent:+03}"));
                }
            }
            Token::Comma => out.push(','),
            Token::Whitespace => out.push(' '),
            _ => return custom_tokens_to_css(tokens),
        }
    }
    out
}

fn serialize_tokens(tokens: &[Token], custom: bool) -> String {
    if custom && !tokens.is_empty() && tokens.iter().all(|t| *t == Token::Whitespace) {
        return " ".to_string();
    }
    let preserve_types = custom || (tokens.len() > 1 && rabbithole_style::specified_math::pending_substitution(tokens));
    let mut out = String::new();
    for (i, t) in tokens.iter().enumerate() {
        if custom && i > 0 && needs_comment(&tokens[i - 1], t) {
            out.push_str("/**/");
        }
        match t {
            Token::Url(u) if custom && !u.is_empty() && !u.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '(' | ')' | '\\')) => {
                out.push_str("url(");
                out.push_str(u);
                out.push(')');
            }
            Token::Ident(s) => {
                if s.bytes().any(|b| b.is_ascii() && !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))) {
                    out.push_str(&rabbithole_css::media::escape_ident(s));
                } else {
                    out.push_str(s);
                }
            }
            Token::Function(f) => {
                out.push_str(f);
                out.push('(');
            }
            Token::AtKeyword(s) => {
                out.push('@');
                out.push_str(s);
            }
            Token::Hash(s) | Token::HashUnrestricted(s) => {
                out.push('#');
                out.push_str(s);
            }
            Token::String(s) => {
                out.push('"');
                out.push_str(&s.replace('\\', "\\\\").replace('"', "\\\""));
                out.push('"');
            }
            Token::Url(u) => {
                out.push_str("url(\"");
                out.push_str(u);
                out.push_str("\")");
            }
            // Pending substitutions must retain the token type on reparse.
            // A plain 10 in place of 1e1 would turn an invalid integer valid.
            Token::Number(n, rabbithole_css::NumberType::Number) if preserve_types && n.fract() == 0.0 => {
                out.push_str(&format!("{n:.1}"));
            }
            Token::Number(n, _) if *n == 0.0 => out.push('0'),
            Token::Number(n, _) => out.push_str(&n.to_string()),
            Token::Percentage(n) => {
                out.push_str(&fmt_num(*n));
                out.push('%');
            }
            Token::Dimension(n, u) => {
                out.push_str(&fmt_num(*n));
                out.push_str(u);
            }
            Token::Whitespace => out.push(' '),
            Token::Colon => out.push(':'),
            Token::Semicolon => out.push(';'),
            Token::Comma => out.push(','),
            Token::OpenBracket => out.push('['),
            Token::CloseBracket => out.push(']'),
            Token::OpenParen => out.push('('),
            Token::CloseParen => out.push(')'),
            Token::OpenBrace => out.push('{'),
            Token::CloseBrace => out.push('}'),
            Token::Delim(c) => out.push(*c),
            Token::BadString | Token::BadUrl => {}
            Token::Cdo => out.push_str("<!--"),
            Token::Cdc => out.push_str("-->"),
        }
    }
    out.trim().to_string()
}

fn fmt_num(n: f32) -> String {
    if n.fract() == 0.0 && n.abs() < 1e7 {
        format!("{}", n as i64)
    } else {
        let s = format!("{n}");
        s
    }
}

fn canonical_property_name(name: String) -> String {
    match name.as_str() {
        "-webkit-filter" => "filter".into(),
        "-webkit-appearance" => "appearance".into(),
        // `font-width` is the new name of `font-stretch`.
        "font-width" => "font-stretch".into(),
        // CSS Text 3 §5.5: `word-wrap` is a legacy name alias of `overflow-wrap`.
        "word-wrap" => "overflow-wrap".into(),
        // Prefixed aliases of the transform properties.
        // (-webkit-transform and -webkit-perspective keep their name: they take unitless perspective.)
        "-moz-transform" | "-ms-transform" | "-o-transform" => "transform".into(),
        "-webkit-transform-origin" | "-moz-transform-origin" | "-ms-transform-origin" => "transform-origin".into(),
        "-webkit-perspective-origin" => "perspective-origin".into(),
        "-webkit-border-radius" => "border-radius".into(),
        "-webkit-border-top-left-radius" => "border-top-left-radius".into(),
        "-webkit-border-top-right-radius" => "border-top-right-radius".into(),
        "-webkit-border-bottom-left-radius" => "border-bottom-left-radius".into(),
        "-webkit-border-bottom-right-radius" => "border-bottom-right-radius".into(),
        "-webkit-transform-style" => "transform-style".into(),
        "-webkit-backface-visibility" => "backface-visibility".into(),
        // Legacy grid names of the gap properties.
        "grid-gap" => "gap".into(),
        "grid-row-gap" => "row-gap".into(),
        "grid-column-gap" => "column-gap".into(),
        _ => match rabbithole_css::legacy_alias(&name) {
            Some(standard) => standard.into(),
            None => name,
        },
    }
}

/// `backgroundColor` → `background-color`; `cssFloat` → `float`;
/// `webkitTransition` → `-webkit-transition`.
pub(crate) fn camel_to_kebab(name: &str) -> String {
    if name == "cssFloat" || name == "styleFloat" {
        return "float".into();
    }
    if name.contains('-') {
        return canonical_property_name(name.to_string());
    }
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    if out.starts_with("webkit-") {
        out.insert(0, '-');
    }
    canonical_property_name(out)
}

pub(crate) fn kebab_to_camel(name: &str) -> String {
    let name = name.trim_start_matches('-');
    let mut out = String::new();
    let mut upper = false;
    for c in name.chars() {
        if c == '-' {
            upper = true;
        } else if upper {
            out.push(c.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

struct DeclList {
    items: Vec<(String, String, bool)>,
    typed: u8,
}

fn paired_longhands(name: &str) -> Option<[&'static str;2]> {
    match name {
        "place-items" => Some(["align-items","justify-items"]),
        "place-content" => Some(["align-content","justify-content"]),
        "place-self" => Some(["align-self","justify-self"]),
        "gap" => Some(["row-gap","column-gap"]),
        "contain-intrinsic-size" => Some(["contain-intrinsic-width","contain-intrinsic-height"]),
        "position-try" => Some(["position-try-order","position-try-fallbacks"]),
        "-webkit-text-stroke" => Some(["-webkit-text-stroke-width","-webkit-text-stroke-color"]),
        "overflow" => Some(["overflow-x","overflow-y"]),
        _ => None,
    }
}

/// Shorthands that serialize from a fixed list of longhands, with the
/// initial value of each (None: always written).
fn simple_longhands(name: &str) -> Option<&'static [(&'static str, Option<&'static str>)]> {
    Some(match name {
        "border-image" => &[(BORDER_IMAGE[0], None), (BORDER_IMAGE[1], None), (BORDER_IMAGE[2], None),
            (BORDER_IMAGE[3], None), (BORDER_IMAGE[4], None)],
        "flex" => &[("flex-grow", None), ("flex-shrink", None), ("flex-basis", None)],
        "flex-flow" => &[("flex-direction", Some("row")), ("flex-wrap", Some("nowrap"))],
        "text-box" => &[("text-box-trim", None), ("text-box-edge", None)],
        "overflow" => &[("overflow-x", None), ("overflow-y", None)],
        "marker" => &[("marker-start", None), ("marker-mid", None), ("marker-end", None)],
        "-webkit-text-stroke" => &[("-webkit-text-stroke-width", Some("0px")), ("-webkit-text-stroke-color", Some("currentcolor"))],
        "outline" => &[("outline-width", Some("medium")), ("outline-style", Some("none")), ("outline-color", Some("currentcolor"))],
        "list-style" => &[("list-style-position", Some("outside")), ("list-style-image", Some("none")), ("list-style-type", Some("disc"))],
        _ => return None,
    })
}

fn simple_shorthand_of(longhand: &str) -> Option<&'static str> {
    ["overflow", "outline", "list-style", "marker", "flex", "flex-flow", "-webkit-text-stroke", "border-image", "text-box"].into_iter().find(|s| simple_longhands(s).is_some_and(|l| l.iter().any(|(n, _)| *n == longhand)))
}

/// The longhands of a box shorthand: four sides (top, right, bottom,
/// left) or two flow-relative ones (start, end).
fn box_longhands(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "margin" => &["margin-top", "margin-right", "margin-bottom", "margin-left"],
        "padding" => &["padding-top", "padding-right", "padding-bottom", "padding-left"],
        "inset" => &["top", "right", "bottom", "left"],
        "border-width" => &["border-top-width", "border-right-width", "border-bottom-width", "border-left-width"],
        "border-style" => &["border-top-style", "border-right-style", "border-bottom-style", "border-left-style"],
        "border-color" => &["border-top-color", "border-right-color", "border-bottom-color", "border-left-color"],
        "margin-block" => &["margin-block-start", "margin-block-end"],
        "margin-inline" => &["margin-inline-start", "margin-inline-end"],
        "padding-block" => &["padding-block-start", "padding-block-end"],
        "padding-inline" => &["padding-inline-start", "padding-inline-end"],
        "inset-block" => &["inset-block-start", "inset-block-end"],
        "inset-inline" => &["inset-inline-start", "inset-inline-end"],
        "border-block-width" => &["border-block-start-width", "border-block-end-width"],
        "border-block-style" => &["border-block-start-style", "border-block-end-style"],
        "border-block-color" => &["border-block-start-color", "border-block-end-color"],
        "border-inline-width" => &["border-inline-start-width", "border-inline-end-width"],
        "border-inline-style" => &["border-inline-start-style", "border-inline-end-style"],
        "border-inline-color" => &["border-inline-start-color", "border-inline-end-color"],
        "scroll-margin" => &["scroll-margin-top", "scroll-margin-right", "scroll-margin-bottom", "scroll-margin-left"],
        "corner-shape" => &["corner-top-left-shape", "corner-top-right-shape", "corner-bottom-right-shape", "corner-bottom-left-shape"],
        "corner-top-shape" => &["corner-top-left-shape", "corner-top-right-shape"],
        "corner-right-shape" => &["corner-top-right-shape", "corner-bottom-right-shape"],
        "corner-bottom-shape" => &["corner-bottom-left-shape", "corner-bottom-right-shape"],
        "corner-left-shape" => &["corner-top-left-shape", "corner-bottom-left-shape"],
        "corner-block-start-shape" => &["corner-start-start-shape", "corner-start-end-shape"],
        "corner-block-end-shape" => &["corner-end-start-shape", "corner-end-end-shape"],
        "corner-inline-start-shape" => &["corner-start-start-shape", "corner-end-start-shape"],
        "corner-inline-end-shape" => &["corner-start-end-shape", "corner-end-end-shape"],
        "scroll-padding" => &["scroll-padding-top", "scroll-padding-right", "scroll-padding-bottom", "scroll-padding-left"],
        "scroll-margin-block" => &["scroll-margin-block-start", "scroll-margin-block-end"],
        "scroll-margin-inline" => &["scroll-margin-inline-start", "scroll-margin-inline-end"],
        "scroll-padding-block" => &["scroll-padding-block-start", "scroll-padding-block-end"],
        "scroll-padding-inline" => &["scroll-padding-inline-start", "scroll-padding-inline-end"],
        _ => return None,
    })
}

/// The box shorthand a longhand belongs to (the first listed).
fn box_shorthand_of(longhand: &str) -> Option<&'static str> {
    const SHORTHANDS: [&str; 33] = ["corner-shape", "corner-top-shape", "corner-right-shape", "corner-bottom-shape", "corner-left-shape",
        "corner-block-start-shape", "corner-block-end-shape", "corner-inline-start-shape", "corner-inline-end-shape", "margin", "padding", "inset", "border-width", "border-style", "border-color", "margin-block", "margin-inline",
        "padding-block", "padding-inline", "inset-block", "inset-inline", "border-block-width", "border-block-style", "border-block-color",
        "border-inline-width", "border-inline-style", "border-inline-color", "scroll-margin", "scroll-padding", "scroll-margin-block",
        "scroll-margin-inline", "scroll-padding-block", "scroll-padding-inline"];
    SHORTHANDS.into_iter().find(|s| box_longhands(s).is_some_and(|l| l.contains(&longhand)))
}

/// The longhand values of a box shorthand (1-4 side values, or 1-2
/// flow-relative ones; CSS-wide keywords apply to all). None for values
/// left as written (variable references, wrong counts).
fn expand_box(name: &str, value: &str) -> Option<Vec<(&'static str, String)>> {
    let longhands = box_longhands(name)?;
    if css_wide(value) {
        return Some(longhands.iter().map(|l| (*l, value.to_string())).collect());
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    if tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if", "inherit"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        return None;
    }
    let parts: Vec<String> = rabbithole_style::values::components(&tokens).iter().map(|c| tokens_to_css(c)).collect();
    if parts.iter().any(|p| css_wide(p)) {
        return None;
    }
    let values: Vec<String> = match (longhands.len(), parts.as_slice()) {
        (4, [a]) => vec![a.clone(), a.clone(), a.clone(), a.clone()],
        (4, [a, b]) => vec![a.clone(), b.clone(), a.clone(), b.clone()],
        (4, [a, b, c]) => vec![a.clone(), b.clone(), c.clone(), b.clone()],
        (4, [a, b, c, d]) => vec![a.clone(), b.clone(), c.clone(), d.clone()],
        (2, [a]) => vec![a.clone(), a.clone()],
        (2, [a, b]) => vec![a.clone(), b.clone()],
        _ => return None,
    };
    Some(longhands.iter().copied().zip(values).collect())
}

/// A box shorthand's value from its longhands' values (the shortest
/// form).
fn combine_box(values: &[&str]) -> Option<String> {
    if values.iter().any(|v| css_wide(v)) {
        return values.iter().all(|v| *v == values[0]).then(|| values[0].to_string());
    }
    Some(match values {
        [a, b] if a == b => a.to_string(),
        [a, b] => format!("{a} {b}"),
        [t, r, b, l] if t == r && r == b && b == l => t.to_string(),
        [t, r, b, l] if t == b && r == l => format!("{t} {r}"),
        [t, r, b, l] if r == l => format!("{t} {r} {b}"),
        [t, r, b, l] => format!("{t} {r} {b} {l}"),
        _ => return None,
    })
}

/// The longhands of a border shorthand, as (width, style, color)
/// triples per side.
fn border_sides(name: &str) -> Option<Vec<[&'static str; 3]>> {
    const TOP: [&str; 3] = ["border-top-width", "border-top-style", "border-top-color"];
    const RIGHT: [&str; 3] = ["border-right-width", "border-right-style", "border-right-color"];
    const BOTTOM: [&str; 3] = ["border-bottom-width", "border-bottom-style", "border-bottom-color"];
    const LEFT: [&str; 3] = ["border-left-width", "border-left-style", "border-left-color"];
    const BS: [&str; 3] = ["border-block-start-width", "border-block-start-style", "border-block-start-color"];
    const BE: [&str; 3] = ["border-block-end-width", "border-block-end-style", "border-block-end-color"];
    const IS: [&str; 3] = ["border-inline-start-width", "border-inline-start-style", "border-inline-start-color"];
    const IE: [&str; 3] = ["border-inline-end-width", "border-inline-end-style", "border-inline-end-color"];
    Some(match name {
        "border" => vec![TOP, RIGHT, BOTTOM, LEFT],
        "border-top" => vec![TOP],
        "border-right" => vec![RIGHT],
        "border-bottom" => vec![BOTTOM],
        "border-left" => vec![LEFT],
        "border-block" => vec![BS, BE],
        "border-inline" => vec![IS, IE],
        "border-block-start" => vec![BS],
        "border-block-end" => vec![BE],
        "border-inline-start" => vec![IS],
        "border-inline-end" => vec![IE],
        _ => return None,
    })
}

/// `<line-width> || <line-style> || <color>` as (width, style, color),
/// the omitted ones initial.
fn border_parts(value: &str) -> Option<[String; 3]> {
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    if tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if", "inherit"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        return None;
    }
    let parts = rabbithole_style::values::components(&tokens);
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let (mut width, mut style, mut color) = (None, None, None);
    for c in parts {
        let ident = rabbithole_style::values::ident(c);
        if let Some(k) = ident.as_deref().filter(|k| matches!(*k, "none" | "hidden" | "dotted" | "dashed" | "solid" | "double" | "groove" | "ridge" | "inset" | "outset")) {
            if style.replace(k.to_string()).is_some() { return None; }
        } else if ident.as_deref().is_some_and(|k| matches!(k, "thin" | "medium" | "thick" | "hairline"))
            || line_width_length(c) {
            if width.replace(tokens_to_css(c)).is_some() { return None; }
        } else if specified_color("color", c).is_some() {
            if color.replace(specified_color("color", c)?).is_some() { return None; }
        } else {
            return None;
        }
    }
    Some([width.unwrap_or_else(|| "medium".into()), style.unwrap_or_else(|| "none".into()), color.unwrap_or_else(|| "currentcolor".into())])
}

/// A non-negative length that is not a percentage (`<line-width>`).
fn line_width_length(c: &[Token]) -> bool {
    !matches!(c, [Token::Dimension(v, _)] if *v < 0.0)
        && rabbithole_style::values::parse_length(c).is_some_and(|l| !l.is_auto() && !matches!(l, rabbithole_style::values::LengthValue::Percent(_)))
}

const BORDER_STYLES: [&str; 10] = ["none", "hidden", "dotted", "dashed", "solid", "double", "groove", "ridge", "inset", "outset"];

/// The border shorthands and `border-width|style|color`: invalid values are
/// dropped, colors get their canonical text. `None`: not one of them, or the
/// value is CSS-wide or has substitutions.
fn border_specified(name: &str, tokens: &[Token]) -> Option<Option<String>> {
    let sides = border_sides(name).is_some();
    if !sides && !matches!(name, "border-width" | "border-style" | "border-color") { return None; }
    let parts = rabbithole_style::values::components(tokens);
    let wide = matches!(parts.as_slice(), [c] if rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)));
    let substituted = tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if", "inherit"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")));
    if wide || substituted { return None; }
    if sides {
        let text = tokens_to_css(tokens);
        if border_parts(&text).is_none() { return Some(None); }
        // A math function in the width is serialized canonically (`calc(calc(10px))` is `calc(10px)`).
        if parts.iter().any(|c| line_width_length(c) && matches!(c.first(), Some(Token::Function(_)))) {
            let canonical: Vec<String> = parts.iter().map(|c| {
                if line_width_length(c) && matches!(c.first(), Some(Token::Function(_))) {
                    rabbithole_style::specified_math::specified("border-top-width", c, &tokens_to_css).flatten().unwrap_or_else(|| tokens_to_css(c))
                } else {
                    tokens_to_css(c)
                }
            }).collect();
            return Some(Some(canonical.join(" ")));
        }
        return Some(Some(text));
    }
    if parts.is_empty() || parts.len() > 4 { return Some(None); }
    let mut out = Vec::new();
    for c in parts {
        let ident = rabbithole_style::values::ident(c);
        let text = match name {
            "border-width" => (ident.as_deref().is_some_and(|k| matches!(k, "thin" | "medium" | "thick" | "hairline")) || line_width_length(c)).then(|| tokens_to_css(c)),
            "border-style" => ident.filter(|k| BORDER_STYLES.contains(&k.as_str())),
            _ => specified_color("color", c),
        };
        match text {
            Some(t) => out.push(t),
            None => return Some(None),
        }
    }
    Some(Some(out.join(" ")))
}

/// A border side's shorthand value (initial parts omitted).
fn border_side_css(parts: [&str; 3]) -> String {
    let initial = ["medium", "none", "currentcolor"];
    let kept: Vec<&str> = parts.iter().zip(initial).filter(|(v, i)| **v != *i).map(|(v, _)| *v).collect();
    if kept.is_empty() { "none".into() } else { kept.join(" ") }
}

fn css_wide(value: &str) -> bool { matches!(value,"inherit" | "initial" | "unset" | "revert" | "revert-layer" | "revert-rule") }

/// A value of `overflow-x` / `overflow-y` (`overlay` is a legacy alias of `auto`).
fn overflow_keyword(k: &str) -> bool { matches!(k, "visible" | "hidden" | "clip" | "scroll" | "auto" | "overlay") }

fn expand_place(name: &str, value: &str) -> Option<[(&'static str,String);2]> {
    let [align,justify] = paired_longhands(name)?;
    if css_wide(value) { return Some([(align,value.into()),(justify,value.into())]); }
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    let parts = rabbithole_style::values::components(&tokens);
    if name == "-webkit-text-stroke" {
        let (width, color) = ui::text_stroke(&tokens)?;
        return Some([(align, width.unwrap_or_else(|| "0px".into())), (justify, color.unwrap_or_else(|| "currentcolor".into()))]);
    }
    if name == "contain-intrinsic-size" {
        let (width, rest) = intrinsic_size_value(&parts)?;
        let height = match rest { [] => width.clone(), _ => match intrinsic_size_value(rest)? { (h, []) => h, _ => return None } };
        return Some([(align,width),(justify,height)]);
    }
    if name == "overflow" {
        let valid = |c: &[Token]| rabbithole_style::values::ident(c).filter(|k| overflow_keyword(k));
        let (x, y) = match parts.as_slice() { [a] => (valid(*a)?, valid(*a)?), [a, b] => (valid(*a)?, valid(*b)?), _ => return None };
        return Some([(align,x),(justify,y)]);
    }
    if name == "gap" {
        let row = gap_specified(parts.first()?)?;
        let column = match parts.as_slice() { [_] => row.clone(), [_, c] => gap_specified(c)?, _ => return None };
        return Some([(align,row),(justify,column)]);
    }
    if name == "position-try" {
        let (order,list) = rabbithole_style::props::anchor::TryOrder::shorthand(&parts)?;
        return Some([(align,order.css().into()), (justify,rabbithole_style::props::anchor::TryOption::list_css(&list,false))]);
    }
    let (a,b) = rabbithole_style::props::flex::specified_alignment_values(name,&parts)?;
    Some([(align,a),(justify,b?)])
}

const FLEX: [&str; 3] = ["flex-grow", "flex-shrink", "flex-basis"];

/// The `flex-direction` and `flex-wrap` values of a `flex-flow` value
/// (`<flex-direction> || <flex-wrap>`; each longhand at most once, an omitted
/// one takes its initial value). A CSS-wide keyword goes to both.
fn flex_flow_values(tokens: &[Token]) -> Option<[String; 2]> {
    let parts = rabbithole_style::values::components(tokens);
    if let [c] = parts.as_slice() {
        if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
            return Some([k.clone(), k]);
        }
    }
    if parts.is_empty() || parts.len() > 3 { return None; }
    let mut direction: Option<String> = None;
    let mut wrap: Vec<String> = Vec::new();
    // (The words of `<flex-wrap>` stand together.)
    let mut wrap_ended = false;
    for c in &parts {
        let k = rabbithole_style::values::ident(c)?;
        match k.as_str() {
            "row" | "row-reverse" | "column" | "column-reverse" => {
                if direction.replace(k).is_some() { return None; }
                wrap_ended = !wrap.is_empty();
            }
            "nowrap" | "wrap" | "wrap-reverse" | "balance" if !wrap_ended => wrap.push(k),
            _ => return None,
        }
    }
    let wrap = if wrap.is_empty() { "nowrap".to_string() } else { wrap.join(" ") };
    rabbithole_style::install_supports_validator();
    if rabbithole_style::cascade::supports_declaration("flex-wrap", &rabbithole_css::Tokenizer::tokenize(&wrap)) != Some(true) { return None; }
    let wrap = canonical_flex_wrap(wrap);
    Some([direction.unwrap_or_else(|| "row".into()), wrap])
}

/// The canonical form of a valid `flex-wrap` value: `wrap` is implied by
/// `balance`, which comes last.
fn canonical_flex_wrap(wrap: String) -> String {
    let words: Vec<&str> = wrap.split_ascii_whitespace().collect();
    if !words.contains(&"balance") {
        return wrap;
    }
    if words.contains(&"wrap-reverse") { "wrap-reverse balance" } else { "balance" }.to_string()
}

fn flex_component(name: &str, c: &[Token]) -> Option<String> {
    if name == "flex-basis" && matches!(c, [Token::Number(n, _)] if *n == 0.0) {
        return Some("0px".into());
    }
    if let Some(result) = rabbithole_style::specified_math::specified(name, c, &tokens_to_css) {
        return result;
    }
    Some(tokens_to_css(c).to_ascii_lowercase())
}

fn flex_values(tokens: &[Token]) -> Option<[String; 3]> {
    use rabbithole_style::props::flex;
    let parts = rabbithole_style::values::components(tokens);
    if let [c] = parts.as_slice() {
        if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
            return Some([k.clone(), k.clone(), k]);
        }
    }
    if rabbithole_style::specified_math::pending_substitution(tokens) { return None; }
    let parts = flex::split_flex(&parts)?;
    if parts.none { return Some(["0".into(), "0".into(), "auto".into()]); }
    let grow = match parts.grow { Some((c, _)) => flex_component(FLEX[0], c)?, None => "1".into() };
    let shrink = match parts.shrink { Some((c, _)) => flex_component(FLEX[1], c)?, None => "1".into() };
    let basis = match parts.basis {
        Some(c) if flex::valid_flex(FLEX[2], &[c]) => flex_component(FLEX[2], c)?,
        Some(_) => return None,
        None => "0%".into(),
    };
    Some([grow, shrink, basis])
}

fn specified_flex(name: &str, tokens: &[Token]) -> Option<String> {
    let parts = rabbithole_style::values::components(tokens);
    if let [c] = parts.as_slice() {
        if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
            return Some(k);
        }
    }
    if rabbithole_style::specified_math::pending_substitution(tokens) {
        return Some(tokens_to_css(tokens));
    }
    if name == "flex" {
        return Some(flex_values(tokens)?.join(" "));
    }
    if !rabbithole_style::props::flex::valid_flex(name, &parts) { return None; }
    flex_component(name, parts[0])
}

/// Rule declarations use the same shorthand parser as inline declarations.
pub(crate) fn cssom_expand_place(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm,args,0)?;
    let value = arg_str(realm,args,1)?;
    if name == "border-image" {
        if args.len() == 6 {
            let fields = (1..=5).map(|i| arg_str(realm, args, i)).collect::<JsResult<Vec<_>>>()?;
            return Ok(Value::str(&border_image::combine(std::array::from_fn(|i| fields[i].as_str()))));
        }
        let Some(values) = border_image::expand(&rabbithole_css::Tokenizer::tokenize(&value)) else { return Ok(Value::Null) };
        let items = BORDER_IMAGE.iter().zip(values).flat_map(|(name, value)| [Value::str(name), Value::str(&value)]).collect();
        return Ok(realm.new_array_value(items));
    }
    if let Some(group) = corner_groups::shorthand(&name) {
        let Some(values) = corners::expand(group, &rabbithole_css::Tokenizer::tokenize(&value)) else { return Ok(Value::Null) };
        let items = values.into_iter().flat_map(|(name, value)| [Value::str(name), Value::str(&value)]).collect();
        return Ok(realm.new_array_value(items));
    }
    if box_longhands(&name).is_some() {
        let Some(values) = expand_box(&name, &value) else { return Ok(Value::Null) };
        let items = values.into_iter().flat_map(|(name, value)| [Value::str(name), Value::str(&value)]).collect();
        return Ok(realm.new_array_value(items));
    }
    if name == "flex-flow" {
        let Some(values) = flex_flow_values(&rabbithole_css::Tokenizer::tokenize(&value)) else { return Ok(Value::Null) };
        let items = ["flex-direction", "flex-wrap"].iter().zip(values).flat_map(|(name, value)| [Value::str(name), Value::str(&value)]).collect();
        return Ok(realm.new_array_value(items));
    }
    if name == "flex" {
        let Some(values) = flex_values(&rabbithole_css::Tokenizer::tokenize(&value)) else { return Ok(Value::Null) };
        let items = FLEX.iter().zip(values).flat_map(|(name, value)| [Value::str(name), Value::str(&value)]).collect();
        return Ok(realm.new_array_value(items));
    }
    let Some([(a,av),(b,bv)]) = expand_place(&name,&value) else { return Ok(Value::Null) };
    Ok(realm.new_array_value(vec![Value::str(a),Value::str(&av),Value::str(b),Value::str(&bv)]))
}

/// The longhand values of a grid shorthand (CSS-wide keywords apply to
/// every longhand).
fn expand_grid(name: &str, value: &str) -> Option<Vec<(&'static str,String)>> {
    let longhands = rabbithole_style::props::grid_css::longhands(name)?;
    if css_wide(value) { return Some(longhands.iter().map(|l| (*l, value.to_string())).collect()); }
    rabbithole_style::props::grid_css::expand(name, &rabbithole_css::Tokenizer::tokenize(value))
}

const TRANSITION_LONGHANDS: [&str; 5] = ["transition-property", "transition-duration", "transition-timing-function", "transition-delay", "transition-behavior"];

/// The longhand values of the `transition` shorthand (comma-separated
/// lists in the order of [`TRANSITION_LONGHANDS`]). None for values kept as
/// written (variable references) or that do not parse.
fn expand_transition(name: &str, value: &str) -> Option<Vec<(&'static str, String)>> {
    if name != "transition" {
        return None;
    }
    if css_wide(value) {
        return Some(TRANSITION_LONGHANDS.iter().map(|l| (*l, value.to_string())).collect());
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    if tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        return None;
    }
    use rabbithole_style::props::anim_valid;
    let parts = rabbithole_style::values::components(&tokens);
    if anim_valid::valid("transition", &parts) != Some(true) {
        return None;
    }
    let mut cols: [Vec<String>; 5] = Default::default();
    for item in rabbithole_style::values::split_commas(&parts) {
        let (mut prop, mut dur, mut timing, mut delay, mut behavior) = ("all".to_string(), None, "ease".to_string(), "0s".to_string(), "normal".to_string());
        for c in item {
            if anim_valid::is_time(c) {
                if dur.is_none() { dur = Some(tokens_to_css(c)); } else { delay = tokens_to_css(c); }
            } else if anim_valid::is_easing(c) {
                timing = anim_valid::easing_css(c).unwrap_or_else(|| tokens_to_css(c));
            } else if matches!(rabbithole_style::values::ident(c).as_deref(), Some("normal" | "allow-discrete")) {
                behavior = tokens_to_css(c).to_ascii_lowercase();
            } else if let [Token::Ident(k)] = c {
                prop = if k.eq_ignore_ascii_case("all") || k.eq_ignore_ascii_case("none") { k.to_ascii_lowercase() } else { k.clone() };
            }
        }
        for (col, v) in cols.iter_mut().zip([prop, dur.unwrap_or_else(|| "0s".into()), timing, delay, behavior]) {
            col.push(v);
        }
    }
    Some(TRANSITION_LONGHANDS.iter().copied().zip(cols.into_iter().map(|c| c.join(", "))).collect())
}

/// The `transition` shorthand from its five longhand lists: per item the
/// shortest form (`<property> <duration> <easing> <delay> <behavior>` with
/// initial values left out). None when the lists differ in length.
fn combine_transition(values: &[&str]) -> Option<String> {
    if values.iter().any(|v| css_wide(v)) {
        return values.iter().all(|v| *v == values[0]).then(|| values[0].to_string());
    }
    let lists: Vec<Vec<String>> = values
        .iter()
        .map(|v| {
            let tokens = rabbithole_css::Tokenizer::tokenize(v);
            let parts = rabbithole_style::values::components(&tokens);
            rabbithole_style::values::split_commas(&parts).iter().map(|item| item.iter().map(|c| tokens_to_css(c)).collect::<Vec<_>>().join(" ")).collect()
        })
        .collect();
    let n = lists[0].len();
    if lists.iter().any(|l| l.len() != n) {
        return None;
    }
    let items: Vec<String> = (0..n)
        .map(|i| {
            let (prop, dur, timing, delay, behavior) = (&lists[0][i], &lists[1][i], &lists[2][i], &lists[3][i], &lists[4][i]);
            let mut parts: Vec<&str> = Vec::new();
            if prop != "all" { parts.push(prop); }
            if dur != "0s" || delay != "0s" { parts.push(dur); }
            if timing != "ease" { parts.push(timing); }
            if delay != "0s" { parts.push(delay); }
            if behavior != "normal" { parts.push(behavior); }
            if parts.is_empty() { "all".to_string() } else { parts.join(" ") }
        })
        .collect();
    Some(items.join(", "))
}

fn offset_ctx() -> rabbithole_style::values::LengthContext {
    rabbithole_style::values::LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 8.0, ex: 8.0, ic: 16.0, lh: 19.2 }
}

/// The longhands of an `offset` shorthand value, each in its canonical
/// form (the ones it omits at their initial values).
fn expand_offset(value: &str) -> Option<Vec<(&'static str, String)>> {
    use rabbithole_style::props::motion::OFFSET_LONGHANDS;
    if css_wide(value) {
        return Some(OFFSET_LONGHANDS.iter().map(|(k, _)| (*k, value.to_string())).collect());
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    if tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)))) {
        return None;
    }
    let parts = rabbithole_style::values::components(&tokens);
    let split = rabbithole_style::props::motion::split_offset(&parts, &offset_ctx())?;
    let join = |p: &[&[Token]]| p.iter().map(|c| tokens_to_css(c)).collect::<Vec<_>>().join(" ");
    let mut out = Vec::new();
    for (name, initial) in OFFSET_LONGHANDS {
        let given = match name {
            "offset-position" => split.position,
            "offset-path" => split.path,
            "offset-distance" => split.distance,
            "offset-rotate" => split.rotate,
            _ => split.anchor,
        };
        let text = if given.is_empty() { initial.to_string() } else { join(given) };
        out.push((name, specified_value(name, &rabbithole_css::Tokenizer::tokenize(&text))?));
    }
    Some(out)
}

/// `offset` from its longhands.
fn offset_shorthand(get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    use rabbithole_style::props::motion::OFFSET_LONGHANDS;
    let v: Vec<String> = OFFSET_LONGHANDS.iter().map(|(k, _)| get(k)).collect::<Option<_>>()?;
    if v.iter().any(|x| css_wide(x)) {
        return v.iter().all(|x| *x == v[0]).then(|| v[0].clone());
    }
    let (position, path, distance, rotate, anchor) = (&v[0], &v[1], &v[2], &v[3], &v[4]);
    let mut parts: Vec<&str> = Vec::new();
    if position != "normal" {
        parts.push(position);
    }
    // (`auto` with any zero angle is the initial value.)
    let rotate_default = rotate == "auto" || rotate.strip_prefix("auto ").is_some_and(|a| a.trim_end_matches(|c: char| c.is_ascii_alphabetic()) == "0");
    if path != "none" || distance != "0px" || !rotate_default {
        parts.push(path);
    }
    if distance != "0px" {
        parts.push(distance);
    }
    if !rotate_default {
        parts.push(rotate);
    }
    let mut out = if parts.is_empty() { "none".to_string() } else { parts.join(" ") };
    if anchor != "auto" {
        out.push_str(" / ");
        out.push_str(anchor);
    }
    Some(out)
}

/// Whether the `all` shorthand sets `name`: every property except
/// `direction`, `unicode-bidi` and custom properties (CSS Cascade §3.2).
fn covered_by_all(name: &str) -> bool {
    !name.starts_with("--") && name != "direction" && name != "unicode-bidi"
}

impl DeclList {
    /// The `all` declaration and its priority, if the block has one.
    fn all(&self) -> Option<(&str, bool)> {
        self.items.iter().find(|(k, _, _)| k == "all").map(|(_, v, imp)| (v.as_str(), *imp))
    }

    fn push(&mut self, name: String, value: String, important: bool) {
        if name == "all" {
            // `all` replaces what it sets (but important declarations only
            // when it is important too).
            if !important && self.all().is_some_and(|(_, imp)| imp) { return; }
            self.items.retain(|(k, _, imp)| !covered_by_all(k) || (*imp && !important && k != "all"));
            self.items.push((name, value, important));
            return;
        }
        self.push_property(name, value, important);
        // A declaration that only repeats `all` adds nothing to it.
        if let Some((all, imp)) = self.all().map(|(v, imp)| (v.to_string(), imp)) {
            self.items.retain(|(k, v, i)| k == "all" || !covered_by_all(k) || *v != all || *i != imp);
        }
    }

    fn push_property(&mut self, name: String, value: String, important: bool) {
        // (Kept under its own name only while it waits for substitution.)
        if let Some(longhand) = page_break_longhand(&name) {
            let tokens = rabbithole_css::Tokenizer::tokenize(&value);
            if !rabbithole_style::specified_math::pending_substitution(&tokens) {
                if let Some(value) = page_break_value(&name, &value) {
                    self.items.retain(|(n, _, _)| n != &name);
                    self.push_property(longhand.into(), value, important);
                }
                return;
            }
        }
        // Setting line-clamp replaces what its longhands said (CSS Overflow 4 §4).
        if name == "line-clamp" || name == "-webkit-line-clamp" {
            self.items.retain(|(n, _, i)| (*i && !important) || n == &name
                || !matches!(n.as_str(), "line-clamp" | "-webkit-line-clamp" | "max-lines" | "continue" | "block-ellipsis"));
        }
        if name == "marker" {
            for longhand in rabbithole_style::cascade::MARKER_LONGHANDS {
                self.items.push((longhand.into(), value.clone(), important));
            }
            return;
        }
        if let Some(group) = corner_groups::shorthand(&name) {
            if let Some(fields) = corners::expand(group, &rabbithole_css::Tokenizer::tokenize(&value)) {
                for (k, v) in fields {
                    if !important && self.direct(k).is_some_and(|(_, i)| i) { continue; }
                    self.items.retain(|(n, _, _)| n != k);
                    self.items.push((k.into(), v, important));
                }
                return;
            }
        }
        if name == "border-image" {
            if let Some(values) = border_image::expand(&rabbithole_css::Tokenizer::tokenize(&value)) {
                for (k, v) in BORDER_IMAGE.into_iter().zip(values) {
                    if !important && self.direct(k).is_some_and(|(_, i)| i) { continue; }
                    self.items.retain(|(n, _, _)| n != k);
                    self.items.push((k.into(), v, important));
                }
                return;
            }
        }
        if name == "flex" {
            if let Some(values) = flex_values(&rabbithole_css::Tokenizer::tokenize(&value)) {
                self.items.retain(|(n, _, _)| n != "flex" && !FLEX.contains(&n.as_str()));
                self.items.extend(FLEX.into_iter().zip(values).map(|(k, v)| (k.into(), v, important)));
                return;
            }
        }
        if name == "text-box" {
            let values = if css_wide(&value) {
                Some((value.clone(), value.clone()))
            } else {
                let tokens = rabbithole_css::Tokenizer::tokenize(&value);
                rabbithole_style::props::keyword_props::text_box_values(&rabbithole_style::values::components(&tokens))
            };
            if let Some((trim, edge)) = values {
                self.items.retain(|(n, _, _)| n != "text-box" && n != "text-box-trim" && n != "text-box-edge");
                self.items.push(("text-box-trim".into(), trim, important));
                self.items.push(("text-box-edge".into(), edge, important));
                return;
            }
        }
        if name == "flex-flow" {
            if let Some(values) = flex_flow_values(&rabbithole_css::Tokenizer::tokenize(&value)) {
                self.items.retain(|(n, _, _)| n != "flex-flow" && n != "flex-direction" && n != "flex-wrap");
                self.items.extend(["flex-direction", "flex-wrap"].into_iter().zip(values).map(|(k, v)| (k.into(), v, important)));
                return;
            }
        }
        if name == "offset" {
            if let Some(longhands) = expand_offset(&value) {
                for (k, v) in longhands {
                    self.items.retain(|(n, _, _)| n != k);
                    self.items.push((k.into(), v, important));
                }
                return;
            }
        }
        if background::is_longhand_of_shorthand(&name) {
            // A CSS-wide `background` becomes its longhands, so one of them
            // can be set apart from the rest.
            if let Some(at) = self.items.iter().position(|(n, v, _)| n == "background" && css_wide(v)) {
                let (_, wide, imp) = self.items.remove(at);
                for k in background::LONGHANDS {
                    self.items.push((k.into(), wide.clone(), imp));
                }
            }
        }
        if let Some(longhands) = mask::expand(&name, &value).or_else(|| background::expand(&name, &value)) {
            self.items.retain(|(n, _, _)| n != &name);
            for (k, v) in longhands {
                self.items.retain(|(n, _, _)| n != k);
                self.items.push((k.into(), v, important));
            }
            return;
        }
        if let Some(longhands) = expand_transition(&name, &value) {
            for (k, v) in longhands {
                self.items.retain(|(n, _, _)| n != k);
                self.items.push((k.into(), v, important));
            }
        } else if let Some(longhands) = expand_place(&name,&value) {
            self.items.extend(longhands.into_iter().map(|(k,v)| (k.into(),v,important)));
        } else if let Some(sides) = border_sides(&name) {
            let parts = if css_wide(&value) { Some([value.clone(), value.clone(), value.clone()]) } else { border_parts(&value) };
            match parts {
                Some(parts) => {
                    for side in sides {
                        for (k, v) in side.iter().zip(parts.iter()) {
                            self.items.retain(|(n,_,_)| n != k);
                            self.items.push(((*k).into(), v.clone(), important));
                        }
                    }
                    // `border` also resets the image of the border.
                    if name == "border" {
                        let initial = border_image::initial();
                        for (k, v) in BORDER_IMAGE.into_iter().zip(initial) {
                            self.items.retain(|(n, _, _)| n != k);
                            self.items.push((k.into(), if css_wide(&value) { value.clone() } else { v.into() }, important));
                        }
                    }
                }
                None => self.items.push((name,value,important)),
            }
        } else if let Some(longhands) = generated::expand_list(&name, &value) {
            for (k, v) in longhands {
                self.items.retain(|(n, _, _)| n != k);
                self.items.push((k.into(), v, important));
            }
        } else if let Some(longhands) = expand_box(&name,&value) {
            for (k,v) in longhands {
                self.items.retain(|(n,_,_)| n != k);
                self.items.push((k.into(),v,important));
            }
        } else if let Some(longhands) = expand_grid(&name,&value) {
            for (k,v) in longhands {
                self.items.retain(|(n,_,_)| n != k);
                self.items.push((k.into(),v,important));
            }
        } else if let Some(longhands) = trigger::expand(&name,&value) {
            for (k,v) in longhands {
                self.items.retain(|(n,_,_)| n != k);
                self.items.push((k.into(),v,important));
            }
        } else if let Some(longhands) = gaps::expand(&name,&value) {
            for (k,v) in longhands {
                self.items.retain(|(n,_,_)| n != k);
                self.items.push((k.into(),v,important));
            }
        } else if let Some(longhands) = timeline::expand(&name,&value) {
            for (k,v) in longhands {
                self.items.retain(|(n,_,_)| n != k);
                self.items.push((k.into(),v,important));
            }
        } else {
            // `word-wrap` and `overflow-wrap` are one property: the later
            // declaration replaces the earlier one (unless that is important).
            if name == "overflow-wrap" {
                if !important && self.direct(&name).is_some_and(|(_, i)| i) { return; }
                self.items.retain(|(n, _, _)| n != "overflow-wrap");
            }
            self.items.push((name,value,important));
        }
    }

    /// A grid shorthand from its longhands, when they can form one.
    fn grid_shorthand(&self, prop: &str) -> Option<(String,bool)> {
        let longhands = rabbithole_style::props::grid_css::longhands(prop)?;
        let values: Vec<(&str,bool)> = longhands.iter().map(|l| self.direct(l)).collect::<Option<_>>()?;
        let important = values[0].1;
        if values.iter().any(|(_,imp)| *imp != important) { return None; }
        if values.iter().any(|(v,_)| css_wide(v)) {
            return values.iter().all(|(v,_)| *v == values[0].0).then(|| (values[0].0.to_string(),important));
        }
        let get = |name: &str| longhands.iter().position(|l| *l == name).map(|i| values[i].0.to_string());
        rabbithole_style::props::grid_css::shorthand(prop, &get).map(|v| (v,important))
    }

    /// A border shorthand from its longhands, when its sides agree.
    fn border_shorthand(&self, prop: &str) -> Option<(String,bool)> {
        let sides = border_sides(prop)?;
        let mut first: Option<[&str; 3]> = None;
        let mut important = None;
        for side in &sides {
            let mut parts = [""; 3];
            for (i, k) in side.iter().enumerate() {
                let (v, imp) = self.direct(k)?;
                if *important.get_or_insert(imp) != imp { return None; }
                parts[i] = v;
            }
            match first {
                None => first = Some(parts),
                Some(f) if f == parts => {}
                Some(_) => return None,
            }
        }
        let parts = first?;
        // `border` covers the border image too: it only serializes while that is initial.
        if prop == "border" {
            let initial = border_image::initial();
            for (k, i) in BORDER_IMAGE.into_iter().zip(initial) {
                match self.direct(k) {
                    Some((v, _)) if css_wide(v) && parts.iter().all(|p| *p == v) => {}
                    Some((v, _)) if v == i => {}
                    Some(_) => return None,
                    None => {}
                }
            }
        }
        if parts.iter().any(|v| css_wide(v)) {
            return parts.iter().all(|v| *v == parts[0]).then(|| (parts[0].to_string(), important.unwrap_or(false)));
        }
        Some((border_side_css(parts), important.unwrap_or(false)))
    }

    /// A box shorthand from its longhands, when they can form one.
    fn box_shorthand(&self, prop: &str) -> Option<(String,bool)> {
        let longhands = box_longhands(prop)?;
        let values: Vec<(&str,bool)> = longhands.iter().map(|l| self.direct(l)).collect::<Option<_>>()?;
        let important = values[0].1;
        if values.iter().any(|(_,imp)| *imp != important) { return None; }
        let texts: Vec<&str> = values.iter().map(|(v,_)| *v).collect();
        combine_box(&texts).map(|v| (v,important))
    }

    /// `background` / `background-position` from their longhands, when all
    /// are set alike.
    fn background_shorthand(&self, prop: &str) -> Option<(String, bool)> {
        let names: &[&str] = if prop == "background" { &background::LONGHANDS } else { &["background-position-x", "background-position-y"] };
        let values: Vec<(&str, bool)> = names.iter().map(|l| self.direct(l)).collect::<Option<_>>()?;
        let important = values[0].1;
        if values.iter().any(|(_, imp)| *imp != important) {
            return None;
        }
        if values.iter().any(|(v, _)| css_wide(v)) {
            return values.iter().all(|(v, _)| *v == values[0].0).then(|| (values[0].0.to_string(), important));
        }
        // A `random()` is drawn per declaration: a shorthand written from the
        // longhands would draw again, so they stay apart.
        if values.iter().any(|(v, _)| v.to_ascii_lowercase().contains("random(")) {
            return None;
        }
        let text = if prop == "background" {
            background::combine(&|k| self.direct(k).map(|(v, _)| v.to_string()))
        } else {
            background::combine_position(values[0].0, values[1].0)
        };
        text.map(|v| (v, important))
    }

    /// `mask` from its longhands, when all are set alike.
    fn mask_shorthand(&self) -> Option<(String, bool)> {
        let important = self.direct(mask::LONGHANDS[0])?.1;
        if mask::LONGHANDS.iter().any(|l| self.direct(l).is_none_or(|(_, imp)| imp != important)) {
            return None;
        }
        mask::combine(&|k| self.direct(k).map(|(v, _)| v.to_string())).map(|v| (v, important))
    }

    /// The `transition` shorthand from its longhands, when all five are set
    /// alike.
    fn transition_shorthand(&self) -> Option<(String, bool)> {
        let values: Vec<(&str, bool)> = TRANSITION_LONGHANDS.iter().map(|l| self.direct(l)).collect::<Option<_>>()?;
        let important = values[0].1;
        if values.iter().any(|(_, imp)| *imp != important) {
            return None;
        }
        let texts: Vec<&str> = values.iter().map(|(v, _)| *v).collect();
        combine_transition(&texts).map(|v| (v, important))
    }

    /// A gap decoration shorthand from its longhands, when they can form one.
    fn gap_shorthand(&self, prop: &str) -> Option<(String,bool)> {
        if !gaps::handles(prop) || rabbithole_style::props::gaps::is_longhand(prop) { return None; }
        let longhands = rabbithole_style::props::gaps::longhands(prop)?;
        let important = self.direct(longhands[0])?.1;
        if longhands.iter().any(|l| self.direct(l).is_none_or(|(_,imp)| imp != important)) { return None; }
        gaps::shorthand(prop, &|l| self.direct(l).map(|(v,_)| v.to_string())).map(|v| (v,important))
    }

    /// A trigger shorthand from its longhands, when they can form one.
    fn trigger_shorthand(&self, prop: &str) -> Option<(String,bool)> {
        let longhands = trigger::shorthand_longhands(prop)?;
        let important = self.direct(longhands[0])?.1;
        if longhands.iter().any(|l| self.direct(l).is_none_or(|(_,imp)| imp != important)) { return None; }
        trigger::shorthand(prop, &|l| self.direct(l).map(|(v,_)| v.to_string())).map(|v| (v,important))
    }

    /// A scroll-driven animation (or `animation`) shorthand from its
    /// longhands, when they can form one.
    fn timeline_shorthand(&self, prop: &str) -> Option<(String,bool)> {
        let longhands = timeline::longhands(prop)?;
        let important = self.direct(longhands[0])?.1;
        if longhands.iter().any(|l| self.direct(l).is_none_or(|(_,imp)| imp != important)) { return None; }
        timeline::shorthand(prop, &|l| self.direct(l).map(|(v,_)| v.to_string())).map(|v| (v,important))
    }

    /// A simple shorthand (overflow, outline, list-style) from its longhands.
    fn simple_shorthand(&self, prop: &str) -> Option<(String,bool)> {
        let longhands = simple_longhands(prop)?;
        let values: Vec<(&str,bool)> = longhands.iter().map(|(l,_)| self.direct(l)).collect::<Option<_>>()?;
        let important = values[0].1;
        if values.iter().any(|(_,imp)| *imp != important) { return None; }
        if prop == "marker" {
            let first = values[0].0;
            return values.iter().all(|(v, _)| *v == first).then(|| (first.into(), important));
        }
        if values.iter().any(|(v,_)| css_wide(v) || v.contains("var(")) {
            let first = values[0].0;
            return (css_wide(first) && values.iter().all(|(v,_)| *v == first)).then(|| (first.to_string(), important));
        }
        let text = if prop == "border-image" {
            border_image::combine(std::array::from_fn(|i| values[i].0))
        } else if prop == "list-style" {
            generated::list_shorthand(values[0].0, values[1].0, values[2].0)
        } else if prop == "text-box" {
            rabbithole_style::props::keyword_props::text_box_text(values[0].0, values[1].0)
        } else if prop == "overflow" {
            if values[0].0 == values[1].0 { values[0].0.to_string() } else { format!("{} {}", values[0].0, values[1].0) }
        } else {
            let mut parts: Vec<&str> = Vec::new();
            for ((v,_),(_,initial)) in values.iter().zip(longhands) {
                if initial.is_some_and(|i| i.eq_ignore_ascii_case(v)) { continue; }
                parts.push(v);
            }
            if parts.is_empty() {
                let initial = if prop == "-webkit-text-stroke" || prop == "flex-flow" { 0 } else { 1 };
                parts.push(values[initial].0);
            }
            parts.join(" ")
        };
        Some((text, important))
    }

    /// The declared value of `prop`: its own declaration, else `all`'s.
    fn direct(&self, prop: &str) -> Option<(&str,bool)> {
        self.own_declaration(prop).or_else(|| self.all().filter(|_| covered_by_all(prop)))
    }

    fn own_declaration(&self, prop: &str) -> Option<(&str,bool)> {
        self.items.iter().rev().filter(|(k,_,_)| k==prop)
            .find(|(_,_,imp)| *imp).or_else(|| self.items.iter().rev().find(|(k,_,_)| k==prop))
            .map(|(_,v,imp)| (v.as_str(),*imp))
    }

    fn value(&self, prop: &str) -> (String,bool) {
        if let Some(longhand) = page_break_longhand(prop) {
            return match (self.direct(prop), self.direct(longhand)) {
                (Some((v, imp)), _) => (v.to_string(), imp),
                (None, Some((v, imp))) => (page_break_reading(prop, v), imp),
                (None, None) => (String::new(), false),
            };
        }
        // A longhand declared after `font` that the shorthand cannot
        // express (or a CSS-wide keyword) leaves no `font` serialization.
        if prop == "font" {
            if let Some(at) = self.items.iter().rposition(|(n, _, _)| n == "font") {
                if self.items[at + 1..].iter().any(|(n, v, _)| fonts::blocks_shorthand(n, v)) {
                    return (String::new(), false);
                }
            }
        }
        // A `font-stretch` declared after `font` shows up in it (keywords only).
        if prop == "font" {
            if let (Some((font, imp)), Some(at)) = (self.direct("font"), self.items.iter().rposition(|(n, _, _)| n == "font")) {
                if let Some((_, w, _)) = self.items[at + 1..].iter().rev().find(|(n, _, _)| n == "font-stretch") {
                    let w = w.trim().to_ascii_lowercase();
                    let percent = w.strip_suffix('%').and_then(|p| p.trim().parse::<f32>().ok());
                    let keyword = match (w.as_str(), percent) {
                        ("normal", _) => Some(None),
                        (k, None) if rabbithole_style::values::font_stretch_keyword(k).is_some() => Some(Some(k.to_string())),
                        (_, Some(p)) => fonts::stretch_keyword_of(p).map(|k| if k == "normal" { None } else { Some(k.to_string()) }),
                        _ => None,
                    };
                    return match keyword.and_then(|k| fonts::font_with_stretch(font, k.as_deref())) {
                        Some(text) => (text, imp),
                        None => (String::new(), false),
                    };
                }
            }
        }
        let all = self.all();
        if let Some((v, imp)) = all {
            let others = self.items.iter().any(|(k, _, _)| k != "all" && covered_by_all(k));
            // `all` itself has a value only while nothing it sets says
            // otherwise; alone it sets every property, shorthands included.
            if prop == "all" && others {
                return (String::new(), false);
            }
            if covered_by_all(prop) && !others {
                return (v.into(), imp);
            }
        }
        let shorthand = all.is_some() && (simple_longhands(prop).is_some() || box_longhands(prop).is_some() || border_sides(prop).is_some() || paired_longhands(prop).is_some());
        if let Some((v,imp)) = if shorthand { self.own_declaration(prop) } else { self.direct(prop) } {
            if keeps_source_text(prop, v) {
                if let Some(serialized) = specified_color(prop, &rabbithole_css::Tokenizer::tokenize(v)) { return (serialized,imp); }
            }
            return (v.into(),imp);
        }
        if let Some(group) = corner_groups::shorthand(prop) {
            return corners::value(self, group).unwrap_or_default();
        }
        if rabbithole_style::props::grid_css::longhands(prop).is_some() {
            return self.grid_shorthand(prop).unwrap_or_default();
        }
        if prop == "transition" {
            return self.transition_shorthand().unwrap_or_default();
        }
        if prop == "background" || prop == "background-position" {
            return self.background_shorthand(prop).unwrap_or_default();
        }
        if prop == "mask" && self.direct("mask").is_none() {
            return self.mask_shorthand().unwrap_or_default();
        }
        if prop == "offset" {
            let important = self.direct("offset-path").map(|(_, imp)| imp);
            if let Some(imp) = important {
                let same = rabbithole_style::props::motion::OFFSET_LONGHANDS.iter().all(|(k, _)| self.direct(k).is_some_and(|(_, i)| i == imp));
                if same {
                    if let Some(v) = offset_shorthand(&|k| self.direct(k).map(|(v, _)| v.to_string())) { return (v, imp); }
                }
            }
        }
        if let Some(shorthand) = self.box_shorthand(prop) {
            return shorthand;
        }
        if let Some(shorthand) = self.border_shorthand(prop) {
            return shorthand;
        }
        if let Some(shorthand) = self.gap_shorthand(prop) {
            return shorthand;
        }
        if let Some(shorthand) = self.trigger_shorthand(prop) {
            return shorthand;
        }
        if let Some(shorthand) = self.timeline_shorthand(prop) {
            return shorthand;
        }
        if let Some(shorthand) = self.simple_shorthand(prop) {
            return shorthand;
        }
        if let Some([a,b]) = paired_longhands(prop) {
            if let (Some((a,pa)),Some((b,pb))) = (self.direct(a),self.direct(b)) {
                if pa==pb {
                    if prop == "position-try" && a == "normal" && !css_wide(b) { return (b.into(),pa); }
                    if a==b { return (a.into(),pa); }
                    if !css_wide(a) && !css_wide(b) { return (format!("{a} {b}"),pa); }
                }
            }
        }
        (String::new(),false)
    }

    fn css_text(&self) -> String {
        let mut out = String::new();
        let mut items = self.items.iter().peekable();
        // Longhands already serialized through their box shorthand.
        let mut done: Vec<&str> = Vec::new();
        while let Some((name,value,important)) = items.next() {
            let mut property = name.as_str();
            let mut text = value.clone();
            if done.contains(&property) {
                continue;
            }
            let at = self.items.len() - items.len() - 1;
            if let Some((short, count, v)) = corners::contiguous(&self.items[at..]) {
                for _ in 1..count { items.next(); }
                if !out.is_empty() { out.push(' '); }
                out.push_str(short);
                out.push_str(": ");
                out.push_str(&v);
                if *important { out.push_str(" !important"); }
                out.push(';');
                continue;
            }
            // Border longhands: the whole border, else their side's
            // shorthand, when complete.
            if property.starts_with("border-") && (property.ends_with("-width") || property.ends_with("-style") || property.ends_with("-color")) {
                let side = ["border-top", "border-right", "border-bottom", "border-left", "border-block-start", "border-block-end", "border-inline-start", "border-inline-end"]
                    .into_iter().find(|s| border_sides(s).is_some_and(|v| v[0].contains(&property)));
                let candidates = ["border"].into_iter().chain(side);
                let mut emitted = false;
                for shorthand in candidates {
                    if !border_sides(shorthand).is_some_and(|v| v.iter().any(|s| s.contains(&property))) { continue; }
                    if let Some((v,_)) = self.border_shorthand(shorthand).filter(|(_,imp)| imp == important) {
                        for side in border_sides(shorthand).unwrap_or_default() { done.extend(side.iter().copied()); }
                        if shorthand == "border" { done.extend(BORDER_IMAGE); }
                        if !out.is_empty() { out.push(' '); }
                        out.push_str(shorthand);
                        out.push_str(": "); out.push_str(&v);
                        if *important { out.push_str(" !important"); }
                        out.push(';');
                        emitted = true;
                        break;
                    }
                }
                if emitted { continue; }
            }
            if gaps::handles(property) && (property.ends_with("-width") || property.ends_with("-style") || property.ends_with("-color")) {
                let axis = if property.starts_with("row-") { "row-rule" } else { "column-rule" };
                let mut emitted = false;
                for shorthand in ["rule", axis] {
                    if let Some((v,_)) = self.gap_shorthand(shorthand).filter(|(_,imp)| imp == important) {
                        done.extend(rabbithole_style::props::gaps::longhands(shorthand).unwrap_or_default());
                        if !out.is_empty() { out.push(' '); }
                        out.push_str(shorthand);
                        out.push_str(": "); out.push_str(&v);
                        if *important { out.push_str(" !important"); }
                        out.push(';');
                        emitted = true;
                        break;
                    }
                }
                if emitted { continue; }
            }
            if property == "row-gap" || property == "column-gap" {
                if let (Some((row, row_important)), Some((column, column_important))) = (self.direct("row-gap"), self.direct("column-gap")) {
                    // A substitution or a CSS-wide keyword stands for the
                    // whole shorthand only when both longhands share it.
                    let opaque = |v: &str| v.contains("var(") || matches!(v, "initial" | "inherit" | "unset" | "revert" | "revert-layer");
                    if row_important == *important && column_important == *important && (row == column && !row.contains("var(") || !opaque(row) && !opaque(column)) {
                        done.extend(["row-gap", "column-gap"]);
                        if !out.is_empty() { out.push(' '); }
                        out.push_str("gap: ");
                        out.push_str(row);
                        if row != column { out.push(' '); out.push_str(column); }
                        if *important { out.push_str(" !important"); }
                        out.push(';');
                        continue;
                    }
                }
            }
            let mut emitted = false;
            for shorthand in timeline::shorthands_of(property) {
                if let Some((v,_)) = self.timeline_shorthand(shorthand).filter(|(_,imp)| imp == important) {
                    done.extend(timeline::longhands(shorthand).unwrap_or(&[]).iter().copied());
                    if !out.is_empty() { out.push(' '); }
                    out.push_str(shorthand);
                    out.push_str(": "); out.push_str(&v);
                    if *important { out.push_str(" !important"); }
                    out.push(';');
                    emitted = true;
                    break;
                }
            }
            if emitted { continue; }
            if background::is_longhand_of_shorthand(property) {
                let candidates: &[(&str, &[&str])] = &[
                    ("background", &background::LONGHANDS),
                    ("background-position", &["background-position-x", "background-position-y"]),
                ];
                let mut emitted = false;
                for (shorthand, longhands) in candidates {
                    if !longhands.contains(&property) { continue; }
                    if let Some((v, _)) = self.background_shorthand(shorthand).filter(|(_, imp)| imp == important) {
                        if v.is_empty() { continue; }
                        done.extend(longhands.iter().copied());
                        if !out.is_empty() { out.push(' '); }
                        out.push_str(shorthand);
                        out.push_str(": "); out.push_str(&v);
                        if *important { out.push_str(" !important"); }
                        out.push(';');
                        emitted = true;
                        break;
                    }
                }
                if emitted { continue; }
            }
            if mask::LONGHANDS.contains(&property) {
                if let Some((v, _)) = self.mask_shorthand().filter(|(v, imp)| imp == important && !v.is_empty()) {
                    done.extend(mask::LONGHANDS);
                    if !out.is_empty() { out.push(' '); }
                    out.push_str("mask: "); out.push_str(&v);
                    if *important { out.push_str(" !important"); }
                    out.push(';');
                    continue;
                }
            }
            if TRANSITION_LONGHANDS.contains(&property) {
                if let Some((v, _)) = self.transition_shorthand().filter(|(_, imp)| imp == important) {
                    done.extend(TRANSITION_LONGHANDS);
                    if !out.is_empty() { out.push(' '); }
                    out.push_str("transition: "); out.push_str(&v);
                    if *important { out.push_str(" !important"); }
                    out.push(';');
                    continue;
                }
            }
            if let Some(shorthand) = simple_shorthand_of(property) {
                if let Some((v,_)) = self.simple_shorthand(shorthand).filter(|(_,imp)| imp == important) {
                    done.extend(simple_longhands(shorthand).unwrap_or(&[]).iter().map(|(n,_)| *n));
                    if !out.is_empty() { out.push(' '); }
                    out.push_str(shorthand);
                    out.push_str(": "); out.push_str(&v);
                    if *important { out.push_str(" !important"); }
                    out.push(';');
                    continue;
                }
            }
            if rabbithole_style::props::motion::OFFSET_LONGHANDS.iter().any(|(l, _)| *l == property) {
                let all = rabbithole_style::props::motion::OFFSET_LONGHANDS.iter().all(|(k, _)| self.direct(k).is_some_and(|(_, i)| i == *important));
                if all {
                    if let Some(v) = offset_shorthand(&|k| self.direct(k).map(|(v, _)| v.to_string())) {
                        done.extend(rabbithole_style::props::motion::OFFSET_LONGHANDS.iter().map(|(k, _)| *k));
                        if !out.is_empty() { out.push(' '); }
                        out.push_str("offset: "); out.push_str(&v);
                        if *important { out.push_str(" !important"); }
                        out.push(';');
                        continue;
                    }
                }
            }
            if let Some(shorthand) = box_shorthand_of(property) {
                if let Some((v,_)) = self.box_shorthand(shorthand).filter(|(_,imp)| imp == important) {
                    done.extend(box_longhands(shorthand).unwrap_or(&[]).iter().copied());
                    property = shorthand;
                    text = v;
                    if !out.is_empty() { out.push(' '); }
                    out.push_str(property);
                    out.push_str(": "); out.push_str(&text);
                    if *important { out.push_str(" !important"); }
                    out.push(';');
                    continue;
                }
            }
            if let Some((next,other,priority)) = items.peek() {
                let shorthand = match (property,next.as_str()) {
                    ("position-try-order","position-try-fallbacks") => Some("position-try"),
                    ("overflow-x","overflow-y") => Some("overflow"),
                    ("align-items","justify-items") => Some("place-items"),
                    ("align-self","justify-self") => Some("place-self"),
                    ("align-content","justify-content") => Some("place-content"),
                    _ => None,
                };
                if let Some(shorthand) = shorthand.filter(|_| important==priority && (value==other || (!css_wide(value) && !css_wide(other)))) {
                    property = shorthand;
                    if shorthand == "position-try" && value == "normal" { text = other.clone(); }
                    else if value != other { text.push(' '); text.push_str(other); }
                    items.next();
                }
            }
            if !out.is_empty() { out.push(' '); }
            if property.starts_with("--") { push_escaped_ident(&mut out, property) } else { out.push_str(property) }
            out.push_str(": "); out.push_str(&text);
            if *important { out.push_str(" !important"); }
            out.push(';');
        }
        out
    }

    fn remove(&mut self, prop: &str) {
        if self.typed != 0 { self.typed &= !typed_bit(prop); }
        if prop == "all" {
            self.items.retain(|(k, _, _)| !covered_by_all(k));
            return;
        }
        if let Some(longhand) = page_break_longhand(prop) {
            self.items.retain(|(k, _, _)| k != prop && k != longhand);
            return;
        }
        if let Some(group) = corner_groups::shorthand(prop) {
            self.items.retain(|(k, _, _)| k != prop && !group.longhands().any(|name| name == k));
            return;
        }
        if prop == "background" || prop == "background-position" {
            let longhands: &[&str] = if prop == "background" { &background::LONGHANDS } else { &["background-position-x", "background-position-y"] };
            self.items.retain(|(k, _, _)| k != prop && !longhands.contains(&k.as_str()));
            return;
        }
        if prop == "mask" {
            self.items.retain(|(k, _, _)| k != prop && !mask::LONGHANDS.contains(&k.as_str()));
            return;
        }
        if prop == "offset" {
            self.items.retain(|(k, _, _)| k != "offset" && !rabbithole_style::props::motion::OFFSET_LONGHANDS.iter().any(|(l, _)| l == k));
            return;
        }
        let longhands = paired_longhands(prop);
        let grid = rabbithole_style::props::grid_css::longhands(prop);
        let sides = box_longhands(prop);
        let border = border_sides(prop);
        let simple = simple_longhands(prop);
        let gap = if gaps::handles(prop) { rabbithole_style::props::gaps::longhands(prop) } else { None };
        let trig = trigger::shorthand_longhands(prop);
        let timeline = timeline::longhands(prop);
        let transition: &[&str] = if prop == "transition" { &TRANSITION_LONGHANDS } else { &[] };
        self.items.retain(|(k,_,_)| k != prop && !transition.contains(&k.as_str()) && !trig.is_some_and(|l| l.contains(&k.as_str())) && !timeline.is_some_and(|l| l.contains(&k.as_str())) && !gap.as_ref().is_some_and(|l| l.contains(&k.as_str())) && !longhands.is_some_and(|pair| pair.contains(&k.as_str()))
            && !grid.is_some_and(|l| l.contains(&k.as_str())) && !sides.is_some_and(|l| l.contains(&k.as_str()))
            && !simple.is_some_and(|l| l.iter().any(|(n,_)| *n == k.as_str()))
            && !border.as_ref().is_some_and(|b| b.iter().any(|s| s.contains(&k.as_str()))));
    }
}

/// The longhand a legacy `page-break-*` shorthand sets (CSS
/// Fragmentation 3 §3.4).
fn page_break_longhand(name: &str) -> Option<&'static str> {
    match name {
        "page-break-before" => Some("break-before"),
        "page-break-after" => Some("break-after"),
        "page-break-inside" => Some("break-inside"),
        _ => None,
    }
}

/// The longhand value of a `page-break-*` value; `None` when invalid.
fn page_break_value(name: &str, value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    let inside = name == "page-break-inside";
    match value.as_str() {
        "auto" | "avoid" => Some(value),
        "left" | "right" if !inside => Some(value),
        "always" if !inside => Some("page".into()),
        _ => css_wide(&value).then_some(value),
    }
}

/// How a `break-*` value reads through its `page-break-*` shorthand:
/// empty when the shorthand cannot express it.
fn page_break_reading(name: &str, value: &str) -> String {
    match value {
        "page" if name != "page-break-inside" => "always".into(),
        "always" => String::new(),
        _ => page_break_value(name, value).unwrap_or_default(),
    }
}

/// CSS property names are ASCII case-insensitive, except custom
/// properties (`--fooBar`), which keep their case.
fn prop_name(s: &str) -> String {
    if s.starts_with("--") {
        s.to_string()
    } else {
        canonical_property_name(s.to_ascii_lowercase())
    }
}

/// The flow-relative border color properties.
fn logical_color(name: &str) -> bool {
    name.strip_prefix("border-block").or_else(|| name.strip_prefix("border-inline"))
        .is_some_and(|rest| matches!(rest, "-color" | "-start-color" | "-end-color"))
}

fn single_color_property(name: &str) -> bool {
    matches!(name, "color" | "background-color" | "border-top-color" | "border-right-color" |
        "border-bottom-color" | "border-left-color" | "outline-color" | "text-decoration-color" |
        "caret-color" | "accent-color" | "column-rule-color" | "-webkit-text-stroke-color" | "-webkit-text-fill-color")
}

fn specified_color(name: &str, tokens: &[Token]) -> Option<String> {
    use rabbithole_style::values::{components, ident, parse_color_component, ColorValue};
    let parts = components(tokens);
    let [c] = parts.as_slice() else { return None };
    if let Some(k) = ident(c) {
        if css_wide(&k)
            || (k == "auto" && matches!(name, "caret-color" | "accent-color"))
            || (matches!(k.as_str(), "auto" | "invert") && name == "outline-color")
            || parse_color_component(c).is_some() {
            return Some(k);
        }
        return None;
    }
    // Keep expressions in the specified value until their variables, units
    // and origin color can be resolved in the element's computed style.
    if let [Token::Function(f), ..] = *c {
        if f.eq_ignore_ascii_case("color-layers") {
            let (mode, layers) = rabbithole_style::layer_parts(c)?;
            let mut items = Vec::new();
            if let Some(mode) = mode.filter(|s| s != "normal") { items.push(mode); }
            for layer in layers { items.push(specified_color(name, layer)?); }
            return Some(format!("color-layers({})", items.join(", ")));
        }
        let deferred = c.iter().any(|t| matches!(t, Token::Function(f)
            if ["var", "env", "attr", "sibling-index", "sibling-count", "random", "progress", "if"].iter().any(|k| f.eq_ignore_ascii_case(k))));
        if deferred {
            let known = ["var", "env", "attr", "rgb", "rgba", "hsl", "hsla", "hwb", "lab", "lch", "oklab", "alpha",
                "oklch", "color", "light-dark", "color-mix", "contrast-color"].iter().any(|k| f.eq_ignore_ascii_case(k));
            return known.then(|| tokens_to_css(c));
        }
    }
    if let Some(spec) = rabbithole_style::color_model::Spec::parse(c) {
        return Some(spec.to_css());
    }
    let ColorValue::Color(rgb) = parse_color_component(c)? else { return None };
    Some(color_css(rgb))
}

/// Colors computed from other colors (relative colors, mixes, ...) keep
/// their source text in the declaration block: their serialization rounds
/// nested legacy colors to bytes, which must not change the computed value.
fn keeps_source_text(name: &str, value: &str) -> bool {
    use rabbithole_style::color_model::Spec;
    if !single_color_property(name) || !value.contains('(') { return false; }
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    let parts = rabbithole_style::values::components(&tokens);
    matches!(parts.as_slice(), [c] if matches!(Spec::parse(c), Some(Spec::Relative { .. } | Spec::Mix { .. } | Spec::Alpha(..) | Spec::LightDark(..) | Spec::Contrast(..))))
}

fn grid_property(name: &str) -> bool {
    rabbithole_style::props::grid_css::is_longhand(name) || rabbithole_style::props::grid_css::longhands(name).is_some()
}

/// Multi-column and fragmentation properties whose specified value is
/// validated against the property's own grammar.
fn fragmentation_property(name: &str) -> bool {
    matches!(name, "columns" | "column-width" | "column-fill" | "column-span" | "break-before" | "break-after" | "break-inside" | "box-decoration-break")
}

/// `[<'column-width'> || <'column-count'>] [ / <'column-height'>]?` in its
/// canonical order, without the `auto`s that add nothing (CSS Multicol 2).
/// The value has already been validated.
fn specified_columns(parts: &[&[Token]]) -> String {
    let text = |c: &[Token]| if matches!(c, [Token::Number(n, _)] if *n == 0.0) { "0px".to_string() } else { tokens_to_css(c) };
    let slash = parts.iter().position(|c| matches!(c, [Token::Delim('/')]));
    let (main, height) = parts.split_at(slash.unwrap_or(parts.len()));
    let (mut width, mut count) = (None, None);
    for &c in main {
        if rabbithole_style::values::is_ident(c, "auto") {
            continue;
        }
        // (A nonzero number, or an integer math function, is the count.)
        if count.is_none() && rabbithole_style::props::multicol::column_count(c).is_some() {
            count = Some(tokens_to_css(c));
        } else {
            width = Some(text(c));
        }
    }
    let mut out: Vec<String> = [width, count].into_iter().flatten().collect();
    if out.is_empty() {
        out.push("auto".into());
    }
    if let [_, h] = height {
        if !rabbithole_style::values::is_ident(h, "auto") {
            out.push("/".into());
            out.push(text(h));
        }
    }
    out.join(" ")
}

/// Length properties of columns and gaps that do not take the unitless
/// length quirk (CSSOM drops unitless and, for gaps, negative values).
fn multicol_property(name: &str) -> bool {
    matches!(name, "column-width" | "column-rule-width" | "column-gap" | "row-gap")
}

/// A flow-relative box property: the physical property its values are
/// valid for, and how many values it takes.
fn logical_validation(name: &str) -> Option<(&'static str, usize)> {
    Some(match name {
        "block-size" => ("height", 1),
        "inline-size" => ("width", 1),
        "min-block-size" => ("min-height", 1),
        "min-inline-size" => ("min-width", 1),
        "max-block-size" => ("max-height", 1),
        "max-inline-size" => ("max-width", 1),
        "margin-block-start" | "margin-block-end" | "margin-inline-start" | "margin-inline-end" => ("margin-top", 1),
        "margin-block" | "margin-inline" => ("margin-top", 2),
        "padding-block-start" | "padding-block-end" | "padding-inline-start" | "padding-inline-end" => ("padding-top", 1),
        "padding-block" | "padding-inline" => ("padding-top", 2),
        "inset-block-start" | "inset-block-end" | "inset-inline-start" | "inset-inline-end" => ("top", 1),
        "inset-block" | "inset-inline" => ("top", 2),
        "inset" => ("top", 4),
        "border-block-start-width" | "border-block-end-width" | "border-inline-start-width" | "border-inline-end-width" => ("border-top-width", 1),
        "border-block-width" | "border-inline-width" => ("border-top-width", 2),
        "border-block-start-style" | "border-block-end-style" | "border-inline-start-style" | "border-inline-end-style" => ("border-top-style", 1),
        "border-block-style" | "border-inline-style" => ("border-top-style", 2),
        "border-block-start-color" | "border-block-end-color" | "border-inline-start-color" | "border-inline-end-color" => ("border-top-color", 1),
        "border-block-color" | "border-inline-color" => ("border-top-color", 2),
        _ => return None,
    })
}

/// `hyphenate-limit-chars` values, shortest form.
fn hyphenate_chars_css(v: [i32; 3]) -> String {
    let one = |n: i32| if n == rabbithole_style::HYPHENATE_AUTO { "auto".to_string() } else { n.to_string() };
    let mut parts = vec![one(v[0]), one(v[1]), one(v[2])];
    if parts[2] == parts[1] {
        parts.pop();
        if parts[1] == "auto" {
            parts.pop();
        }
    }
    parts.join(" ")
}

fn corner_shape_property(name: &str) -> bool {
    name.strip_suffix("-shape").and_then(corner_groups::shorthand).is_some_and(|s| s.shapes)
}

fn scroll_edge_property(name: &str) -> bool {
    name.starts_with("scroll-padding") || name.starts_with("scroll-margin")
}

/// Textual alpha values normalize percentages to numbers. A CSSUnitValue
/// assigned directly retains its unit until that declaration is replaced.
fn alpha_bit(name: &str) -> u8 {
    match name {
        "opacity" => 1,
        "fill-opacity" => 2,
        "stroke-opacity" => 4,
        "stop-opacity" => 8,
        "flood-opacity" => 16,
        _ => 0,
    }
}

const PAINT_KEYWORD: u8 = 1 << 5;
fn typed_bit(name: &str) -> u8 {
    if name == "paint-order" { PAINT_KEYWORD } else { alpha_bit(name) }
}

/// A non-negative number with a known length unit or `%` (`12px`, `.5em`, `50%`) written for a
/// plain sizing property: valid as written, so it needs no tokenizing.
fn plain_size_value(name: &str, value: &str) -> bool {
    // (Insets and margins take negative lengths.)
    let signed = matches!(name, "top" | "right" | "bottom" | "left" | "margin" | "margin-top" | "margin-right" | "margin-bottom" | "margin-left");
    if !signed && !matches!(name, "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height" | "padding" | "padding-top" | "padding-right" | "padding-bottom" | "padding-left") { return false; }
    let v = value.trim();
    let v = if signed { v.strip_prefix('-').unwrap_or(v) } else { v };
    let split = v.bytes().position(|b| !(b.is_ascii_digit() || b == b'.')).unwrap_or(v.len());
    let (num, unit) = v.split_at(split);
    num.bytes().any(|b| b.is_ascii_digit()) && num.bytes().filter(|&b| b == b'.').count() <= 1
        && matches!(unit, "px" | "%" | "em" | "rem" | "vw" | "vh" | "vmin" | "vmax" | "ch" | "ex" | "pt" | "cm" | "mm" | "in")
}

/// [`checked_property`] for this value of the property.
fn checked_value(name: &str, value: &str) -> bool {
    checked_property(name) && !plain_size_value(name, value)
}

fn checked_property(name: &str) -> bool {
    textprops::handles(name)
        || rabbithole_style::props::grammar::covers(name)
        || logical_color(name)
        || effect_values::handles(name)
        || border_image::handles(name)
        || name == "aspect-ratio"
        || background::handles(name)
        || name == "mask"
        || border_sides(name).is_some() || matches!(name, "border-width" | "border-style" | "border-color")
        || matches!(name, "object-position" | "paint-order" | "content" | "quotes" | "list-style" | "list-style-type" | "list-style-image" | "list-style-position")
        || matches!(name, "d" | "-webkit-text-stroke" | "-webkit-text-stroke-width")
        || rabbithole_style::cascade::svg_marker_property(name)
        || name.starts_with("corner") || corner_groups::shorthand(name).is_some()
        || matches!(name, "page" | "page-orientation")
        || matches!(name, "flex" | "flex-grow" | "flex-shrink" | "flex-basis" | "flex-direction" | "flex-wrap" | "flex-flow")
        || rabbithole_style::cascade::svg_stroke_metric(name)
        || rabbithole_style::SvgGeometry::property(name)
        || rabbithole_style::props::effects::radius_property(name)
        || rabbithole_style::cascade::integer_validator(name).is_some()
        || matches!(name, "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height" | "contain-intrinsic-size" | "top" | "right" | "bottom" | "left" | "overlay")
        || wrap_property(name)
        || font_props::handles(name)
        || matches!(name, "overflow" | "overflow-x" | "overflow-y" | "overflow-block" | "overflow-inline" | "scrollbar-gutter" | "overflow-clip-margin")
        || matches!(name, "display" | "reading-flow" | "reading-order" | "unicode-range" | "animation-timing-function" | "transition-timing-function")
        || transforms::handles(name) || timeline::handles(name) || trigger::is_property(name) || gaps::handles(name) || scroll_edge_property(name)
        || matches!(name, "scroll-axis-lock" | "scroll-marker-group" | "scroll-target-group")
        || name == "box-shadow-color"
        || matches!(name, "border-block-width" | "border-inline-width" | "border-block-start-width" | "border-block-end-width" | "border-inline-start-width" | "border-inline-end-width")
        || matches!(name, "font-palette" | "dynamic-range-limit" | "hyphenate-limit-chars" | "hyphenate-limit-lines" | "shape-image-threshold") || matches!(name, "appearance" | "-webkit-appearance" | "font" | "font-family" | "will-change" | "contain" | "content-visibility" | "container" | "container-name" | "container-type") || logical_validation(name).is_some() || matches!(name, "border-shape" | "shape-outside" | "shape-margin" | "clip-path" | "mask-composite" | "mask-mode" | "mask-type" | "clip-rule" | "mask-origin" | "mask-clip" | "mask-repeat" | "mask-size" | "mask-position" | "clip" | "vector-effect" | "position-area" | "position-try" | "position-try-order" | "position-try-fallbacks" | "position-anchor" | "position-visibility" | "anchor-name" | "anchor-scope") || rabbithole_style::props::motion::property(name) || single_color_property(name) || alpha_bit(name) != 0 || name == "zoom" || grid_property(name) || rabbithole_style::props::flex::alignment_property(name) || multicol_property(name) || fragmentation_property(name) || page_break_longhand(name).is_some()
}

/// One `contain-intrinsic-*` value at the start of `parts`
/// (`none | <length [0,∞]> | auto && [none | <length [0,∞]>]`) and the
/// components after it.
fn intrinsic_size_value<'a>(parts: &'a [&'a [Token]]) -> Option<(String, &'a [&'a [Token]])> {
    let one = |c: &[Token]| -> Option<String> {
        if let Some(k) = rabbithole_style::values::ident(c) {
            return k.eq_ignore_ascii_case("none").then(|| "none".to_string());
        }
        match c {
            [Token::Dimension(v, _)] if *v < 0.0 => None,
            [Token::Percentage(_)] => None,
            [Token::Number(v, _)] if *v != 0.0 => None,
            [Token::Number(..)] => Some("0px".into()),
            [Token::Dimension(..)] | [Token::Function(_), ..] => specified_value("width", c),
            _ => None,
        }
    };
    match parts {
        [first, rest @ ..] if rabbithole_style::values::is_ident(first, "auto") => {
            let (second, rest) = rest.split_first()?;
            Some((format!("auto {}", one(second)?), rest))
        }
        [first, rest @ ..] => Some((one(first)?, rest)),
        [] => None,
    }
}

/// A `row-gap` / `column-gap` value: `normal` or a non-negative
/// `<length-percentage>`.
fn gap_specified(tokens: &[Token]) -> Option<String> {
    let parts = rabbithole_style::values::components(tokens);
    let [c] = parts.as_slice() else { return None };
    if let Some(k) = rabbithole_style::values::ident(c) {
        return (k.eq_ignore_ascii_case("normal") || css_wide(&k)).then(|| k.to_ascii_lowercase());
    }
    specified_value("row-gap", c)
}

/// The `white-space` / `text-wrap` families (CSS Text 4): validated and
/// serialized canonically (the shorthands drop initial parts).
fn wrap_specified_value(name: &str, tokens: &[Token]) -> Option<String> {
    let parts = rabbithole_style::values::components(tokens);
    let mut words = Vec::new();
    for part in &parts {
        words.push(rabbithole_style::values::ident(part)?.to_ascii_lowercase());
    }
    if let [word] = words.as_slice() {
        if css_wide(word) {
            return Some(word.clone());
        }
    }
    if name == "white-space" && matches!(words.as_slice(), [w] if matches!(w.as_str(), "normal" | "pre" | "pre-wrap" | "pre-line")) {
        return Some(words[0].clone());
    }
    let (mut collapse, mut nowrap, mut style) = (None, None, None);
    let mut trim = [false; 3];
    for word in &words {
        match word.as_str() {
            "discard-before" | "discard-after" | "discard-inner" if name == "white-space" => {
                let i = ["discard-before", "discard-after", "discard-inner"].iter().position(|t| t == word)?;
                if std::mem::replace(&mut trim[i], true) {
                    return None;
                }
            }
            "discard" | "preserve-spaces" if collapse.is_none() && name == "white-space-collapse" => collapse = Some(word.as_str()),
            "collapse" | "preserve" | "preserve-breaks" | "break-spaces" if collapse.is_none() && matches!(name, "white-space" | "white-space-collapse") => {
                collapse = Some(word.as_str())
            }
            "wrap" | "nowrap" if nowrap.is_none() && matches!(name, "white-space" | "text-wrap-mode" | "text-wrap") => nowrap = Some(word == "nowrap"),
            "auto" | "balance" | "stable" | "pretty" if style.is_none() && matches!(name, "text-wrap" | "text-wrap-style") => style = Some(word.as_str()),
            _ => return None,
        }
    }
    let single = words.len() == 1;
    Some(match name {
        "white-space-collapse" | "text-wrap-mode" | "text-wrap-style" => {
            if !single {
                return None;
            }
            words[0].clone()
        }
        "text-wrap" => match (nowrap.unwrap_or(false), style.unwrap_or("auto")) {
            (false, "auto") => "wrap".to_string(),
            (true, "auto") => "nowrap".to_string(),
            (false, style) => style.to_string(),
            (true, style) => format!("nowrap {style}"),
        },
        _ => {
            if words.is_empty() {
                return None;
            }
            let trimmed: Vec<&str> = ["discard-before", "discard-after", "discard-inner"].iter().zip(trim).filter(|(_, on)| *on).map(|(t, _)| *t).collect();
            if !trimmed.is_empty() {
                // With trimming the longhand keywords are used, initial parts omitted.
                let mut parts: Vec<&str> = Vec::new();
                if let Some(c) = collapse.filter(|c| *c != "collapse") {
                    parts.push(c);
                }
                if nowrap == Some(true) {
                    parts.push("nowrap");
                }
                parts.extend(trimmed);
                return Some(parts.join(" "));
            }
            let base = match (collapse.unwrap_or("collapse"), nowrap.unwrap_or(false)) {
                ("collapse", false) => "normal",
                ("collapse", true) => "nowrap",
                ("preserve", true) => "pre",
                ("preserve", false) => "pre-wrap",
                ("preserve-breaks", false) => "pre-line",
                ("break-spaces", false) => "break-spaces",
                ("preserve-breaks", true) => "preserve-breaks nowrap",
                _ => "break-spaces nowrap",
            };
            base.to_string()
        }
    })
}

fn wrap_property(name: &str) -> bool {
    matches!(name, "white-space" | "white-space-collapse" | "text-wrap" | "text-wrap-mode" | "text-wrap-style")
}

/// Serialize an already validated counter list. Ordinary counters have
/// an explicit default value. An omitted reversed() start stays implicit.
fn specified_counters(name: &str, parts: &[&[Token]]) -> Option<String> {
    use rabbithole_style::{specified_math, values};

    let default = if name == "counter-increment" { " 1" } else { " 0" };
    let mut text = String::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 { text.push(' '); }
        match part {
            [Token::Ident(id)] if id.eq_ignore_ascii_case("none") => return Some("none".into()),
            [Token::Ident(id)] => {
                text.push_str(&escape_css_identifier(id));
                let explicit = match parts.get(i + 1) {
                    Some([Token::Number(..)]) => true,
                    Some([Token::Function(f), ..]) => !f.eq_ignore_ascii_case("reversed"),
                    _ => false,
                };
                if !explicit { text.push_str(default); }
            }
            [Token::Function(f), ..] if f.eq_ignore_ascii_case("reversed") => {
                let args = values::components(values::strip_function(part));
                let [[Token::Ident(id)]] = args.as_slice() else { return None };
                text.push_str(&format!("reversed({})", escape_css_identifier(id)));
            }
            [Token::Number(n, _)] => text.push_str(&n.to_string()),
            _ => text.push_str(&specified_math::specified(name, part, &tokens_to_css)??),
        }
    }
    Some(text)
}

fn specified_value(name: &str, tokens: &[Token]) -> Option<String> {
    // An `env()` with a malformed name argument is a syntax error.
    if tokens.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("env"))) && !rabbithole_css::function::valid_calls(tokens) { return None; }
    if tokens.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("random"))) {
        if !rabbithole_css::function::valid_calls(tokens) { return None; }
        return Some(tokens_to_css(&rabbithole_style::cascade::specified_random(name, tokens)?));
    }
    if tokens.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("random-item"))) {
        return rabbithole_css::function::valid_calls(tokens).then(|| tokens_to_css(tokens));
    }
    // The strict grammars shared with `@supports`.
    {
        use rabbithole_style::props::grammar;
        match grammar::valid(name, tokens) {
            Some(false) => return None,
            Some(true) => {
                if let Some(text) = grammar::serialization(name, tokens, &tokens_to_css) { return Some(text); }
            }
            None => {}
        }
    }
    if logical_color(name) && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        // One or two colors, each as the physical longhand writes it.
        let parts = rabbithole_style::values::components(tokens);
        // (`-start-color` and `-end-color` are longhands: one color.)
        if parts.len() > if name.ends_with("-start-color") || name.ends_with("-end-color") { 1 } else { 2 } { return None; }
        let colors: Option<Vec<String>> = parts.iter().map(|c| specified_color("border-top-color", c)).collect();
        return colors.filter(|c| !c.is_empty()).map(|c| c.join(" "));
    }
    if name == "box-shadow-color" && !rabbithole_style::specified_math::pending_substitution(tokens) {
        let parts = rabbithole_style::values::components(tokens);
        let colors: Option<Vec<String>> = rabbithole_style::values::split_commas(&parts).iter().map(|item| {
            let [c] = item.as_slice() else { return None };
            specified_color("color", c)
        }).collect();
        return colors.map(|c| c.join(", "));
    }
    if matches!(name, "overlay" | "table-layout" | "border-collapse" | "border-spacing" | "caption-side" | "empty-cells")
        && rabbithole_style::cascade::supports_declaration(name, tokens) == Some(false) { return None; }
    // Keyword properties of writing modes; the SVG and prefixed legacy
    // keywords stay valid.
    if matches!(name, "direction" | "unicode-bidi" | "writing-mode" | "text-orientation" | "text-combine-upright")
        && rabbithole_style::cascade::supports_declaration(name, tokens) == Some(false)
        && !rabbithole_style::values::ident(tokens).is_some_and(|k| k.starts_with("-webkit-") || matches!(k.as_str(), "lr" | "lr-tb" | "rl" | "rl-tb" | "tb" | "tb-rl" | "tb-lr")) {
        return None;
    }
    if let Some(v) = effect_values::specified(name, tokens) { return v; }
    if border_image::handles(name) { return border_image::specified(name, tokens); }
    if let Some(v) = background::specified(name, tokens) { return v; }
    if let Some(v) = mask::specified(name, tokens) { return v; }
    if let Some(v) = border_specified(name, tokens) { return v; }
    if name == "aspect-ratio" {
        if let Some(k) = rabbithole_style::values::ident(tokens).filter(|k| css_wide(k)) { return Some(k); }
        if rabbithole_style::specified_math::pending_substitution(tokens) { return Some(tokens_to_css(tokens)); }
        let ratio = rabbithole_style::props::misc::parse_ratio(&rabbithole_style::values::components(tokens))?;
        let Some([n, d]) = ratio.terms else { return Some("auto".into()); };
        let term = |c: &[Token]| {
            if c.is_empty() { return "1".into(); }
            rabbithole_style::specified_math::specified(name, c, &tokens_to_css)
                .flatten().unwrap_or_else(|| tokens_to_css(c))
        };
        return Some(format!("{}{} / {}", if ratio.auto { "auto " } else { "" }, term(n), term(d)));
    }
    if let Some(group) = corner_groups::shorthand(name) {
        return corners::specified(group, tokens);
    }
    if name.starts_with("corner") && !corner_shape_property(name) {
        return None;
    }
    if name == "page-orientation" {
        return None; // A descriptor of @page only.
    }
    if matches!(name, "flex" | "flex-grow" | "flex-shrink" | "flex-basis") {
        return specified_flex(name, tokens);
    }
    if name == "line-height" && !rabbithole_style::specified_math::pending_substitution(tokens) && !matches!(rabbithole_style::values::components(tokens).as_slice(), [[Token::Function(_), ..]]) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) { return Some(k); }
        }
        rabbithole_style::install_supports_validator();
        if rabbithole_style::cascade::supports_declaration(name, tokens) != Some(true) { return None; }
        if let [c] = parts.as_slice() {
            if let Some(result) = rabbithole_style::specified_math::specified(name, c, &tokens_to_css) { return result; }
        }
        return Some(tokens_to_css(tokens).to_ascii_lowercase());
    }
    if matches!(name, "flex-direction" | "flex-wrap" | "flex-flow") {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) { return Some(k); }
        }
        if rabbithole_style::specified_math::pending_substitution(tokens) { return Some(tokens_to_css(tokens)); }
        if name == "flex-flow" {
            let [direction, wrap] = flex_flow_values(tokens)?;
            let kept: Vec<&str> = [direction.as_str(), wrap.as_str()].into_iter().zip(["row", "nowrap"]).filter(|(v, i)| v != i).map(|(v, _)| v).collect();
            return Some(if kept.is_empty() { "row".to_string() } else { kept.join(" ") });
        }
        rabbithole_style::install_supports_validator();
        if rabbithole_style::cascade::supports_declaration(name, tokens) != Some(true) { return None; }
        let value = tokens_to_css(tokens).to_ascii_lowercase();
        return Some(if name == "flex-wrap" { canonical_flex_wrap(value) } else { value });
    }
    if let Some(v) = textdecor::specified(name, tokens) {
        return v;
    }
    if let Some(v) = ui::specified(name, tokens) {
        return v;
    }
    if let Some(result) = textprops::specified(name, tokens) {
        return result;
    }
    if trigger::is_property(name) {
        return trigger::specified(name, tokens, &tokens_to_css);
    }
    if timeline::handles(name) {
        return timeline::specified(name, tokens);
    }
    {
        // Transition and animation longhands: reject what their grammars do.
        let parts = rabbithole_style::values::components(tokens);
        let wide = matches!(parts.as_slice(), [c] if rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)));
        let substituted = tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")));
        if name == "d" && !wide && !rabbithole_style::specified_math::pending_substitution(tokens) {
            let data = rabbithole_style::cascade::svg_path_data(tokens)?;
            if data.is_empty() { return Some("none".into()); }
            return Some(format!("path(\"{}\")", shapes::normalize_path_data(data)?));
        }
        if rabbithole_style::cascade::svg_marker_property(name) && !wide && !rabbithole_style::specified_math::pending_substitution(tokens) {
            return svg::marker(tokens);
        }
        if name == "paint-order" && !wide && !rabbithole_style::specified_math::pending_substitution(tokens) {
            return rabbithole_style::cascade::svg_paint_order(tokens).map(|(css, _)| css.to_string());
        }
        if matches!(name, "quotes" | "list-style" | "list-style-position" | "list-style-type" | "list-style-image") && !wide && !substituted {
            return generated::specified_marker(name, &parts);
        }
        if name == "content" && !wide {
            return generated::specified(tokens, &parts);
        }
        if name == "object-position" {
            if wide || rabbithole_style::specified_math::pending_substitution(tokens) { return Some(tokens_to_css(tokens)); }
            return (rabbithole_style::cascade::supports_declaration(name, tokens) == Some(true))
                .then(|| shapes::specified_position(&parts));
        }
        if (rabbithole_style::SvgGeometry::property(name) || rabbithole_style::cascade::svg_stroke_metric(name) || rabbithole_style::props::effects::radius_property(name))
            && !rabbithole_style::specified_math::pending_substitution(tokens)
            && rabbithole_style::cascade::supports_declaration(name, tokens) != Some(true) {
            return None;
        }
        if name == "stroke-dasharray" && !rabbithole_style::specified_math::pending_substitution(tokens) {
            let mut out = Vec::new();
            for c in &parts {
                if matches!(*c, [Token::Comma]) { continue; }
                out.push(match rabbithole_style::specified_math::specified(name, c, &tokens_to_css) {
                    Some(v) => v?,
                    None => tokens_to_css(c),
                });
            }
            return Some(out.join(", "));
        }
        if (name == "path-length" || rabbithole_style::SvgGeometry::property(name)) && matches!(parts.as_slice(), [[Token::Number(n, _)]] if *n == 0.0) {
            return Some("0px".into());
        }
        if let Some(valid) = rabbithole_style::cascade::integer_validator(name) {
            if !wide && !rabbithole_style::specified_math::pending_substitution(tokens) {
                if !valid(&parts) {
                    return None;
                }
                if matches!(name, "counter-reset" | "counter-increment" | "counter-set") {
                    return specified_counters(name, &parts);
                }
            }
        }
        if !wide && !substituted && rabbithole_style::props::anim_valid::valid(name, &parts) == Some(false) {
            return None;
        }
        if !wide && !substituted && name == "animation-name" {
            let items: Vec<String> = rabbithole_style::values::split_commas(&parts)
                .iter()
                .map(|item| match item.as_slice() {
                    [[Token::Ident(k)]] if k.eq_ignore_ascii_case("none") => "none".to_string(),
                    [[Token::Ident(k)]] => escape_css_identifier(k),
                    [[Token::String(k)]] => animation_name_css(k),
                    other => other.iter().map(|c| tokens_to_css(c)).collect::<Vec<_>>().join(" "),
                })
                .collect();
            return Some(items.join(", "));
        }
        if !wide && !substituted && name == "transition-property" {
            let items: Vec<String> = rabbithole_style::values::split_commas(&parts)
                .iter()
                .map(|item| match item.as_slice() {
                    [[Token::Ident(k)]] if k.eq_ignore_ascii_case("all") || k.eq_ignore_ascii_case("none") => k.to_ascii_lowercase(),
                    other => other.iter().map(|c| tokens_to_css(c)).collect::<Vec<_>>().join(" "),
                })
                .collect();
            return Some(items.join(", "));
        }
    }
    if transforms::handles(name) {
        return transforms::specified(name, tokens);
    }
    if name == "offset" {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) { return Some(k); }
        }
        if tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)))) {
            return Some(tokens_to_css(tokens));
        }
        return rabbithole_style::props::motion::split_offset(&parts, &offset_ctx()).map(|_| tokens_to_css(tokens));
    }
    if wrap_property(name) && !tokens.iter().any(|t| matches!(t, Token::Function(_))) {
        return wrap_specified_value(name, tokens);
    }
    if name.starts_with("--") {
        return Some(custom_tokens_to_css(tokens));
    }
    if matches!(name, "reading-flow" | "reading-order") && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) { return Some(k); }
        }
        if rabbithole_style::cascade::supports_declaration(name, tokens) != Some(true) { return None; }
        return Some(tokens_to_css(tokens));
    }
    if matches!(name, "animation-timing-function" | "transition-timing-function" | "-webkit-animation-timing-function" | "-webkit-transition-timing-function")
        && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) { return Some(k); }
        }
        if let Some(text) = rabbithole_style::props::misc::timing_list_specified(tokens) {
            return Some(text);
        }
        // Tree-counting functions resolve per element: kept as written.
        let counting = tokens.iter().any(|t| matches!(t, Token::Function(f) if f.starts_with("sibling-")));
        return counting.then(|| tokens_to_css(tokens));
    }
    if name == "display" && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) { return Some(k); }
        }
        // CSS Layout API: `layout(<ident>)` is kept as written (it computes as
        // the default display; `layout()` and extra arguments are invalid).
        let significant: Vec<&Token> = tokens.iter().filter(|t| **t != Token::Whitespace).collect();
        if let [Token::Function(f), Token::Ident(n), Token::CloseParen] = significant.as_slice() {
            if f.eq_ignore_ascii_case("layout") {
                return Some(format!("layout({n})"));
            }
        }
        return rabbithole_style::cascade::display_specified(tokens);
    }
    if matches!(name, "contain-intrinsic-width" | "contain-intrinsic-height" | "contain-intrinsic-block-size" | "contain-intrinsic-inline-size") {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)) { return Some(tokens_to_css(tokens)); }
        }
        return match intrinsic_size_value(&parts)? { (v, []) => Some(v), _ => None };
    }
    if name == "contain-intrinsic-size" {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)) { return Some(tokens_to_css(tokens)); }
        }
        if rabbithole_style::specified_math::pending_substitution(tokens) { return Some(tokens_to_css(tokens)); }
        // `[auto? [none | <length [0,inf]>]]{1,2}`
        let (_, rest) = intrinsic_size_value(&parts)?;
        if !rest.is_empty() && !matches!(intrinsic_size_value(rest)?, (_, [])) { return None; }
    }
    if matches!(name, "row-gap" | "column-gap") && rabbithole_style::values::components(tokens).len() != 1 {
        return None;
    }
    if matches!(name, "overflow" | "overflow-x" | "overflow-y" | "overflow-block" | "overflow-inline" | "scrollbar-gutter" | "overflow-clip-margin")
        && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")))
    {
        use rabbithole_style::values::ident;
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = ident(c).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        match name {
            "overflow" | "overflow-x" | "overflow-y" | "overflow-block" | "overflow-inline" => {
                let max = if name == "overflow" { 2 } else { 1 };
                if parts.is_empty() || parts.len() > max {
                    return None;
                }
                let words: Vec<String> = parts.iter().map(|c| ident(c).filter(|k| overflow_keyword(k))).collect::<Option<_>>()?;
                return Some(if words.len() == 2 && words[0] != words[1] { words.join(" ") } else { words[0].clone() });
            }
            "scrollbar-gutter" => return rabbithole_style::props::keyword_props::specified(name, &parts),
            _ => {
                // <visual-box> || <length> (padding-box and a zero length are the defaults).
                let (mut area, mut len): (Option<String>, Option<String>) = (None, None);
                if parts.is_empty() || parts.len() > 2 {
                    return None;
                }
                for c in &parts {
                    if let Some(k) = ident(c).filter(|k| matches!(k.as_str(), "content-box" | "padding-box" | "border-box")) {
                        if area.replace(k).is_some() {
                            return None;
                        }
                        continue;
                    }
                    let text = match rabbithole_style::specified_math::specified(name, c, &tokens_to_css) {
                        Some(Some(v)) => v,
                        Some(None) => return None,
                        None => match c {
                            [Token::Number(n, _)] if *n == 0.0 => "0px".to_string(),
                            [Token::Dimension(..)] => tokens_to_css(c),
                            _ => return None,
                        },
                    };
                    if len.replace(text).is_some() {
                        return None;
                    }
                }
                let zero = len.as_deref().is_none_or(|l| l == "0px");
                return Some(match (area.as_deref().filter(|a| *a != "padding-box"), len) {
                    (None, l) => l.unwrap_or_else(|| "0px".into()),
                    (Some(a), _) if zero => a.to_string(),
                    (Some(a), Some(l)) => format!("{a} {l}"),
                    (Some(a), None) => a.to_string(),
                });
            }
        }
    }
    if matches!(name, "row-gap" | "column-gap") {
        if let [c] = rabbithole_style::values::components(tokens).as_slice() {
            if rabbithole_style::values::ident(c).is_some_and(|k| !k.eq_ignore_ascii_case("normal") && !css_wide(&k)) { return None; }
        }
    }
    if gaps::handles(name) {
        return gaps::specified(name, tokens);
    }
    if font_props::handles(name) && !(matches!(name, "font-size" | "font-weight" | "font-style") && tokens.iter().any(|t| matches!(t, Token::Function(_)))) {
        return font_props::specified(name, tokens);
    }
    if matches!(name, "font" | "font-family") && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if", "random-item"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        return if name == "font" { fonts::specified_font(&parts) } else { fonts::specified_family(&parts).filter(|f| !f.is_empty()) };
    }
    if scroll_edge_property(name) && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        let padding = name.starts_with("scroll-padding");
        let max = match name.trim_start_matches("scroll-padding").trim_start_matches("scroll-margin") {
            "" => 4,
            "-block" | "-inline" => 2,
            _ => 1,
        };
        if parts.is_empty() || parts.len() > max {
            return None;
        }
        let ctx = rabbithole_style::props::ApplyCtx {
            len: rabbithole_style::values::LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 8.0, ex: 8.0, ic: 16.0, lh: 19.2 },
            pseudo: false, base: None, document_base: "", resolve: &|_, _| None,
        };
        let mut out = Vec::new();
        for c in &parts {
            rabbithole_style::props::misc::scroll_edge(padding, c, &ctx)?;
            out.push(if matches!(c, [Token::Number(n, _)] if *n == 0.0) { "0px".to_string() } else {
                match rabbithole_style::specified_math::specified(name, c, &tokens_to_css) { Some(Some(v)) => v, _ => tokens_to_css(c) }
            });
        }
        return Some(out.join(" "));
    }
    if corner_shape_property(name) && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)))) {
        // Corner shapes: keywords or `superellipse(<number> | infinity)`.
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        let max = match box_longhands(name).map(<[&str]>::len) { Some(4) => 4, Some(2) => 2, _ => 1 };
        if parts.is_empty() || parts.len() > max {
            return None;
        }
        let mut out = Vec::new();
        for c in &parts {
            rabbithole_style::props::effects::corner_shape(c)?;
            out.push(match c {
                [Token::Function(_), inner @ .., Token::CloseParen] => {
                    let args = rabbithole_style::values::components(inner);
                    let [a] = args.as_slice() else { return None };
                    let v = match rabbithole_style::specified_math::specified("opacity", a, &tokens_to_css) { Some(Some(v)) if matches!(a.first(), Some(Token::Function(_))) => v, _ => tokens_to_css(a) };
                    format!("superellipse({v})")
                }
                _ => tokens_to_css(c),
            });
        }
        return Some(out.join(" "));
    }
    if matches!(name, "contain" | "content-visibility")
        && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        if name == "contain" {
            return rabbithole_style::props::effects::contain_specified(tokens);
        }
        return match parts.as_slice() {
            [c] => rabbithole_style::values::ident(c).filter(|k| matches!(k.as_str(), "visible" | "auto" | "hidden")),
            _ => None,
        };
    }
    if matches!(name, "container" | "container-name" | "container-type")
        && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        return rabbithole_style::props::misc::container_specified(name, tokens);
    }
    if matches!(name, "font-palette" | "dynamic-range-limit" | "hyphenate-limit-chars" | "hyphenate-limit-lines" | "shape-image-threshold")
        && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)))) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        use rabbithole_style::props::misc;
        return match name {
            "font-palette" => match parts.as_slice() {
                // (`palette-mix()` is kept as written.)
                [c @ [Token::Function(f), ..]] if f.eq_ignore_ascii_case("palette-mix") => rabbithole_style::props::palette_mix::PaletteMix::parse(c).map(|m| m.serialize(false, &tokens_to_css)),
                _ => misc::font_palette(&parts).map(|v| v.unwrap_or_else(|| "normal".into())),
            },
            "dynamic-range-limit" => rabbithole_style::props::dynamic_range::specified(&parts, &tokens_to_css),
            "hyphenate-limit-chars" => misc::hyphenate_limit_chars(&parts).map(hyphenate_chars_css),
            "hyphenate-limit-lines" => misc::hyphenate_limit_lines(&parts).map(|v| v.map_or_else(|| "no-limit".to_string(), |n| n.to_string())),
            _ => misc::shape_image_threshold(&parts).map(|v| match parts.as_slice() {
                [c @ [Token::Function(_), ..]] => rabbithole_style::specified_math::specified("opacity", c, &tokens_to_css).flatten().unwrap_or_else(|| images::number(v)),
                _ => images::number(v),
            }),
        };
    }
    if matches!(name, "page" | "touch-action" | "-ms-touch-action" | "scroll-snap-type" | "scroll-snap-align" | "scroll-snap-stop" | "scroll-initial-target" | "scrollbar-color" | "scrollbar-gutter" | "scrollbar-width" | "scroll-axis-lock" | "scroll-marker-group" | "scroll-target-group")
        && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")))
    {
        // Keyword properties without cascade effects: invalid values are
        // dropped and valid ones take their canonical form.
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        if matches!(name, "touch-action" | "-ms-touch-action") {
            return rabbithole_style::props::keyword_props::touch_action(&parts);
        }
        return rabbithole_style::props::keyword_props::specified(name, &parts);
    }
    if matches!(name, "overscroll-behavior" | "overscroll-behavior-x" | "overscroll-behavior-y" | "overscroll-behavior-inline" | "overscroll-behavior-block" | "overflow-anchor" | "scroll-behavior")
        && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")))
    {
        let parts = rabbithole_style::values::components(tokens);
        let words: &[&str] = if name == "scroll-behavior" { &["auto", "smooth"] } else if name == "overflow-anchor" { &["auto", "none"] } else { &["auto", "contain", "none", "chain"] };
        let max = if name == "overscroll-behavior" { 2 } else { 1 };
        if parts.is_empty() || parts.len() > max {
            return None;
        }
        let mut kws = Vec::new();
        for c in &parts {
            let k = rabbithole_style::values::ident(c)?;
            if !(words.contains(&k.as_str()) || (parts.len() == 1 && css_wide(&k))) {
                return None;
            }
            kws.push(k);
        }
        kws.dedup();
        return Some(kws.join(" "));
    }
    if name == "will-change" && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)))) {
        // `auto | <animateable-feature>#` (CSS Will Change 1 §2).
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k) || k == "auto") {
                return Some(k);
            }
        }
        let mut out = Vec::new();
        for item in rabbithole_style::values::split_commas(&parts) {
            let [[Token::Ident(n)]] = item.as_slice() else { return None };
            if matches!(n.to_ascii_lowercase().as_str(), "auto" | "none" | "all" | "will-change" | "default" | "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "revert-rule") {
                return None;
            }
            out.push(n.clone());
        }
        return (!out.is_empty()).then(|| out.join(", "));
    }
    if matches!(name, "appearance" | "-webkit-appearance") {
        let parts = rabbithole_style::values::components(tokens);
        let [c] = parts.as_slice() else { return (!parts.is_empty() && tokens.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var")))).then(|| tokens_to_css(tokens)) };
        return rabbithole_style::values::ident(c).filter(|k| css_wide(k) || rabbithole_style::props::misc::appearance_keyword(k)).or_else(|| matches!(c.first(), Some(Token::Function(f)) if f.eq_ignore_ascii_case("var")).then(|| tokens_to_css(c)));
    }
    if ((name == "background-image" && tokens.iter().any(|t| matches!(t, Token::Function(f) if (f.len() > 8 && f.as_bytes()[f.len() - 8..].eq_ignore_ascii_case(b"gradient")) || f.eq_ignore_ascii_case("cross-fade") || f.eq_ignore_ascii_case("image"))))
        || (matches!(name, "background-image" | "border-image-source" | "mask-image" | "list-style-image") && tokens.iter().any(|t| matches!(t, Token::Function(f) if f.len() >= 9 && f.as_bytes()[f.len() - 9..].eq_ignore_ascii_case(b"image-set")))))
        && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        return images::specified_value(name, tokens);
    }
    if rabbithole_css::value_uses_custom_function(tokens) {
        return rabbithole_css::function::valid_calls(tokens).then(|| tokens_to_css(tokens));
    }
    if let Some(result) = rabbithole_style::props::anchor_length::specified(name,tokens,&tokens_to_css) {
        return result;
    }
    {
        // Masking longhands the cascade keeps loosely.
        let parts = rabbithole_style::values::components(tokens);
        let wide = matches!(parts.as_slice(), [c] if rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)));
        let substituted = tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")));
        if !wide && !substituted && rabbithole_style::props::background::mask_value_valid(name, &parts) == Some(false) {
            return None;
        }
    }
    if let Some(value) = rabbithole_style::props::keyword_props::view_transition_value(name, &rabbithole_style::values::components(tokens)) {
        // (CSS-wide keywords and substitutions keep their text.)
        let parts = rabbithole_style::values::components(tokens);
        let wide = matches!(parts.as_slice(), [c] if rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)));
        let substituted = tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n))));
        if wide || substituted { return Some(tokens_to_css(tokens)); }
        return value;
    }
    if matches!(name, "shape-outside" | "shape-margin" | "clip-path" | "border-shape") {
        if rabbithole_style::cascade::supports_declaration(name,tokens) == Some(false) { return None; }
        if name == "shape-outside" {
            let parts = rabbithole_style::values::components(tokens);
            if let [c] = parts.as_slice() {
                if background::is_image(c) && !rabbithole_style::values::is_ident(c, "none") {
                    return background::image_text(c);
                }
            }
            return Some(shapes::specified(tokens,"margin-box"));
        }
        if name == "clip-path" { return Some(shapes::specified(tokens,"border-box")); }
        if name == "border-shape" { return Some(shapes::border_specified(tokens)); }
    }
    if rabbithole_style::props::motion::property(name) {
        if rabbithole_style::cascade::supports_declaration(name,tokens) != Some(true) { return None; }
        let parts = rabbithole_style::values::components(tokens);
        if parts.len() == 1 && matches!(parts[0], [Token::Ident(_)]) { return Some(tokens_to_css(tokens)); }
        if tokens.iter().any(|t| matches!(t,Token::Function(f) if ["var","env","attr"].iter().any(|n| f.eq_ignore_ascii_case(n)))) {
            return Some(tokens_to_css(tokens));
        }
        match name {
            "offset-path" => return Some(shapes::specified(tokens,"border-box")),
            "offset-anchor" | "offset-position" => return Some(shapes::specified_position(&parts)),
            "offset-distance" if matches!(parts.as_slice(), [[Token::Number(n, _)]] if *n == 0.0) => return Some("0px".into()),
            "offset-rotate" if parts.len() == 2 && matches!(parts[1],[Token::Ident(_)]) => {
                return Some(format!("{} {}", tokens_to_css(parts[1]),tokens_to_css(parts[0])));
            }
            _ => {}
        }
    }
    if single_color_property(name) { return specified_color(name, tokens); }
    if grid_property(name) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) { return Some(k); }
        }
        if tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var","env","attr"].iter().any(|n| f.eq_ignore_ascii_case(n)))) {
            return Some(tokens_to_css(tokens));
        }
        if rabbithole_style::props::grid_css::is_longhand(name) {
            return rabbithole_style::props::grid_css::specified(name, tokens);
        }
        return rabbithole_style::props::grid_css::expand(name, tokens).map(|_| tokens_to_css(tokens));
    }
    if name == "zoom" {
        // `normal | <number [0,inf]> | <percentage [0,inf]>`.
        let parts = rabbithole_style::values::components(tokens);
        let [c] = parts.as_slice() else { return None };
        if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k) || k == "normal") {
            return Some(k);
        }
        if c.iter().any(|t| matches!(t, Token::Function(f) if !rabbithole_style::color_calc::is_math_function(f))) {
            return Some(tokens_to_css(tokens));
        }
        rabbithole_style::cascade::zoom_number(c)?;
        return Some(match c {
            [Token::Function(_), ..] => rabbithole_style::specified_math::specified("zoom", c, &tokens_to_css).flatten().unwrap_or_else(|| tokens_to_css(tokens)),
            _ => tokens_to_css(tokens),
        });
    }
    if alpha_bit(name) != 0 {
        let parts = rabbithole_style::values::components(tokens);
        let [c] = parts.as_slice() else { return None };
        if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
            return Some(k);
        }
        // Functions resolved later (variables, tree counting, random
        // values, progress) keep their text.
        if c.iter().any(|t| matches!(t, Token::Function(f) if !rabbithole_style::color_calc::is_math_function(f))) {
            return Some(tokens_to_css(tokens));
        }
        return rabbithole_style::color_model::alpha_specified(c);
    }
    if matches!(name, "position-area" | "position-try" | "position-try-order" | "position-try-fallbacks" | "position-anchor" | "position-visibility" | "anchor-name" | "anchor-scope") || rabbithole_style::props::flex::alignment_property(name) {
        let parts = rabbithole_style::values::components(tokens);
        if let [value] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(value).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        if !tokens.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var") || f.eq_ignore_ascii_case("env") || f.eq_ignore_ascii_case("attr"))) {
            if name == "anchor-scope" { return rabbithole_style::props::anchor::AnchorScope::parse(&parts).map(|scope| scope.to_css()); }
            if name == "anchor-name" { return rabbithole_style::props::anchor::names(&parts).map(|names| if names.is_empty() { "none".into() } else { names.join(", ") }); }
            if name == "position-anchor" {
                let [c] = parts.as_slice() else { return None };
                let keyword = ["normal","none","auto","match-parent"].into_iter().find(|k| rabbithole_style::values::is_ident(c,k));
                return keyword.map(str::to_owned).or_else(|| rabbithole_style::props::anchor::dashed_ident(c).map(str::to_owned));
            }
            if name == "position-visibility" { return rabbithole_style::props::anchor::PositionVisibility::parse(&parts).map(|v| v.css().into()); }
            if name == "position-try" { return rabbithole_style::props::anchor::TryOrder::shorthand(&parts).map(|(order,list)| order.shorthand_css(&list,false)); }
            if name == "position-try-order" {
                let [part] = parts.as_slice() else { return None };
                return rabbithole_style::props::anchor::TryOrder::parse(part).map(|o| o.css().into());
            }
            if name == "position-try-fallbacks" { use rabbithole_style::props::anchor::TryOption; return TryOption::parse_list(&parts).map(|v| TryOption::list_css(&v,false)); }
            if name == "position-area" { return rabbithole_style::props::anchor::PositionArea::parse(&parts).map(|a| a.to_css(false)); }
            return rabbithole_style::props::flex::specified_alignment(name, &parts);
        }
    }
    if name.ends_with("-width") && (name.starts_with("border-block") || name.starts_with("border-inline")) {
        let parts = rabbithole_style::values::components(tokens);
        if parts.len() <= 2 && !parts.is_empty() && parts.iter().all(|c| matches!(c, [Token::Number(n, _)] if *n == 0.0)) {
            return Some(vec!["0px"; parts.len()].join(" "));
        }
    }
    if let Some((physical, count)) = logical_validation(name) {
        // Each value as valid for the physical associate.
        let parts = rabbithole_style::values::components(tokens);
        let substituted = tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")));
        let wide = matches!(parts.as_slice(), [c] if rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)));
        if !substituted && !wide {
            // (A CSS-wide keyword is only valid on its own.)
            if parts.is_empty() || parts.len() > count
                || (parts.len() > 1 && parts.iter().any(|c| rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)))) {
                return None;
            }
            rabbithole_style::install_supports_validator();
            if parts.iter().any(|c| rabbithole_style::cascade::supports_declaration(physical, c) == Some(false)) {
                return None;
            }
        }
    }
    if let Some(result) = rabbithole_style::specified_math::specified(name, tokens, &tokens_to_css) {
        return result;
    }
    {
        // (Shorthands of several values were checked value by value above.)
        let single = rabbithole_style::values::components(tokens).len() == 1;
        let physical = match logical_validation(name) { Some((p, count)) if count == 1 || single => p, Some(_) => "", None => name };
        if matches!(physical, "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height" | "top" | "right" | "bottom" | "left")
            && !rabbithole_style::specified_math::pending_substitution(tokens)
        {
            let parts = rabbithole_style::values::components(tokens);
            let wide = matches!(parts.as_slice(), [c] if rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)));
            if !wide {
                if rabbithole_style::cascade::sizing_value_valid(physical, tokens) == Some(false) { return None; }
                // A zero length serializes with its unit.
                if matches!(parts.as_slice(), [[Token::Number(n, _)]] if *n == 0.0) { return Some("0px".into()); }
            }
        }
    }
    if page_break_longhand(name).is_some() && !rabbithole_style::specified_math::pending_substitution(tokens)
        && page_break_value(name, &tokens_to_css(tokens)).is_none()
    {
        return None;
    }
    // (Invalid values, such as unitless lengths, which only some properties
    // accept in quirks mode, are dropped.)
    if fragmentation_property(name) && !rabbithole_style::specified_math::pending_substitution(tokens) {
        rabbithole_style::install_supports_validator();
        if rabbithole_style::cascade::supports_declaration(name, tokens) != Some(true) { return None; }
        let parts = rabbithole_style::values::components(tokens);
        let wide = matches!(parts.as_slice(), [c] if rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)));
        if name == "columns" && !wide {
            return Some(specified_columns(&parts));
        }
    }
    if multicol_property(name) {
        let parts = rabbithole_style::values::components(tokens);
        if let [[Token::Number(n, _)]] = parts.as_slice() {
            if *n != 0.0 { return None; }
            // (Unitless zero serializes with its unit.)
            if matches!(name, "column-width" | "column-rule-width") { return Some("0px".into()); }
        }
        let gap = matches!(name, "column-gap" | "row-gap");
        if let [[Token::Dimension(v, _) | Token::Percentage(v)]] = parts.as_slice() {
            if gap && *v < 0.0 { return None; }
        }
    }
    Some(tokens_to_css(tokens))
}

pub(crate) fn cssom_serialize_selector(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let selector = arg_str(realm, args, 0)?;
    let namespaces = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 1)?);
    let selector = rabbithole_css::selector::serialize_type_selectors(&selector, &namespaces);
    let nested = realm.to_boolean(&arg(args, 2));
    let selector = if nested { rabbithole_css::selector::serialize_nested_selectors(&selector) } else { selector };
    let selector = rabbithole_css::selector::canonical_selector_spacing(&selector);
    Ok(Value::str(&rabbithole_css::selector::canonical_nth(&selector)))
}

/// `cssomScope(prelude, nested)`: `[start, end]` selector texts of a valid
/// `@scope` prelude (`null` for an omitted one), or `null` when invalid.
pub(crate) fn cssom_scope(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let tokens = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 0)?);
    let nested = realm.to_boolean(&arg(args, 1));
    let Some((start, end)) = rabbithole_css::scope_prelude_parts(&tokens, nested) else { return Ok(Value::Null) };
    let text = |part: Option<Vec<Token>>| part.map_or(Value::Null, |t| Value::str(tokens_to_css(&t).trim()));
    let items = vec![text(start), text(end)];
    Ok(realm.new_array_value(items))
}

pub(crate) fn cssom_keyframe_selector(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    let tokens = rabbithole_css::Tokenizer::tokenize(&text);
    let Some(keys) = rabbithole_css::keyframe_selectors(&tokens) else { return Ok(Value::Null) };
    let keys: Vec<_> = keys.iter().map(|k| {
        let percentage = format!("{}%", if k.percentage == 0.0 { 0.0 } else { k.percentage });
        match &k.range { Some(name) => format!("{name} {percentage}"), None => percentage }
    }).collect();
    Ok(Value::str(&keys.join(", ")))
}

pub(crate) fn cssom_valid_selector(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let selector = arg_str(realm, args, 0)?;
    let nested = realm.to_boolean(&arg(args, 1));
    let tokens = rabbithole_css::Tokenizer::tokenize(&selector);
    let declarations = arg_str(realm, args, 2)?;
    let declarations = rabbithole_css::Tokenizer::tokenize(&declarations);
    if realm.to_boolean(&arg(args, 3)) {
        return Ok(Value::Bool(rabbithole_css::selector::valid_top_level_selector(&tokens, &declarations)));
    }
    Ok(Value::Bool(rabbithole_css::selector::valid_rule_selector_with_namespaces(&tokens, nested, &declarations)))
}

pub(crate) fn cssom_function_signature(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let tokens = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 0)?);
    let Some(signature) = rabbithole_css::function::Signature::parse(&tokens) else { return Ok(Value::Null) };
    let escape = |name: &str| {
        let mut text = String::new();
        push_escaped_ident(&mut text, name);
        text
    };
    let syntax_text = |syntax: &rabbithole_css::function::Syntax, text: &str| {
        if syntax.is_universal() { String::new() }
        else if text.contains(" | ") { format!("type({text})") }
        else { text.to_owned() }
    };
    let mut params = Vec::new();
    let mut serialized = Vec::new();
    for parameter in &signature.parameters {
        let syntax = parameter.syntax.css_text(escape);
        let mut param_text = escape(&parameter.name);
        if !parameter.syntax.is_universal() {
            param_text.push(' ');
            param_text.push_str(&syntax_text(&parameter.syntax, &syntax));
        }
        let default = parameter.default.as_ref().map(|value| tokens_to_css(value));
        if let Some(value) = &default {
            param_text.push_str(": ");
            param_text.push_str(value);
        }
        serialized.push(param_text);
        params.push(realm.new_array_value(vec![Value::str(&parameter.name), Value::str(&syntax), default.as_deref().map_or(Value::Null, Value::str)]));
    }
    let return_type = signature.returns.css_text(escape);
    let mut text = format!("{}({})", escape(&signature.name), serialized.join(", "));
    if !signature.returns.is_universal() {
        text.push_str(" returns ");
        text.push_str(&syntax_text(&signature.returns, &return_type));
    }
    let params = realm.new_array_value(params);
    Ok(realm.new_array_value(vec![Value::str(&signature.name), params, Value::str(&return_type), Value::str(&text)]))
}

pub(crate) fn cssom_function_declarations(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    let mut out = Vec::new();
    for decl in parse_declaration_list(&text) {
        if decl.important || (decl.name != "result" && !decl.name.starts_with("--")) {
            continue;
        }
        let value = tokens_to_css(&decl.value);
        out.push(realm.new_array_value(vec![Value::str(&decl.name), Value::str(&value), Value::Bool(false)]));
    }
    Ok(realm.new_array_value(out))
}

/// `cssomTypedValid(property, cssText)`: whether a Typed OM value may be
/// set on `property` (stricter than `CSS.supports()`: values the cascade
/// cannot confirm are rejected).
pub(crate) fn cssom_typed_valid(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?.to_ascii_lowercase();
    let tokens = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 1)?);
    rabbithole_style::install_supports_validator();
    if !rabbithole_css::supports::evaluate_property(&name, &tokens) {
        return Ok(Value::Bool(false));
    }
    let parts = rabbithole_style::values::components(&tokens);
    // Properties of keywords only, and of colors only.
    let keywords: &[&str] = match name.as_str() {
        "clip-rule" | "fill-rule" => &["nonzero", "evenodd"],
        "color-interpolation" => &["auto", "srgb", "linearrgb"],
        "stroke-linecap" => &["butt", "round", "square"],
        "stroke-linejoin" => &["miter", "miter-clip", "round", "bevel", "arcs"],
        "text-anchor" => &["start", "middle", "end"],
        "vector-effect" => &["none", "non-scaling-stroke", "non-scaling-size", "non-rotation", "fixed-position"],
        _ => &[],
    };
    if !keywords.is_empty() {
        let ok = parts.iter().all(|c| rabbithole_style::values::ident(c).is_some_and(|k| keywords.contains(&k.as_str())));
        return Ok(Value::Bool(ok));
    }
    if matches!(name.as_str(), "flood-color" | "lighting-color" | "stop-color") {
        let ok = matches!(parts.as_slice(), [c] if rabbithole_style::values::parse_color_component(c).is_some() || rabbithole_style::color_model::Spec::parse(c).is_some());
        return Ok(Value::Bool(ok));
    }
    // A numeric value must have a type the property takes.
    if let [c] = parts.as_slice() {
        // (Times, frequencies, resolutions and flexes only where a
        // property takes them.)
        if let [Token::Dimension(_, u)] = c {
            let u = u.to_ascii_lowercase();
            let takes = match u.as_str() {
                "s" | "ms" => name.contains("transition") || name.contains("animation"),
                "fr" => name.starts_with("grid-template") || name.starts_with("grid-auto") || name == "grid",
                "hz" | "khz" => false,
                "dpi" | "dpcm" | "dppx" | "x" => name == "image-resolution",
                _ => true,
            };
            if !takes {
                return Ok(Value::Bool(false));
            }
        }
        let numeric = matches!(c, [Token::Number(..) | Token::Dimension(..) | Token::Percentage(_)])
            || matches!(c, [Token::Function(f), ..] if rabbithole_style::color_calc::is_math_function(f));
        if numeric {
            let expect = rabbithole_style::specified_math::property_expect(&name, 1);
            if expect != rabbithole_style::specified_math::Expect::Any {
                let mut wrapped = vec![Token::Function("calc".into())];
                wrapped.extend_from_slice(c);
                wrapped.push(Token::CloseParen);
                if rabbithole_style::specified_math::serialize(&wrapped, expect).is_none() {
                    return Ok(Value::Bool(false));
                }
            }
        }
    }
    // The font longhands have their own grammar.
    if font_props::handles(&name) && font_props::specified(&name, &tokens).is_none() {
        return Ok(Value::Bool(false));
    }
    Ok(Value::Bool(rabbithole_style::cascade::supports_declaration(&name, &tokens) == Some(true)))
}

/// `cssomRegisteredSyntax(name)`: the syntax of a registered custom
/// property (`*` included), or null.
pub(crate) fn cssom_registered_syntax(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?;
    Ok(match rabbithole_style::registered::lookup(&name) {
        Some(r) => Value::str(&r.syntax.css_text(|s| s.to_string())),
        None => Value::Null,
    })
}

/// An @import URL and its canonical modifier suffix. The rule and the
/// loader must interpret quotes, escapes and duplicates identically.
pub(crate) fn cssom_import_url(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let tokens = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 0)?);
    let Some((href, modifiers, [])) = rabbithole_css::urls::import_url(&tokens) else { return Ok(Value::Null) };
    Ok(realm.new_array_value(vec![Value::str(href), Value::str(&modifiers.suffix(css_string))]))
}

/// A CSS string literal.
fn css_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\{:x} ", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `cssomPropertyRule(prelude, block)`: an `@property` rule as
/// `[name, syntax, inherits, initialValue | null, cssText]`, or null when
/// its name or descriptors are invalid.
pub(crate) fn cssom_property_rule(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let prelude = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 0)?);
    let [Token::Ident(name)] = rabbithole_css::function::trim(&prelude) else { return Ok(Value::Null) };
    if !name.starts_with("--") || name.len() < 3 {
        return Ok(Value::Null);
    }
    let decls = parse_declaration_list(&arg_str(realm, args, 1)?);
    if rabbithole_style::registered::from_descriptors(&decls).is_none() {
        return Ok(Value::Null);
    }
    let find = |n: &str| decls.iter().rev().find(|d| d.name == n).map(|d| rabbithole_css::function::trim(&d.value).to_vec());
    let syntax = match find("syntax").as_deref() {
        Some([Token::String(s)]) => s.clone(),
        _ => return Ok(Value::Null),
    };
    let inherits = matches!(find("inherits").as_deref(), Some([Token::Ident(k)]) if k.eq_ignore_ascii_case("true"));
    let initial = find("initial-value").map(|v| tokens_to_css(&v));
    let mut text = String::from("@property ");
    push_escaped_ident(&mut text, name);
    text.push_str(&format!(" {{ syntax: {}; inherits: {inherits};", css_string(&syntax)));
    if let Some(v) = &initial {
        text.push_str(&format!(" initial-value: {v};"));
    }
    text.push_str(" }");
    Ok(realm.new_array_value(vec![
        Value::str(name),
        Value::str(&syntax),
        Value::Bool(inherits),
        initial.as_deref().map_or(Value::Null, Value::str),
        Value::str(&text),
    ]))
}

pub(crate) fn cssom_try_name(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let tokens = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 0)?);
    Ok(rabbithole_css::position_try::name(&tokens).map_or(Value::Null,Value::str))
}

/// A `@counter-style` descriptor value (a setter's argument): its canonical
/// text, or null when invalid.
pub(crate) fn cssom_counter_descriptor(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?;
    let value = arg_str(realm, args, 1)?;
    Ok(rabbithole_style::counter_style::validate_descriptor(&name, &value).map_or(Value::Null, |t| Value::str(&t)))
}

/// Is `name` a valid `@counter-style` name? (Null when not, else the name.)
pub(crate) fn cssom_counter_name(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?;
    let tokens = rabbithole_css::Tokenizer::tokenize(&name);
    Ok(match tokens.as_slice() {
        [rabbithole_css::Token::Ident(n)] if rabbithole_style::counter_style::name_allowed(n) => Value::str(n),
        _ => Value::Null,
    })
}

pub(crate) fn cssom_try_descriptors(realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(realm.new_array_value(rabbithole_css::position_try::DESCRIPTORS.iter().map(|name| Value::str(name)).collect()))
}

pub(crate) fn cssom_namespace(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let tokens = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 0)?);
    Ok(match rabbithole_css::parse_namespace(&tokens) {
        Some((prefix, uri)) => realm.new_array_value(vec![Value::str(prefix), Value::str(uri)]),
        None => Value::Null,
    })
}

/// `cssomFontFamilies(font)`: the family names of a `font` shorthand, or
/// null when it is invalid (or a CSS-wide keyword).
pub(crate) fn cssom_font_families(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let value = realm.to_rust_string(arg(args, 0))?;
    let tokens = rabbithole_css::Tokenizer::tokenize(&value);
    let parts = rabbithole_style::values::components(&tokens);
    if let [c] = parts.as_slice() {
        if rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)) {
            return Ok(Value::Null);
        }
    }
    match fonts::shorthand_families(&parts) {
        Some(names) => {
            let items = names.iter().map(|n| Value::str(n)).collect();
            Ok(realm.new_array_value(items))
        }
        None => Ok(Value::Null),
    }
}

pub(crate) fn cssom_font_face_descriptor(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = realm.to_rust_string(arg(args, 0))?;
    let value = realm.to_rust_string(arg(args, 1))?;
    if name == "unicode-range" {
        return Ok(font_props::unicode_range(&value).map_or(Value::Null, |s| Value::str(&s)));
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(&value);
    Ok(font_props::font_face_descriptor(&name, &tokens).map_or(Value::Null, |s| Value::str(&s)))
}

/// A `unicode-range` value (`<urange>#`, CSS Syntax 3 §8) in the canonical
/// `U+start-end` form, or None when it is not valid. The micro-syntax is
/// matched on the source text: comments vanish between its tokens.
fn unicode_range_specified(value: &str) -> Option<String> {
    let mut text = String::new();
    let mut rest = value;
    while let Some(i) = rest.find("/*") {
        text.push_str(&rest[..i]);
        rest = match rest[i + 2..].find("*/") { Some(e) => &rest[i + 2 + e + 2..], None => "" };
    }
    text.push_str(rest);
    let mut out = Vec::new();
    for item in text.split(',') {
        let item = item.trim();
        let body = item.strip_prefix("u+").or_else(|| item.strip_prefix("U+"))?;
        let hex = |s: &str| !s.is_empty() && s.len() <= 6 && s.bytes().all(|b| b.is_ascii_hexdigit());
        let (start, end) = if let Some((a, b)) = body.split_once('-') {
            if !hex(a) || !hex(b) { return None; }
            (u32::from_str_radix(a, 16).ok()?, u32::from_str_radix(b, 16).ok()?)
        } else if body.contains('?') {
            let digits = body.trim_end_matches('?');
            let wild = body.len() - digits.len();
            if body.len() > 6 || (!digits.is_empty() && !hex(digits)) { return None; }
            let base = if digits.is_empty() { 0 } else { u32::from_str_radix(digits, 16).ok()? };
            let span = 16u32.pow(wild as u32);
            (base * span, base * span + span - 1)
        } else {
            if !hex(body) { return None; }
            let v = u32::from_str_radix(body, 16).ok()?;
            (v, v)
        };
        if start > end || end > 0x10FFFF { return None; }
        out.push(if start == end { format!("U+{start:X}") } else { format!("U+{start:X}-{end:X}") });
    }
    (!out.is_empty()).then(|| out.join(", "))
}

/// A value made only of numbers, dimensions, percentages and plain
/// keywords, with its numbers written canonically (`1.0` is `1`, `.1` is
/// `0.1`); None when there is nothing to change or it is not that simple.
fn canonical_plain_numbers(name: &str, value: &str) -> Option<String> {
    if name.starts_with("--") || !value.contains('.') || value.contains(['\\', '"', '\'', '(', '/', '#', ',']) {
        return None;
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    let plain = tokens.iter().all(|t| matches!(t, Token::Number(..) | Token::Dimension(..) | Token::Percentage(_) | Token::Whitespace | Token::Comma | Token::Ident(_)));
    if !plain || !tokens.iter().any(|t| matches!(t, Token::Number(..) | Token::Dimension(..) | Token::Percentage(_))) {
        return None;
    }
    let text = tokens_to_css(&tokens);
    (text != value.trim()).then_some(text)
}

pub(crate) fn cssom_specified_value(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?;
    let value = arg_str(realm, args, 1)?;
    if !checked_value(&name, &value) {
        if let Some(text) = canonical_plain_numbers(&name, &value) { return Ok(Value::str(&text)); }
    }
    if name == "unicode-range" {
        return Ok(unicode_range_specified(&value).map_or(Value::Null, |s| Value::str(&s)));
    }
    if !checked_value(&name, &value) && !might_use_anchor(&value) && !might_use_custom_function(&value) && !might_use_math(&value) && !gradient_value(&name, &value) { return Ok(Value::str(&value)); }
    let tokens = rabbithole_css::Tokenizer::tokenize(&value);
    Ok(specified_value(&name, &tokens).map_or(Value::Null, |s| Value::str(&s)))
}

/// Whether the node's document is in quirks mode.
fn in_quirks_mode(n: NodeRef) -> bool {
    with_doc(n.doc, |d| d.quirks_mode == rabbithole_dom::QuirksMode::Quirks)
}

/// `value` with the units the unitless length quirk implies for `name`, or
/// None when there is nothing to add.
fn quirky_value(name: &str, value: &str) -> Option<String> {
    if !rabbithole_css::takes_quirky_length(name) {
        return None;
    }
    let mut tokens = rabbithole_css::Tokenizer::tokenize(value);
    rabbithole_css::quirky_lengths(name, &mut tokens).then(|| tokens_to_css(&tokens))
}

/// `cssomQuirks(element)`: whether the sheet of a `<style>` or `<link>`
/// parses in quirks mode.
pub(crate) fn cssom_quirks(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(node_of(realm, &arg(args, 0)).is_some_and(in_quirks_mode)))
}

/// `cssomQuirkyValue(property, value)`: a declaration value of a quirks mode
/// sheet, with its px units written.
pub(crate) fn cssom_quirky_value(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?;
    let value = arg_str(realm, args, 1)?;
    Ok(Value::str(&quirky_value(&name, &value).unwrap_or(value)))
}

fn parse_style(n: NodeRef) -> DeclList {
    // Read text and type information together. A CSP-refused attribute
    // remains invisible to CSSOM, including its typed declarations.
    let (text, bits) = with_doc(n.doc, |d| {
        if d.csp_blocked_style_attrs.contains(&n.node) {
            return (String::new(), 0);
        }
        let text = d.attr(n.node, "style").unwrap_or_default().to_owned();
        (text, d.typed_style_flags(n.node))
    });
    parse_style_text(&text, bits, in_quirks_mode(n))
}

/// The declarations of a style attribute value.
fn parse_style_text(text: &str, typed: u8, quirks: bool) -> DeclList {
    let decls: Vec<Declaration> = parse_declaration_list_in(text, quirks);
    let mut list = DeclList { items: Vec::with_capacity(decls.len()), typed };
    for d in decls {
        if typed != 0 && typed & alpha_bit(&d.name) != 0 && matches!(d.value.as_slice(), [Token::Percentage(_)]) {
            list.push(d.name, tokens_to_css(&d.value), d.important);
        } else if let Some(value) = specified_value(&d.name, &d.value) {
            // (Only color functions can keep their text: other declarations
            // are not serialized a second time on every parse.)
            let keeps = single_color_property(&d.name) && d.value.iter().any(|t| matches!(t, Token::Function(_)));
            let value = if keeps && keeps_source_text(&d.name, &tokens_to_css(&d.value)) { tokens_to_css(&d.value) } else { value };
            list.push(canonical_property_name(d.name),value,d.important);
        }
    }
    list
}

fn write_style(realm: &mut Realm, n: NodeRef, list: &DeclList) {
    if list.items.is_empty() {
        if get_attribute(n, "style").is_some() {
            set_attribute(realm, n, "style", Some(""));
        }
        return;
    }
    let text = list.css_text();
    crate::element::set_style_declarations(realm, n, &text, list.typed);
}

// A declaration's private owner slot is its Web IDL brand and a traced
// edge to the actual wrapper. Its HeldNode follows adoption, even if the
// declaration was first obtained in a different or now-retired frame.
const INLINE_OWNER: &str = "CSSStyleDeclaration.element";

pub(crate) fn inline_style_node(realm: &Realm, target: ObjectId) -> Option<&HeldNode> {
    let owner = *crate::agent::table(realm)?.agent_private_symbols.get(INLINE_OWNER)?;
    let element = &realm.obj(target).props.get(&rabbithole_js::PropertyKey::Symbol(owner))?.value;
    realm.host_data::<HeldNode>(host_obj(realm, element)?)
}

fn inline_declaration(realm: &Realm, v: &Value) -> Option<NodeRef> {
    inline_style_node(realm, host_obj(realm, v)?)?.resolve(realm)
}

// Proxy traps receive the declaration as their first argument, unlike the
// prototype methods. A trap created in a retired frame needs the same owner.
macro_rules! style_trap {
    ($trap:path) => {
        |realm, this, args| {
            let target = args.get(..1).unwrap_or_default();
            match crate::agent::in_adopted_node_realm(realm, &this, args, target, $trap) {
                Some(result) => result,
                None => $trap(realm, this, args),
            }
        }
    };
}

fn style_target(realm: &mut Realm, args: &[Value]) -> JsResult<NodeRef> {
    inline_declaration(realm, &arg(args, 0)).ok_or_else(|| realm.throw_type_error("Illegal invocation"))
}

/// Rule declarations are maintained by cssom.js. Dispatch using the actual
/// receiver so a borrowed method has exactly the same behavior as a direct call.
fn other_declaration(realm: &mut Realm, this: Value, args: &[Value], op: &str, computed: rabbithole_js::NativeFn) -> JsResult<Value> {
    if host_obj(realm, &this).is_some_and(|id| realm.host_data::<HeldComputedReference>(id).is_some()) {
        return computed(realm, this, args);
    }
    let factory = state().borrow().factories.get("cssDeclaration").cloned();
    let Some(factory) = factory else { return Err(realm.throw_type_error("Illegal invocation")) };
    let mut call = Vec::with_capacity(args.len().min(3) + 1);
    call.push(Value::str(op));
    call.extend(args.iter().take(3).cloned());
    realm.call(factory, this, &call)
}

fn declaration_text(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(n) = inline_declaration(realm, &this) else {
        return other_declaration(realm, this, &[], "cssText", cs_empty);
    };
    Ok(Value::str(&parse_style(n).css_text()))
}

fn set_declaration_text(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = inline_declaration(realm, &this) else {
        return other_declaration(realm, this, args, "setCssText", cs_set);
    };
    let value = arg(args, 0);
    let value = if value.is_null() { String::new() } else { realm.to_rust_string(value)? };
    let list = parse_style_text(&value, 0, in_quirks_mode(n));
    let text = if list.items.is_empty() { String::new() } else { list.css_text() };
    // Assigning cssText reparses declarations even if the resulting
    // attribute text is identical to the previous serialization.
    crate::element::set_style_declarations(realm, n, &text, 0);
    Ok(Value::Undefined)
}

fn declaration_length(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(n) = inline_declaration(realm, &this) else {
        return other_declaration(realm, this, &[], "length", cs_length);
    };
    Ok(Value::Number(parse_style(n).items.len() as f64))
}

fn declaration_parent(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    if inline_declaration(realm, &this).is_some() { return Ok(Value::Null); }
    other_declaration(realm, this, &[], "parentRule", |_, _, _| Ok(Value::Null))
}

/// Prototype methods, built-in accessors and symbols must not turn into
/// empty CSS values in the proxy, e.g. hasOwnProperty and constructor.
fn declaration_member(realm: &mut Realm, args: &[Value]) -> JsResult<Option<Value>> {
    let target = arg(args, 0);
    let key = realm.to_property_key(arg(args, 1))?;
    if let V::Object(id) = target.v() {
        if realm.has_property(id, &key)? { return realm.get(target, key).map(Some); }
    }
    Ok(None)
}

fn key_of(realm: &mut Realm, args: &[Value]) -> Option<String> {
    match (arg(args, 1)).v() {
        V::String(s) => Some(s.to_rust_string()),
        V::Number(n) => Some(format!("{}", n)),
        _ => {
            let _ = realm;
            None
        }
    }
}

fn style_get(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(value) = declaration_member(realm, args)? { return Ok(value); }
    let Some(key) = key_of(realm, args) else { return Ok(Value::Undefined) };
    let n = style_target(realm, args)?;
    if let Ok(i) = key.parse::<usize>() {
        return Ok(parse_style(n).items.get(i).map(|(k, _, _)| Value::str(k)).unwrap_or(Value::Undefined));
    }
    let prop = camel_to_kebab(&key);
    let list = parse_style(n);
    Ok(Value::str(&list.value(&prop).0))
}

/// A `background-image` with gradients (canonicalized as specified).
fn gradient_value(prop: &str, value: &str) -> bool {
    (prop == "background-image" && (value.contains("gradient(") || value.contains("image(")))
        || (matches!(prop, "background-image" | "border-image-source" | "content" | "mask-image" | "list-style-image") && value.contains("image-set("))
}

fn might_use_anchor(value: &str) -> bool {
    value.as_bytes().windows(6).any(|w| w.eq_ignore_ascii_case(b"anchor"))
}

/// Whether a value may contain a math function (CSS Values 4 §10) or a
/// URL request modifier: values the specified-value walker rewrites.
fn might_use_math(value: &str) -> bool {
    const NAMES: [&str; 28] = ["cross-origin(", "integrity(", "referrer-policy(", "calc(", "calc-size(", "calc-mix(", "min(", "max(", "clamp(", "round(", "mod(", "rem(", "abs(", "sign(", "sin(", "cos(", "tan(",
        "asin(", "acos(", "atan(", "atan2(", "pow(", "sqrt(", "hypot(", "log(", "exp(", "progress(", "-webkit-calc("];
    value.contains('(') && {
        let lower = value.to_ascii_lowercase();
        NAMES.iter().any(|n| lower.contains(n))
    }
}

fn might_use_custom_function(value: &str) -> bool {
    if value.contains('(') && value.as_bytes().windows(7).any(|s| s.eq_ignore_ascii_case(b"random(") || s.eq_ignore_ascii_case(b"random-")) {
        return true;
    }
    value.split("--").skip(1).any(|suffix| {
        let end = suffix.find(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '-'));
        end.is_some_and(|end| suffix.as_bytes()[end] == b'(')
    })
}

/// `value` with the blocks still open at its end closed (css-syntax: the end
/// of the input closes them), so that what is stored re-parses the same.
fn close_open_blocks(value: &str) -> Option<String> {
    use rabbithole_css::Token;
    if !value.contains(['(', '[', '{']) {
        return None;
    }
    let mut stack = Vec::new();
    for t in rabbithole_css::Tokenizer::tokenize(value) {
        match t {
            Token::OpenParen | Token::Function(_) => stack.push(')'),
            Token::OpenBracket => stack.push(']'),
            Token::OpenBrace => stack.push('}'),
            Token::CloseParen | Token::CloseBracket | Token::CloseBrace => {
                stack.pop();
            }
            _ => {}
        }
    }
    (!stack.is_empty()).then(|| value.chars().chain(stack.into_iter().rev()).collect())
}

fn set_style_prop(realm: &mut Realm, n: NodeRef, prop: &str, value: &str, important: bool) {
    let value = value.trim();
    let closed = close_open_blocks(value);
    let value = closed.as_deref().unwrap_or(value);
    let quirky = if in_quirks_mode(n) { quirky_value(prop, value) } else { None };
    let value = quirky.as_deref().unwrap_or(value);
    if prop == "all" && !value.is_empty() && rabbithole_style::cascade::supports_declaration("all", &rabbithole_css::Tokenizer::tokenize(value)) == Some(false) {
        return;
    }
    let serialized;
    if prop == "unicode-range" && !value.is_empty() && unicode_range_specified(value).is_none() { return; }
    let numbers;
    let value = match checked_value(prop, value).then_some(None).unwrap_or_else(|| canonical_plain_numbers(prop, value)) {
        Some(text) => { numbers = text; numbers.as_str() }
        None => value,
    };
    let value = if !value.is_empty() && (checked_value(prop, value) || might_use_anchor(value) || might_use_custom_function(value) || might_use_math(value) || gradient_value(prop, value)) {
        let Some(v) = specified_value(prop, &rabbithole_css::Tokenizer::tokenize(value)) else { return };
        serialized = if keeps_source_text(prop, value) { value.to_string() } else { v };
        serialized.as_str()
    } else { value };
    replace_style_prop(realm, n, prop, value, important, false);
}

// Like a proxy trap, the Typed OM setter receives the declaration first.
pub(crate) const CSSOM_TYPED_WRITE: rabbithole_js::NativeFn = style_trap!(set_typed_value);
pub(crate) const CSSOM_PAINT_KEYWORD: rabbithole_js::NativeFn = style_trap!(paint_keyword);

fn paint_keyword(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let n = style_target(realm, args)?;
    Ok(Value::Bool(with_doc(n.doc, |d| d.typed_style_flags(n.node) & PAINT_KEYWORD != 0
        && !d.csp_blocked_style_attrs.contains(&n.node))))
}

fn set_typed_value(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let n = style_target(realm, args)?;
    let prop = arg_str(realm, args, 1)?;
    let text = arg_str(realm, args, 2)?;
    let tokens = rabbithole_css::Tokenizer::tokenize(&text);
    if alpha_bit(&prop) != 0 && matches!(tokens.as_slice(), [Token::Percentage(_)]) {
        replace_style_prop(realm, n, &prop, &text, false, true);
    } else if prop == "paint-order" && matches!(tokens.as_slice(), [Token::Ident(_)]) {
        if let Some((keyword, _)) = rabbithole_style::cascade::svg_paint_order(&tokens) {
            replace_style_prop(realm, n, &prop, keyword, false, true);
        }
    }
    Ok(Value::Undefined)
}

fn replace_style_prop(realm: &mut Realm, n: NodeRef, prop: &str, value: &str, important: bool, typed: bool) {
    let mut list = parse_style(n);
    // Setting what the declaration already says changes no attribute, so it
    // makes no mutation record (CSSOM `setProperty`: only when updated).
    // Observers that write styles back would otherwise never stop.
    // (A shorthand set again also resets the longhands declared after it.)
    if !typed && list.typed & typed_bit(prop) == 0 && list.items.iter().any(|(k, v, i)| k == prop && v == value && *i == important)
        && COMPUTED_LONGHANDS.contains(&prop)
    {
        return;
    }
    // Updating a declaration that is already present keeps its index, so a
    // script that walks `style[i]` while re-setting each property (consent
    // dialogs make every declaration important this way) visits them all.
    let old_index = list.items.iter().position(|(k, _, _)| k == prop);
    let old_len = list.items.len();
    let before = value.is_empty().then(|| list.items.clone());
    list.remove(prop);
    // Removing what is not there changes no attribute (no mutation record).
    if before.is_some_and(|items| items == list.items) {
        return;
    }
    if !value.is_empty() {
        list.push(prop.to_string(), value.to_string(), important);
        if typed { list.typed |= typed_bit(prop); }
        if let Some(i) = old_index {
            if list.items.len() == old_len && list.items.last().is_some_and(|(k, _, _)| k == prop) {
                let item = list.items.pop().unwrap();
                list.items.insert(i.min(list.items.len()), item);
            }
        }
    }
    write_style(realm, n, &list);
}

fn style_set(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = style_target(realm, args)?;
    let Some(key) = key_of(realm, args) else { return Ok(Value::Bool(true)) };
    if key == "cssText" {
        set_declaration_text(realm, arg(args, 0), &[arg(args, 2)])?;
        return Ok(Value::Bool(true));
    }
    let v = arg(args, 2);
    let value = if v.is_null() { String::new() } else { realm.to_rust_string(v)? };
    let prop = camel_to_kebab(&key);
    set_style_prop(realm, n, &prop, &value, false);
    Ok(Value::Bool(true))
}

fn style_has(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let target = arg(args, 0);
    let V::Object(id) = target.v() else { return Ok(Value::Bool(false)); };
    let key = realm.to_property_key(arg(args, 1))?;
    if realm.has_property(id, &key)? { return Ok(Value::Bool(true)); }
    let Some(name) = key_of(realm, args) else { return Ok(Value::Bool(false)); };
    if matches!(name.as_str(), "cssText" | "length" | "parentRule") { return Ok(Value::Bool(true)); }
    if let Ok(index) = name.parse::<usize>() {
        let n = style_target(realm, args)?;
        return Ok(Value::Bool(index.to_string() == name && index < parse_style(n).items.len()));
    }
    Ok(Value::Bool(rabbithole_style::cascade::recognizes_property(&camel_to_kebab(&name))))
}

fn style_own_keys(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = style_target(realm, args)?;
    let keys: Vec<Value> = parse_style(n).items.iter().map(|(k, _, _)| Value::str(&kebab_to_camel(k))).collect();
    Ok(realm.new_array_value(keys))
}

fn style_set_property(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.len() < 2 { return Err(realm.throw_type_error("Missing setProperty argument")); }
    let Some(n) = inline_declaration(realm, &this) else {
        return other_declaration(realm, this, args, "setProperty", cs_set);
    };
    let name = arg_str(realm, args, 0)?;
    let prop = prop_name(name.trim());
    let v = arg(args, 1);
    let value = if v.is_null() { String::new() } else { realm.to_rust_string(v)? };
    let priority = arg(args, 2);
    let prio = if priority.is_nullish() { String::new() } else { realm.to_rust_string(priority)? };
    if prop.starts_with("--") && name.bytes().any(|b| b.is_ascii_whitespace()) {
        return Ok(Value::Undefined);
    }
    if value.is_empty() || prio.is_empty() || prio.eq_ignore_ascii_case("important") {
        set_style_prop(realm, n, &prop, &value, !prio.is_empty());
    }
    Ok(Value::Undefined)
}

fn style_get_property_value(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() { return Err(realm.throw_type_error("Missing getPropertyValue argument")); }
    let Some(n) = inline_declaration(realm, &this) else {
        return other_declaration(realm, this, args, "getPropertyValue", cs_get_property_value);
    };
    let prop = prop_name(arg_str(realm, args, 0)?.trim());
    let list = parse_style(n);
    Ok(Value::str(&list.value(&prop).0))
}

fn style_get_property_priority(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() { return Err(realm.throw_type_error("Missing getPropertyPriority argument")); }
    let Some(n) = inline_declaration(realm, &this) else {
        return other_declaration(realm, this, args, "getPropertyPriority", cs_empty);
    };
    let prop = prop_name(arg_str(realm, args, 0)?.trim());
    let list = parse_style(n);
    Ok(Value::str(if list.value(&prop).1 { "important" } else { "" }))
}

fn style_remove_property(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() { return Err(realm.throw_type_error("Missing removeProperty argument")); }
    let Some(n) = inline_declaration(realm, &this) else {
        return other_declaration(realm, this, args, "removeProperty", cs_set);
    };
    let prop = prop_name(arg_str(realm, args, 0)?.trim());
    let list = parse_style(n);
    let old = list.value(&prop).0;
    set_style_prop(realm, n, &prop, "", false);
    Ok(Value::str(&old))
}

fn style_item(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() { return Err(realm.throw_type_error("Missing item argument")); }
    let Some(n) = inline_declaration(realm, &this) else {
        return other_declaration(realm, this, args, "item", cs_item);
    };
    let i = realm.to_uint32(arg(args, 0))? as usize;
    Ok(Value::str(parse_style(n).items.get(i).map(|(k, _, _)| k.as_str()).unwrap_or("")))
}

/// The `element.style` proxy (cached on the wrapper).
pub(crate) fn style_object(realm: &mut Realm, wrapper: ObjectId) -> Value {
    let cache = crate::agent::shared_private_symbol(realm, "Element.style");
    if let Some(cached) = realm.obj(wrapper).props.get(&rabbithole_js::PropertyKey::Symbol(cache)) {
        return cached.value.clone();
    }
    let p = proto("CSSStyleProperties");
    let target = realm.new_object_with_proto(Some(p));
    let owner = crate::agent::shared_private_symbol(realm, INLINE_OWNER);
    realm.obj_mut(target).props.reserve_total(1);
    realm.define_property(target, owner, Value::Object(wrapper), 0);
    let proxy = make_proxy(realm, target, &[
        ("get", style_trap!(style_get)), ("set", style_trap!(style_set)),
        ("has", style_trap!(style_has)), ("ownKeys", style_trap!(style_own_keys)),
    ]);
    realm.define_property(wrapper, cache, proxy.clone(), 0);
    proxy
}

// ------------------------------------------------------------ computed style

fn color_css(c: rabbithole_gfx::Color) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        // CSS Color 4 serializes a byte alpha with two decimal places if
        // that value round-trips to the same byte; otherwise use three.
        let alpha = f32::from(c.a) / 255.0;
        let short = (alpha * 100.0).round() / 100.0;
        let a = if (short * 255.0).round() as u8 == c.a { short } else { (alpha * 1000.0).round() / 1000.0 };
        format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, a)
    }
}

/// Pixel lengths that retain six significant digits.
fn precise_px(v: f32) -> String {
    if v == 0.0 {
        return "0px".into();
    }
    let decimals = (5 - v.abs().log10().floor() as i32).clamp(0, 12) as usize;
    let text = format!("{v:.decimals$}");
    let text = if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.') } else { &text };
    format!("{text}px")
}

fn px(v: f32) -> String {
    // (`+ 0.0` turns a negative zero into zero.)
    format!("{}px", (v * 1000.0).round() / 1000.0 + 0.0)
}

/// `calc()` of a percentage and a length: a negative term is subtracted
/// (CSS Values 4 §10.13).
fn calc_sum(percent: impl std::fmt::Display, length: f32) -> String {
    let sign = if length < 0.0 { '-' } else { '+' };
    format!("calc({percent}% {sign} {})", px(length.abs()))
}

fn length_css(l: &Length, base: f32) -> String {
    match l {
        Length::Px(v) => px(*v),
        Length::Percent(p) => px(base * p / 100.0),
        Length::Calc(v, p) => px(v + base * p / 100.0),
        Length::Math(_) => px(l.resolve_or_zero(base)),
        Length::Auto => "auto".into(),
        Length::MinContent => "min-content".into(),
        Length::MaxContent => "max-content".into(),
        Length::FitContent => "fit-content".into(),
    }
}

/// A minimum or maximum size: computed (percentages, `calc()` and
/// `fit-content()` keep their form), except for `calc-size()`.
fn min_max_css(l: &Length, base: f32) -> String {
    if rabbithole_style::is_calc_size(*l) { length_css(l, base) } else { computed_length_css(l) }
}

/// A length as computed (percentages stay percentages).
fn computed_length_css(l: &Length) -> String {
    match l {
        Length::Percent(p) => format!("{}%", images::number(*p)),
        Length::Calc(v, p) if *p == 0.0 => px(*v),
        Length::Calc(v, p) if *v == 0.0 => format!("{}%", images::number(*p)),
        Length::Calc(v, p) => calc_sum(images::number(*p), *v),
        Length::Math(id) => rabbithole_style::computed::math_node(*id).map_or_else(|| length_css(l, 0.0), |n| n.to_css()),
        l => length_css(l, 0.0),
    }
}

/// Computed values shared by the two nine-slice image grammars.
fn border_image_field(bi: &rabbithole_style::BorderImage, prop: &str) -> String {
    use rabbithole_style::{BorderImageRepeat, BorderImageWidth};
    let widths = |w: &[BorderImageWidth; 4]| quad(&w.iter().map(|w| match w {
        BorderImageWidth::Number(n) => images::number(*n),
        BorderImageWidth::Length(Length::Percent(p)) => format!("{}%", images::number(*p)),
        BorderImageWidth::Length(Length::Calc(v, p)) if *p == 0.0 => px(*v),
        BorderImageWidth::Length(Length::Calc(v, p)) if *v == 0.0 => format!("{}%", images::number(*p)),
        BorderImageWidth::Length(Length::Calc(v, p)) => calc_sum(images::number(*p), *v),
        BorderImageWidth::Length(l) => length_css(l, 0.0),
        BorderImageWidth::Auto => "auto".into(),
    }).collect::<Vec<_>>());
    let repeat = |r: BorderImageRepeat| match r {
        BorderImageRepeat::Stretch => "stretch",
        BorderImageRepeat::Repeat => "repeat",
        BorderImageRepeat::Round => "round",
        BorderImageRepeat::Space => "space",
    };
    match prop {
        "mask-border-source" | "border-image-source" => images::image(&bi.source),
        "mask-border-slice" | "border-image-slice" => {
            let v = quad(&bi.slice.iter().map(|l| match l {
                Length::Percent(p) => format!("{}%", images::number(*p)),
                l => images::number(l.resolve_or_zero(0.0)),
            }).collect::<Vec<_>>());
            if bi.fill { format!("{v} fill") } else { v }
        }
        "mask-border-width" | "border-image-width" => widths(&bi.width),
        "mask-border-outset" | "border-image-outset" => widths(&bi.outset),
        "mask-border-repeat" | "border-image-repeat" => {
            if bi.repeat.0 == bi.repeat.1 { repeat(bi.repeat.0).into() } else { format!("{} {}", repeat(bi.repeat.0), repeat(bi.repeat.1)) }
        }
        _ => String::new(),
    }
}

fn mask_border_css(mb: rabbithole_style::MaskBorder, prop: &str) -> String {
    if prop == "mask-border-mode" {
        return if mb.luminance { "luminance".into() } else { "alpha".into() };
    }
    border_image_field(&mb.image, prop)
}

fn quad(values: &[String]) -> String {
    let mut count = values.len();
    if count == 4 && values[3] == values[1] { count = 3; }
    if count == 3 && values[2] == values[0] { count = 2; }
    if count == 2 && values[1] == values[0] { count = 1; }
    values[..count].join(" ")
}

fn padding_lengths(s: &ComputedStyle) -> [&Length; 4] {
    [&s.padding.top, &s.padding.right, &s.padding.bottom, &s.padding.left]
}

fn padding_css(s: &ComputedStyle, used: Option<[f32; 4]>) -> String {
    let lengths = padding_lengths(s);
    let values: [String; 4] = std::array::from_fn(|i| match (lengths[i], used) {
        (Length::Percent(_) | Length::Calc(..) | Length::Math(_), Some(edges)) => px(edges[i]),
        // (Without a percentage, a length: animated values below zero
        // are clamped, as padding cannot be negative.)
        (Length::Calc(v, p), None) if *p == 0.0 => px(v.max(0.0)),
        (Length::Px(v), _) => px(v.max(0.0)),
        (length, _) => position_css(length),
    });
    quad(&values)
}

fn display_css(d: Display) -> &'static str {
    d.keyword()
}

/// The computed `display`: the canonical keywords recorded for the box
/// kind it still is.
fn computed_display(s: &ComputedStyle) -> String {
    let display = s.computed_display();
    match (s.webkit_box, display) {
        (true, Display::Flex) => return "-webkit-box".to_string(),
        (true, Display::InlineFlex) => return "-webkit-inline-box".to_string(),
        _ => {}
    }
    match s.display_text() {
        Some((d, text)) if d == display => text.to_string(),
        _ if s.grid_lanes && display == Display::Grid => "grid-lanes".to_string(),
        _ if s.grid_lanes && display == Display::InlineGrid => "inline-grid-lanes".to_string(),
        _ => display_css(display).to_string(),
    }
}

fn anchor_style(node: NodeRef, pseudo: Option<PseudoElement>, prop: &str, frame: Option<u64>, style: std::rc::Rc<ComputedStyle>) -> std::rc::Rc<ComputedStyle> {
    if (rabbithole_style::props::anchor_length::property(prop).is_some() && style.has_anchor_lengths())
        || (style.position_try_fallbacks.is_some() && rabbithole_css::position_try::DESCRIPTORS.contains(&prop))
        || (matches!(prop,"top" | "right" | "bottom" | "left") && (!style.position_area.is_none()
            || style.justify_self_flags.has(rabbithole_style::AlignFlags::ANCHOR_CENTER)
            || style.align_self_flags.has(rabbithole_style::AlignFlags::ANCHOR_CENTER))) {
        return with_env(|env| env.anchor_style(frame,node.node,pseudo)).unwrap_or(style);
    }
    style
}

/// The physical property a flow-relative (logical) one maps to in the
/// element's writing mode and direction (CSS Logical 1 §4), or None.
fn physical_property(prop: &str, mode: rabbithole_style::WritingMode, rtl: bool) -> Option<String> {
    use rabbithole_style::WritingMode;
    let vertical = mode != WritingMode::HorizontalTb;
    let (block_start, block_end) = match mode {
        WritingMode::HorizontalTb => ("top", "bottom"),
        WritingMode::VerticalRl => ("right", "left"),
        WritingMode::VerticalLr | WritingMode::SidewaysLr => ("left", "right"),
    };
    let (inline_start, inline_end) = match (mode, rtl) {
        (WritingMode::HorizontalTb, false) => ("left", "right"),
        (WritingMode::HorizontalTb, true) => ("right", "left"),
        (WritingMode::SidewaysLr, false) => ("bottom", "top"),
        (WritingMode::SidewaysLr, true) => ("top", "bottom"),
        (_, false) => ("top", "bottom"),
        (_, true) => ("bottom", "top"),
    };
    let (inline_dim, block_dim) = if vertical { ("height", "width") } else { ("width", "height") };
    match prop {
        "inline-size" => return Some(inline_dim.into()),
        "block-size" => return Some(block_dim.into()),
        "min-inline-size" => return Some(format!("min-{inline_dim}")),
        "min-block-size" => return Some(format!("min-{block_dim}")),
        "max-inline-size" => return Some(format!("max-{inline_dim}")),
        "max-block-size" => return Some(format!("max-{block_dim}")),
        _ => {}
    }
    // Corners: border-<block>-<inline>-radius.
    let corner = |b: &str, i: &str| {
        let v = if b == "start" { block_start } else { block_end };
        let h = if i == "start" { inline_start } else { inline_end };
        // The physical corner names its vertical side first.
        let (y, x) = if matches!(v, "top" | "bottom") { (v, h) } else { (h, v) };
        format!("border-{y}-{x}-radius")
    };
    for (b, i) in [("start", "start"), ("start", "end"), ("end", "start"), ("end", "end")] {
        if prop == format!("border-{b}-{i}-radius") {
            return Some(corner(b, i));
        }
    }
    let side = |s: &str| match s {
        "block-start" => Some(block_start),
        "block-end" => Some(block_end),
        "inline-start" => Some(inline_start),
        "inline-end" => Some(inline_end),
        _ => None,
    };
    for (prefix, suffix) in [("margin-", ""), ("padding-", ""), ("inset-", ""), ("border-", "-width"), ("border-", "-style"), ("border-", "-color"), ("scroll-margin-", ""), ("scroll-padding-", "")] {
        let Some(rest) = prop.strip_prefix(prefix) else { continue };
        let Some(logical) = rest.strip_suffix(suffix).filter(|_| !suffix.is_empty() || !rest.contains("-width") && !rest.contains("-style") && !rest.contains("-color")) else { continue };
        if let Some(physical) = side(logical) {
            return Some(if prefix == "inset-" { physical.to_string() } else { format!("{prefix}{physical}{suffix}") });
        }
    }
    None
}

rabbithole_tls::thread_local! {
    static ZOOM_NESTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Divide every `<number>px` of a serialized computed value by the
/// element's effective `zoom`: lengths are stored zoomed, `getComputedStyle`
/// reports them unzoomed.
fn unzoom_css(text: &str, zoom: f32) -> String {
    if zoom == 1.0 {
        return text.to_string();
    }
    // A transform matrix has its translation in zoomed px, unitless.
    if let Some(inner) = text.strip_prefix("matrix(").or_else(|| text.strip_prefix("matrix3d(")).and_then(|t| t.strip_suffix(')')) {
        let three_d = text.starts_with("matrix3d");
        let mut nums: Vec<f32> = inner.split(',').filter_map(|v| v.trim().parse().ok()).collect();
        let translation: &[usize] = if three_d { &[12, 13, 14] } else { &[4, 5] };
        if nums.len() == if three_d { 16 } else { 6 } && zoom > 0.0 {
            for &i in translation {
                nums[i] = (nums[i] / zoom * 1e5).round() / 1e5 + 0.0;
            }
            let body: Vec<String> = nums.iter().map(|v| fmt_num(*v)).collect();
            return format!("{}({})", if three_d { "matrix3d" } else { "matrix" }, body.join(", "));
        }
        return text.to_string();
    }
    if !(zoom > 0.0) || zoom == 1.0 || !text.contains("px") || text.contains(['"', '\'']) || text.contains("url(") {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        let word_before = start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || matches!(bytes[start - 1], b'_' | b'.'));
        let mut j = i;
        if bytes[j] == b'-' || bytes[j] == b'+' {
            j += 1;
        }
        let digits = j;
        while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
            j += 1;
        }
        let has_digit = text[digits..j].bytes().any(|b| b.is_ascii_digit());
        if has_digit && text[j..].starts_with("px") && !text[j + 2..].starts_with(|c: char| c.is_ascii_alphanumeric()) && !word_before {
            if let Ok(v) = text[start..j].parse::<f32>() {
                out.push_str(&px(v / zoom));
                i = j + 2;
                continue;
            }
        }
        // Copy one character (skipping a whole number or word at once).
        let mut k = i + 1;
        while k < bytes.len() && !text.is_char_boundary(k) {
            k += 1;
        }
        if bytes[i].is_ascii_alphanumeric() {
            while k < bytes.len() && (bytes[k].is_ascii_alphanumeric() || bytes[k] == b'.') {
                k += 1;
            }
        }
        out.push_str(&text[i..k]);
        i = k;
    }
    out
}

/// Resolved CSSOM value of a property for a node, as a CSS string.
pub(crate) fn computed_value(n: NodeRef, prop: &str) -> Option<String> {
    style_value(n, prop, ValueStage::Resolved)
}

#[derive(Clone, Copy, PartialEq)]
enum ValueStage { Computed, Resolved }

// These properties are already expressed in CSS pixels. In particular,
// an inherited text outline keeps the parent's computed width, then
// follows the zoom of the element where the glyphs are drawn.
fn stored_unzoomed(prop: &str) -> bool {
    matches!(prop, "zoom" | "-webkit-text-stroke" | "-webkit-text-stroke-width")
}

fn style_value(n: NodeRef, prop: &str, stage: ValueStage) -> Option<String> {
    if ZOOM_NESTED.with(|z| z.replace(true)) {
        return computed_value_inner(n, prop, stage);
    }
    let value = computed_value_inner(n, prop, stage);
    ZOOM_NESTED.with(|z| z.set(false));
    let value = value?;
    if stored_unzoomed(prop) || (prop == "transform" && stage == ValueStage::Computed) {
        return Some(value);
    }
    let style = match frame_id_of(n.doc) {
        Some(frame) => with_env(|env| env.frame_computed_style(frame, n.node)),
        None if n.doc == 0 => with_env(|env| env.computed_style(n.node)),
        None => None,
    };
    // (SVG presentation values are the declared tokens, not zoomed lengths.)
    let svg_declared = matches!(prop, "cx" | "cy" | "r" | "rx" | "ry" | "x" | "y")
        || n.doc == 0 && (svg::handles(prop)
            || (matches!(prop, "width" | "height" | "inline-size" | "block-size")
                && with_doc(0, |doc| svg::interior(doc, n.node))));
    Some(match style {
        Some(s) if s.effective_zoom != 1.0 && !svg_declared => unzoom_css(&value, s.effective_zoom),
        _ => value,
    })
}

/// Typed OM exposes computed box properties. A percentage, auto size,
/// or template track list remains meaningful without a layout box.
fn computed_box_value(s: &ComputedStyle, prop: &str) -> Option<String> {
    use rabbithole_style::Length;
    let length = match prop {
        "transform" => return Some(transforms::computed(s, None)),
        "border-top-width" => return Some(px(s.computed_border_widths().top)),
        "border-right-width" => return Some(px(s.computed_border_widths().right)),
        "border-bottom-width" => return Some(px(s.computed_border_widths().bottom)),
        "border-left-width" => return Some(px(s.computed_border_widths().left)),
        // A number inherits and computes as the number.
        "line-height" => return s.line_height_number.map(|n| n.to_string()),
        "width" => &s.width,
        "height" => &s.height,
        "min-width" => &s.min_width,
        "min-height" => &s.min_height,
        "max-width" if s.max_width.is_auto() => return Some("none".into()),
        "max-height" if s.max_height.is_auto() => return Some("none".into()),
        "max-width" => &s.max_width,
        "max-height" => &s.max_height,
        "margin-top" => &s.margin.top,
        "margin-right" => &s.margin.right,
        "margin-bottom" => &s.margin.bottom,
        "margin-left" => &s.margin.left,
        "padding" => return Some(padding_css(s, None)),
        "padding-top" => &s.padding.top,
        "padding-right" => &s.padding.right,
        "padding-bottom" => &s.padding.bottom,
        "padding-left" => &s.padding.left,
        "top" => &s.inset.top,
        "right" => &s.inset.right,
        "bottom" => &s.inset.bottom,
        "left" => &s.inset.left,
        "grid-template-columns" => return Some(grid::computed(&s.grid_template_columns)),
        "grid-template-rows" => return Some(grid::computed(&s.grid_template_rows)),
        _ => return None,
    };
    if prop.starts_with("padding-") {
        match length {
            Length::Percent(v) if *v < 0.0 => return Some("0%".into()),
            Length::Px(v) if *v < 0.0 => return Some("0px".into()),
            _ => {}
        }
    }
    // Typed OM reads the computed dimension directly. The resolved box
    // value is separately rounded to the precision of CSS pixel geometry.
    if let Length::Px(v) = length {
        return Some(format!("{}px", v + 0.0));
    }
    Some(position_css(length))
}

/// Whether `min-width` / `min-height: auto` keeps the keyword as resolved
/// value: the element generates a box (neither it nor an ancestor is
/// `display: none`) and is a flex or grid item (its parent, looking through
/// `display: contents` ones, is a flex or grid container) or has a
/// non-default `aspect-ratio` (CSS Sizing 4, csswg-drafts issue 11716).
fn preserves_auto_min_size(n: NodeRef, style: &ComputedStyle) -> bool {
    if style.display == Display::None {
        return false;
    }
    let mut parent = None;
    let mut cur = with_doc(n.doc, |doc| doc.flat_parent(n.node));
    while let Some(p) = cur {
        if !with_doc(n.doc, |doc| doc.element(p).is_some()) {
            break;
        }
        let Some(ps) = with_env(|env| env.computed_style(p)) else { break };
        match ps.display {
            Display::None => return false,
            Display::Contents => {}
            display => {
                if parent.is_none() {
                    parent = Some(matches!(display, Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid));
                }
            }
        }
        cur = with_doc(n.doc, |doc| doc.flat_parent(p));
    }
    parent == Some(true) || style.aspect_ratio_terms.is_some()
}

/// The styles (and presentation attributes) from `node` up, through which an
/// SVG painting property inherits, after those already in `chain`. None
/// when the first one has no style.
fn svg_chain(prop: &str, node: rabbithole_dom::NodeId, mut chain: Vec<(std::rc::Rc<ComputedStyle>, Option<String>)>) -> Option<Vec<(std::rc::Rc<ComputedStyle>, Option<String>)>> {
    let presentation = rabbithole_style::cascade::svg_paint_for_color(prop).unwrap_or(prop);
    let mut cur = Some(node);
    while let Some(node) = cur {
        if with_doc(0, |doc| doc.element(node).is_some()) {
            // (The presentation attribute of an SVG element, except an
            // animation element's own fill.)
            let attribute = with_doc(0, |doc| doc.element(node).filter(|e| e.ns == rabbithole_dom::Namespace::Svg
                && !(presentation == "fill" && matches!(e.tag.as_str(), "animate" | "animateMotion" | "animateTransform" | "set")))
                .and_then(|e| {
                    if prop == "d" && !e.tag.eq_ignore_ascii_case("path") { return None; }
                    if prop == "path-length" {
                        let raw = e.attr("pathLength").or_else(|| e.attr("pathlength"))?;
                        let n: f32 = raw.trim().parse().ok()?;
                        return (n >= 0.0 && n.is_finite()).then(|| raw.to_string());
                    }
                    e.attr(presentation).map(str::to_string)
                }));
            match with_env(|env| env.computed_style(node)) {
                Some(s) => chain.push((s, attribute)),
                None if chain.is_empty() => return None,
                None => break,
            }
        }
        // The page cascade already resolved explicit d inheritance.
        if prop == "d" { break; }
        cur = with_doc(0, |doc| doc.flat_parent(node));
    }
    Some(chain)
}

fn computed_value_inner(n: NodeRef, prop: &str, stage: ValueStage) -> Option<String> {
    let prop = match prop {
        "-webkit-transform" => "transform",
        "-webkit-perspective" => "perspective",
        p => p,
    };
    // SVG painting properties: declared tokens, inherited here.
    if prop == "marker" {
        let [start, mid, end] = rabbithole_style::cascade::MARKER_LONGHANDS;
        let first = computed_value_inner(n, start, stage)?;
        return Some(if computed_value_inner(n, mid, stage)? == first && computed_value_inner(n, end, stage)? == first {
            first
        } else {
            String::new()
        });
    }
    if n.doc == 0 && svg::handles(prop) {
        return svg::computed(prop, &svg_chain(prop, n.node, Vec::new())?);
    }
    // Geometry and transform presentation attributes of SVG elements.
    if n.doc == 0 && matches!(prop, "cx" | "cy" | "r" | "rx" | "ry" | "x" | "y" | "width" | "height" | "transform") {
        let names = [prop, "gradientTransform", "patternTransform"];
        let element = with_doc(0, |doc| doc.element(n.node).filter(|e| e.ns == rabbithole_dom::Namespace::Svg)
            .map(|e| (e.tag.clone(), names.map(|k| e.attr(k).map(str::to_string)), svg::interior(doc, n.node))));
        if let Some((tag, values, interior)) = element {
            if let Some(s) = with_env(|env| env.computed_style(n.node)) {
                let attr = |name: &str| names.iter().position(|k| *k == name).and_then(|i| values[i].clone());
                if interior && matches!(prop, "width" | "height") {
                    return Some(svg::size(n.node, &tag, prop, values[0].as_deref(), &s, stage));
                }
                if let Some(v) = svg::geometry_attribute(&tag, prop, &attr, &s) {
                    return Some(v);
                }
            }
        }
    }
    // Border shorthands: their sides' width, style and color, when the
    // sides agree.
    // Flow-relative border shorthands: their sides (in the element's
    // writing mode) when they agree.
    if prop.starts_with("border-block") || prop.starts_with("border-inline") {
        if let Some(sides) = border_sides(prop) {
            let parts: Option<Vec<Vec<String>>> = sides.iter().map(|side| side.iter().map(|l| computed_value_inner(n, l, stage)).collect()).collect();
            if let Some(parts) = parts {
                return Some(if parts.windows(2).all(|w| w[0] == w[1]) { parts[0].join(" ") } else { String::new() });
            }
        }
    }
    // Flow-relative box shorthands combine their longhands.
    if let Some(longhands) = box_longhands(prop).filter(|_| prop.contains("-block") || prop.contains("-inline") || matches!(prop, "margin" | "inset" | "border-width" | "border-style")) {
        let values: Vec<String> = longhands.iter().map(|l| computed_value_inner(n, l, stage)).collect::<Option<_>>()?;
        let texts: Vec<&str> = values.iter().map(String::as_str).collect();
        return Some(combine_box(&texts).unwrap_or_default());
    }
    // Flow-relative properties read their physical associates.
    if prop.contains("inline") || prop.contains("block") || prop.starts_with("border-start-") || prop.starts_with("border-end-") {
        let style = match frame_id_of(n.doc) {
            Some(frame) => with_env(|env| env.frame_computed_style(frame, n.node)),
            None if n.doc == 0 => with_env(|env| env.computed_style(n.node)),
            None => None,
        };
        if let Some(physical) = style.and_then(|s| physical_property(prop, s.writing_mode, s.direction == rabbithole_style::Direction::Rtl)) {
            return computed_value_inner(n, &physical, stage);
        }
    }
    if let Some(frame) = frame_id_of(n.doc) {
        // A same-origin frame's document. Grid templates have a dedicated
        // final-layout query; the other existing frame values use style.
        let s = with_env(|env| env.frame_computed_style(frame, n.node))?;
        if prop == "content" { return Some(generated::computed(&s, Some(n))); }
        let s = anchor_style(n, None, prop, Some(frame), s);
        if stage == ValueStage::Computed {
            if let Some(value) = computed_box_value(&s, prop) { return Some(value); }
        }
        if let Some(rows) = grid::axis(prop).filter(|_| matches!(s.display, Display::Grid | Display::InlineGrid)) {
            if let Some(tracks) = with_env(|env| env.frame_used_grid_tracks(frame, n.node, rows)) {
                return Some(grid::used(&tracks));
            }
        }
        if let Some(value) = resolved_inset(n, &s, prop) { return Some(value); }
        return Some(computed_from_style(&s, prop, Default::default(), Default::default()));
    }
    if n.doc != 0 {
        return None;
    }
    // Style first (cheap: computed on demand when the DOM changed); the
    // layout box only when the value actually depends on it, so scripts
    // that interleave style writes and reads don't force full layouts.
    let style = with_env(|env| env.computed_style(n.node))?;
    if prop == "content" { return Some(generated::computed(&style, Some(n))); }
    // Anchor queries and the winning @position-try rule affect computed
    // values too. Ordinary percentages stay unresolved in Typed OM.
    let s = anchor_style(n, None, prop, None, style);
    // CSS Flexbox 1 section 4.5: `min-width` / `min-height: auto` is a keyword
    // only for flex and grid items and boxes with an `aspect-ratio`; anywhere
    // else (and without a box) it resolves to 0px. (After the anchor functions
    // and the winning @position-try rule: they can set or reset the keyword.)
    if stage == ValueStage::Resolved && ((prop == "min-width" && s.min_width.is_auto()) || (prop == "min-height" && s.min_height.is_auto()))
        && !preserves_auto_min_size(n, &s)
    {
        return Some("0px".into());
    }
    if stage == ValueStage::Computed {
        if let Some(value) = computed_box_value(&s, prop) { return Some(value); }
    }
    if let Some(value) = resolved_inset(n, &s, prop) { return Some(value); }
    let pct = |l: &rabbithole_style::Length| matches!(l, rabbithole_style::Length::Percent(_) | rabbithole_style::Length::Calc(..) | rabbithole_style::Length::Math(_));
    let needs_box = match prop {
        "grid-template-columns" | "grid-template-rows" => true,
        "width" | "height" | "inline-size" | "block-size" => true,
        "transform" => !s.transform.is_empty(),
        "transform-origin" => pct(&s.transform_origin.0) || pct(&s.transform_origin.1),
        // (Without 3D properties the origin is the initial `50% 50%`.)
        "perspective-origin" => s.transform3d.as_ref().is_none_or(|t| pct(&t.perspective_origin.0) || pct(&t.perspective_origin.1)),
        "margin-top" => pct(&s.margin.top) || s.margin.top.is_auto(),
        "margin-right" => pct(&s.margin.right) || s.margin.right.is_auto(),
        "margin-bottom" => pct(&s.margin.bottom) || s.margin.bottom.is_auto(),
        "margin-left" => pct(&s.margin.left) || s.margin.left.is_auto(),
        "padding" => !matches!(s.display, Display::None | Display::Contents) && padding_lengths(&s).into_iter().any(pct),
        "padding-top" => pct(&s.padding.top),
        "padding-right" => pct(&s.padding.right),
        "padding-bottom" => pct(&s.padding.bottom),
        "padding-left" => pct(&s.padding.left),
        // (The computed value of the minimum and maximum sizes is not
        // resolved against the containing block: CSSOM only resolves the
        // properties it lists.)
        _ => false,
    };
    let s = if needs_box {
        // Geometry needs an up-to-date layout (and the style it used).
        let (st, _) = with_env(|env| {
            env.ensure_layout();
            (env.computed_style(n.node), ())
        });
        st.map_or(s, |style| anchor_style(n,None,prop,None,style))
    } else {
        s
    };
    if let Some(rows) = grid::axis(prop) {
        // Legacy internal layout (for example frameset) may use Grid boxes
        // without making the element a CSS grid container.
        let used = if matches!(s.display, Display::Grid | Display::InlineGrid) {
            with_env(|env| env.used_grid_tracks(n.node, rows))
        } else { None };
        return Some(used
            .map(|tracks| grid::used(&tracks))
            .unwrap_or_else(|| grid::computed(if rows { &s.grid_template_rows } else { &s.grid_template_columns })));
    }
    // Percentage margins and paddings resolve to their used values (of
    // grid items, against the grid area).
    if prop == "padding" && needs_box {
        let used = with_env(|env| env.used_box_edges(n.node)).map(|(_, padding)| padding);
        return Some(padding_css(&s, used));
    }
    let edge = match prop {
        "margin-top" => Some((true, 0)), "margin-right" => Some((true, 1)), "margin-bottom" => Some((true, 2)), "margin-left" => Some((true, 3)),
        "padding-top" => Some((false, 0)), "padding-right" => Some((false, 1)), "padding-bottom" => Some((false, 2)), "padding-left" => Some((false, 3)),
        _ => None,
    };
    if let Some((margin, i)) = edge.filter(|_| needs_box) {
        if let Some((m, p)) = with_env(|env| env.used_box_edges(n.node)) {
            return Some(px(if margin { m[i] } else { p[i] }));
        }
    }
    // (An empty inline element has a place, but no box.)
    let rect = if needs_box { with_env(|env| env.node_rect(n.node).filter(|r| r.w > 0.0 || r.h > 0.0 || s.display != Display::Inline || env.used_box_edges(n.node).is_some())) } else { None };
    if needs_box && matches!(prop, "width" | "height") && rect.is_none() {
        // No layout box: the resolved value is the computed value.
        let l = if prop == "width" { &s.width } else { &s.height };
        return Some(computed_length_css(l));
    }
    let mut r = rect.unwrap_or_default();
    // (Classic scrollbars are no part of the content box.)
    if needs_box && matches!(prop, "width" | "height") && s.box_sizing != rabbithole_style::BoxSizing::BorderBox {
        let bars = with_env(|env| env.scrollbar_space(n.node));
        r.w -= bars.0;
        r.h -= bars.1;
    }
    let pct_padding = padding_lengths(&s).into_iter().any(pct);
    let cb = if needs_box && prop != "transform" && (!matches!(prop, "width" | "height" | "inline-size" | "block-size") || pct_padding) {
        containing_block(n, s.position, false)
    } else {
        Default::default()
    };
    Some(computed_from_style(&s, prop, r, cb))
}

/// A computed value read from a style alone (no layout box).
pub(crate) fn computed_value_of_style(s: &ComputedStyle, prop: &str) -> String {
    let value = match prop {
        "width" => computed_length_css(&s.width),
        "height" => computed_length_css(&s.height),
        _ => computed_from_style(s, prop, Default::default(), Default::default()),
    };
    if stored_unzoomed(prop) { value } else { unzoom_css(&value, s.effective_zoom) }
}

/// The resolved value of `prop` on a pseudo-element of `n`: the used value
/// of the properties CSSOM lists for it when the pseudo-element has a box,
/// else the computed one.
fn pseudo_value(n: NodeRef, pseudo: PseudoElement, prop: &str, s: std::rc::Rc<ComputedStyle>) -> String {
    let one = |p: &str| pseudo_value(n, pseudo, p, s.clone());
    // Shorthands combine their longhands, each resolved on the
    // pseudo-element's own box.
    if prop.starts_with("border-block") || prop.starts_with("border-inline") {
        if let Some(sides) = border_sides(prop) {
            let parts: Vec<Vec<String>> = sides.iter().map(|side| side.iter().map(|l| one(l)).collect()).collect();
            return if parts.windows(2).all(|w| w[0] == w[1]) { parts[0].join(" ") } else { String::new() };
        }
    }
    if let Some(longhands) = box_longhands(prop).filter(|_| prop.contains("-block") || prop.contains("-inline") || matches!(prop, "margin" | "padding" | "inset" | "border-width" | "border-style")) {
        let values: Vec<String> = longhands.iter().map(|l| one(l)).collect();
        let texts: Vec<&str> = values.iter().map(String::as_str).collect();
        return combine_box(&texts).unwrap_or_default();
    }
    if prop == "marker" {
        let [start, mid, end] = rabbithole_style::cascade::MARKER_LONGHANDS.map(&one);
        return if start == mid && mid == end { start } else { String::new() };
    }
    // SVG painting properties: declared tokens, inherited from the
    // originating element.
    if svg::handles(prop) {
        return svg_chain(prop, n.node, vec![(s.clone(), None)]).and_then(|chain| svg::computed(prop, &chain)).unwrap_or_default();
    }
    let name = physical_property(prop, s.writing_mode, s.direction == rabbithole_style::Direction::Rtl).unwrap_or_else(|| prop.to_string());
    let fixed = |l: &Length| matches!(l, Length::Px(_));
    let edge = match name.as_str() {
        "margin-top" => Some((&s.margin.top, true, 0)),
        "margin-right" => Some((&s.margin.right, true, 1)),
        "margin-bottom" => Some((&s.margin.bottom, true, 2)),
        "margin-left" => Some((&s.margin.left, true, 3)),
        "padding-top" => Some((&s.padding.top, false, 0)),
        "padding-right" => Some((&s.padding.right, false, 1)),
        "padding-bottom" => Some((&s.padding.bottom, false, 2)),
        "padding-left" => Some((&s.padding.left, false, 3)),
        _ => None,
    };
    let used = || with_env(|env| env.pseudo_box(n.node, pseudo));
    let value = match name.as_str() {
        size @ ("width" | "height") => {
            let (border, horizontal) = (&s.border_width, size == "width");
            match used().filter(|_| !matches!(s.display, Display::None | Display::Contents)) {
                Some(b) => {
                    let (full, edges) = if horizontal {
                        (b.rect.w, border.left + border.right + b.padding[1] + b.padding[3])
                    } else {
                        (b.rect.h, border.top + border.bottom + b.padding[0] + b.padding[2])
                    };
                    px(if s.box_sizing == rabbithole_style::BoxSizing::BorderBox { full } else { (full - edges).max(0.0) })
                }
                None => computed_length_css(if horizontal { &s.width } else { &s.height }),
            }
        }
        inset @ ("top" | "right" | "bottom" | "left") => {
            let start = (pseudo != PseudoElement::Backdrop).then_some(n.node);
            resolved_inset_of(&s, inset, || used().map(|b| b.rect), || containing_block_from(n, start, s.position, true)).unwrap_or_default()
        }
        _ => match edge.filter(|(l, _, _)| !fixed(l)) {
            Some((l, margin, i)) => match used() {
                Some(b) => px(if margin { b.margin[i] } else { b.padding[i] }),
                None => position_css(l),
            },
            None => {
                // (Percentages of these refer to the box itself.)
                let sized = match prop {
                    "transform" => !s.transform.is_empty(),
                    "transform-origin" | "perspective-origin" => true,
                    _ => false,
                };
                let rect = if sized { used().map(|b| b.rect) } else { None };
                computed_from_style(&s, &name, rect.unwrap_or_default(), Default::default())
            }
        },
    };
    if s.effective_zoom == 1.0 || stored_unzoomed(prop) { value } else { unzoom_css(&value, s.effective_zoom) }
}

fn layout_rect(n: NodeRef) -> Option<rabbithole_gfx::Rect> {
    if n.doc == 0 {
        return with_env(|env| env.node_rect(n.node));
    }
    frame_id_of(n.doc).and_then(|frame| with_env(|env| env.frame_node_rect(frame, n.node)))
}

/// CSSOM returns the computed inset for unpositioned elements and elements
/// without a layout box. Positioned boxes resolve percentages, and relative
/// and absolutely positioned boxes also expose used values for auto insets.
fn resolved_inset(n: NodeRef, s: &ComputedStyle, prop: &str) -> Option<String> {
    resolved_inset_of(s, prop, || layout_rect(n), || containing_block(n, s.position, true))
}

/// The same for a box with the border rectangle `rect` (`None` without a
/// box) in the containing block `cb`.
fn resolved_inset_of(
    s: &ComputedStyle, prop: &str, rect: impl FnOnce() -> Option<rabbithole_gfx::Rect>, cb: impl FnOnce() -> rabbithole_gfx::Rect,
) -> Option<String> {
    let (value, opposite, vertical, start) = match prop {
        "top" => (&s.inset.top, &s.inset.bottom, true, true),
        "bottom" => (&s.inset.bottom, &s.inset.top, true, false),
        "left" => (&s.inset.left, &s.inset.right, false, true),
        "right" => (&s.inset.right, &s.inset.left, false, false),
        _ => return None,
    };
    if s.position == Position::Static || matches!(s.display, Display::None | Display::Contents)
        || matches!(value, Length::Px(_)) || (value.is_auto() && s.position == Position::Sticky) {
        return Some(position_css(value));
    }
    let Some(rect) = rect() else { return Some(position_css(value)); };
    let cb = cb();
    let base = if vertical { cb.h } else { cb.w };
    if !value.is_auto() && !value.is_anchor_query() { return Some(length_css(value, base)); }
    if s.position == Position::Relative {
        let offset = -opposite.resolve_or_zero(base);
        return Some(px(if offset == 0.0 { 0.0 } else { offset }));
    }
    let (origin, extent, margin_start, margin_end) = if vertical {
        (rect.y - cb.y, rect.h, s.margin.top, s.margin.bottom)
    } else {
        (rect.x - cb.x, rect.w, s.margin.left, s.margin.right)
    };
    let offset = if start { origin - margin_start.resolve_or_zero(cb.w) } else { base - origin - extent - margin_end.resolve_or_zero(cb.w) };
    Some(px(offset))
}

/// The containing block of `node` (after layout), the base of its
/// percentage margins, padding, insets and min/max sizes: the padding box
/// of the nearest positioned ancestor for absolute positioning, the
/// viewport for fixed, else the parent's content box.
fn containing_block(n: NodeRef, position: Position, sticky_inset: bool) -> rabbithole_gfx::Rect {
    let parent = with_doc(n.doc, |doc| doc.flat_parent(n.node));
    containing_block_from(n, parent, position, sticky_inset)
}

/// The containing block of a box in the document of `n` whose nearest
/// element around it is `cur`.
fn containing_block_from(n: NodeRef, mut cur: Option<rabbithole_dom::NodeId>, position: Position, sticky_inset: bool) -> rabbithole_gfx::Rect {
    let viewport = || {
        let (w, h) = with_env(|env| {
            if n.doc == 0 { env.viewport() } else { frame_id_of(n.doc).and_then(|frame| env.frame_viewport(frame)).unwrap_or_default() }
        });
        rabbithole_gfx::Rect { x: 0.0, y: 0.0, w, h }
    };
    let out_of_flow = matches!(position, Position::Fixed | Position::Absolute);
    while let Some(p) = cur {
        let is_element = with_doc(n.doc, |doc| doc.element(p).is_some());
        if !is_element {
            break;
        }
        let ps = with_env(|env| {
            if n.doc == 0 { env.computed_style(p) } else { frame_id_of(n.doc).and_then(|frame| env.frame_computed_style(frame, p)) }
        });
        if let Some(ps) = ps.filter(|ps| ps.display != Display::Contents && match position {
            Position::Fixed => ps.establishes_fixed_containing_block(),
            Position::Absolute => ps.position != Position::Static || ps.establishes_fixed_containing_block(),
            Position::Sticky if sticky_inset => [ps.overflow_x, ps.overflow_y].into_iter()
                .any(|o| !matches!(o, rabbithole_style::Overflow::Visible | rabbithole_style::Overflow::Clip)),
            _ => ps.display != Display::Inline,
        }) {
            if let Some(pr) = layout_rect(NodeRef { doc: n.doc, node: p }) {
                let b = &ps.border_width;
                let (mut x, mut y, mut w, mut h) = (pr.x + b.left, pr.y + b.top, pr.w - b.left - b.right, pr.h - b.top - b.bottom);
                if !out_of_flow {
                    let pw = w;
                    let pad = &ps.padding;
                    let (pl, pt) = (pad.left.resolve_or_zero(pw), pad.top.resolve_or_zero(pw));
                    x += pl;
                    y += pt;
                    w -= pl + pad.right.resolve_or_zero(pw);
                    h -= pt + pad.bottom.resolve_or_zero(pw);
                }
                return rabbithole_gfx::Rect { x, y, w: w.max(0.0), h: h.max(0.0) };
            }
        }
        cur = with_doc(n.doc, |doc| doc.flat_parent(p));
    }
    viewport()
}

/// A computed value from the style (and the border box `r` and the
/// containing block `cb`, for values that depend on layout).
fn computed_from_style(s: &ComputedStyle, prop: &str, r: rabbithole_gfx::Rect, cb: rabbithole_gfx::Rect) -> String {
    if let Some(group) = corner_groups::shorthand(prop) {
        return corners::computed(group, s);
    }
    // Border shorthands: their sides' width, style and color, when the
    // sides agree.
    if let Some(sides) = border_sides(prop) {
        let parts: Vec<Vec<String>> = sides.iter().map(|side| side.iter().map(|l| computed_from_style(s, l, r, cb)).collect()).collect();
        return if parts.windows(2).all(|w| w[0] == w[1]) && parts[0].iter().all(|v| !v.is_empty()) { parts[0].join(" ") } else { String::new() };
    }
    if let Some(longhand) = page_break_longhand(prop) {
        return page_break_reading(prop, &computed_from_style(s, longhand, r, cb));
    }
    if prop == "background" {
        return background::computed_shorthand(&|l| computed_from_style(s, l, r, cb));
    }
    if let Some(value) = background::computed(s, prop) { return value; }
    if prop == "mask" {
        let values = ["mask-image", "mask-position", "mask-size", "mask-repeat", "mask-origin", "mask-clip", "mask-composite", "mask-mode"]
            .map(|l| computed_from_style(s, l, r, cb));
        return mask::serialize_layers(&values).unwrap_or_default();
    }
    if let Some(value) = gaps::computed(s, prop) { return value; }
    if let Some(value) = rabbithole_style::props::trigger::computed(s, prop) { return value; }
    if let Some(value) = rabbithole_style::props::timeline::computed_css(s, prop) { return value; }
    if let Some(value) = rabbithole_style::props::keyword_props::computed(s, prop) { return value; }
    match prop {
        "zoom" => return fmt_num(s.zoom),
        "font-palette" => return s.rare.as_ref().and_then(|r| r.font_palette().map(|p| &**p)).unwrap_or("normal").to_string(),
        "hyphenate-limit-chars" => return hyphenate_chars_css(s.rare().hyphenate_limit_chars()),
        "hyphenate-limit-lines" => return s.rare.as_ref().and_then(|r| r.hyphenate_limit_lines()).map_or_else(|| "no-limit".to_string(), |n| n.to_string()),
        "shape-image-threshold" => return images::number(s.rare.as_ref().map_or(0.0, |r| r.shape_image_threshold())),
        _ => {}
    }
    if scroll_edge_property(prop) {
        let edges = s.rare.as_ref().and_then(|r| r.scroll()).cloned().unwrap_or_default();
        let padding = prop.starts_with("scroll-padding");
        let one = |i: usize| if padding {
            match edges.padding[i] { Length::Auto => "auto".to_string(), l => position_css(&l) }
        } else { px(edges.margin[i]) };
        let side = match prop.rsplit('-').next() { Some("top") => Some(0), Some("right") => Some(1), Some("bottom") => Some(2), Some("left") => Some(3), _ => None };
        match side {
            Some(i) => return one(i),
            None if matches!(prop, "scroll-padding" | "scroll-margin") => {
                let v = [one(0), one(1), one(2), one(3)];
                return combine_box(&[&v[0], &v[1], &v[2], &v[3]]).unwrap_or_default();
            }
            None => {}
        }
    }
    if let Some(value) = alignment::computed(s, prop) { return value; }
    if let Some(value) = keywords::computed(s, prop) { return value; }
    if let Some(value) = fonts::computed(s, prop, &|| computed_from_style(s, "font-family", r, cb)) { return value; }
    match prop {
        "grid-template-columns" => grid::computed(&s.grid_template_columns),
        "grid-template-rows" => grid::computed(&s.grid_template_rows),
        "grid-auto-columns" => grid::auto_tracks(&s.grid_auto_columns),
        "grid-auto-rows" => grid::auto_tracks(&s.grid_auto_rows),
        "grid-auto-flow" => rabbithole_style::props::grid_css::auto_flow_css(s.grid_auto_flow).into(),
        "grid-template-areas" => rabbithole_style::props::grid_css::areas_computed(&s.grid_template_areas),
        "grid-row-start" => rabbithole_style::props::grid_css::line_css(&s.grid_row_start),
        "grid-row-end" => rabbithole_style::props::grid_css::line_css(&s.grid_row_end),
        "grid-column-start" => rabbithole_style::props::grid_css::line_css(&s.grid_column_start),
        "grid-column-end" => rabbithole_style::props::grid_css::line_css(&s.grid_column_end),
        "grid-lanes-direction" => rabbithole_style::props::grid_css::lanes_direction_css(&s.grid_lanes_direction),
        "grid-lanes-pack" => if s.grid_lanes_dense { "dense" } else { "normal" }.into(),
        "fit-tolerance" | "flow-tolerance" => match s.fit_tolerance {
            None => "normal".into(),
            Some(rabbithole_style::Length::Px(v)) if v.is_infinite() => "infinite".into(),
            Some(l) => position_css(&l),
        },
        "grid-row" | "grid-column" | "grid-area" | "grid-lanes" | "grid-template" | "grid" => {
            let get = |l: &str| Some(computed_from_style(s, l, r, cb));
            rabbithole_style::props::grid_css::shorthand(prop, &get).unwrap_or_default()
        }
        "display" => computed_display(s),
        "overlay" => if s.overlay { "auto" } else { "none" }.into(),
        "content-visibility" => if s.content_visibility_auto { "auto" } else if s.content_visibility_hidden { "hidden" } else { "visible" }.into(),
        "container-type" => rabbithole_style::props::misc::container_type_anchored_css(s.container_size, s.container_inline, s.container_scroll_state, s.container_anchored),
        "container-name" => rabbithole_style::props::misc::container_names_css(s.container_names.as_deref()),
        "container" => {
            let name = rabbithole_style::props::misc::container_names_css(s.container_names.as_deref());
            let ty = rabbithole_style::props::misc::container_type_anchored_css(s.container_size, s.container_inline, s.container_scroll_state, s.container_anchored);
            if ty == "normal" { name } else { format!("{name} / {ty}") }
        }
        "reading-flow" => s.reading_flow.keyword().to_string(),
        "reading-order" => s.reading_order.to_string(),
        "table-layout" => if s.table_layout_fixed { "fixed" } else { "auto" }.into(),
        "border-collapse" => if s.border_collapse { "collapse" } else { "separate" }.into(),
        "border-spacing" => {
            let (horizontal, vertical) = s.border_spacing;
            if horizontal == vertical { px(horizontal) } else { format!("{} {}", px(horizontal), px(vertical)) }
        }
        "caption-side" => if s.caption_side_bottom { "bottom" } else { "top" }.into(),
        "empty-cells" => if s.empty_cells_hide { "hide" } else { "show" }.into(),
        "column-count" => s.column_count.map_or_else(|| "auto".into(), |n| n.to_string()),
        "column-width" => s.column_width.map_or_else(|| "auto".into(), px),
        "columns" => {
            let wc = match (s.column_width, s.column_count) {
                (None, None) => "auto".into(),
                (Some(w), None) => px(w),
                (None, Some(n)) => n.to_string(),
                (Some(w), Some(n)) => format!("{} {n}", px(w)),
            };
            match s.column_height {
                Some(h) => format!("{wc} / {}", px(h)),
                None => wc,
            }
        }
        "column-height" => s.column_height.map_or_else(|| "auto".into(), px),
        "column-wrap" => ["auto", "nowrap", "wrap"][s.column_wrap.min(2) as usize].into(),
        "column-fill" => if s.column_fill_auto { "auto" } else { "balance" }.into(),
        "column-span" => if s.column_span_all { "all" } else { "none" }.into(),
        "column-rule-width" => px(s.column_rule_width),
        "column-rule-style" => rabbithole_style::props::multicol::rule_style_css(s.column_rule_style_kw).into(),
        "column-rule-color" => color_css(s.column_rule_color.unwrap_or(s.color)),
        // (Lists of gap decorations have no shorthand form.)
        "column-rule" if s.column_rule_list != 0 => String::new(),
        "column-rule" => {
            let kw = rabbithole_style::props::multicol::rule_style_css(s.column_rule_style_kw);
            let color = color_css(s.column_rule_color.unwrap_or(s.color));
            if kw == "none" { format!("{} {color}", px(s.column_rule_width)) } else { format!("{} {kw} {color}", px(s.column_rule_width)) }
        }
        "break-before" => rabbithole_style::props::multicol::break_css(s.break_before).into(),
        "break-after" => rabbithole_style::props::multicol::break_css(s.break_after).into(),
        "break-inside" => rabbithole_style::props::multicol::break_css(s.break_inside).into(),
        "orphans" => s.orphans.to_string(),
        "widows" => s.widows.to_string(),
        "column-gap" | "grid-column-gap" => {
            if s.column_gap_normal { "normal".into() } else { position_css(&s.column_gap) }
        }
        "row-gap" | "grid-row-gap" => {
            if s.row_gap_normal { "normal".into() } else { position_css(&s.row_gap) }
        }
        "gap" | "grid-gap" => {
            let (row, column) = (computed_from_style(s, "row-gap", r, cb), computed_from_style(s, "column-gap", r, cb));
            if row == column { row } else { format!("{row} {column}") }
        }
        "flex-basis" => match &s.computed_flex_basis() {
            _ if s.flex_basis_content => "content".into(),
            Length::Calc(px, pct) if *pct == 0.0 => {
                let op = if *px < 0.0 { "-" } else { "+" };
                format!("calc(0% {op} {}px)", effects::num(px.abs()))
            }
            l => position_css(l),
        },
        "aspect-ratio" => match s.aspect_ratio_terms {
            None => "auto".into(),
            Some((n, d)) => format!("{}{} / {}", if s.aspect_ratio_auto { "auto " } else { "" }, effects::num(n), effects::num(d)),
        },
        "flex" => format!("{} {} {}", effects::num(s.flex_grow), effects::num(s.flex_shrink), computed_from_style(s, "flex-basis", r, cb)),
        "shape-outside" => shapes::computed(s.shape_outside.as_deref(), s.shape_outside_position_explicit, rabbithole_style::ShapeBox::Margin),
        "shape-margin" => match s.shape_margin {
            Length::Px(v) => precise_px(v),
            ref other => position_css(other),
        },
        "offset-path" => match (&s.motion().ray, s.motion().path.as_deref()) {
            (Some(r), Some(rabbithole_style::ClipPath::Box(b))) => shapes::ray(r, *b),
            (_, Some(rabbithole_style::ClipPath::Url(url))) => format!("url({})", css_string(url)),
            // (A `path()` as written keeps its `H`, `V`, `S` and `T`.)
            (_, Some(rabbithole_style::ClipPath::Shape(rabbithole_style::BasicShape::Path { source: Some(data), .. }, rabbithole_style::ShapeBox::Border))) => shapes::computed_path(data),
            _ => shapes::computed(s.motion().path.as_deref(),s.motion().explicit_center,rabbithole_style::ShapeBox::Border),
        },
        "offset-distance" => position_css(&s.motion().distance),
        "offset-rotate" => {
            let v = s.motion().rotate;
            if v.follows_path && v.degrees == 0.0 { "auto".into() }
            else { format!("{}{}deg", if v.follows_path { "auto " } else { "" }, fmt_num(v.degrees)) }
        }
        "offset-position" | "offset-anchor" => {
            use rabbithole_style::props::motion::OffsetPosition;
            match if prop == "offset-position" { s.motion().position } else { s.motion().anchor } {
                OffsetPosition::Auto => "auto".into(), OffsetPosition::Normal => "normal".into(),
                OffsetPosition::Coordinates(x,y) => format!("{} {}",position_css(&x),position_css(&y)),
            }
        }
        "position-try" => s.position_try_order.shorthand_css(s.position_try_fallbacks.as_deref().unwrap_or_default(),true),
        "position-try-order" => s.position_try_order.css().into(),
        "position-visibility" => s.position_visibility.css().into(),
        "position-try-fallbacks" => rabbithole_style::props::anchor::TryOption::list_css(s.position_try_fallbacks.as_deref().unwrap_or_default(),true),
        "position-area" => s.position_area.to_css(true),
        "anchor-scope" => s.anchor_scope.to_css(),
        "anchor-name" => s.anchor_names.as_ref().map_or_else(|| "none".into(),|names| names.join(", ")),
        "position-anchor" => s.position_anchor.as_deref().unwrap_or("normal").into(),
        "position" => match s.position {
            Position::Static => "static",
            Position::Relative => "relative",
            Position::Absolute => "absolute",
            Position::Fixed => "fixed",
            Position::Sticky => "sticky",
        }
        .to_string(),
        "visibility" => if s.visibility_collapse && s.visibility == rabbithole_style::Visibility::Hidden { "collapse".into() } else if s.visibility == rabbithole_style::Visibility::Hidden { "hidden".into() } else { "visible".into() },
        "opacity" => format!("{}", s.opacity),
        "color" => s.color_components.as_ref().map_or_else(|| color_css(s.color), |c| c.to_css()),
        "background-color" => s.background_color_components.as_ref().map_or_else(|| color_css(s.background_color), |c| c.to_css()),
        "border-color" => {
            let colors = [s.border_color.top, s.border_color.right, s.border_color.bottom, s.border_color.left];
            let count = if colors[1] != colors[3] { 4 }
                else if colors[0] != colors[2] { 3 }
                else if colors[0] != colors[1] { 2 }
                else { 1 };
            colors[..count].iter().copied().map(color_css).collect::<Vec<_>>().join(" ")
        }
        "border-top-color" => color_css(s.border_color.top),
        "border-right-color" => color_css(s.border_color.right),
        "border-bottom-color" => color_css(s.border_color.bottom),
        "border-left-color" => color_css(s.border_color.left),
        "font-size" => px(s.font_size),
        "font-weight" => s.computed_font_weight().to_string(),
        "font-style" => fonts::style_css(s),
        "font-family" => {
            if let Some(all) = s.rare.as_ref().and_then(|r| r.font_generics()) {
                all.iter().map(|f| if fonts::is_generic(f) { f.clone() } else { fonts::family_name_css(f) }).collect::<Vec<_>>().join(", ")
            } else if s.font_family_list.is_empty() {
                match s.font_family {
                    rabbithole_gfx::Family::Sans | rabbithole_gfx::Family::System | rabbithole_gfx::Family::Default => "sans-serif".into(),
                    rabbithole_gfx::Family::Serif => "serif".into(),
                    rabbithole_gfx::Family::Mono => "monospace".into(),
                }
            } else {
                s.font_family_list.iter().map(|f| fonts::family_name_css(f)).collect::<Vec<_>>().join(", ")
            }
        }
        "line-height" => s.line_height.map(px).unwrap_or_else(|| "normal".into()),
        "width" if s.box_sizing == rabbithole_style::BoxSizing::BorderBox => px(r.w),
        "height" if s.box_sizing == rabbithole_style::BoxSizing::BorderBox => px(r.h),
        "width" => px(r.w - s.border_width.left - s.border_width.right - s.padding.left.resolve_or_zero(cb.w) - s.padding.right.resolve_or_zero(cb.w)),
        "height" => px(r.h - s.border_width.top - s.border_width.bottom - s.padding.top.resolve_or_zero(cb.w) - s.padding.bottom.resolve_or_zero(cb.w)),
        "margin-top" => length_css(&s.margin.top, cb.w),
        "margin-right" => length_css(&s.margin.right, cb.w),
        "margin-bottom" => length_css(&s.margin.bottom, cb.w),
        "margin-left" => length_css(&s.margin.left, cb.w),
        "padding" => padding_css(s, None),
        "padding-top" => length_css(&s.padding.top, cb.w),
        "padding-right" => length_css(&s.padding.right, cb.w),
        "padding-bottom" => length_css(&s.padding.bottom, cb.w),
        "padding-left" => length_css(&s.padding.left, cb.w),
        "border-top-width" => px(s.border_width.top),
        "border-right-width" => px(s.border_width.right),
        "border-bottom-width" => px(s.border_width.bottom),
        "border-left-width" => px(s.border_width.left),
        "top" => length_css(&s.inset.top, cb.h),
        "left" => length_css(&s.inset.left, cb.w),
        "right" => length_css(&s.inset.right, cb.w),
        "bottom" => length_css(&s.inset.bottom, cb.h),
        "z-index" => s.z_index.map(|z| z.to_string()).unwrap_or_else(|| "auto".into()),
        "overflow" | "overflow-x" | "overflow-y" | "overflow-block" | "overflow-inline" => {
            let word = |o: rabbithole_style::Overflow| match o {
                rabbithole_style::Overflow::Visible => "visible",
                rabbithole_style::Overflow::Hidden => "hidden",
                rabbithole_style::Overflow::Scroll => "scroll",
                rabbithole_style::Overflow::Auto => "auto",
                rabbithole_style::Overflow::Clip => "clip",
            };
            // A visible axis next to a scrolling or hidden one computes to auto.
            use rabbithole_style::Overflow as O;
            let (mut ox, mut oy) = (s.overflow_x, s.overflow_y);
            let fix = |o: O, other: O| if o == O::Visible && matches!(other, O::Hidden | O::Scroll | O::Auto) { O::Auto } else { o };
            (ox, oy) = (fix(ox, oy), fix(oy, ox));
            let vertical = s.writing_mode.is_vertical();
            match prop {
                "overflow-block" => word(if vertical { ox } else { oy }).to_string(),
                "overflow-inline" => word(if vertical { oy } else { ox }).to_string(),
                "overflow-y" => word(oy).to_string(),
                "overflow-x" => word(ox).to_string(),
                _ if ox == oy => word(ox).to_string(),
                _ => format!("{} {}", word(ox), word(oy)),
            }
        }
        "list-style-type" | "list-style-image" | "list-style" => generated::computed_marker(prop, s),
        "text-align" => match s.text_align {
            rabbithole_style::TextAlign::Start => "start",
            rabbithole_style::TextAlign::End => "end",
            rabbithole_style::TextAlign::Left => "left",
            rabbithole_style::TextAlign::Right => "right",
            rabbithole_style::TextAlign::Center => "center",
            rabbithole_style::TextAlign::Justify => "justify",
        }
        .to_string(),
        "white-space" => match (s.ws_collapse, s.ws_nowrap) {
            (0, false) => "normal",
            (0, true) => "nowrap",
            (1, true) => "pre",
            (1, false) => "pre-wrap",
            (2, false) => "pre-line",
            (3, false) => "break-spaces",
            (2, true) => "preserve-breaks nowrap",
            _ => "break-spaces nowrap",
        }
        .to_string(),
        "box-sizing" => if s.box_sizing == rabbithole_style::BoxSizing::BorderBox { "border-box".into() } else { "content-box".into() },
        "float" => match s.float {
            rabbithole_style::Float::Left if s.float_logical => "inline-start",
            rabbithole_style::Float::Right if s.float_logical => "inline-end",
            rabbithole_style::Float::None => "none",
            rabbithole_style::Float::Left => "left",
            rabbithole_style::Float::Right => "right",
        }
        .to_string(),
        "flex-direction" => match s.flex_direction {
            rabbithole_style::FlexDirection::Row => "row",
            rabbithole_style::FlexDirection::RowReverse => "row-reverse",
            rabbithole_style::FlexDirection::Column => "column",
            rabbithole_style::FlexDirection::ColumnReverse => "column-reverse",
        }
        .to_string(),
        "pointer-events" => s.pointer_events.as_str().into(),
        "cursor" => {
            let mut text = String::new();
            if let Some(candidates) = s.cursor_images() {
                for candidate in candidates.iter() {
                    text.push_str(&images::image(&candidate.image));
                    if let Some((x, y)) = candidate.hotspot {
                        text.push_str(&format!(" {} {}", effects::num(x), effects::num(y)));
                    }
                    text.push_str(", ");
                }
            }
            text.push_str(s.cursor);
            text
        }
        "transform" => {
            if s.transform.is_empty() {
                "none".into()
            } else if s.transform.iter().all(rabbithole_style::TransformOp::is_2d) {
                let m = rabbithole_style::transform_matrix(&s.transform, r.w, r.h, s.font_size);
                format!("matrix({}, {}, {}, {}, {}, {})", mnum(m[0]), mnum(m[1]), mnum(m[2]), mnum(m[3]), mnum(m[4]), mnum(m[5]))
            } else {
                let m = rabbithole_gfx::mat4::to_css(&rabbithole_style::transform_matrix_3d(&s.transform, r.w, r.h));
                if rabbithole_gfx::mat4::is_2d(&rabbithole_gfx::mat4::from_css(&m)) {
                    format!("matrix({}, {}, {}, {}, {}, {})", mnum(m[0]), mnum(m[1]), mnum(m[4]), mnum(m[5]), mnum(m[12]), mnum(m[13]))
                } else {
                    format!("matrix3d({})", m.iter().map(|v| mnum(*v)).collect::<Vec<_>>().join(", "))
                }
            }
        }
        "transform-box" => match s.transform3d.as_ref().map(|t| t.transform_box).unwrap_or_default() {
            rabbithole_style::TransformBox::ContentBox => "content-box",
            rabbithole_style::TransformBox::BorderBox => "border-box",
            rabbithole_style::TransformBox::FillBox => "fill-box",
            rabbithole_style::TransformBox::StrokeBox => "stroke-box",
            rabbithole_style::TransformBox::ViewBox => "view-box",
        }
        .to_string(),
        "transform-style" => if s.preserve_3d() { "preserve-3d".into() } else { "flat".into() },
        "backface-visibility" => if s.backface_hidden() { "hidden".into() } else { "visible".into() },
        "perspective" => s.perspective().map_or("none".into(), |d| format!("{}px", d)),
        "translate" | "rotate" | "scale" => {
            let t = s.transform3d.as_deref();
            let op = match prop {
                "translate" => t.and_then(|t| t.translate.as_ref()),
                "rotate" => t.and_then(|t| t.rotate.as_ref()),
                _ => t.and_then(|t| t.scale.as_ref()),
            };
            let len = |l: &rabbithole_style::Length, _base: f32| position_css(l);
            match op {
                None => "none".into(),
                Some(rabbithole_style::TransformOp::Translate3d(x, y, z)) => {
                    let (x, y) = (len(x, 0.0), len(y, 0.0));
                    if *z != 0.0 { format!("{x} {y} {z}px") } else if y != "0px" { format!("{x} {y}") } else { x }
                }
                Some(rabbithole_style::TransformOp::Rotate3d(x, y, z, a)) => {
                    // (Six significant digits: radians round-trip with noise.)
                    let deg = {
                        let v = f64::from(a.to_degrees());
                        let scale = if v == 0.0 || !v.is_finite() { 0 } else { (5 - v.abs().log10().floor() as i32).clamp(0, 6) };
                        let f = 10f64.powi(scale);
                        rabbithole_style::color_calc::fmt_number((v * f).round() / f)
                    };
                    // (An axis pointing the other way is the opposite angle.)
                    let neg = if deg.starts_with('-') { deg[1..].to_string() } else if deg == "0" { deg.clone() } else { format!("-{deg}") };
                    match (*x, *y, *z) {
                        (x, y, z) if x == 0.0 && y == 0.0 && z != 0.0 => format!("{}deg", if z > 0.0 { &deg } else { &neg }),
                        (x, y, z) if y == 0.0 && z == 0.0 && x != 0.0 => format!("x {}deg", if x > 0.0 { &deg } else { &neg }),
                        (x, y, z) if x == 0.0 && z == 0.0 && y != 0.0 => format!("y {}deg", if y > 0.0 { &deg } else { &neg }),
                        (x, y, z) => format!("{x} {y} {z} {deg}deg"),
                    }
                }
                Some(rabbithole_style::TransformOp::Scale3d(x, y, z)) => {
                    if *z != 1.0 { format!("{x} {y} {z}") } else if x != y { format!("{x} {y}") } else { format!("{x}") }
                }
                Some(_) => "none".into(),
            }
        }
        "text-decoration" | "text-decoration-line" => {
            let mut parts = Vec::new();
            if s.text_decoration.underline {
                parts.push("underline");
            }
            if s.text_decoration.overline {
                parts.push("overline");
            }
            if s.text_decoration.line_through {
                parts.push("line-through");
            }
            if parts.is_empty() { "none".into() } else { parts.join(" ") }
        }
        "corner-shape" => corners::shapes(s, &[0, 1, 2, 3]),
        name if corner_shape_property(name) => rabbithole_style::props::effects::corner_indices(name, s)
            .map(|indices| corners::shapes(s, &indices)).unwrap_or_default(),
        "border-top-left-radius" => radius_css(s, 0),
        "border-top-right-radius" => radius_css(s, 1),
        "border-bottom-right-radius" => radius_css(s, 2),
        "border-bottom-left-radius" => radius_css(s, 3),
        "border-top-style" => border_style_css(s.border_style.top).into(),
        "border-right-style" => border_style_css(s.border_style.right).into(),
        "border-bottom-style" => border_style_css(s.border_style.bottom).into(),
        "border-left-style" => border_style_css(s.border_style.left).into(),
        p if p.starts_with("border-block-") || p.starts_with("border-inline-") || p.starts_with("border-start-") || p.starts_with("border-end-") => {
            match physical_border_prop(p, s.direction == rabbithole_style::Direction::Rtl) {
                Some(phys) => computed_from_style(s, &phys, r, cb),
                None => String::new(),
            }
        }
        prop if border_image::handles(prop) => {
            let initial;
            let image = match s.border_image.as_deref() {
                Some(v) => v,
                None => { initial = rabbithole_style::BorderImage::default(); &initial }
            };
            if prop == "border-image" {
                let values = BORDER_IMAGE.map(|k| border_image_field(image, k));
                border_image::combine(values.each_ref().map(String::as_str))
            } else {
                border_image_field(image, prop)
            }
        }
        "cx" | "cy" | "r" | "rx" | "ry" | "x" | "y" => {
            let value = s.svg_length(prop).or_else(|| rabbithole_style::SvgGeometry::default().get(prop)).unwrap_or(Length::Px(0.0));
            svg::geometry_css(s, value)
        }
        "mask-border-source" | "mask-border-slice" | "mask-border-width" | "mask-border-outset" | "mask-border-repeat" | "mask-border-mode" => {
            mask_border_css(s.mask_border.as_deref().cloned().unwrap_or_default(), prop)
        }
        "text-combine-upright" | "-webkit-text-combine" => match s.text_combine_upright {
            0 => "none".into(),
            1 => "all".into(),
            n => format!("digits {}", n - 1),
        },
        "direction" => if s.direction == rabbithole_style::Direction::Rtl { "rtl".into() } else { "ltr".into() },
        "background-image" => images::layers(&s.background_layers),
        "mask-image" => images::layers(&s.mask_layers),
        "mask-repeat" | "mask-size" | "mask-position" | "mask-origin" | "mask-clip" | "mask-composite" | "mask-mode" => mask_layers_css(&s.mask_layers, prop),
        // (A `calc-size()` resolves like the other sizes: its animated form
        // does not serialize like the parsed one, and keeps the used size.)
        "min-width" => min_max_css(&s.min_width, cb.w),
        "max-width" => if s.max_width.is_auto() { "none".into() } else { min_max_css(&s.max_width, cb.w) },
        "min-height" => min_max_css(&s.min_height, cb.h),
        "max-height" => if s.max_height.is_auto() { "none".into() } else { min_max_css(&s.max_height, cb.h) },
        "letter-spacing" => match s.spacing_pct.map(|p| p[0]) {
            // (An animated value no longer matches its percentage.)
            Some((v, p)) if p != 0.0 && (v + p * s.font_size / 100.0 - s.letter_spacing).abs() < 1e-3 => {
                if v == 0.0 { format!("{}%", effects::num(p)) } else { position_css(&Length::Calc(v, p)) }
            }
            _ if s.letter_spacing == 0.0 => "normal".into(),
            _ => px(s.letter_spacing),
        },
        "text-indent" => {
            // (A mix of a percentage and no length is the percentage.)
            let mut v = match s.text_indent {
                Length::Calc(px, p) if px == 0.0 => format!("{}%", rabbithole_style::color_calc::fmt_number(f64::from(p))),
                ref l => position_css(l),
            };
            if s.text_indent_flags & 2 != 0 { v.push_str(" hanging"); }
            if s.text_indent_flags & 1 != 0 { v.push_str(" each-line"); }
            v
        }
        "text-transform" if s.text_transform_extra & 4 != 0 => "math-auto".to_string(),
        "text-transform" => {
            let case = match s.text_transform {
                rabbithole_style::TextTransform::None => "",
                rabbithole_style::TextTransform::Uppercase => "uppercase",
                rabbithole_style::TextTransform::Lowercase => "lowercase",
                rabbithole_style::TextTransform::Capitalize => "capitalize",
            };
            let mut parts: Vec<&str> = if case.is_empty() { Vec::new() } else { vec![case] };
            if s.text_transform_extra & 1 != 0 { parts.push("full-width"); }
            if s.text_transform_extra & 2 != 0 { parts.push("full-size-kana"); }
            if parts.is_empty() { "none".to_string() } else { parts.join(" ") }
        }
        "ruby-position" => if s.ruby_under { "under".into() } else { "over".into() },
        "vertical-align" => {
            use rabbithole_style::{props::keyword_props::declared, VerticalAlign as V};
            let align = declared(s, "alignment-baseline").map(String::from).or_else(|| match s.vertical_align {
                V::Middle => Some("middle".into()),
                V::TextTop => Some("text-top".into()),
                V::TextBottom => Some("text-bottom".into()),
                _ => None,
            });
            let shift = declared(s, "baseline-shift").map(String::from).or_else(|| match s.vertical_align {
                V::Top => Some("top".into()),
                V::Bottom => Some("bottom".into()),
                V::Sub => Some("sub".into()),
                V::Super => Some("super".into()),
                V::Length(v) => match declared(s, "-rh-vertical-align-shift") {
                    Some(text) => Some(text.into()),
                    None if v != 0.0 => Some(px(v)),
                    None => None,
                },
                _ => None,
            });
            let words: Vec<String> = declared(s, "baseline-source").map(String::from).into_iter().chain(align).chain(shift).collect();
            if words.is_empty() { "baseline".into() } else { words.join(" ") }
        }
        "filter" | "backdrop-filter" => {
            let list = if prop == "filter" { &s.filters } else { &s.backdrop_filters };
            // A value that names `currentcolor` is resolved again when it is
            // inherited, so its stored colors are right (one mixed with
            // another color is not the element's color).
            let named = s.current_color_deps.as_ref().is_some_and(|d| d.iter().any(|(n, _)| *n == prop));
            effects::filters(list, (!named).then_some(s.color))
        }
        "box-shadow" => effects::shadows(&s.box_shadow, true),
        "border-shape" => shapes::border_computed(s.border_shape.as_deref()),
        "clip-path" => match s.clip_path.as_deref() {
            Some(rabbithole_style::ClipPath::Url(id)) if id.contains(':') => format!("url(\"{id}\")"),
            Some(rabbithole_style::ClipPath::Url(id)) => format!("url(\"#{id}\")"),
            other => shapes::computed(other, true, rabbithole_style::ShapeBox::Border),
        },
        "text-shadow" => effects::shadows(&s.text_shadow, false),
        "word-spacing" => match s.spacing_pct.map(|p| p[1]) {
            // (An animated value no longer matches its percentage.)
            Some((v, p)) if p != 0.0 && (v + p * s.font_size / 100.0 - s.word_spacing).abs() < 1e-3 => {
                if v == 0.0 { format!("{}%", effects::num(p)) } else { position_css(&Length::Calc(v, p)) }
            }
            _ => px(s.word_spacing),
        },
        "-webkit-text-fill-color" => color_css(s.text_fill_color.unwrap_or(s.color)),
        "-webkit-text-stroke-width" => precise_px(s.text_stroke().width),
        "-webkit-text-stroke-color" => color_css(s.text_stroke().color.unwrap_or(s.color)),
        "-webkit-text-stroke" => {
            let stroke = s.text_stroke();
            format!("{} {}", precise_px(stroke.width), color_css(stroke.color.unwrap_or(s.color)))
        }
        "outline-width" => px(s.outline_width),
        "outline-color" => color_css(s.outline_color.unwrap_or(s.color)),
        "tab-size" => if s.tab_size_length { px(s.tab_size) } else { effects::num(s.tab_size) },
        "object-position" => format!("{} {}", position_css(&s.object_position.0), position_css(&s.object_position.1)),
        // (Percentages resolve against the border box when there is one.)
        "transform-origin" | "perspective-origin" => {
            let (x, y) = if prop == "transform-origin" { s.transform_origin } else { s.transform3d.as_ref().map_or((Length::Percent(50.0), Length::Percent(50.0)), |t| t.perspective_origin) };
            let side = |l: &Length, base: f32| if r.w > 0.0 || r.h > 0.0 { length_css(l, base) } else { position_css(l) };
            let mut out = format!("{} {}", side(&x, r.w), side(&y, r.h));
            let z = if prop == "transform-origin" { s.transform3d.as_ref().map_or(0.0, |t| t.origin_z) } else { 0.0 };
            if z != 0.0 {
                out.push(' ');
                out.push_str(&px(z));
            }
            out
        }
        "text-decoration-inset" => {
            let l = |v: &rabbithole_style::Length| match v {
                rabbithole_style::Length::Percent(p) => format!("{}%", effects::num(*p)),
                rabbithole_style::Length::Px(x) => px(*x),
                rabbithole_style::Length::Calc(x, p) if *x == 0.0 => format!("{}%", effects::num(*p)),
                rabbithole_style::Length::Calc(x, p) if *p == 0.0 => px(*x),
                rabbithole_style::Length::Calc(x, p) => calc_sum(effects::num(*p), *x),
                _ => "0px".into(),
            };
            let (a, b) = s.text_decoration_inset;
            if a == b { l(&a) } else { format!("{} {}", l(&a), l(&b)) }
        }
        "outline-offset" => if s.outline_offset_inset { "inset".into() } else { px(s.outline_offset) },
        "flex-grow" => effects::num(s.flex_grow),
        "flex-shrink" => effects::num(s.flex_shrink),
        "order" => s.order.to_string(),
        "user-select" => "auto".into(),
        "content" => generated::computed(s, None),
        p if p.starts_with("transition") || p.starts_with("animation") => timing_css(s, p).unwrap_or_default(),
        _ => String::new(),
    }
}

fn border_style_css(b: rabbithole_style::BorderStyle) -> &'static str {
    match b {
        rabbithole_style::BorderStyle::None => "none",
        rabbithole_style::BorderStyle::Hidden => "hidden",
        rabbithole_style::BorderStyle::Solid => "solid",
        rabbithole_style::BorderStyle::Dashed => "dashed",
        rabbithole_style::BorderStyle::Dotted => "dotted",
        rabbithole_style::BorderStyle::Double => "double",
        rabbithole_style::BorderStyle::Groove => "groove",
        rabbithole_style::BorderStyle::Ridge => "ridge",
    }
}

fn box_area_css(a: rabbithole_style::BoxArea) -> &'static str {
    match a {
        rabbithole_style::BoxArea::BorderBox => "border-box",
        rabbithole_style::BoxArea::PaddingBox => "padding-box",
        rabbithole_style::BoxArea::ContentBox => "content-box",
    }
}

/// A computed mask layer longhand: one value per layer.
fn mask_layers_css(layers: &[rabbithole_style::BackgroundLayer], prop: &str) -> String {
    use rabbithole_style::{BackgroundRepeat as R, BackgroundSize as Z};
    let initial = rabbithole_style::BackgroundLayer::default();
    let layers = if layers.is_empty() { std::slice::from_ref(&initial) } else { layers };
    let one = |l: &rabbithole_style::BackgroundLayer| -> String {
        match prop {
            "mask-repeat" => {
                let w = |r: R| match r { R::Repeat => "repeat", R::NoRepeat => "no-repeat", R::Space => "space", R::Round => "round" };
                match l.repeat {
                    (R::Repeat, R::NoRepeat) => "repeat-x".into(),
                    (R::NoRepeat, R::Repeat) => "repeat-y".into(),
                    (a, b) if a == b => w(a).into(),
                    (a, b) => format!("{} {}", w(a), w(b)),
                }
            }
            "mask-size" => match l.size {
                Z::Auto => "auto".into(),
                Z::Cover => "cover".into(),
                Z::Contain => "contain".into(),
                Z::Explicit(w, h) => {
                    // (Sizes are not negative.)
                    let c = |l: &Length| match l { _ if l.is_auto() => "auto".to_string(), Length::Px(v) if *v < 0.0 => "0px".into(), l => position_css(l) };
                    if h.is_auto() && w.is_auto() { "auto".into() } else { format!("{} {}", c(&w), c(&h)) }
                }
            },
            "mask-position" => format!("{} {}", position_css(&l.position.0), position_css(&l.position.1)),
            "mask-composite" => rabbithole_style::MASK_COMPOSITE[l.mask_composite as usize % 4].into(),
            "mask-mode" => rabbithole_style::MASK_MODE[l.mask_mode as usize % 3].into(),
            "mask-origin" if l.mask_origin_box != 0 => rabbithole_style::MASK_BOXES[usize::from(l.mask_origin_box - 1) % 4].into(),
            "mask-origin" => box_area_css(if layers.len() == 1 && *l == initial { rabbithole_style::BoxArea::BorderBox } else { l.origin }).into(),
            _ if l.mask_clip_box != 0 => rabbithole_style::MASK_BOXES[usize::from(l.mask_clip_box - 1) % 4].into(),
            _ => box_area_css(l.clip).into(),
        }
    };
    layers.iter().map(one).collect::<Vec<_>>().join(", ")
}

/// A background position component: percentages stay percentages.
/// A matrix entry: at most six decimals.
fn mnum(v: f32) -> String {
    rabbithole_style::color_calc::fmt_number(f64::from(v))
}

fn position_css(l: &Length) -> String {
    match l {
        Length::Percent(p) => format!("{p}%"),
        Length::Calc(v, p) => rabbithole_style::MathNode::Leaf(*v, *p).to_css(),
        Length::Math(id) => rabbithole_style::math_node(*id).map(|n| n.to_css()).unwrap_or_default(),
        other => length_css(other, 0.0),
    }
}

/// Computed corner radius `i` (top-left, top-right, bottom-right,
/// bottom-left): one value when both radii are equal.
fn radius_css(s: &ComputedStyle, i: usize) -> String {
    let (h, v) = &s.border_radii[i];
    let (h, v) = (position_css(h), position_css(v));
    if h == v { h } else { format!("{h} {v}") }
}

/// The physical longhand of a logical border property, for horizontal
/// writing mode in direction `rtl` or ltr.
fn physical_border_prop(p: &str, rtl: bool) -> Option<String> {
    let (start, end) = if rtl { ("right", "left") } else { ("left", "right") };
    for (logical, physical) in [
        ("border-start-start-radius", format!("border-top-{start}-radius")),
        ("border-start-end-radius", format!("border-top-{end}-radius")),
        ("border-end-start-radius", format!("border-bottom-{start}-radius")),
        ("border-end-end-radius", format!("border-bottom-{end}-radius")),
    ] {
        if p == logical {
            return Some(physical);
        }
    }
    let rest = p.strip_prefix("border-")?;
    let (side, prop) = if let Some(x) = rest.strip_prefix("block-start-") {
        ("top", x)
    } else if let Some(x) = rest.strip_prefix("block-end-") {
        ("bottom", x)
    } else if let Some(x) = rest.strip_prefix("inline-start-") {
        (start, x)
    } else if let Some(x) = rest.strip_prefix("inline-end-") {
        (end, x)
    } else {
        return None;
    };
    matches!(prop, "color" | "style" | "width").then(|| format!("border-{side}-{prop}"))
}

/// A keyframes name serialized as an identifier (escaped), or as a string
/// when an identifier would read as a keyword.
fn animation_name_css(name: &str) -> String {
    const KEYWORDS: &[&str] = &["none", "default", "initial", "inherit", "unset", "revert", "revert-layer"];
    if KEYWORDS.iter().any(|k| name.eq_ignore_ascii_case(k)) {
        return format!("\"{name}\"");
    }
    let mut out = String::new();
    let first = name.chars().next();
    let needs_hex = |c: char| c.is_ascii_digit();
    let mut chars = name.chars().peekable();
    if first.is_some_and(needs_hex) {
        let c = chars.next().unwrap();
        out.push_str(&format!("\\{:x} ", c as u32));
    } else if name.starts_with('-') && name[1..].chars().next().is_some_and(needs_hex) {
        out.push('-');
        chars.next();
        let c = chars.next().unwrap();
        out.push_str(&format!("\\{:x} ", c as u32));
    } else if name == "-" {
        return "\\-".into();
    }
    let rest: String = chars.collect();
    push_escaped_ident(&mut out, &rest);
    out
}

/// A keyframes name in a computed value (`none` is the keyword).
fn computed_animation_name(name: &str) -> String {
    match name.strip_prefix('"') {
        Some(string) => format!("\"{string}\""),
        None if name == "none" => name.to_string(),
        None => animation_name_css(name),
    }
}

/// Computed `transition-*` / `animation-*` longhands for `getComputedStyle`.
fn timing_css(s: &ComputedStyle, prop: &str) -> Option<String> {
    // (Entries without a property or name are what longer lists of the other
    // longhands have beyond the transitions or animations there are.)
    // (Microseconds: `-3.14ms` is `-0.00314s`.)
    let secs = |v: f32| format!("{}s", (f64::from(v) * 1e6).round() / 1e6);
    let list = |items: Vec<String>, empty: &str| if items.is_empty() { empty.to_string() } else { items.join(", ") };
    let timed = &s.animations[..if s.animation_timing_shared { s.animations.len().min(1) } else { s.animations.len() }];
    Some(match prop {
        "transition-property" => list(s.transitions.iter().filter(|t| !t.property.is_empty()).map(|t| t.property.clone()).collect(), "all"),
        "transition-behavior" => list(s.transitions.iter().map(|t| if t.allow_discrete { "allow-discrete".into() } else { "normal".into() }).collect(), "normal"),
        "transition-duration" => list(s.transitions.iter().map(|t| secs(t.duration)).collect(), "0s"),
        "transition-delay" => list(s.transitions.iter().map(|t| secs(t.delay)).collect(), "0s"),
        "transition-timing-function" => list(s.transitions.iter().map(|t| t.timing.clone()).collect(), "ease"),
        "animation-composition" => list(s.animation_composition.as_deref().unwrap_or_default().iter().map(|op| op.css().to_string()).collect(), "replace"),
        "animation-name" => list(s.animations.iter().filter(|a| !a.name.is_empty()).map(|a| computed_animation_name(&a.name)).collect(), "none"),
        // (`auto` resolves to 0s only on the document timeline alone.)
        "animation-duration" => {
            let time_based = s.timeline_props().animation_timeline == [rabbithole_style::props::timeline::TimelineSpec::Auto];
            list(timed.iter().map(|a| if a.duration_auto && !time_based { "auto".into() } else { secs(a.duration) }).collect(), "0s")
        }
        "animation-delay" => list(timed.iter().map(|a| secs(a.delay)).collect(), "0s"),
        "animation-timing-function" => list(timed.iter().map(|a| a.timing.clone()).collect(), "ease"),
        "animation-iteration-count" => list(timed.iter().map(|a| a.iterations.map(|n| format!("{n}")).unwrap_or_else(|| "infinite".into())).collect(), "1"),
        "animation-direction" => list(timed.iter().map(|a| a.direction.clone()).collect(), "normal"),
        "animation-fill-mode" => list(timed.iter().map(|a| a.fill_mode.clone()).collect(), "none"),
        "animation-play-state" => list(timed.iter().map(|a| if a.paused { "paused" } else { "running" }.to_string()).collect(), "running"),
        // Shorthands: the values that differ from the initial ones.
        "transition" => list(s.transitions.iter().filter(|t| !t.property.is_empty()).map(|t| {
            let mut parts: Vec<String> = Vec::new();
            if t.property != "all" { parts.push(t.property.clone()); }
            if t.duration != 0.0 || t.delay != 0.0 { parts.push(secs(t.duration)); }
            if t.timing != "ease" { parts.push(t.timing.clone()); }
            if t.delay != 0.0 { parts.push(secs(t.delay)); }
            if t.allow_discrete { parts.push("allow-discrete".into()); }
            if parts.is_empty() { "all".into() } else { parts.join(" ") }
        }).collect(), "all"),
        "animation" => if !rabbithole_style::props::timeline::animation_reset_initial(s) { String::new() } else { list(s.animations.iter().enumerate().filter(|(i, a)| *i == 0 || !a.name.is_empty()).map(|(_, a)| {
            let mut parts: Vec<String> = Vec::new();
            if a.duration != 0.0 || a.delay != 0.0 { parts.push(secs(a.duration)); }
            if a.timing != "ease" { parts.push(a.timing.clone()); }
            if a.delay != 0.0 { parts.push(secs(a.delay)); }
            match a.iterations { Some(n) if n == 1.0 => {}, Some(n) => parts.push(format!("{n}")), None => parts.push("infinite".into()) }
            if a.direction != "normal" { parts.push(a.direction.clone()); }
            if a.fill_mode != "none" { parts.push(a.fill_mode.clone()); }
            if a.paused { parts.push("paused".into()); }
            if (!a.name.is_empty() && a.name != "none") || parts.is_empty() {
                let name = if a.name.is_empty() { "none".to_string() } else { computed_animation_name(&a.name) };
                // A name that reads as a keyword of a part left out needs
                // that part written, or it would be taken for it.
                let slot = rabbithole_style::props::misc::animation_keyword_slot(&rabbithole_css::Tokenizer::tokenize(&name)).filter(|_| name != "none");
                let left_out = match slot {
                    Some(1) if a.timing == "ease" => Some("ease"),
                    Some(3) if a.iterations == Some(1.0) => Some("1"),
                    Some(4) if a.direction == "normal" => Some("normal"),
                    Some(5) if a.fill_mode == "none" => Some("none"),
                    Some(6) if !a.paused => Some("running"),
                    _ => None,
                };
                parts.extend(left_out.map(str::to_string));
                parts.push(name);
            }
            parts.join(" ")
        }).collect(), "none") },
        _ => return None,
    })
}


#[derive(Clone, Copy)]
struct ComputedReference {
    node: NodeRef,
    pseudo: Option<PseudoElement>,
}

struct HeldComputedReference {
    invalid: bool,
    /// The pseudo-element argument is ill-formed: every property reads empty.
    empty: bool,
    node: crate::host::HeldNode,
    pseudo: Option<PseudoElement>,
}

/// Clear the observable arrays when roots move to a different document.
/// The backing objects stay with their wrappers, including wrappers used
/// through a CSSOM accessor belonging to another realm of the agent.
pub(crate) fn clear_adopted_style_sheets(realm: &mut Realm, roots: impl Iterator<Item = NodeRef>) {
    let callbacks: Vec<_> = if let Some(agent) = crate::agent::table(realm) {
        agent.entries.iter().flatten().filter_map(|entry| {
            entry.state.borrow().factories.get("clearAdoptedStyleSheets").cloned()
        }).collect()
    } else {
        state().borrow().factories.get("clearAdoptedStyleSheets").cloned().into_iter().collect()
    };
    // (Those of a realm that is ending are only held here.)
    let callbacks: Vec<_> = callbacks.iter().filter_map(|callback| {
        let object = crate::agent::object_of_state(realm, callback.as_object()?)?;
        Some(realm.root_object(object))
    }).collect();
    for root in roots {
        let target = wrap(realm, root);
        let _target_root = realm.root(target.clone());
        for callback in &callbacks {
            call_logged(realm, &callback.value(), Value::Undefined, std::slice::from_ref(&target), "adopted stylesheets");
        }
    }
}

fn computed_reference(realm: &mut Realm, value: &Value) -> JsResult<ComputedReference> {
    host_obj(realm, value)
        .and_then(|id| realm.host_data::<HeldComputedReference>(id))
        .and_then(|reference| reference.node.resolve(realm).map(|node| ComputedReference {
            node,
            pseudo: reference.pseudo,
        }))
        .ok_or_else(|| realm.throw_type_error("Illegal invocation"))
}

/// Measure one ordinary HTML box for ResizeObserver. Read the current layout
/// and style together, without constructing a live CSSStyleDeclaration or
/// serializing each edge. None asks observers.js to use the full CSSOM path.
fn resize_box(n: NodeRef) -> Option<[f64; 7]> {
    // Frame and SVG geometry, pending stylesheet edits (which can run JS)
    // and inline/replaced boxes have their own measurement rules.
    if n.doc != 0 || state().borrow().render.sheets_pending
        || !with_doc(0, |doc| doc.element(n.node).is_some_and(|e| e.ns == rabbithole_dom::Namespace::Html))
    {
        return None;
    }
    with_env(|env| {
        env.ensure_layout();
        let s = env.computed_style(n.node)?;
        if matches!(s.display, Display::None | Display::Contents) {
            return Some([0.0; 7]);
        }
        if s.display == Display::Inline || s.effective_zoom != 1.0 || s.position_try_fallbacks.is_some() {
            return None;
        }
        let r = env.node_rect(n.node)?;
        let padding = padding_lengths(&s);
        // Percentage and calculated padding resolve against the actual box
        // (e.g. the grid area), as in computed_value_inner.
        let used = if padding.iter().any(|l| !matches!(l, Length::Px(_))) {
            Some(env.used_box_edges(n.node)?.1)
        } else {
            None
        };
        // Match parseFloat(px(...)): below 2^13px, f32 resolves thousandths
        // uniquely. Larger edges use the normal CSS serializer.
        let edge = |v: f32| (v.abs() < 8192.0).then(|| (v * 1000.0).round() as f64 / 1000.0 + 0.0);
        let pad = |i: usize| match padding[i] {
            Length::Px(v) => edge(*v),
            Length::Percent(_) | Length::Calc(..) | Length::Math(_) => edge(used?[i]),
            _ => None,
        };
        let (pt, pr, pb, pl) = (pad(0)?, pad(1)?, pad(2)?, pad(3)?);
        let border = s.border_width;
        let (w, h) = (r.w as f64, r.h as f64);
        let cw = (w - pl - pr - edge(border.left)? - edge(border.right)?).max(0.0);
        let ch = (h - pt - pb - edge(border.top)? - edge(border.bottom)?).max(0.0);
        Some([w, h, cw, ch, pl, pt, if s.writing_mode.is_vertical() { 1.0 } else { 0.0 }])
    })
}

/// Fill the private per-delivery scratch buffer. No observer state or
/// measured geometry survives a callback or a rendering update here.
pub(crate) fn resize_box_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
    let Some(values) = resize_box(n) else { return Ok(Value::Bool(false)) };
    Ok(Value::Bool(arg_float_view(realm, &arg(args, 1), &values)))
}

/// Write `values` to the start of a Float64Array (false: it is not one, or
/// is too short).
pub(crate) fn arg_float_view(realm: &mut Realm, array: &Value, values: &[f64]) -> bool {
    let V::Object(id) = array.v() else { return false };
    let rabbithole_js::ObjectKind::TypedArray(view) = &realm.obj(id).kind else { return false };
    if view.kind != rabbithole_js::heap::TypedArrayKind::Float64
        || rabbithole_js::builtins::typed_array::typed_array_length(realm, view) < values.len()
    {
        return false;
    }
    for (i, v) in values.iter().enumerate() {
        rabbithole_js::builtins::typed_array_set(realm, view, i, *v);
    }
    true
}

/// Does a Float64Array start with `values`?
pub(crate) fn float_view_is(realm: &Realm, array: &Value, values: &[f64]) -> bool {
    let V::Object(id) = array.v() else { return false };
    let rabbithole_js::ObjectKind::TypedArray(view) = &realm.obj(id).kind else { return false };
    view.kind == rabbithole_js::heap::TypedArrayKind::Float64
        && rabbithole_js::builtins::typed_array::typed_array_length(realm, view) >= values.len()
        && values.iter().enumerate().all(|(i, v)| rabbithole_js::builtins::typed_array::get_element(realm, view, i).and_then(|x| x.as_number()) == Some(*v))
}

/// `getComputedStyle(n)[property]` of an element without pending sheets.
pub(crate) fn resolved_value(n: NodeRef, property: &str) -> Option<String> {
    style_value(n, property, ValueStage::Resolved)
}

/// Is the element in the skipped contents of an ancestor (CSS Contain 2
/// §4: no resize observations there)?
pub(crate) fn in_skipped_contents_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)).filter(|n| n.doc == 0) else { return Ok(Value::Bool(false)) };
    Ok(Value::Bool(in_skipped_contents(n.node)))
}

pub(crate) fn in_skipped_contents(node: rabbithole_dom::NodeId) -> bool {
    with_env(|env| {
        let mut ancestors = Vec::new();
        let mut cur = env.doc().flat_parent(node);
        while let Some(a) = cur.filter(|&a| a != rabbithole_dom::Document::ROOT) {
            ancestors.push(a);
            cur = env.doc().flat_parent(a);
        }
        // From the root down: nothing below a `display: none` element has a
        // box to skip the contents of, and a style there is not stored but
        // computed along the whole chain. (Menus and dialogs hold many
        // observed elements while they are closed.)
        for a in ancestors.into_iter().rev() {
            let Some(s) = env.computed_style(a) else { continue };
            if s.display.is_none() {
                return false;
            }
            if s.skips_contents() {
                return true;
            }
        }
        false
    })
}

/// A retained computed declaration observes stylesheet edits in the same task.
fn read_computed_value(realm: &mut Realm, reference: ComputedReference, property: &str) -> JsResult<Value> {
    read_style_value(realm, reference, property, ValueStage::Resolved)
}

/// Hand the engine the stylesheet edits a script made in this task, before
/// reading anything that depends on them.
pub(crate) fn flush_pending_sheets(realm: &mut Realm) -> JsResult<()> {
    let flush = {
        let host = state();
        let host = host.borrow();
        if host.render.sheets_pending { host.factories.get("flushSheets").cloned() } else { None }
    };
    if let Some(flush) = flush { realm.call(flush, Value::Undefined, &[])?; }
    Ok(())
}

fn read_style_value(realm: &mut Realm, reference: ComputedReference, property: &str, stage: ValueStage) -> JsResult<Value> {
    flush_pending_sheets(realm)?;
    let ComputedReference { node, pseudo } = reference;
    if property == "overlay" && pseudo.is_some() {
        return Ok(Value::str("none"));
    }
    if property.starts_with("--") {
        let tokens = with_env(|env| {
            if node.doc == 0 {
                env.computed_custom_property(node.node, pseudo, property)
            } else if let Some(frame) = frame_id_of(node.doc) {
                env.frame_computed_custom_property(frame, node.node, pseudo, property)
            } else {
                None
            }
        });
        return Ok(Value::str(&tokens.as_deref().map(|t| computed_custom_css(property, t)).unwrap_or_default()));
    }
    let value = match pseudo.filter(|_| node.doc == 0) {
        Some(pseudo) if property == "content" => {
            let style = with_env(|env| env.computed_pseudo_style(node.node, pseudo));
            let value = style.as_deref().map(|s| generated::computed(s, Some(node))).unwrap_or_else(|| "normal".into());
            Some(if value == "normal" && matches!(pseudo, PseudoElement::Before | PseudoElement::After) {
                "none".into()
            } else {
                value
            })
        }
        Some(pseudo) => with_env(|env| env.computed_pseudo_style(node.node, pseudo))
            .map(|style| anchor_style(node, Some(pseudo), property, None, style))
            .map(|style| pseudo_value(node, pseudo, property, style))
            .or_else(|| computed_value(node, property)),
        None => style_value(node, property, stage),
    };
    Ok(Value::str(&value.unwrap_or_default()))
}

/// `domEpoch(node)`: the mutation counter of the node's document, which
/// changes whenever its tree, an attribute or text changes.
pub(crate) fn dom_epoch_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Number(-1.0)) };
    Ok(Value::Number(crate::host::with_doc(n.doc, |doc| doc.epoch()) as f64))
}

/// A single style value without allocating a CSSStyleDeclaration. Typed
/// OM requests the computed value with the optional third argument.
/// Editing and observer code use resolved values as in getComputedStyle.
pub(crate) fn computed_value_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else {
        return Err(realm.throw_type_error("computedValue: parameter 1 is not of type 'Element'."));
    };
    let prop = arg_str(realm, args, 1)?;
    let stage = if args.get(2).is_some_and(|v| realm.to_boolean(v)) { ValueStage::Computed } else { ValueStage::Resolved };
    read_style_value(realm, ComputedReference { node: n, pseudo: None }, &prop, stage)
}

/// Undefined leaves the raw d attribute in effect. An explicit none
/// overrides the attribute with an empty path.
pub(crate) fn svg_style_path(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)).filter(|n| n.doc == 0) else { return Ok(Value::Undefined) };
    let Some(s) = with_env(|env| env.computed_style(n.node)) else { return Ok(Value::Undefined) };
    let Some((_, tokens)) = s.svg_props.iter().find(|(k, _)| k == "d") else { return Ok(Value::Undefined) };
    Ok(Value::str(rabbithole_style::cascade::svg_path_string(tokens).unwrap_or("")))
}

/// SVG geometry uses unrounded CSS dimensions. Leave plain attributes
/// to SVGLength, including its double-precision absolute unit conversions.
pub(crate) fn svg_style_geometry(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)).filter(|n| n.doc == 0) else { return Ok(Value::Undefined) };
    let Some(s) = with_env(|env| env.computed_style(n.node)) else { return Ok(Value::Undefined) };
    let auto_size = if (s.width.is_auto() || s.height.is_auto()) && with_doc(0, |doc| doc.is_element(n.node, "image")) {
        with_env(|env| env.svg_image_size(n.node))
    } else { None };
    if auto_size.is_none() && s.svg_geometry.is_none() && s.width.is_auto() && s.height.is_auto() {
        return Ok(Value::Undefined);
    }
    let names = with_doc(0, |doc| -> &'static [&'static str] {
        match doc.tag(n.node) {
            Some("circle") => &["cx", "cy", "r"],
            Some("ellipse") => &["cx", "cy", "rx", "ry"],
            Some("svg" | "use") => &["x", "y"],
            Some("rect") => &["x", "y", "width", "height", "rx", "ry"],
            _ => &["x", "y", "width", "height"],
        }
    });
    let viewport = if names.iter().any(|name| s.svg_length(name).is_some_and(|l| l.has_percent())) {
        with_env(|env| env.svg_viewport(n.node))
    } else { None };
    let values = names.iter().copied().map(|name| {
        if let Some((w, h)) = auto_size {
            if name == "width" { return Value::Number(w.max(0.0) as f64); }
            if name == "height" { return Value::Number(h.max(0.0) as f64); }
        }
        let Some(length) = s.svg_length(name) else { return Value::Undefined };
        // An explicit auto radius takes the other radius, not the attribute.
        if length.is_auto() { return if matches!(name, "rx" | "ry") { Value::Null } else { Value::Number(0.0) }; }
        let base = viewport.map(|(w, h)| match name {
            "y" | "cy" | "ry" | "height" => h,
            "r" => ((w * w + h * h) * 0.5).sqrt(),
            _ => w,
        });
        let Some(v) = s.resolve_svg_length(length, base) else { return Value::Undefined };
        let v = if matches!(name, "x" | "y" | "cx" | "cy") { v } else { v.max(0.0) };
        Value::Number(v as f64)
    }).collect();
    Ok(realm.new_array_value(values))
}

/// Position and length of a range of SVG character cells, or undefined
/// for elements without an inline SVG layout.
pub(crate) fn svg_text_metrics(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let first = realm.to_number(arg(args, 1))? as usize;
    let count = realm.to_number(arg(args, 2))? as usize;
    let point = if args.len() >= 5 {
        Some(rabbithole_gfx::Point {
            x: realm.to_number(arg(args, 3))? as f32, y: realm.to_number(arg(args, 4))? as f32,
        })
    } else { None };
    let Some(n) = node_of(realm, &arg(args, 0)).filter(|n| n.doc == 0) else { return Ok(Value::Undefined) };
    let Some(m) = with_env(|env| env.svg_text_metrics(n.node, first..first.saturating_add(count), point))
        else { return Ok(Value::Undefined) };
    let r = m.bounds.unwrap_or_default();
    let o = realm.new_object();
    for (key, value) in [
        ("count", m.count as f64), ("length", m.length as f64),
        ("x", r.x as f64), ("y", r.y as f64), ("width", r.w as f64), ("height", r.h as f64),
        ("startX", m.start.x as f64), ("startY", m.start.y as f64),
        ("endX", m.end.x as f64), ("endY", m.end.y as f64),
        ("hit", m.hit.map_or(-1.0, |i| i as f64)), ("rotation", m.rotation as f64),
    ] {
        realm.define_property(o, key, Value::Number(value), 0);
    }
    Ok(Value::Object(o))
}

/// `exSize(element)`: the x-height of the element's font in px (what an
/// `ex` length is worth on it), or undefined without a computed style.
pub(crate) fn ex_size_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Undefined) };
    if n.doc != 0 {
        return Ok(Value::Undefined);
    }
    Ok(with_env(|env| env.ex_height(n.node)).map_or(Value::Undefined, |x| Value::Number(x as f64)))
}

fn cs_get(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(value) = declaration_member(realm, args)? { return Ok(value); }
    let Some(key) = key_of(realm, args) else { return Ok(Value::Undefined) };
    // A pseudo-element argument that does not parse has no style: every
    // property reads as the empty string (CSSOM section 2.3).
    if empty_computed_pseudo(realm, &arg(args, 0)) { return Ok(Value::str("")); }
    // (Custom properties are listed after the longhands.)
    if let Ok(i) = key.parse::<usize>() {
        if i >= computed_longhands().len() {
            return Ok(computed_item(realm, &arg(args, 0), i)?.map_or(Value::Undefined, |name| Value::str(&name)));
        }
    }
    let reference = computed_reference(realm, &arg(args, 0))?;
    let prop = camel_to_kebab(&key);
    read_computed_value(realm, reference, &prop)
}

fn cs_has(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let target = arg(args, 0);
    let V::Object(id) = target.v() else { return Ok(Value::Bool(false)); };
    let key = realm.to_property_key(arg(args, 1))?;
    if realm.has_property(id, &key)? { return Ok(Value::Bool(true)); }
    Ok(Value::Bool(key_of(realm, args).is_some_and(|k| rabbithole_style::cascade::recognizes_property(&camel_to_kebab(&k)))))
}

fn cs_read_only(realm: &mut Realm) -> Value {
    crate::misc::dom_exception(realm, "NoModificationAllowedError", "These styles are computed, and therefore read-only.")
}

/// `setProperty` / `removeProperty` on a computed style: always read-only.
fn cs_set(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    Err(cs_read_only(realm))
}

/// The proxy `set` trap: CSS properties are read-only, anything else is ignored.
fn cs_set_trap(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(key) = key_of(realm, args) {
        if key == "cssText" || rabbithole_style::cascade::recognizes_property(&camel_to_kebab(&key)) {
            return Err(cs_read_only(realm));
        }
    }
    Ok(Value::Bool(false))
}

fn cs_get_property_value(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if empty_computed_pseudo(realm, &this) { return Ok(Value::str("")); }
    let reference = computed_reference(realm, &this)?;
    let prop = prop_name(arg_str(realm, args, 0)?.trim());
    read_computed_value(realm, reference, &prop)
}

fn cs_empty(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str(""))
}

/// The longhand properties a computed style lists (`length`, `item()`,
/// iteration), in alphabetical order, restricted to those the cascade knows.
const COMPUTED_LONGHANDS: &[&str] = &[
    "accent-color",
    "align-content",
    "align-items",
    "align-self",
    "alignment-baseline",
    "anchor-name",
    "anchor-scope",
    "animation-composition",
    "animation-delay",
    "animation-direction",
    "animation-duration",
    "animation-fill-mode",
    "animation-iteration-count",
    "animation-name",
    "animation-play-state",
    "animation-range-end",
    "animation-range-start",
    "animation-timeline",
    "animation-timing-function",
    "appearance",
    "aspect-ratio",
    "backdrop-filter",
    "backface-visibility",
    "background-attachment",
    "background-blend-mode",
    "background-clip",
    "background-color",
    "background-image",
    "background-origin",
    "background-position-x",
    "background-position-y",
    "background-repeat",
    "background-size",
    "baseline-shift",
    "baseline-source",
    "block-ellipsis",
    "block-size",
    "border-block-end-color",
    "border-block-end-style",
    "border-block-end-width",
    "border-block-start-color",
    "border-block-start-style",
    "border-block-start-width",
    "border-bottom-color",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "border-bottom-style",
    "border-bottom-width",
    "border-collapse",
    "border-end-end-radius",
    "border-end-start-radius",
    "border-image-outset",
    "border-image-repeat",
    "border-image-slice",
    "border-image-source",
    "border-image-width",
    "border-inline-end-color",
    "border-inline-end-style",
    "border-inline-end-width",
    "border-inline-start-color",
    "border-inline-start-style",
    "border-inline-start-width",
    "border-left-color",
    "border-left-style",
    "border-left-width",
    "border-right-color",
    "border-right-style",
    "border-right-width",
    "border-shape",
    "border-spacing",
    "border-start-end-radius",
    "border-start-start-radius",
    "border-top-color",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-top-style",
    "border-top-width",
    "bottom",
    "box-decoration-break",
    "box-shadow",
    "box-sizing",
    "break-after",
    "break-before",
    "break-inside",
    "buffered-rendering",
    "caption-side",
    "caret-color",
    "clear",
    "clip",
    "clip-path",
    "clip-rule",
    "color",
    "color-interpolation",
    "color-interpolation-filters",
    "color-scheme",
    "column-count",
    "column-fill",
    "column-gap",
    "column-rule-color",
    "column-rule-style",
    "column-rule-width",
    "column-span",
    "column-width",
    "contain",
    "contain-intrinsic-block-size",
    "contain-intrinsic-height",
    "contain-intrinsic-inline-size",
    "contain-intrinsic-width",
    "container-name",
    "container-type",
    "content",
    "content-visibility",
    "continue",
    "counter-increment",
    "counter-reset",
    "counter-set",
    "cursor",
    "cx",
    "cy",
    "d",
    "direction",
    "display",
    "dominant-baseline",
    "dynamic-range-limit",
    "empty-cells",
    "field-sizing",
    "fill",
    "fill-color",
    "fill-opacity",
    "fill-rule",
    "filter",
    "flex-basis",
    "flex-direction",
    "flex-grow",
    "flex-line-count",
    "flex-shrink",
    "flex-wrap",
    "float",
    "flood-color",
    "flood-opacity",
    "font-family",
    "font-feature-settings",
    "font-kerning",
    "font-language-override",
    "font-optical-sizing",
    "font-palette",
    "font-size",
    "font-size-adjust",
    "font-stretch",
    "font-style",
    "font-synthesis-position",
    "font-synthesis-small-caps",
    "font-synthesis-style",
    "font-synthesis-weight",
    "font-variant-alternates",
    "font-variant-caps",
    "font-variant-east-asian",
    "font-variant-emoji",
    "font-variant-ligatures",
    "font-variant-numeric",
    "font-variant-position",
    "font-variation-settings",
    "font-weight",
    "forced-color-adjust",
    "grid-auto-columns",
    "grid-auto-flow",
    "grid-auto-rows",
    "grid-column-end",
    "grid-column-start",
    "grid-row-end",
    "grid-row-start",
    "grid-template-areas",
    "grid-template-columns",
    "grid-template-rows",
    "height",
    "hyphenate-character",
    "hyphenate-limit-chars",
    "hyphens",
    "image-orientation",
    "image-rendering",
    "initial-letter",
    "inline-size",
    "inset-block-end",
    "inset-block-start",
    "inset-inline-end",
    "inset-inline-start",
    "interactivity",
    "interpolate-size",
    "isolation",
    "justify-content",
    "justify-items",
    "justify-self",
    "left",
    "letter-spacing",
    "lighting-color",
    "line-break",
    "line-height",
    "list-style-image",
    "list-style-position",
    "list-style-type",
    "margin-block-end",
    "margin-block-start",
    "margin-bottom",
    "margin-inline-end",
    "margin-inline-start",
    "margin-left",
    "margin-right",
    "margin-top",
    "marker-end",
    "marker-mid",
    "marker-start",
    "mask-clip",
    "mask-composite",
    "mask-image",
    "mask-mode",
    "mask-origin",
    "mask-position-x",
    "mask-position-y",
    "mask-repeat",
    "mask-size",
    "mask-type",
    "math-depth",
    "math-shift",
    "math-style",
    "max-block-size",
    "max-height",
    "max-inline-size",
    "max-lines",
    "max-width",
    "min-block-size",
    "min-height",
    "min-inline-size",
    "min-width",
    "mix-blend-mode",
    "object-fit",
    "object-position",
    "object-view-box",
    "offset-anchor",
    "offset-distance",
    "offset-path",
    "offset-position",
    "offset-rotate",
    "opacity",
    "order",
    "orphans",
    "outline-color",
    "outline-offset",
    "outline-style",
    "outline-width",
    "overflow-anchor",
    "overflow-block",
    "overflow-clip-margin",
    "overflow-inline",
    "overflow-wrap",
    "overflow-x",
    "overflow-y",
    "overscroll-behavior-block",
    "overscroll-behavior-inline",
    "overscroll-behavior-x",
    "overscroll-behavior-y",
    "padding-block-end",
    "padding-block-start",
    "padding-bottom",
    "padding-inline-end",
    "padding-inline-start",
    "padding-left",
    "padding-right",
    "padding-top",
    "page",
    "paint-order",
    "path-length",
    "perspective",
    "perspective-origin",
    "pointer-events",
    "position",
    "position-anchor",
    "position-area",
    "position-try-fallbacks",
    "position-try-order",
    "position-visibility",
    "quotes",
    "r",
    "right",
    "rotate",
    "row-gap",
    "ruby-align",
    "ruby-merge",
    "ruby-overhang",
    "ruby-position",
    "rx",
    "ry",
    "scale",
    "scroll-axis-lock",
    "scroll-behavior",
    "scroll-margin-block-end",
    "scroll-margin-block-start",
    "scroll-margin-bottom",
    "scroll-margin-inline-end",
    "scroll-margin-inline-start",
    "scroll-margin-left",
    "scroll-margin-right",
    "scroll-margin-top",
    "scroll-marker-group",
    "scroll-padding-block-end",
    "scroll-padding-block-start",
    "scroll-padding-bottom",
    "scroll-padding-inline-end",
    "scroll-padding-inline-start",
    "scroll-padding-left",
    "scroll-padding-right",
    "scroll-padding-top",
    "scroll-snap-align",
    "scroll-snap-stop",
    "scroll-snap-type",
    "scroll-target-group",
    "scroll-timeline-axis",
    "scroll-timeline-name",
    "scrollbar-color",
    "scrollbar-gutter",
    "scrollbar-width",
    "shape-image-threshold",
    "shape-margin",
    "shape-outside",
    "shape-rendering",
    "speak",
    "stop-color",
    "stop-opacity",
    "stroke",
    "stroke-color",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "tab-size",
    "table-layout",
    "text-align",
    "text-align-last",
    "text-anchor",
    "text-autospace",
    "text-box-edge",
    "text-box-trim",
    "text-combine-upright",
    "text-decoration-color",
    "text-decoration-inset",
    "text-decoration-line",
    "text-decoration-skip-ink",
    "text-decoration-skip-spaces",
    "text-decoration-style",
    "text-decoration-thickness",
    "text-emphasis-color",
    "text-emphasis-position",
    "text-emphasis-style",
    "text-indent",
    "text-justify",
    "text-orientation",
    "text-overflow",
    "text-rendering",
    "text-shadow",
    "text-size-adjust",
    "text-spacing-trim",
    "text-transform",
    "text-underline-offset",
    "text-underline-position",
    "text-wrap-mode",
    "text-wrap-style",
    "timeline-scope",
    "top",
    "touch-action",
    "transform",
    "transform-box",
    "transform-origin",
    "transform-style",
    "transition-behavior",
    "transition-delay",
    "transition-duration",
    "transition-property",
    "transition-timing-function",
    "translate",
    "unicode-bidi",
    "user-select",
    "vector-effect",
    "vertical-align",
    "view-timeline-axis",
    "view-timeline-inset",
    "view-timeline-name",
    "view-transition-class",
    "view-transition-name",
    "visibility",
    "white-space-collapse",
    "widows",
    "width",
    "will-change",
    "word-break",
    "word-spacing",
    "writing-mode",
    "x",
    "y",
    "z-index",
    "zoom",
    // Prefixed longhands follow the standard ones, in their own lexical order.
    "-webkit-text-fill-color",
    "-webkit-text-stroke-color",
    "-webkit-text-stroke-width",
];

fn computed_longhands() -> Vec<&'static str> {
    rabbithole_tls::thread_local! {
        static LIST: std::cell::RefCell<Option<Vec<&'static str>>> = const { std::cell::RefCell::new(None) };
    }
    LIST.with(|list| list.borrow_mut().get_or_insert_with(|| COMPUTED_LONGHANDS.iter().copied().filter(|n| rabbithole_style::cascade::recognizes_property(n)).collect()).clone())
}

fn cs_length(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    if invalid_computed_pseudo(realm, &this) { return Ok(Value::Number(0.0)); }
    // An element without a computed style (detached, outside the flat tree,
    // not rendered) lists nothing.
    let reference = computed_reference(realm, &this)?;
    let display = read_computed_value(realm, reference, "display")?;
    let rendered = realm.to_rust_string(display)?;
    if rendered.is_empty() { return Ok(Value::Number(0.0)); }
    let custom = computed_custom_names(reference).len();
    Ok(Value::Number((computed_longhands().len() + custom) as f64))
}

/// The custom properties of a computed style (listed after the longhands).
fn computed_custom_names(reference: ComputedReference) -> Vec<Rc<str>> {
    let ComputedReference { node, pseudo } = reference;
    if node.doc != 0 { return Vec::new(); }
    with_env(|env| env.computed_custom_property_names(node.node, pseudo))
}

/// The name at index `i` of a computed style.
fn computed_item(realm: &mut Realm, this: &Value, i: usize) -> JsResult<Option<Rc<str>>> {
    let longhands = computed_longhands();
    if let Some(name) = longhands.get(i) { return Ok(Some(Rc::from(*name))); }
    let reference = computed_reference(realm, this)?;
    Ok(computed_custom_names(reference).get(i - longhands.len()).cloned())
}

/// Computed styles have a property for every index and every CSS property's
/// camel-cased name (CSSOM `CSSStyleProperties`).
fn cs_own_keys(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let target = arg(args, 0);
    let count = cs_length(realm, target, &[])?;
    let count = realm.to_number(count)? as usize;
    let longhands = computed_longhands();
    let mut keys: Vec<Value> = (0..count).map(|i| Value::str(&i.to_string())).collect();
    keys.extend(longhands.iter().map(|name| Value::str(&kebab_to_camel(name))));
    Ok(realm.new_array_value(keys))
}

fn cs_get_own_property(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(key) = key_of(realm, args) else { return Ok(Value::Undefined) };
    // (Members of the interfaces, `cssFloat` among them, are inherited.)
    if let V::Object(id) = arg(args, 0).v() {
        let property_key = realm.to_property_key(arg(args, 1))?;
        if realm.has_property(id, &property_key)? {
            return Ok(Value::Undefined);
        }
    }
    let value = if let Ok(i) = key.parse::<usize>() {
        let target = arg(args, 0);
        match computed_item(realm, &target, i)? {
            Some(name) => Value::str(&name),
            None => return Ok(Value::Undefined),
        }
    } else if !key.starts_with("--") && rabbithole_style::cascade::recognizes_property(&camel_to_kebab(&key)) {
        cs_get(realm, this, args)?
    } else {
        return Ok(Value::Undefined);
    };
    let flag = Value::Bool(true);
    Ok(object_from(realm, vec![("value", value), ("writable", flag.clone()), ("enumerable", flag.clone()), ("configurable", flag)]))
}

fn empty_computed_pseudo(realm: &Realm, this: &Value) -> bool {
    host_obj(realm, this).and_then(|id| realm.host_data::<HeldComputedReference>(id)).is_some_and(|s| s.empty)
}

/// The text of a pseudo-element argument with its CSS escapes resolved.
fn unescape_pseudo(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' { out.push(c); continue; }
        let mut hex = 0u32;
        let mut digits = 0;
        while digits < 6 {
            let Some(d) = chars.peek().and_then(|c| c.to_digit(16)) else { break };
            hex = hex * 16 + d;
            digits += 1;
            chars.next();
        }
        if digits > 0 {
            if chars.peek().is_some_and(|c| c.is_ascii_whitespace()) { chars.next(); }
            out.push(char::from_u32(hex).filter(|c| *c != '\0').unwrap_or('\u{fffd}'));
        } else if let Some(next) = chars.next() {
            out.push(next);
        }
    }
    out
}

/// Whether text is not a pseudo-element selector at all: `::name`, the
/// legacy `:before` family, or `::name(argument)` with exactly one
/// non-empty parenthesized argument and nothing after it.
fn ill_formed_pseudo(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    let body = if let Some(b) = t.strip_prefix("::") { b } else if let Some(b) = t.strip_prefix(':') { b } else { return false }; // no colon: the argument is ignored
    let name_len = body.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')).unwrap_or(body.len());
    let (name, rest) = body.split_at(name_len);
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) { return true; }
    if rest.is_empty() { return false; }
    let Some(arg) = rest.strip_prefix('(').and_then(|r| r.strip_suffix(')')) else { return true };
    if arg.trim().is_empty() || arg.contains(['(', ')']) { return true; }
    // The pseudo-elements this engine knows without an argument take none.
    matches!(name, "before" | "after" | "first-line" | "first-letter" | "marker" | "placeholder" | "backdrop"
        | "selection" | "target-text" | "search-text" | "spelling-error" | "grammar-error")
}

fn invalid_computed_pseudo(realm: &Realm, this: &Value) -> bool {
    host_obj(realm, this).and_then(|id| realm.host_data::<HeldComputedReference>(id)).is_some_and(|s| s.invalid)
}

fn cs_item(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let i = realm.to_uint32(arg(args, 0))? as usize;
    if invalid_computed_pseudo(realm, &this) { return Ok(Value::str("")); }
    Ok(Value::str(computed_item(realm, &this, i)?.as_deref().unwrap_or("")))
}

fn cs_zero(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Number(0.0))
}

/// The name in `::highlight(name)` (lowercased input), when it is a
/// valid custom identifier.
fn highlight_pseudo_name(text: &str) -> Option<String> {
    // (End of input closes the parenthesis, CSS Syntax §5.4.9.)
    let rest = text.strip_prefix("::highlight(")?;
    let inner = rest.strip_suffix(')').unwrap_or(rest).trim();
    let mut chars = inner.chars();
    let first = chars.next()?;
    let ident = (first.is_ascii_alphabetic() || first == '_' || first == '-' || !first.is_ascii())
        && inner.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || !c.is_ascii());
    (ident && !matches!(inner, "inherit" | "initial" | "unset" | "default" | "none")).then(|| inner.to_string())
}

fn get_computed_style(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else {
        return Err(realm.throw_type_error("Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'."));
    };
    let p = proto("CSSStyleProperties");
    let target = realm.new_object_with_proto(Some(p));
    // CSSOM `getComputedStyle`: only an argument starting with a colon is
    // a pseudo-element selector; any other is ignored.
    let text = if matches!(arg(args, 1).v(), V::Null | V::Undefined) { String::new() } else { arg_str(realm, args, 1)? };
    let written = text;
    let text = if written.starts_with(':') { unescape_pseudo(&written) } else { String::new() };
    let lower = text.to_ascii_lowercase();
    let pseudo = match lower.as_str() {
        "" => None,
        ":before" | "::before" => Some(PseudoElement::Before),
        ":after" | "::after" => Some(PseudoElement::After),
        ":first-letter" | "::first-letter" => Some(PseudoElement::FirstLetter),
        ":first-line" | "::first-line" => Some(PseudoElement::FirstLine),
        "::backdrop" => Some(PseudoElement::Backdrop),
        "::marker" => Some(PseudoElement::Marker),
        "::placeholder" => Some(PseudoElement::Placeholder),
        "::file-selector-button" => Some(PseudoElement::FileSelectorButton),
        "::selection" => Some(PseudoElement::Selection),
        "::target-text" => Some(PseudoElement::TargetText),
        "::search-text" => Some(PseudoElement::SearchText),
        "::spelling-error" => Some(PseudoElement::SpellingError),
        "::grammar-error" => Some(PseudoElement::GrammarError),
        name if name.starts_with("::scroll-") || name.starts_with("::column") => PseudoElement::parse_carousel(&written),
        name if name.starts_with("::view-transition") => {
            // (As written: an escaped `*` is a name, not the wildcard.)
            rabbithole_css::selector::parse_view_transition_pseudo(&written)
        }
        name => highlight_pseudo_name(name).map(|n| PseudoElement::Highlight(rabbithole_css::selector::highlight_atom(&n))),
    };
    // A pseudo-element argument this engine does not know has no style.
    let pseudo_invalid = pseudo.is_none() && !lower.is_empty();
    // Ill-formed text has no style at all, unlike a well-formed pseudo-element
    // this engine does not style, which reads as the element itself. An
    // invalid `::highlight()` name is ill-formed as well.
    let empty = pseudo_invalid && (ill_formed_pseudo(&lower) || lower.starts_with("::highlight(") || lower.starts_with("::scroll-button("));
    realm.set_host_data(target, Box::new(HeldComputedReference { node: HeldNode::new(n), pseudo, invalid: pseudo_invalid, empty }), rabbithole_js::Holds::Node);
    // Every computed style shares one handler object.
    let cache = crate::agent::shared_private_symbol(realm, "getComputedStyle.handler");
    let global = realm.global();
    let cached = realm.obj(global).props.get(&rabbithole_js::PropertyKey::Symbol(cache)).map(|p| p.value.clone());
    let handler = match cached.as_ref().map(Value::v) {
        Some(V::Object(handler)) => handler,
        _ => {
            let handler = realm.new_object();
            let traps: [(&str, rabbithole_js::NativeFn); 5] = [("get", cs_get), ("set", cs_set_trap), ("has", cs_has), ("ownKeys", cs_own_keys), ("getOwnPropertyDescriptor", cs_get_own_property)];
            for (name, f) in traps {
                realm.define_method(handler, name, 3, f);
            }
            realm.define_property(global, cache, Value::Object(handler), 0);
            handler
        }
    };
    let proxy = realm.alloc(rabbithole_js::heap::Object::new(None, rabbithole_js::ObjectKind::Proxy { target, handler, revoked: false }));
    Ok(Value::Object(proxy))
}

// ---------------------------------------------------------------- matchMedia

/// `mediaList(text)`: the serialized queries of a media query list (an
/// empty array for an empty list).
pub(crate) fn media_list_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    let q = rabbithole_css::parse_media_query(&text);
    let items: Vec<Value> = q.serialize_each().iter().map(|s| Value::str(s)).collect();
    Ok(realm.new_array_value(items))
}

/// `containerParse(prelude)`: the `[name, query]` pairs of a valid
/// `@container` prelude in canonical text, or null when it is invalid.
pub(crate) fn container_parse_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    let Some(q) = rabbithole_css::container::parse(&rabbithole_css::Tokenizer::tokenize(&text)) else { return Ok(Value::Null) };
    let unknown = q.has_unknown();
    let items: Vec<Value> = q.conditions().iter().map(|(n, c)| realm.new_array_value(vec![Value::str(n), Value::str(&rabbithole_css::container::keep_style_values(c, &text)), Value::Bool(unknown)])).collect();
    Ok(realm.new_array_value(items))
}

/// `mediaSerialize(text)`: the serialization of a media query list.
pub(crate) fn media_serialize_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    Ok(Value::str(&rabbithole_css::parse_media_query(&text).serialize()))
}

fn mql_matches(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let media = realm.get_str(this, "media")?;
    let media = realm.to_rust_string(media)?;
    let q = rabbithole_css::parse_media_query(&media);
    let (w, h, dpr) = with_env(|env| {
        let (w, h) = env.fresh_viewport();
        if let Some(screen) = env.screen_size() {
            rabbithole_css::media::set_device_size(Some(screen));
        }
        rabbithole_css::media::set_color_scheme(env.color_scheme());
        (w, h, env.device_pixel_ratio())
    });
    Ok(Value::Bool(q.evaluate_dpr(&rabbithole_css::MediaEnv { width: w, height: h, screen: true, scripting: true }, dpr)))
}

fn mql_noop(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Undefined)
}

fn match_media(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    crate::window::window_receiver(realm, &this)?;
    let media = arg_str(realm, args, 0)?;
    let p = proto("MediaQueryList");
    let o = realm.new_object_with_proto(Some(p));
    let media = rabbithole_css::parse_media_query(&media).serialize();
    realm.define_property(o, "media", Value::str(&media), rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    realm.define_accessor(o, "matches", Some(mql_matches), None, rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    realm.define_property(o, "onchange", Value::Null, rabbithole_js::ALL);
    Ok(Value::Object(o))
}

/// Legacy HTML editing commands use an absolute CSS color, serialized for
/// a style declaration or converted to an opaque HTML font color.
pub(crate) fn editing_color(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    let tokens = rabbithole_css::Tokenizer::tokenize(&text);
    Ok(match rabbithole_style::values::parse_color(&tokens) {
        Some(rabbithole_style::values::ColorValue::Color(c)) => Value::str(&color_css(c)),
        _ => Value::Null,
    })
}

/// Font-relative length units (CSS Values 4 §6.1).
fn font_relative_unit(u: &str) -> bool {
    ["em", "rem", "ex", "rex", "cap", "rcap", "ch", "rch", "ic", "ric", "lh", "rlh"].iter().any(|k| u.eq_ignore_ascii_case(k))
}

/// A canvas color: `[r, g, b, a]` with sRGB bytes, colors outside sRGB
/// gamut mapped (CSS Color 4 §13.2); null when invalid.
pub(crate) fn canvas_color(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    use rabbithole_style::color_model::{gamut_map_srgb, Spec};
    let text = arg_str(realm, args, 0)?;
    let tokens = rabbithole_css::Tokenizer::tokenize(&text);
    // Without a style context (OffscreenCanvas), colors depending on one
    // are invalid: font-relative lengths have nothing to resolve against.
    if realm.to_boolean(&arg(args, 1)) && tokens.iter().any(|t| matches!(t, Token::Dimension(_, u) if font_relative_unit(u))) {
        return Ok(Value::Null);
    }
    let parts = rabbithole_style::values::components(&tokens);
    let [c] = parts.as_slice() else { return Ok(Value::Null) };
    let Some(spec) = Spec::parse(c) else { return Ok(Value::Null) };
    let current = rabbithole_style::color_model::Abs::from_gfx(rabbithole_gfx::Color::BLACK);
    let Some(abs) = spec.resolve(Some(&current)) else { return Ok(Value::Null) };
    // A canvas color space other than sRGB (`display-p3`, linear spaces):
    // the color in that space, clamped.
    let space = match arg(args, 2).v() {
        V::Undefined => None,
        _ => Some(arg_str(realm, args, 2)?),
    };
    let target = match space.as_deref() {
        Some("display-p3") => Some(rabbithole_style::color_model::Space::DisplayP3),
        Some("display-p3-linear") => Some(rabbithole_style::color_model::Space::DisplayP3Linear),
        Some("srgb-linear") => Some(rabbithole_style::color_model::Space::SrgbLinear),
        _ => None,
    };
    let rgb = if target == Some(rabbithole_style::color_model::Space::DisplayP3) {
        // Colors outside Display P3 are gamut mapped, like sRGB ones.
        rabbithole_style::color_model::gamut_map_to(&abs, rabbithole_style::color_model::Space::DisplayP3)
    } else if let Some(target) = target {
        let c = abs.convert(target);
        [0, 1, 2].map(|i| if c.has(i) { c.c[i].clamp(0.0, 1.0) } else { 0.0 })
    } else if abs.legacy { let g = abs.to_gfx(); [g.r, g.g, g.b].map(|v| f64::from(v) / 255.0) } else { gamut_map_srgb(&abs) };
    let byte = |v: f64| Value::Number((v * 255.0).round().clamp(0.0, 255.0));
    // Then whether it is a legacy color (serialized as hex/rgba) and its
    // components (for color(srgb ...) serialization).
    Ok(realm.new_array_value(vec![
        byte(rgb[0]), byte(rgb[1]), byte(rgb[2]), Value::Number(abs.alpha_value().clamp(0.0, 1.0)),
        Value::Bool(abs.legacy), Value::Number(rgb[0]), Value::Number(rgb[1]), Value::Number(rgb[2]),
    ]))
}

fn css_supports(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() { return Err(realm.throw_type_error("CSS.supports requires an argument")); }
    let first = arg_str(realm, args, 0)?;
    rabbithole_style::install_supports_validator();
    let matches = if args.len() == 1 {
        rabbithole_css::supports::evaluate_script_condition(&rabbithole_css::Tokenizer::tokenize(&first))
    } else {
        let value = arg_str(realm, args, 1)?;
        rabbithole_css::supports::evaluate_property(&first, &rabbithole_css::Tokenizer::tokenize(&value))
    };
    Ok(Value::Bool(matches))
}

/// `CSS.registerProperty({name, syntax, inherits, initialValue})`: the
/// registration becomes an `@property` rule of the document's script
/// registrations (which take precedence over the style sheets' rules).
fn css_register_property(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let def = arg(args, 0);
    if !def.is_object() {
        return Err(realm.throw_type_error("Failed to execute 'registerProperty' on 'CSS': parameter 1 is not of type 'PropertyDefinition'."));
    }
    let name = realm.get_str(def.clone(), "name")?;
    if name.is_undefined() {
        return Err(realm.throw_type_error("Failed to execute 'registerProperty' on 'CSS': required member name is undefined."));
    }
    let name = realm.to_rust_string(name)?;
    let syntax = realm.get_str(def.clone(), "syntax")?;
    let syntax = if syntax.is_undefined() { "*".to_string() } else { realm.to_rust_string(syntax)? };
    let inherits = realm.get_str(def.clone(), "inherits")?;
    if inherits.is_undefined() {
        return Err(realm.throw_type_error("Failed to execute 'registerProperty' on 'CSS': required member inherits is undefined."));
    }
    let inherits = realm.to_boolean(&inherits);
    let initial = realm.get_str(def, "initialValue")?;
    let initial = if initial.is_undefined() { None } else { Some(realm.to_rust_string(initial)?) };
    if !name.starts_with("--") || name.len() < 3 {
        return Err(crate::misc::dom_exception(realm, "SyntaxError", "The name provided is not a valid custom property name."));
    }
    let Some(parsed) = rabbithole_css::function::Syntax::parse_string(&syntax) else {
        return Err(crate::misc::dom_exception(realm, "SyntaxError", "The syntax provided is not a valid custom property syntax."));
    };
    let initial_tokens = initial.as_deref().map(rabbithole_css::Tokenizer::tokenize);
    let valid = match &initial_tokens {
        Some(t) => rabbithole_style::registered::initial_value(&parsed, t).is_some(),
        None => parsed.is_universal(),
    };
    if !valid {
        return Err(crate::misc::dom_exception(realm, "SyntaxError", "The initial value provided does not parse for the given syntax."));
    }
    let mut rule = String::from("@property ");
    push_escaped_ident(&mut rule, &name);
    rule.push_str(" { syntax: \"");
    rule.push_str(&syntax.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " "));
    rule.push_str(&format!("\"; inherits: {inherits};"));
    if let Some(v) = &initial {
        rule.push_str(" initial-value: ");
        rule.push_str(v);
        rule.push(';');
    }
    rule.push_str(" }");
    let head = format!("{} {{", rule.split(" {").next().unwrap_or_default());
    let added = crate::host::with_doc(0, |doc| {
        let key = rabbithole_dom::Document::SCRIPT_PROPERTIES;
        let mut list = doc.adopted_styles.get(&key).cloned().unwrap_or_default();
        if list.iter().any(|r| r.starts_with(&head)) {
            return false;
        }
        list.push(rule);
        doc.adopted_styles.insert(key, list);
        true
    });
    if !added {
        return Err(crate::misc::dom_exception(realm, "InvalidModificationError", "The name provided has already been registered."));
    }
    crate::host::mark_dirty();
    Ok(Value::Undefined)
}

/// Append a custom property name, escaping what an identifier cannot hold.
fn push_escaped_ident(out: &mut String, name: &str) {
    for c in name.chars() {
        if c == '\0' {
            out.push('\u{fffd}');
        } else if c.is_ascii_alphanumeric() || c == '-' || c == '_' || (c as u32) >= 0x80 {
            out.push(c);
        } else if c.is_ascii_control() {
            out.push_str(&format!("\\{:x} ", c as u32));
        } else {
            out.push('\\');
            out.push(c);
        }
    }
}

fn css_escape(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return Err(realm.throw_type_error("Failed to execute 'escape' on 'CSS': 1 argument required, but only 0 present."));
    }
    let s = arg_str(realm, args, 0)?;
    Ok(Value::str(&escape_css_identifier(&s)))
}

/// CSS.escape: serialize an identifier (CSSOM "serialize an identifier").
fn escape_css_identifier(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c == '\0' {
            out.push('\u{fffd}');
        } else if c.is_ascii_control()
            || (i == 0 && c.is_ascii_digit())
            || (i == 1 && c.is_ascii_digit() && chars[0] == '-')
        {
            out.push_str(&format!("\\{:x} ", c as u32));
        } else if i == 0 && c == '-' && chars.len() == 1 {
            out.push_str("\\-");
        } else if c.is_ascii_alphanumeric() || c == '-' || c == '_' || (c as u32) >= 0x80 {
            out.push(c);
        } else {
            out.push('\\');
            out.push(c);
        }
    }
    out
}

pub(crate) fn install(realm: &mut Realm) {
    let csd = define_class(realm, "CSSStyleDeclaration", None, illegal_ctor);
    use crate::agent::node_read;
    realm.define_method(csd, "setProperty", 2, node_read!(style_set_property));
    realm.define_method(csd, "getPropertyValue", 1, node_read!(style_get_property_value));
    realm.define_method(csd, "getPropertyPriority", 1, node_read!(style_get_property_priority));
    realm.define_method(csd, "removeProperty", 1, node_read!(style_remove_property));
    realm.define_method(csd, "item", 1, node_read!(style_item));
    let flags = rabbithole_js::ENUMERABLE | rabbithole_js::CONFIGURABLE;
    realm.define_accessor(csd, "cssText", Some(node_read!(declaration_text)), Some(node_read!(set_declaration_text)), flags);
    realm.define_accessor(csd, "length", Some(node_read!(declaration_length)), None, flags);
    realm.define_accessor(csd, "parentRule", Some(node_read!(declaration_parent)), None, flags);
    define_class(realm, "CSSStyleProperties", Some("CSSStyleDeclaration"), illegal_ctor);
    define_class(realm, "CSSPageDescriptors", Some("CSSStyleDeclaration"), illegal_ctor);
    let mql = define_class(realm, "MediaQueryList", Some("EventTarget"), illegal_ctor);
    realm.define_method(mql, "addListener", 1, mql_add_listener);
    realm.define_method(mql, "removeListener", 1, mql_noop);
    let g = realm.global();
    realm.define_method(g, "getComputedStyle", 1, get_computed_style);
    realm.define_method(g, "matchMedia", 1, match_media);
    let css = realm.new_object();
    realm.define_method(css, "supports", 1, css_supports);
    realm.define_method(css, "escape", 1, css_escape);
    realm.define_method(css, "registerProperty", 1, css_register_property);
    realm.define_global("CSS", Value::Object(css));
    define_class(realm, "CSSStyleSheet", None, css_style_sheet_ctor);
    define_class(realm, "StyleSheet", None, illegal_ctor);
    define_class(realm, "CSSRule", None, illegal_ctor);
}

fn mql_add_listener(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    // `addListener(fn)` ≡ addEventListener('change', fn)
    let f = arg(args, 0);
    let add = realm.get_str(this.clone(), "addEventListener")?;
    realm.call(add, this, &[Value::str("change"), f])
}

fn css_style_sheet_ctor(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let rules = realm.new_array_value(vec![]);
    let o = object_from(realm, vec![("cssRules", rules.clone()), ("rules", rules), ("href", Value::Null), ("disabled", Value::Bool(false))]);
    if let V::Object(id) = o.v() {
        realm.define_method(id, "insertRule", 2, cs_zero);
        realm.define_method(id, "deleteRule", 1, mql_noop);
        realm.define_method(id, "replaceSync", 1, mql_noop);
        realm.define_method(id, "replace", 1, mql_noop);
    }
    Ok(o)
}

/// `cssomTransformList(text)`: a DOMMatrix init string parsed as a CSS
/// `<transform-list>` with absolute lengths only (Geometry 1 §6.1): an
/// array of `[name, ...arguments]` (lengths in px, angles in degrees;
/// empty for `none`), or null when it is invalid.
pub(crate) fn cssom_transform_list(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    let Some(ops) = transform_list(&text) else { return Ok(Value::Null) };
    let items = ops.into_iter().map(|(name, values)| {
        let mut v = vec![Value::str(name)];
        v.extend(values.into_iter().map(Value::Number));
        realm.new_array_value(v)
    }).collect();
    Ok(realm.new_array_value(items))
}

fn transform_list(text: &str) -> Option<Vec<(&'static str, Vec<f64>)>> {
    use rabbithole_style::color_calc::Ty;
    // (The empty string is the identity, as `none`.)
    if text.is_empty() {
        return Some(Vec::new());
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(text);
    let parts = rabbithole_style::values::components(&tokens);
    if let [c] = parts.as_slice() {
        if rabbithole_style::values::is_ident(c, "none") {
            return Some(Vec::new());
        }
    }
    if parts.is_empty() {
        return None;
    }
    // Only absolute lengths: relative units, percentages and functions
    // that need an element are invalid here.
    let absolute = |c: &[Token]| c.iter().all(|t| match t {
        Token::Dimension(_, u) => matches!(u.to_ascii_lowercase().as_str(), "px" | "cm" | "mm" | "q" | "in" | "pt" | "pc" | "deg" | "rad" | "grad" | "turn"),
        Token::Percentage(_) => false,
        Token::Function(f) => !matches!(f.to_ascii_lowercase().as_str(), "sibling-index" | "sibling-count" | "random" | "var" | "env" | "attr"),
        _ => true,
    });
    let length = |c: &[Token]| -> Option<f64> {
        if !absolute(c) { return None; }
        match c {
            [Token::Number(n, _)] if *n == 0.0 => Some(0.0),
            [Token::Number(..)] => None,
            _ => rabbithole_style::values::math(c, Ty::LENGTH).or_else(|| match rabbithole_style::values::parse_length(c)? {
                rabbithole_style::values::LengthValue::Px(v) => Some(v as f64),
                _ => None,
            }),
        }
    };
    let angle = |c: &[Token]| -> Option<f64> {
        if !absolute(c) { return None; }
        match c {
            [Token::Number(n, _)] if *n == 0.0 => Some(0.0),
            [Token::Number(..)] => None,
            [Token::Dimension(v, u)] => Some(match u.to_ascii_lowercase().as_str() {
                "deg" => *v as f64,
                "rad" => (*v as f64).to_degrees(),
                "grad" => *v as f64 * 0.9,
                "turn" => *v as f64 * 360.0,
                _ => return None,
            }),
            _ => rabbithole_style::values::math(c, Ty::ANGLE),
        }
    };
    let number = |c: &[Token]| -> Option<f64> {
        if !absolute(c) { return None; }
        match c {
            [Token::Number(n, _)] => Some(*n as f64),
            _ => rabbithole_style::values::math(c, Ty::NUMBER),
        }
    };
    let mut out = Vec::new();
    for p in &parts {
        let [Token::Function(name), .., Token::CloseParen] = p else { return None };
        let inner = rabbithole_style::values::components(&p[1..p.len() - 1]);
        let groups = rabbithole_style::values::split_commas(&inner);
        // Each argument is one component.
        let args: Vec<&[Token]> = groups.iter().map(|g| match g.as_slice() { [c] => Some(*c), _ => None }).collect::<Option<_>>()?;
        let n = args.len();
        let all = |f: &dyn Fn(&[Token]) -> Option<f64>| args.iter().map(|a| f(a)).collect::<Option<Vec<f64>>>();
        let lname = name.to_ascii_lowercase();
        let (key, values): (&'static str, Vec<f64>) = match (lname.as_str(), n) {
            ("matrix", 6) => ("matrix", all(&number)?),
            ("matrix3d", 16) => ("matrix3d", all(&number)?),
            ("translate", 1 | 2) => ("translate", all(&length)?),
            ("translatex", 1) => ("translatex", all(&length)?),
            ("translatey", 1) => ("translatey", all(&length)?),
            ("translatez", 1) => ("translatez", all(&length)?),
            ("translate3d", 3) => ("translate3d", all(&length)?),
            ("scale", 1 | 2) => ("scale", all(&number)?),
            ("scalex", 1) => ("scalex", all(&number)?),
            ("scaley", 1) => ("scaley", all(&number)?),
            ("scalez", 1) => ("scalez", all(&number)?),
            ("scale3d", 3) => ("scale3d", all(&number)?),
            ("rotate" | "rotatez", 1) => ("rotate", all(&angle)?),
            ("rotatex", 1) => ("rotatex", all(&angle)?),
            ("rotatey", 1) => ("rotatey", all(&angle)?),
            ("rotate3d", 4) => ("rotate3d", vec![number(args[0])?, number(args[1])?, number(args[2])?, angle(args[3])?]),
            ("skew", 1 | 2) => ("skew", all(&angle)?),
            ("skewx", 1) => ("skewx", all(&angle)?),
            ("skewy", 1) => ("skewy", all(&angle)?),
            ("perspective", 1) => match args[0] {
                c if rabbithole_style::values::is_ident(c, "none") => ("perspective", Vec::new()),
                c => ("perspective", vec![length(c).filter(|v| *v >= 0.0)?]),
            },
            _ => return None,
        };
        out.push((key, values));
    }
    Some(out)
}
