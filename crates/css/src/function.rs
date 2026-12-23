//! Signatures and component-value arguments of CSS custom functions.

use super::{Nesting, Token};

#[derive(Debug, Clone)]
pub struct Signature {
    pub name: String,
    pub parameters: Vec<Parameter>,
    pub returns: Syntax,
}

#[derive(Debug, Clone)]
pub struct Parameter {
    pub name: String,
    pub syntax: Syntax,
    pub default: Option<Vec<Token>>,
}

#[derive(Debug, Clone, Default)]
pub struct Syntax(Vec<Component>);

#[derive(Debug, Clone)]
struct Component {
    name: String,
    typed: bool,
    repeat: Option<char>,
}

const TYPES: &[&str] = &[
    "angle", "color", "custom-ident", "image", "integer", "length", "length-percentage",
    "number", "percentage", "resolution", "string", "time", "url", "transform-function",
    "transform-list",
];

const MATH_FUNCTIONS: &[&str] = &["calc", "min", "max", "clamp", "round", "mod", "rem", "abs"];

pub fn trim(value: &[Token]) -> &[Token] {
    let start = value.iter().position(|t| *t != Token::Whitespace).unwrap_or(value.len());
    let end = value.iter().rposition(|t| *t != Token::Whitespace).map_or(start, |i| i + 1);
    &value[start..end]
}

/// Consume the arguments after a function token, preserving inner blocks.
pub fn function_contents(tokens: &[Token]) -> Option<(&[Token], &[Token])> {
    let mut nesting = Nesting::default();
    for (i, token) in tokens.iter().enumerate() {
        if *token == Token::CloseParen && nesting.is_empty() {
            return Some((&tokens[..i], &tokens[i + 1..]));
        }
        nesting.feed(token);
    }
    None
}

pub fn split_on<'a>(tokens: &'a [Token], separator: &Token) -> Vec<&'a [Token]> {
    let mut parts = Vec::new();
    let mut nesting = Nesting::default();
    let mut start = 0;
    for (i, token) in tokens.iter().enumerate() {
        if token == separator && nesting.is_empty() {
            parts.push(trim(&tokens[start..i]));
            start = i + 1;
        } else {
            nesting.feed(token);
        }
    }
    parts.push(trim(&tokens[start..]));
    parts
}

pub fn split_at_first<'a>(tokens: &'a [Token], separator: &Token) -> Option<(&'a [Token], &'a [Token])> {
    let mut nesting = Nesting::default();
    for (i, token) in tokens.iter().enumerate() {
        if token == separator && nesting.is_empty() {
            return Some((trim(&tokens[..i]), trim(&tokens[i + 1..])));
        }
        nesting.feed(token);
    }
    None
}

/// Each argument occupies a comma-separated position. A whole argument
/// enclosed in braces permits its value to contain otherwise bare commas.
pub fn arguments(tokens: &[Token]) -> Vec<&[Token]> {
    if trim(tokens).is_empty() {
        return Vec::new();
    }
    split_on(tokens, &Token::Comma)
}

pub fn unbrace(tokens: &[Token]) -> &[Token] {
    if !matches!(tokens.first(), Some(Token::OpenBrace)) {
        return tokens;
    }
    let mut nesting = Nesting::default();
    for (i, token) in tokens.iter().enumerate() {
        nesting.feed(token);
        if nesting.is_empty() {
            return if i + 1 == tokens.len() { trim(&tokens[1..i]) } else { tokens };
        }
    }
    tokens
}

/// A custom function call is syntactically valid without resolving its
/// name or testing its arguments against any particular signature.
pub fn valid_calls(value: &[Token]) -> bool {
    value.iter().enumerate().all(|(index, token)| {
        let Token::Function(name) = token else { return true };
        if name.eq_ignore_ascii_case("random-item") {
            let Some((inner, _)) = function_contents(&value[index + 1..]) else { return false };
            let args = arguments(inner);
            // The key is parsed after substitution. Each choice may be
            // empty and wrapping the whole choice allows internal commas.
            return args.len() >= 2 && !args[0].is_empty()
                && args.iter().all(|arg| arg.is_empty() || valid_argument(arg));
        }
        if name.eq_ignore_ascii_case("ident") {
            // The individual pieces are checked after substitution, e.g.
            // the comma inside rgb() is not an argument separator here.
            let Some((inner, _)) = function_contents(&value[index + 1..]) else { return false };
            let arg = trim(inner);
            return split_at_first(arg, &Token::Comma).is_none() && valid_argument(arg);
        }
        if name.eq_ignore_ascii_case("var") || name.eq_ignore_ascii_case("env") {
            // var( <name> [, <declaration-value>?]? ) and env() alike: the name
            // is not empty and is not mixed with a {} block.
            // (A function the end of input closes is fine; a stray closer
            // inside a block is not.)
            let Some((inner, _)) = function_contents(&value[index + 1..]) else { return crate::supports::well_formed(&value[index..]) };
            let inner = trim(inner);
            let mut top = Nesting::default();
            let mut cut = inner.len();
            for (i, t) in inner.iter().enumerate() {
                if *t == Token::Comma && top.is_empty() { cut = i; break; }
                top.feed(t);
            }
            let head: &[Token] = &inner[..cut];
            let head = trim(head);
            let mut nesting = Nesting::default();
            let mut blocks = 0;
            for t in head {
                if nesting.is_empty() && *t == Token::OpenBrace { blocks += 1; }
                nesting.feed(t);
            }
            let empty_block = matches!(head, [Token::OpenBrace, rest @ ..] if matches!(trim(&rest[..rest.len().saturating_sub(1)]), []));
            return !head.is_empty() && !empty_block && (blocks == 0 || (blocks == 1 && head.first() == Some(&Token::OpenBrace) && head.last() == Some(&Token::CloseBrace)));
        }
        if !name.starts_with("--") { return true; }
        if name.len() == 2 { return false; }
        let Some((inner, _)) = function_contents(&value[index + 1..]) else { return false };
        arguments(inner).into_iter().all(valid_argument)
    })
}

fn valid_argument(argument: &[Token]) -> bool {
    let tokens = unbrace(argument);
    let wrapped = tokens.len() != argument.len();
    if tokens.is_empty() || !crate::supports::well_formed(tokens) {
        return false;
    }
    if !wrapped {
        // The unwrapped dashed-ident + colon spelling is reserved.
        if let [Token::Ident(name), tail @ ..] = tokens {
            if name.len() > 2 && name.starts_with("--") && matches!(trim(tail).first(), Some(Token::Colon)) {
                return false;
            }
        }
    }
    let mut nesting = Nesting::default();
    for token in tokens {
        if nesting.is_empty() && (matches!(token, Token::Delim('!') | Token::Semicolon)
            || (!wrapped && *token == Token::OpenBrace)) {
            return false;
        }
        nesting.feed(token);
    }
    true
}

impl Signature {
    pub fn parse(tokens: &[Token]) -> Option<Self> {
        let [Token::Function(name), tail @ ..] = trim(tokens) else { return None };
        if !name.starts_with("--") || name.len() == 2 {
            return None;
        }
        let (parameters, tail) = function_contents(tail)?;
        let mut names = std::collections::HashSet::new();
        let parameters = arguments(parameters).into_iter().map(|tokens| {
            let [Token::Ident(name), tail @ ..] = tokens else { return None };
            if !name.starts_with("--") || name.len() == 2 || !names.insert(name) {
                return None;
            }
            let tail = split_on(tail, &Token::Colon);
            let (syntax, default) = match tail.as_slice() {
                [syntax] => (*syntax, None),
                [syntax, default] if !default.is_empty() => (*syntax, Some(*default)),
                _ => return None,
            };
            let syntax = if syntax.is_empty() { Syntax::default() } else { Syntax::parse(syntax)? };
            if let Some(value) = default {
                if value.iter().any(|t| matches!(t, Token::Delim('!') | Token::Semicolon)) {
                    return None;
                }
                let dynamic = value.iter().any(|t| matches!(t, Token::Function(n) if n.starts_with("--") || matches!(n.to_ascii_lowercase().as_str(), "var" | "attr" | "env" | "if" | "random" | "random-item")));
                if !dynamic && wide_keyword(value).is_none() && !syntax.matches(unbrace(value)) {
                    return None;
                }
            }
            Some(Parameter { name: name.clone(), syntax, default: default.map(|value| value.to_vec()) })
        }).collect::<Option<Vec<_>>>()?;
        let returns = match trim(tail) {
            [] => Syntax::default(),
            [Token::Ident(word), syntax @ ..] if word.eq_ignore_ascii_case("returns") => Syntax::parse(trim(syntax))?,
            _ => return None,
        };
        Some(Self { name: name.clone(), parameters, returns })
    }
}

impl Syntax {
    /// The `syntax` of a registered custom property (the text of its
    /// string: `*`, or `|`-separated components).
    pub fn parse_string(text: &str) -> Option<Self> {
        // A data type name is written as is: no escapes (CSS Properties and
        // Values API 5.4).
        if text.split('<').skip(1).any(|t| t.split('>').next().is_some_and(|name| name.contains('\\'))) {
            return None;
        }
        let tokens = crate::Tokenizer::tokenize(text);
        let tokens = trim(&tokens);
        if tokens == [Token::Delim('*')] {
            return Some(Self::default());
        }
        // A multiplier follows its component directly, and a type name is
        // written without inner spaces.
        for (i, t) in tokens.iter().enumerate() {
            if matches!(t, Token::Delim('+' | '#')) && matches!(tokens.get(i.wrapping_sub(1)), Some(Token::Whitespace) | None) {
                return None;
            }
            if matches!(t, Token::Delim('<')) && matches!(tokens.get(i + 1), Some(Token::Whitespace)) {
                return None;
            }
            if matches!(t, Token::Delim('>')) && matches!(tokens.get(i.wrapping_sub(1)), Some(Token::Whitespace)) {
                return None;
            }
        }
        if tokens.is_empty() || tokens.iter().any(|t| !matches!(t, Token::Whitespace | Token::Ident(_) | Token::Delim('<' | '>' | '|' | '+' | '#'))) {
            return None;
        }
        Self::parse_terms(tokens, true)
    }

    /// The components: (type or keyword name, typed, multiplier).
    pub fn components(&self) -> impl Iterator<Item = (&str, bool, Option<char>)> {
        self.0.iter().map(|c| (c.name.as_str(), c.typed, c.repeat))
    }

    fn parse(tokens: &[Token]) -> Option<Self> {
        let grouped = matches!(tokens.first(), Some(Token::Function(name)) if name.eq_ignore_ascii_case("type"));
        let tokens = if grouped {
            let (body, tail) = function_contents(&tokens[1..])?;
            if !trim(tail).is_empty() { return None; }
            trim(body)
        } else {
            tokens
        };
        if grouped && tokens == [Token::Delim('*')] {
            return Some(Self::default());
        }
        Self::parse_terms(tokens, grouped)
    }

    fn parse_terms(tokens: &[Token], grouped: bool) -> Option<Self> {
        let terms = split_on(tokens, &Token::Delim('|'));
        if !grouped && terms.len() > 1 { return None; }
        let parsed = terms.into_iter().map(|term| {
            let tokens: Vec<_> = term.iter().filter(|t| **t != Token::Whitespace).collect();
            let (name, typed, tail) = match tokens.as_slice() {
                [Token::Delim('<'), Token::Ident(name), Token::Delim('>'), tail @ ..] if TYPES.contains(&name.as_str()) => (name, true, tail),
                [Token::Ident(name), tail @ ..] if wide_keyword(&[Token::Ident(name.clone())]).is_none() && !name.eq_ignore_ascii_case("default") => (name, false, tail),
                _ => return None,
            };
            let repeat = match tail {
                [] => None,
                [Token::Delim(c @ ('+' | '#'))] if name != "transform-list" => Some(*c),
                _ => return None,
            };
            Some(Component { name: name.clone(), typed, repeat })
        }).collect::<Option<Vec<_>>>()?;
        Some(Self(parsed))
    }

    pub fn css_text(&self, escape: impl Fn(&str) -> String) -> String {
        if self.0.is_empty() { return "*".to_owned(); }
        self.0.iter().map(|component| {
            let mut s = if component.typed { format!("<{}>", component.name) } else { escape(&component.name) };
            if let Some(c) = component.repeat { s.push(c); }
            s
        }).collect::<Vec<_>>().join(" | ")
    }

    pub fn is_universal(&self) -> bool { self.0.is_empty() }

    pub fn matches(&self, value: &[Token]) -> bool {
        let value = trim(value);
        self.is_universal() || self.0.iter().any(|component| match component.repeat {
            Some('+') => !value.is_empty() && split_on(value, &Token::Whitespace).into_iter().filter(|item| !item.is_empty()).all(|item| component.matches_one(item)),
            Some('#') => split_on(value, &Token::Comma).into_iter().all(|item| component.matches_one(item)),
            _ => component.matches_one(value),
        })
    }

    pub fn single_type(&self) -> Option<&str> {
        match self.0.as_slice() {
            [component] if component.typed && component.repeat.is_none() => Some(&component.name),
            _ => None,
        }
    }
}

pub fn wide_keyword(value: &[Token]) -> Option<&str> {
    let [Token::Ident(word)] = trim(value) else { return None };
    ["inherit", "initial", "unset", "revert", "revert-layer", "revert-rule"]
        .into_iter().find(|keyword| word.eq_ignore_ascii_case(keyword))
}

impl Component {
    fn matches_one(&self, value: &[Token]) -> bool {
        if !self.typed {
            return matches!(value, [Token::Ident(name)] if name.eq_ignore_ascii_case(&self.name));
        }
        if let [Token::Function(name), inner @ ..] = value {
            let Some((inner, tail)) = function_contents(inner) else { return false };
            if !tail.is_empty() { return false; }
            let name = name.to_ascii_lowercase();
            return match self.name.as_str() {
                "color" => matches!(name.as_str(), "rgb" | "rgba" | "hsl" | "hsla" | "hwb" | "lab" | "lch" | "oklab" | "oklch" | "color" | "color-mix" | "light-dark"),
                "image" => name.ends_with("gradient") || matches!(name.as_str(), "url" | "image" | "image-set" | "cross-fade" | "element" | "paint"),
                "url" => name == "url" && matches!(trim(inner), [Token::String(_)]),
                "transform-function" | "transform-list" => ["matrix", "translate", "scale", "rotate", "skew", "perspective"].iter().any(|prefix| name.starts_with(prefix)),
                "integer" | "number" | "length" | "length-percentage" | "percentage" | "angle" | "time" | "resolution" => {
                    MATH_FUNCTIONS.contains(&name.as_str()) && inner.iter().any(|t| {
                        matches!(t, Token::Number(..)) && self.name == "integer" || self.matches_one(std::slice::from_ref(t))
                    })
                }
                _ => false,
            };
        }
        match self.name.as_str() {
            "integer" => matches!(value, [Token::Number(n, crate::NumberType::Integer)] if n.is_finite()),
            "number" => matches!(value, [Token::Number(..)]),
            "percentage" => matches!(value, [Token::Percentage(_)]),
            "length" | "length-percentage" => match value {
                [Token::Number(n, _)] => *n == 0.0,
                [Token::Dimension(_, u)] => is_length_unit(u),
                [Token::Percentage(_)] => self.name == "length-percentage",
                _ => false,
            },
            "angle" => matches!(value, [Token::Dimension(_, u)] if ["deg", "rad", "grad", "turn"].iter().any(|unit| u.eq_ignore_ascii_case(unit))),
            "time" => matches!(value, [Token::Dimension(_, u)] if u.eq_ignore_ascii_case("s") || u.eq_ignore_ascii_case("ms")),
            "resolution" => matches!(value, [Token::Dimension(_, u)] if ["dpi", "dpcm", "dppx", "x"].iter().any(|unit| u.eq_ignore_ascii_case(unit))),
            "string" => matches!(value, [Token::String(_)]),
            "url" | "image" => matches!(value, [Token::Url(_)]),
            "custom-ident" => matches!(value, [Token::Ident(n)] if !n.eq_ignore_ascii_case("default") && wide_keyword(value).is_none()),
            "color" => matches!(value, [Token::Hash(hex) | Token::HashUnrestricted(hex)] if matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                || matches!(value, [Token::Ident(_)] if wide_keyword(value).is_none()),
            _ => false,
        }
    }
}

fn is_length_unit(unit: &str) -> bool {
    matches!(unit.to_ascii_lowercase().as_str(),
        "px" | "cm" | "mm" | "q" | "in" | "pt" | "pc" | "em" | "rem" | "ex" | "rex" | "ch" | "rch" | "cap" | "rcap" | "ic" | "ric" | "lh" | "rlh" |
        "vw" | "vh" | "vi" | "vb" | "vmin" | "vmax" | "svw" | "svh" | "svi" | "svb" | "svmin" | "svmax" | "lvw" | "lvh" | "lvi" | "lvb" | "lvmin" |
        "lvmax" | "dvw" | "dvh" | "dvi" | "dvb" | "dvmin" | "dvmax" | "cqw" | "cqh" | "cqi" | "cqb" | "cqmin" | "cqmax")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_preserve_typed_defaults_and_nested_commas() {
        let tokens = crate::Tokenizer::tokenize("--measure(--x type(<length> | auto): var(--base, 10px), --y <number>#) returns <length>");
        let rule = Signature::parse(&tokens).unwrap();
        assert_eq!(rule.name, "--measure");
        assert_eq!(rule.parameters.len(), 2);
        assert_eq!(rule.parameters[0].syntax.css_text(str::to_owned), "<length> | auto");
        assert_eq!(rule.parameters[1].syntax.css_text(str::to_owned), "<number>#");
        assert_eq!(rule.returns.single_type(), Some("length"));
        assert!(Signature::parse(&crate::Tokenizer::tokenize("--bad(--x <length>: 1deg)")).is_none());
        assert!(Signature::parse(&crate::Tokenizer::tokenize("--bad(--x) returns <transform-list>+")).is_none());
    }

    #[test]
    fn calls_reject_empty_arguments_and_unwrapped_names_or_braces() {
        let valid = |source| valid_calls(&crate::Tokenizer::tokenize(source));
        // env() (CSS Environment Variables 1 §3).
        for source in ["env()", "env(, 10px)", "env({})", "env({--x} --y)", "env(test {0})"] {
            assert!(!valid(source), "{source}");
        }
        for source in ["env(test)", "env(test,)", "env(test 0 1, green)", "env(a (),)"] {
            assert!(valid(source), "{source}");
        }
        assert!(valid("--value()"));
        assert!(valid("--value({--name:}, var(--x, 5px))"));
        assert!(!valid("--value(--name:)"));
        assert!(!valid("--value(5px {})"));
        assert!(!valid("--value({x !important})"));
        assert!(!valid("--value(5px, {})"));
        assert!(!valid("--value(--nested(,))"));
    }
}
