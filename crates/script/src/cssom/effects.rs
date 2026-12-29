//! CSSOM computed values of numbers, filters and shadows.
use super::{color_css, px};
use rabbithole_style::{FilterOp, Shadow};

/// A computed `<number>`: at most six decimals, no trailing zeros.
pub(super) fn num(v: f32) -> String {
    rabbithole_style::color_calc::fmt_number(f64::from(v))
}

/// An angle in radians as computed degrees.
pub(super) fn degrees(rad: f32) -> String {
    let v = f64::from(rad).to_degrees();
    // (Radians round-trip with noise: keep about six significant digits.)
    let scale = if v == 0.0 || !v.is_finite() { 0 } else { (5 - v.abs().log10().floor() as i32).clamp(0, 6) };
    let f = 10f64.powi(scale);
    format!("{}deg", rabbithole_style::color_calc::fmt_number((v * f).round() / f))
}

/// `filter` / `backdrop-filter`: the functions in order, or `none`.
/// `current`, when given, is the element's `color`: a `drop-shadow()`
/// without a color follows it, inherited or not.
pub(super) fn filters(list: &[FilterOp], current: Option<rabbithole_gfx::Color>) -> String {
    if list.is_empty() {
        return "none".into();
    }
    list.iter().map(|f| match f {
        FilterOp::Blur(v) => format!("blur({})", px(*v)),
        FilterOp::Brightness(v) => format!("brightness({})", num(*v)),
        FilterOp::Contrast(v) => format!("contrast({})", num(*v)),
        FilterOp::Grayscale(v) => format!("grayscale({})", num(*v)),
        FilterOp::Sepia(v) => format!("sepia({})", num(*v)),
        FilterOp::Saturate(v) => format!("saturate({})", num(*v)),
        FilterOp::HueRotate(v) => format!("hue-rotate({})", degrees(*v)),
        FilterOp::Invert(v) => format!("invert({})", num(*v)),
        FilterOp::Opacity(v) => format!("opacity({})", num(*v)),
        FilterOp::DropShadow { x, y, blur, color, current: follows } => format!("drop-shadow({} {} {} {})", color_css(current.filter(|_| *follows).unwrap_or(*color)), px(*x), px(*y), px(*blur)),
        FilterOp::Url(id) if id.contains('#') => id.css(super::css_string),
        FilterOp::Url(id) => {
            let local = format!("#{}", &**id);
            match id.options() {
                Some(options) => options.modifiers.serialize("url", &local, super::css_string),
                None => format!("url({})", super::css_string(&local)),
            }
        }
    }).collect::<Vec<_>>().join(" ")
}

/// `box-shadow` (with spread and `inset`) / `text-shadow`.
pub(super) fn shadows(list: &[Shadow], spread: bool) -> String {
    if list.is_empty() {
        return "none".into();
    }
    list.iter().map(|s| {
        let mut out = format!("{} {} {} {}", color_css(s.color), px(s.x), px(s.y), px(s.blur));
        if spread {
            out.push(' ');
            out.push_str(&px(s.spread));
            if s.inset {
                out.push_str(" inset");
            }
        }
        out
    }).collect::<Vec<_>>().join(", ")
}
