//! CSS Gaps 1 gap decorations in the CSSOM: specified values, shorthand
//! expansion and serialization, computed values.

use super::{color_css, css_wide, px, tokens_to_css};
use rabbithole_css::Token;
use rabbithole_style::props::gaps::{self as g, Axis, Part};
use rabbithole_style::values;
use rabbithole_style::{ComputedStyle, GapEntry, GapInset, Length};

/// Whether a property belongs to CSS Gaps decorations (the multi-column
/// `column-rule*` included).
pub(super) fn handles(name: &str) -> bool {
    // (Prefix checks only: this runs for every property name.)
    matches!(name.as_bytes().first(), Some(b'c' | b'r')) && g::property(name).is_some()
}

fn substituted(tokens: &[Token]) -> bool {
    tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")))
}

/// The specified value of a gap property, or None when invalid.
pub(super) fn specified(name: &str, tokens: &[Token]) -> Option<String> {
    let parts = values::components(tokens);
    if let [c] = parts.as_slice() {
        if let Some(k) = values::ident(c).filter(|k| css_wide(k)) {
            return Some(k);
        }
    }
    if substituted(tokens) {
        return Some(tokens_to_css(tokens));
    }
    if !g::valid(name, &parts) {
        return None;
    }
    let (_, part) = g::property(name)?;
    let text = |c: &[Token]| -> String {
        if matches!(c, [Token::Number(n, _)] if *n == 0.0) && matches!(part, Part::Width | Part::Inset | Part::InsetCap | Part::InsetJunction | Part::InsetStart | Part::InsetEnd | Part::InsetOne(_)) {
            "0px".into()
        } else {
            tokens_to_css(c)
        }
    };
    let mut out = String::new();
    for c in &parts {
        match c {
            [Token::Comma] => out.push(','),
            _ => {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&text(c));
            }
        }
    }
    Some(out)
}

/// The specified longhand values of a `<gap-rule-list>`: width, style and
/// color lists.
fn rule_lists(value: &str) -> Option<[String; 3]> {
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    let parts = values::components(&tokens);
    let list = g::parse_list(&parts, &|c: &[&[Token]]| {
        let [w, s, col] = g::rule_parts(c)?;
        Some([
            w.map_or("medium".to_string(), tokens_to_css),
            s.map_or("none".to_string(), tokens_to_css),
            col.map_or("currentcolor".to_string(), tokens_to_css),
        ])
    })?;
    Some([0, 1, 2].map(|i| g::list_css(&list, |t| t[i].clone())))
}

/// The four specified inset values of an inset shorthand (cap-start,
/// cap-end, junction-start, junction-end; `None` = not set).
fn inset_texts(part: Part, value: &str) -> Option<[Option<String>; 4]> {
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    let parts = values::components(&tokens);
    let one = |c: &[Token]| if matches!(c, [Token::Number(n, _)] if *n == 0.0) { "0px".to_string() } else { tokens_to_css(c) };
    let pair = |c: &[&[Token]]| -> Option<(String, String)> {
        match c {
            [a] => Some((one(a), one(a))),
            [a, b] => Some((one(a), one(b))),
            _ => None,
        }
    };
    Some(match part {
        Part::Inset => {
            let slash = parts.iter().position(|c| matches!(c, [Token::Delim('/')]));
            let (cap, junction) = match slash {
                Some(i) => (&parts[..i], Some(&parts[i + 1..])),
                None => (&parts[..], None),
            };
            let (cs, ce) = pair(cap)?;
            let (js, je) = match junction {
                Some(j) => pair(j)?,
                None => (cs.clone(), ce.clone()),
            };
            [Some(cs), Some(ce), Some(js), Some(je)]
        }
        Part::InsetCap => {
            let (s, e) = pair(&parts)?;
            [Some(s), Some(e), None, None]
        }
        Part::InsetJunction => {
            let (s, e) = pair(&parts)?;
            [None, None, Some(s), Some(e)]
        }
        Part::InsetStart | Part::InsetEnd => {
            let [c] = parts.as_slice() else { return None };
            let v = one(c);
            if part == Part::InsetStart { [Some(v.clone()), None, Some(v), None] } else { [None, Some(v.clone()), None, Some(v)] }
        }
        _ => return None,
    })
}

const COLUMN: [&str; 9] = ["column-rule-width", "column-rule-style", "column-rule-color", "column-rule-break", "column-rule-visibility-items",
    "column-rule-inset-cap-start", "column-rule-inset-cap-end", "column-rule-inset-junction-start", "column-rule-inset-junction-end"];
const ROW: [&str; 9] = ["row-rule-width", "row-rule-style", "row-rule-color", "row-rule-break", "row-rule-visibility-items",
    "row-rule-inset-cap-start", "row-rule-inset-cap-end", "row-rule-inset-junction-start", "row-rule-inset-junction-end"];

/// The longhand declarations of a gap shorthand (None for a longhand, an
/// invalid value or one left as written).
pub(super) fn expand(name: &str, value: &str) -> Option<Vec<(&'static str, String)>> {
    if !handles(name) || g::is_longhand(name) {
        return None;
    }
    let (axis, part) = g::property(name)?;
    let axes: &[&[&'static str; 9]] = match axis {
        Axis::Column => &[&COLUMN],
        Axis::Row => &[&ROW],
        Axis::Both => &[&COLUMN, &ROW],
    };
    let longhands = g::longhands(name)?;
    if css_wide(value) {
        return Some(longhands.into_iter().map(|l| (l, value.to_string())).collect());
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    if substituted(&tokens) {
        return None;
    }
    let mut out = Vec::new();
    match part {
        Part::Rule => {
            let lists = rule_lists(value)?;
            for a in axes {
                for i in 0..3 {
                    out.push((a[i], lists[i].clone()));
                }
            }
        }
        Part::Width | Part::Style | Part::Color | Part::Break | Part::Visibility => {
            let v = specified(name, &tokens)?;
            for l in longhands {
                out.push((l, v.clone()));
            }
        }
        _ => {
            let texts = inset_texts(part, value)?;
            for a in axes {
                for (i, t) in texts.iter().enumerate() {
                    if let Some(t) = t {
                        out.push((a[5 + i], t.clone()));
                    }
                }
            }
        }
    }
    Some(out)
}

/// One `<gap-rule>` from its specified parts (default parts omitted).
fn rule_item(w: &str, s: &str, c: &str) -> String {
    let mut parts = Vec::new();
    if w != "medium" {
        parts.push(w);
    }
    if s != "none" {
        parts.push(s);
    }
    if c != "currentcolor" {
        parts.push(c);
    }
    if parts.is_empty() { "medium".into() } else { parts.join(" ") }
}

/// Split a specified list into its entries, as text.
fn text_list(value: &str) -> Option<Vec<GapEntry<String>>> {
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    let parts = values::components(&tokens);
    g::parse_list(&parts, &|c: &[&[Token]]| match c {
        [c] => Some(tokens_to_css(c)),
        _ => None,
    })
}

/// `<gap-rule-list>` from width, style and color lists of the same shape.
fn combine_rule(w: &str, s: &str, c: &str) -> Option<String> {
    if css_wide(w) || css_wide(s) || css_wide(c) {
        return (w == s && s == c).then(|| w.to_string());
    }
    let (wl, sl, cl) = (text_list(w)?, text_list(s)?, text_list(c)?);
    if !g::same_shape(&wl, &sl) || !g::same_shape(&wl, &cl) {
        return None;
    }
    let mut out = Vec::new();
    for ((a, b), c) in wl.iter().zip(&sl).zip(&cl) {
        out.push(match (a, b, c) {
            (GapEntry::One(a), GapEntry::One(b), GapEntry::One(c)) => rule_item(a, b, c),
            (GapEntry::Repeat(n, a), GapEntry::Repeat(_, b), GapEntry::Repeat(_, c)) => format!(
                "repeat({}, {})",
                n.map_or("auto".to_string(), |n| n.to_string()),
                a.iter().zip(b).zip(c).map(|((a, b), c)| rule_item(a, b, c)).collect::<Vec<_>>().join(", ")
            ),
            _ => return None,
        });
    }
    Some(out.join(", "))
}

/// A gap shorthand's value from its longhands' values (None when they
/// cannot form one).
pub(super) fn shorthand(name: &str, get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if !handles(name) || g::is_longhand(name) {
        return None;
    }
    let (axis, part) = g::property(name)?;
    let one_axis = |a: &[&'static str; 9]| -> Option<String> {
        let v = |i: usize| get(a[i]);
        match part {
            Part::Rule => combine_rule(&v(0)?, &v(1)?, &v(2)?),
            Part::Width => v(0),
            Part::Style => v(1),
            Part::Color => v(2),
            Part::Break => v(3),
            Part::Visibility => v(4),
            Part::InsetCap | Part::InsetJunction => {
                let o = if part == Part::InsetCap { 5 } else { 7 };
                let (s, e) = (v(o)?, v(o + 1)?);
                Some(if s == e { s } else if css_wide(&s) || css_wide(&e) { return None } else { format!("{s} {e}") })
            }
            Part::InsetStart | Part::InsetEnd => {
                let o = if part == Part::InsetStart { 5 } else { 6 };
                let (c, j) = (v(o)?, v(o + 2)?);
                (c == j).then_some(c)
            }
            Part::Inset => {
                let vals = [v(5)?, v(6)?, v(7)?, v(8)?];
                if vals.iter().all(|x| *x == vals[0]) {
                    return Some(vals[0].clone());
                }
                if vals.iter().any(|x| css_wide(x)) {
                    return None;
                }
                Some(format!("{} {} / {} {}", vals[0], vals[1], vals[2], vals[3]))
            }
            _ => None,
        }
    };
    match axis {
        Axis::Column => one_axis(&COLUMN),
        Axis::Row => one_axis(&ROW),
        Axis::Both => {
            let (a, b) = (one_axis(&COLUMN)?, one_axis(&ROW)?);
            (a == b).then_some(a)
        }
    }
}

// --------------------------------------------------------------- computed

fn num(v: f32) -> String {
    super::images::number(v)
}

fn lp_css(l: &Length) -> String {
    match *l {
        Length::Percent(p) => format!("{}%", num(p)),
        Length::Calc(v, p) if p == 0.0 => px(v),
        Length::Calc(v, p) if v == 0.0 => format!("{}%", num(p)),
        Length::Calc(v, p) if v < 0.0 => format!("calc({}% - {})", num(p), px(-v)),
        Length::Calc(v, p) => format!("calc({}% + {})", num(p), px(v)),
        ref l => px(l.resolve_or_zero(0.0)),
    }
}

fn inset_css(i: &GapInset) -> String {
    match i {
        GapInset::OverlapJoin => "overlap-join".into(),
        GapInset::Len(l) => lp_css(l),
    }
}

/// The computed value of a gap property (None for other properties).
pub(super) fn computed(s: &ComputedStyle, prop: &str) -> Option<String> {
    if !handles(prop) {
        return None;
    }
    let (axis, part) = g::property(prop)?;
    let rules = g::rules(s);
    let style_css = rabbithole_style::props::multicol::rule_style_css;
    let one_axis = |column: bool| -> String {
        let (w, st, c) = if column { g::column_lists(s) } else { g::row_lists(s) };
        let a = if column { &rules.column } else { &rules.row };
        let color = |c: &Option<rabbithole_gfx::Color>| color_css(c.unwrap_or(s.color));
        match part {
            Part::Rule => {
                if !g::same_shape(&w, &st) || !g::same_shape(&w, &c) {
                    return String::new();
                }
                let item = |w: &f32, st: &u8, c: &Option<rabbithole_gfx::Color>| match *st {
                    0 => format!("{} {}", px(*w), color(c)),
                    _ => format!("{} {} {}", px(*w), style_css(*st), color(c)),
                };
                let mut out = Vec::new();
                for ((a, b), cc) in w.iter().zip(&st).zip(&c) {
                    out.push(match (a, b, cc) {
                        (GapEntry::One(a), GapEntry::One(b), GapEntry::One(cc)) => item(a, b, cc),
                        (GapEntry::Repeat(n, a), GapEntry::Repeat(_, b), GapEntry::Repeat(_, cc)) => format!(
                            "repeat({}, {})",
                            n.map_or("auto".to_string(), |n| n.to_string()),
                            a.iter().zip(b).zip(cc).map(|((a, b), cc)| item(a, b, cc)).collect::<Vec<_>>().join(", ")
                        ),
                        _ => return String::new(),
                    });
                }
                out.join(", ")
            }
            Part::Width => g::list_css(&w, |v| px(*v)),
            Part::Style => g::list_css(&st, |v| style_css(*v).to_string()),
            Part::Color => match a.modern.as_deref().filter(|m| m.0 == c) {
                Some((_, modern)) => {
                    let pairs: Vec<_> = c.iter().zip(modern).map(|(c, m)| match (c, m) {
                        (GapEntry::One(c), GapEntry::One(m)) => GapEntry::One((*c, m.clone())),
                        (GapEntry::Repeat(n, c), GapEntry::Repeat(_, m)) => GapEntry::Repeat(*n, c.iter().copied().zip(m.iter().cloned()).collect()),
                        (GapEntry::One(c), _) => GapEntry::One((*c, None)),
                        (GapEntry::Repeat(n, c), _) => GapEntry::Repeat(*n, c.iter().map(|c| (*c, None)).collect()),
                    }).collect();
                    g::list_css(&pairs, |(c, m)| m.as_ref().map_or_else(|| color(c), |m| m.to_css()))
                }
                None => g::list_css(&c, color),
            },
            Part::Break => g::BREAK_CSS[a.brk as usize % 3].into(),
            Part::Visibility => g::VISIBILITY_CSS[a.visibility as usize % 4].into(),
            Part::InsetOne(i) => inset_css(&a.inset[i as usize]),
            Part::InsetCap | Part::InsetJunction => {
                let o = if part == Part::InsetCap { 0 } else { 2 };
                let (x, y) = (inset_css(&a.inset[o]), inset_css(&a.inset[o + 1]));
                if x == y { x } else { format!("{x} {y}") }
            }
            Part::InsetStart | Part::InsetEnd => {
                let o = if part == Part::InsetStart { 0 } else { 1 };
                let (x, y) = (inset_css(&a.inset[o]), inset_css(&a.inset[o + 2]));
                if x == y { x } else { String::new() }
            }
            Part::Inset => {
                let v: Vec<String> = a.inset.iter().map(inset_css).collect();
                if v.iter().all(|x| *x == v[0]) { v[0].clone() } else { format!("{} {} / {} {}", v[0], v[1], v[2], v[3]) }
            }
            Part::Overlap => if rules.column_over_row { "column-over-row" } else { "row-over-column" }.into(),
        }
    };
    Some(match axis {
        Axis::Column => one_axis(true),
        Axis::Row => one_axis(false),
        Axis::Both if part == Part::Overlap => one_axis(true),
        Axis::Both => {
            let (a, b) = (one_axis(true), one_axis(false));
            if a == b { a } else { String::new() }
        }
    })
}
