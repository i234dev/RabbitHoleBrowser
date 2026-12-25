//! CSSOM computed values of the font properties and the `font` shorthand.
use super::effects::num;
use rabbithole_gfx::FontFeature;
use rabbithole_style::{ComputedStyle, FontFeatureProps, FontSizeAdjust};

fn tag(t: &[u8; 4]) -> String {
    String::from_utf8_lossy(t).into_owned()
}

fn quoted(t: &str) -> String {
    format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Keywords of features in a fixed order of groups: `(tag, value)` →
/// `(group, keyword)`.
fn keywords(list: &[FontFeature], map: &dyn Fn(&[u8; 4], u32) -> Option<(u8, &'static str)>) -> String {
    let mut kws: Vec<(u8, &'static str)> = list.iter().filter_map(|(t, v)| map(t, *v)).collect();
    kws.sort_by_key(|k| k.0);
    kws.dedup();
    if kws.is_empty() { "normal".into() } else { kws.iter().map(|k| k.1).collect::<Vec<_>>().join(" ") }
}

fn caps(f: &FontFeatureProps) -> &'static str {
    let has = |t: &[u8; 4]| f.caps.iter().any(|(x, v)| x == t && *v != 0);
    if has(b"c2sc") && has(b"smcp") { "all-small-caps" }
    else if has(b"smcp") { "small-caps" }
    else if has(b"c2pc") && has(b"pcap") { "all-petite-caps" }
    else if has(b"pcap") { "petite-caps" }
    else if has(b"unic") { "unicase" }
    else if has(b"titl") { "titling-caps" }
    else { "normal" }
}

fn ligatures(f: &FontFeatureProps) -> String {
    if f.ligatures.len() == 5 && f.ligatures.iter().all(|(_, v)| *v == 0) {
        return "none".into();
    }
    keywords(&f.ligatures, &|t, v| Some(match (t, v != 0) {
        (b"liga", true) => (1, "common-ligatures"),
        (b"liga", false) => (1, "no-common-ligatures"),
        (b"dlig", true) => (2, "discretionary-ligatures"),
        (b"dlig", false) => (2, "no-discretionary-ligatures"),
        (b"hlig", true) => (3, "historical-ligatures"),
        (b"hlig", false) => (3, "no-historical-ligatures"),
        (b"calt", true) => (4, "contextual"),
        (b"calt", false) => (4, "no-contextual"),
        _ => return None,
    }))
}

fn numeric(f: &FontFeatureProps) -> String {
    keywords(&f.numeric, &|t, _| Some(match t {
        b"lnum" => (1, "lining-nums"),
        b"onum" => (1, "oldstyle-nums"),
        b"pnum" => (2, "proportional-nums"),
        b"tnum" => (2, "tabular-nums"),
        b"frac" => (3, "diagonal-fractions"),
        b"afrc" => (3, "stacked-fractions"),
        b"ordn" => (4, "ordinal"),
        b"zero" => (5, "slashed-zero"),
        _ => return None,
    }))
}

fn east_asian(f: &FontFeatureProps) -> String {
    keywords(&f.east_asian, &|t, _| Some(match t {
        b"jp78" => (1, "jis78"),
        b"jp83" => (1, "jis83"),
        b"jp90" => (1, "jis90"),
        b"jp04" => (1, "jis04"),
        b"smpl" => (1, "simplified"),
        b"trad" => (1, "traditional"),
        b"fwid" => (2, "full-width"),
        b"pwid" => (2, "proportional-width"),
        b"ruby" => (3, "ruby"),
        _ => return None,
    }))
}

fn position(f: &FontFeatureProps) -> String {
    keywords(&f.position, &|t, _| Some(match t {
        b"subs" => (1, "sub"),
        b"sups" => (1, "super"),
        _ => return None,
    }))
}

fn alternates(f: &FontFeatureProps) -> String {
    let mut parts: Vec<String> = f.alternates_named.iter().map(|(name, args)| format!("{name}({})", args.join(", "))).collect();
    if f.alternates.iter().any(|(t, _)| t == b"hist") {
        parts.push("historical-forms".into());
    }
    if parts.is_empty() { "normal".into() } else { parts.join(" ") }
}

/// `font-variant`: its longhands, or `normal`; empty when `none`
/// ligatures combine with other values.
fn variant(f: &FontFeatureProps) -> String {
    let parts: Vec<String> = [ligatures(f), caps(f).into(), alternates(f), numeric(f), east_asian(f), position(f)]
        .into_iter().filter(|p| p != "normal").collect();
    if parts.is_empty() {
        return "normal".into();
    }
    if parts.len() > 1 && parts[0] == "none" {
        return String::new();
    }
    parts.join(" ")
}

/// A list of settings, sorted by tag, the last setting of a tag winning.
fn settings<T: Copy>(list: &[([u8; 4], T)], value: &dyn Fn(T) -> Option<String>) -> String {
    let mut out: Vec<([u8; 4], T)> = Vec::new();
    for &(t, v) in list {
        out.retain(|(u, _)| *u != t);
        out.push((t, v));
    }
    if out.is_empty() {
        return "normal".into();
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.iter().map(|(t, v)| match value(*v) {
        Some(v) => format!("{} {v}", quoted(&tag(t))),
        None => quoted(&tag(t)),
    }).collect::<Vec<_>>().join(", ")
}

/// Width keywords of the `font` shorthand (CSS Fonts 3 values).
fn stretch_keyword(v: f32) -> Option<&'static str> {
    Some(match v {
        x if x == 50.0 => "ultra-condensed",
        x if x == 62.5 => "extra-condensed",
        x if x == 75.0 => "condensed",
        x if x == 87.5 => "semi-condensed",
        x if x == 100.0 => "normal",
        x if x == 112.5 => "semi-expanded",
        x if x == 125.0 => "expanded",
        x if x == 150.0 => "extra-expanded",
        x if x == 200.0 => "ultra-expanded",
        _ => return None,
    })
}

/// Whether a keyword longhand the `font` shorthand resets is not initial.
fn keyword_set(s: &ComputedStyle, name: &str, initial: &str) -> bool {
    rabbithole_style::props::keyword_props::computed(s, name).is_some_and(|v| v != initial)
}

/// The computed value of `prop` when it is a font property.
pub(super) fn computed(s: &ComputedStyle, prop: &str, family: &dyn Fn() -> String) -> Option<String> {
    let none = FontFeatureProps::default();
    let f = s.font_features.as_deref().unwrap_or(&none);
    // `small-caps` set through the `font` shorthand only flags the style.
    let with_caps;
    let f = if s.font_variant_small_caps && caps(f) == "normal" {
        with_caps = FontFeatureProps { caps: f.caps.iter().cloned().chain([(*b"smcp", 1)]).collect(), ..f.clone() };
        &with_caps
    } else {
        f
    };
    Some(match prop {
        "font-stretch" | "font-width" => format!("{}%", num(s.font_stretch)),
        "font-variant-caps" => caps(f).into(),
        "font-variant-ligatures" => ligatures(f),
        "font-variant-numeric" => numeric(f),
        "font-variant-east-asian" => east_asian(f),
        "font-variant-position" => position(f),
        "font-variant-alternates" => alternates(f),
        "font-variant" => variant(f),
        "font-kerning" => match f.kerning {
            None => "auto",
            Some(true) => "normal",
            Some(false) => "none",
        }.into(),
        "font-feature-settings" => settings(&f.settings, &|v: u32| (v != 1).then(|| v.to_string())),
        "font-variation-settings" => settings(&s.font_variation_settings, &|v: f32| Some(num(v))),
        "font-language-override" => f.language.map_or_else(|| "normal".into(), |t| quoted(tag(&t).trim_end())),
        "font-size-adjust" => match s.font_size_adjust {
            None => "none".into(),
            Some((metric, value)) => {
                let value = value.map_or_else(|| "from-font".into(), num);
                match metric {
                    FontSizeAdjust::ExHeight => value,
                    FontSizeAdjust::CapHeight => format!("cap-height {value}"),
                    FontSizeAdjust::ChWidth => format!("ch-width {value}"),
                    FontSizeAdjust::IcWidth => format!("ic-width {value}"),
                    FontSizeAdjust::IcHeight => format!("ic-height {value}"),
                }
            }
        },
        "font" => {
            // Longhands the shorthand cannot express leave it empty.
            let variant = caps(f);
            let only_caps = FontFeatureProps { caps: f.caps.clone(), ..Default::default() };
            if *f != only_caps || !matches!(variant, "normal" | "small-caps") || s.font_size_adjust.is_some() || !s.font_variation_settings.is_empty() || keyword_set(s, "font-optical-sizing", "auto") || keyword_set(s, "font-variant-emoji", "normal") {
                return Some(String::new());
            }
            let Some(stretch) = stretch_keyword(s.font_stretch) else { return Some(String::new()) };
            let mut parts: Vec<String> = Vec::new();
            if s.is_italic() {
                parts.push(style_css(s));
            }
            if variant != "normal" {
                parts.push(variant.into());
            }
            if s.computed_font_weight() != 400.0 {
                parts.push(s.computed_font_weight().to_string());
            }
            if stretch != "normal" {
                parts.push(stretch.into());
            }
            match s.line_height {
                Some(lh) => parts.push(format!("{} / {}", super::px(s.font_size), super::px(lh))),
                None => parts.push(super::px(s.font_size)),
            }
            parts.push(family());
            parts.join(" ")
        }
        _ => return None,
    })
}

/// A specified `font-family` list in canonical form, or None when a
/// family is invalid (CSS Fonts 4 §2.1: unquoted names are identifier
/// sequences without CSS-wide keywords or `default`).
pub(super) fn specified_family(parts: &[&[rabbithole_css::Token]]) -> Option<String> {
    use rabbithole_css::Token;
    let mut out = Vec::new();
    for item in rabbithole_style::values::split_commas(parts) {
        match item.as_slice() {
            [] => return None,
            [[Token::String(s)]] => out.push(family_name_css(s)),
            [[Token::Function(f), Token::Ident(n), Token::CloseParen]] if f.eq_ignore_ascii_case("generic") => out.push(format!("generic({n})")),
            words => {
                let mut names = Vec::new();
                for w in words {
                    let [Token::Ident(n)] = w else { return None };
                    names.push(n.clone());
                }
                // (A generic keyword inside a longer name is not valid.)
                if names.len() > 1 && names.iter().any(|n| GENERIC.contains(&n.to_ascii_lowercase().as_str())) {
                    return None;
                }
                // (A keyword alone is not a family name; within a longer
                // name it is.)
                if let [one] = names.as_slice() {
                    if matches!(one.to_ascii_lowercase().as_str(), "inherit" | "initial" | "unset" | "default" | "revert" | "revert-layer" | "revert-rule") {
                        return None;
                    }
                }
                if let [one] = names.as_slice() {
                    if GENERIC.contains(&one.to_ascii_lowercase().as_str()) {
                        out.push(one.to_ascii_lowercase());
                        continue;
                    }
                }
                out.push(names.join(" "));
            }
        }
    }
    Some(out.join(", "))
}

/// A specified `font` shorthand in canonical form (`normal` parts and a
/// `normal` line height omitted), or None when invalid.
pub(super) fn specified_font(parts: &[&[rabbithole_css::Token]]) -> Option<String> {
    let (mut head, i) = specified_font_head(parts)?;
    if i == usize::MAX {
        return Some(head);
    }
    let family = specified_family(&parts[i..])?;
    if family.is_empty() {
        return None;
    }
    head.push(' ');
    head.push_str(&family);
    Some(head)
}

/// The family names (unquoted, generics included) of a `font` shorthand.
pub(super) fn shorthand_families(parts: &[&[rabbithole_css::Token]]) -> Option<Vec<String>> {
    use rabbithole_css::Token;
    let (_, i) = specified_font_head(parts)?;
    if i == usize::MAX {
        return Some(Vec::new());
    }
    specified_family(&parts[i..])?;
    let mut out = Vec::new();
    for item in rabbithole_style::values::split_commas(&parts[i..]) {
        match item.as_slice() {
            [[Token::String(s)]] => out.push(s.clone()),
            [[Token::Function(f), Token::Ident(n), Token::CloseParen]] if f.eq_ignore_ascii_case("generic") => out.push(format!("generic({n})")),
            words => out.push(words.iter().filter_map(|w| if let [Token::Ident(n)] = w { Some(n.as_str()) } else { None }).collect::<Vec<_>>().join(" ")),
        }
    }
    Some(out)
}

/// The part of a `font` value before the family, and where the family starts.
fn specified_font_head(parts: &[&[rabbithole_css::Token]]) -> Option<(String, usize)> {
    let (mut pre, _, size, i) = font_head_split(parts)?;
    if i == usize::MAX {
        return Some((size, i));
    }
    pre.push(size);
    Some((pre.join(" "), i))
}

/// A `font` value with its width replaced by `keyword` (None: `normal`).
pub(super) fn font_with_stretch(font: &str, keyword: Option<&str>) -> Option<String> {
    let tokens = rabbithole_css::Tokenizer::tokenize(font);
    let parts = rabbithole_style::values::components(&tokens);
    let (pre, stretch, size, i) = font_head_split(&parts)?;
    if i == usize::MAX {
        return None;
    }
    let mut words: Vec<String> = pre.into_iter().filter(|w| Some(w) != stretch.as_ref()).collect();
    words.extend(keyword.map(String::from));
    words.push(size);
    let family = specified_family(&parts[i..])?;
    words.push(family);
    Some(words.join(" "))
}

/// The pieces of a `font` value before the family: the keywords before the
/// size, the width among them, the size with its line height, and where the
/// family starts.
fn font_head_split(parts: &[&[rabbithole_css::Token]]) -> Option<(Vec<String>, Option<String>, String, usize)> {
    use rabbithole_css::Token;
    use rabbithole_style::values::{ident, number};
    let css = |c: &[Token]| super::tokens_to_css(c);
    if let [c] = parts {
        if ident(c).is_some_and(|k| matches!(k.as_str(), "caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar")) {
            return Some((Vec::new(), None, css(c), usize::MAX));
        }
    }
    let math = |c: &[Token]| matches!(c.first(), Some(Token::Function(f)) if rabbithole_style::color_calc::is_math_function(f));
    let (mut style, mut variant, mut weight, mut stretch): (Option<String>, Option<String>, Option<String>, Option<String>) = (None, None, None, None);
    let mut i = 0;
    let mut count = 0;
    while i < parts.len() && count < 4 {
        let c = parts[i];
        let kw = ident(c);
        match kw.as_deref() {
            Some("normal") => {}
            Some("italic") if style.is_none() => style = Some(css(c)),
            Some("oblique") if style.is_none() => {
                // (An optional angle follows.)
                let angle = parts.get(i + 1).filter(|a| matches!(a, [Token::Dimension(_, u)] if ["deg", "rad", "grad", "turn"].contains(&u.to_ascii_lowercase().as_str())) || (math(a) && rabbithole_style::props::angle(a).is_some()));
                match angle {
                    Some(a) => {
                        // (Only calculations clamp an angle out of range.)
                        if !math(a) && rabbithole_style::props::angle_degrees(a).is_some_and(|d| d.abs() > 90.0) {
                            return None;
                        }
                        style = Some(format!("{} {}", css(c), css(a)));
                        i += 1;
                    }
                    None => style = Some(css(c)),
                }
            }
            Some("small-caps") if variant.is_none() => variant = Some(css(c)),
            Some("bold" | "bolder" | "lighter") if weight.is_none() => weight = Some(css(c)),
            Some("ultra-condensed" | "extra-condensed" | "condensed" | "semi-condensed" | "semi-expanded" | "expanded" | "extra-expanded" | "ultra-expanded") if stretch.is_none() => stretch = Some(css(c)),
            None if weight.is_none() && (matches!(c, [Token::Number(..)]) || (math(c) && number(c).is_some())) => {
                let n = number(c)?;
                if !math(c) && !(1.0..=1000.0).contains(&n) {
                    return None;
                }
                weight = Some(css(c));
            }
            _ => break,
        }
        i += 1;
        count += 1;
    }
    // <font-size>
    let size = parts.get(i)?;
    let size_ok = match ident(size).as_deref() {
        Some(k) => matches!(k, "xx-small" | "x-small" | "small" | "medium" | "large" | "x-large" | "xx-large" | "xxx-large" | "larger" | "smaller"),
        None => match size {
            [Token::Dimension(v, _) | Token::Percentage(v)] => *v >= 0.0 && rabbithole_style::values::parse_length(size).is_some(),
            [Token::Number(v, _)] => *v == 0.0,
            _ => math(size),
        },
    };
    if !size_ok {
        return None;
    }
    let stretch_kw = stretch.clone();
    let head: Vec<String> = [style, variant, weight, stretch].into_iter().flatten().collect();
    let mut size_text = css(size);
    i += 1;
    if matches!(parts.get(i), Some([Token::Delim('/')])) {
        let lh = parts.get(i + 1)?;
        let ok = match ident(lh).as_deref() {
            Some("normal") => true,
            Some(_) => false,
            None => match lh {
                [Token::Dimension(v, _) | Token::Percentage(v)] => *v >= 0.0,
                [Token::Number(v, _)] => *v >= 0.0,
                _ => math(lh),
            },
        };
        if !ok {
            return None;
        }
        if ident(lh).is_none() {
            size_text = format!("{size_text} / {}", css(lh));
        }
        i += 2;
    }
    Some((head, stretch_kw, size_text, i))
}

const GENERIC: [&str; 13] = ["serif", "sans-serif", "cursive", "fantasy", "monospace", "system-ui", "math", "emoji", "fangsong",
    "ui-serif", "ui-sans-serif", "ui-monospace", "ui-rounded"];

pub(super) fn is_generic(name: &str) -> bool {
    GENERIC.contains(&name)
}

/// A family name as serialized: unquoted when it reads back as the same
/// identifiers (not a keyword or generic family), else a string.
pub(super) fn family_name_css(name: &str) -> String {
    // (A quoted generic keyword keeps its quotes in the computed list.)
    if name.len() >= 2 && name.starts_with('"') && name.ends_with('"') {
        return name.to_string();
    }
    let ident = |w: &str| {
        let b = w.as_bytes();
        let start = |c: u8| c.is_ascii_alphabetic() || c == b'_' || c >= 0x80;
        let rest = |c: u8| start(c) || c.is_ascii_digit() || c == b'-';
        match b {
            [] => false,
            [b'-', b'-', ..] => b[2..].iter().all(|&c| rest(c)),
            [b'-', c, ..] => start(*c) && b[2..].iter().all(|&c| rest(c)),
            [c, ..] => start(*c) && b[1..].iter().all(|&c| rest(c)),
        }
    };
    let words: Vec<&str> = name.split(' ').collect();
    let keyword = |w: &str| {
        let l = w.to_ascii_lowercase();
        matches!(l.as_str(), "inherit" | "initial" | "unset" | "default" | "revert" | "revert-layer" | "revert-rule")
    };
    let plain = words.iter().all(|w| ident(w) && !keyword(w)) && !(words.len() == 1 && GENERIC.contains(&words[0].to_ascii_lowercase().as_str()));
    if plain { name.to_string() } else { quoted(name) }
}

/// The computed `font-style`.
pub(super) fn style_css(s: &ComputedStyle) -> String {
    if !s.is_italic() {
        return "normal".into();
    }
    match s.rare.as_ref().and_then(|r| r.font_oblique()) {
        None => "italic".into(),
        Some(None) => "oblique".into(),
        Some(Some(a)) => format!("oblique {}deg", num(a)),
    }
}

/// Whether the font longhand `name` with `value`, declared after the `font`
/// shorthand, makes the shorthand impossible to serialize.
pub(super) fn blocks_shorthand(name: &str, value: &str) -> bool {
    let v = value.trim().to_ascii_lowercase();
    let reset = match name {
        "font-family" | "font-size" | "font-weight" | "font-style" | "line-height" => "",
        "font-stretch" | "font-width" => "*stretch",
        "font-variant" | "font-variant-caps" => "*caps",
        "font-size-adjust" => "none",
        "font-kerning" | "font-optical-sizing" => "auto",
        "font-variant-ligatures" | "font-variant-position" | "font-variant-numeric" | "font-variant-alternates"
        | "font-variant-east-asian" | "font-variant-emoji" | "font-feature-settings" | "font-variation-settings"
        | "font-language-override" => "normal",
        _ => return false,
    };
    if matches!(v.as_str(), "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "revert-rule") {
        return true;
    }
    match reset {
        "" => false,
        "*stretch" => {
            let percent = v.strip_suffix('%').and_then(|p| p.trim().parse::<f32>().ok());
            !(matches!(v.as_str(), "normal" | "ultra-condensed" | "extra-condensed" | "condensed" | "semi-condensed" | "semi-expanded" | "expanded" | "extra-expanded" | "ultra-expanded")
                || percent.is_some_and(|p| stretch_keyword(p).is_some()))
        }
        "*caps" => !matches!(v.as_str(), "normal" | "small-caps"),
        r => v != r,
    }
}

/// The `font-stretch` keyword of a width in percent, if it has one.
pub(super) fn stretch_keyword_of(percent: f32) -> Option<&'static str> {
    stretch_keyword(percent)
}
