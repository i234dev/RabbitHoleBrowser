//! Computed CSS Images values from the same layers used for painting.
use super::{color_css, effects::degrees, position_css, tokens_to_css};
use rabbithole_css::Token;
use rabbithole_style::{BackgroundImage, BackgroundLayer, ColorInterp, GradientDirection, GradientStop, HueMethod, InterpSpace, Length, RadialShape, RadialSize};

pub(super) fn layers(layers: &[BackgroundLayer]) -> String {
    if layers.is_empty() {
        return "none".into();
    }
    layers.iter().map(|layer| image(&layer.image)).collect::<Vec<_>>().join(", ")
}

fn position(parts: &mut Vec<String>, (x, y): &(Length, Length)) {
    if !matches!((x,y), (Length::Percent(50.0), Length::Percent(50.0))) {
        parts.push(format!("at {} {}", position_css(x), position_css(y)));
    }
}

pub(super) fn image(image: &BackgroundImage) -> String {
    let mut prelude = Vec::new();
    let (kind, stops, repeating, interp) = match image {
        BackgroundImage::None => return "none".into(),
        BackgroundImage::Set(set) => {
            let options: Vec<String> = set.options.iter().map(|o| {
                let mime = o.mime.as_ref().map_or_else(String::new, |m| format!(" type({})", tokens_to_css(&[Token::String(m.clone())])));
                format!("{} {}dppx{mime}", super::images::image(&o.image), number(o.resolution))
            }).collect();
            return format!("image-set({})", options.join(", "));
        }
        BackgroundImage::Url(url) => return format!("url({})", tokens_to_css(&[Token::String(url.clone())])),
        BackgroundImage::ScaledUrl(url, res) => return format!("image-set(url({}) {}dppx)", tokens_to_css(&[Token::String(url.clone())]), number(*res)),
        BackgroundImage::Fallback(list) => return format!("image({})", list.iter().map(|i| super::images::image(i)).collect::<Vec<_>>().join(", ")),
        BackgroundImage::CrossFade(list) => {
            let parts: Vec<String> = list.iter().map(|(i, p)| match p {
                Some(p) => format!("{} {}%", super::images::image(i), number(*p)),
                None => super::images::image(i),
            }).collect();
            return format!("cross-fade({})", parts.join(", "));
        }
        BackgroundImage::Solid(c, components) => return components.as_ref().map_or_else(|| color_css(*c), |c| c.to_css()),
        BackgroundImage::LinearGradient { direction, stops, repeating, interp } => {
            match direction {
                GradientDirection::Angle(a) if (*a - std::f32::consts::PI).abs() > f32::EPSILON => prelude.push(degrees(*a)),
                GradientDirection::Corner(x, y) if (*x,*y) != (0,1) => {
                    let mut words = vec!["to"];
                    if *x != 0 { words.push(if *x < 0 { "left" } else { "right" }); }
                    if *y != 0 { words.push(if *y < 0 { "top" } else { "bottom" }); }
                    prelude.push(words.join(" "));
                }
                _ => {}
            }
            ("linear", stops, repeating, interp)
        }
        BackgroundImage::RadialGradient { shape,size,position: center,stops,repeating,interp } => {
            match size {
                RadialSize::Explicit(x,y) => {
                    prelude.push(position_css(x));
                    if matches!(shape,RadialShape::Ellipse) { prelude.push(position_css(y)); }
                }
                _ => {
                    if matches!(shape,RadialShape::Circle) { prelude.push("circle".into()); }
                    let extent = match size {
                        RadialSize::ClosestSide => "closest-side",
                        RadialSize::FarthestSide => "farthest-side",
                        RadialSize::ClosestCorner => "closest-corner",
                        _ => "",
                    };
                    if !extent.is_empty() { prelude.push(extent.into()); }
                }
            }
            position(&mut prelude,center);
            ("radial", stops, repeating, interp)
        }
        BackgroundImage::ConicGradient { angle,position: center,stops,repeating,interp } => {
            if *angle != 0.0 { prelude.push(format!("from {}",degrees(*angle))); }
            position(&mut prelude,center);
            ("conic", stops, repeating, interp)
        }
    };
    let default = if stops.iter().any(|s| s.wide.is_some() || s.components.is_some()) { InterpSpace::Oklab } else { InterpSpace::Srgb };
    if interp.space != default || interp.hue != HueMethod::Shorter {
        prelude.push(interpolation(*interp));
    }
    let mut args = Vec::with_capacity(stops.len() + 1);
    if !prelude.is_empty() { args.push(prelude.join(" ")); }
    args.extend(stops.iter().map(stop));
    let prefix = if *repeating { "repeating-" } else { "" };
    format!("{prefix}{kind}-gradient({})",args.join(", "))
}

pub(super) fn number(v: f32) -> String {
    let r = (v as f64 * 1e6).round() / 1e6;
    format!("{r}")
}

fn interpolation(interp: ColorInterp) -> String {
    let hue = match interp.hue {
        HueMethod::Shorter => "",
        HueMethod::Longer => " longer hue",
        HueMethod::Increasing => " increasing hue",
        HueMethod::Decreasing => " decreasing hue",
    };
    format!("in {}{hue}",interp.space.css_name())
}

fn stop(stop: &GradientStop) -> String {
    let mut parts = Vec::new();
    if !stop.hint {
        parts.push(stop.components.as_ref().map_or_else(|| color_css(stop.color), |c| c.to_css()));
    }
    if let Some(p) = &stop.position {
        parts.push(match p {
            Length::Percent(v) if stop.angular => degrees(*v / 100.0 * std::f32::consts::TAU),
            _ => position_css(p),
        });
    }
    parts.join(" ")
}

/// Canonicalize nested math before serializing gradients and image-set
/// options, including individual images inside a content list.
pub(super) fn specified_value(name: &str, tokens: &[Token]) -> Option<String> {
    match rabbithole_style::specified_math::specified(name, tokens, &tokens_to_css) {
        Some(Some(text)) => specified_images(&rabbithole_css::Tokenizer::tokenize(&text)),
        Some(None) => None,
        None => specified_images(tokens),
    }
}

/// The specified value of an image list (`background-image`) with its
/// gradients in canonical form (CSS Images 4 §3.1: the color
/// interpolation method follows the gradient's direction or shape, and
/// is omitted when it is the default for its stops). None when a
/// gradient is invalid.
/// `cross-fade(<image> <percentage>?, ...)` (CSS Images 4 §2.6): the image
/// before its percentage, the arguments joined by `, `.
fn specified_cross_fade(c: &[Token]) -> Option<String> {
    let inner = if matches!(c.last(), Some(Token::CloseParen)) { &c[1..c.len() - 1] } else { &c[1..] };
    let parts = rabbithole_style::values::components(inner);
    let mut args = Vec::new();
    for arg in rabbithole_style::values::split_commas(&parts) {
        let (mut image, mut percentage) = (None, None);
        for comp in arg {
            let is_percentage = matches!(comp, [Token::Percentage(_)])
                || matches!(comp.first(), Some(Token::Function(f)) if rabbithole_style::color_calc::is_math_function(f) && !f.eq_ignore_ascii_case("color-mix"));
            if is_percentage {
                percentage = Some(tokens_to_css(comp));
            } else {
                image = Some(specified_images(comp)?);
            }
        }
        let mut text = image?;
        if let Some(p) = percentage {
            text.push(' ');
            text.push_str(&p);
        }
        args.push(text);
    }
    Some(format!("cross-fade({})", args.join(", ")))
}

pub(super) fn specified_images(tokens: &[Token]) -> Option<String> {
    let parts = rabbithole_style::values::components(tokens);
    let mut out = String::new();
    for c in &parts {
        match c {
            [Token::Comma] => out.push_str(", "),
            [Token::Function(f), ..] if f.to_ascii_lowercase().ends_with("gradient") => out.push_str(&specified_gradient(c)?),
            [Token::Function(f), ..] if f.eq_ignore_ascii_case("image-set") || f.eq_ignore_ascii_case("-webkit-image-set") => {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                out.push_str(&specified_image_set(c)?)
            }
            // `image(<color>)`, its color in canonical form.
            [Token::Function(f), ..] if f.eq_ignore_ascii_case("image") && matches!(c.last(), Some(Token::CloseParen)) => {
                let args = rabbithole_style::values::components(&c[1..c.len() - 1]);
                if let [color] = args.as_slice() {
                    if !out.is_empty() && !out.ends_with(' ') {
                        out.push(' ');
                    }
                    out.push_str(&format!("image({})", legacy_color(color)));
                } else {
                    out.push_str(&tokens_to_css(c));
                }
            }
            [Token::Function(f), ..] if f.eq_ignore_ascii_case("cross-fade") => {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                out.push_str(&specified_cross_fade(c)?)
            }
            _ => {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                out.push_str(&tokens_to_css(c));
            }
        }
    }
    Some(out)
}

/// A color written as `#hex`, `rgb()`, `hsl()` or `hwb()` serializes as
/// `rgb()` / `rgba()` (CSS Color 4 §15); anything else as written, as do
/// relative colors and missing (`none`) components.
fn legacy_color(p: &[Token]) -> String {
    let legacy = match p.first() {
        Some(Token::Hash(_) | Token::HashUnrestricted(_)) => p.len() == 1,
        Some(Token::Function(f)) => ["rgb", "rgba", "hsl", "hsla", "hwb"].iter().any(|n| f.eq_ignore_ascii_case(n))
            && !p.iter().any(|t| matches!(t, Token::Ident(w) if w.eq_ignore_ascii_case("none") || w.eq_ignore_ascii_case("from"))),
        _ => false,
    };
    if legacy {
        if let Some(rabbithole_style::values::ColorValue::Color(c)) = rabbithole_style::values::parse_color_component(p) {
            return color_css(c);
        }
    }
    tokens_to_css(p)
}

const SPACES: [&str; 15] = ["srgb", "srgb-linear", "display-p3", "a98-rgb", "prophoto-rgb", "rec2020", "lab", "oklab", "xyz", "xyz-d50", "xyz-d65", "hsl", "hwb", "lch", "oklch"];

fn specified_gradient(c: &[Token]) -> Option<String> {
    use rabbithole_style::values::{components, ident, is_ident, split_commas};
    let Some(Token::Function(name)) = c.first() else { return None };
    let name = name.to_ascii_lowercase();
    if !matches!(c.last(), Some(Token::CloseParen)) {
        return None;
    }
    // (The painting parser validates the rest.)
    let ctx = rabbithole_style::values::LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 8.0, ex: 8.0, ic: 16.0, lh: 19.2 };
    rabbithole_style::props::background::parse_gradient(c, rabbithole_gfx::Color::BLACK, &ctx)?;
    let inner = components(&c[1..c.len() - 1]);
    let args = split_commas(&inner);
    let first = args.first()?;
    let is_color = |p: &[Token]| rabbithole_style::values::parse_color_component(p).is_some();
    let prelude = !first.is_empty() && !is_color(first[0]);
    let (spec, method, stops) = if prelude {
        // `in <method>` before or after the direction / shape.
        let at = first.iter().position(|p| is_ident(p, "in"));
        let (spec, method): (Vec<&[Token]>, Option<Vec<String>>) = match at {
            None => (first.clone(), None),
            Some(i) => {
                let words: Vec<String> = first[i + 1..].iter().map(|p| ident(p)).collect::<Option<_>>().unwrap_or_default();
                // The method: a space, then an optional `<hue> hue`.
                let polar = |s: &str| matches!(s, "hsl" | "hwb" | "lch" | "oklch");
                let space = first.get(i + 1).and_then(|p| ident(p)).filter(|s| SPACES.contains(&s.as_str()))?;
                let hue = first.get(i + 2).and_then(|p| ident(p)).filter(|h| matches!(h.as_str(), "shorter" | "longer" | "increasing" | "decreasing"))
                    .filter(|_| first.get(i + 3).is_some_and(|p| is_ident(p, "hue")));
                if hue.is_some() && !polar(&space) {
                    return None;
                }
                let used = 2 + if hue.is_some() { 2 } else { 0 };
                let _ = words;
                let rest_start = i + used;
                let spec: Vec<&[Token]> = first[..i].iter().chain(first[rest_start.min(first.len())..].iter()).copied().collect();
                // (The method comes first or last, never inside.)
                if i > 0 && rest_start < first.len() {
                    return None;
                }
                let mut m = vec![if space == "xyz" { "xyz-d65".to_string() } else { space.clone() }];
                if let Some(h) = hue.filter(|h| h != "shorter") {
                    m.push(format!("{h} hue"));
                }
                (spec, Some(m))
            }
        };
        if spec.iter().any(|p| is_ident(p, "in")) {
            return None;
        }
        (spec, method, &args[1..])
    } else {
        (Vec::new(), None, &args[..])
    };
    // The default method: sRGB for legacy colors, else Oklab.
    let legacy = stops.iter().all(|s| match s.first() {
        Some([Token::Function(f), ..]) => !matches!(f.to_ascii_lowercase().as_str(), "color" | "lab" | "lch" | "oklab" | "oklch" | "color-mix"),
        _ => true,
    });
    let method = method.map(|m| m.join(" ")).filter(|m| m != if legacy { "srgb" } else { "oklab" });
    let mut spec_text: Vec<String> = spec.iter().map(|p| tokens_to_css(p)).collect();
    canonical_gradient_line(&name, &mut spec_text);
    // `ellipse` is implied by two sizes.
    if name.contains("radial") && spec_text.first().is_some_and(|s| s == "ellipse") && spec.len() >= 3 && !is_ident(spec[1], "at") && !is_ident(spec[2], "at") {
        spec_text.remove(0);
    }
    let mut head = spec_text.join(" ");
    if let Some(m) = method {
        if !head.is_empty() {
            head.push(' ');
        }
        head.push_str("in ");
        head.push_str(&m);
    }
    let stops: Vec<String> = stops.iter().map(|s| s.iter().map(|p| legacy_color(p)).collect::<Vec<_>>().join(" ")).collect();
    let mut all = Vec::new();
    if !head.is_empty() {
        all.push(head);
    }
    all.extend(stops);
    Some(format!("{name}({})", all.join(", ")))
}

/// The direction, shape and position of a gradient as serialized: a
/// position's keywords in their order, and the defaults left out.
fn canonical_gradient_line(name: &str, words: &mut Vec<String>) {
    let vertical = |w: &str| matches!(w, "top" | "bottom" | "y-start" | "y-end");
    let horizontal = |w: &str| matches!(w, "left" | "right" | "x-start" | "x-end");
    if let Some(at) = words.iter().position(|w| w == "at") {
        let end = words[at + 1..].iter().position(|w| w == "from").map_or(words.len(), |i| at + 1 + i);
        let position = &mut words[at + 1..end];
        match position {
            [a, b] if vertical(a) || horizontal(b) => position.swap(0, 1),
            [a, _, _, _] if vertical(a) => position.rotate_left(2),
            _ => {}
        }
        if position.iter().all(|w| w == "center") {
            words.drain(at..end);
        }
    }
    if name.contains("linear") {
        if matches!(words.as_slice(), [to, side] if to == "to" && side == "bottom") {
            words.clear();
        }
    } else if name.contains("radial") {
        words.retain(|w| w != "farthest-corner");
        // `ellipse` is the default shape unless one length names a circle.
        if words.first().is_some_and(|w| w == "ellipse") && words.get(1).is_none_or(|w| w == "at" || w.ends_with("side") || w.ends_with("corner")) {
            words.remove(0);
        }
    }
}

/// `image-set()` (and `-webkit-image-set()`) in canonical form: each
/// option an image (strings as `url()`), its resolution (`1x` when
/// omitted) and its `type()`. None when invalid.
fn specified_image_set(c: &[Token]) -> Option<String> {
    use rabbithole_style::values::{components, is_ident, split_commas};
    if !matches!(c.last(), Some(Token::CloseParen)) {
        return None;
    }
    let inner = components(&c[1..c.len() - 1]);
    let mut options = Vec::new();
    for option in split_commas(&inner) {
        let (mut image, mut res, mut ty) = (None, None, None);
        for p in option {
            match p {
                [Token::String(u)] | [Token::Url(u)] if image.is_none() => image = Some(format!("url({})", tokens_to_css(&[Token::String(u.clone())]))),
                [Token::Function(f), ..] if image.is_none() && f.eq_ignore_ascii_case("url") => image = Some(tokens_to_css(p)),
                [Token::Function(f), ..] if image.is_none() && f.to_ascii_lowercase().ends_with("gradient") => image = Some(specified_gradient(p)?),
                [Token::Function(f), ..] if image.is_some() && ty.is_none() && f.eq_ignore_ascii_case("type") => {
                    let [Token::Function(_), Token::String(t), Token::CloseParen] = p else { return None };
                    ty = Some(format!("type({})", tokens_to_css(&[Token::String(t.clone())])));
                }
                [Token::Dimension(v, u)] if image.is_some() && res.is_none() && *v >= 0.0 && matches!(u.to_ascii_lowercase().as_str(), "x" | "dppx" | "dpi" | "dpcm") => res = Some(tokens_to_css(p)),
                // (A math function of resolution type, as already
                // simplified: `calc(<n>dppx)`.)
                [Token::Function(f), ..] if image.is_some() && res.is_none() && f.eq_ignore_ascii_case("calc") => {
                    let ok = p.iter().any(|t| matches!(t, Token::Dimension(_, u) if matches!(u.to_ascii_lowercase().as_str(), "x" | "dppx" | "dpi" | "dpcm")));
                    if !ok {
                        return None;
                    }
                    res = Some(tokens_to_css(p));
                }
                [Token::Function(_), ..] if image.is_none() && rabbithole_style::props::background::valid_image_set_image(p) => image = Some(tokens_to_css(p)),
                _ => return None,
            }
            if is_ident(p, "none") {
                return None;
            }
        }
        let image = image?;
        let mut text = format!("{image} {}", res.unwrap_or_else(|| "1x".into()));
        if let Some(t) = ty {
            text.push(' ');
            text.push_str(&t);
        }
        options.push(text);
    }
    (!options.is_empty()).then(|| format!("image-set({})", options.join(", ")))
}
