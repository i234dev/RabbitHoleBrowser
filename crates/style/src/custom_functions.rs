//! Evaluation of CSS custom functions. A call has two
//! independent contexts: its lexical tree scope and its styled element.

use super::{substitute_value, MatchCtx, Matched, Rank, ScopeIndex, StyledSoFar, Vars};
use crate::ComputedStyle;
use crate::values::{number_f64, parse_color_component, parse_length, LengthValue, Lin};
use rabbithole_css::container::{self, StyleSource};
use rabbithole_css::function::{arguments, function_contents, split_at_first, split_on, trim, unbrace, wide_keyword, Syntax};
use rabbithole_css::{FunctionRule, FunctionStatement, MatchState, MediaEnv, Token};
use rabbithole_dom::{Document, NodeId};
use std::cell::Cell;
use std::collections::BTreeMap;

#[path = "random_values.rs"]
pub(super) mod random_values;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DeclarationTree {
    Element,
    Host,
    /// A `::part()` rule, so many `exportparts` hops out from the part.
    Part(u8),
    /// The tree of the slot the element is assigned to (0), or of the slot
    /// that this slot is itself assigned to (1), and so on inwards.
    Slotted(u8),
}

impl DeclarationTree {
    /// Where the tree comes among those of its rank, from the one that loses:
    /// the outer context wins for normal declarations and the inner one for
    /// `!important` ones (CSS Cascade 4 §6.1). The element's own shadow tree
    /// is the innermost.
    pub(super) fn context(self, rank: Rank) -> u8 {
        let outward = match self {
            DeclarationTree::Element | DeclarationTree::Host => 0,
            DeclarationTree::Part(depth) => depth,
            DeclarationTree::Slotted(depth) => u8::MAX - depth,
        };
        if matches!(rank, Rank::PartImportant | Rank::ShadowImportant) { u8::MAX - outward } else { outward }
    }
}

pub(super) fn body_queries_size(body: &[FunctionStatement]) -> bool {
    body.iter().any(|statement| match statement {
        FunctionStatement::Descriptor(_) => false,
        FunctionStatement::Media(_, nested) | FunctionStatement::Supports(nested) => body_queries_size(nested),
        FunctionStatement::Container(query, nested) => query.uses_size() || body_queries_size(nested),
    })
}

/// The slot `node` is assigned to, the slot that one is assigned to when a
/// component hands its slot on to another, and so on: `node` is slotted into
/// all of them (CSS Scoping 1: `::slotted()` stands for the flattened content).
/// A slot of a shadow tree is not content: its nodes take its place.
pub(super) fn slots_of(doc: &Document, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let first = doc.assigned_slot(node).filter(|_| !doc.is_element(node, "slot") || doc.containing_shadow_root(node).is_none());
    std::iter::successors(first, move |&slot| doc.assigned_slot(slot)).take(usize::from(u8::MAX))
}

pub(super) fn declaration_scope(doc: &Document, node: NodeId, tree: DeclarationTree) -> Option<NodeId> {
    match tree {
        DeclarationTree::Element => doc.containing_shadow_root(node),
        DeclarationTree::Host => doc.shadow_root(node),
        DeclarationTree::Part(depth) => {
            let mut root = doc.containing_shadow_root(node);
            for _ in 0..=depth {
                root = root.and_then(|root| doc.shadow_host(root)).and_then(|host| doc.containing_shadow_root(host));
            }
            root
        }
        DeclarationTree::Slotted(depth) => slots_of(doc, node).nth(depth as usize).and_then(|slot| doc.containing_shadow_root(slot)),
    }
}

pub(super) struct FunctionSite<'a> {
    doc: &'a Document,
    node: NodeId,
    scopes: &'a ScopeIndex,
    env: &'a MediaEnv,
    state: &'a MatchState,
    styles: Option<&'a dyn StyleSource>,
    origin: Option<OriginStyle<'a>>,
    budget: &'a Cell<usize>,
}

struct OriginStyle<'a> {
    node: NodeId,
    style: &'a ComputedStyle,
    vars: &'a Vars,
    ancestors: Option<&'a dyn StyleSource>,
}

impl StyleSource for OriginStyle<'_> {
    fn container_names(&self, node: NodeId) -> Option<Vec<String>> {
        if node == self.node {
            Some(self.style.container_names.as_deref().cloned().unwrap_or_default())
        } else {
            self.ancestors?.container_names(node)
        }
    }

    fn custom_property(&self, node: NodeId, name: &str) -> Option<Option<Vec<Token>>> {
        if node == self.node {
            Some(StyledSoFar::query_property(self.vars, name))
        } else {
            self.ancestors?.custom_property(node, name)
        }
    }

    fn same_value(&self, a: &[Token], b: &[Token]) -> bool {
        StyledSoFar::same_query_value(a, b)
    }
}

impl<'a> FunctionSite<'a> {
    pub(super) fn new(doc: &'a Document, node: NodeId, cx: &'a MatchCtx<'_, '_, '_>, budget: &'a Cell<usize>) -> Self {
        Self::for_element(doc, node, cx.scopes, cx.env, cx.opts.state, cx.style_source.map(|s| s as &dyn rabbithole_css::container::StyleSource), budget)
    }

    pub(super) fn for_element(
        doc: &'a Document,
        node: NodeId,
        scopes: &'a ScopeIndex,
        env: &'a MediaEnv,
        state: &'a MatchState,
        styles: Option<&'a dyn StyleSource>,
        budget: &'a Cell<usize>,
    ) -> Self {
        Self {
            doc,
            node,
            scopes,
            env,
            state,
            styles,
            origin: None,
            budget,
        }
    }

    pub(super) fn with_origin<'b>(&'b self, style: &'b ComputedStyle, vars: &'b Vars) -> FunctionSite<'b> {
        FunctionSite {
            origin: Some(OriginStyle { node: self.node, style, vars, ancestors: self.styles }),
            ..*self
        }
    }

    fn parent_scope(&self, scope: NodeId) -> Option<NodeId> {
        self.doc
            .shadow_host(scope)
            .and_then(|host| self.doc.containing_shadow_root(host))
    }

    fn scope(&self, tree: DeclarationTree) -> Option<NodeId> {
        declaration_scope(self.doc, self.node, tree)
    }

    fn find(&self, mut scope: Option<NodeId>, name: &str) -> Option<(Option<NodeId>, &FunctionRule)> {
        loop {
            if let Some((_, rule)) = self.scopes.for_scope(scope).functions.get(name) {
                return Some((scope, rule));
            }
            scope = self.parent_scope(scope?);
        }
    }

    pub(super) fn evaluation<'b>(
        &'b self,
        tree: DeclarationTree,
        declarations: &'b [Matched<'b>],
        pseudo: bool,
    ) -> FunctionEvaluation<'b> {
        self.evaluation_in_scope(self.scope(tree), declarations, pseudo)
    }

    pub(super) fn evaluation_in_scope<'b>(
        &'b self,
        scope: Option<NodeId>,
        declarations: &'b [Matched<'b>],
        pseudo: bool,
    ) -> FunctionEvaluation<'b> {
        FunctionEvaluation {
            site: self,
            scope,
            declarations,
            locals: None,
            defaults: None,
            property: "",
            draw_base: 0,
            path: 0,
            resolving: None,
            pseudo,
        }
    }

    fn collect<'b>(
        &self,
        body: &'b [FunctionStatement],
        values: &mut BTreeMap<&'b str, &'b [Token]>,
        pseudo: bool,
    ) {
        let styles = self.origin.as_ref().map(|origin| origin as &dyn StyleSource).or(self.styles);
        for statement in body {
            let nested = match statement {
                FunctionStatement::Descriptor(d) => {
                    values.insert(&d.name, d.value.as_slice());
                    continue;
                }
                FunctionStatement::Media(query, nested) if query.evaluate(self.env) => nested,
                FunctionStatement::Supports(nested) => nested,
                FunctionStatement::Container(query, nested) if container::matches(
                    std::slice::from_ref(query), self.doc, self.node, pseudo,
                    self.state, styles, self.env,
                ) => nested,
                _ => continue,
            };
            self.collect(nested, values, pseudo);
        }
    }
}

struct Call<'a> {
    rule: &'a FunctionRule,
    path: u64,
    scope: Option<NodeId>,
    values: BTreeMap<&'a str, &'a [Token]>,
    arguments: Vec<Option<Vec<Token>>>,
    parent: Option<&'a Call<'a>>,
}

#[derive(Clone, Copy)]
enum Context<'a> {
    Function(&'a FunctionRule),
    Attribute(&'a str),
    Custom(&'a str),
    Local { frame: &'a Call<'a>, name: &'a str, default: bool },
}

impl Context<'_> {
    fn same(self, other: Self) -> bool {
        match (self, other) {
            (Self::Attribute(a), Self::Attribute(b)) | (Self::Custom(a), Self::Custom(b)) => a == b,
            (Self::Function(a), Self::Function(b)) => std::ptr::eq(a, b),
            (Self::Local { frame: a, name: an, default: ad }, Self::Local { frame: b, name: bn, default: bd }) => {
                std::ptr::eq(a, b) && an == bn && ad == bd
            }
            _ => false,
        }
    }
}

struct Resolution<'a> {
    context: Context<'a>,
    cyclic: Cell<bool>,
    parent: Option<&'a Resolution<'a>>,
}

#[derive(Clone, Copy)]
pub(super) struct FunctionEvaluation<'a> {
    property: &'a str,
    pub(super) draw_base: usize,
    path: u64,
    site: &'a FunctionSite<'a>,
    scope: Option<NodeId>,
    declarations: &'a [Matched<'a>],
    locals: Option<&'a Call<'a>>,
    /// Defaults can read other arguments but not descriptors of their own
    /// call. The same frame becomes visible again when evaluating result.
    defaults: Option<&'a Call<'a>>,
    resolving: Option<&'a Resolution<'a>>,
    pseudo: bool,
}

impl<'a> FunctionEvaluation<'a> {
    pub(super) fn for_property(self, property: &'a str) -> Self {
        Self { property, draw_base: 0, path: 0, ..self }
    }

    fn child(self, index: usize) -> Self {
        Self { path: self.path.wrapping_mul(65537).wrapping_add(index as u64 + 1), ..self }
    }

    /// Bound expansion and branching even for acyclic call graphs.
    pub(super) fn charge(self, amount: usize) -> Option<()> {
        let budget = self.site.budget;
        budget.set(budget.get().checked_sub(amount)?);
        Some(())
    }

    /// Compute ident() only after substituting its arguments. The result is
    /// one token, so account for the bytes as well as the input token count
    /// when a chain of calls concatenates earlier results.
    pub(super) fn ident(self, args: &[Token], vars: &'a Vars, depth: u32) -> Option<Token> {
        let tokens = self.numbers(substitute_value(unbrace(trim(args)), vars, depth + 1, Some(self))?)?;
        let mut name = String::new();
        for piece in crate::values::components(&tokens) {
            let digits;
            let text = match piece {
                [Token::Ident(s) | Token::String(s)] => s,
                _ => {
                    let value = crate::values::integer(piece)?;
                    if !value.is_finite() { return None; }
                    digits = (value as i32).to_string();
                    &digits
                }
            };
            self.charge(text.len())?;
            name.push_str(text);
        }
        (!name.is_empty()).then_some(Token::Ident(name))
    }

    fn begin(self, context: Context<'a>) -> Option<Resolution<'a>> {
        let mut current = self.resolving;
        while let Some(resolution) = current {
            if resolution.context.same(context) {
                let mut cycle = self.resolving;
                while let Some(member) = cycle {
                    member.cyclic.set(true);
                    if std::ptr::eq(member, resolution) {
                        break;
                    }
                    cycle = member.parent;
                }
                return None;
            }
            current = resolution.parent;
        }
        Some(Resolution { context, cyclic: Cell::new(false), parent: self.resolving })
    }

    /// The attribute's own substitution is a separate dependency from
    /// the property that reads it. Only a fallback outside a cycle survives.
    pub(super) fn attribute(self, name: &str, tokens: &[Token], vars: &'a Vars, depth: u32) -> Option<Vec<Token>> {
        let resolving = self.begin(Context::Attribute(name))?;
        let scoped = FunctionEvaluation { resolving: Some(&resolving), ..self };
        let value = substitute_value(tokens, vars, depth + 1, Some(scoped))?;
        (!resolving.cyclic.get()).then_some(value)
    }

    pub(super) fn reads_attribute(self, name: &str) -> bool {
        self.begin(Context::Attribute(name)).is_some()
    }

    /// Resolving a condition can encounter the very property whose
    /// value it selects. A failed query normally means false, but when
    /// the property itself is cyclic neither branch can provide a value.
    pub(super) fn property_value(self, tokens: &[Token], vars: &'a Vars) -> Option<Vec<Token>> {
        let resolving = self.begin(Context::Custom(self.property))?;
        let scoped = FunctionEvaluation { resolving: Some(&resolving), ..self };
        let value = substitute_value(tokens, vars, 0, Some(scoped))?;
        (!resolving.cyclic.get()).then_some(value)
    }

    pub(super) fn property_attrs(self, tokens: &[Token], vars: &'a Vars) -> Option<Vec<Token>> {
        let resolving = self.begin(Context::Custom(self.property))?;
        let scoped = FunctionEvaluation { resolving: Some(&resolving), ..self };
        let value = super::substitute_attrs_only(tokens, vars, Some(scoped))?;
        (!resolving.cyclic.get()).then_some(value)
    }

    pub(super) fn variable(self, name: &str, vars: &'a Vars, depth: u32) -> Option<Vec<Token>> {
        let mut current = self.locals;
        while let Some(frame) = current {
            current = frame.parent;
            let parameter = frame.rule.signature.parameters.iter().position(|p| p.name == name);
            if self.defaults.is_none_or(|defaults| !std::ptr::eq(defaults, frame)) {
                if let Some((key, value)) = frame.values.get_key_value(name) {
                    let resolving = self.begin(Context::Local { frame, name: key, default: false })?;
                    let scoped = FunctionEvaluation { scope: frame.scope, path: frame.path, locals: Some(frame), resolving: Some(&resolving), ..self };
                    let value = substitute_value(value, vars, depth + 1, Some(scoped))?;
                    if resolving.cyclic.get() { return None; }
                    match wide_keyword(&value) {
                        Some("inherit") => continue,
                        Some("initial") => return scoped.parameter(frame, parameter?, vars, depth),
                        Some(_) => return None,
                        None => return match parameter {
                            Some(index) => scoped.typed(&frame.rule.signature.name, key, &frame.rule.signature.parameters[index].syntax, value),
                            None => Some(value),
                        },
                    }
                }
            }
            if let Some(index) = parameter {
                return self.parameter(frame, index, vars, depth);
            }
        }
        let resolving = self.begin(Context::Custom(name))?;
        let value = vars.get(name)?;
        if vars.from_attr(name) { super::attr_origin::note(); }
        let scope = self.declarations
            .iter()
            .rev()
            .find(|m| m.decl.name == name)
            .map_or(self.scope, |m| self.site.scope(m.tree));
        let scoped = FunctionEvaluation { scope, locals: None, resolving: Some(&resolving), ..self };
        let value = substitute_value(value, vars, depth + 1, Some(scoped))?;
        (!resolving.cyclic.get()).then_some(value)
    }

    fn parameter(self, frame: &'a Call<'a>, index: usize, vars: &'a Vars, depth: u32) -> Option<Vec<Token>> {
        if let Some(value) = &frame.arguments[index] {
            self.charge(value.len())?;
            return Some(value.clone());
        }
        let param = &frame.rule.signature.parameters[index];
        let default = param.default.as_deref()?;
        let resolving = self.begin(Context::Local { frame, name: &param.name, default: true })?;
        let defaults = FunctionEvaluation { scope: frame.scope, path: frame.path, locals: Some(frame), defaults: Some(frame), resolving: Some(&resolving), ..self };
        let value = substitute_value(unbrace(trim(default)), vars, depth + 1, Some(defaults))?;
        if resolving.cyclic.get() {
            return None;
        }
        match wide_keyword(&value) {
            Some("inherit") => {
                let outside = FunctionEvaluation { locals: frame.parent, defaults: None, ..defaults };
                compute_value(&param.syntax, outside.variable(&param.name, vars, depth)?)
            }
            Some(_) => None,
            None => defaults.typed(&frame.rule.signature.name, &param.name, &param.syntax, value),
        }
    }

    pub(super) fn conditional(self, body: &[Token], vars: &'a Vars, depth: u32) -> Option<Vec<Token>> {
        let branches: Vec<&[Token]> = split_on(body, &Token::Semicolon).into_iter().filter(|branch| !branch.is_empty()).collect();
        // (A `!` outside blocks in any branch's value makes the if()
        // invalid.)
        for branch in &branches {
            let (_, result) = split_at_first(branch, &Token::Colon)?;
            let mut nesting = 0i32;
            for t in result {
                match t {
                    Token::Function(_) | Token::OpenParen | Token::OpenBracket | Token::OpenBrace => nesting += 1,
                    Token::CloseParen | Token::CloseBracket | Token::CloseBrace => nesting -= 1,
                    Token::Delim('!') if nesting == 0 => return None,
                    _ => {}
                }
            }
        }
        for branch in branches {
            let (condition, result) = split_at_first(branch, &Token::Colon)?;
            if self.condition(condition, vars, depth)? {
                return substitute_value(result, vars, depth + 1, Some(self));
            }
        }
        None
    }

    pub(super) fn inherit(self, body: &[Token], vars: &'a Vars, depth: u32) -> Option<Vec<Token>> {
        let frame = self.locals?;
        let (name, fallback) = split_at_first(body, &Token::Comma)
            .map_or((trim(body), None), |(name, fallback)| (name, Some(fallback)));
        let [Token::Ident(name)] = name else { return None };
        if !name.starts_with("--") { return None; }
        let outside = Self { locals: frame.parent, defaults: None, ..self };
        outside.variable(name, vars, depth).or_else(|| substitute_value(fallback?, vars, depth + 1, Some(self)))
    }

    fn binding_syntax(self, name: &str) -> Option<&'a Syntax> {
        let mut current = self.locals;
        while let Some(frame) = current {
            let parameter = frame.rule.signature.parameters.iter().find(|p| p.name == name);
            let local = self.defaults.is_none_or(|defaults| !std::ptr::eq(defaults, frame))
                && frame.values.contains_key(name);
            if parameter.is_some() || local {
                return parameter.map(|parameter| &parameter.syntax);
            }
            current = frame.parent;
        }
        None
    }

    /// An `<if-condition>`: `else`, or a boolean expression (`not`,
    /// `and`, `or`, parentheses) of `style()`, `media()` and `supports()`
    /// tests. `None` when it is malformed.
    fn condition(self, condition: &[Token], vars: &'a Vars, depth: u32) -> Option<bool> {
        let condition = trim(condition);
        if matches!(condition, [Token::Ident(word)] if word.eq_ignore_ascii_case("else")) {
            return Some(true);
        }
        boolean(condition, &|test: &[Token]| self.if_test(test, vars, depth), true)
    }

    fn if_test(self, test: &[Token], vars: &'a Vars, depth: u32) -> Option<bool> {
        // (Anything else is an unknown test: false.)
        let [Token::Function(name), tail @ ..] = test else {
            return matches!(test, [Token::Ident(_)]).then_some(false);
        };
        let (body, rest) = function_contents(tail)?;
        if !trim(rest).is_empty() { return None; }
        if name.eq_ignore_ascii_case("media") {
            // (A lone media feature may be written without parentheses.)
            let body = trim(body);
            let bare = matches!(body.first(), Some(Token::Ident(_))) && body.iter().any(|t| matches!(t, Token::Colon | Token::Delim('<' | '>' | '=')));
            if bare {
                let wrapped: Vec<Token> = std::iter::once(Token::OpenParen).chain(body.iter().cloned()).chain([Token::CloseParen]).collect();
                return Some(rabbithole_css::parse_media_tokens(&wrapped).evaluate(self.site.env));
            }
            return Some(rabbithole_css::parse_media_tokens(body).evaluate(self.site.env));
        }
        if name.eq_ignore_ascii_case("supports") {
            return Some(rabbithole_css::supports::evaluate_script_condition(body));
        }
        if !name.eq_ignore_ascii_case("style") {
            return Some(false);
        }
        // A query that is not understood, or whose value cannot be
        // substituted, is false. (A cycle through the property being
        // computed is flagged on its resolution, which then fails.)
        Some(self.style_query(trim(body), vars, depth).unwrap_or(false))
    }

    /// What a CSS-wide keyword stands for as the value of `name` on this
    /// element; `None` is the guaranteed-invalid value.
    fn keyword_value(self, name: &str, keyword: &str) -> Option<Vec<Token>> {
        let registered = crate::registered::lookup(name);
        let initial = || registered.as_ref().and_then(|r| r.initial.as_deref().map(<[Token]>::to_vec));
        let inherits = registered.as_ref().is_none_or(|r| r.inherits);
        match keyword {
            "inherit" => {}
            "unset" if inherits => {}
            "initial" | "unset" => return initial(),
            _ => return None,
        }
        let site = self.site;
        let parent = if self.pseudo { Some(site.node) } else { site.doc.parent(site.node) };
        match parent.zip(site.styles).and_then(|(parent, styles)| styles.custom_property(parent, name)) {
            Some(value) => value,
            None => initial(),
        }
    }

    /// A style query: one feature, or a boolean expression of
    /// parenthesized ones.
    fn style_query(self, body: &[Token], vars: &'a Vars, depth: u32) -> Option<bool> {
        if let Some(v) = self.style_feature(body, vars, depth) {
            return Some(v);
        }
        boolean(body, &|inner: &[Token]| self.style_feature(trim(inner), vars, depth), false)
    }

    /// `--name`, `--name: value` or a range (`--x > 3px`, `1em < 2em`).
    fn style_feature(self, body: &[Token], vars: &'a Vars, depth: u32) -> Option<bool> {
        if let [Token::Ident(name)] = body {
            return name.starts_with("--").then(|| self.variable(name, vars, depth + 1).is_some());
        }
        let mut nesting = 0i32;
        let comparison = body.iter().any(|t| {
            match t {
                Token::Function(_) | Token::OpenParen => nesting += 1,
                Token::CloseParen => nesting -= 1,
                _ => {}
            }
            nesting == 0 && matches!(t, Token::Delim('<' | '>' | '='))
        });
        if comparison && !body.iter().any(|t| *t == Token::Colon) {
            return Some(self.range(body, vars, depth).unwrap_or(false));
        }
        let (name, value) = split_at_first(body, &Token::Colon)?;
        let [Token::Ident(name)] = trim(name) else { return None };
        if !name.starts_with("--") { return Some(false); }
        let mut actual = self.variable(name, vars, depth + 1);
        let registered = crate::registered::lookup(name);
        if self.locals.is_none() {
            actual = match actual.as_deref().and_then(wide_keyword) {
                Some(keyword) => self.keyword_value(name, keyword),
                // (A registered property always has a value.)
                None => actual.or_else(|| registered.as_ref().filter(|_| vars.get(name).is_none()).and_then(|r| r.initial.as_deref().map(<[Token]>::to_vec))),
            };
        }
        let Some(specified) = substitute_value(value, vars, depth + 1, Some(self)) else { return Some(false) };
        let expected = match wide_keyword(&specified) {
            Some(keyword @ ("initial" | "inherit" | "unset")) if self.locals.is_none() => self.keyword_value(name, keyword),
            Some("initial") => match self.locals.and_then(|frame| {
                let i = frame.rule.signature.parameters.iter().position(|p| p.name == *name)?;
                Some((frame, i))
            }) {
                Some((frame, i)) => self.parameter(frame, i, vars, depth + 1),
                None => registered.as_ref().and_then(|r| r.initial.as_deref().map(<[Token]>::to_vec)),
            },
            Some("inherit" | "unset") => {
                let outside = Self { locals: self.locals.and_then(|frame| frame.parent), defaults: None, ..self };
                outside.variable(name, vars, depth + 1)
            }
            Some(_) => return Some(false),
            None => Some(specified),
        };
        Some(match (actual, expected) {
            (None, None) => true,
            (Some(actual), Some(expected)) => {
                let syntax = self.binding_syntax(name).or(registered.as_ref().map(|r| &r.syntax));
                if syntax.and_then(Syntax::single_type) == Some("color") {
                    let color = |value: &[Token]| crate::color_model::resolve_tokens(trim(value)).map(|(_, color)| color);
                    color(&actual).zip(color(&expected)).is_some_and(|(actual, expected)| actual == expected)
                } else {
                    let compute = |v: Vec<Token>| -> Option<Vec<Token>> {
                        match (self.binding_syntax(name), &registered) {
                            (Some(syntax), _) => compute_value(syntax, v),
                            (None, Some(r)) => crate::registered::compute(&r.syntax, &v, &crate::values::calc_context()),
                            (None, None) => Some(v),
                        }
                    };
                    let actual = if registered.is_some() && self.binding_syntax(name).is_none() { compute(actual) } else { Some(actual) };
                    match (actual, compute(expected)) {
                        (Some(a), Some(e)) => a.iter().filter(|t| **t != Token::Whitespace).eq(e.iter().filter(|t| **t != Token::Whitespace)),
                        _ => false,
                    }
                }
            }
            _ => false,
        })
    }

    /// A range query: two or three operands (custom properties or
    /// numeric values) compared with `<`, `<=`, `>`, `>=` or `=`.
    fn range(self, body: &[Token], vars: &'a Vars, depth: u32) -> Option<bool> {
        let mut operands: Vec<&[Token]> = Vec::new();
        let mut ops: Vec<&str> = Vec::new();
        let mut start = 0;
        let mut i = 0;
        let mut nesting = 0i32;
        while i < body.len() {
            match &body[i] {
                Token::Function(_) | Token::OpenParen => nesting += 1,
                Token::CloseParen => nesting -= 1,
                Token::Delim(c @ ('<' | '>' | '=')) if nesting == 0 => {
                    operands.push(trim(&body[start..i]));
                    let eq = *c != '=' && matches!(body.get(i + 1), Some(Token::Delim('=')));
                    ops.push(match (c, eq) {
                        ('<', true) => "<=",
                        ('>', true) => ">=",
                        ('<', false) => "<",
                        ('>', false) => ">",
                        _ => "=",
                    });
                    i += if eq { 2 } else { 1 };
                    start = i;
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
        operands.push(trim(&body[start..]));
        if operands.len() < 2 || operands.len() > 3 || operands.iter().any(|o| o.is_empty()) {
            return None;
        }
        let mut index = self.draw_base;
        let values: Vec<(f64, crate::color_calc::Ty)> = operands.iter().map(|o| self.range_value(o, vars, depth, &mut index)).collect::<Option<_>>()?;
        let zero_number = |v: &(f64, crate::color_calc::Ty)| v.1 == crate::color_calc::Ty::NUMBER && v.0 == 0.0;
        let mut result = true;
        for (k, op) in ops.iter().enumerate() {
            let (a, b) = (values[k], values[k + 1]);
            // (A bare 0 compares with a length.)
            let same = a.1 == b.1 || ((zero_number(&a) || zero_number(&b)) && (a.1 == crate::color_calc::Ty::LENGTH || b.1 == crate::color_calc::Ty::LENGTH));
            if !same {
                return Some(false);
            }
            result &= match *op {
                "<" => a.0 < b.0,
                "<=" => a.0 <= b.0,
                ">" => a.0 > b.0,
                ">=" => a.0 >= b.0,
                _ => a.0 == b.0,
            };
        }
        Some(result)
    }

    fn range_value(self, operand: &[Token], vars: &'a Vars, depth: u32, index: &mut usize) -> Option<(f64, crate::color_calc::Ty)> {
        let tokens = match operand {
            [Token::Ident(name)] if name.starts_with("--") => self.variable(name, vars, depth + 1)?,
            _ => substitute_value(operand, vars, depth + 1, Some(self))?,
        };
        let tokens = self.numbers_from(tokens, index, 0)?;
        let tokens = trim(&tokens);
        let mut wrapped = vec![Token::Function("calc".into())];
        wrapped.extend_from_slice(tokens);
        wrapped.push(Token::CloseParen);
        let node = crate::color_calc::parse_tree(&wrapped)?;
        let ty = node.ty_with(crate::color_calc::Ty::PERCENT)?;
        if !ty.is_base() {
            return None;
        }
        Some((node.eval(&|_| None, &crate::values::calc_relative_px)?, ty))
    }

    pub(super) fn call(self, name: &str, position: usize, args: &[Token], vars: &'a Vars, depth: u32) -> Option<Vec<Token>> {
        let (scope, rule) = self.site.find(self.scope, name)?;
        let args = arguments(args);
        let parameters = &rule.signature.parameters;
        if args.len() > parameters.len() || args.iter().any(|arg| arg.is_empty()) || parameters[args.len()..].iter().any(|p| p.default.is_none()) {
            return None;
        }
        // Arguments are evaluated in the calling frame. A failure is an
        // invalid argument binding, which the callee can default or fall back from.
        // A typed argument or result belongs to this invocation's
        // hypothetical element, independently of other calls on the node.
        let invocation = Self { path: self.site.doc.style_sample((self.path, self.property, name, position)).to_bits(), ..self };
        let arguments = parameters.iter().enumerate().map(|(index, param)| {
            let value = substitute_value(unbrace(args.get(index)?), vars, depth + 1, Some(self))?;
            invocation.typed(name, &param.name, &param.syntax, value)
        }).collect();
        let resolution = self.begin(Context::Function(rule))?;
        let mut values = BTreeMap::new();
        self.site.collect(&rule.body, &mut values, self.pseudo);
        let result = *values.get("result")?;
        let frame = Call { rule, scope, path: invocation.path, values, arguments, parent: self.locals };
        let next = FunctionEvaluation { scope, locals: Some(&frame), resolving: Some(&resolution), ..invocation };
        // Defaults and winning locals are computed even when result does not
        // read them. A local cycle alone leaves the function's result usable.
        for (index, supplied) in frame.arguments.iter().enumerate() {
            if supplied.is_none() {
                let _ = next.parameter(&frame, index, vars, depth + 1);
            }
        }
        for name in frame.values.keys().filter(|name| name.starts_with("--")) {
            let _ = next.variable(name, vars, depth + 1);
        }
        if resolution.cyclic.get() { return None; }
        let result = substitute_value(result, vars, depth + 1, Some(next))?;
        if resolution.cyclic.get() { return None; }
        next.typed(name, "result", &rule.signature.returns, result)
    }
}

fn compute_value(syntax: &Syntax, mut value: Vec<Token>) -> Option<Vec<Token>> {
    if !syntax.matches(&value) {
        return None;
    }
    let tokens = trim(&value);
    let kind = syntax.single_type();
    match kind {
        Some("color") => { parse_color_component(tokens)?; }
        Some("number" | "integer") => {
            let n = number_f64(tokens)?;
            value = vec![Token::computed_number(if kind == Some("integer") { (n + 0.5).floor() } else { n })];
        }
        Some("angle") => {
            let degrees = crate::props::angle(tokens)?.to_degrees();
            value = vec![Token::Dimension(degrees, "deg".into())];
        }
        Some("time") => {
            let seconds = |token: &Token| match token {
                Token::Dimension(time, unit) if unit.eq_ignore_ascii_case("ms") => Some(*time / 1000.0),
                Token::Dimension(time, unit) if unit.eq_ignore_ascii_case("s") => Some(*time),
                _ => None,
            };
            let seconds = match tokens {
                [token] => seconds(token),
                _ => crate::props::math_value(tokens, &seconds),
            }?;
            value = vec![Token::Dimension(seconds, "s".into())];
        }
        Some("length" | "length-percentage" | "percentage") if matches!(tokens.first(), Some(Token::Function(_))) => {
            let length = parse_length(tokens)?;
            if kind == Some("length") && tokens.iter().any(|t| matches!(t, Token::Percentage(_))) {
                return None;
            }
            if kind == Some("percentage") && tokens.iter().any(|t| matches!(t, Token::Dimension(..))) {
                return None;
            }
            match length {
                LengthValue::Px(px) => value = vec![Token::Dimension(px, "px".into())],
                LengthValue::Calc(lin) if lin.is_number => return None,
                LengthValue::Calc(lin) if kind == Some("percentage") => value = vec![Token::Percentage(lin.percent)],
                LengthValue::Calc(lin) if pure_pixels(&lin) => value = vec![Token::Dimension(lin.px, "px".into())],
                _ => {}
            }
        }
        _ => {}
    }
    Some(value)
}

fn pure_pixels(lin: &Lin) -> bool {
    !lin.is_number && [lin.em, lin.rem, lin.percent, lin.vw, lin.vh, lin.vmin, lin.vmax, lin.ch, lin.ex, lin.ic, lin.lh]
        .into_iter().all(|part| part == 0.0)
}

/// A boolean expression over `leaf` tests: `not X`, `X and Y ...`,
/// `X or Y ...`, with parenthesized sub-expressions. `None` when it is
/// malformed (or a leaf is). Leaves are in parentheses unless `bare`.
fn boolean(tokens: &[Token], leaf: &dyn Fn(&[Token]) -> Option<bool>, bare: bool) -> Option<bool> {
    let comps = crate::values::components(tokens);
    let operand = |c: &[Token]| -> Option<bool> {
        match c {
            [Token::OpenParen, inner @ .., Token::CloseParen] => boolean(trim(inner), leaf, bare).or_else(|| leaf(trim(inner))),
            _ if bare => leaf(c),
            _ => None,
        }
    };
    match comps.as_slice() {
        [] => None,
        [one] => operand(one),
        [not, x] if crate::values::is_ident(not, "not") => operand(x).map(|v| !v),
        _ => {
            if comps.len() % 2 == 0 {
                return None;
            }
            let op = crate::values::ident(comps[1])?;
            if op != "and" && op != "or" {
                return None;
            }
            let mut result = operand(comps[0])?;
            for pair in comps[1..].chunks(2) {
                if crate::values::ident(pair[0]).as_deref() != Some(op.as_str()) {
                    return None;
                }
                let v = operand(pair[1])?;
                result = if op == "and" { result && v } else { result || v };
            }
            Some(result)
        }
    }
}
