//! Registered custom properties (CSS Properties and Values API 1):
//! `@property` rules and `CSS.registerProperty()` give a custom property a
//! syntax, an inheritance flag and an initial value. Values that do not
//! match the syntax are invalid at computed-value time, and matching ones
//! compute like standard values of their type (lengths in px, ...).

use crate::values::{self, LengthContext, LengthValue};
use rabbithole_css::function::{split_on, trim, wide_keyword, Syntax};
use rabbithole_css::{Declaration, Token};
use std::collections::HashMap;
use std::rc::Rc;

/// Registered lengths are substituted as CSS pixels. The longhand that
/// consumes them applies its own zoom, including across inheritance.
pub fn context(style: &crate::ComputedStyle, root_fs: f32, viewport: (f32, f32)) -> LengthContext {
    let (ch, ex, ic) = values::font_units(style);
    let lh = style.line_height_px();
    LengthContext {
        zoom: 1.0, font_size: style.unzoomed_font_size(), root_font_size: root_fs,
        viewport_w: viewport.0, viewport_h: viewport.1, ch, ex, ic,
        lh: if style.effective_zoom > 0.0 { lh / style.effective_zoom } else { lh },
    }
}

#[derive(Debug, Clone)]
pub struct Registration {
    pub syntax: Syntax,
    pub inherits: bool,
    /// The initial value (computed), `None` for a universal syntax
    /// without one (the guaranteed-invalid value).
    pub initial: Option<Rc<[Token]>>,
    /// The initial value has viewport units, computed for each element.
    pub initial_relative: bool,
}

pub type Registry = Rc<HashMap<String, Registration>>;

rabbithole_tls::thread_local! {
    static ACTIVE: std::cell::RefCell<Registry> = std::cell::RefCell::new(Rc::new(HashMap::new()));
}

/// Make `registry` the one the cascade applies (the document being styled).
pub fn activate(registry: &Registry) {
    ACTIVE.with(|a| {
        if !Rc::ptr_eq(&a.borrow(), registry) {
            *a.borrow_mut() = registry.clone();
        }
    });
}

pub fn active() -> Registry {
    ACTIVE.with(|a| a.borrow().clone())
}

/// The registration of `name` in the active registry.
pub fn lookup(name: &str) -> Option<Registration> {
    ACTIVE.with(|a| a.borrow().get(name).cloned())
}

/// The registrations of document-level `@property` rules (a later valid
/// rule for a name replaces an earlier one).
pub fn build(author: &[rabbithole_css::Stylesheet], env: &rabbithole_css::MediaEnv) -> Registry {
    let mut out = HashMap::new();
    // Layers order across the sheets by first appearance; a rule in a later
    // layer (or outside any layer) replaces an earlier one.
    let sheets: Vec<&rabbithole_css::Stylesheet> = author.iter().filter(|s| s.shadow_scopes.is_empty()).collect();
    let mut found = Vec::new();
    let mut appearance = Vec::new();
    for sheet in &sheets {
        sheet.layer_appearance(&mut appearance);
        sheet.properties(env, &mut found);
    }
    let ranks = rabbithole_css::rank_layers(appearance);
    found.sort_by_key(|(layer, ..)| layer.map_or(u32::MAX, |l| ranks.get(l).copied().unwrap_or(0)));
    for (_, name, declarations) in found {
        if let Some(r) = from_descriptors(declarations) {
            out.insert(name.to_string(), r);
        }
    }
    Rc::new(out)
}

/// A registration from `@property` descriptors, when they are valid.
pub fn from_descriptors(declarations: &[Declaration]) -> Option<Registration> {
    let find = |n: &str| declarations.iter().rev().find(|d| d.name == n).map(|d| trim(&d.value));
    let syntax = match find("syntax")? {
        [Token::String(s)] => Syntax::parse_string(s)?,
        _ => return None,
    };
    let inherits = match find("inherits")? {
        [Token::Ident(k)] if k.eq_ignore_ascii_case("true") => true,
        [Token::Ident(k)] if k.eq_ignore_ascii_case("false") => false,
        _ => return None,
    };
    let initial = match find("initial-value") {
        Some(v) => Some(initial_value(&syntax, v)?),
        None if syntax.is_universal() => None,
        None => return None,
    };
    let initial_relative = !syntax.is_universal() && initial.as_deref().is_some_and(has_viewport_units);
    Some(Registration { syntax, inherits, initial, initial_relative })
}

/// Check an initial value: it matches the syntax and is computationally
/// independent. Returns its computed tokens.
pub fn initial_value(syntax: &Syntax, value: &[Token]) -> Option<Rc<[Token]>> {
    let value = trim(value);
    if syntax.is_universal() {
        return (wide_keyword(value).is_none() && independent(value) && well_formed(value)).then(|| Rc::from(value.to_vec()));
    }
    if value.is_empty() || !independent(value) || !matches(syntax, value) {
        return None;
    }
    // (Viewport units stay: elements compute them.)
    if has_viewport_units(value) {
        return Some(Rc::from(value.to_vec()));
    }
    let ctx = LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 0.0, viewport_h: 0.0, ch: 0.5, ex: 0.5, ic: 1.0, lh: 0.0 };
    compute(syntax, value, &ctx).map(Rc::from)
}

fn has_viewport_units(value: &[Token]) -> bool {
    value.iter().any(|t| matches!(t, Token::Dimension(_, u) if {
        let u = u.to_ascii_lowercase();
        ["vw", "vh", "vi", "vb", "vmin", "vmax"].iter().any(|v| u.ends_with(v))
    }))
}

/// A declaration value: balanced blocks, no bad strings or URLs, and no
/// `;` or `!` outside blocks.
fn well_formed(value: &[Token]) -> bool {
    let mut stack = Vec::new();
    for t in value {
        match t {
            Token::Function(_) | Token::OpenParen => stack.push(Token::CloseParen),
            Token::OpenBracket => stack.push(Token::CloseBracket),
            Token::OpenBrace => stack.push(Token::CloseBrace),
            Token::CloseParen | Token::CloseBracket | Token::CloseBrace => {
                if stack.pop().as_ref() != Some(t) {
                    return false;
                }
            }
            Token::BadString | Token::BadUrl => return false,
            Token::Semicolon | Token::Delim('!') if stack.is_empty() => return false,
            _ => {}
        }
    }
    stack.is_empty()
}

/// No font-relative units (viewport units are fine) or substitution
/// functions.
fn independent(value: &[Token]) -> bool {
    value.iter().all(|t| match t {
        Token::Dimension(_, u) => {
            let u = u.to_ascii_lowercase();
            !matches!(u.as_str(), "em" | "rem" | "ex" | "rex" | "ch" | "rch" | "cap" | "rcap" | "ic" | "ric" | "lh" | "rlh")
                && !u.starts_with("cq")
        }
        Token::Function(f) => !["var", "env", "attr", "if", "inherit", "sibling-index", "sibling-count", "random"].iter().any(|n| f.eq_ignore_ascii_case(n)) && !f.starts_with("--"),
        _ => true,
    })
}

const TRANSFORM_FUNCTIONS: [&str; 21] = [
    "matrix", "matrix3d", "translate", "translatex", "translatey", "translatez", "translate3d", "scale", "scalex", "scaley",
    "scalez", "scale3d", "rotate", "rotatex", "rotatey", "rotatez", "rotate3d", "skew", "skewx", "skewy", "perspective",
];

fn single<'a>(value: &'a [Token]) -> Option<&'a [Token]> {
    match values::components(value).as_slice() {
        [c] => Some(*c),
        _ => None,
    }
}

fn is_math(c: &[Token]) -> bool {
    matches!(c.first(), Some(Token::Function(f)) if crate::color_calc::is_math_function(f))
}

fn math_type(c: &[Token], hint: crate::color_calc::Ty) -> Option<crate::color_calc::Ty> {
    crate::color_calc::parse_tree(c)?.ty_with(hint)
}

/// Whether one value (a list item) is of the type `name`.
fn matches_type(name: &str, typed: bool, value: &[Token]) -> bool {
    use crate::color_calc::Ty;
    if !typed {
        return matches!(trim(value), [Token::Ident(k)] if k == name);
    }
    let Some(c) = single(value) else {
        return name == "transform-list" && values::components(value).iter().all(|c| matches_type("transform-function", true, c));
    };
    match name {
        "length" => match c {
            [Token::Number(n, _)] => *n == 0.0,
            [Token::Dimension(..)] => matches!(values::parse_length(c), Some(l) if !l.is_auto()),
            _ if is_math(c) => math_type(c, Ty::PERCENT) == Some(Ty::LENGTH),
            _ => false,
        },
        "length-percentage" => match c {
            [Token::Number(n, _)] => *n == 0.0,
            [Token::Dimension(..) | Token::Percentage(_)] => matches!(values::parse_length(c), Some(l) if !l.is_auto()),
            _ if is_math(c) => math_type(c, Ty::LENGTH) == Some(Ty::LENGTH),
            _ => false,
        },
        "percentage" => matches!(c, [Token::Percentage(_)]) || (is_math(c) && math_type(c, Ty::PERCENT) == Some(Ty::PERCENT)),
        "number" => matches!(c, [Token::Number(..)]) || (is_math(c) && math_type(c, Ty::PERCENT) == Some(Ty::NUMBER)),
        "integer" => matches!(c, [Token::Number(_, rabbithole_css::NumberType::Integer)]) || (is_math(c) && math_type(c, Ty::PERCENT) == Some(Ty::NUMBER)),
        "angle" => matches!(c, [Token::Dimension(..)]) && crate::props::angle(c).is_some() || (is_math(c) && math_type(c, Ty::PERCENT) == Some(Ty::ANGLE)),
        "time" => matches!(c, [Token::Dimension(..)]) && crate::props::seconds(c).is_some() || (is_math(c) && math_type(c, Ty::PERCENT) == Some(Ty::TIME)),
        "resolution" => {
            matches!(c, [Token::Dimension(v, u)] if *v >= 0.0 && ["dpi", "dpcm", "dppx", "x"].iter().any(|r| u.eq_ignore_ascii_case(r)))
                || (is_math(c) && math_type(c, Ty::PERCENT) == Some(Ty::RESOLUTION))
        }
        "color" => values::parse_color_component(c).is_some() || crate::color_model::Spec::parse(c).is_some(),
        "string" => matches!(c, [Token::String(_)]),
        "url" => matches!(c, [Token::Url(_)]) || matches!(c, [Token::Function(f), ..] if f.eq_ignore_ascii_case("url")),
        "image" => matches!(c, [Token::Url(_)]) || matches!(c, [Token::Function(f), ..] if {
            let f = f.to_ascii_lowercase();
            f.ends_with("gradient") || matches!(f.as_str(), "url" | "image" | "image-set" | "cross-fade" | "element" | "paint" | "light-dark")
        }),
        "custom-ident" => matches!(c, [Token::Ident(k)] if wide_keyword(c).is_none() && !k.eq_ignore_ascii_case("default")),
        "transform-function" => matches!(c, [Token::Function(f), ..] if TRANSFORM_FUNCTIONS.iter().any(|n| f.eq_ignore_ascii_case(n)))
            && crate::cascade::supports_declaration("transform", c) == Some(true),
        "transform-list" => matches_type("transform-function", true, c),
        _ => false,
    }
}

/// The items of a value for a component's multiplier (`None` for an
/// empty list).
fn items<'a>(repeat: Option<char>, value: &'a [Token]) -> Option<Vec<&'a [Token]>> {
    let value = trim(value);
    if value.is_empty() {
        return None;
    }
    match repeat {
        Some('+') => Some(values::components(value)),
        Some('#') => {
            let parts: Vec<&[Token]> = split_on(value, &Token::Comma).into_iter().map(trim).collect();
            parts.iter().all(|p| !p.is_empty()).then_some(parts)
        }
        _ => Some(vec![value]),
    }
}

/// Whether a value matches a registered syntax.
pub fn matches(syntax: &Syntax, value: &[Token]) -> bool {
    syntax.is_universal() || component_for(syntax, value).is_some()
}

fn component_for<'s>(syntax: &'s Syntax, value: &[Token]) -> Option<(&'s str, bool, Option<char>)> {
    syntax.components().find(|(name, typed, repeat)| {
        items(*repeat, value).is_some_and(|items| items.iter().all(|i| matches_type(name, *typed, i)))
    })
}

/// The syntax alternative an animation value matched and its list
/// separator. Matching is performed on computed tokens.
pub fn animation_items<'v, 's>(syntax: &'s Syntax, value: &'v [Token]) -> Option<(&'s str, Option<char>, Vec<&'v [Token]>)> {
    let (name, typed, repeat) = component_for(syntax, value)?;
    typed.then_some((name, repeat, items(repeat, value)?))
}

fn color_text(c: rabbithole_gfx::Color) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        let a = (f32::from(c.a) / 255.0 * 1000.0).round() / 1000.0;
        format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, crate::color_calc::fmt_number(f64::from(a)))
    }
}

/// Keep the declared transform functions (including their axes) when
/// resolving lengths. Percentages stay relative to the reference box.
fn compute_transforms(value: &[Token], ctx: &LengthContext) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    for part in values::components(value) {
        let [Token::Function(f), args @ .., Token::CloseParen] = part else { return None };
        if !out.is_empty() {
            out.push(Token::Whitespace);
        }
        let name = f.to_ascii_lowercase();
        if !(name.starts_with("translate") || name == "perspective") {
            // Math functions among the other arguments compute to a number
            // or an angle.
            out.push(Token::Function(f.clone()));
            for (i, arg) in split_on(args, &Token::Comma).into_iter().enumerate() {
                if i != 0 {
                    out.extend([Token::Comma, Token::Whitespace]);
                }
                let arg = trim(arg);
                let math = matches!(arg.first(), Some(Token::Function(_)));
                let number = math.then(|| values::number_f64(arg)).flatten().map(Token::computed_number);
                let angle = || math.then(|| crate::props::angle(arg)).flatten().map(|a| Token::Dimension(a.to_degrees(), "deg".into()));
                match number.or_else(angle) {
                    Some(token) => out.push(token),
                    None => out.extend_from_slice(arg),
                }
            }
            out.push(Token::CloseParen);
            continue;
        }
        out.push(Token::Function(f.clone()));
        for (i, arg) in split_on(args, &Token::Comma).into_iter().enumerate() {
            if i != 0 {
                out.extend([Token::Comma, Token::Whitespace]);
            }
            if matches!(trim(arg), [Token::Ident(word)] if word.eq_ignore_ascii_case("none")) {
                out.extend_from_slice(trim(arg));
            } else {
                out.extend(compute_item("length-percentage", true, arg, ctx)?);
            }
        }
        out.push(Token::CloseParen);
    }
    Some(out)
}

/// The computed value of one item of type `name`.
fn compute_item(name: &str, typed: bool, value: &[Token], ctx: &LengthContext) -> Option<Vec<Token>> {
    use crate::color_calc::Ty;
    let value = trim(value);
    if !typed {
        return Some(value.to_vec());
    }
    let c = single(value).unwrap_or(value);
    let px = |v: f32| Token::Dimension(if v.is_finite() { v } else { 0.0 }, "px".into());
    Some(match name {
        "length" | "length-percentage" => {
            let l = values::parse_length(c)?;
            if matches!(l, LengthValue::Tree(_)) {
                return Some(value.to_vec());
            }
            let has_percent = c.iter().any(|t| matches!(t, Token::Percentage(_)));
            match l.resolve(ctx) {
                // (A zero percentage still makes a calc() of a percentage.)
                crate::Length::Px(v) if has_percent && matches!(c, [Token::Function(..), ..]) => {
                    rabbithole_css::Tokenizer::tokenize(&format!("calc(0% + {}px)", crate::color_calc::fmt_number(f64::from(v))))
                }
                crate::Length::Px(v) => vec![px(v)],
                crate::Length::Percent(p) => vec![Token::Percentage(p)],
                crate::Length::Calc(v, p) => rabbithole_css::Tokenizer::tokenize(&format!(
                    "calc({}% + {}px)",
                    crate::color_calc::fmt_number(f64::from(p)),
                    crate::color_calc::fmt_number(f64::from(v))
                ))
                .into_iter()
                .collect(),
                _ => value.to_vec(),
            }
        }
        "percentage" => match c {
            [Token::Percentage(p)] => vec![Token::Percentage(*p)],
            _ => {
                let node = crate::color_calc::parse_tree(c)?.simplify_in(true);
                match node {
                    crate::color_calc::Calc::Pct(p) => vec![Token::Percentage(p as f32)],
                    // Font units inside `atan2()` and the like need the
                    // element's units to reduce.
                    _ => match values::calc_percentage(c) {
                        Some(p) => vec![Token::Percentage(p as f32)],
                        None => value.to_vec(),
                    },
                }
            }
        },
        "number" | "integer" => {
            let n = values::number_f64(c)?;
            vec![Token::computed_number(if name == "integer" { (n + 0.5).floor() } else { n })]
        }
        "angle" => {
            // A composed value can be substituted and computed more than
            // once. Preserve degrees without a round trip through f32 radians.
            let deg = match c {
                [Token::Dimension(n, u)] if u.eq_ignore_ascii_case("deg") => *n,
                _ => crate::props::angle(c)?.to_degrees(),
            };
            vec![Token::Dimension(deg, "deg".into())]
        }
        "time" => vec![Token::Dimension(crate::props::seconds(c)?, "s".into())],
        "resolution" => match c {
            [Token::Dimension(v, u)] => {
                let dppx = match u.to_ascii_lowercase().as_str() {
                    "dpi" => v / 96.0,
                    "dpcm" => v * 2.54 / 96.0,
                    _ => *v,
                };
                vec![Token::Dimension(dppx, "dppx".into())]
            }
            _ => vec![Token::Dimension(values::math(c, Ty::RESOLUTION)? as f32, "dppx".into())],
        },
        "color" => match values::parse_color_component(c) {
            // (currentcolor computes to the element's color.)
            Some(values::ColorValue::CurrentColor) => match values::current_color() {
                Some(col) => rabbithole_css::Tokenizer::tokenize(&color_text(col)),
                None => vec![Token::Ident("currentcolor".into())],
            },
            other => match crate::color_model::resolve_tokens(c).map(|(_, abs)| abs) {
                Some(abs) => rabbithole_css::Tokenizer::tokenize(&abs.to_css()),
                None => match other {
                    Some(values::ColorValue::Color(col)) => rabbithole_css::Tokenizer::tokenize(&color_text(col)),
                    _ => value.to_vec(),
                },
            },
        },
        "transform-function" | "transform-list" => compute_transforms(value, ctx)?,
        _ => value.to_vec(),
    })
}

/// The computed value of a value matching `syntax`, relative lengths
/// resolved in `ctx`.
pub fn compute(syntax: &Syntax, value: &[Token], ctx: &LengthContext) -> Option<Vec<Token>> {
    if syntax.is_universal() {
        return Some(trim(value).to_vec());
    }
    let (name, typed, repeat) = component_for(syntax, value)?;
    let list = items(repeat, value)?;
    let mut out = Vec::new();
    for (i, item) in list.iter().enumerate() {
        if i > 0 {
            if repeat == Some('#') {
                out.push(Token::Comma);
            }
            out.push(Token::Whitespace);
        }
        out.extend(compute_item(name, typed, item, ctx)?);
    }
    Some(out)
}
