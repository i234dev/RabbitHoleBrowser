//! CSSOM parsing and serialization of the `mask` shorthand (CSS Masking 1
//! §7.1). Like `background`, a `mask` declaration is stored as its
//! longhands (the `mask-border` ones reset to their initial values) and
//! written back as the shorthand when they form one.

use super::{background, css_wide, tokens_to_css};
use rabbithole_css::Token;
use rabbithole_style::values::{components, ident, split_commas};

/// The layered longhands, then the `mask-border` ones the shorthand resets.
pub(super) const LONGHANDS: [&str; 14] = [
    "mask-image", "mask-position", "mask-size", "mask-repeat", "mask-origin", "mask-clip", "mask-composite", "mask-mode",
    "mask-border-source", "mask-border-slice", "mask-border-width", "mask-border-outset", "mask-border-repeat", "mask-border-mode",
];

const BORDER_INITIAL: [&str; 6] = ["none", "0", "auto", "0", "stretch", "alpha"];

fn substituted(tokens: &[Token]) -> bool {
    tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")))
}

#[derive(Default)]
struct Layer {
    image: Option<String>,
    position: Option<String>,
    size: Option<String>,
    repeat: Option<String>,
    boxes: Vec<String>,
    no_clip: bool,
    composite: Option<String>,
    mode: Option<String>,
}

fn box_word(word: &str) -> bool {
    matches!(word, "border-box" | "padding-box" | "content-box" | "fill-box" | "stroke-box" | "view-box")
}

fn positional(c: &[Token]) -> bool {
    match ident(c) {
        Some(k) => matches!(k.as_str(), "left" | "right" | "top" | "bottom" | "center"),
        None => background::item("background-position", &[c]).is_some(),
    }
}

/// `<mask-layer>`: each part at most once, in any order.
fn layer(comps: &[&[Token]]) -> Option<Layer> {
    let mut out = Layer::default();
    let mut i = 0;
    while i < comps.len() {
        let c = comps[i];
        let word = ident(c);
        if word.as_deref() == Some("none") || background::is_image(c) || matches!(c, [Token::Url(_)]) {
            let text = if word.as_deref() == Some("none") { "none".into() } else { background::image_text(c)? };
            if out.image.replace(text).is_some() {
                return None;
            }
            i += 1;
            continue;
        }
        if let Some(word) = word {
            let slot = match word.as_str() {
                "repeat-x" | "repeat-y" | "repeat" | "no-repeat" | "space" | "round" => {
                    if out.repeat.is_some() {
                        return None;
                    }
                    let pair = comps.get(i + 1).and_then(|n| ident(n)).is_some_and(|n| matches!(n.as_str(), "repeat" | "no-repeat" | "space" | "round"));
                    let end = if pair && !word.starts_with("repeat-") { i + 2 } else { i + 1 };
                    out.repeat = Some(background::item("background-repeat", &comps[i..end])?);
                    i = end;
                    continue;
                }
                "no-clip" => {
                    if out.no_clip {
                        return None;
                    }
                    out.no_clip = true;
                    i += 1;
                    continue;
                }
                w if box_word(w) => {
                    out.boxes.push(word);
                    i += 1;
                    continue;
                }
                "add" | "subtract" | "intersect" | "exclude" => &mut out.composite,
                "alpha" | "luminance" | "match-source" => &mut out.mode,
                "left" | "right" | "top" | "bottom" | "center" => {
                    i = position(comps, i, &mut out)?;
                    continue;
                }
                _ => return None,
            };
            if slot.replace(word).is_some() {
                return None;
            }
            i += 1;
            continue;
        }
        i = position(comps, i, &mut out)?;
    }
    if out.boxes.len() > if out.no_clip { 1 } else { 2 } {
        return None;
    }
    Some(out)
}

/// `<position> [ / <bg-size> ]?` from `comps[i..]`; the index after it.
fn position(comps: &[&[Token]], mut i: usize, out: &mut Layer) -> Option<usize> {
    if out.position.is_some() {
        return None;
    }
    let mut end = i;
    while end < comps.len() && end - i < 4 && positional(comps[end]) {
        end += 1;
    }
    // (No three-value form, unlike `background-position`.)
    if end - i == 3 {
        return None;
    }
    out.position = Some(background::item("background-position", &comps[i..end])?);
    i = end;
    if i < comps.len() && matches!(comps[i], [Token::Delim('/')]) {
        i += 1;
        let mut end = i;
        while end < comps.len() && end - i < 2 && background::item("background-size", &comps[i..=end]).is_some() {
            end += 1;
        }
        out.size = Some(background::item("background-size", &comps[i..end])?);
        i = end;
    }
    Some(i)
}

/// The longhand lists of a `mask` value, in [`LONGHANDS`] order.
fn lists(parts: &[&[Token]]) -> Option<Vec<String>> {
    let mut lists: [Vec<String>; 8] = Default::default();
    for comps in split_commas(parts) {
        if comps.is_empty() {
            return None;
        }
        let l = layer(&comps)?;
        let origin = l.boxes.first().cloned().unwrap_or_else(|| "border-box".into());
        let clip = if l.no_clip {
            "no-clip".into()
        } else {
            l.boxes.get(1).cloned().unwrap_or_else(|| origin.clone())
        };
        let values = [
            l.image.unwrap_or_else(|| "none".into()),
            l.position.unwrap_or_else(|| "0% 0%".into()),
            l.size.unwrap_or_else(|| "auto".into()),
            l.repeat.unwrap_or_else(|| "repeat".into()),
            origin,
            clip,
            l.composite.unwrap_or_else(|| "add".into()),
            l.mode.unwrap_or_else(|| "match-source".into()),
        ];
        for (list, value) in lists.iter_mut().zip(values) {
            list.push(value);
        }
    }
    let mut out: Vec<String> = lists.iter().map(|l| l.join(", ")).collect();
    out.extend(BORDER_INITIAL.map(String::from));
    Some(out)
}

/// The specified value of `mask`, as [`background::specified`].
pub(super) fn specified(name: &str, tokens: &[Token]) -> Option<Option<String>> {
    // (The layered longhands take the grammar of their background twins.)
    let twin = match name {
        "mask-position" => Some("background-position"),
        "mask-size" => Some("background-size"),
        "mask-repeat" => Some("background-repeat"),
        _ => None,
    };
    if twin.is_none() && name != "mask" {
        return None;
    }
    let parts = components(tokens);
    if matches!(parts.as_slice(), [c] if ident(c).is_some_and(|k| css_wide(&k))) || substituted(tokens) {
        return None;
    }
    if let Some(twin) = twin {
        // (`<position>` has no three-value form, unlike `<bg-position>`.)
        let three = |l: &[&[Token]]| twin == "background-position" && l.len() == 3;
        let items: Option<Vec<String>> = split_commas(&parts).iter()
            .map(|l| if three(l) { None } else { background::item(twin, l) }).collect();
        return Some(items.map(|i| i.join(", ")));
    }
    Some(lists(&parts).map(|_| tokens_to_css(tokens)))
}

/// The longhands a `mask` value sets.
pub(super) fn expand(name: &str, value: &str) -> Option<Vec<(&'static str, String)>> {
    if name != "mask" {
        return None;
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    let parts = components(&tokens);
    if parts.is_empty() || substituted(&tokens) || matches!(parts.as_slice(), [c] if ident(c).is_some_and(|k| css_wide(&k))) {
        return None;
    }
    Some(LONGHANDS.into_iter().zip(lists(&parts)?).collect())
}

fn items(text: &str) -> Vec<String> {
    let tokens = rabbithole_css::Tokenizer::tokenize(text);
    split_commas(&components(&tokens)).iter().map(|l| l.iter().map(|c| tokens_to_css(c)).collect::<Vec<_>>().join(" ")).collect()
}

/// The layers of `mask` from the eight layered longhands, the initial
/// values left out.
pub(super) fn serialize_layers(values: &[String]) -> Option<String> {
    let lists: Vec<Vec<String>> = values.iter().map(|v| items(v)).collect();
    let n = lists.first()?.len();
    if n == 0 || lists.len() != 8 || lists.iter().any(|l| l.len() != n) {
        return None;
    }
    let layers = (0..n).map(|i| {
        let [image, position, size, repeat, origin, clip, composite, mode] = std::array::from_fn(|k| lists[k][i].as_str());
        let mut parts: Vec<String> = Vec::new();
        if image != "none" {
            parts.push(image.into());
        }
        if (position != "0% 0%" && position != "left 0% top 0%") || size != "auto" {
            parts.push(if size == "auto" { position.into() } else { format!("{position} / {size}") });
        }
        if repeat != "repeat" {
            parts.push(repeat.into());
        }
        if origin != clip {
            if clip != "no-clip" || origin != "border-box" {
                parts.push(origin.into());
            }
            parts.push(clip.into());
        } else if origin != "border-box" {
            parts.push(origin.into());
        }
        if composite != "add" {
            parts.push(composite.into());
        }
        if mode != "match-source" {
            parts.push(mode.into());
        }
        if parts.is_empty() { "none".into() } else { parts.join(" ") }
    });
    Some(layers.collect::<Vec<_>>().join(", "))
}

/// `mask` from its longhands: nothing when `mask-border` is set apart.
pub(super) fn combine(get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let values: Vec<String> = LONGHANDS.into_iter().map(get).collect::<Option<_>>()?;
    if values.iter().any(|v| css_wide(v)) {
        return values.iter().all(|v| v == &values[0]).then(|| values[0].clone());
    }
    if values[8..].iter().zip(BORDER_INITIAL).any(|(v, initial)| v != initial) || values.iter().any(|v| v.contains("var(")) {
        return None;
    }
    serialize_layers(&values[..8])
}
