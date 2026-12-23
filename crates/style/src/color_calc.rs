//! Typed math expressions (CSS Values 4 §10): numbers, percentages and
//! dimensions (lengths, angles, times, frequencies, resolutions, flexes),
//! with the channel keywords of relative colors (`r`, `h`, `alpha`, ...) as
//! unresolved `<number>`s. Expressions are kept as trees so specified values
//! serialize in their simplified form and computed values evaluate them.

use crate::values::components;
use rabbithole_css::Token;

/// The dimensions of a value: exponents of each base type (CSS Typed OM
/// "type" of a calculation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Ty {
    pub angle: i8,
    pub length: i8,
    pub percent: i8,
    pub time: i8,
    pub frequency: i8,
    pub resolution: i8,
    pub flex: i8,
}

impl Ty {
    pub const NUMBER: Ty = Ty { angle: 0, length: 0, percent: 0, time: 0, frequency: 0, resolution: 0, flex: 0 };
    pub const ANGLE: Ty = Ty { angle: 1, ..Ty::NUMBER };
    pub const PERCENT: Ty = Ty { percent: 1, ..Ty::NUMBER };
    pub const LENGTH: Ty = Ty { length: 1, ..Ty::NUMBER };
    pub const TIME: Ty = Ty { time: 1, ..Ty::NUMBER };
    pub const FREQUENCY: Ty = Ty { frequency: 1, ..Ty::NUMBER };
    pub const RESOLUTION: Ty = Ty { resolution: 1, ..Ty::NUMBER };
    pub const FLEX: Ty = Ty { flex: 1, ..Ty::NUMBER };
    fn zip(self, o: Ty, f: impl Fn(i8, i8) -> i8) -> Ty {
        Ty {
            angle: f(self.angle, o.angle),
            length: f(self.length, o.length),
            percent: f(self.percent, o.percent),
            time: f(self.time, o.time),
            frequency: f(self.frequency, o.frequency),
            resolution: f(self.resolution, o.resolution),
            flex: f(self.flex, o.flex),
        }
    }
    fn mul(self, o: Ty) -> Ty {
        self.zip(o, |a, b| a.saturating_add(b))
    }
    fn inv(self) -> Ty {
        self.zip(Ty::NUMBER, |a, _| -a)
    }
    /// A number, a percentage or a single dimension (what a property
    /// value can be).
    pub fn is_base(self) -> bool {
        [Ty::NUMBER, Ty::PERCENT, Ty::LENGTH, Ty::ANGLE, Ty::TIME, Ty::FREQUENCY, Ty::RESOLUTION, Ty::FLEX].contains(&self)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Calc {
    Num(f64),
    Pct(f64),
    /// A dimension with its (lower-case) unit.
    Dim(f64, String),
    /// A channel keyword.
    Key(String),
    Sum(Vec<Calc>),
    Prod(Vec<Calc>),
    Neg(Box<Calc>),
    Inv(Box<Calc>),
    /// A math function; `round` carries its strategy in the name
    /// (`round`, `round-up`, `round-down`, `round-to-zero`).
    Func(String, Vec<Calc>),
}

const MATH_FUNCTIONS: [&str; 25] = [
    "calc", "min", "max", "clamp", "round", "mod", "rem", "abs", "sign", "sin", "cos", "tan", "asin", "acos", "atan", "atan2", "pow",
    "sqrt", "hypot", "log", "exp", "-webkit-calc", "progress", "calc-mix", "random",
];

pub fn is_math_function(name: &str) -> bool {
    MATH_FUNCTIONS.iter().any(|f| name.eq_ignore_ascii_case(f))
}

pub(crate) fn angle_deg(v: f64, unit: &str) -> Option<f64> {
    Some(match unit {
        "deg" => v,
        "rad" => v.to_degrees(),
        "grad" => v * 0.9,
        "turn" => v * 360.0,
        _ => return None,
    })
}

/// Absolute lengths in px; relative units only resolve with a context.
fn absolute_px(v: f64, unit: &str) -> Option<f64> {
    Some(match unit {
        "px" => v,
        "in" => v * 96.0,
        "cm" => v * 96.0 / 2.54,
        "mm" => v * 96.0 / 25.4,
        "q" => v * 96.0 / 101.6,
        "pt" => v * 4.0 / 3.0,
        "pc" => v * 16.0,
        _ => return None,
    })
}

fn is_length_unit(unit: &str) -> bool {
    absolute_px(1.0, unit).is_some()
        || matches!(unit, "em" | "rem" | "ex" | "rex" | "ch" | "rch" | "ic" | "ric" | "lh" | "rlh" | "cap" | "rcap")
        || ["vw", "vh", "vi", "vb", "vmin", "vmax"].iter().any(|u| unit == *u || unit.strip_prefix(['s', 'l', 'd']) == Some(u))
        || matches!(unit, "cqw" | "cqh" | "cqi" | "cqb" | "cqmin" | "cqmax")
}

/// Times in seconds.
fn time_s(v: f64, unit: &str) -> Option<f64> {
    Some(match unit {
        "s" => v,
        "ms" => v / 1000.0,
        _ => return None,
    })
}

/// Frequencies in hertz.
fn frequency_hz(v: f64, unit: &str) -> Option<f64> {
    Some(match unit {
        "hz" => v,
        "khz" => v * 1000.0,
        _ => return None,
    })
}

/// Resolutions in dots per pixel.
fn resolution_dppx(v: f64, unit: &str) -> Option<f64> {
    Some(match unit {
        "dppx" | "x" => v,
        "dpi" => v / 96.0,
        "dpcm" => v * 2.54 / 96.0,
        _ => return None,
    })
}

/// The value of an absolute dimension in its type's canonical unit.
fn canonical_value(v: f64, unit: &str) -> Option<(f64, &'static str)> {
    if let Some(d) = angle_deg(v, unit) {
        Some((d, "deg"))
    } else if let Some(p) = absolute_px(v, unit) {
        Some((p, "px"))
    } else if let Some(s) = time_s(v, unit) {
        Some((s, "s"))
    } else if let Some(h) = frequency_hz(v, unit) {
        Some((h, "hz"))
    } else if let Some(r) = resolution_dppx(v, unit) {
        Some((r, "dppx"))
    } else {
        None
    }
}

fn unit_ty(unit: &str) -> Option<Ty> {
    if angle_deg(1.0, unit).is_some() {
        Some(Ty::ANGLE)
    } else if is_length_unit(unit) {
        Some(Ty::LENGTH)
    } else if time_s(1.0, unit).is_some() {
        Some(Ty::TIME)
    } else if frequency_hz(1.0, unit).is_some() {
        Some(Ty::FREQUENCY)
    } else if resolution_dppx(1.0, unit).is_some() {
        Some(Ty::RESOLUTION)
    } else if unit == "fr" {
        Some(Ty::FLEX)
    } else {
        None
    }
}

/// Parse a math function or a numeric token. `keywords` are the names
/// usable as `<number>`s (channel keywords).
pub fn parse(c: &[Token], keywords: &[&str]) -> Option<Calc> {
    let node = parse_value(c, keywords, true)?;
    node.ty()?;
    Some(node)
}

/// A math function as a tree, before any type check.
pub fn parse_tree(c: &[Token]) -> Option<Calc> {
    parse_value(c, &[], true)
}

/// A `<calc-sum>` (the inside of a math function) as a tree, with
/// `keywords` as unresolved values.
pub fn parse_sum_tokens(toks: &[Token], keywords: &[&str]) -> Option<Calc> {
    parse_sum(toks, keywords)
}

/// A math function that is a `<length-percentage>`.
pub fn parse_length_percentage(c: &[Token]) -> Option<Calc> {
    let node = parse_value(c, &[], true)?;
    (node.ty_with(Ty::LENGTH)? == Ty::LENGTH).then_some(node)
}

fn ident_constant(k: &str) -> Option<f64> {
    Some(match k.to_ascii_lowercase().as_str() {
        "e" => std::f64::consts::E,
        "pi" => std::f64::consts::PI,
        "infinity" => f64::INFINITY,
        "-infinity" => f64::NEG_INFINITY,
        "nan" => f64::NAN,
        _ => return None,
    })
}

/// A dimension or percentage as the decimal it was written as (these hold
/// `f32`s: `34.1` must not become `34.099998`).
fn wide(n: f32) -> f64 {
    if n.fract() == 0.0 || !n.is_finite() {
        return f64::from(n);
    }
    format!("{n}").parse().unwrap_or(f64::from(n))
}

fn parse_value(c: &[Token], keywords: &[&str], top: bool) -> Option<Calc> {
    match c {
        [Token::Number(n, _)] if !top => Some(Calc::Num(*n)),
        [Token::Percentage(n)] if !top => Some(Calc::Pct(wide(*n))),
        [Token::Dimension(n, u)] if !top => {
            let u = u.to_ascii_lowercase();
            unit_ty(&u)?;
            Some(Calc::Dim(wide(*n), u))
        }
        [Token::Ident(k)] if !top => {
            let lower = k.to_ascii_lowercase();
            if keywords.contains(&lower.as_str()) {
                Some(Calc::Key(lower))
            } else {
                ident_constant(k).map(Calc::Num)
            }
        }
        [Token::OpenParen, ..] if !top => {
            let inner = match c {
                [_, inner @ .., Token::CloseParen] => inner,
                [_, inner @ ..] => inner,
                _ => return None,
            };
            parse_sum(inner, keywords)
        }
        // Tree-counting functions (CSS Values 5 §8): integers known once
        // the element is, taking no arguments.
        [Token::Function(f), rest @ ..] if !top && (f.eq_ignore_ascii_case("sibling-index") || f.eq_ignore_ascii_case("sibling-count")) => {
            if !rest.iter().all(|t| matches!(t, Token::Whitespace | Token::CloseParen)) || rest.iter().filter(|t| **t == Token::CloseParen).count() != 1 {
                return None;
            }
            Some(Calc::Key(format!("{}()", f.to_ascii_lowercase())))
        }
        [Token::Function(f), ..] => {
            let name = f.to_ascii_lowercase();
            if !is_math_function(&name) {
                return None;
            }
            let inner = match c {
                [_, inner @ .., Token::CloseParen] => inner,
                [_, inner @ ..] => inner,
                _ => return None,
            };
            let args: Vec<&[Token]> = split_args(inner);
            let arg = |i: usize| -> Option<Calc> { parse_sum(args.get(i)?, keywords) };
            let all = || -> Option<Vec<Calc>> { args.iter().map(|a| parse_sum(a, keywords)).collect() };
            let node = match name.as_str() {
                "calc" | "-webkit-calc" if args.len() == 1 => arg(0)?,
                // Only a fixed sample can enter the math tree. A named or
                // automatic key first needs its declaration and element.
                "random" if (3..=4).contains(&args.len()) => {
                    let parts = components(args[0]);
                    let [fixed, value] = parts.as_slice() else { return None };
                    if !crate::values::is_ident(fixed, "fixed") { return None; }
                    let mut v = vec![parse_sum(value, keywords)?];
                    for i in 1..args.len() { v.push(arg(i)?); }
                    Calc::Func(name, v)
                }
                "min" | "max" | "hypot" if !args.is_empty() => Calc::Func(name, all()?),
                "clamp" if args.len() == 3 => {
                    let mut v = Vec::new();
                    for (i, a) in args.iter().enumerate() {
                        // (Only the bounds may be `none`.)
                        if i != 1 && matches!(components(a).as_slice(), [k] if crate::values::is_ident(k, "none")) {
                            v.push(Calc::Key("none".into()));
                        } else {
                            v.push(parse_sum(a, keywords)?);
                        }
                    }
                    Calc::Func(name, v)
                }
                "round" if (1..=3).contains(&args.len()) => {
                    let first: Vec<&[Token]> = components(args[0]);
                    let strategy = match first.as_slice() {
                        [k] => crate::values::ident(k).filter(|k| matches!(k.as_str(), "nearest" | "up" | "down" | "to-zero")),
                        _ => None,
                    };
                    let rest: Vec<&[Token]> = if strategy.is_some() { args[1..].to_vec() } else { args.clone() };
                    if rest.is_empty() || rest.len() > 2 {
                        return None;
                    }
                    let name = match strategy.as_deref() {
                        Some("up") => "round-up",
                        Some("down") => "round-down",
                        Some("to-zero") => "round-to-zero",
                        _ => "round",
                    };
                    let v: Option<Vec<Calc>> = rest.iter().map(|a| parse_sum(a, keywords)).collect();
                    Calc::Func(name.into(), v?)
                }
                "mod" | "rem" | "atan2" | "pow" if args.len() == 2 => Calc::Func(name, all()?),
                "calc-mix" => {
                    // `<calc-sum> <percentage>?` items: the weights left out
                    // share what remains of 100%, and weights adding up to
                    // more than 100% are scaled down to it.
                    let mut items: Vec<(Calc, Option<f64>)> = Vec::new();
                    for a in &args {
                        let at = a.iter().rposition(|t| !matches!(t, Token::Whitespace))?;
                        let weighted = matches!(a[at], Token::Percentage(_)) && a[..at].iter().any(|t| !matches!(t, Token::Whitespace))
                            && matches!(a.get(at.wrapping_sub(1)), Some(Token::Whitespace));
                        if weighted {
                            let Token::Percentage(w) = a[at] else { return None };
                            let w = wide(w);
                            if !(0.0..=100.0).contains(&w) {
                                return None;
                            }
                            items.push((parse_sum(&a[..at], keywords)?, Some(w)));
                        } else {
                            items.push((parse_sum(a, keywords)?, None));
                        }
                    }
                    if items.is_empty() {
                        return None;
                    }
                    let given: f64 = items.iter().filter_map(|i| i.1).sum();
                    let missing = items.iter().filter(|i| i.1.is_none()).count();
                    let share = if missing > 0 { ((100.0 - given).max(0.0)) / missing as f64 } else { 0.0 };
                    let mut weights: Vec<f64> = items.iter().map(|i| i.1.unwrap_or(share)).collect();
                    let total: f64 = weights.iter().sum();
                    if total > 100.0 {
                        weights.iter_mut().for_each(|w| *w *= 100.0 / total);
                    }
                    let mut v = Vec::new();
                    for ((c, _), w) in items.into_iter().zip(weights) {
                        v.push(c);
                        v.push(Calc::Num(w / 100.0));
                    }
                    Calc::Func(name, v)
                }
                "progress" if args.len() == 3 => {
                    // `no-clamp` keeps the progress outside [0, 1].
                    let first = args[0];
                    let start = first.iter().position(|t| !matches!(t, Token::Whitespace)).unwrap_or(0);
                    match first.get(start) {
                        Some(Token::Ident(k)) if k.eq_ignore_ascii_case("no-clamp") => {
                            let mut v = vec![parse_sum(&first[start + 1..], keywords)?];
                            v.push(arg(1)?);
                            v.push(arg(2)?);
                            Calc::Func("progress-no-clamp".into(), v)
                        }
                        _ => Calc::Func(name, all()?),
                    }
                }
                "log" if (1..=2).contains(&args.len()) => Calc::Func(name, all()?),
                "abs" | "sign" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "sqrt" | "exp" if args.len() == 1 => Calc::Func(name, all()?),
                _ => return None,
            };
            Some(node)
        }
        _ => None,
    }
}

fn split_args(toks: &[Token]) -> Vec<&[Token]> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, t) in toks.iter().enumerate() {
        match t {
            Token::Function(_) | Token::OpenParen => depth += 1,
            Token::CloseParen => depth -= 1,
            Token::Comma if depth == 0 => {
                out.push(&toks[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&toks[start..]);
    out
}

fn parse_sum(toks: &[Token], keywords: &[&str]) -> Option<Calc> {
    // `+` and `-` must be surrounded by whitespace.
    let comps: Vec<&[Token]> = components(toks);
    if comps.is_empty() {
        return None;
    }
    // Check whitespace around + and - in the raw token stream.
    for (i, t) in toks.iter().enumerate() {
        if matches!(t, Token::Delim('+') | Token::Delim('-')) {
            let before = i > 0 && matches!(toks[i - 1], Token::Whitespace);
            let after = matches!(toks.get(i + 1), Some(Token::Whitespace));
            if !before || !after {
                // Only top-level delimiters matter; nested ones are inside
                // function/paren components and never reach this level.
                let depth = toks[..i].iter().fold(0i32, |d, t| match t {
                    Token::Function(_) | Token::OpenParen => d + 1,
                    Token::CloseParen => d - 1,
                    _ => d,
                });
                if depth == 0 {
                    return None;
                }
            }
        }
    }
    let mut terms: Vec<Calc> = Vec::new();
    let mut current: Vec<&[Token]> = Vec::new();
    let mut pending_neg = false;
    for c in comps {
        match c {
            [Token::Delim('+')] | [Token::Delim('-')] => {
                if current.is_empty() {
                    return None;
                }
                let t = parse_product(&current, keywords)?;
                terms.push(if pending_neg { Calc::Neg(Box::new(t)) } else { t });
                current.clear();
                pending_neg = matches!(c, [Token::Delim('-')]);
            }
            _ => current.push(c),
        }
    }
    if current.is_empty() {
        return None;
    }
    let t = parse_product(&current, keywords)?;
    terms.push(if pending_neg { Calc::Neg(Box::new(t)) } else { t });
    Some(if terms.len() == 1 { terms.pop()? } else { Calc::Sum(terms) })
}

fn parse_product(comps: &[&[Token]], keywords: &[&str]) -> Option<Calc> {
    let mut factors = Vec::new();
    let mut invert = false;
    let mut expect_value = true;
    for c in comps {
        match c {
            [Token::Delim('*')] | [Token::Delim('/')] if !expect_value => {
                invert = matches!(c, [Token::Delim('/')]);
                expect_value = true;
            }
            _ if expect_value => {
                let v = parse_value(c, keywords, false)?;
                factors.push(if invert { Calc::Inv(Box::new(v)) } else { v });
                expect_value = false;
            }
            _ => return None,
        }
    }
    if expect_value {
        return None;
    }
    Some(if factors.len() == 1 { factors.pop()? } else { Calc::Prod(factors) })
}

impl Calc {
    /// The type of the expression, `None` when it is invalid.
    pub fn ty(&self) -> Option<Ty> {
        self.ty_with(Ty::PERCENT)
    }

    /// The type with percentages typed as `pct` (lengths where they
    /// resolve against one).
    pub fn ty_with(&self, pct: Ty) -> Option<Ty> {
        match self {
            // (The `size` of a `calc-size()` is a length.)
            Calc::Key(k) if k == "size" => Some(Ty::LENGTH),
            Calc::Num(_) | Calc::Key(_) => Some(Ty::NUMBER),
            Calc::Pct(_) => Some(pct),
            Calc::Dim(_, u) => unit_ty(u),
            Calc::Sum(v) => {
                let t = v.first()?.ty_with(pct)?;
                for c in &v[1..] {
                    if c.ty_with(pct)? != t {
                        return None;
                    }
                }
                Some(t)
            }
            Calc::Prod(v) => v.iter().try_fold(Ty::NUMBER, |acc, c| Some(acc.mul(c.ty_with(pct)?))),
            Calc::Neg(c) => c.ty_with(pct),
            Calc::Inv(c) => c.ty_with(pct).map(Ty::inv),
            Calc::Func(name, args) => {
                let same = || -> Option<Ty> {
                    let mut t = None;
                    for a in args {
                        if matches!(a, Calc::Key(k) if k == "none") {
                            continue;
                        }
                        let at = a.ty_with(pct)?;
                        if t.is_some_and(|t| t != at) {
                            return None;
                        }
                        t = Some(at);
                    }
                    t
                };
                match name.as_str() {
                    "random" => {
                        let ty = args.get(1)?.ty_with(pct)?;
                        (args[0].ty()? == Ty::NUMBER && args[2..].iter().all(|c| c.ty_with(pct) == Some(ty))).then_some(ty)
                    }
                    "min" | "max" | "clamp" | "hypot" | "mod" | "rem" | "abs" => same(),
                    // (The step of `round()` may only be omitted for numbers.)
                    n if n.starts_with("round") => same().filter(|t| args.len() == 2 || *t == Ty::NUMBER),
                    "progress" | "progress-no-clamp" => same().map(|_| Ty::NUMBER),
                    "calc-mix" => {
                        let mut t = None;
                        for a in args.iter().step_by(2) {
                            let at = a.ty_with(pct)?;
                            if t.is_some_and(|t| t != at) {
                                return None;
                            }
                            t = Some(at);
                        }
                        t
                    }
                    "sign" => {
                        args[0].ty_with(pct)?;
                        Some(Ty::NUMBER)
                    }
                    "sin" | "cos" | "tan" => {
                        let t = args[0].ty_with(pct)?;
                        (t == Ty::NUMBER || t == Ty::ANGLE).then_some(Ty::NUMBER)
                    }
                    "asin" | "acos" | "atan" => (args[0].ty_with(pct)? == Ty::NUMBER).then_some(Ty::ANGLE),
                    "atan2" => same().map(|_| Ty::ANGLE),
                    "pow" | "sqrt" | "log" | "exp" => args.iter().all(|a| a.ty_with(pct) == Some(Ty::NUMBER)).then_some(Ty::NUMBER),
                    _ => None,
                }
            }
        }
    }

    /// Whether the value has lengths in units only known at computed-value
    /// time (font- or viewport-relative).
    pub fn has_relative_units(&self) -> bool {
        match self {
            Calc::Dim(_, u) => angle_deg(1.0, u).is_none() && absolute_px(1.0, u).is_none(),
            Calc::Sum(v) | Calc::Prod(v) | Calc::Func(_, v) => v.iter().any(Calc::has_relative_units),
            Calc::Neg(c) | Calc::Inv(c) => c.has_relative_units(),
            _ => false,
        }
    }

    /// Whether the value depends on channel keywords.
    pub fn has_keywords(&self) -> bool {
        match self {
            Calc::Key(k) => k != "none",
            Calc::Sum(v) | Calc::Prod(v) | Calc::Func(_, v) => v.iter().any(Calc::has_keywords),
            Calc::Neg(c) | Calc::Inv(c) => c.has_keywords(),
            _ => false,
        }
    }

    /// Evaluate to (value, type): angles in degrees, lengths in px,
    /// percentages as percentages. `key` resolves channel keywords and
    /// `length` relative length units.
    pub fn eval(&self, key: &dyn Fn(&str) -> Option<f64>, length: &dyn Fn(f64, &str) -> Option<f64>) -> Option<f64> {
        Some(match self {
            Calc::Num(n) => *n,
            Calc::Pct(n) => *n,
            Calc::Dim(n, u) => match canonical_value(*n, u) {
                Some((v, _)) => v,
                None if u == "fr" => *n,
                None => length(*n, u)?,
            },
            Calc::Key(k) => key(k)?,
            Calc::Sum(v) => v.iter().try_fold(0.0, |acc, c| Some(acc + c.eval(key, length)?))?,
            Calc::Prod(v) => v.iter().try_fold(1.0, |acc, c| Some(acc * c.eval(key, length)?))?,
            Calc::Neg(c) => -c.eval(key, length)?,
            Calc::Inv(c) => 1.0 / c.eval(key, length)?,
            Calc::Func(name, args) => {
                let a = |i: usize| -> Option<f64> { args.get(i)?.eval(key, length) };
                let trig_in = |i: usize| -> Option<f64> {
                    let v = a(i)?;
                    Some(if args[i].ty()? == Ty::ANGLE { v.to_radians() } else { v })
                };
                match name.as_str() {
                    "min" => args.iter().try_fold(f64::INFINITY, |m, c| {
                        let v = c.eval(key, length)?;
                        Some(if v.is_nan() || m.is_nan() { f64::NAN } else { m.min(v) })
                    })?,
                    "max" => args.iter().try_fold(f64::NEG_INFINITY, |m, c| {
                        let v = c.eval(key, length)?;
                        Some(if v.is_nan() || m.is_nan() { f64::NAN } else { m.max(v) })
                    })?,
                    "clamp" => {
                        let lo = if matches!(&args[0], Calc::Key(k) if k == "none") { f64::NEG_INFINITY } else { a(0)? };
                        let v = a(1)?;
                        let hi = if matches!(&args[2], Calc::Key(k) if k == "none") { f64::INFINITY } else { a(2)? };
                        if lo.is_nan() || v.is_nan() || hi.is_nan() {
                            f64::NAN
                        } else {
                            v.min(hi).max(lo)
                        }
                    }
                    "hypot" => args.iter().try_fold(0.0, |s, c| Some(s + c.eval(key, length)?.powi(2)))?.sqrt(),
                    "random" => draw(a(0)?, a(1)?, a(2)?, if args.len() > 3 { Some(a(3)?) } else { None }),
                    "abs" => a(0)?.abs(),
                    "sign" => {
                        let v = a(0)?;
                        if v.is_nan() || v == 0.0 {
                            v
                        } else {
                            v.signum()
                        }
                    }
                    "sin" => trig_in(0)?.sin(),
                    "cos" => trig_in(0)?.cos(),
                    "tan" => trig_in(0)?.tan(),
                    "asin" => a(0)?.asin().to_degrees(),
                    "acos" => a(0)?.acos().to_degrees(),
                    "atan" => a(0)?.atan().to_degrees(),
                    "atan2" => a(0)?.atan2(a(1)?).to_degrees(),
                    "pow" => css_pow(a(0)?, a(1)?),
                    "sqrt" => a(0)?.sqrt(),
                    "exp" => a(0)?.exp(),
                    "log" => {
                        let v = a(0)?;
                        match args.len() {
                            2 => css_log(v, a(1)?),
                            _ => v.ln(),
                        }
                    }
                    "mod" | "rem" => modulo(name == "mod", a(0)?, a(1)?),
                    "calc-mix" => {
                        let mut sum = 0.0;
                        for pair in args.chunks(2) {
                            sum += pair[0].eval(key, length)? * pair.get(1)?.eval(key, length)?;
                        }
                        sum
                    }
                    "progress" | "progress-no-clamp" => {
                        let (v, from, to) = (a(0)?, a(1)?, a(2)?);
                        let p = (v - from) / (to - from);
                        // (A zero-length range gives 0 rather than NaN.)
                        let p = if p.is_nan() { 0.0 } else { p };
                        // (progress() clamps to the range, which is empty when from == to.)
                        if name == "progress" { if from == to { 0.0 } else { p.clamp(0.0, 1.0) } } else { p }
                    }
                    n => {
                        let x = a(0)?;
                        let step = if args.len() == 2 { a(1)? } else { 1.0 };
                        round(n, x, step)
                    }
                }
            }
        })
    }

    fn numeric(&self) -> Option<(f64, &str)> {
        match self {
            Calc::Num(n) => Some((*n, "")),
            Calc::Pct(n) => Some((*n, "%")),
            Calc::Dim(n, u) => Some((*n, u.as_str())),
            _ => None,
        }
    }

    fn with_value(&self, v: f64) -> Calc {
        match self {
            Calc::Pct(_) => Calc::Pct(v),
            Calc::Dim(_, u) => Calc::Dim(v, u.clone()),
            _ => Calc::Num(v),
        }
    }

    /// Canonical unit for combining: absolute dimensions take their type's
    /// canonical unit (px, deg, s, hz, dppx); other units are kept.
    fn canonical(self) -> Calc {
        match self {
            Calc::Dim(v, u) => match canonical_value(v, &u) {
                Some((c, cu)) if cu != u => Calc::Dim(c, cu.into()),
                _ => Calc::Dim(v, u),
            },
            c => c,
        }
    }

    /// Simplify per CSS Values 4 §10.10 (numeric folding, sorting sums,
    /// numeric coefficients first in products).
    pub fn simplify(self) -> Calc {
        self.simplify_in(true)
    }

    /// Simplify where percentages either compare as plain values
    /// (`resolved_percentages`) or stand for a length whose base is not
    /// known yet (functions of them do not fold).
    pub fn simplify_in(self, resolved_percentages: bool) -> Calc {
        let p = resolved_percentages;
        match self {
            // (Absolute dimensions take their canonical unit.)
            Calc::Dim(..) => self.canonical(),
            Calc::Neg(c) => match c.simplify_in(p) {
                Calc::Num(n) => Calc::Num(-n),
                Calc::Pct(n) => Calc::Pct(-n),
                Calc::Dim(n, u) => Calc::Dim(-n, u),
                Calc::Neg(inner) => *inner,
                // (Negating a sum negates its terms.)
                Calc::Sum(v) => Calc::Sum(v.into_iter().map(|c| Calc::Neg(Box::new(c))).collect()).simplify_in(p),
                other => Calc::Neg(Box::new(other)),
            },
            Calc::Inv(c) => match c.simplify_in(p) {
                Calc::Num(n) => Calc::Num(1.0 / n),
                Calc::Inv(inner) => *inner,
                other => Calc::Inv(Box::new(other)),
            },
            Calc::Sum(v) => {
                let mut flat = Vec::new();
                for c in v {
                    match c.simplify_in(p) {
                        Calc::Sum(inner) => flat.extend(inner),
                        c => flat.push(c.canonical()),
                    }
                }
                let mut out: Vec<Calc> = Vec::new();
                for c in flat {
                    if let Some((n, u)) = c.numeric() {
                        if let Some(existing) = out.iter_mut().find(|e| e.numeric().is_some_and(|(_, eu)| eu == u)) {
                            let (m, _) = existing.numeric().unwrap_or((0.0, ""));
                            *existing = existing.with_value(m + n);
                            continue;
                        }
                    }
                    out.push(c);
                }
                // Numbers, percentages, dimensions by unit, then the rest.
                let rank = |c: &Calc| match c {
                    Calc::Num(_) => (0, String::new()),
                    Calc::Pct(_) => (1, String::new()),
                    Calc::Dim(_, u) => (2, u.clone()),
                    _ => (3, String::new()),
                };
                out.sort_by(|a, b| {
                    let (ra, ua) = rank(a);
                    let (rb, ub) = rank(b);
                    if ra == 3 && rb == 3 { std::cmp::Ordering::Equal } else { ra.cmp(&rb).then(ua.cmp(&ub)) }
                });
                if out.len() == 1 { out.pop().unwrap_or(Calc::Num(0.0)) } else { Calc::Sum(out) }
            }
            Calc::Prod(v) => {
                let mut flat = Vec::new();
                for c in v {
                    match c.simplify_in(p) {
                        Calc::Prod(inner) => flat.extend(inner),
                        Calc::Inv(inner) => match *inner {
                            // 1 / (a * b) = (1 / a) * (1 / b)
                            Calc::Prod(parts) => flat.extend(parts.into_iter().map(|part| Calc::Inv(Box::new(part)).simplify_in(p))),
                            Calc::Dim(n, u) => flat.push(Calc::Inv(Box::new(Calc::Dim(n, u).canonical()))),
                            other => flat.push(Calc::Inv(Box::new(other))),
                        },
                        c => flat.push(c.canonical()),
                    }
                }
                // A dimension divided by one of the same unit is a number.
                let mut i = 0;
                while i < flat.len() {
                    let unit = match &flat[i] {
                        Calc::Dim(_, u) => Some(u.clone()),
                        Calc::Pct(_) => Some("%".to_string()),
                        _ => None,
                    };
                    let pair = unit.and_then(|u| flat.iter().position(|c| matches!(c, Calc::Inv(d) if d.numeric().is_some_and(|(_, du)| du == u))));
                    if let Some(j) = pair {
                        let (a, _) = flat[i].numeric().unwrap_or((1.0, ""));
                        let b = match &flat[j] {
                            Calc::Inv(d) => d.numeric().map_or(1.0, |x| x.0),
                            _ => 1.0,
                        };
                        flat[i] = Calc::Num(a / b);
                        flat.remove(j);
                        continue;
                    }
                    i += 1;
                }
                let mut coef = 1.0;
                let mut has_coef = false;
                let mut rest = Vec::new();
                for c in flat {
                    match c {
                        Calc::Num(n) => {
                            coef *= n;
                            has_coef = true;
                        }
                        c => rest.push(c),
                    }
                }
                // A single numeric leaf with a unit absorbs the coefficient.
                let numeric_unit: Vec<usize> = rest.iter().enumerate().filter(|(_, c)| c.numeric().is_some()).map(|(i, _)| i).collect();
                if numeric_unit.len() == 1 && rest.len() == 1 {
                    let c = &rest[0];
                    let (n, _) = c.numeric().unwrap_or((0.0, ""));
                    return c.with_value(n * coef);
                }
                if rest.is_empty() {
                    return Calc::Num(coef);
                }
                // A number times a sum of numeric values multiplies each term.
                if rest.len() == 1 && has_coef {
                    if let Calc::Sum(terms) = &rest[0] {
                        if terms.iter().all(|t| t.numeric().is_some()) {
                            return Calc::Sum(terms.iter().map(|t| t.with_value(t.numeric().map_or(0.0, |x| x.0) * coef)).collect()).simplify_in(p);
                        }
                    }
                }
                // A coefficient folds into the one numeric leaf with a unit,
                // and numeric factors come first.
                let mut out = Vec::new();
                if numeric_unit.len() == 1 {
                    let i = numeric_unit[0];
                    let leaf = rest.remove(i);
                    let (n, _) = leaf.numeric().unwrap_or((0.0, ""));
                    out.push(leaf.with_value(n * coef));
                } else if has_coef && coef != 1.0 || rest.iter().all(|c| matches!(c, Calc::Inv(_))) {
                    out.push(Calc::Num(coef));
                }
                out.extend(rest);
                if out.len() == 1 { out.pop().unwrap_or(Calc::Num(0.0)) } else { Calc::Prod(out) }
            }
            Calc::Func(name, args) if name == "calc-mix" => {
                // Zero weights drop out; one item of 100% is its value; all
                // numeric items of one unit fold.
                let mut pairs: Vec<(Calc, f64)> = args.chunks(2)
                    .map(|c| (c[0].clone().simplify_in(p).canonical(), match c.get(1) { Some(Calc::Num(w)) => *w, _ => 0.0 }))
                    .collect();
                if pairs.iter().all(|(_, w)| *w == 0.0) {
                    let first = pairs.swap_remove(0).0;
                    return Calc::Prod(vec![Calc::Num(0.0), first]).simplify_in(p);
                }
                pairs.retain(|(_, w)| *w != 0.0);
                let units: Vec<Option<String>> = pairs.iter().map(|(c, _)| c.numeric().map(|(_, u)| u.to_string())).collect();
                let same = units.iter().all(|u| u.is_some()) && units.windows(2).all(|w| w[0] == w[1])
                    && (p || units.first().cloned().flatten().as_deref() != Some("%"));
                if same || (pairs.len() == 1 && pairs[0].1 == 1.0) {
                    let sum = Calc::Sum(pairs.into_iter().map(|(c, w)| Calc::Prod(vec![Calc::Num(w), c])).collect());
                    return sum.simplify_in(p);
                }
                Calc::Func(name, pairs.into_iter().flat_map(|(c, w)| [c, Calc::Num(w)]).collect())
            }
            Calc::Func(name, args) => {
                let mut args: Vec<Calc> = args.into_iter().map(|a| a.simplify_in(p).canonical()).collect();
                let none = |c: &Calc| matches!(c, Calc::Key(k) if k == "none");
                // A `clamp()` without a lower or upper bound is a `max()` or
                // a `min()`.
                let name = if name == "clamp" && args.len() == 3 && (none(&args[0]) || none(&args[2])) {
                    let hi = args.pop().filter(|c| !none(c));
                    let lo = Some(args.remove(0)).filter(|c| !none(c));
                    let v = args.pop().unwrap_or(Calc::Num(0.0));
                    match (lo, hi) {
                        (None, None) => return v,
                        (Some(lo), None) => {
                            args = vec![lo, v];
                            "max".to_string()
                        }
                        (None, Some(hi)) => {
                            args = vec![v, hi];
                            "min".to_string()
                        }
                        (Some(lo), Some(hi)) => {
                            args = vec![lo, v, hi];
                            name
                        }
                    }
                } else {
                    name
                };
                if matches!(name.as_str(), "min" | "max") {
                    // Partially simplify: compare the numeric arguments of
                    // each unit among themselves.
                    let max = name == "max";
                    let mut out: Vec<Calc> = Vec::new();
                    for c in args {
                        if let Some((n, u)) = c.numeric().filter(|(_, u)| p || *u != "%") {
                            if let Some(e) = out.iter_mut().find(|e| e.numeric().is_some_and(|(_, eu)| eu == u)) {
                                let (m, _) = e.numeric().unwrap_or((0.0, ""));
                                let v = if n.is_nan() || m.is_nan() { f64::NAN } else if max { m.max(n) } else { m.min(n) };
                                *e = e.with_value(v);
                                continue;
                            }
                        }
                        out.push(c);
                    }
                    if out.len() == 1 {
                        return out.pop().unwrap_or(Calc::Num(0.0));
                    }
                    args = out;
                }
                let units: Vec<Option<String>> = args.iter().map(|a| a.numeric().map(|(_, u)| u.to_string())).collect();
                let all_numeric = units.iter().all(Option::is_some);
                let absolute = |u: &str| matches!(u, "" | "deg" | "px" | "s" | "hz" | "dppx");
                let same_unit = all_numeric && units.windows(2).all(|w| w[0] == w[1]);
                let node = Calc::Func(name.clone(), args);
                if !all_numeric {
                    return node;
                }
                let unit_of = |u: &str| -> Calc {
                    match u {
                        "" => Calc::Num(0.0),
                        "%" => Calc::Pct(0.0),
                        u => Calc::Dim(0.0, u.into()),
                    }
                };
                // (Percentages resolve like absolute values when all the
                // arguments are percentages.)
                let all_absolute = units.iter().all(|u| u.as_deref().is_some_and(absolute)) || (p && units.iter().all(|u| u.as_deref() == Some("%")));
                // Functions whose result has the unit of their arguments.
                let keeps_unit = matches!(name.as_str(), "min" | "max" | "clamp" | "hypot" | "abs" | "mod" | "rem") || name.starts_with("round");
                // Functions of one same unit fold without resolving it; others
                // need absolute units.
                let same_unit = same_unit && (p || units.first().cloned().flatten().as_deref() != Some("%"));
                if !(all_absolute || (same_unit && (keeps_unit || matches!(name.as_str(), "atan2" | "progress" | "progress-no-clamp")))) {
                    return node;
                }
                let value = if all_absolute {
                    node.eval(&|_| None, &|_, _| None)
                } else {
                    let Calc::Func(_, args) = &node else { return node };
                    Calc::Func(name.clone(), args.iter().map(|a| Calc::Num(a.numeric().map_or(0.0, |x| x.0))).collect()).eval(&|_| None, &|_, _| None)
                };
                let Some(v) = value else { return node };
                let unit = units.first().cloned().flatten().unwrap_or_default();
                match name.as_str() {
                    "random" => unit_of(units[1].as_deref().unwrap_or_default()).with_value(v),
                    "asin" | "acos" | "atan" | "atan2" => Calc::Dim(v, "deg".into()),
                    _ if keeps_unit => unit_of(&unit).with_value(v),
                    _ => Calc::Num(v),
                }
            }
            c => c,
        }
    }

    /// Serialize a simplified tree as the value of a math function.
    pub fn to_css(&self) -> String {
        match self {
            Calc::Func(..) => self.node_css(true),
            _ => format!("calc({})", self.node_css(true)),
        }
    }

    /// One standalone component such as the basis of calc-size(). Unlike
    /// a calc-sum argument, an arithmetic expression needs its wrapper.
    pub(crate) fn to_css_component(&self) -> String {
        match self {
            Self::Pct(n) | Self::Dim(n, _) | Self::Num(n) if n.is_finite() => self.to_css_bare(),
            Self::Key(_) => self.to_css_bare(),
            _ => self.to_css(),
        }
    }

    /// Serialize a simplified tree as an argument of a function (no
    /// `calc()` around a single value).
    pub fn to_css_bare(&self) -> String {
        self.node_css(true)
    }

    /// Serialize a simplified tree written as the math function `outer`:
    /// a `calc()` keeps wrapping a remaining function other than a
    /// comparison one.
    pub fn to_css_as(&self, outer: &str) -> String {
        match self {
            // (A lone tree-counting function needs no calc().)
            Calc::Key(k) if k.starts_with("sibling-") => k.clone(),
            Calc::Func(name, _) if outer.eq_ignore_ascii_case("calc") && !matches!(name.as_str(), "min" | "max" | "clamp") => {
                format!("calc({})", self.node_css(true))
            }
            _ => self.to_css(),
        }
    }

    /// The tree with each leaf replaced by `f(leaf)` when it gives one.
    pub fn map_leaves(&self, f: &dyn Fn(&Calc) -> Option<Calc>) -> Calc {
        match self {
            Calc::Sum(v) => Calc::Sum(v.iter().map(|c| c.map_leaves(f)).collect()),
            Calc::Prod(v) => Calc::Prod(v.iter().map(|c| c.map_leaves(f)).collect()),
            Calc::Func(n, v) => Calc::Func(n.clone(), v.iter().map(|c| c.map_leaves(f)).collect()),
            Calc::Neg(c) => Calc::Neg(Box::new(c.map_leaves(f))),
            Calc::Inv(c) => Calc::Inv(Box::new(c.map_leaves(f))),
            leaf => f(leaf).unwrap_or_else(|| leaf.clone()),
        }
    }

    /// Whether a percentage appears anywhere in the tree.
    pub fn has_percentage(&self) -> bool {
        match self {
            Calc::Pct(_) => true,
            Calc::Sum(v) | Calc::Prod(v) | Calc::Func(_, v) => v.iter().any(Calc::has_percentage),
            Calc::Neg(c) | Calc::Inv(c) => c.has_percentage(),
            _ => false,
        }
    }

    fn node_css(&self, top: bool) -> String {
        // Infinite and NaN dimensions serialize as a product with 1 unit.
        let special = |n: f64, unit: &str| -> String {
            let s = format!("{} * 1{unit}", fmt_number(n));
            if top { s } else { format!("({s})") }
        };
        match self {
            Calc::Num(n) => fmt_number(*n),
            Calc::Pct(n) if !n.is_finite() => special(*n, "%"),
            Calc::Pct(n) => format!("{}%", fmt_number(*n)),
            Calc::Dim(n, u) if !n.is_finite() => special(*n, u),
            // (A negative zero keeps its sign: 1 / sign(-0em) is -infinity.)
            Calc::Dim(n, u) if *n == 0.0 && n.is_sign_negative() => format!("-0{u}"),
            Calc::Dim(n, u) => format!("{}{u}", fmt_number(*n)),
            Calc::Key(k) => k.clone(),
            Calc::Sum(v) => {
                let mut s = String::new();
                for (i, c) in v.iter().enumerate() {
                    if i == 0 {
                        s.push_str(&c.node_css(false));
                        continue;
                    }
                    match c {
                        Calc::Neg(inner) => {
                            s.push_str(" - ");
                            s.push_str(&inner.node_css(false));
                        }
                        c if c.numeric().is_some_and(|(n, _)| n < 0.0) => {
                            s.push_str(" - ");
                            s.push_str(&c.with_value(-c.numeric().map_or(0.0, |x| x.0)).node_css(false));
                        }
                        c => {
                            s.push_str(" + ");
                            s.push_str(&c.node_css(false));
                        }
                    }
                }
                if top { s } else { format!("({s})") }
            }
            Calc::Prod(v) => {
                let mut s = String::new();
                for (i, c) in v.iter().enumerate() {
                    match c {
                        Calc::Inv(inner) => {
                            if i == 0 {
                                s.push('1');
                            }
                            s.push_str(" / ");
                            s.push_str(&inner.node_css(false));
                        }
                        c => {
                            if i != 0 {
                                s.push_str(" * ");
                            }
                            s.push_str(&c.node_css(false));
                        }
                    }
                }
                if top { s } else { format!("({s})") }
            }
            Calc::Neg(c) => format!("(-1 * {})", c.node_css(false)),
            Calc::Inv(c) => format!("(1 / {})", c.node_css(false)),
            Calc::Func(name, args) => {
                let args: Vec<String> = args.iter().map(|a| a.node_css(true)).collect();
                match name.as_str() {
                    "random" => format!("random(fixed {})", args.join(", ")),
                    "round-up" => format!("round(up, {})", args.join(", ")),
                    "round-down" => format!("round(down, {})", args.join(", ")),
                    "round-to-zero" => format!("round(to-zero, {})", args.join(", ")),
                    "progress-no-clamp" => format!("progress(no-clamp {})", args.join(", ")),
                    "calc-mix" => {
                        let items: Vec<String> = args.chunks(2).map(|p| format!("{} {}%", p[0], p.get(1).map_or("0".to_string(), |w| fmt_number(w.parse::<f64>().unwrap_or(0.0) * 100.0)))).collect();
                        format!("calc-mix({})", items.join(", "))
                    }
                    n => format!("{n}({})", args.join(", ")),
                }
            }
        }
    }
}

/// CSS Values 5 section 9.3. A step introduces a discrete uniform
/// distribution including the last multiple, even when it is the maximum.
pub(crate) fn draw(r: f64, min: f64, max: f64, step: Option<f64>) -> f64 {
    if min.is_nan() || max.is_nan() || step.is_some_and(f64::is_nan) { return f64::NAN; }
    if max <= min || !min.is_finite() { return min; }
    let span = max - min;
    if !span.is_finite() { return f64::NAN; }
    if let Some(step) = step.filter(|s| *s > 0.0 && (span / *s).is_finite()) {
        if step.is_infinite() { return min; }
        let epsilon = (step / 1000.0).max(f64::from_bits(1));
        let mut last = (span / step).floor();
        if (min + (last + 1.0) * step - max).abs() <= epsilon {
            last += 1.0;
        }
        let i = (r * (last + 1.0)).floor().min(last);
        let value = min + i * step;
        if i == last && (value - max).abs() <= epsilon { return max; }
        return value;
    }
    min + r * span
}

/// `mod()` (`floor`) and `rem()` with the special cases of CSS Values 4
/// §10.4.
fn modulo(floor: bool, x: f64, y: f64) -> f64 {
    if y == 0.0 || x.is_infinite() || x.is_nan() || y.is_nan() {
        f64::NAN
    } else if y.is_infinite() {
        if !floor || x == 0.0 || x.is_sign_negative() == y.is_sign_negative() { x } else { f64::NAN }
    } else if floor {
        let r = x - y * (x / y).floor();
        // The result takes the sign of the divisor (zero included).
        if r == 0.0 { 0.0_f64.copysign(y) } else { r }
    } else {
        let r = x % y;
        if r == 0.0 { 0.0_f64.copysign(x) } else { r }
    }
}

/// `round()` with a strategy name (`round`, `round-up`, ...) and its
/// infinite and zero cases (CSS Values 4 §10.4.1).
fn round(strategy: &str, x: f64, step: f64) -> f64 {
    if step == 0.0 || x.is_nan() || step.is_nan() || (x.is_infinite() && step.is_infinite()) {
        return f64::NAN;
    }
    if x.is_infinite() {
        return x;
    }
    if step.is_infinite() {
        return match strategy {
            "round-up" if x > 0.0 => f64::INFINITY,
            "round-down" if x < 0.0 => f64::NEG_INFINITY,
            _ => 0.0_f64.copysign(x),
        };
    }
    let step = step.abs();
    let q = x / step;
    let r = match strategy {
        "round-up" => q.ceil(),
        "round-down" => q.floor(),
        "round-to-zero" => q.trunc(),
        // Halfway values round up (towards +infinity).
        _ => {
            let lo = q.floor();
            if q - lo >= 0.5 { lo + 1.0 } else { lo }
        }
    };
    // Keep the sign of zero results.
    let v = r * step;
    if v == 0.0 { 0.0_f64.copysign(x) } else { v }
}

/// A number as CSS serializes it: up to six decimals, no exponent.
pub fn fmt_number(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "infinity".into() } else { "-infinity".into() };
    }
    let r = (n * 1e6).round() / 1e6;
    if r == 0.0 {
        return "0".into();
    }
    let s = format!("{r:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_css::Tokenizer;

    fn css(s: &str, keys: &[&str]) -> String {
        let t = Tokenizer::tokenize(s);
        parse(&t, keys).unwrap().simplify().to_css()
    }

    #[test]
    fn simplified_serialization() {
        assert_eq!(css("calc(r)", &["r"]), "calc(r)");
        // The sign of a zero dimension survives: sign(-0em) is -0.
        assert!(css("calc(1 / sign(-0em))", &[]).contains("-0em"));
        assert_eq!(css("calc(g * 2)", &["g"]), "calc(2 * g)");
        assert_eq!(css("calc(r * .5)", &["r"]), "calc(0.5 * r)");
        assert_eq!(css("calc(g * .5 + g * .5)", &["g"]), "calc((0.5 * g) + (0.5 * g))");
        assert_eq!(css("calc(l - 20)", &["l"]), "calc(-20 + l)");
        assert_eq!(css("calc(a / 3)", &["a"]), "calc(0.333333 * a)");
        assert_eq!(css("calc(1 / l)", &["l"]), "calc(1 / l)");
        assert_eq!(css("calc(50 * 3)", &[]), "calc(150)");
        assert_eq!(css("calc(0.5 - 1)", &[]), "calc(-0.5)");
        assert_eq!(css("calc(-150% / 3)", &[]), "calc(-50%)");
        assert_eq!(css("calc(0 / 0)", &[]), "calc(NaN)");
        assert_eq!(css("clamp(50%, 80%, 70%)", &[]), "calc(70%)");
        assert_eq!(css("min(0.5, 0)", &[]), "calc(0)");
        assert_eq!(css("calc(50 + (sign(1em - 10px) * 10))", &[]), "calc(50 + (10 * sign(1em - 10px)))");
        assert!(parse(&Tokenizer::tokenize("calc(r + 1%)"), &["r"]).is_none());
        assert!(parse(&Tokenizer::tokenize("calc(r+1)"), &["r"]).is_none());
    }

    #[test]
    fn evaluation() {
        let t = Tokenizer::tokenize("calc((sin(l * (50rad / 50)) + 1) * 50)");
        let c = parse(&t, &["l"]).unwrap();
        let v = c.eval(&|_| Some(50.0), &|_, _| None).unwrap();
        assert!((v - ((50f64).sin() + 1.0) * 50.0).abs() < 1e-9);
    }
}


/// `pow()`: NaN when either side is, and for the indeterminate forms
/// `±1 ** ±infinity` (CSS Values 4 §10.3), where IEEE says 1.
pub(crate) fn css_pow(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() || (a.abs() == 1.0 && b.is_infinite()) { f64::NAN } else { a.powf(b) }
}

/// `log(a, base)`: NaN for base 1, and never -0.
pub(crate) fn css_log(a: f64, base: f64) -> f64 {
    if base == 1.0 { f64::NAN } else { a.ln() / base.ln() + 0.0 }
}
