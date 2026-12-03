//! Computed CSS Images values from the same layers used for painting.
use super::{color_css, position_css, tokens_to_css};
use rabbithole_css::Token;
use rabbithole_style::{BackgroundImage, BackgroundLayer, ColorInterp, GradientDirection, GradientStop, HueMethod, InterpSpace, Length, RadialShape, RadialSize};

pub(super) fn layers(layers: &[BackgroundLayer]) -> String {
    if layers.is_empty() {
        return "none".into();
    }
    layers.iter().map(|layer| image(&layer.image)).collect::<Vec<_>>().join(", ")
}

fn degrees(radians: f32) -> String {
    format!("{}deg", (radians.to_degrees() * 100_000.0).round() / 100_000.0)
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
    if let Some(p) = &stop.position { parts.push(position_css(p)); }
    parts.join(" ")
}

/// The specified value of an image list (`background-image`) with its
/// gradients in canonical form (CSS Images 4 §3.1: the color
/// interpolation method follows the gradient's direction or shape, and
/// is omitted when it is the default for its stops). None when a
/// gradient is invalid.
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

const SPACES: [&str; 15] = ["srgb", "srgb-linear", "display-p3", "a98-rgb", "prophoto-rgb", "rec2020", "lab", "oklab", "xyz", "xyz-d50", "xyz-d65", "hsl", "hwb", "lch", "oklch"];

fn specified_gradient(c: &[Token]) -> Option<String> {
    use rabbithole_style::values::{components, ident, is_ident, split_commas};
    let Some(Token::Function(name)) = c.first() else { return None };
    let name = name.to_ascii_lowercase();
    if !matches!(c.last(), Some(Token::CloseParen)) {
        return None;
    }
    // (The painting parser validates the rest.)
    let ctx = rabbithole_style::values::LengthContext { font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 8.0, ex: 8.0, ic: 16.0, lh: 19.2 };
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
    let stops: Vec<String> = stops.iter().map(|s| s.iter().map(|p| tokens_to_css(p)).collect::<Vec<_>>().join(" ")).collect();
    let mut all = Vec::new();
    if !head.is_empty() {
        all.push(head);
    }
    all.extend(stops);
    Some(format!("{name}({})", all.join(", ")))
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
                [Token::Function(f), ..] if ty.is_none() && f.eq_ignore_ascii_case("type") => {
                    let [Token::Function(_), Token::String(t), Token::CloseParen] = p else { return None };
                    ty = Some(format!("type({})", tokens_to_css(&[Token::String(t.clone())])));
                }
                [Token::Dimension(v, u)] if res.is_none() && *v >= 0.0 && matches!(u.to_ascii_lowercase().as_str(), "x" | "dppx" | "dpi" | "dpcm") => res = Some(tokens_to_css(p)),
                // (A math function of resolution type, as already
                // simplified: `calc(<n>dppx)`.)
                [Token::Function(f), ..] if res.is_none() && f.eq_ignore_ascii_case("calc") => {
                    let ok = p.iter().any(|t| matches!(t, Token::Dimension(_, u) if matches!(u.to_ascii_lowercase().as_str(), "x" | "dppx" | "dpi" | "dpcm")));
                    if !ok {
                        return None;
                    }
                    res = Some(tokens_to_css(p));
                }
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
