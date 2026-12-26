//! CSSOM parsing and serialization of the `background` shorthand, its
//! longhands, and `box-shadow` (CSS Backgrounds 3 §2 and §7.2, CSS
//! Backgrounds 4 §2.9 for `border-area`).
//!
//! A `background` declaration is stored as its longhands (a comma list
//! each) and written back as the shorthand when they form one.
use super::{css_wide, specified_color, tokens_to_css};
use rabbithole_css::Token;
use rabbithole_style::values::{self, components, ident, is_ident, split_commas};

/// The longhands a `background` declaration sets, in the order they are
/// stored.
pub(super) const LONGHANDS: [&str; 9] = [
    "background-image", "background-position-x", "background-position-y", "background-size", "background-repeat",
    "background-attachment", "background-origin", "background-clip", "background-color",
];

pub(super) fn is_longhand_of_shorthand(name: &str) -> bool {
    LONGHANDS.contains(&name) || name == "background-position"
}

/// Properties this module validates and serializes (the color goes through
/// the shared color path).
pub(super) fn handles(name: &str) -> bool {
    name == "background" || name == "background-position" || name == "box-shadow" || LONGHANDS[..8].contains(&name)
}

fn substituted(tokens: &[Token]) -> bool {
    tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")))
}

fn wide_only(parts: &[&[Token]]) -> bool {
    matches!(parts, [c] if ident(c).is_some_and(|k| css_wide(&k)))
}

/// A length-percentage (not `auto`).
fn is_length(c: &[Token]) -> bool {
    !is_ident(c, "auto") && values::parse_length(c).is_some()
}

/// The specified serialization of a length-percentage.
fn length_text(name: &str, c: &[Token]) -> String {
    if let [Token::Number(n, _)] = c {
        if *n == 0.0 {
            return "0px".into();
        }
    }
    if matches!(c.first(), Some(Token::Function(_))) {
        if let Some(Some(text)) = rabbithole_style::specified_math::specified(name, c, &tokens_to_css) {
            return text;
        }
    }
    tokens_to_css(c)
}

fn non_negative(c: &[Token]) -> bool {
    !matches!(c, [Token::Dimension(v, _)] if *v < 0.0) && !matches!(c, [Token::Percentage(v)] if *v < 0.0)
}

enum Pos {
    Kw(String),
    Len(String),
}

fn pos_items(name: &str, layer: &[&[Token]]) -> Option<Vec<Pos>> {
    layer
        .iter()
        .map(|c| match ident(c) {
            Some(k) if matches!(k.as_str(), "left" | "right" | "top" | "bottom" | "center") => Some(Pos::Kw(k)),
            Some(_) => None,
            None if is_length(c) => Some(Pos::Len(length_text(name, c))),
            None => None,
        })
        .collect()
}

fn fits_x(k: &str) -> bool {
    matches!(k, "left" | "right" | "center")
}

fn fits_y(k: &str) -> bool {
    matches!(k, "top" | "bottom" | "center")
}

/// One `<position>` (CSS Backgrounds 3 §2.4) as its x and y parts.
fn position(layer: &[&[Token]]) -> Option<(String, String)> {
    let items = pos_items("background-position", layer)?;
    let ordered = |a: &str, b: &str| -> Option<bool> {
        if fits_x(a) && fits_y(b) { Some(false) } else if fits_x(b) && fits_y(a) { Some(true) } else { None }
    };
    match items.as_slice() {
        [Pos::Kw(k)] => Some(if fits_x(k) { (k.clone(), "center".into()) } else { ("center".into(), k.clone()) }),
        [Pos::Len(l)] => Some((l.clone(), "center".into())),
        [Pos::Kw(a), Pos::Kw(b)] => Some(if ordered(a, b)? { (b.clone(), a.clone()) } else { (a.clone(), b.clone()) }),
        [Pos::Kw(a), Pos::Len(l)] if fits_x(a) => Some((a.clone(), l.clone())),
        [Pos::Len(l), Pos::Kw(b)] if fits_y(b) => Some((l.clone(), b.clone())),
        [Pos::Len(a), Pos::Len(b)] => Some((a.clone(), b.clone())),
        _ if items.len() == 3 || items.len() == 4 => {
            let mut groups: Vec<(String, Option<String>)> = Vec::new();
            let mut i = 0;
            while i < items.len() {
                let Pos::Kw(k) = &items[i] else { return None };
                let mut offset = None;
                if let Some(Pos::Len(l)) = items.get(i + 1) {
                    if k == "center" {
                        return None;
                    }
                    offset = Some(l.clone());
                    i += 1;
                }
                groups.push((k.clone(), offset));
                i += 1;
            }
            let [a, b] = groups.as_slice() else { return None };
            let text = |g: &(String, Option<String>)| match &g.1 {
                Some(o) => format!("{} {}", g.0, o),
                None => g.0.clone(),
            };
            Some(if ordered(&a.0, &b.0)? { (text(b), text(a)) } else { (text(a), text(b)) })
        }
        _ => None,
    }
}

/// One `background-position-x` / `-y` item: `center | [left | right | x-start
/// | x-end]? <length-percentage>?` (the keywords of the other axis excluded).
fn position_axis(name: &str, layer: &[&[Token]]) -> Option<String> {
    let x = name.ends_with('x');
    let kw_ok = |k: &str| if x { matches!(k, "left" | "right" | "x-start" | "x-end") } else { matches!(k, "top" | "bottom" | "y-start" | "y-end") };
    let word = |c: &[Token]| ident(c);
    match layer {
        [c] => match word(c) {
            Some(k) if k == "center" || kw_ok(&k) => Some(k),
            Some(_) => None,
            None => is_length(c).then(|| length_text(name, c)),
        },
        [k, l] => {
            let k = word(k).filter(|k| kw_ok(k))?;
            is_length(l).then(|| format!("{} {}", k, length_text(name, l)))
        }
        _ => None,
    }
}

fn size(layer: &[&[Token]]) -> Option<String> {
    let one = |c: &[Token]| -> Option<String> {
        if is_ident(c, "auto") {
            Some("auto".into())
        } else if is_length(c) && non_negative(c) {
            Some(length_text("background-size", c))
        } else {
            None
        }
    };
    match layer {
        [c] if is_ident(c, "cover") || is_ident(c, "contain") => ident(c),
        [c] => {
            let a = one(c)?;
            Some(if a == "auto" { a } else { format!("{a} auto") })
        }
        [a, b] => {
            let (a, b) = (one(a)?, one(b)?);
            Some(if a == "auto" && b == "auto" { a } else { format!("{a} {b}") })
        }
        _ => None,
    }
}

fn repeat(layer: &[&[Token]]) -> Option<String> {
    let word = |c: &[Token]| ident(c).filter(|k| matches!(k.as_str(), "repeat" | "no-repeat" | "space" | "round"));
    match layer {
        [c] => ident(c).filter(|k| matches!(k.as_str(), "repeat-x" | "repeat-y" | "repeat" | "no-repeat" | "space" | "round")),
        [a, b] => {
            let (a, b) = (word(a)?, word(b)?);
            Some(match (a.as_str(), b.as_str()) {
                ("repeat", "no-repeat") => "repeat-x".into(),
                ("no-repeat", "repeat") => "repeat-y".into(),
                _ if a == b => a,
                _ => format!("{a} {b}"),
            })
        }
        _ => None,
    }
}

fn attachment(layer: &[&[Token]]) -> Option<String> {
    match layer {
        [c] => ident(c).filter(|k| matches!(k.as_str(), "scroll" | "fixed" | "local")),
        _ => None,
    }
}

fn visual_box(c: &[Token]) -> Option<String> {
    ident(c).filter(|k| matches!(k.as_str(), "border-box" | "padding-box" | "content-box"))
}

fn origin(layer: &[&[Token]]) -> Option<String> {
    match layer {
        [c] => visual_box(c),
        _ => None,
    }
}

fn clip(layer: &[&[Token]]) -> Option<String> {
    match layer {
        [c] => ident(c).filter(|k| matches!(k.as_str(), "text" | "border-area")).or_else(|| visual_box(c)),
        [a, b] => {
            let (a, b) = (ident(a)?, ident(b)?);
            matches!((a.as_str(), b.as_str()), ("text", "border-area") | ("border-area", "text")).then(|| "border-area text".into())
        }
        _ => None,
    }
}

/// One item of a layered longhand.
pub(super) fn item(name: &str, layer: &[&[Token]]) -> Option<String> {
    match name {
        "background-position" => position(layer).map(|(x, y)| format!("{x} {y}")),
        "background-position-x" | "background-position-y" => position_axis(name, layer),
        "background-size" => size(layer),
        "background-repeat" => repeat(layer),
        "background-attachment" => attachment(layer),
        "background-origin" => origin(layer),
        "background-clip" => clip(layer),
        _ => None,
    }
}

/// The specified value of a handled property: `None` when the caller keeps
/// the text as written (CSS-wide keywords, substitutions), `Some(None)` when
/// the value is invalid, else its canonical serialization.
pub(super) fn specified(name: &str, tokens: &[Token]) -> Option<Option<String>> {
    if !handles(name) {
        return None;
    }
    let parts = components(tokens);
    if wide_only(&parts) || substituted(tokens) {
        return None;
    }
    match name {
        // Images keep the serialization of the images module.
        "background-image" => {
            let image_function = rabbithole_style::props::background::deferred_image_function;
        let valid = split_commas(&parts).iter().all(|l| matches!(l.as_slice(), [c] if is_image(c) || image_function(c)));
            if valid { None } else { Some(None) }
        }
        "box-shadow" => Some(box_shadow(&parts)),
        "background" => Some(shorthand(&parts).map(|_| tokens_to_css(tokens))),
        _ => {
            let mut out = Vec::new();
            for layer in split_commas(&parts) {
                match item(name, &layer) {
                    Some(text) => out.push(text),
                    None => return Some(None),
                }
            }
            Some(Some(out.join(", ")))
        }
    }
}

// ----------------------------------------------------------- box-shadow

/// `box-shadow` serialized as the CSSOM does: the color first, the lengths
/// as given and `inset` last.
fn box_shadow(parts: &[&[Token]]) -> Option<String> {
    if let [c] = parts {
        if is_ident(c, "none") {
            return Some("none".into());
        }
    }
    // (Percentages, negative blurs and the like are the style crate's.)
    if !rabbithole_style::props::effects::shadow_valid("box-shadow", parts) {
        return None;
    }
    let mut out = Vec::new();
    for layer in split_commas(parts) {
        let mut color = None;
        let mut inset = false;
        let mut lens: Vec<String> = Vec::new();
        let mut prev_len = false;
        let mut lens_done = false;
        for c in &layer {
            if is_ident(c, "inset") {
                if inset {
                    return None;
                }
                inset = true;
            } else if let Some(text) = specified_color("color", c) {
                if color.is_some() {
                    return None;
                }
                color = Some(text);
            } else if is_length(c) {
                if lens_done || matches!(c, [Token::Number(n, _)] if *n != 0.0) {
                    return None;
                }
                lens.push(length_text("box-shadow", c));
                prev_len = true;
                continue;
            } else {
                return None;
            }
            if prev_len {
                lens_done = true;
                prev_len = false;
            }
        }
        if !(2..=4).contains(&lens.len()) {
            return None;
        }
        let mut text = Vec::new();
        text.extend(color);
        text.extend(lens);
        if inset {
            text.push("inset".into());
        }
        out.push(text.join(" "));
    }
    Some(out.join(", "))
}

// ------------------------------------------------------------ shorthand

/// The longhand lists of a `background` value.
struct Layers {
    image: Vec<String>,
    x: Vec<String>,
    y: Vec<String>,
    size: Vec<String>,
    repeat: Vec<String>,
    attachment: Vec<String>,
    origin: Vec<String>,
    clip: Vec<String>,
    color: String,
}

pub(super) fn is_image(c: &[Token]) -> bool {
    rabbithole_style::props::background::is_image(c)
}

pub(super) fn image_text(c: &[Token]) -> Option<String> {
    if let [Token::Url(u)] = c {
        return Some(format!("url({})", tokens_to_css(&[Token::String(u.clone())])));
    }
    super::specified_value("background-image", c)
}

fn shorthand(parts: &[&[Token]]) -> Option<Layers> {
    let layers = split_commas(parts);
    let last = layers.len() - 1;
    let mut out = Layers { image: vec![], x: vec![], y: vec![], size: vec![], repeat: vec![], attachment: vec![], origin: vec![], clip: vec![], color: "transparent".into() };
    let mut color: Option<String> = None;
    for (k, layer) in layers.iter().enumerate() {
        let mut image = None;
        let mut pos: Option<(String, String)> = None;
        let mut bg_size: Option<String> = None;
        let mut rep = None;
        let mut att = None;
        let mut boxes: Vec<String> = Vec::new();
        let mut clip_words: Vec<String> = Vec::new();
        let mut i = 0;
        while i < layer.len() {
            let c = layer[i];
            if is_image(c) {
                if image.is_some() {
                    return None;
                }
                image = Some(image_text(c)?);
                i += 1;
                continue;
            }
            if let Some(text) = specified_color("color", c) {
                if color.is_some() || k != last {
                    return None;
                }
                color = Some(text);
                i += 1;
                continue;
            }
            let word = ident(c);
            match word.as_deref() {
                Some("repeat-x" | "repeat-y" | "repeat" | "no-repeat" | "space" | "round") => {
                    if rep.is_some() {
                        return None;
                    }
                    let two = i + 1 < layer.len() && !matches!(word.as_deref(), Some("repeat-x" | "repeat-y"))
                        && ident(layer[i + 1]).is_some_and(|w| matches!(w.as_str(), "repeat" | "no-repeat" | "space" | "round"));
                    let end = if two { i + 2 } else { i + 1 };
                    rep = Some(repeat(&layer[i..end])?);
                    i = end;
                    continue;
                }
                Some("scroll" | "fixed" | "local") => {
                    if att.is_some() {
                        return None;
                    }
                    att = word.clone();
                    i += 1;
                    continue;
                }
                Some("border-box" | "padding-box" | "content-box") => {
                    if boxes.len() >= 2 {
                        return None;
                    }
                    boxes.push(word.clone().unwrap());
                    i += 1;
                    continue;
                }
                Some("text" | "border-area") => {
                    let w = word.clone().unwrap();
                    if clip_words.contains(&w) {
                        return None;
                    }
                    clip_words.push(w);
                    i += 1;
                    continue;
                }
                _ => {}
            }
            let positional = |c: &[Token]| ident(c).map_or_else(|| is_length(c), |k| matches!(k.as_str(), "left" | "right" | "top" | "bottom" | "center"));
            if positional(c) {
                if pos.is_some() {
                    return None;
                }
                let mut j = i;
                while j < layer.len() && j - i < 4 && positional(layer[j]) {
                    j += 1;
                }
                let mut end = j;
                let mut found = None;
                while end > i {
                    if let Some(p) = position(&layer[i..end]) {
                        found = Some(p);
                        break;
                    }
                    end -= 1;
                }
                pos = Some(found?);
                i = end;
                if i < layer.len() && matches!(layer[i], [Token::Delim('/')]) {
                    i += 1;
                    let mut j = i;
                    while j < layer.len() && j - i < 2 && (is_ident(layer[j], "auto") || is_ident(layer[j], "cover") || is_ident(layer[j], "contain") || is_length(layer[j])) {
                        j += 1;
                    }
                    bg_size = Some(size(&layer[i..j])?);
                    i = j;
                }
                continue;
            }
            return None;
        }
        out.image.push(image.unwrap_or_else(|| "none".into()));
        let (x, y) = pos.unwrap_or_else(|| ("0%".into(), "0%".into()));
        out.x.push(x);
        out.y.push(y);
        out.size.push(bg_size.unwrap_or_else(|| "auto".into()));
        out.repeat.push(rep.unwrap_or_else(|| "repeat".into()));
        out.attachment.push(att.unwrap_or_else(|| "scroll".into()));
        let clip_text = match clip_words.as_slice() {
            [] => None,
            [w] => Some(w.clone()),
            _ => Some("border-area text".to_string()),
        };
        let (o, c) = match (boxes.as_slice(), clip_text) {
            ([b], None) => (b.clone(), b.clone()),
            ([a, b], None) => (a.clone(), b.clone()),
            ([b], Some(t)) => (b.clone(), t),
            ([], Some(t)) => (if t.contains("border-area") { "border-box".into() } else { "padding-box".into() }, t),
            ([], None) => ("padding-box".into(), "border-box".into()),
            _ => return None,
        };
        out.origin.push(o);
        out.clip.push(c);
    }
    if let Some(c) = color {
        out.color = c;
    }
    Some(out)
}

/// The longhands a `background` or `background-position` value sets.
pub(super) fn expand(name: &str, value: &str) -> Option<Vec<(&'static str, String)>> {
    if name != "background" && name != "background-position" {
        return None;
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    let parts = components(&tokens);
    if wide_only(&parts) || substituted(&tokens) || parts.is_empty() {
        return None;
    }
    if name == "background-position" {
        let (mut xs, mut ys) = (Vec::new(), Vec::new());
        for layer in split_commas(&parts) {
            let (x, y) = position(&layer)?;
            xs.push(x);
            ys.push(y);
        }
        return Some(vec![("background-position-x", xs.join(", ")), ("background-position-y", ys.join(", "))]);
    }
    let l = shorthand(&parts)?;
    Some(vec![
        ("background-image", l.image.join(", ")),
        ("background-position-x", l.x.join(", ")),
        ("background-position-y", l.y.join(", ")),
        ("background-size", l.size.join(", ")),
        ("background-repeat", l.repeat.join(", ")),
        ("background-attachment", l.attachment.join(", ")),
        ("background-origin", l.origin.join(", ")),
        ("background-clip", l.clip.join(", ")),
        ("background-color", l.color),
    ])
}

/// The items of a longhand's comma list.
fn list(text: &str) -> Vec<String> {
    let tokens = rabbithole_css::Tokenizer::tokenize(text);
    let parts = components(&tokens);
    split_commas(&parts)
        .iter()
        .map(|layer| layer.iter().map(|c| tokens_to_css(c)).collect::<Vec<_>>().join(" "))
        .collect()
}

fn keywordish(t: &str) -> bool {
    t.split(' ').next().is_some_and(|w| matches!(w, "left" | "right" | "top" | "bottom" | "center" | "x-start" | "x-end" | "y-start" | "y-end"))
}

/// The `<position>` text of the two axes. An edge with an offset does not
/// combine with a bare length-percentage on the other axis, so that one is
/// anchored to its own default edge (CSS Backgrounds 3 section 2.4).
fn position_text(x: &str, y: &str) -> String {
    let edge = |t: &str| keywordish(t) && t.contains(' ');
    let x = if edge(y) && !keywordish(x) { format!("left {x}") } else { x.to_string() };
    let y = if edge(&x) && !keywordish(y) { format!("top {y}") } else { y.to_string() };
    format!("{x} {y}")
}

/// `background-position` from its two longhands.
pub(super) fn combine_position(x: &str, y: &str) -> Option<String> {
    let (xs, ys) = (list(x), list(y));
    if xs.len() != ys.len() || xs.is_empty() {
        return None;
    }
    Some(xs.iter().zip(&ys).map(|(x, y)| position_text(x, y)).collect::<Vec<_>>().join(", "))
}

/// `background` from its longhands (CSSOM: the initial values are left out;
/// the color goes last, in the final layer).
pub(super) fn combine(get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let mut values = Vec::new();
    for name in LONGHANDS {
        let v = get(name)?;
        if css_wide(&v) || v.contains("var(") {
            return None;
        }
        values.push(v);
    }
    let lists: Vec<Vec<String>> = values[..8].iter().map(|v| list(v)).collect();
    let n = lists[0].len();
    if n == 0 || lists.iter().any(|l| l.len() != n) {
        return None;
    }
    let color = &values[8];
    let mut layers = Vec::new();
    for i in 0..n {
        let [image, x, y, size, repeat, attachment, origin, clip] = std::array::from_fn(|k| lists[k][i].as_str());
        let mut parts: Vec<String> = Vec::new();
        if image != "none" {
            parts.push(image.into());
        }
        let position_initial = x == "0%" && y == "0%";
        if !position_initial || size != "auto" {
            let mut p = position_text(x, y);
            if size != "auto" {
                p.push_str(" / ");
                p.push_str(size);
            }
            parts.push(p);
        }
        if repeat != "repeat" && repeat != "repeat repeat" {
            parts.push(repeat.into());
        }
        if attachment != "scroll" {
            parts.push(attachment.into());
        }
        let keyword_clip = matches!(clip, "text" | "border-area" | "border-area text");
        if keyword_clip {
            let implied = if clip.contains("border-area") { "border-box" } else { "padding-box" };
            if origin != implied {
                parts.push(origin.into());
            }
            parts.push(clip.into());
        } else if origin == clip {
            parts.push(origin.into());
        } else if !(origin == "padding-box" && clip == "border-box") {
            parts.push(format!("{origin} {clip}"));
        }
        layers.push(parts);
    }
    let last = n - 1;
    if color != "transparent" {
        layers[last].push(color.clone());
    }
    Some(layers.into_iter().map(|p| if p.is_empty() { "none".to_string() } else { p.join(" ") }).collect::<Vec<_>>().join(", "))
}

// ------------------------------------------------------------- computed

fn repeat_css(r: (rabbithole_style::BackgroundRepeat, rabbithole_style::BackgroundRepeat)) -> String {
    use rabbithole_style::BackgroundRepeat as R;
    let word = |r: R| match r {
        R::Repeat => "repeat",
        R::NoRepeat => "no-repeat",
        R::Space => "space",
        R::Round => "round",
    };
    match r {
        (R::Repeat, R::NoRepeat) => "repeat-x".into(),
        (R::NoRepeat, R::Repeat) => "repeat-y".into(),
        (a, b) if a == b => word(a).into(),
        (a, b) => format!("{} {}", word(a), word(b)),
    }
}

/// The computed `background` shorthand from its computed longhands, every
/// value written out as other browsers do (CSSOM leaves its form open,
/// w3c/csswg-drafts#418): one layer per image, the color before the image of
/// the last one.
pub(super) fn computed_shorthand(get: &dyn Fn(&str) -> String) -> String {
    let [image, x, y, size, repeat, attachment, origin, clip] = std::array::from_fn(|i| list(&get(LONGHANDS[i])));
    let at = |values: &[String], i: usize| values.get(i % values.len().max(1)).cloned().unwrap_or_default();
    let layers: Vec<String> = (0..image.len()).map(|i| {
        let color = if i + 1 == image.len() { format!("{} ", get("background-color")) } else { String::new() };
        format!("{color}{} {} {} {} / {} {} {}", image[i], at(&repeat, i), at(&attachment, i),
            position_text(&at(&x, i), &at(&y, i)), at(&size, i), at(&origin, i), at(&clip, i))
    }).collect();
    layers.join(", ")
}

/// A computed layered longhand: the list as written, or the value of the
/// first layer (the initial value without one) when it has a single value.
pub(super) fn computed(s: &rabbithole_style::ComputedStyle, prop: &str) -> Option<String> {
    use rabbithole_style::{BackgroundSize, Length};
    let spec = s.background_spec.as_deref();
    let initial = rabbithole_style::BackgroundLayer::default();
    let first = s.background_layers.first().unwrap_or(&initial);
    let one = |l: &Length| super::position_css(l);
    let axis = |v: Option<&Vec<Length>>, single: Length| -> Vec<String> {
        match v {
            Some(v) => v.iter().map(one).collect(),
            None => vec![one(&single)],
        }
    };
    let text: Vec<String> = match prop {
        "background-blend-mode" => match spec.and_then(|b| b.blend.as_ref()) {
            Some(v) => v.iter().map(|m| super::keywords::BLEND_MODES.get(usize::from(*m)).copied().unwrap_or("normal").to_string()).collect(),
            None => vec!["normal".to_string()],
        },
        "background-attachment" => match spec.and_then(|b| b.attachment.as_ref()) {
            Some(v) => v.iter().map(|(fixed, local)| if *local { "local" } else if *fixed { "fixed" } else { "scroll" }.to_string()).collect(),
            None => vec![(if first.local { "local" } else if first.fixed { "fixed" } else { "scroll" }).to_string()],
        },
        "background-clip" => {
            let one_clip = |(b, text, area): (rabbithole_style::BoxArea, bool, bool)| match (text, area) {
                (true, true) => "border-area text".to_string(),
                (true, false) => "text".to_string(),
                (false, true) => "border-area".to_string(),
                _ => super::box_area_css(b).to_string(),
            };
            match spec.and_then(|b| b.clip.as_ref()) {
                Some(v) => v.iter().map(|c| one_clip(*c)).collect(),
                None => vec![one_clip((first.clip, first.clip_text, first.clip_border_area))],
            }
        }
        "background-origin" => match spec.and_then(|b| b.origin.as_ref()) {
            Some(v) => v.iter().map(|b| super::box_area_css(*b).to_string()).collect(),
            None => vec![super::box_area_css(first.origin).to_string()],
        },
        "background-repeat" => match spec.and_then(|b| b.repeat.as_ref()) {
            Some(v) => v.iter().map(|r| repeat_css(*r)).collect(),
            None => vec![repeat_css(first.repeat)],
        },
        "background-size" => {
            let size = |z: &BackgroundSize| match z {
                BackgroundSize::Cover => "cover".to_string(),
                BackgroundSize::Contain => "contain".to_string(),
                BackgroundSize::Auto => "auto".to_string(),
                BackgroundSize::Explicit(w, h) if w.is_auto() && h.is_auto() => "auto".to_string(),
                BackgroundSize::Explicit(w, h) => format!("{} {}", one(w), one(h)),
            };
            match spec.and_then(|b| b.size.as_ref()) {
                Some(v) => v.iter().map(size).collect(),
                None => vec![size(&first.size)],
            }
        }
        "background-position-x" => axis(spec.and_then(|b| b.pos_x.as_ref()), first.position.0),
        "background-position-y" => axis(spec.and_then(|b| b.pos_y.as_ref()), first.position.1),
        "background-position" => {
            let (x, y) = (axis(spec.and_then(|b| b.pos_x.as_ref()), first.position.0), axis(spec.and_then(|b| b.pos_y.as_ref()), first.position.1));
            (0..x.len().max(y.len())).map(|i| format!("{} {}", x[i % x.len()], y[i % y.len()])).collect()
        }
        _ => return None,
    };
    Some(text.join(", "))
}
