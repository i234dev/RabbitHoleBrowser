//! `palette-mix()` for `font-palette` (CSS Fonts 4 §9.2): parsing and the
//! specified / computed serialization.
use crate::values::{self, components, ident, split_commas};
use rabbithole_css::Token;

#[derive(Debug, Clone, PartialEq)]
enum Source {
    Name(String),
    Mix(Box<PaletteMix>),
}

#[derive(Debug, Clone, PartialEq)]
enum Percent {
    Unset,
    Number(f64),
    /// A calculation, kept as written (resolved in the computed value).
    Calc(Vec<Token>, Option<f64>),
}

#[derive(Debug, Clone, PartialEq)]
struct Item {
    source: Source,
    percent: Percent,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PaletteMix {
    /// The interpolation method as serialized after `in` (`None` when
    /// none was given).
    method: Option<String>,
    items: Vec<Item>,
}

const RECTANGULAR: &[&str] = &["srgb", "srgb-linear", "display-p3", "display-p3-linear", "a98-rgb", "prophoto-rgb", "rec2020", "lab", "oklab", "xyz", "xyz-d50", "xyz-d65"];
const POLAR: &[&str] = &["hsl", "hwb", "lch", "oklch"];

fn method(words: &[String]) -> Option<Option<String>> {
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    match w.as_slice() {
        ["in", s] if RECTANGULAR.contains(s) => Some(match *s {
            "oklab" => Some("in oklab".to_string()),
            "xyz" => Some("in xyz-d65".to_string()),
            s => Some(format!("in {s}")),
        }),
        ["in", s] if POLAR.contains(s) => Some(Some(format!("in {s}"))),
        ["in", s, "shorter", "hue"] if POLAR.contains(s) => Some(Some(format!("in {s}"))),
        ["in", s, h @ ("longer" | "increasing" | "decreasing"), "hue"] if POLAR.contains(s) => Some(Some(format!("in {s} {h} hue"))),
        _ => None,
    }
}

fn percent_of(c: &[Token]) -> Option<Percent> {
    match c {
        [Token::Percentage(p)] if (0.0..=100.0).contains(p) => Some(Percent::Number(*p as f64)),
        [Token::Function(f), ..] if crate::color_calc::is_math_function(f) => {
            let v = values::calc_percentage(c)?;
            Some(Percent::Calc(c.to_vec(), Some(v)))
        }
        _ => None,
    }
}

fn item(group: &[&[Token]]) -> Option<Item> {
    let (mut source, mut percent) = (None, None);
    for c in group {
        if let Some(p) = percent_of(c) {
            if percent.is_some() {
                return None;
            }
            percent = Some(p);
        } else if source.is_none() {
            source = Some(match c {
                [Token::Function(f), ..] if f.eq_ignore_ascii_case("palette-mix") => Source::Mix(Box::new(PaletteMix::parse(c)?)),
                _ => match ident(c) {
                    Some(k) if matches!(k.as_str(), "normal" | "light" | "dark") => Source::Name(k),
                    _ => match c {
                        [Token::Ident(k)] if k.starts_with("--") => Source::Name(k.clone()),
                        _ => return None,
                    },
                },
            });
        } else {
            return None;
        }
    }
    Some(Item { source: source?, percent: percent.unwrap_or(Percent::Unset) })
}

impl PaletteMix {
    /// Parse the component `palette-mix(...)`.
    pub fn parse(c: &[Token]) -> Option<PaletteMix> {
        let [Token::Function(f), inner @ .., Token::CloseParen] = c else { return None };
        if !f.eq_ignore_ascii_case("palette-mix") {
            return None;
        }
        let parts = components(inner);
        let groups = split_commas(&parts);
        let mut iter = groups.iter().peekable();
        let first = iter.peek()?;
        let words: Option<Vec<String>> = first.iter().map(|m| ident(m)).collect();
        let method = match words {
            Some(w) if w.first().is_some_and(|k| k == "in") => {
                iter.next();
                method(&w)?
            }
            _ => None,
        };
        let mut items = Vec::new();
        for g in iter {
            items.push(item(g)?);
        }
        (!items.is_empty()).then_some(PaletteMix { method, items })
    }

    /// The serialization; `computed` resolves calculations first.
    pub fn serialize(&self, computed: bool, css: &dyn Fn(&[Token]) -> String) -> String {
        let n = self.items.len();
        let any_calc = !computed && self.items.iter().any(|i| matches!(i.percent, Percent::Calc(..)));
        let numbers: Vec<Option<f64>> = self.items.iter().map(|i| match &i.percent {
            Percent::Unset => None,
            Percent::Number(p) => Some(*p),
            Percent::Calc(_, v) => if computed { *v } else { None },
        }).collect();
        // The percentage written after each palette, if any.
        let shown: Vec<Option<String>> = if any_calc {
            self.items.iter().map(|i| match &i.percent {
                Percent::Unset => None,
                Percent::Number(p) => Some(format!("{}%", values_num(*p))),
                Percent::Calc(text, _) => Some(css(text)),
            }).collect()
        } else {
            let given: f64 = numbers.iter().flatten().sum();
            let unset = numbers.iter().filter(|p| p.is_none()).count();
            let fill = if unset > 0 { (100.0 - given).max(0.0) / unset as f64 } else { 0.0 };
            let full: Vec<f64> = numbers.iter().map(|p| p.unwrap_or(fill)).collect();
            let even = 100.0 / n as f64;
            if full.iter().all(|p| (p - even).abs() < 1e-4) {
                vec![None; n]
            } else {
                full.iter().map(|p| Some(format!("{}%", values_num(*p)))).collect()
            }
        };
        let mut out = String::from("palette-mix(");
        // (The default `oklab` is written in computed values only.)
        if let Some(m) = self.method.as_ref().filter(|m| computed || *m != "in oklab") {
            out.push_str(m);
            out.push_str(", ");
        }
        let parts: Vec<String> = self.items.iter().zip(shown).map(|(i, p)| {
            let name = match &i.source {
                Source::Name(k) => k.clone(),
                Source::Mix(m) => m.serialize(computed, css),
            };
            match p {
                Some(p) => format!("{name} {p}"),
                None => name,
            }
        }).collect();
        out.push_str(&parts.join(", "));
        out.push(')');
        out
    }
}

fn values_num(v: f64) -> String {
    crate::color_calc::fmt_number((v * 1e4).round() / 1e4)
}
