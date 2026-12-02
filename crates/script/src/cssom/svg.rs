//! Computed values of the SVG painting properties, which the style system
//! keeps as the declared tokens of each element (`ComputedStyle::svg_props`)
//! for the SVG renderer: inheritance and the computed forms are applied
//! here.

use super::{color_css, images, tokens_to_css};
use rabbithole_css::Token;
use rabbithole_style::values::{self, ColorValue, LengthValue};
use rabbithole_style::ComputedStyle;

/// (property, inherited, initial computed value).
const PROPS: &[(&str, bool, &str)] = &[
    ("fill", true, "rgb(0, 0, 0)"),
    ("fill-opacity", true, "1"),
    ("fill-rule", true, "nonzero"),
    ("stroke", true, "none"),
    ("stroke-width", true, "1px"),
    ("stroke-opacity", true, "1"),
    ("stroke-linecap", true, "butt"),
    ("stroke-linejoin", true, "miter"),
    ("stroke-miterlimit", true, "4"),
    ("stroke-dasharray", true, "none"),
    ("stroke-dashoffset", true, "0px"),
    ("text-anchor", true, "start"),
    ("paint-order", true, "normal"),
    ("clip-rule", true, "nonzero"),
    ("color-interpolation-filters", true, "linearrgb"),
    ("vector-effect", false, "none"),
    ("stop-color", false, "rgb(0, 0, 0)"),
    ("stop-opacity", false, "1"),
    ("flood-color", false, "rgb(0, 0, 0)"),
    ("flood-opacity", false, "1"),
    ("lighting-color", false, "rgb(255, 255, 255)"),
];

/// Whether `prop` is one of these properties.
pub(super) fn handles(prop: &str) -> bool {
    PROPS.iter().any(|p| p.0 == prop)
}

/// The computed value of `prop` for an element whose style is `chain[0]`,
/// `chain[1..]` being its ancestors' styles (nearest first).
pub(super) fn computed(prop: &str, chain: &[std::rc::Rc<ComputedStyle>]) -> Option<String> {
    let &(_, inherited, initial) = PROPS.iter().find(|p| p.0 == prop)?;
    let styles = if inherited { chain } else { &chain[..chain.len().min(1)] };
    for s in styles {
        let Some((_, tokens)) = s.svg_props.iter().find(|(n, _)| n == prop) else { continue };
        if let Some(v) = serialize(prop, tokens, s) {
            return Some(v);
        }
        // `inherit`: the parent's value; other keywords: the initial one.
        match tokens_to_css(tokens).trim().to_ascii_lowercase().as_str() {
            "inherit" => continue,
            "unset" if inherited => continue,
            _ => break,
        }
    }
    Some(initial.to_string())
}

fn number(v: f32) -> String {
    images::number(v)
}

fn color(tokens: &[Token], s: &ComputedStyle) -> Option<String> {
    match values::parse_color(tokens)? {
        ColorValue::Color(c) => Some(color_css(c)),
        ColorValue::CurrentColor => Some(color_css(s.color)),
    }
}

fn length(c: &[Token], s: &ComputedStyle) -> Option<String> {
    if let [Token::Number(n)] = c {
        return Some(format!("{}px", number(*n)));
    }
    let font = s.computed_font_size();
    Some(match values::parse_length(c)? {
        LengthValue::Px(v) => format!("{}px", number(v)),
        LengthValue::Em(v) => format!("{}px", number(v * font)),
        LengthValue::Percent(p) => format!("{}%", number(p)),
        _ => return None,
    })
}

fn serialize(prop: &str, tokens: &[Token], s: &ComputedStyle) -> Option<String> {
    let comps = values::components(tokens);
    let one = |k: &[&str]| match comps.as_slice() {
        [c] => values::ident(c).filter(|v| k.contains(&v.as_str())),
        _ => None,
    };
    match prop {
        "fill" | "stroke" => {
            if one(&["none"]).is_some() {
                return Some("none".into());
            }
            if let Some(Token::Url(u)) = comps.first().and_then(|c| c.first()) {
                let url = format!("url({})", tokens_to_css(&[Token::String(u.clone())]));
                return match &comps[1..] {
                    [] => Some(url),
                    [c] if values::is_ident(c, "none") => Some(format!("{url} none")),
                    rest => color(&rest.concat(), s).map(|c| format!("{url} {c}")),
                };
            }
            color(tokens, s)
        }
        "stop-color" | "flood-color" | "lighting-color" => color(tokens, s),
        "fill-opacity" | "stroke-opacity" | "stop-opacity" | "flood-opacity" => match comps.as_slice() {
            [[Token::Number(n)]] => Some(number(n.clamp(0.0, 1.0))),
            [[Token::Percentage(p)]] => Some(number((p / 100.0).clamp(0.0, 1.0))),
            _ => None,
        },
        "stroke-miterlimit" => match comps.as_slice() {
            [[Token::Number(n)]] if *n >= 1.0 => Some(number(*n)),
            _ => None,
        },
        "stroke-width" | "stroke-dashoffset" => match comps.as_slice() {
            [c] => length(c, s).filter(|v| prop != "stroke-width" || !v.starts_with('-')),
            _ => None,
        },
        "stroke-dasharray" => {
            if one(&["none"]).is_some() {
                return Some("none".into());
            }
            let parts: Option<Vec<String>> = comps.iter().filter(|c| !matches!(c, [Token::Comma])).map(|c| length(c, s).filter(|v| !v.starts_with('-'))).collect();
            parts.filter(|p| !p.is_empty()).map(|p| p.join(", "))
        }
        "fill-rule" | "clip-rule" => one(&["nonzero", "evenodd"]),
        "stroke-linecap" => one(&["butt", "round", "square"]),
        "stroke-linejoin" => one(&["miter", "round", "bevel", "miter-clip", "arcs"]),
        "text-anchor" => one(&["start", "middle", "end"]),
        "vector-effect" => one(&["none", "non-scaling-stroke"]),
        "color-interpolation-filters" => one(&["auto", "srgb", "linearrgb"]),
        "paint-order" => {
            let words: Option<Vec<String>> = comps.iter().map(|c| values::ident(c).filter(|k| matches!(k.as_str(), "normal" | "fill" | "stroke" | "markers"))).collect();
            let words = words?;
            if words.len() == 1 && words[0] == "normal" {
                return Some("normal".into());
            }
            if words.is_empty() || words.iter().any(|w| w == "normal") {
                return None;
            }
            // The shortest form giving the same order.
            let mut order = words.clone();
            for w in ["fill", "stroke", "markers"] {
                if !order.iter().any(|o| o == w) {
                    order.push(w.into());
                }
            }
            let canonical = ["fill", "stroke", "markers"];
            if order.iter().map(String::as_str).eq(canonical) {
                return Some("normal".into());
            }
            let keep = if order[1..].iter().map(String::as_str).eq(canonical.iter().copied().filter(|w| *w != order[0])) { 1 } else { 2 };
            Some(order[..keep].join(" "))
        }
        _ => None,
    }
}
