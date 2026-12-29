//! Border radii, shadows, outline, transforms, filters and stacking hints.

use super::ApplyCtx;
use crate::computed::*;
use crate::values::{self, ColorValue, LengthContext};
use rabbithole_css::Token;
use rabbithole_gfx::Color;

fn color(c: &[Token], current: Color) -> Option<Color> {
    match values::parse_color_component(c)? {
        ColorValue::Color(col) => Some(col),
        ColorValue::CurrentColor => Some(current),
    }
}

/// A `<number> | <percentage>` math function, as a number (percentages
/// as fractions).
fn number_or_percentage(c: &[Token]) -> Option<f32> {
    use crate::color_calc::Ty;
    let node = crate::color_calc::parse_tree(c)?;
    let v = node.eval(&|_| None, &values::calc_relative_px)?;
    let v = if v.is_nan() { 0.0 } else { v };
    match node.ty_with(Ty::PERCENT)? {
        t if t == Ty::NUMBER => Some(v as f32),
        t if t == Ty::PERCENT => Some((v / 100.0) as f32),
        _ => None,
    }
}

/// A `<filter-value-list>`: filter functions and `url()` references
/// (the fragment of the URL names the `<filter>` element).
pub fn parse_filter_list(comps: &[&[Token]], current: Color, ctx: &LengthContext) -> Option<Vec<FilterOp>> {
    parse_filters(comps, current, ctx, None)
}

fn parse_filters(comps: &[&[Token]], current: Color, ctx: &LengthContext, source: Option<&str>) -> Option<Vec<FilterOp>> {
    let mut out = Vec::new();
    for c in comps {
        if let Some((url, modifiers)) = rabbithole_css::urls::parse_url(c) {
            // Fragment-only references name elements in this document.
            let url = url.trim();
            let id = match url.split_once('#') {
                Some(("", fragment)) => fragment,
                Some(_) => url,
                None => "",
            };
            let options = rabbithole_css::urls::UrlRequest::new(modifiers, source);
            out.push(FilterOp::Url(ImageUrl::new(id.to_owned(), options)));
            continue;
        }
        let f = super::fn_name(c)?;
        let args = super::fn_args(c);
        let a0: Option<&[Token]> = args.first().and_then(|a| a.first()).copied();
        let amount = |default: f32| -> Option<f32> {
            match a0 {
                None => Some(default),
                Some([Token::Number(n, _)]) if *n >= 0.0 => Some(*n as f32),
                Some([Token::Percentage(p)]) if *p >= 0.0 => Some(p / 100.0),
                // A calculation is clamped to the range (CSS Values 4 §10.12).
                Some(c @ [Token::Function(_), ..]) => number_or_percentage(c).map(|v| v.max(0.0)),
                _ => None,
            }
        };
        let op = match f.as_str() {
            "blur" => FilterOp::Blur(match a0 {
                None => 0.0,
                Some(t) => super::px(t, ctx).filter(|v| *v >= 0.0)?,
            }),
            "brightness" => FilterOp::Brightness(amount(1.0)?),
            "contrast" => FilterOp::Contrast(amount(1.0)?),
            "grayscale" => FilterOp::Grayscale(amount(1.0)?.min(1.0)),
            "sepia" => FilterOp::Sepia(amount(1.0)?.min(1.0)),
            "saturate" => FilterOp::Saturate(amount(1.0)?),
            "invert" => FilterOp::Invert(amount(1.0)?.min(1.0)),
            "opacity" => FilterOp::Opacity(amount(1.0)?.min(1.0)),
            "hue-rotate" => FilterOp::HueRotate(match a0 {
                None => 0.0,
                Some(t) => super::angle(t)?,
            }),
            "drop-shadow" => {
                let parts = args.first()?;
                let mut lens = Vec::new();
                let mut col = None;
                let mut uses_current = false;
                for p in parts {
                    if let Some(v) = super::px(p, ctx) {
                        lens.push(v);
                    } else if let Some(cc) = color(p, current) {
                        col = Some(cc);
                        uses_current = p.iter().any(|t| matches!(t, Token::Ident(i) if i.eq_ignore_ascii_case("currentcolor")));
                    } else {
                        return None;
                    }
                }
                if lens.len() < 2 || lens.len() > 3 {
                    return None;
                }
                FilterOp::DropShadow { x: lens[0], y: lens[1], blur: lens.get(2).copied().unwrap_or(0.0).max(0.0), color: col.unwrap_or(current), current: col.is_none() || uses_current }
            }
            _ => return None,
        };
        out.push(op);
    }
    (!out.is_empty()).then_some(out)
}

/// Absolutize external filter references while the declaration's stylesheet
/// base is still available. Keep fragment-only references in the document.
pub(crate) fn resolve_filter_urls(value: &[Token], ctx: &ApplyCtx) -> Option<Vec<Token>> {
    let mut resolved = Vec::new();
    let mut changed = false;
    for part in values::components(value) {
        if !resolved.is_empty() {
            resolved.push(Token::Whitespace);
        }
        let start = resolved.len();
        resolved.extend_from_slice(part);
        if let Some((url, _)) = rabbithole_css::urls::parse_url(part) {
            let url = url.trim();
            if !url.starts_with('#') && url.contains('#') && !url.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:")) {
                // Both the CSS box and an inline SVG element read this
                // declaration. Keep the modifiers in the SVG token stream.
                for token in &mut resolved[start..] {
                    if let Token::Url(u) | Token::String(u) = token {
                        *u = ctx.url(url);
                        changed = true;
                        break;
                    }
                }
            }
        }
    }
    changed.then_some(resolved)
}

/// Largest px radius, for the compatibility `border_radius` field.
pub(crate) fn max_px_radius(radii: &[(Length, Length); 4], font_size: f32) -> f32 {
    let mut m: f32 = 0.0;
    for (h, v) in radii {
        for l in [h, v] {
            let px = match l {
                Length::Px(v) => *v,
                Length::Percent(p) => p / 100.0 * font_size * 2.0,
                _ => 0.0,
            };
            m = m.max(px);
        }
    }
    m
}

/// A `<corner-shape-value>`; `superellipse(k)` of a keyword's `k` is that
/// keyword.
pub fn corner_shape(c: &[Token]) -> Option<CornerShape> {
    if let Some(k) = values::ident(c) {
        return Some(match k.as_str() {
            "round" => CornerShape::Round,
            "square" => CornerShape::Square,
            "bevel" => CornerShape::Bevel,
            "notch" => CornerShape::Notch,
            "scoop" => CornerShape::Scoop,
            "squircle" => CornerShape::Squircle,
            _ => return None,
        });
    }
    if super::fn_name(c)? != "superellipse" {
        return None;
    }
    let args = super::fn_args(c);
    let [arg] = args.as_slice() else { return None };
    let [a] = arg.as_slice() else { return None };
    let k = match values::ident(a).as_deref() {
        Some("infinity") => f32::INFINITY,
        Some("-infinity") => f32::NEG_INFINITY,
        _ => values::number(a)?,
    };
    if k.is_nan() {
        return None;
    }
    Some(CornerShape::from_parameter(k))
}

/// The border-radius shorthand and its physical and logical corners.
pub fn radius_property(name: &str) -> bool {
    matches!(name, "border-radius"
        | "border-top-left-radius" | "border-top-right-radius" | "border-bottom-left-radius" | "border-bottom-right-radius"
        | "border-start-start-radius" | "border-start-end-radius" | "border-end-start-radius" | "border-end-end-radius")
}

fn radius_len(c: &[Token], ctx: &LengthContext) -> Option<Length> {
    crate::cascade::nonnegative_box_length(c, ctx, false)
}

/// Parse a comma separated shadow list. `allow_spread_inset` for box-shadow.
fn parse_shadows(comps: &[&[Token]], current: Color, ctx: &LengthContext, allow_spread_inset: bool) -> Option<Vec<Shadow>> {
    if comps.len() == 1 && values::is_ident(comps[0], "none") {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for item in values::split_commas(comps) {
        let mut lens = Vec::new();
        let mut col = None;
        let mut inset = false;
        let mut wide = false;
        // CSS Backgrounds 3 §7.2: `<color>? && [<length>{2} <length [0,∞]>? <length>?] && inset?`.
        // Each of the three parts appears once and the lengths are adjacent.
        let mut prev_len = false;
        let mut lens_done = false;
        let mut blur_negative = false;
        for c in item {
            let is_inset = values::is_ident(c, "inset");
            let parsed_color = if is_inset { None } else { color(c, current) };
            if !is_inset && parsed_color.is_none() {
                if lens_done || matches!(c, [Token::Number(n, _)] if *n != 0.0) {
                    return None;
                }
                let Some(v) = super::px(c, ctx) else { return None };
                if lens.len() == 2 && matches!(c, [Token::Dimension(d, _)] if *d < 0.0) {
                    blur_negative = true;
                }
                lens.push(v);
                prev_len = true;
                continue;
            }
            if prev_len {
                lens_done = true;
                prev_len = false;
            }
            if is_inset {
                if !allow_spread_inset || inset {
                    return None;
                }
                inset = true;
            } else if let Some(cc) = parsed_color {
                if col.is_some() {
                    return None;
                }
                col = Some(cc);
                wide = crate::ComputedColor::parse(c).is_some_and(|w| !w.0.legacy);
            }
        }
        let max = if allow_spread_inset { 4 } else { 3 };
        if lens.len() < 2 || lens.len() > max || blur_negative {
            return None;
        }
        out.push(Shadow {
            x: lens[0],
            y: lens[1],
            blur: lens.get(2).copied().unwrap_or(0.0).max(0.0),
            spread: lens.get(3).copied().unwrap_or(0.0),
            color: col.unwrap_or(current),
            inset,
            wide,
        });
    }
    Some(out)
}

/// Whether `comps` is a whole `box-shadow` / `text-shadow` value.
pub fn shadow_valid(name: &str, comps: &[&[Token]]) -> bool {
    let ctx = LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 0.5, ex: 0.5, ic: 1.0, lh: 19.2 };
    parse_shadows(comps, Color::BLACK, &ctx, name == "box-shadow").is_some()
}

/// A `<number>` or `<percentage>` (as a fraction), for scales.
fn num_or_pct(c: &[Token]) -> Option<f32> {
    match c {
        [Token::Percentage(p)] => Some(p / 100.0),
        [Token::Function(_), ..] => values::number(c).or_else(|| number_or_percentage(c)),
        _ => values::number(c),
    }.map(|v| v.clamp(f32::MIN, f32::MAX))
}

pub fn parse_transform(comps: &[&[Token]], ctx: &LengthContext, webkit: bool) -> Option<Vec<TransformOp>> {
    if comps.len() == 1 && values::is_ident(comps[0], "none") {
        return Some(Vec::new());
    }
    let mut ops = Vec::new();
    for c in comps {
        let name = super::fn_name(c)?;
        let args = super::fn_args(c);
        let arg = |i: usize| -> Option<&[Token]> { args.get(i).and_then(|a| if a.len() == 1 { a.first().copied() } else { None }) };
        let num = |i: usize| -> Option<f32> { arg(i).and_then(values::number) };
        let scl = |i: usize| -> Option<f32> { arg(i).and_then(num_or_pct) };
        let len = |i: usize| -> Option<Length> {
            let a = arg(i)?;
            if let Some(n) = values::number(a) {
                // Only a unitless zero is a length.
                return (n == 0.0).then_some(Length::Px(0.0));
            }
            super::len_no_auto(a, ctx)
        };
        // A length without percentages (z components).
        let zlen = |i: usize| -> Option<f32> {
            match len(i)? {
                Length::Px(v) => Some(v),
                _ => None,
            }
        };
        let ang = |i: usize| -> Option<f32> {
            let a = arg(i)?;
            // A unitless zero is an angle.
            if values::number(a) == Some(0.0) {
                return Some(0.0);
            }
            super::angle(a)
        };
        let n = args.len();
        let op = match (name.as_str(), n) {
            ("translate", 1) => TransformOp::Translate(len(0)?, Length::ZERO),
            ("translate", 2) => TransformOp::Translate(len(0)?, len(1)?),
            ("translatex", 1) => TransformOp::Translate(len(0)?, Length::ZERO),
            ("translatey", 1) => TransformOp::Translate(Length::ZERO, len(0)?),
            ("translatez", 1) => TransformOp::Translate3d(Length::ZERO, Length::ZERO, zlen(0)?),
            ("translate3d", 3) => TransformOp::Translate3d(len(0)?, len(1)?, zlen(2)?),
            ("scale", 1) => {
                let x = scl(0)?;
                TransformOp::Scale(x, x)
            }
            ("scale", 2) => TransformOp::Scale(scl(0)?, scl(1)?),
            ("scalex", 1) => TransformOp::Scale(scl(0)?, 1.0),
            ("scaley", 1) => TransformOp::Scale(1.0, scl(0)?),
            ("scalez", 1) => TransformOp::Scale3d(1.0, 1.0, scl(0)?),
            ("scale3d", 3) => TransformOp::Scale3d(scl(0)?, scl(1)?, scl(2)?),
            ("rotate", 1) => TransformOp::Rotate(ang(0)?),
            ("rotatez", 1) => TransformOp::Rotate3d(0.0, 0.0, 1.0, ang(0)?),
            ("rotatex", 1) => TransformOp::Rotate3d(1.0, 0.0, 0.0, ang(0)?),
            ("rotatey", 1) => TransformOp::Rotate3d(0.0, 1.0, 0.0, ang(0)?),
            ("rotate3d", 4) => {
                let (x, y, z, a) = (num(0)?, num(1)?, num(2)?, ang(3)?);
                // About the z axis: a 2D rotation.
                if x == 0.0 && y == 0.0 && z != 0.0 {
                    TransformOp::Rotate(if z < 0.0 { -a } else { a })
                } else {
                    TransformOp::Rotate3d(x, y, z, a)
                }
            }
            ("perspective", 1) => {
                let a = arg(0)?;
                if values::is_ident(a, "none") {
                    TransformOp::Perspective(None)
                } else {
                    // (`-webkit-perspective(<number>)`: unitless px, Compatibility §3.)
                    let d = match zlen(0) {
                        Some(d) => d,
                        None if webkit => match a {
                            [Token::Number(n, _)] => *n as f32,
                            _ => return None,
                        },
                        None => return None,
                    };
                    if d < 0.0 {
                        return None;
                    }
                    TransformOp::Perspective(Some(d))
                }
            }
            ("skew", 1) => TransformOp::Skew(ang(0)?, 0.0),
            ("skew", 2) => TransformOp::Skew(ang(0)?, ang(1)?),
            ("skewx", 1) => TransformOp::SkewX(ang(0)?),
            ("skewy", 1) => TransformOp::SkewY(ang(0)?),
            ("matrix", 6) => {
                let mut m = [0.0; 6];
                for (i, v) in m.iter_mut().enumerate() {
                    *v = num(i)?;
                }
                // (The translation is in px: zoomed.)
                m[4] *= ctx.zoom;
                m[5] *= ctx.zoom;
                TransformOp::Matrix(m)
            }
            ("matrix3d", 16) => {
                let mut m = [0.0; 16];
                for (i, v) in m.iter_mut().enumerate() {
                    *v = num(i)?;
                }
                for t in &mut m[12..15] {
                    *t *= ctx.zoom;
                }
                TransformOp::Matrix3d(Box::new(m))
            }
            _ => return None,
        };
        ops.push(op);
    }
    Some(ops)
}

/// The `translate` property: `none | <length-percentage> [<length-percentage> <length>?]?`.
fn parse_translate_prop(comps: &[&[Token]], ctx: &LengthContext) -> Option<Option<TransformOp>> {
    if comps.len() == 1 && values::is_ident(comps[0], "none") {
        return Some(None);
    }
    let len = |c: &[Token]| -> Option<Length> {
        if values::number(c) == Some(0.0) {
            return Some(Length::Px(0.0));
        }
        super::len_no_auto(c, ctx)
    };
    let (x, y, z) = match comps {
        [x] => (len(x)?, Length::ZERO, 0.0),
        [x, y] => (len(x)?, len(y)?, 0.0),
        [x, y, z] => match len(z)? {
            Length::Px(z) => (len(x)?, len(y)?, z),
            _ => return None,
        },
        _ => return None,
    };
    Some(Some(TransformOp::Translate3d(x, y, z)))
}

/// The `rotate` property: `none | <angle> | [x | y | z | <number>{3}] && <angle>`.
fn parse_rotate_prop(comps: &[&[Token]]) -> Option<Option<TransformOp>> {
    if comps.len() == 1 && values::is_ident(comps[0], "none") {
        return Some(None);
    }
    let mut kinds = String::new();
    let mut angle = 0.0;
    let mut axis = (0.0, 0.0, 1.0);
    let mut nums = Vec::new();
    for c in comps {
        if let Some(k) = values::ident(c) {
            axis = match k.as_str() {
                "x" => (1.0, 0.0, 0.0),
                "y" => (0.0, 1.0, 0.0),
                "z" => (0.0, 0.0, 1.0),
                _ => return None,
            };
            kinds.push('I');
        } else if let Some(n) = values::number(c) {
            nums.push(n);
            kinds.push('N');
        } else {
            angle = super::angle(c)?;
            kinds.push('A');
        }
    }
    match kinds.as_str() {
        "A" | "IA" | "AI" => {}
        "NNNA" | "ANNN" => axis = (nums[0], nums[1], nums[2]),
        _ => return None,
    }
    Some(Some(TransformOp::Rotate3d(axis.0, axis.1, axis.2, angle)))
}

/// The `scale` property: `none | [<number> | <percentage>]{1,3}`.
fn parse_scale_prop(comps: &[&[Token]]) -> Option<Option<TransformOp>> {
    if comps.len() == 1 && values::is_ident(comps[0], "none") {
        return Some(None);
    }
    let v: Option<Vec<f32>> = comps.iter().map(|c| num_or_pct(c)).collect();
    let v = v?;
    let (x, y, z) = match v.as_slice() {
        [x] => (*x, *x, 1.0),
        [x, y] => (*x, *y, 1.0),
        [x, y, z] => (*x, *y, *z),
        _ => return None,
    };
    Some(Some(TransformOp::Scale3d(x, y, z)))
}

/// SVG geometry properties take a CSS length-percentage. SVG's extra
/// unitless syntax applies to attributes only. A negative literal radius
/// is invalid, while a calculation clamps once the base is known.
pub(crate) fn svg_geometry_length(name: &str, comps: &[&[Token]], ctx: &LengthContext) -> Option<Length> {
    let [c] = comps else { return None };
    if matches!(name, "rx" | "ry") && values::is_ident(c, "auto") { return Some(Length::Auto); }
    let radius = matches!(name, "r" | "rx" | "ry");
    if radius && values::negative_literal(c) { return None; }
    // Zero as a literal is a length. A numeric function has its own type.
    if let Some(Token::Function(f)) = c.first() {
        if f.eq_ignore_ascii_case("calc-size") || values::number(c).is_some() { return None; }
    }
    Some(match super::len_no_auto(c, ctx)? {
        Length::Px(v) if radius => Length::Px(v.max(0.0)),
        Length::Percent(v) if radius => Length::Percent(v.max(0.0)),
        l => l,
    })
}

pub fn apply(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, ctx: &ApplyCtx) -> bool {
    let original = name;
    let name = match name {
        "-webkit-border-radius" | "-moz-border-radius" => "border-radius",
        "-webkit-border-top-left-radius" | "-moz-border-radius-topleft" => "border-top-left-radius",
        "-webkit-border-top-right-radius" | "-moz-border-radius-topright" => "border-top-right-radius",
        "-webkit-border-bottom-right-radius" | "-moz-border-radius-bottomright" => "border-bottom-right-radius",
        "-webkit-border-bottom-left-radius" | "-moz-border-radius-bottomleft" => "border-bottom-left-radius",
        "-webkit-box-shadow" | "-moz-box-shadow" => "box-shadow",
        "-webkit-transform" | "-moz-transform" | "-ms-transform" | "-o-transform" => "transform",
        "-webkit-transform-origin" | "-moz-transform-origin" | "-ms-transform-origin" => "transform-origin",
        "-webkit-filter" => "filter",
        "-webkit-perspective" => "perspective",
        "-webkit-perspective-origin" => "perspective-origin",
        "-webkit-transform-style" => "transform-style",
        "-webkit-backface-visibility" => "backface-visibility",
        "-webkit-backdrop-filter" => "backdrop-filter",
        "-moz-outline" => "outline",
        n => n,
    };
    let current = style.color;
    let c0 = comps[0];
    let webkit = matches!(original, "-webkit-transform" | "-webkit-perspective");
    match name {
        "border-radius" => {
            // horizontal [/ vertical]
            let slash = comps.iter().position(|c| matches!(c, [Token::Delim('/')]));
            let (h, v) = match slash {
                Some(i) => (&comps[..i], &comps[i + 1..]),
                None => (comps, comps),
            };
            let hv: Option<Vec<Length>> = h.iter().map(|c| radius_len(c, ctx)).collect();
            let vv: Option<Vec<Length>> = v.iter().map(|c| radius_len(c, ctx)).collect();
            let (Some(hv), Some(vv)) = (hv, vv) else { return true };
            let (Some(h4), Some(v4)) = (super::four_corners(&hv), super::four_corners(&vv)) else { return true };
            for i in 0..4 {
                style.border_radii[i] = (h4[i], v4[i]);
            }
            style.border_radius = max_px_radius(&style.border_radii, ctx.font_size);
        }
        "border-top-left-radius" | "border-top-right-radius" | "border-bottom-right-radius" | "border-bottom-left-radius" => {
            let vals: Option<Vec<Length>> = comps.iter().map(|c| radius_len(c, ctx)).collect();
            let Some(vals) = vals else { return true };
            let (h, v) = match vals.len() {
                1 => (vals[0], vals[0]),
                2 => (vals[0], vals[1]),
                _ => return true,
            };
            let idx = match name {
                "border-top-left-radius" => 0,
                "border-top-right-radius" => 1,
                "border-bottom-right-radius" => 2,
                _ => 3,
            };
            style.border_radii[idx] = (h, v);
            style.border_radius = max_px_radius(&style.border_radii, ctx.font_size);
        }
        "box-shadow" => {
            if let Some(s) = parse_shadows(comps, current, ctx, true) {
                style.box_shadow = s;
            }
        }
        "text-shadow" => {
            if let Some(s) = parse_shadows(comps, current, ctx, false) {
                style.text_shadow = s;
            }
        }
        "outline" => {
            let mut width = None;
            let mut ostyle = None;
            let mut auto = false;
            let mut col: Option<Option<Color>> = None;
            for c in comps {
                if let Some(kw) = values::ident(c) {
                    match kw.as_str() {
                        "none" | "hidden" => ostyle = Some(BorderStyle::None),
                        "auto" => {
                            ostyle = Some(BorderStyle::Solid);
                            auto = true;
                        }
                        "solid" | "inset" | "outset" => ostyle = Some(BorderStyle::Solid),
                        "groove" => ostyle = Some(BorderStyle::Groove),
                        "ridge" => ostyle = Some(BorderStyle::Ridge),
                        "dashed" => ostyle = Some(BorderStyle::Dashed),
                        "dotted" => ostyle = Some(BorderStyle::Dotted),
                        "double" => ostyle = Some(BorderStyle::Double),
                        "invert" => col = Some(None),
                        "thin" => width = Some(1.0 * ctx.zoom),
                        "medium" => width = Some(3.0 * ctx.zoom),
                        "thick" => width = Some(5.0 * ctx.zoom),
                        _ => {
                            if let Some(cc) = color(c, current) {
                                col = Some(Some(cc));
                            } else {
                                return true;
                            }
                        }
                    }
                } else if let Some(w) = super::px(c, ctx) {
                    width = Some(w);
                } else if let Some(cc) = color(c, current) {
                    col = Some(Some(cc));
                } else {
                    return true;
                }
            }
            style.outline_style = ostyle.unwrap_or(BorderStyle::None);
            style.outline_auto = auto;
            // The width is kept with `none` (it inherits as specified;
            // painting checks the style).
            style.outline_width = snap_outline_width(width.unwrap_or(3.0));
            style.outline_color = col.unwrap_or(None);
        }
        "outline-width" => {
            let w = match values::ident(c0).as_deref() {
                Some("thin") => Some(1.0 * ctx.zoom),
                Some("medium") => Some(3.0 * ctx.zoom),
                Some("thick") => Some(5.0 * ctx.zoom),
                Some(_) => None,
                None if values::negative_literal(c0) => None,
                // (A calculation is clamped to the range instead.)
                None => super::px(c0, ctx).map(|w| w.max(0.0)),
            };
            if let Some(w) = w {
                style.outline_width = snap_outline_width(w);
            }
        }
        "outline-style" => {
            if let Some(kw) = values::ident(c0) {
                style.outline_auto = kw == "auto";
                style.outline_style = match kw.as_str() {
                    "none" | "hidden" => BorderStyle::None,
                    "auto" | "solid" | "inset" | "outset" => BorderStyle::Solid,
                    "groove" => BorderStyle::Groove,
                    "ridge" => BorderStyle::Ridge,
                    "dashed" => BorderStyle::Dashed,
                    "dotted" => BorderStyle::Dotted,
                    "double" => BorderStyle::Double,
                    _ => return true,
                };
            }
        }
        "outline-color" => {
            if values::is_ident(c0, "invert") || values::is_ident(c0, "auto") {
                style.outline_color = None;
            } else if let Some(cc) = color(c0, current) {
                style.outline_color = Some(cc);
            }
        }
        "cx" | "cy" | "r" | "rx" | "ry" | "x" | "y" => {
            if let Some(v) = svg_geometry_length(name, comps, ctx) {
                style.svg_geometry.get_or_insert_with(Default::default).set(name, v);
            }
        }
        "outline-offset" => {
            if values::is_ident(c0, "inset") {
                style.outline_offset = 0.0;
                style.outline_offset_inset = true;
            } else if let Some(v) = super::px(c0, ctx) {
                style.outline_offset = snap_outline_offset(v);
                style.outline_offset_inset = false;
            }
        }
        "transform" => {
            if let Some(ops) = parse_transform(comps, ctx, webkit) {
                style.transform = ops;
                style.transform_specified = true;
            }
        }
        "transform-origin" => {
            // An optional trailing z length.
            let (xy, z) = match comps {
                [_, _, z] => match super::px(z, ctx) {
                    Some(z) => (&comps[..2], z),
                    None => return true,
                },
                _ => (comps, 0.0),
            };
            if let Some(p) = parse_origin(xy, ctx) {
                style.transform_origin = p;
                let t = style.transform3d_mut();
                t.origin_z = z;
                t.origin_specified = true;
            }
        }
        "perspective-origin" => {
            if let Some(p) = parse_origin(comps, ctx) {
                style.transform3d_mut().perspective_origin = p;
            }
        }
        "perspective" => {
            if values::is_ident(c0, "none") && comps.len() == 1 {
                if style.transform3d.is_some() {
                    style.transform3d_mut().perspective = None;
                }
            } else if let (Some(d), 1) = (super::px(c0, ctx).or_else(|| match c0 {
                // (`-webkit-perspective: <number>` is in px.)
                [Token::Number(n, _)] if webkit => Some(*n as f32),
                _ => None,
            }), comps.len()) {
                // (A calculation is clamped to the range instead.)
                if !values::negative_literal(c0) {
                    style.transform3d_mut().perspective = Some(d.max(0.0));
                }
            }
        }
        "transform-style" => match values::ident(c0).as_deref() {
            Some("preserve-3d") => style.transform3d_mut().preserve_3d = true,
            Some("flat") if style.transform3d.is_some() => style.transform3d_mut().preserve_3d = false,
            _ => {}
        },
        "backface-visibility" => match values::ident(c0).as_deref() {
            Some("hidden") => style.transform3d_mut().backface_hidden = true,
            Some("visible") if style.transform3d.is_some() => style.transform3d_mut().backface_hidden = false,
            _ => {}
        },
        "translate" => {
            if let Some(v) = parse_translate_prop(comps, ctx) {
                if v.is_some() || style.transform3d.is_some() {
                    style.transform3d_mut().translate = v;
                }
            }
        }
        "rotate" => {
            if let Some(v) = parse_rotate_prop(comps) {
                if v.is_some() || style.transform3d.is_some() {
                    style.transform3d_mut().rotate = v;
                }
            }
        }
        "scale" => {
            if let Some(v) = parse_scale_prop(comps) {
                if v.is_some() || style.transform3d.is_some() {
                    style.transform3d_mut().scale = v;
                }
            }
        }
        "filter" => {
            if values::is_ident(c0, "none") && comps.len() == 1 {
                style.filters.clear();
                return true;
            }
            let source = ctx.base.filter(|base| *base != ctx.document_base);
            let Some(ops) = parse_filters(comps, current, ctx, source) else { return true };
            // Even opacity(1) establishes a containing block. Keep
            // filters independent of the opacity property's cascade.
            style.filters = ops;
            style.creates_stacking_context = true;
        }
        "backdrop-filter" => {
            if values::is_ident(c0, "none") && comps.len() == 1 {
                style.backdrop_filters.clear();
                return true;
            }
            let source = ctx.base.filter(|base| *base != ctx.document_base);
            let Some(ops) = parse_filters(comps, current, ctx, source) else { return true };
            style.backdrop_filters = ops;
            style.creates_stacking_context = true;
        }
        "isolation" => {
            if values::is_ident(c0, "isolate") {
                style.creates_stacking_context = true;
                style.isolate = true;
            } else if values::is_ident(c0, "auto") {
                style.isolate = false;
            }
        }
        "contain" | "will-change" | "mix-blend-mode" => {
            let kws: Vec<String> = comps.iter().filter_map(|c| values::ident(c)).collect();
            if name == "contain" && contain_keywords(&kws).is_none() {
                return true;
            }
            if name == "contain" && kws.iter().any(|k| matches!(k.as_str(), "paint" | "layout" | "strict" | "content")) {
                style.creates_stacking_context = true;
            }
            if name == "contain" {
                style.cv_contain = 0;
                let has = |k: &str| kws.iter().any(|x| x == k);
                style.contain_paint = has("paint") || has("strict") || has("content");
                style.contain_layout = has("layout") || has("strict") || has("content");
                style.contain_size = has("size") || has("strict");
                style.contain_inline_size = has("inline-size");
                style.contain_style = has("style") || has("strict") || has("content");
            }
            if name == "will-change" && kws.iter().any(|k| matches!(k.as_str(), "transform" | "opacity")) {
                style.creates_stacking_context = true;
            }
            if name == "will-change" {
                // (The names as written, for getComputedStyle.)
                let raw: Option<Vec<&str>> = comps.iter().filter(|c| !matches!(c, [Token::Comma])).map(|c| match c {
                    [Token::Ident(i)] => Some(i.as_str()),
                    _ => None,
                }).collect();
                match raw {
                    Some(r) if r.len() == 1 && r[0].eq_ignore_ascii_case("auto") => {
                        if style.rare.as_ref().is_some_and(|r| r.will_change().is_some()) {
                            style.rare_mut().set_own(|o| o.will_change = None);
                        }
                    }
                    Some(r) if !r.is_empty() => style.rare_mut().set_own(|o| o.will_change = Some(std::rc::Rc::from(r.join(", ")))),
                    _ => {}
                }
            }
            if name == "mix-blend-mode" {
                if let [k] = kws.as_slice() {
                    if let Some(m) = rabbithole_gfx::blend_mode_index(k) {
                        style.mix_blend_mode = m;
                        style.creates_stacking_context = m != 0;
                    }
                }
            }
        }
        "clip-path" | "-webkit-clip-path" => super::clip_path::apply(comps, style, ctx),
        "border-shape" => {
            if let Some(v) = super::clip_path::parse_border_shape(comps, ctx) {
                style.border_shape = v.map(std::sync::Arc::new);
            }
        }
        "corner-shape" => {
            let kws: Option<Vec<CornerShape>> = comps.iter().map(|c| corner_shape(c)).collect();
            if let Some(v) = kws.as_deref().and_then(super::four_corners) {
                style.corner_shape = v;
            }
        }
        "corner-top-left-shape" | "corner-top-right-shape" | "corner-bottom-right-shape" | "corner-bottom-left-shape" => {
            if let ([c], Some(i)) = (comps, ["corner-top-left-shape", "corner-top-right-shape", "corner-bottom-right-shape", "corner-bottom-left-shape"].iter().position(|n| *n == name)) {
                if let Some(k) = corner_shape(c) {
                    style.corner_shape[i] = k;
                }
            }
        }
        "clip" => {
            if let Some(v) = super::clip_path::parse_clip_rect(comps, ctx) {
                style.clip_rect = v;
            }
        }
        "transform-box" => {
            let b = match values::ident(c0).as_deref() {
                Some("content-box") => TransformBox::ContentBox,
                Some("border-box") => TransformBox::BorderBox,
                Some("fill-box") => TransformBox::FillBox,
                Some("stroke-box") => TransformBox::StrokeBox,
                Some("view-box") => TransformBox::ViewBox,
                _ => return true,
            };
            if b != TransformBox::ViewBox || style.transform3d.is_some() {
                style.transform3d_mut().transform_box = b;
            }
        }
        "shape-outside" => {
            // `<image>`: a url or a gradient.
            if let [c] = comps {
                if !values::is_ident(c, "none") {
                    if let Some(image) = super::background::parse_image(c, style.color, ctx) {
                        style.shape_outside_position_explicit = false;
                        style.shape_outside = Some(std::sync::Arc::new(ClipPath::Image(image)));
                        return true;
                    }
                }
            }
            if let Some(value) = super::clip_path::parse_shape_value(comps, ctx, ShapeBox::Margin) {
                let valid_box = |which: &ShapeBox| matches!(which, ShapeBox::Margin | ShapeBox::Border | ShapeBox::Padding | ShapeBox::Content);
                if match &value {
                    None => true,
                    Some(ClipPath::Shape(_, which) | ClipPath::Box(which)) => valid_box(which),
                    Some(ClipPath::Url(_) | ClipPath::Image(_)) => false,
                } {
                    style.shape_outside_position_explicit = comps.iter().any(|component| component.iter().any(|t| matches!(t, Token::Ident(name) if name.eq_ignore_ascii_case("at"))));
                    style.shape_outside = value.map(std::sync::Arc::new);
                }
            }
        }
        "shape-margin" => {
            if let [value] = comps {
                if let Some(length) = super::len_no_auto(value, ctx) {
                    // (A calculation is clamped to the range instead.)
                    if !values::negative_literal(value) {
                        style.shape_margin = match length {
                            Length::Px(v) if v < 0.0 => Length::ZERO,
                            Length::Percent(v) if v < 0.0 => Length::Percent(0.0),
                            l => l,
                        };
                    }
                }
            }
        }
        "box-reflect" | "-webkit-box-reflect" => {}
        _ => return false,
    }
    true
}

/// A `transform-origin` / `perspective-origin` position (one or two
/// components; keywords in either order).
fn parse_origin(comps: &[&[Token]], ctx: &LengthContext) -> Option<(Length, Length)> {
    super::parse_position(comps, ctx)
}

/// The two-corner `corner-*-shape` shorthands and the flow-relative
/// corners (rare: reached after the other handlers declined).
pub fn apply_corners(name: &str, comps: &[&[Token]], style: &mut ComputedStyle) -> bool {
    if !name.starts_with("corner-") || !name.ends_with("-shape") || name == "corner-shape" {
        return false;
    }
    let Some(idx) = corner_indices(name, style) else { return false };
    let kws: Option<Vec<CornerShape>> = comps.iter().map(|c| corner_shape(c)).collect();
    match (idx.as_slice(), kws.as_deref()) {
        ([i], Some([k])) => style.corner_shape[*i] = *k,
        ([i, j], Some([k])) => { style.corner_shape[*i] = *k; style.corner_shape[*j] = *k; }
        ([i, j], Some([k, l])) => { style.corner_shape[*i] = *k; style.corner_shape[*j] = *l; }
        _ => {}
    }
    true
}

/// The physical corners (0 top-left, 1 top-right, 2 bottom-right,
/// 3 bottom-left) a `corner-*-shape` property other than `corner-shape`
/// sets, in order.
pub fn corner_indices(name: &str, style: &ComputedStyle) -> Option<Vec<usize>> {
    let group = super::corners::shorthand(name.strip_suffix("-shape")?)?;
    group.shapes.then(|| group.indices(style).collect())
}

/// The computed `outline-width`: a width under 1px that is not zero rounds
/// up to 1px, others round down (CSS Basic UI 4 §5.2).
fn snap_outline_width(w: f32) -> f32 {
    if w > 0.0 && w < 1.0 { 1.0 } else { w.floor() }
}

/// The computed `outline-offset` snaps its magnitude like `outline-width`
/// and keeps its sign.
fn snap_outline_offset(v: f32) -> f32 {
    v.signum() * snap_outline_width(v.abs())
}

/// `contain`: `none | strict | content | [ [ size | inline-size ] || layout || style || paint ]`
/// as its keywords in canonical order; `None` when invalid.
pub fn contain_keywords(kws: &[String]) -> Option<Vec<&'static str>> {
    const ORDER: [&str; 5] = ["size", "inline-size", "layout", "style", "paint"];
    if kws.is_empty() {
        return None;
    }
    if let [k] = kws {
        match k.as_str() {
            "none" => return Some(vec!["none"]),
            "strict" => return Some(vec!["strict"]),
            "content" => return Some(vec!["content"]),
            _ => {}
        }
    }
    let mut seen = [false; 5];
    for k in kws {
        let i = ORDER.iter().position(|o| *o == k.as_str())?;
        if seen[i] {
            return None;
        }
        seen[i] = true;
    }
    if seen[0] && seen[1] {
        return None;
    }
    Some(ORDER.iter().zip(seen).filter(|(_, s)| *s).map(|(o, _)| *o).collect())
}

/// The canonical text of a `contain` value (`None` when invalid).
pub fn contain_specified(tokens: &[Token]) -> Option<String> {
    let comps = values::components(tokens);
    let kws: Vec<String> = comps.iter().map(|c| values::ident(c)).collect::<Option<_>>()?;
    contain_keywords(&kws).map(|k| k.join(" "))
}
