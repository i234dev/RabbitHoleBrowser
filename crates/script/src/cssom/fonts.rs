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

/// The computed value of `prop` when it is a font property.
pub(super) fn computed(s: &ComputedStyle, prop: &str, family: &dyn Fn() -> String) -> Option<String> {
    let none = FontFeatureProps::default();
    let f = s.font_features.as_deref().unwrap_or(&none);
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
            if *f != only_caps || !matches!(variant, "normal" | "small-caps") || s.font_size_adjust.is_some() || !s.font_variation_settings.is_empty() {
                return Some(String::new());
            }
            let Some(stretch) = stretch_keyword(s.font_stretch) else { return Some(String::new()) };
            let mut parts: Vec<String> = Vec::new();
            if s.is_italic() {
                parts.push("italic".into());
            }
            if variant != "normal" {
                parts.push(variant.into());
            }
            if s.font_weight != 400 {
                parts.push(s.font_weight.to_string());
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
