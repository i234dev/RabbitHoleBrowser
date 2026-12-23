//! Specified values of the font longhands: grammar checks that drop invalid
//! declarations and the canonical serialization.
use super::effects::num;
use super::tokens_to_css;
use rabbithole_css::Token;
use rabbithole_style::values::{self, components, ident, split_commas};

/// Whether `name` is validated here.
pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "font-variant" | "font-variant-caps" | "font-variant-ligatures" | "font-variant-numeric" | "font-variant-east-asian"
            | "font-variant-position" | "font-variant-emoji" | "font-variant-alternates" | "font-synthesis"
            | "font-synthesis-weight" | "font-synthesis-style" | "font-synthesis-small-caps" | "font-synthesis-position"
            | "font-size-adjust" | "font-variation-settings" | "font-feature-settings" | "font-language-override"
            | "font-kerning" | "font-optical-sizing" | "font-stretch" | "font-width" | "font-size" | "font-weight" | "font-style"
    )
}

fn substitution(tokens: &[Token]) -> bool {
    tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if", "random-item"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")))
}

fn math(c: &[Token]) -> bool {
    matches!(c.first(), Some(Token::Function(f)) if rabbithole_style::color_calc::is_math_function(f))
}

fn keywords(parts: &[&[Token]]) -> Option<Vec<String>> {
    parts.iter().map(|c| ident(c)).collect()
}

/// One keyword out of `allowed`.
fn one_of(parts: &[&[Token]], allowed: &[&str]) -> Option<String> {
    match keywords(parts)?.as_slice() {
        [k] if allowed.contains(&k.as_str()) => Some(k.clone()),
        _ => None,
    }
}

const LIGATURES: &[&[&str]] = &[
    &["common-ligatures", "no-common-ligatures"],
    &["discretionary-ligatures", "no-discretionary-ligatures"],
    &["historical-ligatures", "no-historical-ligatures"],
    &["contextual", "no-contextual"],
];
const CAPS: &[&str] = &["small-caps", "all-small-caps", "petite-caps", "all-petite-caps", "unicase", "titling-caps"];
const NUMERIC: &[&[&str]] = &[
    &["lining-nums", "oldstyle-nums"],
    &["proportional-nums", "tabular-nums"],
    &["diagonal-fractions", "stacked-fractions"],
    &["ordinal"],
    &["slashed-zero"],
];
const EAST_ASIAN: &[&[&str]] = &[&["jis78", "jis83", "jis90", "jis04", "simplified", "traditional"], &["full-width", "proportional-width"], &["ruby"]];
const POSITION: &[&str] = &["sub", "super"];
const EMOJI: &[&str] = &["text", "emoji", "unicode"];

/// A keyword combination of `groups` (each group at most once, any order),
/// written in the order of the groups. `words` are lowercase keywords.
fn combination(words: &[String], groups: &[&[&str]]) -> Option<Vec<String>> {
    let mut slots: Vec<Option<&str>> = vec![None; groups.len()];
    for w in words {
        let g = groups.iter().position(|g| g.contains(&w.as_str()))?;
        if slots[g].is_some() {
            return None;
        }
        slots[g] = groups[g].iter().find(|k| **k == w.as_str()).copied();
    }
    Some(slots.into_iter().flatten().map(String::from).collect())
}

fn simple_combination(parts: &[&[Token]], groups: &[&[&str]]) -> Option<String> {
    let words = keywords(parts)?;
    if words.len() == 1 && words[0] == "normal" {
        return Some("normal".into());
    }
    let out = combination(&words, groups)?;
    (!out.is_empty()).then(|| out.join(" "))
}

/// The inside of `name(...)` for the component `c`.
fn function_args<'a>(c: &'a [Token]) -> Option<(String, &'a [Token])> {
    let Some(Token::Function(f)) = c.first() else { return None };
    if !matches!(c.last(), Some(Token::CloseParen)) {
        return None;
    }
    Some((f.to_ascii_lowercase(), &c[1..c.len() - 1]))
}

const ALTERNATES: &[&str] = &["stylistic", "historical-forms", "styleset", "character-variant", "swash", "ornaments", "annotation"];

/// `font-variant-alternates` entries in canonical order, `None` if invalid
/// or if the value is `normal` (then the vector is empty and Some).
fn alternates(parts: &[&[Token]]) -> Option<Vec<String>> {
    let mut slots: Vec<Option<String>> = vec![None; ALTERNATES.len()];
    for c in parts {
        let (key, text) = if let Some(k) = ident(c) {
            if k != "historical-forms" {
                return None;
            }
            (k, "historical-forms".to_string())
        } else {
            let (name, inner) = function_args(c)?;
            let args = split_commas(&components(inner));
            let list = !(name == "styleset" || name == "character-variant");
            if !ALTERNATES.contains(&name.as_str()) || name == "historical-forms" || (list && args.len() != 1) || args.is_empty() {
                return None;
            }
            let mut names = Vec::new();
            for a in &args {
                match a.as_slice() {
                    [[Token::Ident(n)]] => names.push(n.clone()),
                    _ => return None,
                }
            }
            (name.clone(), format!("{name}({})", names.join(", ")))
        };
        let i = ALTERNATES.iter().position(|a| *a == key)?;
        if slots[i].is_some() {
            return None;
        }
        slots[i] = Some(text);
    }
    Some(slots.into_iter().flatten().collect())
}

fn variant_shorthand(parts: &[&[Token]]) -> Option<String> {
    let words = keywords(parts);
    if let Some(words) = &words {
        if words.len() == 1 && (words[0] == "normal" || words[0] == "none") {
            return Some(words[0].clone());
        }
    }
    let mut lig = Vec::new();
    let mut caps = Vec::new();
    let mut alt = Vec::new();
    let mut numeric = Vec::new();
    let mut east = Vec::new();
    let mut position = Vec::new();
    let mut emoji = Vec::new();
    let mut alt_parts: Vec<&[Token]> = Vec::new();
    for c in parts {
        match ident(c) {
            Some(k) if LIGATURES.iter().any(|g| g.contains(&k.as_str())) => lig.push(k),
            Some(k) if CAPS.contains(&k.as_str()) => caps.push(k),
            Some(k) if NUMERIC.iter().any(|g| g.contains(&k.as_str())) => numeric.push(k),
            Some(k) if EAST_ASIAN.iter().any(|g| g.contains(&k.as_str())) => east.push(k),
            Some(k) if POSITION.contains(&k.as_str()) => position.push(k),
            Some(k) if EMOJI.contains(&k.as_str()) => emoji.push(k),
            _ => alt_parts.push(c),
        }
    }
    if caps.len() > 1 || position.len() > 1 || emoji.len() > 1 {
        return None;
    }
    alt.extend(alternates(&alt_parts)?);
    let mut out = Vec::new();
    out.extend(combination(&lig, LIGATURES)?);
    out.extend(caps);
    out.extend(alt);
    out.extend(combination(&numeric, NUMERIC)?);
    out.extend(combination(&east, EAST_ASIAN)?);
    out.extend(position);
    out.extend(emoji);
    (!out.is_empty()).then(|| out.join(" "))
}

fn synthesis(parts: &[&[Token]]) -> Option<String> {
    let words = keywords(parts)?;
    if words.len() == 1 && words[0] == "none" {
        return Some("none".into());
    }
    let out = combination(&words, &[&["weight"], &["style", "oblique-only"], &["small-caps"], &["position"]])?;
    (!out.is_empty()).then(|| out.join(" "))
}

fn valid_tag(s: &str) -> bool {
    s.chars().count() == 4 && s.chars().all(|c| ('\u{20}'..='\u{7e}').contains(&c))
}

fn quoted(t: &str) -> String {
    format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\""))
}

fn settings(parts: &[&[Token]], variation: bool) -> Option<String> {
    if let [c] = parts {
        if ident(c).is_some_and(|k| k == "normal") {
            return Some("normal".into());
        }
    }
    let mut out = Vec::new();
    for item in split_commas(parts) {
        let [Token::String(tag)] = item.first().copied()? else { return None };
        if !valid_tag(tag) {
            return None;
        }
        let rest = &item[1..];
        let value = match rest {
            [] if !variation => String::new(),
            [[Token::Number(n, _)]] if variation => format!(" {}", num(*n as f32)),
            [c] if variation && math(c) => format!(" {}", math_value("font-variation-settings", c)?),
            [c] if variation && matches!(c.first(), Some(Token::Function(f)) if f.eq_ignore_ascii_case("sibling-index") || f.eq_ignore_ascii_case("sibling-count")) => format!(" {}", tokens_to_css(c)),
            [[Token::Number(n, rabbithole_css::NumberType::Integer)]] if *n >= 0.0 => {
                if *n == 1.0 { String::new() } else { format!(" {n}") }
            }
            [c] if !variation && math(c) => format!(" {}", math_value("font-feature-settings", c)?),
            [c] if !variation => match ident(c)?.as_str() {
                "on" => String::new(),
                "off" => " 0".into(),
                _ => return None,
            },
            _ => return None,
        };
        out.push(format!("{}{}", quoted(tag), value));
    }
    (!out.is_empty()).then(|| out.join(", "))
}

fn size_adjust(parts: &[&[Token]], _tokens: &[Token]) -> Option<String> {
    let number = |c: &[Token]| match c {
        [Token::Number(n, _)] => *n >= 0.0,
        _ => math(c),
    };
    let value = |c: &[Token]| -> Option<String> {
        if ident(c).is_some_and(|k| k == "from-font") {
            Some("from-font".to_string())
        } else if !number(c) {
            None
        } else if math(c) {
            Some(math_value("font-size-adjust", c).unwrap_or_else(|| tokens_to_css(c)))
        } else {
            Some(tokens_to_css(c))
        }
    };
    match parts {
        [c] if ident(c).is_some_and(|k| k == "none") => Some("none".into()),
        [c] => value(c),
        [m, v] => {
            let metric = ident(m)?;
            if !matches!(metric.as_str(), "ex-height" | "cap-height" | "ch-width" | "ic-width" | "ic-height") {
                return None;
            }
            let value = value(v)?;
            Some(if metric == "ex-height" { value } else { format!("{metric} {value}") })
        }
        _ => None,
    }
}

fn language_override(parts: &[&[Token]]) -> Option<String> {
    match parts {
        [c] if ident(c).is_some_and(|k| k == "normal") => Some("normal".into()),
        [[Token::String(s)]] => {
            if s.is_empty() || !s.is_ascii() || s.chars().count() > 4 {
                return None;
            }
            Some(quoted(s.trim_end_matches(' ')))
        }
        _ => None,
    }
}

fn stretch(parts: &[&[Token]]) -> Option<String> {
    let [c] = parts else { return None };
    if let Some(k) = ident(c) {
        return values::font_stretch_keyword(&k).is_some().then_some(k);
    }
    match c {
        [Token::Percentage(p)] => (*p >= 0.0).then(|| tokens_to_css(c)),
        _ => math(c).then(|| math_value("font-stretch", c)).flatten(),
    }
}

fn weight(parts: &[&[Token]]) -> Option<String> {
    let [c] = parts else { return None };
    match ident(c) {
        Some(k) => matches!(k.as_str(), "normal" | "bold" | "bolder" | "lighter").then_some(k),
        None => match c {
            [Token::Number(n, _)] => (1.0..=1000.0).contains(n).then(|| tokens_to_css(c)),
            _ => math(c).then(|| tokens_to_css(c)),
        },
    }
}

/// `font-style: normal | italic | oblique <angle [-90deg, 90deg]>?`.
fn style(parts: &[&[Token]]) -> Option<String> {
    let (first, rest) = parts.split_first()?;
    match ident(first)?.as_str() {
        k @ ("normal" | "italic") => rest.is_empty().then(|| k.to_string()),
        "oblique" => match rest {
            [] => Some("oblique".into()),
            [a] if math(a) => Some(format!("oblique {}", tokens_to_css(a))),
            [a] => {
                let d = angle_degrees(a)?;
                if !(-90.0..=90.0).contains(&d) {
                    return None;
                }
                // (`oblique 0deg` is `normal`.)
                Some(if d == 0.0 { "normal".into() } else { format!("oblique {}", tokens_to_css(a)) })
            }
            _ => None,
        },
        _ => None,
    }
}

fn size(parts: &[&[Token]]) -> Option<String> {
    let [c] = parts else { return None };
    if let Some(k) = ident(c) {
        return matches!(k.as_str(), "xx-small" | "x-small" | "small" | "medium" | "large" | "x-large" | "xx-large" | "xxx-large" | "larger" | "smaller" | "math").then_some(k);
    }
    match c {
        [Token::Dimension(v, _) | Token::Percentage(v)] => (*v >= 0.0 && values::parse_length(c).is_some()).then(|| tokens_to_css(c)),
        [Token::Number(v, _)] => (*v == 0.0).then(|| "0px".to_string()),
        _ => math(c).then(|| tokens_to_css(c)),
    }
}

/// The canonical specified value of the font longhand `name`, or `None`
/// when the value is invalid. `Err(())` leaves the value to other code.
pub(super) fn specified(name: &str, tokens: &[Token]) -> Option<String> {
    if substitution(tokens) {
        return Some(tokens_to_css(tokens));
    }
    let parts = components(tokens);
    if let [c] = parts.as_slice() {
        if ident(c).is_some_and(|k| super::css_wide(&k)) {
            return Some(tokens_to_css(tokens));
        }
    }
    let parts = parts.as_slice();
    match name {
        "font-variant" => variant_shorthand(parts),
        "font-variant-caps" => one_of(parts, &[&["normal"], CAPS].concat()),
        "font-variant-ligatures" => {
            let words = keywords(parts)?;
            if words.len() == 1 && matches!(words[0].as_str(), "normal" | "none") {
                return Some(words[0].clone());
            }
            let out = combination(&words, LIGATURES)?;
            (!out.is_empty()).then(|| out.join(" "))
        }
        "font-variant-numeric" => simple_combination(parts, NUMERIC),
        "font-variant-east-asian" => simple_combination(parts, EAST_ASIAN),
        "font-variant-position" => one_of(parts, &["normal", "sub", "super"]),
        "font-variant-emoji" => one_of(parts, &["normal", "text", "emoji", "unicode"]),
        "font-variant-alternates" => {
            if let [c] = parts {
                if ident(c).is_some_and(|k| k == "normal") {
                    return Some("normal".into());
                }
            }
            let out = alternates(parts)?;
            (!out.is_empty()).then(|| out.join(" "))
        }
        "font-synthesis" => synthesis(parts),
        "font-synthesis-weight" | "font-synthesis-small-caps" | "font-synthesis-position" => one_of(parts, &["auto", "none"]),
        "font-synthesis-style" => one_of(parts, &["auto", "none", "oblique-only"]),
        "font-size-adjust" => size_adjust(parts, tokens),
        "font-variation-settings" => settings(parts, true),
        "font-feature-settings" => settings(parts, false),
        "font-language-override" => language_override(parts),
        "font-kerning" => one_of(parts, &["auto", "normal", "none"]),
        "font-optical-sizing" => one_of(parts, &["auto", "none"]),
        "font-stretch" | "font-width" => stretch(parts),
        "font-size" => size(parts),
        "font-weight" => weight(parts),
        "font-style" => style(parts),
        _ => Some(tokens_to_css(tokens)),
    }
}

// ------------------------------------------------------------ @font-face

fn math_value(name: &str, c: &[Token]) -> Option<String> {
    match rabbithole_style::specified_math::specified(name, c, &tokens_to_css) {
        Some(Some(s)) => Some(s),
        _ => None,
    }
}

/// A descriptor bound: a number or percentage in `[lo, hi]` (calculations
/// are not range checked), serialized.
fn bound(name: &str, c: &[Token], percent: bool, lo: f32, hi: f32) -> Option<String> {
    match c {
        [Token::Number(n, _)] if !percent => (*n >= f64::from(lo) && *n <= f64::from(hi)).then(|| tokens_to_css(c)),
        [Token::Percentage(n)] if percent => (*n >= lo && *n <= hi).then(|| tokens_to_css(c)),
        _ if math(c) => math_value(name, c),
        _ => None,
    }
}

/// `<abs>{1,2}`: one or two bounds, the second dropped when equal.
fn range(parts: &[&[Token]], one: &dyn Fn(&[Token]) -> Option<String>) -> Option<String> {
    let mut vals = Vec::new();
    if parts.is_empty() || parts.len() > 2 {
        return None;
    }
    for c in parts {
        vals.push(one(c)?);
    }
    if vals.len() == 2 && vals[0] == vals[1] {
        vals.pop();
    }
    Some(vals.join(" "))
}

fn face_weight(parts: &[&[Token]]) -> Option<String> {
    if let [c] = parts {
        if ident(c).is_some_and(|k| k == "auto") {
            return Some("auto".into());
        }
    }
    range(parts, &|c| match ident(c) {
        Some(k) if k == "normal" || k == "bold" => Some(k),
        Some(_) => None,
        None => bound("font-weight", c, false, 1.0, 1000.0),
    })
}

fn face_stretch(parts: &[&[Token]]) -> Option<String> {
    if let [c] = parts {
        if ident(c).is_some_and(|k| k == "auto") {
            return Some("auto".into());
        }
    }
    range(parts, &|c| match ident(c) {
        Some(k) => values::font_stretch_keyword(&k).is_some().then_some(k),
        None => bound("font-stretch", c, true, 0.0, f32::MAX),
    })
}

fn angle_degrees(c: &[Token]) -> Option<f32> {
    match c {
        [Token::Dimension(v, u)] => Some(match u.to_ascii_lowercase().as_str() {
            "deg" => *v,
            "rad" => v.to_degrees(),
            "grad" => v * 0.9,
            "turn" => v * 360.0,
            _ => return None,
        }),
        _ => None,
    }
}

fn face_style(parts: &[&[Token]]) -> Option<String> {
    let (first, rest) = parts.split_first()?;
    match ident(first)?.as_str() {
        k @ ("normal" | "italic" | "auto") => rest.is_empty().then(|| k.to_string()),
        "oblique" => {
            if rest.is_empty() {
                return Some("oblique".into());
            }
            if rest.len() > 2 {
                return None;
            }
            let mut texts = Vec::new();
            let mut degrees = Vec::new();
            for c in rest {
                if math(c) {
                    texts.push(math_value("font-style", c)?);
                    degrees.push(None);
                    continue;
                }
                let d = angle_degrees(c)?;
                if !(-90.0..=90.0).contains(&d) {
                    return None;
                }
                texts.push(tokens_to_css(c));
                degrees.push(Some(d));
            }
            if degrees.iter().all(|d| *d == Some(0.0)) {
                return Some("normal".into());
            }
            if texts.len() == 2 && degrees[0].is_some() && degrees[0] == degrees[1] {
                texts.pop();
            }
            Some(format!("oblique {}", texts.join(" ")))
        }
        _ => None,
    }
}

const FORMATS: &[&str] = &[
    "woff", "woff2", "truetype", "opentype", "collection", "embedded-opentype", "svg", "woff-variations", "woff2-variations",
    "truetype-variations", "opentype-variations",
];
const TECHS: &[&str] = &[
    "features-opentype", "features-aat", "features-graphite", "color-colrv0", "color-colrv1", "color-svg", "color-sbix", "color-cbdt",
    "variations", "palettes", "incremental",
];

fn family_ident_list(words: &[&[Token]]) -> Option<String> {
    let mut names = Vec::new();
    for w in words {
        let [Token::Ident(n)] = w else { return None };
        names.push(n.clone());
    }
    if let [one] = names.as_slice() {
        if super::css_wide(&one.to_ascii_lowercase()) || one.eq_ignore_ascii_case("default") {
            return None;
        }
    }
    (!names.is_empty()).then(|| names.join(" "))
}

/// One entry of a `src` list.
fn src_entry(item: &[&[Token]]) -> Option<String> {
    let (first, rest) = item.split_first()?;
    let mut out = match first {
        [Token::Url(_)] => tokens_to_css(first),
        [Token::Function(f), ..] if f.eq_ignore_ascii_case("url") => {
            // `url("x" <request-modifier>*)`.
            rabbithole_style::specified_math::url_css(first, &tokens_to_css)?
        }
        [Token::Function(f), ..] if f.eq_ignore_ascii_case("local") => {
            let (_, inner) = function_args(first)?;
            let parts = components(inner);
            match parts.as_slice() {
                [[Token::String(s)]] => return rest.is_empty().then(|| format!("local({})", quoted(s))),
                words => return rest.is_empty().then(|| format!("local({})", family_ident_list(words).unwrap_or_default())).filter(|s| s.as_str() != "local()"),
            }
        }
        _ => return None,
    };
    let mut seen_format = false;
    let mut seen_tech = false;
    for c in rest {
        let (name, inner) = function_args(c)?;
        let args = split_commas(&components(inner));
        match name.as_str() {
            "format" if !seen_format && !seen_tech => {
                seen_format = true;
                let [arg] = args.as_slice() else { return None };
                let text = match arg.as_slice() {
                    [[Token::String(s)]] => quoted(s),
                    [[Token::Ident(k)]] if FORMATS.contains(&k.to_ascii_lowercase().as_str()) => k.to_ascii_lowercase(),
                    _ => return None,
                };
                out.push_str(&format!(" format({text})"));
            }
            "tech" if !seen_tech => {
                seen_tech = true;
                let mut list = Vec::new();
                for a in &args {
                    match a.as_slice() {
                        [[Token::Ident(k)]] if TECHS.contains(&k.to_ascii_lowercase().as_str()) => list.push(k.to_ascii_lowercase()),
                        _ => return None,
                    }
                }
                if list.is_empty() {
                    return None;
                }
                out.push_str(&format!(" tech({})", list.join(", ")));
            }
            _ => return None,
        }
    }
    Some(out)
}

fn face_src(parts: &[&[Token]]) -> Option<String> {
    let mut out = Vec::new();
    for item in split_commas(parts) {
        if item.is_empty() {
            continue;
        }
        // A component that does not parse is skipped.
        if let Some(entry) = src_entry(&item) {
            out.push(entry);
        }
    }
    (!out.is_empty()).then(|| out.join(", "))
}

fn face_family(parts: &[&[Token]]) -> Option<String> {
    match parts {
        [[Token::String(s)]] => Some(quoted(s)),
        words => {
            let name = family_ident_list(words)?;
            if super::fonts::is_generic(&name.to_ascii_lowercase()) {
                return None;
            }
            Some(super::fonts::family_name_css(&name))
        }
    }
}

fn percentage_override(name: &str, parts: &[&[Token]]) -> Option<String> {
    match parts {
        [c] if ident(c).is_some_and(|k| k == "normal") => Some("normal".into()),
        [c] => bound(name, c, true, 0.0, f32::MAX),
        _ => None,
    }
}

/// The canonical value of the `@font-face` descriptor `name`, `None` when
/// the descriptor or its value is invalid.
pub(super) fn font_face_descriptor(name: &str, tokens: &[Token]) -> Option<String> {
    let parts = components(tokens);
    let parts = parts.as_slice();
    match name {
        "font-family" => face_family(parts),
        "src" => face_src(parts),
        "font-style" => face_style(parts),
        "font-weight" => face_weight(parts),
        "font-stretch" | "font-width" => face_stretch(parts),
        "font-display" => one_of(parts, &["auto", "block", "swap", "fallback", "optional"]),
        "font-feature-settings" => settings(parts, false),
        "font-variation-settings" => settings(parts, true),
        "font-named-instance" => match parts {
            [c] if ident(c).is_some_and(|k| k == "auto") => Some("auto".into()),
            [[Token::String(s)]] => Some(quoted(s)),
            _ => None,
        },
        "font-language-override" => language_override(parts),
        "ascent-override" | "descent-override" | "line-gap-override" | "superscript-position-override" | "subscript-position-override"
        | "superscript-size-override" | "subscript-size-override" => percentage_override(name, parts),
        "size-adjust" => match parts {
            [c] => bound(name, c, true, 0.0, f32::MAX),
            _ => None,
        },
        "font-variant" => variant_shorthand(parts),
        _ => None,
    }
}

/// `unicode-range` in canonical form (uppercase, no leading zeros).
pub(super) fn unicode_range(text: &str) -> Option<String> {
    let mut out = Vec::new();
    for item in text.split(',') {
        let item = item.trim();
        let body = item.strip_prefix("U+").or_else(|| item.strip_prefix("u+"))?;
        let (first, last) = match body.split_once('-') {
            Some((a, b)) => (a, Some(b)),
            None => (body, None),
        };
        let hex = |s: &str| !s.is_empty() && s.len() <= 6 && s.chars().all(|c| c.is_ascii_hexdigit());
        if first.contains('?') {
            let digits = first.trim_end_matches('?');
            if last.is_some() || first.len() > 6 || !(digits.is_empty() || hex(digits)) || digits.len() == first.len() {
                return None;
            }
            let lo = u32::from_str_radix(&format!("{digits}{}", "0".repeat(first.len() - digits.len())), 16).unwrap_or(0);
            let hi = u32::from_str_radix(&format!("{digits}{}", "F".repeat(first.len() - digits.len())), 16).ok()?;
            if hi > 0x10FFFF {
                return None;
            }
            out.push(if lo == hi { format!("U+{lo:X}") } else { format!("U+{lo:X}-{hi:X}") });
            continue;
        }
        if !hex(first) {
            return None;
        }
        let lo = u32::from_str_radix(first, 16).ok()?;
        match last {
            None => {
                if lo > 0x10FFFF {
                    return None;
                }
                out.push(format!("U+{lo:X}"));
            }
            Some(l) => {
                if !hex(l) {
                    return None;
                }
                let hi = u32::from_str_radix(l, 16).ok()?;
                if hi > 0x10FFFF || lo > hi {
                    return None;
                }
                out.push(if lo == hi { format!("U+{lo:X}") } else { format!("U+{lo:X}-{hi:X}") });
            }
        }
    }
    (!out.is_empty()).then(|| out.join(", "))
}
