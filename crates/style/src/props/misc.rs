//! Interaction, animation, table and sizing properties, plus accepted
//! no-ops for properties that have no effect on this renderer.

use super::ApplyCtx;
use crate::computed::*;
use crate::values;
use rabbithole_css::Token;

const TIMING_KW: &[&str] = &["ease", "linear", "ease-in", "ease-out", "ease-in-out", "step-start", "step-end"];

pub fn timing_name(c: &[Token]) -> Option<String> {
    timing_text(c, true)
}

/// `<easing-function>` list of `animation-timing-function` and
/// `transition-timing-function` as the CSSOM serializes a specified value;
/// None when invalid.
pub fn timing_list_specified(tokens: &[Token]) -> Option<String> {
    let comps = values::components(tokens);
    let mut out = Vec::new();
    for item in values::split_commas(&comps) {
        let [c] = item.as_slice() else { return None };
        out.push(timing_text(c, false)?);
    }
    (!out.is_empty()).then(|| out.join(", "))
}

/// Whether `c` is a valid `<easing-function>` (the specified-value grammar).
pub fn is_timing_function(c: &[Token]) -> bool {
    timing_text(c, false).is_some_and(|t| !t.contains("NaN"))
}

/// A number in its shortest exact form (a bezier point must round-trip).
fn fmt_easing(x: f64) -> String {
    if x == 0.0 { "0".into() } else { x.to_string() }
}

/// A numeric component as written: a literal number, or a simplified
/// calculation.
fn easing_component_text(c: &[Token], value: f64) -> String {
    match c {
        [Token::Function(_), ..] => crate::color_calc::parse_tree(c).map(|n| n.simplify().to_css()).unwrap_or_else(|| fmt_easing(value)),
        _ => fmt_easing(value),
    }
}

/// A percentage position, to six decimals.
fn fmt_position(x: f64) -> String {
    let s = format!("{x:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" || s.is_empty() { "0".into() } else { s.to_string() }
}

pub(super) fn step_position(c: &[Token]) -> Option<String> {
    values::ident(c).filter(|k| matches!(k.as_str(), "start" | "end" | "jump-start" | "jump-end" | "jump-both" | "jump-none"))
}

/// A `<percentage>` component: a percentage token or a calculation of
/// percentages only.
fn easing_percentage(c: &[Token]) -> Option<f64> {
    match c {
        [Token::Percentage(p)] => Some(f64::from(*p)),
        [Token::Function(_), ..] => {
            let node = crate::color_calc::parse_tree(c)?;
            if node.ty() != Some(crate::color_calc::Ty::PERCENT) {
                return None;
            }
            node.eval(&|_| None, &values::calc_relative_px)
        }
        _ => None,
    }
}

/// An easing function in its canonical text: the computed form (every
/// `linear()` stop positioned) or the specified one.
fn timing_text(c: &[Token], computed: bool) -> Option<String> {
    if let Some(kw) = values::ident(c) {
        return Some(match kw.as_str() {
            "step-start" => "steps(1, start)".into(),
            "step-end" => "steps(1)".into(),
            k if TIMING_KW.contains(&k) => kw,
            _ => return None,
        });
    }
    let name = super::fn_name(c)?;
    let args = super::fn_args(c);
    match name.as_str() {
        "cubic-bezier" => {
            let [a, b, c2, d] = args.as_slice() else { return None };
            let one = |x: &Vec<&[Token]>| match x.as_slice() { [c] => values::number_f64(c), _ => None };
            let (x1, y1, x2, y2) = (one(a)?, one(b)?, one(c2)?, one(d)?);
            // (A literal x outside 0..1 is invalid; a calculated one clamps.)
            let literal = |x: &Vec<&[Token]>| matches!(x.as_slice(), [[Token::Number(..)]]);
            if (literal(a) && !(0.0..=1.0).contains(&x1)) || (literal(c2) && !(0.0..=1.0).contains(&x2)) {
                return None;
            }
            let (x1, x2) = (x1.clamp(0.0, 1.0), x2.clamp(0.0, 1.0));
            if !computed {
                let t = |x: &Vec<&[Token]>, v: f64| easing_component_text(x[0], v);
                return Some(format!("cubic-bezier({}, {}, {}, {})", t(a, x1), t(b, y1), t(c2, x2), t(d, y2)));
            }
            Some(format!("cubic-bezier({}, {}, {}, {})", fmt_easing(x1), fmt_easing(y1), fmt_easing(x2), fmt_easing(y2)))
        }
        "steps" => {
            let (count, pos) = match args.as_slice() {
                [n] => (n, None),
                [n, p] => (n, Some(p)),
                _ => return None,
            };
            let [n] = count.as_slice() else { return None };
            let pos = match pos {
                None => "end".to_string(),
                Some(p) => match p.as_slice() {
                    [p] => step_position(p)?,
                    _ => return None,
                },
            };
            let min = if pos == "jump-none" { 2.0 } else { 1.0 };
            let steps = values::integer_at_least(n, min)? as i64;
            let steps = if computed { steps.to_string() } else { match n { [Token::Function(_), ..] => easing_component_text(n, steps as f64), _ => steps.to_string() } };
            Some(if pos == "end" || pos == "jump-end" { format!("steps({steps})") } else { format!("steps({steps}, {pos})") })
        }
        "linear" => {
            if args.len() < 2 {
                return None;
            }
            // (output, positions as written)
            let mut stops: Vec<(f64, Vec<f64>)> = Vec::new();
            let mut text = Vec::new();
            for arg in &args {
                let n = arg.iter().filter(|c| values::number_f64(c).is_some() && !matches!(c, [Token::Percentage(_)])).count();
                let nums_percent = |c: &[Token]| easing_percentage(c).is_some();
                let (output, percents): (&[Token], Vec<&[Token]>) = match arg.as_slice() {
                    [o, rest @ ..] if n == 1 && values::number_f64(o).is_some() && rest.len() <= 2 && rest.iter().all(|c| nums_percent(c)) => (*o, rest.to_vec()),
                    [rest @ .., o] if n == 1 && values::number_f64(o).is_some() && !rest.is_empty() && rest.len() <= 2 && rest.iter().all(|c| nums_percent(c)) => (*o, rest.to_vec()),
                    _ => return None,
                };
                let out = values::number_f64(output)?;
                let positions: Vec<f64> = percents.iter().map(|c| easing_percentage(c)).collect::<Option<_>>()?;
                if !computed {
                    let mut item = easing_component_text(output, out);
                    for c in &percents {
                        item.push(' ');
                        item.push_str(&match c {
                            [Token::Percentage(p)] => format!("{}%", fmt_position(f64::from(*p))),
                            _ => crate::color_calc::parse_tree(c)?.simplify().to_css(),
                        });
                    }
                    text.push(item);
                }
                stops.push((out, positions));
            }
            if !computed {
                return Some(format!("linear({})", text.join(", ")));
            }
            // Expand the double-position stops, then place the stops
            // without a position: the first at 0%, the last at 100%,
            // positions never going back, the rest evenly between the
            // neighbours that have one.
            let mut flat: Vec<(f64, Option<f64>)> = Vec::new();
            for (out, positions) in stops {
                if positions.is_empty() { flat.push((out, None)); }
                for p in positions { flat.push((out, Some(p))); }
            }
            let last = flat.len() - 1;
            if flat[0].1.is_none() { flat[0].1 = Some(0.0); }
            if flat[last].1.is_none() { flat[last].1 = Some(100.0_f64.max(flat[..last].iter().filter_map(|s| s.1).fold(f64::NEG_INFINITY, f64::max))); }
            let mut max = f64::NEG_INFINITY;
            for stop in flat.iter_mut() {
                if let Some(p) = stop.1 {
                    max = max.max(p);
                    stop.1 = Some(max);
                }
            }
            let mut i = 0;
            while i < flat.len() {
                if flat[i].1.is_some() { i += 1; continue; }
                let start = i - 1;
                let mut end = i;
                while flat[end].1.is_none() { end += 1; }
                let (from, to) = (flat[start].1?, flat[end].1?);
                let n = (end - start) as f64;
                for k in start + 1..end {
                    flat[k].1 = Some(from + (to - from) * (k - start) as f64 / n);
                }
                i = end + 1;
            }
            let parts: Vec<String> = flat.iter().map(|(o, p)| format!("{} {}%", fmt_easing(*o), fmt_position(p.unwrap_or(0.0)))).collect();
            Some(format!("linear({})", parts.join(", ")))
        }
        _ => None,
    }
}

fn parse_transitions(comps: &[&[Token]]) -> Vec<Transition> {
    let mut out = Vec::new();
    for item in values::split_commas(comps) {
        let mut t = Transition { allow_discrete: false, property: "all".into(), duration: 0.0, delay: 0.0, timing: "ease".into() };
        let mut times = 0;
        for c in item {
            if let Some(s) = super::seconds(c) {
                if times == 0 {
                    t.duration = s;
                } else {
                    t.delay = s;
                }
                times += 1;
            } else if let Some(tn) = timing_name(c) {
                t.timing = tn;
            } else if let Some(kw) = values::ident(c) {
                match kw.as_str() {
                    "normal" => t.allow_discrete = false,
                    "allow-discrete" => t.allow_discrete = true,
                    // (Property names keep their case; `all` / `none` are keywords.)
                    "all" | "none" => t.property = kw,
                    _ => t.property = match c {
                        [Token::Ident(s)] => s.clone(),
                        _ => kw,
                    },
                }
            }
        }
        out.push(t);
    }
    out
}

/// The longhand of the `animation` shorthand a keyword belongs to, by its
/// place in the serialization: 1 easing, 3 count, 4 direction, 5 fill mode,
/// 6 play state.
pub fn animation_keyword_slot(c: &[Token]) -> Option<usize> {
    if matches!(c, [Token::Ident(_)]) && timing_name(c).is_some() {
        return Some(1);
    }
    Some(match values::ident(c)?.as_str() {
        "infinite" => 3,
        "normal" | "reverse" | "alternate" | "alternate-reverse" => 4,
        "none" | "forwards" | "backwards" | "both" => 5,
        "running" | "paused" => 6,
        _ => return None,
    })
}

/// A keyframes name given as a string. `"none"` is not the keyword: it is
/// kept with a leading quote, which the computed value writes as a string.
fn string_name(s: &str) -> String {
    if s.eq_ignore_ascii_case("none") { format!("\"{s}") } else { s.to_string() }
}

/// The name of the `@keyframes` rule an [`Animation::name`] stands for (see
/// [`string_name`]).
pub fn plain_keyframes_name(name: &str) -> &str {
    name.strip_prefix('"').filter(|n| n.eq_ignore_ascii_case("none")).unwrap_or(name)
}

fn parse_animations(comps: &[&[Token]]) -> Vec<Animation> {
    if comps.len() == 1 && values::is_ident(comps[0], "none") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for item in values::split_commas(comps) {
        let mut a = Animation {
            name: String::new(),
            name_scope: None,
            duration: 0.0,
            duration_auto: false,
            delay: 0.0,
            timing: "ease".into(),
            iterations: Some(1.0),
            direction: "normal".into(),
            fill_mode: "none".into(),
            paused: false,
            timeline: Default::default(),
            range_start: Default::default(),
            range_end: Default::default(),
        };
        let mut times = 0;
        // A keyword whose longhand is already given is the keyframes name.
        let mut used = [false; 8];
        for c in item {
            let slot = animation_keyword_slot(c);
            if let Some(slot) = slot {
                if std::mem::replace(&mut used[slot], true) {
                    if let [Token::Ident(s)] = c {
                        a.name = s.clone();
                    }
                    continue;
                }
            }
            if let Some(s) = super::seconds(c) {
                if times == 0 {
                    a.duration_auto = false;
                    a.duration = s;
                } else {
                    a.delay = s;
                }
                times += 1;
            } else if let Some(n) = values::number(c) {
                a.iterations = Some(n);
            } else if let Some(tn) = timing_name(c) {
                a.timing = tn;
            } else if values::is_ident(c, "auto") {
                // `auto` duration.
                times += 1;
            } else if let Some(kw) = values::ident(c) {
                match kw.as_str() {
                    "infinite" => a.iterations = None,
                    "normal" | "reverse" | "alternate" | "alternate-reverse" => a.direction = kw,
                    "none" | "forwards" | "backwards" | "both" => a.fill_mode = kw,
                    "running" | "paused" => a.paused = kw == "paused",
                    // Keyframes names are case-sensitive.
                    _ => {
                        a.name = match c {
                            [Token::Ident(s)] => s.clone(),
                            _ => kw,
                        }
                    }
                }
            } else if let [Token::String(s)] = c {
                a.name = string_name(s);
            }
        }
        // (An entry without a name still counts: the lists of the other
        // longhands and the serialization keep it.)
        if a.name.is_empty() {
            a.name = "none".into();
        }
        out.push(a);
    }
    out
}

/// Set a field on every transition entry from a comma-separated list,
/// creating entries as needed.
fn each_transition<T: Clone>(style: &mut ComputedStyle, vals: Vec<T>, f: impl Fn(&mut Transition, T)) {
    if vals.is_empty() {
        return;
    }
    // A new entry repeats the lists already applied (CSS Transitions §2).
    let old = style.transitions.len();
    for i in old..vals.len() {
        let mut entry = match old {
            0 => Transition { allow_discrete: false, property: "all".into(), duration: 0.0, delay: 0.0, timing: "ease".into() },
            _ => style.transitions[i % old].clone(),
        };
        if i > 0 {
            // (`transition-property` sets how many there are.)
            entry.property.clear();
        }
        style.transitions.push(entry);
    }
    let n = style.transitions.len();
    for i in 0..n {
        f(&mut style.transitions[i], vals[i % vals.len()].clone());
    }
}

/// `transition-property` sets the number of transitions: what the other lists
/// have beyond it is kept, for their computed values, without a property.
fn set_transition_properties(style: &mut ComputedStyle, names: Vec<String>) {
    let count = names.len();
    each_transition(style, names, |t, p| t.property = p);
    style.transitions.iter_mut().skip(count).for_each(|t| t.property.clear());
}

fn each_animation<T: Clone>(style: &mut ComputedStyle, vals: Vec<T>, f: impl Fn(&mut Animation, T)) {
    if vals.is_empty() {
        return;
    }
    // A new entry repeats the lists already applied, whichever longhand
    // was declared first (CSS Animations §4.2); it has no name yet.
    let old = style.animations.len();
    for i in old..vals.len() {
        let mut entry = match old {
            0 => Animation { name: String::new(), name_scope: None, duration: 0.0, duration_auto: false, delay: 0.0, timing: "ease".into(), iterations: Some(1.0), direction: "normal".into(), fill_mode: "none".into(), paused: false, timeline: Default::default(), range_start: Default::default(), range_end: Default::default() },
            _ => style.animations[i % old].clone(),
        };
        entry.name.clear();
        entry.name_scope = None;
        style.animations.push(entry);
    }
    let n = style.animations.len();
    for i in 0..n {
        f(&mut style.animations[i], vals[i % vals.len()].clone());
    }
}

fn duration(c: &[Token]) -> Option<f32> {
    let seconds = super::seconds(c)?;
    match c {
        [Token::Function(_), ..] => Some(seconds.max(0.0)),
        [Token::Dimension(..)] if seconds >= 0.0 => Some(seconds),
        _ => None,
    }
}

fn single_list<'a, T>(comps: &[&'a [Token]], f: impl Fn(&'a [Token]) -> Option<T>) -> Option<Vec<T>> {
    values::split_commas(comps).iter().map(|l| if l.len() == 1 { f(l[0]) } else { None }).collect()
}

pub(crate) fn apply_animation_names(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, scope: Option<rabbithole_dom::NodeId>) {
    if matches!(name, "animation" | "-webkit-animation") {
        super::timeline::reset_animation(style);
        style.animations = parse_animations(comps);
        for animation in &mut style.animations {
            animation.name_scope = scope;
        }
    } else if let Some(names) = single_list(comps, |tokens| match tokens {
        [Token::Ident(name)] => Some(name.clone()),
        [Token::String(name)] => Some(string_name(name)),
        _ => None,
    }) {
        if comps.len() == 1 && values::is_ident(comps[0], "none") {
            style.animations.clear();
        } else {
            // (The names set the number of animations, as `transition-property`
            // does that of transitions.)
            let count = names.len();
            each_animation(style, names, |animation, name| {
                animation.name = name;
                animation.name_scope = scope;
            });
            style.animations.iter_mut().skip(count).for_each(|animation| animation.name.clear());
        }
    }
}

rabbithole_tls::thread_local! {
    static CONTENT_AUTO_SEEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether some element was styled `content-visibility: auto` since the
/// last call (the engine then tracks relevancy after layout).
pub fn take_content_auto_seen() -> bool {
    CONTENT_AUTO_SEEN.with(|c| c.replace(false))
}

/// The containment of a `content-visibility: auto` element (CSS Contain 2
/// §4): layout, style and paint, plus size while it skips its contents.
/// `cv_contain` records the bits `contain` itself does not have.
pub(crate) fn apply_content_auto(style: &mut ComputedStyle, skipped: bool) {
    let mut add = 0u8;
    for (bit, flag) in [(1, &mut style.contain_paint), (2, &mut style.contain_layout), (8, &mut style.contain_style)] {
        if !*flag {
            *flag = true;
            add |= bit;
        }
    }
    if skipped {
        style.content_visibility_hidden = true;
        if !style.contain_size {
            style.contain_size = true;
            add |= 4;
        }
    }
    style.cv_contain |= add;
}

rabbithole_tls::thread_local! {
    static CONTAINERS_SEEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn note_container(inline: bool) {
    if inline {
        CONTAINERS_SEEN.with(|c| c.set(true));
    }
}

/// Whether some element was styled as a query container since the last
/// call (the engine then measures containers after layout).
pub fn take_containers_seen() -> bool {
    CONTAINERS_SEEN.with(|c| c.replace(false))
}

/// `container-type`: `normal | [ [ size | inline-size ] || scroll-state ]`
/// as (size container, inline-size query container, scroll-state container).
pub fn container_type(comps: &[&[Token]]) -> Option<(bool, bool, bool)> {
    container_type_anchored(comps).map(|(s, i, c, _)| (s, i, c))
}

/// `container-type` including the `anchored` keyword (it has no layout effect
/// here; only the specified text keeps it).
pub fn container_type_anchored(comps: &[&[Token]]) -> Option<(bool, bool, bool, bool)> {
    let (mut size, mut inline, mut scroll, mut anchored) = (false, false, false, false);
    let mut seen_axis = false;
    for (i, c) in comps.iter().enumerate() {
        if values::is_ident(c, "normal") {
            return (comps.len() == 1).then_some((false, false, false, false));
        } else if values::is_ident(c, "size") || values::is_ident(c, "inline-size") {
            if seen_axis {
                return None;
            }
            seen_axis = true;
            size = values::is_ident(c, "size");
            inline = true;
        } else if values::is_ident(c, "scroll-state") {
            if scroll {
                return None;
            }
            scroll = true;
        } else if values::is_ident(c, "anchored") {
            if anchored {
                return None;
            }
            anchored = true;
        } else {
            return None;
        }
        if i >= 3 {
            return None;
        }
    }
    (!comps.is_empty()).then_some((size, inline, scroll, anchored))
}

/// The canonical text of a `container-type` value.
pub fn container_type_css(size: bool, inline: bool, scroll: bool) -> String {
    container_type_anchored_css(size, inline, scroll, false)
}

/// As `container_type_css`, with the specified `anchored` keyword.
pub fn container_type_anchored_css(size: bool, inline: bool, scroll: bool, anchored: bool) -> String {
    let mut parts = Vec::new();
    if size {
        parts.push("size");
    } else if inline {
        parts.push("inline-size");
    }
    if scroll {
        parts.push("scroll-state");
    }
    if anchored {
        parts.push("anchored");
    }
    if parts.is_empty() { "normal".into() } else { parts.join(" ") }
}

/// `container-name`: `none` or identifiers.
fn container_names(comps: &[&[Token]]) -> Option<Option<std::rc::Rc<Vec<String>>>> {
    if let [c] = comps {
        if values::is_ident(c, "none") {
            return Some(None);
        }
    }
    let mut names = Vec::new();
    for c in comps {
        let n = values::ident(c)?;
        if matches!(n.as_str(), "none" | "and" | "or" | "not" | "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "default") {
            return None;
        }
        match c {
            [Token::Ident(raw)] => names.push(raw.clone()),
            _ => return None,
        }
    }
    (!names.is_empty()).then(|| Some(std::rc::Rc::new(names)))
}

/// The canonical text of a `container-name` value.
pub fn container_names_css(names: Option<&Vec<String>>) -> String {
    match names {
        Some(n) if !n.is_empty() => n.iter().map(|n| crate::props::grid_css::ident_css(n)).collect::<Vec<_>>().join(" "),
        _ => "none".into(),
    }
}

/// The canonical specified text of `container-name`, `container-type` or
/// the `container` shorthand; `None` when the value is invalid.
pub fn container_specified(name: &str, tokens: &[Token]) -> Option<String> {
    let comps = values::components(tokens);
    match name {
        "container-type" => container_type_anchored(&comps).map(|(s, i, c, a)| container_type_anchored_css(s, i, c, a)),
        "container-name" => container_names(&comps).map(|n| container_names_css(n.as_deref())),
        "container" => {
            let slash = comps.iter().position(|c| matches!(c, [Token::Delim('/')]));
            let (names, ty) = match slash {
                Some(i) => (&comps[..i], Some(&comps[i + 1..])),
                None => (&comps[..], None),
            };
            let names = container_names(names)?;
            let mut out = container_names_css(names.as_deref());
            if let Some(ty) = ty {
                let (s, i, c, a) = container_type_anchored(ty)?;
                if s || i || c || a {
                    out.push_str(" / ");
                    out.push_str(&container_type_anchored_css(s, i, c, a));
                }
            }
            Some(out)
        }
        _ => None,
    }
}

pub fn apply(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, ctx: &ApplyCtx) -> bool {
    let name = match name {
        "-webkit-user-select" | "-moz-user-select" | "-ms-user-select" => "user-select",
        "-webkit-appearance" | "-moz-appearance" => "appearance",
        "-webkit-transition" | "-moz-transition" | "-o-transition" => "transition",
        "-webkit-transition-property" => "transition-property",
        "-webkit-transition-duration" => "transition-duration",
        "-webkit-transition-timing-function" => "transition-timing-function",
        "-webkit-transition-delay" => "transition-delay",
        "-webkit-animation" | "-moz-animation" => "animation",
        "-webkit-animation-name" => "animation-name",
        "-webkit-animation-duration" => "animation-duration",
        "-webkit-animation-timing-function" => "animation-timing-function",
        "-webkit-animation-delay" => "animation-delay",
        "-webkit-animation-iteration-count" => "animation-iteration-count",
        "-webkit-animation-direction" => "animation-direction",
        "-webkit-animation-fill-mode" => "animation-fill-mode",
        "-webkit-animation-play-state" => "animation-play-state",
        "-webkit-overflow-scrolling" => "overscroll-behavior",
        n => n,
    };
    let c0 = comps[0];
    match name {
        "pointer-events" => {
            if let Some(kw) = values::ident(c0) {
                if let Some(v) = PointerEvents::parse(&kw) {
                    style.pointer_events = v;
                }
            }
        }
        "user-select" => {
            if let Some(kw) = values::ident(c0) {
                style.user_select = match kw.as_str() {
                    "none" => UserSelect::None,
                    "text" => UserSelect::Text,
                    "all" => UserSelect::All,
                    "contain" | "element" => UserSelect::Contain,
                    _ => UserSelect::Auto,
                };
            }
        }
        "resize" => {
            if let Some(kw) = values::ident(c0) {
                style.resize = match kw.as_str() {
                    "both" => Resize::Both,
                    "horizontal" | "inline" => Resize::Horizontal,
                    "vertical" | "block" => Resize::Vertical,
                    _ => Resize::None,
                };
            }
        }
        "contain-intrinsic-size" | "contain-intrinsic-width" | "contain-intrinsic-height" | "contain-intrinsic-inline-size" | "contain-intrinsic-block-size" => {
            // [ auto? [ none | <length> ] ]{1,2}
            let mut vals: Vec<(Option<f32>, bool)> = Vec::new();
            let mut i = 0;
            while i < comps.len() {
                let auto = values::is_ident(comps[i], "auto");
                if auto {
                    i += 1;
                }
                let Some(c) = comps.get(i) else { return true };
                if values::is_ident(c, "none") {
                    vals.push((None, auto));
                } else {
                    match super::px(c, ctx) {
                        Some(v) if v >= 0.0 => vals.push((Some(v), auto)),
                        _ => return true,
                    }
                }
                i += 1;
            }
            match (name, vals.as_slice()) {
                ("contain-intrinsic-size", [v]) => {
                    (style.contain_intrinsic_width, style.contain_intrinsic_width_auto) = *v;
                    (style.contain_intrinsic_height, style.contain_intrinsic_height_auto) = *v;
                }
                ("contain-intrinsic-size", [w, h]) => {
                    (style.contain_intrinsic_width, style.contain_intrinsic_width_auto) = *w;
                    (style.contain_intrinsic_height, style.contain_intrinsic_height_auto) = *h;
                }
                ("contain-intrinsic-width" | "contain-intrinsic-inline-size", [v]) => (style.contain_intrinsic_width, style.contain_intrinsic_width_auto) = *v,
                ("contain-intrinsic-height" | "contain-intrinsic-block-size", [v]) => (style.contain_intrinsic_height, style.contain_intrinsic_height_auto) = *v,
                _ => {}
            }
        }
        "overscroll-behavior" | "overscroll-behavior-x" | "overscroll-behavior-y" | "overscroll-behavior-inline" | "overscroll-behavior-block" => {
            let kw = |c: &[Token]| match values::ident(c).as_deref() {
                Some("auto") => Some(Overscroll::Auto),
                Some("contain") => Some(Overscroll::Contain),
                Some("none") => Some(Overscroll::None),
                _ => None,
            };
            match name {
                "overscroll-behavior" => {
                    if comps.len() <= 2 {
                        if let (Some(x), Some(y)) = (kw(c0), kw(comps.get(1).copied().unwrap_or(c0))) {
                            style.overscroll_x = x;
                            style.overscroll_y = y;
                        }
                    }
                }
                "overscroll-behavior-x" | "overscroll-behavior-inline" => {
                    if let Some(v) = kw(c0) {
                        style.overscroll_x = v;
                    }
                }
                _ => {
                    if let Some(v) = kw(c0) {
                        style.overscroll_y = v;
                    }
                }
            }
        }
        "scroll-behavior" => {
            if let Some(k) = values::ident(c0).filter(|k| matches!(k.as_str(), "auto" | "smooth")) {
                style.scroll_smooth = k == "smooth";
            }
        }
        "overflow-anchor" => {
            if let Some(kw) = values::ident(c0).filter(|k| matches!(k.as_str(), "auto" | "none")) {
                style.overflow_anchor_none = kw == "none";
            }
        }
        "box-decoration-break" | "-webkit-box-decoration-break" => {
            match values::ident(c0).filter(|_| comps.len() == 1).as_deref() {
                Some("clone") => style.box_decoration_clone = true,
                Some("slice") => style.box_decoration_clone = false,
                _ => {}
            }
        }
        "content-visibility" => {
            if let Some(kw) = values::ident(c0).filter(|k| comps.len() == 1 && matches!(k.as_str(), "visible" | "auto" | "hidden")) {
                style.content_visibility_hidden = kw == "hidden";
                style.content_visibility_auto = kw == "auto";
                if kw == "auto" {
                    CONTENT_AUTO_SEEN.with(|c| c.set(true));
                }
                if kw == "hidden" {
                    style.cv_contain |= (!style.contain_paint as u8) | ((!style.contain_layout as u8) << 1) | ((!style.contain_size as u8) << 2);
                    style.contain_paint = true;
                    style.contain_layout = true;
                    style.contain_size = true;
                } else {
                    // (An earlier `hidden` declaration lost the cascade:
                    // its layout and paint containment go. Its size
                    // containment is kept, as before.)
                    let cv = std::mem::take(&mut style.cv_contain);
                    style.contain_paint &= cv & 1 == 0;
                    style.contain_layout &= cv & 2 == 0;
                }
                if kw != "visible" {
                    style.creates_stacking_context = true;
                }
            }
        }
        "accent-color" => {
            if values::ident(c0).is_some_and(|k| k == "auto") {
                style.accent_color = None;
            } else if comps.len() == 1 {
                match values::parse_color_component(c0) {
                    Some(values::ColorValue::Color(c)) => style.accent_color = Some(c),
                    Some(values::ColorValue::CurrentColor) => style.accent_color = Some(style.color),
                    None => {}
                }
            }
        }
        "color-scheme" => {
            // The preferred scheme if the page lists it, else the one it
            // lists, in whatever order. `normal` is the page's own.
            let kws: Vec<String> = comps.iter().filter_map(|c| values::ident(c)).collect();
            let valid = super::keyword_props::valid("color-scheme", comps, &|_| None) == Some(true);
            if valid {
                super::keyword_props::apply("color-scheme", comps, style, &|_| None);
                let scheme = rabbithole_css::media::color_scheme();
                style.color_scheme_dark = if kws.iter().any(|k| k == "normal") { scheme.page_dark } else { rabbithole_css::media::used_dark(kws.iter().map(String::as_str), scheme.prefers_dark) };
            }
        }
        "appearance" => {
            if let Some(kw) = values::ident(c0).filter(|k| appearance_keyword(k)) {
                style.appearance = if kw == "none" { Appearance::None } else { Appearance::Auto };
            }
        }
        "transition" => style.transitions = parse_transitions(comps),
        "transition-property" => {
            let name = |c: &[Token]| match c {
                [Token::Ident(s)] if s.eq_ignore_ascii_case("all") || s.eq_ignore_ascii_case("none") => Some(s.to_ascii_lowercase()),
                [Token::Ident(s)] => Some(s.clone()),
                _ => None,
            };
            if let Some(v) = single_list(comps, name) {
                // Empty storage means the initial value "all 0s". An explicit
                // none must survive a later change to transition-duration.
                if v.len() > 1 && v.iter().any(|n| n == "none") {
                    // (`none` cannot be listed with other properties.)
                } else {
                    set_transition_properties(style, v);
                }
            }
        }
        "transition-duration" => {
            if let Some(v) = single_list(comps, duration) {
                each_transition(style, v, |t, d| t.duration = d);
            }
        }
        "transition-delay" => {
            if let Some(v) = single_list(comps, super::seconds) {
                each_transition(style, v, |t, d| t.delay = d);
            }
        }
        "transition-timing-function" => {
            if let Some(v) = single_list(comps, timing_name) {
                each_transition(style, v, |t, f| t.timing = f);
            }
        }
        "transition-behavior" => {
            if let Some(v) = single_list(comps, |c| match values::ident(c)?.as_str() {
                "normal" => Some(false),
                "allow-discrete" => Some(true),
                _ => None,
            }) {
                each_transition(style, v, |t, allow| t.allow_discrete = allow);
            }
        }
        "animation" | "animation-name" => apply_animation_names(name, comps, style, None),
        "animation-duration" => {
            // (`auto` is the initial duration; it is 0s for time-based animations.)
            if let Some(v) = single_list(comps, |c| if values::is_ident(c, "auto") { Some((0.0, true)) } else { duration(c).map(|d| (d, false)) }) {
                each_animation(style, v, |a, (d, auto)| (a.duration, a.duration_auto) = (d, auto));
            }
        }
        "animation-delay" => {
            if let Some(v) = single_list(comps, super::seconds) {
                each_animation(style, v, |a, d| a.delay = d);
            }
        }
        "animation-timing-function" => {
            if let Some(v) = single_list(comps, timing_name) {
                each_animation(style, v, |a, f| a.timing = f);
            }
        }
        "animation-iteration-count" => {
            let v = single_list(comps, |c| {
                if values::is_ident(c, "infinite") {
                    Some(None)
                } else if values::negative_literal(c) {
                    None
                } else {
                    // (A calculation is clamped to the range instead.)
                    values::number(c).map(|n| Some(n.max(0.0)))
                }
            });
            if let Some(v) = v {
                each_animation(style, v, |a, n| a.iterations = n);
            }
        }
        "animation-direction" => {
            if let Some(v) = single_list(comps, |c| values::ident(c)) {
                each_animation(style, v, |a, d| a.direction = d);
            }
        }
        "animation-fill-mode" => {
            if let Some(v) = single_list(comps, |c| values::ident(c)) {
                each_animation(style, v, |a, f| a.fill_mode = f);
            }
        }
        "animation-play-state" => {
            if let Some(v) = single_list(comps, |c| values::ident(c).filter(|k| k == "paused" || k == "running")) {
                each_animation(style, v, |a, k| a.paused = k == "paused");
            }
        }
        "animation-composition" => {
            if let Some(list) = single_list(comps, |c| AnimationComposition::parse(&values::ident(c)?)) {
                style.animation_composition = Some(list.into());
            }
        }
        "border-collapse" => match values::ident(c0).as_deref() {
            Some("collapse") => style.border_collapse = true,
            Some("separate") => style.border_collapse = false,
            _ => {}
        },
        "border-spacing" => {
            let spacing = |component: &[Token]| {
                let value = super::px(component, ctx)?;
                // A math expression is range-clamped at computed-value time.
                // A literal negative spacing is invalid.
                (value >= 0.0 || matches!(component.first(), Some(Token::Function(_))))
                    .then_some(value.max(0.0))
            };
            let values = match comps {
                [one] => spacing(one).map(|value| (value, value)),
                [one, two] => spacing(one).zip(spacing(two)),
                _ => None,
            };
            if let Some(values) = values {
                style.border_spacing = values;
            }
        }
        "table-layout" => match values::ident(c0).as_deref() {
            Some("fixed") => style.table_layout_fixed = true,
            Some("auto") => style.table_layout_fixed = false,
            _ => {}
        },
        "caption-side" => match values::ident(c0).as_deref() {
            Some("bottom") | Some("block-end") => style.caption_side_bottom = true,
            Some("top") | Some("block-start") => style.caption_side_bottom = false,
            _ => {}
        },
        "empty-cells" => match values::ident(c0).as_deref() {
            Some("hide") => style.empty_cells_hide = true,
            Some("show") => style.empty_cells_hide = false,
            _ => {}
        },
        "object-fit" => {
            if let [a, b] = comps {
                let pair = [values::ident(a), values::ident(b)];
                let has = |k: &str| pair.iter().any(|w| w.as_deref() == Some(k));
                if has("scale-down") && has("contain") {
                    style.object_fit = ObjectFit::ScaleDown;
                } else if has("scale-down") && has("cover") {
                    style.object_fit = ObjectFit::CoverScaleDown;
                }
                return true;
            }
            if let Some(kw) = values::ident(c0) {
                style.object_fit = match kw.as_str() {
                    "fill" => ObjectFit::Fill,
                    "contain" => ObjectFit::Contain,
                    "cover" => ObjectFit::Cover,
                    "none" => ObjectFit::None,
                    "scale-down" => ObjectFit::ScaleDown,
                    _ => return true,
                };
            }
        }
        "image-rendering" => {
            if let Some(kw) = values::ident(c0) {
                // (The legacy keywords compute to what they stand for.)
                let index = match kw.as_str() {
                    "auto" => 0,
                    "smooth" | "optimizequality" => 1,
                    "high-quality" => 2,
                    "pixelated" => 3,
                    "crisp-edges" | "-webkit-optimize-contrast" | "optimizespeed" | "-moz-crisp-edges" => 4,
                    _ => return true,
                };
                style.image_rendering = index;
                style.image_rendering_pixelated = index >= 3;
            }
        }
        "object-position" => {
            if let Some(p) = super::clip_path::object_position(comps, ctx, style.writing_mode, style.direction) {
                style.object_position = p;
            }
        }
        "aspect-ratio" => {
            if let Some(ratio) = parse_ratio(comps) {
                style.aspect_ratio_auto = ratio.auto;
                style.aspect_ratio_terms = ratio.terms.map(|[n, d]| {
                    let term = |v| values::number(v).unwrap_or(1.0).max(0.0);
                    (term(n), term(d))
                });
            }
        }
        "inset-inline" | "inset-block" => {
            let vals: Vec<Length> = comps.iter().filter_map(|c| values::parse_length(c).map(|l| l.resolve(ctx))).collect();
            let (a, b) = match vals.len() {
                1 => (vals[0], vals[0]),
                2 => (vals[0], vals[1]),
                _ => return true,
            };
            if name == "inset-inline" {
                style.inset.left = a;
                style.inset.right = b;
            } else {
                style.inset.top = a;
                style.inset.bottom = b;
            }
        }
        // (`zoom` is computed with the font size, ahead of every length.)
        "zoom" => {}
        // Only the size containment of size containers matters to layout.
        "container-type" => {
            if let Some((size, inline, scroll, anchored)) = container_type_anchored(comps) {
                style.container_size = size;
                style.container_inline = inline;
                style.container_scroll_state = scroll;
                style.container_anchored = anchored;
                note_container(inline || scroll || anchored);
            }
        }
        "margin-trim" => {
            // `none | block | [block-start || block-end]` (the inline sides
            // are not accepted, as in Chrome).
            let kws: Option<Vec<String>> = comps.iter().map(|c| values::ident(c)).collect();
            let Some(kws) = kws else { return true };
            let bits = match kws.as_slice() {
                [k] if k == "none" => Some(0),
                [k] if k == "block" => Some(MARGIN_TRIM_BLOCK_START | MARGIN_TRIM_BLOCK_END),
                _ => kws.iter().try_fold(0u8, |acc, k| {
                    let bit = match k.as_str() {
                        "block-start" => MARGIN_TRIM_BLOCK_START,
                        "block-end" => MARGIN_TRIM_BLOCK_END,
                        _ => return None,
                    };
                    (acc & bit == 0).then_some(acc | bit)
                }),
            };
            if let Some(b) = bits {
                style.margin_trim = b;
            }
        }
        "container-name" => {
            if let Some(names) = container_names(comps) {
                style.container_names = names;
            }
        }
        "container" => {
            // `<container-name> [ / <container-type> ]?`
            let slash = comps.iter().position(|c| matches!(c, [Token::Delim('/')]));
            let (names, ty) = match slash {
                Some(i) => (&comps[..i], Some(&comps[i + 1..])),
                None => (comps, None),
            };
            let (Some(names), Some((size, inline, scroll, anchored))) = (container_names(names), ty.map_or(Some((false, false, false, false)), container_type_anchored)) else { return true };
            style.container_names = names;
            style.container_size = size;
            style.container_inline = inline;
            style.container_scroll_state = scroll;
            style.container_anchored = anchored;
            note_container(inline || scroll || anchored);
        }
        "caret-color" => match comps {
            [c] if values::is_ident(c, "auto") => {
                if style.rare.is_some() {
                    style.rare_mut().caret_color = None;
                }
            }
            [c] => match values::parse_color_component(c) {
                Some(values::ColorValue::Color(col)) => style.rare_mut().caret_color = Some(col),
                Some(values::ColorValue::CurrentColor) => style.rare_mut().caret_color = Some(style.color),
                None => {}
            },
            _ => {}
        },
        "interpolate-size" => {
            if let [c] = comps {
                match values::ident(c).as_deref() {
                    Some("allow-keywords") => style.interpolate_size_keywords = true,
                    Some("numeric-only") => style.interpolate_size_keywords = false,
                    _ => {}
                }
            }
        }
        "column-gap-x"
        | "image-orientation" | "speak" | "size" | "marks" | "quotes-x" | "all-x"
        | "anchor-name" | "position-anchor"
        | "-webkit-box-sizing" | "-moz-box-sizing" | "-webkit-user-drag" | "-webkit-user-modify" | "-webkit-locale"
        | "-webkit-margin-before" | "-webkit-margin-after" | "-webkit-margin-start" | "-webkit-margin-end"
        | "-webkit-padding-start" | "-webkit-padding-end" | "-webkit-border-image" | "border-image" | "border-image-source"
        | "border-image-slice" | "border-image-width" | "border-image-outset" | "border-image-repeat" | "cursor-x"
        | "nav-index" | "behavior" | "filter-x" | "-ms-filter"
        | "-ms-interpolation-mode" | "-ms-overflow-style" | "-ms-high-contrast-adjust" | "-moz-force-broken-image-icon" => {}
        _ => return false,
    }
    true
}

/// The rarely used properties of this module (kept out of [`apply`]:
/// reached only after every other handler declined).
pub fn apply_rare(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, ctx: &ApplyCtx) -> bool {
    match name {
        "scroll-margin" | "scroll-margin-top" | "scroll-margin-right" | "scroll-margin-bottom" | "scroll-margin-left"
        | "scroll-padding" | "scroll-padding-top" | "scroll-padding-right" | "scroll-padding-bottom" | "scroll-padding-left" => {
            apply_scroll_edges(name, comps, style, ctx);
        }
        "font-palette" => {
            if let Some(v) = font_palette(comps) {
                if v.is_some() || style.rare.as_ref().is_some_and(|r| r.font_palette().is_some()) {
                    style.rare_mut().set_more(|m| m.font_palette = v.map(std::rc::Rc::from));
                }
            }
        }
        "hyphenate-limit-chars" => {
            if let Some(v) = hyphenate_limit_chars(comps) {
                if v != [HYPHENATE_AUTO; 3] || style.rare.is_some() {
                    style.rare_mut().set_more(|m| m.hyphenate_limit_chars = v);
                }
            }
        }
        "hyphenate-limit-lines" => {
            if let Some(v) = hyphenate_limit_lines(comps) {
                if v.is_some() || style.rare.is_some() {
                    style.rare_mut().set_more(|m| m.hyphenate_limit_lines = v);
                }
            }
        }
        "shape-image-threshold" => {
            if let Some(v) = shape_image_threshold(comps) {
                let v = v.clamp(0.0, 1.0);
                if v != 0.0 || style.rare.as_ref().is_some_and(|r| r.own.is_some()) {
                    style.rare_mut().set_own(|o| o.shape_image_threshold = v);
                }
            }
        }
        _ => return false,
    }
    true
}

/// A valid `appearance` keyword (CSS UI 4 §7.1: `none | auto | base |
/// base-select | <compat-auto> | <compat-special>`).
pub fn appearance_keyword(kw: &str) -> bool {
    matches!(kw, "none" | "auto" | "base" | "base-select" | "textfield" | "menulist-button" | "button" | "checkbox" | "listbox" | "menulist"
        | "meter" | "progress-bar" | "radio" | "searchfield" | "textarea")
}

/// One `scroll-padding` value (`auto` = `Length::Auto`) or `scroll-margin`
/// value (px); None when invalid.
pub fn scroll_edge(padding: bool, c: &[Token], ctx: &ApplyCtx) -> Option<Length> {
    if padding {
        if values::is_ident(c, "auto") {
            return Some(Length::Auto);
        }
        if values::negative_literal(c) {
            return None;
        }
        return match super::len_no_auto(c, ctx)? {
            Length::Px(v) => Some(Length::Px(v.max(0.0))),
            Length::Percent(p) => Some(Length::Percent(p.max(0.0))),
            l @ (Length::Calc(..) | Length::Math(_)) => Some(l),
            _ => None,
        };
    }
    if matches!(c, [Token::Percentage(_)]) {
        return None;
    }
    super::px_signed(c, ctx).map(Length::Px)
}

/// `scroll-padding*` / `scroll-margin*` (physical sides; the cascade maps
/// the flow-relative ones).
fn apply_scroll_edges(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, ctx: &ApplyCtx) {
    let padding = name.starts_with("scroll-padding");
    let side = match name.rsplit('-').next() {
        Some("top") => Some(0),
        Some("right") => Some(1),
        Some("bottom") => Some(2),
        Some("left") => Some(3),
        _ => None,
    };
    let values: Option<Vec<Length>> = comps.iter().map(|c| scroll_edge(padding, c, ctx)).collect();
    let Some(values) = values else { return };
    let sides: [Length; 4] = match (side, values.as_slice()) {
        (Some(_), [v]) => [*v; 4],
        (None, [a]) => [*a; 4],
        (None, [a, b]) => [*a, *b, *a, *b],
        (None, [a, b, c]) => [*a, *b, *c, *b],
        (None, [a, b, c, d]) => [*a, *b, *c, *d],
        _ => return,
    };
    let current = style.rare.as_ref().and_then(|r| r.scroll()).cloned().unwrap_or_default();
    let mut edges = current;
    for i in 0..4 {
        if side.is_some_and(|s| s != i) {
            continue;
        }
        if padding {
            edges.padding[i] = sides[i];
        } else {
            edges.margin[i] = sides[i].resolve_or_zero(0.0);
        }
    }
    style.scroll_margin_top = edges.margin[0];
    if edges == ScrollEdges::default() {
        if style.rare.as_ref().is_some_and(|r| r.scroll().is_some()) {
            style.rare_mut().set_own(|o| o.scroll = None);
        }
    } else {
        style.rare_mut().set_own(|o| o.scroll = Some(Box::new(edges)));
    }
}

/// `font-palette`: `normal` (`Some(None)`), `light`, `dark` or a
/// `<dashed-ident>`.
pub fn font_palette(comps: &[&[Token]]) -> Option<Option<String>> {
    if let [c @ [Token::Function(f), ..]] = comps {
        if f.eq_ignore_ascii_case("palette-mix") {
            let mix = super::palette_mix::PaletteMix::parse(c)?;
            return Some(Some(mix.serialize(true, &|t| calc_text(t))));
        }
    }
    let [[Token::Ident(k)]] = comps else { return None };
    let l = k.to_ascii_lowercase();
    match l.as_str() {
        "normal" => Some(None),
        "light" | "dark" => Some(Some(l)),
        _ if k.starts_with("--") => Some(Some(k.clone())),
        _ => None,
    }
}

/// `hyphenate-limit-chars`: `[auto | <integer>]{1,3}` (a missing second
/// value is `auto`, a missing third one the second).
pub fn hyphenate_limit_chars(comps: &[&[Token]]) -> Option<[i32; 3]> {
    if comps.is_empty() || comps.len() > 3 {
        return None;
    }
    let one = |c: &[Token]| -> Option<i32> {
        if values::is_ident(c, "auto") {
            return Some(HYPHENATE_AUTO);
        }
        values::integer(c).map(|n| n as i32)
    };
    let v: Vec<i32> = comps.iter().map(|c| one(c)).collect::<Option<_>>()?;
    Some(match v.as_slice() {
        [a] => [*a, HYPHENATE_AUTO, HYPHENATE_AUTO],
        [a, b] => [*a, *b, *b],
        [a, b, c] => [*a, *b, *c],
        _ => return None,
    })
}

/// `hyphenate-limit-lines`: `no-limit` (`Some(None)`) or a non-negative
/// integer.
pub fn hyphenate_limit_lines(comps: &[&[Token]]) -> Option<Option<u32>> {
    let [c] = comps else { return None };
    if values::is_ident(c, "no-limit") {
        return Some(None);
    }
    values::integer_at_least(c, 0.0).map(|n| Some(n as u32))
}

/// `shape-image-threshold`: a number or percentage (unclamped).
pub fn shape_image_threshold(comps: &[&[Token]]) -> Option<f32> {
    let [c] = comps else { return None };
    match c {
        [Token::Number(n, _)] => Some(*n as f32),
        [Token::Percentage(p)] => Some(*p / 100.0),
        [Token::Function(_), ..] => values::number(c),
        _ => None,
    }
}

/// A calculation's source text.
fn calc_text(tokens: &[Token]) -> String {
    let mut out = String::new();
    for t in tokens {
        match t {
            Token::Function(f) => { out.push_str(f); out.push('('); }
            Token::Ident(s) => out.push_str(s),
            Token::Number(n, _) => out.push_str(&crate::color_calc::fmt_number(*n as f64)),
            Token::Percentage(n) => { out.push_str(&crate::color_calc::fmt_number(*n as f64)); out.push('%'); }
            Token::Dimension(n, u) => { out.push_str(&crate::color_calc::fmt_number(*n as f64)); out.push_str(u); }
            Token::Whitespace => out.push(' '),
            Token::Comma => out.push(','),
            Token::OpenParen => out.push('('),
            Token::CloseParen => out.push(')'),
            Token::Delim(c) => out.push(*c),
            _ => {}
        }
    }
    out
}

/// CSS Sizing 4: auto || <ratio>. A degenerate ratio is still a valid
/// computed value. Keep the two terms until layout needs the quotient.
pub struct Ratio<'a> {
    pub auto: bool,
    pub terms: Option<[&'a [Token]; 2]>,
}

pub fn parse_ratio<'a>(comps: &[&'a [Token]]) -> Option<Ratio<'a>> {
    let (auto, rest) = match comps {
        [first, rest @ ..] if values::is_ident(first, "auto") => (true, rest),
        [rest @ .., last] if values::is_ident(last, "auto") => (true, rest),
        rest => (false, rest),
    };
    let one = |c: &[Token]| values::number(c).is_some() && !matches!(c, [Token::Number(n, _)] if *n < 0.);
    let terms = match rest {
        [] if auto => None,
        [n] if one(n) => Some([*n, &[][..]]),
        [n, [Token::Delim('/')], d] if one(n) && one(d) => Some([*n, *d]),
        _ => return None,
    };
    Some(Ratio { auto, terms })
}
