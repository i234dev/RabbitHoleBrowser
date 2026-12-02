//! The `sizes` attribute (HTML "parse a sizes attribute"): a comma-separated
//! list of `<media-condition>? <source-size-value>` parsed with CSS syntax,
//! where the first entry whose condition matches gives the source size.

use crate::images::media_matches;
use crate::Viewport;
use rabbithole_css::{Token, Tokenizer};

/// The result of [`source_size`]: a length in CSS px or `auto`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum SourceSize {
    Px(f32),
    Auto,
}

/// The first matching source size of `sizes`, or `None` when no entry is
/// valid and matches (the caller then uses `100vw`). Entries with `auto`
/// are skipped unless `auto` is allowed (`layout_width` known).
pub(crate) fn source_size(sizes: &str, vp: Viewport, dpr: f32, auto_allowed: bool) -> Option<SourceSize> {
    let toks = Tokenizer::tokenize(sizes);
    for group in split_top_level_commas(&toks) {
        let group = trim_ws(group);
        if group.is_empty() {
            continue;
        }
        let comps = component_values(group);
        let Some(&(start, end)) = comps.last() else { continue };
        let Some(size) = source_size_value(&group[start..end], vp) else { continue };
        let cond = trim_ws(&group[..start]);
        if !cond.is_empty() {
            match parse_condition(cond) {
                Some(c) if eval(&c, vp, dpr) == Some(true) => {}
                _ => continue,
            }
        }
        if size == SourceSize::Auto && !auto_allowed {
            continue;
        }
        return Some(size);
    }
    None
}

fn trim_ws(mut t: &[Token]) -> &[Token] {
    while let [Token::Whitespace, rest @ ..] = t {
        t = rest;
    }
    while let [rest @ .., Token::Whitespace] = t {
        t = rest;
    }
    t
}

fn opens(t: &Token) -> Option<&'static Token> {
    match t {
        Token::Function(_) | Token::OpenParen => Some(&Token::CloseParen),
        Token::OpenBracket => Some(&Token::CloseBracket),
        Token::OpenBrace => Some(&Token::CloseBrace),
        _ => None,
    }
}

/// The end (exclusive) of the component value starting at `i`: a single
/// token, or a block / function up to its matching close (or the end).
fn component_end(t: &[Token], i: usize) -> usize {
    let Some(close) = opens(&t[i]) else { return i + 1 };
    let mut stack = vec![close];
    let mut j = i + 1;
    while j < t.len() {
        if let Some(c) = opens(&t[j]) {
            stack.push(c);
        } else if stack.last().is_some_and(|c| **c == t[j]) {
            stack.pop();
            if stack.is_empty() {
                return j + 1;
            }
        }
        j += 1;
    }
    t.len()
}

/// Component values (start, end) of `t`, whitespace excluded.
fn component_values(t: &[Token]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.len() {
        if t[i] == Token::Whitespace {
            i += 1;
            continue;
        }
        let e = component_end(t, i);
        out.push((i, e));
        i = e;
    }
    out
}

fn split_top_level_commas(t: &[Token]) -> Vec<&[Token]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < t.len() {
        if t[i] == Token::Comma {
            out.push(&t[start..i]);
            start = i + 1;
            i += 1;
        } else {
            i = component_end(t, i);
        }
    }
    out.push(&t[start..]);
    out
}

// ------------------------------------------------------------- lengths

fn length_px(v: f32, unit: &str, vp: Viewport) -> Option<f32> {
    let vw = vp.width / 100.0;
    let vh = vp.height / 100.0;
    let u = unit.to_ascii_lowercase();
    Some(match u.as_str() {
        "px" => v,
        "em" | "rem" | "rlh" | "lh" => v * 16.0,
        "ex" | "rex" | "ch" | "rch" | "cap" | "rcap" => v * 8.0,
        "ic" | "ric" => v * 16.0,
        "vw" | "svw" | "lvw" | "dvw" | "vi" | "svi" | "lvi" | "dvi" => v * vw,
        "vh" | "svh" | "lvh" | "dvh" | "vb" | "svb" | "lvb" | "dvb" => v * vh,
        "vmin" | "svmin" | "lvmin" | "dvmin" => v * vw.min(vh),
        "vmax" | "svmax" | "lvmax" | "dvmax" => v * vw.max(vh),
        "cm" => v * 96.0 / 2.54,
        "mm" => v * 96.0 / 25.4,
        "q" => v * 96.0 / 101.6,
        "in" => v * 96.0,
        "pt" => v * 96.0 / 72.0,
        "pc" => v * 16.0,
        _ => return None,
    })
}

/// A `<source-size-value>`: a non-negative `<length>` (math functions are
/// clamped at zero) or `auto`.
fn source_size_value(t: &[Token], vp: Viewport) -> Option<SourceSize> {
    match t {
        [Token::Ident(i)] if i.eq_ignore_ascii_case("auto") => Some(SourceSize::Auto),
        [Token::Dimension(v, unit)] if *v >= 0.0 => length_px(*v, unit, vp).map(SourceSize::Px),
        [Token::Number(v)] if *v == 0.0 => Some(SourceSize::Px(0.0)),
        [Token::Function(name), ..] if is_math(name) => {
            let mut p = Calc { t, pos: 0, vp };
            let (v, len) = p.function()?;
            (p.pos == t.len() && len).then(|| SourceSize::Px(v.max(0.0)))
        }
        _ => None,
    }
}

fn is_math(name: &str) -> bool {
    ["calc", "min", "max", "clamp"].iter().any(|f| name.eq_ignore_ascii_case(f))
}

/// A small calc() evaluator: values are (number, is-length).
struct Calc<'a> {
    t: &'a [Token],
    pos: usize,
    vp: Viewport,
}

impl Calc<'_> {
    fn ws(&mut self) {
        while self.t.get(self.pos) == Some(&Token::Whitespace) {
            self.pos += 1;
        }
    }

    fn close(&mut self) -> Option<()> {
        self.ws();
        match self.t.get(self.pos) {
            Some(Token::CloseParen) => {
                self.pos += 1;
                Some(())
            }
            // An unclosed function at the end is closed implicitly.
            None => Some(()),
            _ => None,
        }
    }

    fn function(&mut self) -> Option<(f32, bool)> {
        let Some(Token::Function(name)) = self.t.get(self.pos) else { return None };
        let name = name.to_ascii_lowercase();
        self.pos += 1;
        let mut args = vec![self.sum()?];
        loop {
            self.ws();
            if self.t.get(self.pos) == Some(&Token::Comma) {
                self.pos += 1;
                args.push(self.sum()?);
            } else {
                break;
            }
        }
        self.close()?;
        let len = args[0].1;
        if args.iter().any(|a| a.1 != len) {
            return None;
        }
        let v = match (name.as_str(), args.as_slice()) {
            ("calc", [a]) => a.0,
            ("min", _) => args.iter().map(|a| a.0).fold(f32::INFINITY, f32::min),
            ("max", _) => args.iter().map(|a| a.0).fold(f32::NEG_INFINITY, f32::max),
            ("clamp", [lo, v, hi]) => v.0.min(hi.0).max(lo.0),
            _ => return None,
        };
        Some((v, len))
    }

    fn sum(&mut self) -> Option<(f32, bool)> {
        let mut a = self.product()?;
        loop {
            let save = self.pos;
            self.ws();
            let op = match self.t.get(self.pos) {
                Some(Token::Delim(c @ ('+' | '-'))) if self.pos > save => *c,
                _ => {
                    self.pos = save;
                    return Some(a);
                }
            };
            self.pos += 1;
            if self.t.get(self.pos) != Some(&Token::Whitespace) {
                return None;
            }
            let b = self.product()?;
            if a.1 != b.1 {
                return None;
            }
            a.0 = if op == '+' { a.0 + b.0 } else { a.0 - b.0 };
        }
    }

    fn product(&mut self) -> Option<(f32, bool)> {
        let mut a = self.value()?;
        loop {
            let save = self.pos;
            self.ws();
            let op = match self.t.get(self.pos) {
                Some(Token::Delim(c @ ('*' | '/'))) => *c,
                _ => {
                    self.pos = save;
                    return Some(a);
                }
            };
            self.pos += 1;
            let b = self.value()?;
            a = match op {
                '*' if !(a.1 && b.1) => (a.0 * b.0, a.1 || b.1),
                '/' if !b.1 && b.0 != 0.0 => (a.0 / b.0, a.1),
                _ => return None,
            };
        }
    }

    fn value(&mut self) -> Option<(f32, bool)> {
        self.ws();
        let tok = self.t.get(self.pos)?;
        match tok {
            Token::Number(v) => {
                self.pos += 1;
                Some((*v, false))
            }
            Token::Dimension(v, unit) => {
                self.pos += 1;
                length_px(*v, unit, self.vp).map(|px| (px, true))
            }
            Token::OpenParen => {
                self.pos += 1;
                let v = self.sum()?;
                self.close()?;
                Some(v)
            }
            Token::Function(name) if is_math(name) => self.function(),
            _ => None,
        }
    }
}

// ------------------------------------------------------ media conditions

#[derive(Debug)]
enum Cond<'a> {
    Not(Box<Cond<'a>>),
    And(Vec<Cond<'a>>),
    Or(Vec<Cond<'a>>),
    /// The tokens inside `( ... )` of a media feature.
    Feature(&'a [Token]),
    /// `<general-enclosed>`: always unknown.
    Unknown,
}

fn ident_is(t: Option<&Token>, word: &str) -> bool {
    matches!(t, Some(Token::Ident(i)) if i.eq_ignore_ascii_case(word))
}

/// `<media-condition>` (no media types).
fn parse_condition(t: &[Token]) -> Option<Cond<'_>> {
    let comps = component_values(t);
    let first = comps.first()?;
    if ident_is(t.get(first.0), "not") {
        if comps.len() != 2 {
            return None;
        }
        let (s, e) = comps[1];
        return Some(Cond::Not(Box::new(parse_in_parens(&t[s..e])?)));
    }
    let mut items = vec![parse_in_parens(&t[first.0..first.1])?];
    let mut op: Option<&str> = None;
    let mut i = 1;
    while i < comps.len() {
        let word = if ident_is(t.get(comps[i].0), "and") {
            "and"
        } else if ident_is(t.get(comps[i].0), "or") {
            "or"
        } else {
            return None;
        };
        if op.is_some_and(|o| o != word) {
            return None;
        }
        op = Some(word);
        let &(s, e) = comps.get(i + 1)?;
        items.push(parse_in_parens(&t[s..e])?);
        i += 2;
    }
    Some(match op {
        None => items.pop()?,
        Some("and") => Cond::And(items),
        _ => Cond::Or(items),
    })
}

/// `<media-in-parens>`: `( <media-condition> )`, `( <media-feature> )` or
/// `<general-enclosed>`.
fn parse_in_parens(t: &[Token]) -> Option<Cond<'_>> {
    match t.first()? {
        Token::OpenParen => {
            let inner = match t.last() {
                Some(Token::CloseParen) if t.len() >= 2 => &t[1..t.len() - 1],
                _ => &t[1..],
            };
            let inner_trim = trim_ws(inner);
            if let Some(c) = parse_condition(inner_trim) {
                return Some(c);
            }
            if matches!(inner_trim.first(), Some(Token::Ident(_))) {
                return Some(Cond::Feature(inner_trim));
            }
            general_enclosed(inner).then_some(Cond::Unknown)
        }
        Token::Function(_) => general_enclosed(&t[1..]).then_some(Cond::Unknown),
        _ => None,
    }
}

/// `<any-value>?`: no unmatched closing brackets and no bad tokens.
fn general_enclosed(t: &[Token]) -> bool {
    let mut i = 0;
    while i < t.len() {
        match &t[i] {
            Token::CloseBracket | Token::CloseBrace | Token::BadString | Token::BadUrl => return false,
            Token::CloseParen if i + 1 == t.len() => return true,
            Token::CloseParen => return false,
            _ => {}
        }
        i = component_end(t, i);
    }
    true
}

/// Three-valued evaluation (`None`: unknown).
fn eval(c: &Cond, vp: Viewport, dpr: f32) -> Option<bool> {
    match c {
        Cond::Not(c) => eval(c, vp, dpr).map(|v| !v),
        Cond::And(items) => {
            let mut unknown = false;
            for i in items {
                match eval(i, vp, dpr) {
                    Some(false) => return Some(false),
                    None => unknown = true,
                    Some(true) => {}
                }
            }
            if unknown { None } else { Some(true) }
        }
        Cond::Or(items) => {
            let mut unknown = false;
            for i in items {
                match eval(i, vp, dpr) {
                    Some(true) => return Some(true),
                    None => unknown = true,
                    Some(false) => {}
                }
            }
            if unknown { None } else { Some(false) }
        }
        Cond::Feature(t) => eval_feature(t, vp, dpr),
        Cond::Unknown => None,
    }
}

const DISCRETE: &[&str] = &[
    "orientation", "hover", "any-hover", "pointer", "any-pointer", "scripting", "update", "grid", "scan",
    "prefers-color-scheme", "prefers-reduced-motion", "prefers-contrast", "prefers-reduced-transparency",
    "prefers-reduced-data", "forced-colors", "inverted-colors", "display-mode", "color-gamut", "dynamic-range",
    "video-dynamic-range", "overflow-block", "overflow-inline",
];

/// A media feature: `name`, `name: value`, or a simple range
/// (`width >= 600px`). Unknown names and invalid values are unknown.
fn eval_feature(t: &[Token], vp: Viewport, dpr: f32) -> Option<bool> {
    let comps: Vec<&[Token]> = component_values(t).into_iter().map(|(s, e)| &t[s..e]).collect();
    let [first, rest @ ..] = comps.as_slice() else { return None };
    let Token::Ident(name) = &first[0] else { return range_feature(&comps, vp, dpr) };
    let name = name.to_ascii_lowercase();
    let (prefix, base) = match name.strip_prefix("min-").map(|b| ("min", b)).or_else(|| name.strip_prefix("max-").map(|b| ("max", b))) {
        Some((p, b)) => (Some(p), b.to_string()),
        None => (None, name.clone()),
    };
    if rest.is_empty() {
        // Boolean context.
        return match base.as_str() {
            _ if prefix.is_some() => None,
            "width" | "height" | "device-width" | "device-height" => Some(true),
            "resolution" | "color" | "aspect-ratio" => Some(true),
            "monochrome" | "color-index" | "grid" => Some(false),
            b if DISCRETE.contains(&b) => Some(media_matches(&format!("({b})"), vp, dpr, true)),
            _ => None,
        };
    }
    if rest.first().map(|c| &c[..]) != Some(&[Token::Colon][..]) {
        return range_feature(&comps, vp, dpr);
    }
    let value = &rest[1..];
    match base.as_str() {
        "width" | "height" | "device-width" | "device-height" => {
            let [v] = value else { return None };
            let px = plain_length(v, vp)?;
            let actual = if base.ends_with("width") { vp.width } else { vp.height };
            Some(compare(prefix, actual, px))
        }
        "resolution" => {
            let [v] = value else { return None };
            let r = resolution(v)?;
            Some(compare(prefix, dpr, r))
        }
        "-webkit-device-pixel-ratio" | "device-pixel-ratio" => {
            let [[Token::Number(r)]] = value else { return None };
            Some(compare(prefix, dpr, *r))
        }
        b if DISCRETE.contains(&b) && prefix.is_none() => {
            let [[Token::Ident(v)]] = value else { return None };
            Some(media_matches(&format!("({b}: {v})"), vp, dpr, true))
        }
        "aspect-ratio" | "device-aspect-ratio" => {
            let ratio = parse_ratio(value)?;
            Some(compare(prefix, vp.width / vp.height.max(1.0), ratio))
        }
        "color" | "color-index" | "monochrome" => {
            let [[Token::Number(n)]] = value else { return None };
            let actual = if base == "color" { 8.0 } else { 0.0 };
            Some(compare(prefix, actual, *n))
        }
        _ => None,
    }
}

fn compare(prefix: Option<&str>, actual: f32, wanted: f32) -> bool {
    match prefix {
        Some("min") => actual + 1e-3 >= wanted,
        Some("max") => actual <= wanted + 1e-3,
        _ => (actual - wanted).abs() < 1e-3,
    }
}

fn plain_length(v: &[Token], vp: Viewport) -> Option<f32> {
    match v {
        [Token::Dimension(n, unit)] => length_px(*n, unit, vp),
        [Token::Number(n)] if *n == 0.0 => Some(0.0),
        [Token::Function(name), ..] if is_math(name) => {
            let mut p = Calc { t: v, pos: 0, vp };
            let (n, len) = p.function()?;
            // (A unitless zero, as in `calc(0)`, is accepted like `0`.)
            ((len || n == 0.0) && p.pos == v.len()).then_some(n)
        }
        _ => None,
    }
}

fn resolution(v: &[Token]) -> Option<f32> {
    let [Token::Dimension(n, unit)] = v else { return None };
    Some(match unit.to_ascii_lowercase().as_str() {
        "dppx" | "x" => *n,
        "dpi" => n / 96.0,
        "dpcm" => n * 2.54 / 96.0,
        _ => return None,
    })
}

fn parse_ratio(v: &[&[Token]]) -> Option<f32> {
    match v {
        [[Token::Number(a)]] => Some(*a),
        [[Token::Number(a)], [Token::Delim('/')], [Token::Number(b)]] if *b != 0.0 => Some(a / b),
        _ => None,
    }
}

/// `(width >= 600px)`, `(400px < width < 800px)` for width and height.
fn range_feature(comps: &[&[Token]], vp: Viewport, dpr: f32) -> Option<bool> {
    let _ = dpr;
    // Re-join `<` `=` into operators.
    let mut items: Vec<Item> = Vec::new();
    let mut i = 0;
    while i < comps.len() {
        match comps[i] {
            [Token::Delim(c @ ('<' | '>' | '='))] => {
                let eq = *c != '=' && comps.get(i + 1).is_some_and(|n| n == &[Token::Delim('=')]);
                items.push(Item::Op(*c, eq));
                i += if eq { 2 } else { 1 };
            }
            [Token::Ident(n)] => {
                let n = n.to_ascii_lowercase();
                items.push(Item::Name(match n.as_str() {
                    "width" => vp.width,
                    "height" => vp.height,
                    _ => return None,
                }));
                i += 1;
            }
            v => {
                items.push(Item::Value(plain_length(v, vp)?));
                i += 1;
            }
        }
    }
    let holds = |a: f32, op: char, eq: bool, b: f32| match op {
        '<' => a < b || (eq && (a - b).abs() < 1e-3),
        '>' => a > b || (eq && (a - b).abs() < 1e-3),
        _ => (a - b).abs() < 1e-3,
    };
    match items.as_slice() {
        [Item::Name(a), Item::Op(op, eq), Item::Value(b)] => Some(holds(*a, *op, *eq, *b)),
        [Item::Value(a), Item::Op(op, eq), Item::Name(b)] => Some(holds(*a, *op, *eq, *b)),
        [Item::Value(a), Item::Op(o1, e1), Item::Name(n), Item::Op(o2, e2), Item::Value(b)] if o1 == o2 && *o1 != '=' => {
            Some(holds(*a, *o1, *e1, *n) && holds(*n, *o2, *e2, *b))
        }
        _ => None,
    }
}

enum Item {
    Name(f32),
    Value(f32),
    Op(char, bool),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vp() -> Viewport {
        Viewport { width: 1000.0, height: 800.0 }
    }

    fn size(s: &str) -> Option<SourceSize> {
        source_size(s, vp(), 1.0, false)
    }

    #[test]
    fn lengths() {
        assert_eq!(size("1px"), Some(SourceSize::Px(1.0)));
        assert_eq!(size("/* */1px/* */"), Some(SourceSize::Px(1.0)));
        assert_eq!(size("0"), Some(SourceSize::Px(0.0)));
        assert_eq!(size("1"), None);
        assert_eq!(size("0.1%"), None);
        assert_eq!(size("-1px"), None);
        assert_eq!(size("calc(1px"), Some(SourceSize::Px(1.0)));
        assert_eq!(size("min(-100px, 1px)"), Some(SourceSize::Px(0.0)));
        assert_eq!(size("100vw"), Some(SourceSize::Px(1000.0)));
        assert_eq!(size("\\(,1px"), Some(SourceSize::Px(1.0)));
        assert_eq!(size("{{},1px"), None);
    }

    #[test]
    fn conditions() {
        assert_eq!(size("(min-width:0) or (unknown-mf-name) 1px"), Some(SourceSize::Px(1.0)));
        assert_eq!(size("not (unknown-mf-name) 100vw, 1px"), Some(SourceSize::Px(1.0)));
        assert_eq!(size("not print 100vw, 1px"), Some(SourceSize::Px(1.0)));
        assert_eq!(size("all 100vw, 1px"), Some(SourceSize::Px(1.0)));
        assert_eq!(size("(max-width: 500px) 10px, 20px"), Some(SourceSize::Px(20.0)));
        assert_eq!(size("(min-width: 500px) 10px, 20px"), Some(SourceSize::Px(10.0)));
        assert_eq!(size("(width >= 500px) 10px, 20px"), Some(SourceSize::Px(10.0)));
        assert_eq!(size("not (max-width: 500px) 10px, 20px"), Some(SourceSize::Px(10.0)));
    }
}
