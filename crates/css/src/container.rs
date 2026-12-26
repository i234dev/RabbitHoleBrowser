//! Container queries (CSS Conditional 5 §6): the `@container` prelude and
//! its evaluation against the query containers found by layout.
//!
//! Sizes come from the previous layout ([`MatchState::containers`]): the
//! first style pass of a document sees no containers (queries are
//! unknown, so false) and the engine restyles once layout has measured
//! them.

use crate::media::{escape_ident, fmt_num};
use crate::selector::MatchState;
use crate::tokenizer::{Token, Tokenizer};
use rabbithole_dom::{Document, NodeId};

/// A query container measured by layout.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContainerInfo {
    /// Content-box size in px.
    pub width: f32,
    pub height: f32,
    /// `container-type: size` (both axes) rather than `inline-size`.
    pub both_axes: bool,
    /// Vertical writing mode: the inline axis is vertical.
    pub vertical: bool,
    /// `container-name`s.
    pub names: Vec<String>,
    /// Computed `font-size` (for `em` in queries).
    pub font_size: f32,
    /// Not a size container (`container-type: scroll-state` alone).
    pub no_size: bool,
    /// Font metrics of the container in px (`0`: use the usual ratio of
    /// the font size) and of the root element.
    pub ex: f32,
    pub ch: f32,
    pub ic: f32,
    pub cap: f32,
    pub lh: f32,
    pub root_font_size: f32,
    pub root_ex: f32,
    pub root_ch: f32,
    pub root_ic: f32,
    pub root_cap: f32,
    pub root_lh: f32,
    /// The scroll state of a `container-type: scroll-state` container.
    pub scroll_state: Option<ScrollInfo>,
    /// The state of a `container-type: anchored` container.
    pub anchored: Option<AnchoredInfo>,
}

/// What `anchored()` queries ask about an anchor-positioned container.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AnchoredInfo {
    /// The canonical text of the `position-try-fallbacks` option in use
    /// (`None`: the base position).
    pub fallback: Option<String>,
}

/// What `scroll-state()` queries ask about a scroll container. Sides are
/// indexed top, right, bottom, left.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ScrollInfo {
    /// Content can be scrolled towards the side.
    pub scrollable: [bool; 4],
    /// A sticky box of the container is stuck to the side.
    pub stuck: [bool; 4],
    /// The most recent relative scroll on this axis moved toward the side.
    pub scrolled: [bool; 4],
    /// Snapped horizontally / vertically.
    pub snapped: [bool; 2],
    /// Physical sides of block-start, block-end, inline-start, inline-end.
    pub logical: [usize; 4],
}

impl ContainerInfo {
    /// The inline and block sizes, when queryable.
    fn inline_size(&self) -> f32 {
        if self.vertical { self.height } else { self.width }
    }

    fn block_size(&self) -> Option<f32> {
        self.both_axes.then(|| if self.vertical { self.width } else { self.height })
    }

    fn physical(&self, horizontal: bool) -> Option<f32> {
        if self.no_size {
            return None;
        }
        if horizontal != self.vertical { Some(self.inline_size()) } else { self.block_size() }
    }

    /// Can the container answer queries about all the axes in `a`?
    fn has_axes(&self, a: &Axes) -> bool {
        if self.no_size {
            return false;
        }
        (!a.b || self.both_axes) && (!a.w || !self.vertical || self.both_axes) && (!a.h || self.vertical || self.both_axes)
    }

    fn ratio_or(v: f32, em: f32, fallback: f32) -> f32 {
        if v > 0.0 { v } else { em * fallback }
    }
}

/// The axes a condition asks about.
#[derive(Debug, Clone, Copy, Default)]
struct Axes {
    w: bool,
    h: bool,
    i: bool,
    b: bool,
    style: bool,
    scroll: bool,
    anchored: bool,
}

impl Axes {
    fn size(&self) -> bool {
        self.w || self.h || self.i || self.b
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Feature {
    Width,
    Height,
    InlineSize,
    BlockSize,
    AspectRatio,
    Orientation,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Lt,
    Le,
    Eq,
    Ge,
    Gt,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// A length (value, unit) or a number (`unit` empty).
    Dim(f32, String),
    /// `a / b`.
    Ratio(f32),
    Ident(String),
    /// A math function (`calc()`, `min()`...) resolving to a length.
    Math(Vec<Token>),
    /// A value with `var()` references: substituted with the container's
    /// custom properties when the query is evaluated.
    Var(Vec<Token>),
}

/// A `scroll-state()` feature.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrollFeature {
    Stuck,
    Snapped,
    Scrollable,
    Scrolled,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Condition {
    Not(Box<Condition>),
    And(Vec<Condition>),
    Or(Vec<Condition>),
    /// `feature op value` comparisons that must all hold (`(a < width < b)`
    /// is two), or a boolean test of the feature (`(width)`); the last
    /// field is the canonical text.
    Size(Feature, Vec<(Op, Value)>, String),
    /// `style(--name: value)` / `style(--name)`: a custom property of the
    /// container (whitespace-insensitive token comparison).
    Style(String, Option<Vec<Token>>),
    /// `style(a < b)`, `style(a < b <= c)`: typed comparison of operands
    /// (custom properties, numbers, dimensions, math functions). The
    /// operands are kept as written (no whitespace); the last field is the
    /// canonical text.
    StyleRange(Vec<Vec<Token>>, Vec<Op>, String),
    /// A parenthesized condition inside `style()` / `scroll-state()`; the
    /// parentheses are kept in the serialization.
    Group(Box<Condition>),
    /// `(stuck: top)`, `(scrollable)`... inside `scroll-state()`.
    Scroll(ScrollFeature, Option<String>),
    /// `(fallback)` / `(fallback: <value>)` inside `anchored()`: the
    /// canonical value text.
    Anchored(Option<String>),
    /// `style(...)` / `scroll-state(...)` around a condition.
    Wrapped(&'static str, Box<Condition>),
    /// Unknown syntax (`general-enclosed`) and style queries on standard
    /// properties: unknown, never true. Holds its text.
    Unknown(String),
}

/// One `[<container-name>]? <container-query>?`.
#[derive(Debug, Clone, PartialEq)]
pub struct Clause {
    pub name: Option<String>,
    /// `None` for a name alone: any container of that name.
    pub condition: Option<Condition>,
    /// The canonical text of the query part.
    pub query: String,
    /// The query uses container-relative units.
    pub cq_units: bool,
}

impl Clause {
    /// `name query` as serialized.
    pub fn text(&self) -> String {
        match (&self.name, self.query.is_empty()) {
            (Some(n), true) => escape_ident(n),
            (Some(n), false) => format!("{} {}", escape_ident(n), self.query),
            (None, _) => self.query.clone(),
        }
    }
}

/// An `@container` prelude: a list of alternatives, any of which may hold.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerQuery {
    pub clauses: Vec<Clause>,
}

impl ContainerQuery {
    pub fn uses_size(&self) -> bool {
        self.clauses.iter().any(|c| c.condition.as_ref().is_some_and(|c| c.uses().0))
    }

    /// Some alternative asks about the container's style (`style()`).
    pub fn uses_style(&self) -> bool {
        self.clauses.iter().any(|c| c.condition.as_ref().is_some_and(|c| c.uses().1))
    }

    /// The attributes its `style()` queries read with `attr()`.
    pub fn attributes(&self) -> Vec<String> {
        let mut out = Vec::new();
        for c in &self.clauses {
            if let Some(c) = &c.condition {
                c.attributes(&mut out);
            }
        }
        out
    }

    /// The canonical `conditionText`.
    pub fn text(&self) -> String {
        self.clauses.iter().map(Clause::text).collect::<Vec<_>>().join(", ")
    }

    /// Some alternative holds syntax this parser keeps as written
    /// (`<general-enclosed>`).
    pub fn has_unknown(&self) -> bool {
        self.clauses.iter().any(|c| c.condition.as_ref().is_some_and(Condition::has_unknown))
    }

    /// The (name, query) of each alternative, in canonical text.
    pub fn conditions(&self) -> Vec<(String, String)> {
        self.clauses.iter().map(|c| (c.name.as_deref().map(escape_ident).unwrap_or_default(), c.query.clone())).collect()
    }
}

/// `query` (canonical text) with each `style()` custom property value as
/// `source` wrote it: the value of a custom property is its original text
/// (CSS Variables 1 §2), numbers and spaces included.
pub fn keep_style_values(query: &str, source: &str) -> String {
    let mut out = query.to_string();
    if !source.contains("--") || source.contains("/*") {
        return out;
    }
    let mut tokenizer = Tokenizer::new(source);
    let mut toks = Vec::new();
    while let Some(t) = tokenizer.next_token() {
        toks.push((t, tokenizer.position()));
    }
    let mut from = 0;
    for (i, (t, _)) in toks.iter().enumerate() {
        let Token::Ident(name) = t else { continue };
        if !name.starts_with("--") {
            continue;
        }
        let Some(colon) = (i + 1..toks.len()).find(|&j| toks[j].0 != Token::Whitespace) else { continue };
        if toks[colon].0 != Token::Colon {
            continue;
        }
        let mut depth = 0usize;
        let Some(close) = (colon + 1..toks.len()).find(|&j| {
            match toks[j].0 {
                Token::OpenParen | Token::Function(_) => depth += 1,
                Token::CloseParen if depth == 0 => return true,
                Token::CloseParen => depth -= 1,
                _ => {}
            }
            false
        }) else { continue };
        let value: Vec<&Token> = toks[colon + 1..close].iter().map(|(t, _)| t).filter(|t| **t != Token::Whitespace).collect();
        let canonical = format!("{}: {}", escape_ident(name), ser(&value));
        let written = format!("{}: {}", escape_ident(name), source[toks[colon].1..toks[close - 1].1].trim());
        if let Some(at) = out[from..].find(&canonical) {
            out.replace_range(from + at..from + at + canonical.len(), &written);
            from += at + written.len();
        }
    }
    out
}

/// Parse an `@container` prelude; `None` when it is invalid (the rule is
/// then dropped).
pub fn parse(prelude: &[Token]) -> Option<ContainerQuery> {
    // Split at the top-level commas.
    let mut clauses = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (i, t) in prelude.iter().enumerate() {
        match t {
            Token::OpenParen | Token::Function(_) | Token::OpenBracket => depth += 1,
            Token::CloseParen | Token::CloseBracket => depth = depth.saturating_sub(1),
            Token::Comma if depth == 0 => {
                clauses.push(parse_clause(&prelude[start..i])?);
                start = i + 1;
            }
            _ => {}
        }
    }
    clauses.push(parse_clause(&prelude[start..])?);
    Some(ContainerQuery { clauses })
}

fn parse_clause(prelude: &[Token]) -> Option<Clause> {
    let toks: Vec<&Token> = prelude.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
    let mut i = 0;
    let mut name = None;
    if let Some(Token::Ident(n)) = toks.first() {
        let l = n.to_ascii_lowercase();
        if !matches!(l.as_str(), "not" | "none" | "and" | "or" | "default" | "initial" | "inherit" | "unset" | "revert" | "revert-layer") {
            name = Some(n.clone());
            i = 1;
        } else if l != "not" {
            return None;
        }
    }
    let cq_units = prelude.iter().any(|t| matches!(t, Token::Dimension(_, u) if u.len() >= 3 && u.as_bytes()[..2].eq_ignore_ascii_case(b"cq")));
    if i == toks.len() {
        // A name alone.
        return name.map(|n| Clause { name: Some(n), condition: None, query: String::new(), cq_units });
    }
    let mut p = Parser { toks: &toks, pos: i, mode: Mode::Size, invalid: false };
    let condition = p.condition()?;
    if p.pos != toks.len() {
        return None;
    }
    let query = condition.text(false);
    Some(Clause { name, condition: Some(condition), query, cq_units })
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Size,
    /// Inside `style()`: parenthesized features are style features.
    Style,
    /// Inside `scroll-state()`.
    Scroll,
    /// Inside `anchored()`.
    Anchored,
}

struct Parser<'a, 'b> {
    toks: &'b [&'a Token],
    pos: usize,
    mode: Mode,
    /// A feature that is not valid in this mode was met.
    invalid: bool,
}

fn is_math_function(f: &str) -> bool {
    matches!(f.to_ascii_lowercase().as_str(), "calc" | "min" | "max" | "clamp" | "abs" | "sign" | "-webkit-calc")
}

impl<'a> Parser<'a, '_> {
    fn ident(&self) -> Option<String> {
        match self.toks.get(self.pos) {
            Some(Token::Ident(s)) => Some(s.to_ascii_lowercase()),
            _ => None,
        }
    }

    fn condition(&mut self) -> Option<Condition> {
        if self.ident().as_deref() == Some("not") {
            self.pos += 1;
            return Some(Condition::Not(Box::new(self.in_parens()?)));
        }
        let first = self.in_parens()?;
        let Some(op) = self.ident().filter(|w| w == "and" || w == "or") else { return Some(first) };
        let mut list = vec![first];
        while self.ident().as_deref() == Some(op.as_str()) {
            self.pos += 1;
            list.push(self.in_parens()?);
        }
        Some(if op == "and" { Condition::And(list) } else { Condition::Or(list) })
    }

    /// The tokens up to the parenthesis closing the one just consumed.
    fn group(&mut self) -> Option<Vec<&'a Token>> {
        let mut depth = 1;
        let start = self.pos;
        while self.pos < self.toks.len() {
            match self.toks[self.pos] {
                Token::OpenParen | Token::Function(_) => depth += 1,
                Token::CloseParen => {
                    depth -= 1;
                    if depth == 0 {
                        let inner = self.toks[start..self.pos].to_vec();
                        self.pos += 1;
                        return Some(inner);
                    }
                }
                _ => {}
            }
            self.pos += 1;
        }
        None
    }

    fn bad(&mut self, text: String) -> Condition {
        if self.mode != Mode::Size {
            self.invalid = true;
        }
        Condition::Unknown(text)
    }

    fn in_parens(&mut self) -> Option<Condition> {
        match self.toks.get(self.pos)? {
            Token::OpenParen => {
                self.pos += 1;
                let inner = self.group()?;
                let starts_condition = matches!(inner.first(), Some(Token::OpenParen))
                    || matches!(inner.first(), Some(Token::Function(f)) if !is_math_function(f))
                    || matches!(inner.first(), Some(Token::Ident(s)) if s.eq_ignore_ascii_case("not"));
                if starts_condition {
                    let mode = self.mode;
                    let mut sub = Parser { toks: &inner, pos: 0, mode, invalid: false };
                    let r = sub.condition().filter(|_| sub.pos == inner.len());
                    if sub.invalid {
                        self.invalid = true;
                    }
                    if let Some(c) = r {
                        return Some(if self.mode == Mode::Size { c } else { Condition::Group(Box::new(c)) });
                    }
                    let text = format!("({})", ser(&inner));
                    return Some(self.bad(text));
                }
                match self.mode {
                    Mode::Style => match style_feature(&inner) {
                        Some(c) => Some(Condition::Group(Box::new(c))),
                        None => {
                            let text = format!("({})", ser(&inner));
                            Some(self.bad(text))
                        }
                    },
                    Mode::Scroll => match scroll_feature(&inner) {
                        Some(c) => Some(Condition::Group(Box::new(c))),
                        None => {
                            let text = format!("({})", ser(&inner));
                            Some(self.bad(text))
                        }
                    },
                    Mode::Anchored => match anchored_feature(&inner) {
                        Some(c) => Some(Condition::Group(Box::new(c))),
                        None => {
                            let text = format!("({})", ser(&inner));
                            Some(self.bad(text))
                        }
                    },
                    Mode::Size => match feature(&inner) {
                        Some(c) => Some(c),
                        None => Some(Condition::Unknown(format!("({})", ser(&inner)))),
                    },
                }
            }
            Token::Function(f) if self.mode == Mode::Size && (f.eq_ignore_ascii_case("style") || f.eq_ignore_ascii_case("scroll-state") || f.eq_ignore_ascii_case("anchored")) => {
                // `style(<style-query>)` / `scroll-state(<query>)`: one
                // feature or a condition.
                let style = f.eq_ignore_ascii_case("style");
                let fname = f.clone();
                self.pos += 1;
                let inner = self.group()?;
                let anchored = f.eq_ignore_ascii_case("anchored");
                let (mode, wrap) = if style { (Mode::Style, "style") } else if anchored { (Mode::Anchored, "anchored") } else { (Mode::Scroll, "scroll-state") };
                let unknown = |inner: &[&Token]| Condition::Unknown(format!("{}({})", fname, ser(inner)));
                if !matches!(inner.first(), Some(Token::OpenParen)) && !matches!(inner.first(), Some(Token::Ident(s)) if s.eq_ignore_ascii_case("not")) {
                    let leaf = if style { style_feature(&inner) } else if anchored { anchored_feature(&inner) } else { scroll_feature(&inner) };
                    return Some(match leaf {
                        Some(c) => Condition::Wrapped(wrap, Box::new(c)),
                        None => unknown(&inner),
                    });
                }
                let mut sub = Parser { toks: &inner, pos: 0, mode, invalid: false };
                let r = sub.condition().filter(|_| sub.pos == inner.len());
                Some(match r {
                    Some(c) if !sub.invalid => Condition::Wrapped(wrap, Box::new(c)),
                    _ => unknown(&inner),
                })
            }
            Token::Function(f) => {
                // Other functions: general-enclosed.
                let name = f.clone();
                self.pos += 1;
                let inner = self.group()?;
                let text = format!("{}({})", name, ser(&inner));
                Some(self.bad(text))
            }
            _ => None,
        }
    }
}

/// Serialize tokens (whitespace-free input) in the canonical spacing.
fn ser(toks: &[&Token]) -> String {
    let mut out = String::new();
    let mut prev: Option<&Token> = None;
    for t in toks {
        let t: &Token = t;
        let binary = |t: &Token| matches!(t, Token::Delim('+' | '-' | '*' | '/' | '<' | '>' | '='));
        let space = match (prev, t) {
            (None, _) => false,
            (_, Token::CloseParen | Token::Comma | Token::Colon) => false,
            (Some(Token::OpenParen | Token::Function(_)), _) => false,
            (Some(Token::Comma | Token::Colon), _) => true,
            (Some(Token::Delim('<' | '>')), Token::Delim('=')) => false,
            (Some(p), t) if binary(p) || binary(t) => true,
            _ => true,
        };
        if space {
            out.push(' ');
        }
        match t {
            Token::Ident(s) => out.push_str(&escape_ident(s)),
            Token::Function(s) => {
                out.push_str(&escape_ident(s));
                out.push('(');
            }
            Token::Number(n, _) => out.push_str(&fmt_num(f64::from(*n))),
            Token::Percentage(n) => {
                out.push_str(&fmt_num(f64::from(*n)));
                out.push('%');
            }
            Token::Dimension(n, u) => {
                out.push_str(&fmt_num(f64::from(*n)));
                out.push_str(u);
            }
            Token::String(s) => {
                out.push('"');
                out.push_str(&s.replace('\\', "\\\\").replace('"', "\\\""));
                out.push('"');
            }
            Token::Colon => out.push(':'),
            Token::Comma => out.push(','),
            Token::OpenParen => out.push('('),
            Token::CloseParen => out.push(')'),
            Token::Delim(c) => out.push(*c),
            Token::Hash(s) | Token::HashUnrestricted(s) => {
                out.push('#');
                out.push_str(s);
            }
            _ => {}
        }
        prev = Some(t);
    }
    out
}

fn feature_name(s: &str) -> Option<(Feature, Option<Op>)> {
    let (prefix, base) = if let Some(b) = s.strip_prefix("min-") {
        (Some(Op::Ge), b)
    } else if let Some(b) = s.strip_prefix("max-") {
        (Some(Op::Le), b)
    } else {
        (None, s)
    };
    let f = match base {
        "width" => Feature::Width,
        "height" => Feature::Height,
        "inline-size" => Feature::InlineSize,
        "block-size" => Feature::BlockSize,
        "aspect-ratio" => Feature::AspectRatio,
        "orientation" if prefix.is_none() => Feature::Orientation,
        _ => return None,
    };
    Some((f, prefix))
}

/// A value: `<number>`, `<dimension>`, `<ratio>`, a math function or an
/// identifier.
fn value(f: Feature, toks: &[&Token]) -> Option<Value> {
    if toks.iter().any(|t| matches!(t, Token::Function(n) if n.eq_ignore_ascii_case("var"))) {
        return Some(Value::Var(toks.iter().map(|t| (*t).clone()).collect()));
    }
    if f == Feature::AspectRatio {
        // Ratios share the media query grammar: `calc()` parts, a negative
        // literal is invalid and a negative `calc()` clamps to 0.
        return crate::media::ratio_value(toks).map(Value::Ratio);
    }
    match toks {
        [Token::Dimension(v, u)] => Some(Value::Dim(*v, u.to_ascii_lowercase())),
        [Token::Number(v, _)] => Some(Value::Dim(*v as f32, String::new())),
        [Token::Number(a, _), Token::Delim('/'), Token::Number(b, _)] if *b != 0.0 => Some(Value::Ratio((a / b) as f32)),
        [Token::Ident(s)] => Some(Value::Ident(s.to_ascii_lowercase())),
        [Token::Function(name), ..] if is_math_function(name) => {
            let mut pos = 0;
            let (_, k) = math_unit(toks, &mut pos, &|v, u| unit_for_validation(v, u))?;
            (pos == toks.len() && k == Kind::Len).then(|| Value::Math(toks.iter().map(|t| (*t).clone()).collect()))
        }
        _ => None,
    }
}

/// Any known length unit resolves (the value is only checked for type).
fn unit_for_validation(v: f64, unit: &str) -> Option<f64> {
    if crate::tree_counting::is_function(unit) {
        return Some(1.0);
    }
    let probe = ContainerInfo { font_size: 16.0, ..Default::default() };
    let env = crate::MediaEnv { width: 800.0, height: 600.0, screen: true, scripting: true };
    length_px(v as f32, &unit.to_ascii_lowercase(), &probe, &env, (800.0, 600.0)).map(f64::from)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Num,
    Len,
    Pct,
    /// Canonical unit: degrees.
    Angle,
    /// Canonical unit: seconds.
    Time,
    /// Canonical unit: dppx.
    Res,
}

type Quantity = (f64, Kind);

fn math_unit(t: &[&Token], pos: &mut usize, r: &dyn Fn(f64, &str) -> Option<f64>) -> Option<Quantity> {
    match *t.get(*pos)? {
        Token::Number(v, _) => {
            *pos += 1;
            Some((f64::from(*v), Kind::Num))
        }
        Token::Percentage(v) => {
            *pos += 1;
            Some((f64::from(*v), Kind::Pct))
        }
        Token::Dimension(v, u) => {
            *pos += 1;
            let v = f64::from(*v);
            match u.to_ascii_lowercase().as_str() {
                "deg" => Some((v, Kind::Angle)),
                "grad" => Some((v * 0.9, Kind::Angle)),
                "rad" => Some((v.to_degrees(), Kind::Angle)),
                "turn" => Some((v * 360.0, Kind::Angle)),
                "s" => Some((v, Kind::Time)),
                "ms" => Some((v / 1000.0, Kind::Time)),
                "dppx" | "x" => Some((v, Kind::Res)),
                "dpi" => Some((v / 96.0, Kind::Res)),
                "dpcm" => Some((v * 2.54 / 96.0, Kind::Res)),
                _ => r(v, u).map(|px| (px, Kind::Len)),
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
            let q = math_sum(t, pos, r)?;
            matches!(t.get(*pos), Some(Token::CloseParen)).then(|| *pos += 1)?;
            Some(q)
        }
        Token::Function(f) if crate::tree_counting::is_function(f) && matches!(t.get(*pos + 1), Some(Token::CloseParen)) => {
            *pos += 2;
            r(0.0, &f.to_ascii_lowercase()).map(|n| (n, Kind::Num))
        }
        Token::Function(f) => {
            let f = f.to_ascii_lowercase();
            *pos += 1;
            let mut args = vec![math_sum(t, pos, r)?];
            while matches!(t.get(*pos), Some(Token::Comma)) {
                *pos += 1;
                args.push(math_sum(t, pos, r)?);
            }
            matches!(t.get(*pos), Some(Token::CloseParen)).then(|| *pos += 1)?;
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
                ("sign", [a]) => return Some((if a.0 > 0.0 { 1.0 } else if a.0 < 0.0 { -1.0 } else { a.0 }, Kind::Num)),
                _ => return None,
            };
            Some((v, kind))
        }
        _ => None,
    }
}

fn math_sum(t: &[&Token], pos: &mut usize, r: &dyn Fn(f64, &str) -> Option<f64>) -> Option<Quantity> {
    let mut acc = math_product(t, pos, r)?;
    while let Some(Token::Delim(op @ ('+' | '-'))) = t.get(*pos).map(|t| *t) {
        *pos += 1;
        let q = math_product(t, pos, r)?;
        if q.1 != acc.1 {
            return None;
        }
        acc.0 = if *op == '+' { acc.0 + q.0 } else { acc.0 - q.0 };
    }
    Some(acc)
}

fn math_product(t: &[&Token], pos: &mut usize, r: &dyn Fn(f64, &str) -> Option<f64>) -> Option<Quantity> {
    let mut acc = math_unit(t, pos, r)?;
    while let Some(Token::Delim(op @ ('*' | '/'))) = t.get(*pos).map(|t| *t) {
        *pos += 1;
        let q = math_unit(t, pos, r)?;
        acc = match *op {
            '*' if acc.1 == Kind::Num => (acc.0 * q.0, q.1),
            '*' if q.1 == Kind::Num => (acc.0 * q.0, acc.1),
            '/' if q.1 == Kind::Num && q.0 != 0.0 => (acc.0 / q.0, acc.1),
            _ => return None,
        };
    }
    Some(acc)
}

/// The typed value of a `style()` range operand: a custom property of the
/// container, or a number / dimension / percentage / math function (its
/// `var()` references read the container's custom properties).
fn style_operand(toks: &[Token], src: &dyn StyleSource, n: NodeId, ev: &Ev) -> Option<Quantity> {
    let mut v: Vec<Token> = toks.iter().filter(|t| !matches!(t, Token::Whitespace)).cloned().collect();
    if let [Token::Ident(name)] = v.as_slice() {
        if name.starts_with("--") {
            v = src.custom_property(n, name)??.into_iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
        }
    }
    if v.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var"))) {
        v = src.substitute(n, &v)?.into_iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
    }
    // `env(safe-area-inset-*)` is 0px here.
    let mut flat: Vec<Token> = Vec::with_capacity(v.len());
    let mut i = 0;
    while i < v.len() {
        if matches!(&v[i], Token::Function(f) if f.eq_ignore_ascii_case("env")) {
            let mut depth = 1;
            let mut j = i + 1;
            while j < v.len() && depth > 0 {
                match v[j] {
                    Token::OpenParen | Token::Function(_) => depth += 1,
                    Token::CloseParen => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            if depth != 0 || !matches!(v.get(i + 1), Some(Token::Ident(name)) if name.to_ascii_lowercase().starts_with("safe-area-inset-")) {
                return None;
            }
            flat.push(Token::Dimension(0.0, "px".into()));
            i = j;
        } else {
            flat.push(v[i].clone());
            i += 1;
        }
    }
    if flat.is_empty() || matches!(flat[0], Token::OpenParen) {
        return None;
    }
    let [font_size, lh, root_font_size, root_lh] = src.font_metrics(n);
    let probe = ContainerInfo { font_size, lh, root_font_size, root_lh, ..Default::default() };
    let resolve = |x: f64, u: &str| length_px(x as f32, &u.to_ascii_lowercase(), &probe, ev.env, ev.basis).map(f64::from);
    let refs: Vec<&Token> = flat.iter().collect();
    let mut pos = 0;
    let q = math_unit(&refs, &mut pos, &resolve)?;
    (pos == refs.len()).then_some(q)
}

fn compare_quantities(a: Quantity, b: Quantity, op: Op) -> bool {
    // A unitless zero is a valid length.
    let (a, b) = match (a, b) {
        ((z, Kind::Num), (y, Kind::Len)) if z == 0.0 => ((0.0, Kind::Len), (y, Kind::Len)),
        ((x, Kind::Len), (z, Kind::Num)) if z == 0.0 => ((x, Kind::Len), (0.0, Kind::Len)),
        other => other,
    };
    if a.1 != b.1 {
        return false;
    }
    let eq = (a.0 - b.0).abs() <= 1e-9 * a.0.abs().max(b.0.abs()).max(1.0);
    match op {
        Op::Eq => eq,
        Op::Lt => a.0 < b.0 && !eq,
        Op::Le => a.0 < b.0 || eq,
        Op::Gt => a.0 > b.0 && !eq,
        Op::Ge => a.0 > b.0 || eq,
    }
}

fn op_at(toks: &[&Token], i: usize) -> Option<(Op, usize)> {
    match (toks.get(i), toks.get(i + 1)) {
        (Some(Token::Delim('<')), Some(Token::Delim('='))) => Some((Op::Le, 2)),
        (Some(Token::Delim('>')), Some(Token::Delim('='))) => Some((Op::Ge, 2)),
        (Some(Token::Delim('<')), _) => Some((Op::Lt, 1)),
        (Some(Token::Delim('>')), _) => Some((Op::Gt, 1)),
        (Some(Token::Delim('=')), _) => Some((Op::Eq, 1)),
        _ => None,
    }
}

fn op_text(op: Op) -> &'static str {
    match op {
        Op::Lt => "<",
        Op::Le => "<=",
        Op::Eq => "=",
        Op::Ge => ">=",
        Op::Gt => ">",
    }
}

fn flip(op: Op) -> Op {
    match op {
        Op::Lt => Op::Gt,
        Op::Le => Op::Ge,
        Op::Gt => Op::Lt,
        Op::Ge => Op::Le,
        Op::Eq => Op::Eq,
    }
}

/// A style feature: `--name: value`, `--name`, or a range comparison of
/// operands (`a < b`, `a < b <= c`).
fn style_feature(inner: &[&Token]) -> Option<Condition> {
    match inner {
        [Token::Ident(n)] if n.starts_with("--") => Some(Condition::Style(n.clone(), None)),
        [Token::Ident(n), Token::Colon, rest @ ..] if n.starts_with("--") => {
            if rest.iter().any(|t| matches!(t, Token::Semicolon)) {
                return None;
            }
            // A trailing `!important` is dropped.
            let rest = match rest {
                [head @ .., Token::Delim('!'), Token::Ident(i)] if i.eq_ignore_ascii_case("important") => head,
                _ => rest,
            };
            Some(Condition::Style(n.clone(), Some(rest.iter().map(|t| (*t).clone()).collect())))
        }
        [Token::Ident(_), Token::Colon, ..] => None,
        _ => style_range(inner),
    }
}

/// `a op b [op c]` where each operand is a custom property, a value or a
/// math function; the operators of a chain point the same way.
fn style_range(inner: &[&Token]) -> Option<Condition> {
    let mut ops: Vec<(usize, Op, usize)> = Vec::new();
    let (mut depth, mut i) = (0usize, 0usize);
    while i < inner.len() {
        match inner[i] {
            Token::OpenParen | Token::Function(_) => depth += 1,
            Token::CloseParen => depth = depth.saturating_sub(1),
            _ if depth == 0 => {
                if let Some((op, n)) = op_at(inner, i) {
                    ops.push((i, op, n));
                    i += n;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if ops.is_empty() || ops.len() > 2 {
        return None;
    }
    if ops.len() == 2 {
        let same = matches!((ops[0].1, ops[1].1), (Op::Lt | Op::Le, Op::Lt | Op::Le) | (Op::Gt | Op::Ge, Op::Gt | Op::Ge));
        if !same {
            return None;
        }
    }
    let mut operands: Vec<Vec<Token>> = Vec::new();
    let mut start = 0;
    for (at, _, n) in &ops {
        operands.push(inner[start..*at].iter().map(|t| (*t).clone()).collect());
        start = at + n;
    }
    operands.push(inner[start..].iter().map(|t| (*t).clone()).collect());
    for o in &operands {
        // (A comma inside a function, as in a `var()` fallback, is fine.)
        let mut depth = 0usize;
        let stray = o.iter().any(|t| {
            match t {
                Token::OpenParen | Token::Function(_) => depth += 1,
                Token::CloseParen => depth = depth.saturating_sub(1),
                _ => {}
            }
            depth == 0 && matches!(t, Token::Semicolon | Token::Colon | Token::Comma | Token::Delim('!' | '<' | '>' | '='))
        });
        if o.is_empty() || stray {
            return None;
        }
    }
    let mut text = String::new();
    for (k, o) in operands.iter().enumerate() {
        if k > 0 {
            text.push(' ');
            text.push_str(op_text(ops[k - 1].1));
            text.push(' ');
        }
        let refs: Vec<&Token> = o.iter().collect();
        text.push_str(&ser(&refs));
    }
    Some(Condition::StyleRange(operands, ops.iter().map(|o| o.1).collect(), text))
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

/// A `scroll-state()` feature: `stuck`, `snapped`, `scrollable` or
/// `scrolled`, with an optional value.
fn scroll_feature(inner: &[&Token]) -> Option<Condition> {
    let kind = |n: &str| match n.to_ascii_lowercase().as_str() {
        "stuck" => Some(ScrollFeature::Stuck),
        "snapped" => Some(ScrollFeature::Snapped),
        "scrollable" => Some(ScrollFeature::Scrollable),
        "scrolled" => Some(ScrollFeature::Scrolled),
        _ => None,
    };
    match inner {
        [Token::Ident(n)] => kind(n).map(|k| Condition::Scroll(k, None)),
        [Token::Ident(n), Token::Colon, Token::Ident(v)] => {
            let k = kind(n)?;
            let v = v.to_ascii_lowercase();
            let ok = match k {
                ScrollFeature::Snapped => matches!(v.as_str(), "none" | "x" | "y" | "block" | "inline" | "both"),
                _ => {
                    matches!(v.as_str(), "none" | "x" | "y" | "block" | "inline" | "block-start" | "block-end" | "inline-start" | "inline-end")
                        || SIDES.contains(&v.as_str())
                }
            };
            ok.then(|| Condition::Scroll(k, Some(v)))
        }
        _ => None,
    }
}

/// A fallback value of `anchored(fallback: ...)`: `none`, a `@position-try`
/// name with try tactics, or a `position-area`. Returns its canonical text.
fn anchored_fallback_value(rest: &[&Token]) -> Option<String> {
    if rest.is_empty() { return None; }
    let words: Vec<String> = rest.iter().map(|t| match t { Token::Ident(w) => Some(if w.starts_with("--") { w.clone() } else { w.to_ascii_lowercase() }), _ => None }).collect::<Option<_>>()?;
    if words.len() == 1 && words[0] == "none" { return Some("none".into()); }
    let tactic = |w: &str| matches!(w, "flip-block" | "flip-inline" | "flip-start" | "flip-x" | "flip-y");
    let dashed = words.iter().filter(|w| w.starts_with("--")).count();
    if words.iter().all(|w| w.starts_with("--") || tactic(w)) {
        let unique = words.iter().enumerate().all(|(i, w)| !words[..i].contains(w));
        let name_at_edge = dashed == 0 || words.first().is_some_and(|w| w.starts_with("--")) || words.last().is_some_and(|w| w.starts_with("--"));
        return (dashed <= 1 && unique && name_at_edge).then(|| words.join(" "));
    }
    let area_word = |w: &str| {
        let w = w.strip_prefix("span-").unwrap_or(w);
        let w = w.strip_prefix("self-").unwrap_or(w);
        matches!(w, "left" | "right" | "top" | "bottom" | "center" | "start" | "end" | "all" | "x-start" | "x-end" | "y-start" | "y-end"
            | "block-start" | "block-end" | "inline-start" | "inline-end")
    };
    (words.len() <= 2 && words.iter().all(|w| area_word(w))).then(|| words.join(" "))
}

/// An `anchored()` feature: `fallback` with an optional value.
fn anchored_feature(inner: &[&Token]) -> Option<Condition> {
    match inner {
        [Token::Ident(n)] if n.eq_ignore_ascii_case("fallback") => Some(Condition::Anchored(None)),
        [Token::Ident(n), Token::Colon, rest @ ..] if n.eq_ignore_ascii_case("fallback") => anchored_fallback_value(rest).map(|v| Condition::Anchored(Some(v))),
        _ => None,
    }
}

/// `(name)`, `(name: value)` or the range forms.
fn feature(inner: &[&Token]) -> Option<Condition> {
    let name_text = |n: &str| n.to_ascii_lowercase();
    if let [Token::Ident(n)] = inner {
        let (f, prefix) = feature_name(&n.to_ascii_lowercase())?;
        return prefix.is_none().then(|| Condition::Size(f, Vec::new(), format!("({})", name_text(n))));
    }
    if let [Token::Ident(n), Token::Colon, rest @ ..] = inner {
        let (f, prefix) = feature_name(&n.to_ascii_lowercase())?;
        let v = value(f, rest)?;
        return Some(Condition::Size(f, vec![(prefix.unwrap_or(Op::Eq), v)], format!("({}: {})", name_text(n), ser(rest))));
    }
    // Range: `name op value`, `value op name` or `v1 op name op v2`.
    let ops: Vec<(usize, Op, usize)> = (0..inner.len()).filter_map(|i| op_at(inner, i).map(|(o, n)| (i, o, n))).collect();
    // Skip the `=` of `<=` / `>=` counted again on its own.
    let ops: Vec<(usize, Op, usize)> = ops.iter().copied().filter(|(i, _, _)| !ops.iter().any(|(j, _, n)| *n == 2 && j + 1 == *i)).collect();
    match ops.as_slice() {
        [(i, op, n)] => {
            let (left, right) = (&inner[..*i], &inner[i + n..]);
            if let [Token::Ident(name)] = left {
                let (f, None) = feature_name(&name.to_ascii_lowercase())? else { return None };
                let v = value(f, right)?;
                return Some(Condition::Size(f, vec![(*op, v)], format!("({} {} {})", name_text(name), op_text(*op), ser(right))));
            }
            if let [Token::Ident(name)] = right {
                let (f, None) = feature_name(&name.to_ascii_lowercase())? else { return None };
                let v = value(f, left)?;
                return Some(Condition::Size(f, vec![(flip(*op), v)], format!("({} {} {})", ser(left), op_text(*op), name_text(name))));
            }
            None
        }
        [(i, a, n), (j, b, m)] => {
            let (left, mid, right) = (&inner[..*i], &inner[i + n..*j], &inner[j + m..]);
            let [Token::Ident(name)] = mid else { return None };
            let (f, None) = feature_name(&name.to_ascii_lowercase())? else { return None };
            let same_direction = matches!((a, b), (Op::Lt | Op::Le, Op::Lt | Op::Le) | (Op::Gt | Op::Ge, Op::Gt | Op::Ge));
            if !same_direction {
                return None;
            }
            let (lv, rv) = (value(f, left)?, value(f, right)?);
            let text = format!("({} {} {} {} {})", ser(left), op_text(*a), name_text(name), op_text(*b), ser(right));
            Some(Condition::Size(f, vec![(flip(*a), lv), (*b, rv)], text))
        }
        _ => None,
    }
}

/// What a condition is evaluated against.
struct Ev<'a> {
    size: Option<&'a ContainerInfo>,
    style: Option<(&'a dyn StyleSource, NodeId)>,
    env: &'a crate::MediaEnv,
    /// What `cq*` units resolve against (physical width and height).
    basis: (f32, f32),
    /// The flat-tree parent element of the container (`inherit`).
    parent: Option<NodeId>,
    /// The container and the element being matched, for `sibling-index()`
    /// and `sibling-count()`, which count the container's siblings.
    tree: Option<(&'a Document, NodeId, NodeId)>,
}

impl Ev<'_> {
    fn position(&self) -> Option<(u32, u32)> {
        let (doc, container, reader) = self.tree?;
        if let Some(parent) = doc.parent(container) {
            crate::tree_counting::note_read(parent, reader);
        }
        Some(crate::tree_counting::position(doc, container))
    }
}

impl Condition {
    /// The canonical text; `nested`: as an operand, where a feature
    /// without parentheses needs them.
    fn text(&self, nested: bool) -> String {
        match self {
            Condition::Not(c) => {
                let t = format!("not {}", c.text(true));
                if nested { format!("({t})") } else { t }
            }
            Condition::And(l) | Condition::Or(l) => {
                let word = if matches!(self, Condition::And(_)) { " and " } else { " or " };
                let t = l.iter().map(|c| c.text(true)).collect::<Vec<_>>().join(word);
                if nested { format!("({t})") } else { t }
            }
            Condition::Size(_, _, t) | Condition::Unknown(t) => t.clone(),
            Condition::Style(n, v) => {
                let t = match v {
                    None => escape_ident(n),
                    Some(v) => {
                        let toks: Vec<&Token> = v.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                        format!("{}: {}", escape_ident(n), ser(&toks))
                    }
                };
                if nested { format!("({t})") } else { t }
            }
            Condition::StyleRange(_, _, t) => {
                if nested { format!("({t})") } else { t.clone() }
            }
            Condition::Group(c) => format!("({})", c.text(false)),
            Condition::Scroll(k, v) => {
                let name = match k {
                    ScrollFeature::Stuck => "stuck",
                    ScrollFeature::Snapped => "snapped",
                    ScrollFeature::Scrollable => "scrollable",
                    ScrollFeature::Scrolled => "scrolled",
                };
                let t = match v {
                    None => name.to_string(),
                    Some(v) => format!("{name}: {v}"),
                };
                if nested { format!("({t})") } else { t }
            }
            Condition::Anchored(v) => {
                let t = match v {
                    None => "fallback".to_string(),
                    Some(v) => format!("fallback: {v}"),
                };
                if nested { format!("({t})") } else { t }
            }
            Condition::Wrapped(name, c) => format!("{name}({})", c.text(false)),
        }
    }

    fn has_unknown(&self) -> bool {
        match self {
            Condition::Unknown(_) => true,
            Condition::Not(c) | Condition::Wrapped(_, c) | Condition::Group(c) => c.has_unknown(),
            Condition::And(l) | Condition::Or(l) => l.iter().any(Condition::has_unknown),
            _ => false,
        }
    }

    /// (uses size features, uses style features).
    fn uses(&self) -> (bool, bool) {
        match self {
            Condition::Not(c) | Condition::Wrapped(_, c) | Condition::Group(c) => c.uses(),
            Condition::And(l) | Condition::Or(l) => l.iter().fold((false, false), |a, c| {
                let b = c.uses();
                (a.0 || b.0, a.1 || b.1)
            }),
            Condition::Size(..) | Condition::Scroll(..) | Condition::Anchored(..) => (true, false),
            Condition::Style(..) | Condition::StyleRange(..) => (false, true),
            Condition::Unknown(_) => (false, false),
        }
    }

    /// The attributes `attr()` reads in the values of `style()` queries.
    fn attributes(&self, out: &mut Vec<String>) {
        match self {
            Condition::Not(c) | Condition::Wrapped(_, c) | Condition::Group(c) => c.attributes(out),
            Condition::And(l) | Condition::Or(l) => l.iter().for_each(|c| c.attributes(out)),
            Condition::Style(_, Some(value)) => {
                let mut tokens = value.iter();
                while let Some(t) = tokens.next() {
                    if matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("attr")) {
                        if let Some(Token::Ident(name)) = tokens.clone().find(|t| !matches!(t, Token::Whitespace)) {
                            out.push(name.clone());
                            if name.bytes().any(|b| b.is_ascii_uppercase()) {
                                out.push(name.to_ascii_lowercase());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// The axes the condition needs a container to support.
    fn axes(&self, a: &mut Axes) {
        match self {
            Condition::Not(c) | Condition::Wrapped(_, c) | Condition::Group(c) => c.axes(a),
            Condition::And(l) | Condition::Or(l) => l.iter().for_each(|c| c.axes(a)),
            Condition::Size(f, ..) => match f {
                Feature::Width => a.w = true,
                Feature::Height => a.h = true,
                Feature::InlineSize => a.i = true,
                Feature::BlockSize => a.b = true,
                Feature::AspectRatio | Feature::Orientation => {
                    a.w = true;
                    a.h = true;
                }
            },
            Condition::Style(..) | Condition::StyleRange(..) => a.style = true,
            Condition::Scroll(..) => a.scroll = true,
            Condition::Anchored(..) => a.anchored = true,
            Condition::Unknown(_) => {}
        }
    }

    /// Kleene evaluation against a container's size (`None`: not a size
    /// container) and custom properties: `None` is unknown.
    fn eval(&self, ev: &Ev) -> Option<bool> {
        match self {
            Condition::Not(x) => x.eval(ev).map(|v| !v),
            Condition::And(l) => {
                let mut out = Some(true);
                for x in l {
                    match x.eval(ev) {
                        Some(false) => return Some(false),
                        None => out = None,
                        _ => {}
                    }
                }
                out
            }
            Condition::Or(l) => {
                let mut out = Some(false);
                for x in l {
                    match x.eval(ev) {
                        Some(true) => return Some(true),
                        None => out = None,
                        _ => {}
                    }
                }
                out
            }
            Condition::Wrapped(_, c) | Condition::Group(c) => c.eval(ev),
            Condition::Unknown(_) => None,
            Condition::StyleRange(operands, ops, _) => {
                let (src, n) = ev.style?;
                let mut quantities = Vec::with_capacity(operands.len());
                for o in operands {
                    match style_operand(o, src, n, ev) {
                        Some(q) => quantities.push(q),
                        None => return Some(false),
                    }
                }
                Some(ops.iter().enumerate().all(|(i, op)| compare_quantities(quantities[i], quantities[i + 1], *op)))
            }
            Condition::Style(name, want) => {
                let (src, n) = ev.style?;
                let have = src.custom_property(n, name)?;
                let Some(w) = want else { return Some(have.is_some()) };
                // (`!important` is no part of the value compared.)
                let bare: Vec<&Token> = w.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                if let [Token::Ident(k)] = bare.as_slice() {
                    let k = k.to_ascii_lowercase();
                    if matches!(k.as_str(), "initial" | "inherit" | "unset") {
                        if let Some(target) = src.keyword_value(n, ev.parent, name, &k) {
                            return Some(match (target, have) {
                                (None, None) => true,
                                (Some(t), Some(h)) => src.same_value(&t, &h),
                                _ => false,
                            });
                        }
                    }
                }
                // `var()` in the query reads the container's own custom
                // properties; an unresolvable reference makes the value
                // guaranteed-invalid.
                let attr = w.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("attr")));
                let mut w = if attr || w.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var"))) {
                    let substituted = match ev.tree {
                        Some((doc, ..)) => src.substitute_on(doc, n, w),
                        None => src.substitute(n, w),
                    };
                    match substituted {
                        Some(v) => v,
                        None => return Some(have.is_none()),
                    }
                } else {
                    w.clone()
                };
                let Some(h) = have else { return Some(false) };
                if crate::tree_counting::used_in(&w) {
                    w = crate::tree_counting::resolve(&w, ev.position()?);
                }
                // A registered property compares by computed value.
                if w.iter().any(|t| matches!(t, Token::Dimension(_, u) if u.len() >= 3 && u.as_bytes()[..2].eq_ignore_ascii_case(b"cq"))) {
                    let probe = ContainerInfo::default();
                    for t in w.iter_mut() {
                        if let Token::Dimension(v, u) = t {
                            if let Some(px) = length_px(*v, &u.to_ascii_lowercase(), &probe, ev.env, ev.basis).filter(|_| u.len() >= 3 && u.as_bytes()[..2].eq_ignore_ascii_case(b"cq")) {
                                *t = Token::Dimension(px, "px".into());
                            }
                        }
                    }
                }
                match src.compute_value(n, name, &w, (ev.env.width, ev.env.height)) {
                    Some(Some(computed)) => w = computed,
                    Some(None) => return Some(false),
                    None => {}
                }
                Some(src.same_value(&w, &h))
            }
            Condition::Anchored(want) => {
                let applied = ev.size?.anchored.as_ref()?.fallback.as_deref();
                Some(match want.as_deref() {
                    None => applied.is_some(),
                    Some("none") => applied.is_none(),
                    Some(v) => applied == Some(v),
                })
            }
            Condition::Scroll(kind, want) => {
                let c = ev.size?;
                let s = c.scroll_state.as_ref()?;
                Some(eval_scroll(*kind, want.as_deref(), s, c.vertical))
            }
            Condition::Size(f, cmps, _) => {
                let c = ev.size?;
                let actual = match f {
                    Feature::Width => c.physical(true)?,
                    Feature::Height => c.physical(false)?,
                    Feature::InlineSize => if c.no_size { return None } else { c.inline_size() },
                    Feature::BlockSize => c.block_size().filter(|_| !c.no_size)?,
                    Feature::AspectRatio => {
                        let (w, h) = (c.physical(true)?, c.physical(false)?);
                        if h <= 0.0 {
                            return None;
                        }
                        w / h
                    }
                    Feature::Orientation => {
                        let (w, h) = (c.physical(true)?, c.physical(false)?);
                        let want = match cmps.first() {
                            Some((Op::Eq, Value::Ident(o))) => o.as_str(),
                            _ => return None,
                        };
                        return match want {
                            "portrait" => Some(h >= w),
                            "landscape" => Some(w > h),
                            _ => None,
                        };
                    }
                };
                if cmps.is_empty() {
                    return Some(actual != 0.0);
                }
                for (op, v) in cmps {
                    let resolved;
                    let v = if let Value::Var(toks) = v {
                        let (src, n) = ev.style?;
                        let sub = src.substitute(n, toks)?;
                        let refs: Vec<&Token> = sub.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                        if refs.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var"))) {
                            return None;
                        }
                        resolved = value(*f, &refs)?;
                        &resolved
                    } else {
                        v
                    };
                    let want = match (f, v) {
                        (Feature::AspectRatio, Value::Ratio(r)) => *r,
                        (Feature::AspectRatio, Value::Dim(n, u)) if u.is_empty() => *n,
                        (Feature::AspectRatio, _) => return None,
                        (_, Value::Dim(n, u)) => length_px(*n, u, c, ev.env, ev.basis)?,
                        (_, Value::Math(toks)) => {
                            let refs: Vec<&Token> = toks.iter().collect();
                            let mut pos = 0;
                            let resolve = |v: f64, u: &str| {
                                if crate::tree_counting::is_function(u) {
                                    let (index, count) = ev.position()?;
                                    return Some(f64::from(if u == "sibling-index" { index } else { count }));
                                }
                                length_px(v as f32, &u.to_ascii_lowercase(), c, ev.env, ev.basis).map(f64::from)
                            };
                            let (v, k) = math_unit(&refs, &mut pos, &resolve)?;
                            if pos != refs.len() || k != Kind::Len {
                                return None;
                            }
                            v as f32
                        }
                        _ => return None,
                    };
                    let ok = match op {
                        Op::Lt => actual < want,
                        Op::Le => actual <= want,
                        Op::Eq => actual == want,
                        Op::Ge => actual >= want,
                        Op::Gt => actual > want,
                    };
                    if !ok {
                        return Some(false);
                    }
                }
                Some(true)
            }
        }
    }
}

fn eval_scroll(kind: ScrollFeature, want: Option<&str>, s: &ScrollInfo, vertical: bool) -> bool {
    let sides = match kind {
        ScrollFeature::Stuck => s.stuck,
        ScrollFeature::Scrollable => s.scrollable,
        ScrollFeature::Scrolled => s.scrolled,
        ScrollFeature::Snapped => {
            let (x, y) = (s.snapped[0], s.snapped[1]);
            return match want {
                None => x || y,
                Some("none") => !x && !y,
                Some("x") => x,
                Some("y") => y,
                Some("block") => if vertical { x } else { y },
                Some("inline") => if vertical { y } else { x },
                Some("both") => x && y,
                _ => false,
            };
        }
    };
    let any = sides.iter().any(|v| *v);
    match want {
        None => any,
        Some("none") => !any,
        Some("x") => sides[1] || sides[3],
        Some("y") => sides[0] || sides[2],
        Some("block") => sides[s.logical[0]] || sides[s.logical[1]],
        Some("inline") => sides[s.logical[2]] || sides[s.logical[3]],
        Some("block-start") => sides[s.logical[0]],
        Some("block-end") => sides[s.logical[1]],
        Some("inline-start") => sides[s.logical[2]],
        Some("inline-end") => sides[s.logical[3]],
        Some(side) => SIDES.iter().position(|x| *x == side).is_some_and(|i| sides[i]),
    }
}

/// A query length in px; relative units use the container's font and
/// the viewport.
fn length_px(v: f32, unit: &str, c: &ContainerInfo, env: &crate::MediaEnv, basis: (f32, f32)) -> Option<f32> {
    let fs = if c.font_size > 0.0 { c.font_size } else { 16.0 };
    let root = if c.root_font_size > 0.0 { c.root_font_size } else { 16.0 };
    let r = ContainerInfo::ratio_or;
    let (bw, bh) = basis;
    // Logical container units follow the container's writing mode.
    let (bi, bb) = if c.vertical { (bh, bw) } else { (bw, bh) };
    Some(match unit {
        "" if v == 0.0 => 0.0,
        "px" => v,
        "em" => v * fs,
        "rem" => v * root,
        "ex" => v * r(c.ex, fs, 0.5),
        "rex" => v * r(c.root_ex, root, 0.5),
        "ch" => v * r(c.ch, fs, 0.5),
        "rch" => v * r(c.root_ch, root, 0.5),
        "ic" => v * r(c.ic, fs, 1.0),
        "ric" => v * r(c.root_ic, root, 1.0),
        "cap" => v * r(c.cap, fs, 0.7),
        "rcap" => v * r(c.root_cap, root, 0.7),
        "lh" => v * r(c.lh, fs, 1.2),
        "rlh" => v * r(c.root_lh, root, 1.2),
        "vw" | "svw" | "lvw" | "dvw" | "vi" | "svi" | "lvi" | "dvi" => v * env.width / 100.0,
        "vh" | "svh" | "lvh" | "dvh" | "vb" | "svb" | "lvb" | "dvb" => v * env.height / 100.0,
        "vmin" | "svmin" | "lvmin" | "dvmin" => v * env.width.min(env.height) / 100.0,
        "vmax" | "svmax" | "lvmax" | "dvmax" => v * env.width.max(env.height) / 100.0,
        "cqw" => v * bw / 100.0,
        "cqh" => v * bh / 100.0,
        "cqi" => v * bi / 100.0,
        "cqb" => v * bb / 100.0,
        "cqmin" => v * bw.min(bh) / 100.0,
        "cqmax" => v * bw.max(bh) / 100.0,
        "pt" => v * 4.0 / 3.0,
        "pc" => v * 16.0,
        "in" => v * 96.0,
        "cm" => v * 96.0 / 2.54,
        "mm" => v * 96.0 / 25.4,
        "q" => v * 96.0 / 101.6,
        _ => return None,
    })
}

/// The flat-tree parent element.
fn parent_element(doc: &Document, node: NodeId) -> Option<NodeId> {
    let p = doc.flat_parent(node)?;
    doc.element(p).map(|_| p)
}

/// Custom properties and container names of the elements styled so far
/// (style queries look at ancestors of the element being styled).
pub trait StyleSource {
    /// `container-name`s of `n`; `None` when it has no style yet.
    fn container_names(&self, n: NodeId) -> Option<Vec<String>>;
    /// The computed value of custom property `name` on `n`: `Some(None)`
    /// when it is not set, `None` when `n` has no style yet.
    fn custom_property(&self, n: NodeId, name: &str) -> Option<Option<Vec<Token>>>;
    /// Whether `n` is a size container (`container-type: size` /
    /// `inline-size`), and whether it is inline (no box to query).
    fn size_container(&self, _n: NodeId) -> Option<(bool, bool)> {
        None
    }
    /// `value` with its `var()` references replaced by the custom
    /// properties of `n` (`None` when it has none or cannot be resolved).
    fn substitute(&self, _n: NodeId, _value: &[Token]) -> Option<Vec<Token>> {
        None
    }
    /// Like [`Self::substitute`], with `attr()` reading the attributes of
    /// `n` too.
    fn substitute_on(&self, _doc: &Document, n: NodeId, value: &[Token]) -> Option<Vec<Token>> {
        self.substitute(n, value)
    }
    /// The value a CSS-wide keyword (`initial`, `inherit`, `unset`) gives
    /// custom property `name` on `n`: `Some(None)` is the guaranteed-invalid
    /// value; `None` when this source cannot tell.
    fn keyword_value(&self, _n: NodeId, _parent: Option<NodeId>, _name: &str, _keyword: &str) -> Option<Option<Vec<Token>>> {
        None
    }
    /// `value` computed like the registered property `name` on `n` (`None`:
    /// not registered; `Some(None)`: the value does not match its syntax).
    /// `viewport` is what viewport units resolve against.
    fn compute_value(&self, _n: NodeId, _name: &str, _value: &[Token], _viewport: (f32, f32)) -> Option<Option<Vec<Token>>> {
        None
    }
    /// The computed font size and line height of `n`, then of the root
    /// element, in px (`0`: unknown, the usual ratios apply).
    fn font_metrics(&self, _n: NodeId) -> [f32; 4] {
        [16.0, 0.0, 16.0, 0.0]
    }
    /// Do two values compute to the same value (same tokens, or the same
    /// color)?
    fn same_value(&self, a: &[Token], b: &[Token]) -> bool {
        let strip = |v: &[Token]| -> Vec<Token> { v.iter().filter(|t| !matches!(t, Token::Whitespace)).cloned().collect() };
        strip(a) == strip(b)
    }
}

/// Does every query hold for `node` (`pseudo`: the rule styles one of its
/// pseudo-elements, so the element itself may be the container)?
pub fn matches(
    queries: &[ContainerQuery],
    doc: &Document,
    node: NodeId,
    pseudo: bool,
    state: &MatchState,
    style: Option<&dyn StyleSource>,
    env: &crate::MediaEnv,
) -> bool {
    queries.iter().all(|q| q.clauses.iter().any(|c| clause_matches(c, doc, node, pseudo, state, style, env)))
}

fn clause_matches(cl: &Clause, doc: &Document, node: NodeId, pseudo: bool, state: &MatchState, style: Option<&dyn StyleSource>, env: &crate::MediaEnv) -> bool {
    let mut axes = Axes::default();
    if let Some(c) = &cl.condition {
        // A feature nothing here knows leaves no container eligible.
        if c.has_unknown() {
            return false;
        }
        c.axes(&mut axes);
        if !axes.size() && !axes.style && !axes.scroll && !axes.anchored {
            return false;
        }
    }
    let needs_size = axes.size();
    // The rules of a pseudo-element are matched before its element has a style:
    // what the tree holds then is nothing or, on a restyle, the old one.
    let size_container = |n: NodeId| style.filter(|_| n != node).and_then(|s| s.size_container(n));
    let mut cur = if pseudo { Some(node) } else { parent_element(doc, node) };
    while let Some(n) = cur {
        // (A container the styles now give no box has a stale measurement.)
        let size = state.containers.get(&n).filter(|_| !size_container(n).is_some_and(|(is_container, no_box)| is_container && no_box));
        let name_ok = |names: &[String]| cl.name.as_ref().is_none_or(|name| names.iter().any(|x| x == name));
        let candidate = if needs_size || axes.scroll || axes.anchored {
            size.is_some_and(|c| {
                name_ok(&c.names)
                    && (!needs_size || c.has_axes(&axes))
                    && (!axes.scroll || c.scroll_state.is_some())
                    && (!axes.anchored || c.anchored.is_some())
            })
        } else {
            // Every element is a style container.
            match &cl.name {
                None => true,
                Some(name) => match style.and_then(|s| s.container_names(n)) {
                    Some(names) => names.iter().any(|x| x == name),
                    None => size.is_some_and(|c| c.names.iter().any(|x| x == name)),
                },
            }
        };
        if candidate {
            let Some(condition) = &cl.condition else { return true };
            let basis = if cl.cq_units { unit_basis(doc, n, state, env) } else { (env.width, env.height) };
            let ev = Ev { size, style: style.map(|s| (s, n)), env, basis, parent: parent_element(doc, n), tree: Some((doc, n, node)) };
            return condition.eval(&ev) == Some(true);
        }
        // (The nearest size container has no box: size queries fail.)
        if needs_size && size.is_none() {
            if let Some((true, inline)) = size_container(n) {
                let named = cl.name.as_ref().is_none_or(|name| style.and_then(|s| s.container_names(n)).is_some_and(|names| names.iter().any(|x| x == name)));
                let svg_content = doc.element(n).is_some_and(|e| e.ns == rabbithole_dom::Namespace::Svg)
                    && parent_element(doc, n).and_then(|p| doc.element(p)).is_some_and(|e| e.ns == rabbithole_dom::Namespace::Svg);
                if named && (inline || svg_content) {
                    // Size features are unknown there; a style feature can still hold.
                    let Some(condition) = &cl.condition else { return false };
                    let basis = if cl.cq_units { unit_basis(doc, n, state, env) } else { (env.width, env.height) };
                    let ev = Ev { size: None, style: style.map(|s| (s, n)), env, basis, parent: parent_element(doc, n), tree: Some((doc, n, node)) };
                    return condition.eval(&ev) == Some(true);
                }
            }
        }
        cur = parent_element(doc, n);
    }
    false
}

/// The container `cq*` units of `node` resolve against: (width, height)
/// of the nearest container for each axis, else the viewport.
pub fn unit_basis(doc: &Document, node: NodeId, state: &MatchState, env: &crate::MediaEnv) -> (f32, f32) {
    unit_basis_from(doc, parent_element(doc, node), state, env)
}

/// The basis for the pseudo-elements of `node`: the element itself may be
/// their container.
pub fn pseudo_unit_basis(doc: &Document, node: NodeId, state: &MatchState, env: &crate::MediaEnv) -> (f32, f32) {
    unit_basis_from(doc, Some(node), state, env)
}

fn unit_basis_from(doc: &Document, start: Option<NodeId>, state: &MatchState, env: &crate::MediaEnv) -> (f32, f32) {
    let (mut w, mut h) = (None, None);
    if !state.containers.is_empty() {
        let mut cur = start;
        while let Some(n) = cur {
            if let Some(c) = state.containers.get(&n) {
                if w.is_none() {
                    w = c.physical(true);
                }
                if h.is_none() {
                    h = c.physical(false);
                }
                if w.is_some() && h.is_some() {
                    break;
                }
            }
            cur = parent_element(doc, n);
        }
    }
    (w.unwrap_or(env.width), h.unwrap_or(env.height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokenizer::Tokenizer;

    fn eval(prelude: &str, c: &ContainerInfo) -> Option<bool> {
        let q = parse(&Tokenizer::tokenize(prelude)).expect(prelude);
        let env = crate::MediaEnv { width: 800.0, height: 600.0, screen: true, scripting: true };
        let ev = Ev { size: Some(c), style: None, env: &env, basis: (800.0, 600.0), parent: None, tree: None };
        q.clauses[0].condition.as_ref().unwrap().eval(&ev)
    }

    fn text(prelude: &str) -> String {
        parse(&Tokenizer::tokenize(prelude)).expect(prelude).text()
    }

    #[test]
    fn parse_and_evaluate() {
        let inline = ContainerInfo { width: 300.0, height: 100.0, both_axes: false, vertical: false, names: vec!["card".into()], font_size: 10.0, ..Default::default() };
        assert_eq!(eval("(min-width: 200px)", &inline), Some(true));
        assert_eq!(eval("(width > 300px)", &inline), Some(false));
        assert_eq!(eval("(width >= 300px)", &inline), Some(true));
        assert_eq!(eval("(200px < width <= 300px)", &inline), Some(true));
        assert_eq!(eval("(400px > width > 300px)", &inline), Some(false));
        assert_eq!(eval("(30em <= inline-size)", &inline), Some(true));
        // An inline-size container cannot answer height queries.
        assert_eq!(eval("(height > 0px)", &inline), None);
        assert_eq!(eval("not (height > 0px)", &inline), None);
        assert_eq!(eval("(width > 0px) or (height > 0px)", &inline), Some(true));
        let size = ContainerInfo { both_axes: true, ..inline.clone() };
        assert_eq!(eval("(orientation: landscape) and (aspect-ratio > 2/1)", &size), Some(true));
        assert_eq!(eval("style(--x: 1)", &size), None);
        assert_eq!(
            parse(&Tokenizer::tokenize("(style(--x: parent))")).unwrap().clauses[0].condition,
            Some(Condition::Wrapped("style", Box::new(Condition::Style("--x".into(), Some(vec![Token::Ident("parent".into())])))))
        );
        assert_eq!(eval("style(color: red)", &size), None);
        let q = parse(&Tokenizer::tokenize("--bar not style(--bar: baz)")).unwrap();
        assert_eq!(q.clauses[0].name.as_deref(), Some("--bar"));
        let q = parse(&Tokenizer::tokenize("card (width > 1px)")).unwrap();
        assert_eq!(q.clauses[0].name.as_deref(), Some("card"));
        assert!(parse(&Tokenizer::tokenize("none (width > 1px)")).is_none());
        // A name alone is a valid query; nothing at all is not.
        assert!(parse(&Tokenizer::tokenize("card")).is_some());
        assert!(parse(&Tokenizer::tokenize("")).is_none());
        assert!(parse(&Tokenizer::tokenize("(width),")).is_none());
        assert!(parse(&Tokenizer::tokenize("name screen")).is_none());
        assert!(parse(&Tokenizer::tokenize("foo foo (width)")).is_none());
    }

    #[test]
    fn math_in_features_and_units() {
        let size = ContainerInfo { width: 100.0, height: 200.0, both_axes: true, font_size: 10.0, ..Default::default() };
        assert_eq!(eval("(width: calc(10px + 9em))", &size), Some(true));
        assert_eq!(eval("(width < max(10px, 10em))", &size), Some(false));
        assert_eq!(eval("(calc(10px + 9em) <= width < max(30px, 30em))", &size), Some(true));
        // The root font size, the viewport and container units.
        let size = ContainerInfo { root_font_size: 20.0, ..size };
        assert_eq!(eval("(width: 5rem)", &size), Some(true));
        assert_eq!(eval("(width: 12.5vw)", &size), Some(true));
    }

    #[test]
    fn axes_choose_the_container() {
        let inline = ContainerInfo { width: 300.0, height: 100.0, ..Default::default() };
        let size = ContainerInfo { both_axes: true, ..inline.clone() };
        let axes = |q: &str| {
            let mut a = Axes::default();
            parse(&Tokenizer::tokenize(q)).unwrap().clauses[0].condition.as_ref().unwrap().axes(&mut a);
            a
        };
        assert!(inline.has_axes(&axes("(width > 1px)")));
        assert!(!inline.has_axes(&axes("(height > 1px)")));
        assert!(!inline.has_axes(&axes("((width > 1px) or (height > 1px))")));
        assert!(!inline.has_axes(&axes("(orientation: landscape)")));
        assert!(size.has_axes(&axes("(height > 1px)")));
        let vertical = ContainerInfo { vertical: true, ..inline };
        assert!(!vertical.has_axes(&axes("(width > 1px)")));
        assert!(vertical.has_axes(&axes("(height > 1px)")));
    }

    #[test]
    fn anchored_queries_parse_serialize_and_match_the_applied_fallback() {
        assert_eq!(text("anchored(fallback)"), "anchored(fallback)");
        assert_eq!(text("anchored(  (fallback: flip-INLINE) OR ( FALLBACK : --bar  ) )"), "anchored((fallback: flip-inline) or (fallback: --bar))");
        assert_eq!(text("anchored(fallback:--foo)"), "anchored(fallback: --foo)");
        for ok in ["anchored(fallback: none)", "(anchored(fallback: inline-start block-end))", "anchored(not ((fallback: --foo) or (fallback: --bar flip-inline)))",
            "anchored(fallback: flip-x flip-y flip-start flip-block flip-inline)"] {
            assert!(!parse(&Tokenizer::tokenize(ok)).unwrap().has_unknown(), "{ok}");
        }
        for bad in ["anchored(fallback < none)", "anchored(fallback: 0)", "anchored(fallback:)", "anchored(fallback: x-self-start)", "style(anchored(fallback: --foo))", "anchored(style(fallback: top left))"] {
            assert!(parse(&Tokenizer::tokenize(bad)).unwrap().has_unknown(), "{bad}");
        }
        let mut c = ContainerInfo { anchored: Some(AnchoredInfo::default()), ..Default::default() };
        assert_eq!(eval("anchored(fallback)", &c), Some(false));
        assert_eq!(eval("anchored(fallback: none)", &c), Some(true));
        c.anchored = Some(AnchoredInfo { fallback: Some("--bar flip-block".into()) });
        assert_eq!(eval("anchored(fallback)", &c), Some(true));
        assert_eq!(eval("anchored(fallback: --bar flip-block)", &c), Some(true));
        assert_eq!(eval("anchored(fallback: --bar)", &c), Some(false));
        assert_eq!(eval("anchored(fallback: none)", &c), Some(false));
        assert_eq!(eval("anchored(fallback)", &ContainerInfo::default()), None);
    }

    #[test]
    fn serialization() {
        assert_eq!(text("(  wiDTh  )"), "(width)");
        assert_eq!(text("(width:100px)"), "(width: 100px)");
        assert_eq!(text("(   MAX-WIDTH:100px  )"), "(max-width: 100px)");
        assert_eq!(text("(100px>WIDTH>10px)"), "(100px > width > 10px)");
        assert_eq!(text("(10px <=  width  <=  100px)"), "(10px <= width <= 100px)");
        assert_eq!(text("(calc(1em + 1px) >= width >= max(10em, 10px))"), "(calc(1em + 1px) >= width >= max(10em, 10px))");
        assert_eq!(text("(width),(height) ,--foo ,--bar"), "(width), (height), --foo, --bar");
        assert_eq!(text("  --NAMe   "), "--NAMe");
        assert_eq!(text("NAMe   (inline-sizE  < 1300px )"), "NAMe (inline-size < 1300px)");
        assert_eq!(text("not ((width) and (height))"), "not ((width) and (height))");
        assert_eq!(text("STYLE(--foo:bar)"), "style(--foo: bar)");
        assert_eq!(text("scroll-state(stuck:top)"), "scroll-state(stuck: top)");
    }

    #[test]
    fn style_and_scroll_state_features() {
        // An invalid feature makes the whole function unknown.
        let q = parse(&Tokenizer::tokenize("style((unknown) or (--foo: bar))")).unwrap();
        assert!(matches!(q.clauses[0].condition, Some(Condition::Unknown(_))));
        let q = parse(&Tokenizer::tokenize("scroll-state(stuck: auto)")).unwrap();
        assert!(matches!(q.clauses[0].condition, Some(Condition::Unknown(_))));
        let q = parse(&Tokenizer::tokenize("scroll-state((stuck: top) or (scrollable: y))")).unwrap();
        assert!(matches!(q.clauses[0].condition, Some(Condition::Wrapped("scroll-state", _))));
        let mut c = ContainerInfo { width: 10.0, height: 10.0, no_size: true, ..Default::default() };
        c.scroll_state = Some(ScrollInfo { scrollable: [false, false, true, false], logical: [0, 2, 3, 1], ..Default::default() });
        assert_eq!(eval("scroll-state(scrollable: bottom)", &c), Some(true));
        assert_eq!(eval("scroll-state(scrollable: block-end)", &c), Some(true));
        assert_eq!(eval("scroll-state(scrollable: top)", &c), Some(false));
        assert_eq!(eval("scroll-state(stuck: none)", &c), Some(true));
        // It is not a size container.
        assert_eq!(eval("(width > 0px)", &c), None);
    }

    struct Props(Vec<(&'static str, &'static str)>);

    impl StyleSource for Props {
        fn container_names(&self, _n: NodeId) -> Option<Vec<String>> {
            Some(Vec::new())
        }
        fn custom_property(&self, _n: NodeId, name: &str) -> Option<Option<Vec<Token>>> {
            Some(self.0.iter().find(|(k, _)| *k == name).map(|(_, v)| Tokenizer::tokenize(v)))
        }
        fn substitute(&self, _n: NodeId, value: &[Token]) -> Option<Vec<Token>> {
            // `var(--name)` only.
            let mut out = Vec::new();
            let mut i = 0;
            while i < value.len() {
                if let (Token::Function(f), Some(Token::Ident(name))) = (&value[i], value.get(i + 1)) {
                    if f == "var" {
                        out.extend(self.custom_property(0, name)??);
                        i += 3;
                        continue;
                    }
                }
                out.push(value[i].clone());
                i += 1;
            }
            Some(out)
        }
    }

    fn eval_style(prelude: &str, props: Vec<(&'static str, &'static str)>) -> Option<bool> {
        let q = parse(&Tokenizer::tokenize(prelude)).expect(prelude);
        let env = crate::MediaEnv { width: 800.0, height: 600.0, screen: true, scripting: true };
        let src = Props(props);
        let ev = Ev { size: None, style: Some((&src, 0)), env: &env, basis: (800.0, 600.0), parent: None, tree: None };
        q.clauses[0].condition.as_ref().unwrap().eval(&ev)
    }

    #[test]
    fn style_range_queries() {
        // css-conditional-5, style() range syntax: operands are compared
        // when they have the same type.
        assert_eq!(eval_style("style(5 >= calc(3 + 1))", vec![]), Some(true));
        assert_eq!(eval_style("style(1px <= 1em)", vec![]), Some(true));
        assert_eq!(eval_style("style(0 = 0px)", vec![]), Some(true));
        assert_eq!(eval_style("style(0 = 0deg)", vec![]), Some(false));
        assert_eq!(eval_style("style(3px > 3px)", vec![]), Some(false));
        assert_eq!(eval_style("style(3turn > 3deg)", vec![]), Some(true));
        assert_eq!(eval_style("style(3s > 3ms)", vec![]), Some(true));
        assert_eq!(eval_style("style(3dppx > 96dpi)", vec![]), Some(true));
        assert_eq!(eval_style("style(3px > 3)", vec![]), Some(false));
        assert_eq!(eval_style("style(1px >= 1%) or style(1px <= 1%)", vec![]), Some(false));
        assert_eq!(eval_style("style(--x >= --y)", vec![("--x", "3"), ("--y", "3")]), Some(true));
        assert_eq!(eval_style("style(--x > 3px)", vec![("--x", "11px")]), Some(true));
        assert_eq!(eval_style("style(--x <= 10em)", vec![("--x", "10px")]), Some(true));
        assert_eq!(eval_style("style(--x >= 3ms)", vec![("--x", "3px")]), Some(false));
        assert_eq!(eval_style("style(--x + 1 >= --y)", vec![("--x", "5"), ("--y", "3")]), Some(false));
        assert_eq!(eval_style("style(--x >= calc(--y + 1))", vec![("--x", "5"), ("--y", "3")]), Some(false));
        assert_eq!(eval_style("style(var(--x) >= --x)", vec![("--x", "3")]), Some(true));
        assert_eq!(eval_style("style(calc(var(--x) + 1) >= var(--y))", vec![("--x", "5"), ("--y", "3")]), Some(true));
        assert_eq!(eval_style("style(3 < --x <= 5)", vec![("--x", "5")]), Some(true));
        assert_eq!(eval_style("style(--x >= --y > --z)", vec![("--x", "3"), ("--y", "3"), ("--z", "1")]), Some(true));
        assert_eq!(eval_style("style(10px <= 10px < 11px)", vec![]), Some(true));
        assert_eq!(eval_style("style(0px <= env(safe-area-inset-top))", vec![]), Some(true));
        assert_eq!(eval_style("style(--foo >= --bar)", vec![]), Some(false));
        // Valid but not evaluable stays known (false), invalid syntax is unknown.
        assert_eq!(eval_style("not style(--foo < initial)", vec![]), Some(true));
        for bad in ["style(10px < 10em > 10)", "style( < 10em)", "style(10px < 10em !)", "style(10px ! < 10em)", "style(--foo: bar;)"] {
            let q = parse(&Tokenizer::tokenize(bad)).unwrap();
            assert!(matches!(q.clauses[0].condition, Some(Condition::Unknown(_))), "{bad}");
        }
    }

    #[test]
    fn style_values_are_serialized_as_written() {
        let kept = |src: &str| keep_style_values(&text(src), src);
        assert_eq!(kept("style(--foo:2.100  )"), "style(--foo: 2.100)");
        assert_eq!(kept("style(--foo: bar   baz)"), "style(--foo: bar   baz)");
        assert_eq!(kept("style((--a: 1.0) and (--b:  f( 2 )))"), "style((--a: 1.0) and (--b: f( 2 )))");
    }

    #[test]
    fn style_query_serialization_keeps_parentheses() {
        assert_eq!(text("style(5 >= calc(3 + 1))"), "style(5 >= calc(3 + 1))");
        assert_eq!(text("style(100px  > --\\{foo >10px)"), "style(100px > --\\{foo > 10px)");
        assert_eq!(text("style((--foo: bar))"), "style((--foo: bar))");
        assert_eq!(text("style(((--foo: bar)))"), "style(((--foo: bar)))");
        assert_eq!(text("style(( (  (( (--foo )) )  )))"), "style((((((--foo))))))");
        assert_eq!(text("style((not ((--foo: BAR))))"), "style((not ((--foo: BAR))))");
        assert_eq!(text("style(((--FOO: BAR)) and (--bar: foo))"), "style(((--FOO: BAR)) and (--bar: foo))");
        assert_eq!(
            text("style((((--foo) or ((--bar)))) and ((--baz)) and ((not ((--xyzzy)))))"),
            "style((((--foo) or ((--bar)))) and ((--baz)) and ((not ((--xyzzy)))))"
        );
        assert_eq!(text("style(--foo:bar)"), "style(--foo: bar)");
        assert_eq!(text("style(not (--foo: bar))"), "style(not (--foo: bar))");
    }
}
