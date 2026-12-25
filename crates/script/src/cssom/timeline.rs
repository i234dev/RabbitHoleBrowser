//! Scroll-driven animation properties (`animation-timeline`,
//! `animation-range*`, `scroll-timeline*`, `view-timeline*`,
//! `timeline-scope`) and the `animation` shorthand in the CSSOM: specified
//! values, shorthand expansion and serialization.

use super::{css_wide, tokens_to_css};
use rabbithole_css::Token;
use rabbithole_style::props::timeline as t;
use rabbithole_style::values::{self, components, ident, is_ident, split_commas, LengthContext};

const PROBE: LengthContext = LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 8.0, ex: 8.0, ic: 16.0, lh: 19.2 };

/// The longhands of `animation` in serialization order of the shorthand.
const ANIMATION: [&str; 11] = [
    "animation-duration", "animation-timing-function", "animation-delay", "animation-iteration-count", "animation-direction",
    "animation-fill-mode", "animation-play-state", "animation-name", "animation-timeline", "animation-range-start", "animation-range-end",
];

/// The longhands of a shorthand of this module.
pub(super) fn longhands(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "animation" => &ANIMATION,
        "animation-range" => &["animation-range-start", "animation-range-end"],
        "scroll-timeline" => &["scroll-timeline-name", "scroll-timeline-axis"],
        "view-timeline" => &["view-timeline-name", "view-timeline-axis", "view-timeline-inset"],
        _ => return None,
    })
}

/// The shorthands a longhand may be serialized through, most specific
/// last.
pub(super) fn shorthands_of(longhand: &str) -> &'static [&'static str] {
    match longhand {
        "animation-range-start" | "animation-range-end" => &["animation", "animation-range"],
        "animation-duration" | "animation-timing-function" | "animation-delay" | "animation-iteration-count" | "animation-direction"
        | "animation-fill-mode" | "animation-play-state" | "animation-name" | "animation-timeline" => &["animation"],
        "scroll-timeline-name" | "scroll-timeline-axis" => &["scroll-timeline"],
        "view-timeline-name" | "view-timeline-axis" | "view-timeline-inset" => &["view-timeline"],
        _ => &[],
    }
}

/// Properties whose specified values this module validates and
/// serializes.
pub(super) fn handles(name: &str) -> bool {
    t::property(name) || name == "animation"
}

fn substituted(tokens: &[Token]) -> bool {
    tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")))
}

// ----------------------------------------------------------- specified text

/// A `<length-percentage>` as specified (math functions canonical, `0`
/// as `0px`).
fn lp_text(c: &[Token]) -> Option<String> {
    t::length_percentage(c, &PROBE)?;
    if matches!(c, [Token::Number(..)]) {
        return Some("0px".into());
    }
    match rabbithole_style::specified_math::specified("margin-left", c, &tokens_to_css) {
        Some(Some(v)) => Some(v),
        Some(None) => None,
        None => Some(tokens_to_css(c)),
    }
}

fn inset_value_text(c: &[Token]) -> Option<String> {
    if is_ident(c, "auto") { Some("auto".into()) } else { lp_text(c) }
}

/// `[auto | <length-percentage>]{1,2}`: one value when both are equal.
fn inset_text(comps: &[&[Token]]) -> Option<String> {
    match comps {
        [a] => inset_value_text(a),
        [a, b] => {
            let (a, b) = (inset_value_text(a)?, inset_value_text(b)?);
            Some(if a == b { a } else { format!("{a} {b}") })
        }
        _ => None,
    }
}

fn axis_text(c: &[Token]) -> Option<&'static str> {
    t::TimelineAxis::parse(&ident(c)?).map(t::TimelineAxis::css)
}

fn dashed_text(c: &[Token]) -> Option<String> {
    match c {
        [Token::Ident(s)] if s.starts_with("--") && s.len() > 2 => Some(s.clone()),
        _ => None,
    }
}

fn name_text(c: &[Token]) -> Option<String> {
    if is_ident(c, "none") { Some("none".into()) } else { dashed_text(c) }
}

/// The axis and the inset components of `<axis> || <inset>`.
fn axis_and_inset<'a>(comps: &[&'a [Token]]) -> Option<(&'static str, Vec<&'a [Token]>)> {
    t::parse_axis_and_inset(comps, &PROBE)?;
    let axis = comps.iter().find_map(|c| axis_text(c)).unwrap_or("block");
    let rest = comps.iter().copied().filter(|c| axis_text(c).is_none()).collect();
    Some((axis, rest))
}

fn timeline_text(item: &[&[Token]]) -> Option<String> {
    t::parse_timeline(item, &PROBE)?;
    let [c] = item else { return None };
    if let [Token::Function(f), ..] = c {
        let args = components(values::strip_function(c));
        if f.eq_ignore_ascii_case("scroll") {
            let mut parts = Vec::new();
            if let Some(k) = args.iter().find_map(|a| ident(a).filter(|k| t::Scroller::parse(k).is_some())) {
                if k != "nearest" {
                    parts.push(k);
                }
            }
            if let Some(k) = args.iter().find_map(|a| axis_text(a)) {
                if k != "block" {
                    parts.push(k.to_string());
                }
            }
            return Some(format!("scroll({})", parts.join(" ")));
        }
        let (axis, rest) = axis_and_inset(&args)?;
        let mut parts = Vec::new();
        if axis != "block" {
            parts.push(axis.to_string());
        }
        if !rest.is_empty() {
            let inset = inset_text(&rest)?;
            if inset != "auto" {
                parts.push(inset);
            }
        }
        return Some(format!("view({})", parts.join(" ")));
    }
    if is_ident(c, "auto") {
        return Some("auto".into());
    }
    if is_ident(c, "none") {
        return Some("none".into());
    }
    dashed_text(c)
}

/// One range edge at the start of `comps`: its text (the default offset
/// after a name omitted) and the components used.
fn edge_text(comps: &[&[Token]], start: bool) -> Option<(String, usize)> {
    t::parse_edge(comps, start, &PROBE)?;
    let first = comps.first()?;
    if let Some(k) = ident(first) {
        if k == "normal" {
            return Some((k, 1));
        }
        return Some(match comps.get(1).and_then(|c| lp_text(c).map(|text| (c, text))) {
            Some((c, text)) => {
                let default = if start { 0.0 } else { 100.0 };
                if matches!(c, [Token::Percentage(p)] if *p == default) { (k, 2) } else { (format!("{k} {text}"), 2) }
            }
            None => (k, 1),
        });
    }
    Some((lp_text(first)?, 1))
}

fn edge_item_text(item: &[&[Token]], start: bool) -> Option<String> {
    let (text, used) = edge_text(item, start)?;
    (used == item.len()).then_some(text)
}

/// `<start> <end>?` as the texts of the two longhands.
fn range_pair_text(item: &[&[Token]]) -> Option<(String, String)> {
    t::parse_range_pair(item, &PROBE)?;
    let (start, used) = edge_text(item, true)?;
    let rest = &item[used..];
    if rest.is_empty() {
        let named = ident(item[0]).filter(|k| k != "normal");
        return Some((start, named.unwrap_or_else(|| "normal".into())));
    }
    let (end, used) = edge_text(rest, false)?;
    (used == rest.len()).then_some((start, end))
}

fn list_text(comps: &[&[Token]], f: impl Fn(&[&[Token]]) -> Option<String>) -> Option<String> {
    let items = split_commas(comps);
    if items.iter().any(|i| i.is_empty()) {
        return None;
    }
    let texts: Option<Vec<String>> = items.iter().map(|i| f(i)).collect();
    Some(texts?.join(", "))
}

fn single(item: &[&[Token]], f: impl Fn(&[Token]) -> Option<String>) -> Option<String> {
    match item {
        [c] => f(c),
        _ => None,
    }
}

/// The specified value of a property of this module (`None` = invalid).
pub(super) fn specified(name: &str, tokens: &[Token]) -> Option<String> {
    let parts = components(tokens);
    if let [c] = parts.as_slice() {
        if let Some(k) = ident(c).filter(|k| css_wide(k)) {
            return Some(k);
        }
    }
    if substituted(tokens) {
        return Some(tokens_to_css(tokens));
    }
    match name {
        "animation" => expand_animation(&parts).map(|_| tokens_to_css(tokens)),
        "animation-timeline" => list_text(&parts, timeline_text),
        "animation-range-start" => list_text(&parts, |i| edge_item_text(i, true)),
        "animation-range-end" => list_text(&parts, |i| edge_item_text(i, false)),
        "animation-range" => list_text(&parts, |i| range_pair_text(i).map(|(s, e)| range_shorthand(&s, &e))),
        "scroll-timeline-name" | "view-timeline-name" => list_text(&parts, |i| single(i, name_text)),
        "scroll-timeline-axis" | "view-timeline-axis" => list_text(&parts, |i| single(i, |c| axis_text(c).map(String::from))),
        "view-timeline-inset" => list_text(&parts, inset_text),
        "timeline-scope" => scope_text(&parts),
        "scroll-timeline" => expand_scroll(&parts).map(|_| tokens_to_css(tokens)),
        "view-timeline" => expand_view(&parts).map(|_| tokens_to_css(tokens)),
        _ => None,
    }
}

fn scope_text(parts: &[&[Token]]) -> Option<String> {
    if let [c] = parts {
        if is_ident(c, "none") || is_ident(c, "all") {
            return ident(c);
        }
    }
    list_text(parts, |i| single(i, dashed_text))
}

// ------------------------------------------------------ shorthand expansion

/// `animation-range: <start> <end>?` for one item: the shorthand text
/// (the end is omitted when it repeats the start's range name, or, for a
/// start without one, is `normal` or `100%`).
fn range_shorthand(start: &str, end: &str) -> String {
    let first = start.split_whitespace().next().unwrap_or("");
    let omit = if t::RangeName::parse(first).is_some() { end == first } else { end == "normal" || end == "100%" };
    if omit { start.to_string() } else { format!("{start} {end}") }
}

type Longhands = Vec<(&'static str, String)>;

fn joined(lists: Vec<(&'static str, Vec<String>)>) -> Longhands {
    lists.into_iter().map(|(k, v)| (k, v.join(", "))).collect()
}

fn expand_scroll(parts: &[&[Token]]) -> Option<Longhands> {
    let items = split_commas(parts);
    let (mut names, mut axes) = (Vec::new(), Vec::new());
    for item in &items {
        let (n, a) = match item.as_slice() {
            [n] => (name_text(n)?, "block"),
            [n, a] => (name_text(n)?, axis_text(a)?),
            _ => return None,
        };
        names.push(n);
        axes.push(a.to_string());
    }
    Some(joined(vec![("scroll-timeline-name", names), ("scroll-timeline-axis", axes)]))
}

fn expand_view(parts: &[&[Token]]) -> Option<Longhands> {
    let items = split_commas(parts);
    let (mut names, mut axes, mut insets) = (Vec::new(), Vec::new(), Vec::new());
    for item in &items {
        let (n, rest) = item.split_first()?;
        let (axis, inset) = axis_and_inset(rest)?;
        names.push(name_text(n)?);
        axes.push(axis.to_string());
        insets.push(if inset.is_empty() { "auto".to_string() } else { inset_text(&inset)? });
    }
    Some(joined(vec![("view-timeline-name", names), ("view-timeline-axis", axes), ("view-timeline-inset", insets)]))
}

fn expand_range(parts: &[&[Token]]) -> Option<Longhands> {
    let items = split_commas(parts);
    let (mut starts, mut ends) = (Vec::new(), Vec::new());
    for item in &items {
        let (s, e) = range_pair_text(item)?;
        starts.push(s);
        ends.push(e);
    }
    Some(joined(vec![("animation-range-start", starts), ("animation-range-end", ends)]))
}

/// The `animation` shorthand's longhand lists.
fn expand_animation(parts: &[&[Token]]) -> Option<Longhands> {
    let mut lists: Vec<Vec<String>> = vec![Vec::new(); 8];
    let items = split_commas(parts);
    if items.iter().any(|i| i.is_empty()) {
        return None;
    }
    for item in &items {
        let (mut duration, mut timing, mut delay, mut count, mut direction, mut fill, mut state, mut name) = (None, None, None, None, None, None, None, None);
        let mut times = 0;
        for c in item {
            if let [Token::Number(n, _)] = c {
                if count.replace(format!("{n}")).is_some() {
                    return None;
                }
            } else if is_ident(c, "auto") {
                if times == 0 {
                    duration = Some("auto".to_string());
                    times = 1;
                } else {
                    return None;
                }
            } else if rabbithole_style::props::seconds(c).is_some() {
                // (A negative duration is invalid.)
                if times == 0 && rabbithole_style::props::seconds(c).is_some_and(|v| v < 0.0) {
                    return None;
                }
                match times {
                    0 => duration = Some(tokens_to_css(c)),
                    1 => delay = Some(tokens_to_css(c)),
                    _ => return None,
                }
                times += 1;
            } else if let Some(tn) = rabbithole_style::props::misc::timing_name(c) {
                // (A second keyword of one longhand is the keyframes name.)
                if timing.is_some() {
                    if !matches!(c, [Token::Ident(_)]) || name.replace(tokens_to_css(c)).is_some() {
                        return None;
                    }
                } else {
                    timing = Some(tn);
                }
            } else if let Some(k) = ident(c) {
                let slot = match k.as_str() {
                    "infinite" => &mut count,
                    "normal" | "reverse" | "alternate" | "alternate-reverse" => &mut direction,
                    "forwards" | "backwards" | "both" => &mut fill,
                    "running" | "paused" => &mut state,
                    "none" => {
                        if fill.is_none() {
                            fill = Some("none".to_string());
                        } else if name.is_none() {
                            name = Some("none".to_string());
                        } else {
                            return None;
                        }
                        continue;
                    }
                    _ => {
                        if css_wide(&k) || name.is_some() {
                            return None;
                        }
                        name = Some(tokens_to_css(c));
                        continue;
                    }
                };
                if slot.is_none() {
                    *slot = Some(k);
                } else if name.replace(tokens_to_css(c)).is_some() {
                    return None;
                }
            } else if let [Token::String(_)] = c {
                if name.replace(tokens_to_css(c)).is_some() {
                    return None;
                }
            } else {
                return None;
            }
        }
        let values = [duration, timing, delay, count, direction, fill, state, name];
        let defaults = ["auto", "ease", "0s", "1", "normal", "none", "running", "none"];
        for (i, v) in values.into_iter().enumerate() {
            lists[i].push(v.unwrap_or_else(|| defaults[i].to_string()));
        }
    }
    let mut out = joined(ANIMATION[..8].iter().copied().zip(lists).collect());
    out.push(("animation-timeline", "auto".into()));
    out.push(("animation-range-start", "normal".into()));
    out.push(("animation-range-end", "normal".into()));
    Some(out)
}

/// The longhand values a shorthand of this module sets (`None` = not a
/// shorthand here, or its value cannot be split, e.g. it uses `var()`).
pub(super) fn expand(name: &str, value: &str) -> Option<Longhands> {
    let list = longhands(name)?;
    if css_wide(value) {
        return Some(list.iter().map(|l| (*l, value.to_string())).collect());
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    if substituted(&tokens) {
        return None;
    }
    let parts = components(&tokens);
    match name {
        "animation" => expand_animation(&parts),
        "animation-range" => expand_range(&parts),
        "scroll-timeline" => expand_scroll(&parts),
        "view-timeline" => expand_view(&parts),
        _ => None,
    }
}

// ------------------------------------------------- shorthand serialization

/// The comma-separated items of a longhand's text, each as its
/// space-separated components.
fn items(text: &str) -> Vec<Vec<String>> {
    let tokens = rabbithole_css::Tokenizer::tokenize(text);
    split_commas(&components(&tokens)).iter().map(|i| i.iter().map(|c| tokens_to_css(c)).collect()).collect()
}

/// A shorthand's value from its longhands' values (None when they cannot
/// form one; `Some("")` is not used: callers treat None as unserializable).
pub(super) fn shorthand(name: &str, get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let list = longhands(name)?;
    let vals: Vec<String> = list.iter().map(|l| get(l)).collect::<Option<_>>()?;
    if vals.iter().any(|v| css_wide(v)) {
        return vals.iter().all(|v| *v == vals[0]).then(|| vals[0].clone());
    }
    let lists: Vec<Vec<Vec<String>>> = vals.iter().map(|v| items(v)).collect();
    let n = lists[0].len();
    // (`animation-timeline` and the ranges of the `animation` shorthand
    // are single initial values whatever the number of animations.)
    let coordinated = if name == "animation" { 8 } else { lists.len() };
    if lists[..coordinated].iter().any(|l| l.len() != n) {
        return None;
    }
    let mut out = Vec::new();
    match name {
        "animation" => {
            if vals[8] != "auto" || vals[9] != "normal" || vals[10] != "normal" {
                return None;
            }
            for i in 0..n {
                let g = |k: usize| lists[k][i].join(" ");
                let (duration, timing, delay, count, direction, fill, state, nm) = (g(0), g(1), g(2), g(3), g(4), g(5), g(6), g(7));
                let mut parts = Vec::new();
                if duration != "auto" || delay != "0s" {
                    parts.push(duration);
                }
                if timing != "ease" {
                    parts.push(timing);
                }
                if delay != "0s" {
                    parts.push(delay);
                }
                if count != "1" {
                    parts.push(count);
                }
                if direction != "normal" {
                    parts.push(direction);
                }
                if fill != "none" {
                    parts.push(fill);
                }
                if state != "running" {
                    parts.push(state);
                }
                if nm != "none" || parts.is_empty() {
                    // A name that reads as a keyword of a part left out
                    // needs that part written.
                    let slot = rabbithole_style::props::misc::animation_keyword_slot(&rabbithole_css::Tokenizer::tokenize(&nm)).filter(|_| nm != "none");
                    let defaults = [(1, "ease"), (3, "1"), (4, "normal"), (5, "none"), (6, "running")];
                    if let Some((_, default)) = defaults.into_iter().find(|&(i, default)| Some(i) == slot && g(i) == default) {
                        parts.push(default.to_string());
                    }
                    parts.push(nm);
                }
                out.push(parts.join(" "));
            }
        }
        "animation-range" => {
            for i in 0..n {
                out.push(range_shorthand(&lists[0][i].join(" "), &lists[1][i].join(" ")));
            }
        }
        "scroll-timeline" | "view-timeline" => {
            for i in 0..n {
                let mut s = lists[0][i].join(" ");
                if lists[1][i].join(" ") != "block" {
                    s = format!("{s} {}", lists[1][i].join(" "));
                }
                if name == "view-timeline" {
                    let inset = lists[2][i].join(" ");
                    if inset != "auto" {
                        s = format!("{s} {inset}");
                    }
                }
                out.push(s);
            }
        }
        _ => return None,
    }
    Some(out.join(", "))
}
