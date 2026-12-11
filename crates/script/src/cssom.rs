//! CSSOM: `element.style`, `getComputedStyle`, `matchMedia`, `CSS`.

use crate::element::{get_attribute, make_proxy, set_attribute};
use rabbithole_js::V;
use crate::env::with_env;
use crate::host::*;
use rabbithole_css::{parse_declaration_list, Declaration, PseudoElement, Token};
use rabbithole_js::{JsResult, ObjectId, Realm, Value};
use rabbithole_style::{ComputedStyle, Display, Length, Position};

mod alignment;
mod effects;
mod fonts;
mod gaps;
mod grid;
mod images;
mod svg;
mod keywords;
mod shapes;

/// Serialize CSS tokens back to text.
pub(crate) fn tokens_to_css(tokens: &[Token]) -> String {
    let mut out = String::new();
    for t in tokens {
        match t {
            Token::Ident(s) => out.push_str(s),
            Token::Function(f) => {
                out.push_str(f);
                out.push('(');
            }
            Token::AtKeyword(s) => {
                out.push('@');
                out.push_str(s);
            }
            Token::Hash(s) => {
                out.push('#');
                out.push_str(s);
            }
            Token::String(s) => {
                out.push('"');
                out.push_str(&s.replace('\\', "\\\\").replace('"', "\\\""));
                out.push('"');
            }
            Token::Url(u) => {
                out.push_str("url(\"");
                out.push_str(u);
                out.push_str("\")");
            }
            Token::Number(n) => out.push_str(&fmt_num(*n)),
            Token::Percentage(n) => {
                out.push_str(&fmt_num(*n));
                out.push('%');
            }
            Token::Dimension(n, u) => {
                out.push_str(&fmt_num(*n));
                out.push_str(u);
            }
            Token::Whitespace => out.push(' '),
            Token::Colon => out.push(':'),
            Token::Semicolon => out.push(';'),
            Token::Comma => out.push(','),
            Token::OpenBracket => out.push('['),
            Token::CloseBracket => out.push(']'),
            Token::OpenParen => out.push('('),
            Token::CloseParen => out.push(')'),
            Token::OpenBrace => out.push('{'),
            Token::CloseBrace => out.push('}'),
            Token::Delim(c) => out.push(*c),
            Token::BadString | Token::BadUrl => {}
            Token::Cdo => out.push_str("<!--"),
            Token::Cdc => out.push_str("-->"),
        }
    }
    out.trim().to_string()
}

fn fmt_num(n: f32) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        let s = format!("{n}");
        s
    }
}

fn canonical_property_name(name: String) -> String {
    match name.as_str() {
        "-webkit-filter" => "filter".into(),
        // Legacy grid names of the gap properties.
        "grid-gap" => "gap".into(),
        "grid-row-gap" => "row-gap".into(),
        "grid-column-gap" => "column-gap".into(),
        _ => name,
    }
}

/// `backgroundColor` → `background-color`; `cssFloat` → `float`;
/// `webkitTransition` → `-webkit-transition`.
pub(crate) fn camel_to_kebab(name: &str) -> String {
    if name == "cssFloat" || name == "styleFloat" {
        return "float".into();
    }
    if name.contains('-') {
        return canonical_property_name(name.to_string());
    }
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    if out.starts_with("webkit-") {
        out.insert(0, '-');
    }
    canonical_property_name(out)
}

pub(crate) fn kebab_to_camel(name: &str) -> String {
    let name = name.trim_start_matches('-');
    let mut out = String::new();
    let mut upper = false;
    for c in name.chars() {
        if c == '-' {
            upper = true;
        } else if upper {
            out.push(c.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

struct DeclList {
    items: Vec<(String, String, bool)>,
}

fn paired_longhands(name: &str) -> Option<[&'static str;2]> {
    match name {
        "place-items" => Some(["align-items","justify-items"]),
        "place-content" => Some(["align-content","justify-content"]),
        "place-self" => Some(["align-self","justify-self"]),
        "gap" => Some(["row-gap","column-gap"]),
        "contain-intrinsic-size" => Some(["contain-intrinsic-width","contain-intrinsic-height"]),
        "position-try" => Some(["position-try-order","position-try-fallbacks"]),
        _ => None,
    }
}

/// The longhands of a box shorthand: four sides (top, right, bottom,
/// left) or two flow-relative ones (start, end).
fn box_longhands(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "margin" => &["margin-top", "margin-right", "margin-bottom", "margin-left"],
        "padding" => &["padding-top", "padding-right", "padding-bottom", "padding-left"],
        "inset" => &["top", "right", "bottom", "left"],
        "border-width" => &["border-top-width", "border-right-width", "border-bottom-width", "border-left-width"],
        "border-style" => &["border-top-style", "border-right-style", "border-bottom-style", "border-left-style"],
        "border-color" => &["border-top-color", "border-right-color", "border-bottom-color", "border-left-color"],
        "margin-block" => &["margin-block-start", "margin-block-end"],
        "margin-inline" => &["margin-inline-start", "margin-inline-end"],
        "padding-block" => &["padding-block-start", "padding-block-end"],
        "padding-inline" => &["padding-inline-start", "padding-inline-end"],
        "inset-block" => &["inset-block-start", "inset-block-end"],
        "inset-inline" => &["inset-inline-start", "inset-inline-end"],
        "border-block-width" => &["border-block-start-width", "border-block-end-width"],
        "border-block-style" => &["border-block-start-style", "border-block-end-style"],
        "border-block-color" => &["border-block-start-color", "border-block-end-color"],
        "border-inline-width" => &["border-inline-start-width", "border-inline-end-width"],
        "border-inline-style" => &["border-inline-start-style", "border-inline-end-style"],
        "border-inline-color" => &["border-inline-start-color", "border-inline-end-color"],
        "scroll-margin" => &["scroll-margin-top", "scroll-margin-right", "scroll-margin-bottom", "scroll-margin-left"],
        "corner-shape" => &["corner-top-left-shape", "corner-top-right-shape", "corner-bottom-right-shape", "corner-bottom-left-shape"],
        "corner-top-shape" => &["corner-top-left-shape", "corner-top-right-shape"],
        "corner-right-shape" => &["corner-top-right-shape", "corner-bottom-right-shape"],
        "corner-bottom-shape" => &["corner-bottom-left-shape", "corner-bottom-right-shape"],
        "corner-left-shape" => &["corner-top-left-shape", "corner-bottom-left-shape"],
        "corner-block-start-shape" => &["corner-start-start-shape", "corner-start-end-shape"],
        "corner-block-end-shape" => &["corner-end-start-shape", "corner-end-end-shape"],
        "corner-inline-start-shape" => &["corner-start-start-shape", "corner-end-start-shape"],
        "corner-inline-end-shape" => &["corner-start-end-shape", "corner-end-end-shape"],
        "scroll-padding" => &["scroll-padding-top", "scroll-padding-right", "scroll-padding-bottom", "scroll-padding-left"],
        "scroll-margin-block" => &["scroll-margin-block-start", "scroll-margin-block-end"],
        "scroll-margin-inline" => &["scroll-margin-inline-start", "scroll-margin-inline-end"],
        "scroll-padding-block" => &["scroll-padding-block-start", "scroll-padding-block-end"],
        "scroll-padding-inline" => &["scroll-padding-inline-start", "scroll-padding-inline-end"],
        _ => return None,
    })
}

/// The box shorthand a longhand belongs to (the first listed).
fn box_shorthand_of(longhand: &str) -> Option<&'static str> {
    const SHORTHANDS: [&str; 33] = ["corner-shape", "corner-top-shape", "corner-right-shape", "corner-bottom-shape", "corner-left-shape",
        "corner-block-start-shape", "corner-block-end-shape", "corner-inline-start-shape", "corner-inline-end-shape", "margin", "padding", "inset", "border-width", "border-style", "border-color", "margin-block", "margin-inline",
        "padding-block", "padding-inline", "inset-block", "inset-inline", "border-block-width", "border-block-style", "border-block-color",
        "border-inline-width", "border-inline-style", "border-inline-color", "scroll-margin", "scroll-padding", "scroll-margin-block",
        "scroll-margin-inline", "scroll-padding-block", "scroll-padding-inline"];
    SHORTHANDS.into_iter().find(|s| box_longhands(s).is_some_and(|l| l.contains(&longhand)))
}

/// The longhand values of a box shorthand (1-4 side values, or 1-2
/// flow-relative ones; CSS-wide keywords apply to all). None for values
/// left as written (variable references, wrong counts).
fn expand_box(name: &str, value: &str) -> Option<Vec<(&'static str, String)>> {
    let longhands = box_longhands(name)?;
    if css_wide(value) {
        return Some(longhands.iter().map(|l| (*l, value.to_string())).collect());
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    if tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if", "inherit"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        return None;
    }
    let parts: Vec<String> = rabbithole_style::values::components(&tokens).iter().map(|c| tokens_to_css(c)).collect();
    if parts.iter().any(|p| css_wide(p)) {
        return None;
    }
    let values: Vec<String> = match (longhands.len(), parts.as_slice()) {
        (4, [a]) => vec![a.clone(), a.clone(), a.clone(), a.clone()],
        (4, [a, b]) => vec![a.clone(), b.clone(), a.clone(), b.clone()],
        (4, [a, b, c]) => vec![a.clone(), b.clone(), c.clone(), b.clone()],
        (4, [a, b, c, d]) => vec![a.clone(), b.clone(), c.clone(), d.clone()],
        (2, [a]) => vec![a.clone(), a.clone()],
        (2, [a, b]) => vec![a.clone(), b.clone()],
        _ => return None,
    };
    Some(longhands.iter().copied().zip(values).collect())
}

/// A box shorthand's value from its longhands' values (the shortest
/// form).
fn combine_box(values: &[&str]) -> Option<String> {
    if values.iter().any(|v| css_wide(v)) {
        return values.iter().all(|v| *v == values[0]).then(|| values[0].to_string());
    }
    Some(match values {
        [a, b] if a == b => a.to_string(),
        [a, b] => format!("{a} {b}"),
        [t, r, b, l] if t == r && r == b && b == l => t.to_string(),
        [t, r, b, l] if t == b && r == l => format!("{t} {r}"),
        [t, r, b, l] if r == l => format!("{t} {r} {b}"),
        [t, r, b, l] => format!("{t} {r} {b} {l}"),
        _ => return None,
    })
}

/// The longhands of a border shorthand, as (width, style, color)
/// triples per side.
fn border_sides(name: &str) -> Option<Vec<[&'static str; 3]>> {
    const TOP: [&str; 3] = ["border-top-width", "border-top-style", "border-top-color"];
    const RIGHT: [&str; 3] = ["border-right-width", "border-right-style", "border-right-color"];
    const BOTTOM: [&str; 3] = ["border-bottom-width", "border-bottom-style", "border-bottom-color"];
    const LEFT: [&str; 3] = ["border-left-width", "border-left-style", "border-left-color"];
    const BS: [&str; 3] = ["border-block-start-width", "border-block-start-style", "border-block-start-color"];
    const BE: [&str; 3] = ["border-block-end-width", "border-block-end-style", "border-block-end-color"];
    const IS: [&str; 3] = ["border-inline-start-width", "border-inline-start-style", "border-inline-start-color"];
    const IE: [&str; 3] = ["border-inline-end-width", "border-inline-end-style", "border-inline-end-color"];
    Some(match name {
        "border" => vec![TOP, RIGHT, BOTTOM, LEFT],
        "border-top" => vec![TOP],
        "border-right" => vec![RIGHT],
        "border-bottom" => vec![BOTTOM],
        "border-left" => vec![LEFT],
        "border-block" => vec![BS, BE],
        "border-inline" => vec![IS, IE],
        "border-block-start" => vec![BS],
        "border-block-end" => vec![BE],
        "border-inline-start" => vec![IS],
        "border-inline-end" => vec![IE],
        _ => return None,
    })
}

/// `<line-width> || <line-style> || <color>` as (width, style, color),
/// the omitted ones initial.
fn border_parts(value: &str) -> Option<[String; 3]> {
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    if tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if", "inherit"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        return None;
    }
    let parts = rabbithole_style::values::components(&tokens);
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let (mut width, mut style, mut color) = (None, None, None);
    for c in parts {
        let ident = rabbithole_style::values::ident(c);
        if let Some(k) = ident.as_deref().filter(|k| matches!(*k, "none" | "hidden" | "dotted" | "dashed" | "solid" | "double" | "groove" | "ridge" | "inset" | "outset")) {
            if style.replace(k.to_string()).is_some() { return None; }
        } else if ident.as_deref().is_some_and(|k| matches!(k, "thin" | "medium" | "thick"))
            || rabbithole_style::values::parse_length(c).is_some_and(|l| !l.is_auto() && !matches!(l, rabbithole_style::values::LengthValue::Percent(_))) {
            if width.replace(tokens_to_css(c)).is_some() { return None; }
        } else if specified_color("color", c).is_some() {
            if color.replace(specified_color("color", c)?).is_some() { return None; }
        } else {
            return None;
        }
    }
    Some([width.unwrap_or_else(|| "medium".into()), style.unwrap_or_else(|| "none".into()), color.unwrap_or_else(|| "currentcolor".into())])
}

/// A border side's shorthand value (initial parts omitted).
fn border_side_css(parts: [&str; 3]) -> String {
    let initial = ["medium", "none", "currentcolor"];
    let kept: Vec<&str> = parts.iter().zip(initial).filter(|(v, i)| **v != *i).map(|(v, _)| *v).collect();
    if kept.is_empty() { "none".into() } else { kept.join(" ") }
}

fn css_wide(value: &str) -> bool { matches!(value,"inherit" | "initial" | "unset" | "revert" | "revert-layer" | "revert-rule") }

fn expand_place(name: &str, value: &str) -> Option<[(&'static str,String);2]> {
    let [align,justify] = paired_longhands(name)?;
    if css_wide(value) { return Some([(align,value.into()),(justify,value.into())]); }
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    let parts = rabbithole_style::values::components(&tokens);
    if name == "contain-intrinsic-size" {
        let (width, rest) = intrinsic_size_value(&parts)?;
        let height = match rest { [] => width.clone(), _ => match intrinsic_size_value(rest)? { (h, []) => h, _ => return None } };
        return Some([(align,width),(justify,height)]);
    }
    if name == "gap" {
        let row = gap_specified(parts.first()?)?;
        let column = match parts.as_slice() { [_] => row.clone(), [_, c] => gap_specified(c)?, _ => return None };
        return Some([(align,row),(justify,column)]);
    }
    if name == "position-try" {
        let (order,list) = rabbithole_style::props::anchor::TryOrder::shorthand(&parts)?;
        return Some([(align,order.css().into()), (justify,rabbithole_style::props::anchor::TryOption::list_css(&list,false))]);
    }
    let (a,b) = rabbithole_style::props::flex::specified_alignment_values(name,&parts)?;
    Some([(align,a),(justify,b?)])
}

/// Rule declarations use the same shorthand parser as inline declarations.
pub(crate) fn cssom_expand_place(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm,args,0)?;
    let value = arg_str(realm,args,1)?;
    let Some([(a,av),(b,bv)]) = expand_place(&name,&value) else { return Ok(Value::Null) };
    Ok(realm.new_array_value(vec![Value::str(a),Value::str(&av),Value::str(b),Value::str(&bv)]))
}

/// The longhand values of a grid shorthand (CSS-wide keywords apply to
/// every longhand).
fn expand_grid(name: &str, value: &str) -> Option<Vec<(&'static str,String)>> {
    let longhands = rabbithole_style::props::grid_css::longhands(name)?;
    if css_wide(value) { return Some(longhands.iter().map(|l| (*l, value.to_string())).collect()); }
    rabbithole_style::props::grid_css::expand(name, &rabbithole_css::Tokenizer::tokenize(value))
}

impl DeclList {
    fn push(&mut self, name: String, value: String, important: bool) {
        if let Some(longhands) = expand_place(&name,&value) {
            self.items.extend(longhands.into_iter().map(|(k,v)| (k.into(),v,important)));
        } else if let Some(sides) = border_sides(&name) {
            let parts = if css_wide(&value) { Some([value.clone(), value.clone(), value.clone()]) } else { border_parts(&value) };
            match parts {
                Some(parts) => {
                    for side in sides {
                        for (k, v) in side.iter().zip(parts.iter()) {
                            self.items.retain(|(n,_,_)| n != k);
                            self.items.push(((*k).into(), v.clone(), important));
                        }
                    }
                }
                None => self.items.push((name,value,important)),
            }
        } else if let Some(longhands) = expand_box(&name,&value) {
            for (k,v) in longhands {
                self.items.retain(|(n,_,_)| n != k);
                self.items.push((k.into(),v,important));
            }
        } else if let Some(longhands) = expand_grid(&name,&value) {
            for (k,v) in longhands {
                self.items.retain(|(n,_,_)| n != k);
                self.items.push((k.into(),v,important));
            }
        } else if let Some(longhands) = gaps::expand(&name,&value) {
            for (k,v) in longhands {
                self.items.retain(|(n,_,_)| n != k);
                self.items.push((k.into(),v,important));
            }
        } else {
            self.items.push((name,value,important));
        }
    }

    /// A grid shorthand from its longhands, when they can form one.
    fn grid_shorthand(&self, prop: &str) -> Option<(String,bool)> {
        let longhands = rabbithole_style::props::grid_css::longhands(prop)?;
        let values: Vec<(&str,bool)> = longhands.iter().map(|l| self.direct(l)).collect::<Option<_>>()?;
        let important = values[0].1;
        if values.iter().any(|(_,imp)| *imp != important) { return None; }
        if values.iter().any(|(v,_)| css_wide(v)) {
            return values.iter().all(|(v,_)| *v == values[0].0).then(|| (values[0].0.to_string(),important));
        }
        let get = |name: &str| longhands.iter().position(|l| *l == name).map(|i| values[i].0.to_string());
        rabbithole_style::props::grid_css::shorthand(prop, &get).map(|v| (v,important))
    }

    /// A border shorthand from its longhands, when its sides agree.
    fn border_shorthand(&self, prop: &str) -> Option<(String,bool)> {
        let sides = border_sides(prop)?;
        let mut first: Option<[&str; 3]> = None;
        let mut important = None;
        for side in &sides {
            let mut parts = [""; 3];
            for (i, k) in side.iter().enumerate() {
                let (v, imp) = self.direct(k)?;
                if *important.get_or_insert(imp) != imp { return None; }
                parts[i] = v;
            }
            match first {
                None => first = Some(parts),
                Some(f) if f == parts => {}
                Some(_) => return None,
            }
        }
        let parts = first?;
        if parts.iter().any(|v| css_wide(v)) {
            return parts.iter().all(|v| *v == parts[0]).then(|| (parts[0].to_string(), important.unwrap_or(false)));
        }
        Some((border_side_css(parts), important.unwrap_or(false)))
    }

    /// A box shorthand from its longhands, when they can form one.
    fn box_shorthand(&self, prop: &str) -> Option<(String,bool)> {
        let longhands = box_longhands(prop)?;
        let values: Vec<(&str,bool)> = longhands.iter().map(|l| self.direct(l)).collect::<Option<_>>()?;
        let important = values[0].1;
        if values.iter().any(|(_,imp)| *imp != important) { return None; }
        let texts: Vec<&str> = values.iter().map(|(v,_)| *v).collect();
        combine_box(&texts).map(|v| (v,important))
    }

    /// A gap decoration shorthand from its longhands, when they can form one.
    fn gap_shorthand(&self, prop: &str) -> Option<(String,bool)> {
        if !gaps::handles(prop) || rabbithole_style::props::gaps::is_longhand(prop) { return None; }
        let longhands = rabbithole_style::props::gaps::longhands(prop)?;
        let important = self.direct(longhands[0])?.1;
        if longhands.iter().any(|l| self.direct(l).is_none_or(|(_,imp)| imp != important)) { return None; }
        gaps::shorthand(prop, &|l| self.direct(l).map(|(v,_)| v.to_string())).map(|v| (v,important))
    }

    fn direct(&self, prop: &str) -> Option<(&str,bool)> {
        self.items.iter().rev().filter(|(k,_,_)| k==prop)
            .find(|(_,_,imp)| *imp).or_else(|| self.items.iter().rev().find(|(k,_,_)| k==prop))
            .map(|(_,v,imp)| (v.as_str(),*imp))
    }

    fn value(&self, prop: &str) -> (String,bool) {
        if let Some((v,imp)) = self.direct(prop) {
            if keeps_source_text(prop, v) {
                if let Some(serialized) = specified_color(prop, &rabbithole_css::Tokenizer::tokenize(v)) { return (serialized,imp); }
            }
            return (v.into(),imp);
        }
        if rabbithole_style::props::grid_css::longhands(prop).is_some() {
            return self.grid_shorthand(prop).unwrap_or_default();
        }
        if let Some(shorthand) = self.box_shorthand(prop) {
            return shorthand;
        }
        if let Some(shorthand) = self.border_shorthand(prop) {
            return shorthand;
        }
        if let Some(shorthand) = self.gap_shorthand(prop) {
            return shorthand;
        }
        if let Some([a,b]) = paired_longhands(prop) {
            if let (Some((a,pa)),Some((b,pb))) = (self.direct(a),self.direct(b)) {
                if pa==pb {
                    if prop == "position-try" && a == "normal" && !css_wide(b) { return (b.into(),pa); }
                    if a==b { return (a.into(),pa); }
                    if !css_wide(a) && !css_wide(b) { return (format!("{a} {b}"),pa); }
                }
            }
        }
        (String::new(),false)
    }

    fn css_text(&self) -> String {
        let mut out = String::new();
        let mut items = self.items.iter().peekable();
        // Longhands already serialized through their box shorthand.
        let mut done: Vec<&str> = Vec::new();
        while let Some((name,value,important)) = items.next() {
            let mut property = name.as_str();
            let mut text = value.clone();
            if done.contains(&property) {
                continue;
            }
            // Border longhands: the whole border, else their side's
            // shorthand, when complete.
            if property.starts_with("border-") && (property.ends_with("-width") || property.ends_with("-style") || property.ends_with("-color")) {
                let side = ["border-top", "border-right", "border-bottom", "border-left", "border-block-start", "border-block-end", "border-inline-start", "border-inline-end"]
                    .into_iter().find(|s| border_sides(s).is_some_and(|v| v[0].contains(&property)));
                let candidates = ["border"].into_iter().chain(side);
                let mut emitted = false;
                for shorthand in candidates {
                    if !border_sides(shorthand).is_some_and(|v| v.iter().any(|s| s.contains(&property))) { continue; }
                    if let Some((v,_)) = self.border_shorthand(shorthand).filter(|(_,imp)| imp == important) {
                        for side in border_sides(shorthand).unwrap_or_default() { done.extend(side.iter().copied()); }
                        if !out.is_empty() { out.push(' '); }
                        out.push_str(shorthand);
                        out.push_str(": "); out.push_str(&v);
                        if *important { out.push_str(" !important"); }
                        out.push(';');
                        emitted = true;
                        break;
                    }
                }
                if emitted { continue; }
            }
            if gaps::handles(property) && (property.ends_with("-width") || property.ends_with("-style") || property.ends_with("-color")) {
                let axis = if property.starts_with("row-") { "row-rule" } else { "column-rule" };
                let mut emitted = false;
                for shorthand in ["rule", axis] {
                    if let Some((v,_)) = self.gap_shorthand(shorthand).filter(|(_,imp)| imp == important) {
                        done.extend(rabbithole_style::props::gaps::longhands(shorthand).unwrap_or_default());
                        if !out.is_empty() { out.push(' '); }
                        out.push_str(shorthand);
                        out.push_str(": "); out.push_str(&v);
                        if *important { out.push_str(" !important"); }
                        out.push(';');
                        emitted = true;
                        break;
                    }
                }
                if emitted { continue; }
            }
            if let Some(shorthand) = box_shorthand_of(property) {
                if let Some((v,_)) = self.box_shorthand(shorthand).filter(|(_,imp)| imp == important) {
                    done.extend(box_longhands(shorthand).unwrap_or(&[]).iter().copied());
                    property = shorthand;
                    text = v;
                    if !out.is_empty() { out.push(' '); }
                    out.push_str(property);
                    out.push_str(": "); out.push_str(&text);
                    if *important { out.push_str(" !important"); }
                    out.push(';');
                    continue;
                }
            }
            if let Some((next,other,priority)) = items.peek() {
                let shorthand = match (property,next.as_str()) {
                    ("position-try-order","position-try-fallbacks") => Some("position-try"),
                    ("align-items","justify-items") => Some("place-items"),
                    ("align-self","justify-self") => Some("place-self"),
                    ("align-content","justify-content") => Some("place-content"),
                    _ => None,
                };
                if let Some(shorthand) = shorthand.filter(|_| important==priority && (value==other || (!css_wide(value) && !css_wide(other)))) {
                    property = shorthand;
                    if shorthand == "position-try" && value == "normal" { text = other.clone(); }
                    else if value != other { text.push(' '); text.push_str(other); }
                    items.next();
                }
            }
            if !out.is_empty() { out.push(' '); }
            if property.starts_with("--") { push_escaped_ident(&mut out, property) } else { out.push_str(property) }
            out.push_str(": "); out.push_str(&text);
            if *important { out.push_str(" !important"); }
            out.push(';');
        }
        out
    }

    fn remove(&mut self, prop: &str) {
        let longhands = paired_longhands(prop);
        let grid = rabbithole_style::props::grid_css::longhands(prop);
        let sides = box_longhands(prop);
        let border = border_sides(prop);
        let gap = if gaps::handles(prop) { rabbithole_style::props::gaps::longhands(prop) } else { None };
        self.items.retain(|(k,_,_)| k != prop && !gap.as_ref().is_some_and(|l| l.contains(&k.as_str())) && !longhands.is_some_and(|pair| pair.contains(&k.as_str()))
            && !grid.is_some_and(|l| l.contains(&k.as_str())) && !sides.is_some_and(|l| l.contains(&k.as_str()))
            && !border.as_ref().is_some_and(|b| b.iter().any(|s| s.contains(&k.as_str()))));
    }
}

/// CSS property names are ASCII case-insensitive, except custom
/// properties (`--fooBar`), which keep their case.
fn prop_name(s: &str) -> String {
    if s.starts_with("--") {
        s.to_string()
    } else {
        canonical_property_name(s.to_ascii_lowercase())
    }
}

fn single_color_property(name: &str) -> bool {
    matches!(name, "color" | "background-color" | "border-top-color" | "border-right-color" |
        "border-bottom-color" | "border-left-color" | "outline-color" | "text-decoration-color" |
        "caret-color" | "accent-color" | "column-rule-color")
}

fn specified_color(name: &str, tokens: &[Token]) -> Option<String> {
    use rabbithole_style::values::{components, ident, parse_color_component, ColorValue};
    let parts = components(tokens);
    let [c] = parts.as_slice() else { return None };
    if let Some(k) = ident(c) {
        if css_wide(&k)
            || (k == "auto" && matches!(name, "caret-color" | "accent-color"))
            || (k == "invert" && name == "outline-color")
            || parse_color_component(c).is_some() {
            return Some(k);
        }
        return None;
    }
    // Keep expressions in the specified value until their variables, units
    // and origin color can be resolved in the element's computed style.
    if let [Token::Function(f), ..] = *c {
        if f.eq_ignore_ascii_case("color-layers") {
            let (mode, layers) = rabbithole_style::layer_parts(c)?;
            let mut items = Vec::new();
            if let Some(mode) = mode.filter(|s| s != "normal") { items.push(mode); }
            for layer in layers { items.push(specified_color(name, layer)?); }
            return Some(format!("color-layers({})", items.join(", ")));
        }
        let deferred = c.iter().any(|t| matches!(t, Token::Function(f)
            if ["var", "env", "attr", "sibling-index", "sibling-count", "random", "progress", "if"].iter().any(|k| f.eq_ignore_ascii_case(k))));
        if deferred {
            let known = ["var", "env", "attr", "rgb", "rgba", "hsl", "hsla", "hwb", "lab", "lch", "oklab", "alpha",
                "oklch", "color", "light-dark", "color-mix", "contrast-color"].iter().any(|k| f.eq_ignore_ascii_case(k));
            return known.then(|| tokens_to_css(c));
        }
    }
    if let Some(spec) = rabbithole_style::color_model::Spec::parse(c) {
        return Some(spec.to_css());
    }
    let ColorValue::Color(rgb) = parse_color_component(c)? else { return None };
    Some(color_css(rgb))
}

/// Colors computed from other colors (relative colors, mixes, ...) keep
/// their source text in the declaration block: their serialization rounds
/// nested legacy colors to bytes, which must not change the computed value.
fn keeps_source_text(name: &str, value: &str) -> bool {
    use rabbithole_style::color_model::Spec;
    if !single_color_property(name) || !value.contains('(') { return false; }
    let tokens = rabbithole_css::Tokenizer::tokenize(value);
    let parts = rabbithole_style::values::components(&tokens);
    matches!(parts.as_slice(), [c] if matches!(Spec::parse(c), Some(Spec::Relative { .. } | Spec::Mix { .. } | Spec::Alpha(..) | Spec::LightDark(..) | Spec::Contrast(..))))
}

fn grid_property(name: &str) -> bool {
    rabbithole_style::props::grid_css::is_longhand(name) || rabbithole_style::props::grid_css::longhands(name).is_some()
}

/// Length properties of columns and gaps that do not take the unitless
/// length quirk (CSSOM drops unitless and, for gaps, negative values).
fn multicol_property(name: &str) -> bool {
    matches!(name, "column-width" | "column-rule-width" | "column-gap" | "row-gap")
}

/// A flow-relative box property: the physical property its values are
/// valid for, and how many values it takes.
fn logical_validation(name: &str) -> Option<(&'static str, usize)> {
    Some(match name {
        "block-size" => ("height", 1),
        "inline-size" => ("width", 1),
        "min-block-size" => ("min-height", 1),
        "min-inline-size" => ("min-width", 1),
        "max-block-size" => ("max-height", 1),
        "max-inline-size" => ("max-width", 1),
        "margin-block-start" | "margin-block-end" | "margin-inline-start" | "margin-inline-end" => ("margin-top", 1),
        "margin-block" | "margin-inline" => ("margin-top", 2),
        "padding-block-start" | "padding-block-end" | "padding-inline-start" | "padding-inline-end" => ("padding-top", 1),
        "padding-block" | "padding-inline" => ("padding-top", 2),
        "inset-block-start" | "inset-block-end" | "inset-inline-start" | "inset-inline-end" => ("top", 1),
        "inset-block" | "inset-inline" => ("top", 2),
        "inset" => ("top", 4),
        "border-block-start-width" | "border-block-end-width" | "border-inline-start-width" | "border-inline-end-width" => ("border-top-width", 1),
        "border-block-width" | "border-inline-width" => ("border-top-width", 2),
        "border-block-start-style" | "border-block-end-style" | "border-inline-start-style" | "border-inline-end-style" => ("border-top-style", 1),
        "border-block-style" | "border-inline-style" => ("border-top-style", 2),
        "border-block-start-color" | "border-block-end-color" | "border-inline-start-color" | "border-inline-end-color" => ("border-top-color", 1),
        "border-block-color" | "border-inline-color" => ("border-top-color", 2),
        _ => return None,
    })
}

/// `palette-mix([<color-interpolation-method>,]? [<palette> && <percentage>?]#)`
/// with percentages in [0%, 100%].
fn palette_mix_valid(c: &[Token]) -> bool {
    use rabbithole_style::values::{components, ident, split_commas};
    let [Token::Function(_), inner @ .., Token::CloseParen] = c else { return false };
    let parts = components(inner);
    let groups = split_commas(&parts);
    // `[in <space> [<hue-method> hue]?]?` first, then one or more palettes.
    let Some(first) = groups.first() else { return false };
    let words: Vec<String> = first.iter().map(|m| ident(m)).collect::<Option<_>>().unwrap_or_default();
    let palettes = if words.first().is_some_and(|w| w == "in") {
        let polar = |s: &str| matches!(s, "hsl" | "hwb" | "lch" | "oklch");
        let rect = |s: &str| matches!(s, "srgb" | "srgb-linear" | "display-p3" | "display-p3-linear" | "a98-rgb" | "prophoto-rgb" | "rec2020" | "lab" | "oklab" | "xyz" | "xyz-d50" | "xyz-d65");
        let ok = match words.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["in", s] => polar(s) || rect(s),
            ["in", s, h, "hue"] => polar(s) && matches!(*h, "shorter" | "longer" | "increasing" | "decreasing"),
            _ => false,
        };
        if !ok || words.len() != first.len() {
            return false;
        }
        &groups[1..]
    } else {
        &groups[..]
    };
    let palette = |g: &Vec<&[Token]>| -> Option<f32> {
        let mut pct = None;
        let mut name = false;
        for p in g {
            match p {
                [Token::Percentage(v)] if pct.is_none() && (0.0..=100.0).contains(v) => pct = Some(*v),
                [Token::Function(f), ..] if !name && f.eq_ignore_ascii_case("palette-mix") && palette_mix_valid(p) => name = true,
                [Token::Function(f), ..] if pct.is_none() && f.eq_ignore_ascii_case("calc") => pct = Some(50.0),
                _ if !name && ident(p).is_some_and(|k| matches!(k.as_str(), "normal" | "light" | "dark") || k.starts_with("--")) => name = true,
                _ => return None,
            }
        }
        name.then(|| pct.unwrap_or(-1.0))
    };
    !palettes.is_empty() && palettes.iter().all(|g| palette(g).is_some())
}

/// `hyphenate-limit-chars` values, shortest form.
fn hyphenate_chars_css(v: [i32; 3]) -> String {
    let one = |n: i32| if n == rabbithole_style::HYPHENATE_AUTO { "auto".to_string() } else { n.to_string() };
    let mut parts = vec![one(v[0]), one(v[1]), one(v[2])];
    if parts[2] == parts[1] {
        parts.pop();
        if parts[1] == "auto" {
            parts.pop();
        }
    }
    parts.join(" ")
}

fn corner_shape_property(name: &str) -> bool {
    name.starts_with("corner-") && name.ends_with("-shape")
}

fn scroll_edge_property(name: &str) -> bool {
    name.starts_with("scroll-padding") || name.starts_with("scroll-margin")
}

fn checked_property(name: &str) -> bool {
    gaps::handles(name) || scroll_edge_property(name) || corner_shape_property(name)
        || matches!(name, "font-palette" | "hyphenate-limit-chars" | "hyphenate-limit-lines" | "shape-image-threshold") || matches!(name, "appearance" | "-webkit-appearance" | "font" | "font-family" | "will-change") || logical_validation(name).is_some() || matches!(name, "shape-outside" | "shape-margin" | "clip-path" | "mask-composite" | "mask-mode" | "mask-type" | "clip-rule" | "mask-origin" | "mask-clip" | "mask-repeat" | "mask-size" | "mask-position" | "clip" | "vector-effect" | "position-area" | "position-try" | "position-try-order" | "position-try-fallbacks" | "position-anchor" | "anchor-name" | "anchor-scope") || rabbithole_style::props::motion::property(name) || single_color_property(name) || name == "opacity" || grid_property(name) || rabbithole_style::props::flex::alignment_property(name) || multicol_property(name)
}

/// One `contain-intrinsic-*` value at the start of `parts`
/// (`none | <length [0,∞]> | auto && [none | <length [0,∞]>]`) and the
/// components after it.
fn intrinsic_size_value<'a>(parts: &'a [&'a [Token]]) -> Option<(String, &'a [&'a [Token]])> {
    let one = |c: &[Token]| -> Option<String> {
        if let Some(k) = rabbithole_style::values::ident(c) {
            return k.eq_ignore_ascii_case("none").then(|| "none".to_string());
        }
        match c {
            [Token::Dimension(v, _)] if *v < 0.0 => None,
            [Token::Percentage(_)] => None,
            [Token::Number(v)] if *v != 0.0 => None,
            [Token::Number(_)] => Some("0px".into()),
            [Token::Dimension(..)] | [Token::Function(_), ..] => specified_value("width", c),
            _ => None,
        }
    };
    match parts {
        [first, rest @ ..] if rabbithole_style::values::is_ident(first, "auto") => {
            let (second, rest) = rest.split_first()?;
            Some((format!("auto {}", one(second)?), rest))
        }
        [first, rest @ ..] => Some((one(first)?, rest)),
        [] => None,
    }
}

/// A `row-gap` / `column-gap` value: `normal` or a non-negative
/// `<length-percentage>`.
fn gap_specified(tokens: &[Token]) -> Option<String> {
    let parts = rabbithole_style::values::components(tokens);
    let [c] = parts.as_slice() else { return None };
    if let Some(k) = rabbithole_style::values::ident(c) {
        return (k.eq_ignore_ascii_case("normal") || css_wide(&k)).then(|| k.to_ascii_lowercase());
    }
    specified_value("row-gap", c)
}

fn specified_value(name: &str, tokens: &[Token]) -> Option<String> {
    if matches!(name, "contain-intrinsic-width" | "contain-intrinsic-height" | "contain-intrinsic-block-size" | "contain-intrinsic-inline-size") {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)) { return Some(tokens_to_css(tokens)); }
        }
        return match intrinsic_size_value(&parts)? { (v, []) => Some(v), _ => None };
    }
    if matches!(name, "row-gap" | "column-gap") && rabbithole_style::values::components(tokens).len() != 1 {
        return None;
    }
    if matches!(name, "row-gap" | "column-gap") {
        if let [c] = rabbithole_style::values::components(tokens).as_slice() {
            if rabbithole_style::values::ident(c).is_some_and(|k| !k.eq_ignore_ascii_case("normal") && !css_wide(&k)) { return None; }
        }
    }
    if gaps::handles(name) {
        return gaps::specified(name, tokens);
    }
    if matches!(name, "font" | "font-family") && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if", "random-item"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        return if name == "font" { fonts::specified_font(&parts) } else { fonts::specified_family(&parts).filter(|f| !f.is_empty()) };
    }
    if scroll_edge_property(name) && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        let padding = name.starts_with("scroll-padding");
        let max = match name.trim_start_matches("scroll-padding").trim_start_matches("scroll-margin") {
            "" => 4,
            "-block" | "-inline" => 2,
            _ => 1,
        };
        if parts.is_empty() || parts.len() > max {
            return None;
        }
        let ctx = rabbithole_style::props::ApplyCtx {
            len: rabbithole_style::values::LengthContext { font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 8.0, ex: 8.0, ic: 16.0, lh: 19.2 },
            pseudo: false, base: None, document_base: "", resolve: &|_, _| None,
        };
        let mut out = Vec::new();
        for c in &parts {
            rabbithole_style::props::misc::scroll_edge(padding, c, &ctx)?;
            out.push(if matches!(c, [Token::Number(n)] if *n == 0.0) { "0px".to_string() } else {
                match rabbithole_style::specified_math::specified(name, c, &tokens_to_css) { Some(Some(v)) => v, _ => tokens_to_css(c) }
            });
        }
        return Some(out.join(" "));
    }
    if corner_shape_property(name) && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)))) {
        // Corner shapes: keywords or `superellipse(<number> | infinity)`.
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        let max = match box_longhands(name).map(<[&str]>::len) { Some(4) => 4, Some(2) => 2, _ => 1 };
        if parts.is_empty() || parts.len() > max {
            return None;
        }
        let mut out = Vec::new();
        for c in &parts {
            rabbithole_style::props::effects::corner_shape(c)?;
            out.push(match c {
                [Token::Function(_), inner @ .., Token::CloseParen] => {
                    let args = rabbithole_style::values::components(inner);
                    let [a] = args.as_slice() else { return None };
                    let v = match rabbithole_style::specified_math::specified("opacity", a, &tokens_to_css) { Some(Some(v)) if matches!(a.first(), Some(Token::Function(_))) => v, _ => tokens_to_css(a) };
                    format!("superellipse({v})")
                }
                _ => tokens_to_css(c),
            });
        }
        return Some(out.join(" "));
    }
    if matches!(name, "font-palette" | "hyphenate-limit-chars" | "hyphenate-limit-lines" | "shape-image-threshold")
        && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)))) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        use rabbithole_style::props::misc;
        return match name {
            "font-palette" => match parts.as_slice() {
                // (`palette-mix()` is kept as written.)
                [c @ [Token::Function(f), ..]] if f.eq_ignore_ascii_case("palette-mix") => palette_mix_valid(c).then(|| tokens_to_css(tokens)),
                _ => misc::font_palette(&parts).map(|v| v.unwrap_or_else(|| "normal".into())),
            },
            "hyphenate-limit-chars" => misc::hyphenate_limit_chars(&parts).map(hyphenate_chars_css),
            "hyphenate-limit-lines" => misc::hyphenate_limit_lines(&parts).map(|v| v.map_or_else(|| "no-limit".to_string(), |n| n.to_string())),
            _ => misc::shape_image_threshold(&parts).map(|v| match parts.as_slice() {
                [c @ [Token::Function(_), ..]] => rabbithole_style::specified_math::specified("opacity", c, &tokens_to_css).flatten().unwrap_or_else(|| images::number(v)),
                _ => images::number(v),
            }),
        };
    }
    if name == "will-change" && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)))) {
        // `auto | <animateable-feature>#` (CSS Will Change 1 §2).
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k) || k == "auto") {
                return Some(k);
            }
        }
        let mut out = Vec::new();
        for item in rabbithole_style::values::split_commas(&parts) {
            let [[Token::Ident(n)]] = item.as_slice() else { return None };
            if matches!(n.to_ascii_lowercase().as_str(), "auto" | "none" | "all" | "will-change" | "default" | "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "revert-rule") {
                return None;
            }
            out.push(n.clone());
        }
        return (!out.is_empty()).then(|| out.join(", "));
    }
    if matches!(name, "appearance" | "-webkit-appearance") {
        let parts = rabbithole_style::values::components(tokens);
        let [c] = parts.as_slice() else { return (!parts.is_empty() && tokens.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var")))).then(|| tokens_to_css(tokens)) };
        return rabbithole_style::values::ident(c).filter(|k| css_wide(k) || rabbithole_style::props::misc::appearance_keyword(k)).or_else(|| matches!(c.first(), Some(Token::Function(f)) if f.eq_ignore_ascii_case("var")).then(|| tokens_to_css(c)));
    }
    if ((name == "background-image" && tokens.iter().any(|t| matches!(t, Token::Function(f) if f.len() > 8 && f.as_bytes()[f.len() - 8..].eq_ignore_ascii_case(b"gradient"))))
        || (matches!(name, "background-image" | "border-image-source" | "content" | "mask-image" | "list-style-image") && tokens.iter().any(|t| matches!(t, Token::Function(f) if f.len() >= 9 && f.as_bytes()[f.len() - 9..].eq_ignore_ascii_case(b"image-set")))))
        && !tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--"))) {
        // (Math functions first take their canonical form.)
        return match rabbithole_style::specified_math::specified(name, tokens, &tokens_to_css) {
            Some(Some(text)) => images::specified_images(&rabbithole_css::Tokenizer::tokenize(&text)),
            Some(None) => None,
            None => images::specified_images(tokens),
        };
    }
    if rabbithole_css::value_uses_custom_function(tokens) {
        return rabbithole_css::function::valid_calls(tokens).then(|| tokens_to_css(tokens));
    }
    if let Some(result) = rabbithole_style::props::anchor_length::specified(name,tokens,&tokens_to_css) {
        return result;
    }
    {
        // Masking longhands the cascade keeps loosely.
        let parts = rabbithole_style::values::components(tokens);
        let wide = matches!(parts.as_slice(), [c] if rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)));
        let substituted = tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")));
        if !wide && !substituted && rabbithole_style::props::background::mask_value_valid(name, &parts) == Some(false) {
            return None;
        }
    }
    if matches!(name, "shape-outside" | "shape-margin" | "clip-path") {
        if rabbithole_style::cascade::supports_declaration(name,tokens) == Some(false) { return None; }
        if name == "shape-outside" { return Some(shapes::specified(tokens,"margin-box")); }
        if name == "clip-path" { return Some(shapes::specified(tokens,"border-box")); }
    }
    if rabbithole_style::props::motion::property(name) {
        if rabbithole_style::cascade::supports_declaration(name,tokens) != Some(true) { return None; }
        let parts = rabbithole_style::values::components(tokens);
        if parts.len() == 1 && matches!(parts[0], [Token::Ident(_)]) { return Some(tokens_to_css(tokens)); }
        if tokens.iter().any(|t| matches!(t,Token::Function(f) if ["var","env","attr"].iter().any(|n| f.eq_ignore_ascii_case(n)))) {
            return Some(tokens_to_css(tokens));
        }
        match name {
            "offset-path" => return Some(shapes::specified(tokens,"border-box")),
            "offset-anchor" | "offset-position" => return Some(shapes::specified_position(&parts)),
            "offset-rotate" if parts.len() == 2 && matches!(parts[1],[Token::Ident(_)]) => {
                return Some(format!("{} {}", tokens_to_css(parts[1]),tokens_to_css(parts[0])));
            }
            _ => {}
        }
    }
    if single_color_property(name) { return specified_color(name, tokens); }
    if grid_property(name) {
        let parts = rabbithole_style::values::components(tokens);
        if let [c] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) { return Some(k); }
        }
        if tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var","env","attr"].iter().any(|n| f.eq_ignore_ascii_case(n)))) {
            return Some(tokens_to_css(tokens));
        }
        if rabbithole_style::props::grid_css::is_longhand(name) {
            return rabbithole_style::props::grid_css::specified(name, tokens);
        }
        return rabbithole_style::props::grid_css::expand(name, tokens).map(|_| tokens_to_css(tokens));
    }
    if name == "opacity" {
        let parts = rabbithole_style::values::components(tokens);
        let [c] = parts.as_slice() else { return None };
        if let Some(k) = rabbithole_style::values::ident(c).filter(|k| css_wide(k)) {
            return Some(k);
        }
        // Functions resolved later (variables, tree counting, random
        // values, progress) keep their text.
        if c.iter().any(|t| matches!(t, Token::Function(f) if !rabbithole_style::color_calc::is_math_function(f))) {
            return Some(tokens_to_css(tokens));
        }
        return rabbithole_style::color_model::alpha_specified(c);
    }
    if matches!(name, "position-area" | "position-try" | "position-try-order" | "position-try-fallbacks" | "position-anchor" | "anchor-name" | "anchor-scope") || rabbithole_style::props::flex::alignment_property(name) {
        let parts = rabbithole_style::values::components(tokens);
        if let [value] = parts.as_slice() {
            if let Some(k) = rabbithole_style::values::ident(value).filter(|k| css_wide(k)) {
                return Some(k);
            }
        }
        if !tokens.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var") || f.eq_ignore_ascii_case("env") || f.eq_ignore_ascii_case("attr"))) {
            if name == "anchor-scope" { return rabbithole_style::props::anchor::AnchorScope::parse(&parts).map(|scope| scope.to_css()); }
            if name == "anchor-name" { return rabbithole_style::props::anchor::names(&parts).map(|names| if names.is_empty() { "none".into() } else { names.join(", ") }); }
            if name == "position-anchor" {
                let [c] = parts.as_slice() else { return None };
                return if rabbithole_style::values::is_ident(c,"auto") { Some("auto".into()) } else { rabbithole_style::props::anchor::dashed_ident(c).map(str::to_owned) };
            }
            if name == "position-try" { return rabbithole_style::props::anchor::TryOrder::shorthand(&parts).map(|(order,list)| order.shorthand_css(&list,false)); }
            if name == "position-try-order" {
                let [part] = parts.as_slice() else { return None };
                return rabbithole_style::props::anchor::TryOrder::parse(part).map(|o| o.css().into());
            }
            if name == "position-try-fallbacks" { use rabbithole_style::props::anchor::TryOption; return TryOption::parse_list(&parts).map(|v| TryOption::list_css(&v,false)); }
            if name == "position-area" { return rabbithole_style::props::anchor::PositionArea::parse(&parts).map(|a| a.to_css(false)); }
            return rabbithole_style::props::flex::specified_alignment(name, &parts);
        }
    }
    if let Some((physical, count)) = logical_validation(name) {
        // Each value as valid for the physical associate.
        let parts = rabbithole_style::values::components(tokens);
        let substituted = tokens.iter().any(|t| matches!(t, Token::Function(f) if ["var", "env", "attr", "if"].iter().any(|n| f.eq_ignore_ascii_case(n)) || f.starts_with("--")));
        let wide = matches!(parts.as_slice(), [c] if rabbithole_style::values::ident(c).is_some_and(|k| css_wide(&k)));
        if !substituted && !wide {
            if parts.is_empty() || parts.len() > count {
                return None;
            }
            rabbithole_style::install_supports_validator();
            if parts.iter().any(|c| rabbithole_style::cascade::supports_declaration(physical, c) == Some(false)) {
                return None;
            }
        }
    }
    if let Some(result) = rabbithole_style::specified_math::specified(name, tokens, &tokens_to_css) {
        return result;
    }
    // (Invalid values, such as unitless lengths, which only some properties
    // accept in quirks mode, are dropped.)
    if multicol_property(name) {
        let parts = rabbithole_style::values::components(tokens);
        if let [[Token::Number(n)]] = parts.as_slice() {
            if *n != 0.0 { return None; }
        }
        let gap = matches!(name, "column-gap" | "row-gap");
        if let [[Token::Dimension(v, _) | Token::Percentage(v) | Token::Number(v)]] = parts.as_slice() {
            if gap && *v < 0.0 { return None; }
        }
    }
    Some(tokens_to_css(tokens))
}

pub(crate) fn cssom_serialize_selector(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let selector = arg_str(realm, args, 0)?;
    let namespaces = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 1)?);
    let selector = rabbithole_css::selector::serialize_type_selectors(&selector, &namespaces);
    let nested = realm.to_boolean(&arg(args, 2));
    let selector = if nested { rabbithole_css::selector::serialize_nested_selectors(&selector) } else { selector };
    Ok(Value::str(&rabbithole_css::selector::canonical_nth(&selector)))
}

pub(crate) fn cssom_keyframe_selector(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    let tokens = rabbithole_css::Tokenizer::tokenize(&text);
    let Some(keys) = rabbithole_css::keyframe_selectors(&tokens) else { return Ok(Value::Null) };
    let keys: Vec<_> = keys.iter().map(|k| {
        let percentage = format!("{}%", if k.percentage == 0.0 { 0.0 } else { k.percentage });
        match &k.range { Some(name) => format!("{name} {percentage}"), None => percentage }
    }).collect();
    Ok(Value::str(&keys.join(", ")))
}

pub(crate) fn cssom_valid_selector(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let selector = arg_str(realm, args, 0)?;
    let nested = realm.to_boolean(&arg(args, 1));
    let tokens = rabbithole_css::Tokenizer::tokenize(&selector);
    let declarations = arg_str(realm, args, 2)?;
    let declarations = rabbithole_css::Tokenizer::tokenize(&declarations);
    if realm.to_boolean(&arg(args, 3)) {
        return Ok(Value::Bool(rabbithole_css::selector::valid_top_level_selector(&tokens, &declarations)));
    }
    Ok(Value::Bool(rabbithole_css::selector::valid_rule_selector_with_namespaces(&tokens, nested, &declarations)))
}

pub(crate) fn cssom_function_signature(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let tokens = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 0)?);
    let Some(signature) = rabbithole_css::function::Signature::parse(&tokens) else { return Ok(Value::Null) };
    let escape = |name: &str| {
        let mut text = String::new();
        push_escaped_ident(&mut text, name);
        text
    };
    let syntax_text = |syntax: &rabbithole_css::function::Syntax, text: &str| {
        if syntax.is_universal() { String::new() }
        else if text.contains(" | ") { format!("type({text})") }
        else { text.to_owned() }
    };
    let mut params = Vec::new();
    let mut serialized = Vec::new();
    for parameter in &signature.parameters {
        let syntax = parameter.syntax.css_text(escape);
        let mut param_text = escape(&parameter.name);
        if !parameter.syntax.is_universal() {
            param_text.push(' ');
            param_text.push_str(&syntax_text(&parameter.syntax, &syntax));
        }
        let default = parameter.default.as_ref().map(|value| tokens_to_css(value));
        if let Some(value) = &default {
            param_text.push_str(": ");
            param_text.push_str(value);
        }
        serialized.push(param_text);
        params.push(realm.new_array_value(vec![Value::str(&parameter.name), Value::str(&syntax), default.as_deref().map_or(Value::Null, Value::str)]));
    }
    let return_type = signature.returns.css_text(escape);
    let mut text = format!("{}({})", escape(&signature.name), serialized.join(", "));
    if !signature.returns.is_universal() {
        text.push_str(" returns ");
        text.push_str(&syntax_text(&signature.returns, &return_type));
    }
    let params = realm.new_array_value(params);
    Ok(realm.new_array_value(vec![Value::str(&signature.name), params, Value::str(&return_type), Value::str(&text)]))
}

pub(crate) fn cssom_function_declarations(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    let mut out = Vec::new();
    for decl in parse_declaration_list(&text) {
        if decl.important || (decl.name != "result" && !decl.name.starts_with("--")) {
            continue;
        }
        let value = tokens_to_css(&decl.value);
        out.push(realm.new_array_value(vec![Value::str(&decl.name), Value::str(&value), Value::Bool(false)]));
    }
    Ok(realm.new_array_value(out))
}

/// `cssomTypedValid(property, cssText)`: whether a Typed OM value may be
/// set on `property` (stricter than `CSS.supports()`: values the cascade
/// cannot confirm are rejected).
pub(crate) fn cssom_typed_valid(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?.to_ascii_lowercase();
    let tokens = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 1)?);
    rabbithole_style::install_supports_validator();
    if !rabbithole_css::supports::evaluate_property(&name, &tokens) {
        return Ok(Value::Bool(false));
    }
    let parts = rabbithole_style::values::components(&tokens);
    // Properties of keywords only, and of colors only.
    let keywords: &[&str] = match name.as_str() {
        "clip-rule" | "fill-rule" => &["nonzero", "evenodd"],
        "color-interpolation" => &["auto", "srgb", "linearrgb"],
        "stroke-linecap" => &["butt", "round", "square"],
        "stroke-linejoin" => &["miter", "miter-clip", "round", "bevel", "arcs"],
        "text-anchor" => &["start", "middle", "end"],
        "vector-effect" => &["none", "non-scaling-stroke", "non-scaling-size", "non-rotation", "fixed-position"],
        "paint-order" => &["normal", "fill", "stroke", "markers"],
        _ => &[],
    };
    if !keywords.is_empty() {
        let ok = parts.iter().all(|c| rabbithole_style::values::ident(c).is_some_and(|k| keywords.contains(&k.as_str())));
        return Ok(Value::Bool(ok));
    }
    if matches!(name.as_str(), "flood-color" | "lighting-color" | "stop-color") {
        let ok = matches!(parts.as_slice(), [c] if rabbithole_style::values::parse_color_component(c).is_some() || rabbithole_style::color_model::Spec::parse(c).is_some());
        return Ok(Value::Bool(ok));
    }
    // A numeric value must have a type the property takes.
    if let [c] = parts.as_slice() {
        // (Times, frequencies, resolutions and flexes only where a
        // property takes them.)
        if let [Token::Dimension(_, u)] = c {
            let u = u.to_ascii_lowercase();
            let takes = match u.as_str() {
                "s" | "ms" => name.contains("transition") || name.contains("animation"),
                "fr" => name.starts_with("grid-template") || name.starts_with("grid-auto") || name == "grid",
                "hz" | "khz" => false,
                "dpi" | "dpcm" | "dppx" | "x" => name == "image-resolution",
                _ => true,
            };
            if !takes {
                return Ok(Value::Bool(false));
            }
        }
        let numeric = matches!(c, [Token::Number(_) | Token::Dimension(..) | Token::Percentage(_)])
            || matches!(c, [Token::Function(f), ..] if rabbithole_style::color_calc::is_math_function(f));
        if numeric {
            let expect = rabbithole_style::specified_math::property_expect(&name, 1);
            if expect != rabbithole_style::specified_math::Expect::Any {
                let mut wrapped = vec![Token::Function("calc".into())];
                wrapped.extend_from_slice(c);
                wrapped.push(Token::CloseParen);
                if rabbithole_style::specified_math::serialize(&wrapped, expect).is_none() {
                    return Ok(Value::Bool(false));
                }
            }
        }
    }
    Ok(Value::Bool(rabbithole_style::cascade::supports_declaration(&name, &tokens) != Some(false)
        && rabbithole_style::cascade::supports_declaration(&name, &tokens).is_some()))
}

/// `cssomRegisteredSyntax(name)`: the syntax of a registered custom
/// property (`*` included), or null.
pub(crate) fn cssom_registered_syntax(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?;
    Ok(match rabbithole_style::registered::lookup(&name) {
        Some(r) => Value::str(&r.syntax.css_text(|s| s.to_string())),
        None => Value::Null,
    })
}

/// A CSS string literal.
fn css_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\{:x} ", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `cssomPropertyRule(prelude, block)`: an `@property` rule as
/// `[name, syntax, inherits, initialValue | null, cssText]`, or null when
/// its name or descriptors are invalid.
pub(crate) fn cssom_property_rule(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let prelude = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 0)?);
    let [Token::Ident(name)] = rabbithole_css::function::trim(&prelude) else { return Ok(Value::Null) };
    if !name.starts_with("--") || name.len() < 3 {
        return Ok(Value::Null);
    }
    let decls = parse_declaration_list(&arg_str(realm, args, 1)?);
    if rabbithole_style::registered::from_descriptors(&decls).is_none() {
        return Ok(Value::Null);
    }
    let find = |n: &str| decls.iter().rev().find(|d| d.name == n).map(|d| rabbithole_css::function::trim(&d.value).to_vec());
    let syntax = match find("syntax").as_deref() {
        Some([Token::String(s)]) => s.clone(),
        _ => return Ok(Value::Null),
    };
    let inherits = matches!(find("inherits").as_deref(), Some([Token::Ident(k)]) if k.eq_ignore_ascii_case("true"));
    let initial = find("initial-value").map(|v| tokens_to_css(&v));
    let mut text = String::from("@property ");
    push_escaped_ident(&mut text, name);
    text.push_str(&format!(" {{ syntax: {}; inherits: {inherits};", css_string(&syntax)));
    if let Some(v) = &initial {
        text.push_str(&format!(" initial-value: {v};"));
    }
    text.push_str(" }");
    Ok(realm.new_array_value(vec![
        Value::str(name),
        Value::str(&syntax),
        Value::Bool(inherits),
        initial.as_deref().map_or(Value::Null, Value::str),
        Value::str(&text),
    ]))
}

pub(crate) fn cssom_try_name(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let tokens = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 0)?);
    Ok(rabbithole_css::position_try::name(&tokens).map_or(Value::Null,Value::str))
}

pub(crate) fn cssom_try_descriptors(realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(realm.new_array_value(rabbithole_css::position_try::DESCRIPTORS.iter().map(|name| Value::str(name)).collect()))
}

pub(crate) fn cssom_namespace(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let tokens = rabbithole_css::Tokenizer::tokenize(&arg_str(realm, args, 0)?);
    Ok(match rabbithole_css::parse_namespace(&tokens) {
        Some((prefix, uri)) => realm.new_array_value(vec![Value::str(prefix), Value::str(uri)]),
        None => Value::Null,
    })
}

pub(crate) fn cssom_specified_value(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?;
    let value = arg_str(realm, args, 1)?;
    if !checked_property(&name) && !might_use_anchor(&value) && !might_use_custom_function(&value) && !might_use_math(&value) && !gradient_value(&name, &value) { return Ok(Value::str(&value)); }
    let tokens = rabbithole_css::Tokenizer::tokenize(&value);
    Ok(specified_value(&name, &tokens).map_or(Value::Null, |s| Value::str(&s)))
}

fn parse_style(n: NodeRef) -> DeclList {
    parse_style_text(&visible_style_attr(n).unwrap_or_default())
}

/// The `style` attribute as CSSOM sees it: absent when a CSP refused it.
fn visible_style_attr(n: NodeRef) -> Option<String> {
    if with_doc(n.doc, |doc| !doc.csp_blocked_style_attrs.is_empty() && doc.csp_blocked_style_attrs.contains(&n.node)) {
        return None;
    }
    get_attribute(n, "style")
}

/// The declarations of a style attribute value.
fn parse_style_text(text: &str) -> DeclList {
    let decls: Vec<Declaration> = parse_declaration_list(text);
    let mut list = DeclList { items: Vec::with_capacity(decls.len()) };
    for d in decls {
        if let Some(value) = specified_value(&d.name, &d.value) {
            // (Only color functions can keep their text: other declarations
            // are not serialized a second time on every parse.)
            let keeps = single_color_property(&d.name) && d.value.iter().any(|t| matches!(t, Token::Function(_)));
            let value = if keeps && keeps_source_text(&d.name, &tokens_to_css(&d.value)) { tokens_to_css(&d.value) } else { value };
            list.push(canonical_property_name(d.name),value,d.important);
        }
    }
    list
}

fn write_style(realm: &mut Realm, n: NodeRef, list: &DeclList) {
    if list.items.is_empty() {
        if get_attribute(n, "style").is_some() {
            set_attribute(realm, n, "style", Some(""));
        }
        return;
    }
    let text = list.css_text();
    set_attribute(realm, n, "style", Some(&text));
}

fn style_target(realm: &mut Realm, args: &[Value]) -> JsResult<NodeRef> {
    match node_of(realm, &arg(args, 0)) {
        Some(n) => Ok(n),
        None => Err(realm.throw_type_error("Illegal invocation")),
    }
}

fn key_of(realm: &mut Realm, args: &[Value]) -> Option<String> {
    match (arg(args, 1)).v() {
        V::String(s) => Some(s.to_rust_string()),
        V::Number(n) => Some(format!("{}", n)),
        _ => {
            let _ = realm;
            None
        }
    }
}

fn style_get(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = style_target(realm, args)?;
    let Some(key) = key_of(realm, args) else { return Ok(Value::Undefined) };
    let target = arg(args, 0);
    match key.as_str() {
        // The serialized declarations (not the attribute's source text).
        "cssText" => return Ok(Value::str(&if visible_style_attr(n).is_some() { parse_style(n).css_text() } else { String::new() })),
        "length" => return Ok(Value::Number(parse_style(n).items.len() as f64)),
        "parentRule" => return Ok(Value::Null),
        "setProperty" | "getPropertyValue" | "removeProperty" | "getPropertyPriority" | "item" | "toString" => {
            return realm.get_str(target, &key);
        }
        _ => {}
    }
    if let Ok(i) = key.parse::<usize>() {
        return Ok(parse_style(n).items.get(i).map(|(k, _, _)| Value::str(k)).unwrap_or(Value::Undefined));
    }
    let prop = camel_to_kebab(&key);
    let list = parse_style(n);
    Ok(Value::str(&list.value(&prop).0))
}

/// A `background-image` with gradients (canonicalized as specified).
fn gradient_value(prop: &str, value: &str) -> bool {
    (prop == "background-image" && value.contains("gradient("))
        || (matches!(prop, "background-image" | "border-image-source" | "content" | "mask-image" | "list-style-image") && value.contains("image-set("))
}

fn might_use_anchor(value: &str) -> bool {
    value.as_bytes().windows(6).any(|w| w.eq_ignore_ascii_case(b"anchor"))
}

/// Whether a value may contain a math function (CSS Values 4 §10) or a
/// URL request modifier: values the specified-value walker rewrites.
fn might_use_math(value: &str) -> bool {
    const NAMES: [&str; 28] = ["cross-origin(", "integrity(", "referrer-policy(", "calc(", "calc-size(", "calc-mix(", "min(", "max(", "clamp(", "round(", "mod(", "rem(", "abs(", "sign(", "sin(", "cos(", "tan(",
        "asin(", "acos(", "atan(", "atan2(", "pow(", "sqrt(", "hypot(", "log(", "exp(", "progress(", "-webkit-calc("];
    value.contains('(') && {
        let lower = value.to_ascii_lowercase();
        NAMES.iter().any(|n| lower.contains(n))
    }
}

fn might_use_custom_function(value: &str) -> bool {
    value.split("--").skip(1).any(|suffix| {
        let end = suffix.find(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '-'));
        end.is_some_and(|end| suffix.as_bytes()[end] == b'(')
    })
}

fn set_style_prop(realm: &mut Realm, n: NodeRef, prop: &str, value: &str, important: bool) {
    let value = value.trim();
    let serialized;
    let value = if !value.is_empty() && (checked_property(prop) || might_use_anchor(value) || might_use_custom_function(value) || might_use_math(value) || gradient_value(prop, value)) {
        let Some(v) = specified_value(prop, &rabbithole_css::Tokenizer::tokenize(value)) else { return };
        serialized = if keeps_source_text(prop, value) { value.to_string() } else { v };
        serialized.as_str()
    } else { value };
    let mut list = parse_style(n);
    list.remove(prop);
    if !value.is_empty() {
        list.push(prop.to_string(), value.to_string(), important);
    }
    write_style(realm, n, &list);
}

fn style_set(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = style_target(realm, args)?;
    let Some(key) = key_of(realm, args) else { return Ok(Value::Bool(true)) };
    let v = arg(args, 2);
    let value = if v.is_null() { String::new() } else { realm.to_rust_string(v)? };
    if key == "cssText" {
        // Parse, then set the attribute to the serialization.
        let list = parse_style_text(&value);
        let text = if list.items.is_empty() { String::new() } else { list.css_text() };
        set_attribute(realm, n, "style", Some(&text));
        return Ok(Value::Bool(true));
    }
    let prop = camel_to_kebab(&key);
    set_style_prop(realm, n, &prop, &value, false);
    Ok(Value::Bool(true))
}

fn style_has(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let target = arg(args, 0);
    let V::Object(id) = target.v() else { return Ok(Value::Bool(false)); };
    let key = realm.to_property_key(arg(args, 1))?;
    if realm.has_property(id, &key)? { return Ok(Value::Bool(true)); }
    let Some(name) = key_of(realm, args) else { return Ok(Value::Bool(false)); };
    if matches!(name.as_str(), "cssText" | "length" | "parentRule") { return Ok(Value::Bool(true)); }
    if let Ok(index) = name.parse::<usize>() {
        let n = style_target(realm, args)?;
        return Ok(Value::Bool(index.to_string() == name && index < parse_style(n).items.len()));
    }
    Ok(Value::Bool(rabbithole_style::cascade::recognizes_property(&camel_to_kebab(&name))))
}

fn style_own_keys(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = style_target(realm, args)?;
    let keys: Vec<Value> = parse_style(n).items.iter().map(|(k, _, _)| Value::str(&kebab_to_camel(k))).collect();
    Ok(realm.new_array_value(keys))
}

fn style_set_property(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "setProperty")?;
    if args.len() < 2 { return Err(realm.throw_type_error("setProperty requires a name and a value")); }
    let name = arg_str(realm, args, 0)?;
    let prop = prop_name(name.trim());
    let v = arg(args, 1);
    let value = if v.is_null() { String::new() } else { realm.to_rust_string(v)? };
    let priority = arg(args, 2);
    let prio = if priority.is_nullish() { String::new() } else { realm.to_rust_string(priority)? };
    if prop.starts_with("--") && name.bytes().any(|b| b.is_ascii_whitespace()) {
        return Ok(Value::Undefined);
    }
    if value.is_empty() || prio.is_empty() || prio.eq_ignore_ascii_case("important") {
        set_style_prop(realm, n, &prop, &value, !prio.is_empty());
    }
    Ok(Value::Undefined)
}

fn style_get_property_value(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getPropertyValue")?;
    let prop = prop_name(arg_str(realm, args, 0)?.trim());
    let list = parse_style(n);
    Ok(Value::str(&list.value(&prop).0))
}

fn style_get_property_priority(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getPropertyPriority")?;
    let prop = prop_name(arg_str(realm, args, 0)?.trim());
    let list = parse_style(n);
    Ok(Value::str(if list.value(&prop).1 { "important" } else { "" }))
}

fn style_remove_property(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "removeProperty")?;
    let prop = prop_name(arg_str(realm, args, 0)?.trim());
    let list = parse_style(n);
    let old = list.value(&prop).0;
    set_style_prop(realm, n, &prop, "", false);
    Ok(Value::str(&old))
}

fn style_item(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "item")?;
    let i = realm.to_number(arg(args, 0))?.max(0.0) as usize;
    Ok(Value::str(parse_style(n).items.get(i).map(|(k, _, _)| k.as_str()).unwrap_or("")))
}

fn style_to_string(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "toString")?;
    Ok(Value::str(&visible_style_attr(n).unwrap_or_default()))
}

/// The `element.style` proxy (cached on the wrapper).
pub(crate) fn style_object(realm: &mut Realm, wrapper: ObjectId, n: NodeRef) -> Value {
    let cached = get_hidden(realm, wrapper, "__style");
    if cached.is_object() {
        return cached;
    }
    let p = proto("CSSStyleDeclaration");
    let target = realm.new_object_with_proto(Some(p));
    crate::host::hold_node(realm, target, n);
    realm.set_class_name(target, "CSSStyleDeclaration");
    let proxy = make_proxy(realm, target, &[("get", style_get), ("set", style_set), ("has", style_has), ("ownKeys", style_own_keys)]);
    set_hidden(realm, wrapper, "__style", proxy.clone());
    proxy
}

// ------------------------------------------------------------ computed style

fn color_css(c: rabbithole_gfx::Color) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        // CSS Color 4 serializes a byte alpha with two decimal places if
        // that value round-trips to the same byte; otherwise use three.
        let alpha = f32::from(c.a) / 255.0;
        let short = (alpha * 100.0).round() / 100.0;
        let a = if (short * 255.0).round() as u8 == c.a { short } else { (alpha * 1000.0).round() / 1000.0 };
        format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, a)
    }
}

fn px(v: f32) -> String {
    // (`+ 0.0` turns a negative zero into zero.)
    format!("{}px", (v * 1000.0).round() / 1000.0 + 0.0)
}

fn length_css(l: &Length, base: f32) -> String {
    match l {
        Length::Px(v) => px(*v),
        Length::Percent(p) => px(base * p / 100.0),
        Length::Calc(v, p) => px(v + base * p / 100.0),
        Length::Math(_) => px(l.resolve_or_zero(base)),
        Length::Auto => "auto".into(),
        Length::MinContent => "min-content".into(),
        Length::MaxContent => "max-content".into(),
        Length::FitContent => "fit-content".into(),
    }
}

/// A length as computed (percentages stay percentages).
fn computed_length_css(l: &Length) -> String {
    match l {
        Length::Percent(p) => format!("{}%", images::number(*p)),
        Length::Calc(v, p) if *p == 0.0 => px(*v),
        Length::Calc(v, p) if *v == 0.0 => format!("{}%", images::number(*p)),
        Length::Calc(v, p) => format!("calc({}% + {})", images::number(*p), px(*v)),
        l => length_css(l, 0.0),
    }
}

/// A computed `mask-border-*` longhand.
fn mask_border_css(mb: rabbithole_style::MaskBorder, prop: &str) -> String {
    use rabbithole_style::{BorderImageRepeat, BorderImageWidth};
    let bi = &mb.image;
    let widths = |w: &[BorderImageWidth; 4]| quad(&w.iter().map(|w| match w {
        BorderImageWidth::Number(n) => images::number(*n),
        BorderImageWidth::Length(Length::Percent(p)) => format!("{}%", images::number(*p)),
        BorderImageWidth::Length(Length::Calc(v, p)) if *p == 0.0 => px(*v),
        BorderImageWidth::Length(Length::Calc(v, p)) if *v == 0.0 => format!("{}%", images::number(*p)),
        BorderImageWidth::Length(Length::Calc(v, p)) => format!("calc({}% + {})", images::number(*p), px(*v)),
        BorderImageWidth::Length(l) => length_css(l, 0.0),
        BorderImageWidth::Auto => "auto".into(),
    }).collect::<Vec<_>>());
    let repeat = |r: BorderImageRepeat| match r {
        BorderImageRepeat::Stretch => "stretch",
        BorderImageRepeat::Repeat => "repeat",
        BorderImageRepeat::Round => "round",
        BorderImageRepeat::Space => "space",
    };
    match prop {
        "mask-border-source" => images::image(&bi.source),
        "mask-border-slice" => {
            let v = quad(&bi.slice.iter().map(|l| match l {
                Length::Percent(p) => format!("{}%", images::number(*p)),
                l => images::number(l.resolve_or_zero(0.0)),
            }).collect::<Vec<_>>());
            if bi.fill { format!("{v} fill") } else { v }
        }
        "mask-border-width" => widths(&bi.width),
        "mask-border-outset" => widths(&bi.outset),
        "mask-border-repeat" => {
            if bi.repeat.0 == bi.repeat.1 { repeat(bi.repeat.0).into() } else { format!("{} {}", repeat(bi.repeat.0), repeat(bi.repeat.1)) }
        }
        _ => if mb.luminance { "luminance".into() } else { "alpha".into() },
    }
}

fn quad(values: &[String]) -> String {
    let mut count = values.len();
    if count == 4 && values[3] == values[1] { count = 3; }
    if count == 3 && values[2] == values[0] { count = 2; }
    if count == 2 && values[1] == values[0] { count = 1; }
    values[..count].join(" ")
}

fn padding_lengths(s: &ComputedStyle) -> [&Length; 4] {
    [&s.padding.top, &s.padding.right, &s.padding.bottom, &s.padding.left]
}

fn padding_css(s: &ComputedStyle, used: Option<[f32; 4]>) -> String {
    let lengths = padding_lengths(s);
    let values: [String; 4] = std::array::from_fn(|i| match (lengths[i], used) {
        (Length::Percent(_) | Length::Calc(..) | Length::Math(_), Some(edges)) => px(edges[i]),
        // (Without a percentage, a length: animated values below zero
        // are clamped, as padding cannot be negative.)
        (Length::Calc(v, p), None) if *p == 0.0 => px(v.max(0.0)),
        (Length::Px(v), _) => px(v.max(0.0)),
        (length, _) => position_css(length),
    });
    quad(&values)
}

fn display_css(d: Display) -> &'static str {
    match d {
        Display::None => "none",
        Display::Block => "block",
        Display::Inline => "inline",
        Display::InlineBlock => "inline-block",
        Display::ListItem => "list-item",
        Display::Flex => "flex",
        Display::InlineFlex => "inline-flex",
        Display::Grid => "grid",
        Display::InlineGrid => "inline-grid",
        Display::Table => "table",
        Display::InlineTable => "inline-table",
        Display::TableRow => "table-row",
        Display::TableRowGroup => "table-row-group",
        Display::TableHeaderGroup => "table-header-group",
        Display::TableFooterGroup => "table-footer-group",
        Display::TableCell => "table-cell",
        Display::TableCaption => "table-caption",
        Display::TableColumn => "table-column",
        Display::TableColumnGroup => "table-column-group",
        Display::FlowRoot => "flow-root",
        Display::Contents => "contents",
    }
}

fn anchor_style(node: NodeRef, prop: &str, frame: Option<u64>, style: std::rc::Rc<ComputedStyle>) -> std::rc::Rc<ComputedStyle> {
    if (rabbithole_style::props::anchor_length::property(prop).is_some() && style.has_anchor_lengths())
        || (style.position_try_fallbacks.is_some() && rabbithole_css::position_try::DESCRIPTORS.contains(&prop)) {
        return with_env(|env| env.anchor_style(frame,node.node)).unwrap_or(style);
    }
    style
}

/// The physical property a flow-relative (logical) one maps to in the
/// element's writing mode and direction (CSS Logical 1 §4), or None.
fn physical_property(prop: &str, mode: rabbithole_style::WritingMode, rtl: bool) -> Option<String> {
    use rabbithole_style::WritingMode;
    let vertical = mode != WritingMode::HorizontalTb;
    let (block_start, block_end) = match mode {
        WritingMode::HorizontalTb => ("top", "bottom"),
        WritingMode::VerticalRl => ("right", "left"),
        WritingMode::VerticalLr | WritingMode::SidewaysLr => ("left", "right"),
    };
    let (inline_start, inline_end) = match (mode, rtl) {
        (WritingMode::HorizontalTb, false) => ("left", "right"),
        (WritingMode::HorizontalTb, true) => ("right", "left"),
        (WritingMode::SidewaysLr, false) => ("bottom", "top"),
        (WritingMode::SidewaysLr, true) => ("top", "bottom"),
        (_, false) => ("top", "bottom"),
        (_, true) => ("bottom", "top"),
    };
    let (inline_dim, block_dim) = if vertical { ("height", "width") } else { ("width", "height") };
    match prop {
        "inline-size" => return Some(inline_dim.into()),
        "block-size" => return Some(block_dim.into()),
        "min-inline-size" => return Some(format!("min-{inline_dim}")),
        "min-block-size" => return Some(format!("min-{block_dim}")),
        "max-inline-size" => return Some(format!("max-{inline_dim}")),
        "max-block-size" => return Some(format!("max-{block_dim}")),
        _ => {}
    }
    // Corners: border-<block>-<inline>-radius.
    let corner = |b: &str, i: &str| {
        let v = if b == "start" { block_start } else { block_end };
        let h = if i == "start" { inline_start } else { inline_end };
        // The physical corner names its vertical side first.
        let (y, x) = if matches!(v, "top" | "bottom") { (v, h) } else { (h, v) };
        format!("border-{y}-{x}-radius")
    };
    for (b, i) in [("start", "start"), ("start", "end"), ("end", "start"), ("end", "end")] {
        if prop == format!("border-{b}-{i}-radius") {
            return Some(corner(b, i));
        }
    }
    let side = |s: &str| match s {
        "block-start" => Some(block_start),
        "block-end" => Some(block_end),
        "inline-start" => Some(inline_start),
        "inline-end" => Some(inline_end),
        _ => None,
    };
    for (prefix, suffix) in [("margin-", ""), ("padding-", ""), ("inset-", ""), ("border-", "-width"), ("border-", "-style"), ("border-", "-color"), ("scroll-margin-", ""), ("scroll-padding-", "")] {
        let Some(rest) = prop.strip_prefix(prefix) else { continue };
        let Some(logical) = rest.strip_suffix(suffix).filter(|_| !suffix.is_empty() || !rest.contains("-width") && !rest.contains("-style") && !rest.contains("-color")) else { continue };
        if let Some(physical) = side(logical) {
            return Some(if prefix == "inset-" { physical.to_string() } else { format!("{prefix}{physical}{suffix}") });
        }
    }
    None
}

/// Computed value of `prop` for a node, as a CSS string.
pub(crate) fn computed_value(n: NodeRef, prop: &str) -> Option<String> {
    // SVG painting properties: declared tokens, inherited here.
    if n.doc == 0 && svg::handles(prop) {
        let mut chain = Vec::new();
        let mut cur = Some(n.node);
        while let Some(node) = cur {
            if with_doc(0, |doc| doc.element(node).is_some()) {
                // (The presentation attribute of an SVG element, except an
                // animation element's own fill.)
                let attribute = with_doc(0, |doc| doc.element(node).filter(|e| e.ns == rabbithole_dom::Namespace::Svg
                    && !(prop == "fill" && matches!(e.tag.as_str(), "animate" | "animateMotion" | "animateTransform" | "set")))
                    .and_then(|e| e.attr(prop).map(str::to_string)));
                match with_env(|env| env.computed_style(node)) {
                    Some(s) => chain.push((s, attribute)),
                    None if chain.is_empty() => return None,
                    None => break,
                }
            }
            cur = with_doc(0, |doc| doc.flat_parent(node));
        }
        return svg::computed(prop, &chain);
    }
    // Geometry and transform presentation attributes of SVG elements.
    if n.doc == 0 && matches!(prop, "cx" | "cy" | "r" | "rx" | "ry" | "x" | "y" | "width" | "height" | "transform") {
        let names = [prop, "gradientTransform", "patternTransform"];
        let element = with_doc(0, |doc| doc.element(n.node).filter(|e| e.ns == rabbithole_dom::Namespace::Svg)
            .map(|e| (e.tag.clone(), names.map(|k| e.attr(k).map(str::to_string)))));
        if let Some((tag, values)) = element {
            if let Some(s) = with_env(|env| env.computed_style(n.node)) {
                let attr = |name: &str| names.iter().position(|k| *k == name).and_then(|i| values[i].clone());
                if let Some(v) = svg::geometry_attribute(&tag, prop, &attr, &s) {
                    return Some(v);
                }
            }
        }
    }
    // Border shorthands: their sides' width, style and color, when the
    // sides agree.
    // Flow-relative border shorthands: their sides (in the element's
    // writing mode) when they agree.
    if prop.starts_with("border-block") || prop.starts_with("border-inline") {
        if let Some(sides) = border_sides(prop) {
            let parts: Option<Vec<Vec<String>>> = sides.iter().map(|side| side.iter().map(|l| computed_value(n, l)).collect()).collect();
            if let Some(parts) = parts {
                return Some(if parts.windows(2).all(|w| w[0] == w[1]) { parts[0].join(" ") } else { String::new() });
            }
        }
    }
    // Flow-relative box shorthands combine their longhands.
    if let Some(longhands) = box_longhands(prop).filter(|_| prop.contains("-block") || prop.contains("-inline") || matches!(prop, "margin" | "inset" | "border-width" | "border-style")) {
        let values: Vec<String> = longhands.iter().map(|l| computed_value(n, l)).collect::<Option<_>>()?;
        let texts: Vec<&str> = values.iter().map(String::as_str).collect();
        return Some(combine_box(&texts).unwrap_or_default());
    }
    // Flow-relative properties read their physical associates.
    if prop.contains("inline") || prop.contains("block") || prop.starts_with("border-start-") || prop.starts_with("border-end-") {
        let style = match frame_id_of(n.doc) {
            Some(frame) => with_env(|env| env.frame_computed_style(frame, n.node)),
            None if n.doc == 0 => with_env(|env| env.computed_style(n.node)),
            None => None,
        };
        if let Some(physical) = style.and_then(|s| physical_property(prop, s.writing_mode, s.direction == rabbithole_style::Direction::Rtl)) {
            return computed_value(n, &physical);
        }
    }
    if let Some(frame) = frame_id_of(n.doc) {
        // A same-origin frame's document. Grid templates have a dedicated
        // final-layout query; the other existing frame values use style.
        let s = with_env(|env| env.frame_computed_style(frame, n.node))?;
        let s = anchor_style(n,prop,Some(frame),s);
        if let Some(rows) = grid::axis(prop).filter(|_| matches!(s.display, Display::Grid | Display::InlineGrid)) {
            if let Some(tracks) = with_env(|env| env.frame_used_grid_tracks(frame, n.node, rows)) {
                return Some(grid::used(&tracks));
            }
        }
        if let Some(value) = resolved_inset(n, &s, prop) { return Some(value); }
        return Some(computed_from_style(&s, prop, Default::default(), Default::default()));
    }
    if n.doc != 0 {
        return None;
    }
    // Style first (cheap: computed on demand when the DOM changed); the
    // layout box only when the value actually depends on it, so scripts
    // that interleave style writes and reads don't force full layouts.
    let style = with_env(|env| env.computed_style(n.node));
    let s = anchor_style(n,prop,None,style?);
    if let Some(value) = resolved_inset(n, &s, prop) { return Some(value); }
    let pct = |l: &rabbithole_style::Length| matches!(l, rabbithole_style::Length::Percent(_) | rabbithole_style::Length::Calc(..) | rabbithole_style::Length::Math(_));
    let needs_box = match prop {
        "grid-template-columns" | "grid-template-rows" => true,
        "width" | "height" | "inline-size" | "block-size" => true,
        "transform" => !s.transform.is_empty(),
        "transform-origin" => pct(&s.transform_origin.0) || pct(&s.transform_origin.1),
        "perspective-origin" => s.transform3d.as_ref().is_some_and(|t| pct(&t.perspective_origin.0) || pct(&t.perspective_origin.1)),
        "margin-top" => pct(&s.margin.top),
        "margin-right" => pct(&s.margin.right),
        "margin-bottom" => pct(&s.margin.bottom),
        "margin-left" => pct(&s.margin.left),
        "padding" => !matches!(s.display, Display::None | Display::Contents) && padding_lengths(&s).into_iter().any(pct),
        "padding-top" => pct(&s.padding.top),
        "padding-right" => pct(&s.padding.right),
        "padding-bottom" => pct(&s.padding.bottom),
        "padding-left" => pct(&s.padding.left),
        "min-width" => pct(&s.min_width),
        "max-width" => pct(&s.max_width),
        "min-height" => pct(&s.min_height),
        "max-height" => pct(&s.max_height),
        _ => false,
    };
    let s = if needs_box {
        // Geometry needs an up-to-date layout (and the style it used).
        let (st, _) = with_env(|env| {
            env.ensure_layout();
            (env.computed_style(n.node), ())
        });
        st.map_or(s, |style| anchor_style(n,prop,None,style))
    } else {
        s
    };
    if let Some(rows) = grid::axis(prop) {
        // Legacy internal layout (for example frameset) may use Grid boxes
        // without making the element a CSS grid container.
        let used = if matches!(s.display, Display::Grid | Display::InlineGrid) {
            with_env(|env| env.used_grid_tracks(n.node, rows))
        } else { None };
        return Some(used
            .map(|tracks| grid::used(&tracks))
            .unwrap_or_else(|| grid::computed(if rows { &s.grid_template_rows } else { &s.grid_template_columns })));
    }
    // Percentage margins and paddings resolve to their used values (of
    // grid items, against the grid area).
    if prop == "padding" && needs_box {
        let used = with_env(|env| env.used_box_edges(n.node)).map(|(_, padding)| padding);
        return Some(padding_css(&s, used));
    }
    let edge = match prop {
        "margin-top" => Some((true, 0)), "margin-right" => Some((true, 1)), "margin-bottom" => Some((true, 2)), "margin-left" => Some((true, 3)),
        "padding-top" => Some((false, 0)), "padding-right" => Some((false, 1)), "padding-bottom" => Some((false, 2)), "padding-left" => Some((false, 3)),
        _ => None,
    };
    if let Some((margin, i)) = edge.filter(|_| needs_box) {
        if let Some((m, p)) = with_env(|env| env.used_box_edges(n.node)) {
            return Some(px(if margin { m[i] } else { p[i] }));
        }
    }
    let rect = if needs_box { with_env(|env| env.node_rect(n.node)) } else { None };
    if needs_box && matches!(prop, "width" | "height") && rect.is_none() {
        // No layout box: the resolved value is the computed value.
        let l = if prop == "width" { &s.width } else { &s.height };
        return Some(computed_length_css(l));
    }
    let r = rect.unwrap_or_default();
    let pct_padding = padding_lengths(&s).into_iter().any(pct);
    let cb = if needs_box && prop != "transform" && (!matches!(prop, "width" | "height" | "inline-size" | "block-size") || pct_padding) {
        containing_block(n, s.position, false)
    } else {
        Default::default()
    };
    Some(computed_from_style(&s, prop, r, cb))
}

/// A computed value read from a style alone (no layout box).
pub(crate) fn computed_value_of_style(s: &ComputedStyle, prop: &str) -> String {
    computed_from_style(s, prop, Default::default(), Default::default())
}

fn layout_rect(n: NodeRef) -> Option<rabbithole_gfx::Rect> {
    if n.doc == 0 {
        return with_env(|env| env.node_rect(n.node));
    }
    frame_id_of(n.doc).and_then(|frame| with_env(|env| env.frame_node_rect(frame, n.node)))
}

/// CSSOM returns the computed inset for unpositioned elements and elements
/// without a layout box. Positioned boxes resolve percentages, and relative
/// and absolutely positioned boxes also expose used values for auto insets.
fn resolved_inset(n: NodeRef, s: &ComputedStyle, prop: &str) -> Option<String> {
    let (value, opposite, vertical, start) = match prop {
        "top" => (&s.inset.top, &s.inset.bottom, true, true),
        "bottom" => (&s.inset.bottom, &s.inset.top, true, false),
        "left" => (&s.inset.left, &s.inset.right, false, true),
        "right" => (&s.inset.right, &s.inset.left, false, false),
        _ => return None,
    };
    if s.position == Position::Static || matches!(s.display, Display::None | Display::Contents)
        || matches!(value, Length::Px(_)) || (value.is_auto() && s.position == Position::Sticky) {
        return Some(position_css(value));
    }
    let Some(rect) = layout_rect(n) else { return Some(position_css(value)); };
    let cb = containing_block(n, s.position, true);
    let base = if vertical { cb.h } else { cb.w };
    if !value.is_auto() && !value.is_anchor_query() { return Some(length_css(value, base)); }
    if s.position == Position::Relative {
        let offset = -opposite.resolve_or_zero(base);
        return Some(px(if offset == 0.0 { 0.0 } else { offset }));
    }
    let (origin, extent, margin_start, margin_end) = if vertical {
        (rect.y - cb.y, rect.h, s.margin.top, s.margin.bottom)
    } else {
        (rect.x - cb.x, rect.w, s.margin.left, s.margin.right)
    };
    let offset = if start { origin - margin_start.resolve_or_zero(cb.w) } else { base - origin - extent - margin_end.resolve_or_zero(cb.w) };
    Some(px(offset))
}

/// The containing block of `node` (after layout), the base of its
/// percentage margins, padding, insets and min/max sizes: the padding box
/// of the nearest positioned ancestor for absolute positioning, the
/// viewport for fixed, else the parent's content box.
fn containing_block(n: NodeRef, position: Position, sticky_inset: bool) -> rabbithole_gfx::Rect {
    let viewport = || {
        let (w, h) = with_env(|env| {
            if n.doc == 0 { env.viewport() } else { frame_id_of(n.doc).and_then(|frame| env.frame_viewport(frame)).unwrap_or_default() }
        });
        rabbithole_gfx::Rect { x: 0.0, y: 0.0, w, h }
    };
    let out_of_flow = matches!(position, Position::Fixed | Position::Absolute);
    let mut cur = with_doc(n.doc, |doc| doc.flat_parent(n.node));
    while let Some(p) = cur {
        let is_element = with_doc(n.doc, |doc| doc.element(p).is_some());
        if !is_element {
            break;
        }
        let ps = with_env(|env| {
            if n.doc == 0 { env.computed_style(p) } else { frame_id_of(n.doc).and_then(|frame| env.frame_computed_style(frame, p)) }
        });
        if let Some(ps) = ps.filter(|ps| ps.display != Display::Contents && match position {
            Position::Fixed => ps.establishes_fixed_containing_block(),
            Position::Absolute => ps.position != Position::Static || ps.establishes_fixed_containing_block(),
            Position::Sticky if sticky_inset => [ps.overflow_x, ps.overflow_y].into_iter()
                .any(|o| !matches!(o, rabbithole_style::Overflow::Visible | rabbithole_style::Overflow::Clip)),
            _ => ps.display != Display::Inline,
        }) {
            if let Some(pr) = layout_rect(NodeRef { doc: n.doc, node: p }) {
                let b = &ps.border_width;
                let (mut x, mut y, mut w, mut h) = (pr.x + b.left, pr.y + b.top, pr.w - b.left - b.right, pr.h - b.top - b.bottom);
                if !out_of_flow {
                    let pw = w;
                    let pad = &ps.padding;
                    let (pl, pt) = (pad.left.resolve_or_zero(pw), pad.top.resolve_or_zero(pw));
                    x += pl;
                    y += pt;
                    w -= pl + pad.right.resolve_or_zero(pw);
                    h -= pt + pad.bottom.resolve_or_zero(pw);
                }
                return rabbithole_gfx::Rect { x, y, w: w.max(0.0), h: h.max(0.0) };
            }
        }
        cur = with_doc(n.doc, |doc| doc.flat_parent(p));
    }
    viewport()
}

/// A computed value from the style (and the border box `r` and the
/// containing block `cb`, for values that depend on layout).
fn computed_from_style(s: &ComputedStyle, prop: &str, r: rabbithole_gfx::Rect, cb: rabbithole_gfx::Rect) -> String {
    // Border shorthands: their sides' width, style and color, when the
    // sides agree.
    if let Some(sides) = border_sides(prop) {
        let parts: Vec<Vec<String>> = sides.iter().map(|side| side.iter().map(|l| computed_from_style(s, l, r, cb)).collect()).collect();
        return if parts.windows(2).all(|w| w[0] == w[1]) && parts[0].iter().all(|v| !v.is_empty()) { parts[0].join(" ") } else { String::new() };
    }
    if let Some(value) = gaps::computed(s, prop) { return value; }
    if let Some(value) = rabbithole_style::props::keyword_props::computed(s, prop) { return value; }
    match prop {
        "font-palette" => return s.rare.as_ref().and_then(|r| r.font_palette().map(|p| &**p)).unwrap_or("normal").to_string(),
        "hyphenate-limit-chars" => return hyphenate_chars_css(s.rare().hyphenate_limit_chars()),
        "hyphenate-limit-lines" => return s.rare.as_ref().and_then(|r| r.hyphenate_limit_lines()).map_or_else(|| "no-limit".to_string(), |n| n.to_string()),
        "shape-image-threshold" => return images::number(s.rare.as_ref().map_or(0.0, |r| r.shape_image_threshold())),
        _ => {}
    }
    if scroll_edge_property(prop) {
        let edges = s.rare.as_ref().and_then(|r| r.scroll()).cloned().unwrap_or_default();
        let padding = prop.starts_with("scroll-padding");
        let one = |i: usize| if padding {
            match edges.padding[i] { Length::Auto => "auto".to_string(), l => position_css(&l) }
        } else { px(edges.margin[i]) };
        let side = match prop.rsplit('-').next() { Some("top") => Some(0), Some("right") => Some(1), Some("bottom") => Some(2), Some("left") => Some(3), _ => None };
        match side {
            Some(i) => return one(i),
            None if matches!(prop, "scroll-padding" | "scroll-margin") => {
                let v = [one(0), one(1), one(2), one(3)];
                return combine_box(&[&v[0], &v[1], &v[2], &v[3]]).unwrap_or_default();
            }
            None => {}
        }
    }
    if let Some(value) = alignment::computed(s, prop) { return value; }
    if let Some(value) = keywords::computed(s, prop) { return value; }
    if let Some(value) = fonts::computed(s, prop, &|| computed_from_style(s, "font-family", r, cb)) { return value; }
    match prop {
        "grid-template-columns" => grid::computed(&s.grid_template_columns),
        "grid-template-rows" => grid::computed(&s.grid_template_rows),
        "grid-auto-columns" => grid::auto_tracks(&s.grid_auto_columns),
        "grid-auto-rows" => grid::auto_tracks(&s.grid_auto_rows),
        "grid-auto-flow" => rabbithole_style::props::grid_css::auto_flow_css(s.grid_auto_flow).into(),
        "grid-template-areas" => rabbithole_style::props::grid_css::areas_computed(&s.grid_template_areas),
        "grid-row-start" => rabbithole_style::props::grid_css::line_css(&s.grid_row_start),
        "grid-row-end" => rabbithole_style::props::grid_css::line_css(&s.grid_row_end),
        "grid-column-start" => rabbithole_style::props::grid_css::line_css(&s.grid_column_start),
        "grid-column-end" => rabbithole_style::props::grid_css::line_css(&s.grid_column_end),
        "grid-lanes-direction" => rabbithole_style::props::grid_css::lanes_direction_css(&s.grid_lanes_direction),
        "grid-lanes-pack" => if s.grid_lanes_dense { "dense" } else { "normal" }.into(),
        "fit-tolerance" | "flow-tolerance" => match s.fit_tolerance {
            None => "normal".into(),
            Some(rabbithole_style::Length::Px(v)) if v.is_infinite() => "infinite".into(),
            Some(l) => position_css(&l),
        },
        "grid-row" | "grid-column" | "grid-area" | "grid-lanes" | "grid-template" | "grid" => {
            let get = |l: &str| Some(computed_from_style(s, l, r, cb));
            rabbithole_style::props::grid_css::shorthand(prop, &get).unwrap_or_default()
        }
        "display" => display_css(s.display).to_string(),
        "overlay" => if s.overlay { "auto" } else { "none" }.into(),
        "reading-flow" => s.reading_flow.keyword().to_string(),
        "reading-order" => s.reading_order.to_string(),
        "table-layout" => if s.table_layout_fixed { "fixed" } else { "auto" }.into(),
        "border-collapse" => if s.border_collapse { "collapse" } else { "separate" }.into(),
        "border-spacing" => {
            let (horizontal, vertical) = s.border_spacing;
            if horizontal == vertical { px(horizontal) } else { format!("{} {}", px(horizontal), px(vertical)) }
        }
        "caption-side" => if s.caption_side_bottom { "bottom" } else { "top" }.into(),
        "empty-cells" => if s.empty_cells_hide { "hide" } else { "show" }.into(),
        "column-count" => s.column_count.map_or_else(|| "auto".into(), |n| n.to_string()),
        "column-width" => s.column_width.map_or_else(|| "auto".into(), px),
        "columns" => {
            let wc = match (s.column_width, s.column_count) {
                (None, None) => "auto".into(),
                (Some(w), None) => px(w),
                (None, Some(n)) => n.to_string(),
                (Some(w), Some(n)) => format!("{} {n}", px(w)),
            };
            match s.column_height {
                Some(h) => format!("{wc} / {}", px(h)),
                None => wc,
            }
        }
        "column-height" => s.column_height.map_or_else(|| "auto".into(), px),
        "column-wrap" => ["auto", "nowrap", "wrap"][s.column_wrap.min(2) as usize].into(),
        "column-fill" => if s.column_fill_auto { "auto" } else { "balance" }.into(),
        "column-span" => if s.column_span_all { "all" } else { "none" }.into(),
        "column-rule-width" => px(s.column_rule_width),
        "column-rule-style" => rabbithole_style::props::multicol::rule_style_css(s.column_rule_style_kw).into(),
        "column-rule-color" => color_css(s.column_rule_color.unwrap_or(s.color)),
        // (Lists of gap decorations have no shorthand form.)
        "column-rule" if s.column_rule_list != 0 => String::new(),
        "column-rule" => {
            let kw = rabbithole_style::props::multicol::rule_style_css(s.column_rule_style_kw);
            let color = color_css(s.column_rule_color.unwrap_or(s.color));
            if kw == "none" { format!("{} {color}", px(s.column_rule_width)) } else { format!("{} {kw} {color}", px(s.column_rule_width)) }
        }
        "break-before" => rabbithole_style::props::multicol::break_css(s.break_before).into(),
        "break-after" => rabbithole_style::props::multicol::break_css(s.break_after).into(),
        "break-inside" => rabbithole_style::props::multicol::break_css(s.break_inside).into(),
        "orphans" => s.orphans.to_string(),
        "widows" => s.widows.to_string(),
        "column-gap" | "grid-column-gap" => {
            if s.column_gap_normal { "normal".into() } else { position_css(&s.column_gap) }
        }
        "row-gap" | "grid-row-gap" => {
            if s.row_gap_normal { "normal".into() } else { position_css(&s.row_gap) }
        }
        "gap" | "grid-gap" => {
            let (row, column) = (computed_from_style(s, "row-gap", r, cb), computed_from_style(s, "column-gap", r, cb));
            if row == column { row } else { format!("{row} {column}") }
        }
        "flex-basis" => if s.flex_basis_content { "content".into() } else { position_css(&s.flex_basis) },
        "flex" => format!("{} {} {}", effects::num(s.flex_grow), effects::num(s.flex_shrink), computed_from_style(s, "flex-basis", r, cb)),
        "shape-outside" => shapes::computed(s.shape_outside.as_deref(), s.shape_outside_position_explicit, rabbithole_style::ShapeBox::Margin),
        "shape-margin" => position_css(&s.shape_margin),
        "offset-path" => match (&s.motion().ray, s.motion().path.as_deref()) {
            (Some(r), Some(rabbithole_style::ClipPath::Box(b))) => shapes::ray(r, *b),
            _ => shapes::computed(s.motion().path.as_deref(),s.motion().explicit_center,rabbithole_style::ShapeBox::Border),
        },
        "offset-distance" => position_css(&s.motion().distance),
        "offset-rotate" => {
            let v = s.motion().rotate;
            if v.follows_path && v.degrees == 0.0 { "auto".into() }
            else { format!("{}{}deg", if v.follows_path { "auto " } else { "" }, fmt_num(v.degrees)) }
        }
        "offset-position" | "offset-anchor" => {
            use rabbithole_style::props::motion::OffsetPosition;
            match if prop == "offset-position" { s.motion().position } else { s.motion().anchor } {
                OffsetPosition::Auto => "auto".into(), OffsetPosition::Normal => "normal".into(),
                OffsetPosition::Coordinates(x,y) => format!("{} {}",position_css(&x),position_css(&y)),
            }
        }
        "position-try" => s.position_try_order.shorthand_css(s.position_try_fallbacks.as_deref().unwrap_or_default(),true),
        "position-try-order" => s.position_try_order.css().into(),
        "position-try-fallbacks" => rabbithole_style::props::anchor::TryOption::list_css(s.position_try_fallbacks.as_deref().unwrap_or_default(),true),
        "position-area" => s.position_area.to_css(true),
        "anchor-scope" => s.anchor_scope.to_css(),
        "anchor-name" => s.anchor_names.as_ref().map_or_else(|| "none".into(),|names| names.join(", ")),
        "position-anchor" => s.position_anchor.as_deref().unwrap_or("auto").into(),
        "position" => match s.position {
            Position::Static => "static",
            Position::Relative => "relative",
            Position::Absolute => "absolute",
            Position::Fixed => "fixed",
            Position::Sticky => "sticky",
        }
        .to_string(),
        "visibility" => if s.visibility_collapse && s.visibility == rabbithole_style::Visibility::Hidden { "collapse".into() } else if s.visibility == rabbithole_style::Visibility::Hidden { "hidden".into() } else { "visible".into() },
        "opacity" => format!("{}", s.opacity),
        "color" => s.color_components.as_ref().map_or_else(|| color_css(s.color), |c| c.to_css()),
        "background-color" => s.background_color_components.as_ref().map_or_else(|| color_css(s.background_color), |c| c.to_css()),
        "border-color" => {
            let colors = [s.border_color.top, s.border_color.right, s.border_color.bottom, s.border_color.left];
            let count = if colors[1] != colors[3] { 4 }
                else if colors[0] != colors[2] { 3 }
                else if colors[0] != colors[1] { 2 }
                else { 1 };
            colors[..count].iter().copied().map(color_css).collect::<Vec<_>>().join(" ")
        }
        "border-top-color" => color_css(s.border_color.top),
        "border-right-color" => color_css(s.border_color.right),
        "border-bottom-color" => color_css(s.border_color.bottom),
        "border-left-color" => color_css(s.border_color.left),
        "font-size" => px(s.font_size),
        "font-weight" => format!("{}", s.font_weight),
        "font-style" => fonts::style_css(s),
        "font-family" => {
            if s.font_family_list.is_empty() {
                match s.font_family {
                    rabbithole_gfx::Family::Sans => "sans-serif".into(),
                    rabbithole_gfx::Family::Serif => "serif".into(),
                    rabbithole_gfx::Family::Mono => "monospace".into(),
                }
            } else {
                s.font_family_list.iter().map(|f| fonts::family_name_css(f)).collect::<Vec<_>>().join(", ")
            }
        }
        "line-height" => s.line_height.map(px).unwrap_or_else(|| "normal".into()),
        "width" => px(r.w - s.border_width.left - s.border_width.right - s.padding.left.resolve_or_zero(cb.w) - s.padding.right.resolve_or_zero(cb.w)),
        "height" => px(r.h - s.border_width.top - s.border_width.bottom - s.padding.top.resolve_or_zero(cb.w) - s.padding.bottom.resolve_or_zero(cb.w)),
        "margin-top" => length_css(&s.margin.top, cb.w),
        "margin-right" => length_css(&s.margin.right, cb.w),
        "margin-bottom" => length_css(&s.margin.bottom, cb.w),
        "margin-left" => length_css(&s.margin.left, cb.w),
        "padding" => padding_css(s, None),
        "padding-top" => length_css(&s.padding.top, cb.w),
        "padding-right" => length_css(&s.padding.right, cb.w),
        "padding-bottom" => length_css(&s.padding.bottom, cb.w),
        "padding-left" => length_css(&s.padding.left, cb.w),
        "border-top-width" => px(s.border_width.top),
        "border-right-width" => px(s.border_width.right),
        "border-bottom-width" => px(s.border_width.bottom),
        "border-left-width" => px(s.border_width.left),
        "top" => length_css(&s.inset.top, cb.h),
        "left" => length_css(&s.inset.left, cb.w),
        "right" => length_css(&s.inset.right, cb.w),
        "bottom" => length_css(&s.inset.bottom, cb.h),
        "z-index" => s.z_index.map(|z| z.to_string()).unwrap_or_else(|| "auto".into()),
        "overflow" | "overflow-x" | "overflow-y" => {
            let word = |o: rabbithole_style::Overflow| match o {
                rabbithole_style::Overflow::Visible => "visible",
                rabbithole_style::Overflow::Hidden => "hidden",
                rabbithole_style::Overflow::Scroll => "scroll",
                rabbithole_style::Overflow::Auto => "auto",
                rabbithole_style::Overflow::Clip => "clip",
            };
            match prop {
                "overflow-y" => word(s.overflow_y).to_string(),
                "overflow-x" => word(s.overflow_x).to_string(),
                _ if s.overflow_x == s.overflow_y => word(s.overflow_x).to_string(),
                _ => format!("{} {}", word(s.overflow_x), word(s.overflow_y)),
            }
        }
        "list-style-type" => {
            use rabbithole_style::ListStyleType::*;
            match s.list_style_type {
                None => "none", Disc => "disc", Circle => "circle", Square => "square",
                Decimal => "decimal", DecimalLeadingZero => "decimal-leading-zero",
                LowerAlpha => "lower-alpha", UpperAlpha => "upper-alpha",
                LowerRoman => "lower-roman", UpperRoman => "upper-roman",
            }.into()
        }
        "text-align" => match s.text_align {
            rabbithole_style::TextAlign::Start => "start",
            rabbithole_style::TextAlign::End => "end",
            rabbithole_style::TextAlign::Left => "left",
            rabbithole_style::TextAlign::Right => "right",
            rabbithole_style::TextAlign::Center => "center",
            rabbithole_style::TextAlign::Justify => "justify",
        }
        .to_string(),
        "white-space" => match s.white_space {
            rabbithole_style::WhiteSpace::Normal => "normal",
            rabbithole_style::WhiteSpace::Nowrap => "nowrap",
            rabbithole_style::WhiteSpace::Pre => "pre",
            rabbithole_style::WhiteSpace::PreWrap => "pre-wrap",
            rabbithole_style::WhiteSpace::BreakSpaces => "break-spaces",
            rabbithole_style::WhiteSpace::PreLine => "pre-line",
        }
        .to_string(),
        "box-sizing" => if s.box_sizing == rabbithole_style::BoxSizing::BorderBox { "border-box".into() } else { "content-box".into() },
        "float" => match s.float {
            rabbithole_style::Float::None => "none",
            rabbithole_style::Float::Left => "left",
            rabbithole_style::Float::Right => "right",
        }
        .to_string(),
        "flex-direction" => match s.flex_direction {
            rabbithole_style::FlexDirection::Row => "row",
            rabbithole_style::FlexDirection::RowReverse => "row-reverse",
            rabbithole_style::FlexDirection::Column => "column",
            rabbithole_style::FlexDirection::ColumnReverse => "column-reverse",
        }
        .to_string(),
        "pointer-events" => s.pointer_events.as_str().into(),
        "cursor" => s.cursor.into(),
        "transform" => {
            if s.transform.is_empty() {
                "none".into()
            } else if s.transform.iter().all(rabbithole_style::TransformOp::is_2d) {
                let m = rabbithole_style::transform_matrix(&s.transform, r.w, r.h, s.font_size);
                format!("matrix({}, {}, {}, {}, {}, {})", m[0], m[1], m[2], m[3], m[4], m[5])
            } else {
                let m = rabbithole_gfx::mat4::to_css(&rabbithole_style::transform_matrix_3d(&s.transform, r.w, r.h));
                if rabbithole_gfx::mat4::is_2d(&rabbithole_gfx::mat4::from_css(&m)) {
                    format!("matrix({}, {}, {}, {}, {}, {})", m[0], m[1], m[4], m[5], m[12], m[13])
                } else {
                    format!("matrix3d({})", m.iter().map(|v| format!("{}", v)).collect::<Vec<_>>().join(", "))
                }
            }
        }
        "transform-box" => match s.transform3d.as_ref().map(|t| t.transform_box).unwrap_or_default() {
            rabbithole_style::TransformBox::ContentBox => "content-box",
            rabbithole_style::TransformBox::BorderBox => "border-box",
            rabbithole_style::TransformBox::FillBox => "fill-box",
            rabbithole_style::TransformBox::StrokeBox => "stroke-box",
            rabbithole_style::TransformBox::ViewBox => "view-box",
        }
        .to_string(),
        "transform-style" => if s.preserve_3d() { "preserve-3d".into() } else { "flat".into() },
        "backface-visibility" => if s.backface_hidden() { "hidden".into() } else { "visible".into() },
        "perspective" => s.perspective().map_or("none".into(), |d| format!("{}px", d)),
        "translate" | "rotate" | "scale" => {
            let t = s.transform3d.as_deref();
            let op = match prop {
                "translate" => t.and_then(|t| t.translate.as_ref()),
                "rotate" => t.and_then(|t| t.rotate.as_ref()),
                _ => t.and_then(|t| t.scale.as_ref()),
            };
            let len = |l: &rabbithole_style::Length, base: f32| match l {
                rabbithole_style::Length::Percent(p) if base == 0.0 => format!("{p}%"),
                other => format!("{}px", other.resolve_or_zero(base)),
            };
            match op {
                None => "none".into(),
                Some(rabbithole_style::TransformOp::Translate3d(x, y, z)) => {
                    let (x, y) = (len(x, 0.0), len(y, 0.0));
                    if *z != 0.0 { format!("{x} {y} {z}px") } else if y != "0px" { format!("{x} {y}") } else { x }
                }
                Some(rabbithole_style::TransformOp::Rotate3d(x, y, z, a)) => {
                    // (Six significant digits: radians round-trip with noise.)
                    let deg = {
                        let v = f64::from(a.to_degrees());
                        let scale = if v == 0.0 || !v.is_finite() { 0 } else { (5 - v.abs().log10().floor() as i32).clamp(0, 6) };
                        let f = 10f64.powi(scale);
                        rabbithole_style::color_calc::fmt_number((v * f).round() / f)
                    };
                    match (*x, *y, *z) {
                        (x, y, z) if x == 0.0 && y == 0.0 && z > 0.0 => format!("{deg}deg"),
                        (x, y, z) if y == 0.0 && z == 0.0 && x > 0.0 => format!("x {deg}deg"),
                        (x, y, z) if x == 0.0 && z == 0.0 && y > 0.0 => format!("y {deg}deg"),
                        (x, y, z) => format!("{x} {y} {z} {deg}deg"),
                    }
                }
                Some(rabbithole_style::TransformOp::Scale3d(x, y, z)) => {
                    if *z != 1.0 { format!("{x} {y} {z}") } else if x != y { format!("{x} {y}") } else { format!("{x}") }
                }
                Some(_) => "none".into(),
            }
        }
        "text-decoration" | "text-decoration-line" => {
            let mut parts = Vec::new();
            if s.text_decoration.underline {
                parts.push("underline");
            }
            if s.text_decoration.overline {
                parts.push("overline");
            }
            if s.text_decoration.line_through {
                parts.push("line-through");
            }
            if parts.is_empty() { "none".into() } else { parts.join(" ") }
        }
        "border-radius" => px(s.border_radius),
        "border-top-left-radius" => radius_css(s, 0),
        "border-top-right-radius" => radius_css(s, 1),
        "border-bottom-right-radius" => radius_css(s, 2),
        "border-bottom-left-radius" => radius_css(s, 3),
        "border-top-style" => border_style_css(s.border_style.top).into(),
        "border-right-style" => border_style_css(s.border_style.right).into(),
        "border-bottom-style" => border_style_css(s.border_style.bottom).into(),
        "border-left-style" => border_style_css(s.border_style.left).into(),
        p if p.starts_with("border-block-") || p.starts_with("border-inline-") || p.starts_with("border-start-") || p.starts_with("border-end-") => {
            match physical_border_prop(p, s.direction == rabbithole_style::Direction::Rtl) {
                Some(phys) => computed_from_style(s, &phys, r, cb),
                None => String::new(),
            }
        }
        "border-image-source" => "none".into(),
        "border-image-slice" => "100%".into(),
        "border-image-width" => "1".into(),
        "border-image-outset" => "0".into(),
        "border-image-repeat" => "stretch".into(),
        "cx" | "cy" | "r" | "rx" | "ry" | "x" | "y" => match s.svg_geometry.as_deref().copied().unwrap_or_default().get(prop).unwrap_or(Length::Px(0.0)) {
            Length::Auto => "auto".into(),
            Length::Percent(p) => format!("{}%", images::number(p)),
            Length::Calc(v, p) if p == 0.0 => px(v),
            Length::Calc(v, p) if v == 0.0 => format!("{}%", images::number(p)),
            Length::Calc(v, p) => format!("calc({}% + {})", images::number(p), px(v)),
            l => length_css(&l, 0.0),
        },
        "mask-border-source" | "mask-border-slice" | "mask-border-width" | "mask-border-outset" | "mask-border-repeat" | "mask-border-mode" => {
            mask_border_css(s.mask_border.as_deref().cloned().unwrap_or_default(), prop)
        }
        "background-attachment" => if s.background_layers.first().is_some_and(|l| l.fixed) { "fixed".into() } else { "scroll".into() },
        "background-clip" => box_area_css(s.background_layers.first().map_or(rabbithole_style::BoxArea::BorderBox, |l| l.clip)).into(),
        "background-origin" => box_area_css(s.background_layers.first().map_or(rabbithole_style::BoxArea::PaddingBox, |l| l.origin)).into(),
        "background-size" => match s.background_layers.first().map(|l| &l.size) {
            Some(rabbithole_style::BackgroundSize::Cover) => "cover".into(),
            Some(rabbithole_style::BackgroundSize::Contain) => "contain".into(),
            Some(rabbithole_style::BackgroundSize::Explicit(w, h)) => format!("{} {}", position_css(w), position_css(h)),
            _ => "auto".into(),
        },
        "background-position" | "background-position-x" | "background-position-y" => {
            let one = |p: &(Length, Length)| match prop {
                "background-position-x" => position_css(&p.0),
                "background-position-y" => position_css(&p.1),
                _ => format!("{} {}", position_css(&p.0), position_css(&p.1)),
            };
            if s.background_layers.is_empty() {
                one(&(Length::Percent(0.0), Length::Percent(0.0)))
            } else {
                s.background_layers.iter().map(|l| one(&l.position)).collect::<Vec<_>>().join(", ")
            }
        }
        "direction" => if s.direction == rabbithole_style::Direction::Rtl { "rtl".into() } else { "ltr".into() },
        "background-image" => images::layers(&s.background_layers),
        "mask-image" => images::layers(&s.mask_layers),
        "mask-repeat" | "mask-size" | "mask-position" | "mask-origin" | "mask-clip" | "mask-composite" | "mask-mode" => mask_layers_css(&s.mask_layers, prop),
        "min-width" => length_css(&s.min_width, cb.w),
        "max-width" => if s.max_width.is_auto() { "none".into() } else { length_css(&s.max_width, cb.w) },
        "min-height" => length_css(&s.min_height, cb.h),
        "max-height" => if s.max_height.is_auto() { "none".into() } else { length_css(&s.max_height, cb.h) },
        "letter-spacing" => if s.letter_spacing == 0.0 { "normal".into() } else { px(s.letter_spacing) },
        "text-indent" => {
            // (A mix of a percentage and no length is the percentage.)
            let mut v = match s.text_indent {
                Length::Calc(px, p) if px == 0.0 => format!("{}%", rabbithole_style::color_calc::fmt_number(f64::from(p))),
                ref l => position_css(l),
            };
            if s.text_indent_flags & 2 != 0 { v.push_str(" hanging"); }
            if s.text_indent_flags & 1 != 0 { v.push_str(" each-line"); }
            v
        }
        "text-transform" if s.text_transform_extra & 4 != 0 => "math-auto".to_string(),
        "text-transform" => match s.text_transform {
            rabbithole_style::TextTransform::None => "none",
            rabbithole_style::TextTransform::Uppercase => "uppercase",
            rabbithole_style::TextTransform::Lowercase => "lowercase",
            rabbithole_style::TextTransform::Capitalize => "capitalize",
        }
        .to_string(),
        "vertical-align" => match s.vertical_align {
            rabbithole_style::VerticalAlign::Baseline => "baseline".into(),
            rabbithole_style::VerticalAlign::Middle => "middle".into(),
            rabbithole_style::VerticalAlign::Top => "top".into(),
            rabbithole_style::VerticalAlign::Bottom => "bottom".into(),
            rabbithole_style::VerticalAlign::TextTop => "text-top".into(),
            rabbithole_style::VerticalAlign::TextBottom => "text-bottom".into(),
            rabbithole_style::VerticalAlign::Sub => "sub".into(),
            rabbithole_style::VerticalAlign::Super => "super".into(),
            rabbithole_style::VerticalAlign::Length(v) => px(v),
        },
        "filter" => effects::filters(&s.filters),
        "backdrop-filter" => effects::filters(&s.backdrop_filters),
        "box-shadow" => effects::shadows(&s.box_shadow, true),
        "clip-path" => match s.clip_path.as_deref() {
            Some(rabbithole_style::ClipPath::Url(id)) if id.contains(':') => format!("url(\"{id}\")"),
            Some(rabbithole_style::ClipPath::Url(id)) => format!("url(\"#{id}\")"),
            other => shapes::computed(other, true, rabbithole_style::ShapeBox::Border),
        },
        "text-shadow" => effects::shadows(&s.text_shadow, false),
        "word-spacing" => match s.spacing_pct.map(|p| p[1]) {
            // (An animated value no longer matches its percentage.)
            Some((v, p)) if p != 0.0 && (v + p * s.font_size / 100.0 - s.word_spacing).abs() < 1e-3 => {
                if v == 0.0 { format!("{}%", effects::num(p)) } else { position_css(&Length::Calc(v, p)) }
            }
            _ => px(s.word_spacing),
        },
        "outline-width" => px(s.outline_width),
        "outline-color" => color_css(s.outline_color.unwrap_or(s.color)),
        "tab-size" => if s.tab_size_length { px(s.tab_size) } else { effects::num(s.tab_size) },
        "object-position" => format!("{} {}", position_css(&s.object_position.0), position_css(&s.object_position.1)),
        // (Percentages resolve against the border box when there is one.)
        "transform-origin" | "perspective-origin" => {
            let (x, y) = if prop == "transform-origin" { s.transform_origin } else { s.transform3d.as_ref().map_or((Length::Percent(50.0), Length::Percent(50.0)), |t| t.perspective_origin) };
            let side = |l: &Length, base: f32| if r.w > 0.0 || r.h > 0.0 { length_css(l, base) } else { position_css(l) };
            let mut out = format!("{} {}", side(&x, r.w), side(&y, r.h));
            let z = if prop == "transform-origin" { s.transform3d.as_ref().map_or(0.0, |t| t.origin_z) } else { 0.0 };
            if z != 0.0 {
                out.push(' ');
                out.push_str(&px(z));
            }
            out
        }
        "outline-offset" => if s.outline_offset_inset { "inset".into() } else { px(s.outline_offset) },
        "flex-grow" => effects::num(s.flex_grow),
        "flex-shrink" => effects::num(s.flex_shrink),
        "order" => s.order.to_string(),
        "user-select" => "auto".into(),
        "content" => "normal".into(),
        p if p.starts_with("transition") || p.starts_with("animation") => timing_css(s, p).unwrap_or_default(),
        _ => String::new(),
    }
}

fn border_style_css(b: rabbithole_style::BorderStyle) -> &'static str {
    match b {
        rabbithole_style::BorderStyle::None => "none",
        rabbithole_style::BorderStyle::Hidden => "hidden",
        rabbithole_style::BorderStyle::Solid => "solid",
        rabbithole_style::BorderStyle::Dashed => "dashed",
        rabbithole_style::BorderStyle::Dotted => "dotted",
        rabbithole_style::BorderStyle::Double => "double",
        rabbithole_style::BorderStyle::Groove => "groove",
        rabbithole_style::BorderStyle::Ridge => "ridge",
    }
}

fn box_area_css(a: rabbithole_style::BoxArea) -> &'static str {
    match a {
        rabbithole_style::BoxArea::BorderBox => "border-box",
        rabbithole_style::BoxArea::PaddingBox => "padding-box",
        rabbithole_style::BoxArea::ContentBox => "content-box",
    }
}

/// A computed mask layer longhand: one value per layer.
fn mask_layers_css(layers: &[rabbithole_style::BackgroundLayer], prop: &str) -> String {
    use rabbithole_style::{BackgroundRepeat as R, BackgroundSize as Z};
    let initial = rabbithole_style::BackgroundLayer::default();
    let layers = if layers.is_empty() { std::slice::from_ref(&initial) } else { layers };
    let one = |l: &rabbithole_style::BackgroundLayer| -> String {
        match prop {
            "mask-repeat" => {
                let w = |r: R| match r { R::Repeat => "repeat", R::NoRepeat => "no-repeat", R::Space => "space", R::Round => "round" };
                match l.repeat {
                    (R::Repeat, R::NoRepeat) => "repeat-x".into(),
                    (R::NoRepeat, R::Repeat) => "repeat-y".into(),
                    (a, b) if a == b => w(a).into(),
                    (a, b) => format!("{} {}", w(a), w(b)),
                }
            }
            "mask-size" => match l.size {
                Z::Auto => "auto".into(),
                Z::Cover => "cover".into(),
                Z::Contain => "contain".into(),
                Z::Explicit(w, h) => {
                    // (Sizes are not negative.)
                    let c = |l: &Length| match l { _ if l.is_auto() => "auto".to_string(), Length::Px(v) if *v < 0.0 => "0px".into(), l => position_css(l) };
                    if h.is_auto() && w.is_auto() { "auto".into() } else { format!("{} {}", c(&w), c(&h)) }
                }
            },
            "mask-position" => format!("{} {}", position_css(&l.position.0), position_css(&l.position.1)),
            "mask-composite" => rabbithole_style::MASK_COMPOSITE[l.mask_composite as usize % 4].into(),
            "mask-mode" => rabbithole_style::MASK_MODE[l.mask_mode as usize % 3].into(),
            "mask-origin" => box_area_css(if layers.len() == 1 && *l == initial { rabbithole_style::BoxArea::BorderBox } else { l.origin }).into(),
            _ => box_area_css(l.clip).into(),
        }
    };
    layers.iter().map(one).collect::<Vec<_>>().join(", ")
}

/// A background position component: percentages stay percentages.
fn position_css(l: &Length) -> String {
    match l {
        Length::Percent(p) => format!("{p}%"),
        Length::Calc(v, p) => rabbithole_style::MathNode::Leaf(*v, *p).to_css(),
        Length::Math(id) => rabbithole_style::math_node(*id).map(|n| n.to_css()).unwrap_or_default(),
        other => length_css(other, 0.0),
    }
}

/// Computed corner radius `i` (top-left, top-right, bottom-right,
/// bottom-left): one value when both radii are equal.
fn radius_css(s: &ComputedStyle, i: usize) -> String {
    let (h, v) = &s.border_radii[i];
    let (h, v) = (position_css(h), position_css(v));
    if h == v { h } else { format!("{h} {v}") }
}

/// The physical longhand of a logical border property, for horizontal
/// writing mode in direction `rtl` or ltr.
fn physical_border_prop(p: &str, rtl: bool) -> Option<String> {
    let (start, end) = if rtl { ("right", "left") } else { ("left", "right") };
    for (logical, physical) in [
        ("border-start-start-radius", format!("border-top-{start}-radius")),
        ("border-start-end-radius", format!("border-top-{end}-radius")),
        ("border-end-start-radius", format!("border-bottom-{start}-radius")),
        ("border-end-end-radius", format!("border-bottom-{end}-radius")),
    ] {
        if p == logical {
            return Some(physical);
        }
    }
    let rest = p.strip_prefix("border-")?;
    let (side, prop) = if let Some(x) = rest.strip_prefix("block-start-") {
        ("top", x)
    } else if let Some(x) = rest.strip_prefix("block-end-") {
        ("bottom", x)
    } else if let Some(x) = rest.strip_prefix("inline-start-") {
        (start, x)
    } else if let Some(x) = rest.strip_prefix("inline-end-") {
        (end, x)
    } else {
        return None;
    };
    matches!(prop, "color" | "style" | "width").then(|| format!("border-{side}-{prop}"))
}

/// Computed `transition-*` / `animation-*` longhands for `getComputedStyle`.
fn timing_css(s: &ComputedStyle, prop: &str) -> Option<String> {
    let secs = |v: f32| format!("{}s", (v * 1000.0).round() / 1000.0);
    let list = |items: Vec<String>, empty: &str| if items.is_empty() { empty.to_string() } else { items.join(", ") };
    Some(match prop {
        "transition-property" => list(s.transitions.iter().map(|t| t.property.clone()).collect(), "all"),
        "transition-behavior" => list(s.transitions.iter().map(|t| if t.allow_discrete { "allow-discrete".into() } else { "normal".into() }).collect(), "normal"),
        "transition-duration" => list(s.transitions.iter().map(|t| secs(t.duration)).collect(), "0s"),
        "transition-delay" => list(s.transitions.iter().map(|t| secs(t.delay)).collect(), "0s"),
        "transition-timing-function" => list(s.transitions.iter().map(|t| t.timing.clone()).collect(), "ease"),
        "animation-composition" => list(s.animation_composition.as_deref().unwrap_or_default().iter().map(|op| op.css().to_string()).collect(), "replace"),
        "animation-name" => list(s.animations.iter().map(|a| a.name.clone()).collect(), "none"),
        "animation-duration" => list(s.animations.iter().map(|a| secs(a.duration)).collect(), "0s"),
        "animation-delay" => list(s.animations.iter().map(|a| secs(a.delay)).collect(), "0s"),
        "animation-timing-function" => list(s.animations.iter().map(|a| a.timing.clone()).collect(), "ease"),
        "animation-iteration-count" => list(s.animations.iter().map(|a| a.iterations.map(|n| format!("{n}")).unwrap_or_else(|| "infinite".into())).collect(), "1"),
        "animation-direction" => list(s.animations.iter().map(|a| a.direction.clone()).collect(), "normal"),
        "animation-fill-mode" => list(s.animations.iter().map(|a| a.fill_mode.clone()).collect(), "none"),
        "animation-play-state" => list(s.animations.iter().map(|a| if a.paused { "paused" } else { "running" }.to_string()).collect(), "running"),
        // Shorthands: the values that differ from the initial ones.
        "transition" => list(s.transitions.iter().map(|t| {
            let mut parts: Vec<String> = Vec::new();
            if t.property != "all" { parts.push(t.property.clone()); }
            if t.duration != 0.0 || t.delay != 0.0 { parts.push(secs(t.duration)); }
            if t.timing != "ease" { parts.push(t.timing.clone()); }
            if t.delay != 0.0 { parts.push(secs(t.delay)); }
            if t.allow_discrete { parts.push("allow-discrete".into()); }
            if parts.is_empty() { "all".into() } else { parts.join(" ") }
        }).collect(), "all"),
        "animation" => list(s.animations.iter().map(|a| {
            let mut parts: Vec<String> = Vec::new();
            if a.duration != 0.0 || a.delay != 0.0 { parts.push(secs(a.duration)); }
            if a.timing != "ease" { parts.push(a.timing.clone()); }
            if a.delay != 0.0 { parts.push(secs(a.delay)); }
            match a.iterations { Some(n) if n == 1.0 => {}, Some(n) => parts.push(format!("{n}")), None => parts.push("infinite".into()) }
            if a.direction != "normal" { parts.push(a.direction.clone()); }
            if a.fill_mode != "none" { parts.push(a.fill_mode.clone()); }
            if a.paused { parts.push("paused".into()); }
            if a.name != "none" || parts.is_empty() { parts.push(a.name.clone()); }
            parts.join(" ")
        }).collect(), "none"),
        _ => return None,
    })
}


#[derive(Clone, Copy)]
struct ComputedReference {
    node: NodeRef,
    pseudo: Option<PseudoElement>,
}

struct HeldComputedReference {
    node: crate::host::HeldNode,
    pseudo: Option<PseudoElement>,
}

/// Clear the observable arrays when roots move to a different document.
/// The backing objects stay with their wrappers, including wrappers used
/// through a CSSOM accessor belonging to another realm of the agent.
pub(crate) fn clear_adopted_style_sheets(realm: &mut Realm, roots: impl Iterator<Item = NodeRef>) {
    let callbacks: Vec<_> = if let Some(agent) = crate::agent::table(realm) {
        agent.entries.iter().flatten().filter_map(|entry| {
            entry.state.borrow().factories.get("clearAdoptedStyleSheets").cloned()
        }).collect()
    } else {
        state().borrow().factories.get("clearAdoptedStyleSheets").cloned().into_iter().collect()
    };
    for root in roots {
        let target = wrap(realm, root);
        let _target_root = realm.root(target.clone());
        for callback in &callbacks {
            call_logged(realm, callback, Value::Undefined, std::slice::from_ref(&target), "adopted stylesheets");
        }
    }
}

fn computed_reference(realm: &mut Realm, value: &Value) -> JsResult<ComputedReference> {
    host_obj(realm, value)
        .and_then(|id| realm.host_data::<HeldComputedReference>(id))
        .and_then(|reference| reference.node.resolve(realm).map(|node| ComputedReference {
            node,
            pseudo: reference.pseudo,
        }))
        .ok_or_else(|| realm.throw_type_error("Illegal invocation"))
}

/// A retained computed declaration observes stylesheet edits in the same task.
fn read_computed_value(realm: &mut Realm, reference: ComputedReference, property: &str) -> JsResult<Value> {
    let flush = {
        let host = state();
        let host = host.borrow();
        if host.render.sheets_pending { host.factories.get("flushSheets").cloned() } else { None }
    };
    if let Some(flush) = flush { realm.call(flush, Value::Undefined, &[])?; }
    let ComputedReference { node, pseudo } = reference;
    if property == "overlay" && pseudo.is_some() {
        return Ok(Value::str("none"));
    }
    if property.starts_with("--") {
        let tokens = with_env(|env| {
            if node.doc == 0 {
                env.computed_custom_property(node.node, pseudo, property)
            } else if let Some(frame) = frame_id_of(node.doc) {
                env.frame_computed_custom_property(frame, node.node, pseudo, property)
            } else {
                None
            }
        });
        return Ok(Value::str(&tokens.as_deref().map(tokens_to_css).unwrap_or_default()));
    }
    let value = match pseudo.filter(|_| node.doc == 0) {
        Some(pseudo) => with_env(|env| env.computed_pseudo_style(node.node, pseudo))
            .map(|style| computed_from_style(&style, property, Default::default(), Default::default()))
            .or_else(|| computed_value(node, property)),
        None => computed_value(node, property),
    };
    Ok(Value::str(&value.unwrap_or_default()))
}

/// `domEpoch(node)`: the mutation counter of the node's document, which
/// changes whenever its tree, an attribute or text changes.
pub(crate) fn dom_epoch_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Number(-1.0)) };
    Ok(Value::Number(crate::host::with_doc(n.doc, |doc| doc.epoch()) as f64))
}

/// `computedValue(element, property)`: one computed style value, as
/// `getComputedStyle(element).getPropertyValue(property)` (for the editing
/// algorithms, which read many).
pub(crate) fn computed_value_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else {
        return Err(realm.throw_type_error("computedValue: parameter 1 is not of type 'Element'."));
    };
    let prop = arg_str(realm, args, 1)?;
    read_computed_value(realm, ComputedReference { node: n, pseudo: None }, &prop)
}

/// `exSize(element)`: the x-height of the element's font in px (what an
/// `ex` length is worth on it), or undefined without a computed style.
pub(crate) fn ex_size_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Undefined) };
    if n.doc != 0 {
        return Ok(Value::Undefined);
    }
    Ok(with_env(|env| env.ex_height(n.node)).map_or(Value::Undefined, |x| Value::Number(x as f64)))
}

fn cs_get(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let reference = computed_reference(realm, &arg(args, 0))?;
    let Some(key) = key_of(realm, args) else { return Ok(Value::Undefined) };
    match key.as_str() {
        "getPropertyValue" | "getPropertyPriority" | "item" | "length" | "cssText" | "setProperty" | "removeProperty" | "toString" => {
            return realm.get_str(arg(args, 0), &key);
        }
        _ => {}
    }
    let prop = camel_to_kebab(&key);
    read_computed_value(realm, reference, &prop)
}

fn cs_has(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let target = arg(args, 0);
    let V::Object(id) = target.v() else { return Ok(Value::Bool(false)); };
    let key = realm.to_property_key(arg(args, 1))?;
    if realm.has_property(id, &key)? { return Ok(Value::Bool(true)); }
    Ok(Value::Bool(key_of(realm, args).is_some_and(|k| rabbithole_style::cascade::recognizes_property(&camel_to_kebab(&k)))))
}

fn cs_set(_realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(false))
}

fn cs_get_property_value(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let reference = computed_reference(realm, &this)?;
    let prop = prop_name(arg_str(realm, args, 0)?.trim());
    read_computed_value(realm, reference, &prop)
}

fn cs_empty(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str(""))
}

fn cs_zero(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Number(0.0))
}

fn get_computed_style(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else {
        return Err(realm.throw_type_error("Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'."));
    };
    let p = proto("CSSStyleDeclaration");
    let target = realm.new_object_with_proto(Some(p));
    let pseudo = if matches!(arg(args, 1).v(), V::Null | V::Undefined) {
        None
    } else {
        match arg_str(realm, args, 1)?.to_ascii_lowercase().as_str() {
            ":before" | "::before" => Some(PseudoElement::Before),
            ":after" | "::after" => Some(PseudoElement::After),
            ":first-letter" | "::first-letter" => Some(PseudoElement::FirstLetter),
            ":first-line" | "::first-line" => Some(PseudoElement::FirstLine),
            "::backdrop" => Some(PseudoElement::Backdrop),
            "::marker" => Some(PseudoElement::Marker),
            "::placeholder" => Some(PseudoElement::Placeholder),
            _ => None,
        }
    };
    realm.set_host_data(target, Box::new(HeldComputedReference { node: crate::host::HeldNode::new(n), pseudo }));
    realm.set_class_name(target, "CSSStyleDeclaration");
    realm.define_method(target, "getPropertyValue", 1, cs_get_property_value);
    realm.define_method(target, "getPropertyPriority", 1, cs_empty);
    realm.define_method(target, "setProperty", 2, cs_set);
    realm.define_method(target, "removeProperty", 1, cs_empty);
    realm.define_method(target, "item", 1, cs_empty);
    realm.define_property(target, "length", Value::Number(0.0), 0);
    realm.define_property(target, "cssText", Value::str(""), 0);
    let _ = cs_zero;
    Ok(make_proxy(realm, target, &[("get", cs_get), ("set", cs_set), ("has", cs_has)]))
}

// ---------------------------------------------------------------- matchMedia

fn mql_matches(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let media = realm.get_str(this, "media")?;
    let media = realm.to_rust_string(media)?;
    let q = rabbithole_css::parse_media_query(&media);
    let (w, h) = with_env(|env| env.viewport());
    Ok(Value::Bool(q.evaluate(&rabbithole_css::MediaEnv { width: w, height: h, screen: true, scripting: true })))
}

fn mql_noop(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Undefined)
}

fn match_media(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let media = arg_str(realm, args, 0)?;
    let p = proto("MediaQueryList");
    let o = realm.new_object_with_proto(Some(p));
    realm.define_property(o, "media", Value::str(media.trim()), rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    realm.define_accessor(o, "matches", Some(mql_matches), None, rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    realm.define_property(o, "onchange", Value::Null, rabbithole_js::ALL);
    Ok(Value::Object(o))
}

/// Legacy HTML editing commands use an absolute CSS color, serialized for
/// a style declaration or converted to an opaque HTML font color.
pub(crate) fn editing_color(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    let tokens = rabbithole_css::Tokenizer::tokenize(&text);
    Ok(match rabbithole_style::values::parse_color(&tokens) {
        Some(rabbithole_style::values::ColorValue::Color(c)) => Value::str(&color_css(c)),
        _ => Value::Null,
    })
}

/// Font-relative length units (CSS Values 4 §6.1).
fn font_relative_unit(u: &str) -> bool {
    ["em", "rem", "ex", "rex", "cap", "rcap", "ch", "rch", "ic", "ric", "lh", "rlh"].iter().any(|k| u.eq_ignore_ascii_case(k))
}

/// A canvas color: `[r, g, b, a]` with sRGB bytes, colors outside sRGB
/// gamut mapped (CSS Color 4 §13.2); null when invalid.
pub(crate) fn canvas_color(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    use rabbithole_style::color_model::{gamut_map_srgb, Spec};
    let text = arg_str(realm, args, 0)?;
    let tokens = rabbithole_css::Tokenizer::tokenize(&text);
    // Without a style context (OffscreenCanvas), colors depending on one
    // are invalid: font-relative lengths have nothing to resolve against.
    if realm.to_boolean(&arg(args, 1)) && tokens.iter().any(|t| matches!(t, Token::Dimension(_, u) if font_relative_unit(u))) {
        return Ok(Value::Null);
    }
    let parts = rabbithole_style::values::components(&tokens);
    let [c] = parts.as_slice() else { return Ok(Value::Null) };
    let Some(spec) = Spec::parse(c) else { return Ok(Value::Null) };
    let current = rabbithole_style::color_model::Abs::from_gfx(rabbithole_gfx::Color::BLACK);
    let Some(abs) = spec.resolve(Some(&current)) else { return Ok(Value::Null) };
    // A canvas color space other than sRGB (`display-p3`, linear spaces):
    // the color in that space, clamped.
    let space = match arg(args, 2).v() {
        V::Undefined => None,
        _ => Some(arg_str(realm, args, 2)?),
    };
    let target = match space.as_deref() {
        Some("display-p3") => Some(rabbithole_style::color_model::Space::DisplayP3),
        Some("display-p3-linear") => Some(rabbithole_style::color_model::Space::DisplayP3Linear),
        Some("srgb-linear") => Some(rabbithole_style::color_model::Space::SrgbLinear),
        _ => None,
    };
    let rgb = if target == Some(rabbithole_style::color_model::Space::DisplayP3) {
        // Colors outside Display P3 are gamut mapped, like sRGB ones.
        rabbithole_style::color_model::gamut_map_to(&abs, rabbithole_style::color_model::Space::DisplayP3)
    } else if let Some(target) = target {
        let c = abs.convert(target);
        [0, 1, 2].map(|i| if c.has(i) { c.c[i].clamp(0.0, 1.0) } else { 0.0 })
    } else if abs.legacy { let g = abs.to_gfx(); [g.r, g.g, g.b].map(|v| f64::from(v) / 255.0) } else { gamut_map_srgb(&abs) };
    let byte = |v: f64| Value::Number((v * 255.0).round().clamp(0.0, 255.0));
    // Then whether it is a legacy color (serialized as hex/rgba) and its
    // components (for color(srgb ...) serialization).
    Ok(realm.new_array_value(vec![
        byte(rgb[0]), byte(rgb[1]), byte(rgb[2]), Value::Number(abs.alpha_value().clamp(0.0, 1.0)),
        Value::Bool(abs.legacy), Value::Number(rgb[0]), Value::Number(rgb[1]), Value::Number(rgb[2]),
    ]))
}

fn css_supports(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() { return Err(realm.throw_type_error("CSS.supports requires an argument")); }
    let first = arg_str(realm, args, 0)?;
    rabbithole_style::install_supports_validator();
    let matches = if args.len() == 1 {
        rabbithole_css::supports::evaluate_script_condition(&rabbithole_css::Tokenizer::tokenize(&first))
    } else {
        let value = arg_str(realm, args, 1)?;
        rabbithole_css::supports::evaluate_property(&first, &rabbithole_css::Tokenizer::tokenize(&value))
    };
    Ok(Value::Bool(matches))
}

/// `CSS.registerProperty({name, syntax, inherits, initialValue})`: the
/// registration becomes an `@property` rule of the document's script
/// registrations (which take precedence over the style sheets' rules).
fn css_register_property(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let def = arg(args, 0);
    if !def.is_object() {
        return Err(realm.throw_type_error("Failed to execute 'registerProperty' on 'CSS': parameter 1 is not of type 'PropertyDefinition'."));
    }
    let name = realm.get_str(def.clone(), "name")?;
    if name.is_undefined() {
        return Err(realm.throw_type_error("Failed to execute 'registerProperty' on 'CSS': required member name is undefined."));
    }
    let name = realm.to_rust_string(name)?;
    let syntax = realm.get_str(def.clone(), "syntax")?;
    let syntax = if syntax.is_undefined() { "*".to_string() } else { realm.to_rust_string(syntax)? };
    let inherits = realm.get_str(def.clone(), "inherits")?;
    if inherits.is_undefined() {
        return Err(realm.throw_type_error("Failed to execute 'registerProperty' on 'CSS': required member inherits is undefined."));
    }
    let inherits = realm.to_boolean(&inherits);
    let initial = realm.get_str(def, "initialValue")?;
    let initial = if initial.is_undefined() { None } else { Some(realm.to_rust_string(initial)?) };
    if !name.starts_with("--") || name.len() < 3 {
        return Err(crate::misc::dom_exception(realm, "SyntaxError", "The name provided is not a valid custom property name."));
    }
    let Some(parsed) = rabbithole_css::function::Syntax::parse_string(&syntax) else {
        return Err(crate::misc::dom_exception(realm, "SyntaxError", "The syntax provided is not a valid custom property syntax."));
    };
    let initial_tokens = initial.as_deref().map(rabbithole_css::Tokenizer::tokenize);
    let valid = match &initial_tokens {
        Some(t) => rabbithole_style::registered::initial_value(&parsed, t).is_some(),
        None => parsed.is_universal(),
    };
    if !valid {
        return Err(crate::misc::dom_exception(realm, "SyntaxError", "The initial value provided does not parse for the given syntax."));
    }
    let mut rule = String::from("@property ");
    push_escaped_ident(&mut rule, &name);
    rule.push_str(" { syntax: \"");
    rule.push_str(&syntax.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " "));
    rule.push_str(&format!("\"; inherits: {inherits};"));
    if let Some(v) = &initial {
        rule.push_str(" initial-value: ");
        rule.push_str(v);
        rule.push(';');
    }
    rule.push_str(" }");
    let head = format!("{} {{", rule.split(" {").next().unwrap_or_default());
    let added = crate::host::with_doc(0, |doc| {
        let key = rabbithole_dom::Document::SCRIPT_PROPERTIES;
        let mut list = doc.adopted_styles.get(&key).cloned().unwrap_or_default();
        if list.iter().any(|r| r.starts_with(&head)) {
            return false;
        }
        list.push(rule);
        doc.adopted_styles.insert(key, list);
        true
    });
    if !added {
        return Err(crate::misc::dom_exception(realm, "InvalidModificationError", "The name provided has already been registered."));
    }
    crate::host::mark_dirty();
    Ok(Value::Undefined)
}

/// Append a custom property name, escaping what an identifier cannot hold.
fn push_escaped_ident(out: &mut String, name: &str) {
    for c in name.chars() {
        if c == '\0' {
            out.push('\u{fffd}');
        } else if c.is_ascii_alphanumeric() || c == '-' || c == '_' || (c as u32) >= 0x80 {
            out.push(c);
        } else if c.is_ascii_control() {
            out.push_str(&format!("\\{:x} ", c as u32));
        } else {
            out.push('\\');
            out.push(c);
        }
    }
}

fn css_escape(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let s = arg_str(realm, args, 0)?;
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if c == '\0' {
            out.push('\u{fffd}');
        } else if c.is_ascii_control() {
            out.push_str(&format!("\\{:x} ", c as u32));
        } else if c.is_ascii_alphanumeric() || c == '-' || c == '_' || (c as u32) >= 0x80 {
            if i == 0 && c.is_ascii_digit() {
                out.push_str(&format!("\\{:x} ", c as u32));
            } else {
                out.push(c);
            }
        } else {
            out.push('\\');
            out.push(c);
        }
    }
    Ok(Value::str(&out))
}

pub(crate) fn install(realm: &mut Realm) {
    let csd = define_class(realm, "CSSStyleDeclaration", None, illegal_ctor);
    realm.define_method(csd, "setProperty", 2, style_set_property);
    realm.define_method(csd, "getPropertyValue", 1, style_get_property_value);
    realm.define_method(csd, "getPropertyPriority", 1, style_get_property_priority);
    realm.define_method(csd, "removeProperty", 1, style_remove_property);
    realm.define_method(csd, "item", 1, style_item);
    realm.define_method(csd, "toString", 0, style_to_string);
    let mql = define_class(realm, "MediaQueryList", Some("EventTarget"), illegal_ctor);
    realm.define_method(mql, "addListener", 1, mql_add_listener);
    realm.define_method(mql, "removeListener", 1, mql_noop);
    let g = realm.global();
    realm.define_method(g, "getComputedStyle", 1, get_computed_style);
    realm.define_method(g, "matchMedia", 1, match_media);
    let css = realm.new_object();
    realm.define_method(css, "supports", 1, css_supports);
    realm.define_method(css, "escape", 1, css_escape);
    realm.define_method(css, "registerProperty", 1, css_register_property);
    realm.define_global("CSS", Value::Object(css));
    define_class(realm, "CSSStyleSheet", None, css_style_sheet_ctor);
    define_class(realm, "StyleSheet", None, illegal_ctor);
    define_class(realm, "CSSRule", None, illegal_ctor);
}

fn mql_add_listener(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    // `addListener(fn)` ≡ addEventListener('change', fn)
    let f = arg(args, 0);
    let add = realm.get_str(this.clone(), "addEventListener")?;
    realm.call(add, this, &[Value::str("change"), f])
}

fn css_style_sheet_ctor(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let rules = realm.new_array_value(vec![]);
    let o = object_from(realm, vec![("cssRules", rules.clone()), ("rules", rules), ("href", Value::Null), ("disabled", Value::Bool(false))]);
    if let V::Object(id) = o.v() {
        realm.define_method(id, "insertRule", 2, cs_zero);
        realm.define_method(id, "deleteRule", 1, mql_noop);
        realm.define_method(id, "replaceSync", 1, mql_noop);
        realm.define_method(id, "replace", 1, mql_noop);
    }
    Ok(o)
}

/// `cssomTransformList(text)`: a DOMMatrix init string parsed as a CSS
/// `<transform-list>` with absolute lengths only (Geometry 1 §6.1): an
/// array of `[name, ...arguments]` (lengths in px, angles in degrees;
/// empty for `none`), or null when it is invalid.
pub(crate) fn cssom_transform_list(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    let Some(ops) = transform_list(&text) else { return Ok(Value::Null) };
    let items = ops.into_iter().map(|(name, values)| {
        let mut v = vec![Value::str(name)];
        v.extend(values.into_iter().map(Value::Number));
        realm.new_array_value(v)
    }).collect();
    Ok(realm.new_array_value(items))
}

fn transform_list(text: &str) -> Option<Vec<(&'static str, Vec<f64>)>> {
    use rabbithole_style::color_calc::Ty;
    // (The empty string is the identity, as `none`.)
    if text.is_empty() {
        return Some(Vec::new());
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(text);
    let parts = rabbithole_style::values::components(&tokens);
    if let [c] = parts.as_slice() {
        if rabbithole_style::values::is_ident(c, "none") {
            return Some(Vec::new());
        }
    }
    if parts.is_empty() {
        return None;
    }
    // Only absolute lengths: relative units, percentages and functions
    // that need an element are invalid here.
    let absolute = |c: &[Token]| c.iter().all(|t| match t {
        Token::Dimension(_, u) => matches!(u.to_ascii_lowercase().as_str(), "px" | "cm" | "mm" | "q" | "in" | "pt" | "pc" | "deg" | "rad" | "grad" | "turn"),
        Token::Percentage(_) => false,
        Token::Function(f) => !matches!(f.to_ascii_lowercase().as_str(), "sibling-index" | "sibling-count" | "random" | "var" | "env" | "attr"),
        _ => true,
    });
    let length = |c: &[Token]| -> Option<f64> {
        if !absolute(c) { return None; }
        match c {
            [Token::Number(n)] if *n == 0.0 => Some(0.0),
            [Token::Number(_)] => None,
            _ => rabbithole_style::values::math(c, Ty::LENGTH).or_else(|| match rabbithole_style::values::parse_length(c)? {
                rabbithole_style::values::LengthValue::Px(v) => Some(v as f64),
                _ => None,
            }),
        }
    };
    let angle = |c: &[Token]| -> Option<f64> {
        if !absolute(c) { return None; }
        match c {
            [Token::Number(n)] if *n == 0.0 => Some(0.0),
            [Token::Number(_)] => None,
            [Token::Dimension(v, u)] => Some(match u.to_ascii_lowercase().as_str() {
                "deg" => *v as f64,
                "rad" => (*v as f64).to_degrees(),
                "grad" => *v as f64 * 0.9,
                "turn" => *v as f64 * 360.0,
                _ => return None,
            }),
            _ => rabbithole_style::values::math(c, Ty::ANGLE),
        }
    };
    let number = |c: &[Token]| -> Option<f64> {
        if !absolute(c) { return None; }
        match c {
            [Token::Number(n)] => Some(*n as f64),
            _ => rabbithole_style::values::math(c, Ty::NUMBER),
        }
    };
    let mut out = Vec::new();
    for p in &parts {
        let [Token::Function(name), .., Token::CloseParen] = p else { return None };
        let inner = rabbithole_style::values::components(&p[1..p.len() - 1]);
        let groups = rabbithole_style::values::split_commas(&inner);
        // Each argument is one component.
        let args: Vec<&[Token]> = groups.iter().map(|g| match g.as_slice() { [c] => Some(*c), _ => None }).collect::<Option<_>>()?;
        let n = args.len();
        let all = |f: &dyn Fn(&[Token]) -> Option<f64>| args.iter().map(|a| f(a)).collect::<Option<Vec<f64>>>();
        let lname = name.to_ascii_lowercase();
        let (key, values): (&'static str, Vec<f64>) = match (lname.as_str(), n) {
            ("matrix", 6) => ("matrix", all(&number)?),
            ("matrix3d", 16) => ("matrix3d", all(&number)?),
            ("translate", 1 | 2) => ("translate", all(&length)?),
            ("translatex", 1) => ("translatex", all(&length)?),
            ("translatey", 1) => ("translatey", all(&length)?),
            ("translatez", 1) => ("translatez", all(&length)?),
            ("translate3d", 3) => ("translate3d", all(&length)?),
            ("scale", 1 | 2) => ("scale", all(&number)?),
            ("scalex", 1) => ("scalex", all(&number)?),
            ("scaley", 1) => ("scaley", all(&number)?),
            ("scalez", 1) => ("scalez", all(&number)?),
            ("scale3d", 3) => ("scale3d", all(&number)?),
            ("rotate" | "rotatez", 1) => ("rotate", all(&angle)?),
            ("rotatex", 1) => ("rotatex", all(&angle)?),
            ("rotatey", 1) => ("rotatey", all(&angle)?),
            ("rotate3d", 4) => ("rotate3d", vec![number(args[0])?, number(args[1])?, number(args[2])?, angle(args[3])?]),
            ("skew", 1 | 2) => ("skew", all(&angle)?),
            ("skewx", 1) => ("skewx", all(&angle)?),
            ("skewy", 1) => ("skewy", all(&angle)?),
            ("perspective", 1) => match args[0] {
                c if rabbithole_style::values::is_ident(c, "none") => ("perspective", Vec::new()),
                c => ("perspective", vec![length(c).filter(|v| *v >= 0.0)?]),
            },
            _ => return None,
        };
        out.push((key, values));
    }
    Some(out)
}
