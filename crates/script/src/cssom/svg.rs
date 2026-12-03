//! Computed values of the SVG painting properties, which the style system
//! keeps as the declared tokens of each element (`ComputedStyle::svg_props`)
//! for the SVG renderer: inheritance and the computed forms are applied
//! here.

use super::{color_css, images, tokens_to_css};
use rabbithole_css::Token;
use rabbithole_style::values::{self, LengthValue};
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
    ("color-interpolation", true, "srgb"),
    ("vector-effect", false, "none"),
    ("stop-color", false, "rgb(0, 0, 0)"),
    ("stop-opacity", false, "1"),
    ("flood-color", false, "rgb(0, 0, 0)"),
    ("flood-opacity", false, "1"),
    ("lighting-color", false, "rgb(255, 255, 255)"),
];

/// Whether `prop` is one of these properties.
pub(super) fn handles(prop: &str) -> bool {
    // (Cheap rejection: every name starts with one of these letters.)
    matches!(prop.as_bytes().first(), Some(b'f' | b's' | b't' | b'p' | b'c' | b'v' | b'l')) && PROPS.iter().any(|p| p.0 == prop)
}

/// The computed value of `prop` for an element whose style is `chain[0]`,
/// `chain[1..]` being its ancestors' styles (nearest first).
pub(super) fn computed(prop: &str, chain: &[(std::rc::Rc<ComputedStyle>, Option<String>)]) -> Option<String> {
    let &(_, inherited, initial) = PROPS.iter().find(|p| p.0 == prop)?;
    let styles = if inherited { chain } else { &chain[..chain.len().min(1)] };
    for (s, attribute) in styles {
        // CSS, else the element's presentation attribute (which the
        // cascade leaves to this lookup and to the SVG renderer).
        let attr_tokens;
        let tokens = match s.svg_props.iter().find(|(n, _)| n == prop) {
            Some((_, t)) => t.as_slice(),
            None => match attribute {
                Some(a) => {
                    attr_tokens = rabbithole_css::Tokenizer::tokenize(a);
                    match serialize(prop, &attr_tokens, s) {
                        Some(v) => return Some(v),
                        // (An invalid attribute is as if absent.)
                        None => continue,
                    }
                }
                None => continue,
            },
        };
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
    use rabbithole_style::color_model::{Abs, Spec};
    let comps = values::components(tokens);
    let [c] = comps.as_slice() else { return None };
    let abs = Spec::parse(c)?.resolve(Some(&Abs::from_gfx(s.color)))?;
    Some(if abs.legacy { color_css(abs.to_gfx()) } else { abs.to_css() })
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
            [[Token::Number(n)]] if *n >= 0.0 => Some(number(*n)),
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
        // (Other keywords are kept as declared.)
        "stroke-linejoin" => match comps.as_slice() { [c] => values::ident(c).filter(|k| !matches!(k.as_str(), "inherit" | "initial" | "unset" | "revert" | "revert-layer")), _ => None },
        "text-anchor" => one(&["start", "middle", "end"]),
        "vector-effect" => one(&["none", "non-scaling-stroke"]),
        "color-interpolation-filters" | "color-interpolation" => one(&["auto", "srgb", "linearrgb"]),
        "paint-order" => {
            let words: Option<Vec<String>> = comps.iter().map(|c| values::ident(c).filter(|k| matches!(k.as_str(), "normal" | "fill" | "stroke" | "markers"))).collect();
            words.filter(|w| !w.is_empty()).map(|w| w.join(" "))
        }
        _ => None,
    }
}

/// The geometry properties and `transform`, mapped from the presentation
/// attributes of the SVG elements they apply to (the cascade leaves them
/// to the renderer): the attribute's value when no CSS value is set.
pub(super) fn geometry_attribute(tag: &str, prop: &str, attr: &dyn Fn(&str) -> Option<String>, s: &ComputedStyle) -> Option<String> {
    let mapped = match prop {
        "cx" | "cy" => matches!(tag, "circle" | "ellipse"),
        "r" => tag == "circle",
        "rx" | "ry" => matches!(tag, "rect" | "ellipse"),
        "x" | "y" => matches!(tag, "rect" | "image" | "foreignObject" | "svg" | "symbol" | "use"),
        "width" | "height" => matches!(tag, "rect" | "image" | "foreignObject" | "symbol" | "use"),
        "transform" => true,
        _ => false,
    };
    if !mapped {
        return None;
    }
    if prop == "transform" {
        if !s.transform.is_empty() {
            return None;
        }
        let name = match tag {
            "linearGradient" | "radialGradient" => "gradientTransform",
            "pattern" => "patternTransform",
            "svg" => return None,
            _ => "transform",
        };
        let m = rabbithole_style::cascade::svg_transform_matrix(&attr(name)?)?;
        let parts: Vec<String> = m.iter().map(|v| number(*v as f32)).collect();
        return Some(format!("matrix({})", parts.join(", ")));
    }
    let unset = match prop {
        "width" => s.width.is_auto(),
        "height" => s.height.is_auto(),
        _ => {
            let initial = rabbithole_style::SvgGeometry::default();
            s.svg_geometry.as_deref().copied().unwrap_or_default().get(prop) == initial.get(prop)
        }
    };
    if !unset {
        return None;
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(&attr(prop)?);
    let comps = values::components(&tokens);
    let [c] = comps.as_slice() else { return None };
    let v = length(c, s)?;
    // (Negative radii and sizes are invalid.)
    (!(matches!(prop, "r" | "rx" | "ry" | "width" | "height") && v.starts_with('-'))).then_some(v)
}
