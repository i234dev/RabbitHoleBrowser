//! Keyword properties without layout or paint effects yet (scrollbar,
//! scroll snap, block-step, text-box, view transition names, SVG
//! rendering hints...). Their computed values are kept as canonical text
//! in the rare style group, only for elements that declare them, so that
//! getComputedStyle and animations see them.

use super::super::computed::{ComputedStyle, VerticalAlign};
use super::super::values;
use rabbithole_css::Token;
use std::rc::Rc;

/// One property: its name, whether it is inherited, and its initial
/// computed value.
struct Prop {
    name: &'static str,
    inherited: bool,
    initial: &'static str,
}

macro_rules! props {
    ($($i:literal $name:literal, $inh:literal, $init:literal;)*) => {
        const PROPS: &[Prop] = &[$(Prop { name: $name, inherited: $inh, initial: $init }),*];
        /// The index of `name` in [`PROPS`] (one `match`).
        fn index(name: &str) -> Option<u8> {
            match name {
                $($name => Some($i),)*
                _ => None,
            }
        }
    };
}

props! {
    0 "alignment-baseline", false, "baseline";
    1 "block-step-align", false, "auto";
    2 "block-step-insert", false, "margin-box";
    3 "block-step-round", false, "up";
    4 "block-step-size", false, "none";
    5 "buffered-rendering", false, "auto";
    6 "dominant-baseline", true, "auto";
    7 "field-sizing", false, "fixed";
    8 "font-variant-emoji", true, "normal";
    9 "hanging-punctuation", true, "none";
    10 "ime-mode", false, "auto";
    11 "initial-letter", false, "normal";
    12 "math-shift", true, "normal";
    13 "math-style", true, "normal";
    14 "mask-type", false, "luminance";
    15 "print-color-adjust", true, "economy";
    16 "ruby-align", true, "space-around";
    17 "scroll-snap-align", false, "none";
    18 "scroll-snap-stop", false, "normal";
    19 "scroll-snap-type", false, "none";
    20 "scrollbar-gutter", false, "auto";
    21 "scrollbar-width", false, "auto";
    22 "shape-rendering", true, "auto";
    23 "text-box-edge", true, "auto";
    24 "text-box-trim", false, "none";
    25 "text-decoration-skip", true, "auto";
    26 "text-group-align", false, "none";
    27 "text-rendering", true, "auto";
    28 "text-spacing-trim", true, "normal";
    29 "touch-action", false, "auto";
    30 "view-transition-class", false, "none";
    31 "view-transition-name", false, "none";
    32 "font-optical-sizing", true, "auto";
    33 "scrollbar-color", true, "auto";
    34 "text-autospace", true, "normal";
    35 "text-decoration-skip-spaces", false, "start end";
    36 "interactivity", true, "auto";
    37 "view-transition-group", false, "normal";
    38 "page", false, "auto";
    39 "baseline-source", false, "auto";
    40 "baseline-shift", false, "0px";
    // The percentage (or calc) a `vertical-align` shift was given as.
    41 "-rh-vertical-align-shift", false, "";
    42 "ruby-merge", true, "separate";
    43 "ruby-overhang", true, "auto";
    44 "scroll-initial-target", false, "none";
    45 "scroll-axis-lock", false, "auto";
    46 "scroll-marker-group", false, "none";
    47 "scroll-target-group", false, "none";
    48 "dynamic-range-limit", true, "no-limit";
    49 "color-scheme", true, "normal";
    50 "forced-color-adjust", true, "auto";
    51 "text-size-adjust", true, "auto";
}

/// The property a name stands for (aliases included).
fn canonical(name: &str) -> &str {
    match name {
        "color-adjust" | "-webkit-print-color-adjust" => "print-color-adjust",
        "-ms-touch-action" => "touch-action",
        "-webkit-text-size-adjust" | "-moz-text-size-adjust" | "-ms-text-size-adjust" => "text-size-adjust",
        _ => name,
    }
}

/// Is `name` one of these properties?
pub fn handles(name: &str) -> bool {
    name == "text-box" || index(canonical(name)).is_some()
}

/// Is `name` one of these properties, and inherited?
pub fn inherited(name: &str) -> bool {
    index(canonical(name)).is_some_and(|i| PROPS[i as usize].inherited)
}

fn one_of(c: &[Token], set: &[&str]) -> Option<String> {
    let k = values::ident(c)?;
    set.contains(&k.as_str()).then_some(k)
}

/// Keywords from `groups`, each group used at most once, in group order.
fn some_of(comps: &[&[Token]], groups: &[&[&str]]) -> Option<String> {
    let mut picked: Vec<Option<String>> = vec![None; groups.len()];
    if comps.is_empty() {
        return None;
    }
    for c in comps {
        let k = values::ident(c)?;
        let g = groups.iter().position(|g| g.contains(&k.as_str()))?;
        if picked[g].is_some() {
            return None;
        }
        picked[g] = Some(k);
    }
    Some(picked.into_iter().flatten().collect::<Vec<_>>().join(" "))
}

/// `touch-action`: `auto | none | manipulation | [ [ pan-x | pan-left |
/// pan-right ] || [ pan-y | pan-up | pan-down ] || pinch-zoom ]`, in canonical
/// order. The keywords `auto`, `none` and `manipulation` stand alone, and
/// `pan-x pan-y pinch-zoom` is what `manipulation` means, so it takes that
/// name.
pub fn touch_action(comps: &[&[Token]]) -> Option<String> {
    if let [a] = comps {
        if values::is_ident(a, "auto") || values::is_ident(a, "none") || values::is_ident(a, "manipulation") {
            return values::ident(a);
        }
    }
    let v = some_of(comps, &[&["pan-x", "pan-left", "pan-right"], &["pan-y", "pan-up", "pan-down"], &["pinch-zoom"]])?;
    Some(if v == "pan-x pan-y pinch-zoom" { "manipulation".into() } else { v })
}

fn single(comps: &[&[Token]], set: &[&str]) -> Option<String> {
    match comps {
        [c] => one_of(c, set),
        _ => None,
    }
}

/// `text-autospace`: `normal | auto | no-autospace | [ideograph-alpha ||
/// ideograph-numeric || punctuation] || [insert | replace]`, canonical order.
fn autospace(comps: &[&[Token]]) -> Option<String> {
    if let [c] = comps {
        if let Some(k) = one_of(c, &["normal", "auto", "no-autospace"]) {
            return Some(k);
        }
    }
    let (mut alpha, mut numeric, mut punct, mut mode) = (false, false, false, None);
    for c in comps {
        match values::ident(c)?.as_str() {
            "ideograph-alpha" if !alpha => alpha = true,
            "ideograph-numeric" if !numeric => numeric = true,
            "punctuation" if !punct => punct = true,
            k @ ("insert" | "replace") if mode.is_none() => mode = Some(k.to_string()),
            _ => return None,
        }
    }
    let mut out: Vec<String> = Vec::new();
    for (on, name) in [(alpha, "ideograph-alpha"), (numeric, "ideograph-numeric"), (punct, "punctuation")] {
        if on {
            out.push(name.into());
        }
    }
    out.extend(mode);
    (!out.is_empty()).then(|| out.join(" "))
}

/// `baseline-shift` (CSS Inline 3 section 4.2): `<length-percentage> | sub |
/// super | top | center | bottom`. A unitless number is invalid (CSS Inline
/// 3 does not take the SVG 1.1 form).
fn baseline_shift_text(comps: &[&[Token]], px: &dyn Fn(&[Token]) -> Option<f32>) -> Option<String> {
    let [c] = comps else { return None };
    if let Some(k) = one_of(c, &["sub", "super", "top", "center", "bottom"]) {
        return Some(k);
    }
    if let [Token::Percentage(p)] = c {
        return Some(format!("{}%", num_css(*p)));
    }
    Some(format!("{}px", num_css(px(c)?)))
}

/// The value of `baseline-shift`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BaselineShift {
    /// Raise in px.
    Length(f32),
    /// Raise in percent of the line-height of the element.
    Percent(f32),
    Sub,
    Super,
    Top,
    Center,
    Bottom,
}

impl BaselineShift {
    fn parse(text: &str) -> Option<BaselineShift> {
        Some(match text {
            "sub" => BaselineShift::Sub,
            "super" => BaselineShift::Super,
            "top" => BaselineShift::Top,
            "center" => BaselineShift::Center,
            "bottom" => BaselineShift::Bottom,
            _ => match text.strip_suffix('%') {
                Some(p) => BaselineShift::Percent(p.parse().ok()?),
                None => BaselineShift::Length(text.strip_suffix("px")?.parse().ok()?),
            },
        })
    }

    fn text(self) -> String {
        match self {
            BaselineShift::Sub => "sub".into(),
            BaselineShift::Super => "super".into(),
            BaselineShift::Top => "top".into(),
            BaselineShift::Center => "center".into(),
            BaselineShift::Bottom => "bottom".into(),
            BaselineShift::Percent(p) => format!("{}%", num_css(p)),
            BaselineShift::Length(v) => format!("{}px", num_css(v)),
        }
    }
}

/// The `baseline-shift` of a style that declares one other than `0px`.
pub fn baseline_shift(style: &ComputedStyle) -> Option<BaselineShift> {
    style.rare.as_ref()?;
    BaselineShift::parse(declared(style, "baseline-shift")?)
}

/// The size (in lines) and sink (a line number) of the `initial-letter` of a
/// style that declares one other than `normal` (CSS Inline 3 section 7.2: the
/// sink is the number given, one for `raise`, else the size rounded down).
pub fn initial_letter(style: &ComputedStyle) -> Option<(f32, u32)> {
    style.rare.as_ref()?;
    let mut parts = declared(style, "initial-letter")?.split(' ');
    let size: f32 = parts.next()?.parse().ok()?;
    let sink = match parts.next() {
        None | Some("drop") => size.floor().max(1.0) as u32,
        Some("raise") => 1,
        Some(n) => n.parse().ok()?,
    };
    Some((size, sink))
}

/// The parts of a `vertical-align` value (CSS Inline 3 §4.3): `[ first |
/// last ] || <'alignment-baseline'> || <'baseline-shift'>`. Initial parts
/// (`baseline`, a zero shift) are `None`.
pub struct VerticalAlignParts<'a> {
    pub source: Option<&'static str>,
    pub alignment: Option<String>,
    pub shift: Option<&'a [Token]>,
}

pub fn vertical_align_parts<'a>(comps: &[&'a [Token]]) -> Option<VerticalAlignParts<'a>> {
    let mut v = VerticalAlignParts { source: None, alignment: None, shift: None };
    let (mut has_alignment, mut has_shift) = (false, false);
    if comps.is_empty() || comps.len() > 3 {
        return None;
    }
    for &c in comps {
        let ident = values::ident(c);
        match ident.as_deref() {
            Some(k @ ("first" | "last")) if v.source.is_none() => v.source = Some(if k == "first" { "first" } else { "last" }),
            Some("baseline" | "text-bottom" | "alphabetic" | "ideographic" | "middle" | "central" | "mathematical" | "hanging" | "text-top") if !has_alignment => {
                has_alignment = true;
                v.alignment = ident.filter(|k| k != "baseline");
            }
            Some("sub" | "super" | "top" | "center" | "bottom") if !has_shift => {
                has_shift = true;
                v.shift = Some(c);
            }
            None if !has_shift && (matches!(c, [Token::Function(_), ..]) || values::parse_length(c).is_some_and(|l| !l.is_auto())) => {
                // A length or percentage (a math function included).
                let zero = match c {
                    [Token::Number(n, _)] if *n == 0.0 => true,
                    [Token::Dimension(v, _)] => *v == 0.0 && values::parse_length(c).is_some(),
                    _ => false,
                };
                has_shift = true;
                v.shift = (!zero).then_some(c);
            }
            _ => return None,
        }
    }
    Some(v)
}

/// The declared values `vertical-align` sets besides the alignment layout
/// reads: the `baseline-source`, `alignment-baseline` and `baseline-shift`
/// longhands (those not given are reset), and the text of a relative shift.
pub fn set_vertical_align_longhands(style: &mut ComputedStyle, source: Option<&str>, alignment: Option<&str>, shift: Option<String>, relative: Option<String>) {
    if style.rare.is_none() && source.is_none() && alignment.is_none() && shift.is_none() && relative.is_none() {
        return;
    }
    store(style, 39, source.map(Rc::from));
    store(style, 0, alignment.map(Rc::from));
    store(style, 40, shift.map(Rc::from));
    store(style, 41, relative.map(Rc::from));
}

/// The text of a `vertical-align` shift relative to the line height (the
/// computed value keeps the percentage), `None` when there is no percentage.
pub fn relative_shift_text(px: f32, percent: f32) -> Option<String> {
    let (p, v) = (num_css(percent), num_css(px.abs()));
    (p != "0").then(|| match v.as_str() {
        "0" => format!("{p}%"),
        _ if px < 0.0 => format!("calc({p}% - {v}px)"),
        _ => format!("calc({p}% + {v}px)"),
    })
}

/// The `(px, percent)` of a `vertical-align` shift that has a percentage.
pub fn relative_shift(style: &ComputedStyle) -> Option<(f32, f32)> {
    style.rare.as_ref()?;
    let text = declared(style, "-rh-vertical-align-shift")?;
    let Some(sum) = text.strip_prefix("calc(").and_then(|t| t.strip_suffix("px)")) else {
        return Some((0.0, text.strip_suffix('%')?.parse().ok()?));
    };
    let (percent, rest) = sum.split_once("% ")?;
    let (sign, px) = rest.split_once(' ')?;
    let px: f32 = px.parse().ok()?;
    Some((if sign == "-" { -px } else { px }, percent.parse().ok()?))
}

/// Set an animated `vertical-align`: `value` (whose length is the pixel part
/// of the shift) plus `percent` of the line height. The shorthand sets the
/// shift, so an earlier `baseline-shift` goes with a length.
pub fn set_animated_vertical_align(style: &mut ComputedStyle, value: VerticalAlign, percent: f32) {
    let px = match value {
        VerticalAlign::Length(v) => v,
        _ => 0.0,
    };
    style.vertical_align = match value {
        VerticalAlign::Length(_) if percent != 0.0 => VerticalAlign::Length(px + style.line_height_px() * percent / 100.0),
        other => other,
    };
    if style.rare.is_none() && percent == 0.0 {
        return;
    }
    if matches!(value, VerticalAlign::Length(_) | VerticalAlign::Baseline) {
        store(style, 40, None);
    }
    store(style, 41, relative_shift_text(px, percent).map(Rc::from));
}

/// `inherit` and `initial` of `vertical-align`.
pub fn copy_vertical_align_longhands(from: &ComputedStyle, to: &mut ComputedStyle) {
    for name in ["baseline-source", "alignment-baseline", "baseline-shift", "-rh-vertical-align-shift"] {
        copy(name, from, to);
    }
}

/// Set the `baseline-shift` of a style (animations).
pub fn set_baseline_shift(style: &mut ComputedStyle, v: BaselineShift) {
    store(style, 40, Some(Rc::from(v.text())));
}

/// The canonical text of a specified value of one of these properties:
/// `None` when `name` is not one of them, `Some(None)` when the value is
/// invalid.
pub fn specified_checked(name: &str, comps: &[&[Token]]) -> Option<Option<String>> {
    if name == "text-box" {
        return Some(text_box(comps, &|_| None).map(|(trim, edge)| text_box_text(&trim, &edge)));
    }
    let name = canonical(name);
    index(name)?;
    Some(parse(name, comps, &|_| None))
}

fn custom_ident(c: &[Token]) -> Option<String> {
    match c {
        [Token::Ident(s)] if !matches!(s.to_ascii_lowercase().as_str(), "initial" | "inherit" | "unset" | "default" | "revert" | "revert-layer") => Some(rabbithole_css::media::escape_ident(s)),
        _ => None,
    }
}

/// A color as its computed text (`currentcolor` stays as written when the
/// current color is not known).
fn color_text(c: &[Token]) -> Option<String> {
    let c = match values::parse_color_component(c)? {
        values::ColorValue::Color(c) => c,
        v @ values::ColorValue::CurrentColor => match values::resolve_current(v) {
            Some(c) => c,
            None => return Some("currentcolor".into()),
        },
    };
    Some(if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        let alpha = f32::from(c.a) / 255.0;
        let short = (alpha * 100.0).round() / 100.0;
        let a = if (short * 255.0).round() as u8 == c.a { short } else { (alpha * 1000.0).round() / 1000.0 };
        format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, a)
    })
}

fn number(c: &[Token]) -> Option<f32> {
    values::number(c)
}

fn num_css(v: f32) -> String {
    let r = (v * 1e6).round() / 1e6;
    if r == r.trunc() { format!("{}", r as i64) } else { format!("{r}") }
}

/// The computed value of `name` for the declared components, or `None`
/// when they are invalid.
fn parse(name: &str, comps: &[&[Token]], px: &dyn Fn(&[Token]) -> Option<f32>) -> Option<String> {
    Some(match name {
        "alignment-baseline" => single(comps, &["baseline", "text-bottom", "alphabetic", "ideographic", "middle", "central", "mathematical", "hanging", "text-top"])?,
        "block-step-align" => single(comps, &["auto", "center", "start", "end"])?,
        "block-step-insert" => single(comps, &["margin-box", "padding-box", "content-box"])?,
        "block-step-round" => single(comps, &["up", "down", "nearest"])?,
        "block-step-size" => match comps {
            [c] if values::is_ident(c, "none") => "none".into(),
            [c] => {
                let v = px(c)?;
                if v < 0.0 { return None; }
                format!("{}px", num_css(v))
            }
            _ => return None,
        },
        "buffered-rendering" => single(comps, &["auto", "dynamic", "static"])?,
        "baseline-source" => single(comps, &["auto", "first", "last"])?,
        "baseline-shift" => baseline_shift_text(comps, px)?,
        "dynamic-range-limit" => super::dynamic_range::computed(comps)?,
        "dominant-baseline" => single(comps, &["auto", "text-bottom", "alphabetic", "ideographic", "middle", "central", "mathematical", "hanging", "text-top"])?,
        "field-sizing" => single(comps, &["fixed", "content"])?,
        "text-decoration-skip-spaces" => match comps {
            [c] => one_of(c, &["none", "all", "start", "end"])?,
            [a, b] => match (values::ident(a)?.as_str(), values::ident(b)?.as_str()) {
                ("start", "end") | ("end", "start") => "start end".into(),
                _ => return None,
            },
            _ => return None,
        },
        "interactivity" => single(comps, &["auto", "inert"])?,
        "font-variant-emoji" => single(comps, &["normal", "text", "emoji", "unicode"])?,
        "font-optical-sizing" => single(comps, &["auto", "none"])?,
        "hanging-punctuation" => match comps {
            [c] if values::is_ident(c, "none") => "none".into(),
            _ => some_of(comps, &[&["first"], &["force-end", "allow-end"], &["last"]])?,
        },
        "ime-mode" => single(comps, &["auto", "normal", "active", "inactive", "disabled"])?,
        "initial-letter" => match comps {
            [c] if values::is_ident(c, "normal") => "normal".into(),
            [n] => {
                let v = number(n)?;
                if v < 1.0 { return None; }
                num_css(v)
            }
            [n, m] => {
                // (`<number> && [ drop | raise ]` takes its parts in either order.)
                let (n, m) = if values::ident(n).is_some() { (m, n) } else { (n, m) };
                let v = number(n)?;
                if v < 1.0 { return None; }
                match values::ident(m).as_deref() {
                    Some(k @ ("drop" | "raise")) => format!("{} {k}", num_css(v)),
                    Some(_) => return None,
                    None => {
                        let s = values::integer_at_least(m, 1.0)?;
                        format!("{} {}", num_css(v), s as u32)
                    }
                }
            }
            _ => return None,
        },
        "math-shift" | "math-style" => single(comps, &["normal", "compact"])?,
        "mask-type" => single(comps, &["luminance", "alpha"])?,
        "print-color-adjust" => single(comps, &["economy", "exact"])?,
        "ruby-align" => single(comps, &["start", "center", "space-between", "space-around"])?,
        "ruby-merge" => single(comps, &["separate", "merge", "auto"])?,
        // (`none` is the older name of `spaces`.)
        "ruby-overhang" => single(comps, &["auto", "spaces", "none"]).map(|k| if k == "none" { "spaces".into() } else { k })?,
        "scroll-axis-lock" => single(comps, &["auto", "none"])?,
        // `none | [ before | after ] [ links | tabs ]?` (CSS Overflow 5 §3.1).
        "scroll-marker-group" => match comps {
            [a] => one_of(a, &["none", "before", "after"])?,
            [a, b] => format!("{} {}", one_of(a, &["before", "after"])?, one_of(b, &["links", "tabs"])?),
            _ => return None,
        },
        "scroll-target-group" => single(comps, &["none", "auto"])?,
        "scroll-snap-align" => match comps {
            [a] => one_of(a, &["none", "start", "end", "center"])?,
            [a, b] => {
                let (a, b) = (one_of(a, &["none", "start", "end", "center"])?, one_of(b, &["none", "start", "end", "center"])?);
                if a == b { a } else { format!("{a} {b}") }
            }
            _ => return None,
        },
        "scroll-initial-target" => single(comps, &["none", "nearest"])?,
        "scroll-snap-stop" => single(comps, &["normal", "always", "before"])?,
        "scroll-snap-type" => match comps {
            [a] if values::is_ident(a, "none") => "none".into(),
            [a] => one_of(a, &["x", "y", "block", "inline", "both", "pair"])?,
            [a, b] => {
                let axis = one_of(a, &["x", "y", "block", "inline", "both", "pair"])?;
                match one_of(b, &["mandatory", "proximity"])?.as_str() {
                    "proximity" => axis,
                    s => format!("{axis} {s}"),
                }
            }
            _ => return None,
        },
        "scrollbar-gutter" => match comps {
            [a] if values::is_ident(a, "auto") => "auto".into(),
            [a] if values::is_ident(a, "stable") => "stable".into(),
            [a, b] if (values::is_ident(a, "stable") && values::is_ident(b, "both-edges")) || (values::is_ident(b, "stable") && values::is_ident(a, "both-edges")) => "stable both-edges".into(),
            _ => return None,
        },
        "scrollbar-color" => match comps {
            [a] if values::is_ident(a, "auto") => "auto".into(),
            [a, b] => format!("{} {}", color_text(a)?, color_text(b)?),
            _ => return None,
        },
        "scrollbar-width" => single(comps, &["auto", "thin", "none"])?,
        "shape-rendering" => single(comps, &["auto", "optimizespeed", "crispedges", "geometricprecision"])?,
        "color-scheme" => {
            let tokens: Vec<Token> = comps.iter().flat_map(|c| c.iter().cloned().chain([Token::Whitespace])).collect();
            if super::grammar::valid(name, &tokens) != Some(true) { return None; }
            super::grammar::serialization(name, &tokens, &|c| match c { [Token::Ident(k)] => rabbithole_css::media::escape_ident(k), _ => String::new() })?
        }
        "forced-color-adjust" => single(comps, &["auto", "none", "preserve-parent-color"])?,
        // (Text is never inflated here: the value only computes. `none` is 100%.)
        "text-size-adjust" => match comps {
            [c] if values::is_ident(c, "auto") => "auto".into(),
            [c] if values::is_ident(c, "none") => "100%".into(),
            [[Token::Percentage(p)]] if *p >= 0.0 => format!("{}%", num_css(*p)),
            [c @ [Token::Function(_), ..]] => format!("{}%", num_css(values::calc_percentage(c)?.max(0.0) as f32)),
            _ => return None,
        },
        "text-box-edge" => match comps {
            [a] if values::is_ident(a, "auto") => "auto".into(),
            [a] => one_of(a, &["text", "cap", "ex", "ideographic", "ideographic-ink", "alphabetic"])?,
            [a, b] => {
                let over = one_of(a, &["text", "cap", "ex", "ideographic", "ideographic-ink"])?;
                let under = one_of(b, &["text", "alphabetic", "ideographic", "ideographic-ink"])?;
                text_edge_text(&over, &under)
            }
            _ => return None,
        },
        "text-autospace" => autospace(comps)?,
        "text-box-trim" => single(comps, &["none", "trim-start", "trim-end", "trim-both"])?,
        "text-decoration-skip" => single(comps, &["none", "auto"])?,
        "text-group-align" => single(comps, &["none", "start", "end", "left", "right", "center"])?,
        "text-rendering" => single(comps, &["auto", "optimizespeed", "optimizelegibility", "geometricprecision"])?,
        "text-spacing-trim" => single(comps, &["normal", "space-all", "space-first", "trim-start", "trim-both", "trim-all", "auto"])?,
        "touch-action" => touch_action(comps)?,
        "page" => match comps {
            [a] if values::is_ident(a, "auto") => "auto".into(),
            [a] => custom_ident(a)?,
            _ => return None,
        },
        "view-transition-name" => match comps {
            [a] if values::is_ident(a, "none") || values::is_ident(a, "auto") || values::is_ident(a, "match-element") => values::ident(a)?,
            [a] => custom_ident(a)?,
            _ => return None,
        },
        "view-transition-group" => match comps {
            [a] if values::is_ident(a, "normal") || values::is_ident(a, "contain") || values::is_ident(a, "nearest") => values::ident(a)?,
            [a] => custom_ident(a)?,
            _ => return None,
        },
        "view-transition-class" => match comps {
            [a] if values::is_ident(a, "none") => "none".into(),
            _ => {
                let mut out = Vec::new();
                for c in comps {
                    if values::is_ident(c, "none") { return None; }
                    out.push(custom_ident(c)?);
                }
                out.join(" ")
            }
        },
        _ => return None,
    })
}

fn list(style: &ComputedStyle, inherited: bool) -> Option<&[(u8, Rc<str>)]> {
    let r = style.rare.as_ref()?;
    if inherited { r.more.as_ref().map(|m| &m.keywords[..]) } else { r.own.as_ref().map(|o| &o.keywords[..]) }
}

fn store(style: &mut ComputedStyle, i: u8, value: Option<Rc<str>>) {
    let p = &PROPS[i as usize];
    let value = value.filter(|v| **v != *p.initial);
    if value.is_none() && list(style, p.inherited).is_none_or(|l| l.iter().all(|(j, _)| *j != i)) {
        return;
    }
    let edit = |l: &mut Vec<(u8, Rc<str>)>| {
        l.retain(|(j, _)| *j != i);
        if let Some(v) = value {
            l.push((i, v));
        }
    };
    if p.inherited {
        style.rare_mut().set_more(|m| edit(&mut m.keywords));
    } else {
        style.rare_mut().set_own(|o| edit(&mut o.keywords));
    }
}

/// Is the (computed) `text-autospace` one that spaces anything out?
pub fn autospace_on(style: &ComputedStyle) -> bool {
    computed(style, "text-autospace").is_none_or(|v| v != "no-autospace")
}

/// The canonical specified value of `name`, or `None` when invalid.
pub fn specified(name: &str, comps: &[&[Token]]) -> Option<String> {
    let name = canonical(name);
    if name == "scrollbar-color" {
        // A named color keeps its name when specified; the computed value is rgb().
        if let [a, b] = comps {
            let keep = |c: &[Token]| values::ident(c).filter(|k| !k.eq_ignore_ascii_case("currentcolor") && !values::is_ident(c, "auto") && matches!(values::parse_color_component(c), Some(values::ColorValue::Color(_)))).map(|k| k.to_ascii_lowercase());
            parse(name, comps, &|_| None)?;
            return Some(format!("{} {}", keep(a).map_or_else(|| color_text(a), Some)?, keep(b).map_or_else(|| color_text(b), Some)?));
        }
    }
    parse(name, comps, &|_| None)
}

rabbithole_tls::thread_local! {
    static INITIAL_TARGET_SEEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether some element was styled `scroll-initial-target: nearest` since
/// the last call.
pub fn take_initial_target_seen() -> bool {
    INITIAL_TARGET_SEEN.with(|c| c.replace(false))
}

/// Apply a declaration of one of these properties. Returns false for
/// other properties.
pub fn apply(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, px: &dyn Fn(&[Token]) -> Option<f32>) -> bool {
    if name == "text-box" {
        // `normal | [ <'text-box-trim'> || <'text-box-edge'> ]`
        let (trim, edge) = match text_box(comps, px) {
            Some(v) => v,
            None => return true,
        };
        store(style, 23, Some(Rc::from(edge)));
        store(style, 24, Some(Rc::from(trim)));
        return true;
    }
    let name = canonical(name);
    let Some(i) = index(name) else { return false };
    if let Some(mut v) = parse(name, comps, px) {
        if name == "scroll-initial-target" && v == "nearest" {
            INITIAL_TARGET_SEEN.with(|c| c.set(true));
        }
        // (The computed value names the marker mode.)
        if name == "scroll-marker-group" && (v == "before" || v == "after") {
            v.push_str(" links");
        }
        store(style, i, Some(Rc::from(v)));
    }
    true
}

/// Are the declared components a valid value of `name`? `None` for other
/// properties.
pub fn valid(name: &str, comps: &[&[Token]], px: &dyn Fn(&[Token]) -> Option<f32>) -> Option<bool> {
    if name == "text-box" {
        return Some(text_box(comps, px).is_some());
    }
    let name = canonical(name);
    index(name)?;
    Some(parse(name, comps, px).is_some())
}

/// The shortest text of a two-value `<text-edge>` (CSS Inline 3 §6.2): a
/// `text` under edge after `cap` or `ex`, and equal edges, are left out;
/// `text alphabetic` is `alphabetic`. (A lone `ideographic` stands for two
/// ideographic edges, so `ideographic text` keeps its `text`.)
fn text_edge_text(over: &str, under: &str) -> String {
    if (under == "text" && !over.starts_with("ideographic")) || over == under {
        over.to_string()
    } else if over == "text" && under == "alphabetic" {
        "alphabetic".to_string()
    } else {
        format!("{over} {under}")
    }
}

/// The `text-box` shorthand text of its longhands (CSS Inline 3 §6.3):
/// `normal` for both initial, a lone `<text-box-trim>` for the initial
/// edge, a lone `<text-edge>` for `trim-both`.
pub fn text_box_text(trim: &str, edge: &str) -> String {
    if edge == "auto" {
        if trim == "none" { "normal".to_string() } else { trim.to_string() }
    } else if trim == "trim-both" {
        edge.to_string()
    } else {
        format!("{trim} {edge}")
    }
}

/// The longhands of the `text-box` shorthand: (trim, edge).
fn text_box(comps: &[&[Token]], px: &dyn Fn(&[Token]) -> Option<f32>) -> Option<(String, String)> {
    if let [c] = comps {
        if values::is_ident(c, "normal") {
            return Some(("none".into(), "auto".into()));
        }
    }
    let mut trim = None;
    let mut trim_at = 0;
    let mut edge: Vec<&[Token]> = Vec::new();
    for (at, c) in comps.iter().enumerate() {
        if let Some(k) = values::ident(c).filter(|k| ["none", "trim-start", "trim-end", "trim-both"].contains(&k.as_str())) {
            if trim.is_some() {
                return None;
            }
            trim = Some(k);
            trim_at = at;
        } else {
            edge.push(c);
        }
    }
    // The two parts are `||` components: the edge's keywords stay together.
    if trim.is_some() && trim_at != 0 && trim_at + 1 != comps.len() {
        return None;
    }
    if edge.is_empty() && trim.is_none() {
        return None;
    }
    let edge = if edge.is_empty() { "auto".to_string() } else { parse("text-box-edge", &edge, px)? };
    Some((trim.unwrap_or_else(|| "trim-both".into()), edge))
}

/// The (trim, edge) longhand values of a `text-box` value, canonical.
pub fn text_box_values(comps: &[&[Token]]) -> Option<(String, String)> {
    text_box(comps, &|_| None)
}

/// Reset `name` to its initial value (the `font` shorthand resets some).
pub fn reset(name: &str, style: &mut ComputedStyle) {
    if let Some(i) = index(canonical(name)) {
        store(style, i, None);
    }
}

/// Copy the computed value of `name` (`inherit`, `initial`, animations).
/// Returns false for other properties.
pub fn copy(name: &str, from: &ComputedStyle, to: &mut ComputedStyle) -> bool {
    if name == "text-box" {
        copy("text-box-trim", from, to);
        copy("text-box-edge", from, to);
        return true;
    }
    let Some(i) = index(canonical(name)) else { return false };
    let inherited = PROPS[i as usize].inherited;
    let v = list(from, inherited).and_then(|l| l.iter().find(|(j, _)| *j == i)).map(|(_, v)| v.clone());
    store(to, i, v);
    true
}

/// The canonical text of `comps` as a value of the view transition property
/// `name` (these properties' grammars are strict): `Some(None)` when it is
/// invalid, `None` for other properties.
pub fn view_transition_value(name: &str, comps: &[&[Token]]) -> Option<Option<String>> {
    matches!(name, "view-transition-name" | "view-transition-class" | "view-transition-group").then(|| parse(name, comps, &|_| None))
}

/// Whether `view-transition-name` is not `none`, without building the text.
pub fn has_view_transition_name(style: &ComputedStyle) -> bool {
    index("view-transition-name").is_some_and(|i| list(style, PROPS[i as usize].inherited).is_some_and(|l| l.iter().any(|(j, _)| *j == i)))
}

/// The computed value of `name`, or `None` for other properties.
pub fn computed(style: &ComputedStyle, name: &str) -> Option<String> {
    if name == "text-box" {
        return Some(text_box_text(&computed(style, "text-box-trim")?, &computed(style, "text-box-edge")?));
    }
    let i = index(canonical(name))?;
    let p = &PROPS[i as usize];
    Some(list(style, p.inherited).and_then(|l| l.iter().find(|(j, _)| *j == i)).map_or_else(|| p.initial.to_string(), |(_, v)| v.to_string()))
}

/// The computed value of `name` when the element declares a value other
/// than the initial one (no allocation), `None` otherwise.
pub fn declared<'a>(style: &'a ComputedStyle, name: &str) -> Option<&'a str> {
    let i = index(canonical(name))?;
    list(style, PROPS[i as usize].inherited).and_then(|l| l.iter().find(|(j, _)| *j == i)).map(|(_, v)| &**v)
}

/// The names of these properties.
pub fn names() -> impl Iterator<Item = &'static str> {
    PROPS.iter().map(|p| p.name)
}
