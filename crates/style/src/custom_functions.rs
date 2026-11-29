//! Evaluation of parameterless CSS custom functions. A call has two
//! independent contexts: its lexical tree scope and its styled element.

use super::{substitute_value, MatchCtx, Matched, ScopeIndex, Vars};
use rabbithole_css::container::{self, StyleSource};
use rabbithole_css::{FunctionRule, FunctionStatement, MatchState, MediaEnv, Token};
use rabbithole_dom::{Document, NodeId};
use std::cell::Cell;
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(super) enum DeclarationTree {
    Element,
    Host,
    Part,
    Slotted,
}

pub(super) struct FunctionSite<'a> {
    doc: &'a Document,
    node: NodeId,
    scopes: &'a ScopeIndex,
    env: &'a MediaEnv,
    state: &'a MatchState,
    styles: Option<&'a dyn StyleSource>,
    element_scope: Option<NodeId>,
    budget: Cell<usize>,
}

impl<'a> FunctionSite<'a> {
    pub(super) fn new(doc: &'a Document, node: NodeId, cx: &'a MatchCtx<'_, '_, '_>) -> Self {
        Self {
            doc,
            node,
            scopes: cx.scopes,
            env: cx.env,
            state: cx.opts.state,
            styles: cx.style_source,
            element_scope: doc.containing_shadow_root(node),
            budget: Cell::new(65_536),
        }
    }

    fn parent_scope(&self, scope: NodeId) -> Option<NodeId> {
        self.doc
            .shadow_host(scope)
            .and_then(|host| self.doc.containing_shadow_root(host))
    }

    fn scope(&self, tree: DeclarationTree) -> Option<NodeId> {
        match tree {
            DeclarationTree::Element => self.element_scope,
            DeclarationTree::Host => self.doc.shadow_root(self.node),
            DeclarationTree::Part => self.element_scope.and_then(|root| self.parent_scope(root)),
            DeclarationTree::Slotted => self.doc
                .assigned_slot(self.node)
                .and_then(|slot| self.doc.containing_shadow_root(slot)),
        }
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
        FunctionEvaluation {
            site: self,
            scope: self.scope(tree),
            declarations,
            active: None,
            locals: None,
            pseudo,
        }
    }

    fn collect<'b>(
        &self,
        body: &'b [FunctionStatement],
        values: &mut HashMap<&'b str, &'b [Token]>,
        pseudo: bool,
    ) {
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
                    self.state, self.styles, self.env,
                ) => nested,
                _ => continue,
            };
            self.collect(nested, values, pseudo);
        }
    }
}

struct Call<'a> {
    rule: &'a FunctionRule,
    scope: Option<NodeId>,
    values: HashMap<&'a str, &'a [Token]>,
    caller: Option<&'a Call<'a>>,
    parent: Option<&'a Call<'a>>,
}

#[derive(Clone, Copy)]
pub(super) struct FunctionEvaluation<'a> {
    site: &'a FunctionSite<'a>,
    scope: Option<NodeId>,
    declarations: &'a [Matched<'a>],
    active: Option<&'a Call<'a>>,
    locals: Option<&'a Call<'a>>,
    pseudo: bool,
}

impl<'a> FunctionEvaluation<'a> {
    /// Bound expansion and branching even for acyclic call graphs.
    pub(super) fn charge(self, amount: usize) -> Option<()> {
        let budget = &self.site.budget;
        budget.set(budget.get().checked_sub(amount)?);
        Some(())
    }

    pub(super) fn variable(self, name: &str, vars: &'a Vars) -> Option<(&'a [Token], Self)> {
        let mut current = self.locals;
        while let Some(frame) = current {
            current = frame.parent;
            if let Some(value) = frame.values.get(name) {
                if let [Token::Ident(keyword)] = *value {
                    if keyword.eq_ignore_ascii_case("inherit") {
                        continue;
                    }
                    if matches!(keyword.to_ascii_lowercase().as_str(), "initial" | "unset" | "revert" | "revert-layer") {
                        return None;
                    }
                }
                return Some((value, Self { scope: frame.scope, locals: Some(frame), ..self }));
            }
        }
        let value = vars.get(name)?;
        let scope = self.declarations
            .iter()
            .rev()
            .find(|m| m.decl.name == name)
            .map_or(self.scope, |m| self.site.scope(m.tree));
        Some((value, Self { scope, locals: None, ..self }))
    }

    pub(super) fn call(self, name: &str, vars: &Vars, depth: u32) -> Option<Vec<Token>> {
        let (scope, rule) = self.site.find(self.scope, name)?;
        let mut current = self.active;
        while let Some(frame) = current {
            if scope == frame.scope && std::ptr::eq(rule, frame.rule) {
                return None;
            }
            current = frame.caller;
        }
        let mut values = HashMap::new();
        self.site.collect(&rule.body, &mut values, self.pseudo);
        let result = *values.get("result")?;
        let frame = Call { rule, scope, values, caller: self.active, parent: self.locals };
        let next = FunctionEvaluation { scope, active: Some(&frame), locals: Some(&frame), ..self };
        substitute_value(result, vars, depth + 1, Some(next))
    }
}
