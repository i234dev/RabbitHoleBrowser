//! CSS parsing: tokenizer, selectors and a stylesheet/declaration parser
//! with `@media` evaluation and `@import` discovery.

pub mod container;
pub mod function;
pub mod position_try;
pub mod selector;
pub mod supports;
pub mod tokenizer;

pub use selector::{matches, matches_with, MatchState, PseudoElement, Selector, Specificity};
pub use tokenizer::{Token, Tokenizer};

/// A parsed declaration. `value` is the raw component-value token list with
/// leading/trailing whitespace trimmed; property handlers interpret it.
#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    pub name: String,
    pub value: Vec<Token>,
    pub important: bool,
}

#[derive(Debug, Clone)]
pub struct StyleRule {
    pub selectors: Vec<Selector>,
    pub declarations: Vec<Declaration>,
    /// Cascade layer (`@layer`, dotted for nested layers); `None` for
    /// unlayered rules. A rule without selectors only records a layer's
    /// place in the layer order (`@layer a, b;`).
    pub layer: Option<std::sync::Arc<str>>,
    /// Enclosing `@container` queries (all must hold).
    pub container: Option<std::sync::Arc<Vec<container::ContainerQuery>>>,
    /// Enclosing `@scope` bounds, from the outermost to the innermost.
    pub scopes: Option<std::sync::Arc<Vec<StyleScope>>>,
    /// `RULE_USES_*` bits of the declarations, found once at parse time.
    pub flags: u8,
}

#[derive(Debug, Clone)]
pub struct StyleScope {
    pub start: Option<std::sync::Arc<Vec<Selector>>>,
    pub end: Option<std::sync::Arc<Vec<Selector>>>,
}

/// Some declaration uses `attr()` substituted at computed-value time.
pub const RULE_USES_ATTR: u8 = 1;
/// Some declaration is `revert` or `revert-layer`.
pub const RULE_USES_ROLLBACK: u8 = 2;
/// Some declaration calls a CSS custom function (or `if()`, evaluated the
/// same way).
pub const RULE_USES_CUSTOM_FUNCTION: u8 = 4;

/// Whether a value calls a custom function or `if()` / `inherit()`, which
/// evaluate against the element at computed-value time. (An `if()` with
/// `attr()` values or URLs is left alone: attribute-tainted values, which
/// must not become URLs, are not tracked through its conditions.)
pub fn value_uses_custom_function(value: &[Token]) -> bool {
    let (mut conditional, mut unsafe_inputs) = (false, false);
    for t in value {
        match t {
            Token::Function(name) if name.starts_with("--") => return true,
            Token::Function(name) => {
                unsafe_inputs |= ["attr", "url", "src", "image", "image-set", "-webkit-image-set", "cross-fade"].iter().any(|n| name.eq_ignore_ascii_case(n));
                conditional |= name.eq_ignore_ascii_case("if") || name.eq_ignore_ascii_case("inherit");
            }
            Token::Url(_) => unsafe_inputs = true,
            _ => {}
        }
    }
    conditional && !unsafe_inputs
}

/// Does a declaration need `attr()` substituted at computed-value time?
/// (`content: attr(name)` without type or fallback is left to layout.)
pub fn declaration_uses_attr(d: &Declaration) -> bool {
    // Tree-counting functions also read the element (CSS Values 5 §8).
    if d.value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("sibling-index") || f.eq_ignore_ascii_case("sibling-count"))) {
        return true;
    }
    let mut calls = d.value.iter().enumerate().filter(|(_, t)| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("attr"))).peekable();
    if calls.peek().is_none() {
        return false;
    }
    if d.name != "content" {
        return true;
    }
    calls.any(|(i, _)| {
        let inner: Vec<&Token> = d.value[i + 1..].iter().take_while(|t| **t != Token::CloseParen).filter(|t| !matches!(t, Token::Whitespace)).collect();
        !matches!(inner.as_slice(), [Token::Ident(_)])
    })
}

#[derive(Clone, Copy)]
pub enum Rollback {
    Origin,
    Layer,
    Rule,
}

/// A rollback keyword used as an entire declaration value.
pub fn rollback_keyword(d: &Declaration) -> Option<Rollback> {
    value_rollback_keyword(&d.value)
}

/// A rollback keyword after computed value substitution.
pub fn value_rollback_keyword(value: &[Token]) -> Option<Rollback> {
    match function::trim(value) {
        [Token::Ident(s)] if s.eq_ignore_ascii_case("revert-layer") => Some(Rollback::Layer),
        [Token::Ident(s)] if s.eq_ignore_ascii_case("revert") => Some(Rollback::Origin),
        [Token::Ident(s)] if s.eq_ignore_ascii_case("revert-rule") => Some(Rollback::Rule),
        _ => None,
    }
}

fn rule_flags(decls: &[Declaration]) -> u8 {
    let mut f = 0;
    for d in decls {
        if declaration_uses_attr(d) {
            f |= RULE_USES_ATTR;
        }
        if rollback_keyword(d).is_some() {
            f |= RULE_USES_ROLLBACK;
        }
        if f & RULE_USES_CUSTOM_FUNCTION == 0 && value_uses_custom_function(&d.value) {
            f |= RULE_USES_CUSTOM_FUNCTION;
        }
    }
    f
}

#[derive(Debug, Clone)]
pub enum Rule {
    Style(StyleRule),
    Media {
        query: MediaQuery,
        rules: Vec<Rule>,
    },
    /// `@import url(...) media;` — the engine resolves and inlines these.
    Import {
        href: String,
        query: MediaQuery,
    },
    /// `@font-face`, `@keyframes`, `@supports` (evaluated as true when the
    /// condition uses properties we know), etc.
    Supports {
        matches: bool,
        rules: Vec<Rule>,
    },
    /// `@font-face { ... }` descriptors (font-family, src, font-weight, ...).
    FontFace(Vec<Declaration>),
    /// `@color-profile <name> { ... }` descriptors (`src`, ...); the name
    /// is a dashed ident (`device-cmyk` is not supported).
    ColorProfile { name: String, declarations: Vec<Declaration> },
    PositionTry { name: String, declarations: Vec<Declaration> },
    /// `@property --name { syntax; inherits; initial-value }` (CSS
    /// Properties and Values API), descriptors not yet validated.
    Property { name: String, declarations: Vec<Declaration> },
    Function(std::sync::Arc<FunctionRule>),
    /// `@font-feature-values <family>#` (CSS Fonts 4 §6.9.1): for each
    /// family, (block kind such as `styleset`, value name, numbers).
    FontFeatureValues {
        families: Vec<String>,
        values: Vec<(String, String, Vec<u32>)>,
    },
    /// `@keyframes name { from {..} 50% {..} to {..} }`
    Keyframes {
        name: String,
        frames: Vec<Keyframe>,
    },
}

/// A tree-scoped CSS custom function with its parsed declaration signature.
#[derive(Debug, Clone)]
pub struct FunctionRule {
    pub signature: function::Signature,
    pub layer: Option<std::sync::Arc<str>>,
    pub body: Vec<FunctionStatement>,
}

#[derive(Debug, Clone)]
pub enum FunctionStatement {
    Descriptor(Declaration),
    Media(MediaQuery, Vec<FunctionStatement>),
    Supports(Vec<FunctionStatement>),
    Container(container::ContainerQuery, Vec<FunctionStatement>),
}

/// An ordinary animation offset or a percentage of a named timeline range.
#[derive(Debug, PartialEq)]
pub struct KeyframeSelector {
    pub range: Option<String>,
    pub percentage: f32,
}

/// A malformed selector invalidates its entire comma-separated block.
pub fn keyframe_selectors(tokens: &[Token]) -> Option<Vec<KeyframeSelector>> {
    tokens.split(|t| *t == Token::Comma).map(|item| {
        let mut parts = item.iter().filter(|t| **t != Token::Whitespace);
        let (range, percentage) = match (parts.next()?, parts.next()) {
            (Token::Ident(k), None) if k.eq_ignore_ascii_case("from") => (None, 0.0),
            (Token::Ident(k), None) if k.eq_ignore_ascii_case("to") => (None, 100.0),
            (Token::Percentage(p), None) if (0.0..=100.0).contains(p) => (None, *p),
            (Token::Ident(k), Some(Token::Percentage(p))) if p.is_finite() => {
                let name = k.to_ascii_lowercase();
                if !matches!(name.as_str(), "cover" | "contain" | "entry" | "exit" | "entry-crossing" | "exit-crossing") {
                    return None;
                }
                (Some(name), *p)
            }
            _ => return None,
        };
        parts.next().is_none().then_some(KeyframeSelector { range, percentage })
    }).collect()
}

#[derive(Debug, Clone)]
pub struct Keyframe {
    /// Offsets in 0.0..=1.0 (`from` = 0, `to` = 1, percentages / 100).
    pub offsets: Vec<f32>,
    pub declarations: Vec<Declaration>,
}

#[derive(Debug, Clone, Default)]
pub struct Stylesheet {
    /// The parsed rule tree is shared by cached copies of the same source.
    /// Scope and source metadata belong to each use of the sheet.
    pub rules: std::sync::Arc<Vec<Rule>>,
    /// Absolute URL of the sheet, used to resolve `url()` values and
    /// `@import`s. `None` for inline `<style>` (document base applies).
    pub base_url: Option<String>,
    /// Shadow roots this sheet is scoped to (`<style>` inside a shadow tree
    /// or adopted by a shadow root). Empty: a document stylesheet.
    pub shadow_scopes: Vec<usize>,
    /// Identity of the sheet's source (text / URL, media, base) assigned by
    /// the embedder when it collects sheets; 0 = unknown. Lets the style
    /// engine tell which sheets changed between two collections.
    pub source_id: u64,
}

/// Simplified media query: a disjunction of conjunctions of features.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaQuery {
    pub alternatives: Vec<MediaAlternative>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaAlternative {
    pub negated: bool,
    /// `screen`, `all`, `print`, ... (None == all)
    pub media_type: Option<String>,
    pub features: Vec<MediaFeature>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MediaFeature {
    Width(f32),
    Height(f32),
    MinWidth(f32),
    MaxWidth(f32),
    MinHeight(f32),
    MaxHeight(f32),
    /// `(orientation: landscape)` etc. — stored as (name, value)
    Other(String, String),
    Condition(Box<MediaQuery>),
    /// Something we could not understand; evaluates to false.
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub struct MediaEnv {
    pub width: f32,
    pub height: f32,
    pub screen: bool,
    /// Scripting is enabled (`@media (scripting: enabled)`).
    pub scripting: bool,
}

impl MediaQuery {
    pub fn always() -> Self {
        MediaQuery { alternatives: vec![] }
    }

    pub fn evaluate(&self, env: &MediaEnv) -> bool {
        if self.alternatives.is_empty() {
            return true;
        }
        self.alternatives.iter().any(|a| a.evaluate(env))
    }
}

impl MediaAlternative {
    fn evaluate(&self, env: &MediaEnv) -> bool {
        let type_ok = match self.media_type.as_deref() {
            None | Some("all") => true,
            Some("screen") => env.screen,
            Some("print") => !env.screen,
            Some(_) => false,
        };
        let features_ok = self.features.iter().all(|f| match f {
            MediaFeature::Width(w) => env.width == *w,
            MediaFeature::Height(h) => env.height == *h,
            MediaFeature::MinWidth(w) => env.width >= *w,
            MediaFeature::MaxWidth(w) => env.width <= *w,
            MediaFeature::MinHeight(h) => env.height >= *h,
            MediaFeature::MaxHeight(h) => env.height <= *h,
            MediaFeature::Other(name, value) if is_numeric_feature(name) => numeric_feature(name, value),
            MediaFeature::Other(name, value) => match (name.as_str(), value.as_str()) {
                ("width", "") => env.width > 0.0,
                ("height", "") => env.height > 0.0,
                ("orientation", "landscape") => env.width >= env.height,
                ("orientation", "portrait") => env.width < env.height,
                ("prefers-color-scheme", "light") => true,
                ("prefers-color-scheme", "dark") => false,
                ("prefers-reduced-motion", _) => true,
                // A touch screen on Android, a mouse elsewhere.
                ("hover" | "any-hover", "hover") => !cfg!(target_os = "android"),
                ("hover" | "any-hover", "none") => cfg!(target_os = "android"),
                ("pointer" | "any-pointer", "fine") => !cfg!(target_os = "android"),
                ("pointer" | "any-pointer", "coarse") => cfg!(target_os = "android"),
                // Boolean forms: true unless the value would be `none`.
                ("hover" | "any-hover", "") => !cfg!(target_os = "android"),
                ("pointer" | "any-pointer", "") => true,
                ("scripting", "enabled") => env.scripting,
                ("scripting", "none") => !env.scripting,
                ("scripting", "initial-only") => false,
                ("min-resolution", _) | ("max-resolution", _) | ("-webkit-min-device-pixel-ratio", _) => false,
                _ => false,
            },
            MediaFeature::Condition(query) => query.evaluate(env),
            MediaFeature::Unknown => false,
        });
        let result = type_ok && features_ok;
        if self.negated {
            !result
        } else {
            result
        }
    }
}

/// Integer device features (Media Queries 4 §6): bits per color component
/// (8), monochrome bits (0), color map entries (0), grid device (0).
fn device_integer(base: &str) -> Option<f32> {
    match base {
        "color" => Some(8.0),
        "monochrome" | "color-index" | "grid" => Some(0.0),
        _ => None,
    }
}

fn is_numeric_feature(name: &str) -> bool {
    let base = name.strip_prefix("min-").or_else(|| name.strip_prefix("max-")).unwrap_or(name);
    device_integer(base).is_some()
}

/// Evaluate `(color)`, `(min-color: 1)`, `(max-monochrome: 0)`, ...
fn numeric_feature(name: &str, value: &str) -> bool {
    let (op, base) = match (name.strip_prefix("min-"), name.strip_prefix("max-")) {
        (Some(b), _) => ('>', b),
        (_, Some(b)) => ('<', b),
        _ => ('=', name),
    };
    let Some(actual) = device_integer(base) else { return false };
    if value.is_empty() {
        // Boolean context; `min-`/`max-` need a value.
        return op == '=' && actual != 0.0;
    }
    match value.parse::<f32>() {
        Ok(n) if n >= 0.0 && n.fract() == 0.0 => match op {
            '>' => actual >= n,
            '<' => actual <= n,
            _ => actual == n,
        },
        _ => false,
    }
}

impl Stylesheet {
    /// Collect the style rules that apply under `env`, in source order,
    /// flattening `@media` / `@supports` groups.
    pub fn active_rules<'a>(&'a self, env: &MediaEnv, out: &mut Vec<&'a StyleRule>) {
        self.visit_active_rules(env, &mut |rule| {
            if let Rule::Style(style) = rule {
                out.push(style);
            }
        });
    }

    /// Visit rules inside active global conditional groups, in source order.
    pub fn visit_active_rules<'a>(&'a self, env: &MediaEnv, visit: &mut impl FnMut(&'a Rule)) {
        fn walk<'a>(rules: &'a [Rule], env: &MediaEnv, visit: &mut impl FnMut(&'a Rule)) {
            for rule in rules {
                match rule {
                    Rule::Media { query, rules } if query.evaluate(env) => walk(rules, env, visit),
                    Rule::Supports { matches: true, rules } => walk(rules, env, visit),
                    Rule::Media { .. } | Rule::Supports { .. } => {}
                    other => visit(other),
                }
            }
        }
        walk(&self.rules, env, visit);
    }

    /// All `@font-feature-values` rules (inside active media blocks too):
    /// (families, values).
    pub fn font_feature_values<'a>(&'a self, env: &MediaEnv, out: &mut Vec<(&'a [String], &'a [(String, String, Vec<u32>)])>) {
        fn walk<'a>(rules: &'a [Rule], env: &MediaEnv, out: &mut Vec<(&'a [String], &'a [(String, String, Vec<u32>)])>) {
            for r in rules {
                match r {
                    Rule::FontFeatureValues { families, values } => out.push((families, values)),
                    Rule::Media { query, rules } if query.evaluate(env) => walk(rules, env, out),
                    Rule::Supports { matches: true, rules } => walk(rules, env, out),
                    _ => {}
                }
            }
        }
        walk(&self.rules, env, out);
    }

    /// All `@color-profile` rules (inside active media blocks too):
    /// (name, descriptors).
    pub fn color_profiles<'a>(&'a self, env: &MediaEnv, out: &mut Vec<(&'a str, &'a [Declaration])>) {
        fn walk<'a>(rules: &'a [Rule], env: &MediaEnv, out: &mut Vec<(&'a str, &'a [Declaration])>) {
            for r in rules {
                match r {
                    Rule::ColorProfile { name, declarations } => out.push((name, declarations)),
                    Rule::Media { query, rules } if query.evaluate(env) => walk(rules, env, out),
                    Rule::Supports { matches: true, rules } => walk(rules, env, out),
                    _ => {}
                }
            }
        }
        walk(&self.rules, env, out);
    }

    /// All `@font-face` rules (inside active media blocks too).
    pub fn font_faces<'a>(&'a self, env: &MediaEnv, out: &mut Vec<&'a [Declaration]>) {
        fn walk<'a>(rules: &'a [Rule], env: &MediaEnv, out: &mut Vec<&'a [Declaration]>) {
            for r in rules {
                match r {
                    Rule::FontFace(d) => out.push(d),
                    Rule::Media { query, rules } if query.evaluate(env) => walk(rules, env, out),
                    Rule::Supports { matches: true, rules } => walk(rules, env, out),
                    _ => {}
                }
            }
        }
        walk(&self.rules, env, out);
    }

    /// Named position fallbacks in active conditional groups, in source order.
    pub fn position_tries<'a>(&'a self, env: &MediaEnv, out: &mut Vec<(&'a str, &'a [Declaration])>) {
        fn collect<'a>(rules: &'a [Rule], env: &MediaEnv, out: &mut Vec<(&'a str, &'a [Declaration])>) {
            for r in rules {
                match r {
                    Rule::PositionTry { name, declarations } => out.push((name,declarations)),
                    Rule::Media { query, rules } if query.evaluate(env) => collect(rules,env,out),
                    Rule::Supports { matches: true, rules } => collect(rules,env,out),
                    _ => {}
                }
            }
        }
        collect(&self.rules, env, out);
    }

    /// `@property` rules in source order (inside active conditional
    /// groups too), as (name, descriptors).
    pub fn properties<'a>(&'a self, env: &MediaEnv, out: &mut Vec<(&'a str, &'a [Declaration])>) {
        fn collect<'a>(rules: &'a [Rule], env: &MediaEnv, out: &mut Vec<(&'a str, &'a [Declaration])>) {
            for r in rules {
                match r {
                    Rule::Property { name, declarations } => out.push((name, declarations)),
                    Rule::Media { query, rules } if query.evaluate(env) => collect(rules, env, out),
                    Rule::Supports { matches: true, rules } => collect(rules, env, out),
                    _ => {}
                }
            }
        }
        collect(&self.rules, env, out);
    }

    /// All `@keyframes` rules as (name, frames).
    pub fn keyframes<'a>(&'a self, out: &mut Vec<(&'a str, &'a [Keyframe])>) {
        fn walk<'a>(rules: &'a [Rule], out: &mut Vec<(&'a str, &'a [Keyframe])>) {
            for r in rules {
                match r {
                    Rule::Keyframes { name, frames } => out.push((name, frames)),
                    Rule::Media { rules, .. } | Rule::Supports { rules, .. } => walk(rules, out),
                    _ => {}
                }
            }
        }
        walk(&self.rules, out);
    }

    pub fn imports(&self) -> Vec<(String, MediaQuery)> {
        self.rules
            .iter()
            .filter_map(|r| match r {
                Rule::Import { href, query } => Some((href.clone(), query.clone())),
                _ => None,
            })
            .collect()
    }
}

// ---------------------------------------------------------------- parser

rabbithole_tls::thread_local! {
    static ANON_LAYERS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Layer names of an `@layer` prelude (`a.b, c`).
fn layer_names(prelude: &[Token]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for t in prelude {
        match t {
            Token::Ident(s) => cur.push_str(s),
            Token::Delim('.') => cur.push('.'),
            Token::Comma => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => {}
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Put the rules of an `@layer name { }` block (and of the layers nested
/// in it) into `name`.
fn assign_layer(rules: &mut [Rule], name: &str) {
    for r in rules {
        match r {
            Rule::Style(s) => {
                s.layer = Some(match &s.layer {
                    Some(inner) => std::sync::Arc::from(format!("{name}.{inner}").as_str()),
                    None => std::sync::Arc::from(name),
                });
            }
            Rule::Function(function) => {
                let function = std::sync::Arc::make_mut(function);
                function.layer = Some(match &function.layer {
                    Some(inner) => std::sync::Arc::from(format!("{name}.{inner}")),
                    None => std::sync::Arc::from(name),
                });
            }
            Rule::Media { rules, .. } | Rule::Supports { rules, .. } => assign_layer(rules, name),
            _ => {}
        }
    }
}

/// Put `rules` under the container query `q` (outside the queries they
/// already have).
fn assign_container(rules: &mut Vec<Rule>, q: &container::ContainerQuery) {
    rules.retain(|rule| !matches!(rule, Rule::Function(_)));
    for r in rules {
        match r {
            Rule::Style(s) => {
                let mut list = vec![q.clone()];
                if let Some(inner) = &s.container {
                    list.extend(inner.iter().cloned());
                }
                s.container = Some(std::sync::Arc::new(list));
            }
            Rule::Media { rules, .. } | Rule::Supports { rules, .. } => assign_container(rules, q),
            _ => {}
        }
    }
}

fn assign_scope(rules: &mut [Rule], scope: &StyleScope) {
    for rule in rules {
        match rule {
            Rule::Style(style) => {
                let mut scopes = vec![scope.clone()];
                if let Some(inner) = &style.scopes {
                    scopes.extend(inner.iter().cloned());
                }
                style.scopes = Some(std::sync::Arc::new(scopes));
            }
            Rule::Media { rules, .. } | Rule::Supports { rules, .. } => assign_scope(rules, scope),
            _ => {}
        }
    }
}

pub fn parse_stylesheet(src: &str) -> Stylesheet {
    // `<style>` text of XHTML documents wrapped in a CDATA section (the
    // XML parser drops the markers; our HTML parser keeps them as text).
    let stripped;
    let src = if src.contains("<![CDATA[") {
        stripped = src.replacen("<![CDATA[", "", 1).replace("]]>", "");
        stripped.as_str()
    } else {
        src
    };
    let toks = Tokenizer::tokenize(src);
    let mut p = Parser { toks: &toks, pos: 0, namespaces: None };
    Stylesheet {
        rules: std::sync::Arc::new(p.parse_rules(true)),
        base_url: None,
        shadow_scopes: Vec::new(),
        source_id: 0,
    }
}

/// Parse the contents of a `style="..."` attribute.
pub fn parse_declaration_list(src: &str) -> Vec<Declaration> {
    let toks = Tokenizer::tokenize(src);
    let mut p = Parser { toks: &toks, pos: 0, namespaces: None };
    p.parse_declarations()
}

/// Parse a media query list such as `screen and (max-width: 600px), print`.
pub fn parse_media_query(src: &str) -> MediaQuery {
    let toks = Tokenizer::tokenize(src);
    parse_media_tokens(&toks)
}

struct Parser<'a> {
    namespaces: selector::Namespaces,
    toks: &'a [Token],
    pos: usize,
}

#[derive(Clone)]
struct StyleContext {
    selectors: std::sync::Arc<Vec<Selector>>,
    scoped: bool,
}

impl<'a> Parser<'a> {
    fn subparser(&self, toks: &'a [Token]) -> Self {
        Self { toks, pos: 0, namespaces: self.namespaces.clone() }
    }

    fn peek(&self) -> Option<&'a Token> {
        self.toks.get(self.pos)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(Token::Whitespace) | Some(Token::Cdo) | Some(Token::Cdc)) {
            self.pos += 1;
        }
    }

    /// Consume tokens up to (not including) `}` at depth 0 or `;`/`{` as
    /// requested. Returns the slice consumed.
    fn consume_until(&mut self, stop_semicolon: bool, stop_brace: bool) -> &'a [Token] {
        self.consume_components(stop_semicolon, stop_brace, true)
    }

    fn consume_components(&mut self, stop_semicolon: bool, stop_brace: bool, nested: bool) -> &'a [Token] {
        let start = self.pos;
        let mut nest = Nesting::default();
        while let Some(t) = self.peek() {
            match t {
                Token::OpenBrace if nest.is_empty() && stop_brace => break,
                Token::CloseBrace if nested && nest.is_empty() => break,
                Token::Semicolon if nest.is_empty() && stop_semicolon => break,
                t => nest.feed(t),
            }
            self.pos += 1;
        }
        &self.toks[start..self.pos]
    }

    /// Consume a `{ ... }` block and return the tokens inside.
    fn consume_block(&mut self) -> &'a [Token] {
        debug_assert_eq!(self.peek(), Some(&Token::OpenBrace));
        self.pos += 1;
        let start = self.pos;
        let mut nest = Nesting::default();
        while let Some(t) = self.peek() {
            if *t == Token::CloseBrace && nest.is_empty() {
                break;
            }
            nest.feed(t);
            self.pos += 1;
        }
        let inner = &self.toks[start..self.pos];
        if self.peek() == Some(&Token::CloseBrace) {
            self.pos += 1;
        }
        inner
    }

    fn parse_rules(&mut self, top_level: bool) -> Vec<Rule> {
        self.parse_rule_context(top_level, None, 0)
    }

    fn parse_rule_context(&mut self, top_level: bool, parent: Option<StyleContext>, depth: usize) -> Vec<Rule> {
        if depth > 64 { return Vec::new(); }
        let mut rules = Vec::new();
        let mut allow_namespace = top_level;
        // `@import` must precede every other rule but `@charset` and
        // `@layer` statements.
        let mut allow_import = top_level;
        loop {
            self.skip_ws();
            match self.peek() {
                None => break,
                Some(Token::CloseBrace) if !top_level => break,
                Some(Token::AtKeyword(name)) => {
                    let name = name.to_ascii_lowercase();
                    self.pos += 1;
                    allow_namespace &= matches!(name.as_str(), "charset" | "import" | "namespace");
                    let prelude = self.consume_until(true, true);
                    match self.peek() {
                        Some(Token::OpenBrace) => {
                            allow_import = false;
                            let inner = self.consume_block();
                            match name.as_str() {
                                "media" => {
                                    let query = parse_media_tokens(prelude);
                                    let mut sub = self.subparser(inner);
                                    rules.push(Rule::Media {
                                        query,
                                        rules: if let Some(p) = &parent { sub.parse_style_body(p.clone(), depth + 1) } else { sub.parse_rule_context(false, None, depth + 1) },
                                    });
                                }
                                "supports" => {
                                    let mut sub = self.subparser(inner);
                                    rules.push(Rule::Supports {
                                        matches: supports::evaluate(prelude),
                                        rules: if let Some(p) = &parent { sub.parse_style_body(p.clone(), depth + 1) } else { sub.parse_rule_context(false, None, depth + 1) },
                                    });
                                }
                                "layer" => {
                                    let mut sub = self.subparser(inner);
                                    let mut inner_rules = if let Some(p) = &parent { sub.parse_style_body(p.clone(), depth + 1) } else { sub.parse_rule_context(false, None, depth + 1) };
                                    let name = layer_names(prelude).into_iter().next().unwrap_or_else(|| {
                                        // An anonymous layer is unique.
                                        let n = ANON_LAYERS.with(|c| {
                                            c.set(c.get() + 1);
                                            c.get()
                                        });
                                        format!("#anon{n}")
                                    });
                                    // Register the layer even when it is empty.
                                    rules.push(Rule::Style(StyleRule { selectors: Vec::new(), declarations: Vec::new(), layer: Some(std::sync::Arc::from(name.as_str())), container: None, scopes: None, flags: 0 }));
                                    assign_layer(&mut inner_rules, &name);
                                    rules.extend(inner_rules);
                                }
                                "container" => {
                                    // An invalid prelude drops the rule.
                                    if let Some(q) = container::parse(prelude) {
                                        let mut sub = self.subparser(inner);
                                        let mut inner_rules = if let Some(p) = &parent { sub.parse_style_body(p.clone(), depth + 1) } else { sub.parse_rule_context(false, None, depth + 1) };
                                        assign_container(&mut inner_rules, &q);
                                        rules.extend(inner_rules);
                                    }
                                }
                                "scope" => {
                                    if let Some(scope) = self.scope_bounds(prelude, parent.as_ref()) {
                                        // Bare declarations match the scope root with zero specificity.
                                        let tokens = Tokenizer::tokenize(":where(:scope)");
                                        let root = selector::SelectorParser::new(&tokens).parse_list().expect("scope root selector");
                                        let context = StyleContext { selectors: std::sync::Arc::new(root), scoped: true };
                                        let mut inner_rules = self.subparser(inner).parse_style_body(context, depth + 1);
                                        assign_scope(&mut inner_rules, &scope);
                                        rules.extend(inner_rules);
                                    }
                                }
                                "position-try" if parent.is_none() => {
                                    if let Some(name) = position_try::name(prelude) {
                                        let mut declarations = self.subparser(inner).parse_declarations();
                                        declarations.retain(|d| !d.important && position_try::DESCRIPTORS.contains(&d.name.as_str()));
                                        rules.push(Rule::PositionTry { name: name.to_string(), declarations });
                                    }
                                }
                                "property" if parent.is_none() => {
                                    let names: Vec<&Token> = prelude.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                                    if let [Token::Ident(name)] = names.as_slice() {
                                        if name.starts_with("--") && name.len() > 2 {
                                            let declarations = self.subparser(inner).parse_declarations();
                                            rules.push(Rule::Property { name: name.clone(), declarations });
                                        }
                                    }
                                }
                                "function" if parent.is_none() => {
                                    if let Some(signature) = function::Signature::parse(prelude) {
                                        let body = self.subparser(inner).parse_function_body(0);
                                        rules.push(Rule::Function(std::sync::Arc::new(FunctionRule { signature, layer: None, body })));
                                    }
                                }
                                "color-profile" if parent.is_none() => {
                                    let names: Vec<&Token> = prelude.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                                    if let [Token::Ident(name)] = names.as_slice() {
                                        if name.starts_with("--") {
                                            let declarations = self.subparser(inner).parse_declarations();
                                            rules.push(Rule::ColorProfile { name: name.clone(), declarations });
                                        }
                                    }
                                }
                                "font-face" if parent.is_none() => {
                                    let mut dp = self.subparser(inner);
                                    rules.push(Rule::FontFace(dp.parse_declarations()));
                                }
                                "font-feature-values" if parent.is_none() => {
                                    if let Some(rule) = parse_font_feature_values(&prelude[..], &inner[..]) {
                                        rules.push(rule);
                                    }
                                }
                                "keyframes" | "-webkit-keyframes" if parent.is_none() => {
                                    let kname = prelude
                                        .iter()
                                        .find_map(|t| match t {
                                            Token::Ident(s) | Token::String(s) => Some(s.clone()),
                                            _ => None,
                                        })
                                        .unwrap_or_default();
                                    let mut kp = self.subparser(inner);
                                    rules.push(Rule::Keyframes {
                                        name: kname,
                                        frames: kp.parse_keyframes(),
                                    });
                                }
                                _ => {} // page, counter-style, property, ...
                            }
                        }
                        _ => {
                            if allow_namespace && name == "namespace" {
                                if let Some((prefix, uri)) = parse_namespace(prelude) {
                                    allow_import = false;
                                    let names = self.namespaces.get_or_insert_with(Default::default);
                                    std::sync::Arc::make_mut(names).insert(prefix.to_owned(), std::sync::Arc::from(uri));
                                }
                            }
                            // Statement at-rule
                            if self.peek() == Some(&Token::Semicolon) {
                                self.pos += 1;
                            }
                            if name == "import" && parent.is_none() && allow_import {
                                if let Some(imp) = parse_import(prelude) {
                                    rules.push(imp);
                                }
                            }
                            if name == "layer" && parent.is_none() {
                                // `@layer a, b;` fixes the order of layers.
                                for n in layer_names(prelude) {
                                    rules.push(Rule::Style(StyleRule { selectors: Vec::new(), declarations: Vec::new(), layer: Some(std::sync::Arc::from(n.as_str())), container: None, scopes: None, flags: 0 }));
                                }
                            }
                        }
                    }
                }
                Some(_) => {
                    allow_namespace = false;
                    // CSS Syntax §5.5.3: at the top level, an unmatched
                    // closing brace is part of the bad selector. Consume
                    // its block and continue with the following rules.
                    let prelude = self.consume_components(false, true, !top_level);
                    if self.peek() != Some(&Token::OpenBrace) {
                        // No block before the end of the rule list.
                        break;
                    }
                    let inner = self.consume_block();
                    let mut sp = match &parent {
                        Some(p) if p.scoped => selector::SelectorParser::scoped(prelude, p.selectors.clone()),
                        Some(p) => selector::SelectorParser::nested(prelude, p.selectors.clone()),
                        None => selector::SelectorParser::new(prelude),
                    };
                    sp.namespaces = self.namespaces.clone();
                    if let Some(selectors) = sp.parse_list() {
                        allow_import &= sp.unknown_pseudo;
                        let mut dp = self.subparser(inner);
                        let context = StyleContext { selectors: std::sync::Arc::new(selectors), scoped: false };
                        rules.extend(dp.parse_style_body(context, depth + 1));
                    }
                }
            }
        }
        rules
    }

    fn scope_bounds(&self, tokens: &[Token], parent: Option<&StyleContext>) -> Option<StyleScope> {
        let parse = |tokens, parent: Option<&StyleContext>| {
            let mut parser = match parent {
                Some(p) if p.scoped => selector::SelectorParser::scoped(tokens, p.selectors.clone()),
                Some(p) => selector::SelectorParser::nested(tokens, p.selectors.clone()),
                None => selector::SelectorParser::new(tokens),
            };
            parser.namespaces = self.namespaces.clone();
            let selectors = parser.parse_list()?;
            (!parser.unknown_pseudo && selectors.iter().all(|s| s.pseudo_element.is_none())).then(|| std::sync::Arc::new(selectors))
        };
        let (start, remaining) = match function::trim(tokens) {
            [Token::OpenParen, tail @ ..] => {
                let (start, remaining) = function::function_contents(tail)?;
                (Some(parse(start, parent)?), function::trim(remaining))
            }
            remaining => (parent.map(|p| p.selectors.clone()), remaining),
        };
        let end = match remaining {
            [] => None,
            [Token::Ident(word), tail @ ..] if word.eq_ignore_ascii_case("to") => {
                let [Token::OpenParen, tail @ ..] = function::trim(tail) else { return None };
                let (end, rest) = function::function_contents(tail)?;
                if !function::trim(rest).is_empty() { return None; }
                Some(parse(end, None)?)
            }
            _ => return None,
        };
        Some(StyleScope { start, end })
    }

    /// Preserve declaration runs around nested rules in source order. Parent
    /// selector lists are shared by the nesting AST rather than expanded.
    fn parse_style_body(&mut self, parent: StyleContext, depth: usize) -> Vec<Rule> {
        if depth > 64 { return Vec::new(); }
        let mut budget = 4096;
        if !parent.selectors.iter().all(|s| s.fits_nesting_budget(&mut budget)) { return Vec::new(); }
        let mut rules = Vec::new();
        let mut declarations = Vec::new();
        loop {
            self.skip_ws();
            if self.peek().is_none() { break; }
            if self.peek() == Some(&Token::Semicolon) { self.pos += 1; continue; }
            let start = self.pos;
            let at_rule = matches!(self.peek(), Some(Token::AtKeyword(_)));
            let custom = matches!(self.peek(), Some(Token::Ident(n)) if n.starts_with("--"))
                && self.toks[self.pos + 1..].iter().find(|t| **t != Token::Whitespace) == Some(&Token::Colon);
            self.consume_until(true, !custom);
            let block = self.peek() == Some(&Token::OpenBrace);
            if block { self.consume_block(); }
            if self.peek() == Some(&Token::Semicolon) { self.pos += 1; }
            let end = self.pos;
            if end == start { self.pos += 1; continue; }
            let mut sub = self.subparser(&self.toks[start..end]);
            if at_rule || block {
                if !declarations.is_empty() {
                    let declarations = std::mem::take(&mut declarations);
                    let flags = rule_flags(&declarations);
                    rules.push(Rule::Style(StyleRule { selectors: parent.selectors.as_ref().clone(), declarations, layer: None, container: None, scopes: None, flags }));
                }
                rules.extend(sub.parse_rule_context(false, Some(parent.clone()), depth + 1));
            } else {
                declarations.extend(sub.parse_declarations());
            }
        }
        if !declarations.is_empty() {
            let flags = rule_flags(&declarations);
            rules.push(Rule::Style(StyleRule { selectors: parent.selectors.as_ref().clone(), declarations, layer: None, container: None, scopes: None, flags }));
        }
        rules
    }

    /// Parse the body of `@keyframes`: `selector-list { declarations }` blocks.
    fn parse_keyframes(&mut self) -> Vec<Keyframe> {
        let mut frames = Vec::new();
        loop {
            self.skip_ws();
            if self.peek().is_none() {
                break;
            }
            let prelude = self.consume_until(false, true);
            if self.peek() != Some(&Token::OpenBrace) {
                break;
            }
            let inner = self.consume_block();
            let Some(selectors) = keyframe_selectors(prelude) else { continue };
            // Time-based animations sample ordinary offsets. Named ranges
            // participate when the corresponding scroll timeline is resolved.
            let offsets: Vec<_> = selectors.into_iter().filter(|s| s.range.is_none())
                .map(|s| s.percentage / 100.0).collect();
            let mut dp = self.subparser(inner);
            let declarations = dp.parse_declarations();
            if !offsets.is_empty() {
                frames.push(Keyframe { offsets, declarations });
            }
        }
        frames
    }

    fn parse_declarations(&mut self) -> Vec<Declaration> {
        let mut decls = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                None => break,
                Some(Token::Semicolon) => {
                    self.pos += 1;
                    continue;
                }
                Some(Token::Ident(name)) => {
                    // Custom property names are case-sensitive
                    // (`--xhUGwc` and `--xhugwc` are different).
                    let name = if name.starts_with("--") { name.clone() } else { name.to_ascii_lowercase() };
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() != Some(&Token::Colon) {
                        self.consume_until(true, false);
                        continue;
                    }
                    self.pos += 1;
                    let value = self.consume_until(true, false);
                    if self.peek() == Some(&Token::Semicolon) {
                        self.pos += 1;
                    }
                    let mut value: Vec<Token> = value.to_vec();
                    // trim whitespace
                    while value.first() == Some(&Token::Whitespace) {
                        value.remove(0);
                    }
                    while value.last() == Some(&Token::Whitespace) {
                        value.pop();
                    }
                    // `!important` (CSS Syntax 3 §5.4.6: the last two
                    // non-whitespace tokens are `!` and `important`).
                    let mut important = false;
                    if let Some(Token::Ident(i)) = value.last() {
                        if i.eq_ignore_ascii_case("important") {
                            let mut k = value.len() - 1;
                            while k > 0 && value[k - 1] == Token::Whitespace {
                                k -= 1;
                            }
                            if k > 0 && value[k - 1] == Token::Delim('!') {
                                important = true;
                                value.truncate(k - 1);
                                while value.last() == Some(&Token::Whitespace) {
                                    value.pop();
                                }
                            }
                        }
                    }
                    if value.is_empty() || !function::valid_calls(&value) {
                        continue;
                    }
                    decls.push(Declaration {
                        name,
                        value,
                        important,
                    });
                }
                Some(_) => {
                    // Skip malformed declaration (or nested rule) up to ';' or a block
                    self.consume_until(true, true);
                    if self.peek() == Some(&Token::OpenBrace) {
                        self.consume_block();
                    } else if self.peek() == Some(&Token::Semicolon) {
                        self.pos += 1;
                    }
                }
            }
        }
        decls
    }

    fn parse_function_body(&mut self, depth: usize) -> Vec<FunctionStatement> {
        if depth >= 64 {
            return Vec::new();
        }
        let mut body = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                None | Some(Token::CloseBrace) => break,
                Some(Token::AtKeyword(name)) => {
                    self.pos += 1;
                    let prelude = self.consume_until(true, true);
                    if self.peek() == Some(&Token::OpenBrace) {
                        let block = self.consume_block();
                        let mut child = self.subparser(block);
                        let statement = match name.to_ascii_lowercase().as_str() {
                            "media" => Some(FunctionStatement::Media(parse_media_tokens(prelude), child.parse_function_body(depth + 1))),
                            "supports" if supports::evaluate(prelude) => Some(FunctionStatement::Supports(child.parse_function_body(depth + 1))),
                            "container" => container::parse(prelude).map(|query| FunctionStatement::Container(query, child.parse_function_body(depth + 1))),
                            _ => None,
                        };
                        body.extend(statement);
                    }
                }
                Some(_) => {
                    let declaration = self.consume_until(true, false);
                    body.extend(self.subparser(declaration).parse_declarations().into_iter().filter(|d| {
                        !d.important && (d.name == "result" || d.name.starts_with("--"))
                    }).map(FunctionStatement::Descriptor));
                }
            }
            if self.peek() == Some(&Token::Semicolon) {
                self.pos += 1;
            }
        }
        body
    }
}

pub fn parse_namespace(prelude: &[Token]) -> Option<(&str, &str)> {
    let mut tokens = prelude.iter().filter(|t| **t != Token::Whitespace).peekable();
    let prefix = match tokens.peek().copied() {
        Some(Token::Ident(name)) => { tokens.next(); name.as_str() }
        _ => "",
    };
    let uri = match tokens.next()? {
        Token::String(uri) | Token::Url(uri) => uri,
        Token::Function(f) if f.eq_ignore_ascii_case("url") => {
            let Token::String(uri) = tokens.next()? else { return None };
            if tokens.next() != Some(&Token::CloseParen) { return None; }
            uri
        }
        _ => return None,
    };
    tokens.next().is_none().then_some((prefix, uri))
}

/// The open blocks (`(`, `[`, `{`) around the current token: a closing
/// token only ends the block it matches; stray ones are ordinary tokens
/// (CSS Syntax 3 §5.4.8).
#[derive(Default)]
struct Nesting {
    stack: [u8; 32],
    len: usize,
    /// Blocks opened beyond the stack's capacity.
    deep: usize,
}

impl Nesting {
    fn is_empty(&self) -> bool {
        self.len == 0 && self.deep == 0
    }

    fn feed(&mut self, t: &Token) {
        let (open, close) = match t {
            Token::OpenParen | Token::Function(_) => (Some(b'('), None),
            Token::OpenBracket => (Some(b'['), None),
            Token::OpenBrace => (Some(b'{'), None),
            Token::CloseParen => (None, Some(b'(')),
            Token::CloseBracket => (None, Some(b'[')),
            Token::CloseBrace => (None, Some(b'{')),
            _ => return,
        };
        if let Some(o) = open {
            if self.len < self.stack.len() {
                self.stack[self.len] = o;
                self.len += 1;
            } else {
                self.deep += 1;
            }
        } else if let Some(c) = close {
            if self.deep > 0 {
                self.deep -= 1;
            } else if self.len > 0 && self.stack[self.len - 1] == c {
                self.len -= 1;
            }
        }
    }
}

fn parse_import(prelude: &[Token]) -> Option<Rule> {
    let mut it = prelude.iter().filter(|t| **t != Token::Whitespace);
    let href = match it.next()? {
        Token::String(s) => s.clone(),
        Token::Url(u) => u.clone(),
        Token::Function(f) if f.eq_ignore_ascii_case("url") => match it.next()? {
            Token::String(s) => {
                // skip ')'
                it.next();
                s.clone()
            }
            _ => return None,
        },
        _ => return None,
    };
    let rest: Vec<Token> = it.cloned().collect();
    // Skip `layer(...)`/`supports(...)` prefixes.
    let mut i = 0;
    while i < rest.len() {
        match &rest[i] {
            Token::Function(f) if f.eq_ignore_ascii_case("layer") || f.eq_ignore_ascii_case("supports") => {
                let mut depth = 1;
                i += 1;
                while i < rest.len() && depth > 0 {
                    match rest[i] {
                        Token::Function(_) | Token::OpenParen => depth += 1,
                        Token::CloseParen => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
            }
            Token::Ident(f) if f.eq_ignore_ascii_case("layer") => i += 1,
            _ => break,
        }
    }
    let query = parse_media_tokens(&rest[i..]);
    Some(Rule::Import { href, query })
}


pub fn parse_media_tokens(toks: &[Token]) -> MediaQuery {
    parse_media_tokens_at_depth(toks, 0)
}

fn parse_media_tokens_at_depth(toks: &[Token], nesting: usize) -> MediaQuery {
    if nesting >= 64 {
        return MediaQuery { alternatives: vec![MediaAlternative { features: vec![MediaFeature::Unknown], ..Default::default() }] };
    }
    let toks: Vec<&Token> = toks.iter().filter(|t| **t != Token::Whitespace).collect();
    if toks.is_empty() {
        return MediaQuery::always();
    }
    let mut alternatives = Vec::new();
    // (Commas inside parentheses, as in `max(a, b)`, do not separate
    // queries.)
    let mut depth = 0i32;
    let parts = toks.split(|t| {
        match t {
            Token::OpenParen | Token::Function(_) => depth += 1,
            Token::CloseParen => depth -= 1,
            _ => {}
        }
        **t == Token::Comma && depth <= 0
    });
    for part in parts {
        let mut alt = MediaAlternative::default();
        let mut i = 0;
        let mut valid = true;
        while i < part.len() {
            match part[i] {
                Token::Ident(w) => {
                    let w = w.to_ascii_lowercase();
                    match w.as_str() {
                        "not" => alt.negated = !alt.negated,
                        "only" | "and" => {}
                        "or" => {
                            valid = false;
                        }
                        _ => alt.media_type = Some(w),
                    }
                    i += 1;
                }
                Token::OpenParen => {
                    // ( name [: value] )
                    let mut j = i + 1;
                    let mut depth = 1;
                    while j < part.len() && depth > 0 {
                        match part[j] {
                            Token::OpenParen | Token::Function(_) => depth += 1,
                            Token::CloseParen => depth -= 1,
                            _ => {}
                        }
                        j += 1;
                    }
                    let inner = &part[i + 1..j.saturating_sub(1).max(i + 1)];
                    let is_condition = matches!(inner.first(), Some(Token::OpenParen))
                        || matches!(inner.first(), Some(Token::Ident(word)) if word.eq_ignore_ascii_case("not"));
                    let feature = if is_condition {
                        let nested: Vec<_> = inner.iter().map(|t| (**t).clone()).collect();
                        MediaFeature::Condition(Box::new(parse_media_tokens_at_depth(&nested, nesting + 1)))
                    } else {
                        parse_media_feature(inner)
                    };
                    alt.features.push(feature);
                    i = j;
                }
                _ => {
                    valid = false;
                    i += 1;
                }
            }
        }
        if !valid {
            alt.features.push(MediaFeature::Unknown);
        }
        alternatives.push(alt);
    }
    MediaQuery { alternatives }
}

/// Math functions (`calc()`, `min()`, `max()`, `clamp()`) in a media
/// feature folded into the length or number they compute; `None` when
/// there is none.
fn fold_media_math(inner: &[&Token]) -> Option<Vec<Token>> {
    let is_math = |t: &Token| matches!(t, Token::Function(f) if ["calc", "min", "max", "clamp"].iter().any(|m| f.eq_ignore_ascii_case(m)));
    if !inner.iter().any(|t| is_math(t)) {
        return None;
    }
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        if is_math(inner[i]) {
            let mut depth = 0;
            let mut j = i;
            while j < inner.len() {
                match inner[j] {
                    Token::Function(_) | Token::OpenParen => depth += 1,
                    Token::CloseParen => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            let toks: Vec<Token> = inner[i..=j.min(inner.len() - 1)].iter().map(|t| (*t).clone()).collect();
            let mut pos = 0;
            out.push(match media_math_unit(&toks, &mut pos) {
                Some((v, true)) if pos == toks.len() => Token::Dimension(v, "px".into()),
                Some((v, false)) if pos == toks.len() => Token::Number(v),
                _ => Token::Ident("invalid".into()),
            });
            i = j + 1;
        } else {
            out.push(inner[i].clone());
            i += 1;
        }
    }
    Some(out)
}

/// One operand of a media math expression: (value in px or number, is a
/// length).
fn media_math_unit(t: &[Token], pos: &mut usize) -> Option<(f32, bool)> {
    match t.get(*pos)? {
        Token::Number(v) => {
            *pos += 1;
            Some((*v, false))
        }
        Token::Dimension(v, u) => {
            *pos += 1;
            Some((to_px(*v, &u.to_ascii_lowercase()), true))
        }
        Token::OpenParen => {
            *pos += 1;
            let r = media_math_sum(t, pos)?;
            (t.get(*pos) == Some(&Token::CloseParen)).then(|| *pos += 1)?;
            Some(r)
        }
        Token::Function(f) => {
            let f = f.to_ascii_lowercase();
            *pos += 1;
            let mut args = vec![media_math_sum(t, pos)?];
            while t.get(*pos) == Some(&Token::Comma) {
                *pos += 1;
                args.push(media_math_sum(t, pos)?);
            }
            (t.get(*pos) == Some(&Token::CloseParen)).then(|| *pos += 1)?;
            if args.iter().any(|a| a.1 != args[0].1) {
                return None;
            }
            let len = args[0].1;
            let v = match (f.as_str(), args.as_slice()) {
                ("calc", [a]) => a.0,
                ("min", _) => args.iter().map(|a| a.0).fold(f32::INFINITY, f32::min),
                ("max", _) => args.iter().map(|a| a.0).fold(f32::NEG_INFINITY, f32::max),
                ("clamp", [lo, v, hi]) => v.0.min(hi.0).max(lo.0),
                _ => return None,
            };
            Some((v, len))
        }
        _ => None,
    }
}

fn media_math_sum(t: &[Token], pos: &mut usize) -> Option<(f32, bool)> {
    let mut acc = media_math_product(t, pos)?;
    while let Some(Token::Delim(op @ ('+' | '-'))) = t.get(*pos) {
        *pos += 1;
        let r = media_math_product(t, pos)?;
        if r.1 != acc.1 {
            return None;
        }
        acc.0 = if *op == '+' { acc.0 + r.0 } else { acc.0 - r.0 };
    }
    Some(acc)
}

fn media_math_product(t: &[Token], pos: &mut usize) -> Option<(f32, bool)> {
    let mut acc = media_math_unit(t, pos)?;
    while let Some(Token::Delim(op @ ('*' | '/'))) = t.get(*pos) {
        *pos += 1;
        let r = media_math_unit(t, pos)?;
        acc = match op {
            '*' if !(acc.1 && r.1) => (acc.0 * r.0, acc.1 || r.1),
            '/' if !r.1 && r.0 != 0.0 => (acc.0 / r.0, acc.1),
            _ => return None,
        };
    }
    Some(acc)
}

fn parse_media_feature(inner: &[&Token]) -> MediaFeature {
    if let Some(folded) = fold_media_math(inner) {
        let refs: Vec<&Token> = folded.iter().collect();
        return parse_media_feature_folded(&refs);
    }
    parse_media_feature_folded(inner)
}

fn parse_media_feature_folded(inner: &[&Token]) -> MediaFeature {
    // Forms: (name), (name: value), (value <= name <= value), (name >= value)
    let name = match inner.first() {
        Some(Token::Ident(n)) => n.to_ascii_lowercase(),
        Some(Token::Number(_)) | Some(Token::Dimension(..)) => {
            // range syntax e.g. (400px <= width <= 700px)
            return parse_range_feature(inner);
        }
        _ => return MediaFeature::Unknown,
    };
    if inner.len() == 1 {
        return MediaFeature::Other(name, String::new());
    }
    match inner.get(1) {
        Some(Token::Colon) => {
            let value = &inner[2..];
            match (name.as_str(), value.first()) {
                ("width", Some(Token::Dimension(v, u))) => MediaFeature::Width(to_px(*v, u)),
                ("height", Some(Token::Dimension(v, u))) => MediaFeature::Height(to_px(*v, u)),
                ("width", Some(Token::Number(v))) if *v == 0.0 => MediaFeature::Width(0.0),
                ("height", Some(Token::Number(v))) if *v == 0.0 => MediaFeature::Height(0.0),
                ("min-width", Some(Token::Dimension(v, u))) => MediaFeature::MinWidth(to_px(*v, u)),
                ("max-width", Some(Token::Dimension(v, u))) => MediaFeature::MaxWidth(to_px(*v, u)),
                ("min-height", Some(Token::Dimension(v, u))) => MediaFeature::MinHeight(to_px(*v, u)),
                ("max-height", Some(Token::Dimension(v, u))) => MediaFeature::MaxHeight(to_px(*v, u)),
                ("min-width", Some(Token::Number(v))) if *v == 0.0 => MediaFeature::MinWidth(0.0),
                ("max-width", Some(Token::Number(v))) if *v == 0.0 => MediaFeature::MaxWidth(0.0),
                ("min-height", Some(Token::Number(v))) if *v == 0.0 => MediaFeature::MinHeight(0.0),
                ("max-height", Some(Token::Number(v))) if *v == 0.0 => MediaFeature::MaxHeight(0.0),
                (_, Some(Token::Ident(v))) => MediaFeature::Other(name, v.to_ascii_lowercase()),
                (_, Some(Token::Number(v))) => MediaFeature::Other(name, format!("{v}")),
                (_, Some(Token::Dimension(v, u))) => MediaFeature::Other(name, format!("{v}{u}")),
                _ => MediaFeature::Unknown,
            }
        }
        Some(Token::Delim(c @ ('<' | '>'))) => {
            // (width >= 600px) / (width < 600px)
            let mut k = 2;
            let mut inclusive = false;
            if let Some(Token::Delim('=')) = inner.get(k) {
                inclusive = true;
                k += 1;
            }
            let px = match inner.get(k) {
                Some(Token::Dimension(v, u)) => to_px(*v, u),
                Some(Token::Number(v)) if *v == 0.0 => 0.0,
                _ => return MediaFeature::Unknown,
            };
            let px = px + if inclusive { 0.0 } else if *c == '>' { 0.01 } else { -0.01 };
            match (name.as_str(), c) {
                ("width", '>') => MediaFeature::MinWidth(px),
                ("width", '<') => MediaFeature::MaxWidth(px),
                ("height", '>') => MediaFeature::MinHeight(px),
                ("height", '<') => MediaFeature::MaxHeight(px),
                _ => MediaFeature::Unknown,
            }
        }
        Some(Token::Delim('=')) if inner.len() == 3 => exact_media_dimension(&name, inner[2]),
        _ => MediaFeature::Unknown,
    }
}

fn exact_media_dimension(name: &str, value: &Token) -> MediaFeature {
    let px = match value {
        Token::Dimension(value, unit) => to_px(*value, &unit.to_ascii_lowercase()),
        Token::Number(value) if *value == 0.0 => 0.0,
        _ => return MediaFeature::Unknown,
    };
    match name {
        "width" => MediaFeature::Width(px),
        "height" => MediaFeature::Height(px),
        _ => MediaFeature::Unknown,
    }
}

fn parse_range_feature(inner: &[&Token]) -> MediaFeature {
    if let [value, Token::Delim('='), Token::Ident(name)] = inner {
        return exact_media_dimension(&name.to_ascii_lowercase(), value);
    }
    // (400px <= width <= 700px) -> we only keep the first bound; good enough.
    let (v, u) = match inner.first() {
        Some(Token::Dimension(v, u)) => (*v, u.as_str()),
        _ => return MediaFeature::Unknown,
    };
    let op = match inner.get(1) {
        Some(Token::Delim(c)) => *c,
        _ => return MediaFeature::Unknown,
    };
    let name = inner.iter().find_map(|t| match t {
        Token::Ident(n) => Some(n.to_ascii_lowercase()),
        _ => None,
    });
    let px = to_px(v, u);
    match (name.as_deref(), op) {
        (Some("width"), '<') => MediaFeature::MinWidth(px),
        (Some("width"), '>') => MediaFeature::MaxWidth(px),
        (Some("height"), '<') => MediaFeature::MinHeight(px),
        (Some("height"), '>') => MediaFeature::MaxHeight(px),
        _ => MediaFeature::Unknown,
    }
}

fn to_px(v: f32, unit: &str) -> f32 {
    match unit {
        "px" => v,
        "em" | "rem" => v * 16.0,
        "pt" => v * 4.0 / 3.0,
        "cm" => v * 37.8,
        "mm" => v * 3.78,
        "in" => v * 96.0,
        _ => v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_end_only_at_matching_tokens() {
        let sheet = parse_stylesheet("p { color: red ] ) [ ; } p { x: y } ] ; background: green } q { color: blue }");
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let mut rules = Vec::new();
        sheet.active_rules(&env, &mut rules);
        assert_eq!(rules.len(), 2);
        let names: Vec<&str> = rules[0].declarations.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["color", "background"]);
    }

    #[test]
    fn hover_and_pointer_boolean_forms_match_their_values() {
        let env = MediaEnv { width: 800., height: 600., screen: true, scripting: true };
        let q = |s: &str| parse_media_tokens(&Tokenizer::tokenize(s)).evaluate(&env);
        for name in ["hover", "any-hover"] {
            assert_eq!(q(&format!("({name})")), q(&format!("({name}: hover)")), "{name}");
            assert_eq!(q(&format!("({name})")), !q(&format!("({name}: none)")), "{name}");
        }
        for name in ["pointer", "any-pointer"] {
            assert!(q(&format!("({name})")), "{name}");
            assert!(q(&format!("({name}: coarse)")) || q(&format!("({name}: fine)")), "{name}");
            assert!(!q(&format!("({name}: none)")), "{name}");
        }
    }

    #[test]
    fn media_features_fold_math_functions() {
        let env = MediaEnv { width: 800., height: 600., screen: true, scripting: true };
        let q = |s: &str| parse_media_tokens(&Tokenizer::tokenize(s)).evaluate(&env);
        assert!(q("(min-width: calc(100px))"));
        assert!(q("(min-width: calc(50px * 2 + 1em))"));
        assert!(!q("(min-width: max(100px, 900px))"));
        assert!(q("(max-width: clamp(100px, 1000px, 850px))"));
        assert!(!q("(min-width: calc(100px + 2))"));
    }

    #[test]
    fn import_after_other_rules_is_ignored() {
        assert_eq!(parse_stylesheet("@charset \"utf-8\"; @layer a; @import 'a.css'; @import 'b.css';").imports().len(), 2);
        assert!(parse_stylesheet("div { color: green } @import 'red.css';").imports().is_empty());
        assert!(parse_stylesheet("@media all {} @import 'red.css';").imports().is_empty());
        // An invalid rule is dropped and does not count.
        assert_eq!(parse_stylesheet("p::before.x { color: red } :unknownpseudo {} @import 'a.css';").imports().len(), 1);
    }

    #[test]
    fn nesting_parent_lists_order_and_conditions() {
        let sheet = parse_stylesheet(".parent, #absent { color:red; > span { color:blue } color:green; @media (min-width:1px) { @supports(display:grid) { &.parent { color:black } } } }");
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let mut rules = Vec::new();
        sheet.active_rules(&env, &mut rules);
        assert_eq!(rules.len(), 4);
        assert_eq!(rules[0].declarations[0].value, vec![Token::Ident("red".into())]);
        assert_eq!(rules[2].declarations[0].value, vec![Token::Ident("green".into())]);
        assert_eq!(rules[1].selectors[0].specificity(), Specificity(1, 0, 1));
        assert_eq!(rules[3].selectors[0].specificity(), Specificity(1, 1, 0));
        let doc = rabbithole_html::parse("<div class=parent><span></span></div><span></span>");
        assert!(matches(&rules[1].selectors[0], &doc, doc.find_element("span").unwrap()));
        assert!(matches(&rules[3].selectors[0], &doc, doc.find_element("div").unwrap()));
    }

    #[test]
    fn media_dimensions_accept_boolean_ranges_and_unitless_zero() {
        let env = MediaEnv { width: 100., height: 0., screen: true, scripting: true };
        let matches = |s| parse_media_query(s).evaluate(&env);
        assert!(matches("(width)"));
        assert!(!matches("(height)"));
        assert!(matches("(width >= 0)"));
        assert!(matches("(max-height: 0)"));
        assert!(!matches("(width >= 1)"));
        assert!(matches("(width = 100px)"));
        assert!(matches("(100px = width)"));
        assert!(matches("(height = 0)"));
        assert!(!matches("(width = 100.01px)"));
        assert!(!matches("(width = 100)"));
    }

    #[test]
    fn a_bad_top_level_selector_does_not_hide_the_rest_of_the_sheet() {
        for prefix in [")]}'\n{}", ".invalid } #not-a-rule { color: green }", "} #not-a-rule { color: green }"] {
            let sheet = parse_stylesheet(&format!("{prefix} #target {{ color: red }}"));
            let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
            let mut rules = Vec::new();
            sheet.active_rules(&env, &mut rules);
            assert_eq!(rules.len(), 1, "{prefix}");
            assert_eq!(rules[0].declarations[0].value, [Token::Ident("red".into())]);
        }
    }

    #[test]
    fn nesting_explicit_ampersand_inside_functions_suppresses_implicit_parent() {
        let sheet = parse_stylesheet(".outer { :is(.target, &.absent) {color:green} :where(&) > span {color:blue} } ");
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let mut rules = Vec::new(); sheet.active_rules(&env, &mut rules);
        let doc = rabbithole_html::parse("<div class=target></div><section class=outer><span></span></section>");
        assert_eq!(rules.len(), 2);
        assert!(matches(&rules[0].selectors[0], &doc, doc.find_element("div").unwrap()));
        assert!(matches(&rules[1].selectors[0], &doc, doc.find_element("span").unwrap()));
        assert_eq!(rules[1].selectors[0].specificity(), Specificity(0, 0, 1));
    }

    #[test]
    fn nesting_custom_braces_invalid_rules_and_pseudo_elements() {
        let sheet = parse_stylesheet("div::before {content:'x'; & {color:red} color:green} .x {--a:{x:y}; &foo {color:red} & {color:blue} }");
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let mut rules = Vec::new(); sheet.active_rules(&env, &mut rules);
        assert_eq!(rules.len(), 5);
        assert_eq!(rules[0].selectors[0].pseudo_element, Some(PseudoElement::Before));
        assert_eq!(rules[2].selectors[0].pseudo_element, Some(PseudoElement::Before));
        assert_eq!(rules[3].declarations[0].name, "--a");
        let doc = rabbithole_html::parse("<div class=x></div>");
        let div = doc.find_element("div").unwrap();
        assert!(!matches(&rules[1].selectors[0], &doc, div));
        assert!(matches(&rules[4].selectors[0], &doc, div));
    }

    #[test]
    fn nesting_repeated_parent_work_is_bounded_and_following_rules_survive() {
        let mut css = String::from(".x {");
        for _ in 0..20 { css.push_str("&& {"); }
        css.push_str("color:red;");
        for _ in 0..21 { css.push('}'); }
        css.push_str(".safe { color:green }");
        let sheet = parse_stylesheet(&css);
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let mut rules = Vec::new(); sheet.active_rules(&env, &mut rules);
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].selectors[0].compounds[0].classes, vec!["safe"]);
    }

    #[test]
    fn nesting_context_invalid_pseudo_elements_have_zero_specificity() {
        let sheet = parse_stylesheet("*, ::before { & * {color:red} }");
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let mut rules = Vec::new(); sheet.active_rules(&env, &mut rules);
        assert_eq!(rules[0].selectors[0].specificity(), Specificity(0, 0, 0));
        let tokens = Tokenizer::tokenize(":is(*, ::before) *");
        let list = selector::SelectorParser::new(&tokens).parse_list().unwrap();
        assert_eq!(list[0].specificity(), Specificity(0, 0, 0));
    }

    #[test]
    fn nesting_ampersand_inside_has_excludes_parent_has_alternatives() {
        let sheet = parse_stylesheet("li:has(strong) {display:none; :has(> &) {color:red} }");
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let mut rules = Vec::new(); sheet.active_rules(&env, &mut rules);
        let doc = rabbithole_html::parse("<ul><li><strong></strong></li><li class=box></li></ul>");
        let ul = doc.find_element("ul").unwrap();
        assert!(matches(&rules[0].selectors[0], &doc, doc.find_element("li").unwrap()));
        assert!(!matches(&rules[1].selectors[0], &doc, ul));
        assert_eq!(rules[1].selectors[0].specificity(), Specificity(0, 0, 0));
        let mixed = parse_stylesheet("li:has(strong), .box { :has(> &) {color:green} }");
        let mut rules = Vec::new(); mixed.active_rules(&env, &mut rules);
        assert!(matches(&rules[0].selectors[0], &doc, ul));
        assert_eq!(rules[0].selectors[0].specificity(), Specificity(0, 1, 0));
        let logical = parse_stylesheet(".box:is(.box, :has(strong)) { :has(> &) {color:green} }");
        let mut rules = Vec::new(); logical.active_rules(&env, &mut rules);
        assert!(matches(&rules[0].selectors[0], &doc, ul));
        assert_eq!(rules[0].selectors[0].specificity(), Specificity(0, 2, 0));
    }

    #[test]
    fn media_queries_color_features() {
        let env = MediaEnv { width: 0.0, height: 0.0, screen: true, scripting: true };
        let m = |q: &str| parse_media_query(q).evaluate(&env);
        assert!(m("all and (min-color: 0)"));
        assert!(m("only all and (min-color: 0)"));
        assert!(!m("not all and (min-color: 0)"));
        assert!(!m("(bogus)"));
        assert!(m("(bogus), all"));
        assert!(!m("(max-color: 0) and (max-monochrome: 0)"));
        assert!(m("(min-color: 1), (min-monochrome: 1)"));
        assert!(m("all and (min-color: 0) and (min-monochrome: 0)"));
        assert!(m("not all and (min-color: 1), not all and (min-monochrome: 1)"));
        assert!(m("(color)") && !m("(monochrome)"));
        assert!(!m("all and color") && !m("all and min-color: 0"));
        assert!(m("all and (max-height: 1em) and (max-width: 1em)"));
    }

    #[test]
    fn parse_sheet() {
        let css = "@import url(a.css) screen; @charset 'utf-8'; body { color: red; margin: 0 !important } \
                   @media (max-width: 600px) { .x { display: none } } p:hover, p { font: 12px/1.5 serif } \
                   @font-face { font-family: X; src: url(x.woff) } bad { ; } a { }";
        let sheet = parse_stylesheet(css);
        assert_eq!(sheet.imports().len(), 1);
        let env = MediaEnv { width: 500.0, height: 800.0, screen: true, scripting: true };
        let mut rules = Vec::new();
        sheet.active_rules(&env, &mut rules);
        assert_eq!(rules.len(), 3, "{:?}", rules);
        assert!(rules[0].declarations[1].important);
        let env2 = MediaEnv { width: 900.0, height: 800.0, screen: true, scripting: true };
        let mut rules2 = Vec::new();
        sheet.active_rules(&env2, &mut rules2);
        assert_eq!(rules2.len(), 2);
    }

    #[test]
    fn style_attr() {
        let d = parse_declaration_list("color: red; width:10px");
        assert_eq!(d.len(), 2);
        assert_eq!(d[1].value, vec![Token::Dimension(10.0, "px".into())]);
    }

    #[test]
    fn media_queries() {
        let q = parse_media_query("screen and (min-width: 600px) and (max-width: 900px), print");
        let env = MediaEnv { width: 700.0, height: 800.0, screen: true, scripting: true };
        assert!(q.evaluate(&env));
        let env = MediaEnv { width: 1000.0, height: 800.0, screen: true, scripting: true };
        assert!(!q.evaluate(&env));
        let q = parse_media_query("not screen");
        assert!(!q.evaluate(&env));
        let q = parse_media_query("(width >= 600px)");
        assert!(q.evaluate(&env));
    }
}

/// `@font-feature-values Family A, "Family B" { @styleset { name: 1 2; } ... }`.
fn parse_font_feature_values(prelude: &[Token], body: &[Token]) -> Option<Rule> {
    // Family names: identifier sequences or strings, comma separated.
    let mut families = Vec::new();
    let mut cur = String::new();
    for t in prelude {
        match t {
            Token::Ident(s) => {
                if !cur.is_empty() {
                    cur.push(' ');
                }
                cur.push_str(s);
            }
            Token::String(s) if cur.is_empty() => cur.push_str(s),
            Token::Whitespace => {}
            Token::Comma => families.push(std::mem::take(&mut cur)),
            _ => return None,
        }
    }
    families.push(cur);
    if families.iter().any(|f| f.is_empty()) {
        return None;
    }
    let mut values = Vec::new();
    let mut i = 0;
    while i < body.len() {
        match &body[i] {
            Token::AtKeyword(kind) => {
                // `@kind { name: n [n]*; ... }`
                let kind = kind.to_ascii_lowercase();
                let mut j = i + 1;
                while j < body.len() && body[j] != Token::OpenBrace {
                    j += 1;
                }
                let start = j + 1;
                let mut depth = 1;
                let mut k = start;
                while k < body.len() && depth > 0 {
                    match body[k] {
                        Token::OpenBrace => depth += 1,
                        Token::CloseBrace => depth -= 1,
                        _ => {}
                    }
                    k += 1;
                }
                let block = &body[start.min(body.len())..k.saturating_sub(1).max(start).min(body.len())];
                for decl in block.split(|t| *t == Token::Semicolon) {
                    let toks: Vec<&Token> = decl.iter().filter(|t| **t != Token::Whitespace).collect();
                    let (Some(Token::Ident(name)), Some(Token::Colon)) = (toks.first(), toks.get(1)) else { continue };
                    let nums: Option<Vec<u32>> = toks[2..].iter().map(|t| match t {
                        Token::Number(n) if *n >= 0.0 && n.fract() == 0.0 => Some(*n as u32),
                        _ => None,
                    }).collect();
                    if let Some(nums) = nums.filter(|n| !n.is_empty()) {
                        values.push((kind.clone(), name.clone(), nums));
                    }
                }
                i = k;
            }
            _ => i += 1,
        }
    }
    Some(Rule::FontFeatureValues { families, values })
}
