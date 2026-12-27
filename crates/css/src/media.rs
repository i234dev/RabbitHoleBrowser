//! Media queries (Media Queries Level 4 and 5): parsing into a condition
//! tree, three-valued evaluation, and serialization.
//!
//! A query list is a comma separated list of queries. A query that does not
//! parse is replaced by `not all`; a feature that does not parse inside
//! parentheses is a `<general-enclosed>` and evaluates to unknown, which
//! counts as false once it reaches the top of a query.

use crate::tokenizer::Token;
use crate::MediaEnv;

/// Simplified media query list: a disjunction of queries. An empty list
/// matches everything.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaQuery {
    pub alternatives: Vec<MediaAlternative>,
}

/// One query of a list: `[not|only] <type> [and <condition>]` or a bare
/// `<condition>`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaAlternative {
    /// A leading `not` of the type form.
    pub negated: bool,
    pub only: bool,
    /// `screen`, `all`, `print`, ... (None for the bare condition form).
    pub media_type: Option<String>,
    pub condition: Option<MediaCondition>,
    /// The query did not parse: it serializes as `not all` and never
    /// matches.
    pub invalid: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MediaCondition {
    Feature(MediaFeature),
    /// `( <media-condition> )`
    Paren(Box<MediaCondition>),
    Not(Box<MediaCondition>),
    And(Vec<MediaCondition>),
    Or(Vec<MediaCondition>),
    /// `<general-enclosed>`: always unknown. Holds its serialization.
    Enclosed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaOp {
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
}

impl MediaOp {
    fn text(self) -> &'static str {
        match self {
            MediaOp::Eq => "=",
            MediaOp::Lt => "<",
            MediaOp::Le => "<=",
            MediaOp::Gt => ">",
            MediaOp::Ge => ">=",
        }
    }
    fn flip(self) -> MediaOp {
        match self {
            MediaOp::Eq => MediaOp::Eq,
            MediaOp::Lt => MediaOp::Gt,
            MediaOp::Le => MediaOp::Ge,
            MediaOp::Gt => MediaOp::Lt,
            MediaOp::Ge => MediaOp::Le,
        }
    }
    fn holds(self, ord: std::cmp::Ordering) -> bool {
        use std::cmp::Ordering::*;
        match self {
            MediaOp::Eq => ord == Equal,
            MediaOp::Lt => ord == Less,
            MediaOp::Le => ord != Greater,
            MediaOp::Gt => ord == Greater,
            MediaOp::Ge => ord != Less,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaPrefix {
    None,
    Min,
    Max,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaFeature {
    /// Feature name without any `min-` / `max-` prefix, lowercase.
    pub name: String,
    pub prefix: MediaPrefix,
    pub test: FeatureTest,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FeatureTest {
    /// `(name)`
    Boolean,
    /// `(name: value)`
    Plain(MediaValue),
    /// `(value op name)`, `(name op value)` or `(value op name op value)`.
    Range { left: Option<(MediaValue, MediaOp)>, right: Option<(MediaOp, MediaValue)> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum MediaValue {
    /// A length with its unit (resolved against the environment).
    Length(f64, String),
    Number(f64),
    /// `a / b`; the flag is whether the slash was written.
    Ratio(f64, f64, bool),
    /// Resolution in dppx, with its source text (empty when folded).
    Resolution(f64, String),
    Ident(String),
    /// The result of a math function, serialized as `calc(<value><unit>)`.
    Folded(Box<MediaValue>),
    /// A math function over viewport-relative lengths: folded when matched.
    Math(Vec<Token>),
}

/// Result of evaluating a condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tri {
    True,
    False,
    Unknown,
}

impl Tri {
    fn from(b: bool) -> Tri {
        if b {
            Tri::True
        } else {
            Tri::False
        }
    }
    fn not(self) -> Tri {
        match self {
            Tri::True => Tri::False,
            Tri::False => Tri::True,
            Tri::Unknown => Tri::Unknown,
        }
    }
    fn and(self, o: Tri) -> Tri {
        match (self, o) {
            (Tri::False, _) | (_, Tri::False) => Tri::False,
            (Tri::Unknown, _) | (_, Tri::Unknown) => Tri::Unknown,
            _ => Tri::True,
        }
    }
    fn or(self, o: Tri) -> Tri {
        match (self, o) {
            (Tri::True, _) | (_, Tri::True) => Tri::True,
            (Tri::Unknown, _) | (_, Tri::Unknown) => Tri::Unknown,
            _ => Tri::False,
        }
    }
}

rabbithole_tls::thread_local! {
    static DEVICE_SIZE: std::cell::Cell<Option<(f32, f32)>> = const { std::cell::Cell::new(None) };
    static DEVICE_PIXEL_RATIO: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

/// The device pixel ratio of the display the page is on (`resolution`,
/// `-webkit-device-pixel-ratio`), set by the embedder. Frames share it.
/// Non-finite or non-positive values mean 1.
pub fn set_device_pixel_ratio(dpr: f32) {
    DEVICE_PIXEL_RATIO.with(|d| d.set(if dpr.is_finite() && dpr > 0.0 { dpr } else { 1.0 }));
}

/// See [`set_device_pixel_ratio`]; 1 by default.
pub fn device_pixel_ratio() -> f32 {
    DEVICE_PIXEL_RATIO.with(|d| d.get())
}

rabbithole_tls::thread_local! {
    static COLOR_SCHEME: std::cell::Cell<ColorScheme> = const { std::cell::Cell::new(ColorScheme { prefers_dark: false, page_dark: false }) };
}

/// The color scheme a document is styled with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ColorScheme {
    /// The reader prefers dark (`prefers-color-scheme`). For an embedded
    /// document this is the used scheme of the element that embeds it.
    pub prefers_dark: bool,
    /// What `color-scheme: normal` means in the document: dark when its
    /// `<meta name=color-scheme>` leads there.
    pub page_dark: bool,
}

impl ColorScheme {
    pub fn new(prefers_dark: bool, meta: Option<&str>) -> ColorScheme {
        ColorScheme { prefers_dark, page_dark: meta.is_some_and(|names| used_dark(names.split_ascii_whitespace(), prefers_dark)) }
    }
}

/// Whether an element supporting the schemes `names` uses the dark one: when
/// it is preferred, or the only one of the two there is.
pub fn used_dark<'a>(names: impl Iterator<Item = &'a str>, prefers_dark: bool) -> bool {
    let (mut light, mut dark) = (false, false);
    for name in names {
        light |= name.eq_ignore_ascii_case("light");
        dark |= name.eq_ignore_ascii_case("dark");
    }
    dark && (prefers_dark || !light)
}

/// Set the scheme of the document whose rules are evaluated next. Light by
/// default.
pub fn set_color_scheme(scheme: ColorScheme) {
    COLOR_SCHEME.with(|s| s.set(scheme));
}

/// See [`set_color_scheme`].
pub fn color_scheme() -> ColorScheme {
    COLOR_SCHEME.with(|s| s.get())
}

/// The size of the screen the page is on (`device-width`, `device-height`
/// and `device-aspect-ratio`), set by the embedder from the top-level
/// viewport. Frames share it; without it the viewport stands for the
/// screen.
pub fn set_device_size(size: Option<(f32, f32)>) {
    DEVICE_SIZE.with(|d| d.set(size));
}

fn device_size(env: &MediaEnv) -> (f64, f64) {
    let (w, h) = DEVICE_SIZE.with(|d| d.get()).unwrap_or((env.width, env.height));
    (f64::from(w), f64::from(h))
}

// ---------------------------------------------------------------- features

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Length,
    Ratio,
    Resolution,
    Integer,
    Number,
    /// Keyword feature; carries the allowed values.
    Discrete,
}

struct FeatureInfo {
    class: Class,
    /// Accepts the range syntax and the `min-` / `max-` prefixes.
    range: bool,
    /// Keywords of a discrete feature, and the one that holds here.
    values: &'static [&'static str],
    current: &'static str,
}

const NO_VALUES: &[&str] = &[];

fn feature_info(name: &str) -> Option<FeatureInfo> {
    let r = |class| FeatureInfo { class, range: true, values: NO_VALUES, current: "" };
    let d = |values: &'static [&'static str], current: &'static str| FeatureInfo { class: Class::Discrete, range: false, values, current };
    // A touch screen on Android, a mouse elsewhere.
    let touch = cfg!(target_os = "android");
    Some(match name {
        "width" | "height" | "device-width" | "device-height" => r(Class::Length),
        "aspect-ratio" | "device-aspect-ratio" => r(Class::Ratio),
        "resolution" => r(Class::Resolution),
        "color" | "color-index" | "monochrome" => r(Class::Integer),
        "-webkit-device-pixel-ratio" => r(Class::Number),
        "grid" => FeatureInfo { class: Class::Integer, range: false, values: NO_VALUES, current: "" },
        "orientation" => d(&["portrait", "landscape"], ""),
        "scan" => d(&["interlace", "progressive"], "none"),
        "update" => d(&["none", "slow", "fast"], "fast"),
        "overflow-block" => d(&["none", "scroll", "paged"], "scroll"),
        "overflow-inline" => d(&["none", "scroll"], "scroll"),
        "hover" | "any-hover" => d(&["none", "hover"], if touch { "none" } else { "hover" }),
        "pointer" | "any-pointer" => d(&["none", "coarse", "fine"], if touch { "coarse" } else { "fine" }),
        "color-gamut" | "video-color-gamut" => d(&["srgb", "p3", "rec2020"], "srgb"),
        "dynamic-range" | "video-dynamic-range" => d(&["standard", "high"], "standard"),
        "display-mode" => d(&["fullscreen", "standalone", "minimal-ui", "browser", "picture-in-picture", "window-controls-overlay", "tabbed", "unframed"], "browser"),
        "display-state" => d(&["fullscreen", "maximized", "minimized", "normal"], "normal"),
        "navigation-controls" => d(&["none", "back-button"], "none"),
        "resizable" => d(&["true", "false"], "true"),
        "prefers-color-scheme" => d(&["light", "dark"], if color_scheme().prefers_dark { "dark" } else { "light" }),
        "prefers-reduced-motion" | "prefers-reduced-data" | "prefers-reduced-transparency" => d(&["no-preference", "reduce"], "no-preference"),
        "prefers-contrast" => d(&["no-preference", "more", "less", "custom"], "no-preference"),
        "forced-colors" => d(&["none", "active"], "none"),
        "inverted-colors" => d(&["none", "inverted"], "none"),
        "scripting" => d(&["none", "initial-only", "enabled"], "enabled"),
        "device-posture" => d(&["continuous", "folded"], "continuous"),
        _ => return None,
    })
}

/// Split `min-width` into its prefix and base name; `None` when the name is
/// not a feature that takes prefixes.
fn split_prefix(name: &str) -> (MediaPrefix, String) {
    if let Some(rest) = name.strip_prefix("-webkit-min-") {
        return (MediaPrefix::Min, format!("-webkit-{rest}"));
    }
    if let Some(rest) = name.strip_prefix("-webkit-max-") {
        return (MediaPrefix::Max, format!("-webkit-{rest}"));
    }
    if let Some(rest) = name.strip_prefix("min-") {
        return (MediaPrefix::Min, rest.to_string());
    }
    if let Some(rest) = name.strip_prefix("max-") {
        return (MediaPrefix::Max, rest.to_string());
    }
    (MediaPrefix::None, name.to_string())
}

// ------------------------------------------------------------------ units

fn length_px(v: f64, unit: &str, env: &MediaEnv) -> Option<f64> {
    let u = unit.to_ascii_lowercase();
    Some(match u.as_str() {
        "px" => v,
        "em" | "rem" => v * 16.0,
        "ex" | "rex" | "ch" | "rch" => v * 8.0,
        "ic" | "ric" => v * 16.0,
        "cap" | "rcap" => v * 11.0,
        "lh" | "rlh" => v * 18.0,
        "cm" => v * 96.0 / 2.54,
        "mm" => v * 96.0 / 25.4,
        "q" => v * 96.0 / 101.6,
        "in" => v * 96.0,
        "pt" => v * 96.0 / 72.0,
        "pc" => v * 16.0,
        "vw" | "svw" | "lvw" | "dvw" | "vi" | "svi" | "lvi" | "dvi" | "cqw" | "cqi" => v * f64::from(env.width) / 100.0,
        "vh" | "svh" | "lvh" | "dvh" | "vb" | "svb" | "lvb" | "dvb" | "cqh" | "cqb" => v * f64::from(env.height) / 100.0,
        "vmin" | "svmin" | "lvmin" | "dvmin" | "cqmin" => v * f64::from(env.width.min(env.height)) / 100.0,
        "vmax" | "svmax" | "lvmax" | "dvmax" | "cqmax" => v * f64::from(env.width.max(env.height)) / 100.0,
        _ => return None,
    })
}

fn is_viewport_unit(u: &str) -> bool {
    let u = u.to_ascii_lowercase();
    let u = u.as_str();
    let u = u.strip_prefix(['s', 'l', 'd']).filter(|r| r.starts_with('v')).unwrap_or(u);
    matches!(u, "vw" | "vh" | "vi" | "vb" | "vmin" | "vmax") || u.starts_with("cq")
}

/// A unit that needs no environment.
fn fixed_length_px(v: f64, unit: &str) -> Option<f64> {
    if is_viewport_unit(unit) {
        return None;
    }
    length_px(v, unit, &MediaEnv { width: 0.0, height: 0.0, screen: true, scripting: true })
}

fn resolution_dppx(v: f64, unit: &str) -> Option<f64> {
    match unit.to_ascii_lowercase().as_str() {
        "dppx" | "x" => Some(v),
        "dpi" => Some(v / 96.0),
        "dpcm" => Some(v * 2.54 / 96.0),
        _ => None,
    }
}

// ------------------------------------------------------------------- math

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Num,
    Len,
    Res,
    /// A product or quotient of dimensions that is none of the above
    /// (`1px * 1em`): the exponents of the length and the resolution
    /// (CSS Values 4 §10.9.2, type checking). Only usable as an
    /// intermediate; dividing it back gives `Len` again.
    Mixed(i8, i8),
}

impl Kind {
    fn exponents(self) -> (i8, i8) {
        match self {
            Kind::Num => (0, 0),
            Kind::Len => (1, 0),
            Kind::Res => (0, 1),
            Kind::Mixed(l, r) => (l, r),
        }
    }

    fn of(len: i8, res: i8) -> Kind {
        match (len, res) {
            (0, 0) => Kind::Num,
            (1, 0) => Kind::Len,
            (0, 1) => Kind::Res,
            (l, r) => Kind::Mixed(l, r),
        }
    }
}

type Quantity = (f64, Kind);

fn math_function(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "calc" | "min" | "max" | "clamp" | "abs" | "sign" | "-webkit-calc")
}

fn math_unit(t: &[&Token], pos: &mut usize, env: Option<&MediaEnv>) -> Option<Quantity> {
    match *t.get(*pos)? {
        Token::Number(v, _) => {
            *pos += 1;
            Some((f64::from(*v), Kind::Num))
        }
        Token::Dimension(v, u) => {
            *pos += 1;
            let px = match env {
                Some(env) if is_viewport_unit(u) => length_px(f64::from(*v), u, env),
                _ => fixed_length_px(f64::from(*v), u),
            };
            if let Some(px) = px {
                Some((px, Kind::Len))
            } else {
                resolution_dppx(f64::from(*v), u).map(|r| (r, Kind::Res))
            }
        }
        Token::Ident(n) => {
            *pos += 1;
            match n.to_ascii_lowercase().as_str() {
                "pi" => Some((std::f64::consts::PI, Kind::Num)),
                "e" => Some((std::f64::consts::E, Kind::Num)),
                _ => None,
            }
        }
        Token::OpenParen => {
            *pos += 1;
            let r = math_sum(t, pos, env)?;
            (matches!(t.get(*pos), Some(Token::CloseParen))).then(|| *pos += 1)?;
            Some(r)
        }
        Token::Function(f) => {
            let f = f.to_ascii_lowercase();
            *pos += 1;
            let mut args = vec![math_sum(t, pos, env)?];
            while matches!(t.get(*pos), Some(Token::Comma)) {
                *pos += 1;
                args.push(math_sum(t, pos, env)?);
            }
            (matches!(t.get(*pos), Some(Token::CloseParen))).then(|| *pos += 1)?;
            let kind = args[0].1;
            if args.iter().any(|a| a.1 != kind) {
                return None;
            }
            let v = match (f.as_str(), args.as_slice()) {
                ("calc" | "-webkit-calc", [a]) => a.0,
                ("min", _) => args.iter().map(|a| a.0).fold(f64::INFINITY, f64::min),
                ("max", _) => args.iter().map(|a| a.0).fold(f64::NEG_INFINITY, f64::max),
                ("clamp", [lo, v, hi]) => v.0.min(hi.0).max(lo.0),
                ("abs", [a]) => a.0.abs(),
                ("sign", [a]) => {
                    return Some((if a.0 > 0.0 { 1.0 } else if a.0 < 0.0 { -1.0 } else { a.0 }, Kind::Num));
                }
                _ => return None,
            };
            Some((v, kind))
        }
        _ => None,
    }
}

fn math_sum(t: &[&Token], pos: &mut usize, env: Option<&MediaEnv>) -> Option<Quantity> {
    let mut acc = math_product(t, pos, env)?;
    while let Some(Token::Delim(op @ ('+' | '-'))) = t.get(*pos).map(|t| *t) {
        *pos += 1;
        let r = math_product(t, pos, env)?;
        if r.1 != acc.1 {
            return None;
        }
        acc.0 = if *op == '+' { acc.0 + r.0 } else { acc.0 - r.0 };
    }
    Some(acc)
}

fn math_product(t: &[&Token], pos: &mut usize, env: Option<&MediaEnv>) -> Option<Quantity> {
    let mut acc = math_unit(t, pos, env)?;
    while let Some(Token::Delim(op @ ('*' | '/'))) = t.get(*pos).map(|t| *t) {
        *pos += 1;
        let r = math_unit(t, pos, env)?;
        let ((al, ar), (rl, rr)) = (acc.1.exponents(), r.1.exponents());
        // Dimensions multiply (exponents add) and divide (exponents subtract).
        acc = match *op {
            '*' => (acc.0 * r.0, Kind::of(al.checked_add(rl)?, ar.checked_add(rr)?)),
            '/' if r.0 != 0.0 => (acc.0 / r.0, Kind::of(al.checked_sub(rl)?, ar.checked_sub(rr)?)),
            _ => return None,
        };
    }
    Some(acc)
}

/// A whole token run that is one math function: its folded value.
fn fold_math(toks: &[&Token], env: Option<&MediaEnv>) -> Option<Quantity> {
    if !matches!(toks.first(), Some(Token::Function(f)) if math_function(f)) {
        return None;
    }
    let mut pos = 0;
    let q = math_unit(toks, &mut pos, env)?;
    (pos == toks.len()).then_some(q)
}

// ----------------------------------------------------------- serialization

pub(crate) fn fmt_num(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        // Shortest representation that round-trips through f32, which is
        // what the tokenizer stores.
        let s = format!("{}", v as f32);
        s
    }
}

impl MediaValue {
    fn text(&self) -> String {
        match self {
            MediaValue::Length(v, u) => format!("{}{}", fmt_num(*v), u),
            MediaValue::Number(v) => fmt_num(*v),
            MediaValue::Ratio(a, _, false) => fmt_num(*a),
            MediaValue::Ratio(a, b, true) => format!("{} / {}", fmt_num(*a), fmt_num(*b)),
            MediaValue::Resolution(r, t) if t.is_empty() => format!("{}dppx", fmt_num(*r)),
            MediaValue::Resolution(_, t) => t.clone(),
            MediaValue::Ident(s) => s.clone(),
            MediaValue::Math(toks) => serialize_tokens(toks),
            MediaValue::Folded(inner) => match &**inner {
                MediaValue::Length(v, _) => format!("calc({}px)", fmt_num(*v)),
                other => format!("calc({})", other.text()),
            },
        }
    }
}

/// CSSOM "serialize an identifier".
pub fn escape_ident(s: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == '\0' {
            out.push('\u{fffd}');
        } else if (c as u32) < 0x20 || c as u32 == 0x7f || (i == 0 && c.is_ascii_digit()) || (i == 1 && c.is_ascii_digit() && chars[0] == '-') {
            out.push_str(&format!("\\{:x} ", c as u32));
        } else if i == 0 && c == '-' && chars.len() == 1 {
            out.push_str("\\-");
        } else if c.is_ascii_alphanumeric() || c == '-' || c == '_' || (c as u32) >= 0x80 {
            out.push(c);
        } else {
            out.push('\\');
            out.push(c);
        }
    }
    out
}

fn serialize_tokens(toks: &[Token]) -> String {
    let mut out = String::new();
    let mut prev_ws = true;
    for t in toks {
        match t {
            Token::Whitespace => {
                if !prev_ws {
                    out.push(' ');
                }
                prev_ws = true;
                continue;
            }
            Token::Ident(s) => out.push_str(&escape_ident(s)),
            Token::Function(s) => {
                out.push_str(&escape_ident(s));
                out.push('(');
            }
            Token::AtKeyword(s) => {
                out.push('@');
                out.push_str(s);
            }
            Token::Hash(s) | Token::HashUnrestricted(s) => {
                out.push('#');
                out.push_str(s);
            }
            Token::String(s) => {
                out.push('"');
                out.push_str(&s.replace('\\', "\\\\").replace('"', "\\\""));
                out.push('"');
            }
            Token::Url(s) => out.push_str(&format!("url({s})")),
            Token::Number(n, _) => out.push_str(&fmt_num(f64::from(*n))),
            Token::Percentage(n) => {
                out.push_str(&fmt_num(f64::from(*n)));
                out.push('%');
            }
            Token::Dimension(n, u) => {
                out.push_str(&fmt_num(f64::from(*n)));
                out.push_str(u);
            }
            Token::Colon => out.push(':'),
            Token::Semicolon => out.push(';'),
            Token::Comma => out.push(','),
            Token::OpenBracket => out.push('['),
            Token::CloseBracket => out.push(']'),
            Token::OpenParen => out.push('('),
            Token::CloseParen => out.push(')'),
            Token::OpenBrace => out.push('{'),
            Token::CloseBrace => out.push('}'),
            Token::Delim(c) => out.push(*c),
            Token::BadString | Token::BadUrl => {}
            Token::Cdo => out.push_str("<!--"),
            Token::Cdc => out.push_str("-->"),
        }
        prev_ws = false;
        // A colon is followed by a space.
        if matches!(t, Token::Colon) {
            out.push(' ');
            prev_ws = true;
        }
    }
    out.trim_end().to_string()
}

impl MediaFeature {
    fn full_name(&self) -> String {
        match self.prefix {
            MediaPrefix::None => self.name.clone(),
            MediaPrefix::Min => match self.name.strip_prefix("-webkit-") {
                Some(rest) => format!("-webkit-min-{rest}"),
                None => format!("min-{}", self.name),
            },
            MediaPrefix::Max => match self.name.strip_prefix("-webkit-") {
                Some(rest) => format!("-webkit-max-{rest}"),
                None => format!("max-{}", self.name),
            },
        }
    }

    fn serialize(&self) -> String {
        let name = self.full_name();
        match &self.test {
            FeatureTest::Boolean => format!("({name})"),
            FeatureTest::Plain(v) => format!("({name}: {})", v.text()),
            FeatureTest::Range { left, right } => {
                let mut s = String::from("(");
                if let Some((v, op)) = left {
                    s.push_str(&format!("{} {} ", v.text(), op.text()));
                }
                s.push_str(&name);
                if let Some((op, v)) = right {
                    s.push_str(&format!(" {} {}", op.text(), v.text()));
                }
                s.push(')');
                s
            }
        }
    }
}

impl MediaCondition {
    fn serialize(&self) -> String {
        match self {
            MediaCondition::Feature(f) => f.serialize(),
            MediaCondition::Paren(c) => format!("({})", c.serialize()),
            MediaCondition::Not(c) => format!("not {}", c.serialize()),
            MediaCondition::And(v) => v.iter().map(|c| c.serialize()).collect::<Vec<_>>().join(" and "),
            MediaCondition::Or(v) => v.iter().map(|c| c.serialize()).collect::<Vec<_>>().join(" or "),
            MediaCondition::Enclosed(s) => s.clone(),
        }
    }
}

impl MediaAlternative {
    fn serialize(&self) -> String {
        if self.invalid {
            return "not all".to_string();
        }
        let mut s = String::new();
        if let Some(t) = &self.media_type {
            if self.negated {
                s.push_str("not ");
            } else if self.only {
                s.push_str("only ");
            }
            // CSSOM "serialize a media query": `all and` is left out.
            let omit = !self.negated && !self.only && t.eq_ignore_ascii_case("all") && self.condition.is_some();
            if !omit {
                s.push_str(&escape_ident(t));
            }
            if let Some(c) = &self.condition {
                if !omit {
                    s.push_str(" and ");
                }
                s.push_str(&c.serialize());
            }
        } else if let Some(c) = &self.condition {
            s.push_str(&c.serialize());
        }
        s
    }
}

impl MediaQuery {
    pub fn always() -> Self {
        MediaQuery { alternatives: vec![] }
    }

    /// The serialization of the list (CSSOM `MediaList.mediaText`).
    pub fn serialize(&self) -> String {
        self.alternatives.iter().map(|a| a.serialize()).collect::<Vec<_>>().join(", ")
    }

    /// Each query of the list, serialized.
    pub fn serialize_each(&self) -> Vec<String> {
        self.alternatives.iter().map(|a| a.serialize()).collect()
    }

    /// Evaluate at the display's device pixel ratio ([`device_pixel_ratio`]).
    pub fn evaluate(&self, env: &MediaEnv) -> bool {
        self.evaluate_dpr(env, device_pixel_ratio())
    }

    /// Evaluate on a display of `dpr` device pixels per CSS pixel.
    pub fn evaluate_dpr(&self, env: &MediaEnv, dpr: f32) -> bool {
        if self.alternatives.is_empty() {
            return true;
        }
        self.alternatives.iter().any(|a| a.evaluate(env, f64::from(dpr)) == Tri::True)
    }
}

// -------------------------------------------------------------- evaluation

impl MediaAlternative {
    fn evaluate(&self, env: &MediaEnv, dpr: f64) -> Tri {
        if self.invalid {
            return Tri::False;
        }
        let type_ok = match self.media_type.as_deref() {
            None | Some("all") => true,
            Some("screen") => env.screen,
            Some("print") => !env.screen,
            Some(_) => false,
        };
        let mut r = Tri::from(type_ok);
        if let Some(c) = &self.condition {
            r = r.and(c.evaluate(env, dpr));
        }
        if self.negated {
            r.not()
        } else {
            r
        }
    }
}

impl MediaCondition {
    fn evaluate(&self, env: &MediaEnv, dpr: f64) -> Tri {
        match self {
            MediaCondition::Feature(f) => f.evaluate(env, dpr),
            MediaCondition::Paren(c) => c.evaluate(env, dpr),
            MediaCondition::Not(c) => c.evaluate(env, dpr).not(),
            MediaCondition::And(v) => v.iter().fold(Tri::True, |a, c| a.and(c.evaluate(env, dpr))),
            MediaCondition::Or(v) => v.iter().fold(Tri::False, |a, c| a.or(c.evaluate(env, dpr))),
            MediaCondition::Enclosed(_) => Tri::Unknown,
        }
    }
}

/// The current value of a range feature.
enum Actual {
    Length(f64),
    Ratio(f64, f64),
    Resolution(f64),
    Number(f64),
}

impl MediaFeature {
    fn actual(&self, env: &MediaEnv, dpr: f64) -> Option<Actual> {
        let (w, h) = (f64::from(env.width), f64::from(env.height));
        Some(match self.name.as_str() {
            "width" => Actual::Length(w),
            "height" => Actual::Length(h),
            "aspect-ratio" => Actual::Ratio(w, h),
            "device-width" => Actual::Length(device_size(env).0),
            "device-height" => Actual::Length(device_size(env).1),
            "device-aspect-ratio" => {
                let (dw, dh) = device_size(env);
                Actual::Ratio(dw, dh)
            }
            "resolution" => Actual::Resolution(dpr),
            "-webkit-device-pixel-ratio" => Actual::Number(dpr),
            // Bits per color component; no monochrome or indexed color.
            "color" => Actual::Number(8.0),
            "color-index" | "monochrome" | "grid" => Actual::Number(0.0),
            _ => return None,
        })
    }

    fn evaluate(&self, env: &MediaEnv, dpr: f64) -> Tri {
        let Some(info) = feature_info(&self.name) else { return Tri::Unknown };
        if info.class == Class::Discrete {
            return self.evaluate_discrete(&info, env);
        }
        let Some(actual) = self.actual(env, dpr) else { return Tri::Unknown };
        let compare = |op: MediaOp, v: &MediaValue| -> Tri {
            match compare_value(&actual, v, env) {
                Some(ord) => Tri::from(op.holds(ord)),
                None => Tri::Unknown,
            }
        };
        match &self.test {
            FeatureTest::Boolean => Tri::from(match actual {
                Actual::Length(l) => l != 0.0,
                Actual::Ratio(w, h) => w != 0.0 && h != 0.0,
                Actual::Resolution(r) | Actual::Number(r) => r != 0.0,
            }),
            FeatureTest::Plain(v) => match self.prefix {
                MediaPrefix::None => compare(MediaOp::Eq, v),
                MediaPrefix::Min => compare(MediaOp::Ge, v),
                MediaPrefix::Max => compare(MediaOp::Le, v),
            },
            FeatureTest::Range { left, right } => {
                let mut r = Tri::True;
                if let Some((v, op)) = left {
                    r = r.and(compare(op.flip(), v));
                }
                if let Some((op, v)) = right {
                    r = r.and(compare(*op, v));
                }
                r
            }
        }
    }

    fn evaluate_discrete(&self, info: &FeatureInfo, env: &MediaEnv) -> Tri {
        let current = match self.name.as_str() {
            "orientation" => {
                if env.width >= env.height {
                    "landscape"
                } else {
                    "portrait"
                }
            }
            "scripting" => {
                if env.scripting {
                    "enabled"
                } else {
                    "none"
                }
            }
            _ => info.current,
        };
        match &self.test {
            // True unless the value is `none` (or `no-preference`).
            FeatureTest::Boolean => match self.name.as_str() {
                "orientation" => Tri::True,
                _ => Tri::from(current != "none" && current != "no-preference" && current != "false"),
            },
            FeatureTest::Plain(MediaValue::Ident(v)) => Tri::from(v == current),
            _ => Tri::Unknown,
        }
    }
}

fn compare_value(actual: &Actual, v: &MediaValue, env: &MediaEnv) -> Option<std::cmp::Ordering> {
    let evaluated;
    let v = match v {
        MediaValue::Folded(inner) => &**inner,
        MediaValue::Math(toks) => {
            let refs: Vec<&Token> = toks.iter().collect();
            let (px, _) = fold_math(&refs, Some(env))?;
            evaluated = MediaValue::Length(px, "px".into());
            &evaluated
        }
        other => other,
    };
    let cmp = |a: f64, b: f64| a.partial_cmp(&b);
    match (actual, v) {
        (Actual::Length(a), MediaValue::Length(n, u)) => cmp(*a, length_px(*n, u, env)?),
        (Actual::Ratio(w, h), MediaValue::Ratio(a, b, _)) => {
            // w/h against a/b without dividing: both sides scaled by h*b.
            // A `0/0` ratio is degenerate and counts as infinite.
            if *b == 0.0 && *a == 0.0 {
                return Some(std::cmp::Ordering::Less);
            }
            cmp(w * b, a * h)
        }
        (Actual::Resolution(a), MediaValue::Resolution(r, _)) => cmp(*a, *r),
        (Actual::Number(a), MediaValue::Number(n)) => cmp(*a, *n),
        _ => None,
    }
}

// ----------------------------------------------------------------- parsing

/// Parse a media query list such as `screen and (max-width: 600px), print`.
pub fn parse_media_query(src: &str) -> MediaQuery {
    parse_media_tokens(&crate::tokenizer::Tokenizer::tokenize(src))
}

pub fn parse_media_tokens(toks: &[Token]) -> MediaQuery {
    parse_media_tokens_at_depth(toks, 0)
}

fn parse_media_tokens_at_depth(toks: &[Token], _nesting: usize) -> MediaQuery {
    if toks.iter().all(|t| matches!(t, Token::Whitespace)) {
        return MediaQuery::always();
    }
    let mut alternatives = Vec::new();
    // Split at top-level commas; a comma inside an open block does not
    // end the query.
    let mut depth = 0usize;
    let mut start = 0;
    let mut pieces: Vec<&[Token]> = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        match t {
            Token::OpenParen | Token::Function(_) | Token::OpenBracket | Token::OpenBrace => depth += 1,
            Token::CloseParen | Token::CloseBracket | Token::CloseBrace => depth = depth.saturating_sub(1),
            Token::Comma if depth == 0 => {
                pieces.push(&toks[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    pieces.push(&toks[start..]);
    for piece in pieces {
        alternatives.push(parse_query(piece).unwrap_or(MediaAlternative { invalid: true, ..Default::default() }));
    }
    MediaQuery { alternatives }
}

fn trim_ws(toks: &[Token]) -> &[Token] {
    let mut s = 0;
    let mut e = toks.len();
    while s < e && matches!(toks[s], Token::Whitespace) {
        s += 1;
    }
    while e > s && matches!(toks[e - 1], Token::Whitespace) {
        e -= 1;
    }
    &toks[s..e]
}

/// Index just past the block opened at `toks[open]` (a paren or function
/// token), or the end of the input when it is never closed.
fn block_end(toks: &[Token], open: usize) -> usize {
    let mut depth = 0usize;
    for (i, t) in toks.iter().enumerate().skip(open) {
        match t {
            Token::OpenParen | Token::Function(_) | Token::OpenBracket | Token::OpenBrace => depth += 1,
            Token::CloseParen | Token::CloseBracket | Token::CloseBrace => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
    }
    toks.len()
}

fn next_sig(toks: &[Token], mut i: usize) -> usize {
    while i < toks.len() && matches!(toks[i], Token::Whitespace) {
        i += 1;
    }
    i
}

fn is_keyword(t: &Token, kw: &str) -> bool {
    matches!(t, Token::Ident(s) if s.eq_ignore_ascii_case(kw))
}

fn parse_query(toks: &[Token]) -> Option<MediaAlternative> {
    let toks = trim_ws(toks);
    let first = toks.first()?;
    let condition_form = match first {
        Token::OpenParen | Token::Function(_) => true,
        Token::Ident(_) if is_keyword(first, "not") => {
            let n = next_sig(toks, 1);
            matches!(toks.get(n), Some(Token::OpenParen | Token::Function(_)))
        }
        Token::Ident(_) => false,
        _ => return None,
    };
    if condition_form {
        let c = parse_condition(toks, true)?;
        return Some(MediaAlternative { condition: Some(c), ..Default::default() });
    }
    // [not | only]? <media-type> [and <media-condition-without-or>]?
    let mut alt = MediaAlternative::default();
    let mut i = 0;
    if is_keyword(&toks[0], "not") {
        alt.negated = true;
        i = next_sig(toks, 1);
    } else if is_keyword(&toks[0], "only") {
        alt.only = true;
        i = next_sig(toks, 1);
    }
    let Some(Token::Ident(ty)) = toks.get(i) else { return None };
    let ty = ty.to_ascii_lowercase();
    if matches!(ty.as_str(), "not" | "and" | "or" | "only" | "layer") {
        return None;
    }
    alt.media_type = Some(ty);
    i = next_sig(toks, i + 1);
    if i >= toks.len() {
        return Some(alt);
    }
    if !is_keyword(&toks[i], "and") {
        return None;
    }
    let j = next_sig(toks, i + 1);
    if j == i + 1 {
        // `and` must be followed by whitespace.
        return None;
    }
    alt.condition = Some(parse_condition(&toks[j..], false)?);
    Some(alt)
}

/// `<media-condition>` (or without `or` when `allow_or` is false) covering
/// all of `toks`.
fn parse_condition(toks: &[Token], allow_or: bool) -> Option<MediaCondition> {
    let toks = trim_ws(toks);
    let mut i = 0;
    if toks.first().is_some_and(|t| is_keyword(t, "not")) {
        i = next_sig(toks, 1);
        let (c, end) = parse_in_parens(toks, i)?;
        return (next_sig(toks, end) >= toks.len()).then(|| MediaCondition::Not(Box::new(c)));
    }
    let (first, end) = parse_in_parens(toks, i)?;
    i = next_sig(toks, end);
    if i >= toks.len() {
        return Some(first);
    }
    let op_and = is_keyword(&toks[i], "and");
    if !op_and && !(allow_or && is_keyword(&toks[i], "or")) {
        return None;
    }
    let mut items = vec![first];
    while i < toks.len() {
        let want = if op_and { "and" } else { "or" };
        if !is_keyword(&toks[i], want) {
            return None;
        }
        let j = next_sig(toks, i + 1);
        if j == i + 1 {
            return None;
        }
        let (c, end) = parse_in_parens(toks, j)?;
        items.push(c);
        i = next_sig(toks, end);
    }
    Some(if op_and { MediaCondition::And(items) } else { MediaCondition::Or(items) })
}

/// `<media-in-parens>` at `toks[i]`: returns the condition and the index
/// just past it.
fn parse_in_parens(toks: &[Token], i: usize) -> Option<(MediaCondition, usize)> {
    match toks.get(i)? {
        Token::Function(_) => {
            let end = block_end(toks, i);
            Some((MediaCondition::Enclosed(close_up(&toks[i..end])), end))
        }
        Token::OpenParen => {
            let end = block_end(toks, i);
            let closed = end > i + 1 && matches!(toks[end - 1], Token::CloseParen) && block_closed(&toks[i..end]);
            let inner = trim_ws(&toks[i + 1..if closed { end - 1 } else { end }]);
            let enclosed = || MediaCondition::Enclosed(close_up(&toks[i..end]));
            let first = inner.first();
            let nested = matches!(first, Some(Token::OpenParen))
                || first.is_some_and(|t| is_keyword(t, "not") && matches!(inner.get(next_sig(inner, 1)), Some(Token::OpenParen | Token::Function(_))))
                || matches!(first, Some(Token::Function(f)) if !math_function(f));
            if nested {
                return Some((parse_condition(inner, true).map(|c| MediaCondition::Paren(Box::new(c))).unwrap_or_else(enclosed), end));
            }
            Some((parse_feature(inner).map(MediaCondition::Feature).unwrap_or_else(enclosed), end))
        }
        _ => None,
    }
}

/// Whether a block that starts at `toks[0]` is ended by its last token
/// (rather than by the end of the input).
fn block_closed(toks: &[Token]) -> bool {
    let mut depth = 0usize;
    for (i, t) in toks.iter().enumerate() {
        match t {
            Token::OpenParen | Token::Function(_) | Token::OpenBracket | Token::OpenBrace => depth += 1,
            Token::CloseParen | Token::CloseBracket | Token::CloseBrace => {
                depth -= 1;
                if depth == 0 {
                    return i == toks.len() - 1;
                }
            }
            _ => {}
        }
    }
    false
}

/// Serialization of a block that may lack its closing paren.
fn close_up(toks: &[Token]) -> String {
    let mut s = serialize_tokens(toks);
    let mut open = 0i32;
    for t in toks {
        match t {
            Token::OpenParen | Token::Function(_) => open += 1,
            Token::CloseParen => open -= 1,
            _ => {}
        }
    }
    for _ in 0..open.max(0) {
        s.push(')');
    }
    // `( color )` -> `(color)`
    s.replace("( ", "(").replace(" )", ")")
}

/// A significant token with whether whitespace preceded it.
struct Sig<'a> {
    tok: &'a Token,
    space: bool,
}

fn significant(toks: &[Token]) -> Vec<Sig<'_>> {
    let mut out = Vec::new();
    let mut space = false;
    for t in toks {
        if matches!(t, Token::Whitespace) {
            space = true;
        } else {
            out.push(Sig { tok: t, space });
            space = false;
        }
    }
    out
}

fn parse_feature(inner: &[Token]) -> Option<MediaFeature> {
    let sig = significant(inner);
    if sig.is_empty() {
        return None;
    }
    // (name)
    if let [Sig { tok: Token::Ident(n), .. }] = sig.as_slice() {
        let (prefix, base) = (MediaPrefix::None, n.to_ascii_lowercase());
        feature_info(&base)?;
        return Some(MediaFeature { name: base, prefix, test: FeatureTest::Boolean });
    }
    // (name: value)
    if let (Some(Sig { tok: Token::Ident(n), .. }), Some(Sig { tok: Token::Colon, .. })) = (sig.first(), sig.get(1)) {
        let (prefix, base) = split_prefix(&n.to_ascii_lowercase());
        let info = feature_info(&base)?;
        if prefix != MediaPrefix::None && !info.range {
            return None;
        }
        let toks: Vec<&Token> = sig[2..].iter().map(|s| s.tok).collect();
        let v = parse_value(&info, &toks)?;
        return Some(MediaFeature { name: base, prefix, test: FeatureTest::Plain(v) });
    }
    parse_range(&sig)
}

fn parse_range(sig: &[Sig<'_>]) -> Option<MediaFeature> {
    // Operators and the segments between them.
    let mut ops: Vec<MediaOp> = Vec::new();
    let mut segs: Vec<Vec<&Token>> = vec![Vec::new()];
    let mut i = 0;
    while i < sig.len() {
        let t = sig[i].tok;
        let op = match t {
            Token::Delim(c @ ('<' | '>')) => {
                let inclusive = matches!(sig.get(i + 1), Some(Sig { tok: Token::Delim('='), space: false }));
                if inclusive {
                    i += 1;
                }
                Some(match (*c, inclusive) {
                    ('<', false) => MediaOp::Lt,
                    ('<', true) => MediaOp::Le,
                    ('>', false) => MediaOp::Gt,
                    _ => MediaOp::Ge,
                })
            }
            Token::Delim('=') => Some(MediaOp::Eq),
            _ => None,
        };
        match op {
            Some(op) => {
                ops.push(op);
                segs.push(Vec::new());
            }
            None => segs.last_mut().unwrap().push(t),
        }
        i += 1;
    }
    if ops.is_empty() || ops.len() > 2 || segs.iter().any(|s| s.is_empty()) {
        return None;
    }
    let ident = |s: &[&Token]| -> Option<String> {
        match s {
            [Token::Ident(n)] => Some(n.to_ascii_lowercase()),
            _ => None,
        }
    };
    let feature_of = |name: &str| feature_info(name).filter(|i| i.range && i.class != Class::Discrete).map(|i| (name.to_string(), i));
    let name: String;
    let info: FeatureInfo;
    let mut left: Option<(&[&Token], MediaOp)> = None;
    let mut right: Option<(MediaOp, &[&Token])> = None;
    if ops.len() == 1 {
        if let Some((n, inf)) = ident(&segs[0]).and_then(|n| feature_of(&n)) {
            (name, info) = (n, inf);
            right = Some((ops[0], segs[1].as_slice()));
        } else if let Some((n, inf)) = ident(&segs[1]).and_then(|n| feature_of(&n)) {
            (name, info) = (n, inf);
            left = Some((segs[0].as_slice(), ops[0]));
        } else {
            return None;
        }
    } else {
        let (n, inf) = ident(&segs[1]).and_then(|n| feature_of(&n))?;
        let both_lt = matches!(ops[0], MediaOp::Lt | MediaOp::Le) && matches!(ops[1], MediaOp::Lt | MediaOp::Le);
        let both_gt = matches!(ops[0], MediaOp::Gt | MediaOp::Ge) && matches!(ops[1], MediaOp::Gt | MediaOp::Ge);
        if !(both_lt || both_gt) {
            return None;
        }
        (name, info) = (n, inf);
        left = Some((segs[0].as_slice(), ops[0]));
        right = Some((ops[1], segs[2].as_slice()));
    }
    let left = match left {
        Some((toks, op)) => Some((parse_value(&info, toks)?, op)),
        None => None,
    };
    let right = match right {
        Some((op, toks)) => Some((op, parse_value(&info, toks)?)),
        None => None,
    };
    Some(MediaFeature { name, prefix: MediaPrefix::None, test: FeatureTest::Range { left, right } })
}

/// A feature value of the feature's type.
fn parse_value(info: &FeatureInfo, toks: &[&Token]) -> Option<MediaValue> {
    if toks.is_empty() {
        return None;
    }
    match info.class {
        Class::Discrete => match toks {
            [Token::Ident(v)] => {
                let v = v.to_ascii_lowercase();
                info.values.contains(&v.as_str()).then_some(MediaValue::Ident(v))
            }
            _ => None,
        },
        Class::Length => match toks {
            [Token::Dimension(v, u)] => {
                length_px(f64::from(*v), u, &MediaEnv { width: 0.0, height: 0.0, screen: true, scripting: true })?;
                Some(MediaValue::Length(f64::from(*v), u.to_ascii_lowercase()))
            }
            [Token::Number(v, _)] if *v == 0.0 => Some(MediaValue::Length(0.0, "px".into())),
            _ => {
                if let Some((v, k)) = fold_math(toks, None) {
                    return (k == Kind::Len).then(|| MediaValue::Folded(Box::new(MediaValue::Length(v, "px".into()))));
                }
                // Relative to the viewport: valid when it folds with some size, evaluated when matched.
                let probe = MediaEnv { width: 0.0, height: 0.0, screen: true, scripting: true };
                let (_, k) = fold_math(toks, Some(&probe))?;
                (k == Kind::Len).then(|| MediaValue::Math(toks.iter().map(|t| (*t).clone()).collect()))
            }
        },
        Class::Resolution => match toks {
            [Token::Dimension(v, u)] => {
                let r = resolution_dppx(f64::from(*v), u)?;
                if *v < 0.0 {
                    return None;
                }
                Some(MediaValue::Resolution(r, format!("{}{}", fmt_num(f64::from(*v)), u.to_ascii_lowercase())))
            }
            _ => {
                let (v, k) = fold_math(toks, None)?;
                (k == Kind::Res).then(|| MediaValue::Folded(Box::new(MediaValue::Resolution(v.max(0.0), String::new()))))
            }
        },
        Class::Integer => match toks {
            [Token::Number(v, crate::NumberType::Integer)] => {
                if info.range || (*v == 0.0 || *v == 1.0) {
                    Some(MediaValue::Number(f64::from(*v)))
                } else {
                    None
                }
            }
            [Token::Number(..)] => None,
            _ => {
                let (v, k) = fold_math(toks, None)?;
                (k == Kind::Num && v.fract() == 0.0 && (info.range || v == 0.0 || v == 1.0)).then(|| MediaValue::Number(v))
            }
        },
        Class::Number => match toks {
            [Token::Number(v, _)] => Some(MediaValue::Number(f64::from(*v))),
            _ => {
                let (v, k) = fold_math(toks, None)?;
                (k == Kind::Num).then(|| MediaValue::Folded(Box::new(MediaValue::Number(v))))
            }
        },
        Class::Ratio => parse_ratio(toks),
    }
}

/// A `<ratio>` as a number (`a / b`), for container queries.
pub(crate) fn ratio_value(toks: &[&Token]) -> Option<f32> {
    match parse_ratio(toks)? {
        MediaValue::Ratio(a, b, _) => Some(if b == 0.0 { if a == 0.0 { 0.0 } else { f32::INFINITY } } else { (a / b) as f32 }),
        _ => None,
    }
}

/// `<ratio>`: `<number [0,inf]> [ / <number [0,inf]> ]?`. A negative
/// literal is invalid; a negative `calc()` clamps to 0.
fn parse_ratio(toks: &[&Token]) -> Option<MediaValue> {
    let part = |t: &[&Token]| -> Option<f64> {
        match t {
            [Token::Number(v, _)] if *v >= 0.0 => Some(f64::from(*v)),
            [Token::Number(..)] => None,
            _ => {
                let (v, k) = fold_math(t, None)?;
                (k == Kind::Num).then_some(v.max(0.0))
            }
        }
    };
    let mut depth = 0usize;
    let mut slash = None;
    for (i, t) in toks.iter().enumerate() {
        match t {
            Token::Function(_) | Token::OpenParen => depth += 1,
            Token::CloseParen => depth = depth.saturating_sub(1),
            Token::Delim('/') if depth == 0 => {
                slash = Some(i);
                break;
            }
            _ => {}
        }
    }
    match slash {
        None => part(toks).map(|n| MediaValue::Ratio(n, 1.0, false)),
        Some(p) => Some(MediaValue::Ratio(part(&toks[..p])?, part(&toks[p + 1..])?, true)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> MediaEnv {
        MediaEnv { width: 800.0, height: 600.0, screen: true, scripting: true }
    }
    fn m(q: &str) -> bool {
        parse_media_query(q).evaluate(&env())
    }
    fn ser(q: &str) -> String {
        parse_media_query(q).serialize()
    }
    /// `(e), not all and (e)` matches only when `e` is known.
    fn known(e: &str) -> bool {
        m(&format!("({e}), not all and ({e})"))
    }
    fn parseable(q: &str) -> bool {
        ser(&format!("screen, {q}")) != "screen, not all"
    }

    #[test]
    fn invalid_queries_become_not_all() {
        assert_eq!(ser("color)"), "not all");
        assert_eq!(ser(" , "), "not all, not all");
        assert_eq!(ser(" foo,"), "foo, not all");
        for q in ["not and", "and", "not or", "or", "not not", "not", "not only", "only", "not layer", "layer"] {
            assert_eq!(ser(q), "not all", "{q}");
        }
        assert!(!parseable("only (orientation)"));
        assert!(!parseable("not not (orientation)"));
        assert!(!parseable("all and (orientation) or (orientation)"));
        assert!(!parseable("(orientation) and (orientation) or (orientation)"));
        assert!(!parseable("(orientation) and not (orientation)"));
        assert!(!parseable("screen or (width)"));
        assert!(parseable("(orientation) or ((orientation) and ((orientation) or (not (orientation))))"));
        assert!(parseable("not unknown(width) "));
    }

    #[test]
    fn serialization_is_canonical() {
        assert_eq!(ser("all,all"), "all, all");
        assert_eq!(ser(" ( color  )  "), "(color)");
        assert_eq!(ser("(color"), "(color)");
        assert_eq!(ser("  color ), ( color"), "not all, (color)");
        assert_eq!(ser("(aspect-ratio: 1/3)"), "(aspect-ratio: 1 / 3)");
        assert_eq!(ser("(resolution: calc(6x / 2))"), "(resolution: calc(3dppx))");
        assert_eq!(ser("(resolution: 2x)"), "(resolution: 2x)");
        assert_eq!(ser("(min-width:0px)"), "(min-width: 0px)");
        assert_eq!(ser("(width>=600px)"), "(width >= 600px)");
        assert_eq!(ser("(400px<=width<=700px)"), "(400px <= width <= 700px)");
        assert_eq!(ser("(prefers-color-scheme: 0)"), "(prefers-color-scheme: 0)");
        assert_eq!(ser("(overflow-inline: ?)"), "(overflow-inline: ?)");
        assert_eq!(ser("Screen AND (min-width: 1px)"), "screen and (min-width: 1px)");
    }

    #[test]
    fn unknown_expressions_never_match_nor_negate() {
        for e in ["min-width", "max-height", "0px : width : 0px", "0px = width = 0px", "min-width > -1px", "width > = 0px", "min-orientation", "max-scan: progressive", "min-grid", "grid: 2", "scan: 1", "prefers-contrast: increase", "forced-colors: no-preference", "overflow-block = scroll"] {
            assert!(!known(e), "{e}");
            assert!(parseable(&format!("({e})")), "{e}");
        }
        assert!(!m("(unknown)") && !m("not (unknown)"));
        assert!(!m("((unknown) and (width))") && !m("not ((unknown) and (width))"));
        assert!(m("not ((unknown) and (height: 1px))") && m("((unknown) or (width))"));
        assert!(!m("not unknown(width)") && !m("unknown(width)"));
    }

    #[test]
    fn known_expressions() {
        for e in ["width", "width: -1px", "min-width: -1px", "width > 0", "0px < width <= 100000px", "0.001mm >= height", "orientation", "aspect-ratio: 1  / \t1", "aspect-ratio: 0/0", "max-aspect-ratio: 1", "color: -1", "resolution: calc(6x / 2)", "min-resolution: 0dpi", "scan", "grid: 1", "update", "overflow-block: paged", "hover", "any-pointer: none", "display-mode: browser", "dynamic-range: high", "scripting: initial-only"] {
            assert!(known(e), "{e}");
        }
        for e in ["aspect-ratio: -1/1", "aspect-ratio: 1 invalid", "resolution: -3dpi", "overflow-block: optional-paged", "display-mode: none", "dynamic-range: 10px", "prefers-color-scheme: no-preference", "inverted-colors: no-preference"] {
            assert!(!known(e), "{e}");
        }
    }

    #[test]
    fn math_over_viewport_units_is_evaluated_when_matched() {
        assert!(m("(width: calc(50vw + 400px))") && !m("(width: calc(50vw + 401px))"));
        assert!(m("(height: calc(50vh + 300px))") && m("(min-height: calc(100vh - 5em))") && m("(min-width: calc(100vw - 1px))") && m("(width: calc(100vw))"));
        assert!(!m("(width: calc(1vw + 1))"));
    }

    #[test]
    fn products_and_quotients_of_lengths_type_check_by_dimension() {
        // CSS Values 4 §10.9.2: length * length / length is a length; length / length a number.
        assert!(m("(width: calc(800px / 1em * 1em))"));
        assert!(m("(width: calc(100vw * 1px / 1px))"));
        assert!(m("(width: calc(100vw / 1px * 1px))") && m("(width: calc(100vh / 1px * 1px + 200px))"));
        assert!(!m("(width: calc(800px * 1px))") && !m("(width: calc(800px / 1px))"));
    }

    /// Sets the thread's device pixel ratio and restores it on drop (tests
    /// share threads).
    struct DprGuard(f32);
    impl DprGuard {
        fn set(dpr: f32) -> DprGuard {
            let g = DprGuard(device_pixel_ratio());
            set_device_pixel_ratio(dpr);
            g
        }
    }
    impl Drop for DprGuard {
        fn drop(&mut self) {
            set_device_pixel_ratio(self.0);
        }
    }

    #[test]
    fn evaluates_at_the_set_device_pixel_ratio() {
        let _g = DprGuard::set(2.625);
        assert!(m("(resolution: 2.625dppx)") && m("(min-resolution: 2dppx)") && !m("(min-resolution: 3dppx)") && m("(max-resolution: 3dppx)"));
        assert!(m("(-webkit-min-device-pixel-ratio: 2)") && !m("(-webkit-min-device-pixel-ratio: 3)") && m("(-webkit-device-pixel-ratio: 2.625)"));
        assert!(m("(min-resolution: 192dpi)") && !m("(min-resolution: 288dpi)") && m("(resolution: 252dpi)"));
        assert!(m("(min-resolution: 75dpcm)") && !m("(min-resolution: 120dpcm)"));
        assert!(!m("(resolution: 1x)") && m("(resolution > 2x)") && m("(1x < resolution < 3x)"));
        set_device_pixel_ratio(3.0);
        assert!(m("(min-resolution: 3dppx)") && m("(-webkit-min-device-pixel-ratio: 3)") && m("(min-resolution: 288dpi)") && m("(min-resolution: 113dpcm)"));
        set_device_pixel_ratio(f32::NAN);
        assert_eq!(device_pixel_ratio(), 1.0);
        set_device_pixel_ratio(-2.0);
        assert_eq!(device_pixel_ratio(), 1.0);
        assert!(m("(resolution: 1x)"));
    }

    #[test]
    fn evaluates_values_of_this_environment() {
        assert!(m("(width: 800px)") && m("(width = 800px)") && !m("(width: 801px)"));
        assert!(m("(0px < width < 801px)") && !m("(0px < width < 800px)") && m("(800px >= width > 799px)"));
        assert!(m("(min-device-width: 800px) and (max-device-height: 600px)"));
        assert!(m("(aspect-ratio: 4/3)") && m("(min-aspect-ratio: 1)") && !m("(max-aspect-ratio: 1)"));
        assert!(m("(min-aspect-ratio: calc(-1)/2)") && !m("(aspect-ratio < calc(-1))") && m("not (aspect-ratio < calc(-1))"));
        assert!(!m("(aspect-ratio > -1)") && !m("not (aspect-ratio > -1)"));
        assert!(m("(resolution: 1x)") && m("(resolution: 96dpi)") && m("(min-resolution: 95dpi)") && !m("(resolution: 2dppx)"));
        let hi = parse_media_query("(min-resolution: 2dppx), (-webkit-min-device-pixel-ratio: 2)");
        assert!(!hi.evaluate(&env()) && hi.evaluate_dpr(&env(), 2.0));
        assert!(m("(color)") && !m("(monochrome)") && m("(color: 8)") && m("(color-index: 0)") && !m("(grid)"));
        assert!(m("(prefers-reduced-motion: no-preference)") && !m("(prefers-reduced-motion)") && !m("(forced-colors)"));
        assert!(m("(prefers-color-scheme: light)") && !m("(prefers-color-scheme: dark)") && m("(prefers-color-scheme)"));
        assert!(m("(orientation: landscape)") && !m("(orientation: portrait)") && m("not all and (orientation: portrait)"));
        assert!(m("(dynamic-range: standard)") && !m("(dynamic-range: high)") && m("(update: fast)") && m("(overflow-block: scroll)"));
        assert!(m("(scripting)") && m("(scripting: enabled)"));
        assert!(m("(min-width: 50em)") && !m("(min-width: 51em)") && m("(min-width: 100vw)"));
        assert!(m("all,(orientation:") && !m("(orientation:,all") && m(",all,") && !m(",badmedium,"));
        assert!(m("not print") && !m("print") && m("only screen and (min-width: 1px)"));
    }
}
