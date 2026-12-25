//! CSSOM serialization of the outline properties (CSS Basic UI 4 §5).
use super::textdecor::{deferred, length_percentage};
use super::{css_wide, specified_color};
use rabbithole_css::Token;
use rabbithole_style::values::{components, ident};

fn length(name: &str, c: &[Token]) -> Option<String> {
    if matches!(c, [Token::Percentage(_)]) {
        return None;
    }
    length_percentage(name, c)
}

fn width(c: &[Token]) -> Option<String> {
    if let Some(k) = ident(c).map(|k| k.to_ascii_lowercase()) {
        return matches!(k.as_str(), "thin" | "medium" | "thick").then_some(k);
    }
    if matches!(c, [Token::Dimension(v, _)] if *v < 0.0) {
        return None;
    }
    length("outline-width", c)
}

/// Parse with the same grammar as the cascade, without resolving the
/// units in the specified value or filling in omitted components yet.
pub(super) fn text_stroke(tokens: &[Token]) -> Option<(Option<String>, Option<String>)> {
    let parts = rabbithole_style::props::text::text_stroke_parts(
        "-webkit-text-stroke", &components(tokens), &rabbithole_style::values::calc_context())?;
    let width = match parts.width { Some((tokens, _)) => Some(width(tokens)?), None => None };
    let color = match parts.color { Some((tokens, _)) => Some(specified_color("-webkit-text-stroke-color", tokens)?), None => None };
    Some((width, color))
}

fn style(c: &[Token]) -> Option<String> {
    let k = ident(c)?.to_ascii_lowercase();
    matches!(k.as_str(), "auto" | "none" | "dotted" | "dashed" | "solid" | "double" | "groove" | "ridge" | "inset" | "outset").then_some(k)
}

/// The specified value of an outline property: `None` when `name` is not
/// one, `Some(None)` when `tokens` are invalid, else its serialization.
pub(super) fn specified(name: &str, tokens: &[Token]) -> Option<Option<String>> {
    if !matches!(name, "-webkit-text-stroke" | "-webkit-text-stroke-width" | "outline" | "outline-width" | "outline-style" | "outline-offset" | "resize" | "box-sizing" | "user-select" | "field-sizing" | "cursor" | "shape-margin") || deferred(tokens) {
        return None;
    }
    // (A cursor image is a file: `image-set()` takes no gradient there.)
    if name == "cursor" && tokens.iter().any(|t| matches!(t, Token::Function(f) if f.to_ascii_lowercase().ends_with("gradient"))) {
        return Some(None);
    }
    // (Cursor images go through the generic path.)
    if name == "cursor" && tokens.iter().any(|t| matches!(t, Token::Function(_) | Token::Url(_))) {
        return None;
    }
    let parts = components(tokens);
    if let [c] = parts.as_slice() {
        if let Some(k) = ident(c).filter(|k| css_wide(&k.to_ascii_lowercase())) {
            return Some(Some(k.to_ascii_lowercase()));
        }
    }
    Some(match (name, parts.as_slice()) {
        ("-webkit-text-stroke", _) => text_stroke(tokens).map(|(w, c)| w.into_iter().chain(c).collect::<Vec<_>>().join(" ")),
        ("-webkit-text-stroke-width", [c]) => text_stroke(c).and_then(|(w, _)| w),
        ("outline-width", [c]) => width(c),
        ("outline-style", [c]) => style(c).filter(|k| k != "hidden"),
        ("outline-offset", [c]) => match ident(c).map(|k| k.to_ascii_lowercase()).as_deref() {
            Some("inset") => Some("inset".into()),
            Some(_) => None,
            None => length("outline-offset", c),
        },
        ("outline", parts) => shorthand(parts),
        ("shape-margin", [c]) if !matches!(c, [Token::Dimension(v, _) | Token::Percentage(v)] if *v < 0.0) => length_percentage("shape-margin", c),
        ("resize", [c]) => keyword(c, &["none", "both", "horizontal", "vertical", "block", "inline"]),
        ("box-sizing", [c]) => keyword(c, &["content-box", "border-box"]),
        ("user-select", [c]) => keyword(c, &["auto", "text", "none", "all", "contain"]),
        ("field-sizing", [c]) => keyword(c, &["fixed", "content"]),
        ("cursor", parts) => cursor(parts),
        _ => None,
    })
}

/// `outline`: `<width> || <style> || <color>`, each at most once, written in
/// that order.
fn shorthand(parts: &[&[Token]]) -> Option<String> {
    let (mut w, mut s, mut col): (Option<String>, Option<String>, Option<String>) = (None, None, None);
    for c in parts {
        if let Some(v) = style(c) {
            if s.replace(v).is_some() {
                return None;
            }
        } else if let Some(v) = width(c) {
            if w.replace(v).is_some() {
                return None;
            }
        } else if let Some(v) = specified_color("outline-color", c).filter(|v| !v.eq_ignore_ascii_case("invert") && !v.eq_ignore_ascii_case("auto")) {
            if col.replace(v).is_some() {
                return None;
            }
        } else {
            return None;
        }
    }
    let out: Vec<String> = [w, s, col].into_iter().flatten().collect();
    (!out.is_empty()).then(|| out.join(" "))
}

fn keyword(c: &[Token], set: &[&str]) -> Option<String> {
    let k = ident(c)?.to_ascii_lowercase();
    set.contains(&k.as_str()).then_some(k)
}

/// A keyword `cursor` (images are left to the generic path).
fn cursor(parts: &[&[Token]]) -> Option<String> {
    const KEYWORDS: [&str; 36] = [
        "auto", "default", "none", "context-menu", "help", "pointer", "progress", "wait", "cell", "crosshair", "text",
        "vertical-text", "alias", "copy", "move", "no-drop", "not-allowed", "grab", "grabbing", "all-scroll", "col-resize",
        "row-resize", "n-resize", "e-resize", "s-resize", "w-resize", "ne-resize", "nw-resize", "se-resize", "sw-resize",
        "ew-resize", "ns-resize", "nesw-resize", "nwse-resize", "zoom-in", "zoom-out",
    ];
    let [c] = parts else { return None };
    keyword(c, &KEYWORDS)
}

#[cfg(test)]
mod tests {
    use super::specified;

    fn spec(name: &str, value: &str) -> Option<String> {
        specified(name, &rabbithole_css::Tokenizer::tokenize(value)).expect("handled")
    }

    #[test]
    fn outline_values() {
        assert_eq!(spec("outline", "dashed thin").as_deref(), Some("thin dashed"));
        assert_eq!(spec("outline", "0").as_deref(), Some("0px"));
        assert_eq!(spec("outline", "thin outset thick"), None);
        assert_eq!(spec("outline", "invert solid"), None);
        assert_eq!(spec("outline-width", "auto"), None);
        assert_eq!(spec("outline-style", "hidden"), None);
        assert_eq!(spec("outline-offset", "inset").as_deref(), Some("inset"));
        assert_eq!(spec("outline-offset", "1%"), None);
        assert_eq!(spec("resize", "auto"), None);
        assert_eq!(spec("box-sizing", "fill-box"), None);
        assert_eq!(spec("cursor", "en-resize"), None);
        assert_eq!(spec("cursor", "pointer").as_deref(), Some("pointer"));
    }
}
