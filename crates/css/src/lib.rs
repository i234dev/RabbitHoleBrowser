//! CSS parsing: tokenizer, selectors and a stylesheet/declaration parser
//! with `@media` evaluation and `@import` discovery.

pub mod container;
pub mod function;
pub mod media;
pub mod position_try;
pub mod selector;
pub mod supports;
pub mod tokenizer;
pub mod tree_counting;
pub mod urls;

pub use urls::UrlModifiers;

pub use selector::{matches, matches_with, MatchState, PseudoElement, Selector, Specificity};
pub use media::{parse_media_query, parse_media_tokens, FeatureTest, MediaAlternative, MediaCondition, MediaFeature, MediaOp, MediaPrefix, MediaQuery, MediaValue};
pub use tokenizer::{NumberType, Token, Tokenizer};

/// A parsed declaration. `value` is the raw component-value token list with
/// leading/trailing whitespace trimmed; property handlers interpret it.
#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    pub name: String,
    pub value: Vec<Token>,
    pub important: bool,
}

/// The standard property a legacy `-webkit-` alias stands for (Compatibility
/// Standard §3, as Chromium ships them): the alias parses, cascades and
/// serializes as the standard property.
pub fn legacy_alias(name: &str) -> Option<&'static str> {
    if !name.starts_with("-webkit-") {
        return None;
    }
    Some(match name {
        "-webkit-animation" => "animation",
        "-webkit-animation-name" => "animation-name",
        "-webkit-animation-duration" => "animation-duration",
        "-webkit-animation-timing-function" => "animation-timing-function",
        "-webkit-animation-iteration-count" => "animation-iteration-count",
        "-webkit-animation-delay" => "animation-delay",
        "-webkit-animation-direction" => "animation-direction",
        "-webkit-animation-fill-mode" => "animation-fill-mode",
        "-webkit-animation-play-state" => "animation-play-state",
        "-webkit-transition" => "transition",
        "-webkit-transition-property" => "transition-property",
        "-webkit-transition-duration" => "transition-duration",
        "-webkit-transition-timing-function" => "transition-timing-function",
        "-webkit-transition-delay" => "transition-delay",
        "-webkit-flex-direction" => "flex-direction",
        "-webkit-flex" => "flex",
        "-webkit-flex-basis" => "flex-basis",
        "-webkit-flex-flow" => "flex-flow",
        "-webkit-flex-grow" => "flex-grow",
        "-webkit-flex-shrink" => "flex-shrink",
        "-webkit-flex-wrap" => "flex-wrap",
        "-webkit-align-content" => "align-content",
        "-webkit-align-items" => "align-items",
        "-webkit-align-self" => "align-self",
        "-webkit-justify-content" => "justify-content",
        "-webkit-order" => "order",
        "-webkit-column-gap" => "column-gap",
        "-webkit-margin-before" => "margin-block-start",
        "-webkit-margin-after" => "margin-block-end",
        "-webkit-margin-start" => "margin-inline-start",
        "-webkit-margin-end" => "margin-inline-end",
        "-webkit-padding-before" => "padding-block-start",
        "-webkit-padding-after" => "padding-block-end",
        "-webkit-padding-start" => "padding-inline-start",
        "-webkit-padding-end" => "padding-inline-end",
        "-webkit-border-before" => "border-block-start",
        "-webkit-border-after" => "border-block-end",
        "-webkit-border-start" => "border-inline-start",
        "-webkit-border-end" => "border-inline-end",
        "-webkit-border-before-color" => "border-block-start-color",
        "-webkit-border-before-style" => "border-block-start-style",
        "-webkit-border-before-width" => "border-block-start-width",
        "-webkit-border-after-color" => "border-block-end-color",
        "-webkit-border-after-style" => "border-block-end-style",
        "-webkit-border-after-width" => "border-block-end-width",
        "-webkit-border-start-color" => "border-inline-start-color",
        "-webkit-border-start-style" => "border-inline-start-style",
        "-webkit-border-start-width" => "border-inline-start-width",
        "-webkit-border-end-color" => "border-inline-end-color",
        "-webkit-border-end-style" => "border-inline-end-style",
        "-webkit-border-end-width" => "border-inline-end-width",
        "-webkit-logical-width" => "inline-size",
        "-webkit-logical-height" => "block-size",
        "-webkit-min-logical-width" => "min-inline-size",
        "-webkit-min-logical-height" => "min-block-size",
        "-webkit-max-logical-width" => "max-inline-size",
        "-webkit-max-logical-height" => "max-block-size",
        _ => return None,
    })
}

#[derive(Debug, Clone)]
pub struct StyleRule {
    /// Shared with the nesting context and with the style engine's rule index.
    pub selectors: std::sync::Arc<Vec<Selector>>,
    /// Exact-size block shared with the style engine's rule index.
    pub declarations: std::sync::Arc<[Declaration]>,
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
/// The rule is inside `@starting-style`.
pub const RULE_STARTING_STYLE: u8 = 8;
/// A rule of the user and not of the page, whose declarations are not read:
/// what it matches is not rendered, over anything the page says. (No text
/// says so: see [`user_hides`].)
pub const RULE_USER_HIDES: u8 = 16;

/// A sheet of the user's with which what any of `selectors` matches is not
/// rendered.
pub fn user_hides(selectors: &[String]) -> Stylesheet {
    let mut sheet = parse_stylesheet(&selectors.iter().map(|s| format!("{s}{{display:none}}\n")).collect::<String>());
    for rule in std::sync::Arc::make_mut(&mut sheet.rules) {
        if let Rule::Style(rule) = rule { rule.flags |= RULE_USER_HIDES; }
    }
    sheet
}

/// Whether a value calls a custom function or `ident()` / `if()` / `inherit()`, which
/// evaluate against the element at computed-value time. (An `if()` with
/// `attr()` values or URLs is left alone: attribute-tainted values, which
/// must not become URLs, are not tracked through its conditions.)
pub fn value_uses_custom_function(value: &[Token]) -> bool {
    let (mut conditional, mut unsafe_inputs, mut ident) = (false, false, false);
    for t in value {
        match t {
            Token::Function(name) if name.starts_with("--") || name.eq_ignore_ascii_case("random-item") || name.eq_ignore_ascii_case("random") => return true,
            Token::Function(name) => {
                ident |= name.eq_ignore_ascii_case("ident");
                unsafe_inputs |= ["attr", "url", "src", "image", "image-set", "-webkit-image-set", "cross-fade"].iter().any(|n| name.eq_ignore_ascii_case(n));
                conditional |= name.eq_ignore_ascii_case("if") || name.eq_ignore_ascii_case("inherit");
            }
            Token::Url(_) => unsafe_inputs = true,
            _ => {}
        }
    }
    if conditional { !unsafe_inputs } else { ident }
}

/// A `sibling-index()` or `sibling-count()`: there is no element to count
/// from in an `@font-face` or `@counter-style` descriptor, which makes the
/// descriptor invalid (CSS Values 5 §8).
fn counts_the_tree(d: &Declaration) -> bool {
    d.value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("sibling-index") || f.eq_ignore_ascii_case("sibling-count")))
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

fn mark_starting(rules: &mut [Rule]) {
    for rule in rules {
        match rule {
            // (A rule without selectors records a layer.)
            Rule::Style(r) if !r.selectors.is_empty() => r.flags |= RULE_STARTING_STYLE,
            Rule::Media { rules, .. } | Rule::Supports { rules, .. } => mark_starting(rules),
            _ => {}
        }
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
        /// The declaring sheet for a resolved @import group. Ordinary
        /// @media blocks inherit their enclosing sheet's base.
        import_base: Option<Box<str>>,
    },
    /// `@import url(...) media;` — the engine resolves and inlines these.
    Import {
        href: String,
        modifiers: Option<Box<UrlModifiers>>,
        query: MediaQuery,
        /// `layer` (empty: anonymous) or `layer(name)`.
        layer: Option<String>,
        /// `supports(...)` holds (true when absent).
        supported: bool,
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
    /// `@counter-style name { descriptors }`.
    CounterStyle { name: String, declarations: Vec<Declaration> },
    /// `@property --name { syntax; inherits; initial-value }` (CSS
    /// Properties and Values API), descriptors not yet validated.
    Property { name: String, declarations: Vec<Declaration>, layer: Option<std::sync::Arc<str>> },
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
        layer: Option<std::sync::Arc<str>>,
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
    /// The place of the sheet in each of [`Self::shadow_scopes`]: only the
    /// order counts, among the sheets of one root (each has its own). One
    /// without a place comes after those that have it.
    pub shadow_places: Vec<usize>,
    /// Identity of the sheet's source (text / URL, media, base) assigned by
    /// the embedder when it collects sheets; 0 = unknown. Lets the style
    /// engine tell which sheets changed between two collections.
    pub source_id: u64,
    /// The element an `@scope` without a root scopes to: the parent of the
    /// sheet's owner node (`None`: the document root).
    pub implicit_scope: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
pub struct MediaEnv {
    pub width: f32,
    pub height: f32,
    pub screen: bool,
    /// Scripting is enabled (`@media (scripting: enabled)`).
    pub scripting: bool,
}

impl Stylesheet {
    /// The embedder gives the `@font-face` rules of `document.fonts` an even
    /// `source_id`, and every sheet of the document an odd one.
    pub fn from_script(&self) -> bool {
        self.source_id != 0 && self.source_id & 1 == 0
    }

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
        self.visit_active_rules_with_base(env, &mut |rule, _| visit(rule));
    }

    /// The base of a declaration also names the sheet supplying the
    /// referrer for its requests, even for an already absolute URL.
    pub fn visit_active_rules_with_base<'a>(&'a self, env: &MediaEnv, visit: &mut impl FnMut(&'a Rule, Option<&'a str>)) {
        fn walk<'a>(rules: &'a [Rule], env: &MediaEnv, base: Option<&'a str>, visit: &mut impl FnMut(&'a Rule, Option<&'a str>)) {
            for rule in rules {
                match rule {
                    Rule::Media { query, rules, import_base } if query.evaluate(env) => walk(rules, env, import_base.as_deref().or(base), visit),
                    Rule::Supports { matches: true, rules } => walk(rules, env, base, visit),
                    Rule::Media { .. } | Rule::Supports { .. } => {}
                    other => visit(other, base),
                }
            }
        }
        walk(&self.rules, env, self.base_url.as_deref(), visit);
    }

    /// All `@font-feature-values` rules (inside active media blocks too):
    /// (families, values).
    pub fn font_feature_values<'a>(&'a self, env: &MediaEnv, out: &mut Vec<(&'a [String], &'a [(String, String, Vec<u32>)])>) {
        fn walk<'a>(rules: &'a [Rule], env: &MediaEnv, out: &mut Vec<(&'a [String], &'a [(String, String, Vec<u32>)])>) {
            for r in rules {
                match r {
                    Rule::FontFeatureValues { families, values } => out.push((families, values)),
                    Rule::Media { query, rules, .. } if query.evaluate(env) => walk(rules, env, out),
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
                    Rule::Media { query, rules, .. } if query.evaluate(env) => walk(rules, env, out),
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
                    Rule::Media { query, rules, .. } if query.evaluate(env) => walk(rules, env, out),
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
                    Rule::Media { query, rules, .. } if query.evaluate(env) => collect(rules,env,out),
                    Rule::Supports { matches: true, rules } => collect(rules,env,out),
                    _ => {}
                }
            }
        }
        collect(&self.rules, env, out);
    }

    /// `@counter-style` rules in source order (inside active conditional
    /// groups too).
    pub fn counter_styles<'a>(&'a self, env: &MediaEnv, out: &mut Vec<(&'a str, &'a [Declaration])>) {
        fn collect<'a>(rules: &'a [Rule], env: &MediaEnv, out: &mut Vec<(&'a str, &'a [Declaration])>) {
            for r in rules {
                match r {
                    Rule::CounterStyle { name, declarations } => out.push((name, declarations)),
                    Rule::Media { query, rules, .. } if query.evaluate(env) => collect(rules, env, out),
                    Rule::Supports { matches: true, rules } => collect(rules, env, out),
                    _ => {}
                }
            }
        }
        collect(&self.rules, env, out);
    }

    /// The layers of the sheet in order of appearance.
    pub fn layer_appearance(&self, out: &mut Vec<std::sync::Arc<str>>) {
        fn walk(rules: &[Rule], out: &mut Vec<std::sync::Arc<str>>) {
            for r in rules {
                match r {
                    Rule::Style(StyleRule { layer: Some(l), .. }) | Rule::Property { layer: Some(l), .. } | Rule::Keyframes { layer: Some(l), .. } => out.push(l.clone()),
                    Rule::Media { rules, .. } | Rule::Supports { rules, .. } => walk(rules, out),
                    _ => {}
                }
            }
        }
        walk(&self.rules, out);
    }

    fn layer_ranks(&self) -> std::collections::HashMap<std::sync::Arc<str>, u32> {
        let mut appearance = Vec::new();
        self.layer_appearance(&mut appearance);
        rank_layers(appearance)
    }

    /// Order `(layer, item)` pairs of one sheet for the cascade: lower
    /// layers first, unlayered last, source order otherwise.
    fn cascade_sorted<'a, T>(&self, mut items: Vec<(Option<&'a std::sync::Arc<str>>, T)>) -> Vec<T> {
        if items.iter().any(|(l, _)| l.is_some()) {
            let ranks = self.layer_ranks();
            items.sort_by_key(|(l, _)| l.map_or(u32::MAX, |l| ranks.get(l).copied().unwrap_or(0)));
        }
        items.into_iter().map(|(_, t)| t).collect()
    }

    /// `@property` rules in source order (inside active conditional
    /// groups too), as (layer, name, descriptors).
    pub fn properties<'a>(&'a self, env: &MediaEnv, out: &mut Vec<(Option<&'a std::sync::Arc<str>>, &'a str, &'a [Declaration])>) {
        fn collect<'a>(rules: &'a [Rule], env: &MediaEnv, out: &mut Vec<(Option<&'a std::sync::Arc<str>>, &'a str, &'a [Declaration])>) {
            for r in rules {
                match r {
                    Rule::Property { name, declarations, layer } => out.push((layer.as_ref(), name, declarations)),
                    Rule::Media { query, rules, .. } if query.evaluate(env) => collect(rules, env, out),
                    Rule::Supports { matches: true, rules } => collect(rules, env, out),
                    _ => {}
                }
            }
        }
        collect(&self.rules, env, out);
    }

    /// The `@keyframes` rules as (name, frames), in cascade order: those
    /// inside conditional groups count where the condition holds.
    pub fn keyframes<'a>(&'a self, env: &MediaEnv, out: &mut Vec<(&'a str, &'a [Keyframe])>) {
        let found = self.keyframes_layered(env);
        out.extend(self.cascade_sorted(found));
    }

    /// The `@keyframes` rules in source order with their layer, for ordering
    /// the layers across several sheets.
    pub fn keyframes_layered<'a>(&'a self, env: &MediaEnv) -> Vec<(Option<&'a std::sync::Arc<str>>, (&'a str, &'a [Keyframe]))> {
        fn walk<'a>(rules: &'a [Rule], env: &MediaEnv, out: &mut Vec<(Option<&'a std::sync::Arc<str>>, (&'a str, &'a [Keyframe]))>) {
            for r in rules {
                match r {
                    Rule::Keyframes { name, frames, layer } => out.push((layer.as_ref(), (name, frames))),
                    Rule::Media { query, rules, .. } if query.evaluate(env) => walk(rules, env, out),
                    Rule::Supports { matches: true, rules } => walk(rules, env, out),
                    _ => {}
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.rules, env, &mut found);
        found
    }

    pub fn imports(&self) -> Vec<(String, MediaQuery)> {
        self.rules
            .iter()
            .filter_map(|r| match r {
                Rule::Import { href, query, .. } => Some((href.clone(), query.clone())),
                _ => None,
            })
            .collect()
    }
}

// ---------------------------------------------------------------- parser

rabbithole_tls::thread_local! {
    static ANON_LAYERS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The selector token runs of an `@scope` prelude: the scoping root and
/// the scoping limit (`None` when omitted). `None` when the prelude is
/// invalid; `nested` allows relative selectors and `&` (inside a style rule).
pub fn scope_prelude_parts(prelude: &[Token], nested: bool) -> Option<(Option<Vec<Token>>, Option<Vec<Token>>)> {
    let valid = |tokens: &[Token], limit: bool| {
        let mut parser = if limit {
            limit_parser(tokens)
        } else if nested {
            selector::SelectorParser::scoped(tokens, std::sync::Arc::new(Vec::new()))
        } else {
            selector::SelectorParser::new(tokens)
        };
        parser.parse_list().is_some_and(|list| !parser.unknown_pseudo && list.iter().all(|s| s.pseudo_element.is_none()))
    };
    let (start, remaining) = match function::trim(prelude) {
        [Token::OpenParen, tail @ ..] => {
            let (start, remaining) = function::function_contents(tail)?;
            if !valid(start, false) { return None; }
            (Some(function::trim(start).to_vec()), function::trim(remaining))
        }
        remaining => (None, remaining),
    };
    let end = match remaining {
        [] => None,
        [Token::Ident(word), tail @ ..] if word.eq_ignore_ascii_case("to") => {
            let [Token::OpenParen, tail @ ..] = function::trim(tail) else { return None };
            let (end, rest) = function::function_contents(tail)?;
            if !function::trim(rest).is_empty() || !valid(end, true) { return None; }
            Some(function::trim(end).to_vec())
        }
        _ => return None,
    };
    Some((start, end))
}

/// A parser for a scoping limit: relative to `:scope` unless it names it.
fn limit_parser(tokens: &[Token]) -> selector::SelectorParser<'_> {
    let names_scope = tokens.windows(2).any(|w| matches!(w, [Token::Colon, Token::Ident(n)] if n.eq_ignore_ascii_case("scope")));
    if names_scope { selector::SelectorParser::scoped(tokens, scope_root_selector()) } else { selector::SelectorParser::nested(tokens, scope_root_selector()) }
}

/// `:scope`, the anchor of the relative selectors in a scoping limit.
fn scope_root_selector() -> std::sync::Arc<Vec<Selector>> {
    let tokens = Tokenizer::tokenize(":scope");
    std::sync::Arc::new(selector::SelectorParser::new(&tokens).parse_list().expect("scope root selector"))
}

/// Rank layers (1-based; 0 is for unlayered rules) from the layer paths in
/// the order they first appear. A layer's nested layers rank below the
/// rules of the layer itself, in order of appearance (CSS Cascade 5 §6.4.1).
pub fn rank_layers(paths: Vec<std::sync::Arc<str>>) -> std::collections::HashMap<std::sync::Arc<str>, u32> {
    struct Node {
        children: Vec<(String, usize)>,
    }
    let mut nodes = vec![Node { children: Vec::new() }];
    for path in &paths {
        let mut at = 0;
        for segment in path.split('.') {
            at = match nodes[at].children.iter().find(|(n, _)| n == segment) {
                Some(&(_, i)) => i,
                None => {
                    nodes.push(Node { children: Vec::new() });
                    let i = nodes.len() - 1;
                    nodes[at].children.push((segment.to_string(), i));
                    i
                }
            };
        }
    }
    // Post-order walk: children first, then the layer itself.
    let mut ranks = std::collections::HashMap::new();
    let mut next = 1u32;
    let mut stack: Vec<(usize, String, usize)> = vec![(0, String::new(), 0)];
    while let Some((node, prefix, child)) = stack.pop() {
        if let Some((name, i)) = nodes[node].children.get(child).cloned() {
            stack.push((node, prefix.clone(), child + 1));
            let path = if prefix.is_empty() { name } else { format!("{prefix}.{name}") };
            stack.push((i, path, 0));
        } else if node != 0 {
            ranks.insert(std::sync::Arc::from(prefix.as_str()), next);
            next += 1;
        }
    }
    ranks
}

/// A `<layer-name>`: identifiers joined by `.` with nothing between them.
fn parse_layer_name(tokens: &[Token]) -> Option<String> {
    let tokens = function::trim(tokens);
    let mut out = String::new();
    let mut want_ident = true;
    for t in tokens {
        match (t, want_ident) {
            (Token::Ident(s), true) if s != "-" => {
                out.push_str(s);
                want_ident = false;
            }
            (Token::Delim('.'), false) => {
                out.push('.');
                want_ident = true;
            }
            _ => return None,
        }
    }
    (!want_ident && !out.is_empty()).then_some(out)
}

/// The names of an `@layer a, b.c;` statement; `None` when invalid.
fn layer_statement_names(prelude: &[Token]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for part in prelude.split(|t| *t == Token::Comma) {
        out.push(parse_layer_name(part)?);
    }
    Some(out)
}

/// The name of an `@layer name { }` block: `Some(None)` for an anonymous
/// layer, `None` when the prelude is invalid.
fn layer_block_name(prelude: &[Token]) -> Option<Option<String>> {
    if function::trim(prelude).is_empty() {
        return Some(None);
    }
    parse_layer_name(prelude).map(Some)
}

/// A fresh name for an anonymous layer.
fn anonymous_layer() -> String {
    let n = ANON_LAYERS.with(|c| {
        c.set(c.get() + 1);
        c.get()
    });
    format!("#anon{n}")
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
            Rule::Property { layer, .. } | Rule::Keyframes { layer, .. } => {
                *layer = Some(match layer.as_ref() {
                    Some(inner) => std::sync::Arc::from(format!("{name}.{inner}")),
                    None => std::sync::Arc::from(name),
                });
            }
            Rule::Media { rules, .. } | Rule::Supports { rules, .. } => assign_layer(rules, name),
            _ => {}
        }
    }
}

/// The rules of a sheet imported with `layer` / `layer(name)`, placed in
/// that layer (an empty `name` makes a fresh anonymous layer), and the rule
/// that declares the layer: it holds whether or not the import's media
/// query matches.
pub fn import_into_layer(mut rules: Vec<Rule>, name: &str) -> (Rule, Vec<Rule>) {
    let name = if name.is_empty() { anonymous_layer() } else { name.to_string() };
    assign_layer(&mut rules, &name);
    (Rule::Style(StyleRule { selectors: Default::default(), declarations: Default::default(), layer: Some(std::sync::Arc::from(name.as_str())), container: None, scopes: None, flags: 0 }), rules)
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
    parse_stylesheet_in(src, false)
}

/// [`parse_stylesheet`] for a sheet of a document that is (`quirks`) or is
/// not in quirks mode.
pub fn parse_stylesheet_in(src: &str, quirks: bool) -> Stylesheet {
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
    let mut p = Parser { toks: &toks, pos: 0, namespaces: None, quirks };
    let _names = selector::InternScope::new();
    Stylesheet {
        rules: std::sync::Arc::new(p.parse_rules(true)),
        base_url: None,
        shadow_scopes: Vec::new(),
        shadow_places: Vec::new(),
        source_id: 0,
        implicit_scope: None,
    }
}

/// Parse the contents of a `style="..."` attribute.
/// Every bracket in `tokens` is closed by its own kind and nothing closes
/// what was not opened.
fn balanced(tokens: &[Token]) -> bool {
    let mut open: Vec<Token> = Vec::new();
    for t in tokens {
        match t {
            Token::Function(_) | Token::OpenParen => open.push(Token::CloseParen),
            Token::OpenBracket => open.push(Token::CloseBracket),
            Token::OpenBrace => open.push(Token::CloseBrace),
            Token::CloseParen | Token::CloseBracket | Token::CloseBrace => {
                if open.pop().as_ref() != Some(t) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

pub fn parse_declaration_list(src: &str) -> Vec<Declaration> {
    parse_declaration_list_in(src, false)
}

/// [`parse_declaration_list`] for an element of a document that is
/// (`quirks`) or is not in quirks mode.
pub fn parse_declaration_list_in(src: &str, quirks: bool) -> Vec<Declaration> {
    let toks = Tokenizer::tokenize(src);
    let mut p = Parser { toks: &toks, pos: 0, namespaces: None, quirks };
    p.parse_declarations()
}

/// The properties that take a length without a unit in quirks mode (CSS
/// Values 4, appendix C "Quirky Lengths"). Shorthands and logical properties
/// that are not named here do not.
pub fn takes_quirky_length(name: &str) -> bool {
    matches!(
        name,
        "background-position" | "border-spacing" | "border-top-width" | "border-right-width" | "border-bottom-width"
            | "border-left-width" | "border-width" | "bottom" | "clip" | "font-size" | "height" | "left" | "letter-spacing"
            | "margin-right" | "margin-left" | "margin-top" | "margin-bottom" | "margin" | "max-height" | "max-width"
            | "min-height" | "min-width" | "padding-top" | "padding-right" | "padding-bottom" | "padding-left" | "padding"
            | "right" | "text-indent" | "top" | "vertical-align" | "width" | "word-spacing"
    )
}

/// The unitless length quirk: write the px unit on the numbers of `value`,
/// so that validation, the cascade and serialization see a length. Numbers
/// inside functions stay (`calc(1)`), except in the `rect()` of `clip`.
/// Returns whether anything changed.
pub fn quirky_lengths(name: &str, value: &mut [Token]) -> bool {
    if !takes_quirky_length(name) {
        return false;
    }
    let mut changed = false;
    // For each open block, whether its numbers are quirky lengths too.
    let mut open: Vec<bool> = Vec::new();
    for token in value {
        match token {
            Token::Function(f) => open.push(open.is_empty() && name == "clip" && f.eq_ignore_ascii_case("rect")),
            Token::OpenParen | Token::OpenBracket | Token::OpenBrace => open.push(false),
            Token::CloseParen | Token::CloseBracket | Token::CloseBrace => {
                open.pop();
            }
            Token::Number(n, _) if open.last().copied().unwrap_or(true) => {
                let px = *n as f32;
                *token = Token::Dimension(px, "px".into());
                changed = true;
            }
            _ => {}
        }
    }
    changed
}

struct Parser<'a> {
    namespaces: selector::Namespaces,
    /// The declarations belong to a quirks mode document.
    quirks: bool,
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
        Self { toks, pos: 0, namespaces: self.namespaces.clone(), quirks: self.quirks }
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
                                        import_base: None,
                                        rules: if let Some(p) = &parent { sub.parse_style_body(p.clone(), depth + 1) } else { sub.parse_rule_context(false, None, depth + 1) },
                                    });
                                }
                                "supports" => {
                                    let mut sub = self.subparser(inner);
                                    rules.push(Rule::Supports {
                                        matches: supports::evaluate_in(prelude, self.quirks),
                                        rules: if let Some(p) = &parent { sub.parse_style_body(p.clone(), depth + 1) } else { sub.parse_rule_context(false, None, depth + 1) },
                                    });
                                }
                                "layer" => {
                                    if let Some(name) = layer_block_name(prelude) {
                                        let mut sub = self.subparser(inner);
                                        let mut inner_rules = if let Some(p) = &parent { sub.parse_style_body(p.clone(), depth + 1) } else { sub.parse_rule_context(false, None, depth + 1) };
                                        // An anonymous layer is unique.
                                        let name = name.unwrap_or_else(anonymous_layer);
                                        // Register the layer even when it is empty.
                                        rules.push(Rule::Style(StyleRule { selectors: Default::default(), declarations: Default::default(), layer: Some(std::sync::Arc::from(name.as_str())), container: None, scopes: None, flags: 0 }));
                                        assign_layer(&mut inner_rules, &name);
                                        rules.extend(inner_rules);
                                    }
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
                                // (Its style rules hold only for the style an
                                // element transitions from; other at-rules in
                                // it apply as usual.)
                                "starting-style" if prelude.iter().all(|t| matches!(t, Token::Whitespace)) => {
                                    let mut sub = self.subparser(inner);
                                    let mut inner_rules = if let Some(p) = &parent { sub.parse_style_body(p.clone(), depth + 1) } else { sub.parse_rule_context(false, None, depth + 1) };
                                    mark_starting(&mut inner_rules);
                                    rules.extend(inner_rules);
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
                                "counter-style" if parent.is_none() => {
                                    let names: Vec<&Token> = prelude.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                                    if let [Token::Ident(name)] = names.as_slice() {
                                        let mut declarations = self.subparser(inner).parse_declarations();
                                        declarations.retain(|d| !counts_the_tree(d));
                                        rules.push(Rule::CounterStyle { name: name.clone(), declarations });
                                    }
                                }
                                "property" if parent.is_none() => {
                                    let names: Vec<&Token> = prelude.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                                    if let [Token::Ident(name)] = names.as_slice() {
                                        if name.starts_with("--") && name.len() > 2 {
                                            let declarations = self.subparser(inner).parse_declarations();
                                            rules.push(Rule::Property { name: name.clone(), declarations, layer: None });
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
                                    let mut declarations = self.subparser(inner).parse_declarations();
                                    declarations.retain(|d| !counts_the_tree(d));
                                    rules.push(Rule::FontFace(declarations));
                                }
                                "font-feature-values" if parent.is_none() => {
                                    if let Some(rule) = parse_font_feature_values(&prelude[..], &inner[..]) {
                                        rules.push(rule);
                                    }
                                }
                                "keyframes" | "-webkit-keyframes" if parent.is_none() => {
                                    // `<custom-ident> | <string>`: not a CSS-wide keyword,
                                    // `default` or `none`, and not an empty string.
                                    let names: Vec<&Token> = prelude.iter().filter(|t| **t != Token::Whitespace).collect();
                                    let kname = match names.as_slice() {
                                        [Token::Ident(s)] if !["none", "default", "initial", "inherit", "unset", "revert", "revert-layer"].iter().any(|k| s.eq_ignore_ascii_case(k)) => Some(s.clone()),
                                        [Token::String(s)] if !s.is_empty() => Some(s.clone()),
                                        _ => None,
                                    };
                                    if let Some(kname) = kname {
                                        let mut kp = self.subparser(inner);
                                        rules.push(Rule::Keyframes {
                                            name: kname,
                                            frames: kp.parse_keyframes(),
                                            layer: None,
                                        });
                                    }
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
                                for n in layer_statement_names(prelude).unwrap_or_default() {
                                    rules.push(Rule::Style(StyleRule { selectors: Default::default(), declarations: Default::default(), layer: Some(std::sync::Arc::from(n.as_str())), container: None, scopes: None, flags: 0 }));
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
                    // An unknown pseudo-class or pseudo-element makes the whole
                    // selector list, so the rule, invalid (Selectors 4 §3.6).
                    if let Some(selectors) = sp.parse_list().filter(|_| !sp.unknown_pseudo) {
                        allow_import = false;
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
                let mut parser = limit_parser(end);
                parser.namespaces = self.namespaces.clone();
                let selectors = parser.parse_list()?;
                if parser.unknown_pseudo || selectors.iter().any(|s| s.pseudo_element.is_some()) { return None; }
                Some(std::sync::Arc::new(selectors))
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
                    rules.push(Rule::Style(StyleRule { selectors: parent.selectors.clone(), declarations: declarations.into(), layer: None, container: None, scopes: None, flags }));
                }
                rules.extend(sub.parse_rule_context(false, Some(parent.clone()), depth + 1));
            } else {
                declarations.extend(sub.parse_declarations());
            }
        }
        if !declarations.is_empty() {
            let flags = rule_flags(&declarations);
            rules.push(Rule::Style(StyleRule { selectors: parent.selectors.clone(), declarations: declarations.into(), layer: None, container: None, scopes: None, flags }));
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
                    let name = match legacy_alias(&name) {
                        Some(standard) => standard.to_string(),
                        None => name,
                    };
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
                    if name.starts_with("--") {
                        // `--` alone is reserved; a value can be empty (kept as
                        // one space) but must have balanced brackets and no bad
                        // string or url (CSS Variables 1 §2).
                        if name == "--" || !balanced(&value) || value.iter().any(|t| matches!(t, Token::BadString | Token::BadUrl)) {
                            continue;
                        }
                        if value.is_empty() {
                            value.push(Token::Whitespace);
                        }
                    } else if value.is_empty() {
                        continue;
                    } else if value.windows(2).any(|w| w[0] == Token::Delim('!') && matches!(&w[1], Token::Ident(i) if i.eq_ignore_ascii_case("important"))) {
                        // A second `!important` (or one in the middle) invalidates it.
                        continue;
                    }
                    if !function::valid_calls(&value) {
                        continue;
                    }
                    if self.quirks {
                        quirky_lengths(&name, &mut value);
                    }
                    value.shrink_to_fit();
                    decls.push(Declaration {
                        name,
                        value,
                        important,
                    });
                }
                Some(_) => {
                    // Skip a malformed declaration up to ';' (a nested rule's block is
                    // skipped whole). A stray '}' is junk inside it: step over it, so
                    // every pass consumes at least one token.
                    loop {
                        self.consume_until(true, true);
                        match self.peek() {
                            Some(Token::OpenBrace) => { self.consume_block(); break; }
                            Some(Token::Semicolon) => { self.pos += 1; break; }
                            Some(Token::CloseBrace) => { self.pos += 1; }
                            _ => break,
                        }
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
                            "supports" if supports::evaluate_in(prelude, self.quirks) => Some(FunctionStatement::Supports(child.parse_function_body(depth + 1))),
                            "container" => container::parse(prelude).map(|query| FunctionStatement::Container(query, child.parse_function_body(depth + 1))),
                            _ => None,
                        };
                        body.extend(statement);
                    }
                }
                Some(_) => {
                    let declaration = self.consume_until(true, false);
                    // `result:` with nothing after it is a valid empty result.
                    let bare: Vec<&Token> = declaration.iter().filter(|t| **t != Token::Whitespace).collect();
                    if let [Token::Ident(n), Token::Colon] = bare.as_slice() {
                        if n.eq_ignore_ascii_case("result") {
                            body.push(FunctionStatement::Descriptor(Declaration { name: "result".into(), value: vec![Token::Whitespace], important: false }));
                            if self.peek() == Some(&Token::Semicolon) {
                                self.pos += 1;
                            }
                            continue;
                        }
                    }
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
    let (href, modifiers, mut rest) = urls::import_url(prelude)?;
    let modifiers = (!modifiers.is_empty()).then(|| Box::new(modifiers));
    // `layer` | `layer(<layer-name>)`, then `supports(...)`, then media.
    let mut layer = None;
    match rest.first() {
        Some(Token::Ident(f)) if f.eq_ignore_ascii_case("layer") => {
            layer = Some(String::new());
            rest = function::trim(&rest[1..]);
        }
        Some(Token::Function(f)) if f.eq_ignore_ascii_case("layer") => {
            if let Some((inner, after)) = function::function_contents(&rest[1..]) {
                if let Some(name) = parse_layer_name(inner) {
                    layer = Some(name);
                    rest = function::trim(after);
                }
            }
        }
        _ => {}
    }
    let mut supported = true;
    if let Some(Token::Function(f)) = rest.first() {
        if f.eq_ignore_ascii_case("supports") {
            if let Some((inner, after)) = function::function_contents(&rest[1..]) {
                supported &= supports::evaluate_script_condition(inner);
                rest = function::trim(after);
            }
        }
    }
    let query = parse_media_tokens(rest);
    Some(Rule::Import { href: href.to_string(), modifiers, query, layer, supported })
}


#[cfg(test)]
mod tests {
    #[test]
    fn quirky_lengths_stay_out_of_functions_but_the_rect_of_clip() {
        let px = |name: &str, value: &str| {
            let mut tokens = super::Tokenizer::tokenize(value);
            super::quirky_lengths(name, &mut tokens);
            tokens.iter().filter(|t| matches!(t, super::Token::Dimension(..))).count()
        };
        assert_eq!(px("clip", "rect(1, 2, 3, 4)"), 4);
        assert_eq!(px("clip", "rect(calc(1), 2, 3, 4)"), 3);
        assert_eq!(px("width", "calc(1)"), 0);
        assert_eq!(px("margin", "1 calc((2) * 3) -4 0"), 3);
        assert_eq!(px("line-height", "2"), 0);
    }

    #[test]
    fn tree_counting_functions_are_invalid_in_descriptors() {
        let sheet = super::parse_stylesheet("@font-face { font-weight: 300; font-weight: max(0 * sibling-index(), 400); }");
        let [super::Rule::FontFace(declarations)] = sheet.rules.as_slice() else { panic!("no @font-face rule") };
        assert_eq!(declarations.len(), 1);
    }

    use super::*;

    fn names_and_values(src: &str) -> Vec<(String, String)> {
        parse_declaration_list(src).into_iter().map(|d| {
            let value = d.value.iter().map(|t| match t {
                Token::Ident(s) => s.clone(),
                Token::Dimension(n, u) => format!("{n}{u}"),
                Token::Whitespace => " ".into(),
                other => format!("{other:?}"),
            }).collect();
            (d.name, value)
        }).collect()
    }

    #[test]
    fn keyframes_names_follow_the_grammar() {
        let count = |name: &str| parse_stylesheet(&format!("@keyframes {name} {{ from {{ top: 0 }} }}")).rules.iter().filter(|r| matches!(r, Rule::Keyframes { .. })).count();
        for bad in ["none", "DEFAULT", "initial", "revert-layer", "12", "-12", "12foo", "foo.bar", "one two", "one, two", "\"\""] {
            assert_eq!(count(bad), 0, "{bad}");
        }
        for good in ["foo", "--foo", "\"none\"", "\"multi word\"", "Both"] {
            assert_eq!(count(good), 1, "{good}");
        }
    }

    #[test]
    fn stray_closing_brace_ends_a_declaration_list() {
        assert_eq!(names_and_values("color:red;}"), vec![("color".into(), "red".into())]);
        assert_eq!(names_and_values("}"), vec![]);
        assert_eq!(names_and_values("color:red}"), vec![("color".into(), "red".into())]);
    }

    #[test]
    fn stray_closing_brace_keeps_earlier_declarations() {
        assert_eq!(
            names_and_values("border:1px solid black;width:30px;}"),
            vec![("border".into(), "1px solid black".into()), ("width".into(), "30px".into())]
        );
    }

    #[test]
    fn stray_closing_brace_skips_junk_up_to_the_next_semicolon() {
        assert_eq!(
            names_and_values("color:red;} width:5px; height:6px"),
            vec![("color".into(), "red".into()), ("height".into(), "6px".into())]
        );
    }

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
    fn import_conditions_are_parsed() {
        let imports = |css: &str| -> Vec<(Option<String>, bool)> {
            parse_stylesheet(css).rules.iter().filter_map(|r| match r { Rule::Import { layer, supported, .. } => Some((layer.clone(), *supported)), _ => None }).collect()
        };
        assert_eq!(imports("@import url(a.css);"), [(None, true)]);
        assert_eq!(imports("@import 'a.css' layer;"), [(Some(String::new()), true)]);
        assert_eq!(imports("@import url('a.css') layer(a.b) supports(display: grid) screen;"), [(Some("a.b".into()), true)]);
        assert_eq!(imports("@import url(a.css) supports(not (display: grid));"), [(None, false)]);
        assert_eq!(imports("@import url(a.css) layer supports(display: block);"), [(Some(String::new()), true)]);
        // An invalid layer() is read as a (never matching) media query.
        assert_eq!(imports("@import url(a.css) layer(a b);"), [(None, true)]);
        // Request modifiers nest their own parentheses inside url().
        assert_eq!(imports(r#"@import url("a.css" cross-origin(anonymous) referrer-policy(no-referrer)) layer(x);"#), [(Some("x".into()), true)]);
        assert_eq!(imports(r#"@import url("a.css" integrity("sha256-x")) supports(display: grid);"#), [(None, true)]);
        assert_eq!(imports("@import url('a.css' cross-origin(anonymous)) supports(not (display: grid));"), [(None, false)]);
        assert!(imports("@import url('a.css' cross-origin(anonymous) cross-origin(use-credentials));").is_empty());
        assert!(imports("@import url('a.css' unknown(x));").is_empty());
        assert_eq!(imports(r#"@import url( "a.css" );"#), [(None, true)]);
    }

    #[test]
    fn layer_names_are_validated() {
        let layers = |css: &str| parse_stylesheet(css).rules.iter().filter_map(|r| match r { Rule::Style(s) => s.layer.as_ref().map(|l| l.to_string()), _ => None }).collect::<Vec<_>>();
        assert_eq!(layers("@layer a, b.c;"), ["a", "b.c"]);
        assert!(layers("@layer;").is_empty());
        assert!(layers("@layer a . b;").is_empty());
        assert!(layers("@layer 123 { p { color: red } }").is_empty());
        assert!(layers("@layer foo.123 { p { color: red } }").is_empty());
        assert!(layers("@layer a, b { p { color: red } }").is_empty());
        assert_eq!(layers("@layer a.b { p { color: red } }"), ["a.b", "a.b"]);
    }

    #[test]
    fn scope_preludes_are_checked() {
        let parts = |s: &str| scope_prelude_parts(&Tokenizer::tokenize(s), false).map(|(a, b)| (a.is_some(), b.is_some()));
        assert_eq!(parts("(.a) to (.b)"), Some((true, true)));
        assert_eq!(parts("(.a)to (.b)"), Some((true, true)));
        assert_eq!(parts(""), Some((false, false)));
        assert_eq!(parts("to (.a)"), Some((false, true)));
        assert_eq!(parts("()"), None);
        assert_eq!(parts("(div::before)"), None);
        assert_eq!(parts("div"), None);
        assert_eq!(parts("(.a) from (.c)"), None);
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
        assert_eq!(rules[0].selectors[0].compounds[0].classes.iter().map(|c| &**c).collect::<Vec<_>>(), vec!["safe"]);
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
    fn reduced_motion_preference_defaults_to_no_preference() {
        let env = MediaEnv { width: 700.0, height: 800.0, screen: true, scripting: true };
        assert!(parse_media_query("(prefers-reduced-motion: no-preference)").evaluate(&env));
        assert!(!parse_media_query("(prefers-reduced-motion: reduce)").evaluate(&env));
        assert!(!parse_media_query("(prefers-reduced-motion)").evaluate(&env));
        assert!(parse_media_query("not (prefers-reduced-motion)").evaluate(&env));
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
                        Token::Number(n, NumberType::Integer) if *n >= 0.0 => Some(*n as u32),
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
