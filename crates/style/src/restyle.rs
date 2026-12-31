//! Incremental style recalculation.
//!
//! A [`StyleEngine`] keeps the rule index of the active stylesheets, an
//! invalidation map (which selectors depend on which classes, ids,
//! attributes and pseudo-classes, and how: the element itself, its
//! descendants or its following siblings), and per-element cascade data
//! (custom properties, `inherit` dependencies) between restyles.
//!
//! [`StyleEngine::update`] turns the DOM mutation log and dynamic-state
//! changes (hover/focus/active/target) into a set of elements to restyle,
//! then walks down from the root only into subtrees that contain them.
//! An element whose recomputed style equals the previous one keeps the old
//! `Rc` (so later stages can detect "unchanged" by pointer), and its
//! children are only revisited when its inherited properties, custom
//! properties or flex/grid-ness changed (or a child depends on it through
//! an explicit `inherit`).
//!
//! Rule matching uses an ancestor bloom filter to reject descendant/child
//! selectors whose required ancestors cannot be present.

use crate::cascade::{compute_element, DeclCache, ElementOut, IndexedRule, MatchCtx, Matched, ScopeIndex, ShareCache, Vars};
use crate::carousel::{self, CarouselStates, CarouselStyles, Origin};
use crate::computed::*;
use crate::vars::{Names, NodeNames};
use crate::{FontFace, MediaEnv, StyleOptions, StyledTree, Stylesheet};
use rabbithole_css::selector::{carousel_state as state, CarouselPart, Combinator, Compound, Pseudo, Selector, SelectorMatcher};
use rabbithole_css::MatchState;
use rabbithole_dom::{Document, Mutation, MutationLog, NodeId};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

// ------------------------------------------------------------ bloom filter

/// Hash of a selector feature: `kind` distinguishes tags, ids and classes.
fn feature_hash(kind: u8, s: &str) -> u32 {
    hash_bytes(kind, s.bytes())
}

/// [`feature_hash`] of a tag, the same for both cases of a letter: selectors have `foreignObject`
/// in small letters and match it without looking at the case. (One bit is all that tells them
/// apart; other characters that share a hash only make the filter say "maybe".)
fn tag_hash(tag: &str) -> u32 {
    hash_bytes(b't', tag.bytes().map(|b| b | 0x20))
}

#[inline]
fn hash_bytes(kind: u8, bytes: impl Iterator<Item = u8>) -> u32 {
    // FNV-1a.
    let mut h: u32 = 0x811c_9dc5 ^ kind as u32;
    h = h.wrapping_mul(0x0100_0193);
    for b in bytes {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h | 1 // never 0 (0 marks an unused slot)
}

const BLOOM_BITS: usize = 1 << 12;

/// Counting bloom filter of the tags, ids and classes of the ancestors of
/// the element being styled.
pub struct AncestorBloom {
    counts: Vec<u8>,
}

impl Default for AncestorBloom {
    fn default() -> Self {
        AncestorBloom { counts: vec![0; BLOOM_BITS] }
    }
}

impl AncestorBloom {
    fn slots(h: u32) -> (usize, usize) {
        ((h as usize) & (BLOOM_BITS - 1), ((h >> 12) as usize) & (BLOOM_BITS - 1))
    }

    fn add_hash(&mut self, h: u32, delta: i8) {
        let (a, b) = Self::slots(h);
        for i in [a, b] {
            let c = &mut self.counts[i];
            if delta > 0 {
                *c = c.saturating_add(1);
            } else if *c != u8::MAX {
                // A saturated counter stays set (it may be shared).
                *c = c.saturating_sub(1);
            }
        }
    }

    fn element(&mut self, doc: &Document, node: NodeId, delta: i8) {
        let Some(el) = doc.element(node) else { return };
        self.add_hash(tag_hash(&el.tag), delta);
        if let Some(id) = el.id() {
            self.add_hash(feature_hash(b'#', id), delta);
        }
        if let Some(c) = el.attr("class") {
            for cls in c.split_ascii_whitespace() {
                self.add_hash(feature_hash(b'.', cls), delta);
            }
        }
    }

    pub fn push(&mut self, doc: &Document, node: NodeId) {
        self.element(doc, node, 1);
    }

    pub fn pop(&mut self, doc: &Document, node: NodeId) {
        self.element(doc, node, -1);
    }

    fn contains(&self, h: u32) -> bool {
        let (a, b) = Self::slots(h);
        self.counts[a] != 0 && self.counts[b] != 0
    }

    /// Can a selector whose ancestor compounds hash to `hashes` match?
    pub fn may_match(&self, hashes: &[u32; 4]) -> bool {
        hashes.iter().all(|&h| h == 0 || self.contains(h))
    }
}

/// Hashes of features that ancestors of the subject must have: for every
/// compound followed by a descendant/child combinator, its id, else its
/// last class, else its tag, and in the places left its other classes (at
/// most four).
pub(crate) fn ancestor_hashes(sel: &Selector) -> [u32; 4] {
    let mut out = [0u32; 4];
    let mut n = 0;
    let last = sel.compounds.len().saturating_sub(1);
    let above = || (0..last).rev().filter(|&i| matches!(sel.combinators[i], Combinator::Descendant | Combinator::Child)).map(|i| &sel.compounds[i]);
    let first = above().filter_map(|c| {
        if let Some(id) = &c.id {
            Some(feature_hash(b'#', id))
        } else if let Some(cls) = c.classes.last() {
            Some(feature_hash(b'.', cls))
        } else {
            c.tag.as_deref().filter(|t| *t != "*").map(tag_hash)
        }
    });
    let more = above().flat_map(|c| c.classes.iter().rev().skip(c.id.is_none() as usize)).map(|cls| feature_hash(b'.', cls));
    for h in first.chain(more).take(4) {
        out[n] = h;
        n += 1;
    }
    out
}

/// The custom properties of an element are no longer `old`: what that is to the elements below.
struct VarsChange {
    old: Rc<crate::cascade::Vars>,
    /// The names whose value changed (see [`crate::vars::Vars::changed_names`]).
    names: Names,
}

/// Two maps of custom properties compared: kept with the answer, so that their addresses stay theirs.
type Compared = (Rc<crate::cascade::Vars>, Rc<crate::cascade::Vars>, Option<Rc<VarsChange>>);

/// The change from `old` to `new` (`None`: they are equal), where the elements under one whose
/// custom properties changed ask about the same pair one after the other.
fn vars_change(known: &mut Vec<Compared>, old: &Rc<crate::cascade::Vars>, new: &Rc<crate::cascade::Vars>) -> Option<Rc<VarsChange>> {
    const KEPT: usize = 8;
    if Rc::ptr_eq(old, new) {
        return None;
    }
    if let Some((.., change)) = known.iter().rev().find(|(x, y, _)| Rc::ptr_eq(x, old) && Rc::ptr_eq(y, new)) {
        return change.clone();
    }
    let change = old.changed_names(new).map(|mut names| {
        // One that does not inherit takes its initial value below: a map of their own.
        if crate::registered::active().iter().any(|(name, r)| !r.inherits && { let mut one = Names::default(); one.add(name); one.meets(&names) }) {
            names = Names::ALL;
        }
        Rc::new(VarsChange { old: old.clone(), names })
    });
    if known.len() >= KEPT {
        known.remove(0);
    }
    known.push((old.clone(), new.clone(), change.clone()));
    change
}

// ------------------------------------------------------------ invalidation

pub(crate) fn debug_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RH_DEBUG_INCREMENTAL").is_some())
}

/// The changed element itself must be restyled.
const R_SELF: u8 = 1;
/// Its whole subtree must be restyled.
const R_DESC: u8 = 2;
/// Its following siblings (and their subtrees) must be restyled.
const R_SIB: u8 = 4;
/// Anything may change (`:has()`): restyle the document.
const R_GLOBAL: u8 = 8;
/// Inside `:has()`: the match of an ancestor or preceding sibling (the
/// `:has()` subject) may flip.
const R_HAS: u8 = 16;

/// Which selectors depend on which features, and how.
#[derive(Default, Debug)]
struct InvalidationMap {
    classes: HashMap<String, Dep>,
    ids: HashMap<String, Dep>,
    /// Attributes pseudo-classes depend on (`:checked`, `:dir()`, ...).
    attrs: HashMap<String, Dep>,
    /// Attribute selectors by attribute name, with their relation: a
    /// change restyles by the relations of the selectors whose match
    /// differs between the old and the new value. With the names of its
    /// compound, if any: an element that does not have them now either did not
    /// match, or lost one, which is a change of its own.
    attr_sels: HashMap<String, Vec<(rabbithole_css::selector::AttrSelector, Option<CompoundNames>, Dep)>>,
    /// Relation of `:dir()` to the content of `dir=auto` elements.
    dir_auto: u8,
    /// Compounds using `:hover` / `:active` / `:focus`, so a state change
    /// only restyles elements that can match the rest of the compound.
    hover: StateDeps,
    active: StateDeps,
    focus: StateDeps,
    target: u8,
    /// `:target-current`, `:target-before` and `:target-after` on links.
    scroll_marker: u8,
    /// Compounds whose match depends on the element's siblings.
    structural: StructuralDeps,
    /// Compounds with a state that other controls of the form decide:
    /// `:default`, `:indeterminate`, `:valid`, `:invalid`.
    form_state: CompoundDeps,
    empty: u8,
    /// Subject features of the `:empty` relations.
    empty_dep: Dep,
    /// `:defined`.
    defined: u8,
    /// Some selector uses `:has()`.
    has_has: bool,
    /// Tags, classes, ids and attribute names in `:has()` arguments: an
    /// inserted or removed subtree with none of them cannot change what a
    /// `:has()` matches (unless `has_any` or it changes an adjacency).
    /// (Indexed by kind: tags, ids, classes, attribute names.)
    has_features: [HashSet<String>; 4],
    /// Some compound in a `:has()` argument matches without any of those
    /// features (universal, pseudo-classes only, `:not()`).
    has_any: bool,
    /// Relation of the compounds carrying `:has()` to their subjects; when
    /// not just `R_SELF`, a `:has()` change restyles the elements related to
    /// subjects whose `:has()` result flipped (see `has_rules`).
    has_outer: u8,
    /// The `:has()` pseudo-classes whose compound relates to other elements
    /// than the subject: the compound's tag / id / classes (a prefilter),
    /// the argument list and the relation.
    has_rules: Vec<HasRule>,
    /// Some `:has()` argument starts with `+` or `~`: preceding siblings of
    /// a changed element's ancestors are possible subjects.
    has_sib: bool,
    /// A `+` in a `:has()` argument can flip even when the changed child
    /// has none of the argument's features.
    has_adjacent: bool,
    /// Features of the compounds carrying `:has()` (its possible subjects);
    /// `has_subjects_all` when some has none.
    has_subjects: Vec<CompoundNames>,
    has_subjects_all: bool,
    /// The possible subjects of compounds without a feature of their own:
    /// the elements below one with a feature.
    has_subjects_below: Vec<Above>,
    /// While recording a selector: a feature the element it styles must
    /// have (from its subject compound), or `None` when unknown. A dynamic
    /// state change then restyles only the related elements with it.
    subject: Option<Feature>,
    /// While recording a compound: features of which an ancestor of its
    /// element must have one, from the compounds to its left; none when
    /// unknown.
    above: Vec<Above>,
    /// While recording a compound left of a `>`: what one of the children of
    /// its element must be (one of these; none when unknown).
    child: Vec<CompoundNames>,
}

/// An ancestor (`direct`: the parent) of the element has the features.
///
/// Where it does not, a compound to the right of one with them cannot
/// decide whether the selector matches. Asked of the document after the
/// changes: an ancestor that lost one is a change of its own, which
/// restyles what is below it.
#[derive(Debug, Clone, PartialEq)]
struct Above {
    names: CompoundNames,
    direct: bool,
}

/// What an element must have to match a compound: one feature to look it up
/// by, and the others.
#[derive(Debug, Clone, PartialEq)]
struct CompoundNames {
    feature: Feature,
    also: Vec<Feature>,
}

impl CompoundNames {
    /// Of `c` itself or, where it names nothing, of the alternatives of its
    /// `:is()`. Empty: unknown.
    fn of(c: &Compound) -> Vec<CompoundNames> {
        let own = Feature::of(c);
        let features = match &own {
            Some(f) => vec![f.clone()],
            None => Feature::any_of(c).unwrap_or_default(),
        };
        features.into_iter().map(|feature| {
            let mut also: Vec<Feature> = c.classes.iter().filter(|c| !matches!(&feature, Feature::Class(f) if *f == ***c)).map(|c| Feature::Class(c.to_string())).collect();
            if own.is_some() && !matches!(feature, Feature::Tag(_)) {
                also.extend(tag_of(c).map(|t| Feature::Tag(t.to_ascii_lowercase())));
            }
            CompoundNames { feature, also }
        }).collect()
    }

    fn match_el(&self, el: &rabbithole_dom::ElementData) -> bool {
        self.feature.matches(el) && self.also.iter().all(|f| f.matches(el))
    }
}

impl Above {
    /// What the compounds left of number `i` in `sel` ask of an ancestor of
    /// its element, by the nearest one that tells. (Siblings have the same
    /// ancestors.)
    fn of(sel: &Selector, i: usize) -> Vec<Above> {
        let mut direct = true;
        let mut climbed = false;
        for j in (0..i).rev() {
            match sel.combinators[j] {
                Combinator::NextSibling | Combinator::SubsequentSibling => continue,
                Combinator::Child => direct &= !climbed,
                Combinator::Descendant => direct = false,
            }
            climbed = true;
            // (These stand for elements of another tree.)
            if crosses_trees(&sel.compounds[j]) {
                break;
            }
            let names = CompoundNames::of(&sel.compounds[j]);
            // (Everything is below `<body>`: that tells nothing.)
            if !names.is_empty() && (direct || !names.iter().any(|n| matches!(&n.feature, Feature::Tag(t) if t == "body" || t == "html"))) {
                return names.into_iter().map(|names| Above { names, direct }).collect();
            }
        }
        Vec::new()
    }

    /// Is `el` such an ancestor for what is below it?
    fn is(&self, el: &rabbithole_dom::ElementData) -> bool {
        self.names.match_el(el)
    }

    fn holds(&self, doc: &Document, node: NodeId) -> bool {
        let mut cur = doc.parent(node);
        while let Some(p) = cur {
            if doc.element(p).is_some_and(|el| self.is(el)) {
                return true;
            }
            if self.direct {
                return false;
            }
            cur = doc.parent(p);
        }
        false
    }
}

/// `c`, or when it has no id and no class, `c` with those of a compound its
/// element must match too (`same`): in `.item:not(:first-child)` only an
/// `.item` can be the `:first-child` that matters.
fn named_by<'a>(c: &'a Compound, same: &[Compound]) -> std::borrow::Cow<'a, Compound> {
    use std::borrow::Cow;
    if c.id.is_some() || !c.classes.is_empty() || crosses_trees(c) {
        return Cow::Borrowed(c);
    }
    match same.iter().rev().find(|s| s.id.is_some() || !s.classes.is_empty()) {
        Some(s) => Cow::Owned(Compound { tag: c.tag.clone(), id: s.id.clone(), classes: s.classes.clone(), ..Default::default() }),
        None => Cow::Borrowed(c),
    }
}

/// The type a compound names.
fn tag_of(c: &Compound) -> Option<&std::sync::Arc<str>> {
    c.tag.as_ref().filter(|t| &***t != "*")
}

/// Does anything ask what is around the element of `c`? With an id or a class
/// of its own it is found by that; then only a `:has()` does, or the siblings
/// in a selector nested in it. (Most rules of a page need not work it out.)
fn asks_around(c: &Compound) -> bool {
    fn nested(c: &Compound) -> bool {
        let within = |s: &Selector| s.compounds.len() > 1 || s.compounds.iter().any(nested);
        c.pseudos.iter().any(|p| match p {
            Pseudo::Has(_) => true,
            Pseudo::Not(list) | Pseudo::Is(list) | Pseudo::Where(list) => list.iter().any(within),
            Pseudo::Nesting(list) => list.iter().any(within),
            _ => false,
        })
    }
    c.id.is_none() && c.classes.is_empty() || nested(c)
}

fn crosses_trees(c: &Compound) -> bool {
    c.pseudos.iter().any(|p| matches!(p, Pseudo::Host(_) | Pseudo::HostContext(_) | Pseudo::Slotted(_) | Pseudo::Part(_)))
}

/// A simple feature an element must have to match a compound.
#[derive(Debug, Clone, PartialEq)]
enum Feature {
    Id(String),
    Class(String),
    Tag(String),
    Attr(String),
    /// An attribute selector with a value (`[class*=x]`, `[type=a]`).
    AttrValue(rabbithole_css::selector::AttrSelector),
    /// The styled elements are below the ones with the feature: the parts
    /// of a shadow host, the elements assigned to a slot.
    Below(Box<Feature>),
}

impl Feature {
    /// The most selective feature of `c` (none for universal compounds). Of
    /// several classes the last one: they go from the general to the
    /// particular, and some pages give the first to every element.
    fn of(c: &Compound) -> Option<Feature> {
        if let Some(id) = &c.id {
            return Some(Feature::Id(id.to_string()));
        }
        if let Some(cls) = c.classes.last() {
            return Some(Feature::Class(cls.to_string()));
        }
        if let Some(t) = tag_of(c) {
            return Some(Feature::Tag(t.to_ascii_lowercase()));
        }
        let a = c.attrs.first()?;
        Some(if a.op == rabbithole_css::selector::AttrOp::Exists || a.any_namespace || a.namespace.is_some() {
            Feature::Attr(a.name.clone())
        } else {
            Feature::AttrValue(a.clone())
        })
    }

    /// Features of which an element must have one to match `c`: its own, or
    /// those of `:is(.a, .b)` or a nested rule's `&`. `None`: unknown.
    fn any_of(c: &Compound) -> Option<Vec<Feature>> {
        if let Some(f) = Feature::of(c) {
            return Some(vec![f]);
        }
        fn each<'a>(list: impl Iterator<Item = &'a Selector>) -> Option<Vec<Feature>> {
            list.map(|s| s.compounds.last().filter(|c| !crosses_trees(c)).and_then(Feature::of)).collect()
        }
        c.pseudos.iter().find_map(|p| match p {
            Pseudo::Is(list) | Pseudo::Where(list) => each(list.iter()),
            Pseudo::Nesting(list) => each(list.iter()),
            _ => None,
        })
    }

    /// Could `el` have the feature? (ASCII case-insensitive, a superset of
    /// quirks-mode class and id matching.)
    fn matches(&self, el: &rabbithole_dom::ElementData) -> bool {
        match self {
            Feature::Id(id) => el.id().is_some_and(|v| v.eq_ignore_ascii_case(id)),
            Feature::Class(c) => el.attr("class").is_some_and(|v| v.split_ascii_whitespace().any(|v| v.eq_ignore_ascii_case(c))),
            Feature::Tag(t) => el.tag.eq_ignore_ascii_case(t),
            Feature::Attr(a) => el.attrs.iter().any(|(n, _)| n.eq_ignore_ascii_case(a)),
            Feature::AttrValue(a) => {
                let v = el.attrs.iter().find(|(n, _)| n.eq_ignore_ascii_case(&a.name)).map(|(_, v)| v.as_str());
                rabbithole_css::selector::attr_value_matches(a, v)
            }
            Feature::Below(f) => f.matches(el),
        }
    }
}

/// A `:has()` whose result change restyles more than its subject.
#[derive(Debug)]
struct HasRule {
    tag: Option<std::sync::Arc<str>>,
    id: Option<Box<str>>,
    classes: Box<[std::sync::Arc<str>]>,
    /// The rest of the compound (without its `:has()` pseudo-classes) and
    /// the compounds enclosing it through `:not()` / `:is()` / `:where()`
    /// that match the same element: where one does not match, the `:has()`
    /// result cannot matter.
    rest: Vec<Compound>,
    /// What the compounds to its left ask of an ancestor (one of these; none
    /// when unknown): elsewhere the `:has()` result cannot matter either.
    above: Vec<Above>,
    list: Vec<(Combinator, Selector)>,
    /// Some argument starts with a descendant / child combinator, or with
    /// a sibling one.
    down: bool,
    side: bool,
    rel: u8,
    /// `rel` with the features of the rule's subject (what a flip
    /// restyles).
    dep: Dep,
}

impl HasRule {
    /// Do both ask the same of an element?
    fn same_question(&self, other: &HasRule) -> bool {
        self.down == other.down && self.side == other.side && self.tag == other.tag && self.id == other.id
            && self.classes == other.classes && self.rest == other.rest && self.above == other.above && self.list == other.list
    }

    /// The known answers of the rules `old` under the numbers the same questions have in `new`.
    /// (A sheet that comes or goes does not change the answers. Without them the next change of
    /// the document would count every `:has()` as flipped, and restyle all it relates to.)
    fn renumber(answers: &mut HashMap<(NodeId, u32), bool>, old: &[HasRule], new: &[HasRule]) {
        if answers.is_empty() {
            return;
        }
        // Rules keep their order: each is looked for a little after the one before it.
        const AHEAD: usize = 64;
        let mut at = 0;
        let mut now: Vec<Vec<u32>> = vec![Vec::new(); old.len()];
        for (i, rule) in new.iter().enumerate() {
            let end = old.len().min(at + AHEAD);
            if let Some(j) = (at..end).find(|&j| old[j].same_question(rule)) {
                now[j].push(i as u32);
                at = j + 1;
            }
        }
        if now.iter().enumerate().all(|(j, l)| l[..] == [j as u32]) {
            return;
        }
        *answers = answers.drain().flat_map(|((n, j), v)| now.get(j as usize).into_iter().flatten().map(move |&i| ((n, i), v))).collect();
    }

    /// Could the compound match `node` apart from its pseudo-classes and
    /// attributes? (Otherwise its `:has()` result cannot matter there.)
    fn prefilter(&self, doc: &Document, node: NodeId, state: &MatchState) -> bool {
        let Some(el) = doc.element(node) else { return false };
        if self.tag.as_deref().is_some_and(|t| t != "*" && !el.tag.eq_ignore_ascii_case(t)) {
            return false;
        }
        if self.id.as_deref().is_some_and(|id| el.attr("id") != Some(id)) {
            return false;
        }
        if !self.classes.is_empty() {
            let have = el.attr("class").unwrap_or("");
            if !self.classes.iter().all(|c| have.split_ascii_whitespace().any(|h| h == &**c)) {
                return false;
            }
        }
        (self.above.is_empty() || self.above.iter().any(|a| a.holds(doc, node)))
            && self.rest.iter().all(|c| rabbithole_css::selector::match_compound_with(c, doc, node, state))
    }
}

impl InvalidationMap {
    fn build(scopes: &ScopeIndex) -> InvalidationMap {
        let mut m = InvalidationMap::default();
        for r in std::iter::once(&scopes.doc).chain(scopes.shadow.iter()).flat_map(|ix| ix.rules.iter()) {
            m.add_rule(r);
        }
        m
    }

    fn add_rule(&mut self, rule: &IndexedRule) {
        self.add_top_selector(&rule.selector);
        // A query reading `attr()` asks an ancestor of what the rule styles.
        for query in rule.container.iter().flat_map(|q| q.iter()) {
            for name in query.attributes() {
                add_attr_dep(&mut self.attrs, &name, R_SELF | R_DESC, None);
            }
        }
        if let Some(scopes) = &rule.scopes {
            for scope in scopes.iter() {
                for selectors in scope.start.iter().chain(scope.end.iter()) {
                    for selector in selectors.iter() {
                        self.add_selector_unscoped(selector, R_SELF | R_DESC, false, &[]);
                    }
                }
            }
        }
    }

    /// Record a rule's selector (its subject compound gives the feature of
    /// the elements it styles).
    fn add_top_selector(&mut self, sel: &Selector) {
        let below = sel.compounds.last().is_some_and(|c| c.pseudos.iter().any(|p| matches!(p, Pseudo::Slotted(_) | Pseudo::Part(_))));
        self.subject = sel.compounds.last().and_then(Feature::of).map(|f| if below { Feature::Below(Box::new(f)) } else { f });
        self.add_selector(sel, if below { R_SELF | R_DESC } else { R_SELF }, false, &[]);
        self.subject = None;
        // Which parts a host forwards, and under what names.
        if let Some((c, at)) = sel.compounds.last().and_then(|c| c.pseudos.iter().position(|p| matches!(p, Pseudo::Part(_))).map(|at| (c, at))) {
            // The pseudo-classes after `::part()` are states of the part,
            // whatever the host is.
            if at + 1 < c.pseudos.len() {
                let part = Compound { pseudos: c.pseudos[at + 1..].into(), ..Default::default() };
                self.add_compound(&part, R_SELF | R_DESC, false, &[]);
            }
            for name in ["part", "exportparts"] {
                add_attr_dep(&mut self.attrs, name, R_SELF | R_DESC, None);
            }
        }
    }

    /// [`InvalidationMap::add_selector`] for a selector nested where the
    /// enclosing rule's subject feature does not hold.
    fn add_selector_unscoped(&mut self, sel: &Selector, outer: u8, in_has: bool, same: &[Compound]) {
        let saved = (self.subject.take(), std::mem::take(&mut self.above), std::mem::take(&mut self.child));
        self.add_selector(sel, outer, in_has, same);
        (self.subject, self.above, self.child) = saved;
    }

    /// Can inserting or removing the subtree at `root` change what some
    /// `:has()` matches?
    /// (`left`: see [`any_in_subtree`].)
    fn may_affect_has(&self, doc: &Document, root: NodeId, left: &HashMap<NodeId, Vec<NodeId>>) -> bool {
        if self.has_any {
            return true;
        }
        any_in_subtree(doc, root, left, &mut |n| {
            let Some(el) = doc.element(n) else { return false };
            let [tags, ids, classes, attrs] = &self.has_features;
            tags.contains(el.tag.as_str())
                || el.id().is_some_and(|id| ids.contains(id))
                || el.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|c| classes.contains(c)))
                || el.attrs.iter().any(|(name, _)| attrs.contains(name.as_str()))
        })
    }

    /// Add the selectors of the shadow-scope groups `groups` (dependencies
    /// are only ever added: a map with extra entries over-approximates).
    fn add_groups(&mut self, scopes: &ScopeIndex, groups: &[usize]) {
        for &g in groups {
            for r in scopes.shadow[g].rules.iter().filter(|r| !r.is_ua) {
                self.add_rule(r);
            }
        }
    }

    /// Record the features of `sel`, whose subject relates to the element
    /// that matters as `outer` (nested selectors) — `in_has` forces global.
    /// `same`: compounds that must match the element of `sel`'s subject
    /// (the compounds `sel` is nested in, for `:has()` prefilters).
    fn add_selector(&mut self, sel: &Selector, outer: u8, in_has: bool, same: &[Compound]) {
        let last = sel.compounds.len() - 1;
        // Of the compound this selector is nested in, if any: the element of
        // its last compound is the same, and the siblings before it have the
        // same ancestors.
        let outer_above = std::mem::take(&mut self.above);
        let outer_child = std::mem::take(&mut self.child);
        for (i, c) in sel.compounds.iter().enumerate() {
            // What is around the element is only asked for pseudo-classes and after `+` and `~`.
            let asks = !in_has && !crosses_trees(c)
                && (!c.pseudos.is_empty() || i > 0 && matches!(sel.combinators[i - 1], Combinator::NextSibling | Combinator::SubsequentSibling));
            let around = asks && asks_around(c);
            self.above = if around { Above::of(sel, i) } else { Vec::new() };
            let beside = sel.combinators[i..last].iter().all(|c| matches!(c, Combinator::NextSibling | Combinator::SubsequentSibling));
            if around && self.above.is_empty() && beside {
                self.above.clone_from(&outer_above);
            }
            self.child = if !asks {
                Vec::new()
            } else if i == last {
                outer_child.clone()
            } else if sel.combinators[i] == Combinator::Child && !crosses_trees(&sel.compounds[i + 1]) {
                CompoundNames::of(&sel.compounds[i + 1])
            } else {
                Vec::new()
            };
            let own = if i == last {
                R_SELF
            } else {
                match sel.combinators[i] {
                    Combinator::Descendant | Combinator::Child => R_DESC,
                    Combinator::NextSibling | Combinator::SubsequentSibling => R_SIB,
                }
            };
            // Inside `:has()` the argument's own ancestors are matched without
            // scoping, so a change there can also affect elements below it.
            // (Elements left of a sibling combinator in an argument relate
            // to their following siblings' subtrees.)
            // A subject nested through `:is()` / `:not()` in a non-last
            // compound of the argument keeps that compound's relation.
            let rel = if in_has {
                if own == R_SELF { R_HAS | (outer & (R_DESC | R_SIB)) } else { R_HAS | R_DESC | (own & R_SIB) }
            } else if own == R_SELF {
                outer
            } else {
                own
            };
            if i > 0 {
                let before = sel.combinators[i - 1];
                if matches!(before, Combinator::NextSibling | Combinator::SubsequentSibling) {
                    let named = named_by(c, if i == last { same } else { &[] });
                    self.structural.add(Sibling::Follow, &named, rel, self.subject.as_ref(), &self.above, &self.child);
                    self.has_adjacent |= in_has && before == Combinator::NextSibling;
                }
            }
            // The compound with the feature of `Feature::Below` may lose it:
            // everything below its element is restyled.
            let below = if i == last && matches!(self.subject, Some(Feature::Below(_))) { self.subject.take() } else { None };
            self.add_compound(c, rel, in_has, if i == last { same } else { &[] });
            self.subject = below.or(self.subject.take());
        }
        self.above = outer_above;
        self.child = outer_child;
    }

    fn add_compound(&mut self, c: &Compound, rel: u8, in_has: bool, same: &[Compound]) {
        // For selectors nested in this compound's `:not()` / `:is()` /
        // `:where()`: their subject is this compound's element.
        let nests = c.pseudos.iter().any(|p| matches!(p, Pseudo::Not(_) | Pseudo::Is(_) | Pseudo::Where(_) | Pseudo::Nesting(_)));
        let constrains = c.tag.as_deref().is_some_and(|t| t != "*") || c.id.is_some() || !c.classes.is_empty() || !c.attrs.is_empty();
        let nested_same: Vec<Compound> = if !nests || crosses_trees(c) {
            Vec::new()
        } else if constrains {
            let plain = Compound { namespace: c.namespace.clone(), tag: c.tag.clone(), id: c.id.clone(), classes: c.classes.clone(), attrs: c.attrs.clone(), pseudos: Box::new([]), pseudo_element: None, class_mask: Default::default() };
            same.iter().cloned().chain(std::iter::once(plain)).collect()
        } else {
            same.to_vec()
        };
        if in_has {
            let tag = c.tag.as_ref().filter(|t| &***t != "*");
            let nested = c.pseudos.iter().any(|p| matches!(p, Pseudo::Is(_) | Pseudo::Where(_) | Pseudo::Nesting(_)));
            if tag.is_none() && c.id.is_none() && c.classes.is_empty() && c.attrs.is_empty() && !nested {
                self.has_any = true;
            }
            let [tags, ids, classes, attrs] = &mut self.has_features;
            if let Some(t) = tag {
                tags.insert(t.to_ascii_lowercase());
            }
            if let Some(id) = &c.id {
                ids.insert(id.to_string());
            }
            for cls in &c.classes {
                classes.insert(cls.to_string());
            }
            for a in &c.attrs {
                attrs.insert(a.name.clone());
                if let Some(exact) = &a.exact_name {
                    attrs.insert(exact.to_string());
                }
            }
        }
        let subject = self.subject.clone();
        let subject = subject.as_ref();
        for cls in &c.classes {
            self.classes.entry(cls.to_string()).or_default().add(rel, subject);
        }
        if let Some(id) = &c.id {
            self.ids.entry(id.to_string()).or_default().add(rel, subject);
        }
        let names = if !c.attrs.is_empty() && (c.id.is_some() || !c.classes.is_empty() || tag_of(c).is_some()) { CompoundNames::of(c).pop() } else { None };
        for a in &c.attrs {
            let mut keys = vec![a.name.clone()];
            if let Some(exact) = &a.exact_name {
                keys.push(exact.to_string());
            }
            for key in keys {
                let sels = self.attr_sels.entry(key).or_default();
                if let Some(e) = sels.iter_mut().find(|(s, n, _)| s == a && *n == names) {
                    e.2.add(rel, subject);
                } else {
                    let mut d = Dep::default();
                    d.add(rel, subject);
                    sels.push((a.clone(), names.clone(), d));
                }
            }
        }
        if c.pseudos.is_empty() {
            return;
        }
        // (Only the selectors nested in it read them again.)
        let (above, child) = if nests { (self.above.clone(), self.child.clone()) } else { (std::mem::take(&mut self.above), std::mem::take(&mut self.child)) };
        let named = named_by(c, same);
        for p in &c.pseudos {
            if matches!(p, Pseudo::Default | Pseudo::Indeterminate | Pseudo::Valid | Pseudo::Invalid | Pseudo::UserValid | Pseudo::UserInvalid) {
                self.form_state.add(c, rel, subject, &[]);
            }
            match p {
                Pseudo::Hover => self.hover.add(&named, rel, subject, &above),
                Pseudo::Active => self.active.add(&named, rel, subject, &above),
                Pseudo::Focus | Pseudo::FocusVisible | Pseudo::FocusWithin => self.focus.add(&named, rel, subject, &above),
                Pseudo::Target => self.target |= rel,
                Pseudo::ScrollMarker(_) => self.scroll_marker |= rel,
                Pseudo::FirstChild => self.structural.add(Sibling::First, &named, rel, subject, &above, &child),
                Pseudo::LastChild => self.structural.add(Sibling::Last, &named, rel, subject, &above, &child),
                Pseudo::OnlyChild => {
                    self.structural.add(Sibling::First, &named, rel, subject, &above, &child);
                    self.structural.add(Sibling::Last, &named, rel, subject, &above, &child);
                }
                Pseudo::NthChildOf(_, _, list) | Pseudo::NthLastChildOf(_, _, list) => {
                    if matches!(p, Pseudo::NthChildOf(..)) { self.structural.add(Sibling::NthFwd, &named, rel, subject, &above, &child); } else { self.structural.add(Sibling::NthBack, &named, rel, subject, &above, &child); }
                    // A filter change can alter sibling membership, including
                    // complex selectors depending on ancestors or :has().
                    for s in list { self.add_selector_unscoped(s, R_GLOBAL, false, &[]); }
                }
                Pseudo::NthChild(..) => self.structural.add(Sibling::NthFwd, &named, rel, subject, &above, &child),
                Pseudo::NthLastChild(..) => self.structural.add(Sibling::NthBack, &named, rel, subject, &above, &child),
                Pseudo::NthOfType(..) | Pseudo::FirstOfType => self.structural.add(Sibling::TypeFwd, &named, rel, subject, &above, &child),
                Pseudo::NthLastOfType(..) | Pseudo::LastOfType => self.structural.add(Sibling::TypeBack, &named, rel, subject, &above, &child),
                Pseudo::OnlyOfType => {
                    self.structural.add(Sibling::TypeFwd, &named, rel, subject, &above, &child);
                    self.structural.add(Sibling::TypeBack, &named, rel, subject, &above, &child);
                }
                Pseudo::Empty => {
                    self.empty |= rel;
                    self.empty_dep.add(rel, subject);
                }
                Pseudo::Defined => self.defined |= rel,
                Pseudo::Link | Pseudo::AnyLink => add_attr_dep(&mut self.attrs, "href", rel, subject),
                // A fieldset or select ancestor disables controls, options
                // and optgroups, so the attribute reaches descendants.
                Pseudo::Enabled | Pseudo::Disabled => add_attr_dep(&mut self.attrs, "disabled", rel | R_DESC, subject),
                // Form states read the value, checkedness and validation
                // attributes of the element, and (`:invalid` forms and
                // fieldsets, radio groups, `:default` buttons) of other
                // elements of its form: treated like `:has()` arguments.
                Pseudo::Indeterminate
                | Pseudo::PlaceholderShown
                | Pseudo::Required
                | Pseudo::Optional
                | Pseudo::ReadOnly
                | Pseudo::ReadWrite
                | Pseudo::Valid
                | Pseudo::Invalid
                | Pseudo::UserValid
                | Pseudo::UserInvalid
                | Pseudo::InRange
                | Pseudo::OutOfRange
                | Pseudo::Default
                | Pseudo::Modal
                | Pseudo::Open => {
                    let rel = if matches!(p, Pseudo::Valid | Pseudo::Invalid | Pseudo::Indeterminate | Pseudo::Default) { rel | R_HAS } else { rel };
                    for a in ["value", "checked", "placeholder", "required", "readonly", "disabled", "type", "min", "max", "selected", "data-rh-indeterminate", "data-rh-custom-validity", "data-rh-user-validity", "open", "contenteditable"] {
                        // (A disabled fieldset bars the controls in it from
                        // validation and makes them read-only.)
                        let rel = if a == "disabled" { rel | R_DESC } else { rel };
                        add_attr_dep(&mut self.attrs, a, rel, subject);
                    }
                }
                Pseudo::PopoverOpen => add_attr_dep(&mut self.attrs, "popover", rel, subject),
                Pseudo::State(_) => add_attr_dep(&mut self.attrs, rabbithole_css::selector::STATES_ATTR, rel, subject),
                Pseudo::ActiveViewTransition | Pseudo::ActiveViewTransitionType(_) => {
                    add_attr_dep(&mut self.attrs, rabbithole_dom::VIEW_TRANSITION_ATTR, rel, subject)
                }
                Pseudo::Checked => {
                    add_attr_dep(&mut self.attrs, "checked", rel, subject);
                    add_attr_dep(&mut self.attrs, "selected", rel, subject);
                }
                // `:heading()` levels follow `headingoffset` / `headingreset`
                // of the element and its ancestors.
                Pseudo::Heading(_) => {
                    add_attr_dep(&mut self.attrs, "headingoffset", rel | R_DESC, None);
                    add_attr_dep(&mut self.attrs, "headingreset", rel | R_DESC, None);
                }
                // `:lang()` looks at the nearest ancestor with `lang`.
                Pseudo::Lang(_) => {
                    add_attr_dep(&mut self.attrs, "lang", rel | R_DESC, None);
                    add_attr_dep(&mut self.attrs, "xml:lang", rel | R_DESC, None);
                }
                // `:dir()` looks at the nearest ancestor with `dir`, and at
                // the text of `dir=auto` elements.
                Pseudo::Dir(_) => {
                    add_attr_dep(&mut self.attrs, "dir", rel | R_DESC, None);
                    self.dir_auto |= rel | R_DESC;
                }
                Pseudo::Not(list) | Pseudo::Is(list) | Pseudo::Where(list) => {
                    for s in list {
                        self.add_selector(s, rel, in_has, &nested_same);
                    }
                }
                Pseudo::Nesting(list) => {
                    for s in list.iter() { self.add_selector(s, rel, in_has, &nested_same); }
                }
                Pseudo::Has(list) => {
                    self.has_has = true;
                    // (In `.a:not(:has(..))` the enclosing compound has it.)
                    match std::iter::once(c).chain(same).find(|c| Feature::of(c).is_some()).and_then(|c| CompoundNames::of(c).pop()) {
                        Some(n) => {
                            if !self.has_subjects.contains(&n) {
                                self.has_subjects.push(n);
                            }
                        }
                        // (The root is above every change: it is always asked.)
                        None if c.pseudos.contains(&Pseudo::Root) => {}
                        None if above.is_empty() => self.has_subjects_all = true,
                        None => {
                            for a in &above {
                                if !self.has_subjects_below.contains(a) {
                                    self.has_subjects_below.push(a.clone());
                                }
                            }
                        }
                    }
                    self.has_outer |= rel;
                    let side = list.iter().any(|(comb, _)| matches!(comb, Combinator::NextSibling | Combinator::SubsequentSibling));
                    self.has_sib |= side;
                    self.has_adjacent |= list.iter().any(|(comb, _)| *comb == Combinator::NextSibling);
                    if rel & !R_SELF != 0 && !in_has {
                        // The compound without its `:has()` (and without a
                        // pseudo-element, which the subject check ignores).
                        let mut rest = same.to_vec();
                        if !c.attrs.is_empty() || c.pseudos.iter().any(|p| !matches!(p, Pseudo::Has(_))) {
                            rest.push(Compound {
                                pseudos: c.pseudos.iter().filter(|p| !matches!(p, Pseudo::Has(_))).cloned().collect(),
                                pseudo_element: None,
                                ..c.clone()
                            });
                        }
                        self.has_rules.push(HasRule {
                            tag: c.tag.clone(),
                            id: c.id.clone(),
                            classes: c.classes.clone(),
                            rest,
                            above: above.clone(),
                            list: list.clone(),
                            down: list.iter().any(|(comb, _)| matches!(comb, Combinator::Descendant | Combinator::Child)),
                            side,
                            rel,
                            dep: {
                                let mut d = Dep::default();
                                d.add(rel & !R_HAS, self.subject.as_ref());
                                d
                            },
                        });
                    }
                    for (_, s) in list {
                        self.add_selector_unscoped(s, R_HAS, true, &[]);
                    }
                }
                Pseudo::Host(list) | Pseudo::HostContext(list) | Pseudo::Slotted(list) => {
                    for s in list {
                        self.add_selector_unscoped(s, rel | R_DESC, in_has, &[]);
                    }
                }
                _ => {}
            }
        }
    }
}

fn add_attr_dep(attrs: &mut HashMap<String, Dep>, name: &str, rel: u8, subject: Option<&Feature>) {
    attrs.entry(name.into()).or_default().add(rel, subject);
}

/// The nearest inclusive ancestor whose direction comes from its content
/// (`dir=auto`, `bdi`), stopping at an explicit `dir`.
fn auto_dir_ancestor(doc: &Document, mut node: NodeId) -> Option<NodeId> {
    loop {
        if let Some(el) = doc.element(node) {
            match el.attr("dir").map(|d| d.trim().to_ascii_lowercase()).as_deref() {
                Some("auto") => return Some(node),
                Some("ltr") | Some("rtl") => return None,
                _ if el.tag == "bdi" => return Some(node),
                _ => {}
            }
        }
        node = doc.parent(node)?;
    }
}

/// Compounds containing a dynamic pseudo-class, keyed by their tag / id /
/// classes (attributes and other pseudo-classes are ignored, which only
/// over-approximates).
#[derive(Default, Debug)]
struct StateDeps {
    deps: HashMap<(Option<std::sync::Arc<str>>, Option<Box<str>>, Box<[std::sync::Arc<str>]>), Dep>,
    /// Those of compounds without id or class whose selector asks one of
    /// these features of an ancestor (`.menu > :hover ~ *`).
    below: Vec<(Vec<Above>, Option<std::sync::Arc<str>>, Dep)>,
}

/// Dependencies of compounds, found by the most selective of their id,
/// first class and tag. Like [`StateDeps`] they answer for a superset of the
/// elements a compound can match (names compare without case, attributes and
/// pseudo-classes are ignored).
#[derive(Default, Debug)]
struct CompoundDeps {
    /// Compounds without tag, id or class.
    any: Dep,
    by_key: HashMap<String, Vec<KeyedDep>>,
    /// Every relation recorded.
    rel: u8,
}

#[derive(Debug)]
struct KeyedDep {
    tag: Option<std::sync::Arc<str>>,
    id: Option<Box<str>>,
    classes: Box<[std::sync::Arc<str>]>,
    /// The element must have a child that is one of these (none: whatever its children).
    child: Vec<CompoundNames>,
    dep: Dep,
}

impl CompoundDeps {
    fn add(&mut self, c: &Compound, rel: u8, subject: Option<&Feature>, child: &[CompoundNames]) {
        self.rel |= rel;
        let tag = c.tag.clone().filter(|t| &**t != "*");
        let key = if let Some(id) = &c.id {
            format!("#{}", id.to_ascii_lowercase())
        } else if let Some(cls) = c.classes.last() {
            format!(".{}", cls.to_ascii_lowercase())
        } else if let Some(t) = &tag {
            t.to_ascii_lowercase()
        } else if child.is_empty() {
            self.any.add(rel, subject);
            return;
        } else {
            String::new()
        };
        let list = self.by_key.entry(key).or_default();
        match list.iter_mut().find(|k| k.tag == tag && k.id == c.id && k.classes == c.classes && k.child == child) {
            Some(k) => k.dep.add(rel, subject),
            None => {
                let mut dep = Dep::default();
                dep.add(rel, subject);
                list.push(KeyedDep { tag, id: c.id.clone(), classes: c.classes.clone(), child: child.to_vec(), dep });
            }
        }
    }

    /// Merge into `out` the dependencies of the compounds `node` may match.
    fn collect(&self, doc: &Document, node: NodeId, out: &mut Dep) {
        let Some(el) = doc.element(node) else { return };
        if self.rel == 0 {
            return;
        }
        out.merge(&self.any);
        if self.by_key.is_empty() {
            return;
        }
        let classes: Vec<&str> = el.attr("class").map(|c| c.split_ascii_whitespace().collect()).unwrap_or_default();
        let mut look = |key: &str| {
            for k in self.by_key.get(key).into_iter().flatten() {
                if k.tag.as_ref().is_none_or(|t| t.eq_ignore_ascii_case(&el.tag))
                    && k.id.as_ref().is_none_or(|i| el.id().is_some_and(|v| v.eq_ignore_ascii_case(i)))
                    && k.classes.iter().all(|c| classes.iter().any(|h| h.eq_ignore_ascii_case(c)))
                    && has_child(doc, node, &k.child)
                {
                    out.merge(&k.dep);
                }
            }
        };
        look("");
        look(&el.tag.to_ascii_lowercase());
        if let Some(id) = el.id() {
            look(&format!("#{}", id.to_ascii_lowercase()));
        }
        for c in &classes {
            look(&format!(".{}", c.to_ascii_lowercase()));
        }
    }
}

/// Is a child of `node` one of `names`? (Yes when there are none.)
///
/// Asked, like [`Above`], after the changes: a child that was one is a change
/// of its own.
fn has_child(doc: &Document, node: NodeId, names: &[CompoundNames]) -> bool {
    names.is_empty() || doc.child_elements(node).any(|k| doc.element(k).is_some_and(|el| names.iter().any(|n| n.match_el(el))))
}

/// Compounds whose match depends on the siblings of the element, by what
/// can flip them when a sibling is inserted or removed.
#[derive(Default, Debug)]
struct StructuralDeps {
    /// `:first-child` / `:only-child`: an insertion flips the next element
    /// sibling at most.
    first: CompoundDeps,
    /// `:last-child` / `:only-child`: the previous element sibling.
    last: CompoundDeps,
    /// `:nth-child()`: every following sibling.
    nth_fwd: CompoundDeps,
    /// `:nth-last-child()`: every preceding sibling.
    nth_back: CompoundDeps,
    /// `:nth-of-type()`, `:first-of-type`, `:only-of-type`: the following
    /// siblings of the same type.
    type_fwd: CompoundDeps,
    /// `:nth-last-of-type()`, `:last-of-type`, `:only-of-type`: the
    /// preceding siblings of the same type.
    type_back: CompoundDeps,
    /// Compounds right of a `+` / `~` combinator (their match changes when a
    /// previous sibling is inserted or removed, or flips itself).
    follow: CompoundDeps,
    /// The dependencies of compounds without id or class whose selector asks
    /// a feature of an ancestor (`.list > :last-child`), by that feature.
    /// (An attribute: under the empty key.)
    below: HashMap<String, Vec<BelowDep>>,
}

/// The lists of [`StructuralDeps`].
#[derive(Debug, Clone, Copy, PartialEq)]
enum Sibling {
    First,
    Last,
    NthFwd,
    NthBack,
    TypeFwd,
    TypeBack,
    Follow,
}

#[derive(Debug)]
struct BelowDep {
    above: Above,
    /// See [`KeyedDep::child`].
    child: Vec<CompoundNames>,
    kind: Sibling,
    tag: Option<std::sync::Arc<str>>,
    dep: Dep,
}

impl StructuralDeps {
    #[allow(clippy::too_many_arguments)]
    fn add(&mut self, kind: Sibling, c: &Compound, rel: u8, subject: Option<&Feature>, above: &[Above], child: &[CompoundNames]) {
        let list = match kind {
            Sibling::First => &mut self.first,
            Sibling::Last => &mut self.last,
            Sibling::NthFwd => &mut self.nth_fwd,
            Sibling::NthBack => &mut self.nth_back,
            Sibling::TypeFwd => &mut self.type_fwd,
            Sibling::TypeBack => &mut self.type_back,
            Sibling::Follow => &mut self.follow,
        };
        if above.is_empty() || c.id.is_some() || !c.classes.is_empty() {
            list.add(c, rel, subject, child);
            return;
        }
        list.rel |= rel;
        let tag = c.tag.clone().filter(|t| &**t != "*");
        for a in above {
            let key = match &a.names.feature {
                Feature::Id(id) => format!("#{}", id.to_ascii_lowercase()),
                Feature::Class(c) => format!(".{}", c.to_ascii_lowercase()),
                Feature::Tag(t) => t.to_ascii_lowercase(),
                _ => String::new(),
            };
            let list = self.below.entry(key).or_default();
            match list.iter_mut().find(|k| k.kind == kind && k.tag == tag && k.above == *a && k.child == child) {
                Some(k) => k.dep.add(rel, subject),
                None => {
                    let mut dep = Dep::default();
                    dep.add(rel, subject);
                    list.push(BelowDep { above: a.clone(), child: child.to_vec(), kind, tag: tag.clone(), dep });
                }
            }
        }
    }

    /// The dependencies that hold for the children of `parent`.
    fn below(&self, doc: &Document, parent: NodeId) -> Vec<&BelowDep> {
        let mut out = Vec::new();
        if self.below.is_empty() {
            return out;
        }
        let mut cur = Some(parent);
        while let Some(p) = cur {
            cur = doc.parent(p);
            let Some(el) = doc.element(p) else { continue };
            let mut look = |key: &str| {
                for k in self.below.get(key).into_iter().flatten() {
                    if (p == parent || !k.above.direct) && k.above.is(el) && !out.iter().any(|o| std::ptr::eq(*o, k)) {
                        out.push(k);
                    }
                }
            };
            look("");
            look(&el.tag.to_ascii_lowercase());
            if let Some(id) = el.id() {
                look(&format!("#{}", id.to_ascii_lowercase()));
            }
            for c in el.attr("class").unwrap_or("").split_ascii_whitespace() {
                look(&format!(".{}", c.to_ascii_lowercase()));
            }
        }
        out
    }

    /// Merge into `out` what the compounds of `kind` that `node` may match
    /// relate to (`below`: see [`StructuralDeps::below`]).
    fn collect(&self, kind: Sibling, doc: &Document, node: NodeId, below: &[&BelowDep], out: &mut Dep) {
        let Some(el) = doc.element(node) else { return };
        match kind {
            Sibling::First => &self.first,
            Sibling::Last => &self.last,
            Sibling::NthFwd => &self.nth_fwd,
            Sibling::NthBack => &self.nth_back,
            Sibling::TypeFwd => &self.type_fwd,
            Sibling::TypeBack => &self.type_back,
            Sibling::Follow => &self.follow,
        }
        .collect(doc, node, out);
        for k in below.iter().filter(|k| k.kind == kind && k.tag.as_ref().is_none_or(|t| t.eq_ignore_ascii_case(&el.tag)) && has_child(doc, node, &k.child)) {
            out.merge(&k.dep);
        }
    }

    fn rel(&self) -> u8 {
        self.first.rel | self.last.rel | self.back_rel() | self.nth_fwd.rel | self.type_fwd.rel | self.follow.rel
    }

    fn back_rel(&self) -> u8 {
        self.last.rel | self.nth_back.rel | self.type_back.rel
    }
}

/// How a change of a feature (class, attribute, dynamic state) of an
/// element restyles it and the elements related to it.
#[derive(Default, Debug, Clone)]
struct Dep {
    rel: u8,
    /// Descendants (`R_DESC`) / following siblings and their subtrees
    /// (`R_SIB`) with one of `desc` / `sib` are restyled; all of them when
    /// the flag is set (a selector's subject feature is unknown).
    desc_all: bool,
    sib_all: bool,
    desc: Vec<Feature>,
    sib: Vec<Feature>,
    /// Relations of compounds inside `:has()` arguments (kept apart: see
    /// [`Marks::apply_has`]).
    has_rel: u8,
}

fn add_feature(v: &mut Vec<Feature>, f: &Feature) {
    if !v.contains(f) {
        v.push(f.clone());
    }
}

impl Dep {
    /// A selector relating with `rel`, whose subject has `subject`.
    fn add(&mut self, rel: u8, subject: Option<&Feature>) {
        if rel & R_HAS != 0 {
            self.has_rel |= rel;
            return;
        }
        self.rel |= rel;
        match subject {
            Some(f) => {
                if rel & R_DESC != 0 {
                    add_feature(&mut self.desc, f);
                }
                if rel & R_SIB != 0 {
                    add_feature(&mut self.sib, f);
                }
            }
            None => {
                self.desc_all |= rel & R_DESC != 0;
                self.sib_all |= rel & R_SIB != 0;
            }
        }
    }

    fn merge(&mut self, o: &Dep) {
        self.rel |= o.rel;
        self.has_rel |= o.has_rel;
        self.desc_all |= o.desc_all;
        self.sib_all |= o.sib_all;
        for f in &o.desc {
            add_feature(&mut self.desc, f);
        }
        for f in &o.sib {
            add_feature(&mut self.sib, f);
        }
    }
}

impl StateDeps {
    fn add(&mut self, c: &Compound, rel: u8, subject: Option<&Feature>, above: &[Above]) {
        let tag = c.tag.clone().filter(|t| &**t != "*");
        if !above.is_empty() && c.id.is_none() && c.classes.is_empty() {
            match self.below.iter_mut().find(|(a, t, _)| a[..] == *above && *t == tag) {
                Some((_, _, dep)) => dep.add(rel, subject),
                None => {
                    let mut dep = Dep::default();
                    dep.add(rel, subject);
                    self.below.push((above.to_vec(), tag, dep));
                }
            }
            return;
        }
        self.deps.entry((tag, c.id.clone(), c.classes.clone())).or_default().add(rel, subject);
    }

    fn is_empty(&self) -> bool {
        self.deps.is_empty() && self.below.is_empty()
    }

    /// The compounds `node` may match that restyle whole subtrees (for
    /// `RH_DEBUG_INCREMENTAL`).
    fn explain_all(&self, doc: &Document, node: NodeId) -> Vec<String> {
        let Some(el) = doc.element(node) else { return Vec::new() };
        self.deps
            .iter()
            .filter(|((tag, id, classes), d)| {
                (d.desc_all || d.sib_all) && !tag.as_ref().is_some_and(|t| **t != *el.tag) && !id.as_ref().is_some_and(|i| el.id() != Some(&**i)) && classes.iter().all(|c| el.has_class(c))
            })
            .map(|((tag, id, classes), d)| format!("{}{}{} (desc_all {}, sib_all {})", tag.as_deref().unwrap_or("*"), id.as_ref().map(|i| format!("#{i}")).unwrap_or_default(), classes.iter().map(|c| format!(".{c}")).collect::<String>(), d.desc_all, d.sib_all))
            .collect()
    }

    /// Combined dependency of the compounds `node` may match.
    fn relation(&self, doc: &Document, node: NodeId) -> Dep {
        let mut out = Dep::default();
        let Some(el) = doc.element(node) else { return out };
        for ((tag, id, classes), d) in &self.deps {
            if tag.as_ref().is_some_and(|t| **t != *el.tag) || id.as_ref().is_some_and(|i| el.id() != Some(&**i)) {
                continue;
            }
            if classes.iter().all(|c| el.has_class(c)) {
                out.merge(d);
            }
        }
        for (above, tag, d) in &self.below {
            if tag.as_ref().is_none_or(|t| **t == *el.tag) && above.iter().any(|a| a.holds(doc, node)) {
                out.merge(d);
            }
        }
        out
    }
}

/// Per-element restyle flags.
const N_SELF: u8 = 1;
const N_SUBTREE: u8 = 2;
/// Some descendant has flags (the walk must go through this element).
const N_DESC: u8 = 4;

struct Marks<'d> {
    doc: &'d Document,
    need: &'d mut Vec<u8>,
    /// The document has shadow trees: marks propagate along the flat tree
    /// (the tree styles are inherited through).
    shadow: bool,
    global: bool,
    /// `:has()` subjects relate to other elements: any `:has()` change is
    /// global.
    has_global: bool,
    /// Why `global` was set (for `RH_DEBUG_INCREMENTAL`).
    why: &'static str,
    has_rules: &'d [HasRule],
    has_sib: bool,
    /// Last known result of each `has_rules` entry per subject.
    has_cache: &'d mut HashMap<(NodeId, u32), bool>,
    state: &'d MatchState,
    /// `:has()` re-evaluations left before falling back to a full restyle.
    has_budget: u32,
    /// Elements [`Marks::has_scope`] went up from or through, and those it asked as preceding
    /// siblings (the ones before them were asked, too).
    has_asked: (HashSet<NodeId>, HashSet<NodeId>),
    /// Elements [`Marks::has_subject`] asked (and whether as siblings): several changes lead to
    /// the same ones, and within a pass the answer is the same.
    has_answered: HashSet<(NodeId, bool)>,
    /// Subtrees whose `:has()` subjects are restyled without their cached
    /// results being re-evaluated: (root, root itself included). Their
    /// entries are dropped once marking is done ([`Marks::drop_stale_has`]).
    has_stale: Vec<(NodeId, bool)>,
    /// Features of every possible `:has()` subject (none: unknown).
    has_subjects: Option<&'d [CompoundNames]>,
    has_subjects_below: &'d [Above],
    /// Subtrees where an element matching a non-last compound of a `:has()`
    /// argument changed: their `:has()` subjects are checked (see
    /// [`Marks::check_has_subtrees`]).
    has_subtrees: Vec<NodeId>,
    /// `:has()` results that flipped: (subject, index in `has_rules`).
    has_flips: Vec<(NodeId, usize)>,
    /// The children that are where they are since the last pass.
    has_come: HashSet<NodeId>,
}

impl Marks<'_> {
    /// Forget the cached `:has()` results of subjects inside the subtrees
    /// recorded in `has_stale`. Results of other subjects stay known: a
    /// change can only flip the subjects that `has_scope` re-evaluates
    /// (inclusive ancestors and their preceding siblings) or those inside
    /// the marked subtrees. (Clearing every entry made the next
    /// re-evaluation of the root's or body's `:has()` look like a flip,
    /// restyling the whole document.)
    fn drop_stale_has(&mut self) {
        if self.has_stale.is_empty() || self.has_cache.is_empty() {
            return;
        }
        let roots: HashMap<NodeId, bool> = self.has_stale.drain(..).fold(HashMap::new(), |mut m, (n, incl)| {
            *m.entry(n).or_insert(false) |= incl;
            m
        });
        let doc = self.doc;
        let shadow = self.shadow;
        let up = |n: NodeId| if shadow { doc.flat_parent(n) } else { doc.parent(n) };
        // Memo per subject: entries share subjects across rules.
        let mut inside: HashMap<NodeId, bool> = HashMap::new();
        self.has_cache.retain(|&(n, _), _| {
            let v = *inside.entry(n).or_insert_with(|| {
                if roots.get(&n) == Some(&true) {
                    return true;
                }
                let mut cur = up(n);
                while let Some(p) = cur {
                    if roots.contains_key(&p) {
                        return true;
                    }
                    cur = up(p);
                }
                false
            });
            !v
        });
    }

    /// The element `node` inherits its style from (flat tree parent).
    fn up(&self, node: NodeId) -> Option<NodeId> {
        if self.shadow {
            self.doc.flat_parent(node)
        } else {
            self.doc.parent(node)
        }
    }

    fn mark(&mut self, node: NodeId, flag: u8) {
        if node >= self.need.len() || self.doc.element(node).is_none() || (self.shadow && self.doc.is_shadow_root(node)) {
            return;
        }
        self.need[node] |= flag;
        let mut cur = self.up(node);
        while let Some(p) = cur {
            if self.need[p] & N_DESC != 0 {
                break;
            }
            self.need[p] |= N_DESC;
            cur = self.up(p);
        }
    }

    fn apply(&mut self, node: NodeId, rel: u8) {
        if rel & R_HAS != 0 && rel & (R_DESC | R_SIB) != 0 {
            // A compound of a `:has()` argument other than its last one
            // matches elements outside the subjects' subtrees: subjects
            // that are not candidates below may have flipped. Their own
            // and related elements are restyled by the marks below; their
            // cached results are no longer known.
            if rel & R_DESC != 0 {
                self.has_stale.push((node, true));
            }
            if rel & R_SIB != 0 {
                if let Some(p) = self.doc.parent(node) {
                    // (The following siblings' subtrees: the parent's
                    // subtree without the parent, a superset.)
                    self.has_stale.push((p, false));
                }
            }
        }
        if rel & R_GLOBAL != 0 {
            self.global = true;

            self.why = "selector relation (R_GLOBAL)";
        }
        if rel & R_HAS != 0 {
            self.has_scope(node);
        }
        if rel & R_SELF != 0 {
            self.mark(node, N_SELF);
        }
        if rel & R_DESC != 0 {
            self.mark(node, N_SUBTREE);
        }
        if rel & R_SIB != 0 {
            let mut cur = self.doc.next_sibling(node);
            while let Some(s) = cur {
                self.mark(s, N_SUBTREE);
                cur = self.doc.next_sibling(s);
            }
        }
    }

    /// [`Marks::apply`] for relations of compounds inside `:has()`
    /// arguments only: a non-last compound matching below `node` can only
    /// flip the `:has()` of subjects in its subtree (besides the ancestors
    /// `has_scope` checks), so those are checked instead of restyling the
    /// whole subtree when every `:has()` compound has a feature.
    fn apply_has(&mut self, node: NodeId, rel: u8) {
        if self.has_sib && rel & R_SIB != 0 {
            // A nested sibling selector can make the mutation target itself
            // the subject, as in `.a:has(~ :is(.b ~ .c))` when it gains .b.
            self.has_subject(node, true);
        }
        if rel & R_DESC != 0 && rel & R_HAS != 0 && rel & R_GLOBAL == 0 && self.has_subjects.is_some() {
            self.has_stale.push((node, true));
            self.has_subtrees.push(node);
            self.apply(node, rel & !R_DESC);
            return;
        }
        self.apply(node, rel);
    }

    /// Check the possible `:has()` subjects (elements with a feature of a
    /// compound carrying `:has()`) in the subtrees queued in
    /// `has_subtrees`: they are restyled, and where a `:has()` relating to
    /// other elements flipped, those are as well.
    fn check_has_subtrees(&mut self) {
        let roots = std::mem::take(&mut self.has_subtrees);
        let Some(feats) = self.has_subjects else { return };
        let doc = self.doc;
        let mut seen: HashSet<NodeId> = HashSet::new();
        let mut found: Vec<NodeId> = Vec::new();
        for root in roots {
            if !doc.is_connected(root) || !seen.insert(root) {
                continue;
            }
            let all = if self.shadow { doc.shadow_including_descendants(root) } else { doc.descendants(root).collect() };
            for &n in &all[1..] {
                if let Some(el) = doc.element(n) {
                    if feats.iter().any(|n| n.match_el(el)) {
                        found.push(n);
                    }
                }
            }
            for a in self.has_subjects_below {
                if a.holds(doc, root) && !a.direct {
                    found.extend(&all[1..]);
                    continue;
                }
                for &n in all.iter().filter(|&&n| doc.element(n).is_some_and(|el| a.is(el))) {
                    if a.direct {
                        found.extend(doc.child_elements(n));
                    } else {
                        found.extend(doc.descendants(n).skip(1));
                    }
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        for n in found {
            if self.global {
                return;
            }
            self.has_subject(n, false);
            if self.has_sib {
                self.has_subject(n, true);
            }
        }
    }

    /// The dynamic state of `node` (`:hover`, ...) flipped and it may match
    /// compounds with dependency `dep`. Descendants / sibling subtrees
    /// restricted to features are queued in `scoped` (see
    /// [`Marks::mark_scoped`]).
    fn apply_state(&mut self, node: NodeId, dep: &Dep, scoped: &mut HashMap<NodeId, Vec<Feature>>) {
        if dep.has_rel != 0 {
            self.apply_has(node, dep.has_rel);
        }
        let rel = dep.rel;
        if rel & R_GLOBAL != 0 {
            self.apply(node, rel);
            return;
        }
        if rel & R_SELF != 0 {
            self.mark(node, N_SELF);
        }
        let queue = |root: NodeId, features: &[Feature], scoped: &mut HashMap<NodeId, Vec<Feature>>| {
            let v = scoped.entry(root).or_default();
            for f in features {
                add_feature(v, f);
            }
        };
        if rel & R_DESC != 0 {
            if dep.desc_all {
                self.mark(node, N_SUBTREE);
            } else if !dep.desc.is_empty() {
                queue(node, &dep.desc, scoped);
            }
        }
        if rel & R_SIB != 0 {
            let mut cur = self.doc.next_sibling(node);
            while let Some(s) = cur {
                if dep.sib_all {
                    self.mark(s, N_SUBTREE);
                } else if !dep.sib.is_empty() && self.doc.element(s).is_some() {
                    queue(s, &dep.sib, scoped);
                }
                cur = self.doc.next_sibling(s);
            }
        }
    }

    /// Restyle the elements with one of the features listed for a subtree
    /// root that is an inclusive ancestor of them (one walk per outermost
    /// root; shadow trees included).
    fn mark_scoped(&mut self, scoped: &HashMap<NodeId, Vec<Feature>>) {
        if scoped.is_empty() {
            return;
        }
        let doc = self.doc;
        let up = |n: NodeId| if self.shadow { doc.parent(n).or_else(|| doc.shadow_host(n)) } else { doc.parent(n) };
        let mut found: Vec<(NodeId, u8)> = Vec::new();
        for &root in scoped.keys() {
            if !doc.is_connected(root) {
                continue;
            }
            let mut cur = up(root);
            let mut nested = false;
            while let Some(p) = cur {
                if scoped.contains_key(&p) {
                    nested = true;
                    break;
                }
                cur = up(p);
            }
            if nested {
                continue;
            }
            // (node, active features before it)
            let mut active: Vec<&Feature> = Vec::new();
            let mut stack: Vec<(NodeId, usize)> = vec![(root, 0)];
            while let Some((n, len)) = stack.pop() {
                active.truncate(len);
                if let Some(fs) = scoped.get(&n) {
                    active.extend(fs.iter());
                }
                if let Some(el) = doc.element(n) {
                    let mut flag = 0;
                    for f in &active {
                        let own = if matches!(f, Feature::Below(_)) { N_SUBTREE } else { N_SELF };
                        if flag & own == 0 && f.matches(el) {
                            flag |= own;
                        }
                    }
                    if flag != 0 {
                        found.push((n, flag));
                    }
                }
                let len = active.len();
                if self.shadow {
                    if let Some(r) = doc.shadow_root(n) {
                        stack.push((r, len));
                    }
                }
                let kids: Vec<NodeId> = doc.children(n).collect();
                for &k in kids.iter().rev() {
                    stack.push((k, len));
                }
            }
        }
        if debug_enabled() && found.len() > 200 {
            let roots: Vec<String> = scoped.iter().map(|(n, fs)| format!("<{}> {:?}", doc.tag(*n).unwrap_or("?"), fs)).take(6).collect();
            eprintln!("[incr] {} elements restyled for features: {roots:?}", found.len());
        }
        for (n, flag) in found {
            self.mark(n, flag);
        }
    }

    /// A `:has()` argument may have changed at `node`: restyle the possible
    /// subjects (its inclusive ancestors and, for arguments starting with a
    /// sibling combinator, their preceding siblings). Where a `:has()` whose
    /// compound relates to other elements flipped, restyle those as well.
    fn has_scope(&mut self, node: NodeId) {
        // (The children of a shadow root changed: see below.)
        let mut cur = if self.doc.is_shadow_root(node) { self.doc.shadow_host(node) } else { Some(node) };
        while let Some(a) = cur {
            // Asked from here for another change of this pass: the document is the same, and so
            // are all the answers from here up.
            if !self.has_asked.0.insert(a) {
                return;
            }
            self.has_subject(a, false);
            if self.has_sib {
                let mut sib = self.doc.prev_sibling(a);
                while let Some(s) = sib.filter(|&s| self.has_asked.1.insert(s)) {
                    self.has_subject(s, true);
                    sib = self.doc.prev_sibling(s);
                }
            }
            if self.global {
                return;
            }
            // (A shadow host's `:host:has()` looks into its shadow tree.)
            cur = self.doc.parent(a).and_then(|p| if self.doc.is_shadow_root(p) { self.doc.shadow_host(p) } else { Some(p) });
        }
    }

    fn has_subject(&mut self, a: NodeId, sibling: bool) {
        if self.doc.element(a).is_none() {
            return;
        }
        self.mark(a, N_SELF);
        if !self.has_global || self.global || !self.has_answered.insert((a, sibling)) {
            return;
        }
        let rules = self.has_rules;
        for (i, rule) in rules.iter().enumerate() {
            if !(if sibling { rule.side } else { rule.down }) {
                continue;
            }
            if !rule.prefilter(self.doc, a, self.state) {
                // Not evaluated now: a cached result would go stale.
                self.has_cache.remove(&(a, i as u32));
                continue;
            }
            if self.has_budget == 0 {
                self.global = true;
                self.why = "`:has()` re-evaluation budget";
                return;
            }
            self.has_budget -= 1;
            let now = rabbithole_css::selector::has_list_matches(&rule.list, self.doc, a, self.state);
            let before = self.has_cache.insert((a, i as u32), now);
            if before != Some(now) && rule.rel & (R_DESC | R_SIB) != 0 && debug_enabled() {
                eprintln!("[incr] :has() rule {i} on <{}> {before:?} -> {now} (rel {:#x}, tag {:?} id {:?} classes {:?})", self.doc.tag(a).unwrap_or("?"), rule.rel, rule.tag, rule.id, rule.classes);
            }
            // (Nothing around an element that came with this change was styled
            // by an answer it had here before.)
            if before != Some(now) && (now || before.is_some() || !self.has_come.contains(&a)) {
                // (Restyled once marking is done, with the subject features.)
                self.has_flips.push((a, i));
            }
        }
    }

    /// `child` was inserted (once, and nothing else happened to it): restyle
    /// what the match of its siblings can change.
    fn sibling_inserted(&mut self, parent: NodeId, child: NodeId, sd: &StructuralDeps, scoped: &mut HashMap<NodeId, Vec<Feature>>) {
        let doc = self.doc;
        let Some(tag) = doc.element(child).map(|e| e.tag.as_str()) else { return };
        let below = sd.below(doc, parent);
        let mut has = 0;
        if sd.first.rel | sd.nth_fwd.rel | sd.type_fwd.rel | sd.follow.rel != 0 {
            let mut nearest = true;
            let mut cur = doc.next_sibling(child);
            while let Some(s) = cur {
                cur = doc.next_sibling(s);
                let Some(el) = doc.element(s) else { continue };
                let mut dep = Dep::default();
                if nearest {
                    sd.collect(Sibling::First, doc, s, &below, &mut dep);
                }
                sd.collect(Sibling::NthFwd, doc, s, &below, &mut dep);
                if el.tag.eq_ignore_ascii_case(tag) {
                    sd.collect(Sibling::TypeFwd, doc, s, &below, &mut dep);
                }
                sd.collect(Sibling::Follow, doc, s, &below, &mut dep);
                nearest = false;
                has |= self.apply_structural(s, &dep, scoped);
                if sd.nth_fwd.rel | sd.type_fwd.rel | sd.follow.rel == 0 {
                    break;
                }
            }
        }
        if sd.back_rel() != 0 {
            // The farthest preceding sibling that flips for a compound left
            // of a `+` / `~`: those after it may match differently too.
            let mut relates: Option<NodeId> = None;
            let mut nearest = true;
            let mut cur = doc.prev_sibling(child);
            while let Some(s) = cur {
                cur = doc.prev_sibling(s);
                let Some(el) = doc.element(s) else { continue };
                let mut dep = Dep::default();
                if nearest {
                    sd.collect(Sibling::Last, doc, s, &below, &mut dep);
                }
                sd.collect(Sibling::NthBack, doc, s, &below, &mut dep);
                if el.tag.eq_ignore_ascii_case(tag) {
                    sd.collect(Sibling::TypeBack, doc, s, &below, &mut dep);
                }
                nearest = false;
                if (dep.rel | dep.has_rel) & R_SIB != 0 {
                    relates = Some(s);
                }
                has |= self.apply_structural(s, &dep, scoped);
                if sd.nth_back.rel | sd.type_back.rel == 0 {
                    break;
                }
            }
            let mut cur = relates.and_then(|s| doc.next_sibling(s));
            while let Some(s) = cur.filter(|&s| s != child) {
                cur = doc.next_sibling(s);
                if doc.element(s).is_none() {
                    continue;
                }
                let mut dep = Dep::default();
                sd.collect(Sibling::Follow, doc, s, &below, &mut dep);
                has |= self.apply_structural(s, &dep, scoped);
            }
        }
        self.structural_has(parent, has);
    }

    /// The child elements of `parent` changed in some way: restyle what the
    /// structural match of any of them can change. `tags`: the types of the
    /// elements that came or went.
    fn children_changed(&mut self, parent: NodeId, tags: &[&str], sd: &StructuralDeps, scoped: &mut HashMap<NodeId, Vec<Feature>>) {
        let doc = self.doc;
        let below = sd.below(doc, parent);
        let mut has = 0;
        for k in doc.child_elements(parent) {
            let Some(el) = doc.element(k) else { continue };
            let mut dep = Dep::default();
            for kind in [Sibling::First, Sibling::Last, Sibling::NthFwd, Sibling::NthBack, Sibling::Follow] {
                sd.collect(kind, doc, k, &below, &mut dep);
            }
            if tags.iter().any(|t| el.tag.eq_ignore_ascii_case(t)) {
                sd.collect(Sibling::TypeFwd, doc, k, &below, &mut dep);
                sd.collect(Sibling::TypeBack, doc, k, &below, &mut dep);
            }
            has |= self.apply_structural(k, &dep, scoped);
        }
        self.structural_has(parent, has);
    }

    /// The structural match of `node` may have flipped for compounds with
    /// dependency `dep`. Related following siblings are not marked here:
    /// they are right of a combinator, so the sweep of the siblings finds
    /// them by [`StructuralDeps::follow`]. Returns the relations of compounds
    /// inside `:has()` arguments, for [`Marks::structural_has`].
    fn apply_structural(&mut self, node: NodeId, dep: &Dep, scoped: &mut HashMap<NodeId, Vec<Feature>>) -> u8 {
        if (dep.rel | dep.has_rel) & R_GLOBAL != 0 {
            self.global = true;
            self.why = "structural relation (R_GLOBAL)";
        }
        if dep.rel & R_SELF != 0 {
            self.mark(node, N_SELF);
        }
        if dep.rel & R_DESC != 0 {
            if dep.desc_all {
                self.mark(node, N_SUBTREE);
            } else {
                let v = scoped.entry(node).or_default();
                for f in &dep.desc {
                    add_feature(v, f);
                }
            }
        }
        dep.has_rel
    }

    /// Elements among the children of `parent` flipped for compounds inside
    /// `:has()` arguments with relation `rel`: check the possible subjects
    /// (the ancestors, the children and, for compounds that are not the last
    /// one of an argument, those below).
    fn structural_has(&mut self, parent: NodeId, rel: u8) {
        if rel & R_HAS == 0 {
            return;
        }
        self.has_scope(parent);
        let kids: Vec<NodeId> = self.doc.child_elements(parent).collect();
        for &k in &kids {
            self.has_subject(k, false);
            if self.has_sib {
                self.has_subject(k, true);
            }
        }
        if rel & (R_DESC | R_SIB) != 0 {
            self.has_stale.push((parent, false));
            if self.has_subjects.is_some() {
                self.has_subtrees.push(parent);
            } else {
                for k in kids {
                    self.mark(k, N_SUBTREE);
                }
            }
        }
    }

}

// ------------------------------------------------------------ the engine

/// One element whose computed style (or pseudo-element styles) changed.
#[derive(Debug, Clone)]
pub struct StyleChange {
    pub node: NodeId,
    pub old: Option<Rc<ComputedStyle>>,
    pub new: Option<Rc<ComputedStyle>>,
    /// `::before` / `::after` / `::marker` changed.
    pub pseudo_changed: bool,
    /// The styles the pseudo-elements that changed had before (the new ones
    /// are in the tree); `::backdrop` shares the marker slot.
    pub pseudo_old: Vec<(rabbithole_css::PseudoElement, Option<Rc<ComputedStyle>>)>,
}

/// What [`StyleEngine::update`] did.
#[derive(Debug, Default)]
pub struct RestyleOutcome {
    /// Everything was recomputed (stylesheets, media, `:has()`, log
    /// overflow...): callers should treat every node as changed.
    pub full: bool,
    /// Elements whose style changed (empty when `full`).
    pub changes: Vec<StyleChange>,
    /// Elements whose style was recomputed (for statistics).
    pub recomputed: usize,
    /// Elements whose flat-tree children changed without a mutation of
    /// their own child list (shadow root attached, slot assignment
    /// changed): their boxes must be rebuilt with their children's.
    pub flat_changed: Vec<NodeId>,
    /// Element styles before a full recomputation (empty otherwise), so
    /// callers can still tell what changed (CSS transitions).
    pub previous: Vec<Option<Rc<ComputedStyle>>>,
}

impl StyleEngine {
    /// Memory of the rule index: (rules, bytes of the index itself). `visit`
    /// sees the selector list and declaration block each rule shares with
    /// its sheet, so a caller can count them once.
    pub fn index_memory(&self, visit: &mut dyn FnMut(&std::sync::Arc<Vec<Selector>>, &std::sync::Arc<[rabbithole_css::Declaration]>)) -> (usize, usize) {
        self.index.memory(visit)
    }
}

/// Persistent style resolution state for one document.
pub struct StyleEngine {
    index: ScopeIndex,
    /// Upgraded custom elements when styles were computed (`:defined`).
    defined_seen: HashSet<NodeId>,
    /// Shadow host -> root when styles were computed.
    shadow_seen: HashMap<NodeId, NodeId>,
    /// Shadow roots whose sheets changed since the last update.
    pending_roots: Vec<NodeId>,
    /// `@keyframes` / `@font-face` must be collected again.
    aux_dirty: bool,
    /// `@font-feature-values` by lower-cased family.
    feature_values: Rc<std::collections::HashMap<String, Vec<(String, String, Vec<u32>)>>>,
    /// `@color-profile` names and URLs (for `color(--name ...)`).
    color_profiles: Rc<std::collections::HashMap<String, String>>,
    inval: InvalidationMap,
    /// Last `:has()` results per subject (see `HasRule`).
    has_cache: HashMap<(NodeId, u32), bool>,
    env: MediaEnv,
    /// The device pixel ratio the media rules were evaluated at.
    dpr: f32,
    /// The color scheme the document was styled for.
    scheme: rabbithole_css::media::ColorScheme,
    /// Custom properties per element (inherited by children).
    vars: Vec<Option<Rc<Vars>>>,
    /// Pseudo-elements with custom properties other than the element's.
    pseudo_vars: HashMap<NodeId, Vec<(rabbithole_css::PseudoElement, Rc<Vars>)>>,
    /// Inputs and result of each element's last custom-property cascade.
    vars_memo: Vec<Option<crate::cascade::VarsMemo>>,
    /// Element uses `inherit` on a non-inherited property.
    inherit_dep: Vec<bool>,
    /// The custom properties the element's declarations name.
    reads: NodeNames,
    /// Some value of the element (or of its pseudo-elements) was computed
    /// from its `sibling-index()` or `sibling-count()`.
    sibling_dep: Vec<bool>,
    /// Some element has `sibling_dep` (or had it once).
    any_sibling_dep: bool,
    need: Vec<u8>,
    decls: DeclCache,
    /// Dynamic state the current styles were computed with.
    state: MatchState,
    /// Ancestors used by the last pass. Current DOM cannot reconstruct an
    /// old :hover/:active/:focus-within chain after removal or reparenting.
    state_chains: [Vec<NodeId>; 3],
    /// Styles exist for the document (a full pass ran).
    ready: bool,
    /// Style sharing between elements with the same inputs, kept from one
    /// pass to the next: an element inserted again (a re-rendered list, a
    /// route change) gets the style an element with the same parent style
    /// and rules got before. Cleared when an input the key does not hold
    /// changes (see [`StyleEngine::reuse_share`]).
    share: ShareCache,
    /// Style sharing between the elements sampled in one animation frame
    /// (see [`StyleEngine::begin_sample_frame`]).
    sample_share: ShareCache,
    sample_frame: bool,
    /// Elements restyled by the next update whatever changed (see
    /// [`StyleEngine::restyle_elements`]).
    forced: Vec<NodeId>,
    /// Elements whose style read `sibling-index()` or `sibling-count()`, by
    /// the parent whose children were counted: restyled when those change.
    counting: HashMap<NodeId, HashSet<NodeId>>,
    /// Some style used a unit of the root's font other than `rem`.
    root_units_used: bool,
    /// Rules the document got since the last update: what they match is restyled by the next one.
    added_rules: crate::cascade::AddedRules,
    /// `@keyframes` names added or removed by the last sheet update: an
    /// element whose animations name one needs the full recomputation.
    keyframes_changed: Vec<String>,
    /// Document base URL and query containers `share` was filled with.
    share_inputs: Option<(String, std::sync::Arc<std::collections::HashMap<NodeId, rabbithole_css::container::ContainerInfo>>)>,
}

/// Entries of the style sharing cache kept between passes (a pass can add
/// many more; the next pass starts over past this).
const SHARE_KEEP: usize = 20_000;

fn state_chain(doc: &Document, node: Option<NodeId>) -> Vec<NodeId> {
    let mut chain = Vec::new();
    let mut current = node.filter(|&node| node < doc.nodes.len());
    while let Some(node) = current {
        chain.push(node);
        // Flat tree ancestors (as `:hover` / `:focus-within` match).
        if !doc.shadow_roots.is_empty() {
            if let Some(slot) = doc.assigned_slot(node) {
                current = Some(slot);
                continue;
            }
        }
        current = doc.parent(node).map(|p| if doc.shadow_roots.is_empty() { p } else { doc.shadow_host(p).unwrap_or(p) });
    }
    chain
}

/// Does `f` hold for a node in the subtree at `root`, or for one that was in it
/// and was taken out since the last restyle (`left`: the children taken out, by
/// their former parent)?
fn any_in_subtree(doc: &Document, root: NodeId, left: &HashMap<NodeId, Vec<NodeId>>, f: &mut dyn FnMut(NodeId) -> bool) -> bool {
    if left.is_empty() {
        return doc.descendants(root).any(f);
    }
    let mut roots = vec![root];
    let mut seen = HashSet::from([root]);
    while let Some(root) = roots.pop() {
        for n in doc.descendants(root) {
            if f(n) {
                return true;
            }
            roots.extend(left.get(&n).into_iter().flatten().copied().filter(|&c| seen.insert(c)));
        }
    }
    false
}

/// The elements whose `:default`, `:indeterminate`, `:valid` or `:invalid` can
/// flip because a control was inserted or removed: the submit buttons of its
/// form, the radio buttons of its group, and the forms, fieldsets and select
/// these controls are (or were) in.
fn form_state_flips(doc: &Document, log: &MutationLog, left: &HashMap<NodeId, Vec<NodeId>>) -> HashSet<NodeId> {
    let is_type = |e: &rabbithole_dom::ElementData, types: &[&str]| e.attr("type").is_some_and(|t| types.iter().any(|k| t.trim().eq_ignore_ascii_case(k)));
    let submits = |e: &rabbithole_dom::ElementData| e.tag == "button" && !is_type(e, &["button", "reset"]) || e.tag == "input" && is_type(e, &["submit", "image"]);
    let mut out = HashSet::new();
    let mut looked: HashSet<(NodeId, NodeId)> = HashSet::new();
    // Whole trees with radio groups that changed, by their names, and forms
    // whose first submit button may be another. (Forms can nest through
    // scripts: the outermost one.)
    let mut groups: HashMap<NodeId, HashSet<&str>> = HashMap::new();
    let mut forms: HashSet<NodeId> = HashSet::new();
    let owners = |from: NodeId, out: &mut HashSet<NodeId>| {
        let (mut root, mut form, mut cur) = (from, None, Some(from));
        while let Some(p) = cur {
            if matches!(doc.tag(p), Some("form" | "fieldset" | "select")) {
                out.insert(p);
                form = Some(p).filter(|&p| doc.is_element(p, "form")).or(form);
            }
            root = p;
            cur = doc.parent(p);
        }
        (root, form)
    };
    for mu in &log.entries {
        let Mutation::Children { parent, child } = mu else { continue };
        if doc.element(*child).is_none() || !doc.is_connected(*parent) || !looked.insert((*parent, *child)) {
            continue;
        }
        let (mut any, mut submit, mut names) = (false, false, HashSet::new());
        any_in_subtree(doc, *child, left, &mut |d| {
            let Some(e) = doc.element(d) else { return false };
            any |= matches!(e.tag.as_str(), "input" | "button" | "select" | "textarea" | "option");
            submit |= submits(e);
            if e.tag == "input" && is_type(e, &["radio"]) {
                names.extend(e.attr("name").filter(|n| !n.is_empty()));
            }
            false
        });
        if !any {
            continue;
        }
        let (root, form) = owners(*parent, &mut out);
        if !names.is_empty() {
            groups.entry(root).or_default().extend(names);
        }
        forms.extend(form.filter(|_| submit));
    }
    for form in forms {
        out.extend(doc.descendants(form).filter(|&d| doc.element(d).is_some_and(submits)));
    }
    for (root, names) in groups {
        let radios = doc.descendants(root).filter(|&d| {
            doc.element(d).is_some_and(|e| e.tag == "input" && is_type(e, &["radio"]) && e.attr("name").is_some_and(|n| names.contains(n)))
        });
        for radio in radios {
            owners(radio, &mut out);
            out.insert(radio);
        }
    }
    out.retain(|&e| doc.is_connected(e));
    out
}

fn state_chains(doc: &Document, state: &MatchState) -> [Vec<NodeId>; 3] {
    [state_chain(doc, state.hovered), state_chain(doc, state.active), state_chain(doc, state.focused)]
}

/// What the root element inherits from: the initial values, in the color
/// scheme of the document.
fn root_parent_style() -> Rc<ComputedStyle> {
    rabbithole_tls::thread_local! {
        // (Large, and asked for with every restyle: one for each scheme.)
        static STYLES: [Rc<ComputedStyle>; 2] = [false, true].map(|dark| {
            let mut style = ComputedStyle::initial();
            if dark {
                (style.color_scheme_dark, style.color) = (true, Color::rgb(255, 255, 255));
            }
            Rc::new(style)
        });
    }
    STYLES.with(|styles| styles[usize::from(rabbithole_css::media::color_scheme().page_dark)].clone())
}

fn env_eq(a: &MediaEnv, b: &MediaEnv) -> bool {
    a.width == b.width && a.height == b.height && a.screen == b.screen && a.scripting == b.scripting
}

/// The custom properties of an element at some moment. Two are equal when
/// nothing recomputed them in between.
#[derive(Clone)]
pub struct ElementVars(Rc<Vars>);

impl PartialEq for ElementVars {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for ElementVars {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ElementVars({:p})", self.0)
    }
}

impl ElementVars {
    /// The computed values of the properties `names`.
    pub fn values(&self, names: &[Rc<str>]) -> Vec<Option<Vec<rabbithole_css::Token>>> {
        names.iter().map(|name| crate::cascade::resolve_custom_property(name, &self.0)).collect()
    }
}

/// Parent change bits passed down the walk.
const P_ANY: u8 = 1;
const P_INH: u8 = 2;
const P_DISP: u8 = 4;
/// Its custom properties: those that name one that changed are computed again.
const P_VARS: u8 = 8;

/// What [`StyleEngine::sample_properties`] asks of the walk.
struct Sample<'a> {
    node: NodeId,
    values: Vec<rabbithole_css::Declaration>,
    apart: Option<&'a dyn Fn(&ComputedStyle) -> bool>,
    whole: bool,
}

impl StyleEngine {
    /// Custom function values can depend on measured query containers.
    pub fn has_size_query_functions(&self) -> bool {
        self.index.has_size_query_functions
    }

    /// The computed value of custom property `name` on `node` (its tokens
    /// with `var()` / `env()` substituted), as of the last pass; None when
    /// it is not set or is invalid at computed-value time.
    pub fn custom_property(&self, node: rabbithole_dom::NodeId, name: &str) -> Option<Vec<rabbithole_css::Token>> {
        let vars = self.vars.get(node)?.as_ref()?;
        crate::cascade::resolve_custom_property(name, vars)
    }

    /// (For the comparison with a full restyle.) The first of `nodes` whose custom properties, or
    /// those of its pseudo-elements, are not the ones `full` has.
    pub fn custom_properties_differ(&self, full: &StyleEngine, tree: &StyledTree, mut nodes: impl Iterator<Item = NodeId>) -> Option<NodeId> {
        nodes.find(|&n| {
            let of_pseudos = |e: &StyleEngine| e.pseudo_vars.get(&n).cloned().unwrap_or_default();
            let (a, b) = (of_pseudos(self), of_pseudos(full));
            tree.get(n).is_some() && (self.vars.get(n) != full.vars.get(n)
                || a.len() != b.len() || !a.iter().zip(&b).all(|(x, y)| x.0 == y.0 && x.1 == y.1))
        })
    }

    /// The custom properties in the computed style of an element or one of
    /// its pseudo-elements, sorted: those declared or inherited, and the
    /// registered ones with an initial value (CSSOM lists them all).
    pub fn custom_property_names(&self, node: NodeId, pseudo: Option<rabbithole_css::PseudoElement>) -> Vec<Rc<str>> {
        let vars = pseudo.and_then(|p| self.pseudo_vars.get(&node).and_then(|values| values.iter().find(|(kind, _)| *kind == p)).map(|(_, v)| v))
            .or_else(|| self.vars.get(node).and_then(Option::as_ref));
        let mut names: std::collections::BTreeSet<Rc<str>> = vars.into_iter().flat_map(|vars| {
            vars.names().into_iter().filter(|name| crate::cascade::resolve_custom_property(name, vars).is_some())
        }).collect();
        names.extend(crate::registered::active().iter().filter(|(_, r)| r.initial.is_some()).map(|(name, _)| Rc::from(&**name)));
        names.into_iter().collect()
    }

    /// `value` with its `var()` references substituted: names `lookup`
    /// knows take its value, the others the element's own custom properties.
    /// Keyframes of registered properties refer to values that animate.
    pub fn substitute_vars_with(
        &self, node: rabbithole_dom::NodeId, value: &[rabbithole_css::Token],
        lookup: &dyn Fn(&str) -> Option<Rc<[rabbithole_css::Token]>>,
    ) -> Option<Vec<rabbithole_css::Token>> {
        use rabbithole_css::Token;
        let base = self.vars.get(node).and_then(Option::clone).unwrap_or_else(Vars::empty);
        let mut vars = Vars::child_of(&base);
        let mut at = 0;
        while at + 1 < value.len() {
            if matches!(&value[at], Token::Function(f) if f.eq_ignore_ascii_case("var")) {
                let mut next = at + 1;
                while matches!(value.get(next), Some(Token::Whitespace)) { next += 1; }
                if let Some(Token::Ident(name)) = value.get(next) {
                    // Attribute data keeps its provenance only through the
                    // cascade: leave such a reference for it to resolve.
                    if base.from_attr(name) { return None; }
                    if let Some(v) = lookup(name) { vars.insert(name, v); }
                }
            }
            at += 1;
        }
        crate::cascade::substitute_vars(value, &vars, 0)
    }

    pub fn pseudo_custom_property(&self, node: NodeId, pseudo: rabbithole_css::PseudoElement, name: &str) -> Option<Vec<rabbithole_css::Token>> {
        if let Some((_, vars)) = self.pseudo_vars.get(&node).and_then(|values| values.iter().find(|(kind, _)| *kind == pseudo)) {
            return crate::cascade::resolve_custom_property(name, vars);
        }
        self.custom_property(node, name)
    }

    pub fn new(author: &[Stylesheet], env: &MediaEnv) -> StyleEngine {
        let index = ScopeIndex::build(author, env);
        let inval = InvalidationMap::build(&index);
        StyleEngine {
            index,
            defined_seen: HashSet::new(),
            shadow_seen: HashMap::new(),
            pending_roots: Vec::new(),
            aux_dirty: false,
            feature_values: Rc::new(std::collections::HashMap::new()),
            color_profiles: Rc::new(std::collections::HashMap::new()),
            inval,
            has_cache: HashMap::new(),
            env: *env,
            dpr: rabbithole_css::media::device_pixel_ratio(),
            scheme: rabbithole_css::media::color_scheme(),
            vars: Vec::new(),
            pseudo_vars: HashMap::new(),
            vars_memo: Vec::new(),
            inherit_dep: Vec::new(),
            reads: NodeNames::default(),
            sibling_dep: Vec::new(),
            any_sibling_dep: false,
            need: Vec::new(),
            decls: DeclCache::default(),
            state: MatchState::default(),
            state_chains: Default::default(),
            ready: false,
            share: ShareCache::default(),
            sample_share: ShareCache::default(),
            sample_frame: false,
            share_inputs: None,
            forced: Vec::new(),
            added_rules: Default::default(),
            keyframes_changed: Vec::new(),
            counting: HashMap::new(),
            root_units_used: false,
        }
    }

    /// Keep the style sharing cache for a pass with `opts` when it was
    /// filled with the same document base URL (relative `url()`s) and the
    /// same query containers (container-relative units); every other
    /// input of a shared style is in its key, or replaces the engine (media
    /// environment, fonts) or clears the cache (sheets, `@font-feature-
    /// values`) when it changes.
    fn reuse_share(&mut self, opts: &StyleOptions) {
        let same = self.share_inputs.as_ref().is_some_and(|(base, containers)| base == opts.document_base && std::sync::Arc::ptr_eq(containers, &opts.state.containers));
        if !same || self.share.len() > SHARE_KEEP {
            self.share.clear();
            self.share_inputs = Some((opts.document_base.to_string(), opts.state.containers.clone()));
        }
    }

    /// Does this engine match the given media environment (and the current
    /// device pixel ratio and color scheme)?
    pub fn env_matches(&self, env: &MediaEnv) -> bool {
        env_eq(&self.env, env) && self.dpr == rabbithole_css::media::device_pixel_ratio() && self.scheme == rabbithole_css::media::color_scheme()
    }

    /// Dynamic state the current styles were computed with.
    pub fn state(&self) -> &MatchState {
        &self.state
    }

    pub fn registrations(&self) -> &crate::registered::Registry {
        &self.index.registrations
    }

    /// Resolve CSS calls in a keyframe using its defining stylesheet's
    /// scope and the element's own computed custom properties.
    pub fn resolve_keyframe_functions<'a>(
        &self,
        doc: &Document,
        tree: &StyledTree,
        node: NodeId,
        scope: Option<NodeId>,
        declarations: &'a [rabbithole_css::Declaration],
    ) -> std::borrow::Cow<'a, [rabbithole_css::Declaration]> {
        if !declarations.iter().any(|decl| rabbithole_css::value_uses_custom_function(&decl.value) || crate::cascade::uses_tree_counting(&decl.value)) {
            return std::borrow::Cow::Borrowed(declarations);
        }
        let empty = Vars::empty();
        let vars = self.vars.get(node).and_then(Option::as_deref).unwrap_or(&empty);
        let source = crate::cascade::StyledSoFar { styles: &tree.styles, vars: &self.vars, overlay: None, own: None };
        std::borrow::Cow::Owned(crate::cascade::resolve_keyframe_functions(doc, node, scope, declarations, vars, &self.index, &self.env, &self.state, &source))
    }

    /// The custom properties of an element or pseudo-element as of now.
    pub fn element_vars(&self, node: NodeId, pseudo: Option<rabbithole_css::PseudoElement>) -> ElementVars {
        let of_pseudo = pseudo.and_then(|p| self.pseudo_vars.get(&node)?.iter().find(|(kind, _)| *kind == p)).map(|(_, vars)| vars.clone());
        ElementVars(of_pseudo.or_else(|| self.vars.get(node).cloned().flatten()).unwrap_or_else(Vars::empty))
    }

    /// `declarations` of a keyframe with `var()` and `env()` resolved for an
    /// element with the custom properties `vars`. `custom`: in the values of
    /// custom properties too.
    pub fn resolve_keyframe_vars(&self, doc: &Document, node: NodeId, vars: &ElementVars, declarations: &[rabbithole_css::Declaration], custom: bool) -> Vec<rabbithole_css::Declaration> {
        crate::registered::activate(&self.index.registrations);
        crate::cascade::resolve_keyframe_vars(doc, node, declarations, &vars.0, custom)
    }

    /// Does any rule use `:hover`/`:focus`/`:active`/`:target`?
    pub fn has_dynamic_rules(&self) -> bool {
        !self.inval.hover.is_empty() || !self.inval.focus.is_empty() || !self.inval.active.is_empty() || self.inval.target != 0 || self.inval.scroll_marker != 0
    }

    /// Style the whole document from scratch.
    pub fn full(&mut self, doc: &Document, author: &[Stylesheet], opts: &StyleOptions) -> StyledTree {
        let mut tree = StyledTree::empty();
        self.collect_aux(&mut tree, author, opts);
        self.shadow_seen = doc.shadow_roots.clone();
        self.pending_roots.clear();
        self.added_rules = Default::default();
        let n = doc.nodes.len();
        tree.styles = vec![None; n];
        tree.before = vec![None; n];
        tree.after = vec![None; n];
        tree.marker = vec![None; n];
        tree.first_letter = vec![None; n];
        tree.first_line = vec![None; n];
        self.vars = vec![None; n];
        self.pseudo_vars.clear();
        self.vars_memo = (0..n).map(|_| None).collect();
        self.inherit_dep = vec![false; n];
        self.reads.clear(n);
        self.sibling_dep = vec![false; n];
        self.any_sibling_dep = false;
        self.need = vec![0; n];
        self.state = opts.state.clone();
        self.state_chains = state_chains(doc, opts.state);
        self.ready = true;
        self.defined_seen = doc.defined_custom.clone();
        crate::props::text::set_feature_values(self.feature_values.clone());
        crate::color_profile::set_names(self.color_profiles.clone());
        self.counting.clear();
        rabbithole_css::tree_counting::take_reads();
        self.walk(doc, &mut tree, opts, true, &mut Vec::new(), None);
        self.note_tree_reads();
        tree
    }

    fn note_tree_reads(&mut self) {
        self.root_units_used |= crate::values::take_root_units_seen();
        for (parent, reader) in rabbithole_css::tree_counting::take_reads() {
            self.counting.entry(parent).or_default().insert(reader);
        }
    }

    /// `@font-face` rules and `@keyframes` of `author`.
    fn collect_aux(&mut self, tree: &mut StyledTree, author: &[Stylesheet], opts: &StyleOptions) {
        // Shared styles depend on `@font-feature-values`.
        self.share.clear();
        tree.font_faces = collect_font_faces(author, &self.env, opts);
        for sheet in author {
            let mut rules = Vec::new();
            sheet.counter_styles(&self.env, &mut rules);
            for (name, decls) in rules {
                if crate::counter_style::name_allowed(name) {
                    if let Some(r) = crate::counter_style::parse_rule(name, decls) {
                        tree.counter_styles.insert(name.to_string(), Rc::new(r));
                    }
                }
            }
        }
        tree.color_profiles = crate::color_profile::collect(author, &self.env, opts);
        self.color_profiles = Rc::new(tree.color_profiles.iter().cloned().collect());
        let mut fv: std::collections::HashMap<String, Vec<(String, String, Vec<u32>)>> = std::collections::HashMap::new();
        for sheet in author {
            let mut rules = Vec::new();
            sheet.font_feature_values(&self.env, &mut rules);
            for (families, values) in rules {
                for fam in families {
                    fv.entry(fam.to_ascii_lowercase()).or_default().extend(values.iter().cloned());
                }
            }
        }
        self.feature_values = Rc::new(fv);
        crate::props::text::set_feature_values(self.feature_values.clone());
        crate::color_profile::set_names(self.color_profiles.clone());
        tree.keyframes.clear();
        tree.position_tries.clear();
        // Layers order across the sheets by first appearance: a rule in a
        // later layer (or outside any layer) replaces an earlier one.
        let mut appearance = Vec::new();
        for sheet in author {
            sheet.layer_appearance(&mut appearance);
        }
        let ranks = rabbithole_css::rank_layers(appearance);
        let mut all_kf = Vec::new();
        for (n, sheet) in author.iter().enumerate() {
            let scopes = if sheet.shadow_scopes.is_empty() { &[Document::ROOT][..] } else { &sheet.shadow_scopes };
            let mut tries = Vec::new();
            sheet.position_tries(&self.env, &mut tries);
            for (name, declarations) in tries {
                for scope in scopes {
                    tree.position_tries.entry(*scope).or_default().insert(name.into(), declarations.to_vec());
                }
            }
            for (layer, rule) in sheet.keyframes_layered(&self.env) {
                all_kf.push((layer.map_or(u32::MAX, |l| ranks.get(l).copied().unwrap_or(0)), n, rule));
            }
        }
        all_kf.sort_by_key(|(rank, n, _)| (*rank, *n));
        for (_, n, (name, frames)) in all_kf {
            let sheet = &author[n];
            let scopes = if sheet.shadow_scopes.is_empty() { &[Document::ROOT][..] } else { &sheet.shadow_scopes };
            let base_url: Option<Rc<str>> = sheet.base_url.as_deref().map(Rc::from);
            let frames: Rc<[_]> = frames.iter().map(|f| (f.offsets.clone(), f.declarations.clone())).collect();
            for scope in scopes {
                tree.keyframes.entry(*scope).or_default().insert(name.into(), crate::Keyframes {
                    frames: frames.clone(), base_url: base_url.clone(),
                });
            }
        }
        self.aux_dirty = false;
    }

    /// Is there work for [`StyleEngine::update`] that the mutation log
    /// does not show (sheets of shadow roots changed, shadow roots
    /// attached, custom elements upgraded)?
    pub fn has_pending(&self, doc: &Document) -> bool {
        !self.pending_roots.is_empty() || !self.forced.is_empty() || self.aux_dirty || doc.shadow_roots.len() != self.shadow_seen.len() || doc.defined_custom.len() != self.defined_seen.len()
    }

    /// The author sheets were collected again. When the document-level
    /// sheets are the same ones (by [`Stylesheet::source_id`]) and only
    /// shadow-root scoped sheets differ, the engine is updated in place and
    /// the hosts of the affected shadow roots are restyled by the next
    /// [`StyleEngine::update`]. Returns false when the engine cannot follow
    /// (the caller must build a new one).
    pub fn set_sheets(&mut self, author: &[Stylesheet]) -> bool {
        self.update_sheets(author, None)
    }

    /// Update the sheets in place, using the document to find the subjects of
    /// rules newly inserted into its stylesheet list.
    pub fn set_sheets_for_document(&mut self, author: &[Stylesheet], doc: &Document) -> bool {
        self.update_sheets(author, Some(doc))
    }

    fn update_sheets(&mut self, author: &[Stylesheet], doc: Option<&Document>) -> bool {
        if !self.ready || author.iter().any(|s| s.source_id == 0) {
            return false;
        }
        let doc_sources = author.iter().filter(|s| s.shadow_scopes.is_empty()).map(|s| s.source_id);
        // Document sheets inserted among the old ones (a `<style>` added by
        // a script): only the elements their rules can style are restyled.
        let mut inserted = None;
        if !doc_sources.eq(self.index.doc_sources.iter().copied()) {
            match doc.and_then(|doc| self.index.insert_doc_sheets(author, &self.env).map(|ins| (ins, doc))) {
                Some(ins) => inserted = Some(ins),
                None => return false,
            }
        }
        // Shared styles are keyed by rule index addresses and positions.
        self.share.clear();
        let old = std::mem::take(&mut self.index.root_sources);
        let added = self.index.rebuild_shadow(author, &self.env);
        if let Some((ins, doc)) = inserted {
            self.keyframes_changed.extend(ins.keyframes.iter().cloned());
            match ins.appended_from {
                Some(first) => {
                    self.inval.add_groups(&self.index, &added);
                    for r in self.index.doc.rules[first..].iter() {
                        self.inval.add_rule(r);
                    }
                }
                None => {
                    // Rule indices changed: the dependencies are recorded again.
                    let old = std::mem::replace(&mut self.inval, InvalidationMap::build(&self.index));
                    HasRule::renumber(&mut self.has_cache, &old.has_rules, &self.inval.has_rules);
                }
            }
            if !ins.removed.is_empty() {
                self.forced.extend(doc.descendants(Document::ROOT)
                    .filter(|&n| doc.element(n).is_some_and(|el| ins.removed.may_match(el))));
            }
            self.added_rules.extend(ins.added);
        } else {
            self.inval.add_groups(&self.index, &added);
        }
        for (root, list) in &self.index.root_sources {
            if old.get(root) != Some(list) {
                self.pending_roots.push(*root);
            }
        }
        for root in old.keys() {
            if !self.index.root_sources.contains_key(root) {
                self.pending_roots.push(*root);
            }
        }
        self.aux_dirty = true;
        true
    }

    /// Restyle `nodes` on the next [`StyleEngine::update`]: an input of
    /// their styles outside the document changed (fonts their `font-family`
    /// names were added: font-relative units). Shared styles are dropped.
    pub fn restyle_elements(&mut self, nodes: impl IntoIterator<Item = NodeId>) {
        self.forced.extend(nodes);
        self.share.clear();
    }

    /// Bring `tree` up to date after the DOM mutations in `log` and a
    /// dynamic state change to `opts.state`.
    pub fn update(&mut self, doc: &Document, tree: &mut StyledTree, log: &MutationLog, opts: &StyleOptions, author: &[Stylesheet]) -> RestyleOutcome {
        if !self.ready || log.overflow {
            // Mutations not examined: cached `:has()` results may be stale.
            self.has_cache.clear();
            self.keyframes_changed.clear();
            let previous = std::mem::replace(tree, self.full(doc, author, opts)).styles;
            return RestyleOutcome { full: true, previous, ..Default::default() };
        }
        // The root element is gone (replaced by one that is not `html` or
        // `svg`): no pass visits what still has a style.
        if doc.html_element().or_else(|| doc.svg_root()).is_none() && tree.styles.iter().any(Option::is_some) {
            self.has_cache.clear();
            self.forced.clear();
            let previous = std::mem::replace(tree, self.full(doc, author, opts)).styles;
            return RestyleOutcome { full: true, previous, ..Default::default() };
        }
        if self.aux_dirty {
            self.collect_aux(tree, author, opts);
        }
        // Animations running or declared with a name whose keyframes changed
        // are started again by a full pass (unchanged computed styles would
        // not tell the animation engine).
        let keyframes_changed = std::mem::take(&mut self.keyframes_changed);
        if !keyframes_changed.is_empty() {
            let names = |s: &Option<Rc<ComputedStyle>>| s.as_ref().is_some_and(|s| s.animations.iter().any(|a| keyframes_changed.iter().any(|k| k == crate::props::misc::plain_keyframes_name(&a.name))));
            if [&tree.styles, &tree.before, &tree.after, &tree.marker, &tree.first_letter, &tree.first_line].iter().any(|v| v.iter().any(names)) {
                self.has_cache.clear();
                self.forced.clear();
                self.pending_roots.clear();
                let previous = std::mem::replace(tree, self.full(doc, author, opts)).styles;
                return RestyleOutcome { full: true, previous, ..Default::default() };
            }
        }
        let n = doc.nodes.len();
        for v in [&mut tree.styles, &mut tree.before, &mut tree.after, &mut tree.marker, &mut tree.first_letter, &mut tree.first_line] {
            if v.len() < n {
                v.resize(n, None);
            }
        }
        if self.vars.len() < n {
            self.vars.resize(n, None);
            self.vars_memo.resize_with(n, || None);
            self.inherit_dep.resize(n, false);
            self.reads.grow(n);
            self.sibling_dep.resize(n, false);
        }
        self.need.clear();
        self.need.resize(n, 0);
        let mut flat_changed = Vec::new();
        let added = std::mem::take(&mut self.added_rules);
        if !added.is_empty() {
            added.matched(&self.index.doc, doc, opts.state, &mut self.forced);
        }
        let new_chains = state_chains(doc, opts.state);
        let global = self.invalidate(doc, tree, log, opts.state, &new_chains, &mut flat_changed);
        self.state = opts.state.clone();
        self.state_chains = new_chains;
        if global {
            // Invalidation stopped early: cached `:has()` results may be stale.
            self.has_cache.clear();
            let previous = std::mem::replace(tree, self.full(doc, author, opts)).styles;
            return RestyleOutcome { full: true, previous, ..Default::default() };
        }
        let mut changes = Vec::new();
        crate::props::text::set_feature_values(self.feature_values.clone());
        crate::color_profile::set_names(self.color_profiles.clone());
        rabbithole_css::tree_counting::take_reads();
        let recomputed = self.walk(doc, tree, opts, false, &mut changes, None);
        self.note_tree_reads();
        RestyleOutcome { full: false, changes, recomputed, flat_changed, previous: Vec::new() }
    }

    /// Turn mutations and state changes into restyle marks; returns true
    /// when everything must be recomputed. Elements whose flat-tree
    /// children changed through shadow DOM are added to `flat_changed`.
    fn invalidate(&mut self, doc: &Document, tree: &mut StyledTree, log: &MutationLog, new_state: &MatchState, new_chains: &[Vec<NodeId>; 3], flat_changed: &mut Vec<NodeId>) -> bool {
        let inval = &self.inval;
        let has_global = inval.has_outer & !R_SELF != 0;
        let shadow = !doc.shadow_roots.is_empty() || !self.shadow_seen.is_empty();
        // Child list changes: cached `:has()` results of those elements are
        // stale (removed, or a reused node id).
        if !self.has_cache.is_empty() {
            let moved: HashSet<NodeId> = log.entries.iter().filter_map(|mu| if let Mutation::Children { child, .. } = mu { Some(*child) } else { None }).collect();
            if !moved.is_empty() {
                self.has_cache.retain(|&(n, _), _| !moved.contains(&n));
            }
            if self.has_cache.len() > 100_000 {
                self.has_cache.clear();
            }
        }
        let forced = std::mem::take(&mut self.forced);
        // An answer is some hundred times cheaper than the style of an element, unless it reads a large subtree.
        let has_budget = (tree.styles.len() as u32).saturating_mul(2).clamp(4096, 16384);
        let mut m = Marks { doc, need: &mut self.need, shadow, global: false, has_global, why: "", has_rules: &inval.has_rules, has_sib: inval.has_sib, has_cache: &mut self.has_cache, state: new_state, has_budget, has_asked: Default::default(), has_answered: Default::default(), has_stale: Vec::new(), has_subjects: (!inval.has_subjects_all).then_some(&inval.has_subjects[..]), has_subjects_below: &inval.has_subjects_below, has_subtrees: Vec::new(), has_flips: Vec::new(), has_come: HashSet::new() };
        if inval.has_has {
            m.has_come.extend(log.entries.iter().filter_map(|mu| match mu {
                Mutation::Children { parent, child } if doc.parent(*child) == Some(*parent) => Some(*child),
                _ => None,
            }));
        }
        for n in forced {
            if n < doc.nodes.len() && doc.is_connected(n) {
                m.mark(n, N_SELF);
            }
        }
        if !self.counting.is_empty() {
            for mu in &log.entries {
                let Mutation::Children { parent, .. } = mu else { continue };
                for &n in self.counting.get(parent).into_iter().flatten() {
                    if n < doc.nodes.len() && doc.is_connected(n) {
                        m.mark(n, N_SELF);
                    }
                }
            }
        }
        let mut removed: Vec<NodeId> = Vec::new();
        // Shadow DOM bookkeeping: hosts whose light children changed (slot
        // assignment / fallback content), hosts whose slots changed, and
        // light children whose `slot` attribute changed.
        let mut hosts_light: Vec<NodeId> = Vec::new();
        let mut hosts_slots: Vec<NodeId> = Vec::new();
        let mut reassigned: Vec<NodeId> = Vec::new();
        // Parents where a subtree with a slot came or went.
        let mut slot_places: Vec<NodeId> = Vec::new();
        // Children logged more than once (moved): their old position is
        // unknown.
        let mut moved: HashMap<NodeId, u32> = HashMap::new();
        // Subtrees where only elements with some features are restyled
        // (see `Marks::mark_scoped`).
        let mut scoped: HashMap<NodeId, Vec<Feature>> = HashMap::new();
        // Child list changes per parent: past a few, all the children are
        // marked once instead of sweeping the siblings of each change.
        let mut per_parent: HashMap<NodeId, u32> = HashMap::new();
        // Content changes per parent (child insertions / removals and text
        // changes of its children), to tell when `:empty` cannot flip.
        let mut content_changes: HashMap<NodeId, u32> = HashMap::new();
        if inval.empty != 0 {
            for mu in &log.entries {
                match mu {
                    Mutation::Children { parent, .. } => *content_changes.entry(*parent).or_default() += 1,
                    Mutation::Text { node } => {
                        if let Some(p) = doc.parent(*node) {
                            *content_changes.entry(p).or_default() += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        // Each change adds or removes at most one content child: with more
        // content children than changes, the element was not empty before
        // and is not now.
        let empty_may_flip = |p: NodeId| !has_more_content_children(doc, p, content_changes.get(&p).copied().unwrap_or(0));
        let sd = &inval.structural;
        // Element children that came or went, per parent. One that is not
        // there now and was logged an even number of times (every entry is
        // one insertion or one removal) was not there before either: its
        // siblings match what they matched.
        let passing = |parent: NodeId, child: NodeId, times: u32| times % 2 == 0 && doc.parent(child) != Some(parent);
        let mut toggles: HashMap<(NodeId, NodeId), u32> = HashMap::new();
        let mut came_or_went: HashMap<NodeId, Vec<&str>> = HashMap::new();
        // Children taken out, by their former parent: a subtree that was moved
        // or removed may have held them.
        let mut left: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
        if inval.has_has || inval.form_state.rel != 0 {
            for mu in &log.entries {
                if let Mutation::Children { parent, child } = mu {
                    if doc.element(*child).is_some() && doc.parent(*child) != Some(*parent) {
                        left.entry(*parent).or_default().push(*child);
                    }
                }
            }
        }
        let sibling_dep = self.any_sibling_dep.then_some(&self.sibling_dep[..]);
        if sd.rel() != 0 || sibling_dep.is_some() {
            for mu in &log.entries {
                if let Mutation::Children { parent, child } = mu {
                    *moved.entry(*child).or_default() += 1;
                    if doc.element(*child).is_some() {
                        *toggles.entry((*parent, *child)).or_default() += 1;
                    }
                }
            }
            for (&(parent, child), &times) in &toggles {
                if !passing(parent, child, times) {
                    *per_parent.entry(parent).or_default() += times;
                    let tags = came_or_went.entry(parent).or_default();
                    if let Some(tag) = doc.tag(child).filter(|t| !tags.contains(t)) {
                        tags.push(tag);
                    }
                }
            }
        }
        // Parents already handled for the parts of a child list change that
        // depend on the parent alone (marking is idempotent).
        let mut swept: HashSet<NodeId> = HashSet::new();
        let mut has_done: HashSet<NodeId> = HashSet::new();
        let mut parent_done: HashSet<NodeId> = HashSet::new();
        let mut counted: HashSet<NodeId> = HashSet::new();
        let has_slot = |n: NodeId| doc.element(n).is_some() && doc.descendants(n).any(|d| doc.is_element(d, "slot"));
        let host_of_tree = |n: NodeId| doc.containing_shadow_root(n).and_then(|r| doc.shadow_host(r));
        for mu in &log.entries {
            if shadow {
                match mu {
                    Mutation::Children { parent, child } => {
                        let light = doc.shadow_root(*parent).is_some();
                        if light {
                            hosts_light.push(*parent);
                        }
                        // (A host inside a shadow tree can have slots as its
                        // children, forwarding to its own.)
                        if (!light || doc.containing_shadow_root(*parent).is_some()) && has_slot(*child) {
                            slot_places.push(*parent);
                        }
                    }
                    Mutation::Attr { node, .. } | Mutation::Node { node } => {
                        let name = match mu {
                            Mutation::Attr { name, .. } => Some(name.as_str()),
                            _ => None,
                        };
                        if name.map_or(true, |n| n == "slot") {
                            if let Some(p) = doc.parent(*node).filter(|&p| doc.shadow_root(p).is_some()) {
                                hosts_light.push(p);
                                reassigned.push(*node);
                            }
                        }
                        if name.map_or(true, |n| n == "name") && doc.is_element(*node, "slot") {
                            if let Some(h) = host_of_tree(*node) {
                                hosts_slots.push(h);
                            }
                        }
                    }
                    Mutation::Text { node } => {
                        if let Some(p) = doc.parent(*node).filter(|&p| doc.shadow_root(p).is_some()) {
                            hosts_light.push(p);
                        }
                    }
                }
            }
            match mu {
                Mutation::Attr { node, name, old } => {
                    let node = *node;
                    if !doc.is_connected(node) {
                        continue;
                    }
                    // (`exportparts` renames the parts of nested shadow trees.)
                    m.mark(node, if name == "exportparts" { N_SUBTREE } else { N_SELF });
                    if name == "dir" {
                        // `dir=auto` skips the content of descendants with
                        // a `dir` of their own.
                        if let Some(a) = doc.parent(node).and_then(|p| auto_dir_ancestor(doc, p)) {
                            m.apply(a, inval.dir_auto | R_SELF);
                        }
                    }
                    let mut dep = inval.attrs.get(name.as_str()).cloned().unwrap_or_default();
                    let new = doc.attr(node, name);
                    if let Some(sels) = inval.attr_sels.get(name.as_str()) {
                        let el = doc.element(node);
                        for (a, names, d) in sels {
                            if names.as_ref().is_some_and(|n| !el.is_some_and(|el| n.match_el(el))) {
                                continue;
                            }
                            if a.any_namespace || a.namespace.is_some() || rabbithole_css::selector::attr_value_matches(a, old.as_deref()) != rabbithole_css::selector::attr_value_matches(a, new) {
                                dep.merge(d);
                            }
                        }
                    }
                    match name.as_str() {
                        "class" => {
                            let o: HashSet<&str> = old.as_deref().unwrap_or("").split_ascii_whitespace().collect();
                            let nw: HashSet<&str> = new.unwrap_or("").split_ascii_whitespace().collect();
                            for c in o.symmetric_difference(&nw) {
                                if let Some(d) = inval.classes.get(*c) {
                                    dep.merge(d);
                                }
                            }
                        }
                        "id" => {
                            for id in [old.as_deref(), new].into_iter().flatten() {
                                if let Some(d) = inval.ids.get(id) {
                                    dep.merge(d);
                                }
                            }
                            if new_state.target_id.is_some() {
                                dep.add(inval.target, None);
                            }
                        }
                        _ => {}
                    }
                    if dep.rel | dep.has_rel != 0 {
                        m.apply_state(node, &dep, &mut scoped);
                    }
                }
                Mutation::Children { parent, child } => {
                    let (parent, child) = (*parent, *child);
                    if doc.is_connected(child) && doc.parent(child) == Some(parent) {
                        m.mark(child, N_SUBTREE);
                    } else {
                        removed.push(child);
                    }
                    if !doc.is_connected(parent) {
                        continue;
                    }
                    if inval.has_has && !has_done.contains(&parent)
                        && ((inval.has_adjacent && doc.element(child).is_some()) || inval.may_affect_has(doc, child, &left))
                    {
                        // A new or removed child can match an argument itself,
                        // or change which existing elements are adjacent.
                        has_done.insert(parent);
                        m.has_scope(parent);
                        for k in doc.child_elements(parent) {
                            m.mark(k, N_SELF);
                        }
                        if inval.has_sib {
                            // Inserted or removed: any child may be a subject
                            // whose `:has(~ ...)` / `:has(+ ...)` changed.
                            let kids: Vec<NodeId> = doc.child_elements(parent).collect();
                            for k in kids {
                                m.has_subject(k, true);
                            }
                        }
                    }
                    // Values with `sibling-index()` or `sibling-count()`: the
                    // count is another for every sibling, on both sides.
                    if let Some(dep) = sibling_dep {
                        if doc.element(child).is_some() && came_or_went.contains_key(&parent) && counted.insert(parent) {
                            for k in doc.child_elements(parent) {
                                if dep.get(k).copied().unwrap_or(false) {
                                    m.mark(k, N_SELF);
                                }
                            }
                        }
                    }
                    // The controls in the first legend of a disabled fieldset
                    // are not disabled: another legend may be the first now.
                    if doc.is_element(child, "legend") && doc.is_element(parent, "fieldset") && doc.attr(parent, "disabled").is_some() {
                        if let Some(dep) = inval.attrs.get("disabled") {
                            m.apply_state(parent, dep, &mut scoped);
                            // (An argument of `:has()` may match below.)
                            m.structural_has(parent, if dep.has_rel != 0 { R_HAS | R_DESC } else { 0 });
                        }
                    }
                    if doc.element(child).is_some() && sd.rel() != 0 && !swept.contains(&parent)
                        && !passing(parent, child, toggles.get(&(parent, child)).copied().unwrap_or(1))
                    {
                        let many = per_parent.get(&parent).is_some_and(|&c| c > 4);
                        if !many && doc.parent(child) == Some(parent) && moved.get(&child).is_none_or(|&c| c < 2) {
                            // Inserted: only siblings after it change their
                            // index, only those before it their index from
                            // the end.
                            m.sibling_inserted(parent, child, sd, &mut scoped);
                        } else {
                            // (Marks a superset of what the sweeps above do.)
                            swept.insert(parent);
                            m.children_changed(parent, came_or_went.get(&parent).map(Vec::as_slice).unwrap_or(&[]), sd, &mut scoped);
                        }
                    }
                    if parent_done.insert(parent) {
                        if inval.empty != 0 && empty_may_flip(parent) {
                            m.apply_state(parent, &inval.empty_dep, &mut scoped);
                        }
                        // Content of a `dir=auto` element: its direction.
                        if let Some(a) = auto_dir_ancestor(doc, parent) {
                            m.apply(a, inval.dir_auto | R_SELF);
                        }
                    }
                    if doc.element(child).is_none() && doc.element(parent).is_some() {
                        // Text inserted/removed: only `:empty` can notice.
                        continue;
                    }
                }
                Mutation::Text { node } => {
                    if let Some(p) = doc.parent(*node) {
                        if inval.empty != 0 && doc.is_connected(p) && empty_may_flip(p) {
                            m.apply_state(p, &inval.empty_dep, &mut scoped);
                        }
                        if doc.is_connected(p) {
                            if let Some(a) = auto_dir_ancestor(doc, p) {
                                m.apply(a, inval.dir_auto | R_SELF);
                            }
                        }
                    }
                }
                Mutation::Node { node } => {
                    let node = *node;
                    if !doc.is_connected(node) {
                        continue;
                    }
                    if doc.element(node).is_some() {
                        m.apply(node, R_SELF | R_DESC | R_SIB);
                        if inval.has_has {
                            m.has_scope(node);
                        }
                    } else if let Some(p) = doc.parent(node) {
                        if inval.empty != 0 {
                            m.apply_state(p, &inval.empty_dep, &mut scoped);
                        }
                    }
                }
            }
        }
        if inval.form_state.rel != 0 {
            for e in form_state_flips(doc, log, &left) {
                let mut dep = Dep::default();
                inval.form_state.collect(doc, e, &mut dep);
                if dep.rel | dep.has_rel != 0 {
                    m.apply_state(e, &dep, &mut scoped);
                }
            }
        }
        // Dynamic state: elements whose :hover/:active/:focus match flips
        // are the ancestor chains' symmetric difference.
        let old_state = &self.state;
        for (a, b, deps) in [
            (&self.state_chains[0], &new_chains[0], &inval.hover),
            (&self.state_chains[1], &new_chains[1], &inval.active),
            (&self.state_chains[2], &new_chains[2], &inval.focus),
        ] {
            // Equal state IDs do not imply equal ancestry: mutations may
            // have detached or moved the same hovered/active/focused node.
            if deps.is_empty() || a == b {
                continue;
            }
            let sa: HashSet<NodeId> = a.iter().copied().collect();
            let sb: HashSet<NodeId> = b.iter().copied().collect();
            for &e in a.iter().filter(|e| !sb.contains(e)).chain(b.iter().filter(|e| !sa.contains(e))) {
                if doc.is_connected(e) {
                    let dep = deps.relation(doc, e);
                    if debug_enabled() && (dep.desc_all || dep.sib_all) {
                        eprintln!("[incr] state change on <{}> restyles whole subtrees: {:?}", doc.tag(e).unwrap_or("?"), deps.explain_all(doc, e));
                    }
                    if dep.rel | dep.has_rel != 0 {
                        m.apply_state(e, &dep, &mut scoped);
                    }
                }
            }
        }
        // The focus moved to an ancestor or a descendant: both chains hold
        // the element, but only one of them matches `:focus` on it.
        if old_state.focused != new_state.focused && !inval.focus.is_empty() {
            for (e, chain) in [(old_state.focused, &new_chains[2]), (new_state.focused, &self.state_chains[2])] {
                let Some(e) = e.filter(|e| chain.contains(e) && doc.is_connected(*e)) else { continue };
                let dep = inval.focus.relation(doc, e);
                if dep.rel | dep.has_rel != 0 {
                    m.apply_state(e, &dep, &mut scoped);
                }
            }
        }
        // `:focus-visible` can flip with the same element focused (a key
        // press after a pointer focus).
        if old_state.focus_visible != new_state.focus_visible && !inval.focus.is_empty() {
            if let Some(e) = new_state.focused.or(old_state.focused).filter(|&e| doc.is_connected(e)) {
                let dep = inval.focus.relation(doc, e);
                if dep.rel | dep.has_rel != 0 {
                    m.apply_state(e, &dep, &mut scoped);
                }
            }
        }
        // Links that became visited (or not): `:link` / `:visited` flip.
        if old_state.visited != new_state.visited {
            for &e in old_state.visited.symmetric_difference(&new_state.visited) {
                if e < doc.nodes.len() && doc.is_connected(e) {
                    m.apply(e, R_SELF | R_DESC | R_SIB);
                }
            }
        }
        // `content-visibility: auto` elements that start or stop skipping.
        if old_state.content_relevant != new_state.content_relevant {
            for &n in old_state.content_relevant.symmetric_difference(&new_state.content_relevant) {
                if n < doc.nodes.len() && doc.is_connected(n) {
                    m.mark(n, N_SUBTREE);
                }
            }
        }
        if old_state.containers != new_state.containers {
            // Query containers were (re)measured: container queries and
            // `cq*` units resolve against ancestors, so only the subtrees of
            // the containers that changed (or appeared / went away) can
            // style differently.
            let (old, new) = (&old_state.containers, &new_state.containers);
            for (&n, info) in old.iter() {
                if new.get(&n) != Some(info) && n < doc.nodes.len() && doc.is_connected(n) {
                    m.mark(n, N_SUBTREE);
                }
            }
            for &n in new.keys() {
                if !old.contains_key(&n) && n < doc.nodes.len() && doc.is_connected(n) {
                    m.mark(n, N_SUBTREE);
                }
            }
        }
        if old_state.scroll_markers != new_state.scroll_markers && inval.scroll_marker != 0 {
            let (old, new) = (&old_state.scroll_markers, &new_state.scroll_markers);
            for &e in old.keys().chain(new.keys()) {
                if old.get(&e) != new.get(&e) && e < doc.nodes.len() && doc.is_connected(e) {
                    m.apply(e, inval.scroll_marker);
                }
            }
        }
        if old_state.target_id != new_state.target_id && inval.target != 0 {
            for id in [old_state.target_id.as_deref(), new_state.target_id.as_deref()].into_iter().flatten() {
                if let Some(e) = doc.element_by_id(id) {
                    m.apply(e, inval.target);
                }
            }
        }
        if shadow {
            // Newly attached shadow roots: the host's flat children are now
            // its shadow tree (and its `:host` rules apply).
            if doc.shadow_roots.len() != self.shadow_seen.len() {
                for (&host, &root) in &doc.shadow_roots {
                    if self.shadow_seen.get(&host) != Some(&root) && doc.is_connected(host) {
                        hosts_slots.push(host);
                        m.mark(host, N_SUBTREE);
                        flat_changed.push(host);
                    }
                }
                self.shadow_seen = doc.shadow_roots.clone();
            }
            // Shadow roots whose sheets changed.
            for root in self.pending_roots.drain(..) {
                if let Some(h) = doc.shadow_host(root).filter(|&h| doc.is_connected(h)) {
                    m.mark(h, N_SUBTREE);
                }
            }
            // The trees the slots came to or left. The same changes may have
            // taken the place itself out of its tree (a wrapper emptied and
            // then removed): follow where each ancestor was.
            if !slot_places.is_empty() {
                let mut former: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
                for mu in &log.entries {
                    if let Mutation::Children { parent, child } = mu {
                        if doc.parent(*child) != Some(*parent) {
                            former.entry(*child).or_default().push(*parent);
                        }
                    }
                }
                let mut seen: HashSet<NodeId> = HashSet::new();
                while let Some(mut n) = slot_places.pop() {
                    while seen.insert(n) {
                        if let Some(parents) = former.get(&n) {
                            slot_places.extend_from_slice(parents);
                        }
                        if let Some(h) = doc.shadow_host(n) {
                            hosts_slots.push(h);
                            break;
                        }
                        let Some(p) = doc.parent(n) else { break };
                        n = p;
                    }
                }
            }
            // Slots added, removed or renamed: every light child may have
            // moved to another slot (or out of the flat tree).
            hosts_slots.sort_unstable();
            hosts_slots.dedup();
            for &h in &hosts_slots {
                if !doc.is_connected(h) {
                    continue;
                }
                reassigned.extend(doc.children(h));
                hosts_light.push(h);
            }
            for &c in &reassigned {
                if doc.element(c).is_none() || !doc.is_connected(c) {
                    continue;
                }
                if doc.assigned_slot(c).is_some() {
                    m.mark(c, N_SUBTREE);
                } else {
                    clear_styles(doc, tree, c);
                }
            }
            // Light children changed: a slot's fallback content is rendered
            // exactly when nothing is assigned to it.
            hosts_light.sort_unstable();
            hosts_light.dedup();
            for &h in &hosts_light {
                let Some(root) = doc.shadow_root(h) else { continue };
                if !doc.is_connected(h) {
                    continue;
                }
                flat_changed.push(h);
                let slots: Vec<NodeId> = doc.descendants(root).filter(|&d| doc.is_element(d, "slot")).collect();
                for s in slots {
                    flat_changed.push(s);
                    if doc.assigned_nodes(s).is_empty() {
                        m.mark(s, N_SUBTREE);
                    } else {
                        let fallback: Vec<NodeId> = doc.children(s).collect();
                        for c in fallback {
                            clear_styles(doc, tree, c);
                        }
                    }
                }
            }
        }
        // Custom elements upgraded (or failed): `:defined` flips.
        if doc.defined_custom.len() != self.defined_seen.len() || (inval.defined != 0 && doc.defined_custom != self.defined_seen) {
            if inval.defined != 0 {
                for &e in doc.defined_custom.symmetric_difference(&self.defined_seen) {
                    if e < doc.nodes.len() && doc.is_connected(e) {
                        m.apply(e, inval.defined);
                    }
                }
            }
            self.defined_seen = doc.defined_custom.clone();
        }
        m.check_has_subtrees();
        for (a, i) in std::mem::take(&mut m.has_flips) {
            let dep = &inval.has_rules[i].dep;
            m.apply_state(a, dep, &mut scoped);
        }
        m.mark_scoped(&scoped);
        m.drop_stale_has();
        let global = m.global;
        if global && debug_enabled() {
            eprintln!("[incr] full restyle: {}", if m.why.is_empty() { "other" } else { m.why });
        }
        if shadow {
            // Moved to where nothing is rendered (a child of a host without
            // a slot for it, the fallback content of a slot in use): the
            // walk does not come there.
            for mu in &log.entries {
                if let Mutation::Children { child, .. } = mu {
                    let fallback_unused = || doc.parent(*child).is_some_and(|p| doc.is_element(p, "slot") && !doc.assigned_nodes(p).is_empty());
                    if doc.element(*child).is_some() && doc.is_connected(*child) && tree.styles.get(*child).is_some_and(Option::is_some)
                        && (fallback_unused() || !doc.flat_parent(*child).is_some_and(|p| p == Document::ROOT || tree.styles.get(p).is_some_and(Option::is_some)))
                    {
                        clear_styles(doc, tree, *child);
                    }
                }
            }
        }
        // Removed subtrees lose their styles (unless re-inserted, which
        // marked them for restyle above).
        for r in removed {
            if doc.is_connected(r) {
                continue;
            }
            if !self.pseudo_vars.is_empty() {
                for d in doc.descendants(r) {
                    self.pseudo_vars.remove(&d);
                }
            }
            if shadow {
                clear_styles(doc, tree, r);
                continue;
            }
            for d in doc.descendants(r) {
                if d < tree.styles.len() {
                    tree.styles[d] = None;
                    tree.before[d] = None;
                    tree.after[d] = None;
                    tree.marker[d] = None;
                    tree.first_letter[d] = None;
                    tree.first_line[d] = None;
                }
            }
        }
        global
    }

    /// Start a pass that samples many animation targets: elements that
    /// receive the same values under the same parent share their styles
    /// until [`StyleEngine::end_sample_frame`]. Retaining the entries
    /// longer would pin the style trees of old frames.
    pub fn begin_sample_frame(&mut self) {
        self.sample_share.clear();
        self.sample_frame = true;
    }

    pub fn end_sample_frame(&mut self) {
        self.sample_share.clear();
        self.sample_frame = false;
    }

    /// Replay the cascade at an animation target and follow inherited
    /// changes down its flat subtree. Use the ordinary custom property
    /// maps, so var(), pseudo-elements and script reads see the same value.
    /// An empty sample restores the underlying declarations after cancel.
    /// `apart` (asked with the style an element has): elements below the target that do not follow it.
    /// `whole`: look at every descendant, not only where the inherited values change.
    pub fn sample_properties(
        &mut self, doc: &Document, tree: &mut StyledTree, opts: &StyleOptions,
        node: NodeId, values: Vec<rabbithole_css::Declaration>, apart: Option<&dyn Fn(&ComputedStyle) -> bool>, whole: bool,
    ) -> Vec<StyleChange> {
        if self.need.len() < doc.nodes.len() || tree.get(node).is_none() || doc.element(node).is_none() {
            return Vec::new();
        }
        crate::props::text::set_feature_values(self.feature_values.clone());
        crate::color_profile::set_names(self.color_profiles.clone());
        let mut changes = Vec::new();
        self.walk(doc, tree, opts, false, &mut changes, Some(Sample { node, values, apart, whole }));
        changes
    }

    /// Walk from the root, (re)computing marked elements (all when `all`).
    /// Returns how many elements were recomputed.
    fn walk(
        &mut self, doc: &Document, tree: &mut StyledTree, opts: &StyleOptions, all: bool, changes: &mut Vec<StyleChange>,
        sample: Option<Sample>,
    ) -> usize {
        let Some(html) = doc.html_element().or_else(|| doc.svg_root()) else { return 0 };
        enum Step {
            Enter { node: NodeId, parent: Rc<ComputedStyle>, pvars: Rc<Vars>, root_fs: f32, force: bool, pchange: u8, pvchange: Option<Rc<VarsChange>> },
            Exit(NodeId),
        }
        let matcher = SelectorMatcher::new(doc, opts.state).with_class_filter();
        let mut compared = Vec::new();
        let mut bloom = AncestorBloom::default();
        let mut candidates = Vec::new();
        let mut matched: Vec<Matched> = Vec::new();
        let mut decls = std::mem::take(&mut self.decls);
        let sampling = sample.is_some();
        let (apart, whole) = sample.as_ref().map_or((None, false), |s| (s.apart, s.whole));
        let start = if let Some(Sample { node, values, .. }) = sample {
            // Sampled tokens are plain text: keep the attr() provenance of
            // the value they replace (url() must stay blocked).
            if let Some(old) = self.vars.get(node).and_then(Option::as_deref) {
                decls.samples_attr = values.iter().filter(|d| old.from_attr(&d.name)).map(|d| d.name.clone()).collect();
            }
            decls.samples = values;
            node
        } else {
            self.reuse_share(opts);
            html
        };
        // Sharing between siblings is still useful, but retaining a new
        // cache key for every sampled frame would pin old style trees.
        let shared_frame = sampling && self.sample_frame;
        let mut share = if shared_frame { std::mem::take(&mut self.sample_share) } else if sampling { ShareCache::default() } else { std::mem::take(&mut self.share) };
        let parent = doc.flat_parent(start);
        let root_parent = parent.and_then(|p| tree.get(p).cloned()).unwrap_or_else(root_parent_style);
        let pvars = parent.and_then(|p| self.vars.get(p)?.clone()).unwrap_or_else(Vars::empty);
        let root_fs = if start == html { 16.0 } else { tree.root_font_size };
        crate::values::set_root_style(tree.styles.get(html).cloned().flatten());
        let mut stack = vec![Step::Enter { node: start, parent: root_parent, pvars, root_fs, force: all || whole, pchange: 0, pvchange: None }];
        let mut recomputed = 0;
        while let Some(step) = stack.pop() {
            let (node, parent, pvars, root_fs, force, pchange, pvchange) = match step {
                Step::Exit(n) => {
                    bloom.pop(doc, n);
                    continue;
                }
                Step::Enter { node, parent, pvars, root_fs, force, pchange, pvchange } => (node, parent, pvars, root_fs, force, pchange, pvchange),
            };
            if doc.element(node).is_none() {
                continue;
            }
            let flags = if sampling && node == start { N_SELF } else { self.need[node] };
            let mut force = force || flags & N_SUBTREE != 0;
            let old = tree.styles[node].clone();
            if sampling && node != start && apart.zip(old.as_deref()).is_some_and(|(apart, old)| apart(old)) {
                continue;
            }
            let old_hidden = old.as_ref().map(|s| s.display.is_none()).unwrap_or(true);
            let recompute = force
                || flags & N_SELF != 0
                || old.is_none()
                || pchange & (P_INH | P_DISP) != 0
                || (pchange & P_ANY != 0 && self.inherit_dep[node])
                || pvchange.as_ref().is_some_and(|c| {
                    // (With custom properties of its own, its map is a layer over the old one.)
                    c.names.meets(&self.reads.get(node)) || !self.vars[node].as_ref().is_some_and(|v| Rc::ptr_eq(v, &c.old)) || self.pseudo_vars.contains_key(&node)
                });
            let mut child_change = 0u8;
            let mut vchange = None;
            let mut root_fs = root_fs;
            let (style, vars) = if recompute {
                recomputed += 1;
                let so_far = crate::cascade::StyledSoFar { styles: &tree.styles, vars: &self.vars, overlay: None, own: None };
                crate::registered::activate(&self.index.registrations);
                let cx = MatchCtx { scopes: &self.index, env: &self.env, opts, matcher: &matcher, bloom: (!sampling).then_some(&bloom), style_source: Some(&so_far), own_asked: None };
                let out: ElementOut = compute_element(doc, node, &parent, &pvars, root_fs, &cx, &mut decls, Some(&mut share), &mut candidates, &mut matched, Some(&mut self.vars_memo[node]));
                self.inherit_dep[node] = out.inherit_dep;
                self.reads.set(node, out.reads);
                self.sibling_dep[node] = out.sibling_dep;
                self.any_sibling_dep |= out.sibling_dep;
                if node == html {
                    crate::values::set_root_style(Some(out.style.clone()));
                    if old.as_ref().map(|o| o.font_size != out.style.font_size).unwrap_or(false) {
                        // rem units everywhere depend on it.
                        force = true;
                    }
                    // `rex`, `rcap`, `rlh`... also follow the root's font
                    // and line height.
                    let other_font = |o: &Rc<ComputedStyle>| o.font_family_list != out.style.font_family_list || o.font_family != out.style.font_family
                        || o.font_weight != out.style.font_weight || o.is_italic() != out.style.is_italic() || o.line_height_px() != out.style.line_height_px();
                    if self.root_units_used && old.as_ref().is_some_and(other_font) {
                        force = true;
                        share = ShareCache::default();
                    }
                    root_fs = out.style.unzoomed_font_size();
                    tree.root_font_size = root_fs;
                }
                // Container queries by name (and style queries) of the whole
                // subtree select among the ancestors' names.
                if old.as_ref().is_some_and(|o| o.container_names != out.style.container_names) {
                    force = true;
                }
                // A style query compares lengths in the font units of the
                // container it asks, which can be any ancestor.
                if self.index.has_style_queries && old.as_ref().is_some_and(|o| o.font_size != out.style.font_size || o.line_height_px() != out.style.line_height_px()) {
                    force = true;
                }
                let style = match &old {
                    Some(o) if Rc::ptr_eq(o, &out.style) || **o == *out.style => o.clone(),
                    _ => {
                        if let Some(o) = &old {
                            child_change |= P_ANY;
                            if !o.inherited_eq(&out.style) {
                                child_change |= P_INH;
                            }
                            // A contents wrapper passes its own box parent
                            // through. Even if the wrapper stays display:contents,
                            // its children may have become flex or grid items.
                            if o.display != out.style.display
                                || (out.style.display == crate::Display::Contents && o.box_parent_display != out.style.box_parent_display)
                            {
                                child_change |= P_DISP;
                            }
                        }
                        out.style
                    }
                };
                let vars = match &self.vars[node] {
                    Some(v) => match pvchange.as_ref()
                        .filter(|c| !Rc::ptr_eq(v, &out.vars) && v.changed_only_below(&out.vars, &c.old, &pvars, &c.names))
                        .map(|c| Rc::new(VarsChange { old: v.clone(), names: c.names }))
                        .or_else(|| vars_change(&mut compared, v, &out.vars))
                    {
                        None => v.clone(),
                        Some(change) => {
                            child_change |= P_VARS;
                            // A container query reads the custom properties of
                            // any ancestor, inherited or not.
                            if self.index.query_names.meets(&change.names) {
                                force = true;
                            }
                            if debug_enabled() && (node == html || Some(node) == doc.body()) {
                                let (a, b) = (v.flatten(), out.vars.flatten());
                                let differ: Vec<&std::rc::Rc<str>> = a.keys().chain(b.keys()).filter(|k| a.get(*k) != b.get(*k)).take(5).collect();
                                eprintln!("[incr] custom properties of <{}> changed: {differ:?}", doc.tag(node).unwrap_or("?"));
                            }
                            vchange = Some(change);
                            out.vars
                        }
                    },
                    None => out.vars,
                };
                self.vars[node] = Some(vars.clone());
                if !out.pseudo_vars.is_empty() {
                    self.pseudo_vars.insert(node, out.pseudo_vars);
                } else if !self.pseudo_vars.is_empty() {
                    self.pseudo_vars.remove(&node);
                }
                let hidden = style.display.is_none();
                let mut pseudo_changed = false;
                let mut pseudo_old = Vec::new();
                for (which, slot, new) in [
                    (rabbithole_css::PseudoElement::Before, &mut tree.before[node], if hidden { None } else { out.before }),
                    (rabbithole_css::PseudoElement::After, &mut tree.after[node], if hidden { None } else { out.after }),
                    (rabbithole_css::PseudoElement::Marker, &mut tree.marker[node], if hidden { None } else { out.marker }),
                    (rabbithole_css::PseudoElement::FirstLetter, &mut tree.first_letter[node], if hidden { None } else { out.first_letter }),
                    (rabbithole_css::PseudoElement::FirstLine, &mut tree.first_line[node], if hidden { None } else { out.first_line }),
                ] {
                    match (slot.as_ref(), new) {
                        (Some(o), Some(nw)) if Rc::ptr_eq(o, &nw) || **o == *nw => {}
                        (None, None) => {}
                        (_, nw) => {
                            if !all {
                                pseudo_old.push((which, slot.clone()));
                            }
                            *slot = nw;
                            pseudo_changed = true;
                        }
                    }
                }
                // (Layout looks these up only once any element has one.)
                tree.any_first_letter |= tree.first_letter[node].is_some();
                tree.any_first_line |= tree.first_line[node].is_some();
                tree.any_position_area |= style.needs_anchor_layout()
                    || tree.before[node].as_ref().is_some_and(|s| s.needs_anchor_layout())
                    || tree.after[node].as_ref().is_some_and(|s| s.needs_anchor_layout());
                tree.any_reading_flow |= style.reading_flow.applies(style.display);
                tree.any_cis_auto |= style.contain_intrinsic_width_auto || style.contain_intrinsic_height_auto;
                tree.any_motion_path |= style.has_motion_path() || tree.before[node].as_ref().is_some_and(|s| s.has_motion_path())
                    || tree.after[node].as_ref().is_some_and(|s| s.has_motion_path());
                let changed = !old.as_ref().map(|o| Rc::ptr_eq(o, &style)).unwrap_or(false);
                if !all && (changed || pseudo_changed) {
                    changes.push(StyleChange { node, old: old.clone(), new: Some(style.clone()), pseudo_changed, pseudo_old });
                }
                tree.styles[node] = Some(style.clone());
                (style, vars)
            } else {
                if pvchange.is_some() {
                    // It names none of those that changed, but inherits them.
                    self.vars[node] = Some(pvars.clone());
                    child_change |= P_VARS;
                    vchange = pvchange;
                }
                let vars = self.vars[node].clone().unwrap_or_else(|| pvars.clone());
                let style = old.clone().expect("visible element has a style");
                if node == html {
                    // `rem` lengths of recomputed descendants resolve
                    // against the root element's (unchanged) font size.
                    root_fs = style.unzoomed_font_size();
                }
                (style, vars)
            };
            if style.display.is_none() {
                if !all && (!old_hidden || flags & N_DESC != 0) {
                    // Descendants are not rendered (it just got hidden, or
                    // elements were inserted below a hidden one).
                    let below: Vec<NodeId> = if doc.shadow_roots.is_empty() { doc.descendants(node).skip(1).collect() } else { rendered_in(doc, node).into_iter().skip(1).collect() };
                    for d in below {
                        if d < tree.styles.len() && tree.styles[d].is_some() {
                            tree.styles[d] = None;
                            tree.before[d] = None;
                            tree.after[d] = None;
                            tree.marker[d] = None;
                            tree.first_letter[d] = None;
                            tree.first_line[d] = None;
                        }
                    }
                }
                continue;
            }
            let descend = force || child_change != 0 || flags & N_DESC != 0 || old_hidden;
            if !all && (force || child_change != 0) && debug_enabled() && (node == html || Some(node) == doc.body()) {
                // Why a partial restyle recomputes the whole document.
                eprintln!("[incr] restyle reaches all of <{}>: flags {flags:#x} force {force} child_change {child_change:#x} recompute {recompute}", doc.tag(node).unwrap_or("?"));
            }
            if !descend {
                continue;
            }
            bloom.push(doc, node);
            stack.push(Step::Exit(node));
            // Only passing through to marked descendants: children that are
            // neither marked nor unstyled would not be recomputed.
            let only_marked = !force && child_change == 0 && !old_hidden;
            let kids: Vec<NodeId> = doc
                .flat_child_elements(node)
                .into_iter()
                .filter(|&k| !only_marked || self.need[k] != 0 || tree.styles[k].is_none())
                .collect();
            for &k in kids.iter().rev() {
                stack.push(Step::Enter { node: k, parent: style.clone(), pvars: vars.clone(), root_fs, force, pchange: child_change, pvchange: vchange.clone() });
            }
        }
        self.decls = decls;
        if shared_frame {
            self.sample_share = share;
        } else if !sampling {
            self.share = share;
            self.need.fill(0);
        }
        recomputed
    }

    /// Style of one element computed from scratch along its ancestor chain
    /// (no stored state used), also inside `display: none` subtrees (as
    /// `getComputedStyle` needs). `None` when detached.
    pub fn style_chain(&self, doc: &Document, opts: &StyleOptions, target: NodeId) -> Option<Rc<ComputedStyle>> {
        self.style_chain_from(doc, opts, target, None)
    }

    /// [`StyleEngine::style_chain`] starting below the nearest ancestor
    /// whose style is stored in `tree` (the up-to-date styles this engine
    /// computed), so only the unrendered part of the chain is computed.
    /// The styles of `target` and its flat-tree element ancestors, from
    /// the root element down, for the current tree (None: `target` is not
    /// connected). The stored styles in `tree` are used above the highest
    /// element for which `changed` holds (or that has no stored style);
    /// from there down they are computed again.
    pub fn style_chain_partial(&self, doc: &Document, opts: &StyleOptions, target: NodeId, tree: &StyledTree, changed: &dyn Fn(NodeId) -> bool) -> Option<Vec<(NodeId, Rc<ComputedStyle>)>> {
        let html = doc.html_element().or_else(|| doc.svg_root())?;
        // From the target up to the root element.
        let mut chain = Vec::new();
        let mut cur = Some(target);
        while let Some(n) = cur {
            if doc.element(n).is_some() {
                chain.push(n);
            }
            if n == html {
                break;
            }
            cur = doc.flat_parent(n);
        }
        if chain.last() != Some(&html) {
            return None;
        }
        let stored = |n: NodeId| tree.get(n).cloned().zip(self.vars.get(n).cloned().flatten());
        let first_fresh = chain.iter().rposition(|&n| changed(n) || stored(n).is_none());
        let Some(i) = first_fresh else {
            return Some(chain.iter().rev().map(|&n| (n, tree.get(n).cloned().expect("stored style"))).collect());
        };
        let mut out: Vec<(NodeId, Rc<ComputedStyle>)> = chain[i + 1..].iter().rev().map(|&n| (n, tree.get(n).cloned().expect("stored style"))).collect();
        let (mut parent, mut vars, mut root_fs) = match chain.get(i + 1).and_then(|&n| stored(n)) {
            Some((st, v)) => (st, v, tree.root_font_size),
            None => (root_parent_style(), Vars::empty(), 16.0),
        };
        let mut candidates = Vec::new();
        let mut matched: Vec<Matched> = Vec::new();
        let mut decls = DeclCache::default();
        let matcher = SelectorMatcher::new(doc, opts.state);
        let cx = MatchCtx { scopes: &self.index, env: &self.env, opts, matcher: &matcher, bloom: None, style_source: None, own_asked: None };
        for &node in chain[..=i].iter().rev() {
            let o = compute_element(doc, node, &parent, &vars, root_fs, &cx, &mut decls, None, &mut candidates, &mut matched, None);
            if node == html {
                root_fs = o.style.unzoomed_font_size();
            }
            vars = o.vars;
            parent = o.style;
            out.push((node, parent.clone()));
        }
        Some(out)
    }

    /// Some sheet has `@starting-style` rules.
    pub fn has_starting_style(&self) -> bool {
        self.index.has_starting_rules
    }

    /// The style `node` transitions from when it has none before: its
    /// cascade with the `@starting-style` rules, under its parent's current
    /// style (CSS Transitions 2 §3.4). `which` names a pseudo-element.
    pub fn starting_style(&self, doc: &Document, opts: &StyleOptions, tree: &StyledTree, node: NodeId, which: Option<rabbithole_css::PseudoElement>) -> Option<Rc<ComputedStyle>> {
        if !self.index.has_starting_rules {
            return None;
        }
        crate::cascade::with_starting_rules(|| {
            if let Some(which) = which {
                return self.pseudo_computed_without_box(doc, opts, tree, node, which);
            }
            let parent_node = doc.flat_parent(node).filter(|&p| doc.element(p).is_some());
            let parent = parent_node.and_then(|p| tree.get(p)).cloned().unwrap_or_else(|| Rc::new(ComputedStyle::initial()));
            let vars = parent_node.and_then(|p| self.vars.get(p).cloned().flatten()).unwrap_or_else(Vars::empty);
            let matcher = SelectorMatcher::new(doc, opts.state);
            let so_far = crate::cascade::StyledSoFar { styles: &tree.styles, vars: &self.vars, overlay: None, own: None };
            crate::registered::activate(&self.index.registrations);
            let cx = MatchCtx { scopes: &self.index, env: &self.env, opts, matcher: &matcher, bloom: None, style_source: Some(&so_far), own_asked: None };
            let mut candidates = Vec::new();
            let mut matched: Vec<Matched> = Vec::new();
            let mut decls = DeclCache::default();
            Some(compute_element(doc, node, &parent, &vars, tree.root_font_size, &cx, &mut decls, None, &mut candidates, &mut matched, None).style)
        })
    }

    pub fn style_chain_from(&self, doc: &Document, opts: &StyleOptions, target: NodeId, tree: Option<&StyledTree>) -> Option<Rc<ComputedStyle>> {
        self.style_chain_with_vars(doc, opts, target, tree, &mut ChainStyles::default()).map(|(style, _)| style)
    }

    /// [`StyleEngine::style_chain_from`] of an element the tree holds no
    /// style for. `kept` holds what was computed on the way to others of its
    /// subtree; the caller drops it when styles are flushed again.
    pub fn unrendered_style(&self, doc: &Document, opts: &StyleOptions, tree: &StyledTree, target: NodeId, kept: &mut ChainStyles) -> Option<Rc<ComputedStyle>> {
        self.style_chain_with_vars(doc, opts, target, Some(tree), kept).map(|(style, _)| style)
    }

    /// The computed value of custom property `name` of `target`, an element
    /// the tree holds no style for (inside a `display: none` subtree).
    pub fn unrendered_custom_property(&self, doc: &Document, opts: &StyleOptions, tree: &StyledTree, target: NodeId, name: &str) -> Option<Option<Vec<rabbithole_css::Token>>> {
        let (_, vars) = self.style_chain_with_vars(doc, opts, target, Some(tree), &mut ChainStyles::default())?;
        Some(crate::cascade::resolve_custom_property(name, &vars))
    }

    fn style_chain_with_vars(&self, doc: &Document, opts: &StyleOptions, target: NodeId, tree: Option<&StyledTree>, kept: &mut ChainStyles) -> Option<(Rc<ComputedStyle>, Rc<Vars>)> {
        let html = doc.html_element().or_else(|| doc.svg_root())?;
        let mut chain = Vec::new();
        let mut cur = Some(target);
        let mut start: Option<(Rc<ComputedStyle>, Rc<Vars>)> = None;
        while let Some(n) = cur {
            if doc.element(n).is_some() {
                if n != target {
                    if let (Some(t), Some(Some(v))) = (tree, self.vars.get(n)) {
                        if let Some(st) = t.get(n) {
                            start = Some((st.clone(), v.clone()));
                            break;
                        }
                    }
                }
                chain.push(n);
            }
            if n == html {
                break;
            }
            cur = doc.flat_parent(n);
        }
        if start.is_none() && chain.last() != Some(&html) {
            return None; // detached
        }
        chain.reverse();
        let mut candidates = Vec::new();
        let mut matched: Vec<Matched> = Vec::new();
        let mut decls = DeclCache::default();
        let (mut parent, mut vars, mut root_fs) = match start {
            Some((st, v)) => (st, v, tree.map(|t| t.root_font_size).unwrap_or(16.0)),
            None => (root_parent_style(), Vars::empty(), 16.0),
        };
        let matcher = SelectorMatcher::new(doc, opts.state).with_class_filter();
        // What the ancestors have, as in a restyle: without it each rule for such an element
        // looked for its ancestors up to the root.
        let mut bloom = AncestorBloom::default();
        if chain.iter().any(|n| !kept.styles.contains_key(n)) {
            let mut above = chain.first().and_then(|&n| doc.flat_parent(n));
            while let Some(n) = above {
                bloom.push(doc, n);
                above = doc.flat_parent(n);
            }
        }
        // The styles of the chain, for the style queries of what follows.
        let overlay = std::cell::RefCell::new(HashMap::new());
        // (The chain starts below a styled element: it may be display:none itself.)
        let mut hidden = parent.display.is_none();
        let so_far = tree.map(|t| crate::cascade::StyledSoFar { styles: &t.styles, vars: &self.vars, overlay: Some(&overlay), own: None });
        crate::registered::activate(&self.index.registrations);
        for &node in &chain {
            let cx = MatchCtx {
                scopes: &self.index,
                env: &self.env,
                opts,
                matcher: &matcher,
                bloom: Some(&bloom),
                style_source: so_far.as_ref(), own_asked: None,
            };
            // (An element is kept with all the ones above it.)
            let (style, its_vars) = match kept.styles.get(&node) {
                Some((style, vars)) => (style.clone(), vars.clone()),
                None => {
                    let out = compute_element(doc, node, &parent, &vars, root_fs, &cx, &mut decls, None, &mut candidates, &mut matched, None);
                    kept.computed += 1;
                    kept.styles.insert(node, (out.style.clone(), out.vars.clone()));
                    (out.style, out.vars)
                }
            };
            if node == html {
                root_fs = style.unzoomed_font_size();
            }
            vars = its_vars;
            overlay.borrow_mut().insert(node, (style.clone(), vars.clone(), hidden));
            hidden |= style.display.is_none();
            parent = style;
            bloom.push(doc, node);
        }
        Some((parent, vars))
    }
}

/// Styles of elements that are not rendered, computed along their ancestor
/// chains (see [`StyleEngine::unrendered_style`]).
#[derive(Default)]
pub struct ChainStyles {
    styles: HashMap<NodeId, (Rc<ComputedStyle>, Rc<Vars>)>,
    /// Elements computed so far.
    pub computed: usize,
}

impl ChainStyles {
    pub fn clear(&mut self) {
        self.styles.clear();
    }
}

/// Does `p` have more than `k` children that keep it from matching
/// `:empty` (elements, non-empty text)? Stops counting past `k`.
fn has_more_content_children(doc: &Document, p: NodeId, k: u32) -> bool {
    let mut n = 0;
    for ch in doc.children(p) {
        let content = match &doc.node(ch).data {
            rabbithole_dom::NodeData::Comment(_) => false,
            rabbithole_dom::NodeData::Text(t) => !t.is_empty(),
            _ => true,
        };
        if content {
            n += 1;
            if n > k {
                return true;
            }
        }
    }
    false
}

/// `node` and everything rendered only if it is: its descendants, those in
/// shadow trees, and what is assigned to the slots among them all, which is
/// somewhere else in the document.
fn rendered_in(doc: &Document, node: NodeId) -> Vec<NodeId> {
    let mut out = doc.shadow_including_descendants(node);
    if doc.shadow_roots.is_empty() {
        return out;
    }
    let mut assigned: HashSet<NodeId> = HashSet::new();
    let mut i = 0;
    while i < out.len() {
        if doc.is_element(out[i], "slot") {
            for n in doc.assigned_nodes(out[i]) {
                if assigned.insert(n) {
                    out.extend(doc.shadow_including_descendants(n));
                }
            }
        }
        i += 1;
    }
    out
}

/// Drop the styles of `node` and everything rendered in it (it left the flat
/// tree).
fn clear_styles(doc: &Document, tree: &mut StyledTree, node: NodeId) {
    for d in rendered_in(doc, node) {
        if d < tree.styles.len() {
            tree.styles[d] = None;
            tree.before[d] = None;
            tree.after[d] = None;
            tree.marker[d] = None;
            tree.first_letter[d] = None;
            tree.first_line[d] = None;
        }
    }
}

fn collect_font_faces(author: &[Stylesheet], env: &MediaEnv, opts: &StyleOptions) -> Vec<FontFace> {
    crate::cascade::collect_font_faces(author, env, opts)
}

impl StyleEngine {
    /// Whether any rule styles the pseudo-element `which`.
    pub fn has_pseudo_rules(&self, which: rabbithole_css::PseudoElement) -> bool {
        crate::cascade::index_has_pseudo(&self.index, which)
    }

    /// Whether the whitespace formatting an edit would move was specified
    /// by the author, including inherited formatting in the flat tree.
    pub fn author_white_space(&self, doc: &Document, opts: &StyleOptions, tree: &StyledTree, node: NodeId) -> bool {
        let matcher = SelectorMatcher::new(doc, opts.state);
        let styles = crate::cascade::StyledSoFar { styles: &tree.styles, vars: &self.vars, overlay: None, own: None };
        crate::registered::activate(&self.index.registrations);
        let cx = MatchCtx { scopes: &self.index, env: &self.env, opts, matcher: &matcher, bloom: None, style_source: Some(&styles), own_asked: None };
        crate::cascade::editing_origin::author_white_space(doc, node, &cx)
    }

    /// `::selection` styles of `elements` (see [`Self::highlight_styles`]).
    pub fn selection_styles(&self, doc: &Document, opts: &StyleOptions, tree: &StyledTree, elements: &[NodeId]) -> crate::highlight::SelectionStyles {
        self.highlight_styles(doc, opts, tree, elements, rabbithole_css::PseudoElement::Selection)
    }

    /// The computed style of `node`'s highlight pseudo-element `which`
    /// (`getComputedStyle(node, "::selection")`), inheriting through the
    /// highlight styles of its ancestors. `None` when no rule of the chain
    /// styles it.
    pub fn highlight_computed(&self, doc: &Document, opts: &StyleOptions, tree: &StyledTree, node: NodeId, which: rabbithole_css::PseudoElement) -> Option<Rc<ComputedStyle>> {
        if !self.has_pseudo_rules(which) {
            return None;
        }
        let matcher = SelectorMatcher::new(doc, opts.state);
        let so_far = crate::cascade::StyledSoFar { styles: &tree.styles, vars: &self.vars, overlay: None, own: None };
        crate::registered::activate(&self.index.registrations);
        let cx = MatchCtx { scopes: &self.index, env: &self.env, opts, matcher: &matcher, bloom: None, style_source: Some(&so_far), own_asked: None };
        let empty_vars: Rc<Vars> = Vars::empty();
        let initial = root_parent_style();
        let mut chain = Vec::new();
        let mut cur = Some(node);
        while let Some(n) = cur {
            if doc.element(n).is_some() {
                chain.push(n);
            }
            cur = doc.flat_parent(n);
        }
        let mut raw: Option<Rc<(ComputedStyle, Vec<String>)>> = None;
        let mut parent: Option<NodeId> = None;
        for &n in chain.iter().rev() {
            let base = match &raw {
                Some(r) => &r.0,
                None => parent.and_then(|p| tree.get(p)).map(|s| &**s).unwrap_or(&*initial),
            };
            // `font-size` and `line-height` come from the originating element,
            // and an undeclared `color` is `currentcolor` of that element.
            let mut base = base.clone();
            if let Some(o) = tree.get(n) {
                base.font_size = o.font_size;
                base.line_height = o.line_height;
                base.line_height_number = o.line_height_number;
                if !raw.as_ref().is_some_and(|r| r.1.iter().any(|d| d == "color")) {
                    base.color = o.color;
                    base.color_components = o.color_components.clone();
                }
            }
            let vars = self.vars.get(n).cloned().flatten().unwrap_or_else(|| empty_vars.clone());
            let own = crate::cascade::highlight_pseudo_style(doc, n, &base, &vars, tree.root_font_size, &cx, which, false).map(Rc::new);
            raw = own.or(raw);
            parent = Some(n);
        }
        let raw = raw?;
        let mut out = raw.0.clone();
        if let Some(o) = tree.get(node) {
            out.font_size = o.font_size;
            out.line_height = o.line_height;
            out.line_height_number = o.line_height_number;
            if !raw.1.iter().any(|d| d == "color") {
                out.color = o.color;
                out.color_components = o.color_components.clone();
            }
        }
        // `background-color: currentcolor` is the highlight's own color,
        // whatever that turned out to be on this element.
        if raw.1.iter().any(|d| d == "background-color:currentcolor") {
            out.background_color = out.color;
        }
        Some(Rc::new(out))
    }

    /// Whether the `view-transition-name` of element `node` belongs to the
    /// document tree, so that a document view transition sees it: names are
    /// tree-scoped (CSS View Transitions 2 §tree-scoped names). An element
    /// of a shadow tree has one only through a `::part()` rule of the
    /// document.
    pub fn document_view_transition_declares(&self, doc: &Document, state: &MatchState, node: NodeId, property: &str) -> bool {
        let Some(root) = doc.containing_shadow_root(node) else { return true };
        let Some(host) = doc.shadow_host(root).filter(|&h| doc.containing_shadow_root(h).is_none()) else { return false };
        if doc.element(node).is_none_or(|e| e.attr("part").is_none()) {
            return false;
        }
        let matcher = SelectorMatcher::new(doc, state);
        let index = self.index.for_scope(None);
        index.part.iter().any(|&i| {
            let r = &index.rules[i];
            r.decls.iter().any(|d| d.name.eq_ignore_ascii_case(property)) && rabbithole_css::selector::matches_part(&matcher, &r.selector, doc, node, &doc.attr(node, "part").map(|p| p.split_ascii_whitespace().collect::<Vec<_>>()).unwrap_or_default(), host, false)
        })
    }

    /// The styles of the view transition pseudo-element tree of `root` (the
    /// root element) for `groups`, from the user-agent and author rules
    /// (CSS View Transitions 1 §3 and §6). Each part inherits from the one
    /// above it: `::view-transition`, group, image pair, old / new.
    pub fn view_transition_styles(&self, doc: &Document, opts: &StyleOptions, tree: &StyledTree, root: NodeId, groups: &[crate::VtGroupSpec]) -> Option<crate::VtStyles> {
        use rabbithole_css::selector::{vt_pseudo, VtKind};
        let origin = tree.get(root)?.clone();
        let matcher = SelectorMatcher::new(doc, opts.state);
        let so_far = crate::cascade::StyledSoFar { styles: &tree.styles, vars: &self.vars, overlay: None, own: None };
        crate::registered::activate(&self.index.registrations);
        let cx = MatchCtx { scopes: &self.index, env: &self.env, opts, matcher: &matcher, bloom: None, style_source: Some(&so_far), own_asked: None };
        let vars = self.vars.get(root).cloned().flatten().unwrap_or_else(Vars::empty);
        let part = |parent: &ComputedStyle, kind: VtKind, name: &str, classes: &[String], only_child: bool, extra: &[rabbithole_css::Declaration]| -> Rc<ComputedStyle> {
            let accept = |p: Option<rabbithole_css::PseudoElement>| match p {
                Some(rabbithole_css::PseudoElement::ViewTransition(a)) => {
                    let d = vt_pseudo(a);
                    d.kind == kind
                        && (kind == VtKind::Root
                            || (d.name.as_deref().map_or(true, |n| n == name)
                                && d.classes.iter().all(|c| classes.contains(c))
                                && (!d.only_child || only_child)))
                }
                _ => false,
            };
            match crate::cascade::pseudo_style_authored(doc, root, parent, &vars, tree.root_font_size, &cx, &accept, extra, true) {
                Some((mut st, _, _)) => {
                    // Font metrics and the text color follow the originating element.
                    st.font_size = origin.font_size;
                    st.line_height = origin.line_height;
                    st.line_height_number = origin.line_height_number;
                    Rc::new(st)
                }
                None => Rc::new(parent.clone()),
            }
        };
        let names = |list: &[&str]| {
            let mut value = Vec::new();
            for name in list {
                if !value.is_empty() {
                    value.extend([rabbithole_css::Token::Comma, rabbithole_css::Token::Whitespace]);
                }
                value.push(rabbithole_css::Token::Ident(name.to_string()));
            }
            rabbithole_css::Declaration { name: "animation-name".into(), value, important: false }
        };
        let top = part(&origin, VtKind::Root, "", &[], false, &[]);
        let mut out: Vec<crate::VtGroupStyles> = Vec::with_capacity(groups.len());
        for g in groups {
            // (The group moves only between two states: CSS View Transitions 1
            // §update pseudo-element styles.)
            let both = g.old.is_some() && g.new.is_some();
            let mut anim = Vec::new();
            if both {
                anim.push(names(&[&format!("-ua-view-transition-group-anim-{}", g.name)]));
            }
            if let Some(((w, h), m)) = g.geometry {
                use rabbithole_css::{Declaration, Tokenizer};
                let tokens = |css: String| Tokenizer::tokenize(&css);
                let about = crate::vt_group_transform(w, h, m);
                anim.push(Declaration { name: "width".into(), value: tokens(format!("{w}px")), important: false });
                anim.push(Declaration { name: "height".into(), value: tokens(format!("{h}px")), important: false });
                anim.push(Declaration { name: "transform".into(), value: tokens(format!("matrix({}, {}, {}, {}, {}, {})", about[0], about[1], about[2], about[3], about[4], about[5])), important: false });
            }
            anim.extend(g.copied.iter().map(|&(name, value)| rabbithole_css::Declaration { name: name.into(), value: rabbithole_css::Tokenizer::tokenize(value), important: false }));
            // (A nested group inherits from the box holding it.)
            let above = g.parent.and_then(|p| out.get(p)).and_then(|p| p.children.clone()).unwrap_or_else(|| top.clone());
            let group = part(&above, VtKind::Group, &g.name, &g.group_classes, false, &anim);
            let children = g.children_box.as_ref().map(|(w, radius, shapes)| {
                use rabbithole_css::{Declaration, Tokenizer};
                let ua = |name: &str, css: String| Declaration { name: name.into(), value: Tokenizer::tokenize(&css), important: false };
                let mut extra = vec![ua("box-sizing", "border-box".into()), ua("border-style", "solid".into()), ua("border-color", "transparent".into()), ua("border-width", format!("{}px {}px {}px {}px", w[0], w[1], w[2], w[3]))];
                if !radius.is_empty() {
                    extra.push(ua("border-radius", radius.clone()));
                }
                if *shapes != [crate::CornerShape::Round; 4] {
                    let k = shapes.map(|s| match s.parameter() {
                        f32::INFINITY => "square".to_string(),
                        f32::NEG_INFINITY => "notch".to_string(),
                        k => format!("superellipse({k})"),
                    });
                    extra.push(ua("corner-shape", k.join(" ")));
                }
                part(&group, VtKind::Children, &g.name, &g.group_classes, false, &extra)
            });
            let mut pair = part(&group, VtKind::ImagePair, &g.name, &g.group_classes, false, &[]);
            // (Inheriting its timing from the group copied the group's animation names.)
            if pair.animations.iter().any(|a| a.name != "none") {
                let mut st = (*pair).clone();
                st.animations.iter_mut().for_each(|a| a.name = "none".into());
                pair = Rc::new(st);
            }
            let only = g.old.is_some() != g.new.is_some();
            let fade = |name: &str| if both { names(&[name, "-ua-mix-blend-mode-plus-lighter"]) } else { names(&[name]) };
            // (The blend animation runs with the fade's inherited timing.)
            let timed = |mut st: Rc<ComputedStyle>| {
                if let [first, blend] = st.animations.as_slice() {
                    if blend.name == "-ua-mix-blend-mode-plus-lighter" {
                        let blend = crate::Animation { name: blend.name.clone(), ..first.clone() };
                        let st = Rc::make_mut(&mut st);
                        st.animations[1] = blend;
                        st.animation_timing_shared = true;
                    }
                }
                st
            };
            let old = g.old.as_ref().map(|_| part(&pair, VtKind::Old, &g.name, &g.group_classes, only, &[fade("-ua-view-transition-fade-out")]));
            let new = g.new.as_ref().map(|_| part(&pair, VtKind::New, &g.name, &g.group_classes, only, &[fade("-ua-view-transition-fade-in")]));
            let (old, new) = (old.map(timed), new.map(timed));
            out.push(crate::VtGroupStyles { group, pair, old, new, children });
        }
        Some(crate::VtStyles { root: top, groups: out })
    }

    /// Whether any rule styles a carousel pseudo-element.
    pub fn has_carousel(&self) -> bool {
        self.index.has_carousel
    }

    /// The styles of the carousel pseudo-elements of every rendered element
    /// (CSS Overflow 5 §3), in the given states.
    pub fn carousel_styles(&self, doc: &Document, opts: &StyleOptions, tree: &StyledTree, states: &CarouselStates) -> HashMap<NodeId, CarouselStyles> {
        let mut out = HashMap::new();
        if !self.index.has_carousel {
            return out;
        }
        let matcher = SelectorMatcher::new(doc, opts.state);
        let so_far = crate::cascade::StyledSoFar { styles: &tree.styles, vars: &self.vars, overlay: None, own: None };
        crate::registered::activate(&self.index.registrations);
        let cx = MatchCtx { scopes: &self.index, env: &self.env, opts, matcher: &matcher, bloom: None, style_source: Some(&so_far), own_asked: None };
        for (node, style) in tree.styles.iter().enumerate() {
            let Some(style) = style.as_ref().filter(|s| !s.display.is_none()) else { continue };
            if doc.element(node).is_none() || !doc.is_connected(node) {
                continue;
            }
            // Most elements of a page have no such pseudo-element: only the
            // parts some rule styles here can generate a box.
            let styled = crate::cascade::carousel_parts(doc, node, &cx);
            let target_group = crate::props::keyword_props::declared(style, "scroll-target-group") == Some("auto");
            let has_group = crate::props::keyword_props::declared(style, "scroll-marker-group").is_some();
            if styled.is_empty() && !target_group && !has_group {
                continue;
            }
            let vars = self.vars.get(node).cloned().flatten().unwrap_or_else(Vars::empty);
            let origin = Origin { doc, node, style, vars: &vars, root_font_size: tree.root_font_size };
            let states_of = |part| states.get(&(node, part)).copied().unwrap_or(0);
            let generated = |part, states| {
                if !styled.iter().any(|&p| p == part || matches!((p, part), (CarouselPart::Button(_), CarouselPart::Button(_)))) {
                    return None;
                }
                let s = carousel::pseudo_style(&origin, &cx, part, states);
                (matches!(s.content, Content::Items(_)) && !s.display.is_none()).then(|| Rc::new(s))
            };
            let mut found = CarouselStyles { target_group, ..Default::default() };
            if has_group {
                let s = carousel::pseudo_style(&origin, &cx, CarouselPart::Group, states_of(CarouselPart::Group));
                found.group = (!s.display.is_none()).then(|| Rc::new(s));
            }
            found.marker = generated(CarouselPart::Marker, states_of(CarouselPart::Marker));
            for direction in carousel::button_directions(style) {
                let part = CarouselPart::Button(direction);
                let mut states = states_of(part);
                if states & state::DISABLED == 0 {
                    states |= state::ENABLED;
                }
                if let Some(s) = generated(part, states) {
                    found.buttons.push((direction, s));
                }
            }
            let column = states_of(CarouselPart::ColumnMarker) & !state::TARGET_CURRENT;
            if let Some(normal) = generated(CarouselPart::ColumnMarker, column) {
                let current = generated(CarouselPart::ColumnMarker, column | state::TARGET_CURRENT).unwrap_or_else(|| normal.clone());
                found.column_marker = Some((normal, current));
            }
            if found != CarouselStyles::default() {
                out.insert(node, found);
            }
        }
        out
    }

    /// `getComputedStyle(node, "::scroll-marker")` and the like.
    pub fn carousel_computed(&self, doc: &Document, opts: &StyleOptions, tree: &StyledTree, node: NodeId, part: CarouselPart, states: &CarouselStates) -> Option<Rc<ComputedStyle>> {
        let style = tree.get(node)?;
        let matcher = SelectorMatcher::new(doc, opts.state);
        let so_far = crate::cascade::StyledSoFar { styles: &tree.styles, vars: &self.vars, overlay: None, own: None };
        crate::registered::activate(&self.index.registrations);
        let cx = MatchCtx { scopes: &self.index, env: &self.env, opts, matcher: &matcher, bloom: None, style_source: Some(&so_far), own_asked: None };
        let vars = self.vars.get(node).cloned().flatten().unwrap_or_else(Vars::empty);
        let origin = Origin { doc, node, style, vars: &vars, root_font_size: tree.root_font_size };
        let part = match part {
            CarouselPart::Button(d) => CarouselPart::Button(carousel::physical_direction(style, d)?),
            p => p,
        };
        Some(Rc::new(carousel::pseudo_style(&origin, &cx, part, states.get(&(node, part)).copied().unwrap_or(0))))
    }

    /// `getComputedStyle(root, "::view-transition-group(name)")` and the
    /// like: the style the rules give the pseudo-element described by the
    /// `atom` (see [`rabbithole_css::selector::vt_atom`]), as if both an old
    /// and a new image existed for the name.
    pub fn view_transition_computed(&self, doc: &Document, opts: &StyleOptions, tree: &StyledTree, root: NodeId, atom: u16) -> Option<Rc<ComputedStyle>> {
        use rabbithole_css::selector::{vt_pseudo, VtKind};
        let d = vt_pseudo(atom);
        let spec = crate::VtGroupSpec { name: d.name.clone().unwrap_or_else(|| "*".into()), group_classes: d.classes.clone(), old: Some(d.classes.clone()), new: Some(d.classes.clone()), geometry: None, parent: None, children_box: (d.kind == VtKind::Children).then(|| ([0.0; 4], String::new(), Default::default())), copied: Vec::new() };
        let styles = self.view_transition_styles(doc, opts, tree, root, std::slice::from_ref(&spec))?;
        let g = styles.groups.into_iter().next()?;
        Some(match d.kind {
            VtKind::Root => styles.root,
            VtKind::Group => g.group,
            VtKind::Children => g.children?,
            VtKind::ImagePair => g.pair,
            VtKind::Old => g.old?,
            VtKind::New => g.new?,
        })
    }

    /// The style of `::before`, `::after` or `::backdrop` of `node` when it
    /// has no box (no `content`, `display: none`, an originating element
    /// that is not rendered): what `getComputedStyle(node, "::before")`
    /// reports. Without a rule it only inherits.
    pub fn pseudo_computed_without_box(&self, doc: &Document, opts: &StyleOptions, tree: &StyledTree, node: NodeId, which: rabbithole_css::PseudoElement) -> Option<Rc<ComputedStyle>> {
        let origin = match tree.get(node) {
            Some(s) => s.clone(),
            None => self.style_chain_from(doc, opts, node, Some(tree))?,
        };
        let matcher = SelectorMatcher::new(doc, opts.state);
        let so_far = crate::cascade::StyledSoFar { styles: &tree.styles, vars: &self.vars, overlay: None, own: None };
        crate::registered::activate(&self.index.registrations);
        let cx = MatchCtx { scopes: &self.index, env: &self.env, opts, matcher: &matcher, bloom: None, style_source: Some(&so_far), own_asked: None };
        let vars = self.vars.get(node).cloned().flatten().unwrap_or_else(Vars::empty);
        let mut style = crate::cascade::highlight_pseudo_style(doc, node, &origin, &vars, tree.root_font_size, &cx, which, true)
            .map_or_else(|| ComputedStyle::inherit_from(&origin), |(s, _)| s);
        if style.display == Display::Inline && matches!(origin.display, Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid) {
            style.display = Display::Block;
        }
        Some(Rc::new(style))
    }

    /// Highlight pseudo-element (`::selection`, `::highlight(name)`)
    /// styles of `elements` (originating elements of highlighted text) and
    /// their ancestors, from the styles this engine computed (`tree`).
    pub fn highlight_styles(&self, doc: &Document, opts: &StyleOptions, tree: &StyledTree, elements: &[NodeId], which: rabbithole_css::PseudoElement) -> crate::highlight::SelectionStyles {
        let mut out = crate::highlight::SelectionStyles::default();
        if !self.has_pseudo_rules(which) {
            return out;
        }
        out.any = true;
        let matcher = SelectorMatcher::new(doc, opts.state);
        let so_far = crate::cascade::StyledSoFar { styles: &tree.styles, vars: &self.vars, overlay: None, own: None };
        crate::registered::activate(&self.index.registrations);
        let cx = MatchCtx { scopes: &self.index, env: &self.env, opts, matcher: &matcher, bloom: None, style_source: Some(&so_far), own_asked: None };
        let empty_vars: Rc<Vars> = Vars::empty();
        let initial = root_parent_style();
        // A highlight shared by many siblings needs only one immutable
        // style. Try the parent and the last match without indexing or
        // retaining an unbounded set of previous values.
        fn shared<T: PartialEq>(value: T, parent: Option<&Rc<T>>, last: &mut Option<Rc<T>>) -> Rc<T> {
            let item = parent.into_iter().chain(last.as_ref())
                .find(|item| Rc::as_ref(item) == &value)
                .cloned()
                .unwrap_or_else(|| Rc::new(value));
            *last = Some(item.clone());
            item
        }
        // Descendants need the computed values, not the list of
        // declarations that contributed to this element's own highlight.
        let mut raw = HashMap::<NodeId, Rc<ComputedStyle>>::new();
        let mut last_raw = None;
        let mut last_resolved = None;
        let mut chain = Vec::new();
        for &e in elements {
            // The chain from the outermost unresolved ancestor down to `e`.
            chain.clear();
            let mut cur = Some(e);
            while let Some(n) = cur {
                if out.by_element.contains_key(&n) {
                    break;
                }
                if doc.element(n).is_some() {
                    chain.push(n);
                }
                cur = doc.flat_parent(n);
            }
            for &n in chain.iter().rev() {
                let parent = doc.flat_parent(n).filter(|p| doc.element(*p).is_some());
                let parent_resolved = parent.and_then(|p| out.by_element.get(&p));
                let parent_raw = parent.and_then(|p| raw.get(&p));
                let base = parent_raw.or_else(|| parent.and_then(|p| tree.get(p))).unwrap_or(&initial).as_ref();
                // Relative units on highlights use the originating
                // element's metrics, even across a highlight inheritance
                // boundary. Keep borrowing the parent in the common case.
                let mut adjusted;
                let base = if let Some(o) = tree.get(n).filter(|o| o.font_size != base.font_size
                    || o.font_size_unadjusted != base.font_size_unadjusted || o.effective_zoom != base.effective_zoom
                    || o.line_height != base.line_height || o.line_height_number != base.line_height_number)
                {
                    adjusted = base.clone();
                    adjusted.font_size = o.font_size;
                    adjusted.font_size_unadjusted = o.font_size_unadjusted;
                    adjusted.effective_zoom = o.effective_zoom;
                    adjusted.line_height = o.line_height;
                    adjusted.line_height_number = o.line_height_number;
                    &adjusted
                } else { base };
                let vars = self.vars.get(n).cloned().flatten().unwrap_or_else(|| empty_vars.clone());
                let own = crate::cascade::highlight_pseudo_style(doc, n, base, &vars, tree.root_font_size, &cx, which, false);
                let resolved = match (own.as_ref(), parent_resolved) {
                    // Inheritance alone requires no copying of shadow lists.
                    (None, Some(inherited)) => inherited.clone(),
                    (own, parent) => shared(crate::highlight::resolve(own, parent.map(Rc::as_ref)), parent, &mut last_resolved),
                };
                let inherited = match own {
                    Some((style, _)) => Some(shared(style, parent_raw, &mut last_raw)),
                    None => parent_raw.cloned(),
                };
                if let Some(style) = inherited {
                    raw.insert(n, style);
                }
                out.by_element.insert(n, resolved);
            }
        }
        out
    }
}
