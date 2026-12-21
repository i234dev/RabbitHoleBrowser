//! Specified values with math functions (CSS Values 4 §10): each math
//! function of a declaration is parsed, type-checked against what its
//! position in the property's grammar accepts, and serialized in its
//! simplified form; an invalid one makes the declaration invalid.

use crate::color_calc::{is_math_function, parse_tree, Calc, Ty};
use rabbithole_css::Token;

/// What a math function may resolve to at some position of a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// Any single type (positions whose grammar is not known here).
    Any,
    Number,
    Percentage,
    NumberPercentage,
    Length,
    LengthPercentage,
    Angle,
    Time,
    Resolution,
}

impl Expect {
    /// Whether a calculation fits.
    pub fn accepts(self, node: &Calc) -> bool {
        // Percentages need a context that takes them (even inside
        // functions resolving to another type, like `sign()`).
        if !self.takes_percentages() && node.has_percentage() {
            return false;
        }
        let with = |hint: Ty| node.ty_with(hint);
        match self {
            Expect::Any => [Ty::PERCENT, Ty::LENGTH, Ty::ANGLE, Ty::TIME, Ty::FREQUENCY, Ty::RESOLUTION, Ty::FLEX].iter().any(|h| with(*h).is_some_and(Ty::is_base)),
            Expect::Number => with(Ty::PERCENT) == Some(Ty::NUMBER),
            Expect::Percentage => with(Ty::PERCENT) == Some(Ty::PERCENT),
            Expect::NumberPercentage => matches!(with(Ty::PERCENT), Some(t) if t == Ty::NUMBER || t == Ty::PERCENT),
            Expect::Length => with(Ty::PERCENT) == Some(Ty::LENGTH),
            Expect::LengthPercentage => with(Ty::LENGTH) == Some(Ty::LENGTH),
            Expect::Angle => with(Ty::PERCENT) == Some(Ty::ANGLE),
            Expect::Time => with(Ty::PERCENT) == Some(Ty::TIME),
            Expect::Resolution => with(Ty::PERCENT) == Some(Ty::RESOLUTION),
        }
    }
}

impl Expect {
    fn takes_percentages(self) -> bool {
        matches!(self, Expect::Any | Expect::Percentage | Expect::NumberPercentage | Expect::LengthPercentage)
    }

    /// Whether percentages are plain values here (rather than standing
    /// for a length).
    fn resolves_percentages(self) -> bool {
        matches!(self, Expect::Percentage | Expect::NumberPercentage)
    }
}

/// The type of the math functions written directly in a property value
/// (each of its components where the grammar repeats one type).
pub fn property_expect(name: &str, components: usize) -> Expect {
    use Expect::*;
    match name {
        "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height" | "inline-size" | "block-size"
        | "min-inline-size" | "min-block-size" | "max-inline-size" | "max-block-size" | "margin" | "margin-top"
        | "margin-right" | "margin-bottom" | "margin-left" | "margin-block" | "margin-inline" | "margin-block-start"
        | "margin-block-end" | "margin-inline-start" | "margin-inline-end" | "padding" | "padding-top" | "padding-right"
        | "padding-bottom" | "padding-left" | "padding-block" | "padding-inline" | "padding-block-start"
        | "padding-block-end" | "padding-inline-start" | "padding-inline-end" | "top" | "right" | "bottom" | "left"
        | "inset" | "inset-block" | "inset-inline" | "inset-block-start" | "inset-block-end" | "inset-inline-start"
        | "inset-inline-end" | "flex-basis" | "text-indent" | "gap" | "row-gap" | "column-gap" | "grid-gap"
        | "grid-row-gap" | "grid-column-gap" | "vertical-align" | "baseline-shift" | "border-top-left-radius" | "border-top-right-radius"
        | "border-bottom-left-radius" | "border-bottom-right-radius" | "border-start-start-radius"
        | "border-start-end-radius" | "border-end-start-radius" | "border-end-end-radius" | "border-radius"
        | "background-position-x" | "background-position-y" | "translate" | "font-size" | "letter-spacing"
        | "word-spacing" | "shape-margin" | "offset-distance" | "text-decoration-thickness" | "text-underline-offset"
        | "scroll-padding" | "scroll-padding-top" | "scroll-padding-right" | "scroll-padding-bottom"
        | "scroll-padding-left" | "scroll-padding-block" | "scroll-padding-inline" | "scroll-padding-block-start"
        | "scroll-padding-block-end" | "scroll-padding-inline-start" | "scroll-padding-inline-end" | "x" | "y" | "cx" | "cy" | "r" | "rx" | "ry" => LengthPercentage,
        "border-width" | "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width"
        | "border-block-width" | "border-inline-width" | "border-block-start-width" | "border-block-end-width"
        | "border-inline-start-width" | "border-inline-end-width" | "outline-width" | "outline-offset"
        | "column-width" | "column-rule-width" | "perspective" | "border-spacing" | "scroll-margin"
        | "scroll-margin-top" | "scroll-margin-right" | "scroll-margin-bottom" | "scroll-margin-left"
        | "scroll-margin-block" | "scroll-margin-inline" | "scroll-margin-block-start" | "scroll-margin-block-end"
        | "scroll-margin-inline-start" | "scroll-margin-inline-end" | "overflow-clip-margin" | "-webkit-text-stroke-width" => Length,
        "opacity" | "fill-opacity" | "stroke-opacity" | "flood-opacity" | "stop-opacity" | "scale" | "zoom" => NumberPercentage,
        "z-index" | "order" | "flex-grow" | "flex-shrink" | "orphans" | "widows" | "column-count" | "font-weight"
        | "animation-iteration-count" | "-webkit-line-clamp" | "math-depth" => Number,
        "rotate" if components == 1 => Angle,
        "font-style" => Angle,
        "font-size-adjust" | "font-variation-settings" | "font-feature-settings" => Number,
        "font-stretch" | "font-width" | "ascent-override" | "descent-override" | "line-gap-override" | "size-adjust" | "superscript-position-override"
        | "subscript-position-override" | "superscript-size-override" | "subscript-size-override" => Percentage,
        "transition-delay" | "transition-duration" | "animation-delay" | "animation-duration" => Time,
        "image-resolution" => Resolution,
        _ => Any,
    }
}

/// What the math functions directly inside a function accept.
fn function_expect(name: &str) -> Expect {
    use Expect::*;
    match name.to_ascii_lowercase().as_str() {
        "rotate" | "rotatex" | "rotatey" | "rotatez" | "skew" | "skewx" | "skewy" | "hue-rotate" => Angle,
        "scale" | "scalex" | "scaley" | "scalez" | "scale3d" | "brightness" | "contrast" | "grayscale" | "invert"
        | "opacity" | "saturate" | "sepia" => NumberPercentage,
        "matrix" | "matrix3d" => Number,
        "translate" | "translatex" | "translatey" => LengthPercentage,
        "translatez" | "perspective" | "blur" => Length,
        _ => Any,
    }
}

/// Functions whose arguments are left as written: colors (with their own
/// math), and values only known once substituted.
fn opaque_function(name: &str) -> bool {
    const COLORS: [&str; 16] = [
        "rgb", "rgba", "hsl", "hsla", "hwb", "lab", "lch", "oklab", "oklch", "color", "color-mix", "light-dark",
        "contrast-color", "alpha", "device-cmyk", "color-layers",
    ];
    COLORS.iter().any(|f| name.eq_ignore_ascii_case(f))
}

fn tree_counting(name: &str) -> bool {
    name.eq_ignore_ascii_case("sibling-index") || name.eq_ignore_ascii_case("sibling-count")
}

/// Functions substituted at computed-value time: values using them keep
/// their text.
fn substitution_function(name: &str) -> bool {
    const SUBSTITUTED: [&str; 8] = ["var", "env", "attr", "if", "inherit", "random", "random-item", "ident"];
    name.starts_with("--") || SUBSTITUTED.iter().any(|f| name.eq_ignore_ascii_case(f))
}

/// Some numeric inputs acquire their grammar only after substitution on
/// the styled element. Do not validate them as concrete integers yet.
pub fn pending_substitution(tokens: &[Token]) -> bool {
    tokens.iter().any(|t| matches!(t, Token::Function(f) if substitution_function(f) || tree_counting(f)))
}

/// The specified value of a declaration with math functions: `None` when
/// the value has none (or depends on substitutions), `Some(None)` when one
/// of them is invalid there, else its serialization.
pub fn specified(name: &str, tokens: &[Token], css: &dyn Fn(&[Token]) -> String) -> Option<Option<String>> {
    let mut math = false;
    let mut url_depth: Option<i32> = None;
    let mut depth = 0i32;
    for t in tokens {
        match t {
            Token::Function(f) => {
                if substitution_function(f) {
                    return None;
                }
                math |= is_math_function(f) || tree_counting(f);
                // (A function inside url() is a request modifier.)
                math |= url_depth.is_some();
                if url_depth.is_none() && (f.eq_ignore_ascii_case("url") || f.eq_ignore_ascii_case("src")) {
                    url_depth = Some(depth);
                }
                depth += 1;
            }
            Token::OpenParen => depth += 1,
            Token::CloseParen => {
                depth -= 1;
                if url_depth == Some(depth) {
                    url_depth = None;
                }
            }
            _ => {}
        }
    }
    if name.starts_with("--") {
        return None;
    }
    if tokens.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("calc-size"))) {
        // Only a whole sizing value can be a calc-size().
        let parts = crate::values::components(tokens);
        return Some(match parts.as_slice() {
            [c @ [Token::Function(f), ..]] if f.eq_ignore_ascii_case("calc-size") => calc_size_css(c, name),
            _ => None,
        });
    }
    if !math {
        return None;
    }
    let components = crate::values::components(tokens).iter().filter(|c| !matches!(c, [Token::Comma] | [Token::Delim('/')])).count();
    let mut out = String::new();
    if walk(tokens, property_expect(name, components), &mut out, css).is_none() {
        return Some(None);
    }
    Some(Some(out.trim().to_string()))
}

/// Index just past the parenthesis closing the block that opens at `start`.
fn block_end(tokens: &[Token], start: usize) -> usize {
    let mut depth = 0i32;
    for (i, t) in tokens.iter().enumerate().skip(start) {
        match t {
            Token::Function(_) | Token::OpenParen => depth += 1,
            Token::CloseParen => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
    }
    tokens.len()
}

fn walk(tokens: &[Token], expect: Expect, out: &mut String, css: &dyn Fn(&[Token]) -> String) -> Option<()> {
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Token::Function(f) => {
                let end = block_end(tokens, i);
                let block = &tokens[i..end];
                if f.eq_ignore_ascii_case("url") || f.eq_ignore_ascii_case("src") {
                    out.push_str(&url_css(block, css)?);
                } else if tree_counting(f) {
                    // No arguments; an integer.
                    if block[1..].iter().any(|t| !matches!(t, Token::Whitespace | Token::CloseParen)) || !expect.accepts(&Calc::Num(1.0)) {
                        return None;
                    }
                    out.push_str(&format!("{}()", f.to_ascii_lowercase()));
                } else if is_math_function(f) {
                    out.push_str(&serialize(block, expect)?);
                } else if opaque_function(f) {
                    out.push_str(&css(block));
                } else {
                    out.push_str(f);
                    out.push('(');
                    let closed = matches!(block.last(), Some(Token::CloseParen)) && block.len() > 1;
                    let inner = if closed { &block[1..block.len() - 1] } else { &block[1..] };
                    let mut inner_out = String::new();
                    walk(inner, function_expect(f), &mut inner_out, css)?;
                    out.push_str(inner_out.trim());
                    out.push(')');
                }
                i = end;
            }
            Token::Whitespace => {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
                i += 1;
            }
            t => {
                out.push_str(&css(std::slice::from_ref(t)));
                i += 1;
            }
        }
    }
    Some(())
}

/// A `calc-size()` value of the sizing property `name`, serialized.
fn calc_size_css(c: &[Token], name: &str) -> Option<String> {
    let sizing = matches!(name, "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height" | "inline-size"
        | "block-size" | "min-inline-size" | "min-block-size" | "max-inline-size" | "max-block-size" | "flex-basis");
    if !sizing {
        return None;
    }
    fn css(spec: &crate::values::CalcSizeSpec, expr: &Calc, name: &str) -> Option<String> {
        use crate::values::CalcSizeSpec;
        let basis = match spec {
            CalcSizeSpec::Any => "any".to_string(),
            CalcSizeSpec::Keyword("auto") if name.starts_with("max-") => return None,
            CalcSizeSpec::Keyword("content") if name != "flex-basis" => return None,
            CalcSizeSpec::Keyword(k) => k.to_string(),
            CalcSizeSpec::Length(l) => l.clone().simplify_in(false).to_css_component(),
            CalcSizeSpec::Nested(e) => match &**e {
                crate::values::Expr::CalcSize(inner) => css(&inner.0, &inner.1, name)?,
                _ => return None,
            },
        };
        Some(format!("calc-size({basis}, {})", expr.clone().simplify_in(false).to_css_bare()))
    }
    let (spec, expr) = crate::values::parse_calc_size(c)?;
    css(&spec, &expr, name)
}

/// `url("..." <request-modifier>*)`: each of `cross-origin()`,
/// `integrity()` and `referrer-policy()` at most once, valid, and
/// serialized in that order.
pub fn url_css(block: &[Token], css: &dyn Fn(&[Token]) -> String) -> Option<String> {
    let Some(Token::Function(name)) = block.first() else { return None };
    let inner = match block {
        [_, inner @ .., Token::CloseParen] => inner,
        [_, inner @ ..] => inner,
        _ => return None,
    };
    let parts = crate::values::components(inner);
    let (url, modifiers) = parts.split_first()?;
    let [Token::String(_)] = url else { return None };
    let mut slots: [Option<String>; 3] = [None, None, None];
    for m in modifiers {
        let [Token::Function(f), args @ ..] = m else { return None };
        let args: Vec<&[Token]> = crate::values::components(args.strip_suffix(&[Token::CloseParen]).unwrap_or(args));
        let (slot, text) = match (f.to_ascii_lowercase().as_str(), args.as_slice()) {
            ("cross-origin", [[Token::Ident(k)]]) if matches!(k.to_ascii_lowercase().as_str(), "anonymous" | "use-credentials") => {
                (0, format!("cross-origin({})", k.to_ascii_lowercase()))
            }
            ("integrity", [s @ [Token::String(_)]]) => (1, format!("integrity({})", css(s))),
            ("referrer-policy", [[Token::Ident(k)]]) if matches!(k.to_ascii_lowercase().as_str(),
                "no-referrer" | "no-referrer-when-downgrade" | "same-origin" | "origin" | "strict-origin"
                | "origin-when-cross-origin" | "strict-origin-when-cross-origin" | "unsafe-url") => {
                (2, format!("referrer-policy({})", k.to_ascii_lowercase()))
            }
            _ => return None,
        };
        if slots[slot].replace(text).is_some() {
            return None;
        }
    }
    let mut out = format!("{}({}", name.to_ascii_lowercase(), css(url));
    for m in slots.into_iter().flatten() {
        out.push(' ');
        out.push_str(&m);
    }
    out.push(')');
    Some(out)
}

/// One math function: its simplified serialization when it is valid for
/// `expect`.
pub fn serialize(block: &[Token], expect: Expect) -> Option<String> {
    let node = parse_tree(block)?;
    if !expect.accepts(&node) {
        return None;
    }
    let outer = match block.first() {
        Some(Token::Function(f)) => f.as_str(),
        _ => "calc",
    };
    Some(node.simplify_in(expect.resolves_percentages()).to_css_as(outer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_css::Tokenizer;

    fn css(tokens: &[Token]) -> String {
        let mut out = String::new();
        for t in tokens {
            match t {
                Token::Ident(s) => out.push_str(s),
                Token::Function(f) => {
                    out.push_str(f);
                    out.push('(');
                }
                Token::Number(n, _) => out.push_str(&n.to_string()),
                Token::Dimension(n, u) => out.push_str(&format!("{n}{u}")),
                Token::Percentage(n) => out.push_str(&format!("{n}%")),
                Token::Comma => out.push(','),
                Token::CloseParen => out.push(')'),
                Token::Whitespace => out.push(' '),
                Token::Delim(c) => out.push(*c),
                _ => {}
            }
        }
        out
    }

    fn specified_css(name: &str, value: &str) -> Option<Option<String>> {
        specified(name, &Tokenizer::tokenize(value), &css)
    }

    #[test]
    fn math_functions_simplify_in_specified_values() {
        let v = |name: &str, value: &str| specified_css(name, value).flatten();
        assert_eq!(v("width", "calc(1px + 2px)").as_deref(), Some("calc(3px)"));
        assert_eq!(v("width", "calc(1vh + 2px + 3%)").as_deref(), Some("calc(3% + 2px + 1vh)"));
        assert_eq!(v("width", "min(1in)").as_deref(), Some("calc(96px)"));
        assert_eq!(v("width", "calc(1px * NaN)").as_deref(), Some("calc(NaN * 1px)"));
        assert_eq!(v("width", "calc(100px / 0)").as_deref(), Some("calc(infinity * 1px)"));
        assert_eq!(v("transform", "rotate(acos(-1))").as_deref(), Some("rotate(calc(180deg))"));
        assert_eq!(v("margin-top", "clamp(none, 2px, 3em)").as_deref(), Some("min(2px, 3em)"));
        // Percentages of a length do not compare with each other.
        assert_eq!(v("width", "min(1%, 2%)").as_deref(), Some("min(1%, 2%)"));
        assert_eq!(v("opacity", "min(10%, 20%)").as_deref(), Some("calc(10%)"));
        assert_eq!(v("scale", "calc(pow(2, sign(1em - 18px)))").as_deref(), Some("calc(pow(2, sign(1em - 18px)))"));
        assert_eq!(v("width", "calc(1in)").as_deref(), Some("calc(96px)"));
        // No math function: left alone.
        assert_eq!(specified_css("width", "10px"), None);
    }

    #[test]
    fn invalid_math_functions_drop_declarations() {
        let invalid = |name: &str, value: &str| specified_css(name, value) == Some(None);
        assert!(invalid("border-left-width", "min(0)"));
        assert!(invalid("border-left-width", "min(1px, 0%)"));
        assert!(invalid("width", "min(1px, )"));
        assert!(invalid("width", "calc(1px+2px)"));
        assert!(invalid("width", "round(nearest, 1px)"));
        assert!(invalid("transition-delay", "calc(sign(50%) * 1s)"));
        assert!(invalid("z-index", "clamp(10, none, 20)"));
        assert!(!invalid("width", "calc(100% - 10px)"));
    }

    #[test]
    fn calc_size_values() {
        let v = |name: &str, value: &str| specified_css(name, value).flatten();
        assert_eq!(v("height", "calc-size(min-content, size * 2)").as_deref(), Some("calc-size(min-content, 2 * size)"));
        assert_eq!(v("width", "calc-size(fit-content, 50% + size / 2)").as_deref(), Some("calc-size(fit-content, 50% + (0.5 * size))"));
        assert_eq!(v("width", "calc-size(calc-size(2in, 30px), 25em)").as_deref(), Some("calc-size(calc-size(192px, 30px), 25em)"));
        assert_eq!(v("width", "calc-size(calc(10px + 100%), size)").as_deref(), Some("calc-size(calc(100% + 10px), size)"));
        assert_eq!(v("width", "calc-size(min(10px, 5%), size)").as_deref(), Some("calc-size(min(10px, 5%), size)"));
        assert_eq!(specified_css("width", "calc-size(any, size)"), Some(None));
        assert_eq!(specified_css("max-width", "calc-size(auto, size)"), Some(None));
        assert_eq!(specified_css("margin-left", "calc-size(any, 10px)"), Some(None));
        assert_eq!(specified_css("width", "calc(calc-size(auto, size))"), Some(None));
    }
}
