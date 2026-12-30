//! Generated content: `content`, counters and `quotes`.

use super::ApplyCtx;
use crate::computed::*;
use crate::values;
use rabbithole_css::Token;
use std::rc::Rc;

/// In a list marker, a string and the keyword none are also allowed.
/// NUL cannot occur in a CSS token, so it delimits the fields of an
/// anonymous style without conflating escaped control characters.
pub fn marker_type(c: &[Token]) -> Option<(ListStyleType, Option<Rc<str>>)> {
    if values::is_ident(c, "none") {
        return Some((ListStyleType::None, None));
    }
    if let [Token::String(s)] = c {
        return Some((ListStyleType::Str, Some(Rc::from(s.as_str()))));
    }
    Some(match counter_style(c)? {
        CounterStyleRef::Type(t) => (t, None),
        CounterStyleRef::Named(n) => {
            let t = crate::cascade::list_style_type(&n).unwrap_or(ListStyleType::Named);
            (t, Some(Rc::from(n)))
        }
        CounterStyleRef::Symbols(system, symbols) => {
            let id = format!("\0{system}\0{}", symbols.join("\0"));
            (ListStyleType::Named, Some(Rc::from(id)))
        }
    })
}

/// The three longhands in the list-style shorthand. The source tokens
/// of the image are kept for specified-value serialization.
pub struct ListStyle<'a> {
    pub position: ListStylePosition,
    pub marker: (ListStyleType, Option<Rc<str>>),
    pub image: Option<(&'a [Token], BackgroundImage)>,
}

pub fn specified_list_style<'a>(parts: &[&'a [Token]]) -> Option<ListStyle<'a>> {
    let ctx = ApplyCtx { len: values::calc_context(), pseudo: false, base: None, document_base: "", resolve: &|_, url| Some(url.into()) };
    parse_list_style(parts, rabbithole_gfx::Color::BLACK, &ctx)
}

pub(crate) fn parse_list_style<'a>(parts: &[&'a [Token]], color: rabbithole_gfx::Color, ctx: &ApplyCtx) -> Option<ListStyle<'a>> {
    if !(1..=3).contains(&parts.len()) {
        return None;
    }
    let (mut position, mut marker, mut image, mut none) = (None, None, None, 0);
    for &part in parts {
        // The second inside/outside can name a user-defined counter style.
        if position.is_none() && values::is_ident(part, "inside") {
            position = Some(ListStylePosition::Inside);
        } else if position.is_none() && values::is_ident(part, "outside") {
            position = Some(ListStylePosition::Outside);
        } else if values::is_ident(part, "none") {
            none += 1;
        } else if let Some(t) = marker_type(part) {
            if marker.replace(t).is_some() { return None; }
        } else if image.is_none() {
            image = Some((part, super::background::parse_image(part, color, ctx)?));
        } else {
            return None;
        }
    }
    if none + usize::from(marker.is_some()) + usize::from(image.is_some()) > 2 {
        return None;
    }
    let default = if none > 0 { ListStyleType::None } else { ListStyleType::Disc };
    Some(ListStyle {
        position: position.unwrap_or(ListStylePosition::Outside),
        marker: marker.unwrap_or((default, None)),
        image,
    })
}

pub fn valid_marker_property(name: &str, parts: &[&[Token]]) -> bool {
    match (name, parts) {
        ("quotes", [c]) => matches!(values::ident(c).as_deref(), Some("auto" | "none" | "match-parent")),
        ("quotes", pairs) => !pairs.is_empty() && pairs.len() % 2 == 0 && pairs.iter().all(|p| matches!(p, [Token::String(_)])),
        ("list-style-position", [c]) => values::is_ident(c, "inside") || values::is_ident(c, "outside"),
        ("list-style-type", [c]) => marker_type(c).is_some(),
        ("list-style-image", [c]) => values::is_ident(c, "none") || specified_list_style(parts).is_some_and(|s| s.image.is_some()),
        ("list-style", _) => specified_list_style(parts).is_some(),
        _ => false,
    }
}

/// The counter style argument of `counter()` / `counters()`: a name or
/// `symbols()`.
fn counter_style_arg(arg: Option<&Vec<&[Token]>>) -> Option<CounterStyleRef> {
    let Some(arg) = arg else { return Some(CounterStyleRef::Type(ListStyleType::Decimal)) };
    let [c] = arg.as_slice() else { return None };
    counter_style(c)
}

fn counter_style(c: &[Token]) -> Option<CounterStyleRef> {
    match c {
        [Token::Ident(k)] => {
            if !counter_name(k) {
                return None;
            }
            let lower = k.to_ascii_lowercase();
            Some(match crate::cascade::list_style_type(&lower) {
                Some(t) if t.css_name() == lower => CounterStyleRef::Type(t),
                Some(_) => CounterStyleRef::Named(lower),
                None if crate::counter_style::is_predefined(&lower) => CounterStyleRef::Named(lower),
                None => CounterStyleRef::Named(k.clone()),
            })
        }
        _ => parse_symbols(c).map(|(system, syms)| CounterStyleRef::Symbols(system, syms)),
    }
}

/// The two lists have different grammars. Only the first contributes to
/// layout, image loading, counter evaluation and quote nesting.
#[derive(Debug, Clone, PartialEq)]
pub struct ContentValue {
    pub main: Content,
    pub alternative: Vec<ContentItem>,
}

impl ComputedStyle {
    fn full_content(&self) -> Option<&std::rc::Rc<ContentValue>> {
        self.rare.as_ref()?.own.as_ref()?.generated.as_ref()
    }

    /// The computed value, including any non-visual part.
    pub fn generated_content(&self) -> (&Content, &[ContentItem]) {
        match self.full_content() {
            Some(v) => (&v.main, &v.alternative),
            None => (&self.content, &[]),
        }
    }

    fn set_content(&mut self, value: ContentValue, pseudo: bool) {
        let visible = pseudo || is_single_image(&value.main);
        let store = !value.alternative.is_empty() || (!visible && matches!(value.main, Content::Items(_)));
        let extra = if store {
            self.content = if visible { value.main.clone() } else { Content::Normal };
            Some(std::rc::Rc::new(value))
        } else {
            self.content = if visible { value.main } else { Content::Normal };
            None
        };
        if extra.is_some() || self.full_content().is_some() {
            self.rare_mut().set_own(|r| r.generated = extra);
        }
    }

    pub(crate) fn copy_content(&mut self, from: &Self) {
        self.content = from.content.clone();
        if from.full_content().is_some() || self.full_content().is_some() {
            self.rare_mut().set_own(|r| r.generated = from.full_content().cloned());
        }
    }
}

/// Parse without resolving relative URLs or choosing a document base.
pub fn specified(comps: &[&[Token]]) -> Option<ContentValue> {
    let ctx = ApplyCtx { len: values::calc_context(), pseudo: true, base: None, document_base: "", resolve: &|_, url| Some(url.into()) };
    parse_content(comps, rabbithole_gfx::Color::BLACK, &ctx)
}

/// Substitutions defer validation of the containing list, but an empty
/// attr() or a quoted attribute name is invalid even at parse time.
pub fn pending(tokens: &[Token]) -> Option<bool> {
    if !crate::specified_math::pending_substitution(tokens) {
        return None;
    }
    for (i, t) in tokens.iter().enumerate() {
        if matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("attr")) {
            let mut args = tokens[i + 1..].iter().filter(|v| !matches!(v, Token::Whitespace));
            let first = args.next();
            if !matches!(first, Some(Token::Ident(_)))
                && !(matches!(first, Some(Token::Delim('|'))) && matches!(args.next(), Some(Token::Ident(_)))) {
                return Some(false);
            }
        }
    }
    Some(true)
}

fn parse_content(comps: &[&[Token]], current: rabbithole_gfx::Color, ctx: &ApplyCtx) -> Option<ContentValue> {
    if let [c] = comps {
        if values::is_ident(c, "normal") || values::is_ident(c, "none") {
            let main = if values::is_ident(c, "normal") { Content::Normal } else { Content::None };
            return Some(ContentValue { main, alternative: Vec::new() });
        }
    }
    let slash = comps.iter().position(|c| matches!(c, [Token::Delim('/')]));
    let main = parse_list(&comps[..slash.unwrap_or(comps.len())], false, current, ctx)?;
    let alternative = match slash {
        Some(i) => parse_list(&comps[i + 1..], true, current, ctx)?,
        None => Vec::new(),
    };
    Some(ContentValue { main: Content::Items(main), alternative })
}

fn parse_list(comps: &[&[Token]], alt: bool, current: rabbithole_gfx::Color, ctx: &ApplyCtx) -> Option<Vec<ContentItem>> {
    if comps.is_empty() {
        return None;
    }
    let mut items = Vec::with_capacity(comps.len());
    for c in comps {
        match c {
            [Token::String(s)] => items.push(ContentItem::String(s.clone())),
            [Token::Ident(i)] if !alt => match i.to_ascii_lowercase().as_str() {
                "open-quote" => items.push(ContentItem::OpenQuote),
                "close-quote" => items.push(ContentItem::CloseQuote),
                "no-open-quote" => items.push(ContentItem::NoOpenQuote),
                "no-close-quote" => items.push(ContentItem::NoCloseQuote),
                _ => return None,
            },
            [Token::Url(_)] if !alt => items.push(ContentItem::Url(ctx.image_url(c)?)),
            _ => {
                let name = super::fn_name(c)?;
                let args = super::fn_args(c);
                match name.as_str() {
                    "url" | "src" if !alt => items.push(ContentItem::Url(ctx.image_url(c)?)),
                    "attr" => {
                        let [a] = args.as_slice() else { return None };
                        let [[Token::Ident(n)]] = a.as_slice() else { return None };
                        items.push(ContentItem::Attr(n.to_ascii_lowercase()));
                    }
                    "counter" => {
                        if args.is_empty() || args.len() > 2 {
                            return None;
                        }
                        let n = match args[0].as_slice() {
                            [[Token::Ident(name)]] if counter_name(name) => name.clone(),
                            _ => return None,
                        };
                        let style = counter_style_arg(args.get(1))?;
                        items.push(ContentItem::Counter(n, style));
                    }
                    "counters" => {
                        if args.len() < 2 || args.len() > 3 {
                            return None;
                        }
                        let n = match args[0].as_slice() {
                            [[Token::Ident(name)]] if counter_name(name) => name.clone(),
                            _ => return None,
                        };
                        let sep = match args[1].as_slice() {
                            [[Token::String(s)]] => s.clone(),
                            _ => return None,
                        };
                        let style = counter_style_arg(args.get(2))?;
                        items.push(ContentItem::Counters(n, sep, style));
                    }
                    _ if !alt => match super::background::parse_image(c, current, ctx)?.into_used() {
                        BackgroundImage::Url(u) => items.push(ContentItem::Url(u)),
                        BackgroundImage::ScaledUrl(u, r) => items.push(ContentItem::ScaledUrl(u, r)),
                        BackgroundImage::None => return None,
                        image => items.push(ContentItem::Image(Box::new(image))),
                    },
                    _ => return None,
                }
            }
        }
    }
    Some(items)
}

impl Content {
    /// An image without a single URL has no separately loaded bitmap.
    /// Layout supplies the size of its content box at paint time.
    pub fn generated_image(&self) -> Option<&BackgroundImage> {
        let Self::Items(items) = self else { return None };
        match items.as_slice() {
            [ContentItem::Image(image)] => Some(image),
            _ => None,
        }
    }

    pub fn for_each_url(&self, visit: &mut dyn FnMut(&String)) {
        self.for_each_source(&mut |url| visit(url.key()));
    }

    /// Whether the visual list has an image.
    pub fn has_image(&self) -> bool {
        matches!(self, Self::Items(items) if items.iter().any(|item| matches!(item, ContentItem::Url(_) | ContentItem::ScaledUrl(..) | ContentItem::Image(_))))
    }

    /// Visit image candidates in the visual list, never the alternative.
    pub fn for_each_source(&self, visit: &mut dyn FnMut(&ImageUrl)) {
        if let Self::Items(items) = self {
            for item in items {
                match item {
                    ContentItem::Url(u) | ContentItem::ScaledUrl(u, _) => visit(u),
                    ContentItem::Image(image) => image.for_each_source(visit),
                    _ => {}
                }
            }
        }
    }
}

/// Is the content list one image?
pub fn is_single_image(c: &Content) -> bool {
    matches!(c, Content::Items(items) if matches!(items.as_slice(), [ContentItem::Url(_) | ContentItem::ScaledUrl(..) | ContentItem::Image(_)]))
}

/// A valid counter name: any identifier except `none` and the CSS-wide
/// keywords (CSS Lists 3 §4.2).
fn counter_name(name: &str) -> bool {
    !["none", "inherit", "initial", "unset", "revert", "revert-layer", "default"].iter().any(|k| name.eq_ignore_ascii_case(k))
}

fn counter_integer(c: &[Token]) -> Option<i32> {
    values::integer(c).map(|n| n as i32)
}

/// `counter-reset`: `[<name> <integer>? | reversed(<name>) <integer>?]+ | none`.
pub(crate) fn parse_resets(comps: &[&[Token]]) -> Option<Vec<CounterReset>> {
    if comps.len() == 1 && values::is_ident(comps[0], "none") {
        return Some(Vec::new());
    }
    let mut out: Vec<CounterReset> = Vec::new();
    for c in comps {
        if let Some(n) = counter_integer(c) {
            out.last_mut().filter(|l| l.value.is_none())?.value = Some(n);
        } else if let [Token::Ident(name)] = c {
            if !counter_name(name) {
                return None;
            }
            out.push(CounterReset { name: name.clone(), value: None, reversed: false });
        } else if super::fn_name(c).as_deref() == Some("reversed") {
            let args = super::fn_args(c);
            let name = match args.as_slice() {
                [a] => match a.as_slice() {
                    [[Token::Ident(name)]] if counter_name(name) => name.clone(),
                    _ => return None,
                },
                _ => return None,
            };
            out.push(CounterReset { name, value: None, reversed: true });
        } else {
            return None;
        }
    }
    Some(out)
}

/// `counter-increment` / `counter-set`: `[<name> <integer>?]+ | none`.
pub(crate) fn parse_counters(comps: &[&[Token]], default: i32) -> Option<Vec<(String, i32)>> {
    if comps.len() == 1 && values::is_ident(comps[0], "none") {
        return Some(Vec::new());
    }
    let mut out: Vec<(String, i32)> = Vec::new();
    let mut open = false;
    for c in comps {
        if let Some(n) = counter_integer(c) {
            if !open {
                return None;
            }
            out.last_mut()?.1 = n;
            open = false;
        } else if let [Token::Ident(name)] = c {
            if !counter_name(name) {
                return None;
            }
            out.push((name.clone(), default));
            open = true;
        } else {
            return None;
        }
    }
    Some(out)
}

pub fn apply(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, ctx: &ApplyCtx) -> bool {
    match name {
        "content" => {
            if let Some(value) = parse_content(comps, style.color, ctx) {
                style.set_content(value, ctx.pseudo);
            }
        }
        "counter-reset" => {
            if let Some(v) = parse_resets(comps) {
                style.counter_reset = v;
            }
        }
        "counter-set" => {
            if let Some(v) = parse_counters(comps, 0) {
                style.counter_set = v;
            }
        }
        "counter-increment" => {
            if let Some(v) = parse_counters(comps, 1) {
                style.counter_increment = v;
            }
        }
        "quotes" => {
            if comps.len() == 1 {
                if values::is_ident(comps[0], "none") {
                    style.quotes = Vec::new();
                    style.rare_mut().quotes = 1;
                    return true;
                }
                if values::is_ident(comps[0], "auto") {
                    style.quotes = vec![("\u{201C}".into(), "\u{201D}".into()), ("\u{2018}".into(), "\u{2019}".into())];
                    if style.rare.is_some() {
                        style.rare_mut().quotes = 0;
                    }
                    return true;
                }
                if values::is_ident(comps[0], "match-parent") {
                    style.rare_mut().quotes = 2;
                    return true;
                }
            }
            let strs: Vec<String> = comps
                .iter()
                .filter_map(|c| match c {
                    [Token::String(s)] => Some(s.clone()),
                    _ => None,
                })
                .collect();
            if strs.len() == comps.len() && strs.len() % 2 == 0 {
                style.quotes = strs.chunks(2).map(|p| (p[0].clone(), p[1].clone())).collect();
                style.rare_mut().quotes = 3;
            }
        }
        _ => return false,
    }
    true
}

/// `symbols(<system>? <symbol>+)`: the system and its symbols.
pub(crate) fn parse_symbols(c: &[Token]) -> Option<(String, Vec<String>)> {
    if super::fn_name(c).as_deref() != Some("symbols") {
        return None;
    }
    let comps = values::components(&c[1..c.len().saturating_sub(1)]);
    let (system, rest) = match comps.first().and_then(|f| values::ident(f)) {
        Some(k) if ["cyclic", "numeric", "alphabetic", "symbolic", "fixed"].contains(&k.as_str()) => (k, &comps[1..]),
        _ => ("symbolic".to_string(), &comps[..]),
    };
    let syms: Option<Vec<String>> = rest.iter().map(|c| match c {
        [Token::String(s)] => Some(s.clone()),
        _ => None,
    }).collect();
    let syms = syms?;
    let min = if matches!(system.as_str(), "alphabetic" | "numeric") { 2 } else { 1 };
    (syms.len() >= min).then_some((system, syms))
}
