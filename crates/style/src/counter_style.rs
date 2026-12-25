//! CSS Counter Styles Level 3: `@counter-style` rules, the predefined
//! counter styles and the algorithms that turn a counter value into text.

use crate::values;
use rabbithole_css::{Declaration, Token};
use std::collections::HashMap;
use std::rc::Rc;

/// The `system` descriptor (the last two are algorithmic predefined styles
/// that authors cannot write).
#[derive(Debug, Clone, PartialEq)]
pub enum System {
    Cyclic,
    Numeric,
    Alphabetic,
    Symbolic,
    Additive,
    Fixed(i64),
    Extends(String),
    Chinese { simplified: bool, formal: bool },
    Ethiopic,
}

/// A parsed `@counter-style` rule; `None` descriptors take the initial
/// value, or the extended style's.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CounterStyleRule {
    pub name: String,
    pub system: Option<System>,
    pub negative: Option<(String, String)>,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
    /// `Some(None)` is `auto`.
    pub range: Option<Option<Vec<(i64, i64)>>>,
    pub pad: Option<(usize, String)>,
    pub fallback: Option<String>,
    pub symbols: Option<Vec<String>>,
    pub additive: Option<Vec<(i64, String)>>,
}

/// The author's `@counter-style` rules by name.
pub type CounterStyles = HashMap<String, Rc<CounterStyleRule>>;

const INF: i64 = i64::MAX;

/// Counter style names that no rule may define (CSS Counter Styles 3 §3).
pub fn name_allowed(name: &str) -> bool {
    !["none", "inherit", "initial", "unset", "revert", "revert-layer", "default", "decimal", "disc", "circle", "square", "disclosure-open", "disclosure-closed"]
        .iter()
        .any(|k| name.eq_ignore_ascii_case(k))
}

fn symbol(c: &[Token]) -> Option<String> {
    match c {
        [Token::Ident(s)] if !name_extendable(s) => None,
        [Token::String(s)] | [Token::Ident(s)] => Some(s.clone()),
        // Image symbols are valid but not drawn: they stand for nothing.
        [Token::Url(_)] => Some(String::new()),
        [Token::Function(f), ..] if ["url", "image", "image-set", "linear-gradient", "radial-gradient", "conic-gradient", "repeating-linear-gradient", "repeating-radial-gradient", "repeating-conic-gradient"].contains(&f.to_ascii_lowercase().as_str()) => Some(String::new()),
        _ => None,
    }
}

fn integer(c: &[Token]) -> Option<i64> {
    values::integer(c).map(|n| n as i64)
}

/// A `<non-negative-integer>`: a math function that resolves below zero
/// is clamped to zero.
fn non_negative(c: &[Token]) -> Option<i64> {
    integer(c).map(|v| if matches!(c, [Token::Function(_), ..]) { v.max(0) } else { v })
}

fn symbol_list(comps: &[&[Token]]) -> Option<Vec<String>> {
    if comps.is_empty() {
        return None;
    }
    comps.iter().map(|c| symbol(c)).collect()
}

/// Apply one descriptor to `r`; `None` when its value is invalid.
fn apply_descriptor(r: &mut CounterStyleRule, name: &str, comps: &[&[Token]]) -> Option<()> {
    match name {
        "system" => {
            r.system = match comps {
                [c] => match values::ident(c)?.as_str() {
                    "cyclic" => Some(System::Cyclic),
                    "numeric" => Some(System::Numeric),
                    "alphabetic" => Some(System::Alphabetic),
                    "symbolic" => Some(System::Symbolic),
                    "additive" => Some(System::Additive),
                    "fixed" => Some(System::Fixed(1)),
                    _ => return None,
                },
                [a, b] if values::is_ident(a, "fixed") => Some(System::Fixed(integer(b)?)),
                [a, b] if values::is_ident(a, "extends") => {
                    let n = match b {
                        [Token::Ident(n)] => n.clone(),
                        _ => return None,
                    };
                    if !name_extendable(&n) {
                        return None;
                    }
                    Some(System::Extends(n))
                }
                _ => return None,
            };
        }
        "negative" => {
            r.negative = match comps {
                [a] => Some((symbol(a)?, String::new())),
                [a, b] => Some((symbol(a)?, symbol(b)?)),
                _ => return None,
            };
        }
        "prefix" => r.prefix = Some(symbol(comps.first().filter(|_| comps.len() == 1)?)?),
        "suffix" => r.suffix = Some(symbol(comps.first().filter(|_| comps.len() == 1)?)?),
        "range" => {
            if comps.len() == 1 && values::is_ident(comps[0], "auto") {
                r.range = Some(None);
            } else {
                let mut ranges = Vec::new();
                for g in values::split_commas(comps) {
                    let bound = |c: &[Token], lower: bool| -> Option<i64> {
                        if values::is_ident(c, "infinite") {
                            Some(if lower { -INF } else { INF })
                        } else {
                            integer(c)
                        }
                    };
                    match g.as_slice() {
                        [lo, hi] => {
                                let (lo, hi) = (bound(lo, true)?, bound(hi, false)?);
                                if lo > hi {
                                    return None;
                                }
                                ranges.push((lo, hi));
                            }
                        _ => return None,
                    }
                }
                if ranges.is_empty() {
                    return None;
                }
                r.range = Some(Some(ranges));
            }
        }
        "pad" => {
            r.pad = match comps {
                [a, b] => match (non_negative(a), non_negative(b)) {
                    (Some(n), None) if n >= 0 => Some((n as usize, symbol(b)?)),
                    (None, Some(n)) if n >= 0 => Some((n as usize, symbol(a)?)),
                    _ => return None,
                },
                _ => return None,
            };
        }
        "fallback" => {
            let n = match comps {
                [c] => values::ident(c)?,
                _ => return None,
            };
            if !name_extendable(&n) && !n.eq_ignore_ascii_case("decimal") {
                return None;
            }
            r.fallback = Some(n);
        }
        "symbols" => r.symbols = Some(symbol_list(comps)?),
        "additive-symbols" => {
            let mut out: Vec<(i64, String)> = Vec::new();
            for g in values::split_commas(comps) {
                let (w, s) = match g.as_slice() {
                    [a, b] => match (non_negative(a), non_negative(b)) {
                        (Some(w), None) => (w, symbol(b)?),
                        (None, Some(w)) => (w, symbol(a)?),
                        _ => return None,
                    },
                    _ => return None,
                };
                if w < 0 || out.last().is_some_and(|l| l.0 <= w) {
                    return None;
                }
                out.push((w, s));
            }
            if out.is_empty() {
                return None;
            }
            r.additive = Some(out);
        }
        _ => {}
    }
    Some(())
}

/// Validate one descriptor value (the CSSOM setters); the canonical text.
pub fn validate_descriptor(name: &str, value: &str) -> Option<String> {
    let toks = rabbithole_css::Tokenizer::tokenize(value);
    let comps = values::components(&toks);
    let mut r = CounterStyleRule::default();
    let known = ["system", "negative", "prefix", "suffix", "range", "pad", "fallback", "symbols", "additive-symbols", "speak-as"];
    if !known.contains(&name) || comps.is_empty() {
        return None;
    }
    if name == "speak-as" {
        // `auto | bullets | numbers | words | spell-out | <counter-style-name>`
        let [c] = comps.as_slice() else { return None };
        if !matches!(c, [Token::Ident(n)] if name_extendable(n)) {
            return None;
        }
    } else {
        apply_descriptor(&mut r, name, &comps)?;
    }
    let text = |c: &[Token]| c.iter().map(token_text).collect::<String>();
    // `<integer> && <symbol>` is written integer first.
    let integer_first = |g: &[&[Token]]| match g {
        [a, b] if integer(a).is_none() => format!("{} {}", text(b), text(a)),
        _ => g.iter().map(|c| text(c)).collect::<Vec<_>>().join(" "),
    };
    Some(match name {
        "pad" => integer_first(&comps),
        "additive-symbols" => values::split_commas(&comps).iter().map(|g| integer_first(g)).collect::<Vec<_>>().join(", "),
        _ => comps.iter().map(|c| text(c)).collect::<Vec<_>>().join(" "),
    })
}

fn token_text(t: &Token) -> String {
    match t {
        Token::Ident(s) => s.clone(),
        Token::String(s) => format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")),
        Token::Number(n, _) => format!("{n}"),
        Token::Comma => ",".to_string(),
        Token::Whitespace => " ".to_string(),
        _ => String::new(),
    }
}

/// `@counter-style` descriptors; `None` when the rule is invalid.
pub fn parse_rule(name: &str, decls: &[Declaration]) -> Option<CounterStyleRule> {
    name_allowed(name).then(|| build_rule(name, decls)).flatten()
}

/// As [`parse_rule`], also for the predefined styles whose names authors
/// may not redefine.
fn build_rule(name: &str, decls: &[Declaration]) -> Option<CounterStyleRule> {
    let mut r = CounterStyleRule { name: name.to_string(), ..Default::default() };
    for d in decls {
        let comps = values::components(&d.value);
        // (A declaration with an invalid value is dropped.)
        let mut trial = r.clone();
        if apply_descriptor(&mut trial, d.name.as_str(), comps.as_slice()).is_some() {
            r = trial;
        }
    }
    // Required descriptors (§2.1).
    let ok = match r.system.clone().unwrap_or(System::Symbolic) {
        System::Cyclic | System::Symbolic | System::Fixed(_) => r.symbols.as_ref().is_some_and(|s| !s.is_empty()),
        System::Alphabetic | System::Numeric => r.symbols.as_ref().is_some_and(|s| s.len() >= 2),
        System::Additive => r.additive.is_some(),
        System::Extends(_) => r.symbols.is_none() && r.additive.is_none(),
        _ => true,
    };
    ok.then_some(r)
}

fn name_extendable(name: &str) -> bool {
    !["none", "inherit", "initial", "unset", "revert", "revert-layer", "default"].iter().any(|k| name.eq_ignore_ascii_case(k))
}

rabbithole_tls::thread_local! {
    static BUILTIN: HashMap<String, Rc<CounterStyleRule>> = builtin();
}

fn builtin() -> HashMap<String, Rc<CounterStyleRule>> {
    let sheet = rabbithole_css::parse_stylesheet(include_str!("counter_styles.css"));
    let mut out = HashMap::new();
    let mut visit = |rule: &rabbithole_css::Rule| {
        if let rabbithole_css::Rule::CounterStyle { name, declarations } = rule {
            if let Some(r) = build_rule(name, declarations) {
                out.insert(name.clone(), Rc::new(r));
            }
        }
    };
    for rule in sheet.rules.iter() {
        visit(rule);
    }
    for (name, simplified, formal) in [("simp-chinese", true, false), ("simp-chinese-formal", true, true), ("trad-chinese", false, false), ("trad-chinese-formal", false, true)] {
        let negative = if simplified { "负" } else { "負" };
        out.insert(
            name.to_string(),
            Rc::new(CounterStyleRule {
                name: name.to_string(),
                system: Some(System::Chinese { simplified, formal }),
                negative: Some((negative.to_string(), String::new())),
                suffix: Some("、".to_string()),
                range: Some(Some(vec![(-9999, 9999)])),
                fallback: Some("cjk-decimal".to_string()),
                ..Default::default()
            }),
        );
    }
    for (alias, target) in [("simp-chinese-informal", "simp-chinese"), ("trad-chinese-informal", "trad-chinese"), ("cjk-ideographic", "trad-chinese")] {
        out.insert(alias.to_string(), Rc::new(CounterStyleRule { name: alias.to_string(), system: Some(System::Extends(target.to_string())), ..Default::default() }));
    }
    out.insert(
        "ethiopic-numeric".to_string(),
        Rc::new(CounterStyleRule {
            name: "ethiopic-numeric".to_string(),
            system: Some(System::Ethiopic),
            suffix: Some("/ ".to_string()),
            range: Some(Some(vec![(1, INF)])),
            ..Default::default()
        }),
    );
    out
}

/// Is `name` a predefined counter style?
pub fn is_predefined(name: &str) -> bool {
    BUILTIN.with(|b| b.contains_key(&name.to_ascii_lowercase()))
}

#[derive(Debug, Clone)]
struct Resolved {
    system: System,
    symbols: Vec<String>,
    additive: Vec<(i64, String)>,
    negative: (String, String),
    prefix: String,
    suffix: String,
    range: Vec<(i64, i64)>,
    pad: (usize, String),
    fallback: String,
}

fn find(name: &str, author: &CounterStyles) -> Option<Rc<CounterStyleRule>> {
    if let Some(r) = author.get(name) {
        return Some(r.clone());
    }
    let lower = name.to_ascii_lowercase();
    // Predefined names are case-insensitive, also when a rule redefines one.
    if let Some(r) = author.get(&lower) {
        if BUILTIN.with(|b| b.contains_key(&lower)) {
            return Some(r.clone());
        }
    }
    BUILTIN.with(|b| b.get(&lower).cloned())
}

/// Does the `extends` chain of `name` lead back to it?
fn in_extends_cycle(name: &str, author: &CounterStyles) -> bool {
    let mut cur = name.to_string();
    for _ in 0..64 {
        let Some(rule) = find(&cur, author) else { return false };
        match &rule.system {
            Some(System::Extends(base)) => {
                if base == name {
                    return true;
                }
                cur = base.clone();
            }
            _ => return false,
        }
    }
    false
}

/// CSS Counter Styles 3, symbolic glyphs. Choose the character when
/// resolving the base rule, so that custom styles extending it keep their
/// descriptors and `counter()` uses the same symbol as list markers.
fn disclosure_symbol(name: &str, style: &crate::ComputedStyle) -> Option<&'static str> {
    use crate::{Direction, WritingMode::*};
    let rtl = style.direction == Direction::Rtl;
    if name.eq_ignore_ascii_case("disclosure-closed") {
        Some(match style.writing_mode {
            HorizontalTb => if rtl { "◂" } else { "▸" },
            SidewaysLr => if rtl { "▾" } else { "▴" },
            VerticalRl | VerticalLr => if rtl { "▴" } else { "▾" },
        })
    } else if name.eq_ignore_ascii_case("disclosure-open") {
        Some(match style.writing_mode {
            HorizontalTb => "▾",
            VerticalLr | SidewaysLr => "▸",
            VerticalRl => "◂",
        })
    } else {
        None
    }
}

fn resolve(name: &str, author: &CounterStyles, depth: u32, style: Option<&crate::ComputedStyle>) -> Option<Resolved> {
    let rule = find(name, author)?;
    let mut res = match &rule.system {
        Some(System::Extends(base)) => {
            let base_res = if depth < 16 && !in_extends_cycle(name, author) { resolve(base, author, depth + 1, style) } else { None };
            match base_res.or_else(|| resolve("decimal", &HashMap::new(), 100, style)) {
                Some(r) => r,
                None => return None,
            }
        }
        sys => {
            let sys = sys.clone().unwrap_or(System::Symbolic);
            let range = match &sys {
                System::Cyclic | System::Numeric | System::Fixed(_) | System::Ethiopic | System::Chinese { .. } => vec![(-INF, INF)],
                System::Alphabetic | System::Symbolic => vec![(1, INF)],
                System::Additive => vec![(0, INF)],
                System::Extends(_) => unreachable!(),
            };
            Resolved {
                system: sys,
                symbols: Vec::new(),
                additive: Vec::new(),
                negative: ("-".to_string(), String::new()),
                prefix: String::new(),
                suffix: ". ".to_string(),
                range,
                pad: (0, String::new()),
                fallback: "decimal".to_string(),
            }
        }
    };
    if let Some(s) = &rule.symbols {
        res.symbols = match style.and_then(|st| disclosure_symbol(name, st)) {
            Some(symbol) => vec![symbol.to_string()],
            None => s.clone(),
        };
    }
    if let Some(s) = &rule.additive {
        res.additive = s.clone();
    }
    if let Some(n) = &rule.negative {
        res.negative = n.clone();
    }
    if let Some(p) = &rule.prefix {
        res.prefix = p.clone();
    }
    if let Some(s) = &rule.suffix {
        res.suffix = s.clone();
    }
    if let Some(p) = &rule.pad {
        res.pad = p.clone();
    }
    if let Some(f) = &rule.fallback {
        res.fallback = f.clone();
    }
    if let Some(Some(r)) = &rule.range {
        res.range = r.clone();
    }
    if matches!(rule.range, Some(None)) {
        res.range = match &res.system {
            System::Alphabetic | System::Symbolic => vec![(1, INF)],
            System::Additive => vec![(0, INF)],
            _ => vec![(-INF, INF)],
        };
    }
    Some(res)
}

fn in_range(r: &[(i64, i64)], v: i64) -> bool {
    r.iter().any(|&(lo, hi)| v >= lo && v <= hi)
}

fn numeric(v: u64, symbols: &[String]) -> String {
    let n = symbols.len() as u64;
    if v == 0 {
        return symbols[0].clone();
    }
    let mut digits = Vec::new();
    let mut k = v;
    while k > 0 {
        digits.push(&symbols[(k % n) as usize]);
        k /= n;
    }
    digits.iter().rev().map(|s| s.as_str()).collect()
}

fn alphabetic(v: u64, symbols: &[String]) -> Option<String> {
    if v == 0 {
        return None;
    }
    let n = symbols.len() as u64;
    let mut out = Vec::new();
    let mut k = v;
    while k > 0 {
        k -= 1;
        out.push(&symbols[(k % n) as usize]);
        k /= n;
    }
    Some(out.iter().rev().map(|s| s.as_str()).collect())
}

fn additive(v: u64, table: &[(i64, String)]) -> Option<String> {
    if v == 0 {
        return table.iter().find(|t| t.0 == 0).map(|t| t.1.clone());
    }
    let mut rest = v;
    let mut out = String::new();
    for (w, s) in table {
        if *w <= 0 {
            continue;
        }
        let w = *w as u64;
        while rest >= w {
            out.push_str(s);
            rest -= w;
        }
        if rest == 0 {
            break;
        }
    }
    (rest == 0).then_some(out)
}

fn chinese(v: u64, simplified: bool, formal: bool) -> String {
    const INFORMAL: [char; 10] = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
    const S_FORMAL: [char; 10] = ['零', '壹', '贰', '叁', '肆', '伍', '陆', '柒', '捌', '玖'];
    const T_FORMAL: [char; 10] = ['零', '壹', '貳', '參', '肆', '伍', '陸', '柒', '捌', '玖'];
    let digits: &[char; 10] = if !formal { &INFORMAL } else if simplified { &S_FORMAL } else { &T_FORMAL };
    let markers: [char; 3] = if formal { ['拾', '佰', '仟'] } else { ['十', '百', '千'] };
    if v == 0 {
        return digits[0].to_string();
    }
    let mut parts: Vec<(u64, Option<char>)> = Vec::new();
    for pos in (0..4).rev() {
        let d = (v / 10u64.pow(pos)) % 10;
        parts.push((d, if pos == 0 || d == 0 { None } else { Some(markers[pos as usize - 1]) }));
    }
    // Leading zeros are not written.
    while parts.first().is_some_and(|p| p.0 == 0) {
        parts.remove(0);
    }
    // Informal 10..19 drop the tens digit.
    if !formal && (10..20).contains(&v) {
        parts.remove(0);
        parts.insert(0, (1, Some(markers[0])));
        let mut s = markers[0].to_string();
        if v % 10 != 0 {
            s.push(digits[(v % 10) as usize]);
        }
        return s;
    }
    // Trailing zeros dropped, other runs of zeros collapsed.
    while parts.last().is_some_and(|p| p.0 == 0) {
        parts.pop();
    }
    let mut out = String::new();
    let mut zero = false;
    for (d, m) in parts {
        if d == 0 {
            if !zero {
                out.push(digits[0]);
            }
            zero = true;
        } else {
            zero = false;
            out.push(digits[d as usize]);
            if let Some(m) = m {
                out.push(m);
            }
        }
    }
    out
}

fn ethiopic(v: u64) -> String {
    if v == 1 {
        return "\u{1369}".to_string();
    }
    let mut groups = Vec::new();
    let mut k = v;
    while k > 0 {
        groups.push(k % 100);
        k /= 100;
    }
    let digit = |d: u64, tens: bool| -> char { char::from_u32(if tens { 0x1371 + d as u32 } else { 0x1368 + d as u32 }).unwrap_or('?') };
    let last = groups.len() - 1;
    let mut out = String::new();
    for (i, &g) in groups.iter().enumerate().rev() {
        let drop = g == 0 || (i == last && g == 1) || (i % 2 == 1 && g == 1);
        if !drop {
            if g / 10 > 0 {
                out.push(digit(g / 10, true));
            }
            if g % 10 > 0 {
                out.push(digit(g % 10, false));
            }
        }
        if i % 2 == 1 && g != 0 {
            out.push('\u{137B}');
        } else if i % 2 == 0 && i != 0 {
            out.push('\u{137C}');
        }
    }
    out
}

/// The initial representation of `value` in `r`, or `None` when the system
/// cannot represent it.
fn initial(r: &Resolved, value: i64) -> Option<String> {
    let abs = value.unsigned_abs();
    let neg = |body: String| -> String {
        if value < 0 {
            format!("{}{}{}", r.negative.0, body, r.negative.1)
        } else {
            body
        }
    };
    match &r.system {
        System::Cyclic => {
            let n = r.symbols.len() as i64;
            Some(r.symbols[((value - 1).rem_euclid(n)) as usize].clone())
        }
        System::Fixed(first) => {
            let idx = value.checked_sub(*first)?;
            r.symbols.get(usize::try_from(idx).ok()?).cloned()
        }
        System::Symbolic => {
            if abs == 0 {
                return None;
            }
            let n = r.symbols.len() as u64;
            let count = (abs - 1) / n + 1;
            let s = &r.symbols[((abs - 1) % n) as usize];
            if count > 4096 {
                return None;
            }
            Some(neg(s.repeat(count as usize)))
        }
        System::Alphabetic => alphabetic(abs, &r.symbols).map(neg),
        System::Numeric => Some(neg(numeric(abs, &r.symbols))),
        System::Additive => additive(abs, &r.additive).map(neg),
        System::Chinese { simplified, formal } => {
            if abs > 9999 {
                return None;
            }
            Some(neg(chinese(abs, *simplified, *formal)))
        }
        System::Ethiopic => (value >= 1).then(|| ethiopic(abs)),
        System::Extends(_) => None,
    }
}

fn represent(name: &str, value: i64, author: &CounterStyles, depth: u32, style: Option<&crate::ComputedStyle>) -> String {
    let Some(r) = resolve(name, author, 0, style) else {
        return if depth < 8 { represent("decimal", value, author, depth + 1, style) } else { value.to_string() };
    };
    let text = if in_range(&r.range, value) { initial(&r, value) } else { None };
    let mut text = match text {
        Some(t) => t,
        None => {
            return if depth < 8 && !r.fallback.is_empty() && r.fallback != name {
                represent(&r.fallback, value, author, depth + 1, style)
            } else if depth < 8 {
                represent("decimal", value, author, depth + 1, style)
            } else {
                value.to_string()
            }
        }
    };
    let len = text.chars().count();
    if len < r.pad.0 {
        text = r.pad.1.repeat(r.pad.0 - len) + &text;
    }
    text
}

/// The text of `counter(name, <counter-style>)` for `value`.
pub fn counter_text(name: &str, value: i64, author: &CounterStyles) -> String {
    represent(name, value, author, 0, None)
}

/// Like [`counter_text`], in the writing mode of the generated content.
pub fn styled_counter_text(name: &str, value: i64, author: &CounterStyles, style: &crate::ComputedStyle) -> String {
    represent(name, value, author, 0, Some(style))
}

/// The text of a list marker: prefix, the representation and suffix. A
/// suffix ending in a space is returned without it (the marker's gap
/// stands for it) and the flag is false; otherwise the flag is true: the
/// text is exact.
pub fn marker_text(name: &str, value: i64, author: &CounterStyles) -> (String, bool) {
    styled_marker_text(name, value, author, None)
}

/// Like [`marker_text`], in the writing mode of the marker.
pub fn styled_marker_text(name: &str, value: i64, author: &CounterStyles, style: Option<&crate::ComputedStyle>) -> (String, bool) {
    let body = represent(name, value, author, 0, style);
    match resolve(name, author, 0, style) {
        Some(r) => {
            let spaced = r.suffix.ends_with(' ');
            (format!("{}{}{}", r.prefix, body, r.suffix.trim_end_matches(' ')), !spaced)
        }
        None => (format!("{body}."), false),
    }
}

/// Does a counter style of this name exist (predefined or by rule)?
pub fn exists(name: &str, author: &CounterStyles) -> bool {
    find(name, author).is_some()
}

/// `symbols()` (CSS Counter Styles 3 §8): an anonymous style.
pub fn symbols_text(system: &str, symbols: &[String], value: i64) -> Option<String> {
    let sys = match system {
        "cyclic" => System::Cyclic,
        "numeric" => System::Numeric,
        "alphabetic" => System::Alphabetic,
        "symbolic" => System::Symbolic,
        "fixed" => System::Fixed(1),
        _ => return None,
    };
    let range = match sys {
        System::Alphabetic | System::Symbolic => vec![(1, INF)],
        _ => vec![(-INF, INF)],
    };
    let r = Resolved { system: sys, symbols: symbols.to_vec(), additive: Vec::new(), negative: ("-".into(), String::new()), prefix: String::new(), suffix: String::new(), range, pad: (0, String::new()), fallback: "decimal".into() };
    Some(if in_range(&r.range, value) { initial(&r, value) } else { None }.unwrap_or_else(|| value.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(name: &str, v: i64) -> String {
        counter_text(name, v, &HashMap::new())
    }

    #[test]
    fn predefined_styles() {
        assert_eq!(t("decimal", -3), "-3");
        assert_eq!(t("decimal-leading-zero", 7), "07");
        assert_eq!(t("lower-roman", 1994), "mcmxciv");
        assert_eq!(t("upper-alpha", 27), "AA");
        assert_eq!(t("lower-greek", 1), "α");
        assert_eq!(t("cjk-decimal", 12), "一二");
        assert_eq!(t("simp-chinese-informal", 11), "十一");
        assert_eq!(t("simp-chinese-informal", 101), "一百零一");
        assert_eq!(t("simp-chinese-informal", 110), "一百一十");
        assert_eq!(t("trad-chinese-formal", 2), "貳");
        assert_eq!(t("japanese-informal", 1111), "千百十一");
        assert_eq!(t("ethiopic-numeric", 100), "፻");
        assert_eq!(t("ethiopic-numeric", 78010092), "፸፰፻፩፼፺፪");
    }

    #[test]
    fn undefined_name_falls_back_to_decimal() {
        assert_eq!(t("no-such-style", 12), "12");
        assert_eq!(marker_text("no-such-style", 2, &HashMap::new()), ("2.".to_string(), false));
    }

    #[test]
    fn names_are_case_sensitive_except_predefined() {
        let mut m = CounterStyles::new();
        for (name, css) in [
            ("decimal-leading-zero", "system: extends decimal; pad: 3 '0';"),
            ("custom-style", "system: cyclic; symbols: \\2023;"),
            ("a", "system: extends HiRaGaNa;"),
            ("b", "system: extends Decimal-leading-ZERO;"),
            ("c", "system: extends custom-style;"),
            ("d", "system: extends Custom-Style;"),
        ] {
            let decls = rabbithole_css::parse_declaration_list(css);
            m.insert(name.into(), Rc::new(parse_rule(name, &decls).expect("valid")));
        }
        let t = |n: &str| counter_text(n, 1, &m);
        assert_eq!(t("Hiragana"), "あ");
        assert_eq!(t("Decimal-Leading-Zero"), "001");
        assert_eq!(t("custom-style"), "\u{2023}");
        assert_eq!(t("Custom-Style"), "1");
        assert_eq!(t("a"), "あ");
        assert_eq!(t("b"), "001");
        assert_eq!(t("c"), "\u{2023}");
        assert_eq!(t("d"), "1");
    }

    #[test]
    fn fallback_and_rules() {
        assert_eq!(t("lower-roman", 4000), "4000");
        let decls = rabbithole_css::parse_declaration_list("system: cyclic; symbols: 'a' 'b'; suffix: ') ';");
        let rule = parse_rule("ab", &decls).expect("valid");
        let mut m = CounterStyles::new();
        m.insert("ab".into(), Rc::new(rule));
        assert_eq!(counter_text("ab", 3, &m), "a");
        assert_eq!(marker_text("ab", 2, &m), ("b)".to_string(), false));
    }

    #[test]
    fn negative_math_weight_clamps_to_zero() {
        let decls = rabbithole_css::parse_declaration_list("system: additive; additive-symbols: 1 'I', calc(-1) 'X'; range: infinite infinite;");
        let mut m = CounterStyles::new();
        m.insert("w".into(), Rc::new(parse_rule("w", &decls).expect("valid")));
        assert_eq!(counter_text("w", 0, &m), "X");
        assert_eq!(counter_text("w", 1, &m), "I");
    }
}

#[cfg(test)]
mod descriptor_tests {
    use super::*;

    #[test]
    fn descriptors_accept_either_order_and_reject_reserved_words() {
        assert_eq!(validate_descriptor("pad", "\"X\" 10").as_deref(), Some("10 \"X\""));
        assert_eq!(validate_descriptor("additive-symbols", "\"X\" 1").as_deref(), Some("1 \"X\""));
        assert!(validate_descriptor("speak-as", "spell-out").is_some());
        for value in ["none", "inherit", "bullets numbers"] {
            assert!(validate_descriptor("speak-as", value).is_none(), "{value}");
        }
        assert!(parse_rule("decimal", &rabbithole_css::parse_declaration_list("symbols: a")).is_none());
    }
}
