//! Specified values of the text properties whose keywords and lengths the
//! CSSOM validates itself, in their canonical serialization.
use super::tokens_to_css;
use rabbithole_css::Token;
use rabbithole_style::props::text;
use rabbithole_style::values;

/// Properties handled here.
pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "text-transform" | "word-break" | "overflow-wrap" | "word-wrap" | "line-break" | "hyphens" | "text-justify" | "text-align-last"
            | "hyphenate-character" | "text-indent" | "tab-size" | "letter-spacing" | "word-spacing" | "text-align"
            | "text-autospace" | "text-spacing-trim" | "hanging-punctuation" | "text-group-align" | "interpolate-size"
            | "text-box" | "text-box-edge" | "text-box-trim" | "baseline-source" | "initial-letter" | "baseline-shift" | "alignment-baseline" | "dominant-baseline"
            | "vertical-align" | "ruby-align" | "ruby-merge" | "ruby-overhang" | "ruby-position"
            | "text-overflow" | "line-clamp" | "max-lines" | "continue" | "block-ellipsis"
    )
}

fn substituted(tokens: &[Token]) -> bool {
    tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")))
}

/// The canonical text of `max-lines`.
pub(super) fn max_lines_text(count: Option<u32>, auto: bool) -> String {
    match count {
        Some(n) if auto => format!("{n} auto"),
        Some(n) => n.to_string(),
        None if auto => "auto".into(),
        None => "none".into(),
    }
}

/// The canonical text of a specified `line-clamp`: the line count, then the
/// block ellipsis when it is not the default (kept between a count and
/// `auto`), then `auto`; without a count `auto` comes first.
fn line_clamp(parts: &[&[Token]]) -> Option<String> {
    let v = text::line_clamp_value(parts)?;
    if v.none {
        return Some("none".into());
    }
    let written = parts.iter().find(|c| !(values::integer_at_least(c, 1.0).is_some() || values::is_ident(c, "auto") || values::is_ident(c, "-webkit-legacy")));
    let ellipsis = written.map(|c| tokens_to_css(c)).filter(|t| !(t.eq_ignore_ascii_case("ellipsis") && !(v.count.is_some() && v.auto)));
    let mut out = Vec::new();
    match v.count {
        Some(n) => {
            out.push(n.to_string());
            out.extend(ellipsis);
            if v.auto {
                out.push("auto".into());
            }
        }
        None => {
            out.push("auto".into());
            out.extend(ellipsis);
        }
    }
    if v.legacy {
        out.push("-webkit-legacy".into());
    }
    Some(out.join(" "))
}

fn css_wide(k: &str) -> bool {
    matches!(k, "inherit" | "initial" | "unset" | "revert" | "revert-layer" | "revert-rule")
}

fn keyword(parts: &[&[Token]], set: &[&str]) -> Option<String> {
    let [c] = parts else { return None };
    let k = values::ident(c)?;
    set.contains(&k.as_str()).then_some(k)
}

/// `normal | break-word | anywhere | break-spaces`, or `break-spaces` with
/// one of the overflow keywords (either order; kept in a canonical order).
fn overflow_wrap(parts: &[&[Token]]) -> Option<String> {
    match parts {
        [_] => keyword(parts, &["normal", "break-word", "anywhere", "break-spaces"]),
        [a, b] => {
            let (a, b) = (values::ident(a)?, values::ident(b)?);
            let (overflow, spaces) = if b == "break-spaces" { (a, b) } else { (b, a) };
            (spaces == "break-spaces" && matches!(overflow.as_str(), "break-word" | "anywhere" | "break-overflow")).then(|| format!("{overflow} {spaces}"))
        }
        _ => None,
    }
}

/// A `<length>` (unitless zero allowed) or a percentage, as text.
fn length(c: &[Token], percent: bool, negative: bool) -> Option<String> {
    match c {
        [Token::Number(n, _)] if *n == 0.0 => Some("0px".into()),
        [Token::Dimension(v, _)] if negative || *v >= 0.0 => Some(tokens_to_css(c)),
        [Token::Percentage(v)] if percent && (negative || *v >= 0.0) => Some(tokens_to_css(c)),
        _ => None,
    }
}

/// `Some(Some(css))` for a valid value, `Some(None)` for an invalid one,
/// `None` when this module leaves the value to the generic path.
pub(super) fn specified(name: &str, tokens: &[Token]) -> Option<Option<String>> {
    if !handles(name) || substituted(tokens) {
        return None;
    }
    let parts = values::components(tokens);
    if let [c] = parts.as_slice() {
        if let Some(k) = values::ident(c).filter(|k| css_wide(k)) {
            return Some(Some(k));
        }
    }
    if parts.is_empty() {
        return Some(None);
    }
    let has_function = tokens.iter().any(|t| matches!(t, Token::Function(_)));
    Some(match name {
        "text-overflow" => (parts.len() <= 2 && parts.iter().all(|c| matches!(c, [Token::String(_)]) || values::ident(c).is_some_and(|k| k == "clip" || k == "ellipsis")))
            .then(|| tokens_to_css(tokens)),
        "line-clamp" => line_clamp(&parts),
        "max-lines" => text::max_lines_value(&parts).map(|(n, auto)| max_lines_text(n, auto)),
        "continue" => keyword(&parts, &["normal", "discard", "collapse", "-webkit-legacy"]),
        "block-ellipsis" => match parts.as_slice() {
            [c] => text::block_ellipsis_value(c).map(|_| tokens_to_css(tokens)),
            _ => None,
        },
        "text-transform" => text_transform(&parts),
        "word-break" => keyword(&parts, &["normal", "break-all", "keep-all", "break-word", "manual", "auto-phrase"]),
        "overflow-wrap" | "word-wrap" => overflow_wrap(&parts),
        "line-break" => keyword(&parts, &["auto", "loose", "normal", "strict", "anywhere"]),
        "hyphens" => keyword(&parts, &["none", "manual", "auto"]),
        "interpolate-size" => keyword(&parts, &["numeric-only", "allow-keywords"]),
        // `distribute` is a parse-time alias of `inter-character` (CSS Text 3 §7.3).
        "text-justify" => keyword(&parts, &["auto", "none", "inter-word", "inter-character", "distribute"]).map(|k| if k == "distribute" { "inter-character".to_string() } else { k }),
        "text-align" | "text-align-last" => {
            let [c] = parts.as_slice() else { return Some(None) };
            let Some(k) = values::ident(c) else { return Some(None) };
            let k = k.as_str();
            let ok = matches!(k, "start" | "end" | "left" | "right" | "center" | "justify" | "match-parent")
                || (name == "text-align" && matches!(k, "justify-all" | "-webkit-left" | "-webkit-right" | "-webkit-center" | "-moz-left" | "-moz-right" | "-moz-center" | "-webkit-match-parent"))
                || (name == "text-align-last" && k == "auto");
            ok.then(|| k.to_string())
        }
        "hyphenate-character" => match parts.as_slice() {
            [c] if values::is_ident(c, "auto") => Some("auto".into()),
            [[Token::String(s)]] => Some(format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))),
            _ => None,
        },
        "letter-spacing" | "word-spacing" => {
            if has_function {
                return None;
            }
            let [c] = parts.as_slice() else { return Some(None) };
            if values::is_ident(c, "normal") { Some("normal".into()) } else { length(c, true, true) }
        }
        "tab-size" => {
            if has_function {
                // (No percentages, inside a calculation either.)
                if !rabbithole_style::specified_math::pending_substitution(tokens) && tokens.iter().any(|t| matches!(t, Token::Percentage(_))) {
                    return Some(None);
                }
                return None;
            }
            match parts.as_slice() {
                [[Token::Number(n, _)]] if *n >= 0.0 => Some(tokens_to_css(tokens)),
                [c] => length(c, false, false),
                _ => None,
            }
        }
        "text-indent" => text_indent(&parts),
        // The size comes first, a `calc()` integer as written.
        "initial-letter" => rabbithole_style::props::keyword_props::specified_checked(name, &parts)?.map(|_| match parts.as_slice() {
            [a, b] if values::ident(a).is_some() => format!("{} {}", tokens_to_css(b), tokens_to_css(a)),
            _ => tokens_to_css(tokens),
        }),
        // `[ alternate || [ over | under ] ] | inter-character`.
        "ruby-position" => {
            let words: Option<Vec<String>> = parts.iter().map(|c| values::ident(c)).collect();
            match words.unwrap_or_default().iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                [k @ ("over" | "under" | "alternate" | "inter-character")] => Some((*k).to_string()),
                ["alternate", side @ ("over" | "under")] | [side @ ("over" | "under"), "alternate"] => Some(format!("alternate {side}")),
                _ => None,
            }
        }
        "vertical-align" => rabbithole_style::props::keyword_props::vertical_align_parts(&parts).map(|v| {
            let shift = v.shift.map(|c| match c {
                [Token::Function(_), ..] => match rabbithole_style::specified_math::specified(name, c, &tokens_to_css) {
                    Some(Some(v)) => v,
                    _ => tokens_to_css(c),
                },
                _ => keyword(&[c], &["sub", "super", "top", "center", "bottom"]).or_else(|| length(c, true, true)).unwrap_or_else(|| tokens_to_css(c)),
            });
            let words: Vec<String> = v.source.map(String::from).into_iter().chain(v.alignment).chain(shift).collect();
            if words.is_empty() { "baseline".into() } else { words.join(" ") }
        }),
        // `<length-percentage> | sub | super | top | center | bottom`.
        "baseline-shift" => match parts.as_slice() {
            [c @ [Token::Function(_), ..]] => match rabbithole_style::specified_math::specified(name, c, &tokens_to_css) {
                Some(Some(v)) => Some(v),
                Some(None) => None,
                None => Some(tokens_to_css(c)),
            },
            [c] => keyword(&parts, &["sub", "super", "top", "center", "bottom"]).or_else(|| length(c, true, true)),
            _ => None,
        },
        // Valid values serialize as written.
        "hanging-punctuation" => {
            rabbithole_style::props::keyword_props::specified_checked(name, &parts)?.map(|_| tokens_to_css(tokens))
        }
        _ => rabbithole_style::props::keyword_props::specified_checked(name, &parts)?,
    })
}

fn text_transform(parts: &[&[Token]]) -> Option<String> {
    if let [c] = parts {
        if let Some(k) = values::ident(c) {
            if matches!(k.as_str(), "none" | "math-auto") {
                return Some(k);
            }
        }
    }
    let (mut case, mut width, mut kana) = (None, false, false);
    for c in parts {
        match values::ident(c)?.as_str() {
            k @ ("uppercase" | "lowercase" | "capitalize") if case.is_none() => case = Some(k.to_string()),
            "full-width" if !width => width = true,
            "full-size-kana" if !kana => kana = true,
            _ => return None,
        }
    }
    let mut out: Vec<String> = case.into_iter().collect();
    if width {
        out.push("full-width".into());
    }
    if kana {
        out.push("full-size-kana".into());
    }
    Some(out.join(" "))
}

fn text_indent(parts: &[&[Token]]) -> Option<String> {
    let (mut len, mut hanging, mut each_line) = (None, false, false);
    for c in parts {
        match values::ident(c).as_deref() {
            Some("hanging") if !hanging => hanging = true,
            Some("each-line") if !each_line => each_line = true,
            Some(_) => return None,
            None if len.is_none() => {
                len = Some(match c {
                    [Token::Function(_), ..] => match rabbithole_style::specified_math::specified("text-indent", c, &tokens_to_css) {
                        Some(Some(v)) => v,
                        Some(None) => return None,
                        None => tokens_to_css(c),
                    },
                    _ => length(c, true, true)?,
                })
            }
            None => return None,
        }
    }
    let mut out = len?;
    if hanging {
        out.push_str(" hanging");
    }
    if each_line {
        out.push_str(" each-line");
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, value: &str) -> Option<Option<String>> {
        specified(name, &rabbithole_css::Tokenizer::tokenize(value))
    }

    #[test]
    fn text_transform_canonical_and_invalid() {
        assert_eq!(spec("text-transform", "full-width lowercase"), Some(Some("lowercase full-width".into())));
        assert_eq!(spec("text-transform", "full-size-kana full-width capitalize"), Some(Some("capitalize full-width full-size-kana".into())));
        assert_eq!(spec("text-transform", "none full-width"), Some(None));
        assert_eq!(spec("text-transform", "uppercase math-auto"), Some(None));
        assert_eq!(spec("text-transform", "uppercase uppercase"), Some(None));
    }

    #[test]
    fn autospace_canonical_and_invalid() {
        assert_eq!(spec("text-autospace", "insert punctuation ideograph-alpha"), Some(Some("ideograph-alpha punctuation insert".into())));
        assert_eq!(spec("text-autospace", "normal punctuation"), Some(None));
        assert_eq!(spec("text-autospace", "auto insert"), Some(None));
    }

    #[test]
    fn keyword_and_length_validation() {
        assert_eq!(spec("hanging-punctuation", "last first"), Some(Some("last first".into())));
        assert_eq!(spec("overflow-wrap", "break-spaces"), Some(Some("break-spaces".into())));
        assert_eq!(spec("word-wrap", "break-spaces break-word"), Some(Some("break-word break-spaces".into())));
        assert_eq!(spec("text-justify", "distribute"), Some(Some("inter-character".into())));
        assert_eq!(spec("overflow-wrap", "break-word anywhere"), Some(None));
        assert_eq!(spec("word-break", "auto"), Some(None));
        assert_eq!(spec("word-break", "break-all keep-all"), Some(None));
        assert_eq!(spec("hyphens", "auto auto"), Some(None));
        assert_eq!(spec("letter-spacing", "0"), Some(Some("0px".into())));
        assert_eq!(spec("letter-spacing", "20"), Some(None));
        assert_eq!(spec("word-spacing", "normal 10px"), Some(None));
        assert_eq!(spec("tab-size", "-10px"), Some(None));
        assert_eq!(spec("tab-size", "30%"), Some(None));
        assert_eq!(spec("text-indent", "each-line hanging 10px"), Some(Some("10px hanging each-line".into())));
        assert_eq!(spec("text-indent", "hanging"), Some(None));
        assert_eq!(spec("text-indent", "auto"), Some(None));
        assert_eq!(spec("text-spacing-trim", "none"), Some(None));
        assert_eq!(spec("text-align", "start end"), Some(None));
        assert_eq!(spec("hyphenate-character", "normal"), Some(None));
        assert_eq!(spec("hyphenate-character", "\"=\""), Some(Some("\"=\"".into())));
    }
}
