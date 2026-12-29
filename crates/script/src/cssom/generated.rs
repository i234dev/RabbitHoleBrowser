//! Specified and computed CSS Content values. A specified image keeps
//! relative URLs and units. Computed values use the resolved style.
use super::{css_string, effects, images, tokens_to_css, with_doc, ComputedStyle, NodeRef, Token};
use rabbithole_css::media::escape_ident;
use rabbithole_style::{props::content, Content, ContentItem, CounterStyleRef, ListStylePosition, ListStyleType};

fn symbols<'a>(system: &str, values: impl Iterator<Item = &'a str>) -> String {
    let mut css = String::from("symbols(");
    if system != "symbolic" {
        css.push_str(system);
        css.push(' ');
    }
    css.push_str(&values.map(css_string).collect::<Vec<_>>().join(" "));
    css.push(')');
    css
}

fn marker_text(t: ListStyleType, name: Option<&str>) -> String {
    match (t, name) {
        (ListStyleType::Str, Some(s)) => css_string(s),
        (ListStyleType::Named, Some(n)) if n.starts_with('\0') => {
            let (system, items) = ComputedStyle::anonymous_symbols(n);
            symbols(system, items)
        }
        (_, Some(n)) => escape_ident(n),
        _ => t.css_name().into(),
    }
}

pub(super) fn list_shorthand(position: &str, image: &str, marker: &str) -> String {
    let mut parts = Vec::new();
    if position != "outside" || marker.eq_ignore_ascii_case("inside") || marker.eq_ignore_ascii_case("outside") {
        parts.push(position);
    }
    if image != "none" { parts.push(image); }
    if marker != "disc" { parts.push(marker); }
    if parts.is_empty() { parts.push(position); }
    parts.join(" ")
}

fn longhands(parts: &[&[Token]]) -> Option<[String; 3]> {
    let list = content::specified_list_style(parts)?;
    let position = if list.position == ListStylePosition::Inside { "inside" } else { "outside" };
    let image = match list.image {
        None => "none".into(),
        Some((tokens, _)) => images::specified_value("list-style-image", tokens)?,
    };
    Some([position.into(), image, marker_text(list.marker.0, list.marker.1.as_deref())])
}

pub(super) fn expand_list(name: &str, value: &str) -> Option<[(&'static str, String); 3]> {
    if name != "list-style" { return None; }
    let [position, image, marker] = if super::css_wide(value) {
        [value.into(), value.into(), value.into()]
    } else {
        let tokens = rabbithole_css::Tokenizer::tokenize(value);
        longhands(&rabbithole_style::values::components(&tokens))?
    };
    Some([("list-style-position", position), ("list-style-image", image), ("list-style-type", marker)])
}

pub(super) fn specified_marker(name: &str, parts: &[&[Token]]) -> Option<String> {
    match (name, parts) {
        ("list-style", _) => {
            let [position, image, marker] = longhands(parts)?;
            Some(list_shorthand(&position, &image, &marker))
        }
        ("list-style-type", [c]) => {
            let (t, n) = content::marker_type(c)?;
            Some(marker_text(t, n.as_deref()))
        }
        _ if !content::valid_marker_property(name, parts) => None,
        (_, [[Token::Ident(word)]]) => Some(word.to_ascii_lowercase()),
        ("list-style-image", [c]) => images::specified_value(name, c),
        ("quotes", _) => Some(parts.iter().filter_map(|p| match p {
            [Token::String(s)] => Some(css_string(s)),
            _ => None,
        }).collect::<Vec<_>>().join(" ")),
        _ => None,
    }
}

pub(super) fn computed_marker(name: &str, s: &ComputedStyle) -> String {
    let marker = || marker_text(s.list_style_type, s.list_style_name().map(|n| &**n));
    let image = || s.list_style_image.as_deref().map(images::image).unwrap_or_else(|| "none".into());
    match name {
        "list-style-type" => marker(),
        "list-style-image" => image(),
        _ => list_shorthand(if s.list_style_position == ListStylePosition::Inside { "inside" } else { "outside" }, &image(), &marker()),
    }
}

fn counter(name: &str, sep: Option<&str>, style: &CounterStyleRef) -> String {
    let mut css = match sep {
        Some(sep) => format!("counters({}, {}", escape_ident(name), css_string(sep)),
        None => format!("counter({}", escape_ident(name)),
    };
    match style {
        CounterStyleRef::Type(ListStyleType::Decimal) => {}
        CounterStyleRef::Type(t) => css.push_str(&format!(", {}", t.css_name())),
        CounterStyleRef::Named(n) => css.push_str(&format!(", {}", escape_ident(n))),
        CounterStyleRef::Symbols(system, items) => css.push_str(&format!(", {}", symbols(system, items.iter().map(String::as_str)))),
    }
    css.push(')');
    css
}

fn item(value: &ContentItem, node: Option<NodeRef>) -> String {
    match value {
        ContentItem::String(s) => css_string(s),
        ContentItem::Attr(n) => match node {
            Some(el) => with_doc(el.doc, |d| css_string(d.attr(el.node, n).unwrap_or(""))),
            None => format!("attr({})", escape_ident(n)),
        },
        ContentItem::Counter(name, style) => counter(name, None, style),
        ContentItem::Counters(name, sep, style) => counter(name, Some(sep), style),
        ContentItem::OpenQuote => "open-quote".into(),
        ContentItem::CloseQuote => "close-quote".into(),
        ContentItem::NoOpenQuote => "no-open-quote".into(),
        ContentItem::NoCloseQuote => "no-close-quote".into(),
        ContentItem::Url(u) => u.css(css_string),
        ContentItem::ScaledUrl(u, r) => format!("image-set({} {}dppx)", u.css(css_string), effects::num(*r)),
        ContentItem::Image(image) => images::image(image),
    }
}

fn serialize(main: &Content, alt: &[ContentItem], specified: Option<&[&[Token]]>, node: Option<NodeRef>) -> Option<String> {
    let items = match main {
        Content::Normal => return Some("normal".into()),
        Content::None => return Some("none".into()),
        Content::Items(items) => items,
    };
    let mut out = Vec::with_capacity(items.len() + alt.len());
    for (i, v) in items.iter().enumerate() {
        if let Some(parts) = specified {
            let c = *parts.get(i)?;
            if matches!(v, ContentItem::Image(_) | ContentItem::ScaledUrl(..))
                || matches!(v, ContentItem::Url(_)) && matches!(c.first(), Some(Token::Function(f)) if !f.eq_ignore_ascii_case("url")) {
                out.push(images::specified_value("content", c)?);
                continue;
            }
        }
        out.push(item(v, node));
    }
    if !alt.is_empty() {
        out.push("/".into());
        out.extend(alt.iter().map(|v| item(v, node)));
    }
    Some(out.join(" "))
}

pub(super) fn specified(tokens: &[Token], parts: &[&[Token]]) -> Option<String> {
    if let Some(valid) = content::pending(tokens) {
        return valid.then(|| tokens_to_css(tokens));
    }
    let value = content::specified(parts)?;
    serialize(&value.main, &value.alternative, Some(parts), None)
}

pub(super) fn computed(style: &ComputedStyle, node: Option<NodeRef>) -> String {
    let (main, alt) = style.generated_content();
    serialize(main, alt, None, node).unwrap_or_default()
}
