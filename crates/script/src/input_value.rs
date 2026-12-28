//! The `<input>` element's value in the script bindings: the value of an
//! input (sanitized for its type), the type change steps and the color
//! state's sanitization (which needs the CSS color parser). The input
//! microsyntaxes live in [`rabbithole_dom::input_value`].

use crate::host::{with_doc, NodeRef};
pub(crate) use rabbithole_dom::input_value::{
    has_numeric_value, input_type_keyword, number_to_string, step, string_to_number, value_mode, StepError, ValueMode,
};

fn is_ascii_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r')
}

/// The value sanitization algorithm of `ty` (colors included).
pub(crate) fn sanitize(ty: &str, value: &str, attr: &dyn Fn(&str) -> Option<String>) -> String {
    if ty == "color" {
        return sanitize_color(value, attr);
    }
    rabbithole_dom::input_value::sanitize(ty, value, attr)
}

/// The value of an input in the value mode: its dirty value or its
/// `value` attribute, sanitized for its type.
pub(crate) fn current_value(n: NodeRef) -> String {
    with_doc(n.doc, |doc| {
        let ty = input_type_keyword(doc.attr(n.node, "type"));
        let raw = doc.control_value(n.node).unwrap_or("");
        let attr = |name: &str| doc.attr(n.node, name).map(str::to_string);
        sanitize(ty, raw, &attr)
    })
}

/// The `type` attribute of `n` changed from `old` to `new` (HTML "the
/// input element's type attribute changes state").
pub(crate) fn type_changed(n: NodeRef, old: Option<&str>, new: Option<&str>) {
    let (old_ty, new_ty) = (input_type_keyword(old), input_type_keyword(new));
    if old_ty == new_ty {
        return;
    }
    with_doc(n.doc, |doc| {
        if !doc.is_element(n.node, "input") {
            return;
        }
        let (old_mode, new_mode) = (value_mode(old_ty), value_mode(new_ty));
        let attr = |name: &str| doc.attr(n.node, name).map(str::to_string);
        let previous = sanitize(old_ty, doc.control_value(n.node).unwrap_or(""), &attr);
        let was_selectable = selectable(old_ty);
        if old_mode == ValueMode::Value && matches!(new_mode, ValueMode::Default | ValueMode::DefaultOn) {
            if !previous.is_empty() {
                doc.set_attr(n.node, "value", Some(&previous));
            }
            doc.set_control_value(n.node, None);
        } else if old_mode != ValueMode::Value && new_mode == ValueMode::Value {
            doc.set_control_value(n.node, None);
        } else if old_mode != ValueMode::Filename && new_mode == ValueMode::Filename {
            doc.set_control_value(n.node, None);
        } else if old_mode == ValueMode::Value && new_mode == ValueMode::Value && doc.control_value_is_dirty(n.node) {
            // Run the new type's value sanitization algorithm. (A value nobody
            // set stays that of the attribute, which may still change: what
            // reads it sanitizes it.)
            let attr = |name: &str| doc.attr(n.node, name).map(str::to_string);
            let sanitized = sanitize(new_ty, &previous, &attr);
            if sanitized != doc.control_value(n.node).unwrap_or("") {
                doc.set_control_value(n.node, Some(&sanitized));
            }
        }
        // Signal a type change: a control that starts supporting selection
        // gets its cursor at the start.
        if !was_selectable && selectable(new_ty) {
            doc.set_control_selection(n.node, 0, 0, rabbithole_dom::ControlDirection::None);
        }
    });
}

/// Types whose selection APIs apply.
fn selectable(ty: &str) -> bool {
    matches!(ty, "text" | "search" | "url" | "tel" | "password")
}

/// The color state's sanitization ("update a color value"): parse a CSS
/// color (black when invalid), drop its alpha without the `alpha`
/// attribute, and serialize it in the `colorspace` attribute's space:
/// limited sRGB (clipped, 8-bit components, `#rrggbb` without alpha) or
/// display-p3.
fn sanitize_color(value: &str, attr: &dyn Fn(&str) -> Option<String>) -> String {
    use rabbithole_style::color_model::{from_linear, Abs, Space, Spec};
    let v = value.trim_matches(is_ascii_ws);
    let black = Abs::from_gfx(rabbithole_gfx::Color::BLACK);
    let tokens = rabbithole_css::Tokenizer::tokenize(v);
    let parts = rabbithole_style::values::components(&tokens);
    let parsed = match parts.as_slice() {
        [c] => Spec::parse(c).and_then(|spec| spec.resolve(Some(&black))),
        _ => None,
    };
    let color = parsed.unwrap_or(black);
    let with_alpha = attr("alpha").is_some();
    // Alpha is kept with 8 bits of precision.
    let alpha = if with_alpha { (color.alpha_value().clamp(0.0, 1.0) * 255.0).round() / 255.0 } else { 1.0 };
    let num = |x: f64| {
        let s = format!("{:.6}", if x == 0.0 { 0.0 } else { x });
        let s = s.trim_end_matches('0').trim_end_matches('.');
        if s == "-0" { "0".to_string() } else { s.to_string() }
    };
    let alpha_part = if alpha < 1.0 { format!(" / {}", num(alpha)) } else { String::new() };
    let p3 = attr("colorspace").is_some_and(|c| c.eq_ignore_ascii_case("display-p3"));
    if p3 {
        let c = color.convert(Space::DisplayP3);
        let comp = |i: usize| if c.has(i) { c.c[i] } else { 0.0 };
        return format!("color(display-p3 {} {} {}{alpha_part})", num(comp(0)), num(comp(1)), num(comp(2)));
    }
    // Out-of-gamut colors are clipped to sRGB.
    let rgb = if color.legacy {
        let g = color.to_gfx();
        [g.r, g.g, g.b]
    } else {
        from_linear(Space::Srgb, color.linear()).map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8)
    };
    if !with_alpha {
        return format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
    }
    let c = |b: u8| num(b as f64 / 255.0);
    format!("color(srgb {} {} {}{alpha_part})", c(rgb[0]), c(rgb[1]), c(rgb[2]))
}

