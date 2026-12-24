//! `dynamic-range-limit` (CSS Color HDR 1 §"dynamic-range-limit"): a
//! keyword, or `dynamic-range-limit-mix()` of limits. The computed value of
//! a mix is flat: the share of each keyword, out of 100%.
use crate::color_calc::{fmt_number, is_math_function};
use crate::values::{self, components, ident, split_commas};
use rabbithole_css::Token;

/// The keywords, in the order a computed mix writes them.
const KEYWORDS: [&str; 3] = ["standard", "constrained", "no-limit"];

/// The share of each of [`KEYWORDS`], summing to 1.
type Weights = [f64; 3];

/// The items of `dynamic-range-limit-mix(...)`: two or more of
/// `<'dynamic-range-limit'> && <percentage [0,100]>`, each as (limit,
/// percentage component).
fn items(c: &[Token]) -> Option<Vec<(&[Token], &[Token])>> {
    let [Token::Function(f), inner @ .., Token::CloseParen] = c else { return None };
    if !f.eq_ignore_ascii_case("dynamic-range-limit-mix") {
        return None;
    }
    let parts = components(inner);
    let groups = split_commas(&parts);
    if groups.len() < 2 {
        return None;
    }
    groups.iter().map(|group| match group[..] {
        [a, b] if is_percentage(b) => Some((a, b)),
        [a, b] if is_percentage(a) => Some((b, a)),
        _ => None,
    }).collect()
}

fn is_percentage(c: &[Token]) -> bool {
    match c {
        [Token::Percentage(_)] => true,
        [Token::Function(f), ..] => is_math_function(f),
        _ => false,
    }
}

/// The percentage of an item. A literal outside [0, 100] is invalid; a
/// calculation is clamped.
fn percentage(c: &[Token]) -> Option<f64> {
    match c {
        [Token::Percentage(p)] => (0.0..=100.0).contains(p).then_some(f64::from(*p)),
        _ => values::calc_percentage(c).map(|v| v.clamp(0.0, 100.0)),
    }
}

/// The weights of a limit, or `None` when it is invalid (which includes a
/// mix whose percentages are all zero).
fn weights(c: &[Token]) -> Option<Weights> {
    if let Some(k) = ident(c) {
        let i = KEYWORDS.iter().position(|w| *w == k)?;
        let mut out = [0.0; 3];
        out[i] = 1.0;
        return Some(out);
    }
    let mut sum = [0.0; 3];
    let mut total = 0.0;
    for (limit, share) in items(c)? {
        let (w, p) = (weights(limit)?, percentage(share)?);
        for i in 0..3 {
            sum[i] += w[i] * p;
        }
        total += p;
    }
    (total > 0.0).then(|| sum.map(|v| v / total))
}

fn text(w: Weights) -> String {
    let percent = w.map(|v| (v * 1e6).round() / 1e4);
    let used: Vec<usize> = (0..3).filter(|&i| percent[i] > 0.0).collect();
    if let [only] = used[..] {
        return KEYWORDS[only].to_string();
    }
    let parts: Vec<String> = used.iter().map(|&i| format!("{} {}%", KEYWORDS[i], fmt_number(percent[i]))).collect();
    format!("dynamic-range-limit-mix({})", parts.join(", "))
}

/// The computed value of the declared components.
pub fn computed(comps: &[&[Token]]) -> Option<String> {
    let [c] = comps else { return None };
    weights(c).map(text)
}

/// The specified value: the mix as written, each limit before its
/// percentage.
pub fn specified(comps: &[&[Token]], css: &dyn Fn(&[Token]) -> String) -> Option<String> {
    let [c] = comps else { return None };
    weights(c)?;
    written(c, css)
}

fn written(c: &[Token], css: &dyn Fn(&[Token]) -> String) -> Option<String> {
    if let Some(k) = ident(c) {
        return Some(k);
    }
    let parts: Option<Vec<String>> = items(c)?.into_iter().map(|(limit, share)| {
        let share = match share {
            [Token::Percentage(p)] => format!("{}%", fmt_number(f64::from(*p))),
            _ => css(share),
        };
        Some(format!("{} {share}", written(limit, css)?))
    }).collect();
    Some(format!("dynamic-range-limit-mix({})", parts?.join(", ")))
}

/// The computed value `t` of the way from the computed value `a` to `b`
/// (interpolation is linear in the share of each keyword).
pub fn interpolate(a: &str, b: &str, t: f32) -> Option<String> {
    let parse = |v: &str| {
        let tokens = rabbithole_css::Tokenizer::tokenize(v);
        let parts = components(&tokens);
        let [c] = parts[..] else { return None };
        weights(c)
    };
    let (a, b) = (parse(a)?, parse(b)?);
    let t = f64::from(t).clamp(0.0, 1.0);
    Some(text([0, 1, 2].map(|i| a[i] * (1.0 - t) + b[i] * t)))
}
