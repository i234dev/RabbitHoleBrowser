//! The cascade: rule matching (with an index on the rightmost compound),
//! ordering by importance/origin/specificity/order, custom properties,
//! presentational attributes, and per-property value application.

use crate::computed::*;
use crate::props::{self, ApplyCtx};
use crate::values::{self, ColorValue, LengthContext};
use crate::{FontFace, FontSource, MediaEnv, StyleOptions, StyledTree, Stylesheet};
use rabbithole_css::selector::{Compound, MatchState, Pseudo, Selector, SelectorMatcher, Specificity};
use rabbithole_css::selector::{is_host_selector, is_part_selector, is_slotted_selector, matches_part, matches_slotted};
use rabbithole_css::{declaration_uses_attr as uses_attr, parse_declaration_list, parse_declaration_list_in, parse_stylesheet, rollback_keyword, value_uses_custom_function as has_call, Declaration, FunctionRule, PseudoElement, Rollback, Rule, StyleRule, Token};
use rabbithole_dom::{Document, NodeId};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

#[path = "editing_origin.rs"]
pub(crate) mod editing_origin;
#[path = "custom_functions.rs"]
mod custom_functions;
#[path = "attr_origin.rs"]
mod attr_origin;
#[path = "font_cycles.rs"]
mod font_cycles;

use custom_functions::{slots_of, DeclarationTree, FunctionEvaluation, FunctionSite};

fn ua_sheet() -> &'static Stylesheet {
    static UA: OnceLock<Stylesheet> = OnceLock::new();
    UA.get_or_init(|| parse_stylesheet(crate::ua::UA_CSS))
}

/// Origin/importance rank. Higher wins. `Shadow*` are author rules of a
/// shadow tree applied to its host (`:host`) or to slotted elements
/// (`::slotted`): the inner tree context loses to the outer one for normal
/// declarations and wins for `!important` ones (CSS Cascade 4 §6.1).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Rank {
    UaNormal = 0,
    ShadowNormal = 1,
    AuthorNormal = 2,
    /// `::part()` rules of the host's tree, the outer context of the
    /// part's own rules: they win over them, unless both are important.
    PartNormal = 3,
    PartImportant = 4,
    AuthorImportant = 5,
    ShadowImportant = 6,
    UaImportant = 7,
}

impl Rank {
    /// The rank of an `!important` declaration of the same origin and tree.
    fn important(self, important: bool) -> Rank {
        match self {
            _ if !important => self,
            Rank::UaNormal => Rank::UaImportant,
            Rank::ShadowNormal => Rank::ShadowImportant,
            Rank::AuthorNormal => Rank::AuthorImportant,
            Rank::PartNormal => Rank::PartImportant,
            other => other,
        }
    }
}

/// One selector of a parsed rule's list, shared with the sheet instead of
/// cloned.
pub(crate) struct SharedSelector {
    /// Keeps the list alive; the list is never mutated while shared.
    list: std::sync::Arc<Vec<Selector>>,
    /// Points into `list`'s buffer (one indirection less than indexing).
    selector: std::ptr::NonNull<Selector>,
}

// SAFETY: `selector` points into the heap buffer of the immutable `Vec`
// that `list` shares; `Selector` is `Send + Sync`.
unsafe impl Send for SharedSelector {}
unsafe impl Sync for SharedSelector {}

// The `unsafe impl`s above rest on `Selector` itself being thread-safe: fail
// to compile if a later change to `Selector` makes it otherwise.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Selector>();
};

impl SharedSelector {
    fn new(list: &std::sync::Arc<Vec<Selector>>, idx: usize) -> Self {
        let selector = std::ptr::NonNull::from(&list[idx]);
        SharedSelector { list: list.clone(), selector }
    }
    pub(crate) fn list(&self) -> &std::sync::Arc<Vec<Selector>> { &self.list }
}

impl std::ops::Deref for SharedSelector {
    type Target = Selector;
    fn deref(&self) -> &Selector {
        // SAFETY: see the `Send`/`Sync` note; `list` outlives `self`.
        unsafe { self.selector.as_ref() }
    }
}

pub(crate) struct IndexedRule {
    pub(crate) is_ua: bool,
    quirks_only: bool,
    pub(crate) selector: SharedSelector,
    pub(crate) specificity: Specificity,
    pub(crate) decls: std::sync::Arc<[Declaration]>,
    /// Base URL of the sheet the rule came from.
    pub(crate) base: Option<Rc<str>>,
    /// Bloom-filter hashes of compounds that must match ancestors of the
    /// subject (0 = unused slot); see [`crate::restyle::AncestorBloom`].
    pub(crate) ancestor_hashes: [u32; 4],
    /// Cascade layer rank (0 = unlayered; layers by first appearance).
    pub(crate) layer: u32,
    /// Enclosing `@container` queries.
    pub(crate) container: Option<std::sync::Arc<Vec<rabbithole_css::container::ContainerQuery>>>,
    pub(crate) scopes: Option<std::sync::Arc<Vec<rabbithole_css::StyleScope>>>,
    /// What an `@scope` without a root scopes to (see `Stylesheet::implicit_scope`).
    pub(crate) implicit_scope: Option<NodeId>,
    /// Some declaration uses `attr()` (resolved per element: the rule's
    /// styles cannot be shared between elements).
    pub(crate) uses_attr: bool,
    /// Some declaration is `revert` / `revert-layer`.
    pub(crate) uses_rollback: bool,
    uses_custom_function: bool,
    /// A rule of the user's ([`rabbithole_css::RULE_USER_HIDES`]).
    user_hides: bool,
    /// Inside `@starting-style`: matches only while [`with_starting_rules`].
    pub(crate) starting: bool,
}

rabbithole_tls::thread_local! {
    static STARTING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` with the `@starting-style` rules in the cascade.
pub(crate) fn with_starting_rules<R>(f: impl FnOnce() -> R) -> R {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            STARTING.set(false);
        }
    }
    STARTING.set(true);
    let _restore = Restore;
    f()
}

impl IndexedRule {
    fn scoped_state(&self, doc: &Document, node: NodeId, state: &MatchState) -> Option<(Option<MatchState>, u32)> {
        if self.starting && !STARTING.get() {
            return None;
        }
        let Some(scopes) = &self.scopes else { return Some((None, u32::MAX)) };
        let parent = |node| doc.parent(node).filter(|&p| doc.element(p).is_some() && !doc.is_shadow_root(p));
        let mut state = state.clone();
        let mut root = None;
        let mut proximity = u32::MAX;
        for bounds in scopes.iter() {
            state.scope = root;
            let mut candidate = Some(node);
            let mut distance = 0;
            let mut chosen = None;
            while let Some(current) = candidate {
                let start_matches = bounds.start.as_ref().map_or_else(
                    || match (root, self.implicit_scope) {
                        (Some(root), _) => root == current,
                        (None, Some(implicit)) => {
                            // A `<style>` directly in a shadow root scopes to its host: the
                            // top of the shadow tree stands in for it.
                            implicit == current || (parent(current).is_none() && {
                                let top = doc.tree_root(current);
                                doc.is_shadow_root(top) && doc.shadow_host(top) == Some(implicit)
                            })
                        }
                        (None, None) => parent(current).is_none(),
                    },
                    |selectors| selectors.iter().any(|selector| rabbithole_css::matches_with(selector, doc, current, &state)),
                );
                if start_matches {
                    state.scope = Some(current);
                    let limited = bounds.end.as_ref().is_some_and(|limits| {
                        let mut inner = Some(node);
                        while let Some(element) = inner.filter(|&n| n != current) {
                            if limits.iter().any(|selector| rabbithole_css::matches_with(selector, doc, element, &state)) {
                                return true;
                            }
                            inner = parent(element);
                        }
                        false
                    });
                    if !limited {
                        chosen = Some(current);
                        proximity = distance;
                        break;
                    }
                    state.scope = root;
                }
                if Some(current) == root {
                    break;
                }
                candidate = parent(current);
                distance += 1;
            }
            root = Some(chosen?);
        }
        state.scope = root;
        Some((Some(state), proximity))
    }

    fn match_proximity<'a>(&'a self, doc: &Document, node: NodeId, cx: &MatchCtx<'a, '_, '_>) -> Option<u32> {
        if self.quirks_only && doc.quirks_mode != rabbithole_dom::QuirksMode::Quirks {
            return None;
        }
        if self.starting && !STARTING.get() {
            return None;
        }
        if self.scopes.is_none() {
            return (cx.matcher.matches(&self.selector, node) && self.container_matches(doc, node, cx)).then_some(u32::MAX);
        }
        let (scoped, proximity) = self.scoped_state(doc, node, cx.opts.state)?;
        (rabbithole_css::matches_with(&self.selector, doc, node, scoped.as_ref()?)
            && self.container_matches(doc, node, cx)).then_some(proximity)
    }

    /// The rule's container queries hold for `node`.
    #[inline]
    fn container_matches(&self, doc: &Document, node: NodeId, cx: &MatchCtx) -> bool {
        match &self.container {
            None => true,
            Some(q) => {
                let pseudo = self.selector.pseudo_element.is_some();
                if let Some(asked) = cx.own_asked.filter(|_| pseudo && (cx.opts.state.containers.contains_key(&node)
                    || q.iter().any(|q| q.uses_style() || q.clauses.iter().any(|c| c.name.is_some()))))
                {
                    asked.set(true);
                    return false;
                }
                rabbithole_css::container::matches(q, doc, node, pseudo, cx.opts.state, cx.style_source.map(|s| s as _), cx.env)
            }
        }
    }
}

pub(crate) type FxMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<FxHasher>>;

/// Rules bucketed by the key of their rightmost compound selector. Owns
/// copies of the active rules so it can be kept across restyles.
#[derive(Default)]
pub(crate) struct RuleIndex {
    pub(crate) rules: Vec<IndexedRule>,
    by_id: FxMap<String, Vec<usize>>,
    by_class: FxMap<String, Vec<usize>>,
    by_tag: FxMap<String, Vec<usize>>,
    /// Rightmost compound keyed only by an attribute selector.
    by_attr: FxMap<String, Vec<usize>>,
    universal: Vec<usize>,
    /// Otherwise universal rules whose subject has `:root`: only candidates
    /// for the root element. (Every page has the user-agent ones.)
    root: Vec<usize>,
    /// Otherwise universal rules whose subject needs a top-layer state
    /// (`:fullscreen`, `:popover-open`, `:modal`) or is a `::backdrop`, which
    /// only elements of the top layer have: only candidates while the
    /// document's top layer is not empty.
    top_layer: Vec<usize>,
    /// Rules whose subject is `:host...` (applied to the shadow host).
    host: Vec<usize>,
    /// `::slotted(...)` rules (applied to elements assigned to slots).
    slotted: Vec<usize>,
    /// `::part(...)` rules (applied to parts of shadow trees of hosts in
    /// this scope).
    pub(crate) part: Vec<usize>,
    /// Rules for carousel pseudo-elements (they are in the tables above too).
    carousel: Vec<usize>,
    functions: HashMap<String, (u32, std::sync::Arc<FunctionRule>)>,
}

impl RuleIndex {
    /// Bytes owned by the index itself (rule records, lookup tables); the
    /// selectors and declarations it points at belong to the sheets.
    fn own_bytes(&self) -> usize {
        use std::mem::size_of;
        let table = |m: &FxMap<String, Vec<usize>>| -> usize {
            m.capacity() * (size_of::<(String, Vec<usize>)>() + 1)
                + m.iter().map(|(k, v)| k.capacity() + v.capacity() * size_of::<usize>()).sum::<usize>()
        };
        self.rules.capacity() * size_of::<IndexedRule>()
            + table(&self.by_id) + table(&self.by_class) + table(&self.by_tag) + table(&self.by_attr)
            + (self.universal.capacity() + self.root.capacity() + self.top_layer.capacity() + self.host.capacity() + self.slotted.capacity() + self.part.capacity() + self.carousel.capacity()) * size_of::<usize>()
            + self.functions.capacity() * size_of::<(String, (u32, std::sync::Arc<FunctionRule>))>()
    }
}

/// What [`ScopeIndex::insert_doc_sheets`] changed.
pub(crate) struct InsertedSheets {
    /// The subject of every rule that went has one of these.
    pub(crate) removed: DocRuleFeatures,
    /// The rules that came.
    pub(crate) added: AddedRules,
    /// The new rules are `doc.rules[n..]` and the old ones kept their
    /// indices (`None`: the document index was built again).
    pub(crate) appended_from: Option<usize>,
    /// Names of `@keyframes` blocks that were added or removed.
    pub(crate) keyframes: Vec<String>,
}

/// Rules a document got since its last restyle: only the elements their selectors match now get
/// another style from them. (One they match later, after a change of the document or of the
/// state, is found like for any other rule.)
#[derive(Default)]
pub(crate) struct AddedRules {
    /// The declarations of each rule, which tell it in the index.
    decls: Vec<std::sync::Arc<[Declaration]>>,
    /// The subject of every one has one of these, unless `any`.
    features: DocRuleFeatures,
    any: bool,
}

impl AddedRules {
    pub(crate) fn is_empty(&self) -> bool {
        self.decls.is_empty()
    }

    pub(crate) fn extend(&mut self, other: AddedRules) {
        self.decls.extend(other.decls);
        self.any |= other.any;
        self.features.extend(other.features);
    }

    fn add(&mut self, style: &StyleRule) {
        self.decls.push(style.declarations.clone());
        self.any |= !style_rule_features(style, &mut self.features);
    }

    /// The elements of the document's tree some of the rules match.
    pub(crate) fn matched(&self, index: &RuleIndex, doc: &Document, state: &MatchState, out: &mut Vec<NodeId>) {
        let ptr = |d: &std::sync::Arc<[Declaration]>| std::sync::Arc::as_ptr(d) as *const Declaration as usize;
        let mine: HashSet<(usize, usize)> = self.decls.iter().map(|d| (ptr(d), d.len())).collect();
        let is_new: Vec<bool> = index.rules.iter().map(|r| !r.is_ua && mine.contains(&(ptr(&r.decls), r.decls.len()))).collect();
        let mut candidates = Vec::new();
        for n in doc.descendants(Document::ROOT) {
            let Some(el) = doc.element(n) else { continue };
            if !self.any && !self.features.may_match(el) {
                continue;
            }
            index.candidates(doc, n, &mut candidates);
            if candidates.iter().any(|&i| is_new[i] && rabbithole_css::matches_with(&index.rules[i].selector, doc, n, state)) {
                out.push(n);
            }
        }
    }
}

/// Does the rule style nothing but the elements of the document its selectors match (and their
/// pseudo-elements), wherever it stands among the layers?
fn plain_style_rule(style: &StyleRule) -> bool {
    style.layer.is_none() && style.scopes.is_none() && !style.selectors.iter().any(|sel|
        is_slotted_selector(sel) || is_part_selector(sel) || is_host_selector(sel) || rabbithole_css::selector::may_match_host(sel))
}

/// Add the features the subject of a [`plain_style_rule`] must have (one of them) to
/// `out`; false when it has no such feature.
fn style_rule_features(style: &StyleRule, out: &mut DocRuleFeatures) -> bool {
    for sel in style.selectors.iter() {
        let Some(keys) = sel.compounds.last().and_then(|compound| subject_cover(compound, 0)) else {
            return false;
        };
        for key in keys {
            match key {
                SubjectKey::Id(id) => out.ids.insert(id),
                SubjectKey::Class(class) => out.classes.insert(class),
                SubjectKey::Tag(tag) => out.tags.insert(tag.to_ascii_lowercase()),
                SubjectKey::Attr(attr) => out.attrs.insert(attr),
            };
        }
    }
    true
}

/// The features used to index the subjects of the new rules.
#[derive(Default)]
pub(crate) struct DocRuleFeatures {
    ids: HashSet<String>,
    classes: HashSet<String>,
    tags: HashSet<String>,
    attrs: HashSet<String>,
}

impl DocRuleFeatures {
    fn extend(&mut self, other: DocRuleFeatures) {
        self.ids.extend(other.ids);
        self.classes.extend(other.classes);
        self.tags.extend(other.tags);
        self.attrs.extend(other.attrs);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.classes.is_empty() && self.tags.is_empty() && self.attrs.is_empty()
    }

    /// Could a new rule be a cascade candidate for this element?
    pub(crate) fn may_match(&self, el: &rabbithole_dom::ElementData) -> bool {
        (!self.ids.is_empty() && el.id().is_some_and(|id| self.ids.contains(id)))
            || (!self.classes.is_empty()
                && el.attr("class").is_some_and(|classes| classes.split_ascii_whitespace().any(|class| self.classes.contains(class))))
            || (!self.tags.is_empty()
                && if el.tag.bytes().any(|b| b.is_ascii_uppercase()) {
                    self.tags.contains(&el.tag.to_ascii_lowercase())
                } else {
                    self.tags.contains(&el.tag)
                })
            || (!self.attrs.is_empty() && el.attrs.iter().any(|(name, _)| self.attrs.contains(name)))
    }
}

/// Every matching subject must have at least one of these keys. A missing
/// cover means the universal bucket is required; never intersect alternatives
/// in :is()/nesting lists or borrow features from their ancestor compounds.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum SubjectKey { Id(String), Class(String), Tag(String), Attr(String) }

fn subject_cover(c: &Compound, depth: usize) -> Option<Vec<SubjectKey>> {
    if let Some(id) = &c.id { return Some(vec![SubjectKey::Id(id.to_string())]); }
    // (Of several the last one, as a rule: `.button.active`.)
    if let Some(class) = c.classes.last() { return Some(vec![SubjectKey::Class(class.to_string())]); }
    if let Some(tag) = c.tag.as_ref().filter(|t| &***t != "*") { return Some(vec![SubjectKey::Tag(tag.to_string())]); }
    if let Some(attr) = c.attrs.first() {
        // Elements outside HTML documents match the name as written.
        let mut keys = vec![SubjectKey::Attr(attr.name.clone())];
        if let Some(exact) = &attr.exact_name { keys.push(SubjectKey::Attr(exact.to_string())); }
        return Some(keys);
    }
    if depth >= 32 { return None; }
    for pseudo in &c.pseudos {
        let list: &[Selector] = match pseudo {
            Pseudo::Nesting(list) => list,
            Pseudo::Is(list) | Pseudo::Where(list) => list,
            _ => continue,
        };
        let mut keys = Vec::new();
        let mut covered = true;
        for selector in list {
            if selector.pseudo_element.is_some() {
                if matches!(pseudo, Pseudo::Nesting(_)) { continue; }
                // Keep the current matching semantics for legacy :is/where
                // parser edge cases; this optimization must not change them.
                covered = false; break;
            }
            let Some(last) = selector.compounds.last() else { covered = false; break; };
            let Some(mut branch) = subject_cover(last, depth + 1) else { covered = false; break; };
            keys.append(&mut branch);
            if keys.len() > 256 { covered = false; break; }
        }
        if covered {
            keys.sort_unstable(); keys.dedup();
            return Some(keys);
        }
    }
    None
}

impl RuleIndex {
    fn add_functions(&mut self, functions: Vec<&std::sync::Arc<FunctionRule>>, layers: &HashMap<std::sync::Arc<str>, u32>, sheet: usize) {
        for function in functions {
            let rank = function.layer.as_ref().and_then(|l| layers.get(&layer_key(l, sheet)).copied()).unwrap_or(u32::MAX);
            let name = &function.signature.name;
            if self.functions.get(name).is_none_or(|(current, _)| rank >= *current) {
                self.functions.insert(name.clone(), (rank, function.clone()));
            }
        }
    }

    fn add_ua_rules(&mut self, rules: &[&StyleRule], env: &MediaEnv) {
        // StyleEngine can be created before the parser has determined the
        // document mode. Keep the same selector index and gate these rules
        // when matching, including in shadow trees.
        static QUIRKS: OnceLock<Stylesheet> = OnceLock::new();
        let layers = HashMap::new();
        self.add_sheet(rules.iter().map(|&r| (r, None)), true, &layers, 0, None);
        let start = self.rules.len();
        let mut extra = Vec::new();
        QUIRKS.get_or_init(|| parse_stylesheet(crate::ua::QUIRKS_CSS)).active_rules(env, &mut extra);
        self.add_sheet(extra.into_iter().map(|r| (r, None)), true, &layers, 0, None);
        for rule in &mut self.rules[start..] {
            rule.quirks_only = true;
        }
    }

    fn add_sheet<'a>(&mut self, rules: impl IntoIterator<Item = (&'a StyleRule, Option<&'a str>)>, is_ua: bool, layers: &HashMap<std::sync::Arc<str>, u32>, sheet: usize, implicit_scope: Option<NodeId>) {
        let mut base: Option<Rc<str>> = None;
        for (rule, source) in rules {
            if base.as_deref() != source {
                base = source.map(Rc::from);
            }
            let layer = rule.layer.as_ref().and_then(|l| layers.get(&layer_key(l, sheet)).copied()).unwrap_or(0);
            let decls = rule.declarations.clone();
            let uses_attr = rule.flags & rabbithole_css::RULE_USES_ATTR != 0;
            let uses_rollback = rule.flags & rabbithole_css::RULE_USES_ROLLBACK != 0;
            let uses_custom_function = rule.flags & rabbithole_css::RULE_USES_CUSTOM_FUNCTION != 0;
            for (sel_idx, sel) in rule.selectors.iter().enumerate() {
                let idx = self.rules.len();
                self.rules.push(IndexedRule {
                    is_ua,
                    quirks_only: false,
                    starting: rule.flags & rabbithole_css::RULE_STARTING_STYLE != 0,
                    selector: SharedSelector::new(&rule.selectors, sel_idx),
                    specificity: sel.specificity(),
                    decls: decls.clone(),
                    base: base.clone(),
                    ancestor_hashes: crate::restyle::ancestor_hashes(sel),
                    layer,
                    container: rule.container.clone(),
                    scopes: rule.scopes.clone(),
                    implicit_scope,
                    uses_attr,
                    uses_rollback,
                    uses_custom_function,
                    user_hides: rule.flags & rabbithole_css::RULE_USER_HIDES != 0,
                });
                if is_slotted_selector(sel) {
                    self.slotted.push(idx);
                    continue;
                }
                if is_part_selector(sel) {
                    self.part.push(idx);
                    continue;
                }
                if is_host_selector(sel) {
                    self.host.push(idx);
                    continue;
                }
                if rabbithole_css::selector::may_match_host(sel) {
                    self.host.push(idx);
                }
                if matches!(sel.pseudo_element, Some(PseudoElement::Carousel(_))) {
                    self.carousel.push(idx);
                }
                let last: &Compound = sel.compounds.last().expect("non-empty selector");
                if last.id.is_none() && last.classes.len() > 1 {
                    // The class the fewest rules are kept under so far: pages with a class per
                    // declaration write them all as `.dir.one`, `.dir.two`..., and each element
                    // with the common class was checked against thousands of rules.
                    let kept = |c: &str| self.by_class.get(c).map_or(0, |v| v.len());
                    let class = last.classes.iter().rev().min_by_key(|c| kept(c)).expect("several classes").to_string();
                    self.by_class.entry(class).or_default().push(idx);
                } else if let Some(keys) = subject_cover(last, 0) {
                    for key in keys {
                        match key {
                            SubjectKey::Id(id) => self.by_id.entry(id).or_default().push(idx),
                            SubjectKey::Class(class) => self.by_class.entry(class).or_default().push(idx),
                            SubjectKey::Tag(mut tag) => {
                                tag.make_ascii_lowercase();
                                self.by_tag.entry(tag).or_default().push(idx);
                            }
                            SubjectKey::Attr(attr) => self.by_attr.entry(attr).or_default().push(idx),
                        }
                    }
                } else if last.pseudos.iter().any(|p| matches!(p, Pseudo::Root)) {
                    self.root.push(idx);
                } else if sel.pseudo_element == Some(PseudoElement::Backdrop) || last.pseudos.iter().any(|p| matches!(p, Pseudo::Fullscreen | Pseudo::PopoverOpen | Pseudo::Modal)) {
                    self.top_layer.push(idx);
                } else { self.universal.push(idx); }
            }
        }
    }

    /// Candidate rule indices for an element, sorted ascending (= source order).
    pub(crate) fn candidates(&self, doc: &Document, node: NodeId, out: &mut Vec<usize>) {
        #[cfg(test)]
        RULE_LISTS.with(|n| n.set(n.get() + 1));
        out.clear();
        let el = match doc.element(node) {
            Some(e) => e,
            None => return,
        };
        out.extend_from_slice(&self.universal);
        // (What `:root` matches.)
        if !self.root.is_empty() && doc.parent(node).is_some_and(|p| matches!(doc.node(p).data, rabbithole_dom::NodeData::Document)) {
            out.extend_from_slice(&self.root);
        }
        if !doc.top_layer.is_empty() { out.extend_from_slice(&self.top_layer); }
        // The selector matcher compares SVG/XML local names without ASCII
        // case; parent-derived tag covers must use the same lookup semantics.
        let folded;
        let tag = if el.tag.bytes().any(|b| b.is_ascii_uppercase()) {
            folded = el.tag.to_ascii_lowercase(); folded.as_str()
        } else { el.tag.as_str() };
        if let Some(v) = self.by_tag.get(tag) { out.extend_from_slice(v); }
        if let Some(id) = el.id() {
            if let Some(v) = self.by_id.get(id) {
                out.extend_from_slice(v);
            }
        }
        if let Some(classes) = el.attr("class") {
            for c in classes.split_ascii_whitespace() {
                if let Some(v) = self.by_class.get(c) {
                    out.extend_from_slice(v);
                }
            }
        }
        if !self.by_attr.is_empty() {
            for (name, _) in &el.attrs {
                if let Some(v) = self.by_attr.get(name) {
                    out.extend_from_slice(v);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }
}

#[cfg(test)]
rabbithole_tls::thread_local! {
    /// Lists of the rules for an element made on this thread.
    pub(crate) static RULE_LISTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A declaration that matched an element, with its cascade sort key.
#[derive(Clone, Copy)]
pub(crate) struct Matched<'a> {
    rank: Rank,
    specificity: Specificity,
    proximity: u32,
    order: u32,
    decl: &'a Declaration,
    base: Option<&'a str>,
    pseudo: Option<PseudoElement>,
    tree: DeclarationTree,
}

impl Matched<'_> {
    fn cascade_order(&self, other: &Matched) -> std::cmp::Ordering {
        // (Rules of several trees: the outer one is the context that wins,
        // before specificity.)
        self.rank.cmp(&other.rank)
            .then_with(|| if matches!(self.rank, Rank::ShadowNormal | Rank::PartNormal | Rank::PartImportant | Rank::ShadowImportant) {
                self.tree.context(self.rank).cmp(&other.tree.context(other.rank))
            } else { std::cmp::Ordering::Equal })
            .then_with(|| self.specificity.cmp(&other.specificity))
            .then_with(|| other.proximity.cmp(&self.proximity))
            .then_with(|| self.order.cmp(&other.order))
    }
}

pub(crate) use crate::vars::Vars;

/// Rule indices per tree scope: the document, and each shadow root (UA
/// rules + the sheets scoped to it). Shadow roots with the same sheets
/// share one index.
pub(crate) struct ScopeIndex {
    pub(crate) doc: RuleIndex,
    ua_only: RuleIndex,
    pub(crate) shadow: Vec<RuleIndex>,
    by_root: HashMap<NodeId, usize>,
    /// Source ids of the document-level sheets, in order (see
    /// [`Stylesheet::source_id`]).
    pub(crate) doc_sources: Vec<u64>,
    /// The rules and base URL of each of those sheets (what
    /// [`ScopeIndex::insert_doc_sheets`] compares a changed sheet with).
    doc_rules: Vec<(std::sync::Arc<Vec<Rule>>, Option<String>)>,
    /// Source ids of the sheets of each shadow root.
    pub(crate) root_sources: HashMap<NodeId, Vec<u64>>,
    /// Shadow group (by source ids) -> index into `shadow`.
    groups: HashMap<Vec<u64>, usize>,
    has_functions: bool,
    pub(crate) has_size_query_functions: bool,
    /// Some rule has an `@container` query that asks about styles.
    pub(crate) has_style_queries: bool,
    /// Some rule is inside `@starting-style`.
    pub(crate) has_starting_rules: bool,
    /// The custom properties the `@container` queries name.
    pub(crate) query_names: crate::vars::Names,
    /// Some rule has an `@container` query.
    pub(crate) has_container_queries: bool,
    /// Some rule styles a carousel pseudo-element.
    pub(crate) has_carousel: bool,
    /// Registered custom properties of the document-level `@property` rules.
    pub(crate) registrations: crate::registered::Registry,
}

impl ScopeIndex {
    /// Rule records and tables of every index, and a visit of the shared
    /// selector list and declaration block of each indexed rule.
    pub(crate) fn memory(&self, visit: &mut dyn FnMut(&std::sync::Arc<Vec<Selector>>, &std::sync::Arc<[Declaration]>)) -> (usize, usize) {
        let (mut rules, mut bytes) = (0, 0);
        for ix in std::iter::once(&self.doc).chain(std::iter::once(&self.ua_only)).chain(self.shadow.iter()) {
            rules += ix.rules.len();
            bytes += ix.own_bytes();
            for r in &ix.rules {
                visit(r.selector.list(), &r.decls);
            }
        }
        bytes += self.by_root.capacity() * (std::mem::size_of::<(NodeId, usize)>() + 1);
        (rules, bytes)
    }

    /// Index the document-level sheets of `author` (plus the UA sheet) for
    /// `env`: the rule index and the source ids of the sheets in order.
    fn build_doc(author: &[Stylesheet], env: &MediaEnv, ua_rules: &[&StyleRule]) -> (RuleIndex, Vec<u64>, Vec<(std::sync::Arc<Vec<Rule>>, Option<String>)>) {
        // Layer order: first appearance in document order, nested layers
        // before the rules of the layer that holds them.
        let mut appearance: Vec<std::sync::Arc<str>> = Vec::new();
        for sheet in author.iter().filter(|s| s.shadow_scopes.is_empty()) {
            let mut rules = Vec::new();
            sheet.active_rules(env, &mut rules);
            for r in rules {
                if let Some(l) = &r.layer {
                    appearance.push(layer_key(l, sheet_no(author, sheet)));
                }
            }
        }
        let layers = rabbithole_css::rank_layers(appearance);
        let mut doc = RuleIndex::default();
        doc.add_ua_rules(ua_rules, env);
        let mut doc_sources = Vec::new();
        let mut doc_rules = Vec::new();
        for sheet in author {
            if sheet.shadow_scopes.is_empty() {
                doc_rules.push((sheet.rules.clone(), sheet.base_url.clone()));
                let (rules, functions) = active_author_rules(sheet, env);
                doc.add_sheet(rules, false, &layers, sheet_no(author, sheet), sheet.implicit_scope);
                doc.add_functions(functions, &layers, sheet_no(author, sheet));
                doc_sources.push(sheet.source_id);
            }
        }
        (doc, doc_sources, doc_rules)
    }

    /// Index the UA sheet plus the active rules of `author` for `env`.
    pub(crate) fn build(author: &[Stylesheet], env: &MediaEnv) -> ScopeIndex {
        let mut ua_rules = Vec::new();
        ua_sheet().active_rules(env, &mut ua_rules);
        let (doc, doc_sources, doc_rules) = Self::build_doc(author, env, &ua_rules);
        // Shadow trees without sheets of their own match only UA rules.
        let mut ua_only = RuleIndex::default();
        ua_only.add_ua_rules(&ua_rules, env);
        let mut ix = ScopeIndex { doc, ua_only, shadow: Vec::new(), by_root: HashMap::new(), doc_sources, doc_rules, root_sources: HashMap::new(), groups: HashMap::new(), has_functions: false, has_size_query_functions: false, has_starting_rules: false, has_style_queries: false, query_names: Default::default(), has_container_queries: false, has_carousel: false, registrations: crate::registered::build(author, env) };
        ix.rebuild_shadow(author, env);
        ix
    }

    /// Keep the index when the document sheets changed in ways whose effect
    /// is local: sheets were added, removed or replaced (a `<style>` whose
    /// text grew, a CSSOM edit, an adopted sheet) and the rules that differ
    /// between the old and the new sheets are plain style rules with
    /// identifiable subjects, `@font-face` / `@color-profile` rules (collected
    /// separately) or `@keyframes`. The common sheets keep their order.
    /// More general changes require a full restyle.
    pub(crate) fn insert_doc_sheets(&mut self, author: &[Stylesheet], env: &MediaEnv) -> Option<InsertedSheets> {
        let doc_sheets: Vec<&Stylesheet> = author.iter().filter(|s| s.shadow_scopes.is_empty()).collect();
        let new_sources: Vec<u64> = doc_sheets.iter().map(|s| s.source_id).collect();
        let mut seen = HashSet::new();
        if !new_sources.iter().all(|s| seen.insert(*s)) {
            return None;
        }
        let old_set: HashSet<u64> = self.doc_sources.iter().copied().collect();
        let old_common: Vec<u64> = self.doc_sources.iter().copied().filter(|s| seen.contains(s)).collect();
        let new_common: Vec<u64> = new_sources.iter().copied().filter(|s| old_set.contains(s)).collect();
        if old_common != new_common || self.doc_rules.len() != self.doc_sources.len() {
            return None;
        }

        fn keyframe_blocks(rules: &[Rule], visit: &mut dyn FnMut(&str, String)) {
            for rule in rules {
                match rule {
                    Rule::Keyframes { name, frames, .. } => visit(name, format!("{frames:?}")),
                    Rule::Media { rules, .. } | Rule::Supports { rules, .. } => keyframe_blocks(rules, visit),
                    _ => {}
                }
            }
        }
        type Flat<'a> = Vec<(&'a Rule, Option<&'a str>)>;
        fn flatten<'a>(rules: &'a [Rule], env: &MediaEnv, base: Option<&'a str>, out: &mut Flat<'a>) {
            for rule in rules {
                match rule {
                    Rule::Media { query, rules, import_base } if query.evaluate(env) => flatten(rules, env, import_base.as_deref().or(base), out),
                    Rule::Supports { matches: true, rules } => flatten(rules, env, base, out),
                    Rule::Media { .. } | Rule::Supports { .. } => {}
                    other => out.push((other, base)),
                }
            }
        }
        fn same_rule(a: &(&Rule, Option<&str>), b: &(&Rule, Option<&str>)) -> bool {
            if a.1 != b.1 {
                return false;
            }
            match (a.0, b.0) {
                (Rule::Style(x), Rule::Style(y)) => {
                    x.layer.is_none() && y.layer.is_none() && x.scopes.is_none() && y.scopes.is_none()
                        && x.flags == y.flags && x.selectors == y.selectors && x.declarations == y.declarations
                        && (x.container.is_none() && y.container.is_none() || format!("{:?}", x.container) == format!("{:?}", y.container))
                }
                (x, y) => std::mem::discriminant(x) == std::mem::discriminant(y) && format!("{x:?}") == format!("{y:?}"),
            }
        }

        // The rules that differ between the old and new sheets of each gap
        // between sheets both lists hold.
        let mut removed = DocRuleFeatures::default();
        let mut added = AddedRules::default();
        let mut keyframes: Vec<String> = Vec::new();
        let (mut oi, mut ni) = (0, 0);
        for boundary in old_common.iter().map(Some).chain(std::iter::once(None)) {
            let mut old_gap: Flat = Vec::new();
            let mut new_gap: Flat = Vec::new();
            let mut old_gap_rules: Vec<&[Rule]> = Vec::new();
            let mut new_gap_rules: Vec<&[Rule]> = Vec::new();
            while oi < self.doc_sources.len() && Some(&self.doc_sources[oi]) != boundary {
                let (rules, base) = &self.doc_rules[oi];
                flatten(rules, env, base.as_deref(), &mut old_gap);
                old_gap_rules.push(rules);
                oi += 1;
            }
            while ni < doc_sheets.len() && Some(&new_sources[ni]) != boundary {
                flatten(&doc_sheets[ni].rules, env, doc_sheets[ni].base_url.as_deref(), &mut new_gap);
                new_gap_rules.push(&doc_sheets[ni].rules);
                ni += 1;
            }
            if boundary.is_some() {
                oi += 1;
                ni += 1;
            }
            // `@keyframes` count wherever they are, inactive `@media` /
            // `@supports` groups included (see `Stylesheet::keyframes`): the
            // names whose blocks differ between the old and new sheets.
            let mut blocks: HashMap<(String, String), i32> = HashMap::new();
            for (list, sign) in [(&old_gap_rules, -1), (&new_gap_rules, 1)] {
                for rules in list {
                    keyframe_blocks(rules, &mut |name, frames| *blocks.entry((name.to_string(), frames)).or_insert(0) += sign);
                }
            }
            keyframes.extend(blocks.into_iter().filter(|(_, n)| *n != 0).map(|((name, _), _)| name));
            let prefix = old_gap.iter().zip(&new_gap).take_while(|(a, b)| same_rule(a, b)).count();
            let suffix = old_gap[prefix..].iter().rev().zip(new_gap[prefix..].iter().rev()).take_while(|(a, b)| same_rule(a, b)).count();
            let old_mid = &old_gap[prefix..old_gap.len() - suffix];
            let new_mid = &new_gap[prefix..new_gap.len() - suffix];
            for (rule, new) in old_mid.iter().map(|r| (r.0, false)).chain(new_mid.iter().map(|r| (r.0, true))) {
                match rule {
                    Rule::Style(style) if new && plain_style_rule(style) => added.add(style),
                    // (What a rule that went used to match is not known: its subjects' features are.)
                    Rule::Style(style) if !new && plain_style_rule(style) && style_rule_features(style, &mut removed) => {}
                    // Read again with the other auxiliary data of the sheets.
                    Rule::FontFace(_) | Rule::ColorProfile { .. } => {}
                    // (Their names are found below, inactive groups included.)
                    Rule::Keyframes { .. } => {}
                    // (Read into the sheet, or refused, before: nothing here looks at it.)
                    Rule::Import { layer: None, .. } => {}
                    rule => {
                        if crate::restyle::debug_enabled() {
                            eprintln!("[incr] sheets changed by a rule that restyles everything (new: {new}): {:.200}", format!("{rule:?}"));
                        }
                        return None;
                    }
                }
            }
        }

        if new_sources.starts_with(&self.doc_sources) && new_sources.len() > self.doc_sources.len() {
            let first_new = self.doc.rules.len();
            for sheet in doc_sheets.iter().skip(self.doc_sources.len()) {
                let (rules, _) = active_author_rules(sheet, env);
                self.doc.add_sheet(rules, false, &HashMap::new(), sheet_no(author, sheet), sheet.implicit_scope);
                self.doc_rules.push((sheet.rules.clone(), sheet.base_url.clone()));
            }
            self.doc_sources = new_sources;
            return Some(InsertedSheets { removed, added, appended_from: Some(first_new), keyframes });
        }

        let mut ua_rules = Vec::new();
        ua_sheet().active_rules(env, &mut ua_rules);
        (self.doc, self.doc_sources, self.doc_rules) = Self::build_doc(author, env, &ua_rules);
        Some(InsertedSheets { removed, added, appended_from: None, keyframes })
    }

    /// Re-index the shadow-root scoped sheets of `author` (the
    /// document-level sheets must be the ones the index was built with).
    /// Groups of sheets indexed before are reused; returns the indices of
    /// the groups that were added.
    pub(crate) fn rebuild_shadow(&mut self, author: &[Stylesheet], env: &MediaEnv) -> Vec<usize> {
        // The sheets of each root, in the order of that root: components that
        // share sheets need not have them in the same one.
        let mut per_root: std::collections::BTreeMap<NodeId, Vec<(usize, usize)>> = std::collections::BTreeMap::new();
        for (i, sheet) in author.iter().enumerate() {
            for (n, &r) in sheet.shadow_scopes.iter().enumerate() {
                per_root.entry(r).or_default().push((sheet.shadow_places.get(n).copied().unwrap_or(usize::MAX), i));
            }
        }
        let mut ua_rules = Vec::new();
        // Sheets without a known source cannot be told apart: key them by
        // position (such groups are never reused).
        let unknown = author.iter().any(|s| s.source_id == 0);
        if unknown {
            self.shadow.clear();
            self.groups.clear();
        }
        self.by_root.clear();
        self.root_sources.clear();
        let mut added = Vec::new();
        for (root, mut list) in per_root {
            list.sort_unstable();
            let list: Vec<usize> = list.into_iter().map(|(_, i)| i).collect();
            let key: Vec<u64> = list.iter().map(|&i| if unknown { i as u64 } else { author[i].source_id }).collect();
            let gi = match self.groups.get(&key) {
                Some(&g) => g,
                None => {
                    if ua_rules.is_empty() {
                        ua_sheet().active_rules(env, &mut ua_rules);
                    }
                    let mut ix = RuleIndex::default();
                    // Each shadow tree orders its own layers by first
                    // appearance in its sheets.
                    let mut appearance: Vec<std::sync::Arc<str>> = Vec::new();
                    let sheet_rules: Vec<_> = list
                        .iter()
                        .map(|&i| {
                            let (rules, functions) = active_author_rules(&author[i], env);
                            for (r, _) in &rules {
                                if let Some(l) = &r.layer {
                                    appearance.push(layer_key(l, i));
                                }
                            }
                            (rules, functions)
                        })
                        .collect();
                    let layers = rabbithole_css::rank_layers(appearance);
                    ix.add_ua_rules(&ua_rules, env);
                    for (&i, (rules, functions)) in list.iter().zip(sheet_rules) {
                        ix.add_sheet(rules, false, &layers, i, author[i].implicit_scope);
                        ix.add_functions(functions, &layers, i);
                    }
                    self.shadow.push(ix);
                    self.groups.insert(key.clone(), self.shadow.len() - 1);
                    added.push(self.shadow.len() - 1);
                    self.shadow.len() - 1
                }
            };
            self.by_root.insert(root, gi);
            self.root_sources.insert(root, key);
        }
        let scopes = || std::iter::once(&self.doc).chain(self.by_root.values().map(|&i| &self.shadow[i]));
        self.has_starting_rules = scopes().any(|index| index.rules.iter().any(|r| r.starting));
        self.has_style_queries = scopes().any(|index| index.rules.iter().any(|r| r.container.as_ref().is_some_and(|q| q.iter().any(|q| q.uses_style()))));
        let mut query_names = crate::vars::Names::default();
        for query in scopes().flat_map(|index| index.rules.iter()).filter_map(|r| r.container.as_ref()).flat_map(|q| q.iter()) {
            for text in query.clauses.iter().map(|c| c.query.as_str()).filter(|t| t.contains("--")) {
                if text.contains('\\') {
                    query_names = crate::vars::Names::ALL;
                }
                for (at, _) in text.match_indices("--") {
                    let end = text[at..].find(|c: char| c.is_ascii() && !c.is_ascii_alphanumeric() && c != '-' && c != '_').map_or(text.len(), |n| at + n);
                    query_names.add(&text[at..end]);
                }
            }
        }
        self.query_names = query_names;
        self.has_container_queries = scopes().any(|index| index.rules.iter().any(|r| r.container.is_some()));
        self.has_carousel = scopes().any(|index| index.rules.iter().any(|r| {
            matches!(r.selector.pseudo_element, Some(PseudoElement::Carousel(_))) || r.decls.iter().any(|d| d.name == "scroll-target-group")
        }));
        self.has_functions = scopes().any(|index| !index.functions.is_empty());
        self.has_size_query_functions = self.has_functions && scopes().any(|index| {
            index.functions.values().any(|(_, rule)| custom_functions::body_queries_size(&rule.body))
        });
        added
    }

    /// The index for the tree rooted at `root` (`None`: the document).
    pub(crate) fn for_scope(&self, root: Option<NodeId>) -> &RuleIndex {
        match root {
            None => &self.doc,
            Some(r) => match self.by_root.get(&r) {
                Some(&i) => &self.shadow[i],
                None => &self.ua_only,
            },
        }
    }
}

fn active_author_rules<'a>(sheet: &'a Stylesheet, env: &MediaEnv) -> (Vec<(&'a StyleRule, Option<&'a str>)>, Vec<&'a std::sync::Arc<FunctionRule>>) {
    let mut styles = Vec::new();
    let mut functions = Vec::new();
    sheet.visit_active_rules_with_base(env, &mut |rule, base| match rule {
        Rule::Style(style) => styles.push((style, base)),
        Rule::Function(function) => functions.push(function),
        _ => {}
    });
    (styles, functions)
}

/// Select a document's font-unit view for a complete or incremental pass.
/// Recomputes unicode-range eligibility from that document's current sheets.
pub fn font_unit_scope(
    fonts: Option<Rc<rabbithole_gfx::FontContext>>,
    author: &[Stylesheet],
    env: &MediaEnv,
    opts: &StyleOptions,
) -> crate::values::FontUnitScope {
    let faces = collect_font_faces(author, env, opts);
    crate::values::scope_unit_fonts(fonts, crate::values::font_unit_skip(&faces))
}

pub fn style_tree_with(doc: &Document, author: &[Stylesheet], env: &MediaEnv, opts: &StyleOptions) -> StyledTree {
    let faces = collect_font_faces(author, env, opts);
    let _font_units = crate::values::scope_unit_skip(crate::values::font_unit_skip(&faces));
    let mut engine = crate::restyle::StyleEngine::new(author, env);
    let mut tree = engine.full(doc, author, opts);
    tree.carousel = engine.carousel_styles(doc, opts, &tree, &Default::default());
    tree
}

/// Compute the style of a single element (and its ancestors) without
/// styling the rest of the document. Returns `None` when the element is
/// not rendered (display:none ancestor) or detached.
pub fn style_chain(doc: &Document, author: &[Stylesheet], env: &MediaEnv, opts: &StyleOptions, target: NodeId) -> Option<Rc<ComputedStyle>> {
    let engine = crate::restyle::StyleEngine::new(author, env);
    engine.style_chain(doc, opts, target)
}

/// Result of styling one element: its style, custom properties and any
/// generated pseudo-element styles.
#[derive(Clone)]
pub(crate) struct ElementOut {
    pub(crate) style: Rc<ComputedStyle>,
    pub(crate) vars: Rc<Vars>,
    pub(crate) pseudo_vars: Vec<(PseudoElement, Rc<Vars>)>,
    pub(crate) before: Option<Rc<ComputedStyle>>,
    pub(crate) after: Option<Rc<ComputedStyle>>,
    pub(crate) marker: Option<Rc<ComputedStyle>>,
    /// `::first-letter` style (when any `::first-letter` rule matched).
    pub(crate) first_letter: Option<Rc<ComputedStyle>>,
    /// `::first-line` style (when any `::first-line` rule matched).
    pub(crate) first_line: Option<Rc<ComputedStyle>>,
    /// The element uses `inherit` for a non-inherited property, so it must
    /// be restyled whenever its parent's style changes at all.
    pub(crate) inherit_dep: bool,
    /// Some value was computed from the element's `sibling-index()` or
    /// `sibling-count()`, so it must be restyled whenever its parent's list
    /// of child elements changes.
    pub(crate) sibling_dep: bool,
    /// A rule of the user's hides it.
    pub(crate) user_hides: bool,
    /// The custom properties its declarations (and those of its pseudo-elements) name.
    pub(crate) reads: crate::vars::Names,
}

/// Parsed `style` attributes and presentational hints, keyed by source
/// text (many elements share the same few strings).
#[derive(Default)]
pub(crate) struct DeclCache {
    /// Consumed by the first element in a sampled subtree. Kept out of
    /// the cache of parsed author declarations.
    pub(crate) samples: Vec<Declaration>,
    /// Sampled custom properties whose underlying value came from attr().
    pub(crate) samples_attr: std::collections::HashSet<String>,
    map: HashMap<String, Rc<Vec<Declaration>>>,
    /// `style` attributes read in quirks mode: the same text can mean
    /// something else than in `map`.
    quirks_map: HashMap<String, Rc<Vec<Declaration>>>,
    empty: Option<Rc<Vec<Declaration>>>,
}

impl DeclCache {
    fn none(&mut self) -> Rc<Vec<Declaration>> {
        self.empty.get_or_insert_with(|| Rc::new(Vec::new())).clone()
    }

    pub(crate) fn parse(&mut self, src: &str) -> Rc<Vec<Declaration>> {
        if let Some(d) = self.map.get(src) {
            return d.clone();
        }
        if self.map.len() > 50_000 {
            self.map.clear();
        }
        let d = Rc::new(parse_declaration_list(src));
        self.map.insert(src.to_string(), d.clone());
        d
    }

    /// A `style` attribute; unlike presentational hints, it takes the
    /// quirks of its document.
    fn parse_attribute(&mut self, src: &str, quirks: bool) -> Rc<Vec<Declaration>> {
        if !quirks {
            return self.parse(src);
        }
        if let Some(d) = self.quirks_map.get(src) {
            return d.clone();
        }
        if self.quirks_map.len() > 50_000 {
            self.quirks_map.clear();
        }
        let d = Rc::new(parse_declaration_list_in(src, true));
        self.quirks_map.insert(src.to_string(), d.clone());
        d
    }
}

/// Style sharing: elements with the same parent style, custom properties,
/// matched rules and inline declarations get the same computed style
/// (siblings in lists, table cells, paragraphs...).
///
/// The key holds pointers: the entry keeps what they point to alive
/// (parent style and custom properties, inline declarations), so a key
/// cannot match a later, different object at the same address.
#[derive(Default)]
pub(crate) struct ShareCache {
    map: HashMap<ShareKey, ShareEntry, std::hash::BuildHasherDefault<FxHasher>>,
    pub(crate) hits: usize,
}

type ShareEntry = (ElementOut, Rc<ComputedStyle>, Rc<Vars>, Rc<Vec<Declaration>>, Rc<Vec<Declaration>>);

impl ShareCache {
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    pub(crate) fn clear(&mut self) {
        self.map.clear();
    }
}

/// A fast hasher for keys made of pointers and small integers (not
/// attacker-chosen strings).
#[derive(Default, Clone, Copy)]
pub(crate) struct FxHasher(u64);

impl FxHasher {
    #[inline]
    fn add(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl std::hash::Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            self.add(u64::from_le_bytes(c.try_into().unwrap_or_default()));
        }
        for &b in chunks.remainder() {
            self.add(b as u64);
        }
    }
    #[inline]
    fn write_u8(&mut self, v: u8) {
        self.add(v as u64);
    }
    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.add(v as u64);
    }
    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.add(v);
    }
    #[inline]
    fn write_usize(&mut self, v: usize) {
        self.add(v as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

#[derive(PartialEq, Eq, Hash)]
struct ShareKey {
    parent: usize,
    vars: usize,
    root_fs: u32,
    is_root: bool,
    in_top_layer: bool,
    slot: Option<PseudoElement>,
    presentational: usize,
    style_attr: usize,
    /// What `cq*` units resolve against (bits of the width and height).
    cq: (u32, u32),
    /// Matched rules: (index identity, rule) pairs.
    rules: Vec<(usize, u32)>,
    /// Sampled animation values merged into `style_attr` (which then
    /// stands for the declarations as parsed, without them).
    samples: String,
}

/// Everything rule matching needs besides the element.
pub(crate) struct MatchCtx<'a, 'b, 'o> {
    pub(crate) scopes: &'a ScopeIndex,
    pub(crate) env: &'b MediaEnv,
    pub(crate) opts: &'b StyleOptions<'o>,
    pub(crate) matcher: &'b SelectorMatcher<'b, 'a>,
    /// Ancestor bloom filter for the element being styled (fast rejection
    /// of descendant/child selectors), when the traversal maintains one.
    pub(crate) bloom: Option<&'b crate::restyle::AncestorBloom>,
    /// Styles of the ancestors (for container style queries).
    pub(crate) style_source: Option<&'b StyledSoFar<'b>>,
    /// Set while the element itself is computed: the rules of its pseudo-elements whose container
    /// query can ask about it do not match yet, and are noted here (see [`compute_element`]).
    pub(crate) own_asked: Option<&'b std::cell::Cell<bool>>,
}

/// The styles and custom properties computed so far by a traversal.
pub(crate) struct StyledSoFar<'a> {
    pub(crate) styles: &'a [Option<Rc<ComputedStyle>>],
    pub(crate) vars: &'a [Option<Rc<Vars>>],
    /// Elements styled on the side (the unrendered chain of a
    /// `getComputedStyle()` target), which the tree does not hold; the flag
    /// says an ancestor in the chain is `display: none` (no box at all).
    pub(crate) overlay: Option<&'a std::cell::RefCell<HashMap<NodeId, (Rc<ComputedStyle>, Rc<Vars>, bool)>>>,
    /// The element whose pseudo-elements are matched now: what it was just computed to be, not
    /// what it was before (which is what `styles` and `vars` still hold).
    pub(crate) own: Option<(NodeId, Rc<ComputedStyle>, Rc<Vars>)>,
}

impl StyledSoFar<'_> {
    fn style_of(&self, n: NodeId) -> Option<Rc<ComputedStyle>> {
        if let Some((_, style, _)) = self.own.as_ref().filter(|o| o.0 == n) {
            return Some(style.clone());
        }
        self.styles.get(n).and_then(|s| s.clone()).or_else(|| self.overlay.and_then(|o| o.borrow().get(&n).map(|e| e.0.clone())))
    }

    fn vars_of(&self, n: NodeId) -> Option<Rc<Vars>> {
        if let Some((_, _, vars)) = self.own.as_ref().filter(|o| o.0 == n) {
            return Some(vars.clone());
        }
        self.vars.get(n).and_then(|v| v.clone()).or_else(|| self.overlay.and_then(|o| o.borrow().get(&n).map(|e| e.1.clone())))
    }

    /// The style of the document element, the first one styled.
    fn root_style(&self) -> Option<Rc<ComputedStyle>> {
        let (n, style) = self.styles.iter().enumerate().find_map(|(n, s)| Some((n, s.as_ref()?)))
            .or_else(|| self.own.as_ref().map(|o| (o.0, &o.1)))?;
        Some(self.own.as_ref().filter(|o| o.0 <= n).map_or(style, |o| &o.1).clone())
    }

    fn query_property(vars: &Vars, name: &str) -> Option<Vec<Token>> {
        vars.get(name).map(|v| resolve_custom_property(name, vars).unwrap_or_else(|| v.to_vec()))
    }

    fn same_query_value(a: &[Token], b: &[Token]) -> bool {
        let strip = |v: &[Token]| -> Vec<Token> { v.iter().filter(|t| !matches!(t, Token::Whitespace)).cloned().collect() };
        let (a, b) = (strip(a), strip(b));
        if a == b {
            return true;
        }
        // Colors (of registered `<color>` properties) compare computed.
        match (values::parse_color(&a), values::parse_color(&b)) {
            (Some(ColorValue::Color(x)), Some(ColorValue::Color(y))) => x == y,
            _ => false,
        }
    }
}

impl rabbithole_css::container::StyleSource for StyledSoFar<'_> {
    fn container_names(&self, n: NodeId) -> Option<Vec<String>> {
        let s = self.style_of(n)?;
        Some(s.container_names.as_deref().cloned().unwrap_or_default())
    }

    fn size_container(&self, n: NodeId) -> Option<(bool, bool)> {
        let s = self.style_of(n)?;
        let boxless = self.overlay.is_some_and(|o| o.borrow().get(&n).is_some_and(|e| e.2));
        let table_like = boxless || matches!(s.display, Display::Table | Display::InlineTable | Display::TableCell | Display::TableRow | Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup | Display::TableColumn | Display::TableColumnGroup);
        // (Tables and their parts are containers that cannot be queried.)
        Some((s.container_size || s.container_inline, table_like || matches!(s.display, Display::Inline | Display::None | Display::Contents)))
    }

    fn custom_property(&self, n: NodeId, name: &str) -> Option<Option<Vec<Token>>> {
        let vars = self.vars_of(n)?;
        Some(Self::query_property(&vars, name))
    }

    fn same_value(&self, a: &[Token], b: &[Token]) -> bool {
        Self::same_query_value(a, b)
    }

    fn keyword_value(&self, n: NodeId, parent: Option<NodeId>, name: &str, keyword: &str) -> Option<Option<Vec<Token>>> {
        let _ = n;
        let reg = crate::registered::lookup(name);
        let initial = || Some(reg.as_ref().and_then(|r| r.initial.as_ref()).map(|v| v.to_vec()));
        let inherits = reg.as_ref().is_none_or(|r| r.inherits);
        match keyword {
            "initial" => initial(),
            "unset" if !inherits => initial(),
            _ => match parent {
                Some(p) => self.custom_property(p, name),
                None => initial(),
            },
        }
    }

    fn compute_value(&self, n: NodeId, name: &str, value: &[Token], viewport: (f32, f32)) -> Option<Option<Vec<Token>>> {
        let reg = crate::registered::lookup(name)?;
        let style = self.style_of(n)?;
        let root_fs = self.root_style().map_or(16.0, |s| s.font_size);
        let ctx = crate::registered::context(&style, root_fs, viewport);
        crate::values::set_calc_context(ctx);
        let previous = crate::values::current_color();
        crate::values::set_current_color(Some(style.color));
        let out = crate::registered::compute(&reg.syntax, value, &ctx);
        crate::values::set_current_color(previous);
        Some(out)
    }

    fn font_metrics(&self, n: NodeId) -> [f32; 4] {
        let of = |s: &ComputedStyle| (s.unzoomed_font_size(), s.line_height_px() / if s.effective_zoom > 0.0 { s.effective_zoom } else { 1.0 });
        let (fs, lh) = self.style_of(n).map_or((16.0, 0.0), |s| of(&s));
        let (rfs, rlh) = self.root_style().map_or((16.0, 0.0), |s| of(&s));
        [fs, lh, rfs, rlh]
    }

    fn substitute_on(&self, doc: &Document, n: NodeId, value: &[Token]) -> Option<Vec<Token>> {
        let _attrs = AttrScope::enter(doc, n);
        self.substitute(n, value)
    }

    fn substitute(&self, n: NodeId, value: &[Token]) -> Option<Vec<Token>> {
        let vars = self.vars_of(n)?;
        substitute_vars(value, &vars, 0)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_element<'a>(
    doc: &Document,
    node: NodeId,
    parent: &Rc<ComputedStyle>,
    parent_vars: &Rc<Vars>,
    root_font_size: f32,
    cx: &MatchCtx<'a, '_, '_>,
    decls: &mut DeclCache,
    share: Option<&mut ShareCache>,
    candidates: &mut Vec<usize>,
    matched: &mut Vec<Matched<'a>>,
    memo: Option<&mut Option<VarsMemo>>,
) -> ElementOut {
    let (mut share, mut memo) = (share, memo);
    let mut out = if cx.scopes.has_container_queries {
        // The first container of a pseudo-element is its own element, with the style it gets now
        // (CSS Conditional 5 §5): where a rule asks about that, the element is computed first.
        let asked = std::cell::Cell::new(false);
        let samples = (!decls.samples.is_empty()).then(|| (decls.samples.clone(), decls.samples_attr.clone()));
        let MatchCtx { scopes, env, opts, matcher, bloom, style_source, .. } = *cx;
        let first = MatchCtx { scopes, env, opts, matcher, bloom, style_source, own_asked: Some(&asked) };
        let out = compute_element_shared(doc, node, parent, parent_vars, root_font_size, &first, decls, share.as_deref_mut(), candidates, matched, memo.as_deref_mut());
        if asked.get() && !out.style.display.is_none() {
            if let Some((values, attrs)) = samples {
                (decls.samples, decls.samples_attr) = (values, attrs);
            }
            let own = Some((node, out.style.clone(), out.vars.clone()));
            let so_far = match style_source {
                Some(s) => StyledSoFar { styles: s.styles, vars: s.vars, overlay: s.overlay, own },
                None => StyledSoFar { styles: &[], vars: &[], overlay: None, own },
            };
            let second = MatchCtx { scopes, env, opts, matcher, bloom, style_source: Some(&so_far), own_asked: None };
            compute_element_shared(doc, node, parent, parent_vars, root_font_size, &second, decls, share, candidates, matched, memo)
        } else {
            out
        }
    } else {
        compute_element_shared(doc, node, parent, parent_vars, root_font_size, cx, decls, share, candidates, matched, memo)
    };
    // (Outside the shared cache: relevancy is per element.)
    if out.style.content_visibility_auto {
        use crate::computed::Display as D;
        let boxed = !matches!(out.style.display, D::None | D::Contents | D::Inline | D::Table | D::TableRow | D::TableRowGroup | D::TableHeaderGroup | D::TableFooterGroup | D::TableColumn | D::TableColumnGroup);
        if boxed {
            let skipped = !cx.opts.state.content_relevant.contains(&node);
            crate::props::misc::apply_content_auto(Rc::make_mut(&mut out.style), skipped);
        }
    }
    if let Some(mark) = doc.browser_mark(node) {
        apply_browser_mark(&mut out, mark);
    }
    if out.user_hides { apply_user_rule(doc, node, &mut out); }
    out
}

/// An element that a rule of the user's matched when it was styled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserHidden {
    pub node: NodeId,
    /// Without the rule it would be seen.
    pub shown: bool,
}

rabbithole_tls::thread_local! {
    static USER_HIDDEN: std::cell::RefCell<Vec<UserHidden>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// What rules of the user's matched on this thread since the last time.
pub fn take_user_hidden() -> Vec<UserHidden> {
    USER_HIDDEN.take()
}

#[cold]
fn apply_user_rule(doc: &Document, node: NodeId, out: &mut ElementOut) {
    use rabbithole_dom::BrowserMark;
    // (No rule takes the page itself away.)
    if Some(node) == doc.html_element() || Some(node) == doc.body() { return; }
    let shown = !out.style.display.is_none() && out.style.visibility == Visibility::Visible && out.style.opacity > 0.0;
    USER_HIDDEN.with_borrow_mut(|all| all.push(UserHidden { node, shown }));
    if doc.browser_mark(node) != Some(BrowserMark::Keep) { apply_browser_mark(out, BrowserMark::Hide); }
}

/// What the user had the browser do to this element, over any rule.
#[cold]
fn apply_browser_mark(out: &mut ElementOut, mark: rabbithole_dom::BrowserMark) {
    use rabbithole_dom::BrowserMark;
    match mark {
        BrowserMark::Hide => {
            let style = Rc::make_mut(&mut out.style);
            style.display = Display::None;
            style.computed_display = None;
            // (Nor does it go slowly.)
            style.transitions = Vec::new();
            // (The backdrop of a modal is in the marker's place.)
            (out.before, out.after, out.marker, out.first_letter, out.first_line) = (None, None, None, None, None);
        }
        BrowserMark::Free => {
            let style = Rc::make_mut(&mut out.style);
            if matches!(style.position, Position::Fixed | Position::Absolute) {
                style.position = Position::Static;
                style.inset = Edges { top: Length::Auto, right: Length::Auto, bottom: Length::Auto, left: Length::Auto };
            }
            for overflow in [&mut style.overflow_x, &mut style.overflow_y] {
                if matches!(overflow, Overflow::Hidden | Overflow::Clip) { *overflow = Overflow::Visible; }
            }
            (style.height, style.max_height) = (Length::Auto, Length::Auto);
            if style.pointer_events == PointerEvents::None { style.pointer_events = PointerEvents::Auto; }
        }
        BrowserMark::Scroll => {
            let style = Rc::make_mut(&mut out.style);
            if matches!(style.overflow_y, Overflow::Hidden | Overflow::Clip) { style.overflow_y = Overflow::Auto; }
            // (One axis cannot scroll and the other show what is outside.)
            if style.overflow_x == Overflow::Clip { style.overflow_x = Overflow::Hidden; }
            if style.pointer_events == PointerEvents::None { style.pointer_events = PointerEvents::Auto; }
        }
        BrowserMark::Press => Rc::make_mut(&mut out.style).pointer_events = PointerEvents::Auto,
        BrowserMark::Reach | BrowserMark::Keep => {}
    }
}

#[cfg(test)]
rabbithole_tls::thread_local! {
    /// Rules checked against an element on this thread.
    pub(crate) static RULES_TRIED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[allow(clippy::too_many_arguments)]
fn compute_element_shared<'a>(
    doc: &Document,
    node: NodeId,
    parent: &Rc<ComputedStyle>,
    parent_vars: &Rc<Vars>,
    root_font_size: f32,
    cx: &MatchCtx<'a, '_, '_>,
    decls: &mut DeclCache,
    share: Option<&mut ShareCache>,
    candidates: &mut Vec<usize>,
    matched: &mut Vec<Matched<'a>>,
    memo: Option<&mut Option<VarsMemo>>,
) -> ElementOut {
    let (env, opts, scopes) = (cx.env, cx.opts, cx.scopes);
    let mut rules: Vec<(usize, u32)> = Vec::new();
    let mut need_attrs = false;
    let mut rollback = false;
    let mut need_functions = false;
    let mut scoped_rules = false;
    let mut hidden = false;
    matched.clear();
    let index = scopes.for_scope(doc.containing_shadow_root(node));
    let index_id = index as *const RuleIndex as usize;
    index.candidates(doc, node, candidates);
    for &ci in candidates.iter() {
        let r = &index.rules[ci];
        if let Some(bloom) = cx.bloom {
            if !bloom.may_match(&r.ancestor_hashes) {
                continue;
            }
        }
        #[cfg(test)]
        RULES_TRIED.with(|n| n.set(n.get() + 1));
        if let Some(proximity) = r.match_proximity(doc, node, cx) {
            if r.user_hides {
                hidden = true;
                continue;
            }
            need_attrs |= r.uses_attr;
            rollback |= r.uses_rollback;
            need_functions |= r.uses_custom_function;
            scoped_rules |= r.scopes.is_some();
            rules.push((index_id, ci as u32));
            for d in r.decls.iter() {
                let rank = match (r.is_ua, d.important) {
                    (true, false) => Rank::UaNormal,
                    (true, true) => Rank::UaImportant,
                    (false, false) => Rank::AuthorNormal,
                    (false, true) => Rank::AuthorImportant,
                };
                matched.push(Matched {
                    rank,
                    specificity: layered(r.specificity, r.layer, d.important),
                    proximity,
                    order: ci as u32 + 1,
                    decl: d,
                    base: r.base.as_deref(),
                    pseudo: r.selector.pseudo_element,
                    tree: DeclarationTree::Element,
                });
            }
        }
    }
    // `:host` rules of this element's own shadow tree.
    if let Some(root) = doc.shadow_root(node) {
        let ix = scopes.for_scope(Some(root));
        for &hi in &ix.host {
            let r = &ix.rules[hi];
            let Some((scoped, proximity)) = r.scoped_state(doc, node, opts.state) else { continue };
            let matches = scoped.as_ref().map_or_else(|| cx.matcher.matches_host_rule(&r.selector, node),
                |state| rabbithole_css::selector::matches_host_rule(&r.selector, doc, node, state));
            if matches && r.container_matches(doc, node, cx) {
                need_attrs |= r.uses_attr;
                rollback |= r.uses_rollback;
                need_functions |= r.uses_custom_function;
                scoped_rules |= scoped.is_some();
                rules.push((ix as *const RuleIndex as usize | 1, hi as u32));
                for d in r.decls.iter() {
                    let rank = if d.important { Rank::ShadowImportant } else { Rank::ShadowNormal };
                    matched.push(Matched { rank, specificity: layered(r.specificity, r.layer, d.important), proximity, order: hi as u32 + 1, decl: d, base: r.base.as_deref(), pseudo: r.selector.pseudo_element, tree: DeclarationTree::Host });
                }
            }
        }
    }
    for_each_part_rule(doc, node, cx, |ix, pi, r, proximity, scoped, rank, tree| {
        need_attrs |= r.uses_attr;
        rollback |= r.uses_rollback;
        need_functions |= r.uses_custom_function;
        scoped_rules |= scoped;
        rules.push((ix as *const RuleIndex as usize | 3, pi as u32));
        // Anchor names are tree-scoped: those of the host's tree never
        // match the shadow tree's (without tree-scoped references, they are
        // left out).
        let own_tree = tree == DeclarationTree::Element;
        for d in r.decls.iter().filter(|d| own_tree || !matches!(d.name.as_str(), "anchor-scope" | "anchor-name" | "position-anchor")) {
            matched.push(Matched { rank: rank.important(d.important), specificity: layered(r.specificity, r.layer, d.important), proximity, order: pi as u32 + 1, decl: d, base: r.base.as_deref(), pseudo: r.selector.pseudo_element, tree });
        }
    });
    // `::slotted()` rules of the shadow trees this element is slotted into.
    for (depth, slot) in slots_of(doc, node).enumerate() {
        let depth = depth as u8;
        let ix = scopes.for_scope(doc.containing_shadow_root(slot));
        if depth > 0 && !ix.slotted.is_empty() {
            // (Two of the trees can share an index.)
            rules.push((usize::from(depth), u32::MAX));
        }
        for &si in &ix.slotted {
            let r = &ix.rules[si];
            let Some((scoped, proximity)) = r.scoped_state(doc, slot, opts.state) else { continue };
            if matches_slotted(&r.selector, doc, node, slot, scoped.as_ref().unwrap_or(opts.state)) && r.container_matches(doc, node, cx) {
                need_attrs |= r.uses_attr;
                rollback |= r.uses_rollback;
                need_functions |= r.uses_custom_function;
                scoped_rules |= scoped.is_some();
                rules.push((ix as *const RuleIndex as usize | 2, si as u32));
                for d in r.decls.iter() {
                    let rank = if d.important { Rank::ShadowImportant } else { Rank::ShadowNormal };
                    matched.push(Matched { rank, specificity: layered(r.specificity, r.layer, d.important), proximity, order: si as u32 + 1, decl: d, base: r.base.as_deref(), pseudo: r.selector.pseudo_element, tree: DeclarationTree::Slotted(depth) });
                }
            }
        }
    }
    // Presentational attributes: lowest author priority.
    let presentational = match presentational_css(doc, node) {
        Some(css) => decls.parse(&css),
        None => decls.none(),
    };
    // Style attribute: beats every selector.
    let mut style_attr = match doc.attr(node, "style") {
        Some(_) if !doc.csp_blocked_style_attrs.is_empty() && doc.csp_blocked_style_attrs.contains(&node) => decls.none(),
        Some(v) => decls.parse_attribute(v, doc.quirks_mode == rabbithole_dom::QuirksMode::Quirks),
        None => decls.none(),
    };
    let _sampled = attr_origin::SampledScope::enter(&decls.samples_attr);
    let mut sample_key = String::new();
    let mut sample_attr = false;
    let mut parsed_attr = None;
    if !decls.samples.is_empty() {
        // (The sample text keys style sharing between elements that
        // receive the same values.)
        sample_key = format!("{:?}", decls.samples);
        sample_attr = !decls.samples_attr.is_empty();
        parsed_attr = Some(style_attr.clone());
        Rc::make_mut(&mut style_attr).append(&mut decls.samples);
        decls.samples_attr.clear();
    }
    let is_root = doc.element(node).map(|e| e.tag == "html").unwrap_or(false);
    let slot = control_pseudo_slot(doc, node);
    let function_budget = std::cell::Cell::new(65_536);
    need_attrs |= style_attr.iter().any(uses_attr);
    let functions = (need_functions || need_attrs || parent_vars.has_random || style_attr.iter().any(|d| has_call(&d.value)))
        .then(|| FunctionSite::new(doc, node, cx, &function_budget));
    // Function bodies can read target attributes or ancestor containers.
    need_attrs |= functions.is_some() && scopes.has_functions;
    rollback |= style_attr.iter().any(|d| rollback_keyword(d).is_some());
    // `attr()` reads this element's attributes: no style sharing.
    let _attrs = need_attrs.then(|| AttrScope::enter(doc, node));
    let share = if need_attrs || scoped_rules || functions.is_some() || sample_attr || hidden { None } else { share };
    let (cq_w, cq_h) = if opts.state.containers.is_empty() { (env.width, env.height) } else { rabbithole_css::container::unit_basis(doc, node, opts.state, env) };
    let key = share.as_ref().map(|_| ShareKey {
        cq: (cq_w.to_bits(), cq_h.to_bits()),
        parent: Rc::as_ptr(parent) as usize,
        vars: Rc::as_ptr(parent_vars) as usize,
        root_fs: root_font_size.to_bits(),
        is_root,
        in_top_layer: doc.top_layer.contains(&node),
        slot,
        presentational: Rc::as_ptr(&presentational) as usize,
        style_attr: Rc::as_ptr(parsed_attr.as_ref().unwrap_or(&style_attr)) as usize,
        rules,
        samples: sample_key,
    });
    if let (Some(cache), Some(k)) = (share.as_ref(), key.as_ref()) {
        if let Some((out, ..)) = cache.map.get(k) {
            let out = out.clone();
            if let Some(c) = share {
                c.hits += 1;
            }
            return out;
        }
    }
    crate::values::set_container_unit_basis(cq_w, cq_h);
    // Functions and attributes can name any.
    let reads = if need_attrs || functions.is_some() { crate::vars::Names::ALL } else {
        let mut reads = crate::vars::Names::default();
        for d in matched.iter().map(|m| m.decl).chain(presentational.iter()).chain(style_attr.iter()) {
            reads.add_written(&d.value);
            if d.name.starts_with("--") {
                reads.add(&d.name);
            }
        }
        reads
    };
    let mut out = cascade_matched(doc, node, matched, &presentational, &style_attr, parent, parent_vars, root_font_size, env, opts, is_root, slot, memo, rollback, functions.as_ref());
    // (Such a style is not shared: the scope is there only with `need_attrs`.)
    out.reads = reads;
    out.user_hides = hidden;
    out.sibling_dep = need_attrs && TREE_POS_READ.with(std::cell::Cell::get);
    if let (Some(cache), Some(k)) = (share, key) {
        if cache.map.len() > 200_000 {
            cache.map.clear();
        }
        // Distinct shadow roots can share a rule index but their keyframe
        // names still refer to different definitions.
        if !out.style.animations.iter().any(|a| a.name_scope.is_some()) {
            cache.map.insert(k, (out.clone(), parent.clone(), parent_vars.clone(), presentational, parsed_attr.unwrap_or(style_attr)));
        }
    }
    out
}

/// css-ui-4 appearance-disabling properties: author backgrounds and borders
/// (longhands and shorthands) devolve a native widget.
fn disables_native_appearance(name: &str) -> bool {
    // (CSS UI 4 lists the properties that do: `background-repeat`, `background-blend-mode` and `border-shape` are not among them.)
    (name.starts_with("background") && !matches!(name, "background-blend-mode" | "background-repeat"))
        || (name.starts_with("border") && !matches!(name, "border-collapse" | "border-spacing" | "border-shape"))
}

/// The layer-order key of layer `name` in the author sheet at position
/// `sheet`: an anonymous layer is distinct in every sheet that holds it,
/// even when one parsed sheet is shared by several `<link>`s.
fn layer_key(name: &std::sync::Arc<str>, sheet: usize) -> std::sync::Arc<str> {
    if name.contains("#anon") {
        let parts: Vec<String> = name.split('.').map(|p| if p.starts_with("#anon") { format!("{p}@{sheet}") } else { p.to_string() }).collect();
        std::sync::Arc::from(parts.join("."))
    } else {
        name.clone()
    }
}

/// Position of `sheet` in `author` (by address).
fn sheet_no(author: &[Stylesheet], sheet: &Stylesheet) -> usize {
    author.iter().position(|s| std::ptr::eq(s, sheet)).unwrap_or(0)
}

/// Fold the cascade layer into the specificity key (layers rank above
/// specificity): unlayered rules beat layered ones and later layers beat
/// earlier ones; `!important` reverses the layer order.
fn layered(s: Specificity, layer: u32, important: bool) -> Specificity {
    let rank = match (layer, important) {
        (0, false) => 0xFFFF,
        (l, false) => l.min(0xFFFE),
        (0, true) => 0,
        (l, true) => 0xFFFF - l.min(0xFFFE),
    };
    Specificity((rank << 16) | s.0.min(0xFFFF), s.1, s.2)
}

/// The `::part()` rules that match `node`: those of the host whose shadow
/// tree holds it, and, as far as `exportparts` forwards its names, of the
/// hosts around that one. `found` gets each rule with its scope's index, its
/// number there, its proximity, whether `@scope` limits it, the rank of its
/// normal declarations and the tree it comes from.
fn for_each_part_rule<'a>(
    doc: &Document, node: NodeId, cx: &MatchCtx<'a, '_, '_>,
    mut found: impl FnMut(&'a RuleIndex, usize, &'a IndexedRule, u32, bool, Rank, DeclarationTree),
) {
    let Some(part) = doc.element(node).and_then(|e| e.attr("part")) else { return };
    let mut names: Vec<&str> = part.split_ascii_whitespace().collect();
    let mut root = doc.containing_shadow_root(node);
    let mut depth = 0u8;
    while let Some(host) = root.and_then(|r| doc.shadow_host(r)) {
        if names.is_empty() {
            break;
        }
        let outer = doc.containing_shadow_root(host);
        // The host's tree, then (`:host::part()`) the host's own shadow tree.
        for own_tree in [false, true] {
            let ix = cx.scopes.for_scope(if own_tree { root } else { outer });
            for &pi in &ix.part {
                let r = &ix.rules[pi];
                let Some((scoped, proximity)) = r.scoped_state(doc, host, cx.opts.state) else { continue };
                let matches = scoped.as_ref().map_or_else(
                    || matches_part(cx.matcher, &r.selector, doc, node, &names, host, own_tree),
                    |state| matches_part(&rabbithole_css::selector::SelectorMatcher::new(doc, state), &r.selector, doc, node, &names, host, own_tree),
                );
                if matches && r.container_matches(doc, node, cx) {
                    // (The further out the tree, the stronger its normal
                    // declarations and the weaker its important ones.)
                    let (rank, tree) = match (own_tree, depth) {
                        (true, 0) => (Rank::AuthorNormal, DeclarationTree::Element),
                        (true, _) => (Rank::PartNormal, DeclarationTree::Part(depth - 1)),
                        (false, _) => (Rank::PartNormal, DeclarationTree::Part(depth)),
                    };
                    found(ix, pi, r, proximity, scoped.is_some(), rank, tree);
                }
            }
        }
        let Some(forwarded) = doc.attr(host, "exportparts") else { break };
        names = rabbithole_css::selector::exported_parts(forwarded, &names);
        root = outer;
        depth = depth.saturating_add(1);
    }
}

/// The pseudo-element of a form control whose style is kept in the
/// element's marker slot (controls have no list markers): text fields'
/// `::placeholder`, a slider's thumb, a progress bar's value, a file
/// input's button.
pub(crate) fn control_pseudo_slot(doc: &Document, node: NodeId) -> Option<PseudoElement> {
    let el = doc.element(node)?;
    // Elements in the top layer keep their `::backdrop` style there.
    if doc.top_layer.contains(&node) {
        return Some(PseudoElement::Backdrop);
    }
    match el.tag.as_str() {
        "textarea" => Some(PseudoElement::Placeholder),
        "progress" => Some(PseudoElement::ProgressValue),
        "input" => Some(match el.attr("type").map(|t| t.trim().to_ascii_lowercase()).as_deref() {
            Some("range") => PseudoElement::SliderThumb,
            Some("file") => PseudoElement::FileSelectorButton,
            _ => PseudoElement::Placeholder,
        }),
        _ => None,
    }
}

/// The custom properties an element computed last time, with the inputs
/// that produced them: the parent's map (kept alive, so pointer identity is
/// meaningful) and the element's own custom declarations in cascade order.
pub(crate) struct VarsMemo {
    parent: Rc<Vars>,
    own: Vec<(String, Vec<Token>)>,
    vars: Rc<Vars>,
}

/// The element's custom-property map: the parent's map with the element's
/// own `--*` declarations applied. When neither input changed since the
/// previous restyle the previous map is returned as is, so neither a copy
/// of the map nor a deep comparison with the old one is needed.
fn custom_properties(local: &[Matched], parent_vars: &Rc<Vars>, memo: Option<&mut Option<VarsMemo>>, functions: Option<&FunctionSite>, pseudo: bool) -> Rc<Vars> {
    custom_properties_registered(local, parent_vars, memo, functions, pseudo, None).0
}

/// The custom properties of an element with the registered ones
/// (`@property`) validated against their syntax, inherited or not, and
/// defaulted to their initial values. Also returns the registered
/// properties the element declares, whose values still need computing
/// against its own units ([`compute_registered`]).
fn custom_properties_registered(local: &[Matched], parent_vars: &Rc<Vars>, memo: Option<&mut Option<VarsMemo>>, functions: Option<&FunctionSite>, pseudo: bool, urls: Option<&StyleOptions>) -> (Rc<Vars>, Vec<String>) {
    let vars = custom_properties_unregistered(local, parent_vars, memo, functions, pseudo);
    let registry = crate::registered::active();
    // CSS-wide keywords of unregistered custom properties: `initial` is the
    // guaranteed-invalid value, the others the parent's value.
    let mut wide: Option<Vars> = None;
    for m in local.iter().filter(|m| m.decl.name.starts_with("--")) {
        // (Cheap check first: the declaration itself is a keyword.)
        let uses_var = m.decl.value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var")));
        if (wide_keyword(rabbithole_css::function::trim(&m.decl.value)).is_none() && !uses_var && !uses_attr(m.decl)) || registry.contains_key(&m.decl.name) {
            continue;
        }
        let name = m.decl.name.as_str();
        let Some(current) = vars.get(name) else { continue };
        // (A keyword left after substitution counts as written.)
        let keyword = wide_keyword(rabbithole_css::function::trim(current)).or_else(|| {
            // (Only when the value itself spells a keyword next to the var().)
            let spells = current.iter().any(|t| matches!(t, Token::Ident(i) if wide_keyword(&[Token::Ident(i.clone())]).is_some()));
            let uses = spells && current.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var")));
            let value = if uses { resolve_custom_property(name, &vars)? } else { return None };
            wide_keyword(rabbithole_css::function::trim(&value))
        });
        let Some(keyword) = keyword else { continue };
        let target = match keyword {
            Wide::Initial => None,
            Wide::Inherit | Wide::Unset => parent_vars.get(name),
        };
        let layer = wide.get_or_insert_with(|| Vars::child_of(&vars));
        match target {
            Some(v) => layer.insert_with_origin(name, Rc::from(v), parent_vars.from_attr(name)),
            None => layer.remove(name),
        }
    }
    let vars = wide.map_or(vars, Rc::new);
    if registry.is_empty() {
        return (vars, Vec::new());
    }
    // A relative URL in a typed registered property resolves against the
    // sheet that declares it (CSS Properties and Values 1 §2.4.1), so the
    // declared values are made absolute before any var() reads them.
    let absolute = |name: &str, value: &[Token]| -> Option<Vec<Token>> {
        let opts = urls.filter(|_| registry.get(name).is_some_and(|r| !r.syntax.is_universal()))?;
        let base = local.iter().rev().find(|m| m.decl.name == name)?.base.unwrap_or(opts.document_base);
        absolute_urls(value, &|raw| (opts.resolve_url)(base, raw))
    };
    let mut resolved: Option<Vars> = None;
    for m in local.iter().filter(|m| m.decl.name.starts_with("--")) {
        let name = m.decl.name.as_str();
        let Some(value) = vars.get(name).and_then(|v| absolute(name, v)) else { continue };
        resolved.get_or_insert_with(|| Vars::child_of(&vars)).insert_with_origin(name, Rc::from(value), vars.from_attr(name));
    }
    let vars = resolved.map_or(vars, Rc::new);
    // A var() cycle through a registered property makes every member invalid
    // at computed-value time, fallbacks included (CSS Variables 2 §2.3): the
    // registered ones take their initial value, which others then read.
    let cyclic: Vec<&str> = local.iter().map(|m| m.decl.name.as_str())
        .filter(|name| name.starts_with("--") && registered_cycle(name, &vars, &registry))
        .collect();
    let vars = if cyclic.is_empty() { vars } else {
        let mut broken = Vars::child_of(&vars);
        for name in cyclic {
            match registry.get(name).and_then(|r| r.initial.clone()) {
                Some(initial) => broken.insert(name, initial),
                None => broken.remove(name),
            }
        }
        Rc::new(broken)
    };
    let mut layer: Option<Vars> = None;
    let mut pending = Vec::new();
    for (name, reg) in registry.iter() {
        let current = vars.get(name);
        let parent = parent_vars.get(name);
        let fallback = |inherit: bool| -> Option<Rc<[Token]>> {
            match parent.filter(|_| inherit) {
                Some(p) => Some(Rc::from(p)),
                None => reg.initial.clone(),
            }
        };
        let mut from_attr = false;
        let target = if local.iter().any(|m| m.decl.name == *name) {
            let raw = current.unwrap_or(&[]);
            match wide_keyword(rabbithole_css::function::trim(raw)) {
                Some(kw) => {
                    let inherit = matches!(kw, Wide::Inherit) || (matches!(kw, Wide::Unset) && reg.inherits);
                    from_attr = inherit && parent_vars.from_attr(name);
                    fallback(inherit)
                }
                None => {
                    let reads = attr_origin::Reads::start();
                    let value = substitute_vars(raw, &vars, 0).and_then(|v| {
                        if reg.syntax.is_universal() || !custom_functions::random_values::has_numeric(&v) { return Some(v); }
                        let decl = local.iter().rev().find(|m| m.decl.name == *name)?;
                        functions?.evaluation(decl.tree, local, pseudo).for_property(name).numbers(v)
                    });
                    from_attr = vars.from_attr(name) || reads.changed();
                    match value {
                        Some(v) if crate::registered::matches(&reg.syntax, &v)
                            && (reg.syntax.is_universal() || !from_attr || !attr_origin::has_url(&v)) => {
                            pending.push(name.clone());
                            let v = absolute(name, &v).unwrap_or(v);
                            Some(Rc::from(rabbithole_css::function::trim(&v)))
                        }
                        // Invalid at computed-value time: unset.
                        _ => {
                            from_attr = reg.inherits && parent_vars.from_attr(name);
                            fallback(reg.inherits)
                        }
                    }
                }
            }
        } else if reg.inherits {
            match current {
                Some(_) if !(reg.initial_relative && parent.is_none()) => continue,
                _ => reg.initial.clone(),
            }
        } else {
            reg.initial.clone()
        };
        // (Initial values with viewport units compute for each element.)
        if reg.initial_relative && target.is_some() && target == reg.initial {
            pending.push(name.clone());
        }
        if current == target.as_deref() && from_attr == vars.from_attr(name) {
            continue;
        }
        let layer = layer.get_or_insert_with(|| Vars::child_of(&vars));
        match target {
            Some(v) => layer.insert_with_origin(name, v, from_attr),
            None => layer.remove(name),
        }
    }
    (layer.map_or(vars, Rc::new), pending)
}

/// Whether `name` refers back to itself through `var()` references (those in
/// fallbacks included) and the chain holds a registered property.
fn registered_cycle(name: &str, vars: &Vars, registry: &crate::registered::Registry) -> bool {
    fn references<'a>(value: &'a [Token]) -> impl Iterator<Item = &'a str> + 'a {
        value.iter().enumerate().filter_map(move |(i, t)| match t {
            Token::Function(f) if f.eq_ignore_ascii_case("var") => value[i + 1..].iter().find_map(|t| match t {
                Token::Whitespace => None,
                Token::Ident(name) => Some(Some(&**name)),
                _ => Some(None),
            }).flatten(),
            _ => None,
        })
    }
    // Depth first, each path carrying whether it met a registration.
    let mut seen = std::collections::HashSet::new();
    let mut stack: Vec<(&str, bool)> = vec![(name, registry.contains_key(name))];
    while let Some((at, registered)) = stack.pop() {
        for next in vars.get(at).into_iter().flat_map(references) {
            if next == name && registered {
                return true;
            }
            let registered = registered || registry.contains_key(next);
            if next != name && seen.insert((next, registered)) {
                stack.push((next, registered));
            }
        }
    }
    false
}

/// `tokens` with the targets of `url()` resolved, or `None` when nothing
/// changes.
fn absolute_urls(tokens: &[Token], resolve: &dyn Fn(&str) -> Option<String>) -> Option<Vec<Token>> {
    let mut out: Option<Vec<Token>> = None;
    let mut in_url = false;
    for (i, token) in tokens.iter().enumerate() {
        let new = match token {
            Token::Url(raw) => resolve(raw).filter(|url| url != raw).map(Token::Url),
            Token::String(raw) if in_url => resolve(raw).filter(|url| url != raw).map(Token::String),
            _ => None,
        };
        match token {
            Token::Function(f) => in_url = f.eq_ignore_ascii_case("url"),
            Token::Whitespace => {}
            _ => in_url = false,
        }
        if let Some(new) = new {
            out.get_or_insert_with(|| tokens.to_vec())[i] = new;
        }
    }
    out
}

/// Compute the registered properties an element declares (`pending`)
/// against its own units.
#[allow(clippy::too_many_arguments)]
fn compute_registered(vars: Rc<Vars>, pending: &[String], style: &ComputedStyle, parent: &ComputedStyle, fed: &[String], root_font_size: f32, env: &MediaEnv) -> Rc<Vars> {
    let registry = crate::registered::active();
    let ctx = crate::registered::context(style, root_font_size, (env.width, env.height));
    crate::values::set_calc_context(ctx);
    let previous_color = crate::values::current_color();
    crate::values::set_current_color(Some(style.color));
    let mut out = Vars::child_of(&vars);
    for name in pending {
        let (Some(reg), Some(value)) = (registry.get(name), vars.get(name)) else { continue };
        let computed = if fed.contains(name) {
            let ctx = crate::registered::context(parent, root_font_size, (env.width, env.height));
            crate::values::set_calc_context(ctx);
            if crate::values::uses_cap_unit(value) {
                crate::values::set_element_cap(parent);
            }
            let out = crate::registered::compute(&reg.syntax, value, &ctx);
            if crate::values::uses_cap_unit(value) {
                crate::values::set_element_cap(style);
            }
            crate::values::set_calc_context(crate::registered::context(style, root_font_size, (env.width, env.height)));
            out
        } else {
            crate::registered::compute(&reg.syntax, value, &ctx)
        };
        if let Some(computed) = computed {
            if computed[..] != *value {
                out.insert_with_origin(name, Rc::from(computed), vars.from_attr(name));
            }
        }
    }
    crate::values::set_current_color(previous_color);
    Rc::new(out)
}

fn custom_properties_unregistered(local: &[Matched], parent_vars: &Rc<Vars>, memo: Option<&mut Option<VarsMemo>>, functions: Option<&FunctionSite>, pseudo: bool) -> Rc<Vars> {
    let mut own = local.iter().filter(|m| m.decl.name.starts_with("--")).peekable();
    if own.peek().is_none() {
        return parent_vars.clone();
    }
    if let Some(Some(prev)) = memo.as_deref().filter(|_| !attrs_active() && functions.is_none()) {
        if Rc::ptr_eq(&prev.parent, parent_vars) {
            let mut it = prev.own.iter();
            let same = own.clone().all(|m| it.next().map(|(n, v)| *n == m.decl.name && *v == m.decl.value).unwrap_or(false)) && it.next().is_none();
            if same {
                return prev.vars.clone();
            }
        }
    }
    // A layer over the parent's map, created on the first change.
    let mut layer: Option<Vars> = None;
    let attrs = attrs_active();
    for m in own.clone() {
        let current: &Vars = layer.as_ref().unwrap_or(parent_vars);
        // `attr()` refers to the declaring element: substitute it here.
        let has_attr = attrs && m.decl.value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("attr")));
        let from_attr = has_attr || (m.decl.important && attr_origin::sampled(&m.decl.name));
        let value = if has_attr {
            let evaluation = functions.map(|site| site.evaluation(m.tree, local, pseudo).for_property(&m.decl.name));
            let resolved = match evaluation {
                Some(eval) => eval.property_attrs(&m.decl.value, current),
                None => substitute_attrs_only(&m.decl.value, current, None),
            };
            match resolved {
                Some(v) => std::borrow::Cow::Owned(v),
                None => {
                    if current.get(&m.decl.name).is_some() {
                        layer.get_or_insert_with(|| Vars::child_of(parent_vars)).remove(&m.decl.name);
                    }
                    continue;
                }
            }
        } else {
            std::borrow::Cow::Borrowed(&m.decl.value)
        };
        // Redeclaring the inherited value keeps sharing the parent's map.
        if current.get(&m.decl.name) != Some(&value[..]) || current.from_attr(&m.decl.name) != from_attr {
            let value: Rc<[Token]> = Rc::from(value.into_owned());
            layer.get_or_insert_with(|| Vars::child_of(parent_vars)).insert_with_origin(&m.decl.name, value, from_attr);
        }
    }
    let vars = match layer {
        Some(l) => Rc::new(l),
        None => parent_vars.clone(),
    };
    if let Some(site) = functions.filter(|_| own.clone().any(|m| has_call(&m.decl.value))) {
        // Resolve against all winning declarations, including later custom
        // properties, before exposing the computed results to descendants.
        let mut computed = Vars::child_of(&vars);
        let mut seen = std::collections::HashSet::new();
        for m in own.rev() {
            let name = m.decl.name.as_str();
            if !seen.insert(name) || !has_call(&m.decl.value) {
                continue;
            }
            let evaluate = |decl: &Matched, value: &[Token]| {
                site.evaluation(decl.tree, local, pseudo).for_property(&decl.decl.name).property_value(value, &vars)
            };
            let reads = attr_origin::Reads::start();
            let mut value = vars.get(name).and_then(|v| evaluate(&m, v));
            if let Some(kind) = value.as_deref().and_then(rabbithole_css::value_rollback_keyword) {
                let mut removed = vec![(m, kind)];
                value = Some(vec![Token::Ident("inherit".into())]);
                let alternatives = local.iter().rev().filter(|d| d.decl.name == name).skip(1);
                for candidate in alternatives {
                    if removed.iter().any(|(winner, kind)| rollback_removes(winner, candidate, *kind)) {
                        continue;
                    }
                    let alternate = evaluate(candidate, &candidate.decl.value);
                    if let Some(kind) = alternate.as_deref().and_then(rabbithole_css::value_rollback_keyword) {
                        removed.push((candidate, kind));
                    } else {
                        value = alternate;
                        break;
                    }
                }
            }
            match value {
                Some(v) if wide_keyword(rabbithole_css::function::trim(&v)).is_none() =>
                    computed.insert_with_origin(name, Rc::from(v), vars.from_attr(name) || reads.changed()),
                Some(v) if matches!(wide_keyword(rabbithole_css::function::trim(&v)), Some(Wide::Inherit | Wide::Unset)) => {
                    match parent_vars.get(name) {
                        Some(v) => computed.insert_with_origin(name, Rc::from(v), parent_vars.from_attr(name)),
                        None => computed.remove(name),
                    }
                }
                _ => computed.remove(name),
            }
        }
        return Rc::new(computed);
    }
    if let Some(slot) = memo {
        *slot = Some(VarsMemo {
            parent: parent_vars.clone(),
            own: own.map(|m| (m.decl.name.clone(), m.decl.value.clone())).collect(),
            vars: vars.clone(),
        });
    }
    vars
}

/// Whether a property applies to `::first-line`: font, color, opacity,
/// background, spacing, text decoration and transform properties, line
/// layout and animations (and custom properties).
pub fn first_line_property(name: &str) -> bool {
    name.starts_with("--")
        || name.starts_with("font")
        || name.starts_with("background")
        || name.starts_with("animation")
        || name.starts_with("text-decoration")
        || name.starts_with("text-emphasis")
        || name.starts_with("text-underline")
        || name.starts_with("-webkit-text")
        || matches!(name, "color" | "opacity" | "word-spacing" | "letter-spacing" | "text-shadow" | "text-transform" | "text-justify"
            | "vertical-align" | "line-height" | "ruby-position" | "all" | "-webkit-animation")
}

/// Whether a property applies to `::first-letter`: font, background, margin,
/// padding, border, color, opacity, text decoration and emphasis, spacing,
/// line height, float and vertical alignment, text shadow, initial letters,
/// animations and transitions (CSS Pseudo 4 section 2.1; Chrome also applies
/// opacity).
pub fn first_letter_property(name: &str) -> bool {
    name.starts_with("--")
        || name.starts_with("font")
        || name.starts_with("background")
        || name.starts_with("margin")
        || name.starts_with("padding")
        || name.starts_with("border")
        || name.starts_with("animation")
        || name.starts_with("transition")
        || name.starts_with("text-decoration")
        || name.starts_with("text-emphasis")
        || name.starts_with("text-underline")
        || name.starts_with("-webkit-text")
        || name.starts_with("-webkit-animation")
        || name.starts_with("-webkit-transition")
        || name.starts_with("initial-letter")
        || name.starts_with("box-decoration")
        || matches!(name, "color" | "opacity" | "word-spacing" | "letter-spacing" | "text-shadow" | "text-transform" | "text-justify"
            | "vertical-align" | "line-height" | "float" | "clear" | "ruby-position" | "box-shadow" | "all")
}

/// Whether a property applies to `::marker`: font, white-space, color,
/// text-combine-upright, unicode-bidi, direction, content, quotes, animation
/// and transition properties, inherited text properties, text decoration
/// emphasis and shadows, and cursor (CSS Pseudo 4 §2.3). The list
/// properties are not among them: they apply to the list item.
pub fn marker_property(name: &str) -> bool {
    name.starts_with("--")
        || name.starts_with("font")
        || name.starts_with("animation")
        || name.starts_with("transition")
        || name.starts_with("text-emphasis")
        || name.starts_with("-webkit-text")
        || name.starts_with("-webkit-animation")
        || name.starts_with("-webkit-transition")
        || matches!(name, "color" | "line-height" | "white-space" | "white-space-collapse" | "text-wrap" | "text-wrap-mode"
            | "text-combine-upright" | "unicode-bidi" | "direction" | "content" | "quotes" | "hyphens" | "letter-spacing"
            | "line-break" | "overflow-wrap" | "word-wrap" | "tab-size" | "text-transform" | "word-break" | "word-spacing"
            | "text-decoration-skip-ink" | "text-shadow" | "cursor" | "all")
}

/// Substitute the `attr()` functions of a custom property value, keeping
/// its `var()` references for the elements that use it.
fn substitute_attrs_only<'a>(value: &[Token], vars: &'a Vars, evaluation: Option<FunctionEvaluation<'a>>) -> Option<Vec<Token>> {
    let mut out = Vec::with_capacity(value.len());
    let mut i = 0;
    while i < value.len() {
        if matches!(&value[i], Token::Function(f) if f.eq_ignore_ascii_case("attr")) {
            let start = i;
            let mut depth = 0i32;
            while i < value.len() {
                match value[i] {
                    Token::Function(_) | Token::OpenParen => depth += 1,
                    Token::CloseParen => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            out.extend(substitute_attr(&value[start + 1..i.min(value.len())], vars, 0, evaluation)?);
            i += 1;
        } else {
            out.push(value[i].clone());
            i += 1;
        }
    }
    Some(out)
}

/// The cascade proper for one element whose matching declarations are
/// known.
#[allow(clippy::too_many_arguments)]
fn cascade_matched(
    doc: &Document,
    node: NodeId,
    matched: &[Matched],
    presentational: &[Declaration],
    style_attr: &[Declaration],
    parent: &ComputedStyle,
    parent_vars: &Rc<Vars>,
    root_font_size: f32,
    env: &MediaEnv,
    opts: &StyleOptions,
    is_root: bool,
    slot: Option<PseudoElement>,
    memo: Option<&mut Option<VarsMemo>>,
    rollback: bool,
    functions: Option<&FunctionSite>,
) -> ElementOut {

    let mut local: Vec<Matched> = Vec::with_capacity(matched.len() + presentational.len() + style_attr.len());
    let mut pseudo_local: Vec<Matched> = Vec::new();
    for d in presentational.iter() {
        local.push(Matched { rank: Rank::AuthorNormal, specificity: Specificity(0, 0, 0), proximity: u32::MAX, order: 0, decl: d, base: None, pseudo: None, tree: DeclarationTree::Element });
    }
    for m in matched.iter() {
        let entry = *m;
        if m.pseudo.is_some() {
            pseudo_local.push(entry);
        } else {
            local.push(entry);
        }
    }
    for d in style_attr.iter() {
        local.push(Matched {
            rank: if d.important { Rank::AuthorImportant } else { Rank::AuthorNormal },
            specificity: Specificity(u32::MAX, 0, 0),
            proximity: u32::MAX,
            order: u32::MAX,
            decl: d,
            base: None,
            pseudo: None,
            tree: DeclarationTree::Element,
        });
    }
    local.sort_by(Matched::cascade_order);
    if rollback {
        roll_back(&mut local);
    }

    // Custom properties.
    let (vars, mut pending) = custom_properties_registered(&local, parent_vars, memo, functions, false, Some(opts));
    let mut replacements = Vec::new();
    let vars = font_cycles::resolve(doc, node, is_root, &mut local, &mut pending, vars, parent_vars, &mut replacements);

    let mut style = Rc::new(apply_declarations(doc, node, &local, &vars, parent, root_font_size, env, opts, is_root, false, functions));
    let vars = if pending.is_empty() {
        vars
    } else {
        // (What feeds a font property measures the parent's font, like the
        // property itself: css-values issue 8169, as Chrome does.)
        let fed = font_cycles::feeding_font(doc, node, &local);
        compute_registered(vars, &pending, &style, parent, &fed, if is_root { style.unzoomed_font_size() } else { root_font_size }, env)
    };

    // A changed registered value matters for transitions even if no
    // longhand currently reads it. Avoid per-element copies of the registry.
    let registry = crate::registered::active();
    if !registry.is_empty() {
        for m in local.iter().filter(|m| m.decl.name.starts_with("--")) {
            let name = m.decl.name.as_str();
            if registry.contains_key(name) && style.registered_value(name).is_none() {
                if let Some(value) = vars.get(name) {
                    Rc::make_mut(&mut style).set_registered_value(Rc::from(name), Rc::from(value));
                }
            }
        }
    }

    let inherit_dep = functions.is_some() || local.iter().any(|m| !m.decl.name.starts_with("--") && (m.decl.name == "all" || !is_inherited(&m.decl.name)) && wide_keyword(&m.decl.value) == Some(Wide::Inherit));
    let mut out = ElementOut { style, vars, pseudo_vars: Vec::new(), before: None, after: None, marker: None, first_letter: None, first_line: None, inherit_dep, sibling_dep: false, user_hides: false, reads: Default::default() };
    if out.style.display.is_none() || pseudo_local.is_empty() {
        return out;
    }
    pseudo_local.sort_by(Matched::cascade_order);
    if rollback {
        roll_back(&mut pseudo_local);
    }
    // Form controls never have markers: their marker slot carries the
    // style of their own pseudo-element (`::placeholder`, ...).
    let functions = functions.map(|site| site.with_origin(&out.style, &out.vars));
    let slot_pseudo = slot.unwrap_or(PseudoElement::Marker);
    let pseudos = [PseudoElement::Before, PseudoElement::After, slot_pseudo, PseudoElement::FirstLetter, PseudoElement::FirstLine];
    for which in pseudos {
        let decls: Vec<Matched> = pseudo_local
            .iter()
            .filter(|m| m.pseudo == Some(which))
            // (Only some properties apply to ::first-line, CSS Pseudo 4 §2.2.)
            .filter(|m| which != PseudoElement::FirstLine || first_line_property(&m.decl.name))
            // (Only some properties apply to ::marker, CSS Pseudo 4 §2.3.)
            .filter(|m| which != PseudoElement::Marker || slot.is_some() || marker_property(&m.decl.name)
                // (The user-agent sheet may set more: `text-indent`.)
                || matches!(m.rank, Rank::UaNormal | Rank::UaImportant))
            .copied()
            .collect();
        if decls.is_empty() {
            continue;
        }
        let root_fs = if is_root { out.style.unzoomed_font_size() } else { root_font_size };
        // (The element itself is the container its pseudo-elements query.)
        if !opts.state.containers.is_empty() {
            let (w, h) = rabbithole_css::container::pseudo_unit_basis(doc, node, opts.state, env);
            crate::values::set_container_unit_basis(w, h);
        }
        let vars = custom_properties(&decls, &out.vars, None, functions.as_ref(), true);
        if !Rc::ptr_eq(&vars, &out.vars) {
            out.pseudo_vars.push((which, vars.clone()));
        }
        let ps = apply_declarations(doc, node, &decls, &vars, &out.style, root_fs, env, opts, false, true, functions.as_ref());
        match which {
            PseudoElement::Before | PseudoElement::After => {
                if matches!(ps.content, Content::Items(_)) && !ps.display.is_none() {
                    if which == PseudoElement::Before {
                        out.before = Some(Rc::new(ps));
                    } else {
                        out.after = Some(Rc::new(ps));
                    }
                }
            }
            PseudoElement::FirstLetter => out.first_letter = Some(Rc::new(ps)),
            PseudoElement::FirstLine => out.first_line = Some(Rc::new(ps)),
            _ => out.marker = Some(Rc::new(ps)),
        }
    }
    out
}

/// The position of a declaration's cascade layer in layer order
/// (unlayered last), undoing the reversal [`layered`] applies to
/// `!important` declarations.
fn layer_index(m: &Matched) -> u32 {
    if m.specificity.0 == u32::MAX {
        // The style attribute, above every layer.
        return 0x10000;
    }
    let key = m.specificity.0 >> 16;
    if matches!(m.rank, Rank::AuthorImportant | Rank::PartImportant | Rank::ShadowImportant | Rank::UaImportant) {
        0xFFFF - key
    } else {
        key
    }
}

/// The color longhands and shadows whose `currentcolor`-relative values
/// inherit as such.
fn current_color_longhand(name: &str) -> Option<&'static str> {
    Some(match name {
        "background-color" => "background-color",
        "outline-color" => "outline-color",
        "text-decoration-color" => "text-decoration-color",
        "text-shadow" => "text-shadow",
        "box-shadow" => "box-shadow",
        "filter" | "-webkit-filter" => "filter",
        "backdrop-filter" | "-webkit-backdrop-filter" => "backdrop-filter",
        _ => return None,
    })
}

/// The `background-color` part of a `background` shorthand value, for
/// `currentcolor` tracking: the value itself for a CSS-wide keyword, the
/// color component of the final layer, or nothing.
fn background_shorthand_color(value: &[Token]) -> Vec<Token> {
    if wide_keyword(value).is_some() {
        return value.to_vec();
    }
    let comps = values::components(value);
    let layers = values::split_commas(&comps);
    layers.last().and_then(|layer| layer.iter().find(|c| values::parse_color(c).is_some()).map(|c| c.to_vec())).unwrap_or_default()
}

/// A `background` / `background-image` value whose images (gradients) use
/// `currentcolor`, or a CSS-wide keyword, for `currentcolor` tracking;
/// nothing otherwise.
fn image_current_color(value: &[Token]) -> Vec<Token> {
    if wide_keyword(value).is_some() {
        return value.to_vec();
    }
    let mut depth = 0;
    let mut uses = false;
    for t in value {
        match t {
            Token::Function(_) | Token::OpenParen => depth += 1,
            Token::CloseParen => depth -= 1,
            Token::Ident(s) if depth > 0 && s.eq_ignore_ascii_case("currentcolor") => uses = true,
            _ => {}
        }
    }
    if uses { value.to_vec() } else { Vec::new() }
}

/// Record (or forget) that `prop`'s value depends on `currentcolor`;
/// `inherit` takes over the parent's dependency.
fn track_current_color(style: &mut ComputedStyle, parent: &ComputedStyle, prop: &'static str, value: &[Token]) {
    let inherited = matches!(wide_keyword(value), Some(Wide::Inherit));
    let dep: Option<Rc<[Token]>> = if inherited {
        parent.current_color_deps.as_ref().and_then(|d| d.iter().find(|(n, _)| *n == prop).map(|(_, v)| v.clone()))
    } else if value.iter().any(|t| matches!(t, Token::Ident(s) if s.eq_ignore_ascii_case("currentcolor"))) {
        Some(Rc::from(value))
    } else {
        None
    };
    set_current_color_dependency(style, prop, dep);
}

fn set_current_color_dependency(style: &mut ComputedStyle, prop: &'static str, dep: Option<Rc<[Token]>>) {
    let had = style.current_color_deps.as_ref().is_some_and(|d| d.iter().any(|(n, _)| *n == prop));
    if dep.is_none() && !had {
        return;
    }
    let deps = Rc::make_mut(style.current_color_deps.get_or_insert_with(|| Rc::new(Vec::new())));
    deps.retain(|(n, _)| *n != prop);
    if let Some(v) = dep {
        deps.push((prop, v));
    }
    if deps.is_empty() {
        style.current_color_deps = None;
    }
}

fn rollback_removes(winner: &Matched, other: &Matched, kind: Rollback) -> bool {
    let origin = |r: Rank| match r {
        Rank::UaNormal | Rank::UaImportant => 0,
        Rank::ShadowNormal | Rank::ShadowImportant => 1,
        Rank::AuthorNormal | Rank::AuthorImportant => 2,
        Rank::PartNormal | Rank::PartImportant => 3,
    };
    if origin(other.rank) != origin(winner.rank) {
        return false;
    }
    match kind {
        Rollback::Origin => true,
        // !important reverses layer precedence but not the rollback boundary.
        // (Each tree has layers of its own.)
        Rollback::Layer => other.tree == winner.tree && layer_index(other) >= layer_index(winner),
        Rollback::Rule => other.order == winner.order && other.tree == winner.tree,
    }
}

/// Resolve winning rollback declarations in a sorted declaration list.
/// `revert-rule` drops the declarations of the winning rule, including
/// one ordered run of declarations in a nested style block. Gives the
/// declarations left, in the order they apply.
fn rolled_back(local: &[Matched], keyword: impl Fn(usize) -> Option<Rollback>) -> Vec<usize> {
    let mut removed = vec![false; local.len()];
    // `all: revert[-layer]` rolls back every property it wins for: the
    // declarations before it from the same origin (and later layers).
    for i in (0..local.len()).rev() {
        if removed[i] || local[i].decl.name != "all" {
            continue;
        }
        let Some(kind) = keyword(i) else { continue };
        removed[i] = true;
        for j in 0..i {
            let n = local[j].decl.name.as_str();
            if outside_all(n) {
                continue;
            }
            if rollback_removes(&local[i], &local[j], kind) {
                removed[j] = true;
            }
        }
    }
    // Declarations that apply after a later `all`: (declaration, `all`).
    let mut moved: Vec<(usize, usize)> = Vec::new();
    let mut done: Vec<&str> = Vec::new();
    for i in (0..local.len()).rev() {
        let name = local[i].decl.name.as_str();
        if removed[i] || keyword(i).is_none() || done.contains(&name) {
            continue;
        }
        // The winning declaration of `name` (the last one not removed).
        loop {
            let Some(w) = (0..local.len()).rev().find(|&j| !removed[j] && local[j].decl.name == name) else { break };
            let Some(kind) = keyword(w) else { break };
            for j in 0..local.len() {
                if local[j].decl.name != name {
                    continue;
                }
                if rollback_removes(&local[w], &local[j], kind) {
                    removed[j] = true;
                }
            }
            // `all: unset; display: revert`: the property is rolled back
            // past the `all` too, which stays for the other ones.
            let is_all = |j: &usize| !removed[*j] && local[*j].decl.name == "all";
            let rolled = |j: &usize| rollback_removes(&local[w], &local[*j], kind);
            if outside_all(name) || name == "all" {
                continue;
            }
            let Some(last) = (0..w).rev().filter(is_all).find(rolled) else { continue };
            let from = (0..last).rev().filter(is_all).find(|j| !rolled(j)).map_or(0, |j| j + 1);
            moved.retain(|(j, _)| local[*j].decl.name != name);
            let before = moved.len();
            moved.extend((from..last).filter(|&j| !removed[j] && local[j].decl.name == name).map(|j| (j, last)));
            if moved.len() == before && !(last..local.len()).any(|j| !removed[j] && local[j].decl.name == name) {
                // Nothing below declares it: the keyword itself applies, as `unset`.
                removed[w] = false;
                break;
            }
        }
        done.push(name);
    }
    if moved.is_empty() {
        return (0..local.len()).filter(|&i| !removed[i]).collect();
    }
    let mut order = Vec::with_capacity(local.len());
    for i in 0..local.len() {
        if !removed[i] && !moved.iter().any(|(j, _)| *j == i) {
            order.push(i);
        }
        if local[i].decl.name == "all" {
            order.extend(moved.iter().filter(|(j, all)| *all == i && !removed[*j]).map(|(j, _)| *j));
        }
    }
    order
}

/// A property that `all` does not set.
fn outside_all(name: &str) -> bool {
    name.starts_with("--") || name == "direction" || name == "unicode-bidi"
}

fn roll_back(local: &mut Vec<Matched>) {
    let order = rolled_back(local, |i| rollback_keyword(local[i].decl));
    *local = order.into_iter().map(|i| local[i]).collect();
}

/// Apply sorted declarations on top of a style inherited from `parent`.
#[allow(clippy::too_many_arguments)]
fn apply_declarations(
    doc: &Document,
    node: NodeId,
    local: &[Matched],
    vars: &Vars,
    parent: &ComputedStyle,
    root_font_size: f32,
    env: &MediaEnv,
    opts: &StyleOptions,
    is_root: bool,
    pseudo: bool,
    functions: Option<&FunctionSite>,
) -> ComputedStyle {
    // Substitute var() references up front (shared by both passes).
    let attrs = attrs_active();
    let mut resolved: Vec<(&Matched, std::borrow::Cow<[Token]>)> = Vec::with_capacity(local.len());
    let mut substituted_rollback = false;
    for m in local {
        if m.decl.name.starts_with("--") {
            continue;
        }
        if let Some(site) = functions.filter(|_| has_call(&m.decl.value)
            || (attrs && uses_attr(m.decl) && m.decl.value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("type"))))
            || (vars.has_random && m.decl.value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var"))))) {
            let evaluation = site.evaluation(m.tree, local, pseudo).for_property(&m.decl.name);
            let value = substitute_property(&m.decl.value, vars, Some(evaluation))
                .and_then(|v| evaluation.numbers(v))
                .filter(|value| {
                    // An identifier assembled at computed-value time may
                    // still be invalid for the receiving property.
                    !m.decl.value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("ident")))
                        || substituted_value_valid(&m.decl.name, rabbithole_css::function::trim(value)) != Some(false)
                })
                .unwrap_or_else(|| vec![Token::Ident("unset".into())]);
            substituted_rollback |= rabbithole_css::value_rollback_keyword(&value).is_some();
            resolved.push((m, std::borrow::Cow::Owned(value)));
        } else if needs_substitution(&m.decl.value, attrs) && (m.decl.name != "content" || uses_attr(m.decl) || m.decl.value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var")))) {
            // A declaration whose substitution fails, or whose substituted
            // value is not valid for the property, is invalid at computed-value
            // time: it computes as `unset`, it does not fall back to an
            // earlier declaration (CSS Variables 1 §3.1).
            let unset = || vec![Token::Ident("unset".into())];
            // (`env()` fails the same way: CSS Environment Variables 1 §3.)
            let uses_var = m.decl.value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var") || f.eq_ignore_ascii_case("env")));
            let value = match substitute_property(&m.decl.value, vars, None) {
                Some(v) if uses_var && wide_keyword(rabbithole_css::function::trim(&v)).is_none() && substituted_value_valid(&m.decl.name, rabbithole_css::function::trim(&v)) == Some(false) => unset(),
                Some(v) => v,
                None if uses_var => unset(),
                None => continue,
            };
            substituted_rollback |= rabbithole_css::value_rollback_keyword(&value).is_some();
            resolved.push((m, std::borrow::Cow::Owned(value)));
        } else {
            resolved.push((m, std::borrow::Cow::Borrowed(&m.decl.value)));
        }
    }

    // A computed substitution may yield a rollback keyword. Apply the
    // same origin, layer and rule boundaries as for literal keywords.
    if substituted_rollback {
        let matches: Vec<_> = resolved.iter().map(|(m, _)| **m).collect();
        let order = rolled_back(&matches, |i| rabbithole_css::value_rollback_keyword(&resolved[i].1));
        resolved = order.into_iter().map(|i| resolved[i].clone()).collect();
    }

    // `zoom`: an element that changes the effective zoom inherits the
    // parent's lengths in its own (unzoomed) terms.
    let own_zoom = declared_zoom(resolved.iter().map(|(m, v)| (m.decl.name.as_str(), &**v)), parent);
    let zoomed_parent;
    let parent = if own_zoom != 1.0 {
        let explicit = resolved.iter().any(|(_, value)| values::is_ident(value, "inherit"));
        zoomed_parent = parent.zoomed_for_cascade(own_zoom, explicit);
        &zoomed_parent
    } else {
        parent
    };
    let mut style = ComputedStyle::inherit_from(parent);
    style.zoom = own_zoom;
    style.author_widget_style = local.iter().any(|m| {
        !matches!(m.rank, Rank::UaNormal | Rank::UaImportant) && disables_native_appearance(&m.decl.name)
    });
    if !pseudo && matches!(doc.tag(node), Some("input" | "textarea")) {
        // The last declaration of the size decides who sets it.
        let ua_sets = |names: &[&str]| local.iter().rev().find(|m| names.contains(&m.decl.name.as_str()) || m.decl.name == "all").is_some_and(|m| matches!(m.rank, Rank::UaNormal) && m.decl.name != "all");
        style.ua_default_size = ua_sets(&["width", "inline-size"]) as u8 | (ua_sets(&["height", "block-size"]) as u8) << 1;
        // (Bits 4 and 8: sized by a presentational hint, `cols` / `rows`.)
        let hint_sets = |names: &[&str]| local.iter().rev().find(|m| names.contains(&m.decl.name.as_str()) || m.decl.name == "all").is_some_and(|m| m.rank == Rank::AuthorNormal && m.order == 0 && m.decl.name != "all");
        style.ua_default_size |= (hint_sets(&["width", "inline-size"]) as u8) << 2 | (hint_sets(&["height", "block-size"]) as u8) << 3;
    }
    // (`line-height: normal` comes from font metrics: the line heights
    // are only computed for declarations with `lh` units.)
    let height_units = rabbithole_css::tokenizer::font_height_units_seen();
    let uses_lh = height_units && resolved.iter().any(|(_, value)| value.iter().any(|t| matches!(t, Token::Dimension(_, u) if u.eq_ignore_ascii_case("lh"))));
    // (Custom properties too: a registered one computes its `cap`.)
    let uses_cap = height_units && (resolved.iter().any(|(_, value)| crate::values::uses_cap_unit(value))
        || local.iter().any(|m| crate::values::uses_cap_unit(&m.decl.value)));
    if uses_cap {
        crate::values::set_element_cap(parent);
    }
    // Pass 1: font-size (em resolves against the parent's font-size) and
    // color-scheme (system colors and light-dark() use the final scheme).
    let (pch, pex, pic) = crate::values::font_units(parent);
    let parent_ctx = LengthContext {
        font_size: parent.computed_font_size(),
        root_font_size,
        viewport_w: env.width,
        viewport_h: env.height,
        ch: pch,
        ex: pex,
        ic: pic,
        lh: if uses_lh { parent.line_height_px() } else { 0.0 },
        zoom: style.effective_zoom,
    };
    // (Whether a font size is declared, and the size of an absolute
    // keyword: both depend on the final family, see below.)
    let mut size_declared = false;
    let mut size_keyword = None;
    crate::values::set_calc_context(parent_ctx);
    for (matched, value) in &resolved {
        match matched.decl.name.as_str() {
            name @ ("font-size" | "font") => {
                if let Some(size) = declared_font_size(name, value) {
                    size_declared = true;
                    size_keyword = apply_font_size(&size, &mut style, parent, &parent_ctx);
                }
            }
            "color-scheme" => {
                let ctx = ApplyCtx { len: parent_ctx, pseudo, base: matched.base, document_base: opts.document_base, resolve: opts.resolve_url };
                apply_property("color-scheme", value, &mut style, parent, &ctx);
                if wide_keyword(value) == Some(Wide::Initial) {
                    style.color_scheme_dark = rabbithole_css::media::color_scheme().page_dark;
                }
            }
            "all" => {
                if let Some(keyword) = wide_keyword(value) {
                    style.color_scheme_dark = if keyword == Wide::Initial { rabbithole_css::media::color_scheme().page_dark } else { parent.color_scheme_dark };
                    size_keyword = apply_font_size(value, &mut style, parent, &parent_ctx);
                    size_declared = size_keyword.is_some();
                }
            }
            _ => {}
        }
    }
    // The element's font (for `ch` / `ex`): family, weight and style
    // applied ahead of the other declarations (applied again in order).
    // (Most elements declare none of them and keep the parent's font.)
    let names_font = |name: &str| matches!(name, "font" | "font-family" | "font-weight" | "font-style" | "font-stretch" | "font-width" | "all");
    let mut font_probe = (uses_lh || resolved.iter().any(|(m, _)| names_font(&m.decl.name))).then(|| style.clone());
    if let Some(probe) = &mut font_probe {
        for (matched, value) in &resolved {
            let name = matched.decl.name.as_str();
            if names_font(name) {
                let name = if name == "all" { "font" } else { name };
                let ctx = ApplyCtx { len: parent_ctx, pseudo, base: matched.base, document_base: opts.document_base, resolve: opts.resolve_url };
                apply_property(name, value, probe, parent, &ctx);
            }
        }
    }
    // The generic `monospace` alone has a 13px `medium` (as in browsers):
    // keyword sizes use it, and an inherited size scales when the family
    // switches to or from it.
    let mono = font_probe.as_ref().unwrap_or(&style).font_monospace_only;
    if size_declared {
        style.font_size_keyword = size_keyword.is_some();
    }
    if let Some(px) = size_keyword {
        if mono {
            style.font_size = px * MONO_SCALE;
        }
    } else if !size_declared && style.font_size_keyword && mono != parent.font_monospace_only {
        style.font_size = if mono { parent.computed_font_size() * MONO_SCALE } else { parent.computed_font_size() / MONO_SCALE };
    }
    let (ch, ex, ic) = match &font_probe {
        Some(probe) => crate::values::font_units(probe),
        None => (pch, pex, pic),
    };
    if uses_cap {
        crate::values::set_element_cap(font_probe.as_ref().unwrap_or(&style));
    }
    // The element's line height (for `lh`): its own `line-height`, whose
    // `lh` units refer to the parent's.
    let lh = if let Some(mut font_probe) = font_probe.filter(|_| uses_lh) {
        font_probe.font_size = style.font_size;
        let probe_ctx = LengthContext { font_size: style.font_size, ch, ex, ic, ..parent_ctx };
        for (matched, value) in &resolved {
            if matched.decl.name == "line-height" {
                let ctx = ApplyCtx { len: probe_ctx, pseudo, base: matched.base, document_base: opts.document_base, resolve: opts.resolve_url };
                apply_property("line-height", value, &mut font_probe, parent, &ctx);
            }
        }
        match font_probe.line_height_number {
            Some(n) => n * style.font_size,
            None => font_probe.line_height_px(),
        }
    } else {
        0.0
    };

    // Pass 2: everything else.
    let len = LengthContext {
        font_size: style.font_size,
        root_font_size: if is_root { style.unzoomed_font_size() } else { root_font_size },
        viewport_w: env.width,
        viewport_h: env.height,
        ch,
        ex,
        ic,
        lh,
        zoom: style.effective_zoom,
    };
    // `color` first: `currentcolor` in every other property (borders,
    // backgrounds, shadows...) is the element's final color, whatever the
    // declaration order. (In `color` itself it is the parent's.)
    let scheme_dark = style.color_scheme_dark;
    let settled_size = (style.font_size, style.font_size_keyword);
    let previous_scheme = crate::values::set_scheme_dark(scheme_dark);
    crate::values::set_current_color(Some(parent.color));
    crate::color_model::set_current(parent.color_components.as_ref().map(|c| c.0));
    crate::color_model::set_font_size(len.font_size);
    crate::values::set_calc_context(len);
    // (`AccentColorText` in `color` needs the accent first.)
    crate::values::set_accent(parent.accent_color);
    for (matched, value) in &resolved {
        if matched.decl.name == "accent-color" {
            let ctx = ApplyCtx { len, pseudo, base: matched.base, document_base: opts.document_base, resolve: opts.resolve_url };
            apply_property("accent-color", value, &mut style, parent, &ctx);
        }
    }
    crate::values::set_accent(style.accent_color);
    for (matched, value) in &resolved {
        let name = matched.decl.name.as_str();
        if matches!(name, "color" | "writing-mode" | "-webkit-writing-mode" | "direction") {
            let ctx = ApplyCtx { len, pseudo, base: matched.base, document_base: opts.document_base, resolve: opts.resolve_url };
            apply_property(name, value, &mut style, parent, &ctx);
        } else if name == "all" {
            let ctx = ApplyCtx { len, pseudo, base: matched.base, document_base: opts.document_base, resolve: opts.resolve_url };
            apply_property("color", value, &mut style, parent, &ctx);
            apply_property("writing-mode", value, &mut style, parent, &ctx);
        }
    }
    crate::values::set_current_color(Some(style.color));
    crate::color_model::set_current(style.color_components.as_ref().map(|c| c.0));
    // `accent-color` next: `AccentColor` and `AccentColorText` resolve
    // against it (the inherited one in `accent-color` itself).
    crate::values::set_accent(parent.accent_color);
    for (matched, value) in &resolved {
        if matched.decl.name == "accent-color" {
            let ctx = ApplyCtx { len, pseudo, base: matched.base, document_base: opts.document_base, resolve: opts.resolve_url };
            apply_property("accent-color", value, &mut style, parent, &ctx);
        }
    }
    crate::values::set_accent(style.accent_color);
    crate::values::set_vertical_writing_mode(style.writing_mode.is_vertical());
    for (i, (matched, value)) in resolved.iter().enumerate() {
        let name = match matched.decl.name.as_str() {
            "-webkit-animation" => "animation",
            "-webkit-animation-name" => "animation-name",
            name => name,
        };
        if matches!(name, "font-size" | "color" | "writing-mode" | "-webkit-writing-mode" | "direction" | "color-scheme") {
            continue;
        }
        if matches!(name, "animation" | "animation-name") && wide_keyword(value).is_none() {
            let scope = custom_functions::declaration_scope(doc, node, matched.tree);
            crate::props::misc::apply_animation_names(name, &values::components(value), &mut style, scope);
        } else if name.starts_with("font") {
            // (Font-relative units in font properties are the parent's.)
            crate::values::set_calc_context(parent_ctx);
            let ctx = ApplyCtx { len, pseudo, base: matched.base, document_base: opts.document_base, resolve: opts.resolve_url };
            apply_property(name, value, &mut style, parent, &ctx);
            crate::values::set_calc_context(len);
        } else {
            let ctx = ApplyCtx { len, pseudo, base: matched.base, document_base: opts.document_base, resolve: opts.resolve_url };
            apply_property(name, value, &mut style, parent, &ctx);
        }
        // A shape's presentation attributes are read directly to keep
        // charts shareable. Only explicit CSS auto needs disambiguating.
        if !pseudo && matches!(name, "width" | "height" | "inline-size" | "block-size")
            && (values::is_ident(value, "auto") || wide_keyword(value).is_some())
            && doc.element(node).is_some_and(|e| e.ns == rabbithole_dom::Namespace::Svg) {
            let mapped = logical_to_physical(name, style.writing_mode, style.direction == Direction::Rtl);
            match mapped.as_deref().unwrap_or(name) {
                "width" if style.width.is_auto() => style.svg_geometry.get_or_insert_with(Default::default).width_auto = true,
                "height" if style.height.is_auto() => style.svg_geometry.get_or_insert_with(Default::default).height_auto = true,
                _ => {}
            }
        }
        if let Some(prop) = current_color_longhand(name) {
            track_current_color(&mut style, parent, prop, value);
        } else if name == "background" {
            track_current_color(&mut style, parent, "background-color", &background_shorthand_color(value));
            track_current_color(&mut style, parent, "background", &image_current_color(value));
        } else if name == "background-image" {
            track_current_color(&mut style, parent, "background-image", &image_current_color(value));
        }
        if name == "all" {
            // (What was settled before this pass, in cascade order.)
            style.color_scheme_dark = scheme_dark;
            (style.font_size, style.font_size_keyword) = settled_size;
            for (other, value) in &resolved[i + 1..] {
                if matches!(other.decl.name.as_str(), "color" | "writing-mode" | "-webkit-writing-mode") {
                    let ctx = ApplyCtx { len, pseudo, base: other.base, document_base: opts.document_base, resolve: opts.resolve_url };
                    apply_property(&other.decl.name, value, &mut style, parent, &ctx);
                }
            }
        }
    }

    // Inherited values computed from the parent's `currentcolor` take this
    // element's color instead.
    if let Some(deps) = style.current_color_deps.clone() {
        for (prop, value) in deps.iter() {
            if parent.current_color_deps.as_ref().is_some_and(|p| p.iter().any(|(n, v)| n == prop && Rc::ptr_eq(v, value))) {
                let ctx = ApplyCtx { len, pseudo, base: None, document_base: opts.document_base, resolve: opts.resolve_url };
                apply_property(prop, value, &mut style, parent, &ctx);
            }
        }
    }
    crate::values::set_current_color(None);
    crate::color_model::set_current(None);
    crate::values::set_accent(None);
    crate::values::set_vertical_writing_mode(false);
    crate::values::set_scheme_dark(previous_scheme);
    // `text-align: match-parent` on the root computes to `start`.
    if is_root && style.text_align != TextAlign::Start && resolved.iter().any(|(matched, v)| matched.decl.name == "text-align" && values::components(v).first().is_some_and(|c| values::is_ident(c, "match-parent"))) {
        style.text_align = TextAlign::Start;
    }
    props::timeline::finish(&mut style);
    resolve_borders(&mut style);
    // The legacy box properties (`-webkit-box-orient`, `-webkit-box-pack`,
    // `-webkit-box-align`, `-webkit-box-flex`) only exist on a `display: -webkit-box` element; on
    // any other box they are ignored (not aliases of the flex properties).
    if style.webkit_box {
        if let Some(direction) = style.webkit_box_orient {
            style.flex_direction = direction;
        }
        if let Some(pack) = style.webkit_box_pack {
            style.justify_content_flags = AlignFlags::default();
            style.justify_content = pack;
        }
        if let Some(align) = style.webkit_box_align {
            style.align_items_flags = AlignFlags::default();
            style.align_items = align;
        }
    }
    if parent.webkit_box {
        if let Some(flex) = style.webkit_box_flex {
            style.flex_grow = flex;
        }
    }
    // `-webkit-line-clamp` only clamps a vertical `-webkit-box`, which is
    // then laid out as a block of lines (like Blink); the standard
    // `line-clamp` clamps any block container.
    if style.continuation != Continuation::Normal && (style.max_lines.is_some() || style.max_lines_auto) {
        let vertical_box = style.webkit_box && style.flex_direction == FlexDirection::Column;
        if vertical_box {
            style.display = if style.display == Display::InlineFlex { Display::InlineBlock } else { Display::FlowRoot };
        }
        if vertical_box || style.continuation != Continuation::Legacy {
            style.line_clamp = Some(style.max_lines.unwrap_or(u32::MAX));
            style.line_clamp_auto = style.max_lines_auto;
        }
    }
    // Named font-variant-alternates follow the element's font families.
    crate::props::text::resolve_alternates(&mut style);
    // `font-size-adjust` (CSS Fonts 5 §2.4): the used size keeps the chosen
    // metric at value × computed size (em lengths above used the computed
    // size).
    style.font_size_unadjusted = None;
    if let Some((metric, value)) = style.font_size_adjust {
        let (ch, ex, ic) = crate::values::font_units(&style);
        let aspect = match metric {
            FontSizeAdjust::ExHeight => Some(ex),
            FontSizeAdjust::ChWidth => Some(ch),
            FontSizeAdjust::IcWidth | FontSizeAdjust::IcHeight => Some(ic),
            FontSizeAdjust::CapHeight => crate::values::font_cap_height(&style),
        };
        if let Some(a) = aspect.filter(|a| *a > 0.0) {
            match value {
                Some(value) => {
                    let computed = style.font_size;
                    style.font_size_unadjusted = Some(computed);
                    style.font_size = (computed * value / a).max(0.0);
                }
                // `from-font` computes to the first font's own ratio,
                // which descendants inherit (the size stays).
                None => style.font_size_adjust = Some((metric, Some(a))),
            }
        }
    }
    style.resolve_spacing_pct();
    // A unitless line height scales with this element's font size (also
    // when inherited).
    if let Some(n) = style.line_height_number {
        style.line_height = Some((n * style.font_size).max(0.0));
    }

    // Top-layer elements and their backdrops are positioned and blockified.
    // Backdrops do not themselves have an active overlay.
    style.overlay = !pseudo && doc.top_layer.contains(&node);
    let backdrop = pseudo && local.first().is_some_and(|m| m.pseudo == Some(PseudoElement::Backdrop));
    if style.overlay || backdrop {
        if !matches!(style.position, Position::Absolute | Position::Fixed) {
            style.position = Position::Absolute;
        }
        if style.display == Display::Contents {
            style.display = Display::Block;
        }
    }

    // CSS Display 3, Appendix B: these HTML elements have no contents
    // that can be promoted to boxes in their parent's formatting context.
    if !pseudo && style.display == Display::Contents && doc.element(node).is_some_and(|e| {
        e.ns == rabbithole_dom::Namespace::Html && matches!(e.tag.as_str(),
            "br" | "wbr" | "meter" | "progress" | "canvas" | "embed" | "object" | "audio" |
            "iframe" | "img" | "video" | "frame" | "frameset" | "input" | "textarea" | "select")
    }) {
        style.display = Display::None;
    }

    // Only the used display is adjusted for atomic inline controls
    // and replaced table parts. Blockification still affects both.
    let mut computed_display = style.display;
    // An element whose box is always a block container makes an atomic
    // inline for `display: inline` (CSS Display §2.5).
    if !pseudo && style.display == Display::Inline && matches!(doc.tag(node), Some("button" | "fieldset" | "textarea")) {
        style.display = Display::InlineBlock;
    }

    // Blockification (CSS Display §2.7): the root, out-of-flow and floated
    // boxes, and the children of flex/grid containers (flex/grid items,
    // including their ::before/::after).
    if !pseudo && matches!(doc.tag(node), Some("img" | "input" | "select" | "textarea" | "video" | "audio" | "canvas" | "iframe" | "embed" | "object" | "image")) {
        // A replaced element with a table display type is handled as
        // `block` (for `table`) or `inline` (CSS Tables 3 §2.1).
        style.display = match style.display {
            Display::Table => Display::Block,
            Display::TableCell | Display::TableRow | Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup
            | Display::TableCaption | Display::TableColumn | Display::TableColumnGroup => Display::Inline,
            d => d,
        };
    }
    if matches!(style.display, Display::TableColumn | Display::TableColumnGroup) {
        // `writing-mode` and `direction` do not apply to table columns and
        // column groups (CSS Writing Modes 3 §3.1, §2.1).
        style.writing_mode = parent.writing_mode;
        style.writing_sideways = parent.writing_sideways;
        style.direction = parent.direction;
    }
    style.display_before_blockification = style.display;
    // (A child of a `display: contents` element is an item of the flex or
    // grid container that element sits in.)
    style.box_parent_display = if parent.display == Display::Contents { parent.box_parent_display } else { parent.display };
    let in_flex_or_grid = !is_root && matches!(style.box_parent_display, Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid);
    let both = is_root || in_flex_or_grid || style.position == Position::Absolute || style.position == Position::Fixed || style.float != Float::None;
    // (The legend of a fieldset is laid out as a block, whatever it computes to.)
    let legend = || !pseudo && style.display != Display::Block && doc.tag(node) == Some("legend") && doc.parent(node).is_some_and(|p| doc.tag(p) == Some("fieldset"));
    if both || legend() {
        let blockify = |display| match display {
            Display::Inline | Display::InlineBlock | Display::TableCell | Display::TableRow | Display::TableRowGroup
            | Display::TableHeaderGroup | Display::TableFooterGroup | Display::TableCaption | Display::TableColumn
            | Display::TableColumnGroup if !is_root => Display::Block,
            Display::Inline | Display::InlineBlock => Display::Block,
            Display::InlineFlex => Display::Flex,
            Display::InlineGrid => Display::Grid,
            Display::InlineTable => Display::Table,
            Display::Contents if is_root => Display::Block,
            d => d,
        };
        style.display = blockify(style.display);
        if both {
            computed_display = blockify(computed_display);
        }
    }
    style.computed_display = (computed_display != style.display).then_some(computed_display);
    apply_decorations(&mut style, parent);
    // A flex or grid item with a z-index other than `auto` is a stacking
    // context even when it is not positioned (CSS Flexbox §4.3, Grid §9.5):
    // e.g. Material text fields raise the `<input>` above the absolutely
    // positioned outline drawn over it.
    if in_flex_or_grid && style.z_index.is_some() && !matches!(style.position, Position::Absolute | Position::Fixed) {
        style.creates_stacking_context = true;
    }
    style.document_element = !pseudo && doc.parent(node) == Some(Document::ROOT);
    // `will-change` naming a property that would create a stacking context
    // or a containing block does so already (CSS Will Change 1 §2).
    if let Some(list) = style.rare.as_ref().and_then(|r| r.will_change().cloned()) {
        let (stacking, cb, abs_cb) = ComputedStyle::will_change_effects(&list);
        let z_index = list.split(',').any(|n| n.trim().eq_ignore_ascii_case("z-index"));
        let z_applies = style.position != Position::Static || in_flex_or_grid;
        if stacking || (z_index && z_applies) {
            style.creates_stacking_context = true;
        }
        // (The root's filter and the like belong to the viewport.)
        style.will_change_cb = cb && !is_root;
        style.will_change_abs_cb = abs_cb && !is_root;
    }
    // An element with a `view-transition-name` is a stacking context (CSS
    // View Transitions 1 §2.1), transition or not.
    if !pseudo && props::keyword_props::has_view_transition_name(&style) {
        style.creates_stacking_context = true;
    }
    // A box with a hidden back face in a 3D rendering context is a plane of
    // its own (as in browsers: it paints as a stacking context).
    if style.transform3d.as_ref().is_some_and(|t| t.backface_hidden) && parent.preserves_3d() {
        style.creates_stacking_context = true;
    }
    // Properties declared `!important` win over animations (CSS Cascade 4
    // §6.1): remembered for the animation overlay of animated elements.
    if local.iter().any(|m| m.rank >= Rank::PartImportant && (!style.animations.is_empty() || m.decl.name.starts_with("--"))) {
        let names: Vec<String> = local.iter().filter(|m| m.rank >= Rank::PartImportant).map(|m| m.decl.name.clone()).collect();
        style.important = Some(Rc::new(names));
    }
    props::background::finalize(&mut style);
    style
}

/// The decorations on an element's text (CSS Text Decoration 3 §2.1):
/// those propagated from the parent, unless the element is out of flow or
/// an atomic inline (they do not propagate into those), plus its own
/// `text-decoration-line`, drawn with its own color, style and thickness.
pub fn apply_decorations(style: &mut ComputedStyle, parent: &ComputedStyle) {
    let blocks = matches!(style.position, Position::Absolute | Position::Fixed)
        || style.float != Float::None
        || matches!(style.display, Display::InlineBlock | Display::InlineTable | Display::InlineFlex | Display::InlineGrid);
    style.applied_decorations = if blocks { Vec::new() } else { parent.applied_decorations.clone() };
    // A shifted descendant moves away from each decorating ancestor.
    // Its own decoration starts at the descendant's baseline below.
    let raise = style.inline_baseline_raise();
    if raise != 0.0 {
        for d in &mut style.applied_decorations {
            d.baseline_shift += raise;
        }
    }
    // (A `display: contents` element has no box to decorate: its decoration
    // does not reach its children.)
    if style.text_decoration.any() && style.display != Display::Contents {
        let fs = style.font_size;
        let underline_offset = match style.text_underline_offset {
            UnderlineOffset::Auto => None,
            UnderlineOffset::Px(v) => Some(v),
            UnderlineOffset::Percent(p) => Some(fs * p / 100.0),
        };
        // The used currentColor follows the ink of the decorating box.
        // Its computed text-decoration-color remains the foreground color.
        let color = style.text_decoration_color.unwrap_or_else(|| {
            let stroke = style.text_stroke();
            stroke.color.filter(|c| stroke.width > 0.0 && !c.is_transparent())
                .or(style.text_fill_color).unwrap_or(style.color)
        });
        style.applied_decorations.push(AppliedDecoration {
            lines: style.text_decoration,
            color,
            style: style.text_decoration_style,
            thickness: style.text_decoration_thickness,
            from_font: style.text_decoration_thickness_from_font,
            underline_offset,
            underline_position: style.text_underline_position,
            font_size: fs,
            font_family: style.font_family,
            font_family_list: style.font_family_list.clone(),
            font_weight: style.font_weight,
            font_style: style.font_style,
            baseline_shift: 0.0,
            inset: style.text_decoration_inset,
        });
    }
}

/// `sibling-index()` or `sibling-count()`, which a keyframe computes
/// against the animated element like a custom function.
pub fn uses_tree_counting(value: &[Token]) -> bool {
    value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("sibling-index") || f.eq_ignore_ascii_case("sibling-count")))
}

pub(crate) fn resolve_keyframe_functions(
    doc: &Document,
    node: NodeId,
    scope: Option<NodeId>,
    declarations: &[Declaration],
    vars: &Vars,
    scopes: &ScopeIndex,
    env: &MediaEnv,
    state: &rabbithole_css::MatchState,
    source: &StyledSoFar<'_>,
) -> Vec<Declaration> {
    let budget = std::cell::Cell::new(65_536);
    let functions = FunctionSite::for_element(doc, node, scopes, env, state, Some(source), &budget);
    let evaluation = functions.evaluation_in_scope(scope, &[], false);
    let _attrs = AttrScope::enter(doc, node);
    declarations.iter().filter_map(|decl| {
        let mut decl = decl.clone();
        // (A custom property's count is computed with its registration,
        // and again when the siblings change.)
        if has_call(&decl.value) || !decl.name.starts_with("--") && uses_tree_counting(&decl.value) {
            let property = evaluation.for_property(&decl.name);
            let tokens = substitute_property(&decl.value, vars, Some(property))?;
            decl.value = if !decl.name.starts_with("--") || crate::registered::lookup(&decl.name).is_some_and(|r| !r.syntax.is_universal()) {
                property.numbers(tokens)?
            } else { tokens };
        }
        Some(decl)
    }).collect()
}

/// Does a value have a `var()` or an `env()`?
pub(crate) fn uses_var(value: &[Token]) -> bool {
    value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var") || f.eq_ignore_ascii_case("env")))
}

/// The declarations of a keyframe with the custom properties of its element
/// (`vars`) and of the keyframe itself put in for `var()`, and `env()`
/// resolved. What cannot be resolved, or is not valid for the property then,
/// computes as `unset`, as in the cascade (CSS Variables 1 §3.1). `custom`:
/// also in the values of custom properties; those stay as written if invalid.
pub(crate) fn resolve_keyframe_vars(doc: &Document, node: NodeId, declarations: &[Declaration], vars: &Rc<Vars>, custom: bool) -> Vec<Declaration> {
    // (Registered ones animate: their current value is in `vars` already.)
    let own: Vec<&Declaration> = declarations.iter()
        .filter(|d| d.name.starts_with("--") && !d.important && crate::registered::lookup(&d.name).is_none() && wide_keyword(rabbithole_css::function::trim(&d.value)).is_none())
        .collect();
    let layered;
    let vars = if own.is_empty() {
        &**vars
    } else {
        let mut layer = Vars::child_of(vars);
        for d in own {
            layer.insert(&d.name, Rc::from(d.value.as_slice()));
        }
        layered = layer;
        &layered
    };
    let _attrs = AttrScope::enter(doc, node);
    declarations.iter().map(|d| {
        let mut d = d.clone();
        let is_custom = d.name.starts_with("--");
        // (No browser takes one in a keyframe's timing function: it falls back
        // to the animation's own.)
        if !uses_var(&d.value) || is_custom && !custom || d.name.starts_with("animation-") {
            return d;
        }
        let value = substitute_property(&d.value, vars, None).filter(|v| {
            let v = rabbithole_css::function::trim(v);
            is_custom || wide_keyword(v).is_some() || supports_declaration(&d.name, v) != Some(false)
        });
        match value {
            Some(v) => d.value = v,
            None if is_custom => {}
            None => d.value = vec![Token::Ident("unset".into())],
        }
        d
    }).collect()
}

/// The style `base` with `decls` (e.g. one `@keyframes` frame) applied
/// on top, as the cascade would apply them after the element's own
/// declarations. Declarations with a `var()` are dropped: see
/// [`crate::restyle::StyleEngine::resolve_keyframe_vars`].
pub fn apply_over(base: &ComputedStyle, parent: &ComputedStyle, decls: &[Declaration], root_font_size: f32, viewport: (f32, f32)) -> ComputedStyle {
    apply_over_resolving(base, parent, decls, root_font_size, viewport, &|raw| Some(raw.to_string()))
}

/// Apply animation declarations using the URL resolver for their origin.
/// Script effects use the document base, CSS rules their stylesheet.
pub fn apply_over_resolving(
    base: &ComputedStyle, parent: &ComputedStyle, decls: &[Declaration],
    root_font_size: f32, viewport: (f32, f32), resolve: &dyn Fn(&str) -> Option<String>,
) -> ComputedStyle {
    let mut style = base.clone();
    let uses_lh = decls.iter().any(|d| d.value.iter().any(|t| matches!(t, Token::Dimension(_, u) if u.eq_ignore_ascii_case("lh"))));
    let line_height = |s: &ComputedStyle| if uses_lh { s.line_height_px() } else { 0.0 };
    // (`revert-layer` in a keyframe rolls back the animation origin, leaving
    // the underlying value, presentational hints included: CSS Cascade 5
    // §7.3.4.)
    let active = |d: &&Declaration| !d.name.starts_with("--") && !d.value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var")))
        && !matches!(rabbithole_css::function::trim(&d.value), [Token::Ident(k)] if k.eq_ignore_ascii_case("revert-layer"));
    let mut font = decls.iter().filter(|d| matches!(d.name.as_str(), "font" | "font-size") && active(d)).peekable();
    if font.peek().is_some() {
        // A size in a keyframe is relative to the parent. Other em lengths
        // (including line-height) resolve against the winning size, even
        // when they precede the size declaration in the same frame.
        let (ch, ex, ic) = crate::values::font_units(parent);
        let zratio = if parent.effective_zoom > 0.0 { base.effective_zoom / parent.effective_zoom } else { 1.0 };
        let pctx = LengthContext { zoom: base.effective_zoom, font_size: parent.computed_font_size() * zratio, root_font_size, viewport_w: viewport.0, viewport_h: viewport.1, ch, ex, ic, lh: line_height(parent) };
        crate::values::set_calc_context(pctx);
        let mut size_keyword = None;
        for d in font {
            if let Some(size) = declared_font_size(&d.name, &d.value) {
                size_keyword = apply_font_size(&size, &mut style, parent, &pctx);
                style.font_size_keyword = size_keyword.is_some();
            }
        }
        if let Some(px) = size_keyword {
            let mut probe = style.clone();
            let ctx = ApplyCtx { len: pctx, pseudo: false, base: None, document_base: "", resolve: &|_, url| resolve(url) };
            for d in decls.iter().filter(|d| matches!(d.name.as_str(), "font" | "font-family") && active(d)) {
                apply_property(&d.name, &d.value, &mut probe, parent, &ctx);
            }
            if probe.font_monospace_only {
                style.font_size = px * MONO_SCALE;
            }
        }
    }
    let uses_cap = decls.iter().any(|d| crate::values::uses_cap_unit(&d.value));
    if uses_cap {
        crate::values::set_element_cap(&style);
    }
    let (ch, ex, ic) = crate::values::font_units(&style);
    let len = LengthContext { zoom: style.effective_zoom, font_size: style.font_size, root_font_size, viewport_w: viewport.0, viewport_h: viewport.1, ch, ex, ic, lh: line_height(&style) };
    let ctx = ApplyCtx { len, pseudo: false, base: None, document_base: "", resolve: &|_, url| resolve(url) };
    crate::values::set_calc_context(len);
    for d in decls.iter().filter(active) {
        if d.name == "font-size" {
            continue;
        }
        if d.name == "zoom" {
            style.zoom = declared_zoom(std::iter::once((d.name.as_str(), d.value.as_slice())), parent);
            continue;
        }
        apply_property(&d.name, &d.value, &mut style, parent, &ctx);
    }
    if decls.iter().any(|d| d.name.starts_with("text-") || d.name == "color") {
        apply_decorations(&mut style, parent);
    }
    resolve_borders(&mut style);
    style.resolve_spacing_pct();
    style
}


// ---------------------------------------------------------------- font-face

pub(crate) fn collect_font_faces(author: &[Stylesheet], env: &MediaEnv, opts: &StyleOptions) -> Vec<FontFace> {
    let mut out = Vec::new();
    for sheet in author {
        sheet.visit_active_rules_with_base(env, &mut |rule, base| {
            let Rule::FontFace(decls) = rule else { return };
            if let Some(mut f) = parse_font_face(decls, base.unwrap_or(opts.document_base), opts) {
                f.from_script = sheet.from_script();
                out.push(f);
            }
        });
    }
    out
}

fn parse_font_face(decls: &[Declaration], base: &str, opts: &StyleOptions) -> Option<FontFace> {
    let mut family = None;
    let mut sources = Vec::new();
    let mut weight = (400u16, 400u16);
    let mut italic = false;
    let mut stretch = (100u16, 100u16);
    let mut display = "auto".to_string();
    let mut unicode_range = None;
    let mut feature_settings = Vec::new();
    let mut metric_overrides = rabbithole_gfx::MetricOverrides::default();
    for d in decls {
        let comps = values::components(&d.value);
        match d.name.as_str() {
            "font-family" => {
                let names = props::text::family_names(&comps);
                family = names.into_iter().next().map(|n| n.trim_matches('"').to_string()).or_else(|| {
                    comps.first().and_then(|c| match c {
                        [Token::String(s)] | [Token::Ident(s)] => Some(s.clone()),
                        _ => None,
                    })
                });
            }
            "src" => {
                for item in values::split_commas(&comps) {
                    let mut url = None;
                    let mut format = None;
                    let mut local = false;
                    let mut tech_unsupported = false;
                    let mut options = None;
                    for c in &item {
                        if let Some((u, m)) = rabbithole_css::urls::parse_url(c) {
                            if url.is_some() {
                                url = None;
                                break;
                            }
                            options = rabbithole_css::urls::UrlRequest::new(m, (base != opts.document_base).then_some(base));
                            url = Some(u.to_string());
                        } else if let Some(f) = props::fn_name(c) {
                            match f.as_str() {
                                "url" | "src" => {
                                    url = None;
                                    break;
                                }
                                "local" => local = true,
                                "format" | "tech" => {
                                    if f == "tech" {
                                        for arg in props::fn_args(c) {
                                            let ok = matches!(arg.first(), Some([Token::Ident(k)]) if rabbithole_css::supports::font_tech_supported(k));
                                            if !ok {
                                                tech_unsupported = true;
                                            }
                                        }
                                    }
                                    if f == "format" {
                                        format = props::fn_args(c).first().and_then(|a| a.first()).and_then(|t| match t {
                                            [Token::String(s)] | [Token::Ident(s)] => Some(s.to_ascii_lowercase()),
                                            _ => None,
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    if local || tech_unsupported {
                        continue;
                    }
                    if let Some(u) = url.filter(|u| !u.is_empty() && !u.starts_with('#')) {
                        let abs = (opts.resolve_url)(base, &u).unwrap_or(u);
                        sources.push(FontSource { url: abs, format, options });
                    }
                }
            }
            "font-weight" => {
                let ws: Vec<u16> = comps
                    .iter()
                    .filter_map(|c| {
                        if let Some(n) = values::number(c) {
                            Some((n.round() as i32).clamp(1, 1000) as u16)
                        } else {
                            match values::ident(c)?.as_str() {
                                "normal" => Some(400),
                                "bold" => Some(700),
                                _ => None,
                            }
                        }
                    })
                    .collect();
                match ws.len() {
                    1 => weight = (ws[0], ws[0]),
                    2 => weight = (ws[0].min(ws[1]), ws[0].max(ws[1])),
                    _ => {}
                }
            }
            "font-style" => {
                italic = comps.iter().any(|c| matches!(values::ident(c).as_deref(), Some("italic" | "oblique")));
            }
            "font-stretch" | "font-width" => {
                let ws: Vec<u16> = comps.iter().filter_map(|c| values::font_stretch(c)).collect();
                if ws.len() == comps.len() {
                    match ws[..] {
                        [w] => stretch = (w, w),
                        [a, b] => stretch = (a.min(b), a.max(b)),
                        _ => {}
                    }
                }
            }
            "font-display" => {
                if let Some(k) = comps.first().and_then(|c| values::ident(c)) {
                    display = k;
                }
            }
            "unicode-range" => {
                // Rebuild the text: the generic tokenizer splits `U+0000-00FF`
                // into idents/numbers, so re-join and parse per comma item.
                let mut text = String::new();
                for t in &d.value {
                    match t {
                        Token::Ident(s) => text.push_str(s),
                        Token::Number(n, _) => text.push_str(&format!("{n}")),
                        Token::Dimension(v, u) => text.push_str(&format!("{v}{u}")),
                        Token::Percentage(p) => text.push_str(&format!("{p}%")),
                        Token::Delim(c) => text.push(*c),
                        Token::Comma => text.push(','),
                        _ => {}
                    }
                }
                let ranges: Vec<(u32, u32)> = text.split(',').filter_map(parse_unicode_range).collect();
                if !ranges.is_empty() {
                    unicode_range = Some(ranges);
                }
            }
            "font-feature-settings" => {
                let comps = values::components(&d.value);
                if let Some(f) = crate::props::text::parse_feature_settings(&comps) {
                    feature_settings = f;
                }
            }
            // CSS Fonts 4 §4.11: `normal | <percentage [0,∞]>`, of the
            // used font size.
            name @ ("ascent-override" | "descent-override" | "line-gap-override") => {
                let value = match d.value.iter().filter(|t| !matches!(t, Token::Whitespace)).collect::<Vec<_>>()[..] {
                    [Token::Ident(k)] if k.eq_ignore_ascii_case("normal") => Some(None),
                    [Token::Percentage(p)] if *p >= 0.0 => Some(Some(*p / 100.0)),
                    _ => None,
                };
                if let Some(v) = value {
                    match name {
                        "ascent-override" => metric_overrides.ascent = v,
                        "descent-override" => metric_overrides.descent = v,
                        _ => metric_overrides.line_gap = v,
                    }
                }
            }
            _ => {}
        }
    }
    Some(FontFace { family: family?, sources, weight, italic, stretch, display, unicode_range, feature_settings, metric_overrides, from_script: false })
}

/// `U+0025-00FF`, `U+4??`, `U+20AC` (also tolerates a missing `+`, which
/// the tokenizer may have swallowed into a signed number).
fn parse_unicode_range(text: &str) -> Option<(u32, u32)> {
    let t = text.trim().to_ascii_uppercase();
    let body = t.strip_prefix('U')?;
    let body = body.strip_prefix('+').unwrap_or(body);
    if body.is_empty() {
        return None;
    }
    if let Some((a, b)) = body.split_once('-') {
        return Some((u32::from_str_radix(a, 16).ok()?, u32::from_str_radix(b, 16).ok()?));
    }
    if body.contains('?') {
        let lo = body.replace('?', "0");
        let hi = body.replace('?', "F");
        return Some((u32::from_str_radix(&lo, 16).ok()?, u32::from_str_radix(&hi, 16).ok()?));
    }
    let v = u32::from_str_radix(body, 16).ok()?;
    Some((v, v))
}

// ------------------------------------------------------------ custom props

rabbithole_tls::thread_local! {
    /// Attributes of the element being styled while some matched
    /// declaration uses `attr()`.
    static ELEMENT_ATTRS: std::cell::RefCell<Option<Vec<(String, String)>>> = const { std::cell::RefCell::new(None) };
    /// The element's `sibling-index()` and `sibling-count()` in the same
    /// scope.
    static TREE_POS: std::cell::Cell<(u32, u32)> = const { std::cell::Cell::new((1, 1)) };
    /// A value was computed from `TREE_POS` since the scope was entered.
    static TREE_POS_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Makes an element's attributes available to `attr()` for a scope. (It
/// keeps what the scope around it had: a query asks another element while
/// one is being styled.)
struct AttrScope {
    attrs: Option<Vec<(String, String)>>,
    position: (u32, u32),
    position_read: bool,
}

impl AttrScope {
    fn enter(doc: &Document, node: NodeId) -> AttrScope {
        let attrs = doc.element(node).map(|e| e.attrs.clone()).unwrap_or_default();
        AttrScope {
            attrs: ELEMENT_ATTRS.with(|a| a.replace(Some(attrs))),
            position: TREE_POS.with(|p| p.replace(tree_position(doc, node))),
            position_read: TREE_POS_READ.with(|r| r.replace(false)),
        }
    }
}

pub use rabbithole_css::tree_counting::position as tree_position;

impl Drop for AttrScope {
    fn drop(&mut self) {
        ELEMENT_ATTRS.with(|a| *a.borrow_mut() = self.attrs.take());
        TREE_POS.with(|p| p.set(self.position));
        TREE_POS_READ.with(|r| r.set(self.position_read));
    }
}

/// `attr()` can be substituted (an element's attributes are in scope).
fn attrs_active() -> bool {
    ELEMENT_ATTRS.with(|a| a.borrow().is_some())
}

/// Does `value` hold a function substituted at computed-value time
/// (`attrs`: `attr()` too)?
fn needs_substitution(value: &[Token], attrs: bool) -> bool {
    value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var") || f.eq_ignore_ascii_case("env") || (attrs && (f.eq_ignore_ascii_case("attr") || f.eq_ignore_ascii_case("sibling-index") || f.eq_ignore_ascii_case("sibling-count")))))
}

/// The value of an environment variable (`env()`, CSS Environment
/// Variables 1) on this rectangular, keyboard-less screen; None for names
/// the user agent does not define (the fallback applies).
fn env_value(name: &str) -> Option<Token> {
    let name = name.to_ascii_lowercase();
    let zero = |side: &str| matches!(side, "top" | "right" | "bottom" | "left");
    match name.strip_prefix("safe-area-inset-").or_else(|| name.strip_prefix("safe-area-max-inset-")) {
        Some(side) if zero(side) => return Some(Token::Dimension(0.0, "px".into())),
        _ => {}
    }
    match name.strip_prefix("keyboard-inset-") {
        Some(side) if zero(side) || side == "width" || side == "height" => Some(Token::Dimension(0.0, "px".into())),
        _ => None,
    }
}

/// Does a value parse as one of the types of an `attr()` `type(...)`
/// syntax (`<color>`, `<length> | <percentage>`, `*`, ...)?
fn attr_type_matches(syntax: &[Token], source: &[Token]) -> bool {
    let value: Vec<Token> = source.iter().filter(|t| !matches!(t, Token::Whitespace)).cloned().collect();
    let one = |ty: &str| -> bool {
        let v = value.as_slice();
        match ty {
            "*" => true,
            "color" => values::parse_color_component(v).is_some(),
            "length" => !source.iter().any(|t| matches!(t, Token::Percentage(_)))
                && values::parse_length(rabbithole_css::function::trim(source)).is_some_and(|length| match length {
                    values::LengthValue::Auto | values::LengthValue::Percent(_) => false,
                    values::LengthValue::Calc(lin) => !lin.is_number,
                    values::LengthValue::Math(_, terms) => terms.iter().all(|lin| !lin.is_number),
                    _ => true,
                }),
            "percentage" => matches!(v, [Token::Percentage(_)]),
            "length-percentage" => matches!(v, [Token::Percentage(_)]) || (matches!(v, [Token::Dimension(..)] | [Token::Number(..)]) && values::parse_length(v).is_some()),
            "number" => matches!(v, [Token::Number(..)]) || (matches!(v, [Token::Function(f), ..] if f.eq_ignore_ascii_case("calc")) && values::number(v).is_some()),
            "integer" => matches!(v, [Token::Number(_, rabbithole_css::NumberType::Integer)]),
            "angle" => matches!(v, [Token::Dimension(_, u)] if matches!(u.to_ascii_lowercase().as_str(), "deg" | "rad" | "grad" | "turn")),
            "time" => matches!(v, [Token::Dimension(_, u)] if matches!(u.to_ascii_lowercase().as_str(), "s" | "ms")),
            "resolution" => matches!(v, [Token::Dimension(_, u)] if matches!(u.to_ascii_lowercase().as_str(), "dpi" | "dpcm" | "dppx" | "x")),
            "custom-ident" | "ident" => matches!(v, [Token::Ident(_)]),
            "string" => matches!(v, [Token::String(_)]),
            // A keyword alternative (`type(<number> | lighter | bold)`).
            keyword => keyword.strip_prefix("kw:").is_some_and(|k| matches!(v, [Token::Ident(i)] if i.eq_ignore_ascii_case(k))),
        }
    };
    // `<a> | <b>`: any alternative.
    let mut alternatives = Vec::new();
    let mut i = 0;
    while i < syntax.len() {
        match &syntax[i] {
            Token::Delim('*') => alternatives.push("*".to_string()),
            Token::Delim('<') => {
                if let (Some(Token::Ident(n)), Some(Token::Delim('>'))) = (syntax.get(i + 1), syntax.get(i + 2)) {
                    alternatives.push(n.to_ascii_lowercase());
                    i += 2;
                } else {
                    return false;
                }
            }
            Token::Delim('|') | Token::Whitespace => {}
            Token::Ident(keyword) => alternatives.push(format!("kw:{keyword}")),
            _ => return false,
        }
        i += 1;
    }
    !value.is_empty() && alternatives.iter().any(|a| one(a))
}

/// Whether `unit` is a CSS dimension unit (`attr(data-x <unit>)`).
fn attr_unit_known(unit: &str) -> bool {
    let unit = unit.to_ascii_lowercase();
    values::dimension(1.0, &unit).is_some()
        || matches!(unit.as_str(), "deg" | "grad" | "rad" | "turn" | "s" | "ms" | "hz" | "khz" | "dpi" | "dpcm" | "dppx" | "x" | "fr")
}

enum AttrKind {
    String,
    Syntax(Vec<Token>),
    Unit(String),
}

/// The first comma at the top level separates the fallback. A comma in
/// the type descriptor must not truncate it.
fn attr_descriptor(inner: &[Token]) -> Option<(String, AttrKind, Option<&[Token]>)> {
    let (descriptor, fallback) = rabbithole_css::function::split_at_first(inner, &Token::Comma)
        .map_or((inner, None), |(head, rest)| (head, Some(rest)));
    let head: Vec<&Token> = descriptor.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
    // `[<ns-prefix>? '|']? <ident>`: only the null namespace (`*|` is
    // invalid in attr()).
    let (name, rest) = match head.as_slice() {
        [Token::Ident(n), rest @ ..] => (n.to_string(), rest),
        [Token::Delim('|'), Token::Ident(n), rest @ ..] => (n.to_string(), rest),
        _ => return None,
    };
    let kind = match rest {
        [] => AttrKind::String,
        [Token::Ident(k)] if k.eq_ignore_ascii_case("raw-string") => AttrKind::String,
        [Token::Ident(u)] => AttrKind::Unit(u.to_ascii_lowercase()),
        [Token::Delim('%')] => AttrKind::Unit("%".into()),
        [Token::Function(f), ..] if f.eq_ignore_ascii_case("type") => {
            let start = descriptor.iter().position(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("type")))?;
            let (syntax, trailing) = rabbithole_css::function::function_contents(&descriptor[start + 1..])?;
            if !rabbithole_css::function::trim(trailing).is_empty() || syntax.contains(&Token::Comma) {
                return None;
            }
            AttrKind::Syntax(syntax.to_vec())
        }
        _ => return None,
    };
    Some((name, kind, fallback))
}

/// The substitution of `attr(<name> <type>?, <fallback>?)` (CSS Values 5
/// §7.7); `None` when it is invalid at computed-value time.
fn substitute_attr<'a>(inner: &[Token], vars: &'a Vars, depth: u32, evaluation: Option<FunctionEvaluation<'a>>) -> Option<Vec<Token>> {
    // `var()` in the name and type of attr() substitutes first
    // (`attr(var(--x))` with `--x: data-foo type(<number>)`); a substituted
    // value with a top-level comma is not an attribute descriptor.
    let substituted: Vec<Token>;
    let inner = if inner.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var"))) {
        let (head, fallback) = rabbithole_css::function::split_at_first(inner, &Token::Comma).map_or((inner, None), |(head, rest)| (head, Some(rest)));
        let mut tokens = substitute_value(head, vars, depth + 1, evaluation)?;
        if rabbithole_css::function::split_at_first(&tokens, &Token::Comma).is_some() {
            return None;
        }
        if let Some(fallback) = fallback {
            tokens.push(Token::Comma);
            tokens.extend_from_slice(fallback);
        }
        substituted = tokens;
        &substituted[..]
    } else {
        inner
    };
    let (written, kind, fallback) = attr_descriptor(inner)?;
    // (An SVG or MathML attribute keeps its case, `viewBox`; an HTML one
    // is in lower case however the value names it.)
    let name = written.to_ascii_lowercase();
    attr_origin::note();
    if evaluation.is_some_and(|e| !e.reads_attribute(&name)) { return None; }
    let raw = ELEMENT_ATTRS.with(|a| a.borrow().as_ref().and_then(|attrs| attrs.iter().find(|(n, _)| *n == written).or_else(|| attrs.iter().find(|(n, _)| *n == name)).map(|(_, v)| v.clone())));
    // (A fallback in braces may contain bare commas: `{Arial, sans-serif}`.)
    let use_fallback = |fb: Option<&[Token]>| -> Option<Vec<Token>> { substitute_value(rabbithole_css::function::unbrace(fb?), vars, depth + 1, evaluation) };
    let Some(raw) = raw else {
        return match (kind, fallback) {
            (_, Some(fb)) => use_fallback(Some(fb)),
            (AttrKind::String, None) => Some(vec![Token::String(String::new())]),
            _ => None,
        };
    };
    match kind {
        AttrKind::String => Some(vec![Token::String(raw)]),
        AttrKind::Syntax(syntax) => {
            let toks = rabbithole_css::Tokenizer::tokenize(raw.trim());
            let needs_local_context = toks.iter().any(|t| matches!(t, Token::Function(f)
                if f.starts_with("--") || ["var", "attr", "if", "inherit"].iter().any(|name| f.eq_ignore_ascii_case(name))));
            let candidate = if needs_local_context {
                evaluation.and_then(|scope| scope.attribute(&name, &toks, vars, depth)).filter(|value| {
                    // Attribute substitution must not introduce network URLs.
                    value.iter().all(|t| match t {
                        Token::Url(_) | Token::BadUrl | Token::BadString => false,
                        Token::Function(f) => ["calc", "min", "max", "clamp", "round", "mod", "rem", "abs", "rgb", "rgba", "hsl", "hsla"]
                            .iter().any(|name| f.eq_ignore_ascii_case(name)),
                        _ => true,
                    })
                })
            } else { Some(toks) };
            candidate.and_then(|tokens| {
                if custom_functions::random_values::has_numeric(&tokens) {
                    evaluation?.numbers(tokens)
                } else {
                    Some(tokens)
                }
            }).filter(|tokens| attr_type_matches(&syntax, tokens)).or_else(|| use_fallback(fallback))
        }
        AttrKind::Unit(unit) => match rabbithole_css::Tokenizer::tokenize(raw.trim()).as_slice() {
            [number @ Token::Number(..)] if unit == "number" => Some(vec![number.clone()]),
            // (An unknown unit is invalid at computed-value time: the fallback applies.)
            [Token::Number(n, _)] if unit == "%" || attr_unit_known(&unit) => Some(vec![if unit == "%" { Token::Percentage(*n as f32) } else { rabbithole_css::tokenizer::note_unit(&unit); Token::Dimension(*n as f32, unit) }]),
            _ => use_fallback(fallback),
        },
    }
}

rabbithole_tls::thread_local! {
    /// Custom properties being resolved (innermost last), and the cycle
    /// being unwound: its first member.
    static RESOLVING: std::cell::RefCell<(Vec<String>, Option<usize>)> = std::cell::RefCell::new((Vec::new(), None));
}

enum Resolved {
    Value(Vec<Token>),
    /// Invalid (undefined parts, nesting too deep): the fallback applies.
    Invalid,
    /// In a cycle: invalid for every member, fallbacks included.
    Cycle,
}

fn resolve_variable(name: &str, value: &[Token], vars: &Vars, depth: u32) -> Resolved {
    let looping = RESOLVING.with(|r| {
        let mut r = r.borrow_mut();
        if let Some(at) = r.0.iter().position(|n| n == name) {
            r.1 = Some(r.1.map_or(at, |h| h.min(at)));
            true
        } else {
            r.0.push(name.to_string());
            false
        }
    });
    if looping {
        return Resolved::Cycle;
    }
    let result = substitute_value(value, vars, depth + 1, None);
    RESOLVING.with(|r| {
        let mut r = r.borrow_mut();
        let at = r.0.len() - 1;
        r.0.pop();
        match result {
            Some(v) => Resolved::Value(v),
            None => match r.1 {
                Some(start) if start == at => {
                    r.1 = None;
                    Resolved::Invalid
                }
                Some(_) => Resolved::Cycle,
                None => Resolved::Invalid,
            },
        }
    })
}

/// The computed value of custom property `name`: its tokens with `var()`
/// substituted, None when invalid (a cycle among them).
pub(crate) fn resolve_custom_property(name: &str, vars: &Vars) -> Option<Vec<Token>> {
    match resolve_variable(name, vars.get(name)?, vars, 0) {
        Resolved::Value(v) => Some(v),
        _ => None,
    }
}

pub(crate) fn substitute_vars(value: &[Token], vars: &Vars, depth: u32) -> Option<Vec<Token>> {
    substitute_value(value, vars, depth, None)
}

/// How deep `var()` references and fallbacks may nest. Design systems chain
/// a handful of custom properties per breakpoint, each link costing two
/// levels (the reference and its fallback).
const MAX_VAR_DEPTH: u32 = 32;

/// The most tokens a substituted value may have, which bounds the work of a
/// chain that repeats each reference (the depth alone would allow 2^depth).
const MAX_VAR_TOKENS: usize = 16 * 1024;

fn substitute_value<'a>(value: &[Token], vars: &'a Vars, depth: u32, evaluation: Option<FunctionEvaluation<'a>>) -> Option<Vec<Token>> {
    substitute_impl(value, vars, depth, evaluation, false)
}

/// At the receiving property, check the range produced by *each* arbitrary
/// substitution. An unrelated URL beside an attr() remains valid. Nested
/// substitutions propagate their provenance to the enclosing one.
fn substitute_property<'a>(value: &[Token], vars: &'a Vars, evaluation: Option<FunctionEvaluation<'a>>) -> Option<Vec<Token>> {
    substitute_impl(value, vars, 0, evaluation, true)
}

fn substitute_impl<'a>(
    value: &[Token], vars: &'a Vars, depth: u32, evaluation: Option<FunctionEvaluation<'a>>, check_urls: bool,
) -> Option<Vec<Token>> {
    if let Some(evaluate) = evaluation {
        if depth > 32 {
            return None;
        }
        evaluate.charge(value.len())?;
    } else if depth > MAX_VAR_DEPTH {
        return None;
    }
    let mut out = Vec::with_capacity(value.len());
    // A cycle was met: keep scanning for the others, but nothing comes out.
    let mut poisoned = false;
    let mut i = 0;
    let mut urls = attr_origin::UrlContext::default();
    let mut draw_index = 0;
    while i < value.len() {
        if evaluation.is_none() && out.len() > MAX_VAR_TOKENS {
            return None;
        }
        let start_out = out.len();
        let checkpoint = (check_urls && matches!(value[i], Token::Function(_))).then(attr_origin::Reads::start);
        match &value[i] {
            Token::Function(f) if (f.eq_ignore_ascii_case("sibling-index") || f.eq_ignore_ascii_case("sibling-count")) && attrs_active() => {
                // No arguments: `sibling-index()` / `sibling-count()`.
                let rest = value[i + 1..].iter().position(|t| *t != Token::Whitespace).map(|p| i + 1 + p);
                let close = rest.filter(|&p| value[p] == Token::CloseParen)?;
                let (index, count) = TREE_POS.with(|p| p.get());
                TREE_POS_READ.with(|r| r.set(true));
                out.push(Token::computed_number(if f.eq_ignore_ascii_case("sibling-index") { index } else { count } as f64));
                i = close + 1;
            }
            Token::Function(f) if f.eq_ignore_ascii_case("attr") && attrs_active() => {
                let start = i;
                let mut depth_p = 0i32;
                let mut end = value.len();
                while i < value.len() {
                    match value[i] {
                        Token::Function(_) | Token::OpenParen => depth_p += 1,
                        Token::CloseParen => {
                            depth_p -= 1;
                            if depth_p == 0 {
                                end = i;
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                let inner = &value[start + 1..end.min(value.len())];
                i = end + 1;
                out.extend(substitute_attr(inner, vars, depth, evaluation)?);
            }
            Token::Function(f) if f.eq_ignore_ascii_case("env") => {
                let start = i;
                let mut depth_p = 0i32;
                let mut end = value.len();
                while i < value.len() {
                    match value[i] {
                        Token::Function(_) | Token::OpenParen => depth_p += 1,
                        Token::CloseParen => {
                            depth_p -= 1;
                            if depth_p == 0 {
                                end = i;
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                let inner = &value[(start + 1).min(value.len())..end.min(value.len())];
                i = end + 1;
                let mut it = inner.iter().skip_while(|t| **t == Token::Whitespace);
                let known = match it.next() {
                    Some(Token::Ident(n)) => env_value(n),
                    _ => return None,
                };
                match known {
                    Some(v) => out.push(v),
                    None => {
                        let rest: Vec<Token> = it.cloned().collect();
                        let fb = rest.iter().position(|t| *t == Token::Comma).map(|p| rest[p + 1..].to_vec())?;
                        out.extend(substitute_value(&fb, vars, depth + 1, evaluation)?);
                    }
                }
            }
            Token::Function(f) if f.eq_ignore_ascii_case("var") => {
                // find matching close paren
                let start = i;
                let mut depth_p = 0i32;
                let mut end = value.len();
                while i < value.len() {
                    match value[i] {
                        Token::Function(_) | Token::OpenParen => depth_p += 1,
                        Token::CloseParen => {
                            depth_p -= 1;
                            if depth_p == 0 {
                                end = i;
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                let inner = &value[start + 1..end];
                i = end + 1;
                let mut it = inner.iter().skip_while(|t| **t == Token::Whitespace);
                let name = match it.next() {
                    Some(Token::Ident(n)) if n.starts_with("--") => n.clone(),
                    _ => return None,
                };
                let rest: Vec<Token> = it.cloned().collect();
                let fallback: Option<Vec<Token>> = rest
                    .iter()
                    .position(|t| *t == Token::Comma)
                    .map(|p| rest[p + 1..].to_vec());
                let variable = match evaluation {
                    Some(evaluate) => evaluate.variable(&name, vars, depth),
                    None => match vars.get(&name) {
                        // A variable that does not resolve is invalid: its
                        // fallback applies; but the members of a cycle are
                        // invalid for everything in it, fallbacks included.
                        Some(value) => {
                            if vars.from_attr(&name) { attr_origin::note(); }
                            match resolve_variable(&name, value, vars, depth) {
                                Resolved::Value(v) => Some(v),
                                Resolved::Invalid => None,
                                Resolved::Cycle => { poisoned = true; None }
                            }
                        }
                        None => None,
                    },
                };
                match variable {
                    _ if poisoned => {}
                    Some(value) => {
                        // A draw in a substituted untyped variable occupies
                        // its position before a later random-item().
                        if evaluation.is_some() {
                            draw_index += value.iter().filter(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("random"))).count();
                        }
                        out.extend(value);
                    }
                    None => match fallback {
                        Some(fb) => {
                            let sub = substitute_value(&fb, vars, depth + 1, evaluation)?;
                            out.extend(sub);
                        }
                        None => return None,
                    },
                }
            }
            Token::Function(name) if evaluation.is_some() && name.eq_ignore_ascii_case("random") => {
                // Numeric draws are math. Preserve the function itself as
                // its arguments undergo ordinary substitution.
                out.push(value[i].clone());
                draw_index += 1;
                i += 1;
            }
            Token::Function(name) if evaluation.is_some() && name.eq_ignore_ascii_case("random-item") => {
                let (args, rest) = rabbithole_css::function::function_contents(&value[i + 1..])?;
                out.extend(evaluation?.random_item(args, vars, depth, draw_index)?);
                draw_index += 1;
                i = value.len() - rest.len();
            }
            Token::Function(name) if evaluation.is_some() && name.eq_ignore_ascii_case("ident") => {
                let (args, rest) = rabbithole_css::function::function_contents(&value[i + 1..])?;
                out.push(evaluation?.ident(args, vars, depth)?);
                i = value.len() - rest.len();
            }
            Token::Function(name) if evaluation.is_some() && name.starts_with("--") => {
                let (args, rest) = rabbithole_css::function::function_contents(&value[i + 1..])?;
                out.extend(evaluation?.call(name, i, args, vars, depth)?);
                i = value.len() - rest.len();
            }
            Token::Function(name) if evaluation.is_some() && name.eq_ignore_ascii_case("if") => {
                let (body, rest) = rabbithole_css::function::function_contents(&value[i + 1..])?;
                let mut scope = evaluation?;
                scope.draw_base += draw_index;
                out.extend(scope.conditional(body, vars, depth)?);
                draw_index += body.iter().filter(|t| matches!(t, Token::Function(f)
                    if f.eq_ignore_ascii_case("random") || f.eq_ignore_ascii_case("random-item"))).count();
                i = value.len() - rest.len();
            }
            Token::Function(name) if evaluation.is_some() && name.eq_ignore_ascii_case("inherit") => {
                let (body, rest) = rabbithole_css::function::function_contents(&value[i + 1..])?;
                out.extend(evaluation?.inherit(body, vars, depth)?);
                i = value.len() - rest.len();
            }
            t => {
                out.push(t.clone());
                i += 1;
            }
        }
        if check_urls && !urls.append(&out[start_out..], checkpoint.is_some_and(attr_origin::Reads::changed)) {
            return Some(vec![Token::Ident("unset".into())]);
        }
    }
    if poisoned {
        return None;
    }
    if evaluation.is_some() {
        out.dedup_by(|a, b| *a == Token::Whitespace && *b == Token::Whitespace);
    }
    Some(out)
}

// ------------------------------------------------------- presentational

/// Direction of the first strong character of a string (`Some(true)` for
/// right-to-left).
fn first_strong_rtl(s: &str) -> Option<bool> {
    for c in s.chars() {
        let cp = c as u32;
        // The directional marks are strong themselves (LRM; RLM, ALM).
        match cp {
            0x200E => return Some(false),
            0x200F | 0x061C => return Some(true),
            _ => {}
        }
        if matches!(cp, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF) && c.is_alphabetic() {
            return Some(true);
        }
        if c.is_alphabetic() {
            return Some(false);
        }
    }
    None
}

/// The auto direction of an element: its first strong character, skipping
/// `bdi`, `script`, `style`, `textarea` and elements with a `dir`.
fn auto_direction(doc: &Document, node: NodeId) -> Option<bool> {
    for c in doc.children(node) {
        if let Some(t) = doc.text(c) {
            if let Some(d) = first_strong_rtl(t) {
                return Some(d);
            }
        } else if let Some(e) = doc.element(c) {
            if matches!(e.tag.as_str(), "bdi" | "script" | "style" | "textarea")
                || e.attr("dir").is_some_and(|d| ["ltr", "rtl", "auto"].iter().any(|v| d.trim().eq_ignore_ascii_case(v))) {
                continue;
            }
            if let Some(d) = auto_direction(doc, c) {
                return Some(d);
            }
        }
    }
    None
}

/// The [`ComputedStyle::lang`] code of a BCP 47 language tag.
pub fn lang_code(tag: &str) -> u8 {
    let mut parts = tag.split(['-', '_']);
    let primary = parts.next().unwrap_or("").to_ascii_lowercase();
    // An explicit script other than the language's own one disables its
    // tailorings (tr-Cyrl is not cased like Turkish).
    let script = parts.next().filter(|p| p.len() == 4 && p.bytes().all(|b| b.is_ascii_alphabetic())).map(|p| p.to_ascii_lowercase());
    let own = match primary.as_str() {
        "el" => "grek",
        "ja" | "zh" | "ko" => "",
        _ => "latn",
    };
    if script.as_deref().is_some_and(|s| !own.is_empty() && s != own) {
        return 0;
    }
    match primary.as_str() {
        "ja" => LANG_JA,
        "zh" if script.as_deref() == Some("hant")
            || script.is_none() && tag.split(['-', '_']).nth(1).is_some_and(|region|
                matches!(region.to_ascii_lowercase().as_str(), "tw" | "hk" | "mo")) => LANG_ZH_HANT,
        "zh" => LANG_ZH,
        "ko" => LANG_KO,
        "tr" | "az" => LANG_TR,
        "lt" => LANG_LT,
        "el" => LANG_EL,
        "nl" => LANG_NL,
        "en" => LANG_EN,
        _ => 0,
    }
}


/// Whether an SVG presentation attribute maps to its property (SVG 2
/// §6.6). The painting properties of [`SVG_PROPS`] are left to their
/// readers (the renderer, getComputedStyle), and geometry attributes,
/// which differ from shape to shape, to the renderer.
fn svg_mapped_attribute(name: &str) -> bool {
    matches!(name,
        "alignment-baseline" | "baseline-shift" | "clip-path" | "color" | "cursor" | "direction" | "display"
        | "dominant-baseline" | "filter" | "font-family" | "font-size" | "font-size-adjust" | "font-stretch"
        | "font-style" | "font-variant" | "font-weight" | "glyph-orientation-vertical" | "image-rendering"
        | "letter-spacing" | "marker-end" | "marker-mid" | "marker-start" | "mask" | "mask-type" | "opacity"
        | "overflow" | "pointer-events" | "shape-rendering" | "text-decoration" | "text-overflow" | "text-rendering"
        | "transform-origin" | "unicode-bidi" | "visibility" | "white-space" | "word-spacing" | "writing-mode")
}

/// The matrix of an SVG `transform` attribute (`None`: empty or invalid).
pub fn svg_transform_matrix(text: &str) -> Option<[f64; 6]> {
    let mul = |a: [f64; 6], b: [f64; 6]| [
        a[0] * b[0] + a[2] * b[1], a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3], a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4], a[1] * b[4] + a[3] * b[5] + a[5],
    ];
    let mut m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut rest = text.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
    if rest.trim().is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let open = rest.find('(')?;
        let name = rest[..open].trim();
        let close = rest.find(')')?;
        let args: Vec<f64> = rest[open + 1..close].split(|c: char| c.is_ascii_whitespace() || c == ',').filter(|a| !a.is_empty()).map(str::parse).collect::<Result<_, _>>().ok()?;
        let rad = |d: f64| d.to_radians();
        let t = match (name, args.as_slice()) {
            ("matrix", [a, b, c, d, e, f]) => [*a, *b, *c, *d, *e, *f],
            ("translate", [x]) => [1.0, 0.0, 0.0, 1.0, *x, 0.0],
            ("translate", [x, y]) => [1.0, 0.0, 0.0, 1.0, *x, *y],
            ("scale", [s]) => [*s, 0.0, 0.0, *s, 0.0, 0.0],
            ("scale", [x, y]) => [*x, 0.0, 0.0, *y, 0.0, 0.0],
            ("rotate", [a]) => { let (s, c) = rad(*a).sin_cos(); [c, s, -s, c, 0.0, 0.0] }
            ("rotate", [a, cx, cy]) => {
                let (s, c) = rad(*a).sin_cos();
                mul(mul([1.0, 0.0, 0.0, 1.0, *cx, *cy], [c, s, -s, c, 0.0, 0.0]), [1.0, 0.0, 0.0, 1.0, -cx, -cy])
            }
            ("skewX", [a]) => [1.0, 0.0, rad(*a).tan(), 1.0, 0.0, 0.0],
            ("skewY", [a]) => [1.0, rad(*a).tan(), 0.0, 1.0, 0.0, 0.0],
            _ => return None,
        };
        m = mul(m, t);
        rest = rest[close + 1..].trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
    }
    Some(m)
}

/// A non-negative CSS length with a unit, from the `width` / `height`
/// attribute of an SVG element (`1em`, `2rem`, `10mm`, ...): the CSS text, or
/// `None` for a unitless number, a percentage or anything else.
fn svg_length_attr(v: &str, include_absolute: bool) -> Option<String> {
    let v = v.trim();
    let unit_at = v.trim_end_matches(|c: char| c.is_ascii_alphabetic()).len();
    let (num, unit) = v.split_at(unit_at);
    let n: f32 = num.parse().ok().filter(|n: &f32| n.is_finite() && *n >= 0.0)?;
    let unit = unit.to_ascii_lowercase();
    (matches!(unit.as_str(), "em" | "rem" | "ex" | "ch" | "q" | "vw" | "vh" | "vmin" | "vmax")
        || include_absolute && matches!(unit.as_str(), "pt" | "pc" | "mm" | "cm" | "in")).then(|| format!("{n}{unit}"))
}

/// The presentation attributes of an SVG element as declarations.
fn svg_presentation_css(el: &rabbithole_dom::ElementData, css: &mut String) {
    // (Geometry attributes, which differ from element to element, are not
    // mapped: every shape would get its own declarations and no shared
    // style. The renderer reads them, and CSS geometry properties, itself.)
    for (name, value) in &el.attrs {
        let name = name.as_str();
        // (The SVG painting properties are not mapped either: the renderer
        // reads their attributes, and so does getComputedStyle. Mapping them
        // gave every shape of a chart its own declarations to apply.)
        // Variables, calculated lengths and relative units need the
        // cascade's length context. Keep simple shape sizes shareable.
        let geometry = match name {
            "width" | "height" => matches!(el.tag.as_str(), "rect" | "image" | "foreignObject"),
            "x" | "y" => matches!(el.tag.as_str(), "rect" | "image" | "foreignObject" | "svg" | "use"),
            "cx" | "cy" => matches!(el.tag.as_str(), "circle" | "ellipse"),
            "rx" | "ry" => matches!(el.tag.as_str(), "rect" | "ellipse"),
            "r" => el.tag == "circle",
            _ => false,
        };
        let contextual_size = geometry && (value.contains('(') || (value.trim_end().ends_with(|c: char| c.is_ascii_alphabetic())
            && !value.trim_end().ends_with("px") && svg_length_attr(value.trim_start().trim_start_matches('-'), false).is_some()));
        let mapped = contextual_size || svg_mapped_attribute(name) || (SVG_PROPS.contains(&name) && value.contains("var("))
            || (svg_stroke_metric(name) && value.contains('('));
        // (A value cannot add other declarations.)
        if !mapped || value.contains([';', '{', '}', '!']) || value.trim().is_empty() {
            continue;
        }
        if matches!(name, "font-size" | "letter-spacing" | "word-spacing" | "baseline-shift") {
            // Unitless SVG lengths are px.
            let v = value.trim();
            if v.parse::<f32>().is_ok() {
                css.push_str(&format!("{name}:{v}px;"));
                continue;
            }
        }
        css.push_str(name);
        css.push(':');
        css.push_str(value);
        css.push(';');
    }
}

/// Parse an HTML integer attribute up to the first non-digit. CSS
/// counters use signed 32-bit values, including at the clamped ends.
fn html_counter_integer(raw: &str) -> Option<i32> {
    let raw = raw.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let (negative, digits) = match raw.as_bytes().first()? {
        b'-' => (true, &raw[1..]),
        b'+' => (false, &raw[1..]),
        _ => (false, raw),
    };
    let n = digits.bytes().take_while(u8::is_ascii_digit).count();
    if n == 0 { return None; }
    let value = digits[..n].parse::<i64>().unwrap_or(i64::MAX);
    Some(if negative { (-value).max(i32::MIN as i64) as i32 } else { value.min(i32::MAX as i64) as i32 })
}

/// Presentational hints of an element as CSS text (`None` when there are
/// none); parsed through the cascade's declaration cache.
fn presentational_css(doc: &Document, node: NodeId) -> Option<String> {
    let el = doc.element(node)?;
    let mut css = String::new();
    let tag = el.tag.as_str();
    let dim = |v: &str| -> Option<String> {
        let v = v.trim();
        if v.is_empty() {
            return None;
        }
        if let Some(p) = v.strip_suffix('%') {
            return p.trim().parse::<f32>().ok().map(|n| format!("{n}%"));
        }
        let v = v.trim_end_matches("px");
        v.parse::<f32>().ok().map(|n| format!("{n}px"))
    };
    let nested_svg = tag == "svg" && doc.parent(node).and_then(|p| doc.element(p)).is_some_and(|p| p.ns == rabbithole_dom::Namespace::Svg);
    match tag {
        // Nested SVG attributes define a viewport, not a CSS box.
        "svg" if nested_svg => {}
        // Only an image button maps its width and height (HTML §15.4.3).
        "input" if !el.attr("type").is_some_and(|t| t.trim().eq_ignore_ascii_case("image")) => {}
        // A canvas's width/height attributes set its bitmap (natural) size,
        // not its CSS size (HTML §15.4.3 maps them only for the others).
        "img" | "td" | "th" | "table" | "iframe" | "video" | "embed" | "object" | "hr" | "col" | "colgroup" | "svg" | "input" | "select" => {
            // The `width` / `height` of an `<svg>` are lengths (SVG 2 §8.2),
            // not HTML dimension values: `1em` is a font-relative size.
            let dim = |v: &str| if tag == "svg" { svg_length_attr(v, true).or_else(|| dim(v)) } else { dim(v) };
            if let Some(w) = el.attr("width").and_then(dim) {
                css.push_str(&format!("width:{w};"));
            }
            if tag != "hr" {
                if let Some(h) = el.attr("height").and_then(dim) {
                    css.push_str(&format!("height:{h};"));
                }
            }
        }
        _ => {}
    }
    if el.ns == rabbithole_dom::Namespace::Svg {
        svg_presentation_css(el, &mut css);
        // The transform attribute of an outermost <svg> transforms its CSS
        // box (as a matrix: the attribute's grammar differs from CSS).
        if tag == "svg" && !nested_svg {
            if let Some(m) = el.attr("transform").and_then(svg_transform_matrix) {
                let r = |v: f64| (v * 1e6).round() / 1e6;
                css.push_str(&format!("transform:matrix({}, {}, {}, {}, {}, {});", r(m[0]), r(m[1]), r(m[2]), r(m[3]), r(m[4]), r(m[5])));
            }
        }
    }
    // Zero, or what is no number, takes the border away (HTML §15.4.3).
    if tag == "iframe" {
        if let Some(v) = el.attr("frameborder") {
            let v = v.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
            let digits = v.strip_prefix(['-', '+']).unwrap_or(v);
            if !digits.starts_with(|c: char| c.is_ascii_digit()) || digits.bytes().take_while(u8::is_ascii_digit).all(|d| d == b'0') {
                css.push_str("border-width:0;");
            }
        }
    }
    // The page margins (HTML §15.3.3): the first attribute there is, on the
    // body or on the frame element around the document.
    if tag == "body" && el.ns == rabbithole_dom::Namespace::Html {
        let read = |name| el.attr(name).map(rabbithole_dom::page_margin);
        let (width, height) = (read("marginwidth"), read("marginheight"));
        // (`rightmargin` and `bottommargin` do nothing.)
        for (side, px) in [
            ("top", height.or_else(|| read("topmargin")).or(doc.frame_margins.height)), ("bottom", height.or(doc.frame_margins.height)),
            ("left", width.or_else(|| read("leftmargin")).or(doc.frame_margins.width)), ("right", width.or(doc.frame_margins.width)),
        ] {
            if let Some(px) = px {
                css.push_str(&format!("margin-{side}:{px}px;"));
            }
        }
    }
    if let Some(c) = el.attr("bgcolor") {
        css.push_str(&format!("background-color:{};", legacy_color(c)));
    }
    // `<br clear>` (HTML §15.3.10).
    if tag == "br" {
        if let Some(c) = el.attr("clear") {
            let side = match c.trim().to_ascii_lowercase().as_str() {
                "left" => "left",
                "right" => "right",
                "all" | "both" => "both",
                _ => "",
            };
            if !side.is_empty() {
                css.push_str(&format!("clear:{side};"));
            }
        }
    }
    // The content language (inherited through `ComputedStyle::lang`).
    if let Some(l) = el.attr("lang").or_else(|| el.attr("xml:lang")) {
        css.push_str(&format!("-rh-lang:{};", lang_code(l)));
    }
    // `dir=auto` (and `bdi` without a valid `dir`): the direction of the
    // first strong character of the element's text (HTML §3.2.6.4).
    let dir = el.attr("dir").map(|d| d.trim().to_ascii_lowercase());
    let auto = match dir.as_deref() {
        Some("auto") => true,
        Some("ltr" | "rtl") => false,
        _ => tag == "bdi",
    };
    if auto {
        let rtl = if tag == "textarea" || tag == "input" {
            el.attr("value").and_then(first_strong_rtl).unwrap_or(false)
        } else {
            auto_direction(doc, node).unwrap_or(false)
        };
        css.push_str(if rtl { "direction:rtl;" } else { "direction:ltr;" });
    }
    if tag == "body" {
        if let Some(c) = el.attr("text") {
            css.push_str(&format!("color:{};", legacy_color(c)));
        }
        if let Some(b) = el.attr("background") {
            let b = b.trim().replace(['"', '\'', ')', '('], "");
            if !b.is_empty() {
                css.push_str(&format!("background-image:url(\"{b}\");"));
            }
        }
    }
    if tag == "a" {
        // <body link=...> colors unvisited links.
        if let Some(body) = doc.body() {
            if let Some(c) = doc.attr(body, "link") {
                if el.attr("href").is_some() {
                    css.push_str(&format!("color:{};", legacy_color(c)));
                }
            }
        }
    }
    // An input's size is an intrinsic character count, not a CSS width hint.
    if tag == "textarea" {
        if let Some(c) = el.attr("cols").and_then(|v| v.trim().parse::<f32>().ok()) {
            if c > 0.0 {
                css.push_str(&format!("width:calc({c}ch + 15px);"));
            }
        }
        // `rows` gives the intrinsic (auto) height, applied by layout.
    }
    if tag == "select" {
        let size = el.attr("size").and_then(|v| v.trim().parse::<f32>().ok()).filter(|s| *s > 1.0).or_else(|| el.attr("multiple").map(|_| 4.0));
        if let Some(sz) = size {
            if sz > 1.0 {
                css.push_str(&format!("height:calc({sz} * (1.15em + 1px) + 2px);"));
            }
        }
    }
    if tag == "hr" {
        if let Some(c) = el.attr("color") {
            css.push_str(&format!("color:{0};border-color:{0};border-style:solid;", legacy_color(c)));
        }
        if let Some(w) = el.attr("width").and_then(dim) {
            css.push_str(&format!("width:{w};"));
        }
    }
    if tag == "marquee" {
        css.push_str("display:block;overflow:hidden;white-space:nowrap;");
    }
    if tag == "font" {
        if let Some(c) = el.attr("color") {
            css.push_str(&format!("color:{};", legacy_color(c)));
        }
        if let Some(s) = el.attr("size") {
            let s = s.trim();
            let n: i32 = if let Some(r) = s.strip_prefix('+') {
                3 + r.parse::<i32>().unwrap_or(0)
            } else if let Some(r) = s.strip_prefix('-') {
                3 - r.parse::<i32>().unwrap_or(0)
            } else {
                s.parse().unwrap_or(3)
            };
            let kw = match n.clamp(1, 7) {
                1 => "x-small",
                2 => "small",
                3 => "medium",
                4 => "large",
                5 => "x-large",
                6 => "xx-large",
                _ => "xxx-large",
            };
            css.push_str(&format!("font-size:{kw};"));
        }
        if let Some(f) = el.attr("face") {
            css.push_str(&format!("font-family:{};", f.replace(';', "")));
        }
    }
    if let Some(a) = el.attr("align") {
        let a = a.to_ascii_lowercase();
        match tag {
            "img" | "iframe" | "embed" | "object" | "table" | "hr" => {
                match a.as_str() {
                    "left" | "right" if tag != "hr" => css.push_str(&format!("float:{a};")),
                    "left" => css.push_str("margin-left:0;margin-right:auto;"),
                    "right" => css.push_str("margin-left:auto;margin-right:0;"),
                    "center" | "middle" => css.push_str("margin-left:auto;margin-right:auto;"),
                    _ => {}
                }
            }
            _ => match a.as_str() {
                "left" | "right" | "justify" => css.push_str(&format!("text-align:{a};")),
                "center" | "middle" => css.push_str("text-align:-webkit-center;"),
                _ => {}
            },
        }
    }
    if let Some(v) = el.attr("valign") {
        let v = v.to_ascii_lowercase();
        if matches!(v.as_str(), "top" | "middle" | "bottom" | "baseline") {
            css.push_str(&format!("vertical-align:{v};"));
        }
    }
    if el.attr("nowrap").is_some() && matches!(tag, "td" | "th") {
        css.push_str("white-space:nowrap;");
    }
    if tag == "table" && doc.quirks_mode == rabbithole_dom::QuirksMode::Quirks {
        // Quirks mode: tables do not inherit text and font properties
        // (HTML §15.3.3 / Blink's quirks sheet).
        css.push_str("text-align:start;white-space:normal;line-height:normal;font-weight:normal;font-size:medium;font-style:normal;");
    }
    if matches!(tag, "table" | "img") {
        if let Some(b) = el.attr("border") {
            let n: f32 = b.trim().parse().unwrap_or(1.0);
            if n > 0.0 {
                css.push_str(&format!("border:{n}px solid #808080;"));
            }
        }
    }
    if tag == "img" {
        if let Some(h) = el.attr("hspace").and_then(dim) {
            css.push_str(&format!("margin-left:{h};margin-right:{h};"));
        }
        if let Some(v) = el.attr("vspace").and_then(dim) {
            css.push_str(&format!("margin-top:{v};margin-bottom:{v};"));
        }
    }
    if matches!(tag, "td" | "th") {
        // cellpadding / border from the enclosing table
        let table = doc.ancestor_or_self(node, |n| doc.is_element(n, "table"));
        if let Some(t) = table {
            if let Some(p) = doc.attr(t, "cellpadding").and_then(dim) {
                css.push_str(&format!("padding:{p};"));
            }
            if let Some(b) = doc.attr(t, "border") {
                if b.trim().parse::<f32>().map(|n| n > 0.0).unwrap_or(true) {
                    css.push_str("border:1px inset #a0a0a0;");
                }
            }
        }
        if let Some(bg) = el.attr("background") {
            let b = bg.trim().replace(['"', '\'', ')', '('], "");
            if !b.is_empty() {
                css.push_str(&format!("background-image:url(\"{b}\");"));
            }
        }
    }
    if tag == "table" {
        if let Some(cs) = el.attr("cellspacing").and_then(dim) {
            css.push_str(&format!("border-spacing:{cs};"));
        }
        if let Some(bg) = el.attr("background") {
            let b = bg.trim().replace(['"', '\'', ')', '('], "");
            if !b.is_empty() {
                css.push_str(&format!("background-image:url(\"{b}\");"));
            }
        }
    }
    if tag == "hr" {
        if let Some(s) = el.attr("size").and_then(dim) {
            css.push_str(&format!("height:{s};"));
        }
        if el.attr("noshade").is_some() {
            css.push_str("border-style:solid;");
        }
    }
    // HTML §15.3.7: list numbering attributes are presentational
    // hints, so author declarations can replace or disable them.
    if el.ns == rabbithole_dom::Namespace::Html {
        if tag == "li" {
            if let Some(value) = el.attr("value").and_then(html_counter_integer) {
                css.push_str(&format!("counter-set:list-item {value};"));
            }
        } else if tag == "ol" {
            let start = el.attr("start").and_then(html_counter_integer);
            match (el.attr("reversed").is_some(), start) {
                (true, Some(n)) => css.push_str(&format!("counter-reset:reversed(list-item) {};", n.saturating_add(1))),
                (true, None) => css.push_str("counter-reset:reversed(list-item);"),
                (false, Some(n)) => css.push_str(&format!("counter-reset:list-item {};", n.saturating_sub(1))),
                (false, None) => {}
            }
        }
    }
    if tag == "li" || tag == "ol" {
        if let Some(t) = el.attr("type") {
            let lst = match t {
                "1" => Some("decimal"),
                "a" => Some("lower-alpha"),
                "A" => Some("upper-alpha"),
                "i" => Some("lower-roman"),
                "I" => Some("upper-roman"),
                _ => None,
            };
            if let Some(l) = lst {
                css.push_str(&format!("list-style-type:{l};"));
            }
        }
    }
    if tag == "ul" || tag == "li" {
        if let Some(t) = el.attr("type") {
            let t = t.to_ascii_lowercase();
            if matches!(t.as_str(), "disc" | "circle" | "square" | "none") {
                css.push_str(&format!("list-style-type:{t};"));
            }
        }
    }
    if css.is_empty() {
        None
    } else {
        Some(css)
    }
}

/// `bgcolor="FFFFFF"` style values: add the missing '#'.
fn legacy_color(c: &str) -> String {
    let c = c.trim();
    if c.starts_with('#') || values::named_color(&c.to_ascii_lowercase()).is_some() {
        c.to_string()
    } else if c.len() >= 3 && c.bytes().all(|b| b.is_ascii_hexdigit()) {
        format!("#{c}")
    } else {
        c.to_string()
    }
}

// ------------------------------------------------------------ properties

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wide {
    Inherit,
    Initial,
    Unset,
}

fn wide_keyword(value: &[Token]) -> Option<Wide> {
    match value {
        [Token::Ident(s)] => match s.to_ascii_lowercase().as_str() {
            "inherit" => Some(Wide::Inherit),
            "initial" => Some(Wide::Initial),
            "unset" | "revert" | "revert-layer" | "revert-rule" => Some(Wide::Unset),
            _ => None,
        },
        _ => None,
    }
}

/// `white-space: <'white-space-collapse'> || <'text-wrap-mode'>` (each at
/// most once): the collapse keyword (0 collapse, 1 preserve, 2
/// preserve-breaks, 3 break-spaces) and whether the mode is `nowrap`.
fn white_space_pair(comps: &[&[Token]]) -> Option<(Option<u8>, Option<bool>)> {
    let (mut collapse, mut nowrap) = (None, None);
    for c in comps {
        match values::ident(c)?.as_str() {
            "collapse" if collapse.is_none() => collapse = Some(0),
            "preserve" if collapse.is_none() => collapse = Some(1),
            "preserve-breaks" if collapse.is_none() => collapse = Some(2),
            "break-spaces" if collapse.is_none() => collapse = Some(3),
            "wrap" if nowrap.is_none() => nowrap = Some(false),
            "nowrap" if nowrap.is_none() => nowrap = Some(true),
            // `white-space-trim` keywords: valid, not implemented.
            "discard-before" | "discard-after" | "discard-inner" => {}
            _ => return None,
        }
    }
    Some((collapse, nowrap))
}

fn is_inherited(name: &str) -> bool {
    matches!(
        name,
        "color" | "font" | "font-family" | "font-size" | "font-weight" | "font-stretch" | "font-width" | "font-style" | "line-height" | "letter-spacing"
            | "word-spacing" | "text-align" | "text-underline-offset" | "text-underline-position" | "text-transform" | "text-indent"
            | "white-space" | "white-space-collapse" | "text-wrap-mode" | "text-wrap" | "list-style" | "list-style-type" | "list-style-position" | "visibility" | "cursor"
            | "border-collapse" | "border-spacing" | "direction" | "tab-size" | "word-break" | "overflow-wrap" | "word-wrap"
            | "text-shadow" | "quotes" | "pointer-events" | "user-select" | "font-variant" | "font-variant-caps" | "font-kerning"
            | "caption-side" | "empty-cells" | "list-style-image" | "text-align-last" | "hyphens" | "font-family-x"
            | "accent-color" | "color-scheme" | "font-variation-settings" | "text-emphasis" | "text-emphasis-style"
            | "-webkit-text-stroke" | "-webkit-text-stroke-width" | "-webkit-text-stroke-color" | "-webkit-text-fill-color"
            | "text-emphasis-color" | "text-emphasis-position" | "ruby-position" | "line-break" | "text-wrap-style" | "text-autospace"
            | "font-synthesis" | "font-synthesis-style" | "font-synthesis-small-caps" | "font-synthesis-weight" | "font-synthesis-position" | "caret-color" | "text-justify" | "hyphenate-character" | "text-decoration-skip-ink"
            | "font-size-adjust" | "font-variant-ligatures" | "font-variant-position" | "font-variant-numeric" | "font-variant-east-asian"
            | "font-variant-alternates" | "font-feature-settings" | "font-language-override" | "font-optical-sizing"
            | "orphans" | "widows" | "interpolate-size" | "image-rendering" | "image-orientation" | "writing-mode" | "-webkit-writing-mode" | "text-orientation" | "-webkit-text-orientation" | "text-combine-upright" | "-webkit-text-combine"
    )
}

/// The inherited properties among the rare ones (out of [`is_inherited`]).
#[cold]
#[inline(never)]
fn is_inherited_rare(name: &str) -> bool {
    matches!(name, "font-palette" | "hyphenate-limit-chars" | "hyphenate-limit-lines" | "block-ellipsis") || props::keyword_props::inherited(name)
}

/// Copy the field(s) named by `prop` from `from` into `to`.
/// Copy the computed value of `prop` from `from` to `to` (discretely
/// animated properties).
pub fn copy_computed_property(prop: &str, from: &ComputedStyle, to: &mut ComputedStyle) {
    copy_property(prop, from, to);
}

fn copy_property(prop: &str, from: &ComputedStyle, to: &mut ComputedStyle) {
    if let Some(group) = props::corners::shorthand(prop) {
        for i in group.indices(to) {
            to.border_radii[i] = from.border_radii[i];
            if group.shapes {
                to.corner_shape[i] = from.corner_shape[i];
            }
        }
        to.border_radius = props::effects::max_px_radius(&to.border_radii, to.font_size);
        return;
    }
    match prop {
        "display" => {
            to.display = from.computed_display();
            to.computed_display = None;
            to.run_in = from.run_in;
            to.display_spelling = from.display_spelling;
            to.spelling_for = from.spelling_for;
            to.display_before_blockification = to.display;
            to.webkit_box = from.webkit_box;
            to.grid_lanes = from.grid_lanes;
        }
        "position" => to.position = from.position,
        "position-area" => to.position_area = from.position_area,
        "position-try" => {
            to.position_try_order = from.position_try_order;
            to.position_try_fallbacks = from.position_try_fallbacks.clone();
        }
        "position-try-order" => to.position_try_order = from.position_try_order,
        "position-try-fallbacks" => to.position_try_fallbacks = from.position_try_fallbacks.clone(),
        "position-anchor" => to.position_anchor = from.position_anchor.clone(),
        "position-visibility" => to.position_visibility = from.position_visibility,
        "anchor-scope" => to.anchor_scope = from.anchor_scope.clone(),
        "anchor-name" => to.anchor_names = from.anchor_names.clone(),
        "float" => (to.float, to.float_logical) = (from.float, from.float_logical),
        "clear" => (to.clear, to.clear_logical) = (from.clear, from.clear_logical),
        "flex-direction" => to.flex_direction = from.flex_direction,
        "width" => to.width = from.width,
        "height" => to.height = from.height,
        "min-width" => to.min_width = from.min_width,
        "max-width" => to.max_width = from.max_width,
        "min-height" => to.min_height = from.min_height,
        "max-height" => to.max_height = from.max_height,
        "margin" => to.margin = from.margin,
        "margin-top" => to.margin.top = from.margin.top,
        "margin-right" => to.margin.right = from.margin.right,
        "margin-bottom" => to.margin.bottom = from.margin.bottom,
        "margin-left" => to.margin.left = from.margin.left,
        "padding" => to.padding = from.padding,
        "padding-top" => to.padding.top = from.padding.top,
        "padding-right" => to.padding.right = from.padding.right,
        "padding-bottom" => to.padding.bottom = from.padding.bottom,
        "padding-left" => to.padding.left = from.padding.left,
        "border" => {
            to.computed_border_width = from.computed_border_width;
            to.border_style = from.border_style;
            to.border_color = from.border_color;
            to.border_color_is_current = from.border_color_is_current;
        }
        "border-width" => to.computed_border_width = from.computed_border_width,
        "border-top" | "border-right" | "border-bottom" | "border-left" | "border-top-width" | "border-right-width" | "border-bottom-width"
        | "border-left-width" | "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style" | "border-top-color"
        | "border-right-color" | "border-bottom-color" | "border-left-color" => {
            let side = match prop.split('-').nth(1) {
                Some("top") => 0,
                Some("right") => 1,
                Some("bottom") => 2,
                _ => 3,
            };
            let all = prop.matches('-').count() == 1;
            if all || prop.ends_with("-width") {
                set_side(&mut to.computed_border_width, side, from.computed_border_width.as_array()[side]);
            }
            if all || prop.ends_with("-style") {
                set_side(&mut to.border_style, side, from.border_style.as_array()[side]);
            }
            if all || prop.ends_with("-color") {
                set_side(&mut to.border_color, side, from.border_color.as_array()[side]);
                set_side(&mut to.border_color_is_current, side, from.border_color_is_current.as_array()[side]);
            }
        }
        "border-style" => to.border_style = from.border_style,
        "border-color" => {
            to.border_color = from.border_color;
            to.border_color_is_current = from.border_color_is_current;
        }
        "box-sizing" => to.box_sizing = from.box_sizing,
        "top" => to.inset.top = from.inset.top,
        "right" => to.inset.right = from.inset.right,
        "bottom" => to.inset.bottom = from.inset.bottom,
        "left" => to.inset.left = from.inset.left,
        "inset" => to.inset = from.inset,
        "color" => {
            to.color = from.color;
            to.color_components = from.color_components.clone();
        }
        "background" => {
            to.background_color = from.background_color;
            to.background_color_components = from.background_color_components.clone();
            to.background_image = from.background_image.clone();
            to.background_layers = from.background_layers.clone();
            to.background_spec = from.background_spec.clone();
        }
        "background-color" => {
            to.background_color = from.background_color;
            to.background_color_components = from.background_color_components.clone();
        }
        "opacity" => to.opacity = from.opacity,
        "font" => {
            to.font_family = from.font_family;
            to.font_monospace_only = from.font_monospace_only;
            to.font_family_list = from.font_family_list.clone();
            copy_font_generics(to, from);
            to.font_size = from.font_size;
            to.font_size_keyword = from.font_size_keyword;
            set_font_kerning(to, from.font_features.as_ref().and_then(|f| f.kerning));
            to.set_font_weight(from.computed_font_weight());
            to.font_stretch = from.font_stretch;
            to.font_style = from.font_style;
            to.line_height = from.line_height;
            to.line_height_number = from.line_height_number;
            to.font_variant_small_caps = from.font_variant_small_caps;
        }
        "font-family" => {
            to.font_family = from.font_family;
            to.font_monospace_only = from.font_monospace_only;
            to.font_family_list = from.font_family_list.clone();
            copy_font_generics(to, from);
        }
        "font-size" => {
            to.font_size = from.font_size;
            to.font_size_keyword = from.font_size_keyword;
        }
        "font-weight" => to.set_font_weight(from.computed_font_weight()),
        "font-stretch" | "font-width" => to.font_stretch = from.font_stretch,
        "font-style" => {
            to.font_style = from.font_style;
            if from.rare.is_some() || to.rare.is_some() {
                copy_rare_property(prop, from, to);
            }
        }
        "line-height" => {
            to.line_height = from.line_height;
            to.line_height_number = from.line_height_number;
        }
        "letter-spacing" => {
            to.letter_spacing = from.letter_spacing;
            set_spacing_pct(to, 0, from.spacing_pct.map(|p| p[0]));
        }
        "word-spacing" => {
            to.word_spacing = from.word_spacing;
            set_spacing_pct(to, 1, from.spacing_pct.map(|p| p[1]));
        }
        "text-align" => {
            to.text_align = from.text_align;
            to.text_align_webkit_center = from.text_align_webkit_center;
            to.text_align_last = from.text_align_last;
        }
        "text-align-last" => to.text_align_last = from.text_align_last,
        "text-justify" => to.text_justify = from.text_justify,
        "text-decoration-skip-ink" => to.text_decoration_skip_ink = from.text_decoration_skip_ink,
        "hyphens" => to.hyphens = from.hyphens,
        "hyphenate-character" => to.hyphenate_character = from.hyphenate_character.clone(),
        "text-decoration" => {
            to.text_decoration = from.text_decoration;
            to.text_decoration_color = from.text_decoration_color;
            to.text_decoration_style = from.text_decoration_style;
            to.text_decoration_thickness = from.text_decoration_thickness;
            to.text_decoration_thickness_from_font = from.text_decoration_thickness_from_font;
            to.text_decoration_thickness_pct = from.text_decoration_thickness_pct;
        }
        "text-underline-offset" => to.text_underline_offset = from.text_underline_offset,
        "text-emphasis" => {
            to.text_emphasis_style = from.text_emphasis_style.clone();
            to.text_emphasis_color = from.text_emphasis_color;
        }
        "text-emphasis-style" => to.text_emphasis_style = from.text_emphasis_style.clone(),
        "text-emphasis-color" => to.text_emphasis_color = from.text_emphasis_color,
        "text-emphasis-position" => {
            to.text_emphasis_over = from.text_emphasis_over;
            to.text_emphasis_right = from.text_emphasis_right;
            to.text_emphasis_auto = from.text_emphasis_auto;
        }
        "ruby-position" => to.ruby_under = from.ruby_under,
        "text-wrap-style" => to.text_wrap_style = from.text_wrap_style,
        "text-autospace" => {
            to.text_autospace = from.text_autospace;
            props::keyword_props::copy(prop, from, to);
        }
        "wrap-inside" => to.wrap_inside_avoid = from.wrap_inside_avoid,
        "text-wrap" => {
            to.text_wrap_style = from.text_wrap_style;
            to.set_white_space_parts(None, Some(from.ws_nowrap));
        }
        "font-synthesis" => {
            to.font_synthesis_style = from.font_synthesis_style;
            to.font_synthesis_small_caps = from.font_synthesis_small_caps;
            if from.rare.is_some() || to.rare.is_some() {
                let (weight, position) = (from.rare().font_synthesis_weight, from.rare().font_synthesis_position);
                let t = to.rare_mut();
                (t.font_synthesis_weight, t.font_synthesis_position) = (weight, position);
            }
        }
        "font-synthesis-weight" | "font-synthesis-position" | "caret-color" => {
            if from.rare.is_some() || to.rare.is_some() {
                let r = from.rare().into_owned();
                let t = to.rare_mut();
                match prop {
                    "font-synthesis-weight" => t.font_synthesis_weight = r.font_synthesis_weight,
                    "font-synthesis-position" => t.font_synthesis_position = r.font_synthesis_position,
                    _ => t.caret_color = r.caret_color,
                }
            }
        }
        "font-synthesis-style" => to.font_synthesis_style = from.font_synthesis_style,
        "font-synthesis-small-caps" => to.font_synthesis_small_caps = from.font_synthesis_small_caps,
        "line-break" => to.line_break = from.line_break,
        "columns" | "column-count" | "column-width" | "-webkit-columns" | "-moz-columns" | "-webkit-column-count" | "-moz-column-count"
        | "-webkit-column-width" | "-moz-column-width" => {
            to.multicol = from.multicol;
            to.column_count = from.column_count;
            to.column_width = from.column_width;
            if prop.contains("columns") {
                to.column_height = from.column_height;
                to.column_wrap = from.column_wrap;
            }
        }
        "column-height" => to.column_height = from.column_height,
        "column-wrap" => to.column_wrap = from.column_wrap,
        "column-fill" | "-webkit-column-fill" | "-moz-column-fill" => to.column_fill_auto = from.column_fill_auto,
        "column-span" | "-webkit-column-span" => to.column_span_all = from.column_span_all,
        "break-before" | "page-break-before" | "-webkit-column-break-before" => to.break_before = from.break_before,
        "break-after" | "page-break-after" | "-webkit-column-break-after" => to.break_after = from.break_after,
        "break-inside" | "page-break-inside" | "-webkit-column-break-inside" => to.break_inside = from.break_inside,
        "orphans" => to.orphans = from.orphans,
        "interpolate-size" => to.interpolate_size_keywords = from.interpolate_size_keywords,
        "widows" => to.widows = from.widows,
        "text-underline-position" => to.text_underline_position = from.text_underline_position,
        "text-decoration-inset" => {
            to.text_decoration_inset = from.text_decoration_inset;
            to.text_decoration_inset_auto = from.text_decoration_inset_auto;
        }
        "text-decoration-line" => to.text_decoration = from.text_decoration,
        "text-transform" => {
            to.text_transform = from.text_transform;
            to.text_transform_extra = from.text_transform_extra;
        }
        "text-indent" => {
            to.text_indent = from.text_indent;
            to.text_indent_flags = from.text_indent_flags;
        }
        "white-space" => {
            to.white_space = from.white_space;
            to.ws_collapse = from.ws_collapse;
            to.ws_nowrap = from.ws_nowrap;
        }
        "white-space-collapse" => to.set_white_space_parts(Some(from.ws_collapse), None),
        "text-wrap-mode" => to.set_white_space_parts(None, Some(from.ws_nowrap)),
        "vertical-align" => {
            to.vertical_align = from.vertical_align;
            props::keyword_props::copy_vertical_align_longhands(from, to);
        }
        "list-style" => {
            to.set_list_style_type(from.list_style_type, from.list_style_name().cloned());
            to.list_style_position = from.list_style_position;
            to.list_style_image = from.list_style_image.clone();
        }
        "list-style-image" => to.list_style_image = from.list_style_image.clone(),
        "list-style-type" => to.set_list_style_type(from.list_style_type, from.list_style_name().cloned()),
        "list-style-position" => to.list_style_position = from.list_style_position,
        "overflow" => {
            to.overflow_x = from.overflow_x;
            to.overflow_y = from.overflow_y;
        }
        "overflow-x" => to.overflow_x = from.overflow_x,
        "overflow-clip-margin" => to.overflow_clip_margin = from.overflow_clip_margin,
        "overflow-y" => to.overflow_y = from.overflow_y,
        "visibility" => {
            to.visibility = from.visibility;
            to.visibility_collapse = from.visibility_collapse;
        }
        "z-index" => to.z_index = from.z_index,
        "cursor" => {
            to.cursor = from.cursor;
            to.set_cursor_images(from.cursor_images().cloned());
        }
        "flex" | "-webkit-flex" | "-ms-flex" => {
            to.flex_grow = from.flex_grow;
            to.flex_shrink = from.flex_shrink;
            to.flex_basis = from.flex_basis;
            to.flex_basis_content = from.flex_basis_content;
        }
        "flex-grow" => to.flex_grow = from.flex_grow,
        "flex-shrink" => to.flex_shrink = from.flex_shrink,
        "flex-basis" | "-webkit-flex-basis" | "-ms-flex-preferred-size" => {
            to.flex_basis = from.flex_basis;
            to.flex_basis_content = from.flex_basis_content;
        }
        "flex-wrap" => { to.flex_wrap = from.flex_wrap; to.flex_wrap_balance = from.flex_wrap_balance; }
        "flex-line-count" => to.flex_line_count = from.flex_line_count,
        "flex-flow" => {
            to.flex_direction = from.flex_direction;
            to.flex_wrap = from.flex_wrap;
        }
        "justify-content" => { to.justify_content = from.justify_content; to.justify_content_flags = from.justify_content_flags; }
        "align-items" => { to.align_items = from.align_items; to.align_items_flags = from.align_items_flags; }
        "align-self" => { to.align_self = from.align_self; to.align_self_flags = from.align_self_flags; }
        "align-content" => { to.align_content = from.align_content; to.align_content_flags = from.align_content_flags; }
        "justify-items" => { to.justify_items = from.justify_items; to.justify_items_flags = from.justify_items_flags; }
        "justify-self" => { to.justify_self = from.justify_self; to.justify_self_flags = from.justify_self_flags; }
        "order" => to.order = from.order,
        "reading-flow" => to.reading_flow = from.reading_flow,
        "reading-order" => to.reading_order = from.reading_order,
        "place-content" => {
            copy_property("align-content", from, to);
            copy_property("justify-content", from, to);
        }
        "place-items" => {
            copy_property("align-items", from, to);
            copy_property("justify-items", from, to);
        }
        "place-self" => {
            copy_property("align-self", from, to);
            copy_property("justify-self", from, to);
        }
        "gap" | "grid-gap" => {
            to.row_gap = from.row_gap;
            to.column_gap = from.column_gap;
            to.row_gap_normal = from.row_gap_normal;
            to.column_gap_normal = from.column_gap_normal;
        }
        "row-gap" | "grid-row-gap" => { to.row_gap = from.row_gap; to.row_gap_normal = from.row_gap_normal; }
        "column-gap" | "grid-column-gap" => { to.column_gap = from.column_gap; to.column_gap_normal = from.column_gap_normal; }
        "grid-template-columns" => to.grid_template_columns = from.grid_template_columns.clone(),
        "grid-template-rows" => to.grid_template_rows = from.grid_template_rows.clone(),
        "grid-template-areas" => to.grid_template_areas = from.grid_template_areas.clone(),
        "grid-template" | "grid" => {
            to.grid_template_columns = from.grid_template_columns.clone();
            to.grid_template_rows = from.grid_template_rows.clone();
            to.grid_template_areas = from.grid_template_areas.clone();
            to.grid_auto_flow = from.grid_auto_flow;
            to.grid_auto_rows = from.grid_auto_rows.clone();
            to.grid_auto_columns = from.grid_auto_columns.clone();
        }
        "grid-auto-columns" => to.grid_auto_columns = from.grid_auto_columns.clone(),
        "grid-auto-rows" => to.grid_auto_rows = from.grid_auto_rows.clone(),
        "grid-auto-flow" => to.grid_auto_flow = from.grid_auto_flow,
        "filter" | "-webkit-filter" => {
            to.filters = from.filters.clone();
            to.opacity = from.opacity;
            to.creates_stacking_context = from.creates_stacking_context;
        }
        "clip" => to.clip_rect = from.clip_rect,
        "shape-outside" => {
            to.shape_outside = from.shape_outside.clone();
            to.shape_outside_position_explicit = from.shape_outside_position_explicit;
        }
        p if props::motion::property(p) => props::motion::copy(p, from, to),
        "shape-margin" => to.shape_margin = from.shape_margin,
        "border-shape" => to.border_shape = from.border_shape.clone(),
        "corner-shape" => to.corner_shape = from.corner_shape,
        p if p.starts_with("corner-") && p.ends_with("-shape") => {
            if let Some(indices) = props::effects::corner_indices(p, to) {
                for i in indices {
                    to.corner_shape[i] = from.corner_shape[i];
                }
            }
        }
        "clip-path" | "-webkit-clip-path" => {
            to.clip_path = from.clip_path.clone();
            to.creates_stacking_context = from.creates_stacking_context;
        }
        "backdrop-filter" | "-webkit-backdrop-filter" => {
            to.backdrop_filters = from.backdrop_filters.clone();
        }
        "contain-intrinsic-size" => {
            to.contain_intrinsic_width = from.contain_intrinsic_width;
            to.contain_intrinsic_height = from.contain_intrinsic_height;
            to.contain_intrinsic_width_auto = from.contain_intrinsic_width_auto;
            to.contain_intrinsic_height_auto = from.contain_intrinsic_height_auto;
        }
        "contain-intrinsic-width" | "contain-intrinsic-inline-size" => {
            to.contain_intrinsic_width = from.contain_intrinsic_width;
            to.contain_intrinsic_width_auto = from.contain_intrinsic_width_auto;
        }
        "contain-intrinsic-height" | "contain-intrinsic-block-size" => {
            to.contain_intrinsic_height = from.contain_intrinsic_height;
            to.contain_intrinsic_height_auto = from.contain_intrinsic_height_auto;
        }
        "grid-lanes-direction" => to.grid_lanes_direction = from.grid_lanes_direction,
        "grid-lanes-pack" => to.grid_lanes_dense = from.grid_lanes_dense,
        "fit-tolerance" | "flow-tolerance" => to.fit_tolerance = from.fit_tolerance,
        "grid-lanes" => {
            to.grid_lanes_direction = from.grid_lanes_direction;
            to.grid_template_columns = from.grid_template_columns.clone();
            to.grid_template_rows = from.grid_template_rows.clone();
        }
        "grid-row" | "grid-area" | "grid-column" => {
            to.grid_row_start = from.grid_row_start.clone();
            to.grid_row_end = from.grid_row_end.clone();
            to.grid_column_start = from.grid_column_start.clone();
            to.grid_column_end = from.grid_column_end.clone();
        }
        "grid-row-start" => to.grid_row_start = from.grid_row_start.clone(),
        "grid-row-end" => to.grid_row_end = from.grid_row_end.clone(),
        "grid-column-start" => to.grid_column_start = from.grid_column_start.clone(),
        "grid-column-end" => to.grid_column_end = from.grid_column_end.clone(),
        "background-image" => {
            props::background::set_images(&mut to.background_layers, from.background_layers.iter().map(|l| l.image.clone()));
            to.background_image = from.background_image.clone();
        }
        // `inherit` on one background longhand takes that property only:
        // the layers of this element keep the other properties (an image
        // set on the same element stays), values repeating over them.
        "background-size" | "background-position" | "background-repeat" | "background-attachment" | "background-origin" | "background-clip" => {
            props::background::copy_spec(to, from, prop);
            let initial = [BackgroundLayer::default()];
            let src: &[BackgroundLayer] = if from.background_layers.is_empty() { &initial } else { &from.background_layers };
            if to.background_layers.is_empty() {
                to.background_layers.push(BackgroundLayer::default());
            }
            for (i, layer) in to.background_layers.iter_mut().enumerate() {
                let f = &src[i % src.len()];
                match prop {
                    "background-size" => layer.size = f.size,
                    "background-position" => layer.position = f.position,
                    "background-repeat" => layer.repeat = f.repeat,
                    "background-attachment" => {
                        layer.fixed = f.fixed;
                        layer.local = f.local;
                    }
                    "background-origin" => layer.origin = f.origin,
                    _ => {
                        layer.clip = f.clip;
                        layer.clip_text = f.clip_text;
                        layer.clip_border_area = f.clip_border_area;
                    }
                }
            }
        }
        "background-blend-mode" => props::background::copy_spec(to, from, prop),
        "background-position-x" | "background-position-y" => {
            props::background::copy_spec(to, from, prop);
            let x = prop.ends_with('x');
            let initial = [BackgroundLayer::default()];
            let src: &[BackgroundLayer] = if from.background_layers.is_empty() { &initial } else { &from.background_layers };
            if to.background_layers.is_empty() {
                to.background_layers.push(BackgroundLayer::default());
            }
            for (i, layer) in to.background_layers.iter_mut().enumerate() {
                let p = src[i % src.len()].position;
                if x { layer.position.0 = p.0 } else { layer.position.1 = p.1 }
            }
        }
        "mask" | "-webkit-mask" | "mask-image" | "-webkit-mask-image" | "mask-size" | "-webkit-mask-size" | "mask-position" | "-webkit-mask-position"
        | "mask-repeat" | "-webkit-mask-repeat" | "mask-origin" | "-webkit-mask-origin" | "mask-clip" | "-webkit-mask-clip"
        | "mask-composite" | "-webkit-mask-composite" | "mask-mode" => {
            to.mask_layers = from.mask_layers.clone();
            if matches!(prop, "mask" | "-webkit-mask") {
                to.mask_border = from.mask_border.clone();
            }
        }
        "border-top-left-radius" | "border-top-right-radius" | "border-bottom-right-radius" | "border-bottom-left-radius" => {
            let i = match prop {
                "border-top-left-radius" => 0,
                "border-top-right-radius" => 1,
                "border-bottom-right-radius" => 2,
                _ => 3,
            };
            to.border_radii[i] = from.border_radii[i];
            to.border_radius = props::effects::max_px_radius(&to.border_radii, to.font_size);
        }
        "box-shadow" => to.box_shadow = from.box_shadow.clone(),
        "border-image" | "-webkit-border-image" => to.border_image = from.border_image.clone(),
        "border-image-source" | "border-image-slice" | "border-image-width" | "border-image-outset" | "border-image-repeat" => {
            let src = from.border_image.as_deref().cloned().unwrap_or_default();
            let mut bi = to.border_image.as_deref().cloned().unwrap_or_default();
            match prop {
                "border-image-source" => bi.source = src.source,
                "border-image-slice" => {
                    bi.slice = src.slice;
                    bi.fill = src.fill;
                }
                "border-image-width" => bi.width = src.width,
                "border-image-outset" => bi.outset = src.outset,
                _ => bi.repeat = src.repeat,
            }
            to.border_image = Some(Box::new(bi));
        }
        "cx" | "cy" | "r" | "rx" | "ry" | "x" | "y" => {
            let v = from.svg_geometry.as_deref().copied().unwrap_or_default().get(prop).unwrap_or(Length::Px(0.0));
            to.svg_geometry.get_or_insert_with(Default::default).set(prop, v);
        }
        "mask-border" => to.mask_border = from.mask_border.clone(),
        "mask-border-source" | "mask-border-slice" | "mask-border-width" | "mask-border-outset" | "mask-border-repeat" | "mask-border-mode" => {
            let src = from.mask_border.as_deref().cloned().unwrap_or_default();
            let mut mb = to.mask_border.as_deref().cloned().unwrap_or_default();
            match prop {
                "mask-border-source" => mb.image.source = src.image.source,
                "mask-border-slice" => {
                    mb.image.slice = src.image.slice;
                    mb.image.fill = src.image.fill;
                }
                "mask-border-width" => mb.image.width = src.image.width,
                "mask-border-outset" => mb.image.outset = src.image.outset,
                "mask-border-repeat" => mb.image.repeat = src.image.repeat,
                _ => mb.luminance = src.luminance,
            }
            to.mask_border = if mb == MaskBorder::default() { None } else { Some(Box::new(mb)) };
        }
        "text-shadow" => to.text_shadow = from.text_shadow.clone(),
        "transform" => {
            to.transform = from.transform.clone();
            to.transform_specified = true;
        }
        "transform-origin" => {
            to.transform_origin = from.transform_origin;
            let (z, specified) = from.transform3d.as_ref().map_or((0.0, false), |t| (t.origin_z, t.origin_specified));
            if z != 0.0 || specified || to.transform3d.is_some() {
                let t = to.transform3d_mut();
                t.origin_z = z;
                t.origin_specified = specified;
            }
        }
        "translate" | "rotate" | "scale" | "perspective" | "perspective-origin" | "transform-style" | "-webkit-transform-style" | "backface-visibility"
        | "-webkit-backface-visibility" | "-webkit-perspective" | "-webkit-perspective-origin" | "transform-box" => {
            let d = Transform3dProps::default();
            let f = from.transform3d.as_deref().unwrap_or(&d);
            if from.transform3d.is_none() && to.transform3d.is_none() {
                return;
            }
            let t = to.transform3d_mut();
            match prop {
                "translate" => t.translate = f.translate.clone(),
                "rotate" => t.rotate = f.rotate.clone(),
                "scale" => t.scale = f.scale.clone(),
                "perspective" | "-webkit-perspective" => t.perspective = f.perspective,
                "perspective-origin" | "-webkit-perspective-origin" => t.perspective_origin = f.perspective_origin,
                "transform-style" | "-webkit-transform-style" => t.preserve_3d = f.preserve_3d,
                "transform-box" => t.transform_box = f.transform_box,
                _ => t.backface_hidden = f.backface_hidden,
            }
        }
        "outline" => {
            to.outline_width = from.outline_width;
            to.outline_style = from.outline_style;
            to.outline_auto = from.outline_auto;
            to.outline_color = from.outline_color;
        }
        "outline-width" => to.outline_width = from.outline_width,
        "outline-style" => {
            to.outline_style = from.outline_style;
            to.outline_auto = from.outline_auto;
        }
        "outline-color" => to.outline_color = from.outline_color,
        "outline-offset" => {
            to.outline_offset = from.outline_offset;
            to.outline_offset_inset = from.outline_offset_inset;
        }
        "box-decoration-break" | "-webkit-box-decoration-break" => to.box_decoration_clone = from.box_decoration_clone,
        "text-overflow" => to.text_overflow = from.text_overflow.clone(),
        "word-break" => to.word_break = from.word_break,
        "overflow-wrap" | "word-wrap" => to.overflow_wrap = from.overflow_wrap,
        "text-decoration-color" => to.text_decoration_color = from.text_decoration_color,
        "text-decoration-style" => to.text_decoration_style = from.text_decoration_style,
        "text-decoration-thickness" => {
            to.text_decoration_thickness = from.text_decoration_thickness;
            to.text_decoration_thickness_from_font = from.text_decoration_thickness_from_font;
            to.text_decoration_thickness_pct = from.text_decoration_thickness_pct;
        }
        "direction" => to.direction = from.direction,
        "writing-mode" | "-webkit-writing-mode" => {
            to.writing_mode = from.writing_mode;
            to.writing_sideways = from.writing_sideways;
        }
        "text-orientation" | "-webkit-text-orientation" => to.text_orientation = from.text_orientation,
        "text-combine-upright" | "-webkit-text-combine" => to.text_combine_upright = from.text_combine_upright,
        "unicode-bidi" => to.unicode_bidi = from.unicode_bidi,
        "tab-size" => {
            to.tab_size = from.tab_size;
            to.tab_size_length = from.tab_size_length;
        }
        "content-visibility" => {
            to.content_visibility_hidden = from.content_visibility_hidden;
            to.content_visibility_auto = from.content_visibility_auto;
        }
        "overflow-anchor" => to.overflow_anchor_none = from.overflow_anchor_none,
        "overscroll-behavior" => {
            to.overscroll_x = from.overscroll_x;
            to.overscroll_y = from.overscroll_y;
        }
        "overscroll-behavior-x" | "overscroll-behavior-inline" => to.overscroll_x = from.overscroll_x,
        "overscroll-behavior-y" | "overscroll-behavior-block" => to.overscroll_y = from.overscroll_y,
        "scroll-behavior" => to.scroll_smooth = from.scroll_smooth,
        "margin-trim" => to.margin_trim = from.margin_trim,
        "container-type" | "container" | "container-name" => {
            if prop != "container-name" {
                to.container_size = from.container_size;
                to.container_inline = from.container_inline;
                to.container_scroll_state = from.container_scroll_state;
                to.container_anchored = from.container_anchored;
            }
            if prop != "container-type" {
                to.container_names = from.container_names.clone();
            }
        }
        "contain" => {
            to.contain_paint = from.contain_paint;
            to.contain_layout = from.contain_layout;
            to.contain_size = from.contain_size;
            to.contain_inline_size = from.contain_inline_size;
            to.contain_style = from.contain_style;
            to.creates_stacking_context = from.creates_stacking_context;
        }
        "-webkit-line-clamp" | "line-clamp" => {
            to.line_clamp = from.line_clamp;
            to.line_clamp_auto = from.line_clamp_auto;
            to.max_lines = from.max_lines;
            to.max_lines_auto = from.max_lines_auto;
            to.continuation = from.continuation;
            to.block_ellipsis = from.block_ellipsis.clone();
        }
        "max-lines" => (to.max_lines, to.max_lines_auto) = (from.max_lines, from.max_lines_auto),
        "continue" => to.continuation = from.continuation,
        "block-ellipsis" => to.block_ellipsis = from.block_ellipsis.clone(),
        "font-size-adjust" => to.font_size_adjust = from.font_size_adjust,
        "-webkit-text-stroke" => to.set_text_stroke(from.text_stroke()),
        "-webkit-text-stroke-width" => to.set_text_stroke(TextStroke { width: from.text_stroke().width, ..to.text_stroke() }),
        "-webkit-text-stroke-color" => to.set_text_stroke(TextStroke { color: from.text_stroke().color, ..to.text_stroke() }),
        "-webkit-text-fill-color" => to.text_fill_color = from.text_fill_color,
        "font-variant" => {
            to.font_variant_small_caps = from.font_variant_small_caps;
            to.font_features = from.font_features.clone();
        }
        "font-variant-caps" => {
            to.font_variant_small_caps = from.font_variant_small_caps;
            let mut f = to.font_features.as_deref().cloned().unwrap_or_default();
            f.caps = from.font_features.as_ref().map(|g| g.caps.clone()).unwrap_or_default();
            to.font_features = if f == FontFeatureProps::default() { None } else { Some(std::rc::Rc::new(f)) };
        }
        "font-feature-settings" | "font-kerning" | "font-variant-ligatures" | "font-variant-position" | "font-variant-numeric"
        | "font-variant-east-asian" | "font-variant-alternates" | "font-language-override" => {
            let src = from.font_features.as_deref().cloned().unwrap_or_default();
            let mut f = to.font_features.as_deref().cloned().unwrap_or_default();
            match prop {
                "font-feature-settings" => f.settings = src.settings,
                "font-kerning" => f.kerning = src.kerning,
                "font-variant-ligatures" => f.ligatures = src.ligatures,
                "font-variant-position" => f.position = src.position,
                "font-variant-numeric" => f.numeric = src.numeric,
                "font-variant-east-asian" => f.east_asian = src.east_asian,
                "font-language-override" => f.language = src.language,
                _ => {
                    f.alternates = src.alternates;
                    f.alternates_named = src.alternates_named;
                    f.alternates_resolved = src.alternates_resolved;
                }
            }
            to.font_features = if f == FontFeatureProps::default() { None } else { Some(std::rc::Rc::new(f)) };
        }
        "font-variation-settings" => to.font_variation_settings = from.font_variation_settings.clone(),
        "object-fit" => to.object_fit = from.object_fit,
        "object-position" => to.object_position = from.object_position,
        "object-view-box" => to.object_view_box = from.object_view_box,
        "aspect-ratio" => { to.aspect_ratio_terms = from.aspect_ratio_terms; to.aspect_ratio_auto = from.aspect_ratio_auto; }
        "image-rendering" => (to.image_rendering_pixelated, to.image_rendering) = (from.image_rendering_pixelated, from.image_rendering),
        "image-orientation" => to.image_orientation_none = from.image_orientation_none,
        "accent-color" => to.accent_color = from.accent_color,
        "color-scheme" => {
            to.color_scheme_dark = from.color_scheme_dark;
            props::keyword_props::copy("color-scheme", from, to);
        }
        "content" => to.copy_content(from),
        "counter-reset" => to.counter_reset = from.counter_reset.clone(),
        "counter-set" => to.counter_set = from.counter_set.clone(),
        "counter-increment" => to.counter_increment = from.counter_increment.clone(),
        "quotes" => {
            to.quotes = from.quotes.clone();
            if from.rare.is_some() || to.rare.is_some() {
                to.rare_mut().quotes = from.rare().quotes;
            }
        }
        "pointer-events" => to.pointer_events = from.pointer_events,
        "user-select" => to.user_select = from.user_select,
        "resize" => to.resize = from.resize,
        "appearance" | "-webkit-appearance" => to.appearance = from.appearance,
        "transition-behavior" => {
            let behavior = &from.transitions;
            if to.transitions.is_empty() && !behavior.is_empty() {
                to.transitions.push(Transition { property: "all".into(), duration: 0.0, delay: 0.0, timing: "ease".into(), allow_discrete: false });
            }
            if to.transitions.len() < behavior.len() {
                to.transitions.resize_with(behavior.len(), || Transition {
                    property: String::new(), duration: 0.0, delay: 0.0, timing: "ease".into(), allow_discrete: false,
                });
            }
            for (i, entry) in to.transitions.iter_mut().enumerate() {
                entry.allow_discrete = !behavior.is_empty() && behavior[i % behavior.len()].allow_discrete;
            }
        }
        "transition" | "transition-property" | "transition-duration" | "transition-delay" | "transition-timing-function" => {
            to.transitions = from.transitions.clone()
        }
        "animation-composition" => to.animation_composition.clone_from(&from.animation_composition),
        "animation" | "animation-name" | "animation-duration" | "animation-delay" | "animation-timing-function"
        | "animation-iteration-count" | "animation-direction" | "animation-fill-mode" => {
            to.animations = from.animations.clone();
            if prop == "animation" {
                props::timeline::copy(prop, from, to);
            }
        }
        "border-collapse" => to.border_collapse = from.border_collapse,
        "border-spacing" => to.border_spacing = from.border_spacing,
        "table-layout" => to.table_layout_fixed = from.table_layout_fixed,
        "caption-side" => to.caption_side_bottom = from.caption_side_bottom,
        "empty-cells" => to.empty_cells_hide = from.empty_cells_hide,
        "isolation" | "will-change" => {
            to.creates_stacking_context = from.creates_stacking_context;
            to.will_change_cb = from.will_change_cb;
            to.will_change_abs_cb = from.will_change_abs_cb;
            to.isolate = from.isolate;
            if prop == "will-change" && (from.rare.is_some() || to.rare.is_some()) {
                let w = from.rare.as_ref().and_then(|r| r.will_change().cloned());
                to.rare_mut().set_own(|o| o.will_change = w);
            }
        }
        "mix-blend-mode" => {
            to.creates_stacking_context = from.creates_stacking_context;
            to.mix_blend_mode = from.mix_blend_mode;
        }
        _ => copy_rare_property(prop, from, to),
    }
}

/// [`copy_property`] for the rarely used properties (anything else is
/// ignored).
#[cold]
#[inline(never)]
fn copy_rare_property(prop: &str, from: &ComputedStyle, to: &mut ComputedStyle) {
    match prop {
        "font-style" => {
            if from.rare.as_ref().is_some_and(|r| r.font_oblique().is_some()) || to.rare.as_ref().is_some_and(|r| r.font_oblique().is_some()) {
                let o = from.rare.as_ref().and_then(|r| r.font_oblique());
                to.rare_mut().set_more(|m| m.font_oblique = o);
            }
        }
        // (With the CSS Gaps lists.)
        "column-rule" | "-webkit-column-rule" | "-moz-column-rule" => { props::gaps::copy("column-rule", from, to); }
        "column-rule-width" | "-webkit-column-rule-width" | "-moz-column-rule-width" => { props::gaps::copy("column-rule-width", from, to); }
        "column-rule-style" | "-webkit-column-rule-style" | "-moz-column-rule-style" => { props::gaps::copy("column-rule-style", from, to); }
        "column-rule-color" | "-webkit-column-rule-color" | "-moz-column-rule-color" => { props::gaps::copy("column-rule-color", from, to); }
        p if props::timeline::property(p) => props::timeline::copy(p, from, to),
        "font-palette" | "hyphenate-limit-chars" | "hyphenate-limit-lines" => {
            if from.rare.is_none() && to.rare.is_none() {
                return;
            }
            let src = from.rare.as_ref().and_then(|r| r.more.as_deref()).cloned().unwrap_or_default();
            to.rare_mut().set_more(|t| match prop {
                "font-palette" => t.font_palette = src.font_palette,
                "hyphenate-limit-chars" => t.hyphenate_limit_chars = src.hyphenate_limit_chars,
                _ => t.hyphenate_limit_lines = src.hyphenate_limit_lines,
            });
        }
        "shape-image-threshold" => {
            let v = from.rare.as_ref().map_or(0.0, |r| r.shape_image_threshold());
            if v != 0.0 || to.rare.as_ref().is_some_and(|r| r.own.is_some()) {
                to.rare_mut().set_own(|o| o.shape_image_threshold = v);
            }
        }
        "scroll-margin" | "scroll-margin-top" | "scroll-margin-right" | "scroll-margin-bottom" | "scroll-margin-left"
        | "scroll-padding" | "scroll-padding-top" | "scroll-padding-right" | "scroll-padding-bottom" | "scroll-padding-left" => {
            let src = from.rare.as_ref().and_then(|r| r.scroll()).cloned().unwrap_or_default();
            if src == ScrollEdges::default() && to.rare.as_ref().is_none_or(|r| r.scroll().is_none()) {
                to.scroll_margin_top = from.scroll_margin_top;
                return;
            }
            let mut edges = to.rare.as_ref().and_then(|r| r.scroll()).cloned().unwrap_or_default();
            let padding = prop.starts_with("scroll-padding");
            let side = match prop.rsplit('-').next() { Some("top") => Some(0), Some("right") => Some(1), Some("bottom") => Some(2), Some("left") => Some(3), _ => None };
            for i in 0..4 {
                if side.is_some_and(|s| s != i) { continue; }
                if padding { edges.padding[i] = src.padding[i]; } else { edges.margin[i] = src.margin[i]; }
            }
            to.scroll_margin_top = edges.margin[0];
            let edges = (edges != ScrollEdges::default()).then(|| Box::new(edges));
            to.rare_mut().set_own(|o| o.scroll = edges);
        }
        // (Keyword properties, then other CSS Gaps properties.)
        p => {
            if !props::keyword_props::copy(p, from, to) && !props::trigger::copy(p, from, to) {
                props::gaps::copy(p, from, to);
            }
        }
    }
}

/// Apply a `font-size` value. Returns the size of an absolute keyword
/// (`medium` = 16px), which depends on the final font family.
/// Set `font-kerning` (None: `auto`) in the style's feature properties.
fn set_font_kerning(style: &mut ComputedStyle, kerning: Option<bool>) {
    if style.font_features.as_ref().map_or(kerning.is_none(), |f| f.kerning == kerning) {
        return;
    }
    let mut f = style.font_features.as_deref().cloned().unwrap_or_default();
    f.kerning = kerning;
    style.font_features = if f == FontFeatureProps::default() { None } else { Some(std::rc::Rc::new(f)) };
}

/// The computed `zoom` of an element: the last valid declaration (`normal`,
/// `0` and `0%` compute to 1).
fn declared_zoom<'a>(decls: impl Iterator<Item = (&'a str, &'a [Token])>, parent: &ComputedStyle) -> f32 {
    let mut zoom = 1.0;
    for (name, value) in decls {
        if name != "zoom" {
            continue;
        }
        if let Some(w) = wide_keyword(value) {
            zoom = if w == Wide::Inherit { parent.zoom } else { 1.0 };
            continue;
        }
        let comps = values::components(value);
        let [c] = comps.as_slice() else { continue };
        if values::is_ident(c, "normal") {
            zoom = 1.0;
            continue;
        }
        if let Some(n) = zoom_number(c) {
            zoom = if n == 0.0 { 1.0 } else { n };
        }
    }
    zoom
}

/// A `<number [0,inf]> | <percentage [0,inf]>`, calculations included.
pub fn zoom_number(c: &[Token]) -> Option<f32> {
    let n = match c {
        [Token::Number(n, _)] => *n as f32,
        [Token::Percentage(p)] => p / 100.0,
        _ => crate::color_model::alpha_value(c).map(|a| a as f32).or_else(|| values::number(c))?,
    };
    (n >= 0.0 && n.is_finite()).then_some(n)
}

const MONO_SCALE: f32 = 13.0 / 16.0;

/// Extract the size for the early font pass in both the cascade and
/// animation keyframes. A CSS-wide keyword on the shorthand sets it too.
fn declared_font_size<'a>(name: &str, value: &'a [Token]) -> Option<std::borrow::Cow<'a, [Token]>> {
    use std::borrow::Cow;
    if name == "font-size" || wide_keyword(value).is_some() {
        Some(Cow::Borrowed(value))
    } else {
        parse_font_shorthand(value)?.size.map(Cow::Owned)
    }
}

fn apply_font_size(value: &[Token], style: &mut ComputedStyle, parent: &ComputedStyle, ctx: &LengthContext) -> Option<f32> {
    if let Some(w) = wide_keyword(value) {
        match w {
            Wide::Initial => {
                style.font_size = 16.0 * ctx.zoom;
                return Some(16.0 * ctx.zoom);
            }
            _ => style.font_size = parent.computed_font_size(),
        }
        return None;
    }
    let comps = values::components(value);
    if comps.len() != 1 {
        return None;
    }
    if let Some(kw) = values::ident(comps[0]) {
        let px = match kw.as_str() {
            "xx-small" => 9.0,
            "x-small" => 10.0,
            "small" => 13.0,
            "medium" => 16.0,
            "large" => 18.0,
            "x-large" => 24.0,
            "xx-large" => 32.0,
            "xxx-large" => 48.0,
            "smaller" => {
                style.font_size = parent.computed_font_size() / 1.2;
                return None;
            }
            "larger" => {
                style.font_size = parent.computed_font_size() * 1.2;
                return None;
            }
            // (`math-depth` does not scale it here.)
            "math" => {
                style.font_size = parent.computed_font_size();
                return None;
            }
            _ => return None,
        };
        style.font_size = px * ctx.zoom;
        return Some(px * ctx.zoom);
    }
    // Negative plain values are invalid (only calc() clamps).
    if matches!(comps[0], [Token::Percentage(n) | Token::Dimension(n, _)] if *n < 0.0) {
        return None;
    }
    if let Some(lv) = values::parse_length(comps[0]) {
        // A percentage in a math expression has the same basis as a
        // standalone percentage: the parent's computed size.
        if let Some(px) = lv.resolve(ctx).resolve(ctx.font_size) {
            style.font_size = px.max(0.0);
        }
    }
    None
}

/// `fit-content(<length-percentage>)` of a width property (heights keep
/// the keyword behaviour).
fn fit_content_fn(c: &[Token], ctx: &LengthContext, width: bool) -> Option<Length> {
    if !width {
        return None;
    }
    let args = props::fn_args(c);
    let [arg] = args.as_slice() else { return None };
    let [arg] = arg.as_slice() else { return None };
    let node = match resolve_len_no_auto(arg, ctx)? {
        Length::Px(v) if v >= 0.0 => MathNode::Leaf(v, 0.0),
        Length::Percent(p) if p >= 0.0 => MathNode::Leaf(0.0, p),
        Length::Calc(px, p) => MathNode::Leaf(px, p),
        Length::Math(id) => (*math_node(id)?).clone(),
        _ => return None,
    };
    Some(Length::Math(intern_math(MathNode::FitContent(Box::new(node)))))
}

/// Sizes and padding reject negative literals. Calculations can cross
/// zero after substitution or unit conversion. Clamp a resolved value
/// in its own unit and defer mixed calculations to layout.
pub(crate) fn nonnegative_box_length(c: &[Token], ctx: &LengthContext, allow_anchor: bool) -> Option<Length> {
    if !non_negative(c) { return None; }
    let length = if allow_anchor {
        props::anchor_length::length(c, false, ctx)?
    } else {
        resolve_len_no_auto(c, ctx)?
    };
    Some(match length {
        Length::Auto => return None,
        Length::Px(px) => Length::Px(px.max(0.0)),
        Length::Percent(p) => Length::Percent(p.max(0.0)),
        other => other,
    })
}

/// Resolve a length that may not be `auto` or negative-sensitive.
/// `vertical-align` is a shorthand (CSS Inline 3 §4.3). Layout reads the
/// alignment as one value: a box alignment (`middle`, `text-top`,
/// `text-bottom`), else the shift. A shift that comes with an alignment is
/// kept as `baseline-shift`.
fn apply_vertical_align(comps: &[&[Token]], style: &mut ComputedStyle, ctx: &LengthContext) {
    use props::keyword_props::{set_vertical_align_longhands, vertical_align_parts};
    let Some(parts) = vertical_align_parts(comps) else { return };
    let boxed = match parts.alignment.as_deref() {
        Some("middle") => Some(VerticalAlign::Middle),
        Some("text-top") => Some(VerticalAlign::TextTop),
        Some("text-bottom") => Some(VerticalAlign::TextBottom),
        _ => None,
    };
    let mut align = VerticalAlign::Baseline;
    // The shift as `baseline-shift` stores it, and its text when it is
    // relative to the line height.
    let (mut stored, mut relative) = (None, None);
    if let Some(c) = parts.shift {
        if let Some(kw) = values::ident(c) {
            align = match kw.as_str() {
                "sub" => VerticalAlign::Sub,
                "super" => VerticalAlign::Super,
                "top" => VerticalAlign::Top,
                "bottom" => VerticalAlign::Bottom,
                _ => VerticalAlign::Baseline,
            };
            if parts.alignment.is_some() || kw == "center" {
                stored = Some(kw);
            }
        } else {
            let Some(l) = resolve_len_no_auto(c, ctx) else { return };
            let (px, percent) = match l {
                Length::Px(v) => (v, 0.0),
                Length::Percent(p) => (0.0, p),
                Length::Calc(v, p) => (v, p),
                _ => return,
            };
            align = VerticalAlign::Length(px + style.line_height_px() * percent / 100.0);
            relative = props::keyword_props::relative_shift_text(px, percent);
            if parts.alignment.is_some() {
                stored = Some(if percent != 0.0 { format!("{percent}%") } else { format!("{px}px") });
            }
        }
    }
    style.vertical_align = boxed.unwrap_or(align);
    set_vertical_align_longhands(style, parts.source, parts.alignment.as_deref(), stored, relative);
}

fn resolve_len_no_auto(c: &[Token], ctx: &LengthContext) -> Option<Length> {
    let l = values::parse_length(c)?;
    if l.is_auto() {
        return None;
    }
    Some(l.resolve(ctx))
}

fn color_of(c: &[Token], style: &ComputedStyle) -> Option<Color> {
    match values::parse_color_component(c)? {
        ColorValue::Color(col) => Some(col),
        ColorValue::CurrentColor => Some(style.color),
    }
}

fn parse_edges<'a, T: Copy>(comps: &[&'a [Token]], f: impl Fn(&'a [Token]) -> Option<T>) -> Option<Edges<T>> {
    let vals: Option<Vec<T>> = comps.iter().map(|c| f(c)).collect();
    let v = vals?;
    Some(match v.len() {
        1 => Edges::all(v[0]),
        2 => Edges { top: v[0], right: v[1], bottom: v[0], left: v[1] },
        3 => Edges { top: v[0], right: v[1], bottom: v[2], left: v[1] },
        4 => Edges { top: v[0], right: v[1], bottom: v[2], left: v[3] },
        _ => return None,
    })
}

const BORDER_COLORS: [&str; 4] = ["border-top-color", "border-right-color", "border-bottom-color", "border-left-color"];

/// Write an interpolated width while preserving the used width contract.
pub fn apply_animated_border_width(style: &mut ComputedStyle, side: usize, width: f32) {
    set_side(&mut style.computed_border_width, side, width);
    let used = if style.border_style.as_array()[side].is_visible() { width } else { 0.0 };
    set_side(&mut style.border_width, side, used);
}

/// The result of interpolation is an absolute color, including when the
/// underlying declaration used the current color.
pub fn apply_animated_border_color(style: &mut ComputedStyle, side: usize, color: Color) {
    set_side(&mut style.border_color, side, color);
    set_side(&mut style.border_color_is_current, side, false);
    set_current_color_dependency(style, BORDER_COLORS[side], None);
}

fn border_color_sides(name: &str) -> &'static [usize] {
    match name {
        "border" | "border-color" => &[0, 1, 2, 3],
        "border-top" | "border-top-color" => &[0],
        "border-right" | "border-right-color" => &[1],
        "border-bottom" | "border-bottom-color" => &[2],
        "border-left" | "border-left-color" => &[3],
        _ => &[],
    }
}

fn set_border_color(style: &mut ComputedStyle, parent: &ComputedStyle, side: usize, value: &[Token], color: ColorValue) {
    match color {
        ColorValue::CurrentColor => {
            set_side(&mut style.border_color_is_current, side, true);
            track_current_color(style, parent, BORDER_COLORS[side], &[]);
        }
        ColorValue::Color(color) => {
            set_side(&mut style.border_color_is_current, side, false);
            set_side(&mut style.border_color, side, color);
            track_current_color(style, parent, BORDER_COLORS[side], value);
        }
    }
}

fn resolve_borders(style: &mut ComputedStyle) {
    // Only the used widths are zero for `none` and `hidden`; inheritance
    // takes the computed widths regardless of the parent's border styles.
    let widths = style.computed_border_width.as_array();
    let styles = style.border_style.as_array();
    let current = style.border_color_is_current.as_array();
    for side in 0..4 {
        set_side(&mut style.border_width, side, if styles[side].is_visible() { widths[side] } else { 0.0 });
        if current[side] {
            set_side(&mut style.border_color, side, style.color);
        }
    }
}

fn border_width(c: &[Token], ctx: &LengthContext) -> Option<f32> {
    if let Some(kw) = values::ident(c) {
        return match kw.as_str() {
            "thin" => Some(1.0 * ctx.zoom),
            "medium" => Some(3.0 * ctx.zoom),
            "thick" => Some(5.0 * ctx.zoom),
            _ => None,
        };
    }
    if values::negative_literal(c) {
        return None;
    }
    match values::parse_length(c)?.resolve(ctx) {
        // Widths snap to whole device pixels, never below 1px when not
        // zero (Blink).
        Length::Px(v) if v > 0.0 && v < 1.0 => Some(1.0),
        Length::Px(v) => Some((v.max(0.0) + 0.0005).floor()),
        _ => None,
    }
}

/// Not a negative number, length or percentage literal (properties such as
/// padding reject them).
fn non_negative(c: &[Token]) -> bool {
    !values::negative_literal(c)
}

fn border_style(c: &[Token]) -> Option<BorderStyle> {
    Some(match values::ident(c)?.as_str() {
        "none" => BorderStyle::None,
        "hidden" => BorderStyle::Hidden,
        "solid" | "inset" | "outset" => BorderStyle::Solid,
        "groove" => BorderStyle::Groove,
        "ridge" => BorderStyle::Ridge,
        "dashed" => BorderStyle::Dashed,
        "dotted" => BorderStyle::Dotted,
        "double" => BorderStyle::Double,
        _ => return None,
    })
}

/// A parsed `display` value: the box kind it computes to, the canonical
/// keywords when `display_css` of that kind would say less, and the flags
/// the box kinds do not carry.
pub(crate) struct DisplaySpec {
    pub display: Display,
    pub text: Option<&'static str>,
    pub lanes: bool,
    pub run_in: bool,
}

/// The canonical serialization of a specified `display` (CSS Display 3
/// §2.1), `None` when the value is invalid. Single keywords stay as written
/// (legacy aliases included).
pub fn display_specified(tokens: &[Token]) -> Option<String> {
    let comps = values::components(tokens);
    let spec = display_spec(&comps)?;
    if let [c] = comps.as_slice() {
        let k = values::ident(c)?;
        if k != "flow" {
            return Some(k);
        }
    }
    // `block math` computes to a plain block but stays a two-keyword value
    // when serialized as specified (it has no single-keyword form).
    if spec.text.is_none() && spec.display == Display::Block && comps.len() == 2
        && comps.iter().any(|c| values::ident(c).as_deref() == Some("math")) {
        return Some("block math".to_string());
    }
    Some(spec.text.unwrap_or_else(|| spec.display.keyword()).to_string())
}

/// `display`: the single-keyword legacy forms plus the two- and
/// three-keyword `<display-outside> || <display-inside>` syntax with
/// `list-item`, serialized canonically (CSS Display 3 §2).
pub(crate) fn display_spec(comps: &[&[Token]]) -> Option<DisplaySpec> {
    let idents: Vec<String> = comps.iter().filter_map(|c| values::ident(c)).collect();
    if idents.is_empty() || idents.len() != comps.len() {
        return None;
    }
    let plain = |display, text| Some(DisplaySpec { display, text, lanes: false, run_in: false });
    if idents.len() == 1 {
        return match idents[0].as_str() {
            "none" => plain(Display::None, None),
            "block" => plain(Display::Block, None),
            "flow-root" | "-webkit-flow-root" => plain(Display::FlowRoot, None),
            "inline" | "math" => plain(Display::Inline, None),
            "inline-block" => plain(Display::InlineBlock, None),
            "list-item" => plain(Display::ListItem, None),
            "flex" | "-webkit-box" | "-webkit-flex" | "-ms-flexbox" => plain(Display::Flex, None),
            "inline-flex" | "-webkit-inline-box" | "-webkit-inline-flex" => plain(Display::InlineFlex, None),
            "grid" | "-ms-grid" => plain(Display::Grid, None),
            "inline-grid" => plain(Display::InlineGrid, None),
            "grid-lanes" => Some(DisplaySpec { display: Display::Grid, text: Some("grid-lanes"), lanes: true, run_in: false }),
            "inline-grid-lanes" => Some(DisplaySpec { display: Display::InlineGrid, text: Some("inline-grid-lanes"), lanes: true, run_in: false }),
            "table" => plain(Display::Table, None),
            "inline-table" => plain(Display::InlineTable, None),
            "table-row" => plain(Display::TableRow, None),
            "table-row-group" => plain(Display::TableRowGroup, None),
            "table-header-group" => plain(Display::TableHeaderGroup, None),
            "table-footer-group" => plain(Display::TableFooterGroup, None),
            "table-cell" => plain(Display::TableCell, None),
            "table-caption" => plain(Display::TableCaption, None),
            "table-column" => plain(Display::TableColumn, None),
            "table-column-group" => plain(Display::TableColumnGroup, None),
            "contents" => plain(Display::Contents, None),
            "ruby" => plain(Display::Inline, Some("ruby")),
            "ruby-base" => plain(Display::Inline, Some("ruby-base")),
            "ruby-text" => plain(Display::Inline, Some("ruby-text")),
            // A run-in is block-level unless it runs into the next block
            // (see `ComputedStyle::run_in`).
            "run-in" => Some(DisplaySpec { display: Display::Block, text: Some("run-in"), lanes: false, run_in: true }),
            "flow" => plain(Display::Block, None),
            _ => None,
        };
    }
    if idents.len() > 3 {
        return None;
    }
    // Each kind at most once; `list-item` goes with a flow inner only.
    #[derive(PartialEq, Clone, Copy)]
    enum Outer { Block, Inline, RunIn }
    #[derive(PartialEq, Clone, Copy)]
    enum Inner { Flow, FlowRoot, Table, Flex, Grid, Lanes, Ruby, Math }
    let (mut outer, mut inner, mut item) = (None, None, false);
    for i in &idents {
        let o = match i.as_str() {
            "block" => Some(Outer::Block),
            "inline" => Some(Outer::Inline),
            "run-in" => Some(Outer::RunIn),
            _ => None,
        };
        if let Some(o) = o {
            if outer.replace(o).is_some() {
                return None;
            }
            continue;
        }
        let n = match i.as_str() {
            "flow" => Inner::Flow,
            "flow-root" => Inner::FlowRoot,
            "table" => Inner::Table,
            "flex" => Inner::Flex,
            "grid" => Inner::Grid,
            "grid-lanes" => Inner::Lanes,
            "ruby" => Inner::Ruby,
            "math" => Inner::Math,
            "list-item" => {
                if std::mem::replace(&mut item, true) {
                    return None;
                }
                continue;
            }
            _ => return None,
        };
        if inner.replace(n).is_some() {
            return None;
        }
    }
    if item && !matches!(inner, None | Some(Inner::Flow | Inner::FlowRoot)) {
        return None;
    }
    let default_outer = if inner == Some(Inner::Ruby) { Outer::Inline } else { Outer::Block };
    let outer = outer.unwrap_or(default_outer);
    let inner = inner.unwrap_or(Inner::Flow);
    let (display, text): (Display, Option<&'static str>) = if item {
        let root = inner == Inner::FlowRoot;
        // An inline-level flow-root list item is an atomic inline: the engine
        // lays it out as an inline-block (it has no inline list-item box), so
        // `::first-letter` and line layout do not reach into it.
        let kind = if outer == Outer::Inline && root { Display::InlineBlock } else { Display::ListItem };
        (kind, match (outer, root) {
            (Outer::Block, false) => None,
            (Outer::Block, true) => Some("flow-root list-item"),
            (Outer::Inline, false) => Some("inline list-item"),
            (Outer::Inline, true) => Some("inline flow-root list-item"),
            (Outer::RunIn, false) => Some("run-in list-item"),
            (Outer::RunIn, true) => Some("run-in flow-root list-item"),
        })
    } else {
        match (inner, outer) {
            (Inner::Flow | Inner::Math, Outer::Block) => (Display::Block, None),
            (Inner::Flow | Inner::Math, Outer::Inline) => (Display::Inline, None),
            (Inner::Flow, Outer::RunIn) => (Display::Block, Some("run-in")),
            (Inner::Math, Outer::RunIn) => (Display::Block, None),
            (Inner::FlowRoot, Outer::Block) => (Display::FlowRoot, None),
            (Inner::FlowRoot, Outer::Inline) => (Display::InlineBlock, None),
            (Inner::FlowRoot, Outer::RunIn) => (Display::FlowRoot, Some("run-in flow-root")),
            (Inner::Table, Outer::Block) => (Display::Table, None),
            (Inner::Table, Outer::Inline) => (Display::InlineTable, None),
            (Inner::Table, Outer::RunIn) => (Display::Table, Some("run-in table")),
            (Inner::Flex, Outer::Block) => (Display::Flex, None),
            (Inner::Flex, Outer::Inline) => (Display::InlineFlex, None),
            (Inner::Flex, Outer::RunIn) => (Display::Flex, Some("run-in flex")),
            (Inner::Grid, Outer::Block) => (Display::Grid, None),
            (Inner::Grid, Outer::Inline) => (Display::InlineGrid, None),
            (Inner::Grid, Outer::RunIn) => (Display::Grid, Some("run-in grid")),
            (Inner::Lanes, Outer::Block) => (Display::Grid, Some("grid-lanes")),
            (Inner::Lanes, Outer::Inline) => (Display::InlineGrid, Some("inline grid-lanes")),
            (Inner::Lanes, Outer::RunIn) => (Display::Grid, Some("run-in grid-lanes")),
            (Inner::Ruby, Outer::Block) => (Display::Block, Some("block ruby")),
            (Inner::Ruby, Outer::Inline) => (Display::Inline, Some("ruby")),
            (Inner::Ruby, Outer::RunIn) => (Display::Block, Some("run-in ruby")),
        }
    };
    Some(DisplaySpec { display, text, lanes: inner == Inner::Lanes, run_in: outer == Outer::RunIn && display == Display::Block && !item })
}

pub(crate) fn family_of(comps: &[&[Token]]) -> Option<Family> {
    let lists = values::split_commas(comps);
    // The generic family the list names; without one, what its names are like.
    let generic = lists.iter().find_map(|fam| match fam.as_slice() {
        [[Token::Ident(word)]] => crate::props::text::selected_generic(&word.to_ascii_lowercase()),
        _ => None,
    });
    if generic.is_some() {
        return generic;
    }
    for fam in lists {
        let mut name = String::new();
        for c in fam {
            match c {
                [Token::Ident(s)] | [Token::String(s)] => {
                    if !name.is_empty() {
                        name.push(' ');
                    }
                    name.push_str(s);
                }
                _ => {}
            }
        }
        let n = name.to_ascii_lowercase();
        if n.is_empty() {
            continue;
        }
        if n == "monospace" || n.contains("mono") || n.contains("courier") || n.contains("menlo") || n.contains("consolas")
            || n.contains("code") || n.contains("inconsolata") || n == "ui-monospace"
        {
            return Some(Family::Mono);
        }
        if n.contains("sans") {
            return Some(Family::Sans);
        }
        if n == "serif" || n.contains("georgia") || n.contains("times") || n.contains("garamond") || n.contains("cambria")
            || n.contains("book") || n.contains("palatino") || n.contains("baskerville") || n.contains("merriweather")
            || n.contains("playfair") || n.contains("ui-serif") || n.contains("lora")
        {
            return Some(Family::Serif);
        }
        if matches!(
            n.as_str(),
            "sans-serif" | "system-ui" | "ui-sans-serif" | "arial" | "helvetica" | "verdana" | "tahoma" | "roboto" | "inter"
                | "segoe ui" | "-apple-system" | "helvetica neue" | "open sans" | "lato"
                | "ubuntu" | "noto sans" | "dejavu sans" | "cursive" | "fantasy" | "emoji"
        ) || n.contains("sans")
        {
            return Some(Family::Sans);
        }
        // Unknown family: keep scanning.
    }
    Some(Family::Default)
}

fn weight_of(c: &[Token], parent: &ComputedStyle) -> Option<f32> {
    // A plain number outside 1..=1000 is invalid (only calc() clamps).
    if let [Token::Number(n, _)] = c {
        if !(1.0..=1000.0).contains(n) {
            return None;
        }
    }
    if let Some(n) = values::number(c) {
        return Some(n.clamp(1.0, 1000.0));
    }
    let base = parent.computed_font_weight();
    Some(match values::ident(c)?.as_str() {
        "normal" => 400.0,
        "bold" => 700.0,
        "bolder" if base < 350.0 => 400.0,
        "bolder" if base < 550.0 => 700.0,
        "bolder" => base.max(900.0),
        "lighter" if base < 550.0 => base.min(100.0),
        "lighter" if base < 750.0 => 400.0,
        "lighter" => 700.0,
        _ => return None,
    })
}

fn line_height_of(c: &[Token], font_size: f32, ctx: &LengthContext) -> Option<Option<f32>> {
    if values::is_ident(c, "normal") {
        return Some(None);
    }
    // Negative plain values are invalid (only calc() clamps).
    if values::negative_literal(c) {
        return None;
    }
    if let Some(n) = values::number(c) {
        return Some(Some((n * font_size).max(0.0)));
    }
    match values::parse_length(c)?.resolve(ctx) {
        Length::Px(v) => Some(Some(v.max(0.0))),
        Length::Percent(p) => Some(Some(font_size * p / 100.0)),
        // (Percentages of the font size.)
        l @ (Length::Calc(..) | Length::Math(_)) => Some(Some(l.resolve_or_zero(font_size).max(0.0))),
        _ => None,
    }
}

/// Ordered family entries from a font shorthand. Quoted names stay named,
/// including names such as `"serif"` that would be generic when unquoted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontFamilyName {
    Named(String),
    Generic(String),
}

/// Font fields needed by text consumers outside the document cascade.
#[derive(Debug, Clone)]
pub struct ResolvedFontShorthand {
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    pub families: Vec<FontFamilyName>,
    /// `small-caps` was given.
    pub small_caps: bool,
    /// The width keyword (`font-stretch`), in percent.
    pub stretch: Option<u16>,
}

/// Resolve the existing CSS font-shorthand grammar against an explicit base.
/// The caller supplies relative-unit/root/viewport metrics in `context`;
/// this does not consult or change a document's thread-local font-unit view.
/// Family order and quoted-vs-generic identity are retained for consumers
/// such as Canvas; the document cascade's family selection is unchanged.
pub fn resolve_font_shorthand(value: &[Token], parent: &ComputedStyle, context: &LengthContext) -> Option<ResolvedFontShorthand> {
    let parsed = parse_font_shorthand(value)?;
    let size = parsed.size.as_ref()?;
    if values::parse_length(size).is_some_and(|length| match length.resolve(context) {
        Length::Px(value) | Length::Percent(value) => !value.is_finite() || value < 0.0,
        _ => true,
    }) {
        return None;
    }
    let mut computed = parent.clone();
    computed.font_size = f32::NAN;
    apply_font_size(size, &mut computed, parent, context);
    if !computed.font_size.is_finite() || computed.font_size < 0.0 {
        return None;
    }
    if let Some(line) = parsed.line_height.as_deref() {
        if matches!(line, [Token::Number(value, _)] if !value.is_finite() || *value < 0.0)
            || values::parse_length(line).is_some_and(|length| match length.resolve(context) {
                Length::Px(value) | Length::Percent(value) => !value.is_finite() || value < 0.0,
                _ => true,
            })
            || line_height_of(line, computed.font_size, context).is_none()
        {
            return None;
        }
    }
    let families = parse_font_families(&values::components(&parsed.family))?;
    // Preserve this consumer's existing selection subset. Valid document
    // family syntax must not inherit Canvas's rejection of empty names or
    // functional generics that its selector does not implement.
    if families.iter().any(|family| match family {
        FontFamilyName::Named(name) => name.is_empty(),
        FontFamilyName::Generic(name) => name.starts_with("generic("),
    }) {
        return None;
    }
    let weight = match parsed.weight.as_deref() {
        Some(weight) => weight_of(weight, parent)?.round() as u16,
        None => 400,
    };
    Some(ResolvedFontShorthand {
        size: computed.font_size,
        weight,
        italic: matches!(parsed.style, Some(FontStyle::Italic)),
        families,
        small_caps: parsed.small_caps,
        stretch: parsed.stretch,
    })
}

/// Validate the family production before any shorthand field is applied.
/// Numeric components after a zero size are not another size or weight.
fn copy_font_generics(to: &mut ComputedStyle, from: &ComputedStyle) {
    let generics = from.rare.as_ref().and_then(|r| r.more.as_ref()).and_then(|m| m.font_generics.clone());
    if generics.is_some() || to.rare.as_ref().is_some_and(|r| r.font_generics().is_some()) {
        to.rare_mut().set_more(|m| m.font_generics = generics);
    }
}

fn parse_font_families(components: &[&[Token]]) -> Option<Vec<FontFamilyName>> {
    let mut families = Vec::new();
    for family in values::split_commas(components) {
        let entry = match family.as_slice() {
            [[Token::String(name)]] => FontFamilyName::Named(name.clone()),
            [function] if matches!(function.first(), Some(Token::Function(_))) => {
                FontFamilyName::Generic(css_generic_font_family(function)?)
            }
            tokens if !tokens.is_empty() && tokens.iter().all(|token| matches!(token, [Token::Ident(_)])) => {
                let words: Vec<_> = tokens.iter().filter_map(|token| match token {
                    [Token::Ident(word)] => Some(word.as_str()),
                    _ => None,
                }).collect();
                if words.iter().any(|word| matches!(word.to_ascii_lowercase().as_str(), "inherit" | "initial" | "unset" | "revert" | "revert-layer" | "default")) {
                    return None;
                }
                let name = words.join(" ");
                let generic = |name: &str| matches!(name,
                    "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy" | "system-ui" |
                    "ui-serif" | "ui-sans-serif" | "ui-monospace" | "ui-rounded" | "emoji" | "math" | "fangsong");
                // (`serif extra` is refused; `Segoe UI Emoji` is a name.)
                if words.len() > 1 && generic(&words[0].to_ascii_lowercase()) {
                    return None;
                }
                if generic(&name.to_ascii_lowercase()) { FontFamilyName::Generic(name) }
                else { FontFamilyName::Named(name) }
            }
            _ => return None,
        };
        families.push(entry);
    }
    if families.is_empty() { return None; }
    Some(families)
}

/// CSS Fonts 4 functional generic syntax. Selection remains with the
/// existing document family resolver; this only validates the production.
fn css_generic_font_family(component: &[Token]) -> Option<String> {
    let Token::Function(function) = component.first()? else { return None; };
    if !function.eq_ignore_ascii_case("generic") || !matches!(component.last(), Some(Token::CloseParen)) {
        return None;
    }
    let arguments = values::components(&component[1..component.len() - 1]);
    let [argument] = arguments.as_slice() else { return None; };
    let name = values::ident(argument)?;
    matches!(name.as_str(), "fangsong" | "kai" | "khmer-mul" | "nastaliq").then(|| format!("generic({name})"))
}

struct FontShorthand {
    style: Option<FontStyle>,
    /// `oblique` was given, with its angle if one followed.
    oblique: bool,
    oblique_angle: Option<Vec<Token>>,
    small_caps: bool,
    weight: Option<Vec<Token>>,
    /// Width keyword (`font-stretch`), in percent.
    stretch: Option<u16>,
    size: Option<Vec<Token>>,
    line_height: Option<Vec<Token>>,
    family: Vec<Token>,
}

fn is_size_component(c: &[Token]) -> bool {
    if let Some(kw) = values::ident(c) {
        return matches!(
            kw.as_str(),
            "xx-small" | "x-small" | "small" | "medium" | "large" | "x-large" | "xx-large" | "xxx-large" | "smaller" | "larger" | "math"
        );
    }
    matches!(c, [Token::Dimension(..)] | [Token::Percentage(_)] | [Token::Function(_), ..])
        || matches!(c, [Token::Number(value, _)] if *value == 0.0)
}

fn parse_font_shorthand(value: &[Token]) -> Option<FontShorthand> {
    let comps = values::components(value);
    // A system font (`caption`, `menu`, ...): 13.33px in the UI family.
    if let [c] = comps.as_slice() {
        if values::ident(c).is_some_and(|k| matches!(k.as_str(), "caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar")) {
            return Some(FontShorthand {
                style: None,
                oblique: false,
                oblique_angle: None,
                small_caps: false,
                weight: None,
                stretch: None,
                size: Some(vec![Token::Dimension(40.0 / 3.0, "px".to_string())]),
                line_height: None,
                family: vec![Token::Ident("system-ui".to_string())],
            });
        }
    }
    let mut out = FontShorthand { style: None, oblique: false, oblique_angle: None, small_caps: false, weight: None, stretch: None, size: None, line_height: None, family: Vec::new() };
    let mut i = 0;
    let mut slots = 0;
    while i < comps.len() {
        let c = comps[i];
        // (A calculation of a number is a weight, not a size.)
        let math_number = matches!(c, [Token::Function(_), ..]) && values::number(c).is_some();
        if !math_number && is_size_component(c) {
            break;
        }
        // Four optional slots: style, variant, weight and width. `normal`
        // can occupy any remaining slot, but repeated non-normal fields
        // cannot be rescued by a later zero size.
        if slots == 4 { return None; }
        slots += 1;
        if let Some(kw) = values::ident(c) {
            match kw.as_str() {
                "italic" if out.style.is_none() => out.style = Some(FontStyle::Italic),
                "oblique" if out.style.is_none() => {
                    out.style = Some(FontStyle::Italic);
                    out.oblique = true;
                    // `oblique <angle [-90deg, 90deg]>?` (math clamps).
                    if let Some(a) = comps.get(i + 1) {
                        if matches!(a, [Token::Dimension(..)] | [Token::Function(_), ..]) {
                            if let Some(d) = props::angle_degrees(a) {
                                if matches!(a, [Token::Dimension(..)]) && d.abs() > 90.0 {
                                    return None;
                                }
                                out.oblique_angle = Some(a.to_vec());
                                i += 1;
                            }
                        }
                    }
                }
                "normal" => {}
                "bold" | "bolder" | "lighter" if out.weight.is_none() => out.weight = Some(c.to_vec()),
                "small-caps" if !out.small_caps => out.small_caps = true,
                // Only the CSS 3 width keywords belong to the shorthand.
                k if out.stretch.is_none() && k != "normal" && values::font_stretch_keyword(k).is_some() => {
                    out.stretch = values::font_stretch_keyword(k)
                }
                "caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar" => return None,
                _ => return None,
            }
        } else if let Some(n) = values::number(c) {
            if out.weight.is_none() && (math_number || (1.0..=1000.0).contains(&n)) {
                out.weight = Some(c.to_vec());
            } else {
                return None;
            }
        } else {
            return None;
        }
        i += 1;
    }
    let size = comps.get(i)?;
    out.size = Some(size.to_vec());
    i += 1;
    if let Some([Token::Delim('/')]) = comps.get(i) {
        let lh = comps.get(i + 1)?;
        let valid = values::is_ident(lh, "normal")
            || values::number(lh).is_some_and(|number| number.is_finite() && number >= 0.0)
            || (non_negative(lh) && values::parse_length(lh).is_some_and(|length| !matches!(length, values::LengthValue::Auto)));
        if !valid { return None; }
        out.line_height = Some(lh.to_vec());
        i += 2;
    }
    // Missing or malformed families invalidate the whole declaration before
    // pass 1 changes font-size (including a newly accepted unitless zero).
    parse_font_families(&comps[i..])?;
    // Family: remaining tokens (keep commas) — rebuild token list.
    let mut fam = Vec::new();
    for c in &comps[i..] {
        fam.extend_from_slice(c);
        fam.push(Token::Whitespace);
    }
    out.family = fam;
    Some(out)
}

/// Properties whose grammar is a single component value.
const SINGLE_VALUE: &[&str] = &[
    "position", "float", "clear", "flex-direction", "width", "height", "min-width", "min-height", "max-width", "max-height",
    "margin-top", "margin-right", "margin-bottom", "margin-left", "padding-top", "padding-right", "padding-bottom",
    "padding-left", "border-top-width", "border-right-width", "border-bottom-width", "border-left-width",
    "border-top-style", "border-right-style", "border-bottom-style", "border-left-style", "border-top-color",
    "border-right-color", "border-bottom-color", "border-left-color", "box-sizing", "top", "right", "bottom", "left",
    "color", "background-color", "opacity", "font-weight", "line-height", "letter-spacing", "word-spacing",
    "text-align", "list-style-type",
    "list-style-position", "overflow-x", "overflow-y", "visibility", "z-index", "font-size",
    "border-collapse", "table-layout", "caption-side", "empty-cells",
];

/// Two-sided logical shorthands: (start longhand, end longhand, whether
/// the value is a `start end` pair rather than one value for both).
fn logical_pair(name: &str) -> Option<(&'static str, &'static str, bool)> {
    Some(match name {
        "margin-inline" => ("margin-inline-start", "margin-inline-end", true),
        "margin-block" => ("margin-block-start", "margin-block-end", true),
        "padding-inline" => ("padding-inline-start", "padding-inline-end", true),
        "padding-block" => ("padding-block-start", "padding-block-end", true),
        "inset-inline" => ("inset-inline-start", "inset-inline-end", true),
        "inset-block" => ("inset-block-start", "inset-block-end", true),
        "border-inline-width" => ("border-inline-start-width", "border-inline-end-width", true),
        "border-block-width" => ("border-block-start-width", "border-block-end-width", true),
        "border-inline-color" => ("border-inline-start-color", "border-inline-end-color", true),
        "border-block-color" => ("border-block-start-color", "border-block-end-color", true),
        "border-inline-style" => ("border-inline-start-style", "border-inline-end-style", true),
        "border-block-style" => ("border-block-start-style", "border-block-end-style", true),
        "border-inline" => ("border-inline-start", "border-inline-end", false),
        "border-block" => ("border-block-start", "border-block-end", false),
        "scroll-margin-inline" => ("scroll-margin-inline-start", "scroll-margin-inline-end", true),
        "scroll-margin-block" => ("scroll-margin-block-start", "scroll-margin-block-end", true),
        "scroll-padding-inline" => ("scroll-padding-inline-start", "scroll-padding-inline-end", true),
        "scroll-padding-block" => ("scroll-padding-block-start", "scroll-padding-block-end", true),
        _ => return None,
    })
}

/// The physical side for a flow-relative one (`block-start`, ...).
fn physical_side(side: &str, wm: WritingMode, rtl: bool) -> &'static str {
    let vertical = wm.is_vertical();
    match side {
        "block-start" => match wm {
            WritingMode::HorizontalTb => "top",
            WritingMode::VerticalRl => "right",
            WritingMode::VerticalLr | WritingMode::SidewaysLr => "left",
        },
        "block-end" => match wm {
            WritingMode::HorizontalTb => "bottom",
            WritingMode::VerticalRl => "left",
            WritingMode::VerticalLr | WritingMode::SidewaysLr => "right",
        },
        // sideways-lr: the inline axis runs bottom to top.
        "inline-start" if wm == WritingMode::SidewaysLr => if rtl { "top" } else { "bottom" },
        "inline-end" if wm == WritingMode::SidewaysLr => if rtl { "bottom" } else { "top" },
        "inline-start" => match (vertical, rtl) {
            (false, false) => "left",
            (false, true) => "right",
            (true, false) => "top",
            (true, true) => "bottom",
        },
        _ => match (vertical, rtl) {
            (false, false) => "right",
            (false, true) => "left",
            (true, false) => "bottom",
            (true, true) => "top",
        },
    }
}

/// Map a flow-relative longhand to its physical property for the
/// element's writing mode and direction (CSS Logical Properties §4).
fn logical_to_physical(name: &str, wm: WritingMode, rtl: bool) -> Option<std::borrow::Cow<'static, str>> {
    use std::borrow::Cow;
    // Flow-relative margins and paddings (the user-agent sheet's) map
    // without allocating.
    let (prefix, rest) = match name.strip_prefix("margin-") {
        Some(r) => (true, r),
        None => match name.strip_prefix("padding-") {
            Some(r) => (false, r),
            None => (false, ""),
        },
    };
    if matches!(rest, "block-start" | "block-end" | "inline-start" | "inline-end") {
        return Some(Cow::Borrowed(match (prefix, physical_side(rest, wm, rtl)) {
            (true, "top") => "margin-top",
            (true, "right") => "margin-right",
            (true, "bottom") => "margin-bottom",
            (true, _) => "margin-left",
            (false, "top") => "padding-top",
            (false, "right") => "padding-right",
            (false, "bottom") => "padding-bottom",
            (false, _) => "padding-left",
        }));
    }
    logical_to_physical_slow(name, wm, rtl).map(Cow::Owned)
}

fn logical_to_physical_slow(name: &str, wm: WritingMode, rtl: bool) -> Option<String> {
    let vertical = wm.is_vertical();
    let size = |inline: bool| if inline != vertical { "width" } else { "height" };
    match name {
        "inline-size" => return Some(size(true).into()),
        "overflow-inline" => return Some(if vertical { "overflow-y" } else { "overflow-x" }.into()),
        "overflow-block" => return Some(if vertical { "overflow-x" } else { "overflow-y" }.into()),
        "block-size" => return Some(size(false).into()),
        "min-inline-size" => return Some(format!("min-{}", size(true))),
        "max-inline-size" => return Some(format!("max-{}", size(true))),
        "min-block-size" => return Some(format!("min-{}", size(false))),
        "contain-intrinsic-inline-size" => return Some(format!("contain-intrinsic-{}", size(true))),
        "contain-intrinsic-block-size" => return Some(format!("contain-intrinsic-{}", size(false))),
        "overscroll-behavior-inline" => return Some(if vertical { "overscroll-behavior-y" } else { "overscroll-behavior-x" }.into()),
        "overscroll-behavior-block" => return Some(if vertical { "overscroll-behavior-x" } else { "overscroll-behavior-y" }.into()),
        "max-block-size" => return Some(format!("max-{}", size(false))),
        _ => {}
    }
    if let Some(corner) = name.strip_prefix("border-").and_then(|r| r.strip_suffix("-radius")) {
        let (b, i) = corner.split_once('-')?;
        if !matches!(b, "start" | "end") || !matches!(i, "start" | "end") {
            return None;
        }
        let bs = physical_side(&format!("block-{b}"), wm, rtl);
        let is = physical_side(&format!("inline-{i}"), wm, rtl);
        return Some(if vertical { format!("border-{is}-{bs}-radius") } else { format!("border-{bs}-{is}-radius") });
    }
    for prefix in ["margin-", "padding-", "inset-", "border-", "scroll-margin-", "scroll-padding-"] {
        let Some(rest) = name.strip_prefix(prefix) else { continue };
        for side in ["block-start", "block-end", "inline-start", "inline-end"] {
            let Some(suffix) = rest.strip_prefix(side) else { continue };
            if !matches!(suffix, "" | "-width" | "-color" | "-style") || (prefix != "border-" && !suffix.is_empty()) {
                return None;
            }
            let phys = physical_side(side, wm, rtl);
            return Some(if prefix == "inset-" { phys.to_string() } else { format!("{prefix}{phys}{suffix}") });
        }
    }
    None
}

/// The inherited ones of [`SVG_PROPS`].
const SVG_INHERITED: &[&str] = &[
    "marker-start", "marker-mid", "marker-end",
    "fill", "fill-color", "fill-opacity", "fill-rule", "stroke", "stroke-color", "stroke-width", "stroke-opacity", "stroke-linecap", "stroke-linejoin",
    "stroke-miterlimit", "stroke-dasharray", "stroke-dashoffset", "text-anchor", "paint-order", "clip-rule",
    "color-interpolation-filters", "color-interpolation",
];

/// SVG presentation properties kept for the SVG renderer.
const SVG_PROPS: &[&str] = &[
    "d", "marker-start", "marker-mid", "marker-end",
    "fill", "fill-color", "fill-opacity", "fill-rule", "stroke", "stroke-color", "stroke-width", "stroke-opacity", "stroke-linecap", "stroke-linejoin",
    "stroke-miterlimit", "stroke-dasharray", "stroke-dashoffset", "text-anchor", "paint-order", "vector-effect", "stop-color",
    "stop-opacity", "clip-rule", "flood-color", "flood-opacity", "lighting-color", "color-interpolation-filters",
    "color-interpolation", "path-length",
];

/// The color layer of a paint is also its fallback when an image is present.
pub fn svg_color_for_paint(paint: &str) -> Option<&'static str> {
    match paint {
        "fill" => Some("fill-color"),
        "stroke" => Some("stroke-color"),
        _ => None,
    }
}

pub fn svg_paint_for_color(name: &str) -> Option<&'static str> {
    match name {
        "fill-color" => Some("fill"),
        "stroke-color" => Some("stroke"),
        _ => None,
    }
}

fn svg_opacity(name: &str) -> bool {
    matches!(name, "fill-opacity" | "stroke-opacity" | "flood-opacity" | "stop-opacity")
}

fn svg_valid_color(value: &[Token]) -> bool {
    matches!(values::components(value).as_slice(), [c] if crate::color_model::Spec::parse(c).is_some())
}

/// The CSS d property accepts none (an empty path) or path(<string>).
/// Extract the string here so renderers can parse directly into geometry.
pub fn svg_path_string(value: &[Token]) -> Option<&str> {
    let value = rabbithole_css::function::trim(value);
    if values::is_ident(value, "none") { return Some(""); }
    let [Token::Function(f), args @ ..] = value else { return None };
    if !f.eq_ignore_ascii_case("path") { return None; }
    let inner = args.strip_suffix(&[Token::CloseParen]).unwrap_or(args);
    let [Token::String(data)] = rabbithole_css::function::trim(inner) else { return None };
    (!data.is_empty()).then_some(data)
}

/// Unlike a raw SVG attribute, a syntax error anywhere invalidates
/// the entire CSS declaration.
pub fn svg_path_data(value: &[Token]) -> Option<&str> {
    let d = svg_path_string(value)?;
    if !d.is_empty() { rabbithole_gfx::path::visit_svg_path(d, |_| {})?; }
    Some(d)
}

/// Extract one SVG paint URL from CSS tokens. Quoted fragment names can
/// contain closing parentheses, and request modifiers belong to the URL.
pub fn svg_paint_url(value: &[Token]) -> Option<&str> {
    let value = rabbithole_css::function::trim(value);
    match value {
        [Token::Url(url)] => Some(url),
        [Token::Function(f), Token::String(url), rest @ ..] if f.eq_ignore_ascii_case("url") => {
            if !matches!(rest, [] | [Token::CloseParen]) {
                crate::specified_math::url_css(value, &|_| String::new())?;
            }
            Some(url)
        }
        _ => None,
    }
}

pub const MARKER_LONGHANDS: [&str; 3] = ["marker-start", "marker-mid", "marker-end"];

pub fn svg_marker_property(name: &str) -> bool {
    name == "marker" || MARKER_LONGHANDS.contains(&name)
}

/// A valid marker value is `none` (no reference) or one URL.
pub fn svg_marker_value(value: &[Token]) -> Option<Option<&str>> {
    if values::is_ident(rabbithole_css::function::trim(value), "none") {
        Some(None)
    } else {
        svg_paint_url(value).map(Some)
    }
}

/// Canonical CSS and relative fill/stroke order for an SVG paint-order.
/// Missing operations follow in their default order: fill, stroke, markers.
pub fn svg_paint_order(value: &[Token]) -> Option<(&'static str, bool)> {
    let mut order = [""; 3];
    let mut len = 0;
    for token in value {
        if matches!(token, Token::Whitespace) { continue; }
        let Token::Ident(word) = token else { return None };
        let name = ["normal", "fill", "stroke", "markers"].into_iter().find(|k| word.eq_ignore_ascii_case(k))?;
        if order[..len].contains(&name) { return None; }
        *order.get_mut(len)? = name;
        len += 1;
    }
    Some(match &order[..len] {
        ["normal"] => ("normal", false),
        words if words.contains(&"normal") => return None,
        ["fill", "markers", ..] => ("fill markers", false),
        ["fill", ..] => ("fill", false),
        ["stroke", "markers", ..] => ("stroke markers", true),
        ["stroke", ..] => ("stroke", true),
        ["markers", "stroke", ..] => ("markers stroke", true),
        ["markers", ..] => ("markers", false),
        _ => return None,
    })
}

/// Numeric stroke properties shared by CSSOM and SVG presentation.
pub fn svg_stroke_metric(name: &str) -> bool {
    matches!(name, "stroke-width" | "stroke-dasharray" | "stroke-dashoffset" | "stroke-miterlimit" | "path-length")
}

/// Parse stroke metrics once, preserving unitless numbers for CSSOM and
/// leaving mixed percentages unresolved until we know the SVG viewport.
fn svg_stroke_terms(
    name: &str,
    value: &[Token],
    ctx: &LengthContext,
    mut emit: impl FnMut(&[Token], Length, bool),
) -> Option<()> {
    let list = name == "stroke-dasharray";
    let parts = values::components(value);
    if (list || name == "path-length") && matches!(parts.as_slice(), [c] if values::is_ident(c, "none")) {
        return Some(());
    }
    // CSS path-length accepts a non-negative length, unlike the pathLength
    // attribute, which takes a number. Neither percentages nor nonzero
    // unitless values are CSS lengths here.
    if name == "path-length" {
        let [c] = parts.as_slice() else { return None };
        if values::negative_literal(c) || c.iter().any(|t| matches!(t, Token::Percentage(_))) { return None; }
        // Unitless zero is a length only as a literal, never a calculation.
        if matches!(c.first(), Some(Token::Function(_))) && values::number(c).is_some() { return None; }
        let Length::Px(px) = resolve_len_no_auto(c, ctx)? else { return None };
        emit(c, Length::Px((px / ctx.zoom).max(0.0)), false);
        return Some(());
    }
    if !list && parts.len() != 1 { return None; }
    let signed = name == "stroke-dashoffset";
    let bound = |v: f32| if signed { v } else { v.max(0.0) };
    let mut after_value = false;
    for c in parts {
        if matches!(c, [Token::Comma]) {
            if !after_value { return None; }
            after_value = false;
            continue;
        }
        // Negative literals invalidate the entire declaration. Calculations clamp.
        if !signed && values::negative_literal(c) { return None; }
        after_value = true;
        if let Some(n) = values::number(c) {
            emit(c, Length::Px(bound(n)), true);
        } else if name == "stroke-miterlimit" {
            return None;
        } else {
            let length = match resolve_len_no_auto(c, ctx)? {
                Length::Px(px) => Length::Px(bound(px / ctx.zoom)),
                Length::Percent(p) => Length::Percent(bound(p)),
                Length::Calc(px, p) => Length::Calc(px / ctx.zoom, p),
                l @ Length::Math(_) if !is_calc_size(l) => l,
                _ => return None,
            };
            emit(c, length, false);
        }
    }
    after_value.then_some(())
}

/// Resolve SVG stroke metrics for painting and hit testing. An empty
/// array represents the 'none' dash pattern.
pub fn svg_stroke_lengths(name: &str, value: &[Token], ctx: &LengthContext) -> Option<Vec<Length>> {
    let mut out = Vec::new();
    svg_stroke_terms(name, value, ctx, |_, length, _| out.push(length))?;
    Some(out)
}

fn svg_stroke_value(name: &str, value: &[Token], ctx: &LengthContext) -> Option<Vec<Token>> {
    let mut out = Vec::with_capacity(value.len());
    svg_stroke_terms(name, value, ctx, |c, length, unitless| {
        if !out.is_empty() { out.push(Token::Comma); }
        match length {
            Length::Px(px) if unitless => out.push(Token::computed_number(f64::from(px))),
            Length::Px(px) => out.push(Token::Dimension(px, "px".into())),
            Length::Percent(p) => out.push(Token::Percentage(p)),
            // Resolve font-relative units in their original element, while
            // keeping percentages relative to the eventual SVG viewport.
            Length::Calc(px, p) => out.extend([
                Token::Function("calc".into()), Token::Percentage(p), Token::Whitespace,
                Token::Delim(if px < 0.0 { '-' } else { '+' }), Token::Whitespace,
                Token::Dimension(px.abs(), "px".into()), Token::CloseParen,
            ]),
            _ => out.extend_from_slice(c),
        }
    })?;
    Some(if out.is_empty() { value.to_vec() } else { out })
}

fn apply_property(name: &str, value: &[Token], style: &mut ComputedStyle, parent: &ComputedStyle, ctx: &ApplyCtx) {
    let resolved_filter;
    let value = if matches!(name, "filter" | "-webkit-filter" | "backdrop-filter" | "-webkit-backdrop-filter") {
        resolved_filter = props::effects::resolve_filter_urls(value, ctx);
        resolved_filter.as_deref().unwrap_or(value)
    } else {
        value
    };
    if name == "marker" {
        for longhand in MARKER_LONGHANDS {
            apply_property(longhand, value, style, parent, ctx);
        }
        return;
    }
    if SVG_PROPS.contains(&name) || name == "clip-path" || name == "filter" {
        if svg_paint_for_color(name).is_some() && wide_keyword(value).is_none() && !svg_valid_color(value) {
            return;
        }
        if name == "paint-order" {
            // SVG walks the ancestor chain at paint time. HTML text needs
            // the relative order in the computed style of the run itself.
            let first = match wide_keyword(value) {
                Some(Wide::Initial) => false,
                Some(_) => parent.stroke_first(),
                None => match svg_paint_order(value) {
                    Some((_, first)) => first,
                    None => return,
                },
            };
            if first != style.stroke_first() {
                style.rare_mut().set_more(|m| m.stroke_first = first);
            }
        }
        // A later shorthand also resets the color component.
        if let Some(color) = svg_color_for_paint(name) {
            style.svg_props.retain(|(n, _)| n != color);
        }
        // `inherit` takes the parent's declared value (with none, the
        // property inherits through the ancestors' declarations anyway).
        // For markers the inherited value may also be a presentation
        // attribute. Keep the keyword so the renderer and CSSOM follow
        // the actual ancestor chain, overriding the child's own attribute.
        if ((values::is_ident(value, "inherit") || values::is_ident(value, "unset"))
            && SVG_INHERITED.contains(&name) && !svg_marker_property(name))
            // `inherit` on a property that does not inherit takes the
            // parent's declaration too (`path-length` and `d` below).
            || (values::is_ident(value, "inherit") && matches!(name, "flood-color" | "flood-opacity" | "lighting-color" | "stop-color" | "stop-opacity" | "vector-effect"))
        {
            match parent.svg_props.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()) {
                Some(v) => match style.svg_props.iter_mut().find(|(n, _)| n == name) {
                    Some(slot) => slot.1 = v,
                    None => style.svg_props.push((name.to_string(), v)),
                },
                None => style.svg_props.retain(|(n, _)| n != name),
            }
            if name != "clip-path" && name != "filter" {
                return;
            }
        }
        if name == "d" && wide_keyword(value).is_none() && svg_path_data(value).is_none() {
            return;
        }
        let v = if matches!(name, "path-length" | "d") && values::is_ident(value, "inherit") {
            parent.svg_props.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone())
                .unwrap_or_else(|| vec![Token::Ident("none".into())])
        } else if svg_opacity(name) && wide_keyword(value).is_none() {
            let Some(alpha) = values::computed_opacity(value) else { return };
            vec![Token::computed_number(alpha.into())]
        } else if svg_marker_property(name) && wide_keyword(value).is_none() {
            let Some(url) = svg_marker_value(value) else { return };
            let mut tokens = value.to_vec();
            // Fragment-only references stay local, including when a page
            // has a base URL. Resolve other URLs against their stylesheet.
            if let Some(raw) = url.filter(|s| !s.is_empty() && !s.starts_with('#')) {
                for token in &mut tokens {
                    if let Token::Url(u) | Token::String(u) = token {
                        *u = ctx.url(raw);
                        break;
                    }
                }
            }
            tokens
        } else if svg_stroke_metric(name) && wide_keyword(value).is_none() {
            let Some(v) = svg_stroke_value(name, value, ctx) else { return };
            v
        } else {
            value.to_vec()
        };
        match style.svg_props.iter_mut().find(|(n, _)| n == name) {
            Some(slot) => slot.1 = v,
            None => style.svg_props.push((name.to_string(), v)),
        }
        // `clip-path` and `filter` also apply to CSS boxes.
        if name != "clip-path" && name != "filter" {
            return;
        }
    }
    // In horizontal-tb (and, for the inline axis, left-to-right) the
    // flow-relative margin / padding shorthands are the physical pairs:
    // applied directly (the user-agent sheet's paragraphs and lists).
    let direct = !style.writing_mode.is_vertical()
        && match name {
            "margin-block" | "padding-block" => true,
            "margin-inline" | "padding-inline" => style.direction != Direction::Rtl,
            _ => false,
        }
        && wide_keyword(value).is_none();
    if let Some((start, end, pair)) = logical_pair(name).filter(|_| !direct) {
        let comps = values::components(value);
        if pair && wide_keyword(value).is_none() && comps.len() == 2 {
            apply_property(start, comps[0], style, parent, ctx);
            apply_property(end, comps[1], style, parent, ctx);
        } else if !pair || comps.len() == 1 || wide_keyword(value).is_some() {
            apply_property(start, value, style, parent, ctx);
            apply_property(end, value, style, parent, ctx);
        }
        return;
    }
    // Flow-relative longhands map to physical ones.
    let mapped = logical_to_physical(name, style.writing_mode, style.direction == Direction::Rtl);
    let name = mapped.as_deref().unwrap_or(name);

    if let Some(w) = wide_keyword(value) {
        // (Initial lengths, `medium` borders for one, are zoomed too.)
        let mut initial = if style.effective_zoom == 1.0 { ComputedStyle::initial() } else { ComputedStyle::initial().zoomed(style.effective_zoom) };
        // The initial color is CanvasText, in the scheme of the element.
        if matches!(name, "color" | "all") && crate::values::scheme_dark() {
            initial.color = Color::rgb(255, 255, 255);
        }
        let use_parent = match w {
            Wide::Inherit => true,
            Wide::Initial => false,
            Wide::Unset => is_inherited(name) || is_inherited_rare(name),
        };
        let from = if use_parent { parent } else { &initial };
        if name == "all" {
            let mut fresh = if use_parent { ComputedStyle::inherit_from(parent) } else { initial.clone() };
            let own_zoom = (style.zoom, style.effective_zoom);
            if w == Wide::Inherit {
                fresh = parent.clone();
            }
            // keep font-size from pass 1 semantics simple: take from `from`
            fresh.font_size = from.font_size;
            (fresh.zoom, fresh.effective_zoom) = own_zoom;
            // `all` is every property but these two (CSS Cascade 4 §3.2).
            (fresh.direction, fresh.unicode_bidi) = (style.direction, style.unicode_bidi);
            fresh.display = fresh.computed_display();
            fresh.computed_display = None;
            fresh.display_before_blockification = fresh.display;
            fresh.transform_specified = true;
            *style = fresh;
        } else {
            // (The size was settled in pass 1, in cascade order.)
            let size = (name == "font").then(|| (style.font_size, style.font_size_keyword));
            copy_property(name, from, style);
            if name == "content" && ctx.pseudo && use_parent {
                style.content = from.generated_content().0.clone();
            }
            if let Some((px, keyword)) = size {
                style.font_size = px;
                style.font_size_keyword = keyword;
            }
            for &side in border_color_sides(name) {
                track_current_color(style, parent, BORDER_COLORS[side], value);
            }
        }
        return;
    }

    let comps = values::components(value);
    if comps.is_empty() {
        return;
    }
    // Values containing bad tokens or stray blocks never match a property
    // grammar; single-value properties with extra components are invalid
    // as a whole (CSS Syntax 3 / CSS 2.1 §4.2: drop the declaration).
    if value.iter().any(|t| matches!(t, Token::BadString | Token::BadUrl | Token::OpenBrace | Token::CloseBrace)) {
        return;
    }
    if SINGLE_VALUE.contains(&name) && comps.len() != 1 {
        return;
    }
    let c0 = comps[0];

    match name {
        "display" => {
            if let Some(d) = display_spec(&comps) {
                style.display = d.display;
                style.computed_display = None;
                style.display_before_blockification = d.display;
                style.display_spelling = d.text;
                style.spelling_for = if d.text.is_some() { d.display } else { Display::Inline };
                style.webkit_box = comps.len() == 1 && values::ident(comps[0]).is_some_and(|k| k == "-webkit-box" || k == "-webkit-inline-box");
                style.grid_lanes = d.lanes;
                style.run_in = d.run_in;
            }
        }
        "anchor-scope" => {
            if let Some(scope) = props::anchor::AnchorScope::parse(&comps) { style.anchor_scope = scope; }
        }
        "anchor-name" => {
            if let Some(names) = props::anchor::names(&comps) { style.anchor_names = (!names.is_empty()).then(|| names.into()); }
        }
        "position-anchor" if comps.len() == 1 => {
            // Keywords are stored as themselves (never dashed idents); `normal` is the initial None.
            if values::is_ident(c0,"normal") { style.position_anchor = None; }
            else if let Some(kw) = ["none","auto","match-parent"].into_iter().find(|k| values::is_ident(c0,k)) { style.position_anchor = Some(kw.into()); }
            else if let Some(name) = props::anchor::dashed_ident(c0) { style.position_anchor = Some(name.into()); }
        }
        "position-visibility" => {
            if let Some(v) = props::anchor::PositionVisibility::parse(&comps) { style.position_visibility = v; }
        }
        "position-try" => {
            if let Some((order,list)) = props::anchor::TryOrder::shorthand(&comps) {
                style.position_try_order = order;
                style.position_try_fallbacks = (!list.is_empty()).then(|| list.into());
            }
        }
        "position-try-order" => {
            if let [part] = comps.as_slice() {
                if let Some(order) = props::anchor::TryOrder::parse(part) { style.position_try_order = order; }
            }
        }
        "position-try-fallbacks" => {
            if let Some(list) = props::anchor::TryOption::parse_list(&comps) {
                style.position_try_fallbacks = (!list.is_empty()).then(|| list.into());
            }
        }
        "position-area" => {
            if let Some(area) = props::anchor::PositionArea::parse(&comps) { style.position_area = area; }
        }
        // The UA controls overlay through membership in the top layer.
        "overlay" => {}
        "position" => {
            if let Some(kw) = values::ident(c0) {
                style.position = match kw.as_str() {
                    "static" => Position::Static,
                    "relative" => Position::Relative,
                    "absolute" => Position::Absolute,
                    "fixed" => Position::Fixed,
                    "sticky" | "-webkit-sticky" => Position::Sticky,
                    _ => return,
                };
            }
        }
        "float" => {
            if let Some(kw) = values::ident(c0) {
                style.float = match kw.as_str() {
                    "none" => Float::None,
                    "left" | "inline-start" => Float::Left,
                    "right" | "inline-end" => Float::Right,
                    _ => return,
                };
                style.float_logical = kw.starts_with("inline-");
            }
        }
        "clear" => {
            if let Some(kw) = values::ident(c0) {
                style.clear = match kw.as_str() {
                    "none" => Clear::None,
                    "left" | "inline-start" => Clear::Left,
                    "right" | "inline-end" => Clear::Right,
                    "both" => Clear::Both,
                    _ => return,
                };
                style.clear_logical = kw.starts_with("inline-");
            }
        }
        "flex-direction" => {
            if let Some(kw) = values::ident(c0) {
                style.flex_direction = match kw.as_str() {
                    "row" => FlexDirection::Row,
                    "row-reverse" => FlexDirection::RowReverse,
                    "column" => FlexDirection::Column,
                    "column-reverse" => FlexDirection::ColumnReverse,
                    _ => return,
                };
            }
        }
        "flex-flow" => {
            // Shorthand: omitted longhands reset to their initial values.
            style.flex_direction = FlexDirection::Row;
            style.flex_wrap = FlexWrap::NoWrap;
            style.flex_wrap_balance = false;
            for c in &comps {
                match values::ident(c).as_deref() {
                    Some("balance") => {
                        style.flex_wrap_balance = true;
                        if style.flex_wrap == FlexWrap::NoWrap {
                            style.flex_wrap = FlexWrap::Wrap;
                        }
                    }
                    Some("nowrap" | "wrap" | "wrap-reverse") => {
                        let balance = style.flex_wrap_balance;
                        apply_property("flex-wrap", c, style, parent, ctx);
                        if balance && style.flex_wrap == FlexWrap::Wrap {
                            style.flex_wrap_balance = true;
                        }
                    }
                    _ => apply_property("flex-direction", c, style, parent, ctx),
                }
            }
        }
        "width" | "height" | "min-width" | "min-height" => {
            if comps.len() != 1 {
                return;
            }
            let l = if let Some(kw) = values::ident(c0) {
                let Some(l) = sizing_keyword(&kw, false) else { return };
                l
            } else if props::fn_name(c0).as_deref() == Some("fit-content") {
                fit_content_fn(c0, ctx, name.ends_with("width")).unwrap_or(Length::FitContent)
            } else {
                let Some(l) = nonnegative_box_length(c0, ctx, true) else { return };
                l
            };
            match name {
                "width" => style.width = l,
                "height" => style.height = l,
                // `auto` minimum sizes are the automatic minimum of flex
                // and grid items (0 elsewhere).
                "min-width" => style.min_width = l,
                _ => style.min_height = l,
            }
        }
        "max-width" | "max-height" => {
            if comps.len() != 1 {
                return;
            }
            let l = if let Some(kw) = values::ident(c0) {
                let Some(l) = sizing_keyword(&kw, true) else { return };
                l
            } else if props::fn_name(c0).as_deref() == Some("fit-content") {
                fit_content_fn(c0, ctx, name == "max-width").unwrap_or(Length::FitContent)
            } else {
                let Some(l) = nonnegative_box_length(c0, ctx, true) else { return };
                l
            };
            if name == "max-width" {
                style.max_width = l;
            } else {
                style.max_height = l;
            }
        }
        "margin" => {
            if let Some(e) = parse_edges(&comps, |c| props::anchor_length::length(c, false, ctx)) {
                style.margin = e;
            }
        }
        "margin-top" | "margin-right" | "margin-bottom" | "margin-left" => {
            if comps.len() == 1 {
                if let Some(l) = props::anchor_length::length(c0, false, ctx) {
                    match name {
                        "margin-top" => style.margin.top = l,
                        "margin-right" => style.margin.right = l,
                        "margin-bottom" => style.margin.bottom = l,
                        _ => style.margin.left = l,
                    }
                }
            }
        }
        "margin-inline" | "margin-block" => {
            if let Some(v) = two_values(&comps, |c| props::anchor_length::length(c, false, ctx)) {
                if name == "margin-inline" {
                    style.margin.left = v.0;
                    style.margin.right = v.1;
                } else {
                    style.margin.top = v.0;
                    style.margin.bottom = v.1;
                }
            }
        }
        "padding" => {
            if let Some(e) = parse_edges(&comps, |c| nonnegative_box_length(c, ctx, false)) {
                style.padding = e;
            }
        }
        "padding-top" | "padding-right" | "padding-bottom" | "padding-left" => {
            if comps.len() == 1 {
                if let Some(l) = nonnegative_box_length(c0, ctx, false) {
                    match name {
                        "padding-top" => style.padding.top = l,
                        "padding-right" => style.padding.right = l,
                        "padding-bottom" => style.padding.bottom = l,
                        _ => style.padding.left = l,
                    }
                }
            }
        }
        "padding-inline" | "padding-block" => {
            if let Some(v) = two_values(&comps, |c| nonnegative_box_length(c, ctx, false)) {
                if name == "padding-inline" {
                    style.padding.left = v.0;
                    style.padding.right = v.1;
                } else {
                    style.padding.top = v.0;
                    style.padding.bottom = v.1;
                }
            }
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let mut width = None;
            let mut bstyle = None;
            let mut color = None;
            if comps.len() > 3 {
                return;
            }
            // Each of width / style / color at most once, in any order.
            for c in &comps {
                if let Some(s) = border_style(c).filter(|_| bstyle.is_none()) {
                    bstyle = Some(s);
                } else if let Some(w) = border_width(c, ctx).filter(|_| width.is_none()) {
                    width = Some(w);
                } else if let Some(col) = values::parse_color_component(c).filter(|_| color.is_none()) {
                    color = Some((*c, col));
                } else {
                    return;
                }
            }
            let w = width.unwrap_or(3.0);
            let s = bstyle.unwrap_or(BorderStyle::None);
            let (value, color) = color.unwrap_or((&[], ColorValue::CurrentColor));
            for &side in border_color_sides(name) {
                set_side(&mut style.computed_border_width, side, w);
                set_side(&mut style.border_style, side, s);
                set_border_color(style, parent, side, value, color);
            }
        }
        "border-width" => {
            if let Some(e) = parse_edges(&comps, |c| border_width(c, ctx)) {
                style.computed_border_width = e;
            }
        }
        "border-style" => {
            if let Some(e) = parse_edges(&comps, border_style) {
                style.border_style = e;
                // A none style zeroes the used width.
            }
        }
        "border-color" => {
            if let Some(edges) = parse_edges(&comps, |c| values::parse_color_component(c).map(|color| (c, color))) {
                for (side, (value, color)) in edges.as_array().into_iter().enumerate() {
                    set_border_color(style, parent, side, value, color);
                }
            }
        }
        "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width" => {
            if let Some(w) = border_width(c0, ctx) {
                set_side(&mut style.computed_border_width, side_index(name), w);
            }
        }
        "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style" => {
            if let Some(s) = border_style(c0) {
                set_side(&mut style.border_style, side_index(name), s);
            }
        }
        "border-top-color" | "border-right-color" | "border-bottom-color" | "border-left-color" => {
            if let Some(color) = values::parse_color_component(c0) {
                set_border_color(style, parent, side_index(name), c0, color);
            }
        }
        "box-sizing" => {
            if let Some(kw) = values::ident(c0) {
                style.box_sizing = match kw.as_str() {
                    "border-box" => BoxSizing::BorderBox,
                    "content-box" => BoxSizing::ContentBox,
                    _ => return,
                };
            }
        }
        "top" | "right" | "bottom" | "left" => {
            if comps.len() == 1 {
                if let Some(l) = props::anchor_length::length(c0, true, ctx) {
                    match name {
                        "top" => style.inset.top = l,
                        "right" => style.inset.right = l,
                        "bottom" => style.inset.bottom = l,
                        _ => style.inset.left = l,
                    }
                }
            }
        }
        "inset" => {
            if let Some(e) = parse_edges(&comps, |c| props::anchor_length::length(c, true, ctx)) {
                style.inset = e;
            }
        }
        "color" => {
            if comps.len() == 1 {
                match values::parse_color_component(c0) {
                    Some(ColorValue::Color(c)) => {
                        style.color = c;
                        style.color_components = crate::ComputedColor::parse(c0);
                    }
                    Some(ColorValue::CurrentColor) => {
                        style.color = parent.color;
                        style.color_components = parent.color_components.clone();
                    }
                    None => {}
                }
            }
        }
        "background-color" => {
            if comps.len() == 1 {
                if let Some(c) = color_of(c0, style) {
                    style.background_color = c;
                    style.background_color_components = style.resolve_color_components(c0);
                }
            }
        }
        "opacity" => {
            if comps.len() == 1 {
                if let Some(n) = values::computed_opacity(c0) {
                    style.opacity = n;
                }
            }
        }
        "font-weight" => {
            if let Some(w) = weight_of(c0, parent) {
                style.set_font_weight(w);
            }
        }
        "font-stretch" | "font-width" => {
            if let Some(w) = values::font_stretch_value(c0) {
                style.font_stretch = w;
            }
        }
        "font-style" => {
            // (The common keywords here; oblique styles on the rare path.)
            if let ([_], Some(kw)) = (comps.as_slice(), values::ident(c0)) {
                if style.rare.as_ref().is_none_or(|r| r.font_oblique().is_none()) {
                    match kw.as_str() {
                        "normal" => return style.font_style = FontStyle::Normal,
                        "italic" => return style.font_style = FontStyle::Italic,
                        _ => {}
                    }
                }
            }
            apply_font_style_rare(&comps, style);
        }
        "font" => {
            if let Some(f) = parse_font_shorthand(value) {
                // Size was applied in pass 1; reset the rest to initial first.
                style.font_style = f.style.unwrap_or(FontStyle::Normal);
                if style.rare.is_some() {
                    clear_font_oblique(style);
                }
                if f.oblique {
                    let keyword = [Token::Ident("oblique".to_string())];
                    let mut parts: Vec<&[Token]> = vec![&keyword];
                    parts.extend(f.oblique_angle.as_deref());
                    apply_font_style_rare(&parts, style);
                }
                style.font_stretch = f.stretch.map_or(100.0, values::keyword_stretch_exact);
                style.set_font_weight(f.weight.as_deref().and_then(|w| weight_of(w, parent)).unwrap_or(400.0));
                style.line_height = match &f.line_height {
                    Some(lh) => line_height_of(lh, style.font_size, ctx).unwrap_or(None),
                    None => None,
                };
                style.line_height_number = f.line_height.as_deref().and_then(values::number).filter(|n| *n >= 0.0);
                let fam_comps = values::components(&f.family);
                if !fam_comps.is_empty() {
                    if let Some(fam) = family_of(&fam_comps) {
                        style.font_family = fam;
                    }
                    style.font_monospace_only = props::text::monospace_only(&fam_comps);
                    props::text::set_family_list(style, &fam_comps);
                }
                style.font_variant_small_caps = f.small_caps;
                // The shorthand resets the other font longhands it cannot
                // express to their initial values.
                style.font_features = None;
                style.font_size_adjust = None;
                style.font_variation_settings.clear();
                props::keyword_props::reset("font-optical-sizing", style);
                props::keyword_props::reset("font-variant-emoji", style);
            }
        }
        "line-height" => {
            if let Some(lh) = line_height_of(c0, style.font_size, ctx) {
                style.line_height = lh;
                style.line_height_number = values::number(c0).filter(|n| *n >= 0.0);
            }
        }
        "letter-spacing" | "word-spacing" => {
            // (px, percent of the font size)
            let v = if values::is_ident(c0, "normal") {
                Some((0.0, 0.0))
            } else {
                match resolve_len_no_auto(c0, ctx) {
                    Some(Length::Px(v)) => Some((v, 0.0)),
                    Some(Length::Percent(p)) => Some((0.0, p)),
                    Some(Length::Calc(px, p)) => Some((px, p)),
                    _ => None,
                }
            };
            if let Some((px, pct)) = v {
                let i = if name == "letter-spacing" { 0 } else { 1 };
                set_spacing_pct(style, i, (pct != 0.0).then_some((px, pct)));
                let v = px + pct / 100.0 * style.font_size;
                if i == 0 {
                    style.letter_spacing = v;
                } else {
                    style.word_spacing = v;
                }
            }
        }
        "text-align" => {
            if let Some(kw) = values::ident(c0) {
                // `text-align` is a shorthand of `text-align-all` and
                // `text-align-last` (CSS Text 3 §7.1).
                style.text_align = match kw.as_str() {
                    "start" => TextAlign::Start,
                    "end" => TextAlign::End,
                    "left" | "-webkit-left" | "-moz-left" => TextAlign::Left,
                    "right" | "-webkit-right" | "-moz-right" => TextAlign::Right,
                    "center" | "-webkit-center" | "-moz-center" => TextAlign::Center,
                    "justify" | "justify-all" => TextAlign::Justify,
                    "match-parent" => match_parent(parent.text_align, parent.direction),
                    // `th`: centred, unless the parent set something else
                    // than `start` (HTML §15.3.8, `-internal-center`).
                    "-internal-center" => if parent.text_align == TextAlign::Start { TextAlign::Center } else { parent.text_align },
                    _ => return,
                };
                style.text_align_last = match kw.as_str() {
                    "justify-all" => Some(TextAlign::Justify),
                    "match-parent" => parent.text_align_last.map(|a| match_parent(a, parent.direction)),
                    _ => None,
                };
                style.text_align_webkit_center = matches!(kw.as_str(), "-webkit-center" | "-moz-center");
            }
        }
        "text-align-last" => {
            if let Some(kw) = values::ident(c0) {
                style.text_align_last = match kw.as_str() {
                    "auto" => None,
                    "start" => Some(TextAlign::Start),
                    "end" => Some(TextAlign::End),
                    "left" => Some(TextAlign::Left),
                    "right" => Some(TextAlign::Right),
                    "center" => Some(TextAlign::Center),
                    "justify" => Some(TextAlign::Justify),
                    "match-parent" => Some(match_parent(parent.text_align_last.unwrap_or(match parent.text_align {
                        TextAlign::Justify => TextAlign::Start,
                        a => a,
                    }), parent.direction)),
                    _ => return,
                };
            }
        }
        "text-transform" => {
            if let Some((case, extra)) = crate::text_transform::parse(&comps) {
                style.text_transform = case;
                style.text_transform_extra = extra;
            }
        }
        "text-indent" => {
            // <length-percentage> && hanging? && each-line?
            let mut len = None;
            let mut flags = 0u8;
            for c in &comps {
                match values::ident(c).as_deref() {
                    Some("each-line") if flags & 1 == 0 => flags |= 1,
                    Some("hanging") if flags & 2 == 0 => flags |= 2,
                    Some(_) => return,
                    None if len.is_none() => match resolve_len_no_auto(c, ctx) {
                        Some(l) => len = Some(l),
                        None => return,
                    },
                    None => return,
                }
            }
            if let Some(l) = len {
                style.text_indent = l;
                style.text_indent_flags = flags;
            }
        }
        "white-space" => {
            if comps.len() > 1 {
                // `<'white-space-collapse'> || <'text-wrap-mode'>`
                let Some((collapse, nowrap)) = white_space_pair(&comps) else { return };
                style.set_white_space_parts(Some(collapse.unwrap_or(0)), Some(nowrap.unwrap_or(false)));
            } else if let Some(kw) = values::ident(c0) {
                let ws = match kw.as_str() {
                    "normal" => WhiteSpace::Normal,
                    "nowrap" => WhiteSpace::Nowrap,
                    "pre" => WhiteSpace::Pre,
                    "pre-wrap" => WhiteSpace::PreWrap,
                    "break-spaces" => WhiteSpace::BreakSpaces,
                    "pre-line" => WhiteSpace::PreLine,
                    _ => {
                        // `<'white-space-collapse'> || <'text-wrap-mode'>`
                        let Some((collapse, nowrap)) = white_space_pair(&comps) else { return };
                        style.set_white_space_parts(Some(collapse.unwrap_or(0)), Some(nowrap.unwrap_or(false)));
                        return;
                    }
                };
                let (collapse, nowrap) = ws.parts();
                style.set_white_space_parts(Some(collapse), Some(nowrap));
            }
        }
        "text-wrap" | "text-wrap-mode" => {
            // text-wrap: <'text-wrap-mode'> || <'text-wrap-style'>
            let (mut mode, mut wrap_style) = (None, None);
            let longhand = name == "text-wrap-mode";
            for c in &comps {
                let Some(kw) = values::ident(c) else { return };
                match kw.as_str() {
                    "wrap" if mode.is_none() => mode = Some(false),
                    "nowrap" if mode.is_none() => mode = Some(true),
                    "auto" if !longhand && wrap_style.is_none() => wrap_style = Some(0),
                    "balance" if !longhand && wrap_style.is_none() => wrap_style = Some(1),
                    "stable" if !longhand && wrap_style.is_none() => wrap_style = Some(2),
                    "pretty" if !longhand && wrap_style.is_none() => wrap_style = Some(3),
                    _ => return,
                }
            }
            if longhand && comps.len() != 1 {
                return;
            }
            if !longhand {
                // The shorthand resets the longhands it does not name.
                style.text_wrap_style = wrap_style.unwrap_or(0);
                style.set_white_space_parts(None, Some(mode.unwrap_or(false)));
            } else if let Some(nowrap) = mode {
                style.set_white_space_parts(None, Some(nowrap));
            }
        }
        "vertical-align" => apply_vertical_align(&comps, style, ctx),
        "list-style" => {
            if let Some(list) = props::content::parse_list_style(&comps, style.color, ctx) {
                style.set_list_style_type(list.marker.0, list.marker.1);
                style.list_style_position = list.position;
                style.list_style_image = list.image.map(|(_, image)| std::rc::Rc::new(image));
            }
        }
        "list-style-image" if comps.len() == 1 => {
            match props::background::parse_image(c0, style.color, ctx) {
                Some(BackgroundImage::None) => style.list_style_image = None,
                Some(i) => style.list_style_image = Some(std::rc::Rc::new(i)),
                None => {}
            }
        }
        "list-style-type" if comps.len() == 1 => {
            if let Some((t, name)) = props::content::marker_type(c0) {
                style.set_list_style_type(t, name);
            }
        }
        "list-style-position" => {
            if let Some(kw) = values::ident(c0) {
                style.list_style_position = match kw.as_str() {
                    "inside" => ListStylePosition::Inside,
                    "outside" => ListStylePosition::Outside,
                    _ => return,
                };
            }
        }
        "overflow" => {
            let vals: Vec<Overflow> = comps.iter().filter_map(|c| overflow_of(c)).collect();
            if vals.len() != comps.len() {
                return;
            }
            match vals.len() {
                1 => {
                    style.overflow_x = vals[0];
                    style.overflow_y = vals[0];
                }
                2 => {
                    style.overflow_x = vals[0];
                    style.overflow_y = vals[1];
                }
                _ => {}
            }
        }
        "overflow-x" => {
            if let Some(o) = overflow_of(c0) {
                style.overflow_x = o;
            }
        }
        "overflow-y" => {
            if let Some(o) = overflow_of(c0) {
                style.overflow_y = o;
            }
        }
        "visibility" => {
            if let Some(kw) = values::ident(c0) {
                style.visibility = match kw.as_str() {
                    "visible" => Visibility::Visible,
                    "hidden" | "collapse" => Visibility::Hidden,
                    _ => return,
                };
                style.visibility_collapse = kw == "collapse";
            }
        }
        "z-index" => {
            if values::is_ident(c0, "auto") {
                style.z_index = None;
            } else if let Some(n) = values::integer(c0) {
                style.z_index = Some(n as i32);
            }
        }
        "cursor" => {
            let Some(name) = comps.last().and_then(|c| values::ident(c)) else { return };
            let name = name.strip_prefix("-webkit-").or_else(|| name.strip_prefix("-moz-")).unwrap_or(&name);
            let Some(&keyword) = CURSOR_KEYWORDS.iter().find(|k| k.eq_ignore_ascii_case(name)) else { return };
            let mut images = Vec::new();
            if comps.len() > 1 {
                let groups = values::split_commas(&comps);
                let Some((last, candidates)) = groups.split_last() else { return };
                if last.len() != 1 { return; }
                for group in candidates {
                    let (part, hotspot) = match group.as_slice() {
                        [part] => (*part, None),
                        [part, x, y] => {
                            let (Some(x), Some(y)) = (values::number(x), values::number(y)) else { return };
                            (*part, Some((x, y)))
                        }
                        _ => return,
                    };
                    let Some(image) = props::background::parse_image(part, style.color, ctx) else { return };
                    if !matches!(image, BackgroundImage::Url(_) | BackgroundImage::Set(_)) { return; }
                    images.push(CursorImage { image, hotspot });
                }
            }
            style.cursor = keyword;
            style.set_cursor_images((!images.is_empty()).then(|| images.into()));
        }
        _ => {
            if !props::apply(name, &comps, value, style, parent, ctx) {
                UNKNOWN_PROPERTY.with(|u| u.set(true));
            }
        }
    }
}

rabbithole_tls::thread_local! {
    /// Set when `apply_property` meets a property name no handler knows
    /// (read by the `@supports` validator).
    static UNKNOWN_PROPERTY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Declarations that move every field they set away from its initial
/// value: a valid value of one of these properties changes either the
/// initial style or this one.
const SUPPORTS_PROBE: &[(&str, &str)] = &[
    ("offset-path", "border-box"), ("offset-distance", "2px"), ("offset-position", "2px 3px"), ("offset-anchor", "2px 3px"), ("offset-rotate", "2deg"),
    ("shape-outside", "border-box"), ("shape-margin", "2px"),
    ("display", "table-cell"), ("position", "relative"), ("float", "left"), ("clear", "both"), ("visibility", "hidden"),
    ("margin", "7px 8px 9px 10px"), ("padding", "7px 8px 9px 10px"), ("top", "7px"), ("right", "7px"), ("bottom", "7px"), ("left", "7px"),
    ("width", "7px"), ("height", "7px"), ("min-width", "7px"), ("min-height", "7px"), ("max-width", "7px"), ("max-height", "7px"),
    ("color", "rgb(1, 2, 3)"), ("background-color", "rgb(1, 2, 3)"), ("opacity", "0.5"), ("z-index", "7"),
    ("overflow-x", "scroll"), ("overflow-y", "scroll"), ("box-sizing", "border-box"), ("text-align", "right"),
    ("white-space", "pre"), ("text-transform", "uppercase"), ("font-style", "italic"), ("font-weight", "300"),
    ("flex-direction", "column"), ("flex-wrap", "wrap"), ("border-top-width", "7px"), ("border-top-style", "dotted"),
    ("border-top-color", "rgb(1, 2, 3)"), ("border-radius", "2px"),
    ("columns", "7px 3 / 7px"), ("column-wrap", "wrap"), ("column-fill", "auto"), ("column-span", "all"), ("column-rule", "7px dotted rgb(1, 2, 3)"),
    ("break-before", "column"), ("break-after", "column"), ("break-inside", "avoid-column"), ("orphans", "7"), ("widows", "7"),
    ("column-gap", "7px"), ("row-gap", "7px"), ("box-decoration-break", "clone"),
    // (So that their zero, initial or clamped values are told apart.)
    ("text-indent", "7px"), ("word-spacing", "7px"), ("outline-offset", "7px"), ("scroll-margin", "7px"),
    ("shape-image-threshold", "0.5"),
];

/// Properties every value of which `SUPPORTS_PROBE` detects.
const SUPPORTS_CHECKED: &[&str] = &[
    "offset-path", "offset-distance", "offset-rotate", "offset-anchor", "offset-position",
    "shape-outside", "shape-margin",
    "display", "position", "float", "clear", "visibility", "margin", "margin-top", "margin-right", "margin-bottom", "margin-left", "padding",
    "padding-top", "padding-right", "padding-bottom", "padding-left", "top", "right", "bottom", "left", "width", "height", "min-width",
    "min-height", "max-width", "max-height", "color", "background-color", "opacity", "z-index", "box-sizing", "text-align", "white-space",
    "text-transform", "font-style", "font-weight", "flex-direction", "flex-wrap", "border-top-width", "border-top-style", "border-top-color",
    "columns", "column-count", "column-width", "column-height", "column-wrap", "column-fill", "column-span", "column-rule", "column-rule-width", "column-rule-style",
    "column-rule-color", "break-before", "break-after", "break-inside", "orphans", "widows", "column-gap", "row-gap", "box-decoration-break",
    "background", "background-image", "background-position", "background-position-x", "background-position-y", "background-size",
    "background-repeat", "background-attachment", "background-origin", "background-clip",
];

fn probe_apply(base: &ComputedStyle, name: &str, value: &[Token]) -> ComputedStyle {
    let decl = Declaration { name: name.to_string(), value: value.to_vec(), important: false };
    let initial = ComputedStyle::initial();
    apply_over(base, &initial, std::slice::from_ref(&decl), 16.0, (800.0, 600.0))
}

/// Whether a standard property is recognized by the cascade, independent
/// of its value or of the styles currently applied to an element.
pub fn recognizes_property(name: &str) -> bool {
    if name.starts_with("--") || !rabbithole_css::supports::property_enabled(name) { return false; }
    if name == "all" { return true; }
    rabbithole_tls::thread_local! {
        static KNOWN: std::cell::RefCell<std::collections::HashSet<String>> = Default::default();
    }
    KNOWN.with(|known| {
        if known.borrow().contains(name) { return true; }
        let initial = ComputedStyle::initial();
        let old = UNKNOWN_PROPERTY.with(|flag| flag.replace(false));
        let _ = probe_apply(&initial, name, &[Token::Ident("normal".into())]);
        let recognized = !UNKNOWN_PROPERTY.with(|flag| flag.replace(old));
        if recognized { known.borrow_mut().insert(name.to_owned()); }
        recognized
    })
}

/// `font-style: normal | italic | oblique <angle [-90deg,90deg]>?` (the
/// forms that involve oblique angles).
#[cold]
#[inline(never)]
fn apply_font_style_rare(comps: &[&[Token]], style: &mut ComputedStyle) {
    let oblique = match comps {
        [c] => match values::ident(c).as_deref() {
            Some("normal") => None,
            Some("italic") => Some(None),
            Some("oblique") => Some(Some(None)),
            _ => return,
        },
        [c, a] if values::is_ident(c, "oblique") => match props::angle_degrees(a) {
            // (Literal angles out of range are invalid; math clamps.
            // Degrees are kept without a round trip through radians.)
            Some(d) if matches!(a, [Token::Dimension(..)]) && d.abs() > 90.0 => return,
            Some(d) => Some(Some(Some(d.clamp(-90.0, 90.0)))),
            None => return,
        },
        _ => return,
    };
    let oblique = match oblique {
        // (`oblique 0deg` is `normal`.)
        Some(Some(Some(a))) if a == 0.0 => None,
        o => o,
    };
    style.font_style = if oblique.is_some() { FontStyle::Italic } else { FontStyle::Normal };
    let angle = oblique.flatten();
    if angle.is_some() || style.rare.as_ref().is_some_and(|r| r.font_oblique().is_some()) {
        style.rare_mut().set_more(|m| m.font_oblique = angle);
    }
}

/// Reset an oblique angle (the `font` shorthand).
#[cold]
#[inline(never)]
fn clear_font_oblique(style: &mut ComputedStyle) {
    if style.rare.as_ref().is_some_and(|r| r.font_oblique().is_some()) {
        style.rare_mut().set_more(|m| m.font_oblique = None);
    }
}

/// The keyword values of the sizing properties: `auto` for `width`,
/// `height`, `min-width` and `min-height`, `none` for `max-width` and
/// `max-height` (`max`), and the intrinsic and `stretch` keywords of both.
fn sizing_keyword(kw: &str, max: bool) -> Option<Length> {
    Some(match kw {
        "auto" if !max => Length::Auto,
        "none" if max => Length::Auto,
        "max-content" | "-webkit-max-content" | "-moz-max-content" => Length::MaxContent,
        "min-content" | "-webkit-min-content" | "-moz-min-content" => Length::MinContent,
        "fit-content" | "-webkit-fit-content" | "-moz-fit-content" => Length::FitContent,
        "-webkit-fill-available" | "-moz-available" | "fill-available" | "stretch" => stretch_length(),
        _ => return None,
    })
}

/// Whether `value` is valid for the physical sizing property `name`
/// (`width`, `height`, `min-*`, `max-*`): `Some(false)` when the
/// declaration would be dropped, `None` for other properties or values
/// that use functions (checked by the math serializer instead).
pub fn sizing_value_valid(name: &str, value: &[Token]) -> Option<bool> {
    let max = match name {
        "width" | "height" | "min-width" | "min-height" => false,
        "max-width" | "max-height" => true,
        // Insets (CSS Position 3): `auto | <length-percentage>`; the
        // math and anchor functions are left to their own parsers.
        "top" | "right" | "bottom" | "left" => {
            if value.iter().any(|t| matches!(t, Token::Function(_))) { return None; }
            let comps = values::components(value);
            let [c] = comps.as_slice() else { return Some(false) };
            return Some(values::is_ident(c, "auto") || values::parse_length(c).is_some());
        }
        _ => return None,
    };
    if value.iter().any(|t| matches!(t, Token::Function(_))) {
        return None;
    }
    let comps = values::components(value);
    let [c0] = comps.as_slice() else { return Some(false) };
    if let Some(kw) = values::ident(c0) {
        return Some(sizing_keyword(&kw, max).is_some());
    }
    let ctx = LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 0.5, ex: 0.5, ic: 1.0, lh: 19.2 };
    Some(nonnegative_box_length(c0, &ctx, true).is_some())
}

/// Reuse the property parsers when validating specified integers. Doing
/// this before serialization avoids turning e.g. 1.0 into a valid integer
/// declaration and avoids constructing a probe style on each CSSOM write.
pub fn integer_validator(name: &str) -> Option<fn(&[&[Token]]) -> bool> {
    Some(match name {
        "z-index" => |v| matches!(v, [c] if values::is_ident(c, "auto") || values::integer(c).is_some()),
        "order" | "-webkit-order" | "-ms-flex-order" => |v| matches!(v, [c] if values::integer(c).is_some()),
        "initial-letter" => |v| props::keyword_props::specified("initial-letter", v).is_some(),
        "column-count" | "-webkit-column-count" | "-moz-column-count" => |v| matches!(v, [c] if props::multicol::column_count(c).is_some()),
        "orphans" | "widows" => |v| matches!(v, [c] if props::multicol::positive_integer(c).is_some()),
        "flex-line-count" => |v| matches!(v, [c] if values::integer_at_least(c, 1.0).is_some()),
        "-webkit-line-clamp" => |v| matches!(v, [c] if values::is_ident(c, "none") || values::integer_at_least(c, 1.0).is_some()),
        "counter-reset" => |v| !v.is_empty() && props::content::parse_resets(v).is_some(),
        "counter-increment" | "counter-set" => |v| !v.is_empty() && props::content::parse_counters(v, 0).is_some(),
        _ => return None,
    })
}

/// Validate and serialize numeric random functions in a declaration.
pub use custom_functions::random_values::specified as specified_random;

/// [`supports_declaration`] for a value that substitution made: the same few values come again
/// for every element a rule with `var()` matches, and validating one applies it to a whole style.
/// (The answer depends on the name and the value alone, except for `random()`, which is asked anew.)
fn substituted_value_valid(name: &str, value: &[Token]) -> Option<bool> {
    const MAX: usize = 2048;
    type Kept = HashMap<u64, Vec<(Box<str>, Box<[Token]>, Option<bool>)>, std::hash::BuildHasherDefault<FxHasher>>;
    rabbithole_tls::thread_local! {
        static KEPT: std::cell::RefCell<(usize, Kept)> = Default::default();
    }
    if value.len() > 64 || value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("random"))) {
        return supports_declaration(name, value);
    }
    let mut h = FxHasher::default();
    std::hash::Hash::hash(name, &mut h);
    for t in value {
        hash_token(t, &mut h);
    }
    let key = std::hash::Hasher::finish(&h);
    let known = KEPT.with(|k| k.borrow().1.get(&key).and_then(|l| l.iter().find(|(n, v, _)| **n == *name && **v == *value).map(|e| e.2)));
    if let Some(answer) = known {
        #[cfg(debug_assertions)]
        assert_eq!(answer, supports_declaration(name, value), "{name}: {value:?}");
        return answer;
    }
    let answer = supports_declaration(name, value);
    KEPT.with(|k| {
        let mut k = k.borrow_mut();
        if k.0 >= MAX {
            *k = Default::default();
        }
        k.0 += 1;
        k.1.entry(key).or_default().push((name.into(), value.into(), answer));
    });
    answer
}

#[cfg(test)]
mod substituted_value_tests {
    use super::*;

    /// What is kept answers for its own name and value only (every token kind that differs).
    #[test]
    fn kept_answers_are_those_of_the_validation() {
        let values = ["red", "RED", "4px", "4em", "4", "4%", "-4px", "none", "auto", "'red'", "#fff", "#ff", "url(a)", "calc(1px + 2px)", "calc(1px * 2px)", "rgb(1 2 3)", "rgb(1 2)", "a b", "a,b", "", "inherit", "random(1px, 2px)"];
        for _ in 0..3 {
            for name in ["color", "width", "Width", "margin", "font-family", "--x", "nonsense", "z-index"] {
                for v in values {
                    let tokens = rabbithole_css::Tokenizer::tokenize(v);
                    let value = rabbithole_css::function::trim(&tokens);
                    assert_eq!(substituted_value_valid(name, value), supports_declaration(name, value), "{name}: {v}");
                }
            }
        }
    }
}

fn hash_token(t: &Token, h: &mut FxHasher) {
    use std::hash::Hash;
    std::mem::discriminant(t).hash(h);
    match t {
        Token::Ident(s) | Token::Function(s) | Token::AtKeyword(s) | Token::Hash(s) | Token::HashUnrestricted(s) | Token::String(s) | Token::Url(s) => s.hash(h),
        Token::Number(n, _) => n.to_bits().hash(h),
        Token::Percentage(n) => n.to_bits().hash(h),
        Token::Dimension(n, unit) => {
            n.to_bits().hash(h);
            unit.hash(h);
        }
        Token::Delim(c) => c.hash(h),
        _ => {}
    }
}

/// The `@supports` validator: `Some(false)` for an unknown property or a
/// value a checked property rejects; `None` when it cannot tell.
pub fn supports_declaration(name: &str, value: &[Token]) -> Option<bool> {
    if props::trigger::is_property(name) {
        return Some(props::trigger::specified(name, value, &|_| String::new()).is_some());
    }
    let name = rabbithole_css::legacy_alias(name).unwrap_or(name);
    if has_call(value) {
        let random = value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("random")));
        return Some(recognizes_property(name) && rabbithole_css::function::valid_calls(value)
            && (!random || specified_random(name, value).is_some()));
    }
    if name.starts_with("--") {
        return Some(true);
    }
    if wide_keyword(value).is_some() {
        return Some(recognizes_property(name));
    }
    if name == "border-image" || props::background::BORDER_IMAGE.contains(&name) {
        return Some(crate::specified_math::pending_substitution(value)
            || props::background::border_image_fields(name, &values::components(value)).is_some());
    }
    if name == "aspect-ratio" {
        return Some(crate::specified_math::pending_substitution(value)
            || props::misc::parse_ratio(&values::components(value)).is_some());
    }
    if let Some(group) = props::corners::shorthand(name) {
        return Some(crate::specified_math::pending_substitution(value)
            || props::corners::parse(group, &values::components(value), &values::calc_context()).is_some());
    }
    if matches!(name, "quotes" | "list-style" | "list-style-position" | "list-style-image" | "list-style-type") {
        return Some(crate::specified_math::pending_substitution(value)
            || props::content::valid_marker_property(name, &values::components(value)));
    }
    if name == "content" {
        return Some(props::content::pending(value).unwrap_or_else(|| props::content::specified(&values::components(value)).is_some()));
    }
    if value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var") || f.eq_ignore_ascii_case("env") || f.eq_ignore_ascii_case("attr"))) {
        return Some(recognizes_property(name));
    }
    // (Unimplemented properties with a grammar there stay unsupported.)
    if let Some(valid) = props::grammar::valid(name, value) {
        return Some(valid && recognizes_property(name));
    }
    if matches!(name, "-webkit-text-stroke" | "-webkit-text-stroke-width" | "-webkit-text-stroke-color") {
        return Some(props::text::text_stroke_parts(name, &values::components(value), &values::calc_context()).is_some());
    }
    if svg_opacity(name) {
        return Some(crate::specified_math::pending_substitution(value) || values::computed_opacity(value).is_some());
    }
    if svg_paint_for_color(name).is_some() {
        return Some(crate::specified_math::pending_substitution(value) || svg_valid_color(value));
    }
    if name == "d" {
        return Some(crate::specified_math::pending_substitution(value) || svg_path_data(value).is_some());
    }
    if svg_marker_property(name) {
        return Some(crate::specified_math::pending_substitution(value) || svg_marker_value(value).is_some());
    }
    if name == "paint-order" {
        return Some(crate::specified_math::pending_substitution(value) || svg_paint_order(value).is_some());
    }
    if SvgGeometry::property(name) {
        return Some(crate::specified_math::pending_substitution(value) ||
            props::effects::svg_geometry_length(name, &values::components(value), &values::calc_context()).is_some());
    }
    if svg_stroke_metric(name) {
        return Some(crate::specified_math::pending_substitution(value) ||
            svg_stroke_value(name, value, &values::calc_context()).is_some());
    }
    if let Some(valid) = integer_validator(name) {
        return Some(crate::specified_math::pending_substitution(value) || valid(&values::components(value)));
    }
    if matches!(name, "columns" | "-webkit-columns") {
        let ctx = LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 0.5, ex: 0.5, ic: 1.0, lh: 19.2 };
        let length = |c: &[Token]| {
            if values::is_ident(c, "auto") {
                return Some(None);
            }
            // (No percentages, and no unitless lengths but zero.)
            if matches!(c, [Token::Percentage(_)]) || matches!(c, [Token::Number(n, _)] if *n != 0.0) {
                return None;
            }
            props::px(c, &ctx).filter(|v| *v >= 0.0 || matches!(c.first(), Some(Token::Function(_)))).map(Some)
        };
        return Some(crate::specified_math::pending_substitution(value)
            || props::multicol::parse_columns(&values::components(value), &length).is_some());
    }
    if name == "object-position" {
        return Some(crate::specified_math::pending_substitution(value) ||
            props::clip_path::object_position(&values::components(value), &values::calc_context(), WritingMode::HorizontalTb, Direction::Ltr).is_some());
    }
    if let Some(valid) = keyword_only_valid(name, value) {
        return Some(valid);
    }
    // The probe below cannot see an invalid value of these.
    if name == "font" {
        return Some(crate::specified_math::pending_substitution(value) || parse_font_shorthand(value).is_some());
    }
    if matches!(name, "font-stretch" | "font-width") {
        return Some(crate::specified_math::pending_substitution(value)
            || matches!(values::components(value).as_slice(), [c] if values::font_stretch_value(c).is_some()));
    }
    if matches!(name, "flex" | "flex-grow" | "flex-shrink" | "flex-basis") {
        return Some(crate::specified_math::pending_substitution(value)
            || props::flex::valid_flex(name, &values::components(value)));
    }
    if matches!(name, "box-shadow" | "text-shadow") {
        return Some(props::effects::shadow_valid(name, &values::components(value)));
    }
    if name == "line-height" && !matches!(values::components(value).as_slice(), [[Token::Function(_), ..]]) {
        // `normal | <number [0,∞]> | <length-percentage [0,∞]>` (math functions,
        // typed arithmetic included, are left to the generic path).
        let ctx = LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 0.5, ex: 0.5, ic: 1.0, lh: 19.2 };
        return Some(matches!(values::components(value).as_slice(), [c] if line_height_of(c, 16.0, &ctx).is_some()));
    }
    if name == "vertical-align" {
        return Some(props::keyword_props::vertical_align_parts(&values::components(value)).is_some());
    }
    if let Some(valid) = props::text::clamp_valid(name, value) {
        return Some(valid);
    }
    if props::keyword_props::handles(name) {
        let ctx = LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 0.5, ex: 0.5, ic: 1.0, lh: 19.2 };
        return props::keyword_props::valid(name, &values::components(value), &|c| props::px(c, &ctx));
    }
    if matches!(name, "overscroll-behavior" | "overscroll-behavior-x" | "overscroll-behavior-y" | "overscroll-behavior-inline" | "overscroll-behavior-block" | "overflow-anchor" | "scroll-behavior") {
        let comps = values::components(value);
        let words: &[&str] = if name == "scroll-behavior" { &["auto", "smooth"] } else if name == "overflow-anchor" { &["auto", "none"] } else { &["auto", "contain", "none", "chain"] };
        let max = if name == "overscroll-behavior" { 2 } else { 1 };
        return Some(!comps.is_empty() && comps.len() <= max && comps.iter().all(|c| values::ident(c).is_some_and(|k| words.contains(&k.as_str()))));
    }
    if name == "all" {
        // Only the CSS-wide keywords (and `var()`, above) are values of `all`.
        return Some(false);
    }
    if name == "border-shape" {
        let ctx = LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 0.5, ex: 0.5, ic: 1.0, lh: 19.2 };
        return Some(props::clip_path::parse_border_shape(&values::components(value), &ctx).is_some());
    }
    if matches!(name, "clip-path" | "-webkit-clip-path") && wide_keyword(value).is_none() {
        // (Kept as tokens for the SVG renderer too: validate here.)
        let ctx = LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 0.5, ex: 0.5, ic: 1.0, lh: 19.2 };
        return Some(props::clip_path::parse_clip_path(&values::components(value), &ctx).is_some());
    }
    if let Some(valid) = props::anim_valid::valid(name, &values::components(value)) {
        return Some(valid);
    }
    if props::gaps::property(name).is_some() {
        return Some(props::gaps::valid(name, &values::components(value)));
    }
    if props::timeline::property(name) {
        let ctx = LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 0.5, ex: 0.5, ic: 1.0, lh: 19.2 };
        return Some(props::timeline::valid(name, &values::components(value), &ctx));
    }
    if let Some(value) = props::keyword_props::view_transition_value(name, &values::components(value)) {
        return Some(value.is_some());
    }
    if matches!(name, "touch-action" | "-ms-touch-action") {
        return Some(props::keyword_props::touch_action(&values::components(value)).is_some());
    }
    if name == "contain" {
        return Some(props::effects::contain_specified(value).is_some());
    }
    if name == "content-visibility" {
        return Some(matches!(values::components(value).as_slice(), [c] if values::ident(c).is_some_and(|k| matches!(k.as_str(), "visible" | "auto" | "hidden"))));
    }
    if matches!(name, "container" | "container-name" | "container-type") {
        return Some(props::misc::container_specified(name, value).is_some());
    }
    if name == "display" {
        return Some(display_specified(value).is_some());
    }
    if name == "overlay" {
        return Some(matches!(values::components(value).as_slice(), [part] if values::is_ident(part, "auto") || values::is_ident(part, "none")));
    }
    if matches!(name, "contain-intrinsic-size" | "contain-intrinsic-width" | "contain-intrinsic-height" | "contain-intrinsic-inline-size" | "contain-intrinsic-block-size") {
        // [ auto? [ none | <length [0,∞]> ] ]{1,2} (one for the longhands).
        let ctx = LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 0.5, ex: 0.5, ic: 1.0, lh: 19.2 };
        let comps = values::components(value);
        let (mut i, mut n) = (0, 0);
        while i < comps.len() {
            if values::is_ident(comps[i], "auto") { i += 1; }
            let Some(c) = comps.get(i) else { return Some(false) };
            let ok = values::is_ident(c, "none") || (!matches!(c, [Token::Percentage(_)]) && props::px(c, &ctx).is_some_and(|v| v >= 0.0));
            if !ok { return Some(false); }
            i += 1;
            n += 1;
        }
        let max = if name == "contain-intrinsic-size" { 2 } else { 1 };
        return Some(n >= 1 && n <= max);
    }
    if let Some(result) = props::anchor_length::specified(name,value,&|_| String::new()) {
        return Some(result.is_some());
    }
    if matches!(name, "color" | "background-color" | "border-top-color" | "border-right-color" | "border-bottom-color" |
        "border-left-color" | "outline-color" | "text-decoration-color" | "caret-color" | "accent-color" | "column-rule-color") {
        if let [c @ [Token::Function(f), ..]] = values::components(value).as_slice() {
            if !f.eq_ignore_ascii_case("color-layers") {
                return Some(crate::color_model::Spec::parse(c).is_some());
            }
        }
    }
    if name == "anchor-scope" { return Some(props::anchor::AnchorScope::parse(&values::components(value)).is_some()); }
    if name == "anchor-name" { return Some(props::anchor::names(&values::components(value)).is_some()); }
    if name == "position-anchor" { return Some(matches!(values::components(value).as_slice(), [c] if ["normal","none","auto","match-parent"].iter().any(|k| values::is_ident(c,k)) || props::anchor::dashed_ident(c).is_some())); }
    if name == "position-visibility" { return Some(props::anchor::PositionVisibility::parse(&values::components(value)).is_some()); }
    if name == "position-try" { return Some(props::anchor::TryOrder::shorthand(&values::components(value)).is_some()); }
    if name == "position-try-order" { return Some(matches!(values::components(value).as_slice(), [v] if props::anchor::TryOrder::parse(v).is_some())); }
    if name == "position-try-fallbacks" { return Some(props::anchor::TryOption::parse_list(&values::components(value)).is_some()); }
    if name == "position-area" { return Some(props::anchor::PositionArea::parse(&values::components(value)).is_some()); }
    if matches!(name, "grid-template-columns" | "grid-template-rows") {
        if let Some(valid) = crate::props::grid::valid_subgrid(value) { return Some(valid); }
    }
    if matches!(name, "transform-style" | "mix-blend-mode") {
        let parts = values::components(value);
        return Some(matches!(parts.as_slice(), [c] if values::ident(c).is_some_and(|k| {
            if name == "transform-style" { matches!(k.as_str(), "flat" | "preserve-3d") }
            else { rabbithole_gfx::blend_mode_index(&k).is_some() }
        })));
    }
    if matches!(name, "reading-flow" | "reading-order") {
        return Some(props::flex::reading_flow_value(name, &values::components(value)).is_some());
    }
    if crate::props::flex::alignment_property(name) {
        return Some(crate::props::flex::specified_alignment(name, &values::components(value)).is_some());
    }
    if name == "background-image" && !crate::specified_math::pending_substitution(value) {
        // (Image functions the probe cannot resolve without an element.)
        let parts = values::components(value);
        if values::split_commas(&parts).iter().all(|l| matches!(l.as_slice(), [c] if props::background::is_image(c) || props::background::deferred_image_function(c))) {
            return Some(true);
        }
    }
    let initial = ComputedStyle::initial();
    UNKNOWN_PROPERTY.with(|u| u.set(false));
    let a = probe_apply(&initial, name, value);
    if UNKNOWN_PROPERTY.with(|u| u.replace(false)) {
        return Some(false);
    }
    if a != initial {
        return Some(true);
    }
    rabbithole_tls::thread_local! {
        static PROBE: ComputedStyle = {
            let decls: Vec<Declaration> = SUPPORTS_PROBE
                .iter()
                .map(|(n, v)| Declaration { name: n.to_string(), value: rabbithole_css::Tokenizer::tokenize(v), important: false })
                .collect();
            apply_over(&ComputedStyle::initial(), &ComputedStyle::initial(), &decls, 16.0, (800.0, 600.0))
        };
    }
    let changed = PROBE.with(|b| probe_apply(b, name, value) != *b);
    if changed {
        return Some(true);
    }
    if SUPPORTS_CHECKED.contains(&name) || props::effects::radius_property(name) {
        return Some(false);
    }
    None
}

/// Properties whose whole grammar is one keyword (or, for
/// `text-combine-upright` and `border-spacing`, a small closed grammar):
/// `Some(valid)` for them, `None` for any other property.
fn keyword_only_valid(name: &str, value: &[Token]) -> Option<bool> {
    let keywords: &[&str] = match name {
        "border-collapse" => &["collapse", "separate"],
        "caption-side" => &["top", "bottom"],
        "empty-cells" => &["show", "hide"],
        "table-layout" => &["auto", "fixed"],
        "direction" => &["ltr", "rtl"],
        "unicode-bidi" => &["normal", "embed", "isolate", "bidi-override", "isolate-override", "plaintext"],
        "writing-mode" => &["horizontal-tb", "vertical-rl", "vertical-lr", "sideways-rl", "sideways-lr"],
        // The legacy prefixed alias still accepts `horizontal-bt`.
        "-webkit-writing-mode" => &["horizontal-tb", "horizontal-bt", "vertical-rl", "vertical-lr", "sideways-rl", "sideways-lr"],
        "text-orientation" | "-webkit-text-orientation" => &["mixed", "upright", "sideways", "sideways-right"],
        "text-combine-upright" | "-webkit-text-combine" => {
            let comps = values::components(value);
            return Some(match comps.as_slice() {
                [c] => values::ident(c).is_some_and(|k| matches!(k.as_str(), "none" | "all" | "digits" | "horizontal")),
                [a, b] => values::is_ident(a, "digits") && props::text::combine_digits(b).is_some(),
                _ => false,
            });
        }
        "border-spacing" => {
            let comps = values::components(value);
            let spacing = |c: &[Token]| match c {
                [Token::Dimension(v, _)] => *v >= 0.0 && values::parse_length(c).is_some(),
                [Token::Number(n, _)] => *n == 0.0,
                [Token::Function(_), ..] => values::parse_length(c).is_some(),
                _ => false,
            };
            return Some(matches!(comps.len(), 1 | 2) && comps.iter().all(|c| spacing(c)));
        }
        _ => return None,
    };
    let comps = values::components(value);
    Some(matches!(comps.as_slice(), [c] if values::ident(c).is_some_and(|k| keywords.iter().any(|w| k.eq_ignore_ascii_case(w)))))
}

/// Record (or clear) the percentage part of letter (0) / word (1) spacing.
fn set_spacing_pct(style: &mut ComputedStyle, i: usize, v: Option<(f32, f32)>) {
    let mut p = style.spacing_pct.unwrap_or([(0.0, 0.0); 2]);
    p[i] = v.unwrap_or((0.0, 0.0));
    style.spacing_pct = if p.iter().all(|e| e.1 == 0.0) { None } else { Some(p) };
}

/// `match-parent`: the parent's alignment, `start` / `end` resolved
/// against the parent's direction.
fn match_parent(a: TextAlign, dir: Direction) -> TextAlign {
    let rtl = dir == Direction::Rtl;
    match a {
        TextAlign::Start => if rtl { TextAlign::Right } else { TextAlign::Left },
        TextAlign::End => if rtl { TextAlign::Left } else { TextAlign::Right },
        a => a,
    }
}

fn two_values<T: Copy>(comps: &[&[Token]], f: impl Fn(&[Token]) -> Option<T>) -> Option<(T, T)> {
    match comps.len() {
        1 => {
            let v = f(comps[0])?;
            Some((v, v))
        }
        2 => Some((f(comps[0])?, f(comps[1])?)),
        _ => None,
    }
}

/// Consumers without a request channel can still use a reference within
/// this document. Never drop modifiers from a network request.
pub(crate) fn url_of(c: &[Token]) -> Option<String> {
    let (url, modifiers) = rabbithole_css::urls::parse_url(c)?;
    if !modifiers.is_empty() && !url.is_empty() && !url.starts_with('#') {
        return Some("about:invalid".into());
    }
    Some(url.to_string())
}

fn overflow_of(c: &[Token]) -> Option<Overflow> {
    Some(match values::ident(c)?.as_str() {
        "visible" => Overflow::Visible,
        "hidden" => Overflow::Hidden,
        "scroll" => Overflow::Scroll,
        "auto" | "overlay" => Overflow::Auto,
        "clip" => Overflow::Clip,
        _ => return None,
    })
}

pub(crate) fn list_style_type(kw: &str) -> Option<ListStyleType> {
    Some(match kw {
        "none" => ListStyleType::None,
        "disc" => ListStyleType::Disc,
        "circle" => ListStyleType::Circle,
        "square" => ListStyleType::Square,
        "decimal" => ListStyleType::Decimal,
        "decimal-leading-zero" => ListStyleType::DecimalLeadingZero,
        "lower-alpha" | "lower-latin" => ListStyleType::LowerAlpha,
        "upper-alpha" | "upper-latin" => ListStyleType::UpperAlpha,
        "lower-roman" => ListStyleType::LowerRoman,
        "upper-roman" => ListStyleType::UpperRoman,
        "lower-greek" => ListStyleType::LowerGreek,
        "armenian" | "upper-armenian" => ListStyleType::Armenian,
        "lower-armenian" => ListStyleType::LowerArmenian,
        "georgian" => ListStyleType::Georgian,
        _ => return None,
    })
}

fn side_index(name: &str) -> usize {
    if name.starts_with("border-top") {
        0
    } else if name.starts_with("border-right") {
        1
    } else if name.starts_with("border-bottom") {
        2
    } else {
        3
    }
}

fn set_side<T: Copy>(e: &mut Edges<T>, side: usize, v: T) {
    match side {
        0 => e.top = v,
        1 => e.right = v,
        2 => e.bottom = v,
        _ => e.left = v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style_tree;
    use rabbithole_css::parse_stylesheet;

    fn env() -> MediaEnv {
        MediaEnv { width: 1000.0, height: 800.0, screen: true, scripting: true }
    }

    fn styled(html: &str, css: &str) -> (Document, StyledTree) {
        let doc = rabbithole_html::parse(html);
        let sheets = vec![parse_stylesheet(css)];
        let tree = style_tree(&doc, &sheets, &env());
        (doc, tree)
    }

    fn style_of<'a>(doc: &Document, tree: &'a StyledTree, tag: &str) -> &'a ComputedStyle {
        let n = doc.find_element(tag).expect("element");
        tree.get(n).expect("styled")
    }

    #[test]
    fn inherited_gradients_resolve_currentcolor_per_element() {
        let (doc, t) = styled("<div><p></p></div>", "div { color: red; background: linear-gradient(currentcolor, blue) } p { color: lime; background: inherit }");
        let (div, p) = (style_of(&doc, &t, "div"), style_of(&doc, &t, "p"));
        assert!(!div.background_layers.is_empty());
        assert_ne!(format!("{:?}", div.background_layers), format!("{:?}", p.background_layers));
    }

    #[test]
    fn inherited_shadows_resolve_currentcolor_per_element() {
        let (doc, t) = styled("<div><p></p></div>", "div { color: red; text-shadow: 0 0 1px currentcolor } p { color: lime; text-shadow: inherit }");
        let p = style_of(&doc, &t, "p");
        assert_eq!(p.text_shadow[0].color, Color::rgb(0, 255, 0));
    }

    #[test]
    fn tree_counting_functions() {
        let (doc, t) = styled("<div><p></p><span></span><p></p></div>", "span { width: calc(10px * sibling-index()); height: calc(1px * sibling-count()) }");
        let span = style_of(&doc, &t, "span");
        assert_eq!(span.width.resolve(0.0), Some(20.0));
        assert_eq!(span.height.resolve(0.0), Some(3.0));
    }

    #[test]
    fn inheritance() {
        let (doc, t) = styled("<div><span>x</span></div>", "div { color: red; margin: 10px }");
        let span = style_of(&doc, &t, "span");
        assert_eq!(span.color, Color::rgb(255, 0, 0));
        assert_eq!(span.margin.top, Length::Px(0.0));
        let div = style_of(&doc, &t, "div");
        assert_eq!(div.margin.top, Length::Px(10.0));
    }

    #[test]
    fn specificity_order_important_and_style_attr() {
        let (doc, t) = styled(
            "<p id=a class=b style='height: 5px'>x</p>",
            "p { color: red; width: 1px; height: 1px } .b { color: green } p { color: blue } #a { width: 2px } p { width: 3px !important }",
        );
        let p = style_of(&doc, &t, "p");
        assert_eq!(p.color, Color::rgb(0, 128, 0));
        assert_eq!(p.width, Length::Px(3.0));
        assert_eq!(p.height, Length::Px(5.0));
    }

    #[test]
    fn em_rem_percent() {
        let (doc, t) = styled(
            "<body><p><span>x</span></p></body>",
            "html { font-size: 20px } body { font-size: 16px } p { font-size: 2em; width: 2em; height: 50%; margin-left: 1rem } span { font-size: 150% }",
        );
        let p = style_of(&doc, &t, "p");
        assert_eq!(p.font_size, 32.0);
        assert_eq!(p.width, Length::Px(64.0));
        assert_eq!(p.height, Length::Percent(50.0));
        assert_eq!(p.margin.left, Length::Px(20.0));
        let span = style_of(&doc, &t, "span");
        assert_eq!(span.font_size, 48.0);
    }

    #[test]
    fn offset_shorthand_sets_every_longhand() {
        let (doc, t) = styled("<p>x</p><div>y</div>", "p { offset: left bottom path('M 0 0 H 10') 25% reverse 30deg / right top } div { offset-distance: 9px; offset: none }");
        let m = style_of(&doc, &t, "p").motion();
        assert!(m.path.is_some());
        assert_eq!(m.distance, Length::Percent(25.0));
        assert!(m.rotate.follows_path);
        assert_eq!(m.rotate.degrees, 210.0);
        assert!(matches!(m.position, crate::props::motion::OffsetPosition::Coordinates(..)));
        assert!(matches!(m.anchor, crate::props::motion::OffsetPosition::Coordinates(..)));
        // The shorthand resets what it omits.
        let d = style_of(&doc, &t, "div").motion();
        assert!(d.path.is_none());
        assert_eq!(d.distance, Length::Px(0.0));
    }

    #[test]
    fn scale_takes_math_and_webkit_perspective_is_unitless() {
        let (doc, t) = styled("<p>x</p><div>y</div>", "p { scale: calc(200%) 3; -webkit-perspective: 500 } div { perspective: 500; -webkit-transform: perspective(300) }");
        let p = style_of(&doc, &t, "p");
        assert_eq!(p.transform3d.as_ref().and_then(|t| t.scale.clone()), Some(TransformOp::Scale3d(2.0, 3.0, 1.0)));
        assert_eq!(p.perspective(), Some(500.0));
        let d = style_of(&doc, &t, "div");
        // (Unitless perspective is only for the prefixed forms.)
        assert_eq!(d.perspective(), None);
        assert_eq!(d.transform, vec![TransformOp::Perspective(Some(300.0))]);
    }

    #[test]
    fn shorthands() {
        let (doc, t) = styled(
            "<div>x</div>",
            "div { margin: 1px 2px; padding: 1px 2px 3px; border: 2px dashed red; border-radius: 4px; background: url(a.png) #fff; overflow: hidden auto; font: italic bold 12px/1.5 Georgia, serif }",
        );
        let d = style_of(&doc, &t, "div");
        assert_eq!(d.margin, Edges { top: Length::Px(1.0), right: Length::Px(2.0), bottom: Length::Px(1.0), left: Length::Px(2.0) });
        assert_eq!(d.padding.bottom, Length::Px(3.0));
        assert_eq!(d.padding.left, Length::Px(2.0));
        assert_eq!(d.border_width, Edges::all(2.0));
        assert_eq!(d.border_style, Edges::all(BorderStyle::Dashed));
        assert_eq!(d.border_color, Edges::all(Color::rgb(255, 0, 0)));
        assert_eq!(d.border_radius, 4.0);
        assert_eq!(d.background_color, Color::WHITE);
        assert_eq!(d.background_image.as_deref(), Some("a.png"));
        assert_eq!(d.overflow_x, Overflow::Hidden);
        assert_eq!(d.overflow_y, Overflow::Auto);
        assert_eq!(d.font_style, FontStyle::Italic);
        assert_eq!(d.font_weight, 700);
        assert_eq!(d.font_size, 12.0);
        assert_eq!(d.line_height, Some(18.0));
        assert_eq!(d.font_family, Family::Serif);
    }

    #[test]
    fn display_none_subtree() {
        let (doc, t) = styled("<div><p><b>x</b></p></div>", "div { display: none }");
        let div = doc.find_element("div").unwrap();
        assert_eq!(t.get(div).unwrap().display, Display::None);
        let p = doc.find_element("p").unwrap();
        assert!(t.get(p).is_none());
        let b = doc.find_element("b").unwrap();
        assert!(t.get(b).is_none());
        // text nodes are unstyled
        let text = doc.children(b).next().unwrap();
        assert!(t.get(text).is_none());
    }

    #[test]
    fn ua_defaults() {
        let (doc, t) = styled(
            "<h1>T</h1><a href=x>l</a><ul><li>i</li></ul><script>var x;</script><p><em>e</em><code>c</code></p>",
            "",
        );
        let h1 = style_of(&doc, &t, "h1");
        assert_eq!(h1.font_size, 32.0);
        assert!(h1.is_bold());
        assert_eq!(h1.display, Display::Block);
        let a = style_of(&doc, &t, "a");
        assert!(a.text_decoration.underline);
        assert_eq!(a.color, Color::rgb(0, 0, 0xee));
        assert!(a.cursor_pointer());
        let li = style_of(&doc, &t, "li");
        assert_eq!(li.display, Display::ListItem);
        assert_eq!(li.list_style_type, ListStyleType::Disc);
        let ul = style_of(&doc, &t, "ul");
        assert_eq!(ul.padding.left, Length::Px(40.0));
        let script = style_of(&doc, &t, "script");
        assert_eq!(script.display, Display::None);
        let body = style_of(&doc, &t, "body");
        assert_eq!(body.margin, Edges::all(Length::Px(8.0)));
        let html = style_of(&doc, &t, "html");
        assert_eq!(html.display, Display::Block);
        assert!(style_of(&doc, &t, "em").is_italic());
        assert_eq!(style_of(&doc, &t, "code").font_family, Family::Mono);
    }

    #[test]
    fn media_queries_use_env() {
        let doc = rabbithole_html::parse("<p>x</p>");
        let sheets = vec![parse_stylesheet("@media (max-width: 600px) { p { color: red } } @media (min-width: 601px) { p { color: blue } }")];
        let narrow = style_tree(&doc, &sheets, &MediaEnv { width: 500.0, height: 800.0, screen: true, scripting: true });
        let wide = style_tree(&doc, &sheets, &MediaEnv { width: 900.0, height: 800.0, screen: true, scripting: true });
        let p = doc.find_element("p").unwrap();
        assert_eq!(narrow.get(p).unwrap().color, Color::rgb(255, 0, 0));
        assert_eq!(wide.get(p).unwrap().color, Color::rgb(0, 0, 255));
    }

    /// Inline `if()` evaluates its style queries (with boolean logic and
    /// ranges) against the element's custom properties.
    #[test]
    fn inline_if_conditions() {
        let (doc, t) = styled(
            "<div><p>x</p></div>",
            "p { --x: 3; --y: 12px; width: if(style(--x: 3): 10px; else: 20px); height: if(style((--x: 4) or (not (--z))): 5px; else: 6px); \
             margin-left: if(style(--y > 1em): 7px; else: 8px); margin-right: if(style(--x: 4): 1px) }",
        );
        let p = style_of(&doc, &t, "p");
        assert_eq!(p.width, Length::Px(10.0));
        assert_eq!(p.height, Length::Px(5.0));
        assert_eq!(p.margin.left, Length::Px(8.0));
        assert_eq!(p.margin.right, Length::Px(0.0));
    }

    /// Registered custom properties: syntax checks (invalid values are
    /// unset), initial values, inheritance and computed lengths.
    #[test]
    fn registered_custom_properties() {
        let (doc, t) = styled(
            "<div><p>x</p></div>",
            "@property --len { syntax: '<length>'; inherits: false; initial-value: 3px } \
             @property --n { syntax: '<number>'; inherits: true; initial-value: 1 } \
             @property --bad { syntax: '<length>'; inherits: false } \
             div { --len: 2em; --n: foo; font-size: 10px; width: var(--len) } p { width: var(--len); height: calc(var(--n) * 10px); --bad: 4px; margin-left: var(--bad) }",
        );
        let div = style_of(&doc, &t, "div");
        assert_eq!(div.width, Length::Px(20.0));
        let p = style_of(&doc, &t, "p");
        assert_eq!(p.width, Length::Px(3.0));
        assert_eq!(p.height, Length::Px(10.0));
        assert_eq!(p.margin.left, Length::Px(4.0));
    }

    #[test]
    fn self_referencing_custom_property_takes_the_fallback() {
        let (doc, t) = styled(
            "<p>x</p><div>y</div><span>z</span>",
            "p { --size: var(--size, 3px); width: var(--size, 7px); height: calc(var(--size, 1px) + 4px) } \
             div { --a: var(--b); --b: var(--a); width: var(--a, 9px) } \
             span { --a: var(--b); --b: var(--a); --c: var(--a, 5px); width: var(--c); height: var(--a) }",
        );
        let p = style_of(&doc, &t, "p");
        assert_eq!(p.width, Length::Px(7.0));
        assert_eq!(p.height, Length::Px(5.0));
        assert_eq!(style_of(&doc, &t, "div").width, Length::Px(9.0));
        let span = style_of(&doc, &t, "span");
        assert_eq!(span.width, Length::Px(5.0));
        assert_eq!(span.height, Length::Auto);
    }

    #[test]
    fn custom_properties() {
        let (doc, t) = styled(
            "<div><p>x</p></div>",
            ":root { --main: #123456; --gap: 4px } div { --gap: 8px } p { color: var(--main); margin: var(--gap); padding: var(--missing, 2px); width: var(--nope) }",
        );
        let p = style_of(&doc, &t, "p");
        assert_eq!(p.color, Color::rgb(0x12, 0x34, 0x56));
        assert_eq!(p.margin.top, Length::Px(8.0));
        assert_eq!(p.padding.top, Length::Px(2.0));
        assert_eq!(p.width, Length::Auto);
    }

    /// `env()`: the safe-area and keyboard insets are 0px on this screen
    /// (the fallback is not used), unknown names take the fallback, and
    /// custom properties holding env() substitute through var(). Fixed
    /// badges placed with `bottom: max(3vw, var(--safe-area-bottom))`
    /// otherwise lost their offsets and sat in the corner.
    #[test]
    fn env_variables() {
        let (doc, t) = styled(
            "<div><p>x</p></div>",
            ":root { --sab: env(safe-area-inset-bottom, 9px) } p { margin-top: env(safe-area-inset-top, 7px); margin-right: env(no-such-variable, 5px); margin-bottom: max(3px, var(--sab)); margin-left: calc(env(keyboard-inset-height) + 4px); padding-top: env(no-such-variable); padding-left: env(safe-area-inset-left, ) }",
        );
        let p = style_of(&doc, &t, "p");
        assert_eq!(p.margin.top, Length::Px(0.0));
        assert_eq!(p.margin.right, Length::Px(5.0));
        assert_eq!(p.margin.bottom.resolve_or_zero(100.0), 3.0);
        assert_eq!(p.margin.left.resolve_or_zero(100.0), 4.0);
        assert_eq!(p.padding.top, Length::Px(0.0));
        assert_eq!(p.padding.left, Length::Px(0.0));
    }

    #[test]
    fn presentational_attributes() {
        let (doc, t) = styled(
            "<img width=100 height='50%'><table bgcolor=FF0000 cellpadding=5 border=1><tr><td align=center>c</td></tr></table><font color=red size=5>f</font>",
            "",
        );
        let img = style_of(&doc, &t, "img");
        assert_eq!(img.width, Length::Px(100.0));
        assert_eq!(img.height, Length::Percent(50.0));
        let table = style_of(&doc, &t, "table");
        assert_eq!(table.background_color, Color::rgb(255, 0, 0));
        assert_eq!(table.border_width.top, 1.0);
        let td = style_of(&doc, &t, "td");
        assert_eq!(td.padding.top, Length::Px(5.0));
        assert_eq!(td.text_align, TextAlign::Center);
        let font = style_of(&doc, &t, "font");
        assert_eq!(font.color, Color::rgb(255, 0, 0));
        assert_eq!(font.font_size, 24.0);
    }

    #[test]
    fn wide_keywords_and_blockification() {
        let (doc, t) = styled(
            "<div><p><span>x</span></p></div>",
            "div { color: red } p { color: blue } span { color: inherit; display: inline; position: absolute; margin: initial }",
        );
        let span = style_of(&doc, &t, "span");
        assert_eq!(span.color, Color::rgb(0, 0, 255));
        assert_eq!(span.display, Display::Block);
        assert_eq!(span.display_before_blockification, Display::Inline);
    }

    #[test]
    fn display_inline_on_an_always_block_container_is_atomic() {
        let (doc, t) = styled("<div><button>b</button><fieldset></fieldset><span>s</span></div>", "button, fieldset, span { display: inline }");
        assert_eq!(style_of(&doc, &t, "button").display, Display::InlineBlock);
        assert_eq!(style_of(&doc, &t, "button").computed_display(), Display::Inline);
        assert_eq!(style_of(&doc, &t, "fieldset").display, Display::InlineBlock);
        assert_eq!(style_of(&doc, &t, "span").display, Display::Inline);
    }

    #[test]
    fn the_browsers_marks_win_over_any_rule_and_touch_no_other_element() {
        use rabbithole_dom::BrowserMark;
        let html = "<body><div id=a class=x style='display:flex!important'><i>1</i></div><div class=x>2</div></body>";
        let css = "body { position: fixed; top: -300px; height: 100%; overflow: hidden } .x { display: block !important } .x::before { content: 'b' }";
        let mut doc = rabbithole_html::parse(html);
        let sheets = [parse_stylesheet(css)];
        let (a, body) = (doc.element_by_id("a").unwrap(), doc.body().unwrap());
        let plain = style_tree(&doc, &sheets, &env());
        assert_eq!((plain.get(a).unwrap().display, plain.get(body).unwrap().position), (Display::Flex, Position::Fixed));
        doc.set_browser_mark(a, Some(BrowserMark::Hide));
        doc.set_browser_mark(body, Some(BrowserMark::Free));
        let marked = style_tree(&doc, &sheets, &env());
        assert!(marked.get(a).unwrap().display.is_none() && marked.before[a].is_none());
        let twin = doc.next_sibling(a).unwrap();
        assert!(marked.get(twin).unwrap().display == Display::Block && marked.before[twin].is_some());
        let b = marked.get(body).unwrap();
        assert_eq!((b.position, b.overflow_y, b.height, b.inset.top), (Position::Static, Overflow::Visible, Length::Auto, Length::Auto));
        doc.set_browser_mark(a, None);
        assert_eq!(style_tree(&doc, &sheets, &env()).get(a).unwrap().display, Display::Flex);
    }

    #[test]
    fn child_of_display_contents_in_a_flex_container_is_blockified() {
        let (doc, t) = styled("<div class=f><p class=c><span>x</span></p></div>", ".f { display: flex } .c { display: contents } span { display: inline }");
        assert_eq!(style_of(&doc, &t, "span").display, Display::Block);
        let (doc, t) = styled("<div><p class=c><span>x</span></p></div>", ".c { display: contents } span { display: inline }");
        assert_eq!(style_of(&doc, &t, "span").display, Display::Inline);
    }

    #[test]
    fn font_inherit_does_not_override_a_more_specific_font_size() {
        let (doc, t) = styled(
            "<div class=x><p class=a>x</p></div>",
            ".x * { font: inherit } p.a { font: 40px serif } div { font-size: 30px }",
        );
        assert_eq!(style_of(&doc, &t, "p").font_size, 40.0);
        let (doc, t) = styled("<div><p>x</p></div>", "div { font-size: 30px } p { font: inherit }");
        assert_eq!(style_of(&doc, &t, "p").font_size, 30.0);
    }

    #[test]
    fn overrides_keep_hypothetical_display_in_sync() {
        let (doc, tree) = styled("<p><span></span></p>", "span{position:absolute}");
        let span = style_of(&doc, &tree, "span");
        let parent = style_of(&doc, &tree, "p");
        for (declarations, expected) in [
            ("display:block", Display::Block),
            ("display:inline-block", Display::InlineBlock),
            ("display:inherit", Display::Block),
            ("display:initial", Display::Inline),
            ("all:inherit", Display::Block),
            ("display:invalid", Display::Inline),
            ("color:red", Display::Inline),
        ] {
            let result = apply_over(span, parent, &parse_declaration_list(declarations), 16.0, (800.0, 600.0));
            assert_eq!(result.display_before_blockification, expected, "{declarations}");
        }
    }

    #[test]
    fn currentcolor_and_text_decoration() {
        let (doc, t) = styled("<p><u>x</u></p>", "p { color: green; border: 1px solid currentcolor } u { text-decoration: underline line-through }");
        let p = style_of(&doc, &t, "p");
        assert_eq!(p.border_color.top, Color::rgb(0, 128, 0));
        let u = style_of(&doc, &t, "u");
        assert!(u.text_decoration.underline && u.text_decoration.line_through);
    }
}

#[cfg(test)]
mod subject_cover_tests {
    use super::*;

    #[test]
    fn a_rule_with_several_classes_is_kept_under_the_rarest() {
        let mut css = String::from(".dir{color:red}.dir.dir{top:0}.b.a7{left:0}");
        for i in 0..300 {
            css.push_str(&format!(".dir.a{i}{{width:{i}px}}.a{i}.dir:hover{{height:{i}px}}p.dir.a{i}::before{{top:{i}px}}"));
        }
        let doc = rabbithole_html::parse("<div class='dir a7 b'></div><p class='a9 dir'></p><i class=a7></i><b class=dir></b><u class='b a7 a7'></u>");
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let index = ScopeIndex::build(&[parse_stylesheet(&css)], &env);
        let mut candidates = Vec::new();
        for node in doc.descendants(0).filter(|&n| doc.element(n).is_some()) {
            index.doc.candidates(&doc, node, &mut candidates);
            let of_page: Vec<_> = candidates.iter().copied().filter(|&i| !index.doc.rules[i].is_ua).collect();
            assert!(of_page.len() < 12, "{} candidates of 903", of_page.len());
            // None that matches is missing.
            let matches = |i: usize| !index.doc.rules[i].is_ua && rabbithole_css::matches_with(&index.doc.rules[i].selector, &doc, node, &Default::default());
            assert_eq!(of_page.into_iter().filter(|&i| matches(i)).collect::<Vec<_>>(), (0..index.doc.rules.len()).filter(|&i| matches(i)).collect::<Vec<_>>());
        }
    }

    #[test]
    fn nesting_subject_union_is_indexed_once_and_universal_alternative_survives() {
        let doc = rabbithole_html::parse("<div class='a b' id=target></div><span data-hit></span><em></em>");
        let sheets = vec![parse_stylesheet(".a, .b, #target, [data-hit] { & {color:green} } *, .missing { & {background:blue} }")];
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let index = ScopeIndex::build(&sheets, &env);
        let mut candidates = Vec::new();
        for tag in ["div", "span", "em"] {
            let node = doc.find_element(tag).unwrap();
            index.doc.candidates(&doc, node, &mut candidates);
            let author: Vec<_> = candidates.iter().filter(|&&i| !index.doc.rules[i].is_ua).collect();
            assert_eq!(author.len(), if tag == "em" { 1 } else { 2 }, "{tag}");
            assert!(author.iter().all(|&&i| rabbithole_css::matches_with(&index.doc.rules[i].selector, &doc, node, &Default::default())));
        }
    }

    #[test]
    fn indexed_nesting_matches_the_complete_rule_scan() {
        let doc = rabbithole_html::parse("<article class=a><div class='target x' id=target></div><span class=y></span></article><div class=b data-hit></div><em></em>");
        let sheets = vec![parse_stylesheet("article > .target, #target { & {color:red} } .a, .b { & {color:green} } .missing, * { & {background:blue} } :where(.x,.y) { & {border:1px solid} } .a { :is(&, [data-hit]) {padding:1px} } div::before { & {color:purple} }")];
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let index = ScopeIndex::build(&sheets, &env);
        let state = Default::default();
        let mut candidates = Vec::new();
        for node in doc.descendants(0).filter(|&n| doc.element(n).is_some()) {
            index.doc.candidates(&doc, node, &mut candidates);
            let expected: Vec<_> = index.doc.rules.iter().enumerate()
                .filter(|(_, r)| !r.is_ua && rabbithole_css::matches_with(&r.selector, &doc, node, &state))
                .map(|(i, _)| i).collect();
            let actual: Vec<_> = candidates.iter().copied()
                .filter(|&i| !index.doc.rules[i].is_ua && rabbithole_css::matches_with(&index.doc.rules[i].selector, &doc, node, &state)).collect();
            assert_eq!(actual, expected, "node={node}");
        }
    }

    #[test]
    fn nesting_tag_cover_preserves_current_foreign_name_matching() {
        let mut doc = rabbithole_html::parse("<body></body>");
        let foreign = doc.create_element_ns(rabbithole_dom::Namespace::Svg, None, "foreignObject", vec![]);
        let body = doc.find_element("body").unwrap(); doc.append_child(body, foreign);
        let sheets = vec![parse_stylesheet("foreignObject { & {color:green} }")];
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let index = ScopeIndex::build(&sheets, &env);
        let mut candidates = Vec::new(); index.doc.candidates(&doc, foreign, &mut candidates);
        let author: Vec<_> = index.doc.rules.iter().enumerate().filter(|(_, r)| !r.is_ua).collect();
        assert_eq!(author.len(), 1);
        let (rule, value) = author[0];
        assert!(rabbithole_css::matches_with(&value.selector, &doc, foreign, &Default::default()));
        assert!(candidates.contains(&rule), "index must not discard a matching parent-derived tag");
    }

    #[test]
    fn many_nesting_rules_do_not_enter_every_elements_candidate_set() {
        let css: String = (0..1000).map(|i| format!(".scope{i} {{ & {{color:green}} }}")).collect();
        let sheets = vec![parse_stylesheet(&css)];
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let index = ScopeIndex::build(&sheets, &env);
        let doc = rabbithole_html::parse("<div class=scope517></div>");
        let node = doc.find_element("div").unwrap();
        let mut candidates = Vec::new(); index.doc.candidates(&doc, node, &mut candidates);
        assert_eq!(candidates.iter().filter(|&&i| !index.doc.rules[i].is_ua).count(), 1);
    }

    /// `:root` rules, the user-agent sheet's too, are not tried on every
    /// element, and still found for the root.
    #[test]
    fn root_rules_are_candidates_of_the_root_element_only() {
        let doc = rabbithole_html::parse("<html class=dark><body><div class=a></div></body></html>");
        let sheets = vec![parse_stylesheet(":root {--a:1} :root:not(.light) {--b:1} :is(:root, .a) {--c:1} :root .a {--d:1} :not(:root) {--e:1} :root { & {--f:1} }")];
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let index = ScopeIndex::build(&sheets, &env);
        let state = Default::default();
        let mut candidates = Vec::new();
        for node in doc.descendants(0).filter(|&n| doc.element(n).is_some()) {
            index.doc.candidates(&doc, node, &mut candidates);
            let found: Vec<_> = candidates.iter().copied().filter(|&i| rabbithole_css::matches_with(&index.doc.rules[i].selector, &doc, node, &state)).collect();
            let backdrop = |i: usize| index.doc.rules[i].selector.pseudo_element == Some(PseudoElement::Backdrop);
            let expected: Vec<_> = (0..index.doc.rules.len()).filter(|&i| !backdrop(i) && rabbithole_css::matches_with(&index.doc.rules[i].selector, &doc, node, &state)).collect();
            assert_eq!(found, expected, "node={node}");
            let root = doc.html_element() == Some(node);
            let direct = |i: &&usize| index.doc.rules[**i].selector.compounds.last().is_some_and(|c| c.pseudos.iter().any(|p| matches!(p, Pseudo::Root)));
            assert_eq!(candidates.iter().filter(direct).count() > 0, root, "node={node}");
        }
    }

    /// A `::backdrop` exists only in the top layer: its rules, a page's
    /// `*, ::backdrop {...}` too, are not tried on elements before that.
    #[test]
    fn backdrop_rules_wait_for_a_top_layer() {
        let mut doc = rabbithole_html::parse("<div class=a></div><dialog></dialog>");
        let sheets = vec![parse_stylesheet("*, ::backdrop {--a:1} dialog::backdrop {--b:1} :not(.b)::backdrop {--c:1}")];
        let env = MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let index = ScopeIndex::build(&sheets, &env);
        let count = |doc: &Document, tag: &str| {
            let mut candidates = Vec::new();
            index.doc.candidates(doc, doc.find_element(tag).unwrap(), &mut candidates);
            candidates.iter().filter(|&&i| !index.doc.rules[i].is_ua && index.doc.rules[i].selector.pseudo_element == Some(PseudoElement::Backdrop)).count()
        };
        assert_eq!((count(&doc, "div"), count(&doc, "dialog")), (0, 1));
        doc.top_layer.push(doc.find_element("dialog").unwrap());
        assert_eq!((count(&doc, "div"), count(&doc, "dialog")), (2, 3));
    }
}

/// The style of `node`'s highlight pseudo-element `which` (`::selection`)
/// from the rules that match it, inheriting from `parent` (the parent
/// element's highlight style: CSS Pseudo-Elements 4 §3.5 "highlight
/// inheritance"). Returns `None` when no rule matches, else the style and
/// the names of the declared properties.
/// `with_font`: the pseudo-element has its own `font-size` / `line-height`
/// (`::before`, `::after`), which highlights do not.
pub(crate) fn highlight_pseudo_style(doc: &Document, node: NodeId, parent: &ComputedStyle, vars: &Rc<Vars>, root_font_size: f32, cx: &MatchCtx<'_, '_, '_>, which: PseudoElement, with_font: bool) -> Option<(ComputedStyle, Vec<String>)> {
    pseudo_style_by(doc, node, parent, vars, root_font_size, cx, &|p| p == Some(which), &[], with_font)
}

/// [`highlight_pseudo_style`] for the rules whose pseudo-element `accept`s
/// (a view transition part: the rules of several selectors apply), plus
/// `extra` user-agent declarations generated for the pseudo-element.
pub(crate) fn pseudo_style_by(doc: &Document, node: NodeId, parent: &ComputedStyle, vars: &Rc<Vars>, root_font_size: f32, cx: &MatchCtx<'_, '_, '_>, accept: &dyn Fn(Option<PseudoElement>) -> bool, extra: &[Declaration], with_font: bool) -> Option<(ComputedStyle, Vec<String>)> {
    pseudo_style_authored(doc, node, parent, vars, root_font_size, cx, accept, extra, with_font).map(|(s, n, _)| (s, n))
}

/// [`pseudo_style_by`], also returning the properties whose winning
/// declaration comes from an author rule (not the user-agent ones or `extra`).
pub(crate) fn pseudo_style_authored(doc: &Document, node: NodeId, parent: &ComputedStyle, vars: &Rc<Vars>, root_font_size: f32, cx: &MatchCtx<'_, '_, '_>, accept: &dyn Fn(Option<PseudoElement>) -> bool, extra: &[Declaration], with_font: bool) -> Option<(ComputedStyle, Vec<String>, Vec<String>)> {
    let index = cx.scopes.for_scope(doc.containing_shadow_root(node));
    let mut candidates = Vec::new();
    index.candidates(doc, node, &mut candidates);
    if doc.top_layer.is_empty() && accept(Some(PseudoElement::Backdrop)) {
        // (Asked for by script: the rules apply though there is no box.)
        candidates.extend_from_slice(&index.top_layer);
        candidates.sort_unstable();
    }
    let mut local: Vec<Matched> = Vec::new();
    for &ci in candidates.iter() {
        let r = &index.rules[ci];
        if !accept(r.selector.pseudo_element) {
            continue;
        }
        let Some(proximity) = r.match_proximity(doc, node, cx) else { continue };
        for d in r.decls.iter() {
            // (`font-size` and `line-height` do not apply to highlights: they
            // are the originating element's.)
            if !with_font && (d.name.eq_ignore_ascii_case("font-size") || d.name.eq_ignore_ascii_case("line-height")) {
                continue;
            }
            let rank = match (r.is_ua, d.important) {
                (true, false) => Rank::UaNormal,
                (true, true) => Rank::UaImportant,
                (false, false) => Rank::AuthorNormal,
                (false, true) => Rank::AuthorImportant,
            };
            local.push(Matched { rank, specificity: layered(r.specificity, r.layer, d.important), proximity, order: ci as u32 + 1, decl: d, base: r.base.as_deref(), pseudo: None, tree: DeclarationTree::Element });
        }
    }
    for_each_part_rule(doc, node, cx, |_, pi, r, proximity, _, rank, tree| {
        if !accept(r.selector.pseudo_element) {
            return;
        }
        for d in r.decls.iter() {
            if !with_font && (d.name.eq_ignore_ascii_case("font-size") || d.name.eq_ignore_ascii_case("line-height")) {
                continue;
            }
            local.push(Matched { rank: rank.important(d.important), specificity: layered(r.specificity, r.layer, d.important), proximity, order: pi as u32 + 1, decl: d, base: r.base.as_deref(), pseudo: None, tree });
        }
    });
    // Generated user-agent declarations win over the other user-agent rules (but not author ones).
    for d in extra {
        local.push(Matched { rank: Rank::UaNormal, specificity: Specificity(u32::MAX, u32::MAX, u32::MAX), proximity: 0, order: 0, decl: d, base: None, pseudo: None, tree: DeclarationTree::Element });
    }
    if local.is_empty() {
        return None;
    }
    local.sort_by(Matched::cascade_order);
    // (The element itself is the container its pseudo-elements query.)
    if !cx.opts.state.containers.is_empty() {
        let (w, h) = rabbithole_css::container::pseudo_unit_basis(doc, node, cx.opts.state, cx.env);
        crate::values::set_container_unit_basis(w, h);
    }
    let need_attrs = local.iter().any(|m| uses_attr(m.decl));
    let function_budget = std::cell::Cell::new(65_536);
    let site = (need_attrs || vars.has_random || local.iter().any(|m| has_call(&m.decl.value)))
        .then(|| FunctionSite::new(doc, node, cx, &function_budget));
    let functions = site.as_ref().map(|site| site.with_origin(parent, vars));
    let _attrs = functions.is_some()
        .then(|| AttrScope::enter(doc, node));
    // Custom properties set in the highlight pseudo apply to it.
    let vars = custom_properties(&local, vars, None, functions.as_ref(), true);
    // The properties the highlight sets: the winning declaration of each,
    // unless it is invalid or rolls back (`unset`, `revert`).
    let mut winners: HashMap<String, &Declaration> = HashMap::new();
    let mut authored: HashMap<String, bool> = HashMap::new();
    for m in &local {
        if !m.decl.name.starts_with("--") && supports_declaration(&m.decl.name, &m.decl.value) != Some(false) {
            winners.insert(m.decl.name.to_ascii_lowercase(), m.decl);
            authored.insert(m.decl.name.to_ascii_lowercase(), matches!(m.rank, Rank::AuthorNormal | Rank::AuthorImportant));
        }
    }
    let authored: Vec<String> = authored.into_iter().filter(|(_, a)| *a).map(|(n, _)| n).collect();
    let is_ident = |d: &Declaration, words: &[&str]| matches!(&d.value[..], [Token::Ident(w)] if words.iter().any(|x| w.eq_ignore_ascii_case(x)));
    let names = winners
        .into_iter()
        .filter(|(_, d)| !matches!(wide_keyword(&d.value), Some(Wide::Unset)))
        // `color: currentcolor` / `inherit` reach the originating color
        // through highlight inheritance: leave it unset.
        .filter(|(n, d)| !(n == "color" && is_ident(d, &["currentcolor", "inherit"])))
        .map(|(n, d)| if (n == "background-color" || n == "background") && is_ident(d, &["currentcolor"]) { "background-color:currentcolor".to_string() } else { n })
        .collect();
    Some((apply_declarations(doc, node, &local, &vars, parent, root_font_size, cx.env, cx.opts, false, true, functions.as_ref()), names, authored))
}

/// The carousel pseudo-elements of `node` that some rule matches, in any of
/// their states. Asked for every element of the page after each restyle: only those rules are
/// looked at, a handful, and not all the ones that could be for the element.
pub(crate) fn carousel_parts(doc: &Document, node: NodeId, cx: &MatchCtx<'_, '_, '_>) -> Vec<rabbithole_css::selector::CarouselPart> {
    let index = cx.scopes.for_scope(doc.containing_shadow_root(node));
    let mut parts = Vec::new();
    for r in index.carousel.iter().map(|&i| &index.rules[i]) {
        if let Some(PseudoElement::Carousel(p)) = r.selector.pseudo_element {
            if !parts.contains(&p.part) && r.match_proximity(doc, node, cx).is_some() {
                parts.push(p.part);
            }
        }
    }
    parts
}

/// Whether any rule of the index styles the pseudo-element `which`.
pub(crate) fn index_has_pseudo(scopes: &ScopeIndex, which: PseudoElement) -> bool {
    std::iter::once(&scopes.doc).chain(scopes.shadow.iter()).any(|ix| ix.rules.iter().any(|r| r.selector.pseudo_element == Some(which)))
}
