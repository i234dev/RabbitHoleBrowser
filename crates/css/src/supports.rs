//! `@supports` conditions (CSS Conditional 3/4): `not`, `and`, `or`,
//! parentheses, `(property: value)` declarations, `selector()`,
//! `font-tech()` / `font-format()`.
//!
//! A declaration is supported unless its property (or a value keyword it
//! depends on) is one we know we do not implement; a selector is
//! supported when it parses without unknown pseudo-classes or elements.

use crate::selector::{Pseudo, SelectorParser};
use crate::tokenizer::Token;

/// Properties (and `property: value` pairs) the engine does not implement:
/// guards that test them must take the fallback branch.
const UNSUPPORTED_PROPERTIES: &[&str] = &[
    "inset-area",
    "-webkit-initial-letter", "math-depth", "math-shift",
    "hanging-punctuation", "-webkit-box-reflect",
    "container-name-x",
];

/// Properties disabled in this implementation use the same feature
/// detection result in CSSOM and conditional stylesheets.
pub fn property_enabled(name: &str) -> bool {
    !UNSUPPORTED_PROPERTIES.contains(&name)
}

/// Values we do not implement for otherwise supported properties.
const UNSUPPORTED_VALUES: &[(&str, &str)] = &[
    ("display", "masonry"),
    ("grid-template-rows", "masonry"),
    ("grid-template-columns", "masonry"),
];

/// Checks `property: value` against the property grammars, which live in
/// the style crate: `Some(false)` when the property is unknown or the
/// value does not parse, `None` when it cannot tell.
pub type DeclarationValidator = fn(&str, &[Token]) -> Option<bool>;

static VALIDATOR: std::sync::OnceLock<DeclarationValidator> = std::sync::OnceLock::new();

/// Install the declaration validator (first call wins).
pub fn set_declaration_validator(f: DeclarationValidator) {
    let _ = VALIDATOR.set(f);
}

/// Evaluate the prelude of an `@supports` rule.
pub fn evaluate(prelude: &[Token]) -> bool {
    evaluate_in(prelude, false)
}

/// [`evaluate`] for a rule of a sheet that is (`quirks`) or is not parsed in
/// quirks mode: quirky lengths are valid in the former's conditions, though
/// never in `CSS.supports()`.
pub(crate) fn evaluate_in(prelude: &[Token], quirks: bool) -> bool {
    let mut p = Cond { toks: trim(prelude), pos: 0, quirks };
    let r = p.condition();
    r.unwrap_or(false) && p.pos == p.toks.len()
}

fn trim(mut tokens: &[Token]) -> &[Token] {
    while matches!(tokens.first(), Some(Token::Whitespace)) { tokens = &tokens[1..]; }
    while matches!(tokens.last(), Some(Token::Whitespace)) { tokens = &tokens[..tokens.len()-1]; }
    tokens
}

fn declaration_parts(tokens: &[Token]) -> Option<(&str, &[Token])> {
    let [Token::Ident(name), rest @ ..] = trim(tokens) else { return None };
    let [Token::Colon, value @ ..] = trim(rest) else { return None };
    Some((name, trim(value)))
}

/// CSS.supports(conditionText) also accepts an unparenthesized declaration.
pub fn evaluate_script_condition(tokens: &[Token]) -> bool {
    declaration_parts(tokens).map_or_else(|| evaluate(tokens), |(name,value)| evaluate_property(name,value))
}

struct Cond<'a> {
    toks: &'a [Token],
    pos: usize,
    quirks: bool,
}

impl<'a> Cond<'a> {
    fn skip_space(&mut self) {
        while self.toks.get(self.pos) == Some(&Token::Whitespace) { self.pos += 1; }
    }

    fn peek_ident(&mut self) -> Option<String> {
        self.skip_space();
        match self.toks.get(self.pos) {
            Some(Token::Ident(s)) => Some(s.to_ascii_lowercase()),
            _ => None,
        }
    }

    /// `not <in-parens>` | `<in-parens> [and <in-parens>]*` | `... [or ...]*`
    fn condition(&mut self) -> Option<bool> {
        if self.peek_ident().as_deref() == Some("not") {
            self.pos += 1;
            return self.in_parens().map(|v| !v);
        }
        let first = self.in_parens()?;
        match self.peek_ident().as_deref() {
            Some("and") => {
                let mut v = first;
                while self.peek_ident().as_deref() == Some("and") {
                    self.pos += 1;
                    v &= self.in_parens()?;
                }
                Some(v)
            }
            Some("or") => {
                let mut v = first;
                while self.peek_ident().as_deref() == Some("or") {
                    self.pos += 1;
                    v |= self.in_parens()?;
                }
                Some(v)
            }
            _ => Some(first),
        }
    }

    /// The tokens up to the parenthesis closing the one just consumed.
    fn group(&mut self) -> Option<&'a [Token]> {
        let mut depth = 1;
        let start = self.pos;
        while self.pos < self.toks.len() {
            match self.toks[self.pos] {
                Token::OpenParen | Token::Function(_) => depth += 1,
                Token::CloseParen => {
                    depth -= 1;
                    if depth == 0 {
                        let inner = trim(&self.toks[start..self.pos]);
                        self.pos += 1;
                        return Some(inner);
                    }
                }
                _ => {}
            }
            self.pos += 1;
        }
        None
    }

    fn in_parens(&mut self) -> Option<bool> {
        self.skip_space();
        match self.toks.get(self.pos)? {
            Token::OpenParen => {
                self.pos += 1;
                let inner = self.group()?;
                // A nested condition or a declaration.
                if let Some((name,value)) = declaration_parts(inner) {
                    if self.quirks {
                        let mut value = value.to_vec();
                        crate::quirky_lengths(&name.to_ascii_lowercase(), &mut value);
                        return Some(evaluate_property(name, &value));
                    }
                    return Some(evaluate_property(name,value));
                }
                let mut sub = Cond { toks: inner, pos: 0, quirks: self.quirks };
                let v = sub.condition();
                // Unknown syntax inside parentheses is false, not an error.
                Some(v.unwrap_or(false) && sub.pos == inner.len())
            }
            Token::Function(f) => {
                let f = f.to_ascii_lowercase();
                self.pos += 1;
                let inner = self.group()?;
                Some(match f.as_str() {
                    "selector" => selector_supported(inner),
                    "font-format" => single_ident(inner).is_some_and(|f| matches!(f.as_str(), "woff" | "woff2" | "truetype" | "opentype" | "collection")),
                    "font-tech" => single_ident(inner).is_some_and(|f| font_tech_supported(&f)),
                    "at-rule" => at_rule_supported(inner),
                    // Named features the engine implements (CSS Conditional 5).
                    "named-feature" => single_ident(trim(inner)).is_some_and(|f| f == "anchor-position-follows-transforms"),
                    _ => false,
                })
            }
            _ => None,
        }
    }
}

/// Split `!important` off a declaration value; `None` when the value has
/// another `!` (an invalid declaration).
fn strip_important(value: &[Token]) -> Option<&[Token]> {
    match value.iter().position(|t| matches!(t, Token::Delim('!'))) {
        None => Some(value),
        Some(i) => match trim(&value[i + 1..]) {
            [Token::Ident(s)] if s.eq_ignore_ascii_case("important") => Some(trim(&value[..i])),
            _ => None,
        },
    }
}

/// A declaration value is never valid with a top-level `;`, a mismatched
/// closing bracket or bad tokens. Blocks still open at the end of the input
/// are closed by it (css-syntax), so `translateX(1px` is well formed.
pub(crate) fn well_formed(value: &[Token]) -> bool {
    let mut stack = Vec::new();
    for t in value {
        match t {
            Token::Semicolon if stack.is_empty() => return false,
            Token::BadString | Token::BadUrl => return false,
            Token::OpenParen | Token::Function(_) => stack.push(')'),
            Token::OpenBracket => stack.push(']'),
            Token::OpenBrace => stack.push('}'),
            Token::CloseParen | Token::CloseBracket | Token::CloseBrace => {
                let want = match t {
                    Token::CloseParen => ')',
                    Token::CloseBracket => ']',
                    _ => '}',
                };
                if stack.pop() != Some(want) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// Validate the original component values, preserving whitespace for the
/// property's grammar (including math operators and descendant combinators).
pub fn evaluate_property(name: &str, value: &[Token]) -> bool {
    let name = name.to_ascii_lowercase();
    let Some(value) = strip_important(trim(value)) else { return false };
    if !well_formed(value) || !crate::function::valid_calls(value) {
        return false;
    }
    if name.starts_with("--") {
        return name.len() > 2 && matches!(crate::Tokenizer::tokenize(&name).as_slice(), [Token::Ident(n)] if n == &name);
    }
    if value.is_empty() {
        return false;
    }
    if !property_enabled(&name) {
        return false;
    }
    let values: Vec<String> = value
        .iter()
        .filter_map(|t| match t {
            Token::Ident(s) => Some(s.to_ascii_lowercase()),
            Token::Function(f) => Some(format!("{}(", f.to_ascii_lowercase())),
            _ => None,
        })
        .collect();
    if UNSUPPORTED_VALUES.iter().any(|(p, v)| *p == name && values.iter().any(|x| x == v)) {
        return false;
    }
    // Value functions we do not implement anywhere.
    if values.iter().any(|v| v == "if(" || (v == "random(" && VALIDATOR.get().is_none())) {
        return false;
    }
    // Vendor-prefixed properties of other engines.
    if VALIDATOR.get().is_none() && (name.starts_with("-moz-") || name.starts_with("-ms-") || name.starts_with("-o-")) {
        return false;
    }
    match VALIDATOR.get() {
        Some(validate) => validate(&name, value).unwrap_or(true),
        None => true,
    }
}

/// A selector parsed with an unknown pseudo-class or pseudo-element
/// somewhere, including inside the forgiving lists of `:is()` and alike.
fn has_unknown(sel: &crate::selector::Selector) -> bool {
    sel.compounds.iter().any(|c| {
        c.pseudos.iter().any(|p| match p {
            Pseudo::Never => true,
            Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Where(l) | Pseudo::Host(l) | Pseudo::HostContext(l) | Pseudo::Slotted(l) => {
                l.iter().any(has_unknown)
            }
            Pseudo::NthChildOf(_, _, l) | Pseudo::NthLastChildOf(_, _, l) => l.iter().any(has_unknown),
            Pseudo::Has(l) => l.iter().any(|(_, s)| has_unknown(s)),
            _ => false,
        })
    })
}

/// `selector(<complex-selector>)`: one selector (not a list) that parses
/// with known pseudo-classes and pseudo-elements only.
fn selector_supported(toks: &[Token]) -> bool {
    let mut p = SelectorParser::new(toks);
    p.support_query = true;
    match p.parse_list() {
        Some(list) => list.len() == 1 && !list.iter().any(|s| has_unknown(s) || crate::selector::has_invalid_after_part(s)),
        None => false,
    }
}

/// Font technologies `font-tech()` and `@font-face` `tech()` accept as
/// supported (compared lower case): the OpenType layout features, variable
/// fonts, CPAL palettes and the COLR v0, sbix and CBDT color glyph
/// formats. COLR v1 is not painted yet, so it stays unsupported.
pub fn font_tech_supported(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "features-opentype" | "variations" | "palettes" | "color-colrv0" | "color-cbdt" | "color-sbix")
}

/// Every font technology keyword of the CSS Fonts specification, for
/// parsing `@font-face` `tech()` lists (supported or not).
pub fn font_tech_known(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "features-opentype" | "features-aat" | "features-graphite" | "color-colrv0" | "color-colrv1" | "color-svg" | "color-sbix" | "color-cbdt" | "variations" | "palettes" | "incremental"
    )
}

/// The single identifier argument of `font-format()` / `font-tech()`.
fn single_ident(toks: &[Token]) -> Option<String> {
    match toks {
        [Token::Ident(s)] => Some(s.to_ascii_lowercase()),
        _ => None,
    }
}

/// `at-rule(<at-keyword>)`: at-rules the parser knows.
fn at_rule_supported(toks: &[Token]) -> bool {
    match toks {
        [Token::AtKeyword(k)] => matches!(
            k.to_ascii_lowercase().as_str(),
            "media" | "supports" | "import" | "namespace" | "font-face" | "keyframes" | "-webkit-keyframes" | "layer"
                | "container" | "scope" | "page" | "property" | "font-feature-values" | "counter-style" | "starting-style" | "position-try"
                // The feature value blocks nested in `@font-feature-values`.
                | "swash" | "stylistic" | "ornaments" | "annotation" | "styleset" | "character-variant" | "font-palette-values"
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{evaluate, evaluate_property};
    use crate::tokenizer::Tokenizer;

    fn ok(s: &str) -> bool {
        evaluate(&Tokenizer::tokenize(s))
    }

    #[test]
    fn conditions() {
        // progress() is a math function (CSS Values 5 §progress()).
        assert!(evaluate_property("rotate", &crate::Tokenizer::tokenize("calc(progress(10rem, 20px, 100px) * 180deg)")));
        assert!(evaluate_property("transform", &crate::Tokenizer::tokenize("translateX(40px")));
        assert!(!evaluate_property("transform", &crate::Tokenizer::tokenize("translateX(40px]")));
        assert!(ok("(display: grid)"));
        assert!(ok("(display: flex) and (gap: 1rem)"));
        assert!(!ok("not (display: grid)"));
        assert!(ok("(display: grid) or (anchor-name: --a)"));
        assert!(ok("(anchor-name: --a)"));
        assert!(ok("(position-visibility: anchors-visible)"));
        assert!(ok("(grid-template-columns: subgrid)"));
        assert!(ok("selector(:has(a))"));
        assert!(ok("selector(:focus-visible)"));
        assert!(!ok("selector(:totally-unknown)"));
        assert!(ok("not selector(:totally-unknown)"));
        assert!(ok("((display: grid))"));
        assert!(!ok("(-moz-appearance: none)"));
        assert!(ok("(--custom: 1)"));
        assert!(!ok("display: grid"));
        assert!(!ok("(margin: 0;)"));
        assert!(!ok("(margin: 0])"));
        assert!(ok("(--foo: whatever !important)"));
        assert!(!ok("(--foo: whatever !bogus)"));
        assert!(ok("(--foo:)"));
        assert!(!ok("selector(div, div)"));
        assert!(!ok("selector(:is(:foo, .a))"));
        assert!(ok("selector(:is(.a))"));
        assert!(!ok("selector(:is(:has(:foo, a), .b))"));
        assert!(!ok("selector(:has(:is(.a, :has(.b))))"));
        assert!(!ok("selector(:where(.a, ::before))"));
        assert!(ok("selector(:has(+ div.icon-* > b))"));
        assert!(ok("named-feature(anchor-position-follows-transforms)"));
        assert!(ok("named-feature( anchor-position-follows-transforms )"));
        assert!(!ok("named-feature(  foo   anchor-position-follows-transforms  )"));
        assert!(!ok("named-feature(unknown-feature)"));
        assert!(ok("font-format(opentype)"));
        assert!(!ok("font-format(truetype opentype)"));
        assert!(!ok("font-format(\"woff\")"));
        assert!(!ok("font-tech(features-opentype, color-COLRv0)"));
        assert!(ok("font-tech(variations)"));
        assert!(ok("font-tech(PALETTES)"));
        assert!(!ok("font-tech(color-COLRv1)"));
        assert!(!ok("font-tech(feature-opentype)"));
        assert!(ok("at-rule(@supports) and at-rule( @media )"));
        assert!(ok("at-rule(@support\\73)"));
        assert!(!ok("at-rule(@foo)"));
        assert!(ok("at-rule(@swash)"));
        assert!(!ok("at-rule(@charset)"));
    }
}
