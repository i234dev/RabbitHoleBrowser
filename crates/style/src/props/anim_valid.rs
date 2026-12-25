//! Grammar checks for the `transition-*` and `animation-*` longhands (and
//! the `transition` shorthand), used by `@supports` and the CSSOM to
//! reject values the real parsers would drop.

use crate::values;
use rabbithole_css::Token;

const WIDE: &[&str] = &["initial", "inherit", "unset", "revert", "revert-layer"];
const EASING_KW: &[&str] = &["ease", "linear", "ease-in", "ease-out", "ease-in-out", "step-start", "step-end"];

fn is_wide(k: &str) -> bool {
    WIDE.iter().any(|w| k.eq_ignore_ascii_case(w))
}

/// A `<custom-ident>`: an identifier that is not a CSS-wide keyword or `default`.
fn custom_ident(c: &[Token]) -> Option<&str> {
    match c {
        [Token::Ident(s)] if !is_wide(s) && !s.eq_ignore_ascii_case("default") => Some(s),
        _ => None,
    }
}

/// A `<time>`: a dimension or a math function (a bare `0` is not one).
pub fn is_time(c: &[Token]) -> bool {
    match c {
        [Token::Function(_), ..] => crate::color_calc::parse_tree(c)
            .is_some_and(|node| crate::specified_math::Expect::Time.accepts(&node)),
        [Token::Dimension(..)] => super::seconds(c).is_some(),
        _ => false,
    }
}

pub fn is_easing(c: &[Token]) -> bool {
    easing(c)
}

// A duration must be non-negative. Calculations are type-checked here,
// then clamped only after per-element functions have been resolved.
fn duration(c: &[Token]) -> bool {
    is_time(c) && !matches!(c, [Token::Dimension(n, _)] if *n < 0.0)
}

/// Whether `c` is an `<easing-function>`.
fn easing(c: &[Token]) -> bool {
    super::misc::is_timing_function(c) || easing_basic(c)
}

/// The plain-number grammar (also accepts functions evaluated per element).
fn easing_basic(c: &[Token]) -> bool {
    if let Some(k) = values::ident(c) {
        return EASING_KW.contains(&k.as_str());
    }
    let Some(name) = super::fn_name(c) else { return false };
    let args = super::fn_args(c);
    // A function we cannot evaluate here (`sibling-index()`) is accepted.
    let unknown = |a: &[&[Token]]| matches!(a, [[Token::Function(_), ..]]);
    match name.as_str() {
        "cubic-bezier" => {
            if args.len() != 4 {
                return false;
            }
            args.iter().enumerate().all(|(i, a)| {
                if a.len() != 1 {
                    return false;
                }
                match values::number(a[0]) {
                    Some(v) => i % 2 == 1 || (0.0..=1.0).contains(&v),
                    None => unknown(a),
                }
            })
        }
        "steps" => {
            if args.is_empty() || args.len() > 2 || args.iter().any(|a| a.len() != 1) {
                return false;
            }
            // The ordinary grammar above has already checked concrete
            // counts, including invalid math. Only defer substitutions.
            crate::specified_math::pending_substitution(args[0][0])
                && args.get(1).is_none_or(|a| super::misc::step_position(a[0]).is_some())
        }
        "linear" => !args.is_empty() && args.iter().all(|a| (1..=3).contains(&a.len()) && matches!(a[0], [Token::Number(..)] | [Token::Function(_), ..])),
        _ => false,
    }
}

fn each(comps: &[&[Token]], item: impl Fn(&[&[Token]]) -> bool) -> bool {
    !comps.is_empty() && values::split_commas(comps).iter().all(|i| !i.is_empty() && item(i))
}

fn single(comps: &[&[Token]], f: impl Fn(&[Token]) -> bool) -> bool {
    each(comps, |i| i.len() == 1 && f(i[0]))
}

fn keywords(c: &[Token], set: &[&str]) -> bool {
    values::ident(c).is_some_and(|k| set.contains(&k.as_str()))
}

fn name_or_none(c: &[Token]) -> bool {
    custom_ident(c).is_some() || matches!(c, [Token::String(s)] if !s.is_empty())
}

/// `transition-property`: `none | <single-transition-property>#`.
fn transition_property(comps: &[&[Token]]) -> bool {
    if let [c] = comps {
        if values::is_ident(c, "none") {
            return true;
        }
    }
    single(comps, |c| values::is_ident(c, "all") || matches!(c, [Token::Ident(s)] if !s.eq_ignore_ascii_case("none") && custom_ident(c).is_some()))
}

/// One `<single-transition>` of the `transition` shorthand.
fn single_transition(item: &[&[Token]]) -> bool {
    let (mut property, mut behavior, mut timing, mut times) = (false, false, false, 0);
    for c in item {
        if is_time(c) {
            times += 1;
            // (The first time is the duration, which is not negative.)
            if times > 2 || (times == 1 && !duration(c)) {
                return false;
            }
        } else if easing(c) {
            if timing {
                return false;
            }
            timing = true;
        } else if keywords(c, &["normal", "allow-discrete"]) {
            if behavior {
                return false;
            }
            behavior = true;
        } else if values::is_ident(c, "none") || values::is_ident(c, "all") || custom_ident(c).is_some() {
            if property {
                return false;
            }
            property = true;
        } else {
            return false;
        }
    }
    true
}

/// `Some(valid)` for the properties handled here.
pub fn valid(name: &str, comps: &[&[Token]]) -> Option<bool> {
    Some(match name {
        "transition-property" => transition_property(comps),
        "transition-behavior" => single(comps, |c| keywords(c, &["normal", "allow-discrete"])),
        "transition-duration" => single(comps, duration),
        "animation-duration" => single(comps, |c| values::is_ident(c, "auto") || duration(c)),
        "transition-delay" | "animation-delay" => single(comps, is_time),
        "transition-timing-function" | "animation-timing-function" => single(comps, easing),
        "transition" => each(comps, single_transition),
        "animation-name" => single(comps, |c| values::is_ident(c, "none") || name_or_none(c)),
        "animation-iteration-count" => single(comps, |c| values::is_ident(c, "infinite") || (!matches!(c, [Token::Dimension(..)]) && !values::negative_literal(c) && values::number(c).is_some())),
        "animation-direction" => single(comps, |c| keywords(c, &["normal", "reverse", "alternate", "alternate-reverse"])),
        "animation-fill-mode" => single(comps, |c| keywords(c, &["none", "forwards", "backwards", "both"])),
        "animation-play-state" => single(comps, |c| keywords(c, &["running", "paused"])),
        "animation-composition" => single(comps, |c| keywords(c, &["replace", "add", "accumulate"])),
        _ => return None,
    })
}

/// The canonical serialization of an `<easing-function>` whose spelling
/// differs (`step-start`, `steps(2, end)`); `None` keeps the written form.
pub fn easing_css(c: &[Token]) -> Option<String> {
    if let Some(k) = values::ident(c) {
        return match k.as_str() {
            "step-start" => Some("steps(1, start)".into()),
            "step-end" => Some("steps(1)".into()),
            _ => None,
        };
    }
    if super::fn_name(c).as_deref() != Some("steps") {
        return None;
    }
    let args = super::fn_args(c);
    let [a, b] = args.as_slice() else { return None };
    let ([n], [pos]) = (a.as_slice(), b.as_slice()) else { return None };
    if !matches!(values::ident(pos).as_deref(), Some("end" | "jump-end")) {
        return None;
    }
    match n {
        [Token::Number(v, _)] => Some(format!("steps({v})")),
        _ => None,
    }
}
